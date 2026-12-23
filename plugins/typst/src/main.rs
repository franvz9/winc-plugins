mod engine;
mod fonts;
mod layer;
mod memory;
mod protocol;
mod world;

fn main() {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|v| v.to_str())
    {
        Some("--worker") => protocol::worker(),
        Some("--measure") => finish(protocol::selftest::measure()),
        Some("--selftest") => finish(protocol::selftest::run()),
        _ => protocol::serve(),
    }
}

fn finish(result: Result<(), Box<dyn std::error::Error>>) {
    if let Err(e) = result {
        eprintln!("{} {e}", protocol::tr("selftest"));
        std::process::exit(1);
    }
}
