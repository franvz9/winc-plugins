//! 把单元格输出转成 Winc 节点，并限制可见单元格可以使用的资源。

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use winc_plugin::wire;

use crate::lang::{tr, trf};
use crate::link::Link;
use crate::nodes::{Node, Span, WebCard};
use crate::util::{self, clip};

static DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"data:(image/(?:png|jpeg|gif|webp|svg\+xml));base64,([\w+/=]+)")
        .expect("pattern is valid")
});

const IMAGE_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/svg+xml",
];
const FLUSH_BYTES: usize = 2_000_000;
const FRAME: Duration = Duration::from_millis(80);
const STORE_BYTES: usize = 60 << 20;
const STORE_COUNT: usize = 4000;

/// 转换超出了限额。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit;

pub type Res<T> = Result<T, Limit>;

pub fn card_title_key(title: &str) -> &'static str {
    match title {
        "HTML output" => "card.html",
        "JavaScript output" => "card.javascript",
        "Bokeh plot" => "card.bokeh",
        "HoloViews plot" => "card.holoviews",
        "Plotly chart" => "card.plotly",
        "Vega-Lite chart" => "card.vegaLite",
        _ => "card.map",
    }
}

/// 设置 JSON 节点成员的辅助函数。
pub trait NodeExt {
    fn with(self, name: &str, value: impl Into<Value>) -> Self;
    fn set(&mut self, name: &str, value: impl Into<Value>);
}

impl NodeExt for Value {
    fn with(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.set(name, value);
        self
    }

    fn set(&mut self, name: &str, value: impl Into<Value>) {
        if let Value::Object(map) = self {
            map.insert(name.to_owned(), value.into());
        }
    }
}

/// 文本节点，最多 100000 个字符。
pub fn text(value: &str) -> Value {
    json!({"type": "text", "text": clip(value, 100000)})
}

pub fn button(action: &str, title: &str) -> Value {
    json!({"type": "button", "id": action, "text": clip(title, 2000)})
}

pub fn boxed(children: Vec<Value>) -> Value {
    json!({"type": "box", "children": children})
}

/// 消息某一部分的字节数。
pub fn size(node: &Value) -> usize {
    serde_json::to_vec(node).map_or(0, |v| v.len())
}

struct Pending {
    mime: String,
    data: String,
}

/// 页面可见部分引用的图片。它们按内容只上传一次，空间不足时先丢弃没人引用的图片。
pub struct Images {
    link: Rc<dyn Link>,
    pending: IndexMap<String, Pending>,
    stored: IndexMap<String, usize>,
    refs: HashMap<String, usize>,
    total: usize,
    /// 下一批图片发出的时间。
    pub due: Option<Instant>,
}

impl Images {
    pub fn new(link: Rc<dyn Link>) -> Self {
        Self {
            link,
            pending: IndexMap::new(),
            stored: IndexMap::new(),
            refs: HashMap::new(),
            total: 0,
            due: None,
        }
    }

    /// 存储 base64 形式的图片并返回它的 key。
    pub fn retain(&mut self, mime: &str, data: &str) -> Res<String> {
        if !IMAGE_MIMES.contains(&mime) {
            return Err(Limit);
        }
        let raw = data.as_bytes();
        let body = raw
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'+' || **b == b'/')
            .count();
        let padding = raw.len() - body;
        if !data.is_ascii() || body == 0 || padding > 2 || !raw[body..].iter().all(|b| *b == b'=') {
            return Err(Limit);
        }
        let length = (raw.len() / 4 * 3).saturating_sub(padding);
        let limit = if mime == "image/svg+xml" {
            2_097_152
        } else {
            3_000_000
        };
        if length == 0 || length > limit || !raw.len().is_multiple_of(4) {
            return Err(Limit);
        }
        let key = util::hex(&Sha256::digest(raw));
        if !self.stored.contains_key(&key) {
            let cost = length + 384;
            while self.total + cost > STORE_BYTES || self.stored.len() >= STORE_COUNT {
                let old = self
                    .stored
                    .keys()
                    .find(|k| !self.refs.contains_key(*k))
                    .cloned()
                    .ok_or(Limit)?;
                self.total -= self.stored.shift_remove(&old).unwrap_or(0);
                if self.pending.shift_remove(&old).is_none() {
                    self.link
                        .notify("winc/putImage", json!({"key": old, "data": null}));
                }
            }
            self.total += cost;
            self.stored.insert(key.clone(), cost);
            self.pending.insert(
                key.clone(),
                Pending {
                    mime: mime.to_owned(),
                    data: data.to_owned(),
                },
            );
            if self.due.is_none() {
                self.due = Some(Instant::now());
            }
        }
        *self.refs.entry(key.clone()).or_insert(0) += 1;
        Ok(key)
    }

    pub fn release(&mut self, keys: &[String]) {
        for key in keys {
            if let Some(n) = self.refs.get_mut(key) {
                *n -= 1;
                if *n == 0 {
                    self.refs.remove(key);
                }
            }
        }
    }

    /// 在预算内发送等待中的图片，并安排其余图片。
    pub fn flush(&mut self) {
        self.due = None;
        let mut budget = FLUSH_BYTES as i64;
        while budget > 0 {
            let Some((key, message)) = self.pending.shift_remove_index(0) else {
                break;
            };
            if !self.refs.contains_key(&key) {
                self.total -= self.stored.shift_remove(&key).unwrap_or(0);
                continue;
            }
            budget -= message.data.len() as i64 + 1024;
            self.link.notify(
                "winc/putImage",
                json!({"key": key, "mime": message.mime, "data": message.data}),
            );
        }
        if !self.pending.is_empty() {
            self.due = Some(Instant::now() + FRAME);
        }
    }

    /// 发送在 `now` 到期的内容。
    pub fn tick(&mut self, now: Instant) {
        if self.due.is_some_and(|d| d <= now) {
            self.flush();
        }
    }

    pub fn clear_timer(&mut self) {
        self.due = None;
    }
}

/// 单元格的控件回报的内容。
#[derive(Clone, Debug)]
pub enum Target {
    Model(String),
    Card(Rc<WebCard>),
}

/// 一个单元格输出的转换，以及它已经用掉的资源。
#[derive(Clone)]
pub struct Native {
    prefix: String,
    pub keys: Vec<String>,
    pub events: HashMap<String, Target>,
    pub inputs: HashMap<String, String>,
    occurrences: HashMap<String, usize>,
    pub controls: usize,
    pub cells: usize,
    pub count: usize,
    pub blocks: usize,
    pub characters: usize,
    spans: usize,
    tips: usize,
}

impl Native {
    pub fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
            keys: Vec::new(),
            events: HashMap::new(),
            inputs: HashMap::new(),
            occurrences: HashMap::new(),
            controls: 0,
            cells: 0,
            count: 0,
            blocks: 0,
            characters: 0,
            spans: 0,
            tips: 0,
        }
    }

    /// 为一个条目复制的副本，这样失败的条目只退回它自己添加的图片。
    pub fn fork(&self) -> Self {
        Self {
            keys: Vec::new(),
            ..self.clone()
        }
    }

    pub fn dispose(&mut self, images: &mut Images) {
        images.release(&self.keys);
        self.keys.clear();
    }

    pub fn image(&mut self, images: &mut Images, mime: &str, data: &str) -> Res<String> {
        let key = images.retain(mime, data)?;
        self.keys.push(key.clone());
        Ok(key)
    }

    /// 把 data URI 中的图片换成已存储图片后的 Markdown。
    pub fn markdown(&mut self, images: &mut Images, source: &str) -> Res<Value> {
        let mut out = String::with_capacity(source.len());
        let mut last = 0;
        for found in DATA.captures_iter(source) {
            let whole = found.get(0).expect("group zero exists");
            out.push_str(&source[last..whole.start()]);
            out.push_str("winc-image:");
            out.push_str(&self.image(images, &found[1], &found[2])?);
            last = whole.end();
        }
        out.push_str(&source[last..]);
        self.blocks += out.matches('\n').count() + 1;
        if self.blocks > 640 || out.len() > 65536 {
            return Err(Limit);
        }
        if out.contains('|') {
            let rows: Vec<usize> = util::splitlines(&out)
                .into_iter()
                .filter(|l| l.contains('|'))
                .map(|l| l.matches('|').count() + 1)
                .collect();
            let widest = rows.iter().copied().max().unwrap_or(0);
            self.cells += widest * rows.len();
            if widest > 256 || self.cells > 9000 {
                return Err(Limit);
            }
        }
        Ok(json!({"type": "markdown", "source": out}))
    }

    fn media(&mut self, images: &mut Images, node: &Node) -> Res<Value> {
        let (mut result, width, height) = match node {
            Node::Image(image) => {
                let mut result =
                    json!({"type": "image", "key": self.image(images, &image.mime, &image.data)?});
                if let Some(alt) = image.alt.as_deref().filter(|a| !a.is_empty()) {
                    result.set("alt", clip(alt, 2000));
                }
                (result, image.width, image.height)
            }
            Node::Chart(_) | Node::Svg(_) => {
                let source = match node {
                    Node::Chart(chart) => chart.svg.as_str(),
                    Node::Svg(svg) => svg.source.as_str(),
                    _ => "",
                };
                let data = wire::encode(source.as_bytes());
                let mut result =
                    json!({"type": "svg", "key": self.image(images, "image/svg+xml", &data)?});
                if let Node::Chart(chart) = node
                    && self.tips < 1000
                {
                    let tips = &chart.hotspots[..chart.hotspots.len().min(1000 - self.tips)];
                    self.tips += tips.len();
                    let list: Vec<Value> = tips
                        .iter()
                        .map(|h| json!({"x": h.x, "y": h.y, "w": h.w, "h": h.h, "tooltip": clip(&h.tooltip, 500)}))
                        .collect();
                    result.set("hotspots", list);
                }
                match node {
                    Node::Chart(c) => (result, Some(c.width), Some(c.height)),
                    Node::Svg(s) => (result, s.width, s.height),
                    _ => (result, None, None),
                }
            }
            _ => return Err(Limit),
        };
        for (name, value) in [("width", width), ("height", height)] {
            if let Some(value) = value.filter(|v| *v != 0) {
                result.set(name, value.min(4096));
            }
        }
        Ok(result)
    }

    pub fn convert(&mut self, images: &mut Images, node: &Node, depth: usize) -> Res<Value> {
        self.count += 1;
        if depth > 4 || self.count > 320 {
            return Err(Limit);
        }
        if depth == 4
            && matches!(
                node,
                Node::OutputArea(_) | Node::Box(_) | Node::Tabs(_) | Node::WebCard(_)
            )
        {
            return Err(Limit);
        }
        match node {
            Node::Text(_) | Node::ErrorOutput(_) => {
                let (spans, tone, error): (Vec<Span>, bool, bool) = match node {
                    Node::ErrorOutput(e) => {
                        let summary = trf("detail", &[("label", &e.name), ("value", &e.value)]);
                        let mut spans = vec![Span {
                            bold: Some(true),
                            ..Span::plain(format!(
                                "{summary}{}",
                                if e.traceback.is_empty() { "" } else { "\n" }
                            ))
                        }];
                        spans.extend(e.traceback.iter().cloned());
                        (spans, true, true)
                    }
                    Node::Text(t) => (
                        t.spans.clone(),
                        t.stream.as_deref() == Some("stderr"),
                        false,
                    ),
                    _ => unreachable!("the pattern lists text and error"),
                };
                self.spans += spans.len();
                if self.spans > 1800 {
                    return Err(Limit);
                }
                let pieces: Vec<Value> = spans
                    .iter()
                    .map(|span| {
                        let mut item = span.to_json();
                        let keep = span.link.as_deref().is_some_and(|link| {
                            util::chars(link) <= 2048
                                && ["https://", "http://", "mailto:"]
                                    .iter()
                                    .any(|p| link.starts_with(p))
                        });
                        if !keep && let Value::Object(map) = &mut item {
                            map.remove("link");
                        }
                        match &item {
                            Value::Object(map) if map.len() == 1 => item["text"].clone(),
                            _ => item,
                        }
                    })
                    .collect();
                let mut result = json!({"type": "text", "mono": true, "spans": pieces});
                if tone || error {
                    result.set("tone", "error");
                }
                Ok(result)
            }
            Node::CodeBlock(block) => {
                if util::chars(&block.text) > 2000 {
                    return Ok(text(&block.text).with("mono", true));
                }
                Ok(
                    json!({"type": "code", "text": block.text, "language": clip(&block.language, 32)}),
                )
            }
            Node::Markdown(md) => self.markdown(images, &md.source),
            Node::Math(math) => {
                if util::chars(&math.latex) > 10000 {
                    return Err(Limit);
                }
                Ok(node.to_json())
            }
            Node::Table(table) => {
                let rows: Vec<_> = table.head.iter().chain(table.body.iter()).collect();
                let width = rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .map(|c| c.colspan.unwrap_or(1) as usize)
                            .sum::<usize>()
                    })
                    .max()
                    .ok_or(Limit)?;
                self.cells += width * rows.len();
                if !(1..=256).contains(&width)
                    || self.cells > 9000
                    || util::chars(table.caption.as_deref().unwrap_or("")) > 2000
                    || rows.iter().any(|row| {
                        row.iter()
                            .any(|c| util::chars(&c.text) > 2000 || c.rowspan.unwrap_or(1) > 10000)
                    })
                {
                    return Err(Limit);
                }
                Ok(node.to_json())
            }
            Node::Image(_) | Node::Chart(_) | Node::Svg(_) => self.media(images, node),
            Node::Animation(a) => {
                if !(1..=500).contains(&a.frames.len()) {
                    return Err(Limit);
                }
                self.controls += 1;
                let frames: Vec<Value> = a
                    .frames
                    .iter()
                    .map(|f| self.media(images, f))
                    .collect::<Res<_>>()?;
                let labels: Vec<String> = a
                    .labels
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .take(a.frames.len())
                    .map(|s| clip(s, 200))
                    .collect();
                let durations: Vec<i64> = a
                    .durations
                    .iter()
                    .map(|t| (*t).clamp(16, 4_294_967_295))
                    .collect();
                let mut result = json!({"type": "animation", "frames": frames, "autoplay": a.autoplay,
                    "loop": a.loop_mode, "labels": labels, "durations": durations});
                if let (Some(w), Some(h)) =
                    (a.width.filter(|w| *w != 0), a.height.filter(|h| *h != 0))
                {
                    result.set("width", w.min(4096));
                    result.set("height", h.min(4096));
                }
                Ok(result)
            }
            Node::WebCard(card) => {
                let name = format!("{}.web.{}", self.prefix, self.count);
                self.events
                    .insert(name.clone(), Target::Card(Rc::new(card.clone())));
                self.controls += 1;
                let mut children = vec![text(tr(card_title_key(&card.title))).with("muted", true)];
                if let Some(fallback) = &card.fallback {
                    children.push(self.convert(images, fallback, depth + 1)?);
                }
                children.push(button(
                    &name,
                    tr(if card.trusted { "browser" } else { "safe" }),
                ));
                Ok(boxed(children))
            }
            Node::Label(label) => Ok(text(&label.text)),
            Node::UnsupportedWidget(w) => Ok(text(&w.text).with("muted", true)),
            Node::Progress(p) => {
                if p.max == p.min {
                    return Err(Limit);
                }
                let value = (p.value - p.min) / (p.max - p.min);
                let mut result =
                    json!({"type": "progress", "text": clip(&p.description, 2000), "value": value});
                let tone = match p.style.as_deref() {
                    Some("danger") => Some("error"),
                    Some("info") => Some("info"),
                    Some("warning") => Some("warning"),
                    Some("success") => Some("success"),
                    _ => None,
                };
                if let Some(tone) = tone {
                    result.set("tone", tone);
                }
                Ok(result)
            }
            _ => self.widget(images, node, depth),
        }
    }

    fn widget(&mut self, images: &mut Images, node: &Node, depth: usize) -> Res<Value> {
        let model = match node {
            Node::OutputArea(n) => &n.model_id,
            Node::Box(n) => &n.model_id,
            Node::Tabs(n) => &n.model_id,
            Node::Button(n) => &n.model_id,
            Node::Slider(n) => &n.model_id,
            Node::TextInput(n) => &n.model_id,
            Node::Checkbox(n) => &n.model_id,
            Node::Select(n) => &n.model_id,
            Node::Play(n) => &n.model_id,
            _ => return Err(Limit),
        };
        let index = self.occurrences.entry(model.clone()).or_insert(0);
        let at = *index;
        *index += 1;
        let digest = util::hex(&Sha256::digest(model.as_bytes()));
        let name = format!("{}.w.{}.{at}", self.prefix, &digest[..20]);
        let mut result = match node {
            Node::OutputArea(_) | Node::Box(_) | Node::Tabs(_) => {
                let kids: &[Node] = match node {
                    Node::OutputArea(n) => &n.outputs,
                    Node::Box(n) => &n.children,
                    Node::Tabs(n) => &n.children,
                    _ => &[],
                };
                let children: Vec<Value> = kids
                    .iter()
                    .map(|c| self.convert(images, c, depth + 1))
                    .collect::<Res<_>>()?;
                let Node::Tabs(tabs) = node else {
                    let direction = match node {
                        Node::Box(b) => b.direction.as_str(),
                        _ => "column",
                    };
                    return Ok(boxed(children)
                        .with("id", name)
                        .with("direction", direction));
                };
                if kids.len() > 64 {
                    return Err(Limit);
                }
                json!({"type": "tabs", "kind": tabs.kind,
                    "titles": tabs.titles.iter().map(|s| clip(s, 2000)).collect::<Vec<_>>(),
                    "selected": tabs.selected, "children": children})
            }
            _ => {
                let mut result = node.to_json();
                if let Value::Object(map) = &mut result {
                    map.remove("modelId");
                }
                let label = result
                    .as_object_mut()
                    .and_then(|m| m.remove("description"))
                    .map(|d| clip(d.as_str().unwrap_or_default(), 2000))
                    .unwrap_or_default();
                if let Node::Button(b) = node {
                    let title = if !label.is_empty() {
                        label
                    } else if let Some(icon) = b.icon.as_deref().filter(|i| !i.is_empty()) {
                        icon.to_owned()
                    } else {
                        tr("button").to_owned()
                    };
                    result = button(&name, &title)
                        .with("disabled", b.disabled)
                        .with("tooltip", clip(b.tooltip.as_deref().unwrap_or(""), 500));
                } else {
                    result.set("label", label);
                }
                if let Node::TextInput(input) = node {
                    if util::chars(&input.value) > 10000 || self.inputs.len() >= 10 {
                        return Err(Limit);
                    }
                    let multiline = input.kind == "textarea";
                    result.set("type", "input");
                    result.set("multiline", multiline);
                    result.set(
                        "kind",
                        if multiline {
                            "text"
                        } else {
                            input.kind.as_str()
                        },
                    );
                    result.set(
                        "placeholder",
                        clip(input.placeholder.as_deref().unwrap_or(""), 2000),
                    );
                    self.inputs.insert(name.clone(), input.value.clone());
                }
                if let Node::Select(select) = node {
                    let most = if select.kind == "dropdown" { 1000 } else { 100 };
                    if select.options.is_empty() || select.options.len() > most {
                        return Err(Limit);
                    }
                    if let Value::Object(map) = &mut result {
                        map.remove("index");
                    }
                    result.set("value", select.index.clone());
                    result.set(
                        "options",
                        select
                            .options
                            .iter()
                            .map(|s| clip(s, 2000))
                            .collect::<Vec<_>>(),
                    );
                }
                if let Node::Slider(s) = node {
                    let (min, max) = (s.min.as_f64().ok_or(Limit)?, s.max.as_f64().ok_or(Limit)?);
                    let step = match &s.step {
                        Value::Null => None,
                        v => Some(v.as_f64().ok_or(Limit)?),
                    };
                    if max <= min || step.is_some_and(|s| s <= 0.0) {
                        return Err(Limit);
                    }
                    if let Value::Object(map) = &mut result {
                        map.remove("range");
                    }
                }
                if let Node::Play(p) = node {
                    if p.max <= p.min || p.step <= 0 {
                        return Err(Limit);
                    }
                    if let Value::Object(map) = &mut result {
                        map.remove("range");
                    }
                    result.set("interval", p.interval.max(30));
                }
                result
            }
        };
        self.controls += 1;
        self.events
            .insert(name.clone(), Target::Model(model.clone()));
        result.set("id", name);
        Ok(result)
    }
}
