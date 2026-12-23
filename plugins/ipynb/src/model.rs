//! 读取、写入和编辑 notebook，单元格编辑可撤销。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::cell::{
    Cell, Format, Forms, KINDS, NotebookError, detect_format, keys_sorted, read_cell, read_output,
    split, write_output,
};
use crate::util;

fn is_valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 随单元格类型或输出而变化的字段。
#[derive(Clone, Debug)]
pub struct State {
    kind: String,
    outputs: Rc<Vec<Value>>,
    execution_count: Value,
    attachments: Option<Rc<Map<String, Value>>>,
    output_raw: Rc<Vec<Forms>>,
}

fn snapshot(cell: &Cell) -> State {
    State {
        kind: cell.kind.clone(),
        outputs: cell.outputs.clone(),
        execution_count: cell.execution_count.clone(),
        attachments: cell.attachments.clone(),
        output_raw: cell.output_raw.clone(),
    }
}

fn restore(cell: &mut Cell, state: &State) {
    cell.kind.clone_from(&state.kind);
    cell.outputs = state.outputs.clone();
    cell.execution_count = state.execution_count.clone();
    cell.attachments = state.attachments.clone();
    cell.output_raw = state.output_raw.clone();
}

enum Op {
    /// `cell` 为 `None` 时，单元格在列表中。
    Insert {
        index: usize,
        cell: Option<Cell>,
        key: String,
    },
    Delete {
        index: usize,
        cell: Option<Cell>,
        key: String,
    },
    Move {
        from: usize,
        to: usize,
    },
    SetSource {
        key: String,
        old: String,
        new: String,
    },
    SetKind {
        key: String,
        kind: String,
        before: State,
    },
    SetOutputs {
        key: String,
        before: State,
        after: State,
    },
    ClearOutputs {
        before: Vec<(String, State)>,
    },
}

/// 撤销栈的一步。`rev` 是这一步之后的文档修订号。`merge` 指明其 source 编辑会合并进这一步的单元格。
struct Step {
    op: Op,
    rev: u64,
    merge: Option<String>,
}

fn check_kind(kind: &str) -> Result<(), String> {
    if KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(format!("unknown cell kind {kind:?}"))
    }
}

/// 一个 nbformat 4 的 notebook。
///
/// 只有通过它的方法做出的编辑才会进入撤销栈并改变 `dirty`。直接修改 `metadata` 或单元格字段会在保存
/// 时写出，但不会被记录。参数 `key` 都是 `Cell::key`。
pub struct Notebook {
    pub cells: Vec<Cell>,
    pub metadata: Map<String, Value>,
    pub nbformat: i64,
    pub nbformat_minor: i64,
    pub(crate) raw: Map<String, Value>,
    pub fmt: Format,
    undo_stack: Vec<Step>,
    redo_stack: Vec<Step>,
    next_rev: u64,
    saved_rev: u64,
    issued: HashSet<String>,
    pub history_limit: Option<usize>,
    base_rev: u64,
    lookup: HashMap<String, usize>,
}

impl Default for Notebook {
    /// 没有单元格的 notebook，版本为 nbformat 4.5。
    fn default() -> Self {
        Self {
            cells: Vec::new(),
            metadata: Map::new(),
            nbformat: 4,
            nbformat_minor: 5,
            raw: Map::new(),
            fmt: Format::default(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            next_rev: 1,
            saved_rev: 0,
            issued: HashSet::new(),
            history_limit: None,
            base_rev: 0,
            lookup: HashMap::new(),
        }
    }
}

impl Notebook {
    /// 用解析出的顶层字段和单元格创建 notebook。`sample` 是文件文本的开头，用来判断文件的排版。
    pub fn from_data(
        mut data: Map<String, Value>,
        cells: Vec<Value>,
        sample: &str,
    ) -> Result<Self, NotebookError> {
        let error = |text: &str| NotebookError(text.to_owned());
        let major = match data.get("nbformat") {
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64().unwrap_or(i64::MAX),
            _ => return Err(error("notebook has no nbformat version")),
        };
        if major < 4 {
            return Err(NotebookError(format!(
                "nbformat {major} notebooks are not supported, convert the file to nbformat 4"
            )));
        }
        if major > 4 {
            return Err(NotebookError(format!(
                "nbformat {major} notebooks are not supported"
            )));
        }
        let minor = match data.get("nbformat_minor") {
            None => 0,
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.as_i64().unwrap_or(i64::MAX),
            Some(_) => return Err(error("notebook has an invalid nbformat_minor")),
        };
        let metadata = match data.get_mut("metadata").map(Value::take) {
            None => Map::new(),
            Some(Value::Object(m)) => m,
            Some(_) => return Err(error("notebook has invalid metadata")),
        };
        let mut nb = Self {
            fmt: detect_format(sample, keys_sorted(&data, &cells)),
            metadata,
            nbformat: major,
            nbformat_minor: minor,
            ..Self::default()
        };
        for (position, raw) in cells.into_iter().enumerate() {
            nb.cells.push(read_cell(raw, position)?);
        }
        data.insert("metadata".to_owned(), Value::Null);
        nb.raw = data;
        nb.assign_keys();
        Ok(nb)
    }

    /// 从 JSON 文本读取 notebook。
    #[cfg(test)]
    pub fn loads(text: &str) -> Result<Self, NotebookError> {
        let value: Value = serde_json::from_str(text).map_err(|e| {
            NotebookError(format!(
                "invalid JSON at line {} column {}: {e}",
                e.line(),
                e.column()
            ))
        })?;
        let Value::Object(mut data) = value else {
            return Err(NotebookError("notebook JSON must be an object".to_owned()));
        };
        let cells = match data.get_mut("cells").map(Value::take) {
            Some(Value::Array(cells)) => cells,
            _ => return Err(NotebookError("notebook has no cells list".to_owned())),
        };
        let sample: String = text.chars().take(8192).collect();
        Self::from_data(data, cells, sample.trim_start_matches('\u{feff}'))
    }

    /// 以原文件的排版得到 notebook 的文本。
    #[cfg(test)]
    pub fn dumps(&self) -> String {
        let mut top = self.raw.clone();
        top.insert(
            "cells".to_owned(),
            Value::Array(
                self.cells
                    .iter()
                    .map(|c| Value::Object(self.cell_json(c)))
                    .collect(),
            ),
        );
        top.insert("metadata".to_owned(), Value::Object(self.metadata.clone()));
        top.insert("nbformat".to_owned(), Value::from(self.nbformat));
        top.insert(
            "nbformat_minor".to_owned(),
            Value::from(self.nbformat_minor),
        );
        let mut text = crate::pyjson::dumps(&Value::Object(top), &self.fmt.style);
        if self.fmt.newline != "\n" {
            text = text.replace('\n', &self.fmt.newline);
        }
        format!("{}{text}{}", self.fmt.head, self.fmt.tail)
    }

    /// 把状态标记为已保存，格式需要 id 时先给每个单元格写入其 key 对应的 id。
    #[cfg(test)]
    pub fn finish_save(&mut self) {
        if self.ids_required() {
            for cell in &mut self.cells {
                cell.id = Some(cell.key.clone());
            }
        }
        self.saved_rev = self.rev();
    }

    /// 内核语言：`language_info.name`，没有则取 `kernelspec.language`。
    pub fn language(&self) -> Option<String> {
        let name = |outer: &str, inner: &str| {
            self.metadata
                .get(outer)
                .and_then(|v| v.get(inner))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        name("language_info", "name").or_else(|| name("kernelspec", "language"))
    }

    /// `kernelspec.name`。
    pub fn kernel_name(&self) -> Option<String> {
        self.metadata
            .get("kernelspec")
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// 状态是否与上次读取或保存时不同。
    pub fn dirty(&self) -> bool {
        self.rev() != self.saved_rev
    }

    pub fn cell(&self, key: &str) -> Option<&Cell> {
        self.lookup.get(key).map(|i| &self.cells[*i])
    }

    pub fn cell_mut(&mut self, key: &str) -> Option<&mut Cell> {
        let index = *self.lookup.get(key)?;
        Some(&mut self.cells[index])
    }

    pub fn index(&self, key: &str) -> Option<usize> {
        self.lookup.get(key).copied()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.lookup.contains_key(key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.cells.iter().map(|c| c.key.as_str())
    }

    fn reindex(&mut self) {
        self.lookup = self
            .cells
            .iter()
            .enumerate()
            .map(|(i, c)| (c.key.clone(), i))
            .collect();
    }

    // 编辑

    /// 在 `index` 处插入新单元格并返回它的 key。nbformat 4.5 及以后的 notebook 会给它 id。
    pub fn insert_cell(
        &mut self,
        index: usize,
        kind: &str,
        source: &str,
    ) -> Result<String, String> {
        check_kind(kind)?;
        if index > self.cells.len() {
            return Err(format!("cell index {index} out of range"));
        }
        let key = self.new_key();
        let id = self.ids_required().then(|| key.clone());
        let cell = Cell::new(id, kind, source, &key);
        self.restore_cell(index, cell)?;
        Ok(key)
    }

    /// 插入带自身 key 的单元格，保留其原有字段和输出的形式。
    pub fn restore_cell(&mut self, index: usize, cell: Cell) -> Result<(), String> {
        if self.lookup.contains_key(&cell.key) || index > self.cells.len() {
            return Err(cell.key);
        }
        let key = cell.key.clone();
        self.apply(
            Op::Insert {
                index,
                cell: Some(cell),
                key,
            },
            None,
        );
        Ok(())
    }

    /// 删除单元格并返回它的副本。
    pub fn delete_cell(&mut self, key: &str) -> Option<Cell> {
        let index = self.index(key)?;
        let copy = self.cells[index].clone();
        self.apply(
            Op::Delete {
                index,
                cell: None,
                key: key.to_owned(),
            },
            None,
        );
        Some(copy)
    }

    /// 移动单元格，使它最终位于 `index`。
    pub fn move_cell(&mut self, key: &str, index: usize) -> Result<(), String> {
        let from = self
            .index(key)
            .ok_or_else(|| format!("no cell with id {key:?}"))?;
        if index >= self.cells.len() {
            return Err(format!("cell index {index} out of range"));
        }
        if from != index {
            self.apply(Op::Move { from, to: index }, None);
        }
        Ok(())
    }

    /// 替换单元格的 source。对同一个单元格连续的编辑合并成一个撤销步骤，但不会并入已保存状态的那一
    /// 步。
    pub fn set_source(&mut self, key: &str, text: &str) {
        let Some(current) = self.cell(key).map(|c| c.source.clone()) else {
            return;
        };
        if current == text {
            return;
        }
        let saved = self.saved_rev;
        let history_one = self.history_limit == Some(1) && self.base_rev == saved;
        if self.redo_stack.is_empty()
            && let Some(top) = self.undo_stack.last()
            && top.merge.as_deref() == Some(key)
            && top.rev != saved
            && let Op::SetSource { old, .. } = &top.op
        {
            if history_one && text == old {
                self.undo();
                return;
            }
            if let Some(Step {
                op: Op::SetSource { new, .. },
                ..
            }) = self.undo_stack.last_mut()
            {
                *new = text.to_owned();
            }
            if let Some(cell) = self.cell_mut(key) {
                cell.source = text.to_owned();
            }
            return;
        }
        let op = Op::SetSource {
            key: key.to_owned(),
            old: current,
            new: text.to_owned(),
        };
        self.apply(op, Some(key.to_owned()));
    }

    /// 修改单元格的类型。输出和执行计数被清除，变成代码的单元格会失去附件，因为代码单元格不能有附
    /// 件。
    pub fn set_kind(&mut self, key: &str, kind: &str) -> Result<(), String> {
        check_kind(kind)?;
        let Some(cell) = self.cell(key) else {
            return Ok(());
        };
        if cell.kind == kind {
            return Ok(());
        }
        let before = snapshot(cell);
        self.apply(
            Op::SetKind {
                key: key.to_owned(),
                kind: kind.to_owned(),
                before,
            },
            None,
        );
        Ok(())
    }

    /// 替换代码单元格的输出和执行计数。输出的文本是字符串或字符串列表，按 nbformat 的规则写出：
    /// `text`、`text/*`、`application/javascript` 和 `image/svg+xml` 写成行列表，其他类型写成字符
    /// 串。
    pub fn set_outputs(
        &mut self,
        key: &str,
        outputs: &[Value],
        execution_count: Value,
    ) -> Result<(), String> {
        let cell = self
            .cell(key)
            .ok_or_else(|| format!("no cell with id {key:?}"))?;
        if cell.kind != "code" {
            return Err(format!("cell {key:?} is not a code cell"));
        }
        let before = snapshot(cell);
        let pairs: Vec<(Value, Forms)> = outputs.iter().cloned().map(read_output).collect();
        // 以字符串传入的文本没有记录的形式，由写出时拆成行。
        let raw: Vec<Forms> = pairs
            .iter()
            .map(|(_, forms)| {
                forms
                    .iter()
                    .filter(|(_, v)| v.is_array())
                    .cloned()
                    .collect()
            })
            .collect();
        let after = State {
            kind: before.kind.clone(),
            outputs: Rc::new(pairs.into_iter().map(|(o, _)| o).collect()),
            execution_count,
            attachments: before.attachments.clone(),
            output_raw: Rc::new(raw),
        };
        self.apply(
            Op::SetOutputs {
                key: key.to_owned(),
                before,
                after,
            },
            None,
        );
        Ok(())
    }

    /// 清除单元格或所有代码单元格的输出和执行计数。
    pub fn clear_outputs(&mut self, key: Option<&str>) {
        let targets: Vec<&Cell> = match key {
            Some(key) => self.cell(key).into_iter().collect(),
            None => self.cells.iter().collect(),
        };
        let before: Vec<(String, State)> = targets
            .into_iter()
            .filter(|c| c.kind == "code" && (!c.outputs.is_empty() || !c.execution_count.is_null()))
            .map(|c| (c.key.clone(), snapshot(c)))
            .collect();
        if !before.is_empty() {
            self.apply(Op::ClearOutputs { before }, None);
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(mut step) = self.undo_stack.pop() else {
            return false;
        };
        self.revert(&mut step.op);
        self.redo_stack.push(step);
        true
    }

    #[cfg(test)]
    pub fn redo(&mut self) -> bool {
        let Some(mut step) = self.redo_stack.pop() else {
            return false;
        };
        self.perform(&mut step.op);
        self.undo_stack.push(step);
        true
    }

    // 内部实现

    pub fn ids_required(&self) -> bool {
        self.nbformat > 4 || self.nbformat_minor >= 5
    }

    pub fn rev(&self) -> u64 {
        self.undo_stack.last().map_or(self.base_rev, |s| s.rev)
    }

    /// 封存到目前为止的改动，使保存期间的输入开启新的一步。
    pub fn freeze(&mut self) -> u64 {
        if let Some(top) = self.undo_stack.last_mut() {
            top.merge = None;
        }
        self.rev()
    }

    pub fn mark_saved(&mut self, revision: u64) {
        self.saved_rev = revision;
    }

    fn apply(&mut self, mut op: Op, merge: Option<String>) {
        self.perform(&mut op);
        self.undo_stack.push(Step {
            op,
            rev: self.next_rev,
            merge,
        });
        self.next_rev += 1;
        self.redo_stack.clear();
        if let Some(limit) = self.history_limit
            && self.undo_stack.len() > limit
        {
            self.base_rev = self.undo_stack.remove(0).rev;
        }
    }

    fn perform(&mut self, op: &mut Op) {
        match op {
            Op::Insert { index, cell, .. } => {
                if let Some(cell) = cell.take() {
                    self.cells.insert(*index, cell);
                }
            }
            Op::Delete { cell, key, .. } => {
                if let Some(at) = self.index(key) {
                    *cell = Some(self.cells.remove(at));
                }
            }
            Op::Move { from, to } => {
                let cell = self.cells.remove(*from);
                self.cells.insert(*to, cell);
            }
            Op::SetSource { key, new, .. } => {
                if let Some(cell) = self.cell_mut(key) {
                    cell.source.clone_from(new);
                }
            }
            Op::SetKind { key, kind, .. } => {
                if let Some(cell) = self.cell_mut(key) {
                    cell.kind.clone_from(kind);
                    cell.outputs = Rc::new(Vec::new());
                    cell.execution_count = Value::Null;
                    cell.output_raw = Rc::new(Vec::new());
                    if kind == "code" {
                        cell.attachments = None;
                    }
                }
            }
            Op::SetOutputs { key, after, .. } => {
                if let Some(cell) = self.cell_mut(key) {
                    cell.outputs = after.outputs.clone();
                    cell.output_raw = after.output_raw.clone();
                    cell.execution_count = after.execution_count.clone();
                }
            }
            Op::ClearOutputs { before } => {
                let keys: Vec<String> = before.iter().map(|(k, _)| k.clone()).collect();
                for key in keys {
                    if let Some(cell) = self.cell_mut(&key) {
                        cell.outputs = Rc::new(Vec::new());
                        cell.output_raw = Rc::new(Vec::new());
                        cell.execution_count = Value::Null;
                    }
                }
            }
        }
        self.reindex();
    }

    fn revert(&mut self, op: &mut Op) {
        match op {
            Op::Insert { cell, key, .. } => {
                if let Some(at) = self.index(key) {
                    *cell = Some(self.cells.remove(at));
                }
            }
            Op::Delete { index, cell, .. } => {
                if let Some(cell) = cell.take() {
                    self.cells.insert(*index, cell);
                }
            }
            Op::Move { from, to } => {
                let cell = self.cells.remove(*to);
                self.cells.insert(*from, cell);
            }
            Op::SetSource { key, old, .. } => {
                if let Some(cell) = self.cell_mut(key) {
                    cell.source.clone_from(old);
                }
            }
            Op::SetKind { key, before, .. } | Op::SetOutputs { key, before, .. } => {
                if let Some(cell) = self.cell_mut(key) {
                    restore(cell, before);
                }
            }
            Op::ClearOutputs { before } => {
                for (key, state) in before.iter() {
                    if let Some(index) = self.index(key) {
                        restore(&mut self.cells[index], state);
                    }
                }
            }
        }
        self.reindex();
    }

    fn new_key(&mut self) -> String {
        loop {
            let key = util::random_hex(8);
            if self.issued.insert(key.clone()) {
                return key;
            }
        }
    }

    /// 第一次见到的有效 id 成为 key，其他单元格得到新 key。
    fn assign_keys(&mut self) {
        let mut claimed: HashSet<String> = HashSet::new();
        for cell in &mut self.cells {
            if let Some(id) = &cell.id
                && is_valid_id(id)
                && claimed.insert(id.clone())
            {
                cell.key.clone_from(id);
            }
        }
        self.issued = claimed;
        for i in 0..self.cells.len() {
            if self.cells[i].key.is_empty() {
                self.cells[i].key = self.new_key();
            }
        }
        self.reindex();
    }

    /// 单元格的 JSON 对象。键保持文件中的顺序，新键按字母顺序排在后面。
    pub fn cell_json(&self, cell: &Cell) -> Map<String, Value> {
        let mut fields: Vec<(String, Value)> =
            vec![("cell_type".to_owned(), Value::String(cell.kind.clone()))];
        if self.ids_required() {
            fields.push(("id".to_owned(), Value::String(cell.key.clone())));
        } else if let Some(id) = &cell.id {
            fields.push(("id".to_owned(), Value::String(id.clone())));
        }
        fields.push(("metadata".to_owned(), Value::Object(cell.metadata.clone())));
        fields.push((
            "source".to_owned(),
            split(
                &Value::String(cell.source.clone()),
                cell.source_raw.as_ref(),
                true,
            ),
        ));
        if cell.kind == "code" {
            let outputs: Vec<Value> = cell
                .outputs
                .iter()
                .enumerate()
                .map(|(i, out)| write_output(out, cell.output_raw.get(i).unwrap_or(&Vec::new())))
                .collect();
            fields.push(("outputs".to_owned(), Value::Array(outputs)));
            fields.push(("execution_count".to_owned(), cell.execution_count.clone()));
        }
        if let Some(attachments) = &cell.attachments {
            fields.push((
                "attachments".to_owned(),
                Value::Object((**attachments).clone()),
            ));
        }
        let mut out = Map::new();
        for key in &cell.keys {
            if let Some(at) = fields.iter().position(|(k, _)| k == key) {
                let (k, v) = fields.remove(at);
                out.insert(k, v);
            } else if let Some(value) = cell.extra.get(key) {
                out.insert(key.clone(), value.clone());
            }
        }
        for (key, value) in &cell.extra {
            if !out.contains_key(key) && !fields.iter().any(|(k, _)| k == key) {
                out.insert(key.clone(), value.clone());
            }
        }
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in fields {
            out.insert(key, value);
        }
        out
    }
}

impl Notebook {
    /// 单元格的 `outputs` 字段，按文件的写法。
    pub fn outputs_json(&self, cell: &Cell) -> Value {
        let empty = Vec::new();
        Value::Array(
            cell.outputs
                .iter()
                .enumerate()
                .map(|(i, out)| write_output(out, cell.output_raw.get(i).unwrap_or(&empty)))
                .collect(),
        )
    }
}
