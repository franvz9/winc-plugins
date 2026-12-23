//! Requests that move document bytes through leased files: opening, saving, reverting.

use crate::error::{Fault, Reply, RpcError};
use crate::host::Cancel;
use crate::lease::{Content, Lease, Location, Output, io_fault};
use crate::value::number;
use crate::view::ViewKey;
use serde_json::{Value, json};
use std::io;
use std::path::Path;

fn text(value: &Value) -> Result<String, RpcError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Fault::Invalid.into())
}

/// `winc/viewLayout` for an input of kind `file`.
#[derive(Clone, Debug)]
pub struct FileMount {
    pub key: ViewKey,
    pub page: String,
    pub tab: u64,
    /// The node id.
    pub id: String,
    pub source: Location,
    pub content: Content,
}

impl FileMount {
    pub fn parse(params: &Value) -> Result<Self, RpcError> {
        let input = &params["input"];
        if input["kind"] != "file" {
            return Err(Fault::Invalid.into());
        }
        Ok(Self {
            key: ViewKey::parse(params)?,
            page: text(&params["page"])?,
            tab: number(&params["tab"])?,
            id: text(&params["id"])?,
            source: Location::parse(input)?,
            content: Content::parse(&input["content"])?,
        })
    }
}

/// `winc/revert`: the saved bytes replace the view.
#[derive(Clone, Debug)]
pub struct Revert {
    pub key: ViewKey,
    pub page: String,
    pub tab: u64,
    pub version: u64,
    pub content: Content,
    /// The document location, when the request names one.
    pub location: Option<Location>,
}

impl Revert {
    pub fn parse(params: &Value) -> Result<Self, RpcError> {
        let named = params.get("path").is_some() || params.get("remote").is_some();
        Ok(Self {
            key: ViewKey::parse(params)?,
            page: text(&params["page"])?,
            tab: number(&params["tab"])?,
            version: number(&params["version"])?,
            content: Content::parse(&params["content"])?,
            location: named.then(|| Location::parse(params)).transpose()?,
        })
    }
}

/// `winc/save`: the output goes to a staging file and Winc publishes it.
#[derive(Clone, Debug)]
pub struct SaveRequest {
    pub key: ViewKey,
    pub page: String,
    pub tab: u64,
    pub version: u64,
    pub destination: Location,
    pub save_token: String,
    pub output: Lease,
    /// The output limit, at most the plugin's file limit.
    pub max_bytes: u64,
}

impl SaveRequest {
    pub fn parse(params: &Value, file_limit: u64) -> Result<Self, RpcError> {
        let save_token = text(&params["saveToken"])?;
        let output = &params["output"];
        let max_bytes = number(&output["maxBytes"])?;
        if save_token.is_empty() || max_bytes == 0 {
            return Err(Fault::Invalid.into());
        }
        Ok(Self {
            key: ViewKey::parse(params)?,
            page: text(&params["page"])?,
            tab: number(&params["tab"])?,
            version: number(&params["version"])?,
            destination: Location::parse(params)?,
            save_token,
            output: Lease::parse(output)?,
            max_bytes: max_bytes.min(file_limit),
        })
    }

    /// Runs `fill` on the staging file and builds the reply. The file may not be one of
    /// `protected`. `fill` fails with the limit error once it writes past [`Self::max_bytes`].
    pub fn write(
        &self,
        protected: &[&Path],
        cancel: &Cancel,
        fill: impl FnOnce(&mut Output) -> io::Result<()>,
    ) -> Reply {
        let mut output = self
            .output
            .open_output(protected, self.max_bytes, cancel, false)?;
        fill(&mut output).map_err(|e| io_fault(&e))?;
        let bytes = output.finish()?;
        Ok(json!({"version":self.version,"token":self.output.token,"bytes":bytes}))
    }
}

/// `winc/saveFinished`: whether Winc published the staged version.
#[derive(Clone, Debug)]
pub struct SaveFinished {
    pub page: String,
    pub tab: u64,
    pub version: u64,
    pub token: u64,
    pub saved: bool,
}

impl SaveFinished {
    pub fn parse(params: &Value) -> Result<Self, RpcError> {
        Ok(Self {
            page: text(&params["page"])?,
            tab: number(&params["tab"])?,
            version: number(&params["version"])?,
            token: number(&params["token"])?,
            saved: params["saved"].as_bool().ok_or(Fault::Invalid)?,
        })
    }

    /// Whether this confirms the save of `version` staged under `token`.
    pub fn confirms(&self, token: u64, version: u64) -> bool {
        self.token == token && self.version == version
    }
}
