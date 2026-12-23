//! The environment corpus (rust/corpus/envs.json, frozen): stores written
//! while promoting, configuring and rolling back, relaxed and strict.

use async_trait::async_trait;
use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_core::StoredObject;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::{evidence_core, record_hash};
use shadow_store::{MemoryStore, ObjectStore, StoreInfo};
use std::sync::Arc;

fn corpus() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/envs.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("rust/corpus/envs.json (a frozen fixture, see rust/corpus/README.md)")).unwrap()
}

/// A memory store that says it is guarded, as a Hub does, so strict environments can be changed in tests.
struct Guarded(MemoryStore);

#[async_trait]
impl ObjectStore for Guarded {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        self.0.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.0.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.0.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.0.list(prefix).await
    }
    async fn describe(&self) -> shadow_store::Result<StoreInfo> {
        Ok(StoreInfo { guarded: true, ..Default::default() })
    }
}

async fn world(w: &Value) -> (Environments, Arc<Guarded>, tempdir::Dir) {
    let mem = MemoryStore::new();
    for (k, v) in w["objects"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    for (k, v) in sql_states(w["objects"].as_object().unwrap()) {
        mem.put_if_absent(&k, &v).await.unwrap();
    }
    let store = Arc::new(Guarded(mem));
    let cb = Codebase::new(store.clone());
    let dir = tempdir::Dir::new();
    let keys = Keyring::new(dir.path(), store.clone()).unwrap();
    let opts = EnvOptions { trust_root: w["trustRoot"].as_str().map(str::to_string), ..Default::default() };
    (Environments::new(cb, keys, opts), store, dir)
}

/// The fixtures were recorded when tables were rows in the store (`data/<env>/t/<table>/<key>`,
/// `{"k", "h", "v"}`, and migration edges under `data/<env>/tmeta/<table>/edge/`). Tables live in a
/// SQL database now, whose engine reports what it holds in `data/<env>/sql/state`: the same
/// facts, written here from those rows (each table holds its live rows' shape).
fn sql_states(objects: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    use std::collections::BTreeMap;
    let mut tables: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut edges: BTreeMap<String, BTreeMap<String, Vec<Value>>> = BTreeMap::new();
    for (k, v) in objects {
        let parts: Vec<&str> = k.split('/').collect();
        let body = v.as_str().unwrap_or_default();
        match parts.as_slice() {
            ["data", env, "t", table, key] if body != "\u{0}" => {
                let Ok(row) = serde_json::from_str::<Value>(body) else { continue };
                let kind = if key.starts_with('i') { "Int" } else { "Text" };
                tables.entry(env.to_string()).or_default().insert(table.to_string(), json!({ "shape": row["h"], "key": kind }));
            }
            ["data", env, "tmeta", table, "edge", name] => {
                let Some((from, to)) = name.split_once('.') else { continue };
                let f = serde_json::from_str::<Value>(body).ok().and_then(|j| j["fn"].as_str().map(str::to_string)).unwrap_or_default();
                edges.entry(env.to_string()).or_default().entry(table.to_string()).or_default().push(json!({ "from": from, "to": to, "fn": f }));
            }
            _ => {}
        }
    }
    tables
        .into_iter()
        .map(|(env, t)| {
            let e = edges.remove(&env).unwrap_or_default();
            (format!("data/{env}/sql/state"), json!({ "engine": "sqlite", "tables": t, "edges": e }).to_string())
        })
        .collect()
}

mod tempdir {
    pub struct Dir(std::path::PathBuf);
    impl Dir {
        pub fn new() -> Dir {
            let p = std::env::temp_dir().join(format!("shadow-envs-{}-{}", std::process::id(), rand()));
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    // A counter as well as the clock: Windows' clock ticks every 100 ns, so two tests starting
    // together got the same folder, and the first to finish deleted the other's keys.
    fn rand() -> String {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        format!("{t}-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// serde writes whole floats as 1.0; JavaScript writes 1.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.is_f64() && n.as_f64().unwrap().fract() == 0.0 => json!(n.as_f64().unwrap() as i64),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        x => x.clone(),
    }
}

/// What the corpus says of a migration that is missing, and what that says now that fields
/// with a default need none: first what is wrong, and after a full stop the ways out.
const MISSING: &str = "written as an earlier Todo (#b7faa7078c), and no migration leads from them to Todo (#28f330e021); name the old shape (`shadow rename #b7faa7078c TodoV1`), write `up` and `down` functions between TodoV1 and Todo, and declare";
const MISSING_NOW: &str = "written as an earlier Todo, and no migration leads from them to the new Todo. With `#[default(0)]` before `due` (or as an `Option`), the rows need none; otherwise name the earlier type (`shadow rename '#b7faa7078c' TodoV1`), write functions from TodoV1 to Todo and back, and declare";

#[tokio::test(flavor = "multi_thread")]
async fn records_and_evidence_match() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    for w in c["worlds"].as_array().unwrap() {
        let name = w["name"].as_str().unwrap();
        let (mut envs, _store, _dir) = world(w).await;
        for (env, want) in w["records"].as_object().unwrap() {
            let (rec, _) = envs.get(env).await.unwrap_or_else(|e| panic!("{name}: get {env}: {}", e.message())).unwrap();
            assert_eq!(norm(&rec.to_value()), norm(want), "{name}: record {env} reads back the same");
        }
        for e in w["evaluations"].as_array().unwrap() {
            let what = format!("{name}: {}", e["name"]);
            let opts = PromoteOptions { one_way: e["oneWay"].as_bool().unwrap_or(false), ..Default::default() };
            let r = envs.evaluate(e["env"].as_str().unwrap(), e["ns"].as_str().unwrap(), &opts).await;
            if let Some(err) = e.get("error") {
                assert_eq!(json!(r.err().map(|x| x.message())), err["message"], "{what}");
                continue;
            }
            let (ev, ..) = r.unwrap_or_else(|x| panic!("{what}: {}", x.message()));
            let blocked: Vec<_> =
                e["blocked"].as_array().unwrap().iter().map(|b| b.as_str().unwrap().replace(MISSING, MISSING_NOW).replace("1 hole(s) ", "1 hole ")).collect();
            assert_eq!(ev.blocked, blocked, "{what}: blocked");
            assert_eq!(norm(&evidence_core(&ev)), norm(&e["core"]), "{what}: evidence core");
            assert_eq!(norm(&json!(ev.approval)), norm(&e["approval"]), "{what}: approval");
            // Which fields are new or have another type is told since the corpus was written.
            let mut tables = json!(ev.tables);
            for t in tables.as_array_mut().into_iter().flatten() {
                t.as_object_mut().unwrap().retain(|k, _| !["adds", "changes"].contains(&k.as_str()));
            }
            assert_eq!(norm(&tables), norm(&e["tables"]), "{what}: tables");
        }
        for p in w["pending"].as_array().unwrap() {
            let (env, id) = (p["env"].as_str().unwrap(), p["id"].as_str().unwrap());
            let review = envs.review(env, id).await.unwrap_or_else(|x| panic!("{name}: review {id}: {}", x.message()));
            assert_eq!(review.core, p["core"].as_str().unwrap(), "{name}: rebuilt evidence for {id}");
            assert!(review.matches, "{name}: {id} matches");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn strict_promote_waits_with_the_same_request() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    let w = c["worlds"].as_array().unwrap().iter().find(|w| w["name"] == "strict").unwrap();
    let (mut envs, store, _dir) = world(w).await;
    let p = &w["pending"][0];
    let req: Value = serde_json::from_str(&store.get(&format!("pending/prod/{}", p["id"].as_str().unwrap())).await.unwrap().unwrap().body).unwrap();
    let r = envs.promote("prod", req["ns"].as_str().unwrap(), "agent:a", PromoteOptions::default()).await;
    let e = r.err().expect("a strict environment waits for a human");
    assert_eq!(e.code, "pending");
    assert_eq!(e.message(), p["error"].as_str().unwrap());
    let w3 = &w["pending"][1];
    // The corpus widened to Email, which is no longer built in (email is a library on Http.send).
    // Net can't be undone either, so it gets the same answer, under its own request id.
    let r = envs.configure("prod", None, Some(vec!["Db".into(), "Log".into(), "Net".into()]), None, "agent:a", None).await;
    let ids = regex::Regex::new("req_[0-9a-f]+").unwrap();
    let want = ids.replace_all(&w3["error"].as_str().unwrap().replace("+Email", "+Net"), "req_*").to_string();
    assert_eq!(r.err().map(|e| ids.replace_all(&e.message(), "req_*").to_string()), Some(want));
}

#[tokio::test(flavor = "multi_thread")]
async fn relaxed_changes_written_by_rust_read_back() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    let w = c["worlds"].as_array().unwrap().iter().find(|w| w["name"] == "relaxed").unwrap();
    let (mut envs, _store, _dir) = world(w).await;
    let (dev, _) = envs.get("dev").await.unwrap().unwrap();
    let (tbl, _) = envs.get("tbl").await.unwrap().unwrap();
    let ns = tbl.ns.clone().unwrap();
    assert_ne!(dev.ns.as_deref(), Some(ns.as_str()));
    let before = record_hash(&dev);
    let p = envs.promote("dev", &ns, "agent:rust", PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(p.record.prev.as_deref(), Some(before.as_str()));
    assert_eq!(p.record.seq, dev.seq + 1);
    let r = envs.rollback("dev", None, "agent:rust", None).await.unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(r.ns, dev.ns);
    let c2 = envs.configure("dev", None, Some(vec!["Db".into(), "Log".into()]), None, "agent:rust", None).await.unwrap();
    assert_eq!(c2.config.grants, vec!["Db", "Log"]);
    // The same again, in another order, is no change: it writes nothing, so approvals stay good.
    let same = envs.configure("dev", None, Some(vec!["Log".into(), "Db".into()]), None, "agent:b", None).await.unwrap();
    assert_eq!(record_hash(&same), record_hash(&c2));
    let same = envs.set_config("dev", serde_json::Map::from_iter([("settings".to_string(), serde_json::Value::Null)]), "agent:b", None).await.unwrap();
    assert_eq!(record_hash(&same), record_hash(&c2));
    // A fresh reader (no memory of what it saw) trusts every record Rust wrote.
    let (_again, _s, _d) = world(w).await;
    let mut fresh = Environments::new(Codebase::new(envs.cb.store.clone()), Keyring::new(_d.path(), envs.cb.store.clone()).unwrap(), EnvOptions::default());
    let (rec, _) = fresh.get("dev").await.unwrap_or_else(|e| panic!("{}", e.message())).unwrap();
    assert_eq!(rec.seq, dev.seq + 3);
    let created = envs.create("sandbox1", None, Some(vec!["Net".into()]), None, "agent:rust").await;
    assert!(created.err().is_some_and(|e| e.message().contains("sandboxes never hold irreversible effects")));
}
