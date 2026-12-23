mod db;
mod page;

use winc_plugin::Messages;

fn main() {
    let messages = Messages::new(
        &[
            ("en-US", include_str!("../locales/en-US.json")),
            ("zh-CN", include_str!("../locales/zh-CN.json")),
        ],
        page::fault_key,
    );
    winc_plugin::serve(messages, page::Plugin::default());
}
