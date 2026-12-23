//! Find an embeddable face and give PDFium only the requested Unicode mappings.

use crate::model::{Failure, Res, bound};
use memmap2::Mmap;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// A font file and the offset of one face in it.
pub type Face = (PathBuf, usize);

pub fn families() -> [&'static str; 3] {
    if cfg!(target_os = "macos") {
        ["PingFang SC", "Hiragino Sans GB", "Songti SC"]
    } else if cfg!(windows) {
        ["Microsoft YaHei", "SimSun", "DengXian"]
    } else {
        [
            "Noto Sans CJK SC",
            "Source Han Sans SC",
            "WenQuanYi Micro Hei",
        ]
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn locations() -> Vec<PathBuf> {
    let mut found = Vec::new();
    if cfg!(target_os = "macos") {
        found.push(PathBuf::from("/System/Library/Fonts"));
        found.push(PathBuf::from("/Library/Fonts"));
        found.extend(home().map(|h| h.join("Library/Fonts")));
        found.extend(asset_data(""));
    } else if cfg!(windows) {
        found.extend(std::env::var_os("WINDIR").map(|w| PathBuf::from(w).join("Fonts")));
        found.extend(
            std::env::var_os("LOCALAPPDATA")
                .map(|l| PathBuf::from(l).join("Microsoft/Windows/Fonts")),
        );
    } else {
        let home = home();
        found.extend(home.as_ref().map(|h| h.join(".fonts")));
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.map(|h| h.join(".local/share")));
        found.extend(data.map(|d| d.join("fonts")));
        let roots =
            std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        found.extend(
            roots
                .split(':')
                .map(Path::new)
                .filter(|r| r.is_absolute())
                .map(|r| r.join("fonts")),
        );
    }
    found
}

/// The `AssetData` folders of downloaded font collections, with `file` appended.
fn asset_data(file: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let entries = |dir: &Path| -> Vec<PathBuf> {
        let mut names: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        names.sort();
        names
    };
    for set in entries(Path::new("/System/Library/AssetsV2")) {
        if !set
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("Font"))
        {
            continue;
        }
        for version in entries(&set) {
            let data = version.join("AssetData");
            if data.is_dir() {
                found.push(if file.is_empty() {
                    data
                } else {
                    data.join(file)
                });
            }
        }
    }
    found
}

/// Every file below `root`, folders in name order.
fn walk(root: PathBuf) -> impl Iterator<Item = PathBuf> {
    let mut pending = vec![root];
    let mut files: Vec<PathBuf> = Vec::new();
    std::iter::from_fn(move || {
        loop {
            if let Some(path) = files.pop() {
                return Some(path);
            }
            let dir = pending.pop()?;
            let mut entries: Vec<_> = fs::read_dir(&dir).into_iter().flatten().flatten().collect();
            entries.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
            for entry in entries {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                    _ => files.push(entry.path()),
                }
            }
        }
    })
}

fn candidates() -> impl Iterator<Item = PathBuf> {
    let mut first = Vec::new();
    if cfg!(target_os = "macos") {
        first.push(PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"));
        first.push(PathBuf::from(
            "/System/Library/Fonts/Supplemental/Songti.ttc",
        ));
        first.extend(asset_data("PingFang.ttc"));
    }
    first
        .into_iter()
        .chain(locations().into_iter().flat_map(walk).filter(|path| {
            path.extension().is_some_and(|e| {
                matches!(
                    e.to_string_lossy().to_lowercase().as_str(),
                    "ttc" | "otc" | "ttf" | "otf"
                )
            })
        }))
}

fn short(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn long(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn mapped(path: &Path) -> Option<Mmap> {
    let file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 || size > 256 << 20 {
        return None;
    }
    // SAFETY: the mapping is read only and the font files are not modified while it is in use.
    unsafe { Mmap::map(&file) }.ok()
}

type Tag = [u8; 4];

/// The table directory in order of first appearance. A repeated tag keeps its last record.
struct Tables(Vec<(Tag, (usize, usize, u32))>);

impl Tables {
    fn read(data: &[u8], offset: usize) -> Option<Self> {
        let count = short(data, offset.checked_add(4)?)? as usize;
        if count > 256 {
            return None;
        }
        let mut tables: Vec<(Tag, (usize, usize, u32))> = Vec::new();
        for i in 0..count {
            let at = offset + 12 + 16 * i;
            let tag: Tag = data.get(at..at + 4)?.try_into().ok()?;
            let checksum = long(data, at + 4)?;
            let start = long(data, at + 8)? as usize;
            let length = long(data, at + 12)? as usize;
            match tables.iter_mut().find(|(t, _)| *t == tag) {
                Some(entry) => entry.1 = (start, length, checksum),
                None => tables.push((tag, (start, length, checksum))),
            }
        }
        Some(Self(tables))
    }

    fn start(&self, tag: &Tag) -> Option<usize> {
        self.0.iter().find(|(t, _)| t == tag).map(|(_, v)| v.0)
    }
}

/// The family names of the name table (family and typographic family).
fn names(data: &[u8], start: usize) -> Option<Vec<String>> {
    let strings = start + short(data, start + 4)? as usize;
    let mut found = Vec::new();
    for i in 0..short(data, start + 2)? as usize {
        let at = start + 6 + i * 12;
        let field = |n: usize| short(data, at + 2 * n);
        let (platform, kind, size, pos) =
            (field(0)?, field(3)?, field(4)? as usize, field(5)? as usize);
        if matches!(platform, 0 | 3) && matches!(kind, 1 | 16) {
            let from = (strings + pos).min(data.len());
            let to = (strings + pos + size).min(data.len());
            let units = data[from..to]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_be_bytes(*b));
            found.push(char::decode_utf16(units).filter_map(Result::ok).collect());
        }
    }
    Some(found)
}

/// Calls `found(family, weight distance, face offset)` for each usable face. `None` when the
/// file is malformed, possibly after some faces were reported.
fn faces(data: &[u8], mut found: impl FnMut(String, u16, usize)) -> Option<()> {
    let collection = data.get(..4) == Some(b"ttcf");
    let count = if collection {
        long(data, 8)? as usize
    } else {
        1
    };
    for i in 0..count.min(256) {
        let offset = if collection {
            long(data, 12 + i * 4)? as usize
        } else {
            0
        };
        let tables = Tables::read(data, offset)?;
        let os2 = tables.start(b"OS/2")?;
        if short(data, os2 + 8)? & 0x302 != 0 {
            continue;
        }
        let weight = short(data, os2 + 4)?.abs_diff(400);
        for family in names(data, tables.start(b"name")?)? {
            found(family, weight, offset);
        }
    }
    Some(())
}

/// The preferred installed faces in order of preference.
fn installed() -> &'static [Face] {
    static FACES: OnceLock<Vec<Face>> = OnceLock::new();
    FACES.get_or_init(|| {
        let order = families();
        let mut choices: HashMap<String, (u16, PathBuf, usize)> = HashMap::new();
        for path in candidates() {
            if let Some(data) = mapped(&path) {
                let _ = faces(&data, |family, weight, offset| {
                    if order.contains(&family.as_str())
                        && choices.get(&family).is_none_or(|c| weight < c.0)
                    {
                        choices.insert(family, (weight, path.clone(), offset));
                    }
                });
            }
            if cfg!(target_os = "macos") && choices.len() == order.len() {
                break;
            }
        }
        order
            .iter()
            .filter_map(|name| choices.remove(*name))
            .map(|(_, path, offset)| (path, offset))
            .collect()
    })
}

/// A character map of a face.
enum Lookup {
    Segments { base: usize, size: usize },
    Groups { base: usize, count: usize },
}

impl Lookup {
    fn read(data: &[u8], start: usize) -> Option<Self> {
        let mut maps: HashMap<u16, usize> = HashMap::new();
        for i in 0..short(data, start + 2)? as usize {
            let at = start + 4 + 8 * i;
            let (platform, encoding, pos) = (
                short(data, at)?,
                short(data, at + 2)?,
                long(data, at + 4)? as usize,
            );
            if platform == 0 || (platform == 3 && matches!(encoding, 1 | 10)) {
                maps.insert(short(data, start + pos)?, start + pos);
            }
        }
        if let Some(at) = maps.get(&12) {
            let base = at + 16;
            Some(Self::Groups {
                base,
                count: long(data, base - 4)? as usize,
            })
        } else {
            let base = maps.get(&4)? + 14;
            Some(Self::Segments {
                base,
                size: short(data, base - 8)? as usize,
            })
        }
    }

    /// The first index below `count` whose key is not below `code`.
    fn search(count: usize, code: u32, key: impl Fn(usize) -> Option<u32>) -> Option<usize> {
        let (mut low, mut high) = (0, count);
        while low < high {
            let mid = (low + high) / 2;
            if key(mid)? < code {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        Some(low)
    }

    fn glyph(&self, data: &[u8], code: u32) -> Option<u32> {
        match *self {
            Self::Groups { base, count } => {
                let index = Self::search(count, code, |i| long(data, base + 12 * i + 4))?;
                if index < count {
                    let first = long(data, base + 12 * index)?;
                    let glyph = long(data, base + 12 * index + 8)?;
                    if first <= code {
                        return glyph.checked_add(code - first);
                    }
                }
                Some(0)
            }
            Self::Segments { base, size } => {
                let count = size / 2;
                let index =
                    Self::search(count, code, |i| short(data, base + 2 * i).map(u32::from))?;
                if index == count {
                    return Some(0);
                }
                let mut pos = base + size + 2 + 2 * index;
                let first = u32::from(short(data, pos)?);
                if code < first {
                    return Some(0);
                }
                let delta = u32::from(short(data, pos + size)?);
                pos += 2 * size;
                let offset = short(data, pos)? as usize;
                let glyph = if offset != 0 {
                    u32::from(short(data, pos + offset + 2 * (code - first) as usize)?)
                } else {
                    code
                };
                Some(if glyph != 0 {
                    glyph.wrapping_add(delta) & 0xffff
                } else {
                    0
                })
            }
        }
    }
}

/// The mapping and the advance widths per thousand units of the face that has every letter.
pub struct Chosen {
    pub face: Face,
    pub glyphs: BTreeMap<char, u32>,
    pub widths: HashMap<char, f64>,
}

fn measure(face: &Face, letters: &BTreeSet<char>) -> Option<Chosen> {
    let data = mapped(&face.0)?;
    let tables = Tables::read(&data, face.1)?;
    let lookup = Lookup::read(&data, tables.start(b"cmap")?)?;
    let mut glyphs = BTreeMap::new();
    for ch in letters {
        glyphs.insert(*ch, lookup.glyph(&data, u32::from(*ch))?);
    }
    let count = u32::from(short(&data, tables.start(b"maxp")? + 4)?);
    let distinct: BTreeSet<_> = glyphs.values().collect();
    if glyphs.values().any(|g| *g == 0 || *g >= count) || distinct.len() != glyphs.len() {
        return None;
    }
    let units = f64::from(short(&data, tables.start(b"head")? + 18)?);
    let last = usize::from(short(&data, tables.start(b"hhea")? + 34)?).checked_sub(1)?;
    let metrics = tables.start(b"hmtx")?;
    let mut widths = HashMap::new();
    for (ch, gid) in &glyphs {
        let advance = f64::from(short(&data, metrics + 4 * (*gid as usize).min(last))?);
        if units == 0.0 {
            return None;
        }
        widths.insert(*ch, (advance * 1000.0 / units).round_ties_even());
    }
    Some(Chosen {
        face: face.clone(),
        glyphs,
        widths,
    })
}

/// The first installed face that has every letter, each with its own glyph.
pub fn choose(letters: &BTreeSet<char>) -> Res<Chosen> {
    let faces = installed();
    if faces.is_empty() {
        return Err(Failure::Font);
    }
    faces
        .iter()
        .find_map(|face| measure(face, letters))
        .ok_or(Failure::Glyph)
}

fn put_long(out: &mut [u8], at: usize, value: u32) -> Option<()> {
    out.get_mut(at..at + 4)?
        .copy_from_slice(&value.to_be_bytes());
    Some(())
}

/// A standalone font file of one face whose character map holds only `glyphs`. A collection
/// uses absolute table offsets, so the face is repacked. The restricted map keeps other
/// Unicode aliases from replacing the input in ToUnicode.
pub fn font_data(face: &Face, glyphs: &BTreeMap<char, u32>) -> Res<Vec<u8>> {
    let mut codes: Vec<(u32, u32)> = glyphs
        .iter()
        .map(|(ch, gid)| (u32::from(*ch), *gid))
        .collect();
    codes.sort();
    let mut cmap = Vec::new();
    for value in [0u16, 1, 3, 10] {
        cmap.extend(value.to_be_bytes());
    }
    for value in [
        12u32,
        12 << 16,
        16 + 12 * codes.len() as u32,
        0,
        codes.len() as u32,
    ] {
        cmap.extend(value.to_be_bytes());
    }
    for (code, gid) in &codes {
        for value in [*code, *code, *gid] {
            cmap.extend(value.to_be_bytes());
        }
    }
    let data = mapped(&face.0).ok_or(Failure::Failed)?;
    let offset = face.1;
    let records = Tables::read(&data, offset).ok_or(Failure::Failed)?;
    let wanted = 12 + 16 * records.0.len();
    let mut result = data
        .get(offset..(offset + wanted).min(data.len()))
        .ok_or(Failure::Failed)?
        .to_vec();
    let directory = result.len();
    let mut total: u32 = 0;
    let mut adjustment = None;
    for (i, (tag, (start, length, checksum))) in records.0.iter().copied().enumerate() {
        let (mut length, mut checksum) = (length, checksum);
        bound(start + length <= data.len())?;
        if &tag == b"head" {
            adjustment = Some(result.len() + 8);
        }
        if &tag == b"cmap" {
            length = cmap.len();
            checksum = cmap
                .as_chunks::<4>()
                .0
                .iter()
                .fold(0u32, |sum, w| sum.wrapping_add(u32::from_be_bytes(*w)));
        }
        bound(result.len() + length <= 128 << 20)?;
        total = total.wrapping_add(checksum);
        let at = 12 + 16 * i;
        result
            .get_mut(at..at + 4)
            .ok_or(Failure::Failed)?
            .copy_from_slice(&tag);
        put_long(&mut result, at + 4, checksum).ok_or(Failure::Failed)?;
        let placed = result.len() as u32;
        put_long(&mut result, at + 8, placed).ok_or(Failure::Failed)?;
        put_long(&mut result, at + 12, length as u32).ok_or(Failure::Failed)?;
        if &tag == b"cmap" {
            result.extend_from_slice(&cmap);
        } else {
            result.extend_from_slice(&data[start..start + length]);
        }
        result.extend(std::iter::repeat_n(0, length.wrapping_neg() % 4));
    }
    for word in result[..directory - directory % 4].as_chunks::<4>().0 {
        total = total.wrapping_add(u32::from_be_bytes(*word));
    }
    let adjustment = adjustment.ok_or(Failure::Failed)?;
    put_long(&mut result, adjustment, 0xb1b0afba_u32.wrapping_sub(total)).ok_or(Failure::Failed)?;
    Ok(result)
}
