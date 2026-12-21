//! Request.clientIp: the address in the proxy header the operator configured, else the socket's
//! peer. A header nobody configured is never believed.

use crate::web;

const APP: &str = r#"
fn ip(req: Request): Text { Request.clientIp(req) }

test clientIpIsEmptyInTestsUntilSet {
  let r = Request.new("GET", "/", "");
  Request.clientIp(r) == "" && Request.clientIp(Request.withClientIp(r, "203.0.113.9")) == "203.0.113.9"
}
"#;

async fn ip(base: &str, headers: &[(&str, &str)]) -> String {
    let mut b = reqwest::Client::new().get(format!("{base}/ip"));
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let r = b.send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    r.text().await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_socket_peer_without_a_configured_header() {
    let (srv, _dir) = web::serve_app(APP, &[("GET /ip", "ip")], web::local()).await;
    let base = format!("http://{}", srv.addr);
    assert_eq!(ip(&base, &[]).await, "127.0.0.1");
    // Headers a caller can send are ignored when the operator named none.
    assert_eq!(ip(&base, &[("x-forwarded-for", "198.51.100.7"), ("fly-client-ip", "198.51.100.8")]).await, "127.0.0.1");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_configured_proxy_header() {
    let opts = shadow_server::ServeOptions { client_ip_header: Some("Fly-Client-IP".into()), ..web::local() };
    let (srv, _dir) = web::serve_app(APP, &[("GET /ip", "ip")], opts).await;
    let base = format!("http://{}", srv.addr);
    assert_eq!(ip(&base, &[("fly-client-ip", "198.51.100.8")]).await, "198.51.100.8");
    // Only that header; a list gives the last entry (the one the nearest proxy added).
    assert_eq!(ip(&base, &[("x-forwarded-for", "198.51.100.7")]).await, "127.0.0.1");
    assert_eq!(ip(&base, &[("fly-client-ip", "10.0.0.1, 198.51.100.9 ")]).await, "198.51.100.9");
    assert_eq!(ip(&base, &[("fly-client-ip", "")]).await, "127.0.0.1");
    srv.stop().await;
}
