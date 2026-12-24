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
use shadow_lang::lexer::{fingerprint, lex_with_docs};

/// A definition that is saved with both changes. It stands beside its file in the edit.
pub(super) struct Joined {
    pub(super) edit: Edit,
    /// What changed on the branch, and the version that the file has its own from.
    pub(super) since: (Change, At),
    /// What the file says for it.
    pub(super) own: String,
}

/// What one side has for a definition.
struct Has {
    code: String,
    /// None: it says nothing of them.
    docs: Option<Docs>,
    public: bool,
}

impl Has {
    /// What a file has for a part, without the lines that its docs are.
    fn of(text: &str, p: &Part) -> Option<Has> {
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
}

impl Beside<'_> {
    /// A part with what both changed in it since a version of the branch, as a source of its own.
    /// None: somebody has to decide, or it isn't known what it was.
    pub(super) async fn joined(&mut self, i: usize, change: &Change, since: &At) -> Result<Option<String>> {
        let p = &self.parts[i];
        if change.became != Became::Changed || !p.is_code() || p.asset.is_some() {
            return Ok(None);
        }
        let name = p.name.clone();
        let today = self.side(&self.now.clone()).await?;
        let Some(theirs) = self.has(&today, &name).await? else { return Ok(None) };
        // What the file has of this may never have been a version of the branch.
        let was = match self.own(&self.parts[i]) {
            Some(own) => {
                let own = File { text: own, ..self.file };
                parts_of(&own).and_then(|(parts, _)| Has::of(own.text, parts.first()?))
            }
            None => {
                let side = match self.side(since).await {
                    Ok(side) => side,
                    Err(e) if e.code == "missing" => return Ok(None),
                    Err(e) => return Err(e),
                };
                if side.ns.get(&name) != change.from.as_ref() {
                    return Ok(None);
                }
                self.has(&side, &name).await?
            }
        };
        let p = &self.parts[i];
        let Some((was, mine)) = was.zip(Has::of(self.file.text, p)) else { return Ok(None) };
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
    async fn has(&mut self, side: &super::Side, name: &str) -> Result<Option<Has>> {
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
    let now = theirs.docs.clone().unwrap_or_default();
    let docs = match &mine.docs {
        None => now,
        Some(mine) => {
            let was = was.docs.as_ref();
            let of = |docs: &IndexMap<String, String>, name: &String| docs.get(name).cloned().unwrap_or_default();
            let names: IndexSet<&String> = now.1.keys().chain(mine.1.keys()).collect();
            let member = |n: &&String| Some(((*n).clone(), one_of(was.map(|w| of(&w.1, n)), of(&mine.1, n), of(&now.1, n))?));
            let members = names.iter().map(member).collect::<Option<IndexMap<_, _>>>()?;
            (one_of(was.map(|w| w.0.clone()), mine.0.clone(), now.0.clone())?, members.into_iter().filter(|(_, doc)| !doc.is_empty()).collect())
        }
    };
    let text = shadow_docs::with_docs(&code, &docs.0, &docs.1);
    // The docs of a field are found by how code is laid out.
    let (parts, _) = parts_of(&File { path: "", label: "", text: &text, assets: &[], guide: None })?;
    let [p] = &parts[..] else { return None };
    (p.code == fingerprint(&code) && p.docs.clone().unwrap_or_default() == docs).then_some(text)
}

/// What only one side changed, or both alike.
fn one_of(was: Option<String>, mine: String, theirs: String) -> Option<String> {
    if mine == theirs || was.as_ref() == Some(&mine) { Some(theirs) } else { (was? == theirs).then_some(mine) }
}
