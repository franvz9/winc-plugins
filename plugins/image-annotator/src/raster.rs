//! Decode a bounded static PNG and sample regions in oriented pixel coordinates.

use crate::history::MIB;
use png::{BitDepth, ColorType, Transformations};
use std::io::Cursor;
use winc_plugin::{Cancel, Fault, RpcError};

const PIXELS: u64 = 16 * MIB;
const SIDE: u32 = 32768;
const FILTER_BITS: u32 = 22;

pub fn malformed() -> RpcError {
    RpcError::new(Fault::Failed.code(), "malformed")
}

fn unsupported() -> RpcError {
    RpcError::new(Fault::Failed.code(), "format")
}

/// A decoded image with the metadata a saved copy keeps.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub icc: Option<Vec<u8>>,
    /// Pixels per metre along both axes.
    pub density: Option<(u32, u32)>,
}

impl Image {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

struct Layout {
    width: u32,
    height: u32,
    exif: Option<Vec<u8>>,
}

fn be32(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Checks lengths and checksums of every chunk before the decoder allocates for any of them.
fn inspect(data: &[u8], available: u64, cancel: &Cancel) -> Result<Layout, RpcError> {
    if data.len() < 33 || data[..16] != *b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" {
        return Err(malformed());
    }
    let (width, height, depth) = (be32(data, 16), be32(data, 20), data[24]);
    if width == 0 || height == 0 {
        return Err(malformed());
    }
    if width.max(height) > SIDE || u64::from(width) * u64::from(height) > PIXELS.min(available) {
        return Err(Fault::Limit.into());
    }
    if depth > 8 {
        return Err(unsupported());
    }
    let (mut at, mut extra, mut exif) = (8usize, 0u64, None);
    for index in 0..65536 {
        cancel.check()?;
        if at + 8 > data.len() {
            return Err(malformed());
        }
        let (length, kind) = (be32(data, at), &data[at + 4..at + 8]);
        if matches!(kind, b"acTL" | b"fcTL" | b"fdAT") {
            return Err(unsupported());
        }
        if (kind == b"IHDR" && index > 0) || (kind == b"IEND" && length > 0) {
            return Err(malformed());
        }
        if u64::from(length) > 72 * MIB {
            return Err(Fault::Limit.into());
        }
        if kind != b"IDAT" {
            extra += u64::from(length);
            if extra > 4 * MIB {
                return Err(Fault::Limit.into());
            }
        }
        let body = at + 8;
        let end = body + length as usize;
        if end + 4 > data.len() {
            return Err(malformed());
        }
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(kind);
        for block in data[body..end].chunks(MIB as usize) {
            cancel.check()?;
            hasher.update(block);
        }
        if data[end..end + 4] != hasher.finalize().to_be_bytes() {
            return Err(malformed());
        }
        if kind == b"eXIf" {
            exif = Some(data[body..end].to_vec());
        }
        at = end + 4;
        if kind == b"IEND" {
            if at < data.len() {
                return Err(malformed());
            }
            return Ok(Layout {
                width,
                height,
                exif,
            });
        }
    }
    Err(Fault::Limit.into())
}

/// The image orientation of an Exif block, 1 when it names none.
fn orientation(block: &[u8]) -> Result<u32, RpcError> {
    let mut data = block;
    while let Some(rest) = data.strip_prefix(b"Exif\0\0") {
        data = rest;
    }
    if data.is_empty() {
        return Ok(1);
    }
    let little = match data.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") if data.len() >= 8 => false,
        _ => return Err(malformed()),
    };
    if data.len() < 8 {
        return Err(malformed());
    }
    let short = |at: usize| {
        let pair = [*data.get(at)?, *data.get(at + 1)?];
        Some(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let long = |at: usize| {
        let quad = [
            *data.get(at)?,
            *data.get(at + 1)?,
            *data.get(at + 2)?,
            *data.get(at + 3)?,
        ];
        Some(if little {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    };
    let Some(first) = long(4) else { return Ok(1) };
    let first = first as usize;
    let Some(count) = short(first) else {
        return Ok(1);
    };
    for entry in 0..count as usize {
        let at = first + 2 + entry * 12;
        let (Some(tag), Some(kind), Some(values)) = (short(at), short(at + 2), long(at + 4)) else {
            return Ok(1);
        };
        if tag == 0x0112 && values == 1 {
            return Ok(match kind {
                1 | 6 => data.get(at + 8).map_or(1, |v| u32::from(*v)),
                3 | 8 => short(at + 8).map_or(1, u32::from),
                4 | 9 => long(at + 8).unwrap_or(1),
                _ => 1,
            });
        }
    }
    Ok(1)
}

/// The Exif block of a raw profile held in a text chunk.
fn raw_profile(info: &png::Info) -> Result<Option<Vec<u8>>, RpcError> {
    const KEY: &str = "Raw profile type exif";
    let mut text = None;
    for chunk in &info.uncompressed_latin1_text {
        if chunk.keyword == KEY {
            text = Some(chunk.text.clone());
        }
    }
    for chunk in &info.compressed_latin1_text {
        if chunk.keyword == KEY {
            text = Some(chunk.get_text().map_err(|_| malformed())?);
        }
    }
    for chunk in &info.utf8_text {
        if chunk.keyword == KEY {
            text = Some(chunk.get_text().map_err(|_| malformed())?);
        }
    }
    let Some(text) = text else { return Ok(None) };
    let digits: String = text.split('\n').skip(3).collect();
    if !digits.len().is_multiple_of(2) {
        return Err(malformed());
    }
    let mut bytes = Vec::with_capacity(digits.len() / 2);
    for pair in digits.as_bytes().chunks(2) {
        let pair = std::str::from_utf8(pair).map_err(|_| malformed())?;
        bytes.push(u8::from_str_radix(pair, 16).map_err(|_| malformed())?);
    }
    Ok(Some(bytes))
}

fn convert_row(color: ColorType, opaque: bool, source: &[u8], target: &mut [u8]) {
    match color {
        ColorType::Rgba => target.copy_from_slice(&source[..target.len()]),
        ColorType::Rgb => {
            for (out, pixel) in target.chunks_exact_mut(4).zip(source.chunks_exact(3)) {
                out[..3].copy_from_slice(pixel);
                out[3] = 255;
            }
        }
        ColorType::GrayscaleAlpha => {
            for (out, pixel) in target.chunks_exact_mut(4).zip(source.chunks_exact(2)) {
                out.copy_from_slice(&[
                    pixel[0],
                    pixel[0],
                    pixel[0],
                    if opaque { 255 } else { pixel[1] },
                ]);
            }
        }
        _ => {
            for (out, gray) in target.chunks_exact_mut(4).zip(source) {
                out.copy_from_slice(&[*gray, *gray, *gray, 255]);
            }
        }
    }
}

pub fn decode(data: &[u8], available: u64, cancel: &Cancel) -> Result<Image, RpcError> {
    let layout = inspect(data, available, cancel)?;
    let limits = png::Limits { bytes: 128 << 20 };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(data), limits);
    decoder.set_transformations(Transformations::EXPAND);
    decoder.ignore_checksums(false);
    let mut reader = decoder.read_info().map_err(|_| malformed())?;
    let (width, height) = reader.info().size();
    if (width, height) != (layout.width, layout.height) {
        return Err(malformed());
    }
    let (color, depth) = reader.output_color_type();
    if depth != BitDepth::Eight {
        return Err(malformed());
    }
    // A transparent gray value is honoured only for a value of zero in shallow images.
    let shallow = matches!(reader.info().bit_depth, BitDepth::Two | BitDepth::Four);
    let key = reader
        .info()
        .trns
        .as_ref()
        .map(|t| t.iter().any(|b| *b != 0));
    let opaque = shallow && key == Some(true);
    let row = width as usize * 4;
    let mut rgba = vec![0u8; row * height as usize];
    if reader.info().interlaced {
        let mut buffer = vec![0u8; reader.output_buffer_size().ok_or_else(malformed)?];
        reader.next_frame(&mut buffer).map_err(|_| malformed())?;
        let line = reader.output_line_size(width).ok_or_else(malformed)?;
        for (target, source) in rgba.chunks_exact_mut(row).zip(buffer.chunks_exact(line)) {
            cancel.check()?;
            convert_row(color, opaque, source, target);
        }
    } else {
        for target in rgba.chunks_exact_mut(row) {
            cancel.check()?;
            let source = reader
                .next_row()
                .map_err(|_| malformed())?
                .ok_or_else(malformed)?;
            convert_row(color, opaque, source.data(), target);
        }
    }
    reader.finish().map_err(|_| malformed())?;
    cancel.check()?;
    let info = reader.info();
    let block = match layout.exif {
        Some(block) => Some(block),
        None => raw_profile(info)?,
    };
    let orient = block.map_or(Ok(1), |block| orientation(&block))?;
    let density = info
        .pixel_dims
        .filter(|d| d.unit == png::Unit::Meter)
        .map(|d| (d.xppu, d.yppu));
    let icc = info
        .icc_profile
        .as_ref()
        .filter(|p| !p.is_empty())
        .map(|p| p.to_vec());
    let mut image = Image {
        width,
        height,
        rgba,
        icc,
        density,
    };
    transpose(&mut image, orient);
    Ok(image)
}

/// Applies the orientation of an Exif block so the pixels are upright.
fn transpose(image: &mut Image, orientation: u32) {
    let (w, h) = (image.width as usize, image.height as usize);
    let at = |x: usize, y: usize| (y * w + x) * 4;
    match orientation {
        2 => {
            for y in 0..h {
                for x in 0..w / 2 {
                    for c in 0..4 {
                        image.rgba.swap(at(x, y) + c, at(w - 1 - x, y) + c);
                    }
                }
            }
        }
        3 => {
            let pixels: &mut [[u8; 4]] = as_pixels(&mut image.rgba);
            pixels.reverse();
        }
        4 => {
            let row = w * 4;
            for y in 0..h / 2 {
                let (top, bottom) = image.rgba.split_at_mut((h - 1 - y) * row);
                top[y * row..(y + 1) * row].swap_with_slice(&mut bottom[..row]);
            }
        }
        5..=8 => {
            let mut out = vec![0u8; image.rgba.len()];
            // The destination of source pixel (x, y) in an image of height w and width h.
            let place = |x: usize, y: usize| match orientation {
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                _ => (y, w - 1 - x),
            };
            for y in 0..h {
                for x in 0..w {
                    let (dx, dy) = place(x, y);
                    let to = (dy * h + dx) * 4;
                    out[to..to + 4].copy_from_slice(&image.rgba[at(x, y)..at(x, y) + 4]);
                }
            }
            image.rgba = out;
            std::mem::swap(&mut image.width, &mut image.height);
        }
        _ => {}
    }
}

fn as_pixels(bytes: &mut [u8]) -> &mut [[u8; 4]] {
    bytes.as_chunks_mut::<4>().0
}

fn muldiv255(a: u32, b: u32) -> u32 {
    let tmp = a * b + 128;
    ((tmp >> 8) + tmp) >> 8
}

/// Convolution weights of one axis in fixed point, with the source range of each output.
struct Weights {
    size: usize,
    taps: Vec<i32>,
    bounds: Vec<(usize, usize)>,
}

fn bicubic(x: f64) -> f64 {
    const A: f64 = -0.5;
    let x = x.abs();
    if x < 1.0 {
        ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0
    } else if x < 2.0 {
        (((x - 5.0) * x + 8.0) * x - 4.0) * A
    } else {
        0.0
    }
}

fn weights(input: usize, in0: f32, in1: f32, output: usize) -> Weights {
    let scale = f64::from(in1 - in0) / output as f64;
    let filter = scale.max(1.0);
    let support = 2.0 * filter;
    let size = support.ceil() as usize * 2 + 1;
    let mut taps = vec![0i32; output * size];
    let mut bounds = Vec::with_capacity(output);
    let mut real = vec![0f64; size];
    for out in 0..output {
        let center = f64::from(in0) + (out as f64 + 0.5) * scale;
        let min = ((center - support + 0.5) as i32).max(0);
        let max = ((center + support + 0.5) as i32).min(input as i32) - min;
        let mut total = 0.0;
        real.fill(0.0);
        for x in 0..max.max(0) as usize {
            let w = bicubic((x as f64 + f64::from(min) - center + 0.5) / filter);
            real[x] = w;
            total += w;
        }
        for (x, w) in real.iter().enumerate().take(max.max(0) as usize) {
            let w = if total != 0.0 { w / total } else { *w };
            let fixed = w * f64::from(1u32 << FILTER_BITS);
            taps[out * size + x] = if w < 0.0 {
                (-0.5 + fixed) as i32
            } else {
                (0.5 + fixed) as i32
            };
        }
        bounds.push((min as usize, max.max(0) as usize));
    }
    Weights { size, taps, bounds }
}

fn clip(sum: i32) -> u8 {
    (sum >> FILTER_BITS).clamp(0, 255) as u8
}

fn premultiply(row: &[u8], out: &mut [u8]) {
    for (to, from) in out.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
        let alpha = u32::from(from[3]);
        for c in 0..3 {
            to[c] = muldiv255(u32::from(from[c]), alpha) as u8;
        }
        to[3] = from[3];
    }
}

fn unpremultiply(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for c in 0..3 {
                pixel[c] = ((255 * u32::from(pixel[c])) / alpha).min(255) as u8;
            }
        }
    }
}

/// Resamples the source rectangle `(left, top, right, bottom)` of `image` to `out_w` by `out_h`
/// pixels with a bicubic filter on premultiplied colour. `box_` is the sampled area relative to
/// the rectangle's corner. The pass that shrinks the image more runs first.
fn resize(
    image: &Image,
    area: (usize, usize, usize, usize),
    box_: [f32; 4],
    out_w: usize,
    out_h: usize,
    cancel: &Cancel,
) -> Result<Vec<u8>, RpcError> {
    let (left, top, right, bottom) = area;
    let (part_w, part_h) = (right - left, bottom - top);
    let horizontal = weights(part_w, box_[0], box_[2], out_w);
    let vertical = weights(part_h, box_[1], box_[3], out_h);
    let shrink_w = part_w as i64 - out_w as i64;
    let shrink_h = part_h as i64 - out_h as i64;
    let mut out = if shrink_h > 0 && shrink_h > 2 * shrink_w {
        vertical_first(image, area, &horizontal, &vertical, out_w, out_h, cancel)?
    } else {
        horizontal_first(image, area, &horizontal, &vertical, out_w, out_h, cancel)?
    };
    unpremultiply(&mut out);
    Ok(out)
}

/// One output pixel of a horizontal pass: the taps weigh the pixels of `line` from `min` on.
fn horizontal_pixel(line: &[u8], min: usize, taps: &[i32]) -> [u8; 4] {
    let mut sum = [1i32 << (FILTER_BITS - 1); 4];
    for (source, tap) in line[min * 4..].chunks_exact(4).zip(taps) {
        for c in 0..4 {
            sum[c] += i32::from(source[c]) * tap;
        }
    }
    sum.map(clip)
}

/// One output row of a vertical pass over rows of `stride` bytes that start at `rows`.
fn vertical_row(rows: &[u8], stride: usize, width: usize, taps: &[i32], out: &mut [u8]) {
    let mut sum = vec![1i32 << (FILTER_BITS - 1); width];
    for (row, tap) in rows.chunks_exact(stride).zip(taps) {
        for (total, value) in sum.iter_mut().zip(&row[..width]) {
            *total += i32::from(*value) * tap;
        }
    }
    for (target, total) in out.iter_mut().zip(sum) {
        *target = clip(total);
    }
}

fn horizontal_first(
    image: &Image,
    area: (usize, usize, usize, usize),
    horizontal: &Weights,
    vertical: &Weights,
    out_w: usize,
    out_h: usize,
    cancel: &Cancel,
) -> Result<Vec<u8>, RpcError> {
    let (left, top, right, _) = area;
    let part_w = right - left;
    let first = vertical.bounds[0].0;
    let last = vertical.bounds[out_h - 1].0 + vertical.bounds[out_h - 1].1;
    let mut middle = vec![0u8; out_w * 4 * last.saturating_sub(first)];
    let mut line = vec![0u8; part_w * 4];
    let stride = image.width as usize * 4;
    for (index, target) in middle.chunks_exact_mut(out_w * 4).enumerate() {
        cancel.check()?;
        let start = (top + first + index) * stride + left * 4;
        premultiply(&image.rgba[start..start + part_w * 4], &mut line);
        for (x, pixel) in target.chunks_exact_mut(4).enumerate() {
            let (min, count) = horizontal.bounds[x];
            let taps = &horizontal.taps[x * horizontal.size..x * horizontal.size + count];
            pixel.copy_from_slice(&horizontal_pixel(&line, min, taps));
        }
    }
    let mut out = vec![0u8; out_w * out_h * 4];
    for (y, target) in out.chunks_exact_mut(out_w * 4).enumerate() {
        cancel.check()?;
        let (min, count) = vertical.bounds[y];
        let taps = &vertical.taps[y * vertical.size..y * vertical.size + count];
        let rows = &middle[(min - first) * out_w * 4..];
        vertical_row(rows, out_w * 4, out_w * 4, taps, target);
    }
    Ok(out)
}

fn vertical_first(
    image: &Image,
    area: (usize, usize, usize, usize),
    horizontal: &Weights,
    vertical: &Weights,
    out_w: usize,
    out_h: usize,
    cancel: &Cancel,
) -> Result<Vec<u8>, RpcError> {
    let (left, top, _, _) = area;
    let (first_row, last_row) = (
        vertical.bounds[0].0,
        vertical.bounds[out_h - 1].0 + vertical.bounds[out_h - 1].1,
    );
    let first_col = horizontal.bounds[0].0;
    let last_col = horizontal.bounds[out_w - 1].0 + horizontal.bounds[out_w - 1].1;
    let cols = last_col.saturating_sub(first_col).max(1);
    let stride = image.width as usize * 4;
    let mut source = vec![0u8; cols * 4 * last_row.saturating_sub(first_row)];
    for (index, target) in source.chunks_exact_mut(cols * 4).enumerate() {
        cancel.check()?;
        let start = (top + first_row + index) * stride + (left + first_col) * 4;
        premultiply(&image.rgba[start..start + cols * 4], target);
    }
    let mut middle = vec![0u8; cols * 4 * out_h];
    for (y, target) in middle.chunks_exact_mut(cols * 4).enumerate() {
        cancel.check()?;
        let (min, count) = vertical.bounds[y];
        let taps = &vertical.taps[y * vertical.size..y * vertical.size + count];
        let rows = &source[(min - first_row) * cols * 4..];
        vertical_row(rows, cols * 4, cols * 4, taps, target);
    }
    drop(source);
    let mut out = vec![0u8; out_w * out_h * 4];
    for (y, target) in out.chunks_exact_mut(out_w * 4).enumerate() {
        cancel.check()?;
        let row = &middle[y * cols * 4..(y + 1) * cols * 4];
        for (x, pixel) in target.chunks_exact_mut(4).enumerate() {
            let (min, count) = horizontal.bounds[x];
            let taps = &horizontal.taps[x * horizontal.size..x * horizontal.size + count];
            pixel.copy_from_slice(&horizontal_pixel(row, min - first_col, taps));
        }
    }
    Ok(out)
}

/// The pixels of `region` `(x, y, width, height)` of the image drawn at `size`.
pub fn tile(
    image: &Image,
    size: (u64, u64),
    region: (u32, u32, u32, u32),
    cancel: &Cancel,
) -> Result<Vec<u8>, RpcError> {
    let (x, y, width, height) = (
        region.0 as usize,
        region.1 as usize,
        region.2 as usize,
        region.3 as usize,
    );
    let stride = image.width as usize * 4;
    if size == (u64::from(image.width), u64::from(image.height)) {
        let mut out = Vec::with_capacity(width * height * 4);
        for row in y..y + height {
            out.extend_from_slice(
                &image.rgba[row * stride + x * 4..row * stride + (x + width) * 4],
            );
        }
        return Ok(out);
    }
    let sx = f64::from(image.width) / size.0 as f64;
    let sy = f64::from(image.height) / size.1 as f64;
    // The full filter support is cropped before colour is premultiplied.
    let left = (x as f64 * sx - 2.0 * sx.max(1.0)).floor().max(0.0);
    let top = (y as f64 * sy - 2.0 * sy.max(1.0)).floor().max(0.0);
    let right = (((x + width) as f64 * sx + 2.0 * sx.max(1.0)).ceil()).min(f64::from(image.width));
    let bottom =
        (((y + height) as f64 * sy + 2.0 * sy.max(1.0)).ceil()).min(f64::from(image.height));
    let sample = [
        x as f64 * sx - left,
        y as f64 * sy - top,
        right.min((x + width) as f64 * sx) - left,
        bottom.min((y + height) as f64 * sy) - top,
    ];
    if sample[2] - sample[0] < 0.0 || sample[3] - sample[1] < 0.0 {
        return Err(Fault::Invalid.into());
    }
    let area = (left as usize, top as usize, right as usize, bottom as usize);
    resize(image, area, sample.map(|v| v as f32), width, height, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(kind);
        hasher.update(body);
        out.extend_from_slice(&hasher.finalize().to_be_bytes());
        out
    }

    fn deflate(raw: &[u8]) -> Vec<u8> {
        // Stored blocks keep the fixture independent of the encoder.
        let mut out = vec![0x78, 0x01];
        let (mut a, mut b) = (1u32, 0u32);
        for byte in raw {
            a = (a + u32::from(*byte)) % 65521;
            b = (b + a) % 65521;
        }
        let mut blocks = raw.chunks(65535).peekable();
        while let Some(block) = blocks.next() {
            out.push(u8::from(blocks.peek().is_none()));
            out.extend_from_slice(&(block.len() as u16).to_le_bytes());
            out.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
            out.extend_from_slice(block);
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    /// A non-interlaced PNG whose rows are given without filter bytes.
    fn png(
        width: u32,
        height: u32,
        depth: u8,
        color: u8,
        rows: &[&[u8]],
        before: &[Vec<u8>],
        after: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut header = width.to_be_bytes().to_vec();
        header.extend_from_slice(&height.to_be_bytes());
        header.extend_from_slice(&[depth, color, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(chunk(b"IHDR", &header));
        for item in before {
            out.extend_from_slice(item);
        }
        let raw: Vec<u8> = rows
            .iter()
            .flat_map(|r| std::iter::once(0u8).chain(r.iter().copied()))
            .collect();
        out.extend(chunk(b"IDAT", &deflate(&raw)));
        for item in after {
            out.extend_from_slice(item);
        }
        out.extend(chunk(b"IEND", b""));
        out
    }

    fn open(data: &[u8]) -> Result<Image, RpcError> {
        decode(data, PIXELS, &Cancel::default())
    }

    fn tiff(orientation: u16) -> Vec<u8> {
        let mut out = b"II*\0".to_vec();
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0x0112u16.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&orientation.to_le_bytes());
        out.extend_from_slice(&[0; 6]);
        out
    }

    #[test]
    fn palette_and_gray_pixels_expand_to_rgba() {
        let palette = chunk(b"PLTE", &[255, 0, 0, 0, 255, 0]);
        let trns = chunk(b"tRNS", &[100]);
        let image = open(&png(2, 1, 8, 3, &[&[0, 1]], &[palette, trns], &[])).unwrap();
        assert_eq!(image.rgba, [255, 0, 0, 100, 0, 255, 0, 255]);
        let image = open(&png(2, 1, 8, 0, &[&[7, 200]], &[], &[])).unwrap();
        assert_eq!(image.rgba, [7, 7, 7, 255, 200, 200, 200, 255]);
    }

    #[test]
    fn exif_orientation_turns_the_pixels_upright() {
        let exif = chunk(b"eXIf", &tiff(6));
        let rows: [&[u8]; 2] = [
            &[1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255],
            &[4, 4, 4, 255, 5, 5, 5, 255, 6, 6, 6, 255],
        ];
        let image = open(&png(3, 2, 8, 6, &rows, &[], &[exif])).unwrap();
        assert_eq!(image.size(), (2, 3));
        let firsts: Vec<u8> = image.rgba.chunks(4).map(|p| p[0]).collect();
        assert_eq!(firsts, [4, 1, 5, 2, 6, 3]);
        let broken = chunk(b"eXIf", b"not a tiff");
        assert!(open(&png(3, 2, 8, 6, &rows, &[broken], &[])).is_err());
    }

    #[test]
    fn damaged_deep_animated_and_oversized_files_are_refused() {
        let row: &[u8] = &[1, 2, 3, 255];
        let good = png(1, 1, 8, 6, &[row], &[], &[]);
        assert!(open(&good).is_ok());
        let mut flipped = good.clone();
        let at = good.len() - 20;
        flipped[at] ^= 1;
        assert_eq!(open(&flipped).err().unwrap().code(), Fault::Failed.code());
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(open(&trailing).is_err());
        let animated = png(1, 1, 8, 6, &[row], &[chunk(b"acTL", &[0; 8])], &[]);
        assert_eq!(open(&animated).err().unwrap().code(), Fault::Failed.code());
        let deep = png(1, 1, 16, 6, &[&[0; 8]], &[], &[]);
        assert_eq!(open(&deep).err().unwrap().code(), Fault::Failed.code());
        let wide = png(40000, 1, 8, 6, &[row], &[], &[]);
        assert_eq!(open(&wide).err().unwrap().code(), Fault::Limit.code());
        let large = png(5000, 5000, 8, 6, &[row], &[], &[]);
        assert_eq!(open(&large).err().unwrap().code(), Fault::Limit.code());
        assert_eq!(
            decode(&good, 0, &Cancel::default()).err().unwrap().code(),
            Fault::Limit.code()
        );
    }

    #[test]
    fn scaled_tiles_keep_their_resampled_values() {
        let rgba: Vec<u8> = (0..6)
            .flat_map(|y| {
                (0..7).flat_map(move |x| {
                    let gray = ((x * 37 + y * 91) % 256) as u8;
                    [gray, gray, gray, [255, 200, 128, 0, 90, 255][(x + y) % 6]]
                })
            })
            .collect();
        let image = Image {
            width: 7,
            height: 6,
            rgba,
            icc: None,
            density: None,
        };
        let cancel = Cancel::default();
        let same = tile(&image, (7, 6), (1, 1, 2, 2), &cancel).unwrap();
        assert_eq!(same[..4], image.rgba[(7 + 1) * 4..(7 + 1) * 4 + 4]);
        let small = tile(&image, (4, 3), (1, 0, 3, 3), &cancel).unwrap();
        assert_eq!(
            small,
            [
                71, 71, 71, 64, 162, 162, 162, 160, 129, 129, 129, 242, 90, 90, 90, 171, 116, 116,
                116, 230, 112, 112, 112, 107, 135, 135, 135, 230, 104, 104, 104, 88, 143, 143, 143,
                101
            ]
        );
        let tall: Vec<u8> = (0..20)
            .flat_map(|y| {
                (0..7).flat_map(move |x| {
                    let gray = ((x * 53 + y * 29) % 256) as u8;
                    [
                        gray,
                        gray,
                        gray,
                        [255, 200, 128, 0, 90, 255][(x * 3 + y) % 6],
                    ]
                })
            })
            .collect();
        let tall = Image {
            width: 7,
            height: 20,
            rgba: tall,
            icc: None,
            density: None,
        };
        let squeezed = tile(&tall, (7, 5), (0, 0, 7, 5), &cancel).unwrap();
        assert_eq!(
            squeezed[..16],
            [
                26, 26, 26, 143, 128, 128, 128, 159, 148, 148, 148, 143, 195, 195, 195, 159
            ]
        );
        assert_eq!(
            squeezed[squeezed.len() - 8..],
            [193, 193, 193, 121, 59, 59, 59, 183]
        );
        let large = tile(&image, (14, 12), (3, 2, 5, 4), &cancel).unwrap();
        assert_eq!(
            large[..16],
            [
                103, 103, 103, 121, 85, 85, 85, 45, 175, 175, 175, 16, 241, 241, 241, 37
            ]
        );
        assert_eq!(large[large.len() - 4..], [59, 59, 59, 255]);
    }
}
