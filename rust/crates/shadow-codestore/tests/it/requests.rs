//! Merge requests below a store: `/v1/requests`, and the guard's rules for raw writes to
//! `requests/`.

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::requests::Request;
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

fn tmp() -> PathBuf {
    tempfile::tempdir().unwrap().keep()
}

struct World {
    svc: Served,
    dir: PathBuf,
    cb: Codebase,
    writer: String,
}

async fn world() -> World {
    let dir = tmp();
    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, objects: Some(bucket), log: Some(Arc::new(|_: &str| {})), ..Default::default() })
        .await
        .unwrap();
    let writer = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    // Ada writes main (an agent's token writes only an agent's changes), then the agent works.
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let mut ada_cb = Codebase::new(Arc::new(HttpStore::new(&svc.url, Some(ada), true).unwrap()));
    ada_cb.init().await.unwrap();
    let base = "fn f(): Int { 1 }\nfn c(): Int { f() + 1 }\n";
    ada_cb.edit("main", &EditRequest { source: Some(base.into()), author: "human:ada".into(), intent: "base".into(), ..Default::default() }).await.unwrap();
    let store: Arc<dyn ObjectStore> = Arc::new(HttpStore::new(&svc.url, Some(writer.clone()), true).unwrap());
    let mut cb = Codebase::new(store);
    cb.fork("main", "ten").await.unwrap();
    cb.edit(
        "ten",
        &EditRequest { source: Some("fn f(): Int { 10 }".into()), author: "agent:a".into(), intent: "Ten instead of one".into(), ..Default::default() },
    )
    .await
    .unwrap();
    World { svc, dir, cb, writer }
}

async fn call(w: &World, token: &str, method: &str, p: &str, body: Option<Value>) -> (u16, Value) {
    let c = reqwest::Client::new();
    let url = format!("{}{p}", w.svc.url);
    let mut r = if method == "GET" { c.get(url) } else { c.post(url) };
    r = r.header("authorization", format!("Bearer {token}"));
    if let Some(b) = body {
        r = r.header("content-type", "application/json").body(b.to_string());
    }
    let res = r.send().await.unwrap();
    let status = res.status().as_u16();
    let text = res.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_request_is_opened_discussed_and_merged_through_the_store() {
    let mut w = world().await;
    let writer = w.writer.clone();
    let reader = add_token(&w.dir, "human:bob", &["read".into()], None).unwrap();

    let (s, r) = call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten", "author": "human:someone-else" }))).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!((r["n"].as_u64(), r["author"].as_str(), r["target"].as_str()), (Some(1), Some("agent:a"), Some("main")));

    // Anyone who may read sees it; only a writer changes it.
    let (s, list) = call(&w, &reader, "GET", "/v1/requests?state=open", None).await;
    assert_eq!(s, 200);
    assert_eq!(list["requests"].as_array().unwrap().len(), 1);
    let (s, _) = call(&w, &reader, "POST", "/v1/requests/1/looks-good", None).await;
    assert!(s >= 400);
    let (s, v) = call(&w, &reader, "GET", "/v1/requests/1", None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["changes"][0]["intent"], "Ten instead of one");
    assert_eq!(v["mergeable"], true);
    let names: Vec<(&str, bool)> = v["names"].as_array().unwrap().iter().map(|n| (n["name"].as_str().unwrap(), n["derived"].as_bool().unwrap())).collect();
    assert_eq!(names, vec![("f", false), ("c", true)]);

    let (s, c) = call(&w, &writer, "POST", "/v1/requests/1/comment", Some(json!({ "text": "Why ten?", "name": "f", "hash": v["names"][0]["after"] }))).await;
    assert_eq!(s, 200, "{c}");
    assert_eq!(c["author"], "agent:a");
    call(&w, &writer, "POST", "/v1/requests/1/looks-good", None).await;
    let (s, m) = call(&w, &writer, "POST", "/v1/requests/1/merge", None).await;
    assert_eq!(s, 200, "{m}");
    assert_eq!(m["request"]["state"], "merged");
    let main = w.cb.get_ns(&w.cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let ten = w.cb.get_ns(&w.cb.ns_hash_of("ten").await.unwrap()).await.unwrap();
    assert_eq!(main.get("f"), ten.get("f"));
    let (_, v) = call(&w, &reader, "GET", "/v1/requests/1", None).await;
    assert_eq!(v["request"]["state"], "merged");
    assert_eq!(v["comments"][0]["text"], "Why ten?");
    assert_eq!(v["request"]["looksGood"], json!(["agent:a"]));
    let (s, _) = call(&w, &reader, "GET", "/v1/requests/7", None).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn raw_writes_to_requests_follow_the_same_rules() {
    let mut w = world().await;
    let store = w.cb.store.clone();
    // Opened by writing the records directly: the store stamps who is answerable.
    let r = shadow_deploy::requests::open(
        &mut w.cb,
        &shadow_deploy::requests::Opening { source: "ten".into(), target: "main".into(), title: "Ten".into(), description: String::new() },
        "agent:a",
        Some("human:someone-else"),
    )
    .await
    .unwrap();
    let o = store.get("requests/1").await.unwrap().unwrap();
    let stored: Request = serde_json::from_str(&o.body).unwrap();
    assert_eq!(stored.responsible.as_deref(), Some("agent:a"));
    assert_eq!(r.n, 1);

    let put = |r: &Request| serde_json::to_string(r).unwrap();
    // Who opened it doesn't change.
    let mut bad = stored.clone();
    bad.author = "human:ada".into();
    assert!(store.put_if_match("requests/1", &put(&bad), Some(&o.etag)).await.is_err());
    // Nor its revisions.
    let mut bad = stored.clone();
    bad.revisions[0].heads = vec!["sh2_x".into()];
    assert!(store.put_if_match("requests/1", &put(&bad), Some(&o.etag)).await.is_err());
    // A new request is open and unmarked.
    let mut bad = stored.clone();
    bad.n = 2;
    bad.state = "closed".into();
    bad.closed = Some(shadow_deploy::requests::Done { by: "agent:a".into(), at: "now".into() });
    assert!(store.put_if_match("requests/2", &put(&bad), None).await.is_err());
    // The counter only goes up.
    let seq = store.get("requests/seq").await.unwrap().unwrap();
    assert!(store.put_if_match("requests/seq", "0", Some(&seq.etag)).await.is_err());

    // Merged is final.
    shadow_deploy::requests::merge(&mut w.cb, None, 1, "agent:a").await.unwrap();
    let o = store.get("requests/1").await.unwrap().unwrap();
    let mut back: Request = serde_json::from_str(&o.body).unwrap();
    back.state = "open".into();
    back.merged = None;
    assert!(store.put_if_match("requests/1", &put(&back), Some(&o.etag)).await.is_err());

    // A comment is written once.
    let c = shadow_deploy::requests::comment(store.as_ref(), 1, "agent:a", None, "Nice", None).await.unwrap();
    let k = format!("comments/1/{}", c.id);
    let o = store.get(&k).await.unwrap().unwrap();
    assert!(store.put_if_match(&k, &json!({ "author": "agent:a", "text": "Changed", "at": "now" }).to_string(), Some(&o.etag)).await.is_err());
    assert!(store.put_if_match("comments/1/x", &json!({ "author": "agent:a", "text": " ", "at": "now" }).to_string(), None).await.is_err());
}
