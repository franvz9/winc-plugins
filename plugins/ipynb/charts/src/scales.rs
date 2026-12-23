//! 坐标轴刻度、数值与日期的格式化和日期解析。
//!
//! 时间统一按 UTC 处理，以自 1970-01-01 起的毫秒数表示。

use crate::Translate;
use crate::py::{Dt, bail, fmt_f, fmt_g, strftime, strip};

const SEC: f64 = 1000.0;
const MIN: f64 = 60.0 * SEC;
const HOUR: f64 = 60.0 * MIN;
const DAY: f64 = 24.0 * HOUR;

fn unit_ms(unit: &str) -> f64 {
    match unit {
        "s" => SEC,
        "m" => MIN,
        "h" => HOUR,
        "d" => DAY,
        "w" => 7.0 * DAY,
        "mo" => 30.44 * DAY,
        _ => 365.25 * DAY,
    }
}

fn intervals() -> Vec<(&'static str, f64)> {
    let mut v = Vec::new();
    v.extend([1.0, 2.0, 5.0, 10.0, 15.0, 30.0].map(|n| ("s", n)));
    v.extend([1.0, 2.0, 5.0, 10.0, 15.0, 30.0].map(|n| ("m", n)));
    v.extend([1.0, 2.0, 3.0, 6.0, 12.0].map(|n| ("h", n)));
    v.extend([("d", 1.0), ("d", 2.0), ("w", 1.0)]);
    v.extend([1.0, 2.0, 3.0, 6.0].map(|n| ("mo", n)));
    v.extend([1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0].map(|n| ("y", n)));
    v
}

const SI: [(f64, &str); 4] = [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k")];

/// 把 `(hi - lo) / count` 按几何距离取整到最接近的 1、2、5 乘以 10 的整数次幂。
pub(crate) fn tick_step(lo: f64, hi: f64, count: i64) -> f64 {
    let raw = (hi - lo) / count.max(1) as f64;
    if raw.is_nan() || raw <= 0.0 || !raw.is_finite() {
        return 1.0;
    }
    let base = 10f64.powf(raw.log10().floor());
    let f = raw / base;
    if f >= 50f64.sqrt() {
        10.0 * base
    } else if f >= 10f64.sqrt() {
        5.0 * base
    } else if f >= 2f64.sqrt() {
        2.0 * base
    } else {
        base
    }
}

/// 在 `[lo, hi]` 内生成约 `count` 个间距为整齐数的刻度，返回刻度和间距。
pub(crate) fn linear_ticks(lo: f64, hi: f64, count: i64) -> (Vec<f64>, f64) {
    let step = tick_step(lo, hi, count);
    let start = (lo / step - 1e-9).ceil();
    let stop = (hi / step + 1e-9).floor();
    if !start.is_finite() || !stop.is_finite() {
        bail();
        return (Vec::new(), step);
    }
    if stop - start > 1000.0 {
        return (Vec::new(), step);
    }
    let n = (stop - start) as i64;
    ((0..=n).map(|i| (start + i as f64) * step).collect(), step)
}

/// 对数轴的刻度。跨度较小时加入 2 和 5 倍的中间刻度。
pub(crate) fn log_ticks(lo: f64, hi: f64, count: i64) -> Vec<f64> {
    if !(lo > 0.0 && hi > 0.0 && lo.is_finite() && hi.is_finite()) {
        bail();
        return Vec::new();
    }
    let a = (lo.log10() + 1e-9).floor() as i64;
    let b = (hi.log10() - 1e-9).ceil() as i64;
    let decades = (b - a).max(1);
    let every = ((decades as f64 / count.max(1) as f64).ceil() as i64).max(1);
    let mut ticks = Vec::new();
    for e in a..=b {
        if e.rem_euclid(every) != 0 {
            continue;
        }
        let mults: &[f64] = if decades * 3 <= count {
            &[1.0, 2.0, 5.0]
        } else {
            &[1.0]
        };
        for m in mults {
            let v = m * 10f64.powf(e as f64);
            if lo * (1.0 - 1e-9) <= v && v <= hi * (1.0 + 1e-9) {
                ticks.push(v);
            }
        }
    }
    ticks
}

fn decimals(step: f64) -> usize {
    if step >= 1.0 {
        return 0;
    }
    if step.is_nan() || step <= 0.0 {
        bail();
        return 0;
    }
    let d = (-step.log10() - 1e-9).ceil();
    if d.is_finite() && d > 0.0 {
        d.min(400.0) as usize
    } else {
        0
    }
}

/// 按统一的精度格式化等间距刻度。绝对值达到一万时使用 k、M 等后缀。
pub(crate) fn format_ticks(values: &[f64], step: f64, percent: bool) -> Vec<String> {
    let mut values: Vec<f64> = values.to_vec();
    let mut step = step;
    let mut suffix = "";
    if percent {
        values = values.iter().map(|v| v * 100.0).collect();
        step *= 100.0;
        suffix = "%";
    }
    let biggest = values
        .iter()
        .fold(0.0f64, |m, v| if v.abs() > m { v.abs() } else { m });
    let (mut unit, mut sym) = (1.0, "");
    if biggest >= 1e4 && !percent {
        for (u, s) in SI {
            if biggest >= u {
                (unit, sym) = (u, s);
                break;
            }
        }
    }
    if 0.0 < biggest && biggest < 1e-3 {
        return values
            .iter()
            .map(|v| format!("{}{suffix}", clean(fmt_g(*v, 2))))
            .collect();
    }
    let d = decimals(step / unit);
    values
        .iter()
        .map(|v| {
            let body = clean(fmt_f(v / unit, d));
            format!("{body}{}{suffix}", if *v != 0.0 { sym } else { "" })
        })
        .collect()
}

fn clean(text: String) -> String {
    if text.starts_with('-') && text.trim_matches(['-', '0', '.']).is_empty() {
        return text[1..].to_string();
    }
    text
}

/// 格式化单个数值，整数不带小数，其余保留六位有效数字。
pub(crate) fn format_value(value: f64) -> String {
    if value.is_nan() {
        return String::new();
    }
    if value.fract() == 0.0 && value.is_finite() && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    clean(fmt_g(value, 6))
}

/// 对数轴刻度的文字。
pub(crate) fn format_log(value: f64) -> String {
    for (u, s) in SI {
        let q = value / u;
        if value.abs() >= u * 10.0 && q.fract() == 0.0 && q.is_finite() {
            let digits = if q == 0.0 {
                "0".to_string()
            } else {
                format!("{q:.0}")
            };
            return format!("{digits}{s}");
        }
    }
    format_value(value)
}

// 日期

fn digit_run(b: &[u8], pos: usize) -> usize {
    b[pos.min(b.len())..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count()
}

fn num_at(b: &[u8], pos: usize, len: usize) -> i64 {
    std::str::from_utf8(&b[pos..pos + len])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// 可带前置空白的时区部分与结尾。
fn tail(b: &[u8], mut pos: usize) -> Option<Option<(u8, i64)>> {
    while pos < b.len() && crate::py::is_space(b[pos] as char) {
        pos += 1;
    }
    if pos == b.len() {
        return Some(None);
    }
    if b[pos] == b'Z' {
        return (pos + 1 == b.len()).then_some(None);
    }
    if (b[pos] == b'+' || b[pos] == b'-') && digit_run(b, pos + 1) >= 2 {
        let hours = num_at(b, pos + 1, 2);
        let mut q = pos + 3;
        if b.get(q) == Some(&b':') {
            q += 1;
        }
        if digit_run(b, q) == 2 && q + 2 == b.len() {
            return Some(Some((b[pos], hours * 60 + num_at(b, q, 2))));
        }
    }
    None
}

struct Fields {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    micro: i64,
    offset: Option<(u8, i64)>,
}

fn lengths(b: &[u8], pos: usize, max: usize) -> Vec<usize> {
    let n = digit_run(b, pos).min(max);
    (1..=n).rev().collect()
}

/// 按 `YYYY-M[-D[(T| )H:MM[:SS[.f]]]][空白][时区]` 完整匹配，优先贪婪并回退。
fn match_date(b: &[u8]) -> Option<Fields> {
    if b.len() < 6 || digit_run(b, 0) < 4 || b[4] != b'-' {
        return None;
    }
    let year = num_at(b, 0, 4);
    for ml in lengths(b, 5, 2) {
        let month = num_at(b, 5, ml);
        let p = 5 + ml;
        let base = |day: i64, hour: i64, minute: i64, second: i64, micro: i64, off| Fields {
            year,
            month,
            day,
            hour,
            minute,
            second,
            micro,
            offset: off,
        };
        // 带日的分支
        if b.get(p) == Some(&b'-') {
            for dl in lengths(b, p + 1, 2) {
                let day = num_at(b, p + 1, dl);
                let q = p + 1 + dl;
                // 带时间的分支
                if matches!(b.get(q), Some(b'T' | b' ')) {
                    for hl in lengths(b, q + 1, 2) {
                        let hour = num_at(b, q + 1, hl);
                        let r = q + 1 + hl;
                        if b.get(r) == Some(&b':') && digit_run(b, r + 1) >= 2 {
                            let minute = num_at(b, r + 1, 2);
                            let s0 = r + 3;
                            if b.get(s0) == Some(&b':') && digit_run(b, s0 + 1) >= 2 {
                                let second = num_at(b, s0 + 1, 2);
                                let f0 = s0 + 3;
                                if b.get(f0) == Some(&b'.') && digit_run(b, f0 + 1) >= 1 {
                                    let n = digit_run(b, f0 + 1);
                                    let text = std::str::from_utf8(&b[f0 + 1..f0 + 1 + n]).ok()?;
                                    let mut frac: String = text.chars().take(6).collect();
                                    while frac.len() < 6 {
                                        frac.push('0');
                                    }
                                    if let Some(off) = tail(b, f0 + 1 + n) {
                                        return Some(base(
                                            day,
                                            hour,
                                            minute,
                                            second,
                                            frac.parse().ok()?,
                                            off,
                                        ));
                                    }
                                }
                                if let Some(off) = tail(b, f0) {
                                    return Some(base(day, hour, minute, second, 0, off));
                                }
                            }
                            if let Some(off) = tail(b, s0) {
                                return Some(base(day, hour, minute, 0, 0, off));
                            }
                        }
                    }
                }
                if let Some(off) = tail(b, q) {
                    return Some(base(day, 0, 0, 0, 0, off));
                }
            }
        }
        if let Some(off) = tail(b, p) {
            return Some(base(1, 0, 0, 0, 0, off));
        }
    }
    None
}

/// 解析 ISO 8601 形式的日期，返回毫秒数。带时区时换算为 UTC，不是日期时返回 `None`。
pub(crate) fn parse_date(text: &str) -> Option<f64> {
    let text = crate::digits::ascii_digits(text);
    let t = strip(&text);
    if !t.is_ascii() {
        return None;
    }
    let f = match_date(t.as_bytes())?;
    let mut dt = Dt::new(f.year, f.month, f.day, f.hour, f.minute, f.second, f.micro)?;
    if let Some((sign, offset)) = f.offset {
        match dt.plus_minutes(if sign == b'+' { -offset } else { offset }) {
            Some(d) => dt = d,
            None => {
                bail();
                return None;
            }
        }
    }
    Some(dt.ms())
}

pub(crate) fn to_datetime(ms: f64) -> Option<Dt> {
    Dt::from_ms(ms)
}

/// 格式化单个时间点，零点只显示日期，否则精确到分或秒。
pub(crate) fn format_date(ms: f64) -> String {
    let Some(dt) = to_datetime(ms) else {
        return format_value(ms);
    };
    if dt.hour() == 0 && dt.minute() == 0 && dt.second() == 0 && dt.micro() == 0 {
        strftime(dt, "%Y-%m-%d")
    } else if dt.second() == 0 && dt.micro() == 0 {
        strftime(dt, "%Y-%m-%d %H:%M")
    } else {
        strftime(dt, "%Y-%m-%d %H:%M:%S")
    }
}

/// 时间轴的刻度和文字。间隔从秒到千年中选取，刻度对齐到相应的日历边界。
pub(crate) fn time_ticks(lo: f64, hi: f64, count: i64, tr: &Translate) -> Vec<(f64, String)> {
    let (Some(start), Some(end)) = (to_datetime(lo), to_datetime(hi)) else {
        return Vec::new();
    };
    let _ = end;
    let span = hi - lo;
    let table = intervals();
    let (mut unit, mut step) = table[table.len() - 1];
    for (u, n) in &table {
        if span / (unit_ms(u) * n) <= count.max(1) as f64 {
            (unit, step) = (*u, *n);
            break;
        }
    }
    let mut values: Vec<Dt> = Vec::new();
    if matches!(unit, "s" | "m" | "h" | "d" | "w") {
        let size = unit_ms(unit) * step;
        let shift = if unit == "w" { 4.0 * DAY } else { 0.0 };
        let k0 = ((lo - shift) / size - 1e-9).ceil();
        if !k0.is_finite() {
            bail();
            return Vec::new();
        }
        let mut k = k0;
        while values.len() < 500 {
            let t = k * size + shift;
            if t > hi + 1e-6 {
                break;
            }
            match to_datetime(t) {
                Some(dt) => values.push(dt),
                None => break,
            }
            k += 1.0;
        }
    } else if unit == "mo" {
        let (mut y, mut m) = (start.year(), start.month() - 1);
        let step = step as i64;
        m -= m % step;
        while values.len() < 500 {
            if y > 9999 {
                break;
            }
            let Some(dt) = Dt::new(y, m + 1, 1, 0, 0, 0, 0) else {
                bail();
                break;
            };
            let t = dt.ms();
            if t > hi + 1e-6 {
                break;
            }
            if t >= lo - 1e-6 {
                values.push(dt);
            }
            m += step;
            y += m.div_euclid(12);
            m = m.rem_euclid(12);
        }
    } else {
        let step = step as i64;
        let mut y = start.year() - start.year() % step;
        while y <= 9999 && values.len() < 500 {
            if y >= 1 {
                let Some(dt) = Dt::new(y, 1, 1, 0, 0, 0, 0) else {
                    bail();
                    break;
                };
                let t = dt.ms();
                if t > hi + 1e-6 {
                    break;
                }
                if t >= lo - 1e-6 {
                    values.push(dt);
                }
            }
            y += step;
        }
    }
    let mut out = Vec::new();
    let mut prev: Option<Dt> = None;
    for dt in values {
        out.push((dt.ms(), time_label(dt, unit, prev, tr)));
        prev = Some(dt);
    }
    out
}

fn time_label(dt: Dt, unit: &str, prev: Option<Dt>, tr: &Translate) -> String {
    let months = tr("months", &[]);
    let Some(mon) = months.split_whitespace().nth((dt.month() - 1) as usize) else {
        bail();
        return String::new();
    };
    let year = dt.year().to_string();
    if unit == "y" {
        return year;
    }
    if unit == "mo" {
        if prev.is_none_or(|p| p.year() != dt.year()) {
            return tr("yearMonth", &[("month", mon), ("year", &year)]);
        }
        return mon.to_string();
    }
    let day = dt.day().to_string();
    let date = tr("monthDay", &[("month", mon), ("day", &day)]);
    if unit == "d" || unit == "w" {
        if prev.is_none_or(|p| p.year() != dt.year()) {
            return tr("yearDate", &[("date", &date), ("year", &year)]);
        }
        return date;
    }
    let mut clock = format!("{:02}:{:02}", dt.hour(), dt.minute());
    if unit == "s" {
        clock.push_str(&format!(":{:02}", dt.second()));
    }
    if prev.is_none_or(|p| !p.same_date(dt)) {
        return format!("{date} {clock}");
    }
    clock
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        let cases = [
            ("2024-01-0800", Some(1704096000000.0)),
            ("2024-1-5", Some(1704412800000.0)),
            ("2024-01-01T10:30:15.123456+05:30", Some(1704085215123.456)),
            ("2024-02-30", None),
            ("2024-01-01 10:30", Some(1704105000000.0)),
            ("2024", None),
            ("2024-01-05 +05:00", Some(1704394800000.0)),
            ("2024-01-01T10:30Z", Some(1704105000000.0)),
            ("  2024-06-01  ", Some(1717200000000.0)),
        ];
        for (text, want) in cases {
            assert_eq!(parse_date(text), want, "{text}");
        }
        assert_eq!(format_date(1704067200000.0), "2024-01-01");
        assert_eq!(format_date(1704067260000.0), "2024-01-01 00:01");
        assert_eq!(format_date(1704067261500.0), "2024-01-01 00:01:01");
    }
}
