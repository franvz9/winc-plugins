//! Code that the user adds from the editor to the next message. Each non-empty selection of the
//! active document becomes an item with its text and where it comes from. The agent receives an
//! item as an embedded resource, or as text when it takes no embedded context.

use serde_json::{Value, json};
use winc_plugin::Cancel;

use crate::actions::name_of;
use crate::page;
use crate::state::{ContextItem, Ctx, Dirty};
use crate::text::*;
use crate::winc::{self, Document, Position};

/// The most items in one message.
const MAX_ITEMS: usize = 8;
/// The most bytes of text in one item and in all items of a message.
const MAX_ITEM_BYTES: usize = 64 * 1024;
const MAX_TOTAL_BYTES: usize = 256 * 1024;

/// Why an item is not added.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Count,
    ItemSize,
    TotalSize,
}

impl ContextItem {
    /// The last selected line. A selection that ends at the start of a line does not include it.
    pub fn last_line(&self) -> usize {
        if self.end.column == 1 && self.end.line > self.start.line {
            self.end.line - 1
        } else {
            self.end.line
        }
    }

    /// The file name with the selected lines, such as `main.rs:12-30`.
    pub fn label(&self) -> String {
        let (first, last) = (self.start.line, self.last_line());
        if first == last {
            format!("{}:{first}", self.name)
        } else {
            format!("{}:{first}-{last}", self.name)
        }
    }

    /// The URI of the selected lines. The agent runs on the machine that holds the document.
    fn uri(&self) -> String {
        let lines = format!("#L{}-L{}", self.start.line, self.last_line());
        match &self.path {
            Some(path) => format!("{}{lines}", file_uri(path)),
            None => format!("untitled:{}{lines}", percent_encode(&self.name)),
        }
    }

    /// The block that sends the item to an agent that takes no embedded context.
    fn text_block(&self) -> String {
        let place = self.path.as_deref().unwrap_or(&self.name);
        let (first, last) = (self.start.line, self.last_line());
        let lines = if first == last {
            first.to_string()
        } else {
            format!("{first}-{last}")
        };
        let longest = self
            .text
            .split(|c| c != '`')
            .map(str::len)
            .max()
            .unwrap_or_default();
        let fence = "`".repeat(longest.max(2) + 1);
        format!(
            "<selection>\nLocation: {place}\nLines: {lines}\n{fence}{}\n{}\n{fence}\n</selection>",
            self.language, self.text
        )
    }
}

/// The blocks of a prompt for `items`: resources when the agent takes embedded context, else
/// text.
pub fn blocks(items: &[ContextItem], embedded: bool) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            if embedded {
                json!({
                    "type": "resource",
                    "resource": {"uri": item.uri(), "mimeType": "text/plain", "text": item.text},
                })
            } else {
                json!({"type": "text", "text": item.text_block()})
            }
        })
        .collect()
}

/// The `file://` URI of the absolute path `path`.
fn file_uri(path: &str) -> String {
    let drive = path.as_bytes();
    let windows = drive.len() >= 3 && drive[0].is_ascii_alphabetic() && drive[1] == b':';
    let path = if windows {
        format!("/{}", path.replace('\\', "/"))
    } else {
        path.to_owned()
    };
    format!("file://{}", percent_encode(&path))
}

/// The text with the bytes that a URI does not allow written as `%XX`.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The byte offset of `at` in `text`. A column past the end of its line is the end of the line.
/// `None` when the line does not exist.
fn offset(text: &str, at: Position) -> Option<usize> {
    let mut line_start = 0;
    for _ in 1..at.line {
        line_start += text[line_start..].find('\n')? + 1;
    }
    let rest = &text[line_start..];
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let within = line
        .char_indices()
        .map(|(at, _)| at)
        .nth(at.column.checked_sub(1)?)
        .unwrap_or(line.len());
    Some(line_start + within)
}

/// The text between two places of `text`, in either order. Lines and columns start at 1 and
/// columns count Unicode scalar values. `None` when the range is empty or outside the text.
fn selected_text(text: &str, a: Position, b: Position) -> Option<&str> {
    let (start, end) = (a.min(b), a.max(b));
    let selected = text.get(offset(text, start)?..offset(text, end)?)?;
    (!selected.is_empty()).then_some(selected)
}

/// Adds the selections of the active document to the message being written. A notice tells
/// when there is nothing to add and why a selection is not added, once for each reason.
pub fn add_selection(ctx: &Ctx) {
    let document = match winc::get_document(&ctx.host, &Cancel::default()) {
        Ok(document) => document,
        Err(error) => {
            let text = ctx.format(CONTEXT_FAILED, &[("message", &error.message)]);
            winc::notify(&ctx.host, &text, true);
            return;
        }
    };
    let mut found = false;
    let mut added = 0;
    let mut reasons: Vec<Refusal> = Vec::new();
    if let Some(document) = &document {
        for &(a, b) in &document.selections {
            let Some(text) = selected_text(&document.text, a, b) else {
                continue;
            };
            found = true;
            match add(ctx, document, (a.min(b), a.max(b)), text) {
                Ok(true) => added += 1,
                Ok(false) => {}
                Err(reason) if !reasons.contains(&reason) => reasons.push(reason),
                Err(_) => {}
            }
        }
    }
    if !found {
        winc::notify(&ctx.host, &ctx.tr(CONTEXT_NONE), true);
    }
    for reason in reasons {
        let text = match reason {
            Refusal::Count => ctx.format(CONTEXT_LIMIT, &[("count", &MAX_ITEMS.to_string())]),
            Refusal::ItemSize => ctx.format(
                CONTEXT_TOO_LARGE,
                &[("size", &(MAX_ITEM_BYTES / 1024).to_string())],
            ),
            Refusal::TotalSize => ctx.format(
                CONTEXT_TOTAL,
                &[("size", &(MAX_TOTAL_BYTES / 1024).to_string())],
            ),
        };
        winc::notify(&ctx.host, &text, true);
    }
    if added > 0 {
        page::touch(ctx, &[Dirty::Attachments]);
        // The panel shows the items. Without it, a notice confirms that they were added.
        if !ctx.lock().opened {
            winc::notify(&ctx.host, &ctx.tr(CONTEXT_ADDED), false);
        }
    }
}

/// Adds the selected `text` between `start` and `end` of `document`. The result is false when
/// the same range of the document is already in the message.
fn add(
    ctx: &Ctx,
    document: &Document,
    (start, end): (Position, Position),
    text: &str,
) -> Result<bool, Refusal> {
    let mut state = ctx.lock();
    let known =
        |item: &ContextItem| item.document == document.id && item.start == start && item.end == end;
    if state.context.iter().any(known) {
        return Ok(false);
    }
    if state.context.len() >= MAX_ITEMS {
        return Err(Refusal::Count);
    }
    if text.len() > MAX_ITEM_BYTES {
        return Err(Refusal::ItemSize);
    }
    let total: usize = state.context.iter().map(|item| item.text.len()).sum();
    if total + text.len() > MAX_TOTAL_BYTES {
        return Err(Refusal::TotalSize);
    }
    let name = match &document.path {
        Some(path) => name_of(path),
        None => document.name.clone(),
    };
    state.next_id += 1;
    let id = state.next_id;
    state.context.push(ContextItem {
        id,
        document: document.id,
        name,
        path: document.path.clone(),
        language: document.language.clone(),
        start,
        end,
        text: text.to_owned(),
    });
    Ok(true)
}

/// Removes the item `id` from the message being written.
pub fn remove(ctx: &Ctx, id: u64) {
    ctx.lock().context.retain(|item| item.id != id);
    page::touch(ctx, &[Dirty::Attachments]);
}

#[cfg(test)]
mod tests {
    use super::selected_text;
    use crate::winc::Position;

    fn at(line: usize, column: usize) -> Position {
        Position { line, column }
    }

    #[test]
    fn columns_count_scalar_values_and_ranges_may_be_reversed_or_span_lines() {
        let text = "let s = \"héllo 世界\";\nfn f() {\n    one();\n}\n";
        assert_eq!(
            selected_text(text, at(1, 10), at(1, 18)),
            Some("héllo 世界")
        );
        assert_eq!(
            selected_text(text, at(1, 18), at(1, 10)),
            Some("héllo 世界")
        );
        assert_eq!(
            selected_text(text, at(1, 18), at(3, 5)),
            Some("\";\nfn f() {\n    ")
        );
        assert_eq!(selected_text(text, at(2, 4), at(2, 4)), None);
        assert_eq!(selected_text(text, at(9, 1), at(9, 3)), None);
    }
}
