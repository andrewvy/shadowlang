//! Typed tables in a SQL database: the runtime's
//! engine. The `db` library builds on it; this is what a library can't do or
//! shouldn't be trusted with: connections, transactions, and migrating on swap.
//!
//! Migrate on swap. A server calls `prepare(entries)` before it serves a version.
//! In one write transaction it brings every table that version uses to the
//! version's row shape: creates new tables, and rewrites changed ones through the
//! table's pure `up` (or, on rollback, `down`) migrations into a fresh table that
//! replaces the old one. If any row fails, nothing changes and the server keeps
//! serving the version it had. So the database only ever holds the shape the
//! served version uses, and no request pays for a migration.
//!
//! The window. A request that started on the old version can still run a
//! table operation after the swap. Its rows are converted on the way in and out
//! along the same migrations (a write goes `up` to the stored shape, a read
//! comes `down`), so it never writes a stale shape, and it changes only the fields
//! it changed: one it doesn't know stays as it is. If no migration leads there,
//! the operation fails and nothing is written.
//!
//! The way back. A migration may drop what the next shape has no room for, such as
//! the field a newer version added, on a rollback. The engine keeps that beside the
//! table and gives it back when the table returns ([`crate::kept`]), for as long as
//! the environment can go back, or forward, to a version that uses it.
//!
//! Rules. What a rule above a table asks for (shadow_runtime::rules) is an index of it or a
//! reference, which `prepare` makes once the tables have their shapes: there and nowhere else, so
//! that a table rewritten gets it again, and one whose rule is gone loses it. The name says all that
//! it is ([`rule_name`]), so the list that the database has of them is all there is to compare with.
//! A version with a rule that rows break is refused, unless the environment came back to it: a
//! rollback waits for nobody. It is new, and held to its rules, if the tables were never made ready
//! for it.
//!
//! References. The database refuses a row that refers to one that isn't there, and the delete of
//! one that others refer to. What else a delete does with those is up to the engine, which notes
//! the references to a table along with its shape ([`Held::referred`]): so code of any version
//! does it, and what is kept of a row goes with it.
//!
//! What the database holds besides your tables:
//!   _shadow_meta        the environment this database belongs to, the form that these tables
//!                       and the columns are in (`FORMAT`), and the version it was prepared for last
//!   _shadow_jobs        jobs queued by transactions that went in, until the runner queues them
//!   _shadow_tables      each table's current shape, key type, row type and columns
//!   _shadow_edges       every migration a version declared, or that follows from what its types
//!                       say of new fields and constructors (shadow_runtime::grown), so an older
//!                       version rolled back to can use a newer one's `down`
//!   _shadow_kept        fields a migration dropped, by table, key and shape, for the way back
//!   _shadow_versions    the row shapes each version uses that the environment can go to
//!   _shadow_migrations  a log of what migrated, when, and how many rows
//! After each change it also writes data/<env>/sql/state to the store, so promote
//! and rollback can check paths against what the database holds without opening it.
//!
//! Connections. The database hands them out: SQLite has one that writes, lent to one caller at
//! a time, and some that only read; a database server has a pool. Waiting for one suspends the
//! request's coroutine, not its thread. Every table operation that writes runs in a transaction
//! taking the shared lock ([`crate::atomic`]), and a migration takes it alone, so no request
//! writes to a table while it is rewritten.
//! How a table is held is remembered. What uses it asks the database along with its own
//! statements whether that is still so ([`Stmt::Expect`]), and starts over if it isn't.
//! A migration holds its connection across pure evaluation, which may load definitions.

use crate::atomic::{Queues, Tx};
use crate::columns::{Column, Layout, TypeEnv, decode_key, decode_row, encode_key, encode_row, layout_of};
use crate::driver::{Answer, Cmp as CmpOp, ColumnSpec, Conflict, Database, Expr, Failed, Kind, Lock, Order, SqlDriver, SqlRow, SqlValue, Stmt, Why};
use crate::kept::{Fields, Left, either, lost, set_part, unchanged, untouched};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use shadow_core::ast::{Def, TableDef, Type};
use shadow_core::error::ShadowError;
use shadow_core::hash::sha256_hex;
use shadow_core::short_hash;
use shadow_lang::core::sql_name;
use shadow_runtime::atomic::{CONFLICT, TABLE_MADE, Transaction};
use shadow_runtime::cells::Cell;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{BUSY, Defs, EffectHandler, Error, Runtime, each_reached, rt_error, rt_error_with};
use shadow_runtime::grown::{self, NoWay};
use shadow_runtime::rules::{BROKEN, Gone, Is, OnDelete, Referring, Rule, To, broken, follow, in_use, listed, rules_of};
use shadow_runtime::tablecheck::{Did, Failed as FailedVersion, Moved, sql_state_key};
use shadow_runtime::tables::{Edge, IDENTITY, check_texts, def_edges, find_path, has_nul, row_tag, table_edges};
use shadow_runtime::value::{Value, plain_json, stringify, to_json};
use shadow_store::ObjectStore;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// The tables as last seen in _shadow_tables, by name.
type KnownTables = Arc<Mutex<HashMap<String, Known>>>;

/// A connection of one caller's own, and the statements that wait to go to the database with the
/// next one whose answer somebody needs: all at once, in one round trip.
pub(crate) struct Conn {
    to: Box<dyn SqlDriver>,
    waiting: Vec<Stmt>,
    /// The bytes of the values in them.
    bytes: usize,
    known: KnownTables,
    /// Its transaction is for one operation only, so an insert takes the commit along.
    pub(crate) only: bool,
    /// Then the transaction is over.
    pub(crate) over: bool,
}

impl Conn {
    fn new(to: Box<dyn SqlDriver>, known: &KnownTables) -> Conn {
        Conn { to, waiting: vec![], bytes: 0, known: known.clone(), only: false, over: false }
    }

    /// Run this before what is asked next: if it fails, that does. Those that wait go now if
    /// there are many, or if they and this one are big.
    pub(crate) fn later(&mut self, s: Stmt) -> Result<(), Error> {
        let bytes = if let Stmt::Insert { values, .. } = &s { values.iter().map(size).sum() } else { 0 };
        if self.waiting.len() == WAITING || self.bytes + bytes > WRITE_BYTES {
            self.ask(vec![])?;
        }
        self.waiting.push(s);
        self.bytes += bytes;
        Ok(())
    }

    /// Run what waits and then these: what these did.
    pub(crate) fn ask(&mut self, stmts: Vec<Stmt>) -> Result<Vec<Answer>, Error> {
        self.try_ask(stmts).map_err(error_of)
    }

    /// The statements that wait.
    pub(crate) fn waiting(&self) -> &[Stmt] {
        &self.waiting
    }

    fn try_ask(&mut self, stmts: Vec<Stmt>) -> Result<Vec<Answer>, Failed> {
        let mut all = std::mem::take(&mut self.waiting);
        self.bytes = 0;
        let before = all.len();
        all.extend(stmts);
        if all.is_empty() {
            return Ok(vec![]);
        }
        all.iter_mut().for_each(Stmt::name_tables);
        let mut did = self.to.run_all(&all).inspect_err(|e| {
            if e.why == Why::Unmet {
                self.known.lock().unwrap().clear();
            }
        })?;
        Ok(did.split_off(before))
    }

    /// Take the transaction back. It may already be gone, or not have begun.
    pub(crate) fn rollback(&mut self) {
        let waits = matches!(self.waiting.first(), Some(Stmt::Begin { .. }));
        self.waiting.clear();
        if !waits {
            let _ = self.to.run(&Stmt::Rollback);
        }
    }
}

/// A table as held, and the steps from its shape to the one the code uses (none: it is the same).
pub(crate) type Found = (Arc<Held>, Vec<Step>);

/// One table as the database holds it.
#[derive(Clone)]
pub struct Held {
    pub name: String,
    pub shape: String,
    pub def: String,
    pub row_type: Type,
    pub layout: Layout,
    /// The shapes it left and can come back to.
    pub left: Vec<Left>,
    /// The held one's place among them, by age: a version's shape is newer than those it migrates from.
    pub nth: usize,
    /// The references to it that the database keeps.
    pub referred: Vec<Reference>,
}

/// A reference to a table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub name: String,
    /// The table that refers to it, and the column that does.
    pub table: String,
    pub column: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub on_delete: OnDelete,
    /// Some rows may still be without the one they refer to: it was made on the way back.
    #[serde(default, skip_serializing_if = "is_default")]
    pub later: bool,
}

fn is_default<T: Default + PartialEq>(x: &T) -> bool {
    *x == T::default()
}

impl Held {
    /// The shapes on the way from the one held out to `to`, one it left: each leads back to the
    /// one before it. None if it can't come back to `to`.
    fn trail(&self, to: &str) -> Option<Vec<&Left>> {
        let mut out: Vec<&Left> = vec![];
        let mut at = to;
        while at != self.shape {
            let l = self.left.iter().find(|l| l.shape == at).filter(|_| out.len() < self.left.len())?;
            out.push(l);
            at = &l.toward;
        }
        out.reverse();
        Some(out)
    }
}

/// What `_shadow_tables` keeps of a table in its `layout` column.
#[derive(Serialize, Deserialize)]
struct StoredLayout {
    #[serde(flatten)]
    layout: Layout,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    left: Vec<Left>,
    #[serde(default)]
    nth: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    referred: Vec<Reference>,
}

/// One step along a table's shapes, as a row takes it.
pub(crate) struct Step {
    shape: String,
    row_type: Type,
    layout: Layout,
    /// The migrations to this shape from the one before it, and back (None: there is no way back).
    there: Vec<Call>,
    back: Option<Vec<Call>>,
    /// If the table left this shape: the migrations that what it kept is compared by.
    left: Option<Vec<Call>>,
}

/// A migration as rows pass through it: a function by its hash, or what stands in its place, read
/// once for all of them.
#[derive(Clone)]
struct Call {
    f: String,
    way: Option<Arc<grown::Way>>,
}

impl Call {
    fn of(f: &str) -> Call {
        Call { f: f.into(), way: grown::Way::read(f).map(Arc::new) }
    }

    fn changes_nothing(&self) -> bool {
        self.way.as_ref().is_some_and(|w| w.changes_nothing())
    }

    fn undoes(&self, other: &Call) -> bool {
        matches!((&self.way, &other.way), (Some(a), Some(b)) if a.undoes(b))
    }
}

impl PartialEq for Call {
    fn eq(&self, other: &Call) -> bool {
        self.f == other.f
    }
}

/// What rows pass on a path of migrations: they stay the same along an identity edge.
fn calls(path: &[Edge]) -> Vec<Call> {
    path.iter().filter(|e| e.fn_ != IDENTITY).map(|e| Call::of(&e.fn_)).collect()
}

/// What prepare() did to one table.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepareStep {
    pub table: String,
    /// created, kept, migrated, rewritten (the same rows, with the columns of this build) or recreated.
    pub action: &'static str,
    pub from: Option<String>,
    pub to: String,
    pub rows: Option<usize>,
    /// Rows with fields this shape has no room for, kept beside the table for the way back.
    pub kept: usize,
    /// Rows given back fields that were kept when the table left this shape.
    pub restored: usize,
    /// If this is about one of the table's rules (`indexed`), what became of it, in names and counts.
    pub says: Option<String>,
    /// What the database said, if the table goes without the rule because of that.
    pub because: Option<String>,
}

impl PrepareStep {
    fn moved(&self) -> Moved {
        Moved {
            table: self.table.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            rows: self.rows.unwrap_or_default(),
            kept: self.kept,
            restored: self.restored,
        }
    }

    fn did(&self) -> Option<Did> {
        self.says.clone().map(|what| Did { table: self.table.clone(), what })
    }
}

/// One entry of the migration log.
#[derive(Clone, Debug, PartialEq)]
pub struct Migrated {
    pub at: String,
    pub table: String,
    pub from: Option<String>,
    pub to: String,
    pub action: String,
    pub rows: i64,
    pub version: String,
}

const META_PREFIX: &str = "_shadow";
/// The form this build keeps a database in: its own tables, and how columns hold values. A build
/// that changes either in a way that older ones would misread raises it, and they refuse.
const FORMAT: u32 = 1;
/// Rows read at a time when a table is rewritten.
const PAGE: usize = 500;
/// How many hex digits end the name of what keeps a rule.
const RULE_ID: usize = 10;

/// Rows are written that way too, or fewer at a time once they come to this many bytes.
const WRITE_BYTES: usize = 1 << 20;

/// The most statements that wait for the next question.
const WAITING: usize = 100;

/// Keys one `Table.getMany` statement asks for (SQLite allows 32,766 parameters, Postgres 65,535).
const GET_MANY_CHUNK: usize = 500;

fn db_err(e: String) -> Error {
    rt_error("runtime", e)
}

/// A statement's failure as whoever asked for it can tell it from others.
fn error_of(Failed { why, message }: Failed) -> Error {
    let code = match why {
        // Who asked runs again, and looks at its tables anew.
        Why::Unmet => TABLE_MADE,
        Why::Conflict => CONFLICT,
        Why::Locked => BUSY,
        // Its transaction says which rule that is.
        Why::Alike { index: name } | Why::Refers { name, deleted: false } if names_rule(&name) => return rt_error_with(BROKEN, message, &[("by", &name)]),
        Why::Refers { name, .. } if names_rule(&name) => return rt_error_with(BROKEN, message, &[("by", &name), ("deleted", "true")]),
        Why::Alike { .. } | Why::Refers { .. } | Why::Slow | Why::Other => "runtime",
    };
    rt_error(code, message)
}

/// `msg` is of names and counts alone ([`told`]).
fn migration_err(msg: String, detail: &[(&str, &str)]) -> Error {
    rt_error_with("migration", msg, detail)
}

/// The same for a message with more than that in it. `told` is what others get to hear.
fn private_err(msg: String, told: &str, detail: &[(&str, &str)]) -> Error {
    migration_err(msg, &[detail, &[("told", told)]].concat())
}

/// Why tables could not be made what a version needs, for others than who reads this server's log:
/// in names and counts, never with a row's key or what is in it. None if there is no more to say.
pub fn told(e: &Error) -> Option<String> {
    let known = matches!(e.code.as_str(), "migration" | "rules");
    known.then(|| e.detail.get("told").and_then(Json::as_str).map_or_else(|| e.message(), str::to_string))
}

fn text(v: Option<&SqlValue>) -> String {
    match v {
        Some(SqlValue::Text(s)) => s.clone(),
        Some(SqlValue::Int(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn int(v: Option<&SqlValue>) -> i64 {
    match v {
        Some(SqlValue::Int(n)) => *n,
        Some(SqlValue::Real(f)) => *f as i64,
        Some(SqlValue::Text(s)) => s.parse().unwrap_or_default(),
        _ => 0,
    }
}

/// What a [`Stmt::Count`] counted.
fn counted(a: Option<Answer>) -> i64 {
    int(a.unwrap_or_default().rows.first().and_then(|r| r.get("n")))
}

fn key_t(t: &Type) -> &'static str {
    if matches!(t, Type::Int) { "Int" } else { "Text" }
}

fn key_type(l: &Layout) -> Type {
    if l.key.kind == Kind::Int { Type::Int } else { Type::Text }
}

/// `new Date().toISOString()`.
pub fn iso_now() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Tables by name, each with the definitions found of it, by hash.
pub type FoundTables = BTreeMap<String, Vec<(String, Arc<TableDef>)>>;

/// The tables reachable from these entry points.
pub fn tables_in<'a>(defs: &dyn Defs, entries: impl IntoIterator<Item = &'a String>) -> Result<FoundTables, Error> {
    let mut out = FoundTables::new();
    each_reached(defs, entries.into_iter().map(String::as_str), &mut |h, d| {
        if let Def::Table(t) = d {
            out.entry(t.name.clone()).or_default().push((h.to_string(), t.clone()));
        }
        Ok(())
    })?;
    Ok(out)
}

/// A table as last seen in the database.
struct Known {
    held: Arc<Held>,
    /// Its layout, as stored.
    layout: String,
    /// Fails once the database holds it another way.
    same: Stmt,
}

/// The answers to what a read asked, in the same order.
type Answers = std::vec::IntoIter<Answer>;

type Take<'a> = Box<dyn FnOnce(&mut Answers) -> Result<Value, Error> + 'a>;

/// A read of a table: what it asks, all at once, and what it makes of the answers.
pub(crate) struct Read<'a> {
    ask: Vec<Stmt>,
    take: Take<'a>,
}

impl<'a> Read<'a> {
    fn new(ask: Vec<Stmt>, take: impl FnOnce(&mut Answers) -> Result<Value, Error> + 'a) -> Read<'a> {
        Read { ask, take: Box::new(take) }
    }

    pub(crate) fn run(self, c: &mut Conn) -> Result<Value, Error> {
        (self.take)(&mut c.ask(self.ask)?.into_iter())
    }

    /// Run several at once.
    pub(crate) fn run_all(reads: Vec<Read>, c: &mut Conn) -> Result<Vec<Value>, Error> {
        let (ask, take): (Vec<_>, Vec<_>) = reads.into_iter().map(|r| (r.ask, r.take)).unzip();
        let mut did = c.ask(ask.concat())?.into_iter();
        take.into_iter().map(|take| take(&mut did)).collect()
    }
}

/// What the store learns of preparing tables besides what the database holds.
#[derive(Default)]
struct Came {
    /// The version that they were made for last, and what that did.
    version: Option<String>,
    moved: Vec<Moved>,
    did: Vec<Did>,
    /// The version tried since, if it failed.
    failed: Option<FailedVersion>,
    /// The version that takes more than a moment.
    going: Option<String>,
}

pub struct SqlTables {
    db: Box<dyn Database>,
    where_: String,
    defs: Arc<dyn Defs>,
    env: String,
    store: Option<Arc<dyn ObjectStore>>,
    types: TypeEnv,
    known: KnownTables,
    /// The version last prepared, with its entries.
    prepared: Mutex<Option<String>>,
    /// What came of the last versions that this engine was given.
    came: Mutex<Came>,
    pub(crate) queues: Queues,
    /// The rules of each table that has some, by its definition.
    rules: Mutex<HashMap<String, Arc<[Rule]>>>,
}

/// What the database keeps a rule of a table with.
struct Keeper<'a> {
    rule: &'a Rule,
    name: String,
    /// Makes it. That fails if rows break the rule.
    make: Stmt,
}

impl Keeper<'_> {
    /// What it is, for people.
    fn what(&self) -> String {
        let fields = listed(&self.rule.fields(), "`");
        match &self.make {
            Stmt::CreateReference { to, .. } => format!("a reference from {fields} to the table {to}"),
            Stmt::CreateIndex { unique: true, .. } => format!("a unique index on {fields}"),
            _ => format!("an index on {fields}"),
        }
    }

    /// Counts the rows that break the rule, if any can.
    fn count(&self) -> Option<Stmt> {
        match self.make.clone() {
            Stmt::CreateIndex { table, columns, unique: true, .. } => Some(Stmt::CountAlike { table, columns }),
            Stmt::CreateReference { table, column, to, key, .. } => Some(Stmt::CountMissing { table, column, to, key }),
            _ => None,
        }
    }

    /// What so many rows have that break it, and how many may.
    fn broken_by(&self, n: i64) -> (String, &'static str) {
        let fields = listed(&self.rule.fields(), "`");
        match (self.rule.is, n) {
            (Is::References, 1) => (format!("1 row has a {fields} that doesn't exist"), "none may"),
            (Is::References, _) => (format!("{n} rows have a {fields} that doesn't exist"), "none may"),
            _ => (format!("{n} rows have the same {fields} as another row"), "no two may"),
        }
    }
}

/// What the database calls what keeps a rule: after its table and fields, for whoever looks into
/// it, and after all that makes it `what` it is, so that any other has another name.
fn rule_name(table: &str, rule: &Rule, what: &str, made_of: Json) -> String {
    const LONGEST: usize = 63; // of a name in Postgres
    let id = sha256_hex(&json!([1, table, what, made_of]).to_string());
    let end = format!("_{what}_{}", &id[..RULE_ID]);
    let mut name = format!("{}_{}", sql_name(table), rule.fields().join("_").replace('.', "_"));
    name.truncate(name.floor_char_boundary(LONGEST - end.len()));
    name + &end
}

/// What a [`rule_name`] says that it is. None if that gave no such name.
fn named_what(name: &str) -> Option<&'static str> {
    let (start, id) = name.split_at(name.floor_char_boundary(name.len().saturating_sub(RULE_ID)));
    let start = start.strip_suffix('_').filter(|_| id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))?;
    ["unique", "index", "refers"].into_iter().find(|what| start.ends_with(&format!("_{what}")))
}

fn names_rule(name: &str) -> bool {
    named_what(name).is_some()
}

/// Whether this is the name of a reference.
fn refers(name: &str) -> bool {
    named_what(name) == Some("refers")
}

pub(crate) fn txt(s: &str) -> SqlValue {
    SqlValue::Text(s.into())
}

fn spec(name: &str, kind: Kind, nullable: bool) -> ColumnSpec {
    ColumnSpec { name: name.into(), kind, nullable }
}

fn eq(col: &str, kind: Kind, value: SqlValue) -> Expr {
    Expr::Cmp { col: col.into(), kind, op: CmpOp::Eq, value }
}

/// The rows that have one of these keys in a column.
fn one_of(col: &str, keys: &[Cell]) -> Expr {
    let kind = if let Some(Cell::Int(_)) = keys.first() { Kind::Int } else { Kind::Text };
    Expr::In { col: col.into(), kind, values: keys.iter().map(crate::query::value).collect() }
}

pub(crate) fn strs(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}

fn select(table: &str, columns: Vec<String>, cond: Expr, order: Vec<Order>) -> Stmt {
    Stmt::Select { table: table.into(), columns, cond, order, limit: None, offset: 0 }
}

/// About how many bytes a value is in a statement.
fn size(v: &SqlValue) -> usize {
    match v {
        SqlValue::Text(t) => t.len(),
        SqlValue::Bytes(b) => b.len() * 2,
        _ => 8,
    }
}

/// Insert these rows in as few statements as their size allows.
fn insert_many(c: &mut Conn, table: &str, columns: &[ColumnSpec], rows: Vec<Vec<SqlValue>>) -> Result<(), Error> {
    let (mut some, mut bytes) = (vec![], 0);
    let mut rows = rows.into_iter().peekable();
    while let Some(r) = rows.next() {
        bytes += r.iter().map(size).sum::<usize>();
        some.push(r);
        if bytes >= WRITE_BYTES || rows.peek().is_none() {
            run(c, Stmt::InsertMany { table: table.into(), columns: columns.to_vec(), rows: std::mem::take(&mut some) })?;
            bytes = 0;
        }
    }
    Ok(())
}

fn sorted(col: &str, kind: Kind, desc: bool) -> Order {
    Order { col: col.into(), kind, desc, nullable: false, ranks: vec![] }
}

fn by(col: &str, kind: Kind) -> Vec<Order> {
    vec![sorted(col, kind, false)]
}

pub(crate) fn run(c: &mut Conn, s: Stmt) -> Result<Answer, Error> {
    Ok(c.ask(vec![s])?.pop().unwrap_or_default())
}

fn rows(c: &mut Conn, s: Stmt) -> Result<Vec<SqlRow>, Error> {
    Ok(run(c, s)?.rows)
}

/// What the database says of itself under this key.
fn meta(c: &mut Conn, key: &str) -> Result<Option<String>, Error> {
    let got = rows(c, select("_shadow_meta", strs(&["v"]), eq("k", Kind::Text, txt(key)), vec![]))?;
    Ok(got.first().map(|r| text(r.get("v"))))
}

fn set_meta(c: &mut Conn, key: &str, v: &str) -> Result<(), Error> {
    let (columns, values) = (strs(&["k", "v"]), vec![txt(key), txt(v)]);
    run(c, Stmt::Insert { table: "_shadow_meta".into(), columns, values, key: strs(&["k"]), conflict: Conflict::Update }).map(|_| ())
}

/// The same, or `or`, which it says from now on.
fn kept_meta(c: &mut Conn, key: &str, or: &str) -> Result<String, Error> {
    if let Some(v) = meta(c, key)? {
        return Ok(v);
    }
    set_meta(c, key, or)?;
    Ok(or.to_string())
}

/// The engine's own tables, first the one that says how the others are kept.
fn own_tables() -> [Stmt; 7] {
    let t = |name: &str, cols: Vec<ColumnSpec>, key: &[&str]| Stmt::Create { table: name.into(), columns: cols, key: strs(key), if_missing: true };
    let text = |n: &str| spec(n, Kind::Text, false);
    [
        t("_shadow_meta", vec![text("k"), text("v")], &["k"]),
        t("_shadow_tables", vec![text("name"), text("shape"), text("def"), text("key_kind"), text("row_type"), text("layout"), text("updated")], &["name"]),
        // Jobs queued by transactions that went in, until the background runner hands them to the queue.
        t("_shadow_jobs", vec![text("id"), text("job")], &["id"]),
        t("_shadow_edges", vec![text("name"), text("src"), text("dst"), text("fn")], &["name", "src", "dst"]),
        t(
            "_shadow_migrations",
            vec![text("at"), text("name"), spec("src", Kind::Text, true), text("dst"), text("action"), spec("rows", Kind::Int, false), text("version")],
            &[],
        ),
        t("_shadow_kept", vec![text("name"), text("key"), text("shape"), text("fields")], &["name", "key", "shape"]),
        t("_shadow_versions", vec![text("version"), text("shapes")], &["version"]),
    ]
}

fn has_own_tables(c: &mut Conn) -> bool {
    own_tables().into_iter().all(|s| {
        let Stmt::Create { table, .. } = s else { return false };
        run(c, Stmt::Count { table, cond: Expr::False }).is_ok()
    })
}

impl SqlTables {
    /// Set up the engine's own tables, and bind the database to one environment: a
    /// database that holds another environment's tables is refused, so dev and prod
    /// can't end up sharing one by a typo.
    pub fn open(db: Box<dyn Database>, defs: Arc<dyn Defs>, env: &str, store: Option<Arc<dyn ObjectStore>>) -> Result<SqlTables, Error> {
        let t = SqlTables {
            where_: db.where_().to_string(),
            db,
            types: TypeEnv::new(defs.clone()),
            defs,
            env: env.to_string(),
            store,
            known: KnownTables::default(),
            prepared: Mutex::new(None),
            came: Mutex::default(),
            queues: Queues::default(),
            rules: Mutex::default(),
        };
        let mut c = t.conn()?;
        // Another server may be at a migration, which can take long: one that finds all it needs
        // doesn't wait for that.
        let ready = match ["format", "env"].map(|k| meta(&mut c, k).ok().flatten()) {
            [Some(format), Some(of)] => {
                t.fits("format", &format)?;
                t.fits("env", &of)?;
                has_own_tables(&mut c)
            }
            _ => false,
        };
        if !ready {
            t.migrate(&mut c, Lock::Setup, |c| {
                let [meta, rest @ ..] = own_tables();
                run(c, meta)?;
                t.fits("format", &kept_meta(c, "format", &FORMAT.to_string())?)?;
                for s in rest {
                    run(c, s)?;
                }
                t.fits("env", &kept_meta(c, "env", env)?)
            })?;
        }
        drop(c);
        Ok(t)
    }

    /// Refuses a database that says of itself what this build, or this environment, can't use.
    fn fits(&self, key: &str, holds: &str) -> Result<(), Error> {
        match key {
            "format" if holds.parse().is_ok_and(|f: u32| f > FORMAT) => Err(Box::new(ShadowError::newer(format!("{} is in a form that", self.where_)))),
            "env" if holds != self.env => {
                let why = format!("{} holds the tables of environment {holds}, not {}; give each environment its own database", self.where_, self.env);
                Err(rt_error("config", why))
            }
            _ => Ok(()),
        }
    }

    /// Where the database is, without credentials.
    pub fn where_(&self) -> &str {
        &self.where_
    }

    pub fn engine(&self) -> &'static str {
        self.db.engine()
    }

    pub fn close(&self) -> Result<(), Error> {
        self.db.close().map_err(db_err)
    }

    /// A connection of this caller's own until it lets go: the only one that writes for SQLite,
    /// one from the pool for a database server. A migration holds it across evaluation.
    pub(crate) fn conn(&self) -> Result<Conn, Error> {
        Ok(Conn::new(self.db.connect().map_err(db_err)?, &self.known))
    }

    /// The same, only to read.
    pub(crate) fn reader(&self) -> Result<Conn, Error> {
        Ok(Conn::new(self.db.reader().map_err(db_err)?, &self.known))
    }

    /// Run `f`, which changes tables or makes them, in a transaction that has `lock` alone.
    fn migrate<T>(&self, c: &mut Conn, lock: Lock, f: impl FnOnce(&mut Conn) -> Result<T, Error>) -> Result<T, Error> {
        run(c, Stmt::Begin { lock, isolated: false })?;
        match f(c) {
            Ok(r) => {
                run(c, Stmt::Commit)?;
                Ok(r)
            }
            Err(e) => {
                c.rollback();
                Err(e)
            }
        }
    }

    /// A table as this engine last saw it, if that was as `d` declares it, with rows in this shape,
    /// and the statement that fails once the database holds it another way.
    pub(crate) fn known(&self, d: &TableDef, shape: &str) -> Option<(Arc<Held>, Stmt)> {
        let known = self.known.lock().unwrap();
        let as_declared = known.get(&d.name).filter(|k| k.held.shape == shape && key_type(&k.held.layout) == d.key);
        as_declared.map(|k| (k.held.clone(), k.same.clone()))
    }

    /// A table as the database holds it.
    pub(crate) fn held(&self, c: &mut Conn, name: &str) -> Result<Option<Arc<Held>>, Error> {
        let rows = rows(c, select("_shadow_tables", strs(&["shape", "def", "row_type", "layout"]), eq("name", Kind::Text, txt(name)), vec![]))?;
        let Some(r) = rows.first() else { return Ok(None) };
        let (shape, stored, def) = (text(r.get("shape")), text(r.get("layout")), text(r.get("def")));
        if let Some(k) = self.known.lock().unwrap().get(name)
            && (&k.held.shape, &k.layout, &k.held.def) == (&shape, &stored, &def)
        {
            return Ok(Some(k.held.clone()));
        }
        let bad = |what: &str, e: serde_json::Error| db_err(format!("{}: table {name} has an unreadable {what} in _shadow_tables ({e})", self.where_));
        let row_type: Type = serde_json::from_str(&text(r.get("row_type"))).map_err(|e| bad("row type", e))?;
        let StoredLayout { layout, left, nth, referred } = serde_json::from_str(&stored).map_err(|e| bad("layout", e))?;
        self.types.load(&row_type)?;
        let layout = layout.known(&self.types).map_err(|e| db_err(format!("{}: table {name}: {}", self.where_, e.message())))?;
        let cond = Expr::And(vec![eq("name", Kind::Text, txt(name)), eq("shape", Kind::Text, txt(&shape)), eq("layout", Kind::Text, txt(&stored))]);
        let same = Stmt::Expect { table: "_shadow_tables".into(), cond };
        let held = Arc::new(Held { name: name.into(), shape, def, row_type, layout, left, nth, referred });
        self.known.lock().unwrap().insert(name.into(), Known { held: held.clone(), layout: stored, same });
        Ok(Some(held))
    }

    /// The same for one that has to be there. What this engine knows of it the database confirms
    /// along with what is asked of it next.
    fn held_by_name(&self, c: &mut Conn, name: &str) -> Result<Arc<Held>, Error> {
        let known = self.known.lock().unwrap().get(name).map(|k| (k.held.clone(), k.same.clone()));
        if let Some((held, same)) = known {
            c.later(same)?;
            return Ok(held);
        }
        self.held(c, name)?.ok_or_else(|| db_err(format!("{} has no table {name}", self.where_)))
    }

    fn stored_edges(&self, c: &mut Conn, name: &str) -> Result<Vec<Edge>, Error> {
        let rows = rows(c, select("_shadow_edges", strs(&["src", "dst", "fn"]), eq("name", Kind::Text, txt(name)), vec![]))?;
        Ok(rows.iter().map(|r| Edge { from: text(r.get("src")), to: text(r.get("dst")), fn_: text(r.get("fn")) }).collect())
    }

    fn record_edges(&self, c: &mut Conn, d: &TableDef) -> Result<(), Error> {
        self.record(c, &d.name, &def_edges(d))
    }

    /// The edges to `row` from the shapes a table has or had whose rows become it by what its type
    /// says.
    fn grown(&self, held: &Held, row: &Type) -> Vec<Edge> {
        let find = |h: &str| self.defs.get(h).ok();
        let shapes = held.left.iter().map(|l| &l.row_type).chain([&held.row_type]);
        shapes.filter_map(|t| grown::grown_edges(&find, t, row)).flatten().collect()
    }

    fn record(&self, c: &mut Conn, table: &str, edges: &[Edge]) -> Result<(), Error> {
        for e in edges.iter().filter(|e| e.fn_ != IDENTITY) {
            run(
                c,
                Stmt::Insert {
                    table: "_shadow_edges".into(),
                    columns: strs(&["name", "src", "dst", "fn"]),
                    values: vec![txt(table), txt(&e.from), txt(&e.to), txt(&e.fn_)],
                    key: strs(&["name", "src", "dst"]),
                    conflict: Conflict::Ignore,
                },
            )?;
        }
        Ok(())
    }

    fn layout(&self, d: &TableDef) -> Result<Layout, Error> {
        self.types.load(&d.row)?;
        layout_of(&self.types, &d.key, &d.row)
    }

    fn check(&self, d: &TableDef) -> Result<(), Error> {
        if d.name.starts_with(META_PREFIX) {
            return Err(rt_error("runtime", format!("table names starting with {META_PREFIX} are kept for the engine")));
        }
        Ok(())
    }

    fn create_stmt(name: &str, l: &Layout) -> Stmt {
        Stmt::Create { table: name.into(), columns: l.specs(), key: vec![l.key.name.clone()], if_missing: false }
    }

    /// Create a table for `d` and record it (inside a migration transaction).
    fn create(&self, c: &mut Conn, d: &TableDef, h: &str, version: &str) -> Result<Arc<Held>, Error> {
        let layout = self.layout(d)?;
        run(c, Self::create_stmt(&d.name, &layout))?;
        self.set_held(c, &Self::fresh(d, h, layout))?;
        self.record_edges(c, d)?;
        self.log(c, &d.name, None, &row_tag(&d.row), "created", 0, version)?;
        self.held(c, &d.name)?.ok_or_else(|| db_err(format!("table {} was created but is not recorded", d.name)))
    }

    /// A table with no rows yet, for `d`.
    fn fresh(d: &TableDef, h: &str, layout: Layout) -> Held {
        Held { name: d.name.clone(), shape: row_tag(&d.row), def: h.into(), row_type: d.row.clone(), layout, left: vec![], nth: 0, referred: vec![] }
    }

    fn set_held(&self, c: &mut Conn, t: &Held) -> Result<(), Error> {
        let row_type = stringify(&serde_json::to_value(&t.row_type).unwrap_or_default());
        let layout = StoredLayout { layout: t.layout.clone(), left: t.left.clone(), nth: t.nth, referred: t.referred.clone() };
        let layout = stringify(&serde_json::to_value(layout).unwrap_or_default());
        let key = key_t(&key_type(&t.layout));
        run(
            c,
            Stmt::Insert {
                table: "_shadow_tables".into(),
                columns: strs(&["name", "shape", "def", "key_kind", "row_type", "layout", "updated"]),
                values: vec![txt(&t.name), txt(&t.shape), txt(&t.def), txt(key), txt(&row_type), txt(&layout), txt(&iso_now())],
                key: strs(&["name"]),
                conflict: Conflict::Update,
            },
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn log(&self, c: &mut Conn, name: &str, src: Option<&str>, dst: &str, action: &str, rows: usize, version: &str) -> Result<(), Error> {
        run(
            c,
            Stmt::Insert {
                table: "_shadow_migrations".into(),
                columns: strs(&["at", "name", "src", "dst", "action", "rows", "version"]),
                values: vec![
                    txt(&iso_now()),
                    txt(name),
                    src.map(txt).unwrap_or(SqlValue::Null),
                    txt(dst),
                    txt(action),
                    SqlValue::Int(rows as i64),
                    txt(version),
                ],
                key: vec![],
                conflict: Conflict::Fail,
            },
        )?;
        Ok(())
    }

    fn along(&self, calls: &[Call], mut v: Value) -> Result<Value, Error> {
        for Call { f, way } in calls {
            v = match way {
                Some(way) => {
                    way.along(&v).map_err(|NoWay(c)| migration_err(format!("a row has `{c}`, and the version that it goes to has nothing for that"), &[]))?
                }
                None => Runtime::pure(self.defs.clone()).call(f, vec![v])?,
            };
        }
        Ok(v)
    }

    fn count(&self, c: &mut Conn, table: &str, cond: Expr) -> Result<i64, Error> {
        Ok(counted(Some(run(c, Stmt::Count { table: table.into(), cond })?)))
    }

    // ---------- migrate on swap ----------

    /// Bring every table the version with these entry points uses to its row shape,
    /// in one transaction. Call before serving the version; cheap when nothing changed.
    /// The environment can go back to the versions in `before`, and forward again to those it was
    /// rolled back from, in `after`: what tables keep for the way there stays, and the rest goes.
    pub fn prepare(&self, entries: &IndexMap<String, String>, version: &str, before: &[String], after: &[String]) -> Result<Vec<PrepareStep>, Error> {
        let id = json!([version, entries]).to_string();
        if self.prepared.lock().unwrap().as_deref() == Some(id.as_str()) {
            // They never left it, but a try to bring them to another version may have failed.
            let mut came = self.came.lock().unwrap();
            let over = came.failed.take().is_some() | came.going.take().is_some();
            drop(came);
            if over {
                self.publish();
            }
            return Ok(vec![]);
        }
        let (steps, new) = self.bring_all(entries, version, before, after).inspect_err(|e| {
            let failed = Some(FailedVersion { version: version.into(), why: told(e), at: iso_now() });
            let mut came = self.came.lock().unwrap();
            (came.failed, came.going) = (failed, None);
            drop(came);
            self.publish();
        })?;
        *self.prepared.lock().unwrap() = Some(id);
        let was = std::mem::take(&mut *self.came.lock().unwrap());
        if new || was.failed.is_some() || was.going.is_some() || steps.iter().any(|s| s.action != "kept") {
            let moved = steps.iter().filter(|s| s.action == "migrated").map(PrepareStep::moved).collect();
            let did = steps.iter().filter_map(PrepareStep::did).collect();
            *self.came.lock().unwrap() = Came { version: Some(version.into()), moved, did, ..Came::default() };
            self.publish();
        } else {
            *self.came.lock().unwrap() = was;
        }
        Ok(steps)
    }

    /// Preparing this version takes long: the store should know that somebody is at it.
    pub fn takes_long(&self, version: &str) {
        self.came.lock().unwrap().going = Some(version.into());
        self.publish();
    }

    /// What [`Self::prepare`] does to the database, and whether that was at another version before.
    fn bring_all(&self, entries: &IndexMap<String, String>, version: &str, before: &[String], after: &[String]) -> Result<(Vec<PrepareStep>, bool), Error> {
        let window = &[before, after].concat();
        let found = tables_in(self.defs.as_ref(), entries.values())?;
        found.values().flatten().try_for_each(|(h, _)| self.rules(h).map(|_| ()))?;
        let mut c = self.conn()?;
        self.migrate(&mut c, Lock::Migration, |c| {
            // It ran on this version, or was rolled back to it from the one it ran on. One that it
            // never ran on is new, also if the rollback was to another, before anybody looked.
            let last = meta(c, "version")?;
            let known = self.count(c, "_shadow_versions", eq("version", Kind::Text, txt(version)))? > 0;
            let back = last.as_ref().is_some_and(|l| l == version || known && after.contains(l));
            self.note_earlier(c, window)?;
            let mut out = vec![];
            for (name, list) in &found {
                if list.len() > 1 {
                    return Err(migration_err(
                        format!("table {name}: {} different definitions are reachable; promote a version that uses one", list.len()),
                        &[],
                    ));
                }
                let (h, d) = &list[0];
                out.extend(self.bring(c, d, h, version)?);
            }
            self.forget_versions(c, &found, version, window)?;
            out.extend(self.keep_rules(c, &found, back)?);
            let new = last.as_deref() != Some(version);
            if new {
                set_meta(c, "version", version)?;
            }
            Ok((out, new))
        })
    }

    fn bring(&self, c: &mut Conn, d: &TableDef, h: &str, version: &str) -> Result<Vec<PrepareStep>, Error> {
        self.check(d)?;
        let tag = row_tag(&d.row);
        let did = |action, from: Option<&str>, rows| PrepareStep {
            table: d.name.clone(),
            action,
            from: from.map(str::to_string),
            to: tag.clone(),
            rows,
            kept: 0,
            restored: 0,
            says: None,
            because: None,
        };
        let Some(cur) = self.held(c, &d.name)? else {
            self.create(c, d, h, version)?;
            return Ok(vec![did("created", None, None)]);
        };
        let layout = self.layout(d)?;
        let rekeyed = key_type(&cur.layout) != d.key;
        if rekeyed && self.count(c, &d.name, Expr::True)? > 0 {
            return Err(migration_err(
                format!(
                    "table {} has {} keys, and this version uses {} keys; a table's key type cannot change",
                    d.name,
                    key_t(&key_type(&cur.layout)),
                    key_t(&d.key)
                ),
                &[],
            ));
        }
        self.record_edges(c, d)?;
        if !rekeyed && cur.shape == tag && cur.layout.writes_as(&layout) {
            if cur.def != h {
                // same shape, new declaration (another migration added)
                self.set_held(c, &Held { def: h.into(), ..(*cur).clone() })?;
            }
            return Ok(vec![did("kept", None, None)]);
        }
        if !rekeyed && cur.shape == tag {
            // An earlier build wrote these rows with other columns.
            let same = Step { shape: tag.clone(), row_type: d.row.clone(), layout, there: vec![], back: Some(vec![]), left: None };
            let (next, step) = self.rewrite(c, &cur, same, false)?;
            self.log(c, &d.name, Some(&tag), &tag, step.action, step.rows.unwrap_or_default(), version)?;
            self.set_held(c, &Held { def: h.into(), ..next })?;
            return Ok(vec![step]);
        }
        let mut own = table_edges(self.defs.as_ref(), d);
        let mut edges = own.clone();
        edges.extend(self.stored_edges(c, &d.name)?);
        let mut way = if rekeyed { None } else { self.way(&cur, &edges, d, &tag)? };
        if way.is_none() && !rekeyed {
            let grown = self.grown(&cur, &d.row);
            self.record(c, &d.name, &grown)?;
            own.extend(grown.clone());
            edges.extend(grown);
            way = self.way(&cur, &edges, d, &tag)?;
        }
        let Some(way) = way else {
            // No migration leads there, which is fine for a table with no rows.
            let n = self.count(c, &d.name, Expr::True)?;
            if n > 0 {
                return Err(migration_err(
                    format!(
                        "table {} holds {n} row{} written as {}, and no migration leads from it to {}",
                        d.name,
                        if n == 1 { "" } else { "s" },
                        short_hash(&cur.shape),
                        short_hash(&tag)
                    ),
                    &[("table", &d.name), ("from", &cur.shape), ("to", &tag)],
                ));
            }
            self.unrefer(c, &d.name)?;
            run(c, Stmt::Drop { table: d.name.clone(), if_exists: false })?;
            run(c, Self::create_stmt(&d.name, &layout))?;
            for l in &cur.left {
                self.forget_kept(c, &d.name, &l.shape)?;
            }
            self.set_held(c, &Self::fresh(d, h, layout))?;
            self.log(c, &d.name, Some(&cur.shape), &tag, "recreated", 0, version)?;
            return Ok(vec![did("recreated", Some(&cur.shape), Some(0))]);
        };
        let mut at = (*cur).clone();
        let mut out = vec![];
        for s in way {
            // A version declares the way from the shapes before its own, never from later ones.
            let newer = find_path(&own, &at.shape, &s.shape).is_some();
            let (next, step) = self.rewrite(c, &at, s, newer)?;
            self.log(c, &d.name, Some(&at.shape), &next.shape, step.action, step.rows.unwrap_or_default(), version)?;
            out.push(step);
            at = next;
        }
        self.set_held(c, &Held { def: h.into(), ..at })?;
        Ok(out)
    }

    /// The step from one shape to another, if migrations lead there.
    fn step(&self, held: &Held, edges: &[Edge], from: &str, to: &str, row_type: &Type, left: Option<&Left>) -> Result<Option<Step>, Error> {
        let Some(there) = find_path(edges, from, to) else { return Ok(None) };
        let there = calls(&there);
        // The same rows under another tag (`shadow store rehash`) go back as they are.
        let back = if there.is_empty() { Some(vec![]) } else { find_path(edges, to, from).map(|p| calls(&p)) };
        self.types.load(row_type)?;
        let layout = layout_of(&self.types, &key_type(&held.layout), row_type)?;
        let left = left.map(|l| l.back.iter().map(|f| Call::of(f)).collect());
        Ok(Some(Step { shape: to.into(), row_type: row_type.clone(), layout, there, back, left }))
    }

    /// The steps out to `to`, a shape the table left. None if it can't come back to it.
    fn steps_back(&self, held: &Held, edges: &[Edge], to: &str) -> Result<Option<Vec<Step>>, Error> {
        let Some(trail) = held.trail(to) else { return Ok(None) };
        let mut at = held.shape.as_str();
        let mut out = vec![];
        for l in trail {
            let Some(s) = self.step(held, edges, at, &l.shape, &l.row_type, Some(l))? else { return Ok(None) };
            out.push(s);
            at = &l.shape;
        }
        Ok(Some(out))
    }

    /// The steps from a table's shape to `d`'s. They pass through the shape with the shortest way
    /// there (the newest of those as near): the one held, or one the table left. So a version
    /// made from one that was rolled back gets what that one kept.
    fn way(&self, held: &Held, edges: &[Edge], d: &TableDef, tag: &str) -> Result<Option<Vec<Step>>, Error> {
        let shapes = held.left.iter().map(|l| (l.nth, l.shape.as_str())).chain([(held.nth, held.shape.as_str())]);
        let mut starts: Vec<(usize, Reverse<usize>, &str)> =
            shapes.filter_map(|(nth, s)| Some((calls(&find_path(edges, s, tag)?).len(), Reverse(nth), s))).collect();
        starts.sort();
        for (_, _, start) in starts {
            let Some(mut steps) = self.steps_back(held, edges, start)? else { continue };
            if start != tag {
                let Some(last) = self.step(held, edges, start, tag, &d.row, None)? else { continue };
                steps.push(last);
            }
            return Ok(Some(steps));
        }
        Ok(None)
    }

    /// A row one step on from the layout `l`, with what was kept of it given back (and whether
    /// there was any).
    fn over(&self, l: &Layout, s: &Step, kept: Option<&String>, v: Value) -> Result<(Value, bool), Error> {
        let (Some(kept), Some(by)) = (kept, &s.left) else { return Ok((self.along(&s.there, v)?, false)) };
        let came = self.along(&s.there, v.clone())?;
        // Compared by the migrations it was kept by: the version served now may declare others.
        let as_kept = if *by == s.there { came.clone() } else { self.along(by, v.clone()).unwrap_or_else(|_| came.clone()) };
        let fields = unchanged(&self.types, &s.layout, kept, &as_kept)?;
        self.put_in(came, fields, s.back.as_deref().unwrap_or_default(), l, &v)
    }

    /// `row` with these fields put in, as far as the shape it comes from can't tell: sent there
    /// (`back`, to the layout `l`), it must read as the row it came from (`from`), or as `row` does.
    fn put_in(&self, row: Value, fields: Fields, back: &[Call], l: &Layout, from: &Value) -> Result<(Value, bool), Error> {
        if fields.is_empty() {
            return Ok((row, false));
        }
        let plain = self.along(back, row.clone()).ok();
        let fits = |v: &Value| match self.along(back, v.clone()) {
            Ok(v) => either(&self.types, l, &v, from, plain.as_ref()),
            Err(_) => Ok(false),
        };
        let with = |fields: &[(&Column, Value)], mut v: Value| {
            for (c, x) in fields {
                set_part(c, &mut v, x.clone());
            }
            v
        };
        let all = with(&fields, row.clone());
        if fits(&all)? {
            return Ok((all, true));
        }
        // Together they don't fit, so one at a time.
        let (mut out, mut any) = (row, false);
        for f in &fields {
            let next = with(std::slice::from_ref(f), out.clone());
            if fits(&next)? {
                (out, any) = (next, true);
            }
        }
        Ok((out, any))
    }

    /// Every row of a table goes into a fresh one beside it, which takes its place. What the new
    /// shape can't give back of a row is kept. Gives how many rows there are, how many of them had
    /// something kept, and how many got something back.
    fn copy(&self, c: &mut Conn, at: &Held, to: &Step) -> Result<(usize, usize, usize), Error> {
        let name = &at.name;
        // Postgres cuts names after 63 bytes, and this one must not come out as the table's own.
        let tmp = if name.len() > 50 { "_shadow_new".to_string() } else { format!("{name}__shadow_new") };
        run(c, Stmt::Drop { table: tmp.clone(), if_exists: true })?;
        run(c, Self::create_stmt(&tmp, &to.layout))?;
        let cols = to.layout.specs();
        let kept_cols = ["name", "key", "shape", "fields"].map(|n| spec(n, Kind::Text, false));
        let kq = at.layout.key.name.clone();
        let kk = at.layout.key.kind;
        let (mut done, mut kept, mut restored) = (0, 0, 0);
        let mut last: Option<SqlValue> = None;
        loop {
            // A page at a time, by key, so a big table is never held at once.
            let cond = match &last {
                None => Expr::True,
                Some(k) => Expr::Cmp { col: kq.as_str().into(), kind: kk, op: CmpOp::Gt, value: k.clone() },
            };
            let page =
                rows(c, Stmt::Select { table: name.clone(), columns: at.layout.names(), cond, order: by(&kq, kk), limit: Some(PAGE as i64), offset: 0 })?;
            let keys: Vec<SqlValue> = page.iter().map(|r| r.get(&kq).cloned().unwrap_or(SqlValue::Null)).collect();
            let ask = keys.chunks(GET_MANY_CHUNK).filter(|_| to.left.is_some()).map(|ks| Self::ask_kept(name, &to.shape, Some(ks)));
            let had = Self::kept(c.ask(ask.collect())?);
            let (mut moving, mut keeping) = (vec![], vec![]);
            for (row, key) in page.iter().zip(&keys) {
                let k = decode_key(&at.layout, key);
                let moved = decode_row(&self.types, &at.layout, row).and_then(|v| {
                    let (next, given) = self.over(&at.layout, to, had.get(&text(Some(key))), v.clone())?;
                    // A `down` that fails on a row keeps nothing of it: the table can't come back that way.
                    let back = to.back.as_ref().and_then(|b| self.along(b, next.clone()).ok());
                    let fields = back.map(|b| lost(&self.types, &at.layout, &v, &b)).transpose()?.flatten();
                    Ok((next, given, fields))
                });
                let (next, given, fields) = moved.map_err(|e| {
                    let ks = stringify(&to_json(&k));
                    let kt = match &k {
                        Value::Text(s) => s.to_string(),
                        other => stringify(&to_json(other)),
                    };
                    let why = told(&e).unwrap_or_else(|| "the migration of one of its rows failed".into());
                    let mut failed = private_err(
                        format!("table {name}: migrating the row with key {ks} failed: {}", e.message()),
                        &format!("table {name}: {why}"),
                        &[("table", name), ("key", &kt)],
                    );
                    failed.trace = e.trace;
                    failed
                })?;
                let mut values = vec![encode_key(&to.layout, &k)?];
                values.extend(encode_row(&self.types, &to.layout, &next)?);
                moving.push(values);
                keeping.extend(fields.map(|f| vec![txt(name), txt(&text(Some(key))), txt(&at.shape), txt(&f)]));
                restored += usize::from(given);
            }
            done += moving.len();
            kept += keeping.len();
            insert_many(c, &tmp, &cols, moving)?;
            insert_many(c, "_shadow_kept", &kept_cols, keeping)?;
            if page.len() < PAGE {
                break;
            }
            last = keys.last().cloned();
        }
        self.unrefer(c, name)?;
        run(c, Stmt::Drop { table: name.clone(), if_exists: false })?;
        run(c, Stmt::Rename { from: tmp, to: name.clone() })?;
        Ok((done, kept, restored))
    }

    /// Bring a table one step on, or give it other columns for the shape it has. `newer` says which
    /// of the two shapes came first, if the table never had this one.
    fn rewrite(&self, c: &mut Conn, at: &Held, to: Step, newer: bool) -> Result<(Held, PrepareStep), Error> {
        let name = &at.name;
        // Nothing is kept for the shape it leaves, unless a build that didn't know of this left some.
        self.forget_kept(c, name, &at.shape)?;
        let same = |calls: &[Call]| calls.iter().all(Call::changes_nothing);
        let undone = |back: &[Call]| back.len() == to.there.len() && back.iter().rev().zip(&to.there).all(|(b, t)| b.undoes(t));
        // The types differ in their tag, in labels, or in values that no row has yet, and nothing
        // waits to be given back, so the rows can stay where they are.
        let stay = same(&to.there)
            && to.back.as_deref().is_some_and(|back| same(back) || undone(back))
            && at.layout.writes_as(&to.layout)
            && (to.left.is_none() || self.count(c, "_shadow_kept", Self::kept_for(name, &to.shape))? == 0);
        let (done, kept, restored) = if stay { (self.count(c, name, Expr::True)? as usize, 0, 0) } else { self.copy(c, at, &to)? };
        self.forget_kept(c, name, &to.shape)?;
        let action = if to.shape == at.shape { "rewritten" } else { "migrated" };
        let from = Some(at.shape.clone());
        let step = PrepareStep { table: name.clone(), action, from, to: to.shape.clone(), rows: Some(done), kept, restored, says: None, because: None };
        if to.shape == at.shape {
            return Ok((Held { layout: to.layout, ..at.clone() }, step));
        }
        let mut left = at.left.clone();
        let (nth, was) = match left.iter().position(|l| l.shape == to.shape) {
            Some(i) => (left.remove(i).nth, at.nth),
            None => {
                // In between the others: next to the one it came from.
                let nth = at.nth + usize::from(newer);
                for l in left.iter_mut().filter(|l| l.nth >= nth) {
                    l.nth += 1;
                }
                (nth, at.nth + usize::from(!newer))
            }
        };
        match &to.back {
            // The same rows under another tag: what led back to the old tag leads back to the new one.
            Some(_) if to.there.is_empty() => {
                for l in left.iter_mut().filter(|l| l.toward == at.shape) {
                    l.toward = to.shape.clone();
                }
            }
            Some(back) => {
                let back = back.iter().map(|c| c.f.clone()).collect();
                left.push(Left { shape: at.shape.clone(), row_type: at.row_type.clone(), toward: to.shape.clone(), back, nth: was });
            }
            None => {}
        }
        let mut next = Held { shape: to.shape, row_type: to.row_type, layout: to.layout, left, nth, ..at.clone() };
        // With no way back, the shapes behind the one it leaves are out of reach too.
        let (stay, gone): (Vec<Left>, Vec<Left>) = next.left.iter().cloned().partition(|l| next.trail(&l.shape).is_some());
        for l in &gone {
            self.forget_kept(c, name, &l.shape)?;
        }
        next.left = stay;
        Ok((next, step))
    }

    // ---------- rules ----------

    /// The rules of a table, by its definition.
    pub(crate) fn rules(&self, h: &str) -> Result<Arc<[Rule]>, Error> {
        if let Some(rules) = self.rules.lock().unwrap().get(h) {
            return Ok(rules.clone());
        }
        let rules: Arc<[Rule]> = rules_of(&self.defs, h)?.into();
        self.rules.lock().unwrap().insert(h.into(), rules.clone());
        Ok(rules)
    }

    /// Whether the database may refuse this write because of a rule.
    pub(crate) fn may_refuse(&self, write: &Stmt) -> bool {
        let (table, deletes) = match write {
            Stmt::Insert { table, .. } => (table, false),
            Stmt::Delete { table, .. } => (table, true),
            Stmt::CheckReferences => return true,
            _ => return false,
        };
        let held = self.known.lock().unwrap().get(table).map(|k| k.held.clone());
        let refuses = |t: Arc<Held>| {
            if deletes { !t.referred.is_empty() } else { self.rules(&t.def).is_ok_and(|rules| rules.iter().any(|r| r.is != Is::Index)) }
        };
        held.is_none_or(refuses) && !table.starts_with(META_PREFIX)
    }

    /// What the database keeps these rules with, given the columns that it holds the table in: for a
    /// reference that is an index too, or a delete in the other table would look at every row.
    fn keepers<'a>(&self, held: &Held, rules: &'a [Rule]) -> Result<Vec<Keeper<'a>>, Error> {
        let mut out: Vec<Keeper> = vec![];
        let mut firsts = BTreeSet::new();
        let (references, indexes): (Vec<&Rule>, Vec<&Rule>) = rules.iter().partition(|r| r.to.is_some());
        for rule in indexes.into_iter().chain(references) {
            let columns = crate::query::index(&held.layout, rule)?;
            let first = columns.first().map(|o| (o.col.col.clone(), o.col.path.clone()));
            if rule.to.is_some() && firsts.contains(&first) {
                continue;
            }
            firsts.insert(first);
            let unique = rule.is == Is::Unique;
            let made_of = columns.iter().map(|o| json!([o.col.col, o.col.path, o.kind, o.nullable])).collect();
            let name = rule_name(&held.name, rule, if unique { "unique" } else { "index" }, made_of);
            if out.iter().all(|k| k.name != name) {
                out.push(Keeper { rule, make: Stmt::CreateIndex { name: name.clone(), table: held.name.clone(), columns, unique }, name });
            }
        }
        Ok(out)
    }

    /// The references that these rules are, each with the table that it leads to.
    fn references<'a>(held: &Held, rules: &'a [Rule]) -> impl Iterator<Item = (&'a Rule, &'a To, Reference)> {
        let table = held.name.clone();
        rules.iter().filter_map(move |rule| {
            let to = rule.to.as_ref()?;
            let column = rule.fields().concat();
            let name = rule_name(&table, rule, "refers", json!([column, to.table]));
            Some((rule, to, Reference { name, table: table.clone(), column, on_delete: to.on_delete, later: false }))
        })
    }

    /// The error for a write that broke the rule that the database keeps with this, or for a delete
    /// of a row that others refer to.
    pub(crate) fn broken(&self, by: &str, deleted: bool) -> Error {
        let known = self.known.lock().unwrap().values().map(|k| k.held.clone()).collect::<Vec<_>>();
        if let Some(r) = known.iter().flat_map(|t| &t.referred).find(|r| r.name == by) {
            let (table, column) = (r.table.as_str(), vec![r.column.clone()]);
            return if deleted { in_use(table, column) } else { broken(Is::References.name(), table, column) };
        }
        let rule = known.iter().find_map(|held| {
            let rules = self.rules(&held.def).ok()?;
            let index = self.keepers(held, &rules).ok()?.into_iter().find(|k| k.name == by).map(|k| k.rule);
            let rule = index.or_else(|| Self::references(held, &rules).find(|(_, _, r)| r.name == by).map(|(rule, ..)| rule))?;
            Some(if deleted { in_use(&held.name, rule.fields()) } else { rule.broken(&held.name) })
        });
        // Of a version that this server doesn't know yet.
        let of = known.iter().map(|h| h.name.as_str()).filter(|t| by.starts_with(&format!("{}_", sql_name(t)))).max_by_key(|t| t.len());
        rule.unwrap_or_else(|| {
            let is = if refers(by) { Is::References } else { Is::Unique };
            if deleted { in_use(of.unwrap_or(by), vec![]) } else { broken(is.name(), of.unwrap_or(by), vec![]) }
        })
    }

    /// Have the database keep the rules of these tables, and no reference of another. If rows break
    /// a rule, that fails. With `anyway` the table goes without it, or a reference is only for what
    /// is written from now on.
    fn keep_rules(&self, c: &mut Conn, found: &FoundTables, anyway: bool) -> Result<Vec<PrepareStep>, Error> {
        let all: Vec<String> = rows(c, select("_shadow_tables", strs(&["name"]), Expr::True, vec![]))?.iter().map(|r| text(r.get("name"))).collect();
        let mut there: HashMap<String, BTreeSet<String>> = HashMap::new();
        for r in rows(c, Stmt::Indexes { tables: all.clone() })? {
            let name = text(r.get("name"));
            if names_rule(&name) {
                there.entry(text(r.get("table"))).or_default().insert(name);
            }
        }
        // This version neither reads nor writes the others, so they must not keep it from a delete.
        for table in all.into_iter().filter(|t| !found.contains_key(t)) {
            for name in there.remove(&*sql_name(&table)).unwrap_or_default().into_iter().filter(|n| refers(n)) {
                run(c, Stmt::DropReference { name, table: table.clone() })?;
            }
        }
        let (mut out, mut to) = (vec![], References::new());
        for (name, list) in found {
            let has = there.remove(&*sql_name(name)).unwrap_or_default();
            out.extend(self.keep_rules_of(c, name, &list[0].0, has, anyway, &mut to)?);
        }
        self.note_references(c, to, false)?;
        Ok(out)
    }

    /// Note at each table which references there are to it: these, and with `more` those that were.
    /// That needs no code of the tables, which may be gone.
    fn note_references(&self, c: &mut Conn, mut to: References, more: bool) -> Result<(), Error> {
        let columns = strs(&["name", "shape", "def", "key_kind", "row_type", "layout", "updated"]);
        for r in rows(c, select("_shadow_tables", columns.clone(), Expr::True, vec![]))? {
            let Ok(mut layout) = serde_json::from_str::<Map<String, Json>>(&text(r.get("layout"))) else { continue };
            let had: Vec<Reference> = layout.get("referred").and_then(|r| Vec::deserialize(r).ok()).unwrap_or_default();
            let mut has = if more { had.clone() } else { vec![] };
            has.extend(to.remove(&text(r.get("name"))).unwrap_or_default());
            if has == had {
                continue;
            }
            layout.insert("referred".into(), json!(has));
            let layout = txt(&stringify(&Json::Object(layout)));
            let values = columns.iter().map(|n| if n == "layout" { layout.clone() } else { r.get(n).cloned().unwrap_or(SqlValue::Null) }).collect();
            let (table, columns) = ("_shadow_tables".into(), columns.clone());
            run(c, Stmt::Insert { table, columns, values, key: strs(&["name"]), conflict: Conflict::Update })?;
        }
        Ok(())
    }

    /// The same for one table, which `has` these.
    fn keep_rules_of(
        &self,
        c: &mut Conn,
        table: &str,
        h: &str,
        mut has: BTreeSet<String>,
        anyway: bool,
        references: &mut References,
    ) -> Result<Vec<PrepareStep>, Error> {
        let rules = self.rules(h)?;
        if rules.is_empty() && has.is_empty() {
            return Ok(vec![]);
        }
        let Some(held) = self.held(c, table)? else { return Ok(vec![]) };
        let mut new = self.keepers(&held, &rules)?;
        for (rule, to, mut by) in Self::references(&held, &rules) {
            let its = if to.table == table { Some(held.clone()) } else { self.held(c, &to.table)? };
            let Some(Held { layout: Layout { key, .. }, referred, .. }) = its.as_deref() else {
                return Err(migration_err(format!("table {table} refers to the table {}, which the database doesn't have", to.table), &[("table", table)]));
            };
            let column = held.layout.columns.iter().find(|c| c.name == by.column);
            if column.is_none_or(|c| c.keeps.kind() != key.kind) {
                let msg = format!("table {table} refers to the table {} by `{}`, which is not of the type of its keys", to.table, by.column);
                return Err(migration_err(msg, &[("table", table)]));
            }
            let (to, key, name, column) = (to.table.clone(), key.name.clone(), by.name.clone(), by.column.clone());
            by.later = has.contains(&name) && referred.iter().any(|r| r.name == name && r.later);
            if by.later && !anyway {
                // From now on it has to hold for the others too.
                run(c, Stmt::DropReference { name: name.clone(), table: table.into() })?;
                has.remove(&name);
                by.later = false;
            }
            new.push(Keeper { rule, make: Stmt::CreateReference { name: name.clone(), table: table.into(), column, to: to.clone(), key, later: false }, name });
            references.entry(to).or_default().push(by);
        }
        new.retain(|k| !has.remove(&k.name));
        let did = |says: String| PrepareStep {
            table: table.into(),
            action: "indexed",
            from: None,
            to: held.shape.clone(),
            rows: None,
            kept: 0,
            restored: 0,
            says: Some(says),
            because: None,
        };
        let mut out = vec![];
        for name in has {
            let (what, drop) = match refers(&name) {
                true => ("reference", Stmt::DropReference { name: name.clone(), table: table.into() }),
                false => ("index", Stmt::DropIndex { name: name.clone() }),
            };
            out.push(did(format!("the {what} {name} is gone")));
            run(c, drop)?;
        }
        for keeper in new {
            let what = keeper.what();
            c.later(Stmt::Save(1))?;
            let Err(e) = c.try_ask(vec![keeper.make.clone(), Stmt::Keep(1)]) else {
                out.push(did(format!("{what} is new")));
                continue;
            };
            let failed = || {
                let told = format!("table {table}: {what} could not be made");
                private_err(format!("{told}: {}", e.message), &told, &[("table", table)])
            };
            run(c, Stmt::Undo(1)).map_err(|_| failed())?; // Or the connection is gone.
            let broken = match keeper.count() {
                Some(count) => Some(counted(Some(run(c, count)?))).filter(|n| *n > 0).map(|n| keeper.broken_by(n)),
                None => None,
            };
            if anyway {
                let because = broken.is_none().then(|| e.message.clone());
                let why = broken.as_ref().map_or("it could not be made", |(rows, _)| rows);
                let mut says = format!("it goes without {what}, because {why}");
                if let (Some(_), Stmt::CreateReference { name, table, column, to, key, .. }) = (&broken, keeper.make.clone()) {
                    references.get_mut(&to).into_iter().flatten().filter(|r| r.name == name).for_each(|r| r.later = true);
                    run(c, Stmt::CreateReference { name, table, column, to, key, later: true })?;
                    says = format!("{what} is only for rows written from now on, because {why}");
                }
                out.push(PrepareStep { because, ..did(says) });
                continue;
            }
            let Some((rows, may)) = broken else { return Err(failed()) };
            return Err(migration_err(format!("table {table}: {rows}, and the new version says that {may}"), &[("table", table)]));
        }
        Ok(out)
    }

    /// Take the references from and to a table that is about to be replaced: [`Self::keep_rules`]
    /// makes them again.
    fn unrefer(&self, c: &mut Conn, table: &str) -> Result<(), Error> {
        for r in rows(c, select("_shadow_tables", strs(&["name", "layout"]), Expr::True, vec![]))? {
            let Ok(StoredLayout { referred, .. }) = serde_json::from_str(&text(r.get("layout"))) else { continue };
            for by in referred.into_iter().filter(|by| by.table == table || text(r.get("name")) == table) {
                run(c, Stmt::DropReference { name: by.name, table: by.table })?;
            }
        }
        Ok(())
    }

    // ---------- what is kept for the way back ----------

    /// Asks what is kept for a shape the table left: of these rows (GET_MANY_CHUNK at most), or of all.
    fn ask_kept(table: &str, shape: &str, keys: Option<&[SqlValue]>) -> Stmt {
        let mut all = vec![eq("name", Kind::Text, txt(table)), eq("shape", Kind::Text, txt(shape))];
        all.extend(keys.map(|ks| Expr::In { col: "key".into(), kind: Kind::Text, values: ks.iter().map(|k| txt(&text(Some(k)))).collect() }));
        select("_shadow_kept", strs(&["key", "fields"]), Expr::And(all), vec![])
    }

    /// What [`Self::ask_kept`] found, by key.
    fn kept(answers: impl IntoIterator<Item = Answer>) -> HashMap<String, String> {
        answers.into_iter().flat_map(|a| a.rows).map(|r| (text(r.get("key")), text(r.get("fields")))).collect()
    }

    /// Keeps these fields of a row for a shape the table left, or nothing (None).
    fn keep(table: &str, key: &SqlValue, shape: &str, fields: Option<String>) -> Stmt {
        let key = txt(&text(Some(key)));
        match fields {
            Some(f) => Stmt::Insert {
                table: "_shadow_kept".into(),
                columns: strs(&["name", "key", "shape", "fields"]),
                values: vec![txt(table), key, txt(shape), txt(&f)],
                key: strs(&["name", "key", "shape"]),
                conflict: Conflict::Update,
            },
            None => Stmt::Delete {
                table: "_shadow_kept".into(),
                cond: Expr::And(vec![eq("name", Kind::Text, txt(table)), eq("key", Kind::Text, key), eq("shape", Kind::Text, txt(shape))]),
            },
        }
    }

    fn forget_kept(&self, c: &mut Conn, table: &str, shape: &str) -> Result<(), Error> {
        run(c, Stmt::Delete { table: "_shadow_kept".into(), cond: Self::kept_for(table, shape) })?;
        Ok(())
    }

    /// Which rows of `_shadow_kept` are for this shape of a table.
    fn kept_for(table: &str, shape: &str) -> Expr {
        Expr::And(vec![eq("name", Kind::Text, txt(table)), eq("shape", Kind::Text, txt(shape))])
    }

    fn note_version(&self, c: &mut Conn, version: &str, shapes: Map<String, Json>) -> Result<(), Error> {
        run(
            c,
            Stmt::Insert {
                table: "_shadow_versions".into(),
                columns: strs(&["version", "shapes"]),
                values: vec![txt(version), txt(&stringify(&Json::Object(shapes)))],
                key: strs(&["version"]),
                conflict: Conflict::Update,
            },
        )?;
        Ok(())
    }

    /// In a database whose last build noted no versions, take it that they use what it holds.
    fn note_earlier(&self, c: &mut Conn, window: &[String]) -> Result<(), Error> {
        if self.count(c, "_shadow_versions", Expr::True)? > 0 {
            return Ok(());
        }
        let held = rows(c, select("_shadow_tables", strs(&["name", "shape"]), Expr::True, vec![]))?;
        let shapes: Map<String, Json> = held.iter().map(|r| (text(r.get("name")), json!(text(r.get("shape"))))).collect();
        for v in window.iter().filter(|_| !shapes.is_empty()) {
            self.note_version(c, v, shapes.clone())?;
        }
        Ok(())
    }

    /// Note the row shapes this version uses, and forget what tables keep for shapes that neither
    /// it nor a version in `window` uses: the environment can't come back to them.
    fn forget_versions(&self, c: &mut Conn, found: &FoundTables, version: &str, window: &[String]) -> Result<(), Error> {
        self.note_version(c, version, found.iter().map(|(name, l)| (name.clone(), json!(row_tag(&l[0].1.row)))).collect())?;
        let mut used: HashSet<(String, String)> = HashSet::new();
        for r in rows(c, select("_shadow_versions", strs(&["version", "shapes"]), Expr::True, vec![]))? {
            let v = text(r.get("version"));
            if v != version && !window.contains(&v) {
                run(c, Stmt::Delete { table: "_shadow_versions".into(), cond: eq("version", Kind::Text, txt(&v)) })?;
                continue;
            }
            let shapes: Map<String, Json> = serde_json::from_str(&text(r.get("shapes"))).unwrap_or_default();
            used.extend(shapes.into_iter().filter_map(|(name, s)| Some((name, s.as_str()?.to_string()))));
        }
        for r in rows(c, select("_shadow_tables", strs(&["name", "layout"]), Expr::True, vec![]))? {
            if !serde_json::from_str::<StoredLayout>(&text(r.get("layout"))).is_ok_and(|l| !l.left.is_empty()) {
                continue;
            }
            let Some(held) = self.held(c, &text(r.get("name")))? else { continue };
            let mut t = (*held).clone();
            // One that others lead back through stays as long as they do.
            let unused =
                |t: &Held| t.left.iter().position(|l| !used.contains(&(t.name.clone(), l.shape.clone())) && t.left.iter().all(|m| m.toward != l.shape));
            while let Some(i) = unused(&t) {
                let l = t.left.remove(i);
                self.forget_kept(c, &t.name, &l.shape)?;
            }
            if t.left.len() < held.left.len() {
                self.set_held(c, &t)?;
            }
        }
        Ok(())
    }

    /// The version that the tables were made for last.
    pub fn version(&self) -> Result<Option<String>, Error> {
        meta(&mut self.reader()?, "version")
    }

    /// The rows in each table, counted up to `most`.
    pub fn rows_up_to(&self, most: usize) -> Result<BTreeMap<String, usize>, Error> {
        let mut c = self.reader()?;
        let mut out = BTreeMap::new();
        for r in rows(&mut c, select("_shadow_tables", strs(&["name"]), Expr::True, vec![]))? {
            let table = text(r.get("name"));
            let Some(held) = self.held(&mut c, &table)? else { continue };
            let columns = vec![held.layout.key.name.clone()];
            let some = Stmt::Select { table: table.clone(), columns, cond: Expr::True, order: vec![], limit: Some(most as i64), offset: 0 };
            out.insert(table, rows(&mut c, some)?.len());
        }
        Ok(out)
    }

    /// What the database holds, as the store learns it (data/<env>/sql/state).
    pub fn state(&self) -> Result<Json, Error> {
        let mut c = self.reader()?;
        let mut tables = Map::new();
        for r in rows(&mut c, select("_shadow_tables", strs(&["name", "shape", "def", "key_kind"]), Expr::True, by("name", Kind::Text)))? {
            let key = if text(r.get("key_kind")) == "Int" { "Int" } else { "Text" };
            tables.insert(text(r.get("name")), json!({ "shape": text(r.get("shape")), "key": key, "def": text(r.get("def")) }));
        }
        let mut edges = Map::new();
        let order = ["name", "src", "dst"].iter().map(|c| sorted(c, Kind::Text, false)).collect();
        for r in rows(&mut c, select("_shadow_edges", strs(&["name", "src", "dst", "fn"]), Expr::True, order))? {
            let list = edges.entry(text(r.get("name"))).or_insert_with(|| Json::Array(vec![]));
            if let Json::Array(xs) = list {
                xs.push(json!({ "from": text(r.get("src")), "to": text(r.get("dst")), "fn": text(r.get("fn")) }));
            }
        }
        let mut out = json!({ "engine": self.engine(), "tables": tables, "edges": edges, "at": iso_now() });
        let version = meta(&mut c, "version")?;
        let came = self.came.lock().unwrap();
        if came.version.is_some() && came.version == version {
            out["moved"] = json!(came.moved);
            out["did"] = json!(came.did);
        }
        let more = [("version", json!(version)), ("failed", json!(came.failed)), ("going", json!(came.going))];
        more.into_iter().filter(|(_, v)| !v.is_null()).for_each(|(k, v)| out[k] = v);
        Ok(out)
    }

    /// Tell the store what the database holds, for promote's and rollback's checks.
    pub(crate) fn publish(&self) {
        let Some(store) = self.store.clone() else { return };
        let Ok(state) = self.state() else { return };
        let key = sql_state_key(&self.env);
        let body = stringify(&state);
        co_await(async move {
            for _ in 0..20 {
                let Ok(cur) = store.get(&key).await else { return };
                if let Ok(Some(_)) = store.put_if_match(&key, &body, cur.as_ref().map(|c| c.etag.as_str())).await {
                    return;
                }
            }
        });
    }

    // ---------- Table.* ----------

    pub(crate) fn def(&self, t: &Value) -> Result<(Arc<TableDef>, String, String), Error> {
        let Value::Fn(f) = t else { return Err(rt_error("runtime", "expected a table")) };
        let d = self.defs.get(&f.h)?;
        let Def::Table(td) = &*d else { return Err(rt_error("runtime", format!("{} is not a table", short_hash(&f.h)))) };
        Ok((td.clone(), f.h.clone(), row_tag(&td.row)))
    }

    /// Make those of these tables (each with its definition) that nobody prepared yet, in a
    /// migration of its own. Says whether it did: another connection may have made them while this
    /// one waited for the lock. Who calls this tells the store ([`Self::publish`]), once it has let
    /// go of the connection.
    pub(crate) fn make(&self, c: &mut Conn, all: &[(&TableDef, &str)]) -> Result<bool, Error> {
        for (d, h) in all {
            self.check(d)?;
            self.rules(h)?;
        }
        self.migrate(c, Lock::Setup, |c| {
            let mut new = vec![];
            for (d, h) in all {
                if self.held(c, &d.name)?.is_none() {
                    self.create(c, d, h, "")?;
                    new.push((d, h));
                }
            }
            let mut to = References::new();
            for (d, h) in &new {
                self.keep_rules_of(c, &d.name, h, BTreeSet::new(), false, &mut to)?;
            }
            if !to.is_empty() {
                self.note_references(c, to, true)?;
            }
            Ok(!new.is_empty())
        })
    }

    /// Make the tables among these definitions that nobody prepared yet: for code that runs before
    /// a server does.
    pub fn make_missing(&self, tables: &[String]) -> Result<(), Error> {
        let found = tables_in(self.defs.as_ref(), tables)?;
        let all: Vec<(&TableDef, &str)> = found.values().flatten().map(|(h, d)| (&**d, h.as_str())).collect();
        let mut c = self.conn()?;
        for (d, _) in &all {
            if self.held(&mut c, &d.name)?.is_none() {
                let made = self.make(&mut c, &all)?;
                drop(c);
                if made {
                    self.publish();
                }
                break;
            }
        }
        Ok(())
    }

    /// The first of these tables whose rows aren't as its definition here says: a server moves them
    /// when it starts to serve the version that it is of.
    pub fn not_moved(&self, tables: &[String]) -> Result<Option<String>, Error> {
        let mut c = self.reader()?;
        for h in tables {
            let d = self.defs.get(h)?;
            let Def::Table(d) = &*d else { continue };
            let Some(held) = self.held(&mut c, &d.name)? else { continue };
            let tag = row_tag(&d.row);
            let same = |e: &Edge| e.fn_ == IDENTITY && e.from == held.shape && e.to == tag;
            let there = held.shape == tag || table_edges(self.defs.as_ref(), d).iter().any(same);
            if !there || key_type(&held.layout) != d.key {
                return Ok(Some(d.name.clone()));
            }
        }
        Ok(None)
    }

    /// The table as held, with the steps between its shape and the one this code uses (none
    /// when they match). Read inside the request's transaction, so a migration can't change it
    /// underneath.
    pub(crate) fn found(&self, c: &mut Conn, d: &TableDef, tag: &str, held: Arc<Held>) -> Result<Found, Error> {
        // No step leads from one type of keys to another, and only an empty table takes another.
        if key_type(&held.layout) != d.key {
            return Err(migration_err(
                format!(
                    "table {} now has {} keys, and this code uses {} keys; it is running on a version older or newer than the one served",
                    d.name,
                    key_t(&key_type(&held.layout)),
                    key_t(&d.key)
                ),
                &[("table", &d.name)],
            ));
        }
        if held.shape == tag {
            return Ok((held, vec![]));
        }
        let mut edges = table_edges(self.defs.as_ref(), d);
        edges.extend(self.stored_edges(c, &d.name)?);
        let steps = self.way(&held, &edges, d, tag)?;
        let there = steps.is_some();
        if let Some(steps) = steps.filter(|steps| steps.iter().all(|s| s.back.is_some())) {
            return Ok((held, steps));
        }
        Err(migration_err(
            format!(
                "table {} now holds rows as {}, and this code uses {} with no migration {} it; it is running on a version older or newer than the one served",
                d.name,
                short_hash(&held.shape),
                short_hash(tag),
                if there { "to" } else { "from" }
            ),
            &[("table", &d.name), ("from", &held.shape), ("to", tag)],
        ))
    }

    fn by_key(held: &Held, key: &SqlValue) -> Expr {
        eq(&held.layout.key.name, held.layout.key.kind, key.clone())
    }

    /// Asks for the rows that meet `cond`, those of `keys` if it names some, and for what is kept
    /// of them at each step, for code on another version.
    fn ask_rows((held, steps): &Found, cond: Expr, order: Vec<Order>, keys: Option<&[SqlValue]>) -> Vec<Stmt> {
        let kept = steps.iter().filter(|s| s.left.is_some()).map(|s| Self::ask_kept(&held.name, &s.shape, keys));
        std::iter::once(select(&held.name, held.layout.names(), cond, order)).chain(kept).collect()
    }

    /// What [`Self::ask_rows`] found kept, by step and key.
    fn kept_along(steps: &[Step], answers: &mut Answers) -> Vec<HashMap<String, String>> {
        steps.iter().map(|s| Self::kept(s.left.as_ref().and_then(|_| answers.next()))).collect()
    }

    /// The rows that [`Self::ask_rows`] found, as this code knows them, with their keys.
    fn rows_of(&self, (held, steps): &Found, answers: &mut Answers) -> Result<Vec<(Value, Value)>, Error> {
        let l = &held.layout;
        let rows = answers.next().unwrap_or_default().rows;
        let kept = Self::kept_along(steps, answers);
        rows.iter()
            .map(|r| {
                let key = r.get(&l.key.name).unwrap_or(&SqlValue::Null);
                Ok((decode_key(l, key), self.seen(held, steps, &kept, key, decode_row(&self.types, l, r)?)?))
            })
            .collect()
    }

    /// A stored row as the code at the end of `steps` knows it.
    fn seen(&self, held: &Held, steps: &[Step], kept: &[HashMap<String, String>], key: &SqlValue, mut v: Value) -> Result<Value, Error> {
        let mut l = &held.layout;
        for (s, k) in steps.iter().zip(kept) {
            v = self.over(l, s, k.get(&text(Some(key))), v)?.0;
            l = &s.layout;
        }
        Ok(v)
    }

    /// `Table.get`: the row under a key.
    pub(crate) fn get<'a>(&'a self, found: &'a Found, key: &Value) -> Result<Read<'a>, Error> {
        if has_nul(key) {
            return Ok(Read::new(vec![], |_| Ok(Value::none())));
        }
        let key = encode_key(&found.0.layout, key)?;
        let ask = Self::ask_rows(found, Self::by_key(&found.0, &key), vec![], Some(std::slice::from_ref(&key)));
        Ok(Read::new(ask, |a| Ok(self.rows_of(found, a)?.pop().map_or_else(Value::none, |(_, row)| Value::some(row)))))
    }

    /// `Table.getMany`: the rows of these keys, in the keys' order (None where there is none), read
    /// with one `SELECT ... WHERE key IN (...)` per GET_MANY_CHUNK keys.
    fn get_many<'a>(&'a self, found: &'a Found, keys: &[Value]) -> Result<Read<'a>, Error> {
        let l = &found.0.layout;
        let name = |k: &Value| shadow_runtime::tables::key_name(k).unwrap_or_default();
        let mut ask = vec![];
        for chunk in keys.chunks(GET_MANY_CHUNK) {
            let values = chunk.iter().filter(|k| !has_nul(k)).map(|k| encode_key(l, k)).collect::<Result<Vec<_>, _>>()?;
            let cond = Expr::In { col: l.key.name.as_str().into(), kind: l.key.kind, values: values.clone() };
            ask.extend(Self::ask_rows(found, cond, vec![], Some(&values)));
        }
        let names: Vec<String> = keys.iter().map(name).collect();
        let chunks = names.len().div_ceil(GET_MANY_CHUNK);
        Ok(Read::new(ask, move |a| {
            let mut rows: HashMap<String, Value> = HashMap::new();
            for _ in 0..chunks {
                rows.extend(self.rows_of(found, a)?.into_iter().map(|(k, row)| (name(&k), row)));
            }
            Ok(Value::list(names.iter().map(|k| rows.get(k).cloned().map_or_else(Value::none, Value::some)).collect()))
        }))
    }

    /// `Table.query`: the plan checked against this code's row type, then run by the database.
    /// During a swap, code on the other version reads rows in a shape the database no longer
    /// holds: then every row is converted and the plan runs in memory, slow but right. So it does
    /// on a table that an earlier build made, until a server has prepared it.
    fn query<'a>(&'a self, found: &'a Found, d: &TableDef, plan: &Json, count: bool) -> Result<Read<'a>, Error> {
        use shadow_runtime::plan;
        let plan = plan::check(plan, &*self.defs, d)?;
        let (held, steps) = found;
        let l = &held.layout;
        if !steps.is_empty() || !crate::query::can_run(l, &plan) {
            return Ok(Read::new(Self::ask_rows(found, Expr::True, by(&l.key.name, l.key.kind), None), move |a| {
                let pairs = self.rows_of(found, a)?;
                let get = |r: &(Value, Value), col: &plan::Col| plan::cell(&r.0, &r.1, col);
                if count {
                    return Ok(Value::Int(plan::count(&plan, &pairs, &get) as i64));
                }
                Ok(Value::list(plan::run(&plan, pairs, &get).into_iter().map(|(k, v)| plan::table_row(k, v)).collect()))
            }));
        }
        let ask = vec![crate::query::select(l, &held.name, l.names(), &plan, count)?];
        if count {
            return Ok(Read::new(ask, |a| Ok(Value::Int(counted(a.next())))));
        }
        Ok(Read::new(ask, |a| Ok(Value::list(self.rows_of(found, a)?.into_iter().map(|(k, v)| plan::table_row(k, v)).collect()))))
    }

    /// A read of a table.
    pub(crate) fn read<'a>(&'a self, op: &str, args: &[Value], d: &TableDef, found: &'a Found) -> Result<Read<'a>, Error> {
        let held = &found.0;
        let l = &held.layout;
        let arg = args.get(1).unwrap_or(&Value::Unit);
        match op {
            "Table.get" => self.get(found, arg),
            "Table.getMany" => match arg {
                Value::List(ks) => self.get_many(found, &ks.to_vec()),
                _ => Err(rt_error("runtime", "Table.getMany takes a list of keys")),
            },
            "Table.keys" => {
                let ask = vec![select(&held.name, vec![l.key.name.clone()], Expr::True, by(&l.key.name, l.key.kind))];
                Ok(Read::new(ask, |a| {
                    let rows = a.next().unwrap_or_default().rows;
                    Ok(Value::list(rows.iter().map(|r| decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null))).collect()))
                }))
            }
            "Table.rows" => {
                let ask = Self::ask_rows(found, Expr::True, by(&l.key.name, l.key.kind), None);
                Ok(Read::new(ask, |a| Ok(Value::list(self.rows_of(found, a)?.into_iter().map(|(_, row)| row).collect()))))
            }
            "Table.count" => Ok(Read::new(vec![Stmt::Count { table: held.name.clone(), cond: Expr::True }], |a| Ok(Value::Int(counted(a.next()))))),
            "Table.query" | "Table.queryCount" => self.query(found, d, &plain_json(arg), op == "Table.queryCount"),
            _ => Err(rt_error("runtime", format!("unknown table operation {op}"))),
        }
    }

    /// A read on its own, asked at once with whether the database still holds the table as this
    /// engine knows it. None if that isn't so, or it doesn't know: then the read takes a
    /// transaction, and looks first.
    ///
    /// The rows come first: a migration replaces the table they are in, so from there on it
    /// waits, and what is said of the table right after them is true of them.
    pub(crate) fn read_at_once(&self, op: &str, args: &[Value]) -> Result<Option<Value>, Error> {
        let (d, _, tag) = self.def(args.first().unwrap_or(&Value::Unit))?;
        if !self.known.lock().unwrap().contains_key(&d.name) {
            // This engine has only started. A migration would keep the transaction waiting that
            // looks otherwise. If this fails, that finds out.
            let _ = self.reader().and_then(|mut c| self.held(&mut c, &d.name));
        }
        let Some((held, same)) = self.known(&d, &tag) else { return Ok(None) };
        let found = (held, vec![]);
        let Read { mut ask, take } = self.read(op, args, &d, &found)?;
        ask.push(same);
        let did = self.reader()?.try_ask(ask);
        match did {
            Ok(did) => take(&mut did.into_iter()).map(Some),
            Err(e) if matches!(e.why, Why::Slow | Why::Locked) => Err(error_of(e)),
            // The table has other columns, the connection is gone, or the database can't do this
            // at once: the long way finds out.
            Err(_) => Ok(None),
        }
    }

    /// Write a row, or with `update` off only create it. Says whether it did.
    fn upsert(&self, c: &mut Conn, found: &Found, key: &Value, v: &Value, update: bool) -> Result<bool, Error> {
        let (held, steps) = found;
        check_texts(&held.name, key, v)?;
        let key = &encode_key(&held.layout, key)?;
        if steps.is_empty() {
            return self.write(c, held, key, v, update);
        }
        c.only = false;
        // Code on another version: it changes what it changed of the row as it saw it, and what
        // the shapes on the way have no room for is kept for its own.
        let mut a = c.ask(Self::ask_rows(found, Self::by_key(held, key), vec![], Some(std::slice::from_ref(key))))?.into_iter();
        let cur = a.next().unwrap_or_default().rows.first().map(|r| decode_row(&self.types, &held.layout, r)).transpose()?;
        if cur.is_some() && !update {
            return Ok(false);
        }
        let kept = Self::kept_along(steps, &mut a);
        let layouts: Vec<&Layout> = std::iter::once(&held.layout).chain(steps.iter().map(|s| &s.layout)).collect();
        let mut saw = vec![cur];
        for (i, s) in steps.iter().enumerate() {
            let next = match &saw[i] {
                Some(v) => Some(self.over(layouts[i], s, kept[i].get(&text(Some(key))), v.clone())?.0),
                None => None,
            };
            saw.push(next);
        }
        let mut new = v.clone();
        let mut keep = vec![];
        for (i, s) in steps.iter().enumerate().rev() {
            let back = s.back.as_deref().unwrap_or_default();
            let mut next = self.along(back, new.clone())?;
            if let (Some(was), Some(seen)) = (&saw[i], &saw[i + 1]) {
                let fields = untouched(layouts[i], was, &self.along(back, seen.clone())?, &next);
                next = self.put_in(next, fields, &s.there, &s.layout, &new)?.0;
            }
            if let Some(by) = &s.left {
                keep.push((&s.shape, lost(&self.types, &s.layout, &new, &self.along(by, next.clone())?)?));
            }
            new = next;
        }
        if !self.write(c, held, key, &new, update)? {
            return Ok(false);
        }
        for (shape, fields) in keep {
            c.later(Self::keep(&held.name, key, shape, fields))?;
        }
        Ok(true)
    }

    /// The same with a row in the shape held.
    fn write(&self, c: &mut Conn, held: &Held, key: &SqlValue, v: &Value, update: bool) -> Result<bool, Error> {
        let l = &held.layout;
        let mut values = vec![key.clone()];
        values.extend(encode_row(&self.types, l, v)?);
        let conflict = if update { Conflict::Update } else { Conflict::Ignore };
        let s = Stmt::Insert { table: held.name.clone(), columns: l.names(), values, key: vec![l.key.name.clone()], conflict };
        if update {
            c.later(s)?;
            return Ok(true);
        }
        let mut ask = vec![s];
        ask.extend(c.only.then_some(Stmt::Commit));
        let new = c.ask(ask)?.first().is_some_and(|a| a.changed == 1);
        c.over = c.only;
        Ok(new)
    }

    pub(crate) fn put(&self, c: &mut Conn, found: &Found, key: &Value, row: &Value) -> Result<(), Error> {
        self.upsert(c, found, key, row, true).map(|_| ())
    }

    /// Says whether there was no row under this key, so that this one is there now.
    pub(crate) fn insert(&self, c: &mut Conn, found: &Found, key: &Value, row: &Value) -> Result<bool, Error> {
        self.upsert(c, found, key, row, false)
    }

    pub(crate) fn delete(&self, c: &mut Conn, (held, _): &Found, key: &Value) -> Result<(), Error> {
        if has_nul(key) {
            return Ok(());
        }
        let key = encode_key(&held.layout, key)?;
        let goes_on = held.referred.iter().any(|r| r.on_delete != OnDelete::Refuse);
        if goes_on {
            c.later(Stmt::HoldReferences)?;
        }
        c.later(Stmt::Delete { table: held.name.clone(), cond: Self::by_key(held, &key) })?;
        self.delete_kept(c, held, std::slice::from_ref(&key))?;
        if goes_on {
            let (name, gone) = (held.name.clone(), vec![cell(&key)]);
            follow(&mut Deletes { tables: self, c, held: HashMap::from([(name.clone(), held.clone())]) }, (name, gone))?;
            c.later(Stmt::CheckReferences)?;
        }
        Ok(())
    }

    /// Delete what is kept of rows that are deleted: they don't come back with a rollback.
    fn delete_kept(&self, c: &mut Conn, held: &Held, keys: &[SqlValue]) -> Result<(), Error> {
        if held.left.is_empty() {
            return Ok(());
        }
        let keys = Expr::In { col: "key".into(), kind: Kind::Text, values: keys.iter().map(|k| txt(&text(Some(k)))).collect() };
        c.later(Stmt::Delete { table: "_shadow_kept".into(), cond: Expr::And(vec![eq("name", Kind::Text, txt(&held.name)), keys]) })
    }

    /// Leave this under a key: `Some` row, or `None`. (Unit: what is there.)
    pub(crate) fn leave(&self, c: &mut Conn, found: &Found, key: &Value, then: &Value) -> Result<(), Error> {
        let Value::Ctor(n) = then else { return Ok(()) };
        match n.a.first() {
            Some(row) => self.put(c, found, key, row),
            None => self.delete(c, found, key),
        }
    }

    /// Jobs that transactions queued and that went in with their writes, at most `n`: each
    /// an id and a `JobEntry` as JSON. The runner queues each, then `forget_job`s it.
    pub fn queued_jobs(&self, n: usize) -> Result<Vec<(String, String)>, Error> {
        let mut c = self.reader()?;
        let s = Stmt::Select {
            table: "_shadow_jobs".into(),
            columns: strs(&["id", "job"]),
            cond: Expr::True,
            order: by("id", Kind::Text),
            limit: Some(n as i64),
            offset: 0,
        };
        Ok(rows(&mut c, s)?.iter().map(|r| (text(r.get("id")), text(r.get("job")))).collect())
    }

    pub fn forget_job(&self, id: &str) -> Result<(), Error> {
        run(&mut self.conn()?, Stmt::Delete { table: "_shadow_jobs".into(), cond: eq("id", Kind::Text, txt(id)) })?;
        Ok(())
    }

    /// Every row of every table, and what is kept of them, as JSON text (for gc to find the files
    /// they mention).
    pub fn texts(&self) -> Result<Vec<String>, Error> {
        let mut c = self.conn()?;
        let names: Vec<String> =
            rows(&mut c, select("_shadow_tables", strs(&["name"]), Expr::True, by("name", Kind::Text)))?.iter().map(|r| text(r.get("name"))).collect();
        let mut out = vec![];
        for name in names {
            let Some(held) = self.held(&mut c, &name)? else { continue };
            for r in rows(&mut c, select(&name, held.layout.names(), Expr::True, vec![]))? {
                out.push(stringify(&row_json(&r)));
            }
        }
        out.extend(rows(&mut c, select("_shadow_kept", strs(&["fields"]), Expr::True, vec![]))?.iter().map(|r| text(r.get("fields"))));
        Ok(out)
    }

    /// The migration log, newest first.
    pub fn history(&self, limit: usize) -> Result<Vec<Migrated>, Error> {
        let mut c = self.reader()?;
        let s = Stmt::Select {
            table: "_shadow_migrations".into(),
            columns: strs(&["at", "name", "src", "dst", "action", "rows", "version"]),
            cond: Expr::True,
            order: vec![sorted("at", Kind::Text, true)],
            limit: Some(limit.max(1) as i64),
            offset: 0,
        };
        Ok(rows(&mut c, s)?
            .iter()
            .map(|r| Migrated {
                at: text(r.get("at")),
                table: text(r.get("name")),
                from: match r.get("src") {
                    None | Some(SqlValue::Null) => None,
                    s => Some(text(s)),
                },
                to: text(r.get("dst")),
                action: text(r.get("action")),
                rows: int(r.get("rows")),
                version: text(r.get("version")),
            })
            .collect())
    }
}

/// References by the table that they lead to.
type References = HashMap<String, Vec<Reference>>;

/// A key as the runtime compares it.
fn cell(key: &SqlValue) -> Cell {
    if let SqlValue::Int(n) = key { Cell::Int(*n) } else { Cell::Text(text(Some(key))) }
}

/// A delete that goes on to the rows that refer to the deleted one.
struct Deletes<'a> {
    tables: &'a SqlTables,
    c: &'a mut Conn,
    /// The tables that it has come to.
    held: HashMap<String, Arc<Held>>,
}

impl Deletes<'_> {
    fn held(&mut self, table: &str) -> Result<Arc<Held>, Error> {
        if let Some(held) = self.held.get(table) {
            return Ok(held.clone());
        }
        let held = self.tables.held_by_name(self.c, table)?;
        self.held.insert(table.into(), held.clone());
        Ok(held)
    }

    /// The keys of the rows with one of these in the column of a reference, at most so many.
    fn those(&mut self, by: &Reference, keys: &[Cell], most: Option<i64>) -> Result<Vec<SqlValue>, Error> {
        let held = self.held(&by.table)?;
        let key = held.layout.key.name.clone();
        let (table, columns, cond) = (by.table.clone(), vec![key.clone()], one_of(&by.column, keys));
        let found = rows(self.c, Stmt::Select { table, columns, cond, order: vec![], limit: most, offset: 0 })?;
        Ok(found.into_iter().filter_map(|mut r| r.swap_remove(&key)).collect())
    }
}

impl Referring for Deletes<'_> {
    type Reference = Reference;
    fn to(&mut self, table: &str) -> Result<Vec<(OnDelete, Reference)>, Error> {
        Ok(self.held(table)?.referred.iter().map(|r| (r.on_delete, r.clone())).collect())
    }
    fn delete(&mut self, by: &Reference, keys: &[Cell]) -> Result<Gone, Error> {
        let held = self.held(&by.table)?;
        let mut gone = vec![];
        for keys in keys.chunks(GET_MANY_CHUNK) {
            if held.referred.is_empty() && held.left.is_empty() {
                // Nobody has to know which rows these are.
                self.c.later(Stmt::Delete { table: by.table.clone(), cond: one_of(&by.column, keys) })?;
                continue;
            }
            let those = self.those(by, keys, None)?;
            for keys in those.chunks(GET_MANY_CHUNK) {
                let cells: Vec<Cell> = keys.iter().map(cell).collect();
                self.c.later(Stmt::Delete { table: by.table.clone(), cond: one_of(&held.layout.key.name, &cells) })?;
                self.tables.delete_kept(self.c, &held, keys)?;
                gone.extend(cells);
            }
        }
        Ok((by.table.clone(), gone))
    }
    fn clear(&mut self, by: &Reference, keys: &[Cell]) -> Result<(), Error> {
        let clear = |keys| Stmt::Clear { table: by.table.clone(), column: by.column.clone(), cond: one_of(&by.column, keys) };
        keys.chunks(GET_MANY_CHUNK).try_for_each(|keys| self.c.later(clear(keys)))
    }
    fn check(&mut self, by: &Reference, keys: &[Cell]) -> Result<(), Error> {
        for keys in keys.chunks(GET_MANY_CHUNK) {
            if !self.those(by, keys, Some(1))?.is_empty() {
                return Err(in_use(&by.table, vec![by.column.clone()]));
            }
        }
        Ok(())
    }
}

/// A row as plain JSON: bytes as null.
fn row_json(r: &SqlRow) -> Json {
    let mut m = Map::new();
    for (k, v) in r {
        m.insert(
            k.clone(),
            match v {
                SqlValue::Null | SqlValue::Bytes(_) => Json::Null,
                SqlValue::Int(n) => Json::from(*n),
                SqlValue::Real(f) => serde_json::Number::from_f64(*f).map(Json::Number).unwrap_or(Json::Null),
                SqlValue::Text(s) => Json::String(s.clone()),
                SqlValue::Bool(b) => Json::Bool(*b),
            },
        );
    }
    Json::Object(m)
}

/// The engine as an effect handler for Table.* alone (tests, and tools that only touch tables).
impl EffectHandler for SqlTables {
    fn jobs_with_tables(&self) -> bool {
        true
    }
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        Ok(Box::new(Tx::begin(self, true, false, tries, row)?))
    }
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op.starts_with("Table.") {
            return SqlTables::perform(self, op, args);
        }
        Err(rt_error("runtime", format!("no handler for {op}")))
    }
}
