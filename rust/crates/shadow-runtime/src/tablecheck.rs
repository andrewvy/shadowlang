//! Promotion and rollback checks for typed tables: can the version about to be
//! served read every row an environment holds?

use crate::tables::{Edge, find_path, meta_dir, row_tag, table_dir, table_edges_in};
use serde::Serialize;
use serde_json::Value as Json;
use shadow_codebase::Codebase;
use shadow_core::ast::{Def, TableDef};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_store::ObjectStore;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

const TOMB: &str = "\u{0}";

fn store_err(e: impl std::fmt::Display) -> Box<ShadowError> {
    Box::new(ShadowError::simple("store", e.to_string()))
}

/// What a promotion or rollback does to one table, as shown in evidence.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TableEvidence {
    pub name: String,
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
}

/// Tables reachable from these entry points, by name (sorted), each with every definition found.
pub async fn tables_in(cb: &mut Codebase, entries: &[String]) -> Result<BTreeMap<String, Vec<(String, Arc<TableDef>)>>> {
    let mut out: BTreeMap<String, Vec<(String, Arc<TableDef>)>> = BTreeMap::new();
    for h in cb.closure(entries).await? {
        let d = cb.def(&h);
        let Def::Table(t) = &*d else { continue };
        let list = out.entry(t.name.clone()).or_default();
        if !list.iter().any(|(x, _)| *x == h) {
            list.push((h.clone(), Arc::new(t.clone())));
        }
    }
    Ok(out)
}

/// Names of tables whose new row shape the served version could not read back (no `down` path).
pub async fn one_way_tables(cb: &mut Codebase, before: &[String], after: &[String]) -> Result<Vec<String>> {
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
        let mut edges = table_edges_in(&cb.store, &list[0].1).await;
        edges.extend(table_edges_in(&cb.store, &was.1).await);
        if from != to && find_path(&edges, &from, &to).is_none() {
            out.push(name.clone());
        }
    }
    Ok(out) // already sorted: BTreeMap order is the same as JavaScript's sort for table names
}

/// Shape tags rows of this table have been written with.
pub async fn stored_shapes(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<Vec<String>> {
    let dir = format!("{}shape/", meta_dir(prefix, name));
    let mut v: Vec<String> = store.list(&dir).await.map_err(store_err)?.into_iter().map(|k| k[dir.len()..].to_string()).collect();
    v.sort();
    Ok(v)
}

pub async fn stored_edges_async(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<Vec<Edge>> {
    let dir = format!("{}edge/", meta_dir(prefix, name));
    let keys: Vec<(String, String, String)> = store
        .list(&dir)
        .await
        .map_err(store_err)?
        .into_iter()
        .filter_map(|k| {
            let mut parts = k[dir.len()..].split('.');
            let (Some(from), Some(to)) = (parts.next(), parts.next()) else { return None };
            if from.is_empty() || to.is_empty() {
                return None;
            }
            let (from, to) = (from.to_string(), to.to_string());
            Some((k, from, to))
        })
        .collect();
    let mut out = Vec::new();
    for ((_, from, to), o) in keys.iter().zip(read_all(store, keys.iter().map(|(k, ..)| k.as_str())).await?) {
        let Some(o) = o else { continue };
        if let Ok(j) = serde_json::from_str::<Json>(&o.body)
            && let Some(f) = j.get("fn").and_then(Json::as_str)
            && shadow_core::hash::has_hash_prefix(f)
        {
            out.push(Edge { from: from.clone(), to: to.clone(), fn_: f.into() });
        }
    }
    Ok(out)
}

/// How many tables' facts are read at once.
const PARALLEL_TABLES: usize = 8;

/// How many objects the table checks read at once (a bucket answers each after a round trip).
const PARALLEL_READS: usize = 16;

/// The most rows `first_live` reads in one round.
const MAX_ROUND: usize = 256;

/// Read these keys, a few at a time; the answers in the same order.
async fn read_all<'a>(store: &dyn ObjectStore, keys: impl Iterator<Item = &'a str>) -> Result<Vec<Option<shadow_core::StoredObject>>> {
    let keys: Vec<&str> = keys.collect();
    let mut out = Vec::with_capacity(keys.len());
    for chunk in keys.chunks(PARALLEL_READS) {
        for r in futures::future::join_all(chunk.iter().map(|k| store.get(k))).await {
            out.push(r.map_err(store_err)?);
        }
    }
    Ok(out)
}

/// Shapes of the live rows a table holds right now, by scanning them.
pub async fn live_shapes(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    let keys = store.list(&table_dir(prefix, name)).await.map_err(store_err)?;
    for o in read_all(store, keys.iter().map(String::as_str)).await?.into_iter().flatten() {
        if o.body == TOMB {
            continue;
        }
        if let Ok(j) = serde_json::from_str::<Json>(&o.body)
            && let Some(h) = j.get("h").and_then(Json::as_str)
        {
            out.insert(h.to_string());
        }
    }
    Ok(out)
}

/// The first key (in list order) whose row is live (not deleted). Rows are read a few at a
/// time, more each round while only deleted ones turn up (a table can hold many of those).
async fn first_live(store: &dyn ObjectStore, dir: &str) -> Result<Option<String>> {
    let keys = store.list(dir).await.map_err(store_err)?;
    let (mut at, mut n) = (0, 1);
    while at < keys.len() {
        let chunk = &keys[at..(at + n).min(keys.len())];
        let rows = futures::future::join_all(chunk.iter().map(|k| store.get(k))).await;
        for (k, o) in chunk.iter().zip(rows) {
            if o.map_err(store_err)?.is_some_and(|o| o.body != TOMB) {
                return Ok(Some(k.clone()));
            }
        }
        at += chunk.len();
        n = (n * 4).min(MAX_ROUND);
    }
    Ok(None)
}

/// Whether any live (not deleted) row exists.
pub async fn has_rows(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<bool> {
    Ok(first_live(store, &table_dir(prefix, name)).await?.is_some())
}

async fn stored_key_kind(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<Option<&'static str>> {
    let dir = table_dir(prefix, name);
    Ok(first_live(store, &dir).await?.map(|k| if k[dir.len()..].starts_with('i') { "Int" } else { "Text" }))
}

/// What the store says about one table: the shapes its rows were written with, the
/// migrations kept with it, and its rows' key type.
type Facts = (Vec<String>, Vec<Edge>, Option<String>);

async fn stored_facts(store: &dyn ObjectStore, prefix: &str, name: &str) -> Result<Facts> {
    let (shapes, edges, key) =
        futures::try_join!(stored_shapes(store, prefix, name), stored_edges_async(store, prefix, name), stored_key_kind(store, prefix, name))?;
    Ok((shapes, edges, key.map(str::to_string)))
}

/// Where an environment's SQL engine says what its tables hold.
pub fn sql_state_key(env: &str) -> String {
    format!("data/{env}/sql/state")
}

pub struct SqlTable {
    pub shape: String,
    pub key: String,
}

pub struct SqlState {
    pub engine: String,
    pub tables: BTreeMap<String, SqlTable>,
    pub edges: BTreeMap<String, Vec<Edge>>,
}

pub async fn read_sql_state(store: &dyn ObjectStore, env: &str) -> Result<Option<SqlState>> {
    let Some(o) = store.get(&sql_state_key(env)).await.map_err(store_err)? else { return Ok(None) };
    let Ok(j) = serde_json::from_str::<Json>(&o.body) else { return Ok(None) };
    let Some(tables) = j.get("tables").filter(|t| !t.is_null() && t.as_bool() != Some(false)) else { return Ok(None) };
    let s = |v: Option<&Json>| v.and_then(Json::as_str).unwrap_or("").to_string();
    let mut out = SqlState { engine: s(j.get("engine")), tables: BTreeMap::new(), edges: BTreeMap::new() };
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CheckKind {
    Promote,
    Rollback,
}

/// Check that the version about to be served can read every row this environment holds.
/// Rollback refuses one-way changes outright; promote needs `one_way` acknowledged.
#[allow(clippy::too_many_arguments)]
pub async fn check_tables(
    cb: &mut Codebase,
    store: &dyn ObjectStore,
    env: &str,
    before: &[String],
    after: &[String],
    kind: CheckKind,
    one_way: bool,
    type_name: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Result<(Vec<TableEvidence>, Vec<String>)> {
    let prefix = format!("data/{env}/");
    let show = |tag: &str| match type_name(tag) {
        Some(n) => format!("{n} ({})", short_hash(tag)),
        None => short_hash(tag),
    };
    let old = if before.is_empty() { BTreeMap::new() } else { tables_in(cb, before).await? };
    let next = tables_in(cb, after).await?;
    let ways = if kind == CheckKind::Promote { one_way_tables(cb, before, after).await? } else { vec![] };
    let mut tables = vec![];
    let mut blocked = vec![];
    // Tables kept in a SQL database migrate when a server swaps versions, so the
    // database holds exactly one shape per table, which its engine reports here.
    let sql = read_sql_state(store, env).await?;
    // Each table's stored facts, read for every table at once (each is a few round trips to a bucket).
    let mut facts: BTreeMap<&str, Facts> = BTreeMap::new();
    if sql.is_none() {
        let names: Vec<&str> = next.iter().filter(|(_, l)| l.len() == 1).map(|(n, _)| n.as_str()).collect();
        for chunk in names.chunks(PARALLEL_TABLES) {
            let read = futures::future::join_all(chunk.iter().map(|n| stored_facts(store, &prefix, n))).await;
            for (n, r) in chunk.iter().zip(read) {
                facts.insert(n, r?);
            }
        }
    }
    for (name, list) in &next {
        if list.len() > 1 {
            let hs: Vec<String> = list.iter().map(|(h, _)| short_hash(h)).collect();
            blocked.push(format!(
                "table {name}: {} different definitions are reachable ({}); every route must use the same one. Usually a function that builds the old row did not follow the type change: fix it so it checks against the new row",
                list.len(),
                hs.join(", ")
            ));
            continue;
        }
        let (shapes, held_edges, key_kind) = match &sql {
            Some(s) => {
                let t = s.tables.get(name);
                (t.map(|t| vec![t.shape.clone()]).unwrap_or_default(), s.edges.get(name).cloned().unwrap_or_default(), t.map(|t| t.key.clone()))
            }
            None => facts.remove(name.as_str()).unwrap_or_default(),
        };
        let d = &list[0].1;
        let tag = row_tag(&d.row);
        let was = old.get(name).and_then(|l| l.first()).map(|x| x.1.clone());
        // A shape's tags in other hash versions count as that shape: rows the same code wrote
        // when it was loaded in sh1 pass to its sh2 tags unchanged.
        let mut edges = table_edges_in(&cb.store, d).await;
        if let Some(w) = &was {
            edges.extend(table_edges_in(&cb.store, w).await);
        }
        edges.extend(held_edges);
        let mut ev = TableEvidence {
            name: name.clone(),
            row: tag.clone(),
            served: was.as_ref().map(|w| row_tag(&w.row)),
            row_name: None,
            served_name: None,
            shapes: shapes.clone(),
            one_way: None,
        };
        let rn = type_name(&tag);
        ev.row_name = rn.clone();
        if let Some(s) = ev.served.clone().filter(|s| *s != tag) {
            ev.served_name = type_name(&s);
        }
        let key_t = key_t_name(&d.key).unwrap_or_default();
        if let Some(k) = key_kind.as_ref().filter(|k| **k != key_t) {
            blocked.push(format!(
                "table {name}: its rows in {env} have {k} keys, and this version uses {key_t} keys; a table's key type cannot change, so make a new table and copy the rows over"
            ));
        }
        let mut unreadable = false;
        // Markers only say a shape was written once. Before blocking on one, check that
        // some row still has it. A SQL database's shape is exact: its rows are in it.
        let mut live: Option<HashSet<String>> = sql.as_ref().map(|_| shapes.iter().cloned().collect());
        for s in &shapes {
            if find_path(&edges, s, &tag).is_some() {
                continue;
            }
            if live.is_none() {
                live = Some(live_shapes(store, &prefix, name).await?);
            }
            if !live.as_ref().is_some_and(|l| l.contains(s)) {
                continue;
            }
            unreadable = true;
            if kind == CheckKind::Rollback {
                blocked.push(format!(
                    "table {name}: {env} holds rows written as {}, which the earlier version cannot read (no `down` migration to {}); roll forward with a fix instead",
                    show(s),
                    show(&tag)
                ));
            } else {
                let rn0 = rn.clone().unwrap_or_else(|| "Row".into());
                let base = rn0.rsplit('.').next().unwrap_or(&rn0).to_string();
                let old_n = format!("{base}V1");
                blocked.push(format!(
                    "table {name}: {env} holds rows written as {}, and no migration leads from them to {}; name the old shape (`shadow rename {} {old_n}`), write `up` and `down` functions between {old_n} and {base}, and declare them in the table: `from {old_n} up {}FromV1 down {}ToV1`",
                    show(s),
                    show(&tag),
                    short_hash(s),
                    lower(&base),
                    lower(&base)
                ));
            }
        }
        if ways.contains(name) {
            ev.one_way = Some(true);
            if !one_way && !unreadable {
                let tail = match &sql {
                    Some(s) => format!(
                        "Add a `down` migration, or promote with --one-way to accept that rolling back is blocked from then on ({env} keeps its tables in {}, where rows migrate as the new version is served)",
                        s.engine
                    ),
                    None => "Add a `down` migration, or promote with --one-way to accept that rolling back is blocked once new rows exist".into(),
                };
                blocked.push(format!("table {name}: this change is one-way: the version served now cannot read rows written as {}. {tail}", show(&tag)));
            }
        }
        tables.push(ev);
    }
    Ok((tables, blocked))
}

/// The key type's name, its `t` tag ("Int" or "Text").
fn key_t_name(t: &shadow_core::ast::Type) -> Option<String> {
    serde_json::to_value(t).ok().and_then(|v| v.get("t").and_then(Json::as_str).map(str::to_string))
}
