#![allow(clippy::chunks_exact_to_as_chunks, clippy::needless_range_loop)]

mod draw;
mod fonts;
mod history;
mod lettering;
mod protocol;
mod raster;
mod selftest;

use winc_plugin::Messages;

fn messages() -> Messages {
    Messages::new(
        &[
            ("en-US", include_str!("../locales/en-US.json")),
            ("zh-CN", include_str!("../locales/zh-CN.json")),
        ],
        protocol::fault_key,
    )
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref().and_then(|v| v.to_str()) == Some("--selftest") {
        if let Err(message) = selftest::run(args.next().map(Into::into), &messages()) {
            eprintln!("{message}");
            std::process::exit(1);
        }
        return;
    }
    winc_plugin::serve(messages(), protocol::Plugin::default());
}
