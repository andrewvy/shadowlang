//! Promotion and rollback checks for typed tables: can the version about to be
//! served read every row an environment holds?

use crate::eval::Defs;
use crate::grown::{Rename, Renamed, grown_edges, renamed, renames_missing};
use crate::handlers::FrozenDefs;
use crate::rules::check_rules;
use crate::tables::{Edge, find_path, row_tag, table_edges_in};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use shadow_codebase::{Codebase, TableNames};
use shadow_core::ast::{Def, TableDef, Type};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_lang::core::sql_name;
use shadow_store::ObjectStore;
use std::collections::BTreeMap;
use std::sync::Arc;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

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
    /// Fields of the row served now that the new version's has none of. The database keeps them
    /// for as long as the environment can go back.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drops: Vec<String>,
    /// Fields that have another name in the new version, at any depth.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub renamed: Vec<Renamed>,
    /// The version served now doesn't use this table, and the database has it from before: the
    /// new version finds the rows it held then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub back: Option<bool>,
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
fn fields(cb: &Codebase, row: &Type) -> Vec<String> {
    let Type::Named { h, .. } = row else { return vec![] };
    match cb.try_def(h).as_deref() {
        Some(Def::Type(t)) if t.opaque.is_none() => t.record.iter().flatten().map(|(f, _)| f.clone()).collect(),
        _ => vec![],
    }
}

/// Tables reachable from these entry points, by name (sorted), each with every definition found.
pub async fn tables_in(cb: &mut Codebase, entries: &[String]) -> Result<BTreeMap<String, Vec<(String, Arc<TableDef>)>>> {
    let mut out: BTreeMap<String, Vec<(String, Arc<TableDef>)>> = BTreeMap::new();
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

/// What is wrong with the rules of `tables`, whose code is loaded.
async fn unknown_rules(cb: &Codebase, tables: &BTreeMap<String, Vec<(String, Arc<TableDef>)>>) -> Result<Vec<String>> {
    let with_rules: Vec<String> = tables.values().flatten().filter(|(_, t)| !t.rules.is_empty()).map(|(h, _)| h.clone()).collect();
    if with_rules.is_empty() {
        return Ok(vec![]);
    }
    let defs: Arc<dyn Defs> = FrozenDefs::of(cb);
    let wrong = move || with_rules.iter().filter_map(|h| check_rules(&defs, h).err()).map(|e| e.message()).collect();
    tokio::task::spawn_blocking(wrong).await.map_err(|e| Box::new(ShadowError::simple("internal", e.to_string())))
}

/// The tables whose rows have another shape in the new version, and whether that is one way: the
/// served version could not read the new ones back (no `down` path).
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
        out.push((name.clone(), find_path(&edges, &from, &to).is_none()));
    }
    Ok(out) // already sorted: BTreeMap order is the same as JavaScript's sort for table names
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

pub struct SqlState {
    pub engine: String,
    pub tables: BTreeMap<String, SqlTable>,
    pub edges: BTreeMap<String, Vec<Edge>>,
    /// The version (its namespace) whose tables were migrated last, and what that did.
    pub version: Option<String>,
    pub moved: Vec<Moved>,
}

pub async fn read_sql_state(store: &dyn ObjectStore, env: &str) -> Result<Option<SqlState>> {
    let Some(o) = store.get(&sql_state_key(env)).await.map_err(store_err)? else { return Ok(None) };
    let Ok(j) = serde_json::from_str::<Json>(&o.body) else { return Ok(None) };
    let Some(tables) = j.get("tables").filter(|t| !t.is_null() && t.as_bool() != Some(false)) else { return Ok(None) };
    let s = |v: Option<&Json>| v.and_then(Json::as_str).unwrap_or("").to_string();
    let moved = j.get("moved").and_then(|m| serde_json::from_value(m.clone()).ok()).unwrap_or_default();
    let version = j.get("version").and_then(Json::as_str).map(str::to_string);
    let mut out = SqlState { engine: s(j.get("engine")), tables: BTreeMap::new(), edges: BTreeMap::new(), version, moved };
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
    names: &TableNames,
) -> Result<TableCheck> {
    let show = |tag: &str| match type_name(tag) {
        Some(n) => format!("{n} ({})", short_hash(tag)),
        None => short_hash(tag),
    };
    let old = if before.is_empty() { BTreeMap::new() } else { tables_in(cb, before).await? };
    let next = tables_in(cb, after).await?;
    let moved = if kind == CheckKind::Promote { moved_tables(cb, before, after).await? } else { vec![] };
    let ways: Vec<String> = moved.into_iter().filter(|(_, one_way)| *one_way).map(|(table, _)| table).collect();
    let mut tables = vec![];
    let mut blocked = vec![];
    // Tables migrate when a server swaps versions, so the database holds exactly one shape
    // per table, which its engine reports here. None: no server has kept tables yet.
    let sql = read_sql_state(store, env).await?;
    let held = |made: &String| sql.as_ref().is_some_and(|s| s.tables.contains_key(made));
    // An app's own table can have the name that a library's gets there (`acme_accounts_users`).
    let mut in_sql: BTreeMap<_, &String> = BTreeMap::new();
    for made in next.keys().chain(sql.iter().flat_map(|s| s.tables.keys())) {
        let of = in_sql.entry(sql_name(made)).or_insert(made);
        if *of != made {
            blocked.push(format!(
                "tables {} and {} would both be `{}` in the database; keep the rows of one of them in a table of another name",
                names.called(of),
                names.called(made),
                sql_name(made)
            ));
        }
    }
    if kind == CheckKind::Promote {
        blocked.extend(unknown_rules(cb, &next).await?);
    }
    for (made, list) in &next {
        // People know a table by what it is called, the database by the name it was made with.
        let name = names.called(made);
        let called = names.of(made);
        if kind == CheckKind::Promote && called.len() > 1 {
            let again = called.iter().find(|n| *n == made).unwrap_or(&called[0]);
            blocked.push(format!(
                "table {name}: {} are names of one table here, so what one writes the others read; save the one that should be a new, empty table again (`shadow view {again} | shadow edit -`), or delete the one that isn't used",
                called.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(" and ")
            ));
            continue;
        }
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
                let t = s.tables.get(made);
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
            drops: vec![],
            renamed: vec![],
            back: (was.is_none() && held(made)).then_some(true),
        };
        if let Some(w) = &was {
            let kept = fields(cb, &d.row);
            ev.renamed = renamed(&find_path(&edges, &row_tag(&w.row), &tag).unwrap_or_default());
            ev.drops = fields(cb, &w.row).into_iter().filter(|f| !kept.contains(f) && !ev.renamed.iter().any(|r| r.was == *f)).collect();
        }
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
        // The database's shape is exact: its rows are in it.
        for s in &shapes {
            if find_path(&edges, s, &tag).is_some() {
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
                let hint = rename_hint(&renames_missing(&|h| cb.try_def(h), &Type::Named { h: s.clone(), args: None }, &d.row));
                blocked.push(format!(
                    "table {name}: {env} holds rows written as {}, and no migration leads from them to {}; {hint}name the old shape (`shadow rename {} {old_n}`), write `up` and `down` functions between {old_n} and {base}, and declare them in the table: `from {old_n} up {}FromV1 down {}ToV1` (new fields that are an `Option`, fields with their old name before them as in `#[was(\"old\")] new: Text`, and other labels need no migration)",
                    show(s),
                    show(&tag),
                    short_hash(s),
                    lower(&base),
                    lower(&base)
                ));
            }
        }
        if ways.contains(made) {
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
    let left = old.keys().filter(|made| !next.contains_key(*made) && held(made)).cloned().collect();
    Ok(TableCheck { tables, left, blocked })
}

/// What to write if fields of a new row type are ones of the old type under another name.
pub fn rename_hint(missing: &[Rename]) -> String {
    let said: Vec<String> =
        missing.iter().map(|r| format!("if `{}` in `{}` is what `{}` was, write `#[was({:?})] {}`", r.now, r.type_, r.was, r.was, r.now)).collect();
    if said.is_empty() { String::new() } else { format!("{}, and the rows move without a migration; otherwise ", said.join(", and ")) }
}

/// The key type's name, its `t` tag ("Int" or "Text").
fn key_t_name(t: &shadow_core::ast::Type) -> Option<String> {
    serde_json::to_value(t).ok().and_then(|v| v.get("t").and_then(Json::as_str).map(str::to_string))
}
