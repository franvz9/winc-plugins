//! 按界面限额的计数方式处理字符的文本辅助函数。

use serde_json::Value;

/// 字符数。
pub fn chars(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.chars().count()
    }
}

/// 字符索引 `index` 的字节偏移，超出末尾时为长度。
pub fn byte_at(s: &str, index: usize) -> usize {
    if s.is_ascii() {
        return index.min(s.len());
    }
    s.char_indices().nth(index).map_or(s.len(), |(i, _)| i)
}

/// 前 `count` 个字符。
pub fn head(s: &str, count: usize) -> &str {
    &s[..byte_at(s, count)]
}

/// 后 `count` 个字符。
pub fn tail(s: &str, count: usize) -> &str {
    let total = chars(s);
    &s[byte_at(s, total.saturating_sub(count))..]
}

/// 去掉前 `count` 个字符后的文本。
pub fn skip(s: &str, count: usize) -> &str {
    &s[byte_at(s, count)..]
}

/// 前 `count` 个字符，返回 `String`。
pub fn clip(s: &str, count: usize) -> String {
    head(s, count).to_owned()
}

/// 保留行终止符的行，在换行符、回车、垂直制表、换页、分隔符、`\u{85}`、`\u{2028}` 和 `\u{2029}` 处拆分。
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = s.as_bytes();
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        let breaks = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        let mut end = i + c.len_utf8();
        if c == '\r' && bytes.get(end) == Some(&b'\n') {
            iter.next();
            end += 1;
        }
        lines.push(&s[start..end]);
        start = end;
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// 字符串的 JSON 数组或字符串所包含的字符，连接起来。
pub fn joined(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let mut out = String::new();
            for item in items {
                out.push_str(item.as_str()?);
            }
            Some(out)
        }
        _ => None,
    }
}

/// 长度为 `len` 位的随机小写十六进制字符串。
pub fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len.div_ceil(2)];
    getrandom::fill(&mut bytes).expect("the system provides random bytes");
    let mut out = String::with_capacity(len + 1);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out.truncate(len);
    out
}

/// `bytes` 的小写十六进制文本。
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// JSON 值的文本，标量按 `None`、`True`、`False` 和 Python 式数字显示。容器使用其 JSON 文本。
pub fn show(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => crate::pyjson::number(n),
        other => other.to_string(),
    }
}

/// JSON 值是否为真，空值、零、空文本和空容器为假。
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_matches_the_line_boundaries_of_nbformat() {
        assert_eq!(splitlines("a\nb\r\nc\rd"), ["a\n", "b\r\n", "c\r", "d"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("x\n"), ["x\n"]);
        assert_eq!(splitlines("a\u{2028}b"), ["a\u{2028}", "b"]);
    }
}
