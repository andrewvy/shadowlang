//! An environment goes to any version it served: back to one in its rollback window, and forward
//! to one a rollback left. On a strict environment behind a Hub, going back needs nobody when
//! the rule says so, and going forward is a promote its humans approve.

use crate::common;
use crate::secrets::{approve, branch_off, env_entry, pending, setup, start, store};

use common::{FakePasskey, api, tmp};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::add_token;
use shadow_core::short_hash;
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::records::{EnvRecord, NS_RECORD, record_hash};
use shadow_deploy::trust::signed_bytes;
use shadow_deploy::{Keyring, Sign};
use shadow_store::ObjectStore;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_goes_back_several_versions_and_forward_again() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut pk = FakePasskey::new(&svc.url);
    setup(&svc, &mut pk).await;
    let token = add_token(&dir, "agent:claude", &["write".into()], None).unwrap();
    let agent = store(&svc, &token);
    let s: Arc<dyn ObjectStore> = agent.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let _ = envs.cb.init().await;
    let entry = env_entry(&envs.trust().await.unwrap().unwrap(), "prod");
    agent.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [pk.sign_entry(&entry)] }).to_string()).await.unwrap();
    let entry = branch_off(&envs.trust().await.unwrap().unwrap());
    agent.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": [pk.sign_entry(&entry)] }).to_string()).await.unwrap();
    envs.cb.init().await.unwrap();

    // Four versions, each approved.
    let mut v = vec![];
    for n in 1..=4 {
        let source = Some(format!("fn app.home(): Text {{ \"v{n}\" }}"));
        envs.cb.edit("main", &EditRequest { source, author: "agent:claude".into(), intent: format!("v{n}"), ..Default::default() }).await.unwrap();
        if n == 1 {
            let routes = [("GET /".to_string(), "app.home".to_string())].into_iter().collect();
            envs.create("prod", Some(routes), None, None, "agent:claude").await.unwrap();
        }
        let ns = envs.cb.ns_hash_of("main").await.unwrap();
        let (id, _) = pending(envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await);
        approve(&svc, &agent, &mut pk, &id).await;
        envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.unwrap();
        v.push(ns);
    }
    // Newest code first, wherever the environment goes from here, each with the change that made it.
    let order = json!([[v[3], "v4"], [v[2], "v3"], [v[1], "v2"], [v[0], "v1"]]);
    let places = |seen: &Value| -> Value { seen["envs"][0]["versions"].as_array().unwrap().iter().map(|x| json!([x["ns"], x["change"]["intent"]])).collect() };
    let shown = async || places(&api(&svc.url, &token, "GET", "/v1/deploy/envs?env=prod", None).await.1);
    assert_eq!(shown().await, order);
    let v4_entries = envs.get("prod").await.unwrap().unwrap().0.entries;
    assert_eq!(envs.forward_version("prod", None).await.unwrap_err().message(), "prod was not rolled back, so there is no version to go forward to");

    // Two versions back in one step, by the short hash commands print. The default rule lets anyone.
    let back = envs.rollback("prod", Some(&short_hash(&v[1])), "agent:claude", None).await.unwrap();
    assert_eq!((back.ns.as_ref(), &back.history, &back.rolled_back), (Some(&v[1]), &v[..1].to_vec(), &v[2..].to_vec()));
    assert_eq!(back.approvals.as_ref().map(Vec::len), Some(1), "v2's approval came back with it");
    let (_, seen) = api(&svc.url, &token, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!(seen["envs"][0]["rolledBack"], json!([v[3], v[2]]), "the one left last comes first: {seen}");
    assert_eq!(places(&seen), order);

    // Versions it can't go back to, and why.
    let e = envs.rollback("prod", Some(&v[3]), "agent:claude", None).await.unwrap_err();
    assert!(e.message().contains("shadow forward prod --to"), "{}", e.message());
    let e = envs.rollback("prod", Some("#0123456789"), "agent:claude", None).await.unwrap_err();
    assert!(e.message().contains("not in prod's rollback window"), "{}", e.message());
    assert!(envs.forward_version("prod", Some(&v[0])).await.is_err());

    // Forward to the latest: a promote, which waits for a human here.
    let next = envs.forward_version("prod", None).await.unwrap();
    assert_eq!(next, v[3]);
    let (id, _) = pending(envs.promote("prod", &next, "agent:claude", PromoteOptions::default()).await);
    approve(&svc, &agent, &mut pk, &id).await;
    let forward = envs.promote("prod", &next, "agent:claude", PromoteOptions::default()).await.unwrap().record;
    assert_eq!((forward.ns.as_ref(), &forward.entries), (Some(&v[3]), &v4_entries));
    // v3, which it skipped, can still be gone to; v2 is back in the rollback window.
    assert_eq!((&forward.history, &forward.rolled_back), (&v[..2].to_vec(), &vec![v[2].clone()]));
    assert_eq!(shown().await, order, "v3 was skipped, and keeps its place");

    // One at a time, back and forward undo each other: the version left last is the next forward.
    for want in [&v[1], &v[0]] {
        assert_eq!(envs.rollback("prod", None, "agent:claude", None).await.unwrap().ns.as_ref(), Some(want));
        assert_eq!(shown().await, order);
    }
    let end = envs.get("prod").await.unwrap().unwrap().0;
    assert_eq!((&end.history, &end.rolled_back), (&vec![], &vec![v[2].clone(), v[3].clone(), v[1].clone()]));

    // A record can't offer people a version the environment never served.
    let o = agent.get("refs/env/prod").await.unwrap().unwrap();
    let cur: EnvRecord = serde_json::from_str(&o.body).unwrap();
    let mut forged = cur.clone();
    forged.seq += 1;
    forged.prev = Some(record_hash(&cur));
    forged.rolled_back.push(format!("sh2_{}", "0".repeat(64)));
    forged.signer = "agent:claude".into();
    forged.hub = None;
    let signer = envs.keys.ensure("agent:claude").await.unwrap();
    forged.key_id = Some(signer.key_id.clone());
    forged.sig = Value::Null;
    forged.sig = signer.sign(&signed_bytes(&forged.unsigned()), NS_RECORD).unwrap().to_value();
    let forged = serde_json::to_string(&forged).unwrap();
    let e = common::own_side(&dir).put_if_match("refs/env/prod", &forged, Some(&o.etag)).await.unwrap_err().to_string();
    assert!(e.contains("which it did not serve"), "{e}");
    svc.close().await;
}
