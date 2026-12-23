//! One native document, with editable annotations separated from the base raster.

use crate::annotations::{Space, identify, write_mark};
use crate::lettering::{fit, prepare};
use crate::model::{Failure, Mark, Res, bound, marks_size, marks_value, require};
use crate::native::{
    Bitmap, Doc, OBJECT_FORM, OBJECT_IMAGE, Page, RENDER_ANNOT, RENDER_LIMITED_IMAGE_CACHE,
    RENDER_REVERSE_BYTE_ORDER, lib, ok,
};
use crate::text::{TextData, extract};
use pdfium_render::prelude::FPDF_PAGEOBJECT;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// What a worker reports after loading a document.
#[derive(Serialize, Deserialize)]
pub struct Layout {
    pub sizes: Vec<[f64; 2]>,
    pub editable: bool,
    pub copy: bool,
    pub records: Vec<(usize, Vec<Value>)>,
}

struct Scan {
    seen: usize,
    pixels: u64,
}

/// Counts the objects of a page or form, with the images among them, against the limits.
fn scan(page: &Page, form: Option<FPDF_PAGEOBJECT>, level: usize, state: &mut Scan) -> Res<()> {
    let count = unsafe {
        match form {
            None => lib().FPDFPage_CountObjects(page.raw()),
            Some(form) => lib().FPDFFormObj_CountObjects(form),
        }
    };
    require(count >= 0).map_err(|_| Failure::Failed)?;
    for i in 0..count {
        let object = unsafe {
            match form {
                None => lib().FPDFPage_GetObject(page.raw(), i),
                Some(form) => lib().FPDFFormObj_GetObject(form, i as _),
            }
        };
        if object.is_null() {
            return Err(Failure::Failed);
        }
        bound(state.seen < 100000)?;
        state.seen += 1;
        let kind = unsafe { lib().FPDFPageObj_GetType(object) };
        if kind == OBJECT_FORM {
            bound(level < 15)?;
        }
        if kind == OBJECT_IMAGE {
            let (mut w, mut h) = (0u32, 0u32);
            ok(unsafe { lib().FPDFImageObj_GetImagePixelSize(object, &mut w, &mut h) })?;
            state.pixels += u64::from(w) * u64::from(h);
            bound(state.pixels <= 64_000_000 && w.max(h) <= 131072)?;
        }
        if kind == OBJECT_FORM {
            scan(page, Some(object), level + 1, state)?;
        }
    }
    Ok(())
}

fn guard_images(page: &Page) -> Res<()> {
    scan(page, None, 0, &mut Scan { seen: 0, pixels: 0 })
}

/// The pixels `[x, y, w, h]` of the page drawn at `size`, as RGBA.
fn raster(page: &Page, size: [u32; 2], rect: [u32; 4]) -> Res<Vec<u8>> {
    let [x, y, w, h] = rect;
    bound(0 < w && w <= 512 && 0 < h && h <= 512)?;
    let mut bitmap = Bitmap::new(w, h)?;
    bitmap.fill(w, h, 0xffff_ffff);
    bitmap.render(
        page,
        [-(x as i32), -(y as i32)],
        [size[0] as i32, size[1] as i32],
        RENDER_ANNOT | RENDER_REVERSE_BYTE_ORDER | RENDER_LIMITED_IMAGE_CACHE,
    );
    Ok(std::mem::take(&mut bitmap.pixels))
}

type Inspected = (Vec<Mark>, Vec<i32>, Vec<i32>);

/// The marks of a page, the annotation slots they occupy and the subtypes of the other
/// annotations.
fn inspect_page(page: &Page, space: &Space, editable: bool) -> Res<Inspected> {
    let count = page.annot_count();
    bound((0..=8192).contains(&count))?;
    let (mut marks, mut owned, mut foreign) = (Vec::new(), Vec::new(), Vec::new());
    for slot in 0..count {
        let handle = page.annot(slot)?;
        match editable.then(|| identify(&handle, space)).flatten() {
            Some(mark) => {
                marks.push(mark);
                owned.push(slot);
                bound(marks.len() <= 2048)?;
            }
            None => foreign.push(handle.subtype()),
        }
    }
    Ok((marks, owned, foreign))
}

pub struct Document {
    source: Arc<Vec<u8>>,
    tile_page: Option<Page>,
    tile_index: Option<usize>,
    doc: Doc,
    editable: bool,
    copy: bool,
    pub sizes: Vec<[f64; 2]>,
    pub marks: BTreeMap<usize, Vec<Mark>>,
    pub foreign: Vec<Vec<i32>>,
}

impl Document {
    pub fn new(source: Arc<Vec<u8>>, overlays: bool) -> Res<Self> {
        let doc = Doc::open(&source)?;
        let permissions = doc.permissions();
        let mut document = Self {
            source,
            tile_page: None,
            tile_index: None,
            editable: overlays
                && doc.security_revision() == -1
                && doc.signatures() == 0
                && permissions & 32 != 0,
            copy: permissions & 16 != 0,
            sizes: Vec::new(),
            marks: BTreeMap::new(),
            foreign: Vec::new(),
            doc,
        };
        bound(0 < document.doc.len() && document.doc.len() <= 4096)?;
        let mut known = BTreeSet::new();
        let (mut total, mut entries) = (0usize, 0usize);
        for index in 0..document.doc.len() {
            let page = document.doc.page(index)?;
            let space = Space::new(&page)?;
            for side in space.size {
                require(side.is_finite() && (0.001..=1_000_000.0).contains(&side))?;
            }
            document.sizes.push(space.size);
            let (items, slots, foreign) = inspect_page(&page, &space, document.editable)?;
            entries += foreign.len() + items.len();
            bound(entries <= 65536)?;
            document.foreign.push(foreign);
            if !items.is_empty() {
                for item in &items {
                    require(known.insert(item.uid.clone()))?;
                }
                total += marks_size(&items) - 2;
                bound(total <= 4 << 20)?;
                for slot in slots.iter().rev() {
                    page.remove_annot(*slot)?;
                }
                document.marks.insert(index, items);
            }
        }
        Ok(document)
    }

    pub fn layout(&self) -> Layout {
        Layout {
            sizes: self.sizes.clone(),
            editable: self.editable,
            copy: self.copy,
            records: self
                .marks
                .iter()
                .map(|(index, items)| {
                    let rows = marks_value(items);
                    (*index, rows.as_array().cloned().unwrap_or_default())
                })
                .collect(),
        }
    }

    pub fn tile(&mut self, index: usize, size: [u32; 2], rect: [u32; 4]) -> Res<Vec<u8>> {
        if self.tile_index != Some(index) {
            self.tile_page = None;
            self.tile_index = None;
            require(index < self.doc.len())?;
            let page = self.doc.page(index)?;
            guard_images(&page)?;
            self.tile_page = Some(page);
            self.tile_index = Some(index);
        }
        let page = self.tile_page.as_ref().ok_or(Failure::Failed)?;
        raster(page, size, rect)
    }

    pub fn text(&self, index: usize, geometry: bool, links: bool) -> Res<TextData> {
        require(self.copy)?;
        if self.tile_index == Some(index)
            && let Some(page) = &self.tile_page
        {
            return extract(page, geometry, links);
        }
        require(index < self.doc.len())?;
        extract(&self.doc.page(index)?, geometry, links)
    }

    /// Flattens the annotations of a page into its content. `false` when PDFium refuses.
    pub fn flatten(&self, index: usize) -> Res<bool> {
        require(index < self.doc.len())?;
        Ok(self.doc.page(index)?.flatten())
    }

    pub fn validate(&self, index: usize, record: &Value) -> Res<Value> {
        let size = self.sizes.get(index).ok_or(Failure::Invalid)?;
        fit(&self.doc, &Mark::from_value(record)?, size[1])
    }

    /// The document with its annotations replaced by `records`.
    pub fn save(&self, records: &[(usize, Vec<Value>)], maximum: usize) -> Res<Arc<Vec<u8>>> {
        require(self.editable)?;
        let mut wanted: BTreeMap<usize, Vec<Mark>> = BTreeMap::new();
        for (index, items) in records {
            if items.is_empty() {
                continue;
            }
            let size = *self.sizes.get(*index).ok_or(Failure::Invalid)?;
            let marks = items
                .iter()
                .map(|item| {
                    let mark = Mark::from_value(item)?;
                    mark.check(size, 4096, 10000)?;
                    Ok(mark)
                })
                .collect::<Res<Vec<_>>>()?;
            wanted.insert(*index, marks);
        }
        if wanted == self.marks {
            bound(self.source.len() <= maximum)?;
            return Ok(self.source.clone());
        }
        let mut changes: BTreeMap<usize, (usize, Vec<Mark>)> = BTreeMap::new();
        let indexes: BTreeSet<usize> = wanted.keys().chain(self.marks.keys()).copied().collect();
        for index in indexes {
            let before = self.marks.get(&index).map_or(&[][..], Vec::as_slice);
            let after = wanted.get(&index).map_or(&[][..], Vec::as_slice);
            if before != after {
                let prefix = before.iter().zip(after).take_while(|(a, b)| a == b).count();
                changes.insert(index, (prefix, after[prefix..].to_vec()));
            }
        }
        let doc = Doc::open(&self.source)?;
        {
            let marks: Vec<&Mark> = changes.values().flat_map(|(_, items)| items).collect();
            let prepared = prepare(&doc, &marks)?;
            for (index, (prefix, items)) in &changes {
                let page = doc.page(*index)?;
                let space = Space::new(&page)?;
                let (previous, slots, _) = inspect_page(&page, &space, true)?;
                let known = self.marks.get(index).map_or(&[][..], Vec::as_slice);
                require(previous == known)?;
                for slot in slots[*prefix..].iter().rev() {
                    page.remove_annot(*slot)?;
                }
                for item in items {
                    write_mark(&page, &space, item, prepared.lettering.get(&item.uid))?;
                }
            }
        }
        let data = Arc::new(doc.save(0, maximum)?);
        drop(doc);
        let check = Self::new(data.clone(), true)?;
        require(check.sizes == self.sizes && check.marks == wanted)?;
        require(check.foreign == self.foreign)?;
        Ok(data)
    }
}
