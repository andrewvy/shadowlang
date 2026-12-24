//! The Hub's store service offering packs (docs/storage.md, "Hub pack endpoints"): with
//! `packs` on it makes its bucket format 2 and takes code as packs, checked as single writes
//! would be; with or without it, clients never write the keys only it writes, and a store made
//! format 2 elsewhere is still read whole.

use crate::common::asking;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::hash::hash_of;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::http::HttpStore;
use shadow_store::pack::{builtin_dictionary, write_pack};
use shadow_store::packed::{FORMAT_KEY, INDEX_KEY, PackedStore, upgrade};
use shadow_store::packhost::Limits;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

const APP: &str = "fn hello(): Text { \"one\" }\ntest helloWorks { hello() == \"one\" }\n";
const APP2: &str = "fn hello(): Text { \"two\" }\nfn other(): Int { 2 }\ntest helloWorks { hello() == \"two\" }\n";

fn tmp() -> PathBuf {
    tempfile::tempdir().unwrap().keep()
}

fn quiet() -> Option<Log> {
    Some(Log::none())
}

async fn start(bucket: Arc<dyn ObjectStore>, dir: PathBuf, packs: bool, limits: Option<Limits>) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, objects: Some(bucket), packs, pack_limits: limits, log: quiet(), ..Default::default() }).await.unwrap()
}

/// A client as the CLI makes one: a PackedStore over the Hub's HTTP API.
fn client(s: &Served, token: &str) -> Arc<dyn ObjectStore> {
    Arc::new(PackedStore::new(Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())))
}

fn envs_on(store: Arc<dyn ObjectStore>) -> Environments {
    Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store).unwrap(), EnvOptions::default())
}

/// Those of a client of this Hub, which has it change them.
fn envs_at(s: &Served, token: &str) -> Environments {
    let (store, hub) = (client(s, token), Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap()));
    Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store).unwrap(), asking(&hub))
}

async fn edit(envs: &mut Environments, src: &str) {
    envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
}

/// Edit, and promote `prod` through the Hub (which runs the tests, reading the code it holds).
async fn edit_and_promote(envs: &mut Environments, src: &str) {
    edit(envs, src).await;
    if envs.get("prod").await.unwrap().is_none() {
        let routes = [("GET /".to_string(), "hello".to_string())].into_iter().collect();
        envs.create("prod", Some(routes), None, None, "agent:a").await.unwrap();
    }
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap();
}

/// What `hello` is in the branch `main` as a fresh client reads it.
async fn hello_of(store: Arc<dyn ObjectStore>) -> String {
    let mut cb = Codebase::new(store);
    let ns = cb.ns_hash_of("main").await.unwrap();
    let names = cb.get_ns(&ns).await.unwrap();
    let h = names.get("hello").expect("hello is named").clone();
    let d = cb.get_def(&h).await.unwrap();
    serde_json::to_string(&*d).unwrap()
}

async fn info(s: &Served, token: &str) -> Value {
    call("GET", format!("{}/v1/info", s.url), Some(token), None, &[]).await.json()
}

struct Res {
    status: u16,
    headers: reqwest::header::HeaderMap,
    bytes: Vec<u8>,
}

impl Res {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

async fn call(method: &str, url: String, token: Option<&str>, body: Option<Vec<u8>>, headers: &[(&str, &str)]) -> Res {
    let mut r = reqwest::Client::new().request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), url);
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    if let Some(b) = body {
        r = r.body(b);
    }
    let res = r.send().await.unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    Res { status, headers, bytes: res.bytes().await.unwrap().to_vec() }
}

fn patches(tag: &str, n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let v = json!({ "v": 1, "ops": [{ "op": "add", "name": format!("{tag}{i}") }] });
            (format!("patches/{}", hash_of(&v)), v.to_string())
        })
        .collect()
}

fn pack_of(items: &[(String, String)]) -> Vec<u8> {
    let objects: Vec<(String, Vec<u8>)> = items.iter().map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
    write_pack(&objects, Some(&builtin_dictionary())).unwrap()
}

fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hub_with_packs_takes_code_as_packs_and_serves_it_back() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = start(bucket.clone(), dir.clone(), true, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    // The bucket is format 2 from the start, and /v1/info says so.
    assert_eq!(bucket.get(FORMAT_KEY).await.unwrap().unwrap().body.trim(), "2");
    let packs = info(&s, &t).await["packs"].clone();
    assert_eq!(packs["v"], json!(1), "{packs}");
    assert!(packs["dicts"].as_array().unwrap().contains(&json!(builtin_dictionary().id)), "{packs}");

    let mut envs = envs_at(&s, &t);
    envs.cb.init().await.unwrap();
    edit_and_promote(&mut envs, APP).await;
    // The client sent its code as packs: the bucket holds packs, not loose definitions.
    assert!(bucket.list("defs/").await.unwrap().is_empty(), "{:?}", bucket.list("defs/").await.unwrap());
    let index: Value = serde_json::from_str(&bucket.get(INDEX_KEY).await.unwrap().unwrap().body).unwrap();
    let names: Vec<String> = index["packs"].as_object().unwrap().keys().cloned().collect();
    assert!(!names.is_empty(), "{index}");
    assert!(index["packs"].to_string().contains("defs/"), "{index}");

    // A fresh client reads it all back, and so does one that only knows the loose API.
    let fresh = hello_of(client(&s, &t)).await;
    assert!(fresh.contains("one"), "{fresh}");
    let plain: Arc<dyn ObjectStore> = Arc::new(HttpStore::new(&s.url, Some(t.clone()), true).unwrap());
    let ns = Codebase::new(plain.clone()).ns_hash_of("main").await.unwrap();
    assert!(plain.get(&format!("ns/{ns}")).await.unwrap().unwrap().body.contains("hello"));
    assert!(plain.list("defs/").await.unwrap().len() >= 2, "packed keys are listed");

    // The pack endpoints: the index (with its tag), a pack, the dictionary, byte for byte.
    let ix = call("GET", format!("{}/v1/packs/index", s.url), Some(&t), None, &[]).await;
    assert_eq!(ix.status, 200);
    let tag = ix.headers["etag"].to_str().unwrap().to_string();
    assert_eq!(call("GET", format!("{}/v1/packs/index", s.url), Some(&t), None, &[("if-none-match", &tag)]).await.status, 304);
    let p = call("GET", format!("{}/v1/packs/{}", s.url, names[0]), Some(&t), None, &[]).await;
    assert_eq!(p.status, 200);
    assert_eq!(p.headers["content-type"], "application/octet-stream");
    assert_eq!(p.bytes, bucket.get_bytes(&format!("packs/{}", names[0])).await.unwrap().unwrap());
    let d = call("GET", format!("{}/v1/dicts/{}", s.url, builtin_dictionary().id), Some(&t), None, &[]).await;
    assert_eq!(d.bytes, builtin_dictionary().bytes);
    assert_eq!(call("GET", format!("{}/v1/packs/nothing-like-a-name", s.url), Some(&t), None, &[]).await.status, 404);
    assert_eq!(call("GET", format!("{}/v1/packs/index", s.url), None, None, &[]).await.status, 401);

    // A second edit is one more pack; the Hub runs the new code's tests from its packs too.
    edit_and_promote(&mut envs, APP2).await;
    assert!(bucket.list("defs/").await.unwrap().is_empty());
    assert!(hello_of(client(&s, &t)).await.contains("two"));
    s.close().await;
}

/// An index with lists goes as it is to a client that reads those, and in full to one that asks as
/// builds from before the lists do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_index_with_lists_comes_as_a_client_reads_it() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    upgrade(bucket.clone()).await.unwrap();
    let items = patches("a", 700);
    PackedStore::new(bucket.clone()).with_lists(true).put_many(&items).await.unwrap();
    let s = start(bucket.clone(), dir.clone(), true, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();

    let ask = async |path: &str, seen: &str| call("GET", format!("{}/v1/packs/{path}", s.url), Some(&t), None, &[("if-none-match", seen)]).await;
    let (new, old) = (ask("index?v=2", "").await, ask("index", "").await);
    assert_eq!(new.bytes, bucket.get(INDEX_KEY).await.unwrap().unwrap().body.into_bytes());
    assert_eq!((new.json()["v"].clone(), new.json()["packs"].clone()), (json!(2), json!({})));
    let list = new.json()["lists"][0].as_str().unwrap().to_string();
    assert_eq!(ask(&list, "").await.bytes, bucket.get_bytes(&format!("packs/{list}")).await.unwrap().unwrap());
    let in_full = old.json();
    assert_eq!((in_full["v"].clone(), in_full.get("lists")), (json!(1), None));
    let keys: Vec<&Value> = in_full["packs"].as_object().unwrap().values().flat_map(|p| p["keys"].as_array().unwrap()).collect();
    assert!(keys.len() == 700 && items.iter().all(|(k, _)| keys.contains(&&json!(k))), "{} keys", keys.len());
    // Both have the tag that says whether it changed.
    let tag = old.headers["etag"].to_str().unwrap();
    assert_eq!(new.headers["etag"].to_str().unwrap(), tag);
    assert_eq!((ask("index?v=2", tag).await.status, ask("index", tag).await.status), (304, 304));

    // Code goes on as it does with an index that has none.
    let mut envs = envs_at(&s, &t);
    envs.cb.init().await.unwrap();
    edit_and_promote(&mut envs, APP).await;
    assert!(hello_of(client(&s, &t)).await.contains("one"));
    assert!(ask("index?v=2", "").await.json()["packs"].to_string().contains("defs/"));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_already_in_the_bucket_is_packed_when_the_hub_starts_with_packs() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = start(bucket.clone(), dir.clone(), false, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    assert!(info(&s, &t).await.get("packs").is_none(), "no packs without the option");
    assert_eq!(call("POST", format!("{}/v1/packs", s.url), Some(&t), Some(pack_of(&patches("a", 2))), &[]).await.status, 404);
    let mut envs = envs_at(&s, &t);
    envs.cb.init().await.unwrap();
    edit_and_promote(&mut envs, APP).await;
    let loose = bucket.list("defs/").await.unwrap();
    assert!(!loose.is_empty(), "loose without packs");
    s.close().await;

    let s = start(bucket.clone(), dir.clone(), true, None).await;
    assert_eq!(bucket.get(FORMAT_KEY).await.unwrap().unwrap().body.trim(), "2");
    let index = bucket.get(INDEX_KEY).await.unwrap().unwrap().body;
    for k in &loose {
        assert!(index.contains(k.as_str()), "{k} packed");
    }
    assert!(info(&s, &t).await["packs"].is_object());
    // Everything reads as before, and the next promote runs from the packs.
    assert!(hello_of(client(&s, &t)).await.contains("one"));
    let mut envs = envs_at(&s, &t);
    edit_and_promote(&mut envs, APP2).await;
    assert!(hello_of(client(&s, &t)).await.contains("two"));
    // Started again, nothing more to do.
    s.close().await;
    let s = start(bucket.clone(), dir, true, None).await;
    assert!(hello_of(client(&s, &t)).await.contains("two"));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clients_never_write_the_keys_only_the_hub_writes() {
    for packs in [false, true] {
        let bucket = Arc::new(MemoryStore::new());
        let dir = tmp();
        let s = start(bucket.clone(), dir.clone(), packs, None).await;
        let t = add_token(&dir, "admin:a", &["admin".into()], None).unwrap();
        let before = bucket.get(FORMAT_KEY).await.unwrap();
        for key in ["meta%2Fformat", "packs%2Findex", "packs%2Fabc", "dicts%2Fabc"] {
            let r = call("PUT", format!("{}/v1/o/{key}", s.url), Some(&t), Some(b"{\"v\":1}".to_vec()), &[("if-none-match", "*")]).await;
            assert_eq!(r.status, 403, "PUT {key} (packs {packs}): {:?}", r.json());
            assert_eq!(r.json()["error"]["code"], json!("guard"));
            if let Some(b) = &before {
                let r = call("PUT", format!("{}/v1/o/{key}", s.url), Some(&t), Some(b"1".to_vec()), &[("if-match", &b.etag)]).await;
                assert_eq!(r.status, 403, "PUT {key} over the old one");
            }
        }
        let batch = json!({ "puts": [{ "key": "refs/ns/x", "body": "{}" }, { "key": "packs/index", "body": "{\"v\":1,\"packs\":{}}" }] });
        let r = call("POST", format!("{}/v1/batch", s.url), Some(&t), Some(batch.to_string().into_bytes()), &[("content-type", "application/json")]).await;
        assert_eq!(r.status, 403, "{:?}", r.json());
        assert!(bucket.get("refs/ns/x").await.unwrap().is_none(), "nothing in a refused batch is written");
        assert_eq!(bucket.get(FORMAT_KEY).await.unwrap(), before);
        assert!(bucket.get("dicts/abc").await.unwrap().is_none());
        // The keys are still read like any other.
        let r = call("GET", format!("{}/v1/o/meta%2Fformat", s.url), Some(&t), None, &[]).await;
        assert_eq!(r.status, if packs { 200 } else { 404 });
        s.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_would_fill_the_memory_is_not_read() {
    let dir = tmp();
    let s = start(Arc::new(MemoryStore::new()), dir.clone(), true, None).await;
    let t = add_token(&dir, "admin:a", &["admin".into()], None).unwrap();
    let (key, _) = patches("a", 1).remove(0);
    let lists = format!("[{}0]", "[0],".repeat(700_000));
    let said = |r: Res| (r.status, r.json()["error"]["code"].as_str().unwrap_or_default().to_string());
    let too_large = (413, "too_large".to_string());
    let put = format!("{}/v1/o/{}", s.url, key.replace('/', "%2F"));
    let r = call("PUT", put, Some(&t), Some(lists.clone().into_bytes()), &[("if-none-match", "*")]).await;
    assert_eq!(said(r), too_large);
    let batch = |body: Vec<u8>| call("POST", format!("{}/v1/batch", s.url), Some(&t), Some(body), &[]);
    assert_eq!(said(batch(json!({ "puts": [{ "key": key, "body": lists }] }).to_string().into_bytes()).await), too_large);
    assert_eq!(said(batch(lists.clone().into_bytes()).await), (400, "usage".into()));
    // A passkey's page needs no token, and sends little.
    let page = format!("{}/ui/setup/begin", s.url);
    let r = call("POST", page.clone(), None, Some(vec![b' '; 65 << 10]), &[]).await;
    assert_eq!(r.json()["error"]["message"], json!("request too large"));
    let r = call("POST", page, None, Some(b"{}".to_vec()), &[]).await;
    assert_ne!(r.json()["error"]["message"], json!("request too large"));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pack_is_checked_as_every_write_in_it_would_be() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let limits = Limits { max_bytes: 64 * 1024, ..Default::default() };
    let s = start(bucket.clone(), dir.clone(), true, Some(limits)).await;
    let writer = add_token(&dir, "agent:w", &["write".into()], None).unwrap();
    let reader = add_token(&dir, "agent:r", &["read".into()], None).unwrap();
    let runtime = add_token(&dir, "runtime:r", &["runtime".into()], None).unwrap();
    let url = format!("{}/v1/packs", s.url);
    let good = pack_of(&patches("a", 5));
    assert_eq!(call("POST", url.clone(), None, Some(good.clone()), &[]).await.status, 401);
    for t in [&reader, &runtime] {
        let r = call("POST", url.clone(), Some(t), Some(good.clone()), &[]).await;
        assert_eq!(r.status, 403, "{:?}", r.json());
        assert_eq!(r.json()["error"]["code"], json!("guard"));
    }
    assert!(bucket.list("patches/").await.unwrap().is_empty());
    assert_eq!(bucket.get(INDEX_KEY).await.unwrap().unwrap().body.matches("patches/").count(), 0, "nothing written");
    // Not a pack.
    let r = call("POST", url.clone(), Some(&writer), Some(b"not a pack at all".to_vec()), &[]).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (400, json!("usage")));
    // An object that is not what its key says.
    let (k, _) = patches("b", 1).remove(0);
    let r = call("POST", url.clone(), Some(&writer), Some(pack_of(&[(k, "{\"v\":2}".into())])), &[]).await;
    assert_eq!((r.status, r.json()["error"]["code"].clone()), (422, json!("hash")), "{:?}", r.json());
    // A key a pack can't hold.
    let r = call("POST", url.clone(), Some(&writer), Some(pack_of(&[("refs/ns/main".into(), "{}".into())])), &[]).await;
    assert_eq!(r.status, 400, "{:?}", r.json());
    // Over the limit, before anything is read.
    let big: Vec<(String, String)> = (0..400)
        .map(|i| {
            let pad: String = (0..8).map(|j| sha256_hex(format!("{i}/{j}").as_bytes())).collect();
            let v = json!({ "v": 1, "pad": pad });
            (format!("patches/{}", hash_of(&v)), v.to_string())
        })
        .collect();
    let big = write_pack(&big.iter().map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect::<Vec<_>>(), None).unwrap();
    assert!(big.len() > 64 * 1024);
    let r = call("POST", url.clone(), Some(&writer), Some(big), &[]).await;
    assert_eq!(r.status, 413, "{:?}", r.json());
    // The good one, from a write token: stored in a pack of the Hub's own, named by its bytes.
    let r = call("POST", url.clone(), Some(&writer), Some(good.clone()), &[("content-type", "application/octet-stream")]).await;
    assert_eq!(r.status, 200, "{:?}", r.json());
    let a = r.json();
    assert_eq!((a["objects"].clone(), a["written"].clone()), (json!(5), json!(5)));
    let name = a["pack"].as_str().unwrap().to_string();
    let stored = bucket.get_bytes(&format!("packs/{name}")).await.unwrap().unwrap();
    assert!(name.ends_with(&sha256_hex(&stored)), "{name}");
    // Sent again: nothing new.
    let again = call("POST", url, Some(&writer), Some(good), &[]).await.json();
    assert_eq!(again["written"], json!(0));
    // A token limited to an environment still writes code (code belongs to no environment).
    let scoped = add_token(&dir, "agent:s", &["write".into()], Some(vec!["dev".into()])).unwrap();
    let r = call("POST", format!("{}/v1/packs", s.url), Some(&scoped), Some(pack_of(&patches("c", 2))), &[]).await;
    assert_eq!(r.status, 200, "{:?}", r.json());
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_packs_a_store_made_format_2_elsewhere_is_still_read_whole() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = start(bucket.clone(), dir.clone(), false, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    let mut envs = envs_at(&s, &t);
    envs.cb.init().await.unwrap();
    edit_and_promote(&mut envs, APP).await;
    s.close().await;
    // `shadow store upgrade` on the bucket itself, then code written straight into a pack there.
    upgrade(bucket.clone()).await.unwrap();
    let mut direct = Codebase::new(Arc::new(PackedStore::new(bucket.clone())));
    direct.edit("main", &EditRequest { source: Some(APP2.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    // A Hub without the option reads the packed code (and doesn't offer packs).
    let s = start(bucket.clone(), dir, false, None).await;
    assert!(info(&s, &t).await.get("packs").is_none());
    assert!(hello_of(client(&s, &t)).await.contains("two"));
    let plain: Arc<dyn ObjectStore> = Arc::new(HttpStore::new(&s.url, Some(t.clone()), true).unwrap());
    assert!(hello_of(plain).await.contains("two"));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hubs_upkeep_folds_its_packs_into_one() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = serve_store(ServeStoreOptions {
        dir: dir.clone(),
        port: 0,
        objects: Some(bucket.clone()),
        packs: true,
        gc_every_ms: Some(300),
        log: quiet(),
        ..Default::default()
    })
    .await
    .unwrap();
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    for tag in ["a", "b", "c"] {
        let r = call("POST", format!("{}/v1/packs", s.url), Some(&t), Some(pack_of(&patches(tag, 3))), &[]).await;
        assert_eq!(r.status, 200, "{:?}", r.json());
    }
    let packs = |body: String| serde_json::from_str::<Value>(&body).unwrap()["packs"].as_object().unwrap().len();
    let mut n = packs(bucket.get(INDEX_KEY).await.unwrap().unwrap().body);
    assert!(n > 1, "{n}");
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        n = packs(bucket.get(INDEX_KEY).await.unwrap().unwrap().body);
        if n == 1 {
            break;
        }
    }
    assert_eq!(n, 1, "the upkeep round repacked");
    // Every object still reads, through the Hub and from a fresh client.
    let plain: Arc<dyn ObjectStore> = Arc::new(HttpStore::new(&s.url, Some(t.clone()), true).unwrap());
    for tag in ["a", "b", "c"] {
        for (k, b) in patches(tag, 3) {
            assert_eq!(plain.get(&k).await.unwrap().unwrap().body, b);
        }
    }
    s.close().await;
}

/// More edits of a workspace on the Hub than a namespace's chain of changes may have links
/// (nsdelta::MAX_CHAIN): each from a fresh client over a local copy, as `shadow edit` runs,
/// except a run in the middle from one client that stayed open since the start (an editor's,
/// whose view of the Hub's index is older than the chain it carries on). Every edit goes up;
/// the Hub once refused one ("pack upload: HTTP 422 ... its chain of changes is longer than 32").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn more_edits_than_a_chain_of_changes_may_have() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = start(bucket.clone(), dir.clone(), true, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    let cache = tmp();
    let fresh = || -> Arc<dyn ObjectStore> {
        let h: Arc<dyn ObjectStore> = Arc::new(HttpStore::new(&s.url, Some(t.clone()), true).unwrap());
        Arc::new(PackedStore::new(Arc::new(shadow_store::cache::CachedStore::new(h, &cache))))
    };
    let mut open = envs_on(fresh());
    open.cb.init().await.unwrap();
    let m = shadow_store::nsdelta::MAX_CHAIN;
    let n = 3 * m;
    let mut src = String::new();
    for i in 0..n {
        src.push_str(&format!("fn f{i}(): Int {{ {i} }}\n"));
        let req = EditRequest { source: Some(src.clone()), author: "agent:a".into(), intent: format!("edit {i}"), ..Default::default() };
        if (m / 2..m / 2 + m + 4).contains(&i) {
            open.cb.edit("main", &req).await.unwrap_or_else(|e| panic!("edit {i}, the open client: {e:?}"));
        } else {
            envs_on(fresh()).cb.edit("main", &req).await.unwrap_or_else(|e| panic!("edit {i}: {e:?}"));
        }
    }
    // Most namespaces went up as changes, and the last reads back whole in a client with no copy.
    let host = PackedStore::new(bucket.clone());
    let mut changes = 0;
    for p in bucket.list("packs/").await.unwrap().iter().filter(|k| *k != INDEX_KEY) {
        // The lists of the index are there too.
        let Ok(pack) = shadow_store::pack::Pack::parse(bucket.get_bytes(p).await.unwrap().unwrap()) else { continue };
        for (k, b) in pack.all(Some(&builtin_dictionary())).unwrap() {
            changes += usize::from(k.starts_with("ns/") && b.starts_with(br#"{"v":2"#));
        }
    }
    assert!(changes > n / 2, "{changes} of {n} edits went up as changes");
    let mut cb = Codebase::new(client(&s, &t));
    let ns = cb.ns_hash_of("main").await.unwrap();
    assert!(cb.get_ns(&ns).await.unwrap().contains_key(&format!("f{}", n - 1)));
    assert!(host.get(&format!("ns/{ns}")).await.unwrap().is_some());
    s.close().await;
}

/// The same edit twice from fresh clients (`shadow edit` of a file that leaves the names as they
/// were): the second read the namespace, wrote it again, and sent it as a change from itself,
/// which the Hub refused ("pack upload: HTTP 422 ... its chain of changes is longer than 32").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_that_changes_no_names_goes_up() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let s = start(bucket.clone(), dir.clone(), true, None).await;
    let t = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    let mut envs = envs_at(&s, &t);
    envs.cb.init().await.unwrap();
    edit(&mut envs, APP).await;
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    for _ in 0..2 {
        let mut envs = envs_at(&s, &t);
        edit(&mut envs, APP).await;
        assert_eq!(envs.cb.ns_hash_of("main").await.unwrap(), ns);
    }
    edit(&mut envs_at(&s, &t), APP2).await;
    assert!(hello_of(client(&s, &t)).await.contains("two"));
    s.close().await;
}
