//! What runs an environment: its servers say so themselves, with each read of its record.

use crate::common::{api, asking, get, tmp};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::storehost::StorePlug;
use shadow_codestore::tenancy::{HubOptions, StoreHost, StoreProject};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::log::Log;
use shadow_db::Database;
use shadow_db::driver::open_database;
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::keys::Keyring;
use shadow_deploy::secrets;
use shadow_server::codestore::{CodeStoreCaller, CodeStoreHost, CodeStoreRequest};
use shadow_server::tells::Tells;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::ObjectStore;
use shadow_store::http::{HttpStore, SERVING};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A store with an environment, `prod`, and who deploys to it.
struct Prod {
    svc: Served,
    dir: PathBuf,
    keys: PathBuf,
    hub: Arc<HttpStore>,
    envs: Environments,
    admin: String,
}

fn envs_as(svc: &Served, keys: &Path, token: String) -> (Arc<HttpStore>, Environments) {
    let hub = Arc::new(HttpStore::new(&svc.url, Some(token), true).unwrap());
    let store: Arc<dyn ObjectStore> = hub.clone();
    let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(keys.to_path_buf(), store).unwrap(), asking(&hub));
    (hub, envs)
}

impl Prod {
    /// Its first version has this code, with `home` behind `GET /`.
    async fn new(source: &str) -> (Prod, (String, i64)) {
        let (dir, keys) = (tmp(), tmp());
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap();
        let token = |scope: &str| add_token(&dir, "human:morgan", &[scope.into()], None).unwrap();
        let (hub, mut envs) = envs_as(&svc, &keys, token("write"));
        envs.cb.init().await.unwrap();
        let mut it = Prod { admin: token("admin"), svc, dir, keys, hub, envs };
        it.edit(source).await;
        let routes = [("GET /".to_string(), "home".to_string())].into_iter().collect();
        it.envs.create("prod", Some(routes), Some(vec!["Db".into()]), None, "human:morgan").await.unwrap();
        let one = it.promote().await;
        (it, one)
    }

    async fn edit(&mut self, source: &str) {
        let req = EditRequest { source: Some(source.into()), author: "human:morgan".into(), intent: "x".into(), ..Default::default() };
        self.envs.cb.edit("main", &req).await.unwrap();
    }

    /// The version that main has now, and the number of the record that has it.
    async fn promote(&mut self) -> (String, i64) {
        let ns = self.envs.cb.ns_hash_of("main").await.unwrap();
        let seq = self.envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap().record.seq;
        (ns, seq)
    }

    /// A server of it.
    async fn serve(&self, db: Option<Box<dyn Database>>) -> Server {
        let (its, envs) = envs_as(&self.svc, &self.keys, add_token(&self.dir, "runtime:web1", &["runtime".into()], None).unwrap());
        let tells = Tells { hub: its.clone(), host: "vm".into(), at: None, shared: false };
        let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 50, tells: Some(tells), db, ..Default::default() };
        serve(Codebase::new(its), envs, "prod", opts, Log::none()).await.unwrap()
    }

    async fn servers(&self) -> Value {
        api(&self.svc.url, &self.admin, "GET", "/v1/deploy/servers?env=prod", None).await.1["servers"].clone()
    }

    /// Until the store lists these.
    async fn lists(&self, want: Value) {
        for _ in 0..100 {
            if self.servers().await == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{} instead of {want}", self.servers().await);
    }
}

/// The server as the store lists it: what it serves, the newest record that it has read, and why it
/// goes on without that one.
fn on(srv: &Server, (ns, seq): &(String, i64), newest: i64, stays: Value) -> Value {
    let at = format!("http://localhost:{}", srv.addr.port());
    json!([{ "name": "web1", "by": "runtime:web1", "host": "vm", "ns": ns, "seq": seq, "at": at, "shared": false, "newest": newest, "stays": stays }])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_tells_its_hub_which_version_it_runs_and_why_it_stays_on_it() {
    let (mut prod, one) = Prod::new(r#"fn home(): Text { "one" }"#).await;
    assert_eq!(prod.servers().await, json!([]));
    let srv = prod.serve(None).await;
    prod.lists(on(&srv, &one, one.1, Value::Null)).await;
    prod.edit(r#"fn home(): Text { "two" }"#).await;
    let two = prod.promote().await;
    prod.lists(on(&srv, &two, two.1, Value::Null)).await;

    // Prod gets a secret, sealed to a key that this server doesn't have.
    let (_, public) = secrets::generate();
    let set = |k: &str, v: Value| [(k.to_string(), v)].into_iter().collect();
    prod.envs.set_config("prod", set("secretsKey", json!(format!("{}{public}", secrets::KEY_PREFIX))), "human:morgan", None).await.unwrap();
    let (body, digest) = secrets::seal(&public, "prod", "apiKey", b"sk_1").unwrap();
    prod.hub.put_if_absent(&secrets::object_key("prod", &digest), &body).await.unwrap();
    let sealed = json!({ "apiKey": { "hash": digest, "for": ["https://api.example.com"], "by": "human:morgan", "at": 1 } });
    // Naming the key changed nothing that it needs one for.
    let two = (two.0, two.1 + 1);
    prod.lists(on(&srv, &two, two.1, Value::Null)).await;
    prod.envs.set_config("prod", set("secrets", sealed), "human:morgan", None).await.unwrap();
    prod.lists(on(&srv, &two, two.1 + 1, json!("secrets"))).await;
    prod.edit(r#"fn home(): Text { "three" }"#).await;
    let three = prod.promote().await;
    let stays = on(&srv, &two, three.1, json!("secrets"));
    prod.lists(stays.clone()).await;
    // The environment's own view has the same.
    let (_, view) = api(&prod.svc.url, &prod.admin, "GET", "/v1/deploy/envs?env=prod", None).await;
    assert_eq!((&view["envs"][0]["ns"], &view["envs"][0]["servers"]), (&json!(three.0), &stays));

    // Only those who may see the environment are told.
    let dev = add_token(&prod.dir, "agent:claude", &["read".into()], Some(vec!["dev".into()])).unwrap();
    assert_eq!(api(&prod.svc.url, &dev, "GET", "/v1/deploy/servers?env=prod", None).await.0, 403);
    srv.stop().await;
    prod.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_serves_an_environment_that_is_not_there() {
    let (mut prod, _) = Prod::new(r#"fn home(): Text { "one" }"#).await;
    let web1 = add_token(&prod.dir, "runtime:web1", &["runtime".into()], None).unwrap();
    let url = prod.svc.url.clone();
    let record = format!("{url}/v1/o/refs/env/beta");
    let asks = || get(&record, Some(&web1));
    assert_eq!(asks().await.status, 404);
    prod.envs.create("beta", None, None, None, "human:morgan").await.unwrap();
    let servers = || api(&url, &prod.admin, "GET", "/v1/deploy/servers?env=beta", None);
    assert_eq!(servers().await.1["servers"], json!([]));
    assert_eq!(asks().await.status, 200);
    assert_eq!(servers().await.1["servers"], json!([{ "name": "web1", "by": "runtime:web1" }]));
    prod.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_cannot_change_its_tables_says_why_and_goes_on() {
    let (mut prod, one) = Prod::new(
        r#"
        type Link = { url: Text }
        table links: Table<Int, Link>
        fn home(): Text / {Db} {
          let n = Table.count(links) + 1;
          Table.put(links, n, Link { url: "https://same" });
          Int.toText(n)
        }"#,
    )
    .await;
    let db = open_database(&format!("sqlite:{}", prod.dir.join("app.db").display()), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let srv = prod.serve(Some(db)).await;
    let home = async || reqwest::get(format!("http://{}/", srv.addr)).await.unwrap().text().await.unwrap();
    assert_eq!([home().await, home().await], ["1", "2"]);

    // The next version says that no two links may have the same address.
    prod.edit(
        r#"
        type Plan = { rule: Text, paths: List<List<Text>> }
        fn unique(path: List<Text>): TableRule<Int, Link> { TableRule { plan: Json.from(Plan { rule: "unique", paths: [path] }), tables: [] } }
        #[unique(["url"])]
        table links: Table<Int, Link>"#,
    )
    .await;
    let two = prod.promote().await;
    let mut stays = on(&srv, &one, two.1, json!("tables"));
    stays[0]["why"] = json!("table links: 2 rows have the same `url` as another row, and the new version says that no two may");
    prod.lists(stays).await;
    assert_eq!(home().await, "3");
    srv.stop().await;
    prod.svc.close().await;
}

/// As the Hub has it: a program in front, which knows where a request comes from.
#[tokio::test]
async fn a_server_in_a_cloud_is_listed_with_the_address_its_hub_sees() {
    let host = Arc::new(StoreHost::open(HubOptions { dir: tmp(), public_url: Some("http://hub.test".into()), ..Default::default() }).await.unwrap());
    let store = StoreProject { id: "0123456789abcdef0123456789abcdef".into(), org: "acme".into(), name: "app".into(), ..Default::default() }.store();
    host.create(&store).await.unwrap();
    let plug = StorePlug(host.clone());
    let ask = async |method: &str, path: &str, who: &str, scope: &str, headers: Vec<(String, String)>| {
        let caller = CodeStoreCaller { principal: who.into(), scopes: vec![scope.into()], ..Default::default() };
        let req = CodeStoreRequest {
            method: method.into(),
            path: path.into(),
            headers,
            store: Some(store.clone()),
            caller: Some(caller),
            client_ip: "1.2.3.4".into(),
            ..Default::default()
        };
        plug.serve(req).await.into_body().collect().await.unwrap().to_bytes()
    };
    let says = json!({ "host": "vm", "at": "http://*:8080", "shared": true }).to_string();
    let made: Value = serde_json::from_slice(&ask("POST", "/v1/envs/prod/create", "human:morgan", "write", vec![]).await).unwrap();
    assert_eq!(made["record"]["env"], json!("prod"));
    ask("GET", "/v1/o/refs/env/prod", "runtime:web1", "runtime", vec![(SERVING.into(), says)]).await;
    let all: Value = serde_json::from_slice(&ask("GET", "/v1/deploy/servers?env=prod", "human:morgan", "read", vec![]).await).unwrap();
    assert_eq!(all["servers"][0]["at"], json!("http://1.2.3.4:8080"), "{all}");
    host.close().await;
}
