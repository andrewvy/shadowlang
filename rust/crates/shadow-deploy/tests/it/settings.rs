//! What a version changes of the settings of its routes, and who is asked before it does.

use crate::live::{Live, shown};
use crate::rules::{reasons, widening};
use shadow_deploy::look::Look;
use shadow_deploy::settings::SettingsChange;

const PAGES: &str = "
fn home(_r: Request): Html { Html.page(\"Home\", <p>Hi</p>) }
fn photos(_r: Request): Html { Html.page(\"Photos\", <p>Hi</p>) }
fn add(r: Request): Text { Request.body(r) }
fn pages(): Router { Router.routes([Route.get(\"/\", home), Route.get(\"/photos\", photos)]) }
fn api(): Router { Router.routes([Route.post(\"/photos\", add)]) }
";

/// An environment that serves `PAGES` as `router` puts them together.
async fn serving(router: &str) -> Live {
    let mut live = Live::new(&[("ROUTER", "router")]).await;
    live.edit(PAGES).await;
    route(&mut live, router).await;
    live.promote().await;
    live
}

async fn route(live: &mut Live, router: &str) {
    live.edit(&format!("fn router(): Router {{ {router} }}")).await;
}

/// What changes: `+` for what lets data out or other sites in, `-` for what is gone.
async fn changes(live: &mut Live, router: &str) -> Vec<String> {
    route(live, router).await;
    let sign = |x: &SettingsChange| {
        if x.wider {
            '+'
        } else if x.gone {
            '-'
        } else {
            '~'
        }
    };
    live.evidence("live").await.settings_change.iter().map(|x| format!("{} {}: {}", sign(x), x.what, x.routes.join(", "))).collect()
}

fn images(sites: &str) -> String {
    format!("Router.merge(Router.images(pages(), [{sites}]), api())")
}

fn cors(origins: &str, methods: &str, headers: &str, credentials: bool) -> String {
    format!(
        "Router.merge(pages(), Router.cors(api(), Cors {{ origins: [{origins}], methods: [{methods}], headers: [{headers}], credentials: {credentials}, maxAge: 0 }}))"
    )
}

#[tokio::test]
async fn sites_whose_pictures_pages_show() {
    let mut live = serving("Router.merge(pages(), api())").await;
    let one = images("\"https://images.example\"");
    assert_eq!(changes(&mut live, &one).await, ["+ pictures from https://images.example: GET /, GET /photos"]);
    live.promote().await;
    assert_eq!(changes(&mut live, &one).await, [] as [&str; 0]);

    // Only what is new, and what is gone.
    let two = images("\"https://a.example\", \"https://b.example\"");
    assert_eq!(
        changes(&mut live, &two).await,
        ["+ pictures from https://a.example and https://b.example: GET /, GET /photos", "- pictures from https://images.example: GET /, GET /photos"]
    );
    // A wider one has them already.
    for (wide, narrow, says) in [
        ("\"https://*.a.example\"", "\"https://x.a.example\"", "https://x.a.example"),
        ("\"*\"", "\"https://*.a.example\", \"https://b.example\"", "https://*.a.example and https://b.example"),
    ] {
        route(&mut live, &images(wide)).await;
        live.promote().await;
        assert_eq!(changes(&mut live, &images(narrow)).await, [format!("~ pictures only from {says}: GET /, GET /photos")]);
        live.promote().await;
        let wide = if wide == "\"*\"" { "any site" } else { "https://*.a.example" };
        assert_eq!(
            changes(&mut live, &images(&format!("\"{}\"", wide.replace("any site", "*")))).await,
            [format!("+ pictures from {wide}: GET /, GET /photos")]
        );
        live.promote().await;
    }
    // One that only looks as if it were below it.
    assert_eq!(changes(&mut live, &images("\"https://a.example\"")).await, ["~ pictures only from https://a.example: GET /, GET /photos"], "after any site");
    live.promote().await;
    assert_eq!(
        changes(&mut live, &images("\"https://*.a.example\", \"https://xa.example\"")).await,
        ["+ pictures from https://*.a.example and https://xa.example: GET /, GET /photos", "- pictures from https://a.example: GET /, GET /photos"]
    );
}

#[tokio::test]
async fn whose_pages_may_call_a_route() {
    let mut live = serving("Router.merge(pages(), api())").await;
    let board = "\"https://board.example\"";
    let news = changes(&mut live, &cors(board, "\"POST\"", "", false)).await;
    assert_eq!(news, ["+ calls by pages of https://board.example (POST): POST /photos"]);
    live.promote().await;
    // It may do more than before, or less.
    let news = changes(&mut live, &cors(board, "\"POST\", \"PUT\"", "\"x-token\"", true)).await;
    assert_eq!(news, ["+ calls by pages of https://board.example (POST, PUT; header x-token; with cookies): POST /photos"]);
    live.promote().await;
    let news = changes(&mut live, &cors("\"https://board.example\", \"https://two.example\"", "\"POST\"", "\"x-token\"", true)).await;
    assert_eq!(
        news,
        [
            "+ calls by pages of https://two.example (POST; header x-token; with cookies): POST /photos",
            "~ calls by pages of https://board.example (POST; header x-token; with cookies): POST /photos"
        ]
    );
    live.promote().await;
    let news = changes(&mut live, &cors("\"*\"", "\"POST\"", "\"x-token\"", false)).await;
    assert_eq!(news, ["+ calls by pages of any site (POST; header x-token): POST /photos"]);
    live.promote().await;
    assert_eq!(changes(&mut live, &cors(board, "\"POST\"", "\"x-token\"", false)).await, ["~ calls only by pages of https://board.example: POST /photos"]);
    assert_eq!(changes(&mut live, "Router.merge(pages(), api())").await, ["- calls by pages of any site: POST /photos"]);
}

#[tokio::test]
async fn a_version_says_which_settings_change() {
    let mut live = serving("Router.merge(pages(), Router.limit(api(), Limits { body: 2048 }))").await;
    let router = "Router.merge(Router.images(pages(), [\"https://images.example\"]), Router.limit(api(), Limits { body: 4194304 }))";
    let said = async |live: &mut Live| {
        let e = live.evidence("live").await;
        shown(&e).replace(&Look::default().version(&e.to), "V").replace("\n  no tests", "")
    };
    route(&mut live, router).await;
    let more = "✓ V can go to live
  + pictures from https://images.example: GET /, GET /photos
  ~ bodies up to 4 MiB: POST /photos";
    assert_eq!(said(&mut live).await, more);
    live.promote().await;

    // A route that is new comes with its settings. What they let out is told as well.
    live.edit("fn pages(): Router { Router.routes([Route.get(\"/\", home), Route.get(\"/photos\", photos), Route.get(\"/more\", photos)]) }").await;
    assert_eq!(said(&mut live).await, "✓ V can go to live\n  + GET /more\n  + pictures from https://images.example: GET /more");
    live.promote().await;
    route(&mut live, "Router.merge(pages(), api())").await;
    let less = "✓ V can go to live
  - pictures from https://images.example: GET /, GET /photos, GET /more
  - bodies up to 4 MiB: POST /photos";
    assert_eq!(said(&mut live).await, less);
}

#[tokio::test]
async fn a_rollback_brings_the_settings_back() {
    let mut live = serving(&images("\"https://images.example\"")).await;
    route(&mut live, "Router.merge(pages(), api())").await;
    live.promote().await;
    let (cur, _) = live.envs.get("live").await.unwrap().unwrap();
    assert!(cur.route_settings.is_none());
    let back = live.envs.rollback("live", None, "agent:a", None).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert_eq!(back.route_settings.unwrap()["GET /"].images, ["https://images.example"]);
    let kept = live.store.get(&format!("evidence/{}", back.evidence.unwrap())).await.unwrap().unwrap().body;
    assert!(kept.contains(r#""settingsChange":[{"what":"pictures from https://images.example","wider":true,"routes":["GET /","GET /photos"]}]"#), "{kept}");
}

/// A setting is no effect, so a rule that lets everything through that does no more than before asks for these by themselves.
#[tokio::test]
async fn people_approve_what_lets_data_out() {
    let mut live = serving("Router.merge(pages(), api())").await;
    let rule = widening(&[]);
    for (router, why) in [
        (images("\"https://images.example\""), vec!["pictures from https://images.example: GET /, GET /photos"]),
        (cors("\"https://board.example\"", "\"POST\"", "", false), vec!["calls by pages of https://board.example (POST): POST /photos"]),
        ("Router.merge(pages(), Router.limit(api(), Limits { body: 4194304 }))".into(), vec![]),
    ] {
        route(&mut live, &router).await;
        assert_eq!(reasons(&mut live, &rule).await, why, "{router}");
    }
    route(&mut live, &images("\"https://images.example\", \"https://two.example\"")).await;
    live.promote().await;
    route(&mut live, &images("\"https://two.example\"")).await;
    assert_eq!(reasons(&mut live, &rule).await, [] as [&str; 0]);
}
