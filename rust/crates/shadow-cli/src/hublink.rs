//! Linking a folder to a Hub project: `shadow hub use` and `shadow hub project create`.
//!
//! A folder that already keeps code in its own store takes it along: each branch with its whole
//! history, and the environments that need nobody's approval. The folder is switched to the
//! project last, so a failure on the way leaves it as it was, and running the command again
//! carries on.

use crate::flags::quoted;
use crate::switch::go_along;
use crate::workspace::{
    Data, R, Workspace, code_is_local, env_var, err, err_help, fill_workspace, open_configured, open_workspace, read_config, remember_trust_root, write_config,
};
use indexmap::IndexSet;
use serde_json::{Map, Value, json};
use shadow_codebase::BranchPtr;
use shadow_codebase::docs::{DOCS_REF, DocsPtr};
use shadow_deploy::env::{PromoteOptions, SetConfig};
use shadow_deploy::limits;
use shadow_store::{ObjectStore, StoreError};
use shadow_tools::folder;
use std::collections::HashMap;
use std::path::PathBuf;

/// What branches are made of, each object named by its hash, in the order it is sent: an object
/// after the ones it mentions. What is worked out from these (bundles, test results, evidence) is
/// made again where it is needed.
const CODE: [&str; 7] = ["assets/", "defs/", "docs/", "docmaps/", "releases/", "ns/", "patches/"];
/// How many objects one write carries at most.
const BATCH: usize = 1000;

fn store_err(e: StoreError) -> Box<shadow_core::error::ShadowError> {
    let code = match &e {
        StoreError::Auth(_) => "auth",
        StoreError::Guard(_) => "guard",
        StoreError::Config(_) => "config",
        StoreError::Store(_) => "store",
    };
    err(code, e.to_string())
}

/// What to do with code the folder has when the project has code too.
#[derive(Clone, Debug, PartialEq)]
pub enum Own {
    /// Nobody said: take it along if the project is empty, else ask.
    Ask,
    /// `--bring <branch>`: as a branch of the project, to review and merge.
    As(String),
    /// `--leave`: it stays in the folder's own store.
    Leave,
}

/// What came along from the folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Brought {
    /// Definitions of its own on the folder's `main`.
    pub definitions: usize,
    /// The branches made in the project.
    pub branches: Vec<String>,
    pub environments: Vec<String>,
    /// `main` went to this branch, for a request to bring it to the project's `main`.
    pub to_review: Option<String>,
}

pub struct Linked {
    pub brought: Option<Brought>,
    /// The folder's own code was left where it is.
    pub left: bool,
    /// Definitions of its own on the project's `main` now, and its environments.
    pub definitions: usize,
    pub environments: Vec<String>,
    /// What could not come along, and why.
    pub notes: Vec<String>,
}

/// One branch of a folder's own store.
struct Branch {
    name: String,
    ptr: BranchPtr,
    docs: Option<DocsPtr>,
    /// Definitions that aren't a pinned library's.
    own: usize,
}

/// A branch, when it holds something of its own: code beyond the libraries it pins, a README or
/// a guide.
async fn own_branch(ws: &mut Workspace, name: &str) -> R<Option<Branch>> {
    let cb = &mut ws.envs.cb;
    let Some((ptr, _)) = cb.get_branch(name).await? else { return Ok(None) };
    let ns = cb.get_ns(&ptr.ns).await?;
    let own = cb.own_names(&ns).await?.len();
    let docs = cb.docs_ptr(name).await?.map(|(d, _)| d);
    let written = match own {
        0 => cb.doc_map(name).await?,
        _ => Default::default(),
    };
    let any = own > 0 || written.readme.is_some() || !written.guides.is_empty();
    Ok(any.then(|| Branch { name: name.to_string(), ptr, docs, own }))
}

async fn own_branches(ws: &mut Workspace) -> R<Vec<Branch>> {
    let mut out = vec![];
    for name in ws.envs.cb.branches().await? {
        out.extend(own_branch(ws, &name).await?);
    }
    Ok(out)
}

/// Whether a project holds any code yet. Asks `main` first: a project with code has some there.
async fn has_code(ws: &mut Workspace) -> R<bool> {
    let mut names = ws.envs.cb.branches().await?;
    names.sort_by_key(|n| n != "main");
    for name in names {
        if own_branch(ws, &name).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The hashes a text mentions: its runs of 32 or more hex digits.
fn mentioned(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !matches!(c, '0'..='9' | 'a'..='f')).filter(|s| s.len() >= 32)
}

async fn bodies(store: &dyn ObjectStore, keys: &[String]) -> R<Vec<String>> {
    let mut out = Vec::with_capacity(keys.len());
    for (k, b) in keys.iter().zip(store.get_bodies(keys).await) {
        out.push(b.map_err(store_err)?.ok_or_else(|| err("missing", format!("{k} is not in this folder's store")))?);
    }
    Ok(out)
}

/// The keys of everything these branches are made of: from their pointers on, whatever object an
/// object mentions by its hash. Nothing else in the store is looked at, so work that is on no
/// branch, or on one that isn't offered, stays where it is.
async fn reached(store: &dyn ObjectStore, branches: &[Branch]) -> R<IndexSet<String>> {
    let mut by_hash: HashMap<String, Vec<String>> = HashMap::new();
    for prefix in CODE {
        for k in store.list(prefix).await.map_err(store_err)? {
            if let Some(h) = mentioned(&k).last() {
                by_hash.entry(h.to_string()).or_default().push(k.clone());
            }
        }
    }
    let mut found = IndexSet::new();
    let mut texts: Vec<String> = branches.iter().map(|b| json!([b.ptr, b.docs]).to_string()).collect();
    loop {
        let next: Vec<String> = texts.iter().flat_map(|t| mentioned(t)).filter_map(|h| by_hash.remove(h)).flatten().collect();
        if next.is_empty() {
            return Ok(found);
        }
        texts = bodies(store, &next).await?;
        found.extend(next);
    }
}

/// Give the project everything these branches are made of.
async fn send(from: &dyn ObjectStore, to: &dyn ObjectStore, branches: &[Branch]) -> R<()> {
    let keys = reached(from, branches).await?;
    for prefix in CODE {
        let of: Vec<String> = keys.iter().filter(|k| k.starts_with(prefix)).cloned().collect();
        for part in of.chunks(BATCH) {
            let items: Vec<(String, String)> = part.iter().cloned().zip(bodies(from, part).await?).collect();
            to.put_many(&items).await.map_err(store_err)?;
        }
    }
    Ok(())
}

/// Point branch `name` of the project at what `b` holds: its code, then its docs.
async fn point(to: &dyn ObjectStore, name: &str, b: &Branch) -> R<()> {
    let raced = || err("raced", format!("{name} moved while your code was on its way; run it again"));
    let key = format!("refs/ns/{name}");
    let now = to.get(&key).await.map_err(store_err)?;
    // Servers and pages that follow a branch take a pointer only when its number grows.
    let was = now.as_ref().and_then(|o| serde_json::from_str::<BranchPtr>(&o.body).ok()).map_or(0, |p| p.seq + 1);
    let ptr = BranchPtr { seq: b.ptr.seq.max(was), ..b.ptr.clone() };
    let body = serde_json::to_string(&ptr).unwrap_or_default();
    to.put_if_match(&key, &body, now.as_ref().map(|o| o.etag.as_str())).await.map_err(store_err)?.ok_or_else(raced)?;
    if let Some(d) = &b.docs {
        let key = format!("{DOCS_REF}{name}");
        let now = to.get(&key).await.map_err(store_err)?;
        let was = now.as_ref().and_then(|o| serde_json::from_str::<DocsPtr>(&o.body).ok()).map_or(0, |p| p.seq + 1);
        let body = serde_json::to_string(&DocsPtr { seq: d.seq.max(was), ..d.clone() }).unwrap_or_default();
        to.put_if_match(&key, &body, now.as_ref().map(|o| o.etag.as_str())).await.map_err(store_err)?.ok_or_else(raced)?;
    }
    Ok(())
}

/// Make the folder's environments in the project, as they are: routes, schedules, grants, limits and
/// the version each serves. The project has no code, so one it has already serves nothing yet. One
/// that can't be made there is no reason to stop; it becomes a note.
async fn bring_environments(here: &mut Workspace, there: &mut Workspace, notes: &mut Vec<String>) -> R<Vec<String>> {
    let mut made = vec![];
    let who = there.identity.clone();
    for name in here.envs.list().await? {
        if let Some(rule) = here.envs.rule(&name).await? {
            notes.push(format!("{name} needs approvals, so it is yours to make there: shadow env create {} --approvals {}", quoted(&name), rule.min));
            continue;
        }
        let Some((rec, _)) = here.envs.get(&name).await? else { continue };
        let r = async {
            let (routes, grants) = (Some(rec.config.routes.clone()), Some(rec.config.grants.clone()));
            let same = SetConfig { routes, grants, extra: limits::alone(&rec.config), ..Default::default() };
            match there.envs.get(&name).await? {
                Some(_) => there.envs.reconfigure(&name, same, &who, None).await?,
                None => there.envs.create_with(&name, same, &who).await?,
            };
            if let Some(ns) = &rec.ns {
                there.envs.promote(&name, ns, &who, PromoteOptions::default()).await?;
            }
            R::Ok(())
        };
        match r.await {
            Ok(()) => made.push(name.clone()),
            Err(e) => notes.push(format!("{name} is not there yet: {}", e.message())),
        }
        if !shadow_deploy::secrets::refs_of(&rec).is_empty() {
            notes.push(format!("{name}'s secrets stay on this machine: set them again with shadow secret set {name}"));
        }
    }
    Ok(made)
}

/// Take the folder's code to a project that has none.
async fn bring_all(here: &mut Workspace, there: &mut Workspace, mine: Vec<Branch>, review_as: &str, notes: &mut Vec<String>) -> R<Brought> {
    send(here.store.as_ref(), there.store.as_ref(), &mine).await?;
    let mut out = Brought { definitions: mine.iter().find(|b| b.name == "main").map_or(0, |b| b.own), ..Default::default() };
    for b in &mine {
        match point(there.store.as_ref(), &b.name, b).await {
            Ok(()) => out.branches.push(b.name.clone()),
            // The project's rule for `main`: a machine's changes need a person's approval first.
            Err(e) if e.code == "guard" && b.name == "main" => {
                let name = if mine.iter().any(|b| b.name == review_as) { format!("{review_as}-main") } else { review_as.to_string() };
                point(there.store.as_ref(), &name, b).await?;
                out.branches.push(name.clone());
                out.to_review = Some(name);
            }
            Err(e) => return Err(e),
        }
    }
    fill_workspace(there, false, true).await?;
    out.environments = bring_environments(here, there, notes).await?;
    Ok(out)
}

/// The config of a folder linked to a project: its store, who you are there, and none of the
/// keys it had pinned for the store before.
fn linked_config(mut cfg: Map<String, Value>, store: &str, handle: &str) -> Map<String, Value> {
    if cfg.get("store").and_then(Value::as_str) != Some(store) {
        cfg.shift_remove("trustRoot");
        cfg.shift_remove("hubKey");
    }
    cfg.insert("store".into(), json!(store));
    let id = cfg.get("identity").and_then(Value::as_str);
    if !handle.is_empty() && (id.is_none() || id == Some("human:local")) {
        cfg.insert("identity".into(), json!(format!("human:{handle}")));
    }
    cfg
}

/// Point the folder whose workspace is `root` at the project `slug`, whose store is at `store`.
pub async fn link(root: PathBuf, slug: &str, store: &str, handle: &str, own: Own) -> R<Linked> {
    if env_var("SHADOW_STORE").is_some() {
        return Err(err_help(
            "config",
            "SHADOW_STORE is set, and it wins over the project a folder uses",
            "S0801",
            &["unset it and run this again, or keep it and skip this: it already says which store to use"],
        ));
    }
    let mut here = match code_is_local(Some(&root)) && root.join("store").exists() {
        true => Some(open_workspace(Some(root.clone()), None)?),
        false => None,
    };
    let mine = match &mut here {
        Some(ws) => own_branches(ws).await?,
        None => vec![],
    };
    let mut cfg = linked_config(read_config(&root), store, handle);
    let mut there = open_configured(root.clone(), cfg.clone(), None, Data::Beside, Ok)?;
    let mut out = Linked { brought: None, left: false, definitions: 0, environments: vec![], notes: vec![] };
    // The branch whose files the folder has.
    let was = folder::branch(&cfg).to_string();
    // The folder's own branches that the project has, by the names that they have there.
    let mut names: Vec<(String, String)> = vec![];
    match (&mut here, own) {
        (Some(here), Own::As(branch)) if !mine.is_empty() => {
            if there.envs.cb.get_branch(&branch).await?.is_some() {
                return Err(err_help("exists", format!("{slug} already has a branch {branch}"), "S0801", &["pick another name for yours: --bring <branch>"]));
            }
            let its: Vec<Branch> = mine.into_iter().filter(|b| b.name == was).collect();
            let Some(b) = its.first() else { return Err(err("missing", format!("this folder's {was} has nothing of its own to bring"))) };
            send(here.store.as_ref(), there.store.as_ref(), &its).await?;
            fill_workspace(&mut there, false, true).await?;
            point(there.store.as_ref(), &branch, b).await?;
            names.push((was.clone(), branch.clone()));
            out.brought = Some(Brought { definitions: b.own, branches: vec![branch.clone()], environments: vec![], to_review: Some(branch) });
        }
        (_, Own::As(_)) => return Err(err("missing", "this folder has no code of its own to bring")),
        (Some(here), Own::Ask) if !mine.is_empty() => {
            let mut new = false;
            for head in mine.iter().filter_map(|b| b.ptr.head.as_ref()) {
                new |= there.store.get_body(&format!("patches/{head}")).await.map_err(store_err)?.is_none();
            }
            if new && !has_code(&mut there).await? {
                let review_as = slug.rsplit('/').next().unwrap_or(slug);
                out.brought = Some(bring_all(here, &mut there, mine, review_as, &mut out.notes).await?);
            } else if new {
                let what = match mine.iter().map(|b| b.own).max() {
                    Some(n) if n > 0 => count(n, "definition"),
                    _ => "docs".into(),
                };
                return Err(err_help(
                    "exists",
                    format!("{slug} already has code, and so does this folder ({what})"),
                    "S0801",
                    &[
                        &format!("to review and merge yours, bring it as a branch: `shadow hub use {slug} --bring <branch>`"),
                        &format!("to leave it in {}, where it is now: `shadow hub use {slug} --leave`", root.join("store").display()),
                    ],
                ));
            }
            let review = out.brought.as_ref().and_then(|b| b.to_review.clone());
            let its = there.envs.cb.branches().await?;
            for name in here.envs.cb.branches().await? {
                let there = review.clone().filter(|_| name == "main").unwrap_or_else(|| name.clone());
                names.extend(its.contains(&there).then_some((name, there)));
            }
        }
        (_, _) => {
            out.left = !mine.is_empty();
            // An empty project starts as `shadow init` starts a folder.
            let bare = there.envs.cb.get_branch("main").await?.is_none();
            let none = bare && there.envs.list().await?.is_empty();
            fill_workspace(&mut there, none, true).await?;
        }
    }
    if let Some(here) = here.as_mut().filter(|_| !names.is_empty()) {
        go_along(here, store, &names)?;
    }
    match names.iter().find(|(name, _)| *name == was) {
        Some((_, name)) => folder::set_branch(&mut cfg, name),
        None if there.envs.cb.get_branch(&was).await?.is_none() => folder::set_branch(&mut cfg, "main"),
        None => {}
    }
    write_config(&root, &cfg)?;
    remember_trust_root(&mut there).await;
    if let Some((p, _)) = there.envs.cb.get_branch("main").await? {
        let ns = there.envs.cb.get_ns(&p.ns).await?;
        out.definitions = there.envs.cb.own_names(&ns).await?.len();
    }
    out.environments = there.envs.list().await?;
    Ok(out)
}

pub use shadow_core::text::counted as count;

/// "a", "a and b", "a, b and c".
pub fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::init_workspace;
    use shadow_codebase::EditRequest;

    async fn save(ws: &mut Workspace, branch: &str, source: &str) {
        let req = EditRequest { source: Some(source.into()), author: "agent:helper".into(), intent: "a change".into(), ..Default::default() };
        ws.envs.cb.edit(branch, &req).await.unwrap();
    }

    /// A folder with two changes on `main`, one on `sketch`, and a `dev` that serves a route.
    async fn folder(dir: &std::path::Path) -> Workspace {
        let mut ws = init_workspace(Some(dir.join(".shadow")), true, true).await.unwrap().ws;
        save(&mut ws, "main", "/// Says hello.\nfn site.hello(name: Text): Text { \"Hello, \" ++ name }").await;
        save(&mut ws, "main", "test siteHello { site.hello(\"Ada\") == \"Hello, Ada\" }").await;
        ws.envs.cb.fork("main", "sketch").await.unwrap();
        save(&mut ws, "sketch", "fn site.idea(): Text { \"not for everyone yet\" }").await;
        let who = ws.identity.clone();
        let routes = [("GET /hello/:name".to_string(), "site.hello".to_string())].into_iter().collect();
        let extra = [(limits::KEY.to_string(), json!({ "requestSteps": 50_000_000 }))].into_iter().collect();
        ws.envs.reconfigure("dev", SetConfig { routes: Some(routes), extra, ..Default::default() }, &who, None).await.unwrap();
        let ns = ws.envs.cb.ns_hash_of("main").await.unwrap();
        ws.envs.promote("dev", &ns, &who, PromoteOptions::default()).await.unwrap();
        ws
    }

    #[tokio::test]
    async fn an_empty_project_gets_the_folders_branches_history_docs_and_environments() {
        let tmp = tempfile::tempdir().unwrap();
        let mut here = folder(&tmp.path().join("notes")).await;
        let mut there = open_workspace(Some(tmp.path().join("project")), None).unwrap();
        let mine = own_branches(&mut here).await.unwrap();
        assert!(!has_code(&mut there).await.unwrap());
        let mut notes = vec![];
        let got = bring_all(&mut here, &mut there, mine, "notes", &mut notes).await.unwrap();
        assert_eq!(got.definitions, 2);
        assert_eq!((got.branches, got.environments, got.to_review), (vec!["main".to_string(), "sketch".into()], vec!["dev".to_string()], None));
        assert_eq!(notes, Vec::<String>::new());
        for b in ["main", "sketch"] {
            assert_eq!(there.envs.cb.ns_hash_of(b).await.unwrap(), here.envs.cb.ns_hash_of(b).await.unwrap());
            let ids = |l: Vec<shadow_codebase::Logged>| l.into_iter().map(|x| x.hash).collect::<Vec<_>>();
            assert_eq!(ids(there.envs.cb.log(b, 50).await.unwrap()), ids(here.envs.cb.log(b, 50).await.unwrap()));
        }
        assert!(there.envs.cb.doc_map("main").await.unwrap().names.contains_key("site.hello"));
        let (dev, _) = there.envs.get("dev").await.unwrap().unwrap();
        assert_eq!(dev.ns, Some(there.envs.cb.ns_hash_of("main").await.unwrap()));
        assert!(dev.entries.contains_key("GET /hello/:name"));
        assert_eq!(dev.config.extra[limits::KEY], json!({ "requestSteps": 50_000_000 }));
        // The code there is whole: it takes another change.
        save(&mut there, "main", "fn site.bye(): Text { site.hello(\"nobody\") }").await;
        assert!(has_code(&mut there).await.unwrap());
    }

    #[tokio::test]
    async fn a_branch_takes_only_what_it_is_made_of() {
        let tmp = tempfile::tempdir().unwrap();
        let mut here = folder(&tmp.path().join("notes")).await;
        let mut there = open_workspace(Some(tmp.path().join("project")), None).unwrap();
        let main: Vec<Branch> = own_branches(&mut here).await.unwrap().into_iter().filter(|b| b.name == "main").collect();
        send(here.store.as_ref(), there.store.as_ref(), &main).await.unwrap();
        fill_workspace(&mut there, false, true).await.unwrap();
        point(there.store.as_ref(), "work", &main[0]).await.unwrap();
        let of = |ns: shadow_codebase::NsMap, n: &str| ns.get(n).cloned();
        let sketch = here.envs.cb.ns_hash_of("sketch").await.unwrap();
        let idea = of(here.envs.cb.get_ns(&sketch).await.unwrap(), "site.idea").unwrap();
        assert!(here.store.get(&format!("defs/{idea}")).await.unwrap().is_some());
        assert!(there.store.get(&format!("defs/{idea}")).await.unwrap().is_none());
        // It merges into a `main` that began on its own.
        there.envs.cb.merge("work", "main", "human:local").await.unwrap();
        let (p, _) = there.envs.cb.get_branch("main").await.unwrap().unwrap();
        assert!(there.envs.cb.branch_set(&p).await.unwrap().held.is_empty());
        let ns = there.envs.cb.get_ns(&p.ns).await.unwrap();
        assert_eq!(there.envs.cb.own_names(&ns).await.unwrap(), ["site.hello", "siteHello"]);
    }

    #[tokio::test]
    async fn a_fresh_folder_has_nothing_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ws = init_workspace(Some(tmp.path().join(".shadow")), true, true).await.unwrap().ws;
        assert!(own_branches(&mut ws).await.unwrap().is_empty());
    }

    #[test]
    fn another_projects_keys_are_not_kept() {
        let cfg = |v: Value| v.as_object().unwrap().clone();
        let was = cfg(json!({ "store": "https://hub.test/p/ada/one", "identity": "human:local", "trustRoot": "r1", "hubKey": "k1", "registry": "x" }));
        let other = linked_config(was.clone(), "https://hub.test/p/ada/two", "ada");
        assert_eq!(Value::Object(other), json!({ "store": "https://hub.test/p/ada/two", "identity": "human:ada", "registry": "x" }));
        assert_eq!(linked_config(was, "https://hub.test/p/ada/one", "ada")["trustRoot"], json!("r1"));
    }
}
