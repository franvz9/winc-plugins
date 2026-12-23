# SQLite Viewer

English · [简体中文](README.zh-CN.md)

Browse SQLite databases in Winc without changing them. Once approved, the plugin opens
`*.db`, `*.sqlite` and `*.sqlite3` files. Use **Open With** to open such a file another way.
A file that does not start with the SQLite 3 header shows a message instead of a table.

The manifest requires Winc `>=0.3.602`.

## Requirements

The plugin runs the native program `.winc-bin/winc-sqlite-viewer` (`winc-sqlite-viewer.exe`
on Windows) on the computer running Winc. SQLite is built into the program, so nothing else
needs to be installed. For an SSH project, Winc copies the database to this computer first.

## Browsing

Pick a table or view from the **Table** list. The **Data** tab shows its rows a page at a time.
**Previous** and **Next** move between pages and the line between them counts the rows.

- **Sort by** orders the rows by one column, ascending or descending.
- **Filter** keeps the rows where any text column contains the typed text. Press Enter to
  apply it. `%` and `_` match themselves. Case is ignored for ASCII letters only.
- `NULL` stands for a missing value. A blob shows its size instead of its bytes.

The **Structure** tab lists the columns with their type, not null flag, default value and
position in the primary key, then the indexes and the `CREATE` statements of the table,
its indexes and triggers.

## Read-only access

The database is opened with SQLite's read-only flag and `PRAGMA query_only`, so the plugin
cannot write to it. A database in WAL mode that no program has open is read without locks,
so SQLite creates no `-wal` or `-shm` file beside it. A database another program is using
is read with the usual shared locks and shows that program's committed changes on the next
page, sort or filter.

## Limits

- The **Table** list holds the first 1,000 tables and views by name.
- Data pages show up to 100 rows and the first 256 columns, and at most 10,000 cells.
  A wider table shows fewer rows per page. **Sort by** lists the shown columns. The filter
  searches every text column, shown or not.
- A value shows at most 2,000 characters. When a page holds a lot of text, long values are
  shortened further so the page stays under Winc's text limit. Shortened values end with `…`.
- Row counts stop at 1,000,000 and show `1000000+` beyond that.
- Sorting or filtering a very large table reads the whole table, which can take a while.
