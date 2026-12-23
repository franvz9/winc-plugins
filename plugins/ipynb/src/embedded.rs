//! 读取图表库生成的 HTML 中内嵌的声明式图表数据，不运行其中的脚本。
//!
//! - Altair 的默认显示是脚本以 `})(data, options)` 结尾的页面。
//! - Plotly 的 `notebook` 和 `notebook_connected` 显示把数据作为
//!   `Plotly.newPlot("id", data, layout, config)` 的参数传入，把动画帧传给 `Plotly.addFrames`。

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

pub const PLOTLY_MIME: &str = "application/vnd.plotly.v1+json";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern is valid")
}

static ALTAIR_CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r"\(function\(spec,\s*embedOpt\)\s*\{"));
static ALTAIR_ARGS: LazyLock<Regex> = LazyLock::new(|| regex(r"\}\)\(\s*\{"));
static PLOTLY_CALL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"Plotly\.newPlot\(\s*(?:"[^"]*"|'[^']*'|[A-Za-z_$][\w$.]*)\s*,\s*"#));
static PLOTLY_FRAMES: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"Plotly\.addFrames\(\s*(?:"[^"]*"|'[^']*'|[A-Za-z_$][\w$.]*)\s*,\s*"#)
});
static SCHEMA: LazyLock<Regex> = LazyLock::new(|| regex(r"/vega-lite/v(\d+)"));

/// 页面绘制的图表的 MIME 类型和数据，不是已知图表时返回 `None`。
pub fn chart_from_html(html: &str) -> Option<(String, Value)> {
    altair(html).or_else(|| plotly(html))
}

fn altair(html: &str) -> Option<(String, Value)> {
    let start = ALTAIR_CALL.find(html)?;
    let last = ALTAIR_ARGS.find_iter(&html[start.end()..]).last()?;
    let at = start.end() + last.end() - 1;
    let spec = decode_at(html, at)?.0;
    let schema = spec
        .as_object()?
        .get("$schema")
        .map(crate::util::show)
        .unwrap_or_default();
    let version = SCHEMA.captures(&schema)?;
    Some((
        format!("application/vnd.vegalite.v{}+json", &version[1]),
        spec,
    ))
}

fn plotly(html: &str) -> Option<(String, Value)> {
    let mut calls = PLOTLY_CALL.find_iter(html);
    let call = calls.next()?;
    if calls.next().is_some() {
        return None;
    }
    let mut position = call.end();
    let mut values = Vec::new();
    for _ in 0..3 {
        let Some((value, end)) = decode_at(html, position) else {
            break;
        };
        values.push(value);
        match skip_comma(html, end) {
            Some(next) => position = next,
            None => break,
        }
    }
    if !values.first()?.is_array() {
        return None;
    }
    let mut figure = json!({"data": values[0]});
    if let Some(layout) = values.get(1).filter(|v| v.is_object()) {
        figure["layout"] = layout.clone();
    }
    if let Some(frames) = PLOTLY_FRAMES.find(&html[call.end()..]) {
        let from = call.end() + frames.end();
        if let Some((value @ Value::Array(_), _)) = decode_at(html, from) {
            figure["frames"] = value;
        }
    }
    Some((PLOTLY_MIME.to_owned(), figure))
}

/// 读取 `position` 处空白之后开始的 JSON 值。null 视为没有。
fn decode_at(text: &str, position: usize) -> Option<(Value, usize)> {
    let start = position + text[position..].len() - text[position..].trim_start().len();
    let mut values = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
    let value = values.next()?.ok()?;
    if value.is_null() {
        return None;
    }
    Some((value, start + values.byte_offset()))
}

fn skip_comma(text: &str, position: usize) -> Option<usize> {
    let rest = &text[position..];
    let trimmed = rest.trim_start();
    trimmed
        .starts_with(',')
        .then(|| position + rest.len() - trimmed.len() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plotly_data_layout_and_frames_are_read() {
        let html = r#"<script>Plotly.newPlot("d", [{"type": "bar"}], {"title": "t"}, {}).then(function(){Plotly.addFrames("d", [{"name": "f"}]);});</script>"#;
        let (mime, figure) = chart_from_html(html).expect("a chart");
        assert_eq!(mime, PLOTLY_MIME);
        assert_eq!(figure["data"][0]["type"], "bar");
        assert_eq!(figure["layout"]["title"], "t");
        assert_eq!(figure["frames"][0]["name"], "f");
    }

    #[test]
    fn altair_spec_follows_the_last_call_of_the_embed_script() {
        let html = r#"<script>(function(spec, embedOpt){ f(); })({"$schema": "https://vega.github.io/schema/vega-lite/v5.20.1.json", "mark": "bar"}, {"mode": "vega-lite"});</script>"#;
        let (mime, spec) = chart_from_html(html).expect("a chart");
        assert_eq!(mime, "application/vnd.vegalite.v5+json");
        assert_eq!(spec["mark"], "bar");
    }
}
