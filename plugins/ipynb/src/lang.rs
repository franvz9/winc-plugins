//! 所选语言的界面文本。

use std::sync::LazyLock;
use winc_plugin::{Fault, Messages};

fn fault_key(_: Fault) -> &'static str {
    "failed"
}

/// 与 Winc 连接所用的一套新的消息表。
pub fn messages() -> Messages {
    Messages::new(
        &[
            ("en-US", include_str!("../locales/en-US.json")),
            ("zh-CN", include_str!("../locales/zh-CN.json")),
        ],
        fault_key,
    )
}

static MESSAGES: LazyLock<Messages> = LazyLock::new(messages);

/// 选用 Winc 窗口语言对应的表。
pub fn select(locale: &str) {
    MESSAGES.select(if locale == "zh-CN" { "zh-CN" } else { "en-US" });
}

/// 名为 `name` 的消息。
pub fn tr(name: &str) -> &str {
    MESSAGES.text(name)
}

/// 名为 `name` 的消息，其中每个 `{key}` 换成对应的值。
pub fn trf(name: &str, args: &[(&str, &str)]) -> String {
    MESSAGES.format(name, args)
}

/// 带千位分隔符的数字，如 `{count:,}` 的显示。
pub fn thousands(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
