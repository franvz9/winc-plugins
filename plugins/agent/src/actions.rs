//! The buttons of a tool call: the diff it reports and the options of a permission request.

use crate::acp::Content;
use crate::page;
use crate::review;
use crate::state::{Ctx, Dirty};

/// The last part of a path.
pub fn name_of(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

/// Opens the diff that a tool call reports for its `at`th file.
pub fn tool_diff(ctx: &Ctx, tool: usize, at: usize) {
    let found = {
        let state = ctx.lock();
        state.tools.get(tool).and_then(|tool| {
            tool.content
                .iter()
                .filter_map(|content| match content {
                    Content::Diff { path, old, new } => {
                        Some((path.clone(), old.clone(), new.clone()))
                    }
                    _ => None,
                })
                .nth(at)
        })
    };
    if let Some((path, old, new)) = found {
        review::tool_diff(ctx, &path, old.as_deref().unwrap_or_default(), &new);
    }
}

/// Answers the permission request of a tool call with its `option`th option.
pub fn choose(ctx: &Ctx, tool: usize, option: usize) {
    let answer = {
        let mut state = ctx.lock();
        let Some(prompt) = state.tools.get_mut(tool).and_then(|t| t.prompt.take()) else {
            return;
        };
        match prompt.options.get(option) {
            Some(chosen) => Some((prompt.answer, chosen.id.clone())),
            None => {
                state.tools[tool].prompt = Some(prompt);
                None
            }
        }
    };
    if let Some((answer, option_id)) = answer {
        let _ = answer.send(Some(option_id));
        page::touch(ctx, &[Dirty::Tool(tool), Dirty::Status]);
    }
}
