//! Tool calls: the compact row with its details and the card of a permission request.

use super::*;
use crate::acp::PermissionOption;
use crate::diffstat::line_stats;

/// The last `count` lines of `text`, without the blank lines at its end.
fn last_lines(text: &str, count: usize) -> &str {
    let text = text.trim_end();
    let start = text
        .rmatch_indices('\n')
        .nth(count.saturating_sub(1))
        .map_or(0, |(at, _)| at + 1);
    &text[start..]
}

/// The end of the output as a code node. A label says so when only the last lines are shown.
fn output_nodes(ctx: &Ctx, state: &State, text: &str) -> Vec<Value> {
    let whole = text.trim_end();
    let tail = relative(state, last_lines(text, TAIL_LINES));
    let start = tail.ceil_char_boundary(tail.len().saturating_sub(MAX_TOOL_TEXT));
    let mut nodes = Vec::new();
    if relative(state, whole).len() > tail.len() - start {
        let count = TAIL_LINES.to_string();
        nodes.push(muted(ctx.format(UI_LAST_LINES, &[("count", &count)])));
    }
    nodes.push(json!({"type": "code", "text": &tail[start..]}));
    nodes
}

/// The nodes shown when the details of a tool call are open, and on a permission request.
fn tool_details(
    ctx: &Ctx,
    state: &State,
    (at, tool, title): (usize, &Tool, &str),
    preview: bool,
) -> Vec<Value> {
    let mut children = Vec::new();
    let text: String = tool
        .content
        .iter()
        .filter_map(|content| match content {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !text.trim().is_empty() {
        children.extend(output_nodes(ctx, state, &text));
    }
    let label = if preview { UI_PREVIEW } else { UI_DIFF };
    let mut diffs = 0;
    for content in &tool.content {
        if let Content::Terminal(id) = content
            && let Some(term) = state.terminals.iter().find(|term| term.id == *id)
        {
            let command = relative(state, &term.command);
            if !title.contains(&command) {
                children.push(json!({"type": "text", "mono": true, "text": clip(&command, 500)}));
            }
            if !term.tail.trim().is_empty() && term.tail.trim() != text.trim() {
                children.extend(output_nodes(ctx, state, &term.tail));
            }
        }
        if let Content::Diff { path, old, new } = content {
            if diffs < 5 {
                let shown = relative(state, path);
                let (added, removed) = line_stats(old.as_deref().unwrap_or_default(), new);
                children.push(file_row(vec![
                    json!({"type": "text", "mono": true, "text": shown}),
                    json!({"type": "text", "spans": count_spans(added, removed)}),
                    compact(
                        format!("tdiff:{at}:{diffs}"),
                        ctx.tr(label),
                        "winc:diff",
                        &shown,
                    ),
                ]));
            }
            diffs += 1;
        }
    }
    if diffs > 5 {
        let more = (diffs - 5).to_string();
        children.push(muted(ctx.format(UI_MORE_DIFFS, &[("count", &more)])));
    }
    children
}

/// `text` with its first letter in lower case when it starts a capitalised word, so that a tool
/// title reads as part of a sentence.
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(first), Some(second))
            if first.is_ascii_uppercase() && second.is_ascii_lowercase() =>
        {
            format!("{}{}", first.to_ascii_lowercase(), &text[1..])
        }
        _ => text.to_owned(),
    }
}

/// What the agent wants to do, from the title of the tool call or else its kind.
fn action_text(ctx: &Ctx, state: &State, tool: &Tool) -> String {
    let title = relative(state, tool.title.trim());
    if !title.is_empty() {
        return lower_first(&title.chars().take(160).collect::<String>());
    }
    ctx.tr(match tool.kind.as_str() {
        "edit" => PERM_EDIT,
        "delete" => PERM_DELETE,
        "move" => PERM_MOVE,
        "read" => PERM_READ,
        "search" => PERM_SEARCH,
        "execute" => PERM_EXECUTE,
        "fetch" => PERM_FETCH,
        _ => PERM_OTHER,
    })
}

/// The buttons of a permission request. Allow once is primary and Deny follows it. An option of
/// a kind this plugin does not know keeps the label of the agent and a neutral look. The option
/// that allows for the whole session is a link on its own line.
fn permission_buttons(ctx: &Ctx, at: usize, options: &[PermissionOption]) -> Vec<Value> {
    let (mut once, mut deny, mut always) = (None, None, None);
    let mut others = Vec::new();
    for (index, option) in options.iter().enumerate() {
        let id = format!("perm:{at}:{index}");
        let mut node = match option.kind.as_str() {
            "allow_once" if once.is_none() => button(id, ctx.tr(PERM_ONCE), true),
            "reject_once" if deny.is_none() => button(id, ctx.tr(PERM_DENY), false),
            "allow_always" if always.is_none() => {
                always = Some(json!({"type": "link", "id": id, "text": option.name}));
                continue;
            }
            _ => button(id, option.name.clone(), false),
        };
        node["tooltip"] = json!(option.name);
        match option.kind.as_str() {
            "allow_once" if once.is_none() => once = Some(node),
            "reject_once" if deny.is_none() => deny = Some(node),
            _ => others.push(node),
        }
    }
    let row: Vec<Value> = once.into_iter().chain(deny).chain(others).collect();
    let mut nodes = vec![json!({"type": "box", "direction": "row", "gap": 8, "children": row})];
    nodes.extend(always);
    nodes
}

/// The card that asks the user to allow what the agent wants to do.
fn permission_card(
    ctx: &Ctx,
    state: &State,
    (at, tool, title): (usize, &Tool, &str),
    options: &[PermissionOption],
) -> Value {
    let agent = agents::find(&state.agents, &state.provider);
    let action = action_text(ctx, state, tool);
    let mut children = vec![bold(
        ctx.format(PERM_TITLE, &[("agent", &agent.name), ("action", &action)]),
    )];
    children.extend(tool_details(ctx, state, (at, tool, title), true));
    children.extend(tool_images(ctx, state, tool));
    children.extend(permission_buttons(ctx, at, options));
    json!({
        "type": "box",
        "id": format!("tool{at}"),
        "style": "card",
        "gap": 8,
        "children": children,
    })
}

pub(super) fn tool_node(ctx: &Ctx, state: &State, at: usize, tool: &Tool) -> Value {
    let status_key = match tool.status.as_str() {
        "in_progress" => TOOL_RUNNING,
        "completed" => TOOL_DONE,
        "failed" => TOOL_FAILED,
        "cancelled" => TOOL_CANCELLED,
        _ => TOOL_PENDING,
    };
    let title = relative(
        state,
        if tool.title.is_empty() {
            &tool.id
        } else {
            &tool.title
        },
    );
    if let Some(prompt) = &tool.prompt {
        return permission_card(ctx, state, (at, tool, &title), &prompt.options);
    }
    let details = tool_details(ctx, state, (at, tool, &title), false);
    let expandable = !details.is_empty();
    let toggle = format!("tt:{at}");
    let click = expandable.then_some(toggle.as_str());
    let tip: String = title.chars().take(500).collect();
    let failed = tool.status == "failed";
    let (mut added, mut removed) = (0, 0);
    for content in &tool.content {
        if let Content::Diff { old, new, .. } = content {
            let (more, less) = line_stats(old.as_deref().unwrap_or_default(), new);
            added += more;
            removed += less;
        }
    }
    let counts = if added + removed > 0 {
        format!("  +{added} -{removed}").len()
    } else {
        0
    };
    let short = short_name(&title, TOOL_WIDTH.saturating_sub(counts).max(10));
    let mut first = json!({"text": short});
    if failed {
        first["fg"] = json!("ansi:red");
    }
    if expandable {
        first["link"] = json!(toggle);
    }
    let mut spans = vec![first];
    if added + removed > 0 {
        spans.push(span("  ", None));
        spans.extend(count_spans(added, removed));
    }
    let mut row = Vec::new();
    if expandable {
        row.push(icons::chevron(tool.open, &tip, click));
    }
    row.push(icons::kind(&tool.kind, &tip, click));
    row.push(json!({"type": "text", "spans": spans}));
    row.push(icons::status(&tool.status, &ctx.tr(status_key), click));
    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": row,
    })];
    children.extend(tool_images(ctx, state, tool));
    if tool.open {
        if short != title {
            children.push(json!({"type": "text", "mono": true, "text": clip(&title, 500)}));
        }
        children.extend(details);
    }
    json!({
        "type": "box",
        "id": format!("tool{at}"),
        "gap": 4,
        "children": children,
    })
}
