//! Tables that a library keeps in the environments of the apps that pin it.

use shadow_codebase::{Codebase, EditRequest, LibChange};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_libs::blessed::pin_source;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const ACCOUNTS: &str = r#"
table users: Table<Text, Text>
table visits: Table<Text, Int>
pub fn join(name: Text): Int / {Db<users>, Db<visits>} { Table.put(users, name, name); Table.count(users) + Table.count(visits) }
pub fn visit(): Int / {Db<visits>} { Table.put(visits, "home", 1); Table.count(visits) }
"#;

const APP: &str = r#"
fn joined(_req: Request): Int / {Db<accounts.*>} { accounts.join("ann") }
fn visited(_req: Request): Int / {Db<accounts.visits>} { accounts.visit() }
"#;

async fn promote(libs: &[&str], app: &str, routes: &[(&str, &str)], grants: &[&str]) -> Result<Vec<String>, String> {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    for lib in libs {
        pin_source(&mut cb, "main", "agent:a", lib, "1.0.0", ACCOUNTS, &[]).await.unwrap();
        // The next one's alias would be the same.
        if libs.len() > 1 {
            let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
            let alias = lib.split('/').next().unwrap();
            let libs = vec![LibChange { alias: "accounts".into(), def: None }, LibChange { alias: alias.into(), def: Some(ns["accounts"].clone()) }];
            cb.edit("main", &EditRequest { libs, author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = routes.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let grants = grants.iter().map(|g| g.to_string()).collect();
    envs.create("prod", Some(routes), Some(grants), None, "human:morgan").await.map_err(|e| e.to_string())?;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.map_err(|e| e.to_string())?;
    Ok(p.evidence.tables.iter().flatten().filter_map(|t| t["name"].as_str().map(str::to_string)).collect())
}

const ROUTES: &[(&str, &str)] = &[("GET /join", "joined"), ("GET /visit", "visited")];

#[tokio::test]
async fn an_environment_grants_a_librarys_tables_by_its_full_name() {
    let of = async |grants: &[&str]| promote(&["acme/accounts"], APP, ROUTES, grants).await;
    assert_eq!(of(&["Db<acme/accounts.*>"]).await.unwrap(), ["acme/accounts.users", "acme/accounts.visits"]);
    of(&["Db"]).await.unwrap();
    let e = of(&["Db<acme/accounts.visits>"]).await.unwrap_err();
    assert!(e.contains("GET /join needs Db<acme/accounts.*>, which prod does not grant") && !e.contains("GET /visit needs"), "{e}");
    for other in ["Db<accounts.visits>", "Db<other/accounts.*>", "Db<acme/accounts.users>", "Db<acme/accounts-old.*>"] {
        let e = of(&[other]).await.unwrap_err();
        assert!(e.contains("GET /visit needs Db<acme/accounts.visits>"), "{other}: {e}");
    }
    for bad in ["Db<*>", "Db<accounts.*>", "Db<acme/*>", "Db<acme/accounts>", "Db<acme/accounts.>", "Db<Acme/accounts.x>"] {
        let e = of(&[bad]).await.unwrap_err();
        assert!(e.contains("is not a grant"), "{bad}: {e}");
    }
}

/// Libraries of two owners have tables of their own, though they have one last name.
#[tokio::test]
async fn libraries_of_one_name_keep_their_tables_apart() {
    let app = "fn joined(_req: Request): Int / {Db<acme.*>, Db<other.*>} { acme.join(\"ann\") + other.join(\"bob\") }";
    let tables = promote(&["acme/accounts", "other/accounts"], app, &ROUTES[..1], &["Db"]).await.unwrap();
    assert_eq!(tables, ["acme/accounts.users", "acme/accounts.visits", "other/accounts.users", "other/accounts.visits"]);
}

#[tokio::test]
async fn two_tables_with_one_name_in_the_database_are_refused() {
    let app = "table acme_accounts_users: Table<Text, Int>\nfn joined(_req: Request): Int / {Db} { Table.put(acme_accounts_users, \"a\", 1); accounts.join(\"ann\") }";
    let e = promote(&["acme/accounts"], app, &ROUTES[..1], &["Db"]).await.unwrap_err();
    assert!(e.contains("tables accounts.users and acme_accounts_users would both be `acme_accounts_users` in the database"), "{e}");
}
