//! 内核规范，按 Jupyter 使用的文件夹和顺序查找。

use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub const NATIVE_KERNEL: &str = "python3";

/// 一个已安装的内核。
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub dir: PathBuf,
    pub argv: Vec<String>,
    pub display_name: String,
    pub language: String,
    pub env: Vec<(String, String)>,
    pub interrupt_message: bool,
}

/// 内核列表中显示的内核信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub display_name: String,
    pub language: String,
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// 用户存放 Jupyter 数据的文件夹。
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("JUPYTER_DATA_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(target_os = "macos") {
        return Some(home()?.join("Library").join("Jupyter"));
    }
    if cfg!(windows) {
        return env::var_os("APPDATA").map(|a| PathBuf::from(a).join("jupyter"));
    }
    let base = env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".local").join("share")))?;
    Some(base.join("jupyter"))
}

/// 存放连接到运行中内核的文件的文件夹。
pub fn runtime_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("JUPYTER_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if cfg!(target_os = "linux")
        && let Some(dir) = env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())
    {
        return Some(PathBuf::from(dir).join("jupyter"));
    }
    Some(data_dir()?.join("runtime"))
}

/// 在 `PATH` 各文件夹中第一个具有这些名字之一的文件。
fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .find_map(|dir| names.iter().map(|n| dir.join(n)).find(|p| p.is_file()))
}

/// `PATH` 中第一个 `python3` 的路径。
pub fn python_on_path() -> Option<PathBuf> {
    find_in_path(if cfg!(windows) {
        &["python.exe", "python3.exe"]
    } else {
        &["python3"]
    })
}

/// 内核规范指定的程序。`PATH` 中没有的 `python` 或 `python3` 会换成两者中的另一个。
pub fn program(name: &str) -> String {
    let found = |n: &str| find_in_path(&[n, &format!("{n}.exe")]);
    match name {
        "python" | "python3" if found(name).is_none() => {
            let other = if name == "python" {
                "python3"
            } else {
                "python"
            };
            found(other).map_or_else(|| name.to_owned(), |p| p.to_string_lossy().into_owned())
        }
        _ => name.to_owned(),
    }
}

/// 可能存放内核的 Python 环境的前缀。
fn env_prefixes() -> Vec<PathBuf> {
    let mut prefixes: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !prefixes.contains(&p) {
            prefixes.push(p);
        }
    };
    if let Some(python) = python_on_path() {
        let up = |p: &Path| {
            let parent = p.parent()?;
            // Unix 上是 `bin`，Windows 环境中是 `Scripts`，Windows 安装中是文件夹本身。
            let name = parent.file_name()?.to_string_lossy().to_lowercase();
            if name == "bin" || name == "scripts" {
                parent.parent().map(Path::to_path_buf)
            } else {
                Some(parent.to_path_buf())
            }
        };
        if let Some(prefix) = up(&python) {
            add(prefix);
        }
        if let Ok(real) = python.canonicalize()
            && let Some(prefix) = up(&real)
        {
            add(prefix);
        }
    }
    for name in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(dir) = env::var_os(name).filter(|d| !d.is_empty()) {
            add(PathBuf::from(dir));
        }
    }
    prefixes
}

/// 查找内核的文件夹，同名内核以第一个为准。
pub fn kernel_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(path) = env::var_os("JUPYTER_PATH") {
        for p in env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()) {
            add(p.join("kernels"));
        }
    }
    if let Some(data) = data_dir() {
        add(data.join("kernels"));
    }
    for prefix in env_prefixes() {
        add(prefix.join("share").join("jupyter").join("kernels"));
    }
    if cfg!(windows) {
        if let Some(data) = env::var_os("PROGRAMDATA") {
            add(PathBuf::from(data).join("jupyter").join("kernels"));
        }
    } else {
        add(PathBuf::from("/usr/local/share/jupyter/kernels"));
        add(PathBuf::from("/usr/share/jupyter/kernels"));
    }
    dirs
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn read_spec(name: &str, dir: &Path) -> Option<Spec> {
    let text = std::fs::read_to_string(dir.join("kernel.json")).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let argv: Vec<String> = json["argv"]
        .as_array()?
        .iter()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect();
    if argv.is_empty() {
        return None;
    }
    let env = json["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    Some(Spec {
        name: name.to_owned(),
        dir: dir.to_path_buf(),
        argv,
        display_name: json["display_name"].as_str().unwrap_or(name).to_owned(),
        language: json["language"].as_str().unwrap_or("").to_owned(),
        env,
        interrupt_message: json["interrupt_mode"] == "message",
    })
}

/// 通过搜索路径中的 `python3` 运行 Python 的内核，即使没有为它安装内核也可用。
fn native_spec() -> Option<Spec> {
    let python = python_on_path()?;
    Some(Spec {
        name: NATIVE_KERNEL.to_owned(),
        dir: PathBuf::new(),
        argv: vec![
            python.to_string_lossy().into_owned(),
            "-m".to_owned(),
            "ipykernel_launcher".to_owned(),
            "-f".to_owned(),
            "{connection_file}".to_owned(),
        ],
        display_name: "Python 3 (ipykernel)".to_owned(),
        language: "python".to_owned(),
        env: Vec::new(),
        interrupt_message: cfg!(windows),
    })
}

/// 各常见位置上的 conda 安装前缀（`base` 环境）。
fn conda_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    let mut add = |p: PathBuf| {
        if !bases.contains(&p) {
            bases.push(p);
        }
    };
    // `CONDA_EXE` 指向 `<base>/bin/conda`；Windows 上装在 `Scripts` 里。
    if let Some(exe) = env::var_os("CONDA_EXE") {
        let dir = PathBuf::from(exe);
        let bin = dir.parent().and_then(|p| {
            let name = p.file_name()?.to_string_lossy().to_lowercase();
            (name == "scripts").then_some(p.parent()).flatten()
        });
        if let Some(prefix) = bin.and_then(|p| p.parent()) {
            add(prefix.to_path_buf());
        }
    }
    if let Some(home) = home() {
        add(home.join("miniconda3"));
        add(home.join("anaconda3"));
        if cfg!(target_os = "macos") {
            add(home.join("opt").join("miniconda3"));
            add(home.join("opt").join("anaconda3"));
        }
    }
    add(PathBuf::from("/opt/homebrew/Caskroom/miniconda/base"));
    add(PathBuf::from("/opt/homebrew/Caskroom/miniforge/base"));
    add(PathBuf::from("/usr/local/Caskroom/miniconda/base"));
    add(PathBuf::from("/opt/anaconda3"));
    add(PathBuf::from("/usr/local/anaconda3"));
    bases
}

/// `python` 所在环境带有 `ipykernel` 时返回真。包装在 `lib/python3.*`（Windows 上 `Lib`）的
/// `site-packages` 下，检查目录比启动解释器快得多。
fn has_ipykernel(python: &Path) -> bool {
    let Some(bin) = python.parent() else {
        return false;
    };
    let packages = if cfg!(windows) {
        bin.join("Lib").join("site-packages")
    } else {
        let Some(prefix) = bin.parent() else {
            return false;
        };
        let lib = prefix.join("lib");
        let Ok(entries) = std::fs::read_dir(&lib) else {
            return false;
        };
        let mut dirs: Vec<_> = entries.flatten().collect();
        dirs.sort_by_key(|e| e.file_name());
        match dirs
            .into_iter()
            .rev()
            .find(|e| e.file_name().to_string_lossy().starts_with("python3"))
        {
            Some(e) => e.path().join("site-packages"),
            None => return false,
        }
    };
    packages.join("ipykernel").is_dir()
}

/// 动态内核的名字限定为规范目录名允许的字符；环境名里的其他字符折叠成 `_`。
fn conda_kernel_name(env_name: &str) -> String {
    format!(
        "conda-{}",
        env_name
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>()
    )
}

/// conda 环境的动态内核：各 base 本身和它们的 `envs` 下每个带 `ipykernel` 的环境。不依赖
/// 注册过的 kernelspec；[`find_all`] 里同名注册规范的优先级更高。带不上 `ipykernel` 的环境
/// 无法启动内核，不进入列表。
fn conda_kernels() -> BTreeMap<String, Spec> {
    let mut found = BTreeMap::new();
    let mut add = |name: String, display: String, python: PathBuf| {
        if found.contains_key(&name) || !has_ipykernel(&python) {
            return;
        }
        found.insert(
            name.clone(),
            Spec {
                name,
                dir: PathBuf::new(),
                argv: vec![
                    python.to_string_lossy().into_owned(),
                    "-m".to_owned(),
                    "ipykernel_launcher".to_owned(),
                    "-f".to_owned(),
                    "{connection_file}".to_owned(),
                ],
                display_name: display,
                language: "python".to_owned(),
                env: Vec::new(),
                interrupt_message: cfg!(windows),
            },
        );
    };
    let python_in = |prefix: &Path| {
        if cfg!(windows) {
            prefix.join("python.exe")
        } else {
            prefix.join("bin").join("python3")
        }
    };
    let bases = conda_bases();
    for base in &bases {
        let Ok(entries) = std::fs::read_dir(base.join("envs")) else {
            continue;
        };
        let mut dirs: Vec<_> = entries.flatten().collect();
        dirs.sort_by_key(|e| e.file_name());
        for entry in dirs {
            if !entry.path().is_dir() {
                continue;
            }
            let env_name = entry.file_name().to_string_lossy().into_owned();
            add(
                conda_kernel_name(&env_name),
                format!("Python 3 (conda: {env_name})"),
                python_in(&entry.path()),
            );
        }
    }
    for base in &bases {
        add(
            conda_kernel_name("base"),
            "Python 3 (conda base)".to_owned(),
            python_in(base),
        );
    }
    found
}

/// 按名称列出所有已安装的内核。
pub fn find_all() -> BTreeMap<String, Spec> {
    let mut found = BTreeMap::new();
    for dir in kernel_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<_> = entries.flatten().collect();
        names.sort_by_key(|e| e.file_name());
        for entry in names {
            let folder = entry.file_name().to_string_lossy().into_owned();
            if folder.starts_with('.') || !entry.path().is_dir() {
                continue;
            }
            let name = folder.to_lowercase();
            if !valid_name(&name) || found.contains_key(&name) {
                continue;
            }
            if let Some(spec) = read_spec(&name, &entry.path()) {
                found.insert(name, spec);
            }
        }
    }
    // conda 的 base 和 `envs` 下带 `ipykernel` 的环境也进列表；注册过的同名规范优先。
    for (name, spec) in conda_kernels() {
        found.entry(name).or_insert(spec);
    }
    if !found.contains_key(NATIVE_KERNEL)
        && let Some(spec) = native_spec()
    {
        found.insert(NATIVE_KERNEL.to_owned(), spec);
    }
    found
}

/// 已安装内核的名称、显示名称和语言。
pub fn list() -> BTreeMap<String, Info> {
    find_all()
        .into_iter()
        .map(|(name, spec)| {
            let info = Info {
                display_name: spec.display_name,
                language: spec.language,
            };
            (name, info)
        })
        .collect()
}
