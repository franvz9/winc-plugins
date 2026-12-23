//! 图表的图层、坐标系及图例。

use crate::scales::{format_ticks, linear_ticks};
use crate::svg::{ColorScale, ellipsize, esc, num, r1, text_width};
use crate::{Hotspot, Translate};
use std::rc::Rc;

pub(crate) const PAD: f64 = 10.0;
pub(crate) const FS_TICK: f64 = 11.0;
pub(crate) const FS_LABEL: f64 = 12.0;
pub(crate) const FS_TITLE: f64 = 14.0;
pub(crate) const TICK: f64 = 4.0;
pub(crate) const HOTSPOT_CAP: usize = 2000;
pub(crate) const CELL_HOTSPOT_CAP: usize = 5000;
pub(crate) const MARK_CAP: usize = 2000;
pub(crate) const GRID: &str = r#"stroke="currentColor" stroke-opacity="0.15""#;
pub(crate) const AXIS: &str = r#"stroke="currentColor" stroke-opacity="0.6""#;

/// 第 `i` 个数据点的悬停文字。
pub(crate) type Tip = Rc<dyn Fn(usize, &Translate) -> String>;

/// 坐标或分类位置上的值。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Val {
    None,
    Num(f64),
    Str(Rc<str>),
    /// 连续轴上的 `(下界, 上界)`。
    Range(f64, f64),
}

impl Val {
    pub(crate) fn num(&self) -> Option<f64> {
        match self {
            Val::Num(v) => Some(*v),
            _ => None,
        }
    }

    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Val::None)
    }

    /// 用于分组的唯一文本。
    pub(crate) fn key(&self) -> String {
        match self {
            Val::None => "None".into(),
            Val::Num(v) => crate::py::float_repr(*v),
            Val::Str(s) => crate::py::repr_str(s),
            Val::Range(a, b) => {
                format!(
                    "({}, {})",
                    crate::py::float_repr(*a),
                    crate::py::float_repr(*b)
                )
            }
        }
    }
}

pub(crate) type Vals = Rc<Vec<Val>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Linear,
    Log,
    Time,
    Category,
}

/// 坐标轴。`zero` 表示值域包含零，`nice` 表示值域扩展到整齐的刻度，`pad` 为两端按比例留出的空白，
/// `domain` 为固定的值域。分类轴上 `categories` 为分类的顺序，第一个分类在左侧或底部，
/// `reversed` 使其在右侧或顶部。
#[derive(Clone, Debug)]
pub(crate) struct Axis {
    pub kind: Kind,
    pub title: String,
    pub categories: Vec<Rc<str>>,
    pub zero: bool,
    pub nice: bool,
    pub pad: f64,
    pub reversed: bool,
    pub domain: Option<(f64, f64)>,
    pub show: bool,
    pub grid: bool,
    pub percent: bool,
}

impl Axis {
    pub(crate) fn new(kind: Kind, title: String) -> Axis {
        Axis {
            kind,
            title,
            categories: Vec::new(),
            zero: false,
            nice: false,
            pad: 0.0,
            reversed: false,
            domain: None,
            show: true,
            grid: true,
            percent: false,
        }
    }
}

/// 折线。`step` 为阶梯线的形状 `hv`、`vh`、`hvh` 或 `vhv`，`marker` 为数据点的直径。
pub(crate) struct Line {
    pub xs: Vals,
    pub ys: Vals,
    pub color: String,
    pub width: f64,
    pub dash: Option<String>,
    pub opacity: f64,
    pub step: Option<String>,
    pub marker: f64,
    pub tip: Option<Tip>,
}

/// 散点。`colors` 和 `sizes` 为逐点的颜色和直径，未给出时使用 `color` 和 `size`。
pub(crate) struct Points {
    pub xs: Vals,
    pub ys: Vals,
    pub color: String,
    pub colors: Option<Vec<String>>,
    pub sizes: Option<Vec<f64>>,
    pub size: f64,
    pub symbol: String,
    pub filled: bool,
    pub opacity: f64,
    pub tip: Option<Tip>,
}

impl Points {
    pub(crate) fn new(xs: Vals, ys: Vals, color: String) -> Points {
        Points {
            xs,
            ys,
            color,
            colors: None,
            sizes: None,
            size: 6.0,
            symbol: "circle".into(),
            filled: true,
            opacity: 1.0,
            tip: None,
        }
    }
}

/// 面积。上沿为 `ys`，下沿为 `bases`，`bases` 为 `None` 时下沿为零。
pub(crate) struct Area {
    pub xs: Vals,
    pub ys: Vals,
    pub color: String,
    pub bases: Option<Vals>,
    pub opacity: f64,
    pub line: bool,
    pub line_color: Option<String>,
    pub tip: Option<Tip>,
}

/// 一根柱子，从 `base` 延伸到 `value`。
///
/// `lo`、`hi` 为柱子在连续轴上的范围（例如直方图的分箱），未给出时由位置间距推算。
#[derive(Clone)]
pub(crate) struct Bar {
    pub pos: Val,
    pub value: f64,
    pub base: f64,
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub color: Option<String>,
    pub tip: String,
}

impl Bar {
    pub(crate) fn new(pos: Val, value: f64, tip: String) -> Bar {
        Bar {
            pos,
            value,
            base: 0.0,
            lo: None,
            hi: None,
            color: None,
            tip,
        }
    }
}

/// 一组柱子。并列的柱子组共分 `slots` 个位置，本组占第 `slot` 个。
pub(crate) struct Bars {
    pub bars: Vec<Bar>,
    pub color: String,
    pub horizontal: bool,
    pub slot: usize,
    pub slots: usize,
    pub gap: f64,
    pub opacity: f64,
}

impl Bars {
    pub(crate) fn new(color: String, horizontal: bool, opacity: f64) -> Bars {
        Bars {
            bars: Vec::new(),
            color,
            horizontal,
            slot: 0,
            slots: 1,
            gap: 0.2,
            opacity,
        }
    }
}

/// 热力图的一格。连续轴上的位置为 `Range`，分类轴上为分类名称。
pub(crate) struct Cell {
    pub x: Val,
    pub y: Val,
    pub color: String,
    pub tip: String,
}

pub(crate) enum Layer {
    Line(Line),
    Points(Points),
    Area(Area),
    Bars(Bars),
    Cells(Vec<Cell>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LegendKind {
    Rect,
    Line,
    Point,
}

#[derive(Clone, Debug)]
pub(crate) struct LegendItem {
    pub label: String,
    pub color: String,
    pub kind: LegendKind,
    pub dash: Option<String>,
}

impl LegendItem {
    pub(crate) fn new(label: String, color: String, kind: LegendKind) -> LegendItem {
        LegendItem {
            label,
            color,
            kind,
            dash: None,
        }
    }
}

/// 连续颜色的图例。
#[derive(Clone)]
pub(crate) struct ColorBar {
    pub scale: ColorScale,
    pub lo: f64,
    pub hi: f64,
    pub title: String,
}

pub(crate) struct Cartesian {
    pub width: u32,
    pub height: u32,
    pub x: Axis,
    pub y: Axis,
    pub layers: Vec<Layer>,
    pub title: String,
    pub legend: Vec<LegendItem>,
    pub legend_title: String,
    pub colorbar: Option<ColorBar>,
}

/// 饼图。`start` 为第一块的起始角（自正上方顺时针的弧度），`hole` 为内径与外径之比。
pub(crate) struct Pie {
    pub width: u32,
    pub height: u32,
    pub values: Vec<f64>,
    pub colors: Vec<String>,
    pub tips: Vec<String>,
    pub hole: f64,
    pub clockwise: bool,
    pub start: f64,
    pub percent_labels: bool,
    pub title: String,
    pub legend: Vec<LegendItem>,
    pub legend_title: String,
}

pub(crate) enum Figure {
    Cartesian(Cartesian),
    Pie(Pie),
}

/// 文字元素的可选属性。
pub(crate) struct TextOpts<'a> {
    pub size: f64,
    pub anchor: &'a str,
    pub cls: &'a str,
    pub bold: bool,
    pub rotate: bool,
    pub fill: &'a str,
}

impl Default for TextOpts<'_> {
    fn default() -> Self {
        TextOpts {
            size: FS_TICK,
            anchor: "middle",
            cls: "",
            bold: false,
            rotate: false,
            fill: "currentColor",
        }
    }
}

pub(crate) fn text(out: &mut String, x: f64, y: f64, content: &str, o: &TextOpts) {
    out.push_str(&format!(
        "<text x=\"{}\" y=\"{}\" fill=\"{}\"",
        num(x),
        num(y),
        o.fill
    ));
    if o.anchor != "start" {
        out.push_str(&format!(" text-anchor=\"{}\"", o.anchor));
    }
    if o.size != FS_TICK {
        out.push_str(&format!(" font-size=\"{}\"", o.size));
    }
    if o.bold {
        out.push_str(" font-weight=\"bold\"");
    }
    if o.rotate {
        out.push_str(&format!(" transform=\"rotate(-90 {} {})\"", num(x), num(y)));
    }
    if !o.cls.is_empty() {
        out.push_str(&format!(" class=\"{}\"", o.cls));
    }
    out.push('>');
    out.push_str(&esc(content));
    out.push_str("</text>");
}

pub(crate) fn text_plain(out: &mut String, x: f64, y: f64, content: &str, anchor: &str, cls: &str) {
    text(
        out,
        x,
        y,
        content,
        &TextOpts {
            anchor,
            cls,
            ..TextOpts::default()
        },
    );
}

pub(crate) fn hot(x: f64, y: f64, w: f64, h: f64, tooltip: String) -> Hotspot {
    Hotspot {
        x: r1(x),
        y: r1(y),
        w: r1(w),
        h: r1(h),
        tooltip,
    }
}

// 图例

pub(crate) fn legend_width(items: &[LegendItem], title: &str, width: u32) -> f64 {
    if items.is_empty() {
        return 0.0;
    }
    let mut widest = items.iter().fold(f64::NEG_INFINITY, |m, i| {
        let w = text_width(&i.label, FS_TICK);
        if w > m { w } else { m }
    }) + 22.0;
    if !title.is_empty() {
        let t = text_width(title, FS_TICK) * 1.08;
        if t > widest {
            widest = t;
        }
    }
    let cap = width as f64 * 0.3;
    (if cap < widest { cap } else { widest }) + 12.0
}

/// 在 `(x, top)` 处绘制图例，返回其底部的纵坐标。
pub(crate) fn draw_legend(
    out: &mut String,
    items: &[LegendItem],
    title: &str,
    x: f64,
    top: f64,
    bottom: f64,
    max_w: f64,
) -> f64 {
    let mut y = top;
    if !title.is_empty() {
        y += FS_TICK;
        let t = ellipsize(title, FS_TICK, max_w);
        text(
            out,
            x,
            y,
            &t,
            &TextOpts {
                anchor: "start",
                bold: true,
                ..TextOpts::default()
            },
        );
        y += 6.0;
    }
    let rows_f = ((bottom - y) / 18.0).floor();
    if !rows_f.is_finite() {
        crate::py::bail();
        return y;
    }
    let rows = (rows_f as i64).max(1) as usize;
    let shown = if items.len() <= rows {
        items.len()
    } else {
        rows.saturating_sub(1)
    };
    for item in &items[..shown] {
        let cy = y + 9.0;
        match item.kind {
            LegendKind::Line => {
                let dash = match &item.dash {
                    Some(d) if !d.is_empty() => format!(" stroke-dasharray=\"{d}\""),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"2\"{dash}/>",
                    num(x),
                    num(cy),
                    num(x + 14.0),
                    num(cy),
                    item.color
                ));
            }
            LegendKind::Point => out.push_str(&format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"4\" fill=\"{}\"/>",
                num(x + 7.0),
                num(cy),
                item.color
            )),
            LegendKind::Rect => out.push_str(&format!(
                "<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"{}\"/>",
                num(x + 2.0),
                num(cy - 5.0),
                item.color
            )),
        }
        let label = ellipsize(&item.label, FS_TICK, max_w - 20.0);
        text_plain(out, x + 20.0, cy + 4.0, &label, "start", "legend");
        y += 18.0;
    }
    if shown < items.len() {
        let more = format!("+{} more", items.len() - shown);
        text_plain(out, x + 20.0, y + 13.0, &more, "start", "legend");
        y += 18.0;
    }
    y
}

fn colorbar_ticks(bar: &ColorBar) -> Vec<(f64, String)> {
    if bar.hi <= bar.lo {
        let label = format_ticks(&[bar.lo], 1.0, false)
            .into_iter()
            .next()
            .unwrap_or_default();
        return vec![(bar.lo, label)];
    }
    let (ticks, step) = linear_ticks(bar.lo, bar.hi, 5);
    let labels = format_ticks(&ticks, step, false);
    ticks.into_iter().zip(labels).collect()
}

pub(crate) fn colorbar_width(bar: Option<&ColorBar>) -> f64 {
    let Some(bar) = bar else { return 0.0 };
    let labels = colorbar_ticks(bar);
    let widest = labels.iter().fold(0.0f64, |m, (_, t)| {
        let w = text_width(t, FS_TICK);
        if w > m { w } else { m }
    });
    let title = if bar.title.is_empty() {
        0.0
    } else {
        text_width(&bar.title, FS_TICK) * 1.08
    };
    let a = 18.0 + widest;
    (if title > a { title } else { a }) + 14.0
}

pub(crate) fn draw_colorbar(out: &mut String, bar: &ColorBar, x: f64, top: f64, bottom: f64) {
    let mut y = top;
    if !bar.title.is_empty() {
        y += FS_TICK;
        text(
            out,
            x,
            y,
            &bar.title,
            &TextOpts {
                anchor: "start",
                bold: true,
                ..TextOpts::default()
            },
        );
        y += 8.0;
    }
    let avail = bottom - y;
    let height = crate::py::py_max(20.0, crate::py::py_min(avail, 200.0));
    let steps = 32;
    let seg = height / steps as f64;
    for i in 0..steps {
        let t = 1.0 - (i as f64 + 0.5) / steps as f64;
        out.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"12\" height=\"{}\" fill=\"{}\"/>",
            num(x),
            num(y + i as f64 * seg),
            num(seg + 0.6),
            bar.scale.at(t)
        ));
    }
    let span = bar.hi - bar.lo;
    for (value, label) in colorbar_ticks(bar) {
        let t = if span > 0.0 {
            (value - bar.lo) / span
        } else {
            0.5
        };
        let ty = y + height * (1.0 - t);
        out.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" {AXIS}/>",
            num(x + 12.0),
            num(ty),
            num(x + 15.0),
            num(ty)
        ));
        text_plain(out, x + 18.0, ty + 4.0, &label, "start", "");
    }
}
