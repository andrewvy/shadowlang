//! What a branch has that no file of the project does, brought into them.

use super::change::{Became, Change};
use super::compare::{now, renames};
use super::layout::{Joins, Kind, Piece, There, join, text_of};
use super::notes::{At, Notes};
use super::pulled::{Bring, Pulling, Taken};
use super::whole::{Places, Written, pieces};
use super::{File, code_of};
use crate::nav::Result;
use shadow_codebase::docs::README;
use shadow_codebase::{Codebase, DocMap, NsMap};
use shadow_deploy::env::Environments;
use shadow_lang::attributes::impl_name;
use std::collections::{HashMap, HashSet};

/// Definitions, at most, for which it is told who made them.
const TOLD: usize = 60;
/// Versions of a name that are asked for.
const VERSIONS: usize = 40;

/// What is new, besides what went into files that are there.
#[derive(Default)]
pub(super) struct News {
    pub(super) made: Vec<(Written, Vec<Change>)>,
    /// What no file can have yet, told once unless somebody asks for all.
    pub(super) behind: Vec<(String, Vec<String>)>,
    pub(super) left: Vec<String>,
    /// New, and written nowhere: the files have only little of the branch.
    pub(super) out: Vec<String>,
    /// All that such files don't have.
    pub(super) missing: usize,
}

/// A version of a branch, and the keys of what it is made of.
pub(super) struct Version {
    ns: NsMap,
    map: DocMap,
    pub(super) keys: HashSet<String>,
}

impl Version {
    pub(super) async fn read(cb: &mut Codebase, at: &At) -> Result<Version> {
        // The one before its first change has nothing.
        let ns = if at.ns.is_empty() { NsMap::new() } else { cb.get_ns(&at.ns).await? };
        let map = if at.docs.is_empty() { DocMap::default() } else { cb.get_doc_map(&at.docs).await? };
        let own = cb.own_names(&ns).await?;
        // A type says these itself.
        let attributes: HashSet<String> = own.iter().map(|n| impl_name(n)).collect();
        let pages = map.pages.keys().map(|p| format!("doc {p}"));
        let guides = map.readme.iter().map(|_| README).chain(map.guides.keys().map(String::as_str)).map(|g| format!("guide {g}"));
        let keys = own.into_iter().filter(|n| !attributes.contains(n)).chain(pages).chain(guides).collect();
        Ok(Version { ns, map, keys })
    }

    /// The keys that `now` has and this one hadn't, or that were `left` out. What only got another
    /// name isn't new, but where files are that have it, they say what they take of it: `here` are
    /// the names in them.
    fn lacks(&self, now: &Version, left: &[String], here: &HashSet<String>) -> HashSet<String> {
        let renamed: HashSet<String> = renames(&self.ns, &now.ns, left).into_iter().filter(|(was, _)| !here.contains(was)).map(|(_, to)| to).collect();
        now.keys.iter().filter(|k| left.contains(k) || !self.keys.contains(*k) && !renamed.contains(*k)).cloned().collect()
    }
}

/// How much of a version is not `here`, where that is only little of it.
pub(super) async fn missing(cb: &mut Codebase, at: &At, here: &HashSet<String>) -> Result<usize> {
    let v = Version::read(cb, at).await?;
    let missing = v.keys.difference(here).count();
    Ok(if missing > v.keys.len() - missing { missing } else { 0 })
}

/// What is new to the project of what no file has, and whether the files have only little of the
/// branch: some files of a large project are no place for all the rest of it. `was`: the branch that
/// the files are on so far, if they go over to this one. `here`: the names that files have.
async fn fresh(
    cb: &mut Codebase,
    notes: &Notes,
    branch: &str,
    (was, v): (Option<&Version>, &Version),
    missing: HashSet<String>,
    here: &HashSet<String>,
) -> (HashSet<String>, bool) {
    let other = |k: &str| was.is_some_and(|was| !was.keys.contains(k));
    let seen = notes.seen(branch);
    let since = match &seen {
        Some(seen) => Version::read(cb, &seen.at).await.ok().map(|was| was.lacks(v, &seen.left, here)),
        None => None,
    };
    let (all, have) = (missing.len(), v.keys.len() - missing.len());
    let mut new = missing;
    new.retain(|k| other(k) || since.as_ref().is_none_or(|since| since.contains(k)));
    let little = if since.is_some() { all - new.len() > have } else { all > have };
    // What somebody took out of a file since, or away with it, stays out.
    let had = notes.all(branch).into_iter().filter(|(_, s)| seen.as_ref().is_none_or(|seen| s.time > seen.time));
    let had: HashSet<String> = had.flat_map(|(_, s)| s.said.into_keys().chain(s.gone.into_keys())).collect();
    new.retain(|k| other(k) || !had.contains(k));
    (new, little)
}

/// Bring what is new on the branch into these files, or into new ones. `read_as`: what its code says
/// there for some of its names. `had`: what the files called what they had so far.
pub(super) async fn news(
    envs: &mut Environments,
    notes: &Notes,
    files: &[File<'_>],
    taken: &mut [&mut Taken],
    (at, read_as, had): (&At, &[(String, String)], &HashSet<String>),
    o: &Pulling<'_>,
) -> Result<News> {
    let mut v = Version::read(&mut envs.cb, at).await?;
    v.ns = v.ns.reading(read_as);
    let here: HashSet<&str> = taken.iter().flat_map(|t| t.known()).collect();
    let mut new: HashSet<String> = v.keys.iter().filter(|k| !here.contains(k.as_str())).cloned().collect();
    let on = o.from.unwrap_or(o.branch);
    let left = notes.seen(on).map(|seen| seen.left).unwrap_or_default();
    let mut news = News::default();
    if o.bring == Bring::New {
        let was = match o.from {
            Some(from) => {
                let at = now(&mut envs.cb, from).await?.unwrap_or_default();
                Some(Version::read(&mut envs.cb, &at).await?)
            }
            None => None,
        };
        // What files had, and have to say in another way.
        let again: HashSet<String> = taken.iter().flat_map(|t| t.out.iter().chain(&t.anew)).filter(|k| new.contains(*k)).cloned().collect();
        let missing = new.len() - again.len();
        let (some, little) = fresh(&mut envs.cb, notes, on, (was.as_ref(), &v), new, had).await;
        if little {
            news.out = some.into_iter().filter(|k| !again.contains(k)).collect();
            news.out.sort();
            (news.missing, news.left) = (missing, left.clone());
            new = again;
        } else {
            new = some.into_iter().chain(again).collect();
        }
    }
    if new.is_empty() {
        return Ok(news);
    }
    let cb = &mut envs.cb;
    cb.load_ns(&v.ns).await?;
    let docs = v.map.names.iter().filter(|(n, _)| new.contains(*n)).map(|(_, e)| e.doc.clone());
    let pages = v.map.pages.iter().filter(|(n, _)| new.contains(&format!("doc {n}"))).map(|(_, doc)| doc.clone());
    cb.preload_docs(docs.chain(pages).collect()).await;
    let (pieces, behind) = pieces(cb, &v.ns, &v.map, Some(&new)).await?;
    news.behind = behind.into_iter().filter(|(n, _)| new.contains(n)).collect();
    news.left.retain(|n| !new.contains(n));
    news.left.extend(news.behind.iter().map(|(n, _)| n.clone()));
    news.behind.retain(|(n, _)| o.bring == Bring::All || !left.contains(n));
    let by = who(envs, o.branch, &new).await;
    let change = |key: String, file: &str| Change {
        by: by.get(&key).cloned(),
        file: file.into(),
        became: Became::New,
        from: None,
        now: v.ns.get(&key).cloned(),
        docs_only: false,
        name: key,
    };
    let code: Vec<usize> = (0..files.len()).filter(|i| files[*i].guide.is_none()).collect();
    let stem = |i: usize| files[i].path.strip_suffix(".shd").unwrap_or(files[i].path);
    let mut places = Places::default();
    for i in &code {
        files[*i].assets.iter().for_each(|(path, bytes)| places.taken(stem(*i), path, bytes));
    }
    for i in &code {
        for key in std::mem::take(&mut taken[*i].anew) {
            let Some(piece) = pieces.iter().find(|p| p.key() == key).filter(|_| new.remove(&key)) else { continue };
            add(&mut envs.cb, &v, &mut places, stem(*i), &files[*i], taken[*i], vec![(None, vec![piece.clone()])]).await?;
            taken[*i].has.push((key.clone(), key));
        }
    }
    let there: Vec<There> = code.iter().map(|i| There { file: stem(*i).into(), keys: taken[*i].has.iter().map(|(key, _)| &**key).collect() }).collect();
    let goes: Vec<(String, Vec<Group>)> = join(&pieces, &new, &there).into_iter().map(|(file, its)| (file, groups(&pieces, its))).collect();
    let cb = &mut envs.cb;
    for (file, groups) in goes {
        let keys: Vec<String> = groups.iter().flat_map(|(_, its)| its).map(Piece::key).collect();
        if let Some(i) = code.iter().copied().find(|i| stem(*i) == file) {
            add(cb, &v, &mut places, &file, &files[i], taken[i], groups).await?;
            taken[i].new = keys.into_iter().map(|key| change(key, files[i].label)).collect();
        } else {
            let made = Written::of(cb, &v.ns, &mut places, &file, groups.into_iter().flat_map(|(_, its)| its).collect()).await?;
            let new = keys.into_iter().map(|key| change(key, &made.path)).collect();
            news.made.push((made, new));
        }
    }
    let folder = guides_in(files);
    let mut guides: Vec<&str> = new.iter().filter_map(|k| k.strip_prefix("guide ")).collect();
    guides.sort_unstable();
    for guide in guides {
        news.made.push((Written::guide(cb, &v.ns, &v.map, guide, &folder).await?, vec![]));
    }
    Ok(news)
}

/// Pieces, and what they go below, if not to the end.
type Group = (Option<String>, Vec<Piece>);

/// The ones that go to the same place, together.
fn groups(pieces: &[Piece], its: Vec<Joins>) -> Vec<Group> {
    let mut groups: Vec<Group> = vec![];
    for Joins { piece, below } in its {
        let piece = pieces[piece].clone();
        match groups.iter_mut().find(|(there, _)| there.as_deref() == below) {
            Some((_, its)) => its.push(piece),
            None => groups.push((below.map(str::to_string), vec![piece])),
        }
    }
    groups
}

/// Put these into a file that is there, in the words that the rest of it uses. `stem`: its path
/// without what it ends with.
async fn add(cb: &mut Codebase, v: &Version, places: &mut Places, stem: &str, file: &File<'_>, taken: &mut Taken, groups: Vec<Group>) -> Result<()> {
    let mut texts = vec![];
    for (below, mut its) in groups {
        for p in &mut its {
            if p.kind != Kind::Page && !taken.imports.is_empty() {
                p.text = code_of(cb, &v.ns, &v.map, &p.name, &taken.imports).await?.unwrap_or_default();
            }
            if p.kind == Kind::Outside {
                let asset = places.asset(cb, &v.ns, stem, &p.name, &mut p.text).await?;
                taken.assets.extend(asset);
            }
        }
        let below = below.and_then(|key| Some(taken.has.iter().find(|(there, _)| *there == key)?.1.clone()));
        texts.push((below, text_of(its.iter())));
    }
    taken.put(file, texts);
    Ok(())
}

/// The folder that the project has its guides in: `docs/`, or another as soon as one is there.
fn guides_in(files: &[File<'_>]) -> String {
    let one = files.iter().find(|f| f.guide.is_some_and(|g| g != README));
    one.map_or("docs/".into(), |f| f.path.rsplit_once('/').map(|(folder, _)| format!("{folder}/")).unwrap_or_default())
}

/// Who made each of these, what they said and when: of a few.
async fn who(envs: &Environments, branch: &str, new: &HashSet<String>) -> HashMap<String, (String, String, String)> {
    let names: Vec<String> = new.iter().filter(|k| !k.contains(' ')).cloned().collect();
    if names.is_empty() || names.len() > TOLD {
        return HashMap::new();
    }
    let histories = envs.histories(branch, &names, VERSIONS).await;
    let first = |h: &shadow_codebase::NameHistory| {
        let v = h.versions.iter().rev().find(|v| v.op == "add").or(h.versions.iter().find(|v| v.op != "propagate"))?;
        Some((v.author.clone(), v.intent.clone(), v.time.clone()))
    };
    names.iter().zip(&histories).filter_map(|(name, h)| Some((name.clone(), first(h)?))).collect()
}
