//! Editable marks and saved positions independent of the raster.

use std::collections::HashSet;
use std::sync::Arc;
use winc_plugin::{Fault, RpcError};

pub const MIB: u64 = 1024 * 1024;
const HISTORY_BYTES: u64 = 12 * MIB;

pub type Size = (u32, u32);
pub type Point = (f64, f64, Option<f64>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pen,
    Highlighter,
    Line,
    Arrow,
    Rectangle,
    Ellipse,
    Text,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pen => "pen",
            Self::Highlighter => "highlighter",
            Self::Line => "line",
            Self::Arrow => "arrow",
            Self::Rectangle => "rectangle",
            Self::Ellipse => "ellipse",
            Self::Text => "text",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Pen,
            Self::Highlighter,
            Self::Line,
            Self::Arrow,
            Self::Rectangle,
            Self::Ellipse,
            Self::Text,
        ]
        .into_iter()
        .find(|k| k.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct Mark {
    pub kind: Kind,
    pub colour: String,
    pub opacity: f64,
    pub width: f64,
    pub points: Vec<Point>,
    pub rect: Option<[f64; 4]>,
    pub text: String,
    /// Number of characters of `text`.
    pub chars: usize,
    pub size: f64,
    pub identifier: String,
}

fn invalid() -> RpcError {
    Fault::Invalid.into()
}

/// Rounds to the nearest integer, ties to even.
pub fn round_even(value: f64) -> i64 {
    value.round_ties_even() as i64
}

impl Mark {
    pub fn cost(&self) -> u64 {
        640 + 192 * self.points.len() as u64 + 4 * self.chars as u64
    }

    pub fn moved(&self, dx: f64, dy: f64) -> Mark {
        let mut mark = self.clone();
        if let Some([x, y, _, _]) = &mut mark.rect {
            *x += dx;
            *y += dy;
        } else {
            for (x, y, _) in &mut mark.points {
                *x += dx;
                *y += dy;
            }
        }
        mark
    }

    /// The vertices drawn for the mark. An arrow adds its two wings.
    pub fn draw_points(&self) -> Result<Vec<Point>, RpcError> {
        if self.kind != Kind::Arrow {
            return Ok(self.points.clone());
        }
        let (start, end) = (self.points[0], self.points[1]);
        let (x, y) = (end.0, end.1);
        let (dx, dy) = (x - start.0, y - start.1);
        let length = dx.hypot(dy);
        if length == 0.0 {
            return Err(invalid());
        }
        let scale = 0.45f64.min((self.width * 4.0).max(8.0) / length);
        let wing = |sign: f64| {
            (
                x - (dx + sign * dy * 0.5) * scale,
                y - (dy - sign * dx * 0.5) * scale,
                None,
            )
        };
        Ok(vec![start, end, wing(1.0), end, wing(-1.0)])
    }

    /// The pixel rectangle `(left, top, right, bottom)` the mark can touch, clipped to the image.
    pub fn extent(&self, size: Size) -> Result<(i64, i64, i64, i64), RpcError> {
        let (x, y, end_x, end_y) = if let Some([x, y, w, h]) = self.rect {
            (x, y, x + w, y + h)
        } else {
            let points = self.draw_points()?;
            let fold = |pick: fn(&Point) -> f64| {
                points
                    .iter()
                    .map(pick)
                    .fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
            };
            let (x0, x1) = fold(|p| p.0);
            let (y0, y1) = fold(|p| p.1);
            (x0, y0, x1, y1)
        };
        let margin = self.width.ceil() as i64 + 1;
        Ok((
            0.max(x.floor() as i64 - margin),
            0.max(y.floor() as i64 - margin),
            (size.0 as i64).min(end_x.ceil() as i64 + margin),
            (size.1 as i64).min(end_y.ceil() as i64 + margin),
        ))
    }

    /// An estimate of the drawing effort.
    pub fn work(&self, size: Size) -> Result<f64, RpcError> {
        let (left, top, right, bottom) = self.extent(size)?;
        let area = ((right - left) * (bottom - top)) as f64;
        if !self.text.is_empty() {
            let side = round_even(self.size) as f64;
            return Ok(area + self.chars as f64 * side * side);
        }
        let points = self.draw_points()?;
        let length: f64 = points
            .windows(2)
            .map(|pair| (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1))
            .sum();
        Ok(area + self.width * (length + points.len() as f64 * self.width))
    }

    pub fn check_bounds(&self, size: Size) -> Result<(), RpcError> {
        let (w, h) = (size.0 as f64, size.1 as f64);
        if let Some([x, y, width, height]) = self.rect {
            if !(0.0 <= x
                && x < x + width
                && x + width <= w
                && 0.0 <= y
                && y < y + height
                && y + height <= h)
            {
                return Err(invalid());
            }
        } else if self.points.is_empty()
            || self
                .points
                .iter()
                .any(|&(x, y, _)| !(0.0 <= x && x <= w && 0.0 <= y && y <= h))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

pub struct Position {
    pub number: u64,
    pub marks: Vec<Arc<Mark>>,
    pub cost: u64,
}

pub struct History {
    size: Size,
    pub version: u64,
    pub saved: u64,
    states: Vec<Position>,
    cursor: usize,
}

impl History {
    pub fn new(size: Size, version: u64) -> Self {
        Self {
            size,
            version,
            saved: version,
            states: vec![Position {
                number: version,
                marks: Vec::new(),
                cost: 128,
            }],
            cursor: 0,
        }
    }

    pub fn current(&self) -> &Position {
        &self.states[self.cursor]
    }

    pub fn dirty(&self) -> bool {
        self.current().number != self.saved
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor + 1 < self.states.len()
    }

    pub fn undo(&mut self) -> Result<(), RpcError> {
        if !self.can_undo() {
            return Err(Fault::Stale.into());
        }
        self.cursor -= 1;
        self.version += 1;
        Ok(())
    }

    pub fn redo(&mut self) -> Result<(), RpcError> {
        if !self.can_redo() {
            return Err(Fault::Stale.into());
        }
        self.cursor += 1;
        self.version += 1;
        Ok(())
    }

    fn commit(
        &mut self,
        marks: Vec<Arc<Mark>>,
        changed: Vec<Arc<Mark>>,
    ) -> Result<Vec<Arc<Mark>>, RpcError> {
        for mark in &changed {
            mark.check_bounds(self.size)?;
        }
        // Shared marks count once in the live set, then each new allocation is charged.
        if marks.iter().map(|m| m.cost()).sum::<u64>() > HISTORY_BYTES / 2 {
            return Err(Fault::Limit.into());
        }
        let mut work = 0.0;
        for mark in &marks {
            work += mark.work(self.size)?;
        }
        if work > (128 * MIB) as f64 {
            return Err(Fault::Limit.into());
        }
        let cost = 128 + marks.len() as u64 * 8 + changed.iter().map(|m| m.cost()).sum::<u64>();
        let state = Position {
            number: self.version + 1,
            marks,
            cost,
        };
        let mut states: Vec<Position> = self.states.drain(..=self.cursor).collect();
        states.push(state);
        let mut used: u64 = states.iter().map(|s| s.cost).sum();
        let mut first = 0;
        while states.len() - first > 1 && (states.len() - first > 257 || used > HISTORY_BYTES / 2) {
            used -= states[first].cost;
            first += 1;
        }
        states.drain(..first);
        self.cursor = states.len() - 1;
        self.states = states;
        self.version += 1;
        Ok(changed)
    }

    pub fn add(&mut self, mut mark: Mark) -> Result<Vec<Arc<Mark>>, RpcError> {
        mark.identifier = format!("a{}", self.version + 1);
        let item = Arc::new(mark);
        let mut marks = self.current().marks.clone();
        marks.push(item.clone());
        self.commit(marks, vec![item])
    }

    /// Replaces each mark named in `identifiers` with `transform` of it, or removes it.
    pub fn modify(
        &mut self,
        identifiers: &HashSet<String>,
        transform: Option<&dyn Fn(&Mark) -> Mark>,
    ) -> Result<Vec<Arc<Mark>>, RpcError> {
        let current = &self.current().marks;
        let known: HashSet<&str> = current.iter().map(|m| m.identifier.as_str()).collect();
        if identifiers.is_empty() || !identifiers.iter().all(|id| known.contains(id.as_str())) {
            return Err(Fault::Stale.into());
        }
        let mut marks = Vec::with_capacity(current.len());
        let mut changed = Vec::new();
        for mark in current {
            if !identifiers.contains(&mark.identifier) {
                marks.push(mark.clone());
            } else if let Some(transform) = transform {
                let item = Arc::new(transform(mark));
                marks.push(item.clone());
                changed.push(item);
            }
        }
        self.commit(marks, changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(x: f64) -> Mark {
        Mark {
            kind: Kind::Line,
            colour: "#000000".into(),
            opacity: 1.0,
            width: 2.0,
            points: vec![(x, 1.0, None), (x + 5.0, 9.0, None)],
            rect: None,
            text: String::new(),
            chars: 0,
            size: 0.0,
            identifier: String::new(),
        }
    }

    fn code(result: Result<impl Sized, RpcError>) -> i32 {
        result.err().map(|e| e.code()).unwrap()
    }

    fn ids(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn edits_undo_and_redo_move_the_saved_position() {
        let mut history = History::new((100, 50), 4);
        assert!(!history.dirty());
        history.add(stroke(10.0)).unwrap();
        assert_eq!((history.version, history.dirty()), (5, true));
        history.undo().unwrap();
        assert_eq!(
            (history.version, history.dirty(), history.can_redo()),
            (6, false, true)
        );
        history.redo().unwrap();
        assert!(history.dirty());
        history.saved = history.current().number;
        assert!(!history.dirty());
        assert_eq!(code(history.redo()), Fault::Stale.code());
        history.undo().unwrap();
        assert_eq!(code(history.undo()), Fault::Stale.code());
    }

    #[test]
    fn a_new_edit_discards_the_redo_branch_and_names_are_unique() {
        let mut history = History::new((100, 50), 0);
        history.add(stroke(1.0)).unwrap();
        history.undo().unwrap();
        history.add(stroke(2.0)).unwrap();
        assert!(!history.can_redo());
        let names: Vec<_> = history
            .current()
            .marks
            .iter()
            .map(|m| m.identifier.clone())
            .collect();
        assert_eq!(names, ["a3"]);
    }

    #[test]
    fn marks_move_replace_and_vanish_by_name() {
        let mut history = History::new((100, 50), 0);
        history.add(stroke(10.0)).unwrap();
        let moved = history
            .modify(&ids(&["a1"]), Some(&|m: &Mark| m.moved(3.0, 2.0)))
            .unwrap();
        assert_eq!(moved[0].points[0], (13.0, 3.0, None));
        assert_eq!(
            code(history.modify(&ids(&["a9"]), None)),
            Fault::Stale.code()
        );
        assert_eq!(code(history.modify(&ids(&[]), None)), Fault::Stale.code());
        history.modify(&ids(&["a1"]), None).unwrap();
        assert!(history.current().marks.is_empty());
    }
}
