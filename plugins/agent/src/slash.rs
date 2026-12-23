//! The commands of the agent, listed above the composer while the input starts with a slash.

use std::thread;

use serde_json::{Value, json};
use winc_plugin::Cancel;

use crate::acp::AgentCommand;
use crate::page;
use crate::state::{Ctx, Dirty, State};
use crate::text::UI_MORE_COMMANDS;
use crate::winc;

pub const LIST: &str = "commands";
/// The most commands listed at once.
const MAX_SHOWN: usize = 20;
/// The keys the input handles while the list shows.
pub const KEYS: [&str; 5] = ["up", "down", "tab", "enter", "escape"];
/// The height of the list in logical pixels. A longer list scrolls.
const LIST_HEIGHT: u32 = 170;
/// The most bytes of a description, as a guard against the size limit of a node.
const MAX_DESCRIPTION: usize = 1000;

/// The commands for the text typed in the input. A command whose name starts with the text
/// after the slash comes first, then one that contains it. Nothing matches once a space follows
/// the name.
pub fn matching<'a>(commands: &'a [AgentCommand], input: &str) -> Vec<&'a AgentCommand> {
    let Some(typed) = input.strip_prefix('/') else {
        return Vec::new();
    };
    if typed.contains(char::is_whitespace) {
        return Vec::new();
    }
    let typed = typed.to_lowercase();
    let starts = |command: &&AgentCommand| command.name.to_lowercase().starts_with(&typed);
    let holds = |command: &&AgentCommand| {
        let name = command.name.to_lowercase();
        !name.starts_with(&typed) && name.contains(&typed)
    };
    commands
        .iter()
        .filter(starts)
        .chain(commands.iter().filter(holds))
        .collect()
}

/// The commands of the list: those that match the input, none once Escape closed the list.
fn listed(state: &State) -> Vec<&AgentCommand> {
    if state.slash_closed {
        return Vec::new();
    }
    matching(&state.commands, &state.input)
}

/// The names of the commands that are listed for the current input.
pub fn shown(state: &State) -> Vec<String> {
    listed(state)
        .into_iter()
        .take(MAX_SHOWN)
        .map(|command| command.name.clone())
        .collect()
}

/// The id of the row of the command `name`.
fn row_id(name: &str) -> String {
    format!("cmd:{name}")
}

/// A command: its name, with its description below in muted text. The whole row is one click
/// target that inserts the command. Without that support the name is a link.
fn row(command: &AgentCommand, click: bool, selected: bool) -> Value {
    let name = if click {
        json!({
            "type": "text",
            "spans": [{"text": format!("/{}", command.name), "bold": true}],
        })
    } else {
        json!({
            "type": "text",
            "spans": [{
                "text": format!("/{}", command.name),
                "bold": true,
                "link": row_id(&command.name),
            }],
        })
    };
    let mut children = vec![name];
    let description = command
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !description.is_empty() {
        let mut end = description.len().min(MAX_DESCRIPTION);
        while !description.is_char_boundary(end) {
            end -= 1;
        }
        children.push(json!({"type": "text", "muted": true, "text": &description[..end]}));
    }
    let mut node = json!({"type": "box", "gap": 0, "children": children});
    if click {
        node["id"] = json!(row_id(&command.name));
        node["click"] = json!(true);
        node["selected"] = json!(selected);
    }
    node
}

/// The list above the composer. It is an empty box when no command matches. With the keys
/// declared on the input, the highlighted row is drawn as selected.
pub fn node(ctx: &Ctx, state: &State) -> Value {
    let matches = listed(state);
    let click = winc::supports(&ctx.host, winc::REV_CLICK);
    let marked = winc::supports(&ctx.host, winc::REV_KEYS);
    let at = state
        .slash_at
        .min(matches.len().min(MAX_SHOWN).saturating_sub(1));
    let mut rows: Vec<Value> = matches
        .iter()
        .take(MAX_SHOWN)
        .enumerate()
        .map(|(n, command)| row(command, click, marked && n == at))
        .collect();
    let any = !rows.is_empty();
    if matches.len() > MAX_SHOWN {
        rows.push(json!({"type": "text", "muted": true, "text": ctx.tr(UI_MORE_COMMANDS)}));
    }
    let mut node = json!({"type": "box", "id": LIST, "gap": 4, "children": rows});
    if any {
        node["style"] = json!("card");
        node["maxHeight"] = json!(LIST_HEIGHT);
    }
    node
}

/// Whether the input declares keys for the list: it is shown and Winc can send the keys.
pub fn keys_active(ctx: &Ctx, state: &State) -> bool {
    !shown(state).is_empty() && winc::supports(&ctx.host, winc::REV_KEYS)
}

/// Handles a key that the input declared while the list shows. Up and Down move the highlight
/// and wrap around at the ends. Tab and Enter insert the highlighted command and Escape closes
/// the list until the input changes.
pub fn key(ctx: &Ctx, key: &str) {
    let mut state = ctx.lock();
    let names = shown(&state);
    let Some(last) = names.len().checked_sub(1) else {
        let text = state.input.clone();
        drop(state);
        if key == "enter" {
            let ctx = ctx.clone();
            thread::spawn(move || crate::session::send(&ctx, &text));
        }
        return;
    };
    let at = state.slash_at.min(last);
    match key {
        "up" | "down" => {
            state.slash_at = crate::picker::step(at, names.len(), key == "down");
            winc::update(&ctx.host, LIST, node(ctx, &state));
            let id = row_id(&names[state.slash_at]);
            drop(state);
            winc::reveal(&ctx.host, &id);
        }
        "tab" | "enter" => {
            let name = names[at].clone();
            drop(state);
            let ctx = ctx.clone();
            thread::spawn(move || pick(&ctx, &name));
        }
        "escape" => {
            state.slash_closed = true;
            drop(state);
            page::touch(ctx, &[Dirty::Commands]);
        }
        _ => {}
    }
}

/// Replaces the input with the command `name` and a space, and puts the caret in the input.
pub fn pick(ctx: &Ctx, name: &str) {
    let text = {
        let mut state = ctx.lock();
        if !state.commands.iter().any(|command| command.name == name) {
            return;
        }
        state.input = format!("/{name} ");
        state.slash_at = 0;
        state.slash_closed = false;
        state.input.clone()
    };
    winc::set_input(&ctx.host, page::INPUT, &text);
    page::touch(ctx, &[Dirty::Commands]);
    let _ = winc::focus_input(&ctx.host, &Cancel::default(), page::INPUT);
}
