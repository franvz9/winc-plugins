//! Exercise the rendering engine and a separate framed stdio process.

use crate::protocol::{FORMATS, LIMITS, NODE, PAGE, REQUESTS};
use crate::raster;
use serde_json::{Value, json};
use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use winc_plugin::{Cancel, Messages, wire};

type Check = Result<(), ()>;

fn require(condition: bool) -> Check {
    if condition { Ok(()) } else { Err(()) }
}

fn use_system_language(messages: &Messages) {
    let language = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    let chinese = matches!(language.split('.').next(), Some("zh_CN" | "zh-CN"));
    messages.select(if chinese { "zh-CN" } else { "en-US" });
}

#[cfg(unix)]
fn peak(unknown: &str, children: bool) -> String {
    let who = if children {
        libc::RUSAGE_CHILDREN
    } else {
        libc::RUSAGE_SELF
    };
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage fills the zeroed structure it is given.
    let usage = unsafe {
        if libc::getrusage(who, usage.as_mut_ptr()) != 0 {
            return unknown.to_owned();
        }
        usage.assume_init()
    };
    let value = usage.ru_maxrss as f64;
    let mib = if cfg!(target_os = "macos") {
        value / 1_048_576.0
    } else {
        value / 1024.0
    };
    format!("{mib:.1} MiB")
}

#[cfg(not(unix))]
fn peak(unknown: &str, _: bool) -> String {
    unknown.to_owned()
}

pub fn run(source: Option<PathBuf>, messages: &Messages) -> Result<(), String> {
    use_system_language(messages);
    let source = source.ok_or_else(|| messages.text("selftestFailed").to_owned())?;
    let folder = std::env::temp_dir().join(format!("winc-image-annotator-{}", std::process::id()));
    let result = create_private(&folder).and_then(|()| check_image(&source, &folder, messages));
    let _ = fs::remove_dir_all(&folder);
    result.map_err(|()| messages.text("selftestFailed").to_owned())
}

#[cfg(unix)]
fn create_private(folder: &Path) -> Check {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(folder)
        .map_err(|_| ())
}

#[cfg(not(unix))]
fn create_private(folder: &Path) -> Check {
    fs::create_dir(folder).map_err(|_| ())
}

fn check_image(source: &Path, folder: &Path, messages: &Messages) -> Check {
    let source = source.canonicalize().map_err(|_| ())?;
    let meta = fs::metadata(&source).map_err(|_| ())?;
    require(meta.is_file() && meta.len() <= LIMITS.file_bytes)?;
    let (content, target, output) = (
        folder.join("input"),
        folder.join("tile"),
        folder.join("output"),
    );
    fs::copy(&source, &content).map_err(|_| ())?;
    fs::write(&target, b"").map_err(|_| ())?;
    fs::write(&output, b"").map_err(|_| ())?;
    let alias = folder.join("TILE");
    if alias.exists() && alias.canonicalize().ok() == target.canonicalize().ok() {
        let lease = winc_plugin::Lease {
            token: 0,
            path: alias,
        };
        let protected = [target.as_path()];
        require(
            lease
                .open_output(&protected, u64::MAX, &Cancel::default(), false)
                .is_err(),
        )?;
    }
    let cancel = Cancel::default();
    let image =
        raster::decode(&fs::read(&content).map_err(|_| ())?, 16 << 20, &cancel).map_err(|_| ())?;
    let (w, h) = image.size();
    let side = 512.min(2 * w).min(2 * h);
    let runs = 20;
    let start = Instant::now();
    for _ in 0..runs {
        raster::tile(
            &image,
            (2 * u64::from(w), 2 * u64::from(h)),
            (0, 0, side, side),
            &cancel,
        )
        .map_err(|_| ())?;
    }
    let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(runs);
    let edge = w.min(h).min(256);
    let expected = raster::tile(
        &image,
        (u64::from(w), u64::from(h)),
        (0, 0, edge, edge),
        &cancel,
    )
    .map_err(|_| ())?;
    let memory = peak(messages.text("unknown"), false);
    let files = Files {
        source: &source,
        content: &content,
        target: &target,
        output: &output,
    };
    exercise(&files, image.size(), &expected, edge, messages)?;
    let saved =
        raster::decode(&fs::read(&output).map_err(|_| ())?, 16 << 20, &cancel).map_err(|_| ())?;
    require(saved.size() == image.size())?;
    require(saved.rgba[..4] == [220, 38, 38, 255])?;
    println!(
        "{}",
        messages.format(
            "summary",
            &[
                ("width:n", &w.to_string()),
                ("height:n", &h.to_string()),
                ("side:n", &side.to_string()),
                ("ms", &format!("{ms:.2}")),
            ]
        )
    );
    println!(
        "{}",
        messages.format(
            "memory",
            &[
                ("memory", &memory),
                ("child", &peak(messages.text("unknown"), true))
            ]
        )
    );
    println!("{}", messages.text("checks"));
    Ok(())
}

/// Sends `records` to a fresh plugin process, waits for every request to be answered, then
/// ends the session and returns everything the process sent.
fn exchange(records: &[Value]) -> Result<Vec<Value>, ()> {
    let mut child = Command::new(std::env::current_exe().map_err(|_| ())?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let mut input = child.stdin.take().ok_or(())?;
    let output = child.stdout.take().ok_or(())?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut output = BufReader::new(output);
        while let Some(frame) = wire::read_limited(&mut output, 64 << 20) {
            if tx.send(frame).is_err() {
                break;
            }
        }
    });
    let mut wanted = records.iter().filter(|r| r.get("id").is_some()).count();
    for record in records {
        wire::write(&mut input, record).map_err(|_| ())?;
    }
    let mut replies = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while wanted > 0 {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(frame) => {
                if frame.get("id").is_some() && frame.get("method").is_none() {
                    wanted -= 1;
                }
                replies.push(frame);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }
    wire::write(&mut input, &json!({"jsonrpc":"2.0","method":"winc/exit"})).map_err(|_| ())?;
    drop(input);
    replies.extend(rx.iter());
    require(child.wait().map_err(|_| ())?.success())?;
    Ok(replies)
}

/// The messages of a session, in the order they are sent.
#[derive(Default)]
struct Script(Vec<Value>);

impl Script {
    fn event(&mut self, method: &str, params: Value) {
        self.0
            .push(json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    fn ask(&mut self, number: u64, method: &str, params: Value) {
        self.0
            .push(json!({"jsonrpc":"2.0","id":number,"method":method,"params":params}));
    }
}

/// The members of every object in `parts`, the later ones winning.
fn join(parts: &[&Value]) -> Value {
    let mut all = serde_json::Map::new();
    for part in parts {
        if let Some(object) = part.as_object() {
            all.extend(object.clone());
        }
    }
    Value::Object(all)
}

struct Files<'a> {
    source: &'a Path,
    content: &'a Path,
    target: &'a Path,
    output: &'a Path,
}

fn exercise(
    files: &Files,
    size: (u32, u32),
    expected: &[u8],
    side: u32,
    messages: &Messages,
) -> Check {
    let page = json!({"page":PAGE,"tab":42});
    let path = json!({"path":files.source,"remote":null});
    let view = json!({"view":9,"snapshot":23});
    let bytes = fs::metadata(files.content).map_err(|_| ())?.len();
    let handle =
        |token: u64| json!({"token":token,"path":files.content,"remote":null,"bytes":bytes});
    let limits = json!({
        "pageSide":LIMITS.page_side,"pixelSide":LIMITS.pixel_side,"tileSide":LIMITS.tile_side,
        "inlineTileSide":LIMITS.inline_tile_side,"layerBytes":LIMITS.layer_bytes,
        "pageObjects":LIMITS.page_objects,"strokePoints":LIMITS.stroke_points,
        "textBoxCharacters":LIMITS.text_box_characters,"fileBytes":LIMITS.file_bytes});
    let region = join(&[
        &view,
        &json!({"index":0,"size":[size.0,size.1],"rect":[0,0,side,side],"scale":1,"devicePixelRatio":1}),
    ]);
    let mark = json!({"kind":"rectangle","color":"#dc2626","opacity":1,"width":2,"rect":[0,0,size.0,size.1]});
    let add = json!({"kind":"add","index":0,"object":mark});
    let edit = |version: u64, sequence: u64, operation: &Value| {
        join(&[
            &view,
            &json!({"version":version,"sequence":sequence,"operation":operation}),
        ])
    };
    let mut script = Script::default();
    script.event(
        "winc/initialize",
        json!({"protocol":1,"locale":messages.locale(),"capabilities":{
            "documentView":{"version":1,"formats":FORMATS,"features":["annotations"],"limits":limits},
            "hostRequests":REQUESTS,
            "events":["winc/saveFinished","winc/releaseView","$/cancelRequest"]}}),
    );
    script.event("winc/pageOpened", join(&[&page, &path]));
    let input = join(&[
        &json!({"kind":"file"}),
        &path,
        &json!({"content":handle(61)}),
    ]);
    script.ask(
        1,
        "winc/viewLayout",
        join(&[&page, &view, &path, &json!({"id":NODE,"input":input})]),
    );
    let target = json!({"token":78,"path":files.target,"remote":null});
    script.ask(
        2,
        "winc/viewTile",
        join(&[&region, &json!({"format":"rgbaFile","target":target})]),
    );
    script.ask(3, "winc/viewEdit", edit(0, 1, &add));
    script.ask(
        4,
        "winc/viewLayer",
        join(&[
            &view,
            &json!({"version":1,"kind":"objects","index":0,"start":0}),
        ]),
    );
    script.ask(
        5,
        "winc/viewTile",
        join(&[&region, &json!({"format":"rgbaBase64"})]),
    );
    let output = json!({"token":90,"path":files.output,"remote":null,"maxBytes":LIMITS.file_bytes});
    let save = json!({"version":1,"saveToken":"1:6","output":output});
    script.ask(6, "winc/save", join(&[&page, &view, &path, &save]));
    script.ask(7, "winc/viewEdit", edit(1, 2, &json!({"kind":"undo"})));
    script.event(
        "winc/saveFinished",
        json!({"page":PAGE,"tab":42,"version":1,"token":90,"saved":true}),
    );
    script.ask(8, "winc/viewEdit", edit(2, 3, &json!({"kind":"redo"})));
    script.ask(9, "winc/viewEdit", edit(1, 4, &add));
    script.event(
        "winc/pageMoved",
        json!({"page":PAGE,"tab":42,"path":files.content,"remote":null}),
    );
    let named = json!({"view":9,"snapshot":25,"version":3,"content":handle(91)});
    script.ask(12, "winc/revert", join(&[&page, &path, &named]));
    script.ask(
        13,
        "winc/viewLayer",
        join(&[
            &view,
            &json!({"version":3,"kind":"objects","index":0,"start":0}),
        ]),
    );
    let plain = json!({"view":9,"snapshot":26,"version":3,"content":handle(92)});
    script.ask(10, "winc/revert", join(&[&page, &plain]));
    script.ask(
        11,
        "winc/viewTile",
        join(&[&region, &json!({"format":"rgbaBase64"})]),
    );
    script.event("winc/pageClosed", page);
    let replies = exchange(&script.0)?;
    let find = |number: u64| {
        replies
            .iter()
            .find(|r| r["id"] == number && r.get("method").is_none())
    };
    let result = |number: u64| find(number).and_then(|r| r.get("result")).ok_or(());
    let code = |number: u64| {
        find(number)
            .and_then(|r| r["error"]["code"].as_i64())
            .ok_or(())
    };
    require(result(1)?["pages"] == json!([{"width":size.0,"height":size.1}]))?;
    require(result(2)? == &json!({"token":78,"bytes":expected.len()}))?;
    require(fs::read(files.target).map_err(|_| ())? == expected)?;
    require(
        result(3)?["dirty"] == true
            && result(4)?["objects"]
                .as_array()
                .is_some_and(|o| o.len() == 1),
    )?;
    let inline = result(5)?["data"].as_str().and_then(wire::decode);
    require(inline.as_deref() == Some(expected))?;
    let written = fs::metadata(files.output).map_err(|_| ())?.len();
    require(result(6)? == &json!({"version":1,"token":90,"bytes":written}))?;
    require(result(7)?["dirty"] == false && result(8)?["dirty"] == false)?;
    let dirty_at = |version: u64| {
        replies.iter().any(|r| {
            r["method"] == "winc/setDirty"
                && r["params"]["version"] == version
                && r["params"]["dirty"] == true
        })
    };
    require(dirty_at(1) && dirty_at(2))?;
    require(code(12)? == -32002)?;
    require(result(13)?["objects"] == result(4)?["objects"])?;
    require(result(10)?["canUndo"] == false && result(10)?["canRedo"] == false)?;
    require(code(9)? == -32002 && code(11)? == -32002)?;
    Ok(())
}
