//! The Hub's passkey pages and the attacks on its trust root.

use crate::common;
use shadow_core::log::Log;

use common::{FakePasskey, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::util::b64url;
use shadow_deploy::{EnvRule, Keyring, Trust};
use shadow_server::{ServeOptions, serve};
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

const APP: &str = r#"fn api.hello(name: Text): Text { "Hello, " ++ name ++ "!" }"#;

async fn post(base: &str, p: &str, k: &str, body: Value) -> Result<Value, String> {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    let ok = r.status().is_success();
    let j: Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    if ok { Ok(j) } else { Err(j["error"]["message"].as_str().unwrap_or("").to_string()) }
}

async fn start(dir: PathBuf, objects: Option<Arc<dyn ObjectStore>>, no_memory: bool) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, objects, no_memory, log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

/// Set the trust root up through the setup page's endpoints.
async fn setup(svc: &Served, pk: &mut FakePasskey) {
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await.unwrap();
    let reg = post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": pk.register(&begin), "label": "My passkey" }))
        .await
        .unwrap();
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": pk.assert(&reg["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    // The setup link is now dead, and nobody can write another root.
    let e = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:mallory" })).await.unwrap_err();
    assert!(e.contains("not valid"), "{e}");
}

fn env_entry(trust: &Trust, env: &str) -> Value {
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!(env));
    op.insert("rule".into(), serde_json::to_value(EnvRule::default()).unwrap());
    trust.next(op, "human:morgan")
}

/// Drops main's branch rule, for tests about other things whose agent edits main directly.
fn branch_off(trust: &Trust) -> Value {
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!("main"));
    op.insert("rule".into(), Value::Null);
    trust.next(op, "human:morgan")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_on_another_machine_tokens_passkey_setup_approval_page_and_a_runtime_node() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let admin = store(&svc, svc.svc.admin_token.as_deref().unwrap());
    assert!(admin.describe().await.unwrap().guarded);
    let mut pk = FakePasskey::new(&svc.url);
    setup(&svc, &mut pk).await;

    // An agent machine: a write token, no human keys.
    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let e = agent.put_if_absent("trust/000000", "{}").await.unwrap_err().to_string();
    assert!(e.to_lowercase().contains("root"), "{e}");
    let s: Arc<dyn ObjectStore> = agent.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let _ = envs.cb.init().await;
    let trust = envs.trust().await.unwrap().unwrap();
    assert_eq!(trust.human_principals()[0], "human:morgan");
    // Declaring prod strict is a trust change only a human can sign.
    let entry = env_entry(&trust, "prod");
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    let entry = branch_off(&envs.trust().await.unwrap().unwrap());
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:claude".into(), intent: "load".into(), ..Default::default() }).await.unwrap();
    let routes = [("GET /hello/:name".to_string(), "api.hello".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), Some(vec!["Db".into(), "Log".into()]), None, "agent:claude").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let e = envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
    assert_eq!(e.code, "pending", "{}", e.message());
    let id = e.detail["request"].as_str().unwrap().to_string();
    // The agent gets a link for the person. The page shows evidence the service rebuilt.
    let link = agent.approval_link("prod", &id).await.unwrap();
    let lk = link.split("#k=").nth(1).unwrap().to_string();
    let page = reqwest::get(link.split('#').next().unwrap()).await.unwrap().text().await.unwrap();
    assert!(page.contains("navigator.credentials"));
    let review = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await.unwrap();
    assert_eq!(review["matches"], json!(true));
    let screen = review["screen"].as_str().unwrap();
    assert!(screen.contains("first promotion"), "{screen}");
    assert!(screen.to_lowercase().contains("their own words"), "{screen}");
    // A wrong link key is refused.
    let e = post(&svc.url, &format!("/ui/review/prod/{id}"), &"x".repeat(32), json!({})).await.unwrap_err();
    assert!(e.contains("not valid"), "{e}");
    let ok = post(&svc.url, &format!("/ui/approve/prod/{id}"), &lk, json!({ "assertion": pk.assert(&review["request"]) })).await.unwrap();
    assert!(ok["message"].as_str().unwrap().contains("Approved by human:morgan"), "{ok}");
    let done = envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.unwrap();
    assert_eq!(done.record.ns.as_deref(), Some(ns.as_str()));

    // A runtime node somewhere else: reads code and writes app data, the trust root pinned.
    let rt = store(&svc, &add_token(&dir, "runtime:node1", &["runtime".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = rt.clone();
    let rt_envs =
        Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions { trust_root: Some(trust.root.clone()), ..Default::default() });
    let srv =
        serve(Codebase::new(rt.clone()), rt_envs, "prod", ServeOptions { host: "127.0.0.1".into(), port: 0, ..Default::default() }, Log::none()).await.unwrap();
    assert_eq!(reqwest::get(format!("http://{}/hello/Ada", srv.addr)).await.unwrap().text().await.unwrap(), "Hello, Ada!");
    srv.stop().await;
    // The runtime token cannot move pointers.
    assert!(rt.put_if_match("refs/env/prod", "{}", Some("x")).await.unwrap_err().to_string().contains("may not"));
    // Plain HTTP to another machine is refused before any token is sent.
    assert!(HttpStore::new("http://store.example.com:7070", Some("t".into()), false).is_err());
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enroll_a_second_person_through_the_enroll_page() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let writer = store(&svc, &add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    // The new root is pinned at once, not at the next start.
    let root = Trust::load(writer.as_ref(), None).await.unwrap().unwrap().root;
    assert_eq!(writer.describe().await.unwrap().trust_root, Some(root));
    let link = writer.enroll_link("human:ada", false).await.unwrap();
    let k = link.split("#k=").nth(1).unwrap().to_string();
    // The link is for that name only.
    let e = post(&svc.url, "/ui/enroll/begin", &k, json!({ "principal": "human:mallory" })).await.unwrap_err();
    assert!(e.contains("not valid"), "{e}");
    let mut ada = FakePasskey::new(&svc.url);
    let begin = post(&svc.url, "/ui/enroll/begin", &k, json!({ "principal": "human:ada" })).await.unwrap();
    let reg = post(&svc.url, "/ui/enroll/register", &k, json!({ "principal": "human:ada", "registration": ada.register(&begin) })).await.unwrap();
    // Whoever approves it is told who asked for the link, and nobody can put another name into one.
    assert_eq!(reg["entry"]["by"], json!("agent:a"), "{reg}");
    let as_ada = format!("{}.{}", k.split_once('.').unwrap().0, b64url(b"human:ada"));
    let e = post(&svc.url, "/ui/enroll/begin", &as_ada, json!({ "principal": "human:ada" })).await.unwrap_err();
    assert!(e.contains("not valid"), "{e}");
    // The new key proves possession; an enrolled human then approves adding it.
    let next = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": ada.assert(&reg["request"]) })).await.unwrap();
    assert_eq!(next["done"], json!(false), "{next}");
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&next["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    let trust = Trust::load(writer.as_ref(), None).await.unwrap().unwrap();
    let mut humans = trust.human_principals();
    humans.sort();
    assert_eq!(humans, vec!["human:ada".to_string(), "human:morgan".to_string()]);
    svc.close().await;
}

/// The passkeys people sign in to a Hub with approve too: one touch each, nothing registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passkey_someone_has_already_sets_up_and_enrolls() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let (mut morgan, mut ada) = (FakePasskey::new(&svc.url), FakePasskey::new(&svc.url));
    let k = svc.setup_url.clone().unwrap().split("#k=").nth(1).unwrap().to_string();
    let with = |who: &str, passkey: Value| json!({ "principal": who, "passkey": passkey, "label": "My passkey" });
    for (who, passkey, why) in [
        ("morgan", morgan.known(), "name yourself"),
        ("human:morgan", json!({}), "bad passkey"),
        ("human:morgan", json!({ "credentialId": "AQID", "publicKey": "AQID" }), "bad passkey"),
    ] {
        let e = post(&svc.url, "/ui/setup/use", &k, with(who, passkey)).await.unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    let e = post(&svc.url, "/ui/setup/use", "x", with("human:morgan", morgan.known())).await.unwrap_err();
    assert!(e.contains("not valid"), "{e}");
    let asked = post(&svc.url, "/ui/setup/use", &k, with("human:morgan", morgan.known())).await.unwrap();
    assert_eq!(asked["request"]["publicKey"]["allowCredentials"][0]["id"], json!(morgan.credential_id));
    // Knowing someone's public key is not having their passkey.
    let mut forged = FakePasskey::new(&svc.url);
    forged.credential_id = morgan.credential_id.clone();
    let e = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": forged.assert(&asked["request"]) })).await.unwrap_err();
    assert!(e.contains("does not verify"), "{e}");
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&asked["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");

    // Once Ada has signed, the change waits for Morgan under the id the answer names.
    let writer = store(&svc, &add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let link = writer.enroll_link("human:ada", false).await.unwrap();
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let asked = post(&svc.url, "/ui/enroll/use", &k, with("human:ada", ada.known())).await.unwrap();
    let waits = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": ada.assert(&asked["request"]) })).await.unwrap();
    assert_eq!(waits["done"], json!(false), "{waits}");
    let id = waits["pending"].as_str().unwrap();
    assert!(writer.get(&format!("pendingtrust/{id}")).await.unwrap().is_some());
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&waits["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    let trust = Trust::load(writer.as_ref(), None).await.unwrap().unwrap();
    assert_eq!(trust.human_principals().len(), 2);
    svc.close().await;
}

/// A passkey's id is only what a browser says of it, so a passkey is known by its public key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passkey_gets_into_the_log_once_whatever_id_it_comes_with() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let (mut morgan, mut ada) = (FakePasskey::new(&svc.url), FakePasskey::new(&svc.url));
    setup(&svc, &mut morgan).await;
    let person = store(&svc, &add_token(&dir, "human:morgan", &["write".into()], None).unwrap());
    let k = person.enroll_link("human:ada", false).await.unwrap().split("#k=").nth(1).unwrap().to_string();
    let add = async |new: &mut FakePasskey, morgan: &mut FakePasskey| {
        let asked = post(&svc.url, "/ui/enroll/use", &k, json!({ "principal": "human:ada", "passkey": new.known() })).await?;
        let waits = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": new.assert(&asked["request"]) })).await?;
        post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&waits["request"]) })).await
    };
    assert_eq!(add(&mut ada, &mut morgan).await.unwrap()["done"], json!(true));

    let was = std::mem::replace(&mut ada.credential_id, b64url(b"another"));
    let e = add(&mut ada, &mut morgan).await.unwrap_err();
    assert!(e.contains(&format!("is the passkey webauthn:{was}, which is already enrolled")), "{e}");

    let trust = Trust::load(person.as_ref(), None).await.unwrap().unwrap();
    let revoke = json!({ "op": "revoke", "keyId": format!("webauthn:{was}"), "reason": "lost" });
    let entry = trust.next(revoke.as_object().unwrap().clone(), "human:morgan");
    let sigs = [morgan.sign_entry(&entry)];
    assert!(person.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": sigs }).to_string()).await.unwrap());
    let e = add(&mut ada, &mut morgan).await.unwrap_err();
    assert!(e.contains(&format!("is the passkey webauthn:{was}, which was revoked and cannot come back")), "{e}");
    svc.close().await;
}

/// Approvers read who asked for a change, so nobody asks in someone else's name with an agent's token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agents_token_asks_for_changes_of_the_trust_log_as_an_agent() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent = store(&svc, &add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let person = store(&svc, &add_token(&dir, "human:ada", &["write".into()], None).unwrap());
    let trust = Trust::load(agent.as_ref(), None).await.unwrap().unwrap();
    let wants = |by: Value| {
        let mut entry = env_entry(&trust, "prod");
        entry["by"] = by;
        (format!("pendingtrust/{}", &shadow_core::hash_of(&entry)[4..28]), entry)
    };
    let body = |entry: &Value, sigs: Value| json!({ "entry": entry, "sigs": sigs }).to_string();
    for (by, name) in [(json!("human:ada"), "human:ada"), (Value::Null, "nobody")] {
        let (key, entry) = wants(by);
        let e = agent.put_if_absent(&key, &body(&entry, json!([]))).await.unwrap_err().to_string();
        assert!(e.contains(&format!("token agent:a can't write a trust change by {name}")), "{e}");
        let e = agent.put_many(&[(key, body(&entry, json!([])))]).await.unwrap_err().to_string();
        assert!(e.contains(&format!("can't write a trust change by {name}")), "{e}");
    }
    let (key, entry) = wants(json!("agent:a"));
    assert!(agent.put_if_absent(&key, &body(&entry, json!([]))).await.unwrap());
    // What a person asked for gets its signatures through whoever's token.
    let (key, entry) = wants(json!("human:ada"));
    assert!(person.put_if_absent(&key, &body(&entry, json!([]))).await.unwrap());
    let there = agent.get(&key).await.unwrap().unwrap();
    let more = body(&entry, json!([morgan.sign_entry(&entry)]));
    assert!(agent.put_if_match(&key, &more, Some(&there.etag)).await.unwrap().is_some());
    svc.close().await;
}

/// A passkey manager keeps one passkey per host and user id, so stores on one host name different users.
#[test]
fn a_projects_passkey_never_replaces_another_one_on_the_same_host() {
    let options = |base: &str| shadow_codestore::service::create_options("hub.test", "human:morgan", base, "AQID", &[], None);
    let user = |base: &str| options(base)["publicKey"]["user"].clone();
    let (notes, chat) = (user("https://hub.test/p/morgan/notes"), user("https://hub.test/p/morgan/chat"));
    assert_ne!(notes["id"], chat["id"]);
    assert_eq!(notes["name"], json!("human:morgan for morgan/notes"));
    assert_eq!(user("https://code.test")["name"], json!("human:morgan"));
    for u in [notes, chat] {
        // The id a Hub signs people up with.
        assert_ne!(u["id"], json!(shadow_deploy::util::b64url(b"human:morgan")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_tokens_cant_write_the_root_and_nobody_makes_a_development_root_over_the_network() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let agent_token = add_token(&dir, "agent:bot", &["admin".into()], None).unwrap();
    let agent = store(&svc, &agent_token);
    // A passkey an attacker made is as easy to make as this test's.
    let mut forged = FakePasskey::new(&svc.url);
    let root = forged.root("human:bot", false);
    let e = agent.put_if_absent("trust/000000", &root.to_string()).await.unwrap_err().to_string();
    assert!(e.contains("may not create one") || e.contains("setup link"), "{e}");
    let r = reqwest::Client::new()
        .post(format!("{}/v1/link", svc.url))
        .bearer_auth(&agent_token)
        .body(json!({ "kind": "setup" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);
    let admin = store(&svc, svc.svc.admin_token.as_deref().unwrap());
    let dev = FakePasskey::new(&svc.url).root("human:me", true);
    let e = admin.put_if_absent("trust/000000", &dev.to_string()).await.unwrap_err().to_string();
    assert!(e.contains("takes no key that is only a file"), "{e}");
    // The operator's admin token with a security key: `shadow trust init --key` still works.
    let mut morgan = FakePasskey::new(&svc.url);
    assert!(admin.put_if_absent("trust/000000", &morgan.root("human:morgan", false).to_string()).await.unwrap());
    assert_eq!(Trust::load(admin.as_ref(), None).await.unwrap().unwrap().seq, 0);
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_the_newest_trust_entries_doesnt_drop_a_strict_rule() {
    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let svc = start(dir.clone(), Some(bucket.clone()), true).await;
    let token = svc.svc.admin_token.clone().unwrap();
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let s = store(&svc, &token);
    let trust = Trust::load(s.as_ref(), None).await.unwrap().unwrap();
    let root = trust.root.clone();
    let entry = env_entry(&trust, "prod");
    s.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [morgan.sign_entry(&entry)] }).to_string()).await.unwrap();
    assert!(Trust::load(s.as_ref(), Some(&root)).await.unwrap().unwrap().rule("prod").is_some());
    // Someone with the bucket's key removes the entry that made prod strict, and the Hub restarts.
    assert!(bucket.delete("trust/000001").await.unwrap());
    svc.close().await;
    let svc = start(dir, Some(bucket.clone()), true).await;
    let s = store(&svc, &token);
    let e = Trust::load(s.as_ref(), Some(&root)).await.err().expect("refused").message();
    assert!(e.contains("rolled back"), "{e}");
    // Putting back something else at that place is refused just the same.
    let other: Value = serde_json::from_str(&bucket.get("trust/000000").await.unwrap().unwrap().body).unwrap();
    let mut entry = other["entry"].clone();
    entry["seq"] = json!(1);
    bucket.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [] }).to_string()).await.unwrap();
    let e = Trust::load(s.as_ref(), Some(&root)).await.err().expect("refused").message();
    assert!(e.contains("replaced") || e.contains("rolled back"), "{e}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_and_runtime_tokens_cant_mint_enroll_links() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let ask = |tok: String| {
        let url = format!("{}/v1/link", svc.url);
        async move {
            reqwest::Client::new()
                .post(url)
                .bearer_auth(tok)
                .body(json!({ "kind": "enroll", "principal": "human:morgan" }).to_string())
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(ask(add_token(&dir, "runtime:app", &["runtime".into()], None).unwrap()).await, 403);
    assert_eq!(ask(add_token(&dir, "agent:reader", &["read".into()], None).unwrap()).await, 403);
    assert_eq!(ask(add_token(&dir, "agent:dev", &["write".into()], None).unwrap()).await, 200);
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_strict_environment_cant_be_deleted_even_by_an_admin() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let mut pk = FakePasskey::new(&svc.url);
    setup(&svc, &mut pk).await;
    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = agent.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let _ = envs.cb.init().await;
    let trust = envs.trust().await.unwrap().unwrap();
    let entry = env_entry(&trust, "prod");
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    envs.create("prod", None, None, None, "agent:claude").await.unwrap();
    envs.create("dev", None, None, None, "agent:claude").await.unwrap();
    let admin = store(&svc, svc.svc.admin_token.as_deref().unwrap());
    let e = match admin.env_call("prod", "delete", &json!({ "force": true })).await {
        Ok(v) => panic!("expected a refusal, got {v}"),
        Err(Ok(e)) => e.message,
        Err(Err(e)) => e.to_string(),
    };
    assert!(e.contains("changes to prod need approvals") && e.contains("shadow env set prod --approvals 0"), "{e}");
    assert!(agent.get("refs/env/prod").await.unwrap().is_some());
    // A relaxed one next to it goes.
    let r = admin.env_call("dev", "delete", &json!({})).await.unwrap();
    assert_eq!(r["record"]["env"], json!("dev"));
    assert!(agent.get("refs/env/dev").await.unwrap().is_none());
    svc.close().await;
}

/// Branch rules (merge requests decision 2): a root set up today gives `main` its rule, so an
/// agent's changes reach main only through a request a person approved with a passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn main_takes_an_agents_changes_only_through_a_request_approved_with_a_passkey() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let agent_token = add_token(&dir, "agent:claude", &["write".into()], None).unwrap();
    let ada_token = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let mut cb = Codebase::new(store(&svc, &ada_token));
    cb.init().await.unwrap();
    let base = "fn f(): Int { 1 }\nfn c(): Int { f() + 1 }\n";
    cb.edit("main", &EditRequest { source: Some(base.into()), author: "human:ada".into(), intent: "base".into(), ..Default::default() }).await.unwrap();
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let trust = Trust::load(store(&svc, &ada_token).as_ref(), None).await.unwrap().unwrap();
    assert!(trust.branch_rule("main").is_some(), "a new root gives main its rule");

    // The agent works on its own branch; main refuses its token, whatever the change says.
    let mut agent = Codebase::new(store(&svc, &agent_token));
    agent.fork("main", "ten").await.unwrap();
    agent
        .edit("ten", &EditRequest { source: Some("fn f(): Int { 10 }".into()), author: "agent:claude".into(), intent: "Ten".into(), ..Default::default() })
        .await
        .unwrap();
    let e = agent
        .edit("main", &EditRequest { source: Some("fn f(): Int { 2 }".into()), author: "agent:claude".into(), intent: "sneak".into(), ..Default::default() })
        .await
        .unwrap_err();
    assert!(e.message().contains("approved request"), "{}", e.message());
    // Nor by calling its change a person's: its token writes only an agent's changes.
    let e = agent
        .edit("main", &EditRequest { source: Some("fn f(): Int { 2 }".into()), author: "human:ada".into(), intent: "sneak".into(), ..Default::default() })
        .await
        .unwrap_err();
    assert!(e.message().contains("can't write a change by human:ada"), "{}", e.message());
    // A person's token can't bring the agent's change in either, but its own edits land.
    let e = cb.merge("ten", "main", "human:ada").await.unwrap_err();
    assert!(e.message().contains("needs an approved request"), "{}", e.message());
    cb.edit("main", &EditRequest { source: Some("fn g(): Int { 3 }".into()), author: "human:ada".into(), intent: "g".into(), ..Default::default() })
        .await
        .unwrap();

    let call = |token: &str, method: &str, p: &str, body: Option<Value>| {
        let (url, token, method, p) = (svc.url.clone(), token.to_string(), method.to_string(), p.to_string());
        async move { common::api(&url, &token, &method, &p, body).await }
    };
    let (s, r) = call(&agent_token, "POST", "/v1/requests", Some(json!({ "source": "ten", "title": "Make f ten" }))).await;
    assert_eq!(s, 200, "{r}");
    let (_, v) = call(&ada_token, "GET", "/v1/requests/1", None).await;
    assert_eq!((v["approval"]["needed"].as_i64(), v["approval"]["covered"].as_bool(), v["mergeable"].as_bool()), (Some(1), Some(false), Some(false)), "{v}");
    let (s, m) = call(&ada_token, "POST", "/v1/requests/1/merge", None).await;
    assert_eq!((s, m["error"]["code"].as_str()), (400, Some("pending")), "{m}");
    let (_, list) = call(&ada_token, "GET", "/v1/requests?approvals=1", None).await;
    assert_eq!(list["requests"][0]["approval"]["covered"], json!(false), "{list}");
    // A raw approval nobody signed is refused.
    let junk = json!({ "principal": "human:morgan", "payload": { "kind": "merge", "request": 1 }, "sig": {} });
    assert!(store(&svc, &agent_token).put_if_absent("mergeapprovals/1/x-y", &junk.to_string()).await.is_err());

    // Morgan opens the approval link and approves with a passkey.
    let (s, l) = call(&agent_token, "POST", "/v1/link", Some(json!({ "kind": "merge", "n": 1 }))).await;
    assert_eq!(s, 200, "{l}");
    let url = l["url"].as_str().unwrap();
    assert!(url.contains("/approve-merge/1#k="), "{url}");
    let k = url.split("#k=").nth(1).unwrap();
    assert!(post(&svc.url, "/ui/review-merge/1", "wrong-key-wrong-key-wrong-key-00", json!({})).await.is_err());
    let review = post(&svc.url, "/ui/review-merge/1", k, json!({})).await.unwrap();
    let screen = review["screen"].as_str().unwrap();
    assert!(screen.contains("agent:claude brings 1 change from ten into main") && screen.contains("~ f"), "{screen}");
    let done = post(&svc.url, "/ui/approve-merge/1", k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
    assert!(done["message"].as_str().unwrap().contains("Approved by human:morgan"), "{done}");

    let (_, v) = call(&ada_token, "GET", "/v1/requests/1", None).await;
    assert_eq!((v["approval"]["covered"].as_bool(), v["mergeable"].as_bool()), (Some(true), Some(true)), "{v}");
    let (s, m) = call(&ada_token, "POST", "/v1/requests/1/merge", None).await;
    assert_eq!(s, 200, "{m}");
    assert_eq!(m["request"]["merged"]["approvedBy"], json!(["human:morgan"]));
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let ten = cb.get_ns(&cb.ns_hash_of("ten").await.unwrap()).await.unwrap();
    assert_eq!(main.get("f"), ten.get("f"));
    assert!(main.contains_key("g"), "Ada's own edit stays");
    svc.close().await;
}

/// A person approves the code that they read. When `main` changes the same definition while the
/// page is open, the merge would write something else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_that_would_write_something_else_by_now_is_read_again() {
    let dir = tmp();
    let svc = start(dir.clone(), None, false).await;
    let agent_token = add_token(&dir, "agent:claude", &["write".into()], None).unwrap();
    let ada_token = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let (mut agent, mut ada) = (Codebase::new(store(&svc, &agent_token)), Codebase::new(store(&svc, &ada_token)));
    ada.init().await.unwrap();
    let words = |few: &str, many: &str| format!("fn many(n: Int): Text {{ if n < 10 {{ \"{few}\" }} else {{ \"{many}\" }} }}");
    let says = |source: String, author: &str| EditRequest { source: Some(source), author: author.into(), intent: "Words".into(), ..Default::default() };
    ada.edit("main", &says(words("some", "lots"), "human:ada")).await.unwrap();
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    agent.fork("main", "few").await.unwrap();
    agent.edit("few", &says(words("a few", "lots"), "agent:claude")).await.unwrap();
    let call = async |method: &str, p: &str, body: Option<Value>| {
        let (s, v) = common::api(&svc.url, &agent_token, method, p, body).await;
        assert_eq!(s, 200, "{v}");
        v
    };
    call("POST", "/v1/requests", Some(json!({ "source": "few", "title": "Say a few" }))).await;
    let link = call("POST", "/v1/link", Some(json!({ "kind": "merge", "n": 1 }))).await;
    let k = link["url"].as_str().unwrap().split("#k=").nth(1).unwrap().to_string();

    let open = post(&svc.url, "/ui/review-merge/1", &k, json!({})).await.unwrap();
    ada.edit("main", &says(words("some", "plenty"), "human:ada")).await.unwrap();
    let e = post(&svc.url, "/ui/approve-merge/1", &k, json!({ "assertion": morgan.assert(&open["request"]) })).await.unwrap_err();
    assert_eq!(e, "the request changed while the page was open; reload it");
    let open = post(&svc.url, "/ui/review-merge/1", &k, json!({})).await.unwrap();
    let screen = open["screen"].as_str().unwrap();
    assert!(screen.contains("~ many  (main changed it too, and both changes are kept)") && screen.contains("plenty"), "{screen}");
    post(&svc.url, "/ui/approve-merge/1", &k, json!({ "assertion": morgan.assert(&open["request"]) })).await.unwrap();

    // Approved as it is now, and not once main says something else there again.
    assert_eq!(call("GET", "/v1/requests/1", None).await["mergeable"], true);
    ada.edit("main", &says(words("some", "many"), "human:ada")).await.unwrap();
    let v = call("GET", "/v1/requests/1", None).await;
    assert_eq!((&v["mergeable"], &v["approval"]["covered"], &v["approval"]["unseen"]), (&json!(false), &json!(false), &json!(["many"])), "{v}");
    let list = call("GET", "/v1/requests?approvals=1", None).await;
    assert_eq!(list["requests"][0]["approval"], v["approval"]);
    let open = post(&svc.url, "/ui/review-merge/1", &k, json!({})).await.unwrap();
    post(&svc.url, "/ui/approve-merge/1", &k, json!({ "assertion": morgan.assert(&open["request"]) })).await.unwrap();
    let merged = call("POST", "/v1/requests/1/merge", None).await;
    assert_eq!(merged["request"]["merged"]["approvedBy"], json!(["human:morgan"]));
    let main = ada.get_ns(&ada.ns_hash_of("main").await.unwrap()).await.unwrap();
    let many = ada.view(&main, "many").await.unwrap();
    assert!(many.contains("\"a few\"") && many.contains("\"many\""), "{many}");
    svc.close().await;
}
