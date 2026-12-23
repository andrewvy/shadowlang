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
mod whole;

pub use change::{Became, Change, grouped, newer, older, on, replacing};
pub use made::Edit;
pub use notes::Notes;
pub use whole::{Whole, Written, whole};

use crate::nav::Result;
use change::going_back;
use compare::{Beside, Side, Verdict, beside};
use indexmap::IndexMap;
use notes::{At, Saved};
use parts::{Part, blank, name_span, parts_of};
use serde_json::{Map, Value, json};
use shadow_codebase::{EditRequest, EditResult, with_visibility};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_deploy::env::Environments;
use shadow_deploy::look::Look;
use shadow_lang::lint::{Level, LintConfig};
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
    /// The version that the file was changed from, for whoever says it.
    pub base: Option<&'a str>,
    pub author: &'a str,
    pub intent: &'a str,
    pub lints: LintConfig,
    pub replace: Replace,
}

/// What a save of a file did.
pub struct Outcome {
    pub edit: EditResult,
    /// What the branch has newer than the file: it stays.
    pub left: Vec<Change>,
    /// The command that goes back to what the file has of that, if somebody may want to.
    pub back: Option<String>,
    /// What somebody else changed last and the file replaced. It was never saved here before, so
    /// nothing tells whether it has that change.
    pub replaced: Vec<Change>,
    /// What the file had once and has no more. The branch still does.
    pub gone: Vec<String>,
}

/// A part that a save leaves as the branch has it, and the version that the file has it from.
type Left = (usize, Change, At);

/// An edit with this text of a file.
fn request(file: &File<'_>, text: String, lints: &LintConfig) -> EditRequest {
    let edit = EditRequest { lints: Some(lints.clone()), ..Default::default() };
    match file.guide {
        Some(guide) => EditRequest { guides: [(guide.to_string(), text)].into_iter().collect(), ..edit },
        None => EditRequest { source: Some(text), assets: file.assets.to_vec(), ..edit },
    }
}

/// An edit without these places of its text.
fn without(edit: &EditRequest, places: &[Range<usize>]) -> EditRequest {
    // What is left out may be all that uses a name from the top of the file.
    let mut lints = edit.lints.clone().unwrap_or_default();
    lints.levels.get_or_insert_default().insert("unused_import".into(), Level::Allow);
    EditRequest { source: edit.source.as_ref().map(|text| blank(text, places)), lints: Some(lints), ..edit.clone() }
}

/// Save a file to a branch: what it changed, and nothing of what somebody else did since.
pub async fn save(envs: &mut Environments, notes: &Notes, file: File<'_>, o: &Options<'_>) -> Result<Outcome> {
    let asked = |req: EditRequest| EditRequest { author: o.author.into(), intent: o.intent.into(), ..req };
    for tries in 0.. {
        let Some(mut b) = beside(&mut *envs, notes, file, o.branch, o.base).await? else {
            // The edit says why.
            let edit = envs.cb.edit(o.branch, &asked(request(&file, file.text.into(), &o.lints))).await?;
            return Ok(Outcome { edit, left: vec![], back: None, replaced: vec![], gone: vec![] });
        };
        let (left, replaced) = if b.undisturbed() { (vec![], vec![]) } else { b.sort_out(o).await? };
        let out = left.iter().map(|(i, ..)| *i).chain(b.unread(&o.replace).await?).collect();
        let mut edit = b.without(&out, &o.lints);
        edit.request = EditRequest { base: Some(b.now.ns.clone()), ..asked(edit.request) };
        let done = edit.make(&mut b.envs.cb, o.branch).await;
        let gone = if let Ok(edit) = &done { b.remember(edit, &left).await } else { vec![] };
        let left: Vec<Change> = left.into_iter().map(|(_, c, _)| c).collect();
        let back = going_back(o.author, matches!(o.replace, Replace::Both), file.label, o.branch, &left);
        match done {
            Ok(edit) => return Ok(Outcome { edit, left, back, replaced, gone }),
            // Somebody saved in between.
            Err(e) if e.code == "stale" && tries < 3 => {}
            Err(mut e) => {
                if !left.is_empty() {
                    e.notes.extend(newer(&Look { me: Some(o.author.into()), ..Look::default() }, file.label, o.branch, &left, true));
                    e.help.push(Help::msg(format!("`shadow pull {}{}` brings this into the file", file.label, on(o.branch))));
                    e.help.extend(back.map(|how| Help::msg(format!("`{how}` goes back to what the file has"))));
                }
                return Err(e);
            }
        }
    }
    unreachable!("the last try returns")
}

impl Beside<'_> {
    /// What stays as the branch has it, and what a file that was never saved here replaces.
    /// Refused if both changed something.
    async fn sort_out(&mut self, o: &Options<'_>) -> Result<(Vec<Left>, Vec<Change>)> {
        let (mut verdicts, mut replaced) = self.verdicts(o.author).await?;
        let anew = |(i, v): (usize, &Verdict)| {
            let away = matches!(v, Verdict::Both(c, _) | Verdict::Older(c, _) if matches!(c.became, Became::Renamed(_)));
            (away && o.replace.takes(&self.parts[i], v)).then_some(i)
        };
        let anew: Vec<usize> = verdicts.iter().enumerate().filter_map(anew).collect();
        self.mean(&anew, &mut verdicts);
        let (mut left, mut both, mut older) = (vec![], vec![], vec![]);
        for (i, v) in verdicts.into_iter().enumerate().filter(|(i, v)| !o.replace.takes(&self.parts[*i], v)) {
            match v {
                Verdict::Ours => {}
                Verdict::Theirs(change, at) => left.push((i, change, at)),
                Verdict::Older(change, _) => older.push(change),
                Verdict::Both(change, _) => both.push((i, change)),
            }
        }
        if !both.is_empty() || !older.is_empty() {
            return Err(self.refusal(&both, &older, o.author).await?);
        }
        match &o.replace {
            Replace::Nothing => {}
            Replace::Both => replaced.clear(),
            Replace::These(names) => replaced.retain(|c| !names.contains(&c.name)),
        }
        Ok((left, replaced))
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
    fn without(&self, out: &HashSet<usize>, lints: &LintConfig) -> Edit {
        if self.file.guide.is_some() && !out.is_empty() {
            return Edit::default();
        }
        let place = |i: &usize| self.parts[*i].place.clone();
        let whole = request(&self.file, self.file.text.into(), lints);
        let request = if out.is_empty() { whole } else { without(&whole, &out.iter().map(place).collect::<Vec<_>>()) };
        Edit { request, stayed: self.stayed.iter().map(|(i, _)| (self.parts[*i].name.clone(), place(i))).collect() }
    }

    /// What both changed, each at its place, with who did it on the branch and what that has now;
    /// and what is older in the file.
    async fn refusal(&mut self, both: &[(usize, Change)], older: &[Change], me: &str) -> Result<Box<ShadowError>> {
        let look = Look { me: Some(me.into()), ..Look::default() };
        let (branch, label, on) = (self.branch, self.file.label, on(self.branch));
        let today = self.side(&self.now.clone()).await?;
        let alone = both.len() == 1 && older.is_empty();
        let mut errors = vec![];
        for (i, c) in both {
            let help = match &c.became {
                Became::Deleted => Some(format!("take it out of {label} too, or bring it back with `shadow save {label}{on} --replace`")),
                Became::Renamed(to) => Some(format!("call it `{to}` in {label} too, or declare another `{}` with `shadow save {label}{on} --replace`", c.name)),
                Became::Taken => Some(format!("give yours another name, or put it in the place of that with `shadow save {label}{on} --replace`")),
                Became::Changed | Became::Behind(_) => None,
            };
            let mut notes: Vec<String> = c.said(&look).into_iter().map(|said| format!("on {branch}: {said}")).collect();
            let name = if let Became::Renamed(to) = &c.became { to.clone() } else { self.parts[*i].name.clone() };
            if let Some(text) = self.text_of(&today, *i, &name).await? {
                let more = if help.is_some() || alone { "\n" } else { "" };
                notes.push(match text.lines().count() {
                    ..=SHOWN if self.file.guide.is_none() => format!("{branch} has it as\n\n{}{more}", indent(&text)),
                    _ => format!("`{}{on}` shows what {branch} has", c.shown_by()),
                });
            }
            let parts = DiagParts::default().id("S0501").span(name_span(self.file.text, &self.parts[*i])).notes(notes);
            let mut e = ShadowError::new("stale", c.both(label, branch), None, Map::new(), parts);
            e.help.extend(help.map(Help::msg));
            errors.push(e);
        }
        let conflicts: Vec<Value> = both.iter().map(|(_, c)| c).chain(older).map(Change::to_json).collect();
        let mut e = if alone {
            errors.remove(0)
        } else {
            let says = match both.len() {
                0 => format!("{label} is older than {branch}, so nothing was saved"),
                n if older.is_empty() => format!("{n} definitions were changed here and on {branch}, so nothing was saved"),
                _ => format!("{label} is older than {branch} and has changes of its own, so nothing was saved"),
            };
            let mut all = ShadowError::simple("stale", says);
            all.notes = newer(&look, label, branch, older, false);
            if !errors.is_empty() {
                all.detail.insert("errors".into(), errors.iter().map(ShadowError::to_json).collect());
            }
            all
        };
        e.detail.insert("conflicts".into(), Value::Array(conflicts));
        e.detail.insert("current".into(), json!(self.now.ns));
        let mut helps = vec![];
        if !older.is_empty() {
            helps.push(format!("`shadow pull {label}{on}` brings what is newer into the file"));
        }
        if both.iter().any(|(_, c)| c.became == Became::Changed) {
            helps.push(format!("put both changes into {label}, then `shadow save {label}{on} --replace`"));
        } else if older.iter().any(|c| c.by.is_some() || c.docs_only) {
            helps.push(format!("to go back to what the file has, `shadow save {label}{on} --replace`"));
        }
        e.help.extend(helps.into_iter().map(Help::msg));
        Ok(Box::new(e))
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

    /// Note what the file says now that this edit is on the branch. Returns what it has no more,
    /// though the branch does.
    async fn remember(&mut self, edit: &EditResult, left: &[Left]) -> Vec<String> {
        let mut new = Saved { at: At { ns: edit.result.clone(), docs: edit.doc_map.clone() }, ..Default::default() };
        new.said = self.parts.iter().map(|p| (p.key(), p.digest.clone())).collect();
        let stays = self.stayed.iter().filter(|(i, _)| edit.todos.iter().any(|t| t.name == self.parts[*i].name));
        let behind = left.iter().map(|(i, _, at)| (i, at)).chain(stays.map(|(i, at)| (i, at)));
        new.behind = behind.map(|(i, at)| (self.parts[*i].key(), at.clone())).collect();
        let gone = self.gone(&mut new).await;
        self.notes.keep(self.file.path, self.branch, new);
        gone
    }

    /// Note what the file has no more, though the branch does. Returns what it lost since the last
    /// time.
    async fn gone(&mut self, new: &mut Saved) -> Vec<String> {
        let Some(old) = &self.saved else { return vec![] };
        let known = |name: &String| Some((name.clone(), old.gone.get(name).or_else(|| Some(old.of(name)?.1))?.clone()));
        let mut gone: IndexMap<String, At> = old.gone.keys().chain(old.said.keys()).filter(|n| !new.said.contains_key(*n)).filter_map(known).collect();
        if gone.is_empty() {
            return vec![];
        }
        let Ok(ns) = self.envs.cb.get_ns(&new.at.ns).await else { return vec![] };
        let others = self.notes.others(self.file.path, self.branch);
        gone.retain(|name, _| ns.contains_key(name) && !others.iter().any(|o| o.said.contains_key(name)));
        new.gone = gone;
        let newly: Vec<String> = new.gone.keys().filter(|n| !old.gone.contains_key(*n)).cloned().collect();
        // One that has the rest as it was lost them. One with something else in it was only ever
        // a place to write a change down.
        let kept: Vec<bool> = old.said.iter().filter_map(|(n, said)| Some(new.said.get(n)? == said)).collect();
        if kept.contains(&true) || kept.len() > newly.len() { newly } else { vec![] }
    }
}

fn indent(text: &str) -> String {
    text.lines().map(|l| if l.is_empty() { String::new() } else { format!("      {l}") }).collect::<Vec<_>>().join("\n")
}

// ---------- drafts ----------

/// A file as it would be on a branch, for whoever tries it out before saving it.
pub struct Draft {
    /// What it changes there. None: the branch has all of it.
    pub edit: Option<Edit>,
    /// What the file has as it was on the branch before. The draft has it as it is there now.
    pub left: Vec<Change>,
    /// What both changed. The draft has it as it is in the file.
    pub both: Vec<Change>,
    /// What the file says for each of its definitions, in short, to tell which ones change.
    pub says: IndexMap<String, String>,
}

/// What a file changes on a branch, which [`save`] would refuse where others changed the same.
/// It says what is wrong with the file only when that is made.
pub async fn draft(envs: &mut Environments, notes: &Notes, file: File<'_>, branch: &str, me: &str, lints: &LintConfig) -> Result<Draft> {
    let Some(mut b) = beside(envs, notes, file, branch, None).await? else {
        let edit = Edit { request: request(&file, file.text.into(), lints), stayed: vec![] };
        return Ok(Draft { edit: Some(edit), left: vec![], both: vec![], says: IndexMap::new() });
    };
    let says = b.parts.iter().map(|p| (p.key(), p.digest.clone())).collect();
    if b.as_saved() {
        return Ok(Draft { edit: None, left: vec![], both: vec![], says });
    }
    let (mut left, mut both): (Vec<Left>, _) = (vec![], vec![]);
    for (i, whose) in b.verdicts(me).await?.0.into_iter().enumerate() {
        match whose {
            Verdict::Ours => {}
            Verdict::Theirs(change, at) | Verdict::Older(change, at) => left.push((i, change, at)),
            Verdict::Both(change, _) => both.push(change),
        }
    }
    let kept: Vec<usize> = (0..b.parts.len()).filter(|i| !left.iter().any(|(l, ..)| l == i)).collect();
    let out = left.iter().map(|(i, ..)| *i).collect();
    let edit = if !b.stayed.is_empty() || b.differs(&kept).await? { Some(b.without(&out, lints)) } else { None };
    Ok(Draft { edit, left: left.into_iter().map(|(_, c, _)| c).collect(), both, says })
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
    let Some(mut b) = beside(envs, notes, file, branch, None).await? else {
        shadow_lang::parse_file(file.text)?;
        let why = format!("{} has a definition twice, or there is no branch named '{branch}'", file.label);
        return Err(Box::new(ShadowError::simple("missing", why)));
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
    b.gone(&mut note).await;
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
