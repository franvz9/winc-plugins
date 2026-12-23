//! 程序入口：读取 Winc 的消息并运行服务，直到 Winc 结束连接。

use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Instant;

use winc_plugin::{Host, Incoming};

use crate::env::{Env, Event};
use crate::kernel::{Launch, Process, Transport};
use crate::lang;
use crate::link::HostLink;
use crate::server::Server;

pub fn run() {
    let (tx, rx) = mpsc::channel::<Event>();
    let host = Host::stdio(lang::messages());
    let reply_tx = tx.clone();
    let link = Rc::new(HostLink {
        host: host.clone(),
        on_reply: move |id, reply| {
            let _ = reply_tx.send(Event::Reply(id, reply));
        },
    });
    let kernel_tx = tx.clone();
    let spawn_kernel: crate::env::KernelFactory = Box::new(move |tab, serial, launch: Launch| {
        let tx = kernel_tx.clone();
        let emit = Arc::new(move |event| {
            let _ = tx.send(Event::Kernel { tab, serial, event });
        });
        Box::new(Process::start(launch, emit)) as Box<dyn Transport>
    });
    let env = Env::new(link, spawn_kernel, Some(tx.clone()));
    let mut server = Server::new(env);
    let reader_tx = tx.clone();
    host.spawn_stdin_reader(move |incoming| {
        let exit = matches!(incoming, Incoming::Exit);
        reader_tx.send(Event::Host(incoming)).is_ok() && !exit
    });
    drop(tx);
    loop {
        let wait = server
            .next_deadline()
            .map(|d| d.saturating_duration_since(Instant::now()));
        let event = match wait {
            Some(wait) => rx.recv_timeout(wait),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Event::Host(Incoming::Exit)) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(event) => server.handle(event),
            Err(RecvTimeoutError::Timeout) => {}
        }
        server.tick(Instant::now());
    }
    server.shutdown();
}
