//! A dispatch loop that keeps reading while requests run.

use crate::error::{Fault, Reply};
use crate::host::{Cancel, Host, Id, Incoming, Request};
use crate::messages::Messages;
use serde_json::Value;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

/// The thread a request runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// In arrival order together with notifications.
    Main,
    /// A second thread, so slow drawing does not delay edits and releases.
    Background,
}

/// How a request is scheduled.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub lane: Lane,
    /// Requests of one group share `credit`: while that many are queued or running,
    /// the next one is answered with [`Fault::Busy`].
    pub group: &'static str,
    pub credit: usize,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            lane: Lane::Main,
            group: "",
            credit: 16,
        }
    }
}

/// A request being served.
pub struct Call {
    pub id: Id,
    pub method: String,
    pub params: Value,
    pub cancel: Cancel,
    after: Vec<(String, Value)>,
}

impl Call {
    /// Queues a notification to send right after the reply.
    pub fn then_notify(&mut self, method: &str, params: Value) {
        self.after.push((method.to_owned(), params));
    }
}

/// The plugin side of [`serve`]. Both lanes call it, so it guards its own state.
pub trait Handler: Send + Sync + 'static {
    /// A notification. `winc/exit` and `$/cancelRequest` are handled by the loop.
    fn notify(&self, host: &Host, method: &str, params: Value);

    /// A request. Long work should poll `call.cancel`.
    fn request(&self, host: &Host, call: &mut Call) -> Reply;

    /// How to schedule the request `method`.
    fn plan(&self, _method: &str) -> Plan {
        Plan::default()
    }

    /// Called once after the last message, before the process leaves [`serve`].
    fn close(&self) {}
}

enum Job {
    Notify(String, Value),
    Call(Request, &'static str),
}

type Credits = Arc<Mutex<HashMap<&'static str, usize>>>;

/// Serves Winc on standard input and output until `winc/exit` or the end of input.
///
/// Notifications and [`Lane::Main`] requests run on the calling thread in arrival order.
/// Requests answer on the lane's thread. A panic in the handler fails that request only.
pub fn serve(messages: Messages, handler: impl Handler) {
    let handler = Arc::new(handler);
    let host = Host::stdio(messages);
    let credits = Credits::default();
    let (main_tx, main_rx) = channel();
    let (background_tx, background_rx) = channel();
    let reader = {
        let (host, handler, credits) = (host.clone(), handler.clone(), credits.clone());
        move |incoming: Incoming| match incoming {
            Incoming::Request(request) => {
                let plan = handler.plan(&request.method);
                admit(&host, &credits, plan, request, &main_tx, &background_tx)
            }
            Incoming::Notification { method, params } => {
                main_tx.send(Job::Notify(method, params)).is_ok()
            }
            Incoming::Cancel(_) => true,
            Incoming::Exit => false,
        }
    };
    host.spawn_stdin_reader(reader);
    let background = {
        let (host, handler, credits) = (host.clone(), handler.clone(), credits.clone());
        thread::spawn(move || run(&host, &*handler, &credits, background_rx))
    };
    run(&host, &*handler, &credits, main_rx);
    let _ = background.join();
    handler.close();
}

fn admit(
    host: &Host,
    credits: &Credits,
    plan: Plan,
    request: Request,
    main: &Sender<Job>,
    background: &Sender<Job>,
) -> bool {
    {
        let mut credits = credits.lock().unwrap();
        let used = credits.entry(plan.group).or_default();
        if *used >= plan.credit {
            drop(credits);
            host.respond(&request.id, Err(Fault::Busy.into()));
            return true;
        }
        *used += 1;
    }
    let lane = if plan.lane == Lane::Main {
        main
    } else {
        background
    };
    lane.send(Job::Call(request, plan.group)).is_ok()
}

fn release(credits: &Credits, group: &'static str) {
    if let Some(used) = credits.lock().unwrap().get_mut(group) {
        *used = used.saturating_sub(1);
    }
}

fn run(host: &Host, handler: &dyn Handler, credits: &Credits, jobs: Receiver<Job>) {
    for job in jobs {
        match job {
            Job::Notify(method, params) => {
                let _ = catch_unwind(AssertUnwindSafe(|| handler.notify(host, &method, params)));
            }
            Job::Call(request, group) => {
                let mut call = Call {
                    id: request.id,
                    method: request.method,
                    params: request.params,
                    cancel: request.cancel,
                    after: Vec::new(),
                };
                let reply = match call.cancel.check() {
                    Err(e) => Err(e),
                    Ok(()) => catch_unwind(AssertUnwindSafe(|| handler.request(host, &mut call)))
                        .unwrap_or_else(|_| Err(Fault::Failed.into())),
                };
                host.respond(&call.id, reply);
                for (method, params) in call.after {
                    host.notify(&method, params);
                }
                release(credits, group);
            }
        }
    }
}
