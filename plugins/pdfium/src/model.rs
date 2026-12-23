//! Failure kinds, annotation records and the bounded, branching edit history.

use serde_json::{Map, Number, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use winc_plugin::{Fault, RpcError};

/// Why an operation stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Limit,
    Style,
    Font,
    Glyph,
    Overflow,
    Invalid,
    Failed,
    Missing,
    Cancelled,
    Stale,
    Readonly,
    Busy,
    Method,
}

pub type Res<T> = Result<T, Failure>;

/// Locking that survives a panic of another holder. Every request catches its own panic.
pub trait Held<T> {
    fn held(&self) -> MutexGuard<'_, T>;
}

impl<T> Held<T> for Mutex<T> {
    fn held(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Failure {
    /// The status a worker reports for failures that keep their meaning across processes.
    pub fn status(self) -> &'static [u8] {
        match self {
            Self::Limit => b"limit",
            Self::Style => b"style",
            Self::Font => b"font",
            Self::Glyph => b"glyph",
            Self::Overflow => b"overflow",
            _ => b"failed",
        }
    }

    pub fn from_status(status: &[u8]) -> Option<Self> {
        [
            Self::Limit,
            Self::Style,
            Self::Font,
            Self::Glyph,
            Self::Overflow,
        ]
        .into_iter()
        .find(|f| f.status() == status)
    }

    /// The error reply. A failed save reports the save message.
    pub fn rpc(self, saving: bool) -> RpcError {
        match self {
            Self::Limit => Fault::Limit.into(),
            Self::Cancelled => Fault::Cancelled.into(),
            Self::Readonly => Fault::Readonly.into(),
            Self::Busy => Fault::Busy.into(),
            Self::Stale => Fault::Stale.into(),
            Self::Method => Fault::Method.into(),
            Self::Invalid => Fault::Invalid.into(),
            Self::Style => RpcError::new(-32602, "style"),
            Self::Glyph => RpcError::new(-32602, "glyph"),
            Self::Overflow => RpcError::new(-32602, "overflow"),
            Self::Font => RpcError::new(-32007, "font"),
            Self::Missing => RpcError::new(-32007, "missing"),
            Self::Failed if saving => RpcError::new(-32007, "save"),
            Self::Failed => Fault::Failed.into(),
        }
    }
}

impl From<RpcError> for Failure {
    fn from(error: RpcError) -> Self {
        match error.code() {
            c if c == Fault::Cancelled.code() => Self::Cancelled,
            c if c == Fault::Limit.code() => Self::Limit,
            c if c == Fault::Target.code() || c == Fault::Invalid.code() => Self::Invalid,
            _ => Self::Failed,
        }
    }
}

pub fn require(condition: bool) -> Res<()> {
    condition.then_some(()).ok_or(Failure::Invalid)
}

pub fn bound(condition: bool) -> Res<()> {
    condition.then_some(()).ok_or(Failure::Limit)
}

pub fn current(condition: bool) -> Res<()> {
    condition.then_some(()).ok_or(Failure::Stale)
}

/// A non-negative integer that a JSON number carries exactly.
pub fn integer(value: &Value) -> Res<u64> {
    value
        .as_u64()
        .filter(|n| *n <= winc_plugin::MAX_SAFE_INTEGER)
        .ok_or(Failure::Invalid)
}

/// A finite JSON number within `low..=high`.
pub fn number(value: &Value, low: f64, high: f64) -> Res<f64> {
    let n = value
        .as_f64()
        .filter(|_| value.is_number())
        .ok_or(Failure::Invalid)?;
    require(n.is_finite() && low <= n && n <= high)?;
    Ok(n)
}

/// A JSON string.
pub fn text(value: &Value) -> Res<&str> {
    value.as_str().ok_or(Failure::Invalid)
}

/// A JSON array.
pub fn list(value: &Value) -> Res<&Vec<Value>> {
    value.as_array().ok_or(Failure::Invalid)
}

/// Equality in which an integer equals the float of the same value.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, y))
        }
        _ => a == b,
    }
}

/// The sum with integer arithmetic for two integers and float arithmetic otherwise.
pub fn plus(a: &Value, b: &Value) -> Value {
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64())
        && let Some(sum) = x.checked_add(y)
    {
        return Value::from(sum);
    }
    let sum = a.as_f64().unwrap_or(0.0) + b.as_f64().unwrap_or(0.0);
    Number::from_f64(sum).map_or(Value::Null, Value::Number)
}

/// A float as the shortest text that reads back as the same value. Values from `1e-4` up to
/// below `1e16` are positional with at least one fractional digit, others use an exponent with
/// a sign and at least two digits.
fn float(x: f64, out: &mut String) {
    if x == 0.0 {
        out.push_str(if x.is_sign_negative() { "-0.0" } else { "0.0" });
        return;
    }
    let scientific = format!("{:e}", x.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let count = digits.len() as i32;
    if x < 0.0 {
        out.push('-');
    }
    if (-4..16).contains(&exponent) {
        if exponent < 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
            out.push_str(&digits);
        } else if count <= exponent + 1 {
            out.push_str(&digits);
            out.extend(std::iter::repeat_n('0', (exponent + 1 - count) as usize));
            out.push_str(".0");
        } else {
            let split = (exponent + 1) as usize;
            out.push_str(&digits[..split]);
            out.push('.');
            out.push_str(&digits[split..]);
        }
    } else {
        out.push_str(&digits[..1]);
        if count > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push_str(&format!(
            "e{}{:02}",
            if exponent < 0 { '-' } else { '+' },
            exponent.abs()
        ));
    }
}

fn write(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) if n.is_f64() => float(n.as_f64().unwrap_or(0.0), out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push(':');
                write(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Compact JSON that keeps integers and floats apart and does not escape non-ASCII text.
/// The text is the input of the annotation fingerprint, so it must be the same on every platform.
pub fn encode(value: &Value) -> String {
    let mut out = String::new();
    write(value, &mut out);
    out
}

/// One annotation: `[uid, tool, colour, alpha, weight, shape, caption]`.
#[derive(Clone, Debug)]
pub struct Mark {
    pub uid: String,
    pub tool: String,
    pub colour: String,
    pub alpha: Value,
    pub weight: Value,
    pub shape: Value,
    pub caption: String,
}

impl PartialEq for Mark {
    fn eq(&self, other: &Self) -> bool {
        self.uid == other.uid
            && self.tool == other.tool
            && self.colour == other.colour
            && same(&self.alpha, &other.alpha)
            && same(&self.weight, &other.weight)
            && same(&self.shape, &other.shape)
            && self.caption == other.caption
    }
}

fn hex(text: &str, prefix: u8, digits: usize, upper: bool) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == digits + 1
        && bytes[0] == prefix
        && bytes[1..].iter().all(|b| {
            b.is_ascii_digit() || (b'a'..=b'f').contains(b) || (upper && (b'A'..=b'F').contains(b))
        })
}

/// Whether the caption has no control characters except line breaks.
fn plain(caption: &str) -> bool {
    caption
        .chars()
        .all(|c| c == '\r' || c == '\n' || c.general_category() != GeneralCategory::Control)
}

impl Mark {
    pub fn from_fields(fields: &[Value]) -> Res<Self> {
        let [uid, tool, colour, alpha, weight, shape, caption] = fields else {
            return Err(Failure::Invalid);
        };
        Ok(Self {
            uid: text(uid)?.to_owned(),
            tool: text(tool)?.to_owned(),
            colour: text(colour)?.to_owned(),
            alpha: alpha.clone(),
            weight: weight.clone(),
            shape: shape.clone(),
            caption: text(caption)?.to_owned(),
        })
    }

    pub fn from_value(value: &Value) -> Res<Self> {
        Self::from_fields(list(value)?)
    }

    pub fn to_value(&self) -> Value {
        Value::Array(vec![
            self.uid.clone().into(),
            self.tool.clone().into(),
            self.colour.clone().into(),
            self.alpha.clone(),
            self.weight.clone(),
            self.shape.clone(),
            self.caption.clone().into(),
        ])
    }

    pub fn is_text(&self) -> bool {
        self.tool == "text"
    }

    pub fn alpha_f(&self) -> f64 {
        self.alpha.as_f64().unwrap_or(0.0)
    }

    pub fn weight_f(&self) -> f64 {
        self.weight.as_f64().unwrap_or(0.0)
    }

    /// The rectangle `[x, y, width, height]` of a text, rectangle or ellipse mark.
    pub fn rect(&self) -> Res<[f64; 4]> {
        let items = list(&self.shape)?;
        let [x, y, w, h] = items.as_slice() else {
            return Err(Failure::Invalid);
        };
        let n = |v: &Value| v.as_f64().ok_or(Failure::Invalid);
        Ok([n(x)?, n(y)?, n(w)?, n(h)?])
    }

    /// The points `[x, y]` of a stroke or line, with the pressure of a stroke point.
    pub fn points(&self) -> Res<Vec<(f64, f64, Option<f64>)>> {
        list(&self.shape)?
            .iter()
            .map(|p| {
                let p = list(p)?;
                let n = |v: &Value| v.as_f64().ok_or(Failure::Invalid);
                Ok((
                    n(p.first().ok_or(Failure::Invalid)?)?,
                    n(p.get(1).ok_or(Failure::Invalid)?)?,
                    p.get(2).and_then(Value::as_f64),
                ))
            })
            .collect()
    }

    /// Validates the record against the page size `[width, height]`.
    pub fn check(&self, size: [f64; 2], samples: usize, letters: usize) -> Res<()> {
        let [width, height] = size;
        require(hex(&self.uid, b'a', 32, false))?;
        require(hex(&self.colour, b'#', 6, true))?;
        number(&self.alpha, 0.0, 1.0)?;
        let shape = list(&self.shape)?;
        if self.is_text() {
            number(&self.weight, 4.0, 512.0)?;
            bound(self.caption.chars().count() <= letters)?;
            if self.caption.trim().is_empty() || !plain(&self.caption) {
                return Err(Failure::Style);
            }
        } else {
            number(&self.weight, 0.25, 200.0)?;
            require(self.caption.is_empty())?;
        }
        if matches!(self.tool.as_str(), "rectangle" | "ellipse" | "text") {
            let [x, y, w, h] = shape.as_slice() else {
                return Err(Failure::Invalid);
            };
            let x = number(x, 0.0, width)?;
            let y = number(y, 0.0, height)?;
            number(w, 0.001, width - x + 1e-6)?;
            number(h, 0.001, height - y + 1e-6)?;
        } else {
            let stroke = matches!(self.tool.as_str(), "pen" | "highlighter");
            if stroke {
                bound(shape.len() <= samples)?;
                require(!shape.is_empty())?;
            } else {
                require(matches!(self.tool.as_str(), "line" | "arrow") && shape.len() == 2)?;
                require(!same(&shape[0], &shape[1]))?;
            }
            for point in shape {
                let point = list(point)?;
                require(point.len() == if stroke { 3 } else { 2 })?;
                number(&point[0], 0.0, width)?;
                number(&point[1], 0.0, height)?;
                if stroke && !point[2].is_null() {
                    number(&point[2], 0.0, 1.0)?;
                }
            }
        }
        Ok(())
    }

    /// The mark shifted by `dx` and `dy`.
    pub fn moved(&self, dx: &Value, dy: &Value) -> Res<Self> {
        let shape = if matches!(self.tool.as_str(), "rectangle" | "ellipse" | "text") {
            let items = list(&self.shape)?;
            let [x, y, w, h] = items.as_slice() else {
                return Err(Failure::Invalid);
            };
            Value::Array(vec![plus(x, dx), plus(y, dy), w.clone(), h.clone()])
        } else {
            let mut points = Vec::new();
            for point in list(&self.shape)? {
                let point = list(point)?;
                require(point.len() >= 2)?;
                let mut moved = vec![plus(&point[0], dx), plus(&point[1], dy)];
                moved.extend(point[2..].iter().cloned());
                points.push(Value::Array(moved));
            }
            Value::Array(points)
        };
        Ok(Self {
            shape,
            ..self.clone()
        })
    }

    /// The reply form of the record.
    pub fn wire(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), self.uid.clone().into());
        obj.insert("kind".into(), self.tool.clone().into());
        obj.insert("color".into(), self.colour.clone().into());
        obj.insert("opacity".into(), self.alpha.clone());
        if self.is_text() {
            obj.insert("rect".into(), self.shape.clone());
            obj.insert("text".into(), self.caption.clone().into());
            obj.insert("fontSize".into(), self.weight.clone());
        } else {
            obj.insert("width".into(), self.weight.clone());
            match self.tool.as_str() {
                "pen" | "highlighter" => {
                    obj.insert("points".into(), self.shape.clone());
                }
                "line" | "arrow" => {
                    let ends = self.shape.as_array().cloned().unwrap_or_default();
                    obj.insert("from".into(), ends.first().cloned().unwrap_or(Value::Null));
                    obj.insert("to".into(), ends.get(1).cloned().unwrap_or(Value::Null));
                }
                _ => {
                    obj.insert("rect".into(), self.shape.clone());
                }
            }
        }
        Value::Object(obj)
    }
}

/// The JSON array of records.
pub fn marks_value(items: &[Mark]) -> Value {
    Value::Array(items.iter().map(Mark::to_value).collect())
}

pub fn marks_size(items: &[Mark]) -> usize {
    encode(&marks_value(items)).len()
}

struct Entry {
    index: usize,
    previous: i64,
    before: Vec<Mark>,
    current: i64,
    after: Vec<Mark>,
    delta: i64,
    size: i64,
}

/// Each position has a permanent identity even after a redo branch is discarded.
pub struct History {
    pub pages: BTreeMap<usize, Vec<Mark>>,
    pub version: i64,
    pub position: i64,
    pub saved: i64,
    past: VecDeque<Entry>,
    future: Vec<Entry>,
    pub cost: i64,
    pub log_size: i64,
}

impl History {
    pub fn new(pages: BTreeMap<usize, Vec<Mark>>, version: i64) -> Res<Self> {
        let cost = pages
            .values()
            .map(|items| marks_size(items) as i64 - 2)
            .sum();
        bound(cost <= 4 << 20)?;
        Ok(Self {
            pages,
            version,
            position: version,
            saved: version,
            past: VecDeque::new(),
            future: Vec::new(),
            cost,
            log_size: 0,
        })
    }

    pub fn dirty(&self) -> bool {
        self.saved != self.position
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn commit(&mut self, index: usize, items: Vec<Mark>, budget: i64) -> Res<usize> {
        let before = self.pages.get(&index).cloned().unwrap_or_default();
        require(before != items)?;
        let old = marks_size(&before) as i64;
        let new = marks_size(&items) as i64;
        let cost = self.cost - old + new;
        bound(cost <= 4 << 20 && old + new <= (8 << 20).min(budget - cost))?;
        self.log_size -= self.future.iter().map(|e| e.size).sum::<i64>();
        self.future.clear();
        self.past.push_back(Entry {
            index,
            previous: self.position,
            before,
            current: self.version + 1,
            after: items.clone(),
            delta: new - old,
            size: old + new,
        });
        self.log_size += old + new;
        while self.past.len() > 128 || self.log_size > (8 << 20).min(budget - cost) {
            match self.past.pop_front() {
                Some(entry) => self.log_size -= entry.size,
                None => break,
            }
        }
        self.cost = cost;
        self.pages.insert(index, items);
        self.version += 1;
        self.position = self.version;
        Ok(index)
    }

    pub fn step(&mut self, redo: bool) -> Res<usize> {
        let entry = if redo {
            self.future.pop()
        } else {
            self.past.pop_back()
        }
        .ok_or(Failure::Invalid)?;
        let (index, position, items, delta) = if redo {
            (entry.index, entry.current, entry.after.clone(), entry.delta)
        } else {
            (
                entry.index,
                entry.previous,
                entry.before.clone(),
                -entry.delta,
            )
        };
        if redo {
            self.past.push_back(entry);
        } else {
            self.future.push(entry);
        }
        self.position = position;
        self.pages.insert(index, items);
        self.cost += delta;
        self.version += 1;
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mark(uid: char, shape: Value) -> Mark {
        Mark {
            uid: format!("a{}", uid.to_string().repeat(32)),
            tool: "rectangle".into(),
            colour: "#2563eb".into(),
            alpha: json!(1),
            weight: json!(2),
            shape,
            caption: String::new(),
        }
    }

    #[test]
    fn floats_print_like_python() {
        let cases = [
            (1.0, "1.0"),
            (0.5, "0.5"),
            (20.0, "20.0"),
            (-0.25, "-0.25"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.2345678901234568e17, "1.2345678901234568e+17"),
            (123456.789, "123456.789"),
            (5e-324, "5e-324"),
            (1e100, "1e+100"),
        ];
        for (x, text) in cases {
            assert_eq!(encode(&json!(x)), text);
        }
        assert_eq!(
            encode(&json!([1, 1.0, "é\n", null, true])),
            "[1,1.0,\"é\\n\",null,true]"
        );
    }

    #[test]
    fn marks_compare_numbers_and_reject_bad_records() {
        let a = mark('1', json!([10, 20, 30.0, 40]));
        let b = mark('1', json!([10.0, 20, 30, 40.0]));
        assert_eq!(a, b);
        assert!(a.check([100.0, 100.0], 4096, 10000).is_ok());
        let wide = mark('1', json!([10, 20, 91, 40]));
        assert_eq!(
            wide.check([100.0, 100.0], 4096, 10000),
            Err(Failure::Invalid)
        );
        let mut text = mark('2', json!([0, 0, 10, 10]));
        text.tool = "text".into();
        text.weight = json!(12);
        text.caption = "a\u{7}".into();
        assert_eq!(text.check([100.0, 100.0], 4096, 10000), Err(Failure::Style));
        text.caption = " \n".into();
        assert_eq!(text.check([100.0, 100.0], 4096, 10000), Err(Failure::Style));
        text.caption = "ab\ncd".into();
        assert!(text.check([100.0, 100.0], 4096, 10000).is_ok());
        assert_eq!(text.check([100.0, 100.0], 4096, 4), Err(Failure::Limit));
    }

    #[test]
    fn history_branches_and_undoes() {
        let mut history = History::new(BTreeMap::new(), 0).unwrap();
        let one = vec![mark('1', json!([1, 1, 5, 5]))];
        let two = vec![one[0].clone(), mark('2', json!([2, 2, 5, 5]))];
        history.commit(0, one.clone(), 32 << 20).unwrap();
        history.commit(0, two.clone(), 32 << 20).unwrap();
        assert_eq!(
            history.commit(0, two.clone(), 32 << 20),
            Err(Failure::Invalid)
        );
        assert!(history.dirty() && history.can_undo() && !history.can_redo());
        history.step(false).unwrap();
        assert_eq!(history.pages[&0], one);
        assert_eq!(
            (history.version, history.position, history.dirty()),
            (3, 1, true)
        );
        history.step(false).unwrap();
        assert!(history.pages[&0].is_empty() && !history.dirty() && history.can_redo());
        history.step(true).unwrap();
        history.commit(0, two.clone(), 32 << 20).unwrap();
        assert!(!history.can_redo());
        assert_eq!(history.step(true), Err(Failure::Invalid));
    }
}
