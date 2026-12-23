//! PDF coordinate transforms, annotation ownership and appearance streams.

use crate::lettering::{Lettering, text_object};
use crate::model::{Failure, Mark, Res, encode, require};
use crate::native::{ANNOT_INK, ANNOT_STAMP, Annot, Entry, FLAG_PRINT, Page};
use serde_json::Value;
use sha2::{Digest, Sha256};

const KEY: &str = "WincPDFium1";

/// The map between display coordinates (origin top left) and page coordinates.
pub struct Space {
    pub size: [f64; 2],
    pub matrix: [f64; 6],
}

impl Space {
    pub fn new(page: &Page) -> Res<Self> {
        let size = page.size();
        let [left, bottom, right, top] = page.bbox()?;
        let matrix = match page.rotation()? {
            0 => [1.0, 0.0, 0.0, -1.0, left, top],
            90 => [0.0, 1.0, 1.0, 0.0, left, bottom],
            180 => [-1.0, 0.0, 0.0, 1.0, right, bottom],
            _ => [0.0, -1.0, -1.0, 0.0, right, top],
        };
        require(matrix.iter().all(|v| v.is_finite()))?;
        Ok(Self { size, matrix })
    }

    pub fn paper(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, d, e, tx, ty] = self.matrix;
        (a * x + d * y + tx, b * x + e * y + ty)
    }

    pub fn display(&self, x: f64, y: f64) -> Res<(f64, f64)> {
        let [a, b, d, e, tx, ty] = self.matrix;
        let [w, h] = self.size;
        require(x.is_finite() && y.is_finite())?;
        Ok((
            (a * (x - tx) + b * (y - ty)).min(w).max(0.0) + 0.0,
            (d * (x - tx) + e * (y - ty)).min(h).max(0.0) + 0.0,
        ))
    }

    /// The display box `[left, top, right, bottom]` of a page rectangle given as
    /// `[left, top, right, bottom]`.
    pub fn bounds(&self, rect: [f64; 4]) -> Res<[f64; 4]> {
        let (x, y) = self.display(rect[0], rect[1])?;
        let (u, v) = self.display(rect[2], rect[3])?;
        Ok([x.min(u), y.min(v), x.max(u), y.max(v)])
    }
}

fn subtype(mark: &Mark) -> i32 {
    if mark.tool == "pen" {
        ANNOT_INK
    } else {
        ANNOT_STAMP
    }
}

/// The annotation rectangle `[left, top, right, bottom]` in page coordinates.
fn bounding(mark: &Mark, space: &Space) -> Res<[f64; 4]> {
    let (x, y, u, v);
    if matches!(mark.tool.as_str(), "text" | "rectangle" | "ellipse") {
        let [a, b, w, h] = mark.rect()?;
        (x, y, u, v) = (a, b, a + w, b + h);
    } else {
        let points = mark.points()?;
        let xs = points.iter().map(|p| p.0);
        let ys = points.iter().map(|p| p.1);
        x = xs.clone().fold(f64::INFINITY, f64::min);
        u = xs.fold(f64::NEG_INFINITY, f64::max);
        y = ys.clone().fold(f64::INFINITY, f64::min);
        v = ys.fold(f64::NEG_INFINITY, f64::max);
    }
    let mut pad = if mark.is_text() {
        0.0
    } else {
        mark.weight_f() / 2.0
    };
    if mark.tool == "arrow" {
        pad += (mark.weight_f() * 4.0).max(6.0);
    }
    let (x, y) = space.paper(x - pad, y - pad);
    let (u, v) = space.paper(u + pad, v + pad);
    Ok([x.min(u), y.max(v), x.max(u), y.min(v)])
}

fn fingerprint(handle: &Annot, mark: &Mark) -> Res<String> {
    let stream = handle.string(Entry::Appearance)?;
    require(!stream.is_empty())?;
    let data = encode(&Value::Array(vec![mark.to_value(), stream.into()]));
    Ok(Sha256::digest(data.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn read_mark(handle: &Annot, space: &Space) -> Res<Mark> {
    let stored: Value =
        serde_json::from_str(&handle.string(Entry::Key(KEY))?).map_err(|_| Failure::Invalid)?;
    let [fields, digest] = crate::model::list(&stored)?.as_slice() else {
        return Err(Failure::Invalid);
    };
    let mark = Mark::from_value(fields)?;
    mark.check(space.size, 4096, 10000)?;
    require(handle.subtype() == subtype(&mark))?;
    require(handle.flags() == FLAG_PRINT)?;
    let actual = handle.rect()?;
    let expected = bounding(&mark, space)?;
    require(
        actual
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.01),
    )?;
    require(digest.as_str() == Some(fingerprint(handle, &mark)?.as_str()))?;
    if mark.is_text() {
        require(handle.string(Entry::Key("Contents"))? == mark.caption)?;
    }
    Ok(mark)
}

/// The mark an annotation stores, if it is intact. Modified or unknown annotations stay in
/// the original page.
pub fn identify(handle: &Annot, space: &Space) -> Option<Mark> {
    if !handle.has_key(KEY) {
        return None;
    }
    read_mark(handle, space).ok()
}

fn values(numbers: &[f64]) -> String {
    numbers
        .iter()
        .map(|v| format!("{v:.6}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn drawing(mark: &Mark, space: &Space, colour: [u8; 3]) -> Res<String> {
    let width = mark.weight_f();
    let mut commands = vec![
        "q".to_owned(),
        values(&space.matrix) + " cm",
        "1 J 1 j".to_owned(),
        values(&colour.map(|v| f64::from(v) / 255.0)) + " RG",
        values(&[width]) + " w",
    ];
    if mark.alpha_f() < 1.0 {
        commands.push("/GS gs".to_owned());
    }
    match mark.tool.as_str() {
        "pen" | "highlighter" => {
            let mut points = mark.points()?;
            if points.len() == 1 {
                points.push(points[0]);
            }
            commands.push(values(&[points[0].0, points[0].1]) + " m");
            for (x, y, pressure) in &points[1..] {
                match pressure {
                    Some(pressure) if mark.tool == "pen" => {
                        commands.push(values(&[width * pressure.max(0.1)]) + " w");
                        commands.push(values(&[*x, *y]) + " l S");
                        commands.push(values(&[*x, *y]) + " m");
                    }
                    _ => {
                        commands.push(values(&[width]) + " w");
                        commands.push(values(&[*x, *y]) + " l");
                    }
                }
            }
        }
        "line" | "arrow" => {
            let points = mark.points()?;
            let [(x, y, _), (u, v, _)] = points.as_slice() else {
                return Err(Failure::Invalid);
            };
            commands.push(values(&[*x, *y]) + " m");
            commands.push(values(&[*u, *v]) + " l");
            if mark.tool == "arrow" {
                let angle = (y - v).atan2(x - u);
                let radius = (4.0 * width).max(6.0).min((y - v).hypot(x - u));
                for delta in [-0.48, 0.48] {
                    commands.push(values(&[*u, *v]) + " m");
                    commands.push(
                        values(&[
                            u + radius * (angle + delta).cos(),
                            v + radius * (angle + delta).sin(),
                        ]) + " l",
                    );
                }
            }
        }
        "rectangle" => commands.push(values(&mark.rect()?) + " re"),
        _ => {
            let [x, y, w, h] = mark.rect()?;
            let (x, y, a, b) = (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0);
            let (m, n) = (a * 0.55228475, b * 0.55228475);
            commands.push(values(&[x + a, y]) + " m");
            commands.push(values(&[x + a, y + n, x + m, y + b, x, y + b]) + " c");
            commands.push(values(&[x - m, y + b, x - a, y + n, x - a, y]) + " c");
            commands.push(values(&[x - a, y - n, x - m, y - b, x, y - b]) + " c");
            commands.push(values(&[x + m, y - b, x + a, y - n, x + a, y]) + " c h");
        }
    }
    commands.push("S Q".to_owned());
    Ok(commands.join("\n"))
}

fn colour(text: &str) -> [u8; 3] {
    let digit = |i: usize| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0);
    [digit(1), digit(3), digit(5)]
}

/// Adds the annotation of `mark` to `page`. A text mark needs its wrapped lines and font.
pub fn write_mark(
    page: &Page,
    space: &Space,
    mark: &Mark,
    lettering: Option<&Lettering>,
) -> Res<()> {
    let rgb = colour(&mark.colour);
    let alpha = (255.0 * mark.alpha_f()).round_ties_even() as u8;
    let handle = page.create_annot(subtype(mark))?;
    handle.set_rect(bounding(mark, space)?)?;
    handle.set_flags(FLAG_PRINT)?;
    handle.set_color(rgb, alpha)?;
    if mark.tool == "pen" {
        let points: Vec<(f64, f64)> = mark
            .points()?
            .iter()
            .map(|(x, y, _)| space.paper(*x, *y))
            .collect();
        handle.add_ink_stroke(&points)?;
    }
    if mark.is_text() {
        handle.set_string("Contents", &mark.caption)?;
        let [x, y, _, _] = mark.rect()?;
        let [a, b, d, e, ..] = space.matrix;
        let lettering = lettering.ok_or(Failure::Failed)?;
        for (i, row) in lettering.lines.iter().enumerate() {
            if row.trim().is_empty() {
                continue;
            }
            let object = text_object(page.doc(), mark.weight_f(), row, lettering)?;
            crate::native::ok(unsafe {
                crate::native::lib().FPDFPageObj_SetFillColor(
                    object.handle,
                    rgb[0].into(),
                    rgb[1].into(),
                    rgb[2].into(),
                    alpha.into(),
                )
            })?;
            let origin = space.paper(x, y + (0.84 + 1.2 * i as f64) * mark.weight_f());
            unsafe {
                crate::native::lib().FPDFPageObj_Transform(
                    object.handle,
                    a,
                    b,
                    0.0 - d,
                    0.0 - e,
                    origin.0,
                    origin.1,
                )
            };
            handle.append(object.handle)?;
            object.release();
        }
    } else {
        handle.set_appearance(&drawing(mark, space, rgb)?)?;
    }
    let stored = encode(&Value::Array(vec![
        mark.to_value(),
        fingerprint(&handle, mark)?.into(),
    ]));
    handle.set_string(KEY, &stored)
}
