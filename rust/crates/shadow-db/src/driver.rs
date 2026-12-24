//! The database driver interface: the one stable line between the runtime and a database.
//! The engine decides what happens (which tables exist, their columns, which rows to read and
//! write, when a transaction starts and ends); the driver decides how to say it to its database.
//! What crosses the line is a statement as data ([`Stmt`]): never SQL text. Each driver writes
//! its own SQL, DDL included, so SQLite, Postgres and later MySQL can each migrate their own way.
//!
//! - Drivers are compiled in and chosen by URL scheme. The bundled SQLite driver writes its SQL
//!   in Rust ([`crate::sql`]); the Postgres driver writes its SQL in Shadowlang
//!   (`shadowlang/postgres`) and runs it in a sandbox of its own.
//! - A [`Database`] hands out connections ([`SqlDriver`]): one at a time for SQLite, from a pool
//!   for a database server. A connection is the engine's alone until it lets go of it.
//! - The interface is synchronous. The evaluator runs each request in a coroutine on an
//!   evaluation thread, and a network driver waits with `shadow_runtime::co::co_await`, which
//!   suspends only the request's coroutine.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_core::error::ShadowError;
use shadow_lang::core::sql_name;
use std::borrow::Cow;

/// The interface version this runtime speaks. Bumped only for a change drivers must follow.
/// 2: statements as data ([`Stmt`]) instead of SQL text, and databases that pool connections.
/// 3: [`Stmt::InsertMany`], and [`Order`] says whether the column can be NULL.
/// 4: isolated transactions ([`Stmt::Begin`]) and parts of one ([`Stmt::Save`]), and an error
/// says whether another transaction got in the way ([`Failed`]).
/// 5: several statements at once ([`SqlDriver::run_all`]), [`Stmt::Expect`], [`Why`] a statement
/// failed, and connections that only read ([`Database::reader`]).
/// 6: [`Order`] may say where each value of the column goes, and a condition or a sort may read a
/// value inside a column that holds JSON ([`Place`]).
/// 7: decimals ([`Kind::Dec`]).
/// 8: [`Expr::ContainsIgnoreCase`].
/// 9: indexes ([`Stmt::CreateIndex`], [`Why::Alike`]), the parts of a transaction by number, and
/// no `StartsWith`: the engine asks for a range, which an index finds.
/// 10: references from one table to another ([`Stmt::CreateReference`], [`Why::Refers`]).
pub const DRIVER_API: u32 = 10;

/// How a Shadowlang value is kept in one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Int,
    Text,
    Bool,
    Bytes,
    Json,
    /// A decimal, which comes and goes as text: `3.50`. It keeps its zeros and compares by what
    /// it is, the same as 3.5.
    Dec,
}

/// A value as a database holds it.
#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bool(bool),
    Bytes(Vec<u8>),
}

/// One row, by column name, in the order the statement named the columns.
pub type SqlRow = IndexMap<String, SqlValue>;

/// One column of a table the engine creates.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnSpec {
    pub name: String,
    pub kind: Kind,
    pub nullable: bool,
}

/// What a condition or a sort reads of a row: a column, or a value inside one that holds JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub col: String,
    /// The names of the objects' members to follow from there, each a record's field. None: the column.
    pub path: Vec<String>,
}

impl From<&str> for Place {
    fn from(col: &str) -> Place {
        Place { col: col.into(), path: vec![] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A condition on a table's columns. The engine writes it so it is true or false, never NULL
/// (it says where a column may be NULL), so a driver renders it as it reads.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    True,
    False,
    /// `column op value`. The value is never Null. Text compares by code point.
    Cmp {
        col: Place,
        kind: Kind,
        op: Cmp,
        value: SqlValue,
    },
    /// The column is NULL, or the value inside it is JSON's null.
    IsNull(Place),
    NotNull(Place),
    /// The column holds one of these values (at least one, none Null).
    In {
        col: Place,
        kind: Kind,
        values: Vec<SqlValue>,
    },
    /// The text column contains this text anywhere (case-sensitive).
    Contains {
        col: Place,
        text: String,
    },
    /// The same as `Contains`, with both in small letters.
    ContainsIgnoreCase {
        col: Place,
        text: String,
    },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

/// One ORDER BY term. Ascending puts NULLs first, descending puts them last (None comes
/// before every value). Text orders by code point.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub col: Place,
    pub kind: Kind,
    pub desc: bool,
    /// Whether the column can be NULL. Where it can't, a driver need not say where NULLs go, so
    /// that an index in the database's own order serves.
    pub nullable: bool,
    /// If the column isn't sorted by its values: where each of them goes (NULL isn't among them).
    pub ranks: Vec<(SqlValue, i64)>,
}

/// What an insert does when a row with the same key is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// Fail the statement.
    Fail,
    /// Insert nothing (and say 0 rows changed).
    Ignore,
    /// Replace every column but the key's with the new row's.
    Update,
}

/// Which lock a transaction takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// A request's: they share it.
    Shared,
    /// A migration takes it alone, so no request runs on a table while it is rewritten, and two
    /// servers never migrate at once.
    Migration,
    /// To make tables, and change none: one server at a time, and not during a migration. Requests
    /// go on. (The engine's own may be among them, so a driver can't lock one of those yet.)
    Setup,
}

/// What the engine asks a connection to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    /// Start a transaction. One that is `isolated` sees the database as of one moment, no earlier
    /// than when it has its lock, and goes in only if it and the others that did could have run one
    /// after the other. If they could not, one of its statements (or its commit) fails with a
    /// conflict ([`Failed`]).
    Begin {
        lock: Lock,
        isolated: bool,
    },
    Commit,
    Rollback,
    /// Start a part of the transaction that can be taken back on its own. They are numbered by how
    /// deep they are: 1 is a part of the transaction itself, 2 one of that part.
    Save(usize),
    /// End a part, and those in it that have not ended, taking back what was done in it. That also
    /// mends a transaction in which a statement since has failed.
    Undo(usize),
    /// The same, keeping what was done in it.
    Keep(usize),
    /// Create a table. `key` names the primary key's columns.
    Create {
        table: String,
        columns: Vec<ColumnSpec>,
        key: Vec<String>,
        if_missing: bool,
    },
    Drop {
        table: String,
        if_exists: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    /// Create an index of a table, which finds rows by these columns and gives them in this order.
    /// Its columns are written as a condition or a sort writes them, or it would not serve. If it
    /// is `unique`, no two rows may hold the same in all of them (NULL is not the same as NULL): a
    /// statement that would make it so fails ([`Why::Alike`]), and so does this one.
    CreateIndex {
        name: String,
        table: String,
        columns: Vec<Order>,
        unique: bool,
    },
    DropIndex {
        name: String,
    },
    /// The indexes of these tables, the database's own among them, and their references
    /// ([`Stmt::CreateReference`]), as rows with the columns `table`, called what it is here, and
    /// `name`. It may give more, and those of other tables too.
    Indexes {
        tables: Vec<String>,
    },
    /// Keep a reference: what the table's `column` holds, if it isn't NULL, is in the column `key`
    /// of the table `to`, its primary key. A statement that leaves a row without the one it refers
    /// to fails ([`Why::Refers`]). This one fails too if there is such a row, unless `later` says
    /// that it is only for what is written from now on.
    CreateReference {
        name: String,
        table: String,
        column: String,
        to: String,
        key: String,
        later: bool,
    },
    DropReference {
        name: String,
        table: String,
    },
    /// How many rows a reference like that would find without the one they refer to, answered as one
    /// row with the column `n`.
    CountMissing {
        table: String,
        column: String,
        to: String,
        key: String,
    },
    /// Until [`Stmt::CheckReferences`], or the end of the transaction, deletes may leave rows
    /// without the ones they refer to: the engine deletes those next.
    HoldReferences,
    /// Fail if there is still such a row, if the database can tell.
    CheckReferences,
    /// How many rows hold the same as another in all of these columns (NULL is not the same as
    /// NULL), answered as one row with the column `n`.
    CountAlike {
        table: String,
        columns: Vec<Order>,
    },
    /// Read rows: these columns, where `cond`, ordered, with an optional limit and an offset.
    Select {
        table: String,
        columns: Vec<String>,
        cond: Expr,
        order: Vec<Order>,
        limit: Option<i64>,
        offset: i64,
    },
    /// How many rows meet `cond`, answered as one row with the column `n`.
    Count {
        table: String,
        cond: Expr,
    },
    /// Insert one row. `key` names the columns a conflict is found on.
    Insert {
        table: String,
        columns: Vec<String>,
        values: Vec<SqlValue>,
        key: Vec<String>,
        conflict: Conflict,
    },
    /// Insert these rows, or fail. A migration writes this way: a database server takes many
    /// rows in one round trip.
    InsertMany {
        table: String,
        columns: Vec<ColumnSpec>,
        rows: Vec<Vec<SqlValue>>,
    },
    Delete {
        table: String,
        cond: Expr,
    },
    /// Make this column NULL in the rows that meet `cond`.
    Clear {
        table: String,
        column: String,
        cond: Expr,
    },
    /// Fail as [`Why::Unmet`] unless a row meets `cond`: the engine asks this along with
    /// statements that are right only as long as what it knows of the database still holds.
    Expect {
        table: String,
        cond: Expr,
    },
}

impl Stmt {
    /// Call the tables what the database does: `acme_accounts_users`, where the engine knows a
    /// library's table by the name it was made with.
    pub(crate) fn name_tables(&mut self) {
        let named = |t: &mut String| {
            if let Cow::Owned(n) = sql_name(t) {
                *t = n;
            }
        };
        match self {
            Stmt::Begin { .. } | Stmt::Commit | Stmt::Rollback | Stmt::Save(_) | Stmt::Undo(_) | Stmt::Keep(_) => {}
            Stmt::DropIndex { .. } | Stmt::HoldReferences | Stmt::CheckReferences => {}
            Stmt::Indexes { tables } => tables.iter_mut().for_each(named),
            Stmt::Rename { from: table, to } | Stmt::CreateReference { table, to, .. } | Stmt::CountMissing { table, to, .. } => {
                named(table);
                named(to);
            }
            Stmt::Create { table, .. }
            | Stmt::CreateIndex { table, .. }
            | Stmt::CountAlike { table, .. }
            | Stmt::DropReference { table, .. }
            | Stmt::Drop { table, .. }
            | Stmt::Select { table, .. }
            | Stmt::Count { table, .. }
            | Stmt::Insert { table, .. }
            | Stmt::InsertMany { table, .. }
            | Stmt::Delete { table, .. }
            | Stmt::Clear { table, .. }
            | Stmt::Expect { table, .. } => named(table),
        }
    }
}

/// What a statement did: the rows it read, and how many rows it changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub rows: Vec<SqlRow>,
    pub changed: usize,
}

/// Why a statement failed.
#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub message: String,
    pub why: Why,
}

/// What the engine can make of a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// Another transaction got in this one's way (a serialization failure or a deadlock). None of
    /// it went in, and it may if it runs again from its start.
    Conflict,
    /// The row a [`Stmt::Expect`] asked for was not there.
    Unmet,
    /// Two rows would hold the same in the columns of this unique index. (For two with the same
    /// key it may name the one that the database has for keys, or say `Other`.)
    Alike {
        index: String,
    },
    /// A row would be without the one that it refers to by this reference: because that one was
    /// `deleted`, or else because the row itself was written.
    Refers {
        name: String,
        deleted: bool,
    },
    /// It gave up waiting for what another transaction holds. None of it went in, and it may in a
    /// moment.
    Locked,
    /// It took longer than the driver waits, or more steps than it may take, and would again.
    Slow,
    Other,
}

impl From<String> for Failed {
    fn from(message: String) -> Failed {
        Failed { message, why: Why::Other }
    }
}

/// One connection, held by the engine until it lets go of it (drops it). Let go of in the middle
/// of a transaction, that is taken back. Errors are messages; the engine says what it was doing.
pub trait SqlDriver: Send {
    /// Run these, each after the one before, until one fails, and say what each did. Outside a
    /// transaction they are one of their own, in which a [`Stmt::Expect`] that holds also holds
    /// for what those before it read; a database that can't have that fails them. A database
    /// server gets them all in one round trip.
    fn run_all(&mut self, all: &[Stmt]) -> Result<Vec<Answer>, Failed>;
    fn run(&mut self, s: &Stmt) -> Result<Answer, Failed> {
        Ok(self.run_all(std::slice::from_ref(s))?.pop().unwrap_or_default())
    }
    /// Read with SQL text, for tests and an operator's tools only: the engine never calls it,
    /// and no Shadowlang code can reach it.
    fn inspect(&mut self, sql: &str) -> Result<Vec<SqlRow>, String>;
}

/// A database the engine keeps its tables in: hands out connections.
pub trait Database: Send + Sync {
    /// The driver's name ("sqlite", "postgres").
    fn engine(&self) -> &'static str;
    /// Where it points, without credentials (for messages).
    fn where_(&self) -> &str;
    /// What whoever runs a server should know about this database when it starts.
    fn note(&self) -> Option<String> {
        None
    }
    /// A connection of the caller's own: waits (in a coroutine, suspending only it) while all
    /// are in use.
    fn connect(&self) -> Result<Box<dyn SqlDriver>, String>;
    /// One to read with, where the database keeps some that don't wait for those that write.
    fn reader(&self) -> Result<Box<dyn SqlDriver>, String> {
        self.connect()
    }
    /// Close every connection; connections still held close as they are let go of.
    fn close(&self) -> Result<(), String>;
}

/// The few places SQL databases differ, for a driver that writes its SQL in Rust with [`crate::sql`].
pub struct Dialect {
    pub name: &'static str,
    /// The column type for a kind.
    pub type_of: fn(Kind) -> &'static str,
    /// A CHECK constraint the column needs beyond its type, if any (`c` is the quoted column name).
    pub check: fn(Kind, &str) -> Option<String>,
    /// The n-th query parameter (from 1).
    pub param: fn(usize) -> String,
    /// Appended to CREATE TABLE.
    pub table_suffix: &'static str,
    /// The statements that start a transaction taking this lock, isolated or not.
    pub begin: fn(Lock, bool) -> &'static [&'static str],
    /// Put after a text column in comparisons and ORDER BY, so text orders by code point.
    pub text_order: &'static str,
    /// The same for a column of decimals, so they compare by what they are.
    pub dec_order: &'static str,
    /// The function that finds text in text: `f(haystack, needle)`, 1-based, 0 when absent.
    pub find_text: &'static str,
    /// The function that gives a text in small letters, by Unicode's full lower case.
    pub lower_text: &'static str,
    /// What LIMIT says for "no limit", when only an OFFSET is wanted.
    pub no_limit: &'static str,
    /// The query that lists all indexes and references ([`Stmt::Indexes`]).
    pub indexes: &'static str,
}

/// What a driver crate exports.
pub struct DriverModule {
    /// The DRIVER_API it was written for.
    pub api: u32,
    pub name: &'static str,
    pub version: &'static str,
    /// URL schemes it opens.
    pub schemes: &'static [&'static str],
    pub open: fn(&str) -> Result<Box<dyn Database>, String>,
}

/// A name for SQL: in double quotes, with quotes inside doubled.
pub fn quote(id: &str) -> String {
    format!("\"{}\"", id.replace('"', "\"\""))
}

/// Where a database URL has the user and the password: from its `//` to the last `@`, since a
/// password that isn't escaped as it should be can have an `@`, a `/` or a `?` of its own.
fn credentials(url: &str) -> Option<std::ops::Range<usize>> {
    let from = url.find("//")? + 2;
    let to = from + url[from..].rfind('@')?;
    // The path of a file can have an `@` too: `sqlite:///srv/me@work/app.db`.
    (url[from..to].contains(':') || !url[from..to].contains('/')).then_some(from..to)
}

/// A database URL without its user and password, for messages.
pub fn safe_url(url: &str) -> String {
    match credentials(url) {
        Some(c) => format!("{}{}", &url[..c.start], &url[c.end + 1..]),
        None => url.to_string(),
    }
}

fn config(msg: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple("config", msg.into()))
}

/// The URL scheme a database URL names: `sqlite:app.db` is sqlite, and so is a bare
/// path ending in .db, .sqlite or .sqlite3. A one-letter "scheme" is a Windows drive.
pub fn scheme_of(url: &str) -> Result<String, Box<ShadowError>> {
    let b = url.as_bytes();
    if let Some(i) = url.find(':')
        && i > 1
        && b[0].is_ascii_alphabetic()
        && url[1..i].bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
    {
        return Ok(url[..i].to_ascii_lowercase());
    }
    let lower = url.to_ascii_lowercase();
    if [".db", ".sqlite", ".sqlite3"].iter().any(|e| lower.ends_with(e)) {
        return Ok("sqlite".into());
    }
    Err(config(format!("don't know how to open the database {}: give a URL such as sqlite:app.db", serde_json::to_string(&safe_url(url)).unwrap_or_default())))
}

/// Choose the driver for a database URL from the drivers this build has.
///
/// `module` and `sha256` are SHADOW_DB_DRIVER and SHADOW_DB_DRIVER_SHA256 (an old
/// way to load a driver from a file, and its pin). This build cannot load one,
/// and refuses rather than ignore a pin someone set.
pub fn load_driver<'a>(url: &str, drivers: &[&'a DriverModule], module: Option<&str>, sha256: Option<&str>) -> Result<&'a DriverModule, Box<ShadowError>> {
    let scheme = scheme_of(url)?;
    if module.is_some_and(|m| !m.is_empty()) || sha256.is_some_and(|s| !s.is_empty()) {
        let have: Vec<String> = drivers.iter().map(|d| format!("{} {}", d.name, d.version)).collect();
        return Err(config(format!(
            "this build has its database drivers built in ({}) and cannot load one from a file; unset SHADOW_DB_DRIVER and SHADOW_DB_DRIVER_SHA256",
            have.join(", ")
        )));
    }
    let Some(d) = drivers.iter().find(|d| d.schemes.contains(&scheme.as_str())) else {
        return Err(config(format!("no driver for {scheme}: databases in this build")));
    };
    if d.api != DRIVER_API {
        return Err(config(format!(
            "the {} driver {} speaks driver interface {}, and this runtime speaks {DRIVER_API}; use a driver release for interface {DRIVER_API}",
            d.name, d.version, d.api
        )));
    }
    Ok(d)
}

/// Open the database a server keeps its tables in.
pub fn open_database(url: &str, drivers: &[&DriverModule], module: Option<&str>, sha256: Option<&str>) -> Result<Box<dyn Database>, Box<ShadowError>> {
    let d = load_driver(url, drivers, module, sha256)?;
    // A driver's message may quote the URL it was given: never let a password through.
    (d.open)(url).map_err(|e| {
        let mut e = e;
        if let Some(pw) = password_of(url) {
            e = e.replace(pw, "***");
        }
        config(e)
    })
}

fn password_of(url: &str) -> Option<&str> {
    url[credentials(url)?].split_once(':').map(|(_, p)| p).filter(|p| !p.is_empty())
}
