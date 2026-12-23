//! 解析终端文本中的 ANSI 转义序列，并处理回车和退格。

use crate::nodes::Span;
use crate::util;
use unicode_general_category::{GeneralCategory, get_general_category};
use unicode_width::UnicodeWidthChar;

const NAMES: [&str; 8] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
];
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// 转义序列的种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind<'a> {
    Csi { params: &'a str, last: char },
    Osc(&'a str),
    Other,
}

/// 文本中找到的一个转义序列。
#[derive(Clone, Copy, Debug)]
pub struct Escape<'a> {
    pub start: usize,
    pub end: usize,
    pub kind: Kind<'a>,
}

/// 从字节偏移 `from` 起查找第一个转义序列，包括控制序列、操作系统命令、设备字符串、两字节转义和单独
/// 的转义符。
pub fn find_escape(text: &str, from: usize) -> Option<Escape<'_>> {
    let bytes = text.as_bytes();
    let start = from + bytes[from..].iter().position(|b| *b == 0x1b)?;
    let rest = &bytes[start + 1..];
    let at = |n: usize| rest.get(n).copied();
    if at(0) == Some(b'[') {
        let mut i = 1;
        while at(i).is_some_and(|b| (0x30..=0x3f).contains(&b)) {
            i += 1;
        }
        let params_end = i;
        while at(i).is_some_and(|b| (0x20..=0x2f).contains(&b)) {
            i += 1;
        }
        if let Some(last) = at(i).filter(|b| (0x40..=0x7e).contains(b)) {
            return Some(Escape {
                start,
                end: start + 1 + i + 1,
                kind: Kind::Csi {
                    params: &text[start + 2..start + 1 + params_end],
                    last: last as char,
                },
            });
        }
    }
    if at(0) == Some(b']') {
        let mut i = 1;
        while at(i).is_some_and(|b| b != 0x07 && b != 0x1b) {
            i += 1;
        }
        let body = &text[start + 2..start + 1 + i];
        match (at(i), at(i + 1)) {
            (Some(0x07), _) => return Some(osc(start, start + 1 + i + 1, body)),
            (Some(0x1b), Some(b'\\')) => return Some(osc(start, start + 1 + i + 2, body)),
            (None, _) => return Some(osc(start, start + 1 + i, body)),
            _ => {}
        }
    }
    if at(0).is_some_and(|b| matches!(b, b'P' | b'^' | b'_' | b'X')) {
        let mut i = 1;
        while at(i).is_some_and(|b| b != 0x1b) {
            i += 1;
        }
        match (at(i), at(i + 1)) {
            (Some(0x1b), Some(b'\\')) => {
                return Some(Escape {
                    start,
                    end: start + 1 + i + 2,
                    kind: Kind::Other,
                });
            }
            (None, _) => {
                return Some(Escape {
                    start,
                    end: start + 1 + i,
                    kind: Kind::Other,
                });
            }
            _ => {}
        }
    }
    let mut i = 0;
    while at(i).is_some_and(|b| (0x20..=0x2f).contains(&b)) {
        i += 1;
    }
    if at(i).is_some_and(|b| (0x30..=0x7e).contains(&b)) {
        return Some(Escape {
            start,
            end: start + 1 + i + 1,
            kind: Kind::Other,
        });
    }
    Some(Escape {
        start,
        end: start + 1,
        kind: Kind::Other,
    })
}

fn osc(start: usize, end: usize, body: &str) -> Escape<'_> {
    Escape {
        start,
        end,
        kind: Kind::Osc(body),
    }
}

fn basic(index: i64) -> String {
    if index < 8 {
        format!("ansi:{}", NAMES[index as usize])
    } else {
        let name = NAMES[(index - 8) as usize];
        let mut chars = name.chars();
        let first = chars.next().unwrap_or('x').to_ascii_uppercase();
        format!("ansi:bright{first}{}", chars.as_str())
    }
}

fn hex(r: i64, g: i64, b: i64) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn xterm(index: i64) -> String {
    if index < 16 {
        return basic(index);
    }
    if index < 232 {
        let i = (index - 16) as usize;
        let c = |n: usize| i64::from(CUBE[n]);
        return hex(c(i / 36), c(i / 6 % 6), c(i % 6));
    }
    let level = 8 + (index - 232) * 10;
    hex(level, level, level)
}

fn number(token: &str) -> i64 {
    if token.is_empty() {
        0
    } else if token.bytes().all(|b| b.is_ascii_digit()) {
        token.parse().unwrap_or(i64::MAX)
    } else {
        -1
    }
}

fn extended(args: &[i64], colon: bool) -> (Option<String>, usize) {
    let Some(first) = args.first() else {
        return (None, 0);
    };
    if *first == 5 {
        if args.len() < 2 {
            return (None, args.len());
        }
        let index = args[1];
        return ((0..=255).contains(&index).then(|| xterm(index)), 2);
    }
    if *first == 2 {
        let rgb = if colon && args.len() >= 5 {
            &args[2..5]
        } else {
            &args[1.min(args.len())..4.min(args.len())]
        };
        if rgb.len() < 3 {
            return (None, args.len());
        }
        let clamp = |v: i64| v.clamp(0, 255);
        return (Some(hex(clamp(rgb[0]), clamp(rgb[1]), clamp(rgb[2]))), 4);
    }
    (None, 1)
}

/// 最终写入 `Span` 的文本属性，另加反色。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    fg: Option<String>,
    bg: Option<String>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    inverse: bool,
}

/// 当前生效的样式。颜色保持原值，反色在生成 span 时才交换前景和背景。
#[derive(Clone, Debug, Default)]
pub struct Style {
    state: State,
    link: Option<String>,
}

impl Style {
    pub fn state(&self) -> State {
        self.state.clone()
    }

    pub fn link(&self) -> Option<&str> {
        self.link.as_deref()
    }

    fn proto(&self) -> Span {
        let s = &self.state;
        let (fg, bg) = if s.inverse {
            (s.bg.clone(), s.fg.clone())
        } else {
            (s.fg.clone(), s.bg.clone())
        };
        let flag = |on: bool| on.then_some(true);
        Span {
            text: String::new(),
            fg,
            bg,
            bold: flag(s.bold),
            dim: flag(s.dim),
            italic: flag(s.italic),
            underline: flag(s.underline),
            strike: flag(s.strike),
            link: self.link.clone(),
        }
    }

    fn reset(&mut self) {
        self.state = State::default();
    }

    fn apply_sgr(&mut self, params: &str) {
        let tokens: Vec<&str> = params.split(';').collect();
        let mut i = 0;
        while i < tokens.len() {
            let token = tokens[i];
            i += 1;
            if token.contains(':') {
                self.apply_colon(token);
                continue;
            }
            let code = number(token);
            if matches!(code, 38 | 48 | 58) {
                let args: Vec<i64> = tokens[i..].iter().map(|t| number(t)).collect();
                let (colour, used) = extended(&args, false);
                i += used;
                self.set_colour(code, colour);
            } else {
                self.apply_code(code);
            }
        }
    }

    fn set_colour(&mut self, code: i64, colour: Option<String>) {
        if let Some(colour) = colour {
            match code {
                38 => self.state.fg = Some(colour),
                48 => self.state.bg = Some(colour),
                _ => {}
            }
        }
    }

    fn apply_colon(&mut self, token: &str) {
        let parts: Vec<i64> = token.split(':').map(number).collect();
        let head = parts[0];
        if matches!(head, 38 | 48) {
            let (colour, _) = extended(&parts[1..], true);
            self.set_colour(head, colour);
        } else if head == 4 {
            self.state.underline = parts.len() < 2 || parts[1] != 0;
        }
    }

    fn apply_code(&mut self, code: i64) {
        let s = &mut self.state;
        match code {
            0 => self.reset(),
            1 => s.bold = true,
            2 => s.dim = true,
            3 => s.italic = true,
            4 | 21 => s.underline = true,
            7 => s.inverse = true,
            9 => s.strike = true,
            22 => {
                s.bold = false;
                s.dim = false;
            }
            23 => s.italic = false,
            24 => s.underline = false,
            27 => s.inverse = false,
            29 => s.strike = false,
            30..=37 => s.fg = Some(basic(code - 30)),
            39 => s.fg = None,
            40..=47 => s.bg = Some(basic(code - 40)),
            49 => s.bg = None,
            90..=97 => s.fg = Some(basic(code - 90 + 8)),
            100..=107 => s.bg = Some(basic(code - 100 + 8)),
            _ => {}
        }
    }

    fn apply_osc(&mut self, body: &str) {
        let parts: Vec<&str> = body.splitn(3, ';').collect();
        if parts[0] == "8" && parts.len() == 3 {
            self.link = (!parts[2].is_empty()).then(|| parts[2].to_owned());
        }
    }

    fn apply(&mut self, escape: &Escape) {
        match escape.kind {
            Kind::Csi { params, last } if is_sgr(params, last) => self.apply_sgr(params),
            Kind::Osc(body) => self.apply_osc(body),
            _ => {}
        }
    }
}

fn is_sgr(params: &str, last: char) -> bool {
    last == 'm' && !params.starts_with(['<', '=', '>', '?'])
}

/// 把带 ANSI 转义序列的文本拆成单一样式的 span。保留 SGR 设置的样式和颜色以及 OSC 8 链接，其他序列
/// 被移除。相邻且样式相同的 span 会合并。
pub fn parse_ansi(text: &str) -> Vec<Span> {
    let mut style = Style::default();
    let mut spans: Vec<Span> = Vec::new();
    let emit = |spans: &mut Vec<Span>, style: &Style, chunk: &str| {
        if chunk.is_empty() {
            return;
        }
        let proto = style.proto();
        if let Some(last) = spans.last_mut() {
            let mut same = proto.clone();
            same.text.clone_from(&last.text);
            if *last == same {
                last.text.push_str(chunk);
                return;
            }
        }
        spans.push(Span {
            text: chunk.to_owned(),
            ..proto
        });
    };
    let mut pos = 0;
    while let Some(escape) = find_escape(text, pos) {
        emit(&mut spans, &style, &text[pos..escape.start]);
        pos = escape.end;
        style.apply(&escape);
    }
    emit(&mut spans, &style, &text[pos..]);
    spans
}

fn colour_params(colour: &str, base: i64) -> String {
    if let Some(name) = colour.strip_prefix("ansi:") {
        if let Some(bright) = name.strip_prefix("bright") {
            let index = NAMES
                .iter()
                .position(|n| n.eq_ignore_ascii_case(bright))
                .unwrap_or(0);
            return (base + 60 + index as i64).to_string();
        }
        let index = NAMES.iter().position(|n| *n == name).unwrap_or(0);
        return (base + index as i64).to_string();
    }
    let channel =
        |i: usize| i64::from_str_radix(colour.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    format!(
        "{};2;{};{};{}",
        base + 8,
        channel(1),
        channel(3),
        channel(5)
    )
}

/// 先重置再设置 `state` 全部属性的 SGR 序列。
pub fn sgr_sequence(state: &State) -> String {
    let mut params = vec!["0".to_owned()];
    for (flag, code) in [
        (state.bold, "1"),
        (state.dim, "2"),
        (state.italic, "3"),
        (state.underline, "4"),
    ] {
        if flag {
            params.push(code.to_owned());
        }
    }
    if state.inverse {
        params.push("7".to_owned());
    }
    if state.strike {
        params.push("9".to_owned());
    }
    if let Some(fg) = &state.fg {
        params.push(colour_params(fg, 30));
    }
    if let Some(bg) = &state.bg {
        params.push(colour_params(bg, 40));
    }
    format!("\x1b[{}m", params.join(";"))
}

fn link_sequence(link: Option<&str>) -> String {
    format!("\x1b]8;;{}\x1b\\", link.unwrap_or(""))
}

/// 文本的字符偏移表，用来按字符数计算位置。
struct Chars<'a> {
    text: &'a str,
    offsets: Option<Vec<usize>>,
    len: usize,
}

impl<'a> Chars<'a> {
    fn new(text: &'a str) -> Self {
        if text.is_ascii() {
            return Self {
                text,
                offsets: None,
                len: text.len(),
            };
        }
        let mut offsets: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        let len = offsets.len();
        offsets.push(text.len());
        Self {
            text,
            offsets: Some(offsets),
            len,
        }
    }

    fn byte(&self, index: usize) -> usize {
        match &self.offsets {
            None => index.min(self.text.len()),
            Some(offsets) => offsets[index.min(self.len)],
        }
    }

    fn index(&self, byte: usize) -> usize {
        match &self.offsets {
            None => byte,
            Some(offsets) => offsets.partition_point(|o| *o < byte),
        }
    }
}

/// 保留 `value` 末尾不超过 `limit` 个字符的完整行，并在截断处恢复当时生效的颜色和链接。返回保留的文
/// 本和丢弃的字符数。
pub fn stream_suffix(value: &str, limit: usize) -> (String, usize) {
    let index = Chars::new(value);
    let Some(mut start) = index.len.checked_sub(limit).filter(|s| *s > 0) else {
        return (value.to_owned(), 0);
    };
    let bytes = value.as_bytes();
    let mut style = Style::default();
    let mut cursor = 0;
    let mut prefix = String::new();
    loop {
        start = start.min(index.len.saturating_sub(1)).max(1);
        if bytes[index.byte(start - 1)] != b'\n' {
            let from = index.byte(start);
            let to = index.byte(index.len.saturating_sub(1)).max(from);
            if let Some(found) = bytes[from..to].iter().position(|b| *b == b'\n') {
                start = index.index(from + found) + 1;
            }
        }
        if bytes[index.byte(cursor)..index.byte(start)].contains(&0x1b) {
            let mut at = index.byte(cursor);
            while let Some(escape) = find_escape(value, at) {
                if index.index(escape.start) >= start {
                    break;
                }
                style.apply(&escape);
                start = start.max(index.index(escape.end));
                at = escape.end;
            }
            let state = style.state();
            prefix = if state == State::default() {
                String::new()
            } else {
                sgr_sequence(&state)
            };
            if let Some(link) = style.link().filter(|l| util::chars(l) <= 2048) {
                prefix.push_str(&link_sequence(Some(link)));
            }
        }
        cursor = start;
        let need = (index.len + util::chars(&prefix)).saturating_sub(limit);
        if start >= need || start >= index.len.saturating_sub(1).max(1) {
            return (format!("{prefix}{}", &value[index.byte(start)..]), start);
        }
        start = need;
    }
}

/// 字符在等宽文本中占的列数。
pub fn column_width(c: char) -> usize {
    if c.is_ascii() {
        return 1;
    }
    if matches!(
        get_general_category(c),
        GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark | GeneralCategory::Format
    ) {
        return 0;
    }
    if c.width() == Some(2) { 2 } else { 1 }
}

type Cell = (String, State, Option<String>);

fn blank() -> Cell {
    (" ".to_owned(), State::default(), None)
}

/// 终端的一行。每个单元格保存一个字符和写入时的样式。
#[derive(Default)]
struct Line {
    cells: Vec<Cell>,
    cursor: usize,
}

impl Line {
    /// 覆盖宽字符的一半时，把另一半清成空白。
    fn split_at(&mut self, pos: usize) {
        if pos > 0 && pos < self.cells.len() && self.cells[pos].0.is_empty() {
            self.cells[pos - 1] = blank();
            self.cells[pos] = blank();
        }
    }

    fn write(&mut self, c: char, style: &Style) {
        let width = column_width(c);
        let pos = self.cursor.min(self.cells.len() + 10000);
        if width == 0 && pos > 0 && pos <= self.cells.len() {
            let index = if self.cells[pos - 1].0.is_empty() {
                pos.saturating_sub(2)
            } else {
                pos - 1
            };
            self.cells[index].0.push(c);
            return;
        }
        let width = width.max(1);
        self.split_at(pos);
        self.split_at(pos + width);
        if pos > self.cells.len() {
            self.cells.resize(pos, blank());
        }
        let mut new = vec![(c.to_string(), style.state(), style.link.clone())];
        if width == 2 {
            new.push((String::new(), style.state(), style.link.clone()));
        }
        let end = (pos + width).min(self.cells.len());
        self.cells.splice(pos..end, new);
        self.cursor = pos + width;
    }

    fn control(&mut self, params: &str, last: char) {
        let count = number(params.split(';').next().unwrap_or(""));
        let step = count.max(1) as usize;
        match last {
            'K' => match count {
                0 => {
                    self.split_at(self.cursor);
                    self.cells.truncate(self.cursor);
                }
                1 => {
                    let end = (self.cursor + 1).min(self.cells.len());
                    self.split_at(end);
                    for cell in &mut self.cells[..end] {
                        *cell = blank();
                    }
                }
                2 => self.cells.clear(),
                _ => {}
            },
            'G' => self.cursor = step - 1,
            'C' => self.cursor += step,
            'D' => self.cursor = self.cursor.saturating_sub(step),
            _ => {}
        }
    }
}

fn write_plain(line: &mut Line, chunk: &str, style: &Style) {
    for c in chunk.chars() {
        match c {
            '\r' => line.cursor = 0,
            '\u{8}' => line.cursor = line.cursor.saturating_sub(1),
            c => line.write(c, style),
        }
    }
}

/// 像终端一样处理回车和退格，返回最终显示的文本。回车回到行首，之后的字符覆盖前面的字符，`\r\n` 是
/// 换行。转义序列不占单元格，SGR 样式和 OSC 8 链接按每个字符的样式重新写出。两者都没有的文本原样返
/// 回。
pub fn apply_control(text: &str) -> String {
    if !text.contains(['\r', '\u{8}']) {
        return text.to_owned();
    }
    let text = collapse_returns(text);
    if !text.contains(['\r', '\u{8}']) {
        return text;
    }
    let mut style = Style::default();
    let mut out = String::new();
    let mut state = State::default();
    let mut link: Option<String> = None;
    for (index, raw) in text.split('\n').enumerate() {
        let mut line = Line::default();
        let mut pos = 0;
        while let Some(escape) = find_escape(raw, pos) {
            write_plain(&mut line, &raw[pos..escape.start], &style);
            pos = escape.end;
            match escape.kind {
                Kind::Csi { params, last } if !is_sgr(params, last) => line.control(params, last),
                _ => style.apply(&escape),
            }
        }
        write_plain(&mut line, &raw[pos..], &style);
        if index > 0 {
            out.push('\n');
        }
        for (c, cell_state, cell_link) in line.cells {
            if cell_state != state {
                out.push_str(&sgr_sequence(&cell_state));
                state = cell_state;
            }
            if cell_link != link {
                out.push_str(&link_sequence(cell_link.as_deref()));
                link = cell_link;
            }
            out.push_str(&c);
        }
    }
    if style.state() != state {
        out.push_str(&sgr_sequence(&style.state()));
    }
    if style.link != link {
        out.push_str(&link_sequence(style.link()));
    }
    out
}

/// 把换行前的连续回车替换为换行。
fn collapse_returns(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            let mut run = 1;
            while chars.peek() == Some(&'\r') {
                chars.next();
                run += 1;
            }
            if chars.peek() == Some(&'\n') {
                continue;
            }
            for _ in 0..run {
                out.push('\r');
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, f: impl FnOnce(&mut Span)) -> Span {
        let mut s = Span::plain(text);
        f(&mut s);
        s
    }

    #[test]
    fn sixteen_colours_bold_and_reset() {
        let spans = parse_ansi("\x1b[1;31mfail\x1b[0m ok \x1b[94;42mx");
        assert_eq!(
            spans,
            [
                span("fail", |s| {
                    s.fg = Some("ansi:red".into());
                    s.bold = Some(true);
                }),
                Span::plain(" ok "),
                span("x", |s| {
                    s.fg = Some("ansi:brightBlue".into());
                    s.bg = Some("ansi:green".into());
                }),
            ]
        );
    }

    #[test]
    fn carriage_return_and_backspace_overwrite() {
        assert_eq!(apply_control("abcdef\rXY"), "XYcdef");
        assert_eq!(apply_control("one\r\ntwo\r\n"), "one\ntwo\n");
        assert_eq!(apply_control("abc\u{8}\u{8}Z\n\u{8}x"), "aZc\nx");
        let spans = parse_ansi(&apply_control("\x1b[31mabcd\x1b[0m\rXY"));
        assert_eq!(
            spans,
            [
                Span::plain("XY"),
                span("cd", |s| s.fg = Some("ansi:red".into()))
            ]
        );
    }

    #[test]
    fn stream_suffix_cuts_at_a_line_and_restores_the_style() {
        let text = "\x1b[31mred one\nred two\nred three\n";
        let (kept, dropped) = stream_suffix(text, 20);
        assert_eq!(dropped, 21);
        assert_eq!(kept, "\x1b[0;31mred three\n");
        assert_eq!(stream_suffix("short", 20), ("short".to_owned(), 0));
        let (kept, _) = stream_suffix(text, 3);
        assert!(kept.starts_with("\x1b[0;31m") && kept.ends_with('\n'));
    }
}
