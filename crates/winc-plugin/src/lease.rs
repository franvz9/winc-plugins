//! Staging files that Winc leases to the plugin, and the locations of documents.

use crate::error::{Fault, RpcError};
use crate::host::Cancel;
use crate::value::number;
use serde_json::{Value, json};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// A file of Winc's with a token: `{token, path, remote}`. Winc creates the file, the
/// plugin only reads its contents or fills it once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub token: u64,
    pub path: PathBuf,
}

/// An input lease with its size: `{token, path, remote, bytes}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub lease: Lease,
    pub bytes: u64,
}

/// Where a document lives: a local file or a file on a remote host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    Local(PathBuf),
    Remote { host: String, path: String },
}

fn target() -> RpcError {
    Fault::Target.into()
}

fn has_parent(path: &Path) -> bool {
    path.components().any(|c| c == Component::ParentDir)
}

#[cfg(unix)]
fn identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(_: &Metadata) -> Option<(u64, u64)> {
    None
}

fn single_link(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        true
    }
}

fn reparse_point(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

impl Lease {
    pub fn parse(value: &Value) -> Result<Self, RpcError> {
        let token = number(&value["token"])?;
        let path = PathBuf::from(value["path"].as_str().ok_or(Fault::Invalid)?);
        if !path.is_absolute() || value.get("remote") != Some(&Value::Null) {
            return Err(Fault::Invalid.into());
        }
        Ok(Self { token, path })
    }

    /// Reads the whole file, which must be an unlinked regular file of exactly `len` bytes.
    pub fn read(&self, len: u64, cancel: &Cancel) -> Result<Vec<u8>, RpcError> {
        if has_parent(&self.path) {
            return Err(target());
        }
        let before = fs::symlink_metadata(&self.path).map_err(|_| target())?;
        if !before.is_file()
            || before.len() != len
            || !single_link(&before)
            || reparse_point(&before)
        {
            return Err(target());
        }
        let mut file = File::open(&self.path).map_err(|_| target())?;
        let open = file.metadata().map_err(|_| target())?;
        if open.len() != len || identity(&open) != identity(&before) {
            return Err(target());
        }
        let len = len as usize;
        let mut data = vec![0; len];
        let mut done = 0;
        while done < len {
            cancel.check()?;
            let end = len.min(done + (1 << 20));
            file.read_exact(&mut data[done..end])
                .map_err(|_| RpcError::from(Fault::Failed))?;
            done = end;
        }
        let after = fs::symlink_metadata(&self.path).map_err(|_| target())?;
        if file.metadata().map_err(|_| target())?.len() as usize != len
            || identity(&after) != identity(&before)
        {
            return Err(target());
        }
        Ok(data)
    }

    /// Opens the empty staging file for writing at most `limit` bytes. The file may not be
    /// another path in `protected` (open documents and pending save destinations), directly
    /// or through links. With `private`, it must lie in a directory below the temporary
    /// directory that only the current user can use.
    pub fn open_output(
        &self,
        protected: &[&Path],
        limit: u64,
        cancel: &Cancel,
        private: bool,
    ) -> Result<Output, RpcError> {
        let real = self.path.canonicalize().map_err(|_| target())?;
        if private {
            let temp = std::env::temp_dir().canonicalize().map_err(|_| target())?;
            let in_temp = |dir: &Path| real.starts_with(dir) && real.parent() != Some(dir);
            let allowed = in_temp(&temp);
            #[cfg(unix)]
            let allowed = allowed
                || Path::new("/tmp")
                    .canonicalize()
                    .is_ok_and(|dir| in_temp(&dir));
            if !allowed {
                return Err(target());
            }
        }
        if self.path.is_symlink() || has_parent(&self.path) {
            return Err(target());
        }
        let before = real.symlink_metadata().map_err(|_| target())?;
        if !before.is_file() || before.len() != 0 || reparse_point(&before) {
            return Err(target());
        }
        for source in protected {
            if *source == self.path || *source == real {
                return Err(target());
            }
            #[cfg(not(unix))]
            if source.canonicalize().as_ref().ok() == Some(&real) {
                return Err(target());
            }
            #[cfg(unix)]
            if source
                .metadata()
                .is_ok_and(|m| identity(&m) == identity(&before))
            {
                return Err(target());
            }
        }
        let file = OpenOptions::new()
            .write(true)
            .open(&real)
            .map_err(|_| target())?;
        let after = file.metadata().map_err(|_| target())?;
        if !after.is_file()
            || after.len() != 0
            || !single_link(&after)
            || identity(&before) != identity(&after)
        {
            return Err(target());
        }
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::MetadataExt;
            let directory = real
                .parent()
                .ok_or_else(target)?
                .metadata()
                .map_err(|_| target())?;
            if directory.mode() & 0o077 != 0 || directory.uid() != after.uid() {
                return Err(target());
            }
        }
        Ok(Output {
            file,
            real,
            before,
            limit,
            written: 0,
            cancel: cancel.clone(),
        })
    }

    /// Fills the staging file with `bytes` and returns their count.
    pub fn write_all(
        &self,
        bytes: &[u8],
        protected: &[&Path],
        private: bool,
        cancel: &Cancel,
    ) -> Result<u64, RpcError> {
        let mut output = self.open_output(protected, u64::MAX, cancel, private)?;
        output.write_all(bytes).map_err(|e| io_fault(&e))?;
        output.finish()
    }
}

impl Content {
    pub fn parse(value: &Value) -> Result<Self, RpcError> {
        Ok(Self {
            lease: Lease::parse(value)?,
            bytes: number(&value["bytes"])?,
        })
    }

    /// Reads the content unless it exceeds `max` bytes.
    pub fn read(&self, max: u64, cancel: &Cancel) -> Result<Vec<u8>, RpcError> {
        if self.bytes > max {
            return Err(Fault::Limit.into());
        }
        self.lease.read(self.bytes, cancel)
    }
}

#[derive(Debug)]
struct Stop(Fault);

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for Stop {}

/// The reply error for a failed write: the limit and cancellation of an [`Output`] keep
/// their codes, anything else is [`Fault::Failed`].
pub fn io_fault(error: &io::Error) -> RpcError {
    let fault = error
        .get_ref()
        .and_then(|e| e.downcast_ref::<Stop>())
        .map_or(Fault::Failed, |stop| stop.0);
    fault.into()
}

/// A staging file being filled. Writing past the limit or after cancellation fails.
pub struct Output {
    file: File,
    real: PathBuf,
    before: Metadata,
    limit: u64,
    written: u64,
    cancel: Cancel,
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other(Stop(Fault::Cancelled)));
        }
        if self.written + data.len() as u64 > self.limit {
            return Err(io::Error::other(Stop(Fault::Limit)));
        }
        let count = self.file.write(data)?;
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Output {
    /// Checks that the file still holds exactly what was written and returns its size.
    pub fn finish(mut self) -> Result<u64, RpcError> {
        self.file.flush().map_err(|e| io_fault(&e))?;
        let now = self.file.metadata().map_err(|_| target())?;
        let path = self.real.symlink_metadata().map_err(|_| target())?;
        if now.len() != self.written || identity(&path) != identity(&self.before) {
            return Err(target());
        }
        Ok(self.written)
    }
}

impl Location {
    /// Reads `path` and `remote` of a message. Exactly one is set.
    pub fn parse(value: &Value) -> Result<Self, RpcError> {
        let invalid = || RpcError::from(Fault::Invalid);
        match (&value["path"], &value["remote"]) {
            (Value::String(path), Value::Null) => {
                let path = PathBuf::from(path);
                if !path.is_absolute() || path.to_string_lossy().contains('\0') || has_parent(&path)
                {
                    return Err(invalid());
                }
                Ok(Self::Local(path))
            }
            (Value::Null, Value::Object(remote)) => {
                let host = remote
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let path = remote
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if host.is_empty()
                    || host.contains('\0')
                    || !path.starts_with('/')
                    || path.contains('\0')
                    || path.split('/').any(|s| s == "..")
                {
                    return Err(invalid());
                }
                Ok(Self::Remote {
                    host: host.to_owned(),
                    path: path.to_owned(),
                })
            }
            _ => Err(invalid()),
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Local(path) => json!({"path":path,"remote":null}),
            Self::Remote { host, path } => json!({"path":null,"remote":{"host":host,"path":path}}),
        }
    }

    /// The local path, if the document is local.
    pub fn local(&self) -> Option<&Path> {
        match self {
            Self::Local(path) => Some(path),
            Self::Remote { .. } => None,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;

    fn folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("winc-plugin-{name}-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&folder).unwrap();
        folder
    }

    #[test]
    fn a_staging_file_cannot_replace_a_protected_document() {
        let folder = folder("protected");
        let source = folder.join("other.typ");
        File::create_new(&source).unwrap();
        let lease = Lease {
            token: 1,
            path: source.clone(),
        };
        let documents = [folder.join("report.typ"), source.clone()];
        let protected: Vec<&Path> = documents.iter().map(PathBuf::as_path).collect();
        let result = lease.write_all(&[255; 4], &protected, true, &Cancel::default());
        let length = source.metadata().unwrap().len();
        fs::remove_file(source).unwrap();
        fs::remove_dir(folder).unwrap();
        assert!(result.is_err());
        assert_eq!(length, 0);
    }

    #[test]
    fn an_output_stops_at_its_limit_and_leaves_no_partial_claim() {
        let folder = folder("limit");
        let stage = folder.join("stage");
        File::create_new(&stage).unwrap();
        let lease = Lease {
            token: 2,
            path: stage.clone(),
        };
        let mut output = lease
            .open_output(&[], 4, &Cancel::default(), false)
            .unwrap();
        output.write_all(b"abcd").unwrap();
        let error = output.write_all(b"e").unwrap_err();
        assert_eq!(io_fault(&error).code(), Fault::Limit.code());
        assert_eq!(output.finish().unwrap(), 4);
        let reused = lease.open_output(&[], 4, &Cancel::default(), false);
        fs::remove_file(stage).unwrap();
        fs::remove_dir(folder).unwrap();
        assert!(reused.is_err());
    }
}
