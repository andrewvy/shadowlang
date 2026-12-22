//! What runs an environment: its servers say so themselves, with each read of its record.

use crate::common::{api, tmp};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::keys::Keyring;
use shadow_deploy::secrets;
use shadow_server::tells::Tells;
use shadow_server::{ServeOptions, serve};
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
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
    let promote = async |envs: &mut Environments, says: &str| {
        let source = format!("fn home(): Text {{ \"{says}\" }}");
        envs.cb.edit("main", &EditRequest { source: Some(source), author: "human:morgan".into(), intent: says.into(), ..Default::default() }).await.unwrap();
        if says == "one" {
            envs.create("prod", Some([("GET /".to_string(), "home".to_string())].into_iter().collect()), None, None, "human:morgan").await.unwrap();
        }
        let ns = envs.cb.ns_hash_of("main").await.unwrap();
        envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap();
        ns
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
    let on = |ns: &str, stays: Value| json!([{ "name": "web1", "by": "runtime:web1", "host": "vm", "ns": ns, "at": format!("http://localhost:{}", srv.addr.port()), "shared": false, "stays": stays }]);
    says(on(&one, Value::Null)).await;
    let two = promote(&mut envs, "two").await;
    says(on(&two, Value::Null)).await;

    // Prod gets a secret, sealed to a key that this server doesn't have.
    let (_, public) = secrets::generate();
    let set = |k: &str, v: Value| [(k.to_string(), v)].into_iter().collect();
    envs.set_config("prod", set("secretsKey", json!(format!("{}{public}", secrets::KEY_PREFIX))), "human:morgan", None).await.unwrap();
    let (body, digest) = secrets::seal(&public, "prod", "apiKey", b"sk_1").unwrap();
    hub.put_if_absent(&secrets::object_key("prod", &digest), &body).await.unwrap();
    let sealed = json!({ "apiKey": { "hash": digest, "for": ["https://api.example.com"], "by": "human:morgan", "at": 1 } });
    envs.set_config("prod", set("secrets", sealed), "human:morgan", None).await.unwrap();
    let three = promote(&mut envs, "three").await;
    says(on(&two, json!("secrets"))).await;
    // The environment's own view has the same.
    let (_, view) = api(&svc.url, &admin, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!((&view["envs"][0]["ns"], &view["envs"][0]["servers"]), (&json!(three), &on(&two, json!("secrets"))));

    // Only those who may see the environment are told.
    let dev = add_token(&dir, "agent:claude", &["read".into()], Some(vec!["dev".into()])).unwrap();
    assert_eq!(api(&svc.url, &dev, "GET", "/v1/deploy/servers?env=prod", None).await.0, 403);
    srv.stop().await;
    svc.close().await;
}
