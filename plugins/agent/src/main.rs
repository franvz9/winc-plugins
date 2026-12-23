mod acp;
mod actions;
mod agents;
mod attach;
mod confirm;
mod context;
mod diffstat;
mod files;
mod history;
mod icons;
mod page;
mod picker;
mod pictures;
mod plugin;
mod remote;
mod review;
mod session;
mod slash;
mod state;
mod store;
mod terminals;
mod text;
mod winc;

use winc_plugin::{Fault, Messages};

fn fault_key(fault: Fault) -> &'static str {
    match fault {
        Fault::Method => text::FAULT_METHOD,
        Fault::Cancelled => text::FAULT_CANCELLED,
        _ => text::FAULT_FAILED,
    }
}

fn main() {
    let messages = Messages::new(
        &[
            ("en-US", include_str!("../locales/en-US.json")),
            ("zh-CN", include_str!("../locales/zh-CN.json")),
        ],
        fault_key,
    );
    winc_plugin::serve(messages, plugin::Agent::default());
}
