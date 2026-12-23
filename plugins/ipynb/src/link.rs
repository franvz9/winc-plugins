//! 插件发给 Winc 的内容，以及向 Winc 请求信息的方式。

use serde_json::Value;
use winc_plugin::{Host, Id, Reply};

/// notebook 代码使用的与 Winc 的连接。
pub trait Link {
    fn notify(&self, method: &str, params: Value);
    fn respond(&self, id: &Id, reply: Reply);
    /// 发送请求并返回它的编号。应答以事件形式到达。
    fn request(&self, method: &str, params: Value) -> u64;
    fn cancel_request(&self, number: u64);
}

/// [`Host`] 上的链接。应答交给 `on_reply`。
pub struct HostLink<F: Fn(u64, Reply) + Clone + Send + 'static> {
    pub host: Host,
    pub on_reply: F,
}

impl<F: Fn(u64, Reply) + Clone + Send + 'static> Link for HostLink<F> {
    fn notify(&self, method: &str, params: Value) {
        self.host.notify(method, params);
    }

    fn respond(&self, id: &Id, reply: Reply) {
        self.host.respond(id, reply);
    }

    fn request(&self, method: &str, params: Value) -> u64 {
        let on_reply = self.on_reply.clone();
        self.host.request_then(method, params, on_reply)
    }

    fn cancel_request(&self, number: u64) {
        self.host.cancel_request(number);
    }
}
