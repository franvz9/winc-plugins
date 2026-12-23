//! 把带动画帧（`frames`）的 plotly 图表绘制为逐帧动画。
//!
//! 每一帧的数据和布局按 plotly 的方式叠加到前一帧的状态上，再用静态图表的绘制方法画出。播放按钮
//! 和进度条由 Winc 绘制，图表中的 `updatemenus`、`sliders` 不再绘制。

use crate::py::{bail, str_of, truthy};
use crate::{Animation, Chart};
use serde_json::{Map, Value};
use std::collections::HashMap;

const MAX_FRAMES: usize = 500;
const DEFAULT_DURATION: u64 = 500;

/// 绘制所有帧。`render` 绘制一张静态的 plotly 图表，任何一帧画不出时返回 `None`。
pub(crate) fn plotly_animation(
    data: &Value,
    render: &mut dyn FnMut(&Value) -> Option<Chart>,
) -> Option<Animation> {
    let data = data.as_object()?;
    let frames = match data.get("frames") {
        Some(Value::Array(f)) if !f.is_empty() && f.len() <= MAX_FRAMES => f,
        _ => return None,
    };
    let Some(Value::Array(traces)) = data.get("data") else {
        return None;
    };
    let mut layout: Map<String, Value> = match data.get("layout") {
        Some(Value::Object(o)) => o.clone(),
        v if !truthy(v) => Map::new(),
        _ => {
            bail();
            return None;
        }
    };
    let sliders = layout.shift_remove("sliders");
    let menus = layout.shift_remove("updatemenus");
    let duration = duration_of(menus.as_ref(), sliders.as_ref());
    let names = slider_labels(sliders.as_ref());

    let mut current: Vec<Value> = traces.clone();
    let mut charts: Vec<Chart> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    let mut size = 0usize;
    for (index, frame) in frames.iter().enumerate() {
        let frame = frame.as_object()?;
        let updates: Vec<Value> = match frame.get("data") {
            Some(Value::Array(a)) => a.clone(),
            v if !truthy(v) => Vec::new(),
            Some(Value::String(s)) => s.chars().map(|c| Value::String(c.to_string())).collect(),
            Some(Value::Object(o)) => o.keys().map(|k| Value::String(k.clone())).collect(),
            _ => {
                bail();
                return None;
            }
        };
        let targets: Vec<Value> = match frame.get("traces") {
            Some(Value::Array(t)) => t.clone(),
            _ => (0..updates.len()).map(Value::from).collect(),
        };
        for (target, update) in targets.iter().zip(&updates) {
            let t = match target {
                Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().unwrap_or(i64::MAX),
                Value::Bool(b) => *b as i64,
                _ => return None,
            };
            if !(0..4096).contains(&t) || !update.is_object() {
                return None;
            }
            let t = t as usize;
            while t >= current.len() {
                current.push(Value::Object(Map::new()));
            }
            current[t] = merge(Some(&current[t]), update);
        }
        if let Some(Value::Object(l)) = frame.get("layout") {
            layout = match merge(Some(&Value::Object(layout)), &Value::Object(l.clone())) {
                Value::Object(m) => m,
                _ => Map::new(),
            };
        }
        let mut fig = Map::new();
        fig.insert("data".into(), Value::Array(current.clone()));
        fig.insert("layout".into(), Value::Object(layout.clone()));
        let chart = render(&Value::Object(fig))?;
        size += chart.svg.chars().count() + chart.hotspots.len() * 128;
        if size > 16 << 20 {
            return None;
        }
        let name = match frame.get("name") {
            Some(v) if !v.is_null() => str_of(v),
            _ => (index + 1).to_string(),
        };
        charts.push(chart);
        labels.push(names.get(&name).cloned().unwrap_or(name));
    }
    let width = charts.iter().map(|c| c.width).max();
    let height = charts.iter().map(|c| c.height).max();
    Some(Animation {
        frames: charts,
        durations: vec![duration],
        loop_mode: "once",
        autoplay: false,
        labels: Some(labels),
        width,
        height,
    })
}

/// 按 plotly 的方式合并：对象逐键合并，其他值（包括数组）直接替换。
fn merge(base: Option<&Value>, update: &Value) -> Value {
    if let (Some(Value::Object(b)), Value::Object(u)) = (base, update) {
        let mut merged = b.clone();
        for (key, value) in u {
            let m = merge(b.get(key), value);
            merged.insert(key.clone(), m);
        }
        return Value::Object(merged);
    }
    update.clone()
}

/// 取播放按钮或进度条中设置的每帧时长（毫秒），都没有时使用 plotly 的默认值。
fn duration_of(menus: Option<&Value>, sliders: Option<&Value>) -> u64 {
    let mut all = animate_args(menus, "buttons");
    all.extend(animate_args(sliders, "steps"));
    for args in all {
        let Some(Value::Object(options)) = args.get(1) else {
            continue;
        };
        let Some(Value::Object(frame)) = options.get("frame") else {
            continue;
        };
        let d = match frame.get("duration") {
            Some(Value::Number(n)) => n.as_f64().map(|f| f.trunc()),
            Some(Value::Bool(b)) => Some(*b as i64 as f64),
            _ => None,
        };
        if let Some(d) = d {
            return if d < 1.0 { 1 } else { d as u64 };
        }
    }
    DEFAULT_DURATION
}

fn animate_args<'a>(groups: Option<&'a Value>, key: &str) -> Vec<&'a Vec<Value>> {
    let mut found = Vec::new();
    let Some(Value::Array(groups)) = groups else {
        return found;
    };
    for group in groups {
        let Some(Value::Array(items)) = group.get(key) else {
            continue;
        };
        for item in items {
            let Value::Object(item) = item else { continue };
            if !matches!(item.get("method"), Some(Value::String(m)) if m == "animate") {
                continue;
            }
            if let Some(Value::Array(args)) = item.get("args")
                && !is_pause(args)
            {
                found.push(args);
            }
        }
    }
    found
}

fn is_pause(args: &[Value]) -> bool {
    let Some(Value::Object(options)) = args.get(1) else {
        return false;
    };
    let Some(Value::Object(frame)) = options.get("frame") else {
        return false;
    };
    let first_is_null_list =
        matches!(args.first(), Some(Value::Array(a)) if a.len() == 1 && a[0].is_null());
    let zero = match frame.get("duration") {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::Bool(b)) => !*b,
        _ => false,
    };
    first_is_null_list && zero
}

/// 进度条各步的标签，按帧名索引。
fn slider_labels(sliders: Option<&Value>) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    let Some(Value::Array(sliders)) = sliders else {
        return labels;
    };
    for slider in sliders {
        let Some(Value::Array(items)) = slider.get("steps") else {
            continue;
        };
        for step in items {
            let Value::Object(step) = step else { continue };
            let Some(Value::Array(args)) = step.get("args") else {
                continue;
            };
            if let Some(Value::Array(target)) = args.first()
                && target.len() == 1
                && !target[0].is_null()
            {
                let label = match step.get("label") {
                    Some(v) if !v.is_null() => str_of(v),
                    _ => str_of(&target[0]),
                };
                labels.insert(str_of(&target[0]), label);
            }
        }
    }
    labels
}
