//! Which function gives an app its routes, where nobody said it.

use crate::live::Live;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::look::Look;
use shadow_runtime::schedule::{key_of, parse};

const SHOP: &str = r#"
fn shop.routes(): Router { Router.routes([Route.get("/shop", shop.home)]) }
fn shop.home(): Text { "shop" }
"#;
const BLOG: &str = r#"
fn blog.routes(): Router { Router.routes([Route.get("/blog", blog.home)]) }
fn blog.home(): Text { "blog" }
"#;
const NOTES: &str = r#"
type User = { name: Text }
fn notes.routes(): Router<User> { Router.routes([Route.get("/notes", notes.home)]) }
fn notes.home(u: User): Text { u.name }
"#;

/// What promoting `main` to `live` says after its first line, and the router that `live` has then.
async fn promoted(live: &mut Live) -> (String, Option<String>) {
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let p = live.envs.promote("live", &ns, "agent:a", PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let said = live.envs.did(&Look::default(), &p, false).await;
    let more = said.split_once('\n').map(|(_, more)| more.to_string()).unwrap_or_default();
    (more, p.record.config.routes.get("ROUTER").cloned())
}

#[tokio::test]
async fn an_environment_takes_only_routes_that_a_request_can_reach() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    let routes = |more: &str| Some([("GET /", "home"), (more, "home")].map(|(r, f)| (r.to_string(), f.to_string())).into_iter().collect());
    for (route, why) in [
        ("GET /users/{id}", r#"route 'GET /users/{id}': the path "/users/{id}": a value in a path is written as :name, so write "/users/:id""#),
        ("get /users", "route 'get /users': write it as 'GET /users'"),
        ("/users", r#"route '/users': a route says its method: write "GET /users""#),
        ("GET /_shadow/a", r#"route 'GET /_shadow/a': the path "/_shadow/a": the server keeps "/_shadow" for itself"#),
    ] {
        let e = live.envs.create("other", routes(route), None, None, "agent:a").await.unwrap_err();
        assert_eq!((e.code.as_str(), e.message().as_str()), ("config", why));
        let e = live.envs.configure("live", routes(route), None, None, "agent:a", None).await.unwrap_err();
        assert_eq!((e.code.as_str(), e.message().as_str()), ("config", why));
    }
    let next = live.envs.configure("live", routes("FALLBACK"), None, None, "agent:a", None).await.unwrap();
    assert_eq!(next.config.routes.len(), 2);
}

#[tokio::test]
async fn an_environment_without_routes_takes_those_of_the_app() {
    let mut live = Live::new(&[]).await;
    live.edit("fn start(): Html { Html.page(\"Start\", <p>hi</p>) }").await;
    let (said, router) = promoted(&mut live).await;
    assert_eq!(router, None);
    assert!(
        said.ends_with(
            "\n\n  ! live has no routes yet: nothing says which function answers which address\n    \
             help: add `fn router(): Router { Router.routes([Route.get(\"/\", start)]) }`"
        ),
        "{said}"
    );

    // Any of these could be the app. One whose routes wait for a guard is a part of one.
    live.edit(&[SHOP, BLOG, NOTES].concat()).await;
    let (said, router) = promoted(&mut live).await;
    assert_eq!(router, None);
    assert!(
        said.ends_with(
            "\n\n  ! live has no routes yet: blog.routes and shop.routes each give some\n    \
             help: join them, `fn router(): Router { Router.all([blog.routes(), shop.routes()]) }`, or say which one it takes: `shadow env set live --router blog.routes`"
        ),
        "{said}"
    );

    live.edit("fn everything(): Router { Router.all([blog.routes(), shop.routes()]) }").await;
    let (said, router) = promoted(&mut live).await;
    assert_eq!(router.as_deref(), Some("everything"));
    assert!(said.contains("  + GET /blog, GET /shop\n") && !said.contains("no routes yet"), "{said}");

    // From then on it is up to whoever sets its routes.
    live.edit("fn router(): Router { shop.routes() }").await;
    assert_eq!(promoted(&mut live).await.1.as_deref(), Some("everything"));
}

#[tokio::test]
async fn the_one_called_router_is_the_app() {
    let mut live = Live::new(&[]).await;
    live.edit(&[SHOP, BLOG, "fn router(): Router { blog.routes() }"].concat()).await;
    // What it would do is told before it does it.
    assert_eq!(live.evidence("live").await.routes.unwrap().added, ["ROUTER", "GET /blog"]);
    assert_eq!(promoted(&mut live).await.1.as_deref(), Some("router"));

    // Without it on purpose.
    live.envs.configure("live", Some(Default::default()), None, None, "agent:a", None).await.unwrap();
    let (said, router) = promoted(&mut live).await;
    assert_eq!(router, None);
    assert!(said.contains("  - GET /blog"), "{said}");
    assert!(said.ends_with("nobody said that it takes those of `router`\n    help: `shadow env set live --router router`"), "{said}");
    live.edit("fn more(): Int { 1 }").await;
    assert_eq!(promoted(&mut live).await.1, None);
}

/// Schedules are kept beside routes. An environment that has one alone never had a route.
#[tokio::test]
async fn an_environment_with_a_schedule_takes_the_routes_of_the_app_too() {
    let nightly = key_of("nightly", &parse("daily at 03:00 UTC").unwrap());
    let mut live = Live::new(&[(&nightly, "tick")]).await;
    // Code that answers no request is no app without a page.
    live.edit("fn tick(): Unit { () }").await;
    let (said, router) = promoted(&mut live).await;
    assert!(router.is_none() && !said.contains("no routes yet"), "{said}");

    live.edit(SHOP).await;
    let (said, router) = promoted(&mut live).await;
    assert_eq!(router.as_deref(), Some("shop.routes"));
    assert!(said.contains("  + GET /shop\n") && !said.contains("nightly"), "{said}");
}

/// What a promote works out of a version can stop with an error, as any code can. It says where.
#[tokio::test]
async fn code_that_stops_as_it_is_promoted_says_where() {
    let mut live = Live::new(&[("ROUTER", "routes"), ("GET /", "home")]).await;
    let source = r#"
fn share(all: Int, by: Int): Int { all / by }
fn wide(by: Int): Asset<Css> / {Derive} { Css.of("main { width: ${share(100, by)}% }") }
fn page(by: Int): Html { <main><link rel="stylesheet" href={Derived.of(wide, by)} /></main> }
fn home(): Html { page(0) }
fn routes(): Router { Router.routes([Route.get("/${share(1, 0)}", home)]) }
"#;
    live.edit(source).await;
    let blocked = live.blocked("live").await;
    let share = "division by zero, in `share`, line 2: `all / by`, called from";
    assert_eq!(blocked[0], format!("the router routes could not be evaluated: {share} `routes`, line 2: `share(1, 0)`"));
    assert!(blocked[1].starts_with("recipe #") && blocked[1].ends_with(&format!(" (wide) failed: {share} `wide`, line 2: `share(100, by)`")), "{blocked:?}");
}
