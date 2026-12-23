//! The nodes of the Agent page and the messages that draw and update them.

mod chat;
mod composer;
mod context;
mod dock;
mod head;
mod images;
mod tools;
mod views;

use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::acp::{AuthKind, Choice, Content, Launch, PlanEntry};
use crate::agents::{self, AgentInfo, Readiness, command_line};
use crate::icons;
use crate::picker;
use crate::slash;
use crate::state::{Confirm, Ctx, Dirty, Item, Leave, Phase, Queued, State, Tool};
use crate::text::*;
use crate::winc;

pub use self::chat::{animating, tick_node};
use self::chat::{backdrop, center_shown, chat_compact, chat_empty, chat_node, text_node};
pub use self::composer::composer_open;
use self::composer::{actions_node, composer_node, input_look, input_node};
use self::context::{context_nodes, labels};
use self::dock::{confirm_overlay, dock_node};
use self::head::{center_node, custom_setup_shown, head_node, save_node};
use self::images::{attachments_node, message_image, queued_images, tool_images};
use self::tools::tool_node;
pub use self::views::picker_parts;
use self::views::{history_nodes, picker_nodes};

pub const INPUT: &str = "input";
pub const FILTER: &str = "filter";
pub const CUSTOM_COMMAND: &str = "customcmd";
pub const CUSTOM_ARGS: &str = "customargs";
pub const THINKING: &str = "thinking";
pub const ERROR_DETAILS: &str = "errdetails";
const HISTORY: &str = "history";
const HEAD: &str = "head";
const CENTER: &str = "center";
const CHAT: &str = "chat";
const LIST: &str = "agentlist";
const CUSTOM_ENTRY: &str = "customentry";
const DOCK: &str = "dock";
const PLAN: &str = "plan";
const REVIEW: &str = "review";
const COMPOSER: &str = "composer";
const ACTIONS: &str = "actions";
const SELECTS: &str = "selects";
const ATTACHMENTS: &str = "attachments";
const SAVE: &str = "customsave";
const VIEW: &str = "view";
/// The gap between the parts of the chat view.
const VIEW_GAP: u32 = 12;

/// Limits of the rendered conversation, below the limits Winc puts on a page.
const MAX_BYTES: usize = 150_000;
const MAX_LINES: usize = 1500;
const MAX_ITEMS: usize = 120;
const MAX_TOOL_TEXT: usize = 360;
/// The lines that an image counts for when the visible part of the chat is chosen.
const IMAGE_LINES: usize = 12;
const MAX_DROPDOWN: usize = 1000;
/// The gap between the dropdowns beside Send.
const SELECT_GAP: u32 = 4;
/// The characters of a connection error reason shown in the chat.
const MAX_REASON: usize = 120;
/// The changed files listed in the review area.
const MAX_CHANGES: usize = 500;
const REVIEW_HEIGHT: u32 = 150;
const PLAN_HEIGHT: u32 = 160;
/// The lines of terminal output shown on a tool call.
const TAIL_LINES: usize = 4;
/// Display width in text columns of the title of a collapsed tool call and of a changed file.
const TOOL_WIDTH: usize = 26;
const FILE_WIDTH: usize = 26;
/// How long changes are collected before the page is updated.
const FLUSH_DELAY: Duration = Duration::from_millis(50);
/// The categories of session options that get a control.
const SHOWN_CATEGORIES: [&str; 3] = ["model", "thought_level", "mode"];

/// Draws the whole page.
pub fn render(ctx: &Ctx) {
    images::upload(ctx);
    let nodes = {
        let mut state = ctx.lock();
        if !state.opened {
            return;
        }
        if state.picking {
            picker_nodes(ctx, &state)
        } else if state.history_open {
            history_nodes(ctx, &state)
        } else {
            state.input_look = input_look(ctx, &state);
            state.shown_commands = slash::shown(&state);
            state.compact_seen = chat_compact(&state);
            let shown = backdrop(&state);
            state.backdrop_seen = shown.as_ref().map(Value::to_string);
            let mut view = json!({
                "type": "box",
                "id": VIEW,
                "grow": true,
                "gap": VIEW_GAP,
                "children": [
                    head_node(ctx, &state),
                    chat_node(ctx, &state),
                    dock_node(ctx, &state),
                    slash::node(ctx, &state),
                    composer_node(ctx, &state),
                ],
            });
            if let Some(shown) = shown {
                view["backdrop"] = shown;
            }
            json!([view])
        }
    };
    winc::render(&ctx.host, nodes);
    images::release(ctx);
    crate::session::resume_ticker(ctx);
}

/// Whether a view replaces the chat and the composer: the picker or the history.
pub fn overlay(state: &State) -> bool {
    state.picking || state.history_open
}

/// Marks parts of the page as changed. They are drawn again shortly, together with other
/// changes made in the meantime.
pub fn touch(ctx: &Ctx, parts: &[Dirty]) {
    let start = {
        let mut state = ctx.lock();
        for part in parts {
            if !state.dirty.contains(part) {
                state.dirty.push(*part);
            }
        }
        !std::mem::replace(&mut state.flushing, true)
    };
    if start {
        let ctx = ctx.clone();
        thread::spawn(move || {
            thread::sleep(FLUSH_DELAY);
            flush(&ctx);
        });
    }
}

fn flush(ctx: &Ctx) {
    images::upload(ctx);
    flush_nodes(ctx);
    images::release(ctx);
}

fn flush_nodes(ctx: &Ctx) {
    let redraw = {
        let mut state = ctx.lock();
        let due = state.opened
            && !overlay(&state)
            && (state.dirty.contains(&Dirty::Chat) || state.dirty.contains(&Dirty::Status))
            && backdrop(&state).map(|node| node.to_string()) != state.backdrop_seen;
        if due {
            state.flushing = false;
            state.dirty.clear();
        }
        due
    };
    if redraw {
        render(ctx);
        return;
    }
    let updates = {
        let mut state = ctx.lock();
        state.flushing = false;
        let dirty = std::mem::take(&mut state.dirty);
        if !state.opened {
            return;
        }
        let chat = dirty.contains(&Dirty::Chat);
        let mut out: Vec<(String, Value)> = Vec::new();
        let mut push = |id: String, node: Value| {
            if !out.iter().any(|(known, _)| *known == id) {
                out.push((id, node));
            }
        };
        for part in &dirty {
            match *part {
                Dirty::Status => {
                    push(HEAD.to_owned(), head_node(ctx, &state));
                    if !overlay(&state) && !chat && center_shown(&state) {
                        push(CENTER.to_owned(), center_node(ctx, &state));
                    }
                }
                Dirty::Picker if state.picking => {
                    for (id, node) in picker_parts(ctx, &state) {
                        push(id, node);
                    }
                }
                _ if overlay(&state) => continue,
                Dirty::Actions => push(ACTIONS.to_owned(), actions_node(ctx, &state)),
                Dirty::Attachments => push(ATTACHMENTS.to_owned(), attachments_node(ctx, &state)),
                Dirty::Commands => {
                    state.shown_commands = slash::shown(&state);
                    push(slash::LIST.to_owned(), slash::node(ctx, &state));
                    let look = input_look(ctx, &state);
                    if look != state.input_look {
                        push(INPUT.to_owned(), input_node(ctx, &state));
                        state.input_look = look;
                    }
                }
                Dirty::Chat => push(CHAT.to_owned(), chat_node(ctx, &state)),
                Dirty::Setup if !chat => push(SAVE.to_owned(), save_node(ctx, &state)),
                Dirty::Plan | Dirty::Review => push(DOCK.to_owned(), dock_node(ctx, &state)),
                Dirty::Text(id) if !chat => {
                    if let Some(node) = text_node(ctx, &state, id) {
                        push(node_id(&node), node);
                    }
                }
                Dirty::Tool(at) if !chat => {
                    if let Some(tool) = state.tools.get(at) {
                        push(format!("tool{at}"), tool_node(ctx, &state, at, tool));
                    }
                }
                _ => {}
            }
        }
        if !overlay(&state) && dirty.contains(&Dirty::Status) {
            let look = input_look(ctx, &state);
            if look != state.input_look {
                push(INPUT.to_owned(), input_node(ctx, &state));
                state.input_look = look;
            }
        }
        // The chat gives up its sentence while the dock has content and takes it back when the
        // dock empties. It changes in the same batch as the dock. The side that shrinks goes
        // first, so the view never overflows.
        let now = chat_compact(&state);
        if !overlay(&state) && now != state.compact_seen {
            state.compact_seen = now;
            if !out.iter().any(|(id, _)| id == CHAT) {
                let node = (CHAT.to_owned(), chat_node(ctx, &state));
                if now {
                    out.insert(0, node);
                } else {
                    out.push(node);
                }
            }
        }
        out
    };
    for (id, node) in updates {
        winc::update(&ctx.host, &id, node);
    }
}

fn node_id(node: &Value) -> String {
    node["id"].as_str().unwrap_or_default().to_owned()
}

fn muted(text: impl Into<String>) -> Value {
    json!({"type": "text", "muted": true, "text": text.into()})
}

fn tone(tone: &str, text: impl Into<String>) -> Value {
    json!({"type": "text", "tone": tone, "text": text.into()})
}

fn bold(text: impl Into<String>) -> Value {
    json!({"type": "text", "spans": [{"text": text.into(), "bold": true}]})
}

fn button(id: String, text: String, primary: bool) -> Value {
    json!({"type": "button", "id": id, "text": text, "primary": primary})
}

/// An icon button. The text is its tooltip.
fn icon_button(id: &str, text: String, icon: &str, primary: bool) -> Value {
    json!({
        "type": "button",
        "id": id,
        "text": text,
        "icon": icon,
        "compact": true,
        "primary": primary,
        "tooltip": text,
    })
}

/// The node with a `disabled` flag set.
fn disabled(mut node: Value, off: bool) -> Value {
    if off {
        node["disabled"] = json!(true);
    }
    node
}

fn compact(id: String, label: String, icon: &str, path: &str) -> Value {
    let tooltip = format!("{label}  {path}")
        .chars()
        .take(500)
        .collect::<String>();
    json!({"type": "button", "id": id, "text": label, "icon": icon, "compact": true, "tooltip": tooltip})
}

fn file_row(children: Vec<Value>) -> Value {
    json!({"type": "box", "direction": "row", "gap": 4, "children": children})
}

fn span(text: impl Into<String>, color: Option<&str>) -> Value {
    match color {
        Some(color) => json!({"text": text.into(), "fg": color}),
        None => json!(text.into()),
    }
}

/// The spans of the counts of added and removed lines, such as `+3 -1`.
fn count_spans(added: usize, removed: usize) -> Vec<Value> {
    vec![
        span(format!("+{added}"), Some("ansi:green")),
        span(" ", None),
        span(format!("-{removed}"), Some("ansi:red")),
    ]
}

/// The first line of the first message of the user.
fn chat_title(state: &State) -> Option<&str> {
    state.items.iter().find_map(|item| match item {
        Item::User(text) => text.lines().map(str::trim).find(|line| !line.is_empty()),
        _ => None,
    })
}

/// The text cut to the size of one node.
fn clip(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Shorten paths in display text only. Keep the command and its output intact for ACP.
fn relative(state: &State, text: &str) -> String {
    let Some(root) = state.workspace.as_ref().map(|root| root.path.as_str()) else {
        return text.to_owned();
    };
    let root = root.trim_end_matches(std::path::is_separator);
    if root.is_empty() {
        return text.to_owned();
    }
    let mut shown = String::new();
    let mut from = 0;
    for (at, _) in text.match_indices(root) {
        let end = at + root.len();
        let boundary = text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || "\'\"([=:".contains(c));
        if boundary && text[end..].starts_with(std::path::is_separator) {
            shown.push_str(&text[from..at]);
            from = end + 1;
        }
    }
    shown.push_str(&text[from..]);
    shown
}

/// Keep the file extension and the start of the name visible in a narrow column.
fn short_name(text: &str, width: usize) -> String {
    let name = text.replace(char::is_control, " ");
    let units = |c: char| if c.is_ascii() { 1 } else { 2 };
    if name.chars().map(units).sum::<usize>() <= width {
        return name;
    }
    let mut room = width - 2;
    let mut start = String::new();
    for c in name.chars() {
        if room < width / 2 + units(c) {
            break;
        }
        start.push(c);
        room -= units(c);
    }
    let mut end = name.len();
    for (i, c) in name.char_indices().rev() {
        if room < units(c) {
            break;
        }
        end = i;
        room -= units(c);
    }
    format!("{start}…{}", &name[end..])
}
