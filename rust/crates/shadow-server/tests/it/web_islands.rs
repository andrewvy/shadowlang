//! Islands (`Island.of`): promote makes their scripts and refuses one that can't run in a browser, and the server has them at
//! an address of their own.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_runtime::value::{AssetVal, Value, to_json};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const BILL: &str = include_str!("../../../../../examples/tutorial/18-islands.shd");

/// An engine that is mostly nothing, so that it is worth compressing.
fn echo() -> Vec<u8> {
    [include_bytes!("../../../shadow-libs/tests/it/live/echo.wasm").to_vec(), [vec![0, 0x90, 0x4e, 1, b'x'], vec![0; 9998]].concat()].concat()
}

/// A page with an island that reads a hash, which a browser script can't make.
const HASHED: &str = r#"
fn h.init(n: Int): Int { n }
fn h.update(n: Int, by: Int): Int { n + by }
fn h.view(n: Int): Html<Int> { <button on:click={1}>{Hash.of(Json.from(n))}</button> }
fn h.page(): Response { Response.html(200, Html.page("h", Island.of(h.init, h.update, h.view, 1))) }

fn other.view(m: Bill): Html<BillMsg> { <b>{Json.encode(m)}</b> }
fn more.view(m: Bill): Html<BillMsg> { <i>{Json.encode(m)}</i> }

fn css(n: Int): Asset<Css> / {Derive} { Css.of("b { width: ${n}px }") }
asset engine = "echo.wasm"
fn asks(): Response { Response.html(200, <p live-engine={engine}></p>) }
fn styled(): Response { Response.html(200, <link rel="stylesheet" href={Derived.of(css, 1)}/>) }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promote_makes_the_scripts_of_islands_and_the_server_has_them() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(format!("{BILL}{HASHED}")),
        author: "agent:a".into(),
        intent: "islands".into(),
        assets: vec![("echo.wasm".into(), echo())],
        ..Default::default()
    };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    for r in envs.run_tests(&ns).await.unwrap() {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }
    let routes = |all: &[(&str, &str)]| Some(all.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect());

    envs.create("bad", routes(&[("GET /h", "h.page")]), None, None, "human:morgan").await.unwrap();
    let blocked = format!("{:?}", envs.promote("bad", &h, "human:morgan", PromoteOptions::default()).await.err());
    assert!(blocked.contains("this can't run in a browser") && blocked.contains("Hash.of"), "{blocked}");

    envs.create("prod", routes(&[("GET /bill", "bill.page"), ("GET /styled", "styled"), ("GET /asks", "asks")]), None, None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Log::none()).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let get = async |path: &str| reqwest::get(format!("{base}{path}")).await.unwrap();
    let key = |page: &str, prefix: &str| {
        let at = page.find(prefix).unwrap_or_else(|| panic!("{prefix} in {page}")) + prefix.len();
        page[at..at + 64].to_string()
    };

    // The page has the first view, and the script is there from the first ask on.
    let r = get("/bill").await;
    assert!(r.headers()["content-security-policy"].to_str().unwrap().contains("'strict-dynamic'"));
    let page = r.text().await.unwrap();
    assert!(page.contains("Ada: 30.00") && page.contains(r#"input="[&quot;Ada&quot;,&quot;Grace&quot;]""#), "{page}");
    let island = key(&page, "/_shadow/i/");
    let r = get(&format!("/_shadow/i/{island}")).await;
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/javascript"));
    assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert!(r.text().await.unwrap().contains("use strict"));

    // Only islands are there: the page's script may add what is at such an address, so nothing else can be. And the other
    // way round, and an address nobody linked.
    let styled = key(&get("/styled").await.text().await.unwrap(), "/_shadow/d/");
    assert_eq!(get(&format!("/_shadow/d/{styled}")).await.status().as_u16(), 200);
    for path in [format!("/_shadow/i/{styled}"), format!("/_shadow/d/{island}"), format!("/_shadow/i/{}", "0".repeat(64))] {
        assert_eq!(get(&path).await.status().as_u16(), 404, "{path}");
    }

    // An engine is an asset, which is sent compressed. What it runs in has a policy of its own: no other page may run one.
    let asks = get("/asks").await.text().await.unwrap();
    let engine = key(&asks, "/_shadow/a/");
    assert!(asks.contains(&format!("live-engine=\"/_shadow/a/{engine}.wasm\"")), "{asks}");
    let client = reqwest::Client::new();
    for (coding, small) in [("br", true), ("gzip", true), ("identity", false), ("br", true)] {
        let r = client.get(format!("{base}/_shadow/a/{engine}.wasm")).header("accept-encoding", coding).send().await.unwrap();
        assert_eq!((r.status().as_u16(), &r.headers()["content-type"]), (200, &"application/wasm".parse().unwrap()));
        assert_eq!(r.headers().get("content-encoding").map(|v| v.to_str().unwrap()), small.then_some(coding));
        let body = r.bytes().await.unwrap();
        assert_eq!(body.len() < 1000, small, "{coding}: {}", body.len());
        if !small {
            assert_eq!(body, echo());
        }
    }
    let r = get(shadow_runtime::html::ENGINE_PATH).await;
    assert_eq!(r.headers()["content-security-policy"], "default-src 'none'; script-src 'wasm-unsafe-eval'; connect-src 'self'");
    assert!(r.headers()["content-type"].to_str().unwrap().starts_with("text/javascript"));
    assert!(r.text().await.unwrap().contains("onmessage"));
    assert!(!shadow_runtime::html::csp().contains("wasm"), "a page itself runs none");

    // A script that promote didn't make, as after an update of the server: the server makes it from the code, whatever
    // someone else wrote into the environment's data.
    let forged = b"alert(1)";
    let sha = shadow_core::asset::sha256_hex(forged);
    let meta = shadow_core::asset::sniff("island.js", forged).unwrap();
    let asset = |h: &str| to_json(&Value::Asset(Arc::new(AssetVal { h: h.into(), meta: meta.clone() }))).to_string();
    for (view, kept) in [("other.view", asset(shadow_runtime::island::ASSET)), ("more.view", asset("picture"))] {
        let recipe = shadow_runtime::island::recipe(&ns["bill.init"], &ns["bill.update"], &ns[view]).unwrap();
        for (key, body) in [
            (format!("outputs/{sha}"), shadow_core::asset::asset_body(&meta.media, forged)),
            (format!("derived/{}", recipe.hex()), kept),
            (format!("recipes/{}", recipe.hex()), serde_json::json!({ "work": recipe.work, "input": to_json(&recipe.input) }).to_string()),
        ] {
            store.put_if_absent(&format!("data/prod/{key}"), &body).await.unwrap();
        }
        let path = format!("/_shadow/i/{}", recipe.hex());
        let mut tries = 0;
        let script = loop {
            let r = get(&path).await;
            if r.status().as_u16() == 200 {
                break r.text().await.unwrap();
            }
            assert!(r.status().as_u16() == 503 && tries < 300, "{view}: {:?}", r.status());
            tries += 1;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        };
        assert!(script.contains("use strict") && !script.contains("alert(1)"), "{view}: {script}");
    }
    srv.stop().await;
}
