//! Document view requests shared by the plugins that draw documents.

use crate::error::{Fault, Reply, RpcError};
use crate::host::{Cancel, Init};
use crate::lease::Lease;
use crate::value::{has, number};
use crate::wire;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

/// A view and the snapshot of it a request refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewKey {
    pub view: u64,
    pub snapshot: u64,
}

impl ViewKey {
    pub fn parse(params: &Value) -> Result<Self, RpcError> {
        Ok(Self {
            view: number(&params["view"])?,
            snapshot: number(&params["snapshot"])?,
        })
    }
}

/// `winc/releaseView`: one snapshot of a view, or the whole view when none is named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseView {
    pub view: u64,
    pub snapshot: Option<u64>,
}

impl ReleaseView {
    pub fn parse(params: &Value) -> Result<Self, RpcError> {
        Ok(Self {
            view: number(&params["view"])?,
            snapshot: params.get("snapshot").map(number).transpose()?,
        })
    }

    /// Whether the release applies to a view whose live snapshot is `snapshot`.
    pub fn covers(&self, snapshot: u64) -> bool {
        self.snapshot.is_none_or(|s| s == snapshot)
    }
}

/// The document view capabilities both sides support.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewCaps {
    pub formats: Vec<String>,
    pub features: Vec<String>,
    pub limits: Value,
}

impl ViewCaps {
    /// Intersects the capabilities of Winc with the formats and features the plugin supports.
    /// `None` when Winc does not speak document view version 1, shares no format, or does
    /// not offer `placement`.
    pub fn negotiate(
        init: &Init,
        formats: &[&str],
        features: &[&str],
        placement: Option<&str>,
    ) -> Option<Self> {
        let view = &init.capabilities()["documentView"];
        let kept = |wanted: &[&str], offered: &Value| -> Vec<String> {
            wanted
                .iter()
                .filter(|name| has(offered, name))
                .map(|name| (*name).to_owned())
                .collect()
        };
        let formats = kept(formats, &view["formats"]);
        let placed = placement
            .is_none_or(|p| view.get("placements").is_none() || has(&view["placements"], p));
        (init.protocol() == Some(1) && view["version"] == 1 && !formats.is_empty() && placed).then(
            || Self {
                formats,
                features: kept(features, &view["features"]),
                limits: view["limits"].clone(),
            },
        )
    }

    pub fn has_format(&self, name: &str) -> bool {
        self.formats.iter().any(|f| f == name)
    }

    pub fn has_feature(&self, name: &str) -> bool {
        self.features.iter().any(|f| f == name)
    }

    /// The advertised limit `name`, at most `ceiling`. Without an advertised value, `ceiling`.
    pub fn limit(&self, name: &str, ceiling: u64) -> u64 {
        self.limits[name].as_u64().unwrap_or(ceiling).min(ceiling)
    }

    pub fn to_value(&self) -> Value {
        json!({"formats":self.formats,"features":self.features,"limits":self.limits})
    }

    pub fn from_value(value: &Value) -> Self {
        let names = |list: &Value| {
            let items = list.as_array().map(Vec::as_slice).unwrap_or_default();
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        Self {
            formats: names(&value["formats"]),
            features: names(&value["features"]),
            limits: value["limits"].clone(),
        }
    }
}

/// How a raster tile is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileFormat {
    /// Written to a leased file.
    RgbaFile,
    /// Returned in the reply as base64.
    RgbaBase64,
}

/// A checked `winc/viewTile` request for pixels.
#[derive(Clone, Debug)]
pub struct TileRequest {
    pub index: u64,
    /// Size of the whole page in pixels.
    pub size: [u32; 2],
    /// `[x, y, width, height]` of the tile in pixels.
    pub rect: [u32; 4],
    pub scale: f64,
    pub format: TileFormat,
    /// The staging file of [`TileFormat::RgbaFile`].
    pub target: Option<Lease>,
}

impl TileRequest {
    /// Checks the request against the negotiated formats and limits.
    pub fn parse(params: &Value, caps: &ViewCaps) -> Result<Self, RpcError> {
        let invalid = || RpcError::from(Fault::Invalid);
        let index = number(&params["index"])?;
        let format = match params["format"].as_str() {
            Some("rgbaFile") if caps.has_format("rgbaFile") => TileFormat::RgbaFile,
            Some("rgbaBase64") if caps.has_format("rgbaBase64") => TileFormat::RgbaBase64,
            _ => return Err(invalid()),
        };
        let scale = params["scale"]
            .as_f64()
            .filter(|v| *v > 0.0)
            .ok_or_else(invalid)?;
        if params["devicePixelRatio"].as_f64().is_none_or(|v| v <= 0.0) {
            return Err(invalid());
        }
        let size: [u32; 2] =
            serde_json::from_value(params["size"].clone()).map_err(|_| invalid())?;
        let rect: [u32; 4] =
            serde_json::from_value(params["rect"].clone()).map_err(|_| invalid())?;
        let [x, y, w, h] = rect;
        let side = match format {
            TileFormat::RgbaFile => caps.limit("tileSide", 512),
            TileFormat::RgbaBase64 => caps.limit("inlineTileSide", 256),
        };
        if u64::from(size[0].max(size[1])) > caps.limit("pixelSide", 131072)
            || u64::from(w.max(h)) > side
        {
            return Err(Fault::Limit.into());
        }
        if w == 0
            || h == 0
            || x.checked_add(w).is_none_or(|v| v > size[0])
            || y.checked_add(h).is_none_or(|v| v > size[1])
        {
            return Err(invalid());
        }
        let target = match format {
            TileFormat::RgbaFile => Some(Lease::parse(&params["target"])?),
            TileFormat::RgbaBase64 => None,
        };
        Ok(Self {
            index,
            size,
            rect,
            scale,
            format,
            target,
        })
    }
}

/// Delivers tile pixels. A lease token is accepted once.
#[derive(Default)]
pub struct Tiles {
    tokens: Mutex<HashSet<u64>>,
}

impl Tiles {
    /// Answers `request` with `rgba`, which holds `width * height * 4` bytes. `protected`
    /// lists the files of open documents, which a tile may never overwrite.
    pub fn deliver(
        &self,
        request: &TileRequest,
        rgba: &[u8],
        protected: &[&Path],
        cancel: &Cancel,
    ) -> Reply {
        let [_, _, w, h] = request.rect;
        let target = match (&request.target, request.format) {
            (Some(target), TileFormat::RgbaFile) => {
                let mut tokens = self.tokens.lock().unwrap();
                if tokens.len() >= 1_000_000 || !tokens.insert(target.token) {
                    return Err(Fault::Invalid.into());
                }
                Some(target)
            }
            _ => None,
        };
        if rgba.len() != w as usize * h as usize * 4 {
            return Err(Fault::Failed.into());
        }
        match target {
            Some(target) => {
                let bytes = target.write_all(rgba, protected, true, cancel)?;
                Ok(json!({"token":target.token,"bytes":bytes}))
            }
            None => Ok(json!({"data":wire::encode(rgba)})),
        }
    }
}
