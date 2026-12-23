//! `GET /v1/code/*`: a project's code read through its store service, for the Hub's pages.
//! Names, a definition with its source, a name's history, a pinned library and search, and
//! what a token limited to some environments may not see.

use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

const APP: &str = r#"fn greeting(): Text { "one" }
fn hello(): Text { greeting() }
fn ping(t: Text): Unit / {Log} { Log.info(t) }
fn helper(): Int { 1 }
test helloSaysOne { hello() == "one" }
"#;

fn tmp() -> PathBuf {
    tempfile::tempdir().unwrap().keep()
}

struct World {
    svc: Served,
    dir: PathBuf,
    envs: Environments,
    /// A token that writes, so reads everything.
    writer: String,
}

async fn world() -> World {
    let dir = tmp();
    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, objects: Some(bucket), log: Some(Arc::new(|_: &str| {})), ..Default::default() })
        .await
        .unwrap();
    let writer = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    let store = Arc::new(HttpStore::new(&svc.url, Some(writer.clone()), true).unwrap());
    let opts = EnvOptions { remote: Some(store.clone()), ..Default::default() };
    let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store).unwrap(), opts);
    envs.cb.init().await.unwrap();
    World { svc, dir, envs, writer }
}

async fn edit(w: &mut World, req: EditRequest) {
    w.envs.cb.edit("main", &EditRequest { author: "agent:a".into(), ..req }).await.unwrap();
}

async fn promote(w: &mut World, env: &str) {
    if w.envs.get(env).await.unwrap().is_none() {
        let routes = [("GET /".to_string(), "hello".to_string())].into_iter().collect();
        w.envs.create(env, Some(routes), None, None, "agent:a").await.unwrap();
    }
    let ns = w.envs.cb.ns_hash_of("main").await.unwrap();
    w.envs.promote(env, &ns, "agent:a", PromoteOptions::default()).await.unwrap();
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn get(w: &World, token: &str, path: &str) -> (u16, Value) {
    let r = reqwest::Client::new().get(format!("{}{path}", w.svc.url)).bearer_auth(token).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_str(&r.text().await.unwrap()).unwrap_or(Value::Null))
}

async fn ok(w: &World, token: &str, path: &str) -> Value {
    let (s, v) = get(w, token, path).await;
    assert_eq!(s, 200, "{path}: {v}");
    v
}

fn names_of(v: &Value) -> Vec<&str> {
    v.as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect()
}

/// The program promoted to dev and prod, then changed on main: `greeting` edited (so `hello`
/// is propagated) and `helper` renamed to `aid`.
async fn promoted() -> World {
    let mut w = world().await;
    edit(&mut w, EditRequest { source: Some(APP.into()), intent: "first".into(), ..Default::default() }).await;
    promote(&mut w, "dev").await;
    promote(&mut w, "prod").await;
    w
}

#[tokio::test]
async fn names_and_definitions() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let mut w = promoted().await;
    let t = w.writer.clone();

    let v = ok(&w, &t, "/v1/code/names").await;
    let main = w.envs.cb.ns_hash_of("main").await.unwrap();
    assert_eq!(v["at"], "main");
    assert_eq!(v["ns"], main.as_str());
    assert_eq!(names_of(&v["names"]), vec!["greeting", "hello", "helloSaysOne", "helper", "ping"]);
    let hello = &v["names"][1];
    assert_eq!(hello["kind"], "fn");
    assert_eq!(hello["sig"], "fn() -> Text");
    assert_eq!(v["names"][2]["kind"], "test");

    // The source is what `shadow view hello` prints.
    let ns = w.envs.cb.get_ns(&main).await.unwrap();
    let viewed = w.envs.cb.view(&ns, "hello").await.unwrap();
    let d = ok(&w, &t, "/v1/code/def?name=hello").await;
    assert_eq!(d["source"], viewed.as_str());
    assert_eq!(d["name"], "hello");
    assert_eq!(d["hash"], ns["hello"].as_str());
    assert_eq!(d["kind"], "fn");
    assert_eq!(d["sig"], "fn() -> Text");
    assert_eq!(d["deps"], serde_json::json!(["greeting"]));
    assert_eq!(d["callers"], serde_json::json!(["helloSaysOne"]));
    assert_eq!(d["effects"], serde_json::json!([]));
    assert_eq!(d["tests"][0]["name"], "helloSaysOne");
    let results = d["tests"][0]["results"].as_array().unwrap();
    assert_eq!(
        results.iter().map(|r| (r["env"].as_str().unwrap(), r["pass"].as_bool().unwrap(), r["same"].as_bool().unwrap())).collect::<Vec<_>>(),
        vec![("dev", true, true), ("prod", true, true)]
    );
    let envs: Vec<(&str, bool)> = d["envs"].as_array().unwrap().iter().map(|e| (e["env"].as_str().unwrap(), e["same"].as_bool().unwrap())).collect();
    assert_eq!(envs, vec![("dev", true), ("prod", true)]);
    let routes: Vec<(&str, &str, &str)> =
        d["routes"].as_array().unwrap().iter().map(|r| (r["env"].as_str().unwrap(), r["route"].as_str().unwrap(), r["handler"].as_str().unwrap())).collect();
    assert_eq!(routes, vec![("dev", "GET /", "hello"), ("prod", "GET /", "hello")]);

    // For a page: the same lines in pieces, the names a reader can look up among them.
    let m = ok(&w, &t, "/v1/code/def?name=hello&marked=1").await;
    assert_eq!(m["source"], serde_json::Value::Null);
    let read: Vec<String> = m["code"].as_array().unwrap().iter().map(|l| l.as_array().unwrap().iter().map(|p| p["t"].as_str().unwrap()).collect()).collect();
    assert_eq!(read.join("\n"), viewed);
    let marks: Vec<(&str, &str)> =
        m["code"].as_array().unwrap().iter().flat_map(|l| l.as_array().unwrap()).filter_map(|p| Some((p["t"].as_str()?, p["c"].as_str()?))).collect();
    assert_eq!(marks, vec![("fn", "k"), ("hello", "n"), ("Text", "b"), ("greeting", "n")]);
    // And what each of them is, but for its own name.
    let text = "Unicode text. A character is what a person sees as one (Text.chars).";
    assert_eq!(m["about"], serde_json::json!([{ "name": "Text", "says": text }, { "name": "greeting", "says": "fn greeting(): Text" }]));

    // greeting is reached through hello's route; ping has an effect and no route.
    let g = ok(&w, &t, "/v1/code/def?name=greeting").await;
    assert_eq!(g["routes"].as_array().unwrap().len(), 2);
    let p = ok(&w, &t, "/v1/code/def?name=ping").await;
    assert_eq!(p["effects"], serde_json::json!(["Log"]));
    assert!(p["routes"].as_array().unwrap().is_empty());

    // By hash prefix, and on an environment.
    let short = format!("#{}", &ns["hello"][4..12]);
    assert_eq!(ok(&w, &t, &format!("/v1/code/def?name={}", enc(&short))).await["name"], "hello");
    let on_dev = ok(&w, &t, "/v1/code/def?name=hello&at=env:dev").await;
    assert_eq!(on_dev["at"], "env:dev");
    assert_eq!(on_dev["ns"], main.as_str());

    // An unknown name: 404 in the store's error shape, with suggestions.
    let (s, e) = get(&w, &t, "/v1/code/def?name=helo").await;
    assert_eq!(s, 404);
    assert_eq!(e["error"]["code"], "missing");
    assert!(e["error"]["message"].as_str().unwrap().contains("helo"), "{e}");
    assert_eq!(e["error"]["detail"]["suggestions"][0], "hello");
    // Other mistakes.
    assert_eq!(get(&w, &t, "/v1/code/def").await.0, 400);
    assert_eq!(get(&w, &t, "/v1/code/def?name=hello&at=nobranch").await.0, 404);
    assert_eq!(get(&w, &t, "/v1/code/def?name=hello&at=env:nowhere").await.0, 404);
    assert_eq!(get(&w, &t, &format!("/v1/code/names?at={}", enc("../env/dev"))).await.0, 400);
    assert_eq!(get(&w, &t, "/v1/code/nothing").await.0, 404);
    let (s, _) = reqwest::Client::new().get(format!("{}/v1/code/names", w.svc.url)).send().await.map(|r| (r.status().as_u16(), ())).unwrap();
    assert_eq!(s, 401);
    let none = add_token(&w.dir, "agent:n", &[], None).unwrap();
    assert_eq!(get(&w, &none, "/v1/code/names").await.0, 403);

    // After a change on main, the environments still serve the old version of hello.
    edit(&mut w, EditRequest { source: Some(r#"fn greeting(): Text { "two" }"#.into()), intent: "say two".into(), ..Default::default() }).await;
    let d = ok(&w, &t, "/v1/code/def?name=hello").await;
    assert!(d["envs"].as_array().unwrap().iter().all(|e| e["same"] == false && e["hash"].is_string()));
    let routes = d["routes"].as_array().unwrap();
    assert_eq!(routes.len(), 2, "the routes reach the served version of hello");
    assert!(routes.iter().all(|r| r["hash"] != d["hash"]));
    assert!(d["tests"][0]["results"].as_array().unwrap().iter().all(|r| r["same"] == false));
}

#[tokio::test]
async fn history_after_an_edit_and_a_rename() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let mut w = promoted().await;
    let t = w.writer.clone();
    edit(&mut w, EditRequest { source: Some(r#"fn greeting(): Text { "two" }"#.into()), intent: "say two".into(), ..Default::default() }).await;
    edit(&mut w, EditRequest { renames: vec![("helper".into(), "aid".into())], intent: "rename helper".into(), ..Default::default() }).await;

    let h = ok(&w, &t, "/v1/code/history?name=hello").await;
    assert_eq!(h["name"], "hello");
    assert_eq!(h["complete"], true);
    let vs = h["versions"].as_array().unwrap();
    let ops: Vec<(&str, u64)> = vs.iter().map(|v| (v["op"].as_str().unwrap(), v["v"].as_u64().unwrap())).collect();
    assert_eq!(ops, vec![("propagate", 2), ("add", 1)]);
    assert_eq!(vs[0]["intent"], "say two");
    assert_eq!(vs[0]["author"], "agent:a");
    assert_eq!(vs[0]["from"], vs[1]["hash"]);
    assert!(vs[0]["patch"].as_str().unwrap().starts_with("sh1_"));
    // What else that change did lies between these two.
    let between = format!("/v1/compare?from={}&to={}&outline=100", vs[0]["base"].as_str().unwrap(), vs[0]["result"].as_str().unwrap());
    assert_eq!(names_of(&ok(&w, &t, &between).await["names"]), vec!["greeting"]);
    assert!(vs[0]["time"].is_string());
    // v1 is what the environments serve.
    let d = ok(&w, &t, "/v1/code/def?name=hello").await;
    assert_eq!(d["envs"][0]["hash"], vs[1]["hash"]);

    let a = ok(&w, &t, "/v1/code/history?name=aid").await;
    let ops: Vec<(&str, &str, u64)> =
        a["versions"].as_array().unwrap().iter().map(|v| (v["op"].as_str().unwrap(), v["name"].as_str().unwrap(), v["v"].as_u64().unwrap())).collect();
    assert_eq!(ops, vec![("rename", "aid", 1), ("add", "helper", 1)]);
    assert_eq!(a["versions"][0]["renamedFrom"], "helper");

    let one = ok(&w, &t, "/v1/code/history?name=hello&limit=1").await;
    assert_eq!(one["versions"].as_array().unwrap().len(), 1);
    assert_eq!(one["total"], 2);
    // History follows a branch; a name that never was is missing.
    assert_eq!(get(&w, &t, "/v1/code/history?name=hello&at=env:dev").await.0, 400);
    let (s, e) = get(&w, &t, "/v1/code/history?name=never").await;
    assert_eq!((s, e["error"]["code"].as_str()), (404, Some("missing")));
    assert_eq!(get(&w, &t, "/v1/code/history?name=hello&limit=x").await.0, 400);
    // Several at once are the same as each alone.
    let all = ok(&w, &t, "/v1/code/history?names=hello,never,aid").await;
    let all = all["names"].as_array().unwrap();
    assert_eq!((&all[0]["versions"], &all[2]["versions"]), (&h["versions"], &a["versions"]));
    assert_eq!((all[1]["name"].as_str(), all[1]["versions"].as_array().map(Vec::len), all[1]["complete"].as_bool()), (Some("never"), Some(0), Some(true)));
    assert_eq!(get(&w, &t, "/v1/code/history?names=").await.0, 400);
}

#[tokio::test]
async fn std_library() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let mut w = promoted().await;
    let t = w.writer.clone();
    shadow_libs::add_library(
        &mut w.envs.cb,
        shadow_libs::AddOptions {
            branch: "main",
            author: "agent:a",
            name: "std",
            version: None,
            registry: None,
            alias: None,
            allow: vec![],
            require_human: false,
        },
    )
    .await
    .unwrap();

    // A search says what a name of std does, and leaves std's docs for the pages after it.
    let f = ok(&w, &t, "/v1/code/find?q=List.take").await;
    let hit = f["hits"].as_array().unwrap().iter().find(|h| h["name"] == "std.List.take").expect("std.List.take");
    assert!(hit["summary"].as_str().is_some_and(|s| s.starts_with("The first n items")), "{hit}");

    let l = ok(&w, &t, "/v1/code/lib?alias=std").await;
    assert!(l["documented"].as_u64().unwrap() > 200, "{}", l["documented"]);
    assert_eq!(l["alias"], "std");
    assert_eq!(l["name"], shadow_libs::STD_NAME);
    assert_eq!(l["version"], shadow_libs::STD_VERSION);
    assert!(l["release"].as_str().unwrap().starts_with("sh1_"));
    assert!(l["hash"].as_str().unwrap().starts_with("sh1_"));
    let exports = l["exports"].as_array().unwrap();
    assert!(exports.len() > 20, "{}", exports.len());
    assert_eq!(l["total"].as_u64().unwrap() as usize, exports.len());
    assert!(exports.iter().all(|e| e["name"].as_str().unwrap() == format!("std.{}", e["export"].as_str().unwrap())));
    let take = exports.iter().find(|e| e["export"] == "List.take").expect("std.List.take");
    assert_eq!(take["kind"], "fn");
    assert!(take["sig"].as_str().unwrap().contains("List<"), "{take}");

    // names hides a library's names unless all=1, as `shadow ls` does.
    let n = ok(&w, &t, "/v1/code/names").await;
    assert!(names_of(&n["names"]).contains(&"std"));
    assert!(!names_of(&n["names"]).iter().any(|x| x.starts_with("std.")));
    let all = ok(&w, &t, "/v1/code/names?all=1").await;
    assert!(names_of(&all["names"]).contains(&"std.List.take"));
    let d = ok(&w, &t, "/v1/code/def?name=std.List.take").await;
    assert_eq!(d["kind"], "fn");
    assert!(d["source"].as_str().unwrap().contains("std.List.take"), "{}", d["source"]);

    let (s, e) = get(&w, &t, "/v1/code/lib?alias=nolib").await;
    assert_eq!((s, e["error"]["code"].as_str()), (404, Some("missing")));
    assert_eq!(e["error"]["detail"]["pinned"], serde_json::json!(["std"]));
}

/// A registry is a store that holds releases: one says what it performs and what each version up to
/// it changed, and std is there though nobody put it there.
#[tokio::test]
async fn a_release_says_what_it_performs_and_what_its_versions_changed() {
    let w = world().await;
    let t = w.writer.clone();
    let mut lib = Codebase::new(Arc::new(MemoryStore::new()));
    lib.init().await.unwrap();
    let signer = Keyring::new(tmp(), Arc::new(MemoryStore::new())).unwrap().ensure("agent:acme").await.unwrap();
    let registry = shadow_libs::manage::Registry::new(w.envs.cb.store.clone(), w.svc.url.clone());
    let mut releases = vec![];
    for (version, source, notes) in [
        ("1.0.0", "pub fn loud(t: Text): Text { Text.upper(t) }\npub fn quiet(t: Text): Text { Text.lower(t) }", None),
        (
            "2.0.0",
            "/// Says it, and writes it down.\npub fn say(t: Text): Text / {Log} { Log.info(t); louder(t) }\nfn louder(t: Text): Text { loud(t) ++ \"!\" }\npub fn quiet(t: Text, n: Int): Text { Text.substring(t, 0, n) }",
            Some("Now [say] writes it down.".to_string()),
        ),
    ] {
        lib.edit("main", &EditRequest { source: Some(source.into()), author: "agent:acme".into(), intent: version.into(), ..Default::default() })
            .await
            .unwrap();
        let o = shadow_libs::manage::PublishOptions {
            branch: "main",
            name: "acme/voice",
            version,
            registry: &registry,
            signer: &signer,
            handoff: None,
            time: None,
            notes,
        };
        releases.push(shadow_libs::manage::publish_library(&mut lib, o).await.unwrap().hash);
    }

    let r = ok(&w, &t, &format!("/v1/code/release?at=release:{}", releases[1])).await;
    assert_eq!((r["name"].as_str(), r["version"].as_str(), r["release"].as_str()), (Some("acme/voice"), Some("2.0.0"), Some(releases[1].as_str())));
    assert_eq!((r["performs"].to_string(), r["uses"].to_string(), r["total"].as_u64()), (r#"["Log"]"#.into(), "[]".into(), Some(3)));
    let versions = r["versions"].as_array().unwrap();
    assert_eq!(versions.iter().map(|v| v["version"].as_str().unwrap()).collect::<Vec<_>>(), ["2.0.0", "1.0.0"]);
    assert_eq!((versions[0]["added"].to_string(), versions[0]["retyped"].to_string()), (r#"["say"]"#.into(), r#"["quiet"]"#.into()));
    assert_eq!((versions[0]["removed"].to_string(), versions[0]["bump"].as_str()), ("[]".into(), Some("major")));
    assert!(versions[0]["notes"].to_string().contains("writes it down") && versions[0]["time"].is_string(), "{}", versions[0]);
    assert!(versions[1]["notes"].is_null() && versions[1]["bump"].is_null(), "{}", versions[1]);
    // The one before it performed nothing, and knows of no later one.
    let r = ok(&w, &t, &format!("/v1/code/release?at=release:{}", releases[0])).await;
    assert_eq!((r["performs"].to_string(), r["versions"].as_array().unwrap().len()), ("[]".into(), 1));
    assert_eq!(get(&w, &t, "/v1/code/release?at=main").await.0, 400);
    // A search finds what a release exports, by name, by type and in its docs.
    let find = async |q: &str| ok(&w, &t, &format!("/v1/code/find?at=release:{}&q={}", releases[1], enc(q))).await["hits"].clone();
    assert_eq!(names_of(&find("loud").await), ["loud"]);
    assert_eq!(names_of(&find("Text -> Text").await).iter().filter(|n| n.starts_with("loud")).count(), 1);
    assert_eq!(names_of(&find("writes it").await), ["say"]);

    // std, with its docs, by a short name and by the hash that answers give.
    let std = ok(&w, &t, "/v1/code/release?at=release:std").await;
    assert_eq!((std["name"].as_str(), std["version"].as_str()), (Some(shadow_libs::STD_NAME), Some(shadow_libs::STD_VERSION)));
    assert!(std["release"].as_str().unwrap().starts_with("sh"), "{}", std["release"]);
    let lists = ok(&w, &t, "/v1/code/tree?at=release:std&of=List").await;
    let take = lists["names"].as_array().unwrap().iter().find(|n| n["name"] == "List.take").expect("List.take");
    assert!(take["summary"].as_str().is_some_and(|s| s.starts_with("The first n items")), "{take}");
    let d = ok(&w, &t, "/v1/code/def?at=release:std&name=List.take&marked=1").await;
    assert!(d["code"].is_array() && d["doc"].is_array(), "{d}");
    // Reading it left nothing in the store.
    assert!(w.envs.cb.store.get(&format!("releases/{}", std["release"].as_str().unwrap())).await.unwrap().is_none());
}

#[tokio::test]
async fn find_by_name_type_effect_and_route() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let w = promoted().await;
    let t = w.writer.clone();
    let f = ok(&w, &t, "/v1/code/find?q=hello").await;
    assert_eq!(f["kind"], "name");
    assert_eq!(f["hits"][0]["name"], "hello");
    assert!(f["hits"][0]["hash"].is_string());
    let f = ok(&w, &t, &format!("/v1/code/find?q={}", enc(": Text"))).await;
    assert_eq!(f["kind"], "type");
    assert!(names_of(&f["hits"]).contains(&"hello"));
    let f = ok(&w, &t, &format!("/v1/code/find?q={}", enc("!Log"))).await;
    assert_eq!(f["kind"], "effect");
    assert_eq!(names_of(&f["hits"]), vec!["ping"]);
    let f = ok(&w, &t, &format!("/v1/code/find?q={}", enc("GET /"))).await;
    assert_eq!(f["kind"], "route");
    let hits: Vec<(&str, &str, bool)> =
        f["hits"].as_array().unwrap().iter().map(|h| (h["env"].as_str().unwrap(), h["name"].as_str().unwrap(), h["live"].as_bool().unwrap())).collect();
    assert_eq!(hits, vec![("dev", "hello", true), ("prod", "hello", true)]);
    assert!(f["hits"][0]["reaches"].as_array().unwrap().iter().any(|r| r == "greeting"));
    assert_eq!(get(&w, &t, &format!("/v1/code/find?q={}", enc("!NoSuchEffect"))).await.0, 400);
    assert_eq!(get(&w, &t, "/v1/code/find").await.0, 400);
}

/// Whoever opens the first page reads the same as everybody after them.
#[tokio::test]
async fn the_first_definition_read_says_what_names_of_std_do() {
    let mut w = world().await;
    let t = w.writer.clone();
    shadow_libs::add_std(&mut w.envs.cb, "main", "agent:a").await.unwrap();
    let source = Some("fn firstTwo(xs: List<Int>): List<Int> { std.List.take(xs, 2) }".into());
    edit(&mut w, EditRequest { source, intent: "two".into(), ..Default::default() }).await;
    let first = ok(&w, &t, "/v1/code/def?name=firstTwo&marked=1").await;
    let take = first["about"].as_array().unwrap().iter().find(|a| a["name"] == "std.List.take").expect("std.List.take");
    assert!(take["says"].as_str().unwrap().contains("\n\nThe first n items"), "{take}");
    assert_eq!(ok(&w, &t, "/v1/code/def?name=firstTwo&marked=1").await["about"], first["about"]);
}

/// What a search by name finds reads as it does in a list, the project's own before its libraries'.
#[tokio::test]
async fn a_search_by_name_lists_the_projects_own_names_first() {
    let mut w = world().await;
    let t = w.writer.clone();
    shadow_libs::add_std(&mut w.envs.cb, "main", "agent:a").await.unwrap();
    let zoo = "type zoo.Animal = { name: Text }\nfn zoo.take(xs: List<zoo.Animal>, n: Int): List<zoo.Animal> { std.List.take(xs, n) }";
    edit(&mut w, EditRequest { source: Some(zoo.into()), intent: "a zoo".into(), ..Default::default() }).await;
    let f = ok(&w, &t, "/v1/code/find?q=take").await;
    assert_eq!(names_of(&f["hits"])[..2], ["zoo.take", "std.List.take"]);
    assert_eq!(f["hits"][0]["sig"], "(xs: List<zoo.Animal>, n: Int): List<zoo.Animal>");
    assert_eq!(ok(&w, &t, "/v1/code/find?q=zoo.Animal").await["hits"][0]["sig"], "{ name: Text }");
    // By type, what is found is a type as well.
    let f = ok(&w, &t, &format!("/v1/code/find?q={}", enc("List<zoo.Animal>, Int -> List<zoo.Animal>"))).await;
    assert_eq!((&f["hits"][0]["name"], &f["hits"][0]["sig"]), (&Value::from("zoo.take"), &Value::from("fn(List<zoo.Animal>, Int) -> List<zoo.Animal>")));
    // What is a library's says whose.
    assert_eq!((&f["hits"][0]["lib"], &ok(&w, &t, "/v1/code/find?q=std.List.take").await["hits"][0]["lib"]), (&Value::Null, &Value::from("std")));
}

/// A module is found too, before what is in it, and docs by several words in any order.
#[tokio::test]
async fn a_search_finds_modules_and_what_docs_say() {
    let mut w = world().await;
    let t = w.writer.clone();
    shadow_libs::add_std(&mut w.envs.cb, "main", "agent:a").await.unwrap();
    edit(&mut w, EditRequest { source: Some(SHOP.into()), intent: "a shop".into(), ..Default::default() }).await;
    let find = async |q: &str| ok(&w, &t, &format!("/v1/code/find?q={}", enc(q))).await["hits"].clone();
    let shop = find("shop").await;
    assert_eq!(names_of(&shop)[..3], ["shop", "shop.cart", "shop.cart.tax"]);
    assert_eq!((&shop[0]["kind"], &shop[0]["n"], &shop[0]["names"]), (&Value::from("module"), &Value::from(5), &serde_json::json!(["Item", "Refusal"])));
    let cart = &find("cart").await[0];
    assert_eq!((cart["name"].as_str(), cart["summary"].as_str()), (Some("shop.cart"), Some("What someone is about to buy, and what it costs.")));
    // A library's module comes after what has that very name, and the library itself is no module.
    let list = find("list").await;
    assert_eq!((names_of(&list)[..2].to_vec(), &list[0]["kind"], &list[1]["kind"]), (vec!["List", "std.List"], &"builtin".into(), &"module".into()));
    assert_eq!(find("std").await.as_array().unwrap().iter().filter(|h| h["name"] == "std").count(), 1);
    // Every word is somewhere in the name, or in the doc.
    assert_eq!(names_of(&find("total cart").await), ["shop.cart.total"]);
    let ranks: Vec<i64> = shop.as_array().unwrap().iter().map(|h| h["rank"].as_i64().unwrap()).collect();
    assert!(ranks[0] == 0 && ranks[1] == 200 && ranks.is_sorted(), "{ranks:?}");
    let see = find("first visitors").await;
    assert_eq!((see[0]["name"].as_str(), see[0]["why"].as_str()), (Some("home"), Some("What visitors see first.")));
    assert!(names_of(&find("visitors never").await).is_empty());
}

#[tokio::test]
async fn a_token_for_one_environment_sees_only_that_one() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let w = promoted().await;
    let dev = add_token(&w.dir, "agent:d", &["read".into()], Some(vec!["dev".into()])).unwrap();

    // Another environment's namespace: refused.
    let (s, e) = get(&w, &dev, "/v1/code/def?name=hello&at=env:prod").await;
    assert_eq!(s, 403, "{e}");
    assert_eq!(e["error"]["code"], "guard");
    assert_eq!(get(&w, &dev, "/v1/code/names?at=env:prod").await.0, 403);
    // Its own, and code on branches (as /v1/list shows it): fine.
    ok(&w, &dev, "/v1/code/names?at=env:dev").await;
    ok(&w, &dev, "/v1/code/names").await;

    // Per-environment parts list only dev.
    let r = ok(&w, &dev, "/v1/code/refs").await;
    assert_eq!(r["envs"].as_array().unwrap().iter().map(|e| e["env"].as_str().unwrap()).collect::<Vec<_>>(), vec!["dev"]);
    assert_eq!(r["branches"][0]["name"], "main");
    let d = ok(&w, &dev, "/v1/code/def?name=hello").await;
    for k in ["envs", "routes"] {
        assert!(d[k].as_array().unwrap().iter().all(|e| e["env"] == "dev"), "{k}: {}", d[k]);
        assert_eq!(d[k].as_array().unwrap().len(), 1);
    }
    assert!(d["tests"][0]["results"].as_array().unwrap().iter().all(|e| e["env"] == "dev"));
    let f = ok(&w, &dev, &format!("/v1/code/find?q={}", enc("GET /"))).await;
    assert!(f["hits"].as_array().unwrap().iter().all(|h| h["env"] == "dev"));

    // Without the limit, both.
    let all = ok(&w, &w.writer, "/v1/code/refs").await;
    assert_eq!(all["envs"].as_array().unwrap().len(), 2);
    let main = &all["branches"][0];
    assert!(main["ns"].as_str().unwrap().starts_with("sh1_") && main["head"].is_string() && main["seq"].is_u64());
    assert_eq!(all["envs"][0]["ns"], main["ns"]);
    assert!(all["envs"][0]["seq"].is_i64());
}

const EFFECTS_APP: &str = r#"type Note = { text: Text }
table notes: Table<Int, Note>
effect Counter {
  fn next(): Int
}
fn numbered(xs: List<Text>): List<Text> / {Counter} {
  List.map(xs, fn(x: Text) => Int.toText(Counter.next()) ++ ". " ++ x)
}
fn save(n: Note): Unit / {Db<notes>, Log} {
  Table.put(notes, 1, n);
  Log.info(n.text)
}
"#;

#[tokio::test]
async fn effects_link_to_their_pages_and_builtins_have_pages() {
    let mut w = world().await;
    edit(&mut w, EditRequest { source: Some(EFFECTS_APP.into()), intent: "effects".into(), ..Default::default() }).await;
    let t = w.writer.clone();

    // A built-in effect links to its built-in page; one narrowed to a table also names the table.
    let s = ok(&w, &t, "/v1/code/def?name=save").await;
    let refs = s["effectRefs"].as_array().unwrap();
    assert_eq!(refs.len(), 2, "{s}");
    assert_eq!(refs[0]["text"], "Db<notes>");
    assert_eq!(refs[0]["effect"], "Db");
    assert_eq!(refs[0]["builtin"], true);
    assert_eq!(refs[0]["page"], "Db");
    assert_eq!(refs[0]["target"], "notes");
    assert_eq!(refs[0]["targetPage"], "notes");
    assert_eq!(refs[1]["text"], "Log");
    assert_eq!(refs[1]["page"], "Log");

    // The project's own effect links to its declaration.
    let n = ok(&w, &t, "/v1/code/def?name=numbered").await;
    let r = &n["effectRefs"][0];
    assert_eq!(r["text"], "Counter");
    assert_eq!(r["builtin"], false);
    assert_eq!(r["page"], "Counter");

    // A renamed table is linked by the name it has now.
    edit(&mut w, EditRequest { renames: vec![("notes".into(), "memos".into())], intent: "rename".into(), ..Default::default() }).await;
    let s = ok(&w, &t, "/v1/code/def?name=save").await;
    let r = &s["effectRefs"][0];
    assert_eq!((&r["text"], &r["target"], &r["targetPage"]), (&"Db<memos>".into(), &"memos".into(), &"memos".into()), "{s}");

    // Every built-in, then one of each kind.
    let all = ok(&w, &t, "/v1/code/builtins").await;
    assert!(names_of(&all["effects"]).contains(&"Db"));
    let map = all["functions"].as_array().unwrap().iter().find(|f| f["name"] == "List.map").unwrap();
    assert!(map["summary"].as_str().unwrap().starts_with("Each item changed by f"), "{map}");
    assert!(all["types"].as_array().unwrap().iter().any(|x| x == "Result"));
    let db = ok(&w, &t, "/v1/code/builtin?name=Db").await;
    assert_eq!(db["kind"], "effect");
    assert_eq!(db["reversible"], true);
    assert!(names_of(&db["ops"]).contains(&"Db.put"));
    let net = ok(&w, &t, "/v1/code/builtin?name=Net").await;
    assert_eq!(net["reversible"], false);
    assert!(names_of(&net["ops"]).contains(&"Http.send"), "{net}");
    let f = ok(&w, &t, "/v1/code/builtin?name=Log.info").await;
    assert_eq!(f["kind"], "fn");
    assert_eq!(f["effects"], serde_json::json!(["Log"]));
    assert!(f["sig"].as_str().unwrap().contains("Log"), "{f}");
    let ty = ok(&w, &t, "/v1/code/builtin?name=Result").await;
    assert_eq!(ty["kind"], "type");
    assert!(ty["source"].as_str().unwrap().contains("Ok"), "{ty}");
    // One that has versions goes by its name alone, as code writes it. Each says what it is for.
    let functions = names_of(&all["functions"]);
    assert!(functions.contains(&"Image.encode") && !functions.iter().any(|n| n.contains('@')), "{functions:?}");
    let image = ok(&w, &t, "/v1/code/builtin?name=Image.encode").await;
    assert_eq!((&image["kind"], &image["name"]), (&"fn".into(), &"Image.encode".into()));
    for page in [&f, &ty, &image] {
        assert!(!page["prose"].as_array().unwrap().is_empty(), "{page}");
    }
    assert_eq!(get(&w, &t, "/v1/code/builtin?name=Nope").await.0, 404);
    assert_eq!(get(&w, &t, "/v1/code/builtin").await.0, 400);
}

const SHOP: &str = r#"/// Something to buy.
type shop.Item = { name: Text, price: Int }

/// Why a sale didn't happen.
///
/// More about it here.
type shop.Refusal = SoldOut | TooMany(Int)

impl Respond<shop.Refusal> {
  fn respond(_r: shop.Refusal): Response { Response.text(409, "no") }
}

/// What someone is about to buy, and what it costs.
doc shop.cart

/// The price of all of them.
fn shop.cart.total(xs: List<shop.Item>): Int { List.fold(xs, 0, fn(n: Int, x: shop.Item) => n + x.price) }
fn shop.cart.isEmpty(xs: List<shop.Item>): Bool { List.isEmpty(xs) }
fn shop.cart.tax.of(n: Int): Int { n / 5 }

table orders: Table<Int, shop.Item>

/// What visitors see first.
fn home(): Text { "hi" }
test homeSaysHi { home() == "hi" }
test anEmptyCartCostsNothing { shop.cart.total([]) == 0 }
"#;

#[tokio::test]
async fn names_a_part_at_a_time() {
    let mut w = world().await;
    let t = w.writer.clone();
    shadow_libs::add_std(&mut w.envs.cb, "main", "agent:a").await.unwrap();
    edit(&mut w, EditRequest { source: Some(SHOP.into()), intent: "a shop".into(), ..Default::default() }).await;
    let json = |s: &str| -> Value { serde_json::from_str(s).unwrap() };
    let modules =
        |v: &Value| v["modules"].as_array().unwrap().iter().map(|m| (m["name"].as_str().unwrap().to_string(), m["n"].as_u64().unwrap())).collect::<Vec<_>>();
    let list = |v: &Value| (names_of(&v["names"]).join(" "), v["total"].as_u64().unwrap(), v["from"].as_u64().unwrap());

    // Everything, when it is little: impls, tests and libraries are only counted.
    let v = ok(&w, &t, "/v1/code/tree").await;
    assert_eq!(v["all"], true);
    assert_eq!(
        v["kinds"],
        json(r#"[{"kind":"type","n":2},{"kind":"table","n":1},{"kind":"fn","n":4},{"kind":"impl","n":1},{"kind":"test","n":2},{"kind":"lib","n":1}]"#)
    );
    assert_eq!(modules(&v), [("shop".to_string(), 2), ("shop.cart".into(), 2), ("shop.cart.tax".into(), 1)]);
    // What a module is for, or else what is in it.
    let cart = &v["modules"][1];
    assert_eq!((cart["summary"].as_str(), cart["names"].is_null()), (Some("What someone is about to buy, and what it costs."), true));
    assert_eq!(v["modules"][0]["names"].to_string(), r#"["Item","Refusal"]"#);
    assert_eq!(list(&v).1, 7);
    let refusal = v["names"].as_array().unwrap().iter().find(|n| n["name"] == "shop.Refusal").unwrap();
    assert_eq!((&refusal["kind"], &refusal["summary"]), (&Value::from("type"), &Value::from("Why a sale didn't happen.")));
    // A type says what it holds, unless that is its module's own business.
    let sig = |v: &Value, name: &str| v["names"].as_array().unwrap().iter().find(|n| n["name"] == name).unwrap()["sig"].as_str().map(str::to_string);
    assert_eq!(sig(&v, "shop.Item").unwrap(), "{ name: Text, price: Int }");
    assert_eq!(sig(&v, "shop.Refusal").unwrap(), "SoldOut | TooMany(Int)");
    assert_eq!(sig(&ok(&w, &t, "/v1/code/tree?of=std").await, "std.Date").unwrap_or_default(), "");

    // No room for all of it: only what is in no module.
    let v = ok(&w, &t, "/v1/code/tree?room=6").await;
    assert_eq!((v["all"].as_bool(), list(&v)), (Some(false), ("home orders".to_string(), 2, 0)));
    assert_eq!(v["names"][0]["sig"], "(): Text");

    // A module: its names, those below it, its page. One of a library too.
    let v = ok(&w, &t, "/v1/code/tree?of=shop.cart").await;
    assert_eq!(list(&v), ("shop.cart.isEmpty shop.cart.total".to_string(), 2, 0));
    assert_eq!((&v["names"][1]["sig"], &v["names"][1]["module"]), (&Value::from("(xs: List<shop.Item>): Int"), &Value::from("shop.cart")));
    assert_eq!(modules(&v), [("shop.cart.tax".to_string(), 1)]);
    assert!(v["page"].to_string().contains("about to buy"), "{v}");
    assert_eq!(modules(&ok(&w, &t, "/v1/code/tree?of=shop").await), [("shop.cart".to_string(), 2), ("shop.cart.tax".into(), 1)]);
    let all = json(r#"[{"name":"shop","n":2},{"name":"shop.cart","n":2},{"name":"shop.cart.tax","n":1}]"#);
    assert_eq!((&v["beside"], v["lib"].is_null()), (&all, true));
    let v = ok(&w, &t, "/v1/code/tree?of=Respond").await;
    assert_eq!(
        (list(&v).0.as_str(), &v["names"][0]["kind"], &v["names"][0]["sig"]),
        ("Respond.shop.Refusal", &json("\"impl\""), &json("\"impl Respond<shop.Refusal>\""))
    );
    let v = ok(&w, &t, "/v1/code/tree?of=std.List&room=3&from=2").await;
    assert_eq!((v["names"].as_array().unwrap().len(), v["from"].as_u64()), (3, Some(2)));
    assert!(v["total"].as_u64().unwrap() > 9 && names_of(&v["names"]).iter().all(|n| n.starts_with("std.List.")), "{v}");
    assert!(v["names"][0]["summary"].is_string(), "{v}");
    let beside = names_of(&v["beside"]);
    assert!(v["lib"] == "std" && beside.contains(&"std.List") && beside.iter().all(|m| *m == "std" || m.starts_with("std.")), "{v}");
    assert_eq!(get(&w, &t, "/v1/code/tree?of=nowhere").await.0, 404);

    // What the names in a definition's code are: the types it takes, the functions it calls.
    let v = ok(&w, &t, "/v1/code/def?name=shop.cart.total&marked=1").await;
    let says = |n: &str| v["about"].as_array().unwrap().iter().find(|a| a["name"] == n).map(|a| a["says"].as_str().unwrap().to_string());
    assert_eq!(says("shop.Item").unwrap(), "type shop.Item = {\n  name: Text,\n  price: Int\n}\n\nSomething to buy.");
    assert!(says("List.fold").unwrap().starts_with("List.fold(List<"), "{v}");
    assert_eq!(says("shop.cart.total"), None);

    // A kind.
    assert_eq!(list(&ok(&w, &t, "/v1/code/tree?kind=test").await).0, "anEmptyCartCostsNothing homeSaysHi");
    assert_eq!(list(&ok(&w, &t, "/v1/code/tree?kind=lib").await).0, "std");
    assert_eq!(list(&ok(&w, &t, "/v1/code/tree?kind=impl").await).0, "Respond.shop.Refusal");
    assert_eq!(get(&w, &t, "/v1/code/tree?kind=word").await.0, 400);

    // The names around one, names alone.
    let v = ok(&w, &t, "/v1/code/tree?near=shop.cart.total&brief=0").await;
    assert_eq!(
        (&v["of"], &v["names"]),
        (&Value::from("shop.cart"), &json(r#"[{"name":"shop.cart.isEmpty","kind":"fn"},{"name":"shop.cart.total","kind":"fn"}]"#))
    );
    assert_eq!(v["beside"], all);
    assert_eq!(list(&ok(&w, &t, "/v1/code/tree?near=homeSaysHi").await).0, "anEmptyCartCostsNothing homeSaysHi");
    let v = ok(&w, &t, "/v1/code/tree?near=home&brief=0").await;
    assert_eq!((v["of"].is_null() && v["kind"].is_null(), list(&v).0), (true, "home orders".to_string()));
    let v = ok(&w, &t, "/v1/code/tree?near=std.List.drop&room=5&brief=0").await;
    assert_eq!((names_of(&v["names"])[2], v["names"].as_array().unwrap().len()), ("std.List.drop", 5), "{v}");
    assert_eq!(v["lib"], "std");
    assert_eq!(get(&w, &t, "/v1/code/tree?near=gone").await.0, 404);
}

#[tokio::test]
async fn the_guide_and_the_error_codes_are_pages() {
    let w = world().await;
    let t = w.writer.clone();
    let contents = ok(&w, &t, "/v1/code/guide").await;
    let first = &contents["chapters"][0]["pages"][0];
    assert_eq!(first["id"], "set-up", "{contents}");

    let page = ok(&w, &t, "/v1/code/guide?page=using-the-standard-library").await;
    let blocks = page["blocks"].as_array().unwrap();
    // Names in its code lead to the standard library's pages and to those of what is built in.
    let pieces: Vec<&Value> = blocks.iter().filter_map(|b| b["marked"].as_array()).flatten().filter_map(Value::as_array).flatten().collect();
    assert!(pieces.iter().any(|p| p["c"] == "n" && p["t"].as_str().is_some_and(|n| n.starts_with("std."))), "{pieces:?}");
    assert!(pieces.iter().all(|p| p["c"] != "n" || p["t"].as_str().is_some_and(|n| n.starts_with("std."))), "{pieces:?}");
    assert!(page["on"]["id"].is_string() && page["chapters"] == contents["chapters"], "{page}");
    assert_eq!(ok(&w, &t, "/v1/code/guide?page=serving-a-version").await["section"], "serving-a-version");
    assert_eq!(get(&w, &t, "/v1/code/guide?page=nope").await.0, 404);
    let hits = ok(&w, &t, &format!("/v1/code/guide?q={}", enc("roll back"))).await;
    assert!(hits["hits"][0]["page"].is_string(), "{hits}");

    let all = ok(&w, &t, "/v1/code/explain").await;
    assert!(all["errors"].as_array().unwrap().iter().any(|e| e["id"] == "S0201" && e["title"] == "unknown name"), "{all}");
    assert!(all["lints"].as_array().unwrap().iter().any(|l| l["id"] == "eq_op" && l["level"] == "deny"), "{all}");
    let e = ok(&w, &t, "/v1/code/explain?id=s0203").await;
    assert_eq!((&e["id"], &e["title"]), (&"S0203".into(), &"unknown constructor".into()));
    assert!(e["blocks"].as_array().unwrap().iter().any(|b| b["marked"][0][0]["t"] == "type"), "{e}");
    assert_eq!(ok(&w, &t, "/v1/code/explain?id=eq-op").await["id"], "eq_op");
    assert_eq!(get(&w, &t, "/v1/code/explain?id=S9999").await.0, 404);
}
