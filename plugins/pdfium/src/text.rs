//! Logical Unicode and page-space geometry from PDFium text and link handles.

use crate::annotations::Space;
use crate::model::{Failure, Res, bound, require};
use crate::native::{ACTION_GOTO, ACTION_URI, Page, lib};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::ffi::c_int;
use std::net::Ipv6Addr;
use std::ptr::null_mut;
use unicode_bidi::{BidiClass, bidi_class};
use unicode_segmentation::UnicodeSegmentation;

/// A cluster of characters: start, end, line, axis, level and display box.
/// The axis is 0 for left to right, 1 for top to bottom, 2 for right to left and 3 for
/// bottom to top.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group(
    pub usize,
    pub usize,
    pub usize,
    pub u8,
    pub u8,
    pub Option<[f64; 4]>,
);

/// Where a link leads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Target {
    Url(String),
    Page(usize, f64, f64),
}

/// A link: start and end of the covered clusters, display box and target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link(pub usize, pub usize, pub [f64; 4], pub Target);

/// The text of a page. `ends` holds the end of each cluster when no geometry was asked for,
/// otherwise `groups` holds the clusters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TextData {
    pub words: String,
    pub ends: Vec<usize>,
    pub groups: Vec<Group>,
    pub links: Vec<Link>,
}

/// Whether each scalar of `text` continues the grapheme cluster before it.
fn continues(text: &str) -> Vec<bool> {
    let mut flags = vec![true; text.chars().count()];
    let mut index = 0;
    for (_, cluster) in text.grapheme_indices(true) {
        flags[index] = false;
        index += cluster.chars().count();
    }
    flags
}

/// Rotates the direction of a line whose advance does not follow its characters' axis.
/// Upright vertical glyphs have angle zero, so the advance of the line decides.
fn orient(groups: &mut [Group], start: usize) {
    let rest = &mut groups[start..];
    if rest.len() < 2 {
        return;
    }
    let (Some(first), Some(last)) = (
        rest.iter().position(|g| g.5.is_some()),
        rest.iter().rposition(|g| g.5.is_some()),
    ) else {
        return;
    };
    if first == last {
        return;
    }
    let (Some(a), Some(b)) = (rest[first].5, rest[last].5) else {
        return;
    };
    let dx = b[0] + b[2] - a[0] - a[2];
    let dy = b[1] + b[3] - a[1] - a[3];
    let axis = rest[first].3;
    let direction = if axis.is_multiple_of(2) && dy.abs() > 2.0 * dx.abs() {
        if dy > 0.0 { 1 } else { 3 }
    } else if axis % 2 == 1 && dx.abs() > 2.0 * dy.abs() {
        if dx > 0.0 { 0 } else { 2 }
    } else {
        return;
    };
    for group in rest {
        group.3 = direction;
    }
}

/// The scalars of the text page with their character indexes.
fn characters(handle: &crate::native::TextPage) -> Res<Vec<(i32, char)>> {
    let count = handle.count();
    bound((0..=262144).contains(&count))?;
    let mut found = Vec::new();
    let mut lead: Option<(i32, u32)> = None;
    for i in 0..count {
        if !handle.has_text_index(i) {
            continue;
        }
        let mut code = handle.unicode(i);
        let mut at = i;
        if let Some((first, high)) = lead.take() {
            require((0xdc00..=0xdfff).contains(&code))?;
            at = first;
            code = 0x10000 + ((high - 0xd800) << 10) + code - 0xdc00;
        } else if (0xd800..=0xdbff).contains(&code) {
            lead = Some((i, code));
            continue;
        }
        require(code > 0 && code <= 0x10ffff && !(0xdc00..=0xdfff).contains(&code))?;
        found.push((at, char::from_u32(code).ok_or(Failure::Invalid)?));
    }
    require(lead.is_none())?;
    Ok(found)
}

/// Round half to even, as the page angle is a whole number of quarter turns.
fn quarter_turns(angle: f64) -> i64 {
    (angle / (std::f64::consts::PI / 2.0)).round_ties_even() as i64
}

pub fn extract(page: &Page, geometry: bool, with_links: bool) -> Res<TextData> {
    let space = Space::new(page)?;
    let rotation = i64::from(page.rotation()? / 90);
    let handle = page.text_page()?;
    let found = characters(&handle)?;
    let words: String = found.iter().map(|(_, ch)| *ch).collect();
    let joins = continues(&words);
    let mut data = TextData::default();
    let mut previous: Option<(f64, f64)> = None;
    let (mut line, mut line_start) = (0, 0);
    for (start, (i, ch)) in found.iter().copied().enumerate() {
        let mut bounds = None;
        let mut origin = None;
        let mut angle = 0;
        if !handle.generated(i) {
            origin = handle.origin(i);
            if geometry {
                if let Some(rect) = handle.loose_box(i) {
                    bounds = Some(space.bounds(rect)?);
                }
                if bounds.is_none_or(|b| b[0] == b[2] || b[1] == b[3]) {
                    let [x0, y0, x1, y1] = handle.char_box(i)?;
                    bounds = Some(space.bounds([x0, y1, x1, y0])?);
                }
                angle = quarter_turns(handle.angle(i));
            }
        }
        let join = joins[start] || (origin.is_some() && origin == previous);
        previous = origin;
        if !join {
            bound(data.ends.len().max(data.groups.len()) < 65536)?;
        }
        if !geometry {
            match (join, data.ends.last_mut()) {
                (true, Some(end)) => *end = start + 1,
                _ => data.ends.push(start + 1),
            }
            continue;
        }
        match (join, data.groups.last_mut()) {
            (true, Some(group)) => {
                group.1 += 1;
                if let Some(b) = bounds {
                    let old = group.5.unwrap_or(b);
                    group.5 = Some([
                        b[0].min(old[0]),
                        b[1].min(old[1]),
                        b[2].max(old[2]),
                        b[3].max(old[3]),
                    ]);
                }
            }
            _ => {
                let bidi = u8::from(matches!(bidi_class(ch), BidiClass::R | BidiClass::AL));
                let axis = (rotation - angle + 2 * i64::from(bidi)).rem_euclid(4) as u8;
                data.groups
                    .push(Group(start, start + 1, line, axis, bidi, bounds));
            }
        }
        if (ch == '\n' || ch == '\r') && !(ch == '\n' && start > 0 && found[start - 1].1 == '\r') {
            orient(&mut data.groups, line_start);
            line_start = data.groups.len();
            line += 1;
        }
    }
    if geometry {
        orient(&mut data.groups, line_start);
    }
    bound(words.len() <= 262144)?;
    data.words = words;
    if geometry && with_links {
        data.links = destinations(page, &space, &data.groups)?;
    }
    Ok(data)
}

/// Whether the address may be offered as a link: a short web or mail address without
/// whitespace or control characters.
fn acceptable(url: &str) -> bool {
    if url.chars().count() > 2048 || url.chars().any(|c| c <= ' ' || c == '\u{7f}') {
        return false;
    }
    let mut rest = url;
    let mut scheme = String::new();
    if let Some(i) = url.find(':')
        && i > 0
        && url.as_bytes()[0].is_ascii_alphabetic()
        && url[..i]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        scheme = url[..i].to_ascii_lowercase();
        rest = &url[i + 1..];
    }
    let mut netloc = None;
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = Some(&after[..end]);
        rest = &after[end..];
    }
    if let Some(netloc) = netloc
        && !valid_netloc(netloc)
    {
        return false;
    }
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    match scheme.as_str() {
        "http" | "https" => netloc.is_some_and(|n| !hostname(n).is_empty()),
        "mailto" => !path.is_empty(),
        _ => false,
    }
}

fn hostname(netloc: &str) -> &str {
    let info = netloc.rsplit('@').next().unwrap_or_default();
    match info.split_once('[') {
        Some((_, bracketed)) => bracketed.split(']').next().unwrap_or_default(),
        None => info.split(':').next().unwrap_or_default(),
    }
}

/// The checks that make splitting an address fail: unbalanced brackets, a bracketed host that
/// is not an IPv6 address, and compatibility characters that normalise to a delimiter.
fn valid_netloc(netloc: &str) -> bool {
    let (open, close) = (netloc.contains('['), netloc.contains(']'));
    if open != close {
        return false;
    }
    if open {
        let host = netloc
            .split_once('[')
            .map_or("", |(_, h)| h.split(']').next().unwrap_or(""));
        let valid = if host.starts_with('v') {
            host.split_once('.').is_some_and(|(version, tail)| {
                version.len() > 1
                    && version[1..].bytes().all(|b| b.is_ascii_hexdigit())
                    && !tail.is_empty()
            })
        } else {
            let (address, zone) = host
                .split_once('%')
                .map_or((host, None), |(a, z)| (a, Some(z)));
            address.parse::<Ipv6Addr>().is_ok()
                && zone.is_none_or(|z| !z.is_empty() && !z.contains(['/', '%', '\0']))
        };
        if !valid {
            return false;
        }
    }
    const DELIMITERS: &[char] = &[
        '\u{2100}', '\u{2101}', '\u{2105}', '\u{2106}', '\u{214d}', '\u{2047}', '\u{2048}',
        '\u{2049}', '\u{2a74}', '\u{fe13}', '\u{fe16}', '\u{fe55}', '\u{fe56}', '\u{fe5f}',
        '\u{fe6b}', '\u{ff03}', '\u{ff0f}', '\u{ff1a}', '\u{ff1f}', '\u{ff20}',
    ];
    netloc.is_ascii() || !netloc.contains(DELIMITERS)
}

/// The address of a link action.
fn address(page: &Page, action: FPDF_ACTION) -> Option<String> {
    let doc = page.doc().raw();
    let n = unsafe { lib().FPDFAction_GetURIPath(doc, action, null_mut(), 0) } as usize;
    if !(2..=8193).contains(&n) {
        return None;
    }
    let mut buffer = vec![0u8; n];
    let got =
        unsafe { lib().FPDFAction_GetURIPath(doc, action, buffer.as_mut_ptr().cast(), n as _) };
    if got as usize != n {
        return None;
    }
    buffer.pop();
    String::from_utf8(buffer).ok().filter(|url| acceptable(url))
}

fn destination(page: &Page, link: FPDF_LINK) -> Res<Option<Target>> {
    let doc = page.doc();
    let mut dest = unsafe { lib().FPDFLink_GetDest(doc.raw(), link) };
    if dest.is_null() {
        let action = unsafe { lib().FPDFLink_GetAction(link) };
        if action.is_null() {
            return Ok(None);
        }
        let kind = unsafe { lib().FPDFAction_GetType(action) };
        if kind == ACTION_URI {
            return Ok(address(page, action).map(Target::Url));
        }
        if kind == ACTION_GOTO {
            dest = unsafe { lib().FPDFAction_GetDest(doc.raw(), action) };
        }
    }
    if dest.is_null() {
        return Ok(None);
    }
    let index = unsafe { lib().FPDFDest_GetDestPageIndex(doc.raw(), dest) };
    if index < 0 || index as usize >= doc.len() {
        return Ok(None);
    }
    let index = index as usize;
    let (mut left, mut top, mut zoom): (c_int, c_int, c_int) = (0, 0, 0);
    let (mut x, mut y, mut z) = (0.0f32, 0.0f32, 0.0f32);
    let located = unsafe {
        lib().FPDFDest_GetLocationInPage(
            dest, &mut left, &mut top, &mut zoom, &mut x, &mut y, &mut z,
        )
    };
    if located == 0 {
        return Ok(Some(Target::Page(index, 0.0, 0.0)));
    }
    let target = doc.page(index)?;
    let coords = Space::new(&target)?;
    let (l, t) = coords.paper(0.0, 0.0);
    let (x, y) = coords.display(
        if left != 0 { f64::from(x) } else { l },
        if top != 0 { f64::from(y) } else { t },
    )?;
    Ok(Some(Target::Page(index, x, y)))
}

fn destinations(page: &Page, space: &Space, groups: &[Group]) -> Res<Vec<Link>> {
    let mut found = Vec::new();
    let mut cursor: c_int = 0;
    let mut link: FPDF_LINK = null_mut();
    let (mut work, mut count) = (0, 0);
    while unsafe { lib().FPDFLink_Enumerate(page.raw(), &mut cursor, &mut link) } != 0 {
        count += 1;
        bound(count <= 4096)?;
        work += groups.len() + 1;
        bound(work <= 4_000_000)?;
        let target = destination(page, link)?;
        let mut rect = FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        let Some(target) = target else { continue };
        if unsafe { lib().FPDFLink_GetAnnotRect(link, &mut rect) } == 0 {
            continue;
        }
        let [x, y, u, v] =
            space.bounds([rect.left, rect.top, rect.right, rect.bottom].map(f64::from))?;
        if x == u || y == v {
            continue;
        }
        let hits: Vec<&Group> = groups
            .iter()
            .filter(|g| {
                g.5.is_some_and(|b| {
                    x <= (b[0] + b[2]) / 2.0
                        && (b[0] + b[2]) / 2.0 <= u
                        && y <= (b[1] + b[3]) / 2.0
                        && (b[1] + b[3]) / 2.0 <= v
                })
            })
            .collect();
        found.push(Link(
            hits.first().map_or(0, |g| g.0),
            hits.last().map_or(0, |g| g.1),
            [x, y, u, v],
            target,
        ));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_follow_unicode_text_segmentation() {
        let text =
            "e\u{301}\u{1f1e8}\u{1f1f3}\u{1f1e8}\r\n\u{1f468}\u{200d}\u{1f469}\u{ac00}\u{11a8}x";
        let flags = continues(text);
        let starts: Vec<usize> = flags
            .iter()
            .enumerate()
            .filter(|(_, c)| !**c)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(starts, [0, 2, 4, 5, 7, 10, 12]);
    }

    #[test]
    fn only_plain_web_and_mail_addresses_are_links() {
        for ok in [
            "https://example.org/",
            "HTTP://user@Example.org:8080/a?b#c",
            "https://[::1]/x",
            "mailto:me@example.org",
        ] {
            assert!(acceptable(ok), "{ok}");
        }
        for bad in [
            "javascript:alert(1)",
            "https:///x",
            "https://",
            "https:example.org",
            "mailto:",
            "mailto:?subject=x",
            "https://exa mple.org",
            "https://[::1/x",
            "https://[nope]/x",
            "file:///etc/passwd",
            "https://a\u{ff0f}b/",
        ] {
            assert!(!acceptable(bad), "{bad}");
        }
        assert!(!acceptable(&format!(
            "https://example.org/{}",
            "a".repeat(2048)
        )));
    }
}
