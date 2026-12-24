//! Pending trust changes approved with a passkey: `shadow trust hub --next` (and env, branch,
//! revoke, ...) run by an agent or a person without a security key saves the entry as
//! pendingtrust/<id>; whoever proposed it asks for `/v1/link {kind: "trust", id}`, and an
//! enrolled approver opens /approve-trust/<id>, reads the change in words and signs it with their
//! passkey (/ui/review-trust, /ui/approve-trust). The trust log's own rules decide when it lands.

use crate::common;
use shadow_core::log::Log;

use common::{FakePasskey, tmp};
use ed25519_dalek::SigningKey;
use serde_json::{Map, Value, json};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::hash_of;
use shadow_deploy::Trust;
use shadow_deploy::propose::load_pending_trust;
use shadow_deploy::trust::trust_seq_key;
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
use std::path::PathBuf;
use std::sync::Arc;

async fn post(base: &str, p: &str, k: &str, body: Value) -> Result<Value, String> {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    let ok = r.status().is_success();
    let j: Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    if ok { Ok(j) } else { Err(j["error"]["message"].as_str().unwrap_or("").to_string()) }
}

async fn start(dir: PathBuf) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

async fn setup(svc: &Served, pk: &mut FakePasskey) {
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await.unwrap();
    let reg = post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": pk.register(&begin), "label": "My passkey" }))
        .await
        .unwrap();
    let done = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": pk.assert(&reg["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
}

/// What `shadow trust <op>` saves when nobody who can sign is at hand: the entry, unsigned, under
/// pendingtrust/<24 hex digits of its hash>, written through the store API like the CLI does.
async fn propose(s: &dyn ObjectStore, op: Map<String, Value>, by: &str) -> (String, Value) {
    let t = Trust::load(s, None).await.unwrap().unwrap();
    let entry = t.next(op, by);
    let id = hash_of(&entry)[4..28].to_string();
    assert!(s.put_if_absent(&format!("pendingtrust/{id}"), &json!({ "entry": entry, "sigs": [] }).to_string()).await.unwrap());
    (id, entry)
}

async fn link(svc: &Served, token: &str, id: &str) -> (u16, Value) {
    common::api(&svc.url, token, "POST", "/v1/link", Some(json!({ "kind": "trust", "id": id }))).await
}

fn key_of(url: &str) -> String {
    url.split("#k=").nth(1).unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_proposes_the_hub_key_move_and_a_person_approves_it_with_a_passkey() {
    let dir = tmp();
    // A project made before hybrid keys: an Ed25519-only Hub key, with its hybrid successor ready.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hub-key.pem"), shadow_deploy::keys::write_pem_key(&SigningKey::from_bytes(&[5; 32])).unwrap()).unwrap();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent_token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let agent = store(&svc, &agent_token);
    let info = agent.describe().await.unwrap();
    let (old, next) = (info.hub_key.clone().unwrap(), info.next_hub_key.clone().expect("a next hub key"));
    assert!(old.starts_with("ed25519:") && next.starts_with("ed25519+mldsa65:"), "{old} {next}");

    // `shadow trust hub --next` by the agent: it can't sign for a person, so the change waits.
    let mut op = Map::new();
    op.insert("op".into(), json!("hub"));
    op.insert("key".into(), json!(next));
    let (id, _) = propose(agent.as_ref(), op, "agent:laptop").await;

    // The agent asks for the approval link; only for a change that is waiting.
    let (s, l) = link(&svc, &agent_token, &id).await;
    assert_eq!(s, 200, "{l}");
    let url = l["url"].as_str().unwrap();
    assert!(url.contains(&format!("/approve-trust/{id}#k=")), "{url}");
    let k = key_of(url);
    let (s, _) = link(&svc, &agent_token, "0123456789abcdef01234567").await;
    assert_eq!(s, 404);
    let (s, _) = link(&svc, &agent_token, "../trust/000000").await;
    assert_eq!(s, 400);
    // The page itself is the store's approval page.
    let page = reqwest::get(format!("{}/approve-trust/{id}", svc.url)).await.unwrap().text().await.unwrap();
    assert!(page.contains("approve-trust"), "the page knows the approve-trust link");

    // A link for another pending change, or a made-up key, opens nothing.
    assert!(post(&svc.url, &format!("/ui/review-trust/{id}"), "wrong-key-wrong-key-wrong-key-00", json!({})).await.unwrap_err().contains("not valid"));
    assert!(post(&svc.url, "/ui/review-trust/0123456789abcdef01234567", &k, json!({})).await.unwrap_err().contains("not valid"));

    // The page shows the change in words, and the exact entry.
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    assert_eq!(review["summary"], json!("Move the Hub key to a new ed25519+mldsa65 key"), "{review}");
    let screen = review["screen"].as_str().unwrap();
    assert!(screen.contains("proposed by agent:laptop") && screen.contains("Nobody has approved it yet") && screen.contains(&next), "{screen}");
    assert_eq!((review["canPasskey"].as_bool(), review["needs"].as_i64()), (Some(true), Some(1)), "{review}");

    // Its challenge is for this page only: the enroll flow's signing endpoint won't take it.
    let e = post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap_err();
    assert!(e.contains("unknown or expired challenge"), "{e}");

    // A passkey nobody enrolled can't approve.
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let mut mallory = FakePasskey::new(&svc.url);
    let e = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": mallory.assert(&review["request"]) })).await.unwrap_err();
    assert!(e.contains("not enrolled"), "{e}");

    // Morgan approves: the entry lands and the Hub signs with the hybrid key from now on.
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    assert!(done["message"].as_str().unwrap().starts_with("Approved by morgan: records count when the Hub signs them with"), "{done}");
    let trust = Trust::load(agent.as_ref(), None).await.unwrap().unwrap();
    assert_eq!(trust.hub_key.as_deref(), Some(next.as_str()));
    assert_eq!(trust.log.last().unwrap().entry["by"], json!("agent:laptop"));
    let info = agent.describe().await.unwrap();
    assert_eq!((info.hub_key.as_deref(), info.next_hub_key), (Some(next.as_str()), None));

    // Once it landed, the link says so.
    let e = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap_err();
    assert!(e.contains("already in the trust log"), "{e}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_change_doesnt_land_until_a_person_reopens_it() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent_token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let agent = store(&svc, &agent_token);
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!("live"));
    op.insert("rule".into(), json!({ "approve": "always", "min": 1 }));
    let (id, entry) = propose(agent.as_ref(), op, "agent:laptop").await;
    let say = async |token: &str, op: &str, text: &str| {
        common::api(&svc.url, token, "POST", &format!("/v1/deploy/trust/{id}/{op}"), Some(json!({ "text": text }))).await.0
    };
    let pending = async || common::api(&svc.url, &ada, "GET", "/v1/deploy/trust", None).await.1["trust"]["pending"][0].clone();
    let k = key_of(link(&svc, &agent_token, &id).await.1["url"].as_str().unwrap());
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();

    assert_eq!(say(&agent_token, "comment", "So that people look first").await, 200);
    assert_eq!(say(&ada, "reject", "Not yet").await, 200);
    let p = pending().await;
    assert_eq!(
        (&p["comments"][0]["text"], &p["rejected"]["author"], &p["rejected"]["text"]),
        (&json!("So that people look first"), &json!("human:ada"), &json!("Not yet")),
        "{p}"
    );
    // Nobody approves it on its page, and a signed entry written straight into the log is refused.
    for (what, body) in [("review", json!({})), ("approve", json!({ "assertion": morgan.assert(&review["request"]) }))] {
        let e = post(&svc.url, &format!("/ui/{what}-trust/{id}"), &k, body).await.unwrap_err();
        assert!(e.contains("human:ada rejected trust change") && e.contains("Not yet"), "{e}");
    }
    let signed = json!({ "entry": entry, "sigs": [morgan.sign_entry(&entry)] }).to_string();
    let e = agent.put_if_absent("trust/000001", &signed).await.unwrap_err();
    assert!(e.to_string().contains("human:ada rejected"), "{e}");

    assert_eq!(say(&agent_token, "reopen", "").await, 403);
    assert_eq!(say(&ada, "reopen", "").await, 200);
    assert_eq!(pending().await["rejected"], Value::Null);
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    assert_eq!(say(&ada, "reject", "Too late").await, 400);
    svc.close().await;
}

/// A command that waits lands a change as soon as the signature is there, which can be before the
/// page where someone gave it does. The page says that it is approved, whoever was first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_page_says_approved_when_a_waiting_command_lands_the_change() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let agent = store(&svc, &token);
    for seq in 1..=3 {
        let op = json!({ "op": "branch", "branch": format!("b{seq}"), "rule": { "when": "always", "min": 1 } });
        let (id, _) = propose(agent.as_ref(), op.as_object().unwrap().clone(), "agent:laptop").await;
        let k = key_of(link(&svc, &token, &id).await.1["url"].as_str().unwrap());
        let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
        let (waiting, change) = (agent.clone(), id.clone());
        let command = tokio::spawn(async move {
            loop {
                let (se, _) = load_pending_trust(waiting.as_ref(), &change).await.unwrap().unwrap();
                if !se.sigs.is_empty() {
                    return waiting.put_if_absent(&trust_seq_key(seq), &json!(se).to_string()).await;
                }
            }
        });
        let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
        _ = command.await.unwrap();
        assert_eq!((&done["done"], &done["seq"]), (&json!(true), &json!(seq)), "{done}");
        assert!(done["message"].as_str().unwrap().starts_with("Approved by morgan: branch "), "{done}");
    }
    assert_eq!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().branches.len(), 4);
    svc.close().await;
}

/// When one change lands, the others that wait go on after it, or are over and say why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn others_go_on_after_one_lands() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent_token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let agent = store(&svc, &agent_token);
    let person = store(&svc, &ada);
    let propose = async |op: Value, by: &str| propose(if by == "human:ada" { &person } else { &agent }.as_ref(), op.as_object().unwrap().clone(), by).await.0;
    let live = |min: u64| json!({ "op": "env", "env": "live", "rule": { "approve": "always", "min": min } });
    let first = propose(live(1), "agent:laptop").await;
    let same = propose(live(1), "human:ada").await;
    let other = propose(live(2), "agent:laptop").await;
    let key = propose(json!({ "op": "enroll", "key": { "keyId": "webauthn:x", "principal": "human:ada" } }), "human:ada").await;
    let branch = propose(json!({ "op": "branch", "branch": "main", "rule": null }), "agent:laptop").await;
    let get = async |p: &str| common::api(&svc.url, &ada, "GET", &format!("/v1/deploy/trust{p}"), None).await.1;
    let (st, v) = common::api(&svc.url, &ada, "POST", &format!("/v1/deploy/trust/{branch}/comment"), Some(json!({ "text": "Is this safe?" }))).await;
    assert_eq!(st, 200, "{v}");

    let mut approve = async |id: &str| {
        let k = key_of(link(&svc, &agent_token, id).await.1["url"].as_str().unwrap());
        let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await?;
        post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await
    };
    assert_eq!(approve(&first).await.unwrap()["done"], json!(true));

    let done = get(&format!("/{first}")).await;
    assert_eq!(
        (&done["outcome"], &done["signedBy"], &done["summary"]),
        (&json!("done"), &json!(["human:morgan"]), &json!("Require approvals for live")),
        "{done}"
    );
    assert_eq!((&done["done"]["author"], &done["renewed"], &done["overtaken"]), (&json!("human:morgan"), &Value::Null, &Value::Null), "{done}");
    for (id, why) in [
        (&same, "Something else did the same first."),
        (&other, "Something else changed the rules of live first."),
        (&key, "A new key signs for its place in the trust log, so it has to be asked for again."),
    ] {
        let v = get(&format!("/{id}")).await;
        assert_eq!((&v["outcome"], &v["overtaken"]["author"], &v["overtaken"]["text"]), (&json!("closed"), &json!("human:morgan"), &json!(why)), "{v}");
        assert!(approve(id).await.unwrap_err().ends_with(why));
    }

    // It waits with what was said about it, and lands like any other.
    let v = get(&format!("/{branch}/comments")).await;
    let next = v["renewed"].as_str().unwrap_or_else(|| panic!("{v}"));
    let pending = get("").await["trust"]["pending"].clone();
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    let p = &pending[0];
    assert_eq!(
        (&p["id"], &p["seq"], &p["by"], &p["summary"]),
        (&json!(next), &json!(2), &json!("agent:laptop"), &json!("Stop requiring approvals for the branch main")),
        "{p}"
    );
    assert_eq!((&p["comments"][0]["author"], &p["comments"][0]["text"]), (&json!("human:ada"), &json!("Is this safe?")), "{p}");
    let r = &p["renews"];
    assert_eq!((&r["id"], &r["by"], &r["env"], &r["approvedBy"]), (&json!(branch), &json!("human:morgan"), &Value::Null, &json!([])), "{p}");
    // Its first link is good for it, but not to a page that still shows it as it was.
    let k = key_of(link(&svc, &agent_token, &branch).await.1["url"].as_str().unwrap());
    let e = post(&svc.url, &format!("/ui/review-trust/{branch}"), &k, json!({ "signs": branch })).await.unwrap_err();
    assert_eq!(e, format!("Something else landed since trust change {branch} was made. It goes on as {next}"));
    assert_eq!(approve(&branch).await.unwrap()["done"], json!(true));
    assert!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().branches.is_empty());

    // What is over is listed, the last one asked for first, without what goes on as another.
    let v = get("/closed").await;
    let closed: Vec<_> = v["changes"].as_array().unwrap().iter().map(|c| (c["id"].as_str().unwrap(), c["outcome"].as_str().unwrap())).collect();
    assert_eq!(closed, [(next, "done"), (&key, "closed"), (&other, "closed"), (&same, "closed"), (&first, "done")], "{v}");
    assert_eq!(common::api(&svc.url, &ada, "GET", "/v1/deploy/trust/0123456789abcdef01234567", None).await.0, 404);
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn env_branch_and_revoke_changes_wait_for_enough_people_and_stale_ones_dont_land() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut morgan = FakePasskey::new(&svc.url);
    setup(&svc, &mut morgan).await;
    let agent_token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let morgan_token = add_token(&dir, "human:morgan", &["write".into()], None).unwrap();
    let agent = store(&svc, &agent_token);

    // A strict environment, proposed by the agent, approved by Morgan.
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!("live"));
    op.insert("rule".into(), json!({ "approve": "always", "min": 1, "notInitiator": true, "rollback": "anyone" }));
    let (id, _) = propose(agent.as_ref(), op, "agent:laptop").await;
    let k = key_of(link(&svc, &agent_token, &id).await.1["url"].as_str().unwrap());
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    assert_eq!(review["summary"], json!("Require approvals for live"));
    assert!(review["lines"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().contains("can't be its only approver")), "{review}");

    // Two changes are proposed for the same place in the log; the second is stale once one lands.
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!("main"));
    op.insert("rule".into(), Value::Null);
    let (stale, _) = propose(agent.as_ref(), op, "agent:laptop").await;
    let stale_k = key_of(link(&svc, &agent_token, &stale).await.1["url"].as_str().unwrap());
    let stale_review = post(&svc.url, &format!("/ui/review-trust/{stale}"), &stale_k, json!({})).await.unwrap();
    assert_eq!(stale_review["summary"], json!("Stop requiring approvals for the branch main"));

    let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    let trust = Trust::load(agent.as_ref(), None).await.unwrap().unwrap();
    assert!(trust.envs.get("live").is_some_and(|r| r.not_initiator == Some(true)));
    let e = post(&svc.url, &format!("/ui/approve-trust/{stale}"), &stale_k, json!({ "assertion": morgan.assert(&stale_review["request"]) })).await.unwrap_err();
    assert_eq!(e, "something else landed while the page was open; reload it");
    let v = common::api(&svc.url, &morgan_token, "GET", &format!("/v1/deploy/trust/{stale}"), None).await.1;
    let now = v["renewed"].as_str().unwrap_or_else(|| panic!("{v}"));
    assert!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().branches.contains_key("main"), "the stale change didn't land");
    let (st, v) = common::api(&svc.url, &morgan_token, "POST", &format!("/v1/deploy/trust/{now}/reject"), Some(json!({ "text": "Keep it" }))).await;
    assert_eq!(st, 200, "{v}");

    // Enroll Ada, then ask for two signatures on every trust entry.
    let link_ada = store(&svc, &agent_token).enroll_link("human:ada", false).await.unwrap();
    let ka = key_of(&link_ada);
    let mut ada = FakePasskey::new(&svc.url);
    let begin = post(&svc.url, "/ui/enroll/begin", &ka, json!({ "principal": "human:ada" })).await.unwrap();
    let reg = post(&svc.url, "/ui/enroll/register", &ka, json!({ "principal": "human:ada", "registration": ada.register(&begin) })).await.unwrap();
    let next = post(&svc.url, "/ui/trust/sign", &ka, json!({ "assertion": ada.assert(&reg["request"]) })).await.unwrap();
    assert_eq!(post(&svc.url, "/ui/trust/sign", &ka, json!({ "assertion": morgan.assert(&next["request"]) })).await.unwrap()["done"], json!(true));
    let mut op = Map::new();
    op.insert("op".into(), json!("policy"));
    op.insert("policy".into(), json!({ "threshold": 2 }));
    let (pid, _) = propose(agent.as_ref(), op, "agent:laptop").await;
    let pk = key_of(link(&svc, &agent_token, &pid).await.1["url"].as_str().unwrap());
    let r = post(&svc.url, &format!("/ui/review-trust/{pid}"), &pk, json!({})).await.unwrap();
    assert_eq!(r["summary"], json!("Change how trust entries are signed"));
    assert!(
        post(&svc.url, &format!("/ui/approve-trust/{pid}"), &pk, json!({ "assertion": morgan.assert(&r["request"]) })).await.unwrap()["done"] == json!(true)
    );

    // Every trust entry now needs Morgan and Ada. Morgan alone saves her approval; Ada lands it.
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!("staging"));
    op.insert("rule".into(), json!({ "approve": "widening", "min": 2 }));
    let (sid, _) = propose(agent.as_ref(), op, "agent:laptop").await;
    let sk = key_of(link(&svc, &agent_token, &sid).await.1["url"].as_str().unwrap());
    let r = post(&svc.url, &format!("/ui/review-trust/{sid}"), &sk, json!({})).await.unwrap();
    assert_eq!(r["needs"], json!(2), "{r}");
    let half = post(&svc.url, &format!("/ui/approve-trust/{sid}"), &sk, json!({ "assertion": morgan.assert(&r["request"]) })).await.unwrap();
    assert_eq!(half["done"], json!(false), "{half}");
    assert!(half["message"].as_str().unwrap().contains("needs 1 more approver"), "{half}");
    // The pending list (the Hub's settings page) shows who approved so far.
    let (_, view) = common::api(&svc.url, &agent_token, "GET", "/v1/deploy/trust", None).await;
    let pending = view["trust"]["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "{view}");
    assert_eq!((pending[0]["id"].as_str(), pending[0]["signedBy"].clone()), (Some(sid.as_str()), json!(["human:morgan"])), "{view}");
    // Morgan's passkey is no longer offered; Ada's is.
    let r = post(&svc.url, &format!("/ui/review-trust/{sid}"), &sk, json!({})).await.unwrap();
    let allowed: Vec<&str> = r["request"]["publicKey"]["allowCredentials"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(allowed, vec![ada.credential_id.as_str()], "{r}");
    let done = post(&svc.url, &format!("/ui/approve-trust/{sid}"), &sk, json!({ "assertion": ada.assert(&r["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");
    assert!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().envs.get("staging").is_some_and(|r| r.min == 2));
    let (_, view) = common::api(&svc.url, &agent_token, "GET", "/v1/deploy/trust", None).await;
    assert_eq!(view["trust"]["pending"], json!([]), "{view}");

    // The log's own rules still decide: revoking Morgan would leave too few people to sign, so
    // even both their approvals don't land it.
    let morgan_key = format!("webauthn:{}", morgan.credential_id);
    let mut op = Map::new();
    op.insert("op".into(), json!("revoke"));
    op.insert("keyId".into(), json!(morgan_key));
    op.insert("reason".into(), json!("lost the laptop"));
    let (rid, _) = propose(agent.as_ref(), op, "agent:laptop").await;
    let rk = key_of(link(&svc, &agent_token, &rid).await.1["url"].as_str().unwrap());
    let r = post(&svc.url, &format!("/ui/review-trust/{rid}"), &rk, json!({})).await.unwrap();
    assert_eq!(r["summary"], json!("Revoke a key of human:morgan"));
    assert!(r["screen"].as_str().unwrap().contains("Why: lost the laptop"), "{r}");
    assert_eq!(
        post(&svc.url, &format!("/ui/approve-trust/{rid}"), &rk, json!({ "assertion": morgan.assert(&r["request"]) })).await.unwrap()["done"],
        json!(false)
    );
    let r = post(&svc.url, &format!("/ui/review-trust/{rid}"), &rk, json!({})).await.unwrap();
    let e = post(&svc.url, &format!("/ui/approve-trust/{rid}"), &rk, json!({ "assertion": ada.assert(&r["request"]) })).await.unwrap_err();
    assert!(e.contains("only 1 person could approve a change to the trust log, which takes 2"), "{e}");
    assert!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().keys.contains_key(&morgan_key));
    svc.close().await;
}

/// What waits says itself when it was made and what it asks for: anyone with a write token can leave it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_lands_counts_as_of_now() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let (mut morgan, mut bo) = (FakePasskey::new(&svc.url), FakePasskey::new(&svc.url));
    setup(&svc, &mut morgan).await;
    let agent_token = add_token(&dir, "agent:laptop", &["write".into()], None).unwrap();
    let agent = store(&svc, &agent_token);
    let next = async |op: Value, time: &str| {
        let mut e = Trust::load(agent.as_ref(), None).await.unwrap().unwrap().next(op.as_object().unwrap().clone(), "agent:laptop");
        e["time"] = json!(time);
        e
    };
    // A passkey of Bo's that counted until last June.
    let mut key = bo.trust_key("human:bo");
    key["expires"] = json!("2026-06-01T00:00:00.000Z");
    let e = next(json!({ "op": "enroll", "key": key }), "2026-01-01T00:00:00.000Z").await;
    let sigs = json!([morgan.sign_entry(&e), bo.sign_entry(&e)]);
    assert!(agent.put_if_absent("trust/000001", &json!({ "entry": e, "sigs": sigs }).to_string()).await.unwrap());

    let e = next(json!({ "op": "branch", "branch": "main", "rule": null }), "2026-02-01T00:00:00.000Z").await;
    let by_bo = json!([bo.sign_entry(&e)]);
    let refused = agent.put_if_absent("trust/000002", &json!({ "entry": e, "sigs": by_bo }).to_string()).await.unwrap_err().to_string();
    assert!(refused.contains("needs 1 human signature with presence, has 0") && refused.contains("expired at 2026-06-01"), "{refused}");
    // Nor on the page, which doesn't count it either.
    let id = hash_of(&e)[4..28].to_string();
    assert!(agent.put_if_absent(&format!("pendingtrust/{id}"), &json!({ "entry": e, "sigs": by_bo }).to_string()).await.unwrap());
    let k = key_of(link(&svc, &agent_token, &id).await.1["url"].as_str().unwrap());
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let offered: Vec<&Value> = review["request"]["publicKey"]["allowCredentials"].as_array().unwrap().iter().map(|c| &c["id"]).collect();
    assert_eq!((&review["signedBy"], offered), (&json!([]), vec![&json!(morgan.credential_id)]), "{review}");
    let refused = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": bo.assert(&review["request"]) })).await.unwrap_err();
    assert!(refused.contains("expired at 2026-06-01"), "{refused}");
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap();
    assert_eq!(done["done"], json!(true), "{done}");

    // A rule that asks nobody doesn't land, whoever signs it.
    let (id, e) = propose(agent.as_ref(), json!({ "op": "env", "env": "live", "rule": { "min": 0 } }).as_object().unwrap().clone(), "agent:laptop").await;
    let k = key_of(link(&svc, &agent_token, &id).await.1["url"].as_str().unwrap());
    let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await.unwrap();
    let refused = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": morgan.assert(&review["request"]) })).await.unwrap_err();
    assert_eq!(refused, "an environment's rule needs 1 to 20 approvals");
    let signed = json!({ "entry": e, "sigs": [morgan.sign_entry(&e)] }).to_string();
    let refused = agent.put_if_absent("trust/000003", &signed).await.unwrap_err().to_string();
    assert!(refused.contains("an environment's rule needs 1 to 20 approvals"), "{refused}");
    assert!(Trust::load(agent.as_ref(), None).await.unwrap().unwrap().rule("live").is_none());
    svc.close().await;
}
