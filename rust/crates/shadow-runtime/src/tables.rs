//! Typed tables: row shapes and the migration edges between them (which the SQL engine,
//! shadow-db, migrates along on swap), and the in-memory tables `shadow test` and
//! `shadow run` use. A server keeps its tables in a SQL database (shadow-db).

use crate::atomic::Transaction;
use crate::cells::Cell;
use crate::eval::{Defs, Error, check_data, rt_error};
use crate::plan::Col;
use crate::rules::{Gone, Is, OnDelete, Referring, Rule, follow, in_use, rules_of};
use crate::value::*;
use shadow_core::ast::{Def, TableDef, Type};
use shadow_core::hash::{hash_of, sha256_hex, short_hash};
use shadow_store::ObjectStore;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::ops::Deref;
use std::sync::{Arc, Mutex};

/// Wait for a future from synchronous code: on a runtime's blocking thread, or with no runtime at all.
/// With none, a small runtime of its own drives it, so sockets and timers work there too.
#[cfg(not(target_family = "wasm"))]
pub fn block_on<F: Future>(f: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| h.block_on(f)),
        Ok(_) => futures::executor::block_on(f),
        Err(_) => fallback().block_on(f),
    }
}

/// WebAssembly has one thread and its tables in memory: nothing it waits for is ever pending.
#[cfg(target_family = "wasm")]
pub fn block_on<F: Future>(f: F) -> F::Output {
    futures::executor::block_on(f)
}

#[cfg(not(target_family = "wasm"))]
fn fallback() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("shadow-block-on")
            .enable_all()
            .build()
            .expect("a runtime for waiting outside one")
    })
}

/// The tag a row shape is stored under: a plain named type's hash, otherwise the hash of the type.
pub fn row_tag(t: &Type) -> String {
    match t {
        Type::Named { h, args } if args.as_ref().is_none_or(|a| a.is_empty()) => h.clone(),
        other => hash_of(&serde_json::to_value(other).unwrap_or_default()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub fn_: String,
}

/// The `fn` of an edge between two tags of one shape: rows pass along it unchanged.
pub const IDENTITY: &str = "=";

/// The migration edges a table definition declares: `up` from each old shape, `down` back to it.
/// Also identity edges into each of its shapes from the other tags that name it: aliases
/// written by `shadow store rehash`, and the tag of an unnamed type with no hashes inside
/// (`Text`, `List<Text>`) in the other hash versions. [`table_edges`] adds the other versions'
/// tags of every shape, which take the code store to work out.
pub fn def_edges(d: &TableDef) -> Vec<Edge> {
    let mut out = Vec::new();
    for m in d.from.iter().flatten() {
        out.push(Edge { from: row_tag(&m.from), to: row_tag(&m.to), fn_: m.up.clone() });
        if let Some(down) = &m.down {
            out.push(Edge { from: row_tag(&m.to), to: row_tag(&m.from), fn_: down.clone() });
        }
    }
    for (old, new) in d.aliases.iter().flatten() {
        out.push(Edge { from: old.clone(), to: new.clone(), fn_: IDENTITY.into() });
    }
    let shapes = std::iter::once(&d.row).chain(d.from.iter().flatten().flat_map(|m| [&m.from, &m.to]));
    for t in shapes {
        let tag = row_tag(t);
        for other in other_version_tags(t) {
            if other != tag && !out.iter().any(|e| e.from == other && e.to == tag) {
                out.push(Edge { from: other, to: tag.clone(), fn_: IDENTITY.into() });
            }
        }
    }
    out
}

/// Every row shape a table definition names: its row and each migration's two ends.
pub fn def_shapes(d: &TableDef) -> impl Iterator<Item = &Type> {
    std::iter::once(&d.row).chain(d.from.iter().flatten().flat_map(|m| [&m.from, &m.to]))
}

/// Identity edges into `d`'s shapes from their tags in other hash versions.
fn version_edges(d: &TableDef, out: &mut Vec<Edge>, tags_of: &mut dyn FnMut(&Type) -> Vec<String>) {
    for t in def_shapes(d) {
        let tag = row_tag(t);
        for other in tags_of(t) {
            if other != tag && !out.iter().any(|e| e.from == other && e.to == tag) {
                out.push(Edge { from: other, to: tag.clone(), fn_: IDENTITY.into() });
            }
        }
    }
}

/// [`def_edges`], plus identity edges from each shape's tags in the other hash versions this
/// build reads, as `defs` works them out from the code store ([`Defs::shape_tags`]): so code
/// loaded fresh in sh2 reads the rows the same code wrote when it was loaded in sh1.
pub fn table_edges(defs: &dyn Defs, d: &TableDef) -> Vec<Edge> {
    let mut out = def_edges(d);
    version_edges(d, &mut out, &mut |t| defs.shape_tags(t));
    out
}

/// [`table_edges`] from async code, with the code store at hand.
pub async fn table_edges_in(code: &Arc<dyn ObjectStore>, d: &TableDef) -> Vec<Edge> {
    let mut found = Vec::new();
    for t in def_shapes(d) {
        found.push(shadow_codebase::rehash::shape_tags(code.clone(), t).await);
    }
    let mut out = def_edges(d);
    let mut it = found.into_iter();
    version_edges(d, &mut out, &mut |_| it.next().unwrap_or_default());
    out
}

/// An unnamed row type's tag in every other hash version this build reads.
fn other_version_tags(t: &Type) -> Vec<String> {
    if matches!(t, Type::Named { args, .. } if args.as_ref().is_none_or(|a| a.is_empty())) {
        return vec![];
    }
    let json = serde_json::to_value(t).unwrap_or_default();
    let cur = shadow_core::hash::write_version();
    shadow_core::hash::VERSIONS
        .iter()
        .filter(|v| v.name != cur.name && v.status != shadow_core::hash::Status::Refused)
        .filter_map(|v| shadow_core::hash::try_hash_with(v, &json).ok())
        .collect()
}

/// Shortest chain of migrations from one shape to another, or None.
pub fn find_path(edges: &[Edge], from: &str, to: &str) -> Option<Vec<Edge>> {
    if from == to {
        return Some(vec![]);
    }
    let mut prev: HashMap<String, Edge> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::from([from.to_string()]);
    let mut queue: VecDeque<String> = VecDeque::from([from.to_string()]);
    while let Some(at) = queue.pop_front() {
        for e in edges {
            if e.from != at || seen.contains(&e.to) {
                continue;
            }
            seen.insert(e.to.clone());
            prev.insert(e.to.clone(), e.clone());
            if e.to == to {
                let mut path = Vec::new();
                let mut n = to.to_string();
                while n != from {
                    let e = prev[&n].clone();
                    n = e.from.clone();
                    path.insert(0, e);
                }
                return Some(path);
            }
            queue.push_back(e.to.clone());
        }
    }
    None
}

/// File-safe, case-safe key names: lowercase ASCII stays, everything else is %-escaped.
pub fn key_name(k: &Value) -> Option<String> {
    match k {
        Value::Int(n) => Some(format!("i{n}")),
        Value::Text(s) => {
            let mut enc = String::new();
            for c in s.chars() {
                if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '~' | '-') {
                    enc.push(c);
                } else if c.is_ascii_alphanumeric() || matches!(c, '!' | '*' | '\'' | '(' | ')') {
                    // encodeURIComponent leaves these alone; escape them by hand
                    enc.push_str(&format!("%{:02x}", c as u32));
                } else {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        enc.push_str(&format!("%{b:02x}"));
                    }
                }
            }
            // Long keys would break file-name limits on some stores; the body keeps the real key.
            Some(if enc.len() <= 120 { format!("k{enc}") } else { format!("h{}", &sha256_hex(s)[..40]) })
        }
        _ => None,
    }
}

fn storable(v: &Value, wher: &str) -> Result<(), Error> {
    match v {
        Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Text(_) | Value::Json(_) | Value::Bytes(_) => Ok(()),
        Value::List(xs) => xs.iter().try_for_each(|x| storable(x, wher)),
        Value::Rec(f) => f.values().try_for_each(|x| storable(x, wher)),
        Value::Ctor(c) => c.a.iter().try_for_each(|x| storable(x, wher)),
        other => {
            let what = match other.bare() {
                Value::Clo(_) | Value::Fn(_) | Value::Builtin(_) => "function".to_string(),
                Value::Obj(_) => other.tag().unwrap_or("undefined").to_string(),
                o => to_json(o).get("$").and_then(|t| t.as_str()).unwrap_or("undefined").to_string(),
            };
            Err(rt_error("runtime", format!("{wher}: a {what} cannot be stored in a table")))
        }
    }
}

/// Whether a text in `v` has a NUL character in it.
pub fn has_nul(v: &Value) -> bool {
    use serde_json::Value as J;
    fn json(j: &J) -> bool {
        match j {
            J::String(s) => s.contains('\0'),
            J::Array(xs) => xs.iter().any(json),
            J::Object(m) => m.iter().any(|(k, x)| k.contains('\0') || json(x)),
            _ => false,
        }
    }
    match v {
        Value::Text(s) => s.contains('\0'),
        Value::Json(j) => json(j),
        Value::List(xs) => xs.iter().any(has_nul),
        Value::Rec(f) => f.values().any(has_nul),
        Value::Ctor(c) => c.a.iter().any(has_nul),
        _ => false,
    }
}

/// Refuse a row, or its key, with a NUL character in a text. Postgres has no such text, so no table
/// takes one: what a program can store doesn't depend on the database under it.
pub fn check_texts(table: &str, key: &Value, row: &Value) -> Result<(), Error> {
    let part = if has_nul(key) {
        "the key"
    } else if has_nul(row) {
        "a text in the row"
    } else {
        return Ok(());
    };
    Err(rt_error("runtime", format!("table {table}: {part} has a NUL character (\\u{{0}}) in it, which a database can't store")))
}

/// Check that a value can be kept in a table: it holds no functions.
pub fn check_storable(v: &Value, wher: &str) -> Result<(), Error> {
    storable(v, wher)
}

/// The rows of a table by key (an Int key as `Value::Int`, a Text key as `Value::Text`).
type TableRows = Vec<(Value, Value)>;

/// What a table holds: rows, all of one version of it.
#[derive(Clone)]
struct Held {
    of: Arc<TableDef>,
    rows: TableRows,
}

impl Held {
    /// Whether its rows are what code with this version of the table takes them for.
    fn fits(&self, d: &TableDef) -> bool {
        let of = &*self.of;
        std::ptr::eq(of, d) || of.key == d.key && (of.row == d.row || row_tag(&of.row) == row_tag(&d.row))
    }
}

/// What each table holds, by its name. A copy shares each table's rows until one of the two changes them.
type Rows = HashMap<String, Arc<Held>>;

/// The rows of a table for code with this version of it. Those of another version are refused:
/// that code would take them for what they are not. A table without rows can be any version.
fn rows_of<'a>(rows: &'a Rows, d: &TableDef) -> Result<&'a [(Value, Value)], Error> {
    let Some(held) = rows.get(&d.name).filter(|held| !held.rows.is_empty()) else { return Ok(&[]) };
    if held.fits(d) {
        return Ok(&held.rows);
    }
    let other_keys = held.of.key != d.key;
    let said = |t: &TableDef| match t.key {
        Type::Int if other_keys => "Int keys".into(),
        _ if other_keys => "Text keys".into(),
        _ => format!("rows as {}", short_hash(&row_tag(&t.row))),
    };
    let (has, uses) = (said(&held.of), said(d));
    Err(rt_error("runtime", format!("table {} has {has}, and this code uses {uses}: one of the two is on an older version of the table", d.name)))
}

/// Tables in memory, for `shadow test` and `shadow run`: each run starts empty, and rows are
/// kept in the shape the running code uses (there is nothing older to migrate).
pub struct MemTables {
    defs: Arc<dyn Defs>,
    rows: Mutex<Rows>,
    rules: Mutex<Rules>,
}

/// The rules of the tables that a run has used so far. No other table has rows.
#[derive(Default)]
struct Rules {
    /// Of each table that has some, by its hash.
    of: HashMap<String, Arc<[Rule]>>,
    /// The references to a table, by its name.
    to: HashMap<String, Vec<Reference>>,
}

/// The table that has a reference, as the version with it declares it, and the rule that is one.
type Reference = (Arc<TableDef>, Rule);

/// The rows that a delete goes through, with the references to each table.
struct Deletes<'a> {
    rows: &'a mut Rows,
    to: &'a HashMap<String, Vec<Reference>>,
}

impl Deletes<'_> {
    /// The rows of the table with a reference, and which of them have one of these keys.
    fn those(&mut self, (table, rule): &Reference, keys: &[Cell]) -> Option<(&mut TableRows, impl Fn(&Value) -> bool)> {
        let keys: BTreeSet<Cell> = keys.iter().cloned().collect();
        let has = move |row: &Value| rule.cells(row).is_some_and(|c| c.iter().any(|c| keys.contains(c)));
        let held = self.rows.get_mut(&table.name).filter(|held| held.fits(table) && held.rows.iter().any(|(_, row)| has(row)))?;
        Some((&mut Arc::make_mut(held).rows, has))
    }
}

impl Referring for Deletes<'_> {
    type Reference = Reference;
    fn to(&mut self, table: &str) -> Result<Vec<(OnDelete, Reference)>, Error> {
        let to = self.to.get(table).into_iter().flatten();
        Ok(to.filter_map(|r| Some((r.1.to.as_ref()?.on_delete, r.clone()))).collect())
    }
    fn delete(&mut self, by: &Reference, keys: &[Cell]) -> Result<Gone, Error> {
        let mut gone = vec![];
        if let Some((rows, has)) = self.those(by, keys) {
            gone = rows.extract_if(.., |(_, row)| has(row)).map(|(k, _)| key_cell(&k)).collect();
        }
        Ok((by.0.name.clone(), gone))
    }
    fn clear(&mut self, by: &Reference, keys: &[Cell]) -> Result<(), Error> {
        let field = by.1.fields().concat();
        if let Some((rows, has)) = self.those(by, keys) {
            for (_, row) in rows.iter_mut().filter(|(_, row)| has(row)) {
                if let Value::Rec(r) = row {
                    Arc::make_mut(r).insert(field.clone(), Value::none());
                }
            }
        }
        Ok(())
    }
    fn check(&mut self, by: &Reference, keys: &[Cell]) -> Result<(), Error> {
        self.those(by, keys).map_or(Ok(()), |_| Err(in_use(&by.0.name, by.1.fields())))
    }
}

/// A key as a column has it.
fn key_cell(key: &Value) -> Cell {
    crate::plan::cell(key, &Value::Unit, &Col::Key)
}

/// A table as the running code declares it, with the rules that its rows keep.
struct Table {
    def: Arc<TableDef>,
    rules: Arc<[Rule]>,
}

impl Deref for Table {
    type Target = TableDef;
    fn deref(&self) -> &TableDef {
        &self.def
    }
}

/// A transaction on tables in memory. Only one run uses them, so nothing gets in its way.
struct MemTransaction {
    tables: Arc<MemTables>,
    /// The rows when it began, and at the start of each of its parts running now.
    before: Vec<Rows>,
}

impl Transaction for MemTransaction {
    fn perform(&mut self, op: &str, args: &[Value]) -> Result<Value, Error> {
        self.tables.perform(op, args)
    }
    fn save(&mut self, part: usize) -> Result<(), Error> {
        self.before.truncate(part);
        self.before.push(self.tables.rows.lock().unwrap().clone());
        Ok(())
    }
    fn end(&mut self, part: usize, undo: bool) -> Result<(), Error> {
        self.before.truncate(part + 1);
        let before = self.before.pop();
        if let Some(b) = before.filter(|_| undo) {
            *self.tables.rows.lock().unwrap() = b;
        }
        Ok(())
    }
    fn commit(mut self: Box<Self>) -> Result<(), Error> {
        self.before.clear();
        Ok(())
    }
}

impl Drop for MemTransaction {
    fn drop(&mut self) {
        if !self.before.is_empty() {
            *self.tables.rows.lock().unwrap() = self.before.swap_remove(0);
        }
    }
}

impl MemTables {
    pub fn new(defs: Arc<dyn Defs>) -> MemTables {
        MemTables { defs, rows: Mutex::default(), rules: Mutex::default() }
    }

    pub fn begin(self: Arc<Self>) -> Box<dyn Transaction> {
        let before = vec![self.rows.lock().unwrap().clone()];
        Box::new(MemTransaction { tables: self, before })
    }

    fn table(&self, t: &Value) -> Result<Table, Error> {
        let Value::Fn(f) = t else { return Err(rt_error("runtime", "expected a table")) };
        let d = self.defs.get(&f.h)?;
        let Def::Table(td) = &*d else { return Err(rt_error("runtime", format!("{} is not a table", short_hash(&f.h)))) };
        Ok(Table { def: td.clone(), rules: if td.rules.is_empty() { Arc::default() } else { self.rules(&f.h, td)? } })
    }

    fn rules(&self, h: &str, table: &Arc<TableDef>) -> Result<Arc<[Rule]>, Error> {
        if let Some(rules) = self.rules.lock().unwrap().of.get(h) {
            return Ok(rules.clone());
        }
        let rules: Arc<[Rule]> = rules_of(&self.defs, h)?.into();
        let mut all = self.rules.lock().unwrap();
        for rule in rules.iter() {
            if let Some(to) = &rule.to {
                all.to.entry(to.table.clone()).or_default().push((table.clone(), rule.clone()));
            }
        }
        all.of.insert(h.into(), rules.clone());
        Ok(rules)
    }

    fn key(d: &TableDef, k: &Value) -> Result<Value, Error> {
        let ok = match d.key {
            Type::Int => matches!(k, Value::Int(_)),
            _ => matches!(k, Value::Text(_)),
        };
        if !ok {
            return Err(rt_error("runtime", format!("bad key for table {}", d.name)));
        }
        Ok(k.clone())
    }

    fn get(&self, d: &TableDef, k: &Value) -> Result<Value, Error> {
        let rows = self.rows.lock().unwrap();
        Ok(Value::opt(rows_of(&rows, d)?.iter().find(|(x, _)| value_equals(x, k)).map(|(_, v)| v.clone())))
    }

    /// Put (Some) or delete (None) one row.
    fn set(&self, d: &Table, k: &Value, v: Option<&Value>) -> Result<(), Error> {
        let Some(v) = v else { return self.delete(d, k) };
        check_data(v, "a row")?;
        storable(v, &format!("table {}", d.name))?;
        check_texts(&d.name, k, v)?;
        let mut rows = self.rows.lock().unwrap();
        let has = |table: &str, key: &Cell| rows.get(table).is_some_and(|t| t.rows.iter().any(|(k, _)| key_cell(k) == *key));
        let t = rows_of(&rows, d)?;
        for rule in d.rules.iter().filter(|r| r.is == Is::Unique) {
            let Some(cells) = rule.cells(v) else { continue };
            if t.iter().any(|(x, row)| rule.cells(row).as_ref() == Some(&cells) && !value_equals(x, k)) {
                return Err(rule.broken(&d.name));
            }
        }
        for (rule, to) in d.rules.iter().filter_map(|r| Some((r, r.to.as_ref()?))) {
            let Some(key) = rule.cells(v).and_then(|mut c| c.pop()) else { continue };
            // A row can be the one that it refers to.
            let itself = to.table == d.name && key == key_cell(k);
            if !itself && !has(&to.table, &key) {
                return Err(rule.broken(&d.name));
            }
        }
        let held = rows.entry(d.name.clone()).or_insert_with(|| Arc::new(Held { of: d.def.clone(), rows: vec![] }));
        let held = Arc::make_mut(held);
        if held.rows.is_empty() {
            held.of = d.def.clone();
        }
        match held.rows.iter_mut().find(|(x, _)| value_equals(x, k)) {
            Some((_, row)) => *row = v.clone(),
            None => held.rows.push((k.clone(), v.clone())),
        }
        Ok(())
    }

    fn delete(&self, d: &Table, k: &Value) -> Result<(), Error> {
        let mut rows = self.rows.lock().unwrap();
        let Some(at) = rows_of(&rows, d)?.iter().position(|(x, _)| value_equals(x, k)) else { return Ok(()) };
        let to = &self.rules.lock().unwrap().to;
        let before = to.contains_key(&d.name).then(|| rows.clone());
        if let Some(held) = rows.get_mut(&d.name) {
            Arc::make_mut(held).rows.remove(at);
        }
        let Some(before) = before else { return Ok(()) };
        let done = follow(&mut Deletes { rows: &mut rows, to }, (d.name.clone(), vec![key_cell(k)]));
        if done.is_err() {
            *rows = before;
        }
        done
    }

    /// Every row, in key order.
    fn all(&self, d: &TableDef) -> Result<TableRows, Error> {
        let mut out = rows_of(&self.rows.lock().unwrap(), d)?.to_vec();
        out.sort_by(|a, b| match (&a.0, &b.0) {
            (Value::Int(x), Value::Int(y)) => x.cmp(y),
            (Value::Text(x), Value::Text(y)) => crate::value::text_cmp(x, y),
            _ => std::cmp::Ordering::Equal,
        });
        Ok(out)
    }

    /// Db.write: every change's check, then every write (nothing else runs in between).
    fn write_all(&self, changes: &Value) -> Result<Value, Error> {
        let changes = changes.as_list().unwrap_or_default();
        let part = |c: &Value, i: usize| c.as_list().and_then(|l| l.get(i)).cloned().unwrap_or_default();
        let mut todo = Vec::with_capacity(changes.len());
        for c in changes {
            let d = self.table(&part(c, 0))?;
            let k = Self::key(&d, &part(c, 1))?;
            let expect = part(c, 2);
            if !matches!(expect, Value::Unit) && !value_equals(&self.get(&d, &k)?, &expect) {
                return Ok(Value::Bool(false));
            }
            todo.push((d, k, part(c, 3)));
        }
        let before = self.rows.lock().unwrap().clone();
        let done = todo.iter().try_for_each(|(d, k, then)| match then {
            Value::Ctor(n) => self.set(d, k, n.a.first()),
            _ => Ok(()),
        });
        if done.is_err() {
            *self.rows.lock().unwrap() = before;
        }
        done.map(|_| Value::Bool(true))
    }

    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Table.write" {
            return self.write_all(args.first().unwrap_or(&Value::Unit));
        }
        let d = self.table(args.first().unwrap_or(&Value::Unit))?;
        let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
        match op {
            "Table.get" => self.get(&d, &Self::key(&d, &arg(1))?),
            "Table.getMany" => match args.get(1) {
                Some(Value::List(ks)) => Ok(Value::list(ks.iter().map(|k| self.get(&d, &Self::key(&d, k)?)).collect::<Result<_, _>>()?)),
                _ => Err(rt_error("runtime", "Table.getMany takes a list of keys")),
            },
            "Table.put" => {
                self.set(&d, &Self::key(&d, &arg(1))?, Some(&arg(2)))?;
                Ok(Value::Unit)
            }
            "Table.insert" => {
                let k = Self::key(&d, &arg(1))?;
                if self.get(&d, &k)?.is_ctor("Some") {
                    return Ok(Value::Bool(false));
                }
                self.set(&d, &k, Some(&arg(2)))?;
                Ok(Value::Bool(true))
            }
            "Table.delete" => {
                self.set(&d, &Self::key(&d, &arg(1))?, None)?;
                Ok(Value::Unit)
            }
            "Table.swap" => {
                let k = Self::key(&d, &arg(1))?;
                if !value_equals(&self.get(&d, &k)?, &arg(2)) {
                    return Ok(Value::Bool(false));
                }
                match arg(3) {
                    Value::Ctor(n) if &*n.c == "Some" => self.set(&d, &k, n.a.first())?,
                    _ => self.set(&d, &k, None)?,
                }
                Ok(Value::Bool(true))
            }
            "Table.keys" => Ok(Value::list(self.all(&d)?.into_iter().map(|r| r.0).collect())),
            "Table.rows" => Ok(Value::list(self.all(&d)?.into_iter().map(|r| r.1).collect())),
            "Table.count" => Ok(Value::Int(rows_of(&self.rows.lock().unwrap(), &d)?.len() as i64)),
            "Table.query" | "Table.queryCount" => {
                let plan = crate::plan::check(&crate::value::plain_json(&arg(1)), &*self.defs, &d)?;
                let rows = self.all(&d)?;
                let get = |r: &(Value, Value), c: &crate::plan::Col| crate::plan::cell(&r.0, &r.1, c);
                if op == "Table.queryCount" {
                    return Ok(Value::Int(crate::plan::count(&plan, &rows, &get) as i64));
                }
                Ok(Value::list(crate::plan::run(&plan, rows, &get).into_iter().map(|(k, v)| crate::plan::table_row(k, v)).collect()))
            }
            _ => Err(rt_error("runtime", format!("unknown table operation {op}"))),
        }
    }
}
