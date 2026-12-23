//! Wrap text boxes and share one PDFium font subset per face in a save.

use crate::fonts::{Face, choose, font_data};
use crate::model::{Failure, Mark, Res};
use crate::native::{Doc, FONT_TRUETYPE, Font, SUBSET_NEW_FONTS, TextObject, lib, ok, wide};
use pdfium_render::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// The wrapped lines of a text mark with the font that draws them. A box of ASCII text
/// uses a standard font and has no mapping.
pub struct Lettering {
    pub lines: Vec<String>,
    pub font: Option<FPDF_FONT>,
    pub glyphs: Option<BTreeMap<char, u32>>,
}

fn category(c: char) -> GeneralCategory {
    c.general_category()
}

/// Splits the caption into lines no wider than the box.
pub fn rows(mark: &Mark, widths: &HashMap<char, f64>) -> Res<Vec<String>> {
    let [_, _, width, _] = mark.rect()?;
    let available = 1000.0 * width / mark.weight_f();
    let mut lines = Vec::new();
    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    let mut chars = mark.caption.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                paragraphs.push(std::mem::take(&mut current));
            }
            '\n' => paragraphs.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    paragraphs.push(current);
    for paragraph in paragraphs {
        let mut start = 0;
        while start < paragraph.len() {
            let mut used = 0.0;
            let mut end = start;
            while end < paragraph.len() && used + widths[&paragraph[end]] <= available + 1e-6 {
                used += widths[&paragraph[end]];
                end += 1;
            }
            if end < paragraph.len() {
                while end > start {
                    let (before, after) = (paragraph[end - 1], paragraph[end]);
                    if matches!(
                        category(before),
                        GeneralCategory::OpenPunctuation | GeneralCategory::InitialPunctuation
                    ) || matches!(
                        category(after),
                        GeneralCategory::ClosePunctuation
                            | GeneralCategory::FinalPunctuation
                            | GeneralCategory::NonspacingMark
                            | GeneralCategory::SpacingMark
                            | GeneralCategory::EnclosingMark
                    ) || "，。、：；！？…％～".contains(after)
                    {
                        end -= 1;
                        continue;
                    }
                    // Prefer a whole Latin word, including any closing punctuation.
                    if before.is_ascii_alphanumeric() && after.is_ascii_alphanumeric() {
                        let mut split = end;
                        while split > start && paragraph[split - 1].is_ascii_alphanumeric() {
                            split -= 1;
                        }
                        if split > start
                            && !matches!(
                                category(paragraph[split - 1]),
                                GeneralCategory::OpenPunctuation
                                    | GeneralCategory::InitialPunctuation
                            )
                        {
                            end = split;
                        }
                    }
                    break;
                }
            }
            if end == start {
                return Err(Failure::Overflow);
            }
            lines.push(paragraph[start..end].iter().collect());
            start = end;
        }
        if paragraph.is_empty() {
            lines.push(String::new());
        }
    }
    if lines.len() > 128 {
        return Err(Failure::Overflow);
    }
    Ok(lines)
}

pub fn required_height(mark: &Mark, lines: &[String]) -> f64 {
    (1.0 + 1.2 * (lines.len() as f64 - 1.0)) * mark.weight_f()
}

/// The box that holds the text: the given one, or one raised and grown to fit.
pub fn fit(doc: &Doc, mark: &Mark, page_height: f64) -> Res<Value> {
    let (lines, _, _) = layout(doc, mark)?;
    let [_, y, _, height] = mark.rect()?;
    let needed = required_height(mark, &lines);
    if needed > page_height {
        return Err(Failure::Overflow);
    }
    if needed <= height {
        return Ok(mark.shape.clone());
    }
    let shape = mark.shape.as_array().ok_or(Failure::Invalid)?;
    let raised = page_height - needed;
    let top = if y <= raised {
        shape[1].clone()
    } else {
        Value::from(raised)
    };
    Ok(Value::Array(vec![
        shape[0].clone(),
        top,
        shape[2].clone(),
        Value::from(needed),
    ]))
}

type Layout = (Vec<String>, Option<Face>, BTreeMap<char, u32>);

pub fn layout(doc: &Doc, mark: &Mark) -> Res<Layout> {
    let letters: BTreeSet<char> = mark
        .caption
        .chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect();
    if !mark.caption.is_ascii() {
        let chosen = choose(&letters)?;
        return Ok((
            rows(mark, &chosen.widths)?,
            Some(chosen.face),
            chosen.glyphs,
        ));
    }
    let font = unsafe { lib().FPDFText_LoadStandardFont(doc.raw(), "Helvetica") };
    if font.is_null() {
        return Err(Failure::Failed);
    }
    let font = Font { handle: font };
    let mut widths = HashMap::new();
    for letter in letters {
        let mut advance = 0.0f32;
        ok(unsafe {
            lib().FPDFFont_GetGlyphWidth(font.handle, letter as u32, 1000.0, &mut advance)
        })?;
        widths.insert(letter, f64::from(advance).round_ties_even());
    }
    Ok((rows(mark, &widths)?, None, BTreeMap::new()))
}

fn set_codes(object: &TextObject, codes: &[u32]) -> Res<()> {
    ok(unsafe { lib().FPDFText_SetCharcodes(object.handle, codes.as_ptr(), codes.len() as _) })
        .map(drop)
}

fn find(data: &[u8], pattern: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(pattern.len())
        .position(|w| w == pattern)
        .map(|i| i + from)
}

fn digits(data: &[u8], at: usize) -> Option<(u64, usize)> {
    let end = at
        + data
            .get(at..)?
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
    let value = std::str::from_utf8(&data[at..end]).ok()?.parse().ok()?;
    (end > at).then_some((value, end))
}

/// The number after `label` followed by `suffix`.
fn reference(data: &[u8], label: &[u8], suffix: &[u8]) -> Option<u64> {
    let mut from = 0;
    while let Some(at) = find(data, label, from) {
        let start = at + label.len();
        if let Some((value, end)) = digits(data, start)
            && data[end..].starts_with(suffix)
        {
            return Some(value);
        }
        from = at + 1;
    }
    None
}

/// Replaces the scratch document's ToUnicode stream with explicit UTF-16 pairs, because
/// PDFium writes `<0000>` for characters outside the Basic Multilingual Plane.
fn supplementary(data: Vec<u8>, glyphs: &BTreeMap<char, u32>) -> Res<Vec<u8>> {
    let failed = || Failure::Failed;
    let target = reference(&data, b"/ToUnicode ", b" 0 R").ok_or_else(failed)?;
    let last = data
        .windows(9)
        .rposition(|w| w == b"startxref")
        .ok_or_else(failed)?;
    let start = last + 9;
    let skipped = data[start..]
        .iter()
        .take_while(|b| b.is_ascii_whitespace())
        .count();
    let (previous, _) = digits(&data, start + skipped).ok_or_else(failed)?;
    let tail = data.get(previous as usize..).ok_or_else(failed)?;
    let after = find(tail, b"trailer", 0).ok_or_else(failed)? + 7;
    let trailer = &tail[after..find(tail, b"trailer", after).unwrap_or(tail.len())];
    let root = reference(trailer, b"/Root ", b" 0 R").ok_or_else(failed)?;
    let size = {
        let at = find(trailer, b"/Size ", 0).ok_or_else(failed)? + 6;
        digits(trailer, at).ok_or_else(failed)?.0
    };
    let mut mappings: Vec<(u32, String)> = glyphs
        .iter()
        .map(|(ch, gid)| {
            let mut units = [0u16; 2];
            let hex = ch
                .encode_utf16(&mut units)
                .iter()
                .map(|u| format!("{u:04x}"))
                .collect();
            (*gid, hex)
        })
        .collect();
    mappings.sort();
    let mut parts = vec![
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap".to_owned(),
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> def".to_owned(),
        "/CMapName /Adobe-Identity-H def /CMapType 2 def".to_owned(),
        "1 begincodespacerange <0000> <FFFF> endcodespacerange".to_owned(),
    ];
    for group in mappings.chunks(100) {
        parts.push(format!("{} beginbfchar", group.len()));
        parts.extend(
            group
                .iter()
                .map(|(gid, code)| format!("<{gid:04X}> <{code}>")),
        );
        parts.push("endbfchar".to_owned());
    }
    parts.push("endcmap CMapName currentdict /CMap defineresource pop end end".to_owned());
    let stream = parts.join("\n");
    let object = format!(
        "{target} 0 obj\n<</Length {}>>stream\n{stream}\nendstream\nendobj\n",
        stream.len()
    );
    let xref = format!("xref\n{target} 1\n{:010} 00000 n \n", data.len());
    let trailer = format!(
        "trailer\n<</Root {root} 0 R /Size {size} /Prev {previous}>>\nstartxref\n{}\n%%EOF\n",
        data.len() + object.len()
    );
    let mut result = data;
    result.extend_from_slice(object.as_bytes());
    result.extend_from_slice(xref.as_bytes());
    result.extend_from_slice(trailer.as_bytes());
    Ok(result)
}

/// PDFium subsets page text but skips stamp objects, so a disposable page carries the text.
fn subset(face: &Face, glyphs: &BTreeMap<char, u32>) -> Res<Vec<u8>> {
    let scratch = Doc::create()?;
    let page = scratch.new_page(595.0, 842.0)?;
    let data = font_data(face, glyphs)?;
    let font = unsafe {
        lib().FPDFText_LoadFont(
            scratch.raw(),
            data.as_ptr(),
            data.len() as _,
            FONT_TRUETYPE,
            1,
        )
    };
    if font.is_null() {
        return Err(Failure::Failed);
    }
    let font = Font { handle: font };
    drop(data);
    let object = TextObject::with_font(&scratch, font.handle, 1.0)?;
    let codes: Vec<u32> = {
        let mut codes: Vec<u32> = glyphs.values().copied().collect();
        codes.sort();
        codes
    };
    set_codes(&object, &codes)?;
    page.insert(object.handle)?;
    object.release();
    page.generate_content()?;
    let output = scratch.save(SUBSET_NEW_FONTS, usize::MAX)?;
    drop(font);
    let named = output.windows(10).enumerate().any(|(i, w)| {
        w == b"/BaseFont/"
            && output
                .get(i + 10..i + 16)
                .is_some_and(|n| n.iter().all(u8::is_ascii_uppercase))
            && output.get(i + 16) == Some(&b'+')
    });
    if !named {
        return Err(Failure::Failed);
    }
    if glyphs.keys().any(|ch| u32::from(*ch) > 0xffff) {
        supplementary(output, glyphs)
    } else {
        Ok(output)
    }
}

/// A subset font imported into a document through a temporary page. The page is deleted when
/// the value is dropped. The font stays in the document.
struct Embedded {
    doc: Doc,
    index: usize,
    font: FPDF_FONT,
}

impl Embedded {
    fn new(doc: &Doc, face: &Face, glyphs: &BTreeMap<char, u32>) -> Res<Self> {
        let index = doc.len();
        let scratch = Doc::open(&std::sync::Arc::new(subset(face, glyphs)?))?;
        doc.import_first(&scratch)?;
        let mut embedded = Self {
            doc: doc.clone(),
            index,
            font: std::ptr::null_mut(),
        };
        embedded.font = {
            let page = doc.page(index)?;
            let count = unsafe { lib().FPDFPage_CountObjects(page.raw()) };
            let mut found = None;
            for i in 0..count.max(0) {
                let object = unsafe { lib().FPDFPage_GetObject(page.raw(), i) };
                if !object.is_null()
                    && unsafe { lib().FPDFPageObj_GetType(object) } == crate::native::OBJECT_TEXT
                {
                    found = Some(object);
                    break;
                }
            }
            let object = found.ok_or(Failure::Failed)?;
            let font = unsafe { lib().FPDFTextObj_GetFont(object) };
            if font.is_null() {
                return Err(Failure::Failed);
            }
            ok(unsafe { lib().FPDFFont_GetIsEmbedded(font) })?;
            font
        };
        Ok(embedded)
    }
}

impl Drop for Embedded {
    fn drop(&mut self) {
        self.doc.delete_page(self.index);
    }
}

/// The wrapped text of the text marks and the fonts that draw them. The temporary pages go
/// when it is dropped, last created first.
pub struct Prepared {
    pub lettering: HashMap<String, Lettering>,
    fonts: Vec<Embedded>,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        while self.fonts.pop().is_some() {}
    }
}

pub fn prepare(doc: &Doc, marks: &[&Mark]) -> Res<Prepared> {
    let mut layouts: Vec<(String, Vec<String>, Option<Face>)> = Vec::new();
    let mut mappings: Vec<(Face, BTreeMap<char, u32>)> = Vec::new();
    for mark in marks.iter().filter(|m| m.is_text()) {
        let (lines, face, glyphs) = layout(doc, mark)?;
        let [_, _, _, height] = mark.rect()?;
        if required_height(mark, &lines) > height + 1e-6 {
            return Err(Failure::Overflow);
        }
        if let Some(face) = &face {
            match mappings.iter_mut().find(|(f, _)| f == face) {
                Some((_, known)) => known.extend(glyphs),
                None => mappings.push((face.clone(), glyphs)),
            }
        }
        layouts.push((mark.uid.clone(), lines, face));
    }
    let mut prepared = Prepared {
        lettering: HashMap::new(),
        fonts: Vec::new(),
    };
    let mut chosen: HashMap<Face, (FPDF_FONT, BTreeMap<char, u32>)> = HashMap::new();
    for (face, glyphs) in mappings {
        let distinct: BTreeSet<_> = glyphs.values().collect();
        if distinct.len() != glyphs.len() {
            return Err(Failure::Glyph);
        }
        let embedded = Embedded::new(doc, &face, &glyphs)?;
        chosen.insert(face, (embedded.font, glyphs));
        prepared.fonts.push(embedded);
    }
    for (uid, lines, face) in layouts {
        let (font, glyphs) = match face.as_ref().and_then(|f| chosen.get(f)) {
            Some((font, glyphs)) => (Some(*font), Some(glyphs.clone())),
            None => (None, None),
        };
        prepared.lettering.insert(
            uid,
            Lettering {
                lines,
                font,
                glyphs,
            },
        );
    }
    Ok(prepared)
}

/// A text object that shows `row` in the font of `lettering`.
pub fn text_object(doc: &Doc, size: f64, row: &str, lettering: &Lettering) -> Res<TextObject> {
    match (lettering.font, &lettering.glyphs) {
        (Some(font), Some(glyphs)) => {
            let object = TextObject::with_font(doc, font, size)?;
            let codes: Vec<u32> = row
                .chars()
                .map(|ch| glyphs.get(&ch).copied().ok_or(Failure::Failed))
                .collect::<Res<_>>()?;
            set_codes(&object, &codes)?;
            Ok(object)
        }
        _ => {
            let object = TextObject::standard(doc, "Helvetica", size)?;
            let text = wide(row);
            ok(unsafe { lib().FPDFText_SetText(object.handle, text.as_ptr()) })?;
            Ok(object)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(caption: &str, width: i64) -> (Mark, HashMap<char, f64>) {
        let mark = Mark {
            uid: format!("a{}", "0".repeat(32)),
            tool: "text".into(),
            colour: "#111827".into(),
            alpha: json!(1),
            weight: json!(10),
            shape: json!([0, 0, width, 100]),
            caption: caption.into(),
        };
        let widths = caption
            .chars()
            .map(|c| (c, if c.is_ascii() { 500.0 } else { 1000.0 }))
            .collect();
        (mark, widths)
    }

    #[test]
    fn lines_break_between_words_and_keep_punctuation_with_its_neighbour() {
        let (mark, widths) = text("hello world", 40);
        assert_eq!(rows(&mark, &widths).unwrap(), ["hello ", "world"]);
        let (mark, widths) = text("中文，Winc。\n好", 25);
        let lines = rows(&mark, &widths).unwrap();
        assert!(
            lines
                .iter()
                .all(|l| !l.starts_with('，') && !l.starts_with('。'))
        );
        assert_eq!(lines.concat(), "中文，Winc。好");
        let (mark, widths) = text("a\n\nb\r\nc", 100);
        assert_eq!(rows(&mark, &widths).unwrap(), ["a", "", "b", "c"]);
    }
}
