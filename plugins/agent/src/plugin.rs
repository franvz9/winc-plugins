//! Winc events: page lifecycle, settings, terminal exits, the controls and the buttons.

use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::Value;
use winc_plugin::{Call, Fault, Handler, Host, Reply};

use crate::agents::{self, DEFAULT_AGENT};
use crate::state::{Ctx, Dirty, Phase, Settings, State, Workspace, answer_cancelled};
use crate::store::Memory;
use crate::{
    actions, attach, confirm, context, history, page, picker, review, session, slash, terminals,
    winc,
};

pub struct Agent {
    state: Arc<Mutex<State>>,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::new())),
        }
    }
}

impl Agent {
    fn ctx(&self, host: &Host) -> Ctx {
        Ctx {
            host: host.clone(),
            state: self.state.clone(),
        }
    }
}

/// The folder of a `winc/initialize` or `winc/workspaceChanged` place, on this machine or on an
/// SSH host.
fn folder(place: &Value) -> Option<Workspace> {
    if let (Some(host), Some(path)) = (
        place["remote"]["host"].as_str(),
        place["remote"]["path"].as_str(),
    ) {
        return Some(Workspace {
            path: path.to_owned(),
            host: Some(host.to_owned()),
        });
    }
    place["path"].as_str().map(Workspace::local)
}

/// The numbers after `prefix` in a node id, separated by colons.
fn numbers(id: &str, prefix: &str) -> Option<Vec<usize>> {
    id.strip_prefix(prefix)?
        .split(':')
        .map(|part| part.parse().ok())
        .collect()
}

fn run(ctx: &Ctx, task: impl FnOnce(&Ctx) + Send + 'static) {
    let ctx = ctx.clone();
    thread::spawn(move || task(&ctx));
}

impl Handler for Agent {
    fn notify(&self, host: &Host, method: &str, params: Value) {
        let ctx = self.ctx(host);
        match method {
            "winc/initialize" => {
                let memory = Memory::load();
                let list = agents::load_list(&ctx);
                let mut state = ctx.lock();
                state.settings = Settings::read(&params["settings"]);
                state.workspace = folder(&params["workspace"]);
                state.provider = memory
                    .provider
                    .clone()
                    .filter(|id| list.iter().any(|agent| agent.id == *id))
                    .unwrap_or_else(|| DEFAULT_AGENT.to_owned());
                state.agents = list;
                state.memory = memory;
            }
            "winc/settingsChanged" => {
                ctx.lock().settings = Settings::read(&params["settings"]);
            }
            "winc/workspaceChanged" => {
                let (moved, connected) = {
                    let mut state = ctx.lock();
                    let workspace = folder(&params);
                    let moved = state.workspace != workspace;
                    if moved {
                        state.review_seq += 1;
                        state.changes.clear();
                        state.workspace = workspace;
                        state.link_lost = false;
                    }
                    (moved, state.phase != Phase::Idle)
                };
                if moved {
                    if connected {
                        session::dispose(&ctx);
                        let waiting = ctx.lock().reset_chat();
                        answer_cancelled(waiting);
                        page::touch(&ctx, &Dirty::ALL);
                        session::connect(&ctx);
                    }
                    page::touch(&ctx, &[Dirty::Review]);
                    run(&ctx, review::refresh);
                }
            }
            "winc/pageOpened" if params["page"] == winc::PAGE => {
                ctx.lock().opened = true;
                session::connect(&ctx);
                page::render(&ctx);
                run(&ctx, review::refresh);
                run(&ctx, agents::refresh);
            }
            "winc/pageClosed" if params["page"] == winc::PAGE => {
                ctx.lock().opened = false;
            }
            "winc/connectionChanged" => {
                let host = params["host"].as_str().unwrap_or_default().to_owned();
                let state = params["state"].as_str().unwrap_or_default().to_owned();
                run(&ctx, move |ctx| session::link_changed(ctx, &host, &state));
            }
            "winc/diffClosed" => {
                if let Some(id) = params["id"].as_str() {
                    ctx.lock().open_diffs.retain(|_, open| open != id);
                }
            }
            "winc/terminalExited" => {
                if let Some(id) = params["id"].as_u64() {
                    run(&ctx, move |ctx| terminals::exited(ctx, id));
                }
            }
            "winc/input" if params["id"] == page::INPUT => {
                let changed = {
                    let mut state = ctx.lock();
                    state.input = params["value"].as_str().unwrap_or_default().to_owned();
                    let moved = std::mem::take(&mut state.slash_at) != 0;
                    let reopened = std::mem::take(&mut state.slash_closed);
                    moved || reopened || slash::shown(&state) != state.shown_commands
                };
                if changed {
                    page::touch(&ctx, &[Dirty::Commands]);
                }
            }
            "winc/input" if params["id"] == page::CUSTOM_COMMAND => {
                let changed = {
                    let mut state = ctx.lock();
                    let was_empty = state.custom_draft.0.trim().is_empty();
                    state.custom_draft.0 = params["value"].as_str().unwrap_or_default().to_owned();
                    was_empty != state.custom_draft.0.trim().is_empty()
                };
                if changed {
                    page::touch(&ctx, &[Dirty::Setup]);
                }
            }
            "winc/input" if params["id"] == page::CUSTOM_ARGS => {
                ctx.lock().custom_draft.1 = params["value"].as_str().unwrap_or_default().to_owned();
            }
            "winc/input" if params["id"] == page::FILTER => {
                {
                    let mut state = ctx.lock();
                    state.filter = params["value"].as_str().unwrap_or_default().to_owned();
                    state.picker_at = 0;
                }
                page::touch(&ctx, &[Dirty::Picker]);
            }
            "winc/key" => {
                let key = params["key"].as_str().unwrap_or_default();
                match params["id"].as_str() {
                    Some(page::INPUT) => slash::key(&ctx, key),
                    Some(page::FILTER) => picker::key(&ctx, key),
                    _ => {}
                }
            }
            "winc/paste" if params["id"] == page::INPUT => {
                if let Some(data) = params["data"].as_str() {
                    attach::pasted(&ctx, data.to_owned());
                }
            }
            "winc/drop" if params["id"] == page::INPUT => {
                let paths: Vec<String> = params["paths"]
                    .as_array()
                    .map(|paths| {
                        paths
                            .iter()
                            .filter_map(|p| p.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                run(&ctx, move |ctx| attach::dropped(ctx, &paths));
            }
            "winc/submit" if params["id"] == page::INPUT => {
                let text = params["value"].as_str().unwrap_or_default().to_owned();
                run(&ctx, move |ctx| session::send(ctx, &text));
            }
            "winc/action" if params["action"] == "attach" => {
                let context = params["context"].clone();
                run(&ctx, move |ctx| attach::from_menu(ctx, &context));
            }
            "winc/action" if params["action"] == "add-selection" => {
                run(&ctx, context::add_selection);
            }
            "winc/change" => self.change(&ctx, &params),
            "winc/click" => self.click(&ctx, params["id"].as_str().unwrap_or_default()),
            _ => {}
        }
    }

    fn request(&self, _host: &Host, _call: &mut Call) -> Reply {
        Err(Fault::Method.into())
    }

    fn close(&self) {
        session::shutdown(&self.state);
    }
}

impl Agent {
    fn change(&self, ctx: &Ctx, params: &Value) {
        let id = params["id"].as_str().unwrap_or_default();
        let value = params["value"].as_u64().map(|n| n as usize);
        if let Some([at]) = numbers(id, "cfg:").as_deref() {
            if let Some(value) = value {
                let at = *at;
                run(ctx, move |ctx| session::set_choice(ctx, at, value));
            }
        } else if id == "plan" && params["property"] == "selected" {
            ctx.lock().plan_open = !params["value"].is_null();
        } else if id == page::ERROR_DETAILS && params["property"] == "selected" {
            ctx.lock().details_open = !params["value"].is_null();
        } else if let Some(thought) = id.strip_prefix('t').and_then(|n| n.parse::<u64>().ok())
            && params["property"] == "selected"
        {
            let open = !params["value"].is_null();
            for item in &mut ctx.lock().items {
                if let crate::state::Item::Thought {
                    id, open: shown, ..
                } = item
                    && *id == thought
                {
                    *shown = open;
                }
            }
        }
    }

    fn click(&self, ctx: &Ctx, id: &str) {
        match id {
            "send" => {
                let text = ctx.lock().input.clone();
                run(ctx, move |ctx| session::send(ctx, &text));
            }
            "stop" => run(ctx, session::stop),
            "attach" => run(ctx, attach::pick),
            "new" => run(ctx, confirm::new_chat),
            "backchat" => run(ctx, session::close_view),
            "historyback" => run(ctx, history::back),
            "confirmyes" => run(ctx, confirm::accept),
            "confirmno" => run(ctx, confirm::dismiss),
            "retry" => run(ctx, session::connect),
            "cancel" => run(ctx, session::cancel_connect),
            "agentbtn" => run(ctx, session::toggle_picker),
            "history" => run(ctx, history::toggle),
            "customsave" => run(ctx, session::save_custom),
            "customedit" => run(ctx, session::edit_custom),
            "customcancel" => run(ctx, session::cancel_custom),
            "cb" => {
                {
                    let mut state = ctx.lock();
                    state.changes_open = !state.changes_open;
                }
                page::touch(ctx, &[Dirty::Review]);
            }
            "keepall" => run(ctx, |ctx| review::keep(ctx, None)),
            "rejectall" => run(ctx, confirm::reject_all),
            _ => self.card_click(ctx, id),
        }
    }

    fn card_click(&self, ctx: &Ctx, id: &str) {
        let change = |prefix: &str, task: fn(&Ctx, u64)| {
            numbers(id, prefix)
                .and_then(|n| n.first().copied())
                .map(|n| run(ctx, move |ctx| task(ctx, n as u64)))
                .is_some()
        };
        if change("rd:", review::diff)
            || change("rn:", review::diff)
            || change("rk:", |ctx, id| review::keep(ctx, Some(id)))
            || change("rr:", |ctx, id| review::reject(ctx, Some(id)))
        {
            return;
        }
        if let Some([tool, option]) = numbers(id, "perm:").as_deref() {
            let (tool, option) = (*tool, *option);
            run(ctx, move |ctx| actions::choose(ctx, tool, option));
        } else if let Some([tool]) = numbers(id, "tt:").as_deref() {
            let tool = *tool;
            if let Some(known) = ctx.lock().tools.get_mut(tool) {
                known.open = !known.open;
            }
            page::touch(ctx, &[Dirty::Tool(tool)]);
        } else if let Some([queued]) = numbers(id, "qs:").as_deref() {
            let queued = *queued as u64;
            run(ctx, move |ctx| session::send_now(ctx, queued));
        } else if let Some([image]) = numbers(id, "ar:").as_deref() {
            let image = *image as u64;
            run(ctx, move |ctx| attach::remove(ctx, image));
        } else if let Some([item]) = numbers(id, "cr:").as_deref() {
            let item = *item as u64;
            run(ctx, move |ctx| context::remove(ctx, item));
        } else if let Some([queued]) = numbers(id, "qr:").as_deref() {
            let queued = *queued as u64;
            run(ctx, move |ctx| session::unqueue(ctx, queued));
        } else if let Some([at]) = numbers(id, "hs:").as_deref() {
            let at = *at;
            run(ctx, move |ctx| confirm::open_history(ctx, at));
        } else if let Some(name) = id.strip_prefix("cmd:") {
            let name = name.to_owned();
            run(ctx, move |ctx| slash::pick(ctx, &name));
        } else if let Some(agent) = id.strip_prefix("pick:") {
            let agent = agent.to_owned();
            run(ctx, move |ctx| confirm::pick_agent(ctx, &agent));
        } else if let Some([tool, at]) = numbers(id, "tdiff:").as_deref() {
            let (tool, at) = (*tool, *at);
            run(ctx, move |ctx| actions::tool_diff(ctx, tool, at));
        } else if let Some([at]) = numbers(id, "auth:").as_deref() {
            let at = *at;
            run(ctx, move |ctx| session::authenticate(ctx, at));
        } else if let Some([at]) = numbers(id, "authrun:").as_deref() {
            let at = *at;
            run(ctx, move |ctx| session::run_auth_terminal(ctx, at));
        }
    }
}
