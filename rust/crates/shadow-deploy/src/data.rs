//! What a version does with the data of a program, for someone who reviews it: the tables that it
//! reads and writes, and the labelled data that leaves the server. `shadow_lang::uses` finds that
//! in the code. Here it gets names, and what the entry points answer.

use crate::Result;
use crate::compare::is_zero;
use crate::env::behind;
use crate::records::{DataUse, Entries, RouteData, Sent};
use serde::Serialize;
use shadow_codebase::{Codebase, Env, EnvBase, Kind, NsMap, NsNames, TableNames};
use shadow_core::ast::{Def, Expr, ExprKind, Label, Type};
use shadow_core::hash::utf16_cmp;
use shadow_lang::core::{by_hash, is_eff_param, table_eff, walk_expr};
use shadow_lang::labels::{Labelled, Leaves, To, add_labelled, answered, answers_by};
use shadow_lang::print::Names;
use shadow_lang::uses::{FILES, KEYS, Uses, uses};
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule::is_schedule_key;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Tables and labelled data named at most in each list of what is new.
const MAX_NEWS: usize = 200;
/// Functions named at most for one of them.
const MAX_BY: usize = 10;

/// An entry point that is new, or runs other code than in the version served now.
pub struct Change {
    pub route: String,
    pub now: Uses,
    /// What it does in the version served now. None: that doesn't have it.
    pub was: Option<Uses>,
}

/// What the entry points do that differ between the version served now (`old`, of the namespace
/// `was`) and another one.
pub async fn changes(cb: &mut Codebase, (was, old): (&NsMap, &Entries), (is, new): (&NsMap, &Entries)) -> Result<Vec<Change>> {
    let changed: Vec<Entry> = new.iter().filter(|(r, h)| *r != ROUTER && old.get(*r) != Some(*h)).collect();
    let before: Vec<Entry> = changed.iter().filter_map(|(r, _)| old.get_key_value(*r)).collect();
    let mut did = entry_uses(cb, was, &before).await?;
    let mut does = entry_uses(cb, is, &changed).await?;
    let change = |(r, _): Entry| Change { route: r.clone(), now: does.remove(r).unwrap_or_default(), was: did.remove(r) };
    Ok(changed.into_iter().map(change).collect())
}

/// A route, a schedule, and the definition it runs.
type Entry<'a> = (&'a String, &'a String);

/// What entry points of the version `ns` do, by route, with all that they use. What they answer
/// goes to whoever asked.
async fn entry_uses(cb: &mut Codebase, ns: &NsMap, entries: &[Entry<'_>]) -> Result<HashMap<String, Uses>> {
    let hashes: Vec<String> = entries.iter().map(|(_, h)| h.to_string()).collect();
    let does = |cb: &Codebase, env: &Env, all: &HashMap<String, Uses>| {
        let does = |(route, h): &Entry| {
            let mut does = all.get(*h).cloned().unwrap_or_default();
            if !is_schedule_key(route) {
                does.leaves.extend(answers(cb, h, all, env));
            }
            (route.to_string(), does)
        };
        entries.iter().map(does).collect()
    };
    uses_in(cb, ns, &hashes, does).await
}

/// `then` with what each of these definitions of the version `ns` does, and all that they use, by
/// hash.
async fn uses_in<T: Default>(cb: &mut Codebase, ns: &NsMap, hashes: &[String], then: impl FnOnce(&Codebase, &Env, &HashMap<String, Uses>) -> T) -> Result<T> {
    if hashes.is_empty() {
        return Ok(T::default());
    }
    cb.load_for_checks(ns).await?;
    cb.storage_closure(hashes.iter()).await?;
    let base = EnvBase::new(cb, ns);
    let (pending, tables) = Default::default();
    let env = Env::with_base(cb, ns, &pending, &tables, &base);
    let items = hashes.iter().map(|h| Expr::new(ExprKind::Ref { h: h.to_string(), d: None })).collect();
    Ok(then(cb, &env, &uses(&Expr::new(ExprKind::List { items }), &env)))
}

/// The labelled data in what the entry point `h` answers: its handler, or a guard or a layer in
/// front of that.
fn answers(cb: &Codebase, h: &str, all: &HashMap<String, Uses>, env: &Env) -> Vec<Leaves> {
    match cb.try_def(h).as_deref().and_then(|d| behind(cb, d)) {
        Some(b) => {
            let front = b.guards.iter().map(|g| (*g, true)).chain(b.layers.iter().map(|l| (*l, false)));
            front.chain([(b.handler, false)]).flat_map(|(h, guard)| answer(cb, h, guard, all, env)).collect()
        }
        None => answer(cb, h, false, all, env),
    }
}

/// The labelled data in what a function answers, by its code and by its type. A guard answers
/// where it refuses.
fn answer(cb: &Codebase, h: &str, guard: bool, all: &HashMap<String, Uses>, env: &Env) -> Vec<Leaves> {
    let mut found = all.get(h).map(|u| u.gives.clone()).unwrap_or_default();
    if let Some(Type::Fn { ret, .. }) = cb.try_def(h).as_deref().and_then(Def::as_term).map(|t| &t.sig) {
        add_labelled(&mut found, answered(ret, guard, env));
    }
    to_asker(found).collect()
}

fn to_asker(found: Labelled) -> impl Iterator<Item = Leaves> {
    found.into_iter().map(|(what, label)| Leaves { label, what: Some(what), to: To::Asker })
}

/// These changes as evidence holds them, by the names in the two versions.
pub fn told(cb: &Codebase, was: &NsMap, is: &NsMap, changes: &[Change]) -> Vec<RouteData> {
    let is = Called::new(cb, is);
    let was = Called { later: Some(&is.tables), ..Called::new(cb, was) };
    let told = |c: &Change| RouteData { route: c.route.clone(), now: is.told(&c.now), was: c.was.as_ref().map(|u| was.told(u)) };
    changes.iter().map(told).filter(|d| !d.now.is_empty() || d.was.as_ref().is_some_and(|w| !w.is_empty())).collect()
}

/// What the functions among some names do with data in two versions.
#[derive(Default)]
pub struct Compared {
    /// By the name in the later version, before and after. None: there is no such function.
    pub uses: HashMap<String, [Option<DataUse>; 2]>,
    /// What is new in the later version.
    pub news: News,
}

/// What some functions do with data that they did not do in the version before.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct News {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<TableNews>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<TableNews>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<SentNews>,
    /// How much more there is than that names.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

/// Where in the code that is new: the functions among those that were looked at which don't leave
/// it to another one of them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct By {
    /// The first of them.
    pub by: Vec<String>,
    /// How many more there are.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

/// A table that is read or written now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TableNews {
    pub table: String,
    #[serde(flatten)]
    pub by: By,
}

/// Labelled data that leaves the server now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SentNews {
    #[serde(flatten)]
    pub sent: Sent,
    #[serde(flatten)]
    pub by: By,
}

impl News {
    pub fn is_empty(&self) -> bool {
        *self == News::default()
    }
}

/// What the functions among `names` do with data in the version `is`, and what they did in `was`.
/// Each name comes with the one that it had there. `changed` are all names that differ: code
/// among them can make a route of a function. Both versions have to be loaded.
pub(crate) async fn compare(cb: &mut Codebase, was: &NsMap, is: &NsMap, names: &[(&str, &str)], changed: &[(&str, &str)]) -> Result<Compared> {
    let functions = |cb: &Codebase, ns: &NsMap, names: &mut dyn Iterator<Item = &str>| -> Vec<String> {
        names.filter_map(|n| ns.get(n)).filter(|h| cb.kind_of(h) == Some(Kind::Fn)).cloned().collect()
    };
    let later = TableNames::new(cb, is);
    let old = functions(cb, was, &mut names.iter().map(|(_, old)| *old));
    let routes = functions(cb, was, &mut changed.iter().map(|(_, old)| *old));
    let did: HashMap<String, DataUse> = uses_in(cb, was, &old, |cb, env, all| {
        let version = Version::new(Called { later: Some(&later), ..Called::new(cb, was) }, env, all, &routes);
        old.iter().map(|h| (h.clone(), version.does(h))).collect()
    })
    .await?;
    let did = |old: &str| was.get(old).and_then(|h| did.get(h)).cloned();
    let mut out = Compared { uses: names.iter().map(|(name, old)| (name.to_string(), [did(old), None])).collect(), news: News::default() };
    let new = functions(cb, is, &mut names.iter().map(|(n, _)| *n));
    let routes = functions(cb, is, &mut changed.iter().map(|(n, _)| *n));
    out.news = uses_in(cb, is, &new, |cb, env, all| {
        let version = Version::new(Called::new(cb, is), env, all, &routes);
        let mut news = vec![];
        for (name, _) in names {
            let Some(h) = is.get(*name).filter(|h| all.contains_key(*h)) else { continue };
            let [did, does] = out.uses.entry(name.to_string()).or_default();
            let now = does.insert(version.does(h));
            let new = did.as_ref().map_or_else(|| now.clone(), |did| now.beyond(did));
            news.extend((!new.is_empty()).then_some((*name, h.as_str(), new)));
        }
        Reach::of(&news, &version).news(&news)
    })
    .await?;
    Ok(out)
}

/// What the functions of a version do, by themselves.
struct Version<'a> {
    called: Called<'a>,
    env: &'a Env<'a>,
    all: &'a HashMap<String, Uses>,
    /// Those that answer requests, as some code makes a route, a guard or a layer of them, and
    /// whether each is only a guard.
    answering: HashMap<String, bool>,
}

impl<'a> Version<'a> {
    fn new(called: Called<'a>, env: &'a Env<'a>, all: &'a HashMap<String, Uses>, routes: &[String]) -> Version<'a> {
        let mut answering = HashMap::new();
        for (h, guard) in routes.iter().flat_map(|h| routes_of(called.cb, h)) {
            *answering.entry(h).or_insert(guard) &= guard;
        }
        Version { called, env, all, answering }
    }

    /// What a function does, whichever route it is for. What is in a response or a page that it
    /// makes goes to whoever asked. Code that makes routes does what those do.
    fn does(&self, h: &str) -> DataUse {
        let Uses { mut reads, mut writes, mut leaves, gives } = self.all.get(h).cloned().unwrap_or_default();
        let sig = self.called.cb.try_def(h).as_deref().and_then(Def::as_term).map(|d| d.sig.clone());
        if matches!(&sig, Some(Type::Fn { ret, .. }) if is_answer(ret)) {
            leaves.extend(to_asker(gives));
        }
        let answers = |h: &str, guard: bool| answer(self.called.cb, h, guard, self.all, self.env);
        leaves.extend(self.answering.get(h).into_iter().flat_map(|guard| answers(h, *guard)));
        for (f, guard) in routes_of(self.called.cb, h) {
            leaves.extend(answers(&f, guard));
            if let Some(does) = self.all.get(&f) {
                reads.extend(does.reads.iter().cloned());
                writes.extend(does.writes.iter().cloned());
                leaves.extend(does.leaves.iter().cloned());
            }
        }
        self.called.told(&Uses { reads, writes, leaves, ..Uses::default() })
    }
}

/// The functions that the code of a definition makes routes, guards or layers of, and whether each
/// is a guard.
fn routes_of(cb: &Codebase, h: &str) -> Vec<(String, bool)> {
    let mut found = vec![];
    if let Some(def) = cb.try_def(h).as_deref().and_then(Def::as_term) {
        walk_expr(&by_hash(h, def).body, &mut |e| {
            if let ExprKind::Call { f, args, .. } = &e.k
                && let ExprKind::Builtin { name, .. } = &f.k
                && let Some(ExprKind::Ref { h, .. }) = answers_by(name).and_then(|n| args.get(n)).map(|a| &a.k)
            {
                found.push((h.clone(), name == "Route.with"));
            }
        });
    }
    found
}

/// Some functions that do something new with data, with all that they use which does some of it.
#[derive(Default)]
struct Reach {
    does: HashMap<String, DataUse>,
    /// Which use which. Those that call each other all do what one does, so they count as one.
    users: HashMap<String, BTreeSet<String>>,
}

/// What stands for a definition and all that it calls and that call it.
fn cycle(h: &str) -> &str {
    h.rsplit_once('.').map_or(h, |(cycle, _)| cycle)
}

impl Reach {
    /// `news`: name, hash, what is new in it.
    fn of(news: &[(&str, &str, DataUse)], version: &Version) -> Reach {
        let mut r = Reach::default();
        let mut due: Vec<String> = news.iter().map(|(_, h, _)| h.to_string()).collect();
        while let Some(h) = due.pop() {
            let Some(def) = version.called.cb.try_def(&h).filter(|_| version.all.contains_key(&h) && !r.does.contains_key(&h)) else { continue };
            let does = version.does(&h);
            let some = news.iter().any(|(_, _, new)| does.shares(new));
            r.does.insert(h.clone(), does);
            let Some(def) = def.as_term().filter(|_| some) else { continue };
            walk_expr(&by_hash(&h, def).body, &mut |e| {
                if let ExprKind::Ref { h: used, .. } = &e.k {
                    if cycle(used) != cycle(&h) {
                        r.users.entry(cycle(used).into()).or_default().insert(h.clone());
                    }
                    due.push(used.clone());
                }
            });
        }
        r
    }

    /// All that is new in these functions, and which ones do it other than through another one of
    /// them.
    fn news(&self, of: &[(&str, &str, DataUse)]) -> News {
        let by = |has: &dyn Fn(&DataUse) -> bool| {
            let of: Vec<_> = of.iter().filter(|(_, _, new)| has(new)).collect();
            let through = self.above(of.iter().map(|(_, h, _)| cycle(h)).collect(), has);
            let mut by: Vec<String> = of.iter().filter(|(_, h, _)| !through.contains(cycle(h))).map(|(name, ..)| name.to_string()).collect();
            let more = by.len().saturating_sub(MAX_BY);
            by.truncate(MAX_BY);
            By { by, more }
        };
        let mut more = 0;
        let mut tables = |all: fn(&DataUse) -> &Vec<String>| -> Vec<TableNews> {
            let mut names: Vec<&String> = of.iter().flat_map(|(_, _, n)| all(n)).collect::<BTreeSet<_>>().into_iter().collect();
            names.sort_by(|a, b| utf16_cmp(a, b));
            more += names.len().saturating_sub(MAX_NEWS);
            names.into_iter().take(MAX_NEWS).map(|t| TableNews { table: t.clone(), by: by(&|d| all(d).contains(t)) }).collect()
        };
        let (reads, writes) = (tables(|d| &d.reads), tables(|d| &d.writes));
        let mut sent: Vec<&Sent> = of.iter().flat_map(|(_, _, n)| &n.sends).collect::<BTreeSet<_>>().into_iter().collect();
        sent.sort_by_key(|s| std::cmp::Reverse(s.label));
        more += sent.len().saturating_sub(MAX_NEWS);
        let sends = sent.into_iter().take(MAX_NEWS).map(|s| SentNews { sent: s.clone(), by: by(&|d| d.sends.contains(s)) }).collect();
        News { reads, writes, sends, more }
    }

    /// The definitions that use one of these through others that all do this.
    fn above<'a>(&'a self, mut due: Vec<&'a str>, does: &dyn Fn(&DataUse) -> bool) -> HashSet<&'a str> {
        let mut found = HashSet::new();
        while let Some(used) = due.pop() {
            for user in self.users.get(used).into_iter().flatten() {
                if self.does.get(user).is_some_and(does) && found.insert(cycle(user)) {
                    due.push(cycle(user));
                }
            }
        }
        found
    }
}

/// Whether what a function gives back is made for whoever asked.
fn is_answer(ret: &Type) -> bool {
    match ret {
        Type::Response => true,
        Type::Named { h, args } => h == "Html" || (h == "Result" && args.iter().flatten().any(is_answer)),
        _ => false,
    }
}

/// What a version calls the things that its code works with.
pub struct Called<'a> {
    cb: &'a Codebase,
    names: NsNames<'a>,
    tables: TableNames,
    /// What a later version calls its tables: those that are still there go by that.
    later: Option<&'a TableNames>,
}

impl<'a> Called<'a> {
    pub fn new(cb: &'a Codebase, ns: &NsMap) -> Called<'a> {
        Called { cb, names: NsNames::new(cb, ns, &[]), tables: TableNames::new(cb, ns), later: None }
    }

    pub fn told(&self, u: &Uses) -> DataUse {
        let tables = |of: &BTreeSet<String>| {
            let mut all: Vec<String> = of.iter().map(|e| self.table(e)).collect::<BTreeSet<_>>().into_iter().collect();
            all.sort_by(|a, b| utf16_cmp(a, b));
            all
        };
        DataUse {
            reads: tables(&u.reads),
            writes: tables(&u.writes),
            sends: u.leaves.iter().map(|l| self.sent(l)).collect::<BTreeSet<_>>().into_iter().collect(),
        }
    }

    /// The table that an effect is for. No table is called something with a space in it.
    fn table(&self, e: &str) -> String {
        match (e, table_eff(e)) {
            (_, Some(made)) => self.later.and_then(|l| l.of(made).first().cloned()).unwrap_or_else(|| self.tables.called(made)),
            (KEYS, _) => "the key-value store".into(),
            (FILES, _) => "uploaded files".into(),
            _ if is_eff_param(e) => "a table it is given".into(),
            _ => "any table".into(),
        }
    }

    fn sent(&self, l: &Leaves) -> Sent {
        let origin = |h: &String| match self.cb.try_def(h).as_deref() {
            Some(Def::Type(t)) => t.origin.clone().unwrap_or_else(|| h.clone()),
            _ => h.clone(),
        };
        let (to, reason) = match &l.to {
            To::Asker => ("response".into(), None),
            To::Server(o) => (o.as_ref().map_or("any server".into(), origin), None),
            To::Anyone(why) => ("public".into(), why.clone()),
        };
        let called = |h: &str| self.names.term(h).or_else(|| self.names.type_(h));
        Sent { label: Some(l.label).filter(|l| *l > Label::Public), what: l.what.as_ref().and_then(|w| w.show(&called)), to, reason }
    }
}
