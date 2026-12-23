//! `#[was("sku")] code: Text`: what a field says about itself is kept with its type, prints back
//! as it was written, and is refused where it would do nothing. So is what a constructor says.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

fn request(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

/// Why `src` can't be saved: the code of the first error, and all that is said.
async fn refused(cb: &mut Codebase, src: &str) -> (String, String) {
    let e = cb.edit("main", &request(src)).await.err().unwrap_or_else(|| panic!("{src}: was accepted")).to_json();
    let id = e.pointer("/errors/0/id").or(e.get("id")).and_then(|i| i.as_str()).unwrap_or_default().to_string();
    (id, e.to_string().replace("\\\"", "\""))
}

/// The hash of `name` after saving `src`, and how it prints with its docs.
async fn saved(cb: &mut Codebase, src: &str, name: &str) -> (String, String) {
    cb.edit("main", &request(src)).await.unwrap_or_else(|e| panic!("{src}: {}", e.to_json()));
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    let docs = cb.doc_map("main").await.unwrap();
    (ns[name].clone(), cb.view_with_docs(&ns, &docs, name).await.unwrap())
}

#[tokio::test]
async fn attributes_print_back_as_they_were_written() {
    let mut cb = fresh().await;
    let src = r#"type Product = {
  /// What the shop calls it.
  #[was("ref"), was("sku")] code: Text,
  name: Text
}"#;
    let (hash, text) = saved(&mut cb, src, "Product").await;
    assert_eq!(text, src);
    assert_eq!(saved(&mut cb, &text, "Product").await.0, hash, "what is printed is the same type");

    // Too long for one line, they stand above their field, and its doc above them.
    let long = "a".repeat(90);
    let src = format!("type Wide = {{\n  /// Long.\n  #[was(\"{long}\")]\n  code: Text\n}}");
    assert_eq!(saved(&mut cb, &src, "Wide").await.1, src);

    // One bracket for each, or a doc below them, means the same.
    let src = "type Product = { #[was(\"ref\")] #[was(\"sku\"),]\n/// What the shop calls it.\ncode: Text, name: Text }";
    assert_eq!(saved(&mut cb, src, "Product").await.0, hash);

    // Without attributes a type is what it always was.
    let (plain, text) = saved(&mut cb, "type Product = { code: Text, name: Text }", "Product").await;
    assert_ne!(plain, hash);
    assert!(!text.contains("#["), "{text}");
}

#[tokio::test]
async fn an_attribute_that_would_do_nothing_is_refused() {
    let mut cb = fresh().await;
    for (src, want) in [
        (r#"type P = { #[was("sku")] code: Text, sku: Text }"#, "the type has a field `sku`"),
        (r#"type P = { #[was("code")] code: Text }"#, "`code` is what the field is called now"),
        (r#"type P = { #[was("sku")] code: Text, #[was("sku")] ref: Text }"#, "`sku` is already an old name of `code`"),
        (r#"type P = { #[was(1)] code: Text }"#, "as a text"),
        (r#"type P = { #[was] code: Text }"#, "as a text"),
        (r#"type P = { #["sku"] code: Text }"#, "`Text` is not an attribute of a field"),
        ("type P = { #[TableRule { plan: Json.from(1), tables: [] }] code: Text }", "write it above the table"),
        (r#"opaque type P = { #[was("sku")] code: Text } for p.make"#, "rows of an opaque type"),
        (r#"type P = { #[was("sku")] code: Text, parts: List<P> }"#, "rows of a type that contains itself"),
        (r#"type P = { #[Personal] email: Text }"#, "write it after the type: `email: .. @Personal`"),
        (r#"type P = { @Personal email: Text }"#, "a label stands after the type"),
        (r#"type P = { @was("sku") code: Text }"#, "an attribute such as"),
        (r#"type P = { code: Text @was("sku") }"#, "an attribute stands before the field"),
        (r#"#[was("Q")] type P = { code: Text }"#, "stands before a field or a constructor of a type"),
    ] {
        let (id, said) = refused(&mut cb, src).await;
        assert!(id == "S0328" && said.contains(want), "{src}: {said}");
    }
}

/// Types to have defaults of.
const VALUES: &str = r#"type shop.Money = { cents: Int, currency: Text }
type Level = Low | High(Int, Text)
type Page<a> = { items: List<a>, #[default(None)] next: Unit }
opaque type Email = { raw: Text } for email
type Tree = Leaf | Node(List<Tree>)
"#;

#[tokio::test]
async fn defaults_print_back_as_they_were_written() {
    let mut cb = fresh().await;
    cb.edit("main", &request(&VALUES.replace("#[default(None)] ", ""))).await.unwrap();
    let src = r#"type Task = {
  #[default([])] also: List<shop.Money>,
  #[was("ready"), default(true)] done: Bool,
  #[default(High(-9223372036854775808, "a \"b\"\n\${"))] level: Level,
  #[default([Some(Low), None])] levels: List<Option<Level>>,
  /// Nothing yet.
  #[default(())] nothing: Unit,
  #[default(Page { items: [Node([Leaf, Node([])])], next: () })] page: Page<Tree>,
  #[default(shop.Money { cents: 0, currency: "EUR" })] price: shop.Money,
  #[default(0)] priority: Int,
  #[default(Ok(1))] result: Result<Int, Text>,
  title: Text
}"#;
    let (hash, text) = saved(&mut cb, src, "Task").await;
    assert_eq!(text, src);
    assert_eq!(saved(&mut cb, &text, "Task").await.0, hash, "what is printed is the same type");

    // A default is part of what the type is.
    let other = src.replace("#[default(0)] priority", "#[default(1)] priority");
    let (changed, text) = saved(&mut cb, &other, "Task").await;
    assert_ne!(changed, hash);
    assert_eq!(text, other);
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    assert!(cb.misread(&ns).await.unwrap().is_none());
}

#[tokio::test]
async fn a_default_is_plain_data_of_its_fields_type() {
    let mut cb = fresh().await;
    cb.edit("main", &request(&(VALUES.replace("#[default(None)] ", "") + "fn zero(): Int { 0 }\nfn email(raw: Text): Email { Email { raw: raw } }")))
        .await
        .unwrap();
    for (field, want) in [
        ("#[default(\"a\")] a: Int", "expected `Int`, found `Text`"),
        ("#[default(1)] a: Text", "expected `Text`, found `Int`"),
        ("#[default([1, true])] a: List<Int>", "expected `Int`, found `Bool`"),
        ("#[default(None)] a: Level", "expected `Level`, found `Option`"),
        ("#[default(Low)] a: Tree", "expected `Tree`, found `Level`"),
        ("#[default(High(1))] a: Level", "`High` takes 2 values, found 1"),
        ("#[default(High)] a: Level", "`High` takes 2 values, found 0"),
        ("#[default(shop.Money { cents: 0 })] a: shop.Money", "the field `currency` is missing"),
        ("#[default(shop.Money { cents: 0, currency: 1 })] a: shop.Money", "expected `Text`, found `Int`"),
        ("#[default(shop.Money { cents: 0, currency: \"EUR\", at: 1 })] a: shop.Money", "`shop.Money` has no field `at`"),
        ("#[default(zero())] a: Int", "this is code"),
        ("#[default(zero)] a: Int", "this is code"),
        ("#[default(1 + 1)] a: Int", "this is code"),
        ("#[default([zero()])] a: List<Int>", "this is code"),
        ("#[default(\"a${1}\")] a: Text", "this is code"),
        ("#[default(fn() => 1)] a: fn() -> Int", "this is code"),
        ("#[default(email(\"a\"))] a: Email", "this is code"),
        ("#[default(\"a\")] a: Email", "only the code of `Email` makes one"),
        ("#[default(1)] a: Json", "no `Json` is plain data"),
        ("#[default(\"\")] a: Bytes", "no `Bytes` is plain data"),
        ("#[default(0)] a: fn() -> Int", "`a` can't have a default"),
        ("#[default(None)] a: Option<Int>", "`a` is `None` anyway"),
        ("#[default] a: Int", "`default` takes one value"),
        ("#[default(1, 2)] a: Int", "`default` takes one value"),
        ("#[default(1), default(1)] a: Int", "`a` has a default already"),
        ("#[default([])] a: List<P>", "rows of a type that contains itself"),
    ] {
        let (id, said) = refused(&mut cb, &format!("type P = {{ {field} }}")).await;
        assert!(id == "S0328" && said.contains(want), "{field}: {said}");
    }
    for (src, id, want) in [
        ("type P<a> = { #[default(1)] x: a }", "S0328", "no `a` is plain data"),
        ("opaque type P = { #[default(1)] x: Int } for p", "S0328", "rows of an opaque type"),
        ("type P = A | #[default(1)] B", "S0328", "`default` is not an attribute of a constructor"),
        ("#[default(1)] table t: Table<Int, Level>", "S0328", "`default` is an attribute of a field, not of a table"),
        ("type P = { #[default(Loww)] a: Level }", "S0201", "`Low`"),
        ("type P = { #[default(Mony { cents: 0 })] a: shop.Money }", "S0202", "Mony"),
    ] {
        let (code, said) = refused(&mut cb, src).await;
        assert!(code == id && said.contains(want), "{src}: {said}");
    }
    let deep = "[".repeat(66) + &"]".repeat(66);
    let (list, end) = ("List<".repeat(66), ">".repeat(66));
    let (_, said) = refused(&mut cb, &format!("type P = {{ #[default({deep})] a: {list}Int{end} }}")).await;
    assert!(said.contains("nests at most 64 levels"), "{said}");
    let (_, said) = refused(&mut cb, &format!("type P = {{ #[default(\"{}\")] a: Text }}", "x".repeat(16 * 1024))).await;
    assert!(said.contains("longer than 16 KB"), "{said}");
}

/// A default is for rows and requests. Where code leaves the field out, the error offers its value.
#[tokio::test]
async fn code_writes_a_field_that_has_a_default() {
    let mut cb = fresh().await;
    let src = r#"type Money = { cents: Int }
type Level = Low | High(Int)
type Task = { title: Text, #[default(High(-1))] level: Level, #[default(Money { cents: 5 })] price: Money, #[default(0)] rank: Int }"#;
    cb.edit("main", &request(src)).await.unwrap();
    for (given, notes, help, text, how) in [
        ("title: \"t\", price: Money { cents: 1 }, rank: 1", 1, "write its default here: `level: High(-1)`", ", level: High(-1)", "maybe"),
        ("title: \"t\", level: Low", 1, "write their defaults here", ", price: Money { cents: 5 }, rank: 0", "maybe"),
        ("level: Low, price: Money { cents: 1 }", 1, "fill them with typed holes", ", rank: 0, title: ?title", "placeholder"),
        ("level: Low, price: Money { cents: 1 }, rank: 1", 0, "fill them with typed holes", ", title: ?title", "placeholder"),
    ] {
        let src = format!("fn task(): Task {{ Task {{ {given} }} }}");
        let e = cb.edit("main", &request(&src)).await.err().unwrap().to_json();
        let e = e.pointer("/errors/0").unwrap_or(&e);
        assert_eq!(e["id"], "S0304", "{e}");
        let first = &e["help"][0];
        assert!(first["message"].as_str().unwrap().starts_with(help), "{e}");
        assert_eq!((first["edits"][0]["text"].as_str(), first["applicability"].as_str()), (Some(text), Some(how)));
        let said = e["notes"].as_array().map_or(0, |n| n.iter().filter(|n| n.as_str().unwrap().contains("code writes every field")).count());
        assert_eq!(said, notes, "{e}");
        let fixed = src.replace(&format!("{given} "), &format!("{given}{text} "));
        cb.edit("main", &request(&fixed)).await.unwrap_or_else(|e| panic!("{fixed}: {}", e.to_json()));
    }
}

#[tokio::test]
async fn a_type_stays_when_its_default_is_no_value_any_more() {
    let mut cb = fresh().await;
    let task = "type Task = { #[default(Low)] level: Level }\nfn level(t: Task): Level { t.level }";
    cb.edit("main", &request(&format!("type Level = Low | High\n{task}"))).await.unwrap();
    let at = async |cb: &mut Codebase, name: &str| {
        let ns = cb.ns_hash_of("main").await.unwrap();
        cb.get_ns(&ns).await.unwrap()[name].clone()
    };
    let before = at(&mut cb, "Task").await;
    let done = cb.edit("main", &request("type Level = Low | Middle | High")).await.unwrap();
    assert!(done.todos.is_empty(), "{:?}", done.todos);
    let moved = at(&mut cb, "Task").await;
    assert_ne!(moved, before, "it is a value of the type as it is now");
    let done = cb.edit("main", &request("type Level = Middle | High")).await.unwrap();
    assert_eq!(at(&mut cb, "Task").await, moved);
    let said = format!("{:?}", done.todos);
    assert!(said.contains("`Level` has no such value as the default of `level`"), "{said}");
}

#[tokio::test]
async fn a_constructor_says_what_a_value_was() {
    let mut cb = fresh().await;
    let src = r#"type Status =
  | Open
  /// Someone works on it.
  | #[was("Started"), was("Doing")] InProgress(Text)
  | #[was("Open")] Paused
  | #[was("Open")] Blocked(Text)"#;
    let (hash, text) = saved(&mut cb, src, "Status").await;
    assert_eq!(text, src);
    assert_eq!(saved(&mut cb, &text, "Status").await.0, hash, "what is printed is the same type");
    let (plain, _) = saved(&mut cb, "type Status = Open | InProgress(Text) | Paused | Blocked(Text)", "Status").await;
    assert_ne!(plain, hash);
    let long = "A".repeat(95);
    let src = format!("type Wide =\n  | A\n  /// Long.\n  | #[was(\"{long}\")]\n    B(Int)");
    assert_eq!(saved(&mut cb, &src, "Wide").await.1, src);

    for (src, want) in [
        (r#"type S = A | #[was("B")] B"#, "`B` is what the constructor is called now"),
        (r#"type S = #[was("X")] A | #[was("X")] B"#, "`X` is already an old name of `A`"),
        (r#"type S = A | #[was("A"), was("A")] B"#, "`A` is already an old name of `B`"),
        (r#"type S = A | #[was(A)] B"#, "takes the old name of the constructor, as a text"),
        (r#"type S = A | #[was] B"#, "takes the old name of the constructor, as a text"),
        (r#"type S = A | #[Personal] B"#, "`Personal` is not an attribute of a constructor"),
        (r#"type S = A | #[label("x")] B"#, "this is not an attribute of a constructor"),
        (r#"type S = A | #[was("X")] B(List<S>)"#, "rows of a type that contains itself"),
        (r#"opaque type S = A | #[was("X")] B for s"#, "rows of an opaque type"),
    ] {
        let (id, said) = refused(&mut cb, src).await;
        assert!(id == "S0328" && said.contains(want), "{src}: {said}");
    }
}

const LABELS: &str = r#"
type form.Label = { text: Text }
impl FieldAttribute<form.Label> {}
fn form.label(text: Text): form.Label { form.Label { text: text } }
type form.Rule<a> = { check: fn(a) -> Bool, says: Text }
impl<a> FieldAttribute<form.Rule<a>> {}
fn form.atLeast(n: Int): form.Rule<Int> { form.Rule { check: fn(x) => x >= n, says: "at least ${n}" } }
fn form.caption<r: Attributes, a>(at: Field<r, a>): Text {
  let labels: List<form.Label> = Field.attributes(at);
  match List.get(labels, 0) { Some(l) => l.text, None => Text.join(Field.path(at), ".") }
}
fn form.check<r: Attributes, a>(at: Field<r, a>, value: a): List<Text> {
  let rules: List<form.Rule<a>> = Field.attributes(at);
  List.map(List.filter(rules, fn(r) => !(r.check)(value)), fn(r) => r.says)
}
"#;

const ITEM: &str = "type stock.Item = {\n  #[form.label(\"In stock\"), form.atLeast(0)] count: Int,\n  name: Text\n}";

#[tokio::test]
async fn a_type_keeps_what_libraries_say_of_its_fields_beside_it() {
    let mut cb = fresh().await;
    cb.edit("main", &request(LABELS)).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let code = "fn stock.title(): Text { form.caption<stock.Item, Int>(.count) }\nfn stock.path(): List<Text> { let at: Field<stock.Item, Int> = .count; Field.path(at) }";
    let code = code.replace("form.caption<stock.Item, Int>(.count)", "let at: Field<stock.Item, Int> = .count; form.caption(at)");
    let (plain, _) = saved(&mut cb, &format!("type stock.Item = {{ count: Int, name: Text }}\n{code}"), "stock.Item").await;
    let hash = async |cb: &mut Codebase, n: &str| {
        let ns = cb.ns_hash_of("main").await.unwrap();
        cb.get_ns(&ns).await.unwrap().get(n).cloned()
    };
    let (title, path, caption) = (hash(&mut cb, "stock.title").await, hash(&mut cb, "stock.path").await, hash(&mut cb, "form.caption").await);

    // They make no new type, but what reads them is new.
    let (with, text) = saved(&mut cb, ITEM, "stock.Item").await;
    assert_eq!(text, ITEM);
    assert_eq!(with, plain);
    assert_ne!(hash(&mut cb, "stock.title").await, title);
    assert_eq!(hash(&mut cb, "stock.path").await, path);
    assert_eq!(hash(&mut cb, "form.caption").await, caption);

    // A field more, and they are still there for the type as it is now.
    let more = ITEM.replace("  name: Text", "  name: Text,\n  price: Int");
    assert_eq!(saved(&mut cb, &more, "stock.Item").await.1, more);
    assert!(hash(&mut cb, "Attributes.stock.Item").await.is_some());

    // All code saves again from its text.
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    assert!(cb.misread(&ns).await.unwrap().is_none());

    // They go where the type goes.
    let renames = |from: &str, to: &str| EditRequest { renames: vec![(from.into(), to.into())], source: None, ..request("") };
    cb.edit("main", &renames("stock.Item", "stock.Thing")).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert!(hash(&mut cb, "Attributes.stock.Item").await.is_none() && hash(&mut cb, "Attributes.stock.Thing").await.is_some());
    let renamed = more.replace("stock.Item", "stock.Thing");
    assert_eq!(saved(&mut cb, &renamed, "stock.Thing").await.1, renamed);
    cb.edit("main", &renames("stock.Thing", "stock.Item")).await.unwrap();

    // Written without any, or deleted, a type has none.
    saved(&mut cb, "type stock.Item = { count: Int, name: Text }", "stock.Item").await;
    assert_eq!(hash(&mut cb, "Attributes.stock.Item").await, None);
    assert_eq!(hash(&mut cb, "stock.title").await, title);
    saved(&mut cb, ITEM, "stock.Item").await;
    let deletes = ["stock.Item", "stock.title", "stock.path"].map(String::from).to_vec();
    cb.edit("main", &EditRequest { deletes, source: None, ..request("") }).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert_eq!(hash(&mut cb, "Attributes.stock.Item").await, None);
}

#[tokio::test]
async fn an_attribute_is_checked_against_its_field() {
    let mut cb = fresh().await;
    cb.edit("main", &request(LABELS)).await.unwrap();
    for (src, id, want) in [
        ("type P = { #[form.atLeast(0)] name: Text }", "S0328", "`form.Rule<Int>` is not for a field of type `Text`"),
        ("type P = { #[\"In stock\"] count: Int }", "S0328", "`Text` is not an attribute of a field"),
        ("type P = { #[form.label] count: Int }", "S0328", "call it"),
        ("type P = { #[wass(\"sku\")] code: Text }", "S0201", "#[was("),
        ("opaque type P = { #[form.label(\"x\")] code: Text } for p.make", "S0328", "the fields of an opaque type"),
        ("fn f<r: Attributes, a, t: FieldAttribute>(at: Field<r, a>): List<t> { Field.attributes(at) }", "S0328", "an attribute needs a type of its own"),
        ("fn f<r, a>(at: Field<r, a>): List<form.Label> { Field.attributes(at) }", "S0321", "Attributes"),
        ("impl FieldAttribute<form.Rule<Int>> {}", "S0323", "with any type parameters"),
    ] {
        let (code, said) = refused(&mut cb, src).await;
        assert!(code == id && said.contains(want), "{src}: {said}");
    }
}
