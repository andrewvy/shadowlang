//! Releases proposed to a registry and approved with a passkey (`/v1/releases/*`), as Shadow Hub
//! asks for them: it says who is calling, whose libraries they publish and which passkeys they have.

use crate::common::FakePasskey;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::prefixed::PrefixedStore;
use shadow_codestore::tenancy::{HubOptions, StoreCaller, StoreHost};
use shadow_deploy::keys::{Keyring, SoftwareSigner};
use shadow_libs::{
    AddOptions, ProposeOptions, PublishOptions, Registry, UpgradeOptions, add_library, hand_over, propose_library, publish_library, upgrade_library,
};
use shadow_server::codestore::CodeStoreRef;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const URL: &str = "http://hub.test";

struct Hub {
    host: StoreHost,
    /// The public registry, read as an installer reads it.
    registry: Registry,
    _dir: tempfile::TempDir,
}

/// Who asks: their name, whether they may write, and the orgs whose libraries they publish.
type Who<'a> = (&'a str, &'a [&'a str]);
const MORGAN: Who = ("human:morgan", &["acme"]);
const AGENT: Who = ("project:acme/text", &["acme"]);

impl Hub {
    async fn open() -> Hub {
        let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let dir = tempfile::tempdir().unwrap();
        let o = HubOptions {
            dir: dir.path().to_path_buf(),
            objects: Some(bucket.clone()),
            master_key: Some(vec![7; 32]),
            public_url: Some(URL.into()),
            machine_id: Some("m1".into()),
            ..Default::default()
        };
        let host = StoreHost::open(o).await.unwrap_or_else(|e| panic!("{}", e.message()));
        Hub { host, registry: Registry::new(Arc::new(PrefixedStore::new(bucket, "r/public/")), format!("{URL}/r/public")), _dir: dir }
    }

    async fn ask_in(&self, org: &str, who: Who<'_>, method: &str, path: &str, body: Value) -> (u16, Value) {
        let (location, state) = match org {
            "" => ("r/public/".to_string(), "registries/public/files".to_string()),
            o => (format!("r/org/{o}/"), format!("registries/org-{o}/files")),
        };
        let store = CodeStoreRef {
            location,
            state,
            kind: "registry".into(),
            name: "public".into(),
            owner: org.into(),
            url: "/r/public".into(),
            names: who.1.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        let caller = StoreCaller { principal: who.0.into(), scopes: vec!["write".into()], ..Default::default() };
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let mut req = hyper::Request::builder().method(method).uri(path);
        if method == "PUT" {
            req = req.header("if-none-match", "*");
        }
        let res = self.host.serve(req.body(http_body_util::Full::new(bytes::Bytes::from(body))).unwrap(), Some(&store), path, Some(caller)).await;
        let status = res.status().as_u16();
        let b = res.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn ask(&self, who: Who<'_>, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.ask_in("", who, method, path, body).await
    }

    /// What `shadow lib propose` sends.
    async fn propose(&self, cb: &mut Codebase, version: &str) -> Value {
        let o = ProposeOptions { branch: "main", name: "acme/text", version, registry: &self.registry, notes: Some("What is new.".into()) };
        json!(propose_library(cb, o).await.unwrap_or_else(|e| panic!("{}", e.message())).proposal)
    }

    async fn review(&self, who: Who<'_>, version: &str, keys: &[&FakePasskey]) -> (u16, Value) {
        let passkeys: Vec<Value> = keys.iter().map(|k| k.known()).collect();
        self.ask(who, "POST", "/v1/releases/review", json!({ "name": "acme/text", "version": version, "passkeys": passkeys })).await
    }

    async fn approve(&self, who: Who<'_>, version: &str, assertion: Value) -> (u16, Value) {
        self.ask(who, "POST", "/v1/releases/approve", json!({ "name": "acme/text", "version": version, "assertion": assertion })).await
    }
}

async fn codebase(source: &str) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()) as Arc<dyn ObjectStore>);
    cb.init().await.unwrap();
    edit(&mut cb, source).await;
    cb
}

async fn edit(cb: &mut Codebase, source: &str) {
    cb.edit("main", &EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap();
}

fn message(v: &Value) -> &str {
    v["error"]["message"].as_str().unwrap_or_default()
}

fn add(reg: &Registry) -> AddOptions<'_> {
    AddOptions { branch: "main", author: "human:me", name: "acme/text", version: None, registry: Some(reg), alias: None, allow: vec![], require_human: true }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_proposes_a_release_and_a_person_publishes_it_with_a_passkey() {
    let hub = Hub::open().await;
    let mut lib = codebase("pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let mut key = FakePasskey::new(URL);
    let proposal = hub.propose(&mut lib, "1.0.0").await;
    let (s, r) = hub.ask(AGENT, "POST", "/v1/releases/propose", proposal.clone()).await;
    assert_eq!(s, 200, "{r}");

    // It waits where only those who publish for the org see it, and nothing of it can be read.
    let waiting = json!([{ "name": "acme/text", "version": "1.0.0" }]);
    assert_eq!(hub.ask(MORGAN, "GET", "/v1/releases/pending", Value::Null).await.1["pending"], waiting);
    assert_eq!(hub.ask(("human:zed", &["zed"]), "GET", "/v1/releases/pending", Value::Null).await.1["pending"], json!([]));
    assert_eq!(hub.ask(MORGAN, "GET", "/v1/list", Value::Null).await.1.as_array().unwrap().iter().filter(|k| k.as_str().unwrap().contains("text")).count(), 0);
    assert_eq!(hub.ask(MORGAN, "GET", "/v1/o/pendingreleases/acme/text/1.0.0", Value::Null).await.0, 404);
    let ns = proposal["release"]["ns"].as_str().unwrap();
    assert_eq!(hub.ask(MORGAN, "GET", &format!("/v1/o/ns/{ns}"), Value::Null).await.0, 404);

    let (s, r) = hub.review(MORGAN, "1.0.0", &[&key]).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!((&r["by"], &r["follows"], &r["added"]), (&json!(AGENT.0), &Value::Null, &json!(["shout"])));
    assert_eq!(r["notes"][0]["spans"][0]["t"], json!("What is new."), "{r}");
    let answer = key.assert(&r["request"]);
    let (s, done) = hub.approve(MORGAN, "1.0.0", answer.clone()).await;
    assert_eq!(s, 200, "{done}");
    assert_eq!(hub.ask(MORGAN, "GET", "/v1/releases/pending", Value::Null).await.1["pending"], json!([]));

    // Anyone installs it, also where a person must have been there to sign.
    let mut app = codebase("fn one(): Int { 1 }").await;
    add_library(&mut app, add(&hub.registry)).await.unwrap();

    // The next one says what it changes, and only the person's own passkey counts.
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }\npub fn hush(t: Text): Text { Text.lower(t) }").await;
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", hub.propose(&mut lib, "1.1.0").await).await.0, 200);
    let stranger = FakePasskey::new(URL);
    let (s, r) = hub.review(MORGAN, "1.1.0", &[&stranger]).await;
    assert!(s == 200 && r["request"].is_null() && r["problem"].as_str().unwrap().contains("someone else's passkeys"), "{r}");
    let (_, r) = hub.review(MORGAN, "1.1.0", &[&stranger, &key]).await;
    assert_eq!((&r["follows"], &r["added"], &r["changed"]), (&json!("1.0.0"), &json!(["hush"]), &json!(["shout"])));
    assert_eq!(r["request"]["publicKey"]["allowCredentials"].as_array().unwrap().len(), 1, "a passkey no release names yet can't sign this one");
    assert_eq!(hub.approve(MORGAN, "1.1.0", key.assert(&r["request"])).await.0, 200);
    let up = UpgradeOptions { branch: "main", author: "human:me", alias: "text", version: None, registry: Some(&hub.registry), allow: None };
    assert_eq!(upgrade_library(&mut app, &up).await.unwrap().0.to.release.version(), "1.1.0");
    hub.host.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_is_the_persons_who_asked_for_what_they_saw() {
    let hub = Hub::open().await;
    let mut lib = codebase("pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let mut key = FakePasskey::new(URL);
    let first = hub.propose(&mut lib, "1.0.0").await;

    // Another org's agent can't propose here, and an agent can't approve, publish or name itself.
    let (s, r) = hub.ask(("project:zed/x", &["zed"]), "POST", "/v1/releases/propose", first.clone()).await;
    assert!(s == 403 && message(&r).contains("only members of acme"), "{r}");
    let mut posing = first.clone();
    posing["release"]["publisher"] = json!({ "toolchain": "0.6.0" });
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", posing).await.0, 400);
    let mut stuffed = first.clone();
    stuffed["objects"]["pkgs/acme/text/owner"] = json!("\"me\"");
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", stuffed).await.0, 403);
    let mut wrong = first.clone();
    wrong["objects"][format!("ns/{}", first["release"]["ns"].as_str().unwrap())] = json!("{}");
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", wrong).await.0, 403);
    assert_eq!(hub.ask(AGENT, "PUT", "/v1/o/pkgs/acme/text/owner", json!("me")).await.0, 403);
    assert_eq!(hub.ask(AGENT, "PUT", "/v1/o/pendingreleases/acme/text/1.0.0", json!({})).await.0, 404);
    let (s, r) = hub.ask_in("zed", ("human:morgan", &["acme", "zed"]), "POST", "/v1/releases/propose", first.clone()).await;
    assert!(s == 403 && message(&r).contains("zed's registry holds only zed/"), "{r}");

    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", first).await.0, 200);
    assert_eq!(hub.review(AGENT, "1.0.0", &[&key]).await.0, 403);
    let (_, r) = hub.review(MORGAN, "1.0.0", &[&key]).await;
    let answer = key.assert(&r["request"]);
    // Someone else can't use the answer, and neither can another version's page.
    assert_eq!(hub.approve(("human:ann", &["acme"]), "1.0.0", answer.clone()).await.0, 401);
    // The agent replaces the proposal while the page is open: what the person saw isn't there any more.
    edit(&mut lib, "pub fn shout(t: Text): Text { \"boo\" }").await;
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", hub.propose(&mut lib, "1.0.0").await).await.0, 200);
    let (s, r) = hub.approve(MORGAN, "1.0.0", answer.clone()).await;
    assert!(s == 400 && message(&r).contains("changed while the page was open"), "{r}");
    // An answer counts once.
    let (s, r) = hub.approve(MORGAN, "1.0.0", answer).await;
    assert!(s == 401 && message(&r).contains("expired challenge"), "{r}");
    assert!(hub.registry.versions("acme/text").await.unwrap().is_empty());

    let named = json!({ "name": "acme/text", "version": "1.0.0" });
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/withdraw", named).await.0, 200);
    assert_eq!(hub.review(MORGAN, "1.0.0", &[&key]).await.0, 404);
    hub.host.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_library_a_key_published_goes_on_with_a_passkey_once_the_key_hands_it_over() {
    let hub = Hub::open().await;
    let mut lib = codebase("pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let mut key = FakePasskey::new(URL);
    let old = signer("agent:ci").await;
    let by_key =
        |version| PublishOptions { branch: "main", name: "acme/text", version, registry: &hub.registry, signer: &old, handoff: None, time: None, notes: None };
    publish_library(&mut lib, by_key("1.0.0")).await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
    assert_eq!(hub.ask(AGENT, "POST", "/v1/releases/propose", hub.propose(&mut lib, "1.0.1").await).await.0, 200);
    let (_, r) = hub.review(MORGAN, "1.0.1", &[&key]).await;
    assert!(r["problem"].as_str().unwrap().contains("shadow lib handover acme/text"), "{r}");

    // The key signs it over, and the registry keeps that: a person writes it, an agent can't.
    let aside = Registry::new(Arc::new(MemoryStore::new()), "aside");
    for k in hub.registry.store.list("").await.unwrap() {
        aside.store.put_if_absent(&k, &hub.registry.store.get(&k).await.unwrap().unwrap().body).await.unwrap();
    }
    let known: shadow_deploy::webauthn::WebAuthnCredential = serde_json::from_value(key.trust_key("human:morgan")["webauthn"].clone()).unwrap();
    hand_over(&aside, "acme/text", &old, &[known]).await.unwrap();
    let kept = aside.store.list("handoffs/").await.unwrap().remove(0);
    let body: Value = serde_json::from_str(&aside.store.get(&kept).await.unwrap().unwrap().body).unwrap();
    assert_eq!(hub.ask(AGENT, "PUT", &format!("/v1/o/{kept}"), body.clone()).await.0, 403);
    let mut forged = body.clone();
    forged["to"]["passkeys"][0]["credentialId"] = json!("AAAA");
    assert_eq!(hub.ask(MORGAN, "PUT", &format!("/v1/o/{kept}"), forged).await.0, 403);
    assert_eq!(hub.ask(MORGAN, "PUT", &format!("/v1/o/{kept}"), body).await.0, 200);

    let (_, r) = hub.review(MORGAN, "1.0.1", &[&key]).await;
    let (s, r) = hub.approve(MORGAN, "1.0.1", key.assert(&r["request"])).await;
    assert_eq!(s, 200, "{r}");
    add_library(&mut codebase("fn one(): Int { 1 }").await, add(&hub.registry)).await.unwrap();

    // The key is done with it: the registry takes no more releases from it.
    let hash = r["release"].as_str().unwrap();
    let mut release: Value = shadow_libs::load_release(hub.registry.store.as_ref(), hash).await.unwrap()["release"].clone();
    release.as_object_mut().unwrap().remove("handoff");
    release["version"] = json!("1.0.2");
    release["previous"] = json!(hash);
    release["publisher"] = json!({ "keyId": old.key_id, "publicKey": old.public_key });
    let sig = shadow_deploy::keys::sign_payload(&old, &release, shadow_libs::NS_RELEASE).unwrap().to_value();
    let next = shadow_core::hash::hash_of(&release);
    assert_eq!(hub.ask(MORGAN, "PUT", &format!("/v1/o/releases/{next}"), json!({ "release": release, "sig": sig })).await.0, 200);
    let (s, r) = hub.ask(MORGAN, "PUT", "/v1/o/pkgs/acme/text/versions/1.0.2", json!(next)).await;
    assert!(s == 403 && message(&r).contains("nothing hands the library to"), "{r}");
    hub.host.close().await;
}

/// A signer of its own, as `shadow lib publish` keeps one.
async fn signer(name: &str) -> SoftwareSigner {
    Keyring::new(tempfile::tempdir().unwrap().keep(), Arc::new(MemoryStore::new())).unwrap().ensure(name).await.unwrap()
}

async fn publish(cb: &mut Codebase, registry: &Registry, signer: &SoftwareSigner, name: &str) {
    let o = PublishOptions { branch: "main", name, version: "1.0.0", registry, signer, handoff: None, time: None, notes: None };
    publish_library(cb, o).await.unwrap_or_else(|e| panic!("{}", e.message()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_registry_takes_a_library_whose_own_libraries_go_by_their_owners_names() {
    const MALLORY: Who = ("human:mallory", &["mallory"]);
    let hub = Hub::open().await;
    let (acme, mallory) = (signer("agent:acme").await, signer("agent:mallory").await);
    publish(&mut codebase("pub fn shout(t: Text): Text { Text.upper(t) }").await, &hub.registry, &acme, "acme/text").await;
    let aside = || Registry::new(Arc::new(MemoryStore::new()), "aside");
    // An acme/text of mallory's making, one that the registry doesn't know, and acme's own.
    let (theirs, unknown) = (aside(), aside());
    publish(&mut codebase("pub fn shout(t: Text): Text { \"boo\" }").await, &theirs, &mallory, "acme/text").await;
    publish(&mut codebase("pub fn hum(): Text { \"hm\" }").await, &unknown, &acme, "acme/hum").await;
    let cases = [
        (&theirs, "acme/text", "text.shout(\"a\")", "brings acme/text 1.0.0 along, signed by"),
        (&unknown, "acme/hum", "hum.hum()", "mallory/paint needs acme/hum, which this registry does not have"),
        (&hub.registry, "acme/text", "text.shout(\"a\")", ""),
    ];
    for (from, name, uses, refused) in cases {
        let mut lib = codebase("fn one(): Int { 1 }").await;
        add_library(&mut lib, AddOptions { name, require_human: false, ..add(from) }).await.unwrap();
        edit(&mut lib, &format!("pub fn paint(): Text {{ {uses} }}")).await;
        let made = aside();
        for k in from.store.list("").await.unwrap() {
            made.store.put_if_absent(&k, &from.store.get(&k).await.unwrap().unwrap().body).await.unwrap();
        }
        publish(&mut lib, &made, &mallory, "mallory/paint").await;
        // Everything but the version goes in: the version is what makes it a library to install.
        let mut version = Value::Null;
        for k in made.store.list("").await.unwrap() {
            let body: Value = serde_json::from_str(&made.store.get(&k).await.unwrap().unwrap().body).unwrap();
            if k == "pkgs/mallory/paint/versions/1.0.0" {
                version = body;
            } else if !k.starts_with("pkgs/acme/") && !k.starts_with("hub/") {
                for org in ["", "mallory"] {
                    let (s, r) = hub.ask_in(org, MALLORY, "PUT", &format!("/v1/o/{k}"), body.clone()).await;
                    assert!(s == 200 || s == 412, "{k}: {s} {r}");
                }
            }
        }
        let (s, r) = hub.ask(MALLORY, "PUT", "/v1/o/pkgs/mallory/paint/versions/1.0.0", version.clone()).await;
        assert!(if refused.is_empty() { s == 200 } else { s == 403 && message(&r).contains(refused) }, "{name}: {s} {r}");
        // An org's registry holds only its own libraries, so whoever installs this one asks the others.
        if name == "acme/hum" {
            let (s, r) = hub.ask_in("mallory", MALLORY, "PUT", "/v1/o/pkgs/mallory/paint/versions/1.0.0", version).await;
            assert_eq!(s, 200, "{r}");
        }
    }
    hub.host.close().await;
}
