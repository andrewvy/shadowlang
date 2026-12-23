//! A version of a branch with what the files change, before anybody saves them.

use super::files::{Text, Written};
use super::store::Drafts;
use crate::workspace::{Error, R, err};
use serde_json::Value;
use shadow_codebase::{EditRequest, Hole, NsMap, Todo};
use shadow_deploy::env::Environments;
use shadow_deploy::records::TestResult;
use shadow_lang::lint::LintConfig;
use shadow_tools::saved::{self, Edit, File, Notes, by_file};
use shadow_tools::workbench::split_doc;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// Puts the files on a copy of the branch, all of them at once.
pub struct Drafter {
    pub envs: Environments,
    pub drafts: Arc<Drafts>,
    pub branch: String,
    /// What the copy is called.
    pub draft: String,
    pub me: String,
    notes: Notes,
    lints: LintConfig,
    /// What each file said when it last fitted, by its path.
    fitted: HashMap<String, Rc<Text>>,
    /// What texts change on the branch as it is.
    beside: HashMap<String, Vec<Beside>>,
}

/// A text, and what it changes on the branch.
type Beside = (Rc<Text>, Rc<saved::Draft>);

/// A version with what the files change.
#[derive(Default)]
pub struct Drafted {
    pub ns: String,
    pub names: NsMap,
    /// What each file changes. None: it is gone, or not there as it is now.
    pub files: Vec<Option<Rc<saved::Draft>>>,
    /// The files that the branch doesn't have as they are.
    pub unsaved: Vec<usize>,
    /// The files that don't fit, and why.
    pub wrong: Vec<(usize, Error)>,
    /// Those that aren't there only because these don't.
    pub waits: Vec<usize>,
    /// What still uses the version before of something, and what isn't filled in yet.
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
}

/// A file on its way into a draft.
struct Put {
    /// Its place among the files.
    i: usize,
    /// What it changes as it is now. None: it doesn't parse.
    now: Option<Rc<saved::Draft>>,
    /// And as it was when it last fitted, if it was another then.
    before: Option<Rc<saved::Draft>>,
    /// It fitted as it is now: whatever is wrong with it comes from another.
    same: bool,
    /// What it declares, as far as that is seen where it doesn't parse.
    names: HashSet<String>,
    stands: Stands,
}

/// How a file is in the draft.
#[derive(Clone, Copy, PartialEq)]
enum Stands {
    Now,
    Before,
    /// The branch has its definitions as it has them.
    Out,
}

impl Put {
    fn draft(&self) -> Option<&Rc<saved::Draft>> {
        match self.stands {
            Stands::Now => self.now.as_ref(),
            Stands::Before => self.before.as_ref(),
            Stands::Out => None,
        }
    }

    fn go_back(&mut self) {
        self.stands = if self.stands == Stands::Now && self.before.is_some() { Stands::Before } else { Stands::Out };
    }

    /// Whether an error of this file only says that another isn't there as it is now.
    fn only_misses(&self, away: &HashSet<&str>, e: &Value) -> bool {
        let Some(now) = &self.now else { return false };
        match e.get("def").and_then(Value::as_str) {
            Some(def) => away.iter().any(|n| *n == def || now.uses(def, n)),
            // Two files have the same name.
            None => now.says.keys().any(|n| away.contains(&**n)),
        }
    }
}

/// After an error: note what is wrong with which file, and take back as little as lets the rest fit.
fn take_back(puts: &mut [Put], labels: &[&str], e: &Error, wrong: &mut Vec<(usize, Error)>) {
    let mut named = vec![];
    let mut defs: Vec<(usize, String)> = vec![];
    {
        // What the others miss of files that aren't there as they are now.
        let away: HashSet<&str> = puts.iter().filter(|p| p.stands != Stands::Now).flat_map(|p| p.names.iter().map(String::as_str)).collect();
        for (label, mut e) in by_file(e) {
            let Some(at) = puts.iter().position(|p| p.draft().is_some() && Some(labels[p.i]) == label.as_deref()) else { continue };
            let p = &puts[at];
            named.push(at);
            let mut all = match e.detail.shift_remove("errors") {
                Some(Value::Array(all)) => all,
                _ => vec![e.to_json()],
            };
            defs.extend(all.iter().filter_map(|e| Some((at, e["def"].as_str()?.to_string()))));
            all.retain(|e| !p.only_misses(&away, e));
            if p.stands == Stands::Now && !all.is_empty() && wrong.iter().all(|(i, _)| *i != p.i) {
                e.detail.insert("errors".into(), Value::Array(all));
                wrong.push((p.i, e));
            }
        }
    }
    let at = |which: &dyn Fn(usize) -> bool| (0..puts.len()).filter(|at| puts[*at].draft().is_some() && which(*at)).collect::<Vec<_>>();
    let changed = |at: usize| puts[at].stands == Stands::Now && !puts[at].same;
    let used = |at: usize, (k, def): &(usize, String)| puts[at].names.iter().any(|n| n == def || puts[*k].draft().is_some_and(|d| d.uses(def, n)));
    // One that somebody has changed, and that is wrong itself or changes what is used there. Then
    // all that are changed, and at last those that don't fit though they did.
    let back = [
        at(&|at| changed(at) && named.contains(&at)),
        at(&|at| changed(at) && defs.iter().any(|d| used(at, d))),
        at(&changed),
        at(&|at| named.contains(&at)),
        at(&|_| true),
    ];
    let back = back.into_iter().find(|these| !these.is_empty()).unwrap_or_default();
    if let (Some(first), true) = (back.first(), wrong.is_empty()) {
        // It names no file.
        wrong.push((puts[*first].i, e.clone()));
    }
    back.into_iter().for_each(|at| puts[at].go_back());
}

/// No branch that somebody makes has a name like that.
fn draft_of(branch: &str) -> String {
    format!("{branch}+draft")
}

pub fn store_err(e: shadow_store::StoreError) -> Error {
    err("store", e.to_string())
}

impl Drafter {
    pub fn new(envs: Environments, drafts: Arc<Drafts>, notes: Notes, branch: &str, me: &str, lints: LintConfig) -> Drafter {
        Drafter { envs, drafts, branch: branch.into(), draft: draft_of(branch), me: me.into(), notes, lints, fitted: HashMap::new(), beside: HashMap::new() }
    }

    /// Have the branch as the project has it now. Whether it moved.
    pub async fn follow(&mut self) -> R<bool> {
        let moved = self.drafts.follow(&self.branch).await.map_err(store_err)?;
        if moved {
            self.beside.clear();
        }
        Ok(moved)
    }

    /// Go over to another branch.
    pub async fn go_to(&mut self, branch: &str) -> R<()> {
        self.drafts.follow(branch).await.map_err(store_err)?;
        self.envs.cb.ns_hash_of(branch).await?;
        self.drafts.forget(&self.draft).await.map_err(store_err)?;
        (self.branch, self.draft) = (branch.into(), draft_of(branch));
        self.fitted.clear();
        self.beside.clear();
        Ok(())
    }

    /// The version that the branch is at.
    pub async fn at(&mut self) -> R<String> {
        self.envs.cb.ns_hash_of(&self.branch).await
    }

    /// The branch with these files, as one change: they may need each other. One that doesn't fit is
    /// there as it was when it last did, so that what the others change is seen.
    pub async fn make(&mut self, files: &[Written]) -> R<Drafted> {
        self.drafts.forget(&self.draft).await.map_err(store_err)?;
        self.envs.cb.fork(&self.branch, &self.draft).await?;
        self.fitted.retain(|path, _| files.iter().any(|w| w.path == *path && w.text.is_some()));
        let mut out = Drafted { files: vec![None; files.len()], ..Default::default() };
        let mut puts = vec![];
        for (i, w) in files.iter().enumerate() {
            let Some(text) = &w.text else { continue };
            let now = match self.beside(w, text).await {
                Ok(draft) => Some(draft),
                Err(e) if e.code == "store" => return Err(e),
                Err(e) => {
                    out.wrong.push((i, e));
                    None
                }
            };
            let fitted = self.fitted.get(&w.path).cloned();
            let same = fitted.as_ref().is_some_and(|t| t == text) || now.as_ref().is_some_and(|d| d.is_there());
            let before = match fitted.filter(|t| t != text) {
                Some(t) => self.beside(w, &t).await.ok(),
                None => None,
            };
            let mut names: HashSet<String> = before.iter().chain(&now).flat_map(|d| d.says.keys().cloned()).collect();
            if now.is_none() {
                names.extend(split_doc(&text.source, &self.branch).chunks.into_iter().filter_map(|c| c.name));
            }
            let mut p = Put { i, now, before, same, names, stands: Stands::Now };
            if p.now.is_none() {
                p.go_back();
            }
            puts.push(p);
        }
        let labels: Vec<&str> = files.iter().map(|w| w.label.as_str()).collect();
        let with = EditRequest { author: self.me.clone(), lints: Some(self.lints.clone()), ..Default::default() };
        let made = loop {
            let edits: Vec<&Edit> = puts.iter().filter_map(|p| Some(&p.draft()?.edit)).collect();
            if edits.is_empty() {
                break None;
            }
            match Edit::make(&edits, &mut self.envs.cb, &self.draft, &with).await {
                Ok(done) => break Some(done),
                Err(e) if e.code == "store" => return Err(e),
                Err(e) => take_back(&mut puts, &labels, &e, &mut out.wrong),
            }
        };
        out.wrong.sort_by_key(|(i, _)| *i);
        for p in &puts {
            let (w, wrong) = (&files[p.i], out.wrong.iter().any(|(i, _)| *i == p.i));
            if p.now.as_ref().is_none_or(|now| now.news || p.stands == Stands::Now && made.as_ref().is_some_and(|done| now.brings(done))) {
                out.unsaved.push(p.i);
            }
            if p.stands != Stands::Now {
                out.waits.extend((!wrong).then_some(p.i));
                continue;
            }
            out.files[p.i].clone_from(&p.now);
            self.fitted.extend(w.text.clone().map(|text| (w.path.clone(), text)));
        }
        let known = |path: &str, text: &Rc<Text>| {
            let now = files.iter().filter(|w| w.path == path).filter_map(|w| w.text.as_ref());
            now.chain(self.fitted.get(path)).any(|t| Rc::ptr_eq(t, text))
        };
        self.beside.iter_mut().for_each(|(path, of)| of.retain(|(text, _)| known(path, text)));
        out.ns = self.envs.cb.ns_hash_of(&self.draft).await?;
        out.names = self.envs.cb.get_ns(&out.ns).await?;
        (out.todos, out.holes) = made.map(|done| (done.todos, done.holes)).unwrap_or_default();
        Ok(out)
    }

    /// What a text changes on the branch as it is.
    async fn beside(&mut self, w: &Written, text: &Rc<Text>) -> R<Rc<saved::Draft>> {
        if let Some((_, known)) = self.beside.get(&w.path).into_iter().flatten().find(|(t, _)| Rc::ptr_eq(t, text)) {
            return Ok(known.clone());
        }
        let file = File { path: &w.path, label: &w.label, text: &text.source, assets: &text.assets, guide: None };
        let draft = Rc::new(saved::draft(&mut self.envs, &self.notes, file, &self.branch, &self.me).await?);
        self.beside.entry(w.path.clone()).or_default().push((text.clone(), draft.clone()));
        Ok(draft)
    }

    /// How the tests of a version do, and why some fail.
    pub async fn tests(&mut self, names: &NsMap) -> R<Vec<TestResult>> {
        let mut tests = self.envs.run_tests(names).await?;
        self.envs.say_why(names, &mut tests).await;
        Ok(tests)
    }
}
