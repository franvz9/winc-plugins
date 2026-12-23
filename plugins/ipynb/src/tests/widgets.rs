//! 控件协议：状态、事件和视图的节点。

use serde_json::{Value, json};

use crate::msg::Msg;
use crate::nodes::Node;
use crate::widget_view::{MAX_WIDGET_DEPTH, MAX_WIDGET_NODES};
use crate::widgets::{CommMessage, WidgetManager};

fn msg(msg_type: &str, content: Value, metadata: Value, buffers: Vec<Vec<u8>>) -> Msg {
    Msg {
        msg_type: msg_type.to_owned(),
        parent_id: None,
        content,
        metadata,
        buffers,
    }
}

fn base(model_name: &str, module: &str, version: &str, state: Value) -> Value {
    let view_name = model_name.strip_suffix("Model").map(|n| format!("{n}View"));
    let mut out = json!({
        "_model_module": module,
        "_model_module_version": version,
        "_model_name": model_name,
        "_view_count": null,
        "_view_module": module,
        "_view_module_version": version,
        "_view_name": view_name,
    });
    for (k, v) in state.as_object().cloned().unwrap_or_default() {
        out[k] = v;
    }
    out
}

fn widget(model_name: &str, layout: Option<&str>, state: Value) -> Value {
    let mut extra = json!({"_dom_classes": [], "tabbable": null, "tooltip": null});
    if let Some(layout) = layout {
        extra["layout"] = json!(format!("IPY_MODEL_{layout}"));
    }
    for (k, v) in state.as_object().cloned().unwrap_or_default() {
        extra[k] = v;
    }
    base(model_name, "@jupyter-widgets/controls", "2.0.0", extra)
}

fn open_v8(comm_id: &str, state: Value, paths: &[&[&str]], buffers: Vec<Vec<u8>>) -> Msg {
    let content = json!({
        "comm_id": comm_id,
        "target_name": "jupyter.widget",
        "target_module": null,
        "data": {"state": state, "buffer_paths": paths},
    });
    msg("comm_open", content, json!({"version": "2.1.0"}), buffers)
}

fn open(comm_id: &str, state: Value) -> Msg {
    open_v8(comm_id, state, &[], Vec::new())
}

fn update(comm_id: &str, state: Value, method: &str) -> Msg {
    let data = json!({"method": method, "state": state, "buffer_paths": []});
    msg(
        "comm_msg",
        json!({"comm_id": comm_id, "data": data}),
        Value::Null,
        Vec::new(),
    )
}

fn layout_state(state: Value) -> Value {
    base("LayoutModel", "@jupyter-widgets/base", "2.0.0", state)
}

fn int_slider(value: i64) -> Value {
    widget(
        "IntSliderModel",
        Some("layout-s"),
        json!({"behavior": "drag-tap", "continuous_update": true, "description": "x",
            "description_allow_html": false, "disabled": false, "max": 10, "min": 0,
            "orientation": "horizontal", "readout": true, "readout_format": "d", "step": 1,
            "style": "IPY_MODEL_style-s", "value": value}),
    )
}

fn label(value: &str) -> Value {
    widget(
        "LabelModel",
        None,
        json!({"description": "", "description_allow_html": false, "placeholder": "\u{200b}",
            "style": "IPY_MODEL_style-l", "value": value}),
    )
}

fn no_outputs(_: &Value) -> Vec<Node> {
    Vec::new()
}

fn ids(set: std::collections::BTreeSet<String>) -> Vec<String> {
    set.into_iter().collect()
}

fn comm(id: &str, state: Value) -> CommMessage {
    CommMessage {
        comm_id: id.to_owned(),
        data: json!({"method": "update", "state": state, "buffer_paths": []}),
        buffers: Vec::new(),
    }
}

#[test]
fn a_slider_shows_its_state_and_a_change_goes_to_the_kernel() {
    let mut wm = WidgetManager::new();
    wm.handle_message(&open("layout-s", layout_state(json!({}))));
    assert_eq!(ids(wm.handle_message(&open("s", int_slider(5)))), ["s"]);
    let Some(Node::Slider(node)) = wm.view_node("s", &no_outputs) else {
        panic!("expected a slider")
    };
    assert_eq!(
        (
            node.value.clone(),
            node.min.clone(),
            node.max.clone(),
            node.step.clone()
        ),
        (json!(5), json!(0), json!(10), json!(1))
    );
    assert!(node.integer && !node.range);
    assert_eq!(node.description, "x");

    let sent = wm.event("s", "change", &json!(7.0));
    assert_eq!(sent, [comm("s", json!({"value": 7}))]);
    assert!(sent[0].data["state"]["value"].is_i64());
    let Some(Node::Slider(node)) = wm.view_node("s", &no_outputs) else {
        panic!("expected a slider")
    };
    assert_eq!(node.value, json!(7));
}

#[test]
fn a_stale_echo_does_not_overwrite_a_newer_local_value() {
    let mut wm = WidgetManager::new();
    wm.handle_message(&open("layout-s", layout_state(json!({}))));
    wm.handle_message(&open("s", int_slider(5)));
    let value = |wm: &WidgetManager| match wm.view_node("s", &no_outputs) {
        Some(Node::Slider(s)) => s.value,
        _ => panic!("expected a slider"),
    };
    wm.event("s", "change", &json!(6));
    wm.event("s", "change", &json!(8));
    assert!(
        wm.handle_message(&update("s", json!({"value": 6}), "echo_update"))
            .is_empty()
    );
    assert_eq!(value(&wm), json!(8));
    wm.handle_message(&update("s", json!({"value": 8}), "echo_update"));
    assert_eq!(value(&wm), json!(8));
    // 本地值全部得到确认后，其他前端的回显才算数。
    wm.handle_message(&update("s", json!({"value": 3}), "echo_update"));
    assert_eq!(value(&wm), json!(3));
}

fn vbox(children: &[&str]) -> Value {
    let refs: Vec<String> = children.iter().map(|c| format!("IPY_MODEL_{c}")).collect();
    widget(
        "VBoxModel",
        Some("layout-box"),
        json!({"box_style": "", "children": refs}),
    )
}

#[test]
fn deep_and_repeated_children_are_bounded() {
    fn depth_and_count(node: &Node) -> (usize, usize) {
        let Node::Box(b) = node else { return (0, 1) };
        b.children
            .iter()
            .map(depth_and_count)
            .fold((0, 1), |(depth, count), (d, c)| {
                (depth.max(d + 1), count + c)
            })
    }
    let mut wm = WidgetManager::new();
    let levels = MAX_WIDGET_DEPTH + 10;
    for i in 0..levels {
        let next = format!("chain{}", i + 1);
        wm.handle_message(&open(&format!("chain{i}"), vbox(&[&next])));
    }
    wm.handle_message(&open(&format!("chain{levels}"), label("end")));
    let chain = wm.view_node("chain0", &no_outputs).expect("a box");
    assert_eq!(
        depth_and_count(&chain),
        (MAX_WIDGET_DEPTH - 1, MAX_WIDGET_DEPTH)
    );
    for i in 0..40 {
        let next = format!("fan{}", i + 1);
        wm.handle_message(&open(&format!("fan{i}"), vbox(&[&next, &next])));
    }
    wm.handle_message(&open("fan40", label("end")));
    let fan = wm.view_node("fan0", &no_outputs).expect("a box");
    assert!(depth_and_count(&fan).1 <= MAX_WIDGET_NODES);
}

#[test]
fn play_events_follow_links_to_a_slider() {
    let mut wm = WidgetManager::new();
    let play = widget(
        "PlayModel",
        None,
        json!({"value": 0, "min": 0, "max": 10, "step": 1, "interval": 100, "playing": false,
            "repeat": false, "show_repeat": true, "description": ""}),
    );
    let link = base(
        "LinkModel",
        "@jupyter-widgets/controls",
        "2.0.0",
        json!({"source": ["IPY_MODEL_p", "value"], "target": ["IPY_MODEL_s", "value"]}),
    );
    for (id, state) in [("p", play), ("s", int_slider(0)), ("l", link)] {
        wm.handle_message(&open(id, state));
    }
    let Some(Node::Play(node)) = wm.view_node("p", &no_outputs) else {
        panic!("expected a play control")
    };
    assert_eq!((node.max, node.interval), (10, 100));
    let sent = wm.event("p", "change", &json!(12));
    let pairs: Vec<(String, Value)> = sent
        .iter()
        .map(|m| (m.comm_id.clone(), m.data["state"].clone()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("p".to_owned(), json!({"value": 10})),
            ("s".to_owned(), json!({"value": 10}))
        ]
    );
    let sent = wm.event("p", "playing", &json!(true));
    assert_eq!(sent[0].data["state"], json!({"playing": true}));
    let Some(Node::Play(node)) = wm.view_node("p", &no_outputs) else {
        panic!("expected a play control")
    };
    assert!(node.playing);
}

fn output_model() -> Value {
    base(
        "OutputModel",
        "@jupyter-widgets/output",
        "1.0.0",
        json!({"layout": "IPY_MODEL_layout-o", "msg_id": "", "outputs": []}),
    )
}

fn text_node(output: &Value) -> Vec<Node> {
    vec![Node::Text(crate::nodes::Text {
        spans: vec![crate::nodes::Span::plain(
            output["text"].as_str().unwrap_or_default(),
        )],
        stream: output["name"].as_str().map(str::to_owned),
    })]
}

#[test]
fn an_output_widget_captures_the_innermost_request_and_joins_streams() {
    let mut wm = WidgetManager::new();
    for id in ["outer", "inner"] {
        wm.handle_message(&open(id, output_model()));
    }
    assert!(wm.capture_target("exec-1").is_none());
    wm.handle_message(&update("outer", json!({"msg_id": "exec-1"}), "update"));
    wm.handle_message(&update("inner", json!({"msg_id": "exec-1"}), "update"));
    assert_eq!(wm.capture_target("exec-1").as_deref(), Some("inner"));
    wm.handle_message(&update("inner", json!({"msg_id": ""}), "update"));
    assert_eq!(wm.capture_target("exec-1").as_deref(), Some("outer"));

    for text in ["a\n", "b\n"] {
        wm.append_output(
            "outer",
            &json!({"output_type": "stream", "name": "stdout", "text": text}),
        );
    }
    let seen = std::cell::RefCell::new(Vec::new());
    let render = |output: &Value| {
        seen.borrow_mut().push(output.clone());
        text_node(output)
    };
    let Some(Node::OutputArea(area)) = wm.view_node("outer", &render) else {
        panic!("expected an output area")
    };
    assert_eq!(
        *seen.borrow(),
        [json!({"output_type": "stream", "name": "stdout", "text": "a\nb\n"})]
    );
    assert_eq!(area.outputs.len(), 1);

    wm.clear_output("outer", true);
    let Some(Node::OutputArea(area)) = wm.view_node("outer", &render) else {
        panic!("expected an output area")
    };
    assert_eq!(area.outputs.len(), 1);
    wm.append_output(
        "outer",
        &json!({"output_type": "stream", "name": "stdout", "text": "c\n"}),
    );
    let Some(Node::OutputArea(area)) = wm.view_node("outer", &render) else {
        panic!("expected an output area")
    };
    let Node::Text(text) = &area.outputs[0] else {
        panic!("expected text")
    };
    assert_eq!(text.spans[0].text, "c\n");
}
