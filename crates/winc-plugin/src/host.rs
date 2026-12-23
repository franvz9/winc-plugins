//! The connection to Winc: serialized output, reply matching, cancellation and `winc/initialize`.

use crate::error::{Fault, Reply, RpcError};
use crate::messages::Messages;
use crate::wire;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

/// Largest integer a JSON number carries exactly.
pub const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

const REPLY_CEILING: usize = 1 << 20;

/// A request identifier chosen by the sender.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Id {
    Number(i64),
    Text(String),
}

impl Id {
    /// Accepts a safe integer or a string of at most 1024 bytes.
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Number(n) => n
                .as_i64()
                .filter(|n| n.unsigned_abs() <= MAX_SAFE_INTEGER)
                .map(Self::Number),
            Value::String(s) if s.len() <= 1024 => Some(Self::Text(s.clone())),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Number(n) => json!(n),
            Self::Text(s) => json!(s),
        }
    }
}

/// A cancellation flag shared between the reader and the code serving a request.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Relaxed)
    }

    /// Fails with [`Fault::Cancelled`] once cancelled.
    pub fn check(&self) -> Result<(), RpcError> {
        if self.is_cancelled() {
            Err(Fault::Cancelled.into())
        } else {
            Ok(())
        }
    }
}

/// The parameters of `winc/initialize`.
#[derive(Clone, Debug, Default)]
pub struct Init {
    params: Value,
}

impl Init {
    pub fn params(&self) -> &Value {
        &self.params
    }

    pub fn protocol(&self) -> Option<u64> {
        self.params["protocol"].as_u64()
    }

    /// The locale tag, `en-US` when Winc sent none.
    pub fn locale(&self) -> &str {
        self.params["locale"].as_str().unwrap_or("en-US")
    }

    /// The negotiated capabilities.
    pub fn capabilities(&self) -> &Value {
        &self.params["capabilities"]
    }

    /// The largest reply the plugin sends.
    pub fn reply_limit(&self) -> usize {
        let advertised = self.capabilities()["limits"]["messageOther"].as_u64();
        advertised
            .map_or(REPLY_CEILING, |n| n.min(REPLY_CEILING as u64) as usize)
            .max(256)
    }
}

/// A request from Winc.
#[derive(Debug)]
pub struct Request {
    pub id: Id,
    pub method: String,
    pub params: Value,
    pub cancel: Cancel,
}

/// A message from Winc, delivered in arrival order.
#[derive(Debug)]
pub enum Incoming {
    Request(Request),
    Notification {
        method: String,
        params: Value,
    },
    /// Winc cancelled the request. Its [`Cancel`] flag is already set.
    Cancel(Id),
    /// `winc/exit` or the end of input. Nothing follows.
    Exit,
}

type Callback = Box<dyn FnOnce(u64, Reply) + Send>;

struct Shared {
    out: Mutex<Box<dyn Write + Send>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Callback>>,
    running: Mutex<HashMap<Id, Cancel>>,
    init: RwLock<Arc<Init>>,
    reply_limit: AtomicUsize,
    messages: Messages,
}

/// A handle to the connection. Cloning is cheap and every clone may be used from any thread.
#[derive(Clone)]
pub struct Host(Arc<Shared>);

impl Host {
    pub fn new(out: impl Write + Send + 'static, messages: Messages) -> Self {
        Self(Arc::new(Shared {
            out: Mutex::new(Box::new(out)),
            next: AtomicU64::new(0),
            pending: Mutex::default(),
            running: Mutex::default(),
            init: RwLock::default(),
            reply_limit: AtomicUsize::new(REPLY_CEILING),
            messages,
        }))
    }

    /// A connection writing to standard output.
    pub fn stdio(messages: Messages) -> Self {
        Self::new(io::stdout(), messages)
    }

    pub fn messages(&self) -> &Messages {
        &self.0.messages
    }

    /// The message `key` in the locale Winc selected.
    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.0.messages.text(key)
    }

    /// The last `winc/initialize` parameters. Empty before the first.
    pub fn init(&self) -> Arc<Init> {
        self.0.init.read().unwrap().clone()
    }

    /// Replaces the largest reply size derived from the capabilities.
    pub fn set_reply_limit(&self, bytes: usize) {
        self.0.reply_limit.store(bytes.max(256), Relaxed);
    }

    /// Writes a message. The process ends when the output is closed, since Winc is gone.
    pub fn send(&self, message: &Value) {
        let mut out = self.0.out.lock().unwrap();
        if wire::write(&mut *out, message).is_err() {
            std::process::exit(0);
        }
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    /// Answers a request. A reply above the reply limit becomes a [`Fault::Limit`] error.
    pub fn respond(&self, id: &Id, reply: Reply) {
        self.0.running.lock().unwrap().remove(id);
        let mut message = json!({"jsonrpc":"2.0","id":id.to_value()});
        match reply {
            Ok(result) => message["result"] = result,
            Err(e) => message["error"] = e.to_value(&self.0.messages),
        }
        if serde_json::to_vec(&message).unwrap().len() > self.0.reply_limit.load(Relaxed) {
            let e = RpcError::from(Fault::Limit);
            message =
                json!({"jsonrpc":"2.0","id":id.to_value(),"error":e.to_value(&self.0.messages)});
        }
        self.send(&message);
    }

    /// Sends a request to Winc and returns its id. `then` runs on the reader thread
    /// with the reply, so it should only hand the reply on. It is dropped unused when
    /// the connection closes.
    pub fn request_then(
        &self,
        method: &str,
        params: Value,
        then: impl FnOnce(u64, Reply) + Send + 'static,
    ) -> u64 {
        let id = self.0.next.fetch_add(1, Relaxed) + 1;
        self.0.pending.lock().unwrap().insert(id, Box::new(then));
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        id
    }

    /// Sends a request to Winc and waits for the reply. On cancellation or timeout it
    /// sends `$/cancelRequest` and fails.
    pub fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Reply {
        let (tx, rx) = mpsc::channel();
        let id = self.request_then(method, params, move |_, reply| {
            let _ = tx.send(reply);
        });
        let deadline = Instant::now() + timeout;
        loop {
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            match rx.recv_timeout(wait) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Disconnected) => return Err(Fault::Failed.into()),
                Err(RecvTimeoutError::Timeout) => {
                    let fault = if cancel.is_cancelled() {
                        Fault::Cancelled
                    } else if Instant::now() >= deadline {
                        Fault::Failed
                    } else {
                        continue;
                    };
                    self.cancel_request(id);
                    return Err(fault.into());
                }
            }
        }
    }

    /// Withdraws a request sent with [`Host::request_then`] and tells Winc.
    pub fn cancel_request(&self, id: u64) {
        self.0.pending.lock().unwrap().remove(&id);
        self.notify("$/cancelRequest", json!({"id":id}));
    }

    /// Reads messages on a new thread and passes each to `forward` in arrival order.
    /// `forward` returns whether to keep reading. The last message is [`Incoming::Exit`].
    pub fn spawn_reader(
        &self,
        mut input: impl BufRead + Send + 'static,
        mut forward: impl FnMut(Incoming) -> bool + Send + 'static,
    ) -> thread::JoinHandle<()> {
        let host = self.clone();
        thread::spawn(move || {
            while let Some(message) = wire::read(&mut input) {
                if !host.route(message, &mut forward) {
                    return;
                }
            }
            host.shutdown();
            forward(Incoming::Exit);
        })
    }

    /// [`Host::spawn_reader`] on standard input.
    pub fn spawn_stdin_reader(
        &self,
        forward: impl FnMut(Incoming) -> bool + Send + 'static,
    ) -> thread::JoinHandle<()> {
        self.spawn_reader(io::BufReader::new(io::stdin()), forward)
    }

    fn shutdown(&self) {
        for cancel in self.0.running.lock().unwrap().values() {
            cancel.cancel();
        }
        self.0.pending.lock().unwrap().clear();
    }

    fn route(&self, mut message: Value, forward: &mut impl FnMut(Incoming) -> bool) -> bool {
        if message["jsonrpc"] != "2.0" {
            return true;
        }
        let Some(method) = message["method"].as_str().map(str::to_owned) else {
            self.deliver(message);
            return true;
        };
        let params = message
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_default();
        if let Some(raw) = message.get("id") {
            let Some(id) = Id::from_value(raw) else {
                return true;
            };
            let cancel = Cancel::default();
            let mut running = self.0.running.lock().unwrap();
            if running.contains_key(&id) {
                drop(running);
                let e = RpcError::from(Fault::Invalid).to_value(&self.0.messages);
                self.send(&json!({"jsonrpc":"2.0","id":id.to_value(),"error":e}));
                return true;
            }
            running.insert(id.clone(), cancel.clone());
            drop(running);
            return forward(Incoming::Request(Request {
                id,
                method,
                params,
                cancel,
            }));
        }
        match method.as_str() {
            "winc/exit" => {
                self.shutdown();
                forward(Incoming::Exit);
                false
            }
            "$/cancelRequest" => match Id::from_value(&params["id"]) {
                Some(id) => {
                    if let Some(cancel) = self.0.running.lock().unwrap().get(&id) {
                        cancel.cancel();
                    }
                    forward(Incoming::Cancel(id))
                }
                None => true,
            },
            _ => {
                if method == "winc/initialize" {
                    self.initialize(&params);
                }
                forward(Incoming::Notification { method, params })
            }
        }
    }

    fn initialize(&self, params: &Value) {
        let init = Init {
            params: params.clone(),
        };
        self.0.messages.select(init.locale());
        self.0.reply_limit.store(init.reply_limit(), Relaxed);
        *self.0.init.write().unwrap() = Arc::new(init);
    }

    fn deliver(&self, mut message: Value) {
        let Some(Id::Number(id)) = message.get("id").and_then(Id::from_value) else {
            return;
        };
        let Ok(id) = u64::try_from(id) else {
            return;
        };
        let Some(then) = self.0.pending.lock().unwrap().remove(&id) else {
            return;
        };
        let reply = match message.get_mut("error") {
            Some(e) => Err(RpcError::from_value(e.take())),
            None => Ok(message["result"].take()),
        };
        then(id, reply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn frames(messages: &[Value]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for m in messages {
            wire::write(&mut bytes, m).unwrap();
        }
        bytes
    }

    #[test]
    fn cancels_requests_matches_replies_and_stops_at_exit() {
        let host = Host::new(Sink::default(), Messages::new(&[("en-US", "{}")], |_| "x"));
        let (tx, rx) = channel();
        let id = host.request_then("winc/readFile", json!({}), move |id, reply| {
            tx.send((id, reply.unwrap())).unwrap();
        });
        let input = frames(&[
            json!({"jsonrpc":"2.0","method":"winc/initialize","params":{"locale":"zh-CN"}}),
            json!({"jsonrpc":"2.0","id":7,"method":"winc/viewTile","params":{}}),
            json!({"jsonrpc":"2.0","id":7,"method":"winc/viewTile","params":{}}),
            json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":7}}),
            json!({"jsonrpc":"2.0","id":id,"result":{"text":"a"}}),
            json!({"jsonrpc":"2.0","method":"winc/exit"}),
            json!({"jsonrpc":"2.0","method":"winc/late"}),
        ]);
        let (events, seen) = channel();
        host.spawn_reader(io::Cursor::new(input), move |m| events.send(m).is_ok())
            .join()
            .unwrap();
        let seen: Vec<_> = seen.try_iter().collect();
        assert_eq!(seen.len(), 4);
        let Incoming::Request(request) = &seen[1] else {
            panic!("expected a request")
        };
        assert!(request.cancel.is_cancelled());
        assert!(matches!(&seen[2], Incoming::Cancel(Id::Number(7))));
        assert!(matches!(seen[3], Incoming::Exit));
        assert_eq!(rx.try_recv().unwrap(), (id, json!({"text":"a"})));
        assert_eq!(host.init().locale(), "zh-CN");
    }
}
