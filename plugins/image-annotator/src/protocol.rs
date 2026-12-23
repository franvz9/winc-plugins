//! Winc document view v1 negotiation, wire values and session ownership.
//!
//! An arrow uses {"kind":"arrow","from":[x,y],"to":[x,y],"color":colour,
//! "width":width,"opacity":opacity}. A plain line keeps kind "line".
//! winc/releaseView takes a view and an optional snapshot. Omitting snapshot
//! releases the whole view. Each image view holds one live snapshot.
//!
//! winc/save supplies saveToken and output {token, path, remote, maxBytes}.
//! Only output.path is written. This plugin never calls winc/writeFile.
//! The reply contains version, token from output and bytes. winc/saveFinished
//! confirms the staged version after Winc writes the destination.

use crate::draw;
use crate::history::{History, Kind, MIB, Mark};
use crate::lettering;
use crate::raster::{self, Image};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use winc_plugin::{
    Call, Cancel, Fault, Handler, Host, Lease, Plan, ReleaseView, Reply, RpcError, has, wire,
};

const MAX: u64 = 9_007_199_254_740_991;
pub const PAGE: &str = "annotate";
pub const NODE: &str = "image";
pub const FORMATS: [&str; 2] = ["rgbaFile", "rgbaBase64"];
pub const REQUESTS: [&str; 6] = [
    "winc/viewLayout",
    "winc/viewTile",
    "winc/viewLayer",
    "winc/viewEdit",
    "winc/save",
    "winc/revert",
];

pub fn fault_key(fault: Fault) -> &'static str {
    match fault {
        Fault::Method => "unsupported",
        Fault::Invalid | Fault::Readonly => "invalid",
        Fault::Limit => "limit",
        Fault::Stale => "conflict",
        Fault::Busy => "busy",
        Fault::Target => "location",
        Fault::Failed => "failed",
        Fault::Cancelled => "cancelled",
    }
}

fn tools() -> Value {
    json!([
        {"kind":"select"},
        {"kind":"pen","color":"#2563eb","width":2},
        {"kind":"highlighter","color":"#facc15","width":14,"opacity":0.4},
        {"kind":"line","color":"#dc2626","width":2},
        {"kind":"arrow","color":"#dc2626","width":2},
        {"kind":"rectangle","color":"#dc2626","width":2},
        {"kind":"ellipse","color":"#dc2626","width":2},
        {"kind":"text","color":"#111827","fontSize":14},
        {"kind":"eraser"},
    ])
}

/// Sizes the plugin enforces, lowered by the limits Winc advertises.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub page_side: u64,
    pub pixel_side: u64,
    pub tile_side: u64,
    pub inline_tile_side: u64,
    pub layer_bytes: u64,
    pub page_objects: u64,
    pub stroke_points: u64,
    pub text_box_characters: u64,
    pub file_bytes: u64,
}

pub const LIMITS: Limits = Limits {
    page_side: 1_000_000,
    pixel_side: 131_072,
    tile_side: 512,
    inline_tile_side: 256,
    layer_bytes: 524_288,
    page_objects: 2048,
    stroke_points: 4096,
    text_box_characters: 10_000,
    file_bytes: 256 * MIB,
};

fn invalid() -> RpcError {
    Fault::Invalid.into()
}

fn limit() -> RpcError {
    Fault::Limit.into()
}

fn conflict() -> RpcError {
    Fault::Stale.into()
}

fn target() -> RpcError {
    Fault::Target.into()
}

fn require(condition: bool) -> Result<(), RpcError> {
    if condition { Ok(()) } else { Err(invalid()) }
}

fn integer(value: &Value, minimum: u64) -> Result<u64, RpcError> {
    value
        .as_u64()
        .filter(|n| (minimum..=MAX).contains(n))
        .ok_or_else(invalid)
}

fn real(value: &Value, low: f64, high: f64) -> Result<f64, RpcError> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .filter(|v| v.is_finite() && low <= *v && *v <= high),
        _ => None,
    }
    .ok_or_else(invalid)
}

/// The next version number, which must stay a safe integer.
fn bump(version: u64) -> Result<u64, RpcError> {
    integer(&Value::from(version + 1), 0)
}

fn any_real(value: &Value) -> Result<f64, RpcError> {
    real(value, -(MAX as f64), MAX as f64)
}

fn array(value: &Value, count: usize) -> Result<&Vec<Value>, RpcError> {
    value
        .as_array()
        .filter(|a| a.len() == count)
        .ok_or_else(invalid)
}

/// Where a document lives.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Loc {
    Local(PathBuf),
    Remote(String, String),
}

impl Loc {
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path),
            Self::Remote(..) => None,
        }
    }
}

fn local_path(value: &Value) -> Result<PathBuf, RpcError> {
    let text = value
        .as_str()
        .filter(|t| !t.contains('\0'))
        .ok_or_else(target)?;
    let path = PathBuf::from(text);
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(target());
    }
    Ok(path)
}

fn location(value: &Value) -> Result<Loc, RpcError> {
    let remote = value.get("remote").ok_or_else(invalid)?;
    if remote.is_null() {
        return Ok(Loc::Local(local_path(
            value.get("path").unwrap_or(&Value::Null),
        )?));
    }
    let host = remote["host"].as_str().ok_or_else(invalid)?;
    let path = remote["path"].as_str().ok_or_else(invalid)?;
    require(
        value["path"].is_null()
            && !host.is_empty()
            && path.starts_with('/')
            && !path.split('/').any(|s| s == "..")
            && !host.contains('\0')
            && !path.contains('\0'),
    )?;
    Ok(Loc::Remote(host.to_owned(), path.to_owned()))
}

fn lease(handle: &Value) -> Result<Lease, RpcError> {
    let token = integer(&handle["token"], 0)?;
    require(handle.get("remote").is_some_and(Value::is_null))?;
    Ok(Lease {
        token,
        path: local_path(handle.get("path").unwrap_or(&Value::Null))?,
    })
}

/// A JSON number that is an integer when the value is integral.
fn num(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn encode(mark: &Mark) -> Value {
    let mut obj = json!({
        "id": mark.identifier,
        "kind": mark.kind.name(),
        "color": mark.colour,
        "opacity": num(mark.opacity),
    });
    if let Some(rect) = mark.rect {
        obj["rect"] = Value::Array(rect.iter().map(|v| num(*v)).collect());
    } else if matches!(mark.kind, Kind::Line | Kind::Arrow) {
        obj["from"] = json!([num(mark.points[0].0), num(mark.points[0].1)]);
        obj["to"] = json!([num(mark.points[1].0), num(mark.points[1].1)]);
    } else {
        obj["points"] = Value::Array(
            mark.points
                .iter()
                .map(|(x, y, p)| json!([num(*x), num(*y), p.map_or(Value::Null, num)]))
                .collect(),
        );
    }
    if mark.kind == Kind::Text {
        obj["text"] = json!(mark.text);
        obj["fontSize"] = num(mark.size);
    } else {
        obj["width"] = num(mark.width);
    }
    obj
}

fn byte_count(value: &Value) -> u64 {
    serde_json::to_vec(value).map_or(0, |v| v.len() as u64)
}

fn is_colour(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_mark(obj: &Value, limits: &Limits, cancel: &Cancel) -> Result<Mark, RpcError> {
    let kind_name = obj["kind"].as_str().ok_or_else(invalid)?;
    let colour = obj["color"].as_str().ok_or_else(invalid)?;
    require(is_colour(colour))?;
    let mut mark = Mark {
        kind: Kind::Pen,
        colour: colour.to_owned(),
        opacity: real(&obj["opacity"], 0.0, 1.0)?,
        width: 0.0,
        points: Vec::new(),
        rect: None,
        text: String::new(),
        chars: 0,
        size: 0.0,
        identifier: String::new(),
    };
    let kind = Kind::parse(kind_name);
    if kind != Some(Kind::Text) {
        mark.width = real(&obj["width"], 0.25, 200.0)?;
    }
    match kind {
        Some(found @ (Kind::Pen | Kind::Highlighter)) => {
            mark.kind = found;
            let points = obj["points"]
                .as_array()
                .filter(|p| !p.is_empty())
                .ok_or_else(invalid)?;
            if points.len() as u64 > limits.stroke_points {
                return Err(limit());
            }
            for point in points {
                let point = array(point, 3)?;
                let pressure = match &point[2] {
                    Value::Null => None,
                    other => Some(real(other, 0.0, 1.0)?),
                };
                mark.points
                    .push((any_real(&point[0])?, any_real(&point[1])?, pressure));
            }
        }
        Some(found @ (Kind::Line | Kind::Arrow)) => {
            mark.kind = found;
            for end in ["from", "to"] {
                let point = array(&obj[end], 2)?;
                mark.points
                    .push((any_real(&point[0])?, any_real(&point[1])?, None));
            }
        }
        Some(found) => {
            mark.kind = found;
            let rect = array(&obj["rect"], 4)?;
            let mut values = [0.0; 4];
            for (slot, value) in values.iter_mut().zip(rect) {
                *slot = any_real(value)?;
            }
            mark.rect = Some(values);
            if found == Kind::Text {
                let text = obj["text"].as_str().ok_or_else(invalid)?;
                require(!text.is_empty() && !text.contains('\0'))?;
                mark.chars = text.chars().count();
                if mark.chars as u64 > limits.text_box_characters {
                    return Err(limit());
                }
                mark.text = text.to_owned();
                mark.size = real(&obj["fontSize"], 4.0, 512.0)?;
            }
        }
        None => return Err(invalid()),
    }
    if byte_count(&encode(&mark)) + 128 > limits.layer_bytes {
        return Err(limit());
    }
    if mark.kind == Kind::Text {
        lettering::layout(&mark, cancel)?;
    }
    Ok(mark)
}

fn status(history: &History) -> Value {
    json!({"version":history.version,"canUndo":history.can_undo(),"canRedo":history.can_redo()})
}

struct Pending {
    token: u64,
    version: u64,
    position: u64,
    destination: Loc,
    origin: Loc,
}

struct Mount {
    tab: u64,
    snapshot: u64,
    image: Image,
    history: History,
    pending: Option<Pending>,
    warned: bool,
}

impl Mount {
    fn layout(&self) -> Value {
        let mut value = json!({
            "pages": [{"width": self.image.width, "height": self.image.height}],
            "features": ["annotations"],
            "readOnly": false,
        });
        merge(&mut value, status(&self.history));
        value
    }
}

fn merge(target: &mut Value, extra: Value) {
    if let (Some(target), Value::Object(extra)) = (target.as_object_mut(), extra) {
        target.extend(extra);
    }
}

#[derive(Default)]
struct State {
    formats: Vec<&'static str>,
    limits: Option<Limits>,
    tabs: std::collections::HashMap<u64, Loc>,
    views: std::collections::HashMap<u64, Mount>,
}

#[derive(Default)]
pub struct Plugin {
    state: Mutex<State>,
}

fn dirty(host: &Host, m: &Mount) {
    host.notify(
        "winc/setDirty",
        json!({"page":PAGE,"tab":m.tab,"version":m.history.version,"dirty":m.history.dirty()}),
    );
}

fn warn(host: &Host, m: &mut Mount) {
    host.notify("winc/notify", json!({"message":host.tr("flatten")}));
    m.warned = true;
}

impl State {
    fn limits(&self) -> Limits {
        self.limits.unwrap_or(LIMITS)
    }

    fn initialise(&mut self, params: &Value) -> Result<(), RpcError> {
        let caps = &params["capabilities"];
        let view = caps
            .get("documentView")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let listed = |name: &str, default: Value| caps.get(name).cloned().unwrap_or(default);
        if integer(&params["protocol"], 0)? != 1
            || integer(view.get("version").unwrap_or(&json!(0)), 0)? != 1
            || !has(view.get("features").unwrap_or(&json!([])), "annotations")
            || !has(&listed("nodes", json!(["documentView"])), "documentView")
            || !REQUESTS
                .iter()
                .all(|r| has(&listed("hostRequests", json!([])), r))
            || !has(&listed("events", json!([])), "winc/saveFinished")
        {
            return Ok(());
        }
        let advertised = view.get("limits").cloned().unwrap_or_else(|| json!({}));
        let pick = |name: &str, own: u64| -> Result<u64, RpcError> {
            Ok(own.min(integer(advertised.get(name).unwrap_or(&json!(own)), 1)?))
        };
        let limits = Limits {
            page_side: pick("pageSide", LIMITS.page_side)?,
            pixel_side: pick("pixelSide", LIMITS.pixel_side)?,
            tile_side: pick("tileSide", LIMITS.tile_side)?,
            inline_tile_side: pick("inlineTileSide", LIMITS.inline_tile_side)?,
            layer_bytes: pick("layerBytes", LIMITS.layer_bytes)?,
            page_objects: pick("pageObjects", LIMITS.page_objects)?,
            stroke_points: pick("strokePoints", LIMITS.stroke_points)?,
            text_box_characters: pick("textBoxCharacters", LIMITS.text_box_characters)?,
            file_bytes: pick("fileBytes", LIMITS.file_bytes)?,
        };
        let offered = view.get("formats").ok_or_else(invalid)?;
        self.limits = Some(limits);
        self.formats = FORMATS.into_iter().filter(|f| has(offered, f)).collect();
        Ok(())
    }

    fn opened(&mut self, host: &Host, p: &Value) -> Result<(), RpcError> {
        let tab = integer(&p["tab"], 0)?;
        require(p["page"] == PAGE && !self.tabs.contains_key(&tab))?;
        let nodes = if self.formats.is_empty() {
            json!([{"type":"text","tone":"error","text":host.tr("upgrade")}])
        } else {
            match location(p) {
                Ok(loc) => {
                    self.tabs.insert(tab, loc);
                    json!([{"type":"documentView","id":NODE,"version":1,"formats":self.formats,
                        "features":["annotations"],"tools":tools()}])
                }
                Err(_) => json!([{"type":"text","tone":"error","text":host.tr("location")}]),
            }
        };
        host.notify("winc/render", json!({"page":PAGE,"tab":tab,"nodes":nodes}));
        if self.tabs.contains_key(&tab) {
            host.notify(
                "winc/setDirty",
                json!({"page":PAGE,"tab":tab,"version":0,"dirty":false}),
            );
        }
        Ok(())
    }

    fn finished(&mut self, host: &Host, p: &Value) -> Result<(), RpcError> {
        require(p["page"] == PAGE && p["saved"].is_boolean())?;
        let tab = integer(&p["tab"], 0)?;
        let (token, version) = (integer(&p["token"], 0)?, integer(&p["version"], 0)?);
        let saved = p["saved"] == true;
        let found = self.views.values_mut().find(|m| {
            m.tab == tab
                && m.pending
                    .as_ref()
                    .is_some_and(|d| d.token == token && d.version == version)
        });
        let Some(m) = found else { return Ok(()) };
        let pending = m.pending.take().expect("a pending save was matched");
        let current = self.tabs.get(&tab).cloned().ok_or_else(invalid)?;
        if saved && (current == pending.origin || current == pending.destination) {
            m.history.saved = pending.position;
            self.tabs.insert(tab, pending.destination);
        }
        dirty(host, m);
        Ok(())
    }

    fn output_guard(&self, destination: Option<&Loc>) -> Vec<PathBuf> {
        let pending = self
            .views
            .values()
            .filter_map(|m| m.pending.as_ref())
            .map(|d| &d.destination);
        self.tabs
            .values()
            .chain(pending)
            .chain(destination)
            .filter_map(Loc::path)
            .map(Path::to_path_buf)
            .collect()
    }

    fn mount(&mut self, host: &Host, p: &Value, cancel: &Cancel, old: Option<u64>) -> Reply {
        let limits = self.limits();
        let view = integer(&p["view"], 0)?;
        let snapshot = integer(&p["snapshot"], 0)?;
        let tab = integer(&p["tab"], 0)?;
        if p["page"] != PAGE || !self.tabs.contains_key(&tab) {
            return Err(conflict());
        }
        let (content, version) = match old.map(|v| &self.views[&v]) {
            None => {
                let source = &p["input"];
                require(p["id"] == NODE && source["kind"] == "file")?;
                if location(source)? != self.tabs[&tab]
                    || self.views.contains_key(&view)
                    || self.views.values().any(|m| m.tab == tab)
                {
                    return Err(conflict());
                }
                if self.views.len() >= 8 {
                    return Err(limit());
                }
                (&source["content"], 0)
            }
            Some(previous) => {
                if previous.pending.is_some() || snapshot == previous.snapshot {
                    return Err(conflict());
                }
                if (p.get("path").is_some() || p.get("remote").is_some())
                    && location(p)? != self.tabs[&tab]
                {
                    return Err(conflict());
                }
                (&p["content"], bump(previous.history.version)?)
            }
        };
        let count = integer(&content["bytes"], 0)?;
        if count > limits.file_bytes {
            return Err(limit());
        }
        let used: u64 = self
            .views
            .iter()
            .filter(|(key, _)| Some(**key) != old)
            .map(|(_, m)| m.image.pixels())
            .sum();
        let available = (32 * MIB).saturating_sub(used);
        let data = lease(content)?.read(count, cancel)?;
        let image = raster::decode(&data, available, cancel)?;
        drop(data);
        if u64::from(image.width.max(image.height)) > limits.page_side {
            return Err(limit());
        }
        cancel.check()?;
        let size = image.size();
        let mount = Mount {
            tab,
            snapshot,
            image,
            history: History::new(size, version),
            pending: None,
            warned: false,
        };
        let layout = mount.layout();
        self.views.insert(view, mount);
        if old.is_some() {
            dirty(host, &self.views[&view]);
        }
        Ok(layout)
    }

    fn tile(&self, m: &Mount, p: &Value, cancel: &Cancel) -> Reply {
        let limits = self.limits();
        require(integer(&p["index"], 0)? == 0)?;
        let size = array(&p["size"], 2)?;
        let size = (integer(&size[0], 1)?, integer(&size[1], 1)?);
        let rect = array(&p["rect"], 4)?;
        let (x, y, w, h) = (
            integer(&rect[0], 0)?,
            integer(&rect[1], 0)?,
            integer(&rect[2], 0)?,
            integer(&rect[3], 0)?,
        );
        require(w != 0 && h != 0 && x + w <= size.0 && y + h <= size.1)?;
        require(real(&p["scale"], -(MAX as f64), MAX as f64)? > 0.0)?;
        require(real(&p["devicePixelRatio"], -(MAX as f64), MAX as f64)? > 0.0)?;
        let format = p["format"]
            .as_str()
            .filter(|f| self.formats.contains(f))
            .ok_or_else(invalid)?;
        let side = if format == "rgbaFile" {
            limits.tile_side
        } else {
            limits.inline_tile_side
        };
        if size.0.max(size.1) > limits.pixel_side || w.max(h) > side {
            return Err(limit());
        }
        let data = raster::tile(
            &m.image,
            size,
            (x as u32, y as u32, w as u32, h as u32),
            cancel,
        )?;
        cancel.check()?;
        if format == "rgbaBase64" {
            return Ok(json!({"data": wire::encode(&data)}));
        }
        let output = lease(&p["target"])?;
        let guard = self.output_guard(None);
        let protected: Vec<&Path> = guard.iter().map(PathBuf::as_path).collect();
        let bytes = output.write_all(&data, &protected, true, cancel)?;
        cancel.check()?;
        Ok(json!({"token": output.token, "bytes": bytes}))
    }

    fn layer(&self, m: &Mount, p: &Value) -> Reply {
        let limits = self.limits();
        require(integer(&p["index"], 0)? == 0 && p["kind"] == "objects")?;
        let marks = &m.history.current().marks;
        let mut offset = integer(&p["start"], 0)? as usize;
        require(offset <= marks.len())?;
        let mut objects = Vec::new();
        let mut remaining = limits.layer_bytes as i64 - 96;
        for mark in &marks[offset..] {
            let obj = encode(mark);
            remaining -= byte_count(&obj) as i64 + 1;
            if remaining < 0 {
                if objects.is_empty() {
                    return Err(limit());
                }
                break;
            }
            objects.push(obj);
            offset += 1;
        }
        let next = if offset < marks.len() {
            json!(offset)
        } else {
            Value::Null
        };
        Ok(json!({"version": m.history.version, "objects": objects, "next": next}))
    }

    fn edit(&mut self, host: &Host, view: u64, p: &Value, cancel: &Cancel) -> Reply {
        let limits = self.limits();
        let m = self.views.get_mut(&view).ok_or_else(conflict)?;
        let sequence = integer(&p["sequence"], 0)?;
        bump(m.history.version)?;
        let op = &p["operation"];
        let kind = op["kind"].as_str().ok_or_else(invalid)?;
        let (mut removed, mut changed) = (Value::Array(Vec::new()), Vec::new());
        match kind {
            "undo" => m.history.undo()?,
            "redo" => m.history.redo()?,
            _ => {
                require(integer(&op["index"], 0)? == 0)?;
                if kind == "add" || kind == "replace" {
                    let mark = parse_mark(&op["object"], &limits, cancel)?;
                    cancel.check()?;
                    if kind == "add" {
                        if m.history.current().marks.len() as u64 >= limits.page_objects {
                            return Err(limit());
                        }
                        changed = m.history.add(mark)?;
                    } else {
                        require(op.get("id").is_some())?;
                        let ids = identifiers(&json!([op["id"]]))?;
                        let replacement = |item: &Mark| Mark {
                            identifier: item.identifier.clone(),
                            ..mark.clone()
                        };
                        changed = m.history.modify(&ids, Some(&replacement))?;
                    }
                } else {
                    let list = &op["ids"];
                    let names = identifiers(list)?;
                    require(list.as_array().is_some_and(|a| a.len() == names.len()))?;
                    if kind == "move" {
                        let (dx, dy) = (any_real(&op["dx"])?, any_real(&op["dy"])?);
                        let shift = |item: &Mark| item.moved(dx, dy);
                        changed = m.history.modify(&names, Some(&shift))?;
                    } else {
                        require(kind == "remove")?;
                        m.history.modify(&names, None)?;
                        removed = list.clone();
                    }
                }
            }
        }
        if m.history.dirty() && !m.warned {
            warn(host, m);
        }
        let mut result = json!({"sequence": sequence, "dirty": m.history.dirty()});
        merge(&mut result, status(&m.history));
        if matches!(kind, "undo" | "redo")
            || changed.iter().map(|i| i.cost()).sum::<u64>() > limits.layer_bytes
        {
            result["invalidate"] = json!([0]);
        } else {
            let put: Vec<Value> = changed.iter().map(|i| encode(i)).collect();
            result["changes"] = json!([{"index": 0, "remove": removed, "put": put}]);
        }
        Ok(result)
    }

    fn save(&mut self, host: &Host, view: u64, p: &Value, cancel: &Cancel) -> Reply {
        let limits = self.limits();
        if self.views[&view].pending.is_some() {
            return Err(conflict());
        }
        let destination = location(p)?;
        require(p["saveToken"].as_str().is_some_and(|t| !t.is_empty()))?;
        let handle = &p["output"];
        let cap = integer(&handle["maxBytes"], 1)?.min(limits.file_bytes);
        let guard = self.output_guard(Some(&destination));
        let protected: Vec<&Path> = guard.iter().map(PathBuf::as_path).collect();
        let m = self.views.get_mut(&view).expect("the view was looked up");
        warn(host, m);
        let output = lease(handle)?;
        let mut stream = output.open_output(&protected, cap, cancel, false)?;
        draw::flatten(&m.image, &m.history.current().marks, &mut stream, cancel)?;
        let bytes = stream.finish()?;
        cancel.check()?;
        let origin = self.tabs.get(&m.tab).cloned().ok_or_else(invalid)?;
        m.pending = Some(Pending {
            token: output.token,
            version: m.history.version,
            position: m.history.current().number,
            destination,
            origin,
        });
        Ok(json!({"version": m.history.version, "token": output.token, "bytes": bytes}))
    }

    fn release(&mut self, view: u64) {
        self.views.remove(&view);
    }

    fn event(&mut self, host: &Host, method: &str, p: &Value) -> Result<(), RpcError> {
        match method {
            "winc/initialize" => self.initialise(p)?,
            "winc/pageOpened" => self.opened(host, p)?,
            "winc/saveFinished" => self.finished(host, p)?,
            "winc/releaseView" => {
                let release = ReleaseView::parse(p)?;
                if self
                    .views
                    .get(&release.view)
                    .is_some_and(|m| release.covers(m.snapshot))
                {
                    self.release(release.view);
                }
            }
            "winc/pageClosed" | "winc/pageMoved" if p["page"] == PAGE => {
                let tab = integer(&p["tab"], 0)?;
                if method == "winc/pageClosed" {
                    self.tabs.remove(&tab);
                    self.views.retain(|_, m| m.tab != tab);
                } else if let Some(known) = self.tabs.get_mut(&tab) {
                    *known = location(p)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn request(&mut self, host: &Host, call: &mut Call) -> Reply {
        let method = call.method.clone();
        let p = std::mem::take(&mut call.params);
        let cancel = call.cancel.clone();
        if method == "winc/viewLayout" {
            return self.mount(host, &p, &cancel, None);
        }
        let view = integer(&p["view"], 0)?;
        let Some(m) = self.views.get(&view) else {
            return Err(conflict());
        };
        if method != "winc/revert" && m.snapshot != integer(&p["snapshot"], 0)? {
            return Err(conflict());
        }
        if method == "winc/viewTile" {
            return self.tile(m, &p, &cancel);
        }
        if integer(&p["version"], 0)? != m.history.version {
            return Err(conflict());
        }
        if method == "winc/viewLayer" {
            return self.layer(m, &p);
        }
        if method == "winc/viewEdit" {
            let result = self.edit(host, view, &p, &cancel)?;
            let m = &self.views[&view];
            call.then_notify(
                "winc/setDirty",
                json!({"page":PAGE,"tab":m.tab,"version":m.history.version,"dirty":m.history.dirty()}),
            );
            return Ok(result);
        }
        if integer(&p["tab"], 0)? != m.tab || p["page"] != PAGE {
            return Err(conflict());
        }
        if method == "winc/save" {
            return self.save(host, view, &p, &cancel);
        }
        self.mount(host, &p, &cancel, Some(view))
    }
}

/// The set of mark names in a JSON list. Names that are not strings never match a mark.
fn identifiers(list: &Value) -> Result<HashSet<String>, RpcError> {
    let items = list.as_array().ok_or_else(invalid)?;
    let mut names = HashSet::new();
    for item in items {
        match item {
            Value::String(name) => {
                names.insert(name.clone());
            }
            Value::Array(_) | Value::Object(_) => return Err(invalid()),
            other => {
                names.insert(format!("\0{other}"));
            }
        }
    }
    Ok(names)
}

impl Handler for Plugin {
    fn notify(&self, host: &Host, method: &str, params: Value) {
        let _ = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event(host, method, &params);
    }

    fn request(&self, host: &Host, call: &mut Call) -> Reply {
        if !REQUESTS.contains(&call.method.as_str()) {
            return Err(Fault::Method.into());
        }
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .request(host, call)
    }

    fn plan(&self, method: &str) -> Plan {
        let (group, credit) = match method {
            "winc/viewTile" => ("tiles", 4),
            "winc/viewLayer" => ("layers", 2),
            _ => ("other", 16),
        };
        Plan {
            group,
            credit,
            ..Plan::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: Value) -> Result<Mark, RpcError> {
        parse_mark(&value, &LIMITS, &Cancel::default())
    }

    fn code(result: Result<Mark, RpcError>) -> i32 {
        result.err().map(|e| e.code()).unwrap()
    }

    #[test]
    fn marks_are_checked_for_shape_colour_range_and_size() {
        let line = json!({"kind":"line","color":"#aBc012","opacity":0.5,"width":3,"from":[1,2],"to":[3.5,4]});
        let mark = parse(line.clone()).unwrap();
        assert_eq!(encode(&mark)["to"], json!([3.5, 4]));
        for (key, value) in [
            ("color", json!("#12345")),
            ("opacity", json!(1.5)),
            ("width", json!(0.1)),
            ("from", json!([1])),
        ] {
            let mut bad = line.clone();
            bad[key] = value;
            assert_eq!(code(parse(bad)), Fault::Invalid.code());
        }
        let points: Vec<Value> = (0..4097).map(|i| json!([i, 0, null])).collect();
        let pen = json!({"kind":"pen","color":"#000000","opacity":1,"width":2,"points":points});
        assert_eq!(code(parse(pen)), Fault::Limit.code());
        let unknown = json!({"kind":"star","color":"#000000","opacity":1,"width":2});
        assert_eq!(code(parse(unknown)), Fault::Invalid.code());
    }

    #[test]
    fn locations_must_be_absolute_and_free_of_parent_steps() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(matches!(
            location(&json!({"path":format!("{root}a/b.png"),"remote":null})),
            Ok(Loc::Local(_))
        ));
        assert_eq!(
            location(&json!({"path":format!("{root}a/../b.png"),"remote":null}))
                .err()
                .unwrap()
                .code(),
            Fault::Target.code()
        );
        assert_eq!(
            location(&json!({"path":"b.png","remote":null}))
                .err()
                .unwrap()
                .code(),
            Fault::Target.code()
        );
        let remote = json!({"path":null,"remote":{"host":"box","path":"/srv/b.png"}});
        assert_eq!(
            location(&remote).unwrap(),
            Loc::Remote("box".into(), "/srv/b.png".into())
        );
        let escaping = json!({"path":null,"remote":{"host":"box","path":"/srv/../b.png"}});
        assert_eq!(
            location(&escaping).err().unwrap().code(),
            Fault::Invalid.code()
        );
    }
}
