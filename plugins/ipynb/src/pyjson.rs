//! 按 notebook 文件写入器的排版方式生成 JSON 文本。

use serde_json::{Number, Value};

/// 值的写出方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style {
    pub indent: Option<String>,
    pub sort_keys: bool,
    pub ensure_ascii: bool,
    pub item_sep: String,
    pub key_sep: String,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            indent: Some(" ".to_owned()),
            sort_keys: true,
            ensure_ascii: false,
            item_sep: ",".to_owned(),
            key_sep: ": ".to_owned(),
        }
    }
}

/// 读回来是同一个浮点数的最短文本，大于等于 1e16 或小于 1e-4 时用指数形式。
pub fn float(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_owned();
    }
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let point = exponent.parse::<i32>().unwrap_or(0) + 1;
    let sign = if value < 0.0 { "-" } else { "" };
    let count = digits.len() as i32;
    if point <= -4 || point > 16 {
        let mut text = digits[..1].to_owned();
        if digits.len() > 1 {
            text.push('.');
            text.push_str(&digits[1..]);
        }
        let exp = point - 1;
        let exp_sign = if exp < 0 { '-' } else { '+' };
        return format!("{sign}{text}e{exp_sign}{:02}", exp.abs());
    }
    if point <= 0 {
        format!("{sign}0.{}{digits}", "0".repeat((-point) as usize))
    } else if point >= count {
        format!("{sign}{digits}{}.0", "0".repeat((point - count) as usize))
    } else {
        let at = point as usize;
        format!("{sign}{}.{}", &digits[..at], &digits[at..])
    }
}

/// 输出 JSON 数字，整数按原样，浮点数用 `float` 的写法。
pub fn number(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float(n.as_f64().unwrap_or(0.0))
    }
}

/// 追加一个 JSON 字符串字面量。
pub fn string(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if ensure_ascii && !c.is_ascii() => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 值的 JSON 文本。文本内的换行只来自 `style.indent`。
pub fn dumps(value: &Value, style: &Style) -> String {
    let mut out = String::new();
    write(&mut out, value, style, 0);
    out
}

fn newline(out: &mut String, style: &Style, level: usize) {
    if let Some(indent) = &style.indent {
        out.push('\n');
        for _ in 0..level {
            out.push_str(indent);
        }
    }
}

fn write(out: &mut String, value: &Value, style: &Style, level: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&number(n)),
        Value::String(s) => string(out, s, style.ensure_ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(&style.item_sep);
                }
                newline(out, style, level + 1);
                write(out, item, style, level + 1);
            }
            newline(out, style, level);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            let mut entries: Vec<_> = map.iter().collect();
            if style.sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(&style.item_sep);
                }
                newline(out, style, level + 1);
                string(out, key, style.ensure_ascii);
                out.push_str(&style.key_sep);
                write(out, item, style, level + 1);
            }
            newline(out, style, level);
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_read_like_python_reprs() {
        for (value, text) in [
            (100.0, "100.0"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (-2.5, "-2.5"),
            (123456.789, "123456.789"),
        ] {
            assert_eq!(float(value), text);
        }
    }

    #[test]
    fn layout_follows_the_style() {
        let value = json!({"b": [1, 2], "a": {}, "c": "é\n"});
        let style = Style {
            ensure_ascii: true,
            ..Style::default()
        };
        assert_eq!(
            dumps(&value, &style),
            "{\n \"a\": {},\n \"b\": [\n  1,\n  2\n ],\n \"c\": \"\\u00e9\\n\"\n}"
        );
        let compact = Style {
            indent: None,
            sort_keys: false,
            ensure_ascii: false,
            item_sep: ", ".to_owned(),
            key_sep: ": ".to_owned(),
        };
        assert_eq!(dumps(&json!({"x": [1, 2]}), &compact), "{\"x\": [1, 2]}");
    }
}
