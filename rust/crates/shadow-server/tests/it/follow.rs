//! Pages that keep up with whoever writes them: they are loaded again when another version is
//! served, and say what is wrong with one that can't be.

use crate::web;
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::handler::Log;
use shadow_server::{ServeOptions, Server};
use shadow_store::{MemoryStore, ObjectStore};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const APP: &str = r#"
type app.Said = { text: Text }
fn app.home(req: Request): Html { Html.page("Home", <h1>first</h1>) }
fn app.data(req: Request): app.Said { app.Said { text: "first" } }
fn app.bare(req: Request): Html { <p>first</p> }
type app.Msg = Up
fn app.next(n: Int, m: app.Msg): Int { n + 1 }
fn app.view(n: Int): Html<app.Msg> { <b on:click={Up}>first {n}</b> }
fn app.live(req: Request): Response { Live.app("Count", fn() => 0, app.next, app.view) }
fn app.router(): Router {
  Router.routes([Route.get("/", app.home), Route.get("/bare", app.bare), Route.get("/live", app.live), Route.get("/data", app.data)]) |> Router.layer(Layer.etag)
    |> Router.layer(Layer.securityHeaders(SecurityHeaders { hsts: 0, frameAncestors: ["self"], referrerPolicy: "no-referrer" }))
}
"#;

const ROUTES: &[(&str, &str)] = &[("ROUTER", "app.router")];

const PAGE: (&str, &str) = ("accept", "text/html,application/xhtml+xml,*/*;q=0.8");
const SCRIPT: (&str, &str) = ("x-live", "1");

struct Answer {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: String,
}

async fn get(srv: &Server, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut r = reqwest::Client::new().get(format!("http://{}{path}", srv.addr));
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    let r = r.send().await.unwrap();
    Answer { status: r.status().as_u16(), headers: r.headers().clone(), body: r.text().await.unwrap() }
}

/// Where the part at the end of a page asks for what is new, and what it says by now.
fn part(page: &str) -> (String, String) {
    let part = page.split_once("</html><shadow-dev live-src=\"").unwrap_or_else(|| panic!("no such part: {}", &page[page.len().saturating_sub(300)..])).1;
    let (at, rest) = part.split_once("\" live-when=\"every 1s\" style=\"").unwrap();
    let says = rest.split_once("\">").unwrap().1.strip_suffix("</shadow-dev>").unwrap();
    (at.replace("&amp;", "&"), says.into())
}

/// The app with `first` as another word is served from now on.
async fn write(store: &Arc<dyn ObjectStore>, keys: &Path, srv: &Server, word: &str) {
    let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(keys, store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(APP.replace("first", word)), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(srv.refresh().await.unwrap(), None);
}

async fn served(follow: bool) -> (Server, tempfile::TempDir, Arc<dyn ObjectStore>) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let (srv, dir) = web::serve_app_in(store.clone(), APP, ROUTES, &["Db"], ServeOptions { explain: true, follow, ..web::local() }).await;
    (srv, dir, store)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_is_loaded_again_when_another_version_is_served() {
    let (srv, dir, store) = served(true).await;
    let page = get(&srv, "/", &[PAGE]).await;
    assert!(page.body.contains("<h1>first</h1>"), "{}", page.body);
    assert_eq!(page.headers["cache-control"], "no-store");
    assert!(page.headers.get("etag").is_none());
    let (at, says) = part(&page.body);
    assert_eq!(says, "");
    // Even a browser that has the page from another time gets one that keeps up.
    let tag = get(&srv, "/", &[]).await.headers["etag"].to_str().unwrap().to_string();
    assert_eq!(get(&srv, "/", &[PAGE, ("if-none-match", &tag)]).await.status, 200);
    // Markup alone comes without the script.
    let bare = get(&srv, "/bare", &[PAGE]).await;
    assert!(
        bare.body.starts_with("<p>first</p><script>") && bare.body.contains(&format!("</script><shadow-dev live-src=\"{}", at.split('?').next().unwrap())),
        "{}",
        bare.body
    );
    assert_eq!(page.body.matches("<script>").count(), 1);
    // A program, a part of a page and data are what they always are.
    for (path, headers) in [("/", vec![]), ("/", vec![PAGE, SCRIPT]), ("/data", vec![PAGE])] {
        assert!(!get(&srv, path, &headers).await.body.contains("shadow-dev"));
    }

    // The answer comes when there is something to say, and not before.
    let from = format!("http://{}/?tag=a&b=1", srv.addr);
    let asks = [SCRIPT, ("referer", from.as_str())];
    let began = Instant::now();
    let (answer, ()) = tokio::join!(get(&srv, &at, &asks), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        write(&store, &dir.path().join("keys"), &srv, "second").await;
    });
    assert!(began.elapsed() >= Duration::from_millis(300));
    assert_eq!((answer.status, answer.body.as_str()), (200, r#"<meta http-equiv="refresh" content="0; url=/?tag=a&amp;b=1">"#));
    assert_eq!(answer.headers["cache-control"], "no-store");
    // And at once for a page that missed it.
    assert!(get(&srv, &at, &asks).await.body.starts_with("<meta"));
    let page = get(&srv, "/", &[PAGE]).await;
    assert!(page.body.contains("<h1>second</h1>") && part(&page.body).0 != at);

    // Nobody opens it as a page.
    assert_eq!(get(&srv, &at, &[PAGE]).await.status, 404);
    assert_eq!(get(&srv, "/.well-known/shadow/dev", &[SCRIPT]).await.status, 404);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_says_what_is_wrong_with_the_newest_code() {
    let (srv, _dir, _store) = served(true).await;
    let (at, _) = part(&get(&srv, "/", &[PAGE]).await.body);
    let (answer, ()) = tokio::join!(get(&srv, &at, &[SCRIPT]), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        srv.says(Some("app.shd:3:10  unknown name `<h1>`\n"));
    });
    assert!(answer.body.starts_with("<div role=\"alert\"") && answer.body.ends_with(">app.shd:3:10  unknown name `&lt;h1&gt;`</div>"), "{}", answer.body);
    // So does one that is opened now, also where nothing of the app answers.
    for path in ["/", "/nope"] {
        let page = get(&srv, path, &[PAGE]).await;
        assert!(part(&page.body).1.ends_with("`&lt;h1&gt;`</div>"), "{}", page.body);
        assert!(page.headers["content-security-policy"].to_str().unwrap().contains("script-src 'sha256-"));
    }
    // Who isn't at this machine only gets pages that are loaded again.
    let page = get(&srv, "/", &[PAGE, ("x-forwarded-for", "203.0.113.9")]).await;
    assert_eq!(part(&page.body).1, "");
    // It goes once it is put right.
    let (answer, ()) = tokio::join!(get(&srv, &at, &[SCRIPT]), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        srv.says(None);
    });
    assert_eq!((answer.status, answer.body.as_str()), (200, ""));
    srv.stop().await;
}

/// It would lose its model, which the server moves to the new version by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_is_not_loaded_again() {
    let (srv, dir, store) = served(true).await;
    let page = get(&srv, "/live", &[PAGE]).await;
    assert!(page.body.contains("first 0"), "{}", page.body);
    let (at, _) = part(&page.body);
    // It says what is wrong with the newest code as every page does.
    srv.says(Some("wrong"));
    assert!(get(&srv, &at, &[SCRIPT]).await.body.ends_with(">wrong</div>"));
    srv.says(None);
    assert_eq!(get(&srv, &at, &[SCRIPT]).await.body, "");
    write(&store, &dir.path().join("keys"), &srv, "second").await;
    assert!(get(&srv, "/live", &[PAGE]).await.body.contains("second 0"));
    assert!(tokio::time::timeout(Duration::from_millis(600), get(&srv, &at, &[SCRIPT])).await.is_err());
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_pages_leave_the_browser_connections_for_others() {
    let (srv, _dir, _store) = served(true).await;
    let mut pages = vec![];
    for _ in 0..4 {
        pages.push(part(&get(&srv, "/", &[PAGE]).await.body).0);
    }
    let first = get(&srv, &pages[0], &[SCRIPT]);
    let more = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let more = futures::future::join_all(pages[1..].iter().map(|at| get(&srv, at, &[SCRIPT])));
        // These three are held.
        assert!(tokio::time::timeout(Duration::from_millis(600), more).await.is_err());
    };
    let (first, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(first, more) }).await.unwrap();
    assert_eq!((first.status, first.body.as_str()), (200, ""));
    srv.stop().await;
}

/// A browser says so itself, and once for each page is enough.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_says_which_pictures_are_left_out() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let heard = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = heard.clone();
    let log: Log = Arc::new(move |l: &str| log.lock().unwrap().push(l.to_string()));
    let opts = ServeOptions { explain: true, follow: true, ..web::local() };
    let (srv, dir) = web::serve_app_heard(store.clone(), APP, ROUTES, &["Db"], opts, log).await;
    for path in ["/", "/live"] {
        let page = get(&srv, path, &[PAGE]).await;
        let policy = page.headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("; img-src 'self' data:; ") && policy.ends_with("; report-uri /.well-known/shadow/dev"), "{policy}");
    }
    let left_out = async |page: &str, picture: &str, how: &[(&str, &str)]| {
        let said = json!({ "document-uri": format!("http://localhost{page}"), "effective-directive": "img-src", "blocked-uri": picture });
        let mut r = reqwest::Client::new().post(format!("http://{}/.well-known/shadow/dev", srv.addr)).body(json!({ "csp-report": said }).to_string());
        for (k, v) in how {
            r = r.header(*k, *v);
        }
        assert_eq!(r.send().await.unwrap().status(), 204);
        std::mem::take(&mut *heard.lock().unwrap()).into_iter().filter(|l| l.contains("picture")).collect::<Vec<_>>()
    };
    let browser = ("content-type", "application/csp-report");
    let says = "prod: /photos shows no pictures from https://a.example until app.router names that site: Router.images(.., [\"https://a.example\"])";
    assert_eq!(left_out("/photos?page=2", "https://a.example/1.png?x", &[browser]).await, [says]);
    let nothing: [&str; 0] = [];
    assert_eq!(left_out("/photos", "https://a.example/2.png", &[browser]).await, nothing);
    assert_eq!(left_out("/more", "https://a.example/2.png", &[browser]).await.len(), 1);
    // A page of another site can make a browser send something here, but not this. Nor does somebody elsewhere.
    assert_eq!(left_out("/", "https://a.example/2.png", &[("content-type", "text/plain")]).await, nothing);
    assert_eq!(left_out("/", "https://a.example/2.png", &[browser, ("x-forwarded-for", "203.0.113.9")]).await, nothing);
    // Another version may have named it.
    write(&store, &dir.path().join("keys"), &srv, "second").await;
    assert_eq!(left_out("/photos", "https://a.example/2.png", &[browser]).await, [says]);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_who_asks_for_it_gets_pages_that_follow() {
    let (srv, _dir, _store) = served(false).await;
    srv.says(Some("x"));
    assert!(!get(&srv, "/", &[PAGE]).await.body.contains("shadow-dev"));
    let answer = get(&srv, "/.well-known/shadow/dev?of=x&page=1", &[SCRIPT]).await;
    assert_eq!((answer.status, answer.body.contains("no route")), (404, true));
    srv.stop().await;
}
