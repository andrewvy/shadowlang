//! What people decide in a merge.
//!
//! [`super::both`] puts together what two changes did to one definition. What it leaves is for
//! people: a spot that both changed, a definition that one changed and the other took away, two
//! that got one name, or two versions of a library. [`Codebase::conflicts`] tells each as the text
//! of the definition. What is settled stands there as it is, and an open spot as every side has it.
//! So nobody has to look for it, or to write again what another change did three lines below.
//! Whoever picks a side for each spot, or writes it, settles the conflicts ([`Codebase::settle_conflicts`]).
//!
//! What there is to decide is worked out for the branch that the changes go to, as the merge is.
//! The answers go to the branch that they come from, with all that the other one has. That is what
//! its author would do by hand: merge the other branch, and write what is held. So whoever looks at
//! the branch finds the answers among its changes, and it can be merged then. The branch moves once,
//! when all of it checks, or not at all.
//!
//! Whoever does it by hand has the conflicts on their own branch, and settles them in their files.
//! [`Codebase::conflicts_within`] tells those, each version as a file has it.

use super::both::{Fits, Knot, Spot, Version, names_of, some};
use super::undo::{Left, Standing};
use super::{Branch, Change, Held, Joined, merge_of};
use crate::edit::{EditRequest, EditResult, Edited, LibChange};
use crate::offer::DocsOffer;
use crate::{BranchPtr, CbResult, Codebase, NsMap, err, err_with, obj};
use indexmap::IndexSet;
use serde::Serialize;
use serde_json::{Value, json};
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::hash::utf16_cmp;
use shadow_core::hash_of;
use shadow_lang::both::{Part, either};
use shadow_lang::parser::parse_file;
use shadow_lang::surface::Import;
use shadow_lang::typecheck::list;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// How often it works all out again when one of the branches moves meanwhile.
const TRIES: usize = 8;

/// A definition that a merge leaves in conflict, or a library, for whoever decides on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// What it is called after the merge.
    pub name: String,
    /// What it was called, where one of the sides gave it that name.
    pub was: Vec<String>,
    /// Its text: what is settled, and the spots to decide on, as the sides have them in their
    /// order. Of a library, which version that is. Empty where nobody can decide on it here.
    pub parts: Vec<Part>,
    /// Its text before any of the sides changed it, if there was one.
    pub before: Option<String>,
    pub sides: Vec<Side>,
    /// Nothing can be written for a library, only one of its versions taken.
    pub library: bool,
    /// What the sides did, all of it, where that goes together but doesn't check.
    pub together: Option<Together>,
    /// Stands for what somebody looks at who decides on this.
    pub seen: String,
}

/// Those who have the same version of it, before the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// Is it as the branch has it that the changes go to?
    pub target: bool,
    /// Did it take the definition away?
    pub gone: bool,
    /// The changes that made it so, which no other side knows of. The last one is first.
    pub changes: Vec<String>,
    /// The definition, where it is as a change left it.
    pub hash: Option<String>,
    /// Its text there: empty where it is gone, None where nothing can say it.
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Together {
    pub text: String,
    /// Why it doesn't check with everything else as it is.
    pub wrong: Option<Wrong>,
}

/// What is wrong with the text of a definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wrong {
    pub name: String,
    pub message: String,
    /// The line of the text that this is about, from 1 on, and what it says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
}

impl Wrong {
    /// An error in the text of this definition. `line` says which line of that a line is.
    pub(super) fn of((name, code): (&str, &str), error: &Value, line: impl Fn(u32) -> u32) -> Wrong {
        let mut e = ShadowError::from_json(error);
        let line = e.pos.take().map(|p| line(p.line));
        Wrong::at((name, code), e.in_a_line(None), line)
    }

    fn at((name, code): (&str, &str), message: String, line: Option<u32>) -> Wrong {
        let says = line.and_then(|l| code.lines().nth((l as usize).checked_sub(1)?)).map(str::trim);
        Wrong { name: name.into(), message, line, quote: says.filter(|l| !l.is_empty()).map(str::to_string) }
    }
}

/// What somebody decides on a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub name: String,
    /// The [`Conflict::seen`] of what they looked at.
    pub seen: String,
    /// What each of its open spots is to be, in the order of its text.
    pub says: Vec<Say>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Say {
    /// As one of the sides has it, by its place among them.
    Side(usize),
    /// What all sides did ([`Conflict::together`]).
    Together,
    /// This, or nothing.
    Text(String),
}

/// A definition with several versions, with its text as they are together, if that is one.
type Read<'k, 'a> = (&'k Knot<'a>, &'k Spot<'a>, Option<String>, Conflict);

/// One of the definitions that conflicts are about.
struct Open<'k, 'a> {
    knot: &'k Knot<'a>,
    spot: &'k Spot<'a>,
    is: Is,
}

enum Is {
    /// Nobody has to decide on this one, only on others that it is tied to.
    Text(String),
    Asked(Box<Conflict>),
}

impl Is {
    fn asked(&self) -> Option<&Conflict> {
        if let Is::Asked(c) = self { Some(c) } else { None }
    }
}

/// Lines with the end of the last one, if there are any.
fn ended(text: &str) -> String {
    if text.is_empty() || text.ends_with('\n') { text.to_string() } else { format!("{text}\n") }
}

impl Conflict {
    /// About how much memory it takes.
    fn bytes(&self) -> usize {
        let part = |p: &Part| match p {
            Part::Same(text) => text.len(),
            Part::Either { was, ways } => was.len() + ways.iter().map(String::len).sum::<usize>(),
        };
        let text = |t: &Option<String>| t.as_ref().map_or(0, String::len);
        let sides: usize = self.sides.iter().map(|s| 100 * (1 + s.changes.len()) + text(&s.text)).sum();
        500 + sides + self.parts.iter().map(part).sum::<usize>() + text(&self.before) + self.together.as_ref().map_or(0, |t| t.text.len())
    }

    /// How many spots there are to decide on.
    pub fn open(&self) -> usize {
        self.parts.iter().filter(|p| matches!(p, Part::Either { .. })).count()
    }

    fn with_seen(mut self) -> Conflict {
        let part = |p: &Part| match p {
            Part::Same(text) => json!(text),
            Part::Either { was, ways } => json!([was, ways]),
        };
        let (parts, sides): (Vec<Value>, Vec<_>) = (self.parts.iter().map(part).collect(), self.sides.iter().map(|s| (s.target, s.gone)).collect());
        self.seen = hash_of(&json!([self.name, self.was, parts, sides, self.together.as_ref().map(|t| &t.text)]));
        self
    }

    /// Its text once each spot is as somebody says. Nothing if it is to go.
    fn text(&self, says: &[Say]) -> CbResult<String> {
        if says.len() != self.open() {
            return Err(err("usage", format!("`{}` has {} to decide on, and this says what {} are to be", self.name, spots(self.open()), says.len())));
        }
        let mut says = says.iter();
        let mut out = String::new();
        for part in &self.parts {
            let ways = match part {
                Part::Same(text) => {
                    out.push_str(text);
                    continue;
                }
                Part::Either { ways, .. } => ways,
            };
            match (says.next().expect("one for each"), &self.together) {
                (Say::Side(i), _) if *i < ways.len() => out.push_str(&ways[*i]),
                (Say::Side(i), _) => return Err(err("usage", format!("`{}` has {} sides, and none is number {i}", self.name, ways.len()))),
                (Say::Together, Some(t)) => out.push_str(&t.text),
                (Say::Together, None) => return Err(err("usage", format!("what the sides did to `{}` doesn't go together", self.name))),
                (Say::Text(_), _) if self.library => return Err(err("usage", format!("`{}` is a library: take one of its versions", self.name))),
                (Say::Text(text), _) => out.push_str(&ended(&text.replace("\r\n", "\n"))),
            }
        }
        Ok(out.trim_end().to_string())
    }
}

fn spots(n: usize) -> String {
    if n == 1 { "1 spot".into() } else { format!("{n} spots") }
}

fn called(names: &[&str]) -> String {
    list(&names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>())
}

/// What a change is called that settles these.
fn title(of: &[&Fits]) -> String {
    let (n, names) = names_of(of);
    resolves(n, &names)
}

fn resolves(n: usize, names: &str) -> String {
    format!("Resolve the {} in {names}", if n == 1 { "conflict" } else { "conflicts" })
}

/// What an edit is called that moves these names and does nothing but settle conflicts. `settles`:
/// what it says that it is about, as one that somebody renamed is held by its older name.
pub(crate) fn settling(moved: &IndexSet<&str>, held: &[Held], settles: &[(String, Vec<String>)]) -> Option<String> {
    let is_held = |name: &str| held.iter().any(|h| h.name == name);
    let is_all = moved.iter().any(|n| is_held(n)) && moved.iter().all(|n| is_held(n) || settles.iter().any(|(name, _)| name == n));
    let names: Vec<String> =
        if settles.is_empty() { moved.iter().map(ToString::to_string).collect() } else { settles.iter().map(|(name, _)| name.clone()).collect() };
    is_all.then(|| resolves(names.len(), &some(names)))
}

/// What the code of a conflict is read with: the text of what a change left, the names it uses,
/// the versions of libraries that it stands for, and whether what it is about is all a library's.
struct Reads<'r> {
    text: &'r dyn Fn(&Left) -> Option<String>,
    ns: &'r NsMap,
    pins: &'r HashMap<String, String>,
    of_library: bool,
}

/// Other than what these answers are about, by the names that they are about.
fn stale(names: &[&str]) -> Box<ShadowError> {
    let (is, them) = if names.len() == 1 { ("is", "it") } else { ("are", "them") };
    let text = format!("{} {is} not in conflict as before, because somebody changed {them} meanwhile", called(names));
    err_with("stale", text, obj(&[("names", json!(names))]), DiagParts::default())
}

/// These definitions can't be what somebody says.
fn refused(wrong: &[Wrong]) -> Box<ShadowError> {
    let first = &wrong[0];
    let at = first.line.map(|l| format!(", line {l}")).unwrap_or_default();
    let more = if wrong.len() > 1 { format!(" (and {} more)", wrong.len() - 1) } else { String::new() };
    err_with("check", format!("`{}`{at}: {}{more}", first.name, first.message), obj(&[("wrong", json!(wrong))]), DiagParts::default())
}

/// What each knot of conflicts is to be, as somebody says.
fn decided<'k, 'a>(open: &[Open<'k, 'a>], answers: &[Answer]) -> CbResult<(Vec<Fits<'k, 'a>>, Vec<LibChange>)> {
    let asked = || open.iter().filter_map(|o| o.is.asked()).filter(|c| c.open() > 0);
    let known: HashMap<&str, &Conflict> = asked().map(|c| (c.name.as_str(), c)).collect();
    let other: Vec<&str> = answers.iter().filter(|a| known.get(a.name.as_str()).is_none_or(|c| c.seen != a.seen)).map(|a| a.name.as_str()).collect();
    if !other.is_empty() {
        return Err(stale(&other));
    }
    let answers: HashMap<&str, &Answer> = answers.iter().map(|a| (a.name.as_str(), a)).collect();
    let missing: Vec<&str> = asked().map(|c| c.name.as_str()).filter(|n| !answers.contains_key(n)).collect();
    if !missing.is_empty() {
        let is = if missing.len() == 1 { "is" } else { "are" };
        return Err(err_with("stale", format!("{} {is} in conflict too", called(&missing)), obj(&[("names", json!(missing))]), DiagParts::default()));
    }
    let (mut fits, mut libs) = (vec![], vec![]);
    for tied in open.chunk_by(|a, b| std::ptr::eq(a.knot, b.knot)) {
        let mut code = vec![];
        for o in tied {
            match &o.is {
                Is::Text(text) => code.push((o.spot, text.clone())),
                Is::Asked(c) if c.open() == 0 => {}
                Is::Asked(c) => {
                    let says = &answers[c.name.as_str()].says;
                    let text = c.text(says)?;
                    match says[..] {
                        [Say::Side(i)] if c.library => libs.push(LibChange { alias: c.name.clone(), def: c.sides[i].hash.clone() }),
                        _ => code.push((o.spot, text)),
                    }
                }
            }
        }
        if tied.iter().all(|o| o.is.asked().is_none_or(|c| c.open() > 0)) {
            fits.push(Fits { knot: tied[0].knot, code, alike: false });
        }
    }
    Ok((fits, libs))
}

impl Codebase {
    /// What somebody has to decide before a branch can have the changes that some heads reach,
    /// which [`Codebase::preview`] says are held. Nothing is written.
    pub async fn conflicts(&mut self, into: &str, incoming: &[String]) -> CbResult<Vec<Conflict>> {
        let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
        let key = hash_of(&json!(["conflicts", incoming, dst.ns, dst.head]));
        if let Some(found) = self.known::<Vec<Conflict>>(&key) {
            return Ok(Vec::clone(&found));
        }
        let found = self.conflicts_onto(&dst, incoming).await;
        self.unsent.clear();
        let found = found?;
        self.remember(&key, Arc::new(found.clone()), found.iter().map(Conflict::bytes).sum());
        Ok(found)
    }

    async fn conflicts_onto(&mut self, dst: &BranchPtr, incoming: &[String]) -> CbResult<Vec<Conflict>> {
        let set = self.branch_set(dst).await?;
        let before = self.get_ns(&dst.ns).await?;
        let on = (dst, &set, &before);
        let Some(j) = self.join(on, incoming, "").await? else { return Ok(vec![]) };
        let (ns, knots) = self.left_open(on, &j).await?;
        let open = self.read_open(on, &j, &ns, &knots).await?;
        Ok(open.into_iter().filter_map(|o| if let Is::Asked(c) = o.is { Some(*c) } else { None }).collect())
    }

    /// The definitions that a branch has several versions of, each version as a file says it with
    /// these `use` lines, which are by the names of the definitions. Nobody has to decide on one
    /// without open spots: what the sides did to it goes together, and waits for others.
    pub async fn conflicts_within(&mut self, branch: &BranchPtr, imports: &HashMap<String, Vec<Import>>) -> CbResult<Vec<Conflict>> {
        let set = self.branch_set(branch).await?;
        if set.held.is_empty() {
            return Ok(vec![]);
        }
        let before = self.get_ns(&branch.ns).await?;
        let on = (branch, &set, &before);
        let j = self.as_is(on).await?;
        let read = async {
            let (ns, knots) = self.left_open(on, &j).await?;
            let read = self.read(on, &j, &ns, &knots, imports).await?;
            Ok(read.into_iter().map(|(_, _, code, c)| Conflict { together: code.map(|text| Together { text, wrong: None }), ..c }).collect())
        };
        let found = read.await;
        // The names that these get are only for reading.
        self.unsent.clear();
        found
    }

    /// Settle what [`Codebase::conflicts`] says is open between a branch, `from`, with these heads
    /// and the one that it goes to, `into`, as somebody says: `from` gets the changes of the other
    /// one, and what `author` decided. What nobody can decide on here stays in conflict there.
    pub async fn settle_conflicts(&mut self, [from, into]: [&str; 2], heads: &[String], answers: &[Answer], author: &str) -> CbResult<EditResult> {
        // Of docs that both changed, those of the branch stay: they are what it offers.
        let docs = self.docs_offer(into, from).await?.map(|d| DocsOffer { given: vec![d.map.clone()], ..d });
        for _ in 0..TRIES {
            let Some((src, etag)) = self.get_branch(from).await? else { return Err(err("missing", format!("no branch named '{from}'"))) };
            let Some((dst, _)) = self.get_branch(into).await? else { return Err(err("missing", format!("no branch named '{into}'"))) };
            let (now, seen): (HashSet<String>, HashSet<String>) = (self.branch_heads(&src).await?.into_iter().collect(), heads.iter().cloned().collect());
            if now != seen {
                return Err(err("stale", format!("'{from}' has other changes by now")));
            }
            let done = self.settle_onto((from, &src, &etag), (into, &dst), heads, answers, author).await.inspect_err(|_| self.unsent.clear())?;
            if let Some(r) = done {
                return Ok(self.bring_docs(r, [into, from], docs.as_ref()).await?.0);
            }
        }
        Err(err("contention", format!("branch '{from}' is too contended; try again")))
    }

    async fn settle_onto(
        &mut self,
        (from, src, etag): (&str, &BranchPtr, &str),
        (into, dst): (&str, &BranchPtr),
        heads: &[String],
        answers: &[Answer],
        author: &str,
    ) -> CbResult<Option<EditResult>> {
        let set = self.branch_set(dst).await?;
        let before = self.get_ns(&dst.ns).await?;
        let on = (dst, &set, &before);
        let nothing = || err("stale", format!("nothing is in conflict between '{from}' and '{into}'"));
        let Some(j) = self.join(on, heads, author).await? else { return Err(nothing()) };
        let (ns, knots) = self.left_open(on, &j).await?;
        let open = self.read_open(on, &j, &ns, &knots).await?;
        let (fits, libs) = decided(&open, answers)?;
        if fits.is_empty() {
            return Err(nothing());
        }
        let saved = self.save_decided(&ns, &fits, libs).await?;
        let made = self.settling(&j, (&ns, &saved), &fits, author, title).await?;
        let titles = made.iter().map(|c| c.intent.clone()).collect::<Vec<_>>().join(", ");
        let settled: Vec<Held> = fits.iter().flat_map(|f| &f.knot.held).map(|h| Held::clone(h)).collect();

        // All of that goes to the other branch.
        let mine = self.branch_set(src).await?;
        let names = self.get_ns(&src.ns).await?;
        let Joined { g, mut all, made: put_together, both, .. } = j;
        all.retain(|c| !put_together.contains(c));
        let made = put_together.iter().map(|id| g.nodes[id].clone()).chain(made).collect();
        let j = self.with_all((src, &mine, &names), g, all, made).await?;
        self.check_settled(&j.ns, &settled, &j.moved.held).await?;
        let held = j.moved.held.iter().map(|h| h.name.clone()).collect();
        let into = into.to_string();
        let intent = move |cs: &[&Change]| if cs.is_empty() { titles.clone() } else { merge_of(&into, cs) };
        let r = self.land((from, etag), (src, &mine, &names), &set.heads, Joined { both, ..j }, author, &intent).await?;
        Ok(r.map(|r| EditResult { held, ..r }))
    }

    /// The conflicts that are left on a branch with changes that came to it, those that belong
    /// together as one. And the names as they are with these settled, as far as that is known:
    /// what gets another name has it.
    async fn left_open<'a>(&mut self, on: Branch<'_>, j: &'a Joined) -> CbResult<(NsMap, Vec<Knot<'a>>)> {
        let standing = Standing::new(&j.g, &j.all);
        let mut knots = Knot::all(&standing, j);
        knots.retain(|k| !self.is_of_library(on, j, k));
        let ns = match self.with_names(on, j, &knots).await? {
            Some(ns) => ns,
            None => {
                knots.retain(|k| !k.renamed);
                j.ns.clone()
            }
        };
        let known: HashSet<&str> = knots.iter().flat_map(|k| &k.held).map(|h| h.name.as_str()).collect();
        let rest: Vec<Knot> = j.moved.held.iter().filter(|h| j.met(h) && !known.contains(h.name.as_str())).map(|h| Knot::by_name(&standing, j, h)).collect();
        knots.extend(rest);
        knots.sort_by(|a, b| utf16_cmp(&a.held[0].name, &b.held[0].name));
        Ok((ns, knots))
    }

    /// The definitions with several versions that these are about, which have the names of `ns`, and
    /// what those are together, if that is a definition.
    async fn read<'k, 'a>(
        &mut self,
        on: Branch<'_>,
        j: &'a Joined,
        ns: &NsMap,
        knots: &'k [Knot<'a>],
        imports: &HashMap<String, Vec<Import>>,
    ) -> CbResult<Vec<Read<'k, 'a>>> {
        let says = self.said_in(knots).await?;
        let mut pins: HashMap<String, String> = HashMap::new();
        for h in knots.iter().flat_map(|k| &k.held).flat_map(|h| &h.candidates).filter_map(|c| c.hash.as_ref()) {
            if let Some(lib) = self.pin(h).await? {
                pins.insert(h.clone(), format!("{} {}", lib.name, lib.version));
            }
        }
        let bases = knots.iter().flat_map(|k| &k.spots).flat_map(|s| s.version.left()).map(|l| &l.hash);
        for h in bases.filter(|_| !pins.is_empty()).collect::<IndexSet<_>>() {
            if let Some(lib) = self.pin(h).await? {
                pins.insert(h.clone(), format!("{} {}", lib.name, lib.version));
            }
        }
        let several = |k: &'k Knot<'a>| k.spots.iter().filter(|s| matches!(s.version, Version::Both(..))).map(move |s| (k, s));
        let reader = self.reader(ns, j, knots, &says).await?;
        let standing = Standing::new(&j.g, &j.all);
        let read = |(k, s): (&'k Knot<'a>, &'k Spot<'a>)| {
            // A file may still call it as it was called.
            let imports = std::iter::once(&s.name).chain(k.held.iter().map(|h| &h.name)).find_map(|n| imports.get(n));
            let text = |l: &Left| reader.text(self, &s.name, l, imports.map(Vec::as_slice).unwrap_or_default());
            let (code, c) = self.conflict_of(Reads { text: &text, ns, pins: &pins, of_library: self.is_of_library(on, j, k) }, &standing, j, (k, s));
            (k, s, code, c)
        };
        Ok(knots.iter().flat_map(several).map(read).collect())
    }

    /// What there is to decide on these, which have the names of `ns`.
    async fn read_open<'k, 'a>(&mut self, on: Branch<'_>, j: &'a Joined, ns: &NsMap, knots: &'k [Knot<'a>]) -> CbResult<Vec<Open<'k, 'a>>> {
        let read = self.read(on, j, ns, knots, &HashMap::new()).await?;
        // What goes together and still is in conflict didn't check, unless what it is tied to is
        // the reason.
        let there = self.unsent.len();
        let of = |(k, s, code, _): &Read<'k, 'a>| Some(Fits { knot: k, code: vec![(*s, code.clone()?)], alike: false });
        let fits: Vec<Fits> = read.iter().filter_map(of).collect();
        let (_, wrong) = self.save_fitting(ns, fits).await?;
        self.unsent.truncate(there);
        let wrong: HashMap<String, Wrong> = wrong.into_iter().map(|w| (w.name.clone(), w)).collect();
        let asks = |s: &Spot, code: &Option<String>| code.is_none() || wrong.contains_key(&s.name);
        let mut out = vec![];
        for tied in read.chunk_by(|a, b| std::ptr::eq(a.0, b.0)) {
            let some = tied.iter().any(|(_, s, code, _)| asks(s, code));
            // Those that belong together are settled together.
            let unknown = tied.iter().any(|(_, s, code, c)| asks(s, code) && c.parts.is_empty());
            for (knot, spot, code, c) in tied {
                let is = match code {
                    Some(code) if some && !asks(spot, &Some(code.clone())) => Is::Text(code.clone()),
                    _ => {
                        let together = code.clone().map(|text| Together { text, wrong: wrong.get(&spot.name).cloned() });
                        let parts = if unknown { vec![] } else { c.parts.clone() };
                        Is::Asked(Box::new(Conflict { together, parts, ..c.clone() }.with_seen()))
                    }
                };
                out.push(Open { knot, spot, is });
            }
        }
        Ok(out)
    }

    /// The versions of a definition as something to decide on, and what they are together, if that
    /// is a definition.
    fn conflict_of<'a>(
        &self,
        Reads { text: read, ns, pins, of_library }: Reads<'_>,
        standing: &Standing<'a>,
        j: &Joined,
        (knot, spot): (&Knot<'a>, &Spot<'a>),
    ) -> (Option<String>, Conflict) {
        let library = knot.held.iter().flat_map(|h| &h.candidates).any(|c| c.hash.as_ref().is_some_and(|h| pins.contains_key(h)));
        let text = |l: &Left| match library || of_library {
            true => pins.get(&l.hash).cloned(),
            false => read(l),
        };
        let Version::Both(_, two) = &spot.version else { unreachable!("there is more than one version") };
        let defines = |code: &String| self.defines(ns, code, std::iter::once(spot.name.as_str())).unwrap_or(false);
        let code = if library || of_library { None } else { spot.version.text(&text).filter(defines) };

        let here = |v: &Version| v.by().iter().all(|c| j.have.contains(&c.id));
        let mut sides: Vec<(&Version, Option<String>)> = two.iter().flat_map(|v| v.sides(&text)).collect();
        sides.sort_by_key(|(v, _)| !here(v));
        let by: Vec<Vec<&Change>> = sides.iter().map(|(v, _)| v.by()).collect();
        let was = spot.before(standing, &by).and_then(|v| v.text(&text));
        let spots = match (&was, &sides[..]) {
            (Some(was), [(one, Some(x)), (other, Some(y))]) if code.is_none() && !library && ![one, other].iter().any(|v| matches!(v, Version::Gone(_))) => {
                either(was, x, y).filter(|parts| parts.iter().any(|p| matches!(p, Part::Either { .. })))
            }
            _ => None,
        };
        let whole = || {
            let ways = sides.iter().map(|(_, text)| text.as_deref().map(ended)).collect::<Option<Vec<_>>>()?;
            Some(vec![Part::Either { was: ended(was.as_deref().unwrap_or_default()), ways }])
        };

        let held = knot.held.iter().map(|h| h.name.as_str()).chain(knot.spots.iter().map(|s| s.name.as_str()));
        let twice = j.moved.defs.has(&spot.name);
        let names: IndexSet<&str> = match knot.renamed {
            true => held.collect(),
            false if twice => j.moved.defs.names_with(&spot.name),
            false => IndexSet::from([spot.name.as_str()]),
        };
        let side = |i: usize| {
            let others = (0..by.len()).filter(|o| *o != i).flat_map(|o| by[o].clone()).collect::<Vec<_>>();
            let only = standing.only_of(&names, &by[i], &others).into_iter();
            let mut changes: Vec<String> = only.map(|c| c.id.clone()).filter(|c| !j.made.contains(c)).collect();
            if changes.is_empty() {
                changes = by[i].iter().rev().map(|c| c.id.clone()).collect();
            }
            let hash = if let Version::Left(l) = sides[i].0 { Some(l.hash.clone()) } else { None };
            Side { target: here(sides[i].0), gone: matches!(sides[i].0, Version::Gone(_)), changes, hash, text: sides[i].1.clone() }
        };
        let had = |n: &str| spot.version.left().iter().any(|l| l.name == n);
        let gone = names.iter().filter(|n| **n != spot.name && had(n) && (twice || knot.gone().any(|h| h.name == **n)));
        let conflict = Conflict {
            name: spot.name.clone(),
            was: gone.map(|n| n.to_string()).collect(),
            parts: spots.or_else(whole).unwrap_or_default(),
            sides: (0..sides.len()).map(side).collect(),
            before: was,
            library,
            together: None,
            seen: String::new(),
        };
        (code, conflict)
    }

    /// Why this can't be the text of a definition, if that says so already.
    fn misfit(&self, ns: &NsMap, name: &str, code: &str) -> Option<Wrong> {
        let wrong = |message: String, line: Option<u32>| Some(Wrong::at((name, code), message, line));
        let read = match parse_file(code) {
            Ok(read) => read,
            Err(e) => return Some(Wrong::of((name, code), &e.to_json(), |l| l)),
        };
        if !self.defines(ns, code, std::iter::once(name)).unwrap_or(false) {
            return wrong(format!("this has to define `{name}` and nothing else"), None);
        }
        // Nothing of that is part of the code, so it would be lost without a word.
        if read.docs.is_empty() && read.public.is_empty() && read.imports.is_empty() {
            return None;
        }
        wrong("only code can be written here: docs, `pub` and `use` lines stay as they are".into(), read.docs.first().map(|d| d.pos.line))
    }

    /// Save what definitions are to be in `ns`, all of them at once.
    async fn save_decided(&mut self, ns: &NsMap, fits: &[Fits<'_, '_>], libs: Vec<LibChange>) -> CbResult<Edited> {
        let written = fits.iter().flat_map(|f| &f.code).filter(|(_, code)| !code.is_empty());
        let wrong: Vec<Wrong> = written.filter_map(|(s, code)| self.misfit(ns, &s.name, code)).collect();
        if !wrong.is_empty() {
            return Err(refused(&wrong));
        }
        let (sheet, _) = self.sheet(&self.naming(ns), fits);
        let gone = fits.iter().flat_map(|f| &f.code).filter(|(s, code)| code.is_empty() && ns.contains_key(&s.name));
        let deletes: Vec<String> = gone.map(|(s, _)| s.name.clone()).collect();
        if sheet.texts.is_empty() && deletes.is_empty() && libs.is_empty() {
            return Ok(Edited { ns: ns.clone(), ..Edited::default() });
        }
        let edit = EditRequest { deletes: deletes.clone(), libs, ..sheet.edit() };
        self.compute_edit_held(ns, &edit).await.map_err(|e| {
            let wrong: Vec<Wrong> = sheet.wrong(&e).iter().map(|(i, x)| Wrong::of(sheet.at(*i), x, |l| sheet.line_in(*i, l))).collect();
            // Who still uses what is to go.
            let users: Vec<&str> = e.detail.get("dependents").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            let used = |n: &String| {
                let by: Vec<&str> = users.iter().filter_map(|u| u.strip_suffix(&format!(" uses `{n}`"))).collect();
                (!by.is_empty()).then(|| Wrong {
                    name: n.clone(),
                    message: format!("it can't go, because {} still {} it", called(&by), if by.len() == 1 { "uses" } else { "use" }),
                    line: None,
                    quote: None,
                })
            };
            let wrong: Vec<Wrong> = wrong.into_iter().chain(deletes.iter().filter_map(used)).collect();
            if wrong.is_empty() { e } else { refused(&wrong) }
        })
    }
}
