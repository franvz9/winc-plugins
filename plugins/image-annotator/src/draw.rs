//! Composite each mark once so overlapping samples share one opacity.

use crate::history::{Kind, Mark, Point};
use crate::lettering;
use crate::raster::Image;
use std::io::Write;
use winc_plugin::{Cancel, Fault, RpcError, io_fault};

/// An 8-bit coverage mask.
pub struct Mask {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

fn round_up(value: f64) -> i32 {
    if value >= 0.0 {
        (value + 0.5).floor() as i32
    } else {
        -((-value + 0.5).floor() as i32)
    }
}

fn round_down(value: f64) -> i32 {
    if value >= 0.0 {
        (value - 0.5).ceil() as i32
    } else {
        -((-value - 0.5).ceil() as i32)
    }
}

fn round_up_f32(value: f32) -> i32 {
    if value >= 0.0 {
        (value + 0.5).floor() as i32
    } else {
        -((-value + 0.5).floor() as i32)
    }
}

fn round_down_f32(value: f32) -> i32 {
    if value >= 0.0 {
        (value - 0.5).ceil() as i32
    } else {
        -((-value - 0.5).ceil() as i32)
    }
}

fn round_half_away(value: f32) -> f32 {
    value.round()
}

/// A polygon side with the inverse slope used to find its crossing of a scan line.
struct Edge {
    x0: i32,
    y0: i32,
    xmin: i32,
    xmax: i32,
    ymin: i32,
    ymax: i32,
    dx: f32,
}

impl Edge {
    fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        let dx = if y0 == y1 {
            0.0
        } else {
            (x1 - x0) as f32 / (y1 - y0) as f32
        };
        Self {
            x0,
            y0,
            xmin: x0.min(x1),
            xmax: x0.max(x1),
            ymin: y0.min(y1),
            ymax: y0.max(y1),
            dx,
        }
    }

    fn at(&self, y: i32) -> f32 {
        ((y - self.y0) as f32).mul_add(self.dx, self.x0 as f32)
    }
}

impl Mask {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            data: vec![0; width * height],
        }
    }

    fn point(&mut self, x: i32, y: i32) {
        if x >= 0 && (x as usize) < self.width && y >= 0 && (y as usize) < self.height {
            self.data[y as usize * self.width + x as usize] = 255;
        }
    }

    fn hline(&mut self, mut x0: i32, y: i32, mut x1: i32) {
        if y < 0 || y as usize >= self.height {
            return;
        }
        if x0 > x1 {
            std::mem::swap(&mut x0, &mut x1);
        }
        if x1 < 0 || x0 as i64 >= self.width as i64 {
            return;
        }
        let (x0, x1) = (
            x0.max(0) as usize,
            (x1 as i64).min(self.width as i64 - 1) as usize,
        );
        if x0 <= x1 {
            let row = y as usize * self.width;
            self.data[row + x0..=row + x1].fill(255);
        }
    }

    /// A one pixel line that omits its last pixel.
    fn line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32) {
        let (mut dx, xs) = if x1 < x0 { (x0 - x1, -1) } else { (x1 - x0, 1) };
        let (mut dy, ys) = if y1 < y0 { (y0 - y1, -1) } else { (y1 - y0, 1) };
        if dx == 0 {
            for _ in 0..dy {
                self.point(x0, y0);
                y0 += ys;
            }
        } else if dy == 0 {
            for _ in 0..dx {
                self.point(x0, y0);
                x0 += xs;
            }
        } else if dx > dy {
            let n = dx;
            dy += dy;
            let mut e = dy - dx;
            dx += dx;
            for _ in 0..n {
                self.point(x0, y0);
                if e >= 0 {
                    y0 += ys;
                    e -= dx;
                }
                e += dy;
                x0 += xs;
            }
        } else {
            let n = dy;
            dx += dx;
            let mut e = dx - dy;
            dy += dy;
            for _ in 0..n {
                self.point(x0, y0);
                if e >= 0 {
                    x0 += xs;
                    e -= dy;
                }
                e += dx;
                y0 += ys;
            }
        }
    }

    fn polygon(&mut self, edges: &[Edge]) {
        let mut table: Vec<&Edge> = Vec::new();
        let (mut ymin, mut ymax) = (self.height as i32 - 1, 0);
        for edge in edges {
            ymin = ymin.min(edge.ymin);
            ymax = ymax.max(edge.ymax);
            if edge.ymin == edge.ymax {
                self.hline(edge.xmin, edge.ymin, edge.xmax);
            } else {
                table.push(edge);
            }
        }
        ymin = ymin.max(0);
        ymax = ymax.min(self.height as i32);
        let mut xs: Vec<f32> = Vec::with_capacity(table.len() * 2);
        for y in ymin..=ymax {
            xs.clear();
            for (i, current) in table.iter().enumerate() {
                if y < current.ymin || y > current.ymax {
                    continue;
                }
                xs.push(current.at(y));
                if y == current.ymax && y < ymax {
                    let last = xs[xs.len() - 1];
                    xs.push(last);
                } else if (y == current.ymin || y == current.ymax) && current.dx != 0.0 {
                    for other in &table[..i] {
                        if (y != other.ymin && y != other.ymax) || other.dx == 0.0 {
                            continue;
                        }
                        let here = xs.len() - 1;
                        if round_half_away(xs[here]) != round_half_away(other.at(y)) {
                            continue;
                        }
                        let step = if y == current.ymax { -1 } else { 1 };
                        let near = current.at(y + step);
                        if other.ymin <= y + step && y + step <= other.ymax {
                            let far = other.at(y + step);
                            if xs[here] > near + 1.0 && xs[here] > far + 1.0 {
                                xs[here] = round_half_away(near.max(far)) + 1.0;
                            } else if xs[here] < near - 1.0 && xs[here] < far - 1.0 {
                                xs[here] = round_half_away(near.min(far)) - 1.0;
                            }
                            break;
                        }
                    }
                }
            }
            xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for pair in xs.chunks_exact(2) {
                self.hline(round_up_f32(pair[0]), y, round_down_f32(pair[1]));
            }
        }
    }

    fn wide_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, width: i64) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        if dx == 0 && dy == 0 {
            self.point(x0, y0);
            return;
        }
        let big = f64::from(dx).hypot(f64::from(dy));
        let small = (width - 1) as f64 / 2.0;
        let max = f64::from(round_up(small)) / big;
        let min = f64::from(round_down(small)) / big;
        let (fx, fy) = (f64::from(dx), f64::from(dy));
        let dxmin = round_down(min * fy);
        let dxmax = round_down(max * fy);
        let dymin = round_down(min * fx);
        let dymax = round_down(max * fx);
        let v = [
            (x0 - dxmin, y0 + dymax),
            (x1 - dxmin, y1 + dymax),
            (x1 + dxmax, y1 - dymin),
            (x0 + dxmax, y0 - dymin),
        ];
        let edges: Vec<Edge> = (0..4)
            .map(|i| Edge::new(v[i].0, v[i].1, v[(i + 1) % 4].0, v[(i + 1) % 4].1))
            .collect();
        self.polygon(&edges);
    }

    fn rectangle(&mut self, mut x0: i32, mut y0: i32, mut x1: i32, mut y1: i32, width: i32) {
        if y0 > y1 {
            std::mem::swap(&mut y0, &mut y1);
        }
        if x0 > x1 {
            std::mem::swap(&mut x0, &mut x1);
        }
        for i in 0..width.max(1) {
            self.hline(x0, y0 + i, x1);
            self.hline(x0, y1 - i, x1);
            self.line(x0 + i, y0 + width, x0 + i, y1 - width + 1);
            self.line(x1 - i, y0 + width, x1 - i, y1 - width + 1);
        }
    }

    /// An ellipse in the box, outlined `width` pixels thick or filled.
    fn ellipse(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, width: i32, fill: bool) {
        let (a, b) = (i64::from(x1) - i64::from(x0), i64::from(y1) - i64::from(y0));
        if a < 0 || b < 0 {
            return;
        }
        let width = if fill { a + b } else { i64::from(width) };
        if width < 1 {
            return;
        }
        let outer = arc(a, b);
        let inner = arc(a - 2 * (width - 1), b - 2 * (width - 1));
        let mut at = 0;
        let mut index = 0;
        let mut left = a % 2;
        let mut row = 0;
        while row < outer.len() {
            let (right, y) = (outer[row].0, outer[row].1);
            while row < outer.len() && outer[row].1 == y {
                row += 1;
            }
            while index < inner.len() && inner[index].1 <= y {
                left = inner[index].0;
                index += 1;
            }
            let near = if left == 0 { 2 } else { left };
            for sy in if y == 0 { vec![y] } else { vec![y, -y] } {
                let line = y0 + ((sy + b) / 2) as i32;
                if left > 0 || left < right {
                    self.hline(
                        x0 + ((near + a) / 2) as i32,
                        line,
                        x0 + ((right + a) / 2) as i32,
                    );
                }
                self.hline(
                    x0 + ((-right + a) / 2) as i32,
                    line,
                    x0 + ((-left + a) / 2) as i32,
                );
            }
            at += 1;
        }
        let _ = at;
    }
}

/// The points `(x, y)` of a quarter of an ellipse with half axes `a` and `b` in doubled pixel
/// units, from the right most point up to the top most.
fn arc(a: i64, b: i64) -> Vec<(i64, i64)> {
    if a < 0 || b < 0 {
        return Vec::new();
    }
    let (mut cx, mut cy) = (a, b % 2);
    let (ex, ey) = (a % 2, b);
    let (a2, b2) = (a * a, b * b);
    let delta = |x: i64, y: i64| (a2 * y * y + b2 * x * x - a2 * b2).abs();
    let mut points = vec![(cx, cy)];
    while (cx, cy) != (ex, ey) {
        let (mut nx, mut ny) = (cx, cy + 2);
        let mut best = delta(nx, ny);
        if cx > 1 {
            let diagonal = delta(cx - 2, cy + 2);
            if diagonal < best {
                (nx, ny, best) = (cx - 2, cy + 2, diagonal);
            }
            let left = delta(cx - 2, cy);
            if left < best {
                (nx, ny) = (cx - 2, cy);
            }
        }
        (cx, cy) = (nx, ny);
        points.push((cx, cy));
        if cy > ey {
            break;
        }
    }
    points
}

fn stroke(mask: &mut Mask, points: &[Point], width: f64, cancel: &Cancel) -> Result<(), RpcError> {
    let mut previous: Option<(f64, f64, i64)> = None;
    for &(x, y, pressure) in points {
        cancel.check()?;
        let diameter = 1.max((width * pressure.unwrap_or(1.0)).round_ties_even() as i64);
        if let Some((px, py, last)) = previous {
            let thick = ((diameter + last) as f64 / 2.0).round_ties_even() as i64;
            let (ix0, iy0, ix1, iy1) = (px as i32, py as i32, x as i32, y as i32);
            if thick <= 1 {
                mask.line(ix0, iy0, ix1, iy1);
                mask.point(ix1, iy1);
            } else {
                mask.wide_line(ix0, iy0, ix1, iy1, thick);
            }
        }
        if diameter > 1 {
            let radius = (diameter - 1) as f64 / 2.0;
            mask.ellipse(
                (x - radius) as i32,
                (y - radius) as i32,
                (x + radius) as i32,
                (y + radius) as i32,
                0,
                true,
            );
        } else {
            mask.point(x as i32, y as i32);
        }
        previous = Some((x, y, diameter));
    }
    Ok(())
}

fn paint(
    mask: &mut Mask,
    mark: &Mark,
    left: i64,
    top: i64,
    cancel: &Cancel,
) -> Result<(), RpcError> {
    let width = 1.max(mark.width.round_ties_even() as i64);
    if let Some([x, y, w, h]) = mark.rect {
        let (x, y) = (x - left as f64, y - top as f64);
        if mark.kind == Kind::Text {
            return lettering::draw(mask, mark, x, y, cancel);
        }
        let (x1, y1) = (x + (w - 1.0).max(0.0), y + (h - 1.0).max(0.0));
        let thick = width.min((w.min(h) / 2.0).ceil() as i64) as i32;
        let (bx0, by0, bx1, by1) = (x as i32, y as i32, x1 as i32, y1 as i32);
        if mark.kind == Kind::Rectangle {
            mask.rectangle(bx0, by0, bx1, by1, thick);
        } else {
            mask.ellipse(bx0, by0, bx1, by1, thick, false);
        }
        Ok(())
    } else {
        let points: Vec<Point> = mark
            .draw_points()?
            .into_iter()
            .map(|(x, y, p)| (x - left as f64, y - top as f64, p))
            .collect();
        stroke(mask, &points, mark.width, cancel)
    }
}

fn shift255(value: u32) -> u32 {
    ((value >> 8) + value) >> 8
}

/// Source over destination on non-premultiplied RGBA pixels.
fn composite(target: &mut [u8], colour: [u8; 3], alpha: u8) {
    if alpha == 0 {
        return;
    }
    let (src_a, dst_a) = (u32::from(alpha), u32::from(target[3]));
    let blend = dst_a * (255 - src_a);
    let out_a = src_a * 255 + blend;
    let first = src_a * 255 * 255 * 128 / out_a;
    let second = 255 * 128 - first;
    for c in 0..3 {
        let sum = u32::from(colour[c]) * first + u32::from(target[c]) * second;
        target[c] = (shift255(sum + (0x80 << 7)) >> 7) as u8;
    }
    target[3] = shift255(out_a + 0x80) as u8;
}

fn parse_colour(text: &str) -> [u8; 3] {
    let value = u32::from_str_radix(text.trim_start_matches('#'), 16).unwrap_or(0);
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

/// Draws `marks` onto a copy of `base` and writes the result as a PNG.
pub fn flatten(
    base: &Image,
    marks: &[std::sync::Arc<Mark>],
    output: &mut impl Write,
    cancel: &Cancel,
) -> Result<(), RpcError> {
    let mut result = base.rgba.clone();
    let stride = base.width as usize * 4;
    for mark in marks {
        cancel.check()?;
        let (left, top, right, bottom) = mark.extent(base.size())?;
        let (w, h) = (
            (right - left).max(0) as usize,
            (bottom - top).max(0) as usize,
        );
        let mut mask = Mask::new(w, h);
        paint(&mut mask, mark, left, top, cancel)?;
        let colour = parse_colour(&mark.colour);
        let table: Vec<u8> = (0..=255u32)
            .map(|v| {
                if mark.opacity == 1.0 {
                    v as u8
                } else {
                    (f64::from(v) * mark.opacity).round_ties_even() as u8
                }
            })
            .collect();
        for (row, line) in mask.data.chunks_exact(w.max(1)).enumerate() {
            let start = (top as usize + row) * stride + left as usize * 4;
            for (column, value) in line.iter().enumerate() {
                let at = start + column * 4;
                composite(&mut result[at..at + 4], colour, table[usize::from(*value)]);
            }
        }
    }
    cancel.check()?;
    encode(base, &result, output)
}

fn encode(base: &Image, pixels: &[u8], output: &mut impl Write) -> Result<(), RpcError> {
    let failed = |error: png::EncodingError| match error {
        png::EncodingError::IoError(error) => io_fault(&error),
        _ => RpcError::from(Fault::Failed),
    };
    let mut info = png::Info::with_size(base.width, base.height);
    info.color_type = png::ColorType::Rgba;
    info.bit_depth = png::BitDepth::Eight;
    info.pixel_dims = base.density.map(|(x, y)| png::PixelDimensions {
        xppu: x,
        yppu: y,
        unit: png::Unit::Meter,
    });
    info.icc_profile = base.icc.as_deref().map(std::borrow::Cow::Borrowed);
    let mut encoder = png::Encoder::with_info(output, info).map_err(failed)?;
    encoder.set_compression(png::Compression::Balanced);
    encoder.set_filter(png::Filter::Adaptive);
    let mut writer = encoder.write_header().map_err(failed)?;
    writer.write_image_data(pixels).map_err(failed)?;
    writer.finish().map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(mask: &Mask) -> Vec<String> {
        mask.data
            .chunks(mask.width)
            .map(|row| {
                row.iter()
                    .map(|v| if *v == 0 { '.' } else { '#' })
                    .collect()
            })
            .collect()
    }

    fn check(mask: &Mask, expected: &[&str]) {
        assert_eq!(rows(mask), expected);
    }

    #[test]
    fn filled_and_outlined_ellipses_cover_the_expected_pixels() {
        let mut mask = Mask::new(11, 9);
        mask.ellipse(1, 1, 9, 7, 0, true);
        check(
            &mask,
            &[
                "...........",
                "...#####...",
                "..#######..",
                ".#########.",
                ".#########.",
                ".#########.",
                "..#######..",
                "...#####...",
                "...........",
            ],
        );
        let mut mask = Mask::new(16, 10);
        mask.ellipse(1, 1, 14, 8, 2, false);
        check(
            &mask,
            &[
                "................",
                ".....######.....",
                "...##########...",
                "..###......###..",
                ".##..........##.",
                ".##..........##.",
                "..###......###..",
                "...##########...",
                ".....######.....",
                "................",
            ],
        );
        let mut mask = Mask::new(5, 11);
        mask.ellipse(1, 1, 3, 9, 1, false);
        check(
            &mask,
            &[
                ".....", "..#..", "..#..", ".#.#.", ".#.#.", ".#.#.", ".#.#.", ".#.#.", "..#..",
                "..#..", ".....",
            ],
        );
    }

    #[test]
    fn lines_cover_the_expected_pixels() {
        let mut mask = Mask::new(14, 8);
        mask.line(0, 0, 12, 5);
        mask.point(12, 5);
        check(
            &mask,
            &[
                "##............",
                "..##..........",
                "....##........",
                "......###.....",
                ".........##...",
                "...........##.",
                "..............",
                "..............",
            ],
        );
        let mut mask = Mask::new(20, 14);
        mask.wide_line(2, 2, 17, 10, 5);
        check(
            &mask,
            &[
                "...#................",
                "...###..............",
                "..######............",
                "..########..........",
                ".##########.........",
                "...##########.......",
                ".....##########.....",
                ".......##########...",
                ".........##########.",
                "..........########..",
                "............######..",
                "..............###...",
                "................#...",
                "....................",
            ],
        );
    }

    #[test]
    fn marks_blend_over_transparent_and_opaque_pixels() {
        let mut pixel = [10, 20, 30, 255];
        composite(&mut pixel, [255, 0, 0], 128);
        assert_eq!(pixel, [133, 10, 15, 255]);
        let mut pixel = [0, 0, 0, 0];
        composite(&mut pixel, [200, 100, 50], 128);
        assert_eq!(pixel, [200, 100, 50, 128]);
        let mut pixel = [1, 2, 3, 4];
        composite(&mut pixel, [9, 9, 9], 0);
        assert_eq!(pixel, [1, 2, 3, 4]);
    }
}
