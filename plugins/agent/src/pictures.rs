//! The images of the chat, from the agent and from the user. Winc keeps each image under a name
//! and the page refers to that name, so the page stays small and every image counts once against
//! the budget of the process.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// The largest bitmap image that Winc stores, in bytes after decoding.
pub const MAX_BYTES: usize = 3_000_000;
/// The largest SVG image that Winc stores.
const MAX_SVG_BYTES: usize = 2 << 20;
/// The bytes of all images kept for one chat, well below the 64 MiB that Winc allows a process.
const BUDGET: usize = 32 << 20;

/// Why an image is not shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Unsupported,
    TooLarge,
}

/// An image of the conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pic {
    /// Stored in Winc under `key`. SVG images are drawn by another kind of node.
    Stored {
        key: String,
        svg: bool,
    },
    Skipped(Skip),
}

impl Pic {
    /// The name the image is stored under.
    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Stored { key, .. } => Some(key),
            Self::Skipped(_) => None,
        }
    }
}

/// An image that still has to be sent to Winc.
pub struct Upload {
    pub key: String,
    pub mime: &'static str,
    pub data: String,
}

/// The images of a chat that Winc holds or is about to hold.
#[derive(Default)]
pub struct Pictures {
    /// The stored images with their sizes, the oldest first.
    live: Vec<(String, usize)>,
    total: usize,
    unsent: Vec<Upload>,
    /// The names of sent images that Winc has to drop.
    freed: Vec<String>,
}

/// The media type that Winc stores for `mime`, `None` for a type it cannot draw.
pub fn kind(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or_default().trim();
    Some(match base.to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/svg+xml" => "image/svg+xml",
        _ => return None,
    })
}

fn name_of(mime: &str, data: &str) -> String {
    let mut hasher = DefaultHasher::new();
    mime.hash(&mut hasher);
    data.hash(&mut hasher);
    format!("p{:016x}", hasher.finish())
}

impl Pictures {
    /// Whether no image is kept.
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// Whether the image `key` is stored.
    pub fn is_live(&self, key: &str) -> bool {
        self.live.iter().any(|(known, _)| known == key)
    }

    /// Stores an image of `bytes` bytes after decoding, given as base64 `data`. The same image
    /// is stored once. The oldest images are dropped to make room, so a chat never holds more
    /// than the budget.
    pub fn admit(&mut self, mime: &str, data: String, bytes: usize) -> Pic {
        let Some(mime) = kind(mime) else {
            return Pic::Skipped(Skip::Unsupported);
        };
        let svg = mime == "image/svg+xml";
        let limit = if svg { MAX_SVG_BYTES } else { MAX_BYTES };
        if bytes > limit || data.is_empty() {
            return Pic::Skipped(Skip::TooLarge);
        }
        let data = if data.bytes().any(|b| b.is_ascii_whitespace()) {
            data.split_ascii_whitespace().collect()
        } else {
            data
        };
        let key = name_of(mime, &data);
        if !self.is_live(&key) {
            self.make_room(bytes);
            self.freed.retain(|freed| *freed != key);
            self.total += bytes;
            self.live.push((key.clone(), bytes));
            self.unsent.push(Upload {
                key: key.clone(),
                mime,
                data,
            });
        }
        Pic::Stored { key, svg }
    }

    fn make_room(&mut self, bytes: usize) {
        while self.total + bytes > BUDGET && !self.live.is_empty() {
            let (key, size) = self.live.remove(0);
            self.total -= size;
            self.forget(key);
        }
    }

    fn forget(&mut self, key: String) {
        match self.unsent.iter().position(|upload| upload.key == key) {
            Some(at) => {
                self.unsent.remove(at);
            }
            None => self.freed.push(key),
        }
    }

    /// Drops the images for which `used` is false.
    pub fn retain(&mut self, used: impl Fn(&str) -> bool) {
        let live = std::mem::take(&mut self.live);
        for (key, size) in live {
            if used(&key) {
                self.live.push((key, size));
            } else {
                self.total -= size;
                self.forget(key);
            }
        }
    }

    /// The images that Winc does not have yet.
    pub fn take_unsent(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.unsent)
    }

    /// The names of the images that Winc should drop.
    pub fn take_freed(&mut self) -> Vec<String> {
        std::mem::take(&mut self.freed)
    }
}
