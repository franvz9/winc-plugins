//! Connecting to the agent, signing in, the session, the turns of the conversation and the
//! requests of the agent.

use std::io::ErrorKind;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use winc_plugin::Cancel;

use crate::acp::AuthKind;
use crate::acp::{self, AUTH_REQUIRED, AcpError, Choice, Connection, Incoming, METHOD_NOT_FOUND};
use crate::agents::{self, AgentInfo};
use crate::context;
use crate::files;
use crate::history;
use crate::page;
use crate::remote;
use crate::review;
use crate::state::{
    Attachment, AuthRun, ContextItem, Ctx, Dirty, Item, Phase, Prompt, State, Workspace,
    answer_cancelled,
};
use crate::store::Memory;
use crate::terminals;
use crate::text::*;
use crate::winc;

const CLIENT_NAME: &str = "winc-agent";
/// How long the agent has to send nothing before the working line shows, and how often that is
/// checked.
const QUIET_AFTER: Duration = Duration::from_millis(800);
const QUIET_POLL: Duration = Duration::from_millis(200);
/// How often the dots of the working line change.
const TICK: Duration = Duration::from_millis(400);

fn notice(state: &mut State, text: String, tone: &'static str) {
    state.items.push(Item::Notice { text, tone });
}

fn current(ctx: &Ctx, generation: u64) -> bool {
    ctx.lock().generation == generation
}

/// Starts the agent of the chosen provider and opens a session.
pub fn connect(ctx: &Ctx) {
    let (generation, agent, settings, workspace) = {
        let mut state = ctx.lock();
        if !matches!(state.phase, Phase::Idle | Phase::Failed(_)) {
            return;
        }
        if state.provider == agents::CUSTOM && state.memory.custom_command.trim().is_empty() {
            drop(state);
            page::touch(ctx, &[Dirty::Chat]);
            return;
        }
        let waiting = state.take_waiting();
        state.prompting = false;
        let lost = state
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.host.clone())
            .filter(|_| state.link_lost);
        let Some(workspace) = state.workspace.clone() else {
            state.phase = Phase::Failed(ctx.tr(ERROR_NO_WORKSPACE));
            drop(state);
            answer_cancelled(waiting);
            page::touch(ctx, &[Dirty::Status, Dirty::Chat, Dirty::Actions]);
            return;
        };
        if let Some(host) = lost {
            state.phase = Phase::Failed(ctx.format(ERROR_CONNECTION, &[("host", &host)]));
            drop(state);
            answer_cancelled(waiting);
            page::touch(ctx, &Dirty::ALL);
            return;
        }
        state.generation += 1;
        let name = agents::find(&state.agents, &state.provider).name;
        state.phase = Phase::Working(match &workspace.host {
            Some(host) => ctx.format(STEP_REMOTE, &[("host", host)]),
            None => ctx.format(STEP_STARTING, &[("agent", &name)]),
        });
        state.launch = None;
        state.auth.clear();
        state.choices.clear();
        state.commands.clear();
        answer_cancelled(waiting);
        (
            state.generation,
            agents::find(&state.agents, &state.provider),
            state.settings.clone(),
            workspace,
        )
    };
    page::touch(ctx, &Dirty::ALL);
    let ctx = ctx.clone();
    thread::spawn(move || {
        if let Err(message) = establish(&ctx, generation, &agent, &settings, &workspace) {
            fail(&ctx, generation, message);
        }
    });
}

fn set_working(ctx: &Ctx, generation: u64, text: String) {
    {
        let mut state = ctx.lock();
        if state.generation != generation || !matches!(state.phase, Phase::Working(_)) {
            return;
        }
        state.phase = Phase::Working(text);
    }
    page::touch(ctx, &[Dirty::Status]);
}

pub fn fail(ctx: &Ctx, generation: u64, message: String) {
    let (connection, released) = {
        let mut state = ctx.lock();
        if state.generation != generation {
            return;
        }
        state.phase = Phase::Failed(message);
        state.session = None;
        (state.connection.take(), state.retire_terminals())
    };
    terminals::release_all(ctx, released);
    if let Some(connection) = connection {
        connection.stop();
    }
    page::touch(ctx, &Dirty::ALL);
}

fn establish(
    ctx: &Ctx,
    generation: u64,
    agent: &AgentInfo,
    settings: &crate::state::Settings,
    workspace: &Workspace,
) -> Result<(), String> {
    let report = |text: String| set_working(ctx, generation, text);
    let launch = agents::prepare(ctx, agent, settings, &report)?;
    if !current(ctx, generation) {
        return Ok(());
    }
    // An agent on an SSH host runs through a local `ssh` process that starts in the plugin folder.
    let (spawned, cwd) = match &workspace.host {
        Some(host) => (
            remote::wrap(host, &workspace.path, &launch),
            remote::local_dir(),
        ),
        None => (launch.clone(), workspace.path.clone()),
    };
    set_working(
        ctx,
        generation,
        ctx.format(STEP_STARTING, &[("agent", &agent.name)]),
    );
    let sink = {
        let ctx = ctx.clone();
        move |conn: &Arc<Connection>, message| incoming(&ctx, generation, conn, message)
    };
    let conn = Connection::spawn(&spawned, &cwd, sink).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            ctx.format(ERROR_NOT_FOUND, &[("program", &launch.program)])
        } else {
            ctx.format(
                ERROR_SPAWN,
                &[("program", &launch.program), ("error", &error.to_string())],
            )
        }
    })?;
    {
        let mut state = ctx.lock();
        if state.generation != generation {
            drop(state);
            conn.stop();
            return Ok(());
        }
        state.connection = Some(conn.clone());
        state.launch = Some(launch);
    }
    let init = conn
        .request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": true, "writeTextFile": true},
                    "terminal": true,
                    "auth": {"terminal": true},
                },
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "title": "Winc Agent",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )
        .map_err(|error| describe(ctx, &conn, &error))?;
    if init["protocolVersion"].as_u64() != Some(1) {
        let version = init["protocolVersion"].to_string();
        return Err(ctx.format(ERROR_PROTOCOL, &[("version", &version)]));
    }
    {
        let mut state = ctx.lock();
        if state.generation != generation {
            return Ok(());
        }
        state.auth = acp::auth_methods(&init["authMethods"]);
        state.caps = acp::capabilities(&init);
        if !state.caps.image {
            state.attachments.clear();
            for queued in &mut state.queue {
                queued.images.clear();
            }
            state
                .queue
                .retain(|queued| !queued.text.is_empty() || !queued.context.is_empty());
        }
    }
    open_session(ctx, generation, &conn)
}

/// The message of a failed request. When the process has ended, the end of its error output
/// is added.
fn describe(ctx: &Ctx, conn: &Connection, error: &AcpError) -> String {
    if error.code != acp::CLOSED {
        return error.message.clone();
    }
    let output = conn.error_output();
    ctx.format(ERROR_EXITED, &[("output", agents::tail(&output, 600))])
        .trim()
        .to_owned()
}

/// Creates a session. The user is asked to sign in when the agent needs it.
pub fn open_session(ctx: &Ctx, generation: u64, conn: &Arc<Connection>) -> Result<(), String> {
    let (workspace, memory, provider_id) = {
        let state = ctx.lock();
        (
            state
                .workspace
                .as_ref()
                .map(|workspace| workspace.path.clone())
                .unwrap_or_default(),
            state.memory.clone(),
            state.provider.clone(),
        )
    };
    let reply = conn.request("session/new", json!({"cwd": workspace, "mcpServers": []}));
    let result = match reply {
        Ok(result) => result,
        Err(error) if error.code == AUTH_REQUIRED && !ctx.lock().auth.is_empty() => {
            let mut state = ctx.lock();
            if state.generation == generation {
                state.phase = Phase::NeedAuth;
                drop(state);
                page::touch(ctx, &Dirty::ALL);
            }
            return Ok(());
        }
        Err(error) => return Err(describe(ctx, conn, &error)),
    };
    let Some(session) = result["sessionId"].as_str() else {
        return Err(ctx.tr(ERROR_NO_SESSION));
    };
    let mut choices = acp::config_options(&result["configOptions"]);
    if choices.is_empty()
        && let Some(modes) = acp::session_modes(&result["modes"])
    {
        choices.push(modes);
    }
    apply_memory(conn, session, &memory, &provider_id, &mut choices);
    {
        let mut state = ctx.lock();
        if state.generation != generation {
            return Ok(());
        }
        if state.conversation_shown() {
            let text = ctx.tr(NOTICE_RECONNECTED);
            notice(&mut state, text, "warning");
        }
        state.session = Some(session.to_owned());
        state.session_title = None;
        state.choices = choices;
        state.phase = Phase::Ready;
    }
    history::note_session(ctx, session);
    page::touch(ctx, &Dirty::ALL);
    send_next(ctx);
    Ok(())
}

/// Sets the values the user chose earlier for this provider.
pub fn apply_memory(
    conn: &Connection,
    session: &str,
    memory: &Memory,
    provider_id: &str,
    choices: &mut Vec<Choice>,
) {
    let ids: Vec<String> = choices.iter().map(|choice| choice.id.clone()).collect();
    for id in ids {
        let Some(wanted) = memory.choice(provider_id, &id) else {
            continue;
        };
        let Some(at) = choices.iter().position(|choice| choice.id == id) else {
            continue;
        };
        let choice = &choices[at];
        if choice.current == wanted || !choice.values.iter().any(|(value, _)| value == wanted) {
            continue;
        }
        match set_value(conn, session, choice, wanted) {
            Ok(Some(all)) => *choices = all,
            Ok(None) => wanted.clone_into(&mut choices[at].current),
            Err(_) => {}
        }
    }
}

/// Sets a value. The result is the new list of options, or `None` when the value was set
/// with `session/set_mode` or the agent did not send the list.
fn set_value(
    conn: &Connection,
    session: &str,
    choice: &Choice,
    value: &str,
) -> Result<Option<Vec<Choice>>, AcpError> {
    if choice.legacy_mode {
        conn.request(
            "session/set_mode",
            json!({"sessionId": session, "modeId": value}),
        )?;
        return Ok(None);
    }
    let result = conn.request(
        "session/set_config_option",
        json!({"sessionId": session, "configId": choice.id, "value": value}),
    )?;
    let all = acp::config_options(&result["configOptions"]);
    Ok((!all.is_empty()).then_some(all))
}

/// Stops the agent and forgets its session. The conversation stays.
pub fn dispose(ctx: &Ctx) {
    let (connection, waiting, released, auth) = {
        let mut state = ctx.lock();
        state.generation += 1;
        state.session = None;
        state.auth.clear();
        state.choices.clear();
        state.commands.clear();
        state.launch = None;
        state.prompting = false;
        state.quiet = false;
        state.send_now = None;
        state.phase = Phase::Idle;
        let auth = state.auth_run.take().and_then(|run| run.terminal);
        (
            state.connection.take(),
            state.take_waiting(),
            state.retire_terminals(),
            auth,
        )
    };
    answer_cancelled(waiting);
    terminals::release_all(ctx, released.into_iter().chain(auth).collect());
    if let Some(connection) = connection {
        connection.stop();
    }
}

/// Switches between the picker and the chat. The search box of the picker takes the focus.
pub fn toggle_picker(ctx: &Ctx) {
    let picking = {
        let mut state = ctx.lock();
        state.picking = !state.picking;
        state.history_open = false;
        state.filter.clear();
        state.picker_at = 0;
        state.picking
    };
    page::render(ctx);
    if picking {
        let _ = winc::focus_input(&ctx.host, &Cancel::default(), page::FILTER);
    }
}

/// Closes the picker or the history and shows the chat.
pub fn close_view(ctx: &Ctx) {
    {
        let mut state = ctx.lock();
        state.picking = false;
        state.history_open = false;
        state.history_detail = None;
    }
    page::render(ctx);
}

/// Closes the picker and switches to the agent `id`.
pub fn pick_agent(ctx: &Ctx, id: &str) {
    let known = {
        let mut state = ctx.lock();
        let known = state.agents.iter().any(|agent| agent.id == id);
        if known {
            state.picking = false;
            state.history_open = false;
            state.filter.clear();
            state.picker_at = 0;
        }
        known
    };
    if known {
        select_provider(ctx, id);
        page::render(ctx);
        connect(ctx);
    }
}

/// Switches to the agent `id`.
fn select_provider(ctx: &Ctx, id: &str) {
    if ctx.lock().provider == id {
        return;
    }
    dispose(ctx);
    let memory = {
        let mut state = ctx.lock();
        state.provider = id.to_owned();
        state.editing_custom = false;
        state.memory.provider = Some(id.to_owned());
        let waiting = state.reset_chat();
        answer_cancelled(waiting);
        state.memory.clone()
    };
    memory.save();
}

/// Shows the setup view of the custom agent with the stored command and arguments.
pub fn edit_custom(ctx: &Ctx) {
    {
        let mut state = ctx.lock();
        if !matches!(state.phase, Phase::Idle | Phase::Failed(_) | Phase::Ready) {
            return;
        }
        state.custom_draft = (
            state.memory.custom_command.clone(),
            state.memory.custom_args.clone(),
        );
        state.editing_custom = true;
        state.picking = false;
    }
    page::render(ctx);
}

/// Leaves the setup view of the custom agent and keeps the stored command.
pub fn cancel_custom(ctx: &Ctx) {
    ctx.lock().editing_custom = false;
    page::touch(ctx, &[Dirty::Chat]);
}

/// Stores the command and arguments typed in the setup view of the custom agent and connects.
/// A running agent ends first. Nothing happens while the command is empty.
pub fn save_custom(ctx: &Ctx) {
    let memory = {
        let mut state = ctx.lock();
        let command = state.custom_draft.0.trim().to_owned();
        if command.is_empty()
            || !matches!(state.phase, Phase::Idle | Phase::Failed(_) | Phase::Ready)
        {
            return;
        }
        state.memory.custom_command = command;
        state.memory.custom_args = state.custom_draft.1.clone();
        state.editing_custom = false;
        state.memory.clone()
    };
    memory.save();
    if ctx.lock().phase == Phase::Ready {
        dispose(ctx);
    }
    connect(ctx);
}

/// Stops the agent and starts it again.
pub fn restart(ctx: &Ctx) {
    dispose(ctx);
    connect(ctx);
}

/// Gives up on the connection in progress.
pub fn cancel_connect(ctx: &Ctx) {
    dispose(ctx);
    page::touch(ctx, &Dirty::ALL);
}

/// Starts a new conversation in a new session.
pub fn new_chat(ctx: &Ctx) {
    let was_overlay;
    let (restart, cancel, waiting, released) = {
        let mut state = ctx.lock();
        let conn = state.connection.clone();
        let cancel = conn
            .clone()
            .zip(state.session.clone())
            .filter(|_| state.prompting);
        let released = state.retire_terminals();
        let waiting = state.reset_chat();
        was_overlay = page::overlay(&state);
        state.history_open = false;
        state.picking = false;
        let restart = conn.filter(|_| state.phase == Phase::Ready);
        if restart.is_some() {
            state.session = None;
            state.choices.clear();
            state.commands.clear();
            state.phase = Phase::Working(ctx.tr(STEP_SESSION));
        }
        (
            restart.map(|conn| (conn, state.generation)),
            cancel,
            waiting,
            released,
        )
    };
    answer_cancelled(waiting);
    terminals::release_all(ctx, released);
    if let Some((conn, session)) = cancel {
        conn.notify("session/cancel", json!({"sessionId": session}));
    }
    page::touch(ctx, &Dirty::ALL);
    if was_overlay {
        page::render(ctx);
    }
    if let Some((conn, generation)) = restart {
        let ctx = ctx.clone();
        thread::spawn(move || {
            if let Err(message) = open_session(&ctx, generation, &conn) {
                fail(&ctx, generation, message);
            }
        });
    }
}

/// Signs in with the method `at` of the agent, which signs in itself.
pub fn authenticate(ctx: &Ctx, at: usize) {
    let (conn, generation, method) = {
        let mut state = ctx.lock();
        let (Phase::NeedAuth, None, Some(conn), Some(method)) = (
            &state.phase,
            &state.auth_run,
            state.connection.clone(),
            state.auth.get(at).cloned(),
        ) else {
            return;
        };
        state.phase = Phase::Working(ctx.format(STEP_SIGN_IN, &[("name", &method.name)]));
        (conn, state.generation, method)
    };
    page::touch(ctx, &Dirty::ALL);
    let ctx = ctx.clone();
    thread::spawn(
        move || match conn.request("authenticate", json!({"methodId": method.id})) {
            Ok(_) => {
                set_working(&ctx, generation, ctx.tr(STEP_SESSION));
                if let Err(message) = open_session(&ctx, generation, &conn) {
                    fail(&ctx, generation, message);
                }
            }
            Err(error) => {
                let message = describe(&ctx, &conn, &error);
                let mut state = ctx.lock();
                if state.generation != generation {
                    return;
                }
                state.phase = Phase::NeedAuth;
                let text = ctx.format(ERROR_SIGN_IN, &[("message", &message)]);
                notice(&mut state, text, "error");
                drop(state);
                page::touch(&ctx, &Dirty::ALL);
            }
        },
    );
}

/// Runs the sign in command of the method `at` in a Winc terminal. When the command ends, the
/// agent is started again.
pub fn run_auth_terminal(ctx: &Ctx, at: usize) {
    let (generation, argv, env, workspace, title) = {
        let mut state = ctx.lock();
        let method = state.auth.get(at);
        let (Phase::NeedAuth, None, Some(launch), Some((AuthKind::Terminal { args, env }, name))) = (
            &state.phase,
            &state.auth_run,
            &state.launch,
            method.map(|method| (&method.kind, &method.name)),
        ) else {
            return;
        };
        let argv: Vec<String> = std::iter::once(&launch.program)
            .chain(&launch.args)
            .chain(args)
            .cloned()
            .collect();
        let env = env.clone();
        let title = name.clone();
        let workspace = state
            .workspace
            .clone()
            .unwrap_or_else(|| Workspace::local(""));
        state.auth_run = Some(AuthRun { terminal: None });
        (state.generation, argv, env, workspace, title)
    };
    page::touch(ctx, &[Dirty::Status]);
    let env: Vec<(String, String)> = env
        .into_iter()
        .filter(|(name, _)| {
            !["PATH", "HOME"]
                .iter()
                .any(|known| known.eq_ignore_ascii_case(name))
        })
        .collect();
    // Winc opens terminals in a local folder only, so a sign-in on an SSH host runs through `ssh`.
    let (argv, cwd, env) = match &workspace.host {
        Some(host) => (
            remote::words_argv(host, &workspace.path, &argv, &env),
            remote::local_dir(),
            Vec::new(),
        ),
        None => (argv, workspace.path.clone(), env),
    };
    let launch = winc::Launch {
        argv: &argv,
        cwd: &cwd,
        env: &env,
        title: &title,
        show: true,
    };
    let cancel = Cancel::default();
    let id = match winc::open_terminal(&ctx.host, &cancel, &launch) {
        Ok(id) => id,
        Err(error) => {
            if current(ctx, generation) {
                ctx.lock().auth_run = None;
                terminals::report(ctx, &error);
                page::touch(ctx, &[Dirty::Status]);
            }
            return;
        }
    };
    let kept = {
        let mut state = ctx.lock();
        let kept = state.generation == generation;
        if kept {
            state.auth_run = Some(AuthRun { terminal: Some(id) });
        }
        kept
    };
    if !kept {
        let _ = winc::release_terminal(&ctx.host, &cancel, id);
        return;
    }
    let ended = winc::wait_terminal(&ctx.host, &cancel, id);
    let _ = winc::release_terminal(&ctx.host, &cancel, id);
    if !current(ctx, generation) {
        return;
    }
    ctx.lock().auth_run = None;
    match ended {
        Ok(_) => restart(ctx),
        Err(error) => {
            let text = ctx.format(ERROR_REQUEST, &[("message", &error.message)]);
            notice(&mut ctx.lock(), text, "error");
            page::touch(ctx, &Dirty::ALL);
        }
    }
}

/// Changes the value of the `at`th session option to its `value_at`th value.
pub fn set_choice(ctx: &Ctx, at: usize, value_at: usize) {
    let (conn, session, choice, provider_id, generation) = {
        let state = ctx.lock();
        let (Some(conn), Some(session), Some(choice)) = (
            state.connection.clone(),
            state.session.clone(),
            state.choices.get(at).cloned(),
        ) else {
            return;
        };
        (
            conn,
            session,
            choice,
            state.provider.clone(),
            state.generation,
        )
    };
    let Some((value, _)) = choice.values.get(value_at).cloned() else {
        return;
    };
    if let Some(known) = ctx.lock().choices.iter_mut().find(|c| c.id == choice.id) {
        known.current.clone_from(&value);
    }
    page::touch(ctx, &[Dirty::Actions]);
    thread::spawn({
        let ctx = ctx.clone();
        move || {
            let result = set_value(&conn, &session, &choice, &value);
            let memory = {
                let mut state = ctx.lock();
                if state.generation != generation {
                    return;
                }
                match result {
                    Ok(all) => {
                        match all {
                            Some(all) => state.choices = all,
                            None => {
                                if let Some(known) =
                                    state.choices.iter_mut().find(|c| c.id == choice.id)
                                {
                                    known.current.clone_from(&value);
                                }
                            }
                        }
                        state.memory.remember(&provider_id, &choice.id, &value);
                        Some(state.memory.clone())
                    }
                    Err(error) => {
                        if let Some(known) = state
                            .choices
                            .iter_mut()
                            .find(|c| c.id == choice.id && c.current == value)
                        {
                            known.current.clone_from(&choice.current);
                        }
                        let text = ctx.format(
                            ERROR_OPTION,
                            &[("name", &choice.name), ("message", &error.message)],
                        );
                        notice(&mut state, text, "error");
                        None
                    }
                }
            };
            if let Some(memory) = memory {
                memory.save();
            }
            page::touch(&ctx, &[Dirty::Actions, Dirty::Chat]);
        }
    });
}

fn context_block(ctx: &Ctx, cancel: &Cancel, workspace: &str) -> String {
    let editor = winc::get_editor(&ctx.host, cancel).ok().flatten();
    let mut lines = vec!["<context>".to_owned(), format!("Workspace: {workspace}")];
    match editor.as_ref().and_then(|e| e.path.as_deref()) {
        Some(path) => lines.push(format!("Active file: {path}")),
        None => lines.push("Active file: none".to_owned()),
    }
    if let Some((start, end)) = editor.and_then(|e| e.selection).filter(|(a, b)| a != b) {
        lines.push(format!(
            "Selection: {}:{} to {}:{}",
            start.line, start.column, end.line, end.column
        ));
    }
    lines.push("</context>".to_owned());
    lines.join("\n")
}

/// A turn that has been recorded in the state and is about to be sent to the agent.
struct Turn {
    conn: Arc<Connection>,
    session: String,
    generation: u64,
    number: u64,
    workspace: String,
    text: String,
    images: Vec<Attachment>,
    /// The code the user added to the message.
    items: Vec<ContextItem>,
    /// Whether the agent takes resources with their text in a prompt.
    embedded: bool,
}

/// A message that is not sent yet: its text, images and code.
type Draft = (String, Vec<Attachment>, Vec<ContextItem>);

/// Records the start of a turn with the message `draft`. It is handed back when no session is
/// open.
fn begin(state: &mut State, draft: Draft) -> Result<Turn, Draft> {
    let (Some(conn), Some(session)) = (state.connection.clone(), state.session.clone()) else {
        return Err(draft);
    };
    let (text, images, context) = draft;
    state.prompting = true;
    state.paused = false;
    state.turn += 1;
    state.turn_tools = state.tools.len();
    state.quiet = true;
    state.dots = 0;
    state.last_activity = Instant::now();
    let title = history::title_of(&text);
    if state.session_title.is_none() && !title.is_empty() {
        state.session_title = Some(title);
    }
    if !text.is_empty() || !images.is_empty() || !context.is_empty() {
        state.items.push(Item::User(text.clone()));
    }
    if !context.is_empty() {
        let labels = context.iter().map(ContextItem::label).collect();
        state.items.push(Item::Context(labels));
    }
    for image in &images {
        let pic = image.pic.clone();
        state.items.push(Item::Image { pic, user: true });
    }
    Ok(Turn {
        conn,
        session,
        generation: state.generation,
        number: state.turn,
        workspace: state
            .workspace
            .as_ref()
            .map(|workspace| match &workspace.host {
                Some(host) => format!("{} on {host}", workspace.path),
                None => workspace.path.clone(),
            })
            .unwrap_or_default(),
        text,
        images,
        items: context,
        embedded: state.caps.embedded_context,
    })
}

/// Sends a recorded turn to the agent and handles the end of it.
fn run_turn(ctx: &Ctx, turn: Turn) {
    page::touch(
        ctx,
        &[Dirty::Chat, Dirty::Actions, Dirty::Status, Dirty::Commands],
    );
    history::note_turn(ctx);
    start_ticker(ctx);
    let Turn {
        conn,
        session,
        generation,
        number,
        workspace,
        text,
        images,
        items,
        embedded,
    } = turn;
    thread::spawn({
        let ctx = ctx.clone();
        move || watch_quiet(&ctx, generation, number)
    });
    let ctx = ctx.clone();
    thread::spawn(move || {
        let context = context_block(&ctx, &Cancel::default(), &workspace);
        let mut prompt = Vec::new();
        if !text.is_empty() {
            prompt.push(json!({"type": "text", "text": text}));
        }
        for image in images {
            let block = json!({"type": "image", "data": image.data, "mimeType": image.mime});
            prompt.push(block);
        }
        prompt.extend(context::blocks(&items, embedded));
        prompt.push(json!({"type": "text", "text": context}));
        let result = conn.request(
            "session/prompt",
            json!({"sessionId": session, "prompt": prompt}),
        );
        finish_turn(&ctx, generation, &session, &conn, result);
    });
}

/// Marks the running turn as quiet once the agent has sent nothing for a while and no tool call
/// is running or waiting for the user. It ends with the turn.
fn watch_quiet(ctx: &Ctx, generation: u64, turn: u64) {
    loop {
        thread::sleep(QUIET_POLL);
        let changed = {
            let mut state = ctx.lock();
            if state.generation != generation || state.turn != turn || !state.prompting {
                return;
            }
            let quiet = !state.quiet
                && state.last_activity.elapsed() >= QUIET_AFTER
                && !state.tool_active();
            if quiet {
                state.quiet = true;
                state.dots = 0;
            }
            quiet
        };
        if changed {
            page::touch(ctx, &[Dirty::Chat]);
            start_ticker(ctx);
        }
    }
}

/// Starts the timer that redraws the line with moving dots every [`TICK`], unless it already
/// runs. That line is the working line or the title of a streaming thought. The timer ends when
/// no such line is shown, the turn has ended or the page is closed.
fn start_ticker(ctx: &Ctx) {
    {
        let mut state = ctx.lock();
        if std::mem::replace(&mut state.ticker, true) {
            return;
        }
    }
    let ctx = ctx.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(TICK);
            let line = {
                let mut state = ctx.lock();
                if !page::animating(&state) {
                    state.ticker = false;
                    return;
                }
                state.dots = (state.dots + 1) % 4;
                page::tick_node(&ctx, &state)
            };
            if let Some((id, node)) = line {
                winc::update(&ctx.host, &id, node);
            }
        }
    });
}

/// Starts the timer again when a line with moving dots is shown without one, as after the page
/// has been drawn again.
pub fn resume_ticker(ctx: &Ctx) {
    let due = {
        let state = ctx.lock();
        page::animating(&state) && !state.ticker
    };
    if due {
        start_ticker(ctx);
    }
}

/// Handles `winc/connectionChanged` for the SSH host of the folder. A lost or stalled
/// connection ends the agent and shows an error.
pub fn link_changed(ctx: &Ctx, host: &str, link: &str) {
    let lost = matches!(link, "lost" | "stalled");
    let running = {
        let mut state = ctx.lock();
        if state.workspace.as_ref().and_then(|w| w.host.as_deref()) != Some(host) {
            return;
        }
        state.link_lost = lost;
        lost && state.phase != Phase::Idle
    };
    if running {
        dispose(ctx);
        ctx.lock().phase = Phase::Failed(ctx.format(ERROR_CONNECTION, &[("host", host)]));
        page::touch(ctx, &Dirty::ALL);
    }
}

/// Sends `text` as the next message of the conversation. While the agent works, the message
/// waits in the queue. When the agent is not running, it is started and the message is sent as
/// soon as it is ready.
pub fn send(ctx: &Ctx, text: &str) {
    let text = text.trim().to_owned();
    let (turn, start) = {
        let mut state = ctx.lock();
        if !page::composer_open(&state) {
            return;
        }
        if text.is_empty() && state.attachments.is_empty() && state.context.is_empty() {
            return;
        }
        state.input.clear();
        let images = std::mem::take(&mut state.attachments);
        let context = std::mem::take(&mut state.context);
        let idle = matches!(state.phase, Phase::Idle | Phase::Failed(_));
        let turn = if state.phase == Phase::Ready && !state.prompting {
            match begin(&mut state, (text, images, context)) {
                Ok(turn) => Some(turn),
                Err((text, images, context)) => {
                    state.enqueue(text, images, context);
                    None
                }
            }
        } else {
            state.enqueue(text, images, context);
            None
        };
        (turn, idle)
    };
    winc::set_input(&ctx.host, page::INPUT, "");
    match turn {
        Some(turn) => run_turn(ctx, turn),
        None => {
            page::touch(ctx, &[Dirty::Chat, Dirty::Commands, Dirty::Attachments]);
            if start {
                connect(ctx);
            }
        }
    }
}

/// Sends the next queued message when the agent is ready and idle.
fn send_next(ctx: &Ctx) {
    let turn = {
        let mut state = ctx.lock();
        if state.phase != Phase::Ready || state.prompting {
            return;
        }
        let Some(queued) = state.next_queued() else {
            return;
        };
        match begin(&mut state, (queued.text, queued.images, queued.context)) {
            Ok(turn) => turn,
            Err((text, images, context)) => {
                state.enqueue(text, images, context);
                return;
            }
        }
    };
    run_turn(ctx, turn);
}

/// Sends the queued message `id` first. A running turn is cancelled and the message goes out
/// once that turn has ended.
pub fn send_now(ctx: &Ctx, id: u64) {
    let running = {
        let mut state = ctx.lock();
        if state.phase != Phase::Ready || !state.queue.iter().any(|queued| queued.id == id) {
            return;
        }
        state.send_now = Some(id);
        state.prompting
    };
    if running {
        cancel_turn(ctx);
    } else {
        send_next(ctx);
    }
}

/// Removes the queued message `id`.
pub fn unqueue(ctx: &Ctx, id: u64) {
    {
        let mut state = ctx.lock();
        state.queue.retain(|queued| queued.id != id);
        if state.send_now == Some(id) {
            state.send_now = None;
        }
    }
    page::touch(ctx, &[Dirty::Chat]);
}

fn finish_turn(
    ctx: &Ctx,
    generation: u64,
    session: &str,
    conn: &Connection,
    result: Result<Value, AcpError>,
) {
    let next = {
        let mut state = ctx.lock();
        if state.generation != generation || state.session.as_deref() != Some(session) {
            return;
        }
        state.prompting = false;
        state.quiet = false;
        let mut next = false;
        match result {
            Ok(reply) => {
                let stop = reply["stopReason"].as_str();
                let key = match stop {
                    Some("refusal") => Some((NOTICE_REFUSAL, "warning")),
                    Some("max_tokens") => Some((NOTICE_MAX_TOKENS, "warning")),
                    Some("max_turn_requests") => Some((NOTICE_MAX_REQUESTS, "warning")),
                    Some("cancelled") => Some((NOTICE_STOPPED, "warning")),
                    _ => None,
                };
                if let Some((key, tone)) = key {
                    let text = ctx.tr(key);
                    notice(&mut state, text, tone);
                }
                next = stop != Some("cancelled") || state.send_now.is_some();
            }
            Err(error) if error.code == AUTH_REQUIRED && !state.auth.is_empty() => {
                state.phase = Phase::NeedAuth;
            }
            Err(error) if error.code == acp::CLOSED => {}
            Err(error) => {
                let message = describe(ctx, conn, &error);
                let text = ctx.format(ERROR_REQUEST, &[("message", &message)]);
                notice(&mut state, text, "error");
            }
        }
        if !next {
            state.send_now = None;
        }
        next
    };
    page::touch(ctx, &Dirty::ALL);
    review::refresh(ctx);
    if next {
        send_next(ctx);
    }
}

/// Cancels the running turn.
fn cancel_turn(ctx: &Ctx) {
    let (conn, session, waiting) = {
        let mut state = ctx.lock();
        if !state.prompting {
            return;
        }
        state.cancel_unfinished_tools();
        (
            state.connection.clone(),
            state.session.clone(),
            state.take_waiting(),
        )
    };
    answer_cancelled(waiting);
    if let (Some(conn), Some(session)) = (conn, session) {
        conn.notify("session/cancel", json!({"sessionId": session}));
    }
    page::touch(ctx, &[Dirty::Chat]);
}

/// Ends the running turn without sending a queued message.
pub fn stop(ctx: &Ctx) {
    {
        let mut state = ctx.lock();
        state.send_now = None;
        state.paused = state.prompting && !state.queue.is_empty();
    }
    cancel_turn(ctx);
}

/// Handles a message of the agent. `conn` is checked against the current connection.
fn incoming(ctx: &Ctx, generation: u64, conn: &Arc<Connection>, message: Incoming) {
    match message {
        Incoming::Closed => closed(ctx, generation, conn),
        Incoming::Notification { method, params } => {
            if method == "session/update" {
                update(ctx, generation, &params);
            }
        }
        Incoming::Request { id, method, params } => {
            if !current(ctx, generation) {
                conn.respond(&id, Err(AcpError::new(acp::INTERNAL, "The session ended.")));
                return;
            }
            let (ctx, conn) = (ctx.clone(), conn.clone());
            thread::spawn(move || {
                let result = match method.as_str() {
                    "session/request_permission" => permission(&ctx, &params),
                    "fs/read_text_file" => files::read(&ctx, &params),
                    "fs/write_text_file" => files::write(&ctx, &params),
                    "terminal/create" => terminals::create(&ctx, &params),
                    "terminal/output" => terminals::output(&ctx, &params),
                    "terminal/wait_for_exit" => terminals::wait(&ctx, &params),
                    "terminal/kill" => terminals::kill(&ctx, &params),
                    "terminal/release" => terminals::release(&ctx, &params),
                    _ => Err(AcpError::new(METHOD_NOT_FOUND, "Method not found.")),
                };
                conn.respond(&id, result);
                if method == "fs/write_text_file" {
                    review::refresh(&ctx);
                }
            });
        }
    }
}

fn closed(ctx: &Ctx, generation: u64, conn: &Arc<Connection>) {
    let released;
    let waiting = {
        let mut state = ctx.lock();
        let ours = state.generation == generation
            && state
                .connection
                .as_ref()
                .is_some_and(|known| Arc::ptr_eq(known, conn));
        if !ours {
            return;
        }
        state.connection = None;
        state.session = None;
        state.prompting = false;
        state.quiet = false;
        state.send_now = None;
        released = state.retire_terminals();
        if !conn.was_stopped() {
            state.phase = Phase::Failed(describe(
                ctx,
                conn,
                &AcpError::new(acp::CLOSED, String::new()),
            ));
        }
        state.take_waiting()
    };
    answer_cancelled(waiting);
    terminals::release_all(ctx, released);
    page::touch(ctx, &Dirty::ALL);
}

fn update(ctx: &Ctx, generation: u64, params: &Value) {
    let mut dirty = Vec::new();
    let mut shown = Vec::new();
    let mut thinking = false;
    {
        let mut state = ctx.lock();
        if state.generation != generation {
            return;
        }
        let update = acp::update(&params["update"]);
        let current = state.session.as_deref() == params["sessionId"].as_str();
        // The commands may arrive before the reply that opens the session has been handled.
        let opening = state.session.is_none() && matches!(state.phase, Phase::Working(_));
        if !current && !(opening && matches!(update, acp::Update::Commands(_))) {
            return;
        }
        if matches!(
            update,
            acp::Update::Message { .. }
                | acp::Update::Image(_)
                | acp::Update::Thought { .. }
                | acp::Update::Tool(_)
        ) {
            state.last_activity = Instant::now();
            if std::mem::take(&mut state.quiet) {
                dirty.push(Dirty::Chat);
            }
        }
        match update {
            acp::Update::Message { id, text } => {
                let (at, created) = state.add_message(id, &text, false);
                dirty.push(if created {
                    Dirty::Chat
                } else {
                    Dirty::Text(at)
                });
            }
            acp::Update::Image(image) => {
                state.add_image(image, false);
                dirty.push(Dirty::Chat);
            }
            acp::Update::UserImage(image) => {
                if state.replaying {
                    state.add_image(image, true);
                    dirty.push(Dirty::Chat);
                }
            }
            acp::Update::UserMessage { id, text } => {
                if state.replaying {
                    state.add_user_chunk(id, &text);
                    dirty.push(Dirty::Chat);
                }
            }
            acp::Update::Thought { id, text } => {
                thinking = state.prompting;
                let (at, created) = state.add_message(id, &text, true);
                dirty.push(if created {
                    Dirty::Chat
                } else {
                    Dirty::Text(at)
                });
            }
            acp::Update::Tool(report) => {
                // Only a finished call changes files. Permission requests are previews, and a
                // replayed session shows the diffs it once reported but changes nothing now.
                let (at, created) = state.report_tool(report);
                if !state.replaying
                    && state.tools[at].status == "completed"
                    && !state.tools[at].recorded
                {
                    state.tools[at].recorded = true;
                    let diffs: Vec<_> = state.tools[at]
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            acp::Content::Diff { path, old, new } => {
                                Some((path.clone(), old.clone(), new.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    for (path, old, new) in diffs {
                        if state.record_diff(&path, old.as_deref(), &new) {
                            dirty.push(Dirty::Review);
                        }
                    }
                }
                shown.extend(
                    state.tools[at]
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            acp::Content::Terminal(id) => Some(id.clone()),
                            _ => None,
                        }),
                );
                dirty.push(if created {
                    Dirty::Chat
                } else {
                    Dirty::Tool(at)
                });
            }
            acp::Update::Plan(entries) => {
                match state.items.iter_mut().find_map(|item| match item {
                    Item::Plan(shown) => Some(shown),
                    _ => None,
                }) {
                    Some(shown) => *shown = entries,
                    None => state.items.push(Item::Plan(entries)),
                }
                dirty.push(Dirty::Plan);
            }
            acp::Update::Options(choices) => {
                if !choices.is_empty() {
                    state.choices = choices;
                    dirty.push(Dirty::Actions);
                }
            }
            acp::Update::Commands(commands) => {
                state.commands = commands;
                dirty.extend([Dirty::Commands, Dirty::Status]);
            }
            acp::Update::Mode(mode) => {
                if let Some(choice) = state.choices.iter_mut().find(|c| c.legacy_mode) {
                    choice.current = mode;
                    dirty.push(Dirty::Actions);
                }
            }
            acp::Update::Ignored => {}
        }
    }
    page::touch(ctx, &dirty);
    if thinking {
        start_ticker(ctx);
    }
    for id in shown {
        terminals::refresh_tail(ctx, &id, false);
    }
}

/// `session/request_permission`: the options appear on the tool call and the reply waits for
/// the user.
fn permission(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    let Some((report, options)) = acp::permission_request(params) else {
        return Err(AcpError::new(
            acp::INVALID_PARAMS,
            "A permission request needs a tool call and options.",
        ));
    };
    let (answer, choice) = channel();
    let dirty = {
        let mut state = ctx.lock();
        if state.session.as_deref() != params["sessionId"].as_str() {
            return Err(AcpError::new(acp::INVALID_PARAMS, "Unknown session."));
        }
        let (at, created) = state.report_tool(report);
        state.tools[at].prompt = Some(Prompt { options, answer });
        state.last_activity = Instant::now();
        if created || std::mem::take(&mut state.quiet) {
            Dirty::Chat
        } else {
            Dirty::Tool(at)
        }
    };
    page::touch(ctx, &[dirty, Dirty::Status]);
    let outcome = match choice.recv() {
        Ok(Some(id)) => json!({"outcome": "selected", "optionId": id}),
        _ => json!({"outcome": "cancelled"}),
    };
    Ok(json!({"outcome": outcome}))
}

/// Ends the agent when the plugin ends.
pub fn shutdown(state: &Mutex<State>) {
    let connection = state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .connection
        .take();
    if let Some(connection) = connection {
        connection.stop();
    }
}
