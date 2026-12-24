//! Promotion and rollback checks for typed tables: can the version about to be
//! served read every row an environment holds?

use crate::eval::Defs;
use crate::grown::{Find, Member, Renamed, Way, between, grown_edges, new_values, renamed, renames_missing, unsaid_constructors};
use crate::handlers::FrozenDefs;
use crate::rules::{Is, OnDelete, Rule, To, listed, rules_of};
use crate::tables::{Edge, find_path, row_tag, table_edges_in};
use crate::turns::Turns;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use shadow_codebase::{Codebase, NsMap, TableNames, libs_of};
use shadow_core::ast::{Def, TableDef, Type, plain_name};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_lang::core::{direct_deps, sql_name};
use shadow_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

/// What starts the names of tables that SQLite and the engine keep for themselves.
const KEPT: [&str; 2] = ["sqlite_", "_shadow"];

/// The longest name of a table or a column. Postgres cuts off what comes after it.
const LONGEST: usize = 63;

fn store_err(e: impl std::fmt::Display) -> Box<ShadowError> {
    Box::new(ShadowError::simple("store", e.to_string()))
}

/// What a promotion or rollback does to one table, as shown in evidence.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TableEvidence {
    /// The name the table was made with: its rows are kept under it, and grants name it.
    pub name: String,
    /// What the new version calls it, if that is another name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub called: Option<String>,
    /// Row shape the new version reads and writes.
    pub row: String,
    /// Row shape the version served now uses, when it uses this table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub served: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub served_name: Option<String>,
    /// Shapes rows in this environment were written with.
    pub shapes: Vec<String>,
    /// The version served now could not read rows the new version writes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_way: Option<bool>,
    /// If that is only so for rows with one of these constructors, which are new.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nothing_for: Vec<String>,
    /// Fields of the new version's row that the one served now has none of, and those that have
    /// another type in it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub adds: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<String>,
    /// Fields of the row served now that the new version's has none of. The database keeps them
    /// for as long as the environment can go back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drops: Vec<String>,
    /// Fields and constructors that have another name in the new version, at any depth.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub renamed: Vec<Renamed>,
    /// The constructors that a value of a row can have since the new version, each with the field
    /// it is in: `state.Late`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub new_values: Vec<String>,
    /// The version served now doesn't use this table, and the database has it from before: the
    /// new version finds the rows it held then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub back: Option<bool>,
    /// The rules that the new version has for it and the one served now doesn't, and the other way
    /// round.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<RuleChange>,
}

/// A rule that a table gets with a change of version, or loses.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RuleChange {
    pub rule: Is,
    /// The fields it is on, as code writes them.
    pub fields: Vec<String>,
    /// Of a reference. The table goes by what the new version calls it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<To>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

/// What a change of version means for an environment's tables.
pub struct TableCheck {
    pub tables: Vec<TableEvidence>,
    /// Tables in the database that the version served now uses and the new one doesn't, by the
    /// names they were made with. Nothing removes their rows.
    pub left: Vec<String>,
    pub blocked: Vec<String>,
}

/// The fields of a row type, if it is a record that code reads by field.
fn fields(cb: &Codebase, row: &Type) -> Vec<(String, Type)> {
    let Type::Named { h, .. } = row else { return vec![] };
    match cb.try_def(h).as_deref() {
        Some(Def::Type(t)) if t.opaque.is_none() => t.record.clone().unwrap_or_default(),
        _ => vec![],
    }
}

/// The fields that the first of these has and the second doesn't.
fn not_in<'a>(a: &'a [(String, Type)], b: &'a [(String, Type)]) -> impl Iterator<Item = &'a (String, Type)> {
    a.iter().filter(|(f, _)| b.iter().all(|(g, _)| g != f))
}

/// The fields that both have, with their two types if those differ.
fn retyped<'a>(a: &'a [(String, Type)], b: &'a [(String, Type)]) -> impl Iterator<Item = (&'a String, &'a Type, &'a Type)> {
    a.iter().filter_map(|(f, t)| b.iter().find(|(g, u)| g == f && u != t).map(|(_, u)| (f, t, u)))
}

/// The fields whose names differ only in case, which are one column to SQLite.
fn alike(fields: &[(String, Type)]) -> Vec<(&str, &str)> {
    let mut first = HashMap::new();
    let twice = |f| Some((*first.entry(str::to_ascii_lowercase(f)).or_insert(f), f)).filter(|(a, b)| a != b);
    fields.iter().map(|(f, _)| f.as_str()).filter_map(twice).collect()
}

/// Tables by name (sorted), each with every definition found.
type Tables = BTreeMap<String, Vec<(String, Arc<TableDef>)>>;

/// The tables reachable from these entry points.
pub async fn tables_in(cb: &mut Codebase, entries: &[String]) -> Result<Tables> {
    let mut out = Tables::new();
    for h in cb.closure(entries).await? {
        let d = cb.def(&h);
        let Def::Table(t) = &*d else { continue };
        let list = out.entry(t.name.clone()).or_default();
        if !list.iter().any(|(x, _)| *x == h) {
            list.push((h.clone(), t.clone()));
        }
    }
    Ok(out)
}

/// The edges between two shapes that need no migration ([`crate::grown`]), if none of `edges` lead
/// from the one to the other.
async fn grown_in(cb: &mut Codebase, edges: &[Edge], from: &Type, to: &Type) -> Result<Vec<Edge>> {
    if find_path(edges, &row_tag(from), &row_tag(to)).is_some() {
        return Ok(vec![]);
    }
    for t in [from, to] {
        if let Type::Named { h, .. } = t {
            // Without the code of an old shape, only a declared migration leads from it.
            if cb.preload([h]).await.is_err() {
                return Ok(vec![]);
            }
        }
    }
    Ok(grown_edges(&|h| cb.try_def(h), from, to).into_iter().flatten().collect())
}

/// The rules of these tables, or what is wrong with them. Their code is loaded.
async fn rules_in(cb: &Codebase, with_rules: Vec<String>) -> Result<HashMap<String, std::result::Result<Vec<Rule>, String>>> {
    if with_rules.is_empty() {
        return Ok(HashMap::new());
    }
    let defs: Arc<dyn Defs> = FrozenDefs::of(cb);
    let mut turns = Turns::default();
    let mut out = HashMap::with_capacity(with_rules.len());
    for h in with_rules {
        let (defs, table) = (defs.clone(), h.clone());
        let rules = turns.run(move || rules_of(&defs, &table).map_err(|e| e.message())).await;
        out.insert(h, rules.map_err(|e| Box::new(ShadowError::simple("internal", e)))?);
    }
    Ok(out)
}

/// No rules for a table without any, and for one with some that this version can't read.
fn known<E>(rules: Option<&std::result::Result<Vec<Rule>, E>>) -> &[Rule] {
    rules.and_then(|r| r.as_ref().ok()).map_or(&[], Vec::as_slice)
}

fn rule_changes(has: &[Rule], had: &[Rule], names: &TableNames) -> Vec<RuleChange> {
    // The same fields can have other types: that is a change of the row.
    let only = |a: &[Rule], b: &[Rule], gone: bool| {
        let new = a.iter().filter(|r| !b.iter().any(|x| x.is == r.is && x.to == r.to && x.fields() == r.fields()));
        let to = |r: &Rule| r.to.as_ref().map(|to| To { table: names.called(&to.table), ..to.clone() });
        new.map(|r| RuleChange { rule: r.is, fields: r.fields(), to: to(r), gone }).collect::<Vec<_>>()
    };
    [only(has, had, false), only(had, has, true)].concat()
}

/// What a delete of rows does to those of other tables: by the name that a table was made with, the
/// names of those whose references to it say something other than that it can't be.
pub type GoesOn = BTreeMap<String, BTreeSet<(String, OnDelete)>>;

/// Where deletes go on to in the version `ns`.
pub async fn deletes_go_on(cb: &mut Codebase, ns: &NsMap) -> Result<GoesOn> {
    cb.load_for_checks(ns).await?;
    let kept: Vec<String> = libs_of(ns, cb).values().flat_map(|p| p.tables.iter().flatten().map(|(_, h)| h.clone()).collect::<Vec<_>>()).collect();
    cb.load_defs(kept.clone()).await?;
    let tables: Vec<String> = ns.values().cloned().chain(kept).filter(|h| cb.points_at_others(h)).collect();
    cb.preload(&tables).await?;
    let mut out = GoesOn::new();
    for (h, rules) in rules_in(cb, tables).await? {
        let d = cb.def(&h);
        let (Def::Table(t), Ok(rules)) = (&*d, rules) else { continue };
        for to in rules.into_iter().filter_map(|r| r.to).filter(|to| to.on_delete != OnDelete::Refuse && to.table != t.name) {
            out.entry(to.table).or_default().insert((t.name.clone(), to.on_delete));
        }
    }
    Ok(out)
}

/// The tables whose rows have another shape in the new version, and whether that is one way: the
/// served version could not read all the new ones back. For what a version is, see
/// [`check_tables`].
pub async fn moved_tables(cb: &mut Codebase, before: &[String], after: &[String]) -> Result<Vec<(String, bool)>> {
    if before.is_empty() {
        return Ok(vec![]);
    }
    let old = tables_in(cb, before).await?;
    let next = tables_in(cb, after).await?;
    let mut out = vec![];
    for (name, list) in &next {
        let Some(was) = old.get(name).and_then(|l| l.first()) else { continue };
        if list.len() != 1 {
            continue;
        }
        let (from, to) = (row_tag(&list[0].1.row), row_tag(&was.1.row));
        if from == to {
            continue;
        }
        let mut edges = table_edges_in(&cb.store, &list[0].1).await;
        edges.extend(table_edges_in(&cb.store, &was.1).await);
        edges.extend(grown_in(cb, &edges, &was.1.row, &list[0].1.row).await?);
        out.push((name.clone(), !all_go(&edges, &from, &to)));
    }
    Ok(out) // already sorted: BTreeMap order is the same as JavaScript's sort for table names
}

/// Whether edges lead from one shape to another for every row, whatever is in it.
fn all_go(edges: &[Edge], from: &str, to: &str) -> bool {
    find_path(edges, from, to).is_some_and(|way| way.iter().filter_map(|e| Way::read(&e.fn_)).all(|w| w.stops_at().is_empty()))
}

/// Where an environment's SQL engine says what its tables hold.
pub fn sql_state_key(env: &str) -> String {
    format!("data/{env}/sql/state")
}

pub struct SqlTable {
    pub shape: String,
    pub key: String,
}

/// What the last migration did to one table: a server going to a version brings its rows there.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Moved {
    pub table: String,
    pub from: Option<String>,
    pub to: String,
    pub rows: usize,
    /// Rows with fields this shape has no room for, kept for the way back.
    pub kept: usize,
    /// Rows that got such fields back.
    pub restored: usize,
}

/// What else a server did to a table for a version, such as an index that it made.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Did {
    pub table: String,
    pub what: String,
}

/// A version whose tables a server could not make: it goes on with the one before.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Failed {
    pub version: String,
    /// In names and counts, never with what is in a row: this can be kept where the code is. None:
    /// only the server's log says it.
    pub why: Option<String>,
    pub at: String,
}

pub struct SqlState {
    pub engine: String,
    pub tables: BTreeMap<String, SqlTable>,
    pub edges: BTreeMap<String, Vec<Edge>>,
    /// The version (its namespace) that the tables are at, and what bringing them there did.
    pub version: Option<String>,
    pub moved: Vec<Moved>,
    pub did: Vec<Did>,
    /// The version that a server tried since, and could not bring them to.
    pub failed: Option<Failed>,
    /// The version that a server is bringing them to, if that takes more than a moment.
    pub going: Option<String>,
    /// When a server said all this.
    pub at: String,
}

/// A part of the state. Without it, or with one from another build, there is nothing.
fn read<T: serde::de::DeserializeOwned + Default>(state: &Json, part: &str) -> T {
    state.get(part).and_then(|v| T::deserialize(v).ok()).unwrap_or_default()
}

pub async fn read_sql_state(store: &dyn ObjectStore, env: &str) -> Result<Option<SqlState>> {
    let Some(o) = store.get(&sql_state_key(env)).await.map_err(store_err)? else { return Ok(None) };
    let Ok(j) = serde_json::from_str::<Json>(&o.body) else { return Ok(None) };
    let Some(tables) = j.get("tables").filter(|t| !t.is_null() && t.as_bool() != Some(false)) else { return Ok(None) };
    let s = |v: Option<&Json>| v.and_then(Json::as_str).unwrap_or("").to_string();
    let text = |k: &str| j.get(k).and_then(Json::as_str).map(str::to_string);
    let mut out = SqlState {
        engine: s(j.get("engine")),
        tables: BTreeMap::new(),
        edges: BTreeMap::new(),
        version: text("version"),
        moved: read(&j, "moved"),
        did: read(&j, "did"),
        failed: read(&j, "failed"),
        going: text("going"),
        at: s(j.get("at")),
    };
    for (name, t) in tables.as_object().into_iter().flatten() {
        out.tables.insert(name.clone(), SqlTable { shape: s(t.get("shape")), key: s(t.get("key")) });
    }
    for (name, list) in j.get("edges").and_then(Json::as_object).into_iter().flatten() {
        let edges = list.as_array().into_iter().flatten().map(|e| Edge { from: s(e.get("from")), to: s(e.get("to")), fn_: s(e.get("fn")) }).collect();
        out.edges.insert(name.clone(), edges);
    }
    Ok(Some(out))
}

fn lower(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[derive(Clone, Copy)]
pub enum CheckKind<'a> {
    Promote,
    /// A version that somebody is still writing, for a database of its own.
    Draft(&'a Draft),
    Rollback,
}

/// What a draft is checked with, beside its code.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    /// The version that it changes. What only an earlier draft had can't be named to migrate from.
    pub of: String,
    /// The rows in each table of its database, counted up to [`Draft::MANY`]. A table without any
    /// needs no migration to become another.
    pub rows: BTreeMap<String, usize>,
}

impl Draft {
    pub const MANY: usize = 100;
}

/// Always a way on: the rows of a draft's database are there to try it with.
const START_EMPTY: &str = "start with an empty database: `shadow dev --empty`";

/// Check that the version about to be served can read every row this environment holds.
/// Rollback refuses a version that has no way back to it; promote needs `one_way` acknowledged for
/// one that leaves none, or none for some rows. A version is
/// its entry points with its [`Codebase::with_named_tables`]. `name_of` says what a type is called,
/// and what a definition of the new version is.
///
/// What is in the way is said first, and after a full stop how to get past it.
#[allow(clippy::too_many_arguments)]
pub async fn check_tables(
    cb: &mut Codebase,
    store: &dyn ObjectStore,
    env: &str,
    before: &[String],
    after: &[String],
    kind: CheckKind<'_>,
    one_way: bool,
    name_of: &(dyn Fn(&str) -> Option<String> + Sync),
    names: &TableNames,
) -> Result<TableCheck> {
    let show = |tag: &str| match name_of(tag) {
        Some(n) => format!("{n} ({})", short_hash(tag)),
        None => short_hash(tag),
    };
    let old = if before.is_empty() { BTreeMap::new() } else { tables_in(cb, before).await? };
    let next = tables_in(cb, after).await?;
    let forward = !matches!(kind, CheckKind::Rollback);
    let moved = if forward { moved_tables(cb, before, after).await? } else { vec![] };
    let ways: Vec<String> = moved.into_iter().filter(|(_, one_way)| *one_way).map(|(table, _)| table).collect();
    let mut tables = vec![];
    let mut blocked = vec![];
    // Tables migrate when a server swaps versions, so the database holds exactly one shape
    // per table, which its engine reports here. None: no server has kept tables yet.
    let sql = read_sql_state(store, env).await?;
    let held = |made: &String| sql.as_ref().is_some_and(|s| s.tables.contains_key(made));
    // An app's own table can have the name that a library's gets there (`acme_accounts_users`).
    // SQLite doesn't tell `user` from `User`; a database that has both does.
    let mut in_sql: BTreeMap<String, &String> = BTreeMap::new();
    for made in next.keys().chain(sql.iter().flat_map(|s| s.tables.keys())) {
        let name = sql_name(made);
        let of = *in_sql.entry(name.to_ascii_lowercase()).or_insert(made);
        let same = sql_name(of) == name;
        if of == made || !same && (!forward || held(of) && held(made)) {
            continue;
        }
        let would_be = if same { format!("both be `{name}` in the database") } else { "be one table in SQLite, which ignores the case of a name".into() };
        blocked.push(format!(
            "tables {} and {} would {would_be}. Keep the rows of one of them in a table of another name",
            names.called(of),
            names.called(made)
        ));
    }
    let with_rules = [&next, &old].into_iter().flat_map(|t| t.values().flatten()).filter(|(_, t)| !t.rules.is_empty());
    let rules = rules_in(cb, with_rules.map(|(h, _)| h.clone()).collect()).await?;
    let rules_of = |t: Option<&(String, Arc<TableDef>)>| t.and_then(|(h, _)| rules.get(h));
    if forward {
        blocked.extend(next.values().flatten().filter_map(|t| rules_of(Some(t))?.as_ref().err().cloned()));
        for (h, t) in next.values().flatten() {
            let gone = known(rules.get(h)).iter().filter_map(|r| r.to.as_ref()).filter(|to| !next.contains_key(&to.table));
            blocked.extend(gone.map(|to| {
                format!(
                    "table {}: it refers to the table {}, which this version doesn't have. Bring that back, or take the rule away",
                    names.called(&t.name),
                    to.table
                )
            }));
        }
    }
    for (made, list) in &next {
        // People know a table by what it is called, the database by the name it was made with.
        let name = names.called(made);
        let called = names.of(made);
        if forward && called.len() > 1 {
            let again = called.iter().find(|n| *n == made).unwrap_or(&called[0]);
            blocked.push(format!(
                "table {name}: {} are names of one table here, so what one writes the others read. Save the one that should be a new, empty table again (`shadow view {again} | shadow save -`), or delete the one that isn't used",
                called.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(" and ")
            ));
            continue;
        }
        if list.len() > 1 {
            blocked.push(behind(cb, after, &name, list, name_of).await?);
            continue;
        }
        let there = sql_name(made);
        let kept = KEPT.iter().find(|k| there.to_ascii_lowercase().starts_with(*k));
        if let Some(kept) = kept.filter(|_| forward && !held(made)) {
            blocked.push(format!(
                "table {name}: `{there}` can't be its name in the database, which keeps those that start with `{kept}` for itself. Save it under another name"
            ));
            continue;
        }
        if there.len() > LONGEST && forward && !held(made) {
            blocked.push(format!(
                "table {name}: its name in the database would have {} letters, and Postgres takes {LONGEST} at most. Save it under a shorter name",
                there.len()
            ));
            continue;
        }
        let (shapes, held_edges, key_kind) = match &sql {
            Some(s) => {
                let t = s.tables.get(made).filter(|_| !matches!(kind, CheckKind::Draft(d) if d.rows.get(made) == Some(&0)));
                (t.map(|t| vec![t.shape.clone()]).unwrap_or_default(), s.edges.get(made).cloned().unwrap_or_default(), t.map(|t| t.key.clone()))
            }
            None => (vec![], vec![], None),
        };
        let d = &list[0].1;
        let tag = row_tag(&d.row);
        let was = old.get(made).and_then(|l| l.first()).map(|x| x.1.clone());
        // A shape's tags in other hash versions count as that shape: rows the same code wrote
        // when it was loaded in sh1 pass to its sh2 tags unchanged.
        let mut edges = table_edges_in(&cb.store, d).await;
        if let Some(w) = &was {
            edges.extend(table_edges_in(&cb.store, w).await);
        }
        edges.extend(held_edges);
        if let Some(w) = &was {
            edges.extend(grown_in(cb, &edges, &w.row, &d.row).await?);
        }
        for s in &shapes {
            edges.extend(grown_in(cb, &edges, &Type::Named { h: s.clone(), args: None }, &d.row).await?);
        }
        let mut ev = TableEvidence {
            name: made.clone(),
            called: (name != *made).then(|| name.clone()),
            row: tag.clone(),
            served: was.as_ref().map(|w| row_tag(&w.row)),
            row_name: None,
            served_name: None,
            shapes: shapes.clone(),
            one_way: None,
            nothing_for: vec![],
            adds: vec![],
            changes: vec![],
            drops: vec![],
            renamed: vec![],
            new_values: vec![],
            back: (was.is_none() && held(made)).then_some(true),
            rules: rule_changes(known(rules_of(list.first())), known(rules_of(old.get(made).and_then(|l| l.first()))), names),
        };
        let had = was.as_ref().map(|w| fields(cb, &w.row)).unwrap_or_default();
        let has = fields(cb, &d.row);
        if forward {
            // Rows that are there already are in a database that has these names.
            let there = if held(made) { &had[..] } else { &[] };
            blocked.extend(
                has.iter().filter(|(f, _)| f.len() > LONGEST && there.iter().all(|(g, _)| g != f)).map(|(f, _)| {
                    format!("table {name}: its field `{f}` has {} letters, and Postgres takes {LONGEST} at most. Give it a shorter name", f.len())
                }),
            );
            let there = alike(there);
            blocked.extend(alike(&has).into_iter().filter(|two| !there.contains(two)).map(|(a, b)| {
                format!(
                    "table {name}: its fields `{a}` and `{b}` would be one column in SQLite, which ignores the case of a name. Give one of them another name"
                )
            }));
        }
        if let Some(w) = &was {
            let way = find_path(&edges, &row_tag(&w.row), &tag).unwrap_or_default();
            ev.renamed = renamed(&way);
            ev.new_values = if let [one] = &way[..] { new_values(one) } else { vec![] };
            // `lines.sku` is another name in `lines`, and says what changed there. So does a new value.
            let names: Vec<&String> = ev.renamed.iter().flat_map(|r| [&r.was, &r.now]).chain(&ev.new_values).collect();
            let told = |f: &String| names.iter().any(|n| n.split('.').next() == Some(f));
            ev.adds = not_in(&has, &had).map(|(f, _)| f.clone()).filter(|f| !told(f)).collect();
            ev.changes = retyped(&had, &has).map(|(f, ..)| f.clone()).filter(|f| !told(f)).collect();
            ev.drops = not_in(&had, &has).map(|(f, _)| f.clone()).filter(|f| !told(f)).collect();
        }
        let rn = name_of(&tag);
        ev.row_name = rn.clone();
        if let Some(s) = ev.served.clone().filter(|s| *s != tag) {
            ev.served_name = name_of(&s);
        }
        let key_t = key_t_name(&d.key).unwrap_or_default();
        if let Some(k) = key_kind.as_ref().filter(|k| **k != key_t) {
            let or = if matches!(kind, CheckKind::Draft(_)) { format!(". Or {START_EMPTY}") } else { String::new() };
            blocked.push(format!(
                "table {name}: its rows in {env} have {k} keys, and this version uses {key_t} keys. A table's key type can't change, so make a new table and copy the rows over{or}"
            ));
        }
        let mut unreadable = false;
        // The database's shape is exact: its rows are in it.
        for s in &shapes {
            if find_path(&edges, s, &tag).is_some() {
                continue;
            }
            unreadable = true;
            let rn0 = rn.clone().unwrap_or_else(|| "Row".into());
            let base = rn0.rsplit('.').next().unwrap_or(&rn0).to_string();
            let (v1, f) = (format!("{base}V1"), lower(&base));
            let free = free_if(&|h| cb.try_def(h), &Type::Named { h: s.clone(), args: None }, &d.row);
            let write = format!(
                "name the earlier type (`shadow rename '{}' {v1}`), write functions from {v1} to {base} and back, and declare them in the table: `from {v1} up {f}FromV1 down {f}ToV1`",
                short_hash(s)
            );
            blocked.push(match kind {
                CheckKind::Rollback => format!(
                    "table {name}: {env} holds rows written as {}, which the earlier version cannot read (no `down` migration to {}); roll forward with a fix instead",
                    show(s),
                    show(&tag)
                ),
                CheckKind::Promote => {
                    let rows = name_of(s).unwrap_or_else(|| short_hash(s));
                    format!("table {name}: {env} holds rows written as {rows}, and no migration leads from them to the new {base}. {}", upper(&(free + &write)))
                }
                CheckKind::Draft(draft) => {
                    let rows = match draft.rows.get(made) {
                        Some(1) => "its row".into(),
                        Some(n) if *n < Draft::MANY => format!("its {n} rows"),
                        _ => "its rows".to_string(),
                    };
                    let named = cb.get_ns(&draft.of).await?.values().any(|h| h == s);
                    let write = if named { write + ". Or " } else { String::new() };
                    format!("table {name}: no migration leads from {rows} to the new {base}. {}", upper(&(free + &write + START_EMPTY)))
                }
            });
        }
        if ways.contains(made) {
            ev.one_way = Some(true);
            let back = was.as_ref().and_then(|w| find_path(&edges, &tag, &row_tag(&w.row))).unwrap_or_default();
            ev.nothing_for = back.iter().filter_map(|e| Way::read(&e.fn_)).flat_map(|w| w.stops_at()).collect();
            if !one_way && !unreadable {
                let new = was.as_ref().map(|w| unsaid_constructors(&|h| cb.try_def(h), &w.row, &d.row)).unwrap_or_default();
                blocked.push(format!("table {name}: {}, or promote it with `--one-way`", no_way_back(&new, &d.row, cb)));
            }
        }
        tables.push(ev);
    }
    let left = old.keys().filter(|made| !next.contains_key(*made) && held(made)).cloned().collect();
    Ok(TableCheck { tables, left, blocked })
}

/// That a version still uses a table as it was before: which functions do, those that didn't fit
/// when its row changed.
async fn behind(
    cb: &mut Codebase,
    entries: &[String],
    name: &str,
    list: &[(String, Arc<TableDef>)],
    name_of: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<String> {
    let (now, before): (Vec<_>, Vec<_>) = list.iter().partition(|(h, _)| name_of(h).is_some());
    let row = |t: &TableDef| if let Type::Named { h, .. } = &t.row { Some(h.clone()) } else { None };
    let new_rows: Vec<String> = now.iter().filter_map(|(_, t)| row(t)).collect();
    let mut old: HashSet<String> = before.iter().flat_map(|(h, t)| std::iter::once(h.clone()).chain(row(t))).filter(|h| !new_rows.contains(h)).collect();
    // A function without a name is what another one was before, and whoever calls it is behind.
    let reached = cb.closure(entries).await?;
    let mut who = BTreeSet::new();
    loop {
        let uses = |h: &&String| match &*cb.def(h) {
            d @ Def::Fn(_) => {
                let (terms, types) = direct_deps(d);
                terms.iter().chain(&types).any(|x| old.contains(x))
            }
            _ => false,
        };
        let found: Vec<&String> = reached.iter().filter(|h| !old.contains(*h)).filter(uses).collect();
        let (named, not): (Vec<_>, Vec<_>) = found.into_iter().partition(|h| name_of(h).is_some());
        who.extend(named.into_iter().filter_map(|h| name_of(h)));
        if not.is_empty() {
            break;
        }
        old.extend(not.into_iter().cloned());
    }
    let who: Vec<String> = who.into_iter().collect();
    let type_ = now.first().and_then(|(_, t)| name_of(&row_tag(&t.row)));
    let (Some(type_), false) = (type_, who.is_empty()) else {
        return Ok(format!("table {name}: its code uses {} versions of it, and one table can only be one of them", list.len()));
    };
    const SHOWN: usize = 8;
    // One more is as short as saying so.
    let shown = match who.len() {
        ..=9 => listed(&who, "`"),
        n => format!("`{}` and {} more", who[..SHOWN].join("`, `"), n - SHOWN),
    };
    let (use_, them, as_is) = if who.len() == 1 { ("uses", "it", "it is") } else { ("use", "them", "they are") };
    Ok(format!(
        "table {name}: {shown} still {use_} the old {type_}, other code the new one. Change {them} to fit the new {type_} (to see what doesn't, save {them} as {as_is})"
    ))
}

/// What a new row type would have to say, or have otherwise, for the rows of an old one to need no
/// migration, at the start of what to do:
/// ``with `#[default(0)]` before `rank` (or as an `Option`), the rows need none; otherwise ``.
pub fn free_if(find: Find, old: &Type, new: &Type) -> String {
    let renames = renames_missing(find, old, new);
    if !renames.is_empty() {
        let said = renames.iter().map(|r| {
            let (now, was) = (&r.now.name, &r.was);
            format!("if `{now}` in `{}` is what `{was}` was, write `#[was({was:?})] {now}`", r.now.type_)
        });
        return format!("{}, and the rows move without a migration; otherwise ", said.collect::<Vec<_>>().join(", and "));
    }
    let Some(b) = between(find, old, new) else { return String::new() };
    let place = |m: &Member| place(m, find, new);
    let (defaults, options): (Vec<_>, Vec<_>) = b.unsaid.iter().partition(|(_, example)| example.is_some());
    let mut ways: Vec<String> = defaults.iter().map(|(m, x)| format!("`#[default({})]` before {}", x.as_deref().unwrap_or(".."), place(m))).collect();
    if let Some(last) = ways.last_mut() {
        last.push_str(if defaults.len() == 1 { " (or as an `Option`)" } else { " (or as `Option`s)" });
    }
    let all = |of: Vec<&Member>, one: &str, several: &str| {
        let of: Vec<String> = of.into_iter().map(place).collect();
        (!of.is_empty()).then(|| format!("{} {}", listed(&of, ""), if of.len() == 1 { one } else { several }))
    };
    ways.extend(all(options.iter().map(|(m, _)| m).collect(), "as an `Option`", "as `Option`s"));
    ways.extend(b.gone.iter().map(|m| format!("`#[was({:?})]` before the constructor of `{}` that takes its place", m.name, m.type_)));
    ways.extend(all(b.dropped.iter().collect(), "kept", "kept"));
    ways.extend(all(b.other.iter().collect(), "as it was", "as they were"));
    if ways.is_empty() { String::new() } else { format!("with {}, the rows need none; otherwise ", listed(&ways, "")) }
}

/// Where a member of a type is, for who knows the type of the rows.
fn place(m: &Member, find: Find, row: &Type) -> String {
    let of_row = matches!(row, Type::Named { h, .. } if find(h).is_some_and(|d| d.as_type().is_some_and(|t| plain_name(&t.name) == m.type_)));
    if of_row { format!("`{}`", m.name) } else { format!("`{}` in `{}`", m.name, m.type_) }
}

/// Why there is no way back from a version, and what would make one. `new` are the constructors
/// that the one before has nothing for, if that is all.
fn no_way_back(new: &[(Member, Option<String>)], row: &Type, cb: &Codebase) -> String {
    let find = |h: &str| cb.try_def(h);
    let names: Vec<String> = new.iter().map(|(m, _)| place(m, &find, row)).collect();
    let says: Vec<String> = new.iter().filter_map(|(m, like)| Some(format!("`#[was({:?})] {}`", like.as_ref()?, m.name))).collect();
    if names.is_empty() || says.len() < names.len() {
        return "the version served now can't read the rows that this one writes, so there would be no way back. Write a `down` migration for it".into();
    }
    let it = if names.len() == 1 { "it" } else { "one of them" };
    format!(
        "the version served now has nothing for {}, so there would be no way back once a row has {it}. Say what it reads instead, as in {}",
        listed(&names, ""),
        says[0]
    )
}

fn upper(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The key type's name, its `t` tag ("Int" or "Text").
fn key_t_name(t: &shadow_core::ast::Type) -> Option<String> {
    serde_json::to_value(t).ok().and_then(|v| v.get("t").and_then(Json::as_str).map(str::to_string))
}
