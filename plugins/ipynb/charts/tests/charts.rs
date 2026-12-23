use serde_json::{Value, json};
use winc_ipynb_charts::{Animation, Chart, PLOTLY_MIME, Rendered, render};

const VL5: &str = "application/vnd.vegalite.v5+json";

fn en(key: &str, args: &[(&str, &str)]) -> String {
    let template = match key {
        "trace" => "trace {index}",
        "records" => "Count of Records",
        "binned" => "{field} (binned)",
        "count" => "Count of {field}",
        "sum" => "Sum of {field}",
        "mean" => "Mean of {field}",
        "average" => "Average of {field}",
        "median" => "Median of {field}",
        "min" => "Min of {field}",
        "max" => "Max of {field}",
        "distinct" => "Distinct of {field}",
        "hist.count" => "count",
        "hist.sum" => "sum",
        "hist.avg" => "avg",
        "hist.min" => "min",
        "hist.max" => "max",
        "months" => "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec",
        "yearMonth" => "{month} {year}",
        "monthDay" => "{month} {day}",
        "yearDate" => "{date}, {year}",
        "detail" => "{label}: {value}",
        other => panic!("unexpected key {other}"),
    };
    args.iter().fold(template.to_string(), |s, (k, v)| {
        s.replace(&format!("{{{k}}}"), v)
    })
}

fn chart(mime: &str, data: &Value) -> Option<Chart> {
    match render(mime, data, 640, 360, None, &en) {
        Some(Rendered::Chart(c)) => Some(c),
        _ => None,
    }
}

fn animation(data: &Value) -> Option<Animation> {
    match render(PLOTLY_MIME, data, 640, 360, None, &en) {
        Some(Rendered::Animation(a)) => Some(a),
        _ => None,
    }
}

/// SVG 中的一个元素。
#[derive(Debug)]
struct El {
    tag: String,
    attrs: Vec<(String, String)>,
    text: String,
}

impl El {
    fn get(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn f(&self, key: &str) -> f64 {
        self.get(key)
            .unwrap_or_else(|| panic!("no {key} on {self:?}"))
            .parse()
            .unwrap()
    }

    fn rect(&self) -> [f64; 4] {
        ["x", "y", "width", "height"].map(|k| self.f(k))
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn elements(svg: &str) -> Vec<El> {
    let mut out = Vec::new();
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        let end = start + rest[start..].find('>').expect("unterminated tag");
        let inner = &rest[start + 1..end];
        rest = &rest[end + 1..];
        if inner.starts_with('/') {
            continue;
        }
        let inner = inner.trim_end_matches('/');
        let (tag, mut attrs_text) = inner.split_once(' ').unwrap_or((inner, ""));
        let mut attrs = Vec::new();
        while let Some(eq) = attrs_text.find("=\"") {
            let key = attrs_text[..eq].trim().to_string();
            let after = &attrs_text[eq + 2..];
            let close = after.find('"').expect("unterminated attribute");
            attrs.push((key, unescape(&after[..close])));
            attrs_text = &after[close + 1..];
        }
        let text_end = rest.find('<').unwrap_or(rest.len());
        out.push(El {
            tag: tag.to_string(),
            attrs,
            text: unescape(&rest[..text_end]),
        });
    }
    out
}

fn marks(chart: &Chart, class: &str) -> Vec<El> {
    elements(&chart.svg)
        .into_iter()
        .filter(|e| e.get("class") == Some(class))
        .collect()
}

fn texts(chart: &Chart, class: &str) -> Vec<String> {
    marks(chart, class).into_iter().map(|e| e.text).collect()
}

fn tips(chart: &Chart) -> Vec<&str> {
    chart.hotspots.iter().map(|h| h.tooltip.as_str()).collect()
}

fn assert_close(a: f64, b: f64, delta: f64) {
    assert!(
        (a - b).abs() <= delta,
        "{a} differs from {b} by more than {delta}"
    );
}

/// 通用检查：根元素、可用的元素种类、文字颜色与热区范围。
fn checked(mime: &str, data: &Value) -> Chart {
    let c = chart(mime, data).expect("chart expected");
    let els = elements(&c.svg);
    assert_eq!(els[0].tag, "svg");
    assert_eq!(els[0].get("xmlns"), Some("http://www.w3.org/2000/svg"));
    assert_eq!(
        els[0].get("viewBox"),
        Some(format!("0 0 {} {}", c.width, c.height).as_str())
    );
    for e in &els {
        assert!(!["script", "style", "foreignObject", "image", "use"].contains(&e.tag.as_str()));
        if e.tag == "text" && e.get("class") != Some("pct") {
            assert_eq!(e.get("fill"), Some("currentColor"));
        }
    }
    assert!(!c.svg.contains("href"));
    for h in &c.hotspots {
        assert!(0.0 <= h.x && h.x + h.w <= c.width as f64 + 1.0, "{h:?}");
        assert!(0.0 <= h.y && h.y + h.h <= c.height as f64 + 1.0, "{h:?}");
    }
    c
}

/// 一根柱子的纵坐标、高度和填充色。
type Segment = (f64, f64, String);

fn b64(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn typed_f64(values: &[f64]) -> Value {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    json!({"dtype": "f8", "bdata": b64(&raw)})
}

fn typed_i32(values: &[i32]) -> Value {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    json!({"dtype": "i4", "bdata": b64(&raw)})
}

fn template() -> Value {
    json!({
        "data": {"scatter": [{"type": "scatter"}]},
        "layout": {
            "colorway": ["#636efa", "#EF553B", "#00cc96", "#ab63fa", "#FFA15A"],
            "colorscale": {"sequential": [[0.0, "#0d0887"], [0.5, "#cc4778"], [1.0, "#f0f921"]]},
        },
    })
}

#[test]
fn express_scatter_with_typed_arrays() {
    let data = json!({
        "data": [
            {
                "hovertemplate": "species=setosa<br>sepal_width=%{x}<br>sepal_length=%{y}<extra></extra>",
                "legendgroup": "setosa", "marker": {"color": "#636efa", "symbol": "circle"},
                "mode": "markers", "name": "setosa", "orientation": "v", "showlegend": true,
                "x": typed_f64(&[3.5, 3.0, 3.2]), "xaxis": "x",
                "y": typed_f64(&[5.1, 4.9, 4.7]), "yaxis": "y", "type": "scatter",
            },
            {
                "hovertemplate": "species=virginica<br>sepal_width=%{x}<br>sepal_length=%{y}<extra></extra>",
                "legendgroup": "virginica",
                "marker": {"color": "#EF553B", "symbol": "circle"}, "mode": "markers",
                "name": "virginica", "orientation": "v", "showlegend": true,
                "x": typed_f64(&[3.3, 2.7]), "xaxis": "x", "y": typed_f64(&[6.3, 5.8]), "yaxis": "y",
                "type": "scatter",
            },
        ],
        "layout": {
            "template": template(),
            "xaxis": {"anchor": "y", "domain": [0.0, 1.0], "title": {"text": "sepal_width"}},
            "yaxis": {"anchor": "x", "domain": [0.0, 1.0], "title": {"text": "sepal_length"}},
            "legend": {"title": {"text": "species"}, "tracegroupgap": 0},
            "margin": {"t": 60},
        },
    });
    let c = checked(PLOTLY_MIME, &data);
    let points = marks(&c, "point");
    assert_eq!(points.len(), 5);
    let mut fills: Vec<&str> = points.iter().map(|p| p.get("fill").unwrap()).collect();
    fills.sort();
    fills.dedup();
    assert_eq!(fills, ["#636efa", "#ef553b"]);
    assert_eq!(texts(&c, "legend"), ["setosa", "virginica"]);
    assert!(c.svg.contains("species"));
    assert_eq!(texts(&c, "xtitle"), ["sepal_width"]);
    assert_eq!(c.hotspots.len(), 5);
    assert_eq!(
        c.hotspots[0].tooltip,
        "species=setosa\nsepal_width=3.5\nsepal_length=5.1"
    );
    let top = points
        .iter()
        .min_by(|a, b| a.f("cy").total_cmp(&b.f("cy")))
        .unwrap();
    assert_eq!(top.get("fill"), Some("#ef553b"));
}

#[test]
fn large_line_is_small() {
    let n = 100_000;
    let xs: Vec<i32> = (0..n).collect();
    let ys: Vec<f64> = (0..n)
        .map(|i| (i as f64 / 500.0).sin() + (i % 7) as f64 * 0.01)
        .collect();
    let data = json!({
        "data": [{"type": "scattergl", "mode": "lines", "x": typed_i32(&xs), "y": typed_f64(&ys)}],
        "layout": {"template": template()},
    });
    let c = checked(PLOTLY_MIME, &data);
    assert!(c.svg.len() < 200_000);
    assert_eq!(marks(&c, "line").len(), 1);
    assert!(c.hotspots.is_empty());
}

#[test]
fn plotly_unsupported() {
    let scatter = json!({"type": "scatter", "x": [1, 2], "y": [3, 4]});
    let with = |extra: Value| {
        let mut s = scatter.clone();
        for (k, v) in extra.as_object().unwrap() {
            s[k] = v.clone();
        }
        s
    };
    let cases = [
        (
            "subplots",
            json!({"data": [scatter, with(json!({"xaxis": "x2", "yaxis": "y2"}))],
                             "layout": {"xaxis2": {"domain": [0.5, 1]}}}),
        ),
        (
            "facet domain",
            json!({"data": [scatter], "layout": {"xaxis": {"domain": [0, 0.45]}}}),
        ),
        (
            "3d",
            json!({"data": [{"type": "scatter3d", "x": [1], "y": [2], "z": [3]}],
                      "layout": {"scene": {}}}),
        ),
        (
            "pie with scatter",
            json!({"data": [scatter, {"type": "pie", "values": [1]}], "layout": {}}),
        ),
        (
            "error bars",
            json!({"data": [with(json!({"error_y": {"type": "data", "array": [1, 1]}}))],
                              "layout": {}}),
        ),
        (
            "histnorm",
            json!({"data": [{"type": "histogram", "x": [1, 2], "histnorm": "probability"}],
                            "layout": {}}),
        ),
        (
            "multicategory",
            json!({"data": [scatter], "layout": {"xaxis": {"type": "multicategory"}}}),
        ),
    ];
    for (name, data) in cases {
        assert!(
            render(PLOTLY_MIME, &data, 640, 360, None, &en).is_none(),
            "{name}"
        );
    }
    assert!(
        render(
            "text/html",
            &json!({"data": [scatter]}),
            640,
            360,
            None,
            &en
        )
        .is_none()
    );
    let framed = json!({"data": [scatter], "layout": {}, "frames": [{"data": [scatter]}]});
    assert!(animation(&framed).is_some());
}

#[test]
fn altair_stacked_bar_from_datasets() {
    let spec = json!({
        "$schema": "https://vega.github.io/schema/vega-lite/v5.17.0.json",
        "config": {"view": {"continuousWidth": 300, "continuousHeight": 300}},
        "data": {"name": "data-3c7a1b"},
        "mark": {"type": "bar"},
        "encoding": {
            "x": {"field": "site", "type": "nominal"},
            "y": {"aggregate": "sum", "field": "yield", "type": "quantitative"},
            "color": {"field": "year", "type": "nominal"},
        },
        "datasets": {"data-3c7a1b": [
            {"site": "Morris", "yield": 10, "year": "1931"},
            {"site": "Morris", "yield": 5, "year": "1931"},
            {"site": "Morris", "yield": 20, "year": "1932"},
            {"site": "Crookston", "yield": 30, "year": "1931"},
            {"site": "Crookston", "yield": 15, "year": "1932"},
        ]},
    });
    let c = checked(VL5, &spec);
    assert_eq!(texts(&c, "xtick"), ["Crookston", "Morris"]);
    assert_eq!(texts(&c, "legend"), ["1931", "1932"]);
    assert!(tips(&c).contains(&"site: Morris\nSum of yield: 15\nyear: 1931"));
    let rects: Vec<([f64; 4], String)> = marks(&c, "bar")
        .iter()
        .map(|e| (e.rect(), e.get("fill").unwrap().to_string()))
        .collect();
    assert_eq!(rects.len(), 4);
    let mut columns: Vec<(i64, Vec<Segment>)> = Vec::new();
    for ([x, y, _w, h], fill) in rects {
        let key = x.round() as i64;
        match columns.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push((y, h, fill)),
            None => columns.push((key, vec![(y, h, fill)])),
        }
    }
    columns.sort_by_key(|(k, _)| *k);
    let mut sorted: Vec<Vec<Segment>> = columns
        .into_iter()
        .map(|(_, mut v)| {
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
            v
        })
        .collect();
    let morris = sorted.pop().unwrap();
    let crook = sorted.pop().unwrap();
    // Morris：1931 的 15 在下方，1932 的 20 叠在其上，总高 35，Crookston 总高 45
    let unit = morris[1].1 / 15.0;
    assert_eq!(morris[1].2, "#4c78a8");
    assert_close(morris[0].1, 20.0 * unit, 0.3);
    assert_close(morris[0].0 + morris[0].1, morris[1].0, 0.2);
    assert_close(crook[0].0, morris[0].0 - 10.0 * unit, 0.3);
}

#[test]
fn vegalite_unsupported() {
    let base = json!({"data": {"values": [{"a": 1, "b": 2}]}, "mark": "point",
                      "encoding": {"x": {"field": "a", "type": "quantitative"},
                                   "y": {"field": "b", "type": "quantitative"}}});
    let with = |path: &str, v: Value| {
        let mut s = base.clone();
        match path {
            "encoding" => {
                for (k, x) in v.as_object().unwrap() {
                    s["encoding"][k] = x.clone();
                }
            }
            key => s[key] = v,
        }
        s
    };
    let cases = [
        (
            "layer",
            json!({"layer": [base, base], "data": base["data"]}),
        ),
        (
            "facet",
            with(
                "encoding",
                json!({"column": {"field": "a", "type": "nominal"}}),
            ),
        ),
        ("url", with("data", json!({"url": "data/cars.json"}))),
        (
            "time unit",
            with(
                "encoding",
                json!({"x": {"field": "a", "type": "temporal", "timeUnit": "month"}}),
            ),
        ),
        (
            "transform",
            with("transform", json!([{"filter": "datum.a > 0"}])),
        ),
        (
            "bound input",
            with(
                "params",
                json!([{"name": "p", "value": 1, "bind": {"input": "range"}}]),
            ),
        ),
        (
            "condition",
            with(
                "encoding",
                json!({"color": {"condition": {"param": "p", "value": "red"}, "value": "grey"}}),
            ),
        ),
        ("text mark", with("mark", json!("text"))),
    ];
    for (name, spec) in cases {
        assert!(render(VL5, &spec, 640, 360, None, &en).is_none(), "{name}");
    }
    let mut bad_date = with("encoding", json!({"x": {"field": "a", "type": "temporal"}}));
    bad_date["data"] = json!({"values": [{"a": "yesterday", "b": 1}]});
    assert!(render(VL5, &bad_date, 640, 360, None, &en).is_none());
}

fn animated() -> Value {
    let play = json!({"label": "Play", "method": "animate",
                      "args": [null, {"frame": {"duration": 250, "redraw": false}}]});
    let pause = json!({"label": "Pause", "method": "animate",
                       "args": [[null], {"frame": {"duration": 0}, "mode": "immediate"}]});
    let steps: Vec<Value> = [2000, 2001]
        .iter()
        .map(|y| json!({"label": format!("year {y}"), "method": "animate", "args": [[y.to_string()], {}]}))
        .collect();
    json!({
        "data": [{"type": "bar", "x": ["a", "b"], "y": [1, 2], "name": "n"}],
        "layout": {"yaxis": {"range": [0, 10]},
                   "updatemenus": [{"type": "buttons", "buttons": [play, pause]}],
                   "sliders": [{"steps": steps}]},
        "frames": [{"name": "2000", "data": [{"y": [1, 2]}]},
                   {"name": "2001", "data": [{"y": [4, 8]}], "traces": [0]}],
    })
}

#[test]
fn frames_merge_with_labels_and_duration() {
    let anim = animation(&animated()).expect("animation expected");
    assert_eq!(
        anim.labels,
        Some(vec!["year 2000".to_string(), "year 2001".to_string()])
    );
    assert_eq!(
        (anim.durations.as_slice(), anim.loop_mode),
        (&[250u64][..], "once")
    );
    assert!(!anim.autoplay);
    let heights: Vec<f64> = anim
        .frames
        .iter()
        .map(|c| marks(c, "bar").iter().map(|b| b.f("height")).sum())
        .collect();
    // 第二帧的柱高是第一帧的 4 倍，坐标范围固定。
    assert_close(heights[1] / heights[0], 4.0, 0.001);
    assert_eq!(anim.width, Some(anim.frames[0].width));
}
