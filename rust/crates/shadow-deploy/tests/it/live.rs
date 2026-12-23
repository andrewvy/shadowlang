//! Environments of a program that starts empty, for tests that promote it to `live`.

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::look::Look;
use shadow_deploy::records::Evidence;
use shadow_deploy::{Keyring, brings};
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Live {
    pub envs: Environments,
    pub store: Arc<dyn ObjectStore>,
    keys: PathBuf,
}

/// What people read of this evidence.
pub fn shown(e: &Evidence) -> String {
    brings::checked(&Look::default(), e, None)
}

impl Drop for Live {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.keys);
    }
}

impl Live {
    /// An environment called `live` with these routes. It grants everything that they ask for here.
    pub async fn new(routes: &[(&str, &str)]) -> Live {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let keys = std::env::temp_dir().join(format!("shadow-live-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        let envs = Environments::new(cb, Keyring::new(&keys, store.clone()).unwrap(), EnvOptions::default());
        let mut live = Live { envs, store, keys };
        live.create("live", routes).await;
        live
    }

    /// The same environments, read from another store.
    pub fn on(&self, store: Arc<dyn ObjectStore>) -> Environments {
        Environments::new(Codebase::new(store.clone()), Keyring::new(&self.keys, store).unwrap(), EnvOptions::default())
    }

    pub async fn create(&mut self, env: &str, routes: &[(&str, &str)]) {
        let routes = routes.iter().map(|(r, f)| (r.to_string(), f.to_string())).collect();
        let grants = ["Db", "Net", "Jobs", "Declassify"].map(String::from).to_vec();
        self.envs.create(env, Some(routes), Some(grants), None, "agent:a").await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    }

    /// Edit `main`, and say what no longer checks because of it.
    pub async fn edit(&mut self, source: &str) -> Vec<String> {
        self.write(Some(source), &[]).await
    }

    /// Save code as an earlier version left it.
    pub async fn saved_before(&mut self, source: &str) {
        self.request(EditRequest { source: Some(source.into()), saved_before: true, ..Default::default() }).await;
    }

    pub async fn rename(&mut self, renames: &[(&str, &str)]) {
        self.write(None, renames).await;
    }

    pub async fn delete(&mut self, names: &[&str]) {
        let deletes = names.iter().map(|n| n.to_string()).collect();
        self.request(EditRequest { deletes, ..Default::default() }).await;
    }

    async fn write(&mut self, source: Option<&str>, renames: &[(&str, &str)]) -> Vec<String> {
        let renames = renames.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        self.request(EditRequest { source: source.map(String::from), renames, ..Default::default() }).await
    }

    async fn request(&mut self, req: EditRequest) -> Vec<String> {
        let req = EditRequest { author: "agent:a".into(), intent: "x".into(), ..req };
        let r = self.envs.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
        r.todos.into_iter().map(|t| t.name).collect()
    }

    /// The evidence of promoting `main` to `live`.
    pub async fn promote(&mut self) -> Evidence {
        let ns = self.envs.cb.ns_hash_of("main").await.unwrap();
        self.envs.promote("live", &ns, "agent:a", PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json())).evidence
    }

    /// The evidence of rolling `live` back to the version before.
    pub async fn roll_back(&mut self) -> Evidence {
        let r = self.envs.rollback("live", None, "agent:a", None).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
        let kept = self.store.get(&format!("evidence/{}", r.evidence.unwrap())).await.unwrap().unwrap();
        serde_json::from_str(&kept.body).unwrap()
    }

    /// The evidence that `main` would be promoted to this environment with.
    pub async fn evidence(&mut self, env: &str) -> Evidence {
        let ns = self.envs.cb.ns_hash_of("main").await.unwrap();
        self.envs.evaluate(env, &ns, &PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json())).0
    }

    /// What keeps `main` from being promoted.
    pub async fn blocked(&mut self, env: &str) -> Vec<String> {
        self.evidence(env).await.blocked
    }
}
