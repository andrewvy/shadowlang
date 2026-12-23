//! Definitions for a server: the ones already loaded are read without waiting; a
//! missing one is fetched from the store, and inside an evaluation coroutine that
//! fetch suspends only the request that needs it.

use shadow_codebase::Codebase;
use shadow_core::ast::Def;
use shadow_deploy::env::behind;
use shadow_deploy::records::Entries;
use shadow_lang::print::Names;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Defs, Error};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

struct Inner {
    /// The code store, for work that needs no lock on the codebase (`shape_tags`).
    store: Arc<dyn shadow_store::ObjectStore>,
    /// The codebase is only touched by one fetch at a time; it is never locked while evaluating.
    cb: tokio::sync::Mutex<Codebase>,
    loaded: RwLock<HashMap<String, Arc<Def>>>,
}

#[derive(Clone)]
pub struct ServerDefs(Arc<Inner>);

impl ServerDefs {
    pub fn new(cb: Codebase) -> ServerDefs {
        let loaded = cb.defs_snapshot();
        ServerDefs(Arc::new(Inner { store: cb.store.clone(), cb: tokio::sync::Mutex::new(cb), loaded: RwLock::new(loaded) }))
    }

    fn take_loaded(&self, cb: &Codebase) {
        let snap = cb.defs_snapshot();
        let mut l = self.0.loaded.write().unwrap();
        if snap.len() != l.len() {
            *l = snap;
        }
    }

    /// A definition by hash, fetching it if needed.
    pub async fn fetch(&self, h: &str) -> Result<Arc<Def>, Error> {
        if let Some(d) = self.0.loaded.read().unwrap().get(h) {
            return Ok(d.clone());
        }
        let mut cb = self.0.cb.lock().await;
        let r = cb.get_def(h).await;
        self.take_loaded(&cb);
        r
    }

    /// Load a version's code before requests run on it: its bundle, then whatever the bundle lacked.
    /// Returns whether a bundle was there.
    pub async fn warm(&self, entries: &[String]) -> Result<bool, Error> {
        let mut cb = self.0.cb.lock().await;
        let r = cb.load_bundle(entries.iter()).await;
        self.take_loaded(&cb);
        drop(cb);
        if shadow_runtime::compile::enabled() {
            self.compile_loaded();
        }
        r
    }

    /// The entry points of the version `ns`, and with them the tables that only a rule of a table
    /// names ([`Codebase::with_named_tables`]), under their hashes.
    pub async fn with_named_tables(&self, ns: &str, entries: &Entries) -> Result<Entries, Error> {
        let mut all = entries.clone();
        let has_rules = |d: &Arc<Def>| matches!(&**d, Def::Table(t) if !t.rules.is_empty());
        if self.0.loaded.read().unwrap().values().any(has_rules) {
            let mut cb = self.0.cb.lock().await;
            let names = cb.get_ns(ns).await?;
            let with = cb.with_named_tables(&names, entries.values().cloned().collect()).await?;
            self.take_loaded(&cb);
            all.extend(with.into_iter().skip(entries.len()).map(|h| (h.clone(), h)));
        }
        Ok(all)
    }

    /// Compile every loaded definition not compiled yet (docs/compiling.md, tier 1), so the
    /// first request on a version already runs compiled code. Definitions never change under a
    /// hash, so what an earlier version compiled is reused as it is.
    /// Returns how many loaded definitions have compiled code.
    pub fn compile_loaded(&self) -> usize {
        let loaded = self.0.loaded.read().unwrap();
        loaded.iter().filter(|(h, d)| shadow_runtime::compile::compile_def(h, d).is_some()).count()
    }

    /// The name in version `ns` of the function behind a route that is served by `h`.
    pub async fn name(&self, ns: &str, h: &str) -> Option<String> {
        let mut cb = self.0.cb.lock().await;
        let names = cb.get_ns(ns).await.ok()?;
        let d = cb.get_def(h).await.ok()?;
        let handler = behind(&cb, &d).map_or(h, |b| b.handler);
        cb.names(&names).term(handler)
    }

    /// What kind of file the asset is whose bytes hash to `sha`, if the loaded code declares one.
    pub fn asset_media(&self, sha: &str) -> Option<String> {
        self.0.loaded.read().unwrap().values().find_map(|d| match &**d {
            Def::Type(t) => t.asset.as_ref().filter(|a| a.sha256 == sha).map(|a| a.media.clone()),
            _ => None,
        })
    }

    /// The shas of every asset the loaded code declares.
    pub fn asset_shas(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .0
            .loaded
            .read()
            .unwrap()
            .values()
            .filter_map(|d| match &**d {
                Def::Type(t) => t.asset.as_ref().map(|a| a.sha256.clone()),
                _ => None,
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Write a bundle for these entries (for versions promoted before bundles existed).
    pub async fn put_bundle(&self, entries: &[String]) -> Result<bool, Error> {
        let mut cb = self.0.cb.lock().await;
        cb.put_bundle(entries.iter()).await
    }
}

impl Defs for ServerDefs {
    fn get(&self, h: &str) -> Result<Arc<Def>, Error> {
        if let Some(d) = self.0.loaded.read().unwrap().get(h) {
            return Ok(d.clone());
        }
        let me = self.clone();
        let h = h.to_string();
        co_await(async move { me.fetch(&h).await })
    }
    fn shape_tags(&self, t: &shadow_core::ast::Type) -> Vec<String> {
        if let Some(known) = shadow_codebase::rehash::known_shape_tags(t) {
            return known;
        }
        let (store, t) = (self.0.store.clone(), t.clone());
        co_await(async move { shadow_codebase::rehash::shape_tags(store, &t).await })
    }
}
