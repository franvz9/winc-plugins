//! Inline SVG icons for the thread and the nodes that draw them.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::agents::{AgentInfo, CUSTOM, FALLBACK_ICON};

/// The size of a small icon in the thread. The extra height centres it on a line of text.
const SMALL: (u32, u32) = (16, 20);
/// The size of the faded icon in the empty chat and its opacity.
const BACKGROUND: u32 = 96;
const FADE: &str = "0.2";
/// The colour of agents without a brand colour of their own.
const NEUTRAL: &str = "#8b8f98";

/// Brand colours by registry id.
const BRANDS: &[(&str, &str)] = &[
    ("claude-acp", "#d97757"),
    ("codex-acp", "#10a37f"),
    ("gemini", "#4285f4"),
    ("github-copilot-cli", "#8957e5"),
    ("cursor", "#f54e00"),
    ("qwen-code", "#615ced"),
    ("kimi-code", "#1783ff"),
    ("amp-acp", "#ff5543"),
    ("mistral-vibe", "#fa520f"),
    ("gitlab-duo", "#fc6d26"),
    ("kiro", "#9046ff"),
];

fn wrap(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 -2 16 20" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
    )
}

const CHIP: &str = r#"<rect x="4" y="4" width="8" height="8" rx="1.5"/><path d="M6.5 1.75v2.25M9.5 1.75v2.25M6.5 12v2.25M9.5 12v2.25M1.75 6.5H4M1.75 9.5H4M12 6.5h2.25M12 9.5h2.25"/>"#;

/// The drawing for the kind of a tool call.
fn kind_body(kind: &str) -> &'static str {
    match kind {
        "read" => {
            r#"<path d="M4 1.75h5l3 3v9.5H4z"/><path d="M9 1.75v3h3"/><path d="M6 8h4M6 10.5h4"/>"#
        }
        "edit" => {
            r#"<path d="M2.5 13.5l.7-3L11 2.7a1.4 1.4 0 0 1 2 0l.3.3a1.4 1.4 0 0 1 0 2L5.5 12.8z"/><path d="M9.5 4.2l2.3 2.3"/>"#
        }
        "delete" => {
            r#"<path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5M6.8 7v4M9.2 7v4"/>"#
        }
        "move" => r#"<path d="M2.5 8h10M9 4.5L12.5 8 9 11.5"/>"#,
        "search" => r#"<circle cx="7" cy="7" r="4.25"/><path d="M10.2 10.2l3.3 3.3"/>"#,
        "execute" => r#"<path d="M2.5 4l4 4-4 4M8 12h5.5"/>"#,
        "think" => {
            r#"<path d="M8 2.5a4 4 0 0 0-2.2 7.3V11h4.4V9.8A4 4 0 0 0 8 2.5zM6.2 13.5h3.6"/>"#
        }
        "fetch" => {
            r#"<circle cx="8" cy="8" r="5.5"/><path d="M2.5 8h11M8 2.5c1.8 1.7 1.8 9.3 0 11M8 2.5c-1.8 1.7-1.8 9.3 0 11"/>"#
        }
        "switch_mode" => {
            r#"<path d="M3 5.5h9.5M10 3l2.5 2.5L10 8M13 10.5H3.5M6 8l-2.5 2.5L6 13"/>"#
        }
        _ => r#"<path d="M3.5 8h.01M8 8h.01M12.5 8h.01"/>"#,
    }
}

/// The drawing for the status of a tool call.
fn status_body(status: &str) -> &'static str {
    match status {
        "in_progress" => r#"<path d="M8 2.5a5.5 5.5 0 1 0 5.5 5.5"/>"#,
        "completed" => r#"<path d="M3.5 8.5l3 3 6-6.5"/>"#,
        "failed" => r#"<path d="M4 4l8 8M12 4l-8 8"/>"#,
        "cancelled" => r#"<circle cx="8" cy="8" r="5.5"/><path d="M4.5 11.5l7-7"/>"#,
        _ => r#"<circle cx="8" cy="8" r="5.5"/><path d="M8 5v3.2l2 1.3"/>"#,
    }
}

/// A small icon node. A hotspot over the whole icon gives it a tooltip and, with `click`, a
/// click id.
fn small(body: &str, tip: &str, click: Option<&str>) -> Value {
    let (w, h) = SMALL;
    let mut spot = json!({"x": 0, "y": 0, "w": w, "h": h, "tooltip": tip});
    if let Some(id) = click {
        spot["id"] = json!(id);
    }
    json!({
        "type": "svg",
        "source": wrap(body),
        "width": w,
        "height": h,
        "alt": tip,
        "hotspots": [spot],
    })
}

pub fn kind(kind: &str, tip: &str, click: Option<&str>) -> Value {
    small(kind_body(kind), tip, click)
}

pub fn status(status: &str, tip: &str, click: Option<&str>) -> Value {
    small(status_body(status), tip, click)
}

/// The icon of an agent at the size of a line of text. A drawing made here fills the height of
/// the line, a downloaded icon is square.
pub fn agent_small(agent: &AgentInfo) -> Value {
    let file = agent_file(agent);
    let height = if file.is_some() { 16 } else { SMALL.1 };
    json!({
        "type": "svg",
        "source": file.unwrap_or_else(|| agent_drawing(agent)),
        "width": 16,
        "height": height,
        "alt": agent.name,
    })
}

/// A check mark that fills a line of text, with a text for screen readers.
pub fn check(alt: &str) -> Value {
    let (w, h) = SMALL;
    json!({
        "type": "svg",
        "source": wrap(status_body("completed")),
        "width": w,
        "height": h,
        "alt": alt,
    })
}

/// A transparent node that is `height` pixels tall and one pixel wide.
pub fn spacer(height: u32) -> Value {
    json!({
        "type": "svg",
        "source": format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="{height}"/>"#),
        "width": 1,
        "height": height,
        "alt": "",
    })
}

/// The disclosure chevron of a tool call: pointing down when its details are open.
pub fn chevron(open: bool, tip: &str, click: Option<&str>) -> Value {
    let body = if open {
        r#"<path d="M4 6.5l4 4 4-4"/>"#
    } else {
        r#"<path d="M6.5 4l4 4-4 4"/>"#
    };
    small(body, tip, click)
}

/// A fixed-width indicator with the full connection status on hover.
pub fn dot(colour: &str, status: &str) -> Value {
    let source = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 12 28"><circle cx="6" cy="14" r="4" fill="{colour}"/></svg>"#
    );
    let tip: String = status.chars().take(500).collect();
    json!({
        "type": "svg", "source": source, "width": 12, "height": 28, "alt": tip,
        "hotspots": [{"x": 0, "y": 0, "w": 12, "h": 28, "tooltip": tip}],
    })
}

/// The downloaded icon of an agent, when there is one.
fn agent_file(agent: &AgentInfo) -> Option<String> {
    (agent.id != CUSTOM && agent.icon != FALLBACK_ICON)
        .then(|| fs::read_to_string(Path::new(&agent.icon)).ok())
        .flatten()
        .filter(|text| text.trim_start().starts_with("<svg"))
}

/// The drawing for an agent without a downloaded icon.
fn agent_drawing(agent: &AgentInfo) -> String {
    if agent.id == CUSTOM {
        wrap(r#"<path d="m5 4-4 4 4 4m6-8 4 4-4 4"/>"#)
    } else {
        wrap(CHIP)
    }
}

/// The icon source of an agent. Registry icons use `currentColor`.
fn agent_source(agent: &AgentInfo) -> String {
    agent_file(agent).unwrap_or_else(|| agent_drawing(agent))
}

/// The source with every `currentColor` replaced by `colour`.
fn tinted(source: &str, colour: &str) -> String {
    const NAME: &str = "currentcolor";
    let lower = source.to_ascii_lowercase();
    let mut out = String::with_capacity(source.len());
    let mut from = 0;
    for (at, _) in lower.match_indices(NAME) {
        out.push_str(&source[from..at]);
        out.push_str(colour);
        from = at + NAME.len();
    }
    out.push_str(&source[from..]);
    out
}

/// The source with the content of the root element wrapped in a group of low opacity.
fn faded(source: &str) -> String {
    let wrapped = || {
        let start = source.find("<svg")?;
        let mut quote = None;
        let mut end = None;
        for (at, c) in source[start..].char_indices() {
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), _) if open == c => quote = None,
                (None, '>') => {
                    end = Some(start + at);
                    break;
                }
                _ => {}
            }
        }
        let end = end.filter(|end| !source[..*end].ends_with('/'))?;
        let close = source.rfind("</svg>").filter(|close| *close > end)?;
        Some(format!(
            "{}<g opacity=\"{FADE}\">{}</g>{}",
            &source[..=end],
            &source[end + 1..close],
            &source[close..]
        ))
    };
    wrapped().unwrap_or_else(|| source.to_owned())
}

/// The large, faded icon in the colour of the agent that fills the empty chat.
pub fn background(agent: &AgentInfo) -> Value {
    let colour = BRANDS
        .iter()
        .find(|(id, _)| *id == agent.id)
        .map_or(NEUTRAL, |(_, colour)| *colour);
    json!({
        "type": "svg",
        "source": faded(&tinted(&agent_source(agent), colour)),
        "width": BACKGROUND,
        "height": BACKGROUND,
        "alt": agent.name,
    })
}
