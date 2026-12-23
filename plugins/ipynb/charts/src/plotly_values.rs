//! 转换 Plotly 数组、颜色和悬停提示。

use crate::Translate;
use crate::py::*;
use crate::scales::{format_date, format_value, parse_date, to_datetime};
use crate::shapes::{ColorBar, LegendItem, Tip, Val};
use crate::svg::{
    ColorScale, PLOTLY_COLORWAY, named_scale, named_scale_value, parse_color_value, stops_scale,
};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::Hash;
use std::rc::Rc;

pub(crate) const MAX_CELLS: usize = 10000;

pub(crate) type Obj = Map<String, Value>;
pub(crate) type Arr<'a> = Cow<'a, [Value]>;

/// 取并转换为不超过 2000 的整数尺寸。
pub(crate) fn size_of(value: Option<&Value>, default: u32) -> u32 {
    match finite(value) {
        Some(v) => py_min(2000.0, py_max(200.0, v)) as u32,
        None => default,
    }
}

/// 取标题文字，去掉 HTML 标签。
pub(crate) fn plain(text: Option<&Value>) -> String {
    let text = match text {
        Some(Value::Object(o)) => o.get("text"),
        t => t,
    };
    let Some(Value::String(s)) = text else {
        return String::new();
    };
    let s = replace_br(s, " ");
    strip(&html_unescape(&strip_tags(&s))).to_string()
}

/// 布局信息、默认颜色和图例的收集。
pub(crate) struct Ctx<'a> {
    pub layout: &'a Obj,
    pub template: &'a Obj,
    pub colorway: Vec<String>,
    pub legend: Vec<LegendItem>,
    pub colorbar: Option<ColorBar>,
    pub tr: &'a Translate<'a>,
}

fn iter_items(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => Some(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) => Some(o.keys().map(|k| Value::String(k.clone())).collect()),
        _ => {
            bail();
            None
        }
    }
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(
        layout: &'a Obj,
        palette: Option<&[String]>,
        tr: &'a Translate<'a>,
    ) -> Option<Ctx<'a>> {
        let template = obj_or_empty(layout.get("template"))?;
        let way: Vec<Value> = if let Some(p) = palette.filter(|p| !p.is_empty()) {
            p.iter().map(|s| Value::String(s.clone())).collect()
        } else if truthy(layout.get("colorway")) {
            iter_items(layout.get("colorway")?)?
        } else if let tlayout = obj_or_empty(template.get("layout"))?
            && truthy(tlayout.get("colorway"))
        {
            iter_items(tlayout.get("colorway")?)?
        } else {
            PLOTLY_COLORWAY
                .iter()
                .map(|s| Value::String(s.to_string()))
                .collect()
        };
        let colors: Vec<String> = way
            .iter()
            .filter_map(|v| parse_color_value(Some(v)).map(|c| c.0))
            .collect();
        let colorway = if colors.is_empty() {
            PLOTLY_COLORWAY.iter().map(|s| s.to_string()).collect()
        } else {
            colors
        };
        Some(Ctx {
            layout,
            template,
            colorway,
            legend: Vec::new(),
            colorbar: None,
            tr,
        })
    }

    pub(crate) fn color(&self, index: usize) -> String {
        self.colorway[index % self.colorway.len()].clone()
    }

    pub(crate) fn title(&self) -> String {
        plain(self.layout.get("title"))
    }

    pub(crate) fn legend_title(&self) -> Option<String> {
        let legend = obj_or_empty(self.layout.get("legend"))?;
        Some(plain(legend.get("title")))
    }
}

// 数据数组

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(4) {
        return None;
    }
    let bytes = s.as_bytes();
    let pad = bytes.iter().rev().take_while(|b| **b == b'=').count();
    if pad > 2 {
        return None;
    }
    let body = &bytes[..bytes.len() - pad];
    let mut out = Vec::with_capacity(body.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for b in body {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn int_value(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::Bool(b) => Some(*b as i64),
        Value::String(s) => parse_int(s),
        _ => None,
    }
}

fn number(v: f64) -> Value {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn typed(spec: &Obj) -> Option<Vec<Value>> {
    let dtype_raw = spec.get("dtype").map(str_of).unwrap_or_default();
    let big = dtype_raw.starts_with('>');
    let dtype = dtype_raw.trim_start_matches(['<', '>', '|', '=']);
    let size = match dtype {
        "f8" | "i8" | "u8" => 8,
        "f4" | "i4" | "u4" => 4,
        "i2" | "u2" => 2,
        "i1" | "u1" => 1,
        _ => return None,
    };
    let empty = Value::String(String::new());
    let Value::String(data) = spec.get("bdata").unwrap_or(&empty) else {
        return None;
    };
    let raw = decode_base64(data)?;
    if raw.len() % size != 0 {
        return None;
    }
    let flat: Vec<Value> = raw
        .chunks_exact(size)
        .map(|c| {
            let mut b = [0u8; 8];
            b[..size].copy_from_slice(c);
            if big {
                b[..size].reverse();
            }
            match dtype {
                "f8" => number(f64::from_le_bytes(b)),
                "f4" => number(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
                "i1" => Value::from(b[0] as i8),
                "u1" => Value::from(b[0]),
                "i2" => Value::from(i16::from_le_bytes([b[0], b[1]])),
                "u2" => Value::from(u16::from_le_bytes([b[0], b[1]])),
                "i4" => Value::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                "u4" => Value::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                "i8" => Value::from(i64::from_le_bytes(b)),
                _ => Value::from(u64::from_le_bytes(b)),
            }
        })
        .collect();
    let dims: Vec<i64> = match spec.get("shape") {
        None | Some(Value::Null) => return Some(flat),
        Some(Value::String(s)) => {
            let cleaned = s.replace(['(', ')'], "");
            let mut dims = Vec::new();
            for p in cleaned.split(',').filter(|p| !strip(p).is_empty()) {
                match parse_int(p) {
                    Some(d) => dims.push(d),
                    None => {
                        bail();
                        return None;
                    }
                }
            }
            dims
        }
        Some(Value::Array(a)) => {
            let mut dims = Vec::new();
            for p in a {
                match int_value(p) {
                    Some(d) => dims.push(d),
                    None => {
                        bail();
                        return None;
                    }
                }
            }
            dims
        }
        Some(v @ Value::Number(n)) if n.is_i64() || n.is_u64() => vec![int_value(v)?],
        Some(Value::Bool(b)) => vec![*b as i64],
        Some(_) => return None,
    };
    if dims.len() == 1 {
        return (dims[0] == flat.len() as i64).then_some(flat);
    }
    if dims.len() != 2 || dims[0].checked_mul(dims[1]) != Some(flat.len() as i64) {
        return None;
    }
    if dims[0] <= 0 {
        return Some(Vec::new());
    }
    let cols = dims[1].max(0) as usize;
    if cols == 0 {
        return None;
    }
    Some(
        flat.chunks(cols)
            .map(|c| Value::Array(c.to_vec()))
            .collect(),
    )
}

/// 把普通列表或类型化数组转为列表，二维数组转为嵌套列表。
pub(crate) fn arr(value: Option<&Value>) -> Option<Arr<'_>> {
    match value? {
        Value::Array(a) => Some(Cow::Borrowed(a.as_slice())),
        Value::Object(o) if o.contains_key("bdata") && o.contains_key("dtype") => {
            typed(o).map(Cow::Owned)
        }
        _ => None,
    }
}

pub(crate) fn num_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => parse_float(s).filter(|f| f.is_finite()),
        _ => None,
    }
}

pub(crate) fn date_of(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => parse_date(s),
        v => num_of(v),
    }
}

pub(crate) fn cat_of(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.into()),
        Value::Number(n) => Some(format_value(n.as_f64().unwrap_or(f64::NAN))),
        v => Some(str_of(v)),
    }
}

fn skip_blank(v: &Value) -> bool {
    v.is_null()
}

/// 按布局中的 `type` 或数据推断坐标轴类型：`linear`、`log`、`date` 或 `category`。
pub(crate) fn infer(axis: &Obj, samples: &[&[Value]]) -> Option<&'static str> {
    match axis.get("type") {
        Some(Value::String(s)) => match s.as_str() {
            "linear" => return Some("linear"),
            "log" => return Some("log"),
            "date" => return Some("date"),
            "category" => return Some("category"),
            "-" | "" => {}
            _ => return None,
        },
        None | Some(Value::Null) => {}
        Some(_) => return None,
    }
    let mut has = false;
    let (mut numeric, mut dates) = (true, true);
    for values in samples {
        for v in *values {
            if skip_blank(v) {
                continue;
            }
            has = true;
            if numeric && num_of(v).is_none() {
                numeric = false;
            }
            if dates && !matches!(v, Value::String(s) if parse_date(s).is_some()) {
                dates = false;
            }
            if !numeric && !dates {
                return Some("category");
            }
        }
    }
    Some(if !has || numeric { "linear" } else { "date" })
}

pub(crate) fn convert_vals(kind: &str, values: &[Value]) -> Vec<Val> {
    values
        .iter()
        .map(|v| match kind {
            "linear" | "log" => num_of(v).map_or(Val::None, Val::Num),
            "date" => date_of(v).map_or(Val::None, Val::Num),
            _ => cat_of(v).map_or(Val::None, |s| Val::Str(Rc::from(s))),
        })
        .collect()
}

/// 悬停文字模板使用的原始值。
#[derive(Clone, Debug)]
pub(crate) enum Raw {
    None,
    Num(f64),
    Text,
    Date(Dt),
    Other,
}

pub(crate) type Pair = (Raw, String);

/// 变量名到 `(原始值, 文字)` 的映射。
#[derive(Default, Clone)]
pub(crate) struct Vars(pub Vec<(String, Pair)>);

impl Vars {
    pub(crate) fn get(&self, key: &str) -> Option<&Pair> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, p)| p)
    }

    pub(crate) fn set(&mut self, key: &str, pair: Pair) {
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| k == key) {
            slot.1 = pair;
        } else {
            self.0.push((key.to_string(), pair));
        }
    }
}

pub(crate) fn raw_of(v: &Value) -> Raw {
    match v {
        Value::Null => Raw::None,
        Value::Number(n) => Raw::Num(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(_) => Raw::Text,
        _ => Raw::Other,
    }
}

/// 返回悬停文字模板使用的原始值和默认文字。
pub(crate) fn text_of(kind: &str, v: &Val) -> Pair {
    match v {
        Val::None => (Raw::None, String::new()),
        Val::Num(x) => {
            if kind == "date" {
                (
                    to_datetime(*x).map_or(Raw::None, Raw::Date),
                    format_date(*x),
                )
            } else {
                (Raw::Num(*x), format_value(*x))
            }
        }
        Val::Str(s) => (Raw::Text, s.to_string()),
        Val::Range(..) => (Raw::Other, String::new()),
    }
}

pub(crate) fn raw_text(v: Option<&Value>) -> Pair {
    match v {
        None | Some(Value::Null) => (Raw::None, String::new()),
        Some(v @ Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                (raw_of(v), format_value(f))
            } else {
                (raw_of(v), str_of(v))
            }
        }
        Some(v) => (raw_of(v), str_of(v)),
    }
}

/// 列表中第 `i` 项，缺失或为空值时为 `None`。
pub(crate) fn pick(values: &[Value], i: usize) -> Option<&Value> {
    values.get(i).filter(|v| !v.is_null())
}

// 悬停文字

fn d3(raw: f64, spec: &str) -> Option<String> {
    let mut spec = spec.replace('~', "");
    let mut prefix = "";
    if let Some(rest) = spec.strip_prefix('$') {
        prefix = "$";
        spec = rest.to_string();
    }
    if spec.ends_with('s') {
        return None;
    }
    let body = if spec.ends_with('d') {
        format_int(raw, &spec)
    } else {
        format_float(raw, &spec)
    };
    body.map(|b| format!("{prefix}{b}"))
}

/// 按 plotly 的 `hovertemplate` 生成文字。含有无法识别的变量时返回 `None`。
pub(crate) fn template(tpl: &str, lookup: &mut dyn FnMut(&str) -> Option<Pair>) -> Option<String> {
    let tpl = remove_extra(tpl);
    let mut failed_var = false;
    let mut out = String::new();
    let mut rest = tpl.as_str();
    while let Some(start) = rest.find("%{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        out.push_str(&rest[..start]);
        let body = &after[..end];
        let cut = [body.find(':'), body.find('|')].into_iter().flatten().min();
        let (name, sep, spec) = match cut {
            Some(k) => (&body[..k], &body[k..k + 1], &body[k + 1..]),
            None => (body, "", ""),
        };
        match lookup(strip(name)) {
            None => failed_var = true,
            Some((raw, text)) => {
                let formatted = match (&raw, sep) {
                    (Raw::Num(v), ":") if !spec.is_empty() && v.is_finite() => d3(*v, spec),
                    _ => None,
                };
                if let Some(f) = formatted.filter(|f| !f.is_empty()) {
                    out.push_str(&f);
                } else if let (Raw::Date(dt), "|", false) = (&raw, sep, spec.is_empty()) {
                    out.push_str(&strftime(*dt, spec));
                } else {
                    out.push_str(&text);
                }
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    if failed_var {
        return None;
    }
    let out = replace_br(&out, "\n");
    let out = html_unescape(&strip_tags(&out));
    let lines: Vec<&str> = splitlines(&out).into_iter().map(strip).collect();
    Some(strip(&lines.join("\n")).to_string())
}

/// 生成逐点的悬停文字函数。
///
/// `get(i)` 返回变量名到 `(原始值, 文字)` 的映射。没有 `hovertemplate` 时按 `keys` 逐行列出，
/// `labels` 为各行显示的名称。
pub(crate) fn tipper(
    t: &Obj,
    name: &str,
    with_name: bool,
    keys: Vec<String>,
    get: Rc<dyn Fn(usize) -> Vars>,
    labels: HashMap<String, String>,
) -> Option<Tip> {
    if matches!(t.get("hoverinfo"), Some(Value::String(s)) if s == "skip" || s == "none") {
        return None;
    }
    let tpl = t.get("hovertemplate").cloned();
    let hover = arr(t.get("hovertext")).filter(|a| !a.is_empty());
    let texts: Option<Vec<Value>> = hover.or_else(|| arr(t.get("text"))).map(|a| a.into_owned());
    let scalar_text = match t.get("hovertext") {
        Some(Value::String(s)) => Some(Value::String(s.clone())),
        _ => None,
    };
    let custom: Option<Vec<Value>> = arr(t.get("customdata")).map(|a| a.into_owned());
    let name = name.to_string();
    Some(Rc::new(move |i: usize, tr: &Translate| -> String {
        let values = get(i);
        let one: Option<Value> = match &tpl {
            Some(Value::Array(a)) => a.get(i).cloned(),
            Some(v) => Some(v.clone()),
            None => None,
        };
        if let Some(Value::String(one)) = &one
            && !one.is_empty()
        {
            let mut lookup = |key: &str| -> Option<Pair> {
                if let Some(p) = values.get(key) {
                    return Some(p.clone());
                }
                if matches!(key, "name" | "fullData.name" | "data.name") {
                    return Some((Raw::Text, name.clone()));
                }
                if matches!(key, "text" | "hovertext")
                    && let Some(texts) = &texts
                {
                    let v = pick(texts, i);
                    return Some((
                        v.map_or(Raw::None, raw_of),
                        v.map_or_else(String::new, str_of),
                    ));
                }
                let rest = key.strip_prefix("customdata")?;
                let index = if rest.is_empty() {
                    None
                } else {
                    let inner = rest.strip_prefix('[')?.strip_suffix(']')?;
                    if inner.is_empty() || !inner.chars().all(|c| c.is_ascii_digit()) {
                        return None;
                    }
                    Some(inner.parse::<usize>().unwrap_or(usize::MAX))
                };
                let custom = custom.as_ref()?;
                let mut row = custom.get(i)?;
                if let Some(k) = index {
                    match row {
                        Value::Array(a) if k < a.len() => row = &a[k],
                        _ => return None,
                    }
                }
                Some(raw_text(Some(row)))
            };
            if let Some(done) = template(one, &mut lookup) {
                return done;
            }
        }
        let mut lines: Vec<String> = Vec::new();
        if with_name && !name.is_empty() {
            lines.push(name.clone());
        }
        for k in &keys {
            if let Some((_, text)) = values.get(k) {
                let label = labels.get(k).map_or(k.as_str(), String::as_str);
                lines.push(tr("detail", &[("label", label), ("value", text)]));
            }
        }
        let extra: Option<Value> = match &texts {
            Some(t) => pick(t, i).cloned(),
            None => scalar_text.clone(),
        };
        if let Some(extra) = extra
            && !matches!(&extra, Value::String(s) if s.is_empty())
        {
            lines.push(html_unescape(&strip_tags(&str_of(&extra))));
        }
        lines.join("\n")
    }))
}

// 颜色

pub(crate) fn scale_of(spec: Option<&Value>, ctx: &Ctx, kind: &str) -> Option<ColorScale> {
    if let Some(s) = stops_scale(spec).or_else(|| named_scale_value(spec)) {
        return Some(s);
    }
    let data = obj_or_empty(ctx.template.get("data"))?;
    match data.get(kind) {
        Some(Value::Array(a)) => {
            if let Some(Value::Object(first)) = a.first()
                && let Some(s) = stops_scale(first.get("colorscale"))
            {
                return Some(s);
            }
        }
        Some(Value::Object(o)) if !o.is_empty() => {
            bail();
            return None;
        }
        Some(v @ (Value::Number(_) | Value::Bool(_))) if truthy(Some(v)) => {
            bail();
            return None;
        }
        _ => {}
    }
    let tlayout = obj_or_empty(ctx.template.get("layout"))?;
    let cs = obj_or_empty(tlayout.get("colorscale"))?;
    stops_scale(cs.get("sequential")).or_else(|| named_scale("viridis"))
}

/// 按色阶把数值映射为颜色，需要时设置颜色条。`owner` 为带色阶属性的对象。
pub(crate) fn numeric_colors(
    owner: &Obj,
    values: &[Value],
    ctx: &mut Ctx,
    kind: &str,
    default_show: bool,
) -> Option<Vec<String>> {
    let nums: Vec<Option<f64>> = values.iter().map(num_of).collect();
    let present: Vec<f64> = nums.iter().flatten().copied().collect();
    if present.is_empty() {
        return None;
    }
    let layout = ctx.layout;
    let mut default_show = default_show;
    let mut own = true;
    let mut src = owner;
    if let Some(Value::String(name)) = owner.get("coloraxis") {
        src = obj_or_empty(layout.get(name))?;
        default_show = true;
        own = false;
    }
    let mut scale = scale_of(src.get("colorscale"), ctx, kind)?;
    if truthy(src.get("reversescale")) {
        scale = scale.reversed();
    }
    let (lo_key, hi_key) = if kind == "heatmap" && own {
        ("zmin", "zmax")
    } else {
        ("cmin", "cmax")
    };
    let min = present
        .iter()
        .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m });
    let max = present
        .iter()
        .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m });
    let mut lo = finite(src.get(lo_key)).unwrap_or(min);
    let mut hi = finite(src.get(hi_key)).unwrap_or(max);
    let mid_key = if lo_key == "zmin" { "zmid" } else { "cmid" };
    if let Some(mid) = finite(src.get(mid_key)) {
        let half = py_max((hi - mid).abs(), (mid - lo).abs());
        (lo, hi) = (mid - half, mid + half);
    }
    let span = hi - lo;
    let colors = nums
        .iter()
        .map(|v| match v {
            Some(v) => scale.at(if span > 0.0 { (v - lo) / span } else { 0.5 }),
            None => "none".to_string(),
        })
        .collect();
    let show = match src.get("showscale") {
        None => default_show,
        v => truthy(v),
    };
    if show {
        let bar = obj_or_empty(src.get("colorbar"))?;
        ctx.colorbar = Some(ColorBar {
            scale,
            lo,
            hi,
            title: plain(bar.get("title")),
        });
    }
    Some(colors)
}

pub(crate) fn color_list(values: &[Value]) -> Option<Vec<String>> {
    values
        .iter()
        .map(|v| parse_color_value(Some(v)).map(|c| c.0))
        .collect()
}

pub(crate) fn solid(value: Option<&Value>) -> Option<String> {
    parse_color_value(value).map(|c| c.0)
}

pub(crate) fn opacity_of(value: Option<&Value>) -> f64 {
    match finite(value) {
        Some(v) => py_min(1.0, py_max(0.0, v)),
        None => 1.0,
    }
}

pub(crate) fn dash_of(value: Option<&Value>) -> Option<String> {
    let Some(Value::String(s)) = value else {
        return None;
    };
    if s == "solid" {
        return None;
    }
    let fixed = match s.as_str() {
        "dot" => Some("2 3"),
        "dash" => Some("6 4"),
        "longdash" => Some("10 4"),
        "dashdot" => Some("6 3 2 3"),
        "longdashdot" => Some("10 3 2 3"),
        _ => None,
    };
    if let Some(f) = fixed {
        return Some(f.to_string());
    }
    let replaced = s.replace(',', " ");
    let mut parts = Vec::new();
    for p in split_ws(&replaced) {
        let p = strip(p);
        let p = p.strip_suffix("px").unwrap_or(p);
        parts.push(fmt_g(parse_float(p)?, 6));
    }
    let joined = parts.join(" ");
    (!joined.is_empty()).then_some(joined)
}

// 热力图与直方图

pub(crate) fn tidy(v: f64) -> f64 {
    round_sig(v, 12)
}

/// 按键聚合，键按首次出现的顺序排列。
pub(crate) fn aggregate<K: Hash + Eq + Clone>(
    func: &str,
    keys: &[Option<K>],
    weights: Option<&[Option<f64>]>,
) -> Vec<(K, f64)> {
    let mut index: HashMap<K, usize> = HashMap::new();
    let mut acc: Vec<(K, Vec<f64>)> = Vec::new();
    for (i, k) in keys.iter().enumerate() {
        let Some(k) = k else { continue };
        let w = weights.and_then(|w| w.get(i).copied().flatten());
        let slot = *index.entry(k.clone()).or_insert_with(|| {
            acc.push((k.clone(), Vec::new()));
            acc.len() - 1
        });
        if func == "count" {
            acc[slot].1.push(1.0);
        } else if let Some(w) = w {
            acc[slot].1.push(w);
        }
    }
    let mut out = Vec::new();
    for (k, vals) in acc {
        let v = if func == "count" || func == "sum" {
            py_sum(&vals)
        } else if vals.is_empty() {
            continue;
        } else if func == "avg" {
            py_sum(&vals) / vals.len() as f64
        } else if func == "min" {
            vals.iter()
                .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m })
        } else {
            vals.iter()
                .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m })
        };
        out.push((k, v));
    }
    out
}

/// 计算直方图的分箱起点、宽度和个数。优先使用 `xbins`，否则按 `nbinsx` 或数据自动选择。
pub(crate) fn bins(band_x: bool, data: &[f64], all: &[&Obj]) -> Option<(f64, f64, i64)> {
    let (key, nkey) = if band_x {
        ("xbins", "nbinsx")
    } else {
        ("ybins", "nbinsy")
    };
    let lo = data
        .iter()
        .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m });
    let hi = data
        .iter()
        .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m });
    let spec = all.iter().find_map(|t| match t.get(key) {
        Some(Value::Object(o)) => Some(o),
        _ => None,
    });
    if let Some(spec) = spec.filter(|s| !s.is_empty())
        && let Some(size_v) = spec.get("size").filter(|v| !v.is_null())
    {
        let size = match as_num(size_v).filter(|f| f.is_finite()) {
            Some(s) if s > 0.0 => s,
            _ => return None,
        };
        let start_opt = spec.get("start").and_then(num_of);
        let end_opt = spec.get("end").and_then(num_of);
        let start = match start_opt {
            Some(s) => s,
            None => (lo / size).floor() * size,
        };
        let count = match end_opt {
            None => ((hi - start) / size + 1e-9).floor() + 1.0,
            Some(end) => ((end - start) / size - 1e-9).ceil(),
        };
        if !count.is_finite() {
            bail();
            return None;
        }
        if !(0.0 < count && count <= 5000.0) {
            return None;
        }
        return Some((start, size, count as i64));
    }
    let nbins = all.iter().find_map(|t| finite(t.get(nkey)));
    if hi == lo {
        return Some((lo - 0.5, 1.0, 1));
    }
    let n = data.len() as f64;
    let rough = match nbins.filter(|n| *n != 0.0 && *n > 0.0) {
        Some(nb) => (hi - lo) / nb,
        None => {
            let mut distinct: Vec<f64> = data.to_vec();
            distinct.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            distinct.dedup();
            let min_diff = distinct
                .windows(2)
                .map(|w| w[1] - w[0])
                .fold(None, |m: Option<f64>, d| {
                    Some(m.map_or(d, |m| if d < m { d } else { m }))
                })
                .unwrap_or(hi - lo);
            let mean = py_sum(data) / n;
            let squares: Vec<f64> = data.iter().map(|v| (v - mean).powi(2)).collect();
            let sd = (py_sum(&squares) / n).sqrt();
            let exp = 10f64.powf(min_diff.log10().floor());
            let mult = [1.0, 2.0, 5.0, 10.0]
                .into_iter()
                .find(|m| min_diff / exp <= m * 0.99)
                .unwrap_or(10.0);
            let min_size = exp * mult;
            py_max(min_size, 2.0 * sd / n.powf(0.4))
        }
    };
    let base = 10f64.powf(rough.log10().floor());
    let size = base
        * [2.0, 5.0, 10.0]
            .into_iter()
            .find(|m| *m > rough / base + 1e-9)
            .unwrap_or(10.0);
    let c0 = (lo / size - 1e-9).ceil();
    if !c0.is_finite() {
        bail();
        return None;
    }
    let mut start = c0 * size - size;
    if data.iter().all(|v| v.fract() == 0.0) {
        if size < 1.0 {
            start = lo - 0.5 * size;
        } else {
            start -= 0.5;
            if start + size < lo {
                start += size;
            }
        }
    } else {
        let near_edge = |v: f64| (1.0 + (v - start) * 100.0 / size).rem_euclid(100.0) < 2.0;
        let edge = data.iter().filter(|v| near_edge(**v)).count() as f64;
        let mid = data.iter().filter(|v| near_edge(**v + size / 2.0)).count() as f64;
        if mid < edge * 0.1 && (edge > n * 0.3 || near_edge(lo) || near_edge(hi)) {
            start += if start + size / 2.0 < lo {
                size / 2.0
            } else {
                -size / 2.0
            };
        }
    }
    let count = 1.0 + ((hi - start) / size).floor();
    if !count.is_finite() {
        bail();
        return None;
    }
    if count > 5000.0 {
        return None;
    }
    Some((start, size, count as i64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(bytes: &[u8]) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = (c[0] as u32) << 16
                | (*c.get(1).unwrap_or(&0) as u32) << 8
                | *c.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                out.push(if i <= c.len() {
                    A[(n >> (18 - 6 * i) & 63) as usize] as char
                } else {
                    '='
                });
            }
        }
        out
    }

    fn typed_of(dtype: &str, bytes: &[u8], shape: Option<&str>) -> Value {
        let mut v = json!({"dtype": dtype, "bdata": b64(bytes)});
        if let Some(s) = shape {
            v["shape"] = json!(s);
        }
        v
    }

    fn decoded(v: &Value) -> Option<Vec<Value>> {
        arr(Some(v)).map(|a| a.into_owned())
    }

    #[test]
    fn typed_array_dtypes() {
        let f4: Vec<u8> = [1.5f32, -2.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            decoded(&typed_of("f4", &f4, None)),
            Some(vec![json!(1.5), json!(-2.0)])
        );
        assert_eq!(
            decoded(&typed_of("i1", &[0x80, 0x7f], None)),
            Some(vec![json!(-128), json!(127)])
        );
        assert_eq!(
            decoded(&typed_of("u2", &[0, 0, 0xff, 0xff], None)),
            Some(vec![json!(0), json!(65535)])
        );
        let i4: Vec<u8> = [-5i32, 7].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(
            decoded(&typed_of("i4", &i4, None)),
            Some(vec![json!(-5), json!(7)])
        );
        let u4 = 4_000_000_000u32.to_le_bytes();
        assert_eq!(
            decoded(&typed_of("u4", &u4, None)),
            Some(vec![json!(4_000_000_000u32)])
        );
        let i8s: Vec<u8> = [-(1i64 << 40), 3]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            decoded(&typed_of("i8", &i8s, None)),
            Some(vec![json!(-(1i64 << 40)), json!(3)])
        );
        let u8s = (1u64 << 60).to_le_bytes();
        assert_eq!(
            decoded(&typed_of("u8", &u8s, None)),
            Some(vec![json!(1u64 << 60)])
        );
        assert_eq!(
            decoded(&typed_of(">i2", &[0, 1, 0, 2], None)),
            Some(vec![json!(1), json!(2)])
        );
    }

    #[test]
    fn typed_array_shapes_and_errors() {
        let i2: Vec<u8> = (1i16..=6).flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(
            decoded(&typed_of("i2", &i2, Some("2, 3"))),
            Some(vec![json!([1, 2, 3]), json!([4, 5, 6])])
        );
        assert_eq!(decoded(&typed_of("i2", &i2[..6], Some("2, 3"))), None);
        assert_eq!(decoded(&typed_of("i2", &[], Some("1000000000, 0"))), None);
        assert_eq!(decoded(&json!({"dtype": "c16", "bdata": ""})), None);
        assert_eq!(decoded(&json!({"dtype": "i1", "bdata": "!!!!"})), None);
        assert_eq!(decoded(&json!({"dtype": "i4", "bdata": "AAA="})), None);
    }
}
