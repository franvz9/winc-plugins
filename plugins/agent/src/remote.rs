//! Agents on an SSH host: the `ssh` command lines, a probe of the host, installing agents into a
//! cache folder on the host, and deleting files there.
//!
//! Every command goes through the local `ssh` program with the target as Winc shows it. The
//! remote command is handed to the login shell of the host, which starts `sh` with a script.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::acp::Launch;
use crate::agents::{self, AgentInfo};
use crate::state::{Ctx, Settings};
use crate::text::*;

/// The cache folder for agents on the host, relative to its home folder.
const CACHE: &str = ".cache/winc-agent/agents";
/// Ends the sections of the output of the check of an npm install.
const MARK: &str = "@@WINC@@";
/// The longest wait for the `ssh -G` that reads the settings of the user.
const CONFIG_WAIT: Duration = Duration::from_secs(5);
/// The exit codes of the install scripts.
const NO_HASH: i32 = 11;
const BAD_SUM: i32 = 12;
const NO_CURL: i32 = 13;
const NO_NPM: i32 = 16;
/// The exit code of `ssh` when it fails itself.
const SSH_FAILED: i32 = 255;

/// `word` as one word of a POSIX shell.
pub fn sq(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The local folder where `ssh` terminals start.
pub fn local_dir() -> String {
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The host and the port of a target such as `user@host:22`. An IPv6 address loses its
/// brackets.
fn split_target(target: &str) -> (String, Option<u16>) {
    let bracket = target.rfind(']').map_or(0, |at| at + 1);
    let (host, port) = match target[bracket..].split_once(':') {
        Some((rest, port)) => (&target[..bracket + rest.len()], port.parse().ok()),
        None => (target, None),
    };
    (host.replace(['[', ']'], ""), port)
}

/// Runs `command` and returns its output. `None` when it cannot run, fails or takes longer than
/// `wait`.
fn output_within(command: &mut Command, wait: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let deadline = Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let text = reader.join().ok()?.ok()?;
    status?.success().then_some(text)
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// The options for `target` that the settings of the user leave unset, read with `ssh -G` once
/// for each target. These are a probe interval, a connect timeout and the control socket that
/// Winc keeps for its own connection, which is used when it exists.
fn filled_options(target: &str) -> Vec<String> {
    static KNOWN: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(options) = known.get_or_insert_with(HashMap::new).get(target) {
        return options.clone();
    }
    let (host, port) = split_target(target);
    let mut command = Command::new("ssh");
    hide_console(&mut command);
    if let Some(port) = port {
        command.arg("-p").arg(port.to_string());
    }
    command.arg("-G").arg(&host);
    let mut options = Vec::new();
    if let Some(config) = output_within(&mut command, CONFIG_WAIT) {
        let value = |name: &str| {
            config.lines().find_map(|line| {
                let (key, value) = line.split_once(' ')?;
                key.eq_ignore_ascii_case(name).then_some(value.trim())
            })
        };
        if value("serveraliveinterval") == Some("0") {
            options.push("-o".to_owned());
            options.push("ServerAliveInterval=60".to_owned());
        }
        if matches!(value("connecttimeout"), Some("none" | "0" | "-1")) {
            options.push("-o".to_owned());
            options.push("ConnectTimeout=15".to_owned());
        }
        if value("controlmaster") == Some("false")
            && matches!(value("controlpath"), None | Some("none"))
            && let Some(path) = control_path()
        {
            options.extend(
                ["-o", "ControlMaster=no", "-o"]
                    .map(str::to_owned)
                    .into_iter()
                    .chain([format!("ControlPath={path}")]),
            );
        }
    }
    known
        .get_or_insert_with(HashMap::new)
        .insert(target.to_owned(), options.clone());
    options
}

/// The control socket pattern of the connection that Winc keeps open for a folder, when the
/// system supports sharing it.
fn control_path() -> Option<String> {
    if !cfg!(unix) {
        return None;
    }
    let dir = std::path::PathBuf::from(std::env::var_os("HOME")?).join(".ssh");
    let text = dir.to_str()?;
    // A socket address holds at most 104 bytes on the supported systems.
    (text.len() + 1 + 62 < 104 && dir.is_dir())
        .then(|| format!("{}/winc-%C", text.replace('%', "%%")))
}

/// The arguments of `ssh` that run the remote command `script` on `target`.
fn ssh_args(target: &str, tty: bool, script: &str) -> Vec<String> {
    let (host, port) = split_target(target);
    let mut args = vec![
        if tty { "-t" } else { "-T" }.to_owned(),
        "-o".to_owned(),
        "RemoteCommand=none".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
    ];
    args.extend(filled_options(target));
    if let Some(port) = port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    args.push(host);
    args.push("--".to_owned());
    args.push(login_command(script));
    args
}

/// The remote command that runs the POSIX shell script `script` with the `PATH` of the login
/// shell of the user.
fn login_command(script: &str) -> String {
    format!("$SHELL -l -c {}", sq(&format!("exec sh -c {}", sq(script))))
}

fn valid_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The launch of the agent `launch` in the folder `dir` of `target`. The variables are not
/// part of the command line. The remote script reads their values from the first lines of the
/// standard input.
pub fn wrap(target: &str, dir: &str, launch: &Launch) -> Launch {
    let mut script = format!("cd {} && ", sq(dir));
    let mut input = String::new();
    let sent = launch
        .env
        .iter()
        .filter(|(name, value)| valid_name(name) && !value.contains(['\n', '\r']));
    for (at, (name, value)) in sent.enumerate() {
        script.push_str(&format!(
            "IFS= read -r V{at} && export {name}=\"$V{at}\" && "
        ));
        input.push_str(value);
        input.push('\n');
    }
    let words: Vec<String> = std::iter::once(&launch.program)
        .chain(&launch.args)
        .map(|word| sq(word))
        .collect();
    script.push_str(&format!("exec {}", words.join(" ")));
    Launch {
        program: "ssh".to_owned(),
        args: ssh_args(target, false, &script),
        env: Vec::new(),
        input,
    }
}

/// The script that changes into `dir`, sets `env` and runs `command`.
fn terminal_script(dir: &str, env: &[(String, String)], command: &str) -> String {
    let mut script = format!("cd {} && exec ", sq(dir));
    let assigned: Vec<String> = env
        .iter()
        .filter(|(name, _)| valid_name(name))
        .map(|(name, value)| format!("{name}={}", sq(value)))
        .collect();
    if !assigned.is_empty() {
        script.push_str(&format!("env {} ", assigned.join(" ")));
    }
    script.push_str(command);
    script
}

/// The program and arguments of a local terminal that runs the shell command line `command` in
/// the folder `dir` of `target`.
pub fn terminal_argv(
    target: &str,
    dir: &str,
    command: &str,
    env: &[(String, String)],
) -> Vec<String> {
    let script = terminal_script(dir, env, &format!("sh -c {}", sq(command)));
    std::iter::once("ssh".to_owned())
        .chain(ssh_args(target, true, &script))
        .collect()
}

/// The program and arguments of a local terminal that runs the program `words` in the folder
/// `dir` of `target`.
pub fn words_argv(
    target: &str,
    dir: &str,
    words: &[String],
    env: &[(String, String)],
) -> Vec<String> {
    let line: Vec<String> = words.iter().map(|word| sq(word)).collect();
    let script = terminal_script(dir, env, &line.join(" "));
    std::iter::once("ssh".to_owned())
        .chain(ssh_args(target, true, &script))
        .collect()
}

/// How a remote script ended.
struct Ended {
    code: i32,
    out: String,
    err: String,
}

/// Runs the script on `target` and waits for it.
fn exec(target: &str, script: &str) -> Result<Ended, String> {
    let mut command = Command::new("ssh");
    hide_console(&mut command);
    let output = command
        .args(ssh_args(target, false, script))
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    Ok(Ended {
        code: output.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        err: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

fn failure(ctx: &Ctx, host: &str, error: &str) -> String {
    ctx.format(ERROR_REMOTE, &[("host", host), ("error", error)])
}

/// The system of the host as the registry names it.
struct Platform {
    os: &'static str,
    arch: &'static str,
    musl: bool,
}

/// Reads the system of the host with `uname`. Hosts that are not Linux or macOS give an error.
fn probe(ctx: &Ctx, host: &str) -> Result<Platform, String> {
    let ended = exec(host, "uname -sm; ls /lib/ld-musl-* 2>/dev/null | head -n 1")
        .map_err(|error| failure(ctx, host, &error))?;
    if ended.code == SSH_FAILED {
        return Err(failure(ctx, host, &ended.err));
    }
    let unsupported = || ctx.format(ERROR_REMOTE_UNSUPPORTED, &[("host", host)]);
    if ended.code != 0 {
        return Err(unsupported());
    }
    let mut lines = ended.out.lines();
    let mut words = lines.next().unwrap_or_default().split_whitespace();
    let os = match words.next() {
        Some("Linux") => "linux",
        Some("Darwin") => "darwin",
        _ => return Err(unsupported()),
    };
    let arch = match words.next() {
        Some("x86_64" | "amd64") => "x86_64",
        Some("aarch64" | "arm64") => "aarch64",
        _ => return Err(unsupported()),
    };
    Ok(Platform {
        os,
        arch,
        musl: lines.next().is_some_and(|line| !line.trim().is_empty()),
    })
}

/// Removes the file `path` on the host.
pub fn delete(ctx: &Ctx, host: &str, path: &str) -> Result<(), String> {
    let ended = exec(host, &format!("rm -f -- {}", sq(path)))
        .map_err(|error| failure(ctx, host, &error))?;
    if ended.code == 0 {
        Ok(())
    } else {
        Err(failure(ctx, host, &ended.err))
    }
}

/// The shell text for a folder of an agent in the cache of the host.
fn cache_dir(label: &str) -> String {
    format!("\"$HOME/{CACHE}/\"{}", sq(label))
}

/// Downloads the program of `binary`, checks it against its checksum and unpacks it into the
/// cache of the host. Nothing is downloaded when the folder of this version exists.
fn install_binary(
    ctx: &Ctx,
    host: &str,
    (id, version, name): (&str, &str, &str),
    binary: &Value,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    let (Some(url), Some(cmd)) = (binary["archive"].as_str(), binary["cmd"].as_str()) else {
        return Err(ctx.format(ERROR_NO_DOWNLOAD, &[("name", name)]));
    };
    let Some(expected) = binary["sha256"]
        .as_str()
        .filter(|hash| hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
    else {
        return Err(ctx.format(ERROR_NO_CHECKSUM, &[("name", name)]));
    };
    let label = agents::folder_label(id, version);
    let cmd = cmd.trim_start_matches("./");
    let lower = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let unpack = if lower.ends_with(".zip") {
        "if command -v unzip >/dev/null 2>&1; then unzip -q -o \"$file\" -d \"$part\"; else tar -xf \"$file\" -C \"$part\"; fi".to_owned()
    } else if [".tar.gz", ".tgz", ".tar.bz2", ".tbz2"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        "tar -xf \"$file\" -C \"$part\"".to_owned()
    } else {
        format!("cp \"$file\" \"$part\"/{}", sq(cmd))
    };
    let dir = cache_dir(&label);
    let script = format!(
        "set -e\n\
         dir={dir}\n\
         prog=\"$dir\"/{cmd}\n\
         if [ -f \"$prog\" ]; then printf '%s\\n' \"$prog\"; exit 0; fi\n\
         command -v curl >/dev/null 2>&1 || exit {NO_CURL}\n\
         mkdir -p \"$HOME/{CACHE}\"\n\
         part=\"$dir.partial\"; file=\"$dir.download\"\n\
         rm -rf \"$part\" \"$file\"; mkdir -p \"$part\"\n\
         trap 'rm -rf \"$part\" \"$file\"' EXIT\n\
         curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
           --max-time 1800 --max-filesize 2000000000 --output \"$file\" {url}\n\
         if command -v sha256sum >/dev/null 2>&1; then sum=$(sha256sum \"$file\" | cut -d' ' -f1)\n\
         elif command -v shasum >/dev/null 2>&1; then sum=$(shasum -a 256 \"$file\" | cut -d' ' -f1)\n\
         else exit {NO_HASH}; fi\n\
         [ \"$sum\" = {sum} ] || exit {BAD_SUM}\n\
         {unpack}\n\
         chmod +x \"$part\"/{cmd}\n\
         rm -rf \"$dir\"; mv \"$part\" \"$dir\"\n\
         printf '%s\\n' \"$prog\"\n",
        cmd = sq(cmd),
        url = sq(url),
        sum = sq(&expected.to_ascii_lowercase()),
    );
    report(ctx.format(STEP_DOWNLOAD, &[("name", name)]));
    let ended = exec(host, &script).map_err(|error| failure(ctx, host, &error))?;
    match ended.code {
        0 => {}
        SSH_FAILED => return Err(failure(ctx, host, &ended.err)),
        NO_HASH => return Err(ctx.tr(ERROR_NO_HASH)),
        BAD_SUM => return Err(ctx.format(ERROR_CHECKSUM, &[("name", name)])),
        NO_CURL => return Err(ctx.format(ERROR_REMOTE_NO_CURL, &[("host", host)])),
        _ => {
            let error = agents::tail(&ended.err, 600).trim().to_owned();
            return Err(ctx.format(ERROR_DOWNLOAD, &[("name", name), ("error", &error)]));
        }
    }
    let program = ended.out.lines().last().unwrap_or_default().trim();
    if program.is_empty() {
        return Err(ctx.format(ERROR_NO_BIN, &[("name", name)]));
    }
    Ok(Launch {
        program: program.to_owned(),
        args: agents::strings(&binary["args"]),
        env: agents::environment(&binary["env"]),
        input: String::new(),
    })
}

/// The program that an npm install in the folder `dir` (shell text) provides for `package`.
fn npm_program(host: &str, dir: &str, package: &str) -> Result<Option<String>, String> {
    let script = format!(
        "dir={dir}\n\
         cat \"$dir/node_modules\"/{package} 2>/dev/null\n\
         echo '{MARK}'\n\
         ls -1 \"$dir/node_modules/.bin\" 2>/dev/null\n\
         echo '{MARK}'\n\
         printf '%s\\n' \"$dir\"\n",
        package = sq(&format!("{package}/package.json")),
    );
    let ended = exec(host, &script)?;
    let marker = format!("{MARK}\n");
    let mut parts = ended.out.split(marker.as_str());
    let (manifest, listing, folder) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default().trim(),
    );
    let Ok(manifest) = serde_json::from_str::<Value>(manifest) else {
        return Ok(None);
    };
    Ok(agents::pick_bin(&manifest["bin"], package)
        .filter(|bin| listing.lines().any(|line| line == bin))
        .map(|bin| format!("{folder}/node_modules/.bin/{bin}")))
}

/// Installs the npm package `spec` into the cache of the host and returns the launch of the
/// program it provides. Nothing is installed when the folder of this version exists.
fn install_npm(
    ctx: &Ctx,
    host: &str,
    (id, version, name): (&str, &str, &str),
    spec: &str,
    launch: &Value,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    let package = agents::package_name(spec);
    let label = agents::folder_label(id, version);
    let fail = |error: &str| ctx.format(ERROR_DOWNLOAD, &[("name", name), ("error", error)]);
    let program = |dir: &str| npm_program(host, dir, package).map_err(|e| failure(ctx, host, &e));
    let dir = cache_dir(&label);
    let found = match program(&dir)? {
        Some(program) => program,
        None => {
            report(ctx.format(STEP_NPM, &[("name", name)]));
            let partial = cache_dir(&format!("{label}.partial"));
            let script = format!(
                "set -e\n\
                 command -v npm >/dev/null 2>&1 || exit {NO_NPM}\n\
                 mkdir -p \"$HOME/{CACHE}\"\n\
                 part={partial}\n\
                 rm -rf \"$part\"; mkdir -p \"$part\"\n\
                 npm install --prefix \"$part\" --no-audit --no-fund --no-save {spec} >&2\n",
                spec = sq(spec),
            );
            let ended = exec(host, &script).map_err(|error| failure(ctx, host, &error))?;
            match ended.code {
                0 => {}
                SSH_FAILED => return Err(failure(ctx, host, &ended.err)),
                NO_NPM => return Err(ctx.format(ERROR_REMOTE_NO_NPM, &[("host", host)])),
                _ => return Err(fail(agents::tail(&ended.err, 600).trim())),
            }
            if program(&partial)?.is_none() {
                return Err(ctx.format(ERROR_NO_BIN, &[("name", name)]));
            }
            let finish = format!(
                "set -e\ndir={dir}\npart={partial}\nrm -rf \"$dir\"; mv \"$part\" \"$dir\"\n"
            );
            let ended = exec(host, &finish).map_err(|error| failure(ctx, host, &error))?;
            if ended.code != 0 {
                return Err(fail(&ended.err));
            }
            program(&dir)?.ok_or_else(|| ctx.format(ERROR_NO_BIN, &[("name", name)]))?
        }
    };
    Ok(Launch {
        program: found,
        args: agents::strings(&launch["args"]),
        env: agents::environment(&launch["env"]),
        input: String::new(),
    })
}

/// Makes the launch description of `agent` for the host: the program in the cache of the host,
/// installed first when it is not there yet. `report` receives the step in progress.
pub fn prepare(
    ctx: &Ctx,
    host: &str,
    agent: &AgentInfo,
    settings: &Settings,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    report(ctx.format(STEP_REMOTE, &[("host", host)]));
    let platform = probe(ctx, host)?;
    let mut launch = if agent.id == agents::CUSTOM {
        agents::custom(ctx)?
    } else {
        let registry = agents::registry(ctx, report)?;
        let entry = registry["agents"]
            .as_array()
            .and_then(|agents| agents.iter().find(|known| known["id"] == agent.id))
            .ok_or_else(|| ctx.format(ERROR_NO_AGENT, &[("name", &agent.name)]))?;
        let version = entry["version"].as_str().unwrap_or_default();
        let distribution = &entry["distribution"];
        let names = (agent.id.as_str(), version, agent.name.as_str());
        if let Some(binary) = agents::binary_for(
            &distribution["binary"],
            platform.os,
            platform.arch,
            platform.musl,
        ) {
            install_binary(ctx, host, names, binary, report)?
        } else if let Some(package) = distribution["npx"]["package"].as_str() {
            let spec = agents::pinned(package, version);
            install_npm(ctx, host, names, &spec, &distribution["npx"], report)?
        } else {
            return Err(ctx.format(ERROR_NO_DOWNLOAD, &[("name", &agent.name)]));
        }
    };
    launch
        .env
        .extend(agents::key_env(ctx, agent.family, settings)?);
    Ok(launch)
}
