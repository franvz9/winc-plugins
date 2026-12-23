//! Owned handles over the PDFium library that is loaded at run time.

use crate::model::{Failure, Res, bound, require};
use pdfium_render::prelude::*;
use std::ffi::{c_int, c_ulong, c_void};
use std::path::Path;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

pub const ANNOT_STAMP: c_int = 13;
pub const ANNOT_INK: c_int = 15;
pub const FLAG_PRINT: c_int = 4;
pub const APPEARANCE_NORMAL: c_int = 0;
pub const OBJECT_TEXT: c_int = 1;
pub const OBJECT_IMAGE: c_int = 3;
pub const OBJECT_FORM: c_int = 5;
pub const FONT_TRUETYPE: c_int = 2;
pub const SUBSET_NEW_FONTS: u32 = 8;
pub const ACTION_GOTO: c_ulong = 1;
pub const ACTION_URI: c_ulong = 3;
pub const BITMAP_BGRA: c_int = 4;
pub const RENDER_ANNOT: c_int = 0x01;
pub const RENDER_REVERSE_BYTE_ORDER: c_int = 0x10;
pub const RENDER_LIMITED_IMAGE_CACHE: c_int = 0x200;

static LIB: OnceLock<&'static dyn PdfiumLibraryBindings> = OnceLock::new();

/// Loads the library from `dir`. Repeated calls do nothing.
pub fn load(dir: &Path) -> Res<()> {
    if LIB.get().is_some() {
        return Ok(());
    }
    let name = Pdfium::pdfium_platform_library_name_at_path(dir);
    let bindings = Pdfium::bind_to_library(name).map_err(|_| Failure::Missing)?;
    let pdfium: &'static Pdfium = Box::leak(Box::new(Pdfium::new(bindings)));
    let bindings = pdfium.bindings();
    // SAFETY: the library was just bound and is initialised once.
    unsafe { bindings.FPDF_InitLibrary() };
    let _ = LIB.set(bindings);
    Ok(())
}

/// Whether the library file lies in `dir`.
pub fn present(dir: &Path) -> bool {
    Pdfium::pdfium_platform_library_name_at_path(dir).is_file()
}

pub fn lib() -> &'static dyn PdfiumLibraryBindings {
    LIB.get().copied().expect("the PDFium library is loaded")
}

/// Fails with a generic failure when a PDFium call reports an error.
pub fn ok<T: PartialEq + Default>(result: T) -> Res<T> {
    if result == T::default() {
        Err(Failure::Failed)
    } else {
        Ok(result)
    }
}

/// UTF-16 text with the terminating zero PDFium expects.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct DocInner {
    handle: FPDF_DOCUMENT,
    _data: Option<Arc<Vec<u8>>>,
}

impl Drop for DocInner {
    fn drop(&mut self) {
        unsafe { lib().FPDF_CloseDocument(self.handle) };
    }
}

/// An open document. Pages and text pages keep it open.
#[derive(Clone)]
pub struct Doc(Rc<DocInner>);

impl Doc {
    pub fn open(data: &Arc<Vec<u8>>) -> Res<Self> {
        let handle = unsafe { lib().FPDF_LoadMemDocument64(data, None) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self(Rc::new(DocInner {
            handle,
            _data: Some(data.clone()),
        })))
    }

    pub fn create() -> Res<Self> {
        let handle = unsafe { lib().FPDF_CreateNewDocument() };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self(Rc::new(DocInner {
            handle,
            _data: None,
        })))
    }

    pub fn raw(&self) -> FPDF_DOCUMENT {
        self.0.handle
    }

    pub fn len(&self) -> usize {
        unsafe { lib().FPDF_GetPageCount(self.raw()) }.max(0) as usize
    }

    pub fn page(&self, index: usize) -> Res<Page> {
        let handle = unsafe { lib().FPDF_LoadPage(self.raw(), index as c_int) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Page(Rc::new(PageInner {
            handle,
            doc: self.clone(),
        })))
    }

    pub fn new_page(&self, width: f64, height: f64) -> Res<Page> {
        let handle = unsafe { lib().FPDFPage_New(self.raw(), self.len() as c_int, width, height) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Page(Rc::new(PageInner {
            handle,
            doc: self.clone(),
        })))
    }

    /// Appends the first page of `from`.
    pub fn import_first(&self, from: &Doc) -> Res<()> {
        let index: c_int = 0;
        ok(unsafe {
            lib().FPDF_ImportPagesByIndex(self.raw(), from.raw(), &index, 1, self.len() as c_int)
        })
        .map(drop)
    }

    pub fn delete_page(&self, index: usize) {
        unsafe { lib().FPDFPage_Delete(self.raw(), index as c_int) };
    }

    pub fn permissions(&self) -> c_ulong {
        unsafe { lib().FPDF_GetDocPermissions(self.raw()) }
    }

    pub fn security_revision(&self) -> i32 {
        unsafe { lib().FPDF_GetSecurityHandlerRevision(self.raw()) }
    }

    pub fn signatures(&self) -> i32 {
        unsafe { lib().FPDF_GetSignatureCount(self.raw()) }
    }

    /// The saved document with `flags`. More than `maximum` bytes fail with the limit error.
    pub fn save(&self, flags: u32, maximum: usize) -> Res<Vec<u8>> {
        #[repr(C)]
        struct Writer {
            base: FPDF_FILEWRITE,
            output: Vec<u8>,
            maximum: usize,
            failed: bool,
        }
        unsafe extern "C" fn append(
            this: *mut FPDF_FILEWRITE,
            data: *const c_void,
            size: c_ulong,
        ) -> c_int {
            // SAFETY: `this` is the first field of the `Writer` passed to `FPDF_SaveAsCopy`.
            let writer = unsafe { &mut *(this as *mut Writer) };
            let size = size as usize;
            if writer.failed || writer.output.len() + size > writer.maximum {
                writer.failed = true;
                return 0;
            }
            // SAFETY: PDFium passes `size` readable bytes.
            writer
                .output
                .extend_from_slice(unsafe { std::slice::from_raw_parts(data as *const u8, size) });
            1
        }
        let mut writer = Writer {
            base: FPDF_FILEWRITE {
                version: 1,
                WriteBlock: Some(append),
            },
            output: Vec::new(),
            maximum,
            failed: false,
        };
        let done = unsafe { lib().FPDF_SaveAsCopy(self.raw(), &mut writer.base, flags as _) };
        bound(!writer.failed)?;
        ok(done)?;
        Ok(writer.output)
    }
}

struct PageInner {
    handle: FPDF_PAGE,
    doc: Doc,
}

impl Drop for PageInner {
    fn drop(&mut self) {
        unsafe { lib().FPDF_ClosePage(self.handle) };
    }
}

/// A loaded page.
#[derive(Clone)]
pub struct Page(Rc<PageInner>);

impl Page {
    pub fn raw(&self) -> FPDF_PAGE {
        self.0.handle
    }

    pub fn doc(&self) -> &Doc {
        &self.0.doc
    }

    pub fn size(&self) -> [f64; 2] {
        unsafe {
            [
                lib().FPDF_GetPageWidthF(self.raw()) as f64,
                lib().FPDF_GetPageHeightF(self.raw()) as f64,
            ]
        }
    }

    /// `[left, bottom, right, top]` of the intersection of the media box and the crop box.
    pub fn bbox(&self) -> Res<[f64; 4]> {
        let mut rect = FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        ok(unsafe { lib().FPDF_GetPageBoundingBox(self.raw(), &mut rect) })?;
        Ok([rect.left, rect.bottom, rect.right, rect.top].map(f64::from))
    }

    /// The clockwise rotation in degrees.
    pub fn rotation(&self) -> Res<u32> {
        match unsafe { lib().FPDFPage_GetRotation(self.raw()) } {
            0 => Ok(0),
            1 => Ok(90),
            2 => Ok(180),
            3 => Ok(270),
            _ => Err(Failure::Failed),
        }
    }

    pub fn text_page(&self) -> Res<TextPage> {
        let handle = unsafe { lib().FPDFText_LoadPage(self.raw()) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(TextPage {
            handle,
            _page: self.clone(),
        })
    }

    pub fn annot_count(&self) -> i32 {
        unsafe { lib().FPDFPage_GetAnnotCount(self.raw()) }
    }

    pub fn annot(&self, slot: i32) -> Res<Annot> {
        Annot::own(unsafe { lib().FPDFPage_GetAnnot(self.raw(), slot) })
    }

    pub fn create_annot(&self, subtype: c_int) -> Res<Annot> {
        Annot::own(unsafe { lib().FPDFPage_CreateAnnot(self.raw(), subtype) })
    }

    pub fn remove_annot(&self, slot: i32) -> Res<()> {
        ok(unsafe { lib().FPDFPage_RemoveAnnot(self.raw(), slot) }).map(drop)
    }

    pub fn insert(&self, object: FPDF_PAGEOBJECT) -> Res<()> {
        ok(unsafe { lib().FPDFPage_InsertObject(self.raw(), object) }).map(drop)
    }

    pub fn generate_content(&self) -> Res<()> {
        ok(unsafe { lib().FPDFPage_GenerateContent(self.raw()) }).map(drop)
    }

    pub fn flatten(&self) -> bool {
        unsafe { lib().FPDFPage_Flatten(self.raw(), 0) == 1 }
    }
}

/// The characters of a page.
pub struct TextPage {
    handle: FPDF_TEXTPAGE,
    _page: Page,
}

impl Drop for TextPage {
    fn drop(&mut self) {
        unsafe { lib().FPDFText_ClosePage(self.handle) };
    }
}

impl TextPage {
    pub fn count(&self) -> i32 {
        unsafe { lib().FPDFText_CountChars(self.handle) }
    }

    pub fn has_text_index(&self, i: i32) -> bool {
        unsafe { lib().FPDFText_GetTextIndexFromCharIndex(self.handle, i) >= 0 }
    }

    pub fn unicode(&self, i: i32) -> u32 {
        unsafe { lib().FPDFText_GetUnicode(self.handle, i) }
    }

    pub fn generated(&self, i: i32) -> bool {
        unsafe { lib().FPDFText_IsGenerated(self.handle, i) != 0 }
    }

    pub fn origin(&self, i: i32) -> Option<(f64, f64)> {
        let (mut x, mut y) = (0.0, 0.0);
        (unsafe { lib().FPDFText_GetCharOrigin(self.handle, i, &mut x, &mut y) } != 0)
            .then_some((x, y))
    }

    /// `[left, top, right, bottom]` of the loose box.
    pub fn loose_box(&self, i: i32) -> Option<[f64; 4]> {
        let mut rect = FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        (unsafe { lib().FPDFText_GetLooseCharBox(self.handle, i, &mut rect) } != 0)
            .then(|| [rect.left, rect.top, rect.right, rect.bottom].map(f64::from))
    }

    /// `[left, bottom, right, top]` of the tight box.
    pub fn char_box(&self, i: i32) -> Res<[f64; 4]> {
        let (mut left, mut right, mut bottom, mut top) = (0.0, 0.0, 0.0, 0.0);
        ok(unsafe {
            lib().FPDFText_GetCharBox(self.handle, i, &mut left, &mut right, &mut bottom, &mut top)
        })?;
        Ok([left, bottom, right, top])
    }

    pub fn angle(&self, i: i32) -> f64 {
        unsafe { lib().FPDFText_GetCharAngle(self.handle, i) as f64 }
    }
}

/// How an annotation string is read.
pub enum Entry<'a> {
    Key(&'a str),
    Appearance,
}

/// An annotation handle. It is closed when dropped.
pub struct Annot {
    handle: FPDF_ANNOTATION,
}

impl Drop for Annot {
    fn drop(&mut self) {
        unsafe { lib().FPDFPage_CloseAnnot(self.handle) };
    }
}

impl Annot {
    fn own(handle: FPDF_ANNOTATION) -> Res<Self> {
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self { handle })
    }

    pub fn has_key(&self, key: &str) -> bool {
        unsafe { lib().FPDFAnnot_HasKey(self.handle, key) != 0 }
    }

    pub fn subtype(&self) -> i32 {
        unsafe { lib().FPDFAnnot_GetSubtype(self.handle) }
    }

    pub fn flags(&self) -> i32 {
        unsafe { lib().FPDFAnnot_GetFlags(self.handle) }
    }

    pub fn set_flags(&self, flags: i32) -> Res<()> {
        ok(unsafe { lib().FPDFAnnot_SetFlags(self.handle, flags) }).map(drop)
    }

    /// `[left, top, right, bottom]`.
    pub fn rect(&self) -> Res<[f64; 4]> {
        let mut rect = FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        ok(unsafe { lib().FPDFAnnot_GetRect(self.handle, &mut rect) })?;
        Ok([rect.left, rect.top, rect.right, rect.bottom].map(f64::from))
    }

    /// Sets the rectangle from `[left, top, right, bottom]`.
    pub fn set_rect(&self, rect: [f64; 4]) -> Res<()> {
        let rect = FS_RECTF {
            left: rect[0] as f32,
            top: rect[1] as f32,
            right: rect[2] as f32,
            bottom: rect[3] as f32,
        };
        ok(unsafe { lib().FPDFAnnot_SetRect(self.handle, &rect) }).map(drop)
    }

    pub fn set_color(&self, rgb: [u8; 3], alpha: u8) -> Res<()> {
        ok(unsafe {
            lib().FPDFAnnot_SetColor(
                self.handle,
                0,
                rgb[0].into(),
                rgb[1].into(),
                rgb[2].into(),
                alpha.into(),
            )
        })
        .map(drop)
    }

    pub fn add_ink_stroke(&self, points: &[(f64, f64)]) -> Res<()> {
        let points: Vec<FS_POINTF> = points
            .iter()
            .map(|(x, y)| FS_POINTF {
                x: *x as f32,
                y: *y as f32,
            })
            .collect();
        let index = unsafe {
            lib().FPDFAnnot_AddInkStroke(self.handle, points.as_ptr(), points.len() as _)
        };
        require(index >= 0).map_err(|_| Failure::Invalid)
    }

    pub fn set_string(&self, key: &str, value: &str) -> Res<()> {
        let value = wide(value);
        ok(unsafe { lib().FPDFAnnot_SetStringValue(self.handle, key, value.as_ptr()) }).map(drop)
    }

    pub fn set_appearance(&self, stream: &str) -> Res<()> {
        let value = wide(stream);
        ok(unsafe { lib().FPDFAnnot_SetAP(self.handle, APPEARANCE_NORMAL, value.as_ptr()) })
            .map(drop)
    }

    pub fn append(&self, object: FPDF_PAGEOBJECT) -> Res<()> {
        ok(unsafe { lib().FPDFAnnot_AppendObject(self.handle, object) }).map(drop)
    }

    /// A string entry or the normal appearance stream. An empty string is the absent one.
    pub fn string(&self, entry: Entry) -> Res<String> {
        let read = |buffer: *mut u16, length: c_ulong| unsafe {
            match entry {
                Entry::Key(key) => lib().FPDFAnnot_GetStringValue(self.handle, key, buffer, length),
                Entry::Appearance => {
                    lib().FPDFAnnot_GetAP(self.handle, APPEARANCE_NORMAL, buffer, length)
                }
            }
        };
        let n = read(null_mut(), 0) as usize;
        bound(n <= 4 << 20)?;
        if n <= 2 {
            return Ok(String::new());
        }
        require(n.is_multiple_of(2))?;
        let mut buffer = vec![0u16; n / 2];
        require(read(buffer.as_mut_ptr(), n as c_ulong) as usize == n)?;
        buffer.pop();
        String::from_utf16(&buffer).map_err(|_| Failure::Invalid)
    }
}

/// A BGRA bitmap over memory that this process owns.
pub struct Bitmap {
    handle: FPDF_BITMAP,
    pub pixels: Vec<u8>,
}

impl Bitmap {
    pub fn new(width: u32, height: u32) -> Res<Self> {
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let handle = unsafe {
            lib().FPDFBitmap_CreateEx(
                width as c_int,
                height as c_int,
                BITMAP_BGRA,
                pixels.as_mut_ptr() as *mut c_void,
                width as c_int * 4,
            )
        };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self { handle, pixels })
    }

    pub fn fill(&self, width: u32, height: u32, color: u32) {
        unsafe {
            lib().FPDFBitmap_FillRect(
                self.handle,
                0,
                0,
                width as c_int,
                height as c_int,
                color as _,
            )
        };
    }

    pub fn render(&self, page: &Page, origin: [i32; 2], size: [i32; 2], flags: c_int) {
        unsafe {
            lib().FPDF_RenderPageBitmap(
                self.handle,
                page.raw(),
                origin[0],
                origin[1],
                size[0],
                size[1],
                0,
                flags,
            )
        };
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { lib().FPDFBitmap_Destroy(self.handle) };
    }
}

/// A font that PDFium loaded or created. It is closed when dropped.
pub struct Font {
    pub handle: FPDF_FONT,
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { lib().FPDFFont_Close(self.handle) };
    }
}

/// Text object of a document that is destroyed unless something takes it over.
pub struct TextObject {
    pub handle: FPDF_PAGEOBJECT,
    owned: bool,
}

impl TextObject {
    pub fn with_font(doc: &Doc, font: FPDF_FONT, size: f64) -> Res<Self> {
        let handle = unsafe { lib().FPDFPageObj_CreateTextObj(doc.raw(), font, size as f32) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self {
            handle,
            owned: true,
        })
    }

    pub fn standard(doc: &Doc, name: &str, size: f64) -> Res<Self> {
        let handle = unsafe { lib().FPDFPageObj_NewTextObj(doc.raw(), name, size as f32) };
        require(!handle.is_null()).map_err(|_| Failure::Failed)?;
        Ok(Self {
            handle,
            owned: true,
        })
    }

    /// Gives up ownership after a page or annotation took the object.
    pub fn release(mut self) -> FPDF_PAGEOBJECT {
        self.owned = false;
        self.handle
    }
}

impl Drop for TextObject {
    fn drop(&mut self) {
        if self.owned {
            unsafe { lib().FPDFPageObj_Destroy(self.handle) };
        }
    }
}
