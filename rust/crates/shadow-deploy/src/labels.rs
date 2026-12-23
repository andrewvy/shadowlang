//! Data that loses its label with a version. The checker looks at one version at a time, so nothing
//! in it says that a field which was `@Personal` is plain `Text` in the next one, with all that is
//! in it by then. So whoever reviews a version is told, and a rule for what widens asks people.
//!
//! It is told of what has the same name in both versions: the parts of types, and what functions
//! give back. And of the fields of stored rows, whatever they are called. Rows go on without a
//! migration ([`shadow_runtime::grown`]) in a field with a new name (`#[was("email")]`), or in a
//! type that was made anew under the old one's name. And a database keeps what a version has no
//! room for, so a field can come back with what it held some versions ago. Where rows go by a
//! migration that somebody wrote, the checker has looked at that.

use crate::Result;
use crate::data::{cycle, uses_in};
use crate::records::{Entries, EnvRecord, Lowered};
use shadow_codebase::{Codebase, Kind, NsMap, NsNames, TableNames, libs_of, readable};
use shadow_core::ast::{Def, Label, TermDef, Type, TypeDef};
use shadow_core::hash::utf16_cmp;
use shadow_lang::core::{direct_deps, same_type, table_library, walk_type};
use shadow_lang::labels::Source;
use shadow_lang::print::Names;
use shadow_runtime::grown::same_members;
use shadow_runtime::tablecheck::{TableEvidence, tables_in};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// What an environment has when another version comes.
pub struct Before<'a> {
    pub record: &'a EnvRecord,
    /// The version served now, with its entry points and what waiting jobs run.
    pub ns: &'a NsMap,
    pub entries: &'a Entries,
    /// What was found in its database, where somebody looked.
    pub tables: &'a [TableEvidence],
}

/// The data that has a label in what an environment has, and none or a lesser one in the version
/// `is`, which has the entry points `new`.
pub async fn lowered(cb: &mut Codebase, before: &Before<'_>, (is, new): (&NsMap, &Entries)) -> Result<Vec<Lowered>> {
    let mut out = by_name(cb, (before.ns, before.entries), (is, new)).await?;
    for x in in_rows(cb, before, (is, new)).await? {
        match out.iter_mut().find(|o| o.what == x.what) {
            Some(o) => (o.was, o.now) = (o.was.max(x.was), o.now.min(x.now)),
            None => out.push(x),
        }
    }
    Ok(out)
}

/// Of the parts of types, and of what functions give back whose signature alone gives that its
/// label: the label of anything else comes from those.
async fn by_name(cb: &mut Codebase, (was, old): (&NsMap, &Entries), (is, new): (&NsMap, &Entries)) -> Result<Vec<Lowered>> {
    let (before, after) = (reached(cb, was, old).await?, reached(cb, is, new).await?);
    let (mut out, mut functions) = (vec![], vec![]);
    for (kept, (_, h)) in &before {
        let Some((name, h_now)) = after.get(kept).filter(|(_, now)| now != h) else { continue };
        match (cb.try_def(h).as_deref(), cb.try_def(h_now).as_deref()) {
            (Some(Def::Type(was)), Some(Def::Type(is))) => out.extend(labelled_parts(was).filter_map(|(at, label)| {
                let now = part_label(cb, is, at)?;
                Lowered::of(format!("{name}.{}", at.trim_end_matches("()")), label, now)
            })),
            (Some(Def::Fn(was)), Some(Def::Fn(is))) => {
                let of = |d: &TermDef| d.labels.as_ref().and_then(|l| l.ret).unwrap_or(Label::Public);
                let now = match &is.sig {
                    Type::Fn { ret, .. } => of(is).max(label_inside(cb, ret)),
                    _ => of(is),
                };
                functions.extend(Lowered::of(format!("{name}()"), of(was), now).map(|l| (h.clone(), l)));
            }
            _ => {}
        }
    }
    let hashes: Vec<String> = functions.iter().map(|(h, _)| h.clone()).collect();
    let by_signature: HashSet<String> = uses_in(cb, was, &hashes, |_, _, all| {
        let alone = |h: &&String| all.get(*h).is_some_and(|u| u.gives.contains_key(&Source::Result(h.as_str().into())));
        hashes.iter().filter(alone).cloned().collect()
    })
    .await?;
    out.extend(functions.into_iter().filter(|(h, _)| by_signature.contains(h)).map(|(_, l)| l));
    Ok(out)
}

impl Lowered {
    fn of(what: String, was: Label, now: Label) -> Option<Lowered> {
        (now < was).then(|| Lowered { what, before: None, was, now: Some(now).filter(|l| *l > Label::Public) })
    }
}

/// The types and functions with a name that the entry points of a version reach, with their hashes,
/// by what stays the same when one is edited or renamed: a type goes by the name it was made with.
async fn reached(cb: &mut Codebase, ns: &NsMap, entries: &Entries) -> Result<BTreeMap<String, (String, String)>> {
    cb.load_for_checks(ns).await?;
    let all = cb.storage_closure(entries.values()).await?;
    let libs = libs_of(ns, cb);
    let mut out = BTreeMap::new();
    for (name, h) in ns.iter().filter(|(_, h)| all.contains(cycle(h))) {
        let kept = match cb.try_def(h).as_deref() {
            Some(Def::Type(t)) if name.split_once('.').is_none_or(|(alias, _)| !libs.contains_key(alias)) => t.name.clone(),
            Some(Def::Type(_) | Def::Fn(_)) => name.clone(),
            _ => continue,
        };
        out.entry(kept).or_insert((name.clone(), h.clone()));
    }
    Ok(out)
}

/// The parts of a type that say what data has a label: `key` for a field, `send()` for what an
/// operation or the function in a field gives back.
fn labelled_parts(t: &TypeDef) -> impl Iterator<Item = (&str, Label)> {
    let whole = |at: &str| !at.strip_suffix("()").unwrap_or(at).contains(['(', '<']);
    t.labels.iter().flatten().filter(move |(at, _)| whole(at)).map(|(at, l)| (at.as_str(), *l))
}

/// The label of a part of a type, by what that says or by what is in it. None: it has no such part.
fn part_label(cb: &Codebase, t: &TypeDef, at: &str) -> Option<Label> {
    let field = at.trim_end_matches("()");
    let (_, of) = t.record.iter().flatten().find(|(f, _)| f == field)?;
    let of = match of {
        Type::Fn { ret, .. } if field != at => ret,
        t => t,
    };
    let own = labelled_parts(t).filter(|(p, _)| p.trim_end_matches("()") == field).map(|(_, l)| l).max();
    Some(own.unwrap_or(Label::Public).max(label_inside(cb, of)))
}

/// The highest label of a part of the types in this one.
fn label_inside(cb: &Codebase, t: &Type) -> Label {
    let highest = |h: &String| labelled_parts(&*cb.type_def(h)?).map(|(_, l)| l).max();
    types_in(cb, t).iter().filter_map(highest).max().unwrap_or(Label::Public)
}

/// The types that have a name in this one, at any depth.
fn types_in(cb: &Codebase, t: &Type) -> HashSet<String> {
    let (mut due, mut seen) = (vec![], HashSet::new());
    walk_type(t, &mut |t| {
        if let Type::Named { h, .. } = t {
            due.push(h.clone());
        }
    });
    while let Some(h) = due.pop() {
        if let Some(d) = cb.try_def(&h).filter(|d| matches!(**d, Def::Type(_)) && seen.insert(h)) {
            due.extend(direct_deps(&d).1);
        }
    }
    seen
}

/// Of the fields of stored rows.
async fn in_rows(cb: &mut Codebase, before: &Before<'_>, (is, new): (&NsMap, &Entries)) -> Result<Vec<Lowered>> {
    let roots = cb.with_named_tables(is, new.values().cloned().collect()).await?;
    let tables = tables_in(cb, &roots).await?;
    let now: Vec<(String, Type)> = tables.into_iter().flat_map(|(made, defs)| defs.into_iter().map(move |(_, t)| (made.clone(), t.row.clone()))).collect();
    if now.is_empty() {
        return Ok(vec![]);
    }
    let served = rows_of(cb, std::slice::from_ref(before.ns)).await?;
    let (mut lost, had) = go_on(cb, &served[0], &now);
    // What the version served now has no room for can be there from another one.
    if now.iter().any(|(table, row)| fields_in(cb, table, row).iter().any(|f| !had.contains(f))) {
        for rows in kept_from(cb, before).await? {
            lost.extend(go_on(cb, &rows, &now).0.into_iter().filter(|l| !had.contains(&l.at)));
        }
    }
    let (names, called) = (NsNames::new(cb, is, &[]), TableNames::new(cb, is));
    let name = |At { table, of, .. }: &At| {
        let name = names.type_(of).unwrap_or_default();
        // A type that a library keeps to itself has no name here.
        match called.called(table).split_once('.').filter(|_| table_library(table).is_some() && !is.contains_key(&name)) {
            Some((alias, _)) => format!("{alias}.{name}"),
            None => name,
        }
    };
    let mut out: BTreeMap<String, Lowered> = BTreeMap::new();
    for l in lost {
        let Some(x) = Lowered::of(format!("{}.{}", name(&l.at), l.at.field), l.was, l.now) else { continue };
        let x = Lowered { before: Some(l.before).filter(|b| *b != l.at.field), ..x };
        out.entry(x.what.clone()).and_modify(|o| (o.was, o.now) = (o.was.max(x.was), o.now.min(x.now))).or_insert(x);
    }
    let mut out: Vec<Lowered> = out.into_values().collect();
    out.sort_by(|a, b| utf16_cmp(&a.what, &b.what));
    Ok(out)
}

/// The types of the rows of tables, by the names that those were made with.
type Rows = BTreeMap<String, Type>;

/// Those of these versions, the tables that their libraries keep to themselves included. What is not
/// known of their code is read together: most of it, one has as the other.
async fn rows_of(cb: &mut Codebase, versions: &[NsMap]) -> Result<Vec<Rows>> {
    let kind = |cb: &Codebase, h: &String, one_of: &[Kind]| cb.kind_of(h).is_none_or(|k| one_of.contains(&k));
    let of = |cb: &Codebase, one_of: &[Kind]| versions.iter().flat_map(|ns| ns.values()).filter(|h| kind(cb, h, one_of)).cloned().collect::<Vec<_>>();
    let read = of(cb, &[Kind::Lib, Kind::Table]);
    cb.load_defs(read).await?;
    let own =
        |cb: &Codebase, ns: &NsMap| libs_of(ns, cb).values().flat_map(|p| p.tables.iter().flatten().map(|(_, h)| h.clone()).collect::<Vec<_>>()).collect();
    let tables: Vec<Vec<String>> = versions.iter().map(|ns| own(cb, ns)).collect();
    cb.load_shallow(of(cb, &[Kind::Table]).iter().chain(tables.iter().flatten())).await?;
    let row = |h: &String| match cb.try_def(h).as_deref() {
        Some(Def::Table(t)) => Some((t.name.clone(), t.row.clone())),
        _ => None,
    };
    Ok(versions.iter().zip(&tables).map(|(ns, own)| ns.values().chain(own).filter_map(row).collect()).collect())
}

/// The rows that a database can have kept something of beside those of the version served now: what
/// the versions had that the environment can go back or forward to, and what was found in a table
/// that the version served now doesn't use.
async fn kept_from(cb: &mut Codebase, before: &Before<'_>) -> Result<Vec<Rows>> {
    let rec = before.record;
    let others: BTreeSet<&String> = rec.history.iter().chain(&rec.rolled_back).filter(|v| rec.ns.as_ref() != Some(v)).collect();
    let mut versions = vec![];
    for v in others {
        versions.extend(readable(cb.get_ns(v).await)?);
    }
    let mut out = match readable(rows_of(cb, &versions).await)? {
        Some(all) => all,
        // The code of one is gone, so nothing can go to that. The others are as they were.
        None => {
            let mut all = vec![];
            for ns in versions.chunks(1) {
                all.extend(readable(rows_of(cb, ns).await)?.into_iter().flatten());
            }
            all
        }
    };
    for t in before.tables.iter().filter(|t| t.back == Some(true)) {
        for shape in &t.shapes {
            if readable(cb.load_shallow([shape]).await)?.is_some() {
                out.push(Rows::from([(t.name.clone(), Type::Named { h: shape.clone(), args: None })]));
            }
        }
    }
    Ok(out)
}

/// A field of the rows of a table, at any depth.
#[derive(Clone, PartialEq, Eq, Hash)]
struct At {
    /// The table, by the name it was made with.
    table: String,
    /// The type that has the field.
    of: String,
    field: String,
}

/// A field with a lower label than the one had whose values it takes over.
struct Lost {
    at: At,
    /// What it was called.
    before: String,
    was: Label,
    now: Label,
}

/// All fields of the rows of a table.
fn fields_in(cb: &Codebase, table: &str, row: &Type) -> HashSet<At> {
    let of = |h: String| {
        let t = cb.type_def(&h)?;
        let at = |f: &String| At { table: table.into(), of: h.clone(), field: f.clone() };
        Some(t.record.iter().flatten().map(|(f, _)| at(f)).collect::<Vec<_>>())
    };
    types_in(cb, row).into_iter().filter_map(of).flatten().collect()
}

/// What becomes of the fields of the rows `was` in the rows `now`, without a migration written for
/// them: those that lose a label, and all fields of `now` that take over what one had.
fn go_on(cb: &Codebase, was: &Rows, now: &[(String, Type)]) -> (Vec<Lost>, HashSet<At>) {
    let (mut lost, mut had) = (vec![], HashSet::new());
    for (table, is) in now {
        let Some(was) = was.get(table) else { continue };
        let mut g = GoesOn { cb, table, seen: BTreeSet::new(), lost: vec![], had: HashSet::new() };
        g.follow(was, is, Label::Public);
        lost.append(&mut g.lost);
        had.extend(g.had);
    }
    (lost, had)
}

struct GoesOn<'a> {
    cb: &'a Codebase,
    table: &'a str,
    /// The types that were gone through, each with what it is now and the label of what that is in.
    seen: BTreeSet<(String, String, Label)>,
    lost: Vec<Lost>,
    had: HashSet<At>,
}

impl GoesOn<'_> {
    /// `within`: the label of what holds this in the later rows.
    fn follow(&mut self, was: &Type, is: &Type, within: Label) {
        let (h, h2) = match (was, is) {
            (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => return self.follow(a, b, within),
            (Type::Named { h, args }, Type::Named { h: h2, args: args2 }) => {
                for (a, b) in args.iter().flatten().zip(args2.iter().flatten()) {
                    self.follow(a, b, within);
                }
                (h, h2)
            }
            _ => return,
        };
        if !self.seen.insert((h.clone(), h2.clone(), within)) {
            return;
        }
        let (Some(was), Some(now)) = (self.cb.type_def(h), self.cb.type_def(h2)) else { return };
        for (a, b) in same_members(&was, &now) {
            if let (Some(t), Some(t2)) = (field(&was, a), field(&now, b)) {
                let (label, own) = (label_of(&was, a), within.max(label_of(&now, b)));
                let now = own.max(self.least(t, t2));
                let at = At { table: self.table.into(), of: h2.clone(), field: b.into() };
                if label > now {
                    self.lost.push(Lost { at: at.clone(), before: a.into(), was: label, now });
                }
                self.had.insert(at);
                self.follow(t, t2, own);
            }
            for (t, t2) in arguments(&was, a).iter().zip(arguments(&now, b)) {
                self.follow(t, t2, within);
            }
        }
    }

    /// The lowest label that something in here has in the later rows by what it is in there. What
    /// doesn't go on, or only by a migration, has none to lose.
    fn least(&self, was: &Type, is: &Type) -> Label {
        [Label::Public, Label::Personal].into_iter().find(|most| self.has_up_to(*most, was, is)).unwrap_or(Label::Secret)
    }

    fn has_up_to(&self, most: Label, was: &Type, is: &Type) -> bool {
        let (mut due, mut seen) = (vec![(was.clone(), is.clone())], HashSet::new());
        while let Some(two) = due.pop() {
            match two {
                (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => due.push((*a, *b)),
                (Type::Named { h, .. }, Type::Named { h: h2, .. }) => {
                    let (Some(was), Some(now)) = (self.cb.type_def(&h), self.cb.type_def(&h2)) else {
                        if same_type(&h, &h2) {
                            return true;
                        }
                        continue;
                    };
                    if !seen.insert((h, h2)) {
                        continue;
                    }
                    for (a, b) in same_members(&was, &now) {
                        match (field(&was, a), field(&now, b)) {
                            (Some(t), Some(t2)) if label_of(&now, b) <= most => due.push((t.clone(), t2.clone())),
                            (Some(_), Some(_)) => {}
                            // Which of its constructors a value has says something already.
                            _ => return true,
                        }
                    }
                }
                // The type that has this field, which is looked at already.
                (Type::SelfRef { .. }, Type::SelfRef { .. }) => {}
                (a, b) if a == b => return true,
                _ => {}
            }
        }
        false
    }
}

fn field<'t>(t: &'t TypeDef, name: &str) -> Option<&'t Type> {
    t.record.iter().flatten().find(|(f, _)| f == name).map(|(_, t)| t)
}

/// What a constructor holds. No constructor by that name: nothing.
fn arguments<'t>(t: &'t TypeDef, constructor: &str) -> &'t [Type] {
    t.variants.iter().flatten().find(|(c, _)| c == constructor).map_or(&[], |(_, ts)| ts)
}

fn label_of(t: &TypeDef, field: &str) -> Label {
    t.labels.as_ref().and_then(|l| l.get(field)).copied().unwrap_or(Label::Public)
}
