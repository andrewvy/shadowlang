//! A version of a branch with what the files change, before anybody saves them.

use super::files::{Text, Written};
use super::store::Drafts;
use crate::with_source;
use crate::workspace::{Error, R, err};
use indexmap::IndexMap;
use shadow_codebase::{EditRequest, Hole, NsMap, Todo, libs_of};
use shadow_core::ast::{Def, Type};
use shadow_deploy::env::{Environments, gives_routes};
use shadow_deploy::records::TestResult;
use shadow_lang::lint::LintConfig;
use shadow_tools::saved::{self, File, Notes};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

/// Puts the files on a copy of the branch, one after the other.
pub struct Drafter {
    pub envs: Environments,
    pub drafts: Arc<Drafts>,
    pub branch: String,
    /// What the copy is called. No branch that somebody makes has a name like that.
    pub draft: String,
    pub me: String,
    notes: Notes,
    lints: LintConfig,
    /// What each file said when it last fitted, by its path, in the order in which they did.
    fitted: IndexMap<String, Rc<Text>>,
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
    /// The files that don't fit, and why.
    pub wrong: Vec<(usize, Error)>,
    /// What still uses the version before of something, and what isn't filled in yet.
    pub todos: Vec<Todo>,
    pub holes: Vec<Hole>,
}

/// The function that gives the routes.
pub enum Router {
    Is(String),
    /// There is none, and maybe a function that can answer a request.
    Missing(Option<String>),
    /// Any of these could be it.
    Several(Vec<String>),
}

/// Whether a function with this type can answer a browser that asks for a page.
fn is_page(sig: &Type) -> bool {
    let Type::Fn { params, ret, .. } = sig else { return false };
    let page = matches!(&**ret, Type::Response) || matches!(&**ret, Type::Named { h, .. } if h == "Html");
    page && matches!(params.as_slice(), [] | [Type::Request])
}

pub fn store_err(e: shadow_store::StoreError) -> Error {
    err("store", e.to_string())
}

impl Drafter {
    pub fn new(envs: Environments, drafts: Arc<Drafts>, notes: Notes, branch: &str, me: &str, lints: LintConfig) -> Drafter {
        let draft = format!("{branch}+draft");
        Drafter { envs, drafts, branch: branch.into(), draft, me: me.into(), notes, lints, fitted: IndexMap::new(), beside: HashMap::new() }
    }

    /// Have the branch as the project has it now. Whether it moved.
    pub async fn follow(&mut self) -> R<bool> {
        let moved = self.drafts.follow(&self.branch).await.map_err(store_err)?;
        if moved {
            self.beside.clear();
        }
        Ok(moved)
    }

    /// The version that the branch is at.
    pub async fn at(&mut self) -> R<String> {
        self.envs.cb.ns_hash_of(&self.branch).await
    }

    /// The branch with these files. One that doesn't fit is there as it was when it last did, so
    /// that what the others change is seen.
    pub async fn make(&mut self, files: &[Written]) -> R<Drafted> {
        self.drafts.forget(&self.draft).await.map_err(store_err)?;
        self.envs.cb.fork(&self.branch, &self.draft).await?;
        self.fitted.retain(|path, _| files.iter().any(|w| w.path == *path && w.text.is_some()));
        let mut out = Drafted { files: vec![None; files.len()], ..Default::default() };
        let mut waiting: Vec<(usize, Rc<Text>)> = files.iter().enumerate().filter_map(|(i, w)| Some((i, w.text.clone()?))).collect();
        // What fitted after another needs that, as a rule.
        waiting.sort_by_key(|(i, _)| self.nth(&files[*i].path));
        let mut fitted = IndexMap::new();
        let mut earlier: HashSet<usize> = HashSet::new();
        while !waiting.is_empty() {
            let (before, mut wrong, mut still) = (waiting.len(), vec![], vec![]);
            for (i, text) in waiting {
                match self.put(&files[i], &text, &mut out).await {
                    Ok(beside) => {
                        fitted.insert(files[i].path.clone(), text);
                        out.files[i] = Some(beside);
                    }
                    Err(e) if e.code == "store" => return Err(e),
                    Err(e) => {
                        wrong.push((i, e));
                        still.push((i, text));
                    }
                }
            }
            waiting = still;
            if waiting.len() < before {
                continue;
            }
            // Nothing more fits. What one of them said before may be all that another needs.
            let next = waiting.iter().map(|(i, _)| *i).find(|i| !earlier.contains(i) && self.fitted.contains_key(&files[*i].path));
            let Some(i) = next else {
                out.wrong = wrong;
                break;
            };
            earlier.insert(i);
            let text = self.fitted[&files[i].path].clone();
            // By now it may not fit any more either.
            _ = self.put(&files[i], &text, &mut out).await;
        }
        for (path, text) in std::mem::take(&mut self.fitted) {
            fitted.entry(path).or_insert(text);
        }
        self.fitted = fitted;
        let known = |path: &str, text: &Rc<Text>| {
            let now = files.iter().filter(|w| w.path == path).filter_map(|w| w.text.as_ref());
            now.chain(self.fitted.get(path)).any(|t| Rc::ptr_eq(t, text))
        };
        self.beside.iter_mut().for_each(|(path, of)| of.retain(|(text, _)| known(path, text)));
        out.ns = self.envs.cb.ns_hash_of(&self.draft).await?;
        out.names = self.envs.cb.get_ns(&out.ns).await?;
        let last: HashMap<String, usize> = out.todos.iter().enumerate().map(|(i, t)| (t.name.clone(), i)).collect();
        let mut nth = 0..;
        out.todos.retain(|t| nth.next() == last.get(&t.name).copied() && out.names.get(&t.name) == Some(&t.hash));
        out.holes.retain(|h| out.names.contains_key(&h.def));
        Ok(out)
    }

    /// How many files came before this one, so that it fitted.
    pub fn nth(&self, path: &str) -> usize {
        self.fitted.get_index_of(path).unwrap_or(usize::MAX)
    }

    /// Put what a file changes into the draft.
    async fn put(&mut self, w: &Written, text: &Rc<Text>, out: &mut Drafted) -> R<Rc<saved::Draft>> {
        let known = self.beside.get(&w.path).and_then(|of| of.iter().find(|(t, _)| Rc::ptr_eq(t, text)));
        let beside = match known {
            Some((_, beside)) => beside.clone(),
            None => {
                let file = File { path: &w.path, label: &w.label, text: &text.source, assets: &text.assets, guide: None };
                let beside = Rc::new(saved::draft(&mut self.envs, &self.notes, file, &self.branch, &self.me, &self.lints).await?);
                self.beside.entry(w.path.clone()).or_default().push((text.clone(), beside.clone()));
                beside
            }
        };
        if let Some(edit) = &beside.edit {
            let edit = EditRequest { author: self.me.clone(), ..edit.clone() };
            let done = self.envs.cb.edit(&self.draft, &edit).await.map_err(with_source(&text.source, &w.label))?;
            out.todos.extend(done.todos);
            out.holes.extend(done.holes);
        }
        Ok(beside)
    }

    /// The function that gives the routes, where nobody said which.
    pub async fn router(&mut self, names: &NsMap) -> R<Router> {
        let cb = &mut self.envs.cb;
        cb.load_ns(names).await?;
        let libs = libs_of(names, cb);
        let own = |name: &str| !name.split_once('.').is_some_and(|(alias, _)| libs.contains_key(alias));
        let (mut all, mut pages) = (vec![], vec![]);
        for (name, hash) in names.iter().filter(|(name, _)| own(name)) {
            let Def::Fn(f) = &*cb.def(hash) else { continue };
            if gives_routes(f) {
                all.push((name.clone(), hash.clone()));
            } else if is_page(&f.sig) {
                pages.push(name.clone());
            }
        }
        if all.iter().any(|(name, _)| name == "router") {
            return Ok(Router::Is("router".into()));
        }
        // One can put others together.
        let mut under: HashSet<String> = HashSet::new();
        for (name, hash) in all.iter().filter(|_| all.len() > 1) {
            under.extend(cb.reach(names, name, hash).await?.into_iter().map(|(used, _)| used).filter(|used| used != name));
        }
        let top: Vec<String> = all.into_iter().map(|(name, _)| name).filter(|name| !under.contains(name)).collect();
        Ok(match top.len() {
            0 => Router::Missing(pages.iter().find(|p| *p == "home").or(pages.first()).cloned()),
            1 => Router::Is(top[0].clone()),
            _ => Router::Several(top),
        })
    }

    /// How the tests of a version do, and why some fail.
    pub async fn tests(&mut self, names: &NsMap) -> R<Vec<TestResult>> {
        let mut tests = self.envs.run_tests(names).await?;
        self.envs.say_why(names, &mut tests).await;
        Ok(tests)
    }
}
