//! 图表的坐标变换、布局和绘制入口。

use crate::marks::{clip_hotspots, draw_layers, draw_pie};
use crate::py::{bail, py_max, py_min};
use crate::scales::{format_log, format_ticks, linear_ticks, log_ticks, tick_step, time_ticks};
use crate::shapes::*;
use crate::svg::{ellipsize, num, text_width};
use crate::{Chart, Hotspot, Translate};
use std::collections::HashMap;
use std::rc::Rc;

/// 把图表绘制为 SVG。绘图区过小时返回 `None`。
pub(crate) fn draw(fig: Figure, source: &'static str, tr: &Translate) -> Option<Chart> {
    if crate::py::failed() {
        return None;
    }
    let (w, h, result) = match fig {
        Figure::Pie(p) => (p.width, p.height, draw_pie(&p)),
        Figure::Cartesian(mut c) => (c.width, c.height, draw_cartesian(&mut c, tr)),
    };
    let (body, hotspots) = result?;
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" \
         viewBox=\"0 0 {w} {h}\" font-family=\"sans-serif\" font-size=\"{FS_TICK}\">{body}</svg>"
    );
    Some(Chart {
        source,
        svg,
        width: w,
        height: h,
        hotspots,
    })
}

// 坐标映射

/// 把轴上的值映射为像素坐标。`p0` 对应值域下界或第一个分类所在的一端。
pub(crate) struct Map {
    p0: f64,
    pub kind: Kind,
    index: Option<HashMap<Rc<str>, usize>>,
    band: f64,
    a: f64,
    b: f64,
}

impl Map {
    pub(crate) fn new(axis: &Axis, dom: Option<(f64, f64)>, p0: f64, p1: f64) -> Option<Map> {
        let (p0, p1) = if axis.reversed { (p1, p0) } else { (p0, p1) };
        let mut m = Map {
            p0,
            kind: axis.kind,
            index: None,
            band: 0.0,
            a: 0.0,
            b: 0.0,
        };
        if axis.kind == Kind::Category {
            let mut index = HashMap::new();
            for (i, c) in axis.categories.iter().enumerate() {
                index.insert(c.clone(), i);
            }
            m.index = Some(index);
            m.band = (p1 - p0) / axis.categories.len().max(1) as f64;
            return Some(m);
        }
        let (mut lo, mut hi) = dom.unwrap_or((0.0, 1.0));
        if axis.kind == Kind::Log {
            if !(lo > 0.0 && hi > 0.0) {
                bail();
                return None;
            }
            (lo, hi) = (lo.log10(), hi.log10());
        }
        if hi - lo == 0.0 {
            bail();
            return None;
        }
        m.a = (p1 - p0) / (hi - lo);
        m.b = p0 - lo * m.a;
        Some(m)
    }

    pub(crate) fn at(&self, v: &Val) -> Option<f64> {
        if let Some(index) = &self.index {
            return match v {
                Val::Str(s) => index
                    .get(s)
                    .map(|i| self.p0 + (*i as f64 + 0.5) * self.band),
                _ => None,
            };
        }
        match v {
            Val::None => None,
            Val::Num(x) => {
                if self.kind == Kind::Log {
                    if *x <= 0.0 {
                        return None;
                    }
                    return Some(self.a * x.log10() + self.b);
                }
                Some(self.a * x + self.b)
            }
            _ => {
                bail();
                None
            }
        }
    }

    pub(crate) fn many(&self, values: &[Val]) -> Vec<Option<f64>> {
        if let Some(index) = &self.index {
            return values
                .iter()
                .map(|v| match v {
                    Val::Str(s) => index
                        .get(s)
                        .map(|i| self.p0 + (*i as f64 + 0.5) * self.band),
                    _ => None,
                })
                .collect();
        }
        let (a, b) = (self.a, self.b);
        let log = self.kind == Kind::Log;
        values
            .iter()
            .map(|v| match v {
                Val::None => None,
                Val::Num(x) => {
                    if log {
                        if *x > 0.0 {
                            Some(a * x.log10() + b)
                        } else {
                            None
                        }
                    } else {
                        Some(a * x + b)
                    }
                }
                _ => {
                    bail();
                    None
                }
            })
            .collect()
    }

    /// 分类的整个色带，或连续轴上 `(下界, 上界)` 对应的像素范围。
    pub(crate) fn span(&self, v: &Val) -> Option<(f64, f64)> {
        if self.index.is_some() {
            let c = self.at(v)?;
            let half = self.band.abs() / 2.0;
            return Some((c - half, c + half));
        }
        let Val::Range(lo, hi) = v else { return None };
        let (a, b) = (self.at(&Val::Num(*lo))?, self.at(&Val::Num(*hi))?);
        Some((py_min(a, b), py_max(a, b)))
    }
}

// 值域与刻度

/// 为连续轴上没有范围的柱子按相邻位置的最小间距设定范围。
fn prepare_bars(fig: &mut Cartesian) {
    for horizontal in [false, true] {
        let kind = if horizontal { fig.y.kind } else { fig.x.kind };
        if kind == Kind::Category {
            continue;
        }
        let mut positions: Vec<f64> = Vec::new();
        for lay in &fig.layers {
            if let Layer::Bars(b) = lay
                && b.horizontal == horizontal
            {
                for bar in &b.bars {
                    if bar.lo.is_none() {
                        match &bar.pos {
                            Val::Num(p) => positions.push(*p),
                            Val::None => {}
                            _ => bail(),
                        }
                    }
                }
            }
        }
        if positions.is_empty() {
            continue;
        }
        positions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        positions.dedup();
        let diffs: Vec<f64> = positions
            .windows(2)
            .map(|w| w[1] - w[0])
            .filter(|d| *d > 0.0)
            .collect();
        let width = if !diffs.is_empty() {
            diffs
                .iter()
                .fold(f64::INFINITY, |m, d| if *d < m { *d } else { m })
        } else if kind == Kind::Time {
            86_400_000.0
        } else {
            1.0
        };
        for lay in &mut fig.layers {
            if let Layer::Bars(b) = lay {
                if b.horizontal != horizontal {
                    continue;
                }
                for bar in &mut b.bars {
                    if bar.lo.is_none()
                        && let Val::Num(p) = bar.pos
                    {
                        bar.lo = Some(p - width / 2.0);
                        bar.hi = Some(p + width / 2.0);
                    }
                }
            }
        }
    }
}

fn minmax(values: &[Val], out: &mut Vec<f64>) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    let mut any = false;
    for v in values {
        match v {
            Val::None => {}
            Val::Num(x) => {
                if !any || *x < lo {
                    lo = *x;
                }
                if !any || *x > hi {
                    hi = *x;
                }
                any = true;
            }
            _ => {
                bail();
                return;
            }
        }
    }
    if any {
        out.push(lo);
        out.push(hi);
    }
}

/// 收集某一轴上的所有连续值，第二项表示是否有柱子或面积以零为基线。
fn values_of(fig: &Cartesian, which_x: bool) -> (Vec<f64>, bool) {
    let mut out = Vec::new();
    let mut zero_base = false;
    for lay in &fig.layers {
        match lay {
            Layer::Line(l) => minmax(if which_x { &l.xs } else { &l.ys }, &mut out),
            Layer::Points(l) => minmax(if which_x { &l.xs } else { &l.ys }, &mut out),
            Layer::Area(a) => {
                if which_x {
                    minmax(&a.xs, &mut out);
                } else {
                    minmax(&a.ys, &mut out);
                    match &a.bases {
                        None => zero_base = true,
                        Some(b) => minmax(b, &mut out),
                    }
                }
            }
            Layer::Bars(b) => {
                let band = (!which_x) == b.horizontal;
                for bar in &b.bars {
                    if band {
                        if let Some(lo) = bar.lo {
                            out.push(lo);
                            out.push(bar.hi.unwrap_or(f64::NAN));
                        }
                    } else {
                        out.push(bar.value);
                        if bar.base != 0.0 {
                            out.push(bar.base);
                        }
                    }
                }
                if !band && !b.bars.is_empty() {
                    zero_base = true;
                }
            }
            Layer::Cells(cells) => {
                for c in cells {
                    if let Val::Range(a, b) = if which_x { &c.x } else { &c.y } {
                        out.push(*a);
                        out.push(*b);
                    }
                }
            }
        }
    }
    (out, zero_base)
}

/// 计算连续轴的值域，分类轴返回 `None`。
fn domain(axis: &Axis, fig: &Cartesian, which_x: bool) -> Option<(f64, f64)> {
    if axis.kind == Kind::Category {
        return None;
    }
    if let Some(d) = axis.domain {
        return Some(d);
    }
    let (mut vals, zero_base) = values_of(fig, which_x);
    if axis.kind == Kind::Log {
        vals.retain(|v| *v > 0.0);
    }
    if vals.is_empty() {
        return Some(if axis.kind == Kind::Log {
            (1.0, 10.0)
        } else {
            (0.0, 1.0)
        });
    }
    let mut lo = vals
        .iter()
        .fold(f64::INFINITY, |m, v| if *v < m { *v } else { m });
    let mut hi = vals
        .iter()
        .fold(f64::NEG_INFINITY, |m, v| if *v > m { *v } else { m });
    if axis.kind == Kind::Linear && (axis.zero || zero_base) {
        (lo, hi) = (py_min(lo, 0.0), py_max(hi, 0.0));
    }
    if axis.kind == Kind::Log {
        let (mut llo, mut lhi) = (lo.log10(), hi.log10());
        if lhi == llo {
            (llo, lhi) = (llo - 0.5, lhi + 0.5);
        }
        let pad = (lhi - llo) * axis.pad;
        let (a, b) = (10f64.powf(llo - pad), 10f64.powf(lhi + pad));
        if !a.is_finite() || !b.is_finite() {
            bail();
        }
        return Some((a, b));
    }
    if hi == lo {
        if axis.kind == Kind::Time {
            return Some((lo - 43_200_000.0, hi + 43_200_000.0));
        }
        let d = if lo != 0.0 { lo.abs() * 0.1 } else { 1.0 };
        return Some((lo - d, hi + d));
    }
    let pad = (hi - lo) * axis.pad;
    if pad != 0.0 {
        let zero = axis.zero || zero_base;
        if !(lo == 0.0 && zero) {
            lo -= pad;
        }
        if !(hi == 0.0 && zero) {
            hi += pad;
        }
    }
    Some((lo, hi))
}

type Ticks = Vec<(Val, String)>;

/// 生成刻度及文字，需要时把值域扩展到整齐的刻度。
fn ticks_of(
    axis: &Axis,
    dom: Option<(f64, f64)>,
    length: f64,
    spacing: f64,
    tr: &Translate,
) -> (Ticks, Option<(f64, f64)>) {
    if axis.kind == Kind::Category {
        return (
            axis.categories
                .iter()
                .map(|c| (Val::Str(c.clone()), c.to_string()))
                .collect(),
            None,
        );
    }
    let Some((mut lo, mut hi)) = dom else {
        bail();
        return (Vec::new(), None);
    };
    let c = (length / spacing).trunc();
    if !c.is_finite() {
        bail();
        return (Vec::new(), dom);
    }
    let count = (c as i64).max(2);
    if axis.kind == Kind::Log {
        let t = log_ticks(lo, hi, count);
        return (
            t.into_iter()
                .map(|t| (Val::Num(t), format_log(t)))
                .collect(),
            dom,
        );
    }
    if axis.kind == Kind::Time {
        let t = time_ticks(lo, hi, count, tr);
        if !t.is_empty() {
            return (t.into_iter().map(|(v, s)| (Val::Num(v), s)).collect(), dom);
        }
    }
    let (mut values, mut step) = linear_ticks(lo, hi, count);
    let mut dom = dom;
    if axis.nice && axis.domain.is_none() {
        step = tick_step(lo, hi, count);
        let (fl, ce) = ((lo / step + 1e-9).floor(), (hi / step - 1e-9).ceil());
        if !fl.is_finite() || !ce.is_finite() {
            bail();
            return (Vec::new(), dom);
        }
        (lo, hi) = (fl * step, ce * step);
        (values, step) = linear_ticks(lo, hi, count);
        dom = Some((lo, hi));
    }
    let labels = format_ticks(&values, step, axis.percent);
    (
        values
            .into_iter()
            .zip(labels)
            .map(|(v, s)| (Val::Num(v), s))
            .collect(),
        dom,
    )
}

/// 为避免文字重叠，返回每隔几个刻度显示一个文字。
fn skip_every(positions: &[f64], sizes: &[f64], gap: f64) -> usize {
    let n = positions.len();
    for k in 1..=n {
        let mut ok = true;
        let mut i = k;
        while i < n {
            if (positions[i] - positions[i - k]).abs() < (sizes[i] + sizes[i - k]) / 2.0 + gap {
                ok = false;
                break;
            }
            i += k;
        }
        if ok {
            return k;
        }
    }
    n.max(1)
}

// 直角坐标图

fn draw_cartesian(fig: &mut Cartesian, tr: &Translate) -> Option<(String, Vec<Hotspot>)> {
    let (w, h) = (fig.width as f64, fig.height as f64);
    prepare_bars(fig);
    let fig = &*fig;
    let (xa, ya) = (&fig.x, &fig.y);
    let xdom = domain(xa, fig, true);
    let ydom = domain(ya, fig, false);

    let top = PAD
        + if fig.title.is_empty() {
            6.0
        } else {
            FS_TITLE + 12.0
        };
    let x_block = (if xa.show { TICK + 5.0 + FS_TICK } else { 0.0 })
        + (if xa.title.is_empty() {
            0.0
        } else {
            FS_LABEL + 8.0
        });
    let bottom = h - PAD - x_block;
    let leg_w = legend_width(&fig.legend, &fig.legend_title, fig.width);
    let bar_w = colorbar_width(fig.colorbar.as_ref());
    let right = w - PAD - leg_w - bar_w - if xa.show { 12.0 } else { 0.0 };
    let ph = bottom - top;
    if ph < 30.0 {
        return None;
    }

    let (mut yticks, ydom) = ticks_of(ya, ydom, ph, 45.0, tr);
    let max_ylabel = w * 0.3;
    if ya.kind == Kind::Category {
        for t in &mut yticks {
            t.1 = ellipsize(&t.1, FS_TICK, max_ylabel);
        }
    }
    let ylabel_w = yticks.iter().fold(0.0f64, |m, (_, t)| {
        let tw = text_width(t, FS_TICK);
        if tw > m { tw } else { m }
    });
    let left =
        PAD + if ya.title.is_empty() {
            0.0
        } else {
            FS_LABEL + 8.0
        } + if ya.show { ylabel_w + TICK + 5.0 } else { 0.0 };
    let pw = right - left;
    if pw < 40.0 {
        return None;
    }
    let (mut xticks, xdom) = ticks_of(xa, xdom, pw, 90.0, tr);
    if xa.kind == Kind::Category {
        let band = pw / xa.categories.len().max(1) as f64;
        let limit = py_max(band * 3.0, 60.0);
        for t in &mut xticks {
            t.1 = ellipsize(&t.1, FS_TICK, limit);
        }
    }

    let mx = Map::new(xa, xdom, left, right)?;
    let my = Map::new(ya, ydom, bottom, top)?;
    let mut out = String::new();
    let mut hot: Vec<Hotspot> = Vec::new();

    if !fig.title.is_empty() {
        let title = ellipsize(&fig.title, FS_TITLE, w - 2.0 * PAD);
        text(
            &mut out,
            w / 2.0,
            PAD + FS_TITLE,
            &title,
            &TextOpts {
                size: FS_TITLE,
                bold: true,
                cls: "title",
                ..TextOpts::default()
            },
        );
    }

    // 网格
    let mut grid = String::new();
    if xa.grid && xa.kind != Kind::Category {
        for (v, _) in &xticks {
            if let Some(px) = mx.at(v)
                && left - 0.5 <= px
                && px <= right + 0.5
            {
                grid.push_str(&format!("M{} {}V{}", num(px), num(top), num(bottom)));
            }
        }
    }
    if ya.grid && ya.kind != Kind::Category {
        for (v, _) in &yticks {
            if let Some(py) = my.at(v)
                && top - 0.5 <= py
                && py <= bottom + 0.5
            {
                grid.push_str(&format!("M{} {}H{}", num(left), num(py), num(right)));
            }
        }
    }
    if !grid.is_empty() {
        out.push_str(&format!(
            "<path class=\"grid\" d=\"{grid}\" fill=\"none\" {GRID}/>"
        ));
    }

    let clip = xa.domain.is_some() || ya.domain.is_some();
    if clip {
        out.push_str(&format!(
            "<clipPath id=\"plot-area\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/></clipPath>\
             <g clip-path=\"url(#plot-area)\">",
            num(left),
            num(top),
            num(pw),
            num(ph)
        ));
    }
    draw_layers(
        fig,
        &mx,
        &my,
        (left, top, right, bottom),
        &mut out,
        &mut hot,
        tr,
    );
    if clip {
        out.push_str("</g>");
    }
    let hot = clip_hotspots(hot, left, top, right, bottom);

    // 坐标轴
    if xa.show {
        out.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" {AXIS}/>",
            num(left),
            num(bottom),
            num(right),
            num(bottom)
        ));
        let items: Vec<(f64, &str)> = xticks
            .iter()
            .filter_map(|(v, t)| mx.at(v).map(|p| (p, t.as_str())))
            .collect();
        let widths: Vec<f64> = items.iter().map(|(_, t)| text_width(t, FS_TICK)).collect();
        let positions: Vec<f64> = items.iter().map(|(p, _)| *p).collect();
        let every = skip_every(&positions, &widths, 6.0);
        let mut marks = String::new();
        for (i, (p, t)) in items.iter().enumerate() {
            marks.push_str(&format!("M{} {}v{}", num(*p), num(bottom), TICK));
            if i % every != 0 {
                continue;
            }
            let half = widths[i] / 2.0;
            let cx = py_min(py_max(*p, half + 2.0), w - half - 2.0);
            text_plain(
                &mut out,
                cx,
                bottom + TICK + 3.0 + FS_TICK * 0.8,
                t,
                "middle",
                "xtick",
            );
        }
        if !marks.is_empty() {
            out.push_str(&format!("<path d=\"{marks}\" {AXIS}/>"));
        }
    }
    if !xa.title.is_empty() {
        let cx = (left + right) / 2.0;
        let title = ellipsize(&xa.title, FS_LABEL, w - 2.0 * PAD);
        text(
            &mut out,
            cx,
            h - PAD - 2.0,
            &title,
            &TextOpts {
                size: FS_LABEL,
                cls: "xtitle",
                ..TextOpts::default()
            },
        );
    }
    if ya.show {
        out.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" {AXIS}/>",
            num(left),
            num(top),
            num(left),
            num(bottom)
        ));
        let items: Vec<(f64, &str)> = yticks
            .iter()
            .filter_map(|(v, t)| my.at(v).map(|p| (p, t.as_str())))
            .collect();
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by(|a, b| {
            items[*a]
                .0
                .partial_cmp(&items[*b].0)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let positions: Vec<f64> = order.iter().map(|i| items[*i].0).collect();
        let every = skip_every(&positions, &vec![FS_TICK; order.len()], 2.0);
        let shown: std::collections::HashSet<usize> =
            (0..order.len()).step_by(every).map(|j| order[j]).collect();
        let mut marks = String::new();
        for (i, (p, t)) in items.iter().enumerate() {
            marks.push_str(&format!("M{} {}h{}", num(left - TICK), num(*p), TICK));
            if shown.contains(&i) {
                text_plain(
                    &mut out,
                    left - TICK - 3.0,
                    p + FS_TICK * 0.35,
                    t,
                    "end",
                    "ytick",
                );
            }
        }
        if !marks.is_empty() {
            out.push_str(&format!("<path d=\"{marks}\" {AXIS}/>"));
        }
    }
    if !ya.title.is_empty() {
        let cy = (top + bottom) / 2.0;
        let title = ellipsize(&ya.title, FS_LABEL, ph + x_block);
        text(
            &mut out,
            PAD + FS_LABEL - 2.0,
            cy,
            &title,
            &TextOpts {
                size: FS_LABEL,
                rotate: true,
                cls: "ytitle",
                ..TextOpts::default()
            },
        );
    }

    let lx = right + if xa.show { 12.0 } else { 0.0 } + 12.0;
    let mut y_after = top;
    if !fig.legend.is_empty() {
        y_after = draw_legend(
            &mut out,
            &fig.legend,
            &fig.legend_title,
            lx,
            top,
            bottom,
            leg_w - 12.0,
        );
    }
    if let Some(bar) = &fig.colorbar {
        if !fig.legend.is_empty() {
            draw_colorbar(&mut out, bar, lx + leg_w, top, bottom);
        } else {
            draw_colorbar(&mut out, bar, lx, y_after, bottom);
        }
    }
    Some((out, hot))
}
