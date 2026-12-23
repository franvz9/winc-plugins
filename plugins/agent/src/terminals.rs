//! The terminals of the agent: the `terminal/*` requests on top of Winc terminals, and the tail
//! of their output that the tool calls show.

use std::thread;

use serde_json::{Value, json};
use winc_plugin::Cancel;

use crate::acp::{AcpError, INTERNAL, INVALID_PARAMS};
use crate::files::session_matches;
use crate::page;
use crate::state::{Ctx, Dirty, Item, State, Term, Workspace};
use crate::text::*;
use crate::winc::{self, Failure, Launch};

/// The most bytes of output that Winc returns, and so the largest output limit.
const MAX_OUTPUT: usize = 1 << 20;
/// The bytes of output kept for a tool call.
const TAIL_BYTES: usize = 4000;
const MAX_TITLE: usize = 80;

/// What a `terminal/create` request asks for.
#[derive(Debug, PartialEq, Eq)]
struct Create {
    argv: Vec<String>,
    command: String,
    /// The command and arguments as words of a POSIX shell, for a program on an SSH host.
    posix: String,
    cwd: Option<String>,
    env: Vec<(String, String)>,
    limit: Option<usize>,
}

fn quote(word: &str, posix: bool) -> String {
    format!(
        "'{}'",
        word.replace(
            '\'',
            if cfg!(windows) && !posix {
                "''"
            } else {
                "'\\''"
            }
        )
    )
}

/// The command line of the request as one text.
fn command_text(command: &str, args: &[String], posix: bool) -> String {
    let mut text = command.to_owned();
    for arg in args {
        text.push(' ');
        text.push_str(&quote(arg, posix));
    }
    text
}

/// The program that runs a command line of the agent. Agents hand over whole shell command lines
/// as the command, so a shell runs it.
fn shell_argv(script: String) -> Vec<String> {
    let shell: &[&str] = if cfg!(windows) {
        &["powershell", "-NoProfile", "-Command"]
    } else {
        &["sh", "-c"]
    };
    shell
        .iter()
        .map(|word| (*word).to_owned())
        .chain([script])
        .collect()
}

fn create_request(params: &Value) -> Result<Create, AcpError> {
    let command = params["command"].as_str().unwrap_or_default().trim();
    if command.is_empty() {
        return Err(AcpError::new(INVALID_PARAMS, "command must not be empty."));
    }
    let args: Vec<String> = params["args"]
        .as_array()
        .map(|args| {
            args.iter()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let env = params["env"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item["name"].as_str()?;
                    let reserved = ["PATH", "HOME"]
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(name));
                    (!reserved).then(|| {
                        (
                            name.to_owned(),
                            item["value"].as_str().unwrap_or_default().to_owned(),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let text = command_text(command, &args, false);
    Ok(Create {
        argv: shell_argv(text.clone()),
        posix: command_text(command, &args, true),
        command: text,
        cwd: params["cwd"].as_str().map(str::to_owned),
        env,
        limit: params["outputByteLimit"]
            .as_u64()
            .map(|limit| usize::try_from(limit).unwrap_or(MAX_OUTPUT).min(MAX_OUTPUT)),
    })
}

fn winc_error(error: Failure) -> AcpError {
    AcpError::new(INTERNAL, error.message)
}

fn clip_title(text: &str) -> String {
    text.chars().take(MAX_TITLE).collect()
}

/// Tells the user that Winc could not open a terminal.
pub fn report(ctx: &Ctx, error: &Failure) {
    let text = ctx.format(ERROR_TERMINAL, &[("message", &error.message)]);
    ctx.lock().items.push(Item::Notice {
        text,
        tone: "error",
    });
    page::touch(ctx, &[Dirty::Chat]);
}

/// `terminal/create`.
pub fn create(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    if !session_matches(ctx, params) {
        return Err(AcpError::new(INVALID_PARAMS, "Unknown session."));
    }
    let request = create_request(params)?;
    let workspace = ctx
        .lock()
        .workspace
        .clone()
        .unwrap_or_else(|| Workspace::local(""));
    let cwd = request
        .cwd
        .clone()
        .unwrap_or_else(|| workspace.path.clone());
    if !workspace.contains(&cwd) {
        return Err(AcpError::new(
            INVALID_PARAMS,
            format!("{cwd} is not an absolute path inside the workspace folder."),
        ));
    }
    // Winc opens terminals in a local folder only, so a command for an SSH host runs through
    // `ssh` in a terminal that starts in the plugin folder.
    let (argv, cwd, env) = match &workspace.host {
        Some(host) => (
            crate::remote::terminal_argv(host, &cwd, &request.posix, &request.env),
            crate::remote::local_dir(),
            Vec::new(),
        ),
        None => (request.argv.clone(), cwd, request.env.clone()),
    };
    let launch = Launch {
        argv: &argv,
        cwd: &cwd,
        env: &env,
        title: &clip_title(&request.command),
        show: false,
    };
    let winc_id = match winc::open_terminal(&ctx.host, &Cancel::default(), &launch) {
        Ok(id) => id,
        Err(error) => {
            report(ctx, &error);
            return Err(winc_error(error));
        }
    };
    let id = {
        let mut state = ctx.lock();
        state.next_id += 1;
        let id = format!("term-{}", state.next_id);
        state.terminals.push(Term {
            id: id.clone(),
            winc: Some(winc_id),
            command: request.command,
            limit: request.limit,
            tail: String::new(),
            reads: 0,
            applied: 0,
        });
        id
    };
    refresh_tail(ctx, &id, true);
    Ok(json!({"terminalId": id}))
}

fn lookup(ctx: &Ctx, params: &Value) -> Result<(u64, Option<usize>), AcpError> {
    if !session_matches(ctx, params) {
        return Err(AcpError::new(INVALID_PARAMS, "Unknown session."));
    }
    let id = params["terminalId"].as_str().unwrap_or_default();
    let state = ctx.lock();
    state
        .terminals
        .iter()
        .find(|term| term.id == id)
        .and_then(|term| Some((term.winc?, term.limit)))
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "Unknown terminal."))
}

/// The last `max` bytes of `text`, cut at a character.
fn end_of(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// `terminal/output`.
pub fn output(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    let (winc_id, limit) = lookup(ctx, params)?;
    let snapshot =
        winc::terminal_output(&ctx.host, &Cancel::default(), winc_id, limit).map_err(winc_error)?;
    let id = params["terminalId"].as_str().unwrap_or_default();
    store(ctx, id, end_of(&snapshot.output, TAIL_BYTES), None);
    let mut reply = json!({"output": snapshot.output, "truncated": snapshot.truncated});
    if let Some(code) = snapshot.exit {
        reply["exitStatus"] = json!({"exitCode": code, "signal": null});
    }
    Ok(reply)
}

/// `terminal/wait_for_exit`.
pub fn wait(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    let (winc_id, _) = lookup(ctx, params)?;
    let code = winc::wait_terminal(&ctx.host, &Cancel::default(), winc_id).map_err(winc_error)?;
    Ok(json!({"exitCode": code, "signal": null}))
}

/// `terminal/kill`.
pub fn kill(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    let (winc_id, _) = lookup(ctx, params)?;
    winc::kill_terminal(&ctx.host, &Cancel::default(), winc_id).map_err(winc_error)?;
    Ok(json!({}))
}

/// `terminal/release`. The tool calls keep showing the last output.
pub fn release(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    let (winc_id, _) = lookup(ctx, params)?;
    let id = params["terminalId"].as_str().unwrap_or_default();
    if let Ok(snapshot) =
        winc::terminal_output(&ctx.host, &Cancel::default(), winc_id, Some(TAIL_BYTES))
    {
        store(ctx, id, &snapshot.output, None);
    }
    winc::release_terminal(&ctx.host, &Cancel::default(), winc_id).map_err(winc_error)?;
    if let Some(term) = ctx.lock().terminals.iter_mut().find(|term| term.id == id) {
        term.winc = None;
    }
    Ok(json!({}))
}

/// Keeps `tail` of the terminal `id` and redraws the tool calls that show it. A read
/// that a newer one overtook, given by its number in `read`, is dropped.
fn store(ctx: &Ctx, id: &str, tail: &str, read: Option<u64>) {
    let dirty = {
        let mut state = ctx.lock();
        let Some(term) = state.terminals.iter_mut().find(|term| term.id == id) else {
            return;
        };
        if let Some(read) = read {
            if read <= term.applied {
                return;
            }
            term.applied = read;
        }
        tail.clone_into(&mut term.tail);
        shown_on(&state, id)
    };
    page::touch(ctx, &dirty);
}

/// The tool calls that show the terminal `id`.
fn shown_on(state: &State, id: &str) -> Vec<Dirty> {
    state
        .tools
        .iter()
        .enumerate()
        .filter(|(_, tool)| {
            tool.content.iter().any(
                |content| matches!(content, crate::acp::Content::Terminal(known) if known == id),
            )
        })
        .map(|(at, _)| Dirty::Tool(at))
        .collect()
}

/// Reads the end of the output of the terminal `id` from Winc, then redraws the tool calls.
/// Unless `force` is set, nothing is read while an earlier read is still running.
pub fn refresh_tail(ctx: &Ctx, id: &str, force: bool) {
    let (winc_id, read) = {
        let mut state = ctx.lock();
        let Some(term) = state.terminals.iter_mut().find(|term| term.id == id) else {
            return;
        };
        let Some(winc_id) = term.winc else {
            return;
        };
        if !force && term.reads > term.applied {
            return;
        }
        term.reads += 1;
        (winc_id, term.reads)
    };
    let (ctx, id) = (ctx.clone(), id.to_owned());
    thread::spawn(move || {
        match winc::terminal_output(&ctx.host, &Cancel::default(), winc_id, Some(TAIL_BYTES)) {
            Ok(snapshot) => store(&ctx, &id, &snapshot.output, Some(read)),
            Err(_) => {
                if let Some(term) = ctx.lock().terminals.iter_mut().find(|term| term.id == id) {
                    term.applied = term.applied.max(read);
                }
            }
        }
    });
}

/// `winc/terminalExited`.
pub fn exited(ctx: &Ctx, winc_id: u64) {
    let id = ctx
        .lock()
        .terminals
        .iter()
        .find(|term| term.winc == Some(winc_id))
        .map(|term| term.id.clone());
    if let Some(id) = id {
        refresh_tail(ctx, &id, true);
    }
}

/// Releases terminals of an agent that is gone. Programs still running end.
pub fn release_all(ctx: &Ctx, ids: Vec<u64>) {
    if ids.is_empty() {
        return;
    }
    let ctx = ctx.clone();
    thread::spawn(move || {
        for id in ids {
            let _ = winc::release_terminal(&ctx.host, &Cancel::default(), id);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_request_maps_to_a_winc_terminal() {
        let request = create_request(&json!({
            "command": "git",
            "args": ["log", "it's"],
            "env": [
                {"name": "PATH", "value": "/x"},
                {"name": "home", "value": "/y"},
                {"name": "CI", "value": "1"},
            ],
            "outputByteLimit": 5_000_000,
        }))
        .unwrap();
        assert_eq!(request.env, vec![("CI".to_owned(), "1".to_owned())]);
        assert_eq!(request.limit, Some(MAX_OUTPUT));
        assert_eq!(request.argv.last(), Some(&request.command));
        assert!(request.command.starts_with("git 'log' 'it"));
        assert_eq!(
            create_request(&json!({"outputByteLimit": 100, "command": "ls"}))
                .unwrap()
                .limit,
            Some(100)
        );
        assert!(create_request(&json!({"command": " "})).is_err());
    }
}
