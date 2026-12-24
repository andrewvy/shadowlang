//! The files of a project and a branch that others change too: `shadow save` saves them as one
//! change, keeps what the others did ([`shadow_tools::saved`]) and says so, and `shadow pull`
//! brings that into the files.

use crate::clone::{Made, Wrote, has_another, has_no_code, in_the_way, left_out, says as wrote_says, stayed, write_branch};
use crate::flags::quoted;
use crate::marks::{Marks, still_open};
use crate::switch::Files;
use crate::term;
use crate::workspace::{R, Workspace, env_var, err, err_help};
use crate::{Args, asset_files, assets_named, close_matches, label, out, read_source};
use regex::Regex;
use serde_json::{Value, json};
use shadow_codebase::EditRequest;
use shadow_codebase::docs::{README, is_guide};
use shadow_core::text::counted as count;
use shadow_deploy::look::{Look, fit, table};
use shadow_deploy::requests::title_of;
use shadow_lang::diagnostics::{RenderOpts, render_warnings};
use shadow_tools::requestview::joined as paragraphs;
use shadow_tools::saved::{
    self, Became, Bring, Came, Change, File, Marked, Notes, Options, Outcome, Pull, Pulled, Pulling, Replace, grouped, joined, newer, pulls, replacing, who_has,
};
use shadow_tools::workbench::is_workbench;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// `.shd` files of a project that are looked at, at most.
const LOOKED_AT: usize = 2000;
/// Its folders that are looked into, at most: a project can be made in a home folder by mistake.
const LOOKED_INTO: usize = 20_000;
/// Names in a command that is there to be copied, at most.
const NAMED: usize = 30;

/// The address of the project's store, empty for its own in the folder.
pub fn store_of(ws: &Workspace) -> String {
    let store = env_var("SHADOW_STORE").or_else(|| ws.config.get("store").and_then(Value::as_str).map(str::to_string));
    store.unwrap_or_default()
}

/// What is noted about this project's files. The branches of another store are other ones.
pub fn notes(ws: &Workspace) -> Notes {
    Notes::new(&ws.root, &store_of(ws))
}

/// The folder that the project's files are in.
pub fn project(ws: &Workspace) -> PathBuf {
    let root = std::fs::canonicalize(&ws.root).unwrap_or_else(|_| ws.root.clone());
    root.parent().map(Path::to_path_buf).unwrap_or(root)
}

/// The folder whose files are followed and saved when a command names none.
pub fn folder(ws: &Workspace) -> PathBuf {
    // A store that is kept somewhere else says nothing about where the project is.
    if ws.root.ends_with(".shadow") { project(ws) } else { std::env::current_dir().and_then(std::fs::canonicalize).unwrap_or_default() }
}

/// A file as commands in the current folder call it: `../app.shd` from a folder inside the project.
pub fn from_here(full: &Path) -> String {
    let here = std::env::current_dir().and_then(std::fs::canonicalize).unwrap_or_default();
    let up = here.ancestors().enumerate().find_map(|(up, dir)| Some((up, full.strip_prefix(dir).ok()?)));
    let label = up.map(|(up, inside)| (0..up).map(|_| Path::new("..")).chain([inside]).collect::<PathBuf>());
    label.as_deref().unwrap_or(full).to_string_lossy().into_owned()
}

/// A file as the project calls it, whatever folder it is named from.
pub fn path_of(ws: &Workspace, file: &str) -> String {
    let file = Path::new(file);
    // One that is gone is where it would be in the nearest folder that is there.
    let full = file.ancestors().find_map(|there| {
        let rest = file.strip_prefix(there).ok()?;
        let there = std::fs::canonicalize(if there.as_os_str().is_empty() { Path::new(".") } else { there }).ok()?;
        Some(if rest.as_os_str().is_empty() { there } else { there.join(rest) })
    });
    let full = full.unwrap_or_else(|| file.into());
    let inside = full.strip_prefix(project(ws)).unwrap_or(&full);
    inside.to_string_lossy().replace('\\', "/")
}

/// The guide that a Markdown file is, named by the file: `docs/intro.md` is `intro`, and
/// `README.md` (any case) is the branch's README, its front page.
pub fn guide_of(file: &str) -> R<Option<String>> {
    let Some(path) = file.strip_suffix(".md").or_else(|| file.strip_suffix(".MD")) else { return Ok(None) };
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if name.eq_ignore_ascii_case(README) {
        return Ok(Some(README.into()));
    }
    if !is_guide(name) {
        let says = format!("a guide's file name must be lower case letters, digits and dashes, like `getting-started.md` (not `{name}.md`)");
        return Err(err_help("usage", says, "S0802", &[]));
    }
    Ok(Some(name.into()))
}

/// The files that a source names, also one that doesn't parse right now.
pub fn assets_in(source: &str) -> Vec<String> {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?m)^\s*(?:pub\s+)?asset\s+[\w.']+\s*=\s*"([^"\n]+)""#).unwrap());
    assets_named(source).unwrap_or_else(|| NAMED.captures_iter(source).map(|m| m[1].to_string()).filter(|p| !p.starts_with("sha256:")).collect())
}

/// What the project calls a file that the one at `path` names. None: it is outside of the project.
pub fn named_by(path: &str, named: &str) -> Option<String> {
    if Path::new(named).has_root() {
        return None;
    }
    let mut at: Vec<&str> = path.split('/').collect();
    at.pop();
    for part in named.split('/') {
        match part {
            "" | "." => {}
            ".." => _ = at.pop()?,
            part => at.push(part),
        }
    }
    Some(at.join("/"))
}

/// A file that a command reads, and what it says.
pub struct Source {
    /// What the command calls it: `-` is what somebody types or pipes in.
    pub file: String,
    pub text: String,
    /// What the project calls it.
    pub path: String,
    pub assets: Vec<(String, Vec<u8>)>,
    guide: Option<String>,
}

impl Source {
    fn read(ws: &Workspace, file: &str) -> R<Source> {
        let (text, guide) = (read_source(file)?, guide_of(file)?);
        let (path, assets) = (path_of(ws, file), asset_files(&text, file));
        Ok(Source { file: file.into(), text, path, assets, guide })
    }

    /// One of these files of the project, wherever they are, with those that it names.
    pub fn among(ws: &Workspace, files: &Files, path: &str) -> R<Source> {
        let text = String::from_utf8_lossy(&files[path]).into_owned();
        let named = assets_in(&text).into_iter().filter_map(|named| {
            let bytes = files.get(&named_by(path, &named)?)?.clone();
            Some((named, bytes))
        });
        Ok(Source { file: from_here(&project(ws).join(path)), assets: named.collect(), guide: guide_of(path)?, path: path.into(), text })
    }

    pub fn file(&self) -> File<'_> {
        File { path: &self.path, label: self.label(), text: &self.text, assets: &self.assets, guide: self.guide.as_deref() }
    }

    pub fn label(&self) -> &str {
        label(&self.file)
    }

    pub fn is_scratch(&self) -> bool {
        self.guide.is_none() && is_workbench(&self.text)
    }
}

/// The files that a command names, each once.
fn read_all(ws: &Workspace, named: &[String]) -> R<Vec<Source>> {
    let mut files: Vec<Source> = vec![];
    for file in named {
        let new = Source::read(ws, file)?;
        if files.iter().all(|f| f.path != new.path) {
            files.push(new);
        }
    }
    Ok(files)
}

/// All files of the project: its code, and the guides that were saved or written here before.
pub fn all_of(ws: &Workspace, branch: &str) -> R<Vec<Source>> {
    let guides = notes(ws).files(branch).into_iter().filter(|f| f.ends_with(".md")).map(|f| project(ws).join(f)).filter(|f| f.is_file());
    let files = sources(&folder(ws)).into_iter().chain(guides).map(|path| Source::read(ws, &from_here(&path)));
    files.filter(|f| f.as_ref().map_or(true, |f| !f.is_scratch())).collect()
}

/// The files that a save names, or all that the project has.
pub fn to_save(ws: &Workspace, named: &[String], branch: &str) -> R<Vec<Source>> {
    let files = if named.is_empty() { all_of(ws, branch)? } else { read_all(ws, named)? };
    if let Some(f) = files.iter().find(|f| f.file == "-" || f.is_scratch()).filter(|_| files.len() > 1) {
        let why = if f.file == "-" {
            "`-` can't be saved with files: save them in a command of their own".into()
        } else {
            format!("{} is a scratch file, which is saved by itself: `shadow save {}`", f.file, f.file)
        };
        return Err(err("usage", why));
    }
    if files.is_empty() {
        let help = format!("`shadow pull{}` writes the code that {branch} has into files", term::look(ws).on(branch));
        return Err(err_help("usage", "there are no .shd files here yet", "S0801", &[&help]));
    }
    Ok(files)
}

/// What `--replace` says: alone, that the files have both changes; or the names that are saved as
/// the files say, whoever changed them.
pub fn replace(a: &Args, files: &[Source]) -> R<Replace> {
    let Some(names) = a.flag("replace") else { return Ok(Replace::Nothing) };
    if names == "true" {
        return Ok(Replace::Both);
    }
    let names: Vec<String> = names.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect();
    let defined: Vec<String> = files.iter().flat_map(|f| defined_in(&f.text)).collect();
    if let Some(name) = names.iter().find(|n| !defined.contains(n)) {
        let help = close_matches(name, &defined).first().map(|c| format!("a similar name is there: `{c}`"));
        let there = if let [one] = files { format!("{} has no", one.label()) } else { "none of these files has".into() };
        return Err(err_help("usage", format!("--replace: {there} `{name}`"), "S0802", &help.iter().map(String::as_str).collect::<Vec<_>>()));
    }
    Ok(Replace::These(names))
}

/// The names that a source defines.
pub fn defined_in(source: &str) -> Vec<String> {
    shadow_lang::parse_file(source).map(|f| f.decls.iter().map(|d| d.name().to_string()).collect()).unwrap_or_default()
}

/// Save files to a branch as one change.
pub async fn save(ws: &mut Workspace, files: &[Source], o: &Options<'_>) -> R<Outcome> {
    let (notes, project) = (notes(ws), project(ws));
    let mut done = saved::save(&mut ws.envs, &notes, &files.iter().map(Source::file).collect::<Vec<_>>(), o).await?;
    // Another file may have it that was never saved.
    for (i, names) in &mut done.gone {
        let moved = defined_beside(&project, &files[*i].path, names);
        names.retain(|n| !moved.contains(n));
    }
    done.gone.retain(|(_, names)| !names.is_empty());
    for (path, names) in &mut done.away {
        let moved = defined_beside(&project, path, names);
        names.retain(|n| !moved.contains(n));
        *path = from_here(&project.join(&*path));
    }
    done.away.retain(|(_, names)| !names.is_empty());
    Ok(done)
}

/// The edit that `shadow delete` makes: names, and what files had that are gone. A `doc` page and
/// a guide go by the names that a save has for them.
pub async fn to_delete(ws: &mut Workspace, named: &[String], branch: &str) -> R<EditRequest> {
    let mut these: Vec<String> = vec![];
    for name in named {
        let is_file = name.contains(['/', '\\']) || [".shd", ".md"].iter().any(|end| name.to_lowercase().ends_with(end));
        if !is_file || is_name(ws, name, branch).await? {
            these.push(name.clone());
            continue;
        }
        let (notes, path) = (notes(ws), path_of(ws, name));
        let Some(mut left) = saved::left_of(&mut ws.envs.cb, &notes, &path, branch).await? else {
            if Path::new(name).exists() {
                let help = format!("`shadow delete {}` takes what it had off {branch} once the file is gone", quoted(name));
                return Err(err_help("usage", format!("{name} is still there"), "S0801", &[&help]));
            }
            return Err(err_help("missing", format!("{name} was never saved to {branch} here"), "S0504", &["`shadow ls` lists the names that can be deleted"]));
        };
        let moved = defined_beside(&project(ws), &path, &left);
        left.retain(|n| !moved.contains(n) && !these.contains(n));
        these.extend(left);
    }
    Ok(saved::without(&these))
}

/// Whether a branch calls something so: `app.shd` is a name like any other.
async fn is_name(ws: &mut Workspace, name: &str, branch: &str) -> R<bool> {
    let ns = ws.envs.cb.ns_hash_of(branch).await?;
    Ok(ws.envs.cb.get_ns(&ns).await?.contains_key(name))
}

/// The `.shd` files in the folder of a project, but not those of another project or repository
/// inside it: what isn't written here is neither saved nor changed, unless a command names it.
pub fn sources(project: &Path) -> Vec<PathBuf> {
    let (mut folders, mut found) = (VecDeque::from([project.to_path_buf()]), vec![]);
    // The `.git` of a submodule is a file.
    let is_others = |folder: &Path| folder.join(".shadow").is_dir() || folder.join(".git").exists();
    for _ in 0..LOOKED_INTO {
        let Some(folder) = folders.pop_front() else { break };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            let is_folder = entry.file_type().is_ok_and(|t| t.is_dir());
            if name.starts_with('.') {
                continue;
            } else if is_folder && name != "node_modules" && name != "target" && !is_others(&path) {
                folders.push_back(path);
            } else if !is_folder && name.ends_with(".shd") && found.len() < LOOKED_AT {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The ones of these names that other files of a project define.
fn defined_beside(project: &Path, file: &str, names: &[String]) -> HashSet<String> {
    let others = sources(project).into_iter().filter(|path| *path != project.join(file));
    let texts = others.map(|path| std::fs::read_to_string(path).unwrap_or_default());
    texts.filter(|text| names.iter().any(|n| text.contains(n.as_str()))).flat_map(|text| defined_in(&text)).collect()
}

/// What a save says besides what it changed.
pub fn beside_it(look: &Look, branch: &str, files: &[Source], done: &Outcome) -> Vec<String> {
    let note = |what: String| format!("  {} {what}", look.yellow("!"));
    let mut lines: Vec<String> = joined(look, branch, &done.joined).into_iter().chain(newer(look, branch, &done.left, true)).map(note).collect();
    let theirs = [&done.joined[..], &done.left].concat();
    if !theirs.is_empty() {
        let (file, has) = who_has(&theirs);
        lines.push(look.dim(&format!("    {} brings this into the {file}", pulls(look, branch, &theirs))));
        lines.extend(done.back.iter().map(|how| look.dim(&format!("    {how} goes back to what the {file} {has}"))));
    }
    lines.extend(replacing(look, branch, &done.replaced).into_iter().map(note));
    let few = |all: &[&String]| {
        let shown: Vec<String> = all.iter().take(NAMED).map(|n| quoted(n)).collect();
        shown.join(" ") + if all.len() > NAMED { " .." } else { "" }
    };
    let are = |n: usize| if n == 1 { ("is", "it") } else { ("are", "them") };
    for (i, gone) in &done.gone {
        let (file, (are, them)) = (&files[*i].file, are(gone.len()));
        let names = look.names(gone, " are no longer in , and still on ".len() + file.len() + branch.len() + 4);
        lines.push(note(format!("{names} {are} no longer in {file}, and still on {branch}")));
        lines.push(look.dim(&format!("    shadow delete {}{} removes {them}", few(&gone.iter().collect::<Vec<_>>()), look.on(branch))));
    }
    if !done.away.is_empty() {
        let away: Vec<&String> = done.away.iter().map(|(file, _)| file).collect();
        let had: Vec<String> = done.away.iter().flat_map(|(_, names)| names.clone()).collect();
        let (gone, (are, them)) = (are(away.len()).0, are(had.len()));
        let gone = format!("{} {gone} gone, and ", fit(&away.iter().map(|f| f.to_string()).collect::<Vec<_>>(), 40));
        let names = look.names(&had, gone.len() + branch.len() + 20);
        lines.push(note(format!("{gone}{names} {are} still on {branch}")));
        let on = look.on(branch);
        lines.push(look.dim(&format!("    shadow delete {}{on} removes {them}, shadow pull --all{on} brings {them} back", few(&away))));
    }
    lines
}

/// The same for programs, in the fields of the edit.
pub fn add_json(data: &mut Value, files: &[Source], done: &Outcome) {
    let changes = |c: &[Change]| Value::Array(c.iter().map(Change::to_json).collect());
    let gone = done.gone.iter().map(|(i, names)| (&files[*i].file, names)).chain(done.away.iter().map(|(file, names)| (file, names)));
    let gone = gone.flat_map(|(file, names)| names.iter().map(move |n| json!({ "name": n, "file": file })));
    for (key, value) in [("left", changes(&done.left)), ("joined", changes(&done.joined)), ("replaced", changes(&done.replaced)), ("gone", gone.collect())] {
        if value.as_array().is_some_and(|a| !a.is_empty()) {
            data[key] = value;
        }
    }
}

/// The warnings of an edit, for each of its files.
pub fn warnings(files: &[Source], all: &[Value], color: bool) -> Vec<String> {
    let of = |f: &Source| {
        let own: Vec<Value> = all.iter().filter(|w| files.len() == 1 || w["file"].as_str() == Some(f.label())).cloned().collect();
        let opts = RenderOpts { source: Some(&f.text), file: Some(f.label()), color, ..Default::default() };
        (!own.is_empty()).then(|| render_warnings(&own, &opts, Some(f.file.as_str()).filter(|f| *f != "-")))
    };
    files.iter().filter_map(of).collect()
}

/// `shadow pull [file]..`: what others changed on the branch, in the files that have it from before.
/// Without a file: in all that the project has, and what is new on the branch too.
pub async fn pull(ws: &mut Workspace, a: &Args, json: bool, branch: &str, look: &Look) -> R<u8> {
    let (notes, me) = (notes(ws), ws.identity.clone());
    let (named, all) = (&a.pos[1..], a.on("all"));
    if all && !named.is_empty() {
        return Err(err("usage", "--all is for all files of the project: `shadow pull --all`"));
    }
    let files = if named.is_empty() { all_of(ws, branch)? } else { read_all(ws, named)? };
    if let Some(f) = files.iter().find(|f| f.is_scratch()) {
        let help = format!("`shadow scratch <name> --out {}` writes the newest version into it", f.file);
        return Err(err_help("usage", format!("{} is a scratch file", f.file), "S0801", &[&help]));
    }
    if named.is_empty() && has_no_code(&ws.root) {
        return pull_all(ws, json, branch, look).await;
    }
    if files.is_empty() {
        return Err(err_help("usage", "there are no .shd files here", "S0801", &["name the files: `shadow pull app.shd`"]));
    }
    let bring = if all {
        Bring::All
    } else if named.is_empty() {
        Bring::New
    } else {
        Bring::Changes
    };
    // Somebody who names a file has it with every version of what is to be decided on. One that is
    // brought up to date with all others goes on working.
    let mark = (!named.is_empty()).then(Came::default);
    let pulled = bring_to(ws, &files, &Pulling { branch, from: None, me: &me, bring, mark }).await?;
    let (mut said, data) = told(ws, look, branch, &files.iter().collect::<Vec<_>>(), &pulled.pull, named.is_empty());
    let marks = Marks::of(&files, &pulled.pull);
    said.extend(marks.kept(look));
    said.extend(pulled.besides(look, branch));
    if said.is_empty() && !marks.is_open() {
        let these = if let [one] = &files[..] { format!("{} is", one.file) } else { format!("{} files are", files.len()) };
        said.push(format!("{these} up to date with {branch}"));
    }
    said.extend(not_here(look, branch, &pulled.pull));
    said.extend(still_open(ws, look, branch, &files, &marks.held(), named.is_empty()).await?);
    let next = marks.next(look, &saves(look, branch, &files));
    let open = marks.is_open() || pulled.pull.files.iter().any(|f| !f.both.is_empty());
    let text = paragraphs(vec![said, marks.says(look), next.into_iter().collect()]);
    let data = pull_json(branch, data, &pulled.pull.behind, &pulled.kept, (&pulled.pull.out, pulled.pull.missing));
    pulled.pull.keep(&notes, &paths(&files), branch);
    out(json, &text, data);
    Ok(u8::from(open))
}

/// What files got of a branch, once it is written.
pub struct Brought {
    pub pull: Pull,
    /// The guides that it would have made, had no other been there.
    pub kept: Vec<String>,
}

impl Brought {
    /// What it didn't write, and why.
    pub fn besides(&self, look: &Look, branch: &str) -> Vec<String> {
        self.kept.iter().map(|path| stayed(look, branch, path)).chain(left_out(look, branch, &self.pull.behind)).collect()
    }
}

/// Bring files up to date with a branch, and write them.
pub async fn bring_to(ws: &mut Workspace, files: &[Source], how: &Pulling<'_>) -> R<Brought> {
    let (notes, project) = (notes(ws), project(ws));
    let its: Vec<File> = files.iter().map(Source::file).collect();
    let mut pull = saved::pull(&mut ws.envs, &notes, &its, how).await?;
    let kept: Vec<String> = pull.made.extract_if(.., |(f, _)| has_another(&project, f)).map(|(f, _)| f.path).collect();
    let beside = |f: &Source, path: &str| Path::new(&f.file).parent().map(|folder| folder.join(path)).unwrap_or_default();
    for (f, got) in files.iter().zip(&pull.files) {
        let new = got.assets.iter().filter(|(path, _)| !f.assets.iter().any(|(its, _)| its == path));
        for (path, bytes) in new.map(|(path, bytes)| (beside(f, path), bytes)) {
            if std::fs::read(&path).is_ok_and(|there| there != *bytes) {
                return Err(in_the_way(&path.to_string_lossy(), how.branch));
            }
        }
    }
    let mut made = Made::default();
    made.write(&project, how.branch, pull.made.iter().map(|(f, _)| f))?;
    for (f, got) in files.iter().zip(&pull.files) {
        let assets = got.assets.iter().map(|(path, bytes)| (beside(f, path), &bytes[..]));
        for (path, bytes) in assets.chain(got.text.iter().map(|t| (PathBuf::from(&f.file), t.as_bytes()))) {
            std::fs::write(&path, bytes).map_err(|e| err("io", format!("{}: {e}", path.display())))?;
        }
    }
    made.stay();
    let kept = kept.iter().map(|path| from_here(&project.join(path))).collect();
    Ok(Brought { pull, kept })
}

/// What the notes call these files.
pub fn paths(files: &[Source]) -> Vec<&str> {
    files.iter().map(|f| &*f.path).collect()
}

/// The command that saves these files to a branch.
fn saves(look: &Look, branch: &str, files: &[Source]) -> String {
    let files: String = files.iter().map(|f| format!(" {}", quoted(&f.file))).collect();
    format!("shadow save{files}{}", look.on(branch))
}

/// What a pull did to these files, and what it made: for people and for programs. `can`: one that
/// names a file does more, and writes both versions into it where both changed the same.
pub fn told(ws: &Workspace, look: &Look, branch: &str, files: &[&Source], pulled: &Pull, can: bool) -> (Vec<String>, Vec<Value>) {
    let project = project(ws);
    let (mut said, mut data) = (vec![], vec![]);
    for (f, got) in files.iter().zip(&pulled.files) {
        said.extend(says(look, branch, &f.file, got, can));
        let changes = |c: &[Change]| Value::Array(c.iter().map(Change::to_json).collect());
        let new: Vec<&str> = got.new.iter().map(|c| &*c.name).collect();
        if !(got.took.is_empty() && got.both.is_empty() && got.fits.is_empty() && got.new.is_empty() && got.marked.is_empty()) {
            let mut its = json!({ "file": f.file, "took": changes(&got.took), "both": changes(&got.both), "wrote": new });
            if !got.fits.is_empty() {
                its["fits"] = changes(&got.fits);
            }
            if !got.marked.is_empty() {
                its["marked"] = got.marked.iter().map(Marked::to_json).collect();
            }
            data.push(its);
        }
    }
    for (f, new) in &pulled.made {
        let file = from_here(&project.join(&f.path));
        said.push(made_says(look, &file, new));
        data.push(written_json(&file, &f.names));
    }
    (said, data)
}

/// A pull for programs: the files that it changed or made, and what is in none.
pub fn pull_json(branch: &str, files: Vec<Value>, behind: &[(String, Vec<String>)], stayed: &[String], (new, all): (&[String], usize)) -> Value {
    let mut data = json!({ "branch": branch, "files": files });
    if !behind.is_empty() {
        data["leftOut"] = behind.iter().map(|(name, old)| json!({ "name": name, "usesOlder": old })).collect();
    }
    if !stayed.is_empty() {
        data["stayed"] = json!(stayed);
    }
    if all > 0 {
        data["inNoFile"] = json!({ "new": new, "all": all });
    }
    data
}

/// A file that a pull made, for programs.
fn written_json(file: &str, names: &[String]) -> Value {
    json!({ "file": file, "took": [], "both": [], "wrote": names })
}

/// What the branch has besides, where the project's files have only little of it.
pub fn not_here(look: &Look, branch: &str, pulled: &Pull) -> Vec<String> {
    let (new, all) = (pulled.out.len(), pulled.missing);
    if all == 0 {
        return vec![];
    }
    let has = match new {
        0 => format!("{} that no file here has", count(all, "definition")),
        _ => format!("{}, in no file here: {}", count(new, "new definition"), look.names(&pulled.out, 48)),
    };
    let them = if new == 1 || all == 1 { "it into a file" } else { "them into files" };
    let more = if new == 0 || new == all { String::new() } else { format!(", and {} more that no file here has", all - new) };
    vec![format!("{branch} has {has}"), look.dim(&format!("  shadow pull --all{} writes {them}{more}", look.on(branch)))]
}

/// Write all of a branch into a folder that has none of the project's code: what that made, and the
/// same for people and for programs.
pub async fn write_all(ws: &mut Workspace, branch: &str, look: &Look) -> R<(Wrote, Vec<String>, Value)> {
    let mut wrote = write_branch(ws, branch).await?;
    let folder = project(ws);
    for path in wrote.files.iter_mut().map(|(path, _)| path).chain(&mut wrote.kept) {
        *path = from_here(&folder.join(&*path));
    }
    let data = wrote.files.iter().map(|(file, names)| written_json(file, names)).collect();
    let (said, data) = (wrote_says(look, branch, &wrote, vec![]), pull_json(branch, data, &wrote.behind, &wrote.kept, (&[], 0)));
    Ok((wrote, said, data))
}

async fn pull_all(ws: &mut Workspace, json: bool, branch: &str, look: &Look) -> R<u8> {
    let (wrote, said, data) = write_all(ws, branch, look).await?;
    let first = match &wrote.files[..] {
        [] => format!("{branch} has no code yet"),
        [(file, _)] => look.done(&format!("Wrote {branch}'s code to {file}")),
        files => look.done(&format!("Wrote {branch}'s code to {}", count(files.len(), "file"))),
    };
    let mut lines = vec![first];
    lines.extend(said);
    if wrote.app && !wrote.files.is_empty() {
        lines.push(format!("\nNext: {}", look.bold(&format!("shadow dev{}", look.on(branch)))));
    }
    out(json, &lines.join("\n"), data);
    Ok(0)
}

/// A line for each change that others made, with what it did to a file.
fn rows(look: &Look, changes: &[Change]) -> Vec<String> {
    let row = |group: Vec<&Change>| {
        let c = group[0];
        let names: Vec<String> = group.iter().map(|c| c.called().to_string()).collect();
        let names = fit(&names, 48);
        let what = match &c.became {
            Became::New => look.signed('+', &names),
            Became::Deleted => look.signed('-', &names),
            Became::Renamed(to) => look.signed('~', &format!("{names} → {to}")),
            _ if c.docs_only => look.signed('~', &format!("docs of {names}")),
            _ => look.signed('~', &names),
        };
        let (title, who, when) = match &c.by {
            Some((author, intent, time)) => (title_of(intent).to_string(), look.dim(&look.who(author)), look.dim(&look.ago(time))),
            None => Default::default(),
        };
        vec![what, title, who, when]
    };
    table(&grouped(changes).into_iter().map(row).collect::<Vec<_>>()).lines().map(|l| format!("  {l}")).collect()
}

/// A file that a pull made.
fn made_says(look: &Look, file: &str, new: &[Change]) -> String {
    std::iter::once(look.done(&format!("{file} is new"))).chain(rows(look, new)).collect::<Vec<_>>().join("\n")
}

/// What a pull did to a file, and what is left to its reader. Nothing if it had all of it.
fn says(look: &Look, branch: &str, file: &str, pulled: &Pulled, can: bool) -> Option<String> {
    let got: Vec<Change> = pulled.took.iter().chain(&pulled.new).cloned().collect();
    let mut lines = vec![];
    if !got.is_empty() {
        lines.push(look.done(&format!("{file} has what {} on {branch}", if pulled.took.is_empty() { "is new" } else { "changed" })));
        lines.extend(rows(look, &got));
    }
    lines.extend(left_to(look, branch, file, pulled, (!got.is_empty(), can)));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What a file and its branch both changed, where the file has only its own. `below`: the answer
/// says something else of the file first. `can`: a pull that names the file writes both into it.
pub fn left_to(look: &Look, branch: &str, file: &str, pulled: &Pulled, (below, can): (bool, bool)) -> Vec<String> {
    let mut lines = vec![];
    let (within, of) = if below { ("  ", String::new()) } else { ("", format!("{file}: ")) };
    for c in pulled.fits.iter().chain(&pulled.both) {
        let said = c.said(look).map(|said| format!(": {said}")).unwrap_or_default();
        lines.push(format!("{within}{} {of}{}{said}", look.yellow("!"), c.both(branch)));
    }
    let on = look.on(branch);
    let (code, others): (Vec<&Change>, Vec<&Change>) = pulled.both.iter().partition(|c| can && c.can_mark());
    if !code.is_empty() {
        lines.push(look.dim(&format!("{within}  shadow pull {file}{on} writes both versions into the file, for you to decide")));
    }
    if let Some(first) = others.iter().find(|c| c.became == Became::Changed) {
        let shown = first.shown_by();
        lines.push(look.dim(&format!("{within}  put both changes into {file} ({shown}{on} shows what {branch} has), then shadow save {file}{on} --replace")));
    }
    if !pulled.fits.is_empty() {
        let these = if pulled.both.is_empty() { "both changes" } else { "both changes where they are at different spots" };
        lines.push(look.dim(&format!("{within}  shadow save {file}{} keeps {these}", look.on(branch))));
    }
    lines
}
