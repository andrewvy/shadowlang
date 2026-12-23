//! Recipes (step A2): `Derived.of(work, input)` names an output by the hash of its work and
//! input; `Derive.get` waits on it in a job or schedule, which makes it once and keeps it in the
//! environment by that key. A request never waits: promote refuses a route that does, and the
//! server refuses `Derive` in requests.

use crate::web::serve_app_with;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP: &str = r#"
type Sq = { n: Int }

fn squareWork(s: Sq): Int { s.n * s.n }

fn sq(n: Int): Derived<Int> { Derived.of(squareWork, Sq { n: n }) }

fn sumWork(n: Int): Int / {Derive} { Derive.get(sq(n)) + Derive.get(sq(n + 1)) }

fn sum(n: Int): Derived<Int> { Derived.of(sumWork, n) }

fn makeSum(n: Int): Unit / {Derive, Db} {
  Db.put("sum:" ++ Int.toText(n), Int.toText(Derive.get(sum(n))))
}

fn make(n: Int, body: Text): Response / {Jobs, Derive, Db} {
  Jobs.enqueue(makeSum, n);
  Response.created(Int.toText(n))
}

fn sneaky(n: Int, body: Text): Response / {Jobs, Derive, Db} {
  Jobs.enqueue(makeSum, 1);
  Response.ok(Int.toText(Derive.get(sq(2))))
}

fn key(n: Int): Text { Derived.key(sum(n)) }

fn waits(): Response / {Derive} { Response.ok(Int.toText(Derive.get(sq(2)))) }

test recipeMadeWhereWaited {
  Derive.get(sum(3)) == 25
}
"#;

fn routes(extra: &[(&str, &str)]) -> IndexMap<String, String> {
    [("POST /make/:n", "make"), ("POST /sneaky/:n", "sneaky"), ("GET /key/:n", "key")]
        .iter()
        .chain(extra)
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recipes_are_made_once_by_jobs_and_never_by_requests() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "recipes".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let grants: Vec<String> = ["Db", "Jobs", "Derive"].iter().map(|s| s.to_string()).collect();

    // A route that waits on a recipe (and queues nothing) is refused.
    envs.create("bad", Some(routes(&[("GET /waits", "waits")])), Some(grants.clone()), None, "human:morgan").await.unwrap();
    let blocked = format!("{:?}", envs.promote("bad", &h, "human:morgan", PromoteOptions::default()).await.err());
    assert!(blocked.contains("GET /waits waits on a recipe (Derive)"), "{blocked}");

    envs.create("prod", Some(routes(&[])), Some(grants), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, background_ms: 40, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();

    // A job waits on the recipe: it is made, kept by its key, and the job sees 3*3 + 4*4.
    assert_eq!(c.post(format!("{base}/make/3")).body("").send().await.unwrap().status().as_u16(), 201);
    let mut sum = None;
    for _ in 0..500 {
        sum = store.get("data/prod/kv/sum%3A3").await.unwrap().map(|o| o.body);
        if sum.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(sum.as_deref(), Some("25"));
    let key = c.get(format!("{base}/key/3")).send().await.unwrap().text().await.unwrap();
    let key = key.trim_matches('"');
    assert!(key.starts_with("sh2_") && key.len() == 68, "{key}");
    let kept = store.get(&format!("data/prod/derived/{}", &key[4..])).await.unwrap().expect("the output is kept by its key");
    assert_eq!(kept.body, "25");

    // The recipes it waited on are kept too, each under its own key.
    let derived = store.list("data/prod/derived/").await.unwrap();
    assert_eq!(derived.len(), 3, "{derived:?}");

    // A request that waits anyway (it also queues a job, so promote let it through) is refused
    // when it runs.
    let r = c.post(format!("{base}/sneaky/1")).body("").send().await.unwrap();
    assert_eq!(r.status().as_u16(), 500);
    srv.stop().await;
}

const IMAGES: &str = r#"
asset photo = "ui/photo.png"

type Thumb = { src: Asset<Image>, size: Int }

fn thumbWork(t: Thumb): Asset<Image> / {Derive} {
  let px = Image.decode(t.src);
  let side = if Image.width(px) < Image.height(px) { Image.width(px) } else { Image.height(px) };
  Image.encode(Image.resize(Image.crop(px, 0, 0, side, side), t.size, t.size), "avif", 60)
}

fn thumb(size: Int): Derived<Asset<Image>> { Derived.of(thumbWork, Thumb { src: photo, size: size }) }

// A size from the request, so promote can't make it ahead: the first ask does.
fn home(size: Int): Response { Response.html(200, <main><img src={thumb(size)} alt="thumb" /></main>) }
"#;

/// A 64x48 PNG with a gradient.
fn png() -> Vec<u8> {
    let mut img = image::RgbaImage::new(64, 48);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255]);
    }
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thumbnail_linked_in_a_page_is_made_on_first_ask_and_then_served_for_good() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let photo = png();
    let req = EditRequest {
        source: Some(IMAGES.into()),
        author: "agent:a".into(),
        intent: "thumbs".into(),
        assets: vec![("ui/photo.png".into(), photo.clone())],
        ..Default::default()
    };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes: IndexMap<String, String> = [("GET /t/:size", "home")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(vec!["Derive".into()]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    // The page links the recipe by its key, without making it.
    let page = c.get(format!("{base}/t/16")).send().await.unwrap().text().await.unwrap();
    let at = page.find("/_shadow/d/").expect("a recipe URL");
    let url = page[at..at + "/_shadow/d/".len() + 64].to_string();

    // A URL that names no linked recipe is a 404, so no one can make the server do work.
    let other = format!("/_shadow/d/{}", "0".repeat(64));
    assert_eq!(c.get(format!("{base}{other}")).send().await.unwrap().status().as_u16(), 404);

    // The first ask answers at once with the source image, for a minute, and makes the thumbnail.
    let r = c.get(format!("{base}{url}")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 307);
    assert_eq!(r.headers()["location"], format!("/_shadow/a/{}.png", shadow_core::asset::sha256_hex(&photo)));
    assert_eq!(r.headers()["cache-control"], "public, max-age=60");

    // Once made, it is served for good.
    let mut made = None;
    for _ in 0..500 {
        let r = c.get(format!("{base}{url}")).send().await.unwrap();
        if r.status().as_u16() == 200 {
            made = Some(r);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let r = made.expect("the thumbnail is made");
    assert_eq!(r.headers()["content-type"], "image/avif");
    assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
    let avif = r.bytes().await.unwrap();
    let meta = shadow_core::asset::sniff("t.avif", &avif).unwrap();
    assert_eq!((meta.width, meta.height), (Some(16), Some(16)));

    // The output's own URL serves the same bytes.
    let r = c.get(format!("{base}/_shadow/a/{}.avif", meta.sha256)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.bytes().await.unwrap(), avif);
    srv.stop().await;
}

/// `IMAGES` on a server with one thread for all requests, and how it answers `GET` of a path.
async fn one_thread(log: shadow_server::handler::Log) -> (shadow_server::Server, tempfile::TempDir, impl AsyncFn(&str) -> u16) {
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, eval_threads: 1, ..Default::default() };
    let app = (IMAGES, vec![("ui/photo.png".into(), png())]);
    let (srv, dir) = serve_app_with(Arc::new(MemoryStore::new()), app, &[("GET /t/:size", "home")], &["Derive"], opts, log).await;
    let (base, c) = (format!("http://{}", srv.addr), reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap());
    let get = async move |path: &str| c.get(format!("{base}{path}")).send().await.unwrap().status().as_u16();
    (srv, dir, get)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_go_on_while_a_picture_is_made() {
    let (srv, _dir, get) = one_thread(Arc::new(|_: &str| {})).await;
    let url = recipe_url(&reqwest::Client::new(), format!("http://{}/t/700", srv.addr)).await;
    // A second or more of work, and the page answers before it is done.
    assert_eq!(get(&url).await, 307);
    assert_eq!([get("/t/8").await, get("/t/9").await], [200, 200]);
    assert_eq!(get(&url).await, 307, "the page waited until the picture was made");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recipe_that_failed_is_left_alone_for_a_while() {
    let said = Arc::new(Mutex::new(vec![]));
    let heard = said.clone();
    let (srv, _dir, get) = one_thread(Arc::new(move |line: &str| heard.lock().unwrap().push(line.to_string()))).await;
    let failed = || said.lock().unwrap().iter().filter(|l| l.contains("the width must be 1 to 16384 (got 0)")).count();
    let url = recipe_url(&reqwest::Client::new(), format!("http://{}/t/0", srv.addr)).await;
    assert_eq!(get(&url).await, 307);
    for _ in 0..500 {
        if failed() > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Whoever asks again gets the source, and nothing is done for them.
    for _ in 0..10 {
        assert_eq!(get(&url).await, 307);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(failed(), 1, "{:?}", said.lock().unwrap());
    srv.stop().await;
}

const STATIC_PAGE: &str = r#"
asset photo = "ui/photo.png"

type Thumb = { src: Asset<Image>, size: Int }

fn thumbWork(t: Thumb): Asset<Image> / {Derive} {
  Image.encode(Image.resize(Image.decode(t.src), t.size, t.size), "png", 100)
}

fn thumb(size: Int): Derived<Asset<Image>> { Derived.of(thumbWork, Thumb { src: photo, size: size }) }

fn gallery(): Html { <main><img src={thumb(8)} alt="small" /><img src={thumb(12)} alt="big" /></main> }

fn home(): Response { Response.html(200, gallery()) }
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promote_makes_static_outputs_so_the_first_visitor_gets_them() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(STATIC_PAGE.into()),
        author: "agent:a".into(),
        intent: "gallery".into(),
        assets: vec![("ui/photo.png".into(), png())],
        ..Default::default()
    };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes: IndexMap<String, String> = [("GET /", "home")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();

    // Both thumbnails were made by promote, listed in its evidence and kept under cache/outputs/.
    let made = store.list("cache/outputs/").await.unwrap();
    assert_eq!(made.len(), 2, "{made:?}");
    let (rec, _) = envs.get("prod").await.unwrap().unwrap();
    let ev: serde_json::Value = serde_json::from_str(&store.get(&format!("evidence/{}", rec.evidence.clone().unwrap())).await.unwrap().unwrap().body).unwrap();
    assert_eq!(ev["outputs"].as_array().map(|o| o.len()), Some(2), "{ev}");

    // The first visitor gets each output at once (no redirect to the source), served for good,
    // though the environment doesn't grant Derive: nothing is made while serving.
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let page = c.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    let urls: Vec<&str> = page.match_indices("/_shadow/d/").map(|(i, _)| &page[i..i + "/_shadow/d/".len() + 64]).collect();
    assert_eq!(urls.len(), 2, "{page}");
    for u in urls {
        let r = c.get(format!("{base}{u}")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200, "{u}");
        assert_eq!(r.headers()["cache-control"], "public, max-age=31536000, immutable");
        assert_eq!(r.headers()["content-type"], "image/png");
    }
    srv.stop().await;

    // A second promote of the same code reuses the outputs instead of making them again.
    envs.promote("prod", &h, "human:morgan", PromoteOptions { ..Default::default() }).await.ok();
    assert_eq!(store.list("cache/outputs/").await.unwrap().len(), 2);

    // gc keeps outputs a live version names and removes others once they are old enough.
    let orphan = format!("cache/outputs/{}", "a".repeat(64));
    store.put_if_absent(&orphan, &serde_json::json!({ "media": "image/png", "b64": "", "made": 0 }).to_string()).await.unwrap();
    let report = shadow_deploy::gc::collect_outputs(store.as_ref(), &Default::default()).await.unwrap();
    assert_eq!((report.total, report.live, report.removed.len()), (3, 2, 1), "{report:?}");
    assert!(store.get(&orphan).await.unwrap().is_none());
}

const UPLOADS: &str = r#"
type Thumb = { src: Asset<Image>, size: Int }
type Person = { photo: Upload }
table people: Table<Text, Person>

fn thumbWork(t: Thumb): Asset<Image> / {Derive} {
  Image.encode(Image.resize(Image.decode(t.src), t.size, t.size), "png", 100)
}

fn thumb(a: Asset<Image>, size: Int): Derived<Asset<Image>> { Derived.of(thumbWork, Thumb { src: a, size: size }) }

fn warm(recipes: List<Derived<Asset<Image>>>): Unit / {Derive} {
  List.fold(recipes, (), fn(u, r) => { Derive.get(r); u })
}

// Saving a photo queues its avatar sizes, so they exist before a page shows them.
fn people.save(req: Request): Response / {Db, Jobs, Derive} {
  let id = Option.withDefault(Request.query(req, "id"), "nobody");
  match List.get(Request.files(req), 0) {
    Some(f) => {
      Files.save(f);
      Table.put(people, id, Person { photo: f });
      match Asset.fromFile(f) {
        Some(a) => Jobs.enqueue(warm, [thumb(a, 16)]),
        None => (),
      };
      Response.created(id)
    },
    None => Response.badRequest("no file"),
  }
}

fn people.avatar(id: Text, size: Int): Response / {Db} {
  match Table.get(people, id) {
    Some(p) => match Asset.fromFile(p.photo) {
      Some(a) => Response.html(200, <img src={thumb(a, size)} alt={id} />),
      None => Response.badRequest("not an image"),
    },
    None => Response.notFound("no one"),
  }
}
"#;

async fn recipe_url(c: &reqwest::Client, url: String) -> String {
    let page = c.get(url).send().await.unwrap().text().await.unwrap();
    let at = page.find("/_shadow/d/").unwrap_or_else(|| panic!("{page}"));
    page[at..at + "/_shadow/d/".len() + 64].to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploads_variants_are_warmed_when_it_is_saved_and_others_made_on_first_ask() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(UPLOADS.into()), author: "agent:a".into(), intent: "avatars".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes: IndexMap<String, String> =
        [("POST /people", "people.save"), ("GET /people/:id/avatar/:size", "people.avatar")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let grants = ["Db", "Jobs", "Derive"].iter().map(|s| s.to_string()).collect();
    envs.create("prod", Some(routes), Some(grants), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, background_ms: 40, ..Default::default() };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();

    let photo = png();
    let b = "----shadowavatar";
    let mut body = format!("--{b}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"me.png\"\r\nContent-Type: image/png\r\n\r\n").into_bytes();
    body.extend(&photo);
    body.extend(format!("\r\n--{b}--\r\n").as_bytes());
    let r = c.post(format!("{base}/people?id=ada")).header("content-type", format!("multipart/form-data; boundary={b}")).body(body).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 201);

    // The size the save warmed is made by its job, and served for good.
    let warmed = recipe_url(&c, format!("{base}/people/ada/avatar/16")).await;
    let mut ok = false;
    for _ in 0..500 {
        let r = c.get(format!("{base}{warmed}")).send().await.unwrap();
        if r.headers().get("cache-control").is_some_and(|v| v == "public, max-age=31536000, immutable") {
            assert_eq!(r.headers()["content-type"], "image/png");
            let made = image::load_from_memory(&r.bytes().await.unwrap()).unwrap();
            assert_eq!((made.width(), made.height()), (16, 16));
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ok, "the warmed size was never made");

    // A size nobody warmed: the first ask shows the upload itself for a minute while it is made.
    let cold = recipe_url(&c, format!("{base}/people/ada/avatar/24")).await;
    let r = c.get(format!("{base}{cold}")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers()["cache-control"], "public, max-age=60");
    assert_eq!(r.bytes().await.unwrap().as_ref(), photo.as_slice());
    let mut made = false;
    for _ in 0..500 {
        let r = c.get(format!("{base}{cold}")).send().await.unwrap();
        if r.headers()["cache-control"] == "public, max-age=31536000, immutable" {
            made = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(made, "the cold size was never made");
    srv.stop().await;
}
