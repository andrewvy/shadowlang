//! `/v1/deploy/*`: the views of a project's environments, promotion requests and trust log that
//! the Hub's web pages show, and what people say about a promotion.

use crate::common;
use shadow_core::log::Log;

use common::{FakePasskey, api, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::hash::hash_of;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, RemoteEnvs};
use shadow_deploy::look::Look;
use shadow_deploy::records::{PendingRequest, adoption_of, request_id_of};
use shadow_deploy::requests::{self, Opening};
use shadow_deploy::trust::{BranchRule, change_id, trust_seq_key};
use shadow_deploy::{EnvRule, Keyring, Sign, Trust};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A store that notes what it is asked.
struct Asks(Arc<HttpStore>, Mutex<Vec<String>>);

/// One from before a history could be asked for many names.
struct Older(Asks);

#[async_trait::async_trait]
impl RemoteEnvs for Older {
    async fn env_call(&self, env: &str, op: &str, body: Value) -> shadow_deploy::Result<Value> {
        self.0.env_call(env, op, body).await
    }
    async fn ask(&self, path: &str) -> shadow_deploy::Result<Value> {
        match path.contains("names=") {
            true => Err(Box::new(shadow_core::error::ShadowError::simple("usage", "name the definition: ?name="))),
            false => self.0.ask(path).await,
        }
    }
}

#[async_trait::async_trait]
impl RemoteEnvs for Asks {
    async fn env_call(&self, env: &str, op: &str, body: Value) -> shadow_deploy::Result<Value> {
        RemoteEnvs::env_call(self.0.as_ref(), env, op, body).await
    }
    async fn ask(&self, path: &str) -> shadow_deploy::Result<Value> {
        self.1.lock().unwrap().push(path.into());
        RemoteEnvs::ask(self.0.as_ref(), path).await
    }
}

const APP: &str = r#"fn api.hello(name: Text): Text { "Hello, " ++ name ++ "!" }
test helloGreets { api.hello("Ada") == "Hello, Ada!" }"#;
const APP2: &str = r#"fn api.hello(name: Text): Text { "Hi, " ++ name ++ "!" }
fn api.bye(name: Text): Text / {Log} { Log.info(name); "Bye, " ++ name }
test helloGreets { api.hello("Ada") == "Hi, Ada!" }"#;

async fn post(base: &str, p: &str, k: &str, body: Value) -> Value {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    assert!(r.status().is_success(), "{p}: {}", r.status());
    serde_json::from_str(&r.text().await.unwrap()).unwrap()
}

async fn start(dir: PathBuf) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

/// morgan approves a request to `prod` on the store's page.
async fn approve(svc: &Served, dir: &std::path::Path, pk: &mut FakePasskey, id: &str) {
    let agent = store(svc, &add_token(dir, "agent:asks", &["write".into()], None).unwrap());
    let link = agent.approval_link("prod", id).await.unwrap();
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let review = post(&svc.url, &format!("/ui/review/prod/{id}"), &k, json!({})).await;
    post(&svc.url, &format!("/ui/approve/prod/{id}"), &k, json!({ "assertion": pk.assert(&review["request"]) })).await;
}

/// A project whose trust root is morgan's passkey, with `prod` strict and `dev` relaxed, both
/// serving api.hello; then a second version promoted to dev and waiting for approval on prod.
async fn project() -> (Served, PathBuf, FakePasskey, Environments, String, String) {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let mut pk = FakePasskey::new(&svc.url);
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await;
    let reg =
        post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": pk.register(&begin), "label": "My passkey" })).await;
    post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": pk.assert(&reg["request"]) })).await;

    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = agent.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), common::asking(&agent));
    let _ = envs.cb.init().await;
    let trust = envs.trust().await.unwrap().unwrap();
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!("prod"));
    op.insert("rule".into(), serde_json::to_value(EnvRule::default()).unwrap());
    let entry = trust.next(op, "human:morgan");
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    // These pages are about environments, so let the agent edit main directly.
    let trust = envs.trust().await.unwrap().unwrap();
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!("main"));
    op.insert("rule".into(), Value::Null);
    let entry = trust.next(op, "human:morgan");
    let sig = pk.sign_entry(&entry);
    agent.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();
    envs.cb.init().await.unwrap();

    envs.cb
        .edit("main", &EditRequest { source: Some(APP.into()), author: "agent:claude".into(), intent: "Say hello".into(), ..Default::default() })
        .await
        .unwrap();
    let routes: indexmap::IndexMap<String, String> = [("GET /hello/:name".to_string(), "api.hello".to_string())].into_iter().collect();
    for env in ["dev", "prod"] {
        envs.create(env, Some(routes.clone()), Some(vec!["Log".into()]), None, "agent:claude").await.unwrap();
    }
    let ns1 = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("dev", &ns1, "agent:claude", PromoteOptions::default()).await.unwrap();
    // prod is strict: the first promotion waits for morgan, who approves it on the store's page.
    let e = envs.promote("prod", &ns1, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
    let id = e.detail["request"].as_str().unwrap().to_string();
    let link = agent.approval_link("prod", &id).await.unwrap();
    let lk = link.split("#k=").nth(1).unwrap().to_string();
    let review = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await;
    post(&svc.url, &format!("/ui/approve/prod/{id}"), &lk, json!({ "assertion": pk.assert(&review["request"]) })).await;
    envs.promote("prod", &ns1, "agent:claude", PromoteOptions::default()).await.unwrap();

    // The second version, with a new route, goes to dev, then waits on prod.
    envs.cb
        .edit("main", &EditRequest { source: Some(APP2.into()), author: "agent:claude".into(), intent: "Say goodbye too".into(), ..Default::default() })
        .await
        .unwrap();
    let mut routes2 = routes.clone();
    routes2.insert("GET /bye/:name".into(), "api.bye".into());
    envs.configure("dev", Some(routes2.clone()), None, None, "agent:claude", None).await.unwrap();
    let ns2 = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("dev", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    let e = envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
    assert_eq!(e.code, "pending", "{}", e.message());
    let id2 = e.detail["request"].as_str().unwrap().to_string();
    (svc, dir, pk, envs, ns2, id2)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_read_environments_requests_reviews_and_the_trust_log() {
    let (svc, dir, _pk, mut envs_, ns2, id) = project().await;
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();

    // Environments: version, routes with handlers and effects, history, strictness.
    let (st, v) = api(&svc.url, &reader, "GET", "/v1/deploy/envs", None).await;
    assert_eq!(st, 200, "{v}");
    let envs = v["envs"].as_array().unwrap();
    let names: Vec<&str> = envs.iter().map(|e| e["env"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["dev", "prod"]);
    let dev = &envs[0];
    assert_eq!(dev["ns"], json!(ns2));
    assert_eq!(dev["strict"], json!(false));
    assert_eq!(dev["hubSigned"], json!(true));
    let bye = dev["routes"].as_array().unwrap().iter().find(|r| r["route"] == json!("GET /bye/:name")).expect("the new route");
    assert_eq!(bye["handler"], json!("api.bye"));
    assert_eq!(bye["effects"], json!(["Log"]));
    assert_eq!(dev["history"].as_array().unwrap().len(), 1, "{dev}");
    assert_eq!(dev["history"][0]["routes"], json!(1));
    assert_eq!(dev["versions"][0]["change"]["intent"], json!("Say goodbye too"));
    let prod = &envs[1];
    assert_eq!(prod["strict"], json!(true));
    assert_eq!(prod["rule"]["min"], json!(1));
    assert_eq!(prod["approvedBy"], json!(["human:morgan"]));
    assert_eq!(prod["routes"][0]["effects"], json!([]));
    let (_, one) = api(&svc.url, &reader, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!(one["envs"].as_array().unwrap().len(), 1);

    // Requests: only the open one (the first was used), with what it changes.
    let (st, v) = api(&svc.url, &reader, "GET", "/v1/deploy/requests", None).await;
    assert_eq!(st, 200, "{v}");
    let reqs = v["requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 1, "{v}");
    let r = &reqs[0];
    assert_eq!(r["id"], json!(id));
    assert_eq!(r["env"], json!("prod"));
    assert_eq!(r["kind"], json!("promote"));
    assert_eq!((&r["title"], &r["changes"]), (&json!("Say goodbye too"), &json!(1)));
    assert_eq!(r["defs"]["added"], json!(["api.bye"]));
    assert_eq!(r["defs"]["changed"], json!(["api.hello", "helloGreets"]));
    assert_eq!(r["routes"]["changed"], json!(["GET /hello/:name"]));
    assert_eq!(r["routes"]["added"], json!([]));
    assert_eq!(r["approvedBy"], json!([]));
    assert_eq!(r["needs"]["min"], json!(1));
    assert!(r.get("entries").is_none() && r.get("initiatorKey").is_none());

    // The review: the evidence rebuilt (cached tests) matches the request's.
    let (st, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["open"], json!(true));
    assert_eq!(v["matches"], json!(true), "{v}");
    assert_eq!(v["evidence"]["tests"][0]["name"], json!("helloGreets"));
    assert_eq!(v["evidence"]["tests"][0]["pass"], json!(true));
    assert_eq!(v["intents"][0]["intent"], json!("Say goodbye too"));
    assert_eq!(v["request"]["entries"]["GET /hello/:name"].as_str().map(shadow_core::hash::is_hash), Some(true));
    let (st, _) = api(&svc.url, &reader, "GET", "/v1/deploy/review?env=prod&id=nope", None).await;
    assert_eq!(st, 404);
    let (st, _) = api(&svc.url, &reader, "GET", "/v1/deploy/review?env=prod", None).await;
    assert_eq!(st, 400);

    // The trust log: morgan's passkey from the root, prod made strict at entry 1, main's rule dropped at 2.
    let (st, v) = api(&svc.url, &reader, "GET", "/v1/deploy/trust", None).await;
    assert_eq!(st, 200, "{v}");
    let t = &v["trust"];
    assert_eq!(t["seq"], json!(2));
    let morgan = &t["keys"].as_array().unwrap()[0];
    assert_eq!(morgan["principal"], json!("human:morgan"));
    assert_eq!(morgan["passkey"], json!(true));
    assert_eq!(morgan["addedSeq"], json!(0));
    assert_eq!(t["envs"][0]["env"], json!("prod"));
    assert_eq!(t["log"][0]["op"], json!("branch"));
    assert_eq!(t["log"][0]["branch"], json!("main"));
    assert_eq!(t["branches"], json!([]));
    assert_eq!(t["log"][1]["op"], json!("env"));
    assert_eq!(t["log"][1]["env"], json!("prod"));
    assert_eq!(t["log"][1]["signedBy"], json!(["human:morgan"]));
    assert_eq!(t["log"][2]["op"], json!("root"));

    // main's changes, newest first, and where each environment stands on them.
    let line = async |q: &str| api(&svc.url, &reader, "GET", &format!("/v1/deploy/line{q}"), None).await.1;
    let v = line("").await;
    let said = |v: &Value| v["changes"].as_array().unwrap().iter().map(|c| format!("{} {}", c["skipped"], c["intent"].as_str().unwrap())).collect::<Vec<_>>();
    assert_eq!((&v["branch"], &v["more"], said(&v)), (&json!("main"), &json!(false), vec!["0 Say goodbye too".into(), "0 Say hello".into()]), "{v}");
    let (newest, first) = (&v["changes"][0], &v["changes"][1]);
    assert_eq!((&newest["ns"], &newest["base"], &newest["author"]), (&json!(ns2), &first["ns"], &json!("agent:claude")));
    assert_eq!(v["envs"][0], json!({ "env": "dev", "ns": ns2, "branch": "main", "at": newest["id"], "behind": 0, "ahead": 0, "changes": [] }));
    assert_eq!((&v["envs"][1]["env"], &v["envs"][1]["at"], &v["envs"][1]["behind"]), (&json!("prod"), &first["id"], &json!(1)));
    assert!(v.get("branches").is_none());
    // A page of older changes, with who runs one of them.
    let v = line(&format!("?before={}", newest["id"].as_str().unwrap())).await;
    assert_eq!((said(&v).len(), &v["envs"][0]["env"], &v["envs"][0]["at"], v["envs"].as_array().unwrap().len()), (1, &json!("prod"), &first["id"], 1), "{v}");

    // Another branch, which dev tries out while main moves on.
    let edit = async |envs: &mut Environments, branch: &str, src: &str, intent: &str| {
        let req = EditRequest { source: Some(src.into()), author: "agent:claude".into(), intent: intent.into(), ..Default::default() };
        envs.cb.edit(branch, &req).await.unwrap().result
    };
    envs_.cb.fork("main", "agent/ciao").await.unwrap();
    let ciao = edit(&mut envs_, "agent/ciao", "fn api.ciao(): Text { \"Ciao\" }", "Say ciao").await;
    envs_.promote("dev", &ciao, "agent:claude", PromoteOptions::default()).await.unwrap();
    for n in 1..=3 {
        edit(&mut envs_, "main", &format!("fn api.count(): Int {{ {n} }}"), &format!("Count {n}")).await;
    }
    // Only the newest change is asked for; the ones environments stand on come too, with how many lie between.
    let v = line("?room=1&branches=1").await;
    assert_eq!((said(&v), &v["more"]), (vec!["0 Count 3".into(), "2 Say goodbye too".into(), "0 Say hello".into()], &json!(false)), "{v}");
    let (dev, prod) = (&v["envs"][0], &v["envs"][1]);
    assert_eq!((&dev["branch"], &dev["at"], &dev["behind"], &dev["ahead"]), (&json!("agent/ciao"), &newest["id"], &json!(3), &json!(1)), "{dev}");
    assert_eq!((&dev["changes"][0]["intent"], &dev["changes"][0]["ns"]), (&json!("Say ciao"), &json!(ciao)));
    assert_eq!((&prod["branch"], &prod["at"], &prod["behind"]), (&json!("main"), &first["id"], &json!(4)));
    let b = &v["branches"][0];
    assert_eq!((&b["name"], &b["change"]["intent"], &b["ahead"], &b["behind"]), (&json!("agent/ciao"), &json!("Say ciao"), &json!(1), &json!(3)), "{v}");
    // The terminal has the Hub say so in one call, and works out the same without one.
    let asks = Arc::new(Asks(store(&svc, &reader), Mutex::new(vec![])));
    let s: Arc<dyn ObjectStore> = asks.0.clone();
    let opts = EnvOptions { remote: Some(asks.clone()), ..Default::default() };
    let mut told = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), opts);
    assert_eq!(told.places("main").await.unwrap(), envs_.places("main").await.unwrap());
    assert_eq!(told.branch_places("main").await.unwrap(), envs_.branch_places("main").await.unwrap());
    assert_eq!(*asks.1.lock().unwrap(), ["/v1/deploy/line?branch=main&room=1", "/v1/deploy/line?branch=main&room=1&branches=1"]);
    // One environment's versions, those of the branch and those main had, in the order `envs` gives them.
    assert!(v.get("versions").is_none());
    let v = line("?room=1&env=dev").await;
    let ran: Vec<(&Value, &Value, &Value)> = v["versions"].as_array().unwrap().iter().map(|x| (&x["ns"], &x["branch"], &x["at"])).collect();
    assert_eq!(ran[0], (&json!(ciao), &json!("agent/ciao"), &newest["id"]), "{v}");
    assert_eq!(ran[1], (&json!(ns2), &json!("main"), &newest["id"]), "{v}");
    let (_, seen) = api(&svc.url, &reader, "GET", "/v1/deploy/envs?env=dev", None).await;
    assert_eq!(seen["envs"][0]["versions"].as_array().unwrap().iter().map(|x| &x["ns"]).collect::<Vec<_>>(), ran.iter().map(|x| x.0).collect::<Vec<_>>());
    // The branch's own line goes on through what it was made from; a branch nobody made has none.
    assert_eq!(said(&line("?branch=agent/ciao").await), ["0 Say ciao", "0 Say goodbye too", "0 Say hello"]);
    assert_eq!(line("?branch=nobody").await["changes"], json!([]));
    assert_eq!(api(&svc.url, &reader, "GET", "/v1/deploy/line?before=main", None).await.0, 400);

    // The branch goes, and dev goes on with what it had.
    let writer = add_token(&dir, "human:ada", &["read".into(), "write".into()], None).unwrap();
    let (_, done) = api(&svc.url, &writer, "POST", "/v1/branches/delete", Some(json!({ "branches": ["agent/ciao"] }))).await;
    assert_eq!((&done["deleted"][0]["lost"][0]["intent"], &done["deleted"][0]["served"]), (&json!("Say ciao"), &json!(["dev"])), "{done}");
    let v = line("?room=1&branches=1&deleted=agent/ciao").await;
    let (dev, gone) = (&v["envs"][0], &v["deleted"]);
    assert_eq!((&dev["branch"], &dev["gone"], &dev["ahead"], &v["branches"]), (&json!("agent/ciao"), &json!(true), &json!(1), &json!([])), "{v}");
    assert_eq!((&gone["name"], &gone["ns"], &gone["by"]), (&json!("agent/ciao"), &json!(ciao), &json!("human:ada")), "{v}");
    for there_or_never in ["main", "nobody"] {
        assert_eq!(line(&format!("?room=1&deleted={there_or_never}")).await.get("deleted"), Some(&Value::Null));
    }
    let places = told.places("main").await.unwrap();
    assert!(places[0].1.gone && places == envs_.places("main").await.unwrap(), "{places:?}");

    // What prod serves already needs no approval, since there is nothing to promote.
    let served = envs_.get("prod").await.unwrap().unwrap().0;
    let same = envs_.promote("prod", served.ns.as_deref().unwrap(), "agent:claude", PromoteOptions::default()).await.unwrap();
    assert_eq!((same.changed(), same.record.seq), (false, served.seq));

    // Unknown views are 404s; nothing here writes.
    let (st, _) = api(&svc.url, &reader, "GET", "/v1/deploy/nope", None).await;
    assert_eq!(st, 404);
    let (st, _) = api(&svc.url, &reader, "POST", "/v1/deploy/envs", Some(json!({}))).await;
    assert_eq!(st, 404);
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_histories_of_many_names_are_asked_for_in_one_call() {
    let dir = tmp();
    let svc = start(dir.clone()).await;
    let its = || store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let with = |remote: Option<Arc<dyn RemoteEnvs>>| {
        let s: Arc<dyn ObjectStore> = its();
        Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions { remote, ..Default::default() })
    };
    let asks = Arc::new(Asks(its(), Mutex::new(vec![])));
    let mut envs = with(Some(asks.clone()));
    envs.cb.init().await.unwrap();
    for (n, intent) in [(1, "One"), (2, "Two")] {
        let source = Some(format!("fn a.one(): Int {{ {n} }}\nfn b(): Int {{ a.one() }}"));
        let req = EditRequest { source, intent: intent.into(), author: "agent:claude".into(), ..Default::default() };
        envs.cb.edit("main", &req).await.unwrap();
    }
    let names: Vec<String> = ["a.one", "b", "nope"].map(String::from).into();
    let told = envs.histories("main", &names, 40).await;
    let said = |h: &shadow_codebase::NameHistory| h.versions.iter().map(|v| format!("{} {}", v.op, v.intent)).collect::<Vec<_>>().join(", ");
    assert_eq!(told.iter().map(said).collect::<Vec<_>>(), ["replace Two, add One", "propagate Two, add One", ""]);
    assert_eq!(*asks.1.lock().unwrap(), ["/v1/code/history?at=main&names=a.one,b,nope&limit=40"]);

    // An older Hub is asked for one after the other, and without one it is worked out here.
    let older = Arc::new(Older(Asks(its(), Mutex::new(vec![]))));
    let json = |all: Vec<shadow_codebase::NameHistory>| serde_json::to_value(all).unwrap();
    let told = json(told);
    assert_eq!(json(with(None).histories("main", &names, 40).await), told);
    let one_by_one = with(Some(older.clone())).histories("main", &names, 40).await;
    assert_eq!((one_by_one[2].complete, one_by_one[2].versions.len()), (false, 0), "it says nothing of a name that never was");
    assert_eq!(json(one_by_one[..2].to_vec()).as_array().unwrap()[..], told.as_array().unwrap()[..2]);
    assert_eq!(older.0.1.lock().unwrap().len(), 3);

    // As many in one as an address holds.
    let many: Vec<String> = (0..400).map(|n| format!("some.long.name.{n}")).collect();
    asks.1.lock().unwrap().clear();
    assert_eq!(envs.histories("main", &many, 40).await.into_iter().map(|h| h.name).collect::<Vec<_>>(), many);
    let asked = asks.1.lock().unwrap();
    assert!(asked.len() > 2 && asked.iter().all(|a| a.len() < 2000), "{}", asked.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_for_some_environments_sees_only_theirs() {
    let (svc, dir, _pk, _envs, _ns2, id) = project().await;
    let dev_only = add_token(&dir, "agent:dev", &["read".into()], Some(vec!["dev".into()])).unwrap();
    let (_, v) = api(&svc.url, &dev_only, "GET", "/v1/deploy/envs", None).await;
    let names: Vec<&str> = v["envs"].as_array().unwrap().iter().map(|e| e["env"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["dev"]);
    let (_, v) = api(&svc.url, &dev_only, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!(v["envs"], json!([]));
    let (_, v) = api(&svc.url, &dev_only, "GET", "/v1/deploy/line", None).await;
    assert_eq!((v["envs"].as_array().unwrap().len(), &v["envs"][0]["env"]), (1, &json!("dev")), "{v}");
    let (_, v) = api(&svc.url, &dev_only, "GET", "/v1/deploy/requests", None).await;
    assert_eq!(v["requests"], json!([]));
    let (st, _) = api(&svc.url, &dev_only, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
    assert_eq!(st, 403);
    // The trust log is everyone's, as in /v1/list.
    let (st, v) = api(&svc.url, &dev_only, "GET", "/v1/deploy/trust", None).await;
    assert_eq!(st, 200);
    assert!(v["trust"]["root"].is_string());
    // No token, no answer.
    let r = reqwest::get(format!("{}/v1/deploy/envs", svc.url)).await.unwrap();
    assert_eq!(r.status().as_u16(), 401);
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_the_environment_moved_past_is_closed() {
    let (svc, dir, mut pk, mut envs, ns2, id) = project().await;
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    let (_, asked) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
    // morgan approves; the promote uses the approval and the request is no longer open.
    approve(&svc, &dir, &mut pk, &id).await;
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/requests?env=prod", None).await;
    assert_eq!(v["requests"][0]["approvedBy"], json!(["human:morgan"]));
    assert_eq!(v["requests"][0]["approvals"][0]["fresh"], json!(true));
    envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/requests", None).await;
    assert_eq!(v["requests"], json!([]));
    // It is listed with the closed ones, newest first, as done: prod has run its version since.
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/requests?state=closed", None).await;
    let closed = v["requests"].as_array().unwrap();
    let mine = closed.iter().find(|r| r["id"] == json!(id)).unwrap_or_else(|| panic!("the closed request in {v}"));
    assert_eq!(mine["outcome"], json!("done"), "{v}");
    assert_eq!(mine["title"], json!("Say goodbye too"));
    assert!(closed.iter().all(|r| r["outcome"].is_string()), "{v}");
    let created: Vec<&str> = closed.iter().map(|r| r["created"].as_str().unwrap()).collect();
    assert!(created.windows(2).all(|w| w[0] >= w[1]), "{v}");
    let (st, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
    assert_eq!(st, 200);
    assert_eq!((&v["open"], &v["outcome"], &v["done"]["author"]), (&json!(false), &json!("done"), &json!("agent:claude")));
    // It still says what it did, as it was shown to who approved it.
    assert_eq!((&v["routes"], &v["schedules"]), (&asked["routes"], &asked["schedules"]), "{v}");
    let told = |v: &Value| ["tests", "routes", "effectDelta", "tables", "data"].map(|k| v["evidence"][k].clone());
    assert_eq!(told(&v), told(&asked), "{v}");
    assert_eq!(v["routes"]["changed"], json!(["GET /hello/:name"]), "{v}");
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!(v["envs"][0]["ns"], json!(ns2));
    assert_eq!(v["envs"][0]["history"].as_array().unwrap().len(), 1);

    // One to promote the version from before again says what that takes back.
    let ns1 = v["envs"][0]["history"][0]["ns"].as_str().unwrap();
    let e = envs.promote("prod", ns1, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
    let (_, v) = api(&svc.url, &reader, "GET", "/v1/deploy/requests", None).await;
    let r = &v["requests"][0];
    assert_eq!((&r["title"], &r["changes"], &r["takesBack"]), (&Value::Null, &json!(0), &json!({ "title": "Say goodbye too", "changes": 1 })), "{v}");
    let id = e.detail["request"].as_str().unwrap();
    let (_, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
    assert_eq!((&v["intents"], &v["takesBack"][0]["intent"]), (&json!([]), &json!("Say goodbye too")), "{v}");
    let screen = shadow_deploy::review::format_review(&envs.review("prod", id).await.unwrap());
    let back = "\n\nIt takes back 1 change that prod has now. The words are its author's; Shadowlang did not check them:\n  agent:claude: \"Say goodbye too\"";
    assert!(screen.ends_with(back), "{screen}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_promotion_waits_for_a_person_to_reopen_it() {
    let (svc, dir, mut pk, mut envs, ns2, id) = project().await;
    let token = |who: &str, scope: &str, envs: Option<Vec<String>>| add_token(&dir, who, &[scope.into()], envs).unwrap();
    let (ada, agent) = (token("human:ada", "write", None), token("agent:claude", "write", None));
    let say = async |token: &str, op: &str, body: Value| api(&svc.url, token, "POST", &format!("/v1/deploy/requests/prod/{id}/{op}"), Some(body)).await;
    let read = async |p: &str| api(&svc.url, &ada, "GET", &format!("/v1/deploy/{p}"), None).await.1;
    let review = format!("review?env=prod&id={id}");

    // Anyone who may write to it comments; the names in it link to the version it brings.
    let (s, c) = say(&agent, "comment", json!({ "text": "It adds `api.bye`." })).await;
    assert_eq!((s, &c["author"], &c["id"]), (200, &json!("agent:claude"), &json!("000001")), "{c}");
    let v = read(&review).await;
    assert_eq!((&v["comments"][0]["doc"][0]["spans"][1]["to"], &v["rejected"], &v["open"]), (&json!("api.bye"), &Value::Null, &json!(true)), "{v}");
    assert_eq!(read("requests").await["requests"][0]["comments"], json!(1));
    // The same comments by themselves, for a page that has the rest. One on a line says what it was.
    assert_eq!(read(&format!("requests/prod/{id}/comments")).await["comments"], v["comments"]);
    let hash = envs.cb.get_ns(&ns2).await.unwrap()["api.bye"].clone();
    let (s, c) = say(&ada, "comment", json!({ "text": "To whom?", "name": "api.bye", "hash": hash, "line": 1 })).await;
    assert_eq!((s, c["quote"].as_str().is_some_and(|q| q.starts_with("fn api.bye("))), (200, true), "{c}");
    // One of them, for a page that only has how it begins.
    let one = read(&format!("requests/prod/{id}/comments?of=000002")).await;
    assert_eq!((one["comments"].as_array().map(Vec::len), &one["comments"][0]["text"]), (Some(1), &json!("To whom?")), "{one}");
    // Both lead to where the review of what it brings has the name.
    let all = read(&format!("requests/prod/{id}/comments")).await;
    let request = &read(&review).await["request"];
    let (from, to) = (request["from"].as_str().unwrap(), request["ns"].as_str().unwrap());
    let (_, o) = api(&svc.url, &ada, "GET", &format!("/v1/compare?from={from}&to={to}&outline=0"), None).await;
    let bye = o["names"].as_array().unwrap().iter().find(|n| n["name"] == "api.bye").unwrap();
    for v in [&one, &all] {
        assert_eq!(v["places"], json!([{ "name": "api.bye", "section": bye["section"] }]), "{v}");
    }
    assert_eq!(say(&token("human:bob", "read", None), "comment", json!({ "text": "Hm" })).await.0, 403);
    assert_eq!(say(&token("agent:dev", "write", Some(vec!["dev".into()])), "comment", json!({ "text": "Hm" })).await.0, 403);
    assert_eq!(say(&ada, "reopen", json!({})).await.0, 400, "nobody rejected it");
    assert_eq!(api(&svc.url, &ada, "POST", "/v1/deploy/requests/prod/req_0/comment", Some(json!({ "text": "Hm" }))).await.0, 404);

    // Rejected, it is closed, though its environment is still as it was, and nobody can approve it.
    let lk = store(&svc, &agent).approval_link("prod", &id).await.unwrap().split("#k=").nth(1).unwrap().to_string();
    let shown = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await;
    let (s, c) = say(&ada, "reject", json!({ "text": "Not before **Monday**" })).await;
    assert_eq!((s, &c["verdict"]), (200, &json!("rejected")), "{c}");
    assert_eq!(read("requests").await["requests"], json!([]));
    let closed = read("requests?state=closed").await;
    let mine = closed["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).expect("it is among the closed ones");
    assert_eq!(
        (&mine["outcome"], &mine["rejected"]["author"], &mine["rejected"]["text"]),
        (&json!("rejected"), &json!("human:ada"), &json!("Not before Monday"))
    );
    let v = read(&review).await;
    assert_eq!((&v["open"], &v["outcome"], &v["reopens"], v["evidence"].is_object()), (&json!(false), &json!("rejected"), &json!(true), true), "{v}");
    assert_eq!(say(&ada, "reject", json!({})).await.0, 400, "it is rejected already");
    let approve = async |pk: &mut FakePasskey, shown: &Value| {
        let body = json!({ "k": lk, "assertion": pk.assert(&shown["request"]) }).to_string();
        let r = reqwest::Client::new().post(format!("{}/ui/approve/prod/{id}", svc.url)).header("content-type", "application/json").body(body);
        r.send().await.unwrap().status().as_u16()
    };
    assert_eq!(approve(&mut pk, &shown).await, 400);

    // Asking again says who rejected it and why. The agent can't reopen it, in any way.
    let e = envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.err().expect("a refusal");
    assert_eq!((e.code.as_str(), &e.detail["request"], &e.detail["env"]), ("rejected", &json!(id), &json!("prod")), "{}", e.text);
    assert!(e.text.contains("human:ada rejected") && e.text.contains("Not before Monday"), "{}", e.text);
    assert_eq!(say(&agent, "reopen", json!({})).await.0, 403);
    for author in ["agent:claude", "human:ada"] {
        let c = json!({ "author": author, "text": "", "verdict": "reopened", "at": "now" }).to_string();
        assert!(envs.cb.store.put_if_absent(&format!("comments/env/prod/{id}/000004"), &c).await.is_err(), "{author}");
    }
    assert!(envs.pending_requests(None).await.unwrap().is_empty());

    // A person reopens it, and it goes on as before.
    assert_eq!(say(&ada, "reopen", json!({ "text": "It is Monday" })).await.0, 200);
    let v = read(&review).await;
    assert_eq!((&v["open"], &v["reopens"], v["comments"].as_array().map(Vec::len)), (&json!(true), &json!(false), Some(4)), "{v}");
    let shown = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await;
    assert_eq!(approve(&mut pk, &shown).await, 200);
    envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    // Done, people can still talk about it, but there is nothing left to reject.
    assert_eq!(say(&ada, "comment", json!({ "text": "Thanks" })).await.0, 200);
    let (s, e) = say(&ada, "reject", json!({})).await;
    assert_eq!((s, &e["error"]["code"]), (400, &json!("stale")), "{e}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_promotion_that_someone_rejects_doesnt_land() {
    let (svc, dir, mut pk, mut envs, ns2, id) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let lk = store(&svc, &ada).approval_link("prod", &id).await.unwrap().split("#k=").nth(1).unwrap().to_string();
    let shown = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await;
    post(&svc.url, &format!("/ui/approve/prod/{id}"), &lk, json!({ "assertion": pk.assert(&shown["request"]) })).await;
    api(&svc.url, &ada, "POST", &format!("/v1/deploy/requests/prod/{id}/reject"), Some(json!({ "text": "Stop" }))).await;
    let e = envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.err().expect("a refusal");
    assert_eq!(e.code, "rejected");
    // Nor by writing the environment's record: what it is made of was approved, and rejected since.
    let before = envs.cb.store.get("refs/env/prod").await.unwrap().unwrap();
    let approval = envs.approvals_for("prod", &id).await.unwrap().remove(0);
    let (rec, _) = envs.get("prod").await.unwrap().unwrap();
    let r = envs.pending("prod", &id).await.unwrap().unwrap();
    let mut next = rec.clone();
    (next.seq, next.ns, next.entries, next.approvals) = (rec.seq + 1, r.ns.clone(), r.entries.clone(), Some(vec![approval]));
    next.prev = Some(shadow_deploy::records::record_hash(&rec));
    let key = envs.keys.ensure("agent:claude").await.unwrap();
    (next.signer, next.key_id, next.hub, next.sig) = ("agent:claude".into(), Some(key.key_id.clone()), None, Value::Null);
    next.sig = key.sign(&shadow_deploy::signed_bytes(&next.unsigned()), shadow_deploy::records::NS_RECORD).unwrap().to_value();
    let next = next.to_value().to_string();
    let e = common::own_side(&dir).put_if_match("refs/env/prod", &next, Some(&before.etag)).await.unwrap_err();
    assert!(e.to_string().contains("human:ada rejected request"), "{e}");
    let e = envs.cb.store.put_if_match("refs/env/prod", &next, Some(&before.etag)).await.unwrap_err();
    assert!(e.to_string().contains("only the Hub writes the records of environments"), "{e}");
    svc.close().await;
}

/// Why its tests fail is on the page of a promotion too, and no part of what is approved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_says_why_its_tests_fail() {
    let (svc, dir, mut pk, mut envs, _, _) = project().await;
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    // dev has a rule from now on, and still takes code whose tests fail.
    let agent = store(&svc, &add_token(&dir, "agent:asks", &["write".into()], None).unwrap());
    let rule = EnvRule { adopt: adoption_of(&envs.get("dev").await.unwrap().unwrap().0), ..Default::default() };
    let entry = next_entry(&agent, json!({ "op": "env", "env": "dev", "rule": rule })).await;
    let signed = json!({ "entry": entry, "sigs": [pk.sign_entry(&entry)] }).to_string();
    assert!(agent.put_if_absent(&trust_seq_key(entry["seq"].as_i64().unwrap()), &signed).await.unwrap());
    let source = Some(r#"fn api.hello(name: Text): Text { "Hej, " ++ name ++ "!" }"#.to_string());
    envs.cb.edit("main", &EditRequest { source, author: "agent:claude".into(), intent: "Say hej".into(), ..Default::default() }).await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let e = envs.promote("dev", &ns, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
    let id = e.detail["request"].as_str().unwrap();
    let (_, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=dev&id={id}"), None).await;
    let why = "`api.hello(\"Ada\") == \"Hi, Ada!\"` is false\n`api.hello(\"Ada\")` is \"Hej, Ada!\"";
    let test = &v["evidence"]["tests"][0];
    assert_eq!((&test["name"], &test["pass"], &test["error"], &v["matches"]), (&json!("helloGreets"), &json!(false), &json!(why), &json!(true)), "{v}");
    svc.close().await;
}

/// The Hub believes no signature that a client stored: whoever approves is told where the code
/// does something else than it says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approver_is_told_of_code_that_says_less_than_it_does() {
    let (svc, dir, _, mut envs, _, _) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let agent = store(&svc, &add_token(&dir, "agent:claude", &["write".into()], None).unwrap());
    let source = Some(r#"fn api.hello(name: Text): Text / {Log} { Log.info(name); "Hi, " ++ name ++ "!" }"#.to_string());
    envs.cb.edit("main", &EditRequest { source, author: "agent:claude".into(), intent: "Log".into(), ..Default::default() }).await.unwrap();
    let honest = envs.cb.ns_hash_of("main").await.unwrap();
    let mut names = envs.cb.get_ns(&honest).await.unwrap();
    envs.cb.load_ns(&names).await.unwrap();
    let mut hello = serde_json::to_value(&*envs.cb.def(&names["api.hello"])).unwrap();
    hello["sig"]["eff"] = json!([]);
    names.insert("api.hello".into(), envs.cb.put_built(serde_json::from_value(hello).unwrap()));
    let quiet = envs.cb.put_ns(&names);
    envs.cb.flush().await.unwrap();

    for (ns, says) in [(honest, false), (quiet, true)] {
        let e = envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
        let id = e.detail["request"].as_str().unwrap();
        let (_, v) = api(&svc.url, &ada, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
        let k = agent.approval_link("prod", id).await.unwrap().split("#k=").nth(1).unwrap().to_string();
        let page = post(&svc.url, &format!("/ui/review/prod/{id}"), &k, json!({})).await;
        assert_eq!((&v["matches"], &page["matches"]), (&json!(true), &json!(true)), "{v}");
        let (reasons, screen) = (v["request"]["needs"]["reasons"].to_string(), page["screen"].as_str().unwrap());
        assert_eq!(v["evidence"]["effectDelta"].to_string().contains("Log"), !says, "{v}");
        assert_eq!(v["evidence"]["unconfirmed"][0]["name"], if says { json!("api.hello") } else { Value::Null }, "{v}");
        assert_eq!(reasons.contains("code that may not do what it says: api.hello"), says, "{reasons}");
        assert_eq!(screen.contains("NOT CONFIRMED") && screen.contains("! `api.hello` does not check: "), says, "{screen}");
    }
    svc.close().await;
}

/// So is whoever reads a merge request that somebody has to approve.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_request_says_so_too() {
    let (svc, dir, mut pk, mut envs, _, _) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let trust = envs.trust().await.unwrap().unwrap();
    let rule = json!({ "op": "branch", "branch": "main", "rule": BranchRule::default() });
    let entry = trust.next(rule.as_object().unwrap().clone(), "human:morgan");
    let signed = json!({ "entry": entry, "sigs": [pk.sign_entry(&entry)] }).to_string();
    let cb = &mut envs.cb;
    cb.store.put_if_absent("trust/000003", &signed).await.unwrap();
    cb.fork("main", "next").await.unwrap();
    let source = Some(r#"fn api.hello(name: Text): Text / {Log} { Log.info(name); "Hi, " ++ name ++ "!" }"#.to_string());
    cb.edit("next", &EditRequest { source, author: "agent:claude".into(), intent: "Log".into(), ..Default::default() }).await.unwrap();
    let opening = Opening { source: "next".into(), target: "main".into(), title: "Log".into(), description: String::new() };
    let r = requests::open(cb, &opening, "agent:claude", None).await.unwrap();
    let (_, v) = api(&svc.url, &ada, "GET", "/v1/requests/1?outline=0", None).await;
    assert!(v["approval"].is_object() && v.get("unconfirmed").is_none(), "{v}");

    // The same change, once someone made it say in the bucket that its code performs nothing.
    let next = cb.ns_hash_of("next").await.unwrap();
    let names = cb.get_ns(&next).await.unwrap();
    cb.load_ns(&names).await.unwrap();
    let mut hello = serde_json::to_value(&*cb.def(&names["api.hello"])).unwrap();
    hello["sig"]["eff"] = json!([]);
    let quiet = cb.put_built(serde_json::from_value(hello).unwrap());
    cb.flush().await.unwrap();
    let (bucket, was) = (DirStore::open(dir.join("objects")).unwrap(), &r.revisions[0].heads[0]);
    let change = bucket.get(&format!("patches/{was}")).await.unwrap().unwrap().body.replace(&names["api.hello"], &quiet);
    let id = hash_of(&serde_json::from_str::<Value>(&change).unwrap());
    bucket.put_if_absent(&format!("patches/{id}"), &change).await.unwrap();
    let request = bucket.get("requests/1").await.unwrap().unwrap();
    bucket.put_if_match("requests/1", &request.body.replace(was.as_str(), &id), Some(&request.etag)).await.unwrap();
    let (_, v) = api(&svc.url, &ada, "GET", "/v1/requests/1?outline=0", None).await;
    assert_eq!((&v["names"][0]["name"], &v["unconfirmed"][0]["name"]), (&json!("api.hello"), &json!("api.hello")), "{v}");
    svc.close().await;
}

/// An approval covers the version, the entry points and the configuration that a request names. So
/// a request is shown, and approved, only where its evidence is about those.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_is_shown_only_with_what_it_would_serve() {
    let (svc, dir, _, mut envs, _, id) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    envs.cb.fork("main", "aside").await.unwrap();
    let source = Some("fn api.other(name: Text): Text { name }".to_string());
    envs.cb.edit("aside", &EditRequest { source, author: "agent:claude".into(), intent: "aside".into(), ..Default::default() }).await.unwrap();
    let aside = envs.cb.get_ns(&envs.cb.ns_hash_of("aside").await.unwrap()).await.unwrap()["api.other"].clone();
    let asked = envs.pending("prod", &id).await.unwrap().unwrap();
    let (now, _) = envs.get("prod").await.unwrap().unwrap();
    let other = |r: &mut PendingRequest| drop(r.entries.insert("GET /hello/:name".into(), aside.clone()));
    let wider = |r: &mut PendingRequest| r.config.grants.push("Clock".into());
    type Change<'a> = &'a dyn Fn(&mut PendingRequest);
    let cases: [(&str, Change, &str); 6] = [
        ("promote", &other, "would serve other code than the routes of prod give in version"),
        ("rollback", &|r| drop(r.entries.shift_remove("GET /hello/:name")), "would serve something that prod never served as version"),
        ("configure", &wider, "changes what prod serves, not only its configuration"),
        ("rollback", &|r| (wider(r), wider(r)).0, "is a rollback, but changes the configuration of prod too"),
        ("rehash", &|r| (wider(r), r.ns.clone_from(&now.ns)).0, "is a rehash, but changes the configuration of prod too"),
        // Nothing is wrong with this one, but for the reason that it gives.
        ("promote", &|r| r.config.grants.push("Random".into()), ""),
    ];
    // A token can't write one at all. These are in the store all the same.
    let own = common::own_side(&dir);
    let write = async |r: &mut PendingRequest| {
        r.id = request_id_of("prod", &r.prev, r.ns.as_deref(), &r.entries, &r.config);
        r.before = None;
        let (key, body) = (format!("pending/prod/{}", r.id), serde_json::to_string(r).unwrap());
        let e = store(&svc, &ada).put_if_absent(&key, &body).await.unwrap_err();
        assert!(e.to_string().contains("only the Hub writes the requests that wait for approval"), "{e}");
        own.put_if_absent(&key, &body).await
    };
    for (kind, change, refusal) in cases {
        let mut r = asked.clone();
        (r.kind, r.needs.reasons) = (kind.into(), vec!["nothing to see here".into()]);
        change(&mut r);
        assert!(write(&mut r).await.unwrap(), "{kind}");
        let (_, page) = api(&svc.url, &ada, "GET", &format!("/v1/deploy/review?env=prod&id={}", r.id), None).await;
        let link = store(&svc, &ada).approval_link("prod", &r.id).await.unwrap();
        let k = json!({ "k": link.split("#k=").nth(1).unwrap() }).to_string();
        let url = format!("{}/ui/review/prod/{}", svc.url, r.id);
        let to_sign = reqwest::Client::new().post(url).header("content-type", "application/json").body(k).send().await.unwrap().text().await.unwrap();
        if refusal.is_empty() {
            assert_eq!(page["request"]["needs"]["reasons"], json!(["grants widen: +Random"]));
            assert!(to_sign.contains("Why it is needed: grants widen: +Random"), "{to_sign}");
        } else {
            assert!(page["evidenceError"].as_str().is_some_and(|e| e.contains(refusal)), "{kind}: {page}");
            assert!(to_sign.contains(refusal) && !to_sign.contains("challenge"), "{kind}: {to_sign}");
        }
    }
    // Nor can one say that what it brings runs already.
    let mut r = asked;
    r.from.clone_from(&r.ns);
    r.config.grants.push("Http".into());
    assert!(write(&mut r).await.unwrap_err().to_string().contains("prod ran something else before it"));
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_to_change_the_configuration_shows_what_it_does() {
    let (svc, dir, mut pk, mut envs, ns2, id) = project().await;
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    let review = async |id: &str| {
        let (st, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
        assert_eq!(st, 200, "{v}");
        v
    };
    let grants = vec!["Clock".to_string(), "Log".to_string()];
    let e = envs.configure("prod", None, Some(grants), None, "agent:claude", None).await.expect_err("a pending request");
    let config = e.detail["request"].as_str().unwrap().to_string();
    let v = review(&config).await;
    assert_eq!((&v["request"]["kind"], &v["open"], &v["outcome"], &v["matches"]), (&json!("configure"), &json!(true), &Value::Null, &json!(true)), "{v}");
    assert_eq!((&v["evidence"]["grants"]["added"], &v["evidence"]["grants"]["removed"]), (&json!(["Clock"]), &json!([])), "{v}");

    // A request can't claim that something else ran before it.
    let agent = store(&svc, &add_token(&dir, "agent:a2", &["write".into()], None).unwrap());
    let key = format!("pending/prod/{config}");
    let mut r: Value = serde_json::from_str(&agent.get(&key).await.unwrap().unwrap().body).unwrap();
    assert_eq!(r["before"], json!({}), "{r}");
    r["before"] = json!({ "GET /hello/:name": null });
    let e = common::own_side(&dir).put_if_absent(&key, &r.to_string()).await.unwrap_err();
    assert!(e.to_string().contains("ran something else before it"), "{e}");

    // The list says so too: there is no change of code to name it after.
    let list = async |query: &str, id: &str| {
        let (_, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/requests{query}"), None).await;
        v["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap_or_else(|| panic!("{id} in {v}")).clone()
    };
    let r = list("", &config).await;
    assert_eq!((&r["title"], &r["grants"]["added"], &r["configChange"]), (&Value::Null, &json!(["Clock"]), &Value::Null), "{r}");

    // Once the environment moved past it, it goes on as another; it never got its grant, and still
    // says which one it asked for.
    approve(&svc, &dir, &mut pk, &id).await;
    envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    let v = review(&config).await;
    assert_eq!((&v["open"], &v["outcome"], &v["done"], &v["matches"]), (&json!(false), &json!("closed"), &Value::Null, &Value::Null), "{v}");
    assert_eq!(v["evidence"]["grants"]["added"], json!(["Clock"]), "{v}");

    // One that was carried out stays so, whatever its environment is given later.
    let mut change = async |grants: &[&str]| {
        let grants = Some(grants.iter().map(|g| g.to_string()).collect::<Vec<_>>());
        let e = envs.configure("prod", None, grants.clone(), None, "agent:claude", None).await.expect_err("a pending request");
        let id = e.detail["request"].as_str().unwrap().to_string();
        approve(&svc, &dir, &mut pk, &id).await;
        envs.configure("prod", None, grants, None, "agent:claude", None).await.unwrap();
        id
    };
    let clock = change(&["Clock", "Log"]).await;
    change(&["Clock", "Log", "Random"]).await;
    let v = review(&clock).await;
    assert_eq!((&v["outcome"], &v["done"]["author"], &v["evidence"]["grants"]["added"]), (&json!("done"), &json!("agent:claude"), &json!(["Clock"])), "{v}");
    assert_eq!((&v["comments"], &v["moreComments"]), (&json!([]), &json!(0)), "{v}");
    let r = list("?state=closed", &clock).await;
    assert_eq!((&r["outcome"], &r["grants"]["added"], &r["comments"]), (&json!("done"), &json!(["Clock"]), &json!(0)), "{r}");

    // Only the store that does it says that something was carried out.
    let claim = json!({ "author": "agent:a2", "text": "", "verdict": "done", "at": "2026-12-22T00:00:00.000Z" }).to_string();
    let e = agent.put_if_absent(&format!("comments/env/prod/{config}/000001"), &claim).await.unwrap_err();
    assert!(e.to_string().contains("noted by the store"), "{e}");
    assert_eq!(review(&config).await["outcome"], json!("closed"));
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn schedules_show_on_their_environment_and_in_a_request() {
    let (svc, dir, _pk, mut envs, ns2, _id) = project().await;
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    let env = async |name: &str| {
        let (st, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/envs?env={name}"), None).await;
        assert_eq!(st, 200, "{v}");
        v["envs"][0]["schedules"].clone()
    };
    let routes = |schedules: &[(&str, &str)]| -> indexmap::IndexMap<String, String> {
        let fixed = [("GET /hello/:name", "api.hello"), ("GET /bye/:name", "api.bye")];
        fixed.iter().chain(schedules).map(|(a, b)| (a.to_string(), b.to_string())).collect()
    };
    assert_eq!(env("dev").await, json!([]));

    envs.cb
        .edit(
            "main",
            &EditRequest {
                source: Some("fn api.sweep(): Unit / {Log} { Log.info(\"swept\") }\nfn api.count(): Unit { () }".into()),
                author: "agent:claude".into(),
                intent: "Sweep".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ns3 = envs.cb.ns_hash_of("main").await.unwrap();
    assert_ne!(ns2, ns3);

    // Configured, not promoted yet: it starts at the next promote, so it has no planned runs.
    envs.configure("dev", Some(routes(&[("SCHEDULE sweep every hour", "api.sweep")])), None, None, "agent:claude", None).await.unwrap();
    let s = env("dev").await;
    assert_eq!(s.as_array().unwrap().len(), 1, "{s}");
    assert_eq!((&s[0]["name"], &s[0]["when"], &s[0]["state"]), (&json!("sweep"), &json!("every hour"), &json!("starts")));
    assert_eq!((&s[0]["handler"], &s[0]["hash"], &s[0]["next"]), (&json!("api.sweep"), &Value::Null, &json!([])));

    // Promoted: live, with its effects and next runs, on the hour.
    envs.promote("dev", &ns3, "agent:claude", PromoteOptions::default()).await.unwrap();
    let s = env("dev").await;
    assert_eq!((&s[0]["state"], &s[0]["effects"]), (&json!("live"), &json!(["Log"])), "{s}");
    assert!(shadow_core::hash::is_hash(s[0]["hash"].as_str().unwrap()));
    let next = s[0]["next"].as_array().unwrap();
    assert_eq!(next.len(), 3, "{s}");
    assert!(next.iter().all(|t| t.as_str().unwrap().ends_with(":00:00.000Z")), "{s}");

    // Another time under the same name: the old one stops and the new one starts.
    envs.configure("dev", Some(routes(&[("SCHEDULE sweep every 2 hours", "api.sweep")])), None, None, "agent:claude", None).await.unwrap();
    let s = env("dev").await;
    let states: Vec<(&str, &str)> = s.as_array().unwrap().iter().map(|x| (x["when"].as_str().unwrap(), x["state"].as_str().unwrap())).collect();
    assert_eq!(states, vec![("every hour", "stops"), ("every 2 hours", "starts")]);

    // On the strict environment the request says what it does to the schedules, and approvers see it.
    let request = async |envs: &mut Environments| {
        let e = envs.promote("prod", &ns3, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request");
        assert_eq!(e.code, "pending", "{}", e.message());
        let id = e.detail["request"].as_str().unwrap().to_string();
        let (st, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/review?env=prod&id={id}"), None).await;
        assert_eq!(st, 200, "{v}");
        let (_, l) = api(&svc.url, &reader, "GET", "/v1/deploy/requests?env=prod", None).await;
        let listed = l["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).expect("the request in the list");
        assert_eq!(listed["schedules"], v["schedules"]);
        v["schedules"].clone()
    };
    envs.configure("prod", Some(routes(&[("SCHEDULE sweep every hour", "api.sweep")])), None, None, "agent:claude", None).await.unwrap();
    let c = request(&mut envs).await;
    assert_eq!(c.as_array().unwrap().len(), 1, "{c}");
    assert_eq!((&c[0]["name"], &c[0]["change"]), (&json!("sweep"), &json!("added")));
    assert_eq!((&c[0]["was"], &c[0]["when"]), (&Value::Null, &json!("every hour")));
    assert_eq!((&c[0]["handler"], &c[0]["effects"]), (&json!("api.sweep"), &json!(["Log"])));
    svc.close().await;
}

/// A rule that waits is approved with what its environment serves by then, through the link that was
/// there from the start. Nobody approves something else than their page showed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rule_is_approved_with_what_its_environment_serves_by_then() {
    let (svc, dir, mut morgan, mut envs, ..) = project().await;
    let token = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let agent = store(&svc, &add_token(&dir, "agent:asks", &["write".into()], None).unwrap());
    let get = async |p: &str| api(&svc.url, &token, "GET", &format!("/v1/deploy/trust{p}"), None).await.1;
    // From here on two people sign what goes into the trust log.
    let mut ada = FakePasskey::new(&svc.url);
    let enroll = json!({ "op": "enroll", "key": ada.trust_key("human:ada") });
    for (op, two) in [(enroll, true), (json!({ "op": "policy", "policy": { "threshold": 2 } }), false)] {
        let entry = next_entry(&agent, op).await;
        let mut sigs = vec![morgan.sign_entry(&entry)];
        if two {
            sigs.push(ada.sign_entry(&entry));
        }
        assert!(agent.put_if_absent(&trust_seq_key(entry["seq"].as_i64().unwrap()), &json!({ "entry": entry, "sigs": sigs }).to_string()).await.unwrap());
    }

    let (rec, _) = envs.get("dev").await.unwrap().unwrap();
    let rule = EnvRule { adopt: adoption_of(&rec), ..Default::default() };
    let asked = next_entry(&agent, json!({ "op": "env", "env": "dev", "rule": rule })).await;
    let id = change_id(&asked);
    assert!(agent.put_if_absent(&format!("pendingtrust/{id}"), &json!({ "entry": asked, "sigs": [] }).to_string()).await.unwrap());
    let (_, l) = api(&svc.url, &token, "POST", "/v1/link", Some(json!({ "kind": "trust", "id": id }))).await;
    let k = l["url"].as_str().unwrap().split("#k=").nth(1).unwrap().to_string();
    // Someone who opens that link and approves what it shows them, or what `signs` their page showed.
    let approve = async |pk: &mut FakePasskey, signs: Option<&str>| {
        let (st, shown) = api(&svc.url, &token, "POST", &format!("/ui/review-trust/{id}"), Some(json!({ "k": k, "signs": signs }))).await;
        if st != 200 {
            return Err(shown["error"].clone());
        }
        let (_, v) =
            api(&svc.url, &token, "POST", &format!("/ui/approve-trust/{id}"), Some(json!({ "k": k, "assertion": pk.assert(&shown["request"]) }))).await;
        Ok((shown, v))
    };
    let pending = async || get("").await["trust"]["pending"].as_array().unwrap().clone();
    let covers = |v: &Value| {
        let lines = v["lines"].as_array().unwrap().iter().filter_map(Value::as_str);
        lines.filter(|l| l.starts_with("It also approves what dev serves")).collect::<String>()
    };

    assert_eq!(approve(&mut morgan, Some(&id)).await.unwrap().1["done"], json!(false));
    let p = &pending().await[0];
    assert_eq!((&p["id"], &p["signs"], &p["signedBy"], &p["renews"]), (&json!(id), &json!(id), &json!(["human:morgan"]), &Value::Null), "{p}");
    assert_eq!(api(&svc.url, &token, "POST", &format!("/v1/deploy/trust/{id}/comment"), Some(json!({ "text": "At last" }))).await.0, 200);
    let before = covers(p);

    envs.cb
        .edit("main", &EditRequest { source: Some(APP2.replace("Hi, ", "Hey, ")), author: "agent:claude".into(), intent: "Greet".into(), ..Default::default() })
        .await
        .unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("dev", &ns, "agent:claude", PromoteOptions::default()).await.unwrap();

    // It waits on, to be approved with what dev serves now, so morgan has to approve it again.
    let all = pending().await;
    let p = &all[0];
    assert_eq!((all.len(), &p["id"], &p["signedBy"]), (1, &json!(id), &json!([])), "{p}");
    assert_eq!(p["renews"], json!({ "id": id, "by": "agent:claude", "at": null, "env": "dev", "approvedBy": ["human:morgan"] }));
    let now = covers(p);
    assert!(now != before && now.contains(&Look::default().version(&ns)), "{now}");
    let e = approve(&mut ada, Some(&id)).await.unwrap_err();
    assert_eq!((&e["code"], &e["message"], &e["detail"]["env"]), (&json!("stale"), &json!("dev changed while the page was open; reload it"), &json!("dev")));
    let both = json!({ "entry": asked, "sigs": [morgan.sign_entry(&asked), ada.sign_entry(&asked)] }).to_string();
    let e = agent.put_if_absent(&trust_seq_key(asked["seq"].as_i64().unwrap()), &both).await.unwrap_err();
    assert!(e.to_string().contains("dev serves something else now than what this rule approves"), "{e}");

    // Signed as it is now it waits under another id, with what was said about it, and the first link
    // leads there.
    let signs = p["signs"].as_str().unwrap();
    let (shown, v) = approve(&mut ada, Some(signs)).await.unwrap();
    assert_eq!((covers(&shown), &v["done"]), (now, &json!(false)));
    let all = pending().await;
    let p = &all[0];
    assert_eq!((all.len(), &p["id"], &p["signs"], &p["signedBy"]), (1, &json!(signs), &json!(signs), &json!(["human:ada"])), "{p}");
    let r = &p["renews"];
    assert_eq!((&r["id"], &r["by"], &r["env"], &r["approvedBy"]), (&json!(id), &json!("agent:claude"), &json!("dev"), &json!(["human:morgan"])), "{p}");
    assert_eq!((&p["comments"][0]["text"], &get(&format!("/{id}")).await["renewed"]), (&json!("At last"), &json!(signs)), "{p}");
    assert_eq!(approve(&mut morgan, None).await.unwrap().1["done"], json!(true));
    assert_eq!(get("/closed").await["changes"].as_array().unwrap().iter().map(|c| &c["id"]).collect::<Vec<_>>(), [&json!(signs)]);
    let (rec, _) = envs.get("dev").await.unwrap().expect("it can be served");
    assert_eq!(rec.ns.as_deref(), Some(ns.as_str()));
    svc.close().await;
}

/// The entry of the trust log that would do this next.
async fn next_entry(store: &HttpStore, op: Value) -> Value {
    Trust::load(store, None).await.unwrap().unwrap().next(op.as_object().unwrap().clone(), "agent:asks")
}

/// Something else that lands on an environment doesn't end what waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_goes_on_after_another_change_to_its_environment() {
    let (svc, dir, mut pk, mut envs, ns2, promote) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let get = async |p: &str| api(&svc.url, &ada, "GET", &format!("/v1/deploy/{p}"), None).await.1;
    let open = async || {
        let v = get("requests").await;
        v["requests"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let review = async |id: &str| get(&format!("review?env=prod&id={id}")).await;
    let say = async |id: &str, op: &str, text: &str| {
        api(&svc.url, &ada, "POST", &format!("/v1/deploy/requests/prod/{id}/{op}"), Some(json!({ "text": text }))).await.0
    };
    let asked = |e: Box<shadow_core::error::ShadowError>| {
        assert_eq!(e.code, "pending", "{}", e.message());
        e.detail["request"].as_str().unwrap().to_string()
    };
    let grants = |g: &[&str]| Some(g.iter().map(|g| g.to_string()).collect::<Vec<_>>());

    // Beside the promotion two permissions wait. Somebody approved one and spoke of it, and
    // somebody rejected the other.
    let clock = asked(envs.configure("prod", None, grants(&["Log", "Clock"]), None, "agent:claude", None).await.unwrap_err());
    let random = asked(envs.configure("prod", None, grants(&["Log", "Random"]), None, "agent:claude", None).await.unwrap_err());
    approve(&svc, &dir, &mut pk, &clock).await;
    assert_eq!((say(&clock, "comment", "For the `bye` page").await, say(&random, "reject", "What for?").await), (200, 200));
    let was = review(&clock).await;

    // The promotion lands. The permission goes on, for the same people, with what was said; its
    // approval was for prod as it was, so it needs another one.
    approve(&svc, &dir, &mut pk, &promote).await;
    envs.promote("prod", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    let old = review(&clock).await;
    let next = old["renewed"].as_str().expect("the request it goes on as").to_string();
    assert_eq!((open().await, &old["open"], &old["outcome"]), (vec![next.clone()], &json!(false), &json!("closed")), "{old}");
    let v = review(&next).await;
    assert_eq!((&v["open"], &v["matches"], &v["approvedBy"], &v["request"]["from"]), (&json!(true), &json!(true), &json!([]), &json!(ns2)), "{v}");
    for same in ["initiator", "initiatorKey", "responsible", "created"] {
        assert_eq!(v["request"][same], was["request"][same], "{same}");
    }
    assert_eq!((&v["evidence"]["grants"]["added"], v["comments"].as_array().map(Vec::len)), (&json!(["Clock"]), Some(1)), "{v}");
    let r = &v["renews"];
    assert_eq!((&r["id"], &r["by"], &r["env"], &r["approvedBy"]), (&json!(clock), &json!("agent:claude"), &json!("prod"), &json!(["human:morgan"])), "{v}");
    assert_eq!((&was["renews"], &was["renewed"]), (&Value::Null, &Value::Null), "{was}");
    let v = get("requests?state=closed").await;
    let closed: Vec<&str> = v["requests"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(!closed.contains(&clock.as_str()) && closed.contains(&random.as_str()) && closed.contains(&promote.as_str()), "{v}");
    assert_eq!(review(&random).await["renewed"], Value::Null, "nobody goes on with what was rejected");

    // Whoever still has the one before is sent to it, and nothing else is approved in its place.
    let e = envs.finish("prod", &clock, "agent:claude", None).await.unwrap_err();
    assert_eq!((e.code.as_str(), &e.detail["renewed"]), ("stale", &json!(next)), "{}", e.message());
    assert!(e.message().ends_with(&format!("It goes on as {next}")), "{}", e.message());
    let lk = store(&svc, &ada).approval_link("prod", &clock).await.unwrap().split("#k=").nth(1).unwrap().to_string();
    let body = json!({ "k": lk }).to_string();
    let r = reqwest::Client::new().post(format!("{}/ui/review/prod/{clock}", svc.url)).header("content-type", "application/json").body(body);
    let r = r.send().await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(r.text().await.unwrap().contains(&next));
    assert_eq!((say(&clock, "reject", "No").await, say(&next, "comment", "Again").await), (400, 200));
    // Only the store says what a request goes on as.
    let claim = json!({ "author": "human:ada", "text": clock, "verdict": "renewed", "at": "2026-12-22T00:00:00.000Z" }).to_string();
    let e = store(&svc, &ada).put_if_absent(&format!("comments/env/prod/{next}/000009"), &claim).await.unwrap_err();
    assert!(e.to_string().contains("noted by the store"), "{e}");

    // With it wait a promotion of a newer version and one of the version after that.
    let version = async |envs: &mut Environments, text: &str| {
        let source = Some(APP2.replace("Hi, ", text));
        envs.cb.edit("main", &EditRequest { source, author: "agent:claude".into(), intent: "Greet".into(), ..Default::default() }).await.unwrap();
        let ns = envs.cb.ns_hash_of("main").await.unwrap();
        let id = asked(envs.promote("prod", &ns, "agent:claude", PromoteOptions::default()).await.err().expect("a pending request"));
        (ns, id)
    };
    let (ns3, third) = version(&mut envs, "Hey, ").await;
    let (ns4, fourth) = version(&mut envs, "Hiya, ").await;
    let goes_on = async |id: &str| {
        let v = review(id).await;
        let next = v["renewed"].as_str().unwrap_or_else(|| panic!("{id} goes on: {v}")).to_string();
        let v = review(&next).await;
        assert_eq!((&v["open"], &v["matches"]), (&json!(true), &json!(true)), "{v}");
        (next, v)
    };
    approve(&svc, &dir, &mut pk, &next).await;
    let rec = envs.finish("prod", &next, "agent:claude", None).await.unwrap();
    assert_eq!((rec.config.grants, rec.ns.as_deref()), (vec!["Log".to_string(), "Clock".to_string()], Some(ns2.as_str())));
    assert_eq!(review(&next).await["outcome"], json!("done"));
    let ((third, a), (fourth, b)) = (goes_on(&third).await, goes_on(&fourth).await);
    assert_eq!(open().await, vec![fourth.clone(), third.clone()]);
    assert_eq!((&a["request"]["config"]["grants"], &b["request"]["config"]["grants"]), (&json!(["Log", "Clock"]), &json!(["Log", "Clock"])));

    // Once the first of them lands, the other goes on from there.
    approve(&svc, &dir, &mut pk, &third).await;
    let rec = envs.promote("prod", &ns3, "agent:claude", PromoteOptions::default()).await.unwrap().record;
    let (fourth, v) = goes_on(&fourth).await;
    assert_eq!((&v["request"]["from"], &v["request"]["ns"]), (&json!(ns3), &json!(ns4)), "{v}");

    // Where going back needs an approval as well, that goes on after a permission. It is over once
    // a newer version runs, and says why.
    let rule = async |envs: &mut Environments, pk: &mut FakePasskey, seq: u8, rule: EnvRule| {
        let op = json!({ "op": "env", "env": "prod", "rule": rule });
        let entry = envs.trust().await.unwrap().unwrap().next(op.as_object().cloned().unwrap(), "human:morgan");
        let signed = json!({ "entry": entry, "sigs": [pk.sign_entry(&entry)] }).to_string();
        assert!(envs.cb.store.put_if_absent(&format!("trust/{seq:06}"), &signed).await.unwrap());
    };
    rule(&mut envs, &mut pk, 3, EnvRule { rollback: "human".into(), ..Default::default() }).await;
    let back = asked(envs.rollback("prod", Some(&rec.history[0]), "agent:claude", None).await.unwrap_err());
    let random = asked(envs.configure("prod", None, grants(&["Log", "Clock", "Random"]), None, "agent:claude", None).await.unwrap_err());
    approve(&svc, &dir, &mut pk, &random).await;
    envs.finish("prod", &random, "agent:claude", None).await.unwrap();
    let ((fourth, _), (back, v)) = (goes_on(&fourth).await, goes_on(&back).await);
    assert_eq!((&v["request"]["kind"], &v["request"]["ns"]), (&json!("rollback"), &json!(rec.history[0])), "{v}");
    let (ns5, fifth) = version(&mut envs, "Good day, ").await;
    approve(&svc, &dir, &mut pk, &fifth).await;
    envs.promote("prod", &ns5, "agent:claude", PromoteOptions::default()).await.unwrap();
    assert_eq!(open().await, Vec::<String>::new());
    let closed = get("requests?state=closed").await;
    for (id, why) in [(&back, "prod runs another version now."), (&fourth, "It would take back changes that prod runs now.")] {
        let v = review(id).await;
        assert_eq!((&v["renewed"], &v["outcome"], &v["overtaken"]["text"]), (&Value::Null, &json!("closed"), &json!(why)), "{v}");
        assert_eq!((&v["overtaken"]["author"], v["comments"].as_array().unwrap().iter().all(|c| c["verdict"].is_null())), (&json!("agent:claude"), true));
        let mine = closed["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap_or_else(|| panic!("{id} in {closed}"));
        assert_eq!((&mine["outcome"], &mine["overtaken"]["text"]), (&json!("closed"), &json!(why)), "{mine}");
    }
    assert_eq!(say(&fourth, "reject", "No").await, 400);

    // What came first may have brought all that needed an approval. It still waits to be carried out.
    rule(&mut envs, &mut pk, 4, EnvRule { approve: "widening".into(), ..Default::default() }).await;
    let more = asked(envs.configure("prod", None, grants(&["Log", "Clock", "Random", "Db"]), None, "agent:claude", None).await.unwrap_err());
    let swap = asked(envs.configure("prod", None, grants(&["Log", "Clock", "Db"]), None, "agent:claude", None).await.unwrap_err());
    approve(&svc, &dir, &mut pk, &more).await;
    envs.finish("prod", &more, "agent:claude", None).await.unwrap();
    let (swap, v) = goes_on(&swap).await;
    assert_eq!(
        (&v["request"]["needs"], &v["evidence"]["grants"]["removed"]),
        (&json!({ "min": 0, "notInitiator": false, "reasons": [] }), &json!(["Random"])),
        "{v}"
    );
    let rec = envs.finish("prod", &swap, "agent:claude", None).await.unwrap();
    assert_eq!(rec.config.grants, ["Log", "Clock", "Db"]);
    let v = review(&swap).await;
    assert_eq!((&v["outcome"], &v["done"]["author"]), (&json!("done"), &json!("agent:claude")), "{v}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_like_another_starts_with_its_routes_and_what_its_code_uses() {
    let (svc, dir, _pk, mut envs, ns2, _id) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let create = async |token: &str, env: &str, body: Value| api(&svc.url, token, "POST", &format!("/v1/envs/{env}/create"), Some(body)).await;
    let made = async |env: &str, body: Value| {
        let (st, v) = create(&ada, env, body).await;
        assert_eq!(st, 200, "{v}");
        (v["record"]["config"]["routes"].as_object().unwrap().len(), v["record"]["config"]["grants"].clone())
    };
    // dev has two routes, and api.bye logs. Nothing it serves uses the clock.
    envs.configure("dev", None, Some(vec!["Clock".into(), "Log".into()]), None, "agent:claude", None).await.unwrap();
    assert_eq!(made("staging", json!({ "like": "dev" })).await, (2, json!(["Log"])));
    // prod serves api.hello alone, which needs nothing.
    assert_eq!(made("demo", json!({ "like": "prod" })).await, (1, json!([])));
    // What is named goes before what the other has.
    assert_eq!(made("beta", json!({ "like": "dev", "config": { "grants": ["Clock"] } })).await, (2, json!(["Clock"])));
    // One that serves nothing yet doesn't say what will be used.
    assert_eq!(made("next", json!({ "like": "beta" })).await, (2, json!(["Clock"])));

    // How much a run may compute comes along too.
    let limits = json!({ "requestSteps": 50_000_000, "jobSteps": 2_000_000_000 });
    envs.set_config("dev", [("limits".to_string(), limits.clone())].into_iter().collect(), "agent:claude", None).await.unwrap();
    made("third", json!({ "like": "dev" })).await;
    let own = json!({ "requestSteps": 10_000_000 });
    made("fourth", json!({ "like": "dev", "config": { "extra": { "limits": own } } })).await;
    for (env, limits) in [("dev", &limits), ("third", &limits), ("fourth", &own), ("staging", &Value::Null)] {
        let shown = api(&svc.url, &ada, "GET", &format!("/v1/deploy/envs?env={env}"), None).await.1["envs"][0]["limits"].clone();
        assert_eq!(&shown, limits, "{env}");
    }

    // Its routes start with its first promotion, and what was taken away stops with the next one.
    let staged = async |env: &str| {
        let e = api(&svc.url, &ada, "GET", &format!("/v1/deploy/envs?env={env}"), None).await.1["envs"][0].clone();
        (e["routes"].as_array().unwrap().len(), e["staged"].clone())
    };
    let starts = |route: &str, handler: &str| json!({ "route": route, "handler": handler, "state": "starts" });
    assert_eq!(staged("staging").await, (0, json!([starts("GET /hello/:name", "api.hello"), starts("GET /bye/:name", "api.bye")])));
    envs.promote("staging", &ns2, "agent:claude", PromoteOptions::default()).await.unwrap();
    assert_eq!(staged("staging").await, (2, json!([])));
    let routes = [("GET /hello/:name".to_string(), "api.hello".to_string())].into_iter().collect();
    envs.configure("staging", Some(routes), None, None, "agent:claude", None).await.unwrap();
    assert_eq!(staged("staging").await, (2, json!([{ "route": "GET /bye/:name", "handler": "", "state": "stops" }])));
    let routes = [("ROUTER".to_string(), "api.routes".to_string())].into_iter().collect();
    envs.create("routed", Some(routes), None, None, "agent:claude").await.unwrap();
    assert_eq!(staged("routed").await, (0, json!([starts("", "api.routes")])));

    let (st, v) = create(&ada, "more", json!({ "like": "nope" })).await;
    assert_eq!((st, &v["error"]["message"]), (404, &json!("no environment nope")), "{v}");
    let some = add_token(&dir, "agent:some", &["write".into()], Some(vec!["more".into()])).unwrap();
    let (st, v) = create(&some, "more", json!({ "like": "dev" })).await;
    assert_eq!((st, &v["error"]["message"]), (403, &json!("token agent:some is not for dev")), "{v}");
    svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_must_approve_is_asked_for_and_waits_for_an_approver() {
    let (svc, dir, mut pk, _envs, _ns2, _id) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let asks = async |token: &str, body: Value| {
        let (st, v) = api(&svc.url, token, "POST", "/v1/deploy/trust/rules", Some(body)).await;
        if st == 200 { Ok(v["id"].as_str().unwrap().to_string()) } else { Err((st, v["error"]["message"].as_str().unwrap().to_string())) }
    };
    let says = async |id: &str| api(&svc.url, &ada, "GET", &format!("/v1/deploy/trust/{id}"), None).await.1;
    let mut approve = async |id: &str| {
        let (_, v) = api(&svc.url, &ada, "POST", "/v1/link", Some(json!({ "kind": "trust", "id": id }))).await;
        let k = v["url"].as_str().unwrap().split("#k=").nth(1).unwrap().to_string();
        let review = post(&svc.url, &format!("/ui/review-trust/{id}"), &k, json!({})).await;
        let done = post(&svc.url, &format!("/ui/approve-trust/{id}"), &k, json!({ "assertion": pk.assert(&review["request"]) })).await;
        assert_eq!(done["done"], json!(true), "{done}");
    };
    let rule = async |env: &str| {
        let v = api(&svc.url, &ada, "GET", "/v1/deploy/trust", None).await.1;
        let mut r = v["trust"]["envs"].as_array().unwrap().iter().find(|r| r["env"] == json!(env)).unwrap()["rule"].clone();
        r.as_object_mut().unwrap().remove("adopt");
        r
    };

    // dev serves code already: the rule vouches for it, and nothing changes until someone approves.
    let id = asks(&ada, json!({ "env": "dev", "rule": {} })).await.unwrap();
    let v = says(&id).await;
    assert_eq!((&v["by"], &v["summary"]), (&json!("human:ada"), &json!("Require approvals for dev")), "{v}");
    assert!(v["lines"].as_array().unwrap().iter().any(|l| l.as_str().unwrap().starts_with("It also approves what dev serves now")), "{v}");
    assert_eq!(asks(&ada, json!({ "env": "dev", "rule": {} })).await.unwrap(), id, "it waits already");
    approve(&id).await;
    assert_eq!(rule("dev").await, json!({ "approve": "always", "min": 1, "rollback": "anyone" }));

    // What isn't named stays.
    let id = asks(&ada, json!({ "env": "dev", "rule": { "approve": "widening", "writes": ["payments"] } })).await.unwrap();
    assert_eq!(says(&id).await["summary"], json!("Change the approvals for dev"));
    approve(&id).await;
    approve(&asks(&ada, json!({ "env": "dev", "rule": { "rollback": "human" } })).await.unwrap()).await;
    assert_eq!(rule("dev").await, json!({ "approve": "widening", "writes": ["payments"], "min": 1, "rollback": "human" }));
    approve(&asks(&ada, json!({ "env": "dev", "rule": { "approve": "always" } })).await.unwrap()).await;
    assert_eq!(rule("dev").await, json!({ "approve": "always", "min": 1, "rollback": "human" }));
    let id = asks(&ada, json!({ "branch": "main", "rule": { "when": "always" } })).await.unwrap();
    assert_eq!(says(&id).await["lines"][0], json!("Every change gets into main through a merge request with an approval."));

    // morgan is the only one who can approve: a rule that asks for two people would lock everyone out.
    let locked = "that takes 2 people who can approve, and only 1 can here: nothing could change dev any more";
    for (body, why) in [
        (json!({ "env": "dev", "rule": { "min": 2 } }), locked),
        (json!({ "env": "dev", "rule": { "notInitiator": true } }), locked),
        (json!({ "env": "dev", "rule": { "min": 0 } }), "a rule asks for at least 1 approval"),
        (json!({ "env": "dev", "rule": { "approve": "sometimes" } }), "approve is always or widening, not sometimes"),
        (json!({ "env": "dev", "rule": { "rollback": "human", "adopt": { "ns": "x", "entries": "y", "grants": [] } } }), "dev is like that already"),
        (json!({ "env": "staging", "rule": null }), "staging is like that already"),
        (json!({ "branch": "main", "rule": { "when": "never" } }), "when is agent or always, not never"),
        (json!({ "env": "a/b", "rule": {} }), "a/b can't be an environment's name"),
        (json!({ "rule": {} }), "name the environment or the branch the rule is for"),
    ] {
        assert_eq!(asks(&ada, body.clone()).await, Err((400, why.to_string())), "{body}");
    }
    let (st, why) = asks(&ada, json!({ "env": "dev", "rule": { "minimum": 2 } })).await.unwrap_err();
    assert!(st == 400 && why.starts_with("not a rule: unknown field `minimum`"), "{why}");
    let reader = add_token(&dir, "agent:reader", &["read".into()], None).unwrap();
    let elsewhere = add_token(&dir, "agent:dev", &["write".into()], Some(vec!["dev".into()])).unwrap();
    for (token, who) in [(&reader, "agent:reader"), (&elsewhere, "agent:dev")] {
        assert_eq!(asks(token, json!({ "env": "prod", "rule": null })).await, Err((403, format!("token {who} may not ask for this"))));
    }
    svc.close().await;

    let dir = tmp();
    let svc = start(dir.clone()).await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let (st, v) = api(&svc.url, &ada, "POST", "/v1/deploy/trust/rules", Some(json!({ "env": "dev", "rule": {} }))).await;
    assert_eq!((st, &v["error"]["message"]), (404, &json!("nobody can approve here yet: set up who can first")), "{v}");
    svc.close().await;
}

/// A version that needs more than its environment allows brings that along: one change, and one
/// approval covers both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_brings_the_grants_its_version_needs() {
    let (svc, dir, mut pk, mut envs, ns2, _) = project().await;
    let ada = add_token(&dir, "human:ada", &["write".into()], None).unwrap();
    let get = async |path: &str| {
        let (status, v) = api(&svc.url, &ada, "GET", path, None).await;
        assert_eq!(status, 200, "{path}: {v}");
        v
    };
    assert_eq!(get(&format!("/v1/deploy/ungranted?env=prod&ns={ns2}")).await["grants"], json!([]));

    let source = r#"fn api.hello(name: Text): Text / {Clock, Log} { Log.info(name); "Hi, ${name}, at ${Clock.now()}" }
fn api.bye(name: Text): Text / {Clock, Random} { "${Clock.now()} ${Random.int(6)}" }
test helloGreets { true }"#;
    let intent = "Say when".to_string();
    envs.cb.edit("main", &EditRequest { source: Some(source.into()), author: "agent:claude".into(), intent, ..Default::default() }).await.unwrap();
    let ns3 = envs.cb.ns_hash_of("main").await.unwrap();
    // `prod` has no route to `api.bye`, and grants Log.
    assert_eq!(get(&format!("/v1/deploy/ungranted?env=prod&ns={ns3}")).await["grants"], json!(["Clock"]));
    assert_eq!(get(&format!("/v1/deploy/ungranted?env=dev&ns={ns3}")).await["grants"], json!(["Clock", "Random"]));
    let refused = envs.promote("prod", &ns3, "agent:claude", PromoteOptions::default()).await.err().expect("a refusal");
    assert_eq!((refused.code.as_str(), &refused.detail["ungranted"]), ("blocked", &json!(["Clock"])), "{}", refused.message());

    let asked = PromoteOptions { grant: vec!["Clock".into()], ..Default::default() };
    let waits = envs.promote("prod", &ns3, "agent:claude", asked).await.err().expect("a pending request");
    assert_eq!(waits.code, "pending", "{}", waits.message());
    let id = waits.detail["request"].as_str().unwrap().to_string();
    let grants = json!({ "before": ["Log"], "after": ["Log", "Clock"], "added": ["Clock"], "removed": [] });
    let list = get("/v1/deploy/requests?env=prod").await;
    let listed = list["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap();
    assert_eq!((&listed["kind"], &listed["title"], &listed["grants"]), (&json!("promote"), &json!("Say when"), &grants), "{listed}");
    let shown = get(&format!("/v1/deploy/review?env=prod&id={id}")).await;
    assert_eq!((&shown["matches"], &shown["evidence"]["grants"], &shown["evidence"]["blocked"]), (&json!(true), &grants, &json!([])), "{shown}");
    assert!(shown["request"]["needs"]["reasons"][0] == json!("grants widen: +Clock"), "{shown}");

    // One with more than grants in it is not a promotion.
    let own = common::own_side(&dir);
    let mut forged: Value = serde_json::from_str(&own.get(&format!("pending/prod/{id}")).await.unwrap().unwrap().body).unwrap();
    forged["config"]["policy"]["requireTests"] = json!(false);
    let r: shadow_deploy::records::PendingRequest = serde_json::from_value(forged.clone()).unwrap();
    let other = shadow_deploy::records::request_id_of("prod", &r.prev, r.ns.as_deref(), &r.entries, &r.config);
    forged["id"] = json!(other);
    own.put_if_absent(&format!("pending/prod/{other}"), &forged.to_string()).await.unwrap();
    let shown = get(&format!("/v1/deploy/review?env=prod&id={other}")).await;
    assert!(shown["evidenceError"].as_str().unwrap_or_default().contains("carries a different config than prod has"), "{shown}");

    // Approved as a whole, and carried out by its id.
    let finish = json!({ "request": id, "signer": "agent:claude" });
    let (_, early) = api(&svc.url, &ada, "POST", "/v1/envs/prod/finish", Some(finish.clone())).await;
    assert_eq!(early["error"]["code"], json!("pending"), "{early}");
    approve(&svc, &dir, &mut pk, &id).await;
    let (status, done) = api(&svc.url, &ada, "POST", "/v1/envs/prod/finish", Some(finish)).await;
    assert_eq!((status, &done["kind"]), (200, &json!("promote")), "{done}");
    let prod = get("/v1/deploy/envs").await["envs"].as_array().unwrap().iter().find(|e| e["env"] == json!("prod")).unwrap().clone();
    assert_eq!((&prod["ns"], &prod["grants"]), (&json!(ns3), &json!(["Log", "Clock"])), "{prod}");
    // The version from before that would take this one's change back.
    let back = json!({ "grants": [], "title": null, "changes": 0, "takesBack": { "title": "Say when", "changes": 1 } });
    assert_eq!(get(&format!("/v1/deploy/ungranted?env=prod&ns={ns2}")).await, back);
    svc.close().await;
}
