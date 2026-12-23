//! 构建视图中页面的节点。内核的消息只替换发生变化的输出区域。

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use serde_json::{Map, Value, json};

use crate::cell::KINDS;
use crate::env::Env;
use crate::lang::{thousands, tr, trf};
use crate::native::{Limit, Native, NodeExt, Res, boxed, button, size, text};
use crate::nodes::{Node, Span, Text};
use crate::outputs::{LOADER_MIMES, RenderContext, render_markdown_cell, render_output};
use crate::page::Page;
use crate::util::{self, clip};

const BATCH: usize = 8;
const GROUP: usize = 5;

fn icon(action: &str) -> &'static str {
    match action {
        "all" | "run" => "winc:run",
        "interrupt" => "winc:stop",
        "restart" => "winc:restart",
        "choose" => "winc:list",
        "clearAll" => "winc:clean",
        "add" => "winc:code",
        "addMarkdown" | "preview" | "selectCell" => "winc:markdown",
        "delete" => "winc:delete",
        "up" => "icons/up.svg",
        "down" => "icons/down.svg",
        "after" => "icons/insert-below.svg",
        "edit" => "icons/edit.svg",
        _ => "",
    }
}

/// 视图中的单元格，按文档顺序。
#[derive(Default)]
pub struct Visible {
    order: Vec<String>,
    set: HashSet<String>,
}

impl Visible {
    pub fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.order.iter()
    }

    pub fn push(&mut self, key: String) {
        self.set.insert(key.clone());
        self.order.push(key);
    }

    pub fn pop(&mut self) -> Option<String> {
        let key = self.order.pop()?;
        self.set.remove(&key);
        Some(key)
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.set.clear();
    }

    pub fn keys(&self) -> &HashSet<String> {
        &self.set
    }
}

fn is_bad_source(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
}

/// 统计树中的节点、控件、输入框、编辑器和显示的字符数。
pub fn usage(nodes: &[Value]) -> (usize, usize, usize, usize, usize) {
    let (mut count, mut controls, mut inputs, mut editors, mut chars) = (0, 0, 0, 0, 0);
    let mut stack: Vec<&Value> = nodes.iter().collect();
    while let Some(node) = stack.pop() {
        count += 1;
        let kind = node["type"].as_str().unwrap_or_default();
        if let Some(children) = node["children"].as_array() {
            stack.extend(children);
        }
        if kind == "code" && util::truthy(&node["editable"]) {
            editors += 1;
            controls += 1;
        } else if kind == "input" {
            inputs += 1;
            controls += 1;
        } else if util::truthy(&node["activate"])
            || matches!(
                kind,
                "button" | "select" | "checkbox" | "slider" | "play" | "tabs" | "animation"
            )
        {
            controls += 1;
        }
        if matches!(kind, "table" | "animation" | "image" | "svg") {
            chars += characters(node);
            continue;
        }
        for field in ["text", "source", "label", "tooltip", "placeholder", "latex"] {
            chars += node[field].as_str().map_or(0, util::chars);
        }
        for field in ["options", "titles"] {
            chars += node[field].as_array().map_or(0, |a| {
                a.iter().map(|s| s.as_str().map_or(0, util::chars)).sum()
            });
        }
        for span in node["spans"].as_array().into_iter().flatten() {
            chars += match span {
                Value::String(s) => util::chars(s),
                other => other["text"].as_str().map_or(0, util::chars),
            };
        }
    }
    (count, controls, inputs, editors, chars)
}

/// 树中所有文本值的字符。
pub fn characters(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.iter().map(characters).sum(),
        Value::Object(map) => map.values().map(characters).sum(),
        Value::String(s) => util::chars(s),
        _ => 0,
    }
}

pub fn row(children: Vec<Value>) -> Value {
    boxed(children).with("direction", "row").with("gap", 6)
}

pub fn editor_source(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn editable(kind: &str, source: &str) -> bool {
    KINDS.contains(&kind)
        && util::chars(&editor_source(source)) <= 100_000
        && !source.chars().any(is_bad_source)
}

fn heavy(item: &Value) -> bool {
    if !item.is_object() || item["output_type"] == "stream" {
        return false;
    }
    item["data"].as_object().is_some_and(|data| {
        data.iter().any(|(mime, value)| {
            mime.starts_with("image/")
                || mime.starts_with("application/vnd.")
                || (mime != "text/plain" && value.as_str().is_some_and(|s| util::chars(s) > 8192))
        })
    })
}

fn group_size(outputs: &[Value]) -> usize {
    if outputs
        .iter()
        .any(|o| o["text"].as_str().is_some_and(|t| util::chars(t) > 12000))
    {
        1
    } else {
        GROUP
    }
}

impl Page {
    pub fn is_compact(&self, env: &Env) -> bool {
        env.caps.icons && env.caps.focused
    }

    fn width(&self, env: &Env) -> Map<String, Value> {
        let mut map = Map::new();
        if env.caps.wide {
            map.insert("width".to_owned(), json!("wide"));
        }
        map
    }

    pub fn view_close(&mut self, env: &mut Env) {
        for native in self.native.values_mut() {
            native.dispose(&mut env.images);
        }
        self.native.clear();
        self.tails.clear();
    }

    pub fn update(&self, env: &Env, name: &str, node: Value) {
        self.send(env, "winc/update", json!({"id": name, "node": node}));
    }

    /// 告知 Winc 文档版本以及哪些控件用来编辑它。
    pub fn dirty(&self, env: &Env, controls: bool) {
        let mut params = json!({"version": self.version, "dirty": self.book().dirty()});
        if controls {
            let mut edits: Vec<String> = ["add", "addMarkdown", "clearAll"]
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            for (name, (action, _)) in &self.actions {
                if [
                    "src", "kind", "menu", "confirm", "up", "down", "after", "delete",
                ]
                .contains(&action.as_str())
                {
                    edits.push(name.clone());
                }
            }
            if let Some((name, _, _)) = &self.deleted {
                edits.push(name.clone());
            }
            params["edits"] = json!(edits);
        }
        self.send(env, "winc/setDirty", params);
    }

    fn tool(&self, env: &Env, action: &str, title: Option<&str>) -> Value {
        let node = button(action, title.unwrap_or_else(|| tr(action)));
        if env.caps.icons {
            node.with("icon", icon(action))
        } else {
            node
        }
    }

    pub fn toolbar(&self, env: &Env) -> Value {
        let active = self.state == "busy" || self.has_queue();
        let kernel_button = trf("kernelButton", &[("kernel", &clip(&self.kernel, 14))]);
        row(vec![
            self.state_node(),
            self.tool(env, "all", None).with("primary", true),
            self.tool(env, "interrupt", None).with("disabled", !active),
            self.tool(env, "restart", None),
            self.tool(env, "choose", Some(&kernel_button))
                .with("tooltip", tr("choose"))
                .with("disabled", active),
            self.tool(env, "clearAll", None)
                .with("tooltip", tr("clearTip"))
                .with("disabled", active || !self.session.running.is_empty()),
        ])
        .with("id", "toolbar")
    }

    pub fn update_toolbar(&mut self, env: &Env) {
        let current = self.toolbar(env);
        if self.last_toolbar.as_ref() != Some(&current) {
            self.update(env, "toolbar", current.clone());
            self.last_toolbar = Some(current);
        }
    }

    pub fn end(&self) -> usize {
        self.start + self.visible.len()
    }

    fn navigation_node(&self) -> Value {
        let total = self.book().cells.len();
        let range = if total > 0 {
            trf(
                "range",
                &[
                    ("first", &total.min(self.start + 1).to_string()),
                    ("last", &self.end().to_string()),
                    ("total", &total.to_string()),
                ],
            )
        } else {
            tr("empty").to_owned()
        };
        row(vec![
            button("prevPage", tr("prevPage")).with("disabled", self.start == 0),
            button("jump", tr("jump")),
            button("nextPage", tr("nextPage")).with("disabled", self.end() >= total),
            text(&range).with("muted", true),
        ])
        .with("id", "nav")
    }

    fn roots(&self, env: &Env, mut nodes: Vec<Value>) -> Vec<Value> {
        let mut roots = vec![self.toolbar(env), self.result_node()];
        let total = self.book().cells.len();
        if let Some((name, index, _)) = &self.deleted {
            let offset = index.wrapping_sub(self.start);
            if (self.start <= *index && *index < self.end())
                || (*index == self.end() && self.end() == total)
            {
                // 这一行不计入页面范围，始终位于最后一个单元格之后。
                let undo = row(vec![
                    text(tr("deleted")).with("muted", true),
                    button(name, tr("undo")),
                ]);
                nodes.insert(offset.min(nodes.len()), undo);
            }
        }
        if self.start > 0 || self.end() < total {
            roots.push(self.navigation_node());
        }
        roots.push(
            boxed(nodes)
                .with("id", "cells")
                .with("gap", if env.caps.cards { 8 } else { 0 }),
        );
        if self.end() < total {
            let mut footer = row(vec![button("nextPageEnd", tr("nextPage"))]);
            if env.caps.scrolled {
                footer.set("id", "footer");
            }
            roots.push(footer);
        } else {
            roots.push(row(vec![
                self.tool(env, "add", None),
                self.tool(env, "addMarkdown", None),
            ]));
        }
        roots
    }

    fn editor_limit(&self, env: &Env) -> usize {
        env.caps
            .limits
            .code_inputs
            .unwrap_or(env.caps.limits.inputs)
    }

    /// 代码编辑器没有单独限额时，两种输入共用同一份配额。
    fn input_count(&self, env: &Env, fields: usize, editors: usize) -> usize {
        if env.caps.limits.code_inputs.is_some() {
            fields
        } else {
            fields + editors
        }
    }

    fn fits(&mut self, env: &Env, roots: &[Value]) -> bool {
        let limits = env.caps.limits;
        let (count, controls, fields, editors, chars) = usage(roots);
        let inputs = self.input_count(env, fields, editors);
        if count > limits.nodes
            || controls > limits.controls
            || editors > self.editor_limit(env)
            || inputs > limits.inputs
            || chars > limits.page_text
        {
            return false;
        }
        let mut params = json!({"page": "notebook", "tab": self.tab, "nodes": roots});
        if let Value::Object(map) = &mut params {
            map.extend(self.width(env));
        }
        let message = json!({"jsonrpc": "2.0", "method": "winc/render", "params": params});
        if size(&message) > limits.message {
            return false;
        }
        self.usage = (count, controls, inputs, chars);
        self.editors = editors;
        true
    }

    /// 先按每个单元格至少需要的资源，排除放不进一页的文档。
    fn can_show_all(&self, env: &Env) -> bool {
        let cells = &self.book().cells;
        let limits = env.caps.limits;
        if cells.len() > limits.controls {
            return false;
        }
        let separate = limits.code_inputs.is_some();
        // 每个单元格有边框、标题行、标记和正文，代码单元格还有运行按钮和输出区域。
        let mut nodes = 4 * cells.len();
        if separate && nodes > limits.nodes {
            return false;
        }
        let (mut editors, mut chars) = (0, 0);
        for cell in cells {
            if separate && cell.kind == "code" {
                nodes += 2;
                if nodes > limits.nodes {
                    return false;
                }
            }
            if cell.kind == "markdown" && !self.editing.contains(&cell.key) {
                continue;
            }
            if editable(&cell.kind, &cell.source) {
                editors += 1;
                if editors > self.editor_limit(env) {
                    return false;
                }
                if separate {
                    chars += util::chars(&editor_source(&cell.source));
                    if chars > limits.page_text {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// 显示整个文档，放不下一页时显示其中的一页。
    pub fn show(
        &mut self,
        env: &mut Env,
        start: usize,
        initial: bool,
        backwards: bool,
        focus: Option<usize>,
    ) -> Res<()> {
        let total = self.book().cells.len();
        self.selected = focus
            .and_then(|f| self.book().cells.get(f))
            .map(|c| c.key.clone());
        let mut full = self.can_show_all(env);
        let mut batch = BATCH;
        if env.caps.scrolled && start == self.start && !backwards {
            batch = batch.max(self.visible.len());
        }
        let mut length = if full { total } else { total.min(batch) };
        let (roots, nodes_len, nodes) = loop {
            self.view_close(env);
            self.actions.clear();
            self.menus.clear();
            self.visible.clear();
            if full {
                self.start = 0;
            } else if backwards {
                self.start = start.saturating_sub(length);
                length = start - self.start;
            } else {
                self.start = start.min(total.saturating_sub(1));
                if let Some(f) = focus
                    && !(self.start <= f && f < self.start + length)
                {
                    self.start = f;
                }
            }
            if (env.caps.cards || self.is_compact(env)) && focus.is_none() && total > 0 {
                self.selected = Some(self.book().cells[self.start].key.clone());
            }
            let mut nodes = Vec::new();
            for index in self.start..total.min(self.start + length) {
                let key = self.book().cells[index].key.clone();
                nodes.push(self.cell(env, &key, index, false));
                self.visible.push(key);
            }
            let roots = self.roots(env, nodes.clone());
            if self.fits(env, &roots) {
                break (roots, nodes.len(), nodes);
            }
            if nodes.len() <= 1 {
                return Err(Limit);
            }
            length = BATCH.min(nodes.len() / 2);
            full = false;
        };
        self.register_visible(env);
        self.last_toolbar = Some(roots[0].clone());
        let limits = env.caps.limits;
        // 两种输入共用一份配额时，大文件的第一屏单独发送。图片不计入绘制所用的消息。
        if limits.code_inputs.is_none()
            && initial
            && full
            && nodes_len > BATCH
            && self.doc.raw.len() > 1 << 20
            && self.usage.0 < limits.nodes
        {
            let mut first = self.roots(env, nodes[..4].to_vec());
            let at = first.len() - 1;
            first.insert(at, boxed(Vec::new()).with("id", "remaining"));
            self.send_render(env, first);
            let rest = boxed(nodes[4..].to_vec())
                .with("id", "remaining")
                .with("gap", if env.caps.cards { 8 } else { 0 });
            self.update(env, "remaining", rest);
        } else {
            self.send_render(env, roots);
        }
        if !initial {
            self.report_status(env);
        }
        Ok(())
    }

    fn send_render(&self, env: &Env, nodes: Vec<Value>) {
        let mut params = json!({"nodes": nodes});
        if let Value::Object(map) = &mut params {
            map.extend(self.width(env));
        }
        self.send(env, "winc/render", params);
    }

    fn register_visible(&mut self, env: &Env) {
        self.session.visible = Some(self.visible.keys().clone());
        self.dirty(env, true);
    }

    /// 每次接近页面末尾时，在末尾追加一批单元格。
    pub fn scrolled(&mut self, env: &mut Env, near: &Value) {
        match near {
            Value::Bool(false) => {
                self.near_end = false;
                return;
            }
            Value::Bool(true) => {}
            _ => return,
        }
        let total = self.book().cells.len();
        if self.near_end || self.end() >= total {
            return;
        }
        self.near_end = true;
        let end = self.end();
        let first = &self.book().cells[end];
        if self.editors >= self.editor_limit(env)
            && editable(&first.kind, &first.source)
            && (first.kind != "markdown" || self.editing.contains(&first.key))
        {
            return;
        }
        let keys: Vec<String> = self.visible.iter().cloned().collect();
        let mut nodes: Vec<Value> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            nodes.push(self.cell(env, key, self.start + i, false));
        }
        for index in end..total.min(end + BATCH) {
            let key = self.book().cells[index].key.clone();
            nodes.push(self.cell(env, &key, index, false));
            self.visible.push(key);
        }
        // 按实际的树收回放不下的内容，不改动已有的编辑器。
        let roots = loop {
            let roots = self.roots(env, nodes.clone());
            if self.fits(env, &roots) {
                break roots;
            }
            if self.end() == end {
                return;
            }
            if let Some(key) = self.visible.pop() {
                self.discard(env, &key);
            }
            nodes.pop();
        };
        if self.end() == end {
            return;
        }
        self.register_visible(env);
        self.update(env, "cells", roots[roots.len() - 2].clone());
        let nav = self.navigation_node();
        self.update(env, "nav", nav);
        if self.end() == total {
            self.update(env, "footer", roots[roots.len() - 1].clone());
        }
    }

    pub fn prompt(&self, cell: &crate::cell::Cell) -> String {
        if cell.kind != "code" {
            return String::new();
        }
        let count = match self
            .session
            .collector_id(&cell.key)
            .and_then(|id| self.session.collectors.get(id))
        {
            Some(c) => c.execution_count.clone(),
            None => cell.execution_count.clone(),
        };
        if self.is_queued(&cell.key) || self.session.running.contains(&cell.key) {
            return tr("busyPrompt").to_owned();
        }
        if count.is_null() {
            tr("emptyPrompt").to_owned()
        } else {
            trf("prompt", &[("count", &util::show(&count))])
        }
    }

    fn marker(&self, env: &Env, key: &str) -> Value {
        let Some(cell) = self.book().cell(key) else {
            return text("");
        };
        let mut label = self.prompt(cell);
        if !env.caps.cards && self.selected.as_deref() == Some(key) {
            label = trf("selected", &[("prompt", &label)]).trim().to_owned();
        }
        text(&label)
            .with("id", self.name(key, "number"))
            .with("mono", true)
    }

    pub fn prompts(&mut self, env: &Env, keys: &BTreeSet<String>) {
        let wanted: Vec<String> = self
            .visible
            .iter()
            .filter(|k| keys.contains(*k))
            .filter(|k| self.book().cell(k).is_some_and(|c| c.kind == "code"))
            .cloned()
            .collect();
        for key in wanted {
            let node = self.marker(env, &key);
            let id = node["id"].as_str().unwrap_or_default().to_owned();
            self.update(env, &id, node);
        }
    }

    /// 一个控件获得了焦点。只有登记在此页面上的控件才算数。
    pub fn focused(&mut self, env: &mut Env, name: &Value) {
        let Some(name) = name.as_str() else {
            return;
        };
        let key = if let Some(q) = self.question.as_ref().filter(|q| {
            name == q.name
                || name == format!("{}.send", q.name)
                || name == format!("{}.cancel", q.name)
        }) {
            Some(q.key.clone())
        } else if let Some((_, key)) = self.actions.get(name) {
            Some(key.clone())
        } else {
            self.native
                .iter()
                .find(|(_, n)| n.events.contains_key(name))
                .map(|(k, _)| k.clone())
        };
        if let Some(key) = key
            && self.visible.contains(&key)
            && self.selected.as_deref() != Some(&key)
            && let Some(index) = self.book().index(&key)
        {
            self.advance(env, index, None);
        }
    }

    /// 选中 `target` 处的单元格，它不在视图内时显示它所在的页面。
    pub fn advance(&mut self, env: &mut Env, target: usize, starting: Option<&str>) {
        let Some(key) = self.book().cells.get(target).map(|c| c.key.clone()) else {
            return;
        };
        if !self.visible.contains(&key) {
            if self.show(env, target, false, false, Some(target)).is_err() {
                env.page_too_large();
            }
            return;
        }
        let cards = env.caps.cards || self.is_compact(env);
        if cards && self.selected.as_deref() == Some(&key) {
            return;
        }
        let previous = self.selected.replace(key.clone());
        if cards {
            let mut changed = Vec::new();
            for k in [previous, Some(key.clone())].into_iter().flatten() {
                if self.visible.contains(&k) {
                    self.discard(env, &k);
                    let index = self.book().index(&k).unwrap_or(0);
                    changed.push(self.cell(env, &k, index, starting == Some(k.as_str())));
                    // 卡片已有这个输出，所以计时器不必再发送。
                    self.pending.remove(&k);
                }
            }
            self.dirty(env, true);
            for node in changed {
                let id = node["id"].as_str().unwrap_or_default().to_owned();
                self.update(env, &id, node);
            }
        } else {
            let keys: BTreeSet<String> = previous.into_iter().chain([key]).collect();
            self.prompts(env, &keys);
        }
        self.report_status(env);
    }

    /// 清除单元格在绘制时登记的内容。
    pub fn discard(&mut self, env: &mut Env, key: &str) {
        self.actions.retain(|_, v| v.1 != key);
        self.menus.remove(key);
        self.tails.remove(key);
        if let Some(mut native) = self.native.remove(key) {
            native.dispose(&mut env.images);
        }
    }

    pub fn structure_changed(&mut self) {
        if let Some((_, _, cell)) = &self.deleted {
            self.submitted.remove(&cell.key);
        }
        self.deleted = None;
        self.confirmation = None;
    }

    pub fn replace(&mut self, env: &mut Env, key: &str) {
        let Some(cell) = self.book().cell(key) else {
            return;
        };
        let index = self.book().index(key).unwrap_or(0);
        if cell.kind == "markdown" {
            let start = self.start;
            if self.show(env, start, false, false, Some(index)).is_err() {
                env.page_too_large();
            }
            return;
        }
        self.discard(env, key);
        let node = self.cell(env, key, index, false);
        self.dirty(env, true);
        let id = node["id"].as_str().unwrap_or_default().to_owned();
        self.update(env, &id, node);
    }

    pub fn name(&self, key: &str, action: &str) -> String {
        format!("{}.{}.{}", self.epoch, key, action)
    }

    fn control(&mut self, key: &str, action: &str) -> String {
        let name = self.name(key, action);
        self.actions
            .insert(name.clone(), (action.to_owned(), key.to_owned()));
        name
    }

    fn options(&self, env: &Env, key: &str, index: usize) -> Vec<&'static str> {
        let mut actions = vec!["menu"];
        let Some(cell) = self.book().cell(key) else {
            return actions;
        };
        if cell.kind == "code" {
            actions.push("next");
            let has_outputs = self.live_has_outputs(key);
            if has_outputs {
                actions.push("copy");
                actions.push(if self.groups.get(key) == Some(&-1) {
                    "load"
                } else {
                    "hide"
                });
            }
            if !self.session.running.contains(key)
                && !self.is_queued(key)
                && (has_outputs || !cell.execution_count.is_null())
            {
                actions.push("clear");
            }
        }
        if self.is_compact(env) {
            actions.extend(["before", "afterMarkdown"]);
            return actions;
        }
        actions.extend(["before", "after", "afterMarkdown"]);
        if index > 0 {
            actions.push("up");
        }
        if index + 1 < self.book().cells.len() {
            actions.push("down");
        }
        actions.push("delete");
        actions
    }

    /// 单元格是否有输出，无论是实时的还是已保存的。
    fn live_has_outputs(&self, key: &str) -> bool {
        match self.session.collector_id(key) {
            Some(id) => !self.session.collectors.is_empty_of_outputs(id),
            None => self.book().cell(key).is_some_and(|c| !c.outputs.is_empty()),
        }
    }

    fn menu(&mut self, env: &Env, key: &str, index: usize) -> Value {
        // 选项不同的菜单使用另一个名称，使旧的序号无法触发其他操作。
        let options = self.options(env, key, index);
        if let Some((node, old)) = self.menus.get(key)
            && *old == options
        {
            return node.clone();
        }
        self.serial += 1;
        let name = self.name(key, &format!("menu{}", self.serial));
        if let Some((old, _)) = self.menus.get(key) {
            let id = old["id"].as_str().unwrap_or_default().to_owned();
            self.actions.shift_remove(&id);
        }
        self.actions
            .insert(name.clone(), ("menu".to_owned(), key.to_owned()));
        let labels: Vec<&str> = options.iter().map(|a| tr(a)).collect();
        let node = json!({"type": "select", "id": name, "options": labels, "value": 0});
        self.menus.insert(key.to_owned(), (node.clone(), options));
        node
    }

    pub fn refresh_menu(&mut self, env: &Env, key: &str) {
        let Some((old, _)) = self.menus.get(key).cloned() else {
            return;
        };
        let index = self.book().index(key).unwrap_or(0);
        let menu = self.menu(env, key, index);
        if old != menu {
            self.dirty(env, true);
            self.update(env, old["id"].as_str().unwrap_or_default(), menu);
        }
    }

    fn cell_button(&mut self, env: &Env, key: &str, action: &str) -> Value {
        let compact = self.is_compact(env);
        let label = if compact && action == "run" {
            tr("runLabel")
        } else {
            tr(action)
        };
        let name = self.control(key, action);
        let mut node = button(&name, label);
        if action == "run" {
            node.set("tooltip", tr("runTip"));
        }
        if compact {
            node.set("icon", icon(action));
            node.set("compact", true);
            if node.get("tooltip").is_none() {
                node.set(
                    "tooltip",
                    if action == "preview" {
                        tr("previewTip")
                    } else {
                        label
                    },
                );
            }
        }
        node
    }

    fn header(&mut self, env: &Env, key: &str, index: usize) -> Value {
        let Some(cell) = self.book().cell(key) else {
            return row(Vec::new());
        };
        let (kind, source) = (cell.kind.clone(), cell.source.clone());
        let mut controls = vec![if kind == "code" {
            self.marker(env, key)
        } else {
            boxed(Vec::new())
        }];
        if kind == "code" {
            controls.push(self.cell_button(env, key, "run"));
        }
        let compact = self.is_compact(env);
        if compact && self.selected.as_deref() != Some(key) {
            // 预览没有编辑器，所以保留一个获取焦点的途径。
            if kind != "code"
                && ((!self.editing.contains(key) && kind == "markdown")
                    || !editable(&kind, &source))
            {
                controls.push(self.cell_button(env, key, "selectCell"));
            }
            return row(controls);
        }
        if kind == "markdown" {
            let action = if self.editing.contains(key) {
                "preview"
            } else {
                "edit"
            };
            controls.push(self.cell_button(env, key, action));
        }
        if compact {
            let last = index + 1 == self.book().cells.len();
            controls.push(
                self.cell_button(env, key, "up")
                    .with("disabled", index == 0),
            );
            controls.push(self.cell_button(env, key, "down").with("disabled", last));
            controls.push(self.cell_button(env, key, "after"));
            controls.push(self.cell_button(env, key, "delete"));
        }
        if let Some(at) = KINDS.iter().position(|k| *k == kind) {
            let options: Vec<&str> = KINDS.iter().map(|k| tr(k)).collect();
            let id = self.control(key, "kind");
            controls.push(json!({"type": "select", "id": id, "options": options, "value": at}));
        }
        controls.push(self.menu(env, key, index));
        row(controls)
    }

    /// 单元格的卡片。
    pub fn cell(&mut self, env: &mut Env, key: &str, index: usize, starting: bool) -> Value {
        let Some(cell) = self.book().cell(key) else {
            return boxed(Vec::new());
        };
        let (kind, source, attachments) = (
            cell.kind.clone(),
            cell.source.clone(),
            cell.attachments.clone(),
        );
        let output = (kind == "code").then(|| {
            if starting {
                boxed(Vec::new()).with("id", self.name(key, "out"))
            } else {
                self.output(env, key)
            }
        });
        let mut children = vec![self.header(env, key, index)];
        if let Some((k, target, token)) = self.confirmation.clone()
            && k == key
        {
            let notice = if target == "code" {
                "loseFiles"
            } else {
                "loseOutput"
            };
            let mut choices =
                vec![text(&trf(notice, &[("kind", tr(&target))])).with("muted", true)];
            for action in ["confirm", "cancel"] {
                let name = self.name(key, &format!("{action}{token}"));
                self.actions
                    .insert(name.clone(), (action.to_owned(), key.to_owned()));
                choices.push(button(&name, tr(action)));
            }
            children.push(row(choices));
        }
        let card_id = self.name(key, "cell");
        let mut card_extra = Map::new();
        if !editable(&kind, &source) {
            children.push(text(tr("sourceLimit")).with("tone", "warning"));
            children.push(text(&clip(&source, 2000)).with("mono", true));
        } else if kind != "markdown" || self.editing.contains(key) {
            let language = if kind == "code" {
                self.language.clone()
            } else {
                kind.clone()
            };
            let id = self.control(key, "src");
            children.push(json!({"type": "code", "editable": true, "id": id,
                "text": editor_source(&source), "language": clip(&language, 32)}));
        } else {
            if env.caps.activate {
                card_extra.insert("activate".to_owned(), json!(true));
                self.actions
                    .insert(card_id.clone(), ("activate".to_owned(), key.to_owned()));
            }
            let preview = self.markdown_preview(env, key, &source, attachments.as_deref());
            children.push(preview.unwrap_or_else(|_| {
                self.reset(env, key);
                text(tr("markdownLimit")).with("muted", true)
            }));
        }
        if let Some(output) = output {
            children.push(output);
        }
        let mut card = boxed(Vec::new());
        card.set("id", card_id);
        if env.caps.cards {
            card.set("style", "card");
            card.set("selected", self.selected.as_deref() == Some(key));
            card.set("gap", 6);
        } else {
            children.push(json!({"type": "separator"}));
        }
        card.set("children", children);
        for (k, v) in card_extra {
            card.set(&k, v);
        }
        card
    }

    fn markdown_preview(
        &mut self,
        env: &mut Env,
        key: &str,
        source: &str,
        attachments: Option<&Map<String, Value>>,
    ) -> Res<Value> {
        self.reset(env, key);
        let mut native = self.native.remove(key).unwrap_or_else(|| Native::new(""));
        let result = (|| {
            let images = &mut env.images;
            let mut store =
                |mime: &str, data: &str| native.image(images, mime, data).map_err(|_| ());
            let md = render_markdown_cell(
                &Value::String(source.to_owned()),
                attachments,
                Some(&mut store),
            )
            .map_err(|_| Limit)?;
            let preview = native.convert(&mut env.images, &Node::Markdown(md), 0)?;
            self.native.insert(key.to_owned(), native.clone());
            self.check_limits(&mut native, std::slice::from_ref(&preview), false)?;
            Ok(preview)
        })();
        self.native.insert(key.to_owned(), native);
        result
    }

    /// 重新开始转换单元格的输出。
    fn reset(&mut self, env: &mut Env, key: &str) -> Native {
        if let Some(mut old) = self.native.remove(key) {
            old.dispose(&mut env.images);
        }
        let native = Native::new(&self.name(key, "out"));
        self.native.insert(key.to_owned(), native.clone());
        native
    }

    fn text_parts(&self, env: &mut Env, native: &mut Native, result: &Text) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        let mut spans: Vec<Span> = Vec::new();
        let mut length = 0usize;
        for span in &result.spans {
            let mut value = span.text.as_str();
            while !value.is_empty() {
                let part = util::head(value, 100_000 - length);
                let count = util::chars(part);
                spans.push(Span {
                    text: part.to_owned(),
                    ..span.clone()
                });
                length += count;
                value = &value[part.len()..];
                if length == 100_000 {
                    let node = Node::Text(Text {
                        spans: std::mem::take(&mut spans),
                        stream: result.stream.clone(),
                    });
                    out.push(native.convert(&mut env.images, &node, 0)?);
                    length = 0;
                }
            }
        }
        if !spans.is_empty() {
            let node = Node::Text(Text {
                spans,
                stream: result.stream.clone(),
            });
            out.push(native.convert(&mut env.images, &node, 0)?);
        }
        Ok(out)
    }

    /// 为编辑器和工具栏留出空间，并检查各批次共用的限额。
    fn check_limits(&self, native: &mut Native, nodes: &[Value], expanded: bool) -> Res<()> {
        native.characters = nodes.iter().map(characters).sum();
        let total = size(&Value::Array(nodes.to_vec()));
        if native.controls > 75 || total > if expanded { 3_000_000 } else { 160_000 } {
            return Err(Limit);
        }
        if !expanded && native.characters > 70_000 {
            return Err(Limit);
        }
        let mut all = (0, 0, 0, 0, 0);
        for n in self.native.values() {
            all.0 += n.characters;
            all.1 += n.cells;
            all.2 += n.blocks + n.count;
            all.3 += n.controls;
            all.4 += n.inputs.len();
        }
        if all.0 > 460_000 || all.1 > 48_000 || all.2 > 3_200 || all.3 > 100 || all.4 > 30 {
            return Err(Limit);
        }
        Ok(())
    }

    /// 截取文本的最后四十行，以带样式的片段形式。输出本身保持完整。
    fn preview(&self, env: &Env, result: &Text, expanded: bool) -> (Text, usize) {
        let value: String = result.spans.iter().map(|s| s.text.as_str()).collect();
        let lines = value.matches('\n').count() + usize::from(!value.ends_with('\n'));
        if env.caps.scroll_outputs && lines <= 2000 {
            let budget = 460_000.min(env.caps.limits.page_text);
            let used: usize = self.native.values().map(|n| n.characters).sum();
            if util::chars(&value) + used <= budget {
                return (result.clone(), 0);
            }
        }
        let hidden = lines.saturating_sub(40);
        if hidden == 0 || expanded {
            return (result.clone(), hidden);
        }
        let keep = 40 + usize::from(value.ends_with('\n'));
        let pieces: Vec<&str> = value.rsplitn(keep + 1, '\n').collect();
        let tail: Vec<&str> = pieces.iter().take(keep).rev().copied().collect();
        let tail = tail.join("\n");
        let mut offset = util::chars(&value) - util::chars(&tail);
        let mut spans = Vec::new();
        for span in &result.spans {
            let length = util::chars(&span.text);
            if offset < length {
                spans.push(Span {
                    text: util::skip(&span.text, offset).to_owned(),
                    ..span.clone()
                });
            }
            offset = offset.saturating_sub(length);
        }
        (
            Text {
                spans,
                stream: result.stream.clone(),
            },
            hidden,
        )
    }

    /// 输出上方的提示和按钮：隐藏的行、被丢弃的输出、其他分组。
    fn output_controls(
        &mut self,
        key: &str,
        hidden: usize,
        start: usize,
        group: i64,
        clipped: bool,
        tall: bool,
    ) -> Vec<Value> {
        let collector = self
            .session
            .collector_id(key)
            .and_then(|id| self.session.collectors.get(id));
        let truncated = collector.map(|c| (c.truncated, c.dropped));
        let expanded = self.expanded.contains(key);
        let mut notice = String::new();
        if !expanded {
            if hidden > 0 {
                notice = trf("hidden", &[("count:,", &thousands(hidden))]);
            } else if clipped {
                notice = tr("liveTail").to_owned();
            }
        }
        let mut controls = Vec::new();
        match truncated {
            Some((true, dropped)) => {
                notice = if dropped > 0 {
                    if notice.is_empty() {
                        trf("dropped", &[("count:,", &thousands(dropped))])
                    } else {
                        trf(
                            "hiddenDropped",
                            &[("notice", &notice), ("count:,", &thousands(dropped))],
                        )
                    }
                } else if notice.is_empty() {
                    tr("truncated").to_owned()
                } else {
                    trf("hiddenLimit", &[("notice", &notice)])
                };
                controls.push(text(&notice).with("tone", "warning"));
            }
            _ => {
                if !notice.is_empty() {
                    controls.push(text(&notice).with("muted", true));
                }
            }
        }
        if group < 0 {
            let name = self.control(key, "load");
            controls.push(button(&name, tr("load")));
            return if controls.len() > 1 {
                vec![row(controls)]
            } else {
                controls
            };
        }
        if hidden > 0 || clipped {
            let action = if expanded { "foldText" } else { "showText" };
            let name = self.control(key, action);
            controls.push(button(&name, tr(action)));
        }
        if hidden > 0 || clipped || start > 0 || group > 0 || tall {
            let name = self.control(key, "hide");
            controls.push(button(&name, tr("hide")));
        }
        if start > 0 {
            let name = self.control(key, "older");
            controls.push(button(&name, tr("older")));
        }
        if group > 0 {
            let name = self.control(key, "newer");
            controls.push(button(&name, tr("newer")));
        }
        if controls.is_empty() {
            Vec::new()
        } else {
            vec![row(controls)]
        }
    }

    /// 运行中流的末尾，整体解析后截取用于显示。
    fn stream_tail(
        &mut self,
        env: &mut Env,
        key: &str,
        item: &Value,
        mut hidden: usize,
        tall: bool,
        start: usize,
    ) -> Value {
        let mut children = Vec::new();
        let mut clipped = false;
        let expanded = self.expanded.contains(key);
        for result in render_output(item, &RenderContext::default()) {
            let Node::Text(result) = result else {
                continue;
            };
            let (result, lines) = self.preview(env, &result, expanded);
            hidden += lines;
            let mut spans: Vec<Span> = Vec::new();
            let mut remaining = 2048usize;
            for span in result.spans.iter().rev() {
                let length = util::chars(&span.text);
                let keep = if spans.len() < 256 {
                    remaining.min(length)
                } else {
                    0
                };
                if keep < length {
                    clipped = true;
                    if !expanded {
                        hidden += util::head(&span.text, length - keep).matches('\n').count();
                    }
                }
                if keep > 0 {
                    spans.push(Span {
                        text: util::tail(&span.text, keep).to_owned(),
                        ..span.clone()
                    });
                    remaining -= keep;
                }
            }
            let shown = if expanded {
                result.clone()
            } else {
                spans.reverse();
                Text {
                    spans,
                    stream: result.stream.clone(),
                }
            };
            let mut native = Native::new(&self.name(key, "tail"));
            match native.convert(&mut env.images, &Node::Text(shown), 0) {
                Ok(node) => children.push(node),
                // 超出控件容量的 span 仍显示其完整文本。
                Err(Limit) => {
                    let plain: String = result.spans.iter().map(|s| s.text.as_str()).collect();
                    children.push(text(&plain).with("mono", true));
                }
            }
        }
        let mut all = self.output_controls(key, hidden, start, 0, clipped, tall);
        all.extend(children);
        boxed(all).with("id", self.name(key, "tail")).with("gap", 0)
    }

    /// 单元格的输出区域。
    pub fn output(&mut self, env: &mut Env, key: &str) -> Value {
        let (mut node, last, lead) = self.output_content(env, key);
        let asking = self.question.as_ref().is_some_and(|q| q.key == key);
        let has_children = node["children"].as_array().is_some_and(|c| !c.is_empty());
        if env.caps.scroll_outputs && has_children {
            node.set("maxHeight", 400);
            if env.caps.anchor_outputs
                && last.as_ref().is_some_and(|l| l["output_type"] == "stream")
            {
                node.set("anchor", "end");
            }
            if env.caps.anchor_outputs || asking {
                // 输入框位于滚动区域下方，提示和折叠按钮位于其上方，跟随末尾时它们仍在视野内。
                let all: Vec<Value> = node["children"].as_array().cloned().unwrap_or_default();
                let head: Vec<Value> = all[..lead.min(all.len())].to_vec();
                let rest: Vec<Value> = all[lead.min(all.len())..].to_vec();
                node.set("children", rest.clone());
                node.set("id", self.name(key, "history"));
                let mut children = head;
                if !rest.is_empty() {
                    children.push(node);
                }
                node = boxed(children).with("id", self.name(key, "out"));
            }
        }
        if asking && let Some(Value::Array(children)) = node.get_mut("children") {
            children.push(self.input_node());
        }
        node
    }

    fn outputs_of(&mut self, key: &str) -> Cow<'_, [Value]> {
        match self.session.collector_id(key) {
            Some(id) => self.session.collectors.display_outputs(id),
            None => Cow::Borrowed(
                self.doc
                    .book
                    .cell(key)
                    .map_or(&[][..], |c| c.outputs.as_slice()),
            ),
        }
    }

    /// 返回节点、窗口末尾的输出，以及输出之前的提示数量。
    fn output_content(&mut self, env: &mut Env, key: &str) -> (Value, Option<Value>, usize) {
        let Some(cell) = self.book().cell(key) else {
            return (boxed(Vec::new()), None, 0);
        };
        let cell_source = cell.source.clone();
        let mut native = self.reset(env, key);
        let collector = self.session.collector_id(key);
        self.tails.remove(key);
        let mut children: Vec<Value> = Vec::new();
        let (count, gsize, last_item) = {
            let outputs = self.outputs_of(key);
            (outputs.len(), group_size(&outputs), outputs.last().cloned())
        };
        if count > 0 && self.submitted.get(key).is_some_and(|s| *s != cell_source) {
            children.push(text(tr("oldOutput")).with("muted", true));
        }
        let streaming = self.session.running.contains(key)
            && last_item
                .as_ref()
                .is_some_and(|l| l["output_type"] == "stream")
            && self.groups.get(key).copied().unwrap_or(0) == 0;
        let name = self.name(key, "out");
        if count == 0 {
            children.extend(self.output_controls(key, 0, 0, 0, false, false));
            let lead = children.len();
            return (boxed(children).with("id", name), None, lead);
        }
        let wanted = self.groups.get(key).copied().unwrap_or(0);
        let group = wanted.min(((count - 1) / gsize) as i64);
        let end = count - (group.max(0) as usize) * gsize;
        let start = end.saturating_sub(gsize);
        let stop = if streaming { end - 1 } else { end };
        let (items, end_item): (Vec<Value>, Option<Value>) = {
            let outputs = self.outputs_of(key);
            (
                outputs[start..stop.max(start)].to_vec(),
                outputs.get(end - 1).cloned(),
            )
        };
        let mut group = group;
        if !self.groups.contains_key(key) && collector.is_none() && items.len() == 1 {
            let first = self.book().cells.get(self.start).map(|c| c.key.clone());
            if first.as_deref() != Some(key) && items.iter().any(heavy) {
                group = -1;
                self.groups.insert(key.to_owned(), -1);
            }
        }
        if group < 0 {
            children.extend(self.output_controls(key, 0, 0, group, false, false));
            let lead = children.len();
            return (boxed(children).with("id", name), last_item, lead);
        }
        let mut nodes: Vec<Value> = Vec::new();
        let mut hidden = 0usize;
        let expanded = self.expanded.contains(key);
        for item in &items {
            let mut part = native.fork();
            let mut pieces: Vec<Value> = Vec::new();
            let mut folded = 0usize;
            let attempt: Res<()> = (|| {
                if !item.is_object() {
                    return Err(Limit);
                }
                let widgets =
                    collector.map(|_| &self.session.widgets as &dyn crate::outputs::WidgetView);
                let ctx = RenderContext {
                    widgets,
                    trusted: collector.is_some(),
                    ..RenderContext::default()
                };
                let results = render_output(item, &ctx);
                if results.is_empty()
                    && item["output_type"] != "stream"
                    && !LOADER_MIMES.iter().any(|m| item["data"].get(*m).is_some())
                {
                    pieces.push(text(tr("unsupported")).with("muted", true));
                }
                for result in results {
                    if let Node::Text(t) = &result {
                        let (t, lines) = self.preview(env, t, expanded);
                        folded += lines;
                        if env.caps.scroll_outputs || (expanded && lines > 0) {
                            pieces.extend(self.text_parts(env, &mut part, &t)?);
                            continue;
                        }
                        pieces.push(part.convert(&mut env.images, &Node::Text(t), 0)?);
                        continue;
                    }
                    pieces.push(part.convert(&mut env.images, &result, 0)?);
                }
                self.native.insert(key.to_owned(), part.clone());
                let mut all = nodes.clone();
                all.extend(pieces.iter().cloned());
                self.check_limits(&mut part, &all, expanded || env.caps.scroll_outputs)?;
                self.native.insert(key.to_owned(), part.clone());
                Ok(())
            })();
            if attempt.is_err() {
                part.dispose(&mut env.images);
                self.native.insert(key.to_owned(), native.clone());
                nodes.push(text(tr("broken")).with("muted", true));
                continue;
            }
            part.keys.extend(native.keys.clone());
            native = part;
            nodes.extend(pieces);
            hidden += folded;
        }
        self.native.insert(key.to_owned(), native);
        let images = nodes
            .iter()
            .filter(|n| matches!(n["type"].as_str(), Some("image" | "svg")))
            .count();
        let tall = nodes.len() + usize::from(streaming) >= 3 || images > 1;
        if streaming {
            if let Some(item) = &last_item {
                let tail = self.stream_tail(env, key, item, hidden, tall, start);
                nodes.push(tail);
            }
            if let Some(id) = collector {
                let layout = self.session.collectors.get(id).map_or(0, |c| c.layout);
                self.tails
                    .insert(key.to_owned(), ((id, count, start, layout), hidden, tall));
            }
        } else {
            children.extend(self.output_controls(key, hidden, start, group, false, tall));
        }
        let lead = children.len();
        children.extend(nodes);
        (boxed(children).with("id", name), end_item, lead)
    }

    /// 重绘单元格的输出区域。
    pub fn refresh(&mut self, env: &mut Env, keys: &BTreeSet<String>) {
        let wanted: Vec<String> = self
            .visible
            .iter()
            .filter(|k| keys.contains(*k))
            .cloned()
            .collect();
        for key in wanted {
            if self.book().cell(&key).is_none_or(|c| c.kind != "code") {
                continue;
            }
            let collector = self.session.collector_id(&key);
            if let (Some(id), Some((sig, hidden, tall))) =
                (collector, self.tails.get(&key).cloned())
                && self.session.running.contains(&key)
                && self.groups.get(&key).copied().unwrap_or(0) == 0
                && self.native.get(&key).is_some_and(|n| n.events.is_empty())
            {
                let (count, last, start) = {
                    let outputs = self.session.collectors.display_outputs(id);
                    (
                        outputs.len(),
                        outputs.last().cloned(),
                        outputs.len().saturating_sub(group_size(&outputs)),
                    )
                };
                let layout = self.session.collectors.get(id).map_or(0, |c| c.layout);
                if sig == (id, count, start, layout)
                    && let Some(item) = last
                {
                    let tail = self.stream_tail(env, &key, &item, hidden, tall, start);
                    let id = tail["id"].as_str().unwrap_or_default().to_owned();
                    self.update(env, &id, tail);
                    continue;
                }
            }
            let previous = self.native.get(&key).cloned();
            let node = self.output(env, &key);
            let fields: usize = self.native.values().map(|n| n.inputs.len()).sum::<usize>()
                + usize::from(self.question.is_some());
            if self.input_count(env, fields, self.editors) > env.caps.limits.inputs {
                let index = self.book().index(&key);
                let start = self.start;
                if self.show(env, start, false, false, index).is_err() {
                    env.page_too_large();
                }
                return;
            }
            self.refresh_menu(env, &key);
            self.prompts(env, &BTreeSet::from([key.clone()]));
            let id = node["id"].as_str().unwrap_or_default().to_owned();
            self.update(env, &id, node);
            if let Some(previous) = previous
                && let Some(now) = self.native.get(&key)
            {
                for (name, value) in &now.inputs {
                    if previous.inputs.get(name).is_some_and(|old| old != value) {
                        self.send(env, "winc/setInput", json!({"id": name, "value": value}));
                    }
                }
            }
        }
    }
}
