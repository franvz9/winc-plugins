//! 插件读取的内核消息。

use serde_json::Value;

/// 去掉路由和签名后的 Jupyter 协议消息。
#[derive(Clone, Debug, Default)]
pub struct Msg {
    pub msg_type: String,
    /// 父消息头中的 `msg_id`，消息有父消息时才有。
    pub parent_id: Option<String>,
    pub content: Value,
    pub metadata: Value,
    pub buffers: Vec<Vec<u8>>,
}

#[cfg(test)]
impl Msg {
    pub fn new(msg_type: &str, content: Value, parent_id: Option<&str>) -> Self {
        Self {
            msg_type: msg_type.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            content,
            metadata: Value::Null,
            buffers: Vec::new(),
        }
    }
}
