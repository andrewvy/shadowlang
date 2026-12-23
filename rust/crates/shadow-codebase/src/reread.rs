//! Is stored code what its own text gives?
//!
//! The checker takes what the resolver made of a text. It does not ask whether any text could
//! give that: whether the body of a function takes what its signature says, or a value has a
//! type that code can write. Code that an edit saved here came that way. A library's release
//! was put together somewhere else, so all of its code is saved again from the text it is shown
//! as. When that gives the same hashes, it is code that Shadowlang could have saved, and it does
//! what it says. The same is asked of the code that people are about to approve, as whoever can
//! write to a store can put there what no edit has saved.

use crate::env::impl_key;
use crate::names::{Called, Naming, Written};
use crate::{CbResult, Codebase, EditRequest, NsMap, err, is_store_err, key_of, libs_of};
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;
use shadow_core::ast::Def;
use shadow_core::error::ShadowError;
use shadow_core::hash::{current_version, split_hash, utf16_cmp};
use shadow_core::short_hash;
use shadow_lang::core::is_builtin_typedef;
use shadow_lang::lint::{GROUPS, Level, LintConfig};
use shadow_lang::typecheck::has_to_agree;
use shadow_lang::{is_name, parse_program_imports};
use std::collections::{HashMap, HashSet};

/// How often [`Codebase::unread`] saves code again before it gives up on the rest. Code that edits
/// saved takes one round, and a few more where it was left on older versions.
const ROUNDS: usize = 60;

/// Answers of [`Codebase::unread`] kept in memory. A promote asks the same more than once.
const MAX_UNREAD: usize = 4;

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
}

impl std::fmt::Display for Misread {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let how = match &self.how {
            Mismatch::NotExported { library } => format!("is not what {library} exports"),
            Mismatch::Left { on } => format!("still uses {}, an older version that has no name any more", short_hash(on)),
            Mismatch::Refused(why) => format!("does not check: {why}"),
            Mismatch::Moved => "is not what its own text gives: saved again, it is another definition".into(),
            Mismatch::OldHash => "has a hash of an older kind (`shadow store rehash` moves all code to the current one)".into(),
        };
        let how: Vec<String> = how.split('\n').map(printable).collect();
        write!(f, "`{}` {}", printable(&self.name), how.join("\n"))
    }
}

/// A name that was not read from code can hold what a terminal acts on, so that is written out.
pub fn printable(name: &str) -> String {
    name.chars().flat_map(|c| if c.is_control() { c.escape_default().collect() } else { vec![c] }).collect()
}

/// An answer of [`Codebase::unread`], with what it was asked.
pub(crate) struct Unread {
    ns: NsMap,
    among: IndexSet<String>,
    found: Vec<Misread>,
}

/// Definitions, each with the name that its text has.
type Texts = Vec<(String, String)>;

/// Some of them that can't be saved again, or come out as others: the place of each, and how.
type Wrong = Vec<(usize, Mismatch)>;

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
        let again = match self.save_again(ns, &own).await? {
            Ok(again) => again,
            Err(wrong) => {
                let (i, how) = wrong.into_iter().next().expect("one of them is wrong");
                return Ok(Some(Misread { name: own.swap_remove(i).0, how }));
            }
        };
        // Who may look inside an opaque type is not in its hash.
        let (was, is) = (self.opaque_types(ns), self.opaque_types(&again));
        let other = was.into_iter().find(|(made, t)| is.get(made).is_none_or(|x| x.friends != t.friends));
        Ok(other.map(|(_, t)| Misread { name: t.name, how: Mismatch::Moved }))
    }

    /// Those of these definitions that can't be saved again from their own text, or come out as
    /// others. They are of `ns` or reached from there, and none is a library's.
    ///
    /// Unlike a release, a codebase may have code that was left on older versions of what it uses,
    /// or that was saved before an impl it would go by now. So what has no name is given one, and
    /// what comes out as another definition is looked at again with what it was saved with.
    pub async fn unread(&mut self, ns: &NsMap, among: &IndexSet<String>) -> CbResult<Vec<Misread>> {
        if let Some(before) = self.unread.iter().find(|u| (&u.ns, &u.among) == (ns, among)) {
            return Ok(before.found.clone());
        }
        let found = self.find_unread(ns, among).await?;
        if self.unread.len() == MAX_UNREAD {
            self.unread.remove(0);
        }
        self.unread.push(Unread { ns: ns.clone(), among: among.clone(), found: found.clone() });
        Ok(found)
    }

    async fn find_unread(&mut self, ns: &NsMap, among: &IndexSet<String>) -> CbResult<Vec<Misread>> {
        self.load_ns(ns).await?;
        self.preload(among).await?;
        let (ns, texts, shown) = self.named(ns, among);
        let unit = |i: usize| key_of(&texts[i].1);
        let mut wrong: IndexMap<usize, Mismatch> = IndexMap::new();
        // Groups to save again, each definition with what was wrong with it so far.
        let skipped = Mismatch::Refused("it was not looked at, as too much of the code with it can't be saved again".into());
        let (now, before): (Vec<usize>, Vec<usize>) = (0..texts.len()).partition(|i| split_hash(&texts[*i].1).is_none_or(|(v, _)| v.name == current_version()));
        wrong.extend(before.into_iter().map(|i| (i, Mismatch::OldHash)));
        let mut due: Vec<IndexMap<usize, Mismatch>> = vec![now.into_iter().map(|i| (i, skipped.clone())).collect()];
        let mut rounds = 0;
        while let Some(group) = due.pop() {
            let ns = self.as_saved(&ns, group.keys().map(|i| texts[*i].1.as_str()));
            // Leave out what is wrong until all of the rest is what it was.
            let mut out: IndexMap<usize, Mismatch> = IndexMap::new();
            loop {
                let rest: Vec<usize> = group.keys().copied().filter(|i| !out.contains_key(i)).collect();
                if rest.is_empty() {
                    break;
                }
                if rounds == ROUNDS {
                    out.extend(rest.into_iter().map(|i| (i, group[&i].clone())));
                    break;
                }
                rounds += 1;
                let own: Texts = rest.iter().map(|i| texts[*i].clone()).collect();
                let found = match self.save_again(&ns, &own).await {
                    Ok(Ok(_)) => break,
                    Ok(Err(found)) => found,
                    Err(e) if is_store_err(&e) => return Err(e),
                    Err(e) => (0..own.len()).map(|i| (i, Mismatch::Refused(e.message()))).collect(),
                };
                // Those that call each other are saved together or not at all.
                for (i, how) in found {
                    for j in rest.iter().filter(|j| unit(**j) == unit(rest[i])) {
                        out.entry(*j).or_insert_with(|| how.clone());
                    }
                }
            }
            if out.is_empty() {
                continue;
            }
            let units: IndexSet<&str> = out.keys().map(|i| unit(*i)).collect();
            if out.len() < group.len() {
                due.push(out);
            } else if units.len() == 1 || rounds == ROUNDS {
                wrong.extend(out);
            } else {
                // One may only be wrong for what another one of them goes by.
                let (some, others) = out.into_iter().partition(|(i, _)| units.get_index_of(unit(*i)) < Some(units.len() / 2));
                due.extend([others, some]);
            }
        }
        wrong.sort_unstable_keys();
        Ok(wrong.into_iter().map(|(i, how)| Misread { name: shown[i].clone(), how }).collect())
    }

    /// Save these definitions of `ns` again from their text, at once and without keeping any of
    /// it. The answer is what `ns` is then, if that is what it was, and else what is wrong.
    async fn save_again(&mut self, ns: &NsMap, own: &Texts) -> CbResult<Result<NsMap, Wrong>> {
        let naming = self.naming(ns);
        // The text of each, and the line it begins at.
        let (mut texts, mut lines, mut line) = (vec![], vec![], 1);
        for (name, h) in own {
            let code = self.print(&naming, name, h, &[]).ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))?;
            lines.push(line);
            line += code.matches('\n').count() as u32 + 2;
            texts.push(code + "\n\n");
        }
        let text = texts.concat();
        // Each text has to be read as the definition it is for, and none as a part of another's.
        let read = |text: &str, own: &[(String, String)]| {
            let (mut read, _) = parse_program_imports(text)?;
            self.name_impls(ns, &mut read, &[]);
            Ok::<bool, Box<ShadowError>>(read.iter().map(|d| d.name()).eq(own.iter().map(|(name, _)| name.as_str())))
        };
        if !read(&text, own).unwrap_or(false) {
            let mut wrong = vec![];
            for (i, text) in texts.iter().enumerate() {
                match read(text, &own[i..=i]) {
                    Ok(true) => {}
                    Ok(false) => wrong.push((i, Mismatch::Moved)),
                    Err(e) => wrong.push((i, self.refused(&naming, &own[i].0, &e.to_json()))),
                }
            }
            return if wrong.is_empty() { Err(err("internal", "definitions that can each be read can't be read together")) } else { Ok(Err(wrong)) };
        }
        // The definitions that an error is about: those it names, or the one it points into.
        let refused = |cb: &Codebase, e: Box<ShadowError>| {
            let errors = e.detail.get("errors").and_then(Value::as_array).cloned().unwrap_or_else(|| vec![e.to_json()]);
            let at = e.pos.and_then(|p| lines.partition_point(|l| *l <= p.line).checked_sub(1));
            let named = |x: &Value| x.get("def").and_then(Value::as_str).and_then(|n| own.iter().position(|(name, _)| name == n));
            let wrong: Wrong = errors.iter().filter_map(|x| named(x).or(at).map(|i| (i, cb.refused(&naming, &own[i].0, x)))).collect();
            if wrong.is_empty() { Err(e) } else { Ok(Err(wrong)) }
        };
        let allowed = GROUPS.iter().map(|(g, ..)| (g.to_string(), Level::Allow)).collect();
        let lints = Some(LintConfig { levels: Some(allowed), allow: None });
        let edit = EditRequest { source: Some(text), lints, skip_docs: true, ..Default::default() };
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
            return Ok(Ok(again));
        }
        // What uses a definition that moves moves with it, so name those that use none.
        let hashes: HashSet<&str> = moved.iter().map(|i| own[*i].1.as_str()).collect();
        let alone = |h: &str| !self.refers_to(h).iter().any(|x| key_of(x) != key_of(h) && hashes.contains(x.as_str()));
        let first: Vec<usize> = moved.iter().copied().filter(|i| alone(&own[*i].1)).collect();
        Ok(Err(if first.is_empty() { moved } else { first }.into_iter().map(|i| (i, Mismatch::Moved)).collect()))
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

    /// `ns` as it was for these definitions when they were saved: without the impls of a type that
    /// came later, and with the version of a table or of an impl that they use.
    fn as_saved<'a>(&self, ns: &NsMap, of: impl Iterator<Item = &'a str>) -> NsMap {
        let uses: HashSet<String> = of.flat_map(|h| self.refers_to(h).into_iter().chain([h.to_string()])).collect();
        // One table counts of those made with a name, and one impl of a trait for a type (`trait|type`).
        let mut versions: IndexMap<String, Vec<(&str, &str)>> = IndexMap::new();
        for (n, h) in ns {
            let of = match self.try_def(h).as_deref() {
                Some(Def::Table(t)) if !self.is_pinned(ns, n) => Some(t.name.clone()),
                Some(Def::Fn(t)) => impl_key(t),
                _ => None,
            };
            if let Some(of) = of {
                versions.entry(of).or_default().push((n, h));
            }
        }
        let mut out = ns.clone();
        for (of, versions) in &versions {
            let used = versions.iter().find(|(_, h)| uses.contains(*h)).map(|(_, h)| *h);
            // All code has to agree on some impls, so code that doesn't go by one of those says so
            // by not being what its text gives.
            if used.is_none() && of.split_once('|').is_none_or(|(trait_, _)| has_to_agree(trait_)) {
                continue;
            }
            for (n, _) in versions.iter().filter(|(_, h)| Some(*h) != used) {
                out.shift_remove(*n);
            }
        }
        out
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
