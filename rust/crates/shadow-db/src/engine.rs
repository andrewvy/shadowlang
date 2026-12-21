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
//! comes `down`), so it never writes a stale shape. If no migration leads there,
//! the operation fails and nothing is written.
//!
//! What the database holds besides your tables:
//!   _shadow_meta        the environment this database belongs to
//!   _shadow_jobs        jobs queued by transactions that went in, until the runner queues them
//!   _shadow_tables      each table's current shape, key type, row type and columns
//!   _shadow_edges       every migration a version declared, so an older version
//!                       rolled back to can use a newer one's `down`
//!   _shadow_migrations  a log of what migrated, when, and how many rows
//! After each change it also writes data/<env>/sql/state to the store, so promote
//! and rollback can check paths against what the database holds without opening it.
//!
//! Connections. The database hands them out: SQLite has one, lent to one caller at a
//! time; a database server has a pool. Waiting for one suspends the request's coroutine,
//! not its thread. Every table operation runs in a transaction taking the shared lock,
//! and a migration takes it alone, so no request touches a table while it is rewritten.
//! A migration holds its connection across pure evaluation, which may load definitions.

use crate::columns::{Layout, TypeEnv, decode_key, decode_row, encode_key, encode_row, layout_of};
use crate::driver::{Answer, Cmp as CmpOp, ColumnSpec, Conflict, Database, Expr, Kind, Lock, Order, SqlDriver, SqlRow, SqlValue, Stmt};
use indexmap::IndexMap;
use serde_json::{Map, Value as Json, json};
use shadow_core::ast::{Def, ExprKind, TableDef, Type};
use shadow_core::short_hash;
use shadow_lang::core::{direct_deps, walk_expr};
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, rt_error, rt_error_with};
use shadow_runtime::tablecheck::sql_state_key;
use shadow_runtime::tables::{Edge, IDENTITY, def_edges, find_path, row_tag, table_edges};
use shadow_runtime::value::{Value, plain_json, stringify, to_json, value_equals};
use shadow_store::ObjectStore;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

type Conn = Box<dyn SqlDriver>;
/// A table as held, and the migrations up to its shape and down from it.
type Found = (Arc<Held>, Vec<Edge>, Vec<Edge>);

/// One table as the database holds it.
pub struct Held {
    pub name: String,
    pub shape: String,
    pub def: String,
    pub row_type: Type,
    pub layout: Layout,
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

fn by(col: &str, kind: Kind) -> Vec<Order> {
    vec![Order { col: col.into(), kind, desc: false }]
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
        let layout_v: Layout = serde_json::from_str(&layout).map_err(|e| bad("layout", e))?;
        self.types.load(&row_type)?;
        let h = Arc::new(Held { name: name.into(), shape, def, row_type, layout: layout_v });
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
        self.set_held(c, d, h, &layout)?;
        self.record_edges(c, d)?;
        self.log(c, &d.name, None, &row_tag(&d.row), "created", 0, version)?;
        self.held(c, &d.name)?.ok_or_else(|| db_err(format!("table {} was created but is not recorded", d.name)))
    }

    fn set_held(&self, c: &mut Conn, d: &TableDef, h: &str, layout: &Layout) -> Result<(), Error> {
        let row_type = stringify(&serde_json::to_value(&d.row).unwrap_or_default());
        let layout = stringify(&serde_json::to_value(layout).unwrap_or_default());
        run(
            c,
            Stmt::Insert {
                table: "_shadow_tables".into(),
                columns: strs(&["name", "shape", "def", "key_kind", "row_type", "layout", "updated"]),
                values: vec![txt(&d.name), txt(&row_tag(&d.row)), txt(h), txt(key_t(&d.key)), txt(&row_type), txt(&layout), txt(&iso_now())],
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

    fn along(&self, path: &[Edge], mut v: Value) -> Result<Value, Error> {
        for e in path.iter().filter(|e| e.fn_ != IDENTITY) {
            v = self.pure(&e.fn_, v)?;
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
    pub fn prepare(&self, entries: &IndexMap<String, String>, version: &str) -> Result<Vec<PrepareStep>, Error> {
        let id = serde_json::to_string(entries).unwrap_or_default();
        if self.prepared.lock().unwrap().as_deref() == Some(id.as_str()) {
            return Ok(vec![]);
        }
        let found = tables_in(self.defs.as_ref(), entries.values())?;
        let mut c = self.conn()?;
        let steps = self.write(&mut c, Lock::Migration, |c| {
            let mut out = vec![];
            for (name, list) in &found {
                if list.len() > 1 {
                    return Err(migration_err(
                        format!("table {name}: {} different definitions are reachable; promote a version that uses one", list.len()),
                        &[],
                    ));
                }
                let (h, d) = &list[0];
                out.push(self.bring(c, d, h, version)?);
            }
            Ok(out)
        });
        drop(c);
        let steps = steps?;
        *self.prepared.lock().unwrap() = Some(id);
        if steps.iter().any(|s| s.action != "kept") {
            self.publish();
        }
        Ok(steps)
    }

    fn bring(&self, c: &mut Conn, d: &TableDef, h: &str, version: &str) -> Result<PrepareStep, Error> {
        self.check(d)?;
        let tag = row_tag(&d.row);
        let Some(cur) = self.held(c, &d.name)? else {
            self.create(c, d, h, version)?;
            return Ok(PrepareStep { table: d.name.clone(), action: "created", from: None, to: tag, rows: None });
        };
        let layout = self.layout(d)?;
        if cur.layout.key.kind != layout.key.kind {
            return Err(migration_err(
                format!(
                    "table {} has {} keys, and this version uses {} keys; a table's key type cannot change",
                    d.name,
                    if cur.layout.key.kind == Kind::Int { "Int" } else { "Text" },
                    key_t(&d.key)
                ),
                &[],
            ));
        }
        self.record_edges(c, d)?;
        if cur.shape == tag {
            if cur.def != h {
                // same shape, new declaration (another migration added)
                self.set_held(c, d, h, &cur.layout)?;
            }
            return Ok(PrepareStep { table: d.name.clone(), action: "kept", from: None, to: tag, rows: None });
        }
        let mut edges = table_edges(self.defs.as_ref(), d);
        edges.extend(self.stored_edges(c, &d.name)?);
        let path = find_path(&edges, &cur.shape, &tag);
        let rows_now = self.count(c, &d.name, Expr::True)?;
        if path.is_none() && rows_now > 0 {
            return Err(migration_err(
                format!(
                    "table {} holds {rows_now} row{} written as {}, and no migration leads from it to {}",
                    d.name,
                    if rows_now == 1 { "" } else { "s" },
                    short_hash(&cur.shape),
                    short_hash(&tag)
                ),
                &[("table", &d.name), ("from", &cur.shape), ("to", &tag)],
            ));
        }
        // Build the new table beside the old one, then swap them.
        let tmp = format!("{}__shadow_new", d.name);
        run(c, Stmt::Drop { table: tmp.clone(), if_exists: true })?;
        run(c, Self::create_stmt(&tmp, &layout))?;
        let cols = layout.names();
        let action = if path.is_some() { "migrated" } else { "recreated" };
        let path = path.unwrap_or_default();
        let kq = cur.layout.key.name.clone();
        let kk = cur.layout.key.kind;
        let mut done = 0usize;
        let mut last: Option<SqlValue> = None;
        loop {
            // A page at a time, by key, so a big table is never held at once.
            let cond = match &last {
                None => Expr::True,
                Some(k) => Expr::Cmp { col: kq.clone(), kind: kk, op: CmpOp::Gt, value: k.clone() },
            };
            let page = rows(
                c,
                Stmt::Select { table: d.name.clone(), columns: cur.layout.names(), cond, order: by(&kq, kk), limit: Some(PAGE as i64), offset: 0, lock: false },
            )?;
            for row in &page {
                let k = decode_key(&cur.layout, row.get(&cur.layout.key.name).unwrap_or(&SqlValue::Null));
                let v = decode_row(&self.types, &cur.layout, row).and_then(|v| self.along(&path, v)).map_err(|e| {
                    let ks = stringify(&to_json(&k));
                    let kt = match &k {
                        Value::Text(s) => s.to_string(),
                        other => stringify(&to_json(other)),
                    };
                    migration_err(format!("table {}: migrating the row with key {ks} failed: {}", d.name, e.message()), &[("table", &d.name), ("key", &kt)])
                })?;
                let mut values = vec![encode_key(&layout, &k)?];
                values.extend(encode_row(&self.types, &layout, &v)?);
                run(c, Stmt::Insert { table: tmp.clone(), columns: cols.clone(), values, key: vec![layout.key.name.clone()], conflict: Conflict::Fail })?;
                done += 1;
            }
            if page.len() < PAGE {
                break;
            }
            last = page.last().and_then(|r| r.get(&cur.layout.key.name).cloned());
        }
        run(c, Stmt::Drop { table: d.name.clone(), if_exists: false })?;
        run(c, Stmt::Rename { from: tmp, to: d.name.clone() })?;
        self.set_held(c, d, h, &layout)?;
        self.log(c, &d.name, Some(&cur.shape), &tag, action, done, version)?;
        Ok(PrepareStep { table: d.name.clone(), action, from: Some(cur.shape.clone()), to: tag, rows: Some(done) })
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
        let order = ["name", "src", "dst"].iter().map(|c| Order { col: c.to_string(), kind: Kind::Text, desc: false }).collect();
        for r in rows(&mut c, select("_shadow_edges", strs(&["name", "src", "dst", "fn"]), Expr::True, order))? {
            let list = edges.entry(text(r.get("name"))).or_insert_with(|| Json::Array(vec![]));
            if let Json::Array(xs) = list {
                xs.push(json!({ "from": text(r.get("src")), "to": text(r.get("dst")), "fn": text(r.get("fn")) }));
            }
        }
        Ok(json!({ "engine": self.engine(), "tables": tables, "edges": edges, "at": iso_now() }))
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

    /// The table as stored, and how to convert between its shape and the one this code uses
    /// (both empty when they match). Read inside the request's transaction, so a migration
    /// can't change it underneath.
    fn table(&self, c: &mut Conn, d: &TableDef, tag: &str) -> Result<Found, Error> {
        let held = self.held(c, &d.name)?.ok_or_else(|| db_err(format!("table {} is gone", d.name)))?;
        if held.shape == tag {
            return Ok((held, vec![], vec![]));
        }
        let mut edges = table_edges(self.defs.as_ref(), d);
        edges.extend(self.stored_edges(c, &d.name)?);
        let up = find_path(&edges, tag, &held.shape);
        let down = find_path(&edges, &held.shape, tag);
        match (up, down) {
            (Some(up), Some(down)) => Ok((held, up, down)),
            (up, _) => Err(migration_err(
                format!(
                    "table {} now holds rows as {}, and this code uses {} with no migration {} it; it is running on a version older or newer than the one served",
                    d.name,
                    short_hash(&held.shape),
                    short_hash(tag),
                    if up.is_none() { "to" } else { "from" }
                ),
                &[("table", &d.name), ("from", &held.shape), ("to", tag)],
            )),
        }
    }

    fn by_key(held: &Held, key: &SqlValue) -> Expr {
        eq(&held.layout.key.name, held.layout.key.kind, key.clone())
    }

    fn read_row(&self, c: &mut Conn, held: &Held, down: &[Edge], key: &SqlValue, lock: bool) -> Result<Value, Error> {
        let l = &held.layout;
        let rows =
            rows(c, Stmt::Select { table: held.name.clone(), columns: l.names(), cond: Self::by_key(held, key), order: vec![], limit: None, offset: 0, lock })?;
        let Some(r) = rows.first() else { return Ok(Value::none()) };
        Ok(Value::some(self.along(down, decode_row(&self.types, l, r)?)?))
    }

    /// `Table.getMany`: the rows of these keys, in the keys' order (None where there is none), read
    /// with one `SELECT ... WHERE key IN (...)` per GET_MANY_CHUNK keys.
    fn read_many(&self, c: &mut Conn, held: &Held, down: &[Edge], keys: &[Value]) -> Result<Value, Error> {
        let l = &held.layout;
        let mut found: HashMap<String, Value> = HashMap::new();
        let name = |k: &Value| shadow_runtime::tables::key_name(k).unwrap_or_default();
        for chunk in keys.chunks(GET_MANY_CHUNK) {
            let values = chunk.iter().map(|k| encode_key(l, k)).collect::<Result<Vec<_>, _>>()?;
            let cond = Expr::In { col: l.key.name.clone(), kind: l.key.kind, values };
            for r in rows(c, select(&held.name, l.names(), cond, vec![]))? {
                let k = decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null));
                found.insert(name(&k), self.along(down, decode_row(&self.types, l, &r)?)?);
            }
        }
        Ok(Value::list(keys.iter().map(|k| found.get(&name(k)).cloned().map_or_else(Value::none, Value::some)).collect()))
    }

    fn upsert(&self, c: &mut Conn, held: &Held, up: &[Edge], key: &SqlValue, v: &Value, update: bool) -> Result<usize, Error> {
        let l = &held.layout;
        let mut values = vec![key.clone()];
        values.extend(encode_row(&self.types, l, &self.along(up, v.clone())?)?);
        let conflict = if update { Conflict::Update } else { Conflict::Ignore };
        Ok(run(c, Stmt::Insert { table: held.name.clone(), columns: l.names(), values, key: vec![l.key.name.clone()], conflict })?.changed)
    }

    fn delete(&self, c: &mut Conn, held: &Held, key: &SqlValue) -> Result<(), Error> {
        run(c, Stmt::Delete { table: held.name.clone(), cond: Self::by_key(held, key) })?;
        Ok(())
    }

    fn every(&self, c: &mut Conn, held: &Held, down: &[Edge], keys: bool) -> Result<Vec<Value>, Error> {
        let l = &held.layout;
        let cols = if keys { vec![l.key.name.clone()] } else { l.names() };
        let rows = rows(c, select(&held.name, cols, Expr::True, by(&l.key.name, l.key.kind)))?;
        rows.iter()
            .map(|r| if keys { Ok(decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null))) } else { self.along(down, decode_row(&self.types, l, r)?) })
            .collect()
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
                let (held, up, down) = self.table(c, d, tag)?;
                let key = encode_key(&held.layout, &k)?;
                if !matches!(expect, Value::Unit) {
                    let cur = self.read_row(c, &held, &down, &key, true)?;
                    if !value_equals(&cur, &expect) {
                        return Err(rt_error(CONFLICT, "a row is not what the batch expects"));
                    }
                }
                match &then {
                    Value::Ctor(n) if &*n.c == "Some" => {
                        self.upsert(c, &held, &up, &key, n.a.first().unwrap_or(&Value::Unit), true)?;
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
    fn perform_in(&self, c: &mut Conn, op: &str, args: &[Value], d: &TableDef, (held, up, down): Found) -> Result<Value, Error> {
        let key = || encode_key(&held.layout, args.get(1).unwrap_or(&Value::Unit));
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match op {
            "Table.get" => self.read_row(c, &held, &down, &key()?, false),
            "Table.getMany" => match args.get(1) {
                Some(Value::List(ks)) => self.read_many(c, &held, &down, ks),
                _ => Err(rt_error("runtime", "Table.getMany takes a list of keys")),
            },
            // A read is cheap here: Table.update just reads.
            "Table.peek" => Ok(Value::Unit),
            "Table.put" => {
                self.upsert(c, &held, &up, &key()?, &arg(2), true)?;
                Ok(Value::Unit)
            }
            "Table.insert" => Ok(Value::Bool(self.upsert(c, &held, &up, &key()?, &arg(2), false)? == 1)),
            "Table.delete" => {
                self.delete(c, &held, &key()?)?;
                Ok(Value::Unit)
            }
            "Table.swap" => {
                let k = key()?;
                let (expected, next) = (arg(2), arg(3));
                let cur = self.read_row(c, &held, &down, &k, true)?;
                if !value_equals(&cur, &expected) {
                    return Ok(Value::Bool(false));
                }
                match &next {
                    Value::Ctor(n) if &*n.c == "Some" => {
                        self.upsert(c, &held, &up, &k, n.a.first().unwrap_or(&Value::Unit), true)?;
                    }
                    _ => self.delete(c, &held, &k)?,
                }
                Ok(Value::Bool(true))
            }
            "Table.keys" => Ok(Value::list(self.every(c, &held, &down, true)?)),
            "Table.rows" => Ok(Value::list(self.every(c, &held, &down, false)?)),
            "Table.count" => Ok(Value::Int(self.count(c, &held.name, Expr::True)?)),
            "Table.query" | "Table.queryCount" => self.query(c, &held, &down, d, &plain_json(&arg(1)), op == "Table.queryCount"),
            _ => Err(rt_error("runtime", format!("unknown table operation {op}"))),
        }
    }

    /// `Table.query`: the plan checked against this code's row type, then run by the database.
    /// During a swap, code on the other version reads rows in a shape the database no longer
    /// holds: then every row is converted and the plan runs in memory, slow but right.
    fn query(&self, c: &mut Conn, held: &Held, down: &[Edge], d: &TableDef, plan: &Json, count: bool) -> Result<Value, Error> {
        let fields = shadow_runtime::plan::row_fields(&*self.defs, &d.row)?;
        let plan = shadow_runtime::plan::check(plan, &|f| fields.get(f).copied(), shadow_runtime::plan::key_kind(&d.key))?;
        let l = &held.layout;
        if !down.is_empty() {
            let rows = rows(c, select(&held.name, l.names(), Expr::True, by(&l.key.name, l.key.kind)))?;
            let mut pairs = Vec::with_capacity(rows.len());
            for r in &rows {
                pairs.push((decode_key(l, r.get(&l.key.name).unwrap_or(&SqlValue::Null)), self.along(down, decode_row(&self.types, l, r)?)?));
            }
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

    /// Every row of every table, as JSON text (for gc to find the files rows mention).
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
        Ok(out)
    }

    /// The migration log, newest first.
    pub fn history(&self, limit: usize) -> Result<Vec<Migrated>, Error> {
        let mut c = self.conn()?;
        let s = Stmt::Select {
            table: "_shadow_migrations".into(),
            columns: strs(&["at", "name", "src", "dst", "action", "rows", "version"]),
            cond: Expr::True,
            order: vec![Order { col: "at".into(), kind: Kind::Text, desc: true }],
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
