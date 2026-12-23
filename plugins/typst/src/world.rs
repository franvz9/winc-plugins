use crate::fonts::{CATALOGUE, Fonts};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use typst::diag::{FileError, FileResult, PackageError};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, World};
use typst_kit::datetime::Time;
use typst_kit::files::{FileLoader, FileStore};
use typst_kit::packages::FsPackages;

pub const FILE_LIMIT: usize = 16 << 20;
pub type ReadFile = fn(&Path) -> FileResult<Vec<u8>>;

pub struct Project {
    source: Source,
    files: FileStore<Loader>,
    time: Time,
    fonts: Fonts,
}

struct Loader {
    base: Option<PathBuf>,
    read: ReadFile,
    budget: Mutex<(usize, usize)>,
}

impl Project {
    pub fn new(path: Option<&Path>, text: String, read: ReadFile) -> FileResult<Self> {
        let name = match path {
            Some(p) => p
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(FileError::AccessDenied)?,
            None => "untitled.typ",
        };
        let virtual_path = VirtualPath::new(name).map_err(|_| FileError::AccessDenied)?;
        let id = RootedPath::new(VirtualRoot::Project, virtual_path).intern();
        let loader = Loader {
            base: path.and_then(Path::parent).map(Path::to_owned),
            read,
            budget: Mutex::new((128, 32 << 20)),
        };
        Ok(Self {
            source: Source::new(id, text),
            files: FileStore::new(loader),
            time: Time::system(),
            fonts: Fonts::default(),
        })
    }

    pub fn path(&self, id: FileId) -> Option<PathBuf> {
        if id.root() != &VirtualRoot::Project {
            return None;
        }
        id.vpath().realize(self.files.loader().base.as_ref()?).ok()
    }
}

pub fn local(path: &Path) -> FileResult<Vec<u8>> {
    let io = |err| FileError::from_io(err, path);
    let meta = path.metadata().map_err(io)?;
    if !meta.is_file() || meta.len() > FILE_LIMIT as u64 {
        return Err(FileError::AccessDenied);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io)?
        .take(FILE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > FILE_LIMIT {
        return Err(FileError::AccessDenied);
    }
    Ok(bytes)
}

fn package(id: FileId) -> FileResult<Vec<u8>> {
    let VirtualRoot::Package(spec) = id.root() else {
        return Err(FileError::AccessDenied);
    };
    for packages in [FsPackages::system_data(), FsPackages::system_cache()]
        .into_iter()
        .flatten()
    {
        if let Some(root) = packages.obtain(spec) {
            let checked = |p: &Path| p.canonicalize().map_err(|err| FileError::from_io(err, p));
            let dir = checked(root.path())?;
            let path = checked(&root.resolve(id.vpath())?)?;
            if !dir.starts_with(checked(packages.path())?) || !path.starts_with(dir) {
                return Err(FileError::AccessDenied);
            }
            return local(&path);
        }
    }
    Err(FileError::Package(PackageError::NotFound(spec.clone())))
}

impl FileLoader for Loader {
    fn load(&self, id: FileId) -> FileResult<Bytes> {
        let mut budget = self.budget.lock().unwrap();
        budget.0 = budget.0.checked_sub(1).ok_or(FileError::AccessDenied)?;
        let bytes = match id.root() {
            VirtualRoot::Package(_) => package(id)?,
            VirtualRoot::Project => {
                let base = self.base.as_ref().ok_or(FileError::AccessDenied)?;
                let path = id.vpath().realize(base)?;
                if !path.starts_with(base) || path.to_str().is_none() {
                    return Err(FileError::AccessDenied);
                }
                (self.read)(&path)?
            }
        };
        budget.1 = budget
            .1
            .checked_sub(bytes.len())
            .ok_or(FileError::AccessDenied)?;
        Ok(Bytes::new(bytes))
    }
}

impl World for Project {
    fn library(&self) -> &LazyHash<Library> {
        &CATALOGUE.library
    }
    fn book(&self) -> &LazyHash<FontBook> {
        &CATALOGUE.book
    }
    fn main(&self) -> FileId {
        self.source.id()
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main() {
            Ok(self.source.clone())
        } else {
            self.files.source(id)
        }
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        if id == self.main() {
            Ok(Bytes::new(self.source.text().as_bytes().to_vec()))
        } else {
            self.files.file(id)
        }
    }
    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.get(index)
    }
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.time.today(offset)
    }
}

impl typst_ide::IdeWorld for Project {
    fn upcast(&self) -> &dyn World {
        self
    }
}
