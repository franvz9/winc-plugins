//! Locale tables with `{name}` arguments.

use crate::error::Fault;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// The message tables of a plugin. The first table is the fallback.
pub struct Messages {
    tables: Vec<(&'static str, HashMap<String, String>)>,
    current: AtomicUsize,
    fault_key: fn(Fault) -> &'static str,
}

impl Messages {
    /// Parses `(locale tag, JSON object text)` pairs, typically from `include_str!`.
    /// `fault_key` names the entry that carries the message of each protocol fault.
    pub fn new(tables: &[(&'static str, &str)], fault_key: fn(Fault) -> &'static str) -> Self {
        let tables = tables
            .iter()
            .map(|(tag, text)| {
                let value: Value = serde_json::from_str(text).expect("locale table is JSON");
                let entries = value.as_object().expect("locale table is an object");
                let words = entries
                    .iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect();
                (*tag, words)
            })
            .collect();
        Self {
            tables,
            current: AtomicUsize::new(0),
            fault_key,
        }
    }

    /// Selects the table whose tag equals `tag`, or the fallback.
    pub fn select(&self, tag: &str) {
        let index = self.tables.iter().position(|(t, _)| *t == tag);
        self.current.store(index.unwrap_or(0), Relaxed);
    }

    /// The tag of the selected table.
    pub fn locale(&self) -> &'static str {
        self.tables[self.current.load(Relaxed)].0
    }

    /// The message `key`, or the key itself when the table has no such entry.
    pub fn text<'a>(&'a self, key: &'a str) -> &'a str {
        let (_, words) = &self.tables[self.current.load(Relaxed)];
        words.get(key).map_or(key, String::as_str)
    }

    /// The message `key` with each `{name}` replaced by its argument.
    pub fn format(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.text(key).to_owned();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }

    pub(crate) fn fault_key(&self, fault: Fault) -> &'static str {
        (self.fault_key)(fault)
    }
}
