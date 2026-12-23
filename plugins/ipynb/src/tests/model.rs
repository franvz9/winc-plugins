//! 读取、编辑和写入 notebook 时保留文件原有的内容。

use serde_json::{Value, json};

use crate::model::Notebook;

/// nbformat 写出的文件排版：缩进 1，键按顺序，非 ASCII 原样，文本为行列表，末尾有换行。
const NBFORMAT_STYLE: &str = concat!(
    "{\n \"cells\": [\n  {\n   \"cell_type\": \"markdown\",\n   \"id\": \"a1b2c3d4\",\n   \"metadata\": {},\n",
    "   \"source\": [\n    \"# 标题\\n\",\n    \"\\n\",\n    \"说明文字\"\n   ]\n  },\n",
    "  {\n   \"cell_type\": \"code\",\n   \"execution_count\": 3,\n   \"id\": \"e5f6a7b8\",\n",
    "   \"metadata\": {\n    \"tags\": [\n     \"keep\"\n    ]\n   },\n   \"outputs\": [\n",
    "    {\n     \"name\": \"stdout\",\n     \"output_type\": \"stream\",\n     \"text\": [\n      \"3.14\\n\",\n      \"完成\\n\"\n     ]\n    },\n",
    "    {\n     \"data\": {\n      \"image/png\": \"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ\\n\",\n",
    "      \"text/html\": [\n       \"<b>x</b>\\n\",\n       \"<i>y</i>\"\n      ],\n",
    "      \"text/plain\": [\n       \"<Figure>\"\n      ]\n     },\n     \"execution_count\": 3,\n     \"metadata\": {},\n     \"output_type\": \"execute_result\"\n    },\n",
    "    {\n     \"ename\": \"ValueError\",\n     \"evalue\": \"bad\",\n     \"output_type\": \"error\",\n     \"traceback\": [\n      \"\\u001b[0;31mValueError\\u001b[0m: bad\"\n     ]\n    }\n   ],\n",
    "   \"source\": [\n    \"import math\\n\",\n    \"print(math.pi)\"\n   ]\n  },\n",
    "  {\n   \"cell_type\": \"raw\",\n   \"id\": \"c9d0e1f2\",\n   \"metadata\": {},\n   \"source\": []\n  }\n ],\n",
    " \"metadata\": {\n  \"kernelspec\": {\n   \"display_name\": \"Python 3\",\n   \"language\": \"python\",\n   \"name\": \"python3\"\n  },\n",
    "  \"language_info\": {\n   \"name\": \"python\",\n   \"version\": \"3.12.0\"\n  },\n  \"x_custom\": {\n   \"a\": 2,\n   \"z\": 1\n  }\n },\n",
    " \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n"
);

/// 手写的排版：缩进 2，键无序，source 为字符串，非 ASCII 转义，末尾没有换行，nbformat 4.4。
const HAND_WRITTEN: &str = concat!(
    "{\n  \"nbformat\": 4,\n  \"nbformat_minor\": 4,\n  \"metadata\": {\n    \"kernelspec\": {\n      \"name\": \"ir\",\n      \"language\": \"R\"\n    }\n  },\n",
    "  \"cells\": [\n    {\n      \"cell_type\": \"code\",\n      \"source\": \"x <- 1\\nprint(\\\"\\u4f60\\u597d\\\")\",\n      \"metadata\": {},\n",
    "      \"outputs\": [\n        {\n          \"output_type\": \"stream\",\n          \"name\": \"stdout\",\n          \"text\": \"[1] \\\"\\u4f60\\u597d\\\"\\n\"\n        }\n      ],\n",
    "      \"execution_count\": 1,\n      \"x_note\": \"kept\"\n    },\n",
    "    {\n      \"source\": \"Some *text*\",\n      \"cell_type\": \"markdown\",\n      \"metadata\": {}\n    }\n  ],\n  \"x_top\": true\n}"
);

fn broken_ids() -> String {
    let value = json!({
        "cells": [
            {"cell_type": "markdown", "id": "same", "metadata": {}, "source": ["a"]},
            {"cell_type": "markdown", "id": "same", "metadata": {}, "source": ["b"]},
            {"cell_type": "markdown", "metadata": {}, "source": ["c"]},
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    });
    let style = crate::pyjson::Style {
        indent: Some(" ".to_owned()),
        ..crate::pyjson::Style::default()
    };
    crate::pyjson::dumps(&value, &style)
}

fn changed_lines(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
    let removed = a
        .iter()
        .filter(|l| !b.contains(l))
        .map(|l| (*l).to_owned())
        .collect();
    let added = b
        .iter()
        .filter(|l| !a.contains(l))
        .map(|l| (*l).to_owned())
        .collect();
    (removed, added)
}

fn dumped_ids(nb: &Notebook) -> Vec<Value> {
    let value: Value = serde_json::from_str(&nb.dumps()).unwrap();
    value["cells"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].clone())
        .collect()
}

#[test]
fn an_nbformat_style_file_round_trips() {
    let nb = Notebook::loads(NBFORMAT_STYLE).unwrap();
    assert_eq!(nb.cells[1].outputs[0]["text"], "3.14\n完成\n");
    assert_eq!(nb.language().as_deref(), Some("python"));
    assert_eq!(nb.kernel_name().as_deref(), Some("python3"));
    assert_eq!(nb.dumps(), NBFORMAT_STYLE);
}

#[test]
fn hand_written_and_crlf_files_round_trip() {
    let nb = Notebook::loads(HAND_WRITTEN).unwrap();
    assert_eq!(nb.cells[0].source, "x <- 1\nprint(\"你好\")");
    assert_eq!(nb.language().as_deref(), Some("R"));
    assert_eq!(nb.dumps(), HAND_WRITTEN);
    let crlf = NBFORMAT_STYLE.replace('\n', "\r\n");
    assert_eq!(Notebook::loads(&crlf).unwrap().dumps(), crlf);
}

#[test]
fn editing_a_source_changes_only_that_cells_lines() {
    let mut nb = Notebook::loads(NBFORMAT_STYLE).unwrap();
    let key = nb.cells[1].key.clone();
    nb.set_source(&key, "import math\nprint(math.tau)");
    assert!(nb.dirty());
    let (removed, added) = changed_lines(NBFORMAT_STYLE, &nb.dumps());
    assert_eq!(removed, ["    \"print(math.pi)\""]);
    assert_eq!(added, ["    \"print(math.tau)\""]);

    let mut nb = Notebook::loads(HAND_WRITTEN).unwrap();
    let key = nb.cells[1].key.clone();
    nb.set_source(&key, "Other *text*");
    let (removed, added) = changed_lines(HAND_WRITTEN, &nb.dumps());
    assert_eq!(removed, ["      \"source\": \"Some *text*\","]);
    assert_eq!(added, ["      \"source\": \"Other *text*\","]);
}

#[test]
fn undo_and_redo_restore_identical_text() {
    let mut nb = Notebook::loads(NBFORMAT_STYLE).unwrap();
    let code = nb.cells[1].key.clone();
    let mut states = vec![nb.dumps()];
    let new = nb.insert_cell(1, "markdown", "new\ncell").unwrap();
    states.push(nb.dumps());
    nb.move_cell(&new, 3).unwrap();
    states.push(nb.dumps());
    let output = json!({"output_type": "stream", "name": "stdout", "text": "a\nb\n"});
    nb.set_outputs(&code, &[output], json!(9)).unwrap();
    states.push(nb.dumps());
    let saved: Value = serde_json::from_str(states.last().unwrap()).unwrap();
    assert_eq!(
        saved["cells"][1]["outputs"][0]["text"],
        json!(["a\n", "b\n"])
    );
    nb.clear_outputs(None);
    states.push(nb.dumps());
    nb.delete_cell(&code);
    states.push(nb.dumps());
    assert!(nb.dirty());
    for expected in states[..states.len() - 1].iter().rev() {
        assert!(nb.undo());
        assert_eq!(&nb.dumps(), expected);
    }
    assert!(!nb.undo());
    assert!(!nb.dirty());
    for expected in &states[1..] {
        assert!(nb.redo());
        assert_eq!(&nb.dumps(), expected);
    }
    assert!(!nb.redo());
}

#[test]
fn dirty_follows_the_saved_revision() {
    let mut nb = Notebook::loads(NBFORMAT_STYLE).unwrap();
    let key = nb.cells[0].key.clone();
    nb.set_source(&key, "one");
    nb.set_source(&key, "two");
    nb.finish_save();
    assert!(!nb.dirty());
    nb.set_source(&key, "three");
    assert!(nb.dirty());
    nb.undo();
    assert!(!nb.dirty());
    assert_eq!(nb.cells[0].source, "two");
    nb.undo();
    assert!(nb.dirty());
    assert_eq!(nb.cells[0].source, "# 标题\n\n说明文字");
    nb.redo();
    assert!(!nb.dirty());
}

#[test]
fn nbformat_4_4_files_get_no_ids() {
    let mut nb = Notebook::loads(HAND_WRITTEN).unwrap();
    let key = nb.insert_cell(2, "code", "y").unwrap();
    assert!(nb.cell(&key).is_some());
    assert_eq!(dumped_ids(&nb), [Value::Null, Value::Null, Value::Null]);
}

#[test]
fn missing_and_duplicate_ids_are_repaired_on_save() {
    let mut nb = Notebook::loads(&broken_ids()).unwrap();
    let ids: Vec<Option<&str>> = nb.cells.iter().map(|c| c.id.as_deref()).collect();
    assert_eq!(ids, [Some("same"), Some("same"), None]);
    let first = nb.cells[0].key.clone();
    nb.move_cell(&first, 2).unwrap();
    let ids = dumped_ids(&nb);
    assert_eq!(ids[2], "same");
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), 3);
    nb.finish_save();
    let after: Vec<Value> = nb.cells.iter().map(|c| json!(c.id)).collect();
    assert_eq!(after, ids);
}

#[test]
fn unsupported_files_are_rejected() {
    for text in [
        r#"{"nbformat": 3, "nbformat_minor": 0, "metadata": {}, "worksheets": []}"#,
        "{not json",
        r#"{"nbformat": 4, "nbformat_minor": 5, "metadata": {}}"#,
    ] {
        assert!(Notebook::loads(text).is_err(), "{text}");
    }
}
