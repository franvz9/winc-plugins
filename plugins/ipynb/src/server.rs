//! 为 Winc 提供服务：标签页、文件的版本，以及进行中的请求。

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use winc_plugin::{Id, Incoming, RpcError, wire};

use crate::cell::NotebookError;
use crate::document::{Cursor, Document, OpenError, Snapshot};
use crate::env::{Answer, Cont, Env, Event};
use crate::lang::{select, tr, trf};
use crate::native::{NodeExt, text};
use crate::nodes::WebCard;
use crate::page::{Location, Page};
use crate::util;

const SAVE_TIMEOUT: Duration = Duration::from_secs(59);

/// 带有插件协议错误码的失败。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure(pub i32);

/// 消息指明的位置：路径和远程文件二者恰有其一。
pub fn location(p: &Value) -> Result<Location, Failure> {
    let path = p.get("path").filter(|v| !v.is_null());
    let remote = p.get("remote").filter(|v| !v.is_null());
    if path.is_some() == remote.is_some() {
        return Err(Failure(-32602));
    }
    Ok(Location {
        path: path.map(util::show),
        remote: remote.cloned(),
    })
}

/// 正在从 Winc 读取的 notebook。
struct Open {
    target: Option<Location>,
    data: Vec<u8>,
    total: Option<usize>,
    request: Option<u64>,
    failure: Option<Failure>,
}

/// 正在发送给 Winc 的一次保存。
struct Save {
    tab: u64,
    epoch: u64,
    token: Id,
    original: Location,
    target: Location,
    save_token: String,
    version: u64,
    snapshot: Snapshot,
    cursor: Cursor,
    offset: usize,
    total: usize,
    request: Option<u64>,
    deadline: Instant,
    chunk_len: usize,
}

pub struct Server {
    pub env: Env,
    pub pages: HashMap<u64, Page>,
    opening: HashMap<u64, Open>,
    reading: Option<u64>,
    read_queue: VecDeque<u64>,
    writing: Option<Save>,
    write_queue: VecDeque<Save>,
}

impl Server {
    pub fn new(env: Env) -> Self {
        Self {
            env,
            pages: HashMap::new(),
            opening: HashMap::new(),
            reading: None,
            read_queue: VecDeque::new(),
            writing: None,
            write_queue: VecDeque::new(),
        }
    }

    fn initialise(&mut self, p: &Value) {
        select(p["locale"].as_str().unwrap_or("en-US"));
        self.env.caps = crate::env::Caps::from_init(p);
    }

    fn failure(&self, code: i32, default: &str) -> String {
        let name = match code {
            -32001 => {
                if default == "read" {
                    "size"
                } else {
                    "saveSize"
                }
            }
            -32011 => {
                if default == "read" {
                    "readConflict"
                } else {
                    "conflict"
                }
            }
            -32002 => "stale",
            _ => default,
        };
        trf(
            name,
            &[("size", &(self.env.caps.file_limit >> 20).to_string())],
        )
    }

    fn error(&self, id: &Id, code: i32, default: &str) {
        let message = self.failure(code, default);
        self.env.link.respond(
            id,
            Err(RpcError::from_value(
                json!({"code": code, "message": message}),
            )),
        );
    }

    fn status(&self) {
        let item = match self.env.active.and_then(|t| self.pages.get(&t)) {
            Some(page) => {
                json!({"id": "kernel", "text": crate::util::clip(&page.status_text(), 48),
                "tooltip": page.state_node()["text"]})
            }
            None => json!({"id": "kernel", "text": null}),
        };
        self.env.send("winc/setStatus", item);
    }

    /// 最早需要有事发生的时刻。
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut due: Vec<Instant> = Vec::new();
        due.extend(self.pages.values().filter_map(|p| p.flush_due));
        due.extend(self.env.images.due);
        due.extend(self.env.next_request_deadline());
        due.extend(self.writing.iter().map(|s| s.deadline));
        due.extend(self.write_queue.iter().map(|s| s.deadline));
        due.into_iter().min()
    }

    /// 运行 `step`。其中的 panic 只记录并提示，不会使服务停止。
    fn guarded(&mut self, step: impl FnOnce(&mut Self)) {
        if catch_unwind(AssertUnwindSafe(|| step(self))).is_err() {
            eprintln!("{}", tr("failed"));
            self.env.notice("failed");
        }
    }

    /// 启动页面在处理事件期间安排的工作。一个页面出错不影响其他页面。
    fn pump_pages(&mut self) {
        let tabs: Vec<u64> = self.pages.keys().copied().collect();
        for tab in tabs {
            self.guarded(|server| {
                if let Some(page) = server.pages.get_mut(&tab) {
                    page.pump(&mut server.env);
                }
            });
        }
    }

    /// 处理在 `now` 到期的事情。
    pub fn tick(&mut self, now: Instant) {
        self.guarded(|server| server.tick_pages(now));
        self.guarded(|server| server.tick_deadlines(now));
    }

    fn tick_pages(&mut self, now: Instant) {
        self.env.images.tick(now);
        let tabs: Vec<u64> = self.pages.keys().copied().collect();
        for tab in tabs {
            self.guarded(|server| {
                if let Some(page) = server.pages.get_mut(&tab) {
                    if page.flush_due.is_some_and(|d| d <= now) {
                        page.flush(&mut server.env);
                    }
                    page.pump(&mut server.env);
                }
            });
        }
    }

    fn tick_deadlines(&mut self, now: Instant) {
        for (id, cont) in self.env.expired(now) {
            self.answered(id, cont, Answer::Timeout);
        }
        let late = |s: &Save| s.deadline <= now;
        if self.writing.as_ref().is_some_and(late) {
            let save = self.writing.take().expect("a save is in progress");
            self.finish_save(save, Err(Failure(-32007)));
        }
        let (expired, waiting): (Vec<Save>, Vec<Save>) = self.write_queue.drain(..).partition(late);
        self.write_queue = waiting.into();
        for save in expired {
            self.finish_save(save, Err(Failure(-32007)));
        }
    }

    /// 处理一个事件。处理某条消息时出错不会使服务停止。
    pub fn handle(&mut self, event: Event) {
        let id = match &event {
            Event::Host(Incoming::Request(r)) => Some(r.id.clone()),
            _ => None,
        };
        let result = catch_unwind(AssertUnwindSafe(|| self.dispatch_event(event)));
        if result.is_err() {
            eprintln!("{}", tr("failed"));
            match id {
                Some(id) => self.error(&id, -32603, "save"),
                None => self.env.notice("failed"),
            }
        }
        self.pump_pages();
    }

    fn dispatch_event(&mut self, event: Event) {
        match event {
            Event::Host(Incoming::Request(request)) => {
                let (id, method, params) = (request.id, request.method, request.params);
                if let Err(Failure(_)) = self.dispatch(&method, &params, Some(&id)) {
                    self.error(&id, -32603, "save");
                }
            }
            Event::Host(Incoming::Notification { method, params }) => {
                if let Err(Failure(_)) = self.dispatch(&method, &params, None) {
                    self.env.notice("failed");
                }
            }
            Event::Host(_) => {}
            Event::Reply(id, reply) => {
                if let Some(cont) = self.env.answer(id) {
                    self.answered(id, cont, Answer::from_reply(reply));
                }
            }
            Event::Kernel { tab, serial, event } => {
                if let Some(page) = self.pages.get_mut(&tab) {
                    page.kernel_event(&mut self.env, serial, event);
                }
            }
            Event::Copied { tab, result } => {
                if let Some(page) = self.pages.get_mut(&tab) {
                    page.copied(&self.env, result);
                }
            }
            Event::Browser(ok) => {
                if !ok {
                    self.env.notice("browserError");
                }
            }
        }
    }

    fn answered(&mut self, id: u64, cont: Cont, answer: Answer) {
        match cont {
            Cont::Read(tab) => self.read_answer(tab, id, answer),
            Cont::Write(tab) => self.write_answer(tab, id, answer),
            Cont::Navigate(tab) => {
                if let Some(page) = self.pages.get_mut(&tab) {
                    page.navigation_answer(&mut self.env, id, answer);
                }
            }
            Cont::Jump(tab) => {
                if let Some(page) = self.pages.get_mut(&tab) {
                    page.jump_answer(&mut self.env, id, answer);
                }
            }
            Cont::Pick(tab) => {
                if let Some(page) = self.pages.get_mut(&tab) {
                    page.pick_answer(&mut self.env, id, answer);
                }
            }
        }
    }

    /// 处理 Winc 的一条消息。请求会得到应答，没有人接手时应答错误。读取位置失败时返回该失败。
    fn dispatch(&mut self, method: &str, p: &Value, token: Option<&Id>) -> Result<(), Failure> {
        let tab = p["tab"].as_u64();
        if method == "winc/initialize" {
            self.initialise(p);
            if let Some(token) = token {
                self.env.link.respond(token, Ok(Value::Null));
            }
        } else if method == "winc/activeEditorChanged" {
            self.env.active = if p["plugin"] == "winc.ipynb" {
                tab
            } else {
                None
            };
            self.status();
        } else if method == "winc/statusClicked"
            && self.env.active.is_some_and(|t| self.pages.contains_key(&t))
        {
            if let Some(page) = self.env.active.and_then(|t| self.pages.get_mut(&t)) {
                page.command(&mut self.env, "choose");
            }
        } else if p["page"] == "notebook" && tab.is_some() {
            let tab = tab.unwrap_or_default();
            let has_page = self.pages.contains_key(&tab);
            match method {
                "winc/pageClosed" => {
                    self.cancel_open(tab);
                    if let Some(mut page) = self.pages.remove(&tab) {
                        page.close(&mut self.env);
                        if self.env.active == Some(tab) {
                            self.status();
                        }
                    }
                }
                "winc/pageOpened" if !has_page && !self.opening.contains_key(&tab) => {
                    self.start_open(tab, p);
                }
                "winc/pageMoved" => {
                    if has_page {
                        let target = location(p)?;
                        if let Some(page) = self.pages.get_mut(&tab) {
                            page.move_to(target);
                        }
                    } else if self.opening.contains_key(&tab) {
                        let target = location(p)?;
                        self.cancel_open(tab);
                        let _ = target;
                        self.start_open(tab, p);
                    }
                }
                "winc/save" | "winc/revert" if token.is_some() => {
                    self.file_request(method, p, token.expect("a token"), tab)?;
                }
                "winc/focused" if has_page && self.env.caps.focused => {
                    if let Some(page) = self.pages.get_mut(&tab) {
                        page.focused(&mut self.env, &p["id"]);
                    }
                }
                "winc/activate" if has_page && self.env.caps.activate => {
                    if let Some(page) = self.pages.get_mut(&tab) {
                        page.activate(&mut self.env, &p["id"]);
                    }
                }
                "winc/scrolled" if has_page && self.env.caps.scrolled => {
                    if let Some(page) = self.pages.get_mut(&tab) {
                        page.scrolled(&mut self.env, &p["nearEnd"]);
                    }
                }
                "winc/click" | "winc/change" | "winc/input" | "winc/submit" if has_page => {
                    if let Some(page) = self.pages.get_mut(&tab) {
                        page.event(&mut self.env, method, p);
                    }
                }
                _ => {
                    if let Some(token) = token {
                        self.error(token, -32601, "save");
                    }
                }
            }
        } else if let Some(token) = token {
            self.error(token, -32601, "save");
        }
        Ok(())
    }

    // 读取 notebook

    fn start_open(&mut self, tab: u64, p: &Value) {
        let mut open = Open {
            target: None,
            data: Vec::new(),
            total: None,
            request: None,
            failure: None,
        };
        if !self.env.caps.compatible {
            open.failure = Some(Failure(-32601));
        } else {
            match location(p) {
                Ok(target) => open.target = Some(target),
                Err(f) => open.failure = Some(f),
            }
        }
        let failed = open.failure.is_some();
        self.opening.insert(tab, open);
        if failed {
            self.open_failed(
                tab,
                OpenFailure::Code(self.opening[&tab].failure.map_or(-32007, |f| f.0)),
            );
        } else if self.reading.is_some() {
            self.read_queue.push_back(tab);
        } else {
            self.begin_read(tab);
        }
    }

    fn begin_read(&mut self, tab: u64) {
        self.reading = Some(tab);
        self.request_chunk(tab);
    }

    fn request_chunk(&mut self, tab: u64) {
        let chunk = self.env.caps.chunk;
        let Some(open) = self.opening.get_mut(&tab) else {
            return;
        };
        let mut params = open
            .target
            .as_ref()
            .map(Location::to_params)
            .unwrap_or_default();
        params.insert("tab".to_owned(), json!(tab));
        params.insert("offset".to_owned(), json!(open.data.len()));
        params.insert("length".to_owned(), json!(chunk));
        let id = self
            .env
            .request("winc/readFile", Value::Object(params), Cont::Read(tab));
        if let Some(open) = self.opening.get_mut(&tab) {
            open.request = Some(id);
        }
    }

    /// 结束一个标签页的打开，让下一次读取开始。
    fn cancel_open(&mut self, tab: u64) {
        if let Some(open) = self.opening.remove(&tab)
            && let Some(id) = open.request
        {
            self.env.answer(id);
        }
        self.read_queue.retain(|t| *t != tab);
        if self.reading == Some(tab) {
            self.reading = None;
            self.next_read();
        }
    }

    fn next_read(&mut self) {
        while self.reading.is_none() {
            let Some(next) = self.read_queue.pop_front() else {
                return;
            };
            if self.opening.contains_key(&next) {
                self.begin_read(next);
            }
        }
    }

    fn read_answer(&mut self, tab: u64, id: u64, answer: Answer) {
        let limit = self.env.caps.file_limit;
        let chunk = self.env.caps.chunk;
        let Some(open) = self.opening.get_mut(&tab) else {
            return;
        };
        if open.request != Some(id) {
            return;
        }
        open.request = None;
        let step = (|| -> Result<bool, Failure> {
            let reply = match answer {
                Answer::Ok(reply) => reply,
                Answer::Failure(code) => return Err(Failure(code)),
                Answer::Timeout => return Err(Failure(-32007)),
            };
            let length = reply["length"]
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or(Failure(-32007))? as usize;
            if length > limit {
                return Err(Failure(-32001));
            }
            if open.total.is_some_and(|t| t != length) {
                return Err(Failure(-32011));
            }
            open.total = Some(length);
            let bytes = reply["base64"]
                .as_str()
                .and_then(wire::decode)
                .ok_or(Failure(-32007))?;
            if bytes.len() != chunk.min(length - open.data.len().min(length)) {
                return Err(Failure(-32007));
            }
            open.data.extend_from_slice(&bytes);
            Ok(open.data.len() < length)
        })();
        match step {
            Ok(true) => self.request_chunk(tab),
            Ok(false) => {
                let data = self
                    .opening
                    .get_mut(&tab)
                    .map(|o| std::mem::take(&mut o.data))
                    .unwrap_or_default();
                let target = self
                    .opening
                    .get(&tab)
                    .and_then(|o| o.target.clone())
                    .unwrap_or_default();
                if self.reading == Some(tab) {
                    self.reading = None;
                }
                self.finish_open(tab, data, target);
                self.next_read();
            }
            Err(failure) => {
                if self.reading == Some(tab) {
                    self.reading = None;
                }
                self.open_failed(tab, OpenFailure::Code(failure.0));
                self.next_read();
            }
        }
    }

    fn finish_open(&mut self, tab: u64, data: Vec<u8>, target: Location) {
        match Document::new(data) {
            Err(OpenError::InvalidJson) => self.open_failed(tab, OpenFailure::InvalidJson),
            Err(OpenError::Encoding | OpenError::Notebook(NotebookError(_))) => {
                self.open_failed(tab, OpenFailure::Invalid)
            }
            Ok(doc) => {
                let mut page = Page::new(tab, target, doc, 0);
                match page.show(&mut self.env, 0, true, false, None) {
                    Ok(()) => {
                        self.pages.insert(tab, page);
                        self.opening.remove(&tab);
                        if let Some(page) = self.pages.get(&tab) {
                            page.report_status(&self.env);
                        }
                    }
                    Err(_) => {
                        eprintln!("{}", tr("limit"));
                        page.close(&mut self.env);
                        self.open_failed(tab, OpenFailure::Other);
                    }
                }
            }
        }
    }

    fn open_failed(&mut self, tab: u64, why: OpenFailure) {
        let message = match why {
            OpenFailure::Code(code) => {
                self.failure(code, if code == -32601 { "upgrade" } else { "read" })
            }
            OpenFailure::InvalidJson => tr("invalidJSON").to_owned(),
            OpenFailure::Invalid => tr("invalid").to_owned(),
            OpenFailure::Other => tr("failed").to_owned(),
        };
        if let Some(mut page) = self.pages.remove(&tab) {
            page.close(&mut self.env);
        }
        self.opening.remove(&tab);
        self.env.send(
            "winc/render",
            json!({"page": "notebook", "tab": tab, "nodes": [text(&message).with("tone", "error")]}),
        );
    }

    // 保存和还原

    fn file_request(
        &mut self,
        method: &str,
        p: &Value,
        token: &Id,
        tab: u64,
    ) -> Result<(), Failure> {
        let version = p["version"].as_u64();
        let Some(page) = self.pages.get_mut(&tab) else {
            self.error(token, -32002, "save");
            return Ok(());
        };
        if page.saving || Some(page.version) != version {
            self.error(token, -32002, "save");
            return Ok(());
        }
        if method == "winc/save" {
            let save_token = p["saveToken"].as_str().filter(|t| !t.is_empty());
            let Some(save_token) = save_token else {
                self.error(token, -32602, "save");
                return Ok(());
            };
            let snapshot = match page.doc.snapshot() {
                Ok(s) => s,
                Err(_) => {
                    self.error(token, -32603, "save");
                    return Ok(());
                }
            };
            page.saving = true;
            let original = page.location.clone();
            let epoch = page.epoch;
            let total = snapshot.size();
            let target = match location(p) {
                Ok(t) => t,
                Err(f) => {
                    page.saving = false;
                    self.error(token, f.0, "save");
                    return Ok(());
                }
            };
            let save = Save {
                tab,
                epoch,
                token: token.clone(),
                original,
                target,
                save_token: save_token.to_owned(),
                version: version.unwrap_or_default(),
                snapshot,
                cursor: Cursor::default(),
                offset: 0,
                total,
                request: None,
                deadline: Instant::now() + SAVE_TIMEOUT,
                chunk_len: 0,
            };
            if total > self.env.caps.file_limit {
                self.finish_save(save, Err(Failure(-32001)));
            } else if self.writing.is_some() {
                self.write_queue.push_back(save);
            } else {
                self.begin_write(save);
            }
            return Ok(());
        }
        if location(p)? != page.location {
            self.error(token, -32002, "save");
            return Ok(());
        }
        let raw = page.doc.saved.to_vec();
        let Ok(doc) = Document::new(raw) else {
            self.error(token, -32603, "save");
            return Ok(());
        };
        let location = page.location.clone();
        let version = page.version;
        if let Some(mut old) = self.pages.remove(&tab) {
            old.close(&mut self.env);
        }
        let mut fresh = Page::new(tab, location, doc, version);
        let shown = fresh.show(&mut self.env, 0, true, false, None);
        if shown.is_err() {
            self.error(token, -32603, "save");
            return Ok(());
        }
        fresh.report_status(&self.env);
        self.pages.insert(tab, fresh);
        self.env.link.respond(token, Ok(json!(true)));
        Ok(())
    }

    fn page_is_open(&self, save: &Save) -> bool {
        self.pages
            .get(&save.tab)
            .is_some_and(|p| p.epoch == save.epoch && !p.closed)
    }

    fn begin_write(&mut self, save: Save) {
        let tab = save.tab;
        self.writing = Some(save);
        self.send_chunk(tab);
    }

    fn send_chunk(&mut self, tab: u64) {
        let Some(mut save) = self.writing.take() else {
            return;
        };
        if !self.page_is_open(&save) {
            self.finish_save(save, Err(Failure(-32002)));
            self.next_write();
            return;
        }
        let Some(bytes) = save
            .snapshot
            .next_chunk(&mut save.cursor, self.env.caps.chunk)
        else {
            self.finish_save(save, Ok(()));
            self.next_write();
            return;
        };
        let mut params = save.target.to_params();
        params.insert("saveToken".to_owned(), json!(save.save_token));
        params.insert("length".to_owned(), json!(save.total));
        params.insert("offset".to_owned(), json!(save.offset));
        params.insert("base64".to_owned(), json!(wire::encode(&bytes)));
        save.chunk_len = bytes.len();
        save.request = Some(self.env.request(
            "winc/writeFile",
            Value::Object(params),
            Cont::Write(tab),
        ));
        self.writing = Some(save);
    }

    fn write_answer(&mut self, tab: u64, id: u64, answer: Answer) {
        let Some(mut save) = self.writing.take() else {
            return;
        };
        if save.tab != tab || save.request != Some(id) {
            self.writing = Some(save);
            return;
        }
        save.request = None;
        let outcome = match answer {
            Answer::Ok(result) => {
                save.offset += save.chunk_len;
                if result["written"] == Value::Bool(save.offset == save.total) {
                    Ok(())
                } else {
                    Err(Failure(-32007))
                }
            }
            Answer::Failure(code) => Err(Failure(code)),
            Answer::Timeout => Err(Failure(-32007)),
        };
        match outcome {
            Ok(()) => {
                self.writing = Some(save);
                self.send_chunk(tab);
            }
            Err(failure) => {
                self.finish_save(save, Err(failure));
                self.next_write();
            }
        }
    }

    fn next_write(&mut self) {
        if self.writing.is_none()
            && let Some(next) = self.write_queue.pop_front()
        {
            self.begin_write(next);
        }
    }

    /// 结束一次保存。经由传输完成保存后，页面把新状态当作已保存。
    fn finish_save(&mut self, save: Save, result: Result<(), Failure>) {
        if let Some(id) = save.request {
            self.env.answer(id);
        }
        let reply = result.and_then(|()| {
            let page = self
                .pages
                .get_mut(&save.tab)
                .filter(|p| p.epoch == save.epoch && !p.closed && p.location == save.original)
                .ok_or(Failure(-32002))?;
            let current =
                page.version == save.version && page.book().rev() == save.snapshot.revision;
            if current || save.target == save.original {
                page.doc.saved = save.snapshot.clone();
                page.book_mut().mark_saved(save.snapshot.revision);
            }
            if current {
                page.move_to(save.target.clone());
            }
            Ok(())
        });
        match reply {
            Ok(()) => self.env.link.respond(&save.token, Ok(json!(true))),
            Err(Failure(code)) => self.error(&save.token, code, "save"),
        }
        if let Some(page) = self
            .pages
            .get_mut(&save.tab)
            .filter(|p| p.epoch == save.epoch)
        {
            page.saving = false;
        }
    }

    /// 结束会话：关闭各页面及其内核。
    pub fn shutdown(&mut self) {
        self.env.images.clear_timer();
        let tabs: Vec<u64> = self.pages.keys().copied().collect();
        for tab in tabs {
            if let Some(mut page) = self.pages.remove(&tab) {
                page.close(&mut self.env);
            }
        }
        crate::kernel::wait_for_kernels();
        if let Some(dir) = self.env.temp.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

enum OpenFailure {
    Code(i32),
    InvalidJson,
    Invalid,
    Other,
}

/// 在浏览器中打开网页卡片的页面。不受信任的卡片显示它的源文本，并阻止脚本。
pub fn open_browser(env: &mut Env, card: &WebCard) {
    let body = if card.trusted {
        card.html.clone()
    } else {
        format!(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\"><pre>{}</pre>",
            escape(&card.html)
        )
    };
    let dir = match &env.temp {
        Some(dir) => dir.clone(),
        None => {
            let dir = std::env::temp_dir().join(format!(
                "winc-ipynb-{}-{}",
                std::process::id(),
                util::random_hex(8)
            ));
            if std::fs::create_dir_all(&dir).is_err() {
                env.notice("browserError");
                return;
            }
            env.temp = Some(dir.clone());
            dir
        }
    };
    let events = env.events.clone();
    std::thread::spawn(move || {
        let ok = write_and_open(&dir, &body);
        if let Some(events) = events {
            let _ = events.send(Event::Browser(ok));
        }
    });
}

fn write_and_open(dir: &Path, body: &str) -> bool {
    let file = dir.join(format!("{}.html", util::random_hex(12)));
    let mut content = b"<meta charset=\"utf-8\">".to_vec();
    content.extend_from_slice(body.as_bytes());
    if std::fs::write(&file, content).is_err() {
        return false;
    }
    use std::process::{Command, Stdio};
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(&file);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", ""]).arg(&file);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(&file);
        c
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// 把标记字符替换为实体。
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}
