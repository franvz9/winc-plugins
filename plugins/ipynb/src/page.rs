//! 单个标签页：编辑、运行队列、内核状态和输出的刷新。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::ansi::{apply_control, parse_ansi};
use crate::cell::KINDS;
use crate::collector::CollectorId;
use crate::document::Document;
use crate::env::{Answer, Cont, Env, Event};
use crate::kernel::spec::{self, Info};
use crate::kernel::{self, Died, Kernel, Launch, setup};
use crate::lang::{tr, trf};
use crate::msg::Msg;
use crate::native::{Native, NodeExt, Target, boxed, button, text};
use crate::view::{Visible, editor_source, row};

static EPOCHS: AtomicU64 = AtomicU64::new(0);
pub const FRAME: Duration = Duration::from_millis(80);

/// notebook 的位置：本地路径或主机上的文件。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Location {
    pub path: Option<String>,
    pub remote: Option<Value>,
}

impl Location {
    pub fn to_params(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("path".to_owned(), json!(self.path));
        map.insert("remote".to_owned(), json!(self.remote));
        map
    }
}

/// notebook 所在的文件夹，其内核在其中运行。
fn folder_of(path: &str) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    path.parent().map(PathBuf::from).unwrap_or(path)
}

/// 输出的纯文本，用于剪贴板。返回结果的消息 key 和文本。
pub fn output_text(outputs: &[Value]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for output in outputs {
        if !output.is_object() {
            continue;
        }
        let value = match output["output_type"].as_str() {
            Some("stream") => crate::outputs::join(&output["text"]),
            Some("error") => {
                let lines: Vec<String> = output["traceback"]
                    .as_array()
                    .map(|a| a.iter().map(crate::util::show).collect())
                    .unwrap_or_default();
                if lines.is_empty() {
                    trf(
                        "detail",
                        &[
                            ("label", &crate::util::show(&output["ename"])),
                            ("value", &crate::util::show(&output["evalue"])),
                        ],
                    )
                } else {
                    lines.join("\n")
                }
            }
            _ => crate::outputs::join(&output["data"]["text/plain"]),
        };
        if !value.is_empty() {
            if parts.last().is_some_and(|p| !p.ends_with('\n')) {
                parts.push("\n".to_owned());
            }
            parts.extend(
                parse_ansi(&apply_control(&value))
                    .into_iter()
                    .map(|s| s.text),
            );
        }
    }
    (!parts.is_empty()).then(|| parts.concat())
}

/// 把文本放入系统剪贴板。返回结果的消息 key。
pub fn copy_to_clipboard(text: &str) -> &'static str {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        &[("clip", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["-b"]),
        ]
    };
    let mut result = "noClipboard";
    for (name, args) in tools {
        let Some(path) = which(name) else {
            continue;
        };
        let bytes: Vec<u8> = if *name == "clip" {
            text.encode_utf16().flat_map(u16::to_le_bytes).collect()
        } else {
            text.as_bytes().to_vec()
        };
        let run = || -> std::io::Result<bool> {
            let mut child = Command::new(&path)
                .args(*args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&bytes)?;
            }
            Ok(child.wait()?.success())
        };
        match run() {
            Ok(true) => return "copied",
            _ => result = "copyFailed",
        }
    }
    result
}

fn which(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .flat_map(|dir| {
            let plain = dir.join(name);
            let exe = dir.join(format!("{name}.exe"));
            [plain, exe]
        })
        .find(|p| p.is_file())
}

/// 提交执行的源码，按提交顺序排列，并按单元格记录未完成请求的数量。
#[derive(Debug, Default)]
pub struct RunQueue {
    pub jobs: VecDeque<(String, String)>,
    pub counts: BTreeMap<String, usize>,
    pub run_all: bool,
}

impl RunQueue {
    /// 添加单元格，形式为 `(key, source)`。指定 `run_all` 时跳过已在等待的单元格。返回添加的单元
    /// 格。
    pub fn append(&mut self, cells: &[(String, String)], run_all: bool) -> BTreeSet<String> {
        self.run_all |= run_all;
        let mut added = BTreeSet::new();
        for (key, source) in cells {
            if run_all && self.counts.contains_key(key) {
                continue;
            }
            self.jobs.push_back((key.clone(), source.clone()));
            *self.counts.entry(key.clone()).or_insert(0) += 1;
            added.insert(key.clone());
        }
        added
    }

    pub fn finish(&mut self, key: &str) {
        if let Some(n) = self.counts.get_mut(key) {
            *n -= 1;
            if *n == 0 {
                self.counts.remove(key);
            }
        }
    }
}

/// 内核的输入请求，在一个单元格的输出中等待回答。
#[derive(Clone, Debug)]
pub struct Question {
    pub name: String,
    pub prompt: String,
    pub password: bool,
    pub key: String,
    pub collector: CollectorId,
    pub resize: bool,
}

/// 内核启动或重启进行到哪一步。
#[derive(Debug)]
pub enum Step {
    Restarting,
    Starting,
    Setup(String),
}

#[derive(Debug)]
pub struct Ensure {
    pub restart: bool,
    pub step: Step,
}

/// 任务所等待的对象。
#[derive(Debug)]
pub enum Phase {
    /// 已创建但尚未开始，在处理完当前事件时开始。
    Scheduled,
    Waiting(u64),
    Ensure(Ensure),
    Run {
        key: String,
        source: String,
        msg_id: String,
        collector: CollectorId,
    },
    Pick {
        request: u64,
        names: Vec<String>,
    },
}

#[derive(Debug)]
pub enum JobKind {
    Execute(u64),
    Restart,
    Choose,
}

#[derive(Debug)]
pub struct Job {
    pub id: u64,
    pub kind: JobKind,
    pub previous: Option<u64>,
    pub phase: Phase,
}

/// 单元格的显示和聚焦位置，按发给 Winc 的请求顺序。
#[derive(Debug)]
pub struct Reveal {
    pub key: String,
    pub at_end: bool,
}

#[derive(Debug)]
pub enum NavStep {
    Reveal(u64),
    Focus(u64),
}

#[derive(Debug)]
pub struct Navigation {
    pub target: Reveal,
    pub step: NavStep,
}

/// 流末尾绘制所依据的内容：收集器、输出数量、该组的第一个输出和布局计数。
pub type Signature = (CollectorId, usize, usize, u64);

pub struct Page {
    pub tab: u64,
    pub location: Location,
    pub epoch: u64,
    pub doc: Document,
    pub version: u64,
    pub revision: u64,
    pub state: &'static str,
    pub preparing: bool,
    pub last_event: u64,
    pub kernel: String,
    pub language: String,
    pub session: crate::session::Session,
    pub pending: BTreeSet<String>,
    pub flush_due: Option<Instant>,
    pub jobs: Vec<Job>,
    pub job: Option<u64>,
    job_serial: u64,
    pub closed: bool,
    pub saving: bool,
    pub stop: bool,
    pub specs: BTreeMap<String, Info>,
    pub queue: Option<RunQueue>,
    queue_serial: u64,
    pub navigation: VecDeque<Reveal>,
    pub navigating: Option<Navigation>,
    pub result: Option<String>,
    pub failed_cell: Option<String>,
    pub cancelled_runs: usize,
    pub submitted: HashMap<String, String>,
    pub question: Option<Question>,
    pub answer: String,
    pub kernel_serial: u64,
    pub jumping: Option<u64>,
    // 视图保存的内容
    pub start: usize,
    pub near_end: bool,
    pub visible: Visible,
    pub editing: HashSet<String>,
    pub groups: HashMap<String, i64>,
    pub expanded: HashSet<String>,
    pub deleted: Option<(String, usize, crate::cell::Cell)>,
    pub confirmation: Option<(String, String, u64)>,
    pub native: HashMap<String, Native>,
    pub actions: IndexMap<String, (String, String)>,
    pub menus: HashMap<String, (Value, Vec<&'static str>)>,
    pub tails: HashMap<String, (Signature, usize, bool)>,
    pub serial: u64,
    pub selected: Option<String>,
    pub last_toolbar: Option<Value>,
    pub usage: (usize, usize, usize, usize),
    pub editors: usize,
}

impl Page {
    pub fn new(tab: u64, location: Location, doc: Document, version: u64) -> Self {
        let book = &doc.book;
        let kernel = book.kernel_name().unwrap_or_else(|| "python3".to_owned());
        let language = book.language().unwrap_or_else(|| {
            if kernel == "python3" {
                "python".to_owned()
            } else {
                String::new()
            }
        });
        let session = crate::session::Session::new(location.path.as_deref().map(folder_of));
        Self {
            tab,
            location,
            epoch: EPOCHS.fetch_add(1, Ordering::Relaxed),
            revision: book.rev(),
            doc,
            version,
            state: "off",
            preparing: false,
            last_event: version,
            kernel,
            language,
            session,
            pending: BTreeSet::new(),
            flush_due: None,
            jobs: Vec::new(),
            job: None,
            job_serial: 0,
            closed: false,
            saving: false,
            stop: false,
            specs: BTreeMap::new(),
            queue: None,
            queue_serial: 0,
            navigation: VecDeque::new(),
            navigating: None,
            result: None,
            failed_cell: None,
            cancelled_runs: 0,
            submitted: HashMap::new(),
            question: None,
            answer: String::new(),
            kernel_serial: 0,
            jumping: None,
            start: 0,
            near_end: false,
            visible: Visible::default(),
            editing: HashSet::new(),
            groups: HashMap::new(),
            expanded: HashSet::new(),
            deleted: None,
            confirmation: None,
            native: HashMap::new(),
            actions: IndexMap::new(),
            menus: HashMap::new(),
            tails: HashMap::new(),
            serial: 0,
            selected: None,
            last_toolbar: None,
            usage: (0, 0, 0, 0),
            editors: 0,
        }
    }

    pub fn book(&self) -> &crate::model::Notebook {
        &self.doc.book
    }

    pub fn book_mut(&mut self) -> &mut crate::model::Notebook {
        &mut self.doc.book
    }

    /// 队列中有请求的单元格。
    pub fn queued(&self) -> BTreeSet<String> {
        self.queue
            .as_ref()
            .map(|q| q.counts.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn has_queue(&self) -> bool {
        self.queue.as_ref().is_some_and(|q| !q.counts.is_empty())
    }

    pub fn is_queued(&self, key: &str) -> bool {
        self.queue
            .as_ref()
            .is_some_and(|q| q.counts.contains_key(key))
    }

    /// 发送关于此标签页的消息，页面已关闭时不发送。
    pub fn send(&self, env: &Env, method: &str, params: Value) {
        if self.closed {
            return;
        }
        let mut map = Map::new();
        map.insert("page".to_owned(), json!("notebook"));
        map.insert("tab".to_owned(), json!(self.tab));
        if let Value::Object(extra) = params {
            map.extend(extra);
        }
        env.send(method, Value::Object(map));
    }

    pub fn state_node(&self) -> Value {
        let node = text(&trf(
            "kernel",
            &[
                ("kernel", &crate::util::clip(&self.kernel, 120)),
                ("state", tr(self.state)),
            ],
        ))
        .with("id", "state");
        if self.state == "dead" {
            node.with("tone", "error")
        } else {
            node.with("muted", true)
        }
    }

    pub fn input_node(&self) -> Value {
        let Some(q) = &self.question else {
            return boxed(Vec::new());
        };
        let label = tr(if q.password {
            "passwordPrompt"
        } else {
            "inputPrompt"
        });
        let field = json!({"type": "input", "id": q.name, "kind": if q.password { "password" } else { "text" }, "value": ""});
        let prompt = if q.prompt.is_empty() {
            label.to_owned()
        } else {
            crate::util::clip(&q.prompt, 2000)
        };
        boxed(vec![
            text(&prompt),
            row(vec![
                field,
                button(&format!("{}.send", q.name), tr("submit")),
                button(&format!("{}.cancel", q.name), tr("cancel")),
            ]),
        ])
        .with("id", "stdin")
        .with("gap", 4)
    }

    /// 为正在运行的单元格中内核的输入请求打开一个提问。没有单元格在运行，或有多个在运行时不提问。
    fn ask(&mut self, env: &mut Env, prompt: &str, password: bool) {
        if self.closed || self.stop || self.session.running.len() != 1 {
            return;
        }
        let key = self
            .session
            .running
            .iter()
            .next()
            .cloned()
            .unwrap_or_default();
        let Some(collector) = self.session.collector_id(&key) else {
            return;
        };
        self.serial += 1;
        let name = format!("{}.stdin{}", self.epoch, self.serial);
        self.answer.clear();
        self.groups.insert(key.clone(), 0);
        self.tails.remove(&key);
        let limits = env.caps.limits;
        let (nodes, controls, inputs, chars) = self.usage;
        let resize = inputs >= limits.inputs
            || controls + 3 > limits.controls
            || nodes + 6 > limits.nodes
            || chars + 2100 > limits.page_text;
        self.question = Some(Question {
            name,
            prompt: prompt.to_owned(),
            password,
            key: key.clone(),
            collector,
            resize,
        });
        let index = self.book().index(&key);
        if resize || !self.visible.contains(&key) {
            if let Some(index) = index {
                let start = self.start;
                if self.show(env, start, false, false, Some(index)).is_err() {
                    env.page_too_large();
                }
            }
        } else {
            self.refresh(env, &BTreeSet::from([key]));
        }
    }

    /// 结束提问。`answer` 是用户提交的内容，取消时为空。
    fn finish_question(&mut self, env: &mut Env, answer: Option<String>) {
        let Some(q) = self.question.take() else {
            return;
        };
        if let Some(answer) = &answer {
            if self.session.collector_id(&q.key) == Some(q.collector) {
                let shown = format!(
                    "{}{}",
                    crate::util::clip(&q.prompt, 2000),
                    if q.password { "" } else { answer.as_str() }
                );
                self.session.collectors.echo(q.collector, &shown);
            }
            if let Some(kernel) = self.session.kernel.as_mut() {
                kernel.send_input_reply(answer);
            }
        }
        self.answer.clear();
        if !self.closed {
            self.tails.remove(&q.key);
            if q.resize {
                let start = self.start;
                if self.show(env, start, false, false, None).is_err() {
                    env.page_too_large();
                }
            } else {
                self.refresh(env, &BTreeSet::from([q.key]));
            }
        }
    }

    /// 处理可能回答当前提问的事件。返回该事件是否属于它。
    fn answer_event(&mut self, env: &mut Env, method: &str, params: &Value) -> bool {
        let Some(q) = &self.question else {
            return false;
        };
        let name = q.name.clone();
        let target = params["id"].as_str().unwrap_or_default();
        if target != name && target != format!("{name}.send") && target != format!("{name}.cancel")
        {
            return false;
        }
        if target == name && matches!(method, "winc/input" | "winc/submit") {
            self.answer = params["value"].as_str().unwrap_or_default().to_owned();
            if method == "winc/submit" {
                let answer = self.answer.clone();
                self.finish_question(env, Some(answer));
            }
        } else if method == "winc/click" && target == format!("{name}.send") {
            let answer = self.answer.clone();
            self.finish_question(env, Some(answer));
        } else if method == "winc/click" && target == format!("{name}.cancel") {
            self.command(env, "interrupt");
        }
        true
    }

    pub fn cancel_input(&mut self, env: &mut Env) {
        if self.question.is_some() {
            self.finish_question(env, None);
        }
    }

    pub fn result_node(&self) -> Value {
        if let Some(key) = &self.failed_cell {
            let Some(index) = self.book().index(key) else {
                return boxed(Vec::new()).with("id", "result");
            };
            let number = (index + 1).to_string();
            let message = if self.cancelled_runs > 0 {
                trf(
                    "queueFailed",
                    &[
                        ("number", &number),
                        ("count", &self.cancelled_runs.to_string()),
                    ],
                )
            } else {
                trf(
                    "runError",
                    &[
                        ("number", &number),
                        ("error", self.result.as_deref().unwrap_or("")),
                    ],
                )
            };
            return row(vec![
                text(&message).with("tone", "error"),
                button("showCell", tr("showCell")),
            ])
            .with("id", "result");
        }
        match &self.result {
            Some(result) if !result.is_empty() => {
                text(result).with("id", "result").with("muted", true)
            }
            _ => boxed(Vec::new()).with("id", "result"),
        }
    }

    pub fn outcome(
        &mut self,
        env: &Env,
        message: Option<String>,
        key: Option<String>,
        cancelled: usize,
    ) {
        self.result = message;
        self.failed_cell = key;
        self.cancelled_runs = cancelled;
        let node = self.result_node();
        self.update(env, "result", node);
    }

    pub fn status_text(&self) -> String {
        let mut prefix = tr(self.state).to_owned();
        if let Some(selected) = &self.selected
            && self.visible.contains(selected)
            && let Some(cell) = self.book().cell(selected)
        {
            let prompt = self.prompt(cell);
            let prompt = if prompt.is_empty() {
                tr(&cell.kind).to_owned()
            } else {
                prompt
            };
            let selected = trf("selected", &[("prompt", &prompt)]);
            prefix = trf(
                "stateSelected",
                &[("state", &prefix), ("selected", &selected)],
            );
        }
        trf(
            "kernel",
            &[
                ("kernel", &crate::util::clip(&self.kernel, 48)),
                ("state", &prefix),
            ],
        )
    }

    /// 内核报告了自己的状态。
    pub fn kernel_status(&mut self, env: &mut Env, state: &str) {
        let known = ["busy", "idle", "restarting", "dead"];
        if self.preparing || !known.contains(&state) {
            return;
        }
        let state = known
            .iter()
            .find(|s| **s == state)
            .copied()
            .unwrap_or("idle");
        self.status(env, state);
        if state == "dead" && !self.closed {
            env.notice("died");
        }
    }

    pub fn status(&mut self, env: &mut Env, state: &'static str) {
        if self.closed || state == self.state {
            return;
        }
        self.state = state;
        self.update_toolbar(env);
        self.report_status(env);
    }

    /// 在此标签页位于前台时，把状态文本告知 Winc。
    pub fn report_status(&self, env: &Env) {
        if env.active != Some(self.tab) {
            return;
        }
        env.send(
            "winc/setStatus",
            json!({"id": "kernel", "text": crate::util::clip(&self.status_text(), 48),
                   "tooltip": self.state_node()["text"]}),
        );
    }

    /// 需要重绘的单元格，稍后进行。
    pub fn changed(&mut self, keys: BTreeSet<String>) {
        if self.closed {
            return;
        }
        self.pending.extend(keys);
        if self.flush_due.is_none() {
            self.flush_due = Some(Instant::now() + FRAME);
        }
    }

    pub fn flush(&mut self, env: &mut Env) {
        self.flush_due = None;
        if self.closed {
            return;
        }
        if self.revision != self.book().rev() {
            self.acknowledge(env, None);
        }
        let keys = std::mem::take(&mut self.pending);
        self.refresh(env, &keys);
    }

    pub fn acknowledge(&mut self, env: &Env, version: Option<u64>) {
        self.revision = self.book().rev();
        self.version = match version {
            Some(v) => self.version.max(v),
            None => self.version + 1,
        };
        self.dirty(env, false);
    }

    pub fn move_to(&mut self, location: Location) {
        self.session.path = location.path.as_deref().map(folder_of);
        self.location = location;
    }

    /// 结束页面。任务停止，内核关闭。
    pub fn close(&mut self, env: &mut Env) {
        self.closed = true;
        self.cancel_input(env);
        self.flush_due = None;
        self.view_close(env);
        self.jobs.clear();
        self.navigation.clear();
        self.navigating = None;
        self.jumping = None;
        self.session.shutdown();
    }

    /// 启动处理事件期间安排的工作：任务和导航。
    pub fn pump(&mut self, env: &mut Env) {
        loop {
            let next = self
                .jobs
                .iter()
                .find(|j| matches!(j.phase, Phase::Scheduled))
                .map(|j| j.id);
            if let Some(id) = next {
                self.begin_job(env, id);
                continue;
            }
            if self.navigating.is_none()
                && let Some(target) = self.navigation.pop_front()
            {
                self.begin_navigation(env, target);
                continue;
            }
            break;
        }
    }

    fn fail(&mut self, env: &mut Env) {
        env.notice("failed");
    }

    // 来自 Winc 的事件

    pub fn activate(&mut self, env: &mut Env, name: &Value) {
        let Some(name) = name.as_str() else {
            return;
        };
        let Some((action, key)) = self.actions.get(name).cloned() else {
            return;
        };
        if action != "activate" || !self.visible.contains(&key) {
            return;
        }
        self.cell_event(env, "edit", &key, "winc/click", &Value::Null);
        if !env.caps.navigation.is_empty() {
            self.navigation.push_back(Reveal { key, at_end: true });
        }
    }

    pub fn event(&mut self, env: &mut Env, method: &str, params: &Value) {
        if self.question.is_some() && self.answer_event(env, method, params) {
            return;
        }
        let name = params["id"].as_str();
        let version = params["version"].as_u64();
        if version.is_some_and(|v| v <= self.last_event) {
            return;
        }
        let before = self.book().rev();
        if let Some(v) = version {
            self.last_event = v;
            self.version = self.version.max(v);
        }
        let epoch_prefix = format!("{}.", self.epoch);
        if let Some(name) = name.filter(|n| {
            method == "winc/input" && n.starts_with(&epoch_prefix) && n.ends_with(".src")
        }) {
            let key = name.split('.').nth(1).unwrap_or_default().to_owned();
            if self.book().contains(&key) {
                self.cell_event(env, "src", &key, method, &params["value"]);
            }
        } else if method == "winc/click"
            && self
                .deleted
                .as_ref()
                .is_some_and(|d| Some(d.0.as_str()) == name)
        {
            if let Some((_, index, cell)) = self.deleted.take() {
                self.confirmation = None;
                let _ = self.book_mut().restore_cell(index, cell);
                let start = self.start;
                if self.show(env, start, false, false, Some(index)).is_err() {
                    env.page_too_large();
                }
            }
        } else if let Some((action, key)) = name.and_then(|n| self.actions.get(n)).cloned() {
            self.cell_event(env, &action, &key, method, &params["value"]);
        } else if method == "winc/click"
            && name.is_some_and(|n| {
                [
                    "add",
                    "addMarkdown",
                    "clearAll",
                    "prevPage",
                    "nextPage",
                    "nextPageEnd",
                    "jump",
                    "choose",
                    "restart",
                    "interrupt",
                    "all",
                    "showCell",
                ]
                .contains(&n)
            })
        {
            self.command(env, name.unwrap_or_default());
        } else {
            self.widget(env, name, method, params);
        }
        if version.is_some() || self.book().rev() != before {
            self.acknowledge(env, version);
        }
    }

    fn widget(&mut self, env: &mut Env, name: Option<&str>, method: &str, params: &Value) {
        let Some(name) = name else {
            return;
        };
        let Some(key) = self
            .native
            .iter()
            .find(|(_, n)| n.events.contains_key(name))
            .map(|(k, _)| k.clone())
        else {
            return;
        };
        let target = self.native[&key].events[name].clone();
        let model = match target {
            Target::Card(card) => {
                if method == "winc/click" {
                    crate::server::open_browser(env, &card);
                }
                return;
            }
            Target::Model(model) => model,
        };
        let property = params["property"].as_str();
        let mut event = if method == "winc/click" {
            "click"
        } else {
            "change"
        };
        if matches!(property, Some("playing" | "repeat")) {
            event = property.unwrap_or(event);
        }
        if method == "winc/input"
            && let Some(native) = self.native.get_mut(&key)
        {
            native.inputs.insert(
                name.to_owned(),
                params["value"].as_str().unwrap_or_default().to_owned(),
            );
        }
        let Self { session, doc, .. } = self;
        let changed = session.widget_event(&doc.book, &model, event, &params["value"]);
        self.changed(changed);
    }

    // 命令

    pub fn command(&mut self, env: &mut Env, action: &str) {
        match action {
            "showCell" => {
                if let Some(key) = self.failed_cell.clone()
                    && let Some(index) = self.book().index(&key)
                {
                    self.groups.insert(key, 0);
                    self.show_or_fail(env, index, false, Some(index));
                }
            }
            "prevPage" if self.start > 0 => {
                let start = self.start;
                if self.show(env, start, false, true, None).is_err() {
                    env.page_too_large();
                }
            }
            "nextPage" | "nextPageEnd" if self.end() < self.book().cells.len() => {
                let end = self.end();
                self.show_or_fail(env, end, false, None);
            }
            "jump" => self.begin_jump(env),
            "add" | "addMarkdown" => {
                let kind = if action == "add" { "code" } else { "markdown" };
                self.structure_changed();
                let at = self.book().cells.len();
                if let Ok(new) = self.book_mut().insert_cell(at, kind, "") {
                    if kind == "markdown" {
                        self.editing.insert(new);
                    }
                    let last = self.book().cells.len() - 1;
                    self.show_or_fail(env, last, false, Some(last));
                }
            }
            "clearAll" => {
                if self.has_queue() || !self.session.running.is_empty() {
                    return;
                }
                for key in self.session.collector_keys() {
                    self.session.forget(&key);
                }
                self.submitted.clear();
                self.book_mut().clear_outputs(None);
                self.groups.clear();
                let keys: BTreeSet<String> = self.visible.iter().cloned().collect();
                self.refresh(env, &keys);
                self.report_status(env);
            }
            "interrupt" => {
                self.stop_queue(env);
                self.cancel_input(env);
                if let Some(kernel) = self.session.kernel.as_mut() {
                    kernel.interrupt();
                }
            }
            "restart" => {
                self.stop_queue(env);
                let previous = self.job;
                if let Some(job) = previous {
                    self.cancel_job(env, job);
                }
                self.job = Some(self.new_job(env, JobKind::Restart, previous));
            }
            "choose" => {
                if self
                    .job
                    .is_some_and(|j| self.jobs.iter().any(|x| x.id == j))
                {
                    env.notice("waiting");
                } else {
                    self.job = Some(self.new_job(env, JobKind::Choose, None));
                }
            }
            "all" => {
                let cells: Vec<(String, String)> = self
                    .book()
                    .cells
                    .iter()
                    .filter(|c| c.kind == "code")
                    .map(|c| (c.key.clone(), c.source.clone()))
                    .collect();
                self.run(env, &cells, false, true);
            }
            _ => {}
        }
    }

    pub fn show_or_fail(
        &mut self,
        env: &mut Env,
        start: usize,
        backwards: bool,
        focus: Option<usize>,
    ) {
        if self.show(env, start, false, backwards, focus).is_err() {
            env.page_too_large();
        }
    }

    /// 修改单元格的类型，会丢失输出或附件时先询问。
    fn convert(&mut self, env: &mut Env, key: &str, kind: &str, confirmed: bool) {
        let Some(cell) = self.book().cell(key) else {
            return;
        };
        let index = self.book().index(key).unwrap_or(0);
        let lossy = !cell.outputs.is_empty()
            || !cell.execution_count.is_null()
            || (kind == "code" && cell.attachments.as_ref().is_some_and(|a| !a.is_empty()));
        if self.session.running.contains(key) {
            env.notice("waiting");
            self.replace(env, key);
        } else if !confirmed && lossy {
            self.serial += 1;
            self.confirmation = Some((key.to_owned(), kind.to_owned(), self.serial));
            let start = self.start;
            self.show_or_fail(env, start, false, Some(index));
        } else {
            self.structure_changed();
            self.session.forget(key);
            self.submitted.remove(key);
            let _ = self.book_mut().set_kind(key, kind);
            self.editing.insert(key.to_owned());
            let start = self.start;
            self.show_or_fail(env, start, false, Some(index));
        }
    }

    pub fn cell_event(
        &mut self,
        env: &mut Env,
        action: &str,
        key: &str,
        method: &str,
        value: &Value,
    ) {
        let Some(index) = self.book().index(key) else {
            return;
        };
        if action == "menu" && method == "winc/change" {
            let Some((menu, actions)) = self.menus.get(key).cloned() else {
                return;
            };
            self.update(env, menu["id"].as_str().unwrap_or_default(), menu.clone());
            if let Some(n) = value
                .as_i64()
                .filter(|n| *n > 0 && (*n as usize) < actions.len())
            {
                self.cell_event(env, actions[n as usize], key, "winc/click", &Value::Null);
            }
        } else if action == "src" && matches!(method, "winc/input" | "winc/submit") {
            let Some(value) = value.as_str() else {
                return;
            };
            if method == "winc/input"
                && self.visible.contains(key)
                && self.selected.as_deref() != Some(key)
            {
                self.advance(env, index, None);
            }
            let Some(cell) = self.book().cell(key) else {
                return;
            };
            let kind = cell.kind.clone();
            let cell_source = cell.source.clone();
            let mut value = value.to_owned();
            if value != editor_source(&cell_source) {
                if cell_source.contains("\r\n") && !cell_source.replace("\r\n", "").contains('\n') {
                    value = value.replace('\n', "\r\n");
                }
                let submitted = self.submitted.get(key).cloned();
                let changed = Some(&cell_source) != submitted.as_ref();
                self.book_mut().set_source(key, &value);
                if let Some(submitted) = submitted
                    && changed != (value != submitted)
                {
                    self.refresh(env, &BTreeSet::from([key.to_owned()]));
                }
            }
            if method == "winc/submit" {
                if kind == "code" {
                    let source = self
                        .book()
                        .cell(key)
                        .map(|c| c.source.clone())
                        .unwrap_or_default();
                    self.run(env, &[(key.to_owned(), source)], true, false);
                } else if kind == "markdown" {
                    self.editing.remove(key);
                    self.replace(env, key);
                }
            }
        } else if action == "kind" && method == "winc/change" {
            if let Some(n) = value
                .as_i64()
                .filter(|n| (0..KINDS.len() as i64).contains(n))
            {
                let kind = KINDS[n as usize];
                if self.book().cell(key).is_some_and(|c| c.kind != kind) {
                    self.convert(env, key, kind, false);
                }
            }
        } else if method == "winc/click" {
            self.click_action(env, action, key, index);
        }
    }

    fn click_action(&mut self, env: &mut Env, action: &str, key: &str, index: usize) {
        match action {
            "confirm" | "cancel" => {
                if let Some((k, kind, _)) = self.confirmation.clone()
                    && k == key
                {
                    self.confirmation = None;
                    if action == "confirm" {
                        self.convert(env, key, &kind, true);
                    } else {
                        self.replace(env, key);
                    }
                }
            }
            "selectCell" => self.advance(env, index, None),
            "run" | "next" => {
                let source = self
                    .book()
                    .cell(key)
                    .map(|c| c.source.clone())
                    .unwrap_or_default();
                self.run(env, &[(key.to_owned(), source)], action == "next", false);
            }
            "edit" | "preview" => {
                if action == "edit" {
                    self.editing.insert(key.to_owned());
                } else {
                    self.editing.remove(key);
                }
                self.replace(env, key);
            }
            "copy" => {
                let outputs: Vec<Value> = {
                    let Self { session, doc, .. } = self;
                    session
                        .outputs(&doc.book, key)
                        .iter()
                        .filter(|o| o.is_object())
                        .cloned()
                        .collect()
                };
                self.begin_copy(env, outputs);
            }
            "showText" | "foldText" => {
                if action == "showText" {
                    self.expanded.insert(key.to_owned());
                } else {
                    self.expanded.remove(key);
                }
                self.refresh(env, &BTreeSet::from([key.to_owned()]));
            }
            "load" | "hide" | "older" | "newer" | "clear" => {
                if action == "clear" {
                    if self.is_queued(key) || self.session.running.contains(key) {
                        return;
                    }
                    self.session.forget(key);
                    self.submitted.remove(key);
                    self.book_mut().clear_outputs(Some(key));
                }
                let group = self.groups.get(key).copied().unwrap_or(0);
                let next = match action {
                    "hide" => -1,
                    "older" => group + 1,
                    "newer" => (group - 1).max(0),
                    _ => 0,
                };
                self.groups.insert(key.to_owned(), next);
                self.refresh(env, &BTreeSet::from([key.to_owned()]));
                if action == "clear" {
                    self.report_status(env);
                }
            }
            "before" | "after" | "afterMarkdown" => {
                let target = if action == "before" { index } else { index + 1 };
                self.structure_changed();
                let kind = if action == "afterMarkdown" {
                    "markdown"
                } else {
                    "code"
                };
                if let Ok(new) = self.book_mut().insert_cell(target, kind, "") {
                    if kind == "markdown" {
                        self.editing.insert(new);
                    }
                    let start = self.start;
                    self.show_or_fail(env, start, false, Some(target));
                }
            }
            "delete" => {
                if self.session.running.contains(key) {
                    env.notice("waiting");
                    return;
                }
                self.session.forget(key);
                self.structure_changed();
                self.serial += 1;
                let name = self.name(key, &format!("undo{}", self.serial));
                if let Some(cell) = self.book_mut().delete_cell(key) {
                    self.deleted = Some((name, index, cell));
                }
                self.editing.remove(key);
                self.groups.remove(key);
                let start = self.start;
                self.show_or_fail(env, start, false, None);
            }
            "up" | "down" => {
                let target = if action == "down" {
                    index + 1
                } else {
                    index.wrapping_sub(1)
                };
                if target < self.book().cells.len() {
                    self.structure_changed();
                    let _ = self.book_mut().move_cell(key, target);
                    let start = self.start.min(target);
                    self.show_or_fail(env, start, false, Some(target));
                }
            }
            _ => {}
        }
    }

    fn begin_copy(&mut self, env: &mut Env, outputs: Vec<Value>) {
        let tab = self.tab;
        let events = env.events.clone();
        std::thread::spawn(move || {
            let result = match output_text(&outputs) {
                None => "noText",
                Some(text) => copy_to_clipboard(&text),
            };
            if let Some(events) = events {
                let _ = events.send(Event::Copied { tab, result });
            }
        });
    }

    pub fn copied(&mut self, env: &Env, result: &str) {
        if !self.closed {
            let level = if result == "copied" { "info" } else { "error" };
            env.send(
                "winc/notify",
                json!({"level": level, "message": tr(result)}),
            );
        }
    }

    // 向 Winc 询问

    fn begin_jump(&mut self, env: &mut Env) {
        let id = env.request(
            "winc/showInput",
            json!({"title": tr("jump")}),
            Cont::Jump(self.tab),
        );
        self.jumping = Some(id);
    }

    pub fn jump_answer(&mut self, env: &mut Env, id: u64, answer: Answer) {
        if self.jumping != Some(id) {
            return;
        }
        self.jumping = None;
        match answer {
            Answer::Ok(reply) => {
                let value = reply["value"].as_str().unwrap_or_default();
                let total = self.book().cells.len();
                if !value.is_empty()
                    && value.chars().all(|c| c.is_ascii_digit())
                    && value.len() < 10
                    && let Ok(n) = value.parse::<usize>()
                    && (1..=total).contains(&n)
                {
                    self.show_or_fail(env, n - 1, false, Some(n - 1));
                }
            }
            _ => self.fail(env),
        }
    }

    // 放置光标

    fn begin_navigation(&mut self, env: &mut Env, target: Reveal) {
        if !self.visible.contains(&target.key) {
            return;
        }
        let params = json!({"page": "notebook", "tab": self.tab});
        if env.caps.navigation.contains("winc/reveal") {
            let card = self.name(&target.key, "cell");
            let mut p = params;
            p["id"] = json!(card);
            let id = env.request("winc/reveal", p, Cont::Navigate(self.tab));
            self.navigating = Some(Navigation {
                target,
                step: NavStep::Reveal(id),
            });
            return;
        }
        self.navigating = Some(Navigation {
            target,
            step: NavStep::Reveal(0),
        });
        self.navigation_step(env, true);
    }

    /// 发送进行中目标的聚焦请求，仍适用时发送，否则结束该目标。
    fn navigation_step(&mut self, env: &mut Env, after_reveal: bool) {
        let Some(nav) = self.navigating.take() else {
            return;
        };
        if !after_reveal {
            return;
        }
        let editor = self.name(&nav.target.key, "src");
        if env.caps.navigation.contains("winc/focus") && self.actions.contains_key(&editor) {
            let cell_source_empty = self
                .book()
                .cell(&nav.target.key)
                .is_none_or(|c| c.source.is_empty());
            let at = if nav.target.at_end || !cell_source_empty {
                "end"
            } else {
                "start"
            };
            let params = json!({"page": "notebook", "tab": self.tab, "id": editor, "at": at});
            let id = env.request("winc/focus", params, Cont::Navigate(self.tab));
            self.navigating = Some(Navigation {
                target: nav.target,
                step: NavStep::Focus(id),
            });
        }
    }

    pub fn navigation_answer(&mut self, env: &mut Env, id: u64, answer: Answer) {
        let Some(nav) = &self.navigating else {
            return;
        };
        let expected = match nav.step {
            NavStep::Reveal(r) | NavStep::Focus(r) => r,
        };
        if expected != id {
            return;
        }
        // 切换到其他标签页或正在用输入法组字时，焦点保持不变。
        let failed = match answer {
            Answer::Ok(_) | Answer::Failure(-32010) => false,
            Answer::Failure(_) | Answer::Timeout => true,
        };
        let was_reveal = matches!(nav.step, NavStep::Reveal(_));
        if failed {
            self.navigating = None;
            self.fail(env);
            return;
        }
        self.navigation_step(env, was_reveal);
    }

    // 内核

    /// 确保有内核在运行。能立即确定时返回 `Some(ok)`，任务需要等待内核时返回 `None`。
    fn ensure_kernel(&mut self, env: &mut Env, restart: bool) -> Option<bool> {
        if self.session.kernel.is_some() && self.state != "dead" && !restart {
            return Some(true);
        }
        self.preparing = true;
        self.status(env, if restart { "restarting" } else { "starting" });
        if restart && self.session.kernel.is_some() {
            let failed = match self.session.kernel.as_mut().map(Kernel::restart) {
                Some(Ok(ids)) => ids,
                _ => {
                    return Some(self.ensure_failed(env));
                }
            };
            for id in failed {
                self.execution_done(env, &id, Err(Died));
            }
            self.set_ensure_step(Step::Restarting, restart);
            return None;
        }
        if self.session.kernel.is_some() {
            let changed = self.session.shutdown();
            self.changed(changed);
        }
        self.specs = spec::list();
        let name = self.kernel.clone();
        if !self.specs.contains_key(&name) {
            self.status(env, "dead");
            env.notice(if self.kernel == "python3" {
                "pythonMissing"
            } else {
                "missing"
            });
            self.preparing = false;
            return Some(false);
        }
        let Some(spec) = spec::find_all().remove(&name) else {
            return Some(self.ensure_failed(env));
        };
        let cwd = self.session.path.clone();
        env.kernel_serial += 1;
        self.kernel_serial = env.kernel_serial;
        let transport = (env.spawn_kernel)(self.tab, self.kernel_serial, Launch { spec, cwd });
        self.session.kernel = Some(Kernel::new(transport));
        self.set_ensure_step(Step::Starting, restart);
        None
    }

    fn set_ensure_step(&mut self, step: Step, restart: bool) {
        let Some(id) = self.job else {
            return;
        };
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.phase = Phase::Ensure(Ensure { restart, step });
        }
    }

    /// 内核无法启动。返回 false。
    fn ensure_failed(&mut self, env: &mut Env) -> bool {
        self.status(env, "dead");
        env.notice("unavailable");
        self.preparing = false;
        false
    }

    /// 内核在任务等待的启动或重启之后作出了应答。
    fn kernel_ready(&mut self, env: &mut Env, job: u64, restart: bool) {
        if restart {
            let changed = self.session.reset_live();
            self.changed(changed);
        }
        let is_python = self
            .specs
            .get(&self.kernel)
            .is_some_and(|s| s.language == "python");
        let message = if is_python {
            self.session
                .kernel
                .as_mut()
                .map(|k| k.execute(&setup::code(), true, false, false))
        } else {
            None
        };
        match message {
            Some(Ok(id)) => {
                if let Some(j) = self.jobs.iter_mut().find(|j| j.id == job) {
                    j.phase = Phase::Ensure(Ensure {
                        restart,
                        step: Step::Setup(id),
                    });
                }
            }
            Some(Err(_)) => {
                let ok = self.ensure_failed(env);
                self.ensure_done(env, job, ok);
            }
            None => self.ensure_finished(env, job),
        }
    }

    fn ensure_finished(&mut self, env: &mut Env, job: u64) {
        self.status(env, "idle");
        self.preparing = false;
        self.ensure_done(env, job, true);
    }

    /// 任务的内核工作已结束，任务继续。
    fn ensure_done(&mut self, env: &mut Env, job: u64, ok: bool) {
        let kind = self
            .jobs
            .iter()
            .find(|j| j.id == job)
            .map(|j| matches!(j.kind, JobKind::Execute(_)));
        match kind {
            Some(true) => {
                if ok {
                    self.run_next(env, job);
                } else {
                    self.finish_execute(env, job);
                }
            }
            Some(false) => self.finish_job(env, job),
            None => {}
        }
    }

    /// 此页面内核的一个事件。
    pub fn kernel_event(&mut self, env: &mut Env, serial: u64, event: kernel::Event) {
        if serial != self.kernel_serial || self.session.kernel.is_none() {
            return;
        }
        match event {
            kernel::Event::Iopub(msg) => self.iopub(env, &msg),
            kernel::Event::Shell(msg) => {
                let done = self
                    .session
                    .kernel
                    .as_mut()
                    .and_then(|k| k.shell_reply(&msg));
                if let Some((id, reply)) = done {
                    self.execution_done(env, &id, Ok(reply));
                }
            }
            kernel::Event::Stdin(msg) => {
                if msg.msg_type == "input_request" {
                    self.cancel_input(env);
                    let prompt = crate::util::show(&msg.content["prompt"]);
                    let prompt = if msg.content.get("prompt").is_none() {
                        String::new()
                    } else {
                        prompt
                    };
                    let password = crate::util::truthy(&msg.content["password"]);
                    self.ask(env, &prompt, password);
                }
            }
            kernel::Event::Ready => self.ready(env),
            kernel::Event::Failed(reason) => {
                eprintln!("{}: {reason}", tr("unavailable"));
                self.kernel_failed(env);
            }
            kernel::Event::Dead => {
                let Some(kernel) = self.session.kernel.as_mut() else {
                    return;
                };
                if kernel.is_locked() || kernel.is_closed() {
                    return;
                }
                let failed = kernel.mark_dead();
                self.cancel_input(env);
                self.kernel_status(env, "dead");
                for id in failed {
                    self.execution_done(env, &id, Err(Died));
                }
            }
        }
    }

    fn ready(&mut self, env: &mut Env) {
        let waiting = self.jobs.iter().find_map(|j| match &j.phase {
            Phase::Ensure(Ensure {
                restart,
                step: Step::Starting | Step::Restarting,
            }) => Some((j.id, *restart)),
            _ => None,
        });
        if let Some(kernel) = self.session.kernel.as_mut() {
            kernel.ready();
        }
        if let Some((job, restart)) = waiting {
            self.kernel_ready(env, job, restart);
        }
    }

    fn kernel_failed(&mut self, env: &mut Env) {
        let waiting = self.jobs.iter().find_map(|j| match &j.phase {
            Phase::Ensure(Ensure {
                step: Step::Starting | Step::Restarting,
                ..
            }) => Some(j.id),
            _ => None,
        });
        let failed = self
            .session
            .kernel
            .as_mut()
            .map(Kernel::mark_dead)
            .unwrap_or_default();
        for id in failed {
            self.execution_done(env, &id, Err(Died));
        }
        if let Some(job) = waiting {
            let ok = self.ensure_failed(env);
            self.ensure_done(env, job, ok);
        }
    }

    fn iopub(&mut self, env: &mut Env, msg: &Msg) {
        let state = (msg.msg_type == "status")
            .then(|| msg.content["execution_state"].as_str().map(str::to_owned))
            .flatten();
        if let Some(state) = &state
            && self
                .session
                .kernel
                .as_mut()
                .is_some_and(|k| k.report(state))
        {
            self.kernel_status(env, state);
        }
        let changed = {
            let Self { session, doc, .. } = self;
            session.iopub(&mut doc.book, msg)
        };
        if !changed.is_empty() {
            self.changed(changed);
        }
        if state.as_deref() == Some("idle")
            && let Some(parent) = &msg.parent_id
            && let Some((id, reply)) = self.session.kernel.as_mut().and_then(|k| k.idle(parent))
        {
            self.execution_done(env, &id, Ok(reply));
        }
    }

    /// 一次执行以应答结束，或因内核消失而结束。
    fn execution_done(&mut self, env: &mut Env, msg_id: &str, result: Result<Value, Died>) {
        let Some(job) = self.jobs.iter().find_map(|j| match &j.phase {
            Phase::Run { msg_id: m, .. } if m == msg_id => Some(j.id),
            Phase::Ensure(Ensure {
                step: Step::Setup(m),
                ..
            }) if m == msg_id => Some(j.id),
            _ => None,
        }) else {
            return;
        };
        let is_setup = matches!(
            self.jobs.iter().find(|j| j.id == job).map(|j| &j.phase),
            Some(Phase::Ensure(_))
        );
        if is_setup {
            match result {
                Ok(reply) => {
                    if reply["status"] != "ok" {
                        env.notice("setupFailed");
                    }
                    self.ensure_finished(env, job);
                }
                Err(Died) => {
                    let ok = self.ensure_failed(env);
                    self.ensure_done(env, job, ok);
                }
            }
            return;
        }
        let Some(Phase::Run {
            key,
            source,
            collector,
            ..
        }) = self
            .jobs
            .iter_mut()
            .find(|j| j.id == job)
            .map(|j| std::mem::replace(&mut j.phase, Phase::Scheduled))
        else {
            return;
        };
        match result {
            Ok(reply) => {
                let Self { session, doc, .. } = self;
                let current = session.finish_run(&mut doc.book, &key, collector, &reply);
                if current {
                    self.changed(BTreeSet::from([key.clone()]));
                }
                self.run_replied(env, job, &key, &source, Some(reply));
            }
            Err(Died) => {
                if self.session.collector_id(&key) == Some(collector) {
                    self.session.forget(&key);
                    self.changed(BTreeSet::from([key]));
                }
                if self.state != "dead" {
                    self.kernel_status(env, "dead");
                }
                self.finish_execute(env, job);
            }
        }
    }

    // 队列

    pub fn stop_queue(&mut self, env: &mut Env) {
        self.stop = true;
        self.cancel_input(env);
        if self.queue.is_some() {
            let visible: BTreeSet<String> = self
                .queued()
                .into_iter()
                .filter(|k| self.visible.contains(k))
                .collect();
            self.pending.extend(visible);
            self.queue = None;
            self.outcome(env, Some(tr("interrupted").to_owned()), None, 0);
            self.update_toolbar(env);
            self.flush(env);
        }
    }

    /// 把单元格加入执行队列。
    pub fn run(&mut self, env: &mut Env, cells: &[(String, String)], advance: bool, run_all: bool) {
        if cells.is_empty() {
            if run_all && self.queue.is_none() {
                self.outcome(env, Some(tr("completed").to_owned()), None, 0);
            }
            return;
        }
        let mut starting: Option<String> = None;
        if self.queue.is_none() {
            if self.result.as_deref().is_some_and(|r| !r.is_empty()) {
                self.outcome(env, None, None, 0);
            }
            let previous = self.job.filter(|j| self.jobs.iter().any(|x| x.id == *j));
            if previous.is_none() && self.session.kernel.is_some() && self.state == "idle" {
                starting = Some(cells[0].0.clone());
            }
            self.queue_serial += 1;
            self.queue = Some(RunQueue::default());
            let id = self.new_job(env, JobKind::Execute(self.queue_serial), previous);
            self.job = Some(id);
        }
        let mut added = self
            .queue
            .as_mut()
            .map(|q| q.append(cells, run_all))
            .unwrap_or_default();
        if advance {
            // 切换卡片时，已提交单元格的提示符和菜单也要更新。
            if self.is_compact(env)
                && let Some(selected) = &self.selected
            {
                added.remove(selected);
            }
            let last = &cells[cells.len() - 1].0;
            let target = self.book().index(last).map_or(0, |i| i + 1);
            if target == self.book().cells.len() {
                self.structure_changed();
                let _ = self.book_mut().insert_cell(target, "code", "");
            }
            self.advance(env, target, starting.as_deref());
            if !env.caps.navigation.is_empty()
                && let Some(cell) = self.book().cells.get(target)
            {
                let key = cell.key.clone();
                self.navigation.push_back(Reveal { key, at_end: false });
            }
        }
        self.prompts(env, &added);
        let refresh: Vec<String> = added
            .iter()
            .filter(|k| self.visible.contains(k))
            .cloned()
            .collect();
        for key in refresh {
            self.refresh_menu(env, &key);
        }
        self.update_toolbar(env);
    }

    // 任务

    fn new_job(&mut self, _env: &mut Env, kind: JobKind, previous: Option<u64>) -> u64 {
        self.job_serial += 1;
        let id = self.job_serial;
        self.jobs.push(Job {
            id,
            kind,
            previous,
            phase: Phase::Scheduled,
        });
        id
    }

    /// 执行任务所处理的队列。
    fn queue_of(&self, id: u64) -> Option<u64> {
        self.jobs
            .iter()
            .find(|j| j.id == id)
            .and_then(|j| match j.kind {
                JobKind::Execute(q) => Some(q),
                _ => None,
            })
    }

    fn job_done(&self, id: u64) -> bool {
        !self.jobs.iter().any(|j| j.id == id)
    }

    fn begin_job(&mut self, env: &mut Env, id: u64) {
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else {
            return;
        };
        let previous = job.previous;
        if let Some(prev) = previous.filter(|p| !self.job_done(*p)) {
            if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                job.phase = Phase::Waiting(prev);
            }
            return;
        }
        self.start_job(env, id);
    }

    fn start_job(&mut self, env: &mut Env, id: u64) {
        let Some(kind) = self.jobs.iter().find(|j| j.id == id).map(|j| match j.kind {
            JobKind::Execute(q) => (0, q),
            JobKind::Restart => (1, 0),
            JobKind::Choose => (2, 0),
        }) else {
            return;
        };
        match kind {
            (0, queue) => {
                if self.queue.is_none() || self.queue_serial != queue {
                    self.finish_execute(env, id);
                    return;
                }
                self.stop = false;
                match self.ensure_kernel(env, false) {
                    Some(true) => self.run_next(env, id),
                    Some(false) => self.finish_execute(env, id),
                    None => {}
                }
            }
            (1, _) => {
                if self.ensure_kernel(env, true).is_some() {
                    self.finish_job(env, id);
                }
            }
            _ => self.begin_choose(env, id),
        }
    }

    /// 移除一个任务，并让等待它的任务继续。
    fn finish_job(&mut self, env: &mut Env, id: u64) {
        self.jobs.retain(|j| j.id != id);
        let waiting: Vec<u64> = self
            .jobs
            .iter()
            .filter(|j| matches!(j.phase, Phase::Waiting(p) if p == id))
            .map(|j| j.id)
            .collect();
        for w in waiting {
            self.start_job(env, w);
        }
    }

    /// 像取消的任务那样停止一个任务，并停止它所等待的任务。
    pub fn cancel_job(&mut self, env: &mut Env, id: u64) {
        let Some(job) = self.jobs.iter().find(|j| j.id == id) else {
            return;
        };
        let queue = match job.kind {
            JobKind::Execute(q) => Some(q),
            _ => None,
        };
        match &job.phase {
            Phase::Scheduled => {
                self.jobs.retain(|j| j.id != id);
                return;
            }
            Phase::Waiting(prev) => {
                let prev = *prev;
                self.cancel_job(env, prev);
            }
            Phase::Run { key, collector, .. } => {
                let (key, collector) = (key.clone(), *collector);
                if self.session.collector_id(&key) == Some(collector) {
                    self.session.forget(&key);
                    self.changed(BTreeSet::from([key]));
                }
            }
            Phase::Ensure(_) => {
                self.preparing = false;
            }
            Phase::Pick { request, .. } => {
                let request = *request;
                env.withdraw(request);
                self.preparing = false;
            }
        }
        if let Some(q) = queue {
            if !self.closed && self.queue.is_some() && self.queue_serial == q {
                self.outcome(env, Some(tr("interrupted").to_owned()), None, 0);
            }
            self.finish_execute(env, id);
        } else {
            self.finish_job(env, id);
        }
    }

    /// 执行任务的结束。
    fn finish_execute(&mut self, env: &mut Env, id: u64) {
        let queue = self
            .jobs
            .iter()
            .find(|j| j.id == id)
            .and_then(|j| match j.kind {
                JobKind::Execute(q) => Some(q),
                _ => None,
            });
        if let Some(q) = queue
            && self.queue.is_some()
            && self.queue_serial == q
        {
            let visible: BTreeSet<String> = self
                .queued()
                .into_iter()
                .filter(|k| self.visible.contains(k))
                .collect();
            self.pending.extend(visible);
            self.queue = None;
        }
        self.update_toolbar(env);
        self.flush(env);
        self.report_status(env);
        self.finish_job(env, id);
    }

    /// 取出队列中下一个已提交的单元格并发给内核。
    fn run_next(&mut self, env: &mut Env, id: u64) {
        let Some(q) = self.queue_of(id) else {
            return;
        };
        if self.queue.is_none() || self.queue_serial != q {
            self.finish_execute(env, id);
            return;
        }
        let Some((key, source)) = self.queue.as_mut().and_then(|queue| queue.jobs.pop_front())
        else {
            if self.queue.as_ref().is_some_and(|queue| queue.run_all) {
                self.outcome(env, Some(tr("completed").to_owned()), None, 0);
            }
            self.finish_execute(env, id);
            return;
        };
        let Some((cell_source, cell_kind)) = self
            .book()
            .cell(&key)
            .map(|c| (c.source.clone(), c.kind.clone()))
        else {
            self.outcome(env, Some(tr("queueRemoved").to_owned()), None, 0);
            self.finish_execute(env, id);
            return;
        };
        if cell_source != source || cell_kind != "code" {
            let number = (self.book().index(&key).unwrap_or(0) + 1).to_string();
            self.outcome(
                env,
                Some(trf("queueChanged", &[("number", &number)])),
                None,
                0,
            );
            self.finish_execute(env, id);
            return;
        }
        self.groups.remove(&key);
        self.expanded.remove(&key);
        let code = cell_source;
        let sent = self
            .session
            .kernel
            .as_mut()
            .map(|k| k.execute(&code, false, true, true));
        match sent {
            Some(Ok(msg_id)) => {
                let collector = self.session.bind(&key, &msg_id);
                self.changed(BTreeSet::from([key.clone()]));
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    job.phase = Phase::Run {
                        key,
                        source,
                        msg_id,
                        collector,
                    };
                }
            }
            _ => {
                // 内核已不在：单元格失去实时输出，队列结束。
                self.session.forget(&key);
                self.changed(BTreeSet::from([key]));
                if self.state != "dead" {
                    self.kernel_status(env, "dead");
                }
                self.finish_execute(env, id);
            }
        }
    }

    /// 单元格的应答到达。
    fn run_replied(
        &mut self,
        env: &mut Env,
        id: u64,
        key: &str,
        source: &str,
        reply: Option<Value>,
    ) {
        let Some(q) = self.queue_of(id) else {
            return;
        };
        if let Some(queue) = self.queue.as_mut()
            && self.queue_serial == q
        {
            queue.finish(key);
        }
        if self.session.has_collector(key) {
            self.submitted.insert(key.to_owned(), source.to_owned());
        }
        if self.queue.is_none() || self.queue_serial != q {
            self.finish_execute(env, id);
            return;
        }
        let ok = reply.as_ref().is_some_and(|r| r["status"] == "ok");
        if !ok {
            let (run_all, left) = self
                .queue
                .as_ref()
                .map_or((false, 0), |queue| (queue.run_all, queue.jobs.len()));
            if run_all || left > 0 {
                let error = reply
                    .as_ref()
                    .and_then(|r| r["ename"].as_str())
                    .filter(|e| !e.is_empty())
                    .map_or_else(|| tr("failed").to_owned(), str::to_owned);
                self.outcome(
                    env,
                    Some(error),
                    Some(key.to_owned()),
                    if run_all { 0 } else { left },
                );
            }
            self.finish_execute(env, id);
            return;
        }
        self.run_next(env, id);
    }

    // 选择内核

    fn begin_choose(&mut self, env: &mut Env, id: u64) {
        self.specs = spec::list();
        let mut names: Vec<String> = self.specs.keys().take(1000).cloned().collect();
        if names.is_empty() {
            env.notice("noKernels");
            self.finish_job(env, id);
            return;
        }
        if self.specs.contains_key(&self.kernel) && !names.contains(&self.kernel) {
            let last = names.len() - 1;
            names[last] = self.kernel.clone();
        }
        let items: Vec<Value> = names
            .iter()
            .map(|k| {
                let info = &self.specs[k];
                json!({"label": crate::util::clip(&info.display_name, 200), "detail": crate::util::clip(k, 200)})
            })
            .collect();
        let mut params = json!({"title": tr("choose"), "items": items});
        if let Some(at) = names.iter().position(|n| *n == self.kernel) {
            params["selected"] = json!(at);
        }
        let request = env.request("winc/showPick", params, Cont::Pick(self.tab));
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.phase = Phase::Pick { request, names };
        }
    }

    pub fn pick_answer(&mut self, env: &mut Env, request: u64, answer: Answer) {
        let Some((job, names)) = self.jobs.iter().find_map(|j| match &j.phase {
            Phase::Pick { request: r, names } if *r == request => Some((j.id, names.clone())),
            _ => None,
        }) else {
            return;
        };
        match answer {
            Answer::Ok(reply) => {
                let picked = reply["index"]
                    .as_u64()
                    .and_then(|i| names.get(i as usize))
                    .cloned();
                match (&reply["index"], picked) {
                    (Value::Null, _) => {}
                    (_, None) => env.notice("pickerFailed"),
                    (_, Some(name)) if name == self.kernel => {}
                    (_, Some(name)) => {
                        self.preparing = true;
                        let changed = self.session.shutdown();
                        self.changed(changed);
                        self.language = self
                            .specs
                            .get(&name)
                            .map(|s| s.language.clone())
                            .unwrap_or_default();
                        self.kernel = name;
                        self.state = "off";
                        self.update_toolbar(env);
                        let start = self.start;
                        self.show_or_fail(env, start, false, None);
                    }
                }
            }
            Answer::Failure(-32008) => env.notice("pickerBusy"),
            _ => env.notice("pickerFailed"),
        }
        self.preparing = false;
        self.finish_job(env, job);
    }
}
