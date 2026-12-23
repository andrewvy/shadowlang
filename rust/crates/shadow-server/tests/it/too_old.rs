//! A server that is older than what was promoted to its environment: it goes on serving the
//! version it has, and says that it is the one to update.

use crate::sql::{Fx, json, setup, start, text};
use serde_json::{Value, json};
use shadow_core::{def_key, short_hash};
use shadow_deploy::keys::Keyring;
use shadow_deploy::records::{EnvRecord, NS_RECORD};
use shadow_deploy::sign_payload;

/// Write the environment's record as a newer version could have, signed as it is.
async fn write(fx: &Fx, change: impl FnOnce(&mut EnvRecord)) {
    let cur = fx.store.get("refs/env/prod").await.unwrap().unwrap();
    let mut rec: EnvRecord = serde_json::from_str(&cur.body).unwrap();
    change(&mut rec);
    rec.seq += 1;
    let keys = Keyring::new(fx.dir.path().join("keys"), fx.store.clone()).unwrap();
    let signer = keys.ensure(&rec.signer).await.unwrap();
    rec.sig = sign_payload(&signer, &rec.unsigned(), NS_RECORD).unwrap().to_value();
    fx.store.put_if_match("refs/env/prod", &rec.to_value().to_string(), Some(&cur.etag)).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_too_old_for_a_version_stays_on_the_one_it_serves() {
    let fx = setup().await;
    let c = reqwest::Client::new();
    let (srv, logs, base) = start(&fx).await;
    let refresh = async || json(c.post(format!("{base}/.well-known/shadow/refresh"))).await;
    let health = async || json(c.get(format!("{base}/.well-known/shadow/health"))).await;
    let refused = || logs.lock().unwrap().iter().filter(|l| l.contains("not serving the newest version")).cloned().collect::<Vec<_>>();
    assert_eq!(text(&c, c.post(format!("{base}/links/a")).body("https://a")).await, "true");
    let first: EnvRecord = serde_json::from_str(&fx.store.get("refs/env/prod").await.unwrap().unwrap().body).unwrap();
    let serving = format!("serving {}", short_hash(first.ns.as_deref().unwrap()));

    // Its code calls something that this version doesn't have.
    let count = fx.store.get(&format!("defs/{}", first.entries["GET /count"])).await.unwrap().unwrap().body.replace("\"Table.count\"", "\"Table.later\"");
    let count: Value = serde_json::from_str(&count).unwrap();
    let h = def_key(&count).unwrap();
    fx.store.put_if_absent(&format!("defs/{h}"), &count.to_string()).await.unwrap();
    write(&fx, |r| r.entries["GET /count"] = h.clone()).await;
    let r = refresh().await;
    assert_eq!((&r["serverTooOld"], &r["seq"]), (&json!(true), &json!(first.seq)), "{r}");
    let h = health().await;
    assert_eq!((&h["status"], &h["stays"]), (&json!(format!("{serving}, needs an update to serve the newest version")), &json!("update")));
    // It serves the version it has as before, writes too, and says why once.
    assert_eq!(text(&c, c.post(format!("{base}/links/b")).body("https://b")).await, "true");
    assert_eq!(text(&c, c.get(format!("{base}/count"))).await, "2");
    refresh().await;
    let said = refused();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("uses `Table.later`, which this version of Shadowlang (") && said[0].contains("the server stays on #"), "{said:?}");

    // One that starts now has no version to stay on.
    let (late, _, there) = start(&fx).await;
    let got = c.get(format!("{there}/count")).send().await.unwrap();
    assert_eq!(got.status(), 503);
    let why = "prod cannot serve yet: it needs a newer version of Shadowlang on this server (see the server log)";
    assert_eq!(got.text().await.unwrap(), json!({ "error": { "code": "unavailable", "message": why } }).to_string());
    late.stop().await;

    // The environment asks for something that it doesn't know.
    write(&fx, |r| {
        r.entries = first.entries.clone();
        r.config.extra.insert("maintenance".into(), json!(true));
    })
    .await;
    assert_eq!(refresh().await["serverTooOld"], json!(true));
    assert!(refused()[1].contains("environment prod sets `maintenance`, which this version of Shadowlang ("), "{:?}", refused());

    // What it can serve again, it serves.
    write(&fx, |r| r.config.extra.clear()).await;
    let r = refresh().await;
    assert_eq!((r.get("serverTooOld"), &r["seq"]), (None, &json!(first.seq + 3)), "{r}");
    let h = health().await;
    assert_eq!((&h["status"], &h["stays"]), (&json!(serving), &json!(null)));
    srv.stop().await;
}
