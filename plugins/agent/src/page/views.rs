//! The views that replace the chat and the composer: the agent picker and the chat history.

use super::*;
use crate::history::{self, Day};

/// A heading with the button that goes back to the chat.
fn heading(ctx: &Ctx, title: String) -> Value {
    file_row(vec![
        json!({"type": "box", "children": [bold(title)]}),
        button("backchat".to_owned(), ctx.tr(UI_BACK_TO_CHAT), false),
    ])
}

/// The top bar, the confirmation that may be open, and the view.
fn view(ctx: &Ctx, state: &State, body: Vec<Value>) -> Value {
    let mut nodes = vec![head_node(ctx, state)];
    nodes.extend(confirm_overlay(ctx, state));
    nodes.extend(body);
    json!(nodes)
}

/// The past sessions in place of the chat.
pub(super) fn history_nodes(ctx: &Ctx, state: &State) -> Value {
    view(
        ctx,
        state,
        vec![
            heading(ctx, ctx.tr(UI_HISTORY_TITLE)),
            history_node(ctx, state),
        ],
    )
}

fn entry_title(ctx: &Ctx, title: &str) -> String {
    if title.is_empty() {
        ctx.tr(UI_UNTITLED)
    } else {
        title.to_owned()
    }
}

/// A past session: its title, which opens it, and when it was, with a mark for the open one.
fn entry_node(ctx: &Ctx, state: &State, at: usize) -> Value {
    let entry = &state.history[at];
    let title = entry_title(ctx, &entry.title);
    let mut meta = Vec::new();
    let ago = history::ago(ctx, entry.time);
    if !ago.is_empty() {
        meta.push(json!({"text": ago, "dim": true}));
    }
    if state.session.as_deref() == Some(entry.id.as_str()) {
        if !meta.is_empty() {
            meta.push(span("  ", None));
        }
        meta.push(json!({"text": ctx.tr(UI_CURRENT_CHAT), "bold": true}));
    }
    let mut children = vec![json!({
        "type": "text",
        "spans": [{"text": clip(&title, 300), "link": format!("hs:{at}")}],
    })];
    if !meta.is_empty() {
        children.push(json!({"type": "text", "spans": meta}));
    }
    json!({"type": "box", "gap": 0, "children": children})
}

fn history_node(ctx: &Ctx, state: &State) -> Value {
    let mut children = Vec::new();
    if let Some(entry) = state.history_detail.and_then(|at| state.history.get(at)) {
        children.push(json!({"type": "box", "direction": "row", "children": [
            button("historyback".to_owned(), ctx.tr(UI_BACK_TO_HISTORY), false)
        ]}));
        children.push(tone("warning", ctx.tr(NOTICE_NO_RESUME)));
        children.push(json!({
            "type": "box",
            "style": "card",
            "children": [{"type": "text", "text": entry_title(ctx, &entry.title)}],
        }));
    } else if state.history_loading {
        children.push(muted(ctx.tr(UI_LOADING)));
    } else if state.history.is_empty() {
        children.push(muted(ctx.tr(UI_NO_HISTORY)));
    } else {
        let now = history::now();
        let offset = history::local_offset();
        for (day, key) in [
            (Day::Today, UI_TODAY),
            (Day::Yesterday, UI_YESTERDAY),
            (Day::Earlier, UI_EARLIER),
        ] {
            let members: Vec<usize> = (0..state.history.len())
                .filter(|at| history::day_of(now, state.history[*at].time, offset) == day)
                .collect();
            if members.is_empty() {
                continue;
            }
            children.push(muted(ctx.tr(key)));
            children.extend(members.into_iter().map(|at| entry_node(ctx, state, at)));
        }
    }
    json!({"type": "box", "id": HISTORY, "grow": true, "gap": 6, "children": children})
}

/// The title of the picker and the button that closes it, at the right edge.
fn picker_header(ctx: &Ctx) -> Value {
    json!({"type": "box", "direction": "row", "gap": 8, "children": [
        {"type": "box", "gap": 0, "children": [icons::spacer(4), bold(ctx.tr(UI_AGENT))]},
        icon_button("backchat", ctx.tr(UI_BACK_TO_CHAT), "icons/close.svg", false),
    ]})
}

/// What an entry of the picker shows.
struct Entry<'a> {
    agent: &'a AgentInfo,
    label: String,
    /// The muted line under the label. It is empty for an agent that needs no remark.
    note: String,
    /// Whether a check marks the entry as the current agent.
    check: bool,
    selected: bool,
    /// Controls at the right end of the row.
    trailing: Vec<Value>,
}

/// An agent of the picker. The row is one click target of equal height: the icon, the name with
/// a muted line under it and at the right the controls. Without box clicks it is a button.
fn agent_row(ctx: &Ctx, entry: Entry) -> Value {
    let Entry {
        agent,
        label,
        note,
        check,
        selected,
        trailing,
    } = entry;
    let id = format!("pick:{}", agent.id);
    if !winc::supports(&ctx.host, winc::REV_CLICK) {
        let mut children =
            vec![json!({"type": "button", "id": id, "icon": agent.icon, "text": label})];
        if check {
            children.push(icons::status("completed", &agent.name, Some(&id)));
        }
        children.extend(trailing);
        return json!({"type": "box", "direction": "row", "gap": 6, "children": children});
    }
    let note = if note.is_empty() {
        "\u{a0}".to_owned()
    } else {
        note
    };
    let mut children = vec![icons::agent_small(agent), name_and_note(label, note)];
    if check {
        children.push(icons::check(&ctx.tr(UI_CURRENT)));
    }
    children.extend(trailing);
    json!({
        "type": "box",
        "id": id,
        "click": true,
        "selected": selected,
        "direction": "row",
        "gap": 8,
        "children": children,
    })
}

/// The name of an agent with its remark below, or the name alone when there is no remark.
fn name_and_note(label: String, note: String) -> Value {
    let mut children = vec![json!({"type": "text", "text": label})];
    if !note.is_empty() {
        children.push(muted(note));
    }
    json!({"type": "box", "gap": 0, "children": children})
}

/// The remark under the name of an agent. Only what this machine can know is said: the cache of
/// the agents is on the host for an SSH folder, so nothing is said there.
fn remark(ctx: &Ctx, state: &State, agent: &AgentInfo) -> String {
    if state.provider == agent.id {
        return ctx.tr(UI_CURRENT);
    }
    let remote = state
        .workspace
        .as_ref()
        .is_some_and(|place| place.host.is_some());
    match agent.readiness().filter(|_| !remote) {
        Some(Readiness::Downloads) => ctx.tr(UI_DOWNLOADS),
        Some(Readiness::NeedsNode) => ctx.tr(UI_NEEDS_NODE),
        Some(Readiness::Cached) => ctx.tr(UI_INSTALLED),
        None => String::new(),
    }
}

/// Whether the highlight is drawn. It follows the keys of the search box.
fn marked(ctx: &Ctx, state: &State, agent: &AgentInfo) -> bool {
    let choices = picker::choices(state);
    let at = state.picker_at.min(choices.len().saturating_sub(1));
    winc::supports(&ctx.host, winc::REV_KEYS) && choices.get(at).is_some_and(|c| c.id == agent.id)
}

fn picker_list(ctx: &Ctx, state: &State) -> Value {
    let mut rows: Vec<Value> = picker::choices(state)
        .into_iter()
        .filter(|agent| agent.id != agents::CUSTOM)
        .map(|agent| {
            agent_row(
                ctx,
                Entry {
                    agent,
                    label: agent.name.clone(),
                    note: remark(ctx, state, agent),
                    check: state.provider == agent.id,
                    selected: marked(ctx, state, agent),
                    trailing: Vec::new(),
                },
            )
        })
        .collect();
    if rows.is_empty() {
        rows.push(muted(ctx.tr(UI_NO_MATCHES)));
    }
    json!({"type": "box", "id": LIST, "grow": true, "gap": 2, "children": rows})
}

/// The Custom entry, which stays below the divider. It offers the setup while no command is
/// saved, and the saved command can be edited from it.
fn custom_entry(ctx: &Ctx, state: &State) -> Value {
    let custom = agents::find(&state.agents, agents::CUSTOM);
    let saved = !state.memory.custom_command.trim().is_empty();
    let current = state.provider == custom.id && saved;
    let mut trailing = Vec::new();
    if current {
        trailing.push(icon_button(
            "customedit",
            ctx.tr(UI_CUSTOM_EDIT),
            "winc:configure",
            false,
        ));
    }
    let mut nodes = vec![agent_row(
        ctx,
        Entry {
            label: if saved {
                custom.name.clone()
            } else {
                ctx.tr(UI_CUSTOM_SETUP_ENTRY)
            },
            note: ctx.tr(UI_CUSTOM_ABOUT),
            check: current,
            selected: marked(ctx, state, &custom),
            trailing,
            agent: &custom,
        },
    )];
    if current && state.connection.is_some() {
        nodes.push(muted(ctx.tr(UI_CUSTOM_RECONNECT_NOTE)));
    }
    json!({"type": "box", "id": CUSTOM_ENTRY, "gap": 4, "children": nodes})
}

/// The nodes of the picker that depend on the search and the highlight, with their ids.
pub fn picker_parts(ctx: &Ctx, state: &State) -> [(String, Value); 2] {
    [
        (LIST.to_owned(), picker_list(ctx, state)),
        (CUSTOM_ENTRY.to_owned(), custom_entry(ctx, state)),
    ]
}

/// The search box of the picker. With keys, Up and Down move the highlight, Enter picks the
/// highlighted agent and Escape goes back to the chat.
fn picker_search(ctx: &Ctx, state: &State) -> Value {
    let mut node = json!({
        "type": "input",
        "id": FILTER,
        "placeholder": ctx.tr(UI_FILTER),
        "value": state.filter,
    });
    if winc::supports(&ctx.host, winc::REV_KEYS) {
        node["keys"] = json!(["up", "down", "enter", "escape"]);
    }
    node
}

/// Only the registry rows scroll. Custom stays below the divider for every filter.
pub(super) fn picker_nodes(ctx: &Ctx, state: &State) -> Value {
    let [list, custom] = picker_parts(ctx, state);
    view(
        ctx,
        state,
        vec![
            picker_header(ctx),
            picker_search(ctx, state),
            list.1,
            json!({"type": "separator"}),
            custom.1,
        ],
    )
}
