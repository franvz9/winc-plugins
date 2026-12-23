//! The agent picker: the entries that match the search, the highlighted entry and the keys of
//! the search box.

use std::thread;

use crate::agents::{self, AgentInfo};
use crate::state::{Ctx, State};
use crate::{confirm, page, session, winc};

/// The entries that match the search, in the order of the picker: the agents of the registry,
/// then Custom.
pub fn choices(state: &State) -> Vec<&AgentInfo> {
    let wanted = state.filter.trim().to_lowercase();
    let matches = |agent: &&AgentInfo| agent.name.to_lowercase().contains(&wanted);
    let registry = state
        .agents
        .iter()
        .filter(|agent| agent.id != agents::CUSTOM)
        .filter(matches);
    let custom = state
        .agents
        .iter()
        .filter(|agent| agent.id == agents::CUSTOM)
        .filter(matches);
    registry.chain(custom).collect()
}

/// The index after moving the highlight from `at` over `len` entries. It wraps around at the
/// ends.
pub fn step(at: usize, len: usize, down: bool) -> usize {
    match (down, len) {
        (_, 0) => 0,
        (true, _) => (at + 1) % len,
        (false, _) => (at + len - 1) % len,
    }
}

/// Handles a key that the search box declared. Up and Down move the highlight, Enter picks the
/// highlighted agent and Escape goes back to the chat.
pub fn key(ctx: &Ctx, key: &str) {
    let mut state = ctx.lock();
    if !state.picking {
        return;
    }
    let ids: Vec<String> = choices(&state)
        .into_iter()
        .map(|agent| agent.id.clone())
        .collect();
    let at = state.picker_at.min(ids.len().saturating_sub(1));
    match key {
        "up" | "down" if !ids.is_empty() => {
            state.picker_at = step(at, ids.len(), key == "down");
            for (id, node) in page::picker_parts(ctx, &state) {
                winc::update(&ctx.host, &id, node);
            }
            let row = format!("pick:{}", ids[state.picker_at]);
            drop(state);
            winc::reveal(&ctx.host, &row);
        }
        "enter" => {
            let Some(id) = ids.get(at).cloned() else {
                return;
            };
            drop(state);
            let ctx = ctx.clone();
            thread::spawn(move || confirm::pick_agent(&ctx, &id));
        }
        "escape" => {
            drop(state);
            let ctx = ctx.clone();
            thread::spawn(move || session::close_view(&ctx));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{choices, step};
    use crate::agents::{AgentInfo, Source};
    use crate::state::State;

    fn agent(id: &str, name: &str) -> AgentInfo {
        AgentInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            icon: String::new(),
            family: None,
            source: Source::Unknown,
        }
    }

    #[test]
    fn the_highlight_wraps_over_the_entries_that_match_the_search() {
        let mut state = State::new();
        state.agents = vec![
            agent("codex-acp", "Codex"),
            agent("gemini", "Gemini CLI"),
            agent("cline", "Cline"),
            agent("custom", "Custom"),
        ];
        state.filter = " cl ".to_owned();
        let ids = |state: &State| -> Vec<String> {
            choices(state)
                .iter()
                .map(|agent| agent.id.clone())
                .collect()
        };
        assert_eq!(ids(&state), ["gemini", "cline"]);
        state.filter = "o".to_owned();
        let found = ids(&state);
        assert_eq!(found, ["codex-acp", "custom"]);
        assert_eq!(step(1, found.len(), true), 0);
        assert_eq!(step(0, found.len(), false), 1);
        assert_eq!(step(0, found.len(), true), 1);
    }
}
