//! Winc file pages, document views and staged saves.
//!
//! A view is one open PDF with its edit history. Tiles and text layers come from a worker
//! process that holds the document, and saving runs in a second worker so that drawing
//! continues meanwhile. The history stays in this process, so a worker that crashes or grows
//! too large loses nothing.

mod chunk;
mod edit;
pub mod selftest;
mod server;

use crate::model::{Failure, Held, History, Mark, Res, bound, current, integer, require};
use crate::native;
use crate::text::TextData;
use crate::worker::{Output, Worker};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use winc_plugin::{
    Cancel, Fault, FileMount, Host, Location, Messages, ReleaseView, Revert, SaveFinished,
    SaveRequest, TileRequest, Tiles, ViewCaps,
};

pub use server::serve;

const PAGE: &str = "pdf";
const NODE: &str = "output";
const FORMATS: [&str; 2] = ["rgbaFile", "rgbaBase64"];
const FEATURES: [&str; 3] = ["text", "links", "annotations"];
const SOURCES: u64 = 512 << 20;
const HISTORIES: i64 = 32 << 20;

/// The limits Winc may lower.
#[derive(Clone, Debug)]
pub struct Limits {
    pub pages: u64,
    pub page_side: u64,
    pub pixel_side: u64,
    pub tile_side: u64,
    pub inline_tile_side: u64,
    pub layer_bytes: u64,
    pub page_text_bytes: u64,
    pub page_clusters: u64,
    pub page_links: u64,
    pub page_objects: u64,
    pub stroke_points: u64,
    pub text_box_characters: u64,
    pub file_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pages: 4096,
            page_side: 1_000_000,
            pixel_side: 131072,
            tile_side: 512,
            inline_tile_side: 256,
            layer_bytes: 524288,
            page_text_bytes: 262144,
            page_clusters: 65536,
            page_links: 4096,
            page_objects: 2048,
            stroke_points: 4096,
            text_box_characters: 10000,
            file_bytes: 268_435_456,
        }
    }
}

impl Limits {
    fn negotiated(caps: &ViewCaps) -> Self {
        let defaults = Self::default();
        Self {
            pages: caps.limit("pages", defaults.pages),
            page_side: caps.limit("pageSide", defaults.page_side),
            pixel_side: caps.limit("pixelSide", defaults.pixel_side),
            tile_side: caps.limit("tileSide", defaults.tile_side),
            inline_tile_side: caps.limit("inlineTileSide", defaults.inline_tile_side),
            layer_bytes: caps.limit("layerBytes", defaults.layer_bytes),
            page_text_bytes: caps.limit("pageTextBytes", defaults.page_text_bytes),
            page_clusters: caps.limit("pageClusters", defaults.page_clusters),
            page_links: caps.limit("pageLinks", defaults.page_links),
            page_objects: caps.limit("pageObjects", defaults.page_objects),
            stroke_points: caps.limit("strokePoints", defaults.stroke_points),
            text_box_characters: caps.limit("textBoxCharacters", defaults.text_box_characters),
            file_bytes: caps.limit("fileBytes", defaults.file_bytes),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({"pages":self.pages,"pageSide":self.page_side,"pixelSide":self.pixel_side,
            "tileSide":self.tile_side,"inlineTileSide":self.inline_tile_side,
            "layerBytes":self.layer_bytes,"pageTextBytes":self.page_text_bytes,
            "pageClusters":self.page_clusters,"pageLinks":self.page_links,
            "pageObjects":self.page_objects,"strokePoints":self.stroke_points,
            "textBoxCharacters":self.text_box_characters,"fileBytes":self.file_bytes})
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
        {"kind":"eraser"}
    ])
}

fn fault_key(fault: Fault) -> &'static str {
    match fault {
        Fault::Method => "unsupported",
        Fault::Invalid | Fault::Target => "invalid",
        Fault::Limit => "limit",
        Fault::Stale => "changed",
        Fault::Readonly => "readonly",
        Fault::Busy => "busy",
        Fault::Failed => "failed",
        Fault::Cancelled => "cancelled",
    }
}

/// The message tables, with the fonts of this platform named in the font message.
pub fn messages() -> Messages {
    let fonts = |separator: &str| crate::fonts::families().join(separator);
    let en = include_str!("../../locales/en-US.json").replace("{fonts}", &fonts(", "));
    let zh = include_str!("../../locales/zh-CN.json").replace("{fonts}", &fonts("、"));
    Messages::new(&[("en-US", &en), ("zh-CN", &zh)], fault_key)
}

/// A notification to send after a reply.
pub type Note = (&'static str, Value);

struct Saving {
    version: i64,
    token: u64,
    position: i64,
    destination: Location,
    original: Location,
}

struct Session {
    serial: u64,
    tab: u64,
    snapshot: Option<u64>,
    source: Arc<Vec<u8>>,
    sizes: Vec<[f64; 2]>,
    features: Vec<String>,
    readonly: bool,
    history: History,
    saving: Option<Saving>,
}

impl Session {
    fn state(&self) -> Value {
        json!({"version":self.history.version,"canUndo":self.history.can_undo(),"canRedo":self.history.can_redo()})
    }

    fn dirty(&self) -> Note {
        (
            "winc/setDirty",
            json!({"page":PAGE,"tab":self.tab,"dirty":self.history.dirty(),"version":self.history.version}),
        )
    }

    fn index(&self, p: &Value) -> Res<usize> {
        let index = integer(&p["index"])? as usize;
        require(index < self.sizes.len())?;
        Ok(index)
    }

    fn version(&self, p: &Value) -> Res<()> {
        current(integer(&p["version"])? as i64 == self.history.version)
    }

    fn costs(&self) -> i64 {
        self.history.cost + self.history.log_size
    }
}

/// A page text layer with its scalars, kept for the next chunk request: session, page, start.
type Continuation = (u64, usize, usize, Arc<(TextData, Vec<char>)>);

#[derive(Default)]
struct State {
    caps: Option<ViewCaps>,
    features: Vec<String>,
    limits: Limits,
    tabs: HashMap<u64, Location>,
    views: HashMap<u64, Session>,
    /// The staging file and destination of the save in progress.
    output: Vec<PathBuf>,
    /// The text layer of the page whose next chunk was announced: session, page, start.
    continuation: Option<Continuation>,
    serial: u64,
}

impl State {
    /// The files of open documents and pending save destinations.
    fn session(&self, view: u64) -> Res<&Session> {
        self.views.get(&view).ok_or(Failure::Stale)
    }

    fn protected(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = Vec::new();
        paths.extend(
            self.tabs
                .values()
                .filter_map(|l| l.local().map(PathBuf::from)),
        );
        for session in self.views.values() {
            if let Some(path) = session
                .saving
                .as_ref()
                .and_then(|s| s.destination.local().map(PathBuf::from))
            {
                paths.push(path);
            }
        }
        paths
    }

    /// Forgets the snapshot of a session and returns its source for the workers to drop.
    fn drop_snapshot(&mut self, view: u64) -> Option<Arc<Vec<u8>>> {
        let session = self.views.get_mut(&view)?;
        if self
            .continuation
            .as_ref()
            .is_some_and(|c| c.0 == session.serial)
        {
            self.continuation = None;
        }
        session.snapshot = None;
        Some(session.source.clone())
    }
}

pub struct Protocol {
    host: Host,
    state: Mutex<State>,
    worker: Worker,
    renderer: Worker,
    tiles: Tiles,
}

fn location(p: &Value) -> Res<Location> {
    Location::parse(p).map_err(Failure::from)
}

impl Protocol {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            state: Mutex::new(State::default()),
            worker: Worker::new(),
            renderer: Worker::new(),
            tiles: Tiles::default(),
        }
    }

    pub fn close(&self) {
        self.state.held().continuation = None;
        self.worker.close();
        self.renderer.close();
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.held()
    }

    fn release_workers(&self, source: Option<Arc<Vec<u8>>>) {
        if let Some(source) = source {
            self.worker.release(&source);
            self.renderer.release(&source);
        }
    }

    /// Handles a notification. A malformed one is ignored.
    pub fn notice(&self, method: &str, p: &Value) -> Vec<Note> {
        self.try_notice(method, p).unwrap_or_default()
    }

    fn try_notice(&self, method: &str, p: &Value) -> Res<Vec<Note>> {
        match method {
            "winc/initialize" => {
                let init = self.host.init();
                let caps = ViewCaps::negotiate(&init, &FORMATS, &FEATURES, None);
                let mut state = self.state();
                match caps {
                    Some(caps) => {
                        let mut features = caps.features.clone();
                        if features.iter().any(|f| f == "links")
                            && !features.iter().any(|f| f == "text")
                        {
                            features.retain(|f| f != "links");
                        }
                        state.limits = Limits::negotiated(&caps);
                        state.features = features;
                        state.caps = Some(caps);
                    }
                    None => {
                        state.features.clear();
                        state.caps = None;
                    }
                }
                return Ok(Vec::new());
            }
            "winc/releaseView" => {
                let release = ReleaseView::parse(p)?;
                let mut source = None;
                {
                    let mut state = self.state();
                    let Some(live) = state.views.get(&release.view).map(|s| s.snapshot) else {
                        return Ok(Vec::new());
                    };
                    if release.snapshot.is_none() {
                        source = state.drop_snapshot(release.view);
                        state.views.remove(&release.view);
                    } else if live.is_some_and(|s| release.covers(s)) {
                        source = state.drop_snapshot(release.view);
                        let session = state.session(release.view)?;
                        if !session.history.dirty() && session.saving.is_none() {
                            state.views.remove(&release.view);
                        }
                    }
                }
                self.release_workers(source);
                return Ok(Vec::new());
            }
            "winc/pageOpened" | "winc/pageClosed" | "winc/pageMoved" | "winc/saveFinished" => {}
            _ => return Ok(Vec::new()),
        }
        require(p["page"] == PAGE)?;
        let tab = integer(&p["tab"])?;
        match method {
            "winc/pageOpened" => self.opened(tab, p),
            _ => self.changed(method, tab, p),
        }
    }

    fn opened(&self, tab: u64, p: &Value) -> Res<Vec<Note>> {
        let mut state = self.state();
        require(!state.tabs.contains_key(&tab))?;
        let present = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(native::present))
            .unwrap_or(false);
        let mut reason = None;
        if !present {
            reason = Some("missing");
        } else if state.caps.is_none() {
            reason = Some("upgrade");
        } else {
            match location(p) {
                Ok(place) => {
                    state.tabs.insert(tab, place);
                }
                Err(_) => reason = Some("invalid"),
            }
        }
        let mut notes: Vec<Note> = Vec::new();
        let nodes = match (reason, &state.caps) {
            (Some(reason), _) => {
                json!([{"type":"text","tone":"error","text":self.host.tr(reason)}])
            }
            (None, Some(caps)) => {
                let mut node = json!({"type":"documentView","id":NODE,"version":1,"formats":caps.formats,
                    "features":state.features,"maxTileRequests":1});
                if state.features.iter().any(|f| f == "annotations") {
                    node["tools"] = tools();
                    notes.push((
                        "winc/setDirty",
                        json!({"page":PAGE,"tab":tab,"dirty":false,"version":0}),
                    ));
                }
                json!([node])
            }
            (None, None) => return Err(Failure::Failed),
        };
        notes.insert(
            0,
            ("winc/render", json!({"page":PAGE,"tab":tab,"nodes":nodes})),
        );
        Ok(notes)
    }

    fn changed(&self, method: &str, tab: u64, p: &Value) -> Res<Vec<Note>> {
        let mut sources = Vec::new();
        let mut notes = Vec::new();
        {
            let mut state = self.state();
            if !state.tabs.contains_key(&tab) {
                return Ok(Vec::new());
            }
            match method {
                "winc/pageMoved" => {
                    state.tabs.insert(tab, location(p)?);
                }
                "winc/pageClosed" => {
                    state.tabs.remove(&tab);
                    let views: Vec<u64> = state
                        .views
                        .iter()
                        .filter(|(_, s)| s.tab == tab)
                        .map(|(v, _)| *v)
                        .collect();
                    for view in views {
                        sources.extend(state.drop_snapshot(view));
                        state.views.remove(&view);
                    }
                }
                _ => {
                    let finished = SaveFinished::parse(p)?;
                    let views: Vec<u64> = state
                        .views
                        .iter()
                        .filter(|(_, s)| s.tab == tab && s.saving.is_some())
                        .map(|(v, _)| *v)
                        .collect();
                    if let Some(view) = views.into_iter().next() {
                        let place = state.tabs[&tab].clone();
                        let session = state.views.get_mut(&view).ok_or(Failure::Failed)?;
                        let saving = session.saving.as_ref().ok_or(Failure::Failed)?;
                        current(finished.confirms(saving.token, saving.version as u64))?;
                        let saving = session.saving.take().ok_or(Failure::Failed)?;
                        let confirmed = finished.saved
                            && (place == saving.original || place == saving.destination);
                        if confirmed {
                            session.history.saved = saving.position;
                        }
                        notes.push(session.dirty());
                        if confirmed {
                            state.tabs.insert(tab, saving.destination);
                        }
                    }
                }
            }
        }
        for source in sources {
            self.release_workers(Some(source));
        }
        Ok(notes)
    }

    /// Handles a request and returns the result with the notifications that follow it.
    pub fn request(&self, method: &str, p: &Value, cancel: &Cancel) -> Res<(Value, Vec<Note>)> {
        if !matches!(
            method,
            "winc/viewLayout"
                | "winc/viewTile"
                | "winc/viewLayer"
                | "winc/viewEdit"
                | "winc/save"
                | "winc/revert"
        ) {
            return Err(Failure::Method);
        }
        let view = integer(&p["view"])?;
        let snapshot = integer(&p["snapshot"])?;
        if method == "winc/viewLayout" {
            return self.load(p, view, snapshot, false, cancel);
        }
        let live = {
            let state = self.state();
            current(state.views.contains_key(&view))?;
            state.session(view)?.snapshot
        };
        if method == "winc/revert" {
            return self.load(p, view, snapshot, true, cancel);
        }
        current(live == Some(snapshot))?;
        match method {
            "winc/viewTile" => Ok((self.tile(view, p, cancel)?, Vec::new())),
            "winc/viewLayer" => Ok((self.layer(view, p, cancel)?, Vec::new())),
            "winc/viewEdit" => self.edit(view, p, cancel),
            _ => Ok((self.save(view, p, cancel)?, Vec::new())),
        }
    }

    fn load(
        &self,
        p: &Value,
        view: u64,
        snapshot: u64,
        revert: bool,
        cancel: &Cancel,
    ) -> Res<(Value, Vec<Note>)> {
        require(p["page"] == PAGE)?;
        let tab = integer(&p["tab"])?;
        let (content, version, overlays, features, limits) = {
            let state = self.state();
            current(state.tabs.contains_key(&tab))?;
            let (content, version) = if revert {
                let request = Revert::parse(p)?;
                let previous = state.session(view)?;
                previous.version(p)?;
                current(previous.tab == tab && previous.snapshot != Some(snapshot))?;
                current(previous.saving.is_none())?;
                if let Some(named) = &request.location {
                    current(state.tabs[&tab] == *named)?;
                }
                (request.content, previous.history.version + 1)
            } else {
                let mount = FileMount::parse(p)?;
                require(mount.id == NODE && state.caps.is_some())?;
                current(state.tabs[&tab] == mount.source)?;
                current(
                    !state.views.contains_key(&view) && state.views.values().all(|s| s.tab != tab),
                )?;
                (mount.content, 0)
            };
            bound(content.bytes <= state.limits.file_bytes)?;
            bound(
                state
                    .views
                    .values()
                    .map(|s| s.source.len() as u64)
                    .sum::<u64>()
                    + content.bytes
                    <= SOURCES,
            )?;
            (
                content,
                version,
                state.features.iter().any(|f| f == "annotations"),
                state.features.clone(),
                state.limits.clone(),
            )
        };
        let source = Arc::new(content.lease.read(content.bytes, cancel)?);
        let built = self.mount(
            &source, tab, view, snapshot, version, overlays, &features, &limits, revert, cancel,
        );
        let (session, result) = match built {
            Ok(built) => built,
            Err(failure) => {
                self.renderer.release(&source);
                return Err(failure);
            }
        };
        let mut released = None;
        let notes = {
            let mut state = self.state();
            if revert {
                released = state.drop_snapshot(view);
            }
            state.views.insert(view, session);
            if revert {
                vec![state.session(view)?.dirty()]
            } else {
                Vec::new()
            }
        };
        self.release_workers(released);
        Ok((result, notes))
    }

    #[allow(clippy::too_many_arguments)]
    fn mount(
        &self,
        source: &Arc<Vec<u8>>,
        tab: u64,
        view: u64,
        snapshot: u64,
        version: i64,
        overlays: bool,
        features: &[String],
        limits: &Limits,
        revert: bool,
        cancel: &Cancel,
    ) -> Res<(Session, Value)> {
        let layout = match self.renderer.call(
            source,
            "load",
            &[],
            cancel,
            Duration::from_secs(28),
            overlays,
        )? {
            Output::Json(layout) => layout,
            Output::Bytes(_) => return Err(Failure::Failed),
        };
        let layout: crate::engine::Layout =
            serde_json::from_value(layout).map_err(|_| Failure::Invalid)?;
        bound(layout.sizes.len() as u64 <= limits.pages)?;
        bound(
            layout
                .sizes
                .iter()
                .all(|s| s[0].max(s[1]) <= limits.page_side as f64),
        )?;
        let features: Vec<String> = features
            .iter()
            .filter(|f| {
                if *f == "annotations" {
                    layout.editable
                } else {
                    layout.copy
                }
            })
            .cloned()
            .collect();
        let readonly = !features.iter().any(|f| f == "annotations");
        let mut pages: BTreeMap<usize, Vec<Mark>> = BTreeMap::new();
        for (index, rows) in &layout.records {
            bound(rows.len() as u64 <= limits.page_objects)?;
            let marks = rows.iter().map(Mark::from_value).collect::<Res<Vec<_>>>()?;
            bound(
                marks.iter().all(|m| {
                    crate::model::encode(&m.wire()).len() as u64 + 80 <= limits.layer_bytes
                }),
            )?;
            let size = *layout.sizes.get(*index).ok_or(Failure::Invalid)?;
            for mark in &marks {
                mark.check(
                    size,
                    limits.stroke_points as usize,
                    limits.text_box_characters as usize,
                )?;
            }
            pages.insert(*index, marks);
        }
        let history = History::new(pages, version)?;
        let mut state = self.state();
        state.serial += 1;
        let session = Session {
            serial: state.serial,
            tab,
            snapshot: Some(snapshot),
            source: source.clone(),
            sizes: layout.sizes,
            features,
            readonly,
            history,
            saving: None,
        };
        let result = json!({"pages":session.sizes.iter().map(|[w, h]| json!({"width":w,"height":h})).collect::<Vec<_>>(),
            "features":session.features,"readOnly":session.readonly,
            "version":session.history.version,"canUndo":session.history.can_undo(),"canRedo":session.history.can_redo()});
        cancel.check().map_err(Failure::from)?;
        let others: i64 = state
            .views
            .iter()
            .filter(|(v, _)| !(revert && **v == view))
            .map(|(_, s)| s.costs())
            .sum();
        bound(others + session.history.cost <= HISTORIES)?;
        Ok((session, result))
    }

    fn tile(&self, view: u64, p: &Value, cancel: &Cancel) -> Res<Value> {
        let (request, source, readonly) = {
            let state = self.state();
            let session = state.session(view)?;
            let caps = state.caps.as_ref().ok_or(Failure::Invalid)?;
            let request = TileRequest::parse(p, caps)?;
            require((request.index as usize) < session.sizes.len())?;
            (request, session.source.clone(), session.readonly)
        };
        let [width, height] = request.size;
        let args = [
            json!(request.index),
            json!([width, height]),
            json!(request.rect),
        ];
        let data = match self.renderer.call(
            &source,
            "tile",
            &args,
            cancel,
            Duration::from_millis(4800),
            !readonly,
        )? {
            Output::Bytes(data) => data,
            Output::Json(_) => return Err(Failure::Failed),
        };
        let [_, _, w, h] = request.rect;
        require(data.len() == w as usize * h as usize * 4)?;
        cancel.check().map_err(Failure::from)?;
        let protected = {
            let state = self.state();
            let mut paths = state.output.clone();
            paths.extend(state.protected());
            paths
        };
        let paths: Vec<&std::path::Path> = protected.iter().map(PathBuf::as_path).collect();
        self.tiles
            .deliver(&request, &data, &paths, cancel)
            .map_err(Failure::from)
    }

    fn layer(&self, view: u64, p: &Value, cancel: &Cancel) -> Res<Value> {
        if p["kind"] == "text" {
            return self.text_layer(view, p, cancel);
        }
        let state = self.state();
        let session = state.session(view)?;
        let (index, start) = (session.index(p)?, integer(&p["start"])? as usize);
        require(p["kind"] == "objects" && !session.readonly)?;
        session.version(p)?;
        let items = session
            .history
            .pages
            .get(&index)
            .map_or(&[][..], Vec::as_slice);
        require(start <= items.len())?;
        let (mut objects, mut used) = (Vec::new(), 80usize);
        for item in &items[start..] {
            let object = item.wire();
            used += crate::model::encode(&object).len() + 1;
            if used as u64 > state.limits.layer_bytes {
                bound(!objects.is_empty())?;
                break;
            }
            objects.push(object);
        }
        let end = start + objects.len();
        Ok(
            json!({"version":session.history.version,"objects":objects,"next":(end < items.len()).then_some(end)}),
        )
    }

    fn text_layer(&self, view: u64, p: &Value, cancel: &Cancel) -> Res<Value> {
        let (index, start, source, readonly, limits, geometry, pending, serial) = {
            let state = self.state();
            let session = state.session(view)?;
            let (index, start) = (session.index(p)?, integer(&p["start"])? as usize);
            require(session.features.iter().any(|f| f == "text"))?;
            let geometry = p["geometry"].as_bool().ok_or(Failure::Invalid)?;
            let pending = state
                .continuation
                .as_ref()
                .filter(|c| geometry && c.0 == session.serial && c.1 == index && c.2 == start)
                .map(|c| c.3.clone());
            (
                index,
                start,
                session.source.clone(),
                session.readonly,
                state.limits.clone(),
                geometry,
                pending,
                session.serial,
            )
        };
        let data = match pending {
            Some(data) => data,
            None => {
                let links = self
                    .state()
                    .session(view)?
                    .features
                    .iter()
                    .any(|f| f == "links");
                let args = [json!(index), json!(geometry), json!(links)];
                let fetched = self.renderer.call(
                    &source,
                    "text",
                    &args,
                    cancel,
                    Duration::from_millis(4800),
                    !readonly,
                )?;
                let Output::Json(value) = fetched else {
                    return Err(Failure::Failed);
                };
                let data: TextData = serde_json::from_value(value).map_err(|_| Failure::Invalid)?;
                let letters = data.words.chars().collect();
                Arc::new((data, letters))
            }
        };
        let (result, next) = chunk::text_chunk(&data.0, &data.1, start, geometry, &limits)?;
        cancel.check().map_err(Failure::from)?;
        if geometry {
            let mut state = self.state();
            // At most one partial page is retained between consecutive chunk requests.
            state.continuation = None;
            if let Some(next) = next
                && data.0.groups.len() <= 16384
            {
                state.continuation = Some((serial, index, next, data));
            }
        }
        Ok(result)
    }

    fn save(&self, view: u64, p: &Value, cancel: &Cancel) -> Res<Value> {
        let (request, source, records) = {
            let mut state = self.state();
            let session = state.session(view)?;
            session.version(p)?;
            if session.readonly {
                return Err(Failure::Readonly);
            }
            current(p["page"] == PAGE && integer(&p["tab"])? == session.tab)?;
            if session.saving.is_some() {
                return Err(Failure::Busy);
            }
            let request = SaveRequest::parse(p, state.limits.file_bytes)?;
            let records: Vec<Value> = session
                .history
                .pages
                .iter()
                .map(|(index, items)| json!([index, crate::model::marks_value(items)]))
                .collect();
            let source = session.source.clone();
            let mut output = vec![request.output.path.clone()];
            output.extend(request.destination.local().map(PathBuf::from));
            state.output = output;
            (request, source, records)
        };
        let result = self.stage(view, &request, &source, records, cancel);
        self.state().output.clear();
        result
    }

    fn stage(
        &self,
        view: u64,
        request: &SaveRequest,
        source: &Arc<Vec<u8>>,
        records: Vec<Value>,
        cancel: &Cancel,
    ) -> Res<Value> {
        let args = [Value::Array(records), json!(request.max_bytes)];
        let data =
            match self
                .worker
                .call(source, "save", &args, cancel, Duration::from_secs(55), true)?
            {
                Output::Bytes(data) => data,
                Output::Json(_) => return Err(Failure::Failed),
            };
        bound(!data.is_empty() && data.len() as u64 <= request.max_bytes)?;
        let protected = {
            let state = self.state();
            let mut paths: Vec<PathBuf> = request
                .destination
                .local()
                .map(PathBuf::from)
                .into_iter()
                .collect();
            paths.extend(state.protected());
            paths
        };
        let paths: Vec<&std::path::Path> = protected.iter().map(PathBuf::as_path).collect();
        let reply = request
            .write(&paths, cancel, |output| {
                std::io::Write::write_all(output, &data)
            })
            .map_err(Failure::from)?;
        cancel.check().map_err(Failure::from)?;
        let mut state = self.state();
        let original = state
            .tabs
            .get(&state.session(view)?.tab)
            .cloned()
            .ok_or(Failure::Failed)?;
        let session = state.views.get_mut(&view).ok_or(Failure::Failed)?;
        session.saving = Some(Saving {
            version: session.history.version,
            token: request.output.token,
            position: session.history.position,
            destination: request.destination.clone(),
            original,
        });
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiated_limits_never_exceed_the_defaults() {
        let init = json!({"protocol":1,"capabilities":{"documentView":{"version":1,"formats":["rgbaFile"],
            "limits":{"tileSide":256,"fileBytes":1099511627776u64}}}});
        let caps = ViewCaps {
            formats: vec!["rgbaFile".into()],
            features: Vec::new(),
            limits: init["capabilities"]["documentView"]["limits"].clone(),
        };
        let limits = Limits::negotiated(&caps);
        assert_eq!(
            (limits.tile_side, limits.file_bytes),
            (256, Limits::default().file_bytes)
        );
        assert_eq!(limits.inline_tile_side, 256);
    }
}
