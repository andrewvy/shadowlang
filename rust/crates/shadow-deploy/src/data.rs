//! What a version does with the data of a program, for someone who reviews it: the tables that it
//! reads and writes, and the labelled data that leaves the server. `shadow_lang::uses` finds that
//! in the code. Here it gets names, and what the entry points answer.

use crate::Result;
use crate::compare::is_zero;
use crate::env::behind;
use crate::jobs;
use crate::records::{DataUse, Entries, Lowered, RouteData, Sent};
use serde::Serialize;
use shadow_codebase::{Codebase, Env, EnvBase, Kind, NsMap, NsNames, TableNames, hash_in, libs_of};
use shadow_core::ast::{Def, Expr, ExprKind, Label, TermDef, Type, TypeDef};
use shadow_core::hash::utf16_cmp;
use shadow_lang::core::{direct_deps, grant_covers, is_eff_param, table_eff, walk_expr, walk_type};
use shadow_lang::labels::{Labelled, Leaves, Source, To, add_labelled, answered, answers_by};
use shadow_lang::print::Names;
use shadow_lang::uses::{FILES, KEYS, Uses, uses};
use shadow_runtime::router::ROUTER;
use shadow_runtime::rules::OnDelete;
use shadow_runtime::schedule::is_schedule_key;
use shadow_runtime::tablecheck::{GoesOn, deletes_go_on};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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
    let same = |r: &String| old.get(r) == new.get(r);
    // The rules of tables can make the same code delete more, or less.
    let rules = deletes_go_on(cb, was).await? != deletes_go_on(cb, is).await?;
    let look: Vec<Entry> = new.iter().filter(|(r, _)| *r != ROUTER && (rules || !same(r))).collect();
    let before: Vec<Entry> = look.iter().filter_map(|(r, _)| old.get_key_value(*r)).collect();
    let mut did = entry_uses(cb, was, &before).await?;
    let mut does = entry_uses(cb, is, &look).await?;
    let change = |(r, _): Entry| Change { route: r.clone(), now: does.remove(r).unwrap_or_default(), was: did.remove(r) };
    Ok(look.into_iter().map(change).filter(|c| !same(&c.route) || c.was.as_ref() != Some(&c.now)).collect())
}

/// What the entry points of the version served now do that another one, which has the entry points
/// `new`, does not have any more.
pub async fn gone(cb: &mut Codebase, (was, old): (&NsMap, &Entries), new: &Entries) -> Result<Vec<(String, Uses)>> {
    let gone: Vec<Entry> = old.iter().filter(|(r, _)| *r != ROUTER && !new.contains_key(*r)).collect();
    let mut did = entry_uses(cb, was, &gone).await?;
    Ok(gone.into_iter().map(|(r, _)| (r.clone(), did.remove(r).unwrap_or_default())).collect())
}

/// Whether code that does this may write a table of a rule ([`is_table`]).
pub fn writes(does: &Uses, rule: &str) -> bool {
    does.writes.iter().any(|e| match table_eff(e) {
        // Code that is given one of a library's tables may only say that it writes some of them.
        Some(made) => is_table(made, rule) || is_table(rule, made),
        None => e == "Db" || is_eff_param(e),
    })
}

/// Whether a rule for the tables `rule` is one for the table that was made as `made`. All of a
/// library's go by `acme/accounts.*`, as in a grant.
pub fn is_table(made: &str, rule: &str) -> bool {
    grant_covers([&format!("Db<{rule}>")], &format!("Db<{made}>"))
}

/// A route, a schedule or a waiting job, and the definition it runs.
type Entry<'a> = (&'a String, &'a String);

/// What entry points of the version `ns` do, by route, with all that they use. What those that a
/// request reaches answer goes to whoever asked.
async fn entry_uses(cb: &mut Codebase, ns: &NsMap, entries: &[Entry<'_>]) -> Result<HashMap<String, Uses>> {
    let hashes: Vec<String> = entries.iter().map(|(_, h)| h.to_string()).collect();
    let does = |cb: &Codebase, env: &Env, all: &HashMap<String, Uses>| {
        let does = |(route, h): &Entry| {
            let mut does = all.get(*h).cloned().unwrap_or_default();
            if !is_schedule_key(route) && jobs::name_of(route).is_none() {
                does.leaves.extend(answers(cb, h, all, env));
            }
            (route.to_string(), does)
        };
        entries.iter().map(does).collect()
    };
    uses_in(cb, ns, &hashes, does).await
}

/// Add the tables that deletes go on to, as the rules of those say.
fn go_on(does: &mut Uses, rules: &GoesOn) {
    let mut due: Vec<String> = does.deletes.iter().filter_map(|e| table_eff(e)).map(String::from).collect();
    while let Some(table) = due.pop() {
        for (other, on_delete) in rules.iter().filter(|(to, _)| is_table(to, &table)).flat_map(|(_, from)| from) {
            let e = format!("Db<{other}>");
            if *on_delete == OnDelete::Cascade && does.deletes.insert(e.clone()) {
                due.push(other.clone());
            }
            does.writes.insert(e);
        }
    }
}

/// `then` with what each of these definitions of the version `ns` does, and all that they use, by
/// hash.
async fn uses_in<T: Default>(cb: &mut Codebase, ns: &NsMap, hashes: &[String], then: impl FnOnce(&Codebase, &Env, &HashMap<String, Uses>) -> T) -> Result<T> {
    if hashes.is_empty() {
        return Ok(T::default());
    }
    cb.load_for_checks(ns).await?;
    cb.preload(hashes).await?;
    let rules = deletes_go_on(cb, ns).await?;
    let base = EnvBase::new(cb, ns);
    let (pending, tables) = Default::default();
    let env = Env::with_base(cb, ns, &pending, &tables, &base);
    let items = hashes.iter().map(|h| Expr::new(ExprKind::Ref { h: h.to_string(), d: None })).collect();
    let mut all = uses(&Expr::new(ExprKind::List { items }), &env);
    all.values_mut().for_each(|does| go_on(does, &rules));
    Ok(then(cb, &env, &all))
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

/// What entry points that are not new write and send that they did not before, and which ones do.
pub fn wider(data: &[RouteData]) -> News {
    let of: Vec<(&str, DataUse)> =
        data.iter().filter(|d| d.was.is_some()).map(|d| (d.route.as_str(), DataUse { reads: vec![], ..d.news() })).filter(|(_, d)| !d.is_empty()).collect();
    let by = |has: &dyn Fn(&DataUse) -> bool| By::of(of.iter().filter(|(_, new)| has(new)).map(|(route, _)| route.to_string()).collect());
    gathered(&of.iter().map(|(_, new)| new).collect::<Vec<_>>(), by)
}

/// All that is in these, each once. `by` says who does it.
fn gathered(of: &[&DataUse], by: impl Fn(&dyn Fn(&DataUse) -> bool) -> By) -> News {
    let mut more = 0;
    let mut tables = |all: fn(&DataUse) -> &Vec<String>| -> Vec<TableNews> {
        let mut names: Vec<&String> = of.iter().flat_map(|n| all(n)).collect::<BTreeSet<_>>().into_iter().collect();
        names.sort_by(|a, b| utf16_cmp(a, b));
        more += names.len().saturating_sub(MAX_NEWS);
        names.into_iter().take(MAX_NEWS).map(|t| TableNews { table: t.clone(), by: by(&|d| all(d).contains(t)) }).collect()
    };
    let (reads, writes) = (tables(|d| &d.reads), tables(|d| &d.writes));
    let mut sent: Vec<&Sent> = of.iter().flat_map(|n| &n.sends).collect::<BTreeSet<_>>().into_iter().collect();
    sent.sort_by_key(|s| std::cmp::Reverse(s.label));
    more += sent.len().saturating_sub(MAX_NEWS);
    let sends = sent.into_iter().take(MAX_NEWS).map(|s| SentNews { sent: s.clone(), by: by(&|d| d.sends.contains(s)) }).collect();
    News { reads, writes, sends, more }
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

/// Where that is new: the entry points, or the functions among those that were looked at which
/// don't leave it to another one of them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct By {
    /// The first of them.
    pub by: Vec<String>,
    /// How many more there are.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

impl By {
    fn of(mut by: Vec<String>) -> By {
        let more = by.len().saturating_sub(MAX_BY);
        by.truncate(MAX_BY);
        By { by, more }
    }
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
        let Uses { mut reads, mut writes, mut leaves, gives, .. } = self.all.get(h).cloned().unwrap_or_default();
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
        walk_expr(&def.body, &mut |e| {
            if let ExprKind::Call { f, args, .. } = &e.k
                && let ExprKind::Builtin { name, .. } = &f.k
                && let Some(by) = answers_by(name).and_then(|n| args.get(n)).and_then(|a| hash_in(h, a))
            {
                found.push((by, name == "Route.with"));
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
            walk_expr(&def.body, &mut |e| {
                if let Some(used) = hash_in(&h, e) {
                    if cycle(&used) != cycle(&h) {
                        r.users.entry(cycle(&used).into()).or_default().insert(h.clone());
                    }
                    due.push(used);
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
            By::of(of.iter().filter(|(_, h, _)| !through.contains(cycle(h))).map(|(name, ..)| name.to_string()).collect())
        };
        gathered(&of.iter().map(|(_, _, new)| new).collect::<Vec<_>>(), by)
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

/// The data that has a label in the version served now (`old`, of the namespace `was`), and in
/// another one none or a lesser one. It is told of the parts of types, and of what functions give
/// back whose signature alone gives that its label: the label of anything else comes from those.
pub async fn lowered(cb: &mut Codebase, (was, old): (&NsMap, &Entries), (is, new): (&NsMap, &Entries)) -> Result<Vec<Lowered>> {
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
        (now < was).then(|| Lowered { what, was, now: Some(now).filter(|l| *l > Label::Public) })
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
    let (mut due, mut seen, mut most) = (vec![], HashSet::new(), Label::Public);
    walk_type(t, &mut |t| {
        if let Type::Named { h, .. } = t {
            due.push(h.clone());
        }
    });
    while let Some(h) = due.pop() {
        if let Some(d) = cb.try_def(&h).filter(|_| seen.insert(h))
            && let Def::Type(t) = &*d
        {
            most = labelled_parts(t).map(|(_, l)| l).fold(most, Label::max);
            due.extend(direct_deps(&d).1);
        }
    }
    most
}
