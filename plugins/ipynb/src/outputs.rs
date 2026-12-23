//! 把 nbformat 输出和 Markdown 单元格转成界面节点。
//!
//! 每个输出按下列形式中第一个适用的显示：ipywidgets 控件的视图、图表、静态内容（图片、SVG、公式、
//! Markdown、简单 HTML、JSON、文本），最后是需要网页引擎的网页卡片。

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use winc_plugin::wire;

use crate::animation::jshtml_to_animation;
use crate::ansi::{apply_control, parse_ansi};
use crate::charts;
use crate::embedded::chart_from_html;
use crate::html::{html_to_markdown, html_to_table};
use crate::markup::has_visible_content;
use crate::nodes::{CodeBlock, ErrorOutput, Image, Markdown, Math, Node, Svg, Text, WebCard};
use crate::pyjson;
use crate::util::{self, show};

pub const WIDGET_VIEW_MIME: &str = "application/vnd.jupyter.widget-view+json";
const CHART_MIMES: [&str; 5] = [
    "application/vnd.plotly.v1+json",
    "application/vnd.vegalite.v6+json",
    "application/vnd.vegalite.v5+json",
    "application/vnd.vegalite.v4+json",
    "application/vnd.vegalite.v3+json",
];
const IMAGE_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 只把脚本库加载到页面里而不显示任何内容的输出。
pub const LOADER_MIMES: [&str; 2] = [
    "application/vnd.bokehjs_load.v0+json",
    "application/vnd.holoviews_load.v0+json",
];
/// 只有网页引擎能显示的类型，以及它们网页卡片的标题。
const WEB_MIMES: [(&str, &str); 3] = [
    ("application/vnd.bokehjs_exec.v0+json", "Bokeh plot"),
    ("application/vnd.holoviews_exec.v0+json", "HoloViews plot"),
    ("text/vnd.plotly.v1+html", "Plotly chart"),
];
const HTML_TITLES: [(&str, &str); 5] = [
    ("plotly-graph-div", "Plotly chart"),
    ("bk-root", "Bokeh plot"),
    ("bokeh", "Bokeh plot"),
    ("leaflet", "Map"),
    ("vega-embed", "Vega-Lite chart"),
];
const ATTACHMENT_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
];
const PLOTLY_SCRIPT: &str = "https://cdn.plot.ly/plotly-3.0.1.min.js";
const VEGA_SCRIPTS: [&str; 3] = [
    "https://cdn.jsdelivr.net/npm/vega@6",
    "https://cdn.jsdelivr.net/npm/vega-lite@6",
    "https://cdn.jsdelivr.net/npm/vega-embed@7",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern is valid")
}

/// 对象的默认文本，例如 `<IPython.core.display.Javascript object>`。
static OBJECT_REPR: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^<[\w.]+ object(?: at 0x[0-9a-fA-F]+)?>$"));
static ATTACHMENT: LazyLock<Regex> = LazyLock::new(|| regex(r#"attachment:([^\s)"'<>]+)"#));

/// 存储附件中的图片并返回它的 key。
pub type ImageStore<'a> = dyn FnMut(&str, &str) -> Result<String, ()> + 'a;

/// 控件视图的来源。
pub trait WidgetView {
    /// 控件视图的节点树，模型未知时返回 `None`。
    fn view(&self, model_id: &str, render_output: &dyn Fn(&Value) -> Vec<Node>) -> Option<Node>;
}

/// 一次转换的环境。`widgets` 是控件管理器，没有内核时不存在。`trusted` 允许网页卡片运行脚本。图表按
/// `chart_width` 和 `chart_height` 的逻辑像素，用 `palette` 的颜色绘制。
#[derive(Clone, Copy)]
pub struct RenderContext<'a> {
    pub widgets: Option<&'a dyn WidgetView>,
    pub trusted: bool,
    pub chart_width: u32,
    pub chart_height: u32,
    pub palette: Option<&'a [String]>,
}

impl Default for RenderContext<'_> {
    fn default() -> Self {
        Self {
            widgets: None,
            trusted: false,
            chart_width: 640,
            chart_height: 360,
            palette: None,
        }
    }
}

/// 转换一个 nbformat 输出。没有可显示的内容时得到空列表。
pub fn render_output(output: &Value, ctx: &RenderContext) -> Vec<Node> {
    match output["output_type"].as_str() {
        Some("stream") => {
            let text = apply_control(&join(&output["text"]));
            if text.is_empty() {
                return Vec::new();
            }
            let name = output["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .unwrap_or("stdout");
            vec![Node::Text(Text {
                spans: parse_ansi(&text),
                stream: Some(name.to_owned()),
            })]
        }
        Some("display_data" | "execute_result") => {
            let empty = Value::Object(Map::new());
            let data = non_empty(&output["data"]).unwrap_or(&empty);
            let metadata = non_empty(&output["metadata"]).unwrap_or(&empty);
            render_bundle(data, metadata, ctx).into_iter().collect()
        }
        Some("error") => {
            let lines: Vec<String> = output["traceback"]
                .as_array()
                .map(|a| a.iter().map(show).collect())
                .unwrap_or_default();
            vec![Node::ErrorOutput(ErrorOutput {
                name: strip_ansi(&text_of(&output["ename"])),
                value: strip_ansi(&text_of(&output["evalue"])),
                traceback: parse_ansi(&lines.join("\n")),
            })]
        }
        _ => Vec::new(),
    }
}

fn non_empty(value: &Value) -> Option<&Value> {
    util::truthy(value).then_some(value)
}

fn text_of(value: &Value) -> String {
    if util::truthy(value) {
        show(value)
    } else {
        String::new()
    }
}

/// 对 URL 的一部分做百分号解码。
fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 转换 Markdown 单元格。引用 `attachment:<name>` 变成附件的 data URI，`image` 存储图片时则变成
/// `winc-image:<key>`。
pub fn render_markdown_cell(
    source: &Value,
    attachments: Option<&Map<String, Value>>,
    mut image: Option<&mut ImageStore>,
) -> Result<Markdown, ()> {
    let source = match source {
        Value::Array(_) => join(source),
        other => show(other),
    };
    let Some(attachments) = attachments.filter(|a| !a.is_empty()) else {
        return Ok(Markdown { source });
    };
    let mut cache: HashMap<String, String> = HashMap::new();
    let mut out = String::with_capacity(source.len());
    let mut last = 0;
    for found in ATTACHMENT.captures_iter(&source) {
        let whole = found.get(0).expect("group zero exists");
        out.push_str(&source[last..whole.start()]);
        last = whole.end();
        let name = &found[1];
        if let Some(done) = cache.get(name) {
            out.push_str(done);
            continue;
        }
        let bundle = attachments
            .get(name)
            .or_else(|| attachments.get(&unquote(name)));
        let Some(uri) = bundle.and_then(data_uri) else {
            out.push_str(whole.as_str());
            continue;
        };
        let uri = match image.as_deref_mut() {
            Some(store) => {
                let (mime, payload) = uri[5..].split_once(";base64,").unwrap_or(("", ""));
                format!("winc-image:{}", store(mime, payload)?)
            }
            None => uri,
        };
        out.push_str(&uri);
        cache.insert(name.to_owned(), uri);
    }
    out.push_str(&source[last..]);
    Ok(Markdown { source: out })
}

fn data_uri(bundle: &Value) -> Option<String> {
    let bundle = bundle.as_object()?;
    let mut mimes: Vec<&str> = ATTACHMENT_MIMES
        .iter()
        .copied()
        .filter(|m| bundle.contains_key(*m))
        .collect();
    for mime in bundle.keys() {
        if mime.starts_with("image/") && !mimes.contains(&mime.as_str()) {
            mimes.push(mime);
        }
    }
    let mime = *mimes.first()?;
    let value = join(&bundle[mime]);
    let payload = if value.trim_start().starts_with('<') {
        wire::encode(value.as_bytes())
    } else {
        value.split_whitespace().collect()
    };
    Some(format!("data:{mime};base64,{payload}"))
}

/// nbformat 中的多行文本可能是字符串列表。把它作为一个字符串返回。
pub fn join(value: &Value) -> String {
    match value {
        Value::Array(items) => items.iter().map(show).collect(),
        Value::Null => String::new(),
        other => show(other),
    }
}

fn strip_ansi(text: &str) -> String {
    parse_ansi(text).into_iter().map(|s| s.text).collect()
}

fn has(data: &Value, mime: &str) -> bool {
    data.get(mime).is_some()
}

fn render_bundle(data: &Value, metadata: &Value, ctx: &RenderContext) -> Option<Node> {
    if LOADER_MIMES.iter().any(|m| has(data, m)) {
        return None;
    }
    let mut owned;
    let mut data = data;
    if has(data, "text/html") && !CHART_MIMES.iter().any(|m| has(data, m)) {
        // 把图表写成页面的库：把图表数据绘制出来。
        if let Some((mime, value)) = chart_from_html(&join(&data["text/html"])) {
            owned = data.clone();
            if let Some(map) = owned.as_object_mut() {
                map.insert(mime, value);
            }
            data = &owned;
        }
    }
    if let Some(node) = widget_view(data, ctx).or_else(|| chart(data, ctx)) {
        return Some(node);
    }

    let mut html_node = None;
    let mut web_parts: Vec<String> = Vec::new();
    let mut web_html = String::new();
    let mut html_needs_web = false;
    if has(data, "text/html") {
        let html = join(&data["text/html"]);
        (html_node, html_needs_web) = classify_html(&html);
        if html_needs_web {
            web_parts.push(html.clone());
            web_html = html;
        }
    } else if has(data, "text/vnd.plotly.v1+html") {
        web_html = join(&data["text/vnd.plotly.v1+html"]);
        web_parts.push(web_html.clone());
    }
    let script = join(&data["application/javascript"]).trim().to_owned();
    if !script.is_empty() {
        web_parts.push(format!(
            "<script type=\"text/javascript\">\n{script}\n</script>"
        ));
    }
    if web_parts.is_empty() {
        // 无法绘制且没有页面的图表数据：构造一个加载该库的页面。
        let page = chart_page(data);
        if !page.is_empty() {
            web_parts.push(page);
        }
    }
    let needs_card = !script.is_empty()
        || WEB_MIMES.iter().any(|(m, _)| has(data, m))
        || CHART_MIMES.iter().any(|m| has(data, m))
        || (html_needs_web && has_visible_content(&web_html));
    if needs_card && web_parts.iter().any(|p| !p.trim().is_empty()) {
        return Some(Node::WebCard(WebCard {
            title: card_title(data, &web_html).to_owned(),
            html: web_parts.join("\n"),
            trusted: ctx.trusted,
            fallback: static_node(data, metadata, html_node, true).map(Box::new),
        }));
    }
    static_node(data, metadata, html_node, false)
}

fn widget_view(data: &Value, ctx: &RenderContext) -> Option<Node> {
    let widgets = ctx.widgets?;
    let spec = json_value(data.get(WIDGET_VIEW_MIME)?);
    let model_id = spec["model_id"].as_str().filter(|m| !m.is_empty())?;
    widgets.view(model_id, &|output| render_output(output, ctx))
}

/// 绘制图表数据，有帧时绘制成动画。图表无法绘制时返回 `None`。
fn chart(data: &Value, ctx: &RenderContext) -> Option<Node> {
    CHART_MIMES
        .iter()
        .filter(|mime| has(data, mime))
        .find_map(|mime| {
            charts::render(
                mime,
                &json_value(&data[*mime]),
                ctx.chart_width,
                ctx.chart_height,
                ctx.palette,
            )
        })
}

/// 从网络加载图表库并绘制数据的页面片段。
fn chart_page(data: &Value) -> String {
    let style = pyjson::Style {
        indent: None,
        sort_keys: false,
        ensure_ascii: true,
        item_sep: ", ".to_owned(),
        key_sep: ": ".to_owned(),
    };
    for mime in CHART_MIMES {
        if !has(data, mime) {
            continue;
        }
        let spec = pyjson::dumps(&json_value(&data[mime]), &style).replace("</", "<\\/");
        if mime == CHART_MIMES[0] {
            return format!(
                "<div id=\"chart\"></div><script src=\"{PLOTLY_SCRIPT}\"></script>\
                 <script>const fig = {spec};\
                 Plotly.newPlot('chart', fig.data, fig.layout || {{}}, fig.config || {{}});</script>"
            );
        }
        let scripts: String = VEGA_SCRIPTS
            .iter()
            .map(|src| format!("<script src=\"{src}\"></script>"))
            .collect();
        return format!(
            "<div id=\"chart\"></div>{scripts}<script>vegaEmbed(\"#chart\", {spec});</script>"
        );
    }
    String::new()
}

/// JSON 数据通常是对象。字符串按 JSON 文本读取。
fn json_value(value: &Value) -> Value {
    match value {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| value.clone()),
        other => other.clone(),
    }
}

/// HTML 的原生形式，以及显示它是否需要网页引擎。
fn classify_html(html: &str) -> (Option<Node>, bool) {
    if let Some(animation) = jshtml_to_animation(html) {
        return (Some(Node::Animation(animation)), false);
    }
    if let Some(table) = html_to_table(html) {
        return (Some(Node::Table(table)), false);
    }
    if let Some(markdown) = html_to_markdown(html) {
        let node =
            (!markdown.trim().is_empty()).then(|| Node::Markdown(Markdown { source: markdown }));
        return (node, false);
    }
    (None, true)
}

fn card_title(data: &Value, html: &str) -> &'static str {
    for (mime, title) in WEB_MIMES {
        if has(data, mime) {
            return title;
        }
    }
    for mime in CHART_MIMES {
        if has(data, mime) {
            return if mime == CHART_MIMES[0] {
                "Plotly chart"
            } else {
                "Vega-Lite chart"
            };
        }
    }
    if !html.trim().is_empty() {
        let lowered = html.to_lowercase();
        for (marker, title) in HTML_TITLES {
            if lowered.contains(marker) {
                return title;
            }
        }
        return "HTML output";
    }
    "JavaScript output"
}

fn size(metadata: &Value, mime: &str) -> (Option<i64>, Option<i64>) {
    match metadata.get(mime) {
        Some(info @ Value::Object(_)) => (int_of(&info["width"]), int_of(&info["height"])),
        _ => (None, None),
    }
}

fn int_of(value: &Value) -> Option<i64> {
    let number = match value {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (number.is_finite() && number >= 1.0).then_some(number as i64)
}

/// 选取静态形式：SVG、位图、公式、Markdown、简单 HTML、JSON，最后是文本。`fallback` 用于网页卡片的
/// 替代内容，此时跳过只是对象默认表示的文本。
fn static_node(
    data: &Value,
    metadata: &Value,
    html_node: Option<Node>,
    fallback: bool,
) -> Option<Node> {
    if has(data, "image/svg+xml") {
        let (width, height) = size(metadata, "image/svg+xml");
        return Some(Node::Svg(Svg {
            source: join(&data["image/svg+xml"]),
            width,
            height,
        }));
    }
    for mime in IMAGE_MIMES {
        if has(data, mime) {
            let (width, height) = size(metadata, mime);
            let payload: String = join(&data[mime]).split_whitespace().collect();
            return Some(Node::Image(Image {
                mime: mime.to_owned(),
                data: payload,
                width,
                height,
                alt: None,
            }));
        }
    }
    if has(data, "text/latex")
        && let Some(node) = latex(&join(&data["text/latex"]))
    {
        return Some(node);
    }
    if has(data, "text/markdown") {
        return Some(Node::Markdown(Markdown {
            source: join(&data["text/markdown"]),
        }));
    }
    if html_node.is_some() {
        return html_node;
    }
    if has(data, "application/json") {
        return Some(Node::CodeBlock(CodeBlock {
            language: "json".to_owned(),
            text: pretty_json(&data["application/json"]),
        }));
    }
    if has(data, "text/plain") {
        let text = join(&data["text/plain"]);
        if text.is_empty() || (fallback && OBJECT_REPR.is_match(text.trim())) {
            return None;
        }
        return Some(Node::Text(Text {
            spans: parse_ansi(&text),
            stream: None,
        }));
    }
    None
}

fn pretty_json(value: &Value) -> String {
    match json_value(value) {
        Value::String(s) => s,
        other => {
            let style = pyjson::Style {
                indent: Some("  ".to_owned()),
                sort_keys: false,
                ensure_ascii: false,
                item_sep: ",".to_owned(),
                key_sep: ": ".to_owned(),
            };
            pyjson::dumps(&other, &style)
        }
    }
}

const MATH_DELIMITERS: [(&str, &str, bool); 4] = [
    ("$$", "$$", true),
    ("\\[", "\\]", true),
    ("\\(", "\\)", false),
    ("$", "$", false),
];

/// 去掉包住整个公式的定界符。含有公式的文本属于 Markdown。
fn latex(text: &str) -> Option<Node> {
    let source = text.trim();
    if source.is_empty() {
        return None;
    }
    for (opening, closing, display) in MATH_DELIMITERS {
        if source.len() < opening.len() + closing.len() {
            continue;
        }
        if !(source.starts_with(opening) && source.ends_with(closing)) {
            continue;
        }
        let inner = &source[opening.len()..source.len() - closing.len()];
        if (opening == "$" && inner.contains('$')) || (opening == "$$" && inner.contains("$$")) {
            continue;
        }
        let inner = inner.trim();
        return (!inner.is_empty()).then(|| {
            Node::Math(Math {
                latex: inner.to_owned(),
                display,
            })
        });
    }
    if source.contains('$') || source.contains("\\(") || source.contains("\\[") {
        return Some(Node::Markdown(Markdown {
            source: source.to_owned(),
        }));
    }
    Some(Node::Math(Math {
        latex: source.to_owned(),
        display: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn display(data: Value) -> Value {
        json!({"output_type": "display_data", "data": data, "metadata": {}})
    }

    #[test]
    fn unsupported_charts_become_web_cards_with_the_image_as_stand_in() {
        let bundle = json!({
            "application/vnd.plotly.v1+json": {"data": [], "layout": {}},
            "text/html": "<div id=\"p\" class=\"plotly-graph-div\"></div><script>Plotly.newPlot()</script>",
            "image/png": "iVBORw0K\nGgo=",
            "text/plain": "Figure()"
        });
        let output = json!({"output_type": "display_data", "data": bundle,
            "metadata": {"image/png": {"width": 400, "height": "250"}}});
        let nodes = render_output(&output, &RenderContext::default());
        assert_eq!(nodes.len(), 1);
        let Node::WebCard(card) = &nodes[0] else {
            panic!("expected a web card")
        };
        assert_eq!(card.title, "Plotly chart");
        assert!(card.html.contains("Plotly.newPlot"));
        assert!(!card.trusted);
        let mut image = Image::new("image/png", "iVBORw0KGgo=");
        image.width = Some(400);
        image.height = Some(250);
        assert_eq!(card.fallback.as_deref(), Some(&Node::Image(image)));

        let mut drawn = output.clone();
        drawn["data"]["application/vnd.plotly.v1+json"]["data"] =
            json!([{"type": "scatter", "x": [1, 2, 3], "y": [2, 1, 3]}]);
        let nodes = render_output(&drawn, &RenderContext::default());
        assert!(matches!(nodes.as_slice(), [Node::Chart(chart)] if chart.svg.starts_with("<svg")));
    }

    #[test]
    fn javascript_becomes_a_trusted_card_without_stand_in() {
        let js = json!({
            "application/javascript": "element.text('hi')",
            "text/plain": "<IPython.core.display.Javascript object>"
        });
        let ctx = RenderContext {
            trusted: true,
            ..RenderContext::default()
        };
        let nodes = render_output(&display(js), &ctx);
        let Node::WebCard(card) = &nodes[0] else {
            panic!("expected a web card")
        };
        assert_eq!(card.title, "JavaScript output");
        assert!(card.trusted && card.fallback.is_none());
        let table = json!({"text/html": "<table><tr><th>a</th></tr><tr><td>1</td></tr></table>", "text/plain": "df"});
        assert_eq!(
            render_output(&display(table), &RenderContext::default())[0].kind(),
            "table"
        );
    }

    #[test]
    fn attachments_become_data_uris() {
        let source = json!("![plot](attachment:my%20plot.png) and ![x](attachment:missing.png)");
        let attachments = json!({"my plot.png": {"image/png": ["iVBOR\n", "w0K"]}});
        let rendered = render_markdown_cell(&source, attachments.as_object(), None).unwrap();
        assert_eq!(
            rendered.source,
            "![plot](data:image/png;base64,iVBORw0K) and ![x](attachment:missing.png)"
        );
    }
}
