//! Postgres driver for Shadowlang typed tables, written in Shadowlang.
//!
//! The library `shadowlang/postgres` (`rust/crates/shadow-libs/libs/postgres`) is the whole
//! driver: the wire protocol (start-up, TLS upgrade, SCRAM-SHA-256 sign-in, the extended query
//! protocol) and the SQL. The engine hands it statements as data ([`Stmt`]); `pg.render` says
//! each in Postgres's SQL, DDL included, and `pg.run` runs it with every value bound.
//!
//! This crate only connects the two: it builds the library into a codebase of its own, keeps a
//! pool of its connections (`shadow_runtime::resources`), turns the engine's statements into
//! Shadowlang values and the answers back. Driver code runs in the pool's sandbox: its own fuel
//! and deadline for every call, a socket of its own, and only the effects `Net<tcp://host:port>`
//! (the one database the URL names) and `Random` (the SCRAM nonce). TLS is done by the runtime
//! (rustls, certificates checked against the web's roots), never by driver code.
//!
//! URLs: `postgres://user:password@host:5432/database?sslmode=prefer&pool=10`. `sslmode` is
//! `disable`, `prefer` (the default: TLS when the server offers it) or `require`; with TLS
//! the server's certificate is always checked, whatever the mode says. `pool` is how many
//! connections a server keeps at most (10 unless it says). A user or a password has its `/`, `?`,
//! `@`, `:` and `%` escaped (`%2F`).

use shadow_db::driver::{
    Answer, Cmp, ColumnSpec, Conflict, Database, DriverModule, Expr, Failed, Kind, Lock, Order, Place, SqlDriver, SqlRow, SqlValue, Stmt, Why,
};
use shadow_runtime::net::NetSockets;
use shadow_runtime::resources::{Driver, DriverHandler, Lease, Pool, PoolSpec};
use shadow_runtime::value::{Fields, OriginVal};
use shadow_runtime::{Defs, EffectHandler, Value, rt_error};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const VERSION: &str = "0.5.0";

/// The driver's Shadowlang source: the wire protocol, then the SQL.
pub const SOURCES: [&str; 2] = [include_str!("../../shadow-libs/libs/postgres/postgres.shd"), include_str!("../../shadow-libs/libs/postgres/sql.shd")];

/// Fuel of driver code for one statement. Reading a row costs a few hundred steps.
pub const FUEL: i64 = 20_000_000;
/// Longest one call of driver code may run.
pub const CALL_MS: u64 = 60_000;
/// The same in a migration: for another server's to end, and for an index on many rows.
const MIGRATION: Duration = Duration::from_secs(6 * 60 * 60);
/// Most connections a server keeps unless the URL says (`pool=`).
pub const POOL: usize = 10;

pub static DRIVER: DriverModule = DriverModule { api: 10, name: "postgres", version: VERSION, schemes: &["postgres", "postgresql"], open };

/// The glue the pool calls to connect: settings in as a record of text.
const GLUE: &str = r#"
type pgdriver.Settings = { database: Text, password: Text, tls: Text, user: Text }

fn pgdriver.connect(o: Origin, s: pgdriver.Settings): Result<pg.Conn, Text> / {Net, Random} {
  let mode = if s.tls == "disable" { Disable } else { if s.tls == "require" { Require } else { Prefer } };
  pg.connect(o, pg.Settings { user: s.user, password: s.password, database: s.database, tls: mode })
}
"#;

struct Compiled {
    defs: Arc<dyn Defs>,
    connect: String,
    ping: String,
    close: String,
    run: String,
    render: String,
    inspect: String,
}

fn compiled() -> Result<&'static Compiled, String> {
    static C: OnceLock<Result<Compiled, String>> = OnceLock::new();
    C.get_or_init(|| shadow_runtime::tables::block_on(compile())).as_ref().map_err(Clone::clone)
}

async fn compile() -> Result<Compiled, String> {
    use shadow_codebase::{Codebase, EditRequest};
    let bad = |e: String| format!("the Postgres driver's Shadowlang code did not load: {e}");
    let mut cb = Codebase::new(Arc::new(shadow_store::MemoryStore::new()));
    cb.init().await.map_err(|e| bad(e.to_string()))?;
    for s in SOURCES.iter().copied().chain([GLUE]) {
        let req = EditRequest {
            source: Some(s.to_string()),
            author: "agent:postgres-driver".into(),
            intent: "load the Postgres driver".into(),
            ..Default::default()
        };
        cb.edit("main", &req).await.map_err(|e| bad(e.to_string()))?;
    }
    let h = cb.ns_hash_of("main").await.map_err(|e| bad(e.to_string()))?;
    let ns = cb.get_ns(&h).await.map_err(|e| bad(e.to_string()))?;
    cb.load_ns(&ns).await.map_err(|e| bad(e.to_string()))?;
    let names: HashMap<String, String> = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let get = |n: &str| names.get(n).cloned().ok_or_else(|| bad(format!("{n} is missing")));
    Ok(Compiled {
        connect: get("pgdriver.connect")?,
        ping: get("pg.ping")?,
        close: get("pg.close")?,
        run: get("pg.run")?,
        render: get("pg.render")?,
        inspect: get("pg.inspect")?,
        defs: shadow_runtime::CodebaseDefs::new(cb),
    })
}

/// What the driver code of one connection may do: open sockets and draw random bytes.
#[derive(Default)]
struct Handler {
    net: NetSockets,
}

impl DriverHandler for Handler {
    fn quiet(&self) -> bool {
        self.net.quiet()
    }
    fn wait_for(&self, up_to: Option<Duration>) {
        self.net.wait_for(up_to);
    }
}

impl EffectHandler for Handler {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, shadow_runtime::Error> {
        if op.starts_with("Net.") {
            return self.net.perform(op, args);
        }
        if op == "Random.bytes" {
            use rand::RngCore;
            let mut out = vec![0u8; shadow_runtime::handlers::random_bytes_count(args)?];
            rand::rngs::OsRng.try_fill_bytes(&mut out).map_err(|e| rt_error("runtime", format!("the system's random generator failed: {e}")))?;
            return Ok(Value::Bytes(Arc::new(out)));
        }
        Err(rt_error("runtime", format!("the Postgres driver may not perform {op}")))
    }
}

/// Where to connect, from a `postgres://` URL.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub tls: String,
    pub pool: usize,
}

impl Target {
    /// `tcp://host:port`, the one origin the driver may reach.
    pub fn origin(&self) -> String {
        if self.host.contains(':') { format!("tcp://[{}]:{}", self.host, self.port) } else { format!("tcp://{}:{}", self.host, self.port) }
    }
}

fn unescape(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or("a bad %-escape in the database URL")?;
            out.push(h);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "the database URL is not UTF-8 once unescaped".to_string())
}

/// What helps where a URL can't be read. Such a message quotes nothing that may be of a password.
const ESCAPED: &str = "in a user or a password, write / as %2F, ? as %3F, @ as %40, : as %3A and % as %25";

/// Read `postgres://user:password@host:port/database?sslmode=..`.
pub fn parse_url(url: &str) -> Result<Target, String> {
    let rest = ["postgres://", "postgresql://"]
        .iter()
        .find_map(|p| url.get(..p.len()).is_some_and(|u| u.eq_ignore_ascii_case(p)).then(|| &url[p.len()..]))
        .ok_or("a Postgres URL starts with postgres://")?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (auth_host, db) = rest.split_once('/').unwrap_or((rest, ""));
    if db.contains('@') || query.contains('@') {
        return Err(format!("the Postgres URL has an @ after a / or a ?: {ESCAPED}"));
    }
    let (auth, hostport) = match auth_host.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, auth_host),
    };
    let (user, password) = match auth {
        Some(a) => match a.split_once(':') {
            Some((u, p)) => (unescape(u)?, unescape(p)?),
            None => (unescape(a)?, String::new()),
        },
        None => (String::new(), String::new()),
    };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, after) = h.split_once(']').ok_or("an IPv6 host needs its closing ]")?;
        (h.to_string(), after.strip_prefix(':').unwrap_or(""))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p),
            None => (hostport.to_string(), ""),
        }
    };
    if host.is_empty() {
        return Err("the Postgres URL names no host (postgres://user:password@host:5432/database)".into());
    }
    let port = if port.is_empty() { 5432 } else { port.parse().map_err(|_| format!("the port in the Postgres URL is not a number up to 65535: {ESCAPED}"))? };
    let user = if user.is_empty() { "postgres".to_string() } else { user };
    let database = if db.is_empty() { user.clone() } else { unescape(db)? };
    let mut tls = "prefer".to_string();
    let mut pool = POOL;
    for kv in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match k {
            "sslmode" => {
                tls = match v {
                    "disable" => "disable",
                    "prefer" | "allow" => "prefer",
                    "require" | "verify-ca" | "verify-full" => "require",
                    other => return Err(format!("sslmode={other} is not one of disable, prefer, require")),
                }
                .into()
            }
            "pool" => {
                pool = v.parse().ok().filter(|n| (1..=1000).contains(n)).ok_or_else(|| format!("pool={v} is not a number of connections from 1 to 1000"))?
            }
            other => return Err(format!("the Postgres driver doesn't know the URL setting {other}")),
        }
    }
    Ok(Target { host, port, user, password, database, tls, pool })
}

// ---------- values between the engine and the driver ----------

/// A record, its fields in name order as records are kept.
fn rec(mut fields: Vec<(&str, Value)>) -> Value {
    fields.sort_by(|a, b| a.0.cmp(b.0));
    let mut f = Fields::new();
    for (k, v) in fields {
        f.insert(k.into(), v);
    }
    Value::rec(f)
}

fn texts(xs: &[String]) -> Value {
    Value::list(xs.iter().map(Value::text).collect())
}

fn val(v: &SqlValue) -> Value {
    match v {
        SqlValue::Null => Value::ctor("VNull", vec![]),
        SqlValue::Int(n) => Value::ctor("VInt", vec![Value::Int(*n)]),
        SqlValue::Real(f) => Value::ctor("VText", vec![Value::text(f.to_string())]),
        SqlValue::Text(s) => Value::ctor("VText", vec![Value::text(s)]),
        SqlValue::Bool(b) => Value::ctor("VBool", vec![Value::Bool(*b)]),
        SqlValue::Bytes(b) => Value::ctor("VBytes", vec![Value::Bytes(Arc::new(b.clone()))]),
    }
}

fn kind(k: Kind) -> Value {
    Value::ctor(
        match k {
            Kind::Int => "KInt",
            Kind::Text => "KText",
            Kind::Bool => "KBool",
            Kind::Bytes => "KBytes",
            Kind::Json => "KJson",
            Kind::Dec => "KDec",
        },
        vec![],
    )
}

fn place(p: &Place) -> Value {
    rec(vec![("col", Value::text(&p.col)), ("path", texts(&p.path))])
}

fn expr(e: &Expr) -> Value {
    let list = |xs: &[Expr]| Value::list(xs.iter().map(expr).collect());
    match e {
        Expr::True => Value::ctor("ETrue", vec![]),
        Expr::False => Value::ctor("EFalse", vec![]),
        Expr::Cmp { col, kind: k, op, value } => {
            let op = match op {
                Cmp::Eq => "OpEq",
                Cmp::Ne => "OpNe",
                Cmp::Lt => "OpLt",
                Cmp::Le => "OpLe",
                Cmp::Gt => "OpGt",
                Cmp::Ge => "OpGe",
            };
            Value::ctor("ECmp", vec![place(col), kind(*k), Value::ctor(op, vec![]), val(value)])
        }
        Expr::IsNull(c) => Value::ctor("EIsNull", vec![place(c)]),
        Expr::NotNull(c) => Value::ctor("ENotNull", vec![place(c)]),
        Expr::In { col, kind: k, values } => Value::ctor("EIn", vec![place(col), kind(*k), Value::list(values.iter().map(val).collect())]),
        Expr::Contains { col, text } => Value::ctor("EContains", vec![place(col), Value::text(text)]),
        Expr::ContainsIgnoreCase { col, text } => Value::ctor("EContainsIgnoreCase", vec![place(col), Value::text(text)]),
        Expr::And(xs) => Value::ctor("EAnd", vec![list(xs)]),
        Expr::Or(xs) => Value::ctor("EOr", vec![list(xs)]),
        Expr::Not(x) => Value::ctor("ENot", vec![list(std::slice::from_ref(x))]),
    }
}

fn column(c: &ColumnSpec) -> Value {
    rec(vec![("kind", kind(c.kind)), ("name", Value::text(&c.name)), ("nullable", Value::Bool(c.nullable))])
}

fn order(o: &Order) -> Value {
    let ranks = o.ranks.iter().map(|(v, rank)| rec(vec![("rank", Value::Int(*rank)), ("value", val(v))])).collect();
    rec(vec![
        ("col", place(&o.col)),
        ("desc", Value::Bool(o.desc)),
        ("kind", kind(o.kind)),
        ("nullable", Value::Bool(o.nullable)),
        ("ranks", Value::list(ranks)),
    ])
}

fn reference(name: &str, table: &str, column: &str, (to, key): (&str, &str), later: bool) -> Value {
    let texts = [("column", column), ("key", key), ("name", name), ("table", table), ("to", to)].map(|(k, v)| (k, Value::text(v)));
    rec(texts.into_iter().chain([("later", Value::Bool(later))]).collect())
}

/// A statement as the library's `pg.Stmt`.
pub fn stmt(s: &Stmt) -> Value {
    match s {
        Stmt::Begin { lock, isolated } => {
            let lock = match lock {
                Lock::Shared => "LockShared",
                Lock::Migration => "LockMigration",
                Lock::Setup => "LockSetup",
            };
            Value::ctor("SBegin", vec![Value::ctor(lock, vec![]), Value::Bool(*isolated)])
        }
        Stmt::Commit => Value::ctor("SCommit", vec![]),
        Stmt::Rollback => Value::ctor("SRollback", vec![]),
        Stmt::Save(n) => Value::ctor("SSave", vec![Value::Int(*n as i64)]),
        Stmt::Undo(n) => Value::ctor("SUndo", vec![Value::Int(*n as i64)]),
        Stmt::Keep(n) => Value::ctor("SKeep", vec![Value::Int(*n as i64)]),
        Stmt::Create { table, columns, key, if_missing } => Value::ctor(
            "SCreate",
            vec![rec(vec![
                ("columns", Value::list(columns.iter().map(column).collect())),
                ("ifMissing", Value::Bool(*if_missing)),
                ("key", texts(key)),
                ("table", Value::text(table)),
            ])],
        ),
        Stmt::Drop { table, if_exists } => Value::ctor("SDrop", vec![Value::text(table), Value::Bool(*if_exists)]),
        Stmt::Rename { from, to } => Value::ctor("SRename", vec![Value::text(from), Value::text(to)]),
        Stmt::CreateIndex { name, table, columns, unique } => Value::ctor(
            "SCreateIndex",
            vec![rec(vec![
                ("columns", Value::list(columns.iter().map(order).collect())),
                ("name", Value::text(name)),
                ("table", Value::text(table)),
                ("unique", Value::Bool(*unique)),
            ])],
        ),
        Stmt::DropIndex { name } => Value::ctor("SDropIndex", vec![Value::text(name)]),
        Stmt::Indexes { tables } => Value::ctor("SIndexes", vec![texts(tables)]),
        Stmt::CountAlike { table, columns } => Value::ctor("SCountAlike", vec![Value::text(table), Value::list(columns.iter().map(order).collect())]),
        Stmt::CreateReference { name, table, column, to, key, later } => {
            Value::ctor("SCreateReference", vec![reference(name, table, column, (to, key), *later)])
        }
        Stmt::DropReference { name, table } => Value::ctor("SDropReference", vec![Value::text(name), Value::text(table)]),
        Stmt::CountMissing { table, column, to, key } => Value::ctor("SCountMissing", vec![reference("", table, column, (to, key), false)]),
        Stmt::HoldReferences => Value::ctor("SHoldReferences", vec![]),
        Stmt::CheckReferences => Value::ctor("SCheckReferences", vec![]),
        Stmt::Select { table, columns, cond, order: o, limit, offset } => Value::ctor(
            "SSelect",
            vec![rec(vec![
                ("columns", texts(columns)),
                ("cond", expr(cond)),
                ("limit", limit.map_or_else(Value::none, |n| Value::some(Value::Int(n)))),
                ("offset", Value::Int(*offset)),
                ("order", Value::list(o.iter().map(order).collect())),
                ("table", Value::text(table)),
            ])],
        ),
        Stmt::Count { table, cond } => Value::ctor("SCount", vec![Value::text(table), expr(cond)]),
        Stmt::Insert { table, columns, values, key, conflict } => Value::ctor(
            "SInsert",
            vec![rec(vec![
                ("columns", texts(columns)),
                (
                    "conflict",
                    Value::ctor(
                        match conflict {
                            Conflict::Fail => "ConflictFail",
                            Conflict::Ignore => "ConflictIgnore",
                            Conflict::Update => "ConflictUpdate",
                        },
                        vec![],
                    ),
                ),
                ("key", texts(key)),
                ("table", Value::text(table)),
                ("values", Value::list(values.iter().map(val).collect())),
            ])],
        ),
        Stmt::InsertMany { table, columns, rows } => {
            let column = |(i, c): (usize, &ColumnSpec)| {
                let values = rows.iter().map(|r| r.get(i).map_or_else(|| val(&SqlValue::Null), val)).collect();
                rec(vec![("kind", kind(c.kind)), ("name", Value::text(&c.name)), ("values", Value::list(values))])
            };
            Value::ctor("SInsertMany", vec![Value::text(table), Value::list(columns.iter().enumerate().map(column).collect())])
        }
        Stmt::Delete { table, cond } => Value::ctor("SDelete", vec![Value::text(table), expr(cond)]),
        Stmt::Clear { table, column, cond } => Value::ctor("SClear", vec![Value::text(table), Value::text(column), expr(cond)]),
        Stmt::Expect { table, cond } => Value::ctor("SExpect", vec![Value::text(table), expr(cond)]),
    }
}

/// Bytes from the text that a server writes them as: `\x` and two hex digits for each. One whose
/// `bytea_output` is `escape` writes the character of each that has one, `\\` for a backslash and
/// `\` with three octal digits for the others.
fn bytea(t: &str) -> Option<Vec<u8>> {
    if let Some(digits) = t.strip_prefix("\\x") {
        return hex::decode(digits).ok();
    }
    let mut out = Vec::with_capacity(t.len());
    let mut rest = t.as_bytes();
    while let [first, after @ ..] = rest {
        let (b, next) = match (first, after) {
            (b'\\', [b'\\', next @ ..]) => (b'\\', next),
            (b'\\', [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', next @ ..]) => ((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'), next),
            (b'\\', _) => return None,
            (b, next) => (*b, next),
        };
        out.push(b);
        rest = next;
    }
    Some(out)
}

fn unval(v: &Value) -> SqlValue {
    let Value::Ctor(c) = v else { return SqlValue::Null };
    let a = c.a.first();
    match &*c.c {
        "VInt" => SqlValue::Int(a.and_then(Value::as_int).unwrap_or_default()),
        "VText" => SqlValue::Text(a.and_then(Value::as_str).unwrap_or_default().to_string()),
        "VBool" => SqlValue::Bool(matches!(a, Some(Value::Bool(true)))),
        "VBytea" => a.and_then(Value::as_str).and_then(bytea).map_or(SqlValue::Null, SqlValue::Bytes),
        _ => SqlValue::Null,
    }
}

fn result(v: Value) -> Result<Value, String> {
    match v {
        Value::Ctor(c) if &*c.c == "Ok" => Ok(c.a.first().cloned().unwrap_or_default()),
        Value::Ctor(c) if &*c.c == "Err" => Err(c.a.first().and_then(|v| v.as_str()).unwrap_or("no reason given").to_string()),
        _ => Err("the Postgres driver returned something other than Ok or Err".into()),
    }
}

/// The code of an error the server answered with, which reads `ERROR 40001: ...`: a severity (in
/// the server's language) and the code. None for any other, such as that the connection is gone.
fn code(message: &str) -> Option<&str> {
    let (_, code) = message.split_once(": ")?.0.rsplit_once(' ')?;
    (code.len() == 5 && code.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())).then_some(code)
}

/// What the server refused, `at` this statement of the engine's.
fn failed(message: String, at: Option<&Stmt>) -> Failed {
    // `pg.errorText` puts the name of the index or the reference at the end.
    let named = message.strip_suffix(']').and_then(|m| m.rsplit_once(" [")).map(|(_, name)| name.to_string());
    let why = match (code(&message), named) {
        // A serialization failure, and a deadlock.
        (Some("40001" | "40P01"), _) => Why::Conflict,
        // A division by zero: only a [`Stmt::Expect`] divides, by the number of rows it found.
        (Some("22012"), _) => Why::Unmet,
        (Some("23505"), Some(index)) => Why::Alike { index },
        // The error is the same for a row that refers to a missing one and for a delete, but for
        // its words, which are in the server's language.
        (Some("23503"), Some(name)) => Why::Refers { name, deleted: matches!(at, Some(Stmt::Delete { .. } | Stmt::CheckReferences)) },
        // It waited for a lock for longer than it may.
        (Some("55P03"), _) => Why::Locked,
        // It was at it for longer than the server lets it be.
        (Some("57014"), _) => Why::Slow,
        (None, _) if message.contains(" timed out after ") => Why::Slow,
        _ => Why::Other,
    };
    Failed { message, why }
}

/// A `pg.Answer` as the engine reads it.
fn answer(v: &Value) -> Answer {
    let names: Vec<String> =
        v.field("columns").and_then(Value::as_list).unwrap_or_default().iter().map(|c| c.as_str().unwrap_or_default().to_string()).collect();
    let rows = v
        .field("rows")
        .and_then(Value::as_list)
        .unwrap_or_default()
        .iter()
        .map(|r| {
            let cells = r.as_list().unwrap_or_default();
            names.iter().enumerate().map(|(i, n)| (n.clone(), cells.get(i).map(unval).unwrap_or(SqlValue::Null))).collect::<SqlRow>()
        })
        .collect();
    Answer { rows, changed: v.field("changed").and_then(Value::as_int).unwrap_or_default().max(0) as usize }
}

fn answers(v: Option<&Value>) -> Vec<Answer> {
    v.and_then(Value::as_list).unwrap_or_default().iter().map(answer).collect()
}

fn some(v: &Value) -> Option<&Value> {
    if let Value::Ctor(o) = v { o.a.first() } else { None }
}

/// One SQL statement's text and its parameters (None is NULL).
pub type Sql = (String, Vec<Option<String>>);

/// The SQL the driver writes for a statement, as (text, parameters) pairs: for tests and to
/// read what a migration will do.
pub fn render(s: &Stmt) -> Result<Vec<Sql>, String> {
    let c = compiled()?;
    let rt = shadow_runtime::Runtime::new(
        c.defs.clone(),
        shadow_runtime::RuntimeOptions { handler: Arc::new(Handler::default()), granted: Some(HashSet::new()), fuel: Some(FUEL) },
    );
    let out = rt.call(&c.render, vec![stmt(s)]).map_err(|e| e.message().to_string())?;
    Ok(out
        .as_list()
        .unwrap_or_default()
        .iter()
        .map(|q| {
            let text = q.field("text").and_then(Value::as_str).unwrap_or_default().to_string();
            let params =
                q.field("params").and_then(Value::as_list).unwrap_or_default().iter().map(|p| some(p).and_then(Value::as_str).map(str::to_string)).collect();
            (text, params)
        })
        .collect())
}

// ---------- connections ----------

/// A connection borrowed from the pool, the engine's until it lets go. One let go of in the
/// middle of a transaction is closed, not reused.
struct Conn {
    lease: Lease,
    c: &'static Compiled,
    in_tx: bool,
    /// The transaction is a migration.
    migrates: bool,
    /// The driver stopped part way through a call (out of steps or time). What the server still
    /// sends answers that call, so nothing more can be asked here.
    stopped: bool,
}

impl Conn {
    /// Call `f` with the fuel for `n` statements.
    fn call(&mut self, n: usize, f: &str, arg: Value) -> Result<Value, String> {
        if self.stopped {
            return Err("the Postgres driver stopped in an earlier statement of this connection".into());
        }
        let out = self.lease.call_for(n, self.migrates.then_some(MIGRATION), f, vec![arg]).map_err(|e| {
            self.stopped = true;
            format!("the Postgres driver stopped: {}", e.message())
        })?;
        let got = result(out)?;
        if let Some(conn) = got.field("conn") {
            self.lease.replace(conn.clone());
        }
        Ok(got.field("value").cloned().unwrap_or_default())
    }
}

impl SqlDriver for Conn {
    fn run_all(&mut self, all: &[Stmt]) -> Result<Vec<Answer>, Failed> {
        let f = self.c.run.clone();
        let commits = all.iter().any(|s| matches!(s, Stmt::Commit));
        // Even if this fails: it may have begun, and not got its lock.
        self.in_tx |= all.iter().any(|s| matches!(s, Stmt::Begin { .. }));
        self.migrates |= all.iter().any(|s| matches!(s, Stmt::Begin { lock: Lock::Migration, .. }));
        if all.len() > 1 && !self.in_tx && self.lease.conn().field("oneMoment").is_some_and(Value::truthy) {
            // The first of them may wait for a migration, and see the tables as of before it.
            return Err("this database shows a transaction one moment, so statements sent together need one that says otherwise".to_string().into());
        }
        let r = self.call(all.len(), &f, Value::list(all.iter().map(stmt).collect())).map_err(|e| failed(e, None)).and_then(|ran| {
            let did = answers(ran.field("did"));
            match ran.field("error").and_then(some).and_then(Value::as_str) {
                Some(e) => Err(failed(e.into(), all.get(did.len()))),
                None => Ok(did),
            }
        });
        let r = r.map_err(|mut e| {
            if self.stopped {
                e.why = Why::Slow;
            }
            // Any other error is the connection's, and the server never said how far it got.
            if code(&e.message).is_none() {
                self.lease.broken();
                if commits {
                    e.message += " (what was written may have gone in all the same)";
                }
            }
            e
        })?;
        if matches!(all.last(), Some(Stmt::Commit | Stmt::Rollback)) {
            (self.in_tx, self.migrates) = (false, false);
        }
        Ok(r)
    }
    fn inspect(&mut self, sql: &str) -> Result<Vec<SqlRow>, String> {
        let f = self.c.inspect.clone();
        Ok(answers(Some(&self.call(1, &f, Value::text(sql))?)).pop().unwrap_or_default().rows)
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if self.in_tx {
            self.lease.broken();
        }
    }
}

struct Server {
    pool: Arc<Pool>,
    c: &'static Compiled,
    where_: String,
    note: Option<String>,
}

impl Database for Server {
    fn engine(&self) -> &'static str {
        "postgres"
    }
    fn where_(&self) -> &str {
        &self.where_
    }
    fn note(&self) -> Option<String> {
        self.note.clone()
    }
    fn connect(&self) -> Result<Box<dyn SqlDriver>, String> {
        let lease = self.pool.borrow(None).map_err(|e| format!("{}: {}", self.where_, e.message()))?;
        Ok(Box::new(Conn { lease, c: self.c, in_tx: false, migrates: false, stopped: false }))
    }
    fn close(&self) -> Result<(), String> {
        self.pool.close();
        Ok(())
    }
}

fn open(url: &str) -> Result<Box<dyn Database>, String> {
    let t = parse_url(url)?;
    let c = compiled()?;
    let origin = t.origin();
    let where_ = format!("postgres://{}:{}/{}", t.host, t.port, t.database);
    let grants = HashSet::from([format!("Net<{origin}>"), "Random".to_string()]);
    let settings =
        rec(vec![("database", Value::text(&t.database)), ("password", Value::text(&t.password)), ("tls", Value::text(&t.tls)), ("user", Value::text(&t.user))]);
    let o = Value::Origin(Arc::new(OriginVal { h: String::new(), url: origin, public: false }));
    let mut spec = PoolSpec::new(Driver { connect: c.connect.clone(), ping: Some(c.ping.clone()), close: Some(c.close.clone()) }, o, settings, grants);
    spec.max = t.pool;
    spec.fuel = FUEL;
    spec.call_ms = CALL_MS;
    let pool = Pool::new(c.defs.clone(), spec, Box::new(|| Arc::new(Handler::default())));
    // One connection now, so a bad password or a host that is down is known before anything serves.
    let first =
        pool.borrow(None).map_err(|e| format!("could not connect to {where_}: {}", e.message().trim_start_matches("the driver could not connect: ")))?;
    let note = in_the_clear(&t, first.conn().field("tls").is_some_and(Value::truthy));
    first.give_back();
    Ok(Box::new(Server { pool, c, where_, note }))
}

/// What to say of a connection without TLS, unless it stays on this machine or was asked for.
fn in_the_clear(t: &Target, tls: bool) -> Option<String> {
    let here = t.host.eq_ignore_ascii_case("localhost") || t.host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    (!tls && !here && t.tls == "prefer").then(|| {
        "the database offers no TLS, so what goes to it and back can be read on the way. `sslmode=require` in its URL refuses that, `sslmode=disable` says that it is meant"
            .into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let t = parse_url("postgres://ada:p%40ss@db.internal:6543/app?sslmode=require").unwrap();
        assert_eq!(
            t,
            Target {
                host: "db.internal".into(),
                port: 6543,
                user: "ada".into(),
                password: "p@ss".into(),
                database: "app".into(),
                tls: "require".into(),
                pool: POOL
            }
        );
        assert_eq!(parse_url("postgres://db/app?pool=3").unwrap().pool, 3);
        assert!(parse_url("postgres://db/app?pool=0").is_err());
        assert_eq!(t.origin(), "tcp://db.internal:6543");
        let d = parse_url("postgresql://[::1]/").unwrap();
        assert_eq!((d.host.as_str(), d.port, d.user.as_str(), d.database.as_str(), d.tls.as_str()), ("::1", 5432, "postgres", "postgres", "prefer"));
        assert_eq!(d.origin(), "tcp://[::1]:5432");
        assert!(parse_url("postgres://db?sslmode=maybe").is_err());
        // A password that isn't escaped is in no message.
        assert_eq!(parse_url("postgres://ada:se@cr:et@db").unwrap().password, "se@cr:et");
        for url in ["postgres://ada:1/secret@db/app", "postgres://ada:secret/2@db", "postgres://ada:1?secret@db/app", "postgres://ada:secret"] {
            let e = parse_url(url).unwrap_err();
            assert!(e.contains("%2F") && !e.contains("secret"), "{e}");
        }
        assert!(parse_url("postgres:///app").is_err());
        assert!(parse_url("mysql://db").is_err());
        assert!(parse_url("daten/büro/küche.db").is_err());
    }

    #[test]
    fn a_connection_without_tls_is_told_unless_it_is_meant() {
        let says = |url: &str, tls: bool| in_the_clear(&parse_url(url).unwrap(), tls).is_some();
        assert!(says("postgres://db.example.com/app", false) && says("postgres://10.0.0.4/app?sslmode=prefer", false));
        assert!(!says("postgres://db.example.com/app", true) && !says("postgres://db.example.com/app?sslmode=disable", false));
        assert!(!["localhost", "LOCALHOST:5433", "127.0.0.1", "[::1]"].iter().any(|h| says(&format!("postgres://{h}/app"), false)));
    }

    #[test]
    fn failures_are_told_by_their_code() {
        let why = |m: &str| failed(m.to_string(), None).why;
        assert_eq!(why("ERROR 40001: could not serialize access due to concurrent update"), Why::Conflict);
        // The severity comes in the server's language.
        assert_eq!(why("FEHLER 40P01: Verklemmung entdeckt"), Why::Conflict);
        assert_eq!(why("ERROR 22012: division by zero"), Why::Unmet);
        assert_eq!(why("ERROR 23505: duplicate key value violates unique constraint \"40001\""), Why::Other);
        assert_eq!(why("ERROR 55P03: canceling statement due to lock timeout"), Why::Locked);
        assert_eq!(why("receive on tcp://127.0.0.1:5432 timed out after 30s; the socket is closed"), Why::Slow);
        assert_eq!(why("the server closed the connection"), Why::Other);
    }

    #[test]
    fn errors_of_the_connection_have_no_code() {
        assert_eq!(code("ERROR 42P01: relation \"x\" does not exist"), Some("42P01"));
        assert_eq!(code("the server closed the connection"), None);
        assert_eq!(code("the server closed the connection: FATAL 57P01: terminating connection due to administrator command"), None);
        assert_eq!(code("could not receive on tcp://127.0.0.1:5432: Connection reset by peer (os error 104)"), None);
    }

    #[test]
    fn bytes_are_read_in_both_formats() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(bytea(&format!("\\x{}", hex::encode(&all))), Some(all));
        assert_eq!(bytea(r"a\\x41\000\377\134"), Some(b"a\\x41\x00\xff\\".to_vec()));
        assert_eq!((bytea(r"\x"), bytea("")), (Some(vec![]), Some(vec![])));
        for bad in [r"\x4", r"\xzz", r"a\", r"\400", r"\08"] {
            assert_eq!(bytea(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_shadowlang_code_loads() {
        let c = compiled().unwrap();
        assert!(!c.connect.is_empty() && !c.run.is_empty());
    }
}
