//! Check that a store gives what Shadowlang relies on: create-only writes, compare-and-swap that
//! refuses a stale tag, no lost updates under concurrent writers, and listing.
//! Works under a fresh scratch prefix and deletes what it wrote.

use crate::ObjectStore;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckStep {
    pub step: String,
    pub ok: bool,
    pub detail: Option<String>,
}

type StepResult = Result<(), String>;

async fn create_only(store: &dyn ObjectStore, base: &str) -> StepResult {
    let k = format!("{base}once");
    let e = |e: crate::StoreError| e.to_string();
    if !store.put_if_absent(&k, "first").await.map_err(e)? {
        return Err("the first create-only write was refused".into());
    }
    if store.put_if_absent(&k, "second").await.map_err(e)? {
        return Err("a second create-only write to the same key was accepted (If-None-Match: * is ignored)".into());
    }
    match store.get(&k).await.map_err(e)? {
        Some(o) if o.body == "first" => Ok(()),
        o => Err(format!("read back {:?} instead of \"first\"", o.map(|o| o.body))),
    }
}

async fn cas(store: &dyn ObjectStore, base: &str) -> StepResult {
    let k = format!("{base}cas");
    let e = |e: crate::StoreError| e.to_string();
    let Some(t1) = store.put_if_match(&k, "v1", None).await.map_err(e)? else {
        return Err("creating with compare-and-swap failed".into());
    };
    if store.put_if_match(&k, "again", None).await.map_err(e)?.is_some() {
        return Err("a create-only compare-and-swap overwrote an existing key".into());
    }
    let Some(t2) = store.put_if_match(&k, "v2", Some(&t1)).await.map_err(e)? else {
        return Err("compare-and-swap with the current tag failed".into());
    };
    if store.put_if_match(&k, "v3", Some(&t1)).await.map_err(e)?.is_some() {
        return Err("compare-and-swap with a stale tag was accepted (If-Match is ignored)".into());
    }
    match store.get(&k).await.map_err(e)? {
        Some(o) if o.body == "v2" && o.etag == t2 => Ok(()),
        Some(o) if o.body == "v2" => Err(format!("the tag a read returns ({}) differs from the one the write returned ({t2})", o.etag)),
        o => Err(format!("read back {:?} instead of \"v2\"", o.map(|o| o.body))),
    }
}

async fn counter(store: &dyn ObjectStore, base: &str, writers: usize) -> StepResult {
    let k = format!("{base}counter");
    let one = || async {
        for _ in 0..200 {
            let cur = store.get(&k).await.map_err(|e| e.to_string())?;
            let n: u64 = cur.as_ref().and_then(|c| c.body.parse().ok()).unwrap_or(0);
            let tag = cur.as_ref().map(|c| c.etag.as_str());
            if store.put_if_match(&k, &(n + 1).to_string(), tag).await.map_err(|e| e.to_string())?.is_some() {
                return Ok(());
            }
        }
        Err::<(), String>("a writer gave up after 200 conflicts".into())
    };
    let results = futures::future::join_all((0..writers).map(|_| one())).await;
    results.into_iter().collect::<Result<Vec<()>, String>>()?;
    let v: u64 = store.get(&k).await.map_err(|e| e.to_string())?.and_then(|o| o.body.parse().ok()).unwrap_or(0);
    if v == writers as u64 { Ok(()) } else { Err(format!("counter is {v}, expected {writers}: an update was lost")) }
}

async fn listing(store: &dyn ObjectStore, base: &str) -> StepResult {
    let keys = store.list(base).await.map_err(|e| e.to_string())?;
    let want = ["cas", "counter", "once"].map(|s| format!("{base}{s}"));
    if want.iter().all(|k| keys.contains(k)) { Ok(()) } else { Err(format!("listed {} keys: {}", keys.len(), keys.join(", "))) }
}

async fn delete_all(store: &dyn ObjectStore, base: &str) -> StepResult {
    for k in store.list(base).await.map_err(|e| e.to_string())? {
        store.delete(&k).await.map_err(|e| e.to_string())?;
    }
    let left = store.list(base).await.map_err(|e| e.to_string())?;
    if left.is_empty() { Ok(()) } else { Err(format!("{} keys left after deleting", left.len())) }
}

pub async fn check_store(store: &dyn ObjectStore, writers: usize, can_delete: bool) -> Vec<CheckStep> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let base = format!("_shadow-check/{:x}-{:06x}/", now.as_millis(), now.subsec_nanos() & 0xff_ffff);
    let mut out = Vec::new();
    let mut push = |name: String, r: StepResult| out.push(CheckStep { step: name, ok: r.is_ok(), detail: r.err() });
    push("create-only write lands once".into(), create_only(store, &base).await);
    push("compare-and-swap refuses a stale tag".into(), cas(store, &base).await);
    push(format!("{writers} concurrent writers lose no update"), counter(store, &base, writers).await);
    push("listing sees every key".into(), listing(store, &base).await);
    if can_delete {
        push("delete".into(), delete_all(store, &base).await);
    }
    out
}
