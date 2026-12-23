use super::*;
use crate::engine::{self, Snapshot};
use crate::layer::{Layer, Target};
use crate::world::{FILE_LIMIT, Project};
use std::path::Path;
use typst::diag::{FileError, FileResult};
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Point};
use winc_plugin::TileRequest;

fn include(path: &Path) -> FileResult<Vec<u8>> {
    let denied = FileError::AccessDenied;
    wire::write(std::io::stdout().lock(), &json!({"read":path})).map_err(|_| denied.clone())?;
    let mut answer = wire::read(std::io::stdin().lock()).ok_or(denied.clone())?;
    let bytes = match (answer["text"].is_string(), answer["base64"].as_str()) {
        (true, None) => match answer["text"].take() {
            Value::String(s) => s.into_bytes(),
            _ => return Err(denied),
        },
        (false, Some(b)) if b.len() <= FILE_LIMIT.div_ceil(3) * 4 => {
            wire::decode(b).ok_or(denied.clone())?
        }
        _ => return Err(denied),
    };
    if bytes.len() > FILE_LIMIT {
        return Err(denied);
    }
    Ok(bytes)
}

fn remote_include(path: &Path) -> FileResult<Vec<u8>> {
    include(path).map_err(|_| {
        let message = tr("remote").replace("{path}", &path.to_string_lossy());
        FileError::Other(Some(message.into()))
    })
}

struct View {
    doc: Snapshot,
    spec: Value,
    caps: ViewCaps,
}

fn open(mut spec: Value) -> Result<(View, Value), RpcError> {
    let Value::String(text) = spec["text"].take() else {
        return Err(invalid());
    };
    let host = &spec["remote"]["host"];
    let project = if host.is_string() {
        Project::new(
            spec["remote"]["path"].as_str().map(Path::new),
            text,
            remote_include,
        )
    } else {
        Project::new(spec["path"].as_str().map(Path::new), text, include)
    }
    .map_err(|_| invalid())?;
    let caps = ViewCaps::from_value(&spec);
    let doc = engine::compile(project).map_err(|errors| {
        if errors.is_empty() {
            return excessive();
        }
        let diagnostics: Vec<_> = errors
            .into_iter()
            .map(|d| {
                let (line, column) = d.location.as_ref().map_or((1, 1), |l| l.at);
                let path = d.location.and_then(|l| l.path);
                let (el, ec) = d.end.unwrap_or((line, column));
                let file = location(host, path.as_deref());
                json!({"path":file["path"],"remote":file["remote"],"line":line,"column":column,
                "endLine":el,"endColumn":ec,"severity":"error","message":d.message})
            })
            .collect();
        RpcError::new(Fault::Failed.code(), "compile").with_data(json!({"diagnostics":diagnostics}))
    })?;
    if doc.pages.len() > caps.limit("pages", 4096) as usize {
        return Err(excessive());
    }
    let mut pages = vec![];
    for page in &doc.pages {
        let width = page.frame.width().to_pt();
        let height = page.frame.height().to_pt();
        let side = caps.limit("pageSide", 1_000_000) as f64;
        if ![width, height].iter().all(|&v| v > 0.0 && v <= side)
            || !engine::check_images(&page.frame, 0.0)
        {
            return Err(excessive());
        }
        pages.push(json!({"width":width,"height":height}));
    }
    let result = json!({"pages":pages,"version":0,"readOnly":true,"canUndo":false,
        "canRedo":false,"features":spec["features"]});
    Ok((View { doc, spec, caps }, result))
}

fn position(pos: PagedPosition) -> Value {
    json!({"index":pos.page.get()-1,"x":pos.point.x.to_pt(),"y":pos.point.y.to_pt()})
}

impl View {
    fn limit(&self, field: &str, ceiling: usize) -> usize {
        self.caps.limit(field, ceiling as u64) as usize
    }

    fn page(&self, p: &Value) -> Result<&engine::Sheet, RpcError> {
        self.doc
            .pages
            .get(number(&p["index"])? as usize)
            .ok_or_else(invalid)
    }

    fn map(&self, p: &Value) -> Reply {
        if !matches!(p["purpose"].as_str(), Some("scroll" | "jump"))
            || p.get("source").is_some() == p.get("position").is_some()
        {
            return Err(invalid());
        }
        if let Some(s) = p.get("source") {
            if s["document"] != self.spec["document"] || s["revision"] != self.spec["revision"] {
                return Err(stale());
            }
            let at = cursor(s)?;
            return Ok(
                (self.doc.forward)(at).map_or(Value::Null, |pos| json!({"position":position(pos)}))
            );
        }
        let q = &p["position"];
        let frame = &self.page(q)?.frame;
        let x = q["x"].as_f64().ok_or_else(invalid)?;
        let y = q["y"].as_f64().ok_or_else(invalid)?;
        if !(0.0..=frame.width().to_pt()).contains(&x)
            || !(0.0..=frame.height().to_pt()).contains(&y)
        {
            return Err(invalid());
        }
        let pos = PagedPosition {
            page: (number(&q["index"])? as usize + 1)
                .try_into()
                .map_err(|_| invalid())?,
            point: Point::new(Abs::pt(x), Abs::pt(y)),
        };
        let Some(loc) = (self.doc.inverse)(pos) else {
            return Ok(Value::Null);
        };
        let file = location(&self.spec["remote"]["host"], loc.path.as_deref());
        Ok(
            json!({"source":{"path":file["path"],"remote":file["remote"],
            "document":loc.root.then_some(&self.spec["document"]),
            "revision":loc.root.then_some(&self.spec["revision"]),
            "line":loc.at.0,"column":loc.at.1}}),
        )
    }

    fn tile(&self, p: &Value, pixels: &mut Vec<u8>) -> Reply {
        let page = self.page(p)?;
        let format = p["format"].as_str().ok_or_else(invalid)?;
        if !self.caps.has_format(format) {
            return Err(invalid());
        }
        if format == "svg" {
            let svg = (page.vector)();
            if svg.len() > 1 << 20
                || svg.contains("<image")
                || svg.contains("data:")
                || svg.split("href=").skip(1).any(|a| !a.starts_with("\"#"))
                || svg.split("url(").skip(1).any(|a| !a.starts_with('#'))
            {
                return Err(RpcError::new(Fault::Limit.code(), "raster"));
            }
            return Ok(json!({"svg":svg}));
        }
        let tile = TileRequest::parse(p, &self.caps)?;
        let scale = tile.scale;
        if (page.frame.width().to_pt() * scale).round() != tile.size[0] as f64
            || (page.frame.height().to_pt() * scale).round() != tile.size[1] as f64
        {
            return Err(invalid());
        }
        if !engine::check_images(&page.frame, scale) {
            return Err(excessive());
        }
        let bytes = (page.raster)(scale, Some(tile.rect)).ok_or_else(failed)?;
        if format == "rgbaFile" {
            *pixels = bytes;
            return Ok(Value::Null);
        }
        Ok(json!({"data":wire::encode(&bytes)}))
    }

    fn layer(&self, p: &Value) -> Reply {
        if p["kind"] != "text" {
            return Err(invalid());
        }
        self.page(p)?;
        let index = number(&p["index"])? as usize;
        let start = number(&p["start"])? as usize;
        let geometry = p["geometry"].as_bool().ok_or_else(invalid)?;
        let data = Layer::extract(&self.doc, index).ok_or_else(excessive)?;
        if data.text.len() > self.limit("pageTextBytes", 262144)
            || data.runs.iter().map(|r| r.clusters.len()).sum::<usize>()
                > self.limit("pageClusters", 65536)
            || data.links.len() > self.limit("pageLinks", 4096)
        {
            return Err(excessive());
        }
        let total = data.text.chars().count();
        if start > total
            || (start != 0 && start != total && !data.runs.iter().any(|r| r.start == start))
        {
            return Err(invalid());
        }
        let max = self.limit("layerBytes", 524288);
        let first = data.runs.partition_point(|r| r.start < start);
        let mut last = data.runs.len();
        loop {
            let end = data.runs.get(last).map_or(total, |r| r.start);
            let text: String = data.text.chars().skip(start).take(end - start).collect();
            let mut result = json!({"start":start,"text":text,"next":(end<total).then_some(end)});
            if geometry {
                let chunk = &data.runs[first..last];
                let runs:Vec<_> = chunk.iter().map(|r| json!({
                    "start":r.start,"end":r.end,"line":r.line,"level":u8::from(r.rtl),
                    "direction":if r.rtl {"rtl"} else {"ltr"},"quad":r.quad,"clusters":r.clusters
                })).collect();
                let mut links = vec![];
                if self.caps.has_feature("links") {
                    for link in &data.links {
                        let range = link.range(chunk);
                        if range.is_none() && (first != 0 || link.range(&data.runs).is_some()) {
                            continue;
                        }
                        let (a, b) = range.unwrap_or((start, start));
                        let target = match &link.target {
                            Target::Url(url) => json!({"kind":"url","url":url}),
                            Target::Page(pos) => {
                                let mut t = position(*pos);
                                t["kind"] = json!("page");
                                t
                            }
                        };
                        links.push(json!({"start":a,"end":b,"quad":link.quad,"target":target}));
                    }
                }
                result["runs"] = Value::Array(runs);
                result["links"] = Value::Array(links);
            }
            if serde_json::to_vec(&result).unwrap().len() <= max {
                return Ok(result);
            }
            if last <= first + 1 {
                return Err(excessive());
            }
            last = first + (last - first) / 2;
        }
    }

    fn request(&self, m: &Value, pixels: &mut Vec<u8>) -> Reply {
        let p = &m["params"];
        match m["method"].as_str() {
            Some(TILE) => self.tile(p, pixels),
            Some(LAYER) if self.caps.has_feature("text") => self.layer(p),
            Some(MAP) if self.caps.has_feature("sourceMap") => self.map(p),
            _ => Err(Fault::Method.into()),
        }
    }
}

pub fn worker() {
    crate::memory::restrict_worker();
    let mut views = HashMap::<u64, View>::new();
    loop {
        let Some(mut m) = wire::read(std::io::stdin().lock()) else {
            return;
        };
        if let Some(keep) = m["retain"].as_array() {
            views.retain(|id, _| keep.iter().any(|v| v == id));
            typst::comemo::evict(0);
            continue;
        }
        let Some(snapshot) = m["params"]["snapshot"].as_u64() else {
            return;
        };
        let mut pixels = vec![];
        let mut missing_cjk = false;
        let response = if m["method"] == LAYOUT {
            MESSAGES.select(m["spec"]["locale"].as_str().unwrap_or_default());
            open(m["spec"].take()).map(|(v, layout)| {
                missing_cjk = v.doc.missing_cjk;
                views.insert(snapshot, v);
                layout
            })
        } else {
            views
                .get(&snapshot)
                .ok_or_else(stale)
                .and_then(|v| v.request(&m, &mut pixels))
        };
        typst::comemo::evict(0);
        let mut body = match response {
            Ok(result) => json!({"result":result}),
            Err(e) => json!({"error":e.to_value(&MESSAGES)}),
        };
        if missing_cjk {
            body["fontWarning"] = json!(font_warning());
        }
        use std::io::Write;
        if !pixels.is_empty() {
            body["pixels"] = json!(pixels.len());
        }
        let mut out = std::io::stdout().lock();
        if wire::write(&mut out, &body).is_err()
            || out.write_all(&pixels).is_err()
            || out.flush().is_err()
        {
            return;
        }
    }
}
