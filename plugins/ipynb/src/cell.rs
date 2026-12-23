//! 读取单元格并保存字段原有的排列和文本形式。

use std::rc::Rc;

use serde_json::{Map, Value};

use crate::pyjson::Style;
use crate::util;

pub const KINDS: [&str; 3] = ["code", "markdown", "raw"];

const SPLIT_MIMES: [&str; 2] = ["application/javascript", "image/svg+xml"];

/// 文件不是受支持的 notebook。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotebookError(pub String);

impl std::fmt::Display for NotebookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotebookError {}

/// 输出的一个文本字段。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Text,
    Data(String),
}

/// 一个输出的文本字段在文件中的形式，即字符串或字符串列表。其他形式的字段不记录。
pub type Forms = Vec<(Field, Value)>;

pub fn form<'a>(forms: &'a Forms, field: &Field) -> Option<&'a Value> {
    forms.iter().find(|(f, _)| f == field).map(|(_, v)| v)
}

/// 一个单元格。
///
/// `id` 是文件中的 id，文件没有时为 `None`。`key` 在会话内唯一，notebook 的方法通过它查找单元格。id
/// 有效且未被占用时 `key` 等于 `id`，否则是新生成的 8 位十六进制字符串。
///
/// `source` 和输出的文本字段在内存中始终是字符串，文件中原有的形式另外保存并在写回时还原。非代码单
/// 元格没有输出和执行计数，也不会写入文件。
#[derive(Clone, Debug)]
pub struct Cell {
    pub id: Option<String>,
    pub kind: String,
    pub source: String,
    pub metadata: Map<String, Value>,
    pub outputs: Rc<Vec<Value>>,
    pub execution_count: Value,
    pub attachments: Option<Rc<Map<String, Value>>>,
    pub key: String,
    pub(crate) extra: Map<String, Value>,
    pub(crate) keys: Vec<String>,
    pub(crate) source_raw: Option<Value>,
    pub(crate) output_raw: Rc<Vec<Forms>>,
}

impl Cell {
    pub fn new(id: Option<String>, kind: &str, source: &str, key: &str) -> Self {
        Self {
            id,
            kind: kind.to_owned(),
            source: source.to_owned(),
            metadata: Map::new(),
            outputs: Rc::new(Vec::new()),
            execution_count: Value::Null,
            attachments: None,
            key: key.to_owned(),
            extra: Map::new(),
            keys: Vec::new(),
            source_raw: None,
            output_raw: Rc::new(Vec::new()),
        }
    }
}

/// 文件的写出方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    pub style: Style,
    pub newline: String,
    pub head: String,
    pub tail: String,
}

impl Default for Format {
    fn default() -> Self {
        Self {
            style: Style::default(),
            newline: "\n".to_owned(),
            head: String::new(),
            tail: "\n".to_owned(),
        }
    }
}

/// 以 `{`、换行和第一个键开头的文件的缩进。
fn indent_of(body: &str) -> Option<String> {
    let rest = body.strip_prefix('{')?;
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))?;
    let end = rest.find(|c: char| c != ' ' && c != '\t')?;
    let next = rest[end..].chars().next()?;
    (!next.is_whitespace()).then(|| rest[..end].to_owned())
}

/// 第一个键与其值之间的文本，例如 `: `。
fn key_separator(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let mut i = 1;
    while let Some(c) = body[i..].chars().next().filter(|c| c.is_whitespace()) {
        i += c.len_utf8();
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    loop {
        match bytes.get(i)? {
            b'"' => break,
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    i += 1;
    let from = i;
    while bytes.get(i).is_some_and(|b| matches!(b, b' ' | b'\t')) {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while bytes.get(i).is_some_and(|b| matches!(b, b' ' | b'\t')) {
        i += 1;
    }
    body.get(from..i).map(str::to_owned)
}

/// 文本是否把某个非 ASCII 字符写成了 `\u` 转义。
fn escapes_non_ascii(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        let mut run = 0;
        while bytes.get(i + run) == Some(&b'\\') {
            run += 1;
        }
        let at = i + run;
        i = at;
        if run % 2 == 1
            && bytes.get(at) == Some(&b'u')
            && let Some(hex) = body.get(at + 1..at + 5)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && u32::from_str_radix(hex, 16).is_ok_and(|v| v >= 0x80)
        {
            return true;
        }
    }
    false
}

/// 每个对象的键是否都按顺序排列。
fn all_sorted(value: &Value) -> bool {
    let mut stack = vec![value];
    while let Some(item) = stack.pop() {
        match item {
            Value::Object(map) => {
                if !map.keys().is_sorted() {
                    return false;
                }
                stack.extend(map.values());
            }
            Value::Array(items) => stack.extend(items),
            _ => {}
        }
    }
    true
}

/// 根据文件开头的样本读出文件的写出方式。`sorted` 表示文档中所有对象的键是否都按顺序排列。
pub fn detect_format(text: &str, sorted: bool) -> Format {
    let stripped = text.trim_start();
    let head = &text[..text.len() - stripped.len()];
    let body = stripped.trim_end();
    let tail = &stripped[body.len()..];
    let newline = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let indent = indent_of(body);
    let key_sep = key_separator(body).unwrap_or_else(|| ": ".to_owned());
    let item_sep = if indent.is_some() || !body.contains(", \"") {
        ","
    } else {
        ", "
    };
    let ensure_ascii = body.is_ascii() && escapes_non_ascii(body);
    Format {
        style: Style {
            indent,
            sort_keys: sorted,
            ensure_ascii,
            item_sep: item_sep.to_owned(),
            key_sep,
        },
        newline: newline.to_owned(),
        head: head.to_owned(),
        tail: tail.to_owned(),
    }
}

/// 文档中所有对象的键是否都按顺序排列。
pub fn keys_sorted(data: &Map<String, Value>, cells: &[Value]) -> bool {
    data.keys().is_sorted() && data.values().all(all_sorted) && cells.iter().all(all_sorted)
}

/// 把文件中的文本字段转成字符串，并在原值是字符串或字符串列表时保留原有形式。其他值原样返回。
fn join(value: Value) -> (Value, Option<Value>) {
    match &value {
        Value::String(_) => (value.clone(), Some(value)),
        Value::Array(items) if items.iter().all(Value::is_string) => {
            let text = util::joined(&value).unwrap_or_default();
            (Value::String(text), Some(value))
        }
        _ => (value, None),
    }
}

/// 按文件的形式写出文本。文本未改动时复用原来的列表。
pub fn split(text: &Value, original: Option<&Value>, default_list: bool) -> Value {
    let Value::String(text) = text else {
        return text.clone();
    };
    let lines = |text: &str| {
        Value::Array(
            util::splitlines(text)
                .into_iter()
                .map(Value::from)
                .collect(),
        )
    };
    match original {
        Some(list @ Value::Array(_)) => {
            if util::joined(list).as_deref() == Some(text.as_str()) {
                list.clone()
            } else {
                lines(text)
            }
        }
        Some(Value::String(_)) => Value::String(text.clone()),
        _ if default_list => lines(text),
        _ => Value::String(text.clone()),
    }
}

fn is_json_mime(mime: &str) -> bool {
    mime == "application/json" || (mime.starts_with("application/") && mime.ends_with("+json"))
}

/// 合并输出的各个文本字段，并返回带有各字段原有形式的输出。
pub fn read_output(raw: Value) -> (Value, Forms) {
    let Value::Object(mut out) = raw else {
        return (raw, Vec::new());
    };
    let mut forms: Forms = Vec::new();
    if let Some(text) = out.get_mut("text") {
        let (joined, original) = join(text.take());
        *text = joined;
        if let Some(original) = original {
            forms.push((Field::Text, original));
        }
    }
    if let Some(Value::Object(data)) = out.get_mut("data") {
        for (mime, value) in data.iter_mut() {
            if is_json_mime(mime) {
                continue;
            }
            let (joined, original) = join(value.take());
            *value = joined;
            if let Some(original) = original {
                forms.push((Field::Data(mime.clone()), original));
            }
        }
    }
    (Value::Object(out), forms)
}

/// [`read_output`] 的逆操作。新输出的文本按 nbformat 的规则拆成行。
pub fn write_output(out: &Value, forms: &Forms) -> Value {
    let Value::Object(map) = out else {
        return out.clone();
    };
    let mut res = map.clone();
    if let Some(text) = res.get_mut("text") {
        *text = split(text, form(forms, &Field::Text), true);
    }
    if let Some(Value::Object(data)) = res.get_mut("data") {
        for (mime, value) in data.iter_mut() {
            if is_json_mime(mime) {
                continue;
            }
            let default_list = mime.starts_with("text/") || SPLIT_MIMES.contains(&mime.as_str());
            *value = split(value, form(forms, &Field::Data(mime.clone())), default_list);
        }
    }
    Value::Object(res)
}

/// 读取一个单元格。`position` 在报错时用来指明它。
pub fn read_cell(raw: Value, position: usize) -> Result<Cell, NotebookError> {
    let no_type = || NotebookError(format!("cell {position} has no cell_type"));
    let Value::Object(mut raw) = raw else {
        return Err(no_type());
    };
    let kind = raw
        .get("cell_type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(no_type)?;
    let keys: Vec<String> = raw.keys().cloned().collect();
    let mut known = vec!["cell_type", "metadata", "source", "attachments"];
    let id = raw.get("id").and_then(Value::as_str).map(str::to_owned);
    if id.is_some() {
        known.push("id");
    }
    let source = raw
        .get_mut("source")
        .map_or(Value::String(String::new()), Value::take);
    let (source, source_raw) = join(source);
    let Value::String(source) = source else {
        return Err(NotebookError(format!(
            "cell {position} has an invalid source"
        )));
    };
    let metadata = match raw.get_mut("metadata").map(Value::take) {
        None => Map::new(),
        Some(Value::Object(m)) => m,
        Some(_) => {
            return Err(NotebookError(format!(
                "cell {position} has invalid metadata"
            )));
        }
    };
    let attachments = match raw.get_mut("attachments").map(Value::take) {
        Some(Value::Object(a)) => Some(Rc::new(a)),
        _ => None,
    };
    let mut cell = Cell::new(id, &kind, &source, "");
    cell.metadata = metadata;
    cell.attachments = attachments;
    cell.keys = keys;
    cell.source_raw = source_raw;
    if kind == "code" {
        known.extend(["outputs", "execution_count"]);
        let outputs = match raw.get_mut("outputs").map(Value::take) {
            None => Vec::new(),
            Some(Value::Array(items)) => items,
            Some(_) => {
                return Err(NotebookError(format!(
                    "cell {position} has invalid outputs"
                )));
            }
        };
        let (items, forms): (Vec<Value>, Vec<Forms>) = outputs.into_iter().map(read_output).unzip();
        cell.outputs = Rc::new(items);
        cell.output_raw = Rc::new(forms);
        cell.execution_count = raw
            .get_mut("execution_count")
            .map_or(Value::Null, Value::take);
    }
    cell.extra = raw
        .into_iter()
        .filter(|(key, _)| !known.contains(&key.as_str()))
        .collect();
    Ok(cell)
}
