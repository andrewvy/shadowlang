//! What a file and its branch both changed in one definition, in one definition.

use super::change::{Became, Change};
use super::compare::Beside;
use super::made::Edit;
use super::notes::At;
use super::parts::{Docs, Part, blank, byte_of, parts_of};
use super::{File, Verdict};
use crate::nav::Result;
use indexmap::{IndexMap, IndexSet};
use shadow_codebase::with_visibility;
use shadow_lang::both::both;
use shadow_lang::lexer::{fingerprint, lex, lex_with_docs};
use std::ops::Range;

/// A definition that is saved with both changes. It stands beside its file in the edit.
pub(super) struct Joined {
    pub(super) edit: Edit,
    /// What changed on the branch, and the version that the file has its own from.
    pub(super) since: (Change, At),
    /// What the file says for it.
    pub(super) own: String,
}

/// What one side has for a definition.
#[derive(Clone, Default)]
pub(super) struct Has {
    pub(super) code: String,
    /// None: it says nothing of them.
    pub(super) docs: Option<Docs>,
    pub(super) public: bool,
}

impl Has {
    /// What a file has for a part, without the lines that its docs are.
    pub(super) fn of(text: &str, p: &Part) -> Option<Has> {
        let mut code = String::new();
        let mut from = p.start;
        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
        for doc in lex_with_docs(text).ok()?.docs {
            let at = byte_of(text, &starts, doc.pos);
            if p.start <= at && at < p.place.end {
                code.push_str(text[from..at].trim_end_matches([' ', '\t']));
                from = text[at..].find('\n').map_or(text.len(), |i| at + i + 1);
            }
        }
        code.push_str(text.get(from..p.place.end)?);
        Some(Has { code, docs: p.docs.clone(), public: p.public })
    }

    /// The same with another name.
    pub(super) fn called(self, from: &str, to: &str) -> Has {
        Has { code: renamed(&self.code, from, to), ..self }
    }
}

/// A definition that a file and its branch both changed.
pub(super) struct Three {
    /// What it was before. None: nobody knows, or there was none.
    pub(super) was: Option<Has>,
    pub(super) mine: Has,
    /// None: it is gone.
    pub(super) theirs: Option<Has>,
}

impl Beside<'_> {
    /// What a part that both changed since a version of the branch is here and there, by the name that
    /// the branch has for it now.
    pub(super) async fn three(&mut self, i: usize, change: &Change, since: Option<&At>) -> Result<Option<Three>> {
        let name = self.parts[i].name.clone();
        let to = if let Became::Renamed(to) = &change.became { to.clone() } else { name.clone() };
        let today = self.side(&self.now.clone()).await?;
        let theirs = self.has(&today, &to).await?;
        let mut was = self.was(i, since).await?;
        if let Some(at) = since.filter(|_| was.is_some() && self.own(&self.parts[i]).is_none())
            && self.side(at).await?.ns.get(&name) != change.from.as_ref()
        {
            // It is from another one, which had that name then.
            was = None;
        }
        let mine = Has::of(self.file.text, &self.parts[i]);
        Ok(mine.map(|mine| Three { was: was.map(|was| was.called(&name, &to)), mine: mine.called(&name, &to), theirs }))
    }

    /// What a part was when the file went along with the branch: as the file said it, where that was
    /// never a version of the branch, or as the branch had it `since`.
    pub(super) async fn was(&mut self, i: usize, since: Option<&At>) -> Result<Option<Has>> {
        if let Some(own) = self.own(&self.parts[i]) {
            let own = File { text: own, ..self.file };
            return Ok(parts_of(&own).and_then(|(parts, _)| Has::of(own.text, parts.first()?)));
        }
        let Some(since) = since else { return Ok(None) };
        let name = self.parts[i].name.clone();
        match self.side(since).await {
            Ok(side) => self.has(&side, &name).await,
            Err(e) if e.code == "missing" => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A part with what both changed in it since a version of the branch, as a source of its own.
    /// None: somebody has to decide, or it isn't known what it was.
    pub(super) async fn joined(&mut self, i: usize, change: &Change, since: &At) -> Result<Option<String>> {
        let p = &self.parts[i];
        if change.became != Became::Changed || !p.is_code() || p.asset.is_some() {
            return Ok(None);
        }
        let Some(Three { was: Some(was), mine, theirs: Some(theirs) }) = self.three(i, change, Some(since)).await? else { return Ok(None) };
        // Whoever only names a version of the code doesn't say which docs they have seen.
        if self.base.is_some() && (mine.public != theirs.public || mine.docs.as_ref().is_some_and(|d| Some(d) != theirs.docs.as_ref())) {
            return Ok(None);
        }
        Ok(together(&was, &mine, &theirs).map(|text| {
            let places: Vec<_> = self.parts.iter().map(|p| p.place.clone()).collect();
            let imports: Vec<String> = blank(self.file.text, &places).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
            imports.into_iter().chain([text]).collect::<Vec<_>>().join("\n") + "\n"
        }))
    }

    /// What a version of the branch has for a name.
    pub(super) async fn has(&mut self, side: &super::Side, name: &str) -> Result<Option<Has>> {
        let Some(hash) = side.ns.get(name) else { return Ok(None) };
        let cb = &mut self.envs.cb;
        cb.preload([hash]).await?;
        let Some(code) = cb.written(&cb.naming(&side.ns), name, hash, &self.imports) else { return Ok(None) };
        let public = side.map.public.contains(name);
        let docs = cb.doc_source(&side.ns, &side.map, name).await?.unwrap_or_default();
        Ok(Some(Has { code: with_visibility(code, public), docs: Some(docs), public }))
    }

    /// What is saved for a part that both changed, if both changes go together.
    pub(super) async fn join(&mut self, i: usize, whose: &Verdict) -> Result<Option<Joined>> {
        let Verdict::Both(change, Some(since)) = whose else { return Ok(None) };
        let Some(text) = self.joined(i, change, since).await? else { return Ok(None) };
        let p = &self.parts[i];
        // Its reader has no such file: what an edit says of places in it is left out.
        let edit = Edit { names: vec![p.name.clone()], partial: true, ..Edit::of(&File { label: "", text: &text, assets: &[], ..self.file }) };
        Ok(Some(Joined { edit, since: (change.clone(), since.clone()), own: self.file.text[p.place.clone()].to_string() }))
    }
}

/// The definition with what two sides changed, its docs and all.
fn together(was: &Has, mine: &Has, theirs: &Has) -> Option<String> {
    let code = both(&was.code, &mine.code, &theirs.code)?;
    let docs = docs_of_both(was.docs.as_ref(), mine.docs.as_ref(), theirs.docs.as_ref())?;
    let text = shadow_docs::with_docs(&code, &docs.0, &docs.1);
    // The docs of a field are found by how code is laid out.
    let (parts, _) = parts_of(&File { path: "", label: "", text: &text, assets: &[], guide: None })?;
    let [p] = &parts[..] else { return None };
    (p.code == fingerprint(&code) && p.docs.clone().unwrap_or_default() == docs).then_some(text)
}

/// The docs with what two sides changed in them. None: both changed the same.
pub(super) fn docs_of_both(was: Option<&Docs>, mine: Option<&Docs>, theirs: Option<&Docs>) -> Option<Docs> {
    let now = theirs.cloned().unwrap_or_default();
    let Some(mine) = mine else { return Some(now) };
    let of = |docs: &IndexMap<String, String>, name: &String| docs.get(name).cloned().unwrap_or_default();
    let names: IndexSet<&String> = now.1.keys().chain(mine.1.keys()).collect();
    let member = |n: &&String| Some(((*n).clone(), one_of(was.map(|w| of(&w.1, n)), of(&mine.1, n), of(&now.1, n))?));
    let members = names.iter().map(member).collect::<Option<IndexMap<_, _>>>()?;
    Some((one_of(was.map(|w| w.0.clone()), mine.0.clone(), now.0.clone())?, members.into_iter().filter(|(_, doc)| !doc.is_empty()).collect()))
}

/// The code of a definition with another name, also where it calls itself.
pub(super) fn renamed(code: &str, from: &str, to: &str) -> String {
    // Anything small may have that name in there, such as a parameter.
    let is_it = |i: usize, use_: &Use| i == 0 || *use_ != Use::Other;
    said(code, from).filter(|_| from != to).map_or_else(|| code.into(), |said| said.with(to, is_it))
}

/// The code of a definition that uses another one by its name of now. As it is, where something of
/// its own may be called so.
pub(super) fn following(code: &str, from: &str, to: &str) -> String {
    let own = |said: &Said| said.at.iter().any(|(_, use_)| *use_ == Use::Other);
    said(code, from).filter(|said| !own(said)).map_or_else(|| code.into(), |said| said.with(to, |_, _| true))
}

/// What a name in a code stands for, as far as that is seen from what is around it.
#[derive(PartialEq)]
enum Use {
    Type,
    Call,
    /// Also a parameter, a field or an operation.
    Other,
}

/// Where a code has a name.
struct Said<'a> {
    code: &'a str,
    at: Vec<(Range<usize>, Use)>,
}

impl Said<'_> {
    /// The code with another name at these of the places.
    fn with(&self, to: &str, is_it: impl Fn(usize, &Use) -> bool) -> String {
        let (mut out, mut done) = (String::new(), 0);
        for (_, (place, _)) in self.at.iter().enumerate().filter(|(i, (_, use_))| is_it(*i, use_)) {
            out += &self.code[done..place.start];
            out += to;
            done = place.end;
        }
        out + &self.code[done..]
    }
}

fn said<'a>(code: &'a str, name: &str) -> Option<Said<'a>> {
    let (toks, name) = (lex(code).ok()?, lex(name).ok()?);
    // The last one is the end.
    let name = &name[..name.len() - 1];
    let starts: Vec<usize> = std::iter::once(0).chain(code.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let is = |i: Option<usize>, sign: &str| i.and_then(|i| toks.get(i)).is_some_and(|t| t.is_sym(sign));
    let is_type = name.last().is_some_and(|t| t.v.starts_with(char::is_uppercase));
    let mut at = vec![];
    for i in 0..toks.len().saturating_sub(name.len()) {
        let (before, next) = (i.checked_sub(1), i + name.len());
        if !toks[i..].iter().zip(name).all(|(a, b)| (a.t, &a.v) == (b.t, &b.v)) || is(before, ".") || is(Some(next), ".") {
            continue;
        }
        let mut depth = 0;
        let close = toks[next..].iter().position(|t| {
            depth += i32::from(t.is_sym("(")) - i32::from(t.is_sym(")"));
            depth <= 0
        });
        // `fn next(): Int` and `next() => …` are of an effect.
        let is_operation = before.is_some_and(|i| toks[i].is_ident("fn")) || is(close.map(|n| next + n + 1), "=>");
        let use_ = match is(Some(next), "(") {
            _ if is_type => Use::Type,
            true if !is_operation => Use::Call,
            _ => Use::Other,
        };
        at.push((byte_of(code, &starts, toks[i].pos)..byte_of(code, &starts, toks[next - 1].end), use_));
    }
    Some(Said { code, at })
}

/// What only one side changed, or both alike.
fn one_of(was: Option<String>, mine: String, theirs: String) -> Option<String> {
    if mine == theirs || was.as_ref() == Some(&mine) { Some(theirs) } else { (was? == theirs).then_some(mine) }
}
