//! What two changes did to one definition is put together where it fits.

use crate::orders::Rng;
use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap, PatchOp};
use shadow_store::MemoryStore;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

pub async fn edit(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    let req = EditRequest { source: Some(src.into()), author: format!("human:{branch}"), intent: format!("by {branch}"), ..Default::default() };
    cb.edit(branch, &req).await.unwrap_or_else(|e| panic!("{e}\n{src}"))
}

pub async fn names(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

pub async fn view(cb: &mut Codebase, branch: &str, name: &str) -> String {
    let ns = names(cb, branch).await;
    cb.view(&ns, name).await.unwrap()
}

/// The names that a merge put together, and the ones that a branch holds as conflicts.
fn both(r: &EditResult) -> Vec<&str> {
    r.both.iter().map(|h| h.name.as_str()).collect()
}

pub async fn held(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.held(branch).await.unwrap().into_iter().map(|h| h.name).collect()
}

/// `base` on main, and what a branch `feature` and then main make of it.
pub async fn two(base: &str, feature: &str, main: &str) -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, "main", base).await;
    cb.fork("main", "feature").await.unwrap();
    edit(&mut cb, "feature", feature).await;
    edit(&mut cb, "main", main).await;
    cb
}

/// Merge `feature` into main and main into `feature`, from what they are now, and check that they
/// come to the same: as a preview says, and as their changes give it from nothing.
async fn merged(cb: &mut Codebase) -> EditResult {
    let other = format!("other-way-{}", cb.branches().await.unwrap().len());
    cb.fork("main", &other).await.unwrap();
    let (ptr, _) = cb.get_branch("feature").await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    let preview = cb.preview("main", &heads).await.unwrap();
    let r = cb.merge("feature", "main", "human:morgan").await.unwrap();
    let ns = names(cb, "main").await;
    assert_eq!(cb.put_ns(&preview.ns), r.result);
    assert_eq!((&preview.both, &preview.todos), (&r.both, &r.todos));
    assert_eq!(preview.held, cb.held("main").await.unwrap());

    cb.merge(&other, "feature", "human:morgan").await.unwrap();
    assert_eq!(names(cb, "feature").await, ns, "the other way round");
    let (ptr, _) = cb.get_branch("main").await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    assert_eq!(cb.materialize(&heads).await.unwrap(), ns, "from nothing");
    r
}

pub const APP: &str = r#"
fn home(req: Request): Response { Response.text(200, "Hello!") }
fn books(req: Request): Response { Response.text(200, "Dune") }

fn ago(minutes: Int): Text {
  if minutes < 60 {
    Int.toText(minutes) ++ " minutes ago"
  } else if minutes < 1440 {
    Int.toText(minutes / 60) ++ " hours ago"
  } else {
    "yesterday"
  }
}

fn router(): Router {
  Router.routes([
    Route.get("/", home),
    Route.get("/books", books),
  ])
}
"#;

pub fn ago(minutes: &str, day: &str) -> String {
    format!(
        "fn ago(minutes: Int): Text {{\n  if minutes < 60 {{\n    Int.toText(minutes) ++ \" {minutes} ago\"\n  }} else if minutes < 1440 {{\n    Int.toText(minutes / 60) ++ \" hours ago\"\n  }} else {{\n    \"{day}\"\n  }}\n}}\n"
    )
}

/// The routes of `APP`, and one more to a function that is new.
fn with_route(name: &str) -> String {
    format!(
        "fn {name}(req: Request): Response {{ Response.text(200, \"{name}\") }}\nfn router(): Router {{\n  Router.routes([Route.get(\"/\", home), Route.get(\"/books\", books), Route.get(\"/{name}\", {name})])\n}}\n"
    )
}

#[tokio::test]
async fn two_people_add_a_route_and_change_one_function() {
    let feature = ago("min", "yesterday") + &with_route("health");
    let main = ago("minutes", "a day ago") + &with_route("about");
    let mut cb = two(APP, &feature, &main).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["ago", "router"]);
    assert!(held(&mut cb, "main").await.is_empty());
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    assert_eq!(view(&mut cb, "main", "ago").await + "\n", ago("min", "a day ago"));
    let router = view(&mut cb, "main", "router").await;
    let at = |route: &str| router.find(route).unwrap_or_else(|| panic!("{route} is not in\n{router}"));
    assert!(at("\"/books\"") < at("\"/about\"") && at("\"/about\"") < at("\"/health\""), "{router}");
}

#[tokio::test]
async fn it_makes_no_difference_who_merges_what_first() {
    // Three people add a route each. Two branches get all of them, on different ways.
    let mut cb = fresh().await;
    edit(&mut cb, "main", APP).await;
    for b in ["health", "about", "cart"] {
        cb.fork("main", b).await.unwrap();
        edit(&mut cb, b, &with_route(b)).await;
    }
    cb.fork("about", "other").await.unwrap();
    for (from, into) in [("health", "main"), ("about", "main"), ("cart", "main"), ("cart", "other"), ("health", "other")] {
        assert_eq!(both(&cb.merge(from, into, "human:morgan").await.unwrap()), if from == "health" && into == "main" { vec![] } else { vec!["router"] });
    }
    assert_eq!(names(&mut cb, "main").await, names(&mut cb, "other").await);
    // Both go on from there, and what they have in common is no difference.
    edit(&mut cb, "other", "fn cart(req: Request): Response { Response.text(200, \"empty\") }").await;
    let routes = view(&mut cb, "main", "router").await;
    edit(&mut cb, "main", &routes.replace("\"/health\"", "\"/up\"")).await;
    edit(&mut cb, "other", &routes.replace("\"/cart\"", "\"/basket\"")).await;
    let r = cb.merge("other", "main", "human:morgan").await.unwrap();
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec!["router"], vec![]));
    let gives = routes.replace("\"/health\"", "\"/up\"").replace("\"/cart\"", "\"/basket\"");
    assert_eq!(view(&mut cb, "main", "router").await, gives);
}

#[tokio::test]
async fn it_is_one_more_change_that_comes_after_both() {
    let mut cb = two(APP, &ago("min", "yesterday"), &ago("minutes", "a day ago")).await;
    let was = cb.changes("main", 10).await.unwrap().changes[0].id.clone();
    let (ptr, _) = cb.get_branch("feature").await.unwrap().unwrap();
    let theirs = cb.branch_heads(&ptr).await.unwrap();
    let r = cb.merge("feature", "main", "human:morgan").await.unwrap();
    let changes = cb.changes("main", 10).await.unwrap().changes;
    let c = &changes[0];
    assert_eq!((c.author.as_str(), c.intent.as_str()), ("human:morgan", "Keep both changes to ago"));
    assert!(c.deps.contains(&was) && c.deps.contains(&theirs[0]), "{:?}", c.deps);
    assert_eq!(c.names().into_iter().collect::<Vec<_>>(), ["ago"]);
    // The merge says whose changes it brought, and not that one.
    let log = cb.log("main", 1).await.unwrap();
    assert_eq!(log[0].patch.intent, "Merge feature: by feature");
    assert_eq!(r.both[0].candidates.len(), 2);
    // Merging again brings nothing.
    assert!(cb.merge("feature", "main", "human:morgan").await.unwrap().noop);
}

#[tokio::test]
async fn one_spot_changed_two_ways_stays_a_conflict() {
    let base = "fn limit(): Int { 10 }\nfn both(a: Int): Int {\n  let one = a + 1;\n  let two = a + 2;\n  one * two\n}\n";
    let one = "fn limit(): Int { 20 }\nfn both(a: Int): Int {\n  let one = a + 10;\n  let two = a + 2;\n  one * two\n}\n";
    let other = "fn limit(): Int { 30 }\nfn both(a: Int): Int {\n  let one = a + 1;\n  let two = a + 20;\n  one * two\n}\n";
    let mut cb = two(base, one, other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["both"]);
    assert_eq!(held(&mut cb, "main").await, ["limit"]);
    assert_eq!(view(&mut cb, "main", "limit").await, "fn limit(): Int {\n  20\n}");
    let code = view(&mut cb, "main", "both").await;
    assert!(code.contains("a + 10") && code.contains("a + 20"), "{code}");
}

#[tokio::test]
async fn what_does_not_check_together_stays_a_conflict() {
    // One side takes a value out that the other starts to use.
    let base = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2\n}\nfn g(a: Int): Int {\n  let x = a;\n  let y = 1;\n  x + y\n}\n";
    let one = "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2\n}\nfn g(a: Int): Int {\n  let x = a * 3;\n  let y = 1;\n  x + y\n}\n";
    let other = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2 + y\n}\nfn g(a: Int): Int {\n  let x = a;\n  let y = 7;\n  x + y\n}\n";
    let mut cb = two(base, one, other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["g"], "what is wrong with `f` says nothing of `g`");
    assert_eq!(held(&mut cb, "main").await, ["f"]);
}

#[tokio::test]
async fn code_is_compared_by_what_it_calls_things_now() {
    // main gives `price` another parameter and `tax` another name, the branch changes another line
    // of the code that uses both.
    let base = "fn price(n: Int): Int { n * 5 }\nfn tax(n: Int): Int { n / 10 }\nfn total(n: Int): Int {\n  let p = price(n);\n  let shipping = 3;\n  p + tax(p) + shipping\n}\n";
    let mut cb = two(
        base,
        "fn total(n: Int): Int {\n  let p = price(n);\n  let shipping = 4;\n  p + tax(p) + shipping\n}\n",
        "fn price(n: Int, each: Int): Int { n * each }\nfn total(n: Int): Int {\n  let p = price(n, 7);\n  let shipping = 3;\n  p + tax(p) + shipping\n}\n",
    )
    .await;
    cb.edit("main", &EditRequest { renames: vec![("tax".into(), "vat".into())], author: "human:main".into(), intent: "vat".into(), ..Default::default() })
        .await
        .unwrap();
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["total"]);
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    assert_eq!(view(&mut cb, "main", "total").await, "fn total(n: Int): Int {\n  let p = price(n, 7);\n  let shipping = 4;\n  p + vat(p) + shipping\n}");
}

#[tokio::test]
async fn a_type_and_the_code_that_makes_it_go_together() {
    let base = "type Book = { title: Text }\nfn book(t: Text): Book {\n  Book { title: t }\n}\nfn say(b: Book): Text {\n  b.title\n}\n";
    let one = "type Book = { title: Text, year: Int }\nfn book(t: Text): Book {\n  Book { title: t, year: 1965 }\n}\n";
    let other = "type Book = { title: Text, author: Text }\nfn book(t: Text): Book {\n  Book { title: t, author: \"Herbert\" }\n}\nfn say(b: Book): Text {\n  b.title ++ \" by \" ++ b.author\n}\n";
    let mut cb = two(base, one, other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Book", "book"]);
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    assert_eq!(view(&mut cb, "main", "Book").await, "type Book = {\n  author: Text,\n  title: Text,\n  year: Int\n}");
    // The code of only one side follows the type.
    let (ns, hash) = (names(&mut cb, "main").await, cb.ns_hash_of("main").await.unwrap());
    let say = cb.get_def(&ns["say"]).await.unwrap();
    assert!(shadow_lang::core::direct_deps(&say).1.contains(&ns["Book"]), "{hash}");
}

#[tokio::test]
async fn changes_that_come_together_again_and_again() {
    let app = |a: i32, b: i32, c: i32| format!("fn f(x: Int): Int {{\n  let a = x + {a};\n  let b = x + {b};\n  let c = x + {c};\n  a * b * c\n}}\n");
    let mut cb = two(&app(0, 0, 0), &app(1, 0, 0), &app(0, 1, 0)).await;
    merged(&mut cb).await;
    // Both have it all, by a change of their own each. Now both go on.
    edit(&mut cb, "feature", &app(2, 1, 0)).await;
    edit(&mut cb, "main", &app(1, 1, 1)).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["f"]);
    assert_eq!(view(&mut cb, "main", "f").await + "\n", app(2, 1, 1));
}

#[tokio::test]
async fn changes_that_were_put_together_twice_are_no_conflict() {
    // Two branches that merged the same two changes, each on its own, and went on from there.
    let app = |a: i32, b: i32, c: i32, d: i32| {
        format!("fn f(x: Int): Int {{\n  let a = x + {a};\n  let b = x + {b};\n  let c = x + {c};\n  let d = x + {d};\n  a * b * c * d\n}}\n")
    };
    let mut cb = two(&app(0, 0, 0, 0), &app(1, 0, 0, 0), &app(0, 1, 0, 0)).await;
    cb.fork("main", "a").await.unwrap();
    cb.fork("feature", "b").await.unwrap();
    cb.merge("feature", "a", "human:morgan").await.unwrap();
    cb.merge("main", "b", "human:morgan").await.unwrap();
    edit(&mut cb, "a", &app(1, 1, 1, 0)).await;
    edit(&mut cb, "b", &app(1, 1, 0, 1)).await;
    let r = cb.merge("b", "a", "human:morgan").await.unwrap();
    assert_eq!(both(&r), ["f"]);
    assert_eq!(view(&mut cb, "a", "f").await + "\n", app(1, 1, 1, 1));
}

#[tokio::test]
async fn a_change_after_a_settled_conflict_goes_on_from_there() {
    let app = |a: i32, b: i32| format!("fn f(x: Int): Int {{\n  let a = x + {a};\n  let b = x + {b};\n  a * b\n}}\n");
    let mut cb = two(&app(0, 0), &app(1, 0), &app(2, 0)).await;
    assert_eq!(both(&cb.merge("feature", "main", "human:morgan").await.unwrap()), [""; 0]);
    assert_eq!(held(&mut cb, "main").await, ["f"]);
    edit(&mut cb, "main", &app(3, 0)).await;
    assert!(held(&mut cb, "main").await.is_empty());
    // The branch it came from has the version of before, and changes another line.
    cb.fork("feature", "same").await.unwrap();
    edit(&mut cb, "feature", &app(1, 5)).await;
    let r = merged(&mut cb).await;
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec!["f"], vec![]));
    assert_eq!(view(&mut cb, "main", "f").await + "\n", app(3, 5));
    // Or the line that was settled, which nobody can say anything about but people.
    edit(&mut cb, "same", &app(4, 0)).await;
    assert_eq!(both(&cb.merge("same", "main", "human:morgan").await.unwrap()), [""; 0]);
    assert_eq!(held(&mut cb, "main").await, ["f"]);
}

#[tokio::test]
async fn a_change_that_is_picked_keeps_what_the_branch_has() {
    let app = |a: i32, b: i32| format!("fn f(x: Int): Int {{\n  let a = x + {a};\n  let b = x + {b};\n  a * b\n}}\n");
    let mut cb = two(&(app(0, 0) + "fn g(): Int { 1 }\n"), &app(1, 0), &app(0, 2)).await;
    let first = cb.changes("feature", 1).await.unwrap().changes.remove(0).id;
    edit(&mut cb, "feature", "fn g(): Int { 2 }").await;
    let r = cb.pick(&first, "main", "human:morgan").await.unwrap();
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec!["f"], vec![]));
    assert_eq!(view(&mut cb, "main", "f").await + "\n", app(1, 2));
    assert_eq!(view(&mut cb, "main", "g").await, "fn g(): Int {\n  1\n}");
    // The rest of the branch comes after it as ever.
    let r = cb.merge("feature", "main", "human:morgan").await.unwrap();
    assert_eq!((both(&r).len(), view(&mut cb, "main", "f").await + "\n"), (0, app(1, 2)));
    assert_eq!(view(&mut cb, "main", "g").await, "fn g(): Int {\n  2\n}");
}

#[tokio::test]
async fn taking_one_side_back_leaves_the_other() {
    let base = "fn f(x: Int): Int {\n  let a = x + 1;\n  let b = x + 2;\n  a * b\n}\nfn g(x: Int): Int {\n  let a = x + 1;\n  let b = x + 2;\n  a - b\n}\n";
    let mut cb = fresh().await;
    edit(&mut cb, "main", base).await;
    cb.fork("main", "feature").await.unwrap();
    edit(&mut cb, "feature", &base.replace("x + 1", "x + 10")).await;
    let (f, g) = base.split_at(base.find("fn g").unwrap());
    let on_f = edit(&mut cb, "main", &f.replace("x + 2", "x + 20")).await;
    edit(&mut cb, "main", &g.replace("x + 2", "x + 20")).await;
    let r = cb.merge("feature", "main", "human:morgan").await.unwrap();
    assert_eq!(both(&r), ["f", "g"]);
    let settled: Vec<String> = cb.changes("main", 2).await.unwrap().changes.into_iter().map(|c| c.intent).collect();
    assert_eq!(settled.iter().filter(|s| s.starts_with("Keep both changes to ")).count(), 2, "{settled:?}");
    // What was put together of `g` has nothing to do with the change to `f`.
    let c = cb.change_id(on_f.patch.as_deref().unwrap()).await.unwrap();
    let r = cb.back_out(&c, "main", true, "human:morgan").await.unwrap();
    assert!(r.todos.is_empty());
    let (f, g) = (view(&mut cb, "main", "f").await, view(&mut cb, "main", "g").await);
    assert!(f.contains("x + 10") && f.contains("x + 2;"), "{f}");
    assert!(g.contains("x + 10") && g.contains("x + 20"), "{g}");
}

#[tokio::test]
async fn code_that_calls_each_other_is_put_together_at_once() {
    let base = "fn even(n: Int): Bool {\n  let a = 1;\n  let b = 0;\n  if n == b { true } else { odd(n - a) }\n}\nfn odd(n: Int): Bool {\n  if n == 0 { false } else { even(n - 1) }\n}\nfn half(n: Int): Int {\n  let two = 2;\n  let add = 0;\n  if even(n) { n / two + add } else { 0 }\n}\n";
    let one = base.replace("let a = 1", "let a = 1 + 0").replace("let two = 2", "let two = 1 + 1");
    let other = base.replace("let b = 0", "let b = 0 * 1").replace("let add = 0", "let add = 0 * 2");
    let mut cb = two(base, &one, &other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["even", "half"]);
    assert!(held(&mut cb, "main").await.is_empty());
    let even = view(&mut cb, "main", "even").await;
    assert!(even.contains("1 + 0") && even.contains("0 * 1"), "{even}");
    let ns = names(&mut cb, "main").await;
    let key = |n: &str| ns[n].split('.').next().unwrap().to_string();
    assert_eq!(key("even"), key("odd"));
}

#[tokio::test]
async fn a_conflict_stays_when_what_it_calls_is_put_together() {
    // Both change `even` in one spot, and `step`, which it calls, in two. `odd` only comes along.
    let app = |a: i32, b: i32, end: i32| {
        let step = format!("fn step(n: Int): Int {{\n  let a = n - {a};\n  let b = {b};\n  a - b\n}}\n");
        let even = format!("fn even(n: Int): Bool {{\n  if n <= {end} {{ true }} else {{ odd(step(n)) }}\n}}\n");
        step + &even + "fn odd(n: Int): Bool {\n  if n <= 0 { false } else { even(step(n)) }\n}\n"
    };
    let mut cb = two(&app(1, 0, 0), &app(2, 0, 5), &app(1, 3, 7)).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["step"]);
    for branch in ["main", "feature"] {
        let left = cb.held(branch).await.unwrap();
        assert_eq!(left.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["even"], "on {branch}");
        assert_eq!(left[0].candidates.len(), 2);
    }
    // Neither does it go away when somebody changes the other one, only when they say what it is.
    let odd = "fn odd(n: Int): Bool {\n  if n <= 1 { false } else { even(step(n)) }\n}";
    let r = edit(&mut cb, "main", odd).await;
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Propagate { name, .. } if name == "even")), "{:?}", r.ops);
    assert_eq!(held(&mut cb, "main").await, ["even"]);
    edit(&mut cb, "main", "fn even(n: Int): Bool {\n  if n <= 57 { true } else { odd(step(n)) }\n}").await;
    assert!(held(&mut cb, "main").await.is_empty());
    merged(&mut cb).await;
    assert_eq!((view(&mut cb, "feature", "odd").await, held(&mut cb, "feature").await), (odd.to_string(), vec![]));
    assert!(view(&mut cb, "feature", "even").await.contains("57"));
}

#[tokio::test]
async fn a_type_its_attributes_and_its_table() {
    let base = r#"type form.Label = { text: Text }
impl FieldAttribute<form.Label> {}
fn form.label(text: Text): form.Label { form.Label { text: text } }
fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }
type Book = { #[form.label("Title")] title: Text, isbn: Text }
#[unique(.isbn)]
table books: Table<Int, Book>
"#;
    let one = base
        .replace("isbn: Text }", "isbn: Text, #[default(0), form.label(\"Year\")] year: Int }")
        .replace("#[unique(.isbn)]", "#[unique(.isbn)]\n#[unique(.year)]");
    let other = base
        .replace("isbn: Text }", "isbn: Text, #[default(\"\"), form.label(\"Author\")] author: Text }")
        .replace("#[unique(.isbn)]", "#[unique(.author)]\n#[unique(.isbn)]");
    let mut cb = two(base, &one, &other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Attributes.Book", "Book", "books"]);
    assert!(held(&mut cb, "main").await.is_empty() && r.todos.is_empty());
    let ns = names(&mut cb, "main").await;
    let docs = cb.doc_map("main").await.unwrap();
    let book = cb.view_with_docs(&ns, &docs, "Book").await.unwrap();
    for part in ["#[default(\"\"), form.label(\"Author\")] author", "#[default(0), form.label(\"Year\")] year", "#[form.label(\"Title\")] title"] {
        assert!(book.contains(part), "{part}: {book}");
    }
    assert_eq!(cb.view(&ns, "books").await.unwrap(), "#[unique(.author)]\n#[unique(.isbn)]\n#[unique(.year)]\ntable books: Table<Int, Book>");
}

#[tokio::test]
async fn a_type_keeps_what_only_one_side_says_of_its_fields() {
    let base = r#"type form.Label = { text: Text }
impl FieldAttribute<form.Label> {}
fn form.label(text: Text): form.Label { form.Label { text: text } }
type Book = { #[form.label("Title")] title: Text, isbn: Text }
"#;
    let one = base.replace("isbn: Text }", "isbn: Text, year: Int }");
    let other = base.replace("isbn: Text }", "isbn: Text, author: Text }").replace("\"Title\"", "\"Name\"");
    let mut cb = two(base, &one, &other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Book"]);
    let ns = names(&mut cb, "main").await;
    let docs = cb.doc_map("main").await.unwrap();
    let book = cb.view_with_docs(&ns, &docs, "Book").await.unwrap();
    assert!(["author: Text", "isbn: Text", "year: Int", "#[form.label(\"Name\")] title"].iter().all(|part| book.contains(part)), "{book}");
}

#[tokio::test]
async fn an_impl_and_who_may_look_inside() {
    let base = "trait Say<a> {\n  fn short(x: a): Text\n  fn long(x: a): Text\n}\nopaque type Id = { raw: Int } for id.of, id.raw\nfn id.of(n: Int): Id { Id { raw: n } }\nfn id.raw(x: Id): Int { x.raw }\nimpl Say<Id> {\n  fn short(x: Id): Text { \"id\" }\n  fn long(x: Id): Text { \"an id\" }\n}\n";
    let one = base.replace("\"id\"", "Int.toText(id.raw(x))").replace("for id.of, id.raw", "for id.of, id.raw, id.next")
        + "fn id.next(x: Id): Id { Id { raw: x.raw + 1 } }\n";
    let other =
        base.replace("\"an id\"", "\"id \" ++ Int.toText(id.raw(x))").replace("raw: Int }", "raw: Int, by: Text }").replace("raw: n }", "raw: n, by: \"\" }");
    let mut cb = two(base, &one, &other).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Say.Id"]);
    // The new code of one side doesn't know the field that the other added.
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["id.next"]);
    let text = view(&mut cb, "main", "Say.Id").await;
    assert!(text.contains("\"id \" ++") && text.contains("{\n    Int.toText(id.raw(x))"), "{text}");
    assert_eq!(view(&mut cb, "main", "Id").await, "opaque type Id = {\n  by: Text,\n  raw: Int\n} for id.next, id.of, id.raw");
}

pub async fn rename(cb: &mut Codebase, branch: &str, from: &str, to: &str) {
    let renames = vec![(from.to_string(), to.to_string())];
    cb.edit(branch, &EditRequest { renames, author: format!("human:{branch}"), intent: format!("{to}, not {from}"), ..Default::default() }).await.unwrap();
}

/// What the tests of new names begin with.
pub const SHOP: &str = "fn price(n: Int): Int {\n  let each = 5;\n  let shipping = 3;\n  n * each + shipping\n}\nfn total(n: Int): Int { price(n) + 1 }\n";

/// `price` of `SHOP` with other numbers, by a name.
pub fn price(name: &str, each: i32, shipping: i32) -> String {
    format!("fn {name}(n: Int): Int {{\n  let each = {each};\n  let shipping = {shipping};\n  n * each + shipping\n}}")
}

/// No conflict, no to-do, and `names` is all there is.
async fn is_whole(cb: &mut Codebase, r: &EditResult, all: &[&str]) {
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    assert_eq!(held(cb, "main").await, [""; 0]);
    let ns = names(cb, "main").await;
    let mut there: Vec<&String> = ns.keys().collect();
    there.sort();
    assert_eq!(there, all);
}

#[tokio::test]
async fn a_new_name_goes_with_what_the_other_side_changed() {
    // Whoever did it first, and whoever merges it.
    for first in ["main", "feature"] {
        for renames in ["main", "feature"] {
            let mut cb = two(SHOP, "fn a(): Int { 1 }", "fn b(): Int { price(2) }").await;
            for who in [first, if first == "main" { "feature" } else { "main" }] {
                if who == renames {
                    rename(&mut cb, who, "price", "cost").await;
                } else {
                    edit(&mut cb, who, &(price("price", 7, 3) + "\nfn twice(n: Int): Int { price(n) * 2 }")).await;
                }
            }
            let r = merged(&mut cb).await;
            assert_eq!(both(&r), ["cost"], "{first} {renames}");
            // It is told as what the merge did, and not as code that only followed.
            assert!(!r.ops.iter().any(|op| matches!(op, PatchOp::Propagate { name, .. } if name == "cost")), "{:?}", r.ops);
            is_whole(&mut cb, &r, &["a", "b", "cost", "total", "twice"]).await;
            assert_eq!(view(&mut cb, "main", "cost").await, price("cost", 7, 3));
            for (name, code) in [("total", "cost(n) + 1"), ("twice", "cost(n) * 2"), ("b", "cost(2)")] {
                let text = view(&mut cb, "main", name).await;
                assert!(text.contains(code), "{text}");
            }
            let ns = names(&mut cb, "main").await;
            assert!(shadow_lang::core::direct_deps(&cb.get_def(&ns["total"]).await.unwrap()).0.contains(&ns["cost"]));
        }
    }
}

#[tokio::test]
async fn both_sides_change_what_one_of_them_renamed() {
    let mut cb = two(SHOP, &price("price", 7, 3), "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "price", "cost").await;
    edit(&mut cb, "main", &price("cost", 5, 4)).await;
    rename(&mut cb, "main", "cost", "fee").await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["fee"]);
    is_whole(&mut cb, &r, &["b", "fee", "total"]).await;
    assert_eq!(view(&mut cb, "main", "fee").await, price("fee", 7, 4));
    let c = cb.changes("main", 1).await.unwrap().changes.remove(0);
    assert_eq!(c.intent, "Keep both changes to fee");
    // Both go on from there, one of them by yet another name.
    edit(&mut cb, "feature", &price("fee", 8, 4)).await;
    rename(&mut cb, "main", "fee", "rate").await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["rate"]);
    assert_eq!(view(&mut cb, "main", "rate").await, price("rate", 8, 4));
    is_whole(&mut cb, &r, &["b", "rate", "total"]).await;
}

#[tokio::test]
async fn whoever_still_uses_the_old_name_goes_on_changing_it() {
    // main merges, and the branch goes on with the old name without having that.
    let mut cb = two(SHOP, &price("price", 7, 3), "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "price", "cost").await;
    assert_eq!(both(&cb.merge("feature", "main", "human:morgan").await.unwrap()), ["cost"]);
    edit(&mut cb, "feature", &(price("price", 9, 3) + "\nfn more(n: Int): Int { price(n) + 2 }")).await;
    edit(&mut cb, "main", &price("cost", 7, 6)).await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["cost"]);
    is_whole(&mut cb, &r, &["b", "cost", "more", "total"]).await;
    assert_eq!(view(&mut cb, "main", "cost").await, price("cost", 9, 6));
}

#[tokio::test]
async fn the_old_name_may_be_something_else_by_now() {
    let mut cb = two(SHOP, &(price("price", 7, 3) + "\nfn twice(n: Int): Int { price(n) * 2 }"), "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "price", "cost").await;
    edit(&mut cb, "main", "fn price(n: Int): Int {\n  let each = 5;\n  let shipping = 3;\n  cost(n) - each - shipping\n}").await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["cost"]);
    is_whole(&mut cb, &r, &["b", "cost", "price", "total", "twice"]).await;
    assert_eq!(view(&mut cb, "main", "cost").await, price("cost", 7, 3));
    let text = view(&mut cb, "main", "price").await;
    assert!(text.contains("let each = 5;") && text.contains("cost(n) - each"), "{text}");
    // What the branch calls `price` is the one that it knew.
    assert!(view(&mut cb, "main", "twice").await.contains("cost(n) * 2"));
}

#[tokio::test]
async fn two_that_trade_their_names_keep_what_the_other_side_changed() {
    let base = price("low", 1, 1) + "\n" + &price("high", 9, 9) + "\nfn of(n: Int): Int { low(n) - high(n) }";
    let mut cb = two(&base, &(price("low", 2, 1) + "\n" + &price("high", 8, 9)), "fn b(): Int { 1 }").await;
    for (from, to) in [("low", "other"), ("high", "low"), ("other", "high")] {
        rename(&mut cb, "main", from, to).await;
    }
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["high", "low"]);
    is_whole(&mut cb, &r, &["b", "high", "low", "of"]).await;
    assert_eq!(view(&mut cb, "main", "high").await, price("high", 2, 1));
    assert_eq!(view(&mut cb, "main", "low").await, price("low", 8, 9));
    assert!(view(&mut cb, "main", "of").await.contains("high(n) - low(n)"));
}

#[tokio::test]
async fn a_new_name_stays_a_conflict_where_people_have_to_say() {
    // One spot changed two ways, by two names.
    let mut cb = two(SHOP, &price("price", 7, 3), "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "price", "cost").await;
    edit(&mut cb, "main", &price("cost", 6, 3)).await;
    let r = merged(&mut cb).await;
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec![], vec!["price".to_string()]));

    // Two names, and a change besides.
    let mut cb = two(SHOP, &price("price", 7, 3), "fn b(): Int { 1 }").await;
    cb.fork("main", "third").await.unwrap();
    rename(&mut cb, "main", "price", "cost").await;
    rename(&mut cb, "third", "price", "fee").await;
    cb.merge("third", "main", "human:morgan").await.unwrap();
    let r = merged(&mut cb).await;
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec![], vec!["price".to_string()]));

    // Renamed and then deleted, while somebody changes it.
    let mut cb = two(SHOP, &price("price", 7, 3), "fn total(n: Int): Int { n }").await;
    rename(&mut cb, "main", "price", "cost").await;
    cb.edit("main", &EditRequest { deletes: vec!["cost".into()], author: "human:main".into(), intent: "gone".into(), ..Default::default() }).await.unwrap();
    let r = merged(&mut cb).await;
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec![], vec!["price".to_string()]));

    // The change doesn't fit what the other side did besides the new name.
    let base = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2\n}\nfn g(a: Int): Int {\n  let x = 1;\n  let y = 1;\n  x + a + y\n}\n";
    let other = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2 + y\n}\nfn g(a: Int): Int {\n  let x = 7;\n  let y = 1;\n  x + a + y\n}\n";
    let mut cb = two(base, other, "fn b(): Int { 1 }").await;
    for (from, to) in [("f", "ff"), ("g", "gg")] {
        rename(&mut cb, "main", from, to).await;
    }
    edit(&mut cb, "main", "fn ff(a: Int): Int {\n  let x = a + 1;\n  x * 2\n}").await;
    let r = merged(&mut cb).await;
    assert_eq!((both(&r), held(&mut cb, "main").await), (vec!["gg"], vec!["f".to_string()]));
}

#[tokio::test]
async fn a_name_that_was_free_again_is_no_conflict_later() {
    // main put a change and a new name together. A branch that only knew of the new name uses the old
    // one for something else.
    let mut cb = two(SHOP, &price("price", 7, 3), "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "price", "cost").await;
    cb.fork("main", "third").await.unwrap();
    cb.merge("feature", "main", "human:morgan").await.unwrap();
    edit(&mut cb, "third", "fn price(): Text { \"free\" }").await;
    let r = cb.merge("third", "main", "human:morgan").await.unwrap();
    is_whole(&mut cb, &r, &["b", "cost", "price", "total"]).await;
    assert_eq!(view(&mut cb, "main", "cost").await, price("cost", 7, 3));
    assert!(view(&mut cb, "main", "price").await.contains("free"));
}

#[tokio::test]
async fn a_type_with_a_new_name_gets_the_field_that_the_other_side_adds() {
    let base = "type Book = { title: Text }\nfn book(t: Text): Book {\n  Book { title: t }\n}\nfn say(b: Book): Text {\n  b.title\n}\n";
    let more = "type Book = { title: Text, year: Int }\nfn book(t: Text): Book {\n  Book { title: t, year: 1965 }\n}\n";
    let mut cb = two(base, more, "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "Book", "Novel").await;
    rename(&mut cb, "main", "book", "novel").await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Novel", "novel"]);
    is_whole(&mut cb, &r, &["Novel", "b", "novel", "say"]).await;
    assert_eq!(view(&mut cb, "main", "novel").await, "fn novel(t: Text): Novel {\n  Novel { title: t, year: 1965 }\n}");
}

#[tokio::test]
async fn an_impl_and_attributes_go_along_with_the_new_name_of_their_type() {
    let base = r#"type form.Label = { text: Text }
impl FieldAttribute<form.Label> {}
fn form.label(text: Text): form.Label { form.Label { text: text } }
type Book = { #[form.label("Title")] title: Text }
trait Say<a> { fn say(x: a): Text }
impl Say<Book> { fn say(x: Book): Text { x.title } }
table books: Table<Int, Book>
"#;
    let other =
        base.replace("title: Text }", "title: Text, #[default(0), form.label(\"Year\")] year: Int }").replace("{ x.title }", "{ \"“\" ++ x.title ++ \"”\" }");
    let mut cb = two(base, &other, "fn b(): Int { 1 }").await;
    rename(&mut cb, "main", "Book", "Novel").await;
    rename(&mut cb, "main", "books", "novels").await;
    let r = merged(&mut cb).await;
    assert_eq!(both(&r), ["Attributes.Novel", "Novel", "Say.Novel"]);
    is_whole(&mut cb, &r, &["Attributes.Novel", "FieldAttribute.form.Label", "Novel", "Say", "Say.Novel", "b", "form.Label", "form.label", "novels"]).await;
    let ns = names(&mut cb, "main").await;
    let docs = cb.doc_map("main").await.unwrap();
    let novel = cb.view_with_docs(&ns, &docs, "Novel").await.unwrap();
    assert!(novel.contains("#[default(0), form.label(\"Year\")] year: Int") && novel.contains("#[form.label(\"Title\")] title"), "{novel}");
    assert!(view(&mut cb, "main", "Say.Novel").await.contains("\"“\" ++ x.title"));
}

#[tokio::test]
async fn taking_back_what_was_put_together_with_a_new_name() {
    for out in ["the new name", "the change"] {
        let mut cb = two(SHOP, "fn a(): Int { 1 }", "fn b(): Int { 1 }").await;
        let on = edit(&mut cb, "feature", &price("price", 7, 3)).await;
        rename(&mut cb, "main", "price", "cost").await;
        let renamed = cb.changes("main", 1).await.unwrap().changes.remove(0).id;
        cb.merge("feature", "main", "human:morgan").await.unwrap();
        let c = if out == "the new name" { renamed } else { cb.change_id(on.patch.as_deref().unwrap()).await.unwrap() };
        let r = cb.back_out(&c, "main", true, "human:morgan").await.unwrap();
        let (name, each) = if out == "the new name" { ("price", 7) } else { ("cost", 5) };
        is_whole(&mut cb, &r, &if name == "price" { ["a", "b", "price", "total"] } else { ["a", "b", "cost", "total"] }).await;
        assert_eq!(view(&mut cb, "main", name).await, price(name, each, 3), "{out}");
        assert!(view(&mut cb, "main", "total").await.contains(&format!("{name}(n) + 1")));
    }
}

/// What a branch of the random test has of what somebody wrote last: when that was, and what.
type Has = BTreeMap<(usize, &'static str), (usize, String)>;

/// Three people who each keep to lines of their own: whatever they merge in whatever order, nobody
/// is ever asked, and every branch has the newest of what it was brought.
#[tokio::test]
async fn people_who_keep_to_their_own_lines_are_never_asked() {
    const WHO: [&str; 3] = ["main", "one", "two"];
    let mut merges = 0;
    for seed in 1..=12 {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed * 7919));
        let mut cb = fresh().await;
        let f = |i: usize| format!("fn f{i}(x: Int): Int {{\n  let main = x;\n  let one = x;\n  let two = x;\n  List.sum([main, one, two])\n}}\n");
        edit(&mut cb, "main", &(0..4).map(f).collect::<String>()).await;
        let mut has: Has = BTreeMap::new();
        for i in 0..4 {
            has.insert((i, "name"), (0, format!("f{i}")));
            WHO.iter().for_each(|w| drop(has.insert((i, w), (0, "x".into()))));
        }
        let mut of: BTreeMap<&str, Has> = WHO.iter().map(|w| (*w, has.clone())).collect();
        for b in &WHO[1..] {
            cb.fork("main", b).await.unwrap();
        }
        let mut did = vec![];
        for step in 1..=24 {
            let who = WHO[rng.below(3)];
            let i = rng.below(4);
            let has = of.get_mut(who).unwrap();
            let name = has[&(i, "name")].1.clone();
            match rng.below(8) {
                0..=2 => {
                    let from = WHO[rng.below(3)];
                    did.push(format!("{who} merges {from}"));
                    if from == who {
                        continue;
                    }
                    let theirs = of[from].clone();
                    let has = of.get_mut(who).unwrap();
                    for (k, v) in theirs {
                        if has[&k].0 < v.0 {
                            has.insert(k, v);
                        }
                    }
                    let r = cb.merge(from, who, "human:morgan").await.unwrap_or_else(|e| panic!("{did:#?}\n{e}"));
                    assert!(r.todos.is_empty(), "{did:#?}\n{:?}", r.todos);
                    merges += usize::from(!r.both.is_empty());
                }
                // The others change it at the same time, and may not know of the name yet.
                3 if who == "main" => {
                    let to = format!("f{i}v{step}");
                    did.push(format!("{who}: {name} is {to}"));
                    cb.edit(who, &EditRequest { renames: vec![(name, to.clone())], author: "human:main".into(), intent: to.clone(), ..Default::default() })
                        .await
                        .unwrap();
                    has.insert((i, "name"), (step, to));
                }
                // One more of the numbers at the end, which only one of them adds to. Where two did, people
                // say which comes first.
                4 if who == "one" => {
                    did.push(format!("{who}: {name} adds {step}"));
                    let code = view(&mut cb, who, &name).await;
                    let at = code.rfind(']').unwrap();
                    edit(&mut cb, who, &format!("{}, {step}{}", &code[..at], &code[at..])).await;
                    // Every number is one more thing to have.
                    let more: &'static str = Box::leak(format!("+{step}").into_boxed_str());
                    for has in of.values_mut() {
                        has.insert((i, more), (0, String::new()));
                    }
                    of.get_mut(who).unwrap().insert((i, more), (step, step.to_string()));
                }
                _ => {
                    // Code only calls code of a lower number.
                    let call = (i > 0).then(|| rng.below(i)).map(|j| format!(" + {{{j}}}(x)")).unwrap_or_default();
                    let line = format!("x + {step}{call}");
                    did.push(format!("{who}: {name} says {line}"));
                    has.insert((i, who), (step, line.clone()));
                    let said = with_names(has, &line);
                    let code = view(&mut cb, who, &name).await;
                    let lines: Vec<String> = code
                        .lines()
                        .map(|l| if l.starts_with(&format!("  let {who} = ")) { format!("  let {who} = {said};") } else { l.to_string() })
                        .collect();
                    edit(&mut cb, who, &lines.join("\n")).await;
                }
            }
            let has = &of[who];
            assert_eq!(held(&mut cb, who).await, Vec::<String>::new(), "{did:#?}");
            for i in 0..4 {
                let code = view(&mut cb, who, &has[&(i, "name")].1).await;
                for w in WHO {
                    let line = format!("  let {w} = {};", with_names(has, &has[&(i, w)].1));
                    assert!(code.contains(&line), "{did:#?}\n{line} is not in\n{code}");
                }
                let mut numbers: Vec<&str> =
                    has.iter().filter(|((f, k), (_, n))| *f == i && k.starts_with('+') && !n.is_empty()).map(|(_, (_, n))| n.as_str()).collect();
                let list = &code[code.rfind('[').unwrap() + 1..code.rfind(']').unwrap()];
                let mut there: Vec<&str> = list.split(',').map(str::trim).filter(|n| !WHO.contains(n)).collect();
                numbers.sort();
                there.sort();
                assert_eq!(there, numbers, "{did:#?}\n{code}");
            }
            let (ptr, _) = cb.get_branch(who).await.unwrap().unwrap();
            let heads = cb.branch_heads(&ptr).await.unwrap();
            assert_eq!(cb.materialize(&heads).await.unwrap(), names(&mut cb, who).await, "{did:#?}");
        }
    }
    assert!(merges > 20, "{merges}");
}

/// A line of the random test, which calls code by its number, with the names it has here.
fn with_names(has: &Has, line: &str) -> String {
    (0..4).fold(line.to_string(), |line, i| line.replace(&format!("{{{i}}}"), &has[&(i, "name")].1))
}

/// What a branch of the random test has of one line: each time that somebody wrote it, with what
/// that says, and the times before that they knew of.
type Line = BTreeMap<usize, (String, BTreeSet<usize>)>;

/// Who wrote it last, each without knowing of the others.
fn last(line: &Line) -> Vec<&usize> {
    line.keys().filter(|w| !line.values().any(|(_, knew)| knew.contains(w))).collect()
}

/// Three people who write whatever they like in code that calls each other in circles. What
/// somebody wrote is there after every merge, or it is a conflict until somebody says what it is.
#[tokio::test]
async fn whatever_somebody_wrote_is_there_or_a_conflict() {
    const WHO: [&str; 3] = ["main", "one", "two"];
    const LINES: [&str; 3] = ["a", "b", "c"];
    let app = |i: usize, lines: &[String]| {
        let lets: String = LINES.iter().zip(lines).map(|(l, says)| format!("  let {l} = {says};\n")).collect();
        format!("fn f{i}(x: Int): Int {{\n{lets}  List.sum([a, b, c])\n}}")
    };
    let (mut conflicts, mut settled) = (0, 0);
    for seed in 1..=12 {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed * 104_729));
        let mut cb = fresh().await;
        let start = vec!["x".to_string(); 3];
        edit(&mut cb, "main", &(0..4).map(|i| app(i, &start) + "\n").collect::<String>()).await;
        let line: Line = BTreeMap::from([(0, ("x".to_string(), BTreeSet::new()))]);
        let mut of: BTreeMap<&str, Vec<[Line; 3]>> = WHO.iter().map(|w| (*w, vec![[line.clone(), line.clone(), line.clone()]; 4])).collect();
        for b in &WHO[1..] {
            cb.fork("main", b).await.unwrap();
        }
        let mut did = vec![];
        for step in 1..=30 {
            let who = WHO[rng.below(3)];
            if rng.below(3) == 0 {
                let from = WHO[rng.below(3)];
                if from == who {
                    continue;
                }
                did.push(format!("{who} merges {from}"));
                let theirs = of[from].clone();
                for (mine, theirs) in of.get_mut(who).unwrap().iter_mut().flatten().zip(theirs.into_iter().flatten()) {
                    mine.extend(theirs);
                }
                let r = cb.merge(from, who, "human:morgan").await.unwrap_or_else(|e| panic!("{did:#?}\n{e}"));
                assert!(r.todos.is_empty(), "{did:#?}\n{:?}", r.todos);
            } else {
                // One line, and whichever others of that code there are two versions of.
                let (i, l) = (rng.below(4), rng.below(3));
                let f = &mut of.get_mut(who).unwrap()[i];
                let mut code = vec![];
                for (at, line) in f.iter_mut().enumerate() {
                    if at == l || last(line).len() > 1 {
                        let call = if rng.below(2) == 0 { format!(" + f{}(x - 1)", rng.below(4)) } else { String::new() };
                        let knew = line.keys().copied().collect();
                        line.insert(3 * step + at, (format!("x + {}{call}", 3 * step + at), knew));
                    }
                    code.push(line[last(line)[0]].0.clone());
                }
                did.push(format!("{who}: f{i} is {code:?}"));
                settled += usize::from(held(&mut cb, who).await.contains(&format!("f{i}")));
                edit(&mut cb, who, &app(i, &code)).await;
            }
            let open = held(&mut cb, who).await;
            for (i, f) in of[who].iter().enumerate() {
                let two = f.iter().any(|line| last(line).len() > 1);
                assert_eq!(open.contains(&format!("f{i}")), two, "{did:#?}\nf{i} on {who}: {f:#?}");
                conflicts += usize::from(two);
                if !two {
                    let code: Vec<String> = f.iter().map(|line| line[last(line)[0]].0.clone()).collect();
                    assert_eq!(view(&mut cb, who, &format!("f{i}")).await, app(i, &code), "{did:#?}\non {who}");
                }
            }
            let (ptr, _) = cb.get_branch(who).await.unwrap().unwrap();
            let heads = cb.branch_heads(&ptr).await.unwrap();
            assert_eq!(cb.materialize(&heads).await.unwrap(), names(&mut cb, who).await, "{did:#?}");
        }
    }
    assert!(conflicts > 20 && settled > 5, "{conflicts} {settled}");
}

#[tokio::test]
async fn a_look_at_a_merge_writes_nothing() {
    let mut cb = two(APP, &ago("min", "yesterday"), &ago("minutes", "a day ago")).await;
    let before = cb.store.list("").await.unwrap();
    let (ptr, _) = cb.get_branch("feature").await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    let p = cb.preview("main", &heads).await.unwrap();
    assert_eq!(p.both.len(), 1);
    // It brings what the branch has. That somebody puts it together is no change of the branch's.
    assert_eq!(p.changes.iter().map(|c| c.intent.as_str()).collect::<Vec<_>>(), ["by feature"]);
    assert_eq!(cb.incoming("main", &heads).await.unwrap(), p.changes);
    assert_eq!(cb.store.list("").await.unwrap(), before);
}
