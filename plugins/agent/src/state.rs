//! The state shared by the event handlers and the threads that talk to the agent.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde_json::{Value, json};
use winc_plugin::Host;

use crate::acp::{
    self, AgentCommand, Choice, Connection, Content, Launch, PermissionOption, PlanEntry,
    ToolReport,
};
use crate::agents::{AgentInfo, DEFAULT_AGENT};
use crate::pictures::{Pic, Pictures};
use crate::review::Change;
use crate::store::Memory;
use crate::winc::Position;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub anthropic_key_file: String,
    pub openai_key_file: String,
    pub gemini_key_file: String,
}

impl Settings {
    pub fn read(values: &Value) -> Self {
        let text = |key: &str| values[key].as_str().unwrap_or_default().trim().to_owned();
        Self {
            anthropic_key_file: text("anthropicApiKeyFile"),
            openai_key_file: text("openaiApiKeyFile"),
            gemini_key_file: text("geminiApiKeyFile"),
        }
    }
}

/// The folder of the window: on this machine, or on an SSH host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// The path of the folder on the machine that holds it.
    pub path: String,
    /// The SSH target as Winc shows it, `None` for a folder on this machine.
    pub host: Option<String>,
}

impl Workspace {
    pub fn local(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            host: None,
        }
    }

    /// The `{path, remote}` fields that name `path` on the machine of the folder.
    pub fn place(&self, path: &str) -> Value {
        match &self.host {
            Some(host) => json!({"path": null, "remote": {"host": host, "path": path}}),
            None => json!({"path": path, "remote": null}),
        }
    }

    /// Whether `path` is an absolute path inside the folder.
    pub fn contains(&self, path: &str) -> bool {
        match self.host {
            Some(_) => remote_inside(&self.path, path),
            None => inside(&self.path, path),
        }
    }

    /// The text that tells folders apart in the saved sessions.
    pub fn key(&self) -> String {
        match &self.host {
            Some(host) => format!("{host}:{}", self.path),
            None => self.path.clone(),
        }
    }
}

/// Whether `path` is an absolute path on a remote host that lies in `root`. Only the text is
/// compared.
pub fn remote_inside(root: &str, path: &str) -> bool {
    let root = root.trim_end_matches('/');
    path.starts_with('/')
        && !path.split('/').any(|part| part == "..")
        && (path == root
            || path
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// A past session in the history view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub id: String,
    pub title: String,
    /// Seconds since the Unix epoch.
    pub time: Option<i64>,
}

/// How far the connection to the agent has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No agent process.
    Idle,
    /// Installing or starting the agent. The text says what is going on.
    Working(String),
    /// The agent wants the user to sign in.
    NeedAuth,
    /// A session is open.
    Ready,
    /// The agent could not be started or stopped. The text says why.
    Failed(String),
}

/// What a tool call has produced so far.
pub struct Tool {
    pub id: String,
    pub title: String,
    pub status: String,
    pub content: Vec<Content>,
    /// The images among the content.
    pub pics: Vec<Pic>,
    pub prompt: Option<Prompt>,
    /// The ACP kind of the tool, such as `edit` or `execute`.
    pub kind: String,
    /// Whether the details of the call are shown.
    pub open: bool,
    /// Whether the diffs of the finished call have been recorded as changes.
    pub recorded: bool,
}

/// A permission request that waits for the user.
pub struct Prompt {
    pub options: Vec<PermissionOption>,
    pub answer: Sender<Option<String>>,
}

/// An entry of the conversation as the page shows it.
pub enum Item {
    User(String),
    Agent {
        id: u64,
        message: Option<String>,
        text: String,
    },
    Thought {
        id: u64,
        message: Option<String>,
        text: String,
        open: bool,
    },
    Tool(usize),
    /// The labels of the code that the user added to the message above.
    Context(Vec<String>),
    /// An image in the message of the agent, or one the user attached when `user` is set.
    Image {
        pic: Pic,
        user: bool,
    },
    Plan(Vec<PlanEntry>),
    Notice {
        text: String,
        tone: &'static str,
    },
    /// A muted separator that marks where an earlier session ends.
    Boundary(String),
}

/// What a confirmation asks before it starts a new chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leave {
    NewChat,
    /// Switch to the agent with this id.
    Agent(String),
    /// Open the past chat at this index of the history view.
    History(usize),
}

/// An action that waits for the user to confirm it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    Leave(Leave),
    RejectAll,
}

/// An image that the user attached to the message being written.
pub struct Attachment {
    pub id: u64,
    pub pic: Pic,
    pub mime: &'static str,
    /// Standard base64.
    pub data: String,
}

/// Code that the user added from an editor to the message being written.
pub struct ContextItem {
    pub id: u64,
    /// The identifier of the document in Winc.
    pub document: u64,
    /// The file name, or the name of the document when it is not saved.
    pub name: String,
    /// The path on the machine that holds the document, `None` for an unsaved document.
    pub path: Option<String>,
    pub language: String,
    /// The first and the last selected place, in document order.
    pub start: Position,
    pub end: Position,
    pub text: String,
}

/// A message typed during a turn that is not sent yet.
pub struct Queued {
    pub id: u64,
    pub text: String,
    pub images: Vec<Attachment>,
    pub context: Vec<ContextItem>,
}

/// A terminal that the agent opened through `terminal/create`.
pub struct Term {
    /// The id the agent knows it by.
    pub id: String,
    /// The id in Winc, `None` once the terminal is released.
    pub winc: Option<u64>,
    pub command: String,
    /// The output limit the agent asked for.
    pub limit: Option<usize>,
    /// The end of the output, as shown on the tool call.
    pub tail: String,
    /// The tail reads started and the last one applied, so that a late read is dropped.
    pub reads: u64,
    pub applied: u64,
}

/// A sign in command that runs in a Winc terminal.
pub struct AuthRun {
    /// The id of the terminal once it is open.
    pub terminal: Option<u64>,
}

/// A part of the page that has to be drawn again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dirty {
    Status,
    Chat,
    Plan,
    /// The area above the composer: plan, confirmation and changes.
    Review,
    Actions,
    /// The save button of the setup view of the custom agent.
    Setup,
    /// The commands listed above the composer.
    Commands,
    /// The images and the code attached to the message being written.
    Attachments,
    /// The agent list of the picker.
    Picker,
    /// The streamed text of an agent message or thought, by its entry id.
    Text(u64),
    Tool(usize),
}

impl Dirty {
    /// The parts that do not belong to one entry of the conversation.
    pub const ALL: [Dirty; 7] = [
        Dirty::Status,
        Dirty::Chat,
        Dirty::Plan,
        Dirty::Review,
        Dirty::Actions,
        Dirty::Commands,
        Dirty::Attachments,
    ];
}

pub struct State {
    pub settings: Settings,
    pub memory: Memory,
    pub workspace: Option<Workspace>,
    /// Whether the SSH connection of the folder is lost or stalled.
    pub link_lost: bool,
    pub opened: bool,
    /// The id of the chosen agent.
    pub provider: String,
    /// The agents of the picker.
    pub agents: Vec<AgentInfo>,
    /// Whether the picker replaces the chat and composer.
    pub picking: bool,
    /// The text typed in the filter of the picker.
    pub filter: String,
    /// The highlighted entry of the picker, as an index into the entries that match the filter.
    pub picker_at: usize,
    /// Whether the history view replaces the chat and composer.
    pub history_open: bool,
    /// The past sessions of the history view, newest first.
    pub history: Vec<HistoryEntry>,
    /// Whether the list of past sessions is being read.
    pub history_loading: bool,
    /// The entry of the history view whose first message is shown.
    pub history_detail: Option<usize>,
    /// What the agent can do with past sessions.
    pub caps: acp::Capabilities,
    /// The title of the open session, from its first message.
    pub session_title: Option<String>,
    /// Whether the agent is replaying a stored session.
    pub replaying: bool,
    /// The id of the user message that the replay is adding chunks to.
    pub replay_message: Option<String>,
    /// Whether the working line is being redrawn on a timer.
    pub ticker: bool,
    /// The dots after the word on the working line, 0 to 3.
    pub dots: usize,
    /// Whether the setup view of the custom agent is shown although a command is stored.
    pub editing_custom: bool,
    /// Whether the details of a connection error are open.
    pub details_open: bool,
    /// The text of the command and argument inputs of the setup view.
    pub custom_draft: (String, String),
    pub plan_open: bool,
    pub changes_open: bool,
    /// What the input box was last drawn with: disabled flag and placeholder.
    pub input_look: String,
    /// The faded icon the chat view was last drawn with, as text. `None` when it had none.
    pub backdrop_seen: Option<String>,
    /// Whether the chat was last drawn without its sentence because the dock has content.
    pub compact_seen: bool,
    /// The names of the commands listed above the composer when it was last drawn.
    pub shown_commands: Vec<String>,
    /// The highlighted command of the list above the composer.
    pub slash_at: usize,
    /// Whether Escape closed the list of commands. It opens again when the input changes.
    pub slash_closed: bool,
    pub phase: Phase,
    /// Counts the connections made, so that late results of an old one are dropped.
    pub generation: u64,
    pub connection: Option<Arc<Connection>>,
    pub launch: Option<Launch>,
    pub session: Option<String>,
    pub auth: Vec<acp::AuthMethod>,
    pub choices: Vec<Choice>,
    /// The commands the agent offers in the session.
    pub commands: Vec<AgentCommand>,
    pub items: Vec<Item>,
    pub tools: Vec<Tool>,
    pub changes: Vec<Change>,
    /// The diff id of each file with an open comparison tab.
    pub open_diffs: HashMap<PathBuf, String>,
    /// Counts the reads of the change list, so that a late result is dropped.
    pub review_seq: u64,
    pub terminals: Vec<Term>,
    pub auth_run: Option<AuthRun>,
    pub input: String,
    /// The images attached to the message being written.
    pub attachments: Vec<Attachment>,
    /// The code added to the message being written.
    pub context: Vec<ContextItem>,
    /// The images of the chat that Winc holds.
    pub pictures: Pictures,
    pub prompting: bool,
    /// Counts the turns started, so that the watcher of an old turn ends.
    pub turn: u64,
    /// The index in `tools` of the first tool call of the running turn.
    pub turn_tools: usize,
    /// When the agent last sent text or a tool call in the running turn.
    pub last_activity: Instant,
    /// Whether nothing is arriving from the agent in the running turn.
    pub quiet: bool,
    /// The messages typed during a turn, in the order they are sent.
    pub queue: Vec<Queued>,
    /// The queued message to send as soon as the cancelled turn has ended.
    pub send_now: Option<u64>,
    /// Whether the queued messages wait because the user stopped the reply.
    pub paused: bool,
    /// The action that waits for a confirmation.
    pub confirm: Option<Confirm>,
    /// The key of the last text the agent wrote to each file, by path.
    pub last_written: HashMap<String, u64>,
    pub next_id: u64,
    pub dirty: Vec<Dirty>,
    pub flushing: bool,
}

impl State {
    pub fn new() -> Self {
        Self {
            settings: Settings::default(),
            memory: Memory::default(),
            workspace: None,
            link_lost: false,
            opened: false,
            provider: DEFAULT_AGENT.to_owned(),
            agents: Vec::new(),
            picking: false,
            filter: String::new(),
            picker_at: 0,
            history_open: false,
            history: Vec::new(),
            history_loading: false,
            history_detail: None,
            caps: acp::Capabilities::default(),
            session_title: None,
            replaying: false,
            replay_message: None,
            ticker: false,
            dots: 0,
            editing_custom: false,
            details_open: false,
            custom_draft: (String::new(), String::new()),
            plan_open: false,
            changes_open: false,
            input_look: String::new(),
            backdrop_seen: None,
            compact_seen: false,
            shown_commands: Vec::new(),
            slash_at: 0,
            slash_closed: false,
            phase: Phase::Idle,
            generation: 0,
            connection: None,
            launch: None,
            session: None,
            auth: Vec::new(),
            choices: Vec::new(),
            commands: Vec::new(),
            items: Vec::new(),
            tools: Vec::new(),
            changes: Vec::new(),
            open_diffs: HashMap::new(),
            review_seq: 0,
            terminals: Vec::new(),
            auth_run: None,
            input: String::new(),
            attachments: Vec::new(),
            context: Vec::new(),
            pictures: Pictures::default(),
            prompting: false,
            turn: 0,
            turn_tools: 0,
            last_activity: Instant::now(),
            quiet: false,
            queue: Vec::new(),
            send_now: None,
            paused: false,
            confirm: None,
            last_written: HashMap::new(),
            next_id: 0,
            dirty: Vec::new(),
            flushing: false,
        }
    }

    /// Marks the terminals of the agent as released. The Winc ids to release are returned.
    pub fn retire_terminals(&mut self) -> Vec<u64> {
        self.terminals
            .iter_mut()
            .filter_map(|term| term.winc.take())
            .collect()
    }

    /// Adds `text` to the last entry when it is part of the same message, else starts one.
    pub fn add_message(
        &mut self,
        message: Option<String>,
        text: &str,
        thought: bool,
    ) -> (u64, bool) {
        if let Some(last) = self.items.last_mut() {
            match last {
                Item::Agent {
                    id,
                    message: at,
                    text: shown,
                } if !thought && (message.is_none() || *at == message) => {
                    shown.push_str(text);
                    return (*id, false);
                }
                Item::Thought {
                    id,
                    message: at,
                    text: shown,
                    ..
                } if thought && (message.is_none() || *at == message) => {
                    shown.push_str(text);
                    return (*id, false);
                }
                _ => {}
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        let text = text.to_owned();
        self.items.push(if thought {
            Item::Thought {
                id,
                message,
                text,
                open: false,
            }
        } else {
            Item::Agent { id, message, text }
        });
        (id, true)
    }

    /// Adds a chunk of a replayed message of the user. A chunk of the same message, or one
    /// without an id that follows a message of the user, continues the last entry.
    pub fn add_user_chunk(&mut self, message: Option<String>, text: &str) {
        let continues = match (&message, &self.replay_message) {
            (Some(id), Some(known)) => id == known,
            (None, _) => true,
            _ => false,
        };
        if !(continues && matches!(self.items.last(), Some(Item::User(_)))) {
            self.replay_message = message;
            self.items.push(Item::User(String::new()));
        }
        if let Some(Item::User(shown)) = self.items.last_mut() {
            shown.push_str(text);
            let kept = crate::history::strip_context(shown).len();
            shown.truncate(kept);
            if shown.is_empty() {
                self.items.pop();
            }
        }
    }

    /// Applies a report of a tool call, adding the call to the conversation when it is new.
    pub fn report_tool(&mut self, report: ToolReport) -> (usize, bool) {
        let found = self.tools.iter().position(|tool| tool.id == report.id);
        let at = found.unwrap_or_else(|| {
            self.tools.push(Tool {
                id: report.id.clone(),
                title: String::new(),
                status: "pending".to_owned(),
                content: Vec::new(),
                pics: Vec::new(),
                prompt: None,
                kind: String::new(),
                open: false,
                recorded: false,
            });
            self.tools.len() - 1
        });
        if let Some(images) = report.images {
            let pics = images
                .into_iter()
                .map(|image| self.pictures.admit(&image.mime, image.data, image.bytes))
                .collect();
            self.tools[at].pics = pics;
        }
        let tool = &mut self.tools[at];
        if let Some(title) = report.title {
            tool.title = title;
        }
        if let Some(status) = report.status {
            tool.status = status;
        }
        if let Some(kind) = report.kind {
            tool.kind = kind;
        }
        if let Some(content) = report.content {
            tool.content = content;
        }
        if found.is_none() {
            self.items.push(Item::Tool(at));
        }
        (at, found.is_none())
    }

    /// Forgets the conversation. The waiting requests are returned to be answered.
    pub fn reset_chat(&mut self) -> Vec<Sender<Option<String>>> {
        let waiting = self.take_waiting();
        self.items.clear();
        self.tools.clear();
        self.terminals.clear();
        self.attachments.clear();
        self.context.clear();
        self.prompting = false;
        self.quiet = false;
        self.queue.clear();
        self.send_now = None;
        self.paused = false;
        self.confirm = None;
        waiting
    }

    /// Whether leaving this chat would drop a running reply or queued messages. The changes to
    /// review belong to the files and stay.
    pub fn needs_leave_confirm(&self) -> bool {
        self.prompting || !self.queue.is_empty()
    }

    /// Whether a permission request waits for the user.
    pub fn waiting_approval(&self) -> bool {
        self.tools.iter().any(|tool| tool.prompt.is_some())
    }

    /// Whether the chat shows messages or tool calls of the agent or the user.
    pub fn conversation_shown(&self) -> bool {
        self.items.iter().any(|item| {
            matches!(
                item,
                Item::User(_)
                    | Item::Agent { .. }
                    | Item::Thought { .. }
                    | Item::Tool(_)
                    | Item::Image { .. }
            )
        })
    }

    /// Whether the running turn has a tool call that has not finished or that waits for the
    /// user.
    pub fn tool_active(&self) -> bool {
        self.tools.get(self.turn_tools..).is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.prompt.is_some() || matches!(tool.status.as_str(), "pending" | "in_progress")
            })
        })
    }

    /// Adds a message to the end of the queue.
    pub fn enqueue(&mut self, text: String, images: Vec<Attachment>, context: Vec<ContextItem>) {
        self.next_id += 1;
        self.queue.push(Queued {
            id: self.next_id,
            text,
            images,
            context,
        });
    }

    /// Removes and returns the next queued message. The message chosen with Send now goes
    /// first, then the oldest.
    pub fn next_queued(&mut self) -> Option<Queued> {
        let chosen = self
            .send_now
            .take()
            .and_then(|id| self.queue.iter().position(|queued| queued.id == id));
        let at = chosen.unwrap_or(0);
        (at < self.queue.len()).then(|| self.queue.remove(at))
    }

    /// Adds an image to the end of the conversation.
    pub fn add_image(&mut self, image: acp::Image, user: bool) {
        let pic = self.pictures.admit(&image.mime, image.data, image.bytes);
        self.items.push(Item::Image { pic, user });
    }

    /// Lets Winc drop the images that no entry of the chat, tool call, queued message or
    /// attachment shows.
    pub fn free_pictures(&mut self) {
        if self.pictures.is_empty() {
            return;
        }
        let mut used: HashSet<String> = HashSet::new();
        let mut note = |pic: &Pic| {
            if let Some(key) = pic.key() {
                used.insert(key.to_owned());
            }
        };
        for item in &self.items {
            if let Item::Image { pic, .. } = item {
                note(pic);
            }
        }
        self.tools
            .iter()
            .flat_map(|tool| &tool.pics)
            .for_each(&mut note);
        self.attachments.iter().for_each(|image| note(&image.pic));
        self.queue
            .iter()
            .flat_map(|queued| &queued.images)
            .for_each(|image| note(&image.pic));
        self.pictures.retain(|key| used.contains(key));
    }

    /// Takes the requests of the agent that wait for the user and marks them cancelled. Tool
    /// calls that have not finished are marked cancelled too.
    pub fn take_waiting(&mut self) -> Vec<Sender<Option<String>>> {
        self.tools
            .iter_mut()
            .filter_map(|tool| tool.prompt.take())
            .map(|prompt| prompt.answer)
            .collect()
    }

    pub fn cancel_unfinished_tools(&mut self) {
        for tool in &mut self.tools {
            if matches!(tool.status.as_str(), "pending" | "in_progress") {
                "cancelled".clone_into(&mut tool.status);
            }
        }
    }
}

/// Answers the waiting requests of [`State::take_waiting`] as cancelled.
pub fn answer_cancelled(waiting: Vec<Sender<Option<String>>>) {
    for answer in waiting {
        let _ = answer.send(None);
    }
}

/// The connection to Winc and the shared state.
#[derive(Clone)]
pub struct Ctx {
    pub host: Host,
    pub state: Arc<Mutex<State>>,
}

impl Ctx {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn tr(&self, key: &str) -> String {
        self.host.tr(key).to_owned()
    }

    pub fn format(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.host.messages().format(key, args)
    }
}

/// Whether `path` is an absolute path inside the folder `root`. Links are resolved for the part
/// of the path that exists.
pub fn inside(root: &str, path: &str) -> bool {
    workspace_path(root, path).is_some()
}

/// Return the resolved file under the workspace name Winc uses for documents.
pub fn workspace_path(root: &str, path: &str) -> Option<PathBuf> {
    let given = Path::new(path);
    if !given.is_absolute() || given.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    let real_root = std::fs::canonicalize(root).ok()?;
    let mut existing = given;
    let mut rest = Vec::new();
    while let Err(error) = std::fs::symlink_metadata(existing) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return None;
        }
        rest.push(existing.file_name()?);
        existing = existing.parent()?;
    }
    let mut resolved = std::fs::canonicalize(existing).ok()?;
    resolved.extend(rest.iter().rev());
    Some(Path::new(root).join(resolved.strip_prefix(real_root).ok()?))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Item, State};
    use crate::acp::{self, Update};
    use crate::pictures::{Pic, Pictures, Skip};

    #[test]
    fn queued_messages_leave_in_order_and_send_now_goes_first() {
        let mut state = State::new();
        for text in ["a", "b", "c"] {
            state.enqueue(text.to_owned(), Vec::new(), Vec::new());
        }
        state.send_now = Some(state.queue[1].id);
        let mut texts = Vec::new();
        while let Some(queued) = state.next_queued() {
            texts.push(queued.text);
        }
        assert_eq!(texts, ["b", "a", "c"]);
    }

    #[test]
    fn images_keep_their_place_between_text_chunks_and_unusable_ones_are_skipped() {
        let mut state = State::new();
        let huge = "A".repeat(4_000_100);
        let chunks: [Value; 5] = [
            json!({"type": "text", "text": "a"}),
            json!({"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo="}),
            json!({"type": "text", "text": "b"}),
            json!({"type": "image", "mimeType": "image/bmp", "data": "Qk0="}),
            json!({"type": "image", "mimeType": "image/png", "data": huge}),
        ];
        for content in chunks {
            match acp::update(&json!({"sessionUpdate": "agent_message_chunk", "content": content}))
            {
                Update::Message { id, text } => {
                    state.add_message(id, &text, false);
                }
                Update::Image(image) => state.add_image(image, false),
                other => panic!("unexpected update {other:?}"),
            }
        }
        let shape: Vec<String> = state
            .items
            .iter()
            .map(|item| match item {
                Item::Agent { text, .. } => text.clone(),
                Item::Image {
                    pic: Pic::Stored { .. },
                    ..
                } => "stored".to_owned(),
                Item::Image {
                    pic: Pic::Skipped(Skip::Unsupported),
                    ..
                } => "unsupported".to_owned(),
                Item::Image {
                    pic: Pic::Skipped(Skip::TooLarge),
                    ..
                } => "too large".to_owned(),
                _ => "other".to_owned(),
            })
            .collect();
        assert_eq!(shape, ["a", "stored", "b", "unsupported", "too large"]);
        assert_eq!(state.pictures.take_unsent().len(), 1);
    }

    #[test]
    fn a_chat_keeps_images_within_its_budget_and_frees_the_unused() {
        let mut pictures = Pictures::default();
        let names: Vec<String> = (0..12)
            .map(|n| {
                let pic = pictures.admit("image/png", format!("AAA{n}"), 3_000_000);
                pic.key().unwrap().to_owned()
            })
            .collect();
        assert!(!pictures.is_live(&names[0]));
        assert!(pictures.is_live(&names[11]));
        assert_eq!(pictures.take_unsent().len(), 11);
        assert!(pictures.take_freed().is_empty());
        pictures.retain(|key| key == names[11]);
        assert_eq!(pictures.take_freed().len(), 10);
        assert!(pictures.is_live(&names[11]));
    }
}
