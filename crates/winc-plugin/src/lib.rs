//! Shared plumbing of the Winc code plugins written in Rust: JSON-RPC over
//! `Content-Length` framed pipes, the plugin protocol's error codes, locale
//! messages, and the document view requests of the plugins that draw documents.

mod error;
mod host;
mod lease;
mod messages;
mod serve;
mod stage;
mod value;
mod view;
pub mod wire;

pub use error::{Fault, Reply, RpcError};
pub use host::{Cancel, Host, Id, Incoming, Init, MAX_SAFE_INTEGER, Request};
pub use lease::{Content, Lease, Location, Output, io_fault};
pub use messages::Messages;
pub use serve::{Call, Handler, Lane, Plan, serve};
pub use stage::{FileMount, Revert, SaveFinished, SaveRequest};
pub use value::{has, number};
pub use view::{ReleaseView, TileFormat, TileRequest, Tiles, ViewCaps, ViewKey};
