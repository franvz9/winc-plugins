//! The past sessions of the current agent and folder: the ones the agent lists, or else the ones
//! this plugin started, and loading one into the chat.

use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::acp::{self, AcpError};
use crate::page;
use crate::state::{Ctx, Dirty, HistoryEntry, Item, Phase};
use crate::store::Saved;
use crate::terminals;
use crate::text::*;

/// The most characters of a stored title.
const TITLE_CHARS: usize = 80;
/// The most pages of a `session/list` that are read, and the most sessions listed.
const MAX_PAGES: usize = 5;
const MAX_LISTED: usize = 50;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// The seconds that local time is ahead of UTC, read once from the system. UTC is assumed when
/// it cannot be read.
pub fn local_offset() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        let output = if cfg!(windows) {
            Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[int][TimeZoneInfo]::Local.GetUtcOffset([DateTime]::UtcNow).TotalSeconds",
                ])
                .output()
        } else {
            Command::new("date").arg("+%z").output()
        };
        let text = output
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default();
        if cfg!(windows) {
            text.parse().unwrap_or(0)
        } else {
            zone_seconds(&text).unwrap_or(0)
        }
    })
}

/// The seconds of an offset such as `+0530` or `-0800`.
fn zone_seconds(text: &str) -> Option<i64> {
    let sign = match text.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let digits = text
        .get(1..5)
        .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))?;
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// The group of the history list a session belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Day {
    Today,
    Yesterday,
    Earlier,
}

/// The calendar day of `time` relative to `now`, both in seconds since the Unix epoch, for a
/// zone that is `offset` seconds ahead of UTC. A session without a time is an earlier one.
pub fn day_of(now: i64, time: Option<i64>, offset: i64) -> Day {
    let Some(time) = time else {
        return Day::Earlier;
    };
    let days = |seconds: i64| (seconds + offset).div_euclid(86_400);
    match days(now) - days(time) {
        ..=0 => Day::Today,
        1 => Day::Yesterday,
        _ => Day::Earlier,
    }
}

/// The title of a session that starts with the message `text`: its first line that is not blank.
pub fn title_of(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    line.chars().take(TITLE_CHARS).collect()
}

/// The text without the block of context that this plugin appends to each message, which is
/// `<context>` with the lines of `session::context_block` and `</context>` at the end, and
/// without the `<selection>` blocks of added code that come before it. Text that does not end in
/// such a block is returned as it is.
pub fn strip_context(text: &str) -> &str {
    let trimmed = text.trim_end();
    let Some(body) = trimmed.strip_suffix("\n</context>") else {
        return text;
    };
    let Some(start) = body.rfind("<context>\nWorkspace: ") else {
        return text;
    };
    let mut lines = body[start..].lines().skip(1);
    let ordered = ["Workspace: ", "Active file: ", "Selection: "];
    let mut next = 0;
    for line in lines.by_ref() {
        match ordered[next..]
            .iter()
            .position(|prefix| line.starts_with(prefix))
        {
            Some(at) => next += at + 1,
            None => return text,
        }
    }
    if next < 2 {
        return text;
    }
    strip_selections(text[..start].trim_end())
}

/// The text without the `<selection>` blocks of `context::ContextItem::text_block` at its end.
fn strip_selections(mut text: &str) -> &str {
    while let Some(body) = text.strip_suffix("\n</selection>") {
        match body.rfind("<selection>\nLocation: ") {
            Some(start) => text = body[..start].trim_end(),
            None => break,
        }
    }
    text
}

/// Keeps the open session, with its title so far, among the sessions of this plugin.
fn remember(ctx: &Ctx, with_title: bool) {
    let memory = {
        let mut state = ctx.lock();
        let Some(session) = state.session.clone() else {
            return;
        };
        let Some(workspace) = state.workspace.as_ref().map(|workspace| workspace.key()) else {
            return;
        };
        let title = state.session_title.clone().unwrap_or_default();
        if with_title && title.is_empty() {
            return;
        }
        let agent = state.provider.clone();
        state.memory.record_session(Saved {
            id: session,
            agent,
            workspace,
            title,
            time: now(),
        });
        state.memory.clone()
    };
    memory.save();
}

/// Records a session that has just been opened.
pub fn note_session(ctx: &Ctx, _session: &str) {
    remember(ctx, false);
}

/// Records the time and the title of the open session when a turn starts.
pub fn note_turn(ctx: &Ctx) {
    remember(ctx, true);
}

/// Shows or hides the history view.
pub fn toggle(ctx: &Ctx) {
    let open = {
        let mut state = ctx.lock();
        state.history_open = !state.history_open;
        state.picking = false;
        state.history_detail = None;
        state.history_loading = state.history_open;
        state.history.clear();
        state.history_open
    };
    page::render(ctx);
    if open {
        let ctx = ctx.clone();
        thread::spawn(move || load_list(&ctx));
    }
}

/// Leaves the first message of a session that cannot be resumed and shows the list again.
pub fn back(ctx: &Ctx) {
    ctx.lock().history_detail = None;
    page::render(ctx);
}

/// Reads the list of past sessions and shows it. The sessions of the agent come first when it
/// lists them, otherwise the sessions this plugin started are used.
fn load_list(ctx: &Ctx) {
    let (conn, generation, agent, workspace, caps, stored) = {
        let state = ctx.lock();
        let Some(workspace) = state.workspace.clone() else {
            return;
        };
        let stored: Vec<HistoryEntry> = state
            .memory
            .sessions
            .iter()
            .filter(|saved| {
                saved.agent == state.provider
                    && saved.workspace == workspace.key()
                    && !saved.title.is_empty()
            })
            .map(|saved| HistoryEntry {
                id: saved.id.clone(),
                title: saved.title.clone(),
                time: Some(saved.time),
            })
            .collect();
        (
            state.connection.clone(),
            state.generation,
            state.provider.clone(),
            workspace,
            state.caps,
            stored,
        )
    };
    let mut entries = stored.clone();
    if caps.list
        && let Some(conn) = conn
    {
        let mut listed = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut params = json!({"cwd": workspace.path});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let Ok(result) = conn.request("session/list", params) else {
                break;
            };
            let (page, next) = acp::listed_sessions(&result);
            listed.extend(page);
            cursor = next;
            if cursor.is_none() || listed.len() >= MAX_LISTED {
                break;
            }
        }
        if !listed.is_empty() {
            entries = listed
                .into_iter()
                .map(|item| {
                    let known = stored.iter().find(|entry| entry.id == item.id);
                    HistoryEntry {
                        title: item
                            .title
                            .or_else(|| known.map(|entry| entry.title.clone()))
                            .unwrap_or_default(),
                        time: item.updated.or_else(|| known.and_then(|entry| entry.time)),
                        id: item.id,
                    }
                })
                .collect();
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
    entries.truncate(MAX_LISTED);
    {
        let mut state = ctx.lock();
        if state.generation != generation || state.provider != agent || !state.history_open {
            return;
        }
        state.history = entries;
        state.history_loading = false;
    }
    page::render(ctx);
}

/// Opens the past session at `index` of the history view. An agent that can neither load nor
/// resume sessions shows the first message of the session instead.
pub fn choose(ctx: &Ctx, index: usize) {
    enum Way {
        Load,
        Resume,
    }
    let (entry, conn, generation, way, released, waiting, workspace) = {
        let mut state = ctx.lock();
        let Some(entry) = state.history.get(index).cloned() else {
            return;
        };
        let way = match (state.caps.load, state.caps.resume) {
            (true, _) => Way::Load,
            (false, true) => Way::Resume,
            _ => {
                state.history_detail = Some(index);
                drop(state);
                page::render(ctx);
                return;
            }
        };
        let (Phase::Ready, false, Some(conn), Some(workspace)) = (
            &state.phase,
            state.prompting,
            state.connection.clone(),
            state.workspace.clone(),
        ) else {
            return;
        };
        let released = state.retire_terminals();
        let waiting = state.reset_chat();
        state.history_open = false;
        state.replaying = matches!(way, Way::Load);
        state.replay_message = None;
        state.session = Some(entry.id.clone());
        state.session_title = Some(entry.title.clone()).filter(|title| !title.is_empty());
        state.commands.clear();
        state.phase = Phase::Working(ctx.tr(STEP_SESSION));
        (
            entry,
            conn,
            state.generation,
            way,
            released,
            waiting,
            workspace,
        )
    };
    crate::state::answer_cancelled(waiting);
    terminals::release_all(ctx, released);
    page::render(ctx);
    let ctx = ctx.clone();
    thread::spawn(move || {
        let method = match way {
            Way::Load => "session/load",
            Way::Resume => "session/resume",
        };
        let result = conn.request(
            method,
            json!({"sessionId": entry.id, "cwd": workspace.path, "mcpServers": []}),
        );
        opened(
            &ctx,
            generation,
            &conn,
            &entry,
            matches!(way, Way::Resume),
            result,
        );
    });
}

/// Handles the reply of `session/load` or `session/resume`. When the agent refuses, a new
/// session is opened.
fn opened(
    ctx: &Ctx,
    generation: u64,
    conn: &std::sync::Arc<acp::Connection>,
    entry: &HistoryEntry,
    resumed: bool,
    result: Result<serde_json::Value, AcpError>,
) {
    match result {
        Ok(reply) => {
            // The stored choices of the agent apply again, as in a new session, and what the
            // agent then reports is what the dropdowns show.
            let (memory, provider, mut choices) = {
                let state = ctx.lock();
                (
                    state.memory.clone(),
                    state.provider.clone(),
                    acp::config_options(&reply["configOptions"]),
                )
            };
            if choices.is_empty()
                && let Some(modes) = acp::session_modes(&reply["modes"])
            {
                choices.push(modes);
            }
            if choices.is_empty() {
                choices.clone_from(&ctx.lock().choices);
            }
            crate::session::apply_memory(conn, &entry.id, &memory, &provider, &mut choices);
            {
                let mut state = ctx.lock();
                if state.generation != generation {
                    return;
                }
                state.replaying = false;
                state.choices = choices;
                let title = if entry.title.is_empty() {
                    ctx.tr(UI_UNTITLED)
                } else {
                    entry.title.clone()
                };
                if !resumed && !state.items.is_empty() {
                    let text = ctx.format(NOTICE_RESUMED_BOUNDARY, &[("title", &title)]);
                    state.items.push(Item::Boundary(text));
                }
                if resumed {
                    let text = ctx.format(NOTICE_RESUMED, &[("title", &title)]);
                    state.items.push(Item::Notice { text, tone: "info" });
                }
                state.phase = Phase::Ready;
            }
            remember(ctx, false);
            page::touch(ctx, &Dirty::ALL);
        }
        Err(_) => {
            {
                let mut state = ctx.lock();
                if state.generation != generation {
                    return;
                }
                state.replaying = false;
                state.items.clear();
                state.tools.clear();
                let text = ctx.tr(NOTICE_REOPEN_FAILED);
                state.items.push(Item::Notice {
                    text,
                    tone: "warning",
                });
                state.session = None;
            }
            if let Err(message) = crate::session::open_session(ctx, generation, conn) {
                crate::session::fail(ctx, generation, message);
            }
        }
    }
}

/// How long ago `time` was, such as `5 min ago`.
pub fn ago(ctx: &Ctx, time: Option<i64>) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let seconds = (now() - time).max(0);
    let (key, count) = match seconds {
        0..60 => return ctx.tr(UI_AGO_NOW),
        60..3600 => (UI_AGO_MINUTES, seconds / 60),
        3600..86_400 => (UI_AGO_HOURS, seconds / 3600),
        _ => (UI_AGO_DAYS, seconds / 86_400),
    };
    ctx.format(key, &[("count", &count.to_string())])
}
