//! The approval screen a human reads before signing,
//! shared by the command line and the Hub's approval page.

use crate::env::Review;
use crate::records::LibraryChange;
use regex::Regex;
use serde_json::Value;
use shadow_core::short_hash;
use std::sync::LazyLock;

fn uniq(xs: impl IntoIterator<Item = String>) -> Vec<String> {
    let set: indexmap::IndexSet<String> = xs.into_iter().collect();
    set.into_iter().collect()
}

/// One line about a library change, for evidence and the approval screen.
pub fn library_line(l: &LibraryChange) -> String {
    let what = match (&l.before, &l.after) {
        (b, None) => format!("{} {} removed", l.name, b.as_deref().unwrap_or("null")),
        (None, Some(a)) => format!("{} {a} added", l.name),
        (Some(b), Some(a)) if b == a => format!("{} {a}, allowance changed", l.name),
        (Some(b), Some(a)) => format!("{} {b} -> {a}", l.name),
    };
    let who = if l.publisher == "toolchain" {
        "built by the toolchain".to_string()
    } else {
        format!("signed by {}{}", l.publisher, if l.new_publisher { " (a publisher this environment has not served before)" } else { "" })
    };
    format!("{what}, {who}, may perform {{{}}}", l.allow.join(", "))
}

/// The approval screen: what can hurt first, the asker's own words last.
pub fn format_review(r: &Review) -> String {
    let e = &r.evidence;
    let q = &r.request;
    let short = |h: Option<&str>| h.map(short_hash).unwrap_or_else(|| "(nothing)".into());
    let mut out: Vec<String> = vec![];
    out.push(format!("{} {}: {} -> {}   request {}", q.kind.to_uppercase(), q.env, short(q.from.as_deref()), short(q.ns.as_deref()), q.id));
    out.push(format!("needs {} human approval(s){}", q.needs.min, if q.needs.not_initiator { ", not only the person who asked" } else { "" }));
    out.push(String::new());
    out.push("What changes for the outside world".into());
    let widened: Vec<_> = e.effect_delta.iter().filter(|d| !d.added.is_empty()).collect();
    if widened.is_empty()
        && e.irreversible.is_empty()
        && e.routes.is_none()
        && e.grants.is_none()
        && e.policy_change.is_none()
        && e.libraries.is_none()
        && e.config_change.is_none()
    {
        out.push("  nothing new: no new effects, routes or grants".into());
    }
    for d in widened {
        out.push(format!("  ! {} gains {{{}}}  (now {{{}}})", d.route, d.added.join(", "), d.after.join(", ")));
    }
    if !e.irreversible.is_empty() {
        out.push(format!("  ! irreversible effects reachable: {}  (these cannot be undone by a rollback)", e.irreversible.join(", ")));
    }
    if let Some(rt) = &e.routes {
        // What runs in front of a router's handler, and the impl a value answers through, are
        // part of what changes.
        for x in &rt.added {
            out.push(format!("  + new route {x}{}", e.route_note(x)));
        }
        for x in &rt.changed {
            out.push(format!("  ~ route {x} now runs different code{}", e.route_note(x)));
        }
        for x in &rt.removed {
            out.push(format!("  - route {x} goes away"));
        }
    }
    if let Some(g) = &e.grants {
        if !g.added.is_empty() {
            out.push(format!("  ! grants added: {}", g.added.join(", ")));
        }
        if !g.removed.is_empty() {
            out.push(format!("  - grants removed: {}", g.removed.join(", ")));
        }
    }
    for l in e.libraries.iter().flatten() {
        out.push(format!("  {} library {}: {}", if l.new_publisher { "!" } else { "~" }, l.alias, library_line(l)));
    }
    if let Some(p) = &e.policy_change {
        out.push(format!(
            "  ! policy changes: {} -> {}",
            serde_json::to_string(&p.before).unwrap_or_default(),
            serde_json::to_string(&p.after).unwrap_or_default()
        ));
    }
    if let Some(c) = &e.config_change {
        out.extend(config_change_lines(c));
    }
    out.push(String::new());
    if q.kind == "promote" {
        out.push("Checks (run just now, not taken from a cache)".into());
        let fail: Vec<_> = e.tests.iter().filter(|t| !t.pass).collect();
        out.push(format!("  tests: {}/{} pass", e.tests.len() - fail.len(), e.tests.len()));
        for t in fail {
            out.push(format!("  ✗ {}: {}", t.name, t.error.as_deref().unwrap_or("failed")));
        }
        if !e.holes.is_empty() {
            out.push(format!("  ! holes reachable: {}", e.holes.iter().map(|h| format!("?{}", h.name)).collect::<Vec<_>>().join(", ")));
        }
        for b in e.blocked.iter().filter(|b| !b.contains("approv")) {
            out.push(format!("  BLOCKED: {b}"));
        }
        out.push(String::new());
        let d = &r.defs;
        out.push(format!("Code: {} added, {} changed, {} removed", d.added.len(), d.changed.len(), d.removed.len()));
        for n in d.added.iter().take(20) {
            out.push(format!("  + {n}"));
        }
        for n in d.changed.iter().take(20) {
            out.push(format!("  ~ {n}"));
        }
        for n in d.removed.iter().take(20) {
            out.push(format!("  - {n}"));
        }
        out.push(String::new());
    }
    if q.kind == "rollback" {
        out.push("Rolls back to the version served before. Nothing is rebuilt.\n".into());
    }
    let why = q.needs.reasons.join("; ");
    out.push(format!("Why it is needed: {}", if why.is_empty() { "policy" } else { &why }));
    if !r.approvals.is_empty() {
        out.push(format!("Approved so far by: {}", uniq(r.approvals.iter().map(|a| a.principal.clone())).join(", ")));
    }
    out.push(String::new());
    out.push(format!("Asked for by {} (key {}). Their own words follow; Shadowlang did not check them:", q.initiator, q.initiator_key));
    if r.intents.is_empty() {
        out.push("  (no patch notes)".into());
    }
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    for i in r.intents.iter().take(12) {
        let text = WS.replace_all(i.get("intent").and_then(Value::as_str).unwrap_or(""), " ");
        let cut: String = text.chars().take(200).collect();
        out.push(format!("  {}: \"{cut}\"", i.get("author").and_then(Value::as_str).unwrap_or("")));
    }
    if !r.matches {
        out.push(String::new());
        out.push("WARNING: the evidence rebuilt here does not match what the request recorded. Do not approve.".into());
    }
    out.join("\n")
}

/// The approval screen's lines for a change to secrets and settings. A secret shows as the
/// digest of its sealed value, where it may go and who sealed it: nobody sees a value here.
pub fn config_change_lines(c: &crate::records::ConfigChange) -> Vec<String> {
    use serde_json::Value;
    let mut out = vec![];
    let obj = |v: Option<&Value>| v.and_then(Value::as_object).cloned().unwrap_or_default();
    for (k, after) in &c.after {
        let before = c.before.get(k);
        match k.as_str() {
            "secretsKey" => out.push(match after.as_str().and_then(|s| s.strip_prefix(crate::secrets::KEY_PREFIX)) {
                Some(pk) if before.is_some_and(|b| !b.is_null()) => {
                    format!("  ! secrets are sealed to a new key {} (every secret must be set again)", crate::secrets::key_fingerprint(pk))
                }
                Some(pk) => format!("  + secrets get a key to be sealed to: {}", crate::secrets::key_fingerprint(pk)),
                None => "  - the key secrets are sealed to is removed".into(),
            }),
            "secrets" => {
                let (b, a) = (obj(before), obj(Some(after)));
                let field = |v: &Value, f: &str| v.get(f).cloned().unwrap_or(Value::Null);
                let list =
                    |v: &Value| field(v, "for").as_array().map(|x| x.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                let by = |v: &Value| field(v, "by").as_str().unwrap_or("?").to_string();
                let sealed = |v: &Value| short_hash(field(v, "hash").as_str().unwrap_or(""));
                for (n, v) in &a {
                    match b.get(n) {
                        None => out.push(format!("  ! new secret {n}: sealed value {} by {}, may go to {}", sealed(v), by(v), list(v))),
                        Some(o) if field(o, "hash") != field(v, "hash") => {
                            out.push(format!("  ! secret {n} gets a new value: {} (was {}) by {}, may go to {}", sealed(v), sealed(o), by(v), list(v)))
                        }
                        Some(o) if list(o) != list(v) => out.push(format!("  ! secret {n} may now go to {} (was {})", list(v), list(o))),
                        _ => {}
                    }
                }
                for n in b.keys().filter(|n| !a.contains_key(*n)) {
                    out.push(format!("  - secret {n} is removed"));
                }
            }
            "settings" => {
                let (b, a) = (obj(before), obj(Some(after)));
                for (n, v) in &a {
                    match b.get(n) {
                        None => out.push(format!("  + setting {n} = {v}")),
                        Some(o) if o != v => out.push(format!("  ~ setting {n}: {o} -> {v}")),
                        _ => {}
                    }
                }
                for n in b.keys().filter(|n| !a.contains_key(*n)) {
                    out.push(format!("  - setting {n} is removed"));
                }
            }
            other => out.push(format!("  ! config {other} changes")),
        }
    }
    out
}
