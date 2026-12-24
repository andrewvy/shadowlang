//! MCP server (stdio, JSON-RPC 2.0, newline-delimited) so agents work through the same graph
//! operations as the CLI: query, view, patch, test, check and request promotion (AG-1). Agents
//! never hold human keys, so effect widening on a strict environment always stops at the
//! approval gate. Tool names, schemas, descriptions, result text and the JSON-RPC framing are
//! pinned byte for byte by the reference sessions in rust/corpus/cli/.

mod format;
mod libtool;

pub use format::format_edit;
pub use libtool::open_registry;

use regex::Regex;
use serde_json::{Map, Value, json};
use shadow_codebase::{EditRequest, NsMap};
use shadow_core::ast::{Def, Type};
use shadow_core::error::{Help, ShadowError};
use shadow_core::short_hash;
use shadow_core::text::plain;
use shadow_deploy::Keyring;
use shadow_deploy::branches::check_name;
use shadow_deploy::comments::{self, About, Comment};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::look::Look;
use shadow_deploy::requests;
use shadow_deploy::review::failed_tests;
use shadow_deploy::tables::{self, Done};
use shadow_deploy::util::{count, iso_now};
use shadow_deploy::waiting::Waiting;
use shadow_lang::diagnostics::{RenderOpts, diagnostic_json, explain, explain_index, render_all, render_warnings};
use shadow_lang::lint::LintConfig;
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use shadow_tools::folder::{branch_for, branch_now};
use shadow_tools::requestview::{self, Reader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub type R<T> = Result<T, Box<ShadowError>>;

/// Answers the token that `shadow hub login` keeps for a Hub URL and kind ("r" for a registry).
pub type HubToken = fn(&str, &str) -> Option<String>;

/// What the server works on: the fields of shadow-cli's `Workspace` it needs.
pub struct Workspace {
    pub root: PathBuf,
    /// The environments, and through them the codebase (`envs.cb`) and keys.
    pub envs: Environments,
    pub identity: String,
    /// The Hub, when the store is one (for approval links).
    pub hub: Option<Arc<HttpStore>>,
    /// config.json as read when the workspace was opened (for "registry").
    pub config: Map<String, Value>,
    pub hub_token: Option<HubToken>,
}

fn err(code: &str, message: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple(code, message))
}

pub fn read_config(root: &Path) -> Map<String, Value> {
    std::fs::read_to_string(root.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

/// Open a workspace as shadow-cli's open_workspace does, without its `shadow hub login`
/// accounts: the store from SHADOW_STORE or "store" in config.json (a Hub URL, with
/// SHADOW_STORE_TOKEN or `store-token`; or a bucket), else the folder `root/store`.
/// The CLI opens its own workspace and passes the fields in; this is for tests and other tools.
pub fn open_local(root: PathBuf, identity: Option<&str>) -> R<Workspace> {
    let url = env_var("SHADOW_STORE").or_else(|| read_config(&root).get("store").and_then(Value::as_str).map(str::to_string));
    let token = env_var("SHADOW_STORE_TOKEN")
        .or_else(|| std::fs::read_to_string(root.join("store-token")).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()));
    open_at(root, identity, url.as_deref(), token)
}

/// Open a workspace whose store is `store` (a Hub URL or a bucket address; None: `root/store`).
pub fn open_at(root: PathBuf, identity: Option<&str>, store: Option<&str>, token: Option<String>) -> R<Workspace> {
    let config = read_config(&root);
    let cfg = |k: &str| config.get(k).and_then(Value::as_str).map(str::to_string);
    let (store, hub): (Arc<dyn ObjectStore>, Option<Arc<HttpStore>>) = match store {
        None => {
            let dir = root.join("store");
            (shadow_store::packed::packed(Arc::new(DirStore::open(&dir).map_err(|e| err("store", format!("{}: {e}", dir.display())))?)), None)
        }
        Some(u) if shadow_store::bucket::is_bucket_url(u) => {
            let vars: std::collections::HashMap<String, String> = std::env::vars().collect();
            (shadow_store::packed::packed(Arc::new(shadow_store::bucket::open_bucket(u, &vars).map_err(|e| err("store", e.to_string()))?)), None)
        }
        Some(u) => {
            let h = Arc::new(HttpStore::new(u, token, env_var("SHADOW_ALLOW_HTTP").as_deref() == Some("1")).map_err(|e| err("config", e.to_string()))?);
            // Packs when the Hub offers them (docs/storage.md), loose objects otherwise.
            (shadow_store::packed::packed(h.clone()), Some(h))
        }
    };
    let mut cb = shadow_codebase::Codebase::new(store.clone());
    cb.check_pins_with(shadow_libs::wrong_pins);
    let keys = Keyring::new(root.join("keys"), store)?;
    let identity = identity.map(str::to_string).or_else(|| env_var("SHADOW_AS")).or_else(|| cfg("identity")).unwrap_or_else(|| "human:local".into());
    // Behind a Hub, environment changes are one call each, made next to the bucket.
    let remote: Option<Arc<dyn shadow_deploy::env::RemoteEnvs>> = match &hub {
        Some(h) if env_var("SHADOW_LOCAL_PROMOTE").as_deref() != Some("1") => Some(h.clone()),
        _ => None,
    };
    let opts = EnvOptions {
        trust_root: env_var("SHADOW_TRUST_ROOT").or_else(|| cfg("trustRoot")),
        hub_key: env_var("SHADOW_HUB_KEY").or_else(|| cfg("hubKey")).map(Some),
        remote,
        ..Default::default()
    };
    Ok(Workspace { root, envs: Environments::new(cb, keys, opts), identity, hub, config, hub_token: None })
}

// ---------- tools ----------

/// A tool as `tools/list` shows it.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

fn str_(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn branch_() -> Value {
    str_("branch, default the one that the project's folder is on")
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "shadow_ls",
            description: "List every definition on a branch with its hash, kind and type signature. Each pinned library is one `lib` row; shadow_lib show <alias> lists its names (or pass all=true).",
            input_schema: json!({ "type": "object", "properties": { "branch": branch_(), "all": { "type": "boolean", "description": "include every library's mounted names" } } }),
        },
        Tool {
            name: "shadow_view",
            description: "Show definitions as Shadowlang source. Names are resolved at view time.",
            input_schema: json!({ "type": "object", "properties": { "names": { "type": "array", "items": { "type": "string" } }, "branch": str_("branch") }, "required": ["names"] }),
        },
        Tool {
            name: "shadow_doc",
            description: "Read the docs for a name: a definition (its `///` doc, its fields' and variants' docs, signature and effects), a namespace page (`doc List`, with every name under it and its one-line summary), a pinned library by its alias (`ui`: its README, guides in reading order such as `ui.getting-started`, and exports with summaries; start here to integrate a library), a guide, a built-in, an effect, an error code, or a topic of the language's guide in a few words (`migrations`, `sign in with a cookie`). With no name: the codebase's README and guides. `stale: true` means the code changed after the doc was written. To write docs, put `///` lines above a definition in shadow_edit's source; a doc-only edit changes no hash and needs no promote. Links are written [Name] and are checked.",
            input_schema: json!({ "type": "object", "properties": { "name": str_("a definition, namespace, library alias, guide, built-in, effect, error code or guide topic; leave out for the README"), "branch": branch_() }, "required": [] }),
        },
        Tool {
            name: "shadow_query",
            description: "Graph queries instead of grep. kind: callers (who uses this), deps (what this uses), signature, pack (the definition plus its dependency closure as text, within a character budget).",
            input_schema: json!({
                "type": "object",
                "properties": { "kind": { "type": "string", "enum": ["callers", "deps", "signature", "pack"] }, "name": str_("definition name"), "branch": str_("branch"), "budget": { "type": "number" } },
                "required": ["kind", "name"],
            }),
        },
        Tool {
            name: "shadow_find",
            description: "Find definitions. query is a name (\"notes.add\", fuzzy), a type (\": Text -> Option<Note>\", parameters in any order, lowercase letters are type variables, \"/ {Db}\" limits effects), an effect (\"!Net\": who performs it and through what), or a route (\"GET /links/42\": which handler serves it in each environment and what it reaches).",
            input_schema: json!({ "type": "object", "properties": { "query": str_("the query"), "branch": branch_(), "env": str_("environment, for route queries") }, "required": ["query"] }),
        },
        Tool {
            name: "shadow_edit",
            description: "Submit a patch. `source` holds whole definitions (fn, type, test); each one is added, or replaces the definition with that name. Pass `base` (the namespace hash you read) so stale edits are caught: they auto-rebase if nothing you touched changed, otherwise they are rejected with the conflicting names. Dependents are re-hashed automatically; ones that no longer typecheck come back as todos.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "source": str_("Shadowlang definitions"),
                    "intent": str_("why this change is being made; stored with the patch"),
                    "branch": branch_(),
                    "base": str_("namespace hash this edit was built against"),
                    "renames": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } },
                    "deletes": { "type": "array", "items": { "type": "string" } },
                },
                "required": ["intent"],
            }),
        },
        Tool {
            name: "shadow_fix",
            description: "Apply the suggested fixes that are safe to apply to some source, re-checking after each round, without patching anything. Returns the fixed source, what was applied and what is left. Only fixes marked \"machine\" by default; maybe=true adds likely ones, holes=true ones that leave a typed hole. Then send the fixed source with shadow_edit.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "source": str_("Shadowlang definitions"),
                    "branch": branch_(),
                    "maybe": { "type": "boolean", "description": "also apply fixes marked maybe" },
                    "holes": { "type": "boolean", "description": "also apply fixes that insert a typed hole" },
                },
                "required": ["source"],
            }),
        },
        Tool {
            name: "shadow_lib",
            description: "Libraries (shared code pinned by hash). action: ls (pinned libraries), show <name> (exports with types, publisher, effects), search [name], add <owner/name|std> (installs and re-checks every definition; a library may only perform the effects in `allow`), diff <alias>.. (what an upgrade changes), upgrade <alias>.. (one patch; callers move, to-dos for what breaks; name several, as in \"css ui\", where they share a type), remove <alias>, test <alias>, verify. A library's names are used as alias.name (std.List.take) and cannot be edited. Publishing is a person's step: `shadow lib publish` on their machine.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["ls", "show", "search", "add", "diff", "upgrade", "remove", "test", "verify"] },
                    "name": str_("library name (acme/text, std) or the alias it is pinned under; for a version other than the latest, css@0.3.0"),
                    "version": str_("version to install or upgrade to (default: latest)"),
                    "alias": str_("for add: the alias to mount it under (default: the last part of the name)"),
                    "allow": { "type": "array", "items": { "type": "string" }, "description": "effects the library may perform, such as Log or Http<https://api.example.com>" },
                    "branch": branch_(),
                },
                "required": ["action"],
            }),
        },
        Tool {
            name: "shadow_lint",
            description: "Lint warnings: code that checks but is probably not what you meant (unused names and effects, unreachable arms, comparisons with true, ...). With `source`, lints that source as a dry run of shadow_edit, with exact fixes; without it, lints every definition on the branch. Levels (allow/warn/deny) come from the workspace; shadow_explain <lint> gives the long form.",
            input_schema: json!({ "type": "object", "properties": { "source": str_("Shadowlang definitions (optional)"), "branch": branch_() } }),
        },
        Tool {
            name: "shadow_run",
            description: "Evaluate a definition with test handlers (in-memory Db, fixed clock, Http.send answering what it would have sent). A Request argument is \"GET /path?x=1\" or {method, path, headers, body}.",
            input_schema: json!({ "type": "object", "properties": { "name": str_("definition"), "args": { "type": "array" }, "branch": str_("branch") }, "required": ["name"] }),
        },
        Tool {
            name: "shadow_test",
            description: "Run the tests on a branch: says which ones fail and why, and how many pass. Results are cached by test hash, which covers the test's whole dependency closure.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "names": { "type": "array", "items": { "type": "string" }, "description": "only the tests with one of these in their name, and those that use a definition with that name (optional)" },
                    "branch": str_("branch"),
                },
            }),
        },
        Tool {
            name: "shadow_fork",
            description: "Fork a branch for isolated work, in constant time.",
            input_schema: json!({ "type": "object", "properties": { "from": str_("source branch"), "to": str_("new branch name") }, "required": ["from", "to"] }),
        },
        Tool {
            name: "shadow_check",
            description: "Gather promotion evidence for an environment without moving it: tests, effect delta, and reachable holes.",
            input_schema: json!({ "type": "object", "properties": { "env": str_("environment"), "branch": str_("branch to evaluate, default main; for dev, the one that the project's folder is on") }, "required": ["env"] }),
        },
        Tool {
            name: "shadow_requests",
            description: "What waits for someone: branches offered for merging, changes to strict environments and changes to who approves what, with who approved so far and who asked for changes. With `request`, one of them: what it changes, what people said about it (comments name the definition and line they are on), its checks and how to go on.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "env": str_("only what waits for this environment (optional)"),
                    "request": str_("the id of one of them, to read it"),
                    "names": { "type": "array", "items": { "type": "string" }, "description": "with the number of a merge request: the diffs of these definitions alone" },
                },
            }),
        },
        Tool {
            name: "shadow_explain",
            description: "The long form of an error code (such as S0302) or a lint (such as unused_variable): what it means, a failing example, and the fix. Without a code, lists every code and lint.",
            input_schema: json!({ "type": "object", "properties": { "code": str_("error code, such as S0302, or a lint name") } }),
        },
        Tool {
            name: "shadow_request_merge",
            description: "Offer the changes of a branch for merging into another. A branch such as main can take what an agent wrote only this way: shadow_fork a branch of your own, shadow_edit there, then call this with it. You get a request to pass on, with its checks. Call this again with the branch after more edits, which offers those too: do that when a person asked for changes. Once it can merge, call this with its number to merge it.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "branch": str_("the branch whose changes to offer"),
                    "into": str_("the branch they go into, default main"),
                    "title": str_("what they do, in a line; one change alone has its own message as the title"),
                    "description": str_("what a reviewer should know, such as why, and what to look at; for a request that is open already, what is different now"),
                    "request": str_("the number of a request to merge, and nothing else"),
                },
            }),
        },
        Tool {
            name: "shadow_request_promotion",
            description: "Ask to promote a branch to an environment. On a strict environment a human must approve with their own security key or passkey: you get a pending request to pass on, then call this again with its id to finish once they approved.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "env": str_("environment"),
                    "branch": str_("branch, default main; for dev, the one that the project's folder is on"),
                    "grant": { "type": "array", "items": { "type": "string" }, "description": "effects the environment should allow too, because this version needs them, such as [\"Clock\", \"Net<https://api.example.com>\"]. Only on a strict environment, where the human approves them with the version" },
                    "oneWay": { "type": "boolean", "description": "accept a table change the served version could not read back" },
                    "request": str_("a request that was approved, to finish it: with env, and nothing else"),
                },
                "required": ["env"],
            }),
        },
    ]
}

/// How a tool call failed: a ShadowError (rendered with its fields), or anything else, shown as
/// JavaScript's `String(e)` would show it.
#[derive(Debug)]
pub enum ToolError {
    Shadow(Box<ShadowError>),
    Other(String),
}

impl From<Box<ShadowError>> for ToolError {
    fn from(e: Box<ShadowError>) -> ToolError {
        ToolError::Shadow(e)
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Shadow(e) => write!(f, "{}", e.message()),
            ToolError::Other(s) => write!(f, "{s}"),
        }
    }
}

type TR<T> = Result<T, ToolError>;

/// `String(v)` in JavaScript, for values interpolated into text.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_number(n),
        Some(Value::Array(a)) => a.iter().map(|x| if x.is_null() { String::new() } else { js_string(Some(x)) }).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

fn js_number(n: &serde_json::Number) -> String {
    if n.is_f64() {
        let f = n.as_f64().unwrap_or(0.0);
        if f.fract() == 0.0 && f.abs() < 1e21 {
            return format!("{}", f as i64);
        }
    }
    n.to_string()
}

/// JavaScript truthiness of an argument.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `a.k ?? undefined` as text: None when absent or null.
fn opt(a: &Map<String, Value>, k: &str) -> Option<String> {
    match a.get(k) {
        None | Some(Value::Null) => None,
        v => Some(js_string(v)),
    }
}

/// A required argument as text (JavaScript would interpolate a missing one as "undefined").
fn need(a: &Map<String, Value>, k: &str) -> String {
    js_string(a.get(k).filter(|v| !v.is_null()))
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|xs| xs.iter().map(|x| js_string(Some(x))).collect()).unwrap_or_default()
}

static MORE_INFO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\nFor more information[\s\S]*$").expect("a regex"));

fn strip_more(s: &str) -> String {
    MORE_INFO.replace(s, "").to_string()
}

/// The workspace's lint levels, read again on every call.
fn lints(ws: &Workspace) -> LintConfig {
    read_config(&ws.root).get("lints").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

fn agent(ws: &Workspace) -> String {
    if ws.identity.starts_with("agent:") { ws.identity.clone() } else { "agent:mcp".into() }
}

/// The branch that a call names.
fn named_branch(a: &Map<String, Value>) -> Option<String> {
    opt(a, "branch").filter(|b| !b.is_empty())
}

/// The branch that a call is about: without a name, the one that the project's folder is on now.
fn branch_of(ws: &Workspace, a: &Map<String, Value>) -> String {
    named_branch(a).unwrap_or_else(|| branch_now(&ws.root))
}

/// The branch that a call has for an environment.
fn branch_to(ws: &Workspace, a: &Map<String, Value>, env: &str) -> String {
    named_branch(a).unwrap_or_else(|| branch_for(&ws.root, env))
}

async fn ns_of(ws: &mut Workspace, branch: &str) -> R<NsMap> {
    let h = ws.envs.cb.ns_hash_of(branch).await?;
    ws.envs.cb.get_ns(&h).await
}

/// The same, for a tool that reads no more of it than these names.
async fn to_read(ws: &mut Workspace, branch: &str, names: &[String]) -> R<NsMap> {
    let h = ws.envs.cb.ns_hash_of(branch).await?;
    let ns = ws.envs.cb.get_ns(&h).await?;
    ws.envs.cb.load_to_read(&h, &ns, names).await?;
    Ok(ns)
}

/// Warnings as text, each followed by its exact edits as JSON when it has some.
fn warning_text(ws_: &[Value], source: Option<&str>) -> String {
    if ws_.is_empty() {
        return String::new();
    }
    let ro = RenderOpts { source, file: Some("source"), ..Default::default() };
    let compact: Vec<Value> = ws_
        .iter()
        .map(|w| {
            let mut o = Map::new();
            for k in ["lint", "def", "message", "span", "help"] {
                if let Some(v) = w.get(k) {
                    o.insert(k.into(), v.clone());
                }
            }
            Value::Object(o)
        })
        .collect();
    format!(
        "\n\n{}\n\nwarnings as JSON (help[].edits are exact; applicability \"machine\" is safe to apply as is):\n{}",
        render_warnings(ws_, &ro, None),
        serde_json::to_string(&compact).unwrap_or_default()
    )
}

fn with_source(source: &str) -> impl FnOnce(Box<ShadowError>) -> Box<ShadowError> + '_ {
    move |mut e| {
        e.source = Some(source.to_string());
        e.file = Some("source".into());
        e
    }
}

/// A Request argument: text ("GET /path?x=1" or JSON) or an object {method, path, headers, params, body}.
fn request_from_arg(a: &Value) -> R<shadow_runtime::Value> {
    match a {
        Value::String(s) => {
            let t = s.trim();
            if t.starts_with('{') {
                let o: Value = serde_json::from_str(t).map_err(|e| err("usage", format!("a Request argument is not valid JSON: {e}")))?;
                return request_from_arg(&o);
            }
            static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Za-z]+)\s+(\S+)(?:\s+([\s\S]*))?$").expect("a regex"));
            let m = RE.captures(t).ok_or_else(|| {
                err("usage", format!("a Request argument looks like \"GET /path?x=1\" or {{\"method\":\"POST\",\"path\":\"/x\",\"body\":\"...\"}}, got '{s}'"))
            })?;
            Ok(shadow_runtime::http::make_request(&m[1], &m[2], m.get(3).map_or("", |x| x.as_str()), vec![], vec![]))
        }
        Value::Object(o) => {
            let st = |v: Option<&Value>, what: &str| -> R<String> {
                match v {
                    None => Ok(String::new()),
                    Some(Value::String(s)) => Ok(s.clone()),
                    _ => Err(err("usage", format!("Request {what} must be text"))),
                }
            };
            let mut headers = vec![];
            for (k, v) in o.get("headers").and_then(Value::as_object).into_iter().flatten() {
                headers.push((k.to_lowercase(), st(Some(v), &format!("header {k}"))?));
            }
            let mut params = vec![];
            for (k, v) in o.get("params").and_then(Value::as_object).into_iter().flatten() {
                params.push((k.clone(), st(Some(v), &format!("param {k}"))?));
            }
            let method = st(o.get("method"), "method")?;
            let path = st(o.get("path"), "path")?;
            let body = st(o.get("body"), "body")?;
            Ok(shadow_runtime::http::make_request(
                if method.is_empty() { "GET" } else { &method },
                if path.is_empty() { "/" } else { &path },
                &body,
                headers,
                params,
            ))
        }
        _ => Err(err("usage", "a Request argument must be text or an object")),
    }
}

/// Run one tool. `Ok(None)` when there is no tool by that name.
pub async fn call_tool(ws: &mut Workspace, name: &str, a: &Map<String, Value>) -> Option<TR<String>> {
    let r = match name {
        "shadow_ls" => shadow_ls(ws, a).await,
        "shadow_view" => shadow_view(ws, a).await,
        "shadow_query" => shadow_query(ws, a).await,
        "shadow_find" => shadow_find(ws, a).await,
        "shadow_doc" => shadow_doc(ws, a).await,
        "shadow_edit" => shadow_edit(ws, a).await,
        "shadow_fix" => shadow_fix(ws, a).await,
        "shadow_lib" => shadow_lib(ws, a).await,
        "shadow_lint" => shadow_lint(ws, a).await,
        "shadow_run" => shadow_run(ws, a).await,
        "shadow_test" => shadow_test(ws, a).await,
        "shadow_fork" => shadow_fork(ws, a).await,
        "shadow_check" => shadow_check(ws, a).await,
        "shadow_requests" => shadow_requests(ws, a).await,
        "shadow_explain" => Ok(shadow_explain(a)),
        "shadow_request_merge" => shadow_request_merge(ws, a).await,
        "shadow_request_promotion" => shadow_request_promotion(ws, a).await,
        _ => return None,
    };
    Some(r)
}

async fn shadow_ls(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let branch = branch_of(ws, a);
    let cb = &mut ws.envs.cb;
    let hash = cb.ns_hash_of(&branch).await?;
    let ns = cb.get_ns(&hash).await?;
    let every = cb.ls(&ns).await?;
    let aliases: Vec<String> = every.iter().filter(|r| r.kind == "lib").map(|r| format!("{}.", r.name)).collect();
    let rows: Vec<_> = if truthy(a.get("all")) { every } else { every.into_iter().filter(|r| !aliases.iter().any(|al| r.name.starts_with(al))).collect() };
    let lines: Vec<String> = rows
        .iter()
        .map(|r| format!("{} {} {}{}", short_hash(&r.hash), r.kind, r.name, if r.sig.is_empty() { String::new() } else { format!(" : {}", r.sig) }))
        .collect();
    Ok(format!("namespace {hash}\n{}", lines.join("\n")))
}

async fn shadow_view(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let branch = branch_of(ws, a);
    let names = match a.get("names") {
        Some(Value::Array(xs)) => xs.iter().map(|x| js_string(Some(x))).collect::<Vec<_>>(),
        Some(Value::String(s)) => s.chars().map(String::from).collect(),
        _ => return Err(ToolError::Other("TypeError: a.names is not iterable".into())),
    };
    let ns = to_read(ws, &branch, &names).await?;
    let map = ws.envs.cb.doc_map(&branch).await?;
    let mut out = vec![];
    for n in &names {
        out.push(ws.envs.cb.view_with_docs(&ns, &map, n).await?);
    }
    Ok(out.join("\n\n"))
}

async fn shadow_doc(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let branch = branch_of(ws, a);
    let ns = ns_of(ws, &branch).await?;
    let map = ws.envs.cb.doc_map(&branch).await?;
    let name = opt(a, "name").unwrap_or_default();
    match shadow_tools::docview::doc_view(&mut ws.envs, &ns, &map, &name).await {
        Ok(v) => {
            let more = v.in_guide().map(|n| format!("\n\nMore in the language's guide: `guide {n}`")).unwrap_or_default();
            Ok(v.markdown(&|_| None) + &more)
        }
        Err(e) => shadow_tools::guide::instead(&name).map(|(text, _)| format!("From the guide:\n\n{text}")).ok_or_else(|| e.into()),
    }
}

async fn shadow_query(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let name = need(a, "name");
    let ns = to_read(ws, &branch_of(ws, a), std::slice::from_ref(&name)).await?;
    let cb = &mut ws.envs.cb;
    let none = |v: Vec<String>| if v.is_empty() { "(none)".to_string() } else { v.join("\n") };
    Ok(match a.get("kind").and_then(Value::as_str) {
        Some("callers") => none(cb.callers(&ns, &name).await?),
        Some("deps") => none(cb.deps(&ns, &name).await?),
        Some("signature") => cb.signature(&ns, &name).await?,
        _ => {
            let budget = match a.get("budget") {
                None | Some(Value::Null) => 6000,
                Some(v) => v.as_f64().map(|f| f.max(0.0) as usize).unwrap_or(0),
            };
            cb.context_pack(&ns, &name, budget).await?
        }
    })
}

async fn shadow_find(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    use shadow_tools::nav::{Navigator, Query, parse_query, route_status};
    let query = need(a, "query");
    let branch = branch_of(ws, a);
    let mut nav = Navigator::new(&mut ws.envs);
    let q = parse_query(&query);
    if let Query::Route { method, path } = &q {
        let hits = nav.find_route(method.as_deref(), path, opt(a, "env").as_deref(), &branch).await?;
        let text = hits
            .iter()
            .map(|h| {
                let reaches = if h.near { String::new() } else { format!("; reaches {}", h.reaches.join(", ")) };
                format!("{} {} -> {} ({}){reaches}", h.env, h.route, h.name, route_status(h))
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(if text.is_empty() { "(no route matches)".into() } else { text });
    }
    let (_, ns) = nav.ns(&branch).await?;
    let cb = &nav.envs.cb;
    let hits = match q {
        Query::Type(t) => Navigator::find_by_type(cb, &ns, &t, 50)?,
        Query::Effect(e) => Navigator::find_by_effect(cb, &ns, &e)?,
        Query::Name(n) => Navigator::find_by_name(cb, &ns, &n, 50),
        Query::Route { .. } => unreachable!("handled above"),
    };
    let text = hits
        .iter()
        .map(|h| {
            format!(
                "{} {} : {}{}",
                h.hash.as_deref().map(short_hash).unwrap_or_else(|| "builtin".into()),
                h.name,
                h.sig,
                h.why.as_ref().filter(|w| !w.is_empty()).map(|w| format!(" ({w})")).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(if text.is_empty() { "(nothing found)".into() } else { text })
}

async fn shadow_edit(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let source = opt(a, "source");
    let renames = match a.get("renames") {
        Some(Value::Array(xs)) => xs
            .iter()
            .map(|p| {
                let p = p.as_array().cloned().unwrap_or_default();
                (js_string(p.first()), js_string(p.get(1)))
            })
            .collect(),
        _ => vec![],
    };
    let req = EditRequest {
        source: source.clone(),
        renames,
        deletes: strings(a.get("deletes")),
        intent: need(a, "intent"),
        base: opt(a, "base"),
        author: agent(ws),
        lints: Some(lints(ws)),
        ..Default::default()
    };
    let branch = branch_of(ws, a);
    let r = match ws.envs.cb.edit(&branch, &req).await {
        Ok(r) => r,
        Err(mut e) if e.code == "guard" && ws.envs.trust().await?.is_some_and(|t| t.branch_rule(&branch).is_some()) => {
            e.help.push(Help::msg(format!(
                "work on a branch of your own: shadow_fork from {branch}, shadow_edit with that branch, then shadow_request_merge with it"
            )));
            return Err(e.into());
        }
        // Keep the source so the error can quote the lines it points at.
        Err(e) => {
            return Err(match &source {
                Some(s) if !s.is_empty() => with_source(s)(e),
                _ => e,
            }
            .into());
        }
    };
    Ok(format!("{}\n{branch} is now {}{}", format_edit(&r), r.result, warning_text(&r.warnings, source.as_deref())))
}

async fn shadow_fix(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    use shadow_codebase::fix::FixOptions;
    let ns = ns_of(ws, &branch_of(ws, a)).await?;
    let source = need(a, "source");
    let opts = FixOptions { maybe: truthy(a.get("maybe")), holes: truthy(a.get("holes")), lints: Some(lints(ws)) };
    let r = ws.envs.cb.fix_source(&ns, &source, &opts).await?;
    let ro = RenderOpts { source: Some(&r.source), file: Some("source"), ..Default::default() };
    let left: Vec<String> = r.remaining.iter().map(|d| strip_more(&render_all(d, &ro))).collect();
    let mut lines = vec![format!("{} fix(es) applied{}", r.applied.len(), if r.checks { "; the source checks" } else { "; the source does not check yet" })];
    for x in &r.applied {
        lines.push(format!(
            "  - [{}] {}{}",
            x.id.as_deref().unwrap_or("undefined"),
            x.message,
            x.def.as_ref().filter(|d| !d.is_empty()).map(|d| format!(" (in {d})")).unwrap_or_default()
        ));
    }
    lines.push(String::new());
    lines.push("fixed source:".into());
    lines.push(r.source.clone());
    if !left.is_empty() {
        lines.push(String::new());
        lines.push(format!("left ({}):", r.remaining.len()));
        lines.extend(left);
    }
    Ok(lines.join("\n"))
}

async fn shadow_lib(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let action = opt(a, "action");
    let name = opt(a, "name").filter(|n| !n.is_empty());
    let version = opt(a, "version");
    let alias = opt(a, "alias");
    let branch = branch_of(ws, a);
    let allow = match a.get("allow") {
        Some(Value::Array(_)) => Some(strings(a.get("allow"))),
        _ => None,
    };
    let args =
        libtool::LibArgs { action: action.as_deref(), name: name.as_deref(), version: version.as_deref(), alias: alias.as_deref(), allow, branch: &branch };
    Ok(libtool::lib_tool(ws, args).await?)
}

async fn shadow_lint(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let source = opt(a, "source").filter(|s| !s.is_empty());
    let ns = ns_of(ws, &branch_of(ws, a)).await?;
    let cfg = lints(ws);
    if let Some(source) = source {
        let req = EditRequest { source: Some(source.clone()), author: agent(ws), intent: "lint".into(), lints: Some(cfg), ..Default::default() };
        let (warnings, denied): (Vec<Value>, Vec<Value>) = match ws.envs.cb.compute_edit(&ns, &req).await {
            Ok(r) => (r.warnings, vec![]),
            Err(e) if truthy(e.detail.get("lintDenied")) => {
                let list = |k: &str| e.detail.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                (list("warnings"), list("errors"))
            }
            Err(e) => return Err(with_source(&source)(e).into()),
        };
        let ro = RenderOpts { source: Some(&source), file: Some("source"), ..Default::default() };
        let mut parts: Vec<String> = denied.iter().map(|d| strip_more(&render_all(d, &ro))).collect();
        if parts.is_empty() && warnings.is_empty() {
            return Ok("no warnings".into());
        }
        if !denied.is_empty() {
            parts.push(format!(
                "{} set to deny: shadow_edit will refuse this source until {} fixed",
                count(denied.len(), "lint error"),
                if denied.len() == 1 { "it is" } else { "they are" }
            ));
        }
        return Ok(parts.join("\n\n") + &warning_text(&warnings, Some(&source)));
    }
    let r = ws.envs.cb.lint_namespace(&ns, &cfg).await?;
    if r.denied.is_empty() && r.warnings.is_empty() {
        return Ok("no warnings".into());
    }
    let ro = RenderOpts::default();
    let all: Vec<String> = r.denied.iter().chain(r.warnings.iter()).map(|d| strip_more(&render_all(d, &ro))).collect();
    Ok(format!("{}\n\n{} error(s), {} warning(s)", all.join("\n\n"), r.denied.len(), r.warnings.len()))
}

async fn shadow_run(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let ns = ns_of(ws, &branch_of(ws, a)).await?;
    let cb = &mut ws.envs.cb;
    let (name, hash) = cb.lookup(&ns, &need(a, "name")).await?;
    let def = cb.get_def(&hash).await?;
    let raw: Vec<Value> = a.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
    let (params, fuel): (Vec<Type>, _) = match &*def {
        Def::Fn(t) | Def::Test(t) => match &t.sig {
            Type::Fn { params, .. } => (params.clone(), Some(shadow_runtime::eval::fuel_by_hand(&t.sig))),
            _ => (vec![], None),
        },
        _ => (vec![], None),
    };
    let mut args = vec![];
    for (i, x) in raw.iter().enumerate() {
        args.push(match params.get(i) {
            Some(Type::Request) => request_from_arg(x)?,
            _ => shadow_runtime::from_json(x).map_err(|e| err("usage", e))?,
        });
    }
    cb.storage_closure([hash.as_str()]).await?;
    let defs = shadow_runtime::handlers::FrozenDefs::of(cb);
    let res = tokio::task::spawn_blocking(move || {
        let handler = Arc::new(shadow_runtime::TestHandler::new(Some(defs.clone())));
        let rt = shadow_runtime::Runtime::new(defs, shadow_runtime::RuntimeOptions { handler, granted: None, fuel });
        let v = rt.call(&hash, args)?;
        let ops: Vec<String> = rt.events().iter().map(|e| e.op.clone()).collect();
        Ok::<_, Box<ShadowError>>(format!("{}\neffects: {}", shadow_runtime::show_value(&v), if ops.is_empty() { "none".into() } else { ops.join(", ") }))
    })
    .await
    .map_err(|e| ToolError::Other(format!("Error: {e}")))?;
    match res {
        Err(e) => Err(cb.located(&ns, e, Some(&name)).await.into()),
        Ok(shown) => Ok(shown),
    }
}

async fn shadow_test(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let branch = branch_of(ws, a);
    let ns = ns_of(ws, &branch).await?;
    let docs = ws.envs.cb.doc_map(&branch).await?;
    Ok(ws.envs.test(&ns, &docs, &strings(a.get("names"))).await?.text(&Look::default()))
}

async fn shadow_fork(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let (from, to) = (need(a, "from"), need(a, "to"));
    check_name(&to)?;
    let p = ws.envs.cb.fork(&from, &to).await?;
    Ok(format!("forked {from} -> {to} at {}", p.ns))
}

async fn shadow_check(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let env = need(a, "env");
    let (ns, held) = ws.envs.version_of(&branch_to(ws, a, &env)).await?;
    let opts = PromoteOptions { held, ..Default::default() };
    Ok(ws.envs.checks(&Look::default(), &env, &ns, &opts).await?.1)
}

async fn shadow_requests(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let env = opt(a, "env").filter(|e| !e.is_empty());
    let Some(id) = opt(a, "request").filter(|id| !id.is_empty()) else {
        let all = ws.envs.waiting(env.as_deref()).await?;
        return Ok(if all.is_empty() { "(no open requests)".into() } else { all.iter().map(Waiting::text).collect::<Vec<_>>().join("\n\n") });
    };
    let store = ws.envs.cb.store.clone();
    let about = comments::newest(store.as_ref(), &comments::named(store.as_ref(), &id, env.as_deref()).await?).await?;
    let names = strings(a.get("names"));
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let reader = Reader::agent(&agent(ws));
    Ok(requestview::show(&mut ws.envs, &about, &names, false, &reader).await?)
}

async fn shadow_request_merge(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let who = agent(ws);
    let store = ws.envs.cb.store.clone();
    if let Some(id) = opt(a, "request") {
        let About::Request(n) = comments::named(store.as_ref(), &id, None).await? else {
            return Err(ToolError::Other(format!("{id} is not a merge request: shadow_request_promotion finishes a change to an environment")));
        };
        return match requests::land(&mut ws.envs, n, &who).await {
            Ok((r, _)) => Ok(format!("merged #{n} into {}", r.target)),
            Err(e) if e.code == "pending" && e.detail.contains_key("needs") => Ok(format!("Waiting for a human. {}\n{}", e.message(), pass_on(ws, n).await)),
            Err(e) if e.code == "pending" && e.detail.contains_key("unseen") => {
                let at = ws.hub.as_ref().and_then(|h| h.page(&format!("/requests/{n}"))).map(|page| format!(" at {page}")).unwrap_or_default();
                Ok(format!("Waiting for a human. {}\nTell the person: they can merge request #{n}{at}. You cannot.", e.message()))
            }
            Err(e) => Err(e.into()),
        };
    }
    let Some(source) = opt(a, "branch").filter(|b| !b.is_empty()) else {
        return Err(err("usage", "shadow_request_merge takes the branch whose changes to offer, or the number of a request to merge").into());
    };
    let target = opt(a, "into").unwrap_or_else(|| "main".into());
    let description = opt(a, "description").unwrap_or_default();
    let open = requests::list(store.as_ref(), Some("open")).await?.into_iter().find(|r| r.source == source && r.target == target);
    let (did, n) = match open {
        None => {
            let o = requests::Opening { source, target, title: opt(a, "title").unwrap_or_default(), description };
            ("opened", requests::open(&mut ws.envs.cb, &o, &who, None).await?.n)
        }
        Some(r) => {
            let did = if requests::offers_all(&mut ws.envs.cb, &r).await? { "already offered as" } else { "revised" };
            if did == "revised" {
                requests::revise(&mut ws.envs.cb, r.n, &who, None).await?;
            }
            if !description.trim().is_empty() {
                requests::comment(store.as_ref(), r.n, Comment::by(&who, None, &description)).await?;
            }
            (did, r.n)
        }
    };
    let trust = ws.envs.trust().await?;
    let mut v = requests::view(&mut ws.envs.cb, trust.as_deref(), n).await?;
    v.checks = requests::checks(&mut ws.envs, &v).await?;
    let mut t = vec![format!("{did} #{n}  {}", v.request.title)];
    let mut stands = requestview::standing(&mut ws.envs.cb, &v, &Reader::agent(&who)).await?;
    if v.approval.as_ref().is_some_and(|a| !a.covered) {
        stands.push(vec![pass_on(ws, n).await]);
    }
    t.push(requestview::joined(stands));
    Ok(t.join("\n"))
}

/// What an agent tells the person who has to approve merge request `n`. Never a command that approves.
async fn pass_on(ws: &Workspace, n: u64) -> String {
    let link = match &ws.hub {
        Some(h) => h.merge_approval_link(n).await.ok(),
        None => None,
    };
    let at = link.map(|l| format!(" at {l}")).unwrap_or_default();
    format!(
        "Tell the person: request #{n} needs their approval{at}. They approve it with their own security key or passkey; you cannot. Once they have, call shadow_request_merge with request {n} to merge it."
    )
}

fn shadow_explain(a: &Map<String, Value>) -> String {
    if !truthy(a.get("code")) {
        return explain_index();
    }
    let code = js_string(a.get("code"));
    explain(&code).unwrap_or_else(|| format!("no error code {code}; call shadow_explain with no code to list them"))
}

async fn shadow_request_promotion(ws: &mut Workspace, a: &Map<String, Value>) -> TR<String> {
    let env = need(a, "env");
    let who = agent(ws);
    let grant = strings(a.get("grant"));
    let strict = ws.envs.rule(&env).await?.is_some();
    // What an environment may do is for people to say: where they don't approve changes, by hand.
    let by_hand =
        |grants: &[String]| format!("{env} takes changes without an approval, so a person grants that: shadow promote {env} --grant '{}'", grants.join(","));
    if !grant.is_empty() && !strict {
        return Err(ToolError::Other(by_hand(&grant)));
    }
    let since = iso_now();
    let done = match opt(a, "request") {
        Some(id) => {
            let id = comments::newest(ws.envs.cb.store.as_ref(), &About::promotion(&env, &id)).await?.id();
            match ws.envs.finish(&env, &id, &who, None).await {
                Ok(r) => {
                    let got = tables::evidence(ws.envs.cb.store.as_ref(), &r).await?;
                    let on = Look::default().version(r.ns.as_deref().unwrap_or_default());
                    Ok((Look::default().done(&format!("{env} is now {on}")), r, got))
                }
                Err(e) => Err(e),
            }
        }
        None => {
            let (ns, held) = ws.envs.version_of(&branch_to(ws, a, &env)).await?;
            let opts = PromoteOptions { one_way: truthy(a.get("oneWay")), grant, held, ..Default::default() };
            match ws.envs.promote(&env, &ns, &who, opts).await {
                Ok(r) => {
                    let said = ws.envs.did(&Look::default(), &r, false).await;
                    let got = r.changed().then_some(r.evidence);
                    Ok((said, r.record, got))
                }
                Err(e) => Err(e),
            }
        }
    };
    match done {
        Ok((said, record, got)) => {
            let done = Done { record: &record, got: got.as_ref(), since: &since };
            let more = tables::lines(ws.envs.cb.store.as_ref(), done).await;
            Ok([vec![said], more].concat().join("\n"))
        }
        Err(e) if e.code == "pending" => {
            // HP-8: hand back a request a person approves on their own device. Never a command that approves.
            let request = js_string(e.detail.get("request"));
            let env = js_string(e.detail.get("env"));
            let link = match &ws.hub {
                Some(h) => h.approval_link(&env, &request).await.ok(),
                None => None,
            };
            Ok(format!(
                "Waiting for a human. {}\nTell the person: request {request} for {env} needs their approval{}. They approve it with their own security key or passkey; you cannot. Once they have, call shadow_request_promotion with env {env} and request {request} to finish.",
                e.message(),
                link.map(|l| format!(" at {l}")).unwrap_or_default()
            ))
        }
        Err(e) if e.code == "blocked" => {
            let lacks = strings(e.detail.get("ungranted"));
            let grants = match lacks.is_empty() {
                true => String::new(),
                false if strict => format!(" If the code should do that, ask with grant {}: the human approves both at once.", json!(lacks)),
                false => format!(" {}", by_hand(&lacks)),
            };
            let failed = ws.envs.blocked_by(&e).await.map_or(vec![], |e| failed_tests(&e));
            Ok(format!("{}\nFix what blocks it, then ask again.{grants}", [vec![e.message()], failed].concat().join("\n")))
        }
        Err(e) => Err(e.into()),
    }
}

// ---------- JSON-RPC ----------

fn instructions(ws: &Workspace) -> String {
    format!(
        "Shadowlang stores code as hash-linked definitions. Find code with shadow_find, read with shadow_ls/shadow_view/shadow_query and docs with shadow_doc, change code only with shadow_edit (pass the namespace hash you read as base), verify with shadow_test and shadow_check. You act as {}, an agent: strict environments need a human's approval, made on their own device, and so may main: then shadow_fork a branch, shadow_edit there and offer it with shadow_request_merge. shadow_requests lists what waits and what people said about it. Errors come back with a code (such as S0302), the lines they point at, `help:` fixes and a `next:` step; structuredContent.error.help[].edits holds exact edits, and ones marked applicability \"machine\" are safe to apply as is. shadow_explain gives the long form of a code. The standard library is usually pinned as std: List.take, Map.insert, Text.slug, Result.collect, Validate.email and the rest work with or without the std. prefix (shadow_lib show std lists them); other libraries come in with shadow_lib add. Successful edits can come back with lint warnings (code that checks but is probably not what you meant), in the same shape; shadow_fix applies the safe fixes to a source and shadow_lint checks a source or the whole branch. HTTP handlers take one Text per route :param (plus the body for POST/PUT/PATCH) or a single Request, and return Text (200), a Response for other statuses and headers (Response.created, Response.notFound, Response.redirect, Response.json, Response.withHeader), an Option (None is a 404), or any other value, sent as JSON.",
        agent(ws)
    )
}

/// The reply to a tool call that threw: the rendered diagnostic first (what a person would
/// read), then the next step, and every field as structured content.
pub fn error_result(e: ToolError) -> Value {
    match e {
        ToolError::Other(text) => json!({ "content": [{ "type": "text", "text": plain(&text) }], "isError": true }),
        ToolError::Shadow(e) => {
            let ro = RenderOpts::of(&e, false);
            let mut d = diagnostic_json(&e.to_json(), &ro);
            let rendered = d.as_object_mut().and_then(|m| m.shift_remove("rendered")).map(|v| js_string(Some(&v))).unwrap_or_default();
            let next = js_string(d.get("next"));
            json!({ "content": [{ "type": "text", "text": plain(&format!("{rendered}\nnext: {next}")) }], "structuredContent": { "error": d }, "isError": true })
        }
    }
}

/// JavaScript prints whole floats without a fraction; ids are echoed as JSON.stringify would.
fn js_id(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 { json!(f as i64) } else { v.clone() }
        }
        _ => v.clone(),
    }
}

/// Answer one line of input. None for blank lines and notifications.
pub async fn handle_line(ws: &mut Workspace, line: &str) -> Option<Value> {
    if line.trim().is_empty() {
        return None;
    }
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } }));
    };
    // Notifications (no id) get no answer. (A bare `null` line is ignored.)
    let id = js_id(msg.get("id")?);
    let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let params = msg.get("params");
    let method = msg.get("method");
    Some(match method.and_then(Value::as_str) {
        Some("initialize") => {
            let version = params.and_then(|p| p.get("protocolVersion")).filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!("2025-06-18"));
            reply(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "shadowlang", "version": "0.1.0" },
                "instructions": instructions(ws),
            }))
        }
        Some("ping") => reply(json!({})),
        Some("tools/list") => reply(
            json!({ "tools": tools().into_iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema })).collect::<Vec<_>>() }),
        ),
        Some("tools/call") => {
            let name = params.and_then(|p| p.get("name"));
            let args = match params.and_then(|p| p.get("arguments")) {
                Some(Value::Object(m)) => m.clone(),
                _ => Map::new(),
            };
            let found = match name.and_then(Value::as_str) {
                Some(n) => call_tool(ws, n, &args).await,
                None => None,
            };
            match found {
                None => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": format!("unknown tool {}", js_string(name)) } }),
                Some(Ok(text)) => reply(json!({ "content": [{ "type": "text", "text": plain(&text) }] })),
                Some(Err(e)) => reply(error_result(e)),
            }
        }
        _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {}", js_string(method)) } }),
    })
}

/// Serve newline-delimited JSON-RPC from `input` to `output` until the input ends. One request
/// at a time, in order.
pub async fn serve<I, O>(ws: &mut Workspace, mut input: I, mut output: O) -> std::io::Result<()>
where
    I: AsyncBufRead + Unpin,
    O: AsyncWrite + Unpin,
{
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if input.read_until(b'\n', &mut buf).await? == 0 {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&buf);
        let line = text.strip_suffix('\n').unwrap_or(&text);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(msg) = handle_line(ws, line).await {
            let mut out = serde_json::to_string(&msg).unwrap_or_default();
            out.push('\n');
            output.write_all(out.as_bytes()).await?;
            output.flush().await?;
        }
    }
}

/// `shadow mcp`: serve on stdin and stdout.
pub async fn run_stdio(ws: &mut Workspace) -> std::io::Result<()> {
    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    serve(ws, stdin, tokio::io::stdout()).await
}
