//! `#[was("sku")] code: Text`: what a field says about itself is kept with its type, prints back
//! as it was written, and is refused where it would do nothing.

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
        (r#"#[was("Q")] type P = { code: Text }"#, "stands before a field of a record"),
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
