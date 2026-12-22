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
//! What the database holds besides your tables:
//!   _shadow_meta        the environment this database belongs to
//!   _shadow_jobs        jobs queued by transactions that went in, until the runner queues them
//!   _shadow_tables      each table's current shape, key type, row type and columns
//!   _shadow_edges       every migration a version declared, so an older version
//!                       rolled back to can use a newer one's `down`
//!   _shadow_kept        fields a migration dropped, by table, key and shape, for the way back
//!   _shadow_versions    the row shapes each version uses that the environment can go to
//!   _shadow_migrations  a log of what migrated, when, and how many rows
//! After each change it also writes data/<env>/sql/state to the store, so promote
//! and rollback can check paths against what the database holds without opening it.
//!
//! Connections. The database hands them out: SQLite has one, lent to one caller at a
//! time; a database server has a pool. Waiting for one suspends the request's coroutine,
//! not its thread. Every table operation runs in a transaction taking the shared lock,
//! and a migration takes it alone, so no request touches a table while it is rewritten.
//! A migration holds its connection across pure evaluation, which may load definitions.

use crate::columns::{Column, Layout, TypeEnv, decode_key, decode_row, encode_key, encode_row, layout_of};
use crate::driver::{Answer, Cmp as CmpOp, ColumnSpec, Conflict, Database, Expr, Kind, Lock, Order, SqlDriver, SqlRow, SqlValue, Stmt};
use crate::kept::{Fields, Left, either, lost, set_part, unchanged, untouched};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};
use shadow_core::ast::{Def, ExprKind, TableDef, Type};
use shadow_core::short_hash;
use shadow_lang::core::{direct_deps, walk_expr};
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, rt_error, rt_error_with};
use shadow_runtime::tablecheck::{Moved, sql_state_key};
use shadow_runtime::tables::{Edge, IDENTITY, def_edges, find_path, row_tag, table_edges};
use shadow_runtime::value::{Value, plain_json, stringify, to_json, value_equals};
use shadow_store::ObjectStore;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

type Conn = Box<dyn SqlDriver>;
/// A table as held, and the steps from its shape to the one the code uses (none: it is the same).
type Found = (Arc<Held>, Vec<Step>);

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
}

/// One step along a table's shapes, as a row takes it.
struct Step {
    shape: String,
    row_type: Type,
    layout: Layout,
    /// The migrations to this shape from the one before it, and back (None: there is no way back).
    there: Vec<String>,
    back: Option<Vec<String>>,
    /// If the table left this shape: the migrations that what it kept is compared by.
    left: Option<Vec<String>>,
}

/// The functions a path of migrations calls: rows pass along an identity edge unchanged.
fn calls(path: &[Edge]) -> Vec<String> {
    path.iter().filter(|e| e.fn_ != IDENTITY).map(|e| e.fn_.clone()).collect()
}

/// What prepare() did to one table.
#[derive(Clone, Debug, PartialEq)]
pub struct PrepareStep {
    pub table: String,
    /// created, kept, migrated or recreated.
    pub action: &'static str,
    pub from: Option<String>,
    pub to: String,
    pub rows: Option<usize>,
    /// Rows with fields this shape has no room for, kept beside the table for the way back.
    pub kept: usize,
    /// Rows given back fields that were kept when the table left this shape.
    pub restored: usize,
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
/// Rows read at a time when a table is rewritten.
const PAGE: usize = 500;

/// Rows are written that way too, or fewer at a time once they come to this many bytes.
const WRITE_BYTES: usize = 1 << 20;

/// Keys one `Table.getMany` statement asks for (SQLite allows 32,766 parameters, Postgres 65,535).
const GET_MANY_CHUNK: usize = 500;

fn db_err(e: String) -> Error {
    rt_error("runtime", e)
}

fn migration_err(msg: String, detail: &[(&str, &str)]) -> Error {
    rt_error_with("migration", msg, detail)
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

fn key_t(t: &Type) -> &'static str {
    if matches!(t, Type::Int) { "Int" } else { "Text" }
}

fn key_type(l: &Layout) -> Type {
    if l.key.kind == Kind::Int { Type::Int } else { Type::Text }
}

struct NoEffects;
impl EffectHandler for NoEffects {
    fn perform(&self, op: &str, _args: &[Value]) -> Result<Value, Error> {
        Err(rt_error("runtime", format!("migrations cannot use effects (called {op})")))
    }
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

/// Tables reachable from these entry points, by name, each with every definition found.
pub fn tables_in<'a>(defs: &dyn Defs, entries: impl IntoIterator<Item = &'a String>) -> Result<BTreeMap<String, Vec<(String, TableDef)>>, Error> {
    let mut out: BTreeMap<String, Vec<(String, TableDef)>> = BTreeMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut todo: Vec<String> = entries.into_iter().cloned().collect();
    while let Some(h) = todo.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let d = defs.get(&h)?;
        match &*d {
            Def::Type(_) => continue,
            Def::Table(t) => {
                let list = out.entry(t.name.clone()).or_default();
                if !list.iter().any(|(x, _)| *x == h) {
                    list.push((h.clone(), t.clone()));
                }
            }
            _ => {}
        }
        todo.extend(direct_deps(&d).0);
        // Members of the same component, referred to by index.
        if let Some(i) = h.rfind('.')
            && let Def::Fn(t) | Def::Test(t) = &*d
        {
            let comp = &h[..i];
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::CRef { i, .. } = &e.k {
                    todo.push(format!("{comp}.{i}"));
                }
            });
        }
    }
    Ok(out)
}

pub struct SqlTables {
    db: Box<dyn Database>,
    where_: String,
    defs: Arc<dyn Defs>,
    env: String,
    store: Option<Arc<dyn ObjectStore>>,
    types: TypeEnv,
    /// Parsed rows of _shadow_tables, by the stored row's text.
    parsed: Mutex<HashMap<String, Arc<Held>>>,
    /// The entries last prepared.
    prepared: Mutex<Option<String>>,
    /// The version whose tables this engine migrated last, and what that did.
    moved: Mutex<(Option<String>, Vec<Moved>)>,
}

fn txt(s: &str) -> SqlValue {
    SqlValue::Text(s.into())
}

fn spec(name: &str, kind: Kind, nullable: bool) -> ColumnSpec {
    ColumnSpec { name: name.into(), kind, nullable }
}

fn eq(col: &str, kind: Kind, value: SqlValue) -> Expr {
    Expr::Cmp { col: col.into(), kind, op: CmpOp::Eq, value }
}

fn strs(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}

fn select(table: &str, columns: Vec<String>, cond: Expr, order: Vec<Order>) -> Stmt {
    Stmt::Select { table: table.into(), columns, cond, order, limit: None, offset: 0, lock: false }
}

/// Insert these rows in as few statements as their size allows.
fn insert_many(c: &mut Conn, table: &str, columns: &[ColumnSpec], rows: Vec<Vec<SqlValue>>) -> Result<(), Error> {
    let size = |v: &SqlValue| match v {
        SqlValue::Text(t) => t.len(),
        SqlValue::Bytes(b) => b.len() * 2,
        _ => 8,
    };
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

fn by(col: &str, kind: Kind) -> Vec<Order> {
    vec![Order { col: col.into(), kind, desc: false, nullable: false }]
}

fn run(c: &mut Conn, s: Stmt) -> Result<Answer, Error> {
    c.run(&s).map_err(db_err)
}

fn rows(c: &mut Conn, s: Stmt) -> Result<Vec<SqlRow>, Error> {
    Ok(run(c, s)?.rows)
}

/// The engine's own tables.
fn own_tables() -> Vec<Stmt> {
    let t = |name: &str, cols: Vec<ColumnSpec>, key: &[&str]| Stmt::Create { table: name.into(), columns: cols, key: strs(key), if_missing: true };
    let text = |n: &str| spec(n, Kind::Text, false);
    vec![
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
            parsed: Mutex::new(HashMap::new()),
            prepared: Mutex::new(None),
            moved: Mutex::new((None, vec![])),
        };
        let mut c = t.conn()?;
        t.write(&mut c, Lock::Migration, |c| {
            for s in own_tables() {
                run(c, s)?;
            }
            let got = rows(c, select("_shadow_meta", strs(&["v"]), eq("k", Kind::Text, txt("env")), vec![]))?;
            match got.first() {
                None => {
                    run(
                        c,
                        Stmt::Insert {
                            table: "_shadow_meta".into(),
                            columns: strs(&["k", "v"]),
                            values: vec![txt("env"), txt(env)],
                            key: strs(&["k"]),
                            conflict: Conflict::Fail,
                        },
                    )?;
                }
                Some(r) if text(r.get("v")) != env => {
                    return Err(rt_error(
                        "config",
                        format!("{} holds the tables of environment {}, not {env}; give each environment its own database", t.where_, text(r.get("v"))),
                    ));
                }
                Some(_) => {}
            }
            Ok(())
        })?;
        drop(c);
        Ok(t)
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

    /// A connection of this caller's own until it lets go: the only one for SQLite, one from
    /// the pool for a database server. A migration holds it across evaluation.
    fn conn(&self) -> Result<Conn, Error> {
        self.db.connect().map_err(db_err)
    }

    /// Run `f` in a transaction taking `lock`: Shared for a request, Migration for a change of tables.
    fn write<T>(&self, c: &mut Conn, lock: Lock, f: impl FnOnce(&mut Conn) -> Result<T, Error>) -> Result<T, Error> {
        run(c, Stmt::Begin { lock })?;
        match f(c) {
            Ok(r) => {
                run(c, Stmt::Commit)?;
                Ok(r)
            }
            Err(e) => {
                // The transaction may already be gone.
                let _ = c.run(&Stmt::Rollback);
                Err(e)
            }
        }
    }

    fn held(&self, c: &mut Conn, name: &str) -> Result<Option<Arc<Held>>, Error> {
        let rows = rows(c, select("_shadow_tables", strs(&["name", "shape", "def", "row_type", "layout"]), eq("name", Kind::Text, txt(name)), vec![]))?;
        let Some(r) = rows.first() else { return Ok(None) };
        let (shape, layout, def) = (text(r.get("shape")), text(r.get("layout")), text(r.get("def")));
        let id = format!("{shape}\u{0}{layout}\u{0}{def}");
        if let Some(h) = self.parsed.lock().unwrap().get(&id) {
            return Ok(Some(h.clone()));
        }
        let bad = |what: &str, e: serde_json::Error| db_err(format!("{}: table {name} has an unreadable {what} in _shadow_tables ({e})", self.where_));
        let row_type: Type = serde_json::from_str(&text(r.get("row_type"))).map_err(|e| bad("row type", e))?;
        let StoredLayout { layout, left, nth } = serde_json::from_str(&layout).map_err(|e| bad("layout", e))?;
        self.types.load(&row_type)?;
        let h = Arc::new(Held { name: name.into(), shape, def, row_type, layout, left, nth });
        self.parsed.lock().unwrap().insert(id, h.clone());
        Ok(Some(h))
    }

    fn stored_edges(&self, c: &mut Conn, name: &str) -> Result<Vec<Edge>, Error> {
        let rows = rows(c, select("_shadow_edges", strs(&["src", "dst", "fn"]), eq("name", Kind::Text, txt(name)), vec![]))?;
        Ok(rows.iter().map(|r| Edge { from: text(r.get("src")), to: text(r.get("dst")), fn_: text(r.get("fn")) }).collect())
    }

    fn record_edges(&self, c: &mut Conn, d: &TableDef) -> Result<(), Error> {
        for e in def_edges(d).into_iter().filter(|e| e.fn_ != IDENTITY) {
            run(
                c,
                Stmt::Insert {
                    table: "_shadow_edges".into(),
                    columns: strs(&["name", "src", "dst", "fn"]),
                    values: vec![txt(&d.name), txt(&e.from), txt(&e.to), txt(&e.fn_)],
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
        self.set_held(c, &Held { name: d.name.clone(), shape: row_tag(&d.row), def: h.into(), row_type: d.row.clone(), layout, left: vec![], nth: 0 })?;
        self.record_edges(c, d)?;
        self.log(c, &d.name, None, &row_tag(&d.row), "created", 0, version)?;
        self.held(c, &d.name)?.ok_or_else(|| db_err(format!("table {} was created but is not recorded", d.name)))
    }

    fn set_held(&self, c: &mut Conn, t: &Held) -> Result<(), Error> {
        let row_type = stringify(&serde_json::to_value(&t.row_type).unwrap_or_default());
        let layout = stringify(&serde_json::to_value(StoredLayout { layout: t.layout.clone(), left: t.left.clone(), nth: t.nth }).unwrap_or_default());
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

    fn pure(&self, f: &str, v: Value) -> Result<Value, Error> {
        let rt = Runtime::new(self.defs.clone(), RuntimeOptions { handler: Arc::new(NoEffects), granted: Some(HashSet::new()), fuel: Some(1_000_000) });
        rt.call(f, vec![v])
    }

    fn along(&self, calls: &[String], mut v: Value) -> Result<Value, Error> {
        for f in calls {
            v = self.pure(f, v)?;
        }
        Ok(v)
    }

    fn count(&self, c: &mut Conn, table: &str, cond: Expr) -> Result<i64, Error> {
        let n = rows(c, Stmt::Count { table: table.into(), cond })?;
        Ok(int(n.first().and_then(|r| r.get("n"))))
    }

    // ---------- migrate on swap ----------

    /// Bring every table the version with these entry points uses to its row shape,
    /// in one transaction. Call before serving the version; cheap when nothing changed.
    /// `window` names the other versions the environment can go back or forward to: what
    /// tables keep for the way there stays, and the rest goes.
    pub fn prepare(&self, entries: &IndexMap<String, String>, version: &str, window: &[String]) -> Result<Vec<PrepareStep>, Error> {
        let id = serde_json::to_string(entries).unwrap_or_default();
        if self.prepared.lock().unwrap().as_deref() == Some(id.as_str()) {
            return Ok(vec![]);
        }
        let found = tables_in(self.defs.as_ref(), entries.values())?;
        let mut c = self.conn()?;
        let steps = self.write(&mut c, Lock::Migration, |c| {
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
            Ok(out)
        });
        drop(c);
        let steps = steps?;
        *self.prepared.lock().unwrap() = Some(id);
        if steps.iter().any(|s| s.action != "kept") {
            let moved = steps.iter().filter(|s| s.action == "migrated").map(PrepareStep::moved).collect();
            *self.moved.lock().unwrap() = (Some(version.to_string()), moved);
            self.publish();
        }
        Ok(steps)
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
        };
        let Some(cur) = self.held(c, &d.name)? else {
            self.create(c, d, h, version)?;
            return Ok(vec![did("created", None, None)]);
        };
        let layout = self.layout(d)?;
        if cur.layout.key.kind != layout.key.kind {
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
        if cur.shape == tag {
            if cur.def != h {
                // same shape, new declaration (another migration added)
                self.set_held(c, &Held { def: h.into(), ..(*cur).clone() })?;
            }
            return Ok(vec![did("kept", None, None)]);
        }
        let own = table_edges(self.defs.as_ref(), d);
        let mut edges = own.clone();
        edges.extend(self.stored_edges(c, &d.name)?);
        let Some(way) = self.way(&cur, &edges, d, &tag)? else {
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
            run(c, Stmt::Drop { table: d.name.clone(), if_exists: false })?;
            run(c, Self::create_stmt(&d.name, &layout))?;
            for l in &cur.left {
                self.forget_kept(c, &d.name, &l.shape)?;
            }
            self.set_held(c, &Held { name: d.name.clone(), shape: tag.clone(), def: h.into(), row_type: d.row.clone(), layout, left: vec![], nth: 0 })?;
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
        Ok(Some(Step { shape: to.into(), row_type: row_type.clone(), layout, there, back, left: left.map(|l| l.back.clone()) }))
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
    fn put_in(&self, row: Value, fields: Fields, back: &[String], l: &Layout, from: &Value) -> Result<(Value, bool), Error> {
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

    /// Bring a table one step on: every row goes into a fresh table beside it, which takes its
    /// place. What the new shape can't give back of a row is kept. `newer` says which of the two
    /// shapes came first, if the table never had this one.
    fn rewrite(&self, c: &mut Conn, at: &Held, to: Step, newer: bool) -> Result<(Held, PrepareStep), Error> {
        let name = &at.name;
        let tmp = format!("{name}__shadow_new");
        run(c, Stmt::Drop { table: tmp.clone(), if_exists: true })?;
        run(c, Self::create_stmt(&tmp, &to.layout))?;
        // Nothing is kept for the shape it leaves, unless a build that didn't know of this left some.
        self.forget_kept(c, name, &at.shape)?;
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
                Some(k) => Expr::Cmp { col: kq.clone(), kind: kk, op: CmpOp::Gt, value: k.clone() },
            };
            let page = rows(
                c,
                Stmt::Select { table: name.clone(), columns: at.layout.names(), cond, order: by(&kq, kk), limit: Some(PAGE as i64), offset: 0, lock: false },
            )?;
            let keys: Vec<SqlValue> = page.iter().map(|r| r.get(&kq).cloned().unwrap_or(SqlValue::Null)).collect();
            let had = if to.left.is_some() { self.kept(c, name, &to.shape, Some(&keys))? } else { HashMap::new() };
            let (mut moving, mut keeping) = (vec![], vec![]);
            for (row, key) in page.iter().zip(&keys) {
                let k = decode_key(&at.layout, key);
                let moved = decode_row(&self.types, &at.layout, row).and_then(|v| {
                    let (next, given) = self.over(&at.layout, &to, had.get(&text(Some(key))), v.clone())?;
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
                    migration_err(format!("table {name}: migrating the row with key {ks} failed: {}", e.message()), &[("table", name), ("key", &kt)])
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
        run(c, Stmt::Drop { table: name.clone(), if_exists: false })?;
        run(c, Stmt::Rename { from: tmp, to: name.clone() })?;
        self.forget_kept(c, name, &to.shape)?;
        let step =
            PrepareStep { table: name.clone(), action: "migrated", from: Some(at.shape.clone()), to: to.shape.clone(), rows: Some(done), kept, restored };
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
            Some(back) => left.push(Left { shape: at.shape.clone(), row_type: at.row_type.clone(), toward: to.shape.clone(), back: back.clone(), nth: was }),
            None => {}
        }
        let mut next = Held { name: name.clone(), shape: to.shape, def: at.def.clone(), row_type: to.row_type, layout: to.layout, left, nth };
        // With no way back, the shapes behind the one it leaves are out of reach too.
        let (stay, gone): (Vec<Left>, Vec<Left>) = next.left.iter().cloned().partition(|l| next.trail(&l.shape).is_some());
        for l in &gone {
            self.forget_kept(c, name, &l.shape)?;
        }
        next.left = stay;
        Ok((next, step))
    }

    // ---------- what is kept for the way back ----------

    /// What is kept for a shape the table left, by key: of these rows, or of all.
    fn kept(&self, c: &mut Conn, table: &str, shape: &str, keys: Option<&[SqlValue]>) -> Result<HashMap<String, String>, Error> {
        let of = |keys: Option<&[SqlValue]>| {
            let mut all = vec![eq("name", Kind::Text, txt(table)), eq("shape", Kind::Text, txt(shape))];
            all.extend(keys.map(|ks| Expr::In { col: "key".into(), kind: Kind::Text, values: ks.iter().map(|k| txt(&text(Some(k)))).collect() }));
            Expr::And(all)
        };
        let conds = match keys {
            None => vec![of(None)],
            Some(ks) => ks.chunks(GET_MANY_CHUNK).map(|ks| of(Some(ks))).collect(),
        };
        let mut out = HashMap::new();
        for cond in conds {
            for r in rows(c, select("_shadow_kept", strs(&["key", "fields"]), cond, vec![]))? {
                out.insert(text(r.get("key")), text(r.get("fields")));
            }
        }
        Ok(out)
    }

    /// Keep these fields of a row for a shape the table left, or nothing (None).
    fn keep(&self, c: &mut Conn, table: &str, key: &SqlValue, shape: &str, fields: Option<String>) -> Result<(), Error> {
        let key = txt(&text(Some(key)));
        let s = match fields {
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
        };
        run(c, s)?;
        Ok(())
    }

    fn forget_kept(&self, c: &mut Conn, table: &str, shape: &str) -> Result<(), Error> {
        let cond = Expr::And(vec![eq("name", Kind::Text, txt(table)), eq("shape", Kind::Text, txt(shape))]);
        run(c, Stmt::Delete { table: "_shadow_kept".into(), cond })?;
        Ok(())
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
    fn forget_versions(&self, c: &mut Conn, found: &BTreeMap<String, Vec<(String, TableDef)>>, version: &str, window: &[String]) -> Result<(), Error> {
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

    /// What the database holds, as the store learns it (data/<env>/sql/state).
    pub fn state(&self) -> Result<Json, Error> {
        let mut c = self.conn()?;
        let mut tables = Map::new();
        for r in rows(&mut c, select("_shadow_tables", strs(&["name", "shape", "def", "key_kind"]), Expr::True, by("name", Kind::Text)))? {
            let key = if text(r.get("key_kind")) == "Int" { "Int" } else { "Text" };
            tables.insert(text(r.get("name")), json!({ "shape": text(r.get("shape")), "key": key, "def": text(r.get("def")) }));
        }
        let mut edges = Map::new();
        let order = ["name", "src", "dst"].iter().map(|c| Order { col: c.to_string(), kind: Kind::Text, desc: false, nullable: false }).collect();
        for r in rows(&mut c, select("_shadow_edges", strs(&["name", "src", "dst", "fn"]), Expr::True, order))? {
            let list = edges.entry(text(r.get("name"))).or_insert_with(|| Json::Array(vec![]));
            if let Json::Array(xs) = list {
                xs.push(json!({ "from": text(r.get("src")), "to": text(r.get("dst")), "fn": text(r.get("fn")) }));
            }
        }
        let mut out = json!({ "engine": self.engine(), "tables": tables, "edges": edges, "at": iso_now() });
        if let (Some(version), moved) = &*self.moved.lock().unwrap() {
            out["version"] = json!(version);
            out["moved"] = json!(moved);
        }
        Ok(out)
    }

    /// Tell the store what the database holds, for promote's and rollback's checks.
    fn publish(&self) {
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

    fn def(&self, t: &Value) -> Result<(TableDef, String, String), Error> {
        let Value::Fn(f) = t else { return Err(rt_error("runtime", "expected a table")) };
        let d = self.defs.get(&f.h)?;
        let Def::Table(td) = &*d else { return Err(rt_error("runtime", format!("{} is not a table", short_hash(&f.h)))) };
        Ok((td.clone(), f.h.clone(), row_tag(&td.row)))
    }

    /// Make sure the table exists: one nobody prepared yet is created, in a migration
    /// transaction of its own (and `created` set, so the caller tells the store once it lets go
    /// of the connection).
    fn ensure(&self, c: &mut Conn, d: &TableDef, h: &str, created: &mut bool) -> Result<(), Error> {
        if self.held(c, &d.name)?.is_some() {
            return Ok(());
        }
        self.check(d)?;
        self.write(c, Lock::Migration, |c| {
            // Another connection may have made it while this one waited for the lock.
            if self.held(c, &d.name)?.is_none() {
                self.create(c, d, h, "")?;
                *created = true;
            }
            Ok(())
        })
    }

    /// The table as stored, and the steps between its shape and the one this code uses
    /// (none when they match). Read inside the request's transaction, so a migration
    /// can't change it underneath.
    fn table(&self, c: &mut Conn, d: &TableDef, tag: &str) -> Result<Found, Error> {
        let held = self.held(c, &d.name)?.ok_or_else(|| db_err(format!("table {} is gone", d.name)))?;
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

    /// What is kept at each step, of these rows or of all, for code on another version ([`Self::seen`]).
    fn kept_along(&self, c: &mut Conn, held: &Held, steps: &[Step], keys: Option<&[SqlValue]>) -> Result<Vec<HashMap<String, String>>, Error> {
        steps.iter().map(|s| if s.left.is_some() { self.kept(c, &held.name, &s.shape, keys) } else { Ok(HashMap::new()) }).collect()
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

    /// The row stored under a key, in the shape held.
    fn stored(&self, c: &mut Conn, held: &Held, key: &SqlValue, lock: bool) -> Result<Option<Value>, Error> {
        let l = &held.layout;
        let rows =
            rows(c, Stmt::Select { table: held.name.clone(), columns: l.names(), cond: Self::by_key(held, key), order: vec![], limit: None, offset: 0, lock })?;
        rows.first().map(|r| decode_row(&self.types, l, r)).transpose()
    }

    fn read_row(&self, c: &mut Conn, held: &Held, steps: &[Step], key: &SqlValue, lock: bool) -> Result<Value, Error> {
        let Some(v) = self.stored(c, held, key, lock)? else { return Ok(Value::none()) };
        let kept = self.kept_along(c, held, steps, Some(std::slice::from_ref(key)))?;
        Ok(Value::some(self.seen(held, steps, &kept, key, v)?))
    }

    /// `Table.getMany`: the rows of these keys, in the keys' order (None where there is none), read
    /// with one `SELECT ... WHERE key IN (...)` per GET_MANY_CHUNK keys.
    fn read_many(&self, c: &mut Conn, held: &Held, steps: &[Step], keys: &[Value]) -> Result<Value, Error> {
        let l = &held.layout;
        let mut found: HashMap<String, Value> = HashMap::new();
        let name = |k: &Value| shadow_runtime::tables::key_name(k).unwrap_or_default();
        for chunk in keys.chunks(GET_MANY_CHUNK) {
            let values = chunk.iter().map(|k| encode_key(l, k)).collect::<Result<Vec<_>, _>>()?;
            let kept = self.kept_along(c, held, steps, Some(&values))?;
            let cond = Expr::In { col: l.key.name.clone(), kind: l.key.kind, values };
            for r in rows(c, select(&held.name, l.names(), cond, vec![]))? {
                let key = r.get(&l.key.name).unwrap_or(&SqlValue::Null);
                found.insert(name(&decode_key(l, key)), self.seen(held, steps, &kept, key, decode_row(&self.types, l, &r)?)?);
            }
        }
        Ok(Value::list(keys.iter().map(|k| found.get(&name(k)).cloned().map_or_else(Value::none, Value::some)).collect()))
    }

    /// Write a row, or with `update` off only create it. Says whether it did.
    fn upsert(&self, c: &mut Conn, held: &Held, steps: &[Step], key: &SqlValue, v: &Value, update: bool) -> Result<bool, Error> {
        if steps.is_empty() {
            return self.put(c, held, key, v, update);
        }
        // Code on another version: it changes what it changed of the row as it saw it, and what
        // the shapes on the way have no room for is kept for its own.
        let cur = self.stored(c, held, key, true)?;
        if cur.is_some() && !update {
            return Ok(false);
        }
        let kept = self.kept_along(c, held, steps, Some(std::slice::from_ref(key)))?;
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
        if !self.put(c, held, key, &new, update)? {
            return Ok(false);
        }
        for (shape, fields) in keep {
            self.keep(c, &held.name, key, shape, fields)?;
        }
        Ok(true)
    }

    /// Write a row in the shape held.
    fn put(&self, c: &mut Conn, held: &Held, key: &SqlValue, v: &Value, update: bool) -> Result<bool, Error> {
        let l = &held.layout;
        let mut values = vec![key.clone()];
        values.extend(encode_row(&self.types, l, v)?);
        let conflict = if update { Conflict::Update } else { Conflict::Ignore };
        Ok(run(c, Stmt::Insert { table: held.name.clone(), columns: l.names(), values, key: vec![l.key.name.clone()], conflict })?.changed == 1)
    }

    fn delete(&self, c: &mut Conn, held: &Held, key: &SqlValue) -> Result<(), Error> {
        run(c, Stmt::Delete { table: held.name.clone(), cond: Self::by_key(held, key) })?;
        if !held.left.is_empty() {
            // And what is kept of it: a row deleted here doesn't come back with a rollback.
            let cond = Expr::And(vec![eq("name", Kind::Text, txt(&held.name)), eq("key", Kind::Text, txt(&text(Some(key))))]);
            run(c, Stmt::Delete { table: "_shadow_kept".into(), cond })?;
        }
        Ok(())
    }

    /// Every row as this code knows it, with its key, in key order.
    fn every(&self, c: &mut Conn, held: &Held, steps: &[Step]) -> Result<Vec<(Value, Value)>, Error> {
        let l = &held.layout;
        let rows = rows(c, select(&held.name, l.names(), Expr::True, by(&l.key.name, l.key.kind)))?;
        let kept = self.kept_along(c, held, steps, None)?;
        rows.iter()
            .map(|r| {
                let key = r.get(&l.key.name).unwrap_or(&SqlValue::Null);
                Ok((decode_key(l, key), self.seen(held, steps, &kept, key, decode_row(&self.types, l, r)?)?))
            })
            .collect()
    }

    fn keys(&self, c: &mut Conn, held: &Held) -> Result<Vec<Value>, Error> {
        let l = &held.layout;
        let rows = rows(c, select(&held.name, vec![l.key.name.clone()], Expr::True, by(&l.key.name, l.key.kind)))?;
        Ok(rows.iter().map(|r| decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null))).collect())
    }

    /// Db.write: every change of the batch in one transaction. A change whose row is not what
    /// it expects rolls the whole batch back, and the answer is false.
    fn write_all(&self, changes: &Value) -> Result<Value, Error> {
        const CONFLICT: &str = "db-write-conflict";
        let changes = changes.as_list().unwrap_or_default();
        let part = |c: &Value, i: usize| c.as_list().and_then(|l| l.get(i)).cloned().unwrap_or_default();
        let mut created = false;
        let mut c = self.conn()?;
        // Every table the batch touches, made before its transaction starts: creating one
        // takes a transaction of its own.
        let mut defs: Vec<Option<(TableDef, String, String)>> = Vec::with_capacity(changes.len());
        for ch in changes {
            let t = part(ch, 0);
            if shadow_runtime::eval::is_jobs_table(&t) {
                defs.push(None);
                continue;
            }
            match self.def(&t).and_then(|(d, h, tag)| self.ensure(&mut c, &d, &h, &mut created).map(|_| (d, h, tag))) {
                Ok(x) => defs.push(Some(x)),
                Err(e) => {
                    drop(c);
                    if created {
                        self.publish();
                    }
                    return Err(e);
                }
            }
        }
        let r = self.write(&mut c, Lock::Shared, |c| {
            for (ch, d) in changes.iter().zip(&defs) {
                let (k, expect, then) = (part(ch, 1), part(ch, 2), part(ch, 3));
                // A job the transaction queued: it goes in with the rows (see `queued_jobs`).
                let Some((d, _, tag)) = d else {
                    if let Value::Ctor(n) = &then
                        && &*n.c == "Some"
                    {
                        let id = txt(k.as_str().unwrap_or_default());
                        let job = txt(n.a.first().and_then(|j| j.as_str()).unwrap_or_default());
                        run(
                            c,
                            Stmt::Insert {
                                table: "_shadow_jobs".into(),
                                columns: strs(&["id", "job"]),
                                values: vec![id, job],
                                key: strs(&["id"]),
                                conflict: Conflict::Update,
                            },
                        )?;
                    }
                    continue;
                };
                let (held, steps) = self.table(c, d, tag)?;
                let key = encode_key(&held.layout, &k)?;
                if !matches!(expect, Value::Unit) {
                    let cur = self.read_row(c, &held, &steps, &key, true)?;
                    if !value_equals(&cur, &expect) {
                        return Err(rt_error(CONFLICT, "a row is not what the batch expects"));
                    }
                }
                match &then {
                    Value::Ctor(n) if &*n.c == "Some" => {
                        self.upsert(c, &held, &steps, &key, n.a.first().unwrap_or(&Value::Unit), true)?;
                    }
                    Value::Ctor(_) => self.delete(c, &held, &key)?,
                    _ => {}
                }
            }
            Ok(())
        });
        drop(c);
        if created {
            self.publish();
        }
        match r {
            Ok(()) => Ok(Value::Bool(true)),
            Err(e) if e.code == CONFLICT => Ok(Value::Bool(false)),
            Err(e) => Err(e),
        }
    }

    /// Jobs that transactions queued and that went in with their writes, at most `n`: each
    /// an id and a `JobEntry` as JSON. The runner queues each, then `forget_job`s it.
    pub fn queued_jobs(&self, n: usize) -> Result<Vec<(String, String)>, Error> {
        let mut c = self.conn()?;
        let s = Stmt::Select {
            table: "_shadow_jobs".into(),
            columns: strs(&["id", "job"]),
            cond: Expr::True,
            order: by("id", Kind::Text),
            limit: Some(n as i64),
            offset: 0,
            lock: false,
        };
        Ok(rows(&mut c, s)?.iter().map(|r| (text(r.get("id")), text(r.get("job")))).collect())
    }

    pub fn forget_job(&self, id: &str) -> Result<(), Error> {
        run(&mut self.conn()?, Stmt::Delete { table: "_shadow_jobs".into(), cond: eq("id", Kind::Text, txt(id)) })?;
        Ok(())
    }

    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Table.write" {
            return self.write_all(args.first().unwrap_or(&Value::Unit));
        }
        let (d, h, tag) = self.def(args.first().unwrap_or(&Value::Unit))?;
        let mut created = false;
        let mut c = self.conn()?;
        let r = self.ensure(&mut c, &d, &h, &mut created).and_then(|_| {
            self.write(&mut c, Lock::Shared, |c| {
                let found = self.table(c, &d, &tag)?;
                self.perform_in(c, op, args, &d, found)
            })
        });
        drop(c);
        if created {
            self.publish();
        }
        r
    }

    /// One table operation, inside the request's transaction.
    fn perform_in(&self, c: &mut Conn, op: &str, args: &[Value], d: &TableDef, (held, steps): Found) -> Result<Value, Error> {
        let key = || encode_key(&held.layout, args.get(1).unwrap_or(&Value::Unit));
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match op {
            "Table.get" => self.read_row(c, &held, &steps, &key()?, false),
            "Table.getMany" => match args.get(1) {
                Some(Value::List(ks)) => self.read_many(c, &held, &steps, &ks.to_vec()),
                _ => Err(rt_error("runtime", "Table.getMany takes a list of keys")),
            },
            // A read is cheap here: Table.update just reads.
            "Table.peek" => Ok(Value::Unit),
            "Table.put" => {
                self.upsert(c, &held, &steps, &key()?, &arg(2), true)?;
                Ok(Value::Unit)
            }
            "Table.insert" => Ok(Value::Bool(self.upsert(c, &held, &steps, &key()?, &arg(2), false)?)),
            "Table.delete" => {
                self.delete(c, &held, &key()?)?;
                Ok(Value::Unit)
            }
            "Table.swap" => {
                let k = key()?;
                let (expected, next) = (arg(2), arg(3));
                let cur = self.read_row(c, &held, &steps, &k, true)?;
                if !value_equals(&cur, &expected) {
                    return Ok(Value::Bool(false));
                }
                match &next {
                    Value::Ctor(n) if &*n.c == "Some" => {
                        self.upsert(c, &held, &steps, &k, n.a.first().unwrap_or(&Value::Unit), true)?;
                    }
                    _ => self.delete(c, &held, &k)?,
                }
                Ok(Value::Bool(true))
            }
            "Table.keys" => Ok(Value::list(self.keys(c, &held)?)),
            "Table.rows" => Ok(Value::list(self.every(c, &held, &steps)?.into_iter().map(|(_, v)| v).collect())),
            "Table.count" => Ok(Value::Int(self.count(c, &held.name, Expr::True)?)),
            "Table.query" | "Table.queryCount" => self.query(c, &held, &steps, d, &plain_json(&arg(1)), op == "Table.queryCount"),
            _ => Err(rt_error("runtime", format!("unknown table operation {op}"))),
        }
    }

    /// `Table.query`: the plan checked against this code's row type, then run by the database.
    /// During a swap, code on the other version reads rows in a shape the database no longer
    /// holds: then every row is converted and the plan runs in memory, slow but right.
    fn query(&self, c: &mut Conn, held: &Held, steps: &[Step], d: &TableDef, plan: &Json, count: bool) -> Result<Value, Error> {
        let fields = shadow_runtime::plan::row_fields(&*self.defs, &d.row)?;
        let plan = shadow_runtime::plan::check(plan, &|f| fields.get(f).copied(), shadow_runtime::plan::key_kind(&d.key))?;
        let l = &held.layout;
        if !steps.is_empty() {
            let pairs = self.every(c, held, steps)?;
            let get = |r: &(Value, Value), col: &shadow_runtime::plan::Col| shadow_runtime::plan::cell(&r.0, &r.1, col);
            if count {
                return Ok(Value::Int(shadow_runtime::plan::count(&plan, &pairs, &get) as i64));
            }
            return Ok(Value::list(shadow_runtime::plan::run(&plan, pairs, &get).into_iter().map(|(k, v)| shadow_runtime::plan::table_row(k, v)).collect()));
        }
        let rows = rows(c, crate::query::select(l, &held.name, l.names(), &plan, count)?)?;
        if count {
            return Ok(Value::Int(int(rows.first().and_then(|r| r.get("n")))));
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            out.push(shadow_runtime::plan::table_row(decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null)), decode_row(&self.types, l, r)?));
        }
        Ok(Value::list(out))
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
        let mut c = self.conn()?;
        let s = Stmt::Select {
            table: "_shadow_migrations".into(),
            columns: strs(&["at", "name", "src", "dst", "action", "rows", "version"]),
            cond: Expr::True,
            order: vec![Order { col: "at".into(), kind: Kind::Text, desc: true, nullable: false }],
            limit: Some(limit.max(1) as i64),
            offset: 0,
            lock: false,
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
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op.starts_with("Table.") {
            return SqlTables::perform(self, op, args);
        }
        Err(rt_error("runtime", format!("no handler for {op}")))
    }
}
