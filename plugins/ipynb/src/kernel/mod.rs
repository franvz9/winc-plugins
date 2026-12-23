//! Jupyter 内核进程、它的通道和各次执行的状态。
//!
//! 内核是用内核规范和连接文件启动的独立程序。插件通过 ZeroMQ 套接字与它通信，使用自带的小型客户端，
//! 见 `zmtp`。

pub mod proto;
pub mod setup;
pub mod spec;
pub mod zmtp;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::msg::Msg;
use crate::util;
use spec::Spec;
use zmtp::{Endpoint, Kind, Stream};

/// 内核进程已结束或被关闭，因此请求无法得到应答。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Died;

/// 运行中内核的监督线程报告的事件。
#[derive(Debug)]
pub enum Event {
    Iopub(Msg),
    Shell(Msg),
    Stdin(Msg),
    /// 内核在启动或重启后作出了应答。
    Ready,
    /// 启动或重启没有成功。
    Failed(String),
    /// 进程自行结束。
    Dead,
}

/// 内核连接的发送端，由 notebook 代码驱动。
pub trait Transport {
    /// 在 shell 通道发送一条消息并返回它的 id。
    fn send_shell(
        &mut self,
        msg_type: &str,
        content: &Value,
        buffers: &[Vec<u8>],
    ) -> Result<String, Died>;
    /// 在 stdin 通道回答一个输入请求。
    fn send_input_reply(&mut self, value: &str);
    fn interrupt(&mut self);
    /// 重启进程。随后会有 [`Event::Ready`] 或 [`Event::Failed`]。
    fn restart(&mut self);
    /// 停止进程，先尝试正常退出。
    fn shutdown(&mut self);
}

/// 一次执行请求的进度：应答，以及随后的空闲状态。
#[derive(Debug, Default)]
struct Execution {
    reply: Option<Value>,
    idle: bool,
}

/// 一个内核。`status` 是 `starting`、`idle`、`busy`、`restarting` 或 `dead`。启动和重启期间保持
/// `starting` 或 `restarting`，之后跟随 iopub 通道上的状态消息。
pub struct Kernel {
    transport: Box<dyn Transport>,
    pub status: &'static str,
    locked: bool,
    closed: bool,
    restarting: bool,
    executions: HashMap<String, Execution>,
}

fn status_name(state: &str) -> Option<&'static str> {
    Some(match state {
        "starting" => "starting",
        "idle" => "idle",
        "busy" => "busy",
        "restarting" => "restarting",
        "dead" => "dead",
        _ => return None,
    })
}

impl Kernel {
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            status: "starting",
            locked: true,
            closed: false,
            restarting: false,
            executions: HashMap::new(),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn check_usable(&self) -> Result<(), Died> {
        if self.closed || self.status == "dead" || self.restarting {
            Err(Died)
        } else {
            Ok(())
        }
    }

    /// 发送执行请求并返回它的 id。
    pub fn execute(
        &mut self,
        code: &str,
        silent: bool,
        store_history: bool,
        allow_stdin: bool,
    ) -> Result<String, Died> {
        self.check_usable()?;
        let content = json!({
            "code": code,
            "silent": silent,
            "store_history": store_history,
            "user_expressions": {},
            "allow_stdin": allow_stdin,
            "stop_on_error": true,
        });
        let id = self
            .transport
            .send_shell("execute_request", &content, &[])?;
        self.executions.insert(id.clone(), Execution::default());
        Ok(id)
    }

    /// 在 comm 上发送一条消息。
    pub fn send_comm_msg(
        &mut self,
        comm_id: &str,
        data: &Value,
        buffers: &[Vec<u8>],
    ) -> Result<(), Died> {
        self.check_usable()?;
        self.transport
            .send_shell(
                "comm_msg",
                &json!({"comm_id": comm_id, "data": data}),
                buffers,
            )
            .map(drop)
    }

    pub fn send_input_reply(&mut self, value: &str) {
        if !self.closed {
            self.transport.send_input_reply(value);
        }
    }

    /// shell 通道上的应答。返回它所结束的执行及其应答。
    pub fn shell_reply(&mut self, msg: &Msg) -> Option<(String, Value)> {
        let parent = msg.parent_id.clone()?;
        let execution = self.executions.get_mut(&parent)?;
        execution.reply = Some(msg.content.clone());
        self.finished(&parent)
    }

    /// 内核在请求 `parent` 之后变为空闲。
    pub fn idle(&mut self, parent: &str) -> Option<(String, Value)> {
        self.executions.get_mut(parent)?.idle = true;
        self.finished(parent)
    }

    /// 应答已到达且内核随后空闲，或应答表明执行被中止时，执行结束，因为此时内核可能不再发送状态。
    fn finished(&mut self, id: &str) -> Option<(String, Value)> {
        let execution = self.executions.get(id)?;
        let reply = execution.reply.as_ref()?;
        if execution.idle || reply["status"] == "aborted" {
            let reply = reply.clone();
            self.executions.remove(id);
            return Some((id.to_owned(), reply));
        }
        None
    }

    /// 使所有等待中的执行失败并返回它们的 id。
    pub fn fail_all(&mut self) -> Vec<String> {
        self.executions.drain().map(|(id, _)| id).collect()
    }

    /// 设置状态。返回状态是否改变。
    pub fn set_status(&mut self, status: &str) -> bool {
        let Some(status) = status_name(status) else {
            return false;
        };
        if status == self.status {
            return false;
        }
        self.status = status;
        true
    }

    /// 采用内核报告的状态，状态被锁定时除外。
    pub fn report(&mut self, state: &str) -> bool {
        !self.locked && !self.closed && self.set_status(state)
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// 启动或重启完成。
    pub fn ready(&mut self) -> bool {
        self.locked = false;
        self.restarting = false;
        self.set_status("idle")
    }

    /// 进程结束。返回因此失败的执行。
    pub fn mark_dead(&mut self) -> Vec<String> {
        self.locked = true;
        self.restarting = false;
        self.set_status("dead");
        self.fail_all()
    }

    pub fn interrupt(&mut self) {
        if self.closed || self.status == "dead" || self.restarting {
            return;
        }
        self.transport.interrupt();
    }

    /// 开始重启。返回失败的执行。内核已被关闭时失败。
    pub fn restart(&mut self) -> Result<Vec<String>, Died> {
        if self.closed {
            return Err(Died);
        }
        self.locked = true;
        self.restarting = true;
        let failed = self.fail_all();
        self.set_status("restarting");
        self.transport.restart();
        Ok(failed)
    }

    /// 关闭内核及其进程。返回失败的执行。
    pub fn shutdown(&mut self) -> Vec<String> {
        if self.closed {
            return Vec::new();
        }
        self.closed = true;
        self.locked = true;
        let failed = self.fail_all();
        self.transport.shutdown();
        self.set_status("dead");
        failed
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        if !self.closed {
            self.transport.shutdown();
        }
    }
}

// 进程及其通道

const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
const LIVENESS_INTERVAL: Duration = Duration::from_secs(1);

enum Internal {
    Iopub(u64, Msg),
    Shell(u64, Msg),
    Stdin(u64, Msg),
    Interrupt,
    Restart,
    Shutdown,
}

struct Writers {
    shell: Option<Stream>,
    stdin: Option<Stream>,
}

struct Shared {
    key: Vec<u8>,
    session: String,
    writers: Mutex<Writers>,
}

/// 由监督线程运行的内核进程。线程转发各通道的消息，并维护进程是否存活的状态。
pub struct Process {
    shared: Arc<Shared>,
    tx: Sender<Internal>,
}

static SUPERVISORS: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// 等待已被告知停止的内核全部停止。
pub fn wait_for_kernels() {
    let handles: Vec<_> = SUPERVISORS
        .lock()
        .map(|mut r| r.drain(..).collect())
        .unwrap_or_default();
    for handle in handles {
        let _ = handle.join();
    }
}

/// 启动内核进程所需的内容。
pub struct Launch {
    pub spec: Spec,
    pub cwd: Option<PathBuf>,
}

impl Process {
    /// 在后台启动内核。`emit` 接收它的事件，可来自任意线程。
    pub fn start(launch: Launch, emit: Arc<dyn Fn(Event) + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            key: util::random_hex(32).into_bytes(),
            session: util::random_hex(32),
            writers: Mutex::new(Writers {
                shell: None,
                stdin: None,
            }),
        });
        let supervisor = Supervisor {
            launch,
            shared: shared.clone(),
            tx: tx.clone(),
            rx,
            emit,
            generation: 0,
            child: None,
            conn: None,
            readers: Vec::new(),
            pending: VecDeque::new(),
        };
        let handle = thread::Builder::new()
            .name("kernel".to_owned())
            .spawn(move || supervisor.run())
            .expect("a thread can be started");
        if let Ok(mut running) = SUPERVISORS.lock() {
            running.retain(|h| !h.is_finished());
            running.push(handle);
        }
        Self { shared, tx }
    }
}

impl Transport for Process {
    fn send_shell(
        &mut self,
        msg_type: &str,
        content: &Value,
        buffers: &[Vec<u8>],
    ) -> Result<String, Died> {
        let (id, frames) = proto::pack(
            &self.shared.key,
            &self.shared.session,
            msg_type,
            content,
            buffers,
        );
        let mut writers = self.shared.writers.lock().map_err(|_| Died)?;
        let shell = writers.shell.as_mut().ok_or(Died)?;
        zmtp::write_message(shell, &frames).map_err(|_| Died)?;
        Ok(id)
    }

    fn send_input_reply(&mut self, value: &str) {
        let (_, frames) = proto::pack(
            &self.shared.key,
            &self.shared.session,
            "input_reply",
            &json!({"value": value}),
            &[],
        );
        if let Ok(mut writers) = self.shared.writers.lock()
            && let Some(stdin) = writers.stdin.as_mut()
        {
            let _ = zmtp::write_message(stdin, &frames);
        }
    }

    fn interrupt(&mut self) {
        let _ = self.tx.send(Internal::Interrupt);
    }

    fn restart(&mut self) {
        let _ = self.tx.send(Internal::Restart);
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(Internal::Shutdown);
    }
}

struct Connection {
    file: PathBuf,
    endpoints: [Endpoint; 5],
}

const SHELL: usize = 0;
const IOPUB: usize = 1;
const STDIN: usize = 2;
const CONTROL: usize = 3;

struct Supervisor {
    launch: Launch,
    shared: Arc<Shared>,
    tx: Sender<Internal>,
    rx: Receiver<Internal>,
    emit: Arc<dyn Fn(Event) + Send + Sync>,
    generation: u64,
    child: Option<Child>,
    conn: Option<Connection>,
    readers: Vec<Stream>,
    /// 启动期间收到的中断和重启请求，启动结束后按顺序处理。
    pending: VecDeque<Internal>,
}

/// 启动停止的原因。
enum Stop {
    Failed(String),
    Shutdown,
}

impl Supervisor {
    fn run(mut self) {
        let mut healthy = match self.start() {
            Ok(()) => {
                (self.emit)(Event::Ready);
                true
            }
            Err(Stop::Failed(reason)) => {
                self.stop_process(false);
                (self.emit)(Event::Failed(reason));
                false
            }
            Err(Stop::Shutdown) => {
                self.shutdown();
                return;
            }
        };
        let mut reported_dead = false;
        loop {
            // 启动失败后只有重启或关闭才有意义。
            let wait = if healthy {
                LIVENESS_INTERVAL
            } else {
                Duration::from_secs(3600)
            };
            let received = match self.pending.pop_front() {
                Some(command) => Ok(command),
                None => self.rx.recv_timeout(wait),
            };
            match received {
                Ok(Internal::Iopub(g, msg)) if g == self.generation => {
                    (self.emit)(Event::Iopub(msg))
                }
                Ok(Internal::Shell(g, msg)) if g == self.generation => {
                    (self.emit)(Event::Shell(msg))
                }
                Ok(Internal::Stdin(g, msg)) if g == self.generation => {
                    (self.emit)(Event::Stdin(msg))
                }
                Ok(Internal::Iopub(..) | Internal::Shell(..) | Internal::Stdin(..)) => {}
                Ok(Internal::Interrupt) => self.interrupt(),
                Ok(Internal::Restart) => {
                    reported_dead = false;
                    match self.restart() {
                        Ok(()) => {
                            healthy = true;
                            (self.emit)(Event::Ready);
                        }
                        Err(Stop::Failed(reason)) => {
                            healthy = false;
                            (self.emit)(Event::Failed(reason));
                        }
                        Err(Stop::Shutdown) => {
                            self.shutdown();
                            return;
                        }
                    }
                }
                Ok(Internal::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    self.shutdown();
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if healthy && !reported_dead && !self.alive() {
                        reported_dead = true;
                        (self.emit)(Event::Dead);
                    }
                }
            }
        }
    }

    fn alive(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// 启动进程、连接各通道，并等到内核应答。
    fn start(&mut self) -> Result<(), Stop> {
        let failed = |e: &dyn std::fmt::Display| Stop::Failed(e.to_string());
        self.generation += 1;
        let conn = self.write_connection().map_err(|e| failed(&e))?;
        let file = conn.file.clone();
        let endpoints = conn.endpoints.clone();
        self.conn = Some(conn);
        self.spawn(&file).map_err(|e| failed(&e))?;
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let identity = self.shared.session.clone().into_bytes();
        let connect = |index: usize, kind: Kind, this: &mut Self| -> Result<Stream, Stop> {
            loop {
                match Stream::connect(&endpoints[index]) {
                    Ok(mut stream) => {
                        zmtp::handshake(&mut stream, kind, &identity).map_err(|e| failed(&e))?;
                        return Ok(stream);
                    }
                    Err(e) => {
                        if !this.alive() {
                            return Err(failed(&"the kernel stopped while starting"));
                        }
                        if Instant::now() > deadline {
                            return Err(failed(&e));
                        }
                        match this.rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(Internal::Shutdown) => return Err(Stop::Shutdown),
                            Ok(command @ (Internal::Interrupt | Internal::Restart)) => {
                                this.pending.push_back(command);
                            }
                            _ => {}
                        }
                    }
                }
            }
        };
        let shell = connect(SHELL, Kind::Dealer, self)?;
        let iopub = connect(IOPUB, Kind::Sub, self)?;
        let stdin = connect(STDIN, Kind::Dealer, self)?;
        for (stream, which) in [(&shell, SHELL), (&iopub, IOPUB), (&stdin, STDIN)] {
            self.read_channel(stream.try_clone().map_err(|e| failed(&e))?, which);
        }
        self.readers = vec![
            shell.try_clone().map_err(|e| failed(&e))?,
            iopub,
            stdin.try_clone().map_err(|e| failed(&e))?,
        ];
        {
            let mut writers = self
                .shared
                .writers
                .lock()
                .expect("the writers lock is not poisoned");
            writers.shell = Some(shell);
            writers.stdin = Some(stdin);
        }
        self.wait_ready(deadline)
    }

    /// 反复发送 `kernel_info_request`，直到内核应答并在 iopub 上显示空闲，这证明订阅已生效，之后的
    /// 输出不会丢失。
    fn wait_ready(&mut self, deadline: Instant) -> Result<(), Stop> {
        loop {
            let (probe, frames) = proto::pack(
                &self.shared.key,
                &self.shared.session,
                "kernel_info_request",
                &json!({}),
                &[],
            );
            {
                let mut writers = self
                    .shared
                    .writers
                    .lock()
                    .expect("the writers lock is not poisoned");
                if let Some(shell) = writers.shell.as_mut() {
                    let _ = zmtp::write_message(shell, &frames);
                }
            }
            let (mut replied, mut idle) = (false, false);
            let until = Instant::now() + PROBE_INTERVAL;
            while !(replied && idle) {
                let wait = until.saturating_duration_since(Instant::now());
                match self.rx.recv_timeout(wait) {
                    Ok(Internal::Shell(g, msg))
                        if g == self.generation && msg.parent_id.as_deref() == Some(&probe) =>
                    {
                        replied = true;
                    }
                    Ok(Internal::Iopub(g, msg))
                        if g == self.generation
                            && msg.parent_id.as_deref() == Some(&probe)
                            && msg.msg_type == "status"
                            && msg.content["execution_state"] == "idle" =>
                    {
                        idle = true;
                    }
                    Ok(Internal::Shutdown) => return Err(Stop::Shutdown),
                    Ok(command @ (Internal::Interrupt | Internal::Restart)) => {
                        self.pending.push_back(command);
                    }
                    Ok(_) => {}
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return Err(Stop::Shutdown),
                }
            }
            if replied && idle {
                return Ok(());
            }
            if !self.alive() {
                return Err(Stop::Failed("the kernel stopped while starting".to_owned()));
            }
            if Instant::now() > deadline {
                return Err(Stop::Failed("the kernel did not become ready".to_owned()));
            }
        }
    }

    fn read_channel(&self, mut stream: Stream, which: usize) {
        let tx = self.tx.clone();
        let key = self.shared.key.clone();
        let generation = self.generation;
        thread::Builder::new()
            .name("kernel channel".to_owned())
            .spawn(move || {
                while let Ok(frames) = zmtp::read_message(&mut stream) {
                    let Some(msg) = proto::unpack(&key, &frames) else {
                        continue;
                    };
                    let item = match which {
                        SHELL => Internal::Shell(generation, msg),
                        IOPUB => Internal::Iopub(generation, msg),
                        _ => Internal::Stdin(generation, msg),
                    };
                    if tx.send(item).is_err() {
                        break;
                    }
                }
            })
            .expect("a thread can be started");
    }

    fn write_connection(&self) -> io::Result<Connection> {
        let runtime = spec::runtime_dir().ok_or_else(|| io::Error::other("no runtime folder"))?;
        create_private_dir(&runtime)?;
        let name = format!("kernel-{}", util::random_hex(12));
        let file = runtime.join(format!("{name}.json"));
        let (ip, transport, ports, endpoints) = endpoints(&runtime, &name)?;
        let info = json!({
            "shell_port": ports[0],
            "iopub_port": ports[1],
            "stdin_port": ports[2],
            "control_port": ports[3],
            "hb_port": ports[4],
            "ip": ip,
            "key": String::from_utf8_lossy(&self.shared.key),
            "transport": transport,
            "signature_scheme": "hmac-sha256",
            "kernel_name": self.launch.spec.name,
        });
        write_private(
            &file,
            serde_json::to_string_pretty(&info)
                .unwrap_or_default()
                .as_bytes(),
        )?;
        Ok(Connection { file, endpoints })
    }

    fn spawn(&mut self, connection_file: &Path) -> io::Result<()> {
        let spec = &self.launch.spec;
        let replace = |arg: &str| {
            arg.replace("{connection_file}", &connection_file.to_string_lossy())
                .replace("{resource_dir}", &spec.dir.to_string_lossy())
        };
        let mut command = Command::new(crate::kernel::spec::program(&replace(&spec.argv[0])));
        command
            .args(spec.argv[1..].iter().map(|a| replace(a)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .env("JPY_PARENT_PID", std::process::id().to_string());
        for (k, v) in &spec.env {
            command.env(k, v);
        }
        if let Some(cwd) = &self.launch.cwd {
            command.current_dir(cwd);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        self.child = Some(command.spawn()?);
        Ok(())
    }

    fn control_message(&self, msg_type: &str, content: &Value) {
        let Some(conn) = &self.conn else {
            return;
        };
        let Ok(mut stream) = Stream::connect(&conn.endpoints[CONTROL]) else {
            return;
        };
        let _ = (|| -> io::Result<()> {
            zmtp::handshake(&mut stream, Kind::Dealer, self.shared.session.as_bytes())?;
            let (_, frames) = proto::pack(
                &self.shared.key,
                &self.shared.session,
                msg_type,
                content,
                &[],
            );
            zmtp::write_message(&mut stream, &frames)?;
            // 内核在拿到连接之后才读取请求，所以稍等片刻。
            thread::sleep(Duration::from_millis(50));
            Ok(())
        })();
        stream.close();
    }

    fn interrupt(&mut self) {
        if !self.alive() {
            return;
        }
        if self.launch.spec.interrupt_message || !self.signal_interrupt() {
            self.control_message("interrupt_request", &json!({}));
        }
    }

    #[cfg(unix)]
    fn signal_interrupt(&mut self) -> bool {
        let Some(child) = &self.child else {
            return false;
        };
        let pid = child.id() as i32;
        // 内核自成一个进程组，所以信号也会传到它启动的进程。
        // SAFETY: `killpg` 只接收进程组 id 和信号编号，没有其他输入。
        unsafe { libc::killpg(pid, libc::SIGINT) == 0 || libc::kill(pid, libc::SIGINT) == 0 }
    }

    #[cfg(not(unix))]
    fn signal_interrupt(&mut self) -> bool {
        false
    }

    /// 请求进程退出，等待一会儿后强制结束。
    fn stop_process(&mut self, restart: bool) {
        self.close_channels();
        if self.alive() {
            self.control_message("shutdown_request", &json!({"restart": restart}));
            let until = Instant::now() + SHUTDOWN_WAIT;
            while self.alive() && Instant::now() < until {
                thread::sleep(Duration::from_millis(50));
            }
        }
        if let Some(mut child) = self.child.take() {
            if matches!(child.try_wait(), Ok(None)) {
                #[cfg(unix)]
                {
                    // SAFETY: `killpg` 只接收进程组 id 和信号编号。
                    unsafe { libc::killpg(child.id() as i32, libc::SIGKILL) };
                }
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.cleanup();
    }

    fn close_channels(&mut self) {
        {
            let mut writers = self
                .shared
                .writers
                .lock()
                .expect("the writers lock is not poisoned");
            for stream in [writers.shell.take(), writers.stdin.take()]
                .into_iter()
                .flatten()
            {
                stream.close();
            }
        }
        for stream in self.readers.drain(..) {
            stream.close();
        }
    }

    /// 删除连接文件和套接字文件。
    fn cleanup(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = fs::remove_file(&conn.file);
            for endpoint in &conn.endpoints {
                if let Some(path) = zmtp::socket_path(endpoint) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    fn restart(&mut self) -> Result<(), Stop> {
        self.stop_process(true);
        match self.start() {
            Err(Stop::Failed(reason)) => {
                self.stop_process(false);
                Err(Stop::Failed(reason))
            }
            other => other,
        }
    }

    fn shutdown(&mut self) {
        self.stop_process(false);
    }
}

#[cfg(unix)]
fn endpoints(
    runtime: &Path,
    name: &str,
) -> io::Result<(String, &'static str, [u16; 5], [Endpoint; 5])> {
    let ip = runtime.join(name);
    let ports = [1, 2, 3, 4, 5];
    let paths = ports.map(|p| Endpoint::Ipc(PathBuf::from(format!("{}-{p}", ip.display()))));
    Ok((ip.to_string_lossy().into_owned(), "ipc", ports, paths))
}

#[cfg(not(unix))]
fn endpoints(_: &Path, _: &str) -> io::Result<(String, &'static str, [u16; 5], [Endpoint; 5])> {
    use std::net::TcpListener;
    let listeners: Vec<TcpListener> = (0..5)
        .map(|_| TcpListener::bind("127.0.0.1:0"))
        .collect::<io::Result<_>>()?;
    let mut ports = [0u16; 5];
    for (i, l) in listeners.iter().enumerate() {
        ports[i] = l.local_addr()?.port();
    }
    drop(listeners);
    let paths = ports.map(|p| Endpoint::Tcp(format!("127.0.0.1:{p}")));
    Ok(("127.0.0.1".to_owned(), "tcp", ports, paths))
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Sent(Vec<String>);

    struct Fake(std::rc::Rc<std::cell::RefCell<Sent>>);

    impl Transport for Fake {
        fn send_shell(&mut self, msg_type: &str, _: &Value, _: &[Vec<u8>]) -> Result<String, Died> {
            let mut sent = self.0.borrow_mut();
            sent.0.push(msg_type.to_owned());
            Ok(format!("m{}", sent.0.len()))
        }
        fn send_input_reply(&mut self, _: &str) {}
        fn interrupt(&mut self) {}
        fn restart(&mut self) {}
        fn shutdown(&mut self) {}
    }

    #[test]
    fn an_execution_ends_with_its_reply_and_the_idle_state_after_it() {
        let mut kernel = Kernel::new(Box::new(Fake(Default::default())));
        kernel.ready();
        let id = kernel.execute("1", false, true, true).unwrap();
        let reply = Msg::new("execute_reply", json!({"status": "ok"}), Some(&id));
        assert_eq!(kernel.shell_reply(&reply), None);
        assert_eq!(
            kernel.idle(&id),
            Some((id.clone(), json!({"status": "ok"})))
        );
        let id = kernel.execute("2", false, true, true).unwrap();
        let aborted = Msg::new("execute_reply", json!({"status": "aborted"}), Some(&id));
        assert!(kernel.shell_reply(&aborted).is_some());
    }

    #[test]
    fn a_restart_fails_waiting_executions_and_blocks_new_ones() {
        let mut kernel = Kernel::new(Box::new(Fake(Default::default())));
        kernel.ready();
        let id = kernel.execute("1", false, true, true).unwrap();
        assert_eq!(kernel.restart().unwrap(), vec![id]);
        assert_eq!(kernel.status, "restarting");
        assert!(kernel.execute("2", false, true, true).is_err());
        assert!(!kernel.report("idle"));
        kernel.ready();
        assert_eq!(kernel.status, "idle");
        assert!(kernel.report("busy"));
    }
}
