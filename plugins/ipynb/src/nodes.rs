//! 插件交给 Winc 的界面节点。
//!
//! 节点是代码插件界面树的子集。`Node::to_json` 写出 JSON-RPC 消息中的对象：每个节点都带 `type`，字
//! 段名为驼峰式，未设置的字段不写出。

use serde_json::{Map, Value, json};

/// 一段单一样式的文本。颜色是 `#rrggbb` 或 `ansi:<name>`，后者指 16 种终端颜色之一，由 Winc 按当前
/// 主题的终端配色绘制。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: Option<bool>,
    pub dim: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strike: Option<bool>,
    pub link: Option<String>,
}

impl Span {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("text".to_owned(), json!(self.text));
        for (name, value) in [("fg", &self.fg), ("bg", &self.bg)] {
            if let Some(value) = value {
                out.insert(name.to_owned(), json!(value));
            }
        }
        for (name, value) in [
            ("bold", self.bold),
            ("dim", self.dim),
            ("italic", self.italic),
            ("underline", self.underline),
            ("strike", self.strike),
        ] {
            if let Some(value) = value {
                out.insert(name.to_owned(), json!(value));
            }
        }
        if let Some(link) = &self.link {
            out.insert("link".to_owned(), json!(link));
        }
        Value::Object(out)
    }
}

/// 等宽字体的输出文本。`stream` 为 `stdout`、`stderr`，结果则不设置。
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub spans: Vec<Span>,
    pub stream: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodeBlock {
    pub language: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Markdown {
    pub source: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Math {
    pub latex: String,
    pub display: bool,
}

/// 位图。`data` 是文件的 base64 文本。
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub mime: String,
    pub data: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub alt: Option<String>,
}

impl Image {
    pub fn new(mime: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            mime: mime.into(),
            data: data.into(),
            width: None,
            height: None,
            alt: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Svg {
    pub source: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableCell {
    pub text: String,
    pub header: Option<bool>,
    pub colspan: Option<i64>,
    pub rowspan: Option<i64>,
    pub align: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub head: Vec<Vec<TableCell>>,
    pub body: Vec<Vec<TableCell>>,
    pub caption: Option<String>,
}

/// 图表中悬停时显示 `tooltip` 的区域。坐标是逻辑像素。
#[derive(Clone, Debug, PartialEq)]
pub struct Hotspot {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub tooltip: String,
}

/// 原生绘制的图表。SVG 中的文本和坐标轴使用 `currentColor`。
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub source: String,
    pub svg: String,
    pub width: i64,
    pub height: i64,
    pub hotspots: Vec<Hotspot>,
}

/// 逐帧动画。`frames` 是图片、SVG 或图表。
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub frames: Vec<Node>,
    pub durations: Vec<i64>,
    pub loop_mode: String,
    pub autoplay: bool,
    pub labels: Option<Vec<String>>,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// 需要网页引擎的输出。Winc 显示 `fallback`，并提供在浏览器中打开的入口。
#[derive(Clone, Debug, PartialEq)]
pub struct WebCard {
    pub title: String,
    pub html: String,
    pub trusted: bool,
    pub fallback: Option<Box<Node>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ErrorOutput {
    pub name: String,
    pub value: String,
    pub traceback: Vec<Span>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    pub model_id: String,
    pub description: String,
    pub disabled: bool,
    pub tooltip: Option<String>,
    pub style: Option<String>,
    pub icon: Option<String>,
}

/// 滑块。范围滑块的 `value` 是 `[low, high]`。
#[derive(Clone, Debug, PartialEq)]
pub struct Slider {
    pub model_id: String,
    pub value: Value,
    pub min: Value,
    pub max: Value,
    pub step: Value,
    pub description: String,
    pub disabled: bool,
    pub vertical: bool,
    pub readout: bool,
    pub integer: bool,
    pub range: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextInput {
    pub model_id: String,
    pub value: String,
    pub kind: String,
    pub placeholder: Option<String>,
    pub description: String,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Checkbox {
    pub model_id: String,
    pub value: bool,
    pub description: String,
    pub disabled: bool,
    pub toggle: bool,
}

/// 选择控件。`multi` 时 `index` 列出所选位置，否则是一个位置或 null。
#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub model_id: String,
    pub kind: String,
    pub options: Vec<String>,
    pub index: Value,
    pub description: String,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Play {
    pub model_id: String,
    pub value: i64,
    pub min: i64,
    pub max: i64,
    pub step: i64,
    pub interval: i64,
    pub playing: bool,
    pub repeat: bool,
    pub show_repeat: bool,
    pub description: String,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub model_id: String,
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub description: String,
    pub style: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub model_id: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoxNode {
    pub model_id: String,
    pub direction: String,
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tabs {
    pub model_id: String,
    pub kind: String,
    pub titles: Vec<String>,
    pub children: Vec<Node>,
    pub selected: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputArea {
    pub model_id: String,
    pub outputs: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UnsupportedWidget {
    pub model_id: String,
    pub model_name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Text(Text),
    CodeBlock(CodeBlock),
    Markdown(Markdown),
    Math(Math),
    Image(Image),
    Svg(Svg),
    Table(Table),
    Chart(Chart),
    Animation(Animation),
    WebCard(WebCard),
    ErrorOutput(ErrorOutput),
    Button(Button),
    Slider(Slider),
    TextInput(TextInput),
    Checkbox(Checkbox),
    Select(Select),
    Play(Play),
    Progress(Progress),
    Label(Label),
    Box(BoxNode),
    Tabs(Tabs),
    OutputArea(OutputArea),
    UnsupportedWidget(UnsupportedWidget),
}

fn put(map: &mut Map<String, Value>, name: &str, value: impl Into<Value>) {
    map.insert(name.to_owned(), value.into());
}

fn put_some<T: Into<Value>>(map: &mut Map<String, Value>, name: &str, value: Option<T>) {
    if let Some(value) = value {
        put(map, name, value);
    }
}

fn cell_json(cell: &TableCell) -> Value {
    let mut out = Map::new();
    put(&mut out, "text", cell.text.as_str());
    put_some(&mut out, "header", cell.header);
    put_some(&mut out, "colspan", cell.colspan);
    put_some(&mut out, "rowspan", cell.rowspan);
    put_some(&mut out, "align", cell.align.as_deref());
    Value::Object(out)
}

fn rows_json(rows: &[Vec<TableCell>]) -> Value {
    Value::Array(
        rows.iter()
            .map(|row| Value::Array(row.iter().map(cell_json).collect()))
            .collect(),
    )
}

fn list(nodes: &[Node]) -> Value {
    Value::Array(nodes.iter().map(Node::to_json).collect())
}

impl Node {
    /// 节点 `type` 的名称。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::CodeBlock(_) => "codeBlock",
            Self::Markdown(_) => "markdown",
            Self::Math(_) => "math",
            Self::Image(_) => "image",
            Self::Svg(_) => "svg",
            Self::Table(_) => "table",
            Self::Chart(_) => "chart",
            Self::Animation(_) => "animation",
            Self::WebCard(_) => "webCard",
            Self::ErrorOutput(_) => "error",
            Self::Button(_) => "button",
            Self::Slider(_) => "slider",
            Self::TextInput(_) => "textInput",
            Self::Checkbox(_) => "checkbox",
            Self::Select(_) => "select",
            Self::Play(_) => "play",
            Self::Progress(_) => "progress",
            Self::Label(_) => "label",
            Self::Box(_) => "box",
            Self::Tabs(_) => "tabs",
            Self::OutputArea(_) => "outputArea",
            Self::UnsupportedWidget(_) => "unsupportedWidget",
        }
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        put(&mut out, "type", self.kind());
        match self {
            Self::Text(n) => {
                put(
                    &mut out,
                    "spans",
                    n.spans.iter().map(Span::to_json).collect::<Vec<_>>(),
                );
                put_some(&mut out, "stream", n.stream.as_deref());
            }
            Self::CodeBlock(n) => {
                put(&mut out, "language", n.language.as_str());
                put(&mut out, "text", n.text.as_str());
            }
            Self::Markdown(n) => put(&mut out, "source", n.source.as_str()),
            Self::Math(n) => {
                put(&mut out, "latex", n.latex.as_str());
                put(&mut out, "display", n.display);
            }
            Self::Image(n) => {
                put(&mut out, "mime", n.mime.as_str());
                put(&mut out, "data", n.data.as_str());
                put_some(&mut out, "width", n.width);
                put_some(&mut out, "height", n.height);
                put_some(&mut out, "alt", n.alt.as_deref());
            }
            Self::Svg(n) => {
                put(&mut out, "source", n.source.as_str());
                put_some(&mut out, "width", n.width);
                put_some(&mut out, "height", n.height);
            }
            Self::Table(n) => {
                put(&mut out, "head", rows_json(&n.head));
                put(&mut out, "body", rows_json(&n.body));
                put_some(&mut out, "caption", n.caption.as_deref());
            }
            Self::Chart(n) => {
                put(&mut out, "source", n.source.as_str());
                put(&mut out, "svg", n.svg.as_str());
                put(&mut out, "width", n.width);
                put(&mut out, "height", n.height);
                let spots: Vec<Value> = n
                    .hotspots
                    .iter()
                    .map(|h| json!({"x":h.x,"y":h.y,"w":h.w,"h":h.h,"tooltip":h.tooltip}))
                    .collect();
                put(&mut out, "hotspots", spots);
            }
            Self::Animation(n) => {
                put(&mut out, "frames", list(&n.frames));
                put(&mut out, "durations", n.durations.clone());
                put(&mut out, "loop", n.loop_mode.as_str());
                put(&mut out, "autoplay", n.autoplay);
                if let Some(labels) = &n.labels {
                    put(&mut out, "labels", labels.clone());
                }
                put_some(&mut out, "width", n.width);
                put_some(&mut out, "height", n.height);
            }
            Self::WebCard(n) => {
                put(&mut out, "title", n.title.as_str());
                put(&mut out, "html", n.html.as_str());
                put(&mut out, "trusted", n.trusted);
                if let Some(fallback) = &n.fallback {
                    put(&mut out, "fallback", fallback.to_json());
                }
            }
            Self::ErrorOutput(n) => {
                put(&mut out, "name", n.name.as_str());
                put(&mut out, "value", n.value.as_str());
                put(
                    &mut out,
                    "traceback",
                    n.traceback.iter().map(Span::to_json).collect::<Vec<_>>(),
                );
            }
            Self::Button(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
                put_some(&mut out, "tooltip", n.tooltip.as_deref());
                put_some(&mut out, "style", n.style.as_deref());
                put_some(&mut out, "icon", n.icon.as_deref());
            }
            Self::Slider(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "value", n.value.clone());
                put(&mut out, "min", n.min.clone());
                put(&mut out, "max", n.max.clone());
                if !n.step.is_null() {
                    put(&mut out, "step", n.step.clone());
                }
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
                put(&mut out, "vertical", n.vertical);
                put(&mut out, "readout", n.readout);
                put(&mut out, "integer", n.integer);
                put(&mut out, "range", n.range);
            }
            Self::TextInput(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "value", n.value.as_str());
                put(&mut out, "kind", n.kind.as_str());
                put_some(&mut out, "placeholder", n.placeholder.as_deref());
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
            }
            Self::Checkbox(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "value", n.value);
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
                put(&mut out, "toggle", n.toggle);
            }
            Self::Select(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "kind", n.kind.as_str());
                put(&mut out, "options", n.options.clone());
                if !n.index.is_null() {
                    put(&mut out, "index", n.index.clone());
                }
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
            }
            Self::Play(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "value", n.value);
                put(&mut out, "min", n.min);
                put(&mut out, "max", n.max);
                put(&mut out, "step", n.step);
                put(&mut out, "interval", n.interval);
                put(&mut out, "playing", n.playing);
                put(&mut out, "repeat", n.repeat);
                put(&mut out, "showRepeat", n.show_repeat);
                put(&mut out, "description", n.description.as_str());
                put(&mut out, "disabled", n.disabled);
            }
            Self::Progress(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "value", n.value);
                put(&mut out, "min", n.min);
                put(&mut out, "max", n.max);
                put(&mut out, "description", n.description.as_str());
                put_some(&mut out, "style", n.style.as_deref());
            }
            Self::Label(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "text", n.text.as_str());
            }
            Self::Box(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "direction", n.direction.as_str());
                put(&mut out, "children", list(&n.children));
            }
            Self::Tabs(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "kind", n.kind.as_str());
                put(&mut out, "titles", n.titles.clone());
                put(&mut out, "children", list(&n.children));
                put_some(&mut out, "selected", n.selected);
            }
            Self::OutputArea(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "outputs", list(&n.outputs));
            }
            Self::UnsupportedWidget(n) => {
                put(&mut out, "modelId", n.model_id.as_str());
                put(&mut out, "modelName", n.model_name.as_str());
                put(&mut out, "text", n.text.as_str());
            }
        }
        Value::Object(out)
    }
}
