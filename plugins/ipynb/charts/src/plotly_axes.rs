//! 生成直角坐标系中的图层。

use crate::Translate;
use crate::plotly_values::*;
use crate::py::*;
use crate::scales::format_value;
use crate::shapes::*;
use crate::svg::parse_color_value;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn hist_label(func: &str) -> Option<&'static str> {
    Some(match func {
        "count" => "hist.count",
        "sum" => "hist.sum",
        "avg" => "hist.avg",
        "min" => "hist.min",
        "max" => "hist.max",
        _ => return None,
    })
}

/// 一条直角坐标系上的轨迹及其在两个轴上的原始数据。
pub(crate) struct Trace<'a> {
    pub index: usize,
    pub kind: &'a str,
    pub t: &'a Obj,
    pub x: Option<Arr<'a>>,
    pub y: Option<Arr<'a>>,
    pub horizontal: bool,
    pub n: usize,
    pub name: String,
}

fn take<'a>(a: Arr<'a>, n: usize) -> Arr<'a> {
    match a {
        Cow::Borrowed(s) => Cow::Borrowed(&s[..n.min(s.len())]),
        Cow::Owned(mut v) => {
            v.truncate(n);
            Cow::Owned(v)
        }
    }
}

pub(crate) fn steps(start: Option<&Value>, step: Option<&Value>, n: usize) -> Vec<Value> {
    let s = finite(start).unwrap_or(0.0);
    let d = finite(step).unwrap_or(1.0);
    (0..n).map(|i| Value::from(s + d * i as f64)).collect()
}

impl<'a> Trace<'a> {
    pub(crate) fn new(index: usize, kind: &'a str, t: &'a Obj, tr: &Translate) -> Trace<'a> {
        let mut x = arr(t.get("x"));
        let mut y = arr(t.get("y"));
        let orient = t.get("orientation");
        let pick_orient = |default: &'static str| -> bool {
            if truthy(orient) {
                is_str(orient, "h")
            } else {
                default == "h"
            }
        };
        let mut horizontal = false;
        if kind == "bar" {
            horizontal = pick_orient(if x.is_some() && y.is_none() { "h" } else { "v" });
        } else if kind == "histogram" {
            horizontal = pick_orient(if y.is_some() && x.is_none() { "h" } else { "v" });
        }
        let mut n = match (&x, &y) {
            (Some(x), _) => x.len(),
            (None, Some(y)) => y.len(),
            _ => 0,
        };
        if matches!(kind, "scatter" | "scattergl" | "bar") {
            if x.is_none()
                && let Some(yv) = &y
            {
                x = Some(Cow::Owned(steps(t.get("x0"), t.get("dx"), yv.len())));
            }
            if y.is_none()
                && let Some(xv) = &x
            {
                y = Some(Cow::Owned(steps(t.get("y0"), t.get("dy"), xv.len())));
            }
            if let (Some(xv), Some(yv)) = (&x, &y) {
                n = xv.len().min(yv.len());
            }
            if x.is_some() && y.is_some() {
                x = x.map(|a| take(a, n));
                y = y.map(|a| take(a, n));
            }
        }
        let name = match t.get("name") {
            Some(Value::String(s)) => s.clone(),
            _ => tr("trace", &[("index", &index.to_string())]),
        };
        Trace {
            index,
            kind,
            t,
            x,
            y,
            horizontal,
            n,
            name,
        }
    }

    /// 该轨迹在某个轴上用于推断类型的数据。值轴返回 `None`。
    pub(crate) fn samples(&self, axis_x: bool) -> Option<Vec<&[Value]>> {
        let side = if axis_x { &self.x } else { &self.y };
        if matches!(self.kind, "scatter" | "scattergl") {
            return Some(side.iter().map(|a| a.as_ref()).collect());
        }
        let band_x = !self.horizontal;
        if axis_x != band_x {
            if self.kind == "histogram"
                && let (Some(x), Some(y)) = (&self.x, &self.y)
            {
                return Some(vec![if axis_x { x.as_ref() } else { y.as_ref() }]);
            }
            return None;
        }
        Some(side.iter().map(|a| a.as_ref()).collect())
    }
}

fn eq_true_or_reversed(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s == "reversed",
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        _ => false,
    }
}

pub(crate) fn axis_of(spec: &Obj, kind: &str) -> Axis {
    let k = match kind {
        "date" => Kind::Time,
        "log" => Kind::Log,
        "category" => Kind::Category,
        _ => Kind::Linear,
    };
    let mut axis = Axis::new(k, plain(spec.get("title")));
    if is_str(spec.get("autorange"), "reversed") {
        axis.reversed = true;
    }
    if let Some(Value::Array(rng)) = spec.get("range")
        && rng.len() == 2
        && !eq_true_or_reversed(spec.get("autorange"))
    {
        let (mut a, mut b) = if kind == "date" {
            (date_of(&rng[0]), date_of(&rng[1]))
        } else {
            (num_of(&rng[0]), num_of(&rng[1]))
        };
        if kind == "log"
            && let (Some(x), Some(y)) = (a, b)
        {
            let (px, py) = (10f64.powf(x), 10f64.powf(y));
            if !px.is_finite() || !py.is_finite() {
                bail();
            }
            (a, b) = (Some(px), Some(py));
        }
        if let (Some(mut a), Some(mut b)) = (a, b)
            && a != b
            && kind != "category"
        {
            if a > b {
                std::mem::swap(&mut a, &mut b);
                axis.reversed = true;
            }
            axis.domain = Some((a, b));
        }
    }
    if matches!(spec.get("visible"), Some(Value::Bool(false))) {
        axis.show = false;
        axis.grid = false;
        axis.title = String::new();
    }
    if matches!(spec.get("showticklabels"), Some(Value::Bool(false))) {
        axis.show = false;
    }
    if matches!(spec.get("showgrid"), Some(Value::Bool(false))) {
        axis.grid = false;
    }
    if let Some(Value::String(fmt)) = spec.get("tickformat")
        && fmt.ends_with('%')
        && kind != "date"
    {
        axis.percent = true;
    }
    axis
}

fn cat_key(c: &str) -> (u8, f64, &str) {
    match num_of(&Value::String(c.to_string())) {
        Some(f) => (0, f, ""),
        None => (1, 0.0, c),
    }
}

fn cmp_key(a: &str, b: &str) -> std::cmp::Ordering {
    let (ka, kb) = (cat_key(a), cat_key(b));
    ka.0.cmp(&kb.0)
        .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
        .then(ka.2.cmp(kb.2))
}

/// 按 `categoryorder` 排列分类，默认为数据中出现的顺序。
pub(crate) fn order_of(
    spec: &Obj,
    seen: &[Rc<str>],
    totals: &HashMap<Rc<str>, f64>,
) -> Vec<Rc<str>> {
    let how = match spec.get("categoryorder") {
        None => "trace".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => String::new(),
    };
    let mut out: Vec<Rc<str>> = seen.to_vec();
    match how.as_str() {
        "category ascending" => out.sort_by(|a, b| cmp_key(a, b)),
        "category descending" => out.sort_by(|a, b| cmp_key(b, a)),
        "total ascending" | "total descending" => {
            let total = |c: &Rc<str>| totals.get(c).copied().unwrap_or(0.0);
            let cmp = |a: &Rc<str>, b: &Rc<str>| {
                total(a)
                    .partial_cmp(&total(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            };
            if how == "total descending" {
                out.sort_by(|a, b| cmp(b, a));
            } else {
                out.sort_by(cmp);
            }
        }
        "array" => {
            let given: Vec<Option<String>> = arr(spec.get("categoryarray"))
                .map(|a| a.iter().map(cat_of).collect())
                .unwrap_or_default();
            let seen_set: HashSet<&Rc<str>> = seen.iter().collect();
            let head: Vec<Rc<str>> = given
                .into_iter()
                .flatten()
                .map(Rc::<str>::from)
                .filter(|c| seen_set.contains(c))
                .collect();
            let head_set: HashSet<&Rc<str>> = head.iter().collect();
            let tail: Vec<Rc<str>> = seen
                .iter()
                .filter(|c| !head_set.contains(c))
                .cloned()
                .collect();
            out = head.clone();
            out.extend(tail);
        }
        _ => {}
    }
    out
}

type BarSpec = (String, Vec<Val>, Option<Vec<Option<f64>>>);

struct BarTrace {
    trace: usize,
    bars: Bars,
    spec: Option<BarSpec>,
}

/// 逐条加入轨迹，生成图层、图例项和分类的出现顺序。
pub(crate) struct Plot<'c, 'a> {
    ctx: &'c mut Ctx<'a>,
    multi: bool,
    kinds: [&'static str; 2],
    layout: &'a Obj,
    layers: Vec<Layer>,
    seen: [Vec<Rc<str>>; 2],
    seen_set: [HashSet<Rc<str>>; 2],
    totals: [HashMap<Rc<str>, f64>; 2],
    markers: bool,
    horizontal_bars: bool,
    bar_traces: Vec<BarTrace>,
    stacks: HashMap<String, (Vals, Vals)>,
    prev_scatter: Option<(Vals, Vals)>,
}

fn is_visible(t: &Obj) -> bool {
    match t.get("visible") {
        None => true,
        Some(Value::Bool(b)) => *b,
        _ => false,
    }
}

#[derive(PartialEq)]
enum Fill {
    Null,
    NoneStr,
    ToZeroY,
    ToNextY,
    Other,
}

fn fill_of(v: Option<&Value>) -> Fill {
    match v {
        None | Some(Value::Null) => Fill::Null,
        Some(Value::String(s)) => match s.as_str() {
            "none" => Fill::NoneStr,
            "tozeroy" => Fill::ToZeroY,
            "tonexty" => Fill::ToNextY,
            _ => Fill::Other,
        },
        Some(_) => Fill::Other,
    }
}

pub(crate) struct Finished {
    pub layers: Vec<Layer>,
    pub seen: [Vec<Rc<str>>; 2],
    pub totals: [HashMap<Rc<str>, f64>; 2],
    pub markers: bool,
    pub horizontal_bars: bool,
}

impl<'c, 'a> Plot<'c, 'a> {
    pub(crate) fn new(
        ctx: &'c mut Ctx<'a>,
        kinds: [&'static str; 2],
        layout: &'a Obj,
        multi: bool,
    ) -> Self {
        Plot {
            ctx,
            multi,
            kinds,
            layout,
            layers: Vec::new(),
            seen: [Vec::new(), Vec::new()],
            seen_set: [HashSet::new(), HashSet::new()],
            totals: [HashMap::new(), HashMap::new()],
            markers: false,
            horizontal_bars: false,
            bar_traces: Vec::new(),
            stacks: HashMap::new(),
            prev_scatter: None,
        }
    }

    pub(crate) fn into_parts(self) -> Finished {
        Finished {
            layers: self.layers,
            seen: self.seen,
            totals: self.totals,
            markers: self.markers,
            horizontal_bars: self.horizontal_bars,
        }
    }

    fn observe(&mut self, axis: usize, values: &[Val], weights: Option<&[Option<f64>]>) {
        if self.kinds[axis] != "category" {
            return;
        }
        for (i, v) in values.iter().enumerate() {
            let Val::Str(s) = v else { continue };
            if self.seen_set[axis].insert(s.clone()) {
                self.seen[axis].push(s.clone());
            }
            if let Some(w) = weights
                && let Some(Some(w)) = w.get(i)
            {
                *self.totals[axis].entry(s.clone()).or_insert(0.0) += w;
            }
        }
    }

    fn legend(&mut self, tr: &Trace, color: &str, kind: LegendKind, dash: Option<String>) {
        if matches!(tr.t.get("showlegend"), Some(Value::Bool(false))) {
            return;
        }
        if self
            .ctx
            .legend
            .iter()
            .any(|i| i.label == tr.name && i.color == color)
        {
            return;
        }
        let mut item = LegendItem::new(tr.name.clone(), color.to_string(), kind);
        item.dash = dash;
        self.ctx.legend.push(item);
    }

    pub(crate) fn add(&mut self, tr: &Trace, pos: usize) -> bool {
        match tr.kind {
            "scatter" | "scattergl" => self.scatter(tr),
            "bar" => self.bar(tr, pos),
            _ => self.histogram(tr, pos),
        }
    }

    fn scatter(&mut self, tr: &Trace) -> bool {
        let t = tr.t;
        let (Some(rx), Some(ry)) = (&tr.x, &tr.y) else {
            return true;
        };
        let xs: Vals = Rc::new(convert_vals(self.kinds[0], rx));
        let ys: Vals = Rc::new(convert_vals(self.kinds[1], ry));
        self.observe(0, &xs, None);
        self.observe(1, &ys, None);
        let stack = t.get("stackgroup").filter(|v| !v.is_null());
        let default_mode = if truthy(stack) || tr.n >= 20 {
            "lines"
        } else {
            "lines+markers"
        };
        let mode_v = t.get("mode");
        let mode = if truthy(mode_v) {
            str_of(mode_v.unwrap_or(&Value::Null))
        } else {
            default_mode.to_string()
        };
        let mode_is_none = if truthy(mode_v) {
            is_str(mode_v, "none")
        } else {
            false
        };
        let parts: HashSet<&str> = mode.split('+').collect();
        let lines = parts.contains("lines");
        let markers = parts.contains("markers");
        if !lines && !markers && !truthy(t.get("fill")) && !truthy(stack) {
            return mode_is_none;
        }
        let Some(marker) = obj_or_empty(t.get("marker")) else {
            return false;
        };
        let Some(line) = obj_or_empty(t.get("line")) else {
            return false;
        };
        let mut color = solid(marker.get("color"))
            .or_else(|| solid(line.get("color")))
            .unwrap_or_else(|| self.ctx.color(tr.index));
        if !lines && !markers {
            color = solid(t.get("fillcolor")).unwrap_or(color);
        }
        let opacity = opacity_of(t.get("opacity")) * opacity_of(marker.get("opacity"));

        let sizes_raw: Option<Vec<Value>> = arr(marker.get("size")).map(|a| a.into_owned());
        let colors_raw: Option<Vec<Value>> = arr(marker.get("color")).map(|a| a.into_owned());
        let (kx, ky) = (self.kinds[0], self.kinds[1]);
        let (gx, gy) = (xs.clone(), ys.clone());
        let get: Rc<dyn Fn(usize) -> Vars> = Rc::new(move |i| {
            let mut v = Vars::default();
            let at = |vals: &Vals| -> Val {
                vals.get(i).cloned().unwrap_or_else(|| {
                    bail();
                    Val::None
                })
            };
            v.set("x", text_of(kx, &at(&gx)));
            v.set("y", text_of(ky, &at(&gy)));
            if let Some(s) = &sizes_raw {
                v.set("marker.size", raw_text(pick(s, i)));
            }
            if let Some(c) = &colors_raw {
                v.set("marker.color", raw_text(pick(c, i)));
            }
            v
        });
        let tip = tipper(
            t,
            &tr.name,
            self.multi,
            vec!["x".into(), "y".into()],
            get,
            HashMap::new(),
        );
        let mut tip_used = false;
        let fill_raw = t.get("fill");
        let mut fill = fill_of(fill_raw);
        let mut top: Vals = ys.clone();
        let bases: Option<Vals> = if stack.is_some() {
            if self.kinds[1] != "linear" || truthy(t.get("groupnorm")) {
                return false;
            }
            let key = str_of(stack.unwrap_or(&Value::Null));
            let prev = self.stacks.get(&key).cloned();
            if let Some(p) = &prev
                && *p.0 != *xs
            {
                return false;
            }
            let base: Vals = match &prev {
                Some(p) => p.1.clone(),
                None => Rc::new(vec![Val::Num(0.0); ys.len()]),
            };
            let new_top: Vec<Val> = base
                .iter()
                .zip(ys.iter())
                .map(|(b, v)| match b {
                    Val::Num(b) => Val::Num(b + v.num().unwrap_or(0.0)),
                    _ => {
                        bail();
                        Val::None
                    }
                })
                .collect();
            top = Rc::new(new_top);
            self.stacks.insert(key, (xs.clone(), top.clone()));
            if !truthy(fill_raw) {
                fill = if prev.is_none() {
                    Fill::ToZeroY
                } else {
                    Fill::ToNextY
                };
            }
            if prev.is_none() { None } else { Some(base) }
        } else {
            let mut b = None;
            if fill == Fill::ToNextY && self.prev_scatter.is_some() {
                let prev = self
                    .prev_scatter
                    .as_ref()
                    .map(|p| (p.0.clone(), p.1.clone()));
                if let Some(p) = prev {
                    if *p.0 != *xs {
                        return false;
                    }
                    b = Some(p.1);
                }
            } else if !matches!(
                fill,
                Fill::Null | Fill::NoneStr | Fill::ToZeroY | Fill::ToNextY
            ) {
                return false;
            }
            b
        };
        self.prev_scatter = Some((xs.clone(), top.clone()));
        if !is_visible(t) {
            self.legend(
                tr,
                &color,
                if lines {
                    LegendKind::Line
                } else {
                    LegendKind::Point
                },
                None,
            );
            return true;
        }
        if matches!(fill, Fill::ToZeroY | Fill::ToNextY) {
            if self.kinds[1] == "category" {
                return false;
            }
            let parsed = parse_color_value(t.get("fillcolor"));
            let fill_color = parsed
                .as_ref()
                .map_or_else(|| color.clone(), |p| p.0.clone());
            let fill_alpha = parsed.as_ref().map_or(0.5, |p| p.1);
            let mut area = Area {
                xs: xs.clone(),
                ys: top.clone(),
                color: fill_color,
                bases,
                opacity: fill_alpha * opacity,
                line: false,
                line_color: None,
                tip: None,
            };
            if !lines && !markers {
                area.tip = tip.clone();
                tip_used = true;
            }
            self.layers.push(Layer::Area(area));
        }
        let dash = dash_of(line.get("dash"));
        if lines {
            let width = finite(line.get("width")).unwrap_or(2.0);
            let step = match line.get("shape") {
                Some(Value::String(s)) if matches!(s.as_str(), "hv" | "vh" | "hvh" | "vhv") => {
                    Some(s.clone())
                }
                _ => None,
            };
            let mut lay = Line {
                xs: xs.clone(),
                ys: top.clone(),
                color: solid(line.get("color")).unwrap_or_else(|| color.clone()),
                width,
                dash: dash.clone(),
                opacity,
                step,
                marker: 0.0,
                tip: None,
            };
            if !markers {
                lay.tip = tip.clone();
                tip_used = true;
            }
            if truthy(t.get("connectgaps")) {
                let keep: Vec<usize> = xs
                    .iter()
                    .zip(top.iter())
                    .enumerate()
                    .filter(|(_, (a, b))| !a.is_none() && !b.is_none())
                    .map(|(i, _)| i)
                    .collect();
                lay.xs = Rc::new(keep.iter().map(|i| xs[*i].clone()).collect());
                lay.ys = Rc::new(keep.iter().map(|i| top[*i].clone()).collect());
                if let Some(f) = lay.tip.take() {
                    lay.tip = Some(Rc::new(move |i, tr| f(keep[i], tr)));
                }
            }
            self.layers.push(Layer::Line(lay));
        }
        if markers {
            self.markers = true;
            let Some(mut pts) = self.points(xs.clone(), top.clone(), marker, &color, opacity)
            else {
                return false;
            };
            pts.tip = if tip_used { None } else { tip };
            self.layers.push(Layer::Points(pts));
        }
        let kind = if lines {
            LegendKind::Line
        } else if markers {
            LegendKind::Point
        } else {
            LegendKind::Rect
        };
        self.legend(tr, &color, kind, dash);
        true
    }

    fn points(
        &mut self,
        xs: Vals,
        ys: Vals,
        marker: &Obj,
        color: &str,
        opacity: f64,
    ) -> Option<Points> {
        let n = xs.len();
        let mut pts = Points::new(xs, ys, color.to_string());
        pts.opacity = opacity;
        let size = marker.get("size");
        if let Some(s) = finite(size) {
            pts.size = s;
        } else if let Some(list) = arr(size) {
            let reference = finite(marker.get("sizeref")).unwrap_or(1.0);
            let smin = finite(marker.get("sizemin")).unwrap_or(0.0);
            let area = is_str(marker.get("sizemode"), "area");
            let mut sizes = Vec::new();
            for v in list.iter() {
                match num_of(v) {
                    Some(f) if f > 0.0 && reference > 0.0 => {
                        let d = if area {
                            (f / reference).sqrt()
                        } else {
                            f / reference
                        };
                        sizes.push(py_max(d, smin));
                    }
                    _ => sizes.push(0.0),
                }
            }
            while sizes.len() < n {
                sizes.push(0.0);
            }
            pts.sizes = Some(sizes);
        }
        if let Some(colors) = arr(marker.get("color")) {
            let mut listed = color_list(&colors);
            if listed.is_none() {
                listed = numeric_colors(marker, &colors, self.ctx, "scatter", false);
            }
            if let Some(mut l) = listed {
                while l.len() < n {
                    l.push(color.to_string());
                }
                pts.colors = Some(l);
            }
        }
        let symbol_v = marker.get("symbol");
        let mut symbol: Option<String> = match symbol_v {
            None => Some("circle".to_string()),
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        };
        const CODES: [&str; 7] = [
            "circle",
            "square",
            "diamond",
            "cross",
            "x",
            "triangle-up",
            "triangle-down",
        ];
        if let Some(f) = finite(symbol_v) {
            let i = f.trunc();
            if (0.0..CODES.len() as f64).contains(&i) {
                symbol = Some(CODES[i as usize].to_string());
            }
        }
        if let Some(mut s) = symbol {
            if let Some(base) = s.strip_suffix("-open") {
                pts.filled = false;
                s = base.to_string();
            }
            pts.symbol = if CODES.contains(&s.as_str()) {
                s
            } else {
                "circle".into()
            };
        }
        Some(pts)
    }

    fn bar(&mut self, tr: &Trace, pos: usize) -> bool {
        let t = tr.t;
        let (Some(rx), Some(ry)) = (&tr.x, &tr.y) else {
            return true;
        };
        if t.get("base").is_some_and(|v| !v.is_null()) {
            return false;
        }
        let band = if tr.horizontal { 1 } else { 0 };
        let (raw_pos, raw_val) = if band == 1 { (ry, rx) } else { (rx, ry) };
        let band_kind = self.kinds[band];
        let pos_vals: Vals = Rc::new(convert_vals(band_kind, raw_pos));
        let vals: Vec<Option<f64>> = raw_val.iter().map(num_of).collect();
        self.observe(band, &pos_vals, Some(&vals));
        let Some(marker) = obj_or_empty(t.get("marker")) else {
            return false;
        };
        let color = solid(marker.get("color")).unwrap_or_else(|| self.ctx.color(tr.index));
        let mut per_bar: Option<Vec<String>> = None;
        if let Some(mc) = arr(marker.get("color")) {
            per_bar = color_list(&mc).filter(|l| !l.is_empty());
            if per_bar.is_none() {
                per_bar = numeric_colors(marker, &mc, self.ctx, "bar", false);
            }
        }
        let value_kind: &'static str = "linear";
        let band_key = if band == 1 { "y" } else { "x" };
        let value_key = if band == 1 { "x" } else { "y" };
        let (gp, gv) = (pos_vals.clone(), vals.clone());
        let get: Rc<dyn Fn(usize) -> Vars> = Rc::new(move |i| {
            let mut v = Vars::default();
            v.set(
                band_key,
                text_of(band_kind, gp.get(i).unwrap_or(&Val::None)),
            );
            let val = gv.get(i).copied().flatten().map_or(Val::None, Val::Num);
            v.set(value_key, text_of(value_kind, &val));
            v
        });
        let tip = tipper(
            t,
            &tr.name,
            self.multi,
            vec!["x".into(), "y".into()],
            get,
            HashMap::new(),
        );
        self.horizontal_bars |= band == 1;
        let mut bars = Bars::new(
            color.clone(),
            band == 1,
            opacity_of(t.get("opacity")) * opacity_of(marker.get("opacity")),
        );
        for (i, (p, v)) in pos_vals.iter().zip(&vals).enumerate() {
            let (false, Some(v)) = (p.is_none(), v) else {
                continue;
            };
            let c = per_bar
                .as_ref()
                .and_then(|l| l.get(i))
                .filter(|c| c.as_str() != "none");
            let mut bar = Bar::new(
                p.clone(),
                *v,
                tip.as_ref().map_or_else(String::new, |f| f(i, self.ctx.tr)),
            );
            bar.color = c.cloned();
            bars.bars.push(bar);
        }
        self.legend(tr, &color, LegendKind::Rect, None);
        self.bar_traces.push(BarTrace {
            trace: pos,
            bars,
            spec: None,
        });
        true
    }

    fn histogram(&mut self, tr: &Trace, pos: usize) -> bool {
        let t = tr.t;
        if !matches!(t.get("histnorm"), None | Some(Value::Null)) && !is_str(t.get("histnorm"), "")
        {
            return false;
        }
        let Some(cumulative) = obj_or_empty(t.get("cumulative")) else {
            return false;
        };
        if truthy(cumulative.get("enabled")) {
            return false;
        }
        let band = if tr.horizontal { 1 } else { 0 };
        let (data, other) = if band == 1 {
            (&tr.y, &tr.x)
        } else {
            (&tr.x, &tr.y)
        };
        let Some(data) = data else { return true };
        let func_v = t.get("histfunc");
        let mut func = if truthy(func_v) {
            match func_v {
                Some(Value::String(s)) => s.clone(),
                _ => return false,
            }
        } else {
            "count".to_string()
        };
        if hist_label(&func).is_none() {
            return false;
        }
        if other.is_none() {
            func = "count".into();
        }
        let kind = self.kinds[band];
        if kind != "linear" && kind != "category" {
            return false;
        }
        let values = convert_vals(kind, data);
        let weights: Option<Vec<Option<f64>>> =
            other.as_ref().map(|o| o.iter().map(num_of).collect());
        let Some(marker) = obj_or_empty(t.get("marker")) else {
            return false;
        };
        let color = solid(marker.get("color")).unwrap_or_else(|| self.ctx.color(tr.index));
        let bars = Bars::new(
            color.clone(),
            band == 1,
            opacity_of(t.get("opacity")) * opacity_of(marker.get("opacity")),
        );
        self.horizontal_bars |= band == 1;
        self.legend(tr, &color, LegendKind::Rect, None);
        self.observe(band, &values, None);
        self.bar_traces.push(BarTrace {
            trace: pos,
            bars,
            spec: Some((func, values, weights)),
        });
        true
    }

    /// 计算直方图分箱，按 `barmode` 堆叠或并列柱子，并加入图层。
    pub(crate) fn finish_bars(&mut self, traces: &[Trace]) -> bool {
        if self.bar_traces.is_empty() {
            return true;
        }
        let layout = self.layout;
        let mode = match layout.get("barmode") {
            v if !truthy(v) => "group".to_string(),
            Some(Value::String(s)) => s.clone(),
            _ => return false,
        };
        if !matches!(mode.as_str(), "group" | "stack" | "relative" | "overlay") {
            return false;
        }
        let hist_only = self
            .bar_traces
            .iter()
            .all(|b| traces[b.trace].kind == "histogram");
        let gap = match finite(layout.get("bargap")) {
            Some(g) if (0.0..1.0).contains(&g) => g,
            _ => {
                if hist_only {
                    0.0
                } else {
                    0.2
                }
            }
        };
        if !self.bin_histograms(traces) {
            return false;
        }
        let group_key = |b: &BarTrace| -> (bool, String) {
            let t = &traces[b.trace];
            let og = t.t.get("offsetgroup");
            if matches!(og, Some(Value::Array(a)) if !a.is_empty())
                || matches!(og, Some(Value::Object(o)) if !o.is_empty())
            {
                bail();
            }
            let key = if truthy(og) {
                repr_of(og.unwrap_or(&Value::Null))
            } else {
                t.index.to_string()
            };
            (b.bars.horizontal, key)
        };
        let mut groups: Vec<(bool, String)> = Vec::new();
        for b in &self.bar_traces {
            let k = group_key(b);
            if !groups.contains(&k) {
                groups.push(k);
            }
        }
        let slots_of = |h: bool| groups.iter().filter(|g| g.0 == h).count();
        let mut sums: HashMap<(bool, String), [f64; 2]> = HashMap::new();
        let bar_traces = std::mem::take(&mut self.bar_traces);
        for mut b in bar_traces {
            b.bars.gap = gap;
            if !(matches!(
                traces[b.trace].t.get("visible"),
                None | Some(Value::Bool(true))
            )) {
                continue;
            }
            if mode == "group" {
                let k = group_key(&b);
                b.bars.slot = groups
                    .iter()
                    .position(|g| *g == k)
                    .map_or(0, |p| groups[..p].iter().filter(|g| g.0 == k.0).count());
                b.bars.slots = slots_of(b.bars.horizontal);
            } else if mode == "stack" || mode == "relative" {
                let horizontal = b.bars.horizontal;
                for bar in &mut b.bars.bars {
                    let pos_key = match bar.lo {
                        None => bar.pos.key(),
                        Some(lo) => Val::Range(lo, bar.hi.unwrap_or(f64::NAN)).key(),
                    };
                    let acc = sums.entry((horizontal, pos_key)).or_insert([0.0, 0.0]);
                    let slot = if mode == "relative" && bar.value < 0.0 {
                        1
                    } else {
                        0
                    };
                    let v = bar.value;
                    bar.base = acc[slot];
                    acc[slot] += v;
                    bar.value = bar.base + v;
                }
            }
            self.layers.push(Layer::Bars(b.bars));
        }
        true
    }

    fn bin_histograms(&mut self, traces: &[Trace]) -> bool {
        let n = self.bar_traces.len();
        for horizontal in [false, true] {
            let group: Vec<usize> = (0..n)
                .filter(|i| {
                    let b = &self.bar_traces[*i];
                    traces[b.trace].kind == "histogram" && b.bars.horizontal == horizontal
                })
                .collect();
            if group.is_empty() {
                continue;
            }
            let band = if horizontal { 1 } else { 0 };
            let band_key = if horizontal { "y" } else { "x" };
            if self.kinds[band] == "category" {
                for &i in &group {
                    let Some((func, values, weights)) = self.bar_traces[i].spec.clone() else {
                        continue;
                    };
                    let keys: Vec<Option<Rc<str>>> = values
                        .iter()
                        .map(|v| match v {
                            Val::Str(s) => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                    let agg = aggregate(&func, &keys, weights.as_deref());
                    let tr_idx = self.bar_traces[i].trace;
                    for (cat, v) in agg {
                        let tip = self.hist_tip(&traces[tr_idx], band_key, &cat, v, &func);
                        self.bar_traces[i]
                            .bars
                            .bars
                            .push(Bar::new(Val::Str(cat), v, tip));
                    }
                }
                continue;
            }
            let mut data: Vec<f64> = Vec::new();
            for &i in &group {
                if let Some((_, values, _)) = &self.bar_traces[i].spec {
                    data.extend(values.iter().filter_map(Val::num));
                }
            }
            if data.is_empty() {
                continue;
            }
            let all: Vec<&Obj> = group
                .iter()
                .map(|i| traces[self.bar_traces[*i].trace].t)
                .collect();
            let Some((start, size, count)) = bins(!horizontal, &data, &all) else {
                return false;
            };
            for &i in &group {
                let Some((func, values, weights)) = self.bar_traces[i].spec.clone() else {
                    continue;
                };
                let mut keyed: Vec<(i64, Option<f64>)> = Vec::new();
                for (idx, v) in values.iter().enumerate() {
                    let Val::Num(v) = v else { continue };
                    let f = ((v - start) / size + 1e-9).floor();
                    if !f.is_finite() {
                        bail();
                        return false;
                    }
                    let k = f as i64;
                    if 0 <= k && k < count {
                        let w = weights.as_ref().and_then(|w| w.get(idx).copied().flatten());
                        keyed.push((k, w));
                    }
                }
                let keys: Vec<Option<i64>> = keyed.iter().map(|(k, _)| Some(*k)).collect();
                let ws: Vec<Option<f64>> = keyed.iter().map(|(_, w)| *w).collect();
                let use_weights = weights.as_ref().is_some_and(|w| !w.is_empty());
                let mut agg = aggregate(&func, &keys, use_weights.then_some(ws.as_slice()));
                agg.sort_by_key(|(k, _)| *k);
                let tr_idx = self.bar_traces[i].trace;
                for (k, v) in agg {
                    let lo = start + k as f64 * size;
                    let hi = start + (k + 1) as f64 * size;
                    let label = format!("[{}, {})", format_value(tidy(lo)), format_value(tidy(hi)));
                    let tip = self.hist_tip(&traces[tr_idx], band_key, &label, v, &func);
                    let mut bar = Bar::new(Val::None, v, tip);
                    bar.lo = Some(lo);
                    bar.hi = Some(hi);
                    self.bar_traces[i].bars.bars.push(bar);
                }
            }
        }
        true
    }

    fn hist_tip(&self, tr: &Trace, band: &str, label: &str, value: f64, func: &str) -> String {
        let other = if band == "x" { "y" } else { "x" };
        let mut values = Vars::default();
        values.set(band, (Raw::Text, label.to_string()));
        values.set(other, (Raw::Num(value), format_value(value)));
        let mut labels = HashMap::new();
        let key = hist_label(func).unwrap_or("hist.count");
        labels.insert(other.to_string(), (self.ctx.tr)(key, &[]));
        let get: Rc<dyn Fn(usize) -> Vars> = Rc::new(move |_| values.clone());
        let tip = tipper(
            tr.t,
            &tr.name,
            self.multi,
            vec![band.to_string(), other.to_string()],
            get,
            labels,
        );
        tip.map_or_else(String::new, |f| f(0, self.ctx.tr))
    }
}
