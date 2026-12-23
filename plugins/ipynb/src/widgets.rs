//! 控件状态、用户事件以及与内核的往来消息。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::collector::{MAX_OUTPUTS, append_stream};
use crate::msg::Msg;
use crate::nodes::Node;
use crate::outputs::WidgetView;
use crate::util;
use crate::widget_view::{MODEL_PREFIX, Renderer, model_id, select_kind};

pub const WIDGET_TARGET: &str = "jupyter.widget";
pub const WIDGET_VIEW_MIME: &str = crate::outputs::WIDGET_VIEW_MIME;

/// 为等待回显而保留的发给内核的值的最大数量。
const MAX_PENDING: usize = 64;

/// 要在 comm 上发给内核的一条消息。
#[derive(Clone, Debug, PartialEq)]
pub struct CommMessage {
    pub comm_id: String,
    pub data: Value,
    pub buffers: Vec<Vec<u8>>,
}

impl CommMessage {
    fn new(comm_id: &str, data: Value) -> Self {
        Self {
            comm_id: comm_id.to_owned(),
            data,
            buffers: Vec::new(),
        }
    }
}

/// 内核中一个模型的状态。
pub struct Model {
    pub state: Map<String, Value>,
    echo: bool,
    /// 每个属性已发给内核但还没有回显的值，按发送顺序。
    pending: HashMap<String, Vec<Value>>,
    /// `msg_id` 最近一次变为非空的顺序，用来在嵌套输出中选出最内层的。
    capture_seq: u64,
    /// `clear_output(wait=True)` 之后，下一个追加的输出会先清除。
    clear_on_append: bool,
}

impl Model {
    pub fn kind(&self) -> String {
        let name = self
            .state
            .get("_model_name")
            .filter(|v| util::truthy(v))
            .map(util::show)
            .unwrap_or_default();
        name.strip_suffix("Model")
            .map_or(name.clone(), str::to_owned)
    }
}

/// 控件状态中的二进制数据是只有这一个成员的 JSON 对象，成员是 base64 文本。
pub const BYTES_KEY: &str = "\u{0}bytes";

pub fn bytes_value(bytes: &[u8]) -> Value {
    json!({ BYTES_KEY: winc_plugin::wire::encode(bytes) })
}

/// 由 [`bytes_value`] 生成的值的字节。
pub fn as_bytes(value: &Value) -> Option<Vec<u8>> {
    winc_plugin::wire::decode(value.as_object()?.get(BYTES_KEY)?.as_str()?)
}

/// 两个值是否相等，数字按数值比较，整数和浮点数可以相等。
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64() && (x.as_f64().is_some()),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

/// 内核的控件状态，以及控件协议的前端一侧。
#[derive(Default)]
pub struct WidgetManager {
    pub(crate) models: IndexMap<String, Model>,
    seq: u64,
}

impl WidgetManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 处理一条 iopub 消息，返回状态发生变化的模型。与控件无关的消息不产生任何变化。
    pub fn handle_message(&mut self, msg: &Msg) -> BTreeSet<String> {
        let content = &msg.content;
        let Some(comm_id) = content["comm_id"].as_str() else {
            return BTreeSet::new();
        };
        let comm_id = comm_id.to_owned();
        match msg.msg_type.as_str() {
            "comm_open" => {
                if content["target_name"] != WIDGET_TARGET {
                    return BTreeSet::new();
                }
                let data = &content["data"];
                let mut state = object(&data["state"]);
                put_buffers(&mut state, &data["buffer_paths"], &msg.buffers);
                let version = msg
                    .metadata
                    .get("version")
                    .filter(|v| util::truthy(v))
                    .map(util::show)
                    .unwrap_or_default();
                let mut model = Model {
                    state,
                    echo: supports_echo(&version),
                    pending: HashMap::new(),
                    capture_seq: 0,
                    clear_on_append: false,
                };
                self.note_capture(&mut model);
                let state = model.state.clone();
                self.models.insert(comm_id.clone(), model);
                let mut touched = BTreeSet::from([comm_id.clone()]);
                touched.extend(self.mirror_links(&comm_id, &state));
                touched
            }
            "comm_close" => {
                if self.models.shift_remove(&comm_id).is_some() {
                    BTreeSet::from([comm_id])
                } else {
                    BTreeSet::new()
                }
            }
            "comm_msg" => {
                let data = &content["data"];
                let method = data["method"].as_str();
                if !self.models.contains_key(&comm_id)
                    || !matches!(method, Some("update" | "echo_update"))
                {
                    return BTreeSet::new();
                }
                let mut state = object(&data["state"]);
                put_buffers(&mut state, &data["buffer_paths"], &msg.buffers);
                if method == Some("echo_update")
                    && let Some(model) = self.models.get_mut(&comm_id)
                {
                    state = filter_echo(model, state);
                }
                if state.is_empty() {
                    return BTreeSet::new();
                }
                if let Some(model) = self.models.get_mut(&comm_id) {
                    for (k, v) in &state {
                        model.state.insert(k.clone(), v.clone());
                    }
                }
                self.note_capture_of(&comm_id, &state);
                let mut touched = BTreeSet::from([comm_id.clone()]);
                touched.extend(self.mirror_links(&comm_id, &state));
                touched
            }
            _ => BTreeSet::new(),
        }
    }

    fn note_capture(&mut self, model: &mut Model) {
        if model.state.get("msg_id").is_some_and(util::truthy) {
            self.seq += 1;
            model.capture_seq = self.seq;
        }
    }

    fn note_capture_of(&mut self, comm_id: &str, changed: &Map<String, Value>) {
        if changed.get("msg_id").is_some_and(util::truthy) {
            self.seq += 1;
            if let Some(model) = self.models.get_mut(comm_id) {
                model.capture_seq = self.seq;
            }
        }
    }

    /// 处理一个用户操作并返回发给内核的消息。`name` 是 `click` 或 `change`，播放控件还有 `playing`
    /// 或 `repeat`。`change` 的值取节点的形式：滑块是数字或 `[low, high]`，输入框是文本，复选框是布
    /// 尔值，选择控件是一个序号或序号列表，标签页是一个序号。
    pub fn event(&mut self, model_id: &str, name: &str, value: &Value) -> Vec<CommMessage> {
        let Some(model) = self.models.get(model_id) else {
            return Vec::new();
        };
        if model.state.get("disabled").is_some_and(util::truthy) {
            return Vec::new();
        }
        let kind = model.kind();
        let changes = match name {
            "click" => {
                if kind != "Button" {
                    return Vec::new();
                }
                return vec![CommMessage::new(
                    model_id,
                    json!({"method": "custom", "content": {"event": "click"}}),
                )];
            }
            "playing" | "repeat" if kind == "Play" => {
                let mut changes = Map::new();
                changes.insert(name.to_owned(), Value::Bool(util::truthy(value)));
                Some(changes)
            }
            "change" => change_state(&kind, &model.state, value),
            _ => return Vec::new(),
        };
        let Some(changes) = changes.filter(|c| !c.is_empty()) else {
            return Vec::new();
        };
        let mut out = self.send_local(model_id, changes.clone());
        for (target_id, key, linked) in self.links_from(model_id, &changes) {
            if self.models.contains_key(&target_id) {
                let mut one = Map::new();
                one.insert(key, linked);
                out.extend(self.send_local(&target_id, one));
            }
        }
        out
    }

    fn send_local(&mut self, model_id: &str, changes: Map<String, Value>) -> Vec<CommMessage> {
        let Some(model) = self.models.get_mut(model_id) else {
            return Vec::new();
        };
        let changes: Map<String, Value> = changes
            .into_iter()
            .filter(|(k, v)| !same(model.state.get(k).unwrap_or(&Value::Null), v))
            .collect();
        if changes.is_empty() {
            return Vec::new();
        }
        for (k, v) in &changes {
            model.state.insert(k.clone(), v.clone());
        }
        if model.echo {
            for (key, value) in &changes {
                let queue = model.pending.entry(key.clone()).or_default();
                queue.push(value.clone());
                if queue.len() > MAX_PENDING {
                    queue.drain(..queue.len() - MAX_PENDING);
                }
            }
        }
        vec![CommMessage::new(
            model_id,
            json!({"method": "update", "state": changes, "buffer_paths": []}),
        )]
    }

    /// 源属性是该模型发生变化的属性的 `jslink` 和 `jsdlink` 的目标。
    fn links_from(
        &self,
        model_id: &str,
        changes: &Map<String, Value>,
    ) -> Vec<(String, String, Value)> {
        let reference = format!("{MODEL_PREFIX}{model_id}");
        let mut out = Vec::new();
        for model in self.models.values() {
            let kind = model.kind();
            if kind != "Link" && kind != "DirectionalLink" {
                continue;
            }
            let source = model.state.get("source").cloned().unwrap_or(Value::Null);
            let target = model.state.get("target").cloned().unwrap_or(Value::Null);
            let mut ends = vec![(source.clone(), target.clone())];
            if kind == "Link" {
                ends.push((target, source));
            }
            for (src, dst) in ends {
                if !(is_end(&src) && is_end(&dst)) {
                    continue;
                }
                let key = src[1].as_str().unwrap_or_default();
                if src[0].as_str() == Some(reference.as_str())
                    && let Some(value) = changes.get(key)
                    && let Some(target) = model_id_of(&dst[0])
                {
                    out.push((
                        target,
                        dst[1].as_str().unwrap_or_default().to_owned(),
                        value.clone(),
                    ));
                }
            }
        }
        out
    }

    fn mirror_links(&mut self, model_id: &str, changes: &Map<String, Value>) -> BTreeSet<String> {
        let mut touched = BTreeSet::new();
        for (target_id, key, value) in self.links_from(model_id, changes) {
            if let Some(target) = self.models.get_mut(&target_id)
                && !same(target.state.get(&key).unwrap_or(&Value::Null), &value)
            {
                target.state.insert(key, value);
                touched.insert(target_id);
            }
        }
        touched
    }

    // Output 控件

    /// 捕获该请求输出的 Output 模型，有多个时取最内层。
    pub fn capture_target(&self, parent_msg_id: &str) -> Option<String> {
        if parent_msg_id.is_empty() {
            return None;
        }
        let mut best: Option<(u64, &String)> = None;
        for (id, model) in &self.models {
            if model.kind() != "Output"
                || model.state.get("msg_id").and_then(Value::as_str) != Some(parent_msg_id)
            {
                continue;
            }
            if best.is_none_or(|(seq, _)| model.capture_seq > seq) {
                best = Some((model.capture_seq, id));
            }
        }
        best.map(|(_, id)| id.clone())
    }

    /// 向 Output 模型添加一个输出。流输出与它前面同名的流合并。
    pub fn append_output(&mut self, model_id: &str, output: &Value) {
        let Some(model) = self.models.get_mut(model_id) else {
            return;
        };
        let mut outputs: Vec<Value> = if model.clear_on_append {
            Vec::new()
        } else {
            model
                .state
                .get("outputs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        model.clear_on_append = false;
        let is_stream = output["output_type"] == "stream";
        let joins = is_stream
            && outputs.last().is_some_and(|last| {
                last["output_type"] == "stream" && last["name"] == output["name"]
            });
        if joins {
            let last = outputs.last_mut().expect("the list has a last item");
            let text = append_stream(&text_of(&last["text"]), &text_of(&output["text"]));
            last["text"] = Value::String(text);
        } else {
            let mut output = output.clone();
            if is_stream {
                output["text"] = Value::String(append_stream("", &text_of(&output["text"])));
            }
            outputs.push(output);
            if outputs.len() > MAX_OUTPUTS {
                outputs.drain(..outputs.len() - MAX_OUTPUTS);
            }
        }
        model
            .state
            .insert("outputs".to_owned(), Value::Array(outputs));
    }

    /// 清除 Output 模型，设置了 `wait` 时在它的下一个输出处清除。
    pub fn clear_output(&mut self, model_id: &str, wait: bool) {
        let Some(model) = self.models.get_mut(model_id) else {
            return;
        };
        model.clear_on_append = wait;
        if !wait {
            model
                .state
                .insert("outputs".to_owned(), Value::Array(Vec::new()));
        }
    }

    /// 直接或间接包含这个模型的模型，不含它自身。包含指状态中有 `IPY_MODEL_` 引用（children、
    /// layout、style），或者 Output 模型的输出中有控件视图。
    pub fn dependents(&self, model_id: &str) -> BTreeSet<String> {
        let mut parents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (owner, model) in &self.models {
            for reference in references(model) {
                parents.entry(reference).or_default().insert(owner.clone());
            }
        }
        let mut found = BTreeSet::new();
        let mut todo = vec![model_id.to_owned()];
        while let Some(next) = todo.pop() {
            for owner in parents.get(&next).into_iter().flatten() {
                if !found.contains(owner) && owner != model_id {
                    found.insert(owner.clone());
                    todo.push(owner.clone());
                }
            }
        }
        found
    }

    /// 重启内核后丢弃所有模型。
    pub fn reset(&mut self) {
        self.models.clear();
        self.seq = 0;
    }

    /// 控件视图的节点树，模型未知时返回 `None`。
    pub fn view_node(
        &self,
        model_id: &str,
        render_output: &dyn Fn(&Value) -> Vec<Node>,
    ) -> Option<Node> {
        Renderer::new(self, render_output).render(model_id, &[])
    }
}

impl WidgetView for WidgetManager {
    fn view(&self, model_id: &str, render_output: &dyn Fn(&Value) -> Vec<Node>) -> Option<Node> {
        self.view_node(model_id, render_output)
    }
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Array(items) => items.iter().map(util::show).collect(),
        Value::Null => String::new(),
        other => util::show(other),
    }
}

/// 丢弃比本地值更早的回显。属性有内核尚未确认的本地值时，只有等于最后发送值的回显才算数，更早的回显
/// 和其他前端的回显都被忽略。
fn filter_echo(model: &mut Model, state: Map<String, Value>) -> Map<String, Value> {
    let mut kept = Map::new();
    for (key, value) in state {
        let Some(queue) = model.pending.get_mut(&key).filter(|q| !q.is_empty()) else {
            kept.insert(key, value);
            continue;
        };
        let Some(at) = queue.iter().position(|sent| same(sent, &value)) else {
            continue;
        };
        queue.drain(..=at);
        if queue.is_empty() {
            model.pending.remove(&key);
            kept.insert(key, value);
        }
    }
    kept
}

fn supports_echo(version: &str) -> bool {
    let parts: Vec<u64> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    let major = parts.first().copied().unwrap_or(0);
    let minor = parts.get(1).copied().unwrap_or(0);
    (major, minor) >= (2, 1)
}

/// 把二进制缓冲区放回状态中 `buffer_paths` 指定的位置。
fn put_buffers(state: &mut Map<String, Value>, paths: &Value, buffers: &[Vec<u8>]) {
    let Some(paths) = paths.as_array() else {
        return;
    };
    let mut root = Value::Object(std::mem::take(state));
    for (path, buffer) in paths.iter().zip(buffers) {
        if let Some(path) = path.as_array().filter(|p| !p.is_empty()) {
            set_path(&mut root, path, bytes_value(buffer));
        }
    }
    if let Value::Object(map) = root {
        *state = map;
    }
}

fn set_path(value: &mut Value, path: &[Value], new: Value) {
    match path {
        [last] => set_in(value, last, new),
        [step, rest @ ..] => {
            if let Some(next) = step_into(value, step) {
                set_path(next, rest, new);
            }
        }
        [] => {}
    }
}

fn step_into<'a>(value: &'a mut Value, step: &Value) -> Option<&'a mut Value> {
    match value {
        Value::Object(map) => map.get_mut(step.as_str()?),
        Value::Array(items) => items.get_mut(usize::try_from(step.as_i64()?).ok()?),
        _ => None,
    }
}

fn set_in(container: &mut Value, key: &Value, value: Value) {
    match container {
        Value::Object(map) => {
            if let Some(key) = key.as_str() {
                map.insert(key.to_owned(), value);
            }
        }
        Value::Array(items) => {
            if let Some(slot) = key
                .as_i64()
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| items.get_mut(i))
            {
                *slot = value;
            }
        }
        _ => {}
    }
}

fn model_id_of(reference: &Value) -> Option<String> {
    model_id(reference.as_str()?).map(str::to_owned)
}

fn is_end(end: &Value) -> bool {
    end.as_array().is_some_and(|a| {
        a.len() == 2 && a[0].as_str().is_some_and(|r| model_id(r).is_some()) && a[1].is_string()
    })
}

/// 模型状态所引用的模型。Output 模型还引用它输出中的控件视图。
fn references(model: &Model) -> Vec<String> {
    let mut found = Vec::new();
    fn walk(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::String(s) => {
                if let Some(id) = model_id(s) {
                    found.push(id.to_owned());
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
            Value::Object(map) => map.values().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    for (key, value) in &model.state {
        if key != "outputs" {
            walk(value, &mut found);
        }
    }
    if model.kind() == "Output"
        && let Some(items) = model.state.get("outputs").and_then(Value::as_array)
    {
        for item in items {
            if let Some(id) = item["data"][WIDGET_VIEW_MIME]["model_id"].as_str() {
                found.push(id.to_owned());
            }
        }
    }
    found
}

// 从用户操作到状态变化

fn to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn to_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn clamp(value: f64, lo: Option<f64>, hi: Option<f64>) -> f64 {
    let mut value = value;
    if let Some(lo) = lo
        && value < lo
    {
        value = lo;
    }
    if let Some(hi) = hi
        && value > hi
    {
        value = hi;
    }
    value
}

fn bound(state: &Map<String, Value>, name: &str) -> Option<f64> {
    match state.get(name) {
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    }
}

fn round(value: f64) -> f64 {
    value.round_ties_even()
}

fn one(name: &str, value: Value) -> Option<Map<String, Value>> {
    let mut map = Map::new();
    map.insert(name.to_owned(), value);
    Some(map)
}

fn num(value: f64, integer: bool) -> Value {
    if integer {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// 节点形式的新值所对应的状态变化，值无效时返回 `None`。
fn change_state(kind: &str, s: &Map<String, Value>, value: &Value) -> Option<Map<String, Value>> {
    let lo = bound(s, "min");
    let max_default = |name: &str, default: f64| bound(s, name).or(Some(default));
    match kind {
        "Play" => {
            let hi = max_default("max", 100.0);
            let v = clamp(round(to_f64(value)?), lo.or(Some(0.0)), hi);
            one("value", num(v, true))
        }
        "IntSlider" | "FloatSlider" | "IntRangeSlider" | "FloatRangeSlider" => {
            let integer = kind.starts_with("Int");
            let (lo, hi) = (lo.or(Some(0.0)), max_default("max", 100.0));
            let prepare = |v: &Value| -> Option<f64> {
                let number = to_f64(v)?;
                Some(clamp(if integer { round(number) } else { number }, lo, hi))
            };
            if kind.contains("Range") {
                let items = value.as_array()?;
                let mut pair: Vec<f64> = items.iter().map(prepare).collect::<Option<_>>()?;
                pair.sort_by(f64::total_cmp);
                let pair: Vec<Value> = pair.into_iter().map(|v| num(v, integer)).collect();
                if pair.len() != 2 {
                    return None;
                }
                return one("value", Value::Array(pair));
            }
            one("value", num(prepare(value)?, integer))
        }
        "FloatLogSlider" => {
            let exponent = clamp(to_f64(value)?, lo.or(Some(0.0)), max_default("max", 4.0));
            let base = bound(s, "base").unwrap_or(10.0);
            let result = base.powf(exponent);
            if !result.is_finite() {
                return None;
            }
            one("value", num(result, false))
        }
        "SelectionSlider" | "SelectionRangeSlider" => {
            let last = s
                .get("_options_labels")
                .and_then(Value::as_array)
                .map_or(0, Vec::len) as i64
                - 1;
            if last < 0 {
                return None;
            }
            let pick =
                |v: &Value| to_f64(v).map(|f| clamp(round(f), Some(0.0), Some(last as f64)) as i64);
            if kind == "SelectionRangeSlider" {
                let mut pair: Vec<i64> =
                    value.as_array()?.iter().map(pick).collect::<Option<_>>()?;
                pair.sort_unstable();
                return one("index", json!(pair));
            }
            one("index", json!(pick(value)?))
        }
        "Checkbox" | "ToggleButton" => one("value", Value::Bool(util::truthy(value))),
        "Text" | "Textarea" | "Password" | "Combobox" => one(
            "value",
            Value::String(if value.is_null() {
                String::new()
            } else {
                util::show(value)
            }),
        ),
        "IntText" | "BoundedIntText" | "FloatText" | "BoundedFloatText" => {
            let integer = kind.contains("Int");
            let mut number = parse_number(value, integer)?;
            if kind.starts_with("Bounded") {
                number = clamp(number, bound(s, "min"), bound(s, "max"));
            }
            one("value", num(number, integer))
        }
        _ if select_kind(kind).is_some() => {
            let count = s
                .get("_options_labels")
                .and_then(Value::as_array)
                .map_or(0, Vec::len) as i64;
            if kind == "SelectMultiple" {
                let mut picked: Vec<i64> = match value {
                    Value::Array(items) => items.iter().map(to_int).collect::<Option<_>>()?,
                    Value::Null => Vec::new(),
                    _ => return None,
                };
                picked.sort_unstable();
                picked.dedup();
                picked.retain(|i| (0..count).contains(i));
                return one("index", json!(picked));
            }
            if value.is_null() {
                return one("index", Value::Null);
            }
            let index = to_int(value)?;
            if !(0..count).contains(&index) {
                return None;
            }
            one("index", json!(index))
        }
        "Tab" | "Accordion" | "Stack" => {
            if value.is_null() {
                return one("selected_index", Value::Null);
            }
            let index = to_int(value)?;
            let count = s
                .get("children")
                .and_then(Value::as_array)
                .map_or(0, Vec::len) as i64;
            if !(0..count).contains(&index) {
                return None;
            }
            one("selected_index", json!(index))
        }
        _ => None,
    }
}

fn parse_number(value: &Value, integer: bool) -> Option<f64> {
    let number = match value {
        Value::Bool(_) => return None,
        Value::Number(n) => n.as_f64()?,
        other => {
            let text = if util::truthy(other) {
                util::show(other)
            } else {
                String::new()
            };
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            text.parse::<f64>().ok()?
        }
    };
    if !number.is_finite() {
        return None;
    }
    Some(if integer { number.trunc() } else { number })
}
