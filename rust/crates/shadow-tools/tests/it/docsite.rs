//! A branch's docs as a static site: HTML pages, Markdown copies, an index and llms.txt.

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashMap;
use std::sync::Arc;

const SRC: &str = r#"
/// Says hello to [Text] names. Uses [Note].
///
/// ```
/// greet("Ada")
/// ```
fn greet(name: Text): Text { "Hello, " ++ name }

/// The old way.
///
/// > Deprecated: use [greet].
fn hi(name: Text): Text { "hi " ++ name }

/// A note.
type Note = {
  /// What it says.
  body: Text
}

test greets { greet("a") == "Hello, a" }
"#;

#[tokio::test]
async fn a_site_has_a_page_and_a_markdown_copy_of_everything() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let req = |src: Option<&str>, guides: Vec<(String, String)>| EditRequest {
        source: src.map(str::to_string),
        guides,
        author: "human:a".into(),
        intent: "x".into(),
        ..Default::default()
    };
    cb.edit("main", &req(Some(SRC), vec![])).await.unwrap();
    cb.edit("main", &req(None, vec![("intro".into(), "# Start here\n\nCall [greet].\n".into())])).await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let map = envs.cb.doc_map("main").await.unwrap();
    let files: HashMap<String, String> = shadow_tools::docsite::site(&mut envs, &ns, &map, "Hello <app>").await.unwrap().into_iter().collect();
    let mut names: Vec<&str> = files.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["Note.html", "Note.md", "greet.html", "greet.md", "guides/intro.html", "guides/intro.md", "hi.html", "hi.md", "index.html", "llms.txt"]);
    let llms = &files["llms.txt"];
    assert!(llms.starts_with("# Hello <app>\n"), "{llms}");
    assert!(llms.contains("## Guides\n\n- [Start here](guides/intro.md): Call greet."), "{llms}");
    assert!(llms.contains("- [hi](hi.md) (deprecated): The old way."), "{llms}");
    // Links go to the pages beside them; built-ins have none here.
    assert!(files["guides/intro.md"].contains("[`greet`](../greet.md)"), "{}", files["guides/intro.md"]);
    assert!(
        files["greet.md"].starts_with("# greet\n") && files["greet.md"].contains("[`Note`](Note.md)") && files["greet.md"].contains("`Text`"),
        "{}",
        files["greet.md"]
    );
    let page = &files["greet.html"];
    assert!(
        page.contains("href=\"Note.html\"")
            && page.contains("<title>greet · Hello &lt;app&gt;</title>")
            && page.contains("<pre class=\"result\"><code>&quot;Hello, Ada&quot;</code></pre>")
            && page.contains("<nav class=\"top\"><a href=\"index.html\">Hello &lt;app&gt;</a></nav>"),
        "{page}"
    );
    assert!(files["Note.html"].contains("<dt id=\"body\"><code>body</code></dt>"), "{}", files["Note.html"]);
    assert!(files["hi.html"].contains("<p class=\"deprecated\">Deprecated</p>"));

    // Each page is a file in the folder, whatever the code of the store calls things.
    for name in ["../up", "/up", "a\\up", "c:up"] {
        let mut ns = ns.clone();
        let greet = ns["greet"].clone();
        ns.insert(name.into(), greet);
        let e = shadow_tools::docsite::site(&mut envs, &ns, &map, "Hello").await.unwrap_err();
        assert!(e.message().contains("which no file can be called"), "{}", e.message());
    }
    assert!(files["index.html"].contains("<a href=\"guides/intro.html\">Start here</a>") && files["index.html"].contains("<h1>Hello &lt;app&gt;</h1>"));
}
