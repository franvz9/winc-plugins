//! Pieces of a page's text layer that fit one reply.

use crate::model::{Res, bound, encode, require};
use crate::protocol::Limits;
use crate::text::{Group, Target, TextData};
use serde_json::{Value, json};

/// The corners of a rectangle `[left, top, right, bottom]` as a quad that starts at the corner
/// the axis names.
fn quad(rect: [f64; 4], axis: usize) -> [f64; 8] {
    let [x, y, u, v] = rect;
    let corners = [x, y, u, y, u, v, x, v];
    let mut turned = [0.0; 8];
    for (i, slot) in turned.iter_mut().enumerate() {
        *slot = corners[(i + 2 * axis) % 8];
    }
    turned
}

struct Run {
    start: usize,
    end: usize,
    line: usize,
    level: u8,
    direction: &'static str,
    quad: [f64; 8],
    clusters: Vec<(usize, [f64; 8])>,
}

fn runs(groups: &[Group], start: usize, end: usize) -> Vec<Value> {
    let mut runs: Vec<Run> = Vec::new();
    for Group(a, b, line, axis, level, bounds) in groups {
        let Some(bounds) = bounds else { continue };
        if *a < start || bounds[2] <= bounds[0] || bounds[3] <= bounds[1] {
            continue;
        }
        if *a >= end {
            break;
        }
        let points = quad(*bounds, usize::from(*axis));
        let direction = ["ltr", "ttb", "rtl", "btt"][usize::from(*axis)];
        match runs.last_mut() {
            Some(run)
                if run.end == *a
                    && run.line == *line
                    && run.direction == direction
                    && run.level == *level =>
            {
                let xs = run.quad.iter().step_by(2).copied();
                let ys = run.quad.iter().skip(1).step_by(2).copied();
                let merged = [
                    xs.clone().fold(bounds[0], f64::min),
                    ys.clone().fold(bounds[1], f64::min),
                    xs.fold(bounds[2], f64::max),
                    ys.fold(bounds[3], f64::max),
                ];
                run.quad = quad(merged, usize::from(*axis));
                run.end = *b;
                run.clusters.push((*b, points));
            }
            _ => runs.push(Run {
                start: *a,
                end: *b,
                line: *line,
                level: *level,
                direction,
                quad: points,
                clusters: vec![(*b, points)],
            }),
        }
    }
    runs.into_iter()
        .map(|r| {
            json!({"start":r.start,"end":r.end,"line":r.line,"level":r.level,"direction":r.direction,
                "quad":r.quad,"clusters":r.clusters.iter().map(|(end, q)| json!([end, q])).collect::<Vec<_>>()})
        })
        .collect()
}

fn links(data: &TextData, start: usize, end: usize) -> Vec<Value> {
    data.links
        .iter()
        .filter(|l| (l.0 < end && l.1 > start) || (l.0 == 0 && l.1 == 0 && start == 0))
        .map(|l| {
            let target = match &l.3 {
                Target::Url(url) => json!({"kind":"url","url":url}),
                Target::Page(index, x, y) => json!({"kind":"page","index":index,"x":x,"y":y}),
            };
            json!({"start":start.max(l.0),"end":end.min(l.1),"quad":quad(l.2, 0),"target":target})
        })
        .collect()
}

/// The text from `start` to the end of the last cluster that fits `layerBytes`, with the
/// runs and links when `geometry` is set. `next` is where the following chunk starts.
pub fn text_chunk(
    data: &TextData,
    letters: &[char],
    start: usize,
    geometry: bool,
    limits: &Limits,
) -> Res<(Value, Option<usize>)> {
    let budget = limits.layer_bytes as usize;
    bound(data.words.len() as u64 <= limits.page_text_bytes)?;
    let count_groups = if geometry {
        data.groups.len()
    } else {
        data.ends.len()
    };
    bound(
        count_groups as u64 <= limits.page_clusters && data.links.len() as u64 <= limits.page_links,
    )?;
    let mut ends: Vec<usize> = if geometry {
        data.groups.iter().map(|g| g.1).collect()
    } else {
        data.ends.clone()
    };
    require(start == 0 || ends.contains(&start))?;
    if start != 0 {
        let at = ends.iter().position(|e| *e == start).unwrap_or(0);
        ends.drain(..=at);
    }
    let chunk = |end: usize| {
        let next = (end < letters.len()).then_some(end);
        let mut result = json!({"start":start,"text":letters[start..end].iter().collect::<String>(),"next":next});
        if geometry {
            result["runs"] = Value::Array(runs(&data.groups, start, end));
            result["links"] = Value::Array(links(data, start, end));
        }
        (result, next)
    };
    let mut count = if geometry {
        ends.len().min((budget / 100).max(1))
    } else {
        ends.len()
    };
    loop {
        let (result, next) = chunk(if count > 0 { ends[count - 1] } else { start });
        if encode(&result).len() <= budget {
            return Ok((result, next));
        }
        bound(count > 1)?;
        count /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Link;

    fn limits() -> Limits {
        Limits::default()
    }

    fn sample() -> (TextData, Vec<char>) {
        let words = "fi中\n文";
        let boxed = |x: f64| Some([x, 10.0, x + 10.0, 24.0]);
        let data = TextData {
            words: words.into(),
            ends: Vec::new(),
            groups: vec![
                Group(0, 2, 0, 0, 0, boxed(10.0)),
                Group(2, 3, 0, 0, 0, boxed(20.0)),
                Group(3, 4, 0, 0, 0, None),
                Group(4, 5, 1, 0, 0, boxed(10.0)),
            ],
            links: vec![Link(
                0,
                2,
                [10.0, 10.0, 20.0, 24.0],
                Target::Url("https://example.org/".into()),
            )],
        };
        (data, words.chars().collect())
    }

    #[test]
    fn runs_merge_on_a_line_and_links_clip_to_the_chunk() {
        let (data, letters) = sample();
        let (result, next) = text_chunk(&data, &letters, 0, true, &limits()).unwrap();
        assert_eq!(next, None);
        assert_eq!(result["text"], "fi中\n文");
        let runs = result["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(
            (runs[0]["start"].clone(), runs[0]["end"].clone()),
            (json!(0), json!(3))
        );
        assert_eq!(
            runs[0]["quad"],
            json!([10.0, 10.0, 30.0, 10.0, 30.0, 24.0, 10.0, 24.0])
        );
        assert_eq!(result["links"][0]["end"], 2);
    }

    #[test]
    fn a_chunk_ends_on_a_cluster_and_the_next_starts_there() {
        let (data, letters) = sample();
        let small = Limits {
            layer_bytes: 400,
            ..limits()
        };
        let (first, next) = text_chunk(&data, &letters, 0, true, &small).unwrap();
        let next = next.expect("the text does not fit one chunk");
        assert!(
            [2, 3, 4].contains(&next) && first["text"].as_str().unwrap().chars().count() == next
        );
        let (rest, done) = text_chunk(&data, &letters, next, true, &small).unwrap();
        assert!(done.is_none() || done > Some(next));
        assert_eq!(rest["start"], next);
        assert_eq!(
            text_chunk(&data, &letters, 1, true, &limits()).unwrap_err(),
            crate::model::Failure::Invalid
        );
    }
}
