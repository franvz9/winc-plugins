//! 在绘图区绘制图形与交互区域。

use crate::figure::Map;
use crate::py::{bail, fmt_g};
use crate::shapes::*;
use crate::svg::{luminance, num};
use crate::{Hotspot, Translate};
use std::collections::{HashMap, HashSet};

pub(crate) type BBox = (f64, f64, f64, f64);

/// 浮点数向零取整，非有限值记为失败。
fn trunc(v: f64) -> i64 {
    if !v.is_finite() {
        bail();
        return 0;
    }
    v as i64
}

pub(crate) fn draw_layers(
    fig: &Cartesian,
    mx: &Map,
    my: &Map,
    bx: BBox,
    out: &mut String,
    hot: &mut Vec<Hotspot>,
    tr: &Translate,
) {
    let mut points_total = 0;
    let mut bars_total = 0;
    let mut cells_total = 0;
    for lay in &fig.layers {
        match lay {
            Layer::Line(l) if l.tip.is_some() => points_total += l.xs.len(),
            Layer::Points(l) if l.tip.is_some() => points_total += l.xs.len(),
            Layer::Area(l) if l.tip.is_some() => points_total += l.xs.len(),
            Layer::Bars(l) => bars_total += l.bars.len(),
            Layer::Cells(c) => cells_total += c.len(),
            _ => {}
        }
    }
    let point_hot = points_total <= HOTSPOT_CAP;
    for lay in &fig.layers {
        match lay {
            Layer::Cells(c) => draw_cells(
                c,
                mx,
                my,
                out,
                (cells_total <= CELL_HOTSPOT_CAP).then_some(&mut *hot),
            ),
            Layer::Bars(b) => draw_bars(
                b,
                mx,
                my,
                bx,
                out,
                (bars_total <= HOTSPOT_CAP).then_some(&mut *hot),
            ),
            Layer::Area(a) => draw_area(a, mx, my, bx, out, point_hot.then_some(&mut *hot), tr),
            Layer::Line(l) => draw_line(l, mx, my, bx, out, point_hot.then_some(&mut *hot), tr),
            Layer::Points(p) => draw_points(p, mx, my, out, point_hot.then_some(&mut *hot), tr),
        }
    }
}

/// 把热区裁剪到绘图区内，去掉完全在绘图区外的热区。
pub(crate) fn clip_hotspots(
    hot: Vec<Hotspot>,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
) -> Vec<Hotspot> {
    let mut out = Vec::new();
    for h in hot {
        let x0 = crate::py::py_max(h.x, left - 4.0);
        let y0 = crate::py::py_max(h.y, top - 4.0);
        let x1 = crate::py::py_min(h.x + h.w, right + 4.0);
        let y1 = crate::py::py_min(h.y + h.h, bottom + 4.0);
        if x1 > x0 && y1 > y0 {
            out.push(self::hot(x0, y0, x1 - x0, y1 - y0, h.tooltip));
        }
    }
    out
}

fn monotone(values: &[Val]) -> bool {
    let mut prev: Option<f64> = None;
    for v in values {
        match v {
            Val::None => continue,
            Val::Num(x) => {
                if let Some(p) = prev
                    && *x < p
                {
                    return false;
                }
                prev = Some(*x);
            }
            _ => {
                bail();
                return false;
            }
        }
    }
    true
}

type Pts = Vec<Option<f64>>;

/// 每个像素列只保留首、末、最低和最高的点，缺失值作为断点保留。
fn decimate(px: &Pts, py: &Pts) -> (Pts, Pts) {
    let mut ox: Pts = Vec::new();
    let mut oy: Pts = Vec::new();
    let mut col: Option<i64> = None;
    let (mut first, mut last, mut lo, mut hi) = (0usize, 0usize, 0usize, 0usize);
    let flush = |ox: &mut Pts, oy: &mut Pts, first: usize, last: usize, lo: usize, hi: usize| {
        let mut idx = [first, lo, hi, last];
        idx.sort_unstable();
        let mut prev = None;
        for j in idx {
            if prev == Some(j) {
                continue;
            }
            prev = Some(j);
            ox.push(px[j]);
            oy.push(py[j]);
        }
    };
    for i in 0..px.len() {
        let (Some(x), Some(y)) = (px[i], py[i]) else {
            if col.is_some() {
                flush(&mut ox, &mut oy, first, last, lo, hi);
            }
            col = None;
            ox.push(None);
            oy.push(None);
            continue;
        };
        let c = trunc(x);
        if Some(c) != col {
            if col.is_some() {
                flush(&mut ox, &mut oy, first, last, lo, hi);
            }
            col = Some(c);
            (first, last, lo, hi) = (i, i, i, i);
        } else {
            last = i;
            if y < py[lo].unwrap_or(f64::NAN) {
                lo = i;
            } else if y > py[hi].unwrap_or(f64::NAN) {
                hi = i;
            }
        }
    }
    if col.is_some() {
        flush(&mut ox, &mut oy, first, last, lo, hi);
    }
    (ox, oy)
}

fn project(xs: &[Val], ys: &[Val], mx: &Map, my: &Map, bx: BBox) -> (Pts, Pts) {
    let px = mx.many(xs);
    let py = my.many(ys);
    let width = bx.2 - bx.0;
    if px.len() as f64 > 4.0 * width && mx.kind != Kind::Category && monotone(xs) {
        return decimate(&px, &py);
    }
    (px, py)
}

fn step_points(xs: &[f64], ys: &[f64], shape: Option<&str>) -> (Vec<f64>, Vec<f64>) {
    let shape = match shape {
        Some(s) if !s.is_empty() && xs.len() >= 2 => s,
        _ => return (xs.to_vec(), ys.to_vec()),
    };
    let mut ox = vec![xs[0]];
    let mut oy = vec![ys[0]];
    for i in 1..xs.len() {
        let (x0, y0, x1, y1) = (xs[i - 1], ys[i - 1], xs[i], ys[i]);
        match shape {
            "hv" => {
                ox.extend([x1, x1]);
                oy.extend([y0, y1]);
            }
            "vh" => {
                ox.extend([x0, x1]);
                oy.extend([y1, y1]);
            }
            "hvh" => {
                let xm = (x0 + x1) / 2.0;
                ox.extend([xm, xm, x1]);
                oy.extend([y0, y1, y1]);
            }
            "vhv" => {
                let ym = (y0 + y1) / 2.0;
                ox.extend([x0, x1, x1]);
                oy.extend([ym, ym, y1]);
            }
            _ => {
                ox.push(x1);
                oy.push(y1);
            }
        }
    }
    (ox, oy)
}

fn segments(px: &Pts, py: &Pts) -> Vec<(Vec<f64>, Vec<f64>)> {
    let mut segs = Vec::new();
    let (mut cx, mut cy) = (Vec::new(), Vec::new());
    for (x, y) in px.iter().zip(py) {
        match (x, y) {
            (Some(x), Some(y)) => {
                cx.push(*x);
                cy.push(*y);
            }
            _ => {
                if !cx.is_empty() {
                    segs.push((std::mem::take(&mut cx), std::mem::take(&mut cy)));
                }
            }
        }
    }
    if !cx.is_empty() {
        segs.push((cx, cy));
    }
    segs
}

fn path(xs: &[f64], ys: &[f64]) -> String {
    let mut s = format!("M{} {}", num(xs[0]), num(ys[0]));
    if xs.len() > 1 {
        s.push('L');
        let parts: Vec<String> = xs[1..]
            .iter()
            .zip(&ys[1..])
            .map(|(x, y)| format!("{} {}", num(*x), num(*y)))
            .collect();
        s.push_str(&parts.join(" "));
    }
    s
}

fn opacity_attr(name: &str, opacity: f64) -> String {
    if opacity < 1.0 {
        format!(" {name}=\"{}\"", fmt_g(opacity, 6))
    } else {
        String::new()
    }
}

fn draw_line(
    lay: &Line,
    mx: &Map,
    my: &Map,
    bx: BBox,
    out: &mut String,
    hot: Option<&mut Vec<Hotspot>>,
    tr: &Translate,
) {
    let (px, py) = project(&lay.xs, &lay.ys, mx, my, bx);
    let mut d = String::new();
    let mut any = false;
    for (sx, sy) in segments(&px, &py) {
        let (sx, sy) = step_points(&sx, &sy, lay.step.as_deref());
        any = true;
        if sx.len() > 1 {
            d.push_str(&path(&sx, &sy));
        } else {
            d.push_str(&format!("M{} {}h0", num(sx[0]), num(sy[0])));
        }
    }
    if any {
        let dash = match &lay.dash {
            Some(s) if !s.is_empty() => format!(" stroke-dasharray=\"{s}\""),
            _ => String::new(),
        };
        let op = opacity_attr("stroke-opacity", lay.opacity);
        out.push_str(&format!(
            "<path class=\"line\" d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" \
             stroke-linejoin=\"round\" stroke-linecap=\"round\"{dash}{op}/>",
            lay.color,
            fmt_g(lay.width, 6)
        ));
    }
    if lay.marker > 0.0 {
        let mut pts = Points::new(lay.xs.clone(), lay.ys.clone(), lay.color.clone());
        pts.size = lay.marker;
        pts.opacity = lay.opacity;
        draw_points(&pts, mx, my, out, None, tr);
    }
    if let (Some(hot), Some(tip)) = (hot, &lay.tip) {
        let size = crate::py::py_max(8.0, lay.marker + 4.0);
        for (i, (x, y)) in mx
            .many(&lay.xs)
            .into_iter()
            .zip(my.many(&lay.ys))
            .enumerate()
        {
            if let (Some(x), Some(y)) = (x, y) {
                hot.push(self::hot(
                    x - size / 2.0,
                    y - size / 2.0,
                    size,
                    size,
                    tip(i, tr),
                ));
            }
        }
    }
}

/// 数据点符号的 SVG 元素，不含填充属性。
fn symbol(sym: &str, x: f64, y: f64, r: f64) -> String {
    let d = match sym {
        "square" => {
            return format!(
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"",
                num(x - r),
                num(y - r),
                num(2.0 * r),
                num(2.0 * r)
            );
        }
        "diamond" => format!(
            "M{} {}L{} {}L{} {}L{} {}Z",
            num(x),
            num(y - r * 1.3),
            num(x + r * 1.3),
            num(y),
            num(x),
            num(y + r * 1.3),
            num(x - r * 1.3),
            num(y)
        ),
        "triangle-up" | "triangle-down" => {
            let s = if sym == "triangle-up" { -1.0 } else { 1.0 };
            format!(
                "M{} {}L{} {}L{} {}Z",
                num(x),
                num(y + s * r * 1.2),
                num(x + r * 1.15),
                num(y - s * r * 0.8),
                num(x - r * 1.15),
                num(y - s * r * 0.8)
            )
        }
        "cross" => {
            let t = r * 0.4;
            format!(
                "M{} {}h{}v{}h{}v{}h{}v{}h{}v{}h{}v{}h{}Z",
                num(x - t),
                num(y - r),
                num(2.0 * t),
                num(r - t),
                num(r - t),
                num(2.0 * t),
                num(t - r),
                num(r - t),
                num(-2.0 * t),
                num(t - r),
                num(t - r),
                num(-2.0 * t),
                num(r - t)
            )
        }
        "x" => {
            let (a, b) = (r * 0.95, r * 0.35);
            format!(
                "M{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}L{} {}Z",
                num(x - a),
                num(y - a + b),
                num(x - a + b),
                num(y - a),
                num(x),
                num(y - b),
                num(x + a - b),
                num(y - a),
                num(x + a),
                num(y - a + b),
                num(x + b),
                num(y),
                num(x + a),
                num(y + a - b),
                num(x + a - b),
                num(y + a),
                num(x),
                num(y + b),
                num(x - a + b),
                num(y + a),
                num(x - a),
                num(y + a - b),
                num(x - b),
                num(y)
            )
        }
        _ => {
            return format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"{}\"",
                num(x),
                num(y),
                num(r)
            );
        }
    };
    format!("<path d=\"{d}\"")
}

fn draw_points(
    lay: &Points,
    mx: &Map,
    my: &Map,
    out: &mut String,
    hot: Option<&mut Vec<Hotspot>>,
    tr: &Translate,
) {
    let px = mx.many(&lay.xs);
    let py = my.many(&lay.ys);
    let n = px.len();
    let op = if lay.opacity < 1.0 {
        let g = fmt_g(lay.opacity, 6);
        format!(" fill-opacity=\"{g}\" stroke-opacity=\"{g}\"")
    } else {
        String::new()
    };
    let colors = lay.colors.as_ref().filter(|c| !c.is_empty());
    let sizes = lay.sizes.as_ref().filter(|s| !s.is_empty());
    let color_at = |i: usize| -> &str {
        match colors {
            Some(c) => c.get(i).map(String::as_str).unwrap_or_else(|| {
                bail();
                ""
            }),
            None => &lay.color,
        }
    };
    if n > MARK_CAP && lay.sizes.is_none() {
        let mut order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen: HashSet<(String, i64, i64)> = HashSet::new();
        let grid = crate::py::py_max(1.0, lay.size / 3.0);
        for i in 0..n {
            let (Some(x), Some(y)) = (px[i], py[i]) else {
                continue;
            };
            let color = color_at(i).to_string();
            let key = (color.clone(), trunc(x / grid), trunc(y / grid));
            if !seen.insert(key) {
                continue;
            }
            if !groups.contains_key(&color) {
                order.push(color.clone());
            }
            groups
                .entry(color)
                .or_default()
                .push(format!("M{} {}h0", num(x), num(y)));
        }
        for color in order {
            out.push_str(&format!(
                "<path class=\"points\" d=\"{}\" stroke=\"{color}\" stroke-width=\"{}\" \
                 stroke-linecap=\"round\"{op}/>",
                groups[&color].concat(),
                fmt_g(lay.size, 6)
            ));
        }
    } else {
        out.push_str(&format!("<g class=\"points\"{op}>"));
        for i in 0..n {
            let (Some(x), Some(y)) = (px[i], py[i]) else {
                continue;
            };
            let color = color_at(i);
            let size = match sizes {
                Some(s) => match s.get(i) {
                    Some(v) => *v,
                    None => {
                        bail();
                        0.0
                    }
                },
                None => lay.size,
            };
            if size <= 0.0 {
                continue;
            }
            let paint = if lay.filled {
                format!("fill=\"{color}\"")
            } else {
                format!("fill=\"none\" stroke=\"{color}\" stroke-width=\"1.5\"")
            };
            out.push_str(&format!(
                "{} class=\"point\" {paint}/>",
                symbol(&lay.symbol, x, y, size / 2.0)
            ));
        }
        out.push_str("</g>");
    }
    if let (Some(hot), Some(tip)) = (hot, &lay.tip) {
        for i in 0..n {
            let (Some(x), Some(y)) = (px[i], py[i]) else {
                continue;
            };
            let s = match sizes {
                Some(s) => s.get(i).copied().unwrap_or(0.0),
                None => lay.size,
            };
            let size = crate::py::py_max(8.0, s);
            hot.push(self::hot(
                x - size / 2.0,
                y - size / 2.0,
                size,
                size,
                tip(i, tr),
            ));
        }
    }
}

fn draw_area(
    lay: &Area,
    mx: &Map,
    my: &Map,
    bx: BBox,
    out: &mut String,
    hot: Option<&mut Vec<Hotspot>>,
    tr: &Translate,
) {
    let bottom = bx.3;
    let base_px = if my.kind != Kind::Log {
        my.at(&Val::Num(0.0))
    } else {
        None
    }
    .unwrap_or(bottom);
    let (px, py, pb): (Pts, Pts, Pts) = match &lay.bases {
        None => {
            let (px, py) = project(&lay.xs, &lay.ys, mx, my, bx);
            let pb = px.iter().map(|x| x.map(|_| base_px)).collect();
            (px, py, pb)
        }
        Some(bases) => (mx.many(&lay.xs), my.many(&lay.ys), my.many(bases)),
    };
    let mut d = String::new();
    let mut line = String::new();
    let mut any = false;
    for (xs, tops, bases) in area_segments(&px, &py, &pb) {
        let pts: Vec<String> = xs
            .iter()
            .zip(&tops)
            .map(|(x, y)| format!("{} {}", num(*x), num(*y)))
            .collect();
        let back: Vec<String> = xs
            .iter()
            .zip(&bases)
            .rev()
            .map(|(x, y)| format!("{} {}", num(*x), num(*y)))
            .collect();
        d.push_str(&format!("M{} L{}Z", pts.join(" "), back.join(" ")));
        line.push_str(&path(&xs, &tops));
        any = true;
    }
    if any {
        out.push_str(&format!(
            "<path class=\"area\" d=\"{d}\" fill=\"{}\" fill-opacity=\"{}\" stroke=\"none\"/>",
            lay.color,
            fmt_g(lay.opacity, 6)
        ));
    }
    if lay.line && any {
        out.push_str(&format!(
            "<path class=\"line\" d=\"{line}\" fill=\"none\" stroke=\"{}\" stroke-width=\"1.5\" \
             stroke-linejoin=\"round\"/>",
            lay.line_color
                .as_deref()
                .filter(|c| !c.is_empty())
                .unwrap_or(&lay.color)
        ));
    }
    if let (Some(hot), Some(tip)) = (hot, &lay.tip) {
        for (i, (x, y)) in mx
            .many(&lay.xs)
            .into_iter()
            .zip(my.many(&lay.ys))
            .enumerate()
        {
            if let (Some(x), Some(y)) = (x, y) {
                hot.push(self::hot(x - 4.0, y - 4.0, 8.0, 8.0, tip(i, tr)));
            }
        }
    }
}

type AreaSeg = (Vec<f64>, Vec<f64>, Vec<f64>);

fn area_segments(px: &Pts, py: &Pts, pb: &Pts) -> Vec<AreaSeg> {
    let mut out = Vec::new();
    let (mut xs, mut ts, mut bs): AreaSeg = (Vec::new(), Vec::new(), Vec::new());
    for ((x, t), b) in px.iter().zip(py).zip(pb) {
        match (x, t, b) {
            (Some(x), Some(t), Some(b)) => {
                xs.push(*x);
                ts.push(*t);
                bs.push(*b);
            }
            _ => {
                if xs.len() > 1 {
                    out.push((
                        std::mem::take(&mut xs),
                        std::mem::take(&mut ts),
                        std::mem::take(&mut bs),
                    ));
                }
                xs.clear();
                ts.clear();
                bs.clear();
            }
        }
    }
    if xs.len() > 1 {
        out.push((xs, ts, bs));
    }
    out
}

fn draw_bars(
    lay: &Bars,
    mx: &Map,
    my: &Map,
    bx: BBox,
    out: &mut String,
    mut hot: Option<&mut Vec<Hotspot>>,
) {
    let (left, bottom) = (bx.0, bx.3);
    let (band_map, value_map) = if lay.horizontal { (my, mx) } else { (mx, my) };
    let floor = if lay.horizontal { left } else { bottom };
    let op = opacity_attr("fill-opacity", lay.opacity);
    let mut parts = String::new();
    for b in &lay.bars {
        let key = match b.lo {
            None => b.pos.clone(),
            Some(lo) => Val::Range(lo, b.hi.unwrap_or(f64::NAN)),
        };
        let Some((a, z)) = band_map.span(&key) else {
            continue;
        };
        let full = z - a;
        let inner = full * (1.0 - lay.gap);
        let slot_w = inner / lay.slots.max(1) as f64;
        let mut p0 = a + (full - inner) / 2.0 + lay.slot as f64 * slot_w;
        let mut p1 = p0 + slot_w;
        if lay.gap == 0.0 && slot_w > 3.0 {
            p0 += 0.5;
            p1 -= 0.5;
        }
        let v0 = value_map.at(&Val::Num(b.base));
        let Some(v1) = value_map.at(&Val::Num(b.value)) else {
            continue;
        };
        let v0 = v0.unwrap_or(floor);
        let (lo_v, hi_v) = (crate::py::py_min(v0, v1), crate::py::py_max(v0, v1));
        let (mut x, mut y, mut w, mut h) = if lay.horizontal {
            (lo_v, p0, hi_v - lo_v, p1 - p0)
        } else {
            (p0, lo_v, p1 - p0, hi_v - lo_v)
        };
        let color = b
            .color
            .as_deref()
            .filter(|c| !c.is_empty())
            .unwrap_or(&lay.color);
        parts.push_str(&format!(
            "<rect class=\"bar\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\"{op}/>",
            num(x),
            num(y),
            num(w),
            num(h)
        ));
        if let Some(hot) = hot.as_deref_mut() {
            if lay.horizontal && w < 4.0 {
                x -= (4.0 - w) / 2.0;
                w = 4.0;
            } else if !lay.horizontal && h < 4.0 {
                y -= (4.0 - h) / 2.0;
                h = 4.0;
            }
            hot.push(self::hot(x, y, w, h, b.tip.clone()));
        }
    }
    out.push_str(&parts);
}

fn draw_cells(
    cells: &[Cell],
    mx: &Map,
    my: &Map,
    out: &mut String,
    mut hot: Option<&mut Vec<Hotspot>>,
) {
    let mut parts = String::new();
    for c in cells {
        let (Some(sx), Some(sy)) = (mx.span(&c.x), my.span(&c.y)) else {
            continue;
        };
        let (x, w) = (sx.0, sx.1 - sx.0);
        let (y, h) = (sy.0, sy.1 - sy.0);
        parts.push_str(&format!(
            "<rect class=\"cell\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\"/>",
            num(x),
            num(y),
            num(w + 0.3),
            num(h + 0.3),
            c.color
        ));
        if let Some(hot) = hot.as_deref_mut() {
            hot.push(self::hot(x, y, w, h, c.tip.clone()));
        }
    }
    out.push_str(&parts);
}

// 饼图

pub(crate) fn draw_pie(fig: &Pie) -> Option<(String, Vec<Hotspot>)> {
    use std::f64::consts::PI;
    let (w, h) = (fig.width as f64, fig.height as f64);
    let mut out = String::new();
    let mut hots = Vec::new();
    let top = PAD
        + if fig.title.is_empty() {
            0.0
        } else {
            FS_TITLE + 12.0
        };
    let leg_w = legend_width(&fig.legend, &fig.legend_title, fig.width);
    let right = w - PAD - leg_w;
    if !fig.title.is_empty() {
        let title = crate::svg::ellipsize(&fig.title, FS_TITLE, w - 2.0 * PAD);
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
    let r = crate::py::py_min(right - PAD, h - PAD - top) / 2.0 - 4.0;
    if r < 20.0 {
        return None;
    }
    let (cx, cy) = ((PAD + right) / 2.0, (top + h - PAD) / 2.0);
    let rin = r * crate::py::py_max(0.0, crate::py::py_min(fig.hole, 0.95));
    let total = crate::py::py_sum(&fig.values);
    if total.is_nan() || total <= 0.0 {
        return None;
    }
    let sign = if fig.clockwise { 1.0 } else { -1.0 };
    let mut bounds = vec![0.0];
    for v in &fig.values {
        let last = bounds[bounds.len() - 1];
        bounds.push(last + v / total * 2.0 * PI);
    }
    let at = |theta: f64, radius: f64| {
        let ang = fig.start + sign * theta;
        (cx + radius * ang.sin(), cy - radius * ang.cos())
    };
    let sweep = if fig.clockwise { 1 } else { 0 };
    for (i, color) in fig.colors.iter().enumerate() {
        let (t0, t1) = (bounds[i], bounds[i + 1]);
        if t1 - t0 <= 0.0 {
            continue;
        }
        if t1 - t0 >= 2.0 * PI - 1e-9 {
            let mut d = ring(cx, cy, r);
            if rin > 0.0 {
                d.push_str(&ring(cx, cy, rin));
            }
            out.push_str(&format!(
                "<path class=\"slice\" d=\"{d}\" fill=\"{color}\" fill-rule=\"evenodd\"/>"
            ));
        } else {
            let large = if t1 - t0 > PI { 1 } else { 0 };
            let (x0, y0) = at(t0, r);
            let (x1, y1) = at(t1, r);
            let mut d = format!(
                "M{} {}A{} {} 0 {large} {sweep} {} {}",
                num(x0),
                num(y0),
                num(r),
                num(r),
                num(x1),
                num(y1)
            );
            if rin > 0.0 {
                let (x2, y2) = at(t1, rin);
                let (x3, y3) = at(t0, rin);
                d.push_str(&format!(
                    "L{} {}A{} {} 0 {large} {} {} {}Z",
                    num(x2),
                    num(y2),
                    num(rin),
                    num(rin),
                    1 - sweep,
                    num(x3),
                    num(y3)
                ));
            } else {
                d.push_str(&format!("L{} {}Z", num(cx), num(cy)));
            }
            out.push_str(&format!(
                "<path class=\"slice\" d=\"{d}\" fill=\"{color}\"/>"
            ));
        }
        if fig.percent_labels && t1 - t0 > 0.3 {
            let pct = (t1 - t0) / (2.0 * PI) * 100.0;
            let label = format!("{}%", fmt_g(pct, 3));
            let mid = (t0 + t1) / 2.0;
            let (lx, ly) = at(mid, if rin > 0.0 { (r + rin) / 2.0 } else { r * 0.65 });
            let ink = if luminance(color) > 0.35 {
                "#000000"
            } else {
                "#ffffff"
            };
            text(
                &mut out,
                lx,
                ly + 4.0,
                &label,
                &TextOpts {
                    fill: ink,
                    cls: "pct",
                    ..TextOpts::default()
                },
            );
        }
    }
    pie_hotspots(fig, cx, cy, r, rin, &bounds, sign, &mut hots);
    if !fig.legend.is_empty() {
        draw_legend(
            &mut out,
            &fig.legend,
            &fig.legend_title,
            right + 12.0,
            top,
            h - PAD,
            leg_w - 12.0,
        );
    }
    Some((out, hots))
}

fn ring(cx: f64, cy: f64, r: f64) -> String {
    format!(
        "M{} {}A{} {} 0 1 1 {} {}A{} {} 0 1 1 {} {}Z",
        num(cx),
        num(cy - r),
        num(r),
        num(r),
        num(cx),
        num(cy + r),
        num(r),
        num(r),
        num(cx),
        num(cy - r)
    )
}

/// 按 6 像素的网格逐行扫描圆盘，把同一扇区内相邻的格子合并为一个热区。
#[allow(clippy::too_many_arguments)]
fn pie_hotspots(
    fig: &Pie,
    cx: f64,
    cy: f64,
    r: f64,
    rin: f64,
    bounds: &[f64],
    sign: f64,
    hots: &mut Vec<Hotspot>,
) {
    let cell = 6.0;
    let n = fig.values.len();
    let two_pi = 2.0 * std::f64::consts::PI;
    let slice_at = |x: f64, y: f64| -> Option<usize> {
        let (dx, dy) = (x - cx, y - cy);
        let dist = dx.hypot(dy);
        if dist > r || dist < rin {
            return None;
        }
        let ang = dx.atan2(-dy);
        let theta = ((ang - fig.start) * sign).rem_euclid(two_pi);
        for i in 0..n {
            if bounds[i] <= theta && theta < bounds[i + 1] {
                return Some(i);
            }
        }
        Some(n - 1)
    };
    let mut y = cy - r;
    while y < cy + r {
        let mut run_start: Option<f64> = None;
        let mut run_slice: Option<usize> = None;
        let mut x = cx - r;
        while x <= cx + r + cell {
            let s = if x < cx + r {
                slice_at(x + cell / 2.0, y + cell / 2.0)
            } else {
                None
            };
            if s != run_slice {
                if let (Some(i), Some(start)) = (run_slice, run_start) {
                    hots.push(hot(start, y, x - start, cell, fig.tips[i].clone()));
                }
                run_start = Some(x);
                run_slice = s;
            }
            x += cell;
        }
        y += cell;
    }
}
