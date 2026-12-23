//! Inline confirmations before an action that discards work.

use crate::history;
use crate::page;
use crate::review;
use crate::session;
use crate::state::{Confirm, Ctx, Dirty, Leave};

/// Draws the part of the page that shows the confirmation.
fn show(ctx: &Ctx) {
    if page::overlay(&ctx.lock()) {
        page::render(ctx);
    } else {
        page::touch(ctx, &[Dirty::Review]);
    }
}

/// Starts a new chat, after a confirmation when that drops work in progress.
pub fn new_chat(ctx: &Ctx) {
    let ask = {
        let mut state = ctx.lock();
        let ask = state.needs_leave_confirm();
        if ask {
            state.confirm = Some(Confirm::Leave(Leave::NewChat));
        }
        ask
    };
    if ask {
        show(ctx);
    } else {
        session::new_chat(ctx);
    }
}

/// Switches to the agent `id`, after a confirmation when that drops work in progress.
pub fn pick_agent(ctx: &Ctx, id: &str) {
    let ask = {
        let mut state = ctx.lock();
        let ask = state.provider != id
            && state.agents.iter().any(|agent| agent.id == id)
            && state.needs_leave_confirm();
        if ask {
            state.confirm = Some(Confirm::Leave(Leave::Agent(id.to_owned())));
        }
        ask
    };
    if ask {
        show(ctx);
    } else {
        session::pick_agent(ctx, id);
    }
}

/// Opens the past chat at `index`, after a confirmation when that drops queued messages. An
/// agent that cannot open chats shows the first message and drops nothing.
pub fn open_history(ctx: &Ctx, index: usize) {
    let ask = {
        let mut state = ctx.lock();
        let ask = (state.caps.load || state.caps.resume) && state.needs_leave_confirm();
        if ask {
            state.confirm = Some(Confirm::Leave(Leave::History(index)));
        }
        ask
    };
    if ask {
        show(ctx);
    } else {
        history::choose(ctx, index);
    }
}

/// Asks before the changes of all files are rejected.
pub fn reject_all(ctx: &Ctx) {
    ctx.lock().confirm = Some(Confirm::RejectAll);
    show(ctx);
}

/// Carries out the action that waits for a confirmation.
pub fn accept(ctx: &Ctx) {
    let Some(confirm) = ctx.lock().confirm.take() else {
        return;
    };
    match confirm {
        Confirm::Leave(Leave::NewChat) => session::new_chat(ctx),
        Confirm::Leave(Leave::Agent(id)) => session::pick_agent(ctx, &id),
        Confirm::Leave(Leave::History(index)) => history::choose(ctx, index),
        Confirm::RejectAll => {
            page::touch(ctx, &[Dirty::Review]);
            review::reject(ctx, None);
        }
    }
}

/// Drops the action that waits for a confirmation.
pub fn dismiss(ctx: &Ctx) {
    ctx.lock().confirm = None;
    show(ctx);
}
