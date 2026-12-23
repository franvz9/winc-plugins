use crate::engine::Snapshot;
use std::collections::BTreeMap;
use typst::foundations::{Str, Value};
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Dir, Frame, FrameItem, Point, Transform};
use typst::model::Destination;
use typst::syntax::Span;
use typst::text::TextItem;

pub type Quad = [f64; 8];

pub struct Run {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub rtl: bool,
    pub quad: Quad,
    pub clusters: Vec<(usize, f64, f64)>,
}

pub enum Target {
    Url(String),
    Page(PagedPosition),
}
pub struct Link {
    pub quad: Quad,
    pub target: Target,
}

#[derive(Default)]
pub struct Layer {
    pub text: String,
    pub runs: Vec<Run>,
    pub links: Vec<Link>,
    count: usize,
    glyphs: usize,
    baseline: Option<Point>,
    continuation: Option<(Span, u16)>,
    line: usize,
}

fn corners(ts: Transform, top: Abs, bottom: Abs, width: Abs) -> Option<Quad> {
    let z = Abs::zero();
    let mut out = [0.0; 8];
    for (pair, (x, y)) in out.as_chunks_mut::<2>().0.iter_mut().zip([
        (z, top),
        (width, top),
        (width, bottom),
        (z, bottom),
    ]) {
        let p = Point::new(x, y).transform(ts);
        pair[0] = p.x.to_pt();
        pair[1] = p.y.to_pt();
    }
    out.iter().all(|v| v.is_finite()).then_some(out)
}

impl Layer {
    pub fn extract(doc: &Snapshot, index: usize) -> Option<Self> {
        let mut layer = Self::default();
        layer.walk(doc, &doc.pages.get(index)?.frame, Transform::identity(), 0)?;
        layer.join_graphemes()?;
        Some(layer)
    }

    // A font or style change can split a grapheme across shaped runs.
    // Extend its first cluster through the last scalar, retaining ligatures.
    fn join_graphemes(&mut self) -> Option<()> {
        if self.text.is_ascii() {
            return Some(());
        }
        let mut bounds = Vec::with_capacity(self.count + 1);
        bounds.push(0);
        for part in Str::from(self.text.as_str()).clusters().iter() {
            let Value::Str(s) = part else { return None };
            let n = s.as_str().chars().count();
            let end = bounds.len() - 1 + n;
            bounds.resize(end + 1, end);
        }
        self.runs.retain_mut(|run| {
            run.start = bounds[run.start];
            run.end = bounds[run.end];
            let mut kept = 0;
            for i in 0..run.clusters.len() {
                let (end, left, right) = run.clusters[i];
                if end <= run.start {
                    continue;
                }
                if kept > 0 && end <= run.clusters[kept - 1].0 {
                    let last = &mut run.clusters[kept - 1];
                    last.1 = last.1.min(left);
                    last.2 = last.2.max(right);
                } else {
                    run.clusters[kept] = (bounds[end], left, right);
                    kept += 1;
                }
            }
            run.clusters.truncate(kept);
            kept != 0
        });
        Some(())
    }

    fn walk(&mut self, doc: &Snapshot, frame: &Frame, ts: Transform, depth: usize) -> Option<()> {
        if depth > 96 {
            return None;
        }
        for (pos, item) in frame.items() {
            let here = ts.pre_concat(Transform::translate(pos.x, pos.y));
            match item {
                FrameItem::Group(group) => {
                    self.walk(
                        doc,
                        &group.frame,
                        here.pre_concat(group.transform),
                        depth + 1,
                    )?;
                }
                FrameItem::Text(item) if !item.text.is_empty() => self.append(item, here)?,
                FrameItem::Link(dest, size) => {
                    if self.links.len() >= 4096 {
                        return None;
                    }
                    let target = if let Destination::Url(url) = dest {
                        if url.chars().count() > 2048
                            || url.chars().any(char::is_control)
                            || !["https://", "http://", "mailto:"]
                                .iter()
                                .any(|scheme| url.starts_with(scheme))
                        {
                            continue;
                        }
                        Target::Url(url.as_str().to_owned())
                    } else if let Some(pos) = (doc.resolve)(dest) {
                        Target::Page(pos)
                    } else {
                        continue;
                    };
                    self.links.push(Link {
                        quad: corners(here, Abs::zero(), size.y, size.x)?,
                        target,
                    });
                }
                _ => {}
            }
        }
        Some(())
    }

    fn append(&mut self, item: &TextItem, ts: Transform) -> Option<()> {
        self.glyphs += item.glyphs.len();
        if self.glyphs > 65536 {
            return None;
        }
        let base = Point::zero().transform(ts);
        if self
            .baseline
            .is_some_and(|p| (p.y - base.y).abs() > item.size * 0.5)
        {
            // A visual wrap within one source span adds no logical separator.
            let wrapped = item
                .glyphs
                .first()
                .is_some_and(|g| Some(g.span) == self.continuation);
            if !wrapped {
                self.text.push('\n');
                self.count += 1;
            }
            self.line += 1;
        }
        self.continuation = item.glyphs.last().and_then(|g| {
            let (span, offset) = g.span;
            span.id()?;
            let end = offset.checked_add(g.range.end.checked_sub(g.range.start)?)?;
            Some((span, end))
        });
        self.baseline = Some(base);
        if self.text.len() + item.text.len() > 262144 {
            return None;
        }
        let start = self.count;
        self.text.push_str(&item.text);
        self.count += item.text.chars().count();
        let metrics = item.font.metrics();
        let top = -metrics.ascender.at(item.size);
        let bottom = -metrics.descender.at(item.size);
        let quad = corners(ts, top, bottom, item.width())?;
        let factor = ts.sx.get().hypot(ts.ky.get());
        let mut groups = BTreeMap::new();
        let mut x = 0.0;
        for glyph in &item.glyphs {
            let end = x + glyph.x_advance.at(item.size).to_pt() * factor;
            if !end.is_finite() {
                return None;
            }
            let range = glyph.range();
            item.text.get(range.clone())?;
            let group = groups.entry(range.start).or_insert((range.end, x, end));
            group.0 = group.0.max(range.end);
            group.2 = end;
            x = end;
        }
        let rtl = match (item.glyphs.first(), item.glyphs.last()) {
            (Some(a), Some(b)) if a.range.start != b.range.start => a.range.start > b.range.start,
            _ => item.lang.dir() == Dir::RTL,
        };
        let mut clusters = vec![];
        let (mut byte, mut scalar) = (0, start);
        for (_, (end, left, right)) in groups {
            if end <= byte {
                continue;
            }
            scalar += item.text.get(byte..end)?.chars().count();
            byte = end;
            clusters.push((scalar, left.min(right), left.max(right)));
        }
        if let Some(last) = clusters.last_mut() {
            last.0 = self.count;
            self.runs.push(Run {
                start,
                end: self.count,
                line: self.line,
                rtl,
                quad,
                clusters,
            });
        }
        Some(())
    }
}

impl Link {
    pub fn range(&self, runs: &[Run]) -> Option<(usize, usize)> {
        let q = self.quad;
        let (ax, ay, bx, by) = (q[2] - q[0], q[3] - q[1], q[6] - q[0], q[7] - q[1]);
        let det = ax * by - ay * bx;
        let mut inside = runs.iter().filter(|r| {
            let x = (r.quad[0] + r.quad[4]) / 2.0 - q[0];
            let y = (r.quad[1] + r.quad[5]) / 2.0 - q[1];
            (0.0..=1.0).contains(&((x * by - y * bx) / det))
                && (0.0..=1.0).contains(&((y * ax - x * ay) / det))
        });
        let first = inside.next()?;
        Some((first.start, inside.next_back().unwrap_or(first).end))
    }
}
