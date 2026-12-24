//! What a merge brings besides code. A branch's docs, its pages and guides, and which of its names
//! are `pub` stand beside its code (`docs`), so no change has them. A merge compares what the two
//! branches say with what both said when they parted, which a branch's docs pointer remembers
//! (`DocsPtr::since`): what only one of them changed since then is as that one has it, and of what
//! both changed, the version that comes in wins, as whoever merges it has read that one.

use crate::changes::Preview;
use crate::docs::{Agreed, BuiltDocs, DOCS_REF, DocEntry, DocMap, DocsPtr, LIBRARY, README};
use crate::edit::EditResult;
use crate::{CbResult, Codebase, NsMap, PatchOp, store_err};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Branches that a docs pointer remembers, at most: a branch of a branch of a branch knows a few.
const REMEMBERED: usize = 8;

/// Doc maps that a branch can have from others: of those, of `main` and of the one it is from.
const GIVEN: usize = REMEMBERED + 2;

/// What a branch has for another one besides its code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsOffer {
    /// Its doc map.
    pub map: String,
    /// The version of its code that this is beside.
    pub ns: String,
    /// The doc map that both had when they parted. An older version of Shadowlang doesn't note it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// The doc maps that it began with from other branches: what it still says as they did isn't
    /// its own word, and gives way to a newer one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given: Vec<String>,
}

/// The docs of a branch before and after something came to it.
#[derive(Debug, Clone, Default)]
pub struct DocsMove {
    pub before: DocMap,
    pub after: DocMap,
    /// What is said otherwise: names, `pub <name>`, `private <name>`, `doc <page>`,
    /// `guide <name>`, `README` and `library name`.
    pub changed: Vec<String>,
}

/// What a merge calls the names of before, where that is something else: each with the new one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NewNames {
    /// The ones of the branch it goes to.
    pub(crate) mine: Vec<(String, String)>,
    /// The ones of the branch that comes.
    pub(crate) theirs: Vec<(String, String)>,
    /// The ones that both had when they parted.
    pub(crate) since: Vec<(String, String)>,
    /// What each change that came wrote under another name than the one it has: by what the change
    /// called it, all names that it has. Whoever gave it one of these didn't know of the change.
    pub(crate) wrote: HashMap<String, IndexMap<String, Vec<String>>>,
}

impl NewNames {
    /// The names of what changes that came wrote under other ones.
    pub(crate) fn wrote(&self) -> impl Iterator<Item = &String> {
        self.wrote.values().flat_map(IndexMap::values).flatten()
    }
}

/// What a branch is once something came to it: its names, how it got there, and what the names of
/// before are called now.
type Moved<'a> = (&'a NsMap, &'a [PatchOp], &'a NewNames);

/// Docs by the names that what they are about has now.
fn renamed(m: &mut DocMap, names: &[(String, String)]) {
    let docs: Vec<_> = names.iter().map(|(was, is)| (is, m.names.remove(was))).collect();
    let public: Vec<_> = names.iter().map(|(was, is)| (is, m.public.remove(was))).collect();
    m.names.extend(docs.into_iter().filter_map(|(is, doc)| Some((is.clone(), doc?))));
    m.public.extend(public.into_iter().filter(|(_, there)| *there).map(|(is, _)| is.clone()));
}

/// An offer, read for one version of the code that it comes to.
struct Theirs {
    map: DocMap,
    since: Option<DocMap>,
    given: Vec<DocMap>,
    /// The names whose doc describes the code as it is now, each with that code.
    fits: HashMap<String, String>,
}

/// What a branch remembers of others, once it and `from` have `now` in common.
pub(crate) fn remembered(known: &BTreeMap<String, Agreed>, from: &str, now: Agreed) -> BTreeMap<String, Agreed> {
    let others = known.iter().filter(|(b, _)| *b != "main" && *b != from).take(REMEMBERED);
    let mut out: BTreeMap<String, Agreed> = known.get_key_value("main").into_iter().chain(others).map(|(b, s)| (b.clone(), s.clone())).collect();
    out.insert(from.into(), now);
    out
}

/// Whether what comes in is what holds from now on. `since`: what both had when they parted; where
/// nobody knows, only what is missing here is taken, and what comes with code (`with_code`).
/// `given`: whether the branch has it from another one.
fn comes<T: PartialEq + ?Sized>(mine: Option<&T>, theirs: Option<&T>, since: Option<Option<&T>>, given: bool, with_code: bool) -> bool {
    match since {
        Some(before) => theirs != before && (mine == before || !given),
        None => theirs.is_some() && (mine.is_none() || with_code),
    }
}

/// The same for all of a kind: what there is of it then.
fn all_of(mine: &DocMap, theirs: &Theirs, since: Option<&DocMap>, kind: fn(&DocMap) -> &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let (here, there) = (kind(mine), kind(&theirs.map));
    let keys: BTreeSet<&String> = here.keys().chain(there.keys()).collect();
    let mut out = BTreeMap::new();
    for k in keys {
        let given = theirs.given.iter().any(|g| kind(g).get(k) == there.get(k));
        let new = comes(here.get(k), there.get(k), since.map(|s| kind(s).get(k)), given, false);
        out.extend(if new { there.get(k) } else { here.get(k) }.map(|h| (k.clone(), h.clone())));
    }
    out
}

/// A merge logs a renamed definition as one that went and one that came.
fn with_renames(ops: &[PatchOp]) -> Vec<PatchOp> {
    let mut came: HashMap<&str, Vec<&str>> = HashMap::new();
    for op in ops {
        if let PatchOp::Add { name, hash } = op {
            came.entry(hash).or_default().push(name);
        }
    }
    let renamed = |op: &PatchOp| match op {
        PatchOp::Delete { name, hash } => match came.get(hash.as_str()).map(Vec::as_slice) {
            Some([to]) => PatchOp::Rename { from: name.clone(), to: (*to).into(), hash: hash.clone() },
            _ => op.clone(),
        },
        _ => op.clone(),
    };
    ops.iter().map(renamed).collect()
}

impl Codebase {
    /// What branch `from` has for `into` besides its code. None: it has no docs.
    pub async fn docs_offer(&self, from: &str, into: &str) -> CbResult<Option<DocsOffer>> {
        let Some((ptr, _)) = self.docs_ptr(from).await? else { return Ok(None) };
        let other = self.docs_ptr(into).await?.map(|(p, _)| p.since).unwrap_or_default();
        // Two branches of a third one parted when the first of them was made.
        let third = |main: bool| {
            let both = ptr.since.iter().filter(|(b, _)| (*b == "main") == main).filter_map(|(b, s)| Some([s, other.get(b)?])).next()?;
            both.into_iter().min_by_key(|s| s.seq)
        };
        let since = ptr.since.get(into).or_else(|| other.get(from)).or_else(|| third(false)).or_else(|| third(true)).map(|s| s.map.clone());
        let given: BTreeSet<&String> = ptr.since.values().map(|s| &s.map).filter(|m| Some(*m) != since.as_ref()).collect();
        let given = given.into_iter().cloned().collect();
        Ok(Some(DocsOffer { map: ptr.map, ns: self.ns_hash_of(from).await?, since, given }))
    }

    /// What a merge of `from` would change in the docs of `into` if it had all of its code already.
    pub async fn docs_alone(&mut self, from: &str, into: &str) -> CbResult<Vec<String>> {
        let Some(offer) = self.docs_offer(from, into).await?.filter(|o| o.since.as_ref() != Some(&o.map)) else { return Ok(vec![]) };
        let ns = self.get_ns(&self.ns_hash_of(into).await?).await?;
        let names = self.names_since([from, into], &offer).await?;
        Ok(self.docs_after(into, Some(&offer), (&ns, &[], &names)).await?.changed)
    }

    /// The new names of what an offer has docs of, for the branch `into` that has all changes of
    /// `from` already.
    pub(crate) async fn names_since(&mut self, [from, into]: [&str; 2], offer: &DocsOffer) -> CbResult<NewNames> {
        let (Some((dst, _)), Some((src, _))) = (self.get_branch(into).await?, self.get_branch(from).await?) else { return Ok(NewNames::default()) };
        let (ns, map) = (self.get_ns(&dst.ns).await?, self.get_doc_map(&offer.map).await?);
        // Only all the changes there are say what became of a name.
        if map.names.keys().chain(&map.public).all(|n| ns.contains_key(n)) {
            return Ok(NewNames::default());
        }
        self.new_names(&dst, &src).await
    }

    /// What an offer of the branch `from` would do to the docs of `into`, with the merge that `p`
    /// shows.
    pub async fn docs_with(&mut self, [from, into]: [&str; 2], offer: Option<&DocsOffer>, p: &Preview) -> CbResult<DocsMove> {
        let names = match offer {
            Some(o) if p.changes.is_empty() => self.names_since([from, into], o).await?,
            _ => p.renamed.clone(),
        };
        self.docs_after(into, offer, (&p.ns, &p.ops(), &names)).await
    }

    async fn theirs(&mut self, offer: &DocsOffer, ns: &NsMap, names: &NewNames) -> CbResult<Theirs> {
        let mut map = self.get_doc_map(&offer.map).await?;
        let mut since = match &offer.since {
            Some(h) => Some(self.get_doc_map(h).await?),
            None => None,
        };
        let mut given = vec![];
        for h in offer.given.iter().take(GIVEN) {
            given.push(self.get_doc_map(h).await?);
        }
        // What a library says of its names comes with its release, and a review leaves them out.
        self.load_pins(ns).await?;
        let naming = self.naming(ns);
        for m in given.iter_mut().chain(&mut since).chain([&mut map]) {
            m.names.retain(|n, _| !naming.is_library(n));
            m.public.retain(|n| !naming.is_library(n));
        }
        let beside = self.get_ns(&offer.ns).await?;
        // Code can be another version here only because what it calls is: its doc still fits.
        let wrote = |n: &str, e: &DocEntry| since.as_ref().is_none_or(|s| s.names.get(n) != Some(e));
        let now: HashMap<&String, &String> = names.theirs.iter().map(|(was, is)| (was, is)).collect();
        let now = |n: &String| now.get(n).map_or_else(|| n.clone(), |is| is.to_string());
        let current = map.names.iter().filter(|(n, e)| wrote(n, e) && e.for_.is_some() && e.for_.as_ref() == beside.get(*n) && ns.contains_key(&now(n)));
        let (same, moved): (Vec<&String>, Vec<&String>) = current.map(|(n, _)| n).partition(|n| ns.get(&now(n)) == beside.get(*n));
        let moved: Vec<String> = moved.into_iter().filter(|n| now(n) == **n).cloned().collect();
        let mut fits: Vec<String> = same.into_iter().map(now).collect();
        if !moved.is_empty() {
            self.load_to_read(&offer.ns, &beside, &moved).await?;
            self.load_ns(ns).await?;
            let (there, here) = (self.naming(&beside), self.naming(ns));
            fits.extend(moved.iter().filter(|n| self.source(&there, n) == self.source(&here, n)).cloned());
        }
        renamed(&mut map, &names.theirs);
        given.iter_mut().chain(&mut since).for_each(|m| renamed(m, &names.since));
        let fits = fits.into_iter().filter_map(|n| ns.get(&n).cloned().map(|h| (n, h))).collect();
        Ok(Theirs { map, since, given, fits })
    }

    /// The docs of a branch with the docs `mine` that moves so once an offer comes
    /// with it, and what that changes (`DocsMove::changed`).
    fn merged(&mut self, mine: &DocMap, theirs: Option<&Theirs>, (ns, ops, names): Moved<'_>) -> CbResult<(DocMap, Vec<String>)> {
        let ops = with_renames(ops);
        let mut now = mine.clone();
        renamed(&mut now, &names.mine);
        let moved = |cb: &mut Codebase, m: &DocMap| cb.next_doc_map(ns, m, &BuiltDocs::default(), &ops);
        let (mut m, saved) = moved(self, &now)?;
        let Some(offer @ Theirs { map, since, given, fits }) = theirs else { return Ok((m, saved.changed)) };
        let since = match since {
            Some(s) => Some(moved(self, s)?.0),
            None => None,
        };
        let mut changed = saved.changed;
        let new: HashSet<&str> = ops.iter().filter_map(|op| if let PatchOp::Add { name, .. } = op { Some(name.as_str()) } else { None }).collect();
        let with_code: HashSet<&str> = ops
            .iter()
            .filter_map(|op| match op {
                PatchOp::Add { name, .. } | PatchOp::Replace { name, .. } | PatchOp::Rename { to: name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();

        let names: BTreeSet<String> = m.names.keys().chain(map.names.keys()).filter(|n| ns.contains_key(*n)).cloned().collect();
        for n in names {
            let (here, there) = (m.names.get(&n), map.names.get(&n));
            let [mine, theirs] = [here, there].map(|e| e.map(|e| &e.doc));
            let before = since.as_ref().map(|s| s.names.get(&n).map(|e| &e.doc));
            let given = given.iter().any(|g| g.names.get(&n).map(|e| &e.doc) == theirs);
            let doc = if comes(mine, theirs, before, given, with_code.contains(n.as_str())) { theirs } else { mine };
            changed.extend((doc != mine).then(|| n.clone()));
            let Some(doc) = doc.cloned() else {
                m.names.remove(&n);
                continue;
            };
            let from_there = there.filter(|e| e.doc == doc);
            let for_ = match from_there.and_then(|_| fits.get(&n)) {
                Some(now) => Some(now.clone()),
                None => here.filter(|e| e.doc == doc).or(from_there).and_then(|e| e.for_.clone()),
            };
            m.names.insert(n, DocEntry { doc, for_ });
        }

        let names: BTreeSet<String> = m.public.iter().chain(&map.public).filter(|n| ns.contains_key(*n)).cloned().collect();
        for n in names {
            let (here, there) = (m.public.contains(&n), map.public.contains(&n));
            let theirs_is_new = match &since {
                Some(s) => there != s.public.contains(&n),
                None => with_code.contains(n.as_str()),
            };
            if theirs_is_new && here != there {
                // One that is new shows as that already.
                changed.extend((!new.contains(n.as_str())).then(|| format!("{} {n}", if there { "pub" } else { "private" })));
                if there {
                    m.public.insert(n)
                } else {
                    m.public.remove(&n)
                };
            }
        }

        let differ = |was: &BTreeMap<String, String>, is: &BTreeMap<String, String>| -> Vec<String> {
            let keys: BTreeSet<&String> = was.keys().chain(is.keys()).collect();
            keys.into_iter().filter(|k| was.get(*k) != is.get(*k)).cloned().collect()
        };
        let pages = all_of(&m, offer, since.as_ref(), |d| &d.pages);
        changed.extend(differ(&m.pages, &pages).iter().map(|n| format!("doc {n}")));
        let guides = all_of(&m, offer, since.as_ref(), |d| &d.guides);
        changed.extend(differ(&m.guides, &guides).iter().map(|n| format!("guide {n}")));
        let only = |of: fn(&DocMap) -> Option<&String>| {
            let given = given.iter().any(|g| of(g) == of(map));
            let new = comes(of(&m), of(map), since.as_ref().map(of), given, false);
            if new { of(map).cloned() } else { of(&m).cloned() }
        };
        let (readme, lib) = (only(|d| d.readme.as_ref()), only(|d| d.lib.as_ref()));
        changed.extend((readme != m.readme).then(|| README.to_string()));
        changed.extend((lib != m.lib).then(|| LIBRARY.to_string()));
        Ok((DocMap { pages, guides, readme, lib, ..m }, changed))
    }

    /// What an offer would do to the docs of the branch `into`, which moves so.
    async fn docs_after(&mut self, into: &str, offer: Option<&DocsOffer>, to: Moved<'_>) -> CbResult<DocsMove> {
        let before = self.doc_map(into).await?;
        let theirs = match offer {
            Some(o) => Some(self.theirs(o, to.0, to.2).await?),
            None => None,
        };
        let (after, changed) = self.merged(&before, theirs.as_ref(), to)?;
        Ok(DocsMove { before, after, changed })
    }

    /// The docs of `into` follow its code, which a merge, a pick or an undo has moved, and take in
    /// what comes along (`offer`). Gives their doc maps before and after.
    pub(crate) async fn merge_docs(&mut self, offer: Option<&DocsOffer>, into: &str, r: &mut EditResult) -> CbResult<[String; 2]> {
        let ns = self.get_ns(&r.result).await?;
        let theirs = match offer {
            Some(o) => Some(self.theirs(o, &ns, &r.renamed).await?),
            None => None,
        };
        let (mut before, mut changed) = (String::new(), vec![]);
        let now = self
            .update_docs(into, &mut |cb, mine| {
                let (m, what) = cb.merged(mine, theirs.as_ref(), (&ns, &r.ops, &r.renamed))?;
                (before, changed) = (mine.hash(), what);
                Ok(m)
            })
            .await?;
        r.noop &= changed.is_empty();
        (r.docs, r.doc_map) = (changed, now.hash());
        Ok([before, r.doc_map.clone()])
    }

    /// `into` has all that `from` said when its doc map was `map`: what either says otherwise from
    /// here on is its own. The branch that knows the other one remembers it, or the one that is not
    /// `main`. Without it, the next merge of the two takes what this one brought once more.
    pub(crate) async fn note_merged(&self, from: &str, into: &str, map: &str) -> CbResult<()> {
        let knows = async |branch: &str, other: &str| -> CbResult<bool> { Ok(self.docs_ptr(branch).await?.is_some_and(|(p, _)| p.since.contains_key(other))) };
        let (branch, other) = if from == "main" || knows(into, from).await? { (into, from) } else { (from, into) };
        let Some((of, _)) = self.docs_ptr(other).await? else { return Ok(()) };
        for _ in 0..5 {
            let Some((ptr, etag)) = self.docs_ptr(branch).await? else { return Ok(()) };
            let now = Agreed { map: map.into(), seq: of.seq };
            if ptr.since.get(other) == Some(&now) {
                return Ok(());
            }
            let next = DocsPtr { since: remembered(&ptr.since, other, now), seq: ptr.seq + 1, ..ptr };
            let body = serde_json::to_string(&next).expect("ptr json");
            if self.store.put_if_match(&format!("{DOCS_REF}{branch}"), &body, Some(&etag)).await.map_err(store_err)?.is_some() {
                return Ok(());
            }
        }
        Ok(())
    }
}
