//! 把一些库生成的网页转成逐帧动画，不运行其中的脚本。
//!
//! 识别 Matplotlib 的 `to_jshtml()`，以及 `animation.html` 为 `jshtml` 时的显示结果。这种页面把每一
//! 帧以 base64 嵌入脚本，间隔和重复模式位于固定位置。

use std::sync::LazyLock;

use regex::Regex;
use winc_plugin::wire;

use crate::nodes::{Animation, Image, Node, Svg};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern is valid")
}

static FRAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?i)frames\[(\d+)\]\s*=\s*"data:(image/[a-z0-9.+-]+);base64,((?:[^"\\]|\\.|\\\n)*)""#)
});
static COUNT: LazyLock<Regex> = LazyLock::new(|| regex(r"var\s+frames\s*=\s*new\s+Array\((\d+)\)"));
static INTERVAL: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"new\s+Animation\(\s*frames\s*,\s*img_id\s*,\s*slider_id\s*,\s*([0-9.]+)")
});
static MODE: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?i)value="(once|loop|reflect)"[^>]*?\bchecked\b"#));
const RASTER: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// 读取 matplotlib 生成的页面。其他页面，以及帧没有全部嵌入的页面返回 `None`。
pub fn jshtml_to_animation(html: &str) -> Option<Animation> {
    if !html.contains("Animation.prototype") || !html.contains("_anim_img") {
        return None;
    }
    let count = COUNT.captures(html)?;
    let interval = INTERVAL.captures(html)?;
    let total: usize = count[1].parse().ok()?;
    if !(1..=500).contains(&total) {
        return None;
    }
    let mut found: Vec<Option<Node>> = vec![None; total];
    let mut seen = 0;
    for frame in FRAME.captures_iter(html) {
        let node = frame_node(&frame[2].to_lowercase(), &frame[3])?;
        let index: usize = frame[1].parse().ok()?;
        let slot = found.get_mut(index)?;
        if slot.replace(node).is_none() {
            seen += 1;
        }
    }
    if seen != total {
        return None;
    }
    let interval: f64 = interval[1].parse().ok()?;
    Some(Animation {
        frames: found.into_iter().flatten().collect(),
        durations: vec![(interval.round_ties_even() as i64).max(1)],
        loop_mode: MODE
            .captures(html)
            .map_or_else(|| "loop".to_owned(), |m| m[1].to_lowercase()),
        autoplay: false,
        labels: None,
        width: None,
        height: None,
    })
}

fn frame_node(mime: &str, encoded: &str) -> Option<Node> {
    let data: String = encoded
        .replace("\\\n", "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if RASTER.contains(&mime) {
        return Some(Node::Image(Image::new(mime, data)));
    }
    if mime == "image/svg+xml" {
        let bytes = wire::decode(&data)?;
        return Some(Node::Svg(Svg {
            source: String::from_utf8(bytes).ok()?,
            width: None,
            height: None,
        }));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_that_are_not_embedded_are_rejected() {
        let html = "<img id=\"_anim_img1\"><script>Animation.prototype.x = 1;\
            var frames = new Array(2);\
            frames[0] = \"frames/frame0000.png\"; frames[1] = \"frames/frame0001.png\";\
            new Animation(frames, img_id, slider_id, 100.0, loop_select_id);</script>";
        assert_eq!(jshtml_to_animation(html), None);
        assert_eq!(jshtml_to_animation("<p>frames</p>"), None);
    }

    #[test]
    fn embedded_frames_interval_and_mode_are_read() {
        let html = "<img id=\"_anim_img1\"><script>Animation.prototype.x = 1;\
            var frames = new Array(2);\
            frames[0] = \"data:image/png;base64,AAAA\"; frames[1] = \"data:image/png;base64,BBBB\";\
            new Animation(frames, img_id, slider_id, 80.5, loop_select_id);</script>\
            <input type=\"radio\" value=\"reflect\" checked>";
        let animation = jshtml_to_animation(html).expect("an animation");
        assert_eq!(animation.frames.len(), 2);
        assert_eq!(animation.durations, [80]);
        assert_eq!(animation.loop_mode, "reflect");
        assert!(!animation.autoplay);
    }
}
