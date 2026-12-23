//! 数值、文本与 JSON 值的辅助函数，行为与图表数据常见的文本格式一致。

use serde_json::Value;
use std::cell::Cell;

thread_local! {
    static FAILED: Cell<bool> = const { Cell::new(false) };
}

/// 标记当前绘制已失败，调用方在绘制结束后丢弃结果。
pub(crate) fn bail() {
    FAILED.with(|f| f.set(true));
}

/// 读取并清除失败标记。
pub(crate) fn take_failed() -> bool {
    FAILED.with(|f| f.replace(false))
}

pub(crate) fn failed() -> bool {
    FAILED.with(Cell::get)
}

pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub(crate) fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

pub(crate) fn split_ws(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|p| !p.is_empty()).collect()
}

/// 按换行符拆分，识别的换行符与常见的文本行定义一致。
pub(crate) fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0;
    while i < bytes.len() {
        let (pos, c) = bytes[i];
        let is_break = matches!(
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
        if is_break {
            out.push(&s[start..pos]);
            let mut next = pos + c.len_utf8();
            if c == '\r' && i + 1 < bytes.len() && bytes[i + 1].1 == '\n' {
                next += 1;
                i += 1;
            }
            start = next;
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

pub(crate) fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

pub(crate) fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

// 数值转文本

/// 浮点数的最短往返文本，指数小于 -4 或不小于 16 时使用科学计数法。
pub(crate) fn float_repr(v: f64) -> String {
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v < 0.0 { "-inf".into() } else { "inf".into() };
    }
    let sci = format!("{v:e}");
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (neg, mant) = match mant.strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, mant),
    };
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if (-4..16).contains(&exp) {
        out.push_str(&place_digits(&digits, exp, true));
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push_str(&exp_text(exp));
    }
    out
}

fn exp_text(exp: i32) -> String {
    format!("e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// 把有效数字按十进制指数摆放，`dot0` 为真时整数补 `.0`。
fn place_digits(digits: &str, exp: i32, dot0: bool) -> String {
    let n = digits.len() as i32;
    if exp < 0 {
        let mut s = String::from("0.");
        for _ in 0..(-exp - 1) {
            s.push('0');
        }
        s.push_str(digits);
        return s;
    }
    if exp + 1 >= n {
        let mut s = String::from(digits);
        for _ in 0..(exp + 1 - n) {
            s.push('0');
        }
        if dot0 {
            s.push_str(".0");
        }
        s
    } else {
        let k = (exp + 1) as usize;
        format!("{}.{}", &digits[..k], &digits[k..])
    }
}

fn non_finite(v: f64) -> Option<String> {
    if v.is_nan() {
        Some("nan".into())
    } else if v.is_infinite() {
        Some(if v < 0.0 { "-inf".into() } else { "inf".into() })
    } else {
        None
    }
}

/// 有效数字位数为 `prec` 的通用格式，去掉末尾的零。
pub(crate) fn fmt_g(v: f64, prec: usize) -> String {
    fmt_g_alt(v, prec, false, false)
}

fn fmt_g_alt(v: f64, prec: usize, keep_zeros: bool, dot0: bool) -> String {
    if let Some(s) = non_finite(v) {
        return s;
    }
    let p = prec.max(1);
    let sci = format!("{:.*e}", p - 1, v);
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (neg, mant) = match mant.strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, mant),
    };
    let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    let limit = if dot0 { p as i32 - 1 } else { p as i32 };
    if exp < -4 || exp >= limit {
        if !keep_zeros {
            while digits.len() > 1 && digits.ends_with('0') {
                digits.pop();
            }
        }
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        } else if keep_zeros {
            out.push('.');
        }
        out.push_str(&exp_text(exp));
        return out;
    }
    let mut body = place_digits(&digits, exp, false);
    if body.contains('.') {
        if !keep_zeros {
            while body.ends_with('0') {
                body.pop();
            }
            if body.ends_with('.') {
                body.pop();
            }
        }
    } else if keep_zeros {
        body.push('.');
    }
    if dot0 && !body.contains('.') {
        body.push_str(".0");
    }
    out.push_str(&body);
    out
}

pub(crate) fn fmt_f(v: f64, prec: usize) -> String {
    non_finite(v).unwrap_or_else(|| format!("{v:.prec$}"))
}

fn fmt_e(v: f64, prec: usize) -> String {
    if let Some(s) = non_finite(v) {
        return s;
    }
    let sci = format!("{v:.prec$e}");
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    format!("{mant}{}", exp_text(exp))
}

/// 浮点数求和，使用补偿算法减小累加误差。
pub(crate) fn py_sum(values: &[f64]) -> f64 {
    let mut result = 0.0f64;
    let mut c = 0.0f64;
    for &x in values {
        let t = result + x;
        if result.abs() >= x.abs() {
            c += (result - t) + x;
        } else {
            c += (x - t) + result;
        }
        result = t;
    }
    if c != 0.0 && c.is_finite() {
        result += c;
    }
    result
}

/// 一位小数的四舍五入（偶数优先），结果以浮点数返回。
pub(crate) fn round1(v: f64) -> f64 {
    if !v.is_finite() {
        return v;
    }
    format!("{v:.1}").parse().unwrap_or(v)
}

/// 先按 `digits` 位有效数字格式化再解析回浮点数。
pub(crate) fn round_sig(v: f64, digits: usize) -> f64 {
    fmt_g(v, digits).parse().unwrap_or(v)
}

// 文本转数值

fn strip_underscores(s: &str) -> Option<String> {
    if !s.contains('_') {
        return Some(s.to_string());
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if *c == '_' {
            let before = i > 0 && chars[i - 1].is_ascii_digit();
            let after = i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
            if !(before && after) {
                return None;
            }
        } else {
            out.push(*c);
        }
    }
    Some(out)
}

/// 解析浮点数文本，两端的空白、数字间的下划线、`inf` 与 `nan` 均被接受。
pub(crate) fn parse_float(s: &str) -> Option<f64> {
    let s = crate::digits::ascii_digits(s);
    let t = s.trim_matches(char::is_whitespace);
    if t.is_empty() {
        return None;
    }
    let t = strip_underscores(t)?;
    if !t.is_ascii() || t.contains(|c: char| c.is_whitespace()) {
        return None;
    }
    let body = t.trim_start_matches(['+', '-']);
    if t.len() - body.len() > 1 {
        return None;
    }
    t.parse::<f64>().ok()
}

/// 解析整数文本，两端的空白、符号与数字间的下划线均被接受。
pub(crate) fn parse_int(s: &str) -> Option<i64> {
    let s = crate::digits::ascii_digits(s);
    let t = s.trim_matches(char::is_whitespace);
    let t = strip_underscores(t)?;
    let body = t.strip_prefix(['+', '-']).unwrap_or(&t);
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    t.parse::<i64>().ok()
}

// JSON 值

pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// 数值（布尔值除外）。
pub(crate) fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// 有限的数值（布尔值除外）。
pub(crate) fn finite(v: Option<&Value>) -> Option<f64> {
    v.and_then(as_num).filter(|f| f.is_finite())
}

pub(crate) fn is_str(v: Option<&Value>, s: &str) -> bool {
    matches!(v, Some(Value::String(t)) if t == s)
}

/// 取对象，缺失或为假值时为空对象，真值但不是对象时记为失败。
pub(crate) fn obj_or_empty(v: Option<&Value>) -> Option<&serde_json::Map<String, Value>> {
    static EMPTY: std::sync::OnceLock<serde_json::Map<String, Value>> = std::sync::OnceLock::new();
    match v {
        Some(Value::Object(o)) => Some(o),
        v if !truthy(v) => Some(EMPTY.get_or_init(serde_json::Map::new)),
        _ => {
            bail();
            None
        }
    }
}

/// 字符串化，规则与浮点数、整数、布尔值、容器的常见文本表示一致。
pub(crate) fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => repr_of(v),
    }
}

pub(crate) fn repr_of(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                float_repr(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::String(s) => repr_str(s),
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(repr_of).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(o) => {
            let items: Vec<String> = o
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr_of(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// 字符是否可直接显示。控制、格式、分隔、私用和未分配的字符不可直接显示。
fn is_printable(c: char) -> bool {
    let cp = c as u32;
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let format_chars = matches!(cp,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890 | 0x891 | 0x8e2 | 0x180e
        | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x2064 | 0x2066..=0x206f | 0xfeff
        | 0xfff9..=0xfffb | 0x110bd | 0x110cd | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a
        | 0xe0001 | 0xe0020..=0xe007f);
    let private = matches!(cp, 0xe000..=0xf8ff | 0xf0000..=0x10ffff);
    let noncharacter = matches!(cp, 0xfdd0..=0xfdef) || (cp & 0xfffe) == 0xfffe;
    !(format_chars || private || noncharacter)
}

pub(crate) fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !is_printable(c) => {
                let cp = c as u32;
                if cp < 0x100 {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else if cp < 0x10000 {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

// 标签与实体

/// 按序去掉形如 `<...>` 的标签。
pub(crate) fn strip_tags(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<'
            && i + 1 < chars.len()
            && chars[i + 1] != '>'
            && let Some(off) = chars[i + 1..].iter().position(|c| *c == '>')
        {
            i += off + 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 把 `<br>`、`<br/>`（不区分大小写，允许空白）替换为 `with`。
pub(crate) fn replace_br(text: &str, with: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<'
            && let Some(end) = match_br(&chars, i)
        {
            out.push_str(with);
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn match_br(chars: &[char], i: usize) -> Option<usize> {
    let lower = |k: usize| chars.get(k).map(|c| c.to_ascii_lowercase());
    if lower(i + 1) != Some('b') || lower(i + 2) != Some('r') {
        return None;
    }
    let mut j = i + 3;
    while chars.get(j).is_some_and(|c| is_space(*c)) {
        j += 1;
    }
    if chars.get(j) == Some(&'/') {
        j += 1;
    }
    (chars.get(j) == Some(&'>')).then_some(j + 1)
}

/// 去掉 `<extra>...</extra>` 片段。
pub(crate) fn remove_extra(text: &str) -> String {
    let lower: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let chars: Vec<char> = text.chars().collect();
    let open: Vec<char> = "<extra>".chars().collect();
    let close: Vec<char> = "</extra>".chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if lower[i..].starts_with(&open) {
            let from = i + open.len();
            if let Some(off) = (from..chars.len()).find(|k| lower[*k..].starts_with(&close)) {
                i = off + close.len();
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub(crate) fn html_unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '&' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match charref_at(&chars, i + 1) {
            Some((body, end)) => {
                out.push_str(&replace_charref(&body));
                i = end;
            }
            None => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// 在 `&` 之后匹配字符引用，返回其内容和结束位置。
fn charref_at(chars: &[char], start: usize) -> Option<(String, usize)> {
    let c = *chars.get(start)?;
    let take_while = |from: usize, pred: &dyn Fn(char) -> bool| {
        let mut j = from;
        while j < chars.len() && pred(chars[j]) {
            j += 1;
        }
        j
    };
    if c == '#' {
        let hex = matches!(chars.get(start + 1), Some('x' | 'X'));
        let from = if hex { start + 2 } else { start + 1 };
        let end = if hex {
            take_while(from, &|c| c.is_ascii_hexdigit())
        } else {
            take_while(from, &|c| c.is_ascii_digit())
        };
        if end == from {
            return None;
        }
        let end = if chars.get(end) == Some(&';') {
            end + 1
        } else {
            end
        };
        return Some((chars[start..end].iter().collect(), end));
    }
    let stop = |c: char| matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';');
    let mut j = start;
    while j < chars.len() && j - start < 32 && !stop(chars[j]) {
        j += 1;
    }
    if j == start {
        return None;
    }
    let end = if chars.get(j) == Some(&';') { j + 1 } else { j };
    Some((chars[start..end].iter().collect(), end))
}

fn entity(key: &str) -> Option<&'static str> {
    let (name, semi) = match key.strip_suffix(';') {
        Some(n) => (n, true),
        None => (key, false),
    };
    if !semi && !crate::entities::LEGACY.contains(&name) {
        return None;
    }
    crate::entities::ENTITIES
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| crate::entities::ENTITIES[i].1)
}

fn replace_charref(body: &str) -> String {
    if let Some(rest) = body.strip_prefix('#') {
        let rest = rest.trim_end_matches(';');
        let num = match rest.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok(),
            None => rest.parse::<u32>().ok(),
        }
        .unwrap_or(u32::MAX);
        return numeric_ref(num);
    }
    if let Some(s) = entity(body) {
        return s.to_string();
    }
    let chars: Vec<char> = body.chars().collect();
    for x in (2..chars.len()).rev() {
        let head: String = chars[..x].iter().collect();
        if let Some(s) = entity(&head) {
            let tail: String = chars[x..].iter().collect();
            return format!("{s}{tail}");
        }
    }
    format!("&{body}")
}

fn numeric_ref(num: u32) -> String {
    const CP1252: [char; 32] = [
        '\u{20ac}', '\u{81}', '\u{201a}', '\u{192}', '\u{201e}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2c6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8d}', '\u{17d}',
        '\u{8f}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2dc}', '\u{2122}', '\u{161}', '\u{203a}', '\u{153}', '\u{9d}', '\u{17e}',
        '\u{178}',
    ];
    match num {
        0 => return "\u{fffd}".into(),
        0x0d => return "\r".into(),
        0x80..=0x9f => return CP1252[(num - 0x80) as usize].to_string(),
        _ => {}
    }
    if (0xd800..=0xdfff).contains(&num) || num > 0x10ffff {
        return "\u{fffd}".into();
    }
    let invalid = matches!(num, 1..=8 | 0x0b | 0x0e..=0x1f | 0x7f | 0xfdd0..=0xfdef)
        || (num & 0xfffe) == 0xfffe;
    if invalid {
        return String::new();
    }
    char::from_u32(num).map(String::from).unwrap_or_default()
}

// 日期与时间

const US_PER_DAY: i64 = 86_400_000_000;
/// 0001-01-01 与 9999-12-31 23:59:59.999999 对应的自 1970 年起的微秒数。
const MIN_US: i64 = -62_135_596_800_000_000;
const MAX_US: i64 = 253_402_300_799_999_999;

/// UTC 时间，内部为自 1970-01-01 起的微秒数。
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Dt(pub i64);

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
    }
}

impl Dt {
    /// 构造时间，字段越界或年份不在 1 到 9999 时返回 `None`。
    pub(crate) fn new(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64, us: i64) -> Option<Dt> {
        if !(1..=9999).contains(&y)
            || !(1..=12).contains(&mo)
            || d < 1
            || d > days_in_month(y, mo)
            || !(0..24).contains(&h)
            || !(0..60).contains(&mi)
            || !(0..60).contains(&s)
            || !(0..1_000_000).contains(&us)
        {
            return None;
        }
        let days = days_from_civil(y, mo, d);
        Some(Dt(days * US_PER_DAY
            + ((h * 60 + mi) * 60 + s) * 1_000_000
            + us))
    }

    /// 毫秒数转时间，超出 1 到 9999 年时返回 `None`。
    pub(crate) fn from_ms(ms: f64) -> Option<Dt> {
        if !ms.is_finite() {
            return None;
        }
        let us = (ms * 1000.0).round_ties_even();
        if !(MIN_US as f64..=MAX_US as f64).contains(&us) {
            return None;
        }
        Some(Dt(us as i64))
    }

    pub(crate) fn plus_minutes(self, minutes: i64) -> Option<Dt> {
        let us = self.0.checked_add(minutes * 60_000_000)?;
        (MIN_US..=MAX_US).contains(&us).then_some(Dt(us))
    }

    pub(crate) fn ms(self) -> f64 {
        self.0 as f64 / 1000.0
    }

    fn days(self) -> i64 {
        self.0.div_euclid(US_PER_DAY)
    }

    fn day_us(self) -> i64 {
        self.0.rem_euclid(US_PER_DAY)
    }

    pub(crate) fn ymd(self) -> (i64, i64, i64) {
        civil_from_days(self.days())
    }

    pub(crate) fn year(self) -> i64 {
        self.ymd().0
    }

    pub(crate) fn month(self) -> i64 {
        self.ymd().1
    }

    pub(crate) fn day(self) -> i64 {
        self.ymd().2
    }

    pub(crate) fn hour(self) -> i64 {
        self.day_us() / 3_600_000_000
    }

    pub(crate) fn minute(self) -> i64 {
        self.day_us() / 60_000_000 % 60
    }

    pub(crate) fn second(self) -> i64 {
        self.day_us() / 1_000_000 % 60
    }

    pub(crate) fn micro(self) -> i64 {
        self.day_us() % 1_000_000
    }

    /// 周一为 0 的星期序号。
    pub(crate) fn weekday(self) -> i64 {
        (self.days() + 3).rem_euclid(7)
    }

    fn yday(self) -> i64 {
        self.days() - days_from_civil(self.year(), 1, 1) + 1
    }

    pub(crate) fn same_date(self, other: Dt) -> bool {
        self.days() == other.days()
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// 按 C 语言环境的规则格式化时间，不认识的指令原样保留。
pub(crate) fn strftime(dt: Dt, fmt: &str) -> String {
    let mut out = String::new();
    let mut it = fmt.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(d) = it.next() else {
            out.push('%');
            break;
        };
        let (y, mo, day) = dt.ymd();
        let hour12 = if dt.hour() % 12 == 0 {
            12
        } else {
            dt.hour() % 12
        };
        match d {
            'Y' => out.push_str(&format!("{y:04}")),
            'y' => out.push_str(&format!("{:02}", y % 100)),
            'm' => out.push_str(&format!("{mo:02}")),
            'd' => out.push_str(&format!("{day:02}")),
            'e' => out.push_str(&format!("{day:2}")),
            'H' => out.push_str(&format!("{:02}", dt.hour())),
            'I' => out.push_str(&format!("{hour12:02}")),
            'M' => out.push_str(&format!("{:02}", dt.minute())),
            'S' => out.push_str(&format!("{:02}", dt.second())),
            'f' => out.push_str(&format!("{:06}", dt.micro())),
            'j' => out.push_str(&format!("{:03}", dt.yday())),
            'p' => out.push_str(if dt.hour() < 12 { "AM" } else { "PM" }),
            'b' | 'h' => out.push_str(&MONTHS[(mo - 1) as usize][..3]),
            'B' => out.push_str(MONTHS[(mo - 1) as usize]),
            'a' => out.push_str(&WEEKDAYS[dt.weekday() as usize][..3]),
            'A' => out.push_str(WEEKDAYS[dt.weekday() as usize]),
            'w' => out.push_str(&format!("{}", (dt.weekday() + 1) % 7)),
            'u' => out.push_str(&format!("{}", dt.weekday() + 1)),
            'z' => out.push_str("+0000"),
            'Z' => out.push_str("UTC"),
            'F' => out.push_str(&format!("{y:04}-{mo:02}-{day:02}")),
            'T' | 'X' => out.push_str(&format!(
                "{:02}:{:02}:{:02}",
                dt.hour(),
                dt.minute(),
                dt.second()
            )),
            'R' => out.push_str(&format!("{:02}:{:02}", dt.hour(), dt.minute())),
            'D' | 'x' => out.push_str(&format!("{mo:02}/{day:02}/{:02}", y % 100)),
            'c' => out.push_str(&format!(
                "{} {} {day:2} {:02}:{:02}:{:02} {y:04}",
                &WEEKDAYS[dt.weekday() as usize][..3],
                &MONTHS[(mo - 1) as usize][..3],
                dt.hour(),
                dt.minute(),
                dt.second()
            )),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

// 格式说明

/// 格式说明中宽度与精度的上限，超出时视为无效。
const MAX_SPEC_NUMBER: usize = 1 << 20;

struct Spec {
    fill: char,
    align: Option<char>,
    sign: char,
    zero_neg: bool,
    alt: bool,
    zero: bool,
    width: usize,
    grouping: Option<char>,
    prec: Option<usize>,
    ty: Option<char>,
}

fn parse_spec(spec: &str) -> Option<Spec> {
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0;
    let mut s = Spec {
        fill: ' ',
        align: None,
        sign: '-',
        zero_neg: false,
        alt: false,
        zero: false,
        width: 0,
        grouping: None,
        prec: None,
        ty: None,
    };
    let is_align = |c: char| matches!(c, '<' | '>' | '=' | '^');
    if chars.len() >= 2 && is_align(chars[1]) {
        s.fill = chars[0];
        s.align = Some(chars[1]);
        i = 2;
    } else if !chars.is_empty() && is_align(chars[0]) {
        s.align = Some(chars[0]);
        i = 1;
    }
    if i < chars.len() && matches!(chars[i], '+' | '-' | ' ') {
        s.sign = chars[i];
        i += 1;
    }
    if i < chars.len() && chars[i] == 'z' {
        s.zero_neg = true;
        i += 1;
    }
    if i < chars.len() && chars[i] == '#' {
        s.alt = true;
        i += 1;
    }
    if i < chars.len() && chars[i] == '0' {
        s.zero = true;
        i += 1;
    }
    let from = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i > from {
        s.width = chars[from..i].iter().collect::<String>().parse().ok()?;
    }
    if i < chars.len() && matches!(chars[i], ',' | '_') {
        s.grouping = Some(chars[i]);
        i += 1;
    }
    if i < chars.len() && chars[i] == '.' {
        i += 1;
        let from = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i == from {
            return None;
        }
        s.prec = Some(chars[from..i].iter().collect::<String>().parse().ok()?);
    }
    if i < chars.len() {
        s.ty = Some(chars[i]);
        i += 1;
    }
    if i < chars.len() || s.width > MAX_SPEC_NUMBER || s.prec.is_some_and(|p| p > MAX_SPEC_NUMBER) {
        return None;
    }
    if s.zero && s.align.is_none() {
        s.fill = '0';
        s.align = Some('=');
    }
    Some(s)
}

fn group_digits(digits: &str, sep: char, min_len: usize) -> String {
    let group = |d: &str| {
        let n = d.len();
        let mut out = String::new();
        for (i, c) in d.chars().enumerate() {
            if i > 0 && (n - i).is_multiple_of(3) {
                out.push(sep);
            }
            out.push(c);
        }
        out
    };
    let mut d = digits.to_string();
    let mut g = group(&d);
    while g.len() < min_len {
        d.insert(0, '0');
        g = group(&d);
    }
    g
}

/// 按宽度、填充与对齐排版，`body` 为不含符号的数字文本。
fn pad(spec: &Spec, sign: &str, body: &str, grouped: Option<(&str, &str)>) -> String {
    let align = spec.align.unwrap_or('>');
    let mut body = body.to_string();
    if let (Some((int, rest)), Some(sep)) = (grouped, spec.grouping) {
        let min = if align == '=' && spec.fill == '0' {
            spec.width
                .saturating_sub(sign.chars().count() + rest.chars().count())
        } else {
            0
        };
        body = format!("{}{rest}", group_digits(int, sep, min));
    }
    let len = sign.chars().count() + body.chars().count();
    let gap = spec.width.saturating_sub(len);
    let fill = |n: usize| spec.fill.to_string().repeat(n);
    match align {
        '<' => format!("{sign}{body}{}", fill(gap)),
        '^' => format!("{}{sign}{body}{}", fill(gap / 2), fill(gap - gap / 2)),
        '=' => format!("{sign}{}{body}", fill(gap)),
        _ => format!("{}{sign}{body}", fill(gap)),
    }
}

/// 把浮点数按格式说明转为文本，说明无效时返回 `None`。
pub(crate) fn format_float(value: f64, spec: &str) -> Option<String> {
    let s = parse_spec(spec)?;
    if s.grouping.is_some() && s.ty == Some('n') {
        return None;
    }
    let ty = s.ty;
    let neg = value.is_sign_negative() && !value.is_nan();
    let mag = value.abs();
    let upper = matches!(ty, Some('E' | 'F' | 'G'));
    let mut body = match ty {
        Some('e' | 'E') => fmt_e(mag, s.prec.unwrap_or(6)),
        Some('f' | 'F') => fmt_f(mag, s.prec.unwrap_or(6)),
        Some('g' | 'G' | 'n') => fmt_g_alt(mag, s.prec.unwrap_or(6), s.alt, false),
        Some('%') => {
            let t = fmt_f(mag * 100.0, s.prec.unwrap_or(6));
            if mag.is_finite() {
                format!("{t}%")
            } else {
                format!("{}%", non_finite(mag)?)
            }
        }
        None => match s.prec {
            None => {
                if mag.is_finite() {
                    float_repr(mag)
                } else {
                    non_finite(mag)?
                }
            }
            Some(p) => fmt_g_alt(mag, p, s.alt, true),
        },
        _ => return None,
    };
    if s.alt && matches!(ty, Some('f' | 'F' | 'e' | 'E')) && s.prec == Some(0) {
        let at = body.find(['e', 'E']).unwrap_or(body.len());
        body.insert(at, '.');
    }
    if upper {
        body = body.to_uppercase();
    }
    let negative = neg && !(s.zero_neg && is_zero_text(&body));
    let sign = if negative {
        "-"
    } else {
        match s.sign {
            '+' => "+",
            ' ' => " ",
            _ => "",
        }
    };
    let finite = mag.is_finite();
    let cut = body.find(['.', 'e', 'E', '%']).unwrap_or(body.len());
    let (int, rest) = body.split_at(cut);
    if finite && s.grouping.is_some() {
        Some(pad(&s, sign, &body, Some((int, rest))))
    } else {
        Some(pad(&s, sign, &body, None))
    }
}

fn is_zero_text(body: &str) -> bool {
    let mant = body.split(['e', 'E']).next().unwrap_or(body);
    mant.chars().all(|c| matches!(c, '0' | '.' | '%'))
}

/// 把四舍五入后的值按整数的格式说明转为文本，说明无效时返回 `None`。
pub(crate) fn format_int(value: f64, spec: &str) -> Option<String> {
    let s = parse_spec(spec)?;
    if s.ty != Some('d') || s.prec.is_some() {
        return None;
    }
    if !value.is_finite() {
        return None;
    }
    let text = format!("{:.0}", value.round_ties_even());
    let (neg, digits) = match text.strip_prefix('-') {
        Some(d) => (true, d.to_string()),
        None => (false, text),
    };
    let neg = neg && digits != "0";
    let sign = if neg {
        "-"
    } else {
        match s.sign {
            '+' => "+",
            ' ' => " ",
            _ => "",
        }
    };
    Some(pad(&s, sign, &digits, Some((&digits, ""))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_and_repr_formats() {
        let g: Vec<String> = [
            (0.5, 6),
            (1234567.0, 6),
            (0.0001, 6),
            (0.00001234, 6),
            (100.0, 3),
            (45.45454545, 3),
            (-0.0, 6),
        ]
        .iter()
        .map(|(v, p)| fmt_g(*v, *p))
        .collect();
        assert_eq!(
            g,
            [
                "0.5",
                "1.23457e+06",
                "0.0001",
                "1.234e-05",
                "100",
                "45.5",
                "-0"
            ]
        );
        let r: Vec<String> = [1e16, 0.1, 1e-5, 123456789012345680.0, 100.0, -2.5e-7]
            .iter()
            .map(|v| float_repr(*v))
            .collect();
        assert_eq!(
            r,
            [
                "1e+16",
                "0.1",
                "1e-05",
                "1.2345678901234568e+17",
                "100.0",
                "-2.5e-07"
            ]
        );
    }

    #[test]
    fn format_specs() {
        let cases = [
            (".2f", 1.23456, "1.23"),
            (",.1f", 1234567.891, "1,234,567.9"),
            ("+.3e", 12345.678, "+1.235e+04"),
            (".1%", 0.4567, "45.7%"),
            ("08.2f", -1.23456, "-0001.23"),
            (">10.3f", 1.23456, "     1.235"),
            ("^9.1f", 2.5, "   2.5   "),
            (".3", 1234567.0, "1.23e+06"),
            (".3", 1.0, "1.0"),
            ("g", 1e-5, "1e-05"),
            (",", 1234.5, "1,234.5"),
            ("010,.2f", 1234.5, "001,234.50"),
            ("=+9.1f", 2.5, "+     2.5"),
            ("*<8.2f", 2.5, "2.50****"),
            ("#.0f", 3.0, "3."),
            ("e", 0.0, "0.000000e+00"),
            ("z.1f", -0.04, "0.0"),
            (".0f", 0.5, "0"),
            (".0f", 1.5, "2"),
            ("_.0f", 1234567.0, "1_234_567"),
        ];
        for (spec, v, want) in cases {
            assert_eq!(format_float(v, spec).as_deref(), Some(want), "{spec}");
        }
        for spec in ["x", ".f", "5.2s", "d"] {
            assert_eq!(format_float(1.0, spec), None, "{spec}");
        }
        let ints = [
            (",d", 1234567.0, "1,234,567"),
            ("05d", -42.0, "-0042"),
            ("+d", 5.0, "+5"),
            ("^7d", 12.0, "  12   "),
            ("010,d", 1234.0, "00,001,234"),
        ];
        for (spec, v, want) in ints {
            assert_eq!(format_int(v, spec).as_deref(), Some(want), "{spec}");
        }
    }
}
