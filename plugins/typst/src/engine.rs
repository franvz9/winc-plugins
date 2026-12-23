use crate::fonts::{CATALOGUE, CJK};
use crate::world::Project;
use std::path::PathBuf;
use typst::diag::{SourceDiagnostic, SourceResult};
use typst::foundations::{Output, Smart};
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Frame, FrameItem, Point, Size, Transform};
use typst::model::Destination;
use typst::syntax::{FileId, Source};
use typst::visualize::Paint;
use typst::{World, WorldExt};
use typst_ide::{Jump, jump_from_click, jump_from_cursor};
use typst_render::RenderOptions;

pub type Cursor = (usize, usize);
pub struct Location {
    pub root: bool,
    pub path: Option<PathBuf>,
    pub at: Cursor,
}
pub struct Diagnostic {
    pub location: Option<Location>,
    pub end: Option<Cursor>,
    pub message: String,
}

type Resolve = dyn Fn(&Destination) -> Option<PagedPosition>;
type Raster = dyn Fn(f64, Option<[u32; 4]>) -> Option<Vec<u8>>;

pub struct Snapshot {
    pub missing_cjk: bool,
    pub pages: Vec<Sheet>,
    pub forward: Box<dyn Fn(Cursor) -> Option<PagedPosition>>,
    pub inverse: Box<dyn Fn(PagedPosition) -> Option<Location>>,
    pub resolve: Box<Resolve>,
}

pub struct Sheet {
    pub frame: Frame,
    pub raster: Box<Raster>,
    pub vector: Box<dyn Fn() -> String>,
}

pub fn offset(text: &str, (line, column): Cursor) -> Option<usize> {
    let start = match line {
        0 => return None,
        1 => 0,
        n => text.match_indices('\n').nth(n - 2)?.0 + 1,
    };
    let row = text[start..].split('\n').next()?.trim_end_matches('\r');
    let mut chars = row.chars();
    for _ in 0..column.checked_sub(1)? {
        chars.next()?;
    }
    Some(start + row.len() - chars.as_str().len())
}

fn cursor(source: &Source, byte: usize) -> Option<Cursor> {
    let prefix = source.text().get(..byte)?;
    let col = prefix.rsplit('\n').next()?.chars().count();
    Some((prefix.matches('\n').count() + 1, col + 1))
}

fn location(world: &Project, file: FileId, byte: usize) -> Option<Location> {
    let root = file == world.main();
    let path = world.path(file);
    if !root && path.is_none() {
        return None;
    }
    let at = cursor(&world.source(file).ok()?, byte)?;
    Some(Location { root, path, at })
}

fn diagnostic(world: &Project, err: SourceDiagnostic) -> Diagnostic {
    let span = err.span.id().zip(world.range(err.span));
    let start = span
        .as_ref()
        .and_then(|(id, r)| location(world, *id, r.start));
    let end = span.and_then(|(id, r)| cursor(&world.source(id).ok()?, r.end));
    Diagnostic {
        location: start,
        end,
        message: err.message.chars().take(1000).collect(),
    }
}

// The PDF exporter supplies the concrete output type without running an export.
fn paged<D: Output>(
    world: &Project,
    _: fn(&D, &typst_pdf::PdfOptions) -> SourceResult<Vec<u8>>,
) -> SourceResult<D> {
    typst::compile(world).output
}

pub fn compile(world: Project) -> Result<Snapshot, Vec<Diagnostic>> {
    let doc = paged(&world, typst_pdf::pdf).map_err(|errors| {
        errors
            .into_iter()
            .take(100)
            .map(|e| diagnostic(&world, e))
            .collect::<Vec<_>>()
    })?;
    if doc.pages().len() > 4096 {
        return Err(vec![]);
    }
    let mut pages = Vec::new();
    for page in doc.pages() {
        let original = page.clone();
        let svg = page.clone();
        let raster = move |scale: f64, tile: Option<[u32; 4]>| {
            let mut output = original.clone();
            let opts = RenderOptions {
                pixel_per_pt: scale.into(),
                render_bleed: false,
            };
            // Keep antialiased edges away from the canvas clip boundary.
            let padded = tile.map(|[x, y, w, h]| {
                let left = x.min(4);
                let top = y.min(4);
                [x - left, y - top, w + left + 4, h + top + 4]
            });
            if let Some([x, y, w, h]) = padded {
                let pt = |px: u32| Abs::pt(px as f64 / scale);
                let mut frame = Frame::hard(Size::new(pt(w), pt(h)));
                let mut content = original.frame.clone();
                if let Some(fill) = original.fill_or_white()
                    && !matches!(fill, Paint::Solid(_))
                {
                    content.fill(fill);
                    output.fill = Smart::Custom(None);
                }
                frame.push_frame(Point::new(-pt(x), -pt(y)), content);
                output.frame = frame;
            }
            let mut pix = typst_render::render(&output, &opts);
            if let Some([_, _, w, h]) = padded
                && (pix.width(), pix.height()) != (w, h)
            {
                return None;
            }
            for pixel in pix.data_mut().as_chunks_mut::<4>().0 {
                let alpha = u32::from(pixel[3]);
                if alpha != 0 && alpha != 255 {
                    for channel in &mut pixel[..3] {
                        *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                    }
                }
            }
            let stride = pix.width() as usize * 4;
            let mut data = pix.take();
            if let Some([x, y, w, h]) = tile {
                let row = w as usize * 4;
                let first = y.min(4) as usize * stride + x.min(4) as usize * 4;
                for line in 0..h as usize {
                    let i = first + line * stride;
                    data.copy_within(i..i + row, line * row);
                }
                data.truncate(row * h as usize);
            }
            Some(data)
        };
        pages.push(Sheet {
            frame: page.frame.clone(),
            raster: Box::new(raster),
            vector: Box::new(move || {
                let mut plain = svg.clone();
                remove_links(&mut plain.frame);
                typst_svg::svg(&plain, &Default::default())
            }),
        });
    }
    let input = world.source(world.main()).unwrap();
    let output = doc.clone();
    let introspector = doc.introspector().clone();
    Ok(Snapshot {
        missing_cjk: pages.iter().any(|page| missing_cjk(&page.frame, 0)),
        pages,
        forward: Box::new(move |at| {
            jump_from_cursor(&output, &input, offset(input.text(), at)?)
                .into_iter()
                .next()
        }),
        inverse: Box::new(move |pos| match jump_from_click(&world, &doc, &pos)? {
            Jump::File(id, byte) => location(&world, id, byte),
            _ => None,
        }),
        resolve: Box::new(move |dest| match dest {
            Destination::Position(pos) => Some(*pos),
            Destination::Location(loc) => introspector.position(*loc),
            _ => None,
        }),
    })
}

fn missing_cjk(frame: &Frame, depth: u8) -> bool {
    frame.items().any(|(_, item)| match item {
        FrameItem::Group(group) if depth < 96 => missing_cjk(&group.frame, depth + 1),
        FrameItem::Text(text) if !CATALOGUE.has_cjk => CJK.is_match(&text.text),
        FrameItem::Text(text) => text
            .glyphs
            .iter()
            .any(|g| g.id == 0 && text.text.get(g.range()).is_some_and(|s| CJK.is_match(s))),
        _ => false,
    })
}

// The rasteriser resizes each image to its full display resolution even for a small tile.
pub fn check_images(frame: &Frame, scale: f64) -> bool {
    fn visit(frame: &Frame, ts: Transform, scale: f64, depth: u8, remaining: &mut f64) -> bool {
        if depth > 96 {
            return false;
        }
        for (_, item) in frame.items() {
            match item {
                FrameItem::Group(g) => {
                    if !visit(
                        &g.frame,
                        ts.pre_concat(g.transform),
                        scale,
                        depth + 1,
                        remaining,
                    ) {
                        return false;
                    }
                }
                FrameItem::Image(image, size, _) => {
                    let ratio = image.width() / image.height();
                    let zoom = ts.sx.get().hypot(ts.ky.get()) * scale;
                    let w = (zoom * size.x.to_pt().max(size.y.to_pt() * ratio)).ceil();
                    let h = (w / ratio).ceil();
                    *remaining -= (image.width() * image.height()).max(w * h);
                    if !remaining.is_finite() || *remaining < 0.0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    }
    visit(frame, Transform::identity(), scale, 0, &mut 16_000_000.0)
}

// The link layer handles interaction separately from the drawing.
fn remove_links(frame: &mut Frame) {
    frame.retain(|item| match item {
        FrameItem::Link(..) => false,
        FrameItem::Group(group) => {
            remove_links(&mut group.frame);
            true
        }
        _ => true,
    });
}
