//! 按执行请求收集流文本、错误和显示数据。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::{Map, Value, json};

use crate::ansi::{apply_control, stream_suffix};
use crate::msg::Msg;
use crate::util;

pub const STREAM: usize = 32768;
pub const MAX_OUTPUTS: usize = 128;
pub const MAX_CELL_BYTES: usize = 12 << 20;
pub const MAX_SESSION_BYTES: usize = 16 << 20;

pub type CollectorId = u64;

/// iopub 消息对应的 nbformat 4 输出。支持 `stream`、`display_data`、`execute_result` 和 `error`，其
/// 他类型返回 `None`。临时的 `display_id` 不属于输出，见 [`display_id_of`]。
pub fn message_to_output(msg: &Msg) -> Option<Value> {
    let content = &msg.content;
    match msg.msg_type.as_str() {
        "stream" => Some(json!({
            "output_type": "stream",
            "name": content.get("name").cloned().unwrap_or_else(|| json!("stdout")),
            "text": content.get("text").cloned().unwrap_or_else(|| json!("")),
        })),
        kind @ ("display_data" | "execute_result") => {
            let object = |v: &Value| {
                if util::truthy(v) {
                    v.clone()
                } else {
                    Value::Object(Map::new())
                }
            };
            let mut output = json!({
                "output_type": kind,
                "data": object(&content["data"]),
                "metadata": object(&content["metadata"]),
            });
            if kind == "execute_result" {
                output["execution_count"] = content["execution_count"].clone();
            }
            Some(output)
        }
        "error" => Some(json!({
            "output_type": "error",
            "ename": content.get("ename").cloned().unwrap_or_else(|| json!("")),
            "evalue": content.get("evalue").cloned().unwrap_or_else(|| json!("")),
            "traceback": if util::truthy(&content["traceback"]) { content["traceback"].clone() } else { json!([]) },
        })),
        _ => None,
    }
}

/// `display_data`、`execute_result` 或 `update_display_data` 消息的 `display_id`。
pub fn display_id_of(msg: &Msg) -> Option<String> {
    if !matches!(
        msg.msg_type.as_str(),
        "display_data" | "execute_result" | "update_display_data"
    ) {
        return None;
    }
    msg.content["transient"]["display_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 向流追加文本，保留末尾的完整行，行过长时保留该行的末尾部分。返回文本和被丢弃的字符数。
pub fn merge_stream(prev: &str, new: &str) -> (String, usize) {
    let value = if new.contains(['\r', '\u{8}']) || prev.ends_with('\r') {
        let cut = prev.rfind('\n').map_or(0, |i| i + 1);
        let tail = format!("{}{new}", &prev[cut..]);
        let body = tail.trim_end_matches(['\r', '\u{8}']);
        format!(
            "{}{}{}",
            &prev[..cut],
            apply_control(body),
            &tail[body.len()..]
        )
    } else {
        format!("{prev}{new}")
    };
    stream_suffix(&value, STREAM)
}

pub fn append_stream(prev: &str, new: &str) -> String {
    merge_stream(prev, new).0
}

fn json_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |v| v.len())
}

/// 显示在输出中但不属于输出的一行输入，记录它所跟随的输出序号、在流中的偏移和文本。
type Echo = (usize, Option<usize>, String);

/// 一个单元格一次执行的输出。
#[derive(Debug, Default)]
pub struct OutputCollector {
    pub layout: u64,
    outputs: Vec<Value>,
    echoes: VecDeque<Echo>,
    fragments: Vec<String>,
    length: usize,
    sizes: HashMap<usize, usize>,
    pub execution_count: Value,
    bound: BTreeSet<String>,
    pub truncated: bool,
    pub dropped: usize,
    pub size: usize,
    clear_pending: bool,
}

/// 一个内核会话的所有收集器，以及带 display id 的输出的登记表。`update_display_data` 消息据此更新每
/// 个单元格中的输出。
#[derive(Debug, Default)]
pub struct Collectors {
    items: HashMap<CollectorId, OutputCollector>,
    /// 所有收集器保留的输出字节数。
    pub retained: usize,
    entries: HashMap<String, Vec<(CollectorId, usize)>>,
    next: CollectorId,
}

impl Collectors {
    pub fn create(&mut self) -> CollectorId {
        self.next += 1;
        self.items.insert(self.next, OutputCollector::default());
        self.next
    }

    pub fn get(&self, id: CollectorId) -> Option<&OutputCollector> {
        self.items.get(&id)
    }

    pub fn bind(&mut self, id: CollectorId, msg_id: &str) {
        if let Some(c) = self.items.get_mut(&id) {
            c.bound.insert(msg_id.to_owned());
        }
    }

    pub fn set_execution_count(&mut self, id: CollectorId, count: Value) {
        if let Some(c) = self.items.get_mut(&id) {
            c.execution_count = count;
        }
    }

    /// 输出，其中合并了尚未处理的流文本。
    pub fn outputs(&mut self, id: CollectorId) -> &[Value] {
        self.flush(id);
        self.items.get(&id).map_or(&[], |c| c.outputs.as_slice())
    }

    pub fn is_empty_of_outputs(&self, id: CollectorId) -> bool {
        self.items
            .get(&id)
            .is_none_or(|c| c.outputs.is_empty() && c.fragments.is_empty())
    }

    /// 记录一行用于显示的输入及其在流中的位置。
    pub fn echo(&mut self, id: CollectorId, line: &str) {
        self.flush(id);
        let Some(c) = self.items.get_mut(&id) else {
            return;
        };
        let offset = c
            .outputs
            .last()
            .filter(|o| o["output_type"] == "stream")
            .map(|o| util::chars(o["text"].as_str().unwrap_or_default()));
        if c.echoes.len() == MAX_OUTPUTS {
            c.echoes.pop_front();
        }
        c.echoes
            .push_back((c.outputs.len(), offset, line.to_owned()));
        c.layout += 1;
    }

    /// 插入了回显输入的输出，返回副本。保存和复制读取的是内核自身的输出。
    pub fn display_outputs(&mut self, id: CollectorId) -> Cow<'_, [Value]> {
        self.flush(id);
        let Some(c) = self.items.get(&id) else {
            return Cow::Borrowed(&[]);
        };
        if c.echoes.is_empty() {
            return Cow::Borrowed(&c.outputs);
        }
        let mut items = c.outputs.clone();
        for (index, offset, line) in c.echoes.iter().rev() {
            let mut index = *index;
            if let Some(offset) = offset {
                let stream = items[index - 1].clone();
                let value = stream["text"].as_str().unwrap_or_default().to_owned();
                if *offset == 0 {
                    index -= 1;
                } else if *offset < util::chars(&value) {
                    let mut head = stream.clone();
                    head["text"] = Value::String(util::clip(&value, *offset));
                    let mut rest = stream;
                    rest["text"] = Value::String(util::skip(&value, *offset).to_owned());
                    items[index - 1] = head;
                    items.insert(index, rest);
                }
            }
            items.insert(
                index,
                json!({"output_type": "stream", "name": "stdout", "text": format!("{line}\n")}),
            );
        }
        Cow::Owned(items)
    }

    fn flush(&mut self, id: CollectorId) {
        let Some(c) = self.items.get_mut(&id) else {
            return;
        };
        if c.fragments.is_empty() {
            return;
        }
        let last = c.outputs.len() - 1;
        let joined: String = c.fragments.concat();
        let (value, dropped) = merge_stream(
            c.outputs[last]["text"].as_str().unwrap_or_default(),
            &joined,
        );
        c.dropped += dropped;
        c.truncated |= dropped > 0;
        c.fragments.clear();
        c.length = 0;
        if accept(c, &mut self.retained, last, value.len()) {
            c.outputs[last]["text"] = Value::String(value);
            if dropped > 0 {
                let total = c.outputs.len();
                for echo in c.echoes.iter_mut() {
                    if echo.0 == total
                        && let Some(offset) = echo.1
                    {
                        echo.1 = Some(offset.saturating_sub(dropped));
                    }
                }
            }
        }
    }

    /// 处理一条 iopub 消息，返回输出发生变化的收集器。没有对应收集器请求的消息会被忽略，但
    /// `update_display_data` 除外，它按 `display_id` 作用于每个输出。
    pub fn handle(&mut self, id: CollectorId, msg: &Msg) -> BTreeSet<CollectorId> {
        let mut changed = BTreeSet::new();
        if msg.msg_type == "update_display_data" {
            return self.apply(msg);
        }
        let Some(c) = self.items.get_mut(&id) else {
            return changed;
        };
        if !msg.parent_id.as_ref().is_some_and(|p| c.bound.contains(p)) {
            return changed;
        }
        if msg.msg_type == "clear_output" {
            if util::truthy(&msg.content["wait"]) {
                c.clear_pending = true;
                return changed;
            }
            c.clear_pending = false;
            return self.clear(id);
        }
        let Some(mut output) = message_to_output(msg) else {
            return changed;
        };
        if c.clear_pending {
            c.clear_pending = false;
            self.clear(id);
        }
        if msg.msg_type == "execute_result" {
            self.items
                .get_mut(&id)
                .expect("the collector exists")
                .execution_count = output["execution_count"].clone();
        }
        let is_stream = output["output_type"] == "stream";
        if is_stream {
            let c = self.items.get_mut(&id).expect("the collector exists");
            let joins = c.outputs.last().is_some_and(|last| {
                last["output_type"] == "stream" && last["name"] == output["name"]
            });
            if joins {
                let chunk = output["text"].as_str().unwrap_or_default().to_owned();
                if !chunk.is_empty() {
                    c.length += util::chars(&chunk);
                    c.fragments.push(chunk);
                    if c.length >= STREAM || c.fragments.len() >= 512 {
                        self.flush(id);
                    }
                }
                changed.insert(id);
                return changed;
            }
            let (text, dropped) = merge_stream("", output["text"].as_str().unwrap_or_default());
            output["text"] = Value::String(text);
            let c = self.items.get_mut(&id).expect("the collector exists");
            c.dropped += dropped;
            c.truncated |= dropped > 0;
        }
        self.flush(id);
        let c = self.items.get_mut(&id).expect("the collector exists");
        if c.outputs.len() >= MAX_OUTPUTS {
            c.truncated = true;
            return changed;
        }
        let size = if is_stream {
            output["text"].as_str().map_or(0, str::len)
        } else {
            json_len(&output)
        };
        let index = c.outputs.len();
        if !accept(c, &mut self.retained, index, size) {
            changed.insert(id);
            return changed;
        }
        c.outputs.push(output);
        if let Some(display_id) = display_id_of(msg) {
            self.entries
                .entry(display_id)
                .or_default()
                .push((id, index));
        }
        changed.insert(id);
        changed
    }

    /// 处理一条 `update_display_data` 消息。
    fn apply(&mut self, msg: &Msg) -> BTreeSet<CollectorId> {
        let mut changed = BTreeSet::new();
        let Some(display_id) = display_id_of(msg) else {
            return changed;
        };
        let object = |v: &Value| {
            if util::truthy(v) {
                v.clone()
            } else {
                Value::Object(Map::new())
            }
        };
        let data = object(&msg.content["data"]);
        let metadata = object(&msg.content["metadata"]);
        let Some(entries) = self.entries.get(&display_id).cloned() else {
            return changed;
        };
        let size = json_len(&json!([data, metadata]));
        for (id, index) in entries {
            let Some(c) = self.items.get_mut(&id) else {
                continue;
            };
            changed.insert(id);
            if !accept(c, &mut self.retained, index, size) {
                continue;
            }
            c.layout += 1;
            c.outputs[index]["data"] = data.clone();
            c.outputs[index]["metadata"] = metadata.clone();
        }
        changed
    }

    /// 处理一条 `update_display_data` 消息，作用于每个收集器。
    pub fn update_display(&mut self, msg: &Msg) -> BTreeSet<CollectorId> {
        if msg.msg_type == "update_display_data" {
            self.apply(msg)
        } else {
            BTreeSet::new()
        }
    }

    fn forget(&mut self, id: CollectorId) {
        self.entries.retain(|_, list| {
            list.retain(|(c, _)| *c != id);
            !list.is_empty()
        });
    }

    fn clear(&mut self, id: CollectorId) -> BTreeSet<CollectorId> {
        let mut changed = BTreeSet::new();
        if let Some(c) = self.items.get_mut(&id) {
            c.layout += 1;
        }
        self.forget(id);
        let Some(c) = self.items.get_mut(&id) else {
            return changed;
        };
        if c.outputs.is_empty() && c.echoes.is_empty() && !c.truncated {
            return changed;
        }
        self.retained -= c.size;
        c.size = 0;
        c.truncated = false;
        c.dropped = 0;
        c.fragments.clear();
        c.length = 0;
        c.sizes.clear();
        c.outputs = Vec::new();
        c.echoes.clear();
        changed.insert(id);
        changed
    }

    /// 清空收集器，包括执行计数和已绑定的请求。
    pub fn reset(&mut self, id: CollectorId) {
        let Some(c) = self.items.get_mut(&id) else {
            return;
        };
        self.retained -= c.size;
        c.size = 0;
        c.truncated = false;
        c.dropped = 0;
        c.fragments.clear();
        c.length = 0;
        c.sizes.clear();
        c.outputs = Vec::new();
        c.echoes.clear();
        c.execution_count = Value::Null;
        c.bound.clear();
        c.clear_pending = false;
        c.layout += 1;
        self.forget(id);
    }

    /// 丢弃已被重置的收集器。
    pub fn remove(&mut self, id: CollectorId) {
        self.items.remove(&id);
    }
}

/// 把 `index` 处输出的 `size` 字节计入限额。
fn accept(c: &mut OutputCollector, retained: &mut usize, index: usize, size: usize) -> bool {
    let old = c.sizes.get(&index).copied().unwrap_or(0);
    let new_cell = (c.size + size).checked_sub(old);
    let new_session = (*retained + size).checked_sub(old);
    if new_cell.is_none_or(|n| n > MAX_CELL_BYTES)
        || new_session.is_none_or(|n| n > MAX_SESSION_BYTES)
    {
        c.truncated = true;
        return false;
    }
    *retained = new_session.unwrap_or(0);
    c.size = new_cell.unwrap_or(0);
    c.sizes.insert(index, size);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(text: &str, name: &str, parent: &str) -> Msg {
        Msg::new("stream", json!({"name": name, "text": text}), Some(parent))
    }

    fn display(data: Value, display_id: Option<&str>, parent: &str) -> Msg {
        let mut content = json!({"data": data, "metadata": {}});
        if let Some(id) = display_id {
            content["transient"] = json!({"display_id": id});
        }
        Msg::new("display_data", content, Some(parent))
    }

    fn setup() -> (Collectors, CollectorId) {
        let mut set = Collectors::default();
        let id = set.create();
        set.bind(id, "p1");
        (set, id)
    }

    #[test]
    fn streams_merge_by_name() {
        let (mut c, id) = setup();
        for (text, name) in [
            ("a\n", "stdout"),
            ("b\n", "stdout"),
            ("oops\n", "stderr"),
            ("c\n", "stdout"),
        ] {
            c.handle(id, &stream(text, name, "p1"));
        }
        let got: Vec<(String, String)> = c
            .outputs(id)
            .iter()
            .map(|o| {
                (
                    o["name"].as_str().unwrap().into(),
                    o["text"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("stdout", "a\nb\n"),
                ("stderr", "oops\n"),
                ("stdout", "c\n")
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
    }

    #[test]
    fn clear_output_with_wait_defers_to_the_next_output() {
        let (mut c, id) = setup();
        c.handle(id, &stream("old\n", "stdout", "p1"));
        let wait = Msg::new("clear_output", json!({"wait": true}), Some("p1"));
        assert!(c.handle(id, &wait).is_empty());
        assert_eq!(c.outputs(id).len(), 1);
        let status = Msg::new("status", json!({"execution_state": "idle"}), Some("p1"));
        assert!(c.handle(id, &status).is_empty());
        assert_eq!(c.outputs(id).len(), 1);
        assert_eq!(
            c.handle(id, &stream("new\n", "stdout", "p1")),
            BTreeSet::from([id])
        );
        assert_eq!(
            c.outputs(id),
            [json!({"output_type": "stream", "name": "stdout", "text": "new\n"})]
        );
        let now = Msg::new("clear_output", json!({"wait": false}), Some("p1"));
        assert_eq!(c.handle(id, &now), BTreeSet::from([id]));
        assert!(c.outputs(id).is_empty());
    }

    #[test]
    fn display_updates_reach_every_collector() {
        let mut c = Collectors::default();
        let (first, second) = (c.create(), c.create());
        c.bind(first, "p1");
        c.bind(second, "p2");
        c.handle(
            first,
            &display(json!({"text/plain": "v1"}), Some("d"), "p1"),
        );
        c.handle(second, &stream("x\n", "stdout", "p2"));
        c.handle(
            second,
            &display(json!({"text/plain": "v1"}), Some("d"), "p2"),
        );
        assert!(c.outputs(first)[0].get("transient").is_none());
        let update = Msg::new(
            "update_display_data",
            json!({"data": {"text/plain": "v2"}, "metadata": {}, "transient": {"display_id": "d"}}),
            Some("p3"),
        );
        assert_eq!(c.handle(first, &update), BTreeSet::from([first, second]));
        assert_eq!(c.outputs(first)[0]["data"], json!({"text/plain": "v2"}));
        assert_eq!(c.outputs(second)[1]["data"], json!({"text/plain": "v2"}));
        assert_eq!((c.outputs(first).len(), c.outputs(second).len()), (1, 2));
        c.reset(second);
        assert_eq!(c.handle(first, &update), BTreeSet::from([first]));
    }

    #[test]
    fn messages_of_other_requests_are_ignored() {
        let (mut c, id) = setup();
        assert!(c.handle(id, &stream("x\n", "stdout", "other")).is_empty());
        let clear = Msg::new("clear_output", json!({"wait": false}), Some("other"));
        assert!(c.handle(id, &clear).is_empty());
        let result = Msg::new(
            "execute_result",
            json!({"data": {}, "metadata": {}, "execution_count": 3}),
            None,
        );
        assert!(c.handle(id, &result).is_empty());
        let comm = Msg::new("comm_msg", json!({"comm_id": "c", "data": {}}), Some("p1"));
        assert!(c.handle(id, &comm).is_empty());
        assert!(c.outputs(id).is_empty());
        assert_eq!(c.get(id).unwrap().execution_count, Value::Null);
    }
}
