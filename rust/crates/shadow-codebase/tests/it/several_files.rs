//! Several files as one edit.

use shadow_codebase::{Codebase, EditRequest, EditResult, SourceFile};
use shadow_core::error::ShadowError;
use shadow_store::MemoryStore;
use std::sync::Arc;

type Asset<'a> = (&'a str, &'a [u8]);

/// The files one below the other, each with its assets.
fn files(all: &[(&str, &[Asset])]) -> EditRequest {
    let mut req = EditRequest { author: "human:ada".into(), ..Default::default() };
    let mut above = 0;
    for (text, assets) in all {
        req.files.push(SourceFile { above, assets: assets.iter().map(|(path, bytes)| (path.to_string(), bytes.to_vec())).collect() });
        above += text.matches('\n').count() as u32 + 1;
    }
    req.source = Some(all.iter().map(|(text, _)| *text).collect::<Vec<_>>().join("\n"));
    req
}

async fn save(cb: &mut Codebase, texts: &[&str]) -> Result<EditResult, Box<ShadowError>> {
    let all: Vec<(&str, &[Asset])> = texts.iter().map(|t| (*t, &[][..])).collect();
    cb.edit("main", &files(&all)).await
}

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// The id of an error, and the line it is at.
fn at(e: &ShadowError) -> (&str, u32) {
    (e.id.as_deref().unwrap_or_default(), e.pos.map_or(0, |p| p.line))
}

#[tokio::test]
async fn files_that_need_each_other_are_one_edit() {
    let mut cb = fresh().await;
    let a = "fn a.one(): Int { b.two() }\n\nfn a.four(): Int { 4 }\n";
    let b = "fn b.two(): Int { 2 }\n\nfn b.three(): Int { a.four() - 1 }\n";
    assert_eq!(at(&cb.edit("main", &files(&[(a, &[])])).await.unwrap_err()), ("S0201", 1));
    let done = save(&mut cb, &[a, b]).await.unwrap();
    assert_eq!(done.ops.len(), 4);
    assert!(save(&mut cb, &[b, a]).await.unwrap().noop, "in any order");
    // A type and what is made with it change together.
    let a = "type Size = { w: Int }\n\nfn a.one(): Int { b.two().w }\n";
    let b = "fn b.two(): Size { Size { w: 2 } }\n\nfn b.three(): Int { 3 }\n";
    let done = save(&mut cb, &[a, b]).await.unwrap();
    assert_eq!((done.ops.len(), done.todos.len()), (4, 0));
}

#[tokio::test]
async fn a_use_line_is_for_its_own_file() {
    let mut cb = fresh().await;
    save(&mut cb, &["fn num.half(n: Int): Int { n / 2 }\n\nfn text.half(t: Text): Text { t }"]).await.unwrap();
    let a = "use num.half\n\nfn a.of(n: Int): Int { half(n) }\n";
    // Each file has its own `half`.
    save(&mut cb, &[a, "use text.half\n\nfn b.of(t: Text): Text { half(t) }\n"]).await.unwrap();
    // One without a `use` line has none. The next file begins at line 5.
    let e = save(&mut cb, &[a, "fn b.of(n: Int): Int { half(n) }\n"]).await.unwrap_err();
    assert_eq!(at(&e), ("S0201", 5), "{e}");
    // What only another file uses is unused here.
    let done = save(&mut cb, &["use num.half\n\nfn b.of(n: Int): Int { n }\n", a]).await.unwrap();
    let unused: Vec<_> = done.warnings.iter().filter(|w| w["lint"] == "unused_import").map(|w| w["span"]["start"]["line"].clone()).collect();
    assert_eq!(unused, [1]);
    // The short name may not be another file's definition.
    let e = save(&mut cb, &["fn half(n: Int): Int { n }", a]).await.unwrap_err();
    assert_eq!((at(&e), e.label.as_deref()), (("S0912", 2), Some("another file of this edit defines `half`")));
}

#[tokio::test]
async fn a_name_that_two_files_define_is_an_error_at_both() {
    let mut cb = fresh().await;
    let e = save(&mut cb, &["fn a(): Int { 1 }\n", "\nfn b(): Int { 2 }\n", "fn a(): Int { 3 }"]).await.unwrap_err();
    assert_eq!((at(&e), e.text.as_str()), (("S0205", 6), "`a` is defined in two files"));
    assert_eq!(e.labels[0].span.start.line, 1);
}

#[tokio::test]
async fn a_path_names_an_asset_of_its_own_file() {
    let mut cb = fresh().await;
    let svg = |id: &str| format!("<svg xmlns=\"http://www.w3.org/2000/svg\" id=\"{id}\"/>").into_bytes();
    let (one, two) = (svg("one"), svg("two"));
    let req = files(&[("asset a.logo = \"logo.svg\"\n", &[("logo.svg", &one)]), ("asset b.logo = \"logo.svg\"", &[("logo.svg", &two)])]);
    cb.edit("main", &req).await.unwrap();
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    for (name, bytes) in [("a.logo", one), ("b.logo", two)] {
        assert_eq!(cb.asset(&ns[name]).await.unwrap().unwrap().1, bytes);
    }
}

#[tokio::test]
async fn guides_come_below_the_source() {
    let mut cb = fresh().await;
    let guides = |bad: &str| vec![("start".to_string(), "# Start\n\nCall [a].\n".to_string()), ("more".to_string(), format!("# More\n\n{bad}\n"))];
    let req = |bad: &str| EditRequest { guides: guides(bad), ..files(&[("fn a(): Int { 1 }\n", &[])]) };
    assert_eq!(req("").above_guides(), [2, 6]);
    let e = cb.edit("main", &req("Call [no.such].")).await.unwrap_err();
    assert_eq!(at(&e), ("S1002", 9), "{e}");
    assert_eq!(cb.edit("main", &req("Call [a].")).await.unwrap().docs, ["guide start", "guide more"]);
}
