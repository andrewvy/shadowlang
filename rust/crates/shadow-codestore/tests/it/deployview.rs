//! `/v1/deploy/*`: the views of a project's environments, promotion requests and trust log that
//! the Hub's web pages show, and what people say about a promotion.

use crate::common;

use common::{FakePasskey, api, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::{EnvRule, Keyring, Sign};
use shadow_store::ObjectStore;
use shadow_store::http::HttpStore;
use std::path::PathBuf;
use std::sync::Arc;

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
    serve_store(ServeStoreOptions { dir, port: 0, log: Some(Arc::new(|_: &str| {})), ..Default::default() }).await.unwrap()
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
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions::default());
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

    // Unknown views are 404s; nothing here writes.
    let (st, _) = api(&svc.url, &reader, "GET", "/v1/deploy/nope", None).await;
    assert_eq!(st, 404);
    let (st, _) = api(&svc.url, &reader, "POST", "/v1/deploy/envs", Some(json!({}))).await;
    assert_eq!(st, 404);
    svc.close().await;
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
    let e = envs.cb.store.put_if_match("refs/env/prod", &next.to_value().to_string(), Some(&before.etag)).await.unwrap_err();
    assert!(e.to_string().contains("human:ada rejected request"), "{e}");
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
    let e = agent.put_if_absent(&key, &r.to_string()).await.unwrap_err();
    assert!(e.to_string().contains("ran something else before it"), "{e}");

    // The list says so too: there is no change of code to name it after.
    let list = async |query: &str, id: &str| {
        let (_, v) = api(&svc.url, &reader, "GET", &format!("/v1/deploy/requests{query}"), None).await;
        v["requests"].as_array().unwrap().iter().find(|r| r["id"] == json!(id)).unwrap_or_else(|| panic!("{id} in {v}")).clone()
    };
    let r = list("", &config).await;
    assert_eq!((&r["title"], &r["grants"]["added"], &r["configChange"]), (&Value::Null, &json!(["Clock"]), &Value::Null), "{r}");

    // Once the environment moved past it, it is closed; it never got its grant, and still says
    // which one it asked for.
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
