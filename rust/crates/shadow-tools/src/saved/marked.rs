//! What a file gets for a definition that somebody has to decide on: each spot where the sides
//! differ as every one of them has it, between lines that editors know
//! ([`shadow_lang::markers`]).
//!
//! The sides are several changes on the branch, as when another one was merged into it, or the
//! file with a change that isn't saved and the branch. What only one of them did is there once, and
//! comments stay where they are. A file with such lines can't be read, so nothing of it is saved
//! before each spot is as somebody wants it.

use super::File;
use super::change::{Became, Change};
use super::compare::{Beside, beside};
use super::joined::{Has, Three, docs_of_both, following, renamed};
use super::notes::{Asked, At, Notes};
use super::parts::{Docs, Part, byte_of, parts_of};
use super::pulled::newline;
use crate::nav::Result;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use shadow_codebase::{BranchPtr, Codebase, Conflict};
use shadow_deploy::env::Environments;
use shadow_deploy::look::Look;
use shadow_deploy::requests::title_of;
use shadow_docs::{comment_lines, with_docs};
use shadow_lang::attributes::impl_name;
use shadow_lang::both::{Part as Spot, either, whole};
use shadow_lang::comments::{kept, kept_in, without};
use shadow_lang::lexer::{fingerprint, lex};
use shadow_lang::markers::{marked, sign_of};
use std::collections::{HashMap, HashSet};

/// What a merge brought: only what that is in conflict with is to be decided on then, and a version
/// can be called after the branch that it is from. Nothing: all that is still open.
#[derive(Clone, Copy, Debug, Default)]
pub struct Came<'a> {
    /// Empty where no branch has it, as with a change that was picked.
    pub from: &'a str,
    /// The changes that came.
    pub changes: &'a [String],
}

impl Came<'_> {
    fn brought(&self, side: &shadow_codebase::Side) -> bool {
        side.changes.iter().any(|c| self.changes.contains(c))
    }

    /// The last of the changes that came to each name, as whoever made it. The branch has them by a
    /// merge, which says nothing of that.
    pub(super) async fn whose(&self, cb: &mut Codebase) -> Result<HashMap<String, Whose>> {
        let mut last = HashMap::new();
        for c in cb.get_changes(self.changes).await? {
            let by = Whose { of: self.from.into(), by: Some((c.author.clone(), c.intent.clone(), c.time.clone())), gone: false };
            last.extend(c.touches().into_keys().map(|name| (name, by.clone())));
        }
        Ok(last)
    }
}

/// Whose a version of a definition is.
#[derive(Clone, Debug, PartialEq)]
pub struct Whose {
    /// The branch or the file that has it. Empty where the change says enough.
    pub of: String,
    /// The last change that made it: its author, what they said that they did, and when.
    pub by: Option<(String, String, String)>,
    /// The definition is gone there.
    pub gone: bool,
}

impl Whose {
    fn file(file: &File<'_>) -> Whose {
        Whose { of: file.label.into(), by: None, gone: false }
    }

    /// `main: "Shorter greeting" by ada`.
    pub fn label(&self, look: &Look) -> String {
        let by = self.by.as_ref().map(|(author, intent, _)| format!("\"{}\" by {}", title_of(intent), look.who(author)));
        let says: Vec<String> = Some(self.of.clone()).filter(|of| !of.is_empty()).into_iter().chain(by).collect();
        says.join(": ") + if self.gone { ", which deletes it" } else { "" }
    }
}

/// A definition that two sides changed, and what a file has of it now.
#[derive(Clone, Debug)]
pub struct Marked {
    pub name: String,
    /// The names that the branch has several versions of for it. None: only the file isn't as the
    /// branch has it.
    pub held: Vec<String>,
    /// The line of the file where the first spot is, or where the definition is without any.
    pub line: u32,
    /// How many spots there are where each side's lines stand.
    pub spots: usize,
    /// The file got what all of them did, which goes together in one text.
    pub joined: bool,
    /// In the order that they stand in.
    pub sides: Vec<Whose>,
}

impl Marked {
    /// For programs.
    pub fn to_json(&self) -> Value {
        let side = |s: &Whose| {
            let mut side = json!({ "of": s.of, "gone": s.gone });
            if let Some((author, intent, time)) = &s.by {
                (side["author"], side["intent"], side["time"]) = (json!(author), json!(intent), json!(time));
            }
            side
        };
        json!({ "name": self.name, "line": self.line, "spots": self.spots, "open": !self.held.is_empty(), "sides": self.sides.iter().map(side).collect::<Vec<_>>() })
    }
}

/// What becomes of a definition in a file.
pub(super) struct Mark {
    /// What the file calls it so far.
    pub(super) key: String,
    /// What it says then, in lines. None: what it says already.
    text: Option<String>,
    /// The conflict on the branch that this is about, if it is one.
    pub(super) asked: Option<Asked>,
    pub(super) told: Marked,
}

impl Mark {
    /// What the branch calls it.
    pub(super) fn name(&self) -> &str {
        &self.told.name
    }

    /// All that the branch calls so, this one or an older version of it.
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name()).chain(self.asked.iter().flat_map(|a| &a.names).map(String::as_str))
    }
}

// ---------- conflicts on the branch ----------

/// A definition that a branch has several versions of.
pub(super) struct Held {
    name: String,
    before: Option<String>,
    /// All that the sides did, where they don't differ at any spot.
    together: Option<String>,
    sides: Vec<Side>,
    asked: Asked,
}

/// One of these versions.
struct Side {
    /// None: it is gone.
    code: Option<String>,
    hash: Option<String>,
    changes: Vec<String>,
    whose: Whose,
}

/// The definitions that a branch has several versions of, for each file those that it has, by what
/// the branch calls them there, and as the file would say them. Not those that no file can say:
/// which version of a library it is, a picture, or what stands above the fields of a type.
pub(super) async fn held(
    envs: &mut Environments,
    notes: &Notes,
    files: &[File<'_>],
    (branch, at, head): (&str, &At, &BranchPtr),
    came: &Came<'_>,
) -> Result<Vec<HashMap<String, Held>>> {
    let mut of: Vec<HashMap<String, Held>> = files.iter().map(|_| HashMap::new()).collect();
    let set = envs.cb.branch_set(head).await?.held;
    if set.is_empty() {
        return Ok(of);
    }
    let mut there: HashMap<String, usize> = HashMap::new();
    let mut imports = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        let Some(mut b) = beside(&mut *envs, notes, *file, branch, at.clone(), None) else { continue };
        b.name_impls().await?;
        for p in b.parts.iter().filter(|p| p.is_code()) {
            there.insert(p.name.clone(), i);
            imports.insert(p.name.clone(), b.imports.clone());
        }
    }
    let cb = &mut envs.cb;
    let ns = cb.get_ns(&at.ns).await?;
    let mut conflicts = cb.conflicts_within(head, &imports).await?;
    let attributes = impl_name("");
    let is_code = |text: &Option<String>| text.as_ref().is_some_and(|t| !t.starts_with("asset "));
    conflicts
        .retain(|c| !c.library && !c.name.starts_with(&attributes) && c.sides.iter().all(|s| is_code(&s.text)) && cb.attributes_of(&ns, &c.name).is_none());
    conflicts.retain(|c| came.changes.is_empty() || c.sides.iter().any(|s| came.brought(s)));
    let last: Vec<String> = conflicts.iter().flat_map(|c| &c.sides).filter_map(|s| s.changes.first().cloned()).collect();
    let last = cb.get_changes(&last).await?.into_iter().map(|c| (c.id, (c.author, c.intent, c.time))).collect();
    let candidates: HashMap<&str, Vec<&String>> = set.iter().map(|h| (&*h.name, h.candidates.iter().map(|c| &c.change).collect())).collect();
    for c in conflicts {
        // Under its older name only where no file has it by the new one.
        let Some((name, i)) = std::iter::once(&c.name).chain(&c.was).find_map(|n| Some((n.clone(), *there.get(n)?))) else { continue };
        of[i].insert(name, Held::of(c, &candidates, &last, branch, came));
    }
    Ok(of)
}

impl Held {
    /// What the branch calls it so far by another name than it has once that is decided.
    pub(super) fn older(&self) -> impl Iterator<Item = (String, String)> {
        self.asked.names.iter().filter(|n| **n != self.name).map(|n| (n.clone(), self.name.clone()))
    }

    fn of(c: Conflict, candidates: &HashMap<&str, Vec<&String>>, last: &HashMap<String, (String, String, String)>, branch: &str, came: &Came<'_>) -> Held {
        let names: Vec<String> = std::iter::once(&c.name).chain(&c.was).filter(|n| candidates.contains_key(n.as_str())).cloned().collect();
        let its = names.iter().flat_map(|n| candidates[n.as_str()].iter().copied());
        let of: IndexSet<String> = c.sides.iter().flat_map(|s| &s.changes).chain(its).cloned().collect();
        let (new, old): (Vec<_>, Vec<_>) = c.sides.into_iter().partition(|s| came.brought(s));
        // Of what stood there before, nobody knows any more which side is whose.
        let is_new = !came.changes.is_empty();
        let side = |s: shadow_codebase::Side, of: &str| {
            let of = if is_new { of.to_string() } else { String::new() };
            let whose = Whose { of, by: s.changes.first().and_then(|c| last.get(c).cloned()), gone: s.gone };
            Side { code: s.text.filter(|_| !s.gone), hash: s.hash, changes: s.changes, whose }
        };
        let sides = old.into_iter().map(|s| side(s, branch)).chain(new.into_iter().map(|s| side(s, came.from))).collect();
        Held { name: c.name, before: c.before, together: c.together.map(|t| t.text), sides, asked: Asked { names, of: of.into_iter().collect() } }
    }
}

impl Beside<'_> {
    /// What becomes of a part that the branch has several versions of. None: the file can't say it as
    /// its sides do.
    pub(super) async fn of_held(&mut self, i: usize, held: Held, look: &Look) -> Result<Option<Mark>> {
        let (key, name) = (self.parts[i].key(), self.parts[i].name.clone());
        let Some(mine) = self.mine(i, &held.name) else { return Ok(None) };
        let since = self.noted(&self.parts[i]).map(|(_, at)| at);
        let then = self.was(i, since.as_ref()).await?.map(|has| has.called(&name, &held.name));
        // Of what is beside the code, the merge took one already. Where a side deleted it, that is gone.
        let mut now = None;
        if held.sides.iter().all(|side| side.code.is_some()) {
            let today = self.side(&self.now.clone()).await?;
            for name in std::iter::once(&held.name).chain(&held.asked.names) {
                now = now.or(self.has(&today, name).await?);
            }
        }
        let public = public_of_both(then.as_ref(), &mine.has, now.as_ref());
        let docs = match &now {
            Some(now) => docs_of_both(then.as_ref().and_then(|t| t.docs.as_ref()), mine.has.docs.as_ref(), now.docs.as_ref()),
            None => Some(mine.has.docs.clone().or_else(|| then.as_ref()?.docs.clone()).unwrap_or_default()),
        };
        let mine = mine.shown(public);
        let codes: Vec<Option<String>> = held.sides.iter().map(|side| side.code.as_ref().map(|code| shown(code, public))).collect();
        let then = then.map(|then| shown(&then.code, public));
        let before = held.before.as_ref().map(|code| shown(code, public));
        let says = |a: &str, b: &str| fingerprint(a) == fingerprint(b);
        let same = |code: &str| codes.iter().position(|side| side.as_ref().is_some_and(|side| says(side, code)));
        // The side that the file had it from, and the one that has what it says.
        let from = then.as_ref().filter(|_| self.own(&self.parts[i]).is_none()).and_then(|then| same(then));
        let as_saved = self.is_as_saved(i);
        let mut its = from.filter(|_| as_saved).or_else(|| same(&mine.has.code));
        if since.is_none() {
            // Nobody knows where it is from, and it may be written another way.
            for (k, side) in held.sides.iter().enumerate() {
                if let Some(hash) = side.hash.as_ref().filter(|_| its.is_none())
                    && self.is_version(i, hash).await?
                {
                    its = Some(k);
                }
            }
        }
        let asked = self.saved.as_ref().and_then(|saved| saved.asked.get(&key));
        let given = |side: &Side| asked.is_some_and(|asked| side.changes.iter().all(|c| asked.of.contains(c)));
        // One that reads as it was before all of them says nothing of any, whatever is noted.
        let is_before = !as_saved && before.as_ref().is_some_and(|before| says(before, &mine.has.code));
        let is_here = |k: usize| its == Some(k) || (from == Some(k) && !is_before) || given(&held.sides[k]);
        let (here, others): (Vec<usize>, Vec<usize>) = (0..codes.len()).partition(|k| is_here(*k));
        let is_old = as_saved || is_before || then.as_ref().is_some_and(|then| says(then, &mine.has.code));
        let whose = |k: &usize| held.sides[*k].whose.clone();
        let has = |code: String| Has { code, docs: now.as_ref().and_then(|now| now.docs.clone()).or_else(|| mine.has.docs.clone()), public };
        let mark = |text: Option<(String, usize)>, sides: Vec<Whose>| {
            let (text, spots) = text.map_or((None, 0), |(text, spots)| (Some(text), spots));
            let told = Marked { name: held.name.clone(), held: held.asked.names.clone(), line: 0, spots, joined: text.is_some() && spots == 0, sides };
            Mark { key: key.clone(), text, told, asked: Some(held.asked.clone()) }
        };
        let all = here.iter().chain(&others).map(whose).collect();
        if let Some(code) = held.together.as_ref().filter(|_| docs.is_some() && (its.is_some() || is_old && here.is_empty())) {
            let ways = vec![Way { has: Some(has(shown(code, public))), whose: Whose::file(&self.file) }];
            let text = Versions { mine: &mine, own: false, before: None, docs, ways }.text(look);
            return Ok(text.map(|text| mark(Some(text), all)));
        }
        // An old version of it is nobody's.
        let own = !is_old || !here.is_empty();
        let first = own.then(|| Way { has: Some(mine.has.clone()), whose: its.as_ref().map_or_else(|| Whose::file(&self.file), whose) });
        let ways: Vec<Way> = first.into_iter().chain(others.iter().map(|k| Way { has: codes[*k].clone().map(has), whose: whose(k) })).collect();
        if ways.len() < 2 {
            return Ok(Some(mark(None, all)));
        }
        let sides = ways.iter().map(|way| way.whose.clone()).collect();
        let text = Versions { mine: &mine, own, before, docs, ways }.text(look);
        Ok(text.map(|text| mark(Some(text), sides)))
    }

    /// What becomes of a part that the file changed since a version of the branch, and so did the
    /// branch. `whose`: what is known of who did that there. None: the file can't say it as both do.
    pub(super) async fn of_both(
        &mut self,
        i: usize,
        change: &Change,
        (since, whose): (Option<&At>, &HashMap<String, Whose>),
        look: &Look,
    ) -> Result<Option<Mark>> {
        let p = &self.parts[i];
        if !p.is_code() || p.asset.is_some() || matches!(change.became, Became::Behind(_) | Became::New) {
            return Ok(None);
        }
        let key = p.key();
        let name = if let Became::Renamed(to) = &change.became { to.clone() } else { p.name.clone() };
        let Some(Three { was, theirs, .. }) = self.three(i, change, since).await? else { return Ok(None) };
        let Some(mine) = self.mine(i, &name) else { return Ok(None) };
        let public = public_of_both(was.as_ref(), &mine.has, theirs.as_ref());
        let docs = theirs.as_ref().and_then(|now| docs_of_both(was.as_ref().and_then(|was| was.docs.as_ref()), mine.has.docs.as_ref(), now.docs.as_ref()));
        let mine = mine.shown(public);
        let on_branch = Whose { of: self.branch.into(), by: change.by.clone(), gone: false };
        let branch = Whose { gone: theirs.is_none(), ..whose.get(&name).or_else(|| whose.get(&change.name)).cloned().unwrap_or(on_branch) };
        let theirs = theirs.map(|has| Has { code: shown(&has.code, public), public, ..has });
        let ways = vec![Way { has: Some(mine.has.clone()), whose: Whose::file(&self.file) }, Way { has: theirs, whose: branch }];
        let sides = ways.iter().map(|way| way.whose.clone()).collect();
        let before = was.map(|was| shown(&was.code, public));
        let text = Versions { mine: &mine, own: true, before, docs, ways }.text(look);
        Ok(text.map(|(text, spots)| {
            let told = Marked { name, held: vec![], line: 0, spots, joined: spots == 0, sides };
            Mark { key, text: Some(text), asked: None, told }
        }))
    }

    /// Whether the code of a part is this version of it, however it is written.
    async fn is_version(&mut self, i: usize, hash: &str) -> Result<bool> {
        let mut ns = self.side(&self.now.clone()).await?.ns.clone();
        ns.insert(self.parts[i].name.clone(), hash.into());
        self.envs.cb.preload([hash]).await?;
        Ok(!self.same_code(&ns, &[i], &mut 0).await.is_empty())
    }

    /// What the file has for a part, with this name.
    fn mine(&self, i: usize, to: &str) -> Option<Mine> {
        let p = &self.parts[i];
        let lines = |text: &str| renamed(&text.replace("\r\n", "\n"), &p.name, to);
        let has = Has::of(self.file.text, p)?;
        let has = Has { code: lines(&has.code), ..has };
        // The code may begin further in than its docs.
        let above = self.file.text[p.place.start..p.start].trim_end_matches([' ', '\t']).replace("\r\n", "\n");
        Some(Mine { has, above, code: lines(&self.file.text[p.start..p.place.end]) })
    }
}

// ---------- the text ----------

/// What a file has for a definition so far.
struct Mine {
    has: Has,
    /// Its lines above the code: docs, and comments between them.
    above: String,
    /// The code as it stands there, with the docs of its members.
    code: String,
}

impl Mine {
    fn text(&self) -> String {
        self.above.clone() + &self.code
    }

    fn shown(self, public: bool) -> Mine {
        let has = Has { code: shown(&self.has.code, public), public, ..self.has };
        Mine { has, code: shown(&self.code, public), ..self }
    }
}

/// One of the versions that a file gets of a definition.
struct Way {
    /// None: it is gone there.
    has: Option<Has>,
    whose: Whose,
}

/// A definition with all that somebody has to decide on.
struct Versions<'a> {
    mine: &'a Mine,
    /// Whether the first of the ways is what the file has.
    own: bool,
    /// Its code before anybody changed it, where that is known.
    before: Option<String>,
    /// The docs that it gets. None: that is to be decided too, and every way has its own.
    docs: Option<Docs>,
    ways: Vec<Way>,
}

impl Versions<'_> {
    /// The text, and at how many spots somebody has to decide. None: these aren't all the source of
    /// one definition.
    fn text(&self, look: &Look) -> Option<(String, usize)> {
        let whose: Vec<String> = self.ways.iter().map(|way| way.whose.label(look)).collect();
        let text = |parts: Vec<Spot>| Some((marked(&parts, &whose)?, parts.iter().filter(|part| matches!(part, Spot::Either { .. })).count()));
        if let Some(done) = self.in_spots().and_then(text) {
            return Some(done);
        }
        let ways = self.texts()?;
        let docs = self.docs.clone().unwrap_or_default();
        let before = self.before.as_ref().map(|code| with_docs(code, &docs.0, &docs.1));
        // Where such a line would be part of a text, each stands there from its first line on.
        text(whole(before.as_deref(), &ways)).or_else(|| text(vec![Spot::Either { was: String::new(), ways }]))
    }

    /// Each spot where they differ by itself, and all else as it stands in the file.
    fn in_spots(&self) -> Option<Vec<Spot>> {
        let docs = self.docs.as_ref()?;
        let codes: Vec<String> = self.ways.iter().map(|way| Some(without(&way.has.as_ref()?.code))).collect::<Option<_>>()?;
        let before = self.before.as_deref();
        let turned = |part| match part {
            Spot::Either { was, ways } => Spot::Either { was, ways: ways.into_iter().rev().collect() },
            same => same,
        };
        // Lines that both have are as the last one has them.
        let parts = match (before, &codes[..]) {
            (Some(before), [first, other]) => either(before, other, first).map(|parts| parts.into_iter().map(turned).collect()),
            _ => None,
        };
        let parts: Vec<Spot> = parts.unwrap_or_else(|| whole(before, &codes));
        let taken = |parts: &[Spot], way: usize| parts.iter().map(|part| part.taken(way)).collect::<String>();
        let codes: Vec<String> = (0..codes.len()).map(|way| taken(&parts, way)).collect();
        let mut parts = kept_in(&self.mine.code, documented(parts, &docs.1, codes.len())?, 0);
        let above = self.above(docs);
        if !above.is_empty() {
            parts.insert(0, Spot::Same(above));
        }
        let reads = |way: usize| reads_as(&taken(&parts, way), &codes[way], docs);
        (0..codes.len()).all(reads).then_some(parts)
    }

    /// The lines above the code: the file's own, if that says it already.
    fn above(&self, docs: &Docs) -> String {
        let top = self.mine.has.docs.as_ref().map_or("", |docs| &docs.0);
        if top == docs.0 {
            return self.mine.above.clone();
        }
        let doc = if docs.0.is_empty() { String::new() } else { comment_lines(&docs.0, "") + "\n" };
        let is_comment = |line: &&str| !line.trim_start().starts_with("///") || line.trim_start().starts_with("////");
        self.mine.above.split_inclusive('\n').filter(is_comment).fold(doc, |above, line| above + line)
    }

    /// Every one of them whole, with its docs. One that is gone has none.
    fn texts(&self) -> Option<Vec<String>> {
        let mine = &self.mine.has;
        let mut names = HashSet::new();
        let mut texts = vec![];
        for (i, way) in self.ways.iter().enumerate() {
            let Some(has) = &way.has else {
                texts.push(String::new());
                continue;
            };
            let docs = self.docs.as_ref().or(has.docs.as_ref()).cloned().unwrap_or_default();
            let with = |code: &str| {
                let text = with_docs(code, &docs.0, &docs.1);
                reads_as(&text, &has.code, &docs).then(|| kept(&self.mine.text(), &text))
            };
            // As the file lays it out, where that has the same code.
            let as_here = || with(&without(&mine.code)).filter(|_| fingerprint(&has.code) == fingerprint(&mine.code));
            let text = match i == 0 && self.own {
                true if mine.docs.clone().unwrap_or_default() == docs => self.mine.text(),
                true => as_here().unwrap_or_else(|| self.mine.text()),
                false => as_here().or_else(|| with(&has.code))?,
            };
            names.extend(parts_of(&alone(&text))?.0.iter().map(Part::key));
            texts.push(text + "\n");
        }
        (names.len() == 1).then_some(texts)
    }
}

/// Whether others may use what two sides changed. Where it isn't known what it was, the one that
/// says so counts.
fn public_of_both(was: Option<&Has>, mine: &Has, theirs: Option<&Has>) -> bool {
    match (was, theirs) {
        (_, None) => mine.public,
        (Some(was), Some(theirs)) => {
            if was.public == mine.public {
                theirs.public
            } else {
                mine.public
            }
        }
        (None, Some(theirs)) => mine.public || theirs.public,
    }
}

/// The code of a definition that says whether it is `public`.
fn shown(code: &str, public: bool) -> String {
    let Ok(toks) = lex(code) else { return code.into() };
    let starts: Vec<usize> = std::iter::once(0).chain(code.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let at = |i: usize| byte_of(code, &starts, toks[i].pos);
    // What the rows of a table keep stands above that.
    let mut depth = 0;
    let below = toks.iter().position(|t| {
        depth += u32::from(t.is_sym("#[") || t.is_sym("["));
        let is_below = depth == 0;
        depth -= u32::from(t.is_sym("]") && depth > 0);
        is_below
    });
    let first = below.filter(|i| toks[*i].is_ident("pub") || toks[*i].is_ident("table")).unwrap_or(0);
    match toks[first].is_ident("pub") {
        true if !public => code[..at(first)].to_string() + &code[at(first + 1)..],
        false if public => code[..at(first)].to_string() + "pub " + &code[at(first)..],
        _ => code.into(),
    }
}

/// A text as a file of its own.
fn alone(text: &str) -> File<'_> {
    File { path: "", label: "", text, assets: &[], guide: None }
}

/// Whether a text is one definition with this code and these docs. Those of a member that the code
/// doesn't have are nowhere.
fn reads_as(text: &str, code: &str, docs: &Docs) -> bool {
    let Some((parts, _)) = parts_of(&alone(text)) else { return false };
    let [p] = &parts[..] else { return false };
    let words: HashSet<String> = lex(code).unwrap_or_default().into_iter().map(|tok| tok.v).collect();
    let (top, members) = p.docs.clone().unwrap_or_default();
    let all = docs.1.iter().all(|(name, doc)| members.get(name).map_or(!words.contains(name), |there| there == doc));
    p.code == fingerprint(code) && top == docs.0 && all && members.keys().all(|name| docs.1.contains_key(name))
}

/// The parts of a definition, which has so many `ways`, with the docs of its members above each.
/// None where that isn't seen from how it is laid out.
fn documented(parts: Vec<Spot>, members: &IndexMap<String, String>, ways: usize) -> Option<Vec<Spot>> {
    if members.is_empty() {
        return Some(parts);
    }
    let mut out = parts.clone();
    for way in 0..ways {
        let code: String = parts.iter().map(|part| part.taken(way)).collect();
        let with = with_docs(&code, "", members);
        let mut with = with.lines().peekable();
        let mut lines = vec![];
        for line in code.lines() {
            let mut text = String::new();
            while let Some(doc) = with.next_if(|with| *with != line && with.trim_start().starts_with("///")) {
                text += &format!("{doc}\n");
            }
            lines.push(with.next_if(|with| *with == line).map(|line| format!("{text}{line}\n"))?);
        }
        let mut lines = lines.into_iter();
        for (part, done) in parts.iter().zip(&mut out) {
            let text: String = lines.by_ref().take(part.taken(way).lines().count()).collect();
            match done {
                Spot::Same(lines) if way == 0 => *lines = text,
                Spot::Same(_) => {}
                Spot::Either { ways, .. } => ways[way] = text,
            }
        }
    }
    // What all of them begin with now, as the docs of a field that two sides changed, is no part of
    // the spot.
    let trimmed = |part| match part {
        Spot::Either { was, ways } => {
            let again = |part| if let Spot::Either { ways, .. } = part { Spot::Either { was: was.clone(), ways } } else { part };
            whole(None, &ways).into_iter().map(again).collect()
        }
        same => vec![same],
    };
    Some(out.into_iter().flat_map(trimmed).collect())
}

/// The text of a file whose definitions use these by their names of now. Not what is to be decided on
/// itself.
pub(super) fn with_new_names(text: String, parts: &[Part], marks: &[Mark], new: &[(String, String)]) -> String {
    let mut at: Vec<&Part> = parts.iter().filter(|p| p.is_code() && !marks.iter().any(|mark| mark.key == p.key())).collect();
    at.retain(|p| new.iter().any(|(was, _)| p.uses(was)));
    at.sort_by_key(|p| p.place.start);
    let (mut out, mut from) = (String::new(), 0);
    for p in at {
        let code = p.start..p.place.end;
        out += &text[from..code.start];
        out += &new.iter().fold(text[code.clone()].to_string(), |code, (was, now)| following(&code, was, now));
        from = code.end;
    }
    out + &text[from..]
}

/// The text of a file with these of its definitions as their sides have them.
pub(super) fn put(text: String, parts: &[Part], marks: Vec<Mark>) -> (String, Vec<Marked>) {
    let nl = newline(&text);
    let mut marks: HashMap<String, Mark> = marks.into_iter().map(|mark| (mark.key.clone(), mark)).collect();
    let mut at: Vec<&Part> = parts.iter().collect();
    at.sort_by_key(|p| p.place.start);
    let (mut out, mut from, mut told) = (String::new(), 0, vec![]);
    for p in at {
        let Some(Mark { text: new, told: mark, .. }) = marks.remove(&p.key()) else { continue };
        let Some(new) = new else {
            out += &text[from..p.start];
            from = p.start;
            told.push(Marked { line: out.matches('\n').count() as u32 + 1, ..mark });
            continue;
        };
        // Such a line has nothing before it.
        out += text[from..p.place.start].trim_end_matches([' ', '\t']);
        if !out.is_empty() && !out.ends_with('\n') {
            out += nl;
        }
        let before = out.matches('\n').count() as u32;
        let first = new.lines().position(|line| sign_of(line) == Some('<')).or_else(|| new.lines().position(|line| !line.trim_start().starts_with("//")));
        told.push(Marked { line: before + first.unwrap_or(0) as u32 + 1, ..mark });
        out += new.trim_end_matches('\n').replace('\n', nl).as_str();
        from = p.place.end;
        // Nor anything behind it.
        if new.lines().last().is_some_and(|line| sign_of(line).is_some()) {
            from = text.len() - text[from..].trim_start_matches([' ', '\t']).len();
            if !text[from..].starts_with(['\r', '\n']) {
                out += nl;
            }
        }
    }
    (out + &text[from..], told)
}
