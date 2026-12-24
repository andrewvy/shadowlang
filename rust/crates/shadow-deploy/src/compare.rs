//! What changed between two versions of a codebase, name by name, as someone reviewing it reads
//! it: a merge request, a promotion, any two versions.
//!
//! A `Comparison` says which names changed: the ones the changes wrote, in the order their authors
//! wrote them, and the ones that only follow (nobody edited them; what they call moved). Those read
//! as before, but for new names of what they call. `read` gives names with their diffs. An
//! `outline` lists every written name with what to know about it, and carries the code of the first
//! ones only, so a review of hundreds of names opens at once and shows the rest a few at a time
//! (`entries`).
//!
//! What a merge request brings has docs too (`with_docs`): each definition is shown as its source
//! says it, with its docs and `pub`, and so are the pages (`doc todos`), the guides (`guide intro`,
//! `guide README`) and the name of the library that it is (`library name`), as names of their own.

use crate::Result;
use crate::data::{self, Compared, News};
use crate::diff::{Line, line_diff};
use crate::lineage::{self, Branch, Step};
use crate::records::DataUse;
use futures::future::join_all;
use indexmap::IndexSet;
use serde::{Serialize, Serializer};
use serde_json::json;
use shadow_codebase::docs::{LIBRARY, README};
use shadow_codebase::{Change, Codebase, DocMap, Documented, Kind, Move, NsMap, PatchObj, PatchOp, Preview, Tests, readable};
use shadow_core::ast::{Def, LibDef};
use shadow_core::hash_of;
use shadow_core::text::plain;
use shadow_lang::lexer::same_but_names;
use shadow_lang::mark::{Mark, Piece, is_builtin, marked};
use shadow_lang::print::print_pin;
use shadow_store::PARALLEL_READS;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Names an outline lists at most.
pub const MAX_OUTLINE: usize = 2_000;
/// Kept lines shown around a change; a longer stretch of kept lines folds away.
const CONTEXT: usize = 3;
/// A folded stretch says how long it is; one longer than this leaves its lines out.
pub(crate) const MAX_FOLD: usize = 300;
/// Lines of one definition shown at most.
const MAX_SHOWN: usize = 1_500;
/// Tests named for one definition at most.
const MAX_TESTS: usize = 50;
/// Names that share an edit are said to when there are at least this many.
const ALIKE: usize = 3;
/// Patches of `main` looked at most to find a version's, and as many of all other branches.
const MAX_PATCHES: usize = 300;

/// One name that differs between the two versions, with its whole source.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NameChange {
    pub name: String,
    /// The name it had, when it was only renamed (same hash under a new name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    /// What it is: "fn", "test", "type", "table" or "lib" (of what it was, once removed), "doc"
    /// (a page), "guide" or "library" (its name).
    pub kind: String,
    /// A test, or a definition kept for tests (`for_tests`): shown apart from the code.
    pub for_tests: bool,
    /// Moved to follow what a change moved (a caller), not written by a change, or written
    /// again with the same source: it reads the same and only uses new versions.
    pub derived: bool,
    /// The changes that wrote it.
    pub by: Vec<String>,
    /// The definition's source, line by line.
    pub lines: Vec<Line>,
    /// Its type before and after, as a diff, when a function's type changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sig: Vec<Line>,
    /// Effects its type allows now that it didn't (all of them for a new function), and
    /// effects it no longer allows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_added: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_removed: Vec<String>,
    /// What a function may do with the program's data, and what it could in the version before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<DataUse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_was: Option<DataUse>,
    /// The tests that reach it in the later version (none for tests, types and what is removed).
    #[serde(serialize_with = "names_of")]
    pub tested_by: Tests,
    /// What someone who read this diff has seen (`Entry::seen`).
    #[serde(skip)]
    pub seen: String,
    /// The same on names whose edits are the same (`Entry::like`), once a whole outline is read.
    #[serde(skip)]
    pub like: Option<String>,
}

impl NameChange {
    /// Its code is the same.
    pub fn docs_alone(&self) -> bool {
        self.before == self.after && self.renamed_from.is_none()
    }
}

/// One change to a comparison: its id, and the names it wrote and renamed, in order.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Wrote {
    pub id: String,
    pub names: Vec<String>,
    pub renames: Vec<(String, String)>,
    /// The opaque types it says who may look inside of, by the names they were made with.
    pub lists: Vec<String>,
}

impl Wrote {
    pub fn change(c: &Change) -> Wrote {
        let mut w = Wrote { id: c.id.clone(), ..Default::default() };
        w.moves(c.told());
        w
    }

    /// One that a merge brings. What it wrote counts by the name that it has after the merge too: where
    /// somebody renamed it meanwhile, the change doesn't know of that.
    pub fn brought(p: &Preview, c: &Change) -> Wrote {
        let mut w = Wrote::change(c);
        if let Some(now) = p.renamed_of(&c.id) {
            let named = w.names.into_iter().flat_map(|n| {
                let names = now.get(&n).cloned().unwrap_or_default();
                std::iter::once(n).chain(names)
            });
            let names: IndexSet<String> = named.chain(now.values().flatten().cloned()).collect();
            w.names = names.into_iter().collect();
        }
        w
    }

    fn moves<'a>(&mut self, moves: impl Iterator<Item = &'a Move>) {
        for m in moves {
            self.names.extend(m.names().into_iter().map(str::to_string));
            match m {
                Move::Rename { from, to, .. } => self.renames.push((from.clone(), to.clone())),
                Move::Open { ty, .. } | Move::Close { ty, .. } => self.lists.push(ty.clone()),
                _ => {}
            }
        }
    }

    /// The same for one that is taken back.
    pub fn undone(mut self) -> Wrote {
        self.renames = self.renames.into_iter().rev().map(|(from, to)| (to, from)).collect();
        self
    }

    /// A patch: the changes it brought in, when it merged some, else its own ops. What it only
    /// moved to follow them is left out. Of a merge's ops, the ones count too that say what became of
    /// the names, as a change may not know what the thing that it wrote is called there. If one of the
    /// changes can't be read, all do: what that one wrote would look as if it only followed.
    pub async fn patch(cb: &Codebase, id: &str, p: &PatchObj) -> Result<Wrote> {
        let mut w = Wrote { id: id.into(), ..Default::default() };
        let added: Vec<&String> = p.set.iter().flat_map(|s| &s.added).collect();
        let mut complete = true;
        for some in added.chunks(PARALLEL_READS) {
            for c in join_all(some.iter().map(|c| cb.get_change(c))).await {
                match readable(c)? {
                    Some(c) => w.moves(c.told()),
                    None => complete = false,
                }
            }
        }
        let all = !complete || w.names.is_empty() && w.lists.is_empty();
        for op in p.ops.iter().filter(|op| matches!(op, PatchOp::Replace { .. }) || all && !matches!(op, PatchOp::Propagate { .. })) {
            w.names.extend(op.names().into_iter().map(str::to_string));
            if let PatchOp::Rename { from, to, .. } = op {
                w.renames.push((from.clone(), to.clone()));
            }
        }
        Ok(w)
    }
}

/// The patches that lead from one version to a later one, oldest first, each with its hash:
/// found on the first branch that holds both (`main` before the others, and those before the ones
/// that were deleted). None when no branch within reach does. From nothing, they are every patch
/// before it that is within reach.
pub async fn between(cb: &Codebase, from: Option<&str>, to: &str) -> Option<Vec<Step>> {
    History::default().between(cb, from, to).await
}

/// The branches and their patches, each read once however many versions are asked about.
#[derive(Default)]
pub struct History {
    main: Option<Vec<String>>,
    branches: Option<Arc<Vec<Branch>>>,
    gone: Option<Arc<Vec<Branch>>>,
    read: HashMap<String, Arc<PatchObj>>,
}

/// Branches to look for a version on, in this order. One that was deleted is looked at last: what
/// it had is still served where nobody has promoted anything since.
#[derive(Clone, Copy)]
enum On {
    Main,
    Others,
    Gone,
}

const EVERYWHERE: [On; 3] = [On::Main, On::Others, On::Gone];

impl History {
    /// Every branch, by name.
    pub async fn branches(&mut self, cb: &Codebase) -> Result<Arc<Vec<Branch>>> {
        if self.branches.is_none() {
            self.branches = Some(Arc::new(lineage::branches(cb).await?));
        }
        Ok(self.branches.clone().unwrap_or_default())
    }

    /// Every branch that was deleted, the last one first.
    pub async fn gone(&mut self, cb: &Codebase) -> Result<Arc<Vec<Branch>>> {
        if self.gone.is_none() {
            self.gone = Some(Arc::new(cb.all_gone().await?.into_iter().map(|g| (g.branch, g.ptr)).collect()));
        }
        Ok(self.gone.clone().unwrap_or_default())
    }

    /// The newest patch of each of these branches.
    async fn heads(&mut self, cb: &Codebase, on: On) -> Vec<String> {
        let all = match on {
            On::Main => {
                if self.main.is_none() {
                    let main = cb.get_branch("main").await.ok().flatten();
                    self.main = Some(main.and_then(|(ptr, _)| ptr.head).into_iter().collect());
                }
                return self.main.clone().unwrap_or_default();
            }
            On::Others => self.branches(cb).await,
            On::Gone => self.gone(cb).await,
        };
        all.unwrap_or_default().iter().filter(|(b, _)| b != "main").filter_map(|(_, ptr)| ptr.head.clone()).collect()
    }

    pub async fn patch(&mut self, cb: &Codebase, h: &str) -> Option<Arc<PatchObj>> {
        if let Some(p) = self.read.get(h) {
            return Some(p.clone());
        }
        let p = Arc::new(cb.get_patch(h).await.ok()?);
        self.read.insert(h.to_string(), p.clone());
        Some(p)
    }

    /// Read these patches, several at a time, for `patch` to have them.
    pub async fn read(&mut self, cb: &Codebase, some: &[String]) {
        let new: Vec<&String> = some.iter().filter(|h| !self.read.contains_key(*h)).collect();
        for some in new.chunks(PARALLEL_READS) {
            for (h, p) in some.iter().zip(join_all(some.iter().map(|h| cb.get_patch(h))).await) {
                self.read.extend(p.ok().map(|p| (h.to_string(), Arc::new(p))));
            }
        }
    }

    /// The newest patch that made each of these versions, on `main` before the other branches, and
    /// how many were looked at up to it. One that no patch within reach made is left out.
    pub async fn made(&mut self, cb: &Codebase, versions: impl IntoIterator<Item = String>) -> HashMap<String, (usize, Step)> {
        let mut wanted: HashSet<String> = versions.into_iter().collect();
        let mut made = HashMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for on in EVERYWHERE {
            if wanted.is_empty() {
                break;
            }
            let mut left = MAX_PATCHES;
            for head in self.heads(cb, on).await {
                let mut at = Some(head);
                while let Some(h) = at.take_if(|_| left > 0 && !wanted.is_empty()) {
                    // What comes before a patch that another branch has too was looked at there.
                    if !seen.insert(h.clone()) {
                        break;
                    }
                    left -= 1;
                    let Some(p) = self.patch(cb, &h).await else { break };
                    at = p.parent.clone();
                    if let Some(ns) = wanted.take(&p.result) {
                        made.insert(ns, (seen.len(), (h, p)));
                    }
                }
            }
        }
        made
    }

    /// See [`between`].
    pub async fn between(&mut self, cb: &Codebase, from: Option<&str>, to: &str) -> Option<Vec<Step>> {
        if from == Some(to) {
            return Some(vec![]);
        }
        let mut seen: HashSet<String> = HashSet::new();
        for on in EVERYWHERE {
            let mut left = MAX_PATCHES;
            for head in self.heads(cb, on).await {
                let mut at = Some(head);
                let mut found: Vec<Step> = vec![];
                while let Some(h) = at.take_if(|_| left > 0) {
                    // As in `made`: this was looked through for another branch.
                    if !seen.insert(h.clone()) && found.is_empty() {
                        break;
                    }
                    left -= 1;
                    let Some(p) = self.patch(cb, &h).await else { break };
                    at = p.parent.clone();
                    if found.is_empty() && p.result != to {
                        continue;
                    }
                    let reached = from == Some(p.base.as_str());
                    found.push((h, p));
                    if reached {
                        found.reverse();
                        return Some(found);
                    }
                }
                if from.is_none() && !found.is_empty() {
                    found.reverse();
                    return Some(found);
                }
            }
        }
        None
    }

    /// The newest patch that made a version, found as in `made`.
    pub async fn newest(&mut self, cb: &Codebase, version: &str) -> Option<Step> {
        self.made(cb, [version.to_string()]).await.remove(version).map(|(_, step)| step)
    }
}

/// Two versions, and which names differ between them.
#[derive(Debug, Clone)]
pub struct Comparison {
    before: NsMap,
    after: NsMap,
    /// Their docs, where someone reviews those too.
    docs: Option<Arc<[DocMap; 2]>>,
    /// Names the changes wrote, in the order their authors wrote them, then those that only the
    /// docs say otherwise and those that read otherwise though no change is known to have written
    /// them, then pages and guides.
    pub written: Vec<String>,
    /// Names no change wrote: what they call moved, or is called something else now. By name.
    pub follows: Vec<String>,
    /// The name before, for a name that had another one.
    renamed: HashMap<String, String>,
    by: HashMap<String, Vec<String>>,
    /// What this is the latest part of (`part_of`).
    whole: Option<Box<Comparison>>,
    /// Stands for all that this was made from. None: some of that couldn't be read, so nothing
    /// that is read of this stays in memory.
    key: Option<String>,
}

impl Comparison {
    /// Compare two versions. `wrote` holds the changes between them, oldest first; with none
    /// known, every name that differs counts as written (`read` still tells the ones that only
    /// follow, by their source). Each part of a review's page asks for it again, so it stays in
    /// memory.
    pub async fn new(cb: &mut Codebase, before: NsMap, after: NsMap, wrote: &[Wrote]) -> Result<Comparison> {
        Comparison::with_docs(cb, before, after, wrote, None).await
    }

    /// The same with the docs of both versions.
    pub async fn with_docs(cb: &mut Codebase, before: NsMap, after: NsMap, wrote: &[Wrote], docs: Option<[DocMap; 2]>) -> Result<Comparison> {
        let mut of = json!([before.digest(), after.digest(), wrote]);
        if let (Some(docs), Some(of)) = (&docs, of.as_array_mut()) {
            of.extend(docs.iter().map(|m| json!(m.hash())));
        }
        let key = hash_of(&of);
        if let Some(known) = cb.known::<Comparison>(&key) {
            return Ok(Comparison::clone(&known));
        }
        let loaded = [readable(cb.load_ns(&before).await)?, readable(cb.load_ns(&after).await)?];
        let (was, is) = (cb.opaque_types(&before), cb.opaque_types(&after));
        let mut by: HashMap<String, Vec<String>> = HashMap::new();
        let mut order: HashMap<&String, usize> = HashMap::new();
        for w in wrote {
            let listed = w.lists.iter().filter_map(|made| is.get(made).or(was.get(made))).map(|t| &t.name);
            for n in w.names.iter().chain(listed) {
                let at = order.len();
                order.entry(n).or_insert(at);
                let by = by.entry(n.clone()).or_default();
                if by.last() != Some(&w.id) {
                    by.push(w.id.clone());
                }
            }
        }
        // Code that only calls things by other names now keeps its hash, and so does a type that
        // others may look inside: their text changed all the same.
        let relisted = readable(cb.relisted(&before, &after).await)?;
        let complete = relisted.is_some() && loaded.iter().all(Option::is_some);
        let relisted: HashSet<String> = relisted.unwrap_or_default().into_iter().collect();
        let named = [cb.naming(&before), cb.naming(&after)];
        let mut same_hash: HashSet<String> = HashSet::new();
        for (n, _) in after.iter().filter(|(n, h)| before.get(*n) == Some(h)) {
            let listed = relisted.contains(n);
            if (by.contains_key(n) && (listed || before.written().get(n) != after.written().get(n)) || wrote.is_empty() && listed)
                && cb.source(&named[0], n) != cb.source(&named[1], n)
            {
                same_hash.insert(n.clone());
            }
        }
        let mut names: Vec<&String> = before
            .keys()
            .chain(after.keys())
            .collect::<HashSet<_>>()
            .into_iter()
            .filter(|n| before.get(*n) != after.get(*n) || same_hash.contains(*n) || said_otherwise(docs.as_ref(), n, n))
            // A pinned library is one name (its alias): what it brings along changed with it.
            .filter(|n| !n.contains('.') || [&before, &after].iter().zip(&named).any(|(ns, v)| ns.contains_key(*n) && !v.is_library(n)))
            .collect();
        names.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        let said = chained(wrote);
        let renamed = renames(&before, &after, &names, &said);
        let old_names: HashSet<&String> = renamed.values().collect();
        // A name that came or went was written by someone, whether or not a change says so.
        let kept = |n: &String| before.contains_key(n) && after.contains_key(n);
        // Whoever only follows says the same as before. If one doesn't, somebody wrote that, whether
        // or not this knows who. Where the old code is gone, there is only what the changes say.
        let old_name = |n: &str| renamed.get(n).or(said.get(n)).map(String::as_str);
        let follows = |n: &String| {
            let [was, is] = [&named[0], &named[1]].map(|naming| cb.source(naming, n));
            was == is || was.is_empty() || same_but_names(&was, &is, &old_name)
        };
        // Docs come with no change, but someone wrote them as well.
        let is_written = |n: &String| wrote.is_empty() || by.contains_key(n) || !kept(n) || said_otherwise(docs.as_ref(), n, n) || !follows(n);
        let (mut written, follows): (Vec<&String>, Vec<&String>) = names.into_iter().filter(|n| !old_names.contains(n)).partition(|n| is_written(n));
        written.sort_by_key(|n| order.get(*n).copied().unwrap_or(usize::MAX));
        let pages = docs.iter().flat_map(|[was, is]| pages_between(was, is));
        let written = written.into_iter().cloned().chain(pages).collect();
        let follows = follows.into_iter().cloned().collect();
        let bytes = before.bytes() + after.bytes() + by.iter().map(|(n, ids)| n.len() + ids_bytes(ids)).sum::<usize>();
        let docs_bytes = docs.iter().flatten().map(|m| m.names.iter().map(|(n, e)| 2 * (n.len() + e.doc.len()) + 100).sum::<usize>());
        let bytes = bytes + docs_bytes.sum::<usize>();
        let new = Comparison { before, after, docs: docs.map(Arc::new), written, follows, renamed, by, whole: None, key: complete.then(|| key.clone()) };
        if complete {
            cb.remember(&key, Arc::new(new.clone()), bytes);
        }
        Ok(new)
    }

    /// This is only the last part of `whole`: what changed since someone read it. Who reads the
    /// part has then seen all of a definition, so its `seen` is what it is in the whole.
    pub fn part_of(self, whole: Comparison) -> Comparison {
        let key = self.key.as_ref().zip(whole.key.as_ref()).map(|both| hash_of(&json!(both)));
        Comparison { key, whole: Some(Box::new(whole)), ..self }
    }

    /// Is this a name in either version?
    pub fn knows(&self, name: &str) -> bool {
        self.after.contains_key(name) || self.before.contains_key(name)
    }

    /// The digest of a definition's source on both sides, `new` being the later one. `was`: the
    /// version before.
    fn seen(&self, cb: &Codebase, was: &Documented, name: &str, new: Option<&str>) -> String {
        let old_name = self.old_name(name);
        let old = self.before.contains_key(old_name).then(|| cb.documented(was, old_name));
        seen_of(old.as_deref(), new)
    }

    /// Both versions, to print names of them.
    fn printed(&self, cb: &Codebase) -> [Documented<'_>; 2] {
        let docs = self.docs.as_deref();
        [cb.with_its_docs(&self.before, docs.map(|d| &d[0])), cb.with_its_docs(&self.after, docs.map(|d| &d[1]))]
    }

    /// Read the docs of these names, for `printed`.
    async fn read_docs<S: AsRef<str>>(&self, cb: &mut Codebase, names: &[S]) {
        let Some([was, is]) = self.docs.as_deref() else { return };
        let entries = names.iter().map(AsRef::as_ref).flat_map(|n| [was.names.get(self.old_name(n)), is.names.get(n)]);
        cb.preload_docs(entries.flatten().map(|e| e.doc.clone()).collect()).await;
    }

    /// A page or guide on both sides.
    async fn read_page(&self, cb: &mut Codebase, name: &str) -> Result<NameChange> {
        let mut sides = [(None, String::new()), (None, String::new())];
        for (side, (docs, ns)) in sides.iter_mut().zip(self.docs.iter().flat_map(|d| d.iter()).zip([&self.before, &self.after])) {
            if let Some(hash) = page(docs, name) {
                *side = (Some(hash.clone()), page_text(cb, ns, name, hash).await?);
            }
        }
        let [(before, old), (after, new)] = sides;
        let old = before.is_some().then_some(old);
        let new = after.is_some().then_some(new);
        let read = match self.whole.as_deref() {
            Some(w) => match w.docs.as_deref().and_then(|[was, _]| page(was, name)) {
                Some(hash) => Some(page_text(cb, &w.before, name, hash).await?),
                None => None,
            },
            None => old.clone(),
        };
        Ok(NameChange {
            name: name.into(),
            kind: name.split_once(' ').map_or("doc", |(kind, _)| kind).into(),
            before,
            after,
            lines: line_diff(old.as_deref().unwrap_or_default(), new.as_deref().unwrap_or_default()),
            seen: seen_of(read.as_deref(), new.as_deref()),
            ..Default::default()
        })
    }

    /// Does this name differ between the two versions?
    pub fn has(&self, name: &str) -> bool {
        self.written.iter().chain(&self.follows).any(|n| n == name)
    }

    /// These names with their sources compared, and which tests reach each.
    pub async fn read<S: AsRef<str>>(&self, cb: &mut Codebase, names: &[S]) -> Result<Vec<NameChange>> {
        let data = readable(self.data(cb, names.iter().map(|n| n.as_ref())).await)?.unwrap_or_default();
        self.read_with(cb, names, data.uses).await
    }

    /// What the functions among these names do with the program's data, but for those kept for
    /// tests.
    async fn data(&self, cb: &mut Codebase, names: impl Iterator<Item = &str>) -> Result<Compared> {
        let names: Vec<_> = names.filter(|n| !for_tests(n, "") && !is_page(n)).map(|n| (n, self.old_name(n))).collect();
        let changed: Vec<_> = self.written.iter().chain(&self.follows).filter(|n| !is_page(n)).map(|n| (n.as_str(), self.old_name(n))).collect();
        data::compare(cb, &self.before, &self.after, &names, &changed).await
    }

    /// The names that an outline lists, read, and what is new in what all of the code does with
    /// data. It stays in memory too, unless some of it couldn't be read.
    async fn overview(&self, cb: &mut Codebase) -> Result<Arc<Overview>> {
        if let Some(known) = self.known_overview(cb) {
            return Ok(known);
        }
        let some = &self.written[..self.written.len().min(MAX_OUTLINE)];
        // One that nobody edited can do something new with data too: through a library's new version.
        let data = readable(self.data(cb, some.iter().chain(&self.follows).map(String::as_str)).await)?;
        let key = self.key.as_ref().filter(|_| data.is_some());
        let Compared { uses, news } = data.unwrap_or_default();
        let mut names = self.read_with(cb, some, uses).await?;
        mark_alike(&mut names);
        let read = Arc::new(Overview { names, news });
        if let Some(key) = key {
            cb.remember(&overview_of(key), read.clone(), read.bytes());
        }
        Ok(read)
    }

    fn known_overview(&self, cb: &Codebase) -> Option<Arc<Overview>> {
        cb.known(&overview_of(self.key.as_ref()?))
    }

    /// What a name was in the version before.
    fn old_name<'n>(&'n self, name: &'n str) -> &'n str {
        self.renamed.get(name).map_or(name, String::as_str)
    }

    /// The changes that wrote a name, also under the one it had before.
    fn written_by(&self, name: &str) -> impl Iterator<Item = &String> {
        let names = [self.renamed.get(name).map(String::as_str), Some(name)];
        let ids: IndexSet<&String> = names.into_iter().flatten().filter_map(|n| self.by.get(n)).flatten().collect();
        ids.into_iter()
    }

    async fn read_with<S: AsRef<str>>(&self, cb: &mut Codebase, names: &[S], mut data: HashMap<String, [Option<DataUse>; 2]>) -> Result<Vec<NameChange>> {
        let (before, after) = (&self.before, &self.after);
        // Functions only: a type is reached through them.
        let targets: HashSet<String> =
            names.iter().filter_map(|n| after.get(n.as_ref())).filter(|h| matches!(cb.kind_of(h), Some(Kind::Fn | Kind::Impl) | None)).cloned().collect();
        let reaching = readable(cb.tests_reaching(after, &targets).await)?.unwrap_or_default();
        // A review can have thousands of names, so what takes a whole version is done once.
        for ns in [before, after].into_iter().chain(self.whole.as_deref().map(|w| &w.before)) {
            readable(cb.load_ns(ns).await)?;
        }
        self.read_docs(cb, names).await;
        if let Some(w) = self.whole.as_deref() {
            w.read_docs(cb, names).await;
        }
        let mut pages = HashMap::new();
        for n in names.iter().map(AsRef::as_ref).filter(|n| is_page(n)) {
            pages.insert(n, self.read_page(cb, n).await?);
        }
        let cb = &*cb;
        let [was, is] = self.printed(cb);
        let whole = self.whole.as_deref().map(|w| (w, cb.with_its_docs(&w.before, w.docs.as_deref().map(|d| &d[0]))));
        let follows: HashSet<&String> = self.follows.iter().collect();
        let mut out = vec![];
        for name in names.iter().map(|n| n.as_ref().to_string()) {
            if let Some(page) = pages.remove(name.as_str()) {
                out.push(page);
                continue;
            }
            let from = self.renamed.get(&name).cloned();
            let old_name = from.as_ref().unwrap_or(&name);
            let (b, a) = (before.get(old_name).cloned(), after.get(&name).cloned());
            let (old, new) = (cb.documented(&was, old_name), cb.documented(&is, &name));
            let kind = kind_name(a.as_deref().or(b.as_deref()).and_then(|h| cb.kind_of(h)));
            let facts = (cb.term_facts(&was.naming, old_name), cb.term_facts(&is.naming, &name));
            // Its type, when it changed (both versions are functions).
            let sig = match &facts {
                (Some((x, _)), Some((y, _))) if x != y => line_diff(x, y),
                _ => vec![],
            };
            let effs = |f: Option<(String, Vec<String>)>| f.map(|x| x.1).unwrap_or_default();
            let (ew, ei) = (effs(facts.0), effs(facts.1));
            // A library brings names by the hundred, so it shows which version it is, and what came
            // and went with it.
            let lib = |h: &Option<String>| h.as_deref().and_then(|h| cb.try_def(h)).and_then(|d| if let Def::Lib(l) = &*d { Some(l.clone()) } else { None });
            let lines = match (lib(&b), lib(&a)) {
                (None, None) => line_diff(&old, &new),
                (x, y) => {
                    let shown = |name: &str, one: Option<&LibDef>, other: Option<&LibDef>, text: &str| one.map_or(text.into(), |l| print_pin(name, l, other));
                    line_diff(&shown(old_name, x.as_deref(), y.as_deref(), &old), &shown(&name, y.as_deref(), x.as_deref(), &new))
                }
            };
            let same = from.is_none() && b.is_some() && a.is_some() && sig.is_empty() && old == new;
            let is_now = a.is_some().then_some(new.as_str());
            let seen = match &whole {
                Some((w, was)) => w.seen(cb, was, &name, is_now),
                None => seen_of(b.is_some().then_some(old.as_str()), is_now),
            };
            let tested_by = a.as_ref().filter(|_| kind != "test").and_then(|h| reaching.get(h)).cloned().unwrap_or_default();
            let by = self.written_by(&name).cloned().collect();
            let [data_was, data] = data.remove(&name).unwrap_or_default();
            out.push(NameChange {
                renamed_from: from,
                kind: kind.into(),
                for_tests: for_tests(&name, kind),
                before: b,
                after: a,
                derived: same || follows.contains(&name),
                by,
                lines,
                sig,
                effects_added: ei.iter().filter(|e| !ew.contains(e)).cloned().collect(),
                effects_removed: ew.iter().filter(|e| !ei.contains(e)).cloned().collect(),
                data,
                data_was,
                tested_by,
                seen,
                like: None,
                name,
            });
        }
        Ok(out)
    }

    /// Every name the changes wrote, in the order a review shows them (`Overview::shown`), with what
    /// to know about each. They carry their code as long as it fits in `room` rows; one too long for
    /// what is left goes without. `width`: how many characters a row holds, when lines wrap where
    /// they are shown. `change`: only the names that this change wrote.
    pub async fn outline(&self, cb: &mut Codebase, room: usize, width: Option<usize>, change: Option<&str>) -> Result<Outline> {
        let read = self.overview(cb).await?;
        let mut left = room;
        let entry = |(n, spot): (&NameChange, Spot)| {
            let mut x = Entry { like: n.like.clone(), spot: Some(spot), ..Entry::of(n, width) };
            if x.rows <= left {
                left -= x.rows;
                x.code = Some(self.code(n));
            }
            x
        };
        let names = read.shown(change).into_iter().map(entry).collect();
        let more = &self.written[read.names.len()..];
        let data = read.news.clone();
        if let Some(c) = change {
            let all = read.names.iter().filter(|n| !n.derived).count() + more.len();
            let more_names = more.iter().filter(|n| self.written_by(n).any(|id| id == c)).count();
            return Ok(Outline { names, more_names, data, all: Some(all), ..Outline::default() });
        }
        let same = read.names.iter().filter(|n| n.derived).map(|n| &n.name);
        let mut follows: Vec<String> = self.follows.iter().chain(same).cloned().collect();
        follows.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(Outline { names, follows, more_names: more.len(), data, ..Outline::default() })
    }

    /// Where the review shows each name of its outline. `change`: in the review of what this change
    /// wrote; the names it didn't write have their place in the review of all (`whole`).
    pub async fn places(&self, cb: &mut Codebase, change: Option<&str>) -> Result<HashMap<String, Spot>> {
        let read = self.overview(cb).await?;
        let named = |(n, spot): (&NameChange, Spot)| (n.name.clone(), spot);
        let mut places: HashMap<String, Spot> = read.shown(None).into_iter().map(named).collect();
        if change.is_some() {
            places.values_mut().for_each(|s| s.whole = true);
            places.extend(read.shown(change).into_iter().map(named));
        }
        Ok(places)
    }

    /// These names with their code; ones that don't differ are left out.
    pub async fn entries(&self, cb: &mut Codebase, names: &[&str]) -> Result<Vec<Entry>> {
        let names: Vec<&str> = names.iter().copied().filter(|n| self.has(n)).collect();
        // Whoever opens one of them has the outline, so most were read for that.
        let overview = self.known_overview(cb);
        let mut read: HashMap<&str, &NameChange> = overview.iter().flat_map(|o| &o.names).map(|n| (n.name.as_str(), n)).collect();
        let others: Vec<&str> = names.iter().copied().filter(|n| !read.contains_key(n)).collect();
        let others = if others.is_empty() { vec![] } else { self.read(cb, &others).await? };
        read.extend(others.iter().map(|n| (n.name.as_str(), n)));
        let entry = |n: &NameChange| {
            let tested_by = n.tested_by.names().take(MAX_TESTS).map(str::to_string).collect();
            Entry { code: Some(self.code(n)), tested_by, ..Entry::of(n, None) }
        };
        Ok(names.iter().filter_map(|n| read.get(n)).map(|n| entry(n)).collect())
    }

    /// A name's lines as shown: numbered, marked, and folded where nothing changed.
    fn code(&self, n: &NameChange) -> Vec<Stretch> {
        let side = |keep: &str, ns: &NsMap| {
            let text: Vec<&str> = n.lines.iter().filter(|l| l.op == " " || l.op == keep).map(|l| l.text.as_str()).collect();
            if is_page(&n.name) && n.kind != "doc" {
                // No code: its lines are as they were written.
                return text.iter().map(|t| vec![Piece { t: t.to_string(), c: None }]).collect();
            }
            let known = |x: &str| if ns.contains_key(x) { Some(Mark::Name) } else { is_builtin(x).then_some(Mark::Builtin) };
            marked(&text.join("\n"), &known)
        };
        stretches(&n.lines, side("-", &self.before), side("+", &self.after))
    }
}

/// The key of a comparison's overview, by that of the comparison.
fn overview_of(key: &str) -> String {
    format!("overview of {key}")
}

/// What an outline is made of.
struct Overview {
    /// The first names that the changes wrote.
    names: Vec<NameChange>,
    /// What the code of all of them does with the program's data that it did not do before.
    news: News,
}

/// Where a review that has a section for each definition shows a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Spot {
    /// The number of its section, from 0.
    pub section: usize,
    /// The name whose section it is, when that is another one: their edits are the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub under: Option<String>,
    /// It is in the review of all changes, not in that of the one that was asked for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

impl Overview {
    /// The names that differ, in the order a review shows them, and where: the code under its
    /// namespaces, each where its first name comes up, then pages and guides, then the tests. Names
    /// with the same edit share the section of the first. `change`: only the names that this change
    /// wrote.
    fn shown(&self, change: Option<&str>) -> Vec<(&NameChange, Spot)> {
        let wrote = |n: &&NameChange| !n.derived && change.is_none_or(|c| n.by.iter().any(|id| id == c));
        let mut names: Vec<&NameChange> = self.names.iter().filter(wrote).collect();
        let mut spaces: HashMap<&str, usize> = HashMap::new();
        for n in names.iter().filter(|n| !n.for_tests && !is_page(&n.name)) {
            let next = spaces.len();
            spaces.entry(namespace(&n.name)).or_insert(next);
        }
        names.sort_by_key(|n| match spaces.get(namespace(&n.name)) {
            _ if n.for_tests => (2, 0),
            Some(space) if !is_page(&n.name) => (0, *space),
            _ => (1, 0),
        });
        let mut sections = 0;
        let mut first: HashMap<&str, (usize, &str)> = HashMap::new();
        names
            .into_iter()
            .map(|n| {
                let shared = n.like.as_deref().and_then(|l| first.get(l));
                if let Some((section, under)) = shared {
                    return (n, Spot { section: *section, under: Some(under.to_string()), whole: false });
                }
                if let Some(l) = &n.like {
                    first.insert(l, (sections, &n.name));
                }
                sections += 1;
                (n, Spot { section: sections - 1, under: None, whole: false })
            })
            .collect()
    }

    /// About how much memory it takes.
    fn bytes(&self) -> usize {
        let line = |l: &Line| 80 + l.text.len() + l.parts.iter().map(|p| 32 + p.text.len()).sum::<usize>();
        self.names.iter().map(|n| 1_000 + ids_bytes(&n.by) + n.lines.iter().chain(&n.sig).map(line).sum::<usize>()).sum()
    }
}

/// About how much memory a list of ids takes.
fn ids_bytes(ids: &[String]) -> usize {
    ids.iter().map(|id| 24 + id.len()).sum()
}

/// Every name between two versions, as a review lists them.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outline {
    /// The names the changes wrote, in the order a review shows them.
    pub names: Vec<Entry>,
    /// Names that read the same and only use new versions.
    pub follows: Vec<String>,
    /// Written names left out past MAX_OUTLINE, or by `fit`.
    pub more_names: usize,
    /// Names left out of `follows` by `fit`.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_follows: usize,
    /// What the code of all of them does with the program's data that it did not do before.
    #[serde(skip_serializing_if = "News::is_empty")]
    pub data: News,
    /// How many names all changes wrote, when these are the ones of one change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<usize>,
}

impl Outline {
    /// Leaves out what `most` bytes of JSON can't hold. The names come first, those past the limit
    /// are only counted; followers get at most a tenth; code gets what is left, and a name whose
    /// code doesn't fit goes without, like the ones past an outline's `room`.
    pub fn fit(&mut self, most: usize) {
        let most = most.saturating_sub(json_size(&self.data));
        let mut some = most / 10;
        let all = self.follows.len();
        let kept = self.follows.iter().take_while(|n| take(&mut some, json_size(n))).count();
        self.follows.truncate(kept);
        self.more_follows += all - kept;
        let mut left = most - (most / 10 - some);
        let codes: Vec<_> = self.names.iter_mut().map(|n| n.code.take()).collect();
        let kept = self.names.iter().take_while(|n| take(&mut left, json_size(n))).count();
        self.names.truncate(kept);
        self.more_names += codes.len() - kept;
        for (n, code) in self.names.iter_mut().zip(codes) {
            n.code = code.filter(|c| take(&mut left, json_size(c)));
        }
    }
}

fn names_of<S: Serializer>(tests: &Tests, to: S) -> std::result::Result<S::Ok, S::Error> {
    to.collect_seq(tests.names())
}

/// Bytes a value takes in a JSON list.
pub fn json_size<T: Serialize + ?Sized>(v: &T) -> usize {
    serde_json::to_vec(v).map_or(0, |b| b.len() + 1)
}

/// Takes `n` from what is left, if there is that much.
fn take(left: &mut usize, n: usize) -> bool {
    let fits = n <= *left;
    *left -= if fits { n } else { 0 };
    fits
}

pub(crate) fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One name of an outline: what to know about it, and its code when it was asked for.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub kind: String,
    pub for_tests: bool,
    pub by: Vec<String>,
    /// Lines added and removed, and how many rows its code takes: a line each (or as many as it
    /// wraps to), and one for each stretch folded away. A page can leave room for code it doesn't
    /// have yet.
    pub added: usize,
    pub removed: usize,
    pub rows: usize,
    /// What someone who read this diff has seen: the same as long as both sources read the same.
    pub seen: String,
    /// The same on names whose edits are the same (`foo` became `bar` in each), when several are.
    #[serde(skip)]
    pub like: Option<String>,
    /// Where the review of the whole outline shows it (None for names asked for alone).
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub spot: Option<Spot>,
    /// A function whose type changed.
    pub new_type: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_added: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_removed: Vec<String>,
    /// What a function may do with the program's data, and what it could in the version before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<DataUse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_was: Option<DataUse>,
    /// How many tests reach it (None: nothing a test could reach by itself, such as a type), and,
    /// for one name asked for alone, which.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tested_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<Vec<Stretch>>,
}

impl Entry {
    fn of(n: &NameChange, width: Option<usize>) -> Entry {
        let count = |op: &str| n.lines.iter().filter(|l| l.op == op).count();
        // The code of one whose docs alone changed is as well tested as it was.
        let code_fn = n.kind == "fn" && !n.for_tests && n.after.is_some() && !n.docs_alone();
        Entry {
            name: n.name.clone(),
            renamed_from: n.renamed_from.clone(),
            before: n.before.clone(),
            after: n.after.clone(),
            kind: n.kind.clone(),
            for_tests: n.for_tests,
            by: n.by.clone(),
            added: count("+"),
            removed: count("-"),
            rows: rows(&n.lines, width),
            seen: n.seen.clone(),
            like: None,
            spot: None,
            new_type: !n.sig.is_empty(),
            effects_added: n.effects_added.clone(),
            effects_removed: n.effects_removed.clone(),
            data: n.data.clone(),
            data_was: n.data_was.clone(),
            tests: code_fn.then_some(n.tested_by.len()),
            tested_by: vec![],
            code: None,
        }
    }
}

/// A run of lines shown, or folded away because nothing near them changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stretch {
    pub folded: bool,
    pub lines: Vec<Shown>,
    /// Lines left out here (a very long fold, or the end of a very long definition).
    pub more: usize,
}

/// A line as shown: `op` " " kept, "-" removed, "+" added; its number before and after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    pub op: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b: Option<usize>,
    pub s: Vec<Bit>,
}

/// Some characters of a shown line: what they are (`shadow_lang::mark`), and whether they
/// changed on a line that rewrites another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bit {
    pub t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<Mark>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub x: bool,
}

/// Which lines are near a change; the first one too, as it says what the rest belongs to.
fn near(lines: &[Line]) -> Vec<bool> {
    let mut out = vec![false; lines.len()];
    for (i, _) in lines.iter().enumerate().filter(|(_, l)| l.op != " ") {
        out[0] = true;
        for x in &mut out[i.saturating_sub(CONTEXT)..(i + CONTEXT + 1).min(lines.len())] {
            *x = true;
        }
    }
    out
}

/// Runs of lines, shown or folded: `(folded, start, end)`. A run too short to be worth folding shows.
pub(crate) fn runs(lines: &[Line]) -> Vec<(bool, usize, usize)> {
    let near = near(lines);
    let mut out: Vec<(bool, usize, usize)> = vec![];
    let mut i = 0;
    while i < lines.len() {
        let j = (i..lines.len()).find(|j| near[*j] != near[i]).unwrap_or(lines.len());
        let folded = !near[i] && j - i > CONTEXT;
        match out.last_mut() {
            Some(l) if l.0 == folded => l.2 = j,
            _ => out.push((folded, i, j)),
        }
        i = j;
    }
    out
}

/// Rows a definition's code takes: its shown lines, up to MAX_SHOWN, and one for each fold.
fn rows(lines: &[Line], width: Option<usize>) -> usize {
    let runs = runs(lines);
    let folds = runs.iter().filter(|r| r.0).count();
    let shown: Vec<&Line> = runs.iter().filter(|r| !r.0).flat_map(|r| &lines[r.1..r.2]).collect();
    let high = |l: &&Line| width.map_or(1, |w| l.text.chars().count().div_ceil(w).max(1));
    folds + shown.iter().take(MAX_SHOWN).map(high).sum::<usize>() + usize::from(shown.len() > MAX_SHOWN)
}

/// Lines as shown, with the marked pieces of those that each version has: numbered, and folded
/// where nothing changed.
pub(crate) fn stretches(lines: &[Line], old: Vec<Vec<Piece>>, new: Vec<Vec<Piece>>) -> Vec<Stretch> {
    let (mut a, mut b) = (0, 0);
    let mut all = Vec::with_capacity(lines.len());
    for l in lines {
        let (was, is) = (l.op != "+", l.op != "-");
        a += was as usize;
        b += is as usize;
        let pieces = if is { new.get(b - 1) } else { old.get(a - 1) };
        all.push(Shown { op: l.op.clone(), a: was.then_some(a), b: is.then_some(b), s: bits(pieces.map(Vec::as_slice).unwrap_or_default(), l) });
    }
    let mut room = MAX_SHOWN;
    let mut out = vec![];
    for (folded, i, j) in runs(lines) {
        let keep = if folded { if j - i > MAX_FOLD { 0 } else { j - i } } else { (j - i).min(room) };
        if !folded {
            room -= keep;
        }
        out.push(Stretch { folded, lines: all[i..i + keep].to_vec(), more: j - i - keep });
    }
    out
}

/// A line's marked pieces cut again at the edges of what changed on it, so both show.
pub(crate) fn bits(pieces: &[Piece], l: &Line) -> Vec<Bit> {
    if pieces.iter().map(|p| p.t.len()).sum::<usize>() != l.text.len() {
        return vec![Bit { t: l.text.clone(), c: None, x: false }];
    }
    // The changed stretches of the line, in bytes.
    let mut changed: Vec<(usize, usize)> = vec![];
    let mut at = 0;
    for p in &l.parts {
        if p.changed {
            changed.push((at, at + p.text.len()));
        }
        at += p.text.len();
    }
    let mut out = vec![];
    let mut at = 0;
    for p in pieces {
        let end = at + p.t.len();
        let mut from = at;
        while from < end {
            let inside = changed.iter().find(|(s, e)| *s <= from && from < *e);
            let to = match inside {
                Some((_, e)) => (*e).min(end),
                None => changed.iter().map(|(s, _)| *s).filter(|s| *s > from).min().unwrap_or(end).min(end),
            };
            // Only at a character's edge: the words of a diff and the pieces of a mark both end there.
            let Some(t) = l.text.get(from..to) else { return vec![Bit { t: l.text.clone(), c: None, x: false }] };
            out.push(Bit { t: t.into(), c: p.c, x: inside.is_some() });
            from = to;
        }
        at = end;
    }
    out
}

/// Whether an entry is a page (`doc todos`), a guide (`guide intro`) or the `library name`: no
/// definition's name has a space.
pub fn is_page(name: &str) -> bool {
    name.contains(' ')
}

/// The hash of a page or guide, or the library's name.
pub fn page<'a>(docs: &'a DocMap, name: &str) -> Option<&'a String> {
    if name == LIBRARY {
        return docs.lib.as_ref();
    }
    match name.split_once(' ')? {
        ("doc", n) => docs.pages.get(n),
        ("guide", README) => docs.readme.as_ref(),
        ("guide", n) => docs.guides.get(n),
        _ => None,
    }
}

/// A page as a file has it, the Markdown of a guide, or the library's name, with what nobody sees
/// in it written out.
pub async fn page_text(cb: &mut Codebase, ns: &NsMap, name: &str, hash: &str) -> Result<String> {
    if name == LIBRARY {
        return Ok(plain(hash).into());
    }
    let (kind, called) = name.split_once(' ').unwrap_or(("doc", name));
    let text = cb.page_source(ns, called, hash).await?;
    Ok(if kind == "doc" { format!("{}\n{name}", shadow_docs::comment_lines(&text, "")) } else { plain(&text).into() })
}

/// The pages and guides that differ, by name, and `library name`.
fn pages_between(was: &DocMap, is: &DocMap) -> Vec<String> {
    let all = |m: &DocMap| {
        let library = m.lib.iter().map(|_| LIBRARY.to_string());
        let readme = m.readme.iter().map(|_| format!("guide {README}"));
        let guides = m.guides.keys().map(|n| format!("guide {n}"));
        library.chain(m.pages.keys().map(|n| format!("doc {n}"))).chain(readme).chain(guides).collect::<IndexSet<_>>()
    };
    let names: IndexSet<String> = all(was).into_iter().chain(all(is)).collect();
    names.into_iter().filter(|n| page(was, n) != page(is, n)).collect()
}

/// What the second of two doc maps says otherwise, as the result of an edit names it: names, `pub
/// <name>`, `private <name>`, `doc <page>`, `guide <name>`, `README` and `library name`.
pub fn docs_between(was: &DocMap, is: &DocMap) -> Vec<String> {
    let doc = |m: &DocMap, n: &str| m.names.get(n).map(|e| e.doc.clone());
    let named: IndexSet<&String> = was.names.keys().chain(is.names.keys()).collect();
    let named = named.into_iter().filter(|n| doc(was, n) != doc(is, n)).cloned();
    let shown = is.public.difference(&was.public).map(|n| format!("pub {n}")).chain(was.public.difference(&is.public).map(|n| format!("private {n}")));
    let readme = format!("guide {README}");
    let pages = pages_between(was, is).into_iter().map(|n| if n == readme { README.into() } else { n });
    named.chain(shown).chain(pages).collect()
}

/// Do the docs of a name say something else, or is it `pub` in only one of the two versions?
fn said_otherwise(docs: Option<&[DocMap; 2]>, old: &str, new: &str) -> bool {
    let Some([was, is]) = docs else { return false };
    let doc = |m: &DocMap, n: &str| m.names.get(n).map(|e| e.doc.clone());
    doc(was, old) != doc(is, new) || was.public.contains(old) != is.public.contains(new)
}

/// What someone has seen who read a definition's source before and after a change.
fn seen_of(before: Option<&str>, after: Option<&str>) -> String {
    digest(&hash_of(&json!([before, after])))
}

/// The first 32 characters of a hash's body: enough that nobody can write two edits which have the
/// same.
fn digest(hash: &str) -> String {
    let body = shadow_core::hash::split_hash(hash).map_or(hash, |(_, h)| h);
    body.chars().take(32).collect()
}

/// Says which names share an edit, when several do.
fn mark_alike(names: &mut [NameChange]) {
    let edits: Vec<Option<String>> = names.iter().map(|n| if n.derived { None } else { edit_of(n) }).collect();
    let mut count: HashMap<&String, usize> = HashMap::new();
    for e in edits.iter().flatten() {
        *count.entry(e).or_default() += 1;
    }
    let shared: HashSet<String> = count.into_iter().filter(|(_, c)| *c >= ALIKE).map(|(e, _)| e.clone()).collect();
    for (n, e) in names.iter_mut().zip(edits) {
        n.like = e.filter(|e| shared.contains(e));
    }
}

/// `chat.room` of `chat.room.join`; nothing for a name in no namespace.
fn namespace(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(space, _)| space)
}

/// What an edit did apart from where: the words removed and added, each once. None for a name
/// that is new, gone or renamed, and for an edit too big to call the same as another.
fn edit_of(n: &NameChange) -> Option<String> {
    if n.before.is_none() || n.after.is_none() || n.renamed_from.is_some() {
        return None;
    }
    let mut words: Vec<(&str, String)> = vec![];
    for l in n.lines.iter().filter(|l| l.op != " ") {
        if l.parts.is_empty() {
            words.push((&l.op, l.text.trim().into()));
        } else {
            words.extend(l.parts.iter().filter(|p| p.changed).map(|p| (l.op.as_str(), p.text.trim().to_string())));
        }
    }
    words.sort();
    words.dedup();
    (!words.is_empty() && words.len() <= 12).then(|| digest(&hash_of(&json!(words))))
}

/// The new names that changes gave, each with the one that it was first. Renames chain: a -> b, then
/// b -> c is a -> c.
fn chained(wrote: &[Wrote]) -> HashMap<String, String> {
    let mut renamed: HashMap<String, String> = HashMap::new();
    for (from, to) in wrote.iter().flat_map(|w| &w.renames) {
        let first = renamed.remove(from).unwrap_or_else(|| from.clone());
        renamed.insert(to.clone(), first);
    }
    renamed
}

/// A name that a change renamed (`said`), or that went away while another came with the same hash,
/// shows as one entry, under its new name.
fn renames(before: &NsMap, after: &NsMap, names: &[&String], said: &HashMap<String, String>) -> HashMap<String, String> {
    let mut renamed = said.clone();
    renamed.retain(|to, from| !before.contains_key(to) && after.contains_key(to) && before.contains_key(from) && !after.contains_key(from));
    let taken: HashSet<String> = renamed.values().cloned().collect();
    let mut gone: HashMap<&String, Vec<&String>> = HashMap::new();
    for n in names.iter().filter(|n| !after.contains_key(**n) && !taken.contains(**n)) {
        if let Some(h) = before.get(*n) {
            gone.entry(h).or_default().push(n);
        }
    }
    for n in names.iter().filter(|n| !before.contains_key(**n)) {
        if !renamed.contains_key(*n)
            && let Some(old) = after.get(*n).and_then(|h| gone.get_mut(h)).and_then(|v| (!v.is_empty()).then(|| v.remove(0)))
        {
            renamed.insert((*n).clone(), old.clone());
        }
    }
    renamed
}

/// Name segments that mark a definition kept for tests (`board.fixture.issue`, `tests.seed`).
const TEST_SEGMENTS: [&str; 7] = ["test", "tests", "testing", "fixture", "fixtures", "mock", "mocks"];

/// Is a definition part of the tests rather than the code: a test, or named under a segment
/// such as `fixture` or `tests` (a review shows these apart, as tests).
pub fn for_tests(name: &str, kind: &str) -> bool {
    kind == "test" || name.split('.').any(|s| TEST_SEGMENTS.iter().any(|t| s.eq_ignore_ascii_case(t)))
}

fn kind_name(k: Option<Kind>) -> &'static str {
    match k {
        Some(Kind::Test) => "test",
        Some(Kind::Type) => "type",
        Some(Kind::Table) => "table",
        Some(Kind::Lib) => "lib",
        Some(Kind::Fn | Kind::Impl) | None => "fn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_codebase::EditRequest;
    use shadow_store::MemoryStore;

    /// Every part of a review's page asks for the comparison again.
    #[tokio::test]
    async fn the_code_of_a_review_is_read_once() {
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        let mut versions = vec![];
        for price in 5..8 {
            let source = Some(format!("fn price(): Int {{ {price} }}"));
            let e = EditRequest { source, author: "human:ada".into(), intent: "Price it".into(), ..Default::default() };
            let made = cb.edit("main", &e).await.unwrap().result;
            versions.push(cb.get_ns(&made).await.unwrap());
        }
        let wrote = |id: &str| [Wrote { id: id.into(), names: vec!["price".into()], ..Default::default() }];
        let read = async |cb: &mut Codebase, from: usize, to: usize, by: &str| {
            let c = Comparison::new(cb, versions[from].clone(), versions[to].clone(), &wrote(by)).await.unwrap();
            c.overview(cb).await.unwrap()
        };
        let first = read(&mut cb, 0, 1, "a").await;
        assert!(Arc::ptr_eq(&first, &read(&mut cb, 0, 1, "a").await));
        // Not once the target or the branch has moved, nor for other changes that do the same.
        for (from, to, by) in [(2, 1, "a"), (0, 2, "a"), (1, 0, "a"), (0, 1, "b")] {
            assert!(!Arc::ptr_eq(&first, &read(&mut cb, from, to, by).await));
        }
        // What changed since a revision is another review than the whole.
        let part = async |cb: &mut Codebase, was: usize| {
            let whole = Comparison::new(cb, versions[was].clone(), versions[1].clone(), &wrote("a")).await.unwrap();
            let since = Comparison::new(cb, versions[2].clone(), versions[1].clone(), &wrote("a")).await.unwrap().part_of(whole);
            since.overview(cb).await.unwrap()
        };
        let since = part(&mut cb, 0).await;
        assert!(Arc::ptr_eq(&since, &part(&mut cb, 0).await));
        assert!(!Arc::ptr_eq(&since, &read(&mut cb, 2, 1, "a").await) && !Arc::ptr_eq(&since, &part(&mut cb, 2).await));
    }
}
