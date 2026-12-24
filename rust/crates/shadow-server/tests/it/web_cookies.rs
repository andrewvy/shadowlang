//! Cookies drop Secure for a plain-HTTP request to a loopback address, so a local client
//! keeps them; everywhere else they stay Secure.

use crate::web;

use shadow_server::Server;

const APP: &str = r#"
fn login(name: Text): Response { Response.withCookie(Response.ok("hi " ++ name), "name", name) }
fn whoami(req: Request): Option<Text> { Request.cookie(req, "name") }
test cookiesKeepAnyText {
  let names = ["Ann Lee", "José", "a; Domain=evil.test", "100%25", "\"x\", y\\z", "👋🏽"];
  let read = fn(name: Text) => whoami(Request.withCookie(Request.withCookie(Request.get("/"), "a", "b c"), "name", name));
  List.map(names, read) == List.map(names, fn(name) => Some(name))
}
"#;

const ROUTES: &[(&str, &str)] = &[("GET /login/:name", "login"), ("GET /whoami", "whoami")];

async fn setup() -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, web::local()).await
}

fn set_cookie(r: &reqwest::Response) -> String {
    r.headers().get("set-cookie").expect("a set-cookie header").to_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_drop_secure_only_for_plain_http_on_loopback() {
    let (srv, _dir) = setup().await;
    let c = reqwest::Client::new();
    let url = format!("http://{}/login/ada", srv.addr);
    let port = srv.addr.port();

    // Plain HTTP to 127.0.0.1, or to localhost: not Secure, so the client keeps the cookie.
    let r = c.get(&url).send().await.unwrap();
    assert_eq!(set_cookie(&r), "name=ada; Path=/; HttpOnly; SameSite=Lax");
    let r = c.get(&url).header("host", format!("localhost:{port}")).send().await.unwrap();
    assert_eq!(set_cookie(&r), "name=ada; Path=/; HttpOnly; SameSite=Lax");
    let r = c.get(&url).header("host", format!("[::1]:{port}")).send().await.unwrap();
    assert_eq!(set_cookie(&r), "name=ada; Path=/; HttpOnly; SameSite=Lax");

    // The same connection naming another host, or coming through a proxy: Secure stays.
    let secure = "name=ada; Path=/; HttpOnly; Secure; SameSite=Lax";
    let r = c.get(&url).header("host", "example.com").send().await.unwrap();
    assert_eq!(set_cookie(&r), secure);
    let r = c.get(&url).header("host", "localhost.example.com").send().await.unwrap();
    assert_eq!(set_cookie(&r), secure);
    let r = c.get(&url).header("x-forwarded-proto", "https").send().await.unwrap();
    assert_eq!(set_cookie(&r), secure);
    let r = c.get(&url).header("forwarded", "proto=https").send().await.unwrap();
    assert_eq!(set_cookie(&r), secure);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookies_stay_secure_when_the_server_says_so() {
    let opts = shadow_server::ServeOptions { always_secure_cookies: true, ..web::local() };
    let (srv, _dir) = web::serve_app(APP, ROUTES, opts).await;
    let r = reqwest::get(format!("http://{}/login/ada", srv.addr)).await.unwrap();
    assert_eq!(set_cookie(&r), "name=ada; Path=/; HttpOnly; Secure; SameSite=Lax");
    srv.stop().await;
}

/// Every text can be a cookie's value: it can't add attributes, and it comes back as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cookie_holds_any_text() {
    let (srv, _dir) = setup().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    for (path, sent, name) in [
        ("Ann%20Lee", "Ann%20Lee", "Ann Lee"),
        ("Jos%C3%A9", "Jos%C3%A9", "José"),
        ("x%3B%20Domain=evil.test", "x%3B%20Domain=evil.test", "x; Domain=evil.test"),
        ("50%25%2C%20%22a%22%5C", "50%25%2C%20%22a%22%5C", "50%, \"a\"\\"),
        ("a%0D%0Aset-cookie:b=c", "a%0D%0Aset-cookie:b=c", "a\r\nset-cookie:b=c"),
    ] {
        let r = c.get(format!("{base}/login/{path}")).send().await.unwrap();
        assert_eq!(r.headers().get_all("set-cookie").iter().count(), 1);
        assert_eq!(set_cookie(&r), format!("name={sent}; Path=/; HttpOnly; SameSite=Lax"));
        assert_eq!(r.text().await.unwrap(), format!("hi {name}"));
        let r = c.get(format!("{base}/whoami")).header("cookie", format!("theme=dark; name={sent}")).send().await.unwrap();
        assert_eq!(r.text().await.unwrap(), name);
    }
    srv.stop().await;
}
