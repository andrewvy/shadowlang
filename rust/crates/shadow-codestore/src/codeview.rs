//! Read-only views of a project's code, for the Hub's pages: names, a definition with its
//! source, a name's history, a pinned library, and search. `GET /v1/code/*` below a store.
//!
//! `builtins` and `builtin?name=` describe what the runtime itself provides (effects such as `Db`,
//! functions such as `List.map`, types such as `Result`): the same for every project and
//! branch, so they read no namespace. So are `guide`, the language's guide as pages (its contents,
//! `page=` for one of them, `q=` to search it), and `explain`, the error codes and lints that
//! `shadow explain` knows (`id=` for what one means). Those two are in codeview/guide.rs.
//!
//! With `marked=1` a definition comes as `code`, its lines in pieces that say what is a keyword, a
//! text or a name with a page, for a page to colour and link, and as `about` what to say of each of
//! those names where a reader points at it. One too long for that has its `source` all the same.
//!
//! `names` lists every name; `tree` (codeview/tree.rs) the modules and one part of the names at a
//! time, for a page about a project of any size.
//!
//! `release` says what a library's release performs and uses, and what each version up to it changed.
//!
//! Every answer is JSON. `at` picks the code: a branch (`main`, the default), `env:<name>` (what
//! that environment serves), a namespace hash (`sh1_..`), or a library's release that the store
//! holds (`release:<hash>`). `release:std` is the standard library this very program was built
//! with, which no store needs to hold. Nothing here writes.
//!
//! Who sees what: any token that may read. A token limited to some environments reads code
//! and branches (as `/v1/list` shows them) but only its own environments' records: `at=env:..`
//! for another environment is refused, and the per-environment parts of answers (`refs`'
//! envs, `def`'s envs, routes and test results, route search) list only its environments.
//!
//! The service keeps one reader for these (an `Environments` of its own, with its own
//! codebase cache), behind a mutex of its own: never the one promotions hold.

use crate::service::{Body, ProjectService, TokenRecord, full, json_res};
use hyper::Response;
use hyper::header::HeaderValue;
use indexmap::IndexMap;
use indexmap::IndexSet;
use serde_json::{Map, Value, json};
use shadow_codebase::docs::README;
use shadow_codebase::{DocMap, NsMap, libs_of};
use shadow_core::error::ShadowError;
use shadow_core::{nested, short_hash};
use shadow_deploy::compare::json_size;
use shadow_deploy::env::Environments;
use shadow_deploy::env_allows;
use shadow_deploy::records::EnvRecord;
use shadow_lang::mark::{Mark, Piece, is_builtin, marked};
use shadow_lang::print::Names;
use shadow_tools::docview;
use shadow_tools::nav::{Navigator, Query, RouteHit, parse_query};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

mod guide;
mod tree;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

/// Environments looked at per request.
const MAX_ENVS: usize = 50;
/// Branches listed by `refs`.
const MAX_BRANCHES: usize = 500;
/// Rows of `names` and exports of `lib`.
const MAX_NAMES: usize = 20_000;
/// Routes per environment checked for `def`'s routes.
const MAX_ROUTES: usize = 500;
/// Tests listed by `def`.
const MAX_TESTS: usize = 200;
/// Callers and dependencies listed by `def`.
const MAX_REFS: usize = 2_000;
/// The most `def`'s marked code may take, in bytes of JSON.
const MAX_MARKED: usize = 400_000;
/// Names in marked code that `about` says something of, and the most lines of a type it shows.
const MAX_ABOUT: usize = 300;
const ABOUT_LINES: usize = 16;
/// Versions `history` returns at most (default 50).
const MAX_HISTORY: usize = 200;
/// Search hits.
const MAX_FIND: usize = 50;
/// Longest query parameter accepted.
const MAX_PARAM: usize = 300;
/// A library's versions, newest first, read back this far.
const MAX_VERSIONS: usize = 100;
/// A request that takes longer is dropped.
const DEADLINE: Duration = Duration::from_secs(30);
/// Past this many cached definitions and namespaces the reader starts over.
const READER_CAP: usize = 200_000;

/// Answer `GET /v1/code/<what>`. The caller has checked the token may read.
pub(crate) async fn handle(svc: &ProjectService, tok: &TokenRecord, p: &str, query: &HashMap<String, String>) -> R<Response<Body>> {
    let what = p.strip_prefix("/v1/code/").unwrap_or_default().to_string();
    if !matches!(
        what.as_str(),
        "refs"
            | "names"
            | "tree"
            | "def"
            | "doc"
            | "md"
            | "llms"
            | "app"
            | "openapi"
            | "history"
            | "lib"
            | "release"
            | "find"
            | "builtins"
            | "builtin"
            | "guide"
            | "explain"
    ) {
        return Ok(json_res(404, &json!({ "error": { "code": "missing", "message": format!("no such endpoint {p}") } })));
    }
    if let Some((k, _)) = query.iter().find(|(k, v)| k.len() > 40 || v.len() > MAX_PARAM) {
        return Err(err("usage", format!("query parameter {} is too long", k.chars().take(40).collect::<String>())));
    }
    // Read from this program alone, so they need no reader.
    match what.as_str() {
        "guide" => return Ok(body_res(&guide::guide(query).await?.to_string())),
        "explain" => return Ok(body_res(&guide::explain(query)?.to_string())),
        _ => {}
    }
    let keep = Keep::of(&what, query);
    let key = answer_key(&what, query);
    if keep == Keep::Always
        && let Some(body) = answers(svc).get(&key)
    {
        return Ok(kept_res(body));
    }
    let work = async {
        let mut slot = svc.code.lock().await;
        if slot.as_ref().is_some_and(|e| e.cb.cached() > READER_CAP) {
            *slot = None;
        }
        if slot.is_none() {
            *slot = Some(svc.code_reader()?);
        }
        let Some(envs) = slot.as_mut() else { return Err(err("internal", "no code reader")) };
        // A definition's page and search also show environments' routes and test results,
        // which change: those answers are kept only for a store with no environments (a registry).
        let keep = keep == Keep::Always || (keep == Keep::WithoutEnvs && envs.list().await?.is_empty());
        if keep && let Some(body) = answers(svc).get(&key) {
            return Ok((body, true));
        }
        let v = answer(envs, tok, &what, query).await?;
        let body: Arc<String> = Arc::new(v.to_string());
        if keep {
            answers(svc).put(key.clone(), body.clone());
        }
        Ok((body, keep))
    };
    match tokio::time::timeout(DEADLINE, work).await {
        Ok(v) => {
            let (body, kept) = v?;
            Ok(if kept { kept_res(body) } else { body_res(&body) })
        }
        Err(_) => {
            // Dropped part way: the next request starts with a fresh reader. (If this one only
            // waited for the lock, another request holds it and the reader is fine.)
            if let Ok(mut slot) = svc.code.try_lock() {
                *slot = None;
            }
            Err(err("unavailable", format!("reading code took longer than {} seconds", DEADLINE.as_secs())))
        }
    }
}

// ---------- answers kept for a release ----------

/// Kept answers, at most this many bytes in all (the least recently used go first).
const ANSWERS_BYTES: usize = 32 * 1024 * 1024;
/// An answer bigger than this is not kept.
const ANSWER_MAX: usize = 4 * 1024 * 1024;

/// Whether an answer may be kept: everything read at `release:<hash>` is fixed by that hash
/// (the release names its namespace, doc map and notes, and is checked against its key), so
/// the same question always gets the same answer and needs no token's view of environments.
#[derive(PartialEq, Clone, Copy)]
enum Keep {
    Never,
    Always,
    /// Also lists environments' routes or test results: kept only where there are none.
    WithoutEnvs,
}

impl Keep {
    fn of(what: &str, query: &HashMap<String, String>) -> Keep {
        if !query.get("at").is_some_and(|a| a.starts_with("release:")) {
            return Keep::Never;
        }
        match what {
            "names" | "tree" | "doc" | "md" | "llms" | "lib" | "release" => Keep::Always,
            "def" | "find" => Keep::WithoutEnvs,
            _ => Keep::Never,
        }
    }
}

/// The endpoint and its query, in a fixed order, written so no two questions share a key.
fn answer_key(what: &str, query: &HashMap<String, String>) -> String {
    let mut q: Vec<(&String, &String)> = query.iter().collect();
    q.sort();
    json!([what, q]).to_string()
}

/// Answers kept by key, oldest use first.
#[derive(Default)]
pub(crate) struct Answers {
    map: IndexMap<String, Arc<String>>,
    bytes: usize,
}

impl Answers {
    fn get(&mut self, key: &str) -> Option<Arc<String>> {
        let i = self.map.get_index_of(key)?;
        let last = self.map.len() - 1;
        self.map.move_index(i, last);
        self.map.get_index(last).map(|(_, v)| v.clone())
    }

    fn put(&mut self, key: String, body: Arc<String>) {
        if body.len() > ANSWER_MAX {
            return;
        }
        self.bytes += body.len() + key.len();
        if let Some(old) = self.map.insert(key.clone(), body) {
            self.bytes -= old.len() + key.len();
        }
        while self.bytes > ANSWERS_BYTES {
            let Some((k, v)) = self.map.shift_remove_index(0) else { break };
            self.bytes -= v.len() + k.len();
        }
    }
}

fn answers(svc: &ProjectService) -> std::sync::MutexGuard<'_, Answers> {
    svc.code_answers.lock().unwrap_or_else(|e| e.into_inner())
}

fn body_res(body: &str) -> Response<Body> {
    let mut r = Response::new(full(body.to_string()));
    r.headers_mut().insert("content-type", HeaderValue::from_static("application/json"));
    r.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
    r
}

/// A kept answer, saying so (`x-shadow-kept: 1`) for anyone timing it.
fn kept_res(body: Arc<String>) -> Response<Body> {
    let mut r = body_res(&body);
    r.headers_mut().insert("x-shadow-kept", HeaderValue::from_static("1"));
    r
}

async fn answer(envs: &mut Environments, tok: &TokenRecord, what: &str, q: &HashMap<String, String>) -> R<Value> {
    if what == "refs" {
        return refs(envs, tok).await;
    }
    if what == "builtins" {
        // The same for as long as this binary runs.
        static ALL: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        return Ok(ALL.get_or_init(|| builtins(&envs.cb)).clone());
    }
    if what == "builtin" {
        let mut v = builtin(q.get("name").map(String::as_str).filter(|s| !s.is_empty()).ok_or_else(|| err("usage", "builtin needs ?name="))?)?;
        // Its prose, links resolved (to other built-ins: they need no namespace).
        if let Some(md) = v["name"].as_str().and_then(docview::builtin_doc) {
            let shown = docview::show_text(&envs.cb, &NsMap::new(), v["name"].as_str().unwrap_or_default(), md);
            v["prose"] = shown.flat();
            v["summary"] = json!(shown.summary());
        }
        return Ok(v);
    }
    if what == "app" || what == "openapi" {
        // What an environment serves, as docs: read from its record, never from its data.
        let env = q.get("env").map(String::as_str).filter(|s| !s.is_empty()).ok_or_else(|| err("usage", format!("{what} needs ?env=")))?;
        if !env_name_ok(env) {
            return Err(err("usage", "env needs an environment name"));
        }
        if !may_see_env(tok, env) {
            return Err(err("guard", format!("token {} may not read environment {env}", tok.principal)));
        }
        let map = envs.cb.doc_map("main").await?;
        let _ = docview::use_toolchain_docs(&mut envs.cb).await;
        return Ok(if what == "app" {
            serde_json::to_value(shadow_tools::appdocs::app_docs(envs, env, &map).await?).unwrap_or_default()
        } else {
            shadow_tools::appdocs::openapi(envs, env, &map, q.get("title").map(String::as_str).unwrap_or("API")).await?
        });
    }
    let at = resolve_at(envs, tok, q.get("at").map(String::as_str).filter(|s| !s.is_empty()).unwrap_or("main")).await?;
    let ns = envs.cb.get_ns(&at.ns).await?;
    envs.cb.load_ns(&ns).await?;
    let need = |k: &str| q.get(k).map(String::as_str).filter(|s| !s.is_empty()).ok_or_else(|| err("usage", format!("{what} needs ?{k}=")));
    // Docs are a branch's: a namespace by hash or an environment's reads main's; a release's
    // are the ones it was published with.
    let map = match &at.release {
        Some(r) => {
            // std's own are this program's.
            if r.record.is_toolchain() {
                docview::use_toolchain_docs(&mut envs.cb).await?;
            }
            let mut m = envs.cb.lib_doc_map(&r.hash).await?.map(Arc::unwrap_or_clone).unwrap_or_default();
            m.lib = Some(r.record.name().to_string());
            m
        }
        None => envs.cb.doc_map(at.branch.as_deref().unwrap_or("main")).await?,
    };
    // A library's docs write its names under its alias (`ui.page`): a link to one finds `page`.
    let own = |n: &str| -> String {
        if ns.contains_key(n) {
            return n.to_string();
        }
        match (map.lib.as_deref().map(shadow_codebase::lib_alias), n.split_once('.')) {
            (Some(a), Some((head, rest))) if head == a && ns.contains_key(rest) => rest.to_string(),
            _ => n.to_string(),
        }
    };
    let need_name = || need("name").map(&own);
    let mut v = match what {
        "names" => {
            let mut v = names(envs, &ns, &map, truthy(q.get("all"))).await?;
            if let Some(r) = &at.release
                && let Some(rows) = v["names"].as_array_mut()
            {
                rows.retain(|row| row["name"].as_str().is_some_and(|n| r.exports.iter().any(|e| e == n)));
                v["total"] = json!(rows.len());
            }
            if let Some(r) = &at.release {
                v["lib"] = json!(r.record.name());
                if let Some(n) = r.record.notes()
                    && let Ok(o) = envs.cb.get_doc(n).await
                {
                    let shown_ns = envs.cb.docs_ns_of(&ns, &map);
                    v["notes"] = docview::show_part(&envs.cb, &shown_ns, "notes", &o.part).flat();
                }
            }
            v
        }
        "tree" => tree::tree(envs, &ns, &map, q, at.release.as_ref().map(|r| r.exports.as_slice())).await?,
        "def" => {
            let mut v = def(envs, tok, &ns, &need_name()?).await?;
            if truthy(q.get("marked"))
                && let Some(code) = mark_code(&ns, &v)
                && let Some(n) = v["name"].as_str().map(str::to_string)
            {
                v["about"] = json!(about(envs, &ns, &map, &n, &code).await);
                v["code"] = json!(code);
                v.as_object_mut().map(|m| m.remove("source"));
            }
            if let Some(n) = v["name"].as_str().map(str::to_string) {
                if let Ok(d) = docview::doc_view(envs, &ns, &map, &n).await {
                    add_docs(&mut v, &d);
                }
                add_history_facts(envs, &ns, &n, &mut v).await;
            }
            v
        }
        "md" => {
            // A page as Markdown, linking to the pages beside it (`<name>.md`, `builtin/<name>`).
            let d = docview::doc_view(envs, &ns, &map, &need_name()?).await?;
            let up = if d.kind == "guide" { "../" } else { "" };
            let url = |l: &docview::ShownLink| md_link(up, l);
            json!({ "name": d.name, "kind": d.kind, "md": d.page_markdown(&url) })
        }
        "llms" => {
            let base = q.get("base").map(String::as_str).unwrap_or("");
            let title = q.get("title").map(String::as_str).unwrap_or("Docs");
            let all = shadow_tools::docsite::entries(envs, &ns, &map).await?;
            // A release lists only what it exports.
            let all: Vec<_> = match &at.release {
                Some(r) => {
                    all.into_iter().filter(|(e, _)| matches!(e.kind.as_str(), "readme" | "guide" | "namespace") || r.exports.contains(&e.name)).collect()
                }
                None => all,
            };
            let entries: Vec<_> = all.iter().map(|(e, _)| e.clone()).take(MAX_NAMES).collect();
            // The README's first paragraph says what it is, unless the caller says otherwise.
            let about = match q.get("about").filter(|a| !a.is_empty()) {
                Some(a) => a.clone(),
                None => all_readme_summary(&all),
            };
            let text = shadow_tools::docsite::llms_txt(title, &about, &entries, &|k, n| match k {
                "guide" => format!("{base}/guide/{n}.md"),
                "readme" => format!("{base}/README.md"),
                _ => format!("{base}/{n}.md"),
            });
            json!({ "text": text })
        }
        "doc" => {
            let d = docview::doc_view(envs, &ns, &map, &need_name()?).await?;
            let mut v = json!({ "name": d.name, "kind": d.kind, "hash": d.hash, "sig": d.sig });
            add_docs(&mut v, &d);
            v
        }
        "history" => history(envs, &at, &ns, &need_name()?, q.get("limit")).await?,
        "lib" => lib(envs, &ns, &map, need("alias")?, q.get("release").map(String::as_str).filter(|s| !s.is_empty())).await?,
        "release" => match &at.release {
            Some(r) => release(envs, &ns, r).await?,
            None => return Err(err("usage", "release needs ?at=release:<hash>")),
        },
        "find" => find(envs, tok, &at, &ns, &map, need("q")?).await?,
        _ => return Err(err("missing", format!("no such endpoint /v1/code/{what}"))),
    };
    if let Value::Object(m) = &mut v {
        m.insert("at".into(), json!(at.at));
        m.insert("ns".into(), json!(at.ns));
    }
    Ok(v)
}

fn truthy(v: Option<&String>) -> bool {
    v.is_some_and(|s| !matches!(s.as_str(), "" | "0" | "false" | "no"))
}

// ---------- where to read ----------

struct At {
    /// As asked: `main`, `env:live`, `sh2_..`, `release:sh2_..`.
    at: String,
    /// The namespace hash it names.
    ns: String,
    branch: Option<String>,
    /// For a library release (a registry's page): its doc map, name and exports.
    release: Option<AtRelease>,
}

struct AtRelease {
    hash: String,
    record: shadow_libs::Release,
    exports: Vec<String>,
}

impl At {
    fn release(at: &str, hash: &str, record: shadow_libs::Release) -> At {
        let ns = record.ns().to_string();
        let exports = record.exports().into_keys().collect();
        At { at: at.into(), ns, branch: None, release: Some(AtRelease { hash: hash.into(), record, exports }) }
    }
}

fn env_name_ok(e: &str) -> bool {
    !e.is_empty() && e.len() <= 64 && e.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn branch_name_ok(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= 200
        && b.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-/@".contains(&c))
        && b.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

fn may_see_env(tok: &TokenRecord, env: &str) -> bool {
    env_allows(tok.envs.as_deref(), &format!("refs/env/{env}"))
}

async fn resolve_at(envs: &mut Environments, tok: &TokenRecord, at: &str) -> R<At> {
    if let Some(env) = at.strip_prefix("env:") {
        if !env_name_ok(env) {
            return Err(err("usage", "at=env:<environment> needs an environment name"));
        }
        if !may_see_env(tok, env) {
            return Err(err("guard", format!("token {} may not read environment {env}", tok.principal)));
        }
        let Some((rec, _)) = envs.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let Some(ns) = rec.ns else { return Err(err("missing", format!("{env} serves nothing yet"))) };
        return Ok(At { at: at.into(), ns, branch: None, release: None });
    }
    // A library release, as a registry holds it: the namespace it was published from, its
    // signed doc map, and only its exports listed.
    if let Some(h) = at.strip_prefix("release:") {
        if h == "std" {
            let std = shadow_libs::use_toolchain_std(&mut envs.cb).await?;
            return Ok(At::release(at, &std.hash, std.release.clone()));
        }
        if !shadow_core::hash::is_hash(h) {
            return Err(err("usage", "at=release:<hash> needs a full release hash"));
        }
        let v = shadow_libs::load_release(envs.cb.store.as_ref(), h).await.map_err(|_| err("missing", format!("no release {}", short_hash(h))))?;
        let r = shadow_libs::Release(v["release"].clone());
        if !shadow_core::hash::hashes_to(h, &r.0) {
            return Err(err("integrity", format!("release {} does not hash to its key", short_hash(h))));
        }
        return Ok(At::release(at, h, r));
    }
    if shadow_core::hash::has_hash_prefix(at) {
        if !shadow_core::hash::is_hash(at) {
            return Err(err("usage", "at=sh2_<hash> needs a full namespace hash"));
        }
        return Ok(At { at: at.into(), ns: at.into(), branch: None, release: None });
    }
    if !branch_name_ok(at) {
        return Err(err("usage", "at is a branch, env:<environment> or a namespace hash"));
    }
    let Some((ptr, _)) = envs.cb.get_branch(at).await? else { return Err(err("missing", format!("no branch named '{at}'"))) };
    Ok(At { at: at.into(), ns: ptr.ns, branch: Some(at.into()), release: None })
}

/// The environments this token may see, with their records (or why one could not be read).
async fn env_records(envs: &mut Environments, tok: &TokenRecord) -> R<Vec<(String, Result<EnvRecord, String>)>> {
    let mut names: Vec<String> = envs.list().await?.into_iter().filter(|e| env_name_ok(e) && may_see_env(tok, e)).collect();
    names.sort();
    names.truncate(MAX_ENVS);
    let mut out = vec![];
    for e in names {
        match envs.get(&e).await {
            Ok(Some((rec, _))) => out.push((e, Ok(rec))),
            Ok(None) => {}
            Err(x) => out.push((e, Err(x.message()))),
        }
    }
    Ok(out)
}

// ---------- refs ----------

async fn refs(envs: &mut Environments, tok: &TokenRecord) -> R<Value> {
    let mut branches = vec![];
    let mut names = envs.cb.branches().await?;
    names.sort();
    names.truncate(MAX_BRANCHES);
    for b in names {
        if let Some((ptr, _)) = envs.cb.get_branch(&b).await? {
            branches.push(json!({ "name": b, "ns": ptr.ns, "head": ptr.head, "seq": ptr.seq }));
        }
    }
    let rows: Vec<Value> = env_records(envs, tok)
        .await?
        .into_iter()
        .map(|(env, r)| match r {
            Ok(rec) => json!({ "env": env, "seq": rec.seq, "ns": rec.ns }),
            Err(e) => json!({ "env": env, "seq": null, "ns": null, "error": e }),
        })
        .collect();
    Ok(json!({ "branches": branches, "envs": rows }))
}

// ---------- names ----------

async fn names(envs: &mut Environments, ns: &NsMap, map: &DocMap, all: bool) -> R<Value> {
    if all {
        let _ = docview::use_toolchain_docs(&mut envs.cb).await;
    }
    let rows = envs.cb.ls(ns).await?;
    let aliases: Vec<String> = rows.iter().filter(|r| r.kind == "lib").map(|r| format!("{}.", r.name)).collect();
    let mut rows: Vec<_> = if all { rows } else { rows.into_iter().filter(|r| !aliases.iter().any(|al| r.name.starts_with(al.as_str()))).collect() };
    let total = rows.len();
    rows.truncate(MAX_NAMES);
    let mut docs = envs.cb.docs_of(ns, map, rows.iter().map(|r| r.name.clone()).collect()).await;
    docs.extend(map.front().cloned());
    envs.cb.preload_docs(docs).await;
    let mut out = vec![];
    for r in rows {
        let mut v = serde_json::to_value(&r).unwrap_or_default();
        add_brief(envs, ns, map, &r.name, &mut v).await;
        out.push(v);
    }
    let guides = guides_of(envs, ns, map).await;
    let mut v = json!({ "names": out, "total": total, "truncated": total > MAX_NAMES, "guides": guides });
    add_readme(envs, ns, map, None, &mut v).await;
    Ok(v)
}

/// A map's guides in reading order: name, title and first sentence.
async fn guides_of(envs: &mut Environments, ns: &NsMap, map: &DocMap) -> Vec<Value> {
    let shown = envs.cb.docs_ns_of(ns, map);
    docview::guides_in(&mut envs.cb, &shown, map, "").await.into_iter().map(|g| json!({ "name": g.name, "title": g.title, "summary": g.summary })).collect()
}

/// A README as a page shows it (`readme`, flat blocks with example values) and its first
/// paragraph (`summary`). For a pinned library, `alias` makes its guide links the library's.
async fn add_readme(envs: &mut Environments, ns: &NsMap, map: &DocMap, alias: Option<&str>, v: &mut Value) {
    let Some(h) = map.readme.clone() else { return };
    let Ok(o) = envs.cb.get_doc(&h).await else { return };
    let values = envs.doc_results(&docview::shown_hashes(&o)).await;
    let shown_ns = envs.cb.docs_ns_of(ns, map);
    let mut shown = docview::show_part_with(&envs.cb, &shown_ns, alias.unwrap_or(README), &o.part, &values);
    if let Some(a) = alias {
        shown = shown.under_alias(a);
    }
    v["readme"] = shown.flat();
    v["summary"] = json!(docview::readme_summary(&shown));
    if let Some(t) = shown.title() {
        v["title"] = json!(t);
    }
}

/// The README's summary among a site's pages, or nothing.
fn all_readme_summary(all: &[(shadow_tools::docsite::Entry, docview::DocView)]) -> String {
    all.iter().find(|(e, _)| e.kind == "readme").and_then(|(_, v)| v.readme.as_ref()).map(docview::readme_summary).unwrap_or_default()
}

/// A Markdown copy's link to another page: its own copy, or a built-in's page.
fn md_link(up: &str, l: &docview::ShownLink) -> Option<String> {
    match l.kind.as_str() {
        // A built-in type has no hash.
        "type" if l.hash.is_none() => Some(format!("{up}builtin/{}", l.name)),
        "def" | "type" => Some(format!("{up}{}.md", l.name)),
        "member" => l.name.rsplit_once('.').map(|(o, _)| format!("{up}{o}.md")),
        "builtin" => Some(format!("{up}builtin/{}", l.name)),
        _ => None,
    }
}

/// A name's doc, briefly: its first sentence, and whether it says it is deprecated.
async fn brief(envs: &mut Environments, ns: &NsMap, map: &DocMap, name: &str) -> Option<(String, bool)> {
    let f = envs.cb.find_doc(ns, map, name).await.ok()??;
    let shown = docview::show_part(&envs.cb, ns, name, &f.obj.part);
    Some((shown.summary(), shown.deprecated()))
}

/// The first sentence of a name's doc, when it has one.
async fn summary_of(envs: &mut Environments, ns: &NsMap, map: &DocMap, name: &str) -> Option<String> {
    brief(envs, ns, map, name).await.map(|b| b.0).filter(|s| !s.is_empty())
}

/// `summary` and `deprecated` on a row, when its doc has them.
async fn add_brief(envs: &mut Environments, ns: &NsMap, map: &DocMap, name: &str, v: &mut Value) -> bool {
    let Some((s, dep)) = brief(envs, ns, map, name).await else { return false };
    if !s.is_empty() {
        v["summary"] = json!(s);
    }
    if dep {
        v["deprecated"] = json!(true);
    }
    !s.is_empty()
}

/// For a pinned library's name: the first version that had it, and the versions that changed
/// it, from the releases in the store.
async fn add_history_facts(envs: &mut Environments, ns: &NsMap, name: &str, v: &mut Value) {
    let Some((alias, export)) = name.split_once('.') else { return };
    let pins = libs_of(ns, &envs.cb);
    let Some(pin) = pins.get(alias) else { return };
    let chain = shadow_libs::release_chain(envs.cb.store.as_ref(), &pin.release, MAX_VERSIONS).await;
    if let Some(s) = chain.since(export) {
        v["since"] = json!(s);
    }
    let changed = chain.changed_in(export);
    if !changed.is_empty() {
        v["changedIn"] = json!(changed);
    }
}

/// A doc view's parts, as flat blocks the Hub's pages decode: the doc, its first sentence,
/// whether it was written for another version, its members' docs, its page (`doc Name`) and
/// the names under it with their first sentences.
fn add_docs(v: &mut Value, d: &docview::DocView) {
    if let Some(doc) = &d.doc {
        v["doc"] = doc.flat();
        v["summary"] = json!(doc.summary());
    }
    v["stale"] = json!(d.stale);
    if d.deprecated() {
        v["deprecated"] = json!(true);
    }
    v["members"] = json!(d.members.iter().map(|(m, p)| json!({ "name": m, "doc": p.flat() })).collect::<Vec<_>>());
    if let Some(p) = &d.page {
        v["page"] = p.flat();
    }
    if !d.items.is_empty() {
        v["items"] = json!(d.items);
    }
}

// ---------- def ----------

async fn def(envs: &mut Environments, tok: &TokenRecord, ns: &NsMap, asked: &str) -> R<Value> {
    let (name, hash) = envs.cb.lookup(ns, asked).await?;
    envs.cb.preload([&hash]).await?;
    // Exactly what `shadow view <name>` prints.
    let source = envs.cb.view(ns, asked).await?;
    let row = envs.cb.listed(ns, &name, &hash);
    let effects = envs.effects_of(&hash);
    let effect_refs = effect_refs(envs, ns, &hash);
    // By its name, where it has one: another name may hold the same code.
    let of = if ns.contains_key(&name) { &name } else { &hash };
    let mut deps = envs.cb.deps(ns, of).await?;
    deps.truncate(MAX_REFS);
    let mut callers = envs.cb.callers(ns, of).await?;
    callers.truncate(MAX_REFS);
    let tests: Vec<(String, String)> = callers
        .iter()
        .filter_map(|c| ns.get(c).map(|h| (c.clone(), h.clone())))
        .filter(|(_, h)| envs.cb.try_def(h).is_some_and(|d| matches!(*d, shadow_core::ast::Def::Test(_))))
        .take(MAX_TESTS)
        .collect();

    let mut env_rows = vec![];
    let mut routes = vec![];
    let mut results: HashMap<String, Vec<Value>> = HashMap::new();
    let mut closures: HashMap<String, Option<IndexSet<String>>> = HashMap::new();
    for (env, rec) in env_records(envs, tok).await? {
        let rec = match rec {
            Ok(r) => r,
            Err(e) => {
                env_rows.push(json!({ "env": env, "hash": null, "same": false, "error": e }));
                continue;
            }
        };
        let env_ns = match &rec.ns {
            Some(h) => envs.cb.get_ns(h).await.unwrap_or_default(),
            None => NsMap::new(),
        };
        let there = env_ns.get(&name).cloned();
        env_rows.push(json!({ "env": env, "hash": there, "same": there.as_deref() == Some(hash.as_str()) }));

        // Routes whose handler reaches this definition, or the version of it this environment serves.
        for (route, h) in rec.entries.iter().take(MAX_ROUTES) {
            if !closures.contains_key(h) {
                let c = envs.cb.closure(std::slice::from_ref(h)).await.ok();
                closures.insert(h.clone(), c);
            }
            let Some(Some(c)) = closures.get(h) else { continue };
            let reached = if c.contains(&hash) { Some(hash.clone()) } else { there.clone().filter(|t| c.contains(t)) };
            let Some(reached) = reached else { continue };
            let handler = match rec.config.routes.get(route) {
                Some(n) => n.clone(),
                None => envs.cb.names(&env_ns).term(h).unwrap_or_else(|| short_hash(h)),
            };
            routes.push(json!({ "env": env, "route": route, "handler": handler, "hash": reached }));
        }

        // Test results from the evidence of the environment's last change.
        if tests.is_empty() {
            continue;
        }
        let Some(ev) = &rec.evidence else { continue };
        let Ok(Some(o)) = envs.cb.store.get(&format!("evidence/{ev}")).await else { continue };
        let Ok(v) = nested::from_str::<Value>(&o.body) else { continue };
        for t in v["tests"].as_array().into_iter().flatten() {
            let Some(n) = t["name"].as_str() else { continue };
            if let Some((_, th)) = tests.iter().find(|(tn, _)| tn == n) {
                let ran = t["hash"].as_str().unwrap_or_default();
                results.entry(n.to_string()).or_default().push(json!({
                    "env": env, "pass": t["pass"].as_bool().unwrap_or(false), "cached": t["cached"].as_bool().unwrap_or(false), "hash": ran, "same": ran == th,
                }));
            }
        }
    }
    let tests: Vec<Value> = tests.into_iter().map(|(n, h)| json!({ "name": n, "hash": h, "results": results.remove(&n).unwrap_or_default() })).collect();
    Ok(json!({
        "name": name, "hash": hash, "kind": row.kind, "sig": row.sig, "source": source, "effects": effects, "effectRefs": effect_refs,
        "deps": deps, "callers": callers, "tests": tests, "routes": routes, "envs": env_rows,
    }))
}

/// A definition's source as marked lines, unless it is too long.
fn mark_code(ns: &NsMap, v: &Value) -> Option<Vec<Vec<Piece>>> {
    let known = |x: &str| if ns.contains_key(x) { Some(Mark::Name) } else { is_builtin(x).then_some(Mark::Builtin) };
    Some(marked(v["source"].as_str()?, &known)).filter(|lines| json_size(lines) <= MAX_MARKED)
}

/// What the names in a definition's code are, but for its own: a function's head, the source of a
/// type or a table, and the start of its doc.
async fn about(envs: &mut Environments, ns: &NsMap, map: &DocMap, own: &str, code: &[Vec<Piece>]) -> Vec<Value> {
    let named = code.iter().flatten().filter(|p| matches!(p.c, Some(Mark::Name | Mark::Builtin)) && p.t != own);
    let names: Vec<&str> = named.map(|p| p.t.as_str()).collect::<IndexSet<_>>().into_iter().take(MAX_ABOUT).collect();
    let docs = envs.cb.docs_of(ns, map, names.iter().filter(|n| ns.contains_key(**n)).map(|n| n.to_string()).collect()).await;
    envs.cb.preload_docs(docs).await;
    let naming = envs.cb.naming(ns);
    let heads: Vec<Option<String>> = names
        .iter()
        .map(|n| match ns.get(*n) {
            Some(h) => envs.cb.head(&naming, n, h).or_else(|| envs.cb.print(&naming, n, h, &[]).map(|s| first_lines(&s))),
            None => shadow_lang::core::builtin(n).map(|b| format!("{n}{}", builtin_sig(&b.sig))),
        })
        .collect();
    let mut out = vec![];
    for (n, head) in names.into_iter().zip(heads) {
        let doc = match ns.contains_key(n) {
            true => summary_of(envs, ns, map, n).await,
            false => docview::builtin_doc(n).map(|md| docview::show_text(&envs.cb, ns, n, md).summary()),
        };
        let says = [head, doc].into_iter().flatten().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
        if !says.is_empty() {
            out.push(json!({ "name": n, "says": says }));
        }
    }
    out
}

fn first_lines(source: &str) -> String {
    let mut lines = source.lines();
    let mut out: Vec<&str> = lines.by_ref().take(ABOUT_LINES).collect();
    if lines.next().is_some() {
        out.push("…");
    }
    out.join("\n")
}

/// A definition's effects, each with the page it links to: a built-in effect's (`builtin`), or
/// the project's own effect declaration (`name`). `Db<issues>` and `Http<stripe>` also name
/// their target, which links to the table's or origin's own page when the namespace has it.
/// An effect parameter (`e`) links nowhere.
fn effect_refs(envs: &Environments, ns: &NsMap, hash: &str) -> Vec<Value> {
    use shadow_lang::core::{eff_base, eff_index, effect_info, is_eff_param, is_local_eff, parse_local_eff, table_eff};
    let Some(d) = envs.cb.try_def(hash) else { return vec![] };
    let atoms = match &*d {
        shadow_core::ast::Def::Fn(t) | shadow_core::ast::Def::Test(t) => match &t.sig {
            shadow_core::ast::Type::Fn { eff, .. } => eff.clone(),
            _ => vec![],
        },
        _ => vec![],
    };
    let names = envs.cb.names(ns);
    let tps: Vec<String> = match &*d {
        shadow_core::ast::Def::Fn(t) | shadow_core::ast::Def::Test(t) => {
            t.tparams.iter().flatten().enumerate().map(|(i, x)| if x.n.is_empty() { format!("t{i}") } else { x.n.clone() }).collect()
        }
        _ => vec![],
    };
    let mut out: Vec<Value> = vec![];
    for a in &atoms {
        let text = shadow_lang::print::print_effect(a, &tps, Some(&names));
        let v = if is_eff_param(a) {
            json!({ "text": text, "effect": text, "builtin": false, "page": null })
        } else if is_local_eff(a) {
            let (h, _) = parse_local_eff(a);
            let page = if shadow_lang::core::is_builtin_typedef(&h) { None } else { names.type_(&h) };
            json!({ "text": text, "effect": text, "builtin": false, "page": page })
        } else {
            let base = eff_base(a);
            // An origin is named by its hash, a table by the name it was made with: show what each is called.
            let target = eff_index(a).map(|t| match table_eff(a).and_then(|made| names.table(made)) {
                Some(n) => n,
                None if shadow_core::hash::is_hash_like(t) => names.type_(t).unwrap_or_else(|| short_hash(t)),
                None => t.to_string(),
            });
            let target_page = target.as_ref().filter(|t| ns.contains_key(t.as_str())).cloned();
            json!({ "text": text, "effect": base, "builtin": effect_info(base).is_some(), "page": if effect_info(base).is_some() { Some(base) } else { None },
                    "target": target, "targetPage": target_page })
        };
        if !out.iter().any(|o| o["text"] == v["text"]) {
            out.push(v);
        }
    }
    out.sort_by(|a, b| shadow_core::hash::utf16_cmp(a["text"].as_str().unwrap_or_default(), b["text"].as_str().unwrap_or_default()));
    out
}

// ---------- built-ins ----------

/// A built-in function's type as a signature: `(Int, Int): Int / {Db}`.
fn builtin_sig(t: &shadow_core::ast::Type) -> String {
    use shadow_lang::print::{NoNames, effs, print_type};
    match t {
        shadow_core::ast::Type::Fn { params, ret, eff } => {
            let ps: Vec<String> = params.iter().map(|p| print_type(p, &NoNames, None, &[])).collect();
            format!("({}): {}{}", ps.join(", "), print_type(ret, &NoNames, None, &[]), effs(ret, eff, &[], Some(&NoNames)))
        }
        other => print_type(other, &NoNames, None, &[]),
    }
}

/// The effects a built-in function performs, by name (`Db` for `Db<t>`).
fn builtin_effects(t: &shadow_core::ast::Type) -> Vec<String> {
    let shadow_core::ast::Type::Fn { eff, .. } = t else { return vec![] };
    let mut v: Vec<String> = eff.iter().filter(|e| !shadow_lang::core::is_eff_param(e)).map(|e| shadow_lang::core::eff_base(e).to_string()).collect();
    v.dedup();
    v
}

/// Names that are operators (`+`, `==`) rather than functions.
fn is_operator(n: &str) -> bool {
    !n.starts_with(|c: char| c.is_ascii_alphabetic())
}

/// Everything the runtime provides: its effects, its functions (each with how its doc starts) and
/// its types.
fn builtins(cb: &shadow_codebase::Codebase) -> Value {
    let t = shadow_lang::core::tables();
    let summary = |n: &str| docview::builtin_doc(n).map(|md| docview::show_text(cb, &NsMap::new(), n, md).summary()).filter(|s| !s.is_empty());
    let effects: Vec<Value> = t.effects.iter().map(|(n, e)| json!({ "name": n, "doc": e.doc, "reversible": e.reversible })).collect();
    let functions: Vec<Value> = t
        .builtins
        .iter()
        .map(|(n, b)| {
            let mut f = json!({ "name": n, "sig": builtin_sig(&b.sig), "effects": builtin_effects(&b.sig), "operator": is_operator(n) });
            if let Some(s) = summary(n) {
                f["summary"] = json!(s);
            }
            f
        })
        .collect();
    let mut types: Vec<String> = t.builtin_types.clone();
    for (n, d) in &t.typedefs {
        if !types.contains(n) && !d.effect {
            types.push(n.clone());
        }
    }
    json!({ "effects": effects, "functions": functions, "types": types })
}

/// One thing the runtime provides, by name: an effect, a function or a type.
fn builtin(name: &str) -> R<Value> {
    let t = shadow_lang::core::tables();
    if let Some((n, e)) = t.effects.iter().find(|(n, _)| n == name) {
        // Its operations: the built-in functions that perform it.
        let ops: Vec<Value> = t
            .builtins
            .iter()
            .filter(|(_, b)| builtin_effects(&b.sig).iter().any(|x| x == n))
            .map(|(on, b)| json!({ "name": on, "sig": builtin_sig(&b.sig) }))
            .collect();
        return Ok(json!({ "name": n, "kind": "effect", "doc": e.doc, "reversible": e.reversible, "ops": ops }));
    }
    if let Some((n, b)) = t.builtins.iter().find(|(n, _)| n == name) {
        return Ok(
            json!({ "name": n, "kind": if is_operator(n) { "operator" } else { "fn" }, "sig": builtin_sig(&b.sig), "effects": builtin_effects(&b.sig) }),
        );
    }
    if let Some((n, d)) = t.typedefs.iter().find(|(n, _)| n == name) {
        let source = shadow_lang::print::print_def(n, &shadow_core::ast::Def::Type(d.clone()), "", &shadow_lang::print::NoNames);
        let kind = if d.trait_ { "trait" } else { "type" };
        let members = functions_under(t, n);
        return Ok(json!({ "name": n, "kind": kind, "source": source, "ops": members }));
    }
    if t.builtin_types.iter().any(|n| n == name) {
        return Ok(json!({ "name": name, "kind": "type", "ops": functions_under(t, name) }));
    }
    let mut detail = Map::new();
    detail.insert("name".into(), json!(name));
    Err(Box::new(ShadowError::new("missing", format!("the runtime has no built-in named '{name}'"), None, detail, Default::default())))
}

/// The built-in functions named under a type (`List.map` for `List`).
fn functions_under(t: &shadow_lang::core::Builtins, ty: &str) -> Vec<Value> {
    let prefix = format!("{ty}.");
    t.builtins.iter().filter(|(n, _)| n.starts_with(&prefix)).map(|(n, b)| json!({ "name": n, "sig": builtin_sig(&b.sig) })).collect()
}

// ---------- history ----------

async fn history(envs: &mut Environments, at: &At, ns: &NsMap, asked: &str, limit: Option<&String>) -> R<Value> {
    let Some(branch) = &at.branch else { return Err(err("usage", "history follows a branch: pass at=<branch> (default main)")) };
    let limit = match limit {
        None => 50,
        Some(l) => l.parse::<usize>().map_err(|_| err("usage", "limit is a number"))?.clamp(1, MAX_HISTORY),
    };
    // A name, or a hash in this namespace (a deleted name has a history too).
    let name = if ns.contains_key(asked) || !(asked.starts_with('#') || shadow_core::hash::has_hash_prefix(asked)) {
        asked.to_string()
    } else {
        envs.cb.lookup(ns, asked).await?.0
    };
    let h = envs.cb.name_history(branch, &name, limit).await?;
    if h.versions.is_empty() && !ns.contains_key(&name) {
        let mut detail = Map::new();
        detail.insert("name".into(), json!(name));
        return Err(Box::new(ShadowError::new("missing", format!("no definition named '{name}' on {branch}"), None, detail, Default::default())));
    }
    serde_json::to_value(&h).map_err(|e| err("internal", e.to_string()))
}

// ---------- lib ----------

/// A library's versions, newest first, each with when it came, what its publisher wrote about it and
/// what it changed of the one before it. `alias`: what the names in the notes are written under.
async fn versions(envs: &mut Environments, ns: &NsMap, chain: &shadow_libs::Chain, alias: Option<&str>) -> Vec<Value> {
    let mut records = vec![];
    for (_, h, _) in &chain.releases {
        records.push(shadow_libs::load_release(envs.cb.store.as_ref(), h).await.ok().map(|v| shadow_libs::Release(v["release"].clone())));
    }
    // What the rows below show and compare, read together.
    envs.cb.preload_docs(records.iter().flatten().filter_map(|r| r.notes()).map(str::to_string).collect()).await;
    let edited = chain.releases.windows(2).flat_map(|w| {
        let before = &w[1].2;
        w[0].2.iter().filter_map(|(n, x)| Some([x.as_str()?, before.get(n)?.as_str()?])).filter(|[x, y]| x != y).flatten().map(str::to_string)
    });
    let edited: Vec<String> = edited.collect();
    let _ = envs.cb.load_defs(edited).await;
    let mut out = vec![];
    for (i, ((v, h, names), record)) in chain.releases.iter().zip(&records).enumerate() {
        let mut row = json!({ "version": v, "release": h });
        if let Some(t) = record.as_ref().and_then(|r| r.0["time"].as_str()) {
            row["time"] = json!(t);
        }
        if let Some(r) = record
            && let Some(n) = r.notes()
            && let Ok(o) = envs.cb.get_doc(n).await
        {
            let shown_ns = envs.cb.docs_ns_of(ns, &DocMap { lib: Some(r.name().to_string()), ..Default::default() });
            let shown = docview::show_part(&envs.cb, &shown_ns, alias.unwrap_or("notes"), &o.part);
            row["notes"] = match alias {
                Some(a) => shown.under_alias(a),
                None => shown,
            }
            .flat();
        }
        // What changed since the release before it, and the version step that needs.
        if let Some((_, _, before)) = chain.releases.get(i + 1) {
            let added: Vec<&String> = names.keys().filter(|n| !before.contains_key(*n)).collect();
            let removed: Vec<&String> = before.keys().filter(|n| !names.contains_key(*n)).collect();
            let (mut retyped, mut changed) = (vec![], vec![]);
            for (n, x) in names {
                let (Some(x), Some(y)) = (x.as_str(), before.get(n).and_then(Value::as_str)) else { continue };
                if x == y {
                    continue;
                }
                let (a, b) = (envs.cb.get_def(x).await.ok(), envs.cb.get_def(y).await.ok());
                match (a, b) {
                    (Some(a), Some(b)) if !shadow_libs::manage::same_api(&a, &b) => retyped.push(n),
                    _ => changed.push(n),
                }
            }
            let bump = if !removed.is_empty() || !retyped.is_empty() {
                "major"
            } else if !added.is_empty() {
                "minor"
            } else {
                "patch"
            };
            row["added"] = json!(added);
            row["removed"] = json!(removed);
            row["retyped"] = json!(retyped);
            row["changed"] = json!(changed);
            row["bump"] = json!(bump);
        }
        out.push(row);
    }
    out
}

/// One release of a library, as the registry that holds it shows it.
async fn release(envs: &mut Environments, ns: &NsMap, r: &AtRelease) -> R<Value> {
    let chain = shadow_libs::release_chain(envs.cb.store.as_ref(), &r.hash, MAX_VERSIONS).await;
    let performs = shadow_libs::performs(&mut envs.cb, &r.record).await?;
    let versions = versions(envs, ns, &chain, None).await;
    let uses: Vec<Value> = r
        .record
        .deps()
        .into_iter()
        .map(|(alias, (name, version, release))| json!({ "alias": alias, "name": name, "version": version, "release": release }))
        .collect();
    Ok(json!({
        "name": r.record.name(), "version": r.record.version(), "release": r.hash, "publisher": r.record.publisher(), "time": r.record.0["time"],
        "summary": r.record.summary(), "total": r.exports.len(), "performs": performs, "uses": uses, "versions": versions,
    }))
}

async fn lib(envs: &mut Environments, ns: &NsMap, map: &DocMap, alias: &str, at_release: Option<&str>) -> R<Value> {
    let pins = libs_of(ns, &envs.cb);
    let Some(pin) = pins.get(alias) else {
        let known: Vec<&String> = pins.keys().collect();
        let mut detail = Map::new();
        detail.insert("pinned".into(), json!(known));
        return Err(Box::new(ShadowError::new("missing", format!("no library pinned as '{alias}'"), None, detail, Default::default())));
    };
    let hash = ns.get(alias).cloned().unwrap_or_default();
    let record = shadow_libs::load_release(envs.cb.store.as_ref(), &pin.release).await.ok();
    let prefix = format!("{alias}.");
    let rows: Vec<_> = envs.cb.ls(ns).await?.into_iter().filter(|r| r.name.starts_with(&prefix)).collect();
    let total = rows.len();
    let _ = docview::use_toolchain_docs(&mut envs.cb).await;
    let chain = shadow_libs::release_chain(envs.cb.store.as_ref(), &pin.release, MAX_VERSIONS).await;
    let versions = versions(envs, ns, &chain, Some(alias)).await;
    // An earlier version, read from its release record: its exports, and its docs when the
    // store has them.
    if let Some(want) = at_release.filter(|r| *r != pin.release) {
        let Some((version, h, names)) = chain.releases.iter().find(|r| r.1 == want) else {
            return Err(err("missing", format!("no earlier release {} of {alias} in this store", short_hash(want))));
        };
        let old = envs.cb.lib_doc_map(h).await.ok().flatten();
        if let Some(m) = &old {
            let docs = names.keys().take(MAX_NAMES).filter_map(|n| m.names.get(n)).map(|e| &e.doc);
            envs.cb.preload_docs(docs.chain(m.front()).cloned().collect()).await;
        }
        let mut exports = vec![];
        for (export, hash) in names.iter().take(MAX_NAMES) {
            let mut row = json!({ "export": export, "name": format!("{alias}.{export}"), "hash": hash });
            if let Some(m) = &old
                && let Some(e) = m.names.get(export)
                && let Ok(o) = envs.cb.get_doc(&e.doc).await
            {
                let shown = docview::show_part(&envs.cb, ns, &format!("{alias}.{export}"), &o.part);
                row["summary"] = json!(shown.summary());
            }
            exports.push(row);
        }
        let guides = match &old {
            Some(m) => guides_of(envs, ns, m).await,
            None => vec![],
        };
        let mut v = json!({
            "alias": alias, "hash": hash, "name": pin.name, "version": version, "release": h, "pinned": pin.release, "pinnedVersion": pin.version,
            "publisher": pin.publisher, "exports": exports, "total": names.len(), "versions": versions, "guides": guides, "inStore": true, "signed": true,
        });
        if let Some(m) = &old {
            add_readme(envs, ns, m, Some(alias), &mut v).await;
        }
        return Ok(v);
    }
    let lib_map = envs.cb.lib_doc_map(&pin.release).await.ok().flatten();
    let mut docs = envs.cb.docs_of(ns, map, rows.iter().take(MAX_NAMES).map(|r| r.name.clone()).collect()).await;
    docs.extend(lib_map.iter().flat_map(|m| m.front()).cloned());
    envs.cb.preload_docs(docs).await;
    let mut exports: Vec<Value> = vec![];
    let mut documented = 0;
    for r in rows.into_iter().take(MAX_NAMES) {
        let mut row = json!({ "export": &r.name[prefix.len()..], "name": r.name, "hash": r.hash, "kind": r.kind, "sig": r.sig });
        documented += add_brief(envs, ns, map, &r.name, &mut row).await as usize;
        exports.push(row);
    }
    let page = match &lib_map {
        Some(m) => m.pages.keys().cloned().collect::<Vec<_>>(),
        None => vec![],
    };
    let guides = match &lib_map {
        Some(m) => guides_of(envs, ns, m).await,
        None => vec![],
    };
    let r = record.as_ref().map(|v| &v["release"]);
    let mut v = json!({
        "alias": alias, "hash": hash, "name": pin.name, "version": pin.version, "release": pin.release,
        "publisher": pin.publisher, "allow": pin.allow, "human": pin.human, "requireHuman": pin.require_human,
        "deps": r.map(|r| r["deps"].clone()).unwrap_or(Value::Null),
        "previous": r.map(|r| r["previous"].clone()).unwrap_or(Value::Null),
        "signed": record.as_ref().is_some_and(|v| !v["sig"].is_null()),
        "inStore": record.is_some(),
        "exports": exports, "total": total, "documented": documented, "pages": page, "guides": guides, "versions": versions,
    });
    if let Some(m) = &lib_map {
        add_readme(envs, ns, m, Some(alias), &mut v).await;
    }
    Ok(v)
}

// ---------- find ----------

/// Of a release only what it exports is found: the rest has no page there.
async fn find(envs: &mut Environments, tok: &TokenRecord, at: &At, ns: &NsMap, map: &DocMap, text: &str) -> R<Value> {
    let exports: Option<HashSet<&str>> = at.release.as_ref().map(|r| r.exports.iter().map(String::as_str).collect());
    let shown = |name: &str| exports.as_ref().is_none_or(|e| e.contains(name));
    let most = if exports.is_some() { usize::MAX } else { MAX_FIND };
    let cb = &envs.cb;
    let (kind, mut hits, words) = match parse_query(text) {
        Query::Type(t) => ("type", Navigator::find_by_type(cb, ns, &t, most)?, None),
        Query::Effect(e) => ("effect", Navigator::find_by_effect(cb, ns, &e)?, None),
        Query::Name(n) => ("name", Navigator::find_by_name(cb, ns, &n, most), Some(n)),
        Query::Route { method, path } => return find_route(envs, tok, at, method.as_deref(), &path).await,
    };
    hits.retain(|h| h.hash.is_none() || shown(&h.name));
    hits.truncate(MAX_FIND);
    // A name search also reads the docs: names whose docs say the words come after the names
    // that match, with the words in their place.
    let by_name = words.is_some();
    let modules = match &words {
        Some(w) => tree::modules_by_name(envs, ns, map, at.release.as_ref().map(|r| r.exports.as_slice()), w).await,
        None => vec![],
    };
    if let Some(words) = words.filter(|w| w.trim().chars().count() >= 3) {
        let want = words.trim().to_lowercase();
        if hits.len() < MAX_FIND {
            let named = map.names.iter().filter(|(n, _)| ns.contains_key(*n)).map(|(_, e)| &e.doc);
            envs.cb.preload_docs(named.chain(map.guides.values()).cloned().collect()).await;
        }
        for name in map.names.keys() {
            if hits.len() >= MAX_FIND {
                break;
            }
            let Some(hash) = ns.get(name) else { continue };
            if !shown(name) || hits.iter().any(|h| &h.name == name) {
                continue;
            }
            let Ok(Some(f)) = envs.cb.find_doc(ns, map, name).await else { continue };
            let plain = docview::show_part(&envs.cb, ns, name, &f.obj.part).plain();
            if let Some(at) = snippet(&plain, &want) {
                hits.push(Navigator::hit(&envs.cb, &envs.cb.naming(ns), name, hash, 6.0, Some(at)));
            }
        }
        // Guides, by their title or their text.
        for (g, h) in &map.guides {
            if hits.len() >= MAX_FIND {
                break;
            }
            let Ok(o) = envs.cb.get_doc(h).await else { continue };
            let shown = docview::show_part(&envs.cb, ns, g, &o.part);
            let title = shown.title().unwrap_or_else(|| g.clone());
            if let Some(at) = snippet(&shown.plain(), &want) {
                hits.push(shadow_tools::nav::Hit { name: g.clone(), hash: None, kind: "guide".into(), sig: title, score: 5.5, why: Some(at) });
            }
        }
    }
    // std's docs come with the toolchain, not from the store.
    let pins = libs_of(ns, &envs.cb);
    if hits.iter().any(|h| h.name.split_once('.').is_some_and(|(alias, _)| pins.contains_key(alias))) {
        let _ = docview::use_toolchain_docs(&mut envs.cb).await;
    }
    let docs = envs.cb.docs_of(ns, map, hits.iter().filter(|h| h.hash.is_some()).map(|h| h.name.clone()).collect()).await;
    envs.cb.preload_docs(docs).await;
    let naming = envs.cb.naming(ns);
    // Someone who asks for a name gets what a list of names says beside it. Someone who asks for a
    // type gets types, to hold against their own.
    let sigs: Vec<Option<String>> = hits.iter().map(|h| h.hash.as_deref().filter(|_| by_name).and_then(|x| tree::sig(&envs.cb, &naming, &h.name, x))).collect();
    let mut out = vec![];
    for (h, sig) in hits.iter().zip(sigs) {
        let mut v = h.to_json();
        if let Some(sig) = sig {
            v["sig"] = json!(sig);
        }
        if h.hash.is_some()
            && let Some(s) = summary_of(envs, ns, map, &h.name).await
        {
            v["summary"] = json!(s);
        }
        if h.hash.is_some() && h.kind != "lib" && naming.is_library(&h.name) {
            v["lib"] = json!(h.name.split('.').next());
        }
        out.push(v);
    }
    // A module goes before the names that match as well: most of those are in it.
    for m in modules.into_iter().rev() {
        let at = out.partition_point(|h| h["score"].as_f64() < m["score"].as_f64());
        out.insert(at, m);
    }
    out.truncate(MAX_FIND);
    // The score as a whole number, for whoever puts the hits of several projects in one order.
    for h in &mut out {
        h["rank"] = json!((h["score"].as_f64().unwrap_or(0.0) * 100.0).round() as i64);
    }
    Ok(json!({ "kind": kind, "hits": out }))
}

/// Where a doc says the words, in any case, with a little on each side: all of them in a row, or else
/// each of them somewhere, shown around the first.
fn snippet(plain: &str, want: &str) -> Option<String> {
    let flat: String = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower: Vec<char> = flat.chars().flat_map(char::to_lowercase).collect();
    let chars: Vec<char> = flat.chars().collect();
    // Lowercasing can change a text's length; then the place can't be found again.
    if lower.len() != chars.len() {
        return None;
    }
    let find = |w: &str| {
        let w: Vec<char> = w.chars().collect();
        lower.windows(w.len()).position(|x| x == w.as_slice()).map(|i| (i, i + w.len()))
    };
    let (start, end) = find(want).or_else(|| want.split_whitespace().map(find).collect::<Option<Vec<_>>>()?.into_iter().min())?;
    // From the start of a word to the end of one.
    let mut from = start.saturating_sub(30);
    while from > 0 && from < start && chars[from - 1] != ' ' {
        from += 1;
    }
    let mut to = (end + 30).min(chars.len());
    while to < chars.len() && chars[to] != ' ' {
        to += 1;
    }
    let mut s: String = chars[from..to].iter().collect();
    if from > 0 {
        s = format!("…{s}");
    }
    if to < chars.len() {
        s.push('…');
    }
    Some(s)
}

/// What handles a request or, when nothing does, the routes its path is a part of, in each
/// environment this token may see.
async fn find_route(envs: &mut Environments, tok: &TokenRecord, at: &At, method: Option<&str>, path: &str) -> R<Value> {
    let mut names: Vec<String> = envs.list().await?.into_iter().filter(|e| env_name_ok(e) && may_see_env(tok, e)).collect();
    names.sort();
    names.truncate(MAX_ENVS);
    let mut hits = vec![];
    for env in names {
        // An environment whose record can't be read is left out (`refs` says why).
        let Ok(found) = Navigator::new(envs).find_route(method, path, Some(&env), &at.ns).await else { continue };
        hits.extend(found);
    }
    let mut hits = RouteHit::nearest(hits);
    hits.truncate(MAX_FIND);
    Ok(json!({ "kind": "route", "hits": hits.iter().map(RouteHit::to_json).collect::<Vec<_>>() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn only_answers_at_a_release_are_kept() {
        let at = q(&[("at", "release:sh2_abc"), ("name", "style")]);
        assert!(Keep::of("names", &at) == Keep::Always && Keep::of("md", &at) == Keep::Always && Keep::of("llms", &at) == Keep::Always);
        // A definition's page and search show environments' routes and test results.
        assert!(Keep::of("def", &at) == Keep::WithoutEnvs && Keep::of("find", &at) == Keep::WithoutEnvs);
        assert!(Keep::of("history", &at) == Keep::Never && Keep::of("refs", &at) == Keep::Never && Keep::of("app", &at) == Keep::Never);
        for other in ["main", "env:live", "sh2_abc", ""] {
            assert!(Keep::of("names", &q(&[("at", other)])) == Keep::Never, "{other}");
        }
        assert!(Keep::of("names", &q(&[])) == Keep::Never);
    }

    #[test]
    fn the_key_is_the_endpoint_and_the_whole_query_in_order() {
        let a = answer_key("doc", &q(&[("at", "release:sh2_abc"), ("name", "x")]));
        assert_eq!(a, answer_key("doc", &q(&[("name", "x"), ("at", "release:sh2_abc")])));
        assert_ne!(a, answer_key("md", &q(&[("name", "x"), ("at", "release:sh2_abc")])));
        assert_ne!(a, answer_key("doc", &q(&[("name", "y"), ("at", "release:sh2_abc")])));
        // A value holding what would separate two parameters is still one value.
        assert_ne!(answer_key("doc", &q(&[("a", "b\nc=")])), answer_key("doc", &q(&[("a", "b"), ("c", "")])));
        assert_ne!(answer_key("doc", &q(&[("a", "b&c=")])), answer_key("doc", &q(&[("a", "b"), ("c", "")])));
    }

    #[test]
    fn kept_answers_drop_the_least_recently_used_past_the_limit() {
        let mut a = Answers::default();
        let big = Arc::new("x".repeat(ANSWER_MAX - 100));
        let fit = ANSWERS_BYTES / ANSWER_MAX;
        for i in 0..fit {
            a.put(i.to_string(), big.clone());
        }
        assert!((0..fit).all(|i| a.get(&i.to_string()).is_some()), "all fit");
        assert!(a.get("0").is_some(), "used last, so kept");
        a.put("more".into(), big.clone());
        assert!(a.get("1").is_none(), "the least recently used went");
        assert!(a.get("0").is_some() && a.get("more").is_some());
        assert!(a.bytes <= ANSWERS_BYTES);
        // Putting a key again replaces it without counting it twice.
        let before = a.bytes;
        a.put("more".into(), big.clone());
        assert_eq!(a.bytes, before);
        // Too big to keep at all.
        a.put("huge".into(), Arc::new("x".repeat(ANSWER_MAX + 1)));
        assert!(a.get("huge").is_none());
    }
}
