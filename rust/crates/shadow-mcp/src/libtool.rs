//! `shadow_lib`: the `shadow lib` subcommands as the MCP tool runs them (with
//! `json: false` and a print sink). The same text as shadow-cli's libcli.rs, which
//! prints to stdout and so cannot be used while stdout carries JSON-RPC.

use crate::format::format_edit;
use crate::{HubToken, R, Workspace, warning_text};
use indexmap::IndexMap;
use serde_json::Value;
use shadow_codebase::{EditResult, NsMap, PatchOp, libs_of};
use shadow_core::ast::{Def, LibDef};
use shadow_core::error::{Help, ShadowError};
use shadow_core::hash::short_hash;
use shadow_deploy::keys::expand_home;
use shadow_deploy::look::Look;
use shadow_deploy::tested::Tested;
use shadow_lang::print::print_sig;
use shadow_libs::{
    AddOptions, Asked, Homes, PUBLIC_REGISTRY, Registry, STD_ALIAS, STD_NAME, UpgradeOptions, Verified, add_library, another_may_fit, at_version,
    default_alias, default_registry, fetch_release, home_address, library_tests, plan_upgrade, remove_library, said_diff, say_what_fits, std_built_by,
    std_release, to_move, upgrade_libraries, verified_before, verify_pins, verify_release,
};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use std::collections::HashMap;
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
  shadow lib publish <owner/name> <version> [--key ~/.ssh/id_ed25519_sk] [--handoff-key <old key>]
                                            sign this branch as a release; the version number must
                                            match the API change (removed or retyped = major)
  shadow lib search [text]                  names in the registry
  registry: --registry <folder|https://..|s3://..>, SHADOW_REGISTRY, or "registry" in .shadow/config.json
            (shadowlang/* libraries need none: they come from the public one)"#;

/// What the tool passes: `pos` is ["lib", action, name?]; the only flags are version and as.
pub struct LibArgs<'a> {
    pub action: Option<&'a str>,
    pub name: Option<&'a str>,
    pub version: Option<&'a str>,
    pub alias: Option<&'a str>,
    pub allow: Option<Vec<String>>,
    pub branch: &'a str,
}

fn err(code: &str, message: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple(code, message))
}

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

/// The address from SHADOW_REGISTRY or "registry" in the workspace config (the tool passes no --registry).
fn registry_set(ws: &Workspace) -> Option<String> {
    std::env::var("SHADOW_REGISTRY").ok().filter(|v| !v.is_empty()).or_else(|| ws.config.get("registry").and_then(Value::as_str).map(str::to_string))
}

/// The registry that was set, if one was.
pub fn open_registry(ws: &Workspace) -> R<Option<Registry>> {
    registry_set(ws).map(|w| registry_at(ws.hub_token, w, true)).transpose()
}

/// A registry that nobody set: the one a pin came from, or the public one for `shadowlang/*`.
fn known_registry(ws: &Workspace, address: &str) -> R<Registry> {
    let set = address != PUBLIC_REGISTRY || registry_set(ws).is_some_and(|w| w.trim_end_matches('/') == address);
    registry_at(ws.hub_token, address.to_string(), set)
}

/// A registry by its address: a folder, a bucket, or a Shadow Hub's `/r/<name>`. SHADOW_REGISTRY_TOKEN
/// is for one that was `set`: the public one doesn't get it when it is only where a `shadowlang/*`
/// library comes from.
fn registry_at(hub_token: Option<HubToken>, w: String, set: bool) -> R<Registry> {
    let store: Arc<dyn ObjectStore> = if shadow_store::bucket::is_bucket_url(&w) {
        let vars: HashMap<String, String> = std::env::vars().collect();
        shadow_store::packed::packed(Arc::new(shadow_store::bucket::open_bucket(&w, &vars).map_err(|e| err("store", e.to_string()))?))
    } else if w.starts_with("http://") || w.starts_with("https://") {
        // A Shadow Hub registry: signed in with `shadow hub login`, read private registries as you.
        let token = std::env::var("SHADOW_REGISTRY_TOKEN").ok().filter(|v| set && !v.is_empty()).or_else(|| hub_token.and_then(|f| f(&w, "r")));
        shadow_store::packed::packed(Arc::new(HttpStore::new(w.trim_end_matches('/'), token, true).map_err(|e| err("store", e.to_string()))?))
    } else {
        let dir = std::path::absolute(expand_home(&w)).unwrap_or_else(|_| expand_home(&w));
        shadow_store::packed::packed(Arc::new(DirStore::open(dir).map_err(|e| err("store", e.to_string()))?))
    };
    Ok(Registry::new(store, w).opening(move |other| registry_at(hub_token, other.to_string(), set).ok()))
}

/// A library that is added is looked up in its owner's registry first, and one of the project's own
/// comes from the public registry if none is set.
async fn registry_for(ws: &Workspace, configured: Option<Registry>, action: Option<&str>, arg: Option<&str>) -> R<Option<Registry>> {
    match (action, arg) {
        (Some("add" | "show"), Some(name)) if name.contains('/') => match configured {
            Some(c) => Ok(Some(c.home_of(name).await)),
            None => default_registry(name).map(|home| known_registry(ws, home)).transpose(),
        },
        _ => Ok(configured),
    }
}

/// The libraries that a branch pins, by alias.
async fn pins_of(ws: &mut Workspace, branch: &str) -> R<IndexMap<String, Arc<LibDef>>> {
    let cb = &mut ws.envs.cb;
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    Ok(libs_of(&ns, cb))
}

/// Where a pinned library's releases come from.
fn home_of_pin(ws: &Workspace, pin: &LibDef) -> R<Option<Registry>> {
    if pin.name == STD_NAME {
        return Ok(None);
    }
    home_address(pin, registry_set(ws)).map(|address| known_registry(ws, &address)).transpose()
}

/// An add or an upgrade that was refused: what to run instead, if other releases fit together.
async fn refused(ws: &mut Workspace, branch: &str, asked: &[Asked<'_>], mut homes: Homes, e: Box<ShadowError>) -> Box<ShadowError> {
    if !another_may_fit(&e) {
        return e;
    }
    for (alias, pin) in pins_of(ws, branch).await.unwrap_or_default() {
        if let Ok(Some(reg)) = home_of_pin(ws, &pin) {
            homes.entry(alias).or_insert(reg);
        }
    }
    say_what_fits(&mut ws.envs.cb, branch, asked, &homes, e).await
}

/// `upgrade` and `diff`, of one library or of several at once.
async fn move_libraries(ws: &mut Workspace, a: LibArgs<'_>, action: &str) -> R<String> {
    let branch = a.branch;
    let words: Vec<String> = a.name.unwrap_or_default().split([' ', ',']).filter(|w| !w.is_empty()).map(str::to_string).collect();
    let named = to_move(&words, a.version, a.allow.is_some()).map_err(|e| usage(&e))?;
    if named.is_empty() {
        return Err(usage(&format!("`shadow lib {action}` needs the alias of a pinned library")));
    }
    let pins = pins_of(ws, branch).await?;
    let mut homes = Homes::new();
    for (alias, pin) in named.iter().filter_map(|(alias, _)| Some((*alias, pins.get(*alias)?))) {
        homes.extend(home_of_pin(ws, pin)?.map(|reg| (alias.to_string(), reg)));
    }
    let author = ws.identity.clone();
    let to = |&(alias, version)| UpgradeOptions { branch, author: &author, alias, version, registry: homes.get(alias), allow: a.allow.clone() };
    let moves: Vec<UpgradeOptions> = named.iter().map(to).collect();
    let cb = &mut ws.envs.cb;
    let (mut plans, mut edit) = (vec![], None);
    if action == "diff" {
        for o in &moves {
            plans.push(plan_upgrade(cb, o).await?);
        }
    } else {
        (plans, edit) = match upgrade_libraries(cb, &moves, false).await {
            Ok(done) => done,
            Err(e) => {
                let asked = |&(alias, version)| Some(Asked { alias, name: &pins.get(alias)?.name, version });
                let asked: Vec<Asked> = named.iter().filter_map(asked).collect();
                return Err(refused(ws, branch, &asked, homes.clone(), e).await);
            }
        };
    }
    let mut lines = vec![];
    for p in &plans {
        let (from, to) = (&p.from.release, &p.to.release);
        if action != "diff" && p.from.hash == p.to.hash && (edit.is_none() || plans.len() > 1) {
            lines.push(format!("{} is already at {}", p.alias, to.version()));
            continue;
        }
        let by = publisher_text(&p.to.publisher, to.version(), p.to.human);
        lines.push(format!("{}: {} {} -> {}, {by}", p.alias, from.name(), from.version(), to.version()));
        lines.extend(said_diff(&p.diff, &Look::default(), action == "diff"));
    }
    if let Some(e) = &edit {
        lines.push(format_edit_short(e) + &warning_text(&e.warnings, None));
    }
    Ok(lines.join("\n"))
}

/// An edit summary without the hundreds of mounted names a library brings.
fn format_edit_short(r: &EditResult) -> String {
    let name_of = |o: &PatchOp| -> Option<String> {
        match o {
            PatchOp::Add { name, .. } | PatchOp::Replace { name, .. } | PatchOp::Propagate { name, .. } | PatchOp::Delete { name, .. } => Some(name.clone()),
            PatchOp::Rename { .. } | PatchOp::Open { .. } | PatchOp::Close { .. } => None,
        }
    };
    let names: Vec<String> = r.ops.iter().filter_map(name_of).collect();
    let mounted = |n: &str| n.find('.').is_some_and(|i| names.iter().any(|m| m == &n[..i]));
    let ops: Vec<PatchOp> = r.ops.iter().filter(|o| name_of(o).is_none_or(|n| !mounted(&n))).cloned().collect();
    let hidden = r.ops.len() - ops.len();
    let text = format_edit(&EditResult { ops, ..r.clone() });
    if hidden > 0 { format!("{text}\n  ({hidden} library name{} mounted, moved or unmounted)", if hidden == 1 { "" } else { "s" }) } else { text }
}

fn kind_of(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Type(_) => "type",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

/// Run one `shadow lib` subcommand and return what it would print.
pub async fn lib_tool(ws: &mut Workspace, a: LibArgs<'_>) -> R<String> {
    if let Some(action @ ("diff" | "upgrade")) = a.action {
        return move_libraries(ws, a, action).await;
    }
    let registry = open_registry(ws)?;
    let branch = a.branch;
    let (arg, version) = match (a.action, a.name) {
        (Some("add" | "show"), Some(name)) => at_version(name, a.version).map(|(n, v)| (Some(n), v)).map_err(|e| usage(&e))?,
        _ => (a.name, a.version),
    };
    let registry = registry_for(ws, registry, a.action, arg).await?;
    let identity = ws.identity.clone();
    let cb = &mut ws.envs.cb;
    match a.action {
        None | Some("ls") => {
            let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
            cb.load_ns(&ns).await?;
            let pins = libs_of(&ns, cb);
            if pins.is_empty() {
                return Ok("no libraries pinned. Add one with `shadow lib add <owner/name>`, or the standard library with `shadow lib add std`.".into());
            }
            Ok(pins
                .iter()
                .map(|(alias, p)| {
                    format!(
                        "{} {} {}  {} names, may perform {{{}}}, {}",
                        shadow_tools::nav::pad_end(alias, 12),
                        p.name,
                        p.version,
                        p.exports.len(),
                        p.allow.join(", "),
                        publisher_text(&p.publisher, &p.version, p.human)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"))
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
                    alias: a.alias,
                    allow: a.allow.unwrap_or_default(),
                    require_human: false,
                },
            )
            .await;
            let r = match r {
                Ok(r) => r,
                Err(e) => {
                    let alias = a.alias.map_or_else(|| default_alias(arg), str::to_string);
                    let homes = reg.map(|r| (alias.clone(), r.clone())).into_iter().collect();
                    return Err(refused(ws, branch, &[Asked { alias: &alias, name: arg, version }], homes, e).await);
                }
            };
            let v = &r.verified;
            Ok([
                format!(
                    "added {}: {} {} ({}), {}",
                    r.alias,
                    v.release.name(),
                    v.release.version(),
                    short_hash(&v.hash),
                    publisher_text(&v.publisher, v.release.version(), v.human)
                ),
                format!("  {} names under {}.*, every definition re-checked here; performs {{{}}}", v.release.exports().len(), r.alias, v.footprint.join(", ")),
                r.also.iter().map(|a| format!("{a}\n")).collect::<String>() + &format_edit_short(&r.edit) + &warning_text(&r.edit.warnings, None),
            ]
            .join("\n"))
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
            let deps = v.release.deps();
            let mut lines = vec![
                format!(
                    "{} {}  release {}{}",
                    v.release.name(),
                    v.release.version(),
                    short_hash(&v.hash),
                    if pin.is_some() { format!(", pinned here as {arg}") } else { String::new() }
                ),
                format!("  {}", publisher_text(&v.publisher, v.release.version(), v.human)),
                format!(
                    "  performs {{{}}}{}",
                    v.footprint.join(", "),
                    pin.as_ref().map(|p| format!("; this codebase allows {{{}}}", p.allow.join(", "))).unwrap_or_default()
                ),
            ];
            if !deps.is_empty() {
                lines.push(format!("  depends on {}", deps.iter().map(|(al, (n, ver, _))| format!("{n} {ver} (as {al})")).collect::<Vec<_>>().join(", ")));
            }
            if !versions.is_empty() {
                lines.push(format!("  versions: {}", versions.join(", ")));
            }
            lines.push(String::new());
            for (n, h) in exports.iter() {
                let d = cb.def(h);
                let sig = match &*d {
                    Def::Fn(t) | Def::Test(t) => print_sig(t, &naming.of(cb, n)),
                    _ => String::new(),
                };
                let prefix = if pin.is_some() { format!("{arg}.") } else { String::new() };
                let tail = if !sig.is_empty() {
                    format!(" : {sig}")
                } else if kind_of(&d) == "type" {
                    "  (type)".into()
                } else {
                    String::new()
                };
                lines.push(format!("  {prefix}{n}{tail}"));
            }
            Ok(lines.join("\n"))
        }
        Some("remove") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib remove` needs the alias of a pinned library")) };
            let r = remove_library(cb, branch, &identity, arg).await?;
            Ok(format!("removed {arg}\n{}", format_edit_short(&r)))
        }
        Some("test") => {
            let Some(arg) = arg else { return Err(usage("`shadow lib test` needs the alias of a pinned library")) };
            let (its, tests) = library_tests(cb, branch, arg).await?;
            let only: NsMap = tests.into_iter().collect();
            let mut results = ws.envs.run_tests(&only).await?;
            ws.envs.say_why(&its, &mut results).await;
            Ok(Tested { tests: results, ..Tested::default() }.library(&Look::default(), arg))
        }
        Some("verify") => {
            let rows = verify_pins(cb, branch).await?;
            if rows.is_empty() {
                return Ok("no libraries pinned".into());
            }
            Ok(rows
                .iter()
                .map(|r| {
                    let tail =
                        if r.ok { format!(", performs {{{}}}", r.footprint.join(", ")) } else { format!(": {}", r.error.as_deref().unwrap_or_default()) };
                    format!("{} {}: {} {}{tail}", if r.ok { "ok  " } else { "FAIL" }, r.alias, r.name, r.version)
                })
                .collect::<Vec<_>>()
                .join("\n"))
        }
        // The tool never passes a version as a second word, so publishing is always refused here:
        // it is a person's step, signed on their machine.
        Some("publish") => Err(usage("`shadow lib publish` needs a name and a version: shadow lib publish acme/text 1.0.0")),
        Some("search") => {
            let reg = require_registry(registry.as_ref(), "search")?;
            let q = arg.unwrap_or_default().to_lowercase();
            let mut rows = vec![];
            for n in reg.names().await? {
                if !q.is_empty() && !n.to_lowercase().contains(&q) {
                    continue;
                }
                let vs = reg.versions(&n).await?;
                let k = vs.len();
                rows.push(format!("{n} {}  ({k} version{})", vs.last().map(String::as_str).unwrap_or("(no versions)"), if k == 1 { "" } else { "s" }));
            }
            Ok(if rows.is_empty() {
                format!("nothing in {}{}", reg.r#where, if q.is_empty() { String::new() } else { format!(" matches \"{q}\"") })
            } else {
                rows.join("\n")
            })
        }
        Some(other) => Err(usage(&format!("unknown `shadow lib` command `{other}`"))),
    }
}
