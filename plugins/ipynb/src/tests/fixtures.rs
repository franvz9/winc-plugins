//! 一个 notebook、一个记录发给 Winc 内容的链接，以及一个记录收到内容的内核。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::{Value, json};
use winc_plugin::{Id, Reply};

use crate::document::Document;
use crate::env::{Caps, Env};
use crate::kernel::{Died, Event, Kernel, Transport};
use crate::link::Link;
use crate::msg::Msg;
use crate::page::{Location, Page};

pub const RAW: &str = concat!(
    " { \"nbformat\":4, \"metadata\":{\"作者\":\"甲\"}, \"nbformat_minor\":5,\r\n",
    "  \"cells\":[{\"id\":\"x\",\"metadata\":{}, \"cell_type\":\"code\",",
    "\"outputs\":[{\"output_type\":\"stream\",\"name\":\"stdout\",\"text\":[\"原始输出\"]}],",
    "\"source\": \"初始值\", \"execution_count\":1,\"extension\":1.000e+02},\r\n",
    "  {\"id\":\"y\",\"cell_type\":\"markdown\",\"metadata\":{},\"source\":[\"标题\"]}],",
    "\"custom\":{\"source\":\"初始值\"}}\r\n"
);

pub fn local() -> Location {
    Location {
        path: Some("/book.ipynb".to_owned()),
        remote: None,
    }
}

/// 代码发给 Winc 的全部内容。
#[derive(Default)]
pub struct Recorder {
    pub sent: RefCell<Vec<Value>>,
    pub requests: RefCell<Vec<(u64, String, Value)>>,
    pub responses: RefCell<Vec<(Id, Value)>>,
    next: Cell<u64>,
}

impl Link for Recorder {
    fn notify(&self, method: &str, params: Value) {
        self.sent
            .borrow_mut()
            .push(json!({"method": method, "params": params}));
    }

    fn respond(&self, id: &Id, reply: Reply) {
        let value = match reply {
            Ok(v) => json!({"result": v}),
            Err(e) => json!({"error": e.to_value(&crate::lang::messages())}),
        };
        self.responses.borrow_mut().push((id.clone(), value));
    }

    fn request(&self, method: &str, params: Value) -> u64 {
        self.next.set(self.next.get() + 1);
        self.requests
            .borrow_mut()
            .push((self.next.get(), method.to_owned(), params));
        self.next.get()
    }

    fn cancel_request(&self, _: u64) {}
}

impl Recorder {
    /// 最近一次完整渲染的节点。
    pub fn last_render(&self) -> Vec<Value> {
        self.sent
            .borrow()
            .iter()
            .rev()
            .find(|m| m["method"] == "winc/render")
            .map(|m| m["params"]["nodes"].as_array().cloned().unwrap_or_default())
            .unwrap_or_default()
    }
}

/// 假内核收到的内容。
#[derive(Default)]
pub struct Sent {
    pub code: Vec<String>,
    pub types: Vec<String>,
    pub interrupts: usize,
    pub restarts: usize,
    pub input_replies: Vec<String>,
}

pub struct Fake(pub Rc<RefCell<Sent>>);

impl Transport for Fake {
    fn send_shell(
        &mut self,
        msg_type: &str,
        content: &Value,
        _: &[Vec<u8>],
    ) -> Result<String, Died> {
        let mut sent = self.0.borrow_mut();
        sent.types.push(msg_type.to_owned());
        if msg_type == "execute_request" {
            sent.code
                .push(content["code"].as_str().unwrap_or_default().to_owned());
        }
        Ok(format!("run{}", sent.types.len()))
    }

    fn send_input_reply(&mut self, value: &str) {
        self.0.borrow_mut().input_replies.push(value.to_owned());
    }

    fn interrupt(&mut self) {
        self.0.borrow_mut().interrupts += 1;
    }

    fn restart(&mut self) {
        self.0.borrow_mut().restarts += 1;
    }

    fn shutdown(&mut self) {}
}

pub fn caps(capabilities: Value) -> Caps {
    Caps::from_init(&json!({"protocol": 1, "capabilities": capabilities}))
}

pub fn env_with(capabilities: Value) -> (Env, Rc<Recorder>) {
    let recorder = Rc::new(Recorder::default());
    let link: Rc<dyn Link> = recorder.clone();
    let mut env = Env::new(
        link,
        Box::new(|_, _, _| Box::new(Fake(Rc::default()))),
        None,
    );
    env.caps = caps(capabilities);
    (env, recorder)
}

pub fn env() -> (Env, Rc<Recorder>) {
    env_with(json!({"revision": 8}))
}

pub fn page(raw: &str) -> Page {
    Page::new(
        4,
        local(),
        Document::new(raw.as_bytes().to_vec()).expect("a notebook"),
        0,
    )
}

/// 内核正在运行并记录收到内容的页面。
pub fn running(page: &mut Page) -> Rc<RefCell<Sent>> {
    let sent = Rc::new(RefCell::new(Sent::default()));
    let mut kernel = Kernel::new(Box::new(Fake(sent.clone())));
    kernel.ready();
    page.session.kernel = Some(kernel);
    page.state = "idle";
    sent
}

/// 内核应答请求 `id` 并变为空闲。
pub fn finish(page: &mut Page, env: &mut Env, id: &str, content: Value) {
    let serial = page.kernel_serial;
    page.kernel_event(
        env,
        serial,
        Event::Shell(Msg::new("execute_reply", content, Some(id))),
    );
    let idle = Msg::new("status", json!({"execution_state": "idle"}), Some(id));
    page.kernel_event(env, serial, Event::Iopub(idle));
}

pub fn stream(page: &mut Page, env: &mut Env, parent: &str, name: &str, text: &str) {
    let serial = page.kernel_serial;
    let msg = Msg::new("stream", json!({"name": name, "text": text}), Some(parent));
    page.kernel_event(env, serial, Event::Iopub(msg));
}

/// 在树中查找带此 `id` 的节点。
pub fn find<'a>(nodes: &'a [Value], id: &str) -> Option<&'a Value> {
    for node in nodes {
        if node["id"] == id {
            return Some(node);
        }
        if let Some(children) = node["children"].as_array()
            && let Some(found) = find(children, id)
        {
            return Some(found);
        }
    }
    None
}

pub fn saved_json(page: &mut Page) -> Value {
    let snapshot = page.doc.snapshot().expect("a snapshot");
    serde_json::from_slice(&snapshot.to_vec()).expect("JSON")
}

pub fn saved_bytes(page: &mut Page) -> Vec<u8> {
    page.doc.snapshot().expect("a snapshot").to_vec()
}
