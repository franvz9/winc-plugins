//! SVG 文本的转义与数值格式、颜色解析、色阶和文字宽度估计。

use crate::py::{bail, parse_float, py_max, py_min, round1, strip};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

/// 未指定配色时 plotly 使用的系列颜色。
pub(crate) const PLOTLY_COLORWAY: [&str; 10] = [
    "#1f77b4", "#ff7f0e", "#2ca02c", "#d62728", "#9467bd", "#8c564b", "#e377c2", "#7f7f7f",
    "#bcbd22", "#17becf",
];
/// Vega 的 tableau10 配色，Vega-Lite 分类颜色的默认值。
pub(crate) const TABLEAU10: [&str; 10] = [
    "#4c78a8", "#f58518", "#e45756", "#72b7b2", "#54a24b", "#eeca3b", "#b279a2", "#ff9da6",
    "#9d755d", "#bab0ac",
];

pub(crate) fn categorical(name: &str) -> Option<Vec<String>> {
    let list: &[&str] = match name {
        "tableau10" => &TABLEAU10,
        "category10" => &PLOTLY_COLORWAY,
        "dark2" => &[
            "#1b9e77", "#d95f02", "#7570b3", "#e7298a", "#66a61e", "#e6ab02", "#a6761d", "#666666",
        ],
        "set1" => &[
            "#e41a1c", "#377eb8", "#4daf4a", "#984ea3", "#ff7f00", "#ffff33", "#a65628", "#f781bf",
            "#999999",
        ],
        "set2" => &[
            "#66c2a5", "#fc8d62", "#8da0cb", "#e78ac3", "#a6d854", "#ffd92f", "#e5c494", "#b3b3b3",
        ],
        _ => return None,
    };
    Some(list.iter().map(|s| s.to_string()).collect())
}

const NAMED_TEXT: &str = "\
aliceblue:f0f8ff antiquewhite:faebd7 aqua:00ffff aquamarine:7fffd4 azure:f0ffff \
beige:f5f5dc bisque:ffe4c4 black:000000 blanchedalmond:ffebcd blue:0000ff \
blueviolet:8a2be2 brown:a52a2a burlywood:deb887 cadetblue:5f9ea0 chartreuse:7fff00 \
chocolate:d2691e coral:ff7f50 cornflowerblue:6495ed cornsilk:fff8dc crimson:dc143c \
cyan:00ffff darkblue:00008b darkcyan:008b8b darkgoldenrod:b8860b darkgray:a9a9a9 \
darkgreen:006400 darkgrey:a9a9a9 darkkhaki:bdb76b darkmagenta:8b008b \
darkolivegreen:556b2f darkorange:ff8c00 darkorchid:9932cc darkred:8b0000 \
darksalmon:e9967a darkseagreen:8fbc8f darkslateblue:483d8b darkslategray:2f4f4f \
darkslategrey:2f4f4f darkturquoise:00ced1 darkviolet:9400d3 deeppink:ff1493 \
deepskyblue:00bfff dimgray:696969 dimgrey:696969 dodgerblue:1e90ff firebrick:b22222 \
floralwhite:fffaf0 forestgreen:228b22 fuchsia:ff00ff gainsboro:dcdcdc \
ghostwhite:f8f8ff gold:ffd700 goldenrod:daa520 gray:808080 green:008000 \
greenyellow:adff2f grey:808080 honeydew:f0fff0 hotpink:ff69b4 indianred:cd5c5c \
indigo:4b0082 ivory:fffff0 khaki:f0e68c lavender:e6e6fa lavenderblush:fff0f5 \
lawngreen:7cfc00 lemonchiffon:fffacd lightblue:add8e6 lightcoral:f08080 \
lightcyan:e0ffff lightgoldenrodyellow:fafad2 lightgray:d3d3d3 lightgreen:90ee90 \
lightgrey:d3d3d3 lightpink:ffb6c1 lightsalmon:ffa07a lightseagreen:20b2aa \
lightskyblue:87cefa lightslategray:778899 lightslategrey:778899 \
lightsteelblue:b0c4de lightyellow:ffffe0 lime:00ff00 limegreen:32cd32 linen:faf0e6 \
magenta:ff00ff maroon:800000 mediumaquamarine:66cdaa mediumblue:0000cd \
mediumorchid:ba55d3 mediumpurple:9370db mediumseagreen:3cb371 \
mediumslateblue:7b68ee mediumspringgreen:00fa9a mediumturquoise:48d1cc \
mediumvioletred:c71585 midnightblue:191970 mintcream:f5fffa mistyrose:ffe4e1 \
moccasin:ffe4b5 navajowhite:ffdead navy:000080 oldlace:fdf5e6 olive:808000 \
olivedrab:6b8e23 orange:ffa500 orangered:ff4500 orchid:da70d6 palegoldenrod:eee8aa \
palegreen:98fb98 paleturquoise:afeeee palevioletred:db7093 papayawhip:ffefd5 \
peachpuff:ffdab9 peru:cd853f pink:ffc0cb plum:dda0dd powderblue:b0e0e6 \
purple:800080 rebeccapurple:663399 red:ff0000 rosybrown:bc8f8f royalblue:4169e1 \
saddlebrown:8b4513 salmon:fa8072 sandybrown:f4a460 seagreen:2e8b57 seashell:fff5ee \
sienna:a0522d silver:c0c0c0 skyblue:87ceeb slateblue:6a5acd slategray:708090 \
slategrey:708090 snow:fffafa springgreen:00ff7f steelblue:4682b4 tan:d2b48c \
teal:008080 thistle:d8bfd8 tomato:ff6347 turquoise:40e0d0 violet:ee82ee wheat:f5deb3 \
white:ffffff whitesmoke:f5f5f5 yellow:ffff00 yellowgreen:9acd32";

fn named_colors() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        NAMED_TEXT
            .split_whitespace()
            .filter_map(|i| i.split_once(':'))
            .collect()
    })
}

fn scale_text(key: &str) -> Option<&'static str> {
    Some(match key {
        "viridis" => "440154 482878 3e4989 31688e 26828e 1f9e89 35b779 6ece58 b5de2b fde725",
        "plasma" => "0d0887 46039f 7201a8 9c179e bd3786 d8576b ed7953 fb9f3a fdca26 f0f921",
        "inferno" => "000004 1b0c41 4a0c6b 781c6d a52c60 cf4446 ed6925 fb9b06 f7d13d fcffa4",
        "magma" => "000004 180f3d 440f76 721f81 9e2f7f cd4071 f1605d fd9668 feca8d fcfdbf",
        "cividis" => "00224e 123570 3b496c 575d6d 707173 8a8678 a59c74 c3b369 e1cc55 fee838",
        "blues" => "f7fbff deebf7 c6dbef 9ecae1 6baed6 4292c6 2171b5 08519c 08306b",
        "greens" => "f7fcf5 e5f5e0 c7e9c0 a1d99b 74c476 41ab5d 238b45 006d2c 00441b",
        "greys" => "ffffff f0f0f0 d9d9d9 bdbdbd 969696 737373 525252 252525 000000",
        "reds" => "fff5f0 fee0d2 fcbba1 fc9272 fb6a4a ef3b2c cb181d a50f15 67000d",
        "oranges" => "fff5eb fee6ce fdd0a2 fdae6b fd8d3c f16913 d94801 a63603 7f2704",
        "purples" => "fcfbfd efedf5 dadaeb bcbddc 9e9ac8 807dba 6a51a3 54278f 3f007d",
        "ylgnbu" => "ffffd9 edf8b1 c7e9b4 7fcdbb 41b6c4 1d91c0 225ea8 253494 081d58",
        "ylorrd" => "ffffcc ffeda0 fed976 feb24c fd8d3c fc4e2a e31a1c bd0026 800026",
        "rdbu" => "67001f b2182b d6604d f4a582 fddbc7 f7f7f7 d1e5f0 92c5de 4393c3 2166ac 053061",
        "blueorange" => {
            "134b85 2f78b3 5da2cb 9dcae1 d2e5ef f2f0eb fce0ba fbbe78 f29741 dd6e14 b45208"
        }
        "jet" => "000083 003caa 05ffff ffff00 fa0000 800000",
        "hot" => "000000 e60000 ffd200 ffffff",
        _ => return None,
    })
}

pub(crate) type Rgb = (f64, f64, f64);

/// 把坐标格式化为至多一位小数的文本，非有限值记为失败。
pub(crate) fn num(value: f64) -> String {
    if !value.is_finite() {
        bail();
        return "0".into();
    }
    let s = format!("{value:.1}");
    match s.strip_suffix(".0") {
        Some("-0") => "0".into(),
        Some(int) => int.to_string(),
        None => s,
    }
}

/// 转义 XML 特殊字符，并去掉 XML 中不允许出现的控制字符。
pub(crate) fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\u{fffe}' | '\u{ffff}' => {}
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// 估计无衬线字体下文字的宽度。全角字符按一个字号计，窄字母按三成计。
pub(crate) fn text_width(text: &str, size: f64) -> f64 {
    let mut total = 0.0;
    for ch in text.chars() {
        total += if "iljtfrI.,:;|!'`()[]{} ".contains(ch) {
            0.3
        } else if "mwMW@%".contains(ch) {
            0.85
        } else if ch.is_uppercase() {
            0.68
        } else if (ch as u32) > 0x2E7F && crate::width::is_wide(ch) {
            1.0
        } else {
            0.56
        };
    }
    total * size
}

/// 文字超过 `max_width` 时截断并以省略号结尾。
pub(crate) fn ellipsize(text: &str, size: f64, max_width: f64) -> String {
    if text_width(text, size) <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut head: String = chars[..mid].iter().collect();
        head.push('…');
        if text_width(&head, size) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo > 0 {
        let head: String = chars[..lo].iter().collect();
        format!("{}…", head.trim_end_matches(crate::py::is_space))
    } else {
        "…".into()
    }
}

fn channel(part: &str, scale: f64) -> Option<f64> {
    match part.strip_suffix('%') {
        Some(p) => parse_float(p).map(|v| v * scale / 100.0),
        None => parse_float(part),
    }
}

fn hls_to_rgb(h: f64, l: f64, s: f64) -> Rgb {
    if s == 0.0 {
        return (l, l, l);
    }
    let m2 = if l <= 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let m1 = 2.0 * l - m2;
    let one_third = 1.0 / 3.0;
    let one_sixth = 1.0 / 6.0;
    let two_third = 2.0 / 3.0;
    let v = |hue: f64| {
        let hue = hue.rem_euclid(1.0);
        if hue < one_sixth {
            m1 + (m2 - m1) * hue * 6.0
        } else if hue < 0.5 {
            m2
        } else if hue < two_third {
            m1 + (m2 - m1) * (two_third - hue) * 6.0
        } else {
            m1
        }
    };
    (v(h + one_third), v(h), v(h - one_third))
}

/// 解析 CSS 颜色，返回 `#rrggbb` 和不透明度。无法识别时返回 `None`。
pub(crate) fn parse_color(value: &str) -> Option<(String, f64)> {
    let s = strip(value).to_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let mut h: String = h.to_string();
        if h.len() == 3 || h.len() == 4 {
            h = h.chars().flat_map(|c| [c, c]).collect();
        }
        if (h.len() != 6 && h.len() != 8) || !h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
        {
            return None;
        }
        let alpha = if h.len() == 8 {
            u8::from_str_radix(&h[6..8], 16).ok()? as f64 / 255.0
        } else {
            1.0
        };
        return Some((format!("#{}", &h[..6]), alpha));
    }
    if let Some(parsed) = func_color(&s) {
        return parsed;
    }
    if let Some(hex) = named_colors().get(s.as_str()) {
        return Some((format!("#{hex}"), 1.0));
    }
    (s == "transparent").then(|| ("#000000".to_string(), 0.0))
}

/// 函数形式的颜色。不是函数形式时返回 `None`，是函数形式但无法识别时返回 `Some(None)`。
fn func_color(s: &str) -> Option<Option<(String, f64)>> {
    let open = s.find('(')?;
    let name = &s[..open];
    if !matches!(name, "rgb" | "rgba" | "hsl" | "hsla") {
        return None;
    }
    let inner = s[open + 1..].strip_suffix(')')?;
    if inner.contains(')') {
        return None;
    }
    Some(func_color_parts(name, inner))
}

fn func_color_parts(name: &str, inner: &str) -> Option<(String, f64)> {
    let parts: Vec<&str> = strip(inner)
        .split(|c: char| c == ',' || c == '/' || crate::py::is_space(c))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let alpha = if parts.len() == 4 {
        channel(parts[3], 1.0)?
    } else {
        1.0
    };
    let rgb: Rgb = if name.starts_with("rgb") {
        let c: Vec<f64> = parts[..3]
            .iter()
            .map(|p| channel(p, 255.0).map(|v| py_min(255.0, py_max(0.0, v)) / 255.0))
            .collect::<Option<_>>()?;
        (c[0], c[1], c[2])
    } else {
        let hue = channel(parts[0].strip_suffix("deg").unwrap_or(parts[0]), 1.0)?;
        let mut sat = channel(parts[1], 1.0)?;
        let mut light = channel(parts[2], 1.0)?;
        if !parts[1].ends_with('%') {
            sat /= 100.0;
        }
        if !parts[2].ends_with('%') {
            light /= 100.0;
        }
        hls_to_rgb(hue.rem_euclid(360.0) / 360.0, light, sat)
    };
    Some((rgb_hex(rgb), py_max(0.0, py_min(1.0, alpha))))
}

/// 解析 JSON 值中的颜色，不是文本时返回 `None`。
pub(crate) fn parse_color_value(value: Option<&Value>) -> Option<(String, f64)> {
    match value {
        Some(Value::String(s)) => parse_color(s),
        _ => None,
    }
}

/// 把 `#rrggbb` 转为 0 到 1 的三元组。
pub(crate) fn hex_rgb(color: &str) -> Rgb {
    let c = |i: usize| {
        u8::from_str_radix(color.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f64 / 255.0
    };
    (c(1), c(3), c(5))
}

/// 把 0 到 1 的三元组转为 `#rrggbb`。
pub(crate) fn rgb_hex(rgb: Rgb) -> String {
    let c = |v: f64| (py_max(0.0, py_min(1.0, v)) * 255.0).round_ties_even() as u8;
    format!("#{:02x}{:02x}{:02x}", c(rgb.0), c(rgb.1), c(rgb.2))
}

/// 颜色的相对亮度，用于在色块上选择黑色或白色文字。
pub(crate) fn luminance(color: &str) -> f64 {
    let lin = |c: f64| {
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = hex_rgb(color);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// 连续色阶。`stops` 为按位置排序的 `(位置, 颜色)`。
#[derive(Clone, Debug)]
pub(crate) struct ColorScale {
    stops: Vec<(f64, Rgb)>,
}

impl ColorScale {
    pub(crate) fn new(mut stops: Vec<(f64, Rgb)>) -> ColorScale {
        stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        ColorScale { stops }
    }

    /// 由均匀分布的 `#rrggbb` 颜色列表构造色阶。
    pub(crate) fn ramp(colors: &[String]) -> ColorScale {
        let n = colors.len() as f64 - 1.0;
        ColorScale::new(
            colors
                .iter()
                .enumerate()
                .map(|(i, c)| (if n != 0.0 { i as f64 / n } else { 0.0 }, hex_rgb(c)))
                .collect(),
        )
    }

    pub(crate) fn reversed(&self) -> ColorScale {
        ColorScale::new(self.stops.iter().map(|(t, c)| (1.0 - t, *c)).collect())
    }

    pub(crate) fn at(&self, mut t: f64) -> String {
        let stops = &self.stops;
        if t.is_nan() {
            t = 0.0;
        }
        if t <= stops[0].0 {
            return rgb_hex(stops[0].1);
        }
        for w in stops.windows(2) {
            let ((t0, c0), (t1, c1)) = (w[0], w[1]);
            if t <= t1 {
                let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
                return rgb_hex((
                    c0.0 + (c1.0 - c0.0) * f,
                    c0.1 + (c1.1 - c0.1) * f,
                    c0.2 + (c1.2 - c0.2) * f,
                ));
            }
        }
        rgb_hex(stops[stops.len() - 1].1)
    }
}

/// 按名称查找色阶，名称不区分大小写，`_r` 后缀表示反转。
pub(crate) fn named_scale(name: &str) -> Option<ColorScale> {
    let lower = strip(name).to_lowercase();
    let (key, rev) = match lower.strip_suffix("_r") {
        Some(k) => (k, true),
        None => (lower.as_str(), false),
    };
    let key = match key {
        "yellowgreenblue" => "ylgnbu",
        "yelloworangered" => "ylorrd",
        "redblue" => "rdbu",
        "grays" => "greys",
        k => k,
    };
    let colors: Vec<String> = scale_text(key)?
        .split_whitespace()
        .map(|c| format!("#{c}"))
        .collect();
    let scale = ColorScale::ramp(&colors);
    Some(if rev { scale.reversed() } else { scale })
}

pub(crate) fn named_scale_value(value: Option<&Value>) -> Option<ColorScale> {
    match value {
        Some(Value::String(s)) => named_scale(s),
        _ => None,
    }
}

/// 解析 `[[位置, 颜色], ...]` 形式的色阶。
pub(crate) fn stops_scale(value: Option<&Value>) -> Option<ColorScale> {
    let Some(Value::Array(items)) = value else {
        return None;
    };
    if items.len() < 2 {
        return None;
    }
    let mut stops = Vec::new();
    for item in items {
        let Value::Array(pair) = item else {
            return None;
        };
        if pair.len() != 2 {
            return None;
        }
        let parsed = parse_color_value(Some(&pair[1]))?;
        let pos = crate::py::as_num(&pair[0])?;
        stops.push((pos, hex_rgb(&parsed.0)));
    }
    Some(ColorScale::new(stops))
}

/// 一位小数取整后的值，用于输出热区坐标。
pub(crate) fn r1(v: f64) -> f64 {
    round1(v)
}
