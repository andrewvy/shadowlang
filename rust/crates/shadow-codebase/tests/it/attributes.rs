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
        (r#"type P = { #[wass("sku")] code: Text }"#, "`wass` is not an attribute of a field"),
        (r#"type P = { #["sku"] code: Text }"#, "this is not an attribute of a field"),
        (r#"opaque type P = { #[was("sku")] code: Text } for p.make"#, "rows of an opaque type"),
        (r#"type P = { #[was("sku")] code: Text, parts: List<P> }"#, "rows of a type that contains itself"),
        (r#"type P = { #[Personal] email: Text }"#, "write it after the type: `email: .. @Personal`"),
        (r#"type P = { @Personal email: Text }"#, "a label stands after the type"),
        (r#"type P = { @was("sku") code: Text }"#, "an attribute such as"),
        (r#"type P = { code: Text @was("sku") }"#, "an attribute stands before the field"),
        (r#"#[was("Q")] type P = { code: Text }"#, "stands before a field of a record"),
    ] {
        let e = cb.edit("main", &request(src)).await.err().unwrap_or_else(|| panic!("{src}: was accepted"));
        assert_eq!(e.id.as_deref(), Some("S0328"), "{src}: {}", e.to_json());
        assert!(e.message().contains(want) || e.to_json().to_string().contains(want), "{src}: {}", e.to_json());
    }
}
