//! 把 plotly、Vega-Lite 的图表数据原生绘制为 SVG。
//!
//! 只绘制常见的图表类型，其余情况返回 `None`，由调用方改用静态图片或网页卡片。
//!
//! 文字通过 [`Translate`] 取得，用到的键为 `trace`、`records`、`binned`、`count`、`sum`、`mean`、
//! `average`、`median`、`min`、`max`、`distinct`、`hist.count`、`hist.sum`、`hist.avg`、`hist.min`、
//! `hist.max`、`months`、`yearMonth`、`monthDay`、`yearDate` 和 `detail`。

mod channels;
mod digits;
mod entities;
mod figure;
mod frames;
mod marks;
mod plotly;
mod plotly_axes;
mod plotly_values;
mod py;
mod scales;
mod shapes;
mod svg;
mod vegalite;
mod width;

use serde_json::Value;

/// 取界面文字。参数为键和占位符的名称与取值，返回替换占位符后的文字。
pub type Translate<'a> = dyn Fn(&str, &[(&str, &str)]) -> String + 'a;

pub const PLOTLY_MIME: &str = "application/vnd.plotly.v1+json";

/// 图表上的一个区域，鼠标悬停时显示 `tooltip`。坐标为图表内的逻辑像素。
#[derive(Clone, Debug, PartialEq)]
pub struct Hotspot {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub tooltip: String,
}

/// 原生绘制的图表。`source` 为数据格式，`plotly` 或 `vega-lite`。
///
/// SVG 中的文字和坐标轴使用 `currentColor`，由 Winc 按主题的前景色绘制。
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub source: &'static str,
    pub svg: String,
    pub width: u32,
    pub height: u32,
    pub hotspots: Vec<Hotspot>,
}

/// 逐帧动画，每一帧为一张图表。
///
/// `durations` 为每帧显示的毫秒数，只有一项时所有帧相同。`loop_mode` 为 `once`（播放一次）、
/// `loop`（循环）或 `reflect`（往返）。`labels` 为每帧在进度条上显示的名称。
#[derive(Clone, Debug, PartialEq)]
pub struct Animation {
    pub frames: Vec<Chart>,
    pub durations: Vec<u64>,
    pub loop_mode: &'static str,
    pub autoplay: bool,
    pub labels: Option<Vec<String>>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rendered {
    Chart(Chart),
    Animation(Animation),
}

/// 运行 `f`，其间出现任何无法继续绘制的错误时返回 `None`。
fn guarded<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    py::take_failed();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(None);
    if py::take_failed() { None } else { result }
}

fn is_vegalite(mime: &str) -> bool {
    mime.strip_prefix("application/vnd.vegalite.v")
        .and_then(|rest| rest.strip_suffix("+json"))
        .is_some_and(|v| matches!(v, "3" | "4" | "5" | "6"))
}

fn render_chart(
    mime: &str,
    data: &Value,
    width: u32,
    height: u32,
    palette: Option<&[String]>,
    tr: &Translate,
) -> Option<Chart> {
    guarded(|| {
        let (fig, source) = if mime == PLOTLY_MIME {
            (plotly::convert(data, width, height, palette, tr)?, "plotly")
        } else if is_vegalite(mime) {
            (
                vegalite::convert(data, width, height, palette, tr)?,
                "vega-lite",
            )
        } else {
            return None;
        };
        figure::draw(fig, source, tr)
    })
}

/// 绘制图表。
///
/// `width`、`height` 为默认尺寸，图表数据中给出的数值尺寸优先，限制在 200 到 2000 之间。
/// `palette` 为系列颜色，未给出时 plotly 使用其默认配色，Vega-Lite 使用 tableau10。
/// plotly 数据带动画帧时绘制为逐帧动画，帧画不出时改为绘制静态图表。
/// 不支持的类型或内容返回 `None`。
pub fn render(
    mime: &str,
    data: &Value,
    width: u32,
    height: u32,
    palette: Option<&[String]>,
    tr: &Translate,
) -> Option<Rendered> {
    if mime == PLOTLY_MIME && truthy_frames(data) {
        let animation = guarded(|| {
            frames::plotly_animation(data, &mut |fig| {
                render_chart(mime, fig, width, height, palette, tr)
            })
        });
        if let Some(a) = animation {
            return Some(Rendered::Animation(a));
        }
    }
    render_chart(mime, data, width, height, palette, tr).map(Rendered::Chart)
}

fn truthy_frames(data: &Value) -> bool {
    data.as_object()
        .is_some_and(|o| py::truthy(o.get("frames")))
}
