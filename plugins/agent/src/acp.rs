//! The client side of the Agent Client Protocol, version 1: JSON-RPC 2.0 messages, one per line,
//! over the standard streams of an agent process, and the typed readers of the payloads.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use serde_json::{Value, json};

pub const AUTH_REQUIRED: i64 = -32000;
pub const NOT_FOUND: i64 = -32002;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL: i64 = -32603;
/// The code of the error of a request that the end of the agent process cut short.
pub const CLOSED: i64 = -32099;
const STDERR_TAIL: usize = 4000;

/// An error object of a JSON-RPC reply.
#[derive(Debug, Clone)]
pub struct AcpError {
    pub code: i64,
    pub message: String,
}

impl AcpError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn from_value(error: &Value) -> Self {
        let mut message = error["message"].as_str().unwrap_or_default().to_owned();
        if let Some(details) = error["data"]["details"].as_str() {
            message = format!("{message} ({details})");
        } else if let Some(details) = error["data"].as_str() {
            message = format!("{message} ({details})");
        }
        Self::new(error["code"].as_i64().unwrap_or(INTERNAL), message)
    }

    fn to_value(&self) -> Value {
        json!({"code": self.code, "message": self.message})
    }
}

/// A message of the agent that is not a reply.
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// The agent closed its output.
    Closed,
}

/// The program and environment of an agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Text written to the standard input of the process before any message.
    pub input: String,
}

type Waiting = Sender<Result<Value, AcpError>>;

/// A running agent process and its requests in flight.
pub struct Connection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Waiting>>,
    stopped: AtomicBool,
    errors: Mutex<String>,
}

impl Connection {
    /// Starts the agent in `cwd`. `sink` receives each message on the thread that reads the
    /// output of the agent, so it must not block.
    pub fn spawn(
        launch: &Launch,
        cwd: &str,
        sink: impl Fn(&Arc<Self>, Incoming) + Send + 'static,
    ) -> std::io::Result<Arc<Self>> {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take();
        if let Some(pipe) = stdin.as_mut().filter(|_| !launch.input.is_empty()) {
            let _ = pipe.write_all(launch.input.as_bytes());
        }
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
            let _ = child.kill();
            return Err(std::io::Error::other("the process has no output pipes"));
        };
        let conn = Arc::new(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            next: AtomicU64::new(0),
            pending: Mutex::default(),
            stopped: AtomicBool::new(false),
            errors: Mutex::default(),
        });
        let reader = conn.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                if input.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                    reader.route(message, &sink);
                }
            }
            reader.finish();
            sink(&reader, Incoming::Closed);
        });
        let tail = conn.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(stderr);
            let mut line = Vec::new();
            loop {
                line.clear();
                if input.read_until(b'\n', &mut line).unwrap_or(0) == 0 {
                    break;
                }
                let mut errors = tail.errors.lock().unwrap_or_else(PoisonError::into_inner);
                errors.push_str(&String::from_utf8_lossy(&line));
                if errors.len() > STDERR_TAIL {
                    let mut cut = errors.len() - STDERR_TAIL;
                    while !errors.is_char_boundary(cut) {
                        cut += 1;
                    }
                    errors.drain(..cut);
                }
            }
        });
        Ok(conn)
    }

    fn route(self: &Arc<Self>, mut message: Value, sink: &impl Fn(&Arc<Self>, Incoming)) {
        let params = message
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_default();
        match (message["method"].as_str(), message.get("id")) {
            (Some(method), Some(id)) => sink(
                self,
                Incoming::Request {
                    id: id.clone(),
                    method: method.to_owned(),
                    params,
                },
            ),
            (Some(method), None) => sink(
                self,
                Incoming::Notification {
                    method: method.to_owned(),
                    params,
                },
            ),
            (None, Some(id)) => {
                let Some(waiting) = id.as_u64().and_then(|id| self.lock_pending().remove(&id))
                else {
                    return;
                };
                let reply = match message.get("error") {
                    Some(error) => Err(AcpError::from_value(error)),
                    None => Ok(message["result"].take()),
                };
                let _ = waiting.send(reply);
            }
            _ => {}
        }
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Waiting>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish(&self) {
        self.lock_pending().clear();
        if let Ok(mut child) = self.child.lock()
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn write(&self, message: &Value) -> Result<(), AcpError> {
        let mut text = serde_json::to_string(message).unwrap_or_default();
        text.push('\n');
        let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let closed = || AcpError::new(CLOSED, "The agent process has ended.");
        let pipe = stdin.as_mut().ok_or_else(closed)?;
        pipe.write_all(text.as_bytes())
            .and_then(|()| pipe.flush())
            .map_err(|_| closed())
    }

    /// Sends a request and waits for its reply.
    pub fn request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        let id = self.next.fetch_add(1, Relaxed) + 1;
        let (tx, rx) = channel();
        self.lock_pending().insert(id, tx);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.write(&message) {
            self.lock_pending().remove(&id);
            return Err(error);
        }
        rx.recv()
            .unwrap_or_else(|_| Err(AcpError::new(CLOSED, "The agent process has ended.")))
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Answers a request of the agent.
    pub fn respond(&self, id: &Value, result: Result<Value, AcpError>) {
        let message = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error.to_value()}),
        };
        let _ = self.write(&message);
    }

    /// Ends the process. Closing its input first lets agents started through a launcher
    /// stop together with it.
    pub fn stop(&self) {
        self.stopped.store(true, Relaxed);
        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
    }

    /// Whether [`Connection::stop`] ended the process.
    pub fn was_stopped(&self) -> bool {
        self.stopped.load(Relaxed)
    }

    /// The end of what the agent wrote to its error output.
    pub fn error_output(&self) -> String {
        self.errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .trim()
            .to_owned()
    }
}

/// A way to sign in that the agent offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: AuthKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthKind {
    /// The agent signs in itself after `authenticate`.
    Agent,
    /// The user runs the agent with these extra arguments and variables in a terminal.
    Terminal {
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
}

/// What the agent can do with past sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `session/list` is available.
    pub list: bool,
    /// `session/load` is available and replays the conversation.
    pub load: bool,
    /// `session/resume` is available and replays nothing.
    pub resume: bool,
    /// Prompts may contain images.
    pub image: bool,
    /// Prompts may contain resources with their text.
    pub embedded_context: bool,
}

/// The session capabilities of an `initialize` result.
pub fn capabilities(init: &Value) -> Capabilities {
    let caps = &init["agentCapabilities"];
    let session = &caps["sessionCapabilities"];
    Capabilities {
        list: session["list"].is_object() || session["list"] == true,
        load: caps["loadSession"] == true,
        resume: session["resume"].is_object() || session["resume"] == true,
        image: caps["promptCapabilities"]["image"] == true,
        embedded_context: caps["promptCapabilities"]["embeddedContext"] == true,
    }
}

/// A session of a `session/list` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    /// Seconds since the Unix epoch.
    pub updated: Option<i64>,
}

/// The sessions of a `session/list` result and the cursor of the next page.
pub fn listed_sessions(result: &Value) -> (Vec<ListedSession>, Option<String>) {
    let list = result["sessions"].as_array().map(Vec::as_slice);
    let sessions = list
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            Some(ListedSession {
                id: item["sessionId"].as_str()?.to_owned(),
                cwd: item["cwd"].as_str().unwrap_or_default().to_owned(),
                title: item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                    .map(str::to_owned),
                updated: item["updatedAt"].as_str().and_then(unix_time),
            })
        })
        .collect();
    let next = result["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    (sessions, next)
}

/// Seconds since the Unix epoch of an ISO 8601 time such as `2025-10-29T14:22:15Z`. A fraction
/// of a second is ignored and an offset such as `+02:00` is applied.
fn unix_time(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(['T', ' '])?;
    let mut parts = date.split('-');
    let (year, month, day) = (
        parts.next()?.parse::<i64>().ok()?,
        parts.next()?.parse::<i64>().ok()?,
        parts.next()?.parse::<i64>().ok()?,
    );
    let at = time.find(['Z', '+', '-']).unwrap_or(time.len());
    let (clock, zone) = time.split_at(at);
    let mut fields = clock.split(':');
    let hour = fields.next()?.parse::<i64>().ok()?;
    let minute = fields.next()?.parse::<i64>().ok()?;
    let second = fields
        .next()
        .and_then(|second| second.split('.').next()?.parse::<i64>().ok())
        .unwrap_or(0);
    let offset = match zone.as_bytes().first() {
        Some(sign @ (b'+' | b'-')) => {
            let (h, m) = zone[1..].split_once(':').unwrap_or((&zone[1..], "0"));
            let seconds = h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60;
            if *sign == b'+' { seconds } else { -seconds }
        }
        _ => 0,
    };
    // Days since 1970-01-01 of a date of the proleptic Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// The sign-in methods of an `initialize` result. Methods of other types are left out.
pub fn auth_methods(value: &Value) -> Vec<AuthMethod> {
    let text = |item: &Value, key: &str| item[key].as_str().unwrap_or_default().to_owned();
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|item| {
            let id = text(item, "id");
            if id.is_empty() {
                return None;
            }
            let kind = match item["type"].as_str() {
                None | Some("agent") => AuthKind::Agent,
                Some("terminal") => AuthKind::Terminal {
                    args: item["args"]
                        .as_array()
                        .map(|args| {
                            args.iter()
                                .filter_map(|arg| arg.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    env: environment(&item["env"]),
                },
                Some(_) => return None,
            };
            let name = text(item, "name");
            Some(AuthMethod {
                name: if name.is_empty() { id.clone() } else { name },
                description: text(item, "description"),
                id,
                kind,
            })
        })
        .collect()
}

fn environment(value: &Value) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = match value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                Some((
                    item["name"].as_str()?.to_owned(),
                    item["value"].as_str()?.to_owned(),
                ))
            })
            .collect(),
        _ => Vec::new(),
    };
    pairs.sort();
    pairs
}

/// A session setting with a fixed set of values: a config option of type `select`, or the
/// session modes of agents that only offer those.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    /// `(value, name)` pairs.
    pub values: Vec<(String, String)>,
    pub current: String,
    /// Whether the values are session modes, which are set with `session/set_mode`.
    pub legacy_mode: bool,
}

impl Choice {
    pub fn index(&self) -> Option<usize> {
        self.values
            .iter()
            .position(|(value, _)| *value == self.current)
    }
}

/// The select options of a `configOptions` list, in the order of the agent.
pub fn config_options(value: &Value) -> Vec<Choice> {
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter(|item| item["type"] == "select")
        .filter_map(|item| {
            let mut values = Vec::new();
            for entry in item["options"].as_array()? {
                let group = entry["options"].as_array();
                for option in group.map_or(std::slice::from_ref(entry), Vec::as_slice) {
                    values.push((
                        option["value"].as_str()?.to_owned(),
                        option["name"].as_str().unwrap_or_default().to_owned(),
                    ));
                }
            }
            let id = item["id"].as_str()?.to_owned();
            let name = item["name"].as_str().unwrap_or(&id).to_owned();
            Some(Choice {
                category: item["category"].as_str().map(str::to_owned),
                current: item["currentValue"].as_str()?.to_owned(),
                id,
                name,
                values,
                legacy_mode: false,
            })
        })
        .collect()
}

/// The session modes of a `session/new` result as one choice.
pub fn session_modes(value: &Value) -> Option<Choice> {
    let values: Vec<(String, String)> = value["availableModes"]
        .as_array()?
        .iter()
        .filter_map(|mode| {
            let id = mode["id"].as_str()?;
            Some((
                id.to_owned(),
                mode["name"].as_str().unwrap_or(id).to_owned(),
            ))
        })
        .collect();
    let current = value["currentModeId"].as_str()?.to_owned();
    (!values.is_empty()).then(|| Choice {
        id: "mode".to_owned(),
        name: "Mode".to_owned(),
        category: Some("mode".to_owned()),
        values,
        current,
        legacy_mode: true,
    })
}

/// A piece of what a tool call produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Diff {
        path: String,
        old: Option<String>,
        new: String,
    },
    /// The terminal of a `terminal/create` request, by the id the agent knows it by.
    Terminal(String),
}

/// An image of a content block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub mime: String,
    /// Standard base64. Empty when the image is larger than [`crate::pictures::MAX_BYTES`].
    pub data: String,
    /// The size of the image after decoding.
    pub bytes: usize,
}

/// The image of a content block, `None` for a block of another type or without inline data.
fn image(block: &Value) -> Option<Image> {
    if block["type"] != "image" {
        return None;
    }
    let data = block["data"].as_str().filter(|data| !data.is_empty())?;
    let bytes = data.trim_end_matches('=').len() * 3 / 4;
    Some(Image {
        mime: block["mimeType"].as_str().unwrap_or_default().to_owned(),
        data: if bytes > crate::pictures::MAX_BYTES {
            String::new()
        } else {
            data.to_owned()
        },
        bytes,
    })
}

/// The reported fields of a tool call. A field that is `None` was not reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolReport {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub content: Option<Vec<Content>>,
    /// The images among the content, reported together with it.
    pub images: Option<Vec<Image>>,
}

/// An entry of the plan of the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    pub text: String,
    pub status: String,
}

/// A command the agent offers in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCommand {
    /// The name without the leading slash.
    pub name: String,
    pub description: String,
}

/// What a `session/update` notification says.
#[derive(Debug, PartialEq, Eq)]
pub enum Update {
    Message {
        id: Option<String>,
        text: String,
    },
    /// A message of the user, replayed when a stored session is loaded.
    UserMessage {
        id: Option<String>,
        text: String,
    },
    Thought {
        id: Option<String>,
        text: String,
    },
    /// An image in a message of the agent.
    Image(Image),
    /// An image in a message of the user, replayed when a stored session is loaded.
    UserImage(Image),
    Tool(ToolReport),
    Plan(Vec<PlanEntry>),
    Options(Vec<Choice>),
    Mode(String),
    Commands(Vec<AgentCommand>),
    Ignored,
}

fn tool_report(update: &Value) -> Option<ToolReport> {
    let text = |key: &str| update[key].as_str().map(str::to_owned);
    let content = update["content"].as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| match item["type"].as_str()? {
                "content" => Some(Content::Text(
                    item["content"]["text"].as_str().map(str::to_owned)?,
                )),
                "diff" => Some(Content::Diff {
                    path: item["path"].as_str()?.to_owned(),
                    old: match &item["oldText"] {
                        Value::Null => None,
                        text => Some(text.as_str()?.to_owned()),
                    },
                    new: item["newText"].as_str()?.to_owned(),
                }),
                "terminal" => Some(Content::Terminal(item["terminalId"].as_str()?.to_owned())),
                _ => None,
            })
            .collect()
    });
    let images = update["content"].as_array().map(|items| {
        items
            .iter()
            .filter(|item| item["type"] == "content")
            .filter_map(|item| image(&item["content"]))
            .collect()
    });
    Some(ToolReport {
        id: text("toolCallId")?,
        title: text("title"),
        status: text("status"),
        kind: text("kind"),
        content,
        images,
    })
}

fn commands(value: &Value) -> Vec<AgentCommand> {
    let list = value.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter_map(|item| {
            let name = item["name"].as_str()?.trim().trim_start_matches('/');
            (!name.is_empty()).then(|| AgentCommand {
                name: name.to_owned(),
                description: item["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// Reads the `update` of a `session/update` notification.
pub fn update(update: &Value) -> Update {
    let chunk = || {
        let text = update["content"]["text"].as_str()?;
        Some((
            update["messageId"].as_str().map(str::to_owned),
            text.to_owned(),
        ))
    };
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") => match chunk() {
            Some((id, text)) => Update::Message { id, text },
            None => image(&update["content"]).map_or(Update::Ignored, Update::Image),
        },
        Some("user_message_chunk") => match chunk() {
            Some((id, text)) => Update::UserMessage { id, text },
            None => image(&update["content"]).map_or(Update::Ignored, Update::UserImage),
        },
        Some("agent_thought_chunk") => {
            chunk().map_or(Update::Ignored, |(id, text)| Update::Thought { id, text })
        }
        Some("tool_call" | "tool_call_update") => {
            tool_report(update).map_or(Update::Ignored, Update::Tool)
        }
        Some("plan") => Update::Plan(
            update["entries"]
                .as_array()
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            Some(PlanEntry {
                                text: entry["content"].as_str()?.to_owned(),
                                status: entry["status"].as_str().unwrap_or("pending").to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        Some("config_option_update") => Update::Options(config_options(&update["configOptions"])),
        Some("available_commands_update") => {
            Update::Commands(commands(&update["availableCommands"]))
        }
        Some("current_mode_update") => update["currentModeId"]
            .as_str()
            .map_or(Update::Ignored, |id| Update::Mode(id.to_owned())),
        _ => Update::Ignored,
    }
}

/// An option of a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

/// The tool call and the options of a `session/request_permission` request.
pub fn permission_request(params: &Value) -> Option<(ToolReport, Vec<PermissionOption>)> {
    let tool = tool_report(&params["toolCall"])?;
    let options = params["options"]
        .as_array()?
        .iter()
        .filter_map(|option| {
            Some(PermissionOption {
                id: option["optionId"].as_str()?.to_owned(),
                name: option["name"].as_str().unwrap_or_default().to_owned(),
                kind: option["kind"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect::<Vec<_>>();
    (!options.is_empty()).then_some((tool, options))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_payloads_are_read_into_typed_values() {
        let methods = auth_methods(&json!([
            {"id": "chat-gpt", "name": "ChatGPT"},
            {"id": "login", "name": "Login", "type": "terminal", "args": ["--cli", "auth"], "env": {"B": "2", "A": "1"}},
            {"id": "key", "name": "Key", "type": "env_var"},
        ]));
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0].kind, AuthKind::Agent);
        assert_eq!(
            methods[1].kind,
            AuthKind::Terminal {
                args: vec!["--cli".into(), "auth".into()],
                env: vec![("A".into(), "1".into()), ("B".into(), "2".into())],
            }
        );

        let options = config_options(&json!([
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "b",
             "options": [{"group": "g", "name": "G", "options": [{"value": "a", "name": "A"}]}, {"value": "b", "name": "B"}]},
            {"id": "brave", "name": "Brave", "type": "boolean", "currentValue": true},
        ]));
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].values.len(), 2);
        assert_eq!(options[0].index(), Some(1));

        let modes = session_modes(&json!({
            "currentModeId": "ask",
            "availableModes": [{"id": "ask", "name": "Ask"}, {"id": "code"}],
        }))
        .unwrap();
        assert_eq!(modes.values[1], ("code".to_owned(), "code".to_owned()));
        assert!(modes.legacy_mode);

        assert_eq!(
            update(
                &json!({"sessionUpdate": "agent_message_chunk", "messageId": "m", "content": {"type": "text", "text": "Hi"}})
            ),
            Update::Message {
                id: Some("m".into()),
                text: "Hi".into()
            }
        );
        let Update::Tool(report) = update(&json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
            "content": [
                {"type": "diff", "path": "/w/a.rs", "oldText": null, "newText": "x"},
                {"type": "content", "content": {"type": "text", "text": "done"}},
                {"type": "terminal", "terminalId": "t"},
            ],
        })) else {
            panic!("expected a tool report");
        };
        assert_eq!((report.id.as_str(), report.title), ("c1", None));
        assert_eq!(report.status.as_deref(), Some("completed"));
        assert_eq!(report.content.unwrap().len(), 3);
        assert_eq!(
            update(&json!({"sessionUpdate": "usage_update"})),
            Update::Ignored
        );

        let (tool, choices) = permission_request(&json!({
            "toolCall": {"toolCallId": "c1", "title": "Run ls"},
            "options": [{"optionId": "once", "name": "Allow", "kind": "allow_once"}],
        }))
        .unwrap();
        assert_eq!(tool.title.as_deref(), Some("Run ls"));
        assert_eq!(choices[0].id, "once");
    }
}
