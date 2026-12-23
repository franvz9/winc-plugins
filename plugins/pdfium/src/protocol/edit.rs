//! Annotation edits: add, replace, move, remove, undo and redo.

use super::{HISTORIES, Limits, Note, Protocol};
use crate::model::{Failure, Mark, Res, bound, encode, integer, list, number, require, text};
use crate::worker::Output;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use winc_plugin::Cancel;

/// A new annotation id: `a` and 32 hexadecimal digits.
fn fresh_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let high = RandomState::new().hash_one((count, stamp, 1u8));
    let low = RandomState::new().hash_one((count, stamp, 2u8));
    format!("a{high:016x}{low:016x}")
}

const KINDS: [&str; 7] = [
    "text",
    "rectangle",
    "ellipse",
    "pen",
    "highlighter",
    "line",
    "arrow",
];

/// The mark an edit describes, which must carry exactly the members of its kind.
fn unpack(object: &Value, uid: String, size: [f64; 2], limits: &Limits) -> Res<Mark> {
    let object = object.as_object().ok_or(Failure::Invalid)?;
    let member = |name: &str| object.get(name).ok_or(Failure::Invalid);
    let kind = text(member("kind")?)?;
    require(KINDS.contains(&kind))?;
    let (shape, extent, keys): (Value, &str, &[&str]) = match kind {
        "line" | "arrow" => (
            json!([member("from")?, member("to")?]),
            "width",
            &["from", "to", "width"],
        ),
        "pen" | "highlighter" => (member("points")?.clone(), "width", &["points", "width"]),
        "text" => (
            member("rect")?.clone(),
            "fontSize",
            &["rect", "text", "fontSize"],
        ),
        _ => (member("rect")?.clone(), "width", &["rect", "width"]),
    };
    let colour = text(member("color")?)?.to_owned();
    let alpha = member("opacity")?.clone();
    let weight = member(extent)?.clone();
    let expected: BTreeSet<&str> = ["kind", "color", "opacity"]
        .into_iter()
        .chain(keys.iter().copied())
        .collect();
    if object.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected {
        return Err(Failure::Style);
    }
    let caption = if kind == "text" {
        text(member("text")?)?.to_owned()
    } else {
        String::new()
    };
    let mark = Mark {
        uid,
        tool: kind.to_owned(),
        colour,
        alpha,
        weight,
        shape,
        caption,
    };
    mark.check(
        size,
        limits.stroke_points as usize,
        limits.text_box_characters as usize,
    )?;
    Ok(mark)
}

fn fits(mark: &Mark, limits: &Limits) -> bool {
    encode(&mark.wire()).len() as u64 + 80 <= limits.layer_bytes
}

impl Protocol {
    pub(super) fn edit(&self, view: u64, p: &Value, cancel: &Cancel) -> Res<(Value, Vec<Note>)> {
        {
            let state = self.state();
            let session = state.session(view)?;
            session.version(p)?;
            if session.readonly {
                return Err(Failure::Readonly);
            }
        }
        let sequence = integer(&p["sequence"])?;
        let operation = &p["operation"];
        let action = text(&operation["kind"])?;
        if matches!(action, "undo" | "redo") {
            let mut state = self.state();
            let session = state.views.get_mut(&view).ok_or(Failure::Stale)?;
            let index = session.history.step(action == "redo")?;
            let mut result = json!({"sequence":sequence,"dirty":session.history.dirty()});
            merge(&mut result, session.state());
            result["invalidate"] = json!([index]);
            return Ok((result, vec![session.dirty()]));
        }
        let (index, size, mut items, source, limits) = {
            let state = self.state();
            let session = state.session(view)?;
            let index = session.index(operation)?;
            let items = session
                .history
                .pages
                .get(&index)
                .cloned()
                .unwrap_or_default();
            (
                index,
                session.sizes[index],
                items,
                session.source.clone(),
                state.limits.clone(),
            )
        };
        let mut remove = json!([]);
        let put: Vec<Value> = match action {
            "add" | "replace" => {
                let add = action == "add";
                let uid = if add {
                    fresh_id()
                } else {
                    text(&operation["id"])?.to_owned()
                };
                let mut mark = unpack(&operation["object"], uid, size, &limits)?;
                if mark.is_text() {
                    let args = [json!(index), mark.to_value()];
                    let shape = self.worker.call(
                        &source,
                        "validate",
                        &args,
                        cancel,
                        Duration::from_millis(4800),
                        true,
                    )?;
                    let Output::Json(shape) = shape else {
                        return Err(Failure::Failed);
                    };
                    mark.shape = shape;
                    mark.check(size, 4096, 10000)?;
                }
                bound(fits(&mark, &limits))?;
                let put = vec![mark.wire()];
                if add {
                    bound((items.len() as u64) < limits.page_objects)?;
                    items.push(mark);
                } else {
                    let at = items
                        .iter()
                        .position(|m| m.uid == mark.uid)
                        .ok_or(Failure::Invalid)?;
                    items[at] = mark;
                }
                put
            }
            _ => {
                require(matches!(action, "move" | "remove"))?;
                let named = list(&operation["ids"])?;
                let ids: BTreeSet<&str> = named.iter().map(|v| text(v)).collect::<Res<_>>()?;
                let known: BTreeSet<&str> = items.iter().map(|m| m.uid.as_str()).collect();
                require(!ids.is_empty() && ids.len() == named.len() && ids.is_subset(&known))?;
                if action == "remove" {
                    remove = operation["ids"].clone();
                    items.retain(|m| !ids.contains(m.uid.as_str()));
                    Vec::new()
                } else {
                    let dx = &operation["dx"];
                    let dy = &operation["dy"];
                    number(dx, -1_000_000.0, 1_000_000.0)?;
                    number(dy, -1_000_000.0, 1_000_000.0)?;
                    let moved = items
                        .iter()
                        .map(|m| {
                            if ids.contains(m.uid.as_str()) {
                                let moved = m.moved(dx, dy)?;
                                moved.check(size, 4096, 10000)?;
                                Ok(moved)
                            } else {
                                Ok(m.clone())
                            }
                        })
                        .collect::<Res<Vec<_>>>()?;
                    bound(moved.iter().all(|m| fits(m, &limits)))?;
                    let put = moved
                        .iter()
                        .filter(|m| ids.contains(m.uid.as_str()))
                        .map(Mark::wire)
                        .collect();
                    items = moved;
                    put
                }
            }
        };
        cancel.check().map_err(Failure::from)?;
        let mut state = self.state();
        let other: i64 = state
            .views
            .iter()
            .filter(|(v, _)| **v != view)
            .map(|(_, s)| s.costs())
            .sum();
        let session = state.views.get_mut(&view).ok_or(Failure::Stale)?;
        session.history.commit(index, items, HISTORIES - other)?;
        let mut result = json!({"sequence":sequence,"dirty":session.history.dirty()});
        merge(&mut result, session.state());
        let changes = json!([{"index":index,"remove":remove,"put":put}]);
        if (encode(&changes).len() as u64) < limits.layer_bytes {
            result["changes"] = changes;
        } else {
            result["invalidate"] = json!([index]);
        }
        Ok((result, vec![session.dirty()]))
    }
}

fn merge(into: &mut Value, from: Value) {
    if let (Some(into), Value::Object(from)) = (into.as_object_mut(), from) {
        into.extend(from.into_iter().collect::<Map<_, _>>());
    }
}
