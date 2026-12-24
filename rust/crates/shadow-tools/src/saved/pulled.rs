//! What others did on a branch, brought into the files of a project.

use super::change::{Became, Change};
use super::compare::{Beside, Side, Verdict, beside, now_and_head};
use super::gone::note_gone;
use super::marked::{self, Came, Held, Mark, Marked, Whose, with_new_names};
use super::news::{News, missing, news};
use super::notes::{At, Notes, Saved};
use super::parts::{Part, parts_of};
use super::whole::Written;
use super::{File, unreadable};
use crate::nav::Result;
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::error::ShadowError;
use shadow_deploy::env::Environments;
use shadow_deploy::look::Look;
use shadow_lang::comments::kept;
use shadow_lang::surface::Import;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// How much of a branch goes into the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bring {
    /// What changed of what they have.
    Changes,
    /// And what is new on the branch since the project was last brought up to date. These are all
    /// of its files.
    New,
    /// And everything else that no file has.
    All,
}

pub struct Pulling<'a> {
    pub branch: &'a str,
    /// The branch that the files are on so far, if they go over to this one. Nothing in them is
    /// anybody's change then: they become what this branch has.
    pub from: Option<&'a str>,
    /// Who pulls.
    pub me: &'a str,
    pub bring: Bring,
    /// What somebody has to decide on goes into the files, with every version of it, and this says
    /// where those are from. None: it stays as each file has it.
    pub mark: Option<Came<'a>>,
}

/// What the files of a project get of a branch.
#[derive(Default)]
pub struct Pull {
    /// Each of the files, in their order.
    pub files: Vec<Pulled>,
    /// The ones that are new, with what is in them.
    pub made: Vec<(Written, Vec<Change>)>,
    /// The definitions that no file can have, as they still use older versions: each with what of.
    pub behind: Vec<(String, Vec<String>)>,
    /// What is new and stays out: the files have only little of the branch.
    pub out: Vec<String>,
    /// How much of the branch no file has then.
    pub missing: usize,
    at: At,
    /// The project has all of that version then, but for these. None: it got only what changed.
    left: Option<Vec<String>>,
}

/// What one file gets.
#[derive(Default)]
pub struct Pulled {
    /// What the file is to be now. None: it has all that is new.
    pub text: Option<String>,
    /// The files of its assets that are to be written, by the paths that it names them with.
    pub assets: Vec<(String, Vec<u8>)>,
    /// What it takes from the branch of what it had.
    pub took: Vec<Change>,
    /// What both changed: it stays as the file has it.
    pub both: Vec<Change>,
    /// The same, where a save puts both changes together.
    pub fits: Vec<Change>,
    /// What it has now as each side does, or with what all of them did.
    pub marked: Vec<Marked>,
    /// What it had not.
    pub new: Vec<Change>,
    /// It is no file of the branch: there was something in it, and nothing of that is left.
    pub gone: bool,
    note: Option<Saved>,
}

impl Pull {
    /// Note that the project has it now. `paths`: what the notes call the files.
    pub fn keep(self, notes: &Notes, paths: &[&str], branch: &str) {
        for (path, file) in paths.iter().zip(self.files) {
            if let Some(saved) = file.note {
                notes.keep(path, branch, saved);
            }
        }
        for (file, _) in self.made {
            file.keep(notes, branch, &self.at);
        }
        if let Some(left) = self.left {
            notes.see(branch, self.at, left);
        }
    }
}

/// A file with what others changed of what it has.
#[derive(Default)]
pub(super) struct Taken {
    pub(super) text: String,
    pub(super) assets: Vec<(String, Vec<u8>)>,
    pub(super) new: Vec<Change>,
    /// What it has, in order: what the branch calls each, and what the file does.
    pub(super) has: Vec<(String, String)>,
    pub(super) imports: Vec<Import>,
    /// What it was when it was saved before.
    pub(super) saved: Option<Saved>,
    took: Vec<Change>,
    both: Vec<Change>,
    fits: Vec<Change>,
    marks: Vec<Mark>,
    /// What the notes had it say for each.
    noted: HashMap<String, String>,
    /// The ones that the branch has something newer for, and since which version, if that is known.
    since: HashMap<String, Option<At>>,
    /// It went over to another branch.
    over: bool,
    /// What it had there and can't say as this one has it.
    pub(super) out: Vec<String>,
    /// All that it had when it was saved, in order, if it can't be read: it is written anew.
    pub(super) anew: Vec<String>,
}

/// What files don't have of what others did on a branch.
pub async fn pull(envs: &mut Environments, notes: &Notes, files: &[File<'_>], o: &Pulling<'_>) -> Result<Pull> {
    let Some((at, head)) = now_and_head(&mut envs.cb, o.branch).await? else {
        return Err(Box::new(ShadowError::simple("missing", format!("no branch named '{}'", o.branch))));
    };
    let (held, whose) = match &o.mark {
        Some(came) => (marked::held(&mut *envs, notes, files, (o.branch, &at, &head), came).await?, came.whose(&mut envs.cb).await?),
        None => (files.iter().map(|_| HashMap::new()).collect(), HashMap::new()),
    };
    let any_held = held.iter().any(|held| !held.is_empty());
    let read_as: Vec<(String, String)> = held.iter().flat_map(HashMap::values).flat_map(Held::older).collect();
    // Nothing is new, unless somebody asks for what they left out before.
    let as_seen = || notes.seen(o.branch).is_some_and(|seen| seen.at == at);
    let seen = o.from.is_none() && (o.bring == Bring::Changes || o.bring == Bring::New && as_seen());
    let (mut all, mut here) = (vec![], HashSet::new());
    for (file, held) in files.iter().zip(held) {
        let Some(mut b) = beside(&mut *envs, notes, *file, o.from.unwrap_or(o.branch), at.clone(), None) else {
            if let Some(from) = o.from {
                let anew = notes.saved(file.path, from).map(|saved| saved.said.into_keys().collect()).unwrap_or_default();
                all.push(Some(Taken { over: true, anew, ..Default::default() }));
                continue;
            }
            return Err(unreadable(file).unwrap_or_else(|| Box::new(ShadowError::simple("missing", format!("{} can't be read", file.label)))));
        };
        b.read_as.clone_from(&read_as);
        here.extend(b.parts.iter().map(Part::called));
        all.push(if seen && b.as_saved() && !any_held { None } else { Some(b.taken(o, held, &whose).await?) });
    }
    let mut pull = Pull { at: at.clone(), ..Default::default() };
    if seen && o.bring == Bring::New {
        pull.missing = missing(&mut envs.cb, &at, &here).await?;
    } else if !seen {
        let mut taken: Vec<&mut Taken> = all.iter_mut().flatten().collect();
        let News { made, behind, left, out, missing } = news(envs, notes, files, &mut taken, (&at, &read_as, &here), o).await?;
        pull = Pull { made, behind, out, missing, left: Some(left), ..pull };
    }
    let names = |mark: &Mark| (mark.key != mark.name()).then(|| (mark.key.clone(), mark.name().to_string()));
    let mut new_names: Vec<(String, String)> = all.iter().flatten().flat_map(|taken| &taken.marks).filter_map(names).collect();
    // What isn't saved yet may use one by the name that it had, where nothing else is called so now.
    let ns = envs.cb.get_ns(&at.ns).await?;
    let is_free = |name: &String| !ns.contains_key(name) && !all.iter().flatten().flat_map(|taken| &taken.has).any(|(_, key)| key == name);
    let renamed = |c: &Change| if let Became::Renamed(to) = &c.became { Some((c.name.clone(), to.clone())) } else { None };
    new_names.extend(all.iter().flatten().flat_map(|taken| &taken.took).filter_map(renamed).filter(|(was, _)| is_free(was)));
    for (file, taken) in files.iter().zip(all) {
        pull.files.push(match taken {
            Some(taken) => taken.done(envs, notes, file, (&at, o.branch), &new_names).await,
            None => Pulled::default(),
        });
    }
    Ok(pull)
}

impl Beside<'_> {
    /// The file with what others changed of what it has, or with what another branch has. `held`:
    /// what of it the branch has several versions of, for somebody to decide on. `whose`: who did
    /// what came to the branch.
    async fn taken(mut self, o: &Pulling<'_>, mut held: HashMap<String, Held>, whose: &HashMap<String, Whose>) -> Result<Taken> {
        let look = Look { me: Some(o.me.into()), ..Look::default() };
        let over = o.from.is_some();
        let (mut verdicts, unsure) = if over { (self.over().await?, vec![]) } else { self.verdicts(o.me).await? };
        let today = self.side(&self.now.clone()).await?;
        // Where a file has it by its new name already, this is an older copy of it.
        let mut here = self.notes.here(self.branch, &[self.file.path]);
        here.extend(self.parts.iter().map(Part::key));
        for (p, v) in self.parts.iter().zip(&mut verdicts) {
            if let Verdict::Theirs(c, _) | Verdict::Older(c, _) | Verdict::Both(c, _) = v
                && matches!(&c.became, Became::Renamed(to) if here.contains(to))
            {
                c.became = if today.ns.contains_key(&p.name) { Became::Changed } else { Became::Deleted };
            }
        }
        let nl = newline(self.file.text);
        let (mut text, mut assets) = (self.file.text.to_string(), vec![]);
        // What the note says of a part that the branch has a newer one of: since which version.
        let stayed = self.stayed.iter().chain(&self.undecided).map(|(i, at)| (self.parts[*i].key(), Some(at.clone())));
        let mut since: HashMap<String, Option<At>> = unsure.iter().map(|c| (c.name.clone(), None)).chain(stayed).collect();
        let mut has: Vec<Option<(String, String)>> = self.parts.iter().map(|p| Some((p.called(), p.key()))).collect();
        let (mut took, mut both, mut fits, mut out, mut marks) = (vec![], vec![], vec![], vec![], vec![]);
        // From the end, so that the places before it stay right.
        for (i, verdict) in verdicts.into_iter().enumerate().rev() {
            let mark = match (held.remove(&self.parts[i].name), &verdict) {
                (Some(held), _) if self.parts[i].is_code() => self.of_held(i, held, &look).await?,
                (_, Verdict::Both(change, at)) if o.mark.is_some() => self.of_both(i, change, (at.as_ref(), whose), &look).await?,
                _ => None,
            };
            if let Some(mark) = mark {
                has[i] = Some((mark.name().into(), mark.key.clone()));
                marks.push(mark);
                continue;
            }
            let (change, at) = match verdict {
                Verdict::Ours => continue,
                Verdict::Theirs(mut change, at) | Verdict::Older(mut change, at) => match self.newest(&today, i, &mut change).await? {
                    Some((new, asset)) => {
                        let place = self.parts[i].place.clone();
                        match new {
                            // Nobody else has the comments of a file.
                            Some(new) if self.parts[i].is_code() => {
                                let new = kept(&text[place.clone()].replace("\r\n", "\n"), new.trim_end());
                                text.replace_range(place, &new.replace('\n', nl));
                            }
                            Some(new) => text.replace_range(place, &new.trim_end().replace('\n', nl)),
                            None => text.replace_range(whole_lines(&text, place), ""),
                        }
                        match &change.became {
                            Became::Deleted => has[i] = None,
                            Became::Renamed(to) => has[i] = Some((to.clone(), to.clone())),
                            _ => {}
                        }
                        assets.extend(asset);
                        took.push(change);
                        continue;
                    }
                    // What it says of this is another branch's.
                    None if over => {
                        text.replace_range(whole_lines(&text, self.parts[i].place.clone()), "");
                        has[i] = None;
                        out.push(self.parts[i].called());
                        continue;
                    }
                    None => (change, Some(at)),
                },
                Verdict::Both(change, Some(at)) if self.joined(i, &change, &at).await?.is_some() => {
                    since.insert(change.name.clone(), Some(at));
                    fits.push(change);
                    continue;
                }
                Verdict::Both(change, at) => (change, at),
            };
            since.insert(change.name.clone(), at);
            both.push(change);
        }
        if (!out.is_empty() || took.iter().any(|c| c.became == Became::Deleted)) && !text.trim().is_empty() {
            // The last one leaves no empty lines at the end.
            text.truncate(text.trim_end().len());
            text.push_str(nl);
        }
        took.reverse();
        fits.reverse();
        both.extend(unsure);
        both.reverse();
        let noted = self.parts.iter().filter_map(|p| Some((p.key(), self.noted(p)?.0?))).collect();
        let has = has.into_iter().flatten().collect();
        // What it was on another branch says nothing about this one.
        let saved = self.saved.filter(|_| !over);
        Ok(Taken { text, assets, new: vec![], has, imports: self.imports, saved, took, both, fits, marks, noted, since, over, out, anew: vec![] })
    }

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

impl Taken {
    /// What becomes of the project's file, and what is noted about it. `new_names`: what its
    /// definitions use by another name than so far.
    async fn done(self, envs: &mut Environments, notes: &Notes, file: &File<'_>, (at, branch): (&At, &str), new_names: &[(String, String)]) -> Pulled {
        let Taken { mut text, assets, new, saved, took, both, fits, marks, noted, mut since, over, out, anew, .. } = self;
        let mut note = Saved { at: at.clone(), ..Default::default() };
        let known: Vec<(String, Vec<u8>)> = assets.iter().chain(file.assets).cloned().collect();
        let read = |text: &str| parts_of(&File { text, assets: &known, ..*file }).map(|(parts, _)| parts);
        let Some(mut parts) = read(&text) else { return Pulled { both, fits, ..Default::default() } };
        if !new_names.is_empty() {
            let named = with_new_names(text.clone(), &parts, &marks, new_names);
            if let Some(read) = read(&named) {
                (text, parts) = (named, read);
            }
        }
        let its = |c: &Change| if let Became::Renamed(to) = &c.became { to.clone() } else { c.name.clone() };
        let had = !(took.is_empty() && out.is_empty() && anew.is_empty());
        if over && parts.is_empty() && (had || text.trim().is_empty()) {
            return Pulled { text: Some(text), took, gone: true, ..Default::default() };
        }
        let taken: HashSet<String> = took.iter().chain(&new).map(its).collect();
        for p in &parts {
            let key = p.key();
            // What somebody decides goes with the version of now.
            if let Some(mark) = marks.iter().find(|mark| mark.key == key) {
                note.said.insert(mark.name().into(), String::new());
                note.asked.extend(mark.asked.clone().map(|asked| (mark.name().into(), asked)));
                continue;
            }
            note.asked.extend(saved.as_ref().and_then(|old| old.asked.get_key_value(&key)).map(|(k, asked)| (k.clone(), asked.clone())));
            match since.remove(&key) {
                // So a save asks.
                Some(None) => {
                    note.unsure.push(key);
                    continue;
                }
                Some(Some(at)) => {
                    note.own.extend(saved.as_ref().and_then(|old| old.own.get_key_value(&key)).map(|(k, own)| (k.clone(), own.clone())));
                    note.behind.insert(key.clone(), at);
                }
                None => {}
            }
            // What the file changed itself is not what the branch has.
            let as_there = over || taken.contains(&key) || noted.get(&key) == Some(&p.digest);
            note.said.insert(key, if as_there { p.digest.clone() } else { String::new() });
        }
        if let Some(old) = saved {
            note_gone(&mut envs.cb, notes, file.path, branch, &old, &mut note).await;
        }
        let (text, marked) = marked::put(text, &parts, marks);
        let text = (text != file.text).then_some(text);
        Pulled { text, assets, took, both, fits, marked, new, gone: false, note: Some(note) }
    }

    /// What isn't new to the file: what it has, and what it has under an older name.
    pub(super) fn known(&self) -> impl Iterator<Item = &str> {
        let renamed = self.both.iter().filter_map(|c| if let Became::Renamed(to) = &c.became { Some(&**to) } else { None });
        self.has.iter().map(|(key, _)| &**key).chain(renamed).chain(self.marks.iter().flat_map(Mark::names))
    }

    /// Put these into the file: each right below what the file calls so, or at its end.
    pub(super) fn put(&mut self, file: &File<'_>, new: Vec<(Option<String>, String)>) {
        let nl = newline(file.text);
        let known: Vec<(String, Vec<u8>)> = self.assets.iter().chain(file.assets).cloned().collect();
        let parts = parts_of(&File { text: &self.text, assets: &known, ..*file }).map(|(parts, _)| parts).unwrap_or_default();
        let end = self.text.trim_end().len();
        let below = |key: &str| {
            let place = &parts.iter().find(|p| p.key() == key)?.place;
            // What stands behind it on its line is about it.
            let line = self.text[place.end..].find('\n').map_or(self.text.len(), |i| place.end + i);
            let more = self.text[place.end..line].trim_end();
            Some(if more.trim_start().starts_with("//") { place.end + more.len() } else { place.end })
        };
        let mut at: IndexMap<usize, String> = IndexMap::new();
        for (key, text) in new {
            let place = key.as_deref().and_then(below).unwrap_or(end).min(end);
            let all = at.entry(place).or_default();
            all.push_str(&format!("\n\n{}", text.trim_end()));
        }
        at.sort_by(|a, _, b, _| b.cmp(a));
        for (place, mut text) in at {
            let blank = |line: Option<&str>| line.is_some_and(|l| l.trim().is_empty());
            let mut after = self.text[place..].split('\n');
            if place == end {
                self.text.truncate(end);
                text.push('\n');
            } else if !(blank(after.next()) && blank(after.next())) {
                text.push('\n');
            }
            let text = if place == 0 { text.trim_start() } else { &text };
            self.text.insert_str(place, &text.replace('\n', nl));
        }
    }
}

/// How a text ends its lines.
pub(super) fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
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
