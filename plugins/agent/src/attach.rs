//! Images the user attaches to a message. An image comes from the clipboard, from files dropped on
//! the input, from the system file chooser, or from the file tree or tab menu entry, which sends
//! the path of the file. Where Winc offers no chooser, the path is typed in a dialog. Files are
//! read through Winc.

use serde_json::Value;
use winc_plugin::{Cancel, wire};

use crate::pictures::{self, MAX_BYTES};
use crate::state::{Attachment, Ctx, Dirty, Phase, Workspace};
use crate::text::*;
use crate::{page, winc};

/// The most images in one message.
pub const MAX_ATTACHED: usize = 5;

/// Lets the user choose image files and attaches them. Winc without a file chooser gets a
/// dialog for the path of one file.
pub fn pick(ctx: &Ctx) {
    if !accepts(ctx) {
        return;
    }
    if winc::supports(&ctx.host, winc::REV_IMAGES) {
        let reply = winc::choose_file(
            &ctx.host,
            &Cancel::default(),
            &ctx.tr(UI_ATTACH),
            (&["png", "jpg", "jpeg", "gif", "webp"], true),
        );
        match reply {
            Ok(paths) => attach_all(ctx, &Workspace::local(""), &paths),
            Err(error) => winc::notify(
                &ctx.host,
                &ctx.format(ATTACH_FAILED, &[("message", &error.message)]),
                true,
            ),
        }
        return;
    }
    let Some(root) = ctx.lock().workspace.clone() else {
        return;
    };
    let reply = winc::show_input(
        &ctx.host,
        &Cancel::default(),
        (&ctx.tr(UI_ATTACH), &ctx.tr(ATTACH_PLACEHOLDER)),
    );
    if let Ok(Some(text)) = reply {
        let text = text.trim().trim_matches(['"', '\'']);
        if !text.is_empty() {
            attach_all(ctx, &root, &[resolve(&root, text)]);
        }
    }
}

/// Attaches the files dropped on the input. They are files of this machine.
pub fn dropped(ctx: &Ctx, paths: &[String]) {
    if accepts(ctx) {
        attach_all(ctx, &Workspace::local(""), paths);
    }
}

/// Attaches an image pasted into the input. `data` is base64.
pub fn pasted(ctx: &Ctx, data: String) {
    if accepts(ctx) && !add(ctx, data) {
        full(ctx);
    }
}

/// Attaches the files of the context of a menu entry.
pub fn from_menu(ctx: &Ctx, context: &Value) {
    if !accepts(ctx) {
        return;
    }
    let Some(root) = ctx.lock().workspace.clone() else {
        return;
    };
    attach_all(ctx, &root, &menu_paths(context));
}

/// Removes the attachment `id`.
pub fn remove(ctx: &Ctx, id: u64) {
    ctx.lock().attachments.retain(|image| image.id != id);
    page::touch(ctx, &[Dirty::Attachments, Dirty::Actions]);
}

/// The paths of the file or files that a menu entry was chosen for.
fn menu_paths(context: &Value) -> Vec<String> {
    let path = |path: &Value, remote: &Value| {
        path.as_str()
            .or_else(|| remote["path"].as_str())
            .map(str::to_owned)
    };
    if let Some(one) = path(&context["path"], &context["remote"]) {
        return vec![one];
    }
    let list = |key: &str| context[key].as_array().cloned().unwrap_or_default();
    let (paths, remote) = (list("paths"), list("remote"));
    (0..paths.len())
        .filter_map(|at| path(&paths[at], remote.get(at).unwrap_or(&Value::Null)))
        .collect()
}

/// The absolute path that `text` names in the folder `root`.
fn resolve(root: &Workspace, text: &str) -> String {
    if root.host.is_some() {
        if text.starts_with('/') {
            return text.to_owned();
        }
        return format!("{}/{text}", root.path.trim_end_matches('/'));
    }
    let path = std::path::Path::new(text);
    if path.is_absolute() {
        return text.to_owned();
    }
    std::path::Path::new(&root.path)
        .join(path)
        .to_string_lossy()
        .into_owned()
}

/// Whether images can be attached now. A notice says why not.
fn accepts(ctx: &Ctx) -> bool {
    let refused = {
        let state = ctx.lock();
        state.phase == Phase::Ready && !state.caps.image
    };
    if refused {
        winc::notify(&ctx.host, &ctx.tr(ATTACH_UNSUPPORTED), true);
    }
    !refused
}

/// The media type of the image that starts with `head`, from its first bytes.
fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if head.starts_with(b"\xFF\xD8\xFF") {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF8") {
        Some("image/gif")
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Tells that a message holds no more images.
fn full(ctx: &Ctx) {
    let count = MAX_ATTACHED.to_string();
    winc::notify(
        &ctx.host,
        &ctx.format(ATTACH_LIMIT, &[("count", &count)]),
        true,
    );
}

/// Attaches the image files `paths` of the folder `place` in order. A notice tells why a file
/// cannot be added, once for each reason. Nothing is added after the limit is reached.
fn attach_all(ctx: &Ctx, place: &Workspace, paths: &[String]) {
    let mut reasons: Vec<String> = Vec::new();
    for path in paths {
        if ctx.lock().attachments.len() >= MAX_ATTACHED {
            full(ctx);
            break;
        }
        match read(ctx, place, path) {
            Ok(data) => {
                if !add(ctx, data) {
                    full(ctx);
                    break;
                }
            }
            Err(reason) if !reasons.contains(&reason) => reasons.push(reason),
            Err(_) => {}
        }
    }
    for reason in reasons {
        winc::notify(&ctx.host, &reason, true);
    }
}

/// The base64 content of the file at `path`, or the notice that says why it cannot be read.
fn read(ctx: &Ctx, place: &Workspace, path: &str) -> Result<String, String> {
    match winc::read_base64(&ctx.host, &Cancel::default(), place, path) {
        Ok(Some(data)) => Ok(data),
        Ok(None) => Err(ctx.tr(ATTACH_NOT_IMAGE)),
        Err(error) => Err(ctx.format(ATTACH_FAILED, &[("message", &error.message)])),
    }
}

/// Adds the base64 image `data` to the message being written. A notice tells why it is not an
/// image that can be added. The result is false when the message holds no more images.
fn add(ctx: &Ctx, data: String) -> bool {
    let notify = |text: String| winc::notify(&ctx.host, &text, true);
    let head = wire::decode(data.get(..16).unwrap_or_default()).unwrap_or_default();
    let Some(mime) = sniff(&head).and_then(pictures::kind) else {
        notify(ctx.tr(ATTACH_NOT_IMAGE));
        return true;
    };
    let bytes = data.trim_end_matches('=').len() * 3 / 4;
    if bytes > MAX_BYTES {
        notify(ctx.tr(ATTACH_TOO_LARGE));
        return true;
    }
    {
        let mut state = ctx.lock();
        if state.attachments.len() >= MAX_ATTACHED {
            return false;
        }
        let pic = state.pictures.admit(mime, data.clone(), bytes);
        if state.attachments.iter().any(|image| image.pic == pic) {
            return true;
        }
        state.next_id += 1;
        let id = state.next_id;
        state.attachments.push(Attachment {
            id,
            pic,
            mime,
            data,
        });
    }
    page::touch(ctx, &[Dirty::Attachments, Dirty::Actions]);
    true
}
