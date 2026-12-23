use super::*;
use crate::{engine, layer::Layer, memory, world};
use std::io::BufReader;
use std::process::{Child, Command, Stdio};

type Test<T> = Result<T, Box<dyn std::error::Error>>;

fn use_system_language() {
    let language = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    let chinese = matches!(language.split('.').next(), Some("zh_CN" | "zh-CN" | "zh"));
    MESSAGES.select(if chinese { "zh-CN" } else { "en-US" });
}

fn check(ok: bool) -> Test<()> {
    if ok { Ok(()) } else { Err(tr("failed").into()) }
}

pub fn run() -> Test<()> {
    use_system_language();
    let file = std::env::args_os().nth(2).ok_or(tr("usage"))?;
    let mut measure = Command::new(std::env::current_exe()?)
        .arg("--measure")
        .arg(file)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = measure.try_wait()? {
            if let Some(code) = status.code() {
                std::process::exit(code);
            }
            return Err(tr("failed").into());
        }
        if Instant::now() >= deadline {
            let _ = measure.kill();
            let _ = measure.wait();
            return Err(tr("failed").into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn measure() -> Test<()> {
    use_system_language();
    memory::restrict_worker();
    let file = std::env::args_os().nth(2).ok_or(tr("usage"))?;
    let path = std::fs::canonicalize(file).map_err(|_| tr("source"))?;
    let bytes = world::local(&path).map_err(|_| tr("source"))?;
    let text = String::from_utf8(bytes).map_err(|_| tr("encoding"))?;
    let start = Instant::now();
    let project = world::Project::new(Some(&path), text.clone(), |file| {
        let real = file
            .canonicalize()
            .map_err(|e| typst::diag::FileError::from_io(e, file))?;
        if real != file {
            return Err(typst::diag::FileError::AccessDenied);
        }
        world::local(&real)
    })?;
    let doc = engine::compile(project).map_err(|e| {
        e.first()
            .map_or_else(|| tr("limit").to_owned(), |d| d.message.clone())
    })?;
    let compile = start.elapsed();
    if doc.missing_cjk {
        eprintln!("{}", font_warning());
    }
    let page = doc.pages.first().ok_or(tr("invalid"))?;
    let size = page.frame.size();
    let scale = 2.0_f64.min(2048.0 / size.x.to_pt().max(size.y.to_pt()));
    let w = (size.x.to_pt() * scale).round() as u32;
    let h = (size.y.to_pt() * scale).round() as u32;
    check(w > 0 && h > 0 && engine::check_images(&page.frame, scale))?;
    let mut count = 0;
    let start = Instant::now();
    let mut tiles = vec![];
    for y in (0..h).step_by(512) {
        for x in (0..w).step_by(512) {
            let rect = [x, y, (w - x).min(512), (h - y).min(512)];
            tiles.push((rect, (page.raster)(scale, Some(rect)).ok_or(tr("failed"))?));
            count += 1;
        }
    }
    let tile = start.elapsed() / count;
    let start = Instant::now();
    let layer = Layer::extract(&doc, 0).ok_or(tr("limit"))?;
    let extract = start.elapsed();
    let reference = (page.raster)(scale, None).ok_or(tr("failed"))?;
    check(reference.len() == (w * h * 4) as usize)?;
    let mut diff = 0;
    let mut seam = 0;
    for ([x, y, width, _], bytes) in tiles {
        for (n, row) in bytes.chunks_exact(width as usize * 4).enumerate() {
            let i = ((y as usize + n) * w as usize + x as usize) * 4;
            for (col, (a, b)) in row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(reference[i..].as_chunks::<4>().0.iter())
                .enumerate()
            {
                if a != b {
                    diff += 1;
                    if [(col + x as usize, w as usize), (n + y as usize, h as usize)]
                        .into_iter()
                        .any(|(v, side)| v > 0 && v + 1 < side && matches!(v % 512, 0 | 511))
                    {
                        seam += 1;
                    }
                }
            }
        }
    }
    let peak = memory::peak();
    let mut child = Command::new(std::env::current_exe()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let status = round_trip(&mut child, &path, &text, [w, h], scale, &layer.text);
    if status.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    status?;
    println!("{}", tr("summary"));
    println!(
        "{} | {:.2} | {:.3} ({}) | {:.3} | {} | {:.1} | {}",
        doc.pages.len(),
        compile.as_secs_f64() * 1000.0,
        tile.as_secs_f64() * 1000.0,
        count,
        extract.as_secs_f64() * 1000.0,
        layer.text.chars().count(),
        peak as f64 / 1048576.0,
        tr("passed")
    );
    println!(
        "{} {diff}/{} ({} {seam})",
        tr("comparison"),
        w * h,
        tr("edges")
    );
    Ok(())
}

fn round_trip(
    child: &mut Child,
    path: &Path,
    text: &str,
    size: [u32; 2],
    scale: f64,
    expected: &str,
) -> Test<()> {
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut input = child.stdin.take().unwrap();
    let mut exchange = |name: &str, params: Value, id: Option<u64>| -> Test<Value> {
        let mut message = json!({"jsonrpc":"2.0","method":name,"params":params});
        if let Some(i) = id {
            message["id"] = json!(i)
        }
        wire::write(&mut input, &message)?;
        if id.is_none() && name != "winc/pageOpened" {
            return Ok(Value::Null);
        }
        loop {
            let reply = wire::read(&mut output).ok_or(tr("failed"))?;
            if reply["method"] == "winc/notify" {
                continue;
            }
            if reply["method"] == "winc/readFile" {
                let file = Path::new(reply["params"]["path"].as_str().ok_or(tr("invalid"))?)
                    .canonicalize()?;
                check(file.starts_with(path.parent().ok_or(tr("invalid"))?))?;
                let data = world::local(&file)?;
                wire::write(
                    &mut input,
                    &json!({"jsonrpc":"2.0","id":reply["id"],"result":{"base64":wire::encode(&data)}}),
                )?;
                continue;
            }
            if id.is_none() {
                check(
                    reply["method"] == "winc/render"
                        && reply["params"]["nodes"][0]["type"] == "documentView",
                )?;
            } else {
                check(reply["id"] == json!(id) && reply.get("result").is_some())?;
            }
            return Ok(reply["result"].clone());
        }
    };
    let language = MESSAGES.locale();
    exchange(
        "winc/initialize",
        json!({"protocol":1,"locale":language,"capabilities":{"documentView":{
        "version":1,"formats":FORMATS,"features":FEATURES,"placements":["preview"]}}}),
        None,
    )?;
    exchange(
        "winc/pageOpened",
        json!({"page":PAGE,"tab":43,"preview":{"document":17,"revision":1,"language":"typst"},"path":path,"remote":null}),
        None,
    )?;
    exchange(
        "winc/documentOpened",
        json!({"document":17,"revision":1,"name":path.file_name().and_then(|s|s.to_str()),
        "path":path,"remote":null,"language":"typst","text":text,"readOnly":false,"modified":false}),
        None,
    )?;
    exchange(
        LAYOUT,
        json!({"page":PAGE,"tab":43,"id":NODE,"view":10,"snapshot":24,
        "input":{"kind":"document","document":17,"revision":1}}),
        Some(1),
    )?;
    let t = exchange(
        LAYER,
        json!({"view":10,"snapshot":24,"index":0,"kind":"text","start":0,"geometry":false}),
        Some(2),
    )?;
    check(t["text"] == expected && t["next"].is_null())?;
    let w = size[0].min(256);
    let h = size[1].min(256);
    let tile = exchange(
        TILE,
        json!({"view":10,"snapshot":24,"index":0,"format":"rgbaBase64",
        "size":size,"rect":[0,0,w,h],"scale":scale,"devicePixelRatio":2}),
        Some(3),
    )?;
    check(
        tile["data"]
            .as_str()
            .and_then(wire::decode)
            .is_some_and(|d| d.len() == (w * h * 4) as usize),
    )?;
    exchange("winc/releaseView", json!({"view":10,"snapshot":24}), None)?;
    exchange("winc/releaseView", json!({"view":10}), None)?;
    exchange("winc/exit", json!({}), None)?;
    Ok(())
}
