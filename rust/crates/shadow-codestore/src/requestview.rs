//! Merge requests below a store: `GET /v1/requests[?state=open|merged|closed][&approvals=1]`,
//! `GET /v1/requests/<n>` (what the request's page shows), `POST /v1/requests` (open one) and
//! `POST /v1/requests/<n>/<comment|looks-good|revise|close|reopen|merge>`.
//!
//! Reading needs read scope; the rest needs write or admin. A request's `author` is the
//! token's principal and `responsible` the person answerable for it, whatever the body says.
//! The records and their rules are shadow_deploy::requests; the guard checks raw writes to
//! `requests/` the same way, so a client writing them itself can't do more than these can.
//!
//! A merge into a branch the trust log gives a rule needs the approvals that rule asks for
//! (`mergeapprovals/<n>/..`, written through the store API, which checks each signature, or
//! by the store's approval page). `?approvals=1` adds, for each open request, where its
//! target's rule stands (`approval`), so a list can show who is waiting on whom. Reading one
//! open request runs its checks on the result of merging it now (`checks`: typecheck and the
//! tests, through the test cache).

use crate::service::{Body, ProjectService, TokenRecord, json_res};
use hyper::Response;
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_deploy::requests::{self, Opening};
use std::collections::HashMap;
use std::time::Duration;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

/// A request that takes longer is dropped.
const DEADLINE: Duration = Duration::from_secs(30);
/// The most time a request's tests may take when its page is read.
const CHECKS_BUDGET_MS: i64 = 10_000;
/// Longest body accepted.
const MAX_BODY: usize = 64 * 1024;

fn may_write(tok: &TokenRecord) -> bool {
    tok.scopes.iter().any(|s| s == "write" || s == "admin")
}

fn may_read(tok: &TokenRecord) -> bool {
    may_write(tok) || tok.scopes.iter().any(|s| s == "read")
}

fn text(b: &Value, k: &str) -> String {
    b.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Answer a `/v1/requests` call; None if `p` isn't one.
pub(crate) async fn handle(
    svc: &ProjectService,
    tok: &TokenRecord,
    method: &str,
    p: &str,
    query: &HashMap<String, String>,
    body: &str,
) -> R<Option<Response<Body>>> {
    let Some(rest) = p.strip_prefix("/v1/requests") else { return Ok(None) };
    let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let number = |s: &str| requests::number_of_key(&format!("requests/{s}")).ok_or_else(|| err("missing", format!("no request {s}")));
    if method == "GET" {
        if !may_read(tok) {
            return Err(err("guard", format!("token {} may not read requests", tok.principal)));
        }
        let work = async {
            let mut slot = svc.code.lock().await;
            if slot.is_none() {
                *slot = Some(svc.code_reader()?);
            }
            let Some(envs) = slot.as_mut() else { return Err(err("internal", "no code reader")) };
            let trust = envs.trust().await?;
            match parts.as_slice() {
                [] => {
                    let state = query.get("state").map(String::as_str).filter(|s| *s != "all");
                    let list = requests::list(envs.cb.store.as_ref(), state).await?;
                    let with = query.get("approvals").is_some_and(|v| v == "1");
                    let mut out = vec![];
                    for r in list {
                        let mut v = json!(r);
                        if with && r.state == "open" && trust.as_ref().is_some_and(|t| t.branch_rule(&r.target).is_some()) {
                            let heads = r.revisions.last().map(|l| l.heads.clone()).unwrap_or_default();
                            if let Ok(p) = envs.cb.preview(&r.target, &heads).await {
                                let given = requests::approvals(envs.cb.store.as_ref(), r.n).await?;
                                if let Some(a) = requests::approval_state(trust.as_deref(), &r, &p.changes, &given, shadow_deploy::util::now_ms()) {
                                    v["approval"] = json!(a);
                                }
                            }
                        }
                        out.push(v);
                    }
                    Ok(json!({ "requests": out }))
                }
                [n] => {
                    let mut v = requests::view(&mut envs.cb, trust.as_deref(), number(n)?).await?;
                    // Checks on the result, within a budget: a slow test fails as out of time.
                    envs.set_test_budget(Some(CHECKS_BUDGET_MS));
                    let checks = requests::checks(envs, &v).await;
                    envs.set_test_budget(None);
                    v.checks = checks?;
                    Ok(serde_json::to_value(v).expect("view json"))
                }
                _ => Err(err("missing", format!("no such endpoint {p}"))),
            }
        };
        return match tokio::time::timeout(DEADLINE, work).await {
            Ok(v) => Ok(Some(json_res(200, &v?))),
            Err(_) => {
                if let Ok(mut slot) = svc.code.try_lock() {
                    *slot = None;
                }
                Err(err("unavailable", format!("reading the request took longer than {} seconds", DEADLINE.as_secs())))
            }
        };
    }
    if method != "POST" {
        return Ok(None);
    }
    if !may_write(tok) {
        return Err(err("guard", format!("token {} may not change requests", tok.principal)));
    }
    if body.len() > MAX_BODY {
        return Err(err("usage", "the body is too long"));
    }
    let b: Value = if body.trim().is_empty() { json!({}) } else { serde_json::from_str(body).map_err(|e| err("usage", e.to_string()))? };
    let who = tok.principal.clone();
    let responsible = tok.responsible().to_string();
    let mut envs = svc.envs.lock().await;
    let trust = envs.trust().await?;
    let cb = &mut envs.cb;
    let v = match parts.as_slice() {
        [] => {
            let o = Opening {
                source: text(&b, "source"),
                target: b.get("target").and_then(Value::as_str).unwrap_or("main").to_string(),
                title: text(&b, "title"),
                description: text(&b, "description"),
            };
            json!(requests::open(cb, &o, &who, Some(&responsible)).await?)
        }
        [n, op] => {
            let n = number(n)?;
            match *op {
                "comment" => {
                    let (name, hash) = (text(&b, "name"), text(&b, "hash"));
                    let about = (!name.is_empty()).then_some((name.as_str(), hash.as_str()));
                    json!(requests::comment(cb.store.as_ref(), n, &who, Some(&responsible), &text(&b, "text"), about).await?)
                }
                "looks-good" => json!(requests::looks_good(cb.store.as_ref(), n, &who).await?),
                "revise" => json!(requests::revise(cb, n, &who).await?),
                "close" => json!(requests::close(cb.store.as_ref(), n, &who).await?),
                "reopen" => json!(requests::reopen(cb.store.as_ref(), n).await?),
                "merge" => {
                    let (r, e) = requests::merge(cb, trust.as_deref(), n, &who).await?;
                    json!({ "request": r, "merge": e })
                }
                _ => return Err(err("missing", format!("no such endpoint {p}"))),
            }
        }
        _ => return Err(err("missing", format!("no such endpoint {p}"))),
    };
    Ok(Some(json_res(200, &v)))
}
