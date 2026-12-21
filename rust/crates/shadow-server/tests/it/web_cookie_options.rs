//! Response.withCookieOpts: SameSite, HttpOnly, Path and Max-Age chosen by the program, with
//! Secure as for every cookie (dropped only for plain HTTP to a loopback address).

use crate::web;

const APP: &str = r#"
fn session(t: Text): Response {
  Response.withCookieOpts(Response.ok("in"), "shs", t, CookieOptions { sameSite: "Strict", maxAge: Some(604800), ..Cookie.defaults() })
}

fn readable(t: Text): Response {
  Response.withCookieOpts(Response.ok("ok"), "csrf", t, CookieOptions { httpOnly: false, path: "/app", sameSite: "lax", maxAge: None })
}

fn bad(kind: Text): Response {
  let o = match kind {
    "path" => CookieOptions { path: "app", ..Cookie.defaults() },
    "semicolon" => CookieOptions { path: "/a;Domain=evil.test", ..Cookie.defaults() },
    "samesite" => CookieOptions { sameSite: "Sometimes", ..Cookie.defaults() },
    "maxage" => CookieOptions { maxAge: Some(0 - 1), ..Cookie.defaults() },
    _ => CookieOptions { path: "/x", ..Cookie.defaults() },
  };
  let name = if kind == "host" { "__Host-id" } else { "id" };
  Response.withCookieOpts(Response.ok("no"), name, "1", o)
}

fn out(_t: Text): Response {
  Response.withCookieOpts(Response.ok("bye"), "shs", "", CookieOptions { sameSite: "Strict", maxAge: Some(0), ..Cookie.defaults() })
}

test defaultsAreWhatWithCookieSends {
  Response.header(Response.withCookieOpts(Response.ok(""), "a", "b", Cookie.defaults()), "set-cookie") ==
    Response.header(Response.withCookie(Response.ok(""), "a", "b"), "set-cookie")
}
"#;

const ROUTES: &[(&str, &str)] = &[("GET /session/:t", "session"), ("GET /readable/:t", "readable"), ("GET /bad/:kind", "bad"), ("GET /out/:t", "out")];

fn set_cookie(r: &reqwest::Response) -> String {
    r.headers().get("set-cookie").expect("a set-cookie header").to_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cookie_options() {
    let (srv, _dir) = web::serve_app(APP, ROUTES, web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let get = |p: &str, proxied: bool| {
        let mut b = c.get(format!("{base}{p}"));
        if proxied {
            b = b.header("x-forwarded-proto", "https");
        }
        b.send()
    };

    // Through a proxy (or over TLS, or for any other host): Secure.
    let r = get("/session/tok", true).await.unwrap();
    assert_eq!(set_cookie(&r), "shs=tok; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=604800");
    let r = get("/readable/abc", true).await.unwrap();
    assert_eq!(set_cookie(&r), "csrf=abc; Path=/app; Secure; SameSite=Lax");
    let r = get("/out/x", true).await.unwrap();
    assert_eq!(set_cookie(&r), "shs=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0");
    // Plain HTTP to this machine: the same, without Secure, as for Response.withCookie.
    let r = get("/session/tok", false).await.unwrap();
    assert_eq!(set_cookie(&r), "shs=tok; Path=/; HttpOnly; SameSite=Strict; Max-Age=604800");

    // Options that could smuggle attributes in, or that browsers would drop, are the handler's error.
    for kind in ["path", "semicolon", "samesite", "maxage", "host"] {
        let r = get(&format!("/bad/{kind}"), true).await.unwrap();
        assert_eq!(r.status().as_u16(), 500, "{kind}");
    }
    srv.stop().await;
}
