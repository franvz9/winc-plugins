//! The request loop. Tiles and text layers draw on their own thread so that edits, releases
//! and saves keep flowing, while anything that replaces or releases a view waits for the draws
//! that came before it.

use super::{Note, Protocol, messages};
use crate::model::{Failure, Held};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{self, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;
use winc_plugin::{Fault, Host, Incoming, Request};

/// Requests in flight at most.
const PENDING: usize = 16;

/// A flag that threads wait for.
struct Latch {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Latch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            set: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    fn set(&self) {
        *self.set.held() = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut set = self.set.held();
        while !*set {
            set = self.changed.wait(set).unwrap();
        }
    }

    /// Whether the flag is set within `time`.
    fn wait_for(&self, time: Duration) -> bool {
        let set = self.set.held();
        *self
            .changed
            .wait_timeout_while(set, time, |set| !*set)
            .unwrap()
            .0
    }

    fn is_set(&self) -> bool {
        *self.set.held()
    }
}

struct Done(Arc<Latch>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.set();
    }
}

enum Item {
    Request(Request),
    Notice(String, serde_json::Value),
}

struct Entry {
    item: Item,
    /// The newest draw when the item arrived.
    drawing: Option<Arc<Latch>>,
    /// Set once the item is done, for the draws that depend on it.
    ready: Option<Arc<Latch>>,
}

struct Draw {
    request: Request,
    layout: Option<Arc<Latch>>,
    done: Arc<Latch>,
}

struct App {
    host: Host,
    protocol: Protocol,
    /// Held while a draw runs and while anything that replaces or releases a view runs.
    sessions: Mutex<()>,
    pending: AtomicUsize,
}

impl App {
    fn finish(&self, request: &Request, outcome: Result<(serde_json::Value, Vec<Note>), Failure>) {
        match outcome {
            Ok((result, notes)) => {
                self.host.respond(&request.id, Ok(result));
                self.pending.fetch_sub(1, SeqCst);
                for (method, params) in notes {
                    self.host.notify(method, params);
                }
            }
            Err(failure) => {
                let error = failure.rpc(request.method == "winc/save");
                self.host.respond(&request.id, Err(error));
                self.pending.fetch_sub(1, SeqCst);
            }
        }
    }

    fn answer(&self, request: &Request) {
        let outcome = if request.cancel.is_cancelled() {
            Err(Failure::Cancelled)
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                self.protocol
                    .request(&request.method, &request.params, &request.cancel)
            }))
            .unwrap_or(Err(Failure::Failed))
        };
        self.finish(request, outcome);
    }

    fn run(&self, item: Item) {
        match item {
            Item::Request(request) => self.answer(&request),
            Item::Notice(method, params) => {
                let notes =
                    catch_unwind(AssertUnwindSafe(|| self.protocol.notice(&method, &params)))
                        .unwrap_or_default();
                for (method, params) in notes {
                    self.host.notify(method, params);
                }
            }
        }
    }

    fn draw(&self, draw: Draw) {
        let _done = Done(draw.done.clone());
        if let Some(layout) = &draw.layout {
            while !layout.wait_for(Duration::from_millis(50)) {
                if draw.request.cancel.is_cancelled() {
                    break;
                }
            }
        }
        let _sessions = self.sessions.held();
        self.answer(&draw.request);
    }

    fn process(&self, entry: Entry) {
        if let (Item::Request(_), None) = (&entry.item, &entry.ready) {
            if let Item::Request(request) = entry.item {
                self.answer(&request);
            }
            return;
        }
        // Finish earlier draws before replacing or releasing their session.
        if let Some(drawing) = &entry.drawing {
            drawing.wait();
        }
        {
            let _sessions = self.sessions.held();
            self.run(entry.item);
        }
        if let Some(ready) = &entry.ready {
            ready.set();
        }
    }
}

/// Serves Winc on standard input and output until `winc/exit` or the end of input.
pub fn serve() {
    let host = Host::stdio(messages());
    let app = Arc::new(App {
        protocol: Protocol::new(host.clone()),
        host: host.clone(),
        sessions: Mutex::new(()),
        pending: AtomicUsize::new(0),
    });
    let (inbox, entries) = mpsc::sync_channel::<Entry>(PENDING);
    let (render, draws) = mpsc::channel::<Draw>();
    let mut layouts: HashMap<Option<i64>, Arc<Latch>> = HashMap::new();
    let mut drawing: Option<Arc<Latch>> = None;
    let reader = {
        let app = app.clone();
        move |incoming: Incoming| match incoming {
            Incoming::Request(request) => {
                if app.pending.load(SeqCst) >= PENDING {
                    app.host.respond(&request.id, Err(Fault::Busy.into()));
                    return true;
                }
                app.pending.fetch_add(1, SeqCst);
                let view = request.params["view"].as_i64();
                let text = request.method == "winc/viewLayer" && request.params["kind"] == "text";
                if request.method == "winc/viewTile" || text {
                    let done = Latch::new();
                    drawing = Some(done.clone());
                    let layout = layouts.get(&view).cloned();
                    return render
                        .send(Draw {
                            request,
                            layout,
                            done,
                        })
                        .is_ok();
                }
                let ready = matches!(request.method.as_str(), "winc/viewLayout" | "winc/revert")
                    .then(Latch::new);
                let entry = Entry {
                    item: Item::Request(request),
                    drawing: drawing.clone(),
                    ready: ready.clone(),
                };
                match inbox.try_send(entry) {
                    Ok(()) => {}
                    Err(TrySendError::Full(Entry {
                        item: Item::Request(request),
                        ..
                    })) => {
                        app.host.respond(&request.id, Err(Fault::Busy.into()));
                        app.pending.fetch_sub(1, SeqCst);
                        return true;
                    }
                    Err(_) => return false,
                }
                if let Some(ready) = ready {
                    layouts.retain(|_, latch| !latch.is_set());
                    layouts.insert(view, ready);
                }
                true
            }
            Incoming::Notification { method, params } => {
                let ready = (method == "winc/releaseView").then(Latch::new);
                let entry = Entry {
                    item: Item::Notice(method, params.clone()),
                    drawing: drawing.clone(),
                    ready: ready.clone(),
                };
                if let Some(ready) = ready {
                    layouts.retain(|_, latch| !latch.is_set());
                    layouts.insert(params["view"].as_i64(), ready);
                }
                inbox.send(entry).is_ok()
            }
            Incoming::Cancel(_) => true,
            Incoming::Exit => false,
        }
    };
    host.spawn_stdin_reader(reader);
    let renderer = {
        let app = app.clone();
        thread::spawn(move || {
            for draw in draws {
                app.draw(draw);
            }
        })
    };
    for entry in entries {
        app.process(entry);
    }
    let _ = renderer.join();
    app.protocol.close();
}
