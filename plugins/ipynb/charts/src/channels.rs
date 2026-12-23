//! 解析 Vega-Lite 编码、分箱和聚合。

use crate::Translate;
use crate::plotly_values::{Obj, num_of};
use crate::py::*;
use crate::scales::{format_date, format_value, parse_date};
use crate::shapes::Val;
use serde_json::Value;
use std::collections::HashSet;
use std::rc::Rc;

pub(crate) const COMPOSITE: [&str; 9] = [
    "layer",
    "concat",
    "hconcat",
    "vconcat",
    "facet",
    "repeat",
    "spec",
    "selection",
    "projection",
];
pub(crate) const CHANNELS: [&str; 12] = [
    "x", "y", "color", "fill", "stroke", "theta", "tooltip", "size", "xOffset", "yOffset",
    "detail", "opacity",
];
pub(crate) const MARKS: [&str; 8] = [
    "point", "circle", "square", "line", "area", "bar", "rect", "arc",
];
pub(crate) const AGGREGATES: [&str; 8] = [
    "count", "sum", "mean", "average", "median", "min", "max", "distinct",
];
pub(crate) const SCALE_TYPES: [&str; 7] =
    ["linear", "log", "time", "utc", "band", "point", "ordinal"];
const TYPES: [&str; 4] = ["quantitative", "nominal", "ordinal", "temporal"];

/// 条件不成立时视为不支持。
pub(crate) fn check(cond: bool) -> Option<()> {
    cond.then_some(())
}

pub(crate) fn size_of(value: Option<&Value>, default: u32) -> u32 {
    crate::plotly_values::size_of(value, default)
}

pub(crate) fn title_text(value: Option<&Value>) -> String {
    let value = match value {
        Some(Value::Object(o)) => o.get("text"),
        v => v,
    };
    match value {
        Some(Value::Array(a)) => a.iter().map(str_of).collect::<Vec<_>>().join(" "),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// 解析字段路径。`.` 和 `[...]` 表示嵌套访问，`\.` 表示字段名中的点。
pub(crate) fn path_of(field: &str) -> Vec<String> {
    let chars: Vec<char> = field.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && i + 1 < chars.len() {
            cur.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if ch == '.' {
            out.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        if ch == '['
            && let Some(off) = chars[i..].iter().position(|c| *c == ']')
        {
            let j = i + off;
            if j > i {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                let inner: String = chars[i + 1..j].iter().collect();
                out.push(strip(&inner).trim_matches(['\'', '"']).to_string());
                i = j + 1;
                if i < chars.len() && chars[i] == '.' {
                    i += 1;
                }
                continue;
            }
        }
        cur.push(ch);
        i += 1;
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

static NULL: Value = Value::Null;

/// 按路径取值，缺失时为空值。
pub(crate) fn lookup<'a>(datum: &'a Value, path: &[String]) -> &'a Value {
    let mut cur = datum;
    for key in path {
        match cur {
            Value::Object(o) => cur = o.get(key).unwrap_or(&NULL),
            Value::Array(a)
                if key
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit())
                    && !key.trim_start_matches('-').is_empty() =>
            {
                let Some(k) = parse_int(key) else {
                    bail();
                    return &NULL;
                };
                let len = a.len() as i64;
                cur = if -len <= k && k < len {
                    &a[if k < 0 {
                        (len + k) as usize
                    } else {
                        k as usize
                    }]
                } else {
                    &NULL
                };
            }
            _ => return &NULL,
        }
    }
    cur
}

pub(crate) fn label_of(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        Value::Number(n) => format_value(n.as_f64().unwrap_or(f64::NAN)),
        v => str_of(v),
    }
}

/// 轴线的设置，`Hidden` 为显式的空值。
pub(crate) enum AxisSpec {
    Hidden,
    Dict(Obj),
    Other,
}

/// 一个编码通道的字段定义。
pub(crate) struct Enc {
    pub channel: String,
    pub raw: Obj,
    pub constant: Option<Value>,
    pub field: Option<String>,
    pub path: Vec<String>,
    pub aggregate: Option<String>,
    pub bin: Option<Obj>,
    pub kind: String,
    pub scale: Obj,
    pub axis: AxisSpec,
    pub legend_shown: bool,
    pub sort: Value,
    pub has_stack: bool,
    pub stack: Value,
    pub title: String,
}

impl Enc {
    pub(crate) fn new(channel: &str, d: &Value, tr: &Translate) -> Option<Enc> {
        let d = d.as_object()?;
        for key in ["condition", "datum", "timeUnit", "impute", "bandPosition"] {
            check(!truthy(d.get(key)))?;
        }
        let mut e = Enc {
            channel: channel.to_string(),
            raw: d.clone(),
            constant: None,
            field: None,
            path: Vec::new(),
            aggregate: None,
            bin: None,
            kind: "nominal".into(),
            scale: Obj::new(),
            axis: AxisSpec::Dict(Obj::new()),
            legend_shown: true,
            sort: Value::Null,
            has_stack: false,
            stack: Value::Null,
            title: String::new(),
        };
        let field = d.get("field").filter(|v| !v.is_null());
        let aggregate = d.get("aggregate").filter(|v| !v.is_null());
        if d.contains_key("value") && field.is_none() && aggregate.is_none() {
            e.constant = d.get("value").filter(|v| !v.is_null()).cloned();
            return Some(e);
        }
        let field = match field {
            None => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => return None,
        };
        let aggregate = match aggregate {
            None => None,
            Some(Value::String(s)) if AGGREGATES.contains(&s.as_str()) => Some(s.clone()),
            _ => return None,
        };
        check(field.is_some() || aggregate.as_deref() == Some("count"))?;
        e.path = field.as_deref().map(path_of).unwrap_or_default();
        e.field = field;
        e.aggregate = aggregate;
        match d.get("bin") {
            Some(Value::Bool(true)) => e.bin = Some(Obj::new()),
            Some(Value::Object(o)) => {
                check(
                    o.keys()
                        .all(|k| matches!(k.as_str(), "maxbins" | "step" | "nice")),
                )?;
                e.bin = Some(o.clone());
            }
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            Some(Value::Number(n)) if n.as_f64() == Some(0.0) => {}
            _ => return None,
        }
        let mut kind = match d.get("type").filter(|v| !v.is_null()) {
            None => if e.aggregate.is_some() || e.bin.is_some() {
                "quantitative"
            } else {
                "nominal"
            }
            .to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => return None,
        };
        check(TYPES.contains(&kind.as_str()))?;
        if e.bin.is_some() {
            check(kind == "quantitative" && matches!(channel, "x" | "y") && e.aggregate.is_none())?;
        }
        if matches!(e.aggregate.as_deref(), Some("count" | "distinct")) {
            kind = "quantitative".into();
        }
        e.kind = kind;
        e.scale = obj_or_empty_strict(d.get("scale"))?.clone();
        e.axis = match d.get("axis") {
            None => AxisSpec::Dict(Obj::new()),
            Some(Value::Null) => AxisSpec::Hidden,
            Some(Value::Object(o)) => AxisSpec::Dict(o.clone()),
            Some(_) => AxisSpec::Other,
        };
        e.legend_shown = !matches!(d.get("legend"), Some(Value::Null));
        e.sort = d
            .get("sort")
            .cloned()
            .unwrap_or_else(|| Value::String("ascending".into()));
        e.has_stack = d.contains_key("stack");
        e.stack = d.get("stack").cloned().unwrap_or(Value::Null);
        e.title = e.title_of(d, tr);
        Some(e)
    }

    /// 取对象，空值或假值为空对象，其他非对象值视为不支持。
    fn title_of(&self, d: &Obj, tr: &Translate) -> String {
        if let AxisSpec::Dict(a) = &self.axis
            && let Some(t) = a.get("title")
        {
            return title_text(Some(t));
        }
        if let Some(t) = d.get("title") {
            return title_text(Some(t));
        }
        let name = self.field.as_deref().unwrap_or("").replace('\\', "");
        if self.aggregate.as_deref() == Some("count") {
            return if name.is_empty() {
                tr("records", &[])
            } else {
                tr("count", &[("field", &name)])
            };
        }
        let mut name = name;
        if self.bin.is_some() {
            name = tr("binned", &[("field", &name)]);
        }
        if let Some(agg) = self.aggregate.as_deref().filter(|a| !a.is_empty()) {
            return tr(agg, &[("field", &name)]);
        }
        name
    }

    pub(crate) fn is_const(&self) -> bool {
        self.constant.is_some()
    }

    pub(crate) fn discrete(&self) -> bool {
        self.kind == "nominal" || self.kind == "ordinal"
    }

    /// 把数据中的值转为图表使用的值。时间无法解析时视为不支持。
    pub(crate) fn convert(&self, raw: &Value) -> Option<Val> {
        match self.kind.as_str() {
            "quantitative" => Some(num_of(raw).map_or(Val::None, Val::Num)),
            "temporal" => match raw {
                Value::Null => Some(Val::None),
                Value::String(s) => Some(Val::Num(parse_date(s)?)),
                v => Some(Val::Num(num_of(v)?)),
            },
            _ => Some(Val::Str(Rc::from(label_of(raw)))),
        }
    }

    pub(crate) fn text(&self, v: &Val) -> String {
        match v {
            Val::None => "null".into(),
            Val::Range(a, b) => format!("[{}, {})", format_value(*a), format_value(*b)),
            Val::Num(x) => {
                if self.kind == "temporal" {
                    format_date(*x)
                } else {
                    format_value(*x)
                }
            }
            Val::Str(s) => s.to_string(),
        }
    }
}

/// 取对象，缺失或为假值时为空对象，真值但不是对象时不支持。
fn obj_or_empty_strict(v: Option<&Value>) -> Option<&Obj> {
    obj_or_empty(v)
}

/// 按 Vega 的分箱算法计算起点、宽度和箱数。
pub(crate) fn bin_params(values: &[f64], opts: &Obj) -> Option<(f64, f64, i64)> {
    let mut lo = values
        .iter()
        .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m });
    let mut hi = values
        .iter()
        .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m });
    let maxbins = match opts.get("maxbins") {
        None => 10.0,
        v => finite(v)?,
    };
    check(maxbins >= 1.0)?;
    let step = match opts.get("step").filter(|v| !v.is_null()) {
        Some(s) => {
            let s = finite(Some(s))?;
            check(s > 0.0)?;
            s
        }
        None => {
            let diff = hi - lo;
            let span = if diff != 0.0 {
                diff
            } else if lo.abs() != 0.0 {
                lo.abs()
            } else {
                1.0
            };
            let logb = 10f64.ln();
            let level = (maxbins.ln() / logb).ceil();
            let mut step = 10f64.powf((span.ln() / logb).round_ties_even() - level);
            let mut guard = 0;
            while (span / step).ceil() > maxbins {
                step *= 10.0;
                guard += 1;
                if guard > 2000 || !step.is_finite() {
                    bail();
                    return None;
                }
            }
            for div in [5.0, 2.0] {
                let v = step / div;
                if span / v <= maxbins {
                    step = v;
                }
            }
            step
        }
    };
    if !matches!(opts.get("nice"), Some(Value::Bool(false))) {
        let v = step.ln();
        let precision = if v >= 0.0 {
            0.0
        } else {
            (-v / 10f64.ln()).trunc() + 1.0
        };
        let eps = 10f64.powf(-precision - 1.0);
        let b = (lo / step + eps).floor() * step;
        lo = if lo < b { b - step } else { b };
        hi = (hi / step).ceil() * step;
    }
    let c = ((hi - lo) / step).round_ties_even();
    if !c.is_finite() {
        bail();
        return None;
    }
    let count = (c as i64).max(1);
    check(count <= 5000)?;
    Some((lo, step, count))
}

pub(crate) fn bin_of(v: f64, start: f64, step: f64, count: i64) -> (f64, f64) {
    let stop = start + step * count as f64;
    let v = py_max(start, py_min(v, stop - step));
    let k = (1e-14 + (v - start) / step).floor();
    if !k.is_finite() {
        bail();
        return (0.0, 0.0);
    }
    let lo = start + k * step;
    (round_sig(lo, 12), round_sig(lo + step, 12))
}

/// 聚合时的单个取值。
pub(crate) enum AggVal {
    One,
    Raw(Value),
    Num(Option<f64>),
}

pub(crate) fn aggregate(op: &str, values: &[AggVal]) -> Option<f64> {
    if op == "count" {
        return Some(values.len() as f64);
    }
    if op == "distinct" {
        let set: HashSet<String> = values
            .iter()
            .map(|v| match v {
                AggVal::One => "1".to_string(),
                AggVal::Raw(v) => repr_of(v),
                AggVal::Num(None) => "None".to_string(),
                AggVal::Num(Some(x)) => float_repr(*x),
            })
            .collect();
        return Some(set.len() as f64);
    }
    let mut nums: Vec<f64> = values
        .iter()
        .filter_map(|v| match v {
            AggVal::One => Some(1.0),
            AggVal::Num(x) => *x,
            AggVal::Raw(v) => as_num(v),
        })
        .collect();
    if op == "sum" {
        return Some(py_sum(&nums));
    }
    if nums.is_empty() {
        return None;
    }
    match op {
        "mean" | "average" => Some(py_sum(&nums) / nums.len() as f64),
        "min" => Some(
            nums.iter()
                .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m }),
        ),
        "max" => Some(
            nums.iter()
                .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m }),
        ),
        _ => {
            nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mid = nums.len() / 2;
            Some(if nums.len() % 2 == 1 {
                nums[mid]
            } else {
                (nums[mid - 1] + nums[mid]) / 2.0
            })
        }
    }
}

pub(crate) fn label_str(v: &Value) -> Rc<str> {
    Rc::from(label_of(v))
}
