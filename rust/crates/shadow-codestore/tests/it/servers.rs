//! What runs an environment: its servers say so themselves, with each read of its record.

use crate::common::{api, tmp};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::storehost::StorePlug;
use shadow_codestore::tenancy::{HubOptions, StoreHost, StoreProject};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::keys::Keyring;
use shadow_deploy::secrets;
use shadow_server::codestore::{CodeStoreCaller, CodeStoreHost, CodeStoreRequest};
use shadow_server::tells::Tells;
use shadow_server::{ServeOptions, serve};
use shadow_store::ObjectStore;
use shadow_store::http::{HttpStore, SERVING};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_tells_its_hub_which_version_it_runs_and_why_it_stays_on_it() {
    let dir = tmp();
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Arc::new(|_: &str| {})), ..Default::default() }).await.unwrap();
    let token = |who: &str, scope: &str| add_token(&dir, who, &[scope.into()], None).unwrap();
    let keys = tmp();
    let envs_as = |token: String| {
        let hub = Arc::new(HttpStore::new(&svc.url, Some(token), true).unwrap());
        let store: Arc<dyn ObjectStore> = hub.clone();
        (hub, Environments::new(Codebase::new(store.clone()), Keyring::new(keys.clone(), store).unwrap(), EnvOptions::default()))
    };
    let (hub, mut envs) = envs_as(token("human:morgan", "write"));
    envs.cb.init().await.unwrap();
    // The version, and the record that has it.
    let promote = async |envs: &mut Environments, says: &str| {
        let source = format!("fn home(): Text {{ \"{says}\" }}");
        envs.cb.edit("main", &EditRequest { source: Some(source), author: "human:morgan".into(), intent: says.into(), ..Default::default() }).await.unwrap();
        if says == "one" {
            envs.create("prod", Some([("GET /".to_string(), "home".to_string())].into_iter().collect()), None, None, "human:morgan").await.unwrap();
        }
        let ns = envs.cb.ns_hash_of("main").await.unwrap();
        let seq = envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap().record.seq;
        (ns, seq)
    };
    let one = promote(&mut envs, "one").await;

    let admin = token("human:morgan", "admin");
    let ask = async || api(&svc.url, &admin, "GET", "/v1/deploy/servers?env=prod", None).await.1["servers"].clone();
    // Until it says that.
    let says = async |want: Value| {
        for _ in 0..100 {
            if ask().await == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{} instead of {want}", ask().await);
    };
    assert_eq!(ask().await, json!([]));

    let (its, its_envs) = envs_as(token("runtime:web1", "runtime"));
    let tells = Tells { hub: its.clone(), host: "vm".into(), at: None, shared: false };
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 50, tells: Some(tells), ..Default::default() };
    let srv = serve(Codebase::new(its), its_envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let at = format!("http://localhost:{}", srv.addr.port());
    // What it serves, the newest record that it has read, and why it goes on without that one.
    let on = |(ns, seq): &(String, i64), newest: i64, stays: Value| json!([{ "name": "web1", "by": "runtime:web1", "host": "vm", "ns": ns, "seq": seq, "at": at, "shared": false, "newest": newest, "stays": stays }]);
    says(on(&one, one.1, Value::Null)).await;
    let two = promote(&mut envs, "two").await;
    says(on(&two, two.1, Value::Null)).await;

    // Prod gets a secret, sealed to a key that this server doesn't have.
    let (_, public) = secrets::generate();
    let set = |k: &str, v: Value| [(k.to_string(), v)].into_iter().collect();
    envs.set_config("prod", set("secretsKey", json!(format!("{}{public}", secrets::KEY_PREFIX))), "human:morgan", None).await.unwrap();
    let (body, digest) = secrets::seal(&public, "prod", "apiKey", b"sk_1").unwrap();
    hub.put_if_absent(&secrets::object_key("prod", &digest), &body).await.unwrap();
    let sealed = json!({ "apiKey": { "hash": digest, "for": ["https://api.example.com"], "by": "human:morgan", "at": 1 } });
    // Naming the key changed nothing that it needs one for.
    let two = (two.0, two.1 + 1);
    says(on(&two, two.1, Value::Null)).await;
    envs.set_config("prod", set("secrets", sealed), "human:morgan", None).await.unwrap();
    says(on(&two, two.1 + 1, json!("secrets"))).await;
    let three = promote(&mut envs, "three").await;
    says(on(&two, three.1, json!("secrets"))).await;
    // The environment's own view has the same.
    let (_, view) = api(&svc.url, &admin, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!((&view["envs"][0]["ns"], &view["envs"][0]["servers"]), (&json!(three.0), &on(&two, three.1, json!("secrets"))));

    // Only those who may see the environment are told.
    let dev = add_token(&dir, "agent:claude", &["read".into()], Some(vec!["dev".into()])).unwrap();
    assert_eq!(api(&svc.url, &dev, "GET", "/v1/deploy/servers?env=prod", None).await.0, 403);
    srv.stop().await;
    svc.close().await;
}

/// As the Hub has it: a program in front, which knows where a request comes from.
#[tokio::test]
async fn a_server_in_a_cloud_is_listed_with_the_address_its_hub_sees() {
    let host = Arc::new(StoreHost::open(HubOptions { dir: tmp(), public_url: Some("http://hub.test".into()), ..Default::default() }).await.unwrap());
    let store = StoreProject { id: "0123456789abcdef0123456789abcdef".into(), org: "acme".into(), name: "app".into(), ..Default::default() }.store();
    host.create(&store).await.unwrap();
    let plug = StorePlug(host.clone());
    let get = async |path: &str, who: &str, scope: &str, headers: Vec<(String, String)>| {
        let caller = CodeStoreCaller { principal: who.into(), scopes: vec![scope.into()], ..Default::default() };
        let req = CodeStoreRequest {
            method: "GET".into(),
            path: path.into(),
            headers,
            store: Some(store.clone()),
            caller: Some(caller),
            client_ip: "1.2.3.4".into(),
            ..Default::default()
        };
        plug.serve(req).await.into_body().collect().await.unwrap().to_bytes()
    };
    let says = json!({ "host": "vm", "at": "http://*:8080", "shared": true }).to_string();
    get("/v1/o/refs/env/prod", "runtime:web1", "runtime", vec![(SERVING.into(), says)]).await;
    let all: Value = serde_json::from_slice(&get("/v1/deploy/servers?env=prod", "human:morgan", "read", vec![]).await).unwrap();
    assert_eq!(all["servers"][0]["at"], json!("http://1.2.3.4:8080"), "{all}");
    host.close().await;
}
