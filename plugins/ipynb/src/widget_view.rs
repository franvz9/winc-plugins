//! 把控件状态转成界面节点。

use std::cell::Cell;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use winc_plugin::wire;

use crate::lang::tr;
use crate::markup::{Token, tokenize};
use crate::nodes::{
    BoxNode, Button, Checkbox, Image, Label, Markdown, Node, OutputArea, Play, Progress, Select,
    Slider, Svg, Tabs, TextInput, UnsupportedWidget,
};
use crate::util::{show, truthy};
use crate::widgets::{WidgetManager, as_bytes};

pub const MODEL_PREFIX: &str = "IPY_MODEL_";

/// 引用（如 `IPY_MODEL_abc`）所指的模型的 id。
pub fn model_id(reference: &str) -> Option<&str> {
    reference.strip_prefix(MODEL_PREFIX)
}

fn ref_id(value: &Value) -> Option<&str> {
    model_id(value.as_str()?)
}

/// 模型种类对应的选择节点的种类。
pub fn select_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Dropdown" => "dropdown",
        "RadioButtons" => "radio",
        "Select" => "list",
        "SelectMultiple" => "multi",
        "ToggleButtons" => "buttons",
        _ => return None,
    })
}

fn text_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Text" | "Combobox" => "text",
        "Textarea" => "textarea",
        "Password" => "password",
        "IntText" | "BoundedIntText" => "int",
        "FloatText" | "BoundedFloatText" => "float",
        _ => return None,
    })
}

/// 状态中的数字，值不是数字时取默认值。
pub fn number(value: &Value, default: i64) -> Value {
    match value {
        Value::Number(_) => value.clone(),
        _ => Value::from(default),
    }
}

fn as_f64(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

fn join_words(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

fn label_at(labels: &[String], index: &Value) -> String {
    index
        .as_i64()
        .filter(|i| *i >= 0)
        .and_then(|i| labels.get(i as usize))
        .cloned()
        .unwrap_or_default()
}

fn text(state: &Map<String, Value>, name: &str) -> String {
    state
        .get(name)
        .filter(|v| truthy(v))
        .map(show)
        .unwrap_or_default()
}

fn flag(state: &Map<String, Value>, name: &str) -> bool {
    state.get(name).is_some_and(truthy)
}

fn flag_or(state: &Map<String, Value>, name: &str, default: bool) -> bool {
    state.get(name).map_or(default, truthy)
}

fn opt_text(state: &Map<String, Value>, name: &str) -> Option<String> {
    state.get(name).filter(|v| truthy(v)).map(show)
}

/// 控件描述的纯文本。描述中允许 HTML，7.x 中总是 HTML，所以要去掉标签。
fn description(state: &Map<String, Value>) -> String {
    let text = text(state, "description");
    if !text.is_empty() && state.get("description_allow_html").is_none_or(truthy) {
        return strip_html(&text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    text
}

fn titles(state: &Map<String, Value>, count: usize) -> Vec<String> {
    let mut out: Vec<String> = match state.get("titles") {
        Some(Value::Array(items)) => items
            .iter()
            .take(count)
            .map(|t| if truthy(t) { show(t) } else { String::new() })
            .collect(),
        _ => {
            let legacy = state.get("_titles").and_then(Value::as_object);
            (0..count)
                .map(|i| {
                    legacy
                        .and_then(|l| l.get(&i.to_string()))
                        .filter(|v| truthy(v))
                        .map(show)
                        .unwrap_or_default()
                })
                .collect()
        }
    };
    out.resize(count, String::new());
    out
}

static PIXELS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d+)(?:\.\d*)?\s*(?:px)?\s*$").expect("pattern is valid"));

fn pixels(value: &Value) -> Option<i64> {
    if let Value::Number(n) = value
        && let Some(i) = n.as_i64()
    {
        return (i > 0).then_some(i);
    }
    let text = if truthy(value) {
        show(value)
    } else {
        String::new()
    };
    let n = PIXELS.captures(&text)?[1].parse::<i64>().ok()?;
    (n != 0).then_some(n)
}

/// `grid_template_columns` 产生的列数，能判断时才有。
fn grid_columns(template: &str) -> Option<usize> {
    let template = template.trim();
    static REPEAT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^repeat\(\s*(\d+)\s*,.*\)$").expect("pattern is valid"));
    if let Some(found) = REPEAT.captures(template) {
        return found[1].parse().ok();
    }
    if template.contains("repeat(") {
        return None;
    }
    let (mut count, mut depth, mut token) = (0usize, 0i32, String::new());
    for c in template.chars().chain(std::iter::once(' ')) {
        if matches!(c, '(' | '[') {
            depth += 1;
        } else if matches!(c, ')' | ']') {
            depth -= 1;
        }
        if c.is_whitespace() && depth == 0 {
            if !token.is_empty() && !token.starts_with('[') {
                count += 1;
            }
            token.clear();
        } else {
            token.push(c);
        }
    }
    (count > 0).then_some(count)
}

const BLOCKS: [&str; 16] = [
    "p",
    "div",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "pre",
    "blockquote",
    "ul",
    "ol",
    "table",
    "section",
];

/// 去掉标签并解码实体。块级元素和 `<br>` 换行，连续的空行合并成一个。
pub fn strip_html(source: &str) -> String {
    let mut parts = String::new();
    let mut skip = 0usize;
    let start = |tag: &str, skip: &mut usize, parts: &mut String| {
        if tag == "script" || tag == "style" {
            *skip += 1;
        } else if tag == "br" || BLOCKS.contains(&tag) {
            parts.push('\n');
        }
    };
    let end = |tag: &str, skip: &mut usize, parts: &mut String| {
        if tag == "script" || tag == "style" {
            *skip = skip.saturating_sub(1);
        } else if BLOCKS.contains(&tag) {
            parts.push('\n');
        }
    };
    tokenize(source, |token| match token {
        Token::Start {
            tag, selfclosing, ..
        } => {
            start(&tag, &mut skip, &mut parts);
            if selfclosing {
                end(&tag, &mut skip, &mut parts);
            }
        }
        Token::End(tag) => end(&tag, &mut skip, &mut parts),
        Token::Data(data) => {
            if skip == 0 {
                let mut spaced = String::with_capacity(data.len());
                let mut in_space = false;
                for c in data.chars() {
                    if c.is_whitespace() {
                        if !in_space {
                            spaced.push(' ');
                        }
                        in_space = true;
                    } else {
                        spaced.push(c);
                        in_space = false;
                    }
                }
                parts.push_str(&spaced);
            }
        }
    });
    let mut out: Vec<String> = Vec::new();
    for line in parts.split('\n') {
        let line = line.trim();
        if !line.is_empty() || out.last().is_some_and(|l| !l.is_empty()) {
            out.push(line.to_owned());
        }
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out.join("\n")
}

/// 按格式规格 `spec` 写出数字，规格不适用时返回 `None`。
pub fn format_number(value: &Value, spec: &str) -> Option<String> {
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0;
    let is_align = |c: char| matches!(c, '<' | '>' | '=' | '^');
    let (mut fill, mut align) = (' ', None);
    if chars.len() >= 2 && is_align(chars[1]) {
        fill = chars[0];
        align = Some(chars[1]);
        i = 2;
    } else if !chars.is_empty() && is_align(chars[0]) {
        align = Some(chars[0]);
        i = 1;
    }
    let mut sign = '-';
    if i < chars.len() && matches!(chars[i], '+' | '-' | ' ') {
        sign = chars[i];
        i += 1;
    }
    let mut alternate = false;
    if i < chars.len() && chars[i] == '#' {
        alternate = true;
        i += 1;
    }
    let mut zero = false;
    if i < chars.len() && chars[i] == '0' {
        zero = true;
        i += 1;
    }
    let mut width = 0usize;
    while i < chars.len() && chars[i].is_ascii_digit() {
        width = width * 10 + chars[i].to_digit(10)? as usize;
        i += 1;
    }
    let mut grouping = None;
    if i < chars.len() && matches!(chars[i], ',' | '_') {
        grouping = Some(chars[i]);
        i += 1;
    }
    let mut precision = None;
    if i < chars.len() && chars[i] == '.' {
        i += 1;
        let from = i;
        let mut p = 0usize;
        while i < chars.len() && chars[i].is_ascii_digit() {
            p = p * 10 + chars[i].to_digit(10)? as usize;
            i += 1;
        }
        if i == from {
            return None;
        }
        precision = Some(p);
    }
    let kind = chars.get(i).copied();
    if i + usize::from(kind.is_some()) < chars.len() {
        return None;
    }
    let Value::Number(n) = value else {
        return None;
    };
    let integer = n.as_i64().or_else(|| n.as_u64().map(|u| u as i64));
    let magnitude = n.as_f64()?.abs();
    let negative = n.as_f64()? < 0.0;
    let body = match kind {
        Some('d') | Some('n') if integer.is_some() => integer?.unsigned_abs().to_string(),
        Some('b') if integer.is_some() => format!("{:b}", integer?.unsigned_abs()),
        Some('o') if integer.is_some() => format!("{:o}", integer?.unsigned_abs()),
        Some('x') if integer.is_some() => format!("{:x}", integer?.unsigned_abs()),
        Some('X') if integer.is_some() => format!("{:X}", integer?.unsigned_abs()),
        Some('d' | 'b' | 'o' | 'x' | 'X' | 'c') => return None,
        Some('f' | 'F') => format!("{:.*}", precision.unwrap_or(6), magnitude),
        Some('%') => format!("{:.*}%", precision.unwrap_or(6), magnitude * 100.0),
        Some('e' | 'E') => {
            let text = exponent_form(magnitude, precision.unwrap_or(6));
            if kind == Some('E') {
                text.to_uppercase()
            } else {
                text
            }
        }
        Some('g' | 'G' | 'n') => {
            let text = general(magnitude, precision.unwrap_or(6), alternate);
            if kind == Some('G') {
                text.to_uppercase()
            } else {
                text
            }
        }
        None => match (integer, precision) {
            (Some(i), None) => i.unsigned_abs().to_string(),
            (None, None) => crate::pyjson::float(magnitude),
            (_, Some(p)) => general(magnitude, p, alternate),
        },
        Some(_) => return None,
    };
    let body = match grouping {
        Some(sep) => group(&body, sep),
        None => body,
    };
    let sign_text = match (negative, sign) {
        (true, _) => "-",
        (false, '+') => "+",
        (false, ' ') => " ",
        _ => "",
    };
    let length = body.chars().count() + sign_text.len();
    let align = align.unwrap_or(if zero { '=' } else { '>' });
    let fill = if zero && fill == ' ' { '0' } else { fill };
    if width <= length {
        return Some(format!("{sign_text}{body}"));
    }
    let pad = width - length;
    let make = |n: usize| fill.to_string().repeat(n);
    Some(match align {
        '<' => format!("{sign_text}{body}{}", make(pad)),
        '^' => format!("{}{sign_text}{body}{}", make(pad / 2), make(pad - pad / 2)),
        '=' => format!("{sign_text}{}{body}", make(pad)),
        _ => format!("{}{sign_text}{body}", make(pad)),
    })
}

fn group(body: &str, sep: char) -> String {
    let end = body.find(['.', 'e', 'E', '%']).unwrap_or(body.len());
    let (integer, rest) = body.split_at(end);
    let mut out = String::new();
    for (i, c) in integer.chars().enumerate() {
        if i > 0 && (integer.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out + rest
}

fn exponent_form(value: f64, precision: usize) -> String {
    let text = format!("{value:.precision$e}");
    let (mantissa, exp) = text.split_once('e').unwrap_or((&text, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    format!(
        "{mantissa}e{}{:02}",
        if exp < 0 { '-' } else { '+' },
        exp.abs()
    )
}

fn general(value: f64, precision: usize, alternate: bool) -> String {
    let precision = precision.max(1);
    if value == 0.0 {
        return if alternate {
            format!("{:.*}", precision - 1, 0.0)
        } else {
            "0".to_owned()
        };
    }
    let sci = format!("{:.*e}", precision - 1, value);
    let exp: i32 = sci
        .split_once('e')
        .map_or(0, |(_, e)| e.parse().unwrap_or(0));
    let mut text = if exp < -4 || exp >= precision as i32 {
        exponent_form(value, precision - 1)
    } else {
        format!("{:.*}", (precision as i32 - 1 - exp).max(0) as usize, value)
    };
    if !alternate {
        let (mantissa, tail) = match text.split_once('e') {
            Some((m, t)) => (m.to_owned(), format!("e{t}")),
            None => (text.clone(), String::new()),
        };
        let mantissa = if mantissa.contains('.') {
            mantissa
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        } else {
            mantissa
        };
        text = mantissa + &tail;
    }
    text
}

fn format_value(value: &Value, spec: &str) -> String {
    format_number(value, spec).unwrap_or_else(|| show(value))
}

/// 控件嵌套的最大层数，更深的控件不绘制。
pub(crate) const MAX_WIDGET_DEPTH: usize = 64;

/// 一次绘制最多绘制的控件个数，用完后其余控件不绘制。
pub(crate) const MAX_WIDGET_NODES: usize = 10_000;

/// 绘制控件模型。
pub struct Renderer<'a> {
    manager: &'a WidgetManager,
    render_output: &'a dyn Fn(&Value) -> Vec<Node>,
    remaining: Cell<usize>,
}

impl<'a> Renderer<'a> {
    pub fn new(manager: &'a WidgetManager, render_output: &'a dyn Fn(&Value) -> Vec<Node>) -> Self {
        Self {
            manager,
            render_output,
            remaining: Cell::new(MAX_WIDGET_NODES),
        }
    }

    /// 绘制一个模型。`seen` 列出正在绘制的外层模型，它们不能包含自身。嵌套超过 `MAX_WIDGET_DEPTH` 层
    /// 或绘制的控件个数超过 `MAX_WIDGET_NODES` 时返回 `None`。
    pub fn render(&self, model_id: &str, seen: &[String]) -> Option<Node> {
        let model = self.manager.models.get(model_id)?;
        if seen.iter().any(|s| s == model_id) || seen.len() >= MAX_WIDGET_DEPTH {
            return None;
        }
        let remaining = self.remaining.get().checked_sub(1)?;
        self.remaining.set(remaining);
        let mut seen = seen.to_vec();
        seen.push(model_id.to_owned());
        let kind = model.kind();
        let s = &model.state;
        let id = model_id.to_owned();
        Some(match kind.as_str() {
            "IntSlider" | "FloatSlider" | "IntRangeSlider" | "FloatRangeSlider" => {
                self.slider(id, &kind, s)
            }
            "FloatLogSlider" => self.log_slider(id, s),
            "Play" => Node::Play(Play {
                model_id: id,
                value: as_f64(&number(&s["value"], 0)) as i64,
                min: as_f64(&number(&s["min"], 0)) as i64,
                max: as_f64(&number(&s["max"], 100)) as i64,
                step: as_f64(&number(&s["step"], 1)) as i64,
                interval: as_f64(&number(&s["interval"], 100)) as i64,
                playing: flag(s, "playing"),
                repeat: flag(s, "repeat"),
                show_repeat: flag_or(s, "show_repeat", true),
                description: description(s),
                disabled: flag(s, "disabled"),
            }),
            "SelectionSlider" | "SelectionRangeSlider" => self.selection_slider(id, &kind, s),
            "IntProgress" | "FloatProgress" => Node::Progress(Progress {
                model_id: id,
                value: as_f64(&number(&s["value"], 0)),
                min: as_f64(&number(&s["min"], 0)),
                max: as_f64(&number(&s["max"], 100)),
                description: description(s),
                style: opt_text(s, "bar_style"),
            }),
            "Button" => Node::Button(Button {
                model_id: id,
                description: text(s, "description"),
                disabled: flag(s, "disabled"),
                tooltip: opt_text(s, "tooltip").or_else(|| opt_text(s, "description_tooltip")),
                style: opt_text(s, "button_style"),
                icon: opt_text(s, "icon"),
            }),
            "ToggleButton" | "Checkbox" => Node::Checkbox(Checkbox {
                model_id: id,
                value: flag(s, "value"),
                description: description(s),
                disabled: flag(s, "disabled"),
                toggle: kind == "ToggleButton",
            }),
            "Valid" => {
                let mark = if flag(s, "value") {
                    "✓".to_owned()
                } else {
                    let readout = text(s, "readout");
                    format!(
                        "✗ {}",
                        if readout.is_empty() {
                            tr("Invalid").to_owned()
                        } else {
                            readout
                        }
                    )
                };
                Node::Label(Label {
                    model_id: id,
                    text: join_words(&[&description(s), &mark]),
                })
            }
            "Text" | "Textarea" | "Password" | "Combobox" | "IntText" | "FloatText"
            | "BoundedIntText" | "BoundedFloatText" => {
                let placeholder = s
                    .get("placeholder")
                    .and_then(Value::as_str)
                    .filter(|p| !p.is_empty() && *p != "\u{200b}");
                Node::TextInput(TextInput {
                    model_id: id,
                    value: match s.get("value") {
                        None | Some(Value::Null) => String::new(),
                        Some(v) => show(v),
                    },
                    kind: text_kind(&kind).unwrap_or("text").to_owned(),
                    placeholder: placeholder.map(str::to_owned),
                    description: description(s),
                    disabled: flag(s, "disabled"),
                })
            }
            "Dropdown" | "RadioButtons" | "Select" | "SelectMultiple" | "ToggleButtons" => {
                let select = select_kind(&kind).unwrap_or("dropdown");
                let index = s.get("index").cloned().unwrap_or(Value::Null);
                let index = if select == "multi" {
                    match &index {
                        Value::Array(_) => index,
                        v if truthy(v) => index,
                        _ => Value::Array(Vec::new()),
                    }
                } else {
                    index
                };
                Node::Select(Select {
                    model_id: id,
                    kind: select.to_owned(),
                    options: labels(s),
                    index,
                    description: description(s),
                    disabled: flag(s, "disabled"),
                })
            }
            "Label" | "HTML" => {
                let mut value = text(s, "value");
                if kind == "HTML" {
                    value = strip_html(&value);
                }
                Node::Label(Label {
                    model_id: id,
                    text: join_words(&[&description(s), &value]),
                })
            }
            "HTMLMath" => {
                let text = strip_html(&text(s, "value"));
                Node::Markdown(Markdown {
                    source: join_words(&[&description(s), &text]),
                })
            }
            "Box" | "HBox" | "VBox" => {
                let flow = text(&self.layout(s), "flex_flow");
                let direction = if !flow.is_empty() {
                    if flow.starts_with("column") {
                        "column"
                    } else {
                        "row"
                    }
                } else if kind == "VBox" {
                    "column"
                } else {
                    "row"
                };
                Node::Box(BoxNode {
                    model_id: id,
                    direction: direction.to_owned(),
                    children: self.children(s, &seen, true),
                })
            }
            "GridBox" => {
                let children = self.children(s, &seen, true);
                let columns = grid_columns(&text(&self.layout(s), "grid_template_columns"));
                match columns.filter(|c| *c >= 2) {
                    None => Node::Box(BoxNode {
                        model_id: id,
                        direction: "column".to_owned(),
                        children,
                    }),
                    Some(columns) => {
                        let rows = children
                            .chunks(columns)
                            .map(|chunk| {
                                Node::Box(BoxNode {
                                    model_id: id.clone(),
                                    direction: "row".to_owned(),
                                    children: chunk.to_vec(),
                                })
                            })
                            .collect();
                        Node::Box(BoxNode {
                            model_id: id,
                            direction: "column".to_owned(),
                            children: rows,
                        })
                    }
                }
            }
            "Tab" | "Accordion" => {
                let children: Vec<Node> = s
                    .get("children")
                    .and_then(Value::as_array)
                    .map(|refs| {
                        refs.iter()
                            .map(|r| {
                                let child = ref_id(r);
                                child
                                    .and_then(|c| self.render(c, &seen))
                                    .unwrap_or_else(|| {
                                        // 尚未打开的子项是空列，以便标题和子项保持成对。
                                        Node::Box(BoxNode {
                                            model_id: child.unwrap_or_default().to_owned(),
                                            direction: "column".to_owned(),
                                            children: Vec::new(),
                                        })
                                    })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let selected = s.get("selected_index").and_then(Value::as_i64);
                Node::Tabs(Tabs {
                    model_id: id,
                    kind: if kind == "Accordion" {
                        "accordion"
                    } else {
                        "tabs"
                    }
                    .to_owned(),
                    titles: titles(s, children.len()),
                    children,
                    selected,
                })
            }
            "Stack" => {
                let refs = s
                    .get("children")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut children = Vec::new();
                if let Some(selected) = s.get("selected_index").and_then(Value::as_i64)
                    && (0..refs.len() as i64).contains(&selected)
                    && let Some(child) =
                        ref_id(&refs[selected as usize]).and_then(|c| self.render(c, &seen))
                {
                    children.push(child);
                }
                Node::Box(BoxNode {
                    model_id: id,
                    direction: "column".to_owned(),
                    children,
                })
            }
            "Output" => {
                let outputs = s
                    .get("outputs")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter(|i| i.is_object())
                            .flat_map(|i| (self.render_output)(i))
                            .collect()
                    })
                    .unwrap_or_default();
                Node::OutputArea(OutputArea {
                    model_id: id,
                    outputs,
                })
            }
            "Image" => self.image(id, s),
            _ => unsupported(id, s),
        })
    }

    fn children(&self, state: &Map<String, Value>, seen: &[String], hide: bool) -> Vec<Node> {
        let mut out = Vec::new();
        let Some(refs) = state.get("children").and_then(Value::as_array) else {
            return out;
        };
        for reference in refs {
            let Some(child_id) = ref_id(reference) else {
                continue;
            };
            let Some(child) = self.manager.models.get(child_id) else {
                continue;
            };
            if hide && self.hidden(&child.state) {
                continue;
            }
            if let Some(node) = self.render(child_id, seen) {
                out.push(node);
            }
        }
        out
    }

    fn layout(&self, state: &Map<String, Value>) -> Map<String, Value> {
        state
            .get("layout")
            .and_then(ref_id)
            .and_then(|id| self.manager.models.get(id))
            .map(|m| m.state.clone())
            .unwrap_or_default()
    }

    fn hidden(&self, state: &Map<String, Value>) -> bool {
        let layout = self.layout(state);
        layout.get("display").and_then(Value::as_str) == Some("none")
            || layout.get("visibility").and_then(Value::as_str) == Some("hidden")
    }

    fn slider(&self, id: String, kind: &str, s: &Map<String, Value>) -> Node {
        let range = kind.contains("Range");
        let value = if range {
            match s.get("value") {
                Some(v @ Value::Array(_)) => v.clone(),
                _ => serde_json::json!([0, 0]),
            }
        } else {
            number(&s["value"], 0)
        };
        Node::Slider(Slider {
            model_id: id,
            value,
            min: number(&s["min"], 0),
            max: number(&s["max"], 100),
            step: s.get("step").cloned().unwrap_or(Value::Null),
            description: description(s),
            disabled: flag(s, "disabled"),
            vertical: s.get("orientation").and_then(Value::as_str) == Some("vertical"),
            readout: flag_or(s, "readout", true),
            integer: kind.starts_with("Int"),
            range,
        })
    }

    fn log_slider(&self, id: String, s: &Map<String, Value>) -> Node {
        let base = as_f64(&number(&s["base"], 10));
        let (lo, hi) = (number(&s["min"], 0), number(&s["max"], 4));
        let value = number(&s["value"], 1);
        let v = as_f64(&value);
        let exponent = if v <= 0.0 || base <= 0.0 || base == 1.0 {
            as_f64(&lo)
        } else {
            v.ln() / base.ln()
        };
        let slider = Node::Slider(Slider {
            model_id: id.clone(),
            value: serde_json::Number::from_f64(exponent).map_or(Value::Null, Value::Number),
            min: lo,
            max: hi,
            step: s.get("step").cloned().unwrap_or(Value::Null),
            description: description(s),
            disabled: flag(s, "disabled"),
            vertical: s.get("orientation").and_then(Value::as_str) == Some("vertical"),
            readout: false,
            integer: false,
            range: false,
        });
        let spec = opt_text(s, "readout_format").unwrap_or_else(|| ".3g".to_owned());
        with_readout(id, slider, s, format_value(&value, &spec))
    }

    fn selection_slider(&self, id: String, kind: &str, s: &Map<String, Value>) -> Node {
        let options = labels(s);
        let range = kind == "SelectionRangeSlider";
        let index = s.get("index").cloned().unwrap_or(Value::Null);
        let (value, readout) = if range {
            let pair = match &index {
                Value::Array(a) if a.len() == 2 => a.clone(),
                _ => vec![Value::from(0), Value::from(0)],
            };
            let readout = pair
                .iter()
                .map(|i| label_at(&options, i))
                .collect::<Vec<_>>()
                .join(" - ");
            (Value::Array(pair), readout)
        } else {
            let value = if index.is_i64() || index.is_u64() {
                index
            } else {
                Value::from(0)
            };
            let readout = label_at(&options, &value);
            (value, readout)
        };
        let slider = Node::Slider(Slider {
            model_id: id.clone(),
            value,
            min: Value::from(0),
            max: Value::from(options.len().saturating_sub(1)),
            step: Value::from(1),
            description: description(s),
            disabled: flag(s, "disabled"),
            vertical: s.get("orientation").and_then(Value::as_str) == Some("vertical"),
            readout: false,
            integer: true,
            range,
        });
        with_readout(id, slider, s, readout)
    }

    fn image(&self, id: String, s: &Map<String, Value>) -> Node {
        let format = {
            let f = text(s, "format");
            if f.is_empty() {
                "png".to_owned()
            } else {
                f.to_lowercase()
            }
        };
        let value = s.get("value").filter(|v| truthy(v));
        let raw: Option<Vec<u8>> = match value {
            None => Some(Vec::new()),
            Some(v) => as_bytes(v),
        };
        let (width, height) = (pixels(&s["width"]), pixels(&s["height"]));
        let as_text = |raw: &Option<Vec<u8>>| match raw {
            Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            None => value.map(show).unwrap_or_default(),
        };
        if format == "url" {
            return Node::UnsupportedWidget(UnsupportedWidget {
                model_id: id,
                model_name: "ImageModel".to_owned(),
                text: as_text(&raw),
            });
        }
        if format == "svg" || format == "svg+xml" {
            return Node::Svg(Svg {
                source: as_text(&raw),
                width,
                height,
            });
        }
        let data = match &raw {
            Some(bytes) => wire::encode(bytes),
            None => value.map(show).unwrap_or_default(),
        };
        let mime = if format == "jpg" {
            "image/jpeg".to_owned()
        } else {
            format!("image/{format}")
        };
        Node::Image(Image {
            mime,
            data,
            width,
            height,
            alt: None,
        })
    }
}

fn labels(s: &Map<String, Value>) -> Vec<String> {
    s.get("_options_labels")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(show).collect())
        .unwrap_or_default()
}

/// 带读数标签的滑块，读数关闭时只有滑块。
fn with_readout(id: String, slider: Node, s: &Map<String, Value>, readout: String) -> Node {
    if !flag_or(s, "readout", true) {
        return slider;
    }
    Node::Box(BoxNode {
        model_id: id.clone(),
        direction: "row".to_owned(),
        children: vec![
            slider,
            Node::Label(Label {
                model_id: id,
                text: readout,
            }),
        ],
    })
}

fn unsupported(id: String, s: &Map<String, Value>) -> Node {
    let name = {
        let n = text(s, "_model_name");
        if n.is_empty() {
            tr("Widget").to_owned()
        } else {
            n
        }
    };
    let title = name.strip_suffix("Model").unwrap_or(&name).to_owned();
    let mut parts = vec![title];
    let description = description(s);
    if !description.is_empty() {
        parts.push(description);
    }
    if let Some(value) = s.get("value")
        && matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
        && *value != Value::String(String::new())
    {
        parts.push(show(value));
    }
    Node::UnsupportedWidget(UnsupportedWidget {
        model_id: id,
        model_name: name,
        text: parts.join(" "),
    })
}
