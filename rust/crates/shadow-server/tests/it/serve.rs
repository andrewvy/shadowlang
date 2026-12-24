//! The server must answer a scripted session as recorded (rust/corpus/serve.json, frozen:
//! see rust/corpus/README.md).

use base64::Engine;
use futures::{SinkExt, StreamExt};
use regex::Regex;
use serde_json::Value;
use shadow_codebase::Codebase;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_tungstenite::tungstenite::Message;

const KEEP: [&str; 9] =
    ["content-type", "location", "x-shadow-env", "x-shadow-ns", "x-shadow-hash", "content-disposition", "content-security-policy", "upgrade", "cache-control"];

fn mask(s: &str) -> String {
    let s = Regex::new(r#""created":\d+"#).unwrap().replace_all(s, r#""created":0"#).to_string();
    // Intentional change since the corpus: the live script runs the passkey ceremony
    // (live-passkey) and honours live-done, so pages inline a different script.
    let s = Regex::new(r"(?s)<script>.*?</script>").unwrap().replace_all(&s, "<script>live.js</script>").to_string();
    // Intentional change since the corpus: the styles a page starts with keep checkboxes beside
    // their words and buttons off the field before them.
    let s = Regex::new(r"(?s)<style>.*?</style>").unwrap().replace_all(&s, "<style>base.css</style>").to_string();
    // Intentional change since the corpus: pages carry speculation rules (`live-prefetch`).
    s.replace(&format!("<script type=\"speculationrules\">{}</script>", shadow_runtime::html::PREFETCH_RULES), "")
}

/// The CSP names the live script by its hash; the Rust one is checked against csp() instead.
/// Since the corpus it also names the speculation rules by theirs, and no pictures from other sites (intentional changes).
fn mask_csp(v: &mut Value) {
    if let Some(c) = v.get_mut("content-security-policy") {
        let hash = r"'sha256-[A-Za-z0-9+/=]+'";
        let once = Regex::new(&format!("{hash}( {hash})*")).unwrap().replace_all(c.as_str().unwrap(), "'sha256-live.js'").to_string();
        let masked = Regex::new(r"sha256-[A-Za-z0-9+/=]+").unwrap().replace_all(&once, "sha256-live.js").to_string();
        // The recordings are older than islands.
        let masked =
            masked.replace(" 'strict-dynamic'", "").replace("; worker-src 'self'", "").replace("img-src 'self' data: https:;", "img-src 'self' data:;");
        *c = Value::String(masked);
    }
}

fn corpus() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/serve.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn multipart(m: &Value) -> (Vec<u8>, String) {
    let b = "----shadowcorpus";
    let mut out = String::new();
    for (k, v) in m["fields"].as_object().unwrap() {
        out += &format!("--{b}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{}\r\n", v.as_str().unwrap());
    }
    for f in m["files"].as_array().unwrap() {
        out += &format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n{}\r\n",
            f["field"].as_str().unwrap(),
            f["filename"].as_str().unwrap(),
            f["type"].as_str().unwrap(),
            f["text"].as_str().unwrap()
        );
    }
    out += &format!("--{b}--\r\n");
    (out.into_bytes(), format!("multipart/form-data; boundary={b}"))
}

/// The recorded answer as the server gives it now, where they differ only by the form that every
/// error has had since: the expected status, headers and body are rewritten to it.
fn json_errors(want: &mut Value, method: &str, path: &str, status: u16, got_b: &str, want_b: String) -> (String, String) {
    let was_plain = want["headers"]["content-type"] == "text/plain; charset=utf-8";
    let Ok(got) = serde_json::from_str::<Value>(got_b) else { return (got_b.to_string(), want_b) };
    let ws = want["status"].as_u64().unwrap_or_default();
    let message = if ws == 404 && want_b == "no route\n" {
        if status == 405 {
            want["status"] = 405.into();
            let Some(m) =
                got["error"]["message"].as_str().filter(|m| m.starts_with(&format!("{} does not take {method}", path.split('?').next().unwrap_or(path))))
            else {
                return (got_b.to_string(), want_b);
            };
            return finish(want, "method_not_allowed", m.to_string(), got_b);
        }
        format!("no route for {method} {}", path.split('?').next().unwrap_or(path))
    } else {
        want_b.trim_end_matches('\n').to_string()
    };
    let code = shadow_runtime::http::error_code(ws as i64);
    if !was_plain || ws < 400 || got["error"]["message"] != Value::String(message.clone()) {
        return (got_b.to_string(), want_b);
    }
    finish(want, code, message, got_b)
}

fn finish(want: &mut Value, code: &str, message: String, got_b: &str) -> (String, String) {
    want["headers"]["content-type"] = "application/json".into();
    (got_b.to_string(), serde_json::json!({ "error": { "code": code, "message": message } }).to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_as_recorded() {
    let c = corpus();
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in c["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let store: Arc<dyn ObjectStore> = mem.clone();
    let dir = tempfile::tempdir().unwrap();
    let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path(), store.clone()).unwrap(), EnvOptions::default());
    let logs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs2 = logs.clone();
    let srv = serve(
        Codebase::new(store.clone()),
        envs,
        c["env"].as_str().unwrap(),
        ServeOptions { host: "127.0.0.1".into(), port: 0, ..Default::default() },
        Log::new(move |line| logs2.lock().unwrap().push(line.said())),
    )
    .await
    .unwrap();
    let base = format!("http://{}", srv.addr);
    let client = reqwest::Client::new();
    let mut jar: BTreeMap<String, String> = BTreeMap::new();
    let mut failures = Vec::new();
    let cookie_value = Regex::new(r"^([^=]+)=[^;]+").unwrap();
    for (i, (s, want)) in c["script"].as_array().unwrap().iter().zip(c["answers"].as_array().unwrap()).enumerate() {
        let method = reqwest::Method::from_bytes(s["method"].as_str().unwrap().as_bytes()).unwrap();
        let path = s["path"].as_str().unwrap();
        let mut req = client.request(method, format!("{base}{path}"));
        if let Some(h) = s["headers"].as_object() {
            for (k, v) in h {
                req = req.header(k, v.as_str().unwrap());
            }
        }
        if let Some(m) = s.get("multipart") {
            let (body, ty) = multipart(m);
            req = req.header("content-type", ty).body(body);
        } else if let Some(b) = s["body"].as_str() {
            req = req.body(b.to_string());
        }
        if !jar.is_empty() {
            req = req.header("cookie", jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "));
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let mut kept = serde_json::Map::new();
        for k in KEEP {
            if let Some(v) = r.headers().get(k) {
                kept.insert(k.into(), Value::String(v.to_str().unwrap().into()));
            }
        }
        let mut set_cookie = Vec::new();
        for c in r.headers().get_all("set-cookie") {
            let c = c.to_str().unwrap();
            let nv = c.split(';').next().unwrap();
            let (k, v) = nv.split_once('=').unwrap();
            if v.is_empty() {
                jar.remove(k);
            } else {
                jar.insert(k.into(), v.into());
            }
            set_cookie.push(Value::String(cookie_value.replace(c, "$1=…").to_string()));
        }
        let body = r.bytes().await.unwrap();
        let want_body = base64::engine::general_purpose::STANDARD.decode(want["body"].as_str().unwrap()).unwrap();
        let (got_b, want_b) = (mask(&String::from_utf8_lossy(&body)), mask(&String::from_utf8_lossy(&want_body)));
        let label = format!("#{i} {} {path}", s["method"].as_str().unwrap());
        // Intentional changes since the corpus: a request no route takes gets a 404 naming it (405
        // with Allow when the path has routes for other methods), and all errors are JSON: that one,
        // those of the helpers (Response.badRequest, .notFound ...), a handler's None and the
        // server's own.
        let mut want = want.clone();
        let (got_b, want_b) = json_errors(&mut want, s["method"].as_str().unwrap(), path, status, &got_b, want_b);
        if status as u64 != want["status"].as_u64().unwrap() {
            failures.push(format!("{label}: status {status}, recorded {}: {got_b}", want["status"]));
        }
        // Intentional change since the corpus: what isn't a page has a policy too (web_policy.rs).
        if want["headers"].get("content-security-policy").is_none() {
            kept.remove("content-security-policy");
        }
        if let Some(c) = kept.get("content-security-policy") {
            assert_eq!(c.as_str().unwrap(), shadow_runtime::html::csp(), "the CSP names this build's live script");
        }
        let mut got_headers = Value::Object(kept.clone());
        mask_csp(&mut got_headers);
        let mut want_headers = want["headers"].clone();
        mask_csp(&mut want_headers);
        if got_headers != want_headers {
            failures.push(format!("{label}: headers {}\n   recorded {}", Value::Object(kept), want["headers"]));
        }
        // Intentional change since the corpus: cookies drop Secure for plain HTTP to a loopback
        // address (this test talks to 127.0.0.1 over http://); the corpus always has Secure.
        let want_cookies: Vec<Value> =
            want["setCookie"].as_array().unwrap().iter().map(|c| Value::String(c.as_str().unwrap().replace("; Secure", ""))).collect();
        if set_cookie != want_cookies {
            failures.push(format!("{label}: set-cookie {:?}, recorded {}", set_cookie, want["setCookie"]));
        }
        if got_b != want_b {
            failures.push(format!("{label}: body\n   rust {}\n   ts   {}", &got_b[..got_b.len().min(400)], &want_b[..want_b.len().min(400)]));
        }
    }

    // A live view over a WebSocket.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/shop", srv.addr)).await.unwrap();
    let mut next = async || loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(t) => return t.to_string(),
            _ => continue,
        }
    };
    let mut live = vec![next().await];
    let ids: Vec<(String, u64)> =
        Regex::new(r#""(click|submit|input):(\d+)"#).unwrap().captures_iter(&live[0]).map(|c| (c[1].to_string(), c[2].parse().unwrap())).collect();
    for (kind, id) in ids.iter().take(2) {
        let mut ev = serde_json::json!({ "t": "ev", "v": 1, "id": id, "n": 1 });
        if kind == "input" {
            ev["x"] = "milk".into();
        } else if kind == "submit" {
            // An empty input, as a browser sends it. The recorded event left the text out, which read
            // as an empty one then and is refused now.
            ev["x"] = serde_json::json!({ "text": "" });
        }
        ws.send(Message::Text(ev.to_string())).await.unwrap();
        loop {
            if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                live.push(t.to_string());
                break;
            }
        }
    }
    ws.send(Message::Text(r#"{"t":"resync"}"#.into())).await.unwrap();
    loop {
        if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
            live.push(t.to_string());
            break;
        }
    }
    let _ = ws.close(None).await;
    // The recorded server gave a view no key.
    let key = Regex::new(r#""k":"[0-9a-f]{32}","#).unwrap();
    assert!(key.is_match(&live[0]), "{}", live[0]);
    live[0] = key.replace(&live[0], "").into_owned();
    let want_live: Vec<String> = c["live"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    for (i, (g, w)) in live.iter().zip(&want_live).enumerate() {
        if g != w {
            failures.push(format!("live message {i}:\n   rust {g}\n   ts   {w}"));
        }
    }

    // Server-sent events.
    let mut r = client.get(format!("{base}/chat/rooms/news")).send().await.unwrap();
    let ctype = r.headers().get("content-type").unwrap().to_str().unwrap().to_string();
    let mut text = String::from_utf8(r.chunk().await.unwrap().unwrap().to_vec()).unwrap();
    client.post(format!("{base}/chat/rooms/news")).body("one").send().await.unwrap();
    client.post(format!("{base}/chat/rooms/news")).body("two\nlines").send().await.unwrap();
    while text.matches("\n\n").count() < 3 {
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(5), r.chunk()).await.expect("events arrive").unwrap().unwrap();
        text += core::str::from_utf8(&chunk).unwrap();
    }
    // Intentional change since the corpus: Response.events sends unnamed events (no `event:`
    // line) so a browser's EventSource.onmessage fires; the corpus names each after its topic.
    let want_sse = Regex::new(r"(?m)^event: .*\n").unwrap().replace_all(c["sse"][1].as_str().unwrap(), "").to_string();
    if [ctype.clone(), text.clone()] != [c["sse"][0].as_str().unwrap().to_string(), want_sse] {
        failures.push(format!("events: {ctype} {text:?}\n   ts {}", c["sse"]));
    }
    drop(r);
    srv.stop().await;
    assert!(failures.is_empty(), "{} differences:\n{}\nlog:\n{}", failures.len(), failures.join("\n"), logs.lock().unwrap().join("\n"));
}
