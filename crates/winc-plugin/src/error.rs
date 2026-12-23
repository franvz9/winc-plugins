//! JSON-RPC errors with codes defined by the Winc plugin protocol.

use crate::messages::Messages;
use serde_json::{Value, json};

/// Result of a request.
pub type Reply = Result<Value, RpcError>;

/// Failures with a protocol-defined error code. The plugin chooses the message key of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Unknown method.
    Method,
    /// Malformed or out of range parameters.
    Invalid,
    /// A size, count or time limit was exceeded.
    Limit,
    /// The request refers to a view, snapshot or version that is no longer current.
    Stale,
    /// The view cannot be edited.
    Readonly,
    /// Too many requests are in flight.
    Busy,
    /// A staging file or lease cannot be used.
    Target,
    /// The work failed.
    Failed,
    /// The request was cancelled.
    Cancelled,
}

impl Fault {
    pub fn code(self) -> i32 {
        match self {
            Self::Method => -32601,
            Self::Invalid => -32602,
            Self::Limit => -32001,
            Self::Stale => -32002,
            Self::Readonly => -32003,
            Self::Busy => -32005,
            Self::Target => -32006,
            Self::Failed => -32007,
            Self::Cancelled => -32800,
        }
    }
}

#[derive(Clone, Debug)]
enum Text {
    Fault(Fault),
    Key(&'static str),
    Literal(String),
}

/// An error reply. The message is looked up when the reply is sent.
#[derive(Clone, Debug)]
pub struct RpcError {
    code: i32,
    text: Text,
    data: Option<Value>,
}

impl From<Fault> for RpcError {
    fn from(fault: Fault) -> Self {
        Self {
            code: fault.code(),
            text: Text::Fault(fault),
            data: None,
        }
    }
}

impl RpcError {
    /// An error whose message is the locale entry `key`.
    pub fn new(code: i32, key: &'static str) -> Self {
        Self {
            code,
            text: Text::Key(key),
            data: None,
        }
    }

    /// Attaches the `data` member.
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn code(&self) -> i32 {
        self.code
    }

    /// Reads an error object received from a peer.
    pub fn from_value(mut value: Value) -> Self {
        Self {
            code: value["code"]
                .as_i64()
                .map_or(Fault::Failed.code(), |n| n as i32),
            text: Text::Literal(value["message"].as_str().unwrap_or_default().to_owned()),
            data: value.get_mut("data").map(Value::take),
        }
    }

    /// The error object with its message in the current locale.
    pub fn to_value(&self, messages: &Messages) -> Value {
        let message = match &self.text {
            Text::Fault(fault) => messages.text(messages.fault_key(*fault)),
            Text::Key(key) => messages.text(key),
            Text::Literal(text) => text,
        };
        let mut value = json!({"code":self.code,"message":message});
        if let Some(data) = &self.data {
            value["data"] = data.clone();
        }
        value
    }
}
