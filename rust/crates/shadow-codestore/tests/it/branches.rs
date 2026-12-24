//! Deleting branches through the store: `/v1/branches`, who may, and what nobody can do by writing
//! to the store directly.

use crate::common::{api, asking, tmp};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::log::{Line, Log};
use shadow_deploy::Keyring;
use shadow_deploy::branches::{Which, delete, restore};
use shadow_deploy::env::Environments;
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const ADA: &str = "human:ada";

struct World {
    svc: Served,
    dir: PathBuf,
    /// Ada's.
    envs: Environments,
    token: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl World {
    async fn new() -> World {
        let (dir, log) = (tmp(), Arc::new(Mutex::new(vec![])));
        let (bucket, lines): (Arc<dyn ObjectStore>, _) = (Arc::new(MemoryStore::new()), log.clone());
        let log_to = Log::new(move |l: Line| lines.lock().unwrap().push(l.text().to_string()));
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), objects: Some(bucket), log: Some(log_to), ..Default::default() }).await.unwrap();
        let token = add_token(&dir, ADA, &["read".into(), "write".into()], None).unwrap();
        let hub = Arc::new(HttpStore::new(&svc.url, Some(token.clone()), true).unwrap());
        let store: Arc<dyn ObjectStore> = hub.clone();
        let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store).unwrap(), asking(&hub));
        envs.cb.init().await.unwrap();
        let mut w = World { svc, dir, envs, token, log };
        w.edit("main", "count").await;
        w
    }

    async fn edit(&mut self, branch: &str, name: &str) {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let source = Some(format!("fn {name}(): Int {{ 1 }}"));
        let req = EditRequest { source, author: ADA.into(), intent: format!("Add {name}"), ..Default::default() };
        self.envs.cb.edit(branch, &req).await.unwrap();
    }

    async fn branch(&mut self, branch: &str, name: &str) {
        self.envs.cb.fork("main", branch).await.unwrap();
        self.edit(branch, name).await;
    }

    async fn post(&self, token: &str, op: &str, body: Value) -> (u16, Value) {
        api(&self.svc.url, token, "POST", &format!("/v1/branches/{op}"), Some(body)).await
    }

    fn token(&self, principal: &str, scopes: &[&str]) -> String {
        add_token(&self.dir, principal, &scopes.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_goes_and_comes_back_through_the_store() {
    let mut w = World::new().await;
    w.branch("agent/two", "a").await;
    w.branch("done", "b").await;
    w.envs.cb.merge("done", "main", ADA).await.unwrap();
    let was = w.envs.cb.get_branch("agent/two").await.unwrap().unwrap().0;

    // Here as in a project of one's own.
    let which = Which::These(vec!["agent/two".into(), "nope".into()]);
    let done = delete(&mut w.envs, &which, ADA).await.unwrap();
    let two = &done.deleted[0];
    assert_eq!((two.branch.as_str(), two.ns.as_str(), two.lost[0].intent.as_str()), ("agent/two", was.ns.as_str(), "Add a"));
    let (name, why) = &done.kept[0];
    assert_eq!((name.as_str(), why.text.as_str(), why.help.len()), ("nope", "there is no branch `nope`", 1));
    assert_eq!(delete(&mut w.envs, &Which::MergedBut(vec![]), ADA).await.unwrap().deleted[0].branch, "done");
    assert_eq!(w.envs.cb.branches().await.unwrap(), ["main"]);
    let said = w.log.lock().unwrap().iter().filter(|l| l.contains("deleted branch")).cloned().collect::<Vec<_>>();
    assert!(said.len() == 2 && said[0].starts_with("human:ada deleted branch agent/two"), "{said:?}");

    // Anybody who reads the project sees what there was.
    let gone = w.envs.cb.gone("agent/two").await.unwrap().unwrap();
    assert_eq!((gone.by.as_str(), &gone.ptr), (ADA, &was));
    assert_eq!(restore(&mut w.envs, "agent/two", "agent/two", ADA).await.unwrap(), was);
    assert_eq!(w.envs.cb.get_branch("agent/two").await.unwrap().unwrap().0, was);
    // An error says what helps, wherever it was made.
    let e = restore(&mut w.envs, "agent/two", "agent/two", ADA).await.unwrap_err();
    assert_eq!((e.text.as_str(), e.help[0].message.as_str()), ("`agent/two` isn't deleted", "`shadow switch agent/two` goes to it"));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_those_who_write_delete_branches_each_in_their_own_name() {
    let mut w = World::new().await;
    for name in ["one", "two", "three"] {
        w.branch(name, name).await;
    }
    let reader = w.token("human:bob", &["read"]);
    let server = w.token("runtime:web1", &["read", "runtime"]);
    for token in [&reader, &server] {
        for (op, body) in [("delete", json!({ "branches": ["one"] })), ("restore", json!({ "branch": "one" }))] {
            let (status, v) = w.post(token, op, body).await;
            assert_eq!((status, &v["error"]["code"]), (403, &json!("guard")), "{v}");
        }
    }
    // An agent at work with a person's token says so; nobody else's name counts.
    let agent = w.token("agent:claude", &["read", "write"]);
    for (branch, token, as_, by) in
        [("one", &w.token, "agent:claude", "agent:claude"), ("two", &w.token, "human:morgan", ADA), ("three", &agent, "human:ada", "agent:claude")]
    {
        let (status, v) = w.post(token, "delete", json!({ "branches": [branch], "as": as_ })).await;
        assert_eq!((status, &v["deleted"][0]["branch"]), (200, &json!(branch)), "{v}");
        assert_eq!(w.envs.cb.gone(branch).await.unwrap().unwrap().by, by);
    }

    let many: Vec<String> = (0..101).map(|i| format!("b{i}")).collect();
    for (op, body) in [
        ("delete", json!({})),
        ("delete", json!({ "branches": [] })),
        ("delete", json!({ "branches": "one" })),
        ("delete", json!({ "branches": many })),
        ("restore", json!({})),
        ("restore", json!({ "branch": "one", "to": "../main" })),
    ] {
        let (status, v) = w.post(&w.token, op, body).await;
        assert_eq!((status, &v["error"]["code"]), (400, &json!("usage")), "{op}: {v}");
    }
    let (status, v) = w.post(&w.token, "rename", json!({})).await;
    assert_eq!((status, &v["error"]["code"]), (404, &json!("missing")), "{v}");
    w.svc.close().await;
}

/// What the store notes of a deleted branch is its own: nobody can say in another's name that a
/// branch was deleted, or have an old one come back as something that it never was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_writes_what_the_store_notes_of_a_deleted_branch() {
    let mut w = World::new().await;
    w.branch("one", "a").await;
    delete(&mut w.envs, &Which::These(vec!["one".into()]), ADA).await.unwrap();
    let store = w.envs.cb.store.clone();
    let keys = store.list("refs/gone/").await.unwrap();
    let there = store.get(&keys[0]).await.unwrap().unwrap();
    let e = store.put_if_match(&keys[0], &there.body.replace(ADA, "human:morgan"), Some(&there.etag)).await.unwrap_err();
    assert!(e.to_string().contains("refs/gone/"), "{e}");
    assert!(store.put_if_absent("refs/gone/abc", &there.body).await.is_err());
    let batch = json!({ "puts": [{ "key": "refs/gone/abc", "body": there.body }] });
    let (status, v) = api(&w.svc.url, &w.token, "POST", "/v1/batch", Some(batch)).await;
    assert_eq!((status, store.list("refs/gone/").await.unwrap()), (403, keys), "{v}");
    // Nor does anybody delete a pointer: only the store does, once it has noted what it was.
    assert!(store.delete("refs/ns/main").await.is_err());
    w.svc.close().await;
}
