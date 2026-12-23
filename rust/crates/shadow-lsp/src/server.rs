//! The server.

use crate::LspWorkspace;
use crate::control::{CONTROL_METHODS, control};
use crate::doc::{CheckOptions, OverlayStore, check_workbench, doc_sites, read_lints};
use crate::navx::{self, ReachCache};
use crate::sites::{Site, SiteKind, Target, site_at};
use crate::uri::{def_uri, ns_def_uri, parse_shadow_uri, version_uri};
use crate::util::{js_sort, len16, slice_from, slice_to, split_lines};
use regex::Regex;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, NsMap};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_core::text::counted;
use shadow_lang::core::{builtin, effect_info, granted_effects, tables, unversioned, written_builtins};
use shadow_lang::print::print_type;
use shadow_tools::collate::locale_cmp;
use shadow_tools::folder::branch_now;
use shadow_tools::nav::{Callers, Hit, Navigator, Query, parse_query, route_status};
use shadow_tools::workbench::{
    Diag, SaveOptions, SaveResult, WorkbenchDoc, WorkbenchEntry, name_impls, opened_texts, render_def, render_workbench, save_workbench, split_doc,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{Duration, Instant};

pub type R<T> = Result<T, Box<ShadowError>>;

/// Why a request failed, and so which JSON-RPC error it answers with.
#[derive(Debug)]
pub enum Fail {
    /// A ShadowError: -32603 with the error's JSON as data.
    Shadow(Box<ShadowError>),
    /// -32601.
    NotFound(String),
    /// Any other failure (an internal error): -32603, logged.
    Internal(String),
}

impl From<Box<ShadowError>> for Fail {
    fn from(e: Box<ShadowError>) -> Fail {
        Fail::Shadow(e)
    }
}

impl Fail {
    fn message(&self) -> String {
        match self {
            Fail::Shadow(e) => e.message(),
            Fail::NotFound(m) | Fail::Internal(m) => m.clone(),
        }
    }
}

type F<T> = Result<T, Fail>;

fn shadow(code: &str, message: impl Into<String>) -> Fail {
    Fail::Shadow(Box::new(ShadowError::simple(code, message)))
}

const SYM_FUNCTION: u32 = 12;
const SYM_STRUCT: u32 = 23;
const SYM_EVENT: u32 = 24;
const SYM_METHOD: u32 = 6;
const COMPLETION_FUNCTION: u32 = 3;
const COMPLETION_STRUCT: u32 = 22;
const COMPLETION_METHOD: u32 = 2;

fn range(line: i64, col: i64, len: i64) -> Value {
    json!({ "start": { "line": line, "character": col }, "end": { "line": line, "character": col + len } })
}

/// A loaded definition, or an internal error for one that is not.
fn def_of(cb: &Codebase, h: &str) -> F<Arc<Def>> {
    cb.try_def(h).ok_or_else(|| Fail::Internal(format!("internal: {h} not preloaded")))
}

/// A JavaScript-truthy optional string.
fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|x| !x.is_empty())
}

// ---------- reading params like JavaScript does ----------

fn at<'a>(v: &'a Value, path: &[&str]) -> F<&'a Value> {
    let mut cur = v;
    for k in path {
        if cur.is_null() {
            return Err(Fail::Internal(format!("Cannot read properties of undefined (reading '{k}')")));
        }
        cur = cur.get(k).unwrap_or(&Value::Null);
    }
    Ok(cur)
}

fn str_at(v: &Value, path: &[&str]) -> F<String> {
    Ok(match at(v, path)? {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".into(),
        other => other.to_string(),
    })
}

fn opt_str(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

#[derive(Clone, Copy, Debug)]
struct Position {
    line: i64,
    character: i64,
}

fn position(p: &Value) -> F<Position> {
    let pos = at(p, &["position"])?;
    let n = |k: &str| -> F<i64> { Ok(at(pos, &[k])?.as_f64().map(|x| x as i64).unwrap_or(0)) };
    Ok(Position { line: n("line")?, character: n("character")? })
}

// ---------- documents and context ----------

struct OpenDoc {
    uri: String,
    text: String,
    version: Value,
    opened: HashMap<String, String>,
}

enum UriFor {
    Branch(String),
    Ns(String),
}

impl UriFor {
    fn uri(&self, name: &str) -> String {
        match self {
            UriFor::Branch(b) => def_uri(b, name),
            UriFor::Ns(ns) => ns_def_uri(ns, name),
        }
    }
}

struct Ctx {
    /// The branch edits go to; None for read-only views of a namespace or version.
    branch: Option<String>,
    ns_hash: String,
    ns: NsMap,
    doc: WorkbenchDoc,
    sites: Vec<Site>,
    #[allow(dead_code)]
    readonly: bool,
    uri_for: UriFor,
}

pub enum Flow {
    Continue,
    Exit,
}

pub struct Server {
    ws: LspWorkspace,
    dry: Codebase,
    dry_uses: u32,
    docs: HashMap<String, OpenDoc>,
    /// The diagnostics last published for each document, for "fix all".
    last_diags: HashMap<String, Vec<Diag>>,
    timers: HashMap<String, Instant>,
    /// The branch that the editor browses, if it names one.
    browses: Option<String>,
    /// The branch that the open files are looked at beside.
    beside: String,
    /// Shown to the person once the editor has connected (e.g. "created an empty store").
    pub notice: Option<String>,
    callers: HashMap<String, Arc<Callers>>,
    tests: HashMap<String, Arc<HashMap<String, Vec<String>>>>,
    reach: ReachCache,
    /// Messages waiting to be written, in order.
    outbox: Vec<Value>,
}

impl Server {
    pub fn new(ws: LspWorkspace) -> Server {
        let dry = Codebase::new(Arc::new(OverlayStore::new(ws.store.clone())));
        let beside = branch_now(&ws.root);
        Server {
            ws,
            dry,
            dry_uses: 0,
            docs: HashMap::new(),
            last_diags: HashMap::new(),
            timers: HashMap::new(),
            browses: None,
            beside,
            notice: None,
            callers: HashMap::new(),
            tests: HashMap::new(),
            reach: ReachCache::default(),
            outbox: vec![],
        }
    }

    /// The branch of a file or a request that names none: the one that the project's folder is on,
    /// unless the editor browses another.
    fn default_branch(&self) -> String {
        self.browses.clone().unwrap_or_else(|| branch_now(&self.ws.root))
    }

    /// The branch that a document is about: its address or its first lines can name one.
    fn branch_of(&self, uri: &str, text: &str) -> String {
        parse_shadow_uri(uri).and_then(|s| s.branch).unwrap_or_else(|| split_doc(text, &self.default_branch()).branch)
    }

    /// Look at the open files again once somebody has switched to another branch.
    fn go_along(&mut self) {
        let now = self.default_branch();
        if now != self.beside {
            self.beside = now;
            for uri in self.docs.keys().cloned().collect::<Vec<_>>() {
                self.schedule(&uri);
            }
        }
    }

    fn fresh_dry(&mut self) {
        self.dry = Codebase::new(Arc::new(OverlayStore::new(self.ws.store.clone())));
        self.dry_uses = 0;
    }

    fn cb(&mut self) -> &mut Codebase {
        &mut self.ws.envs.cb
    }

    // ---------- the connection ----------

    fn send(&mut self, msg: Value) {
        self.outbox.push(msg);
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn log(&mut self, message: String) {
        self.notify("window/logMessage", json!({ "type": 3, "message": message }));
    }

    /// The messages to write since the last call.
    pub fn take_outbox(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.outbox)
    }

    /// The earliest pending diagnostics run.
    pub(crate) fn next_timer(&self) -> Option<Instant> {
        self.timers.values().min().copied()
    }

    /// Publish diagnostics for every document whose timer is due, earliest first.
    pub(crate) async fn fire_timers(&mut self, now: Instant) {
        let mut due: Vec<(Instant, String)> = self.timers.iter().filter(|(_, t)| **t <= now).map(|(u, t)| (*t, u.clone())).collect();
        due.sort();
        for (_, uri) in due {
            self.timers.remove(&uri);
            self.publish(&uri).await;
        }
    }

    pub async fn dispatch(&mut self, msg: Value) -> Flow {
        let id = msg.get("id").cloned();
        let method = msg.get("method");
        if method.is_none() && id.is_some() {
            return Flow::Continue; // a response to a request of ours; the server sends none
        }
        let method = method.and_then(Value::as_str).unwrap_or("undefined").to_string();
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        self.go_along();
        let Some(id) = id else {
            match self.notification(&method, &params).await {
                Ok(f) => return f,
                Err(e) => self.log(format!("notification {method} failed: {}", e.message())),
            }
            return Flow::Continue;
        };
        match self.request(&method, &params).await {
            Ok(result) => self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
            Err(e) => {
                let mut err = Map::new();
                err.insert("code".into(), json!(if matches!(e, Fail::NotFound(_)) { -32601 } else { -32603 }));
                err.insert("message".into(), json!(e.message()));
                match &e {
                    Fail::Shadow(s) => {
                        err.insert("data".into(), s.to_json());
                    }
                    Fail::Internal(m) => self.log(format!("{method} failed: {m}")),
                    Fail::NotFound(_) => {}
                }
                self.send(json!({ "jsonrpc": "2.0", "id": id, "error": err }));
            }
        }
        Flow::Continue
    }

    async fn ctx(&mut self, uri: &str, text: Option<&str>) -> F<Ctx> {
        let body = match text.map(str::to_string).or_else(|| self.docs.get(uri).map(|d| d.text.clone())) {
            Some(t) => t,
            None => self.read(uri).await?.0,
        };
        let su = parse_shadow_uri(uri);
        let default_branch = self.default_branch();
        if let Some(su) = su.as_ref().filter(|s| truthy(&s.ns) || truthy(&s.hash)) {
            let ns_hash = match &su.ns {
                Some(n) if !n.is_empty() => n.clone(),
                _ => self.cb().ns_hash_of(&default_branch).await?,
            };
            let ns = self.cb().get_ns(&ns_hash).await?;
            self.cb().load_ns(&ns).await?;
            let mut doc = split_doc(&body, &default_branch);
            name_impls(&self.ws.envs.cb, &ns, &mut doc);
            for c in &doc.chunks {
                if let Some(m) = &c.marker {
                    let _ = self.ws.envs.cb.preload([&m.hash]).await;
                }
            }
            let uri_for = if truthy(&su.ns) { UriFor::Ns(su.ns.clone().unwrap_or_default()) } else { UriFor::Branch(default_branch) };
            let sites = doc_sites(&self.ws.envs.cb, &ns, &doc);
            return Ok(Ctx { branch: None, ns_hash, ns, doc, sites, readonly: true, uri_for });
        }
        let mut doc = split_doc(&body, su.as_ref().and_then(|s| s.branch.as_deref()).unwrap_or(&default_branch));
        let branch = su.and_then(|s| s.branch).unwrap_or_else(|| doc.branch.clone());
        let ns_hash = self.cb().ns_hash_of(&branch).await?;
        let ns = self.cb().get_ns(&ns_hash).await?;
        self.cb().load_ns(&ns).await?;
        name_impls(&self.ws.envs.cb, &ns, &mut doc);
        for c in &doc.chunks {
            if let Some(m) = &c.marker {
                let _ = self.ws.envs.cb.preload([&m.hash]).await;
            }
        }
        let sites = doc_sites(&self.ws.envs.cb, &ns, &doc);
        Ok(Ctx { branch: Some(branch.clone()), ns_hash, ns, doc, sites, readonly: false, uri_for: UriFor::Branch(branch) })
    }

    /// The hash a site refers to, with doc-local names mapped through the namespace or their marker.
    fn target_hash(c: &Ctx, site: &Site) -> Option<String> {
        match site.target.as_ref()? {
            Target::Stored(_, hash) => Some(hash.clone()),
            Target::Doc(name) => {
                let chunk = c.doc.chunks.iter().find(|k| k.name.as_deref() == Some(name));
                chunk.and_then(|k| k.marker.as_ref().map(|m| m.hash.clone())).or_else(|| c.ns.get(name).cloned())
            }
        }
    }

    fn name_range(c: &Ctx, name: &str) -> Option<(i64, i64, i64)> {
        c.sites.iter().find(|x| x.kind == SiteKind::Decl && x.name == name).map(|s| (s.line as i64 - 1, s.col as i64 - 1, s.len as i64))
    }

    async fn read(&mut self, uri: &str) -> F<(String, bool)> {
        let su = parse_shadow_uri(uri);
        let Some(su) = su.filter(|s| s.name.as_ref().is_some_and(|n| !n.is_empty())) else {
            return Err(shadow("missing", format!("not a definition: {uri}")));
        };
        let name = su.name.clone().unwrap_or_default();
        if let Some(hash) = su.hash.clone().filter(|h| !h.is_empty()) {
            self.cb().preload([&hash]).await?;
            let db = self.default_branch();
            let h = self.cb().ns_hash_of(&db).await?;
            let ns = self.cb().get_ns(&h).await?;
            self.cb().load_ns(&ns).await?;
            let cb = &self.ws.envs.cb;
            def_of(cb, &hash)?;
            return Ok((format!("//@ {name} {hash}\n{}\n", render_def(cb, &ns, &name, &hash)), true));
        }
        let ns_hash = match &su.ns {
            Some(n) => n.clone(),
            None => self.cb().ns_hash_of(su.branch.as_deref().unwrap_or("undefined")).await?,
        };
        let ns = self.cb().get_ns(&ns_hash).await?;
        self.cb().load_ns(&ns).await?;
        let Some(hash) = ns.get(&name).cloned() else {
            let on = su.branch.clone().unwrap_or_else(|| short_hash(&ns_hash).to_string());
            return Err(shadow("missing", format!("no definition named '{name}' on {on}")));
        };
        let public = match &su.branch {
            Some(b) if su.ns.is_none() => self.cb().doc_map(b).await?.public.contains(&name),
            _ => false,
        };
        let text = format!("//@ {name} {hash}\n{}\n", shadow_codebase::with_visibility(render_def(&self.ws.envs.cb, &ns, &name, &hash), public));
        Ok((text, truthy(&su.ns)))
    }

    /// A directory of the namespace tree. `filter` keeps only code (functions and types) or only tests.
    async fn list(&mut self, uri: &str, filter: Option<&str>) -> F<Value> {
        let su = parse_shadow_uri(uri);
        let Some(su) = su.filter(|s| !truthy(&s.name)) else { return Ok(json!([])) };
        let ns_hash = match &su.ns {
            Some(n) => n.clone(),
            None => self.cb().ns_hash_of(su.branch.as_deref().unwrap_or("undefined")).await?,
        };
        let ns = self.cb().get_ns(&ns_hash).await?;
        self.cb().load_ns(&ns).await?;
        let prefix = su.dir.clone().unwrap_or_default();
        let handlers = if truthy(&su.branch) { navx::handlers(&mut self.ws.envs).await? } else { HashMap::new() };
        let mut routes_of: HashMap<String, Vec<String>> = HashMap::new();
        let mut out: Vec<(String, &'static str)> = vec![];
        let set = |out: &mut Vec<(String, &'static str)>, k: String, v: &'static str| match out.iter_mut().find(|(n, _)| *n == k) {
            Some(e) => e.1 = v,
            None => out.push((k, v)),
        };
        for (name, h) in &ns {
            let is_test = matches!(*def_of(&self.ws.envs.cb, h)?, Def::Test(_));
            if (filter == Some("code") && is_test) || (filter == Some("tests") && !is_test) {
                continue;
            }
            let segs: Vec<&str> = name.split('.').collect();
            if segs.len() <= prefix.len() || prefix.iter().enumerate().any(|(i, p)| segs[i] != p) {
                continue;
            }
            let rest = &segs[prefix.len()..];
            if rest.len() == 1 {
                let file = format!("{}.shd", rest[0]);
                set(&mut out, file.clone(), "file");
                if let Some(r) = handlers.get(name) {
                    routes_of.insert(file, r.clone());
                }
            } else {
                set(&mut out, rest[0].to_string(), "dir");
            }
        }
        out.sort_by(|a, b| {
            if a.1 == b.1 {
                locale_cmp(&a.0, &b.0)
            } else if a.1 == "dir" {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });
        Ok(Value::Array(
            out.into_iter()
                .map(|(name, ty)| {
                    let mut m = Map::new();
                    m.insert("name".into(), json!(name));
                    m.insert("type".into(), json!(ty));
                    if let Some(r) = routes_of.get(&name) {
                        m.insert("routes".into(), json!(r));
                    }
                    Value::Object(m)
                })
                .collect(),
        ))
    }

    // ---------- diagnostics ----------

    fn schedule(&mut self, uri: &str) {
        self.timers.insert(uri.to_string(), Instant::now() + Duration::from_millis(200));
    }

    async fn publish(&mut self, uri: &str) {
        let Some(d) = self.docs.get(uri) else { return };
        let (text, version, opened) = (d.text.clone(), d.version.clone(), d.opened.clone());
        let su = parse_shadow_uri(uri);
        if su.as_ref().is_some_and(|s| truthy(&s.ns) || truthy(&s.hash)) {
            return self.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "diagnostics": [] }));
        }
        self.dry_uses += 1;
        if self.dry_uses > 200 {
            self.fresh_dry();
        }
        let branch = self.branch_of(uri, &text);
        let opts = CheckOptions { branch: Some(&branch), opened: Some(&opened), lints: read_lints(&self.ws.root) };
        let diags = match check_workbench(&mut self.dry, &text, &opts).await {
            Ok(d) => d,
            Err(e) => vec![Diag {
                line: 0,
                col: None,
                end_line: None,
                end_col: None,
                severity: "error".into(),
                code: "internal".into(),
                message: e.message(),
                data: None,
            }],
        };
        let lines = split_lines(&text);
        let lsp: Vec<Value> = diags.iter().map(|x| to_lsp_diag(x, &lines)).collect();
        self.last_diags.insert(uri.to_string(), diags);
        self.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "version": version, "diagnostics": lsp }));
    }

    // ---------- notifications and requests ----------

    async fn notification(&mut self, method: &str, p: &Value) -> F<Flow> {
        match method {
            "textDocument/didOpen" => {
                let td = at(p, &["textDocument"])?;
                let uri = str_at(td, &["uri"])?;
                let text = str_at(td, &["text"])?;
                let version = td.get("version").cloned().unwrap_or(Value::Null);
                let opened = opened_texts(&split_doc(&text, "main"));
                self.docs.insert(uri.clone(), OpenDoc { uri: uri.clone(), text, version, opened });
                self.schedule(&uri);
            }
            "textDocument/didChange" => {
                let uri = str_at(p, &["textDocument", "uri"])?;
                let Some(d) = self.docs.get_mut(&uri) else { return Ok(Flow::Continue) };
                if let Some(full) = at(p, &["contentChanges"])?.as_array().and_then(|a| a.last())
                    && let Some(t) = full.get("text").and_then(Value::as_str)
                {
                    d.text = t.to_string();
                }
                d.version = p["textDocument"].get("version").cloned().unwrap_or(Value::Null);
                let u = d.uri.clone();
                self.schedule(&u);
            }
            "textDocument/didClose" => {
                let uri = str_at(p, &["textDocument", "uri"])?;
                self.docs.remove(&uri);
                self.notify("textDocument/publishDiagnostics", json!({ "uri": uri, "diagnostics": [] }));
            }
            "textDocument/didSave" => {
                let uri = str_at(p, &["textDocument", "uri"])?;
                self.schedule(&uri);
            }
            "initialized" => {
                let m = format!("store: {}, saving as {}", self.ws.root.display(), self.ws.identity);
                self.log(m);
                if let Some(n) = self.notice.clone() {
                    self.notify("window/showMessage", json!({ "type": 3, "message": n }));
                }
            }
            "exit" => return Ok(Flow::Exit),
            _ => {}
        }
        Ok(Flow::Continue)
    }

    async fn request(&mut self, method: &str, p: &Value) -> F<Value> {
        let uri = || str_at(p, &["textDocument", "uri"]);
        match method {
            "initialize" => {
                if let Some(b) = p.get("initializationOptions").and_then(|o| o.get("branch")).and_then(Value::as_str).filter(|b| !b.is_empty()) {
                    self.browses = Some(b.to_string());
                }
                Ok(json!({
                    "serverInfo": { "name": "shadowlang", "version": "0.1.0" },
                    "capabilities": {
                        "textDocumentSync": { "openClose": true, "change": 1, "save": { "includeText": false } },
                        "definitionProvider": true,
                        "referencesProvider": true,
                        "hoverProvider": true,
                        "documentSymbolProvider": true,
                        "workspaceSymbolProvider": true,
                        "codeLensProvider": { "resolveProvider": false },
                        "codeActionProvider": { "codeActionKinds": ["quickfix", "source.fixAll"] },
                        "completionProvider": { "triggerCharacters": ["."] },
                    },
                }))
            }
            "shutdown" => Ok(Value::Null),
            "textDocument/definition" => self.definition(&uri()?, position(p)?).await,
            "textDocument/references" => {
                let include = p.get("context").and_then(|c| c.get("includeDeclaration")).filter(|v| !v.is_null()).map(js_truthy).unwrap_or(true);
                self.references(&uri()?, position(p)?, include).await
            }
            "textDocument/hover" => self.hover(&uri()?, position(p)?).await,
            "textDocument/documentSymbol" => self.document_symbols(&uri()?).await,
            "workspace/symbol" => {
                let q = p.get("query").filter(|v| !v.is_null()).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default();
                Ok(self.workspace_symbols(&q).await)
            }
            "textDocument/codeLens" => self.code_lens(&uri()?).await,
            "textDocument/codeAction" => {
                let diags = p.get("context").and_then(|c| c.get("diagnostics")).and_then(Value::as_array).cloned().unwrap_or_default();
                self.code_actions(&uri()?, &diags).await
            }
            "textDocument/completion" => self.completion(&uri()?, p).await,
            // ----- Shadowlang requests used by the editor extension -----
            "shadow/read" => {
                let (text, readonly) = self.read(&str_at(p, &["uri"])?).await?;
                Ok(json!({ "text": text, "readonly": readonly }))
            }
            "shadow/list" => {
                let filter = opt_str(p, "filter");
                self.list(&str_at(p, &["uri"])?, filter.as_deref()).await
            }
            "shadow/routes" => {
                let branch = opt_str(p, "branch").unwrap_or_else(|| self.default_branch());
                self.routes(&branch, opt_str(p, "env").as_deref()).await
            }
            "shadow/runTest" => self.run_test(&str_at(p, &["uri"])?, &str_at(p, &["name"])?).await,
            "shadow/save" => self.save(&str_at(p, &["uri"])?, &str_at(p, &["text"])?).await,
            "shadow/find" => {
                let branch = opt_str(p, "branch").unwrap_or_else(|| self.default_branch());
                let q = str_at(p, &["query"])?;
                let (kind, items) = self.find(&q, &branch, opt_str(p, "env").as_deref()).await?;
                Ok(json!({ "kind": kind, "items": items }))
            }
            "shadow/workbench" => self.workbench(p).await,
            _ => {
                if CONTROL_METHODS.contains(&method) {
                    let params = if p.is_null() { json!({}) } else { p.clone() };
                    return Ok(control(&mut self.ws, method, &params).await?);
                }
                Err(Fail::NotFound(format!("unknown method {method}")))
            }
        }
    }

    async fn site_at_pos(&mut self, uri: &str, pos: Position) -> F<(Ctx, Option<Site>)> {
        let c = self.ctx(uri, None).await?;
        let site =
            if pos.line + 1 < 1 || pos.character + 1 < 1 { None } else { site_at(&c.sites, (pos.line + 1) as usize, (pos.character + 1) as usize).cloned() };
        Ok((c, site))
    }

    async fn definition(&mut self, uri: &str, pos: Position) -> F<Value> {
        let (c, site) = self.site_at_pos(uri, pos).await?;
        match site.and_then(|s| s.target) {
            None => Ok(Value::Null),
            Some(Target::Stored(name, hash)) => self.location_of(&c, &name, &hash),
            Some(Target::Doc(name)) => Ok(match Self::name_range(&c, &name) {
                Some((l, col, len)) => json!({ "uri": uri, "range": range(l, col, len) }),
                None => Value::Null,
            }),
        }
    }

    /// Where a version of a name is shown: its definition document, with the name selected.
    fn location_of(&self, c: &Ctx, name: &str, hash: &str) -> F<Value> {
        let d = def_of(&self.ws.envs.cb, hash)?;
        if c.ns.get(name).map(String::as_str) != Some(hash) {
            return Ok(json!({ "uri": version_uri(hash, name), "range": range(1, 0, 0) }));
        }
        let kw = if matches!(*d, Def::Type(_) | Def::Test(_)) { 5 } else { 3 };
        Ok(json!({ "uri": c.uri_for.uri(name), "range": range(1, kw, len16(name) as i64) }))
    }

    async fn callers_index(&mut self, ns_hash: &str) -> F<Arc<Callers>> {
        if let Some(i) = self.callers.get(ns_hash) {
            return Ok(i.clone());
        }
        let idx = Arc::new(Navigator::new(&mut self.ws.envs).callers_index(ns_hash).await?);
        self.callers.insert(ns_hash.to_string(), idx.clone());
        Ok(idx)
    }

    async fn tests_index(&mut self, ns_hash: &str) -> F<Arc<HashMap<String, Vec<String>>>> {
        if let Some(i) = self.tests.get(ns_hash) {
            return Ok(i.clone());
        }
        let idx = Arc::new(navx::tests_index(&mut self.ws.envs, ns_hash).await?);
        self.tests.insert(ns_hash.to_string(), idx.clone());
        Ok(idx)
    }

    async fn references(&mut self, uri: &str, pos: Position, include_decl: bool) -> F<Value> {
        let (c, site) = self.site_at_pos(uri, pos).await?;
        let Some(site) = site else { return Ok(json!([])) };
        // What it means, by name: another name may hold the same code.
        let Some(name) = site.target.as_ref().map(|t| t.name().to_string()).or_else(|| (site.kind == SiteKind::Decl).then(|| site.name.clone())) else {
            return Ok(json!([]));
        };
        let mut out: Vec<Value> = vec![];
        // Uses inside this document.
        for s in &c.sites {
            if s.kind == SiteKind::Decl && !include_decl {
                continue;
            }
            if s.target.as_ref().map_or(s.kind == SiteKind::Decl && s.name == name, |t| t.name() == name) {
                out.push(json!({ "uri": uri, "range": range(s.line as i64 - 1, s.col as i64 - 1, s.len as i64) }));
            }
        }
        let Some(target) = Self::target_hash(&c, &site) else { return Ok(Value::Array(out)) };
        // Uses everywhere else on the branch: exact, from the hash graph.
        let in_doc: HashSet<Option<String>> = c.doc.chunks.iter().map(|k| k.marker.as_ref().map(|m| m.name.clone()).or_else(|| k.name.clone())).collect();
        let idx = self.callers_index(&c.ns_hash).await?;
        let cb = &self.ws.envs.cb;
        for caller in idx.of(&c.ns, &name, &target) {
            if in_doc.contains(&Some(caller.clone())) {
                continue;
            }
            let curi = c.uri_for.uri(caller);
            let h = c.ns.get(caller).cloned().unwrap_or_else(|| "undefined".into());
            def_of(cb, &h)?;
            let text = format!("//@ {caller} {h}\n{}\n", render_def(cb, &c.ns, caller, &h));
            let cdoc = split_doc(&text, "main");
            for s in doc_sites(cb, &c.ns, &cdoc) {
                if matches!(&s.target, Some(Target::Stored(n, h)) if *n == name && *h == target) {
                    out.push(json!({ "uri": curi, "range": range(s.line as i64 - 1, s.col as i64 - 1, s.len as i64) }));
                }
            }
        }
        if include_decl
            && !in_doc.contains(&Some(name.clone()))
            && let Ok(loc) = self.location_of(&c, &name, &target)
        {
            out.push(loc);
        }
        Ok(Value::Array(out))
    }

    /// Code that uses this definition directly, and the tests that reach it (directly or through other code), kept apart.
    async fn callers_and_tests(&mut self, c: &Ctx, name: &str, hash: &str) -> F<(Vec<String>, Vec<String>)> {
        let idx = self.callers_index(&c.ns_hash).await?;
        let all = idx.of(&c.ns, name, hash).to_vec();
        let cb = &self.ws.envs.cb;
        let mut callers = vec![];
        for n in all {
            if let Some(h) = c.ns.get(&n)
                && !matches!(*def_of(cb, h)?, Def::Test(_))
            {
                callers.push(n);
            }
        }
        let tests = self.tests_index(&c.ns_hash).await?.get(hash).cloned().unwrap_or_default();
        Ok((callers, tests))
    }

    async fn describe(&mut self, c: &Ctx, hash: &str, name: &str) -> F<Vec<String>> {
        self.cb().preload([hash]).await?;
        let d = def_of(&self.ws.envs.cb, hash)?;
        let sig = Navigator::sig_of(&self.ws.envs.cb, &self.ws.envs.cb.naming(&c.ns), &d, name);
        let head = match &*d {
            Def::Type(_) => format!("type {name} = {sig}"),
            Def::Table(_) => format!("table {name}: {sig}"),
            Def::Test(_) => format!("test {name}"),
            _ => format!("{name} : {sig}"),
        };
        let (callers, tests) = self.callers_and_tests(c, name, hash).await?;
        let deps = navx::deployments(&mut self.ws.envs, &mut self.reach, hash).await?;
        let list = |xs: &[String]| {
            if xs.is_empty() {
                String::new()
            } else {
                format!(": {}{}", xs.iter().take(5).cloned().collect::<Vec<_>>().join(", "), if xs.len() > 5 { ", ..." } else { "" })
            }
        };
        let mut facts =
            vec![format!("`{}`", short_hash(hash)), format!("{} caller{}{}", callers.len(), if callers.len() == 1 { "" } else { "s" }, list(&callers))];
        if !matches!(*d, Def::Test(_)) {
            facts.push(if tests.is_empty() { "no tests reach it".into() } else { format!("tested by {}{}", tests.len(), list(&tests)) });
        }
        facts.push(if deps.is_empty() {
            "not reachable from any live route".into()
        } else {
            format!("live in {}", deps.iter().map(|x| format!("{} ({})", x.env, x.routes.join(", "))).collect::<Vec<_>>().join("; "))
        });
        if let Def::Fn(f) = &*d {
            let eff = match &f.sig {
                Type::Fn { eff, .. } => eff.clone(),
                _ => vec![],
            };
            let irreversible: Vec<String> = granted_effects(&eff).into_iter().filter(|e| !effect_info(e).is_some_and(|i| i.reversible)).collect();
            if !irreversible.is_empty() {
                facts.push(format!("⚠ irreversible: {}", irreversible.join(", ")));
            }
        }
        if let Some(now) = c.ns.get(name).filter(|h| *h != hash) {
            facts.push(format!("⚠ {} now has {} under this name", c.branch.as_deref().unwrap_or("this namespace"), short_hash(now)));
        }
        Ok(vec!["```shadow".into(), head, "```".into(), facts.join(" · ")])
    }

    async fn hover(&mut self, uri: &str, pos: Position) -> F<Value> {
        let (c, site) = self.site_at_pos(uri, pos).await?;
        let Some(site) = site else { return Ok(Value::Null) };
        let r = range(site.line as i64 - 1, site.col as i64 - 1, site.len as i64);
        let markdown = |md: Vec<String>| json!({ "contents": { "kind": "markdown", "value": md.join("\n") }, "range": r });
        if site.kind == SiteKind::Builtin {
            let Some(b) = builtin(&site.name) else { return Err(Fail::Internal("Cannot read properties of undefined (reading 'sig')".into())) };
            let eff = match &b.sig {
                Type::Fn { eff, .. } => granted_effects(eff).into_iter().next(),
                _ => None,
            };
            let names = self.ws.envs.cb.names(&c.ns);
            let mut md = vec![
                "```shadow".to_string(),
                format!("{} : {}", unversioned(&site.name), print_type(&b.sig, &names, None, &[])),
                "```".into(),
                "builtin".into(),
            ];
            if let Some(e) = eff {
                let info = effect_info(&e);
                let doc = info.map(|i| i.doc.clone()).unwrap_or_else(|| "undefined".into());
                let rev = info.is_some_and(|i| i.reversible);
                md.push(format!("· effect **{e}**: {doc}{}", if rev { "" } else { " ⚠ irreversible" }));
            }
            if let Some(d) = shadow_tools::docview::builtin_doc(&site.name) {
                md.push(String::new());
                md.push(shadow_tools::docview::show_text(&self.ws.envs.cb, &c.ns, &site.name, d).markdown(&|_| None));
            }
            return Ok(markdown(md));
        }
        let Some(target) = &site.target else { return Ok(markdown(vec![format!("unknown name `{}`", site.name)])) };
        let hash = Self::target_hash(&c, &site);
        let local_name = if let Target::Doc(name) = target { Some(name.clone()) } else { None };
        let md = match hash {
            Some(hash) => {
                let name = target.name().to_string();
                let mut md = self.describe(&c, &hash, &name).await?;
                // The `///` doc, as stored for the branch's version (a doc written for another version says so).
                let name = if c.ns.get(&name) == Some(&hash) { name } else { c.ns.iter().find(|(_, h)| **h == hash).map(|(n, _)| n.clone()).unwrap_or(name) };
                if c.ns.get(&name) == Some(&hash) {
                    shadow_tools::docview::use_toolchain_docs(&mut self.ws.envs.cb).await?;
                    let branch = c.branch.clone().unwrap_or_else(|| self.default_branch());
                    let map = self.ws.envs.cb.doc_map(&branch).await?;
                    if let Some(f) = self.ws.envs.cb.find_doc(&c.ns, &map, &name).await? {
                        let shown = shadow_tools::docview::show_part(&self.ws.envs.cb, &c.ns, &name, &f.obj.part);
                        if !f.obj.part.md.is_empty() {
                            md.push(String::new());
                            md.push(shown.markdown(&|_| None));
                        }
                        // A function's parameters, each with its own `///` doc.
                        let is_fn = matches!(*self.ws.envs.cb.get_def(&hash).await?, Def::Fn(_));
                        if is_fn && !f.obj.members.is_empty() {
                            md.push("\n**Parameters**\n".into());
                            for (m, p) in &f.obj.members {
                                let shown = shadow_tools::docview::show_part(&self.ws.envs.cb, &c.ns, &format!("{name}.{m}"), p);
                                md.push(format!("- `{m}`: {}", shown.markdown(&|_| None).replace('\n', "\n  ")));
                            }
                        }
                        if f.stale {
                            md.push("\n⚠ doc written for another version".into());
                        }
                    }
                }
                let key = local_name.clone().unwrap_or_else(|| site.name.clone());
                let chunk = c.doc.chunks.iter().find(|k| k.name.as_deref() == Some(key.as_str()));
                if let Some(m) = chunk.and_then(|k| k.marker.as_ref())
                    && c.ns.get(&m.name) != Some(&m.hash)
                {
                    let now = c.ns.get(&m.name).map(|h| short_hash(h).to_string()).unwrap_or_else(|| "nothing".into());
                    md.push(format!(
                        "\n⚠ moved under you: you started from `{}`, {} now has `{now}`",
                        short_hash(&m.hash),
                        c.branch.as_deref().unwrap_or("undefined")
                    ));
                }
                if let (Some(l), Some(k)) = (&local_name, chunk)
                    && k.marker.is_none()
                    && c.ns.get(l).is_none()
                {
                    md = vec![format!("new in this workbench: **{l}** (saving adds it)")];
                }
                md
            }
            None => vec![format!("new in this workbench: **{}** (saving adds it)", local_name.unwrap_or_else(|| site.name.clone()))],
        };
        Ok(markdown(md))
    }

    async fn document_symbols(&mut self, uri: &str) -> F<Value> {
        static TYPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^type\b").unwrap());
        static TEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^test\b").unwrap());
        let c = self.ctx(uri, None).await?;
        let out: Vec<Value> = c
            .doc
            .chunks
            .iter()
            .filter(|k| truthy(&k.name))
            .map(|k| {
                let kind = if matches!(k.decl, Some(shadow_lang::surface::Decl::Type { .. })) || TYPE.is_match(&k.text) {
                    SYM_STRUCT
                } else if TEST.is_match(&k.text) {
                    SYM_METHOD
                } else {
                    SYM_FUNCTION
                };
                let name_site = c.sites.iter().find(|s| s.kind == SiteKind::Decl && s.line as i64 - 1 == k.keyword as i64);
                let sel = match name_site {
                    Some(s) => range(k.keyword as i64, s.col as i64 - 1, s.len as i64),
                    None => range(k.keyword as i64, 0, 0),
                };
                let last_len = k.end.checked_sub(1).and_then(|i| c.doc.lines.get(i)).map_or(0, |l| len16(l));
                json!({
                    "name": k.name,
                    "kind": kind,
                    "range": { "start": { "line": k.line, "character": 0 }, "end": { "line": k.end as i64 - 1, "character": last_len } },
                    "selectionRange": sel,
                })
            })
            .collect();
        Ok(Value::Array(out))
    }

    fn hit_to_symbol(branch: &str, h: &Hit) -> Option<(u32, String, Value)> {
        h.hash.as_ref()?;
        let kind = match h.kind.as_str() {
            "type" | "table" => SYM_STRUCT,
            "test" => SYM_METHOD,
            _ => SYM_FUNCTION,
        };
        let kw = if h.kind == "fn" { 3 } else { 5 };
        Some((kind, def_uri(branch, &h.name), range(1, kw, len16(&h.name) as i64)))
    }

    async fn workspace_symbols(&mut self, query: &str) -> Value {
        let db = self.default_branch();
        match self.find(query, &db, None).await {
            Ok((_, items)) => Value::Array(
                items
                    .iter()
                    .filter(|i| i.get("uri").is_some_and(|u| !u.is_null()))
                    .map(|i| {
                        let mut m = Map::new();
                        m.insert("name".into(), i["label"].clone());
                        m.insert("kind".into(), i["kind"].clone());
                        if let Some(d) = i.get("description") {
                            m.insert("containerName".into(), d.clone());
                        }
                        let mut loc = Map::new();
                        loc.insert("uri".into(), i["uri"].clone());
                        if let Some(r) = i.get("range") {
                            loc.insert("range".into(), r.clone());
                        }
                        m.insert("location".into(), Value::Object(loc));
                        Value::Object(m)
                    })
                    .collect(),
            ),
            Err(_) => json!([]),
        }
    }

    async fn routes(&mut self, branch: &str, env: Option<&str>) -> F<Value> {
        let rows = navx::routes(&mut self.ws.envs, branch).await?;
        Ok(Value::Array(
            rows.into_iter()
                .filter(|r| env.is_none_or(|e| e.is_empty() || r["env"] == e))
                .map(|mut r| {
                    let hash = r["hash"].as_str().map(str::to_string);
                    let name = r["name"].as_str().unwrap_or("").to_string();
                    if let Some(h) = hash {
                        let u = if r["current"] == true { def_uri(branch, &name) } else { version_uri(&h, &name) };
                        r.insert("uri".into(), json!(u));
                    }
                    Value::Object(r)
                })
                .collect(),
        ))
    }

    async fn run_test(&mut self, uri: &str, name: &str) -> F<Value> {
        let c = self.ctx(uri, None).await?;
        let Some(h) = c.ns.get(name) else { return Err(shadow("missing", format!("no test named '{name}'"))) };
        let mut r = self.ws.envs.run_test(name, h).await?;
        self.ws.envs.say_why(&c.ns, std::slice::from_mut(&mut r)).await;
        Ok(serde_json::to_value(r).unwrap_or(Value::Null))
    }

    async fn code_lens(&mut self, uri: &str) -> F<Value> {
        static TEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^test\b").unwrap());
        let c = self.ctx(uri, None).await?;
        let branch = c.branch.clone().unwrap_or_else(|| self.default_branch());
        let mut lenses: Vec<Value> = vec![];
        for k in &c.doc.chunks {
            let Some(kname) = k.name.clone().filter(|n| !n.is_empty()) else { continue };
            let Some(hash) = k.marker.as_ref().map(|m| m.hash.clone()).or_else(|| c.ns.get(&kname).cloned()) else { continue };
            let name_site = c.sites.iter().find(|s| s.kind == SiteKind::Decl && s.line as i64 - 1 == k.keyword as i64);
            let at_pos = json!({ "line": k.keyword, "character": name_site.map_or(0, |s| s.col as i64 - 1) });
            let r = range(k.line as i64, 0, 0);
            let is_test = matches!(k.decl, Some(shadow_lang::surface::Decl::Test { .. })) || TEST.is_match(&k.text);
            if is_test {
                // A test: does the stored version pass, and what code does it exercise?
                let d = def_of(&self.ws.envs.cb, &hash)?;
                let mut exercised: Vec<String> = if matches!(*d, Def::Test(_)) {
                    let cb = &self.ws.envs.cb;
                    let used = cb.refers(&cb.naming(&c.ns), &kname, &hash).into_iter().filter(|(h, _)| !cb.is_type_hash(h));
                    used.flat_map(|(h, names)| names.into_iter().map(move |n| n.map_or_else(|| short_hash(&h), str::to_string))).collect()
                } else {
                    vec![]
                };
                js_sort(&mut exercised);
                exercised.dedup();
                let (pass, error) = match self.ws.envs.run_test(&kname, &hash).await {
                    Ok(mut t) => {
                        self.ws.envs.say_why(&c.ns, std::slice::from_mut(&mut t)).await;
                        (t.pass, t.error)
                    }
                    Err(e) => (false, Some(e.message())),
                };
                // There is room for one line. The others say what the values were.
                let why = || error.as_deref().and_then(|e| e.lines().next()).unwrap_or("undefined").to_string();
                let title = if pass { "✓ passes".to_string() } else { format!("✗ fails: {}", why()) };
                lenses.push(json!({ "range": r, "command": { "title": title, "command": "shadowlang.noop" } }));
                lenses.push(json!({
                    "range": r,
                    "command": if exercised.is_empty() {
                        json!({ "title": "tests no definitions", "command": "shadowlang.noop" })
                    } else {
                        json!({ "title": format!("tests {}", exercised.join(", ")), "command": "shadowlang.openNames", "arguments": [exercised, branch] })
                    },
                }));
                lenses.push(json!({ "range": r, "command": { "title": short_hash(&hash), "command": "shadowlang.noop" } }));
                continue;
            }
            let (callers, tests) = self.callers_and_tests(&c, &kname, &hash).await?;
            let n = callers.len();
            lenses.push(json!({ "range": r, "command": { "title": format!("{n} caller{}", if n == 1 { "" } else { "s" }), "command": "shadowlang.showReferences", "arguments": [uri, at_pos] } }));
            lenses.push(json!({
                "range": r,
                "command": if tests.is_empty() {
                    json!({ "title": "no tests", "command": "shadowlang.noop" })
                } else {
                    json!({ "title": format!("{} test{}", tests.len(), if tests.len() == 1 { "" } else { "s" }), "command": "shadowlang.showTests", "arguments": [kname, tests, branch] })
                },
            }));
            let deps = navx::deployments(&mut self.ws.envs, &mut self.reach, &hash).await.unwrap_or_default();
            let title = if deps.is_empty() {
                "not live".to_string()
            } else {
                format!("live: {}", deps.iter().map(|d| format!("{} {}", d.env, d.routes.join(", "))).collect::<Vec<_>>().join(" · "))
            };
            lenses.push(json!({ "range": r, "command": { "title": title, "command": "shadowlang.noop" } }));
            lenses.push(json!({ "range": r, "command": { "title": short_hash(&hash), "command": "shadowlang.noop" } }));
            if let (Some(m), Some(b)) = (&k.marker, &c.branch)
                && c.ns.get(&m.name) != Some(&m.hash)
            {
                lenses.push(json!({ "range": r, "command": { "title": "⚠ moved under you: compare", "command": "shadowlang.compare", "arguments": [m.name, m.hash, b] } }));
            }
        }
        Ok(Value::Array(lenses))
    }

    async fn code_actions(&mut self, uri: &str, diagnostics: &[Value]) -> F<Value> {
        let mut out: Vec<Value> = vec![];
        // `shadow fix` for the whole document: every fix marked safe to apply as is, that does not overlap another.
        #[derive(Clone)]
        struct FixEdit {
            line: f64,
            col: f64,
            end_line: f64,
            end_col: f64,
            text: Value,
        }
        let edit_of = |e: &Value| FixEdit {
            line: e["line"].as_f64().unwrap_or(f64::NAN),
            col: e["col"].as_f64().unwrap_or(f64::NAN),
            end_line: e["endLine"].as_f64().unwrap_or(f64::NAN),
            end_col: e["endCol"].as_f64().unwrap_or(f64::NAN),
            text: e.get("text").cloned().unwrap_or(Value::Null),
        };
        let lsp_edit = |e: &FixEdit| json!({ "range": { "start": { "line": num(e.line), "character": num(e.col) }, "end": { "line": num(e.end_line), "character": num(e.end_col) } }, "newText": e.text });
        let mut safe: Vec<Vec<FixEdit>> = vec![];
        let key = |e: &FixEdit| e.line * 1e6 + e.col;
        for d in self.last_diags.get(uri).into_iter().flatten() {
            let Some(f) = d.data.as_ref().and_then(|x| x.get("fixes")).and_then(Value::as_array).and_then(|fs| fs.iter().find(|x| js_truthy(&x["preferred"])))
            else {
                continue;
            };
            let edits: Vec<FixEdit> = f["edits"].as_array().into_iter().flatten().map(edit_of).collect();
            let clash = edits
                .iter()
                .any(|e| safe.iter().flatten().any(|o| (key(e) < o.end_line * 1e6 + o.end_col && key(o) < e.end_line * 1e6 + e.end_col) || key(e) == key(o)));
            if !clash {
                safe.push(edits);
            }
        }
        if !safe.is_empty() {
            let n = safe.len();
            let mut changes = Map::new();
            changes.insert(uri.to_string(), Value::Array(safe.iter().flatten().map(lsp_edit).collect()));
            out.push(json!({ "title": format!("Apply {n} safe fix{} in this file (shadow fix)", if n == 1 { "" } else { "es" }), "kind": "source.fixAll", "edit": { "changes": changes } }));
        }
        let c = self.ctx(uri, None).await?;
        let one = |edits: Vec<Value>| {
            let mut changes = Map::new();
            changes.insert(uri.to_string(), Value::Array(edits));
            json!({ "changes": changes })
        };
        for d in diagnostics {
            // Fixes the checker attached to the error (help with exact edits), safest first.
            for f in d.get("data").and_then(|x| x.get("fixes")).and_then(Value::as_array).into_iter().flatten() {
                let title = f["title"].as_str().map(str::to_string).unwrap_or_else(|| "undefined".into());
                let title = upper_first(&title);
                let edits: Vec<Value> = f["edits"].as_array().into_iter().flatten().map(|e| lsp_edit(&edit_of(e))).collect();
                out.push(json!({ "title": title, "kind": "quickfix", "diagnostics": [d], "isPreferred": js_truthy(&f["preferred"]), "edit": one(edits) }));
            }
            let data = d.get("data").cloned().unwrap_or(Value::Null);
            let Some(name) = data.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).map(str::to_string) else { continue };
            if d.get("code").and_then(Value::as_str) != Some("moved") || !truthy(&c.branch) {
                continue;
            }
            let branch = c.branch.clone().unwrap_or_default();
            let yours = data.get("yours").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let current = data.get("current").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            let Some(chunk) = c
                .doc
                .chunks
                .iter()
                .find(|k| k.marker.as_ref().is_some_and(|m| m.name == name))
                .or_else(|| c.doc.chunks.iter().find(|k| k.name.as_deref() == Some(name.as_str())))
            else {
                continue;
            };
            if let Some(cur) = &current {
                self.cb().preload([cur]).await?;
                let start = chunk.marker.as_ref().map_or(chunk.line, |m| m.line);
                let last_len = chunk.end.checked_sub(1).and_then(|i| c.doc.lines.get(i)).map_or(0, |l| len16(l));
                def_of(&self.ws.envs.cb, cur)?;
                let public = self.cb().doc_map(&branch).await?.public.contains(&name);
                let text = format!("//@ {name} {cur}\n{}", shadow_codebase::with_visibility(render_def(&self.ws.envs.cb, &c.ns, &name, cur), public));
                out.push(json!({
                    "title": format!("Take theirs: replace {name} with the version on {branch} now"),
                    "kind": "quickfix",
                    "diagnostics": [d],
                    "edit": one(vec![json!({ "range": { "start": { "line": start, "character": 0 }, "end": { "line": chunk.end as i64 - 1, "character": last_len } }, "newText": text })]),
                }));
                if let Some(m) = &chunk.marker {
                    let len = len16(&c.doc.lines[m.line]);
                    out.push(json!({
                        "title": format!("Keep mine: base {name} on the current version (your save will replace theirs)"),
                        "kind": "quickfix",
                        "diagnostics": [d],
                        "edit": one(vec![json!({ "range": { "start": { "line": m.line, "character": 0 }, "end": { "line": m.line, "character": len } }, "newText": format!("//@ {name} {cur}") })]),
                    }));
                }
            }
            if let (Some(y), Some(_)) = (&yours, &current) {
                out.push(json!({
                    "title": format!("Compare: what changed in {name} since you opened it"),
                    "kind": "quickfix",
                    "diagnostics": [d],
                    "command": { "title": "Compare", "command": "shadowlang.compare", "arguments": [name, y, branch] },
                }));
            }
        }
        Ok(Value::Array(out))
    }

    async fn completion(&mut self, uri: &str, p: &Value) -> F<Value> {
        static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_.']*$").unwrap());
        static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]").unwrap());
        let pos = position(p)?;
        let raw_pos = p["position"].clone();
        let text = self.docs.get(uri).map(|d| d.text.clone()).unwrap_or_default();
        let lines = split_lines(&text);
        let line = usize::try_from(pos.line).ok().and_then(|i| lines.get(i)).copied().unwrap_or("");
        let before = slice_to(line, pos.character.max(0) as usize);
        let prefix = PREFIX.find(before).map_or("", |m| m.as_str()).to_string();
        let c = self.ctx(uri, None).await?;
        let r = json!({ "start": { "line": pos.line, "character": pos.character - len16(&prefix) as i64 }, "end": raw_pos });
        let ok = |name: &str| name.starts_with(&prefix) || (!prefix.contains('.') && name.rsplit('.').next().unwrap_or("").starts_with(&prefix));
        let cb = &self.ws.envs.cb;
        let naming = cb.naming(&c.ns);
        let mut items: Vec<Value> = vec![];
        for (name, hash) in &c.ns {
            if !ok(name) {
                continue;
            }
            let d = def_of(cb, hash)?;
            if matches!(*d, Def::Test(_)) {
                continue;
            }
            items.push(json!({
                "label": name,
                "kind": if matches!(*d, Def::Type(_)) { COMPLETION_STRUCT } else { COMPLETION_FUNCTION },
                "detail": Navigator::sig_of(cb, &naming, &d, name),
                "textEdit": { "range": r, "newText": name },
                "filterText": name,
            }));
        }
        // Names the document's `use` lines make short: `page` for `ui.page`, `List.take` for `std.List.take`.
        for (full, hash) in &c.ns {
            let short = shadow_lang::print::shorten(full, &c.doc.imports);
            if short == *full || !ok(&short) {
                continue;
            }
            let d = def_of(cb, hash)?;
            if matches!(*d, Def::Test(_) | Def::Lib(_)) {
                continue;
            }
            items.push(json!({
                "label": short,
                "kind": if matches!(*d, Def::Type(_)) { COMPLETION_STRUCT } else { COMPLETION_FUNCTION },
                "detail": format!("{} ({full})", Navigator::sig_of(cb, &naming, &d, full)),
                "textEdit": { "range": r, "newText": short },
                "filterText": short,
            }));
        }
        let names = cb.names(&c.ns);
        for (name, b) in written_builtins() {
            if !LETTER.is_match(name) || name == "neg" || !ok(name) {
                continue;
            }
            items.push(json!({
                "label": name,
                "kind": COMPLETION_METHOD,
                "detail": format!("builtin {}", print_type(&b.sig, &names, None, &[])),
                "textEdit": { "range": r, "newText": name },
            }));
        }
        for name in tables().builtin_types.iter().chain(tables().typedefs.iter().map(|(n, _)| n)).filter(|n| ok(n)) {
            items.push(json!({
                "label": name,
                "kind": COMPLETION_STRUCT,
                "detail": "builtin type",
                "textEdit": { "range": r, "newText": name },
            }));
        }
        Ok(json!({ "isIncomplete": false, "items": items }))
    }

    // ---------- Shadowlang requests ----------

    async fn save(&mut self, uri: &str, text: &str) -> F<Value> {
        let su = parse_shadow_uri(uri);
        if su.as_ref().is_some_and(|s| truthy(&s.ns) || truthy(&s.hash)) {
            return Err(shadow("readonly", "this is a read-only view of an older version; open it on a branch to edit"));
        }
        let opts = SaveOptions {
            branch: Some(self.branch_of(uri, text)),
            author: self.ws.identity.clone(),
            intent: None,
            opened: self.docs.get(uri).map(|d| d.opened.clone()),
            lints: read_lints(&self.ws.root),
        };
        let r = save_workbench(&mut self.ws.envs.cb, text, &opts).await?;
        let open = self.docs.contains_key(uri);
        if let (SaveResult::Saved { text, .. }, Some(d)) = (&r, self.docs.get_mut(uri)) {
            d.text = text.clone();
            d.opened = opened_texts(&split_doc(text, "main"));
        }
        if open {
            self.schedule(uri);
        }
        Ok(r.to_json())
    }

    async fn find(&mut self, query: &str, branch: &str, env: Option<&str>) -> F<(&'static str, Vec<Value>)> {
        let q = parse_query(query);
        let (_, ns) = Navigator::new(&mut self.ws.envs).ns(branch).await?;
        if let Query::Route { method, path } = &q {
            let hits = Navigator::new(&mut self.ws.envs).find_route(method.as_deref(), path, env, branch).await?;
            let items = hits
                .iter()
                .map(|h| {
                    let uri = h.hash.as_ref().map(|hash| if ns.get(&h.name) == Some(hash) { def_uri(branch, &h.name) } else { version_uri(hash, &h.name) });
                    let mut m = Map::new();
                    m.insert("label".into(), json!(format!("{} → {}", h.route, h.name)));
                    let reaches = if h.near { String::new() } else { format!(" · reaches {}", counted(h.reaches.len(), "definition")) };
                    m.insert("description".into(), json!(format!("{} · {}{reaches}", h.env, route_status(h))));
                    m.insert("kind".into(), json!(SYM_EVENT));
                    m.insert("name".into(), json!(h.name));
                    m.insert("hash".into(), json!(h.hash));
                    m.insert("reaches".into(), json!(h.reaches));
                    if let Some(u) = uri {
                        m.insert("uri".into(), json!(u));
                    }
                    m.insert("range".into(), range(1, 3, len16(&h.name) as i64));
                    Value::Object(m)
                })
                .collect();
            return Ok(("route", items));
        }
        let cb = &self.ws.envs.cb;
        let (kind, hits) = match &q {
            Query::Type(t) => ("type", Navigator::find_by_type(cb, &ns, t, 50)?),
            Query::Effect(e) => ("effect", Navigator::find_by_effect(cb, &ns, e)?),
            Query::Name(n) => ("name", Navigator::find_by_name(cb, &ns, n, 50)),
            Query::Route { .. } => unreachable!("handled above"),
        };
        let items = hits
            .iter()
            .map(|h| {
                let sym = Self::hit_to_symbol(branch, h);
                let mut m = Map::new();
                m.insert("label".into(), json!(h.name));
                m.insert(
                    "description".into(),
                    json!(match &h.why {
                        Some(w) if !w.is_empty() => format!("{} · {w}", h.sig),
                        _ => h.sig.clone(),
                    }),
                );
                m.insert("kind".into(), json!(sym.as_ref().map_or(SYM_FUNCTION, |s| s.0)));
                m.insert("name".into(), json!(h.name));
                if let Some(hash) = &h.hash {
                    m.insert("hash".into(), json!(hash));
                }
                m.insert("builtin".into(), json!(h.kind == "builtin"));
                if let Some((_, u, r)) = sym {
                    m.insert("uri".into(), json!(u));
                    m.insert("range".into(), r);
                }
                Value::Object(m)
            })
            .collect();
        Ok((kind, items))
    }

    async fn workbench(&mut self, p: &Value) -> F<Value> {
        static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^A-Za-z0-9.]+").unwrap());
        let branch = opt_str(p, "branch").unwrap_or_else(|| self.default_branch());
        let (_, ns) = Navigator::new(&mut self.ws.envs).ns(&branch).await?;
        let mut entries: Vec<WorkbenchEntry> = vec![];
        let title;
        let slug;
        let names: Vec<String> = p
            .get("names")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect())
            .unwrap_or_default();
        let callers_of = opt_str(p, "callersOf").filter(|s| !s.is_empty());
        let query = opt_str(p, "query").filter(|s| !s.is_empty());
        if !names.is_empty() {
            entries = names.iter().map(WorkbenchEntry::new).collect();
            title = format!("pulled in: {}", names.join(", "));
            slug = names[0].clone();
        } else if let Some(of) = callers_of {
            let Some(hash) = ns.get(&of).cloned() else { return Err(shadow("missing", format!("no definition named '{of}'"))) };
            let ns_hash = self.cb().ns_hash_of(&branch).await?;
            let callers = self.callers_index(&ns_hash).await?.of(&ns, &of, &hash).to_vec();
            entries.push(WorkbenchEntry::new(&of));
            entries.extend(callers.iter().map(|n| WorkbenchEntry::note(n, format!("uses {of}"))));
            title = format!("{of} and everything that uses it");
            slug = format!("{of}-callers");
        } else if let Some(q) = query {
            let s = SLUG.replace_all(&q, "-").to_string();
            let s = s.strip_prefix('-').unwrap_or(&s);
            let s = s.strip_suffix('-').unwrap_or(s);
            slug = if s.is_empty() { "query".into() } else { s.to_string() };
            title = format!("query: {q}");
            match parse_query(&q) {
                Query::Route { method, path } => {
                    for h in Navigator::new(&mut self.ws.envs).find_route(method.as_deref(), &path, None, &branch).await? {
                        entries.push(WorkbenchEntry::note(
                            &h.name,
                            format!("handles {} in {}{}", h.route, h.env, if h.live { "" } else { " (not promoted yet)" }),
                        ));
                        for r in &h.reaches {
                            if *r != h.name && ns.contains_key(r) {
                                entries.push(WorkbenchEntry::note(r, format!("reached from {}", h.route)));
                            }
                        }
                    }
                }
                other => {
                    let cb = &self.ws.envs.cb;
                    let hits = match &other {
                        Query::Type(t) => Navigator::find_by_type(cb, &ns, t, 50)?,
                        Query::Effect(e) => Navigator::find_by_effect(cb, &ns, e)?,
                        Query::Name(n) => Navigator::find_by_name(cb, &ns, n, 50),
                        Query::Route { .. } => unreachable!("handled above"),
                    };
                    entries = hits
                        .into_iter()
                        .filter(|h| h.hash.is_some())
                        .take(30)
                        .map(|h| WorkbenchEntry { name: h.name, notes: h.why.filter(|w| !w.is_empty()).into_iter().collect(), hash: None })
                        .collect();
                }
            }
        } else {
            return Err(shadow("usage", "workbench needs names, callersOf or query"));
        }
        let text = render_workbench(&mut self.ws.envs.cb, &branch, &entries, if title.is_empty() { None } else { Some(&title) }).await?;
        Ok(json!({ "text": text, "title": title, "suggestedName": format!("{slug}.shd") }))
    }
}

/// A whole number as an integer (as JavaScript prints it), anything else as it is.
fn num(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 {
        json!(f as i64)
    } else if f.is_finite() {
        json!(f)
    } else {
        Value::Null
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `s.replace(/^./, (ch) => ch.toUpperCase())`.
fn upper_first(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) if c != '\n' && c != '\r' && c != '\u{2028}' && c != '\u{2029}' => format!("{}{}", c.to_uppercase(), cs.as_str()),
        _ => s.to_string(),
    }
}

fn severity(s: &str) -> u32 {
    match s {
        "error" => 1,
        "warning" => 2,
        _ => 3,
    }
}

fn lsp_diag(start: (usize, usize), end: (usize, usize), d: &Diag) -> Value {
    let mut m = Map::new();
    m.insert("range".into(), json!({ "start": { "line": start.0, "character": start.1 }, "end": { "line": end.0, "character": end.1 } }));
    m.insert("severity".into(), json!(severity(&d.severity)));
    m.insert("code".into(), json!(d.code));
    m.insert("source".into(), json!("shadow"));
    m.insert("message".into(), json!(d.message));
    if let Some(x) = &d.data {
        m.insert("data".into(), x.clone());
    }
    Value::Object(m)
}

pub(crate) fn to_lsp_diag(d: &Diag, lines: &[&str]) -> Value {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[?]?[A-Za-z0-9_.']+").unwrap());
    let text = lines.get(d.line).copied().unwrap_or("");
    let mut start = d.col.unwrap_or_else(|| len16(text) - len16(text.trim_start()));
    let mut end = len16(text);
    if let (Some(col), Some(el), Some(ec)) = (d.col, d.end_line, d.end_col)
        && (el > d.line || ec > col)
    {
        // The checker knows the exact span.
        return lsp_diag((d.line, col), (el, ec), d);
    }
    if let Some(col) = d.col {
        let m = WORD.find(slice_from(text, col));
        end = col + m.map_or(1, |m| len16(m.as_str()));
    }
    if end <= start {
        start = 0;
        end = len16(text).max(1);
    }
    lsp_diag((d.line, start), (d.line, end), d)
}

// ---------- framing ----------

/// Read framed messages (Content-Length headers) and pass each parsed one on, until the input ends.
async fn read_messages<I: AsyncRead + Unpin>(mut input: I, tx: mpsc::UnboundedSender<Value>) {
    static LEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)Content-Length:\s*(\d+)").unwrap());
    let mut buf: Vec<u8> = vec![];
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match input.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&buf[..sep]).to_string();
            let Some(len) = LEN.captures(&header).and_then(|c| c[1].parse::<usize>().ok()) else {
                buf.drain(..sep + 4);
                continue;
            };
            if buf.len() < sep + 4 + len {
                break;
            }
            let body = String::from_utf8_lossy(&buf[sep + 4..sep + 4 + len]).to_string();
            buf.drain(..sep + 4 + len);
            if let Ok(msg) = serde_json::from_str::<Value>(&body)
                && tx.send(msg).is_err()
            {
                return;
            }
        }
    }
}

async fn write_messages<O: AsyncWrite + Unpin>(out: &mut O, msgs: Vec<Value>) -> std::io::Result<()> {
    if msgs.is_empty() {
        return Ok(());
    }
    for m in msgs {
        let body = serde_json::to_string(&m).unwrap_or_default();
        out.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes()).await?;
        out.write_all(body.as_bytes()).await?;
    }
    out.flush().await
}

/// Serve one client over a byte stream until it sends `exit` or the input ends.
pub async fn serve<I, O>(server: &mut Server, input: I, mut output: O) -> std::io::Result<()>
where
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin,
{
    let (tx, mut rx) = mpsc::unbounded_channel();
    let reader = tokio::spawn(read_messages(input, tx));
    loop {
        let next = server.next_timer();
        tokio::select! {
            msg = rx.recv() => match msg {
                None => break,
                Some(m) => {
                    let flow = server.dispatch(m).await;
                    write_messages(&mut output, server.take_outbox()).await?;
                    if matches!(flow, Flow::Exit) {
                        break;
                    }
                }
            },
            _ = tokio::time::sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                server.fire_timers(Instant::now()).await;
                write_messages(&mut output, server.take_outbox()).await?;
            }
        }
    }
    reader.abort();
    write_messages(&mut output, server.take_outbox()).await
}
