//! The area above the composer: the plan, confirmations and the changed files.

use std::collections::HashMap;

use super::*;

fn plan_node(ctx: &Ctx, state: &State) -> Option<Value> {
    let entries: &[PlanEntry] = state.items.iter().find_map(|item| match item {
        Item::Plan(entries) if !entries.is_empty() => Some(entries.as_slice()),
        _ => None,
    })?;
    let done = entries
        .iter()
        .filter(|entry| entry.status == "completed")
        .count();
    let title = ctx.format(
        UI_PLAN,
        &[
            ("done", &done.to_string()),
            ("total", &entries.len().to_string()),
        ],
    );
    let items: Vec<String> = entries
        .iter()
        .take(100)
        .map(|entry| {
            let mark = match entry.status.as_str() {
                "completed" => "[x]",
                "in_progress" => "[~]",
                _ => "[ ]",
            };
            format!("{mark} {}", clip(&entry.text, 300))
        })
        .collect();
    Some(json!({
        "type": "tabs",
        "kind": "accordion",
        "id": PLAN,
        "titles": [title],
        "selected": state.plan_open.then_some(0),
        "children": [{
            "type": "box",
            "id": "planlist",
            "maxHeight": PLAN_HEIGHT,
            "children": [{"type": "list", "items": items}],
        }],
    }))
}

/// A card with a question and its two buttons.
fn question(lines: Vec<Value>, yes: (String, bool), no: String) -> Value {
    let mut children = lines;
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 8,
        "children": [
            button("confirmyes".to_owned(), yes.0, yes.1),
            button("confirmno".to_owned(), no, false),
        ],
    }));
    json!({"type": "box", "id": "confirm", "style": "card", "gap": 8, "children": children})
}

/// The card that asks before a new chat, another agent or an opened chat drops a running reply
/// or queued messages.
fn leave_card(ctx: &Ctx, state: &State, leave: &Leave) -> Value {
    let mut lines = Vec::new();
    for (shown, key) in [
        (state.prompting, CONFIRM_RUNNING),
        (!state.queue.is_empty(), CONFIRM_QUEUED),
    ] {
        if shown {
            lines.push(json!({"type": "text", "text": ctx.tr(key)}));
        }
    }
    let yes = match leave {
        Leave::NewChat => ctx.tr(CONFIRM_STOP_NEW),
        Leave::Agent(id) => ctx.format(
            CONFIRM_STOP_SWITCH,
            &[("agent", &agents::find(&state.agents, id).name)],
        ),
        Leave::History(_) => ctx.tr(CONFIRM_STOP_OPEN),
    };
    question(lines, (yes, true), ctx.tr(UI_CANCEL))
}

/// The confirmation card that replaces the chat views, which is the one for a new chat.
pub(super) fn confirm_overlay(ctx: &Ctx, state: &State) -> Option<Value> {
    match &state.confirm {
        Some(Confirm::Leave(leave)) => Some(leave_card(ctx, state, leave)),
        _ => None,
    }
}

/// The confirmation card above the composer.
fn confirm_node(ctx: &Ctx, state: &State) -> Option<Value> {
    match state.confirm.as_ref()? {
        Confirm::Leave(leave) => Some(leave_card(ctx, state, leave)),
        Confirm::RejectAll => None,
    }
}

/// The shortest ends of the paths that tell them apart: the file name, and as many folders
/// before it as it takes when several files share it.
fn labels(paths: &[&str]) -> Vec<String> {
    let parts: Vec<Vec<&str>> = paths
        .iter()
        .map(|path| {
            path.split(['/', '\\'])
                .filter(|part| !part.is_empty())
                .collect()
        })
        .collect();
    let mut depth = vec![1usize; parts.len()];
    loop {
        let names: Vec<String> = parts
            .iter()
            .zip(&depth)
            .map(|(parts, depth)| parts[parts.len().saturating_sub(*depth)..].join("/"))
            .collect();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for name in &names {
            *seen.entry(name).or_default() += 1;
        }
        let mut changed = false;
        for (at, name) in names.iter().enumerate() {
            if seen[name.as_str()] > 1 && depth[at] < parts[at].len() {
                depth[at] += 1;
                changed = true;
            }
        }
        if !changed {
            return names;
        }
    }
}

/// The name of a changed file with a mark for a new one.
fn file_label(ctx: &Ctx, name: &str, created: bool) -> String {
    if created {
        format!(
            "{} ({})",
            short_name(name, FILE_WIDTH - 6),
            ctx.tr(UI_NEW_FILE)
        )
    } else {
        short_name(name, FILE_WIDTH)
    }
}

fn review_node(ctx: &Ctx, state: &State) -> Option<Value> {
    if state.changes.is_empty() {
        return None;
    }
    let count = state.changes.len();
    let listed = &state.changes[..count.min(MAX_CHANGES)];
    let shown: Vec<&str> = listed.iter().map(|change| change.shown.as_str()).collect();
    let names = labels(&shown);
    let summary = if count == 1 {
        let change = &listed[0];
        let mut spans = vec![json!({
            "text": file_label(ctx, &names[0], change.created()),
            "bold": true,
        })];
        if let Some((added, removed)) = change.counts() {
            spans.push(span("  ", None));
            spans.extend(count_spans(added, removed));
        }
        file_row(vec![
            json!({"type": "box", "children": [{"type": "text", "spans": spans}]}),
            compact(
                format!("rd:{}", change.id),
                ctx.tr(UI_DIFF),
                "winc:diff",
                &change.shown,
            ),
            compact(
                format!("rk:{}", change.id),
                ctx.tr(UI_KEEP),
                "winc:check",
                &change.shown,
            ),
            compact(
                format!("rr:{}", change.id),
                ctx.tr(UI_REJECT),
                "winc:restart",
                &change.shown,
            ),
        ])
    } else {
        let mark = if state.changes_open { "▾" } else { "▸" };
        let text = ctx.format(UI_CHANGES, &[("count", &count.to_string())]);
        file_row(vec![json!({"type": "box", "children": [
            {"type": "link", "id": "cb", "text": format!("{mark} {text}")}
        ]})])
    };
    let mut children = vec![json!({"type": "separator"}), summary];
    if count > 1 && state.changes_open {
        let mut files = Vec::new();
        for (change, name) in listed.iter().zip(&names) {
            files.push(file_row(vec![
                json!({
                    "type": "link",
                    "id": format!("rn:{}", change.id),
                    "text": file_label(ctx, name, change.created()),
                }),
                compact(
                    format!("rd:{}", change.id),
                    ctx.tr(UI_DIFF),
                    "winc:diff",
                    &change.shown,
                ),
                compact(
                    format!("rk:{}", change.id),
                    ctx.tr(UI_KEEP),
                    "winc:check",
                    &change.shown,
                ),
                compact(
                    format!("rr:{}", change.id),
                    ctx.tr(UI_REJECT),
                    "winc:restart",
                    &change.shown,
                ),
            ]));
        }
        if count > MAX_CHANGES {
            let more = (count - MAX_CHANGES).to_string();
            files.push(muted(ctx.format(UI_MORE_CHANGES, &[("count", &more)])));
        }
        children.push(json!({"type": "box", "id": "files", "maxHeight": REVIEW_HEIGHT, "gap": 4, "children": files}));
        {
            children.push(if state.confirm == Some(Confirm::RejectAll) {
                let text = ctx.format(CONFIRM_REJECT_ALL, &[("count", &count.to_string())]);
                question(
                    vec![json!({"type": "text", "text": text})],
                    (ctx.tr(UI_REJECT), true),
                    ctx.tr(UI_CANCEL),
                )
            } else {
                file_row(vec![
                    json!({
                        "type": "button",
                        "id": "keepall",
                        "text": ctx.tr(UI_KEEP_ALL),
                        "icon": "winc:check",
                    }),
                    json!({
                        "type": "button",
                        "id": "rejectall",
                        "text": ctx.tr(UI_REJECT_ALL),
                        "icon": "winc:restart",
                    }),
                ])
            });
        }
    }
    Some(json!({"type": "box", "id": REVIEW, "gap": 4, "children": children}))
}

/// The plan, the confirmation and the changed files, above the composer.
pub(super) fn dock_node(ctx: &Ctx, state: &State) -> Value {
    let children: Vec<Value> = [
        plan_node(ctx, state),
        confirm_node(ctx, state),
        review_node(ctx, state),
    ]
    .into_iter()
    .flatten()
    .collect();
    json!({"type": "box", "id": DOCK, "gap": 6, "children": children})
}
