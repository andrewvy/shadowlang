//! Http.forward(origin, req): a request passed on to an origin the environment is granted
//! (Net<origin>, since what it passes on may change things there), as it is, and the origin's answer as the Response. What to strip before or
//! keep after is the program's (Request.withoutHeader, Request.withoutCookie,
//! Response.withoutCookie); hop-by-hop headers and the host never pass.

use crate::web;

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_runtime::eval::{Runtime, RuntimeOptions};
use shadow_runtime::handlers::{CodebaseDefs, TestHandler};
use shadow_server::serve;
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashSet;
use std::sync::Arc;

/// The other side: says what it got, sets cookies, redirects, and answers a large body.
const UP: &str = r#"
fn up.echo(req: Request): Text {
  let h = fn(n: Text) => Option.withDefault(Request.header(req, n), "-");
  Request.method(req) ++ " " ++ Request.path(req) ++ " q=" ++ Option.withDefault(Request.query(req, "q"), "-") ++
    " host=" ++ h("host") ++ " auth=" ++ h("authorization") ++ " cookie=" ++ h("cookie") ++ " custom=" ++ h("x-custom") ++
    " ip=" ++ Request.clientIp(req) ++ " body=" ++ Request.body(req)
}
fn up.cookies(req: Request): Response { Response.withCookie(Response.withCookie(Response.ok("cookies"), "shs", "stolen"), "theme", "dark") }
fn up.away(req: Request): Response { Response.redirect("/elsewhere") }
fn up.big(req: Request): Text { Text.join(List.map(List.range(0, 1200), fn(i: Int) => up.kilo()), "") }
"#;

/// up.kilo(): a thousand characters.
fn up_app() -> String {
    format!("{UP}fn up.kilo(): Text {{ \"{}\" }}\n", "x".repeat(1000))
}

fn front(up: u16, down: u16) -> String {
    format!(
        r#"
origin up.Site = "http://127.0.0.1:{up}"
origin down.Site = "http://127.0.0.1:{down}"
fn front.all(req: Request): Response / {{Net<up.Site>}} {{ Http.forward(up.Site, req) }}
fn front.bare(req: Request): Response / {{Net<up.Site>}} {{
  let sent = Request.withoutCookie(Request.withoutHeader(req, "authorization"), "shs");
  Response.withoutCookie(Http.forward(up.Site, Request.withHeader(sent, "x-custom", "set by front")), "shs")
}}
fn front.down(req: Request): Response / {{Net<down.Site>}} {{ Http.forward(down.Site, req) }}
"#
    )
}

fn routes(rs: &[(&str, &str)]) -> indexmap::IndexMap<String, String> {
    rs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Front {
    store: Arc<dyn ObjectStore>,
    envs: Environments,
    ns: String,
    dir: tempfile::TempDir,
}

async fn front_codebase(src: &str) -> Front {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    Front { store, envs, ns, dir }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_is_forwarded_as_it_is_to_the_granted_origin() {
    let up_routes = [("GET /echo", "up.echo"), ("POST /echo", "up.echo"), ("GET /cookies", "up.cookies"), ("GET /away", "up.away"), ("GET /big", "up.big")];
    let (up, _up_dir) = web::serve_app_granting(&up_app(), &up_routes, &[], web::local()).await;
    let (port, down) = (up.addr.port(), free_port());
    let mut f = front_codebase(&front(port, down)).await;
    let grants = vec![format!("Net<http://127.0.0.1:{port}>"), format!("Net<http://127.0.0.1:{down}>")];
    let rs = routes(&[
        ("GET /echo", "front.all"),
        ("POST /echo", "front.all"),
        ("GET /cookies", "front.all"),
        ("GET /away", "front.all"),
        ("GET /big", "front.all"),
        ("GET /stripped", "front.bare"),
        ("GET /down", "front.down"),
    ]);
    f.envs.create("prod", Some(rs), Some(grants), None, "human:morgan").await.unwrap();
    f.envs.promote("prod", &f.ns, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(f.store.clone()), Keyring::new(f.dir.path().join("server-keys"), f.store.clone()).unwrap(), EnvOptions::default());
    let srv = serve(Codebase::new(f.store.clone()), server_envs, "prod", web::local(), Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // Method, path, query, headers and body pass; the host is the origin's, never the caller's.
    let r = c
        .get(format!("{base}/echo?q=1"))
        .header("authorization", "Bearer t")
        .header("cookie", "shs=s; theme=dark")
        .header("x-custom", "c")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let text = r.text().await.unwrap();
    assert_eq!(text, format!("GET /echo q=1 host=127.0.0.1:{port} auth=Bearer t cookie=shs=s; theme=dark custom=c ip=127.0.0.1 body="));
    let posted = c.post(format!("{base}/echo")).body("hello there").send().await.unwrap().text().await.unwrap();
    assert!(posted.starts_with("POST /echo ") && posted.ends_with(" body=hello there"), "{posted}");

    // The program decides what goes: here no token, no shs cookie, a header of its own.
    let stripped =
        c.get(format!("{base}/stripped")).header("authorization", "Bearer t").header("cookie", "shs=s; theme=dark").header("x-custom", "c").send().await;
    // (the origin has no /stripped route: its server's plain 404 comes back as it is)
    let stripped = stripped.unwrap();
    assert_eq!(stripped.status().as_u16(), 404);
    assert_eq!(stripped.headers().get("x-shadow-env").and_then(|v| v.to_str().ok()), Some("prod"));

    // Set-Cookie comes back as the origin sent it; the program can drop one by name.
    let cookies: Vec<String> =
        c.get(format!("{base}/cookies")).send().await.unwrap().headers().get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_string()).collect();
    assert!(cookies.iter().any(|c| c.starts_with("shs=stolen")) && cookies.iter().any(|c| c.starts_with("theme=dark")), "{cookies:?}");

    // A redirect is answered, not followed.
    let away = c.get(format!("{base}/away")).send().await.unwrap();
    assert_eq!((away.status().as_u16(), away.headers().get("location").and_then(|v| v.to_str().ok())), (302, Some("/elsewhere")));

    // A body larger than the Response value holds streams through.
    let big = c.get(format!("{base}/big")).send().await.unwrap();
    assert_eq!(big.status().as_u16(), 200);
    assert_eq!(big.text().await.unwrap().len(), 1200 * 1000);

    // Nothing listening there: 502, marked so the program can tell it from the origin's own.
    let d = c.get(format!("{base}/down")).send().await.unwrap();
    assert_eq!(d.status().as_u16(), 502);
    assert_eq!(d.headers().get("x-shadow-forward-unreachable").and_then(|v| v.to_str().ok()), Some("1"));
    srv.stop().await;
    up.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_program_strips_what_the_origin_must_not_see() {
    let up_routes = [("GET /stripped", "up.echo"), ("GET /cookies", "up.cookies")];
    let (up, _up_dir) = web::serve_app_granting(&up_app(), &up_routes, &[], web::local()).await;
    let port = up.addr.port();
    let mut f = front_codebase(&front(port, free_port())).await;
    let grants = vec![format!("Net<http://127.0.0.1:{port}>")];
    f.envs.create("prod", Some(routes(&[("GET /stripped", "front.bare"), ("GET /cookies", "front.bare")])), Some(grants), None, "human:morgan").await.unwrap();
    f.envs.promote("prod", &f.ns, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(f.store.clone()), Keyring::new(f.dir.path().join("server-keys"), f.store.clone()).unwrap(), EnvOptions::default());
    let srv = serve(Codebase::new(f.store.clone()), server_envs, "prod", web::local(), Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let text = c
        .get(format!("{base}/stripped"))
        .header("authorization", "Bearer t")
        .header("cookie", "shs=s; theme=dark")
        .header("x-custom", "c")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains(" auth=- cookie=theme=dark custom=set by front "), "{text}");
    let text = c.get(format!("{base}/stripped")).header("cookie", "shs=s").send().await.unwrap().text().await.unwrap();
    assert!(text.contains(" cookie=- "), "{text}");
    let cookies: Vec<String> =
        c.get(format!("{base}/cookies")).send().await.unwrap().headers().get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_string()).collect();
    assert!(cookies.iter().any(|c| c.starts_with("theme=dark")) && !cookies.iter().any(|c| c.starts_with("shs=")), "{cookies:?}");
    srv.stop().await;
    up.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwarding_needs_the_grant_for_that_origin() {
    let mut f = front_codebase(&front(7101, 7102)).await;
    let rs = routes(&[("GET /echo", "front.all")]);
    // No Net grant, or one for another origin: promote refuses it.
    for grants in [vec![], vec!["Net<http://127.0.0.1:7102>".to_string()]] {
        let label = format!("{grants:?}");
        if f.envs.get("prod").await.unwrap().is_none() {
            f.envs.create("prod", Some(rs.clone()), Some(grants), None, "human:morgan").await.unwrap();
        } else {
            f.envs.configure("prod", Some(rs.clone()), Some(grants), None, "human:morgan", None).await.unwrap();
        }
        let (evidence, ..) = f.envs.evaluate("prod", &f.ns, &PromoteOptions::default()).await.unwrap();
        assert!(evidence.blocked.iter().any(|b| b.contains("Net<http://127.0.0.1:7101>")), "{label}: {:?}", evidence.blocked);
        assert!(f.envs.promote("prod", &f.ns, "human:morgan", PromoteOptions::default()).await.is_err(), "{label} promoted");
    }
    // And when it runs anyway, the runtime refuses an origin it doesn't grant, before anything is sent.
    let m = f.envs.cb.get_ns(&f.ns).await.unwrap();
    let defs = CodebaseDefs::new(Codebase::new(f.store.clone()));
    let granted = HashSet::from(["Net<http://127.0.0.1:7102>".to_string()]);
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: Some(granted), fuel: None });
    let req = shadow_runtime::http::make_request("GET", "/echo", "", vec![], vec![]);
    let e = rt.call(&m["front.all"], vec![req.clone()]).expect_err("refused");
    assert!(e.text.contains("effect Net<http://127.0.0.1:7101> is not granted"), "{}", e.text);
    // The granted one goes (to the test handler, which says what it would have sent).
    let ok = rt.call(&m["front.down"], vec![req]).unwrap();
    assert!(ok.field("body").and_then(|b| b.as_str()).unwrap_or_default().contains("\"origin\":\"http://127.0.0.1:7102\""));
}
