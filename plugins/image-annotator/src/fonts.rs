//! Find regular Simplified Chinese faces, including those in font collections.

use crate::draw::Mask;
use ab_glyph_rasterizer::{Point, Rasterizer, point};
use memmap2::Mmap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use ttf_parser::{Face as Parsed, GlyphId, OutlineBuilder, name_id};
use winc_plugin::{Cancel, RpcError};

const BUILT_IN: &[u8] = include_bytes!("Aileron-Regular.ttf");

#[cfg(target_os = "macos")]
const FAMILIES: [&str; 3] = ["PingFang SC", "Hiragino Sans GB", "Songti SC"];
#[cfg(windows)]
const FAMILIES: [&str; 3] = ["Microsoft YaHei", "SimSun", "DengXian"];
#[cfg(not(any(target_os = "macos", windows)))]
const FAMILIES: [&str; 3] = [
    "Noto Sans CJK SC",
    "Source Han Sans SC",
    "WenQuanYi Micro Hei",
];

const STYLES: [&str; 4] = ["Regular", "W3", "Book", "Normal"];

/// A face of an installed font file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Face {
    pub path: PathBuf,
    pub index: u32,
}

enum Data {
    Mapped(Mmap),
    Embedded(&'static [u8]),
}

impl std::ops::Deref for Data {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Mapped(map) => map,
            Self::Embedded(bytes) => bytes,
        }
    }
}

fn map(path: &Path) -> Option<Data> {
    let file = std::fs::File::open(path).ok()?;
    // The map is only read, and a font file that changes while mapped yields at worst a bad glyph.
    let map = unsafe { Mmap::map(&file) }.ok()?;
    Some(Data::Mapped(map))
}

/// A face at a pixel size.
pub struct Font {
    data: Data,
    index: u32,
    scale: f32,
    advances: Mutex<HashMap<char, Option<i32>>>,
}

/// The family and style names of a face the way a font engine reports them.
fn names(face: &Parsed) -> Option<(String, String)> {
    let pick = |ids: [u16; 3]| {
        ids.into_iter().find_map(|id| {
            let mut found: Option<String> = None;
            for name in face.names() {
                if name.name_id != id || !name.is_unicode() {
                    continue;
                }
                if let Some(text) = name.to_string() {
                    let english = name.language_id == 0x0409;
                    if english || found.is_none() {
                        found = Some(text);
                    }
                    if english {
                        break;
                    }
                }
            }
            found
        })
    };
    Some((
        pick([21, name_id::TYPOGRAPHIC_FAMILY, name_id::FAMILY])?,
        pick([22, name_id::TYPOGRAPHIC_SUBFAMILY, name_id::SUBFAMILY])?,
    ))
}

impl Font {
    pub fn open(face: Option<&Face>, size: u32) -> Option<Arc<Font>> {
        let (data, index) = match face {
            None => (Data::Embedded(BUILT_IN), 0),
            Some(face) => (map(&face.path)?, face.index),
        };
        let parsed = Parsed::parse(&data, index).ok()?;
        let scale = size as f32 / f32::from(parsed.units_per_em());
        Some(Arc::new(Font {
            data,
            index,
            scale,
            advances: Mutex::new(HashMap::new()),
        }))
    }

    fn face(&self) -> Parsed<'_> {
        Parsed::parse(&self.data, self.index).expect("the face parsed when the font opened")
    }

    /// The ascent and descent in whole pixels.
    pub fn metrics(&self) -> (i32, i32) {
        let face = self.face();
        let ascent = (f32::from(face.ascender()) * self.scale).ceil() as i32;
        let descent = (-f32::from(face.descender()) * self.scale).ceil() as i32;
        (ascent, descent)
    }

    fn advance_of(&self, face: &Parsed, id: GlyphId) -> i32 {
        let units = f32::from(face.glyph_hor_advance(id).unwrap_or(0));
        (units * self.scale + 0.5).floor() as i32
    }

    /// The advance of `c` in whole pixels, or `None` when the face has no glyph for it.
    pub fn advance(&self, c: char) -> Option<i32> {
        let mut cache = self.advances.lock().unwrap();
        if cache.len() > 2048 {
            cache.clear();
        }
        *cache.entry(c).or_insert_with(|| {
            let face = self.face();
            let id = face.glyph_index(c);
            if id.is_none() && !c.is_whitespace() {
                return None;
            }
            Some(self.advance_of(&face, id.unwrap_or(GlyphId(0))))
        })
    }

    /// Pen positions of the glyphs of `text` and the total advance.
    fn pens(&self, face: &Parsed, text: &str) -> (Vec<(GlyphId, i32)>, i32) {
        let kern = face.tables().kern;
        let mut glyphs = Vec::new();
        let mut pen = 0;
        let mut last: Option<GlyphId> = None;
        for c in text.chars() {
            let id = face.glyph_index(c).unwrap_or(GlyphId(0));
            if let (Some(last), Some(table)) = (last, kern) {
                let units: i16 = table
                    .subtables
                    .into_iter()
                    .filter(|s| s.horizontal && !s.variable)
                    .filter_map(|s| s.glyphs_kerning(last, id))
                    .sum();
                pen += (f32::from(units) * self.scale).round() as i32;
            }
            glyphs.push((id, pen));
            pen += self.advance_of(face, id);
            last = Some(id);
        }
        (glyphs, pen)
    }

    /// The pixel box `(left, top, right, bottom)` of `text` around a baseline origin, with y down.
    pub fn bbox(&self, text: &str) -> (i32, i32, i32, i32) {
        let face = self.face();
        let (glyphs, total) = self.pens(&face, text);
        let (mut left, mut right, mut up, mut down) = (0.0f32, total as f32, 0.0f32, 0.0f32);
        for (id, pen) in glyphs {
            if let Some(b) = face.glyph_bounding_box(id) {
                left = left.min(pen as f32 + f32::from(b.x_min) * self.scale);
                right = right.max(pen as f32 + f32::from(b.x_max) * self.scale);
                up = up.max(f32::from(b.y_max) * self.scale);
                down = down.min(f32::from(b.y_min) * self.scale);
            }
        }
        const TOLERANCE: f32 = 1e-3;
        (
            (left + TOLERANCE).floor() as i32,
            -((up - TOLERANCE).ceil() as i32),
            (right - TOLERANCE).ceil() as i32,
            -((down + TOLERANCE).floor() as i32),
        )
    }

    /// Draws `text` into `mask` with its baseline origin at `(x, y)`.
    pub fn render(&self, mask: &mut Mask, x: f64, y: f64, text: &str) {
        let face = self.face();
        let (glyphs, _) = self.pens(&face, text);
        let (x, y) = (x as f32, y as f32);
        let (mut l, mut r, mut up, mut down) = (f32::MAX, f32::MIN, f32::MIN, f32::MAX);
        for (id, pen) in &glyphs {
            if let Some(b) = face.glyph_bounding_box(*id) {
                l = l.min(*pen as f32 + f32::from(b.x_min) * self.scale);
                r = r.max(*pen as f32 + f32::from(b.x_max) * self.scale);
                up = up.max(f32::from(b.y_max) * self.scale);
                down = down.min(f32::from(b.y_min) * self.scale);
            }
        }
        if l > r {
            return;
        }
        let (left, top) = ((x + l).floor() - 1.0, (y - up).floor() - 1.0);
        let width = ((x + r).ceil() + 1.0 - left) as usize;
        let height = ((y - down).ceil() + 1.0 - top) as usize;
        let mut raster = Rasterizer::new(width, height);
        for (id, pen) in glyphs {
            let mut outline = Outline {
                raster: &mut raster,
                scale: self.scale,
                origin: (x + pen as f32 - left, y - top),
                start: point(0.0, 0.0),
                last: point(0.0, 0.0),
            };
            face.outline_glyph(id, &mut outline);
        }
        raster.for_each_pixel_2d(|px, py, coverage| {
            let value = (coverage.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            if value == 0 {
                return;
            }
            let (mx, my) = (px as f32 + left, py as f32 + top);
            if mx < 0.0 || my < 0.0 || mx as usize >= mask.width || my as usize >= mask.height {
                return;
            }
            let at = my as usize * mask.width + mx as usize;
            let old = u32::from(mask.data[at]);
            let mixed = old * (255 - value) + 255 * value + 128;
            mask.data[at] = (((mixed >> 8) + mixed) >> 8) as u8;
        });
    }
}

struct Outline<'a> {
    raster: &'a mut Rasterizer,
    scale: f32,
    origin: (f32, f32),
    start: Point,
    last: Point,
}

impl Outline<'_> {
    fn at(&self, x: f32, y: f32) -> Point {
        point(
            self.origin.0 + x * self.scale,
            self.origin.1 - y * self.scale,
        )
    }
}

impl OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.start = self.at(x, y);
        self.last = self.start;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = self.at(x, y);
        self.raster.draw_line(self.last, to);
        self.last = to;
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (control, to) = (self.at(x1, y1), self.at(x, y));
        self.raster.draw_quad(self.last, control, to);
        self.last = to;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (a, b, to) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
        self.raster.draw_cubic(self.last, a, b, to);
        self.last = to;
    }

    fn close(&mut self) {
        self.raster.draw_line(self.last, self.start);
        self.last = self.start;
    }
}

fn collect(root: &Path, out: &mut Vec<PathBuf>, filter: &dyn Fn(&Path) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect(&path, out, filter),
            Ok(_) if filter(&path) => out.push(path),
            _ => {}
        }
    }
}

#[cfg(target_os = "macos")]
fn font_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/System/Library/AssetsV2") {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with("com_apple_MobileAsset_Font")
            {
                continue;
            }
            let Ok(assets) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            let mut assets: Vec<_> = assets.flatten().collect();
            assets.sort_by_key(|e| e.file_name());
            for asset in assets {
                if asset.file_name().to_string_lossy().ends_with(".asset") {
                    let file = asset.path().join("AssetData/PingFang.ttc");
                    if file.is_file() {
                        files.push(file);
                    }
                }
            }
        }
    }
    let mut roots = vec![
        PathBuf::from("/System/Library/Fonts"),
        PathBuf::from("/Library/Fonts"),
    ];
    roots.extend(std::env::var_os("HOME").map(|home| Path::new(&home).join("Library/Fonts")));
    for root in roots {
        collect(&root, &mut files, &|path| {
            matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("PingFang.ttc" | "Hiragino Sans GB.ttc" | "Songti.ttc")
            )
        });
    }
    files
}

#[cfg(not(target_os = "macos"))]
fn font_files() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        let windows = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"));
        roots.extend(windows.map(|w| Path::new(&w).join("Fonts")));
        roots.extend(
            std::env::var_os("LOCALAPPDATA").map(|l| Path::new(&l).join("Microsoft/Windows/Fonts")),
        );
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
        let dirs = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.is_empty());
        let dirs = dirs.unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        let shared = dirs.split(':').map(PathBuf::from);
        roots.extend(
            home.into_iter()
                .chain(shared)
                .filter(|d| d.is_absolute())
                .map(|d| d.join("fonts")),
        );
        roots.extend(std::env::var_os("HOME").map(|h| Path::new(&h).join(".fonts")));
    }
    let mut files = Vec::new();
    for root in roots {
        collect(&root, &mut files, &|path| {
            path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "ttf" | "otf" | "ttc" | "otc"
                )
            })
        });
    }
    files
}

/// The font files found so far. A file is read only when a text box needs another family.
struct Catalogue {
    paths: std::vec::IntoIter<PathBuf>,
    found: HashMap<String, Face>,
}

impl Catalogue {
    fn new() -> Self {
        let preferred = ["PingFang.ttc", "msyh.ttc", "NotoSansCJK-Regular.ttc"];
        let mut paths = font_files();
        paths.sort_by_key(|p| {
            !preferred.contains(&p.file_name().and_then(|n| n.to_str()).unwrap_or(""))
        });
        Self {
            paths: paths.into_iter(),
            found: HashMap::new(),
        }
    }

    fn scan(&mut self, path: PathBuf) {
        let Some(data) = map(&path) else { return };
        let collection = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttc" | "otc"));
        for index in 0..if collection { 64 } else { 1 } {
            let Ok(face) = Parsed::parse(&data, index) else {
                break;
            };
            let Some((name, style)) = names(&face) else {
                continue;
            };
            if FAMILIES.contains(&name.as_str()) && STYLES.contains(&style.as_str()) {
                self.found.entry(name).or_insert_with(|| Face {
                    path: path.clone(),
                    index,
                });
            }
        }
    }

    fn family(&mut self, name: &str, cancel: &Cancel) -> Result<Option<Face>, RpcError> {
        while !self.found.contains_key(name) {
            cancel.check()?;
            let Some(path) = self.paths.next() else { break };
            self.scan(path);
        }
        Ok(self.found.get(name).cloned())
    }
}

fn catalogue() -> &'static Mutex<Catalogue> {
    static CATALOGUE: OnceLock<Mutex<Catalogue>> = OnceLock::new();
    CATALOGUE.get_or_init(|| Mutex::new(Catalogue::new()))
}

/// What to try next when choosing a face: a face of an installed font or the built-in one.
pub enum Candidate {
    Skip,
    Installed(Face),
    BuiltIn,
}

/// The `position`-th candidate: one per family in order, then the built-in face. `None` past the end.
pub fn candidate(position: usize, cancel: &Cancel) -> Result<Option<Candidate>, RpcError> {
    if position == FAMILIES.len() {
        return Ok(Some(Candidate::BuiltIn));
    }
    let Some(family) = FAMILIES.get(position) else {
        return Ok(None);
    };
    let face = catalogue().lock().unwrap().family(family, cancel)?;
    Ok(Some(face.map_or(Candidate::Skip, Candidate::Installed)))
}

type Cache = Vec<((Option<Face>, u32), Arc<Font>)>;

/// The font of a face at `size`, from a cache of the four most recent.
pub fn font(face: Option<&Face>, size: u32) -> Option<Arc<Font>> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
    let key = (face.cloned(), size);
    if let Some(at) = cache.iter().position(|(k, _)| *k == key) {
        let entry = cache.remove(at);
        let font = entry.1.clone();
        cache.push(entry);
        return Some(font);
    }
    let font = Font::open(face, size)?;
    if cache.len() >= 4 {
        cache.remove(0);
    }
    cache.push((key, font.clone()));
    Some(font)
}
