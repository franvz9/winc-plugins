//! The images of the chat: in messages, on tool calls, attached to the next message and on
//! queued messages.

use super::*;
use crate::pictures::{Pic, Skip, Upload};

/// The height of the images the user attached, in logical pixels.
const USER_HEIGHT: u32 = 96;
/// The height of the thumbnails above the input and on queued messages.
const THUMB_HEIGHT: u32 = 48;

/// The node of an image, or a muted line that says why it is not shown. Winc scales an image
/// that is wider than the panel to its width.
fn pic_node(ctx: &Ctx, state: &State, pic: &Pic, height: Option<u32>) -> Value {
    match pic {
        Pic::Stored { key, svg } if state.pictures.is_live(key) => {
            let mut node = json!({"type": if *svg { "svg" } else { "image" }, "key": key});
            if let Some(height) = height {
                node["height"] = json!(height);
            }
            node
        }
        Pic::Stored { .. } => muted(ctx.tr(UI_IMAGE_LIMIT)),
        Pic::Skipped(Skip::Unsupported) => muted(ctx.tr(UI_IMAGE_UNSUPPORTED)),
        Pic::Skipped(Skip::TooLarge) => muted(ctx.tr(UI_IMAGE_TOO_LARGE)),
    }
}

/// The node of an image in the conversation.
pub(super) fn message_image(ctx: &Ctx, state: &State, pic: &Pic, user: bool) -> Value {
    pic_node(ctx, state, pic, user.then_some(USER_HEIGHT))
}

/// The images a tool call produced.
pub(super) fn tool_images(ctx: &Ctx, state: &State, tool: &Tool) -> Vec<Value> {
    tool.pics
        .iter()
        .map(|pic| pic_node(ctx, state, pic, None))
        .collect()
}

/// The thumbnails of the images of a queued message.
pub(super) fn queued_images(ctx: &Ctx, state: &State, queued: &Queued) -> Option<Value> {
    (!queued.images.is_empty()).then(|| {
        let thumbs: Vec<Value> = queued
            .images
            .iter()
            .map(|image| pic_node(ctx, state, &image.pic, Some(THUMB_HEIGHT)))
            .collect();
        json!({"type": "box", "direction": "row", "gap": 8, "children": thumbs})
    })
}

/// The thumbnails and the code above the input, each with a button that removes it.
pub(super) fn attachments_node(ctx: &Ctx, state: &State) -> Value {
    let thumbs: Vec<Value> = state
        .attachments
        .iter()
        .map(|image| {
            json!({
                "type": "box",
                "direction": "row",
                "gap": 2,
                "children": [
                    pic_node(ctx, state, &image.pic, Some(THUMB_HEIGHT)),
                    icon_button(&format!("ar:{}", image.id), ctx.tr(UI_REMOVE), "winc:delete", false),
                ],
            })
        })
        .collect();
    let mut children = Vec::new();
    if !thumbs.is_empty() {
        children.push(json!({"type": "box", "direction": "row", "gap": 8, "children": thumbs}));
    }
    children.extend(context_nodes(ctx, state));
    json!({"type": "box", "id": ATTACHMENTS, "gap": 4, "children": children})
}

/// Sends the images that Winc does not have yet.
pub(super) fn upload(ctx: &Ctx) {
    let unsent: Vec<Upload> = ctx.lock().pictures.take_unsent();
    for image in unsent {
        winc::put_image(&ctx.host, &image.key, image.mime, &image.data);
    }
}

/// Tells Winc to drop the images that nothing shows any more.
pub(super) fn release(ctx: &Ctx) {
    let freed = {
        let mut state = ctx.lock();
        state.free_pictures();
        state.pictures.take_freed()
    };
    for key in freed {
        winc::drop_image(&ctx.host, &key);
    }
}
