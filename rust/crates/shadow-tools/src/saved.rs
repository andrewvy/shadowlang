//! Source files that are saved whole, while others change the same branch.
//!
//! Whoever saves a file writes every definition in it, also those that somebody else has changed
//! on the branch since. So a save leaves a note of what the file said, and which version the
//! branch was at (`.shadow/saved`), and the next one compares three things for each definition:
//! the file, what it said then, and the branch now. What only the file changed is saved. What
//! only the branch changed stays as it is there. What both changed is refused, for whoever saves
//! to put together. A file without a note, in a folder where it was never saved, is compared with
//! what its definitions were before on the branch, or with the version that its author names.
//! Where it has them as they were before, it is refused too: that is an old copy, or somebody
//! goes back on purpose, and only they know.

mod change;
mod compare;
mod layout;
mod made;
mod notes;
mod parts;
mod placed;
mod whole;

pub use change::{Became, Change, grouped, newer, older, on, pulls, replacing, who_has};
pub use made::Edit;
pub use notes::Notes;
pub use placed::by_file;
pub use whole::{Whole, Written, whole};

use crate::nav::Result;
use change::{files_of, going_back, list, saves};
use compare::{Beside, Side, Verdict, beside, now};
use indexmap::IndexMap;
use notes::{At, Saved};
use parts::{Part, blank, name_span, parts_of};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest, EditResult, with_visibility};
use shadow_core::error::{DiagParts, Help, ShadowError, Span};
use shadow_deploy::env::Environments;
use shadow_deploy::look::Look;
use shadow_lang::lint::LintConfig;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Lines of the branch's version that a refusal shows.
const SHOWN: usize = 12;

/// A file that is saved.
#[derive(Clone, Copy)]
pub struct File<'a> {
    /// What its note calls it: its path in the project.
    pub path: &'a str,
    /// What its reader calls it.
    pub label: &'a str,
    pub text: &'a str,
    /// The bytes of its assets, by the paths that it names them with.
    pub assets: &'a [(String, Vec<u8>)],
    /// The guide that it is, if it is Markdown.
    pub guide: Option<&'a str>,
}

// ---------- saving ----------

/// What a save does with definitions that the branch has a newer version of.
#[derive(Clone, Debug, Default)]
pub enum Replace {
    /// The branch keeps what only others changed. What both changed is refused.
    #[default]
    Nothing,
    /// The file has both changes, or goes back to an older version on purpose: what would be
    /// refused is saved as it says.
    Both,
    /// These are saved as the file says, whoever changed them.
    These(Vec<String>),
}

impl Replace {
    fn takes(&self, p: &Part, whose: &Verdict) -> bool {
        match self {
            Replace::Nothing => false,
            Replace::Both => matches!(whose, Verdict::Both(..) | Verdict::Older(..)),
            Replace::These(names) => names.contains(&p.key()),
        }
    }
}

pub struct Options<'a> {
    pub branch: &'a str,
    /// The version that the files were changed from, for whoever says it.
    pub base: Option<&'a str>,
    pub author: &'a str,
    pub intent: &'a str,
    pub lints: LintConfig,
    pub replace: Replace,
    /// These are all files of the project, so that a command need not name them.
    pub all: bool,
}

/// What a save did.
pub struct Outcome {
    pub edit: EditResult,
    /// What the branch has newer than the files: it stays.
    pub left: Vec<Change>,
    /// The command that goes back to what the files have of that, if somebody may want to.
    pub back: Option<String>,
    /// What somebody else changed last and a file replaced that was never saved here before, so
    /// that nothing tells whether it has that change.
    pub replaced: Vec<Change>,
    /// What each file, by its place among them, had once and has no more. The branch still does.
    pub gone: Vec<(usize, Vec<String>)>,
}

/// A file that is saved, and what becomes of its parts.
#[derive(Default)]
struct Sorted {
    edit: Edit,
    /// What it says for each of its parts. None: it can't be read, and the edit says why.
    said: Option<IndexMap<String, String>>,
    /// What it was when it was saved before.
    saved: Option<Saved>,
    /// What stays as the branch has it, and the version that the file has it from.
    left: Vec<(Change, At)>,
    /// What may stay on an older version of what it uses, by its name on the branch and in the
    /// note, and a version from before that.
    stayed: Vec<(String, String, At)>,
    replaced: Vec<Change>,
    both: Vec<Conflict>,
    older: Vec<Change>,
}

/// What both changed.
struct Conflict {
    change: Change,
    /// Where the file has it, and what the branch has now.
    at: Span,
    theirs: Option<String>,
}

/// Save files to a branch as one change: what they change, and nothing of what somebody else did
/// since.
pub async fn save(envs: &mut Environments, notes: &Notes, files: &[File<'_>], o: &Options<'_>) -> Result<Outcome> {
    let (me, asked) = (Look { me: Some(o.author.into()), ..Look::default() }, matches!(o.replace, Replace::Both));
    for tries in 0.. {
        let now = now(&mut envs.cb, o.branch).await?;
        let mut all = vec![];
        for file in files {
            let b = now.as_ref().and_then(|now| beside(&mut *envs, notes, *file, o.branch, now.clone(), o.base));
            all.push(match b {
                Some(b) => b.sorted(o, files.len() == 1).await?,
                None => Sorted { edit: Edit::of(file), ..Default::default() },
            });
        }
        if all.iter().any(|f| !f.both.is_empty() || !f.older.is_empty()) {
            return Err(refusal(files, &all, &now.unwrap_or_default(), &me, o));
        }
        let with =
            EditRequest { author: o.author.into(), intent: o.intent.into(), lints: Some(o.lints.clone()), base: now.map(|now| now.ns), ..Default::default() };
        let edits: Vec<&Edit> = all.iter().map(|f| &f.edit).collect();
        let done = Edit::make(&edits, &mut envs.cb, o.branch, &with).await;
        let left: Vec<Change> = all.iter().flat_map(|f| f.left.iter().map(|(c, _)| c.clone())).collect();
        match done {
            Ok(edit) => {
                let gone = remember(&mut envs.cb, notes, files, &all, &edit, o.branch).await;
                let back = going_back(&saves(&files_of(&left), o.branch), o.author, asked, &left);
                return Ok(Outcome { edit, left, back, replaced: all.into_iter().flat_map(|f| f.replaced).collect(), gone });
            }
            // Somebody saved in between.
            Err(e) if e.code == "stale" && tries < 3 => {}
            Err(mut e) => {
                if !left.is_empty() {
                    let (file, has) = who_has(&left);
                    e.notes.extend(newer(&me, o.branch, &left, true));
                    e.help.push(Help::msg(format!("`{}` brings this into the {file}", pulls(o.branch, &left))));
                    let back = going_back(&o.again(files), o.author, asked, &left);
                    e.help.extend(back.map(|how| Help::msg(format!("`{how}` goes back to what the {file} {has}"))));
                }
                return Err(e);
            }
        }
    }
    unreachable!("the last try returns")
}

impl Options<'_> {
    /// The command that saves the same files.
    fn again(&self, files: &[File<'_>]) -> String {
        let labels: Vec<&str> = files.iter().filter(|_| !self.all).map(|f| f.label).collect();
        saves(&labels, self.branch)
    }
}

impl Beside<'_> {
    /// What becomes of each part. `alone`: no other file is saved with it.
    async fn sorted(mut self, o: &Options<'_>, alone: bool) -> Result<Sorted> {
        let mut done = Sorted { saved: self.saved.clone(), ..Default::default() };
        done.said = Some(self.parts.iter().map(|p| (p.key(), p.digest.clone())).collect());
        if !alone && self.as_saved() {
            // Any of it may be left behind by what the others change.
            done.stayed = self.parts.iter().filter(|p| p.is_code()).map(|p| (p.name.clone(), p.key(), self.now.clone())).collect();
            done.edit = Edit { there: true, ..self.edit(&HashSet::new()) };
            return Ok(done);
        }
        let mut out = HashSet::new();
        if !self.undisturbed() {
            let (mut verdicts, replaced) = self.verdicts(o.author).await?;
            let anew = |(i, v): (usize, &Verdict)| {
                let away = matches!(v, Verdict::Both(c, _) | Verdict::Older(c, _) if matches!(c.became, Became::Renamed(_)));
                (away && o.replace.takes(&self.parts[i], v)).then_some(i)
            };
            let anew: Vec<usize> = verdicts.iter().enumerate().filter_map(anew).collect();
            self.mean(&anew, &mut verdicts);
            for (i, v) in verdicts.into_iter().enumerate() {
                match v {
                    _ if o.replace.takes(&self.parts[i], &v) => {}
                    Verdict::Ours => {}
                    Verdict::Theirs(change, at) => {
                        out.insert(i);
                        done.left.push((change, at));
                    }
                    Verdict::Older(change, _) => done.older.push(change),
                    Verdict::Both(change, _) => done.both.push(self.conflict(i, change).await?),
                }
            }
            done.replaced = match &o.replace {
                Replace::Nothing => replaced,
                Replace::Both => vec![],
                Replace::These(names) => replaced.into_iter().filter(|c| !names.contains(&c.name)).collect(),
            };
        }
        out.extend(self.unread(&o.replace).await?);
        done.stayed = self.stayed.iter().map(|(i, at)| (self.parts[*i].name.clone(), self.parts[*i].key(), at.clone())).collect();
        done.edit = self.edit(&out);
        Ok(done)
    }

    async fn conflict(&mut self, i: usize, change: Change) -> Result<Conflict> {
        let today = self.side(&self.now.clone()).await?;
        let name = if let Became::Renamed(to) = &change.became { to.clone() } else { self.parts[i].name.clone() };
        Ok(Conflict { theirs: self.text_of(&today, i, &name).await?, at: name_span(self.file.text, &self.parts[i]), change })
    }

    /// What the file says as it did before, where the branch has its docs from an older version of
    /// the code: to save them beside the code again would say that somebody has looked at them.
    async fn unread(&mut self, replace: &Replace) -> Result<Vec<usize>> {
        let Some(saved) = self.saved.clone().filter(|_| self.base.is_none()) else { return Ok(vec![]) };
        let today = self.side(&self.now.clone()).await?;
        let old_docs = |p: &Part| p.is_code() && today.map.names.get(&p.name).is_some_and(|e| e.for_.as_ref() != today.ns.get(&p.name));
        let as_before = |p: &Part| saved.had_the_newest(&p.key()) && saved.of(&p.key()).is_some_and(|(said, _)| said == p.digest);
        let named = |p: &Part| matches!(replace, Replace::These(names) if names.contains(&p.key()));
        // Where the code gets a new version, its docs stay the ones of an older one.
        let stayed = |i: usize| self.stayed.iter().any(|(s, _)| *s == i);
        let unread = self.parts.iter().enumerate().filter(|(i, p)| old_docs(p) && as_before(p) && !named(p) && !stayed(*i));
        Ok(unread.map(|(i, _)| i).collect())
    }

    /// The file as an edit, without these parts of it.
    fn edit(&self, out: &HashSet<usize>) -> Edit {
        let place = |i: &usize| self.parts[*i].place.clone();
        Edit {
            saves: blank(self.file.text, &out.iter().map(place).collect::<Vec<_>>()),
            partial: !out.is_empty(),
            names: self.parts.iter().filter(|p| p.is_code()).map(|p| p.name.clone()).collect(),
            stayed: self.stayed.iter().map(|(i, _)| (self.parts[*i].name.clone(), place(i))).collect(),
            ..Edit::of(&self.file)
        }
    }

    /// The text of what a version calls `name`, as a file would say it. None if it isn't there.
    async fn text_of(&mut self, side: &Side, i: usize, name: &str) -> Result<Option<String>> {
        let p = &self.parts[i];
        let cb = &mut self.envs.cb;
        if !p.is_code() {
            let Some(hash) = side.doc_of(&p.what) else { return Ok(None) };
            let text = cb.page_source(&side.ns, name, hash).await?;
            return Ok(Some(if self.file.guide.is_some() { text + "\n" } else { shadow_docs::with_docs(&format!("doc {name}"), &text, &IndexMap::new()) }));
        }
        let Some(hash) = side.ns.get(name) else { return Ok(None) };
        cb.preload([hash]).await?;
        let Some(text) = cb.written(&cb.naming(&side.ns), name, hash, &self.imports) else { return Ok(None) };
        let (docs, members) = cb.doc_source(&side.ns, &side.map, name).await?.unwrap_or_default();
        Ok(Some(shadow_docs::with_docs(&with_visibility(text, side.map.public.contains(name)), &docs, &members)))
    }
}

/// Why nothing was saved: what both changed, each at its place, with who did it on the branch and
/// what that has now; and what is older in the files.
fn refusal(files: &[File<'_>], all: &[Sorted], now: &At, me: &Look, o: &Options<'_>) -> Box<ShadowError> {
    let (branch, on, again) = (o.branch, on(o.branch), o.again(files));
    let both: Vec<(&File, &Conflict)> = files.iter().zip(all).flat_map(|(f, s)| s.both.iter().map(move |c| (f, c))).collect();
    let older: Vec<Change> = all.iter().flat_map(|s| s.older.clone()).collect();
    let alone = both.len() == 1 && older.is_empty();
    let error = |(file, Conflict { change: c, at, theirs }): &(&File, &Conflict)| {
        let help = match &c.became {
            Became::Deleted => Some(format!("take it out of {} too, or bring it back with `{again} --replace`", file.label)),
            Became::Renamed(to) => Some(format!("call it `{to}` in {} too, or declare another `{}` with `{again} --replace`", file.label, c.name)),
            Became::Taken => Some(format!("give yours another name, or put it in the place of that with `{again} --replace`")),
            Became::Changed | Became::Behind(_) => None,
        };
        let mut notes: Vec<String> = c.said(me).into_iter().map(|said| format!("on {branch}: {said}")).collect();
        notes.extend(theirs.as_ref().map(|text| match text.lines().count() {
            ..=SHOWN if file.guide.is_none() => {
                let more = if help.is_some() || alone { "\n" } else { "" };
                format!("{branch} has it as\n\n{}{more}", indent(text))
            }
            _ => format!("`{}{on}` shows what {branch} has", c.shown_by()),
        }));
        let parts = DiagParts::default().id("S0501").span(*at).notes(notes).help(help.into_iter().map(Help::msg).collect());
        let mut e = ShadowError::new("stale", c.both(branch), None, Map::new(), parts);
        (e.file, e.source) = (Some(file.label.into()), Some(file.text.into()));
        e
    };
    let mut errors: Vec<ShadowError> = both.iter().map(error).collect();
    let changes = || both.iter().map(|(_, c)| &c.change).chain(&older);
    let conflicts: Vec<Value> = changes().map(Change::to_json).collect();
    let mut e = if alone {
        errors.remove(0)
    } else {
        let these = files_of(changes());
        let (are, have) = if these.len() == 1 { ("is", "has changes of its") } else { ("are", "have changes of their") };
        let says = match both.len() {
            0 => format!("{} {are} older than {branch}", list(&these)),
            n if older.is_empty() => format!("{n} definitions were changed here and on {branch}"),
            _ => format!("{} {are} older than {branch} and {have} own", list(&these)),
        };
        let mut e = ShadowError::simple("stale", format!("{says}, so nothing was saved"));
        e.notes = newer(me, branch, &older, false);
        if let [file] = files {
            (e.file, e.source) = (Some(file.label.into()), Some(file.text.into()));
        }
        e.files = files.iter().map(|f| (f.label.into(), f.text.into())).collect();
        if !errors.is_empty() {
            let json = |own: &ShadowError| {
                let mut json = own.to_json();
                json["file"] = json!(own.file);
                json
            };
            e.detail.insert("errors".into(), errors.iter().map(json).collect());
        }
        e
    };
    e.detail.insert("conflicts".into(), Value::Array(conflicts));
    e.detail.insert("current".into(), json!(now.ns));
    if !older.is_empty() {
        e.help.push(Help::msg(format!("`{}` brings what is newer into the {}", pulls(branch, &older), who_has(&older).0)));
    }
    let changed = files_of(both.iter().map(|(_, c)| &c.change).filter(|c| c.became == Became::Changed));
    if !changed.is_empty() {
        e.help.push(Help::msg(format!("put both changes into {}, then `{again} --replace`", list(&changed))));
    } else if older.iter().any(|c| c.by.is_some() || c.docs_only) {
        let (file, has) = who_has(&older);
        e.help.push(Help::msg(format!("to go back to what the {file} {has}, `{again} --replace`")));
    }
    Box::new(e)
}

/// Note what the files say now that this edit is on the branch. Returns what they have no more,
/// though the branch does.
async fn remember(cb: &mut Codebase, notes: &Notes, files: &[File<'_>], all: &[Sorted], edit: &EditResult, branch: &str) -> Vec<(usize, Vec<String>)> {
    let at = At { ns: edit.result.clone(), docs: edit.doc_map.clone() };
    let mut new = vec![];
    for (i, f) in all.iter().enumerate() {
        let Some(said) = f.said.clone() else { continue };
        let stays = f.stayed.iter().filter(|(name, ..)| edit.todos.iter().any(|t| t.name == *name)).map(|(_, key, at)| (key, at));
        let behind = f.left.iter().map(|(c, at)| (&c.name, at)).chain(stays).map(|(key, at)| (key.clone(), at.clone()));
        let note = Saved { at: at.clone(), said, behind: behind.collect(), ..Default::default() };
        notes.keep(files[i].path, branch, note.clone());
        new.push((i, note));
    }
    // What moved from one of them to another is not gone, and by now the notes say so.
    let mut gone = vec![];
    for (i, mut note) in new {
        let Some(old) = &all[i].saved else { continue };
        let newly = went(cb, notes, files[i].path, branch, old, &mut note).await;
        if !note.gone.is_empty() {
            notes.keep(files[i].path, branch, note);
        }
        if !newly.is_empty() {
            gone.push((i, newly));
        }
    }
    gone
}

/// Note what a file has no more, though the branch does. Returns what it lost since the last time.
async fn went(cb: &mut Codebase, notes: &Notes, path: &str, branch: &str, old: &Saved, new: &mut Saved) -> Vec<String> {
    let known = |name: &String| Some((name.clone(), old.gone.get(name).or_else(|| Some(old.of(name)?.1))?.clone()));
    let mut gone: IndexMap<String, At> = old.gone.keys().chain(old.said.keys()).filter(|n| !new.said.contains_key(*n)).filter_map(known).collect();
    if gone.is_empty() {
        return vec![];
    }
    let Ok(ns) = cb.get_ns(&new.at.ns).await else { return vec![] };
    let others = notes.others(path, branch);
    gone.retain(|name, _| ns.contains_key(name) && !others.iter().any(|o| o.said.contains_key(name)));
    new.gone = gone;
    let newly: Vec<String> = new.gone.keys().filter(|n| !old.gone.contains_key(*n)).cloned().collect();
    // One that has the rest as it was lost them. One with something else in it was only ever a
    // place to write a change down.
    let kept: Vec<bool> = old.said.iter().filter_map(|(n, said)| Some(new.said.get(n)? == said)).collect();
    if kept.contains(&true) || kept.len() > newly.len() { newly } else { vec![] }
}

fn indent(text: &str) -> String {
    text.lines().map(|l| if l.is_empty() { String::new() } else { format!("      {l}") }).collect::<Vec<_>>().join("\n")
}

// ---------- drafts ----------

/// A file as it would be on a branch, for whoever tries it out before saving it.
pub struct Draft {
    pub edit: Edit,
    /// What the file has as it was on the branch before. The draft has it as it is there now.
    pub left: Vec<Change>,
    /// What both changed. The draft has it as it is in the file.
    pub both: Vec<Change>,
    /// What the file says for each of its definitions, in short, to tell which ones change.
    pub says: IndexMap<String, String>,
    /// Whether it says anything that the branch doesn't have.
    pub news: bool,
    parts: Vec<Part>,
}

impl Draft {
    /// Whether the code of a definition in it names something.
    pub fn uses(&self, def: &str, name: &str) -> bool {
        self.parts.iter().any(|p| p.name == def && p.uses(name))
    }

    /// Whether the branch has all of it.
    pub fn is_there(&self) -> bool {
        self.edit.there
    }

    /// Whether this edit, made of it, has something of the newest version that the branch left on an
    /// older one.
    pub fn brings(&self, made: &EditResult) -> bool {
        self.edit.stayed.iter().any(|(name, _)| made.todos.iter().all(|t| t.name != *name))
    }
}

/// What a file changes on a branch, which [`save`] would refuse where others changed the same.
/// Fails if the file doesn't parse.
pub async fn draft(envs: &mut Environments, notes: &Notes, file: File<'_>, branch: &str, me: &str) -> Result<Draft> {
    let at = now(&mut envs.cb, branch).await?.unwrap_or_default();
    let Some(mut b) = beside(envs, notes, file, branch, at, None) else {
        shadow_lang::parse_file(file.text).map_err(|e| of(&file, e))?;
        // It has something twice, as its edit says.
        return Ok(Draft { edit: Edit::of(&file), left: vec![], both: vec![], says: IndexMap::new(), news: true, parts: vec![] });
    };
    let says = b.parts.iter().map(|p| (p.key(), p.digest.clone())).collect();
    if b.as_saved() {
        let edit = Edit { there: true, ..b.edit(&HashSet::new()) };
        return Ok(Draft { edit, left: vec![], both: vec![], says, news: false, parts: b.parts });
    }
    let (mut left, mut both, mut out) = (vec![], vec![], HashSet::new());
    for (i, whose) in b.verdicts(me).await?.0.into_iter().enumerate() {
        match whose {
            Verdict::Ours => {}
            Verdict::Theirs(change, _) | Verdict::Older(change, _) => {
                out.insert(i);
                left.push(change);
            }
            Verdict::Both(change, _) => both.push(change),
        }
    }
    let kept: Vec<usize> = (0..b.parts.len()).filter(|i| !out.contains(i)).collect();
    let news = b.differs(&kept).await?;
    let edit = Edit { there: !news && b.stayed.is_empty(), ..b.edit(&out) };
    Ok(Draft { edit, left, both, says, news, parts: b.parts })
}

/// An error in a file.
fn of(file: &File<'_>, mut e: Box<ShadowError>) -> Box<ShadowError> {
    (e.file, e.source) = (Some(file.label.into()), Some(file.text.into()));
    e
}

// ---------- pulling ----------

/// What others changed on a branch, for a file that has it from before.
#[derive(Default)]
pub struct Pulled {
    /// What the file is to be now. None: it has all that is new.
    pub text: Option<String>,
    /// The files of its assets that are to be written, by the paths that it names them with.
    pub assets: Vec<(String, Vec<u8>)>,
    /// What it takes from the branch.
    pub took: Vec<Change>,
    /// What both changed: it stays as the file has it.
    pub both: Vec<Change>,
    note: Option<Saved>,
}

impl Pulled {
    /// Note that the file has it now.
    pub fn keep(self, notes: &Notes, path: &str, branch: &str) {
        if let Some(saved) = self.note {
            notes.keep(path, branch, saved);
        }
    }
}

/// What a file that somebody saves to a branch doesn't have of what others changed there.
pub async fn pull(envs: &mut Environments, notes: &Notes, file: File<'_>, branch: &str, me: &str) -> Result<Pulled> {
    let Some(at) = now(&mut envs.cb, branch).await? else {
        return Err(Box::new(ShadowError::simple("missing", format!("no branch named '{branch}'"))));
    };
    let Some(mut b) = beside(envs, notes, file, branch, at, None) else {
        shadow_lang::parse_file(file.text).map_err(|e| of(&file, e))?;
        return Err(Box::new(ShadowError::simple("missing", format!("{} has a definition twice", file.label))));
    };
    let (verdicts, unsure) = b.verdicts(me).await?;
    let today = b.side(&b.now.clone()).await?;
    let nl = if file.text.contains("\r\n") { "\r\n" } else { "\n" };
    let (mut text, mut assets) = (file.text.to_string(), vec![]);
    // What the note says of a part that the branch has a newer one of: since which version.
    let stayed = b.stayed.iter().map(|(i, at)| (b.parts[*i].key(), Some(at.clone())));
    let mut since: HashMap<String, Option<At>> = unsure.iter().map(|c| (c.name.clone(), None)).chain(stayed).collect();
    let (mut took, mut both) = (vec![], vec![]);
    // From the end, so that the places before it stay right.
    for (i, whose) in verdicts.into_iter().enumerate().rev() {
        let (change, at) = match whose {
            Verdict::Ours => continue,
            Verdict::Theirs(mut change, at) | Verdict::Older(mut change, at) => match b.newest(&today, i, &mut change).await? {
                Some((new, asset)) => {
                    let place = b.parts[i].place.clone();
                    match new {
                        Some(new) => text.replace_range(place, &new.trim_end().replace('\n', nl)),
                        None => text.replace_range(whole_lines(&text, place), ""),
                    }
                    assets.extend(asset);
                    took.push(change);
                    continue;
                }
                None => (change, Some(at)),
            },
            Verdict::Both(change, at) => (change, at),
        };
        since.insert(change.name.clone(), at);
        both.push(change);
    }
    if took.iter().any(|c| c.became == Became::Deleted) && !text.trim().is_empty() {
        // The last one leaves no empty lines at the end.
        text.truncate(text.trim_end().len());
        text.push_str(nl);
    }
    took.reverse();
    both.extend(unsure);
    both.reverse();
    let mut note = Saved { at: b.now.clone(), ..Default::default() };
    let known: Vec<(String, Vec<u8>)> = assets.iter().chain(file.assets).cloned().collect();
    let Some((parts, _)) = parts_of(&File { text: &text, assets: &known, ..file }) else { return Ok(Pulled { both, ..Default::default() }) };
    let taken: HashSet<&str> = took.iter().map(|c| if let Became::Renamed(to) = &c.became { to } else { &*c.name }).collect();
    for p in &parts {
        let key = p.key();
        match since.remove(&key) {
            // So a save asks.
            Some(None) => {
                note.unsure.push(key);
                continue;
            }
            Some(Some(at)) => _ = note.behind.insert(key.clone(), at),
            None => {}
        }
        // What the file changed itself is not what the branch has.
        let as_there = taken.contains(&*key) || b.noted(p).is_some_and(|(said, _)| said.as_ref() == Some(&p.digest));
        note.said.insert(key, if as_there { p.digest.clone() } else { String::new() });
    }
    if let Some(old) = b.saved.take() {
        went(&mut b.envs.cb, notes, file.path, branch, &old, &mut note).await;
    }
    let text = (text != file.text).then_some(text);
    Ok(Pulled { text, assets, took, both, note: Some(note) })
}

impl Beside<'_> {
    /// What the branch has for a part, as the file would say it, None where that is gone; and the
    /// file that it is, if it is one. None if the file can't say it.
    async fn newest(&mut self, today: &Side, i: usize, change: &mut Change) -> Result<Option<(Option<String>, Option<(String, Vec<u8>)>)>> {
        let name = if let Became::Renamed(to) = &change.became { to.clone() } else { self.parts[i].name.clone() };
        let text = self.text_of(today, i, &name).await?;
        let old = if self.parts[i].is_code() { self.envs.cb.uses_old(&self.envs.cb.naming(&today.ns), &name) } else { IndexMap::new() };
        if !old.is_empty() {
            change.became = Became::Behind(old.into_keys().collect());
            return Ok(None);
        }
        let (Some(said), Some(path)) = (&text, self.parts[i].asset.clone()) else { return Ok(Some((text, None))) };
        let Some((meta, bytes)) = self.envs.cb.asset(&today.ns[&name]).await? else { return Ok(None) };
        // Under a name that says something else, it would be read as that.
        let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
        let its = shadow_core::asset::ext_for(&meta.media);
        if path.starts_with("sha256:") {
            return Ok(Some((text, None)));
        }
        if its != "bin" && its != ext.replace("jpeg", "jpg") {
            return Ok(None);
        }
        let said = said.replace(&json!(format!("sha256:{}", meta.sha256)).to_string(), &json!(path).to_string());
        Ok(Some((Some(said), Some((path, bytes)))))
    }
}

/// The lines that a place takes up, with the empty ones after it.
fn whole_lines(text: &str, place: Range<usize>) -> Range<usize> {
    let from = text[..place.start].rfind('\n').map_or(0, |i| i + 1);
    if !text[from..place.start].trim().is_empty() {
        return place;
    }
    let after = &text[place.end..];
    let empty: usize = after.split_inclusive('\n').take_while(|l| l.trim().is_empty()).map(str::len).sum();
    from..place.end + empty
}
