//! `shadow switch <branch>`: the folder of a project goes over to another branch, and commands are
//! about that one from then on. Its files become that branch's. What they said that nobody had
//! saved stays with the branch they were on, and comes back with it; a new branch takes it along.

mod shelf;

pub use shelf::{Files, go_along, recover};

use crate::clone::{check_path, has_no_code, in_the_way, left_out, stayed};
use crate::flags::quoted;
use crate::marks::still_open;
use crate::saving::{Source, all_of, assets_in, from_here, named_by, not_here, notes, project, pull_json, sources, told, write_all};
use crate::workspace::{Error, R, Workspace, err, err_help, work_on};
use crate::{Args, branchcli, out, term};
use serde_json::{Value, json};
use shadow_codebase::Gone;
use shadow_core::error::Help;
use shadow_deploy::branches::check_name;
use shadow_deploy::look::Look;
use shadow_tools::saved::{self, Bring, File, Notes, Pull, Pulling};
use shadow_tools::workbench::is_workbench;
use shelf::Shelf;
use std::collections::{HashMap, HashSet};
use std::fs::read;

/// What files have that their branch doesn't, by name. None: one can't be read, so nobody knows.
type Unsaved = Vec<(String, Option<Vec<String>>)>;

/// The files of a branch: its code and guides, and what these name.
struct Its {
    all: Files,
    sources: Vec<Source>,
}

/// Files with what a branch has for them.
struct Got {
    files: Files,
    pull: Pull,
    /// The sources that this is about, by their places.
    of: Vec<usize>,
    /// The guides that somebody wrote here and never saved. The branch has other ones.
    stayed: Vec<String>,
    /// The files go over to the branch.
    over: bool,
}

impl Its {
    /// The ones in the project's folder, which is on a branch. Scratch files aren't any branch's.
    fn here(ws: &Workspace, notes: &Notes, branch: &str) -> R<Its> {
        let (project, mut all) = (project(ws), Files::new());
        if !ws.root.ends_with(".shadow") {
            return Ok(Its { all, sources: vec![] });
        }
        let known = notes.files(branch);
        let guides = known.iter().filter(|path| is_guide_file(path)).map(|path| project.join(path)).filter(|at| at.is_file());
        for at in sources(&project).into_iter().chain(guides) {
            let bytes = read(&at).map_err(|e| err("io", format!("could not read {}: {e}", from_here(&at))))?;
            let path = at.strip_prefix(&project).unwrap_or(&at).to_string_lossy().replace('\\', "/");
            if !is_guide_file(&path) {
                let text = String::from_utf8_lossy(&bytes);
                if is_workbench(&text) {
                    continue;
                }
                let named = assets_in(&text).into_iter().filter_map(|named| named_by(&path, &named));
                all.extend(named.filter_map(|path| Some((path.clone(), read(project.join(path)).ok()?))));
            }
            all.insert(path, bytes);
        }
        Its::new(ws, all, &known)
    }

    /// `known`: the files that were saved, which tells its guides from what else is there.
    fn new(ws: &Workspace, all: Files, known: &[String]) -> R<Its> {
        let is_source = |path: &&String| path.ends_with(".shd") || is_guide_file(path) && known.contains(path);
        let sources = all.keys().filter(is_source).map(|path| Source::among(ws, &all, path)).collect::<R<_>>()?;
        Ok(Its { all, sources })
    }

    fn sources(&self) -> Vec<File<'_>> {
        self.sources.iter().map(Source::file).collect()
    }

    /// What they say that a branch doesn't have.
    async fn unsaved(&self, ws: &mut Workspace, notes: &Notes, branch: &str) -> R<Unsaved> {
        let me = ws.identity.clone();
        let names = saved::unsaved(&mut ws.envs, notes, &self.sources(), branch, &me).await?;
        Ok(self.sources.iter().map(|f| f.path.clone()).zip(names).filter(|(_, names)| names.as_ref().is_none_or(|n| !n.is_empty())).collect())
    }

    /// What they are with what is new on their branch.
    async fn renewed(&self, ws: &mut Workspace, notes: &Notes, branch: &str, had: &Files) -> R<Got> {
        // One that can't be read stays as it is, and nobody knows what else is in it.
        let of: Vec<usize> = (0..self.sources.len()).filter(|i| saved::reads(&self.sources[*i].file())).collect();
        let bring = if of.len() == self.sources.len() { Bring::New } else { Bring::Changes };
        self.pull(ws, notes, of, &Pulling { branch, from: None, me: "", bring, mark: None }, had).await
    }

    /// What they become when they go over to a branch from the one that they are on.
    async fn over(&self, ws: &mut Workspace, notes: &Notes, (from, branch): (&str, &str)) -> R<Got> {
        let how = Pulling { branch, from: Some(from), me: "", bring: Bring::New, mark: None };
        self.pull(ws, notes, (0..self.sources.len()).collect(), &how, &self.all).await
    }

    /// `had`: the files in the project's folder that these are there for then.
    async fn pull(&self, ws: &mut Workspace, notes: &Notes, of: Vec<usize>, how: &Pulling<'_>, had: &Files) -> R<Got> {
        let (project, me, over) = (project(ws), ws.identity.clone(), how.from.is_some());
        let files: Vec<File> = of.iter().map(|i| self.sources[*i].file()).collect();
        let mut pull = saved::pull(&mut ws.envs, notes, &files, &Pulling { me: &me, ..*how }).await?;
        for (f, _) in &pull.made {
            let its = f.assets.iter().filter_map(|(named, _)| named_by(&f.path, named));
            its.chain([f.path.clone()]).try_for_each(|path| check_path(&path, how.branch))?;
        }
        let another = |path: &str, text: &str| read(project.join(path)).is_ok_and(|there| there != text.as_bytes());
        let stays = |f: &saved::Written| f.names.is_empty() && !had.contains_key(&f.path) && another(&f.path, &f.text);
        let stayed = pull.made.extract_if(.., |(f, _)| stays(f)).map(|(f, _)| f.path).collect();
        Ok(Got { files: self.with(&pull, &of), pull, of, stayed, over })
    }

    /// All of them after a pull, without the ones that nothing names any more.
    fn with(&self, pull: &Pull, of: &[usize]) -> Files {
        let mut all = self.all.clone();
        let mut sources: Vec<(&str, Vec<u8>)> = vec![];
        for (i, f) in self.sources.iter().enumerate() {
            let got = of.iter().position(|at| *at == i).map(|at| &pull.files[at]);
            all.extend(got.iter().flat_map(|got| &got.assets).filter_map(|(named, bytes)| Some((named_by(&f.path, named)?, bytes.clone()))));
            if got.is_none_or(|got| !got.gone) {
                let new = got.and_then(|got| got.text.as_ref()).map(|text| text.clone().into_bytes());
                sources.push((&f.path, new.unwrap_or_else(|| self.all[&f.path].clone())));
            }
        }
        for (f, _) in &pull.made {
            all.extend(f.assets.iter().filter_map(|(named, bytes)| Some((named_by(&f.path, named)?, bytes.clone()))));
            sources.push((&f.path, f.text.clone().into_bytes()));
        }
        let mut now = Files::new();
        for (path, bytes) in sources {
            let named = if is_guide_file(path) { vec![] } else { assets_in(&String::from_utf8_lossy(&bytes)) };
            now.extend(named.iter().filter_map(|named| all.get_key_value(&named_by(path, named)?)).map(|(path, bytes)| (path.clone(), bytes.clone())));
            now.insert(path.into(), bytes);
        }
        now
    }
}

impl Got {
    /// Note that they are the project's files now, or the ones that are put away.
    fn keep(self, notes: &Notes, its: &Its, branch: &str) {
        if self.over {
            notes.renew(branch, None);
        }
        self.pull.keep(notes, &self.of.iter().map(|i| &*its.sources[*i].path).collect::<Vec<_>>(), branch);
    }
}

fn is_guide_file(path: &str) -> bool {
    path.to_lowercase().ends_with(".md")
}

/// Whether one name is the other with a letter wrong, missing or too much, or with two of them in
/// each other's place. `v1` and `v2` are two names, though, and so are any that are as short.
pub fn slipped(a: &str, b: &str) -> bool {
    const SHORT: usize = 4;
    if a.len().min(b.len()) < SHORT {
        return false;
    }
    let (mut a, mut b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len() > b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    match (&a[start..a.len() - end], &b[start..b.len() - end]) {
        ([], [x]) => !x.is_ascii_digit(),
        ([x], [y]) => !(x.is_ascii_digit() && y.is_ascii_digit()),
        ([x, y], [z, w]) => x == w && y == z,
        _ => false,
    }
}

/// The branch that somebody meant who typed the name of none, as far as one can tell.
fn meant<'a>(name: &str, branches: &'a [String]) -> Option<&'a String> {
    let end = format!("/{name}");
    branches.iter().find(|b| b.ends_with(&end)).or_else(|| branches.iter().find(|b| slipped(name, b)))
}

/// A command names a branch that was deleted.
pub fn brings_back(ws: &Workspace, gone: &Gone) -> Help {
    let look = term::look(ws);
    Help::msg(format!("{} deleted it {}: `shadow branch restore {}` brings it back", look.who(&gone.by), look.ago(&gone.at), quoted(&gone.branch)))
}

/// Nothing can be done with the branch that a folder is on, as there is none.
pub async fn is_gone(ws: &Workspace, branch: &str) -> Error {
    let main = "`shadow switch main` goes to main";
    let Ok(Some(gone)) = ws.envs.cb.gone(branch).await else {
        return err_help("missing", format!("this folder is on `{branch}`, and there is no such branch"), "S0504", &[main]);
    };
    let look = term::look(ws);
    let text = format!("this folder is on `{branch}`, which {} deleted {}", look.who(&gone.by), look.ago(&gone.at));
    err_help("missing", text, "S0504", &[main, &format!("`shadow branch restore {}` brings it back", quoted(branch))])
}

/// The command that comes next in a folder once a branch has the changes of another. `from` is
/// empty where they come from no branch.
pub fn next(ws: &Workspace, from: &str, into: &str) -> Option<String> {
    if from == ws.branch() {
        Some(format!("shadow switch {into}"))
    } else {
        (into == ws.branch() && ws.root.ends_with(".shadow") && !has_no_code(&ws.root)).then(|| "shadow pull".into())
    }
}

/// What the files of this folder say that its branch doesn't have.
pub async fn not_saved_here(ws: &mut Workspace) -> R<Option<(String, &'static str)>> {
    let (notes, branch) = (notes(ws), ws.branch().to_string());
    let unsaved = Its::here(ws, &notes, &branch)?.unsaved(ws, &notes, &branch).await?;
    Ok(not_saved(ws, &term::look(ws), &unsaved))
}

/// What the files say that were put away for these branches, or for any, and that these don't have:
/// by the branch, as [`not_saved_here`] has it.
pub async fn not_saved_on(ws: &mut Workspace, these: Option<&[String]>) -> R<HashMap<String, (String, &'static str)>> {
    let mut out = HashMap::new();
    if !ws.root.join("files").is_dir() {
        return Ok(out);
    }
    let (shelf, look) = (Shelf::open(ws)?, term::look(ws));
    for branch in shelf.branches().into_iter().filter(|b| these.is_none_or(|these| these.contains(b))) {
        let (Some(files), notes) = (shelf.files(&branch)?, shelf.notes(&branch)) else { continue };
        let unsaved = Its::new(ws, files, &notes.files(&branch))?.unsaved(ws, &notes, &branch).await?;
        out.extend(not_saved(ws, &look, &unsaved).map(|said| (branch, said)));
    }
    Ok(out)
}

/// The names of what nobody saved, and whether it `isn't` or they `aren't`. None: it is all saved.
fn not_saved(ws: &Workspace, look: &Look, unsaved: &Unsaved) -> Option<(String, &'static str)> {
    let names = unsaved.iter().flat_map(|(path, names)| names.clone().unwrap_or_else(|| vec![from_here(&project(ws).join(path))]));
    let names: Vec<String> = names.collect();
    let are = if names.len() == 1 { "isn't" } else { "aren't" };
    (!names.is_empty()).then(|| (look.names(&names, 48), are))
}

/// A switch that is under way.
struct Switch<'a> {
    shelf: Shelf,
    notes: Notes,
    /// The branch that the folder is on.
    here: String,
    to: &'a str,
    json: bool,
    look: Look,
}

/// `shadow switch <branch> [--new]`.
pub async fn command(ws: &mut Workspace, a: &Args, json: bool, look: &Look) -> R<u8> {
    let (to, new) = (a.pos[1].as_str(), a.on("new"));
    let shelf = Shelf::open(ws)?;
    let s = Switch { shelf, notes: notes(ws), here: ws.branch().into(), to, json, look: look.clone() };
    // One that is there may have a name that no new one can have.
    if let Err(e) = check_name(to)
        && !ws.envs.cb.branches().await?.iter().any(|b| b == to)
    {
        return Err(e);
    }
    match ws.envs.cb.get_branch(to).await? {
        Some(_) if new => Err(err_help("exists", format!("there is a branch {to} already"), "S0801", &[&format!("`shadow switch {to}` goes to it")])),
        Some((ptr, _)) if to == s.here => {
            out(json, &format!("You work on {to} already, at {}", look.version(&ptr.ns)), json!({ "branch": to, "from": to, "made": false, "ns": ptr.ns }));
            Ok(0)
        }
        Some((ptr, _)) => s.go(ws, &ptr.ns).await,
        None if ws.envs.cb.get_branch(&s.here).await?.is_none() => Err(is_gone(ws, &s.here).await),
        None => {
            let (branches, older) = tokio::try_join!(ws.envs.cb.branches(), ws.envs.cb.gone(to))?;
            if let Some(like) = meant(to, &branches).filter(|_| !new) {
                let there = format!("a branch with a similar name is there: `shadow switch {like}`");
                let make = format!("to make a new one all the same: `shadow switch --new {to}`");
                return Err(err_help("missing", format!("there is no branch `{to}`"), "S0504", &[&there, &make]));
            }
            s.make(ws, older).await
        }
    }
}

impl Switch<'_> {
    /// Go to a new branch: the files stay, with what isn't saved yet. `older`: one of its name that
    /// was deleted.
    async fn make(self, ws: &mut Workspace, older: Option<Gone>) -> R<u8> {
        let Switch { shelf, notes, here, to, json, look } = &self;
        let its = Its::here(ws, notes, here)?;
        let unsaved = its.unsaved(ws, notes, here).await?;
        let old = self.of_an_older_one(ws).await?;
        if unsaved.is_empty() {
            shelf.put(here, &its.all)?;
            shelf.is_here(to, Some((here, &its.all)))?;
        } else {
            // It goes along, so the branch that it leaves keeps its files without.
            let got = its.over(ws, notes, (here, here)).await?;
            shelf.put(here, &got.files)?;
            shelf.is_here(to, Some((here, &got.files)))?;
            got.keep(&shelf.notes(here), &its, here);
        }
        notes.renew(to, Some(here));
        let ptr = ws.envs.cb.fork(here, to).await?;
        work_on(&ws.root, to)?;
        let mut lines = vec![look.done(&format!("Made {} from {here}, at {}", look.bold(to), look.version(&ptr.ns)))];
        lines.extend(not_saved(ws, look, &unsaved).map(|(names, are)| format!("  {names} {are} saved yet, and came along")));
        lines.extend(old);
        lines.extend(older.map(|g| {
            let (when, name) = (look.ago(&g.at), quoted(to));
            look.dim(&format!("  Another {to} was deleted {when}: shadow branch restore {name} {name}-2 brings it back"))
        }));
        lines.push(look.dim("  shadow request open offers what you save on it to main"));
        let v = json!({ "branch": to, "from": here, "made": true, "ns": ptr.ns, "unsaved": unsaved_json(ws, to, &unsaved) });
        out(*json, &lines.join("\n"), v);
        Ok(0)
    }

    /// There was a branch of this name before. If its files say something that nobody saved, they
    /// aren't in the new one's way, and this says where they are.
    async fn of_an_older_one(&self, ws: &mut Workspace) -> R<Option<String>> {
        let Switch { shelf, to, look, .. } = self;
        let (Some(files), notes) = (shelf.files(to)?, shelf.notes(to)) else { return Ok(None) };
        let unsaved = Its::new(ws, files, &notes.files(to))?.unsaved(ws, &notes, to).await?;
        let Some((names, are)) = not_saved(ws, look, &unsaved) else { return Ok(None) };
        let at = from_here(&shelf.set_aside(to)?);
        Ok(Some(format!("  {} {names} of an older {to} {are} saved: see {at}", look.yellow("!"))))
    }

    /// Go to a branch that is there, at version `ns`.
    async fn go(self, ws: &mut Workspace, ns: &str) -> R<u8> {
        // Commands that it names are for the folder as it is then.
        let look = &Look { branch: Some(self.to.into()), ..self.look.clone() };
        let Switch { shelf, notes, here, to, json, .. } = &self;
        let mut lines = vec![look.done(&format!("You work on {} now, at {}", look.bold(to), look.version(ns)))];
        let mut v = json!({ "branch": to, "from": here, "made": false, "ns": ns });
        // A store that is kept somewhere else says nothing about where the project's files are.
        if !ws.root.ends_with(".shadow") {
            work_on(&ws.root, to)?;
            out(*json, &lines.join("\n"), v);
            return Ok(0);
        }
        let its = Its::here(ws, notes, here)?;
        let theirs = shelf.files(to)?.map(|files| Its::new(ws, files, &shelf.notes(to).files(to))).transpose()?;
        if its.sources.is_empty() && theirs.is_none() {
            notes.renew(to, None);
            let (_, said, data) = write_all(ws, to, look).await?;
            lines.extend(said);
            also(&mut v, data);
            shelf.is_here(to, None)?;
            work_on(&ws.root, to)?;
            lines.extend(self.how_to_delete(ws).await?);
            out(*json, &lines.join("\n"), v);
            return Ok(0);
        }

        let mut unsaved = its.unsaved(ws, notes, here).await?;
        let left = unsaved_json(ws, here, &unsaved);
        let back = match theirs {
            Some(theirs) if !self.can_stay(ws, &its, &theirs).await? => Some(theirs),
            _ => None,
        };
        let got = match &back {
            Some(theirs) => theirs.renewed(ws, &shelf.notes(to), to, &its.all).await?,
            None => its.over(ws, notes, (here, to)).await?,
        };
        let had = self.with_same(ws, &its, &got.files)?;
        let has = got.files.clone();
        let of = back.as_ref().unwrap_or(&its);
        let files: Vec<&Source> = got.of.iter().map(|i| &of.sources[*i]).collect();
        let (news, data) = told(ws, look, to, &files, &got.pull, true);
        let shown = |path: &String| from_here(&project(ws).join(path));
        let stay: Vec<String> = got.stayed.iter().map(shown).collect();
        also(&mut v, pull_json(to, data, &got.pull.behind, &stay, (&got.pull.out, got.pull.missing)));
        let more = [left_out(look, to, &got.pull.behind), not_here(look, to, &got.pull)].concat();

        shelf.put(here, &had)?;
        let rest = || {
            got.keep(notes, of, to);
            work_on(&ws.root, to)
        };
        shelf.go(here, (&had, &has), back.is_some().then_some(*to), rest)?;
        shelf.is_here(to, back.is_none().then_some((here, &had)))?;

        let paths =
            |of: &Files, is: &dyn Fn(&String, &Vec<u8>) -> bool| of.iter().filter(|(path, bytes)| is(path, bytes)).map(|(path, _)| shown(path)).collect();
        let changed: Vec<String> = paths(&has, &|path, bytes| had.get(path).is_some_and(|was| was != bytes));
        let new: Vec<String> = paths(&has, &|path, _| !had.contains_key(path));
        let gone: Vec<String> = paths(&had, &|path, _| !has.contains_key(path));
        for (sign, paths) in [('~', &changed), ('+', &new), ('-', &gone)].into_iter().filter(|(_, paths)| !paths.is_empty()) {
            lines.push(format!("  {}", look.signed(sign, &look.names(paths, 4))));
        }
        let done = if unsaved.is_empty() { self.how_to_delete(ws).await? } else { None };
        if let Some((names, are)) = not_saved(ws, look, &unsaved) {
            let stays = if are == "isn't" { "It stays" } else { "They stay" };
            lines.push(format!("  {} {names} {are} saved. {stays} with {here}", look.yellow("!")));
        }
        unsaved = vec![];
        if back.is_some() {
            unsaved = Its::here(ws, notes, to)?.unsaved(ws, notes, to).await?;
            lines.extend(not_saved(ws, look, &unsaved).map(|(names, are)| format!("  {names} {are} saved to {to} yet")));
            // What is new on a branch is new to those who were on it before.
            lines.extend(news);
        }
        lines.extend(stay.iter().map(|path| stayed(look, to, path)));
        lines.extend(more);
        if !ws.envs.cb.held(to).await?.is_empty() {
            let files = all_of(ws, to)?;
            lines.extend(still_open(ws, look, to, &files, &HashSet::new(), true).await?);
        }
        let unsaved = [left, unsaved_json(ws, to, &unsaved)].concat();
        also(&mut v, json!({ "changed": changed, "new": new, "gone": gone, "unsaved": unsaved }));
        lines.extend(done);
        out(*json, &lines.join("\n"), v);
        Ok(0)
    }

    /// Who goes back to `main` from a branch that is merged hears how to be rid of it.
    async fn how_to_delete(&self, ws: &mut Workspace) -> R<Option<String>> {
        if self.json || self.to != "main" { Ok(None) } else { branchcli::when_done(ws, &self.here, self.to).await }
    }

    /// Whether the files can stay, as they come from the branch's own and it has all that they say:
    /// after a merge they are newer than the ones that were put away.
    async fn can_stay(&self, ws: &mut Workspace, its: &Its, theirs: &Its) -> R<bool> {
        let (notes, me) = (self.shelf.notes(self.to), ws.identity.clone());
        Ok(self.shelf.came_from(&self.here, self.to)?
            && theirs.unsaved(ws, &notes, self.to).await?.is_empty()
            && saved::covers(&mut ws.envs, &self.notes, &its.sources(), self.to, &notes, &me).await?)
    }

    /// The files that go when others come, with those that are in the folder as they come.
    fn with_same(&self, ws: &Workspace, its: &Its, has: &Files) -> R<Files> {
        let (project, mut had) = (project(ws), its.all.clone());
        // Names that only differ in their case are one file on some computers.
        let is_one = |path: &str| cfg!(any(windows, target_os = "macos")) && its.all.keys().any(|its| its.eq_ignore_ascii_case(path));
        for (path, bytes) in has.iter().filter(|(path, _)| !its.all.contains_key(*path) && !is_one(path)) {
            match read(project.join(path)) {
                Ok(there) if there == *bytes => _ = had.insert(path.clone(), there),
                Ok(_) => return Err(in_the_way(&from_here(&project.join(path)), self.to)),
                Err(_) => {}
            }
        }
        Ok(had)
    }
}

fn unsaved_json(ws: &Workspace, branch: &str, unsaved: &Unsaved) -> Vec<Value> {
    unsaved.iter().map(|(path, names)| json!({ "branch": branch, "file": from_here(&project(ws).join(path)), "names": names })).collect()
}

/// More of the same answer.
fn also(v: &mut Value, more: Value) {
    if let (Value::Object(v), Value::Object(more)) = (v, more) {
        v.extend(more);
    }
}
