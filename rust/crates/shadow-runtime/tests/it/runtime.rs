//! The evaluator against the frozen corpus: every test and every seeded call in
//! rust/corpus/runtime.json (frozen: see rust/corpus/README.md) must give the same
//! result or error, the same effect calls, and use fuel the same way.
//!
//! RUNTIME_ONLY=<name> runs only the entries with that name.
//!
//! Two differences are deliberate, and counted rather than failed:
//! - Int is a 64-bit whole number that stops with an "Int overflow" error, where the
//!   the corpus used doubles (results past 2^53 lost precision or became
//!   Infinity, written as null).
//! - Text.split(t, "") splits into characters, not UTF-16 units (BY_CHARS below).
//!
//! - `Response.badRequest`, `.unauthorized`, `.forbidden`, `.notFound` and `.conflict` answer
//!   with the JSON error body (`{"error": {"code", "message"}}`, as `Response.error` does), where
//!   the corpus has plain text (ERROR_HELPERS below).
//! - `Live.app` answers with the headers of a page (page_headers below).
//! - A `location` is sent as an address, with what it can't have encoded (encoded_address below).
//!
//! A third is counted too: std definitions with a jet (src/jets.rs) run natively and charge
//! less fuel, so a call whose definition runs out of fuel may finish. Such a call must still
//! match the corpus, fuel and all, when evaluated as written (`without_jets`).
//!
//! Some messages have been reworded since (`REWORDED`).

use serde_json::{Value as J, json};
use shadow_codebase::Codebase;
use shadow_runtime::{CodebaseDefs, Defs, Runtime, RuntimeOptions, TestHandler, from_json, to_json};
use shadow_store::DirStore;
use std::path::PathBuf;
use std::sync::Arc;

/// The corpus's words, and today's.
const REWORDED: [(&str, &str); 2] = [
    ("ran out of fuel (possible infinite loop)", "ran out of fuel after 200,000 steps: an endless loop, or too much data for one run"),
    ("unhandled effect: #adcaa138ed.next", "unhandled effect: Counter.next"),
];

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

fn events_json(rt: &Runtime) -> J {
    J::Array(rt.events().iter().map(|e| json!({"op": e.op, "args": e.args.iter().map(to_json).collect::<Vec<_>>(), "result": to_json(&e.result)})).collect())
}

/// The std functions built on Text.chars: given text with characters outside the BMP
/// (emoji), the corpus cut those in half and counted the halves.
const BY_CHARS: &[&str] = &["std.Text.chars", "std.Text.padStart", "std.Text.padEnd", "std.Text.endsWith", "std.Text.truncate", "std.Text.slug"];

fn astral(args: &J) -> bool {
    args.to_string().chars().any(|c| c as u32 > 0xffff)
}

fn error_json(e: &shadow_runtime::Error) -> J {
    json!({"code": e.code, "message": e.message()})
}

/// The statuses of the error helpers that now answer JSON, and the code each has.
const ERROR_HELPERS: &[(i64, &str)] = &[(400, "bad_request"), (401, "unauthorized"), (403, "forbidden"), (404, "not_found"), (409, "conflict")];

/// Is `got` `want` but for responses of the error helpers, which answer JSON now?
fn json_errors(want: &J, got: &J) -> bool {
    fn same(w: &J, g: &J) -> bool {
        if w == g {
            return true;
        }
        if w["$"] == "resp" && g["$"] == "resp" && w["status"] == g["status"] {
            let status = w["status"].as_i64().unwrap_or_default();
            let Some((_, code)) = ERROR_HELPERS.iter().find(|(s, _)| *s == status) else { return false };
            let plain = w["headers"] == json!([["content-type", "text/plain; charset=utf-8"]]);
            let as_json = g["headers"] == json!([["content-type", "application/json"]]);
            let body = serde_json::to_string(&json!({"error": {"code": code, "message": w["body"]}})).unwrap();
            return plain && as_json && g["body"] == J::String(body);
        }
        match (w, g) {
            (J::Array(a), J::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
            (J::Object(a), J::Object(b)) => a.len() == b.len() && a.iter().all(|(k, x)| b.get(k).is_some_and(|y| same(x, y))),
            _ => false,
        }
    }
    same(want, got)
}

/// Is `got` `want` but for the headers of a live view's first answer? It is a page, and has a page's now.
fn page_headers(want: &J, got: &J) -> bool {
    let mut got = got.clone();
    let of = got.get_mut("result").filter(|r| r["stream"]["kind"] == "live" && r["headers"][0] == json!(["content-type", "text/html; charset=utf-8"]));
    of.map(|r| r["headers"] = json!([])).is_some() && got == *want
}

/// Is `got` `want` but for the value of a cookie, one of the arguments? It is sent encoded and read whole
/// now. In the corpus it was sent as it is, and read without the spaces around it and what follows a `;`.
fn whole_cookies(want: &J, got: &J) -> bool {
    let encoded = |c: &J| c.as_str().is_some_and(|c| c.starts_with("sid=") && c.bytes().all(|b| b.is_ascii_graphic()));
    got["args"].as_array().unwrap().iter().filter_map(J::as_str).any(|value| {
        let mut got = got.clone();
        if let Some(sent) = got.pointer_mut("/result/headers/cookie").filter(|c| encoded(c)) {
            *sent = json!(format!("sid={value}"));
        }
        for e in got["events"].as_array_mut().unwrap() {
            if e["op"] == "Table.get" && e["args"][1] == value {
                e["args"][1] = json!(value.split(';').next().unwrap_or_default().trim());
            }
        }
        json_errors(want, &got)
    })
}

/// Is `got` `want` but for a `location` that is encoded now?
fn encoded_address(want: &J, got: &J) -> bool {
    let mut got = got.clone();
    let headers = got.pointer_mut("/result/headers").and_then(J::as_array_mut);
    let Some(location) = headers.and_then(|hs| hs.iter_mut().find(|h| h[0] == "location")) else { return false };
    let sent = location[1].as_str().unwrap_or_default().to_string();
    location[1] = json!(percent_encoding::percent_decode_str(&sent).decode_utf8_lossy());
    sent.is_ascii() && got == *want
}

/// Without the reads of a row just before it is swapped: each `Table.update` starts with one,
/// but in the corpus only when it had not seen the row before.
fn without_update_reads(mut case: J) -> J {
    if let Some(events) = case.get_mut("events").and_then(J::as_array_mut) {
        for e in std::mem::take(events) {
            let read = |r: &J| r["op"] == "Table.get" && [0, 1].iter().all(|a| r["args"][a] == e["args"][a]);
            while e["op"] == "Table.swap" && events.last().is_some_and(read) {
                events.pop();
            }
            events.push(e);
        }
    }
    case
}

#[test]
fn runtime_matches_the_corpus() {
    let recorded = std::fs::read_to_string(corpus().join("runtime.json")).unwrap();
    let recorded = REWORDED.iter().fold(recorded, |all, (then, now)| all.replace(then, now));
    let data: J = serde_json::from_str(&recorded).unwrap();
    let ns_hash = data["ns"].as_str().unwrap().to_string();
    let fuel = data["fuel"].as_i64().unwrap();

    // Load the codebase (the directory store needs a tokio runtime); evaluation runs outside it.
    let tokio = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let cb = tokio.block_on(async {
        let mut cb = Codebase::new(Arc::new(DirStore::open(corpus().join("edits/store")).unwrap()));
        let ns = cb.get_ns(&ns_hash).await.unwrap();
        cb.load_ns(&ns).await.unwrap();
        cb
    });
    drop(tokio);
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    let only = std::env::var("RUNTIME_ONLY").ok();
    let mut bad = Vec::new();
    let mut n = 0;
    let mut int_overflow = 0;
    let mut known = 0;
    let mut jets_finish = 0;

    for t in data["tests"].as_array().unwrap() {
        let t = &without_update_reads(t.clone());
        let name = t["name"].as_str().unwrap();
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        n += 1;
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(1_000_000) });
        let got = match rt.call(t["hash"].as_str().unwrap(), vec![]) {
            Ok(v) => json!({"name": name, "hash": t["hash"], "pass": matches!(v, shadow_runtime::Value::Bool(true)), "events": events_json(&rt)}),
            Err(e) => json!({"name": name, "hash": t["hash"], "pass": false, "error": error_json(&e)}),
        };
        let got = without_update_reads(got);
        if &got != t {
            bad.push(format!("test {name}\n  want {t}\n  got  {got}"));
        }
    }

    for c in data["calls"].as_array().unwrap() {
        let c = &without_update_reads(c.clone());
        let name = c["name"].as_str().unwrap();
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        n += 1;
        if c["halves"] == true {
            known += 1;
            continue;
        }
        let call = |jets: bool| {
            let args: Vec<_> = c["args"].as_array().unwrap().iter().map(|a| from_json(a).unwrap()).collect();
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(fuel) });
            let rt = if jets { rt } else { rt.without_jets() };
            let mut got = json!({"name": name, "hash": c["hash"], "args": c["args"]});
            match rt.call(c["hash"].as_str().unwrap(), args) {
                Ok(v) => got["result"] = to_json(&v),
                Err(e) => got["error"] = error_json(&e),
            }
            got["events"] = events_json(&rt);
            without_update_reads(got)
        };
        let got = call(true);
        if &got != c && c["error"]["code"] == "fuel" && got.get("result").is_some() && &call(false) == c {
            jets_finish += 1;
            continue;
        }
        if &got != c && got["error"]["message"].as_str().is_some_and(|m| m.starts_with("Int overflow")) {
            int_overflow += 1;
            continue;
        }
        if &got != c && (json_errors(c, &got) || page_headers(c, &got) || whole_cookies(c, &got) || encoded_address(c, &got)) {
            known += 1;
            continue;
        }
        if &got != c && BY_CHARS.contains(&name) && astral(&c["args"]) {
            known += 1;
            continue;
        }
        if &got != c {
            bad.push(format!("call {name} {}\n  want {}\n  got  {}", c["args"], strip(c), strip(&got)));
        }
    }

    for b in bad.iter().take(25) {
        eprintln!("{b}\n");
    }
    assert!(bad.is_empty(), "{} of {n} runtime cases differ from the corpus", bad.len());
    eprintln!(
        "{n} runtime cases match ({int_overflow} stop with Int overflow where the corpus lost precision, {known} split characters the corpus cut in half, {jets_finish} finish with a jet where the definition runs out of fuel)"
    );
}

fn strip(c: &J) -> J {
    let mut c = c.clone();
    if let Some(o) = c.as_object_mut() {
        o.remove("args");
        o.remove("name");
        o.remove("hash");
    }
    c
}
