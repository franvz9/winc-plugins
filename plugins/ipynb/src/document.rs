//! 记录原始文件中每个 JSON 字段的位置。保存时由原文件的字节范围和变化过的字段拼成。

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::cell::{Cell, NotebookError, split};
use crate::model::Notebook;
use crate::pyjson;

/// 文件不是 notebook 的原因。
#[derive(Debug)]
pub enum OpenError {
    /// 不是 UTF-8 文本。
    Encoding,
    /// JSON 结构无效。
    InvalidJson,
    /// JSON 不是受支持的 notebook。
    Notebook(NotebookError),
}

impl From<NotebookError> for OpenError {
    fn from(e: NotebookError) -> Self {
        Self::Notebook(e)
    }
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// 对象及其字段在文件中的位置。
#[derive(Clone, Debug, Default)]
struct Record {
    start: usize,
    end: usize,
    fields: Vec<(String, (usize, usize))>,
}

impl Record {
    fn field(&self, name: &str) -> Option<(usize, usize)> {
        self.fields.iter().find(|(n, _)| n == name).map(|(_, r)| *r)
    }
}

/// 对象的字段、根对象的单元格以及该对象的记录。
type Parsed = (Map<String, Value>, Vec<Value>, Record);

/// 打开顶层对象、cells 数组和每个单元格的直接字段，其他值交给 JSON 解码器。
struct Reader<'a> {
    text: &'a [u8],
    pos: usize,
    records: Vec<Record>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a [u8]) -> Self {
        let pos = if text.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        Self {
            text,
            pos,
            records: Vec::new(),
        }
    }

    fn skip(&mut self) {
        while self.text.get(self.pos).is_some_and(|b| is_space(*b)) {
            self.pos += 1;
        }
    }

    fn take(&mut self, token: u8) -> bool {
        self.skip();
        if self.text.get(self.pos) == Some(&token) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn require(&mut self, token: u8) -> Result<(), OpenError> {
        if self.take(token) {
            Ok(())
        } else {
            Err(OpenError::InvalidJson)
        }
    }

    fn decode(&mut self) -> Result<Value, OpenError> {
        let mut values =
            serde_json::Deserializer::from_slice(&self.text[self.pos..]).into_iter::<Value>();
        let value = values
            .next()
            .ok_or(OpenError::InvalidJson)?
            .map_err(|_| OpenError::InvalidJson)?;
        self.pos += values.byte_offset();
        Ok(value)
    }

    /// 读取一个对象。指定 `root` 时逐个单元格读取 `cells` 字段。返回字段、根对象的单元格和该对象的
    /// 记录。
    fn object(&mut self, root: bool) -> Result<Parsed, OpenError> {
        self.require(b'{')?;
        let mut record = Record {
            start: self.pos - 1,
            ..Record::default()
        };
        let mut data = Map::new();
        let mut cells = Vec::new();
        if !self.take(b'}') {
            loop {
                self.skip();
                let Value::String(name) = self.decode()? else {
                    return Err(OpenError::InvalidJson);
                };
                if data.contains_key(&name) {
                    return Err(OpenError::InvalidJson);
                }
                self.require(b':')?;
                self.skip();
                let start = self.pos;
                if root && name == "cells" {
                    self.require(b'[')?;
                    if !self.take(b']') {
                        loop {
                            // 打开时只记录单元格的字节范围，单元格内的字段在它变化时再定位。
                            self.skip();
                            let left = self.pos;
                            let Value::Object(cell) = self.decode()? else {
                                return Err(OpenError::InvalidJson);
                            };
                            cells.push(Value::Object(cell));
                            self.records.push(Record {
                                start: left,
                                end: self.pos,
                                fields: Vec::new(),
                            });
                            if self.take(b']') {
                                break;
                            }
                            self.require(b',')?;
                        }
                    }
                    data.insert(name.clone(), Value::Null);
                } else {
                    let value = self.decode()?;
                    data.insert(name.clone(), value);
                }
                record.fields.push((name, (start, self.pos)));
                if self.take(b'}') {
                    break;
                }
                self.require(b',')?;
            }
        }
        record.end = self.pos;
        Ok((data, cells, record))
    }
}

/// 已保存文件的一段。
#[derive(Clone, Debug)]
enum Part {
    /// 原文件的一个范围。
    Original(Range<usize>),
    Encoded(Vec<u8>),
}

/// 已保存文件的字节：原文件中未改动的范围和编码后的改动。发送快照期间可以继续编辑。
#[derive(Clone, Debug)]
pub struct Snapshot {
    raw: Rc<Vec<u8>>,
    parts: Vec<Part>,
    pub revision: u64,
}

/// 快照传输进行到哪里。
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    part: usize,
    offset: usize,
}

impl Snapshot {
    fn bytes<'a>(&'a self, part: &'a Part) -> &'a [u8] {
        match part {
            Part::Original(range) => &self.raw[range.clone()],
            Part::Encoded(bytes) => bytes,
        }
    }

    pub fn size(&self) -> usize {
        self.parts.iter().map(|p| self.bytes(p).len()).sum()
    }

    /// 接下来的 `limit` 字节，到末尾时可能更少。全部取完后返回 `None`。
    pub fn next_chunk(&self, cursor: &mut Cursor, limit: usize) -> Option<Vec<u8>> {
        let mut out: Vec<u8> = Vec::new();
        while out.len() < limit && cursor.part < self.parts.len() {
            let bytes = self.bytes(&self.parts[cursor.part]);
            let take = (limit - out.len()).min(bytes.len() - cursor.offset);
            out.extend_from_slice(&bytes[cursor.offset..cursor.offset + take]);
            cursor.offset += take;
            if cursor.offset == bytes.len() {
                cursor.part += 1;
                cursor.offset = 0;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// 整个文件。
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.size());
        for part in &self.parts {
            out.extend_from_slice(self.bytes(part));
        }
        out
    }
}

/// 单元格在文件中的原样。
struct Original {
    rec: Record,
    kind: String,
    source: String,
    outputs: Rc<Vec<Value>>,
    count: Value,
    attachments: Option<Rc<Map<String, Value>>>,
}

pub struct Document {
    pub book: Notebook,
    pub raw: Rc<Vec<u8>>,
    pub saved: Snapshot,
    left: usize,
    right: usize,
    originals: HashMap<String, Original>,
    order: Vec<String>,
    gap: Vec<u8>,
    output_cache: HashMap<String, (Rc<Vec<Value>>, Vec<u8>)>,
}

impl Document {
    pub fn new(raw: Vec<u8>) -> Result<Self, OpenError> {
        let text = std::str::from_utf8(&raw).map_err(|_| OpenError::Encoding)?;
        let mut reader = Reader::new(&raw);
        let (data, cells, root) = reader.object(true)?;
        reader.skip();
        if reader.pos != raw.len() {
            return Err(OpenError::InvalidJson);
        }
        let sample: String = text.chars().take(8192).collect();
        let mut book = Notebook::from_data(data, cells, sample.trim_start_matches('\u{feff}'))?;
        book.history_limit = Some(1);
        let records = reader.records;
        let originals: HashMap<String, Original> = book
            .cells
            .iter()
            .zip(records.iter())
            .map(|(c, rec)| {
                (
                    c.key.clone(),
                    Original {
                        rec: rec.clone(),
                        kind: c.kind.clone(),
                        source: c.source.clone(),
                        outputs: c.outputs.clone(),
                        count: c.execution_count.clone(),
                        attachments: c.attachments.clone(),
                    },
                )
            })
            .collect();
        let order = book.keys().map(str::to_owned).collect();
        let (mut left, mut right) = root.field("cells").unwrap_or((0, 0));
        let mut gap = Vec::new();
        if let (Some(first), Some(last)) = (records.first(), records.last()) {
            left = first.start;
            right = last.end;
            if records.len() > 1 {
                gap = raw[first.end..records[1].start].to_vec();
            }
        } else {
            left += 1;
            right = right.saturating_sub(1);
        }
        let raw = Rc::new(raw);
        let saved = Snapshot {
            raw: raw.clone(),
            parts: vec![Part::Original(0..raw.len())],
            revision: 0,
        };
        Ok(Self {
            book,
            raw,
            saved,
            left,
            right,
            originals,
            order,
            gap,
            output_cache: HashMap::new(),
        })
    }

    /// 按现在保存会得到的样子截取文件。发送期间可以继续编辑。
    pub fn snapshot(&mut self) -> Result<Snapshot, OpenError> {
        let revision = self.book.freeze();
        let Self {
            book,
            raw,
            left,
            right,
            originals,
            order,
            gap,
            output_cache,
            ..
        } = self;
        output_cache.retain(|k, v| book.cell(k).is_some_and(|c| Rc::ptr_eq(&v.0, &c.outputs)));
        let mut parts: Vec<Part> = Vec::new();
        let mut cursor = 0;
        let same_order = book.cells.len() == order.len()
            && book
                .cells
                .iter()
                .zip(order.iter())
                .all(|(c, k)| c.key == *k);
        if same_order {
            for cell in &book.cells {
                for (start, end, value) in changes(book, raw, originals, output_cache, cell)? {
                    parts.push(Part::Original(cursor..start));
                    parts.push(Part::Encoded(value));
                    cursor = end;
                }
            }
        } else {
            let fmt = &book.fmt;
            let gap = if gap.is_empty() {
                let mut gap = fmt.style.item_sep.clone();
                if let Some(indent) = &fmt.style.indent {
                    gap.push_str(&fmt.newline);
                    gap.push_str(&indent.repeat(2));
                }
                gap.into_bytes()
            } else {
                gap.clone()
            };
            parts.push(Part::Original(0..*left));
            for (index, cell) in book.cells.iter().enumerate() {
                if index > 0 {
                    parts.push(Part::Encoded(gap.clone()));
                }
                let Some(original) = originals.get(&cell.key) else {
                    let json = Value::Object(book.cell_json(cell));
                    parts.push(Part::Encoded(encode(book, &json, 2)));
                    continue;
                };
                let (rec_start, rec_end) = (original.rec.start, original.rec.end);
                let mut at = rec_start;
                for (start, end, value) in changes(book, raw, originals, output_cache, cell)? {
                    parts.push(Part::Original(at..start));
                    parts.push(Part::Encoded(value));
                    at = end;
                }
                parts.push(Part::Original(at..rec_end));
            }
            cursor = *right;
        }
        parts.push(Part::Original(cursor..raw.len()));
        parts.retain(|p| !matches!(p, Part::Original(r) if r.is_empty()));
        Ok(Snapshot {
            raw: raw.clone(),
            parts,
            revision,
        })
    }
}

fn encode(book: &Notebook, value: &Value, depth: usize) -> Vec<u8> {
    let fmt = &book.fmt;
    let style = pyjson::Style {
        sort_keys: false,
        ..fmt.style.clone()
    };
    let mut text = pyjson::dumps(value, &style);
    if let Some(indent) = &fmt.style.indent {
        text = text.replace('\n', &format!("{}{}", fmt.newline, indent.repeat(depth)));
    }
    text.into_bytes()
}

type Edit = (usize, usize, Vec<u8>);

/// 把单元格从原始字节变到当前状态的编辑：原文件的一个范围和替换它的字节。
fn changes(
    book: &Notebook,
    raw: &[u8],
    originals: &mut HashMap<String, Original>,
    cache: &mut HashMap<String, (Rc<Vec<Value>>, Vec<u8>)>,
    cell: &Cell,
) -> Result<Vec<Edit>, OpenError> {
    let Some(original) = originals.get(&cell.key) else {
        return Ok(Vec::new());
    };
    if cell.kind == original.kind
        && original.source == cell.source
        && Rc::ptr_eq(&cell.outputs, &original.outputs)
        && original.count == cell.execution_count
        && same_attachments(&cell.attachments, &original.attachments)
    {
        return Ok(Vec::new());
    }
    if original.rec.fields.is_empty() {
        let (start, end) = (original.rec.start, original.rec.end);
        let mut reader = Reader::new(&raw[start..end]);
        let (_, _, local) = reader.object(false)?;
        let fields = local
            .fields
            .into_iter()
            .map(|(name, (s, e))| (name, (start + s, start + e)))
            .collect();
        if let Some(original) = originals.get_mut(&cell.key) {
            original.rec.fields = fields;
        }
    }
    let original = &originals[&cell.key];
    let rec = &original.rec;
    let attachments_same = same_attachments(&cell.attachments, &original.attachments);
    if cell.kind != original.kind
        || !attachments_same
        || rec.field("source").is_none()
        || (original.kind == "code"
            && (rec.field("outputs").is_none() || rec.field("execution_count").is_none()))
    {
        let outputs_same = Rc::ptr_eq(&cell.outputs, &original.outputs);
        if cell.kind != original.kind
            || original.source != cell.source
            || !outputs_same
            || !attachments_same
        {
            let json = Value::Object(book.cell_json(cell));
            return Ok(vec![(rec.start, rec.end, encode(book, &json, 2))]);
        }
        return Ok(Vec::new());
    }
    let mut found: Vec<(&str, Vec<u8>)> = Vec::new();
    if cell.source != original.source {
        let value = split(
            &Value::String(cell.source.clone()),
            cell.source_raw.as_ref(),
            true,
        );
        found.push(("source", encode(book, &value, 3)));
    }
    if !Rc::ptr_eq(&cell.outputs, &original.outputs) && *cell.outputs != *original.outputs {
        let cached = cache
            .get(&cell.key)
            .filter(|(outputs, _)| Rc::ptr_eq(outputs, &cell.outputs))
            .map(|(_, bytes)| bytes.clone());
        let encoded = match cached {
            Some(bytes) => bytes,
            None => {
                let bytes = encode(book, &book.outputs_json(cell), 3);
                cache.insert(cell.key.clone(), (cell.outputs.clone(), bytes.clone()));
                bytes
            }
        };
        found.push(("outputs", encoded));
    }
    if original.count != cell.execution_count {
        found.push(("execution_count", encode(book, &cell.execution_count, 3)));
    }
    let mut edits: Vec<Edit> = found
        .into_iter()
        .filter_map(|(name, bytes)| rec.field(name).map(|(s, e)| (s, e, bytes)))
        .collect();
    edits.sort_by_key(|(s, e, _)| (*s, *e));
    Ok(edits)
}

fn same_attachments(
    a: &Option<Rc<Map<String, Value>>>,
    b: &Option<Rc<Map<String, Value>>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}
