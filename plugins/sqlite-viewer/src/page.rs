//! The database page: one session per file tab, its events and the nodes it renders.

use crate::db::{Cell, Column, Db, MAX_CELL, MAX_COUNT, Object, OpenError, Query, clip};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use winc_plugin::{Call, Fault, Handler, Host, Lease, Reply, has, number};

pub const PAGE: &str = "database";
/// Node types the page uses.
const NODES: [&str; 9] = [
    "box", "tabs", "select", "input", "button", "table", "code", "heading", "text",
];
/// Options of a dropdown.
const MAX_OPTIONS: usize = 1000;
/// Characters kept of a name in a dropdown, a header or a note.
const MAX_NAME: usize = 120;
/// Cells of a table node, header row included.
const MAX_CELLS: usize = 10_000;
/// Columns of a table node.
const MAX_COLUMNS: usize = 256;
/// Rows of a data page.
const MAX_ROWS: usize = 100;
/// Characters of the data table and of the structure tables. Winc keeps at most
/// 1,000,000 characters per page, dropdowns and SQL included.
const DATA_TEXT: usize = 400_000;
const STRUCTURE_TEXT: usize = 150_000;
/// Characters a plain code node shows. Longer SQL goes into a disabled code field.
const MAX_CODE: usize = 2000;
/// Characters a disabled code field holds.
const MAX_CODE_FIELD: usize = 100_000;
/// How long a remote file may take to arrive.
const READ_TIMEOUT: Duration = Duration::from_secs(300);

pub fn fault_key(_: Fault) -> &'static str {
    "failed"
}

/// The open database of a tab and what the page shows of it.
struct Session {
    db: Db,
    objects: Vec<Object>,
    total: usize,
    object: usize,
    /// 0 for no order, otherwise the shown column `sort - 1`.
    sort: usize,
    descending: bool,
    /// The filter applied to the rows.
    filter: String,
    /// The text in the filter field, applied on Enter.
    draft: String,
    offset: u64,
    /// The selected tab of the page: 0 for data, 1 for structure.
    view: u64,
}

#[derive(Default)]
struct State {
    supported: bool,
    tabs: HashMap<u64, Session>,
}

#[derive(Default)]
pub struct Plugin {
    state: Mutex<State>,
}

fn error(text: &str) -> Value {
    json!({"type":"text","tone":"error","text":text})
}

/// The message `key` with `{reason}` replaced by `e`.
fn reason(host: &Host, key: &str, e: impl ToString) -> String {
    host.messages().format(key, &[("reason", &e.to_string())])
}

fn render(host: &Host, tab: u64, nodes: Value) {
    host.notify(
        "winc/render",
        json!({"page":PAGE,"tab":tab,"width":"wide","nodes":nodes}),
    );
}

/// Opens the file of a `winc/pageOpened` notification. A remote file is read through Winc.
fn open(host: &Host, tab: u64, p: &Value) -> Result<Db, String> {
    let failed = |e: OpenError| match e {
        OpenError::NotSqlite => host.tr("notsqlite").to_owned(),
        OpenError::Io(e) => reason(host, "unreadable", e),
        OpenError::Sqlite(e) => reason(host, "error", e),
    };
    if let Some(path) = p["path"].as_str() {
        return Db::open(Path::new(path)).map_err(failed);
    }
    let remote = p["remote"].clone();
    if !remote.is_object() {
        return Err(host.tr("nofile").to_owned());
    }
    let reply = host.request(
        "winc/readFile",
        json!({"tab":tab,"remote":remote,"staged":true}),
        READ_TIMEOUT,
        &Default::default(),
    );
    let bytes = reply
        .and_then(|r| {
            let lease = Lease::parse(&r["content"])?;
            lease.read(number(&r["content"]["bytes"])?, &Default::default())
        })
        .map_err(|e| {
            let message = e.to_value(host.messages())["message"].take();
            reason(host, "unreadable", message.as_str().unwrap_or_default())
        })?;
    Db::from_bytes(bytes).map_err(failed)
}

fn session(host: &Host, db: Db) -> Result<Session, String> {
    let (objects, total) = db
        .objects(MAX_OPTIONS)
        .map_err(|e| reason(host, "error", e))?;
    Ok(Session {
        db,
        objects,
        total,
        object: 0,
        sort: 0,
        descending: false,
        filter: String::new(),
        draft: String::new(),
        offset: 0,
        view: 0,
    })
}

/// The largest length up to [`MAX_CELL`] that cells of `lengths` characters can be cut to
/// and still fit in `budget` characters together.
fn cell_cap(lengths: &[usize], budget: usize) -> usize {
    let fits = |cap: usize| lengths.iter().map(|n| (*n).min(cap)).sum::<usize>() <= budget;
    let (mut low, mut high) = (1, MAX_CELL);
    while low < high {
        let mid = (low + high).div_ceil(2);
        if fits(mid) { low = mid } else { high = mid - 1 }
    }
    low
}

/// A table node from `head` and `body`, its cells cut to fit `budget` characters.
fn table(head: Vec<String>, body: Vec<Vec<String>>, budget: usize) -> Value {
    let lengths: Vec<usize> = (head.iter())
        .chain(body.iter().flatten())
        .map(|t| t.chars().count())
        .collect();
    let cap = cell_cap(&lengths, budget);
    let cut = |row: Vec<String>| -> Vec<String> { row.iter().map(|t| clip(t, cap)).collect() };
    let body: Vec<Vec<String>> = body.into_iter().map(cut).collect();
    json!({"type":"table","head":[cut(head)],"body":body})
}

fn muted(text: String) -> Value {
    json!({"type":"text","muted":true,"text":text})
}

fn more(host: &Host, shown: usize, total: usize) -> Value {
    let (shown, total) = (shown.to_string(), total.to_string());
    muted(
        host.messages()
            .format("more", &[("shown", &shown), ("total", &total)]),
    )
}

impl Session {
    fn name(&self) -> &str {
        &self.objects[self.object].name
    }

    /// The nodes of the whole page.
    fn nodes(&self, host: &Host) -> Value {
        let options: Vec<String> = (self.objects.iter())
            .map(|o| {
                let name = clip(&o.name, MAX_NAME);
                if o.view {
                    host.messages().format("object.view", &[("name", &name)])
                } else {
                    name
                }
            })
            .collect();
        let mut nodes = vec![
            json!({"type":"select","id":"object","label":host.tr("label.object"),
            "options":options,"value":self.object}),
        ];
        if self.total > self.objects.len() {
            nodes.push(more(host, self.objects.len(), self.total));
        }
        let (data, structure) = match self.db.columns(self.name()) {
            Ok(columns) => (self.data(host, &columns), self.structure(host, &columns)),
            Err(e) => {
                let node = error(&reason(host, "error", e));
                (json!([node]), json!([node]))
            }
        };
        nodes.push(json!({"type":"tabs","id":"view","selected":self.view,
            "titles":[host.tr("tab.data"),host.tr("tab.structure")],
            "children":[{"type":"box","gap":8,"children":data},
                {"type":"box","gap":8,"children":structure}]}));
        Value::Array(nodes)
    }

    fn data(&self, host: &Host, columns: &[Column]) -> Value {
        let shown: Vec<&str> = (columns.iter().take(MAX_COLUMNS))
            .map(|c| c.name.as_str())
            .collect();
        let searched: Vec<&str> = (columns.iter())
            .filter(|c| c.textual())
            .map(|c| c.name.as_str())
            .collect();
        let query = Query {
            object: self.name(),
            columns: &shown,
            searched: &searched,
            filter: &self.filter,
            sort: (self.sort.checked_sub(1))
                .and_then(|i| shown.get(i))
                .map(|c| (*c, self.descending)),
        };
        let mut sorts = vec![host.tr("sort.none").to_owned()];
        sorts.extend(shown.iter().map(|c| clip(c, MAX_NAME)));
        let placeholder = if searched.is_empty() {
            "filter.none"
        } else {
            "filter.placeholder"
        };
        let mut nodes = vec![json!({"type":"box","direction":"row","gap":8,"children":[
            {"type":"select","id":"sort","label":host.tr("label.sort"),"options":sorts,
                "value":self.sort},
            {"type":"select","id":"order","kind":"buttons","disabled":self.sort == 0,
                "options":[host.tr("order.asc"),host.tr("order.desc")],
                "value":u8::from(self.descending)},
            {"type":"input","id":"filter","label":host.tr("label.filter"),
                "placeholder":host.tr(placeholder),"value":self.draft,
                "disabled":searched.is_empty()},
        ]})];
        if columns.len() > shown.len() {
            nodes.push(more(host, shown.len(), columns.len()));
        }
        let limit = rows_for(shown.len());
        let fetched = self.db.rows(&query, self.offset, limit as u64 + 1);
        let count = self.db.count(&query);
        let (mut rows, count) = match (fetched, count) {
            (Ok(rows), Ok(count)) => (rows, count),
            (Err(e), _) | (_, Err(e)) => {
                nodes.push(error(&reason(host, "error", e)));
                return Value::Array(nodes);
            }
        };
        let next = rows.len() > limit;
        rows.truncate(limit);
        let range = if rows.is_empty() {
            host.tr("rows.empty").to_owned()
        } else {
            let total = if count > MAX_COUNT {
                format!("{MAX_COUNT}+")
            } else {
                count.to_string()
            };
            let (first, last) = (self.offset + 1, self.offset + rows.len() as u64);
            host.messages().format(
                "rows",
                &[
                    ("first", &first.to_string()),
                    ("last", &last.to_string()),
                    ("total", &total),
                ],
            )
        };
        if !rows.is_empty() {
            let head = shown.iter().map(|c| clip(c, MAX_NAME)).collect();
            let body = (rows.into_iter())
                .map(|row| row.into_iter().map(|c| text(host, c)).collect())
                .collect();
            nodes.push(table(head, body, DATA_TEXT));
        }
        nodes.push(json!({"type":"box","direction":"row","gap":8,"children":[
            {"type":"button","id":"prev","text":host.tr("prev"),"disabled":self.offset == 0},
            {"type":"text","text":range},
            {"type":"button","id":"next","text":host.tr("next"),"disabled":!next},
        ]}));
        Value::Array(nodes)
    }

    fn structure(&self, host: &Host, columns: &[Column]) -> Value {
        let failure = |e: rusqlite::Error| error(&reason(host, "error", e));
        let yes = || host.tr("yes").to_owned();
        let mut nodes = vec![json!({"type":"heading","text":host.tr("heading.columns")})];
        let rows = MAX_CELLS / 5 - 1;
        let keys = [
            "column.name",
            "column.type",
            "column.notnull",
            "column.default",
            "column.key",
        ];
        let head = keys.map(|k| host.tr(k).to_owned()).to_vec();
        let body = (columns.iter().take(rows))
            .map(|c| {
                vec![
                    clip(&c.name, MAX_NAME),
                    c.kind.clone(),
                    if c.not_null { yes() } else { String::new() },
                    c.default.clone().unwrap_or_default(),
                    if c.key > 0 {
                        c.key.to_string()
                    } else {
                        String::new()
                    },
                ]
            })
            .collect();
        nodes.push(table(head, body, STRUCTURE_TEXT));
        if columns.len() > rows {
            nodes.push(more(host, rows, columns.len()));
        }
        nodes.push(json!({"type":"heading","text":host.tr("heading.indexes")}));
        match self.db.indexes(self.name(), MAX_CELLS / 3 - 1) {
            Ok((indexes, _)) if indexes.is_empty() => {
                nodes.push(muted(host.tr("indexes.none").to_owned()));
            }
            Ok((indexes, total)) => {
                let head = ["index.name", "index.unique", "index.columns"]
                    .map(|k| host.tr(k).to_owned())
                    .to_vec();
                let shown = indexes.len();
                let body = (indexes.into_iter())
                    .map(|i| {
                        let unique = if i.unique { yes() } else { String::new() };
                        vec![i.name, unique, i.columns.join(", ")]
                    })
                    .collect();
                nodes.push(table(head, body, STRUCTURE_TEXT / 3));
                if total > shown {
                    nodes.push(more(host, shown, total));
                }
            }
            Err(e) => nodes.push(failure(e)),
        }
        nodes.push(json!({"type":"heading","text":host.tr("heading.sql")}));
        match self.db.sql(self.name()) {
            Ok(statements) => {
                let sql = statements.join(";\n\n") + ";";
                let node = if sql.chars().count() <= MAX_CODE {
                    json!({"type":"code","language":"sql","text":sql})
                } else {
                    json!({"type":"code","id":"sql","language":"sql","editable":true,
                        "disabled":true,"text":clip(&sql, MAX_CODE_FIELD)})
                };
                nodes.push(node);
            }
            Err(e) => nodes.push(failure(e)),
        }
        Value::Array(nodes)
    }

    /// Applies an event to the page. Whether the page changed.
    fn event(&mut self, method: &str, p: &Value) -> bool {
        let id = p["id"].as_str().unwrap_or_default();
        let index = p["value"].as_u64();
        match (method, id) {
            ("winc/change", "object") => match index {
                Some(n) if (n as usize) < self.objects.len() => {
                    self.object = n as usize;
                    self.sort = 0;
                    self.descending = false;
                    self.filter.clear();
                    self.draft.clear();
                    self.offset = 0;
                }
                _ => return false,
            },
            ("winc/change", "sort") => match index {
                Some(n) if n as usize <= MAX_COLUMNS => {
                    self.sort = n as usize;
                    self.offset = 0;
                }
                _ => return false,
            },
            ("winc/change", "order") => {
                self.descending = index == Some(1);
                self.offset = 0;
            }
            ("winc/change", "view") => {
                self.view = index.unwrap_or_default();
                return false;
            }
            ("winc/input", "filter") => {
                self.draft = p["value"].as_str().unwrap_or_default().to_owned();
                return false;
            }
            ("winc/submit", "filter") => {
                self.draft = p["value"].as_str().unwrap_or_default().to_owned();
                self.filter = self.draft.clone();
                self.offset = 0;
            }
            ("winc/click", "prev") => self.offset = self.offset.saturating_sub(self.page_rows()),
            ("winc/click", "next") => self.offset += self.page_rows(),
            _ => return false,
        }
        true
    }

    /// The number of rows a data page of the current object shows.
    fn page_rows(&self) -> u64 {
        let columns = self.db.columns(self.name()).map_or(1, |c| c.len());
        rows_for(columns) as u64
    }
}

/// The rows of a data page with `columns` columns, which fit the cell limit with the header.
fn rows_for(columns: usize) -> usize {
    (MAX_CELLS / columns.clamp(1, MAX_COLUMNS) - 1).min(MAX_ROWS)
}

fn text(host: &Host, cell: Cell) -> String {
    match cell {
        Cell::Null => "NULL".to_owned(),
        Cell::Text(text) => text,
        Cell::Blob(bytes) => host
            .messages()
            .format("blob", &[("bytes", &bytes.to_string())]),
    }
}

impl Plugin {
    /// The state, also after a panic while it was locked.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn opened(&self, host: &Host, p: &Value) {
        let Ok(tab) = number(&p["tab"]) else { return };
        if !self.state().supported {
            return render(host, tab, json!([error(host.tr("upgrade"))]));
        }
        match open(host, tab, p).and_then(|db| session(host, db)) {
            Ok(s) if s.objects.is_empty() => {
                render(host, tab, json!([muted(host.tr("empty").to_owned())]));
            }
            Ok(s) => {
                render(host, tab, s.nodes(host));
                self.state().tabs.insert(tab, s);
            }
            Err(text) => render(host, tab, json!([error(&text)])),
        }
    }
}

impl Handler for Plugin {
    fn notify(&self, host: &Host, method: &str, p: Value) {
        match method {
            "winc/initialize" => {
                let init = host.init();
                let nodes = &init.capabilities()["nodes"];
                self.state().supported = NODES.iter().all(|n| has(nodes, n));
            }
            _ if p["page"] != PAGE => {}
            "winc/pageOpened" => self.opened(host, &p),
            "winc/pageClosed" => {
                if let Ok(tab) = number(&p["tab"]) {
                    self.state().tabs.remove(&tab);
                }
            }
            "winc/change" | "winc/input" | "winc/submit" | "winc/click" => {
                let Ok(tab) = number(&p["tab"]) else { return };
                let mut state = self.state();
                if let Some(s) = state.tabs.get_mut(&tab)
                    && s.event(method, &p)
                {
                    render(host, tab, s.nodes(host));
                }
            }
            _ => {}
        }
    }

    fn request(&self, _: &Host, _: &mut Call) -> Reply {
        Err(Fault::Method.into())
    }
}
