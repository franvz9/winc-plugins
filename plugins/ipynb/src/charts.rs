//! 原生绘制图表数据的入口。

use crate::lang::trf;
use crate::nodes::{Animation, Chart, Hotspot, Node};
use serde_json::Value;
use winc_ipynb_charts::Rendered;

/// 把 MIME 类型为 `mime` 的图表数据绘制成图表或图表动画。`width` 和 `height` 是以逻辑像素计的默认尺
/// 寸，`palette` 是各数据系列的颜色。类型或内容不受支持时返回 `None`。
pub fn render(
    mime: &str,
    data: &Value,
    width: u32,
    height: u32,
    palette: Option<&[String]>,
) -> Option<Node> {
    let rendered = winc_ipynb_charts::render(mime, data, width, height, palette, &trf)?;
    Some(match rendered {
        Rendered::Chart(chart) => Node::Chart(convert(chart)),
        Rendered::Animation(animation) => Node::Animation(Animation {
            frames: animation
                .frames
                .into_iter()
                .map(|frame| Node::Chart(convert(frame)))
                .collect(),
            durations: animation
                .durations
                .into_iter()
                .map(|ms| i64::try_from(ms).unwrap_or(i64::MAX))
                .collect(),
            loop_mode: animation.loop_mode.to_owned(),
            autoplay: animation.autoplay,
            labels: animation.labels,
            width: animation.width.map(i64::from),
            height: animation.height.map(i64::from),
        }),
    })
}

fn convert(chart: winc_ipynb_charts::Chart) -> Chart {
    Chart {
        source: chart.source.to_owned(),
        svg: chart.svg,
        width: i64::from(chart.width),
        height: i64::from(chart.height),
        hotspots: chart
            .hotspots
            .into_iter()
            .map(|h| Hotspot {
                x: h.x,
                y: h.y,
                w: h.w,
                h: h.h,
                tooltip: h.tooltip,
            })
            .collect(),
    }
}
