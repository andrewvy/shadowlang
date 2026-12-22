//! A store that a newer version of Shadowlang wrote to. What this version can't read in full it
//! refuses (S0612) and says that it is the one to update: the object is what its key names, so
//! nothing is damaged.

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest, Shelf};
use shadow_core::hash_of;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const SRC: &str = r#"
type Note = { text: Text, way: Ordering }
fn calls(): Int { Text.length("a") }
fn reads(o: Ordering): Int { 1 }
fn parses(j: Json): Int { 1 }
fn shows<a: Encode>(x: a): Json { Encode.encode(x) }
fn saves(): Unit / {Db} { Db.put("k", "v") }
fn given(f: fn() -> Unit / {Db}): Int { 1 }
fn handles(): Unit / {Db} { handle saves() with Db { put(k, v) => resume(()) } }
"#;

struct Fx {
    store: Arc<dyn ObjectStore>,
    cb: Codebase,
    /// The patch of the edit that wrote `SRC`.
    patch: String,
}

impl Fx {
    async fn new() -> Fx {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        let req = EditRequest { source: Some(SRC.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        let patch = cb.edit("main", &req).await.unwrap_or_else(|e| panic!("{}", e.to_json())).patch.unwrap();
        Fx { store, cb, patch }
    }

    async fn read(&self, key: &str) -> Value {
        serde_json::from_str(&self.store.get(key).await.unwrap().unwrap().body).unwrap()
    }

    /// Store this as something else wrote it.
    async fn put(&self, key: &str, v: &Value) {
        let cur = self.store.get(key).await.unwrap().map(|o| o.etag);
        self.store.put_if_match(key, &v.to_string(), cur.as_deref()).await.unwrap().unwrap();
    }

    /// The definition of `name` with a part of its JSON replaced: its key, and its body.
    async fn rewritten(&mut self, name: &str, from: &str, to: &str) -> (String, String) {
        let h = self.cb.ns_hash_of("main").await.unwrap();
        let h = self.cb.get_ns(&h).await.unwrap()[name].clone();
        let body = self.read(&format!("defs/{h}")).await.to_string();
        assert!(body.contains(from), "{name} has no {from}: {body}");
        let body = body.replace(from, to);
        (shadow_core::def_key(&serde_json::from_str(&body).unwrap()).unwrap(), body)
    }

    /// Another process that uses this store.
    fn reader(&self) -> Codebase {
        Codebase::new(self.store.clone())
    }
}

fn says<T>(r: Result<T, Box<shadow_core::error::ShadowError>>, what: &str) {
    let e = r.err().unwrap_or_else(|| panic!("was read: {what}")).to_json();
    let text = e["message"].as_str().unwrap();
    assert!(text.contains(&format!("{what} this version of Shadowlang (")) && text.ends_with(") doesn't know"), "wants {what}\ngot {text}");
    assert_eq!((e["code"].as_str(), shadow_lang::diagnostics::classify(&e).as_str()), (Some("newer"), "S0612"));
}

#[tokio::test]
async fn code_that_uses_what_this_version_lacks_is_refused_by_name() {
    let mut fx = Fx::new().await;
    for (name, from, to, what) in [
        ("calls", r#""Text.length""#, r#""Text.later""#, "uses `Text.later`, which"),
        ("reads", r#""Ordering""#, r#""Later""#, "uses `Later`, which"),
        ("Note", r#""Ordering""#, r#""Later""#, "uses `Later`, which"),
        ("shows", r#""Encode""#, r#""Later""#, "uses `Later`, which"),
        ("saves", r#"["Db"]"#, r#"["Later<x>"]"#, "uses `Later`, which"),
        ("given", r#"["Db"]"#, r#"["Later"]"#, "uses `Later`, which"),
        ("handles", r#""eff":"Db""#, r#""eff":"Later""#, "uses `Later`, which"),
        // A kind of expression, one of the types that are no definitions, a part of a type, and
        // what the older version can't even hash.
        ("calls", r#""k":"lit""#, r#""k":"later""#, "is stored in a form that"),
        ("parses", r#""Json""#, r#""Later""#, "is stored in a form that"),
        ("Note", r#""kind":"type""#, r#""kind":"type","later":1"#, "is stored in a form that"),
        ("calls", r#""v":1"#, r#""v":2"#, "is stored in a form that"),
        ("calls", r#""kind":"fn""#, r#""kind":"later""#, "is stored in a form that"),
    ] {
        let (key, body) = fx.rewritten(name, from, to).await;
        let at = format!("defs/{key}");
        let reader = || {
            let store = MemoryStore::new();
            let (at, body) = (at.clone(), body.clone());
            async move {
                store.put_if_absent(&at, &body).await.unwrap();
                Codebase::new(Arc::new(store))
            }
        };
        says(reader().await.get_def(&key).await, what);
        says(reader().await.preload([&key]).await, what);
        says(Shelf::default().put_code(&[(at.clone(), body.clone())]), what);
    }
}

/// Before 1.0 some built-ins were taken away. The history that has them can still be read.
#[tokio::test]
async fn code_that_uses_what_went_away_is_not_called_newer() {
    let mut fx = Fx::new().await;
    for (name, from, to) in
        [("calls", r#""Text.length""#, r#""Payments.charge""#), ("saves", r#"["Db"]"#, r#"["Email"]"#), ("reads", r#""Ordering""#, r#""Passkey""#)]
    {
        let (key, body) = fx.rewritten(name, from, to).await;
        fx.store.put_if_absent(&format!("defs/{key}"), &body).await.unwrap();
        fx.reader().get_def(&key).await.unwrap_or_else(|e| panic!("{to}: {}", e.text));
    }
}

#[tokio::test]
async fn what_is_damaged_is_not_called_newer() {
    let mut fx = Fx::new().await;
    let (key, _) = fx.rewritten("calls", r#""Text.length""#, r#""Text.later""#).await;
    let (_, other) = fx.rewritten("calls", r#""Text.length""#, r#""Text.sooner""#).await;
    fx.store.put_if_absent(&format!("defs/{key}"), &other).await.unwrap();
    let e = fx.reader().get_def(&key).await.unwrap_err();
    assert_eq!(e.code, "integrity");
    assert!(e.text.contains("does not hash to its key"), "{}", e.text);
}

#[tokio::test]
async fn a_kind_of_hash_from_later_is_refused() {
    let fx = Fx::new().await;
    let h = format!("sh9_{}", "0".repeat(64));
    fx.store.put_if_absent(&format!("defs/{h}"), r#"{"v":1,"def":{}}"#).await.unwrap();
    fx.store.put_if_absent(&format!("ns/{h}"), r#"{"v":1,"names":{}}"#).await.unwrap();
    says(fx.reader().get_def(&h).await, "has a kind of hash that");
    says(fx.reader().get_ns(&h).await, "has a kind of hash that");
}

#[tokio::test]
async fn a_change_that_does_something_unknown_is_not_merged() {
    let fx = Fx::new().await;
    let id = fx.cb.change_id(&fx.patch).await.unwrap();
    let record = fx.read(&format!("patches/{id}")).await;
    let mut kind = record.clone();
    kind["moves"][0]["op"] = json!("later");
    let mut part = record.clone();
    part["later"] = json!({});
    let mut form = record.clone();
    form["v"] = json!(2);
    for (v, what) in [(kind, "has a part that"), (part, "has a part that"), (form, "is in a form that")] {
        let id = hash_of(&v);
        fx.put(&format!("patches/{id}"), &v).await;
        says(fx.reader().get_change(&id).await, what);
    }
    let mut patch = fx.read(&format!("patches/{}", fx.patch)).await;
    patch["v"] = json!(2);
    let id = hash_of(&patch);
    fx.put(&format!("patches/{id}"), &patch).await;
    says(fx.reader().get_patch(&id).await, "is in a form that");
}

#[tokio::test]
async fn a_branch_or_its_docs_in_a_later_form_are_refused() {
    let fx = Fx::new().await;
    let mut branch = fx.read("refs/ns/main").await;
    branch["v"] = json!(2);
    fx.put("refs/ns/main", &branch).await;
    says(fx.reader().get_branch("main").await, "branch 'main' is in a form that");

    let docs = json!({ "v": 2, "names": {} });
    let map = hash_of(&docs);
    fx.put(&format!("docmaps/{map}"), &docs).await;
    says(fx.reader().get_doc_map(&map).await, "is in a form that");
    fx.put("refs/docs/main", &json!({ "v": 2, "map": map, "seq": 0 })).await;
    says(fx.reader().docs_ptr("main").await, "is in a form that");
}
