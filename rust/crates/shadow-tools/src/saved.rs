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
mod gone;
mod joined;
mod layout;
mod made;
mod news;
mod notes;
mod parts;
mod placed;
mod pulled;
mod whole;

pub use change::{Became, Change, grouped, joined, newer, older, pulls, replacing, who_has};
pub use gone::{left_of, without};
pub use made::Edit;
pub use notes::Notes;
pub use placed::by_file;
pub use pulled::{Bring, Pull, Pulled, Pulling, pull};
pub use whole::{Whole, Written, whole};

use crate::nav::Result;
use change::{files_of, going_back, list, saves};
use compare::{Beside, Side, Verdict, beside, now, now_and_head};
use gone::remember;
use indexmap::IndexMap;
use joined::Joined;
use news::Version;
use notes::{At, Saved};
use parts::{Part, blank, name_span, parts_of};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, DocMap, EditRequest, EditResult, NsMap, with_visibility};
use shadow_core::error::{DiagParts, Help, ShadowError, Span};
use shadow_deploy::env::Environments;
use shadow_deploy::look::Look;
use shadow_lang::lint::LintConfig;
use shadow_lang::surface::Import;
use std::collections::HashSet;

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
    /// refused is saved as it says. What isn't, as both changes go together, has both.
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
    /// The branch that a command is about when it names none.
    pub here: &'a str,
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
    /// What both changed, and the branch has with both changes now. The files have only their own.
    pub joined: Vec<Change>,
    /// The command that goes back to what the files have of that, if somebody may want to.
    pub back: Option<String>,
    /// What somebody else changed last and a file replaced that was never saved here before, so
    /// that nothing tells whether it has that change.
    pub replaced: Vec<Change>,
    /// What each file, by its place among them, had once and has no more. The branch still does,
    /// and no other file. It is told once.
    pub gone: Vec<(usize, Vec<String>)>,
    /// The same for files that are gone themselves, by their paths, if these are all of the
    /// project.
    pub away: Vec<(String, Vec<String>)>,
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
    /// What is saved with what both changed.
    joined: Vec<Joined>,
    /// What may stay on an older version of what it uses, by its name on the branch and in the
    /// note, and a version from before that.
    stayed: Vec<(String, String, At)>,
    /// What this save says nothing of, though the branch has two versions of it. And of what it
    /// uses another one of than the file has, by its name in the note: the version that this is.
    held: Vec<String>,
    open: Vec<(String, At)>,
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
    let (me, asked) = (o.look(), matches!(o.replace, Replace::Both));
    // What both changed is put together, unless the result doesn't check.
    let mut join = true;
    let mut tries = 0;
    loop {
        let (now, head) = now_and_head(&mut envs.cb, o.branch).await?.unzip();
        // Who saves a file by its name settles what the branch has two versions of, as the file has
        // it. Who saves all there is may not even have looked at it.
        let held = match head.filter(|_| o.all) {
            Some(head) => envs.cb.branch_set(&head).await?.held.into_iter().map(|h| h.name).collect(),
            None => HashSet::new(),
        };
        let mut all = vec![];
        for file in files {
            let b = now.as_ref().and_then(|now| beside(&mut *envs, notes, *file, o.branch, now.clone(), o.base));
            all.push(match b {
                Some(b) => b.sorted(o, files.len() == 1, &held, join).await?,
                None => Sorted { edit: Edit::of(file), ..Default::default() },
            });
        }
        let base = now.as_ref().map(|now| now.ns.clone());
        let with = EditRequest { author: o.author.into(), intent: o.intent.into(), lints: Some(o.lints.clone()), base, ..Default::default() };
        if all.iter().any(|f| !f.both.is_empty() || !f.older.is_empty()) {
            // What is wrong with the files by themselves has nothing to do with what others changed.
            let own: Vec<&Edit> = all.iter().map(|f| &f.edit).collect();
            if !join && let Err(e) = Edit::check(&own, &mut envs.cb, &with).await {
                return Err(e);
            }
            return Err(refusal(files, &all, &now.unwrap_or_default(), &me, o));
        }
        let edits: Vec<&Edit> = all.iter().flat_map(|f| std::iter::once(&f.edit).chain(f.joined.iter().map(|j| &j.edit))).collect();
        let done = Edit::make(&edits, &mut envs.cb, o.branch, &with).await;
        let left: Vec<Change> = all.iter().flat_map(|f| f.left.iter().map(|(c, _)| c.clone())).collect();
        match done {
            Ok(mut edit) => {
                edit.held.extend(all.iter().flat_map(|f| f.held.clone()));
                notes.begin(o.branch, &now.unwrap_or_default());
                let (gone, away) = remember(&mut envs.cb, notes, files, &all, &edit, o).await;
                let back = going_back(&saves(&me, &files_of(&left), o.branch), o.author, asked, &left);
                edit.warnings.retain(|w| w["file"] != "");
                let joined = all.iter().flat_map(|f| f.joined.iter().map(|j| j.since.0.clone())).collect();
                return Ok(Outcome { edit, left, joined, back, replaced: all.into_iter().flat_map(|f| f.replaced).collect(), gone, away });
            }
            // Somebody saved in between.
            Err(e) if e.code == "stale" && tries < 3 => tries += 1,
            Err(_) if all.iter().any(|f| !f.joined.is_empty()) => join = false,
            Err(mut e) => {
                if !left.is_empty() {
                    let (file, has) = who_has(&left);
                    e.notes.extend(newer(&me, o.branch, &left, true));
                    e.help.push(Help::msg(format!("`{}` brings this into the {file}", pulls(&me, o.branch, &left))));
                    let back = going_back(&o.again(files), o.author, asked, &left);
                    e.help.extend(back.map(|how| Help::msg(format!("`{how}` goes back to what the {file} {has}"))));
                }
                return Err(e);
            }
        }
    }
}

impl Options<'_> {
    /// How what it says looks to whoever saves.
    fn look(&self) -> Look {
        Look { me: Some(self.author.into()), branch: Some(self.here.into()), ..Look::default() }
    }

    /// The command that saves the same files.
    fn again(&self, files: &[File<'_>]) -> String {
        let labels: Vec<&str> = files.iter().filter(|_| !self.all).map(|f| f.label).collect();
        saves(&self.look(), &labels, self.branch)
    }
}

impl Beside<'_> {
    /// What becomes of each part. `alone`: no other file is saved with it. `held`: what the branch
    /// has two versions of, which stays so unless somebody changed it here. `join`: put together what
    /// both changed, where that goes.
    async fn sorted(mut self, o: &Options<'_>, alone: bool, held: &HashSet<String>, join: bool) -> Result<Sorted> {
        let mut done = Sorted { saved: self.saved.clone(), ..Default::default() };
        done.said = Some(self.parts.iter().map(|p| (p.key(), p.digest.clone())).collect());
        let mut out = if held.is_empty() || matches!(o.replace, Replace::Both) { HashSet::new() } else { self.untouched(held).await? };
        out.retain(|i| !matches!(&o.replace, Replace::These(names) if names.contains(&self.parts[*i].key())));
        done.held = self.parts.iter().enumerate().filter(|(i, _)| out.contains(i)).map(|(_, p)| p.name.clone()).collect();
        if !alone && self.as_saved() {
            // Any of it may be left behind by what the others change.
            done.stayed = self.parts.iter().filter(|p| p.is_code()).map(|p| (p.name.clone(), p.key(), self.now.clone())).collect();
            done.edit = Edit { there: true, ..self.edit(&out) };
            return Ok(done);
        }
        if !self.undisturbed() {
            let (mut verdicts, replaced) = self.verdicts(o.author).await?;
            let anew = |(i, v): (usize, &Verdict)| {
                let away = matches!(v, Verdict::Both(c, _) | Verdict::Older(c, _) if matches!(c.became, Became::Renamed(_)));
                (away && o.replace.takes(&self.parts[i], v)).then_some(i)
            };
            let anew: Vec<usize> = verdicts.iter().enumerate().filter_map(anew).collect();
            self.mean(&anew, &mut verdicts);
            for (i, v) in verdicts.into_iter().enumerate() {
                let takes = o.replace.takes(&self.parts[i], &v);
                // A file that has both changes says the same as the two put together.
                if join
                    && !matches!(o.replace, Replace::These(_) if takes)
                    && let Some(joined) = self.join(i, &v).await?
                {
                    out.insert(i);
                    done.joined.push(joined);
                    continue;
                }
                if takes {
                    continue;
                }
                match v {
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
        done.open = self.undecided.iter().filter(|(i, _)| out.contains(i)).map(|(i, at)| (self.parts[*i].key(), at.clone())).collect();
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
        if p.is_code() {
            return code_of(cb, &side.ns, &side.map, name, &self.imports).await;
        }
        let Some(hash) = side.doc_of(&p.what) else { return Ok(None) };
        let text = cb.page_source(&side.ns, name, hash).await?;
        Ok(Some(if self.file.guide.is_some() { text + "\n" } else { shadow_docs::with_docs(&format!("doc {name}"), &text, &IndexMap::new()) }))
    }
}

/// What a file with these imports says for a definition of a version, its docs included.
async fn code_of(cb: &mut Codebase, ns: &NsMap, map: &DocMap, name: &str, imports: &[Import]) -> Result<Option<String>> {
    let Some(hash) = ns.get(name) else { return Ok(None) };
    cb.preload([hash]).await?;
    let Some(text) = cb.written(&cb.naming(ns), name, hash, imports) else { return Ok(None) };
    let (docs, members) = cb.doc_source(ns, map, name).await?.unwrap_or_default();
    Ok(Some(shadow_docs::with_docs(&with_visibility(text, map.public.contains(name)), &docs, &members)))
}

/// Why nothing was saved: what both changed, each at its place, with who did it on the branch and
/// what that has now; and what is older in the files.
fn refusal(files: &[File<'_>], all: &[Sorted], now: &At, me: &Look, o: &Options<'_>) -> Box<ShadowError> {
    let (branch, on, again) = (o.branch, me.on(o.branch), o.again(files));
    let both: Vec<(&File, &Conflict)> = files.iter().zip(all).flat_map(|(f, s)| s.both.iter().map(move |c| (f, c))).collect();
    let older: Vec<Change> = all.iter().flat_map(|s| s.older.clone()).collect();
    let alone = both.len() == 1 && older.is_empty();
    let error = |(file, Conflict { change: c, at, theirs }): &(&File, &Conflict)| {
        let help = match &c.became {
            Became::Deleted => Some(format!("take it out of {} too, or bring it back with `{again} --replace`", file.label)),
            Became::Renamed(to) => Some(format!("call it `{to}` in {} too, or declare another `{}` with `{again} --replace`", file.label, c.name)),
            Became::Taken => Some(format!("give yours another name, or put it in the place of that with `{again} --replace`")),
            Became::Changed | Became::Behind(_) | Became::New => None,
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
        e.help.push(Help::msg(format!("`{}` brings what is newer into the {}", pulls(me, branch, &older), who_has(&older).0)));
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
    let news = !b.differing(&kept).await?.is_empty();
    let edit = Edit { there: !news && b.stayed.is_empty(), ..b.edit(&out) };
    Ok(Draft { edit, left, both, says, news, parts: b.parts })
}

/// Whether it is clear what is in a file: it parses, and has nothing twice.
pub fn reads(file: &File<'_>) -> bool {
    parts_of(file).is_some()
}

/// Whether a branch has all that these files say, and they all that its own files said and it still
/// has: when the project goes over to it, they can stay as they are. `theirs`: the notes about its own.
pub async fn covers(envs: &mut Environments, notes: &Notes, files: &[File<'_>], branch: &str, theirs: &Notes, me: &str) -> Result<bool> {
    if unsaved(envs, notes, files, branch, me).await?.iter().any(|names| names.as_ref().is_none_or(|n| !n.is_empty())) {
        return Ok(false);
    }
    let here: HashSet<String> = files.iter().filter_map(parts_of).flat_map(|(parts, _)| parts.into_iter().map(|p| p.key())).collect();
    let at = now(&mut envs.cb, branch).await?.unwrap_or_default();
    let there = Version::read(&mut envs.cb, &at).await?.keys;
    Ok(theirs.here(branch, None).iter().all(|name| here.contains(name) || !there.contains(name)))
}

/// What each of these files says that the branch doesn't have, by name: definitions, `doc` pages and
/// guides. None of a file that can't be read. If the branch is gone, that is what it didn't have when
/// the files were last saved to it.
pub async fn unsaved(envs: &mut Environments, notes: &Notes, files: &[File<'_>], branch: &str, me: &str) -> Result<Vec<Option<Vec<String>>>> {
    let now = now(&mut envs.cb, branch).await?;
    let at = now.clone().or_else(|| notes.last(branch));
    let mut all = vec![];
    for file in files {
        let Some(mut b) = beside(&mut *envs, notes, *file, branch, at.clone().unwrap_or_default(), None) else {
            all.push(None);
            continue;
        };
        if at.is_none() {
            all.push(Some(b.parts.iter().map(Part::called).collect()));
            continue;
        }
        if b.as_saved() {
            all.push(Some(vec![]));
            continue;
        }
        let mut own: Vec<usize> = (0..b.parts.len()).collect();
        if now.is_some() {
            let verdicts = b.verdicts(me).await?.0;
            own.retain(|i| matches!(verdicts[*i], Verdict::Ours | Verdict::Both(..)));
        }
        let unsaved = b.unsaved(&own).await?;
        all.push(Some(unsaved.into_iter().map(|i| b.parts[i].called()).collect()));
    }
    Ok(all)
}

/// An error in a file.
fn of(file: &File<'_>, mut e: Box<ShadowError>) -> Box<ShadowError> {
    (e.file, e.source) = (Some(file.label.into()), Some(file.text.into()));
    e
}
