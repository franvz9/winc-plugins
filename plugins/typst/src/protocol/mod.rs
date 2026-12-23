//! The live preview is read-only. Winc saves the source document.
//! winc/releaseView takes {"view": id, "snapshot": id} or {"view": id} for the entire view.
//! Editable views use {"kind":"arrow","from":[x,y],"to":[x,y],"color":...,"width":...,"opacity":...}.
//! A plain line keeps kind "line". This preview rejects winc/viewEdit.
//! A staged winc/save carries saveToken and output {token, path, remote, maxBytes}.
//! An editable provider writes output.path, echoes saveToken on winc/writeFile and
//! returns {version, token: output.token, bytes}. winc/saveFinished confirms the version.
//! This preview never stages output or acknowledges a saved version.

pub mod selftest;
mod server;
mod view;

use crate::engine::offset;
use crate::world::FILE_LIMIT;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use winc_plugin::{Fault, Host, Init, Messages, Reply, RpcError, ViewCaps, number, wire};

pub use server::serve;
pub use view::worker;
const LAYOUT: &str = "winc/viewLayout";
const TILE: &str = "winc/viewTile";
const LAYER: &str = "winc/viewLayer";
const MAP: &str = "winc/viewMap";
const FORMATS: [&str; 3] = ["svg", "rgbaFile", "rgbaBase64"];
const FEATURES: [&str; 3] = ["text", "links", "sourceMap"];
const PAGE: &str = "typeset";
const NODE: &str = "output";

fn fault_key(fault: Fault) -> &'static str {
    match fault {
        Fault::Method => "method",
        Fault::Invalid => "invalid",
        Fault::Limit => "limit",
        Fault::Stale => "stale",
        Fault::Readonly => "readonly",
        Fault::Busy => "busy",
        Fault::Target => "target",
        Fault::Failed => "failed",
        Fault::Cancelled => "cancelled",
    }
}
fn messages() -> Messages {
    Messages::new(
        &[
            ("en-US", include_str!("../../locales/en-US.json")),
            ("zh-CN", include_str!("../../locales/zh-CN.json")),
        ],
        fault_key,
    )
}
// The language of the worker and of the self-test. The server answers in the host's.
static MESSAGES: LazyLock<Messages> = LazyLock::new(messages);
pub fn tr(name: &str) -> &str {
    MESSAGES.text(name)
}
fn font_warning() -> String {
    if crate::fonts::CATALOGUE.has_cjk {
        return tr("glyphs").to_owned();
    }
    let sep = if MESSAGES.locale() == "zh-CN" {
        "、"
    } else {
        ", "
    };
    let families = crate::fonts::FAMILIES.join(sep);
    MESSAGES.format("fonts", &[("fonts", &families)])
}

fn invalid() -> RpcError {
    Fault::Invalid.into()
}
fn excessive() -> RpcError {
    Fault::Limit.into()
}
fn stale() -> RpcError {
    Fault::Stale.into()
}
fn failed() -> RpcError {
    Fault::Failed.into()
}
fn busy() -> RpcError {
    Fault::Busy.into()
}
fn cursor(p: &Value) -> Result<(usize, usize), RpcError> {
    let line = number(&p["line"])?;
    let col = number(&p["column"])?;
    if line == 0 || col == 0 {
        return Err(invalid());
    }
    Ok((line as usize, col as usize))
}

#[derive(Default)]
struct Config {
    enabled: bool,
    spec: Value,
}
impl Config {
    fn init(init: &Init) -> Self {
        match ViewCaps::negotiate(init, &FORMATS, &FEATURES, Some("preview")) {
            Some(caps) => {
                let mut spec = caps.to_value();
                spec["locale"] = json!(init.locale());
                Self {
                    enabled: true,
                    spec,
                }
            }
            None => Self::default(),
        }
    }

    fn render(&self, host: &Host, tab: u64) {
        let node = if self.enabled {
            json!({"type":"documentView","id":NODE,"version":1,"formats":self.spec["formats"],"features":self.spec["features"]})
        } else {
            json!({"type":"text","tone":"error","text":host.tr("upgrade")})
        };
        host.notify("winc/render", json!({"page":PAGE,"tab":tab,"nodes":[node]}));
    }
}

fn location(host: &Value, path: Option<&Path>) -> Value {
    match (host.as_str(), path) {
        (Some(host), Some(path)) => json!({"path":null,"remote":{"host":host,"path":path}}),
        _ => json!({"path":path,"remote":null}),
    }
}

struct Buffer {
    text: String,
    path: Value,
    remote: Value,
    revision: u64,
    last: Option<Instant>,
    first: Option<Instant>,
}
impl Buffer {
    fn change(&mut self, p: &mut Value) -> Result<(), RpcError> {
        let revision = number(&p["revision"])?;
        if let Value::String(text) = p["text"].take() {
            if text.len() > FILE_LIMIT {
                return Err(excessive());
            }
            self.text = text;
        } else {
            if number(&p["baseRevision"])? != self.revision {
                return Err(stale());
            }
            let changes = p["changes"]
                .as_array()
                .filter(|a| a.len() <= 256)
                .ok_or_else(invalid)?;
            for edit in changes {
                let a = offset(&self.text, cursor(&edit["start"])?).ok_or_else(invalid)?;
                let b = offset(&self.text, cursor(&edit["end"])?).ok_or_else(invalid)?;
                let text = edit["text"].as_str().ok_or_else(invalid)?;
                if a > b || self.text.len() - (b - a) + text.len() > FILE_LIMIT {
                    return Err(invalid());
                }
                self.text.replace_range(a..b, text);
            }
        }
        self.revision = revision;
        let now = Instant::now();
        self.last = Some(now);
        self.first.get_or_insert(now);
        Ok(())
    }

    fn due(&self) -> Instant {
        match (self.first, self.last) {
            (Some(a), Some(b)) => {
                (a + Duration::from_millis(500)).min(b + Duration::from_millis(120))
            }
            _ => Instant::now(),
        }
    }
}

#[derive(Default)]
struct Documents(HashMap<u64, Buffer>);
impl Documents {
    fn included(&self, target: &Value) -> Option<&str> {
        self.0
            .values()
            .find(|b| {
                b.path == target["path"] && b.remote == target["remote"] && b.revision != u64::MAX
            })
            .map(|b| b.text.as_str())
    }

    fn update(&mut self, mut p: Value, open: bool) -> Result<(), RpcError> {
        let id = number(&p["document"])?;
        let mut doc = self.0.remove(&id).unwrap_or(Buffer {
            text: String::new(),
            path: Value::Null,
            remote: Value::Null,
            revision: 0,
            last: None,
            first: None,
        });
        if open {
            if !p["text"].is_string() {
                return Err(invalid());
            }
            doc.path = p["path"].take();
            doc.remote = p["remote"].take();
            if !doc.remote.is_null()
                && (!doc.path.is_null()
                    || !doc.remote["host"].as_str().is_some_and(|h| !h.is_empty())
                    || !doc.remote["path"].as_str().is_some_and(|p| {
                        p.starts_with('/') && !p.contains('\0') && !p.split('/').any(|s| s == "..")
                    }))
            {
                return Err(invalid());
            }
            if !doc.path.is_null()
                && !doc
                    .path
                    .as_str()
                    .is_some_and(|v| Path::new(v).is_absolute() && !v.contains('\0'))
            {
                return Err(invalid());
            }
        }
        if self.0.len() >= 64 {
            return Err(excessive());
        }
        let result = doc.change(&mut p).and_then(|()| {
            let used = self.0.values().map(|b| b.text.len()).sum::<usize>();
            (used + doc.text.len() <= 64 << 20)
                .then_some(())
                .ok_or_else(excessive)
        });
        if let Err(e) = result {
            if !open {
                // Ignore incremental edits until a complete replacement restores synchronisation.
                doc.revision = u64::MAX;
                doc.text = String::new();
                self.0.insert(id, doc);
            }
            return Err(e);
        }
        if open {
            doc.last = None;
            doc.first = None;
        }
        self.0.insert(id, doc);
        Ok(())
    }
}

#[test]
fn remote_import_uses_only_the_same_hosts_buffer() {
    let mut docs = Documents::default();
    let path = Path::new("/work/chapter.typ");
    let target = location(&json!("editor"), Some(path));
    for (id, host, text) in [
        (1, json!("other"), "wrong"),
        (2, json!("editor"), "unsaved"),
    ] {
        let mut p = location(&host, Some(path));
        p["document"] = json!(id);
        p["revision"] = json!(1);
        p["text"] = json!(text);
        docs.update(p, true).unwrap();
        assert_eq!(docs.included(&target), (id == 2).then_some("unsaved"));
    }
    assert_eq!(docs.included(&location(&Value::Null, Some(path))), None);
}
