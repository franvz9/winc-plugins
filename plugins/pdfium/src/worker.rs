//! Supervise a single disposable native worker. Edit history lives in the parent.

use crate::engine::Document;
use crate::model::{Failure, Held, Res, bound, integer, list, require};
use crate::native;
use serde_json::{Value, json};
use std::io::{self, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use winc_plugin::Cancel;

const RESIDENT_LIMIT: u64 = 1280 << 20;

/// A result that the worker sent.
pub enum Output {
    Bytes(Vec<u8>),
    Json(Value),
}

fn put(stream: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    stream.write_all(&(payload.len() as u32).to_be_bytes())?;
    stream.write_all(payload)?;
    stream.flush()
}

/// The next frame, or `None` at the end of the stream.
fn get(stream: &mut impl Read, maximum: usize) -> Res<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < 4 {
        match stream.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) | Err(_) => return Err(Failure::Failed),
            Ok(n) => filled += n,
        }
    }
    let length = u32::from_be_bytes(header) as usize;
    bound(length <= maximum)?;
    let mut data = vec![0; length];
    stream.read_exact(&mut data).map_err(|_| Failure::Invalid)?;
    Ok(Some(data))
}

fn frame(stream: &mut impl Read, maximum: usize) -> Res<Vec<u8>> {
    get(stream, maximum)?.ok_or(Failure::Failed)
}

#[cfg(target_os = "macos")]
fn resident(pid: u32) -> u64 {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: `info` is a writable buffer of `size` bytes.
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    if read > 0 { info.pti_resident_size } else { 0 }
}

#[cfg(windows)]
fn resident(pid: u32) -> u64 {
    use std::ffi::c_void;
    #[repr(C)]
    struct Counters {
        size: u32,
        faults: u32,
        peak: usize,
        working: usize,
        rest: [usize; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn K32GetProcessMemoryInfo(handle: *mut c_void, counters: *mut Counters, size: u32) -> i32;
    }
    // SAFETY: the handle is closed before returning and `counters` is a writable structure.
    unsafe {
        let handle = OpenProcess(0x0410, 0, pid);
        if handle.is_null() {
            return 0;
        }
        let mut counters = Counters {
            size: size_of::<Counters>() as u32,
            faults: 0,
            peak: 0,
            working: 0,
            rest: [0; 6],
        };
        let known = K32GetProcessMemoryInfo(handle, &mut counters, counters.size);
        CloseHandle(handle);
        if known != 0 {
            counters.working as u64
        } else {
            0
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn resident(_: u32) -> u64 {
    0
}

#[cfg(target_os = "linux")]
fn limit_address_space() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid structure for both calls.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_AS, &mut limit) == 0 {
            let wanted: libc::rlim_t = 1536 << 20;
            limit.rlim_cur = if limit.rlim_max == libc::RLIM_INFINITY {
                wanted
            } else {
                wanted.min(limit.rlim_max)
            };
            libc::setrlimit(libc::RLIMIT_AS, &limit);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn limit_address_space() {}

struct Proc {
    child: Arc<Mutex<Child>>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pid: u32,
}

struct Inner {
    proc: Option<Proc>,
    loaded: Option<Arc<Vec<u8>>>,
}

impl Inner {
    fn close(&mut self) {
        self.loaded = None;
        if let Some(proc) = self.proc.take() {
            let mut child = proc.child.held();
            let _ = child.kill();
            drop(proc.stdin);
            drop(proc.stdout);
            let _ = child.wait();
        }
    }

    fn spawn(&mut self) -> Res<()> {
        let exe = std::env::current_exe().map_err(|_| Failure::Failed)?;
        let mut child = Command::new(exe)
            .arg("--worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Failure::Failed)?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(Failure::Failed);
        };
        self.proc = Some(Proc {
            pid: child.id(),
            child: Arc::new(Mutex::new(child)),
            stdin,
            stdout: BufReader::new(stdout),
        });
        Ok(())
    }

    fn receive(&mut self) -> Res<Output> {
        let stream = &mut self.proc.as_mut().ok_or(Failure::Failed)?.stdout;
        let status = frame(stream, 32)?;
        if let Some(failure) = Failure::from_status(&status) {
            return Err(failure);
        }
        match status.as_slice() {
            b"bytes" => Ok(Output::Bytes(frame(stream, 256 << 20)?)),
            b"json" => serde_json::from_slice(&frame(stream, 16 << 20)?)
                .map(Output::Json)
                .map_err(|_| Failure::Invalid),
            _ => Err(Failure::Failed),
        }
    }

    fn send(&mut self, payload: &[u8]) -> Res<()> {
        let stdin = &mut self.proc.as_mut().ok_or(Failure::Failed)?.stdin;
        put(stdin, payload).map_err(|_| Failure::Failed)
    }

    fn exchange(
        &mut self,
        source: &Arc<Vec<u8>>,
        task: &str,
        args: &[Value],
        overlays: bool,
        fresh: bool,
    ) -> Res<Output> {
        if fresh {
            let proc = self.proc.as_mut().ok_or(Failure::Failed)?;
            if frame(&mut proc.stdout, 32)? != b"ready" {
                return Err(Failure::Missing);
            }
        }
        if task == "load" || !self.loaded.as_ref().is_some_and(|l| Arc::ptr_eq(l, source)) {
            self.loaded = None;
            self.send(json!(["load", overlays]).to_string().as_bytes())?;
            self.send(source)?;
            let layout = self.receive()?;
            self.loaded = Some(source.clone());
            if task == "load" {
                return Ok(layout);
            }
        }
        let mut request = vec![json!(task)];
        request.extend_from_slice(args);
        self.send(Value::Array(request).to_string().as_bytes())?;
        self.receive()
    }
}

/// A child process that holds one loaded document. It is killed when it takes too long, when
/// the request is cancelled and when it grows too large, and started again on the next call.
pub struct Worker {
    inner: Mutex<Inner>,
}

impl Worker {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                proc: None,
                loaded: None,
            }),
        }
    }

    pub fn close(&self) {
        self.inner.held().close();
    }

    /// Stops the process when it holds `source`.
    pub fn release(&self, source: &Arc<Vec<u8>>) {
        let mut inner = self.inner.held();
        if inner
            .loaded
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(l, source))
        {
            inner.close();
        }
    }

    pub fn call(
        &self,
        source: &Arc<Vec<u8>>,
        task: &str,
        args: &[Value],
        cancel: &Cancel,
        timeout: Duration,
        overlays: bool,
    ) -> Res<Output> {
        let mut inner = self.inner.held();
        if cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        let fresh = inner.proc.is_none();
        if fresh {
            inner.spawn()?;
        }
        let (child, pid) = match &inner.proc {
            Some(proc) => (proc.child.clone(), proc.pid),
            None => return Err(Failure::Failed),
        };
        let deadline = Instant::now() + timeout;
        let (stop, wait) = mpsc::channel::<()>();
        let watch = cancel.clone();
        let guard = thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = wait.recv_timeout(Duration::from_millis(40))
            {
                if Instant::now() >= deadline
                    || watch.is_cancelled()
                    || resident(pid) > RESIDENT_LIMIT
                {
                    let _ = child.held().kill();
                    return;
                }
            }
        });
        let result = inner.exchange(source, task, args, overlays, fresh);
        drop(stop);
        let _ = guard.join();
        match result {
            Err(failure @ (Failure::Glyph | Failure::Overflow | Failure::Style)) => Err(failure),
            Err(failure) => {
                inner.close();
                Err(if cancel.is_cancelled() {
                    Failure::Cancelled
                } else {
                    failure
                })
            }
            ok => ok,
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.close();
    }
}

fn size_pair(value: &Value) -> Res<[u32; 2]> {
    let items = list(value)?;
    require(items.len() == 2)?;
    Ok([integer(&items[0])? as u32, integer(&items[1])? as u32])
}

fn rect_quad(value: &Value) -> Res<[u32; 4]> {
    let items = list(value)?;
    require(items.len() == 4)?;
    let mut rect = [0u32; 4];
    for (slot, item) in rect.iter_mut().zip(items) {
        *slot = integer(item)? as u32;
    }
    Ok(rect)
}

fn json_output<T: serde::Serialize>(value: &T) -> Res<Output> {
    serde_json::to_value(value)
        .map(Output::Json)
        .map_err(|_| Failure::Failed)
}

fn task(
    document: &mut Option<Document>,
    input: &mut impl Read,
    name: &str,
    args: &[Value],
) -> Res<Output> {
    if name == "load" {
        *document = None;
        let overlays = args
            .first()
            .and_then(Value::as_bool)
            .ok_or(Failure::Invalid)?;
        let source = frame(input, 256 << 20)?;
        let loaded = Document::new(Arc::new(source), overlays)?;
        let layout = json_output(&loaded.layout());
        *document = Some(loaded);
        return layout;
    }
    let arg = |i: usize| args.get(i).ok_or(Failure::Invalid);
    let document = document.as_mut().ok_or(Failure::Failed)?;
    match name {
        "tile" => {
            let index = integer(arg(0)?)? as usize;
            let pixels = document.tile(index, size_pair(arg(1)?)?, rect_quad(arg(2)?)?)?;
            Ok(Output::Bytes(pixels))
        }
        "text" => {
            let index = integer(arg(0)?)? as usize;
            let flag = |i: usize| arg(i)?.as_bool().ok_or(Failure::Invalid);
            json_output(&document.text(index, flag(1)?, flag(2)?)?)
        }
        "save" => {
            let mut records = Vec::new();
            for entry in list(arg(0)?)? {
                let entry = list(entry)?;
                require(entry.len() == 2)?;
                records.push((integer(&entry[0])? as usize, list(&entry[1])?.clone()));
            }
            let maximum = integer(arg(1)?)? as usize;
            let data = document.save(&records, maximum)?;
            Ok(Output::Bytes(data.as_ref().clone()))
        }
        "validate" => {
            let index = integer(arg(0)?)? as usize;
            document.validate(index, arg(1)?).map(Output::Json)
        }
        _ => Err(Failure::Invalid),
    }
}

/// The child process: answers one task at a time on standard input and output.
pub fn run() {
    limit_address_space();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let loaded = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(native::load))
        .is_some_and(|loaded| loaded.is_ok());
    if !loaded {
        let _ = put(&mut output, b"missing");
        return;
    }
    if put(&mut output, b"ready").is_err() {
        return;
    }
    let mut document = None;
    loop {
        let Ok(Some(header)) = get(&mut input, 8 << 20) else {
            return;
        };
        let Ok(Value::Array(mut request)) = serde_json::from_slice::<Value>(&header) else {
            return;
        };
        if request.is_empty() {
            return;
        }
        let args = request.split_off(1);
        let name = request[0].as_str().unwrap_or_default().to_owned();
        let result = catch_unwind(AssertUnwindSafe(|| {
            task(&mut document, &mut input, &name, &args)
        }))
        .unwrap_or(Err(Failure::Failed));
        let sent = match result {
            Ok(Output::Bytes(data)) => {
                put(&mut output, b"bytes").and_then(|()| put(&mut output, &data))
            }
            Ok(Output::Json(value)) => put(&mut output, b"json")
                .and_then(|()| put(&mut output, value.to_string().as_bytes())),
            Err(failure) => put(&mut output, failure.status()),
        };
        if sent.is_err() {
            return;
        }
    }
}
