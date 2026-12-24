//! A file beside a branch: who has the newer version of each definition.

use super::File;
use super::change::{Became, Change};
use super::notes::{At, Notes, Saved};
use super::parts::{Part, Said, blank, parts_of};
use crate::nav::Result;
use futures::future::try_join;
use indexmap::IndexMap;
use shadow_codebase::docs::README;
use shadow_codebase::rehash::moved_to;
use shadow_codebase::{BranchPtr, Codebase, DocMap, EditRequest, NameHistory, NameVersion, Naming, NsMap, PatchOp, with_visibility};
use shadow_core::hash::common_version;
use shadow_deploy::env::Environments;
use shadow_lang::lexer::fingerprint;
use shadow_lang::surface::{DocTarget, Import};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Versions of a name that are asked for.
const VERSIONS: usize = 40;
/// New names of a definition, one after the other, that are followed.
const NAMES: usize = 8;
/// Definitions that are compared by compiling them alone, one after the other, at most.
const ALONE: usize = 40;
/// Other branches, at most, that a file is compared with as it was saved there.
const ELSEWHERE: usize = 3;
/// Definitions, at most, that tell how new a file is which was never saved here.
const TELLING: usize = 24;

/// A version of a branch, with what a file has of it loaded.
pub(super) struct Side {
    pub(super) ns: NsMap,
    pub(super) map: DocMap,
}

impl Side {
    pub(super) fn doc_of(&self, what: &DocTarget) -> Option<&String> {
        match what {
            DocTarget::Page { name } => self.map.pages.get(name),
            DocTarget::Guide { name } if name == README => self.map.readme.as_ref(),
            DocTarget::Guide { name } => self.map.guides.get(name),
            DocTarget::Def { .. } | DocTarget::Member { .. } => None,
        }
    }

    fn hash_of(&self, p: &Part) -> Option<&String> {
        if p.is_code() { self.ns.get(&p.name) } else { self.doc_of(&p.what) }
    }

    /// What it has for a part of a file, None if that isn't there.
    async fn says(&self, cb: &mut Codebase, naming: &Naming<'_>, p: &Part, imports: &[Import]) -> Result<Option<Said>> {
        let Some(hash) = self.hash_of(p) else { return Ok(None) };
        if !p.is_code() {
            let text = cb.page_source(&self.ns, &p.name, hash).await?;
            return Ok(Some(Said { code: String::new(), docs: (text, IndexMap::new()) }));
        }
        let code = code_at(cb, naming, &p.name, hash, imports, self.map.public.contains(&p.name));
        Ok(Some(Said { code, docs: cb.doc_source(&self.ns, &self.map, &p.name).await?.unwrap_or_default() }))
    }

    /// Whether another version has the same for a part, as far as that is seen without reading
    /// it: what the code uses may be called something else there.
    fn has_the_same(&self, other: &Side, p: &Part) -> bool {
        let beside = shadow_lang::attributes::impl_name(&p.name);
        let doc = |s: &Side| s.map.names.get(&p.name).map(|e| e.doc.clone());
        self.hash_of(p) == other.hash_of(p)
            && (!p.is_code()
                || self.ns.get(&beside) == other.ns.get(&beside)
                    && self.ns.written().get(&p.name) == other.ns.written().get(&p.name)
                    && doc(self) == doc(other)
                    && self.map.public.contains(&p.name) == other.map.public.contains(&p.name))
    }

    /// Whether code that uses the same things reads the same in another version: none of them is
    /// called something else there, also where another one has its name by now.
    fn reads_as(&self, other: &Side) -> bool {
        if !self.ns.keys().all(|n| other.ns.contains_key(n)) {
            return false;
        }
        let changed: HashSet<&String> = self.ns.iter().filter(|(n, h)| other.ns.get(*n) != Some(*h)).map(|(_, h)| h).collect();
        changed.is_empty() || !other.ns.values().any(|h| changed.contains(h))
    }
}

/// The names that went away since a version, each with the one that its code has got instead. A merge
/// only says of a renamed definition that it is gone, and that there is another.
pub(super) fn renames(was: &NsMap, now: &NsMap, left: &[String]) -> HashMap<String, String> {
    let mut new: HashMap<&String, Vec<&String>> = HashMap::new();
    for (name, hash) in now.iter().filter(|(name, _)| !was.contains_key(*name)) {
        new.entry(hash).or_default().push(name);
    }
    let gone = was.iter().filter(|(name, _)| !now.contains_key(*name) && !left.contains(name));
    let mut to = |hash: &String| new.get_mut(hash).filter(|names| !names.is_empty()).map(|names| names.remove(0).clone());
    gone.filter_map(|(name, hash)| Some((name.clone(), to(hash)?))).collect()
}

fn code_at(cb: &Codebase, naming: &Naming<'_>, name: &str, hash: &str, imports: &[Import], public: bool) -> String {
    fingerprint(&with_visibility(cb.written(naming, name, hash, imports).unwrap_or_default(), public))
}

/// Whose version of a part of a file counts.
pub(super) enum Verdict {
    /// The file's, if it says anything else than the branch.
    Ours,
    /// The branch's is newer. The file has its own from this version.
    Theirs(Change, At),
    /// The file has what the branch had at this version, and was never saved here. So it may be
    /// an old copy, or go back to that on purpose.
    Older(Change, At),
    /// Both changed it since this version, where one is known.
    Both(Change, Option<At>),
}

/// A part of a file for which the branch has something that the file doesn't say.
struct Open {
    part: usize,
    base: Option<Base>,
    /// Only the docs differ.
    same_code: bool,
}

/// The version that a file has a part from.
#[derive(Clone)]
struct Base {
    at: At,
    /// What it was called then, and its hash. None if it is not from the branch.
    name: String,
    hash: Option<String>,
    /// The file says something else than it did then.
    edited: bool,
    /// Docs, a page or a `pub` changed on the branch, which no history tells.
    beside_code: bool,
    /// And nothing else.
    docs_only: bool,
    /// The file said something of its own beside that version, which the branch got too.
    own: bool,
}

/// A file beside a branch.
pub(super) struct Beside<'a> {
    pub(super) envs: &'a mut Environments,
    pub(super) notes: &'a Notes,
    pub(super) file: File<'a>,
    pub(super) branch: &'a str,
    pub(super) now: At,
    pub(super) parts: Vec<Part>,
    pub(super) imports: Vec<Import>,
    /// The version that the file was changed from, where its author says it. Then no note counts.
    pub(super) base: Option<At>,
    /// The file as it was saved to this branch.
    pub(super) saved: Option<Saved>,
    /// The file as it was saved to other branches, the last one first.
    pub(super) elsewhere: Vec<Saved>,
    /// Other files as they were saved to this branch, the last one first.
    pub(super) others: Vec<Saved>,
    pub(super) sides: HashMap<At, Arc<Side>>,
    /// The parts that nobody changed, and that the branch left on older versions of what they use
    /// (a file can't say so: in it, that means the ones of now). Each with a version from before
    /// that. Known once there are verdicts.
    pub(super) stayed: Vec<(usize, At)>,
    /// The parts that the branch has two versions of, and uses another one than the file has. Each
    /// with the version that the file has it from. Known once there are verdicts.
    pub(super) undecided: Vec<(usize, At)>,
    /// What goes by another name as soon as somebody has decided on it, which the file says then.
    pub(super) read_as: Vec<(String, String)>,
    /// Versions in notes that the store has no more.
    lost: HashSet<At>,
}

/// The version that a branch is at. None: there is no such branch.
pub(super) async fn now(cb: &mut Codebase, branch: &str) -> Result<Option<At>> {
    Ok(now_and_head(cb, branch).await?.map(|(at, _)| at))
}

/// The same, with what the branch points to.
pub(super) async fn now_and_head(cb: &mut Codebase, branch: &str) -> Result<Option<(At, BranchPtr)>> {
    let (ptr, docs) = try_join(cb.get_branch(branch), cb.docs_ptr(branch)).await?;
    let Some((ptr, _)) = ptr else { return Ok(None) };
    let docs = match docs {
        Some((p, _)) => cb.get_doc_map(&p.map).await?.hash(),
        None => String::new(),
    };
    Ok(Some((At { ns: ptr.ns.clone(), docs }, ptr)))
}

/// A file beside a branch at a version. None: it doesn't parse, or has a definition twice.
pub(super) fn beside<'a>(envs: &'a mut Environments, notes: &'a Notes, file: File<'a>, branch: &'a str, now: At, base: Option<&str>) -> Option<Beside<'a>> {
    let (parts, imports) = parts_of(&file)?;
    let mut note = notes.of(file.path);
    let saved = note.branches.shift_remove(branch);
    let elsewhere = if base.is_some() { vec![] } else { note.branches.into_values().rev().take(ELSEWHERE).collect() };
    // Docs have no versions of their own.
    let base = base.map(|ns| At { ns: ns.into(), docs: now.docs.clone() });
    let (others, sides, stayed, undecided, read_as, lost) = (vec![], HashMap::new(), vec![], vec![], vec![], HashSet::new());
    Some(Beside { envs, notes, file, branch, now, parts, imports, base, saved, elsewhere, others, sides, stayed, undecided, read_as, lost })
}

impl Beside<'_> {
    /// Nobody touched the branch since the file was saved to it, and all that it has now was in
    /// it then.
    pub(super) fn undisturbed(&self) -> bool {
        let as_saved = |s: &Saved| s.at == self.now && s.own.is_empty() && self.parts.iter().all(|p| s.of(&p.key()).is_some_and(|(_, at)| *at == s.at));
        match &self.base {
            Some(base) => *base == self.now,
            None => self.saved.as_ref().is_some_and(as_saved),
        }
    }

    /// The branch has what the file says: it was saved there, and nobody touched either since.
    pub(super) fn as_saved(&self) -> bool {
        self.undisturbed() && self.saved.as_ref().is_some_and(|s| self.parts.iter().all(|p| s.of(&p.key()).is_some_and(|(said, _)| *said == p.digest)))
    }

    /// What the file said for a part when that was put together with what the branch had.
    pub(super) fn own(&self, p: &Part) -> Option<&String> {
        self.saved.as_ref().filter(|_| self.base.is_none())?.own.get(&p.key())
    }

    /// Whether a part reads as it did when it was saved.
    pub(super) fn is_as_saved(&self, i: usize) -> bool {
        let p = &self.parts[i];
        matches!(self.noted(p), Some((Some(said), _)) if said == p.digest)
    }

    /// The ones of these parts, which are nobody else's, that say something else than the branch.
    pub(super) async fn differing(&mut self, parts: &[usize]) -> Result<Vec<usize>> {
        let mut differ: Vec<usize> = parts.iter().copied().filter(|i| !self.is_as_saved(*i)).collect();
        let today = self.side(&self.now.clone()).await?;
        self.read_docs(&today, &differ).await;
        let naming = self.envs.cb.naming(&today.ns);
        let mut same = HashSet::new();
        for i in &differ {
            let p = &self.parts[*i];
            if today.says(&mut self.envs.cb, &naming, p, &self.imports).await?.is_some_and(|there| p.says(&there)) {
                same.insert(*i);
            }
        }
        differ.retain(|i| !same.contains(i));
        Ok(differ)
    }

    /// The same, but for what only is written another way.
    pub(super) async fn unsaved(&mut self, parts: &[usize]) -> Result<Vec<usize>> {
        let mut differ = self.differing(parts).await?;
        let same = self.same_there(&differ, &mut ALONE.clone()).await?;
        differ.retain(|i| !same.contains(i));
        Ok(differ)
    }

    /// The parts with one of these names that the file has as it did, or as the branch has them.
    pub(super) async fn untouched<T>(&mut self, names: &HashMap<String, T>) -> Result<HashSet<usize>> {
        self.name_impls().await?;
        let these: Vec<usize> = (0..self.parts.len()).filter(|i| self.parts[*i].is_code() && names.contains_key(&self.parts[*i].name)).collect();
        let differ = self.differing(&these).await?;
        Ok(these.into_iter().filter(|i| !differ.contains(i)).collect())
    }

    /// Whether it is known which version the file has its definitions from.
    fn known(&self) -> bool {
        self.base.is_some() || self.saved.as_ref().is_some_and(|s| !self.lost.contains(&s.at))
    }

    pub(super) async fn side(&mut self, at: &At) -> Result<Arc<Side>> {
        if let Some(side) = self.sides.get(at) {
            return Ok(side.clone());
        }
        let cb = &mut self.envs.cb;
        // The same code has other hashes since `shadow store rehash`.
        let is_old = common_version([&*at.ns, &*self.now.ns]).is_err();
        let moved = if is_old { moved_to(cb.store.as_ref(), &at.ns).await? } else { None };
        let hash = moved.as_ref().unwrap_or(&at.ns);
        let ns = cb.get_ns(hash).await?;
        let names: Vec<String> = self.parts.iter().filter(|p| p.is_code()).map(|p| p.name.clone()).collect();
        cb.load_to_read(hash, &ns, &names).await?;
        let map = if at.docs.is_empty() { DocMap { v: 1, ..Default::default() } } else { cb.get_doc_map(&at.docs).await? };
        let side = Arc::new(Side { ns: ns.reading(&self.read_as), map });
        self.sides.insert(at.clone(), side.clone());
        Ok(side)
    }

    /// An impl that the file has no name for goes by the branch's.
    pub(super) async fn name_impls(&mut self) -> Result<()> {
        if self.file.guide.is_some() {
            return Ok(());
        }
        let today = self.side(&self.now.clone()).await?;
        let mut decls = shadow_lang::parse_program(self.file.text)?;
        let called = self.envs.cb.name_impls(&today.ns, &mut decls, |_| &self.imports);
        if called.is_empty() {
            return Ok(());
        }
        for p in self.parts.iter_mut().filter(|p| p.is_code()) {
            if let Some(here) = called.get(&p.name) {
                p.name.clone_from(here);
            }
        }
        // They were loaded by the names in the file.
        self.sides.clear();
        Ok(())
    }

    /// What the notes say about a part: what a file said for it, unless that is long ago, and the
    /// version that this went with.
    pub(super) fn noted(&self, p: &Part) -> Option<(Option<String>, At)> {
        if let Some(base) = &self.base {
            return Some((None, base.clone()));
        }
        let key = p.key();
        let there = |at: &At| !self.lost.contains(at);
        let of = |s: &Saved| s.of(&key).filter(|(_, at)| there(at)).map(|(said, at)| (Some(said.to_string()), at.clone()));
        let gone = |s: &Saved| s.gone.get(&key).filter(|at| there(at)).map(|at| (None, at.clone()));
        // It may have moved here from another file, or come back. Or it is changed here after it
        // was changed in others: whoever does that has the newest one of them in mind.
        let here = || self.saved.iter().chain(&self.others);
        let newest = self.others.iter().filter(|s| s.had_the_newest(&key)).find_map(of);
        self.saved.as_ref().and_then(of).or(newest).or_else(|| here().find_map(of)).or_else(|| here().find_map(gone))
    }

    /// Whether the file had what the branch has now when it was saved to another branch, as when
    /// that was merged.
    async fn had(&mut self, i: usize, there: &Said) -> Result<bool> {
        let key = self.parts[i].key();
        let at: Vec<At> = self.elsewhere.iter().filter_map(|s| Some(s.of(&key)?.1.clone())).collect();
        for at in at {
            let Ok(side) = self.side(&at).await else { continue };
            let cb = &mut self.envs.cb;
            let naming = cb.naming(&side.ns);
            if side.says(cb, &naming, &self.parts[i], &self.imports).await?.as_ref() == Some(there) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Read the docs that these parts have in a version, all together.
    async fn read_docs(&mut self, side: &Side, parts: &[usize]) {
        let (code, pages): (Vec<&Part>, Vec<&Part>) = parts.iter().map(|i| &self.parts[*i]).partition(|p| p.is_code());
        let mut docs: Vec<String> = pages.into_iter().filter_map(|p| side.doc_of(&p.what).cloned()).collect();
        let cb = &mut self.envs.cb;
        docs.extend(cb.docs_of(&side.ns, &side.map, code.into_iter().map(|p| p.name.clone()).collect()).await);
        cb.preload_docs(docs).await;
    }

    /// The parts for which the branch has something that the file doesn't say, and never had.
    async fn open(&mut self) -> Result<Vec<Open>> {
        let new = |s: &Saved| self.parts.iter().any(|p| !s.said.contains_key(&p.key()));
        if self.base.is_none() && self.saved.as_ref().is_none_or(new) {
            self.others = self.notes.others(self.file.path, self.branch);
        }
        let noted: HashSet<At> = self.parts.iter().filter_map(|p| Some(self.noted(p)?.1)).collect();
        for at in noted {
            match self.side(&at).await {
                Err(e) if e.code == "missing" => _ = self.lost.insert(at),
                side => _ = side?,
            }
        }
        let today = self.side(&self.now.clone()).await?;
        let unknown: Vec<usize> = (0..self.parts.len()).filter(|i| self.noted(&self.parts[*i]).is_none()).collect();
        self.read_docs(&today, &unknown).await;
        let mut then: IndexMap<At, Vec<(usize, Option<String>)>> = IndexMap::new();
        let mut open = vec![];
        let mut news: Vec<(usize, Option<Base>, Said)> = vec![];
        {
            let naming = self.envs.cb.naming(&today.ns);
            for i in 0..self.parts.len() {
                let p = &self.parts[i];
                match self.noted(p) {
                    Some((_, at)) if at == self.now && self.own(p).is_none() => {}
                    Some((said, at)) => then.entry(at).or_default().push((i, said)),
                    None => match today.says(&mut self.envs.cb, &naming, p, &self.imports).await? {
                        Some(there) if !p.says(&there) => news.push((i, None, there)),
                        // It is new, or the branch had it and it is gone.
                        None if !self.known() && p.is_code() => open.push(Open { part: i, base: None, same_code: false }),
                        _ => {}
                    },
                }
            }
            for (at, mut parts) in then {
                let side = self.side(&at).await?;
                if side.reads_as(&today) {
                    parts.retain(|(i, _)| self.own(&self.parts[*i]).is_some() || !side.has_the_same(&today, &self.parts[*i]));
                }
                let differ: Vec<usize> = parts.iter().map(|(i, _)| *i).collect();
                self.read_docs(&side, &differ).await;
                self.read_docs(&today, &differ).await;
                let was_called = self.envs.cb.naming(&side.ns);
                for (i, said) in parts {
                    let own = self.own(&self.parts[i]).is_some();
                    let p = &self.parts[i];
                    let cb = &mut self.envs.cb;
                    let was = side.says(cb, &was_called, p, &self.imports).await?;
                    let there = today.says(cb, &naming, p, &self.imports).await?;
                    if was == there && !own || there.as_ref().is_some_and(|t| p.says(t)) {
                        continue;
                    }
                    let public = |s: &Side| s.map.public.contains(&p.name);
                    let both = was.as_ref().zip(there.as_ref());
                    let beside_code = !p.is_code() || both.is_some_and(|(a, b)| a.docs != b.docs) || public(&side) != public(&today);
                    let same = side.hash_of(p) == today.hash_of(p);
                    let docs_only = p.is_code() && both.is_some() && beside_code && same;
                    let edited = said.as_ref() != Some(&p.digest) && (own || !was.is_some_and(|w| p.says(&w)));
                    if same && !edited && !beside_code && self.envs.cb.is_behind(&naming, &p.name) {
                        self.stayed.push((i, at.clone()));
                        continue;
                    }
                    let base = Base { at: at.clone(), name: p.name.clone(), hash: side.hash_of(p).cloned(), edited, beside_code, docs_only, own };
                    match there {
                        Some(there) => news.push((i, Some(base), there)),
                        None => open.push(Open { part: i, base: Some(base), same_code: false }),
                    }
                }
            }
        }
        for (part, base, there) in news {
            // What reads as it did when it was saved here is from before that.
            let is_as_it_was = base.as_ref().is_some_and(|b| !b.edited);
            if is_as_it_was || !self.had(part, &there).await? {
                let same_code = self.parts[part].is_code() && self.parts[part].code == there.code;
                open.push(Open { part, base, same_code });
            }
        }
        open.sort_by_key(|o| o.part);
        Ok(open)
    }

    /// An edit with only these parts of the file.
    fn only(&self, parts: &[usize]) -> EditRequest {
        let others = self.parts.iter().enumerate().filter(|(i, _)| !parts.contains(i)).map(|(_, p)| p.place.clone());
        EditRequest { source: Some(blank(self.file.text, &others.collect::<Vec<_>>())), assets: self.file.assets.to_vec(), ..Default::default() }
    }

    async fn would_change(&mut self, ns: &NsMap, req: &EditRequest) -> Option<HashSet<String>> {
        let library = self.sides.get(&self.now).and_then(|today| today.map.lib.clone());
        self.envs.cb.would_change(ns, library, req).await
    }

    /// The ones of these parts whose code is what `ns` has, though it may be written another way.
    pub(super) async fn same_code(&mut self, ns: &NsMap, parts: &[usize], alone: &mut usize) -> HashSet<usize> {
        let same = |p: &Part, changes: &HashSet<String>| !changes.contains(&p.name) && !changes.contains(&shadow_lang::attributes::impl_name(&p.name));
        let code: Vec<usize> = parts.iter().copied().filter(|i| self.parts[*i].is_code()).collect();
        if code.is_empty() {
            return HashSet::new();
        }
        let all = self.only(&code);
        if let Some(changes) = self.would_change(ns, &all).await {
            return code.into_iter().filter(|i| same(&self.parts[*i], &changes)).collect();
        }
        // One of them doesn't fit there. What is the same does, by itself.
        let mut out = HashSet::new();
        for i in code.into_iter().filter(|_| parts.len() > 1) {
            if *alone == 0 {
                break;
            }
            *alone -= 1;
            let one = self.only(&[i]);
            if self.would_change(ns, &one).await.is_some_and(|c| same(&self.parts[i], &c)) {
                out.insert(i);
            }
        }
        out
    }

    /// The ones of these parts that the branch has as they are, though they may be written another
    /// way.
    async fn same_there(&mut self, parts: &[usize], alone: &mut usize) -> Result<Vec<usize>> {
        let today = self.side(&self.now.clone()).await?;
        let parts: Vec<usize> = parts.iter().copied().filter(|i| today.hash_of(&self.parts[*i]).is_some()).collect();
        let mut same = vec![];
        for i in self.same_code(&today.ns, &parts, alone).await {
            let p = &self.parts[i];
            let docs = self.envs.cb.doc_source(&today.ns, &today.map, &p.name).await?.unwrap_or_default();
            if p.docs.as_ref().is_none_or(|d| *d == docs) && p.public == today.map.public.contains(&p.name) {
                same.push(i);
            }
        }
        Ok(same)
    }

    /// The one of these versions, newest first, that the file has a part from, with its hash, and
    /// when the next one took its place. None for that: the branch still has it, only something
    /// that it uses is called something else now, or is a newer one that it was not made to fit.
    async fn one_of(&mut self, i: usize, written: &[&NameVersion], alone: &mut usize) -> Result<Option<(At, String, Option<String>)>> {
        let today = self.side(&self.now.clone()).await?;
        let behind = self.envs.cb.is_behind(&self.envs.cb.naming(&today.ns), &self.parts[i].name);
        let mut read = vec![];
        for (k, v) in written.iter().enumerate() {
            let (ns, name, until) = match (&*v.op, k) {
                ("delete", _) => (&v.base, &v.name, Some(&v.time)),
                ("rename", _) => (&v.base, v.renamed_from.as_ref().unwrap_or(&v.name), Some(&v.time)),
                (_, 0) => (&v.result, &v.name, None),
                _ => (&v.result, &v.name, Some(&written[k - 1].time)),
            };
            if *name != self.parts[i].name {
                break;
            }
            let at = At { ns: ns.clone(), docs: self.now.docs.clone() };
            let side = self.side(&at).await?;
            if until.is_none() && !behind && side.reads_as(&today) {
                continue;
            }
            let p = &self.parts[i];
            let naming = self.envs.cb.naming(&side.ns);
            if side.ns.get(name).is_some_and(|h| code_at(&self.envs.cb, &naming, name, h, &self.imports, p.public) == p.code) {
                return Ok(Some((at, v.hash.clone(), until.cloned())));
            }
            read.push((at, side, v.hash.clone(), until.cloned()));
        }
        // None reads like it does. It may be written another way.
        for (at, side, hash, until) in read {
            if *alone == 0 {
                break;
            }
            *alone -= 1;
            if !self.same_code(&side.ns, &[i], alone).await.is_empty() {
                return Ok(Some((at, hash, until)));
            }
        }
        Ok(None)
    }

    /// What became of a part that the branch has nothing for by its name: it may go by another now.
    /// `was`: the version that it is from, with its name there. `last`: what took that name away.
    async fn away(&mut self, was: Option<(&At, &str)>, last: Option<&NameVersion>) -> Result<Became> {
        let today = self.side(&self.now.clone()).await?;
        // Its code may have changed since it got another name, and that name too.
        let mut last = last.cloned();
        for _ in 0..NAMES {
            let to = match last {
                Some(v) if v.op == "rename" => Some(v.name),
                Some(v) if v.op == "delete" => {
                    let (mut gone, mut new) = (NsMap::new(), NsMap::new());
                    for op in self.envs.cb.get_patch(&v.patch).await?.ops {
                        match op {
                            PatchOp::Delete { name, hash } => gone.insert(name, hash),
                            PatchOp::Add { name, hash } => new.insert(name, hash),
                            _ => None,
                        };
                    }
                    renames(&gone, &new, &[]).remove(&v.name)
                }
                _ => None,
            };
            let Some(to) = to else { break };
            if today.ns.contains_key(&to) {
                return Ok(Became::Renamed(to));
            }
            let history = self.envs.histories(self.branch, &[to], VERSIONS).await.pop();
            last = history.and_then(|h| h.versions.into_iter().find(|v| v.op != "propagate"));
        }
        let to = match was {
            Some((at, name)) => renames(&self.side(at).await?.ns, &today.ns, &[]).remove(name),
            None => None,
        };
        Ok(to.map_or(Became::Deleted, Became::Renamed))
    }

    /// Whether a part that the file changed is another one than the definition that got a new name:
    /// its author knows of that one and has both. A pull may have written the new name too.
    fn is_another(&self, i: usize, new: &str) -> bool {
        let others = || (0..self.parts.len()).filter(|j| *j != i);
        let knows = || others().any(|j| self.parts[j].uses(new) && !self.is_as_saved(j));
        others().any(|j| self.parts[j].key() == new) || knows() && others().any(|j| self.parts[j].uses(&self.parts[i].name))
    }

    /// The version of the branch that the file had a part from when it was saved to another
    /// branch, or when it still called it what it was called before.
    async fn base_elsewhere(&mut self, i: usize, versions: &[NameVersion]) -> Result<Option<Base>> {
        let p = &self.parts[i];
        let before = versions.iter().filter_map(|v| v.renamed_from.clone().filter(|_| v.name == p.name));
        let names: Vec<String> = std::iter::once(p.key()).chain(before).collect();
        let notes = self.saved.iter().chain(&self.elsewhere);
        let noted: Vec<(String, String, At)> =
            notes.flat_map(|s| names.iter().filter_map(|n| s.of(n).map(|(said, at)| (n.clone(), said.to_string(), at.clone())))).collect();
        for (name, said, at) in noted {
            let Some(hash) = self.envs.cb.get_ns(&at.ns).await.ok().and_then(|ns| ns.get(&name).cloned()) else { continue };
            if versions.iter().any(|v| v.hash == hash || v.from.as_ref() == Some(&hash)) {
                return Ok(Some(Base { at, name, hash: Some(hash), edited: said != self.parts[i].digest, beside_code: false, docs_only: false, own: false }));
            }
        }
        Ok(None)
    }

    /// These parts are declared anew, under names that the branch has given away. What it only
    /// reads differently for that is the file's: there it means the new ones.
    pub(super) fn mean(&self, anew: &[usize], verdicts: &mut [Verdict]) {
        for (i, v) in verdicts.iter_mut().enumerate() {
            if let Verdict::Theirs(c, _) | Verdict::Older(c, _) = v
                && (c.by.is_none() && c.became == Became::Changed && !c.docs_only)
                && anew.iter().any(|a| self.parts[i].uses(&self.parts[*a].name))
            {
                *v = Verdict::Ours;
            }
        }
    }

    /// What another branch than the file's has for its parts, at `now`. Nothing in the file is
    /// anybody's change there: where that branch has something else, this counts.
    pub(super) async fn over(&mut self) -> Result<Vec<Verdict>> {
        self.name_impls().await?;
        let today = self.side(&self.now.clone()).await?;
        let there: HashSet<&String> = today.ns.values().collect();
        let mut called: HashMap<At, bool> = HashMap::new();
        let (mut open, mut edited) = (vec![], HashSet::new());
        for i in 0..self.parts.len() {
            let noted = self.noted(&self.parts[i]).filter(|_| self.is_as_saved(i));
            let side = match &noted {
                Some((_, at)) => self.side(at).await.map(Some).or_else(|e| if e.code == "missing" { Ok(None) } else { Err(e) })?,
                None => None,
            };
            let Some((side, (_, at))) = side.zip(noted) else {
                edited.insert(i);
                open.push(i);
                continue;
            };
            // Code may use something that has another name there.
            let renamed = |side: &Side| side.ns.iter().any(|(n, hash)| today.ns.get(n) != Some(hash) && there.contains(hash));
            let renamed = *called.entry(at.clone()).or_insert_with(|| renamed(&side));
            if renamed || !side.has_the_same(&today, &self.parts[i]) {
                open.push(i);
            } else if self.parts[i].is_code() && self.envs.cb.is_behind(&self.envs.cb.naming(&today.ns), &self.parts[i].name) {
                self.stayed.push((i, at));
            }
        }
        self.read_docs(&today, &open).await;
        let naming = self.envs.cb.naming(&today.ns);
        let mut differ = vec![];
        for i in open {
            let p = &self.parts[i];
            if !today.says(&mut self.envs.cb, &naming, p, &self.imports).await?.is_some_and(|there| p.says(&there)) {
                differ.push(i);
            }
        }
        let written: Vec<usize> = differ.iter().copied().filter(|i| edited.contains(i)).collect();
        let same = self.same_there(&written, &mut ALONE.clone()).await?;
        let mut verdicts: Vec<Verdict> = self.parts.iter().map(|_| Verdict::Ours).collect();
        for i in differ.into_iter().filter(|i| !same.contains(i)) {
            let (name, now) = (self.parts[i].key(), today.hash_of(&self.parts[i]).cloned());
            let became = match self.noted(&self.parts[i]) {
                _ if now.is_some() => Became::Changed,
                Some((_, at)) if self.is_as_saved(i) => self.away(Some((&at, &name)), None).await?,
                _ => Became::Deleted,
            };
            let change = Change { name, file: self.file.label.into(), became, by: None, from: None, now, docs_only: false };
            verdicts[i] = Verdict::Theirs(change, self.now.clone());
        }
        Ok(verdicts)
    }

    /// Who has the newer version of each part. And what others did that a file replaces which was
    /// never saved here, so that nobody knows whether its author has seen it.
    pub(super) async fn verdicts(&mut self, me: &str) -> Result<(Vec<Verdict>, Vec<Change>)> {
        let mut verdicts: Vec<Verdict> = self.parts.iter().map(|_| Verdict::Ours).collect();
        self.name_impls().await?;
        let open = self.open().await?;
        if open.is_empty() {
            return Ok((verdicts, vec![]));
        }
        let open_parts: HashSet<usize> = open.iter().map(|o| o.part).collect();
        // A name that the branch holds two versions of is settled by saving it.
        let held: HashSet<String> = self.envs.cb.held(self.branch).await?.into_iter().map(|h| h.name).collect();
        let (undecided, mut open): (Vec<Open>, Vec<Open>) = open.into_iter().partition(|o| held.contains(&self.parts[o.part].name));
        self.undecided = undecided.into_iter().filter_map(|o| Some((o.part, o.base.filter(|b| !b.edited)?.at))).collect();
        let today = self.side(&self.now.clone()).await?;
        let mut alone = ALONE;
        let edited: Vec<usize> = open.iter().filter(|o| o.base.as_ref().is_none_or(|b| b.edited)).map(|o| o.part).collect();
        let same = self.same_there(&edited, &mut alone).await?;
        open.retain(|o| !same.contains(&o.part));
        let names: Vec<String> = open.iter().map(|o| &self.parts[o.part]).filter(|p| p.is_code()).map(|p| p.name.clone()).collect();
        let histories = if names.is_empty() { vec![] } else { self.envs.histories(self.branch, &names, VERSIONS).await };
        let histories: HashMap<String, NameHistory> = names.into_iter().zip(histories).collect();
        // Where the file has something from before a change, it is from before this.
        let mut before: Option<String> = None;
        let (mut unknown, mut anew) = (vec![], vec![]);
        for Open { part: i, base, same_code } in open {
            let history = histories.get(&self.parts[i].name).filter(|_| self.parts[i].is_code());
            let versions = history.map(|h| h.versions.as_slice()).unwrap_or_default();
            let base = match base {
                Some(base) => Some(base),
                None => self.base_elsewhere(i, versions).await?,
            };
            let hash = base.as_ref().and_then(|b| b.hash.as_ref());
            let is_base = |v: &NameVersion| v.op != "delete" && base.as_ref().is_some_and(|b| b.name == v.name && b.hash.as_ref() == Some(&v.hash));
            let since = versions.iter().position(is_base);
            let p = &self.parts[i];
            // A new name is no news to a file that has it.
            let news = |v: &&NameVersion| v.op != "propagate" && !(v.op == "rename" && v.name == p.name);
            let written: Vec<&NameVersion> = versions[..since.unwrap_or(versions.len())].iter().filter(news).collect();
            let now = today.hash_of(p).cloned();
            let newest = written.first();
            let unsure = self.saved.as_ref().is_some_and(|s| s.unsure.contains(&p.key()));
            let said = newest.filter(|v| v.op == "rename" && v.renamed_from.as_ref() == Some(&p.name)).map(|v| v.name.clone());
            let was = base.as_ref().filter(|_| p.is_code()).map(|b| (&b.at, &*b.name));
            let became = match (&now, said) {
                (None, _) => self.away(was, newest.copied()).await?,
                (_, Some(to)) => Became::Renamed(to),
                _ if hash.is_none() && self.known() && !unsure && p.is_code() => Became::Taken,
                _ => Became::Changed,
            };
            let p = &self.parts[i];
            let docs_only = same_code || base.as_ref().is_some_and(|b| b.docs_only);
            let by = newest.filter(|_| !docs_only).map(|v| (v.author.clone(), v.intent.clone(), v.time.clone()));
            let edit = newest.map(|v| v.patch.clone());
            let there = now.is_some();
            let change = Change { name: p.key(), file: self.file.label.into(), became, by, from: hash.cloned(), now, docs_only };
            if let Some(b) = base.as_ref().filter(|b| !b.edited) {
                verdicts[i] = Verdict::Theirs(change, b.at.clone());
            } else if let Some((at, hash, until)) = self.one_of(i, &written, &mut alone).await? {
                if until.is_none() && self.envs.cb.is_behind(&self.envs.cb.naming(&today.ns), &change.name) {
                    self.stayed.push((i, at));
                    continue;
                }
                let became = if change.became == Became::Deleted { self.away(Some((&at, &change.name)), newest.copied()).await? } else { change.became };
                // Nobody changed it where only a name that it uses is new.
                let by = change.by.filter(|_| until.is_some());
                let change = Change { from: Some(hash), by, became, ..change };
                if self.known() {
                    // It came with git.
                    verdicts[i] = Verdict::Theirs(change, at);
                } else {
                    before = before.into_iter().chain(until).min();
                    verdicts[i] = Verdict::Older(change, at);
                }
            } else if let Some(b) = base {
                // Without a change of its own, only what it uses is called something else.
                let known = since.is_some() || history.is_some_and(|h| h.complete);
                if !there && matches!(&change.became, Became::Renamed(to) if self.is_another(i, to)) {
                    anew.push(i);
                } else if !written.is_empty() || b.beside_code || b.own || !known {
                    verdicts[i] = Verdict::Both(change, Some(b.at));
                }
            } else if there && self.known() {
                verdicts[i] = Verdict::Both(change, None);
            } else if there {
                unknown.push((i, change, edit));
            }
        }
        self.mean(&anew, &mut verdicts);
        let mut replaced = vec![];
        for (i, change, edit) in unknown {
            let Some((who, _, time)) = &change.by else { continue };
            if before.as_ref().is_some_and(|b| time >= b) {
                verdicts[i] = Verdict::Both(change, None);
            } else if who != me {
                replaced.push((change, edit));
            }
        }
        if !replaced.is_empty() {
            // What was changed no later than something that the file has as it is now was seen.
            let same = |(i, p): (usize, &Part)| (p.is_code() && !open_parts.contains(&i) && today.ns.contains_key(&p.name)).then(|| p.name.clone());
            let same: Vec<String> = self.parts.iter().enumerate().filter_map(same).take(TELLING).collect();
            let histories = self.envs.histories(self.branch, &same, VERSIONS).await;
            let seen: Vec<&NameVersion> = histories.iter().filter_map(|h| h.versions.iter().find(|v| v.op != "propagate")).collect();
            let after = seen.iter().map(|v| v.time.as_str()).max().unwrap_or_default();
            // Of two edits in one millisecond nobody knows which was first, so it is told.
            let news = |time: &str, edit: &Option<String>| time > after || time == after && !seen.iter().any(|v| edit.as_ref() == Some(&v.patch));
            replaced.retain(|(c, edit)| c.by.as_ref().is_some_and(|(_, _, time)| news(time, edit)));
        }
        Ok((verdicts, replaced.into_iter().map(|(c, _)| c).collect()))
    }
}
