//! `shadow clone <org>/<project> [folder]`: a project of a Hub in a folder of its own, with its
//! code as files. And [`write_branch`], for any folder that has none of its project's code yet.

use crate::Args;
use crate::flags::quoted;
use crate::hubaccount::{
    HubSession, Joined, can_see, folder_project, host_of, hub_session, hub_url, joined, named_hub, project_slug, read_hub_session, sign_in, slug_ok, typed,
};
use crate::hublink::{Own, link};
use crate::saving::{notes, project, sources};
use crate::workspace::{DEV_ENV, R, Workspace, env_var, err, err_help, open_workspace, read_config};
use serde_json::Value;
use shadow_core::error::ShadowError;
use shadow_deploy::look::{Look, fit, table};
use shadow_deploy::util::count;
use shadow_tools::saved::{Written, older, on, whole};
use std::fs::{File, create_dir, read, read_dir, remove_dir, remove_dir_all, remove_file};
use std::io::{ErrorKind, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};

/// Files that a command names, at most.
const NAMED: usize = 20;
/// Definitions that it names, at most, of those that are in none.
const LEFT: usize = 5;

/// What a folder got when a branch was written into it.
#[derive(Default)]
pub struct Wrote {
    /// The files that are new, with the definitions in each. A guide or an asset has none.
    pub files: Vec<(String, Vec<String>)>,
    /// The ones that were there and aren't what the branch has.
    pub kept: Vec<String>,
    /// The definitions that no file has, as they still use older versions: each with what of.
    pub behind: Vec<(String, Vec<String>)>,
    /// Whether it is an app, which `shadow dev` can serve.
    pub app: bool,
}

/// What a command made in a folder. It goes again unless the command gets to its end.
#[derive(Default)]
pub struct Made(Vec<(PathBuf, bool)>);

impl Made {
    /// Files that a project doesn't have yet, with their assets, and what is in each. All of them or,
    /// when something is in the way, none.
    pub fn write<'a>(&mut self, project: &Path, branch: &str, files: impl IntoIterator<Item = &'a Written>) -> R<Vec<(String, Vec<String>)>> {
        let mut wrote = vec![];
        for f in files {
            let beside = f.path.rsplit_once('/').map(|(folder, _)| format!("{folder}/")).unwrap_or_default();
            let assets = f.assets.iter().map(|(path, bytes)| (format!("{beside}{path}"), &bytes[..], vec![]));
            for (path, bytes, names) in std::iter::once((f.path.clone(), f.text.as_bytes(), f.names.clone())).chain(assets) {
                // Somebody else's names must not lead out of the folder, or into what is hidden in it.
                let plain = |c| matches!(c, Component::Normal(part) if !part.to_string_lossy().starts_with('.'));
                if !Path::new(&path).components().all(plain) {
                    return Err(err("integrity", format!("{branch} has something that can't be a file here: {path}")));
                }
                let full = project.join(&path);
                match self.file(&full, bytes) {
                    Ok(()) => wrote.push((path, names)),
                    Err(e) if e.kind() == ErrorKind::AlreadyExists && read(&full).is_ok_and(|there| there == bytes) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(in_the_way(&path, branch)),
                    Err(e) => return Err(err("io", format!("{}: {e}", full.display()))),
                }
            }
        }
        Ok(wrote)
    }

    /// A folder, and the ones that it is in.
    fn folder(&mut self, path: &Path) -> std::io::Result<()> {
        let missing: Vec<&Path> = path.ancestors().take_while(|p| !p.as_os_str().is_empty() && !p.exists()).collect();
        for dir in missing.into_iter().rev() {
            create_dir(dir)?;
            self.0.push((dir.into(), false));
        }
        Ok(())
    }

    fn file(&mut self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        path.parent().map_or(Ok(()), |folder| self.folder(folder))?;
        let mut file = File::create_new(path)?;
        self.0.push((path.into(), false));
        file.write_all(bytes)
    }

    /// A folder that isn't there yet, with everything that gets into it.
    fn all_in(&mut self, path: &Path) {
        self.0.push((path.into(), true));
    }

    pub fn stay(mut self) {
        self.0.clear();
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        for (path, all) in self.0.iter().rev() {
            let _ = if *all { remove_dir_all(path) } else { remove_file(path).or_else(|_| remove_dir(path)) };
        }
    }
}

/// Another file is where one is to be written.
pub fn in_the_way(path: &str, branch: &str) -> Box<ShadowError> {
    let help = "move it somewhere else, then run this again";
    err_help("exists", format!("{path} is there already, and {branch} has another one"), "S0801", &[help])
}

/// Whether a project has a guide already, and not as the branch does. It stays.
pub fn has_another(project: &Path, f: &Written) -> bool {
    f.names.is_empty() && read(project.join(&f.path)).is_ok_and(|there| there != f.text.as_bytes())
}

/// Whether the folder of a project can get all of its code as files: there is none in it.
pub fn has_no_code(root: &Path) -> bool {
    root.ends_with(".shadow") && root.parent().is_some_and(|folder| sources(folder).is_empty())
}

/// Whether a folder has nothing in it but what is hidden, such as `.git` or `.shadow`.
pub fn is_empty(folder: &Path) -> bool {
    read_dir(folder).is_ok_and(|all| all.flatten().all(|e| e.file_name().to_string_lossy().starts_with('.')))
}

/// What a project is called: as on its Hub, or else as its folder.
fn called(ws: &Workspace) -> String {
    let store = env_var("SHADOW_STORE").or_else(|| ws.config.get("store").and_then(Value::as_str).map(str::to_string));
    let on_hub = store.as_deref().and_then(|s| s.split_once("/p/")?.1.split('/').nth(1)).filter(|name| slug_ok(name)).map(str::to_string);
    on_hub.or_else(|| folder_project(&ws.root)).unwrap_or_else(|| "main".into())
}

/// Write all of a branch into the folder of its project, which has none of the code yet. All of
/// it or, when something is in the way, nothing.
pub async fn write_branch(ws: &mut Workspace, branch: &str) -> R<Wrote> {
    let (folder, name) = (project(ws), called(ws));
    let mut whole = whole(&mut ws.envs, branch, &name).await?;
    // Its routes are in the code, or else in what is set for `dev`.
    let app = whole.app || ws.envs.get(DEV_ENV).await?.is_some_and(|(dev, _)| !dev.config.routes.is_empty());
    let mut wrote = Wrote { app, behind: std::mem::take(&mut whole.behind), ..Default::default() };
    wrote.kept = whole.files.extract_if(.., |f| has_another(&folder, f)).map(|f| f.path).collect();
    let mut made = Made::default();
    wrote.files = made.write(&folder, branch, &whole.files)?;
    made.stay();
    whole.keep(&notes(ws), branch);
    Ok(wrote)
}

/// The definitions that no file has, and how to get one into a file.
pub fn left_out(look: &Look, branch: &str, behind: &[(String, Vec<String>)]) -> Vec<String> {
    let [(first, old), more @ ..] = behind else { return vec![] };
    let mark = look.yellow("!");
    let mut lines = if more.is_empty() {
        vec![format!("  {mark} {first} is in no file, as it still uses {}", older(old))]
    } else {
        let shown = if behind.len() > LEFT + 1 { LEFT } else { behind.len() };
        let row = |(name, old): &(String, Vec<String>)| vec![format!("    {name}"), look.dim(&older(old))];
        let mut rows: Vec<Vec<String>> = behind[..shown].iter().map(row).collect();
        if shown < behind.len() {
            rows.push(vec![look.dim(&format!("    and {} more", behind.len() - shown))]);
        }
        let first = format!("  {mark} {} are in no file, as they still use older versions", count(behind.len(), "definition"));
        std::iter::once(first).chain(table(&rows).lines().map(str::to_string)).collect()
    };
    let how = format!("shadow scratch {}{} --out edit.shd", quoted(first), on(branch));
    lines.push(format!("    {how}{}", look.dim("  to bring it up to date")));
    lines
}

/// Of a guide that was there already.
pub fn stayed(look: &Look, branch: &str, path: &str) -> String {
    format!("  {} {path} was there already and stays. {branch} has another one", look.yellow("!"))
}

/// The files, one on a line, and the ones that stayed. `more` are rows about others.
pub fn says(look: &Look, branch: &str, wrote: &Wrote, more: Vec<Vec<String>>) -> Vec<String> {
    let shown = if wrote.files.len() > NAMED + 1 { NAMED } else { wrote.files.len() };
    let row = |(path, names): &(String, Vec<String>)| vec![format!("  {path}"), format!(" {}", look.dim(&fit(names, 48)))];
    let mut rows: Vec<Vec<String>> = wrote.files[..shown].iter().map(row).collect();
    if shown < wrote.files.len() {
        rows.push(vec![look.dim(&format!("  and {} more", wrote.files.len() - shown))]);
    }
    rows.extend(more);
    let mut lines: Vec<String> = table(&rows).lines().map(str::to_string).collect();
    lines.extend(wrote.kept.iter().map(|path| stayed(look, branch, path)));
    lines.extend(left_out(look, branch, &wrote.behind));
    lines
}

/// Who is signed in to the Hub that has the project. A person who gives its address signs in on
/// the way. None: they changed their mind.
async fn session(a: &Args, named: &str) -> R<Option<HubSession>> {
    let Some(hub) = named_hub(named) else { return hub_session().map(Some) };
    match read_hub_session() {
        Some(s) => Ok(Some(s)),
        None if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() => {
            let hub = hub_url(&hub)?;
            Ok(sign_in(&hub, a.on("no-browser")).await?.and_then(|_| read_hub_session()))
        }
        None => {
            let help = format!("sign this terminal in: `shadow hub login {}`", typed(&hub));
            Err(err_help("auth", format!("not signed in to {}", host_of(&hub)), "S0801", &[&help]))
        }
    }
}

/// Refuse a folder that has something in it.
fn check_free(folder: &str, slug: &str, store: &str) -> R<()> {
    let path = Path::new(folder);
    if read_config(&path.join(".shadow")).get("store").and_then(Value::as_str) == Some(store) {
        let help = format!("`shadow pull` in {folder} brings what others changed into its files");
        return Err(err_help("exists", format!("{folder} has {slug} already"), "S0801", &[&help]));
    }
    if !path.exists() || is_empty(path) && !path.join(".shadow").exists() {
        return Ok(());
    }
    let what = if path.is_dir() { "a folder with something in it" } else { "a file" };
    Err(err_help("exists", format!("{folder} is there already, {what}"), "S0801", &[&format!("name another folder: `shadow clone {slug} <folder>`")]))
}

/// `shadow clone <org>/<project> [folder]`.
pub async fn clone_command(a: &Args) -> R<u8> {
    let named = a.pos[1].as_str();
    // Both win over the project of a folder, so the new folder would go on with another one.
    if env_var("SHADOW_STORE").is_some() {
        let help = "in a folder without code, `shadow pull` writes that project's code as files";
        return Err(err_help("config", "SHADOW_STORE is set, and it says which project every folder uses", "S0801", &[help, "or unset it and run this again"]));
    }
    if env_var("SHADOW_HOME").is_some() {
        return Err(err_help("config", "SHADOW_HOME is set, and it says which project every folder uses", "S0801", &["unset it and run this again"]));
    }
    let Some(s) = session(a, named).await? else { return Ok(130) };
    let slug = project_slug(&s, named)?;
    can_see(&s, &slug, "shadow clone").await?;
    let folder = a.pos.get(2).map_or_else(|| slug.rsplit('/').next().unwrap_or(&slug), String::as_str);
    let store = format!("{}/p/{slug}", s.url);
    check_free(folder, &slug, &store)?;
    let branch = a.flag("on").unwrap_or("main");
    let io = |e: std::io::Error| err("io", format!("{folder}: {e}"));
    let mut made = Made::default();
    made.folder(Path::new(folder)).map_err(io)?;
    let root = std::fs::canonicalize(folder).map_err(io)?.join(".shadow");
    made.all_in(&root);
    let cloning = async {
        let linked = link(root.clone(), &slug, &store, s.handle.as_deref().unwrap_or_default(), Own::Ask).await?;
        let wrote = write_branch(&mut open_workspace(Some(root.clone()), None)?, branch).await?;
        R::Ok((linked, wrote))
    };
    let (linked, wrote) = tokio::select! {
        done = cloning => done?,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("Cancelled. Nothing is left of it.");
            return Ok(130);
        }
    };
    made.stay();
    joined(&s, &slug, &root, &linked, &wrote, Joined { folder: Some(folder), branch, new: true, json: a.on("json") })?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_failed_command_made_goes_again() {
        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        std::fs::create_dir(at("docs")).unwrap();
        std::fs::write(at("docs/mine.md"), "Mine").unwrap();
        let mut made = Made::default();
        made.file(&at("docs/theirs.md"), b"Theirs").unwrap();
        made.file(&at("shop/parts/cart.shd"), b"").unwrap();
        assert_eq!(made.file(&at("docs/mine.md"), b"Theirs").unwrap_err().kind(), ErrorKind::AlreadyExists);
        made.folder(&at("new/one")).unwrap();
        made.all_in(&at("new/one/.shadow"));
        std::fs::create_dir_all(at("new/one/.shadow/keys")).unwrap();
        std::fs::write(at("new/one/.shadow/keys/k"), "").unwrap();
        drop(made);
        let left: Vec<_> = read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!((left, std::fs::read_to_string(at("docs/mine.md")).unwrap().as_str()), (vec!["docs".into()], "Mine"));
        assert!(!at("docs/theirs.md").exists());

        let mut made = Made::default();
        made.file(&at("shop/cart.shd"), b"").unwrap();
        made.stay();
        assert!(at("shop/cart.shd").exists());
    }
}
