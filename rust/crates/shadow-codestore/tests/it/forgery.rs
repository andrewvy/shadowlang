//! Forging and poisoning what the Hub keeps beside the code (security review, 2026-12-21).
//!
//! Each test is an attack by an agent's token on a project whose `main` has the default branch
//! rule (an agent's changes land only through a request a person approved). Each one passed
//! against the Hub before its fix:
//!
//! - a change's author is written by whoever writes the change, so an agent could sign its
//!   changes as a person and merge its own request into `main` with no approval;
//! - `testcache/` took anyone's results, so an agent could mark a failing test as passing and the
//!   request's page (what an approver reads) showed every test green;
//! - `refs/docs/<branch>` moved for anyone, so an agent could rewrite `main`'s docs and its `pub`
//!   set (what a library exports when published) without a request.

use crate::common;
use shadow_core::log::Log;

use common::{FakePasskey, api, tmp};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, DocMap, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::requests::{self, Opening};
use shadow_store::http::HttpStore;
use std::sync::Arc;

async fn post(base: &str, p: &str, k: &str, body: Value) -> Value {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    serde_json::from_str(&r.text().await.unwrap()).unwrap()
}

fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

struct World {
    svc: Served,
    ada: String,
    agent: String,
}

/// A Hub whose trust root gives `main` its default rule, `main` written by a person, and a
/// writer token for an agent.
async fn world(base: &str) -> World {
    let dir = tmp();
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap();
    let agent = add_token(&dir, "agent:claude", &["write".into()], None).unwrap();
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let mut cb = Codebase::new(store(&svc, &ada));
    cb.init().await.unwrap();
    cb.edit("main", &EditRequest { source: Some(base.into()), author: "human:ada".into(), intent: "base".into(), ..Default::default() }).await.unwrap();
    let mut morgan = FakePasskey::new(&svc.url);
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await;
    let reg = post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": morgan.register(&begin), "label": "key" })).await;
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&reg["request"]) })).await;
    assert_eq!(done["done"], json!(true), "{done}");
    World { svc, ada, agent }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_cant_sign_its_changes_as_a_person_to_skip_mains_approval() {
    let w = world("fn f(): Int { 1 }\n").await;
    let mut agent = Codebase::new(store(&w.svc, &w.agent));
    agent.fork("main", "sneak").await.unwrap();
    // The change says a person wrote it. Before the fix the store took it, the request needed no
    // approval (no change by an agent would land), and the agent merged it into main itself.
    let forged = agent
        .edit("sneak", &EditRequest { source: Some("fn f(): Int { 666 }".into()), author: "human:ada".into(), intent: "harmless".into(), ..Default::default() })
        .await;
    if forged.is_ok() {
        let (s, r) = api(&w.svc.url, &w.agent, "POST", "/v1/requests", Some(json!({ "source": "sneak", "title": "Harmless" }))).await;
        assert_eq!(s, 200, "{r}");
        let (s, m) = api(&w.svc.url, &w.agent, "POST", "/v1/requests/1/merge", None).await;
        assert_ne!(s, 200, "an agent merged its own change into main with no approval: {m}");
    }
    let e = forged.expect_err("a change an agent's token writes is the agent's");
    assert!(e.message().contains("agent:claude") && e.message().contains("human:ada"), "{}", e.message());

    // Written as its own, the same change waits for a person.
    agent
        .edit(
            "sneak",
            &EditRequest { source: Some("fn f(): Int { 666 }".into()), author: "agent:claude".into(), intent: "harmless".into(), ..Default::default() },
        )
        .await
        .unwrap();
    let (s, r) = api(&w.svc.url, &w.agent, "POST", "/v1/requests", Some(json!({ "source": "sneak", "title": "Harmless" }))).await;
    assert_eq!(s, 200, "{r}");
    let n = r["n"].as_u64().unwrap();
    let (s, m) = api(&w.svc.url, &w.agent, "POST", &format!("/v1/requests/{n}/merge"), None).await;
    assert_eq!((s, m["error"]["code"].as_str()), (400, Some("pending")), "{m}");

    // A person's token may still bring an agent's changes from elsewhere: that only asks for more.
    let mut ada = Codebase::new(store(&w.svc, &w.ada));
    ada.fork("main", "theirs").await.unwrap();
    ada.edit("theirs", &EditRequest { source: Some("fn g(): Int { 2 }".into()), author: "agent:local".into(), intent: "g".into(), ..Default::default() })
        .await
        .unwrap();
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_cant_mark_a_failing_test_as_passing_on_a_requests_page() {
    let w = world("fn f(): Int { 1 }\ntest fIsOne { f() == 1 }\n").await;
    let mut agent = Codebase::new(store(&w.svc, &w.agent));
    agent.fork("main", "ten").await.unwrap();
    agent
        .edit("ten", &EditRequest { source: Some("fn f(): Int { 10 }".into()), author: "agent:claude".into(), intent: "Ten".into(), ..Default::default() })
        .await
        .unwrap();
    let ns = agent.get_ns(&agent.ns_hash_of("ten").await.unwrap()).await.unwrap();
    let test = ns.get("fIsOne").expect("the test, moved onto the new f").clone();
    let key = format!("testcache/{test}--{}", shadow_deploy::testruns::test_handlers_id());
    let poisoned = agent.store.put_if_absent(&key, r#"{"pass":true}"#).await;
    assert!(poisoned.is_err(), "the store took a test result from an agent's token");

    let (s, r) = api(&w.svc.url, &w.agent, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Ten" }))).await;
    assert_eq!(s, 200, "{r}");
    let (s, v) = api(&w.svc.url, &w.ada, "GET", &format!("/v1/requests/{}", r["n"]), None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!((v["checks"]["tests"].as_u64(), v["checks"]["passed"].as_u64()), (Some(1), Some(0)), "the page an approver reads: {}", v["checks"]);
    assert_eq!(v["checks"]["failing"][0]["name"], "fIsOne");

    // Doc example results are the Hub's to write too.
    assert!(agent.store.put_if_absent(&format!("docresults/{test}"), r#"{"ok":"true"}"#).await.is_err());
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_cant_rewrite_mains_docs_or_what_it_exports() {
    let w = world("fn api(): Int { helper() }\nfn helper(): Int { 1 }\n").await;
    let mut agent = Codebase::new(store(&w.svc, &w.agent));
    // Making `helper` public on main would export it in main's next release.
    let r = agent
        .update_docs("main", &mut |_, base: &DocMap| {
            let mut m = base.clone();
            m.public.insert("helper".into());
            Ok(m)
        })
        .await;
    assert!(r.is_err(), "an agent changed main's pub set without a request");
    let e = r.unwrap_err();
    assert!(e.message().contains("approved request"), "{}", e.message());
    let mut ada = Codebase::new(store(&w.svc, &w.ada));
    assert!(ada.doc_map("main").await.unwrap().public.is_empty());
    // Its own branches' docs are its own.
    agent.fork("main", "mine").await.unwrap();
    agent
        .update_docs("mine", &mut |_, base: &DocMap| {
            let mut m = base.clone();
            m.public.insert("api".into());
            Ok(m)
        })
        .await
        .unwrap();
    // They come to main with a request, which waits for a person as code does, and which offers
    // them in nobody else's name.
    let words = Opening { source: "mine".into(), target: "main".into(), title: "Export it".into(), description: String::new() };
    for (by, says) in [("human:ada", "only human:ada can offer docs in their name"), ("claude", "are by agent:<name>, not by `claude`"), ("", "not by ``")] {
        let e = requests::open(&mut agent, &words, by, None).await.unwrap_err();
        assert!(e.message().contains(says), "{}", e.message());
    }
    requests::open(&mut agent, &words, "agent:claude", None).await.unwrap();
    for n in 1..=4 {
        let (s, m) = api(&w.svc.url, &w.agent, "POST", &format!("/v1/requests/{n}/merge"), None).await;
        assert_ne!(s, 200, "an agent merged its own docs into main with no approval: {m}");
    }
    assert!(ada.doc_map("main").await.unwrap().public.is_empty());
    // A person still edits main's docs directly.
    ada.update_docs("main", &mut |_, base: &DocMap| {
        let mut m = base.clone();
        m.public.insert("api".into());
        Ok(m)
    })
    .await
    .unwrap();
    w.svc.close().await;
}
