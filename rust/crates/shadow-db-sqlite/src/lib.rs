//! SQLite driver for Shadowlang typed tables. A crate of
//! its own with its own version: the engine (shadow-db) reaches it only through the
//! driver interface and knows nothing about SQLite.
//!
//! URLs: sqlite:<file>, sqlite::memory:, or a path ending in .db / .sqlite.
//! Uses its own SQLite build (rusqlite, bundled), the same on every platform.

use rusqlite::types::{Value as Sv, ValueRef};
use rusqlite::{Connection, params_from_iter};
use shadow_db::driver::{Answer, Database, Dialect, DriverModule, Failed, Kind, SqlDriver, SqlRow, SqlValue, Stmt};
use std::sync::Arc;

pub const VERSION: &str = "0.2.0";

pub static DIALECT: Dialect = Dialect {
    name: "sqlite",
    type_of: |k| match k {
        Kind::Int => "INTEGER",
        Kind::Text => "TEXT",
        Kind::Bool => "INTEGER",
        Kind::Bytes => "BLOB",
        Kind::Json => "TEXT",
    },
    check: |k, c| match k {
        Kind::Bool => Some(format!("{c} IN (0, 1)")),
        Kind::Json => Some(format!("json_valid({c})")),
        _ => None,
    },
    param: |_| "?".into(),
    // STRICT: a column holds only its declared type.
    table_suffix: " STRICT",
    // One connection per process, and IMMEDIATE takes the file's write lock at BEGIN, so two
    // processes queue up too: every transaction runs alone.
    begin: |_, _| &["BEGIN IMMEDIATE"],
    // BINARY, the default, compares UTF-8 bytes: code point order.
    text_order: "",
    find_text: "instr",
    no_limit: "-1",
};

pub static DRIVER: DriverModule = DriverModule { api: 4, name: "sqlite", version: VERSION, schemes: &["sqlite"], open };

struct Sqlite {
    db: Connection,
}

fn to_sql(v: &SqlValue) -> Sv {
    match v {
        SqlValue::Null => Sv::Null,
        SqlValue::Int(n) => Sv::Integer(*n),
        SqlValue::Real(f) => Sv::Real(*f),
        SqlValue::Text(s) => Sv::Text(s.clone()),
        SqlValue::Bool(b) => Sv::Integer(*b as i64),
        SqlValue::Bytes(b) => Sv::Blob(b.clone()),
    }
}

fn from_sql(v: ValueRef<'_>) -> SqlValue {
    match v {
        ValueRef::Null => SqlValue::Null,
        ValueRef::Integer(n) => SqlValue::Int(n),
        ValueRef::Real(f) => SqlValue::Real(f),
        ValueRef::Text(t) => SqlValue::Text(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => SqlValue::Bytes(b.to_vec()),
    }
}

fn is_ddl(sql: &str) -> bool {
    let w = sql.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    matches!(w.as_str(), "CREATE" | "DROP" | "ALTER")
}

impl Sqlite {
    fn all(&mut self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, String> {
        let mut st = self.db.prepare_cached(sql).map_err(|e| e.to_string())?;
        let names: Vec<String> = st.column_names().into_iter().map(str::to_string).collect();
        let mut rows = st.query(params_from_iter(params.iter().map(to_sql))).map_err(|e| e.to_string())?;
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let mut row = SqlRow::new();
            for (i, n) in names.iter().enumerate() {
                row.insert(n.clone(), from_sql(r.get_ref(i).map_err(|e| e.to_string())?));
            }
            out.push(row);
        }
        Ok(out)
    }

    fn run(&mut self, s: &Stmt) -> Result<Answer, String> {
        let mut out = Answer::default();
        for (sql, params) in shadow_db::sql::render(&DIALECT, s) {
            match s {
                Stmt::Select { .. } | Stmt::Count { .. } => out.rows = self.all(&sql, &params)?,
                Stmt::Insert { .. } | Stmt::InsertMany { .. } | Stmt::Delete { .. } => {
                    let mut st = self.db.prepare_cached(&sql).map_err(|e| e.to_string())?;
                    out.changed += st.execute(params_from_iter(params.iter().map(to_sql))).map_err(|e| e.to_string())?;
                }
                _ => {
                    self.db.execute_batch(&sql).map_err(|e| e.to_string())?;
                    // A table was made, dropped or renamed: statements prepared before may describe the old one.
                    if is_ddl(&sql) {
                        self.db.flush_prepared_statement_cache();
                    }
                }
            }
        }
        Ok(out)
    }
}

/// The one connection, lent to one caller at a time.
struct Lent(tokio::sync::OwnedMutexGuard<Sqlite>);

impl SqlDriver for Lent {
    fn run(&mut self, s: &Stmt) -> Result<Answer, Failed> {
        Ok(self.0.run(s)?)
    }
    fn inspect(&mut self, sql: &str) -> Result<Vec<SqlRow>, String> {
        self.0.all(sql, &[])
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if !self.0.db.is_autocommit() {
            let _ = self.0.db.execute_batch("ROLLBACK");
        }
    }
}

struct File {
    conn: Arc<tokio::sync::Mutex<Sqlite>>,
    where_: String,
}

impl Database for File {
    fn engine(&self) -> &'static str {
        "sqlite"
    }
    fn where_(&self) -> &str {
        &self.where_
    }
    fn connect(&self) -> Result<Box<dyn SqlDriver>, String> {
        let m = self.conn.clone();
        Ok(Box::new(Lent(shadow_runtime::co::co_await(async move { m.lock_owned().await }))))
    }
    fn close(&self) -> Result<(), String> {
        let m = self.conn.clone();
        shadow_runtime::co::co_await(async move { m.lock_owned().await }).db.flush_prepared_statement_cache();
        Ok(())
    }
}

fn open(url: &str) -> Result<Box<dyn Database>, String> {
    let file = if url.len() > 7 && url[..7].eq_ignore_ascii_case("sqlite:") { &url[7..] } else { url };
    let db =
        if file == ":memory:" { Connection::open_in_memory() } else { Connection::open(file) }.map_err(|e| format!("could not open sqlite:{file}: {e}"))?;
    let setup = || -> rusqlite::Result<()> {
        // WAL: other readers (backups, the sqlite3 shell) never block the server, nor it them.
        if file != ":memory:" {
            db.pragma_update(None, "journal_mode", "WAL")?;
        }
        db.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL")?;
        db.set_prepared_statement_cache_capacity(500);
        Ok(())
    };
    setup().map_err(|e| format!("could not set up sqlite:{file}: {e}"))?;
    let where_ = if file == ":memory:" { "sqlite in memory".to_string() } else { format!("sqlite:{file}") };
    Ok(Box::new(File { conn: Arc::new(tokio::sync::Mutex::new(Sqlite { db })), where_ }))
}
