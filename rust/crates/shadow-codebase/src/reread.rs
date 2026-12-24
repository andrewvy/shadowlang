//! Is stored code what its own text gives?
//!
//! The checker takes what the resolver made of a text. It does not ask whether any text could
//! give that: whether the body of a function takes what its signature says, or a value has a
//! type that code can write. Code that an edit saved here came that way. A library's release
//! was put together somewhere else, so all of its code is saved again from the text it is shown
//! as. When that gives the same hashes, it is code that Shadowlang could have saved, and it does
//! what it says. The same is asked of the code that people are about to approve, as whoever can
//! write to a store can put there what no edit has saved.

use crate::changes::written_bytes;
use crate::env::impl_key;
use crate::names::{Called, Naming, Written};
use crate::{CbResult, Codebase, EditRequest, Kind, NsMap, err, is_store_err, key_of, libs_of};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use shadow_core::ast::Def;
use shadow_core::error::ShadowError;
use shadow_core::hash::{current_version, hash_of, split_hash, utf16_cmp};
use shadow_core::short_hash;
use shadow_lang::core::is_builtin_typedef;
use shadow_lang::lint::{GROUPS, Level, LintConfig};
use shadow_lang::{is_name, parse_program_imports};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::task::Poll;

/// How much code [`Codebase::unread`] saves again at once, in bytes. Other work on the same thread
/// goes on in between.
const AT_ONCE: usize = 1 << 18;

/// What it takes to save any definition besides, and to have a name there while others are saved,
/// also in bytes of code.
const EACH: usize = 1 << 10;
const NAME: usize = 8;

/// How often it may save as much as it was asked about, before it gives up on the rest. Code that
/// edits saved takes one time, and what was left on older versions a few more.
const TIMES: usize = 5;

/// A name that holds something else than its text gives.
#[derive(Debug, Clone, PartialEq)]
pub struct Misread {
    pub name: String,
    pub how: Mismatch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mismatch {
    /// It is under the name of a library, which exports something else or nothing by that name.
    NotExported { library: String },
    /// It was left on an older version of something, which has no name any more.
    Left { on: String },
    /// Its text can't be saved, and why.
    Refused(String),
    /// Its text gives another definition.
    Moved,
    /// Its hash is of a kind that nothing is saved under any more, so there is none to compare.
    OldHash,
    /// Too much of the code with it can't be saved again to look at all of it.
    Skipped,
}

impl std::fmt::Display for Misread {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let how = match &self.how {
            Mismatch::NotExported { library } => format!("is not what {library} exports"),
            Mismatch::Left { on } => format!("still uses {}, an older version that has no name any more", short_hash(on)),
            Mismatch::Refused(why) => format!("does not check: {why}"),
            Mismatch::Moved => "is not what its own text gives: saved again, it is another definition".into(),
            Mismatch::OldHash => "has a hash of an older kind (`shadow store rehash` moves all code to the current one)".into(),
            Mismatch::Skipped => "was not looked at, as too much of the code with it can't be saved again".into(),
        };
        let how: Vec<String> = how.split('\n').map(printable).collect();
        write!(f, "`{}` {}", printable(&self.name), how.join("\n"))
    }
}

/// A name that was not read from code can hold what a terminal acts on, so that is written out.
pub fn printable(name: &str) -> String {
    name.chars().flat_map(|c| if c.is_control() { c.escape_default().collect() } else { vec![c] }).collect()
}

/// Definitions, each with the name that its text has.
type Texts = Vec<(String, String)>;

/// Definitions that call each other, which can only be saved together: the place of each among all,
/// and what it takes to save them.
#[derive(Default)]
struct Unit {
    places: Vec<usize>,
    cost: usize,
}

/// Texts of definitions to save at once.
#[derive(Default)]
pub(crate) struct Sheet {
    /// Each with the name of what it defines.
    pub(crate) texts: Vec<(String, String)>,
    /// The line that each begins at.
    lines: Vec<u32>,
    /// How many lines there are.
    end: u32,
}

impl Sheet {
    pub(crate) fn add(&mut self, name: &str, code: String) {
        self.lines.push(self.end + 1);
        self.end += code.matches('\n').count() as u32 + 2;
        self.texts.push((name.to_string(), code + "\n\n"));
    }

    fn text(&self) -> String {
        self.texts.iter().map(|(_, text)| text.as_str()).collect()
    }

    /// The definition at this place: its name and its text.
    pub(crate) fn at(&self, place: usize) -> (&str, &str) {
        let (name, text) = &self.texts[place];
        (name, text)
    }

    /// The line of the text at this place that a line of all of them is.
    pub(crate) fn line_in(&self, place: usize, line: u32) -> u32 {
        (line + 1).saturating_sub(self.lines[place]).max(1)
    }

    /// The edit that saves them, without a word on how they are written.
    pub(crate) fn edit(&self) -> EditRequest {
        let allowed = GROUPS.iter().map(|(g, ..)| (g.to_string(), Level::Allow)).collect();
        let lints = Some(LintConfig { levels: Some(allowed), allow: None });
        EditRequest { source: Some(self.text()), lints, skip_docs: true, ..Default::default() }
    }

    /// The definitions that an error of this edit is about, by their place, each with what it says
    /// of it: those that it names, or the one it points into.
    pub(crate) fn wrong(&self, e: &ShadowError) -> Vec<(usize, Value)> {
        let errors = e.detail.get("errors").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![e.to_json()]);
        let at = e.pos.and_then(|p| self.lines.partition_point(|l| *l <= p.line).checked_sub(1));
        let named = |x: &Value| x.get("def").and_then(Value::as_str).and_then(|n| self.texts.iter().position(|(name, _)| name == n));
        errors.into_iter().filter_map(|x| Some((named(&x).or(at)?, x))).collect()
    }
}

/// What definitions are once they are saved again. Each is named by its place among them.
enum Again {
    /// What they were, with the names as they are then.
    Same(NsMap),
    /// Some come out as others: the `first` by themselves, and the `rest` for what they use.
    Moved { first: Vec<usize>, rest: Vec<usize> },
    /// These can't be saved, which says nothing of the others.
    Refused(Vec<(usize, Mismatch)>),
}

impl Codebase {
    /// Save all code that is `ns`'s own again from its text, at once and without keeping any of
    /// it, and find a definition that comes out as another one or not at all.
    pub async fn misread(&mut self, ns: &NsMap) -> CbResult<Option<Misread>> {
        self.load_ns(ns).await?;
        let libs = libs_of(ns, self);
        let mut own: Texts = vec![];
        for (n, h) in ns {
            let (alias, name) = n.split_once('.').unwrap_or((n, ""));
            match libs.get(alias) {
                None => own.push((n.clone(), h.clone())),
                Some(l) if name.is_empty() || l.exports.get(name) == Some(h) => {}
                Some(l) => return Ok(Some(Misread { name: n.clone(), how: Mismatch::NotExported { library: l.name.clone() } })),
            }
        }
        let ns = &self.paired(ns, &own);
        let misread = |(i, how): (usize, Mismatch)| Ok(Some(Misread { name: own[i].0.clone(), how }));
        let again = match self.save_again(ns, &own).await? {
            Again::Same(again) => again,
            Again::Moved { first, .. } => return misread((first[0], Mismatch::Moved)),
            Again::Refused(mut wrong) => return misread(wrong.swap_remove(0)),
        };
        // Who may look inside an opaque type is not in its hash.
        let (was, is) = (self.opaque_types(ns), self.opaque_types(&again));
        let other = was.into_iter().find(|(made, t)| is.get(made).is_none_or(|x| x.friends != t.friends));
        Ok(other.map(|(_, t)| Misread { name: t.name, how: Mismatch::Moved }))
    }

    /// Those of these definitions that can't be saved again from their own text, or come out as
    /// others. They are of `ns` or reached from there, and none is a library's.
    ///
    /// Unlike a release, a codebase may have code that was left on older versions of what it uses.
    /// So what has no name is given one, and what comes out as another definition is looked at again
    /// with what it was saved with.
    pub async fn unread(&mut self, ns: &NsMap, among: &IndexSet<String>) -> CbResult<Vec<Misread>> {
        let among_all: Vec<&String> = among.iter().collect();
        let key = hash_of(&json!(["unread", current_version(), ns.digest(), among_all]));
        if let Some(found) = self.known::<Vec<Misread>>(&key) {
            return Ok(found.to_vec());
        }
        let found = self.find_unread(ns, among).await?;
        let bytes = found.iter().map(|m| 2 * m.to_string().len()).sum();
        self.remember(&key, Arc::new(found.clone()), bytes);
        Ok(found)
    }

    async fn find_unread(&mut self, ns: &NsMap, among: &IndexSet<String>) -> CbResult<Vec<Misread>> {
        self.load_ns(ns).await?;
        self.preload(among).await?;
        let (named, texts, shown) = self.named(ns, among);
        let mut wrong: IndexMap<usize, Mismatch> = IndexMap::new();
        let mut units: IndexMap<&str, Unit> = IndexMap::new();
        for (i, (_, h)) in texts.iter().enumerate() {
            if split_hash(h).is_some_and(|(v, _)| v.name != current_version()) {
                wrong.insert(i, Mismatch::OldHash);
                continue;
            }
            let unit = units.entry(key_of(h)).or_default();
            unit.places.push(i);
            unit.cost += EACH + written_bytes(&*self.def(h));
        }
        // Groups to save again. What is left of one waits until each was saved once.
        let mut due: VecDeque<Vec<&Unit>> = VecDeque::new();
        let mut room = 0;
        for unit in units.values() {
            if unit.cost > room {
                due.push_back(vec![]);
                room = AT_ONCE;
            }
            room = room.saturating_sub(unit.cost);
            due.back_mut().expect("there is one by now").push(unit);
        }
        let cost = |group: &[&Unit]| NAME * named.len() + group.iter().map(|u| u.cost).sum::<usize>();
        let mut left = TIMES * due.iter().map(|group| cost(group)).sum::<usize>();
        while let Some(group) = due.pop_front() {
            let places: Vec<usize> = group.iter().flat_map(|u| &u.places).copied().collect();
            if cost(&group) > left {
                wrong.extend(places.into_iter().map(|i| (i, Mismatch::Skipped)));
                continue;
            }
            left -= cost(&group);
            give_way().await;
            let own: Texts = places.iter().map(|i| texts[*i].clone()).collect();
            let (found, unknown) = match self.save_again(&self.as_saved(&named, ns, &own), &own).await {
                Ok(Again::Same(_)) => continue,
                Ok(Again::Moved { first, rest }) => (first.into_iter().map(|i| (i, Mismatch::Moved)).collect(), rest),
                Ok(Again::Refused(found)) => (found, (0..own.len()).collect()),
                Err(e) if is_store_err(&e) => return Err(e),
                Err(e) => ((0..own.len()).map(|i| (i, Mismatch::Refused(e.message()))).collect(), vec![]),
            };
            if let [unit] = group[..] {
                // If one of them is wrong, those that it calls are of no use without it.
                wrong.extend(unit.places.iter().map(|i| (*i, found[0].1.clone())));
                wrong.extend(found.into_iter().rev().map(|(i, how)| (places[i], how)));
                continue;
            }
            let found: HashSet<usize> = found.into_iter().map(|(i, _)| places[i]).collect();
            let unknown: HashSet<usize> = unknown.into_iter().map(|i| places[i]).collect();
            let all = group.len();
            let (some, others): (Vec<&Unit>, _) = group.into_iter().partition(|u| u.places.iter().any(|i| found.contains(i)));
            // One may only be wrong for what another one goes by, such as an older impl. So they
            // are saved without the others, and each alone when all were wrong.
            if some.len() == all {
                due.extend(some.into_iter().map(|u| vec![u]));
                continue;
            }
            due.push_back(some);
            let others: Vec<&Unit> = others.into_iter().filter(|u| u.places.iter().any(|i| unknown.contains(i))).collect();
            due.extend(others.chunks(others.len().div_ceil(2).max(1)).map(<[_]>::to_vec));
        }
        wrong.sort_unstable_keys();
        Ok(wrong.into_iter().map(|(i, how)| Misread { name: shown[i].clone(), how }).collect())
    }

    /// Save these definitions of `ns` again from their text, at once and without keeping any of it.
    async fn save_again(&mut self, ns: &NsMap, own: &Texts) -> CbResult<Again> {
        let naming = self.naming(ns);
        let mut sheet = Sheet::default();
        for (name, h) in own {
            let code = self.print(&naming, name, h, &[]).ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))?;
            sheet.add(name, code);
        }
        let text = sheet.text();
        // Each text has to be read as the definition it is for, and none as a part of another's.
        if !self.defines(ns, &text, own.iter().map(|(name, _)| name.as_str())).unwrap_or(false) {
            let mut wrong = vec![];
            for (i, (name, text)) in sheet.texts.iter().enumerate() {
                match self.defines(ns, text, std::iter::once(name.as_str())) {
                    Ok(true) => {}
                    Ok(false) => wrong.push((i, Mismatch::Moved)),
                    Err(e) => wrong.push((i, self.refused(&naming, &own[i].0, &e.to_json()))),
                }
            }
            return if wrong.is_empty() { Err(err("internal", "definitions that can each be read can't be read together")) } else { Ok(Again::Refused(wrong)) };
        }
        let refused = |cb: &Codebase, e: Box<ShadowError>| {
            let wrong: Vec<_> = sheet.wrong(&e).into_iter().map(|(i, x)| (i, cb.refused(&naming, &own[i].0, &x))).collect();
            if wrong.is_empty() { Err(e) } else { Ok(Again::Refused(wrong)) }
        };
        let edit = EditRequest { saved_before: true, ..sheet.edit() };
        // Its tables keep the names they were made with, whichever library this branch is.
        let (library, unsent) = (self.library.take(), std::mem::take(&mut self.unsent));
        let saved = self.compute_edit_held(ns, &edit).await;
        (self.library, self.unsent) = (library, unsent);
        let again = match saved {
            Ok(r) => r.ns,
            Err(e) => return refused(self, e),
        };

        let moved: Vec<usize> = (0..own.len()).filter(|i| again.get(&own[*i].0) != Some(&own[*i].1)).collect();
        if moved.is_empty() {
            return Ok(Again::Same(again));
        }
        // What uses a definition that moves moves with it.
        let hashes: HashSet<&str> = moved.iter().map(|i| own[*i].1.as_str()).collect();
        let alone = |h: &str| !self.refers_to(h).iter().any(|x| key_of(x) != key_of(h) && hashes.contains(x.as_str()));
        let (first, rest) = moved.iter().partition(|i| alone(&own[**i].1));
        Ok(Again::Moved { first, rest })
    }

    /// Whether saving this text in `ns` writes the definitions of these names, in this order.
    pub(crate) fn defines<'a>(&self, ns: &NsMap, text: &str, names: impl Iterator<Item = &'a str>) -> CbResult<bool> {
        let (mut read, _) = parse_program_imports(text)?;
        self.name_impls(ns, &mut read, |_| &[]);
        Ok(read.iter().map(|d| d.name()).eq(names))
    }

    /// `ns` with a name that code can write for each of these definitions and all that they refer
    /// to, the text of each of them by that name, and what `ns` calls it.
    fn named(&self, ns: &NsMap, among: &IndexSet<String>) -> (NsMap, Texts, Vec<String>) {
        let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
        for (n, h) in ns {
            names.entry(h).or_default().push(n);
        }
        names.values_mut().for_each(|ns| ns.sort_by(|a, b| utf16_cmp(a, b)));
        let names = |h: &str| names.get(h).map(Vec::as_slice).unwrap_or_default();
        let mut out = ns.for_release();
        let mut called: HashMap<String, String> = HashMap::new();
        let mut new = 0;
        let mut call = |h: &str, out: &mut NsMap| {
            if let Some(n) = called.get(h) {
                return n.clone();
            }
            // A type has a capital, but for what is named like a value.
            let capital = match self.try_def(h).as_deref() {
                Some(Def::Type(t)) => Some(t.signal.is_none() && t.asset.is_none()),
                Some(Def::Fn(t)) if t.impl_.is_some() => None,
                _ => Some(false),
            };
            let fits = |n: &str| capital.is_none_or(|c| n.rsplit('.').next().is_some_and(|l| l.starts_with(char::is_uppercase) == c)) && is_name(n);
            let name = names(h).iter().find(|n| fits(n)).map(|n| n.to_string()).unwrap_or_else(|| {
                loop {
                    new += 1;
                    let n = format!("{}{new}", if capital == Some(true) { "Nameless" } else { "nameless" });
                    if !out.contains_key(&n) {
                        out.insert(n.clone(), h.to_string());
                        break n;
                    }
                }
            });
            // By two names it would be two tables, once one of them is saved again.
            if self.kind_of(h) == Some(Kind::Table) {
                let others = names(h).iter().filter(|n| **n != name && !self.is_pinned(ns, n));
                others.for_each(|n| _ = out.shift_remove(*n));
            }
            called.insert(h.to_string(), name.clone());
            name
        };
        let (mut texts, mut shown, mut written) = (Texts::new(), vec![], Written::new());
        for h in among.iter().filter(|h| !is_builtin_typedef(h)) {
            let name = call(h, &mut out);
            for x in self.refers_to(h).iter().filter(|x| !is_builtin_typedef(x)) {
                let to = call(x, &mut out);
                if names(x).iter().any(|n| *n != to) {
                    written.entry(name.clone()).or_default().insert(x.clone(), Called::By(to));
                }
            }
            shown.push(names(h).first().map_or_else(|| short_hash(h), |n| n.to_string()));
            texts.push((name, h.clone()));
        }
        for (made, friends) in ns.friends() {
            let friends = friends.iter().map(|f| ns.get(f).map_or_else(|| f.clone(), |h| call(h, &mut out)));
            let friends = friends.collect();
            out.set_friends(made, friends);
        }
        out.set_written(written);
        (out, texts, shown)
    }

    /// The names that code was given ([`Codebase::named`]) as they were for these definitions when
    /// they were saved: with the version of a table or of an impl that they use. Functions and tests
    /// that they don't use are left out, as an edit goes through all that is there. So is an impl
    /// that has no name in `was`: only code that was left behind goes by that.
    fn as_saved(&self, ns: &NsMap, was: &NsMap, own: &Texts) -> NsMap {
        let uses: HashSet<String> = own.iter().flat_map(|(_, h)| self.refers_to(h).into_iter().chain([h.clone()])).collect();
        // One table counts of those made with a name, and one impl of a trait for a type (`trait|type`).
        let mut versions: IndexMap<String, Vec<(&str, &str)>> = IndexMap::new();
        let mut out: HashSet<&str> = HashSet::new();
        for (n, h) in ns {
            let of = match self.try_def(h).as_deref() {
                Some(Def::Table(t)) if !self.is_pinned(ns, n) => Some(t.name.clone()),
                Some(Def::Fn(t)) if t.impl_.is_some() && (was.contains_key(n) || uses.contains(h)) => impl_key(t),
                Some(Def::Fn(_) | Def::Test(_)) if !uses.contains(h) => {
                    out.insert(n);
                    None
                }
                _ => None,
            };
            if let Some(of) = of {
                versions.entry(of).or_default().push((n, h));
            }
        }
        for versions in versions.values() {
            // Code that would go by one of them now and doesn't says so by not being what its text
            // gives.
            let Some((_, used)) = versions.iter().find(|(_, h)| uses.contains(*h)) else { continue };
            out.extend(versions.iter().filter(|(_, h)| h != used).map(|(n, _)| *n));
        }
        let mut then = ns.clone();
        then.retain(|n, _| !out.contains(n.as_str()));
        then
    }

    /// Why the text of `name` can't be saved, from the error `e`.
    fn refused(&self, naming: &Naming, name: &str, e: &Value) -> Mismatch {
        // What has no name is shown as a hash, which no code can write.
        if let Some(h) = naming.ns.get(name)
            && let Some(text) = self.print(naming, name, h, &[])
            && let Some((on, _)) = self.refers(naming, name, h).into_iter().find(|(x, names)| names.contains(&None) && text.contains(&short_hash(x)))
        {
            return Mismatch::Left { on };
        }
        let says = |k: &str| e.get(k).and_then(Value::as_str);
        let label = says("label").map(|l| format!(": {l}")).unwrap_or_default();
        Mismatch::Refused(format!("{}{label}", says("message").unwrap_or_default()))
    }

    /// `ns`, saying what the members of a cycle call each other. Two pairs of functions with the
    /// same code hold the same hashes, and a release does not say which of them belong
    /// together. Any way to pair them up gives the same code.
    fn paired(&self, ns: &NsMap, own: &Texts) -> NsMap {
        let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
        for (n, h) in own.iter().filter(|(_, h)| h.contains('.')) {
            names.entry(h).or_default().push(n);
        }
        names.values_mut().for_each(|ns| ns.sort_by(|a, b| utf16_cmp(a, b)));
        let mut written = Written::new();
        for (h, members) in &names {
            for other in self.members_used(h) {
                for (n, called) in members.iter().zip(names.get(other.as_str()).into_iter().flatten()) {
                    written.entry(n.to_string()).or_default().insert(other.clone(), Called::By(called.to_string()));
                }
            }
        }
        let mut out = ns.for_release();
        out.set_written(written);
        out
    }
}

/// Let other work on this thread go on.
async fn give_way() {
    let mut gave = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut gave, true) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}
