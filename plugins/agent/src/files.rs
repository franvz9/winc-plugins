//! The file requests of the agent: reading text, including the unsaved text of open documents,
//! and writing text through the editor buffers.

use std::path::Path;

use serde_json::{Value, json};
use winc_plugin::Cancel;

use crate::acp::{AcpError, INTERNAL, INVALID_PARAMS, NOT_FOUND};
use crate::state::{Ctx, Workspace};
use crate::winc;

fn checked_path(ctx: &Ctx, params: &Value) -> Result<(Workspace, String), AcpError> {
    let path = params["path"].as_str().unwrap_or_default();
    let workspace = ctx.lock().workspace.clone();
    if let Some(workspace) = workspace.filter(|root| root.contains(path)) {
        Ok((workspace, path.to_owned()))
    } else {
        Err(AcpError::new(
            INVALID_PARAMS,
            format!("{path} is not an absolute path inside the workspace folder."),
        ))
    }
}

pub fn session_matches(ctx: &Ctx, params: &Value) -> bool {
    ctx.lock()
        .session
        .as_deref()
        .is_some_and(|session| params["sessionId"] == session)
}

fn lines(text: &str, line: Option<u64>, limit: Option<u64>) -> String {
    if line.is_none() && limit.is_none() {
        return text.to_owned();
    }
    let start = line.unwrap_or(1).saturating_sub(1) as usize;
    let count = limit.map_or(usize::MAX, |n| n as usize);
    text.split_inclusive('\n').skip(start).take(count).collect()
}

/// `fs/read_text_file`.
pub fn read(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    if !session_matches(ctx, params) {
        return Err(AcpError::new(INVALID_PARAMS, "Unknown session."));
    }
    let (workspace, path) = checked_path(ctx, params)?;
    if workspace.host.is_none() && !Path::new(&path).exists() {
        return Err(AcpError::new(NOT_FOUND, format!("{path} does not exist.")));
    }
    let text = match winc::read_file(&ctx.host, &Cancel::default(), &workspace, (&path, true)) {
        Ok(Some(text)) => text,
        Ok(None) => {
            return Err(AcpError::new(
                INTERNAL,
                format!("Cannot read {path}: The file is not a text file."),
            ));
        }
        Err(error) => {
            return Err(AcpError::new(
                INTERNAL,
                format!("Cannot read {path}: {}", error.message),
            ));
        }
    };
    Ok(json!({"content": lines(&text, params["line"].as_u64(), params["limit"].as_u64())}))
}

/// `fs/write_text_file`. Winc applies the text to the editor buffer and saves it.
pub fn write(ctx: &Ctx, params: &Value) -> Result<Value, AcpError> {
    if !session_matches(ctx, params) {
        return Err(AcpError::new(INVALID_PARAMS, "Unknown session."));
    }
    let (workspace, path) = checked_path(ctx, params)?;
    let Some(content) = params["content"].as_str() else {
        return Err(AcpError::new(INVALID_PARAMS, "content must be a string."));
    };
    winc::write_file(&ctx.host, &Cancel::default(), &workspace, &path, content)
        .map(|()| json!({}))
        .map_err(|error| {
            AcpError::new(INTERNAL, format!("Cannot write {path}: {}", error.message))
        })?;
    crate::review::note_written(ctx, &workspace, &path, content);
    if workspace.host.is_some() {
        crate::review::record_remote_write(ctx, &workspace, &path, content);
    }
    Ok(json!({}))
}
