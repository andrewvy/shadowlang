//! Random.bytes(n): bytes from the operating system's secure generator, as an effect.

use crate::web;

const APP: &str = r#"
fn token(n: Text): Text / {Random} {
  Bytes.hex(Random.bytes(Option.withDefault(Text.toInt(n), 0)))
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn random_bytes_are_fresh_and_sized() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("GET /token/:n", "token")], &["Random"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let get = |n: &str| {
        let c = c.clone();
        let url = format!("{base}/token/{n}");
        async move {
            let r = c.get(url).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let (s1, a) = get("32").await;
    let (s2, b) = get("32").await;
    assert_eq!((s1, s2), (200, 200));
    assert_eq!(a.len(), 64);
    assert_ne!(a, b, "two calls give different bytes");
    assert_eq!(get("0").await, (200, String::new()));
    // Out of range is the handler's error (500), not a huge allocation.
    assert_eq!(get("65537").await.0, 500);
    assert_eq!(get("-1").await.0, 500);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn random_bytes_need_the_random_grant() {
    // Without the grant, promote refuses the route before anything is served.
    let store: std::sync::Arc<dyn shadow_store::ObjectStore> = std::sync::Arc::new(shadow_store::MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = shadow_codebase::Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = shadow_deploy::env::Environments::new(cb, shadow_deploy::Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), Default::default());
    let req = shadow_codebase::EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.create("prod", Some([("GET /token/:n".to_string(), "token".to_string())].into_iter().collect()), Some(vec!["Db".into()]), None, "human:morgan")
        .await
        .unwrap();
    let r = envs.promote("prod", &h, "human:morgan", Default::default()).await;
    let msg = r.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(msg.contains("Random"), "promote should refuse an ungranted Random: {msg}");
}
