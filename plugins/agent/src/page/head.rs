//! The top bar and the view that stands in for the chat while the agent is not ready.

use super::*;

pub(super) fn head_node(ctx: &Ctx, state: &State) -> Value {
    let agent = agents::find(&state.agents, &state.provider);
    let (colour, status) = match &state.phase {
        Phase::Idle => ("#90959e", ctx.tr(STATUS_IDLE)),
        Phase::Failed(message) => ("#e05b60", message.clone()),
        Phase::Working(step) => ("#d59a32", step.clone()),
        Phase::NeedAuth => ("#d59a32", ctx.tr(STATUS_AUTH)),
        Phase::Ready if state.prompting && state.waiting_approval() => {
            ("#d59a32", ctx.tr(STATUS_APPROVAL))
        }
        Phase::Ready if state.prompting => ("#d59a32", ctx.tr(STATUS_WORKING)),
        Phase::Ready => ("#56b87a", ctx.tr(STATUS_READY)),
    };
    let mut tip = format!("{} · {}", ctx.tr(UI_AGENT), agent.name);
    if let Some(title) = chat_title(state) {
        tip.push('\n');
        tip.push_str(title);
    }
    let ready = state.phase == Phase::Ready;
    let history_tip = if state.history_open {
        UI_BACK_TO_CHAT
    } else if ready && state.prompting {
        UI_HISTORY_BUSY
    } else {
        UI_HISTORY
    };
    let history_on = state.history_open || (ready && !state.prompting);
    let children = vec![
        json!({"type": "box", "direction": "row", "gap": 6, "children": [
            {
                "type": "button",
                "id": "agentbtn",
                "icon": agent.icon,
                "text": format!("{} ▾", agent.name),
                "tooltip": tip.chars().take(500).collect::<String>(),
            },
            icons::dot(colour, &status),
        ]}),
        disabled(
            icon_button("new", ctx.tr(UI_NEW), "winc:add", false),
            !ready,
        ),
        disabled(
            icon_button(
                "history",
                ctx.tr(history_tip),
                "winc:history",
                state.history_open,
            ),
            !history_on,
        ),
    ];
    json!({"type": "box", "id": HEAD, "direction": "row", "gap": 4, "children": children})
}

fn auth_nodes(ctx: &Ctx, state: &State) -> Vec<Value> {
    let mut children = Vec::new();
    for (at, method) in state.auth.iter().enumerate() {
        match &method.kind {
            AuthKind::Agent => {
                let mut node = button(format!("auth:{at}"), method.name.clone(), false);
                if !method.description.is_empty() {
                    node["tooltip"] = json!(method.description);
                }
                children.push(json!({"type": "box", "children": [node]}));
            }
            AuthKind::Terminal { args, env } => {
                let mut lines = vec![json!({"type": "text", "text": method.name})];
                if !method.description.is_empty() {
                    lines.push(muted(method.description.clone()));
                }
                lines.push(muted(ctx.tr(AUTH_TERMINAL)));
                if let Some(launch) = &state.launch {
                    lines.push(json!({
                        "type": "text",
                        "mono": true,
                        "text": command_line(launch, args),
                    }));
                }
                if !env.is_empty() {
                    let pairs: Vec<String> = env.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    let list = pairs.join(" ");
                    lines.push(json!({
                        "type": "text",
                        "mono": true,
                        "text": ctx.format(AUTH_ENV, &[("env", &list)]),
                    }));
                }
                lines.push(button(format!("authrun:{at}"), ctx.tr(AUTH_RUN), false));
                children.push(json!({
                    "type": "box",
                    "style": "card",
                    "gap": 6,
                    "children": lines,
                }));
            }
        }
    }
    children
}

/// Whether the custom agent asks for its command in a setup view.
pub(super) fn custom_setup_shown(state: &State) -> bool {
    state.provider == agents::CUSTOM
        && (state.editing_custom || state.memory.custom_command.trim().is_empty())
}

/// The button that saves the command of the custom agent. It needs a command.
pub(super) fn save_node(ctx: &Ctx, state: &State) -> Value {
    disabled(
        button(SAVE.to_owned(), ctx.tr(UI_CUSTOM_SAVE), true),
        state.custom_draft.0.trim().is_empty(),
    )
}

/// The inputs for the command and arguments of the custom agent and the buttons that save them.
fn custom_setup_nodes(ctx: &Ctx, state: &State) -> Vec<Value> {
    let mut nodes = vec![bold(ctx.tr(UI_CUSTOM_SETUP))];
    if state.connection.is_some() {
        nodes.push(muted(ctx.tr(UI_CUSTOM_RECONNECT_NOTE)));
    }
    nodes.extend([
        muted(ctx.tr(UI_CUSTOM_COMMAND)),
        json!({"type": "input", "id": CUSTOM_COMMAND, "value": state.custom_draft.0}),
        muted(ctx.tr(UI_CUSTOM_ARGS)),
        json!({
            "type": "input",
            "id": CUSTOM_ARGS,
            "multiline": true,
            "value": state.custom_draft.1,
        }),
        muted(ctx.tr(UI_CUSTOM_ARGS_HINT)),
    ]);
    let mut buttons = vec![save_node(ctx, state)];
    if !state.memory.custom_command.trim().is_empty() {
        buttons.push(button("customcancel".to_owned(), ctx.tr(UI_CANCEL), false));
    }
    nodes.push(json!({"type": "box", "direction": "row", "gap": 8, "children": buttons}));
    nodes
}

/// The stored command of the custom agent as a muted line.
fn custom_command_line(state: &State) -> Value {
    let launch = Launch {
        program: state.memory.custom_command.trim().to_owned(),
        args: state
            .memory
            .custom_args
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        env: Vec::new(),
        input: String::new(),
    };
    let command = command_line(&launch, &[]);
    json!({"type": "text", "mono": true, "spans": [{"text": command, "dim": true}]})
}

/// The reason of a failure in a few words: its first line, cut at the end of the first sentence.
fn reason(message: &str) -> String {
    let line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line = match line.find(". ") {
        Some(at) => &line[..=at],
        None => line,
    };
    if line.chars().count() > MAX_REASON {
        line.chars().take(MAX_REASON).collect::<String>() + "…"
    } else {
        line.to_owned()
    }
}

/// A failure: what failed, its short reason and the whole text under Show details.
fn failure_nodes(ctx: &Ctx, state: &State, agent: &AgentInfo, message: &str) -> Vec<Value> {
    let short = reason(message);
    let mut nodes = vec![tone(
        "error",
        ctx.format(UI_CONNECT_FAILED, &[("agent", &agent.name)]),
    )];
    if !short.is_empty() {
        nodes.push(muted(short.clone()));
    }
    if message.trim() != short {
        nodes.push(json!({
            "type": "tabs",
            "kind": "accordion",
            "id": ERROR_DETAILS,
            "titles": [ctx.tr(UI_SHOW_DETAILS)],
            "selected": state.details_open.then_some(0),
            "children": [{"type": "text", "mono": true, "text": clip(message.trim(), 4000)}],
        }));
    }
    nodes
}

/// The gap between the nodes of the centre view.
const CENTER_GAP: u32 = 8;
/// The height of a line of text, a button and the extra room of a text on a tinted background.
const LINE_HEIGHT: u32 = 20;
const BUTTON_HEIGHT: u32 = 28;
const TONE_EXTRA: u32 = 8;
/// The characters of a line of text, which sets where text wraps.
const LINE_CHARS: usize = 55;
/// The padding of a card on both sides.
const CARD_EXTRA: u32 = 24;
/// The height of the top bar, and of the composer with and without its row of controls.
const HEAD_HEIGHT: u32 = 28;
const COMPOSER_WITH_CONTROLS: u32 = 120;
const COMPOSER_WITHOUT_CONTROLS: u32 = 92;
/// The size of the faded icon and the room left between it and the centre view.
const BACKDROP_SIZE: u32 = 96;
const BACKDROP_MARGIN: u32 = 12;

/// The height of a node of the centre view in logical pixels.
fn node_height(node: &Value) -> u32 {
    let stacked = |node: &Value| -> u32 {
        let heights: Vec<u32> = node["children"]
            .as_array()
            .map(|children| children.iter().map(node_height).collect())
            .unwrap_or_default();
        let gap = node["gap"].as_u64().unwrap_or(u64::from(CENTER_GAP)) as u32;
        heights.iter().sum::<u32>() + gap * heights.len().saturating_sub(1) as u32
    };
    match node["type"].as_str() {
        Some("text") => {
            let chars = node["text"].as_str().map_or_else(
                || {
                    node["spans"].as_array().map_or(0, |spans| {
                        spans
                            .iter()
                            .map(|span| span["text"].as_str().or(span.as_str()).map_or(0, str::len))
                            .sum()
                    })
                },
                str::len,
            );
            let lines = chars.div_ceil(LINE_CHARS).max(1) as u32;
            lines * LINE_HEIGHT
                + if node["tone"].is_string() {
                    TONE_EXTRA
                } else {
                    0
                }
        }
        Some("button") => BUTTON_HEIGHT,
        Some("tabs") => BUTTON_HEIGHT,
        Some("svg") => node["height"].as_u64().unwrap_or_default() as u32,
        Some("box") if node["direction"] == "row" => node["children"]
            .as_array()
            .and_then(|children| children.iter().map(node_height).max())
            .unwrap_or_default(),
        Some("box") => {
            stacked(node)
                + if node["style"] == "card" {
                    CARD_EXTRA
                } else {
                    0
                }
        }
        _ => LINE_HEIGHT,
    }
}

/// A transparent node that lets the centre view start below the faded icon. The icon sits in
/// the middle of the whole view. The chat lies between the top bar and the composer, so the
/// middle of the chat is above it by half the difference of the heights below and above the
/// chat. The centre view is centred in the chat, spacer and content together.
fn spacer(state: &State, content: u32) -> Value {
    let composer = if composer_open(state) {
        COMPOSER_WITH_CONTROLS
    } else {
        COMPOSER_WITHOUT_CONTROLS
    };
    let above = HEAD_HEIGHT + VIEW_GAP;
    let below = 3 * VIEW_GAP + composer;
    let top = (below.saturating_sub(above)) / 2 + BACKDROP_SIZE / 2 + BACKDROP_MARGIN;
    icons::spacer((2 * top + content).saturating_sub(CENTER_GAP))
}

/// What the thread area shows when the agent is not ready for a chat. The sentence of an empty
/// chat sits here too.
pub(super) fn center_node(ctx: &Ctx, state: &State) -> Value {
    let agent = agents::find(&state.agents, &state.provider);
    let saved = agent.id == agents::CUSTOM && !state.memory.custom_command.trim().is_empty();
    let mut children = Vec::new();
    if custom_setup_shown(state) {
        children.extend(custom_setup_nodes(ctx, state));
    } else {
        match &state.phase {
            Phase::Ready => {
                if chat_empty(state) {
                    children.push(muted(ctx.tr(UI_EMPTY)));
                    if saved {
                        children.push(custom_command_line(state));
                    }
                }
            }
            Phase::Idle | Phase::Failed(_) => {
                match &state.phase {
                    Phase::Failed(message) => {
                        children.extend(failure_nodes(ctx, state, &agent, message));
                    }
                    _ => children.push(muted(ctx.tr(UI_RECONNECT_HINT))),
                }
                if saved {
                    children.push(file_row(vec![
                        custom_command_line(state),
                        icon_button(
                            "customedit",
                            ctx.tr(UI_CUSTOM_EDIT),
                            "winc:configure",
                            false,
                        ),
                    ]));
                }
                // Without a folder the agent cannot start, so there is nothing to retry.
                if state.workspace.is_some() {
                    children.push(button("retry".to_owned(), ctx.tr(UI_RECONNECT), false));
                }
            }
            Phase::Working(step) => {
                children.push(json!({"type": "text", "text": step}));
                children.push(button("cancel".to_owned(), ctx.tr(UI_CANCEL), false));
            }
            Phase::NeedAuth => {
                if state.auth_run.is_some() {
                    children.push(muted(ctx.tr(AUTH_RUNNING)));
                } else {
                    let title = ctx.format(UI_SIGN_IN_TITLE, &[("agent", &agent.name)]);
                    children.push(json!({"type": "text", "text": title}));
                    children.push(muted(ctx.tr(UI_SIGN_IN_HINT)));
                    children.extend(auth_nodes(ctx, state));
                }
            }
        }
    }
    if chat_empty(state) && !custom_setup_shown(state) && !chat_compact(state) {
        let content = children.iter().map(node_height).sum::<u32>()
            + CENTER_GAP * children.len().saturating_sub(1) as u32;
        children.insert(0, spacer(state, content));
    }
    json!({"type": "box", "id": CENTER, "gap": CENTER_GAP, "align": "center", "children": children})
}
