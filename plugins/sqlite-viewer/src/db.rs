//! Read-only access to a SQLite database: its tables and views, their columns, indexes
//! and SQL, and pages of rows.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, MAIN_DB, OpenFlags, params_from_iter};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The first 16 bytes of every SQLite 3 database file.
const HEADER: &[u8; 16] = b"SQLite format 3\0";
/// Characters kept of a text value. Longer values end with an ellipsis.
pub const MAX_CELL: usize = 2000;
/// Rows counted before the total is shown as a lower bound.
pub const MAX_COUNT: u64 = 1_000_000;

/// Why a database could not be opened.
#[derive(Debug)]
pub enum OpenError {
    /// The file does not start with the SQLite 3 header.
    NotSqlite,
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
}

impl From<rusqlite::Error> for OpenError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// A table or view.
pub struct Object {
    pub name: String,
    pub view: bool,
}

/// A column as `PRAGMA table_xinfo` describes it.
pub struct Column {
    pub name: String,
    pub kind: String,
    pub not_null: bool,
    pub default: Option<String>,
    /// Position in the primary key, starting at 1, or 0 outside it.
    pub key: u32,
}

impl Column {
    /// Whether the column has text affinity or no declared type, the columns a filter searches.
    pub fn textual(&self) -> bool {
        let kind = self.kind.to_ascii_uppercase();
        !kind.contains("INT")
            && (kind.trim().is_empty() || ["CHAR", "CLOB", "TEXT"].iter().any(|t| kind.contains(t)))
    }
}

/// An index of a table.
pub struct Index {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

/// A value of a result row.
pub enum Cell {
    Null,
    /// A blob of this many bytes.
    Blob(usize),
    /// A number, or text of at most [`MAX_CELL`] characters.
    Text(String),
}

/// What [`Db::rows`] and [`Db::count`] select.
pub struct Query<'a> {
    pub object: &'a str,
    /// The columns returned, in order.
    pub columns: &'a [&'a str],
    /// The columns searched by `filter`.
    pub searched: &'a [&'a str],
    /// Text searched for as a substring. Empty means no filter.
    pub filter: &'a str,
    /// Column name and whether the order is descending.
    pub sort: Option<(&'a str, bool)>,
}

/// A database connection that only reads.
pub struct Db {
    conn: Connection,
}

/// `name` as a quoted SQL identifier.
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `text` as a `LIKE` pattern that matches it anywhere, with `\` as the escape character.
fn pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('%');
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// A `file:` URI for the absolute `path` that opens it with `immutable=1`.
fn immutable_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    let bytes = path.to_string_lossy().replace('\\', "/").into_bytes();
    let mut uri = String::from("file://");
    if bytes.first() != Some(&b'/') {
        uri.push('/');
    }
    for b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// `text` cut to `max` characters, the last of them an ellipsis when it was longer.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some(_) => {
            let end = text
                .char_indices()
                .nth(max - 1)
                .map_or(text.len(), |(i, _)| i);
            format!("{}…", &text[..end])
        }
    }
}

impl Db {
    /// Opens the file at `path` read-only.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        let mut head = [0; 20];
        let mut file = File::open(path).map_err(OpenError::Io)?;
        if file.read_exact(&mut head).is_err() || !head.starts_with(HEADER) {
            return Err(OpenError::NotSqlite);
        }
        drop(file);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let sibling = |suffix: &str| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            Path::new(&name).exists()
        };
        // A read-only connection to a database in WAL mode creates the -wal and -shm files
        // when they are missing and leaves them behind. Without both, no program has the
        // database open, and reading the main file without locks sees all of it.
        let wal = head[18] == 2 || head[19] == 2;
        let conn = if wal && !(sibling("-wal") && sibling("-shm")) {
            Connection::open_with_flags(immutable_uri(path), flags | OpenFlags::SQLITE_OPEN_URI)?
        } else {
            Connection::open_with_flags(path, flags)?
        };
        Self::guard(conn)
    }

    /// Opens a copy of a database file held in memory, read-only.
    pub fn from_bytes(mut bytes: Vec<u8>) -> Result<Self, OpenError> {
        if !bytes.starts_with(HEADER) {
            return Err(OpenError::NotSqlite);
        }
        // An in-memory database cannot use a write-ahead log. Bytes 18 and 19 select the
        // rollback journal, and the copy holds only the main file, so nothing is lost.
        if bytes.len() > 19 {
            bytes[18] = 1;
            bytes[19] = 1;
        }
        let mut conn = Connection::open_in_memory()?;
        conn.deserialize_read_exact(MAIN_DB, bytes.as_slice(), bytes.len(), true)?;
        drop(bytes);
        Self::guard(conn)
    }

    /// Forbids writes on `conn` and reads the schema once, so a damaged or encrypted file
    /// fails here.
    fn guard(conn: Connection) -> Result<Self, OpenError> {
        conn.execute_batch("PRAGMA query_only = ON; PRAGMA trusted_schema = OFF;")?;
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        Ok(Self { conn })
    }

    /// Tables and views by name, at most `max`, and how many there are.
    pub fn objects(&self, max: usize) -> rusqlite::Result<(Vec<Object>, usize)> {
        let mut stmt = self.conn.prepare(
            "SELECT name, type = 'view' FROM sqlite_schema \
             WHERE type IN ('table', 'view') ORDER BY name",
        )?;
        let mut rows = stmt.query([])?;
        let (mut list, mut total) = (Vec::new(), 0);
        while let Some(row) = rows.next()? {
            total += 1;
            if list.len() < max {
                list.push(Object {
                    name: row.get(0)?,
                    view: row.get(1)?,
                });
            }
        }
        Ok((list, total))
    }

    /// The columns of `object` that `SELECT *` returns, generated columns included.
    pub fn columns(&self, object: &str) -> rusqlite::Result<Vec<Column>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_xinfo(?1) WHERE hidden <> 1")?;
        stmt.query_map([object], |row| {
            Ok(Column {
                name: row.get(0)?,
                kind: row.get(1)?,
                not_null: row.get(2)?,
                default: row.get(3)?,
                key: row.get(4)?,
            })
        })?
        .collect()
    }

    /// The indexes of `object`, at most `max`, and how many there are.
    pub fn indexes(&self, object: &str, max: usize) -> rusqlite::Result<(Vec<Index>, usize)> {
        let mut list = Vec::new();
        let mut total = 0;
        let mut stmt = self
            .conn
            .prepare("SELECT name, \"unique\" FROM pragma_index_list(?1) ORDER BY name")?;
        let mut parts = self
            .conn
            .prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")?;
        let mut rows = stmt.query([object])?;
        while let Some(row) = rows.next()? {
            total += 1;
            if list.len() == max {
                continue;
            }
            let name: String = row.get(0)?;
            let columns = parts
                .query_map([&name], |r| r.get::<_, Option<String>>(0))?
                .map(|c| c.map(Option::unwrap_or_default))
                .collect::<rusqlite::Result<_>>()?;
            list.push(Index {
                name,
                unique: row.get(1)?,
                columns,
            });
        }
        Ok((list, total))
    }

    /// The `CREATE` statements of `object` and of its indexes, triggers and other entries.
    pub fn sql(&self, object: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT sql FROM sqlite_schema WHERE tbl_name = ?1 AND sql IS NOT NULL \
             ORDER BY name <> ?1, type, name",
        )?;
        stmt.query_map([object], |row| row.get(0))?.collect()
    }

    /// The SQL after `FROM` shared by [`Db::rows`] and [`Db::count`], and whether it binds
    /// the filter pattern as `?1`.
    fn source(query: &Query) -> (String, bool) {
        let mut sql = quote(query.object);
        let filtered = !query.filter.is_empty() && !query.searched.is_empty();
        if filtered {
            let terms: Vec<String> = (query.searched.iter())
                .map(|c| format!("{} LIKE ?1 ESCAPE '\\'", quote(c)))
                .collect();
            sql.push_str(&format!(" WHERE {}", terms.join(" OR ")));
        }
        (sql, filtered)
    }

    /// Up to `limit` rows from `offset` on.
    pub fn rows(&self, query: &Query, offset: u64, limit: u64) -> rusqlite::Result<Vec<Vec<Cell>>> {
        let (source, filtered) = Self::source(query);
        let columns: Vec<String> = query.columns.iter().map(|c| quote(c)).collect();
        let mut sql = format!("SELECT {} FROM {source}", columns.join(", "));
        if let Some((column, descending)) = query.sort {
            let order = if descending { "DESC" } else { "ASC" };
            sql.push_str(&format!(" ORDER BY {} {order}", quote(column)));
        }
        let at = if filtered { 2 } else { 1 };
        sql.push_str(&format!(" LIMIT ?{at} OFFSET ?{}", at + 1));
        let mut stmt = self.conn.prepare(&sql)?;
        let mut params: Vec<rusqlite::types::Value> = Vec::new();
        if filtered {
            params.push(pattern(query.filter).into());
        }
        params.push((limit.min(i64::MAX as u64) as i64).into());
        params.push((offset.min(i64::MAX as u64) as i64).into());
        let count = query.columns.len();
        let mut rows = stmt.query(params_from_iter(params))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let cells = (0..count)
                .map(|i| row.get_ref(i).map(cell))
                .collect::<rusqlite::Result<_>>()?;
            out.push(cells);
        }
        Ok(out)
    }

    /// The number of rows, at most [`MAX_COUNT`] + 1.
    pub fn count(&self, query: &Query) -> rusqlite::Result<u64> {
        let (source, filtered) = Self::source(query);
        let sql = format!(
            "SELECT count(*) FROM (SELECT 1 FROM {source} LIMIT {})",
            MAX_COUNT + 1
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let count: i64 = if filtered {
            stmt.query_row([pattern(query.filter)], |row| row.get(0))?
        } else {
            stmt.query_row([], |row| row.get(0))?
        };
        Ok(count.max(0) as u64)
    }
}

fn cell(value: ValueRef) -> Cell {
    match value {
        ValueRef::Null => Cell::Null,
        ValueRef::Integer(n) => Cell::Text(n.to_string()),
        ValueRef::Real(n) => Cell::Text(format!("{n:?}")),
        ValueRef::Text(bytes) => {
            // Each character takes at most 4 bytes, so the prefix holds more than MAX_CELL
            // characters whenever it is cut.
            let prefix = &bytes[..bytes.len().min(4 * (MAX_CELL + 1))];
            Cell::Text(clip(&String::from_utf8_lossy(prefix), MAX_CELL))
        }
        ValueRef::Blob(bytes) => Cell::Blob(bytes.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_leaves_the_database_and_its_folder_unchanged() {
        let dir = std::env::temp_dir().join(format!("winc-sqlite-viewer {}%", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a b%.db");
        let writer = Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL; CREATE TABLE t(x); INSERT INTO t VALUES ('a');",
            )
            .unwrap();
        drop(writer);
        let before = std::fs::read(&path).unwrap();
        let db = Db::open(&path).unwrap();
        let query = Query {
            object: "t",
            columns: &["x"],
            searched: &["x"],
            filter: "a",
            sort: None,
        };
        assert_eq!(db.count(&query).unwrap(), 1);
        assert!(db.conn.execute("INSERT INTO t VALUES ('b')", []).is_err());
        drop(db);
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a b%.db"]);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
