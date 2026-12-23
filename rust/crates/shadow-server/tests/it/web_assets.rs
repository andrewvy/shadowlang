//! Source assets (step A1): `asset name = "path"` keeps the file in the code
//! store by its hash, markup turns an asset into its URL, and the server answers that URL with
//! the bytes, cached for good. Only assets the code declares are served.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
asset logo = "ui/logo.svg"
asset site = "ui/site.css"

fn home(): Response {
  Response.html(200, <main><img src={logo} alt="logo" /><link rel="stylesheet" href={site} /></main>)
}

fn info(): Text { Asset.mediaType(logo) ++ " " ++ Int.toText(Asset.size(site)) }
"#;

const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><rect width=\"8\" height=\"8\"/></svg>";
const CSS: &[u8] = b"main { color: red }\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declared_assets_are_served_by_hash_with_immutable_caching() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(APP.into()),
        author: "agent:a".into(),
        intent: "assets".into(),
        assets: vec![("ui/logo.svg".into(), SVG.to_vec()), ("ui/site.css".into(), CSS.to_vec())],
        ..Default::default()
    };
    envs.cb.edit("main", &req).await.unwrap();

    // Without the file, the edit says which one is missing.
    let missing = EditRequest { source: Some("asset other = \"ui/other.png\"\n".into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = envs.cb.edit("main", &missing).await.unwrap_err();
    assert!(e.message().contains("ui/other.png was not sent"), "{}", e.message());

    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = [("GET /", "home")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Log::none()).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();

    let page = c.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    let svg_sha = shadow_core::asset::sha256_hex(SVG);
    let css_sha = shadow_core::asset::sha256_hex(CSS);
    let svg_url = format!("/_shadow/a/{svg_sha}.svg");
    let css_url = format!("/_shadow/a/{css_sha}.css");
    assert!(page.contains(&format!("src=\"{svg_url}\"")) && page.contains(&format!("href=\"{css_url}\"")), "{page}");

    let r = c.get(format!("{base}{css_url}")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
    assert_eq!(r.headers()["content-type"], "text/css; charset=utf-8");
    assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    assert_eq!(r.bytes().await.unwrap().as_ref(), CSS);

    // An SVG opened on its own runs nothing.
    let r = c.get(format!("{base}{svg_url}")).send().await.unwrap();
    assert!(r.headers()["content-security-policy"].to_str().unwrap().starts_with("sandbox"));
    assert_eq!(r.bytes().await.unwrap().as_ref(), SVG);

    // The wrong extension, an undeclared hash and a malformed name are all 404s.
    for path in [format!("/_shadow/a/{css_sha}.js"), format!("/_shadow/a/{}.css", "0".repeat(64)), "/_shadow/a/abc.css".to_string()] {
        assert_eq!(c.get(format!("{base}{path}")).send().await.unwrap().status().as_u16(), 404, "{path}");
    }

    // An asset object whose bytes do not match its key is refused by the store check.
    assert!(shadow_core::verify::check_object(&format!("assets/{svg_sha}"), &shadow_core::asset::asset_body("text/css", CSS)).is_err());
    srv.stop().await;
}
