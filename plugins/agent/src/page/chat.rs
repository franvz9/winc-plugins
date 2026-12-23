//! The conversation: messages, thoughts, tool calls, notices and the queue.

use super::*;

/// Whether the chat has no message, sent or queued.
pub(super) fn chat_empty(state: &State) -> bool {
    state.items.is_empty() && state.queue.is_empty()
}

/// Whether something shows above the composer: a plan, a confirmation, changed files or the
/// list of commands.
fn dock_busy(state: &State) -> bool {
    state.confirm.is_some()
        || !state.changes.is_empty()
        || state
            .items
            .iter()
            .any(|item| matches!(item, Item::Plan(entries) if !entries.is_empty()))
        || !slash::shown(state).is_empty()
}

/// Whether the chat is empty while the dock has content. The chat then gives up the room of its
/// sentence and keeps only what the connection state needs.
pub(super) fn chat_compact(state: &State) -> bool {
    chat_empty(state) && dock_busy(state)
}

/// Whether the centre view is part of the thread.
pub(super) fn center_shown(state: &State) -> bool {
    state.phase != Phase::Ready
        || (chat_empty(state) && !chat_compact(state))
        || custom_setup_shown(state)
}

fn tool_size(tool: &Tool) -> usize {
    let content: usize = tool
        .content
        .iter()
        .map(|content| match content {
            Content::Text(text) => text.len().min(MAX_TOOL_TEXT),
            Content::Diff { .. } => 100,
            Content::Terminal(_) => MAX_TOOL_TEXT,
        })
        .sum();
    tool.title.len() + content + 400
}

/// The index of the oldest entry that fits in the page.
fn first_visible(state: &State) -> usize {
    let (mut bytes, mut lines) = (0, 0);
    for (at, item) in state.items.iter().enumerate().rev() {
        let (size, count) = match item {
            Item::User(text) | Item::Notice { text, .. } | Item::Boundary(text) => (text.len(), 2),
            Item::Agent { text, .. } | Item::Thought { text, .. } => (
                text.len().min(MAX_BYTES),
                text.lines().filter(|line| !line.trim().is_empty()).count() + 1,
            ),
            Item::Tool(index) => state
                .tools
                .get(*index)
                .map_or((0, 1), |tool| (tool_size(tool), 8)),
            Item::Context(labels) => (labels.iter().map(String::len).sum(), 1),
            Item::Image { .. } => (0, IMAGE_LINES),
            Item::Plan(_) => (0, 0),
        };
        let last = at + 1 == state.items.len();
        let over = bytes + size > MAX_BYTES
            || lines + count > MAX_LINES
            || state.items.len() - at > MAX_ITEMS;
        if over && !last {
            return at + 1;
        }
        bytes += size;
        lines += count;
    }
    0
}

/// The conversation and connection status.
pub(super) fn chat_node(ctx: &Ctx, state: &State) -> Value {
    let first = first_visible(state);
    let mut children = Vec::new();
    if first > 0 {
        children.push(muted(ctx.tr(UI_HIDDEN)));
    }
    let items = &state.items[first..];
    let mut at = 0;
    while let Some(item) = items.get(at) {
        at += 1;
        children.push(match item {
            Item::User(_) | Item::Context(_) | Item::Image { user: true, .. } => {
                let mut inside = Vec::new();
                if let Item::User(text) = item {
                    if !text.is_empty() {
                        inside.push(json!({"type": "text", "text": clip(text, MAX_BYTES)}));
                    }
                } else {
                    at -= 1;
                }
                while let Some(part) = items.get(at) {
                    match part {
                        Item::Context(labels) => inside.push(muted(labels.join(", "))),
                        Item::Image {
                            pic, user: true, ..
                        } => inside.push(message_image(ctx, state, pic, true)),
                        _ => break,
                    }
                    at += 1;
                }
                json!({"type": "box", "style": "card", "children": inside})
            }
            Item::Agent { text, .. } | Item::Thought { text, .. } if text.trim().is_empty() => {
                continue;
            }
            Item::Agent { id, .. } | Item::Thought { id, .. } => match text_node(ctx, state, *id) {
                Some(node) => node,
                None => continue,
            },
            Item::Tool(at) => match state.tools.get(*at) {
                Some(tool) => tool_node(ctx, state, *at, tool),
                None => continue,
            },
            Item::Image { pic, .. } => message_image(ctx, state, pic, false),
            Item::Plan(_) => continue,
            Item::Notice { text, tone } => json!({"type": "text", "tone": tone, "text": text}),
            Item::Boundary(text) => json!({
                "type": "box",
                "gap": 2,
                "children": [{"type": "separator"}, muted(text.as_str())],
            }),
        });
    }
    if state.prompting && state.quiet && streaming_thought(state).is_none() {
        children.push(thinking_node(ctx, state));
    }
    children.extend(
        state
            .queue
            .iter()
            .map(|queued| composer::queued_node(ctx, state, queued)),
    );
    if center_shown(state) {
        children.push(center_node(ctx, state));
    }
    let mut node = json!({
        "type": "box",
        "id": CHAT,
        "grow": true,
        "anchor": "end",
        "gap": 10,
        "children": children,
    });
    if chat_empty(state) && !chat_compact(state) {
        node["align"] = json!("center");
    }
    node
}

/// The faded icon of the agent behind the chat view, except in the setup view of the custom
/// agent.
pub(super) fn backdrop(state: &State) -> Option<Value> {
    (!custom_setup_shown(state))
        .then(|| icons::background(&agents::find(&state.agents, &state.provider)))
}

/// The id of the thought that is still streaming: the last entry of the chat while a turn runs.
fn streaming_thought(state: &State) -> Option<u64> {
    match state.items.last() {
        Some(Item::Thought { id, text, .. }) if state.prompting && !text.trim().is_empty() => {
            Some(*id)
        }
        _ => None,
    }
}

/// The title of the thought `id`: the word with moving dots while it streams, else a label for
/// a finished thought.
fn thought_title(ctx: &Ctx, state: &State, id: u64) -> String {
    if streaming_thought(state) == Some(id) {
        format!("{}{}", ctx.tr(UI_THOUGHT_ACTIVE), ".".repeat(state.dots))
    } else {
        ctx.tr(UI_THOUGHT)
    }
}

/// Whether a line of the chat shows moving dots: the working line or a streaming thought.
pub fn animating(state: &State) -> bool {
    state.opened
        && state.prompting
        && !overlay(state)
        && (state.quiet || streaming_thought(state).is_some())
}

/// The id and the new node of the line that shows moving dots.
pub fn tick_node(ctx: &Ctx, state: &State) -> Option<(String, Value)> {
    if let Some(id) = streaming_thought(state) {
        return text_node(ctx, state, id).map(|node| (node_id(&node), node));
    }
    (state.prompting && state.quiet).then(|| (THINKING.to_owned(), thinking_node(ctx, state)))
}

/// The working line: the word with up to three dots after it.
pub fn thinking_node(ctx: &Ctx, state: &State) -> Value {
    let text = format!("{}{}", ctx.tr(UI_THINKING), ".".repeat(state.dots));
    json!({"type": "text", "id": THINKING, "muted": true, "text": text})
}

/// The node of the agent message or thought `id`.
pub(super) fn text_node(ctx: &Ctx, state: &State, id: u64) -> Option<Value> {
    state.items.iter().find_map(|item| match item {
        Item::Agent { id: at, text, .. } if *at == id => Some(json!({
            "type": "markdown",
            "id": format!("a{id}"),
            "source": clip(text, MAX_BYTES),
        })),
        Item::Thought {
            id: at, text, open, ..
        } if *at == id => Some(json!({
            "type": "tabs",
            "kind": "accordion",
            "id": format!("t{id}"),
            "titles": [thought_title(ctx, state, id)],
            "selected": open.then_some(0),
            "children": [muted(clip(text, MAX_BYTES))],
        })),
        _ => None,
    })
}
