//! HTTP/2 over TLS, with HTTP/1.1 on the same port: `shadow serve --tls-cert c.pem --tls-key k.pem`.

use crate::web;
use shadow_codebase::Codebase;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_server::server::Tls;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

fn corpus() -> serde_json::Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/serve.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// A self-signed certificate for localhost: (cert PEM, key PEM).
fn self_signed() -> (String, String) {
    let c = rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
    (c.cert.pem(), c.key_pair.serialize_pem())
}

async fn start(tls: Option<Tls>) -> Result<(Server, tempfile::TempDir), std::io::Error> {
    let c = corpus();
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in c["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let store: Arc<dyn ObjectStore> = mem;
    let dir = tempfile::tempdir().unwrap();
    let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path(), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, tls, ..Default::default() };
    let srv = serve(Codebase::new(store), envs, "live", opts, Log::none()).await?;
    Ok((srv, dir))
}

/// A client that trusts only `cert`, and finds localhost at the server's address.
fn client(cert: &str, srv: &Server, http1: bool) -> reqwest::Client {
    let b = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap())
        .resolve("localhost", srv.addr);
    let b = if http1 { b.http1_only() } else { b };
    b.build().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http2_over_tls_with_http1_on_the_same_port() {
    let (cert, key) = self_signed();
    let (srv, _dir) = start(Some(Tls { cert: cert.clone().into_bytes(), key: key.into_bytes() })).await.unwrap();
    let url = format!("https://localhost:{}/chat/whoami", srv.addr.port());

    let r = client(&cert, &srv, false).get(&url).send().await.unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_2);
    assert_eq!(r.status(), 200);
    assert!(r.headers().contains_key("x-shadow-ns"));
    assert_eq!(r.text().await.unwrap(), "guest");

    let r = client(&cert, &srv, true).get(&url).header("cookie", "name=ada").send().await.unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_11);
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "ada");

    // Many requests on one HTTP/2 connection at once.
    let h2 = client(&cert, &srv, false);
    let all = futures::future::join_all((0..20).map(|_| {
        let (h2, url) = (h2.clone(), url.clone());
        async move { h2.get(&url).send().await.unwrap().text().await.unwrap() }
    }))
    .await;
    assert!(all.iter().all(|b| b == "guest"), "{all:?}");

    // Plain HTTP on the TLS port gets nothing it can read.
    let plain = reqwest::Client::new().get(format!("http://127.0.0.1:{}/chat/whoami", srv.addr.port())).send().await;
    assert!(plain.map(|r| !r.status().is_success()).unwrap_or(true));

    // A client that does not trust the certificate is refused.
    let strict = reqwest::Client::builder().use_rustls_tls().resolve("localhost", srv.addr).build().unwrap();
    assert!(strict.get(&url).send().await.is_err());

    srv.stop().await;
}

/// Browsers send each cookie in a header of its own over HTTP/2, where the host is no header. A
/// program sees the same request whichever way it came.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_has_its_cookies_and_its_host_over_http2_too() {
    const APP: &str = r#"
type Seen = { theme: Option<Text>, session: Option<Text>, lang: Option<Text>, tags: Option<Text>, host: Option<Text> }
fn seen(req: Request): Seen {
  let cookie = fn(name: Text) => Request.cookie(req, name);
  Seen { theme: cookie("theme"), session: cookie("session"), lang: cookie("lang"), tags: Request.header(req, "x-tag"), host: Request.header(req, "host") }
}
"#;
    let routes = &[("GET /seen", "seen")];
    let (cert, key) = self_signed();
    let tls = Some(Tls { cert: cert.clone().into_bytes(), key: key.into_bytes() });
    let (secure, _dir) = web::serve_app(APP, routes, ServeOptions { tls, ..web::local() }).await;
    let (plain, _dir) = web::serve_app(APP, routes, web::local()).await;
    let h2 = reqwest::Client::builder().http2_prior_knowledge().build().unwrap();
    for (client, site, version) in [
        (client(&cert, &secure, false), format!("https://localhost:{}", secure.addr.port()), reqwest::Version::HTTP_2),
        (client(&cert, &secure, true), format!("https://localhost:{}", secure.addr.port()), reqwest::Version::HTTP_11),
        (h2, format!("http://{}", plain.addr), reqwest::Version::HTTP_2),
        (reqwest::Client::new(), format!("http://{}", plain.addr), reqwest::Version::HTTP_11),
    ] {
        let sent = [("cookie", "theme=dark"), ("cookie", "session=s1; lang=en"), ("x-tag", "a"), ("x-tag", "b")];
        let r = sent.iter().fold(client.get(format!("{site}/seen")), |r, (name, value)| r.header(*name, *value)).send().await.unwrap();
        assert_eq!(r.version(), version);
        let host = site.split_once("//").unwrap().1;
        let want = serde_json::json!({ "theme": "dark", "session": "s1", "lang": "en", "tags": "a, b", "host": host });
        assert_eq!(serde_json::from_str::<serde_json::Value>(&r.text().await.unwrap()).unwrap(), want, "{site} {version:?}");
    }
    secure.stop().await;
    plain.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_certificate_that_cannot_be_used_is_refused_before_listening() {
    let (cert, key) = self_signed();
    let (_, other_key) = self_signed();
    let tmp = tempfile::tempdir().unwrap();
    let (c, k) = (tmp.path().join("c.pem"), tmp.path().join("k.pem"));
    std::fs::write(&c, &cert).unwrap();
    std::fs::write(&k, &key).unwrap();

    // Read from files, as the CLI does.
    let tls = Tls::read(&c, &k).unwrap();
    assert_eq!(tls.cert, cert.as_bytes());
    tls.acceptor().unwrap();

    let missing = Tls::read(tmp.path().join("nope.pem"), &k).err().unwrap();
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    assert!(missing.to_string().starts_with("could not read "), "{missing}");
    assert!(missing.to_string().contains("nope.pem"), "{missing}");

    let swapped = Tls { cert: key.clone().into_bytes(), key: cert.clone().into_bytes() };
    let e = swapped.acceptor().err().unwrap();
    assert!(e.to_string().contains("holds no certificate"), "{e}");

    let no_key = Tls { cert: cert.clone().into_bytes(), key: b"not a key".to_vec() };
    let e = no_key.acceptor().err().unwrap();
    assert!(e.to_string().contains("holds no private key"), "{e}");

    let mismatched = Tls { cert: cert.clone().into_bytes(), key: other_key.into_bytes() };
    let e = mismatched.acceptor().err().unwrap();
    assert!(e.to_string().contains("do not go together"), "{e}");

    let e = start(Some(Tls { cert: b"garbage".to_vec(), key: key.into_bytes() })).await.err().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
}
