//! Secrets and settings on a strict environment behind a Hub (design doc "Shadowlang: secrets
//! and config", S1 and S2): a change to them waits for a human like a code change, the
//! approval binds exactly the sealed values the human saw, a record that carries an approval
//! for something else is refused, and a runtime node opens the secrets and sends one only to
//! its own origin.

use crate::common;
use shadow_core::log::Log;

use common::{FakePasskey, api, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::{EnvRecord, NS_RECORD, record_hash};
use shadow_deploy::secrets::{self, SecretRef};
use shadow_deploy::trust::signed_bytes;
use shadow_deploy::{EnvRule, Keyring, Sign, Trust};
use shadow_server::{ServeOptions, serve};
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn post(base: &str, p: &str, k: &str, body: Value) -> Result<Value, String> {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    let ok = r.status().is_success();
    let j: Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    if ok { Ok(j) } else { Err(j["error"]["message"].as_str().unwrap_or("").to_string()) }
}

pub(crate) async fn start(dir: PathBuf) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

pub(crate) fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

pub(crate) async fn setup(svc: &Served, pk: &mut FakePasskey) {
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await.unwrap();
    let reg = post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": pk.register(&begin), "label": "My passkey" }))
        .await
        .unwrap();
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": pk.assert(&reg["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
}

pub(crate) fn env_entry(trust: &Trust, env: &str) -> Value {
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!(env));
    op.insert("rule".into(), serde_json::to_value(EnvRule::default()).unwrap());
    trust.next(op, "human:morgan")
}

/// Drops main's branch rule, for tests about other things whose agent edits main directly.
pub(crate) fn branch_off(trust: &Trust) -> Value {
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!("main"));
    op.insert("rule".into(), Value::Null);
    trust.next(op, "human:morgan")
}

/// The error of a change that waits for humans: its request id and what it said.
pub(crate) fn pending<T>(r: shadow_deploy::Result<T>) -> (String, String) {
    let Err(e) = r else { panic!("the change should wait for a human") };
    assert_eq!(e.code, "pending", "{}", e.message());
    (e.detail["request"].as_str().unwrap().to_string(), e.message())
}

/// morgan reviews request `id` on the store's page and approves it with the passkey. Answers the review screen.
pub(crate) async fn approve(svc: &Served, agent: &HttpStore, pk: &mut FakePasskey, id: &str) -> String {
    let link = agent.approval_link("prod", id).await.unwrap();
    let lk = link.split("#k=").nth(1).unwrap().to_string();
    let review = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await.unwrap();
    assert_eq!(review["matches"], json!(true), "{review}");
    let ok = post(&svc.url, &format!("/ui/approve/prod/{id}"), &lk, json!({ "assertion": pk.assert(&review["request"]) })).await.unwrap();
    assert!(ok["message"].as_str().unwrap().contains("Approved by human:morgan"), "{ok}");
    review["screen"].as_str().unwrap().to_string()
}

fn secrets_set(refs: &indexmap::IndexMap<String, SecretRef>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("secrets".into(), serde_json::to_value(refs).unwrap());
    m
}

/// The same sealed object with its ciphertext's first character changed.
fn evil_like(body: &str) -> String {
    let mut v: Value = serde_json::from_str(body).unwrap();
    let ct = v["ct"].as_str().unwrap().to_string();
    let first = if ct.starts_with('A') { "B" } else { "A" };
    v["ct"] = json!(format!("{first}{}", &ct[1..]));
    v.to_string()
}

/// A server that answers every GET with the Authorization header it received.
async fn upstream() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&got).to_string();
                let auth =
                    head.lines().find_map(|l| l.strip_prefix("authorization: ").or_else(|| l.strip_prefix("Authorization: "))).unwrap_or("none").to_string();
                let body = format!("auth={auth}");
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_a_strict_environment_secrets_wait_for_a_human_who_approves_exactly_what_was_sealed() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut pk = FakePasskey::new(&svc.url);
    setup(&svc, &mut pk).await;
    let up = upstream().await;

    // An agent with a write token and no human keys.
    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = agent.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let _ = envs.cb.init().await;
    let trust = envs.trust().await.unwrap().unwrap();
    let entry = env_entry(&trust, "prod");
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    let entry = branch_off(&envs.trust().await.unwrap().unwrap());
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    envs.cb.init().await.unwrap();
    let app = format!(
        "origin api = \"http://127.0.0.1:{up}\"\nfn app.call(_req: Request): Text / {{Http<api>, Secrets}} {{ match Http.read(api, Request.get(\"/me\") |> Request.withAuth(Auth.bearer(Secrets.get(\"apiKey\")))) {{ Ok(r) => Response.body(r), Err(_) => \"failed\" }} }}\n"
    );
    envs.cb.edit("main", &EditRequest { source: Some(app), author: "agent:claude".into(), intent: "call the api".into(), ..Default::default() }).await.unwrap();
    let routes = [("GET /call".to_string(), "app.call".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), Some(vec![format!("Http<http://127.0.0.1:{up}>"), "Secrets".into()]), None, "agent:claude").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let (id, _) = pending(envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await);
    approve(&svc, &agent, &mut pk, &id).await;
    let promoted = envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.unwrap();

    // Giving prod a key to seal secrets to is a change a human approves.
    let (private, public) = secrets::generate();
    let mut set = Map::new();
    set.insert("secretsKey".into(), json!(format!("{}{public}", secrets::KEY_PREFIX)));
    let (id, said) = pending(envs.set_config("prod", set.clone(), "agent:claude", None).await);
    assert!(said.contains("secrets get a key to be sealed to"), "{said}");
    let screen = approve(&svc, &agent, &mut pk, &id).await;
    assert!(screen.contains("secrets get a key to be sealed to"), "{screen}");
    // Asking again doesn't write it: finishing the approved request does.
    let rec = envs.finish("prod", &id, "agent:claude", None).await.unwrap();
    assert_eq!(secrets::env_public_key(&rec).as_deref(), Some(public.as_str()));
    // The record still names the evidence of the promote: servers read the version's outputs there.
    assert_eq!(rec.evidence, promoted.record.evidence);

    // The agent seals a value: the Hub stores ciphertext, create-only and named by its digest.
    let (body, digest) = secrets::seal(&public, "prod", "apiKey", b"sk_live_RIGHT").unwrap();
    let e = agent.put_if_absent(&secrets::object_key("prod", &shadow_core::hash::digest_bytes(b"other")), &body).await.unwrap_err().to_string();
    assert!(e.contains("does not match its digest"), "{e}");
    assert!(agent.put_if_absent(&secrets::object_key("prod", &digest), &body).await.unwrap());
    let stored = agent.get(&secrets::object_key("prod", &digest)).await.unwrap().unwrap();
    let e = agent.put_if_match(&secrets::object_key("prod", &digest), &evil_like(&body), Some(&stored.etag)).await.unwrap_err().to_string();
    assert!(e.contains("immutable"), "{e}");
    // Who seals it is the agent, whoever it says. A setting has a name that can't be read as more.
    let mut refs = indexmap::IndexMap::new();
    refs.insert("apiKey".to_string(), SecretRef { hash: digest.clone(), allowed: vec![format!("http://127.0.0.1:{up}")], by: "human:morgan".into(), at: 1 });
    let (right, said) = pending(envs.set_config("prod", secrets_set(&refs), "agent:claude", None).await);
    assert!(said.contains("secrets change: +apiKey"), "{said}");
    let screen = approve(&svc, &agent, &mut pk, &right).await;
    let line = format!("  ! new secret apiKey: sealed value {} by agent:claude, may go to http://127.0.0.1:{up}\n", shadow_core::short_hash(&digest));
    assert!(screen.contains(&line) && !screen.contains("sk_live"), "{screen}");
    let odd = json!({ "settings": { "limit = 5\n  + setting open": 1 } }).as_object().unwrap().clone();
    let e = envs.set_config("prod", odd, "agent:claude", None).await.unwrap_err();
    assert!(e.message().contains("letters, digits, _ . and - only"), "{}", e.message());

    // The agent swaps in its own ciphertext: another request, and morgan's approval doesn't cover it.
    let (evil_body, evil) = secrets::seal(&public, "prod", "apiKey", b"sk_live_MALLORY").unwrap();
    agent.put_if_absent(&secrets::object_key("prod", &evil), &evil_body).await.unwrap();
    let mut swapped = refs.clone();
    swapped["apiKey"].hash = evil.clone();
    let (other, _) = pending(envs.set_config("prod", secrets_set(&swapped), "agent:claude", None).await);
    assert_ne!(other, right, "a different secret is a different request");

    // A record that carries morgan's approval of the right one is refused too, whoever writes it.
    let own = common::own_side(&dir);
    let approvals: Vec<shadow_deploy::records::Approval> = {
        let keys = agent.list(&format!("approvals/prod/{right}/")).await.unwrap();
        let mut out = vec![];
        for k in keys {
            out.push(serde_json::from_str(&agent.get(&k).await.unwrap().unwrap().body).unwrap());
        }
        out
    };
    assert_eq!(approvals.len(), 1);
    let o = agent.get("refs/env/prod").await.unwrap().unwrap();
    let cur: EnvRecord = serde_json::from_str(&o.body).unwrap();
    let signer = envs.keys.ensure("agent:claude").await.unwrap();
    let forge = |extra: Map<String, Value>, approvals: Vec<shadow_deploy::records::Approval>| {
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.prev = Some(record_hash(&cur));
        next.config.extra = extra;
        next.approvals = Some(approvals);
        next.signer = "agent:claude".into();
        next.hub = None;
        next.key_id = Some(signer.key_id.clone());
        next.sig = Value::Null;
        next.sig = signer.sign(&signed_bytes(&next.unsigned()), NS_RECORD).unwrap().to_value();
        serde_json::to_string(&next).unwrap()
    };
    let mut evil_extra = cur.config.extra.clone();
    evil_extra.insert("secrets".into(), serde_json::to_value(&swapped).unwrap());
    let e = own.put_if_match("refs/env/prod", &forge(evil_extra.clone(), approvals.clone()), Some(&o.etag)).await.unwrap_err().to_string();
    assert!(e.contains("needs 1 human approval") && e.contains("secrets change"), "{e}");
    assert!(e.contains("for a different change"), "{e}");
    // With no approval at all, a change to secrets alone is refused the same way.
    let e = own.put_if_match("refs/env/prod", &forge(evil_extra, vec![]), Some(&o.etag)).await.unwrap_err().to_string();
    assert!(e.contains("needs 1 human approval") && e.contains("secrets change"), "{e}");
    // So is a setting.
    let mut with_setting = cur.config.extra.clone();
    with_setting.insert("settings".into(), json!({ "signups": "open" }));
    let e = own.put_if_match("refs/env/prod", &forge(with_setting, vec![]), Some(&o.etag)).await.unwrap_err().to_string();
    assert!(e.contains("needs 1 human approval") && e.contains("settings change: +signups"), "{e}");
    // And the approved one goes in only as approved.
    let rec = envs.finish("prod", &right, "agent:claude", None).await.unwrap();
    assert_eq!(secrets::refs_of(&rec)["apiKey"].hash, digest);
    // The environment's page says where it may go and who set it.
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/envs?env=prod", None).await;
    let set = json!([{ "name": "apiKey", "for": [format!("http://127.0.0.1:{up}")], "by": "agent:claude", "at": "1970-01-01T00:00:00.001Z" }]);
    assert_eq!((&v["envs"][0]["secrets"], &v["envs"][0]["secretsKey"]), (&set, &json!(secrets::key_fingerprint(&public))), "{v}");
    // The swapped request can't be finished: prod moved on, and nobody approved it.
    let e = envs.finish("prod", &other, "agent:claude", None).await.unwrap_err();
    assert!(e.message().contains("changed since request"), "{}", e.message());

    // A runtime node with prod's key opens the secret and sends it only to its origin.
    let rt = store(&svc, &add_token(&dir, "runtime:node1", &["runtime".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = rt.clone();
    let rt_envs =
        Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions { trust_root: Some(trust.root.clone()), ..Default::default() });
    let srv = serve(
        Codebase::new(rt.clone()),
        rt_envs,
        "prod",
        ServeOptions { host: "127.0.0.1".into(), port: 0, env_key: Some(private.clone()), ..Default::default() },
        Log::none(),
    )
    .await
    .unwrap();
    assert_eq!(reqwest::get(format!("http://{}/call", srv.addr)).await.unwrap().text().await.unwrap(), "auth=Bearer sk_live_RIGHT");
    srv.stop().await;

    // A rollback carries the approvals of the version it restores only if they bound the
    // secrets served now.
    let v2 = format!(
        "origin api = \"http://127.0.0.1:{up}\"\nfn app.call(_req: Request): Text / {{Http<api>, Secrets}} {{ match Http.read(api, Request.get(\"/v2/me\") |> Request.withAuth(Auth.bearer(Secrets.get(\"apiKey\")))) {{ Ok(r) => Response.body(r), Err(_) => \"failed\" }} }}\n"
    );
    envs.cb.edit("main", &EditRequest { source: Some(v2), author: "agent:claude".into(), intent: "v2".into(), ..Default::default() }).await.unwrap();
    let ns2 = envs.cb.ns_hash_of("main").await.unwrap();
    let (id, _) = pending(envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await);
    approve(&svc, &agent, &mut pk, &id).await;
    envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    // The key is rotated while v2 is served: v1 was never approved with the new value.
    let (rotated_body, rotated) = secrets::seal(&public, "prod", "apiKey", b"sk_live_ROTATED").unwrap();
    agent.put_if_absent(&secrets::object_key("prod", &rotated), &rotated_body).await.unwrap();
    let mut rotated_refs = refs.clone();
    rotated_refs["apiKey"].hash = rotated;
    let (id, said) = pending(envs.set_config("prod", secrets_set(&rotated_refs), "agent:claude", None).await);
    assert!(said.contains("~apiKey (new value)"), "{said}");
    approve(&svc, &agent, &mut pk, &id).await;
    envs.finish("prod", &id, "agent:claude", None).await.unwrap();
    let (_, said) = pending(envs.rollback("prod", None, "agent:claude", None).await);
    assert!(said.contains("secrets and settings served now"), "{said}");
    svc.close().await;
}
