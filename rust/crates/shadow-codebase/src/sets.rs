//! Sets of tables.
//!
//! `tables Store { users: Table<Text, User> { from .. up .. }, ... }` declares tables for others
//! to make, which is how a library brings its tables. It is stored as a type, a record of the
//! tables that is generic in the effect of working on them, and a table definition for each
//! (`Store.users`), which says how to make one (`TableDef::is_plan`).
//!
//! `tables acct: accounts.Store` makes them: a table for each (`acct.users`), copied from those
//! definitions and of the codebase it is written in from then on, and `acct`, a function that
//! gives the record of them. When the declaration changes, by an edit or a library upgrade, the
//! sets made from it are made again: that brings their new tables, row types and migrations.

use crate::edit::EditRequest;
use crate::{CbResult, Codebase, NsMap, err_with, obj};
use indexmap::{IndexMap, IndexSet};
use serde_json::json;
use shadow_core::ast::{Def, Expr, ExprKind, SetMember, TableDef, Type, TypeDef};
use shadow_core::error::{DiagParts, Help, Pos, ShadowError};
use shadow_lang::core::set_target;
use shadow_lang::resolve::{ResolvedMigration, ResolvedTable};
use shadow_lang::surface::{Decl, SExpr, SExprKind, STable, SType};
use std::collections::{HashMap, HashSet};

/// A set that a codebase has.
#[derive(Debug, Clone)]
pub struct TableSet {
    /// The name it was made with: its tables are made as `<made>.<field>`.
    pub made: String,
    /// The hash of its type.
    pub of: String,
    /// The fields it has a table for.
    pub fields: IndexSet<String>,
}

/// A set to make, or to make again.
#[derive(Debug, Clone)]
pub(crate) struct ToMake {
    pub made: String,
    /// The full name of its type.
    pub of: String,
    pub fields: Vec<String>,
    pub pos: Pos,
}

/// The name of a set's table.
pub(crate) fn member(set: &str, field: &str) -> String {
    format!("{set}.{field}")
}

fn refused(msg: String, name: &str, pos: Option<Pos>, label: &str, help: Vec<String>) -> Box<ShadowError> {
    Box::new(ShadowError::new(
        "check",
        msg,
        pos,
        obj(&[("def", json!(name))]),
        DiagParts::default().id("S0918").label(label).help(help.into_iter().map(Help::msg).collect()),
    ))
}

/// The declarations that `tables Store { .. }` stands for: its type, and each of its tables.
pub(crate) fn expand(name: &str, members: &[STable], pos: Pos) -> CbResult<Vec<Decl>> {
    if members.is_empty() {
        return Err(refused(format!("`{name}` has no tables"), name, Some(pos), "nothing to make", vec!["write one, as in `users: Table<Text, User>`".into()]));
    }
    // No type parameter in a table's type is in scope, so the name is free.
    let effect = "e";
    let mut record: Vec<(String, SType)> = vec![];
    let mut out: Vec<Decl> = vec![];
    for m in members {
        let ty = match &m.ty {
            SType::Name { name, args, pos, end, label } if name == "Table" && args.len() == 2 => {
                let mut args = args.clone();
                args.push(SType::Effects { effects: vec![effect.into()], pos: *pos, end: None });
                SType::Name { name: name.clone(), args, pos: *pos, end: *end, label: label.clone() }
            }
            _ => {
                return Err(Box::new(ShadowError::new(
                    "resolve",
                    "a table's type is `Table<Key, Row>`",
                    Some(m.pos),
                    obj(&[("def", json!(name))]),
                    DiagParts::default().id("S0302").label("write `Table<Text, Row>` or `Table<Int, Row>`"),
                )));
            }
        };
        if record.iter().any(|(f, _)| *f == m.name) {
            return Err(refused(format!("`{name}` has two tables named `{}`", m.name), name, Some(m.pos), "second one", vec![]));
        }
        record.push((m.name.clone(), ty));
        out.push(Decl::Table { name: member(name, &m.name), ty: m.ty.clone(), from: m.from.clone(), pos: m.pos });
    }
    let params = Some(vec![effect.to_string()]);
    out.insert(0, Decl::Type { name: name.into(), params, record: Some(record), variants: None, opaque: None, origin: None, asset: None, pos });
    Ok(out)
}

/// `acct`, for `tables acct: accounts.Store`: the function that gives the record of its tables.
pub(crate) fn giver(name: &str, set: &ToMake) -> Decl {
    let pos = set.pos;
    let path = |f: &String| SExpr::new(SExprKind::Path { parts: name.split('.').chain([f.as_str()]).map(str::to_string).collect() }, pos);
    let fields = set.fields.iter().map(|f| (f.clone(), path(f))).collect();
    let record = SExpr::new(SExprKind::Record { type_name: set.of.clone(), fields, base: None, short: vec![] }, pos);
    let all = SType::Effects { effects: vec![format!("Db<{}>", set_target(name))], pos, end: None };
    Decl::Fn {
        name: name.into(),
        params: vec![],
        ret: SType::Name { name: set.of.clone(), args: vec![all], pos, end: None, label: None },
        effects: vec![],
        body: SExpr::new(SExprKind::Block { stmts: vec![], result: Some(Box::new(record)) }, pos),
        pos,
        eff_span: None,
        tparams: None,
    }
}

/// The table of a set that `plan` says how to make.
pub(crate) fn planned(made: &str, field: &str, set: &str, plan: &ResolvedTable) -> ResolvedTable {
    ResolvedTable { name: member(made, field), of: Some(SetMember { field: field.into(), set: Some(set.into()) }), ..plan.clone() }
}

/// A stored table definition as one that was just resolved.
pub(crate) fn resolved(t: &TableDef, pos: Pos) -> ResolvedTable {
    let by_hash = |h: &String| Expr::new(ExprKind::Ref { h: h.clone(), d: None });
    let from = t.from.iter().flatten().map(|m| ResolvedMigration { from: m.from.clone(), up: by_hash(&m.up), down: m.down.as_ref().map(by_hash), pos });
    ResolvedTable { name: t.name.clone(), key: t.key.clone(), row: t.row.clone(), from: from.collect(), of: t.of.clone() }
}

impl Codebase {
    /// A type that `tables Store { .. }` declares.
    pub(crate) fn tables_type(&self, h: &str) -> Option<TypeDef> {
        match self.try_def(h).as_deref() {
            Some(Def::Type(t)) if t.tables => Some(t.clone()),
            _ => None,
        }
    }

    /// How the declaration `set` says to make its table `field`.
    pub(crate) fn plan(&self, ns: &NsMap, set: &str, field: &str) -> Option<TableDef> {
        match self.try_def(ns.get(&member(set, field))?).as_deref() {
            Some(Def::Table(t)) if t.is_plan() => Some(t.clone()),
            _ => None,
        }
    }

    /// The sets of tables this codebase has, by name.
    pub fn table_sets(&self, ns: &NsMap) -> IndexMap<String, TableSet> {
        let mut out: IndexMap<String, TableSet> = IndexMap::new();
        for (n, h) in ns.iter().filter(|(_, h)| self.kind_of(h) == Some(crate::Kind::Table)) {
            let d = self.try_def(h);
            let Some(Def::Table(t)) = d.as_deref() else { continue };
            let Some(SetMember { field, set: Some(of) }) = &t.of else { continue };
            let up = |n: &str| n.strip_suffix(field.as_str()).and_then(|n| n.strip_suffix('.')).map(str::to_string);
            if let (Some(name), Some(made)) = (up(n), up(&t.name)) {
                out.entry(name).or_insert_with(|| TableSet { made, of: of.clone(), fields: IndexSet::new() }).fields.insert(field.clone());
            }
        }
        out
    }

    /// The names that go with a name: the tables of a set, or of a declaration of one.
    fn names_with(&self, ns: &NsMap, name: &str) -> Vec<String> {
        if let Some(s) = self.table_sets(ns).get(name) {
            return s.fields.iter().map(|f| member(name, f)).collect();
        }
        let Some(t) = ns.get(name).and_then(|h| self.tables_type(h)) else { return vec![] };
        t.record.iter().flatten().map(|(f, _)| member(name, f)).filter(|n| ns.contains_key(n)).collect()
    }

    /// The set or declaration that the table `name` is part of, with whether it is a declaration.
    fn set_with(&self, ns: &NsMap, name: &str) -> Option<(String, bool)> {
        let d = self.try_def(ns.get(name)?);
        let Some(Def::Table(t)) = d.as_deref() else { return None };
        let field = &t.of.as_ref()?.field;
        Some((name.strip_suffix(field.as_str())?.strip_suffix('.')?.to_string(), t.is_plan()))
    }

    /// An edit that renames or deletes a set does the same to its tables, and they can't be
    /// renamed or deleted on their own.
    pub(crate) fn with_members(&self, ns: &NsMap, req: &EditRequest) -> CbResult<EditRequest> {
        let alone = |n: &str, what: &str| {
            let (set, _) = self.set_with(ns, n)?;
            Some(refused(
                format!("`{n}` is a table of `{set}`, and can't be {what} on its own"),
                n,
                None,
                "part of a set",
                vec![format!("`{set}` and its tables are {what} together")],
            ))
        };
        let mut out = req.clone();
        for (from, to) in &req.renames {
            for m in self.names_with(ns, from) {
                let moved = (m.clone(), format!("{to}{}", &m[from.len()..]));
                if !out.renames.contains(&moved) {
                    out.renames.push(moved);
                }
            }
        }
        for n in &req.deletes {
            for m in self.names_with(ns, n) {
                if !out.deletes.contains(&m) {
                    out.deletes.push(m);
                }
            }
        }
        for (from, _) in &req.renames {
            let with_set = self.set_with(ns, from).is_none_or(|(set, _)| req.renames.iter().any(|(a, _)| *a == set));
            if let Some(e) = (!with_set).then(|| alone(from, "renamed")).flatten() {
                return Err(e);
            }
        }
        for n in &req.deletes {
            let with_set = self.set_with(ns, n).is_none_or(|(set, _)| req.deletes.contains(&set));
            if let Some(e) = (!with_set).then(|| alone(n, "deleted")).flatten() {
                return Err(e);
            }
        }
        Ok(out)
    }

    /// Whether what is written may take the names it does: a set's tables are changed through
    /// it, and nothing else becomes part of one.
    pub(crate) fn check_set_names(&self, ns: &NsMap, decls: &[Decl]) -> CbResult<()> {
        let sets = self.table_sets(ns);
        for d in decls {
            let name = d.name();
            if let Some((set, plan)) = self.set_with(ns, name) {
                let help = match plan {
                    true => format!("change it in `tables {set} {{ .. }}`"),
                    false => "it is made as the library that declares it says, and changes when that does".to_string(),
                };
                return Err(refused(
                    format!("`{name}` is a table of `{set}`, and can't be written on its own"),
                    name,
                    Some(d.pos()),
                    "part of a set",
                    vec![help],
                ));
            }
            let is_set = sets.contains_key(name);
            let is_decl = ns.get(name).is_some_and(|h| self.tables_type(h).is_some());
            if (is_set && !matches!(d, Decl::Set { .. })) || (is_decl && !matches!(d, Decl::Tables { .. })) {
                return Err(refused(
                    format!("`{name}` is a set of tables, and this would replace it with something else"),
                    name,
                    Some(d.pos()),
                    "a set has this name",
                    vec![format!("to give it up, with its tables: `shadow delete {name}`")],
                ));
            }
            let (own, tables): (Vec<String>, Vec<String>) = match d {
                Decl::Tables { members, .. } => {
                    (if is_decl { self.names_with(ns, name) } else { vec![] }, members.iter().map(|m| member(name, &m.name)).collect())
                }
                _ => continue,
            };
            taken(ns, &own, &tables, name, d.pos())?;
        }
        Ok(())
    }

    /// The set that `tables <name>: <of>` makes. `full` are the names that `of` may stand for.
    pub(crate) fn set_to_make(&self, ns: &NsMap, name: &str, of: &str, full: &[String], pos: Pos, decls: &[Decl]) -> CbResult<ToMake> {
        let found = full.iter().find_map(|f| {
            let here = decls.iter().find_map(|d| match d {
                Decl::Tables { name, members, .. } if name == f => Some(members.iter().map(|m| m.name.clone()).collect::<Vec<_>>()),
                _ => None,
            });
            let fields = here.or_else(|| Some(fields_of(&self.tables_type(ns.get(f)?)?)))?;
            Some((f.clone(), fields))
        });
        let Some((of, fields)) = found else {
            let known: Vec<String> = ns.iter().filter(|(_, h)| self.tables_type(h).is_some()).map(|(n, _)| n.clone()).collect();
            let help = match shadow_lang::resolve::suggest(of, &known).first().or(known.first()) {
                Some(n) => format!("did you mean `{n}`?"),
                None => "a library, or this codebase, declares one with `tables Store { users: Table<Text, User> }`".into(),
            };
            return Err(refused(format!("`{of}` is not a declaration of tables"), name, Some(pos), "nothing to make", vec![help]));
        };
        let sets = self.table_sets(ns);
        let own = sets.get(name);
        let made = match own {
            Some(s) => s.made.clone(),
            None => {
                // Its grant, `Db<acct.*>`, must mean its own tables and no other.
                let tables: Vec<String> = ns
                    .values()
                    .filter_map(|h| match self.try_def(h).as_deref() {
                        Some(Def::Table(t)) if !t.is_plan() => Some(t.name.clone()),
                        _ => None,
                    })
                    .collect();
                let free = |m: &String| !tables.iter().any(|t| t.strip_prefix(m.as_str()).is_some_and(|r| r.starts_with('.')));
                std::iter::once(name.to_string()).chain((2u32..).map(|i| format!("{name}~{i}"))).find(free).unwrap_or_else(|| name.to_string())
            }
        };
        let had: Vec<String> = own.into_iter().flat_map(|s| s.fields.iter().map(|f| member(name, f))).collect();
        taken(ns, &had, &fields.iter().map(|f| member(name, f)).collect::<Vec<_>>(), name, pos)?;
        Ok(ToMake { made, of, fields, pos })
    }

    /// `Db<acct.*>` is a grant for the tables of the set `acct`, so no other table may be made
    /// with a name that it covers.
    pub(crate) fn check_sets(&self, ns: &NsMap) -> CbResult<()> {
        let sets = self.table_sets(ns);
        if sets.is_empty() {
            return Ok(());
        }
        let own: HashSet<String> = sets.values().flat_map(|s| s.fields.iter().map(|f| member(&s.made, f))).collect();
        for (n, h) in ns.iter().filter(|(_, h)| self.kind_of(h) == Some(crate::Kind::Table)) {
            let d = self.try_def(h);
            let Some(Def::Table(t)) = d.as_deref().filter(|d| !matches!(d, Def::Table(t) if t.is_plan())) else { continue };
            let inside = |s: &crate::TableSet| t.name.strip_prefix(s.made.as_str()).and_then(|r| r.strip_prefix('.')).is_some();
            let within = |s: &crate::TableSet| t.of.as_ref().is_some_and(|m| t.name == member(&s.made, &m.field)) && own.contains(&t.name);
            if let Some((set, s)) = sets.iter().find(|(_, s)| inside(s) && !within(s)) {
                return Err(refused(
                    format!("`{n}` can't be a table: `Db<{}>` stands for the tables of the set `{set}`, and would cover it", set_target(&s.made)),
                    n,
                    None,
                    "named like a table of the set",
                    vec![format!("give the table a name that doesn't start with `{}.`", s.made)],
                ));
            }
        }
        Ok(())
    }
}

/// The tables a declaration's type has.
pub(crate) fn fields_of(t: &TypeDef) -> Vec<String> {
    t.record.iter().flatten().filter(|(_, t)| matches!(t, Type::Named { h, .. } if h == "Table")).map(|(f, _)| f.clone()).collect()
}

/// Refuses a set whose tables would take names that something else has.
fn taken(ns: &NsMap, own: &[String], tables: &[String], set: &str, pos: Pos) -> CbResult<()> {
    let Some(n) = tables.iter().find(|t| ns.contains_key(*t) && !own.contains(t)) else { return Ok(()) };
    Err(err_with(
        "exists",
        format!("`{set}` has a table named `{n}`, and that name is taken"),
        obj(&[("name", json!(n)), ("def", json!(set)), ("line", json!(pos.line))]),
        DiagParts::default().id("S0918").label("name in use").help(vec![Help::msg(format!("rename or delete `{n}` first, or give the set another name"))]),
    ))
}

/// The fields that sets give up when they are made again, as names to delete.
pub(crate) fn given_up(sets: &IndexMap<String, TableSet>, make: &IndexMap<String, ToMake>) -> Vec<String> {
    let gone = |(n, m): (&String, &ToMake)| {
        let had = sets.get(n).map(|s| s.fields.clone()).unwrap_or_default();
        had.into_iter().filter(|f| !m.fields.contains(f)).map(|f| member(n, &f)).collect::<Vec<_>>()
    };
    make.iter().flat_map(gone).collect()
}

/// What each table to make is, by name: its set, and its field in it.
pub(crate) fn tables_to_make(make: &IndexMap<String, ToMake>) -> HashMap<String, (String, String)> {
    make.iter().flat_map(|(n, m)| m.fields.iter().map(move |f| (member(n, f), (n.clone(), f.clone())))).collect()
}
