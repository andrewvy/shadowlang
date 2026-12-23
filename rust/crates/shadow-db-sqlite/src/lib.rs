//! SQLite driver for Shadowlang typed tables. A crate of
//! its own with its own version: the engine (shadow-db) reaches it only through the
//! driver interface and knows nothing about SQLite.
//!
//! URLs: sqlite:<file>, sqlite::memory:, or a path ending in .db / .sqlite.
//! Uses its own SQLite build (rusqlite, bundled), the same on every platform.

use rusqlite::config::DbConfig;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, params_from_iter};
use shadow_db::driver::{Answer, Database, Dialect, DriverModule, Failed, Kind, Lock, SqlDriver, SqlRow, SqlValue, Stmt, Why};
use shadow_runtime::cells::Dec;
use shadow_runtime::co::co_await;
use shadow_runtime::plan::small;
use std::cmp::Ordering;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as Turns, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

pub const VERSION: &str = "0.5.0";

pub static DIALECT: Dialect = Dialect {
    name: "sqlite",
    type_of: |k| match k {
        Kind::Int => "INTEGER",
        Kind::Text => "TEXT",
        Kind::Bool => "INTEGER",
        Kind::Bytes => "BLOB",
        Kind::Json | Kind::Dec => "TEXT",
    },
    check: |k, c| match k {
        Kind::Bool => Some(format!("{c} IN (0, 1)")),
        Kind::Json => Some(format!("json_valid({c})")),
        _ => None,
    },
    param: |_| "?".into(),
    // STRICT: a column holds only its declared type.
    table_suffix: " STRICT",
    // One connection per process writes, and IMMEDIATE takes the file's write lock at BEGIN, so
    // two processes queue up too: every transaction that writes runs alone. One that only reads
    // sees all as of its first statement, and waits for nobody.
    begin: |lock, isolated| match (lock, isolated) {
        (Lock::Shared, false) => &["BEGIN"],
        _ => &["BEGIN IMMEDIATE"],
    },
    // BINARY, the default, compares UTF-8 bytes: code point order.
    text_order: "",
    // Named by our own statements alone, and by an index of decimals: another tool, which doesn't
    // know it, can read the table of one but not write to it.
    dec_order: " COLLATE shadow_dec",
    find_text: "instr",
    // SQLite's own `lower` knows only the letters of ASCII.
    lower_text: "shadow_lower",
    no_limit: "-1",
    // A reference has the name of its first trigger.
    indexes: "SELECT tbl_name AS \"table\", name FROM sqlite_schema WHERE type IN ('index', 'trigger')",
};

pub static DRIVER: DriverModule = DriverModule { api: 10, name: "sqlite", version: VERSION, schemes: &["sqlite"], open };

struct Sqlite {
    db: Connection,
}

impl Sqlite {
    fn open(file: &str) -> rusqlite::Result<Sqlite> {
        let db = if file == ":memory:" { Connection::open_in_memory() } else { Connection::open(file) }?;
        db.execute_batch("PRAGMA busy_timeout = 10000; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL")?;
        // A quoted name is never a text: a column this connection doesn't know yet, because another
        // has changed the table since, makes it look again.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
        db.create_collation("shadow_dec", by_value)?;
        // For our own statements alone too (`DIRECTONLY`), not for what a table is made of.
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_DIRECTONLY;
        db.create_scalar_function("shadow_lower", 1, flags, |c| match c.get_raw(0) {
            ValueRef::Text(t) => Ok(Some(small(&String::from_utf8_lossy(t)))),
            _ => Ok(None),
        })?;
        db.set_prepared_statement_cache_capacity(500);
        Ok(Sqlite { db })
    }
}

/// The order of decimals. Whatever else another tool has put there comes first.
fn by_value(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.parse::<Dec>().ok(), b.parse::<Dec>().ok());
    if x.is_none() && y.is_none() { a.cmp(b) } else { x.cmp(&y) }
}

fn to_sql(v: &SqlValue) -> ToSqlOutput<'_> {
    ToSqlOutput::Borrowed(match v {
        SqlValue::Null => ValueRef::Null,
        SqlValue::Int(n) => ValueRef::Integer(*n),
        SqlValue::Real(f) => ValueRef::Real(*f),
        SqlValue::Text(s) => ValueRef::Text(s.as_bytes()),
        SqlValue::Bool(b) => ValueRef::Integer(*b as i64),
        SqlValue::Bytes(b) => ValueRef::Blob(b),
    })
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

impl Sqlite {
    fn all(&mut self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, String> {
        let mut st = self.db.prepare_cached(sql).map_err(|e| e.to_string())?;
        let mut rows = st.query(params_from_iter(params.iter().map(to_sql))).map_err(|e| e.to_string())?;
        let mut names: Vec<String> = vec![];
        let mut out = vec![];
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            if names.is_empty() {
                // Not before the first row: a table changed since is only noticed on the way to it.
                names = r.as_ref().column_names().into_iter().map(str::to_string).collect();
            }
            let mut row = SqlRow::new();
            for (i, n) in names.iter().enumerate() {
                row.insert(n.clone(), from_sql(r.get_ref(i).map_err(|e| e.to_string())?));
            }
            out.push(row);
        }
        Ok(out)
    }

    /// Run one statement that gives no rows: how many it changed.
    fn execute(&mut self, sql: &str, params: &[SqlValue]) -> Result<usize, Failed> {
        let mut st = self.db.prepare_cached(sql).map_err(|e| e.to_string())?;
        let done = st.execute(params_from_iter(params.iter().map(to_sql)));
        drop(st);
        done.map_err(|e| Failed { message: e.to_string(), why: self.why(&e) })
    }

    /// SQLite says which index two rows would be alike in by the index's name, or if it is on
    /// columns alone, by those: `UNIQUE constraint failed: people.email, people.city`.
    fn why(&self, e: &rusqlite::Error) -> Why {
        const NAMED: &str = "SELECT i.name FROM sqlite_schema AS t, pragma_index_list(t.name) AS i WHERE t.type = 'table' AND i.\"unique\" \
            AND ?1 = (SELECT group_concat(t.name || '.' || c.name, ', ' ORDER BY c.seqno) FROM pragma_index_info(i.name) AS c)";
        let rusqlite::Error::SqliteFailure(code, Some(message)) = e else { return Why::Other };
        if code.code == rusqlite::ErrorCode::DatabaseBusy {
            return Why::Locked;
        }
        if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER {
            // One that keeps a reference fails with its own name (`shadow_db::sql`).
            let deleted = message.strip_suffix("_delete");
            let name = deleted.or(message.strip_suffix("_update")).unwrap_or(message);
            return Why::Refers { name: name.into(), deleted: deleted.is_some() };
        }
        if code.extended_code != rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE {
            return Why::Other;
        }
        let on = message.strip_prefix("UNIQUE constraint failed: ").unwrap_or_default();
        let named = on.strip_prefix("index '").and_then(|n| n.strip_suffix('\'')).map(str::to_string);
        named.or_else(|| self.db.query_row(NAMED, [on], |r| r.get(0)).ok()).map_or(Why::Other, |index| Why::Alike { index })
    }

    fn run(&mut self, s: &Stmt) -> Result<Answer, Failed> {
        let mut out = Answer::default();
        if let Stmt::CreateReference { name, table, column, to, key, later: false } = s {
            // The triggers look only at what is written from now on.
            let missing = Stmt::CountMissing { table: table.clone(), column: column.clone(), to: to.clone(), key: key.clone() };
            if self.run(&missing)?.rows.first().and_then(|r| r.get("n")) != Some(&SqlValue::Int(0)) {
                return Err(Failed {
                    message: format!("{table} has rows without the one they refer to"),
                    why: Why::Refers { name: name.clone(), deleted: false },
                });
            }
        }
        for (sql, params) in shadow_db::sql::render(&DIALECT, s) {
            match s {
                Stmt::Select { .. } | Stmt::Count { .. } | Stmt::CountAlike { .. } | Stmt::CountMissing { .. } | Stmt::Indexes { .. } => {
                    out.rows = self.all(&sql, &params)?
                }
                Stmt::Expect { table, .. } if self.all(&sql, &params)?.is_empty() => {
                    return Err(Failed { message: format!("{table} holds no such row"), why: Why::Unmet });
                }
                Stmt::Expect { .. } => {}
                Stmt::Insert { .. } | Stmt::InsertMany { .. } | Stmt::Delete { .. } | Stmt::Clear { .. } => out.changed += self.execute(&sql, &params)?,
                Stmt::Create { .. }
                | Stmt::Drop { .. }
                | Stmt::Rename { .. }
                | Stmt::CreateIndex { .. }
                | Stmt::DropIndex { .. }
                | Stmt::CreateReference { .. }
                | Stmt::DropReference { .. } => {
                    self.db.execute_batch(&sql).map_err(|e| e.to_string())?;
                    // Statements prepared before may describe the old table.
                    self.db.flush_prepared_statement_cache();
                }
                _ => {
                    self.execute(&sql, &params)?;
                }
            }
        }
        Ok(out)
    }

    fn run_all(&mut self, all: &[Stmt]) -> Result<Vec<Answer>, Failed> {
        let whole = all.len() > 1 && self.db.is_autocommit() && !matches!(all[0], Stmt::Begin { .. });
        if whole {
            // What it reads is all of one moment, and it doesn't wait for one that writes.
            self.execute("BEGIN", &[])?;
        }
        let out: Result<Vec<Answer>, Failed> = all.iter().map(|s| self.run(s)).collect();
        if whole && out.is_ok() {
            self.execute("COMMIT", &[])?;
        } else if whole {
            let _ = self.execute("ROLLBACK", &[]);
        }
        out
    }
}

/// A connection lent to one caller at a time.
struct Lent<C: DerefMut<Target = Sqlite>>(C);

impl<C: DerefMut<Target = Sqlite> + Send> SqlDriver for Lent<C> {
    fn run_all(&mut self, all: &[Stmt]) -> Result<Vec<Answer>, Failed> {
        self.0.run_all(all)
    }
    fn inspect(&mut self, sql: &str) -> Result<Vec<SqlRow>, String> {
        self.0.all(sql, &[])
    }
}

impl<C: DerefMut<Target = Sqlite>> Drop for Lent<C> {
    fn drop(&mut self) {
        if !self.0.db.is_autocommit() {
            let _ = self.0.db.execute_batch("ROLLBACK");
        }
    }
}

/// Connections that only read, opened as they are needed, one for each core at most: they wait
/// neither for each other nor for the one that writes, and see what it has committed.
struct Readers {
    file: String,
    idle: Mutex<Vec<Sqlite>>,
    turns: Arc<Semaphore>,
}

impl Readers {
    fn new(file: &str) -> Readers {
        let most = std::thread::available_parallelism().map_or(2, |n| n.get());
        Readers { file: file.into(), idle: Mutex::default(), turns: Arc::new(Semaphore::new(most)) }
    }

    fn lend(self: Arc<Self>) -> Result<Reader, String> {
        let turn = match self.turns.clone().try_acquire_owned() {
            Ok(t) => t,
            Err(_) => co_await(self.turns.clone().acquire_owned()).map_err(|e| e.to_string())?,
        };
        let idle = self.idle.lock().unwrap().pop();
        let c = match idle {
            Some(c) => c,
            None => Sqlite::open(&self.file)
                .and_then(|c| c.db.execute_batch("PRAGMA query_only = ON").map(|_| c))
                .map_err(|e| format!("could not open sqlite:{}: {e}", self.file))?,
        };
        Ok(Reader { c: Some(c), of: self, _turn: turn })
    }
}

struct Reader {
    /// There until it is given back.
    c: Option<Sqlite>,
    of: Arc<Readers>,
    _turn: OwnedSemaphorePermit,
}

impl Deref for Reader {
    type Target = Sqlite;
    fn deref(&self) -> &Sqlite {
        self.c.as_ref().expect("a reader holds its connection")
    }
}

impl DerefMut for Reader {
    fn deref_mut(&mut self) -> &mut Sqlite {
        self.c.as_mut().expect("a reader holds its connection")
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.of.idle.lock().unwrap().extend(self.c.take());
    }
}

struct File {
    /// None for a database in memory, which other connections can't see, or without WAL.
    readers: Option<Arc<Readers>>,
    writer: Arc<Turns<Sqlite>>,
    where_: String,
}

impl File {
    fn writer(&self) -> OwnedMutexGuard<Sqlite> {
        let w = self.writer.clone();
        w.clone().try_lock_owned().unwrap_or_else(|_| co_await(w.lock_owned()))
    }
}

impl Database for File {
    fn engine(&self) -> &'static str {
        "sqlite"
    }
    fn where_(&self) -> &str {
        &self.where_
    }
    fn connect(&self) -> Result<Box<dyn SqlDriver>, String> {
        Ok(Box::new(Lent(self.writer())))
    }
    fn reader(&self) -> Result<Box<dyn SqlDriver>, String> {
        match &self.readers {
            Some(r) => Ok(Box::new(Lent(r.clone().lend()?))),
            None => self.connect(),
        }
    }
    fn close(&self) -> Result<(), String> {
        if let Some(r) = &self.readers {
            r.idle.lock().unwrap().clear();
        }
        self.writer().db.flush_prepared_statement_cache();
        Ok(())
    }
}

/// The file that a database's URL names: `sqlite:<file>`, or the file alone.
fn file_of(url: &str) -> &str {
    let named = url.len() > 7 && url.get(..7).is_some_and(|u| u.eq_ignore_ascii_case("sqlite:"));
    if named { &url[7..] } else { url }
}

fn open(url: &str) -> Result<Box<dyn Database>, String> {
    let file = file_of(url);
    let c = Sqlite::open(file).map_err(|e| format!("could not open sqlite:{file}: {e}"))?;
    // Its whole path. A database in memory, or a nameless one, has none.
    let path = c.db.path().filter(|p| !p.is_empty()).map(str::to_string);
    // WAL: those that read (this server's, a backup, the sqlite3 shell) never block the one that
    // writes, nor it them. Some file systems can't have it.
    let mode: rusqlite::Result<String> = c.db.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0));
    let wal = mode.map_err(|e| format!("could not set up sqlite:{file}: {e}"))? == "wal";
    let readers = path.filter(|_| wal).map(|p| Arc::new(Readers::new(&p)));
    let where_ = if file == ":memory:" { "sqlite in memory".to_string() } else { format!("sqlite:{file}") };
    Ok(Box::new(File { readers, writer: Arc::new(Turns::new(c)), where_ }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_can_have_any_name() {
        for (url, file) in [
            ("sqlite:data/app.db", "data/app.db"),
            ("SQLite:a.db", "a.db"),
            ("sqlite:", "sqlite:"),
            ("app.db", "app.db"),
            ("küchen.db", "küchen.db"),
            ("notizä.db", "notizä.db"),
        ] {
            assert_eq!(file_of(url), file);
        }
    }
}
