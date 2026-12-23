//! Wrap text for the saved PNG while keeping the editable string intact.

use crate::draw::Mask;
use crate::fonts::{self, Candidate, Font};
use crate::history::{MIB, Mark, round_even};
use std::collections::HashMap;
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};
use winc_plugin::{Cancel, Fault, RpcError};

const OPENING: &str = "（［｛《〈【〔〖「『“‘([{";
const CLOSING: &str = "，。！？：；、％）］｝》〉】〕〗」』”’…,.!?:%)]}";

fn invalid_text(key: &'static str) -> RpcError {
    RpcError::new(Fault::Invalid.code(), key)
}

fn text_error() -> RpcError {
    invalid_text("text")
}

fn missing_glyph() -> RpcError {
    invalid_text("glyph")
}

fn is_mark(c: char) -> bool {
    c.general_category_group() == GeneralCategoryGroup::Mark
}

fn clusters(text: &str) -> Vec<String> {
    let mut units: Vec<String> = Vec::new();
    for c in text.chars() {
        match units.last_mut() {
            Some(last) if is_mark(c) => last.push(c),
            _ => units.push(c.to_string()),
        }
    }
    units
}

fn wrap(
    paragraph: &str,
    advances: &HashMap<char, i32>,
    width: f64,
    cancel: &Cancel,
) -> Result<Vec<String>, RpcError> {
    if paragraph.is_empty() {
        return Ok(vec![String::new()]);
    }
    let units = clusters(paragraph);
    let mut positions = vec![0i64];
    for unit in &units {
        let sum: i64 = unit.chars().map(|c| i64::from(advances[&c])).sum();
        positions.push(positions[positions.len() - 1] + sum);
    }
    let mut lines = Vec::new();
    let (mut start, mut split, mut word) = (0usize, 0usize, 0usize);
    for (i, unit) in units.iter().enumerate() {
        cancel.check()?;
        if i < start {
            continue;
        }
        if i > start {
            let previous = units[i - 1].chars().next().unwrap();
            let current = unit.chars().next().unwrap();
            if !OPENING.contains(previous) && !CLOSING.contains(current) {
                split = i;
                if !(previous.is_ascii_alphanumeric() && current.is_ascii_alphanumeric()) {
                    word = i;
                }
            }
        }
        if (positions[i + 1] - positions[start]) as f64 <= width {
            continue;
        }
        // A word boundary is preferred, then a long word is split to fit a narrow box.
        if word > start && (positions[i + 1] - positions[word]) as f64 <= width {
            split = word;
        }
        if split <= start || (positions[i + 1] - positions[split]) as f64 > width {
            return Err(text_error());
        }
        lines.push(units[start..split].concat());
        start = split;
        while start < units.len() && units[start] == " " {
            start += 1;
        }
    }
    if start < units.len() {
        lines.push(units[start..].concat());
    }
    Ok(lines)
}

/// The first face whose glyphs cover every character of `text`.
fn choose_font(
    text: &str,
    size: u32,
    cancel: &Cancel,
) -> Result<(Arc<Font>, HashMap<char, i32>), RpcError> {
    let mut characters: Vec<char> = text.chars().filter(|c| *c != '\n').collect();
    characters.sort_unstable();
    characters.dedup();
    let mut available = false;
    let mut position = 0;
    while let Some(candidate) = fonts::candidate(position, cancel)? {
        position += 1;
        cancel.check()?;
        let (face, installed) = match &candidate {
            Candidate::Skip => continue,
            Candidate::Installed(face) => (Some(face), true),
            Candidate::BuiltIn => (None, false),
        };
        let Some(font) = fonts::font(face, size) else {
            continue;
        };
        available |= installed;
        let mut advances = HashMap::new();
        let mut covered = true;
        for c in &characters {
            cancel.check()?;
            match font.advance(*c) {
                Some(advance) => {
                    advances.insert(*c, advance);
                }
                None => {
                    covered = false;
                    break;
                }
            }
        }
        if covered {
            return Ok((font, advances));
        }
    }
    if !available && characters.iter().any(|c| *c as u32 > 255) {
        return Err(invalid_text("noFont"));
    }
    Err(missing_glyph())
}

/// A text box laid out as lines `(dx, baseline, text)`.
pub struct Laid {
    pub font: Arc<Font>,
    pub lines: Vec<(i64, i64, String)>,
}

pub fn layout(mark: &Mark, cancel: &Cancel) -> Result<Laid, RpcError> {
    let size = round_even(mark.size);
    let [_, _, width, height] = mark.rect.unwrap_or_default();
    if (size * size) as u64 * mark.chars as u64 > 16 * MIB {
        return Err(Fault::Limit.into());
    }
    // Accents are composed before measuring. The mark retains the input.
    let text: String = mark.text.replace("\r\n", "\n").nfc().collect();
    let controls = text.chars().any(|c| {
        c != '\n'
            && matches!(
                c.general_category(),
                GeneralCategory::Control | GeneralCategory::Format | GeneralCategory::Surrogate
            )
    });
    if controls {
        return Err(missing_glyph());
    }
    let (font, advances) = choose_font(&text, size as u32, cancel)?;
    let mut lines = Vec::new();
    let (mut above, mut below) = (0i64, 0i64);
    for paragraph in text.split('\n') {
        for line in wrap(paragraph, &advances, width, cancel)? {
            cancel.check()?;
            let (left, top, right, bottom) = font.bbox(&line);
            if f64::from(right - left) > width {
                return Err(text_error());
            }
            above = above.max(i64::from(-top));
            below = below.max(i64::from(bottom));
            lines.push((i64::from(-left), line));
        }
    }
    // Every line shares one baseline grid, even for a lone punctuation mark.
    let step = round_even(size as f64 * 1.2).max(above + below);
    let room = height - (lines.len() as i64 - 1) as f64 * step as f64 - below as f64;
    if above as f64 > room {
        return Err(text_error());
    }
    let (ascent, descent) = font.metrics();
    let ideal = round_even(step as f64 * f64::from(ascent) / f64::from(ascent + descent));
    let baseline = ideal.max(above).min(room as i64);
    let lines = lines
        .into_iter()
        .enumerate()
        .map(|(i, (dx, line))| (dx, baseline + i as i64 * step, line))
        .collect();
    Ok(Laid { font, lines })
}

pub fn draw(mask: &mut Mask, mark: &Mark, x: f64, y: f64, cancel: &Cancel) -> Result<(), RpcError> {
    let laid = layout(mark, cancel)?;
    for (dx, dy, text) in &laid.lines {
        cancel.check()?;
        laid.font.render(mask, x + *dx as f64, y + *dy as f64, text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advances(text: &str, narrow: i32, wide: i32) -> HashMap<char, i32> {
        text.chars()
            .map(|c| (c, if c.is_ascii() { narrow } else { wide }))
            .collect()
    }

    fn lines(text: &str, width: f64) -> Result<Vec<String>, RpcError> {
        wrap(text, &advances(text, 5, 10), width, &Cancel::default())
    }

    #[test]
    fn lines_break_at_spaces_and_split_words_that_do_not_fit() {
        assert_eq!(lines("aa bb cc", 12.0).unwrap(), ["aa", "bb", "cc"]);
        assert_eq!(lines("abcdefgh", 20.0).unwrap(), ["abcd", "efgh"]);
        assert_eq!(lines("", 20.0).unwrap(), [""]);
    }

    #[test]
    fn closing_punctuation_stays_with_the_preceding_character() {
        assert_eq!(lines("一二三，四五", 40.0).unwrap(), ["一二三，", "四五"]);
        assert_eq!(
            lines("甲（乙丙）丁", 20.0).unwrap(),
            ["甲", "（乙", "丙）", "丁"]
        );
    }
}
