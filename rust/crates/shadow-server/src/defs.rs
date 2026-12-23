//! Definitions for a server: the ones already loaded are read without waiting; a
//! missing one is fetched from the store, and inside an evaluation coroutine that
//! fetch suspends only the request that needs it.

use shadow_codebase::Codebase;
use shadow_codebase::places::Told;
use shadow_core::ast::Def;
use shadow_core::trace::Trace;
use shadow_deploy::env::behind;
use shadow_deploy::records::Entries;
use shadow_lang::print::Names;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Defs, Error};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// How long a run that failed waits for the store to learn where in the code it was.
const PLACES_WAIT: Duration = Duration::from_secs(2);
/// Of so many failures it is kept where they were.
const PLACES_KEPT: usize = 64;

/// The version that failed, and [`Trace::key`].
type Failure = (String, Vec<(usize, usize, usize)>);
/// Where that was, with its trace, whose definitions stay in memory with it.
type Known = (Box<Trace>, Arc<Vec<Told>>);

struct Inner {
    /// The code store, for work that needs no lock on the codebase (`shape_tags`).
    store: Arc<dyn shadow_store::ObjectStore>,
    /// The codebase is only touched by one fetch at a time; it is never locked while evaluating.
    cb: tokio::sync::Mutex<Codebase>,
    loaded: RwLock<HashMap<String, Arc<Def>>>,
    /// Where runs failed lately: when every request meets the same error, only the first looks for
    /// it in the code.
    failed: Mutex<HashMap<Failure, Known>>,
}

#[derive(Clone)]
pub struct ServerDefs(Arc<Inner>);

impl ServerDefs {
    pub fn new(cb: Codebase) -> ServerDefs {
        let loaded = cb.defs_snapshot();
        ServerDefs(Arc::new(Inner { store: cb.store.clone(), cb: tokio::sync::Mutex::new(cb), loaded: RwLock::new(loaded), failed: Mutex::default() }))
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

    /// Where in the code of the version `ns` a run failed with `e`, from there outwards
    /// ([`Codebase::places`]). Nothing if the store doesn't say in time what is in the version.
    pub fn places(&self, ns: &str, e: &Error) -> impl Future<Output = Arc<Vec<Told>>> + use<> {
        let (me, ns, trace) = (self.clone(), ns.to_string(), e.trace.clone());
        async move {
            let Some(trace) = trace else { return Arc::default() };
            let key = (ns, trace.key());
            if let Some((_, told)) = me.0.failed.lock().unwrap().get(&key) {
                return told.clone();
            }
            let look = async {
                let mut cb = me.0.cb.lock().await;
                let names = cb.get_ns(&key.0).await.ok()?;
                // Without them, a library's code is taken for the app's.
                let _ = cb.load_pins(&names).await;
                Some(Arc::new(cb.places(&names, &trace, None)))
            };
            let Ok(Some(told)) = tokio::time::timeout(PLACES_WAIT, look).await else { return Arc::default() };
            let mut failed = me.0.failed.lock().unwrap();
            if failed.len() >= PLACES_KEPT {
                failed.clear();
            }
            failed.insert(key, (trace, told.clone()));
            told
        }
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
