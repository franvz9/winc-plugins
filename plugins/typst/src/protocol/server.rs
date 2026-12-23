use super::*;
use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use winc_plugin::{Cancel, Id, Incoming, ReleaseView, TileRequest, Tiles, ViewKey};

type Key = (u64, u64);
enum Event {
    Host(Incoming),
    Engine(u64, Option<Value>, Vec<u8>),
    File(u64, Value),
}

struct Process {
    child: Child,
    serial: u64,
    snapshots: VecDeque<(u64, Value)>,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Process {
    fn spawn(serial: u64, tx: SyncSender<Event>) -> Result<Self, RpcError> {
        let mut child = Command::new(std::env::current_exe().map_err(|_| failed())?)
            .arg("--worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| failed())?;
        let mut output = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            loop {
                let mut frame = wire::read(&mut output);
                let mut bytes = Vec::new();
                if let Some(len) = frame.as_ref().and_then(|m| m["pixels"].as_u64()) {
                    if len > 1 << 20 {
                        frame = None;
                    } else {
                        bytes.resize(len as usize, 0);
                        if output.read_exact(&mut bytes).is_err() {
                            frame = None
                        }
                    }
                }
                let eof = frame.is_none();
                if tx.send(Event::Engine(serial, frame, bytes)).is_err() || eof {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            serial,
            snapshots: VecDeque::new(),
        })
    }
    fn write(&mut self, v: &Value) -> Result<(), RpcError> {
        wire::write(self.child.stdin.as_mut().unwrap(), v).map_err(|_| failed())
    }
}

struct Job {
    id: Id,
    name: String,
    params: Value,
    key: Key,
    due: Instant,
}
struct Active {
    job: Job,
    deadline: Instant,
    read: Option<u64>,
    cancelled: bool,
}

struct Server {
    host: Host,
    config: Config,
    tabs: HashMap<u64, u64>,
    docs: Documents,
    mounts: HashMap<u64, u64>,
    workers: HashMap<u64, Process>,
    idle: Option<Process>,
    queue: VecDeque<Job>,
    active: Option<Active>,
    serial: u64,
    tiles: Tiles,
    warned_fonts: bool,
}

impl Server {
    fn new(host: Host) -> Self {
        Self {
            host,
            config: Config::default(),
            tabs: HashMap::new(),
            docs: Documents::default(),
            mounts: HashMap::new(),
            workers: HashMap::new(),
            idle: None,
            queue: VecDeque::new(),
            active: None,
            serial: 0,
            tiles: Tiles::default(),
            warned_fonts: false,
        }
    }

    fn published(&self, (view, snapshot): Key) -> bool {
        self.workers
            .get(&view)
            .is_some_and(|w| w.snapshots.iter().any(|(s, _)| *s == snapshot))
    }

    // While compiling, the worker reads only replies to its file requests.
    fn sync_snapshots(&mut self, view: u64) {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.job.key.0 == view && (a.job.name == LAYOUT || a.cancelled))
        {
            return;
        }
        let Some(worker) = self.workers.get_mut(&view) else {
            return;
        };
        let keep: Vec<_> = worker.snapshots.iter().map(|(id, _)| *id).collect();
        if worker.write(&json!({"retain":keep})).is_err() {
            self.workers.remove(&view);
        } else if keep.is_empty() {
            self.idle = self.workers.remove(&view);
        }
    }

    fn cancel(&mut self, matches: impl Fn(&Job) -> bool, release: bool) {
        self.queue.retain(|j| {
            if !matches(j) {
                return true;
            }
            self.host.respond(&j.id, Err(Fault::Cancelled.into()));
            false
        });
        if let Some(a) = self.active.as_mut()
            && matches(&a.job)
        {
            let view = a.job.key.0;
            if release || (a.job.name == LAYOUT && self.workers[&view].snapshots.is_empty()) {
                self.workers.remove(&view);
                self.host.respond(&a.job.id, Err(Fault::Cancelled.into()));
                self.active = None;
            } else {
                a.cancelled = true;
                if let Some(id) = a.read {
                    self.file_reply(id, Value::Null);
                }
            }
        }
    }

    fn release(&mut self, view: u64, snapshot: Option<u64>) {
        self.cancel(
            |j| j.key.0 == view && snapshot.is_none_or(|s| j.key.1 == s),
            snapshot.is_none(),
        );
        if let Some(s) = snapshot {
            if let Some(worker) = self.workers.get_mut(&view) {
                worker.snapshots.retain(|(id, _)| *id != s);
                self.sync_snapshots(view);
            }
        } else {
            self.workers.remove(&view);
            self.mounts.remove(&view);
            if self.mounts.is_empty() {
                self.idle = None
            }
        }
    }

    fn notify(&mut self, name: &str, p: Value) -> Result<(), RpcError> {
        match name {
            "winc/initialize" => self.config = Config::init(&self.host.init()),
            "winc/pageOpened" if p["page"] == PAGE => {
                let tab = number(&p["tab"])?;
                if !self.config.enabled {
                    self.config.render(&self.host, tab);
                    return Ok(());
                }
                let id = number(&p["preview"]["document"])?;
                if self.tabs.len() >= 1024 || self.tabs.contains_key(&tab) {
                    return Err(busy());
                }
                self.tabs.insert(tab, id);
                self.config.render(&self.host, tab);
            }
            "winc/pageClosed" if p["page"] == PAGE => {
                let tab = number(&p["tab"])?;
                self.tabs.remove(&tab);
                let views: Vec<_> = self
                    .mounts
                    .iter()
                    .filter_map(|(&v, &t)| (t == tab).then_some(v))
                    .collect();
                for v in views {
                    self.release(v, None)
                }
            }
            "winc/documentOpened" | "winc/documentChanged" | "winc/documentClosed" => {
                let id = number(&p["document"])?;
                self.cancel(
                    |j| j.name == LAYOUT && j.params["input"]["document"] == id,
                    false,
                );
                if name == "winc/documentClosed" {
                    self.docs.0.remove(&id);
                } else if name == "winc/documentOpened" || self.docs.0.contains_key(&id) {
                    self.docs.update(p, name == "winc/documentOpened")?;
                }
            }
            "winc/releaseView" => {
                let release = ReleaseView::parse(&p)?;
                self.release(release.view, release.snapshot);
            }
            _ => {}
        }
        Ok(())
    }

    fn enqueue(&mut self, id: &Id, name: &str, p: Value) -> Result<(), RpcError> {
        match name {
            "winc/save" | "winc/viewEdit" | "winc/revert" => return Err(Fault::Readonly.into()),
            LAYOUT | TILE | LAYER | MAP if self.config.enabled => {}
            _ => return Err(Fault::Method.into()),
        }
        if self.active.as_ref().is_some_and(|a| a.job.id == *id)
            || self.queue.iter().any(|j| j.id == *id)
        {
            return Err(invalid());
        }
        if self.queue.len() >= 32 || serde_json::to_vec(&p).unwrap().len() > 65536 {
            return Err(busy());
        }
        let ViewKey { view, snapshot } = ViewKey::parse(&p)?;
        let key = (view, snapshot);
        let mut due = Instant::now();
        if name == LAYOUT {
            let tab = number(&p["tab"])?;
            let input = &p["input"];
            let doc = number(&input["document"])?;
            if p["page"] != PAGE || p["id"] != NODE || input["kind"] != "document" {
                return Err(invalid());
            }
            if self.tabs.get(&tab) != Some(&doc)
                || self.mounts.get(&key.0).is_some_and(|t| *t != tab)
                || self.published(key)
                || self.active.as_ref().is_some_and(|a| a.job.key == key)
            {
                return Err(stale());
            }
            let buf = self.docs.0.get(&doc).ok_or_else(stale)?;
            if buf.revision != number(&input["revision"])? {
                return Err(stale());
            }
            due = buf.due();
            if !self.mounts.contains_key(&key.0) && self.mounts.len() >= 1024 {
                return Err(busy());
            }
            self.mounts.insert(key.0, tab);
            self.cancel(|j| j.name == LAYOUT && j.key.0 == key.0, false);
        } else {
            let count = self
                .queue
                .iter()
                .chain(self.active.iter().map(|a| &a.job))
                .filter(|j| j.name == name)
                .count();
            let max = match name {
                TILE => self.config.spec["limits"]["tileRequests"]
                    .as_u64()
                    .unwrap_or(4)
                    .min(4) as usize,
                _ => 2,
            };
            if count >= max {
                return Err(busy());
            }
            if !self.published(key) {
                return Err(stale());
            }
        }
        self.queue.push_back(Job {
            id: id.clone(),
            name: name.to_string(),
            params: p,
            key,
            due,
        });
        Ok(())
    }

    fn start(&mut self, j: &Job, tx: &SyncSender<Event>) -> Result<(), RpcError> {
        let mut m = json!({"method":j.name,"params":j.params});
        if j.name == LAYOUT {
            if self.workers.len() >= 4 && !self.workers.contains_key(&j.key.0) {
                return Err(busy());
            }
            let input = &j.params["input"];
            let doc = number(&input["document"])?;
            let b = self.docs.0.get_mut(&doc).ok_or_else(stale)?;
            if b.revision != input["revision"] {
                return Err(stale());
            }
            b.last = None;
            b.first = None;
            m["spec"] = self.config.spec.clone();
            m["spec"]["text"] = json!(b.text);
            m["spec"]["path"] = b.path.clone();
            m["spec"]["remote"] = b.remote.clone();
            m["spec"]["document"] = json!(doc);
            m["spec"]["revision"] = json!(b.revision);
            if let std::collections::hash_map::Entry::Vacant(entry) = self.workers.entry(j.key.0) {
                self.serial += 1;
                let worker = match self.idle.take() {
                    Some(worker) => worker,
                    None => Process::spawn(self.serial, tx.clone())?,
                };
                entry.insert(worker);
            }
        } else if !self.published(j.key) {
            return Err(stale());
        }
        let worker = self.workers.get_mut(&j.key.0).ok_or_else(stale)?;
        if worker.write(&m).is_err() {
            self.workers.remove(&j.key.0);
            return Err(failed());
        }
        Ok(())
    }

    fn schedule(&mut self, tx: &SyncSender<Event>) -> Option<Duration> {
        if let Some(a) = &self.active {
            if a.deadline > Instant::now() {
                return Some(a.deadline.saturating_duration_since(Instant::now()));
            }
            self.workers.remove(&a.job.key.0);
            self.host.respond(
                &a.job.id,
                Err(if a.cancelled {
                    Fault::Cancelled.into()
                } else {
                    failed()
                }),
            );
            self.active = None;
        }
        while let Some(i) = self.queue.iter().position(|j| j.due <= Instant::now()) {
            let job = self.queue.remove(i).unwrap();
            match self.start(&job, tx) {
                Err(e) => self.host.respond(&job.id, Err(e)),
                Ok(()) => {
                    let timeout = Duration::from_secs(match job.name.as_str() {
                        LAYOUT => self.config.spec["limits"]["layoutSeconds"]
                            .as_u64()
                            .filter(|&s| s > 0)
                            .unwrap_or(60),
                        MAP => 1,
                        _ => 5,
                    });
                    self.active = Some(Active {
                        job,
                        deadline: Instant::now() + timeout,
                        read: None,
                        cancelled: false,
                    });
                    return Some(timeout);
                }
            }
        }
        self.queue
            .iter()
            .map(|j| j.due.saturating_duration_since(Instant::now()))
            .min()
    }

    fn engine(&mut self, serial: u64, msg: Option<Value>, bytes: Vec<u8>, tx: &SyncSender<Event>) {
        let Some(a) = self.active.as_mut() else {
            return;
        };
        let key = a.job.key;
        if self.workers.get(&key.0).is_none_or(|w| w.serial != serial) {
            return;
        }
        if let Some(path) = msg.as_ref().and_then(|m| m["read"].as_str())
            && a.job.name == LAYOUT
        {
            let doc = a.job.params["input"]["document"].as_u64().unwrap();
            let Some(source) = self.docs.0.get(&doc).filter(|_| !a.cancelled) else {
                self.answer_worker(Value::Null);
                return;
            };
            let target = location(&source.remote["host"], Some(Path::new(path)));
            if let Some(text) = self.docs.included(&target) {
                self.answer_worker(json!({"text":text}));
            } else {
                let tx = tx.clone();
                a.read = Some(
                    self.host
                        .request_then("winc/readFile", target, move |id, reply| {
                            let _ = tx.send(Event::File(id, reply.unwrap_or(Value::Null)));
                        }),
                );
            }
            return;
        }
        let a = self.active.take().unwrap();
        let reply = match msg {
            None => {
                self.workers.remove(&key.0);
                Err(failed())
            }
            _ if a.cancelled => Err(Fault::Cancelled.into()),
            Some(mut m) if m.get("error").is_some() => Err(RpcError::from_value(m["error"].take())),
            Some(_) if a.job.name == TILE && a.job.params["format"] == "rgbaFile" => {
                let sources: Vec<&Path> = self
                    .workers
                    .values()
                    .flat_map(|w| w.snapshots.iter().map(|(_, path)| path))
                    .chain(self.docs.0.values().map(|doc| &doc.path))
                    .filter_map(Value::as_str)
                    .map(Path::new)
                    .collect();
                let caps = ViewCaps::from_value(&self.config.spec);
                TileRequest::parse(&a.job.params, &caps)
                    .and_then(|r| self.tiles.deliver(&r, &bytes, &sources, &Cancel::default()))
            }
            Some(mut m) => {
                if let Some(message) = m["fontWarning"].as_str()
                    && !self.warned_fonts
                {
                    self.warned_fonts = true;
                    self.host
                        .notify("winc/notify", json!({"message":message,"level":"info"}));
                }
                Ok(m["result"].take())
            }
        };
        if a.job.name == LAYOUT && reply.is_ok() {
            let doc = a.job.params["input"]["document"].as_u64().unwrap();
            let snapshots = &mut self.workers.get_mut(&key.0).unwrap().snapshots;
            snapshots.push_front((key.1, self.docs.0[&doc].path.clone()));
            snapshots.truncate(2);
        }
        if a.job.name == LAYOUT || a.cancelled {
            self.sync_snapshots(key.0);
        }
        self.host.respond(&a.job.id, reply);
    }

    fn file_reply(&mut self, id: u64, result: Value) {
        if self.active.as_ref().is_some_and(|a| a.read == Some(id)) {
            self.answer_worker(result);
        }
    }

    fn answer_worker(&mut self, result: Value) {
        if let Some(a) = self.active.as_mut() {
            a.read = None;
            if let Some(w) = self.workers.get_mut(&a.job.key.0)
                && w.write(&result).is_err()
            {
                a.deadline = Instant::now();
            }
        }
    }

    fn incoming(&mut self, incoming: Incoming) -> bool {
        match incoming {
            Incoming::Request(r) => {
                if let Err(e) = self.enqueue(&r.id, &r.method, r.params) {
                    self.host.respond(&r.id, Err(e));
                }
            }
            Incoming::Notification { method, params } => {
                let _ = self.notify(&method, params);
            }
            Incoming::Cancel(id) => self.cancel(|j| j.id == id, false),
            Incoming::Exit => return false,
        }
        true
    }
}

pub fn serve() {
    let (tx, rx) = mpsc::sync_channel(2);
    let host = Host::stdio(messages());
    let input = tx.clone();
    host.spawn_stdin_reader(move |m| input.send(Event::Host(m)).is_ok());
    let mut server = Server::new(host);
    loop {
        let event = match server.schedule(&tx) {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(m) => m,
                Err(_) => continue,
            },
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
        };
        match event {
            Event::Host(m) => {
                if !server.incoming(m) {
                    return;
                }
            }
            Event::Engine(serial, msg, bytes) => server.engine(serial, msg, bytes, &tx),
            Event::File(id, result) => server.file_reply(id, result),
        }
    }
}
