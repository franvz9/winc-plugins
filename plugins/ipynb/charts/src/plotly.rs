//! 选择 Plotly 图形类型并构建图表。

use crate::Translate;
use crate::plotly_axes::{Plot, Trace, axis_of, order_of, steps};
use crate::plotly_values::*;
use crate::py::*;
use crate::scales::format_value;
use crate::shapes::*;
use crate::svg::parse_color_value;
use serde_json::Value;
use std::collections::HashMap;
use std::rc::Rc;

const EXTRA_AXES: [&str; 9] = [
    "xaxis", "yaxis", "scene", "geo", "mapbox", "map", "polar", "ternary", "smith",
];
const LAYOUT_LISTS: [&str; 5] = ["shapes", "annotations", "images", "updatemenus", "sliders"];

fn is_extra_axis(key: &str) -> bool {
    EXTRA_AXES.iter().any(|n| {
        key.strip_prefix(n)
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
    })
}

fn equals_number(v: &Value, n: f64) -> bool {
    match v {
        Value::Number(x) => x.as_f64() == Some(n),
        Value::Bool(b) => (*b as i64) as f64 == n,
        _ => false,
    }
}

/// 转换 plotly 图表。不支持的内容返回 `None`。
pub(crate) fn convert(
    data: &Value,
    width: u32,
    height: u32,
    palette: Option<&[String]>,
    tr: &Translate,
) -> Option<Figure> {
    let data = data.as_object()?;
    let traces = match data.get("data") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return None,
    };
    let empty = Obj::new();
    let layout = match data.get("layout") {
        Some(Value::Object(o)) => o,
        v if !truthy(v) => &empty,
        _ => return None,
    };
    if truthy(data.get("frames")) {
        return None;
    }
    for (key, value) in layout {
        if is_extra_axis(key) && key != "xaxis" && key != "yaxis" {
            return None;
        }
        if key == "grid" && truthy(Some(value)) {
            return None;
        }
    }
    if LAYOUT_LISTS.iter().any(|k| truthy(layout.get(*k))) || truthy(layout.get("barnorm")) {
        return None;
    }
    for name in ["xaxis", "yaxis"] {
        let ax = obj_or_empty(layout.get(name));
        let ax = ax?;
        match ax.get("domain") {
            None | Some(Value::Null) => {}
            Some(Value::Array(d))
                if d.len() == 2 && equals_number(&d[0], 0.0) && equals_number(&d[1], 1.0) => {}
            _ => return None,
        }
    }
    let w = size_of(layout.get("width"), width);
    let h = size_of(layout.get("height"), height);
    let mut ctx = Ctx::new(layout, palette, tr)?;
    let mut visible: Vec<(usize, &str, &Obj)> = Vec::new();
    for (i, t) in traces.iter().enumerate() {
        let t = t.as_object()?;
        let kind = match t.get("type") {
            None => "scatter",
            Some(Value::String(s)) => s.as_str(),
            _ => return None,
        };
        if !matches!(
            kind,
            "scatter" | "scattergl" | "bar" | "histogram" | "heatmap" | "pie"
        ) {
            return None;
        }
        if t.get("xaxis").is_some() && !is_str(t.get("xaxis"), "x") {
            return None;
        }
        if t.get("yaxis").is_some() && !is_str(t.get("yaxis"), "y") {
            return None;
        }
        for key in ["error_x", "error_y"] {
            if let Some(Value::Object(e)) = t.get(key)
                && !matches!(e.get("visible"), Some(Value::Bool(false)))
                && ["array", "value", "arrayminus"]
                    .iter()
                    .any(|k| e.contains_key(*k))
            {
                return None;
            }
        }
        if matches!(t.get("visible"), Some(Value::Bool(false))) {
            continue;
        }
        visible.push((i, kind, t));
    }
    if visible.is_empty() {
        return None;
    }
    let has = |k: &str| visible.iter().any(|(_, kind, _)| *kind == k);
    if has("pie") {
        if visible.len() != 1 {
            return None;
        }
        return pie(visible[0].2, &ctx, w, h).map(Figure::Pie);
    }
    if has("heatmap") {
        if visible.len() != 1 {
            return None;
        }
        return heatmap(visible[0].2, &mut ctx, w, h).map(Figure::Cartesian);
    }
    cartesian(&visible, &mut ctx, w, h).map(Figure::Cartesian)
}

fn cartesian(visible: &[(usize, &str, &Obj)], ctx: &mut Ctx, w: u32, h: u32) -> Option<Cartesian> {
    let layout = ctx.layout;
    let xs_spec = obj_or_empty(layout.get("xaxis"))?;
    let ys_spec = obj_or_empty(layout.get("yaxis"))?;
    let tr = ctx.tr;
    let traces: Vec<Trace> = visible
        .iter()
        .map(|&(i, k, t)| Trace::new(i, k, t, tr))
        .collect();
    let mut sx: Vec<&[Value]> = Vec::new();
    let mut sy: Vec<&[Value]> = Vec::new();
    for t in &traces {
        if let Some(s) = t.samples(true) {
            sx.extend(s);
        }
        if let Some(s) = t.samples(false) {
            sy.extend(s);
        }
    }
    let xkind = infer(xs_spec, &sx)?;
    let ykind = infer(ys_spec, &sy)?;
    for t in &traces {
        if t.kind == "bar" || t.kind == "histogram" {
            let value_kind = if t.horizontal { xkind } else { ykind };
            if value_kind != "linear" && value_kind != "log" {
                return None;
            }
        }
    }
    let mut xa = axis_of(xs_spec, xkind);
    let mut ya = axis_of(ys_spec, ykind);
    let mut plot = Plot::new(ctx, [xkind, ykind], layout, traces.len() > 1);
    for (pos, t) in traces.iter().enumerate() {
        if !plot.add(t, pos) {
            return None;
        }
    }
    if !plot.finish_bars(&traces) {
        return None;
    }
    let done = plot.into_parts();
    if xkind == "category" {
        xa.categories = order_of(xs_spec, &done.seen[0], &done.totals[0]);
    }
    if ykind == "category" {
        ya.categories = order_of(ys_spec, &done.seen[1], &done.totals[1]);
    }
    xa.pad = if done.horizontal_bars {
        0.05
    } else if done.markers {
        0.04
    } else {
        0.0
    };
    ya.pad = 0.05;
    let eligible = ctx.legend.clone();
    let legend_on = match layout.get("showlegend") {
        None | Some(Value::Null) => eligible.len() > 1,
        v => truthy(v),
    };
    Some(Cartesian {
        width: w,
        height: h,
        x: xa,
        y: ya,
        layers: done.layers,
        title: ctx.title(),
        legend: if legend_on { eligible } else { Vec::new() },
        legend_title: ctx.legend_title()?,
        colorbar: ctx.colorbar.clone(),
    })
}

fn edges(values: &[f64], n: usize) -> Option<Vec<f64>> {
    if values.len() == n + 1 {
        return Some(values.to_vec());
    }
    if values.len() < n || n == 0 {
        return None;
    }
    let vals = &values[..n];
    if n == 1 {
        return Some(vec![vals[0] - 0.5, vals[0] + 0.5]);
    }
    let mids: Vec<f64> = vals.windows(2).map(|w| (w[0] + w[1]) / 2.0).collect();
    let mut out = vec![vals[0] - (mids[0] - vals[0])];
    out.extend(&mids);
    out.push(vals[n - 1] + (vals[n - 1] - mids[mids.len() - 1]));
    Some(out)
}

/// 热力图一个方向上的轴和每格的位置（分类名称或 `(下界, 上界)`）。
fn heat_axis(
    spec: &Obj,
    raw: Option<Arr>,
    n: usize,
    start: Option<&Value>,
    step: Option<&Value>,
) -> Option<(Axis, Vec<Val>)> {
    let raw: Arr = match raw {
        Some(r) => r,
        None => Arr::Owned(steps(start, step, n)),
    };
    let kind = infer(spec, &[&raw])?;
    if kind == "log" {
        return None;
    }
    let mut axis = axis_of(spec, kind);
    axis.grid = false;
    if kind == "category" {
        let labels: Vec<Option<String>> = raw.iter().take(n).map(cat_of).collect();
        if labels.len() < n || labels.iter().any(Option::is_none) {
            return None;
        }
        let labels: Vec<Rc<str>> = labels.into_iter().flatten().map(Rc::from).collect();
        let unique: std::collections::HashSet<&Rc<str>> = labels.iter().collect();
        if unique.len() != n {
            return None;
        }
        axis.categories = labels.clone();
        return Some((axis, labels.into_iter().map(Val::Str).collect()));
    }
    let values = convert_vals(kind, &raw);
    let head: Vec<Option<f64>> = values.iter().take(n + 1).map(Val::num).collect();
    if head.iter().any(Option::is_none) {
        return None;
    }
    let all: Vec<f64> = values.iter().map(|v| v.num().unwrap_or(f64::NAN)).collect();
    let e = edges(&all, n)?;
    if e.windows(2).any(|w| w[1] <= w[0]) {
        return None;
    }
    Some((axis, e.windows(2).map(|w| Val::Range(w[0], w[1])).collect()))
}

fn heatmap(t: &Obj, ctx: &mut Ctx, w: u32, h: u32) -> Option<Cartesian> {
    let z_arr = arr(t.get("z"))?;
    if z_arr.is_empty() || !z_arr.iter().all(Value::is_array) {
        return None;
    }
    let mut z: Vec<Vec<Value>> = z_arr
        .iter()
        .map(|r| r.as_array().cloned().unwrap_or_default())
        .collect();
    if truthy(t.get("transpose")) {
        let width = z.iter().map(Vec::len).max().unwrap_or(0);
        z = (0..width)
            .map(|c| {
                z.iter()
                    .map(|r| r.get(c).cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .collect();
    }
    let rows = z.len();
    let cols = z.iter().map(Vec::len).max().unwrap_or(0);
    if rows * cols > MAX_CELLS || cols == 0 {
        return None;
    }
    let layout = ctx.layout;
    let xspec = obj_or_empty(layout.get("xaxis"))?;
    let yspec = obj_or_empty(layout.get("yaxis"))?;
    let (xa, xpos) = heat_axis(xspec, arr(t.get("x")), cols, t.get("x0"), t.get("dx"))?;
    let (ya, ypos) = heat_axis(yspec, arr(t.get("y")), rows, t.get("y0"), t.get("dy"))?;
    let flat: Vec<Value> = z.iter().flatten().cloned().collect();
    let colors = numeric_colors(t, &flat, ctx, "heatmap", true)?;
    let name = match t.get("name") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let hover = arr(t.get("hovertext")).filter(|a| !a.is_empty());
    let texts: Option<Vec<Value>> = hover.or_else(|| arr(t.get("text"))).map(|a| a.into_owned());
    let mut cells = Vec::new();
    let mut k = 0;
    let xk = if xa.kind == Kind::Time {
        "date"
    } else if xa.kind == Kind::Category {
        "category"
    } else {
        "linear"
    };
    let yk = if ya.kind == Kind::Time {
        "date"
    } else if ya.kind == Kind::Category {
        "category"
    } else {
        "linear"
    };
    for (r, row) in z.iter().enumerate() {
        for (c, xv) in xpos.iter().enumerate() {
            let v = row.get(c);
            let color = if c < row.len() {
                colors.get(k).cloned()
            } else {
                Some("none".to_string())
            };
            if c < row.len() {
                k += 1;
            }
            let Some(color) = color else {
                bail();
                continue;
            };
            let Some(zv) = v.and_then(num_of) else {
                continue;
            };
            if color == "none" {
                continue;
            }
            let yv = &ypos[r];
            let mid = |v: &Val| match v {
                Val::Range(a, b) => Val::Num((a + b) / 2.0),
                other => other.clone(),
            };
            let mut values = Vars::default();
            values.set("x", text_of(xk, &mid(xv)));
            values.set("y", text_of(yk, &mid(yv)));
            values.set("z", text_of("linear", &Val::Num(zv)));
            let text = texts
                .as_ref()
                .filter(|t| !t.is_empty())
                .and_then(|t| t.get(r))
                .and_then(|row| row.as_array())
                .and_then(|row| row.get(c));
            cells.push(Cell {
                x: xv.clone(),
                y: yv.clone(),
                color,
                tip: heat_tip(t, &name, &values, text, ctx.tr),
            });
        }
    }
    Some(Cartesian {
        width: w,
        height: h,
        x: xa,
        y: ya,
        layers: vec![Layer::Cells(cells)],
        title: ctx.title(),
        legend: Vec::new(),
        legend_title: String::new(),
        colorbar: ctx.colorbar.clone(),
    })
}

fn heat_tip(t: &Obj, name: &str, values: &Vars, text: Option<&Value>, tr: &Translate) -> String {
    let text = text.filter(|v| !v.is_null());
    if let Some(Value::String(tpl)) = t.get("hovertemplate")
        && !tpl.is_empty()
    {
        let mut lookup = |key: &str| -> Option<Pair> {
            if let Some(p) = values.get(key) {
                return Some(p.clone());
            }
            if matches!(key, "text" | "hovertext")
                && let Some(v) = text
            {
                return Some((raw_of(v), str_of(v)));
            }
            if matches!(key, "name" | "fullData.name" | "data.name") {
                return Some((Raw::Text, name.to_string()));
            }
            None
        };
        if let Some(done) = template(tpl, &mut lookup) {
            return done;
        }
    }
    let mut lines: Vec<String> = ["x", "y", "z"]
        .iter()
        .filter_map(|k| {
            values
                .get(k)
                .map(|(_, s)| tr("detail", &[("label", k), ("value", s)]))
        })
        .collect();
    if let Some(v) = text
        && !matches!(v, Value::String(s) if s.is_empty())
    {
        lines.push(str_of(v));
    }
    lines.join("\n")
}

// 饼图

fn pie(t: &Obj, ctx: &Ctx, w: u32, h: u32) -> Option<Pie> {
    let labels_arr = arr(t.get("labels"));
    let values_arr = arr(t.get("values"));
    if labels_arr.is_none() && values_arr.is_none() {
        return None;
    }
    let labels_raw: Vec<Value> = match &labels_arr {
        Some(l) => l.to_vec(),
        None => (0..values_arr.as_ref().map_or(0, |v| v.len()))
            .map(|i| Value::String(i.to_string()))
            .collect(),
    };
    let n = match &values_arr {
        None => labels_raw.len(),
        Some(v) => labels_raw.len().min(v.len()),
    };
    let mut order: Vec<String> = Vec::new();
    let mut sums: HashMap<String, f64> = HashMap::new();
    let mut first: HashMap<String, usize> = HashMap::new();
    for i in 0..n {
        let Some(label) = cat_of(&labels_raw[i]) else {
            continue;
        };
        let v = match &values_arr {
            None => Some(1.0),
            Some(vs) => num_of(&vs[i]),
        };
        let Some(v) = v.filter(|v| *v >= 0.0) else {
            continue;
        };
        if !sums.contains_key(&label) {
            order.push(label.clone());
            sums.insert(label.clone(), 0.0);
            first.insert(label.clone(), i);
        }
        *sums.get_mut(&label)? += v;
    }
    order.retain(|l| sums[l] > 0.0);
    if order.is_empty() {
        return None;
    }
    let marker = obj_or_empty(t.get("marker"))?;
    let given = arr(marker.get("colors")).filter(|a| !a.is_empty());
    let way = arr(ctx.layout.get("piecolorway"));
    let way_colors: Vec<String> = way
        .as_ref()
        .map(|w| {
            w.iter()
                .filter_map(|v| parse_color_value(Some(v)).map(|c| c.0))
                .collect()
        })
        .unwrap_or_default();
    let palette = if way_colors.is_empty() {
        ctx.colorway.clone()
    } else {
        way_colors
    };
    let mut colors: HashMap<String, String> = HashMap::new();
    for (k, label) in order.iter().enumerate() {
        let c = given
            .as_ref()
            .and_then(|g| pick(g, first[label]))
            .and_then(|v| parse_color_value(Some(v)));
        colors.insert(
            label.clone(),
            c.map_or_else(|| palette[k % palette.len()].clone(), |c| c.0),
        );
    }
    if !matches!(t.get("sort"), Some(Value::Bool(false))) {
        order.sort_by(|a, b| {
            (-sums[a])
                .partial_cmp(&(-sums[b]))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    let totals: Vec<f64> = order.iter().map(|l| sums[l]).collect();
    let total = py_sum(&totals);
    let mut tips = Vec::new();
    for label in &order {
        let pct = sums[label] / total * 100.0;
        let mut values = Vars::default();
        values.set("label", (Raw::Text, label.clone()));
        values.set("value", (Raw::Num(sums[label]), format_value(sums[label])));
        values.set(
            "percent",
            (Raw::Num(pct / 100.0), format!("{}%", fmt_g(pct, 3))),
        );
        let mut tip = None;
        if let Some(Value::String(tpl)) = t.get("hovertemplate")
            && !tpl.is_empty()
        {
            let mut lookup = |k: &str| values.get(k).cloned();
            tip = template(tpl, &mut lookup);
        }
        tips.push(match tip.filter(|s| !s.is_empty()) {
            Some(s) => s,
            None => format!(
                "{label}\n{} ({}%)",
                format_value(sums[label]),
                fmt_g(pct, 3)
            ),
        });
    }
    let hole = finite(t.get("hole")).unwrap_or(0.0);
    let rotation = finite(t.get("rotation")).unwrap_or(0.0);
    let show_pct = match t.get("textinfo") {
        None => true,
        Some(Value::String(s)) => s.split('+').any(|p| p == "percent"),
        _ => false,
    };
    let show_legend = !matches!(ctx.layout.get("showlegend"), Some(Value::Bool(false)))
        && !matches!(t.get("showlegend"), Some(Value::Bool(false)));
    let legend: Vec<LegendItem> = if show_legend {
        order
            .iter()
            .map(|l| LegendItem::new(l.clone(), colors[l].clone(), LegendKind::Rect))
            .collect()
    } else {
        Vec::new()
    };
    let direction = match t.get("direction") {
        None => "counterclockwise",
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    Some(Pie {
        width: w,
        height: h,
        values: order.iter().map(|l| sums[l]).collect(),
        colors: order.iter().map(|l| colors[l].clone()).collect(),
        tips,
        hole,
        clockwise: direction == "clockwise",
        start: rotation.to_radians(),
        percent_labels: show_pct,
        title: ctx.title(),
        legend,
        legend_title: ctx.legend_title()?,
    })
}
