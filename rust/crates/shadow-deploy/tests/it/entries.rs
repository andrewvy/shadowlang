//! What a route or a schedule may point at.

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

#[tokio::test]
async fn a_route_needs_a_function() {
    let dir = std::env::temp_dir().join(format!("shadow-entries-{}", std::process::id()));
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let source = "type Visit = { at: Int }
table visits: Table<Text, Visit>
test saves { Table.put(visits, \"a\", Visit { at: 1 }); true }
fn hello(): Text { \"hello\" }";
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let ns = cb.ns_hash_of("main").await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(&dir, store).unwrap(), EnvOptions::default());
    for (i, (route, name, says)) in [
        ("GET /", "saves", Some(("S0408", "which is a test; routes need a function"))),
        ("SCHEDULE tick every 1 minute", "saves", Some(("S0408", "which is a test; routes need a function"))),
        ("GET /", "visits", Some(("S0307", "which is a table; routes need a function"))),
        ("GET /", "Visit", Some(("S0307", "which is a type; routes need a function"))),
        ("GET /", "hello", None),
    ]
    .into_iter()
    .enumerate()
    {
        let env = format!("e{i}");
        envs.create(&env, Some([(route.to_string(), name.to_string())].into_iter().collect()), None, None, "agent:a").await.unwrap();
        let got = envs.evaluate(&env, &ns, &PromoteOptions::default()).await.map(|_| ()).map_err(|e| e.to_json());
        match says {
            None => assert!(got.is_ok(), "{got:?}"),
            Some((id, why)) => {
                let e = got.unwrap_err();
                assert_eq!((e["id"].as_str(), e["message"].as_str()), (Some(id), Some(format!("route {route} points at '{name}', {why}").as_str())));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
