//! The files of a project and a branch that others change too: `shadow save` saves them as one
//! change, keeps what the others did ([`shadow_tools::saved`]) and says so, and `shadow pull`
//! brings that into the files.

use crate::clone::{has_no_code, says as wrote_says, write_branch};
use crate::workspace::{R, Workspace, env_var, err, err_help};
use crate::{Args, asset_files, close_matches, label, out, read_source};
use serde_json::{Value, json};
use shadow_codebase::docs::README;
use shadow_core::text::counted as count;
use shadow_deploy::look::{Look, fit, table};
use shadow_deploy::requests::title_of;
use shadow_lang::diagnostics::{RenderOpts, render_warnings};
use shadow_tools::saved::{self, Became, Change, File, Notes, Options, Outcome, Pulled, Replace, grouped, newer, on, pulls, replacing, who_has};
use shadow_tools::workbench::is_workbench;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// `.shd` files of a project that are looked at, at most.
const LOOKED_AT: usize = 2000;
/// Its folders that are looked into, at most: a project can be made in a home folder by mistake.
const LOOKED_INTO: usize = 20_000;

/// What is noted about this project's files. The branches of another store are other ones.
pub fn notes(ws: &Workspace) -> Notes {
    let store = env_var("SHADOW_STORE").or_else(|| ws.config.get("store").and_then(Value::as_str).map(str::to_string));
    Notes::new(&ws.root, &store.unwrap_or_default())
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
    let full = std::fs::canonicalize(file).unwrap_or_else(|_| PathBuf::from(file));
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
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        let says = format!("a guide's file name must be lower case letters, digits and dashes, like `getting-started.md` (not `{name}.md`)");
        return Err(err_help("usage", says, "S0802", &[]));
    }
    Ok(Some(name.into()))
}

/// A file that a command reads, and what it says.
pub struct Source {
    /// What the command calls it: `-` is what somebody types or pipes in.
    pub file: String,
    pub text: String,
    path: String,
    pub assets: Vec<(String, Vec<u8>)>,
    guide: Option<String>,
}

impl Source {
    fn read(ws: &Workspace, file: &str) -> R<Source> {
        let (text, guide) = (read_source(file)?, guide_of(file)?);
        let (path, assets) = (path_of(ws, file), asset_files(&text, file));
        Ok(Source { file: file.into(), text, path, assets, guide })
    }

    fn file(&self) -> File<'_> {
        File { path: &self.path, label: self.label(), text: &self.text, assets: &self.assets, guide: self.guide.as_deref() }
    }

    pub fn label(&self) -> &str {
        label(&self.file)
    }

    pub fn is_scratch(&self) -> bool {
        self.guide.is_none() && is_workbench(&self.text)
    }
}

/// The files that a save names, or all that the project has.
pub fn to_save(ws: &Workspace, named: &[String], branch: &str) -> R<Vec<Source>> {
    let mut files: Vec<Source> = vec![];
    for file in named {
        let new = Source::read(ws, file)?;
        if files.iter().all(|f| f.path != new.path) {
            files.push(new);
        }
    }
    if let Some(f) = files.iter().find(|f| f.file == "-" || f.is_scratch()).filter(|_| files.len() > 1) {
        let why = if f.file == "-" {
            "`-` can't be saved with files: save them in a command of their own".into()
        } else {
            format!("{} is a scratch file, which is saved by itself: `shadow save {}`", f.file, f.file)
        };
        return Err(err("usage", why));
    }
    if !named.is_empty() {
        return Ok(files);
    }
    let guides = notes(ws).files(branch).into_iter().filter(|f| f.ends_with(".md")).map(|f| project(ws).join(f)).filter(|f| f.is_file());
    for path in sources(&folder(ws)).into_iter().chain(guides) {
        files.push(Source::read(ws, &from_here(&path))?);
    }
    files.retain(|f| !f.is_scratch());
    if files.is_empty() {
        let help = format!("`shadow pull{}` writes the code that {branch} has into files", on(branch));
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

fn defined_in(source: &str) -> Vec<String> {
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
    Ok(done)
}

/// The `.shd` files in the folder of a project, but not those of another project inside it.
pub fn sources(project: &Path) -> Vec<PathBuf> {
    let (mut folders, mut found) = (VecDeque::from([project.to_path_buf()]), vec![]);
    for _ in 0..LOOKED_INTO {
        let Some(folder) = folders.pop_front() else { break };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            let is_folder = entry.file_type().is_ok_and(|t| t.is_dir());
            if name.starts_with('.') {
                continue;
            } else if is_folder && name != "node_modules" && name != "target" && !path.join(".shadow").is_dir() {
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
    let mut lines: Vec<String> = newer(look, branch, &done.left, true).into_iter().map(note).collect();
    if !done.left.is_empty() {
        let (file, has) = who_has(&done.left);
        lines.push(look.dim(&format!("    {} brings this into the {file}", pulls(branch, &done.left))));
        lines.extend(done.back.iter().map(|how| look.dim(&format!("    {how} goes back to what the {file} {has}"))));
    }
    lines.extend(replacing(look, branch, &done.replaced).into_iter().map(note));
    for (i, gone) in &done.gone {
        let names = look.names(gone, 40);
        let (are, them) = if gone.len() == 1 { ("is", "it") } else { ("are", "them") };
        lines.push(note(format!("{names} {are} no longer in {}, and still on {branch}", files[*i].file)));
        let all = if gone.len() < 9 { gone.join(" ") } else { format!("{} ..", gone[0]) };
        lines.push(look.dim(&format!("    shadow delete {all}{} removes {them}", on(branch))));
    }
    lines
}

/// The same for programs, in the fields of the edit.
pub fn add_json(data: &mut Value, files: &[Source], done: &Outcome) {
    let changes = |c: &[Change]| Value::Array(c.iter().map(Change::to_json).collect());
    let gone = done.gone.iter().flat_map(|(i, names)| names.iter().map(|n| json!({ "name": n, "file": files[*i].file })));
    for (key, value) in [("left", changes(&done.left)), ("replaced", changes(&done.replaced)), ("gone", gone.collect())] {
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
/// In a folder without code: all that the branch has.
pub async fn pull(ws: &mut Workspace, a: &Args, json: bool, branch: &str, look: &Look) -> R<u8> {
    let (notes, author, project) = (notes(ws), ws.identity.clone(), project(ws));
    let named: Vec<String> = a.pos[1..].to_vec();
    let files: Vec<String> = if named.is_empty() {
        notes.files(branch).into_iter().map(|f| project.join(f)).filter(|f| f.is_file()).map(|f| from_here(&f)).collect()
    } else {
        named
    };
    if files.is_empty() && a.pos.len() == 1 && has_no_code(&ws.root) {
        return pull_all(ws, json, branch, look).await;
    }
    if files.is_empty() {
        let help = "name the files: `shadow pull app.shd`";
        return Err(err_help("usage", format!("no file here was saved to {branch} yet"), "S0801", &[help]));
    }
    let (mut data, mut said, mut open) = (vec![], vec![], false);
    for file in &files {
        let it = Source::read(ws, file)?;
        if it.is_scratch() {
            return Err(err("usage", format!("{file} is a scratch file: `shadow scratch <name> --out {file}` writes the newest version into it")));
        }
        let pulled = saved::pull(&mut ws.envs, &notes, it.file(), branch, &author).await?;
        let beside = Path::new(file).parent().map(Path::to_path_buf).unwrap_or_default();
        let assets = pulled.assets.iter().map(|(path, bytes)| (beside.join(path), &bytes[..]));
        for (path, bytes) in assets.chain(pulled.text.iter().map(|t| (PathBuf::from(file), t.as_bytes()))) {
            std::fs::write(&path, bytes).map_err(|e| err("io", format!("{}: {e}", path.display())))?;
        }
        open |= !pulled.both.is_empty();
        said.extend(says(look, branch, file, &pulled));
        let changes = |c: &[Change]| Value::Array(c.iter().map(Change::to_json).collect());
        data.push(json!({ "file": file, "took": changes(&pulled.took), "both": changes(&pulled.both) }));
        pulled.keep(&notes, &it.path, branch);
    }
    if said.is_empty() {
        let these = if let [one] = &files[..] { format!("{one} is") } else { format!("{} files are", files.len()) };
        said.push(format!("{these} up to date with {branch}"));
    }
    out(json, &said.join("\n"), json!(data));
    Ok(u8::from(open))
}

async fn pull_all(ws: &mut Workspace, json: bool, branch: &str, look: &Look) -> R<u8> {
    let mut wrote = write_branch(ws, branch).await?;
    let folder = project(ws);
    for path in wrote.files.iter_mut().map(|(path, _)| path).chain(&mut wrote.kept) {
        *path = from_here(&folder.join(&*path));
    }
    let data: Vec<Value> = wrote.files.iter().map(|(file, names)| json!({ "file": file, "took": [], "both": [], "wrote": names })).collect();
    let first = match &wrote.files[..] {
        [] => format!("{branch} has no code yet"),
        [(file, _)] => look.done(&format!("Wrote {branch}'s code to {file}")),
        files => look.done(&format!("Wrote {branch}'s code to {}", count(files.len(), "file"))),
    };
    let mut lines = vec![first];
    lines.extend(wrote_says(look, branch, &wrote, vec![]));
    if wrote.app && !wrote.files.is_empty() {
        lines.push(format!("\nNext: {}", look.bold(&format!("shadow dev{}", on(branch)))));
    }
    out(json, &lines.join("\n"), json!(data));
    Ok(0)
}

/// What a pull did to a file, and what is left to its reader. Nothing if it had all of it.
fn says(look: &Look, branch: &str, file: &str, pulled: &Pulled) -> Option<String> {
    if pulled.took.is_empty() && pulled.both.is_empty() {
        return None;
    }
    let mut lines = vec![];
    if !pulled.took.is_empty() {
        lines.push(look.done(&format!("{file} has what changed on {branch}")));
        let row = |group: Vec<&Change>| {
            let c = group[0];
            let names: Vec<String> = group.iter().map(|c| c.called().to_string()).collect();
            let names = fit(&names, 48);
            let what = match &c.became {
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
        lines.extend(table(&grouped(&pulled.took).into_iter().map(row).collect::<Vec<_>>()).lines().map(|l| format!("  {l}")));
    }
    for c in &pulled.both {
        let said = c.said(look).map(|said| format!(": {said}")).unwrap_or_default();
        lines.push(format!("  {} {}{said}", look.yellow("!"), c.both(branch)));
    }
    let changed: Vec<&Change> = pulled.both.iter().filter(|c| c.became == Became::Changed).collect();
    if let [first, ..] = &changed[..] {
        let on = on(branch);
        lines.push(
            look.dim(&format!("    put both changes into {file} ({}{on} shows what {branch} has), then shadow save {file}{on} --replace", first.shown_by())),
        );
    }
    Some(lines.join("\n"))
}
