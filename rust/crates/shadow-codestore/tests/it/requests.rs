//! Merge requests below a store: `/v1/requests`, and the guard's rules for raw writes to
//! `requests/`.

use crate::common::asking;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::requests::{Comment, Request};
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
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, objects: Some(bucket), log: Some(Log::none()), ..Default::default() }).await.unwrap();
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
    assert_eq!(v["branch"], json!({ "ahead": 0, "merged": true }), "its branch has done what it was for");
    let (s, _) = call(&w, &writer, "POST", "/v1/branches/delete", Some(json!({ "branches": ["ten"] }))).await;
    let (_, v) = call(&w, &reader, "GET", "/v1/requests/1?outline=50", None).await;
    assert_eq!((s, &v["branch"]["deleted"]["by"]), (200, &json!("agent:a")), "{v}");
    assert_eq!(v["comments"][0]["text"], "Why ten?");
    assert_eq!(v["request"]["looksGood"], json!(["agent:a"]));
    let (s, _) = call(&w, &reader, "GET", "/v1/requests/7", None).await;
    assert_eq!(s, 404);
}

/// Whoever is about to open a request reads what everybody else will then: not what lies between the
/// two branches, but what the request brings.
#[tokio::test]
async fn a_request_can_be_read_before_it_is_opened() {
    let w = world().await;
    let ada = add_token(&w.dir, "human:ada", &["write".into()], None).unwrap();
    let mut main = Codebase::new(Arc::new(HttpStore::new(&w.svc.url, Some(ada.clone()), true).unwrap()));
    let since = EditRequest { source: Some("fn d(): Int { 4 }".into()), author: "human:ada".into(), intent: "Add d".into(), ..Default::default() };
    main.edit("main", &since).await.unwrap();
    let get = async |p: &str| call(&w, &ada, "GET", &format!("/v1/requests/{p}"), None).await;

    let (s, before) = get("new?source=ten&outline=50").await;
    let r = &before["request"];
    assert_eq!(
        (s, &r["n"], &r["title"], &r["state"], &r["target"]),
        (200, &json!(0), &json!("Ten instead of one"), &json!("open"), &json!("main")),
        "{before}"
    );
    let (names, checks) = (get("new/names?source=ten&of=c").await.1, get("new/checks?source=ten").await.1);
    assert_eq!((&names["names"][0]["name"], &checks["checks"]["errors"]), (&json!("c"), &json!(0)), "{names} {checks}");
    assert_eq!(get("?state=all").await.1["requests"], json!([]), "nobody opened it");
    assert!(w.cb.store.list("requests/").await.unwrap().is_empty());

    call(&w, &ada, "POST", "/v1/requests", Some(json!({ "source": "ten" }))).await;
    let (_, after) = get("1?outline=50").await;
    for part in ["changes", "names", "follows", "held", "todos", "mergeable"] {
        assert_eq!(before[part], after[part], "{part}");
    }
    assert_eq!(before["names"].as_array().unwrap().len(), 1, "main's own change is none of its");

    // Offered already, or rejected as it is: which request that is.
    let (s, e) = get("new?source=ten&outline=50").await;
    assert_eq!((s, &e["error"]["detail"]["request"]), (400, &json!(1)), "{e}");
    call(&w, &ada, "POST", "/v1/requests/1/reject", Some(json!({ "text": "Nine is enough" }))).await;
    let e = get("new/checks?source=ten").await.1;
    assert_eq!((&e["error"]["code"], &e["error"]["detail"]["request"]), (&json!("rejected"), &json!(1)), "{e}");
    assert_eq!(get("new?source=nope").await.0, 404);
    assert_eq!(get("new").await.0, 400);
}

#[tokio::test]
async fn a_person_asks_for_changes_and_rejects_and_no_agent_takes_it_back() {
    let w = world().await;
    let (agent, store) = (w.writer.clone(), w.cb.store.clone());
    let ada = add_token(&w.dir, "human:ada", &["write".into()], None).unwrap();
    let post = |token: &str, op: &str, body: Value| {
        let (token, p) = (token.to_string(), format!("/v1/requests/1/{op}"));
        let w = &w;
        async move { call(w, &token, "POST", &p, Some(body)).await }
    };
    call(&w, &agent, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    let (_, v) = call(&w, &ada, "GET", "/v1/requests/1?outline=10", None).await;
    let f = &v["names"][0]["after"];

    // A form sends the line as text; the comment keeps what the line said, before or after.
    let (s, r) = post(&ada, "ask-changes", json!({ "text": "Eleven, please", "name": "f", "hash": f, "line": "2" })).await;
    assert_eq!((s, &r["asks"][0]["by"], &r["asks"][0]["rev"]), (200, &json!("human:ada"), &json!(1)), "{r}");
    let was = &v["names"][0]["before"];
    assert_eq!(post(&ada, "comment", json!({ "text": "Why not this?", "name": "f", "hash": was, "line": 2 })).await.1["quote"], json!("  1"));
    let (_, c) = post(&ada, "comment", json!({ "text": "Gone since", "name": "f", "hash": "sh2_old", "line": 2 })).await;
    assert_eq!((&c["line"], &c["quote"]), (&json!(2), &Value::Null), "{c}");
    let (_, v) = call(&w, &ada, "GET", "/v1/requests/1?outline=0", None).await;
    let c = &v["comments"][0];
    assert_eq!((&c["verdict"], &c["line"], &c["quote"]), (&json!("changes"), &json!(2), &json!("  10")), "{v}");
    for line in ["one", "9"] {
        assert!([400, 404].contains(&post(&ada, "comment", json!({ "text": "Here", "name": "f", "hash": f, "line": line })).await.0), "{line}");
    }
    assert_eq!(post(&ada, "ask-changes", json!({ "text": "" })).await.0, 400, "it says what should change");
    // Nor can an agent in Ada's terminal, which says who it is; one with a token of its own is that one.
    for (token, body) in [(&agent, json!({})), (&agent, json!({ "as": "human:ada" })), (&ada, json!({ "as": "agent:claude" }))] {
        let (s, e) = post(token, "merge", body).await;
        assert_eq!((s, e["error"]["message"].as_str().is_some_and(|m| m.contains("human:ada asked for changes"))), (400, true), "{e}");
    }
    let by = |c: &Value| (c["author"].clone(), c["responsible"].clone());
    assert_eq!(by(&post(&ada, "comment", json!({ "text": "Eleven it is", "as": "agent:claude" })).await.1), (json!("agent:claude"), json!("human:ada")));
    assert_eq!(by(&post(&agent, "comment", json!({ "text": "Hm", "as": "agent:claude" })).await.1).0, json!("agent:a"));

    // The agent can't write around it, nor speak as Ada.
    let o = store.get("requests/1").await.unwrap().unwrap();
    let mut quiet: Request = serde_json::from_str(&o.body).unwrap();
    quiet.asks.clear();
    let e = store.put_if_match("requests/1", &serde_json::to_string(&quiet).unwrap(), Some(&o.etag)).await.unwrap_err();
    assert!(e.to_string().contains("only they can say it is fine now"), "{e}");
    let fake = json!({ "author": "human:ada", "text": "Fine by me", "at": "now" }).to_string();
    let e = store.put_if_absent("comments/1/000009", &fake).await.unwrap_err();
    assert!(e.to_string().contains("can't write a comment by human:ada"), "{e}");

    // A rejection closes it, and only a person opens it again.
    let (s, r) = post(&ada, "reject", json!({ "text": "" })).await;
    assert_eq!((s, &r["state"], &r["closed"]["rejected"]), (200, &json!("closed"), &json!(true)), "{r}");
    assert_eq!(post(&agent, "reopen", json!({})).await.0, 403);
    let o = store.get("requests/1").await.unwrap().unwrap();
    let mut open: Request = serde_json::from_str(&o.body).unwrap();
    (open.state, open.closed) = ("open".into(), None);
    assert!(store.put_if_match("requests/1", &serde_json::to_string(&open).unwrap(), Some(&o.etag)).await.is_err());
    assert_eq!(post(&ada, "reopen", json!({})).await.0, 200);
    let (_, r) = post(&ada, "looks-good", json!({})).await;
    assert_eq!((&r["asks"], &r["looksGood"]), (&Value::Null, &json!(["human:ada"])), "{r}");
    let (s, m) = post(&agent, "merge", json!({})).await;
    assert_eq!((s, &m["request"]["state"]), (200, &json!("merged")), "{m}");
}

#[tokio::test]
async fn a_review_reads_an_outline_then_the_rest_a_few_names_at_a_time() {
    let mut w = world().await;
    let test = EditRequest { source: Some("test fIsTen { f() == 10 }".into()), author: "agent:a".into(), intent: "Test it".into(), ..Default::default() };
    w.cb.edit("ten", &test).await.unwrap();
    let writer = w.writer.clone();
    let reader = add_token(&w.dir, "human:bob", &["read".into()], None).unwrap();
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    let get = |p: &'static str| call(&w, &reader, "GET", p, None);

    // Nothing ran its checks yet, so the outline doesn't say what they would.
    let (s, v) = get("/v1/requests/1?outline=100").await;
    assert_eq!(s, 200, "{v}");
    assert_eq!((v["names"][0]["name"].as_str(), v["names"][0]["added"].as_u64(), &v["follows"]), (Some("f"), Some(1), &json!(["c"])));
    assert!(v.get("checks").is_none(), "{v}");
    assert_eq!(v["changes"][0]["intent"], "Ten instead of one");
    assert!(v["changes"][0].get("moves").is_none() && v["mergeable"] == true, "{v}");
    assert!(v["names"][0]["code"][0]["lines"].as_array().is_some_and(|l| l.len() == 4), "{v}");
    let (_, bare) = get("/v1/requests/1?outline=0").await;
    assert!(bare["names"][0].get("code").is_none(), "{bare}");
    let (s, n) = get("/v1/requests/1/names?of=f,c,nope").await;
    assert_eq!((s, n["names"].as_array().map(Vec::len)), (200, Some(2)), "{n}");
    assert_eq!(n["names"][0]["code"], v["names"][0]["code"]);
    let (_, c) = get("/v1/requests/1/checks").await;
    assert_eq!((c["checks"]["definitions"].as_u64(), c["checks"]["errors"].as_u64()), (Some(3), Some(0)), "{c}");
    assert_eq!((c["checks"]["passed"].as_u64(), c["checks"]["ran"].as_u64()), (Some(1), Some(1)), "{c}");
    let (_, v) = get("/v1/requests/1?outline=100").await;
    assert_eq!((v["checks"]["passed"].as_u64(), v["checks"]["ran"].as_u64()), (Some(1), Some(0)), "{v}");

    // The same between two versions.
    let main = json!(w.cb.ns_hash_of("main").await.unwrap());
    let ten = json!(w.cb.ns_hash_of("ten").await.unwrap());
    let between = format!("from={}&to={}", main.as_str().unwrap(), ten.as_str().unwrap());
    let (s, d) = call(&w, &reader, "GET", &format!("/v1/compare?{between}&outline=100"), None).await;
    assert_eq!((s, &d["names"][0]["code"], &d["follows"]), (200, &v["names"][0]["code"], &json!(["c"])), "{d}");
    assert_eq!(d["changes"][0]["intent"], "Ten instead of one");
    assert_eq!(d["takesBack"], json!([]));
    let (s, d) = call(&w, &reader, "GET", &format!("/v1/compare/names?{between}&of=f"), None).await;
    assert_eq!((s, &d["names"][0]["code"]), (200, &v["names"][0]["code"]), "{d}");
    // And the way back, which takes the same changes back.
    let back = format!("from={}&to={}", ten.as_str().unwrap(), main.as_str().unwrap());
    let (_, d) = call(&w, &reader, "GET", &format!("/v1/compare?{back}&outline=100"), None).await;
    let each = |list: &str, k: &str| json!(d[list].as_array().unwrap().iter().map(|x| &x[k]).collect::<Vec<_>>());
    assert_eq!((&d["changes"], each("takesBack", "intent")), (&json!([]), json!(["Ten instead of one", "Test it"])), "{d}");
    let ten = &d["takesBack"][0]["id"];
    assert_eq!((each("names", "name"), &d["names"][0]["by"]), (json!(["f", "fIsTen"]), &json!([ten])), "{d}");
    // Only what one of them wrote.
    let (_, one) = call(&w, &reader, "GET", &format!("/v1/compare?{back}&outline=100&change={}", ten.as_str().unwrap()), None).await;
    assert_eq!((&one["change"], &one["all"], one["names"].as_array().unwrap().len()), (ten, &json!(2), 1), "{one}");
    assert_eq!(one["names"][0]["name"], "f");

    // What asks for nothing, or for too much, is told so; without a token nobody reads.
    for p in ["/v1/requests/1/names", "/v1/requests/1?outline=many", "/v1/compare", "/v1/requests/1?outline=1&since=2", "/v1/requests/1/nope"] {
        let (s, e) = get(p).await;
        assert!((400..500).contains(&s) && e["error"]["message"].is_string(), "{p}: {s} {e}");
    }
    assert_eq!(call(&w, "no-such-token", "GET", "/v1/compare", None).await.0, 401);
}

/// So a page can load any part of itself without the names of the whole review.
#[tokio::test]
async fn a_part_of_a_review_says_where_the_names_it_mentions_are() {
    let mut w = world().await;
    let more = EditRequest {
        source: Some("fn a.g(): Int { f() }\nfn a.h(): Int { a.g() + c() }\ntest big { f() > 10 }".into()),
        author: "agent:a".into(),
        intent: "More".into(),
        ..Default::default()
    };
    w.cb.edit("ten", &more).await.unwrap();
    let writer = w.writer.clone();
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    let get = async |p: &str| {
        let (s, v) = call(&w, &writer, "GET", p, None).await;
        assert_eq!(s, 200, "{p}: {v}");
        v
    };
    let v = get("/v1/requests/1?outline=0").await;
    let sections = |v: &Value| v["names"].as_array().unwrap().iter().map(|n| (n["name"].clone(), n["section"].clone())).collect::<Vec<_>>();
    let at = |xs: &[(&str, i32)]| xs.iter().map(|(n, s)| (json!(n), json!(s))).collect::<Vec<_>>();
    assert_eq!(sections(&v), at(&[("f", 0), ("a.g", 1), ("a.h", 2), ("big", 3)]));
    assert!(v.get("places").is_none(), "every name says where it is: {v}");
    for (name, text) in [("a.h", "Why not `f`?"), ("f", "Ten it is")] {
        let hash = v["names"].as_array().unwrap().iter().find(|n| n["name"] == name).unwrap()["after"].clone();
        let (s, c) = call(&w, &writer, "POST", "/v1/requests/1/comment", Some(json!({ "text": text, "name": name, "hash": hash }))).await;
        assert_eq!(s, 200, "{c}");
    }

    // One definition, with what was said about it. `c` only follows, so it has no section.
    let own = |name: &str, section: i32| json!({ "name": name, "section": section });
    let h = get("/v1/requests/1/names?of=a.h").await;
    assert_eq!((&h["request"]["title"], &h["request"]["revision"], &h["change"]), (&json!("Make f ten"), &json!(1), &Value::Null), "{h}");
    assert_eq!((h["names"].as_array().unwrap().len(), &h["names"][0]["name"]), (1, &json!("a.h")));
    assert_eq!((h["comments"].as_array().unwrap().len(), &h["comments"][0]["text"]), (1, &json!("Why not `f`?")));
    assert_eq!(h["places"], json!([own("a.g", 1), own("a.h", 2), own("f", 0)]));
    // The conversation, as the outline has it; then one comment, and the checks.
    let (v, talk) = (get("/v1/requests/1?outline=0").await, get("/v1/requests/1/comments").await);
    for k in ["comments", "changes", "moreComments", "moreChanges"] {
        assert_eq!(talk[k], v[k], "{k}");
    }
    assert_eq!((&talk["request"]["revisions"], &talk["places"]), (&v["request"]["revisions"], &json!([own("a.h", 2), own("f", 0)])));
    let one = get(&format!("/v1/requests/1/comments?of={}", v["comments"][1]["id"].as_str().unwrap())).await;
    assert_eq!((one["comments"].as_array().unwrap().len(), &one["places"]), (1, &json!([own("f", 0)])));
    let checks = get("/v1/requests/1/checks").await;
    assert_eq!((&checks["checks"]["failing"][0]["name"], &checks["places"]), (&json!("big"), &json!([own("big", 3)])), "{checks}");

    // The review of one change has sections of its own, and leads to the rest in that of all.
    let change = v["changes"].as_array().unwrap().iter().find(|c| c["intent"] == "More").unwrap()["id"].as_str().unwrap();
    let whole = json!({ "name": "f", "section": 0, "whole": true });
    let part = get(&format!("/v1/requests/1?outline=0&change={change}")).await;
    assert_eq!((sections(&part), &part["all"]), (at(&[("a.g", 0), ("a.h", 1), ("big", 2)]), &json!(4)), "{part}");
    assert_eq!((&part["places"], &part["change"]), (&json!([whole]), &json!(change)));
    let h = get(&format!("/v1/requests/1/names?of=a.h&change={change}")).await;
    assert_eq!((&h["places"], &h["change"]), (&json!([own("a.g", 0), own("a.h", 1), whole]), &json!(change)));
    // An id that is none of its changes asks for all of it.
    let all = get("/v1/requests/1?outline=0&change=nope").await;
    assert_eq!((sections(&all).len(), all.get("all"), all.get("change")), (4, None, None));

    // The same between two versions.
    let (main, ten) = (w.cb.ns_hash_of("main").await.unwrap(), w.cb.ns_hash_of("ten").await.unwrap());
    let d = get(&format!("/v1/compare/names?from={main}&to={ten}&of=a.h")).await;
    assert_eq!((&d["names"][0]["name"], &d["places"]), (&json!("a.h"), &json!([own("a.g", 1), own("a.h", 2)])), "{d}");
}

#[tokio::test]
async fn a_request_links_the_names_people_write_and_says_where_it_is_served() {
    let w = world().await;
    let writer = w.writer.clone();
    let reader = add_token(&w.dir, "human:bob", &["read".into()], None).unwrap();
    let hub = Arc::new(HttpStore::new(&w.svc.url, Some(writer.clone()), true).unwrap());
    let mut envs = Environments::new(Codebase::new(w.cb.store.clone()), Keyring::new(tmp(), w.cb.store.clone()).unwrap(), asking(&hub));
    let main = async |w: &World| w.cb.ns_hash_of("main").await.unwrap();
    for env in ["dev", "live"] {
        envs.create(env, None, None, None, "agent:a").await.unwrap();
        envs.promote(env, &main(&w).await, "agent:a", PromoteOptions::default()).await.unwrap();
    }
    let body = json!({ "source": "ten", "title": "Make f ten", "description": "`f` is what [c] adds to,\nnot `g`." });
    call(&w, &writer, "POST", "/v1/requests", Some(body)).await;
    call(&w, &writer, "POST", "/v1/requests/1/comment", Some(json!({ "text": "See `Int.toText`." }))).await;
    let (_, v) = call(&w, &reader, "GET", "/v1/requests/1?outline=0", None).await;
    let spans = v["about"][0]["spans"].as_array().unwrap_or_else(|| panic!("{v}"));
    let to = |s: &Value| (s["t"].as_str().unwrap().to_string(), s["to"].as_str().unwrap_or_default().to_string());
    assert_eq!(
        spans.iter().map(to).collect::<Vec<_>>(),
        [("f", "f"), (" is what ", ""), ("c", "c"), (" adds to,", ""), ("\n", ""), ("not ", ""), ("g", ""), (".", "")]
            .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(v["comments"][0]["doc"][0]["spans"][1]["toKind"], "builtin", "{v}");
    assert!(v.get("envs").is_none(), "nothing serves what isn't merged: {v}");

    call(&w, &writer, "POST", "/v1/requests/1/merge", None).await;
    let served = async || {
        let (s, v) = call(&w, &reader, "GET", "/v1/requests/1?outline=0", None).await;
        assert_eq!(s, 200, "{v}");
        v["envs"].as_array().unwrap().iter().map(|e| (e["env"].as_str().unwrap().to_string(), e["has"] == true)).collect::<Vec<_>>()
    };
    let says = |dev, live| vec![("dev".to_string(), dev), ("live".to_string(), live)];
    assert_eq!(served().await, says(false, false));
    let merged = main(&w).await;
    envs.promote("dev", &merged, "agent:a", PromoteOptions::default()).await.unwrap();
    assert_eq!(served().await, says(true, false));
    // Later code of its branch has it too; a rollback takes it away again.
    let more = EditRequest { source: Some("fn f(): Int { 11 }".into()), author: "agent:a".into(), intent: "Eleven".into(), ..Default::default() };
    envs.cb.edit("main", &more).await.unwrap();
    envs.promote("live", &main(&w).await, "agent:a", PromoteOptions::default()).await.unwrap();
    assert_eq!(served().await, says(true, true));
    envs.rollback("dev", None, "agent:a", None).await.unwrap();
    assert_eq!(served().await, says(false, true));
    // A token for some environments hears of those only.
    let dev_only = add_token(&w.dir, "agent:dev", &["read".into()], Some(vec!["dev".into()])).unwrap();
    let (_, v) = call(&w, &dev_only, "GET", "/v1/requests/1?outline=0", None).await;
    assert_eq!(v["envs"].as_array().unwrap().len(), 1, "{v}");
}

#[tokio::test]
async fn a_conflict_says_what_each_side_changed_it_for() {
    let mut w = world().await;
    let writer = w.writer.clone();
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    let twelve = EditRequest { source: Some("fn f(): Int { 12 }".into()), author: "agent:a".into(), intent: "Twelve is better".into(), ..Default::default() };
    w.cb.edit("main", &twelve).await.unwrap();
    let (_, v) = call(&w, &writer, "GET", "/v1/requests/1?outline=0", None).await;
    let sides = |v: &Value| v["candidates"].as_array().unwrap().iter().map(|c| (c["intent"].clone(), c["here"].clone())).collect::<Vec<_>>();
    let ten = (json!("Ten instead of one"), json!(true));
    assert_eq!((&v["held"][0]["name"], sides(&v["held"][0])), (&json!("f"), vec![ten, (json!("Twelve is better"), json!(false))]), "{v}");
    let theirs = &v["held"][0]["candidates"][1];
    assert!(theirs["author"] == "agent:a" && theirs["time"].is_string() && v.get("both").is_none(), "{v}");

    // Where they go together nobody has to settle it, and the page can still say so.
    let words = "fn many(n: Int): Text { if n < 1 { \"none\" } else { \"lots\" } }";
    let save = async |cb: &mut Codebase, branch: &str, source: String, intent: &str| {
        let req = EditRequest { source: Some(source), author: "agent:a".into(), intent: intent.into(), ..Default::default() };
        cb.edit(branch, &req).await.unwrap();
    };
    save(&mut w.cb, "main", words.into(), "Words").await;
    w.cb.fork("main", "nothing").await.unwrap();
    save(&mut w.cb, "nothing", words.replace("none", "nothing"), "Say nothing").await;
    save(&mut w.cb, "main", words.replace("lots", "plenty"), "Say plenty").await;
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "nothing" }))).await;
    let (_, v) = call(&w, &writer, "GET", "/v1/requests/2?outline=100", None).await;
    let both = vec![(json!("Say nothing"), json!(true)), (json!("Say plenty"), json!(false))];
    assert_eq!((&v["both"][0]["name"], sides(&v["both"][0]), &v["held"]), (&json!("many"), both, &json!([])), "{v}");
    assert!(v["mergeable"] == true && v["names"][0]["code"].to_string().contains("plenty"), "{v}");
}

/// Whoever reads a request in conflict sees where the two sides meet, and whoever may write settles
/// it there.
#[tokio::test]
async fn a_conflict_is_settled_through_the_store() {
    let mut w = world().await;
    let writer = w.writer.clone();
    let ada = add_token(&w.dir, "human:ada", &["write".into()], None).unwrap();
    let reader = add_token(&w.dir, "human:bob", &["read".into()], None).unwrap();
    let twelve = EditRequest { source: Some("fn f(): Int { 12 }".into()), author: "agent:a".into(), intent: "Twelve is better".into(), ..Default::default() };
    w.cb.edit("main", &twelve).await.unwrap();
    // The page of a request that isn't open yet can say it too.
    let (s, before) = call(&w, &reader, "GET", "/v1/requests/new/conflicts?source=ten", None).await;
    assert_eq!((s, &before["request"]["n"]), (200, &json!(0)), "{before}");
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    let (s, v) = call(&w, &reader, "GET", "/v1/requests/1/conflicts", None).await;
    assert_eq!((s, &v["conflicts"], &v["request"]["n"]), (200, &before["conflicts"], &json!(1)), "{v}");
    let [c] = &v["conflicts"].as_array().unwrap()[..] else { panic!("{v}") };
    assert_eq!((&c["name"], c["sides"].as_array().unwrap().len(), &c["library"]), (&json!("f"), 2, &Value::Null));
    assert_eq!((&c["code"][0]["folded"], &c["code"][1]["ways"][1]["text"]), (&json!(false), &json!("  10\n")), "{c}");
    assert_eq!(v["places"][0]["name"], "f");

    let says = |say: Value| json!({ "answers": [{ "name": "f", "seen": c["seen"], "says": [say] }] });
    let resolve = async |token: &str, body: Value| call(&w, token, "POST", "/v1/requests/1/resolve", Some(body)).await;
    assert_eq!(resolve(&reader, says(json!(0))).await.0, 403);
    for bad in [json!({}), says(json!("mine")), says(json!(-1)), says(json!({ "code": "1" })), json!({ "answers": [{ "name": "f" }] })] {
        let (s, e) = resolve(&ada, bad).await;
        assert!(s == 400 && e["error"]["message"].as_str().unwrap().starts_with("resolve needs answers: "), "{e}");
    }
    let (s, e) = resolve(&ada, says(json!({ "text": "  \"eleven\"" }))).await;
    let wrong = &e["error"]["detail"]["wrong"][0];
    assert_eq!((s, &e["error"]["code"], &wrong["quote"]), (400, &json!("check"), &json!("\"eleven\"")), "{e}");
    // An agent in Ada's terminal answers as itself.
    let (s, r) = resolve(&ada, json!({ "as": "agent:helper", "answers": says(json!({ "text": "  11" }))["answers"] })).await;
    assert_eq!((s, r["resolved"].get("held"), r["request"]["revisions"].as_array().map(Vec::len)), (200, None, Some(2)), "{r}");
    let last = &r["request"]["revisions"][1];
    assert_eq!((&last["by"], &last["responsible"]), (&json!("agent:helper"), &json!("human:ada")));
    let (_, v) = call(&w, &reader, "GET", "/v1/requests/1?outline=50", None).await;
    let last = v["changes"].as_array().unwrap().last().unwrap();
    assert_eq!((&last["intent"], &last["author"], &v["mergeable"]), (&json!("Resolve the conflict in f"), &json!("agent:helper"), &json!(true)), "{v}");
    let (_, v) = call(&w, &reader, "GET", "/v1/requests/1/conflicts", None).await;
    assert_eq!(v["conflicts"], json!([]));
    let (s, m) = call(&w, &writer, "POST", "/v1/requests/1/merge", None).await;
    assert_eq!(s, 200, "{m}");
}

/// A program in Shadowlang reads 1 MiB of JSON at once, so a request with more than that to say
/// still has a page: its newest comments are whole, older ones say how they begin.
#[tokio::test]
async fn a_request_with_a_very_long_conversation_still_fits_a_page() {
    let mut w = world().await;
    let writer = w.writer.clone();
    let body = json!({ "source": "ten", "title": "Make f ten", "description": "Ten is more than one." });
    call(&w, &writer, "POST", "/v1/requests", Some(body)).await;
    let more = EditRequest { source: Some("fn f(): Int { 11 }".into()), author: "agent:a".into(), intent: "Eleven".into(), ..Default::default() };
    w.cb.edit("ten", &more).await.unwrap();
    call(&w, &writer, "POST", "/v1/requests/1/revise", None).await;
    let reader = add_token(&w.dir, "human:bob", &["read".into()], None).unwrap();
    let get = |p: &'static str| call(&w, &reader, "GET", p, None);
    // More than are read, each of 3,000 characters.
    let text = |i: usize| format!("{i}: `f`\n\n- **is**\n- {}", "é is one letter ".repeat(200));
    let said = |i: usize| json!({ "author": "agent:a", "text": text(i), "at": "2026-12-22T07:00:00.000Z" }).to_string();
    for i in 1..=520 {
        assert!(w.cb.store.put_if_absent(&format!("comments/1/{i:06}"), &said(i)).await.unwrap());
    }
    let (s, v) = get("/v1/requests/1?outline=800").await;
    assert_eq!(s, 200, "{v}");
    assert!(v.to_string().len() < 1024 * 1024, "{} bytes", v.to_string().len());
    let comments = v["comments"].as_array().unwrap();
    assert_eq!((comments.len(), &v["moreComments"], &comments[0]["id"], &comments[499]["id"]), (500, &json!(20), &json!("000021"), &json!("000520")));
    let whole = comments.iter().filter(|c| c.get("cut").is_none()).count();
    assert!(whole > 10 && comments[500 - whole..].iter().all(|c| c["doc"].is_array() && c.get("cut").is_none()), "the newest {whole}");
    let old = &comments[0];
    assert!(old["cut"] == true && old.get("doc").is_none() && old["text"].as_str().unwrap().starts_with("21: f is é is one"), "{old}");
    assert!((190..=200).contains(&old["text"].as_str().unwrap().chars().count()), "{old}");
    // What it changes has its place beside them.
    assert!(v["names"][0]["code"].is_array() && v["changes"][0]["intent"] == "Ten instead of one", "{}", v["names"]);
    // The rest of an older one, when someone asks for it.
    let (s, c) = get("/v1/requests/1/comments?of=000021,nope").await;
    assert_eq!((s, c["comments"].as_array().map(Vec::len)), (200, Some(1)), "{c}");
    assert!(c["comments"][0]["text"].as_str().unwrap().chars().count() > 3000 && c["comments"][0]["doc"][0]["spans"][1]["to"] == "f", "{c}");
    // A list says what each is, not all it says.
    let (_, l) = get("/v1/requests?state=all").await;
    assert!(l["requests"][0]["title"] == "Make f ten" && l["requests"][0].get("description").is_none(), "{l}");
    let offered = v["request"]["revisions"].as_array().unwrap();
    assert_eq!((offered.len(), &l["requests"][0]["revisions"]), (2, &json!([offered[1]])), "the last one");
    assert_eq!(l["requests"][0]["revision"], json!(2));
    // Which changes a revision offered is for whoever reads the whole request.
    let fields = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let ((_, o), (_, v)) = (get("/v1/requests/1?outline=0").await, get("/v1/requests/1").await);
    assert_eq!(
        (fields(&l["requests"][0]["revisions"][0]), fields(&o["request"]["revisions"][1])),
        (vec!["at".into(), "by".into()], vec!["at".into(), "by".into()])
    );
    assert_eq!(v["request"]["revisions"][1]["heads"].as_array().map(Vec::len), Some(1), "{v}");
    call(&w, &writer, "POST", "/v1/requests/1/merge", None).await;
    let (_, l) = get("/v1/requests?state=merged").await;
    assert!(l["requests"][0]["merged"]["result"].is_string() && l["requests"][0]["merged"].get("changes").is_none(), "{l}");
}

#[tokio::test]
async fn a_request_brings_docs_through_the_store() {
    let mut w = world().await;
    let words = "/// Ten, for now.\npub fn f(): Int { 10 }\n\n/// All about it.\ndoc about\n";
    w.cb.edit("ten", &EditRequest { source: Some(words.into()), author: "agent:a".into(), intent: "Say so".into(), ..Default::default() }).await.unwrap();
    let (store, writer) = (w.cb.store.clone(), w.writer.clone());
    call(&w, &writer, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Ten" }))).await;

    let (s, v) = call(&w, &writer, "GET", "/v1/requests/1?outline=100", None).await;
    let names: Vec<(&str, &str)> = v["names"].as_array().unwrap().iter().map(|n| (n["name"].as_str().unwrap(), n["kind"].as_str().unwrap())).collect();
    assert_eq!((s, names), (200, vec![("f", "fn"), ("doc about", "doc")]), "{v}");
    let (s, page) = call(&w, &writer, "GET", "/v1/requests/1/names?of=doc%20about", None).await;
    assert_eq!((s, &page["names"][0]["code"]), (200, &v["names"][1]["code"]), "{page}");
    let on = json!({ "text": "Which?", "name": "doc about", "hash": page["names"][0]["after"], "line": 1 });
    let (s, c) = call(&w, &writer, "POST", "/v1/requests/1/comment", Some(on)).await;
    assert_eq!((s, c["quote"].as_str()), (200, Some("/// All about it.")), "{c}");
    let (s, c) = call(&w, &writer, "GET", "/v1/requests/1/checks", None).await;
    assert_eq!((s, c["checks"]["errors"].as_u64()), (200, Some(0)), "{c}");

    // An older client that writes the record back doesn't know the docs it offers.
    let o = store.get("requests/1").await.unwrap().unwrap();
    let there: Request = serde_json::from_str(&o.body).unwrap();
    let mut older = there.clone();
    assert!(older.revisions[0].docs.take().is_some());
    older.looks_good = vec!["agent:a".into()];
    assert!(store.put_if_match("requests/1", &json!(older).to_string(), Some(&o.etag)).await.unwrap().is_some());
    let o = store.get("requests/1").await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Request>(&o.body).unwrap().revisions, there.revisions);
    // Nor does anyone offer others in their place.
    let mut other = there.clone();
    other.revisions[0].docs.as_mut().unwrap().map = "sh2_x".into();
    assert!(store.put_if_match("requests/1", &json!(other).to_string(), Some(&o.etag)).await.is_err());

    let (s, m) = call(&w, &writer, "POST", "/v1/requests/1/merge", None).await;
    assert_eq!((s, &m["merge"]["docs"]), (200, &json!(["f", "pub f", "doc about"])), "{m}");
    let main = w.cb.doc_map("main").await.unwrap();
    assert!(main.names.contains_key("f") && main.public.contains("f") && main.pages.contains_key("about"), "{main:?}");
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
    // An older client doesn't know the patch its branch was at, and leaves it out.
    let mut older = stored.clone();
    assert!(older.revisions[0].patch.take().is_some());
    older.looks_good = vec!["agent:a".into()];
    assert!(store.put_if_match("requests/1", &put(&older), Some(&o.etag)).await.unwrap().is_some());
    // The store says who answers for a revision too, and keeps it when an older client leaves it out.
    let ada = add_token(&w.dir, "human:ada", &["write".into()], None).unwrap();
    let mut hers = Codebase::new(Arc::new(HttpStore::new(&w.svc.url, Some(ada), true).unwrap()));
    let more = EditRequest { source: Some("fn f(): Int { 11 }".into()), author: "human:ada".into(), intent: "Eleven".into(), ..Default::default() };
    hers.edit("ten", &more).await.unwrap();
    shadow_deploy::requests::revise(&mut hers, 1, "agent:a", Some("agent:a")).await.unwrap();
    for older in [false, true] {
        let o = store.get("requests/1").await.unwrap().unwrap();
        let mut r: Request = serde_json::from_str(&o.body).unwrap();
        assert_eq!(r.answered_for_by(), ["agent:a", "human:ada"], "{older}");
        r.revisions[1].responsible = (!older).then(|| "agent:a".into());
        r.looks_good = vec!["agent:a".into()];
        assert!(store.put_if_match("requests/1", &put(&r), Some(&o.etag)).await.unwrap().is_some());
    }
    let last = store.get("requests/1").await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Request>(&last.body).unwrap().answered_for_by()[1], "human:ada");
    // A new request is open and unmarked.
    let mut bad = stored.clone();
    bad.n = 2;
    bad.state = "closed".into();
    bad.closed = Some(shadow_deploy::requests::Done { by: "agent:a".into(), at: "now".into(), rejected: false });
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
    let c = shadow_deploy::requests::comment(store.as_ref(), 1, Comment::by("agent:a", None, "Nice")).await.unwrap();
    let k = format!("comments/1/{}", c.id);
    let o = store.get(&k).await.unwrap().unwrap();
    assert!(store.put_if_match(&k, &json!({ "author": "agent:a", "text": "Changed", "at": "now" }).to_string(), Some(&o.etag)).await.is_err());
    assert!(store.put_if_match("comments/1/x", &json!({ "author": "agent:a", "text": " ", "at": "now" }).to_string(), None).await.is_err());
}
