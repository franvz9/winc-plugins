//! 将单视图 Vega-Lite 数据转换为图表。

use crate::Translate;
use crate::channels::*;
use crate::plotly_values::{Obj, num_of};
use crate::py::*;
use crate::shapes::*;
use crate::svg::{
    ColorScale, TABLEAU10, categorical, named_scale, named_scale_value, parse_color_value,
    stops_scale,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// 转换 Vega-Lite 规范。不支持的内容返回 `None`。
pub(crate) fn convert(
    spec: &Value,
    width: u32,
    height: u32,
    palette: Option<&[String]>,
    tr: &Translate,
) -> Option<Figure> {
    let spec = spec.as_object()?;
    VChart::new(spec, width, height, palette, tr)?.build()
}

/// 一行数据，键为通道名。
#[derive(Clone, Default)]
struct Row {
    v: HashMap<String, Val>,
    datum: Option<usize>,
    group: Option<Vec<usize>>,
    base: Option<f64>,
    top: Option<f64>,
}

impl Row {
    fn get(&self, key: &str) -> &Val {
        self.v.get(key).unwrap_or(&Val::None)
    }

    fn num(&self, key: &str) -> Option<f64> {
        self.get(key).num()
    }
}

type Encs = Rc<Vec<Rc<Enc>>>;

struct VChart<'a> {
    spec: &'a Obj,
    tr: &'a Translate<'a>,
    props: Obj,
    mark: String,
    w: u32,
    h: u32,
    palette: Vec<String>,
    const_color: String,
    data: Vec<Value>,
    encs: Vec<(String, Rc<Enc>)>,
    tooltips: Tooltips,
    title: String,
}

enum Tooltips {
    /// 不显示悬停文字。
    Off,
    /// 使用编码的字段。
    Fields,
    List(Vec<Rc<Enc>>),
}

impl<'a> VChart<'a> {
    fn new(
        spec: &'a Obj,
        width: u32,
        height: u32,
        palette: Option<&[String]>,
        tr: &'a Translate<'a>,
    ) -> Option<VChart<'a>> {
        for key in COMPOSITE {
            check(!spec.contains_key(key))?;
        }
        check(!truthy(spec.get("transform")))?;
        check_params(spec.get("params"))?;
        let mut props = Obj::new();
        let mark = match spec.get("mark") {
            Some(Value::Object(o)) => {
                props = o.clone();
                o.get("type")
            }
            m => m,
        };
        let mark = match mark {
            Some(Value::String(s)) if MARKS.contains(&s.as_str()) => s.clone(),
            _ => return None,
        };
        let w = size_of(spec.get("width"), width);
        let h = size_of(spec.get("height"), height);
        let pal: Vec<String> = palette
            .unwrap_or(&[])
            .iter()
            .filter_map(|c| crate::svg::parse_color(c).map(|c| c.0))
            .collect();
        let palette = if pal.is_empty() {
            TABLEAU10.iter().map(|s| s.to_string()).collect()
        } else {
            pal
        };
        let const_color = parse_color_value(props.get("color"))
            .or_else(|| parse_color_value(props.get("fill")))
            .map_or_else(|| palette[0].clone(), |c| c.0);
        let data = data_of(spec)?;
        let encoding = obj_or_empty(spec.get("encoding"))?;
        for ch in encoding.keys() {
            check(CHANNELS.contains(&ch.as_str()))?;
        }
        let colors = ["color", "fill", "stroke"]
            .iter()
            .filter(|c| encoding.contains_key(**c))
            .count();
        check(colors <= 1)?;
        let mut encs: Vec<(String, Rc<Enc>)> = Vec::new();
        for (ch, d) in encoding {
            if ch == "tooltip" {
                continue;
            }
            let key = if ch == "fill" || ch == "stroke" {
                "color"
            } else {
                ch.as_str()
            };
            let e = Rc::new(Enc::new(key, d, tr)?);
            if !matches!(key, "color" | "opacity" | "size") {
                check(!e.is_const())?;
            }
            match encs.iter_mut().find(|(k, _)| k == key) {
                Some(slot) => slot.1 = e,
                None => encs.push((key.to_string(), e)),
            }
        }
        let find = |k: &str| encs.iter().find(|(key, _)| key == k).map(|(_, e)| e);
        if let Some(e) = find("opacity") {
            check(e.is_const())?;
        }
        if let Some(e) = find("size")
            && !e.is_const()
        {
            check(e.kind == "quantitative")?;
        }
        let mut chart = VChart {
            spec,
            tr,
            props,
            mark,
            w,
            h,
            palette,
            const_color,
            data,
            encs,
            tooltips: Tooltips::Off,
            title: title_text(spec.get("title")),
        };
        chart.tooltips = chart.tooltips_of(encoding.get("tooltip"))?;
        Some(chart)
    }

    fn enc(&self, key: &str) -> Option<&Rc<Enc>> {
        self.encs.iter().find(|(k, _)| k == key).map(|(_, e)| e)
    }

    fn has(&self, key: &str) -> bool {
        self.enc(key).is_some()
    }

    fn tooltips_of(&self, value: Option<&Value>) -> Option<Tooltips> {
        let mark_tip = self.props.get("tooltip");
        let items: Vec<Value> = match value {
            Some(Value::Null) => return Some(Tooltips::Off),
            None => return self.missing_tooltips(mark_tip),
            Some(Value::String(s)) if s == "missing" => return self.missing_tooltips(mark_tip),
            Some(Value::Array(a)) => a.clone(),
            Some(v) => vec![v.clone()],
        };
        let mut encs = Vec::new();
        for (i, d) in items.iter().enumerate() {
            let e = Enc::new(&format!("tooltip{i}"), d, self.tr)?;
            check(!e.is_const())?;
            encs.push(Rc::new(e));
        }
        Some(Tooltips::List(encs))
    }

    fn missing_tooltips(&self, mark_tip: Option<&Value>) -> Option<Tooltips> {
        if let Some(Value::Object(m)) = mark_tip
            && is_str(m.get("content"), "data")
        {
            let mut list = Vec::new();
            for k in self.data_fields() {
                let mut d = Obj::new();
                d.insert("field".into(), Value::String(k));
                list.push(Rc::new(Enc::new("tooltip", &Value::Object(d), self.tr)?));
            }
            return Some(Tooltips::List(list));
        }
        Some(Tooltips::Fields)
    }

    fn data_fields(&self) -> Vec<String> {
        let mut seen: Vec<&String> = Vec::new();
        for d in self.data.iter().take(200) {
            if let Value::Object(o) = d {
                for k in o.keys() {
                    if !seen.contains(&k) {
                        seen.push(k);
                    }
                }
            }
        }
        seen.into_iter().map(|k| k.replace('.', "\\.")).collect()
    }

    // 数据行

    /// 按编码计算数据行。有聚合时按其余字段分组，每组一行。
    fn rows(&self) -> Option<Vec<Row>> {
        let mut encs: Vec<(String, Rc<Enc>)> = self
            .encs
            .iter()
            .filter(|(_, e)| !e.is_const())
            .cloned()
            .collect();
        if let Tooltips::List(list) = &self.tooltips {
            for e in list {
                match encs.iter_mut().find(|(k, _)| *k == e.channel) {
                    Some(slot) => slot.1 = e.clone(),
                    None => encs.push((e.channel.clone(), e.clone())),
                }
            }
        }
        let mut bins: HashMap<String, (f64, f64, i64)> = HashMap::new();
        for (key, e) in &encs {
            if let Some(b) = &e.bin {
                let vals: Vec<f64> = self
                    .data
                    .iter()
                    .filter_map(|d| num_of(lookup(d, &e.path)))
                    .collect();
                if !vals.is_empty() {
                    bins.insert(key.clone(), bin_params(&vals, b)?);
                }
            }
        }
        let value = |e: &Enc, key: &str, datum: &Value| -> Option<Val> {
            let v = e.convert(lookup(datum, &e.path))?;
            if let (Some(b), Val::Num(x)) = (bins.get(key), &v) {
                let (lo, hi) = bin_of(*x, b.0, b.1, b.2);
                return Some(Val::Range(lo, hi));
            }
            Some(v)
        };
        let aggs: Vec<&(String, Rc<Enc>)> =
            encs.iter().filter(|(_, e)| e.aggregate.is_some()).collect();
        let dims: Vec<&(String, Rc<Enc>)> =
            encs.iter().filter(|(_, e)| e.aggregate.is_none()).collect();
        if aggs.is_empty() {
            let mut rows = Vec::new();
            for (i, datum) in self.data.iter().enumerate() {
                let mut row = Row {
                    datum: Some(i),
                    ..Row::default()
                };
                for (k, e) in &dims {
                    row.v.insert(k.clone(), value(e, k, datum)?);
                }
                rows.push(row);
            }
            return Some(rows);
        }
        struct Group {
            row: Row,
            vals: Vec<Vec<AggVal>>,
            data: Vec<usize>,
        }
        let mut order: Vec<Group> = Vec::new();
        let mut index: HashMap<Vec<String>, usize> = HashMap::new();
        for (i, datum) in self.data.iter().enumerate() {
            let mut row = Row::default();
            for (k, e) in &dims {
                row.v.insert(k.clone(), value(e, k, datum)?);
            }
            let key: Vec<String> = dims.iter().map(|(k, _)| row.get(k).key()).collect();
            let gi = *index.entry(key).or_insert_with(|| {
                order.push(Group {
                    row,
                    vals: aggs.iter().map(|_| Vec::new()).collect(),
                    data: Vec::new(),
                });
                order.len() - 1
            });
            order[gi].data.push(i);
            for (n, (_, e)) in aggs.iter().enumerate() {
                let agg = e.aggregate.as_deref().unwrap_or("");
                let entry = if agg == "count" || e.field.is_none() {
                    AggVal::One
                } else if agg == "distinct" {
                    AggVal::Raw(lookup(datum, &e.path).clone())
                } else {
                    check(e.kind == "quantitative" || e.kind == "temporal")?;
                    match e.convert(lookup(datum, &e.path))? {
                        Val::Num(x) => AggVal::Num(Some(x)),
                        _ => AggVal::Num(None),
                    }
                };
                order[gi].vals[n].push(entry);
            }
        }
        let mut out = Vec::new();
        for g in order {
            let mut row = g.row;
            for (n, (k, e)) in aggs.iter().enumerate() {
                let v = aggregate(e.aggregate.as_deref().unwrap_or(""), &g.vals[n]);
                row.v.insert(k.clone(), v.map_or(Val::None, Val::Num));
            }
            row.group = Some(g.data);
            out.push(row);
        }
        Some(out)
    }

    /// 按 `sort` 排列分类。默认升序，`null` 为数据顺序。
    fn categories(&self, e: &Enc, key: &str, rows: &[Row]) -> Option<Vec<Rc<str>>> {
        let mut order: Vec<Rc<str>> = Vec::new();
        let mut raw: HashMap<Rc<str>, Value> = HashMap::new();
        for r in rows {
            let v = match r.get(key) {
                Val::None => continue,
                Val::Str(s) => s.clone(),
                _ => {
                    bail();
                    return None;
                }
            };
            if let std::collections::hash_map::Entry::Vacant(slot) = raw.entry(v.clone()) {
                order.push(v.clone());
                let datum = r
                    .datum
                    .filter(|i| truthy(Some(&self.data[*i])))
                    .or_else(|| r.group.as_ref().and_then(|g| g.first().copied()));
                let val = match datum {
                    Some(i) => lookup(&self.data[i], &e.path).clone(),
                    None => Value::String(v.to_string()),
                };
                slot.insert(val);
            }
        }
        if let Some(Value::Array(dom)) = e.scale.get("domain") {
            let labels: Vec<Rc<str>> = dom.iter().map(label_str).collect();
            let set: HashSet<&Rc<str>> = labels.iter().collect();
            check(order.iter().all(|o| set.contains(o)))?;
            return Some(labels);
        }
        let sort = &e.sort;
        match sort {
            Value::Null => return Some(order),
            Value::String(s) if s == "ascending" || s == "descending" => {
                let desc = s == "descending";
                let all_num = order.iter().all(|c| finite(raw.get(c)).is_some());
                if all_num {
                    let key_of = |c: &Rc<str>| finite(raw.get(c)).unwrap_or(0.0);
                    let cmp = |a: &Rc<str>, b: &Rc<str>| {
                        key_of(a)
                            .partial_cmp(&key_of(b))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    };
                    if desc {
                        order.sort_by(|a, b| cmp(b, a));
                    } else {
                        order.sort_by(cmp);
                    }
                } else if desc {
                    order.sort_by(|a, b| b.cmp(a));
                } else {
                    order.sort();
                }
                return Some(order);
            }
            Value::Array(items) => {
                let given: Vec<Rc<str>> = items.iter().map(label_str).collect();
                let head: Vec<Rc<str>> =
                    given.into_iter().filter(|c| raw.contains_key(c)).collect();
                let head_set: HashSet<&Rc<str>> = head.iter().collect();
                let tail: Vec<Rc<str>> = order
                    .iter()
                    .filter(|c| !head_set.contains(c))
                    .cloned()
                    .collect();
                let mut out = head.clone();
                out.extend(tail);
                return Some(out);
            }
            Value::String(s) if self.has(s.trim_start_matches('-')) => {
                let other = s.trim_start_matches('-');
                let mut totals: HashMap<Rc<str>, f64> =
                    order.iter().map(|c| (c.clone(), 0.0)).collect();
                for r in rows {
                    if let (Val::Str(k), Val::Num(v)) = (r.get(key), r.get(other))
                        && let Some(t) = totals.get_mut(k)
                    {
                        *t += v;
                    }
                }
                let cmp = |a: &Rc<str>, b: &Rc<str>| {
                    totals[a]
                        .partial_cmp(&totals[b])
                        .unwrap_or(std::cmp::Ordering::Equal)
                };
                if s.starts_with('-') {
                    order.sort_by(|a, b| cmp(b, a));
                } else {
                    order.sort_by(cmp);
                }
                return Some(order);
            }
            Value::Object(o) => {
                if let Some(other) = o.get("encoding") {
                    let other = other.as_str()?;
                    check(self.has(other))?;
                    let desc = is_str(o.get("order"), "descending");
                    let mut raw = e.raw.clone();
                    raw.insert(
                        "sort".into(),
                        Value::String(format!("{}{other}", if desc { "-" } else { "" })),
                    );
                    let fake = Enc::new(&e.channel, &Value::Object(raw), self.tr)?;
                    return self.categories(&fake, key, rows);
                }
                let op = match o.get("op") {
                    Some(Value::String(s)) => s.clone(),
                    Some(_) => return None,
                    None => if truthy(o.get("field")) {
                        "sum"
                    } else {
                        "count"
                    }
                    .to_string(),
                };
                check(AGGREGATES.contains(&op.as_str()))?;
                let path = match o.get("field") {
                    Some(Value::String(f)) => Some(path_of(f)),
                    _ => None,
                };
                check(path.is_some() || op == "count")?;
                let mut buckets: HashMap<Rc<str>, Vec<AggVal>> =
                    order.iter().map(|c| (c.clone(), Vec::new())).collect();
                for d in &self.data {
                    if let Val::Str(c) = e.convert(lookup(d, &e.path))?
                        && let Some(b) = buckets.get_mut(&c)
                    {
                        b.push(match &path {
                            None => AggVal::One,
                            Some(p) => AggVal::Num(num_of(lookup(d, p))),
                        });
                    }
                }
                let score: HashMap<&Rc<str>, Option<f64>> = buckets
                    .iter()
                    .map(|(c, vals)| (c, aggregate(&op, vals)))
                    .collect();
                let key_of = |c: &Rc<str>| -> (bool, f64) {
                    let s = score[c];
                    (s.is_none(), s.unwrap_or(0.0))
                };
                let cmp = |a: &Rc<str>, b: &Rc<str>| {
                    let (ka, kb) = (key_of(a), key_of(b));
                    ka.0.cmp(&kb.0)
                        .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
                };
                let mut sorted = order.clone();
                if is_str(o.get("order"), "descending") {
                    sorted.sort_by(|a, b| cmp(b, a));
                } else {
                    sorted.sort_by(cmp);
                }
                return Some(sorted);
            }
            _ => {}
        }
        None
    }

    // 坐标轴

    fn axis(&self, key: &str, rows: &[Row]) -> Option<Axis> {
        let Some(e) = self.enc(key) else {
            let mut a = Axis::new(Kind::Category, String::new());
            a.categories = vec![Rc::from("")];
            a.show = false;
            a.grid = false;
            return Some(a);
        };
        let stype = e.scale.get("type");
        check(match stype {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => SCALE_TYPES.contains(&s.as_str()),
            _ => false,
        })?;
        check(!truthy(e.scale.get("reverse")))?;
        let mut axis = Axis::new(Kind::Linear, e.title.clone());
        let log = is_str(stype, "log");
        if e.discrete() {
            axis.kind = Kind::Category;
            axis.categories = self.categories(e, key, rows)?;
            axis.reversed = key == "y";
            axis.grid = false;
        } else if e.kind == "temporal" {
            axis.kind = Kind::Time;
        } else {
            axis.kind = if log { Kind::Log } else { Kind::Linear };
            if e.bin.is_none() && axis.kind == Kind::Linear {
                axis.zero = !matches!(e.scale.get("zero"), Some(Value::Bool(false)));
                axis.nice = !matches!(e.scale.get("nice"), Some(Value::Bool(false)));
            }
        }
        check(!log || e.kind == "quantitative")?;
        let dom = e.scale.get("domain").filter(|v| !v.is_null());
        if !e.discrete()
            && let Some(dom) = dom
        {
            let Value::Array(items) = dom else {
                return None;
            };
            check(items.len() == 2)?;
            let (Val::Num(lo), Val::Num(hi)) = (e.convert(&items[0])?, e.convert(&items[1])?)
            else {
                return None;
            };
            check(lo < hi)?;
            for r in rows {
                match r.get(key) {
                    Val::Range(a, b) => check(lo - 1e-9 <= *a && *b <= hi + 1e-9)?,
                    Val::Num(v) => check(lo - 1e-9 <= *v && *v <= hi + 1e-9)?,
                    _ => {}
                }
            }
            axis.domain = Some((lo, hi));
        }
        match &e.axis {
            AxisSpec::Hidden => {
                axis.show = false;
                axis.grid = false;
                axis.title = String::new();
            }
            AxisSpec::Dict(a) => {
                if matches!(a.get("grid"), Some(Value::Bool(false))) {
                    axis.grid = false;
                }
                if matches!(a.get("labels"), Some(Value::Bool(false))) {
                    axis.show = false;
                }
                if let Some(Value::String(f)) = a.get("format")
                    && f.ends_with('%')
                {
                    axis.percent = true;
                }
            }
            AxisSpec::Other => {}
        }
        Some(axis)
    }

    // 构造图表

    fn build(&self) -> Option<Figure> {
        let mut rows = self.rows()?;
        if self.mark == "arc" {
            return self.arc(rows).map(Figure::Pie);
        }
        check(!self.has("theta"))?;
        match self.mark.as_str() {
            "point" | "circle" | "square" => self.points(rows),
            "line" => self.line(rows),
            "area" => self.area(&mut rows),
            "bar" => self.bar(&mut rows),
            _ => self.rect(rows),
        }
        .map(Figure::Cartesian)
    }

    fn tip_encs(&self) -> Option<Encs> {
        match &self.tooltips {
            Tooltips::Off => None,
            Tooltips::List(l) if !l.is_empty() => Some(Rc::new(l.clone())),
            Tooltips::List(_) | Tooltips::Fields => {
                let mut out: Vec<Rc<Enc>> = Vec::new();
                let mut titles: HashSet<String> = HashSet::new();
                for key in [
                    "x", "y", "xOffset", "yOffset", "color", "theta", "size", "detail",
                ] {
                    if let Some(e) = self.enc(key)
                        && !e.is_const()
                        && titles.insert(e.title.clone())
                    {
                        out.push(e.clone());
                    }
                }
                Some(Rc::new(out))
            }
        }
    }

    fn cartesian(&self, x: Axis, y: Axis, layers: Vec<Layer>, colors: Colors) -> Cartesian {
        Cartesian {
            width: self.w,
            height: self.h,
            x,
            y,
            layers,
            title: self.title.clone(),
            legend: colors.legend,
            legend_title: colors.legend_title,
            colorbar: colors.colorbar,
        }
    }

    fn const_opacity(&self, default: f64) -> f64 {
        let value: Option<Value> = match self.enc("opacity") {
            Some(e) => e.constant.clone(),
            None => Some(
                self.props
                    .get("opacity")
                    .cloned()
                    .unwrap_or_else(|| Value::from(default)),
            ),
        };
        match finite(value.as_ref()) {
            Some(v) => py_min(1.0, py_max(0.0, v)),
            None => default,
        }
    }

    /// 去掉连续轴上缺失值的行。
    fn require_xy(&self, rows: Vec<Row>) -> Vec<Row> {
        rows.into_iter()
            .filter(|r| {
                ["x", "y"].iter().all(|key| match self.enc(key) {
                    Some(e) => e.discrete() || !r.get(key).is_none(),
                    None => true,
                })
            })
            .collect()
    }

    fn pos(axis: &Axis, v: &Val) -> Val {
        if axis.kind == Kind::Category
            && axis.categories.len() == 1
            && axis.categories[0].is_empty()
            && !axis.show
        {
            return Val::Str(Rc::from(""));
        }
        v.clone()
    }

    fn colors(
        &self,
        enc: Option<&Rc<Enc>>,
        rows: &[Row],
        legend_kind: LegendKind,
    ) -> Option<Colors> {
        Colors::new(self, enc, rows, legend_kind)
    }

    fn points(&self, rows: Vec<Row>) -> Option<Cartesian> {
        let rows = self.require_xy(rows);
        let x = self.axis("x", &rows)?;
        let y = self.axis("y", &rows)?;
        let colors = self.colors(self.enc("color"), &rows, LegendKind::Point)?;
        let xs: Vec<Val> = rows.iter().map(|r| Self::pos(&x, r.get("x"))).collect();
        let ys: Vec<Val> = rows.iter().map(|r| Self::pos(&y, r.get("y"))).collect();
        let aggregated = self
            .encs
            .iter()
            .any(|(_, e)| e.aggregate.as_deref().is_some_and(|a| !a.is_empty()));
        let filled = match self.props.get("filled") {
            None => self.mark != "point",
            v => truthy(v),
        };
        let opacity = self.const_opacity(if aggregated { 1.0 } else { 0.7 });
        let area = finite(self.props.get("size")).unwrap_or(30.0);
        let mut pts = Points::new(Rc::new(xs), Rc::new(ys), colors.const_color.clone());
        pts.filled = filled;
        pts.opacity = opacity;
        pts.size = 2.0 * sqrt_checked(area / std::f64::consts::PI);
        pts.symbol = if self.mark == "square" {
            "square".into()
        } else {
            "circle".into()
        };
        if colors.kind != ColorKind::Const {
            pts.colors = Some(rows.iter().map(|r| colors.of(r)).collect());
        }
        if let Some(se) = self.enc("size") {
            if let Some(c) = se.constant.as_ref().and_then(|c| finite(Some(c))) {
                pts.size = 2.0 * sqrt_checked(c / std::f64::consts::PI);
            } else {
                let vals: Vec<Option<f64>> = rows.iter().map(|r| r.num("size")).collect();
                let top = vals.iter().flatten().fold(None, |m: Option<f64>, v| {
                    Some(m.map_or(*v, |m| if *v > m { *v } else { m }))
                });
                let top = top.unwrap_or(0.0);
                pts.sizes = Some(
                    vals.iter()
                        .map(|v| match v {
                            Some(v) if *v >= 0.0 => {
                                let f = if top > 0.0 { v / top } else { 0.0 };
                                2.0 * sqrt_checked((9.0 + 352.0 * f) / std::f64::consts::PI)
                            }
                            _ => 0.0,
                        })
                        .collect(),
                );
            }
        }
        if let Some(encs) = self.tip_encs() {
            let rows = Rc::new(rows);
            pts.tip = Some(Rc::new(move |i, tr| tip_of(&rows[i], Some(&encs), tr)));
        }
        Some(self.cartesian(x, y, vec![Layer::Points(pts)], colors))
    }

    /// 按颜色和 `detail` 分组，组的顺序按颜色分类的顺序。
    fn groups(&self, rows: &[Row], colors: &Colors) -> Vec<(Option<Rc<str>>, Vec<usize>)> {
        let mut keys: Vec<(Option<Rc<str>>, String)> = Vec::new();
        let mut members: HashMap<(Option<Rc<str>>, String), Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            let label = if colors.kind == ColorKind::Cat {
                match r.get("color") {
                    Val::Str(s) => Some(s.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let key = (label, r.get("detail").key());
            if !members.contains_key(&key) {
                keys.push(key.clone());
            }
            members.entry(key).or_default().push(i);
        }
        let rank: HashMap<&Rc<str>, usize> = colors
            .domain
            .iter()
            .enumerate()
            .map(|(i, c)| (c, i))
            .collect();
        let rank_of = |k: &(Option<Rc<str>>, String)| -> i64 {
            k.0.as_ref()
                .and_then(|c| rank.get(c))
                .map_or(-1, |r| *r as i64)
        };
        keys.sort_by_key(|k| rank_of(k));
        keys.into_iter()
            .map(|k| (k.0.clone(), members.remove(&k).unwrap_or_default()))
            .collect()
    }

    fn sort_by_x(&self, x: &Axis, rows: &[Row], group: &mut [usize]) {
        if x.kind == Kind::Category {
            let index: HashMap<&Rc<str>, usize> = x
                .categories
                .iter()
                .enumerate()
                .map(|(i, c)| (c, i))
                .collect();
            group.sort_by_key(|i| match rows[*i].get("x") {
                Val::Str(s) => index.get(s).copied().unwrap_or(0),
                _ => 0,
            });
            return;
        }
        let key = |i: &usize| -> (f64, f64) {
            match rows[*i].get("x") {
                Val::Num(v) => (*v, 0.0),
                Val::Range(a, b) => (*a, *b),
                _ => {
                    bail();
                    (0.0, 0.0)
                }
            }
        };
        group.sort_by(|a, b| {
            let (ka, kb) = (key(a), key(b));
            ka.0.partial_cmp(&kb.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
        });
    }

    fn line(&self, rows: Vec<Row>) -> Option<Cartesian> {
        check(self.has("x") && self.has("y"))?;
        let rows = self.require_xy(rows);
        let x = self.axis("x", &rows)?;
        let y = self.axis("y", &rows)?;
        let ce = self.enc("color");
        check(ce.is_none_or(|c| c.is_const() || c.discrete()))?;
        let colors = self.colors(ce, &rows, LegendKind::Line)?;
        let width = finite(self.props.get("strokeWidth")).unwrap_or(2.0);
        let dash_text = match self.props.get("strokeDash") {
            Some(Value::Array(a)) if a.iter().all(|v| finite(Some(v)).is_some()) => Some(
                a.iter()
                    .map(|v| fmt_g(as_num(v).unwrap_or(0.0), 6))
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        };
        let marker = match self.props.get("point") {
            Some(Value::Bool(true)) | Some(Value::Object(_)) => 6.0,
            _ => 0.0,
        };
        let step = match self.props.get("interpolate") {
            Some(Value::String(s)) => match s.as_str() {
                "step" => Some("hvh".to_string()),
                "step-after" => Some("hv".to_string()),
                "step-before" => Some("vh".to_string()),
                _ => None,
            },
            _ => None,
        };
        let encs = self.tip_encs();
        let mut layers = Vec::new();
        for (label, mut group) in self.groups(&rows, &colors) {
            self.sort_by_x(&x, &rows, &mut group);
            let color = match &label {
                Some(l) => colors
                    .map
                    .get(l)
                    .cloned()
                    .unwrap_or_else(|| colors.const_color.clone()),
                None => colors.const_color.clone(),
            };
            let sub: Vec<Row> = group.iter().map(|i| rows[*i].clone()).collect();
            let mut lay = Line {
                xs: Rc::new(sub.iter().map(|r| r.get("x").clone()).collect()),
                ys: Rc::new(sub.iter().map(|r| r.get("y").clone()).collect()),
                color,
                width,
                dash: dash_text.clone(),
                opacity: self.const_opacity(1.0),
                step: step.clone(),
                marker,
                tip: None,
            };
            if let Some(encs) = &encs {
                let (sub, encs) = (Rc::new(sub), encs.clone());
                lay.tip = Some(Rc::new(move |i, tr| tip_of(&sub[i], Some(&encs), tr)));
            }
            layers.push(Layer::Line(lay));
        }
        Some(self.cartesian(x, y, layers, colors))
    }

    /// 堆叠方式：`zero`、`normalize` 或 `none`。
    fn stack_mode(&self, value_key: &str, grouped: bool) -> Option<&'static str> {
        let e = match self.enc(value_key) {
            Some(e) if e.has_stack => e,
            _ => return Some(if grouped { "zero" } else { "none" }),
        };
        match &e.stack {
            Value::Null | Value::Bool(false) => Some("none"),
            Value::Bool(true) => Some("zero"),
            Value::String(s) if s == "zero" => Some("zero"),
            Value::String(s) if s == "normalize" => Some("normalize"),
            _ => None,
        }
    }

    fn area(&self, rows: &mut Vec<Row>) -> Option<Cartesian> {
        check(self.has("x") && self.has("y"))?;
        check(
            matches!(self.props.get("orient"), None | Some(Value::Null))
                || is_str(self.props.get("orient"), "vertical"),
        )?;
        let ye = self.enc("y")?;
        check(ye.kind == "quantitative" && ye.bin.is_none())?;
        let mut work = self.require_xy(std::mem::take(rows));
        let ce = self.enc("color");
        check(ce.is_none_or(|c| c.is_const() || c.discrete()))?;
        let stacked_by = ce.is_some_and(|c| !c.is_const()) || self.has("detail");
        let mode = self.stack_mode("y", stacked_by)?;
        let x = self.axis("x", &work)?;
        let colors = self.colors(ce, &work, LegendKind::Rect)?;
        let groups = self.groups(&work, &colors);
        if mode != "none" {
            let mut totals: HashMap<String, f64> = HashMap::new();
            for (_, g) in &groups {
                for i in g {
                    let r = &work[*i];
                    *totals.entry(r.get("x").key()).or_insert(0.0) += r.num("y").unwrap_or(0.0);
                }
            }
            let mut acc: HashMap<String, f64> = HashMap::new();
            for (_, g) in &groups {
                for i in g {
                    let k = work[*i].get("x").key();
                    let mut v = work[*i].num("y").unwrap_or(0.0);
                    if mode == "normalize" {
                        let t = totals[&k];
                        v = if t != 0.0 { v / t } else { 0.0 };
                    }
                    let base = acc.get(&k).copied().unwrap_or(0.0);
                    work[*i].base = Some(base);
                    work[*i].top = Some(base + v);
                    acc.insert(k, base + v);
                }
            }
        }
        let shifted: Vec<Row> = work
            .iter()
            .map(|r| {
                let mut r = r.clone();
                if let Some(t) = r.top {
                    r.v.insert("y".into(), Val::Num(t));
                }
                r
            })
            .collect();
        let mut y = self.axis("y", &shifted)?;
        if mode == "normalize" {
            y.percent = true;
        }
        let encs = self.tip_encs();
        let opacity = self.const_opacity(if mode != "none" || groups.len() == 1 {
            0.7
        } else {
            0.5
        });
        let mut layers = Vec::new();
        for (label, mut group) in groups {
            self.sort_by_x(&x, &work, &mut group);
            let color = match &label {
                Some(l) => colors
                    .map
                    .get(l)
                    .cloned()
                    .unwrap_or_else(|| colors.const_color.clone()),
                None => colors.const_color.clone(),
            };
            let sub: Vec<Row> = group.iter().map(|i| work[*i].clone()).collect();
            let tops: Vec<Val> = sub
                .iter()
                .map(|r| match r.top {
                    Some(t) => Val::Num(t),
                    None => r.get("y").clone(),
                })
                .collect();
            let bases: Option<Vals> = (mode != "none").then(|| {
                Rc::new(
                    sub.iter()
                        .map(|r| Val::Num(r.base.unwrap_or(0.0)))
                        .collect::<Vec<_>>(),
                )
            });
            let mut lay = Area {
                xs: Rc::new(sub.iter().map(|r| r.get("x").clone()).collect()),
                ys: Rc::new(tops),
                color,
                bases,
                opacity,
                line: truthy(self.props.get("line")),
                line_color: None,
                tip: None,
            };
            if let Some(encs) = &encs {
                let (sub, encs) = (Rc::new(sub), encs.clone());
                lay.tip = Some(Rc::new(move |i, tr| tip_of(&sub[i], Some(&encs), tr)));
            }
            layers.push(Layer::Area(lay));
        }
        Some(self.cartesian(x, y, layers, colors))
    }

    fn bar(&self, rows: &mut Vec<Row>) -> Option<Cartesian> {
        let (xe, ye) = (self.enc("x"), self.enc("y"));
        check(xe.is_some() || ye.is_some())?;
        let continuous =
            |e: Option<&Rc<Enc>>| e.is_some_and(|e| e.kind == "quantitative" && e.bin.is_none());
        let (band, value) = if continuous(ye) && !continuous(xe) {
            ("x", "y")
        } else if continuous(xe) && !continuous(ye) {
            ("y", "x")
        } else if continuous(xe) && continuous(ye) {
            ("x", "y")
        } else {
            return None;
        };
        let want = if band == "x" {
            "vertical"
        } else {
            "horizontal"
        };
        check(
            matches!(self.props.get("orient"), None | Some(Value::Null))
                || is_str(self.props.get("orient"), want),
        )?;
        let mut rows = self.require_xy(std::mem::take(rows));
        let ce = self.enc("color");
        let offset_key = if band == "x" { "xOffset" } else { "yOffset" };
        check(!self.has(if band == "x" { "yOffset" } else { "xOffset" }))?;
        let oe = self.enc(offset_key);
        check(oe.is_none_or(|e| e.discrete()))?;
        let colors = self.colors(ce, &rows, LegendKind::Rect)?;
        let band_axis_src = self.axis(band, &rows)?;
        let mut band_axis = band_axis_src;
        let be = self.enc(band);
        let stacked_by = ce.is_some_and(|c| !c.is_const()) || self.has("detail");
        let mode = if oe.is_some() {
            "none"
        } else {
            self.stack_mode(value, true)?
        };
        check(
            !(mode != "none"
                && self
                    .enc(value)
                    .is_some_and(|e| is_str(e.scale.get("type"), "log"))),
        )?;
        let rank: HashMap<&Rc<str>, usize> = colors
            .domain
            .iter()
            .enumerate()
            .map(|(i, c)| (c, i))
            .collect();
        let mut ordered: Vec<usize> = (0..rows.len()).collect();
        ordered.sort_by_key(|i| match rows[*i].get("color") {
            Val::Str(s) => rank.get(s).map_or(-1, |r| *r as i64),
            _ => -1,
        });
        if mode != "none" {
            let mut totals: HashMap<String, f64> = HashMap::new();
            for r in &rows {
                *totals.entry(r.get(band).key()).or_insert(0.0) +=
                    r.num(value).unwrap_or(0.0).abs();
            }
            let mut pos: HashMap<String, f64> = HashMap::new();
            let mut neg: HashMap<String, f64> = HashMap::new();
            for &i in &ordered {
                let k = rows[i].get(band).key();
                let mut v = rows[i].num(value).unwrap_or(0.0);
                if mode == "normalize" {
                    let t = totals[&k];
                    v = if t != 0.0 { v / t } else { 0.0 };
                }
                let acc = if v >= 0.0 { &mut pos } else { &mut neg };
                let base = acc.get(&k).copied().unwrap_or(0.0);
                rows[i].base = Some(base);
                rows[i].top = Some(base + v);
                acc.insert(k, base + v);
            }
        }
        let value_rows: Vec<Row> = if mode != "none" {
            rows.iter()
                .map(|r| {
                    let mut r = r.clone();
                    if let Some(t) = r.top {
                        r.v.insert(value.to_string(), Val::Num(t));
                    }
                    r
                })
                .collect()
        } else {
            rows.clone()
        };
        let mut value_axis = self.axis(value, &value_rows)?;
        if mode == "normalize" {
            value_axis.percent = true;
            value_axis.domain = None;
        }
        if band_axis.kind == Kind::Time {
            band_axis.pad = 0.0;
        }
        let binned = be.is_some_and(|e| e.bin.is_some());
        let encs = self.tip_encs();
        let offsets: Vec<Option<Rc<str>>> = match oe {
            Some(oe) => self
                .categories(oe, offset_key, &rows)?
                .into_iter()
                .map(Some)
                .collect(),
            None => vec![None],
        };
        let overlay = mode == "none" && oe.is_none() && stacked_by;
        let opacity = self.const_opacity(if overlay { 0.7 } else { 1.0 });
        let mut layers = Vec::new();
        for (slot, off) in offsets.iter().enumerate() {
            let mut bars = Bars::new(colors.const_color.clone(), band == "y", opacity);
            bars.slot = slot;
            bars.slots = offsets.len();
            bars.gap = if binned { 0.0 } else { 0.15 };
            for &i in &ordered {
                let r = &rows[i];
                if let Some(off) = off {
                    match r.get(offset_key) {
                        Val::Str(s) if s == off => {}
                        _ => continue,
                    }
                }
                let p = Self::pos(&band_axis, r.get(band));
                let v = match r.top {
                    Some(t) => Val::Num(t),
                    None => r.get(value).clone(),
                };
                let (Some(v), false) = (v.num(), p.is_none()) else {
                    continue;
                };
                let tip = tip_of(r, encs.as_ref(), self.tr);
                let mut bar = Bar::new(p.clone(), v, tip);
                bar.base = r.base.unwrap_or(0.0);
                bar.color = Some(colors.of(r));
                if let Val::Range(a, b) = p {
                    bar.pos = Val::None;
                    bar.lo = Some(a);
                    bar.hi = Some(b);
                }
                bars.bars.push(bar);
            }
            layers.push(Layer::Bars(bars));
        }
        let (x, y) = if band == "x" {
            (band_axis, value_axis)
        } else {
            (value_axis, band_axis)
        };
        Some(self.cartesian(x, y, layers, colors))
    }

    fn rect(&self, rows: Vec<Row>) -> Option<Cartesian> {
        for key in ["x", "y"] {
            if let Some(e) = self.enc(key) {
                check(e.discrete() || e.bin.is_some())?;
            }
        }
        let mut x = self.axis("x", &rows)?;
        let mut y = self.axis("y", &rows)?;
        x.grid = false;
        y.grid = false;
        if y.kind == Kind::Linear {
            y.reversed = false;
        }
        let colors = self.colors(self.enc("color"), &rows, LegendKind::Rect)?;
        let encs = self.tip_encs();
        let mut cells = Vec::new();
        for r in &rows {
            let (cx, cy) = (Self::pos(&x, r.get("x")), Self::pos(&y, r.get("y")));
            if cx.is_none() || cy.is_none() {
                continue;
            }
            if colors.kind == ColorKind::Seq && r.get("color").is_none() {
                continue;
            }
            cells.push(Cell {
                x: cx,
                y: cy,
                color: colors.of(r),
                tip: tip_of(r, encs.as_ref(), self.tr),
            });
        }
        Some(self.cartesian(x, y, vec![Layer::Cells(cells)], colors))
    }

    fn arc(&self, rows: Vec<Row>) -> Option<Pie> {
        let te = self.enc("theta")?;
        check(te.kind == "quantitative" && te.bin.is_none())?;
        check(!self.has("x") && !self.has("y"))?;
        let ce = self.enc("color");
        check(ce.is_none_or(|c| c.is_const() || c.discrete()))?;
        let colors = self.colors(ce, &rows, LegendKind::Rect)?;
        let rank: HashMap<&Rc<str>, usize> = colors
            .domain
            .iter()
            .enumerate()
            .map(|(i, c)| (c, i))
            .collect();
        let mut ordered: Vec<&Row> = rows.iter().collect();
        ordered.sort_by_key(|r| match r.get("color") {
            Val::Str(s) => rank.get(s).map_or(-1, |r| *r as i64),
            _ => -1,
        });
        let ordered: Vec<&Row> = ordered
            .into_iter()
            .filter(|r| r.num("theta").is_some_and(|t| t > 0.0))
            .collect();
        check(!ordered.is_empty())?;
        let encs = self.tip_encs();
        let config = obj_or_empty(self.spec.get("config"))?;
        let view = obj_or_empty(config.get("view"))?;
        let w0 = finite(self.spec.get("width")).or_else(|| match view.get("continuousWidth") {
            None => Some(200.0),
            v => finite(v),
        });
        let h0 = finite(self.spec.get("height")).or_else(|| match view.get("continuousHeight") {
            None => Some(200.0),
            v => finite(v),
        });
        let radius = match (w0, h0) {
            (Some(w), Some(h)) => py_min(w, h) / 2.0,
            _ => 100.0,
        };
        let hole = match finite(self.props.get("innerRadius").or(Some(&Value::from(0)))) {
            Some(inner) if radius > 0.0 => py_min(0.9, py_max(0.0, inner / radius)),
            _ => 0.0,
        };
        Some(Pie {
            width: self.w,
            height: self.h,
            values: ordered
                .iter()
                .map(|r| r.num("theta").unwrap_or(0.0))
                .collect(),
            colors: ordered.iter().map(|r| colors.of(r)).collect(),
            tips: ordered
                .iter()
                .map(|r| tip_of(r, encs.as_ref(), self.tr))
                .collect(),
            hole,
            clockwise: true,
            start: 0.0,
            percent_labels: false,
            title: self.title.clone(),
            legend: colors.legend.clone(),
            legend_title: colors.legend_title.clone(),
        })
    }
}

fn sqrt_checked(v: f64) -> f64 {
    if v < 0.0 || v.is_nan() {
        bail();
        return 0.0;
    }
    v.sqrt()
}

fn tip_of(row: &Row, encs: Option<&Encs>, tr: &Translate) -> String {
    let Some(encs) = encs else {
        return String::new();
    };
    let mut lines = Vec::new();
    for e in encs.iter() {
        let key = e.channel.as_str();
        if !row.v.contains_key(key) && key.starts_with("tooltip") {
            continue;
        }
        let title = if e.title.is_empty() {
            e.field.clone().unwrap_or_default()
        } else {
            e.title.clone()
        };
        lines.push(tr(
            "detail",
            &[("label", &title), ("value", &e.text(row.get(key)))],
        ));
    }
    lines.join("\n")
}

fn check_params(params: Option<&Value>) -> Option<()> {
    let Some(params) = params.filter(|v| !v.is_null()) else {
        return Some(());
    };
    let Value::Array(list) = params else {
        return None;
    };
    for p in list {
        let p = p.as_object()?;
        let kind = match p.get("select") {
            Some(Value::Object(s)) => s.get("type"),
            s => s,
        };
        check(is_str(kind, "interval") && is_str(p.get("bind"), "scales"))?;
    }
    Some(())
}

fn data_of(spec: &Obj) -> Option<Vec<Value>> {
    let d = spec.get("data")?.as_object()?;
    check(!d.contains_key("url"))?;
    if let Some(fmt) = d.get("format").filter(|v| !v.is_null()) {
        let f = fmt.as_object()?;
        check(f.keys().all(|k| k == "type"))?;
        check(matches!(f.get("type"), None | Some(Value::Null)) || is_str(f.get("type"), "json"))?;
    }
    let values: &Value = if let Some(v) = d.get("values") {
        v
    } else {
        match d.get("name") {
            Some(Value::String(name)) => {
                let sets = obj_or_empty(spec.get("datasets"))?;
                sets.get(name)?
            }
            _ => return None,
        }
    };
    let Value::Array(list) = values else {
        return None;
    };
    Some(
        list.iter()
            .map(|v| match v {
                Value::Object(_) => v.clone(),
                other => {
                    let mut o = Obj::new();
                    o.insert("data".into(), other.clone());
                    Value::Object(o)
                }
            })
            .collect(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorKind {
    Const,
    Cat,
    Seq,
}

/// 颜色通道：固定颜色、分类颜色或连续色阶。
struct Colors {
    kind: ColorKind,
    const_color: String,
    map: HashMap<Rc<str>, String>,
    domain: Vec<Rc<str>>,
    scale: Option<ColorScale>,
    lo: f64,
    hi: f64,
    legend: Vec<LegendItem>,
    legend_title: String,
    colorbar: Option<ColorBar>,
}

impl Colors {
    fn new(
        chart: &VChart,
        enc: Option<&Rc<Enc>>,
        rows: &[Row],
        legend_kind: LegendKind,
    ) -> Option<Colors> {
        let mut c = Colors {
            kind: ColorKind::Const,
            const_color: chart.const_color.clone(),
            map: HashMap::new(),
            domain: Vec::new(),
            scale: None,
            lo: 0.0,
            hi: 0.0,
            legend: Vec::new(),
            legend_title: String::new(),
            colorbar: None,
        };
        let Some(enc) = enc else { return Some(c) };
        if let Some(constant) = &enc.constant {
            c.const_color = parse_color_value(Some(constant))?.0;
            return Some(c);
        }
        let show = enc.legend_shown;
        if enc.discrete() {
            c.kind = ColorKind::Cat;
            c.domain = chart.categories(enc, "color", rows)?;
            let colors = c.categorical(chart, enc, c.domain.len())?;
            for (i, d) in c.domain.iter().enumerate() {
                c.map.insert(d.clone(), colors[i % colors.len()].clone());
            }
            if show {
                c.legend = c
                    .domain
                    .iter()
                    .map(|d| LegendItem::new(d.to_string(), c.map[d].clone(), legend_kind))
                    .collect();
                c.legend_title = enc.title.clone();
            }
            return Some(c);
        }
        check(enc.kind == "quantitative")?;
        c.kind = ColorKind::Seq;
        let vals: Vec<f64> = rows.iter().filter_map(|r| r.num("color")).collect();
        check(!vals.is_empty())?;
        match enc.scale.get("domain") {
            Some(Value::Array(d))
                if d.len() == 2 && d.iter().all(|v| finite(Some(v)).is_some()) =>
            {
                c.lo = as_num(&d[0])?;
                c.hi = as_num(&d[1])?;
            }
            _ => {
                c.lo = vals
                    .iter()
                    .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m });
                c.hi = vals
                    .iter()
                    .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m });
            }
        }
        let rng = enc.scale.get("range");
        let scheme = scheme_of(enc.scale.get("scheme"));
        let mut scale: Option<ColorScale> = None;
        if let Some(Value::Array(r)) = rng
            && r.len() >= 2
        {
            let parsed: Option<Vec<String>> = r
                .iter()
                .map(|v| parse_color_value(Some(v)).map(|c| c.0))
                .collect();
            if let Some(p) = parsed {
                scale = Some(ColorScale::ramp(&p));
            }
        }
        let scale = scale
            .or_else(|| named_scale_value(scheme.as_ref()))
            .or_else(|| stops_scale(rng))
            .or_else(|| {
                named_scale(if chart.mark == "rect" {
                    "ylgnbu"
                } else {
                    "blues"
                })
            })?;
        if show {
            c.colorbar = Some(ColorBar {
                scale: scale.clone(),
                lo: c.lo,
                hi: c.hi,
                title: enc.title.clone(),
            });
        }
        c.scale = Some(scale);
        Some(c)
    }

    fn categorical(&self, chart: &VChart, enc: &Enc, n: usize) -> Option<Vec<String>> {
        let _ = self;
        if let Some(Value::Array(r)) = enc.scale.get("range")
            && !r.is_empty()
        {
            let parsed: Option<Vec<String>> = r
                .iter()
                .map(|v| parse_color_value(Some(v)).map(|c| c.0))
                .collect();
            return parsed;
        }
        let scheme = scheme_of(enc.scale.get("scheme"));
        if let Some(Value::String(s)) = &scheme {
            if let Some(list) = categorical(&s.to_lowercase()) {
                return Some(list);
            }
            if let Some(ramp) = named_scale(s) {
                let d = (n.max(1) - 1).max(1) as f64;
                return Some(
                    (0..n)
                        .map(|i| ramp.at(0.25 + 0.75 * i as f64 / d))
                        .collect(),
                );
            }
        }
        if enc.kind == "ordinal" {
            let ramp = named_scale("blues")?;
            let d = (n.max(1) - 1).max(1) as f64;
            return Some((0..n).map(|i| ramp.at(0.3 + 0.7 * i as f64 / d)).collect());
        }
        Some(chart.palette.clone())
    }

    fn of(&self, row: &Row) -> String {
        match self.kind {
            ColorKind::Cat => match row.get("color") {
                Val::Str(s) => self
                    .map
                    .get(s)
                    .cloned()
                    .unwrap_or_else(|| self.const_color.clone()),
                _ => self.const_color.clone(),
            },
            ColorKind::Seq => match row.get("color") {
                Val::Num(v) => {
                    let span = self.hi - self.lo;
                    match &self.scale {
                        Some(s) => s.at(if span > 0.0 {
                            (v - self.lo) / span
                        } else {
                            0.5
                        }),
                        None => self.const_color.clone(),
                    }
                }
                _ => self.const_color.clone(),
            },
            ColorKind::Const => self.const_color.clone(),
        }
    }
}

fn scheme_of(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::Object(o)) => o.get("name").cloned(),
        Some(v) => Some(v.clone()),
        None => None,
    }
}
