//! 页面需要服务端提供的东西：Winc 的能力、图片和进行中的请求。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use winc_plugin::{Incoming, Reply};

use crate::kernel::{self, Launch, Transport};
use crate::lang::{tr, trf};
use crate::link::Link;
use crate::native::Images;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// 发生的事件，供主循环处理。
pub enum Event {
    Host(Incoming),
    Reply(u64, Reply),
    Kernel {
        tab: u64,
        serial: u64,
        event: kernel::Event,
    },
    Copied {
        tab: u64,
        result: &'static str,
    },
    Browser(bool),
}

/// 插件向 Winc 发出的请求得到的应答结果。
#[derive(Clone, Debug)]
pub enum Answer {
    Ok(Value),
    Failure(i32),
    Timeout,
}

impl Answer {
    pub fn from_reply(reply: Reply) -> Self {
        match reply {
            Ok(value) => Self::Ok(value),
            Err(error) => Self::Failure(error.code()),
        }
    }
}

/// 请求的用途，使应答能找到等待它的代码。
#[derive(Clone, Debug)]
pub enum Cont {
    Read(u64),
    Write(u64),
    Navigate(u64),
    Jump(u64),
    Pick(u64),
}

pub const DEFAULTS: Limits = Limits {
    nodes: 4096,
    controls: 512,
    inputs: 64,
    code_inputs: None,
    message: 4 << 20,
    page_text: 1_000_000,
};

/// 页面可容纳内容的限额，来自 Winc 的能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub nodes: usize,
    pub controls: usize,
    pub inputs: usize,
    /// 代码编辑器的单独限额，仅在 Winc 设置了时才有。
    pub code_inputs: Option<usize>,
    pub message: usize,
    pub page_text: usize,
}

/// Winc 支持的功能，来自 `winc/initialize`。
#[derive(Clone, Debug)]
pub struct Caps {
    pub limits: Limits,
    pub wide: bool,
    pub cards: bool,
    pub focused: bool,
    pub icons: bool,
    pub activate: bool,
    pub scroll_outputs: bool,
    pub anchor_outputs: bool,
    pub scrolled: bool,
    pub navigation: HashSet<String>,
    pub compatible: bool,
    pub chunk: usize,
    pub file_limit: usize,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            limits: DEFAULTS,
            wide: false,
            cards: false,
            focused: false,
            icons: false,
            activate: false,
            scroll_outputs: false,
            anchor_outputs: false,
            scrolled: false,
            navigation: HashSet::new(),
            compatible: false,
            chunk: 524_288,
            file_limit: 16 << 20,
        }
    }
}

fn names(value: &Value) -> HashSet<&str> {
    match value {
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        Value::Object(map) => map.keys().map(String::as_str).collect(),
        _ => HashSet::new(),
    }
}

fn index_of(value: &Value, limit: usize) -> Option<usize> {
    value.as_u64().map(|n| (n as usize).min(limit))
}

impl Caps {
    pub fn from_init(p: &Value) -> Self {
        let caps = &p["capabilities"];
        let limits = &caps["limits"];
        let mut out = Self::default();
        let l = &mut out.limits;
        for (name, ceiling, slot) in [
            ("nodes", 65536, &mut l.nodes),
            ("controls", 65536, &mut l.controls),
            ("inputs", 4096, &mut l.inputs),
            ("message", 32 << 20, &mut l.message),
            ("pageText", 16_000_000, &mut l.page_text),
        ] {
            if let Some(v) = index_of(&limits[name], ceiling) {
                *slot = v;
            }
        }
        l.code_inputs = index_of(&limits["codeInputs"], 16384);
        if let Some(n) = limits["chunkBytes"].as_u64() {
            out.chunk = out.chunk.min(n as usize);
        }
        let inline = limits
            .get("inlineFileBytes")
            .or_else(|| limits.get("fileBytes"));
        if let Some(n) = inline.and_then(Value::as_i64).filter(|n| *n > 0) {
            out.file_limit = out.file_limit.min(n as usize);
        }
        let fields = &caps["fields"];
        let revision = caps["revision"].as_i64().unwrap_or(0);
        let modern = revision >= 8;
        let props = &caps["nodeProperties"];
        let box_props = names(&props["box"]);
        let events = names(&caps["events"]);
        out.wide = modern || names(&fields["winc/render"]).contains("width");
        out.cards = modern || (box_props.contains("style") && box_props.contains("selected"));
        out.activate = box_props.contains("activate");
        out.anchor_outputs = revision >= 9 || box_props.contains("anchor");
        out.scroll_outputs = modern || box_props.contains("maxHeight") || out.anchor_outputs;
        out.focused = modern || events.contains("winc/focused");
        out.scrolled = modern || events.contains("winc/scrolled");
        let button = names(&props["button"]);
        out.icons = modern || (button.contains("icon") && button.contains("compact"));
        out.navigation = ["winc/focus", "winc/reveal"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        if !modern {
            let requests = names(&caps["requests"]);
            out.navigation.retain(|n| requests.contains(n.as_str()));
        }
        let host_requests = names(&caps["hostRequests"]);
        out.compatible = p["protocol"] == 1
            && revision >= 5
            && names(&props["code"]).contains("editable")
            && host_requests.contains("winc/save")
            && host_requests.contains("winc/revert")
            && names(&fields["winc/save"]).contains("saveToken")
            && names(&fields["winc/writeFile"]).contains("saveToken")
            && names(&fields["winc/readFile"]).contains("tab");
        out
    }
}

/// 为标签页创建新内核的传输。内核的事件以 [`Event::Kernel`] 返回，附带标签页和序号。
pub type KernelFactory = Box<dyn FnMut(u64, u64, Launch) -> Box<dyn Transport>>;

pub struct Env {
    pub link: Rc<dyn Link>,
    pub caps: Caps,
    pub images: Images,
    /// 编辑器中获得焦点的 notebook 的标签页。
    pub active: Option<u64>,
    pending: HashMap<u64, (Cont, Instant)>,
    pub spawn_kernel: KernelFactory,
    /// 后台任务报告的位置。测试中为 `None`。
    pub events: Option<Sender<Event>>,
    pub kernel_serial: u64,
    /// 在浏览器中打开页面所用的文件夹，首次需要时创建。
    pub temp: Option<PathBuf>,
}

impl Env {
    pub fn new(
        link: Rc<dyn Link>,
        spawn_kernel: KernelFactory,
        events: Option<Sender<Event>>,
    ) -> Self {
        Self {
            images: Images::new(link.clone()),
            link,
            caps: Caps::default(),
            active: None,
            pending: HashMap::new(),
            spawn_kernel,
            events,
            kernel_serial: 0,
            temp: None,
        }
    }

    pub fn send(&self, method: &str, params: Value) {
        self.link.notify(method, params);
    }

    /// 显示错误提示。
    pub fn notice(&self, name: &str) {
        let message = trf(name, &[("command", tr("installCommand"))]);
        self.send("winc/notify", json!({"level": "error", "message": message}));
    }

    /// 页面超出了 Winc 的限额。
    pub fn page_too_large(&self) {
        eprintln!("{}", tr("limit"));
        self.notice("failed");
    }

    /// 向 Winc 发送请求。应答通过 [`Env::answer`] 到达。
    pub fn request(&mut self, method: &str, params: Value, cont: Cont) -> u64 {
        let id = self.link.request(method, params);
        self.pending
            .insert(id, (cont, Instant::now() + REQUEST_TIMEOUT));
        id
    }

    /// 取出请求的用途，前提是仍有代码在等待它。
    pub fn answer(&mut self, id: u64) -> Option<Cont> {
        self.pending.remove(&id).map(|(cont, _)| cont)
    }

    /// 忘掉一个请求，并告知 Winc 没有人再等它。
    pub fn withdraw(&mut self, id: u64) {
        if self.pending.remove(&id).is_some() {
            self.link.cancel_request(id);
        }
    }

    /// 取出等待过久的请求。
    pub fn expired(&mut self, now: Instant) -> Vec<(u64, Cont)> {
        let late: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        late.into_iter()
            .filter_map(|id| {
                self.link.cancel_request(id);
                self.pending.remove(&id).map(|(cont, _)| (id, cont))
            })
            .collect()
    }

    pub fn next_request_deadline(&self) -> Option<Instant> {
        self.pending.values().map(|(_, d)| *d).min()
    }
}
