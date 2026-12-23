//! The code added to a message: a row for each item above the input and the labels on queued
//! messages.

use super::*;
use crate::state::ContextItem;

/// The labels of `items`, such as `main.rs:12-30, lib.rs:4`.
pub(super) fn labels(items: &[ContextItem]) -> String {
    let labels: Vec<String> = items.iter().map(ContextItem::label).collect();
    labels.join(", ")
}

/// A row for each item above the input, with a button that removes it.
pub(super) fn context_nodes(ctx: &Ctx, state: &State) -> Vec<Value> {
    state
        .context
        .iter()
        .map(|item| {
            let label = short_name(&item.label(), FILE_WIDTH);
            file_row(vec![
                json!({"type": "text", "mono": true, "text": label}),
                icon_button(
                    &format!("cr:{}", item.id),
                    ctx.tr(UI_REMOVE),
                    "winc:delete",
                    false,
                ),
            ])
        })
        .collect()
}
