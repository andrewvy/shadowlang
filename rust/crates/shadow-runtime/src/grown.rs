//! Rows whose type only got more fields or constructors, other names for them, or other labels, move
//! without a migration written for them.
//!
//! `type Task = { title: Text }` that becomes `type Task = { title: Text, due: Option<Text> }`
//! has one way up, with `None` for `due`, and one way down, without it. So such a pair of shapes
//! has edges between them as if the table had declared both migrations. What an edge does is
//! written in place of its function's hash, so the database's own record of its migrations
//! ([`crate::tables::Edge`]) is enough to go back along one:
//!
//!   +{"add":["due"]}                          up: due is None
//!   -{"add":["due"]}                          down: no due
//!   +{"fill":{"priority":0}}                  up: priority is 0, the default that its type gives it
//!   +{"in":{"lines":{"add":["note"]}}}        up: every row's lines get a note
//!   +{"was":{"code":"sku"}}                   up: what was `sku` is `code`
//!   -{"was":{"code":"sku"}}                   down: it is `sku` again
//!   +{"in":{"state":{"to":{"Doing":"Busy"}}}} up: `Doing` is gone, and is `Busy` now
//!   -{"in":{"state":{"back":{"Late":"Open"}}}} down: `Late` is new, and was `Open` before
//!   -{"in":{"state":{"none":["Late"]}}}       down: nothing says what it was, so no row that has it
//!                                             can go
//!   +{}                                       up: only labels changed, so the rows stay as they are
//!
//! All of it the new type says: `#[was("sku")] code: Text`, `#[default(0)] priority: Int`,
//! `#[was("Open")] Late`. A type with a field less, a field of another type, a new field that is
//! neither optional nor has a default, or a constructor less that no other one was has no such
//! edges: what to do with those is the app's to say.

use crate::tables::{Edge, row_tag};
use crate::value::{CtorVal, Str, Value, from_json, to_json};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use shadow_core::ast::{Def, Type, TypeDef, plain_name};
use shadow_lang::core::same_type;
use shadow_lang::defaults;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// What a value's type got.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Grown {
    /// The new fields that are `None` in a row from before.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    add: Vec<String>,
    /// Those that have a default, with it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fill: BTreeMap<String, Given>,
    /// The fields with another name, each with the one it had.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    was: BTreeMap<String, String>,
    /// The constructors that are gone, each with the one that its values have now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    to: BTreeMap<String, String>,
    /// The new constructors, each with the one that its values have in the type before.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    back: BTreeMap<String, String>,
    /// Those of them whose arguments that one has no room for.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    bare: BTreeSet<String>,
    /// The new constructors that have none in the type before.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    none: BTreeSet<String>,
    /// The fields with values whose type got something itself, by the names they have now, and the
    /// arguments of constructors that did: `Paid.0`.
    #[serde(rename = "in", skip_serializing_if = "BTreeMap::is_empty")]
    within: BTreeMap<String, Grown>,
}

/// A default as JSON and as the value that it is. Two stored types with the same hash can have the
/// fields of a record in another order, and the JSON is as the value has them.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "Json", into = "Json")]
struct Given(Json, Value);

impl TryFrom<Json> for Given {
    type Error = String;
    fn try_from(j: Json) -> Result<Given, String> {
        let v = from_json(&j)?;
        Ok(Given(to_json(&v), v))
    }
}

impl From<Given> for Json {
    fn from(g: Given) -> Json {
        g.0
    }
}

impl PartialEq for Given {
    fn eq(&self, other: &Given) -> bool {
        self.0 == other.0
    }
}

impl Grown {
    /// Whether every value stays as it is, on the way up or down.
    fn keeps(&self, up: bool) -> bool {
        let fields = self.add.is_empty() && self.fill.is_empty() && self.was.is_empty();
        let constructors = if up { self.to.is_empty() } else { self.back.is_empty() && self.none.is_empty() };
        fields && constructors && self.within.values().all(|g| g.keeps(up))
    }

    /// The new constructors at any depth that have none in the type before.
    fn stuck(&self) -> impl Iterator<Item = &String> {
        let within: Box<dyn Iterator<Item = &String>> = Box::new(self.within.values().flat_map(Grown::stuck));
        self.none.iter().chain(within)
    }

    /// What a field, or an argument of a constructor, was called in the type before.
    fn before<'a>(&'a self, now: &'a str) -> Cow<'a, str> {
        let constructor = || now.split_once('.').and_then(|(c, i)| Some(format!("{}.{i}", self.back.get(c)?).into()));
        self.was.get(now).map(|o| o.as_str().into()).or_else(constructor).unwrap_or(now.into())
    }

    /// The fields and constructors with another name at any depth on the way up, or down, each as
    /// (what it is in the type before, what it is).
    fn renamed(&self, up: bool, was: &str, now: &str, out: &mut Vec<(String, String)>) {
        let fields = self.was.iter().map(|(n, o)| (o, n));
        let gone = self.to.iter().filter(|_| up);
        let new = self.back.iter().filter(|_| !up).map(|(n, o)| (o, n));
        out.extend(fields.chain(gone).chain(new).map(|(o, n)| (format!("{was}{o}"), format!("{now}{n}"))));
        for (f, g) in &self.within {
            g.renamed(up, &format!("{was}{}.", self.before(f)), &format!("{now}{f}."), out);
        }
    }

    /// The constructors at any depth that the type before has none for, by any name.
    fn new_values(&self, at: &str, out: &mut Vec<String>) {
        let new = self.back.keys().chain(&self.none).filter(|c| !self.to.values().any(|now| now == *c));
        out.extend(new.map(|c| format!("{at}{c}")));
        for (f, g) in &self.within {
            g.new_values(&format!("{at}{f}."), out);
        }
    }

    fn convert(&self, up: bool, v: &Value) -> Result<Value, NoWay> {
        Ok(match v {
            Value::List(xs) => Value::list(xs.iter().map(|x| self.convert(up, x)).collect::<Result<_, _>>()?),
            // Of an `Option`: a type of the app that has one of these doesn't grow.
            Value::Ctor(c) if is_option(&c.c) => Value::ctor(&c.c, c.a.iter().map(|x| self.convert(up, x)).collect::<Result<_, _>>()?),
            Value::Ctor(c) => self.constructor(up, c)?,
            Value::Rec(r) => {
                let gets = |f: &str| self.fill.contains_key(f) || self.add.iter().any(|a| a == f);
                let mut out = crate::value::Fields::new();
                for (f, x) in r.iter().filter(|(f, _)| up || !gets(f)) {
                    let f = f.as_str();
                    let (now, was) = if up { (self.was.iter().find(|(_, o)| *o == f).map_or(f, |(n, _)| n), f) } else { (f, self.was.get(f).map_or(f, |o| o)) };
                    let x = self.within.get(now).map_or_else(|| Ok(x.clone()), |g| g.convert(up, x))?;
                    out.insert(if up { now } else { was }.into(), x);
                }
                if up {
                    out.extend(self.add.iter().map(|f| (Str::from(f.as_str()), Value::none())));
                    out.extend(self.fill.iter().map(|(f, given)| (Str::from(f.as_str()), given.1.clone())));
                }
                Value::rec(out)
            }
            other => other.clone(),
        })
    }

    fn constructor(&self, up: bool, v: &CtorVal) -> Result<Value, NoWay> {
        let c = &*v.c;
        if !up && self.none.contains(c) {
            return Err(NoWay(c.to_string()));
        }
        let next = if up { &self.to } else { &self.back }.get(c).map_or(c, |n| n);
        // Its arguments go by the name that it has in the type above.
        let above = if up { next } else { c };
        let arg = |(i, x): (usize, &Value)| match self.within.get(&format!("{above}.{i}")) {
            Some(g) => g.convert(up, x),
            None => Ok(x.clone()),
        };
        let args = if !up && self.bare.contains(c) {
            vec![]
        } else if self.within.is_empty() {
            v.a.clone()
        } else {
            v.a.iter().enumerate().map(arg).collect::<Result<_, _>>()?
        };
        Ok(Value::ctor(next, args))
    }
}

fn is_option(constructor: &str) -> bool {
    matches!(constructor, "Some" | "None")
}

/// A value has this constructor, and the type that it would go to has nothing for it.
#[derive(Debug, PartialEq)]
pub struct NoWay(pub String);

/// What an edge of [`grown_edges`] does to a value.
#[derive(Clone, Debug)]
pub struct Way {
    up: bool,
    how: Grown,
}

impl Way {
    /// None if `f` is a function's hash.
    pub fn read(f: &str) -> Option<Way> {
        let (sign, how) = f.split_at_checked(1).filter(|(sign, _)| matches!(*sign, "+" | "-"))?;
        Some(Way { up: sign == "+", how: serde_json::from_str(how).ok()? })
    }

    pub fn along(&self, v: &Value) -> Result<Value, NoWay> {
        self.how.convert(self.up, v)
    }

    pub fn changes_nothing(&self) -> bool {
        self.how.keeps(self.up)
    }

    /// Whether this is the way back from where the other one leads.
    pub fn undoes(&self, other: &Way) -> bool {
        self.up != other.up && self.how == other.how
    }

    /// The constructors that a value can't have to go this way.
    pub fn stops_at(&self) -> Vec<String> {
        self.how.stuck().filter(|_| !self.up).cloned().collect()
    }
}

/// Finds a definition by its hash.
pub type Find<'a> = &'a dyn Fn(&str) -> Option<Arc<Def>>;

/// The edges between two shapes, if values of `from` become ones of `to` by what `to` says of its
/// fields and constructors, whatever their labels. None if they don't.
pub fn grown_edges(find: Find, from: &Type, to: &Type) -> Option<[Edge; 2]> {
    let how = serde_json::to_string(&Growing::new(find, Look::Way).grow(from, to, 0)?).ok()?;
    let (from, to) = (row_tag(from), row_tag(to));
    Some([Edge { from: from.clone(), to: to.clone(), fn_: format!("+{how}") }, Edge { from: to, to: from, fn_: format!("-{how}") }])
}

/// A field or a constructor that has another name after a way along edges, with the fields it is
/// in: `lines.sku` is now `lines.code`, and `state.Doing` is `state.Busy`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Renamed {
    pub was: String,
    pub now: String,
}

/// The fields and constructors that have another name after a way along edges.
pub fn renamed<'a>(way: impl IntoIterator<Item = &'a Edge>) -> Vec<Renamed> {
    let mut all: Vec<Renamed> = vec![];
    for Way { up, how } in way.into_iter().filter_map(|e| Way::read(&e.fn_)) {
        let mut step = vec![];
        how.renamed(up, "", "", &mut step);
        let step: Vec<Renamed> = step.into_iter().map(|(was, now)| if up { Renamed { was, now } } else { Renamed { was: now, now: was } }).collect();
        let (on, new): (Vec<_>, Vec<_>) = step.into_iter().partition(|s| all.iter().any(|r| r.now == s.was));
        for r in &mut all {
            if let Some(s) = on.iter().find(|s| s.was == r.now) {
                r.now.clone_from(&s.now);
            }
        }
        all.extend(new);
    }
    all.retain(|r| r.was != r.now);
    all
}

/// The constructors that are new after a way up, each with the field it is in: `state.Late`.
pub fn new_values(way: &Edge) -> Vec<String> {
    let mut out = vec![];
    if let Some(Way { up: true, how }) = Way::read(&way.fn_) {
        how.new_values("", &mut out);
    }
    out
}

/// A field or a constructor, and the type that has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub type_: String,
    pub name: String,
}

/// A member that may be one that went, under a new name: `was` is what that was called.
#[derive(Clone, Debug, PartialEq)]
pub struct Rename {
    pub now: Member,
    pub was: String,
}

/// What of two types is in the way of values that go from one to the other, at any depth.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Between {
    /// The new fields that say nothing about a row from before, each with a value that could be
    /// its default, if one can.
    pub unsaid: Vec<(Member, Option<String>)>,
    /// The fields that went.
    pub dropped: Vec<Member>,
    /// The constructors that went, and that another one could have been.
    pub gone: Vec<Member>,
    /// The fields with another type, and the constructors that take something else.
    pub other: Vec<Member>,
}

/// The names that members would have to say they had for rows of `from` to become rows of `to`
/// without a migration. Empty if that is not all there is between the two, or if it could be said
/// in more than one way.
pub fn renames_missing(find: Find, from: &Type, to: &Type) -> Vec<Rename> {
    let mut g = Growing::new(find, Look::Names(vec![]));
    let way = g.grow(from, to, 0);
    if let (Some(_), Look::Names(names)) = (way, g.look) { names } else { vec![] }
}

/// All that is in the way from `from` to `to`. None if they aren't one type that was edited.
pub fn between(find: Find, from: &Type, to: &Type) -> Option<Between> {
    let mut g = Growing::new(find, Look::Between(Between::default()));
    g.grow(from, to, 0)?;
    if let Look::Between(b) = g.look { Some(b) } else { None }
}

/// The constructors of `to` that `from` has nothing for, each with one of `from` that it could say
/// it was, if there is one.
pub fn unsaid_constructors(find: Find, from: &Type, to: &Type) -> Vec<(Member, Option<String>)> {
    let mut g = Growing::new(find, Look::Way);
    g.grow(from, to, 0).map(|_| g.stuck).unwrap_or_default()
}

/// Types nested deeper than this are left to the app.
const DEPTH: usize = 32;

/// What is looked for between two types.
enum Look {
    /// A way for their values.
    Way,
    /// One that is there if members that came are ones that went, where they don't say so.
    Names(Vec<Rename>),
    /// All that is in its way.
    Between(Between),
}

struct Growing<'a> {
    find: Find<'a>,
    /// What came out for two types, by their hashes.
    pairs: HashMap<(String, String), Option<Grown>>,
    look: Look,
    /// The constructors that there is no way back for, as [`unsaid_constructors`] gives them.
    stuck: Vec<(Member, Option<String>)>,
}

/// The fields of a type, or its constructors with what they take.
type Fields = [(String, Type)];
type Constructors = [(String, Vec<Type>)];

impl Growing<'_> {
    fn new(find: Find<'_>, look: Look) -> Growing<'_> {
        Growing { find, pairs: HashMap::new(), look, stuck: vec![] }
    }

    fn types(&self, a: &str, b: &str) -> Option<(Arc<Def>, Arc<Def>)> {
        Some(((self.find)(a)?, (self.find)(b)?))
    }

    /// There is no way past this. None, unless all such is looked for.
    fn stops(&mut self, say: impl FnOnce(&mut Between)) -> Option<()> {
        let Look::Between(b) = &mut self.look else { return None };
        say(b);
        Some(())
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
                    (Def::Type(was), Def::Type(now)) => self.grow_inside(was, now, depth),
                    _ => None,
                };
                self.pairs.insert(pair, grown.clone());
                grown
            }
            _ => None,
        }
    }

    fn grow_inside(&mut self, was: &TypeDef, now: &TypeDef, depth: usize) -> Option<Grown> {
        if !same_name(was, now) || was.opaque.is_some() || now.opaque.is_some() {
            return None;
        }
        match (&was.record, &now.record, &was.variants, &now.variants) {
            (Some(old), Some(new), ..) => self.grow_record(now, old, new, depth),
            (.., Some(old), Some(new)) => self.grow_variants(now, old, new, depth),
            _ => None,
        }
    }

    fn grow_record(&mut self, now: &TypeDef, old: &Fields, new: &Fields, depth: usize) -> Option<Grown> {
        let mut out = Grown { was: self.new_names(now, old, new), ..Grown::default() };
        for (f, t) in old {
            let Some((f2, t2)) = new.iter().find(|(f2, _)| out.was.get(f2).unwrap_or(f2) == f) else {
                self.stops(|b| b.dropped.push(member(now, f)))?;
                continue;
            };
            // A type inside itself is another type than before all the way down.
            match self.grow(t, t2, depth + 1).filter(|_| !t.names_itself()) {
                Some(g) if g == Grown::default() => {}
                Some(g) => _ = out.within.insert(f2.clone(), g),
                None => self.stops(|b| b.other.push(member(now, f2)))?,
            }
        }
        for (f, t) in new.iter().filter(|(f, _)| !has(old, f) && !out.was.contains_key(f)) {
            if let Some(j) = now.defaults.as_ref().and_then(|d| d.get(f)) {
                out.fill.insert(f.clone(), Given::try_from(j.clone()).ok()?);
            } else if matches!(t, Type::Option { .. }) {
                out.add.push(f.clone());
            } else {
                let find = self.find;
                self.stops(|b| b.unsaid.push((member(now, f), defaults::example(t, &|h| find(h)?.as_type().cloned()))))?;
            }
        }
        Some(out)
    }

    /// The fields of `now` that have another name in `old`, each with that name.
    fn new_names(&mut self, now: &TypeDef, old: &Fields, new: &Fields) -> BTreeMap<String, String> {
        let mut out: BTreeMap<String, String> =
            new.iter().filter(|(f, _)| !has(old, f)).filter_map(|(f, _)| Some((f.clone(), field_before(now, f, old, new)?.clone()))).collect();
        let gone = old.iter().filter(|(f, _)| !has(new, f) && !out.values().any(|o| o == f));
        let came = new.iter().filter(|(f, _)| !has(old, f) && !out.contains_key(f));
        if let Some((was, is)) = self.guess(now, gone, came, |g, t, t2| g.alike(t, t2, &mut HashSet::new())) {
            out.insert(is, was);
        }
        out
    }

    /// The member that went and the one that came, which may be that under a new name: if one
    /// went, and one of those that came is like it. More could go together in several ways.
    fn guess<'t, T: 't>(
        &mut self,
        now: &TypeDef,
        gone: impl Iterator<Item = &'t (String, T)>,
        came: impl Iterator<Item = &'t (String, T)>,
        alike: impl Fn(&Self, &T, &T) -> bool,
    ) -> Option<(String, String)> {
        if !matches!(self.look, Look::Names(_)) {
            return None;
        }
        let [(was, t)] = gone.collect::<Vec<_>>()[..] else { return None };
        let [(is, _)] = came.filter(|(_, t2)| alike(self, t, t2)).collect::<Vec<_>>()[..] else { return None };
        if let Look::Names(names) = &mut self.look {
            names.push(Rename { now: member(now, is), was: was.clone() });
        }
        Some((was.clone(), is.clone()))
    }

    fn grow_variants(&mut self, now: &TypeDef, old: &Constructors, new: &Constructors, depth: usize) -> Option<Grown> {
        // Types can have these from before they were the language's own, and a value doesn't say
        // whose it is. And a type inside itself is another one all the way down, as in a record.
        let own = |(c, _): &(String, Vec<Type>)| is_option(c) || matches!(c.as_str(), "Ok" | "Err");
        if old.iter().chain(new).any(own) || old.iter().flat_map(|(_, ts)| ts).any(Type::names_itself) {
            return None;
        }
        let gone = |(c, _): &&(String, Vec<Type>)| !has(new, c);
        let mut out =
            Grown { to: old.iter().filter(gone).filter_map(|(c, _)| Some((c.clone(), constructor_now(now, c, new)?.clone()))).collect(), ..Grown::default() };
        let unsaid = old.iter().filter(gone).filter(|(c, _)| !out.to.contains_key(c));
        let came = new.iter().filter(|(c, _)| !has(old, c) && !old_names(now, c).any(|o| has(old, o)));
        if let Some((was, is)) = self.guess(now, unsaid, came, |g, ts, ts2| g.all_alike(ts, ts2, &mut HashSet::new())) {
            out.to.insert(was, is);
        }
        // What the arguments of each constructor got, by its name now.
        let mut args: BTreeMap<&str, Vec<Grown>> = BTreeMap::new();
        for (c, ts) in old {
            let Some((c2, ts2)) = new.iter().find(|(c2, _)| c2 == out.to.get(c).unwrap_or(c)) else {
                // One that takes the same could have been it.
                let could = new.iter().any(|(_, ts2)| self.all_alike(ts, ts2, &mut HashSet::new()));
                self.stops(|b| if could { &mut b.gone } else { &mut b.dropped }.push(member(now, c)))?;
                continue;
            };
            let got = self.grow_all(ts, ts2, depth);
            // Two that became one must have got the same.
            match got.filter(|got| args.get(c2.as_str()).is_none_or(|g| g == got)) {
                Some(got) => _ = args.insert(c2, got),
                None => self.stops(|b| b.other.push(member(now, c2)))?,
            }
        }
        for (c2, ts2) in new.iter().filter(|(c2, _)| !has(old, c2)) {
            let before = constructor_before(now, c2, old);
            let back = before.and_then(|(c, ts)| {
                if ts.is_empty() {
                    if !ts2.is_empty() {
                        out.bare.insert(c2.clone());
                    }
                    return Some(c);
                }
                let got = self.grow_all(ts, ts2, depth).filter(|got| args.get(c2.as_str()).is_none_or(|g| g == got))?;
                args.insert(c2, got);
                Some(c)
            });
            if let Some(c) = back {
                out.back.insert(c2.clone(), c.clone());
            } else {
                let like = old.iter().find(|(_, ts)| ts.is_empty() || self.all_alike(ts, ts2, &mut HashSet::new()));
                self.stuck.push((member(now, c2), like.map(|(c, _)| c.clone())));
                out.none.insert(c2.clone());
            }
        }
        let args = args.into_iter().flat_map(|(c, got)| got.into_iter().enumerate().map(move |(i, g)| (format!("{c}.{i}"), g)));
        out.within = args.filter(|(_, g)| *g != Grown::default()).collect();
        Some(out)
    }

    /// What each of these got, if every one is there and has a way.
    fn grow_all(&mut self, from: &[Type], to: &[Type], depth: usize) -> Option<Vec<Grown>> {
        (from.len() == to.len()).then_some(())?;
        from.iter().zip(to).map(|(t, t2)| self.grow(t, t2, depth + 1)).collect()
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
        let fields =
            |a: &Fields, b: &Fields, seen: &mut _| a.len() == b.len() && a.iter().all(|(f, t)| b.iter().any(|(f2, t2)| f2 == f && self.alike(t, t2, seen)));
        // In the same order, which is how values compare: a `Map` in a row is kept in its keys' order.
        let variants = |a: &Constructors, b: &Constructors, seen: &mut _| {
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

fn member(of: &TypeDef, name: &str) -> Member {
    Member { type_: plain_name(&of.name).to_string(), name: name.to_string() }
}

/// What a type says that a member of it was.
fn old_names<'a>(of: &'a TypeDef, member: &str) -> impl Iterator<Item = &'a String> {
    of.was.as_ref().and_then(|w| w.get(member)).into_iter().flatten()
}

/// What the field `f` of `now`, which `old` has none of, was there.
fn field_before<'a>(now: &'a TypeDef, f: &str, old: &Fields, new: &Fields) -> Option<&'a String> {
    old_names(now, f).find(|o| has(old, o) && !has(new, o))
}

/// What the values of a constructor that `now` has none of, `c`, have there.
fn constructor_now<'a>(now: &TypeDef, c: &str, new: &'a Constructors) -> Option<&'a String> {
    new.iter().map(|(c2, _)| c2).find(|c2| old_names(now, c2).any(|o| o == c))
}

/// What the values of a new constructor of `now`, `c`, have in the type before.
fn constructor_before<'a>(now: &TypeDef, c: &str, old: &'a Constructors) -> Option<&'a (String, Vec<Type>)> {
    old_names(now, c).find_map(|o| old.iter().find(|(c, _)| c == o))
}

/// The members of two types that hold the same values where a row goes from the one type to the
/// other without a migration written for it, each as (what it is in `was`, what it is in `now`).
/// Either of the two can be the one that says what the other calls it: rows go back, too. None, if
/// they aren't one type that was edited.
pub fn same_members<'a>(was: &'a TypeDef, now: &'a TypeDef) -> Vec<(&'a str, &'a str)> {
    let mut out: Vec<(&str, &str)> = vec![];
    if !same_name(was, now) {
        return out;
    }
    if let (Some(old), Some(new)) = (&was.record, &now.record) {
        out.extend(old.iter().filter(|(f, _)| has(new, f)).map(|(f, _)| (f.as_str(), f.as_str())));
        out.extend(new.iter().filter(|(f, _)| !has(old, f)).filter_map(|(f, _)| Some((field_before(now, f, old, new)?.as_str(), f.as_str()))));
        out.extend(old.iter().filter(|(f, _)| !has(new, f)).filter_map(|(f, _)| Some((f.as_str(), field_before(was, f, new, old)?.as_str()))));
    }
    if let (Some(old), Some(new)) = (&was.variants, &now.variants) {
        for (c, _) in old {
            if has(new, c) {
                out.push((c, c));
                continue;
            }
            out.extend(constructor_now(now, c, new).map(|c2| (c.as_str(), c2.as_str())));
            out.extend(constructor_before(was, c, new).map(|(c2, _)| (c.as_str(), c2.as_str())));
        }
    }
    out
}

fn has<T>(members: &[(String, T)], name: &str) -> bool {
    members.iter().any(|(m, _)| m == name)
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

    /// `v` moved along an edge.
    fn along(f: &str, v: &Value) -> Result<Value, NoWay> {
        Way::read(f).unwrap().along(v)
    }

    fn rec(fields: Vec<(&str, Value)>) -> Value {
        Value::rec(fields.into_iter().collect())
    }

    fn same(a: &Value, b: &Value) -> bool {
        crate::value::value_equals(a, b)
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
        let old = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![rec(vec![("sku", Value::text("a"))])]))]);
        let new = along(&up.fn_, &old).unwrap();
        let line = rec(vec![("sku", Value::text("a")), ("size", Value::none())]);
        let want = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![line])), ("note", Value::none())]);
        assert!(same(&new, &want));
        assert!(same(&along(&down.fn_, &new).unwrap(), &old));
        assert!(Way::read("sh2_00").is_none(), "a function's hash is not such an edge");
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
        let keyed = |h: &str| json!({ "name": "Row", "record": [["by", Type::Named { h: "Map".into(), args: Some(vec![named(h), Type::Int]) }]] });
        let map = json!({ "name": "Map", "params": ["k", "v"], "opaque": [], "record": [["raw", list(Type::Param { i: 0 })]] });
        let (low, high) = (level(&["Low", "High"], "Personal"), level(&["High", "Low"], "Personal"));
        let types = [("old", keyed("t1")), ("new", keyed("t2")), ("Map", map), ("t1", low.clone()), ("t2", high.clone())];
        assert_eq!(moves(&types), None, "a map is in the order of its keys");
        assert_eq!(moved(low, high), Some(["+{}".to_string(), "-{}".to_string()]), "anywhere else a value is the same");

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
        let old = rec(vec![("id", Value::Int(1)), ("lines", Value::list(vec![rec(vec![("sku", Value::text("a"))])]))]);
        let new = along(&up, &old).unwrap();
        let item = rec(vec![("code", Value::text("a")), ("size", Value::none())]);
        assert!(same(&new, &rec(vec![("id", Value::Int(1)), ("items", Value::list(vec![item]))])));
        assert!(same(&along(&down, &new).unwrap(), &old));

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
            found.into_iter().map(|r| format!("{}.{} was {}", r.now.type_, r.now.name, r.was)).collect::<Vec<_>>()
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

    #[test]
    fn a_new_field_with_a_default_gets_it() {
        let line = |fields: serde_json::Value, defaults| json!({ "name": "Line", "record": fields, "defaults": defaults });
        let order = |h: &str| json!({ "name": "Order", "record": [["lines", list(named(h))]] });
        let types = |now: serde_json::Value| [("old", order("l1")), ("new", order("l2")), ("l1", line(json!([["sku", Type::Text]]), json!(null))), ("l2", now)];
        let fields = json!([["qty", Type::Int], ["sku", Type::Text], ["note", option(Type::Text)], ["tags", list(Type::Text)]]);
        let given = json!({ "qty": 1, "tags": ["new"], "note": { "$": "ctor", "c": "Some", "a": ["-"] } });
        let [up, down] = moves(&types(line(fields.clone(), given.clone()))).unwrap();
        assert_eq!(up, r#"+{"in":{"lines":{"fill":{"note":{"$":"ctor","c":"Some","a":["-"]},"qty":1,"tags":["new"]}}}}"#);
        let lines = |l| rec(vec![("lines", Value::list(vec![l]))]);
        let old = lines(rec(vec![("sku", Value::text("a"))]));
        let note = Value::some(Value::text("-"));
        let line_now = rec(vec![("sku", Value::text("a")), ("qty", Value::Int(1)), ("tags", Value::list(vec![Value::text("new")])), ("note", note)]);
        let new = along(&up, &old).unwrap();
        assert!(same(&new, &lines(line_now)), "an `Option` has its default too");
        assert!(same(&along(&down, &new).unwrap(), &old));
        assert!(Way::read(&down).unwrap().stops_at().is_empty());

        let less = |f: &str| {
            let mut given = given.clone();
            given.as_object_mut().unwrap().remove(f);
            moves(&types(line(fields.clone(), given))).is_some()
        };
        assert!(less("note"), "it is `None` then");
        assert!(!less("qty"));
        // One that has another name now, and one from before it was there, both have the field.
        let now = json!({ "name": "T", "record": [["code", Type::Int]], "was": { "code": ["sku"] }, "defaults": { "code": 7 } });
        let way = |old: serde_json::Value| moves(&[("old", json!({ "name": "T", "record": old })), ("new", now.clone())]).map(|[up, _]| up);
        assert_eq!(way(json!([["sku", Type::Int]])).as_deref(), Some(r#"+{"was":{"code":"sku"}}"#));
        assert_eq!(way(json!([])).as_deref(), Some(r#"+{"fill":{"code":7}}"#));
        // Equal types are the same edge, in whatever order one of them was written down.
        let one = |f: &str| {
            let size: serde_json::Value = serde_json::from_str(&format!(r#"{{"$":"rec","f":{f}}}"#)).unwrap();
            let now = json!({ "name": "T", "record": [["size", named("size")]], "defaults": { "size": size } });
            let size = json!({ "name": "Size", "record": [["high", Type::Int], ["wide", Type::Int]] });
            moves(&[("old", json!({ "name": "T", "record": [] })), ("new", now), ("size", size)]).unwrap()
        };
        let said = one(r#"{"high":2,"wide":1}"#);
        assert_eq!(said[0], r#"+{"fill":{"size":{"$":"rec","f":{"high":2,"wide":1}}}}"#);
        assert_eq!(one(r#"{"wide":1,"high":2}"#), said);
    }

    /// The edges between two versions of a type `State`, in the field `state` of a row. Each is
    /// what its constructors take, and what they were before.
    fn states(old: serde_json::Value, new: serde_json::Value, was: serde_json::Value) -> Option<[String; 2]> {
        let row = |h: &str| json!({ "name": "Row", "record": [["state", named(h)]] });
        let state = |variants, was| json!({ "name": "State", "variants": variants, "was": was });
        moves(&[("old", row("s1")), ("new", row("s2")), ("s1", state(old, json!(null))), ("s2", state(new, was))])
    }

    #[test]
    fn a_new_constructor_leaves_rows_as_they_are_and_says_what_it_was() {
        let at = |v: Value| rec(vec![("state", v)]);
        let ctor = |c: &str| at(Value::ctor(c, vec![]));
        let (two, three) = (json!([["Open", []], ["Done", []]]), json!([["Open", []], ["Late", []], ["Done", []]]));
        let [up, down] = states(two.clone(), three.clone(), json!({ "Late": ["Open"] })).unwrap();
        assert_eq!(down, r#"-{"in":{"state":{"back":{"Late":"Open"}}}}"#);
        let (there, back) = (Way::read(&up).unwrap(), Way::read(&down).unwrap());
        assert!(there.changes_nothing() && !back.changes_nothing() && back.undoes(&there) && !there.undoes(&there));
        assert!(same(&back.along(&ctor("Late")).unwrap(), &ctor("Open")));
        assert!(same(&back.along(&ctor("Done")).unwrap(), &ctor("Done")));

        // One that says nothing has a way up only.
        let [up, down] = states(two, three, json!(null)).unwrap();
        assert_eq!(down, r#"-{"in":{"state":{"none":["Late"]}}}"#);
        let back = Way::read(&down).unwrap();
        assert!(Way::read(&up).unwrap().changes_nothing());
        assert_eq!(back.stops_at(), ["Late"]);
        assert!(same(&back.along(&ctor("Open")).unwrap(), &ctor("Open")));
        assert_eq!(back.along(&ctor("Late")).err(), Some(NoWay("Late".into())));
    }

    #[test]
    fn a_constructor_that_is_gone_is_the_one_that_says_so() {
        let at = |c: &str, a: Vec<Value>| rec(vec![("state", Value::ctor(c, a))]);
        let two = json!([["Open", []], ["Doing", [Type::Text]]]);
        // Under another name, with what it takes.
        let [up, down] = states(two.clone(), json!([["Open", []], ["Busy", [Type::Text]]]), json!({ "Busy": ["Doing"] })).unwrap();
        assert_eq!(up, r#"+{"in":{"state":{"to":{"Doing":"Busy"},"back":{"Busy":"Doing"}}}}"#);
        let (doing, busy) = (at("Doing", vec![Value::text("x")]), at("Busy", vec![Value::text("x")]));
        assert!(same(&along(&up, &doing).unwrap(), &busy));
        assert!(same(&along(&down, &busy).unwrap(), &doing));
        // As one that was there: from then on nobody can tell.
        let three = json!([["Open", []], ["Late", []], ["Doing", [Type::Text]]]);
        let [up, down] = states(three.clone(), two.clone(), json!({ "Open": ["Late"] })).unwrap();
        assert_eq!(up, r#"+{"in":{"state":{"to":{"Late":"Open"}}}}"#);
        assert!(same(&along(&up, &at("Late", vec![])).unwrap(), &at("Open", vec![])));
        assert!(Way::read(&down).unwrap().changes_nothing());
        // Nobody says what it is now, or it took what the other one doesn't.
        assert_eq!(states(three, two.clone(), json!(null)), None);
        assert_eq!(states(two.clone(), json!([["Open", []]]), json!({ "Open": ["Doing"] })), None);
        assert_eq!(states(two, json!([["Open", []], ["Doing", [Type::Text, Type::Int]]]), json!(null)), None);

        let said = |f: &str| renamed([&Edge { from: String::new(), to: String::new(), fn_: f.into() }]).into_iter().map(|r| format!("{} {}", r.was, r.now));
        assert_eq!(said(r#"+{"in":{"state":{"to":{"Doing":"Busy"},"back":{"Busy":"Doing"}}}}"#).collect::<Vec<_>>(), ["state.Doing state.Busy"]);
        assert_eq!(said(r#"-{"in":{"state":{"back":{"Late":"Open"}}}}"#).collect::<Vec<_>>(), ["state.Late state.Open"]);
        assert_eq!(said(r#"+{"in":{"state":{"back":{"Late":"Open"}}}}"#).count(), 0, "no row has it yet");
    }

    #[test]
    fn what_constructors_take_grows_with_them() {
        let note = |fields: serde_json::Value| json!({ "name": "Note", "record": fields });
        let state = |variants, was| json!({ "name": "State", "variants": variants, "was": was });
        let types = |old, new, was| {
            let (n1, n2) = (note(json!([["text", Type::Text]])), note(json!([["text", Type::Text], ["by", option(Type::Text)]])));
            moves(&[("old", state(old, json!(null))), ("new", state(new, was)), ("n1", n1), ("n2", n2)])
        };
        let (open, late) = (json!([["Open", []], ["Late", [named("n1"), Type::Int]]]), json!([["Open", []], ["Slow", [named("n2"), Type::Int]]]));
        let [up, down] = types(open.clone(), late.clone(), json!({ "Slow": ["Late"] })).unwrap();
        assert_eq!(up, r#"+{"to":{"Late":"Slow"},"back":{"Slow":"Late"},"in":{"Slow.0":{"add":["by"]}}}"#);
        let was = Value::ctor("Late", vec![rec(vec![("text", Value::text("x"))]), Value::Int(1)]);
        let now = Value::ctor("Slow", vec![rec(vec![("text", Value::text("x")), ("by", Value::none())]), Value::Int(1)]);
        assert!(same(&along(&up, &was).unwrap(), &now));
        assert!(same(&along(&down, &now).unwrap(), &was));
        // The one before has no room for what this takes, and the table keeps that.
        let [_, down] = types(json!([["Open", []]]), late.clone(), json!({ "Slow": ["Open"] })).unwrap();
        assert_eq!(down, r#"-{"back":{"Slow":"Open"},"bare":["Slow"]}"#);
        assert!(same(&along(&down, &now).unwrap(), &Value::ctor("Open", vec![])));
        // Of two that become one, both must have got the same.
        let both = json!([["Late", [named("n1"), Type::Int]], ["Slow", [named("n2"), Type::Int]]]);
        assert_eq!(types(both, json!([["Slow", [named("n2"), Type::Int]]]), json!({ "Slow": ["Late"] })), None);

        // A type of the app from before these were the language's own.
        assert_eq!(types(json!([["Some", []]]), json!([["Some", []], ["Late", []]]), json!(null)), None);
        let inside = json!([["Leaf", []], ["Node", [list(Type::SelfRef { args: None })]]]);
        let more = json!([["Leaf", []], ["Node", [list(Type::SelfRef { args: None })]], ["Cut", []]]);
        assert_eq!(types(inside, more, json!({ "Cut": ["Leaf"] })), None, "a type inside itself");
    }

    #[test]
    fn all_that_is_in_the_way_is_found() {
        let types = [
            ("old", json!({ "name": "Order", "record": [["lines", list(named("l1"))], ["state", named("s1")], ["topic", Type::Text], ["size", Type::Int]] })),
            ("new", json!({ "name": "Order", "record": [["lines", list(named("l2"))], ["state", named("s2")], ["size", Type::Text], ["on", Type::Json]] })),
            ("l1", json!({ "name": "Line", "record": [["sku", Type::Text]] })),
            ("l2", json!({ "name": "Line", "record": [["sku", Type::Text], ["qty", Type::Int], ["level", named("s2")]] })),
            ("s1", json!({ "name": "State", "variants": [["Late", []], ["Paid", [Type::Int]], ["Open", []]] })),
            ("s2", json!({ "name": "State", "variants": [["Open", []], ["Done", []], ["Lost", [Type::Text]]] })),
        ];
        let defs: HashMap<String, Arc<Def>> =
            types.iter().map(|(h, j)| (h.to_string(), Arc::new(Def::Type(serde_json::from_value(j.clone()).unwrap())))).collect();
        let find = |h: &str| defs.get(h).cloned();
        let b = between(&find, &named("old"), &named("new")).unwrap();
        let names = |of: &[Member]| of.iter().map(|m| format!("{}.{}", m.type_, m.name)).collect::<Vec<_>>();
        let unsaid: Vec<_> = b.unsaid.iter().map(|(m, x)| format!("{} {x:?}", names(std::slice::from_ref(m))[0])).collect();
        assert_eq!(unsaid, [r#"Line.qty Some("0")"#, r#"Line.level Some("Open")"#, "Order.on None"]);
        assert_eq!(
            (names(&b.dropped), names(&b.gone), names(&b.other)),
            (vec!["State.Paid".into(), "Order.topic".into()], vec!["State.Late".into()], vec!["Order.size".into()])
        );
        assert!(between(&find, &named("l1"), &named("s1")).is_none(), "not one type");

        // What could be said of the new constructors: this one was one that takes nothing.
        let (old, new) = (named("s1"), named("s2"));
        assert!(unsaid_constructors(&find, &old, &new).is_empty(), "there is no way there either");
        let more = json!({ "name": "State", "variants": [["Late", []], ["Paid", [Type::Int]], ["Open", []], ["Lost", [Type::Text]]] });
        let defs = HashMap::from([("s1", defs["s1"].clone()), ("s2", Arc::new(Def::Type(serde_json::from_value(more).unwrap())))]);
        let found = unsaid_constructors(&|h| defs.get(h).cloned(), &old, &new);
        assert_eq!(found, [(Member { type_: "State".into(), name: "Lost".into() }, Some("Late".into()))]);
    }

    #[test]
    fn a_constructor_that_may_be_one_that_went_is_suggested() {
        let ask = |old: serde_json::Value, new: serde_json::Value| {
            let state = |variants| Arc::new(Def::Type(serde_json::from_value(json!({ "name": "State", "variants": variants })).unwrap()));
            let defs = HashMap::from([("old", state(old)), ("new", state(new))]);
            let found = renames_missing(&|h| defs.get(h).cloned(), &named("old"), &named("new"));
            found.into_iter().map(|r| format!("{} was {}", r.now.name, r.was)).collect::<Vec<_>>()
        };
        let old = json!([["Open", []], ["Doing", [Type::Text]]]);
        assert_eq!(ask(old.clone(), json!([["Open", []], ["Busy", [Type::Text]]])), ["Busy was Doing"]);
        assert!(ask(old.clone(), json!([["Open", []], ["Busy", [Type::Text]], ["Slow", [Type::Text]]])).is_empty(), "either could be it");
        assert!(ask(old.clone(), json!([["Open", []], ["Busy", []]])).is_empty(), "it takes something else");
        assert!(ask(old, json!([["Open", []]])).is_empty(), "none came");
    }
}
