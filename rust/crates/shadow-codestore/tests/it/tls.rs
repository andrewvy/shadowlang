//! A Hub over TLS (`shadow hub serve --tls-cert f --tls-key f`): HTTP/2, and HTTP/1.1 on
//! the same port, at an https:// address.

use http_body_util::{BodyExt, Full};
use shadow_codestore::service::{Handler, listen, listen_tls};
use shadow_codestore::{ServeStoreOptions, serve_store};
use shadow_core::log::Log;
use std::sync::Arc;

fn self_signed() -> (String, String) {
    let c = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    (c.cert.pem(), c.key_pair.serialize_pem())
}

fn client(cert: &str, addr: std::net::SocketAddr, http1: bool) -> reqwest::Client {
    let b = reqwest::Client::builder()
        .use_rustls_tls()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(cert.as_bytes()).unwrap())
        .resolve("localhost", addr);
    let b = if http1 { b.http1_only() } else { b };
    b.build().unwrap()
}

/// PEM files in a temporary folder: (folder, cert path, key path, cert PEM).
fn pem_files() -> (tempfile::TempDir, String, String, String) {
    let (cert, key) = self_signed();
    let tmp = tempfile::tempdir().unwrap();
    let (c, k) = (tmp.path().join("c.pem"), tmp.path().join("k.pem"));
    std::fs::write(&c, &cert).unwrap();
    std::fs::write(&k, &key).unwrap();
    (tmp, c.to_string_lossy().into_owned(), k.to_string_lossy().into_owned(), cert)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serve_store_over_tls() {
    let (tmp, c, k, cert) = pem_files();
    let s = serve_store(ServeStoreOptions {
        dir: tmp.path().join("hub"),
        port: 0,
        tls_cert: Some(c),
        tls_key: Some(k),
        log: Some(Log::none()),
        ..Default::default()
    })
    .await
    .unwrap();
    let addr = s.listening.addr;
    assert_eq!(s.url, format!("https://localhost:{}", addr.port()));
    for http1 in [false, true] {
        let r = client(&cert, addr, http1).get(format!("{}/v1/info", s.url)).send().await.unwrap();
        assert_eq!(r.version(), if http1 { reqwest::Version::HTTP_11 } else { reqwest::Version::HTTP_2 });
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
        assert_eq!(v["guarded"], true);
        assert_eq!(v["rpId"], "localhost");
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_store_refuses_a_missing_certificate() {
    let (tmp, _, k, _) = pem_files();
    let missing = tmp.path().join("missing.pem").to_string_lossy().into_owned();
    let e = serve_store(ServeStoreOptions {
        dir: tmp.path().join("hub"),
        port: 0,
        tls_cert: Some(missing),
        tls_key: Some(k),
        log: Some(Log::none()),
        ..Default::default()
    })
    .await
    .err()
    .unwrap();
    assert!(e.to_string().contains("could not read"), "{e}");
    assert!(e.to_string().contains("missing.pem"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listen_tls_and_plain_listen() {
    let (_tmp, c, k, cert) = pem_files();
    // The handler answers with the Host it saw: HTTP/2 sends :authority, which becomes Host.
    let handler: Handler = Arc::new(|req: hyper::Request<hyper::body::Incoming>| {
        let host = req.headers().get("host").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        Box::pin(async move { hyper::Response::new(Full::new(bytes::Bytes::from(host)).boxed()) })
    });
    let l = listen_tls(0, None, None, Some(&c), Some(&k), handler.clone()).await.unwrap();
    assert_eq!(l.url, format!("https://localhost:{}", l.addr.port()));
    for http1 in [false, true] {
        let r = client(&cert, l.addr, http1).get(format!("{}/x", l.url)).send().await.unwrap();
        assert_eq!(r.version(), if http1 { reqwest::Version::HTTP_11 } else { reqwest::Version::HTTP_2 });
        assert_eq!(r.text().await.unwrap(), format!("localhost:{}", l.addr.port()));
    }
    l.close().await;

    // With only one of the two, it serves plain HTTP, as before.
    let l = listen_tls(0, None, None, Some(&c), None, handler.clone()).await.unwrap();
    assert!(l.url.starts_with("http://localhost:"), "{}", l.url);
    l.close().await;
    let l = listen(0, None, None, handler).await.unwrap();
    assert!(l.url.starts_with("http://localhost:"), "{}", l.url);
    let r = reqwest::get(format!("http://{}/x", l.addr)).await.unwrap();
    assert_eq!(r.text().await.unwrap(), l.addr.to_string());
    l.close().await;
}
