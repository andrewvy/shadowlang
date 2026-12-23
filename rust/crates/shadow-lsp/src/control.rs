//! Controls for driving Shadow from an editor:
//! branches, environments, promotion with approval, rollback, tests and runs.
//! The language server exposes each as a `shadow/...` request; every one is the
//! same operation the CLI performs, signed as the editor's identity.

use crate::LspWorkspace;
use crate::format::format_edit;
use serde_json::{Map, Value, json};
use shadow_codebase::{EditRequest, NsMap, PatchOp};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_core::{nested, short_hash};
use shadow_deploy::brings;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::look::Look;
use shadow_deploy::records::{Entries, Evidence};
use shadow_deploy::review::format_review;
use shadow_deploy::tables::{self, Done};
use shadow_deploy::util::iso_now;
use std::sync::Arc;

type Error = Box<ShadowError>;
type R<T> = Result<T, Error>;

fn err(code: &str, message: impl Into<String>) -> Error {
    Box::new(ShadowError::simple(code, message))
}

fn to_v<T: serde::Serialize + ?Sized>(x: &T) -> Value {
    serde_json::to_value(x).unwrap_or(Value::Null)
}

pub const CONTROL_METHODS: &[&str] = &[
    "shadow/branches",
    "shadow/fork",
    "shadow/merge",
    "shadow/diff",
    "shadow/log",
    "shadow/envs",
    "shadow/env/create",
    "shadow/env/set",
    "shadow/check",
    "shadow/promote",
    "shadow/rollback",
    "shadow/requests",
    "shadow/review",
    "shadow/test",
    "shadow/run",
    "shadow/rename",
    "shadow/delete",
];

// ---------- reading params as JavaScript would ----------

/// `String(v)` (or `${v}`) for a JSON value; a missing value reads "undefined".
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(v @ Value::Number(_)) => shadow_runtime::value::stringify(v),
        Some(Value::Array(a)) => a.iter().map(|x| if x.is_null() { String::new() } else { js_string(Some(x)) }).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `p[k]` as text.
fn arg(p: &Value, k: &str) -> String {
    js_string(p.get(k))
}

/// `p[k] ?? dflt` as text.
fn arg_or(p: &Value, k: &str, dflt: &str) -> String {
    match p.get(k) {
        None | Some(Value::Null) => dflt.to_string(),
        v => js_string(v),
    }
}

/// `!!p[k]`.
fn truthy(p: &Value, k: &str) -> bool {
    match p.get(k) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `p[k] ?? {}` as routes.
fn routes_of(p: &Value, k: &str) -> Entries {
    p.get(k).and_then(Value::as_object).into_iter().flatten().map(|(r, v)| (r.clone(), js_string(Some(v)))).collect()
}

/// Grants as a list or a comma-separated string; absent stays absent.
fn grants_of(g: Option<&Value>) -> Option<Vec<String>> {
    let items: Vec<String> = match g? {
        Value::Null => return None,
        Value::Array(a) => a.iter().map(|x| js_string(Some(x))).collect(),
        other => js_string(Some(other)).split(',').map(str::to_string).collect(),
    };
    Some(items.iter().map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
}

// ---------- helpers ----------

async fn ns_of(ws: &mut LspWorkspace, r: &str) -> R<NsMap> {
    let h = ws.envs.cb.ns_hash_of(r).await?;
    ws.envs.cb.get_ns(&h).await
}

/// A promote that waits for people: the request, and a link they can open to approve it.
async fn pending_result(ws: &LspWorkspace, e: &ShadowError) -> Value {
    let request = js_string(e.detail.get("request"));
    let env = js_string(e.detail.get("env"));
    let link = match &ws.hub {
        Some(h) => h.approval_link(&env, &request).await.ok(),
        None => None,
    };
    let mut out = Map::new();
    out.insert("status".into(), json!("pending"));
    for k in ["request", "env", "needs", "approvedBy"] {
        if let Some(v) = e.detail.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    out.insert("link".into(), json!(link));
    out.insert("message".into(), json!(e.message()));
    out.insert("command".into(), json!(format!("shadow approve {request}")));
    Value::Object(out)
}

/// A Request argument: "GET /path?x=1" or {"method":"POST","path":"/x","body":"..."}.
/// Copied from shadow-cli/src/main.rs (`request_from_arg`); should move to a library crate.
fn request_from_arg(a: &str) -> R<shadow_runtime::Value> {
    let t = a.trim();
    let bad =
        || err("usage", format!("a Request argument looks like \"GET /path?x=1\" or {{\"method\":\"POST\",\"path\":\"/x\",\"body\":\"...\"}}, got '{a}'"));
    if t.starts_with('{') {
        let o: Value = serde_json::from_str(t).map_err(|_| bad())?;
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
        return Ok(shadow_runtime::http::make_request(
            if method.is_empty() { "GET" } else { &method },
            if path.is_empty() { "/" } else { &path },
            &body,
            headers,
            params,
        ));
    }
    let re = regex::Regex::new(r"^([A-Za-z]+)\s+(\S+)(?:\s+([\s\S]*))?$").expect("a regex");
    let m = re.captures(t).ok_or_else(bad)?;
    Ok(shadow_runtime::http::make_request(&m[1], &m[2], m.get(3).map_or("", |x| x.as_str()), vec![], vec![]))
}

fn op_line(o: &PatchOp) -> String {
    match o {
        PatchOp::Rename { from, to, .. } => format!("→ {from} renamed to {to}"),
        PatchOp::Add { name, .. } => format!("+ {name}"),
        PatchOp::Replace { name, .. } => format!("~ {name}"),
        PatchOp::Propagate { name, .. } => format!("↻ {name}"),
        PatchOp::Delete { name, .. } => format!("- {name}"),
        PatchOp::Open { .. } | PatchOp::Close { .. } => o.line(),
    }
}

pub async fn control(ws: &mut LspWorkspace, method: &str, p: &Value) -> R<Value> {
    let empty = Value::Object(Map::new());
    let p = if p.is_null() { &empty } else { p };
    let me = ws.identity.clone();
    let look = Look { me: Some(me.clone()), ..Look::default() };
    match method {
        // ---------- branches ----------
        "shadow/branches" => {
            let mut out = vec![];
            for name in ws.envs.cb.branches().await? {
                // Listed a moment ago; one deleted since is skipped.
                let Some((b, _)) = ws.envs.cb.get_branch(&name).await? else { continue };
                let last = match &b.head {
                    Some(h) => {
                        let head = ws.envs.cb.get_patch(h).await?;
                        json!({ "author": head.author, "intent": head.intent, "time": head.time })
                    }
                    None => Value::Null,
                };
                out.push(json!({ "name": name, "ns": b.ns, "seq": b.seq, "last": last }));
            }
            Ok(json!(out))
        }
        "shadow/fork" => {
            let (from, to) = (arg(p, "from"), arg(p, "to"));
            let ptr = ws.envs.cb.fork(&from, &to).await?;
            Ok(json!({ "message": format!("forked {from} -> {to} at {}", short_hash(&ptr.ns)), "ns": ptr.ns }))
        }
        "shadow/merge" => {
            let (from, into) = (arg(p, "from"), arg(p, "into"));
            let r = ws.envs.cb.merge(&from, &into, &me).await?;
            let message = if r.noop { format!("nothing to merge: {into} already has everything from {from}") } else { format!("merged {from} into {into}") };
            Ok(json!({ "message": message, "text": format_edit(&r), "result": to_v(&r) }))
        }
        "shadow/diff" => {
            let a = ns_of(ws, &arg(p, "a")).await?;
            let b = ns_of(ws, &arg(p, "b")).await?;
            let mut names: Vec<&String> = a.keys().chain(b.keys()).collect::<indexmap::IndexSet<_>>().into_iter().collect();
            names.sort_by(|x, y| shadow_core::hash::utf16_cmp(x, y));
            let mut rows = vec![];
            for n in names {
                match (a.get(n), b.get(n)) {
                    (x, y) if x == y => {}
                    (None, Some(to)) => rows.push(json!({ "op": "+", "name": n, "to": to })),
                    (Some(from), None) => rows.push(json!({ "op": "-", "name": n, "from": from })),
                    (Some(from), Some(to)) => rows.push(json!({ "op": "~", "name": n, "from": from, "to": to })),
                    (None, None) => {}
                }
            }
            Ok(json!(rows))
        }
        "shadow/log" => {
            let limit = match p.get("limit") {
                None | Some(Value::Null) => 50,
                Some(v) => v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                    .map_or(usize::MAX, |f| if f.is_nan() { usize::MAX } else { f.max(0.0).ceil() as usize }),
            };
            let log = ws.envs.cb.log(&arg_or(p, "branch", "main"), limit).await?;
            let rows: Vec<Value> = log
                .iter()
                .map(|x| {
                    json!({
                        "hash": x.hash,
                        "time": x.patch.time,
                        "author": x.patch.author,
                        "intent": x.patch.intent,
                        "ops": x.patch.ops.iter().map(op_line).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!(rows))
        }

        // ---------- environments ----------
        "shadow/envs" => {
            let mut out = vec![];
            for env in ws.envs.list().await? {
                // Listed a moment ago; one gone since is skipped.
                let Some((r, _)) = ws.envs.get(&env).await? else { continue };
                let strict = ws.envs.rule(&env).await?.is_some();
                let staged = ws.envs.staged_routes(&r).await?;
                out.push(json!({
                    "env": env,
                    "seq": r.seq,
                    "ns": r.ns,
                    "signer": r.signer,
                    "grants": r.config.grants,
                    "routes": r.config.routes,
                    "entries": r.entries,
                    "history": r.history,
                    "strict": strict,
                    "staged": to_v(&staged),
                }));
            }
            Ok(json!(out))
        }
        "shadow/env/create" => {
            let env = arg(p, "env");
            let r = ws.envs.create(&env, Some(routes_of(p, "routes")), Some(grants_of(p.get("grants")).unwrap_or_default()), None, &me).await?;
            Ok(
                json!({ "message": format!("created {env}: grants {{{}}}, {} route{}", r.config.grants.join(", "), r.config.routes.len(), if r.config.routes.len() == 1 { "" } else { "s" }) }),
            )
        }
        "shadow/env/set" => {
            let env = arg(p, "env");
            let Some((cur, _)) = ws.envs.get(&env).await? else { return Err(err("missing", format!("no environment {env}"))) };
            let cur = cur.config;
            let mut routes = cur.routes.clone();
            routes.extend(routes_of(p, "routes"));
            for r in p.get("removeRoutes").and_then(Value::as_array).into_iter().flatten() {
                routes.shift_remove(&js_string(Some(r)));
            }
            let grants = grants_of(p.get("grants")).unwrap_or(cur.grants);
            let r = ws.envs.configure(&env, Some(routes), Some(grants), None, &me, None).await?;
            let st = ws.envs.staged_routes(&r).await?;
            let n = st.added.len() + st.removed.len() + st.changed.len();
            let tail = if n != 0 { format!("; {n} route change(s) staged, live at the next promote") } else { String::new() };
            Ok(json!({ "message": format!("updated {env}: grants {{{}}}{tail}", r.config.grants.join(", ")), "staged": to_v(&st) }))
        }
        "shadow/check" => {
            let (ns_hash, held) = ws.envs.version_of(&arg_or(p, "from", "main")).await?;
            let (evidence, ..) = ws.envs.evaluate(&arg(p, "env"), &ns_hash, &PromoteOptions { held, ..Default::default() }).await?;
            let way = ws.envs.way(evidence.from.as_deref(), &evidence.to).await;
            Ok(json!({ "blocked": evidence.blocked, "text": brings::checked(&look, &evidence, way.as_ref()), "evidence": to_v(&evidence) }))
        }
        "shadow/promote" => {
            let env = arg(p, "env");
            let (ns_hash, held) = ws.envs.version_of(&arg_or(p, "from", "main")).await?;
            if truthy(p, "approve") {
                return Err(err(
                    "auth",
                    "the editor cannot approve: approval needs a person's security key or passkey. Promote, then approve the pending request with the approval link or 'shadow approve'.",
                ));
            }
            let opts = PromoteOptions { one_way: truthy(p, "oneWay"), held, ..Default::default() };
            let since = iso_now();
            match ws.envs.promote(&env, &ns_hash, &me, opts).await {
                Ok(r) => {
                    let done = Done { record: &r.record, got: r.changed().then_some(&r.evidence), since: &since };
                    let message = [vec![r.did(&look)], tables::lines(&*ws.store, done).await].concat().join("; ");
                    let way = if r.changed() { ws.envs.way(r.evidence.from.as_deref(), &r.evidence.to).await } else { None };
                    Ok(json!({ "status": "promoted", "message": message, "text": brings::done(&look, &r, way.as_ref(), false) }))
                }
                Err(e) if e.code == "blocked" => {
                    let h = js_string(e.detail.get("evidence"));
                    let o = ws
                        .store
                        .get(&format!("evidence/{h}"))
                        .await
                        .map_err(|e| err("store", e.to_string()))?
                        .ok_or_else(|| err("missing", format!("no evidence {h}")))?;
                    let evidence: Evidence = nested::from_str(&o.body).map_err(|e| err("integrity", e.to_string()))?;
                    Ok(json!({
                        "status": "blocked",
                        "message": format!("{env} was not promoted: {}", evidence.blocked.join("; ")),
                        "text": brings::blocked(&look, &evidence),
                        "blocked": evidence.blocked,
                    }))
                }
                Err(e) if e.code == "pending" => Ok(pending_result(ws, &e).await),
                Err(e) => Err(e),
            }
        }
        "shadow/rollback" => {
            let env = arg(p, "env");
            let since = iso_now();
            match ws.envs.rollback(&env, None, &me, None).await {
                Ok(r) => {
                    let got = tables::evidence(&*ws.store, &r).await?;
                    let done = Done { record: &r, got: got.as_ref(), since: &since };
                    let did = look.done(&format!("{env} is back on {}", look.version(r.ns.as_deref().unwrap_or_default())));
                    let message = [vec![did], tables::lines(&*ws.store, done).await].concat().join("; ");
                    Ok(json!({ "status": "rolledback", "message": message }))
                }
                Err(e) if e.code == "pending" => Ok(pending_result(ws, &e).await),
                Err(e) => Err(e),
            }
        }
        "shadow/requests" => {
            let env = match p.get("env") {
                None | Some(Value::Null) => None,
                v => Some(js_string(v)),
            };
            let mut out = vec![];
            for r in ws.envs.pending_requests(env.as_deref()).await? {
                let by: indexmap::IndexSet<String> = ws.envs.approvals_for(&r.env, &r.id).await?.into_iter().map(|a| a.principal).collect();
                let mut v = to_v(&r);
                v["approvedBy"] = json!(by.into_iter().collect::<Vec<_>>());
                out.push(v);
            }
            Ok(json!(out))
        }
        "shadow/review" => {
            let (env, id) = (arg(p, "env"), arg(p, "id"));
            let review = ws.envs.review(&env, &id).await?;
            let link = match &ws.hub {
                Some(h) => h.approval_link(&env, &id).await.ok(),
                None => None,
            };
            Ok(json!({
                "text": format_review(&review),
                "matches": review.matches,
                "request": to_v(&review.request),
                "link": link,
                "command": format!("shadow approve {id}"),
            }))
        }

        // ---------- codebase ----------
        "shadow/test" => {
            let ns = ns_of(ws, &arg_or(p, "branch", "main")).await?;
            let r = ws.envs.run_tests(&ns).await?;
            let failed: Vec<&str> = r.iter().filter(|t| !t.pass).map(|t| t.name.as_str()).collect();
            let tail = if failed.is_empty() { String::new() } else { format!("; failing: {}", failed.join(", ")) };
            Ok(json!({ "results": to_v(&r), "message": format!("{}/{} tests pass{tail}", r.len() - failed.len(), r.len()) }))
        }
        "shadow/run" => {
            let ns = ns_of(ws, &arg_or(p, "branch", "main")).await?;
            let (name, hash) = ws.envs.cb.lookup(&ns, &arg(p, "name")).await?;
            let def = ws.envs.cb.get_def(&hash).await?;
            let td = match &*def {
                Def::Fn(td) | Def::Test(td) => td,
                Def::Type(_) => return Err(err("usage", format!("{name} is a type, not a function"))),
                Def::Table(_) => return Err(err("usage", format!("{name} is a table, not a function"))),
                Def::Lib(_) => return Err(err("usage", format!("{name} is a lib, not a function"))),
            };
            let params: Vec<Type> = match &td.sig {
                Type::Fn { params, .. } => params.clone(),
                _ => vec![],
            };
            let raw: Vec<String> = match p.get("args") {
                None | Some(Value::Null) => vec![],
                Some(Value::Array(a)) => a.iter().map(|x| js_string(Some(x))).collect(),
                Some(other) => return Err(err("usage", format!("args must be a list of strings, got {other}"))),
            };
            if raw.len() != params.len() {
                return Err(err("usage", format!("{name} takes {} argument(s), got {}", params.len(), raw.len())));
            }
            let mut args = vec![];
            for (i, (a, t)) in raw.iter().zip(&params).enumerate() {
                args.push(match t {
                    Type::Text => shadow_runtime::Value::text(a),
                    Type::Request => request_from_arg(a)?,
                    _ => {
                        let j: Value = serde_json::from_str(a).map_err(|_| err("usage", format!("argument {} of {name} is not valid JSON: {a}", i + 1)))?;
                        shadow_runtime::from_json(&j).map_err(|e| err("usage", e))?
                    }
                });
            }
            ws.envs.cb.storage_closure([hash.as_str()]).await?;
            let defs = shadow_runtime::handlers::FrozenDefs::of(&ws.envs.cb);
            let res = shadow_store::off_thread(move || {
                let handler = Arc::new(shadow_runtime::TestHandler::new(Some(defs.clone())));
                let rt = shadow_runtime::Runtime::new(defs, shadow_runtime::RuntimeOptions { handler, granted: None, fuel: None });
                let v = rt.call(&hash, args)?;
                let value = match v.as_str() {
                    Some(s) => s.to_string(),
                    None => shadow_runtime::show_value(&v),
                };
                let effects: Vec<String> = rt.events().into_iter().map(|e| e.op).collect();
                Ok::<_, Error>((value, effects))
            })
            .await
            .map_err(|e| err("runtime", e))?;
            let (value, effects) = res?;
            Ok(json!({ "value": value, "effects": effects }))
        }
        "shadow/rename" => {
            let (from, to) = (arg(p, "from"), arg(p, "to"));
            let req = EditRequest { renames: vec![(from.clone(), to.clone())], author: me, ..Default::default() };
            let r = ws.envs.cb.edit(&arg_or(p, "branch", "main"), &req).await?;
            Ok(json!({ "message": format!("renamed {from} to {to}; no hash changed"), "text": format_edit(&r) }))
        }
        "shadow/delete" => {
            let name = arg(p, "name");
            let req = EditRequest { deletes: vec![name.clone()], author: me, ..Default::default() };
            let r = ws.envs.cb.edit(&arg_or(p, "branch", "main"), &req).await?;
            Ok(json!({ "message": format!("deleted {name}"), "text": format_edit(&r) }))
        }
        _ => Err(err("usage", format!("unknown control {method}"))),
    }
}
