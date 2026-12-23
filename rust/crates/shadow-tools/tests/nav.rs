//! Search by name, type, effect and route, and workbench files with hash-guarded
//! saves.

use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_runtime::router::ROUTER;
use shadow_store::{MemoryStore, ObjectStore};
use shadow_tools::nav::Navigator;
use shadow_tools::workbench::{SaveOptions, SaveResult, WorkbenchEntry, render_workbench, save_workbench};
use std::sync::Arc;

const NOTES: &str = r#"
type Note = { id: Text, body: Text }

fn notes.get(id: Text): Option<Note> / {Db} {
  match Db.get("note:" ++ id) {
    Some(b) => Some(Note { id: id, body: b }),
    None => None,
  }
}

fn notes.add(id: Text, body: Text): Text / {Db, Log} {
  Db.put("note:" ++ id, body);
  Log.info("note " ++ id);
  id
}

fn notes.show(id: Text): Text / {Db} {
  match notes.get(id) {
    Some(n) => n.body,
    None => "no note " ++ id,
  }
}

origin stripe = "https://api.stripe.com"

fn billing.charge(who: Text, cents: Int): Text / {Net} {
  match Http.send(stripe, Request.post("/v1/charges") |> Request.withBody("customer=" ++ who ++ "&amount=" ++ Int.toText(cents))) {
    Ok(r) => Response.body(r),
    Err(_) => "failed",
  }
}

fn shop.checkout(who: Text): Text / {Net, Log} {
  Log.info("checkout " ++ who);
  billing.charge(who, 500)
}
"#;

fn app() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../examples/app.shd")).unwrap()
}

async fn edit(cb: &mut Codebase, source: &str, author: &str, intent: &str) {
    let req = EditRequest { source: Some(source.into()), author: author.into(), intent: intent.into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
}

async fn setup() -> (Environments, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    edit(&mut cb, &app(), "human:morgan", "load app").await;
    edit(&mut cb, NOTES, "human:morgan", "notes and billing").await;
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let routes: IndexMap<String, String> =
        [("GET /hello/:name", "api.hello"), ("GET /users/:id", "api.getUser"), ("POST /users/:id", "api.createUser"), ("GET /notes/:id", "notes.show")]
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
    envs.create("prod", Some(routes), Some(vec!["Db".into(), "Log".into()]), None, "human:morgan").await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    (envs, dir)
}

async fn ns(envs: &mut Environments) -> NsMap {
    Navigator::new(envs).ns("main").await.unwrap().1
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_name_exact_last_segment_prefix_and_fuzzy() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let ns = ns(&mut envs).await;
    let cb = &envs.cb;
    assert_eq!(Navigator::find_by_name(cb, &ns, "notes.add", 50)[0].name, "notes.add");
    assert_eq!(Navigator::find_by_name(cb, &ns, "checkout", 50)[0].name, "shop.checkout");
    let found = |q: &str| Navigator::find_by_name(cb, &ns, q, 50).into_iter().map(|h| h.name).collect::<Vec<_>>();
    for by_words in ["noad", "na", "no.a"] {
        assert!(found(by_words).contains(&"notes.add".to_string()), "the beginnings of its words: {by_words}");
    }
    assert_eq!(found("agu"), ["api.getUser"]);
    assert_eq!(found("add notes"), ["notes.add"], "each word somewhere in it");
    // The letters in order, as `greet` has those of `get`, only when nothing matches better.
    assert!(found("ntsadd").contains(&"notes.add".to_string()));
    let get = found("get");
    assert!(get.contains(&"notes.get".to_string()) && get.contains(&"api.getUser".to_string()) && !get.contains(&"greet".to_string()), "{get:?}");
    let put = found("put");
    assert!(put.contains(&"Table.put".to_string()) && !put.contains(&"shop.checkout".to_string()), "nor when something built in does: {put:?}");
    // Built-in types and traits are found like functions, each by the name that code writes.
    let failure = &Navigator::find_by_name(cb, &ns, "HttpFail", 50)[0];
    assert_eq!((failure.name.as_str(), failure.kind.as_str(), failure.sig.starts_with("TimedOut | ")), ("HttpFailure", "builtin", true));
    assert_eq!((found("Order")[0].as_str(), found("List")[0].as_str(), found("encode image")), ("Order", "List", vec![]));
    let image = found("Image");
    assert!(image.contains(&"Image.encode".to_string()) && !image.iter().any(|n| n.contains('@')), "{image:?}");
    assert_eq!(Navigator::find_by_type(cb, &ns, "Pixels, Text, Int -> Asset<Image>", 50).unwrap()[0].name, "Image.encode");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_type_shape_matches_regardless_of_names_order_or_extra_parameters() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let ns = ns(&mut envs).await;
    let cb = &envs.cb;
    let exact = Navigator::find_by_type(cb, &ns, "Text -> Option<Note>", 50).unwrap();
    assert_eq!((exact[0].name.as_str(), exact[0].why.as_deref()), ("notes.get", Some("exact")));
    let swapped = Navigator::find_by_type(cb, &ns, "Int, Text -> Text", 50).unwrap();
    assert_eq!((swapped[0].name.as_str(), swapped[0].why.as_deref()), ("billing.charge", Some("same parameters, another order")));
    assert!(Navigator::find_by_type(cb, &ns, "Text -> Text", 50).unwrap().iter().any(|h| h.name == "Text.upper" && h.kind == "builtin"));
    let pure: Vec<String> = Navigator::find_by_type(cb, &ns, "Text -> Text / {}", 50).unwrap().into_iter().map(|h| h.name).collect();
    assert!(pure.contains(&"greet".to_string()) && !pure.contains(&"api.getUser".to_string()) && !pure.contains(&"Http.read".to_string()));
    assert!(Navigator::find_by_type(cb, &ns, "Option<Note>", 50).unwrap().iter().any(|h| h.name == "notes.get"));
    assert!(Navigator::find_by_type(cb, &ns, "List<a>, fn(a) -> b -> List<b>", 50).unwrap().iter().any(|h| h.name == "List.map"));
    let e = Navigator::find_by_type(cb, &ns, "Text -> Notee", 50).unwrap_err();
    assert!(e.message().contains("unknown type 'Notee'"), "{}", e.message());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_type_knows_the_built_in_types_and_what_a_type_is_of() {
    let (mut envs, _d) = setup().await;
    let src = "fn page.of(title: Text): Html { <h1>{title}</h1> }
fn page.parsed(t: Text): Result<Int, Text> { match Text.toInt(t) { Some(n) => Ok(n), None => Err(\"no\") } }
fn page.named(t: Text): Result<Text, Text> { Ok(t) }";
    edit(&mut envs.cb, src, "agent:a", "a page").await;
    let ns = ns(&mut envs).await;
    let found =
        |q: &str| Navigator::find_by_type(&envs.cb, &ns, q, 50).unwrap().into_iter().map(|h| h.name).filter(|n| n.starts_with("page.")).collect::<Vec<_>>();
    assert_eq!(found("Text -> Html"), ["page.of"]);
    assert_eq!(found("Text -> Result<Int, Text>"), ["page.parsed"]);
    assert_eq!(found("Text -> Result<a, Text>"), ["page.named", "page.parsed"], "a small letter stands for any type");
    assert_eq!(found("Text -> Result"), ["page.named", "page.parsed"], "of anything, where it isn't said");
    let e = Navigator::find_by_type(&envs.cb, &ns, "Text -> Htlm", 50).unwrap_err();
    assert!(e.message().contains("did you mean Html?"), "{}", e.message());
    let near = |q: &str| Navigator::find_by_type(&envs.cb, &ns, q, 50).unwrap_err().detail["suggestions"].clone();
    assert_eq!((near("Htlm"), near("Resu")), (serde_json::json!(["Html"]), serde_json::json!(["Result"])), "and half a name what it may become");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_type_takes_an_effect_for_what_it_covers() {
    let (mut envs, _d) = setup().await;
    let src = "table jots: Table<Text, Int>\nfn jots.of(id: Text): Option<Int> / {Db<jots>} { Table.get(jots, id) }";
    edit(&mut envs.cb, src, "agent:a", "a table").await;
    let rename = EditRequest { renames: vec![("jots".into(), "tallies".into())], author: "agent:a".into(), intent: "rename".into(), ..Default::default() };
    envs.cb.edit("main", &rename).await.unwrap();
    let ns = ns(&mut envs).await;
    let found = |effects: &str| {
        Navigator::find_by_type(&envs.cb, &ns, &format!("Text -> Option<Int> / {{{effects}}}"), 50).unwrap().iter().any(|h| h.name == "jots.of")
    };
    assert!(found("Db") && found("Db<tallies>") && found("Log, Db"), "by all of `Db`, or by the table as it is called");
    assert!(!found("") && !found("Log") && !found("Db<notes>"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_effect_direct_and_through_whom() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let ns = ns(&mut envs).await;
    let hits: Vec<(String, String)> = Navigator::find_by_effect(&envs.cb, &ns, "net").unwrap().into_iter().map(|h| (h.name, h.why.unwrap())).collect();
    assert_eq!(hits, [("billing.charge".to_string(), "calls Http.send".to_string()), ("shop.checkout".to_string(), "via billing.charge".to_string())]);
    assert!(Navigator::find_by_effect(&envs.cb, &ns, "Paymnts").unwrap_err().message().contains("unknown effect"));
    // Half a name is told what it may become.
    let near = |e: &str| Navigator::find_by_effect(&envs.cb, &ns, e).unwrap_err().detail["suggestions"].clone();
    assert_eq!((near("ra"), near("Randon")), (serde_json::json!(["Random", "RateLimit"]), serde_json::json!(["Random"])));
}

/// An effect that the code declares is found as a built-in one is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_an_effect_of_ones_own() {
    let (mut envs, _d) = setup().await;
    let src = r#"
effect mail.Post { fn send(to: Text): Bool }
fn mail.welcome(who: Text): Bool / {mail.Post} { mail.Post.send(who) }
fn mail.again(who: Text): Bool / {mail.Post, Log} { Log.info(who); mail.welcome(who) }
fn mail.quiet(who: Text): Bool / {Log} { handle mail.again(who) with mail.Post { send(_) => resume(true) } }
"#;
    edit(&mut envs.cb, src, "human:morgan", "mail").await;
    let ns = ns(&mut envs).await;
    for named in ["mail.Post", "post"] {
        let hits: Vec<(String, String)> = Navigator::find_by_effect(&envs.cb, &ns, named).unwrap().into_iter().map(|h| (h.name, h.why.unwrap())).collect();
        assert_eq!(hits, [("mail.welcome".to_string(), "calls mail.Post.send".to_string()), ("mail.again".to_string(), "via mail.welcome".to_string())]);
    }
    let unknown = Navigator::find_by_effect(&envs.cb, &ns, "mail.Pots").unwrap_err();
    assert!(unknown.message().contains("mail.Post"), "{}", unknown.message());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_route_live_handler_and_what_it_reaches() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let hit = Navigator::new(&mut envs).find_route(Some("GET"), "/notes/42", None, "main").await.unwrap().remove(0);
    assert_eq!((hit.env.as_str(), hit.route.as_str(), hit.name.as_str(), hit.live), ("prod", "GET /notes/:id", "notes.show", true));
    assert_eq!(hit.reaches, ["notes.get", "notes.show"]);
    // A route on an environment that has not been promoted yet resolves on the branch.
    let routes: IndexMap<String, String> = [("POST /checkout/:who".to_string(), "shop.checkout".to_string())].into_iter().collect();
    envs.create("staging", Some(routes), Some(vec!["Log".into()]), None, "human:morgan").await.unwrap();
    let pending = Navigator::new(&mut envs).find_route(None, "/checkout/ada", None, "main").await.unwrap().remove(0);
    assert_eq!((pending.env.as_str(), pending.live), ("staging", false));
    assert_eq!(pending.reaches, ["billing.charge", "shop.checkout"]);
}

/// A part of a path finds the routes it is in, where nothing answers it. A handler that a router
/// has goes by its own name, not by what promote made to call it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn find_by_a_part_of_a_route() {
    let (mut envs, _d) = setup().await;
    let src = r#"
type At = { id: Text }
fn shop.order(at: Path<At>): Text { at.value.id }
fn shop.orders(_r: Request): Text { "none" }
fn shop.router(): Router {
  Router.routes([Route.get("/api/orders", shop.orders), Route.get("/api/orders/:id", shop.order), Route.post("/api/orders/:id/lines", shop.orders)])
}
"#;
    edit(&mut envs.cb, src, "agent:a", "orders").await;
    let routes: IndexMap<String, String> = [(ROUTER.to_string(), "shop.router".to_string())].into_iter().collect();
    envs.create("shop", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("shop", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let mut found = async |m: Option<&str>, p: &str| {
        let hits = Navigator::new(&mut envs).find_route(m, p, None, "main").await.unwrap();
        hits.into_iter().map(|h| format!("{} {}{}", h.route, h.name, if h.near { " near" } else { "" })).collect::<Vec<_>>()
    };
    assert_eq!(found(None, "/api/orders/7").await, ["GET /api/orders/:id shop.order"]);
    let all = ["GET /api/orders shop.orders near", "GET /api/orders/:id shop.order near", "POST /api/orders/:id/lines shop.orders near"];
    assert_eq!(found(None, "/ord").await, all);
    assert_eq!(found(None, "/api").await, all);
    assert_eq!(found(Some("GET"), "/API/or").await, all[..2]);
    assert_eq!(found(None, "/orders/7/li").await, all[2..]);
    assert!(found(None, "/rders").await.is_empty() && found(Some("PUT"), "/api").await.is_empty());
}

/// Two names for one body: search, routes and workbench files say the one the code was written with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_with_the_same_code_are_told_apart() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let src = r#"
fn a.tell(t: Text): Unit / {Log} { Log.info(t) }
fn b.tell(t: Text): Unit / {Log} { Log.info(t) }
fn a.run(): Unit / {Log} { a.tell("a") }
fn b.run(): Unit / {Log} { b.tell("b") }
"#;
    edit(&mut envs.cb, src, "human:morgan", "two of a kind").await;
    let ns = ns(&mut envs).await;
    assert_eq!(ns["a.tell"], ns["b.tell"]);
    let hits = Navigator::find_by_effect(&envs.cb, &ns, "log").unwrap();
    let via = |n: &str| hits.iter().find(|h| h.name == n).unwrap().why.clone().unwrap();
    assert_eq!((via("a.run"), via("b.run")), ("via a.tell".to_string(), "via b.tell".to_string()));
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let callers = Navigator::new(&mut envs).callers_index(&h).await.unwrap();
    assert_eq!(callers.of(&ns, "a.tell", &ns["a.tell"]), ["a.run"]);
    assert_eq!(callers.of(&ns, "b.tell", &ns["b.tell"]), ["b.run"]);
    // A route to one of them is served under its name, and reaches what that one calls.
    let routes: IndexMap<String, String> = [("GET /b".to_string(), "b.run".to_string())].into_iter().collect();
    envs.create("staging", Some(routes), Some(vec!["Log".into()]), None, "human:morgan").await.unwrap();
    let hit = Navigator::new(&mut envs).find_route(None, "/b", None, "main").await.unwrap().remove(0);
    assert_eq!((hit.name.as_str(), hit.reaches), ("b.run", vec!["b.run".to_string(), "b.tell".to_string()]));
    // A workbench file shows the name, and saving it as it is changes nothing.
    let cb = &mut envs.cb;
    let text = render_workbench(cb, "main", &[WorkbenchEntry::new("b.run")], None).await.unwrap();
    assert!(text.contains("b.tell(\"b\")"), "{text}");
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    assert_eq!(save_workbench(cb, &text, &human).await.unwrap().status(), "noop");
    // Calling the other one is a change, though the code hashes the same.
    assert_eq!(save_workbench(cb, &text.replace("b.tell(", "a.tell("), &human).await.unwrap().status(), "saved");
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(cb.callers(&ns, "a.tell").await.unwrap(), ["a.run", "b.run"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_saves_only_what_changed_and_refuses_what_moved_under_you() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    let text = render_workbench(cb, "main", &[WorkbenchEntry::new("notes.add"), WorkbenchEntry::new("notes.show")], Some("test")).await.unwrap();
    assert!(regex::Regex::new(r"(?m)^//@ notes\.add sh1_").unwrap().is_match(&text));
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    assert_eq!(save_workbench(cb, &text, &human).await.unwrap().status(), "noop");
    let commented = text.replace("  id\n}", "  // the id is the result\n  id\n}");
    assert_eq!(save_workbench(cb, &commented, &human).await.unwrap().status(), "noop");
    // An agent changes notes.show while the human has the workbench open.
    edit(cb, r#"fn notes.show(id: Text): Text / {Db} { "?" }"#, "agent:claude", "stub show").await;
    let mine = text.replace(r#"Log.info("note " ++ id)"#, r#"Log.info("added note " ++ id)"#);
    let SaveResult::Saved { result, text: saved, .. } = save_workbench(cb, &mine, &human).await.unwrap() else { panic!("not saved") };
    let ops: Vec<String> = result.ops.iter().map(|o| serde_json::to_value(o).unwrap()["op"].as_str().unwrap().to_string()).collect();
    assert_eq!(ops, ["replace"]);
    let now = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert!(saved.contains(&format!("//@ notes.add {}", now["notes.add"])));
    assert!(!saved.contains(&format!("//@ notes.show {}", now["notes.show"])));
    // Editing notes.show too is refused, with who changed it and why.
    let theirs = saved.replace(r#""no note " ++ id"#, r#""nothing for " ++ id"#);
    let SaveResult::Conflict { conflicts, message } = save_workbench(cb, &theirs, &human).await.unwrap() else { panic!("no conflict") };
    assert_eq!(conflicts[0].name, "notes.show");
    assert_eq!(conflicts[0].by.as_ref().unwrap().author, "agent:claude");
    assert!(regex::Regex::new(r#"moved under you.*agent:claude \("stub show"\)"#).unwrap().is_match(&message), "{message}");
    let after = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(after["notes.add"], now["notes.add"], "a refused save writes nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workbench_drafts_type_errors_and_renames() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    let text = render_workbench(cb, "main", &[WorkbenchEntry::new("greet"), WorkbenchEntry::new("api.hello")], None).await.unwrap();
    let before = cb.ns_hash_of("main").await.unwrap();
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    let broken = text.replace("fn greet(name: Text)", "fn greet(name Text)");
    assert_eq!(save_workbench(cb, &broken, &human).await.unwrap().status(), "draft");
    assert_eq!(cb.ns_hash_of("main").await.unwrap(), before);
    let wrong = text.replace(r#""Hello, " ++ name"#, r#""Hello, " ++ 3"#);
    let SaveResult::Rejected { diags, .. } = save_workbench(cb, &wrong, &human).await.unwrap() else { panic!("not rejected") };
    let line = wrong.split('\n').position(|l| l.contains("++ 3")).unwrap();
    assert_eq!((diags[0].line, diags[0].col, diags[0].code.as_str()), (line, wrong.split('\n').nth(line).unwrap().find('3'), "S0302"));
    let renamed = text.replace("fn greet(", "fn greeting(").replace("greet(name)", "greeting(name)");
    let SaveResult::Saved { text: t2, .. } = save_workbench(cb, &renamed, &human).await.unwrap() else { panic!("rename not saved") };
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert!(ns.contains_key("greeting") && !ns.contains_key("greet"));
    let more = format!("{t2}\nfn greetTwice(n: Text): Text {{ greeting(n) ++ greeting(n) }}\n");
    let SaveResult::Saved { text: t3, .. } = save_workbench(cb, &more, &human).await.unwrap() else { panic!("add not saved") };
    assert!(regex::Regex::new(r"(?m)^//@ greetTwice sh1_").unwrap().is_match(&t3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workbench_header_imports_names_for_every_definition_in_it() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    let text = render_workbench(cb, "main", &[WorkbenchEntry::new("notes.show")], Some("test")).await.unwrap();
    let before = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    // The same code written through an import: nothing to save, because nothing changed.
    let short = format!("use notes.{{get}}\n{}", text.replace("match notes.get(id)", "match get(id)"));
    assert_eq!(save_workbench(cb, &short, &human).await.unwrap().status(), "noop");
    // A change written with the import saves, and stores full references.
    let changed = short.replace(r#""no note " ++ id"#, r#""nothing for " ++ id"#);
    assert_eq!(save_workbench(cb, &changed, &human).await.unwrap().status(), "saved");
    let after = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_ne!(after["notes.show"], before["notes.show"]);
    let shown = shadow_tools::workbench::render_def(cb, &after, "notes.show", &after["notes.show"]);
    assert!(shown.contains("match notes.get(id)"), "{shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workbench_saves_an_impl_under_the_name_it_has() {
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    edit(cb, "type shapes.Size = { n: Int }\ntrait Big<a> { fn big(x: a): Int }", "human:morgan", "sizes").await;
    edit(cb, "use shapes.{Size}\nimpl Big<Size> { fn big(s: Size): Int { s.n } }", "human:morgan", "how big").await;
    let text = render_workbench(cb, "main", &[WorkbenchEntry::new("Big.Size")], None).await.unwrap();
    assert!(text.contains("\nimpl Big<shapes.Size> {"), "{text}");
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    assert_eq!(save_workbench(cb, &text, &human).await.unwrap().status(), "noop");
    let changed = text.replace("s.n", "s.n + 1");
    let SaveResult::Saved { result, .. } = save_workbench(cb, &changed, &human).await.unwrap() else { panic!("not saved") };
    assert_eq!(result.ops.iter().flat_map(|o| o.names()).collect::<Vec<_>>(), ["Big.Size"]);
    // Without the line that says which version it was, it could undo what someone else did.
    let unmarked = text.lines().filter(|l| !l.starts_with("//@")).collect::<Vec<_>>().join("\n");
    let SaveResult::Conflict { conflicts, .. } = save_workbench(cb, &unmarked, &human).await.unwrap() else { panic!("no conflict") };
    assert_eq!(conflicts[0].name, "Big.Size");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workbench_saves_every_kind_of_definition() {
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    let rule = "type Named = { name: Text }\nfn once<k, r, a>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }";
    edit(cb, rule, "human:morgan", "for a table").await;
    for (name, written, now) in [
        ("shade", "fn shade(): Int { 1 }", "fn shade(): Int { 2 }"),
        ("lib.shade", "pub fn lib.shade(): Int { 1 }", "pub fn lib.shade(): Int { 2 }"),
        ("Shade", "type Shade = Dark | Light", "type Shade = | Dark | Light | Grey"),
        ("Code", "opaque type Code = { digits: Text }", "opaque type Code = { digits: Text, length: Int }"),
        ("adds", "test adds { 1 + 1 == 2 }", "test adds { 1 + 2 == 3 }"),
        ("Shown", "trait Shown<a> { fn shown(x: a): Text }", "trait Shown<a> { fn shown(x: a, y: Bool): Text }"),
        ("Mail", "effect Mail { fn mail(to: Text): Unit }", "effect Mail { fn mail(x: Text, y: Text): Unit }"),
        ("todos", "table todos: Table<Text, Int>", "table todos: Table<Int, Int>"),
        ("ruled", "#[once(.name)] table ruled: Table<Int, Named>", "#[once(\n  .name\n)]\n// Twice.\n#[once(.name)]\ntable ruled: Table<Int, Named>"),
        ("bank", "origin bank = \"https://bank.example.com\"", "origin bank = \"https://api.bank.example.com\""),
        ("approved", "signal approved: Bool", "signal approved: Int"),
    ] {
        edit(cb, written, "human:morgan", "as it was").await;
        let text = render_workbench(cb, "main", &[WorkbenchEntry::new(name)], None).await.unwrap();
        assert_eq!(save_workbench(cb, &text, &human).await.unwrap().status(), "noop", "{text}");
        let (header, _) = text.split_once(&format!("//@ {name} ")).unwrap();
        let marker = text.lines().find(|l| l.starts_with("//@ ")).unwrap();
        let saved = save_workbench(cb, &format!("{header}{marker}\n{now}\n"), &human).await.unwrap();
        let SaveResult::Saved { result, .. } = &saved else { panic!("{now}: {}", saved.to_json()) };
        assert_eq!(result.ops.iter().flat_map(|o| o.names()).collect::<Vec<_>>(), [name]);
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        let stored = shadow_tools::workbench::render_def(cb, &ns, name, &ns[name]);
        let words = |t: &str| t.trim_start_matches("pub ").replace("// Twice.", "").split_whitespace().collect::<String>();
        assert_eq!(words(&stored).replace(",}", "}"), words(now));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workbench_says_what_it_cant_read() {
    let (mut envs, _d) = setup().await;
    let cb = &mut envs.cb;
    let human = SaveOptions { author: "human:morgan".into(), ..Default::default() };
    let text = "// Shadowlang workbench · branch main\n\ntabel todos: Table<Text, Int>\n";
    let SaveResult::Draft { message, diags } = save_workbench(cb, text, &human).await.unwrap() else { panic!("it was passed over") };
    assert!(message.starts_with("kept as a draft: line 3 does not parse yet"), "{message}");
    assert_eq!((diags[0].line, diags[0].col), (2, Some(0)));
    // A `use` line may be as long as it likes.
    let text = "use notes.{\n  show,\n  get as one,\n}\n\nfn both(): Bool / {Db} {\n  show(\"a\") == \"\" && Option.isSome(one(\"b\"))\n}\n";
    assert_eq!(save_workbench(cb, text, &human).await.unwrap().status(), "saved");
}
