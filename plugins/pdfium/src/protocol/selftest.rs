//! Measure a supplied PDF and check editing on a disposable two-page fixture.

use super::{Limits, messages};
use crate::engine::Document;
use crate::model::{Failure, Mark, Res, bound, require};
use crate::native;
use crate::sample::sample;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Instant;
use winc_plugin::{Messages, wire};

fn language() -> &'static str {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .filter(|tag| tag.starts_with("zh_CN") || tag.starts_with("zh-CN"))
        .map_or("en-US", |_| "zh-CN")
}

/// Runs the checks and prints the summary. A failure prints its message and ends the process.
pub fn run(file: Option<PathBuf>) {
    let messages = messages();
    messages.select(language());
    match check(&messages, file.as_deref()) {
        Ok(summary) => println!("{summary}"),
        Err(failure) => {
            let key = match failure {
                Failure::Font => "font",
                Failure::Missing => "missing",
                _ => "selftest",
            };
            eprintln!("{}", messages.text(key));
            std::process::exit(1);
        }
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new() -> Res<Self> {
        let path =
            std::env::temp_dir().join(format!("winc-pdfium-selftest-{}", std::process::id()));
        #[cfg(unix)]
        let created = {
            let mut builder = fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&path)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&path);
        created.map_err(|_| Failure::Failed)?;
        Ok(Self(path))
    }

    fn file(&self, name: &str, data: &[u8]) -> Res<PathBuf> {
        let path = self.0.join(name);
        fs::write(&path, data).map_err(|_| Failure::Failed)?;
        Ok(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(messages: &Messages, file: Option<&Path>) -> Res<String> {
    let exe = std::env::current_exe().map_err(|_| Failure::Failed)?;
    native::load(exe.parent().ok_or(Failure::Failed)?)?;
    let fixture = sample();
    let folder = Folder::new()?;
    let data = match file {
        Some(path) => {
            let length = fs::metadata(path).map_err(|_| Failure::Failed)?.len();
            bound(length <= 256 << 20)?;
            fs::read(path).map_err(|_| Failure::Failed)?
        }
        None => fixture.clone(),
    };
    let (pages, tiles, ms, chars, text) = {
        let mut doc = Document::new(Arc::new(data), true)?;
        let pages = doc.sizes.len();
        let size = doc.sizes[0].map(|side| ((side * 2.0).round_ties_even() as u32).max(512));
        bound(size[0].max(size[1]) <= 131072)?;
        let tiles = 16;
        let start = Instant::now();
        for i in 0..tiles {
            let x = (i % 4) * (size[0] - 512) / 3;
            let y = (i / 4) * (size[1] - 512) / 3;
            require(doc.tile(0, size, [x, y, 512, 512])?.len() == 1_048_576)?;
        }
        let ms = 1000.0 * start.elapsed().as_secs_f64() / f64::from(tiles);
        let start = Instant::now();
        let chars = doc.text(0, true, true)?.words.chars().count();
        (
            pages,
            tiles,
            ms,
            chars,
            1000.0 * start.elapsed().as_secs_f64(),
        )
    };
    let (frames, staged) = exercise(&folder, &fixture)?;
    let marks = appearances(&fixture, &staged)?;
    let mut summary = format!(
        "{}{}",
        messages.format(
            "summary",
            &[
                ("pages", &pages.to_string()),
                ("tiles", &tiles.to_string()),
                ("ms", &format!("{ms:.2}")),
                ("chars", &chars.to_string()),
                ("text", &format!("{text:.2}")),
            ]
        ),
        messages.format(
            "checks",
            &[
                ("marks", &marks.to_string()),
                ("frames", &frames.to_string())
            ]
        )
    );
    if let Some(peak) = peak_memory() {
        summary += &messages.format("memory", &[("rss", &format!("{peak:.1}"))]);
    }
    Ok(summary)
}

#[cfg(unix)]
fn peak_memory() -> Option<f64> {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is a writable structure.
    (unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } == 0).then(|| {
        let unit = if cfg!(target_os = "macos") {
            1_048_576.0
        } else {
            1024.0
        };
        usage.ru_maxrss as f64 / unit
    })
}

#[cfg(not(unix))]
fn peak_memory() -> Option<f64> {
    None
}

/// Drives the service through its pipes with disposable leases. Returns the number of replies
/// and the saved file.
fn exercise(folder: &Folder, fixture: &[u8]) -> Res<(usize, Vec<u8>)> {
    let path = folder.file("report.pdf", fixture)?;
    let content = folder.file("input", fixture)?;
    let target = folder.file("tile", b"")?;
    let output = folder.file("output", b"")?;
    let original = json!({"path":path,"remote":null});
    let handle = json!({"token":61,"path":content,"remote":null,"bytes":fixture.len()});
    let root = json!({"page":"pdf","tab":42});
    let mount = json!({"view":9,"snapshot":23});
    let caps = json!({"version":1,"formats":["rgbaFile","rgbaBase64"],"features":["text","links","annotations"],
        "limits":Limits::default().to_value()});
    let tile =
        json!({"index":0,"size":[1224,1584],"rect":[0,0,256,256],"scale":2,"devicePixelRatio":2});
    let stroke = json!({"kind":"pen","points":[[10,10,0.5],[40,40,null]],"color":"#2563eb","opacity":1,"width":3});
    let add = json!({"kind":"add","index":0,"object":stroke});
    let mut messages: Vec<Value> = Vec::new();
    let mut send = |method: &str, params: Value, id: Option<u64>| {
        let mut item = json!({"jsonrpc":"2.0","method":format!("winc/{method}"),"params":params});
        if let Some(id) = id {
            item["id"] = json!(id);
        }
        messages.push(item);
    };
    let join = |parts: &[&Value]| {
        let mut merged = serde_json::Map::new();
        for part in parts {
            if let Some(map) = part.as_object() {
                merged.extend(map.clone());
            }
        }
        Value::Object(merged)
    };
    send(
        "initialize",
        json!({"protocol":1,"capabilities":{"documentView":caps}}),
        None,
    );
    send("pageOpened", join(&[&root, &original]), None);
    let source = join(&[&json!({"kind":"file","content":handle}), &original]);
    send(
        "viewLayout",
        join(&[&mount, &root, &json!({"id":"output","input":source})]),
        Some(1),
    );
    send(
        "viewTile",
        join(&[&mount, &tile, &json!({"format":"rgbaBase64"})]),
        Some(2),
    );
    let lease = json!({"path":target,"remote":null,"token":78});
    send(
        "viewTile",
        join(&[&mount, &tile, &json!({"format":"rgbaFile","target":lease})]),
        Some(3),
    );
    send(
        "viewLayer",
        join(&[
            &mount,
            &json!({"index":0,"start":0,"kind":"text","geometry":true}),
        ]),
        Some(4),
    );
    send(
        "viewEdit",
        join(&[&mount, &json!({"version":0,"sequence":1,"operation":add})]),
        Some(5),
    );
    let staging = json!({"path":output,"token":90,"remote":null,"maxBytes":1 << 20});
    send(
        "save",
        join(&[
            &mount,
            &root,
            &original,
            &json!({"version":1,"saveToken":"check","output":staging}),
        ]),
        Some(6),
    );
    send(
        "viewEdit",
        join(&[&mount, &json!({"version":1,"sequence":2,"operation":add})]),
        Some(7),
    );
    send(
        "saveFinished",
        join(&[&root, &json!({"version":1,"token":90,"saved":true})]),
        None,
    );
    send(
        "viewEdit",
        join(&[
            &mount,
            &json!({"version":2,"sequence":3,"operation":{"kind":"undo"}}),
        ]),
        Some(8),
    );
    send(
        "viewEdit",
        join(&[
            &mount,
            &json!({"version":3,"sequence":4,"operation":{"kind":"redo"}}),
        ]),
        Some(9),
    );
    send(
        "viewLayer",
        join(&[
            &mount,
            &json!({"index":0,"start":0,"version":4,"kind":"objects"}),
        ]),
        Some(10),
    );
    let stale = json!({"token":92,"path":output,"remote":null,"bytes":0});
    send(
        "revert",
        join(&[
            &root,
            &original,
            &json!({"view":9,"snapshot":26,"version":4,"content":stale}),
        ]),
        Some(11),
    );
    send(
        "viewLayer",
        join(&[
            &mount,
            &json!({"index":0,"start":0,"version":4,"kind":"objects"}),
        ]),
        Some(12),
    );
    let fresh = folder.file("fresh", fixture)?;
    let replacement = json!({"token":93,"path":fresh,"remote":null,"bytes":fixture.len()});
    send(
        "revert",
        join(&[
            &root,
            &original,
            &json!({"view":9,"snapshot":27,"version":4,"content":replacement}),
        ]),
        Some(13),
    );
    send("pageClosed", root.clone(), None);
    let exit = json!({"jsonrpc":"2.0","method":"winc/exit","params":{}});
    let mut child = Command::new(std::env::current_exe().map_err(|_| Failure::Failed)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Failure::Failed)?;
    let mut stdin = child.stdin.take().ok_or(Failure::Failed)?;
    let (replied, done) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        for message in &messages {
            if wire::write(&mut stdin, message).is_err() {
                return;
            }
        }
        // Exit cancels what is still running, so it follows the last reply.
        let _ = done.recv();
        let _ = wire::write(&mut stdin, &exit);
    });
    let mut stdout = std::io::BufReader::new(child.stdout.take().ok_or(Failure::Failed)?);
    let (mut replies, mut reports): (HashMap<u64, Value>, Vec<bool>) = (HashMap::new(), Vec::new());
    while let Some(message) = wire::read(&mut stdout) {
        if let Some(id) = message["id"].as_u64() {
            replies.insert(id, message);
            if replies.len() == 13 {
                let _ = replied.send(());
            }
        } else if message["method"] == "winc/setDirty" {
            reports.push(message["params"]["dirty"].as_bool().unwrap_or(false));
        }
    }
    let _ = writer.join();
    require(child.wait().is_ok_and(|status| status.success()))?;
    require(
        replies
            .remove(&11)
            .is_some_and(|m| m.get("error").is_some()),
    )?;
    let mut values: HashMap<u64, Value> = HashMap::new();
    for (id, message) in &replies {
        values.insert(*id, message.get("result").cloned().ok_or(Failure::Failed)?);
    }
    let value = |id: u64| values.get(&id).ok_or(Failure::Failed);
    require(value(1)?["pages"].as_array().map(Vec::len) == Some(2))?;
    require(value(4)?["links"].as_array().map(Vec::len) == Some(2))?;
    let inline =
        wire::decode(value(2)?["data"].as_str().unwrap_or_default()).ok_or(Failure::Failed)?;
    require(
        value(3)?["bytes"] == 262144 && fs::read(&target).map_err(|_| Failure::Failed)? == inline,
    )?;
    let saved = fs::read(&output).map_err(|_| Failure::Failed)?;
    require(
        fs::read(&path).map_err(|_| Failure::Failed)? == fixture
            && value(6)?["bytes"] == saved.len(),
    )?;
    require(
        value(8)?["dirty"] == false && value(9)?["dirty"] == true && reports.get(3) == Some(&true),
    )?;
    require(value(10)?["objects"].as_array().map(Vec::len) == Some(2) && value(10)? == value(12)?)?;
    require(value(13)?["canUndo"] == false && reports.last() == Some(&false))?;
    Ok((replies.len() + 1, saved))
}

fn mark(uid: String, tool: &str, weight: Value, shape: Value, alpha: Value, caption: &str) -> Mark {
    Mark {
        uid,
        tool: tool.into(),
        colour: "#ff0000".into(),
        alpha,
        weight,
        shape,
        caption: caption.into(),
    }
}

/// Saves marks of every kind, reopens the result and compares what it draws and says.
fn appearances(source: &[u8], staged: &[u8]) -> Res<usize> {
    let caption = "中文，Winc。\n保存好了！";
    let kinds = [
        ("pen", json!([[20, 110, 0.7], [90, 115, 0.5]])),
        ("highlighter", json!([[20, 150, null], [90, 150, null]])),
        ("ellipse", json!([20, 180, 120, 40])),
        ("text", json!([20, 240, 150, 40])),
        ("rectangle", json!([20, 300, 60, 30])),
        ("arrow", json!([[20, 350], [100, 350]])),
    ];
    let marks: Vec<Mark> = kinds
        .into_iter()
        .enumerate()
        .map(|(i, (kind, shape))| {
            mark(
                format!("a{}", i.to_string().repeat(32)),
                kind,
                if kind == "text" { json!(12) } else { json!(5) },
                shape,
                if kind == "highlighter" {
                    json!(0.4)
                } else {
                    json!(1)
                },
                if kind == "text" { caption } else { "" },
            )
        })
        .collect();
    let saved = Document::new(Arc::new(staged.to_vec()), true)?;
    let mut doc = Document::new(Arc::new(source.to_vec()), true)?;
    require(saved.marks.get(&0).map(Vec::len) == Some(1) && saved.foreign == doc.foreign)?;
    let text = doc.text(0, true, true)?;
    require(text.words == "fi中文😀e\u{301}Z fi\r\nZ" && text.words.chars().count() == 14)?;
    require(
        text.groups.iter().map(|g| g.1).collect::<Vec<_>>() == [2, 3, 4, 5, 7, 8, 9, 11, 13, 14],
    )?;
    let near = |a: f64, b: f64| (a - b).abs() < 1e-3;
    require(
        matches!(text.links.get(1).map(|l| &l.3), Some(crate::text::Target::Page(1, x, y)) if near(*x, 100.0) && near(*y, 50.0)),
    )?;
    require(
        matches!(text.links.first().map(|l| &l.3), Some(crate::text::Target::Url(u)) if u == "https://example.org/"),
    )?;
    let four_lines = "One\nTwo\nThree\nFour";
    let mut small = mark(
        format!("a{}", "c".repeat(32)),
        "text",
        json!(12),
        json!([20, 780, 120, 10]),
        json!(1),
        four_lines,
    );
    small.colour = "#111827".into();
    let mut fitted = small.clone();
    fitted.shape = saved.validate(0, &small.to_value())?;
    let shape = fitted.rect()?;
    require(shape[2] == 120.0 && shape[1] + shape[3] <= 792.0)?;
    let mut second = vec![];
    for m in &marks {
        let mut copy = m.clone();
        copy.uid = format!("ab{}", &m.uid[2..]);
        second.push(copy);
    }
    let first: Vec<Value> = marks.iter().chain([&fitted]).map(Mark::to_value).collect();
    let records = [(0, first), (1, second.iter().map(Mark::to_value).collect())];
    let data = Arc::new(saved.save(&records, 1 << 20)?.as_ref().clone());
    let mut reopened = Document::new(data.clone(), true)?;
    let mut viewer = Document::new(data.clone(), false)?;
    for i in 0..2 {
        require(doc.text(i, true, true)? == reopened.text(i, true, true)?)?;
        require(reopened.foreign[i] == doc.foreign[i])?;
        let size = doc.sizes[i].map(|side| side as u32);
        for y in [95, 135, 170, 230, 290, 340] {
            let rect = [5, y, 155, 45];
            let base = doc.tile(i, size, rect)?;
            require(reopened.tile(i, size, rect)? == base)?;
            require(viewer.tile(i, size, rect)? != base)?;
        }
    }
    let rect = [280, 210, 100, 100];
    let original = doc.tile(0, [612, 792], rect)?;
    require(
        original == viewer.tile(0, [612, 792], rect)?
            && original.iter().min().is_some_and(|m| *m < 255),
    )?;
    // The visible stamp text is read independently of the editable record.
    let flat = Document::new(data.clone(), false)?;
    require(flat.flatten(0)?)?;
    let visible = flat.text(0, false, false)?.words.replace("\r\n", "\n");
    require(visible.contains(caption))?;
    require(reopened.marks[&0].last() == Some(&fitted) && visible.contains(four_lines))?;
    Ok(reopened.marks.values().map(Vec::len).sum())
}
