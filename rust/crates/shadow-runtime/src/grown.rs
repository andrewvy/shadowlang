//! Rows whose type only got more optional fields, other names for its fields, or other labels,
//! move without a migration written for them.
//!
//! `type Task = { title: Text }` that becomes `type Task = { title: Text, due: Option<Text> }`
//! has one way up, with `None` for `due`, and one way down, without it. So such a pair of shapes
//! has edges between them as if the table had declared both migrations. What an edge does is
//! written in place of its function's hash, so the database's own record of its migrations
//! ([`crate::tables::Edge`]) is enough to go back along one:
//!
//!   +{"add":["due"]}                          up: due is None
//!   -{"add":["due"]}                          down: no due
//!   +{"in":{"lines":{"add":["note"]}}}        up: every row's lines get a note
//!   +{"was":{"code":"sku"}}                   up: what was `sku` is `code`
//!   -{"was":{"code":"sku"}}                   down: it is `sku` again
//!   +{}                                       up: only labels changed, so the rows stay as they are
//!
//! That a field has another name now, its type says: `#[was("sku")] code: Text`. A type with a
//! field less, a field of another type, or a new field that isn't optional has no such edges: what
//! to do with those is the app's to say.

use crate::tables::{Edge, row_tag};
use crate::value::{Str, Value};
use serde::{Deserialize, Serialize};
use shadow_core::ast::{Def, Type, TypeDef, plain_name};
use shadow_lang::core::same_type;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// What a value's type got.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grown {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    add: Vec<String>,
    /// The fields with another name, each with the one it had.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    was: BTreeMap<String, String>,
    /// The fields with values whose type got something itself, by the names they have now.
    #[serde(default, rename = "in", skip_serializing_if = "BTreeMap::is_empty")]
    within: BTreeMap<String, Grown>,
}

impl Grown {
    /// The fields with another name at any depth, each as (what it was, what it is).
    fn renamed(&self, was: &str, now: &str, out: &mut Vec<(String, String)>) {
        out.extend(self.was.iter().map(|(n, o)| (format!("{was}{o}"), format!("{now}{n}"))));
        for (f, g) in &self.within {
            let old = self.was.get(f).unwrap_or(f);
            g.renamed(&format!("{was}{old}."), &format!("{now}{f}."), out);
        }
    }
}

/// Finds a definition by its hash.
pub type Find<'a> = &'a dyn Fn(&str) -> Option<Arc<Def>>;

/// The edges between two shapes, if `to` is `from` with more optional fields, or fields that say
/// what they were called in it, whatever their labels. None if it isn't.
pub fn grown_edges(find: Find, from: &Type, to: &Type) -> Option<[Edge; 2]> {
    let grown = Growing { find, pairs: HashMap::new(), guess: None }.grow(from, to, 0)?;
    let how = serde_json::to_string(&grown).ok()?;
    let (from, to) = (row_tag(from), row_tag(to));
    Some([Edge { from: from.clone(), to: to.clone(), fn_: format!("+{how}") }, Edge { from: to, to: from, fn_: format!("-{how}") }])
}

/// Whether an edge of [`grown_edges`] leaves every row as it is.
pub fn changes_nothing(f: &str) -> bool {
    matches!(f, "+{}" | "-{}")
}

/// `v` moved along an edge of [`grown_edges`]. None if `f` is a function's hash.
pub fn along(f: &str, v: &Value) -> Option<Value> {
    let (up, how) = match f.split_at_checked(1)? {
        ("+", how) => (true, how),
        ("-", how) => (false, how),
        _ => return None,
    };
    Some(convert(&serde_json::from_str(how).ok()?, up, v))
}

/// A field that has another name after a way along edges, with the fields it is in: `lines.sku`
/// is now `lines.code`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Renamed {
    pub was: String,
    pub now: String,
}

/// The fields that have another name after a way along edges.
pub fn renamed<'a>(way: impl IntoIterator<Item = &'a Edge>) -> Vec<Renamed> {
    let mut all: Vec<Renamed> = vec![];
    for e in way {
        let Some((up, how)) = e.fn_.split_at_checked(1).filter(|(up, _)| matches!(*up, "+" | "-")) else { continue };
        let Ok(g) = serde_json::from_str::<Grown>(how) else { continue };
        let mut step = vec![];
        g.renamed("", "", &mut step);
        for (was, now) in step {
            let (from, to) = if up == "+" { (was, now) } else { (now, was) };
            match all.iter_mut().find(|r| r.now == from) {
                Some(known) => known.now = to,
                None => all.push(Renamed { was: from, now: to }),
            }
        }
    }
    all.retain(|r| r.was != r.now);
    all
}

/// A field that may be another one under a new name: the type it is in, and its two names.
#[derive(Clone, Debug, PartialEq)]
pub struct Rename {
    pub type_: String,
    pub was: String,
    pub now: String,
}

/// The fields that would have to be other ones under a new name for rows of `from` to become rows
/// of `to` without a migration. Empty if that is not all there is between the two, or if it could
/// be said in more than one way.
pub fn renames_missing(find: Find, from: &Type, to: &Type) -> Vec<Rename> {
    let mut g = Growing { find, pairs: HashMap::new(), guess: Some(vec![]) };
    if g.grow(from, to, 0).is_none() {
        return vec![];
    }
    g.guess.unwrap_or_default()
}

/// Types nested deeper than this are left to the app.
const DEPTH: usize = 32;

struct Growing<'a> {
    find: Find<'a>,
    /// What came out for two types, by their hashes.
    pairs: HashMap<(String, String), Option<Grown>>,
    /// The new names that fields don't say but may have, when those are looked for.
    guess: Option<Vec<Rename>>,
}

impl Growing<'_> {
    fn types(&self, a: &str, b: &str) -> Option<(Arc<Def>, Arc<Def>)> {
        Some(((self.find)(a)?, (self.find)(b)?))
    }

    fn grow(&mut self, from: &Type, to: &Type, depth: usize) -> Option<Grown> {
        if self.alike(from, to, &mut HashSet::new()) {
            return Some(Grown::default());
        }
        match (from, to) {
            (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => self.grow(a, b, depth),
            (Type::Named { h, args }, Type::Named { h: h2, args: args2 }) if args == args2 && depth < DEPTH => {
                let pair = (h.clone(), h2.clone());
                if let Some(known) = self.pairs.get(&pair) {
                    return known.clone();
                }
                let (was, now) = self.types(h, h2)?;
                let grown = match (&*was, &*now) {
                    (Def::Type(was), Def::Type(now)) => self.grow_record(was, now, depth),
                    _ => None,
                };
                self.pairs.insert(pair, grown.clone());
                grown
            }
            _ => None,
        }
    }

    fn grow_record(&mut self, was: &TypeDef, now: &TypeDef, depth: usize) -> Option<Grown> {
        if !same_name(was, now) || was.opaque.is_some() || now.opaque.is_some() {
            return None;
        }
        let (old, new) = (was.record.as_ref()?, now.record.as_ref()?);
        let mut out = Grown { was: self.new_names(now, old, new), ..Grown::default() };
        for (f, t) in old {
            let (f2, t2) = new.iter().find(|(f2, _)| out.was.get(f2).unwrap_or(f2) == f)?;
            // A type inside itself is another type than before all the way down.
            if t.names_itself() {
                return None;
            }
            let g = self.grow(t, t2, depth + 1)?;
            if g != Grown::default() {
                out.within.insert(f2.clone(), g);
            }
        }
        for (f, t) in new.iter().filter(|(f, _)| !has(old, f) && !out.was.contains_key(f)) {
            if !matches!(t, Type::Option { .. }) {
                return None;
            }
            out.add.push(f.clone());
        }
        Some(out)
    }

    /// The fields of `now` that have another name in `old`, each with that name.
    fn new_names(&mut self, now: &TypeDef, old: &[(String, Type)], new: &[(String, Type)]) -> BTreeMap<String, String> {
        let said = |f: &String| now.was.as_ref()?.get(f)?.iter().find(|o| has(old, o) && !has(new, o));
        let mut out: BTreeMap<String, String> = new.iter().filter(|(f, _)| !has(old, f)).filter_map(|(f, _)| Some((f.clone(), said(f)?.clone()))).collect();
        if self.guess.is_none() {
            return out;
        }
        // One field went, and one of those that came has its type: more could go together in several ways.
        let gone: Vec<_> = old.iter().filter(|(f, _)| !has(new, f) && !out.values().any(|o| o == f)).collect();
        let [(was, t)] = gone[..] else { return out };
        let came: Vec<_> = new.iter().filter(|(f, _)| !has(old, f) && !out.contains_key(f)).collect();
        let came: Vec<_> = came.into_iter().filter(|(_, t2)| self.alike(t, t2, &mut HashSet::new())).collect();
        if let ([(is, _)], Some(guess)) = (&came[..], &mut self.guess) {
            guess.push(Rename { type_: plain_name(&now.name).to_string(), was: was.clone(), now: is.clone() });
            out.insert(is.clone(), was.clone());
        }
        out
    }

    /// Whether two types have the same values: they, and the types in them, differ in nothing
    /// but labels. `seen` has the types that are being compared, or are known to be.
    fn alike(&self, a: &Type, b: &Type, seen: &mut HashSet<(String, String)>) -> bool {
        if a == b {
            return true;
        }
        match (a, b) {
            (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => self.alike(a, b, seen),
            (Type::Named { h, args }, Type::Named { h: h2, args: args2 }) => {
                let (args, args2) = (args.as_deref().unwrap_or_default(), args2.as_deref().unwrap_or_default());
                self.all_alike(args, args2, seen)
                    && (same_type(h, h2)
                        || !seen.insert((h.clone(), h2.clone()))
                        || self.types(h, h2).is_some_and(|(was, now)| match (&*was, &*now) {
                            (Def::Type(was), Def::Type(now)) => self.alike_inside(was, now, seen),
                            _ => false,
                        }))
            }
            _ => false,
        }
    }

    fn all_alike(&self, a: &[Type], b: &[Type], seen: &mut HashSet<(String, String)>) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.alike(a, b, seen))
    }

    fn alike_inside(&self, was: &TypeDef, now: &TypeDef, seen: &mut HashSet<(String, String)>) -> bool {
        let fields = |a: &[(String, Type)], b: &[(String, Type)], seen: &mut _| {
            a.len() == b.len() && a.iter().all(|(f, t)| b.iter().any(|(f2, t2)| f2 == f && self.alike(t, t2, seen)))
        };
        // In the same order, which is how values compare: a `Map` in a row is kept in its keys' order.
        let variants = |a: &[(String, Vec<Type>)], b: &[(String, Vec<Type>)], seen: &mut _| {
            a.len() == b.len() && a.iter().zip(b).all(|((c, ts), (c2, ts2))| c == c2 && self.all_alike(ts, ts2, seen))
        };
        same_name(was, now)
            && was.opaque.is_some() == now.opaque.is_some()
            // Another opaque type that has this one's name by now lets in other values.
            && (was.opaque.is_none() || was.name == now.name)
            && match (&was.record, &now.record, &was.variants, &now.variants) {
                (Some(a), Some(b), None, None) => fields(a, b, seen),
                (None, None, Some(a), Some(b)) => variants(a, b, seen),
                _ => false,
            }
    }
}

/// Whether this is one type that was edited.
fn same_name(was: &TypeDef, now: &TypeDef) -> bool {
    plain_name(&was.name) == plain_name(&now.name) && was.params == now.params
}

fn has(fields: &[(String, Type)], f: &str) -> bool {
    fields.iter().any(|(f2, _)| f2 == f)
}

fn convert(g: &Grown, up: bool, v: &Value) -> Value {
    match v {
        Value::List(xs) => Value::list(xs.iter().map(|x| convert(g, up, x)).collect()),
        // The value of an `Option`: `grow` goes into no other type with constructors.
        Value::Ctor(c) => Value::ctor(&c.c, c.a.iter().map(|x| convert(g, up, x)).collect()),
        Value::Rec(r) => {
            let mut out: crate::value::Fields = r
                .iter()
                .filter(|(f, _)| up || !g.add.iter().any(|a| a == f.as_str()))
                .map(|(f, x)| {
                    let f = f.as_str();
                    let (now, was) = if up { (g.was.iter().find(|(_, o)| *o == f).map_or(f, |(n, _)| n), f) } else { (f, g.was.get(f).map_or(f, |o| o)) };
                    (Str::from(if up { now } else { was }), g.within.get(now).map_or_else(|| x.clone(), |g| convert(g, up, x)))
                })
                .collect();
            if up {
                out.extend(g.add.iter().map(|f| (Str::from(f.as_str()), Value::none())));
            }
            Value::rec(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn named(h: &str) -> Type {
        Type::Named { h: h.into(), args: None }
    }

    fn option(a: Type) -> Type {
        Type::Option { a: Box::new(a) }
    }

    fn list(a: Type) -> Type {
        Type::List { a: Box::new(a) }
    }

    /// A type's hash, name and fields.
    type Made<'a> = (&'a str, &'a str, &'a [(&'a str, Type)]);

    fn defs(types: &[Made]) -> HashMap<String, Arc<Def>> {
        let def = |name: &str, fields: &[(&str, Type)]| {
            let fields: Vec<_> = fields.iter().map(|(f, t)| (f.to_string(), t.clone())).collect();
            Def::Type(serde_json::from_value(json!({ "name": name, "record": fields })).unwrap())
        };
        types.iter().map(|(h, name, fields)| (h.to_string(), Arc::new(def(name, fields)))).collect()
    }

    fn way(types: &[Made]) -> Option<[Edge; 2]> {
        let defs = defs(types);
        grown_edges(&|h| defs.get(h).cloned(), &named("old"), &named("new"))
    }

    #[test]
    fn new_optional_fields_have_a_way_up_and_down_at_any_depth() {
        let [up, down] = way(&[
            ("old", "Order", &[("id", Type::Int), ("lines", list(named("line1")))]),
            ("new", "Order", &[("note", option(Type::Text)), ("id", Type::Int), ("lines", list(named("line2")))]),
            ("line1", "Line", &[("sku", Type::Text)]),
            ("line2", "Line", &[("sku", Type::Text), ("size", option(Type::Int))]),
        ])
        .unwrap();
        assert_eq!((up.from.as_str(), up.to.as_str(), up.fn_.as_str()), ("old", "new", r#"+{"add":["note"],"in":{"lines":{"add":["size"]}}}"#));
        assert_eq!((down.from.as_str(), down.to.as_str()), ("new", "old"));
        let rec = |fields: Vec<(&str, Value)>| Value::rec(fields.into_iter().map(|(f, v)| (Str::from(f), v)).collect::<crate::value::Fields>());
        let old = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![rec(vec![("sku", Value::text("a"))])]))]);
        let new = along(&up.fn_, &old).unwrap();
        let line = rec(vec![("sku", Value::text("a")), ("size", Value::none())]);
        let want = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![line])), ("note", Value::none())]);
        assert!(crate::value::value_equals(&new, &want));
        assert!(crate::value::value_equals(&along(&down.fn_, &new).unwrap(), &old));
        assert!(along("sh2_00", &old).is_none(), "a function's hash is not such an edge");
    }

    /// What the edges between the types `old` and `new` do, given what each hash is the type of.
    fn moves(types: &[(&str, serde_json::Value)]) -> Option<[String; 2]> {
        let def = |j: &serde_json::Value| Arc::new(Def::Type(serde_json::from_value(j.clone()).unwrap()));
        let defs: HashMap<String, Arc<Def>> = types.iter().map(|(h, j)| (h.to_string(), def(j))).collect();
        grown_edges(&|h| defs.get(h).cloned(), &named("old"), &named("new")).map(|es| es.map(|e| e.fn_))
    }

    #[test]
    fn other_labels_leave_rows_as_they_are() {
        let label = |f: &str, l: &str| json!({ f: l });
        let note = json!({ "name": "Note", "record": [["text", Type::Text]] });
        let secret = json!({ "name": "Note", "record": [["text", Type::Text]], "labels": label("text", "Secret") });
        let stay = Some(["+{}".to_string(), "-{}".to_string()]);
        assert_eq!(moves(&[("old", note.clone()), ("new", secret.clone())]), stay, "a label more");
        assert_eq!(moves(&[("old", secret.clone()), ("new", note.clone())]), stay, "a label less");

        // The rows of a type that holds one whose labels changed are the same rows too.
        let of = |t: Type| json!({ "name": "Page", "record": [["notes", t]] });
        let page = |h: &str| Type::Named { h: "listed".into(), args: Some(vec![named(h)]) };
        let listed = json!({ "name": "Listed", "params": ["a"], "record": [["all", list(Type::Param { i: 0 })]] });
        let either = |h: &str| json!({ "name": "Either", "variants": [["Empty", []], ["Full", [Type::Int, named(h)]]] });
        for (what, t) in [("a field", (|a| a) as fn(Type) -> Type), ("a list", list), ("an option", option)] {
            let types = [("old", of(t(named("n1")))), ("new", of(t(named("n2")))), ("n1", note.clone()), ("n2", secret.clone())];
            assert_eq!(moves(&types), stay, "{what}");
        }
        let types = [("old", of(page("n1"))), ("new", of(page("n2"))), ("listed", listed), ("n1", note.clone()), ("n2", secret.clone())];
        assert_eq!(moves(&types), stay, "a type's argument");
        let types = [("old", of(named("e1"))), ("new", of(named("e2"))), ("e1", either("n1")), ("e2", either("n2")), ("n1", note), ("n2", secret)];
        assert_eq!(moves(&types), stay, "a constructor's argument");

        // Also those of types that no other change is seen in: opaque ones, and ones inside themselves.
        let tree = |labels| json!({ "name": "Tree", "record": [["by", Type::Text], ["parts", list(Type::SelfRef { args: None })]], "labels": labels });
        assert_eq!(moves(&[("old", tree(label("by", "Personal"))), ("new", tree(label("by", "Secret")))]), stay, "a type inside itself");
        let token = |opaque: Option<&[&str]>, labels| json!({ "name": "Token", "record": [["raw", Type::Text]], "opaque": opaque, "labels": labels });
        let (plain, hidden) = (serde_json::Value::Null, label("raw", "Secret"));
        assert_eq!(moves(&[("old", token(Some(&[]), plain.clone())), ("new", token(Some(&["token.make"]), hidden.clone()))]), stay, "an opaque type");
        assert_eq!(moves(&[("old", token(None, plain)), ("new", token(Some(&[]), hidden))]), None, "a type that became opaque");
    }

    #[test]
    fn what_was_both_and_is_a_pair_leaves_rows_as_they_are() {
        let row = |h: &str| json!({ "name": "Row", "record": [["at", Type::Named { h: h.into(), args: Some(vec![Type::Int, Type::Int]) }]] });
        let (pair, _) = shadow_lang::core::pairs().next().unwrap();
        assert_eq!(moves(&[("old", row("Both")), ("new", row(pair))]), Some(["+{}".to_string(), "-{}".to_string()]));
    }

    #[test]
    fn types_that_order_or_allow_other_values_are_more_than_a_label_apart() {
        let row = |h: &str| json!({ "name": "Row", "record": [["of", named(h)]] });
        let level = |names: &[&str], label: &str| {
            let variants: Vec<_> = names.iter().map(|n| json!([n, [Type::Int]])).collect();
            json!({ "name": "Level", "variants": variants, "labels": { "Low.0": label } })
        };
        let moved = |was, now| moves(&[("old", row("t1")), ("new", row("t2")), ("t1", was), ("t2", now)]);
        assert!(moved(level(&["Low", "High"], "Personal"), level(&["Low", "High"], "Secret")).is_some());
        assert_eq!(moved(level(&["Low", "High"], "Personal"), level(&["High", "Low"], "Personal")), None, "constructors in another order");

        // `Email~2` was made as `Email` too, once the first had another name.
        let email = |made: &str, opaque: bool| json!({ "name": made, "record": [["raw", Type::Text]], "opaque": opaque.then_some([(); 0]) });
        assert_eq!(moved(email("Email", true), email("Email~2", true)), None, "another opaque type");
        assert!(moved(email("Email", false), email("Email~2", false)).is_some(), "whoever has a text can make either");
    }

    #[test]
    fn a_label_and_a_new_optional_field_come_together() {
        let line = |labels, more: &[(&str, Type)]| {
            let record: Vec<_> = [("sku", Type::Text)].iter().chain(more).cloned().collect();
            json!({ "name": "Line", "record": record, "labels": labels })
        };
        let order = |h: &str| json!({ "name": "Order", "record": [["lines", list(named(h))], ["first", option(named(h))]] });
        let size = [("size", option(Type::Int))];
        let now = line(json!({ "sku": "Personal", "size": "Secret" }), &size);
        let types = [("old", order("l1")), ("new", order("l2")), ("l1", line(serde_json::Value::Null, &[])), ("l2", now)];
        let how = r#"{"in":{"first":{"add":["size"]},"lines":{"add":["size"]}}}"#;
        assert_eq!(moves(&types), Some([format!("+{how}"), format!("-{how}")]));
    }

    #[test]
    fn a_field_that_says_what_it_was_moves_with_its_values_at_any_depth() {
        let line = |fields: serde_json::Value, was| json!({ "name": "Line", "record": fields, "was": was });
        let order = |f: &str, h: &str, was| json!({ "name": "Order", "record": [[f, list(named(h))], ["id", Type::Int]], "was": was });
        let types = [
            ("old", order("lines", "l1", json!(null))),
            ("new", order("items", "l2", json!({ "items": ["lines"] }))),
            ("l1", line(json!([["sku", Type::Text]]), json!(null))),
            ("l2", line(json!([["code", Type::Text], ["size", option(Type::Int)]]), json!({ "code": ["ref", "sku"] }))),
        ];
        let [up, down] = moves(&types).unwrap();
        assert_eq!(up, r#"+{"was":{"items":"lines"},"in":{"items":{"add":["size"],"was":{"code":"sku"}}}}"#);
        let rec = |fields: Vec<(&str, Value)>| Value::rec(fields.into_iter().map(|(f, v)| (Str::from(f), v)).collect::<crate::value::Fields>());
        let old = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![rec(vec![("sku", Value::text("a"))])]))]);
        let new = along(&up, &old).unwrap();
        let item = rec(vec![("code", Value::text("a")), ("size", Value::none())]);
        assert!(crate::value::value_equals(&new, &rec(vec![("id", Value::Int(1)), ("items", Value::list(vec![item]))])));
        assert!(crate::value::value_equals(&along(&down, &new).unwrap(), &old));

        let edge = |f: &str| Edge { from: String::new(), to: String::new(), fn_: f.into() };
        let said = |way: &[&str]| renamed(&way.iter().map(|f| edge(f)).collect::<Vec<_>>()).into_iter().map(|r| (r.was, r.now)).collect::<Vec<_>>();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(said(&[&up]), [pair("lines", "items"), pair("lines.sku", "items.code")]);
        assert_eq!(said(&[&down]), [pair("items", "lines"), pair("items.code", "lines.sku")]);
        assert_eq!(said(&[r#"+{"was":{"b":"a"}}"#, "sh2_00", r#"+{"was":{"c":"b"}}"#]), [pair("a", "c")]);
        assert_eq!(said(&[&up, &down]), []);
    }

    #[test]
    fn a_new_name_is_only_taken_from_a_field_that_went() {
        let t = |fields: &[(&str, Type)], was| json!({ "name": "T", "record": fields, "was": was });
        let was = json!({ "code": ["sku"] });
        let sku = t(&[("sku", Type::Text)], json!(null));
        let way = |old: &serde_json::Value, new| moves(&[("old", old.clone()), ("new", new)]).map(|[up, _]| up);
        assert_eq!(way(&sku, t(&[("code", Type::Text)], was.clone())).as_deref(), Some(r#"+{"was":{"code":"sku"}}"#));
        assert_eq!(way(&sku, t(&[("code", Type::Int)], was.clone())), None, "of another type");
        let code = t(&[("code", Type::Text)], json!(null));
        assert_eq!(way(&code, t(&[("code", Type::Text)], was.clone())).as_deref(), Some("+{}"), "the rows moved before");
        let both = t(&[("code", Type::Text), ("sku", Type::Text)], json!(null));
        assert_eq!(way(&both, t(&[("code", Type::Text)], was)), None, "two fields don't become one");
    }

    #[test]
    fn a_missing_name_is_suggested_when_nothing_else_is_missing() {
        let ask = |types: &[Made]| {
            let defs = defs(types);
            let found = renames_missing(&|h| defs.get(h).cloned(), &named("old"), &named("new"));
            found.into_iter().map(|r| format!("{}.{} was {}", r.type_, r.now, r.was)).collect::<Vec<_>>()
        };
        let order = |h: &str| [("lines", list(named(h))), ("total", Type::Int)];
        let nested = |line: &[(&str, Type)]| {
            ask(&[("old", "Order", &order("l1")), ("new", "Order", &order("l2")), ("l1", "Line", &[("sku", Type::Text)]), ("l2", "Line", line)])
        };
        assert_eq!(nested(&[("code", Type::Text)]), ["Line.code was sku"]);
        assert!(nested(&[("code", Type::Int)]).is_empty(), "another type");
        assert_eq!(nested(&[("code", Type::Text), ("note", option(Type::Text))]), ["Line.code was sku"]);
        assert!(nested(&[("code", Type::Text), ("ref", Type::Text)]).is_empty(), "either could be it");
        assert!(nested(&[("code", Type::Text), ("qty", Type::Int)]).is_empty(), "a field that needs a value");
        assert!(nested(&[]).is_empty(), "a field less");
    }

    #[test]
    fn any_other_change_is_the_apps_to_say() {
        let old: Made = ("old", "Task", &[("title", Type::Text)]);
        for (what, name, new) in [
            ("a field that isn't optional", "Task", &[("title", Type::Text), ("done", Type::Bool)][..]),
            ("a field of another type", "Task", &[("title", option(Type::Text))]),
            ("a field with another name", "Task", &[("name", Type::Text)]),
            ("another type", "Note", &[("title", Type::Text), ("due", option(Type::Text))]),
        ] {
            assert_eq!(way(&[old, ("new", name, new)]), None, "{what}");
        }
        let parts = ("parts", list(Type::SelfRef { args: None }));
        let tree = [parts.clone(), ("note", option(Type::Text))];
        assert_eq!(way(&[("old", "Tree", &[parts]), ("new", "Tree", &tree)]), None, "a type inside itself");
    }
}
