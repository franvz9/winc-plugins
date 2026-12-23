//! The agents the panel offers, the registry they come from, and how each one is installed
//! and started.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;

use crate::acp::Launch;
use crate::page;
use crate::remote;
use crate::state::{Ctx, Dirty, Settings};
use crate::store::data_dir;
use crate::text::*;

const REGISTRY_URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const REGISTRY_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const REGISTRY_MAX_BYTES: &str = "16000000";
const DOWNLOAD_SECONDS: &str = "1800";

/// Held while an agent is installed, so that a second start waits for the first.
static INSTALLING: Mutex<()> = Mutex::new(());

/// The company whose API key an agent can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Anthropic,
    OpenAi,
    Gemini,
}

/// The id of the entry for the command the user stores in the panel.
pub const CUSTOM: &str = "custom";
/// The agent chosen when nothing was chosen before.
pub const DEFAULT_AGENT: &str = "claude-acp";
/// The icon of an agent that has no downloaded one.
pub const FALLBACK_ICON: &str = "winc:cpu";
const MAX_ICON_BYTES: u64 = 64 * 1024;

/// Registry ids in picker order, ahead of the alphabetical entries.
const POPULAR: &[&str] = &[
    "claude-acp",
    "codex-acp",
    "gemini",
    "github-copilot-cli",
    "cursor",
    "opencode",
    "cline",
    "qwen-code",
    "kimi-code",
    "amp-acp",
    "goose",
    "auggie",
    "junie",
    "kiro",
    "factory-droid",
    "devin",
    "kilo",
    "mistral-vibe",
    "grok-build",
    "antigravity-acp",
    "gitlab-duo",
    "codebuddy-code",
    "qoder",
];

/// Where the program of an agent comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Not known: the custom command, or an agent the registry does not describe.
    Unknown,
    /// A download. The program is `cmd` in the folder `folder` of the agents folder.
    Download { folder: String, cmd: String },
    /// An npm package installed into the folder `folder` of the agents folder.
    Npm { folder: String, package: String },
}

/// Whether an agent can start without further setup on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// The program is in the cache.
    Cached,
    /// The program is downloaded or installed the first time the agent starts.
    Downloads,
    /// The program is an npm package that is not installed and npm is not on the PATH.
    NeedsNode,
}

/// An agent in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    /// The id in the registry, or [`CUSTOM`].
    pub id: String,
    pub name: String,
    /// A path relative to the plugin folder, or a built-in icon.
    pub icon: String,
    pub family: Option<Family>,
    pub source: Source,
}

impl AgentInfo {
    /// Whether the agent can start on this machine without setup. `None` when that is not known.
    pub fn readiness(&self) -> Option<Readiness> {
        let agents = data_dir().join("agents");
        match &self.source {
            Source::Unknown => None,
            Source::Download { folder, cmd } => {
                let program = agents.join(folder).join(cmd.trim_start_matches("./"));
                Some(if program.is_file() {
                    Readiness::Cached
                } else {
                    Readiness::Downloads
                })
            }
            Source::Npm { folder, package } => {
                Some(if npm_program(&agents.join(folder), package).is_some() {
                    Readiness::Cached
                } else if on_path(&command_file("npm")) {
                    Readiness::Downloads
                } else {
                    Readiness::NeedsNode
                })
            }
        }
    }
}

/// Whether a file named `name` is in a folder of the `PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
}

fn family_of(id: &str) -> Option<Family> {
    match id {
        "claude-acp" => Some(Family::Anthropic),
        "codex-acp" => Some(Family::OpenAi),
        "gemini" => Some(Family::Gemini),
        _ => None,
    }
}

fn custom_entry(ctx: &Ctx) -> AgentInfo {
    AgentInfo {
        id: CUSTOM.to_owned(),
        name: ctx.tr(UI_CUSTOM),
        icon: "winc:code".to_owned(),
        family: None,
        source: Source::Unknown,
    }
}

/// The agents offered when no registry has been loaded yet.
fn fallback(ctx: &Ctx) -> Vec<AgentInfo> {
    let entry = |id: &str, name: &str| AgentInfo {
        id: id.to_owned(),
        name: name.to_owned(),
        icon: cached_icon(id),
        family: family_of(id),
        source: Source::Unknown,
    };
    vec![
        entry("claude-acp", "Claude Code"),
        entry("codex-acp", "Codex"),
        entry("gemini", "Gemini CLI"),
        custom_entry(ctx),
    ]
}

fn icon_file(id: &str) -> Option<PathBuf> {
    let safe = !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    safe.then(|| data_dir().join("icons").join(format!("{id}.svg")))
}

/// The registry entries that can be started on this system: a download for it or an npx
/// package, and not marked as a legacy entry.
fn listed(registry: &Value) -> Vec<&Value> {
    registry["agents"]
        .as_array()
        .map(|agents| {
            agents
                .iter()
                .filter(|agent| {
                    let distribution = &agent["distribution"];
                    let startable = binary_for_system(&distribution["binary"]).is_some()
                        || distribution["npx"].is_object();
                    let legacy = agent["name"]
                        .as_str()
                        .is_some_and(|name| name.to_ascii_lowercase().contains("legacy"));
                    agent["id"].is_string()
                        && agent["id"] != CUSTOM
                        && agent["name"].is_string()
                        && startable
                        && !legacy
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Where the registry entry `agent` gets its program from. A download comes before an npm
/// package, as when the agent starts.
fn source_of(id: &str, agent: &Value) -> Source {
    let version = agent["version"].as_str().unwrap_or_default();
    let distribution = &agent["distribution"];
    if let Some(cmd) =
        binary_for_system(&distribution["binary"]).and_then(|binary| binary["cmd"].as_str())
    {
        return Source::Download {
            folder: folder_label(id, version),
            cmd: cmd.to_owned(),
        };
    }
    match distribution["npx"]["package"].as_str() {
        Some(package) => Source::Npm {
            folder: folder_label(id, version),
            package: package_name(&pinned(package, version)).to_owned(),
        },
        None => Source::Unknown,
    }
}

fn cached_icon(id: &str) -> String {
    if icon_file(id).is_some_and(|path| path.is_file()) {
        format!(".winc-agents/icons/{id}.svg")
    } else {
        FALLBACK_ICON.to_owned()
    }
}

fn list_from(ctx: &Ctx, registry: &Value) -> Vec<AgentInfo> {
    let mut agents: Vec<AgentInfo> = listed(registry)
        .into_iter()
        .map(|agent| {
            let id = agent["id"].as_str().unwrap_or_default();
            AgentInfo {
                id: id.to_owned(),
                name: agent["name"].as_str().unwrap_or(id).to_owned(),
                icon: cached_icon(id),
                family: family_of(id),
                source: source_of(id, agent),
            }
        })
        .collect();
    agents.sort_by_cached_key(|agent| {
        let rank = POPULAR
            .iter()
            .position(|&id| id == agent.id)
            .unwrap_or(POPULAR.len());
        (rank, agent.name.to_lowercase())
    });
    agents.push(custom_entry(ctx));
    agents
}

fn cached_registry() -> Option<Value> {
    let bytes = fs::read(data_dir().join("registry.json")).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|value| value["agents"].is_array())
}

/// The agents of the cached registry, or the built-in few when there is none.
pub fn load_list(ctx: &Ctx) -> Vec<AgentInfo> {
    match cached_registry() {
        Some(registry) => list_from(ctx, &registry),
        None => fallback(ctx),
    }
}

/// The agent `id` in `agents`. An id that is not listed gets a plain entry.
pub fn find(agents: &[AgentInfo], id: &str) -> AgentInfo {
    agents
        .iter()
        .find(|agent| agent.id == id)
        .cloned()
        .unwrap_or_else(|| AgentInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            icon: cached_icon(id),
            family: family_of(id),
            source: Source::Unknown,
        })
}

/// Makes the launch description of `agent`, installing it first when it is a download or an
/// npm package that is not there yet. `report` receives the step in progress.
pub fn prepare(
    ctx: &Ctx,
    agent: &AgentInfo,
    settings: &Settings,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    let host = ctx
        .lock()
        .workspace
        .as_ref()
        .and_then(|workspace| workspace.host.clone());
    if let Some(host) = host {
        return remote::prepare(ctx, &host, agent, settings, report);
    }
    let mut launch = if agent.id == CUSTOM {
        custom(ctx)?
    } else {
        from_registry(ctx, &agent.id, &agent.name, report)?
    };
    launch.env.extend(key_env(ctx, agent.family, settings)?);
    Ok(launch)
}

pub fn custom(ctx: &Ctx) -> Result<Launch, String> {
    let (command, args) = {
        let state = ctx.lock();
        (
            state.memory.custom_command.clone(),
            state.memory.custom_args.clone(),
        )
    };
    let program = command.trim();
    if program.is_empty() {
        return Err(ctx.tr(ERROR_CUSTOM));
    }
    Ok(Launch {
        program: program.to_owned(),
        args: args
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        env: Vec::new(),
        input: String::new(),
    })
}

/// The variable that hands the key in the key file of the user to an agent. Claude Code gets
/// an empty `ANTHROPIC_API_KEY` without one, so a key left in the environment is not used.
pub fn key_env(
    ctx: &Ctx,
    family: Option<Family>,
    settings: &Settings,
) -> Result<Vec<(String, String)>, String> {
    let (name, file) = match family {
        Some(Family::Anthropic) => ("ANTHROPIC_API_KEY", &settings.anthropic_key_file),
        Some(Family::OpenAi) => ("CODEX_API_KEY", &settings.openai_key_file),
        Some(Family::Gemini) => ("GEMINI_API_KEY", &settings.gemini_key_file),
        None => return Ok(Vec::new()),
    };
    if file.is_empty() {
        let blank = family == Some(Family::Anthropic);
        return Ok(if blank {
            vec![(name.to_owned(), String::new())]
        } else {
            Vec::new()
        });
    }
    let text = fs::read_to_string(file).map_err(|error| {
        ctx.format(
            ERROR_KEY_UNREADABLE,
            &[("path", file), ("error", &error.to_string())],
        )
    })?;
    let key = text.trim();
    if key.is_empty() || key.contains(char::is_whitespace) {
        return Err(ctx.format(ERROR_KEY_EMPTY, &[("path", file)]));
    }
    Ok(vec![(name.to_owned(), key.to_owned())])
}

fn from_registry(
    ctx: &Ctx,
    id: &str,
    name: &str,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    let registry = registry(ctx, report)?;
    let entry = registry["agents"]
        .as_array()
        .and_then(|agents| agents.iter().find(|agent| agent["id"] == id))
        .ok_or_else(|| ctx.format(ERROR_NO_AGENT, &[("name", name)]))?;
    let version = entry["version"].as_str().unwrap_or_default();
    let distribution = &entry["distribution"];
    if let Some(binary) = binary_for_system(&distribution["binary"]) {
        return install(ctx, (id, version, name), binary, report);
    }
    if let Some(package) = distribution["npx"]["package"].as_str() {
        return install_npm(
            ctx,
            (id, version, name),
            &pinned(package, version),
            &distribution["npx"],
            report,
        );
    }
    Err(ctx.format(ERROR_NO_DOWNLOAD, &[("name", name)]))
}

/// The package with its version. A package without a version gets the version of the agent.
pub fn pinned(package: &str, version: &str) -> String {
    if package.get(1..).is_some_and(|rest| rest.contains('@')) || version.is_empty() {
        package.to_owned()
    } else {
        format!("{package}@{version}")
    }
}

pub fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

pub fn environment(value: &Value) -> Vec<(String, String)> {
    value.as_object().map_or_else(Vec::new, |map| {
        map.iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    })
}

fn is_musl() -> bool {
    cfg!(target_os = "linux")
        && fs::read_dir("/lib").is_ok_and(|mut dir| {
            dir.any(|entry| {
                entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("ld-musl-"))
            })
        })
}

/// The entry of the registry for this system. On a musl system only a musl build counts.
fn binary_for_system(binaries: &Value) -> Option<&Value> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    binary_for(binaries, os, std::env::consts::ARCH, is_musl())
}

/// The entry of the registry for the system `os` and `arch`, such as `linux` and `x86_64`.
pub fn binary_for<'a>(binaries: &'a Value, os: &str, arch: &str, musl: bool) -> Option<&'a Value> {
    let key = format!("{os}-{arch}");
    let entry = if musl {
        &binaries[format!("{key}-musl")]
    } else {
        &binaries[key]
    };
    entry["archive"].is_string().then_some(entry)
}

fn command_name(unix: &str) -> String {
    if cfg!(windows) {
        format!("{unix}.exe")
    } else {
        unix.to_owned()
    }
}

fn spawn_failure(ctx: &Ctx, program: &str, error: &std::io::Error) -> String {
    if error.kind() == ErrorKind::NotFound {
        ctx.format(ERROR_NOT_FOUND, &[("program", program)])
    } else {
        ctx.format(
            ERROR_SPAWN,
            &[("program", program), ("error", &error.to_string())],
        )
    }
}

fn run_raw(command: &mut Command) -> std::io::Result<std::process::Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.stdin(Stdio::null()).output()
}

fn run(ctx: &Ctx, command: &mut Command) -> Result<std::process::Output, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    run_raw(command).map_err(|error| spawn_failure(ctx, &program, &error))
}

fn curl(ctx: &Ctx, url: &str, to: &Path, seconds: &str, limit: &str) -> Result<(), String> {
    let output = run(
        ctx,
        Command::new(command_name("curl"))
            .args(["--fail", "--silent", "--show-error", "--location"])
            .args(["--proto", "=https", "--proto-redir", "=https"])
            .args(["--max-time", seconds, "--max-filesize", limit])
            .arg("--output")
            .arg(to)
            .arg(url),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

fn registry_is_fresh(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age < REGISTRY_MAX_AGE)
}

/// Downloads the registry into the cache. The cache is replaced only by a valid registry.
fn fetch_registry(ctx: &Ctx) -> Result<(), String> {
    let dir = data_dir();
    let part = dir.join("registry.json.part");
    let fetched = fs::create_dir_all(&dir)
        .map_err(|error| error.to_string())
        .and_then(|()| curl(ctx, REGISTRY_URL, &part, "60", REGISTRY_MAX_BYTES))
        .and_then(|()| {
            let bytes = fs::read(&part).map_err(|error| error.to_string())?;
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .filter(|value| value["agents"].is_array())
                .ok_or_else(|| "the reply is not a registry".to_owned())?;
            fs::rename(&part, dir.join("registry.json")).map_err(|error| error.to_string())
        });
    let _ = fs::remove_file(&part);
    fetched
}

/// The registry, fetched at most once a day. A cache that is too old is used when the fetch
/// fails.
pub fn registry(ctx: &Ctx, report: &dyn Fn(String)) -> Result<Value, String> {
    if registry_is_fresh(&data_dir().join("registry.json"))
        && let Some(value) = cached_registry()
    {
        return Ok(value);
    }
    report(ctx.tr(STEP_REGISTRY));
    match fetch_registry(ctx) {
        Ok(()) => cached_registry().ok_or_else(|| ctx.format(ERROR_REGISTRY, &[("error", "")])),
        Err(error) => {
            cached_registry().ok_or_else(|| ctx.format(ERROR_REGISTRY, &[("error", &error)]))
        }
    }
}

/// Downloads the icon at `url` for the agent `id`. Only a small file that starts with an svg
/// element is kept.
fn fetch_icon(ctx: &Ctx, url: &str, id: &str) -> bool {
    let Some(path) = icon_file(id) else {
        return false;
    };
    let Some(dir) = path.parent() else {
        return false;
    };
    let part = dir.join(format!("{id}.part"));
    let kept = fs::create_dir_all(dir).is_ok()
        && curl(ctx, url, &part, "30", &MAX_ICON_BYTES.to_string()).is_ok()
        && fs::metadata(&part).is_ok_and(|meta| meta.len() <= MAX_ICON_BYTES)
        && fs::read(&part)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .is_some_and(|text| text.trim_start().starts_with("<svg"))
        && fs::rename(&part, &path).is_ok();
    let _ = fs::remove_file(&part);
    kept
}

/// Loads the registry again when the cache is old, downloads the icons that are missing or
/// belong to a new registry, and publishes the resulting list of agents.
pub fn refresh(ctx: &Ctx) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let path = data_dir().join("registry.json");
    let fetched = !registry_is_fresh(&path) && fetch_registry(ctx).is_ok();
    if let Some(registry) = cached_registry() {
        let mut changed = fetched;
        let selected = ctx.lock().provider.clone();
        let mut entries = listed(&registry);
        entries.sort_by_key(|entry| entry["id"] != selected);
        for agent in entries {
            let (Some(id), Some(url)) = (agent["id"].as_str(), agent["icon"].as_str()) else {
                continue;
            };
            let missing = icon_file(id).is_some_and(|file| !file.is_file());
            if (fetched || missing) && fetch_icon(ctx, url, id) {
                if id == selected {
                    publish_list(ctx, &registry);
                    changed = false;
                } else {
                    changed = true;
                }
            }
        }
        if changed {
            publish_list(ctx, &registry);
        }
    }
    RUNNING.store(false, Ordering::SeqCst);
}

fn publish_list(ctx: &Ctx, registry: &Value) {
    let list = list_from(ctx, registry);
    ctx.lock().agents = list;
    page::touch(ctx, &[Dirty::Status, Dirty::Picker]);
}

/// The SHA-256 of a file in lowercase hexadecimal, from the program of the system.
fn sha256(ctx: &Ctx, file: &Path) -> Result<String, String> {
    let tools: &[(&str, &[&str])] = if cfg!(windows) {
        &[("certutil", &["-hashfile"])]
    } else if cfg!(target_os = "macos") {
        &[("shasum", &["-a", "256"]), ("sha256sum", &[])]
    } else {
        &[("sha256sum", &[]), ("shasum", &["-a", "256"])]
    };
    for (program, args) in tools {
        let mut command = Command::new(program);
        command.args(*args).arg(file);
        if cfg!(windows) {
            command.arg("SHA256");
        }
        let output = match run(ctx, &mut command) {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let is_hash = |word: &str| word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit());
        let found = text.lines().find_map(|line| {
            let first = line.split_whitespace().next().unwrap_or_default();
            let joined: String = line.split_whitespace().collect();
            [first.to_owned(), joined]
                .into_iter()
                .find(|word| is_hash(word))
        });
        if let Some(hash) = found {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    Err(ctx.tr(ERROR_NO_HASH))
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut permissions = meta.permissions();
            permissions.set_mode(permissions.mode() | 0o111);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// The name of the folder that holds version `version` of the agent `id`.
pub fn folder_label(id: &str, version: &str) -> String {
    format!("{id}-{version}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Downloads the program of `binary` into the data folder, checks it against the checksum of
/// the registry and unpacks it. Nothing is downloaded when the folder of this version exists.
fn install(
    ctx: &Ctx,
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
    let _installing = INSTALLING.lock().unwrap_or_else(PoisonError::into_inner);
    let agents = data_dir().join("agents");
    let label = folder_label(id, version);
    let folder = agents.join(&label);
    let program = folder.join(cmd.trim_start_matches("./"));
    let launch = Launch {
        program: program.to_string_lossy().into_owned(),
        args: strings(&binary["args"]),
        env: environment(&binary["env"]),
        input: String::new(),
    };
    if program.is_file() {
        return Ok(launch);
    }
    let fail = |error: String| ctx.format(ERROR_DOWNLOAD, &[("name", name), ("error", &error)]);
    let partial = agents.join(format!("{label}.partial"));
    let archive = agents.join(format!("{label}.download"));
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|error| fail(error.to_string()))?;
    let result = (|| {
        report(ctx.format(STEP_DOWNLOAD, &[("name", name)]));
        curl(ctx, url, &archive, DOWNLOAD_SECONDS, "2000000000").map_err(&fail)?;
        report(ctx.format(STEP_VERIFY, &[("name", name)]));
        if sha256(ctx, &archive)? != expected.to_ascii_lowercase() {
            return Err(ctx.format(ERROR_CHECKSUM, &[("name", name)]));
        }
        report(ctx.format(STEP_UNPACK, &[("name", name)]));
        unpack(ctx, &archive, url, &partial, cmd)
            .map_err(|error| ctx.format(ERROR_UNPACK, &[("name", name), ("error", &error)]))?;
        make_executable(&partial.join(cmd.trim_start_matches("./")));
        let _ = fs::remove_dir_all(&folder);
        fs::rename(&partial, &folder).map_err(|error| fail(error.to_string()))
    })();
    let _ = fs::remove_file(&archive);
    let _ = fs::remove_dir_all(&partial);
    result?;
    remove_older(&agents, id, &label);
    Ok(launch)
}

/// The package name without its version, such as `@scope/name` for `@scope/name@1.2.3`.
pub fn package_name(spec: &str) -> &str {
    match spec.get(1..).and_then(|rest| rest.find('@')) {
        Some(at) => &spec[..at + 1],
        None => spec,
    }
}

/// The name of the program a package provides, from the `bin` field of its manifest. A single
/// entry is taken. Among several, the one named like the last segment of the package, else the
/// first.
pub fn pick_bin(bin: &Value, package: &str) -> Option<String> {
    let last = package.rsplit('/').next().unwrap_or(package);
    match bin {
        Value::String(_) => Some(last.to_owned()),
        Value::Object(map) => map
            .contains_key(last)
            .then(|| last.to_owned())
            .or_else(|| map.keys().next().cloned()),
        _ => None,
    }
}

/// The program in `node_modules/.bin` of an npm install in `root` for `package`.
fn npm_program(root: &Path, package: &str) -> Option<PathBuf> {
    let modules = root.join("node_modules");
    let manifest = fs::read(modules.join(package).join("package.json")).ok()?;
    let manifest = serde_json::from_slice::<Value>(&manifest).ok()?;
    let bin = pick_bin(&manifest["bin"], package)?;
    let program = modules.join(".bin").join(command_file(&bin));
    program.is_file().then_some(program)
}

fn command_file(unix: &str) -> String {
    if cfg!(windows) {
        format!("{unix}.cmd")
    } else {
        unix.to_owned()
    }
}

/// The end of a program output, at most `max` bytes.
pub fn tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Installs the npm package `spec` into the data folder with npm and starts the program it
/// provides. Nothing is installed when the folder of this version exists.
fn install_npm(
    ctx: &Ctx,
    (id, version, name): (&str, &str, &str),
    spec: &str,
    launch: &Value,
    report: &dyn Fn(String),
) -> Result<Launch, String> {
    let package = package_name(spec);
    let _installing = INSTALLING.lock().unwrap_or_else(PoisonError::into_inner);
    let agents = data_dir().join("agents");
    let label = folder_label(id, version);
    let folder = agents.join(&label);
    let fail = |error: String| ctx.format(ERROR_DOWNLOAD, &[("name", name), ("error", &error)]);
    let program = match npm_program(&folder, package) {
        Some(program) => program,
        None => {
            let partial = agents.join(format!("{label}.partial"));
            let _ = fs::remove_dir_all(&partial);
            fs::create_dir_all(&partial).map_err(|error| fail(error.to_string()))?;
            let result = (|| {
                report(ctx.format(STEP_NPM, &[("name", name)]));
                let output = run_raw(
                    Command::new(command_file("npm"))
                        .args(["install", "--prefix"])
                        .arg(&partial)
                        .args(["--no-audit", "--no-fund", "--no-save"])
                        .arg(spec),
                )
                .map_err(|error| {
                    if error.kind() == ErrorKind::NotFound {
                        ctx.tr(ERROR_NO_NPM)
                    } else {
                        ctx.format(
                            ERROR_SPAWN,
                            &[("program", "npm"), ("error", &error.to_string())],
                        )
                    }
                })?;
                if !output.status.success() {
                    let errors = String::from_utf8_lossy(&output.stderr);
                    return Err(fail(tail(&errors, 600).trim().to_owned()));
                }
                if npm_program(&partial, package).is_none() {
                    return Err(ctx.format(ERROR_NO_BIN, &[("name", name)]));
                }
                let _ = fs::remove_dir_all(&folder);
                fs::rename(&partial, &folder).map_err(|error| fail(error.to_string()))
            })();
            let _ = fs::remove_dir_all(&partial);
            result?;
            remove_older(&agents, id, &label);
            npm_program(&folder, package)
                .ok_or_else(|| ctx.format(ERROR_NO_BIN, &[("name", name)]))?
        }
    };
    Ok(Launch {
        program: program.to_string_lossy().into_owned(),
        args: strings(&launch["args"]),
        env: environment(&launch["env"]),
        input: String::new(),
    })
}

fn unpack(ctx: &Ctx, archive: &Path, url: &str, into: &Path, cmd: &str) -> Result<(), String> {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let packed = [".zip", ".tar.gz", ".tgz", ".tar.bz2", ".tbz2"]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    if !packed {
        let target: PathBuf = into.join(cmd.trim_start_matches("./"));
        return fs::copy(archive, target)
            .map(|_| ())
            .map_err(|error| error.to_string());
    }
    let output = run(
        ctx,
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(into),
    )?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Removes the folders of other versions of the agent `id`.
fn remove_older(agents: &Path, id: &str, keep: &str) {
    let prefix = format!("{id}-");
    let Ok(entries) = fs::read_dir(agents) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let old_version = name
            .strip_prefix(&prefix)
            .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()));
        if old_version && name != keep && entry.path().is_dir() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The command line a user runs in a terminal for a terminal sign-in method: the program and
/// arguments of the launch followed by the arguments of the method.
pub fn command_line(launch: &Launch, extra: &[String]) -> String {
    let quote = |word: &str| {
        if word.is_empty()
            || word.contains(|c: char| c.is_whitespace() || "\"'$&|;<>()`\\".contains(c))
        {
            format!("\"{}\"", word.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            word.to_owned()
        }
    };
    std::iter::once(&launch.program)
        .chain(&launch.args)
        .chain(extra)
        .map(|word| quote(word))
        .collect::<Vec<_>>()
        .join(" ")
}
