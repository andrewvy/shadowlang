//! `shadow lib`: publish, add, upgrade and remove libraries.
//! Every subcommand takes --json.

use crate::format::format_edit;
use crate::term::{look, stderr_color};
use crate::workspace::{R, Workspace, err_help};
use crate::{Args, out, to_v};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use shadow_codebase::{EditResult, NsMap, libs_of};
use shadow_core::ast::{Def, LibDef};
use shadow_core::error::{Help, ShadowError};
use shadow_core::hash::short_hash;
use shadow_deploy::keys::{Sign, SshKeygenSigner, expand_home};
use shadow_deploy::records::TestResult;
use shadow_deploy::tested::Tested;
use shadow_lang::diagnostics::{RenderOpts, render_warnings};
use shadow_lang::lint::Level;
use shadow_lang::print::print_sig;
use shadow_libs::{
    AddOptions, Asked, Homes, PUBLIC_REGISTRY, ProposeOptions, PublishOptions, Registry, Release, STD_ALIAS, STD_NAME, UpgradeOptions, UpgradePlan, Verified,
    add_library, another_may_fit, at_version, default_alias, default_registry, fetch_release, hand_over, home_address, library_tests, plan_upgrade,
    propose_library, publish_library, remove_library, said_diff, say_what_fits, std_built_by, std_release, to_move, upgrade_libraries, verified_before,
    verify_pins, verify_release,
};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const LIB_HELP: &str = r#"Libraries (shadow lib)
  shadow lib ls                             libraries pinned on the branch
  shadow lib add <owner/name[@version]|std> [--as alias] [--allow "Log,Http<https://..>"]
                 [--require-human]          install a release: every definition is re-checked here;
                                            a library may perform only the effects you --allow
  shadow lib show <alias|owner/name>        exports, publisher, effects, versions
  shadow lib diff <alias>[@version]..       what an upgrade would change, without changing anything
  shadow lib upgrade <alias>[@version].. [--allow ..]
                                            one patch: callers move to the new code, to-dos for what breaks;
                                            libraries that share a type move together (css ui)
  shadow lib remove <alias>                 refused while code uses it
  shadow lib test <alias>                   run the library's own tests
  shadow lib verify                         re-check every pinned release from its hash up
  shadow lib name <owner/name>              this branch is that library: its docs (README, guides, `///`)
                                            write its names as users do, `ui.page` for shadowlang/ui
  shadow lib publish <owner/name> <version> [--key ~/.ssh/id_ed25519_sk] [--handoff-key <old key>]
                 [--notes <changes.md>]     sign main as a release, or another branch with --on; the version
                                            number must match the API change (removed or retyped = major);
                                            the README's first paragraph is its summary, --notes its
                                            release notes
  shadow lib propose <owner/name> <version> [--notes <changes.md>]
                                            make the same release for a person to sign: they read what
                                            it changes on the Hub and approve it with their passkey
  shadow lib proposed [--withdraw <owner/name> <version>]
                                            releases waiting for an approval
  shadow lib handover <owner/name> [--key <its key>]
                                            the key that signed its releases gives the library to your
                                            passkeys; needed once, where that key is
  shadow lib search [text]                  names and summaries in the registry
  registry: --registry <folder|https://..|s3://..>, SHADOW_REGISTRY, or "registry" in .shadow/config.json
            (shadowlang/* libraries need none: they come from the public one)"#;

fn usage(msg: &str) -> Box<ShadowError> {
    let mut e = ShadowError::simple("usage", msg);
    e.id = Some("S0801".into());
    e.notes.push(LIB_HELP.into());
    Box::new(e)
}

fn publisher_text(publisher: &str, version: &str, human: bool) -> String {
    if publisher == "toolchain" {
        return std_built_by(version).into();
    }
    format!(
        "signed by {publisher}{}",
        if publisher.starts_with("passkeys:") {
            ""
        } else if human {
            " with a security key"
        } else {
            " (software key)"
        }
    )
}

fn require_registry<'a>(r: Option<&'a Registry>, what: &str) -> R<&'a Registry> {
    r.ok_or_else(|| {
        let mut e = ShadowError::simple("lib", format!("no registry to {what}"));
        e.id = Some("S0906".into());
        e.help.push(Help::msg("pass `--registry <folder>`, or set \"registry\" in .shadow/config.json"));
        Box::new(e)
    })
}

/// The address from --registry, SHADOW_REGISTRY, or "registry" in the workspace config.
fn registry_set(ws: &Workspace, flag: Option<&str>) -> Option<String> {
    flag.map(str::to_string)
        .or_else(|| std::env::var("SHADOW_REGISTRY").ok().filter(|v| !v.is_empty()))
        .or_else(|| ws.config.get("registry").and_then(Value::as_str).map(str::to_string))
}

/// The registry that was set, if one was.
pub fn open_registry(ws: &Workspace, flag: Option<&str>) -> R<Option<Registry>> {
    registry_set(ws, flag).map(|w| registry_at(&Here::of(ws, true), w)).transpose()
}

/// A registry that nobody set: the one a pin came from, or the public one for `shadowlang/*`.
fn known_registry(ws: &Workspace, address: &str) -> R<Registry> {
    let set = address != PUBLIC_REGISTRY || registry_set(ws, None).is_some_and(|w| w.trim_end_matches('/') == address);
    registry_at(&Here::of(ws, set), address.to_string())
}

/// What a registry is opened with: the workspace's folder and config, and whether
/// SHADOW_REGISTRY_TOKEN may be for it. That one belongs to a registry that was set, so the public
/// one doesn't get it when it is only where a `shadowlang/*` library comes from.
struct Here {
    root: PathBuf,
    config: Map<String, Value>,
    set: bool,
}

impl Here {
    fn of(ws: &Workspace, set: bool) -> Arc<Here> {
        Arc::new(Here { root: ws.root.clone(), config: ws.config.clone(), set })
    }
}

/// A registry by its address.
fn registry_at(here: &Arc<Here>, w: String) -> R<Registry> {
    let root = &here.root;
    let store: Arc<dyn ObjectStore> = if shadow_store::bucket::is_bucket_url(&w) {
        let vars: HashMap<String, String> = std::env::vars().collect();
        shadow_store::packed::packed(Arc::new(shadow_store::bucket::open_bucket(&w, &vars).map_err(|e| crate::workspace::err("store", e.to_string()))?))
    } else if w.starts_with("http://") || w.starts_with("https://") {
        // A Shadow Hub registry: signed in with `shadow hub login`, publish and read private registries as you.
        let token = registry_token(here, &w);
        shadow_store::packed::packed(Arc::new(HttpStore::new(w.trim_end_matches('/'), token, true).map_err(|e| crate::workspace::err("store", e.to_string()))?))
    } else {
        let dir = std::path::absolute(expand_home(&w)).unwrap_or_else(|_| expand_home(&w));
        shadow_store::packed::packed(Arc::new(DirStore::open(dir).map_err(|e| crate::workspace::err("store", e.to_string()))?))
    };
    // A registry across a network keeps a local copy of the immutable objects it served
    // (shadow_store::cache), as a workspace's own store does: installing a release reads each
    // definition once, and the next install of the same code reads none.
    let remote = shadow_store::bucket::is_bucket_url(&w) || w.starts_with("http://") || w.starts_with("https://");
    let store: Arc<dyn ObjectStore> = if remote && std::env::var("SHADOW_NO_CACHE").as_deref() != Ok("1") {
        Arc::new(shadow_store::cache::CachedStore::new(store, shadow_store::cache::cache_dir_for(root, &w)))
    } else {
        store
    };
    let here = here.clone();
    Ok(Registry::new(store, w).opening(move |other| registry_at(&here, other.to_string()).ok()))
}

fn registry_token(here: &Here, registry: &str) -> Option<String> {
    std::env::var("SHADOW_REGISTRY_TOKEN")
        .ok()
        .filter(|v| here.set && !v.is_empty())
        .or_else(|| crate::hubaccount::hub_token_for(registry, "r"))
        .or_else(|| project_token_for(&here.root, &here.config, registry))
}

/// The token of this folder's project, for a registry of the Hub that the project is on: an agent
/// has no other sign-in, and proposes releases with it.
fn project_token_for(root: &Path, config: &Map<String, Value>, registry: &str) -> Option<String> {
    let (hub, _) = shadow_libs::hub_registry(registry)?;
    // SHADOW_STORE wins over the folder's own project, as it does for the code itself.
    let store = std::env::var("SHADOW_STORE").ok().filter(|u| !u.is_empty()).or_else(|| config.get("store").and_then(Value::as_str).map(str::to_string))?;
    if !store.starts_with(&format!("{hub}/p/")) {
        return None;
    }
    crate::workspace::store_token(root, &store)
}

/// The libraries that a branch pins, by alias.
async fn pins_of(ws: &mut Workspace, branch: &str) -> R<IndexMap<String, Arc<LibDef>>> {
    let cb = &mut ws.envs.cb;
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    Ok(libs_of(&ns, cb))
}

/// Where a pinned library's releases come from: `only`, if the command names a registry.
fn home_of_pin(ws: &Workspace, pin: &LibDef, only: Option<&Registry>) -> R<Option<Registry>> {
    if only.is_some() || pin.name == STD_NAME {
        return Ok(only.cloned());
    }
    home_address(pin, registry_set(ws, None)).map(|address| known_registry(ws, &address)).transpose()
}

/// An add or an upgrade that was refused: what to run instead, if other releases fit together.
async fn refused(ws: &mut Workspace, branch: &str, asked: &[Asked<'_>], mut homes: Homes, only: Option<&Registry>, e: Box<ShadowError>) -> Box<ShadowError> {
    if !another_may_fit(&e) {
        return e;
    }
    for (alias, pin) in pins_of(ws, branch).await.unwrap_or_default() {
        if let Ok(Some(reg)) = home_of_pin(ws, &pin, only) {
            homes.entry(alias).or_insert(reg);
        }
    }
    say_what_fits(&mut ws.envs.cb, branch, asked, &homes, e).await
}

/// A Hub's registry, for what only a Hub keeps: releases waiting for an approval.
struct HubRegistry {
    /// The Hub's address.
    address: String,
    /// `public`, or the organization whose own registry this is.
    name: String,
    url: String,
    token: Option<String>,
}

fn on_hub(ws: &Workspace, reg: &Registry) -> R<HubRegistry> {
    let Some((address, name)) = shadow_libs::hub_registry(&reg.r#where) else {
        return Err(usage(&format!(
            "people approve releases on a Shadow Hub, and the registry at {} isn't one's: pass --registry https://<hub>/r/public",
            reg.r#where
        )));
    };
    let url = reg.r#where.trim_end_matches('/').to_string();
    Ok(HubRegistry { address, name, token: registry_token(&Here::of(ws, true), &url), url })
}

impl HubRegistry {
    /// The page where a person reads a proposed release and approves it.
    fn page(&self, name: &str, version: &str) -> String {
        let of = if self.name == "public" { String::new() } else { format!("?in={}", self.name) };
        format!("{}/registry/{name}/proposed/{version}{of}", self.address)
    }
    async fn post(&self, what: &str, body: &Value) -> R<Value> {
        self.call("POST", what, Some(body.clone())).await
    }
    async fn get(&self, what: &str) -> R<Value> {
        self.call("GET", what, None).await
    }
    async fn call(&self, method: &str, what: &str, body: Option<Value>) -> R<Value> {
        let Some(token) = &self.token else {
            return Err(crate::workspace::err("auth", "sign in first (`shadow hub login`), or work in a folder that uses a project of the library's org"));
        };
        crate::hubaccount::call_api(&self.url, token, method, &format!("/v1/releases/{what}"), body).await
    }
}

/// Warn of what an edit of the library `alias` found, as `shadow edit` does.
fn warn(alias: &str, r: &EditResult) {
    if !r.warnings.is_empty() {
        let ro = RenderOpts { file: Some(alias), color: stderr_color(), ..Default::default() };
        eprintln!("\n{}", render_warnings(&r.warnings, &ro, None));
    }
}

fn allow_of(a: &Args) -> Option<Vec<String>> {
    a.lint_flags.iter().any(|f| f.0 == Level::Allow).then(|| a.allowed())
}

fn kind_of(d: &Def) -> String {
    to_v(d)["kind"].as_str().unwrap_or_default().to_string()
}

/// What a release says for itself, for whoever made it.
fn about_release(r: &Release, undocumented: &[String], readme: bool) -> Vec<String> {
    let mut lines = vec![];
    // Coverage once a library has docs (publishing never needs them).
    if r.0["docs"].is_string() && !undocumented.is_empty() {
        let all = r.exports().len();
        lines.push(format!("  {} of {all} exports have docs", all - undocumented.len()));
    }
    if !r.summary().is_empty() {
        lines.push(format!("  {}", r.summary()));
    }
    if !readme {
        lines.push(
            "  no README: a README.md says what the library is for and how to start, on the registry and in `shadow doc` (`shadow save README.md`)".into(),
        );
    }
    lines
}

/// What stops a release before it is made: docs whose examples fail or whose links lead nowhere.
/// Answers the release notes (`--notes <file>`).
async fn ready_to_release(ws: &mut Workspace, a: &Args, branch: &str, name: &str, version: &str) -> R<Option<String>> {
    let ns_now = ws.envs.cb.get_ns(&ws.envs.cb.ns_hash_of(branch).await?).await?;
    // Doc examples that are checks must pass: a release's docs say what its code does.
    let map = ws.envs.cb.doc_map(branch).await?;
    let mut examples = ws.envs.run_doc_tests(&map).await?;
    ws.envs.say_why(&ns_now, &mut examples).await;
    let failing: Vec<String> = examples.iter().filter(|t| !t.pass).map(TestResult::says).collect();
    if !failing.is_empty() {
        let mut e = ShadowError::simple(
            "lib",
            format!("{} doc example{} failed, so {name} {version} was not published", failing.len(), if failing.len() == 1 { "" } else { "s" }),
        );
        e.id = Some("S1003".into());
        e.notes.extend(failing);
        e.help.push(Help::msg("fix the example or the code, then publish again; `shadow test` runs them"));
        return Err(Box::new(e));
    }
    // Links in its docs must lead somewhere: readers of a release can't follow a broken one.
    let dangling: Vec<String> =
        shadow_tools::docview::check_docs(&mut ws.envs.cb, &ns_now, &map).await?.into_iter().filter(|p| p.kind == "dangling").map(|p| p.message).collect();
    if !dangling.is_empty() {
        let mut e = ShadowError::simple(
            "lib",
            format!("{} link{} in the docs lead nowhere, so {name} {version} was not published", dangling.len(), if dangling.len() == 1 { "" } else { "s" }),
        );
        e.id = Some("S1002".into());
        e.notes.extend(dangling);
        e.help.push(Help::msg("save the missing guides or fix the links, then publish again; `shadow doc --check` lists them"));
        return Err(Box::new(e));
    }
    Ok(match a.flag("notes") {
        Some(f) => Some(
            std::fs::read_to_string(expand_home(f))
                .map_err(|e| err_help("usage", format!("--notes takes the file that holds the release notes; can't read {f}: {e}"), "S0801", &[]))?,
        ),
        None => None,
    })
}

/// `shadow lib upgrade` and `shadow lib diff`, of one library or of several at once.
async fn move_libraries(ws: &mut Workspace, a: &Args, json: bool, branch: &str, only: Option<&Registry>) -> R<u8> {
    let sub = a.pos[1].as_str();
    let allow = allow_of(a);
    let named = to_move(a.pos.get(2..).unwrap_or_default(), a.flag("version"), allow.is_some()).map_err(|e| usage(&e))?;
    if named.is_empty() {
        return Err(usage(&format!("`shadow lib {sub}` needs the alias of a pinned library")));
    }
    let pins = pins_of(ws, branch).await?;
    let mut homes = Homes::new();
    for (alias, pin) in named.iter().filter_map(|(alias, _)| Some((*alias, pins.get(*alias)?))) {
        homes.extend(home_of_pin(ws, pin, only)?.map(|reg| (alias.to_string(), reg)));
    }
    let (author, look) = (ws.identity.clone(), look(ws));
    let to = |&(alias, version)| UpgradeOptions { branch, author: &author, alias, version, registry: homes.get(alias), allow: allow.clone() };
    let moves: Vec<UpgradeOptions> = named.iter().map(to).collect();
    let cb = &mut ws.envs.cb;
    let nothing_moves = sub == "diff" || a.on("dry-run");
    let (mut plans, mut edit) = (vec![], None);
    if sub == "diff" {
        for o in &moves {
            plans.push(plan_upgrade(cb, o).await?);
        }
    } else {
        (plans, edit) = match upgrade_libraries(cb, &moves, nothing_moves).await {
            Ok(done) => done,
            Err(e) => {
                let asked = |&(alias, version)| Some(Asked { alias, name: &pins.get(alias)?.name, version });
                let asked: Vec<Asked> = named.iter().filter_map(asked).collect();
                return Err(refused(ws, branch, &asked, homes.clone(), only, e).await);
            }
        };
    }
    let mut lines = vec![];
    for p in &plans {
        let (from, to) = (&p.from.release, &p.to.release);
        if !nothing_moves && p.from.hash == p.to.hash && (edit.is_none() || plans.len() > 1) {
            lines.push(format!("{} is already at {}", p.alias, to.version()));
            continue;
        }
        let by = publisher_text(&p.to.publisher, to.version(), p.to.human);
        lines.push(format!("{}: {} {} -> {}, {by}", p.alias, from.name(), from.version(), to.version()));
        lines.extend(said_diff(&p.diff, &look, nothing_moves));
    }
    let aliases = named.iter().map(|(alias, _)| *alias).collect::<Vec<_>>().join(" and ");
    if let Some(e) = &edit {
        lines.push(format_edit(cb, &look, branch, &aliases, e).await?);
    }
    let said = |p: &UpgradePlan| {
        let mut v = json!({ "from": p.from.release.version(), "to": p.to.release.version(), "diff": to_v(&p.diff) });
        if nothing_moves {
            v["publisher"] = json!(p.to.publisher);
        }
        if plans.len() > 1 {
            (v["alias"], v["name"]) = (json!(p.alias), json!(p.to.release.name()));
        }
        v
    };
    let mut data = if let [p] = plans.as_slice() { said(p) } else { json!({ "libraries": plans.iter().map(said).collect::<Vec<_>>() }) };
    if !nothing_moves {
        data["edit"] = json!(edit.as_ref().map(to_v));
    }
    out(json, &lines.join("\n"), data);
    if let Some(e) = edit.filter(|_| !json) {
        warn(&aliases, &e);
    }
    Ok(0)
}

pub async fn lib_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    let registry = open_registry(ws, a.flag("registry"))?;
    let sub = a.pos.get(1).map(String::as_str);
    let arg = a.pos.get(2).map(String::as_str);
    // What others get is main, as on any environment but `dev`, unless somebody names a branch.
    let branch = if matches!(sub, Some("publish" | "propose")) && !a.has("on") { "main" } else { branch };
    let (arg, version) = match (sub, arg) {
        (Some("add" | "show"), Some(name)) => at_version(name, a.flag("version")).map(|(n, v)| (Some(n), v)).map_err(|e| usage(&e))?,
        _ => (arg, a.flag("version")),
    };
    // Without --registry: a Hub library is looked up in its owner's registry first, one of the
    // project's own comes from the public registry if none is set, and an upgrade goes back to the
    // registry its pin came from.
    let mut by_default = None;
    let registry = match (sub, arg, a.flag("registry")) {
        (Some("add" | "show"), Some(name), None) if name.contains('/') => match registry {
            Some(r) => Some(r.home_of(name).await),
            None => {
                by_default = default_registry(name);
                by_default.map(|home| known_registry(ws, home)).transpose()?
            }
        },
        _ => registry,
    };
    let flag = |k: &str| a.flag(k);
    let (identity, look) = (ws.identity.clone(), look(ws));
    let cb = &mut ws.envs.cb;
    match sub {
        None | Some("ls") => {
            let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
            cb.load_ns(&ns).await?;
            let rows: Vec<Value> = libs_of(&ns, cb)
                .into_iter()
                .map(|(alias, p)| json!({ "alias": alias, "name": p.name, "version": p.version, "release": p.release, "publisher": p.publisher, "human": p.human, "allow": p.allow, "exports": p.exports.len() }))
                .collect();
            let text = if rows.is_empty() {
                "no libraries pinned. Add one with `shadow lib add <owner/name>`, or the standard library with `shadow lib add std`.".to_string()
            } else {
                rows.iter()
                    .map(|r| {
                        let allow: Vec<&str> = r["allow"].as_array().map(|v| v.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                        format!(
                            "{} {} {}  {} names, may perform {{{}}}, {}",
                            shadow_tools::nav::pad_end(r["alias"].as_str().unwrap_or_default(), 12),
                            r["name"].as_str().unwrap_or_default(),
                            r["version"].as_str().unwrap_or_default(),
                            r["exports"],
                            allow.join(", "),
                            publisher_text(
                                r["publisher"].as_str().unwrap_or_default(),
                                r["version"].as_str().unwrap_or_default(),
                                r["human"].as_bool().unwrap_or(false)
                            )
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            out(json, &text, Value::Array(rows));
            Ok(0)
        }
        Some("add") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib add` needs a library name, such as acme/text or std")) };
            let is_std = arg == STD_ALIAS || arg == STD_NAME;
            let reg = if is_std { None } else { Some(require_registry(registry.as_ref(), &format!("install {arg} from"))?) };
            let r = add_library(
                cb,
                AddOptions {
                    branch,
                    author: &identity,
                    name: arg,
                    version,
                    registry: reg,
                    alias: flag("as"),
                    allow: allow_of(a).unwrap_or_default(),
                    require_human: a.on("require-human"),
                },
            )
            .await;
            let r = match r {
                Ok(r) => r,
                Err(e) => {
                    let alias = flag("as").map_or_else(|| default_alias(arg), str::to_string);
                    let homes = reg.map(|r| (alias.clone(), r.clone())).into_iter().collect();
                    let only = registry.as_ref().filter(|_| flag("registry").is_some());
                    return Err(refused(ws, branch, &[Asked { alias: &alias, name: arg, version }], homes, only, e).await);
                }
            };
            let v = &r.verified;
            let mut lines = vec![format!(
                "added {}: {} {} ({}), {}",
                r.alias,
                v.release.name(),
                v.release.version(),
                short_hash(&v.hash),
                publisher_text(&v.publisher, v.release.version(), v.human)
            )];
            if let Some(home) = by_default {
                lines.push(format!("  from the public registry, {home}"));
            }
            if !v.release.summary().is_empty() {
                lines.push(format!("  {}", v.release.summary()));
            }
            lines.push(format!(
                "  {} names under {}.*, every definition re-checked here; performs {{{}}}",
                v.release.exports().len(),
                r.alias,
                v.footprint.join(", ")
            ));
            if v.release.0["docs"].is_string() {
                lines.push(format!("  read its docs: shadow doc {}", r.alias));
            }
            lines.extend(r.also.iter().map(ToString::to_string));
            lines.push(format_edit(cb, &look, branch, arg, &r.edit).await?);
            let text = lines.join("\n");
            out(
                json,
                &text,
                json!({ "alias": r.alias, "name": v.release.name(), "version": v.release.version(), "release": v.hash, "publisher": v.publisher, "footprint": v.footprint, "also": r.also, "edit": to_v(&r.edit) }),
            );
            if !json {
                warn(&r.alias, &r.edit);
            }
            Ok(0)
        }
        Some("show") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib show` needs an alias or a library name")) };
            let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
            cb.load_ns(&ns).await?;
            let pins = libs_of(&ns, cb);
            let pin = pins.get(arg).cloned();
            let mut memo = HashMap::new();
            let mut versions: Vec<String> = vec![];
            let v: Verified = if let Some(p) = &pin {
                verified_before(cb, &p.release).await?
            } else if arg == STD_ALIAS || arg == STD_NAME {
                let std = std_release().await?;
                std.fetch_into(cb.store.as_ref()).await?;
                verify_release(cb, &std.hash, &mut memo).await?
            } else {
                let reg = require_registry(registry.as_ref(), &format!("look {arg} up in"))?;
                let (_, hash) = reg.release_of(arg, version).await?;
                fetch_release(reg.store.clone(), cb.store.as_ref(), &hash).await?;
                versions = reg.versions(arg).await?;
                verify_release(cb, &hash, &mut memo).await?
            };
            let exports = v.release.exports();
            cb.preload(exports.values()).await?;
            let rns: NsMap = cb.get_ns(v.release.ns()).await?;
            let naming = cb.naming(&rns);
            let rows: Vec<Value> = exports
                .iter()
                .map(|(n, h)| {
                    let d = cb.def(h);
                    let sig = match &*d {
                        Def::Fn(t) | Def::Test(t) => print_sig(t, &naming.of(cb, n)),
                        _ => String::new(),
                    };
                    json!({ "name": n, "hash": h, "kind": kind_of(&d), "sig": sig })
                })
                .collect();
            let deps = v.release.deps();
            let notes = match v.release.notes() {
                Some(h) => match cb.get_doc(h).await {
                    Ok(o) => {
                        let shown_ns = cb.docs_ns_of(&rns, &shadow_codebase::DocMap { lib: Some(v.release.name().to_string()), ..Default::default() });
                        Some(shadow_tools::docview::show_part(cb, &shown_ns, "notes", &o.part).plain().trim().to_string())
                    }
                    Err(_) => None,
                },
                None => None,
            };
            let mut lines = vec![format!(
                "{} {}  release {}{}",
                v.release.name(),
                v.release.version(),
                short_hash(&v.hash),
                if pin.is_some() { format!(", pinned here as {arg}") } else { String::new() }
            )];
            if !v.release.summary().is_empty() {
                lines.push(format!("  {}", v.release.summary()));
            }
            lines.extend([
                format!("  {}", publisher_text(&v.publisher, v.release.version(), v.human)),
                format!(
                    "  performs {{{}}}{}",
                    v.footprint.join(", "),
                    pin.as_ref().map(|p| format!("; this codebase allows {{{}}}", p.allow.join(", "))).unwrap_or_default()
                ),
            ]);
            if !deps.is_empty() {
                lines.push(format!("  depends on {}", deps.iter().map(|(al, (n, ver, _))| format!("{n} {ver} (as {al})")).collect::<Vec<_>>().join(", ")));
            }
            if !versions.is_empty() {
                lines.push(format!("  versions: {}", versions.join(", ")));
            }
            if v.release.0["docs"].is_string() {
                lines.push(format!(
                    "  docs: {}",
                    if pin.is_some() {
                        format!("shadow doc {arg}")
                    } else {
                        format!("pin it, then shadow doc {}", shadow_libs::default_alias(v.release.name()))
                    }
                ));
            }
            if let Some(n) = notes.as_ref().filter(|n| !n.is_empty()) {
                lines.push(String::new());
                lines.push(format!("  What's new in {}:", v.release.version()));
                lines.extend(n.lines().map(|l| format!("    {l}")));
            }
            lines.push(String::new());
            for e in &rows {
                let (n, sig, kind) = (e["name"].as_str().unwrap_or_default(), e["sig"].as_str().unwrap_or_default(), e["kind"].as_str().unwrap_or_default());
                let prefix = if pin.is_some() { format!("{arg}.") } else { String::new() };
                let tail = if !sig.is_empty() {
                    format!(" : {sig}")
                } else if kind == "type" {
                    "  (type)".into()
                } else {
                    String::new()
                };
                lines.push(format!("  {prefix}{n}{tail}"));
            }
            out(
                json,
                &lines.join("\n"),
                json!({ "name": v.release.name(), "version": v.release.version(), "release": v.hash, "summary": v.release.summary(), "notes": notes, "publisher": v.publisher, "human": v.human, "footprint": v.footprint, "deps": v.release.0["deps"], "versions": versions, "exports": rows }),
            );
            Ok(0)
        }
        Some("diff" | "upgrade") => {
            let only = registry.filter(|_| flag("registry").is_some());
            move_libraries(ws, a, json, branch, only.as_ref()).await
        }
        Some("remove") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib remove` needs the alias of a pinned library")) };
            let r = remove_library(cb, branch, &identity, arg).await?;
            out(json, &format!("removed {arg}\n{}", format_edit(cb, &look, branch, arg, &r).await?), to_v(&r));
            Ok(0)
        }
        Some("test") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib test` needs the alias of a pinned library")) };
            let (its, tests) = library_tests(cb, branch, arg).await?;
            let only: NsMap = tests.into_iter().collect();
            let mut results = ws.envs.run_tests(&only).await?;
            ws.envs.say_why(&its, &mut results).await;
            let tested = Tested { tests: results, ..Tested::default() };
            out(json, &tested.library(&look, arg), to_v(&tested.tests));
            Ok(if tested.passes() { 0 } else { 1 })
        }
        Some("verify") => {
            let rows = verify_pins(cb, branch).await?;
            let text = if rows.is_empty() {
                "no libraries pinned".to_string()
            } else {
                rows.iter()
                    .map(|r| {
                        let tail =
                            if r.ok { format!(", performs {{{}}}", r.footprint.join(", ")) } else { format!(": {}", r.error.as_deref().unwrap_or_default()) };
                        format!("{} {}: {} {}{tail}", if r.ok { "ok  " } else { "FAIL" }, r.alias, r.name, r.version)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            out(json, &text, to_v(&rows));
            Ok(if rows.iter().all(|r| r.ok) { 0 } else { 1 })
        }
        Some("publish") => {
            let (Some(name), Some(version)) = (arg, a.pos.get(3).map(String::as_str)) else {
                return Err(usage("`shadow lib publish` needs a name and a version: shadow lib publish acme/text 1.0.0"));
            };
            let reg = require_registry(registry.as_ref(), "publish to")?;
            let signer: Box<dyn Sign> = match flag("key") {
                Some(k) => Box::new(SshKeygenSigner::new(&identity, k)?),
                None => Box::new(ws.envs.keys.ensure(&identity).await?),
            };
            let handoff: Option<Box<dyn Sign>> = match flag("handoff-key") {
                Some(k) => Some(Box::new(SshKeygenSigner::new(&identity, k)?)),
                None => None,
            };
            let notes = ready_to_release(ws, a, branch, name, version).await?;
            let cb = &mut ws.envs.cb;
            let r = publish_library(
                cb,
                PublishOptions { branch, name, version, registry: reg, signer: signer.as_ref(), handoff: handoff.as_deref(), time: None, notes },
            )
            .await?;
            let mut lines = vec![
                format!("published {name} {version} (release {}) to {}, signed by {}", short_hash(&r.hash), reg.r#where, signer.key_id()),
                format!(
                    "  {} exports, performs {{{}}}{}",
                    r.release.exports().len(),
                    r.verified.footprint.join(", "),
                    r.previous.as_ref().map(|(v, _)| format!(", follows {v}")).unwrap_or_default()
                ),
            ];
            let has_docs = r.release.0["docs"].is_string();
            lines.extend(about_release(&r.release, &r.undocumented, r.readme));
            if r.previous.is_some() {
                lines.extend(said_diff(&r.diff, &look, false));
            }
            out(json, &lines.join("\n"), {
                let mut v = json!({
                "name": name, "version": version, "release": r.hash, "publisher": signer.key_id(), "footprint": r.verified.footprint, "summary": r.release.summary(), "readme": r.readme, "notes": r.release.notes(),
                "previous": r.previous.as_ref().map(|(v, h)| json!({ "version": v, "hash": h })), "diff": to_v(&r.diff),
                });
                if has_docs {
                    v["undocumented"] = json!(r.undocumented);
                }
                v
            });
            Ok(0)
        }
        Some("propose") => {
            let (Some(name), Some(version)) = (arg, a.pos.get(3).map(String::as_str)) else {
                return Err(usage("`shadow lib propose` needs a name and a version: shadow lib propose acme/text 1.0.0"));
            };
            let reg = require_registry(registry.as_ref(), "propose to")?;
            let hub = on_hub(ws, reg)?;
            let notes = ready_to_release(ws, a, branch, name, version).await?;
            let r = propose_library(&mut ws.envs.cb, ProposeOptions { branch, name, version, registry: reg, notes }).await?;
            hub.post("propose", &json!(r.proposal)).await?;
            let page = hub.page(name, version);
            let release = &r.verified.release;
            let mut lines = vec![
                format!("proposed {name} {version}; it is published once someone who may publish it approves it: {page}"),
                format!(
                    "  {} exports, performs {{{}}}{}",
                    release.exports().len(),
                    r.verified.footprint.join(", "),
                    r.previous.as_ref().map(|(v, _)| format!(", follows {v}")).unwrap_or_default()
                ),
            ];
            lines.extend(about_release(release, &r.undocumented, r.readme));
            if r.previous.is_some() {
                lines.extend(said_diff(&r.diff, &look, false));
            }
            out(
                json,
                &lines.join("\n"),
                json!({ "name": name, "version": version, "approve": page, "footprint": r.verified.footprint, "summary": release.summary(), "readme": r.readme, "undocumented": r.undocumented, "previous": r.previous.as_ref().map(|(v, h)| json!({ "version": v, "hash": h })), "diff": to_v(&r.diff) }),
            );
            Ok(0)
        }
        Some("proposed") => {
            let reg = require_registry(registry.as_ref(), "look in")?;
            let hub = on_hub(ws, reg)?;
            if a.has("withdraw") {
                let named: Vec<&str> = a.flag("withdraw").filter(|v| *v != "true").into_iter().chain(a.pos.iter().skip(2).map(String::as_str)).collect();
                let [name, version] = named[..] else {
                    return Err(usage("which release? shadow lib proposed --withdraw acme/text 1.0.0"));
                };
                hub.post("withdraw", &json!({ "name": name, "version": version })).await?;
                out(json, &format!("withdrew {name} {version}"), json!({ "withdrawn": { "name": name, "version": version } }));
                return Ok(0);
            }
            let r = hub.get("pending").await?;
            let all = r["pending"].as_array().cloned().unwrap_or_default();
            let lines: Vec<String> = all
                .iter()
                .map(|x| {
                    let (n, v) = (x["name"].as_str().unwrap_or_default(), x["version"].as_str().unwrap_or_default());
                    format!("{n} {v}  {}", hub.page(n, v))
                })
                .collect();
            out(json, &if lines.is_empty() { "no release waits for an approval".to_string() } else { lines.join("\n") }, r);
            Ok(0)
        }
        Some("handover") => {
            let Some(name) = arg else { return Err(usage("which library? shadow lib handover acme/text")) };
            let reg = require_registry(registry.as_ref(), "hand it over in")?;
            on_hub(ws, reg)?;
            // The key that signed its releases: never one made now.
            let signer: Box<dyn Sign> = match a.flag("key") {
                Some(k) => Box::new(SshKeygenSigner::new(&identity, k)?),
                None => Box::new(ws.envs.keys.load(&identity)?),
            };
            let (who, passkeys) = crate::hubaccount::my_passkeys().await?;
            hand_over(reg, name, signer.as_ref(), &passkeys).await?;
            out(
                json,
                &format!(
                    "handed {name} over to {who}'s {} passkey{}; approve its next release on the Hub (`shadow lib propose {name} <version>`). The key {} has no part in it after that release",
                    passkeys.len(),
                    if passkeys.len() == 1 { "" } else { "s" },
                    signer.key_id()
                ),
                json!({ "name": name, "from": signer.key_id(), "to": who, "passkeys": passkeys.iter().map(|c| c.credential_id.clone()).collect::<Vec<_>>() }),
            );
            Ok(0)
        }
        Some("search") => {
            let reg = require_registry(registry.as_ref(), "search")?;
            let q = arg.unwrap_or_default().to_lowercase();
            let mut rows = vec![];
            for n in reg.names().await? {
                let vs = reg.versions(&n).await?;
                // The latest release's summary (its README's first paragraph), searched too.
                let summary = match vs.last() {
                    Some(v) => match reg.release_of(&n, Some(v)).await {
                        Ok((_, h)) => reg
                            .store
                            .get(&format!("releases/{h}"))
                            .await
                            .ok()
                            .flatten()
                            .and_then(|o| serde_json::from_str::<Value>(&o.body).ok())
                            .and_then(|j| j["release"]["summary"].as_str().map(str::to_string))
                            .unwrap_or_default(),
                        Err(_) => String::new(),
                    },
                    None => String::new(),
                };
                if !q.is_empty() && !n.to_lowercase().contains(&q) && !summary.to_lowercase().contains(&q) {
                    continue;
                }
                rows.push(json!({ "name": n, "latest": vs.last(), "versions": vs.len(), "summary": summary }));
            }
            let text = if rows.is_empty() {
                format!("nothing in {}{}", reg.r#where, if q.is_empty() { String::new() } else { format!(" matches \"{q}\"") })
            } else {
                rows.iter()
                    .map(|r| {
                        let n = r["versions"].as_u64().unwrap_or(0);
                        let s = r["summary"].as_str().unwrap_or_default();
                        format!(
                            "{} {}  ({n} version{}){}",
                            r["name"].as_str().unwrap_or_default(),
                            r["latest"].as_str().unwrap_or("(no versions)"),
                            if n == 1 { "" } else { "s" },
                            if s.is_empty() { String::new() } else { format!("\n  {s}") }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            out(json, &text, Value::Array(rows));
            Ok(0)
        }
        Some("name") => {
            let map = cb.doc_map(branch).await?;
            let Some(n) = arg else {
                let text = match &map.lib {
                    Some(n) => format!("this branch is the library {n}; its docs write its names as `{}.x`", shadow_libs::default_alias(n)),
                    None => "this branch has no library name yet: `shadow lib name <owner/name>`".into(),
                };
                out(json, &text, json!({ "name": map.lib, "alias": map.lib.as_deref().map(shadow_libs::default_alias) }));
                return Ok(0);
            };
            shadow_libs::check_lib_name(n)?;
            let name = n.to_string();
            cb.update_docs(branch, &mut |_, base| {
                let mut m = base.clone();
                m.lib = Some(name.clone());
                Ok(m)
            })
            .await?;
            let moved = cb.name_tables(branch, &identity).await?;
            let alias = shadow_libs::default_alias(n);
            let mut text = format!("this branch is the library {n}: its docs may write its names as users do, `{alias}.x`");
            if !moved.is_empty() {
                let list = moved.iter().map(|t| format!("`{t}`")).collect::<Vec<_>>().join(", ");
                text.push_str(&format!("\n  made {list} again as the library's: rows saved here so far stay under the old name"));
            }
            if map.lib.as_deref().is_some_and(|o| o != n) {
                text.push_str(&format!("\n  it was {}: save the docs again so their examples check under `{alias}`", map.lib.as_deref().unwrap_or_default()));
            }
            out(json, &text, json!({ "name": n, "alias": alias }));
            Ok(0)
        }
        Some(other) => Err(usage(&format!("unknown `shadow lib` command `{other}`"))),
    }
}
