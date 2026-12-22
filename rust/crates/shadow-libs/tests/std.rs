//! The standard library this toolchain builds is the one pinned in the frozen corpus, and pinning it on a fresh branch gives the same namespace.

use shadow_codebase::Codebase;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

#[tokio::test]
async fn std_release_matches_the_corpus_and_pins() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/stores/tutorial/releases");
    let names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    let std = shadow_libs::std_release().await.unwrap();
    assert_eq!((std.release.name(), std.release.version()), ("shadowlang/std", "0.6.0"));
    // Stores and the live Hub pin these hashes: they must never change by accident.
    assert_eq!(std.hash, "sh1_7bd703e1b51193d482b4216aa9863dc0");
    // The corpus pinned std 0.1.0, which this toolchain still accepts by its hash.
    assert!(names.iter().any(|n| shadow_libs::KNOWN_STD.contains(&("0.1.0", n.as_str()))), "the corpus pinned {names:?}");
    assert!(shadow_libs::is_toolchain_std("sh1_2d5344ed9b237f5fd8f3c1a208e209b6").await.unwrap());
    assert!(!shadow_libs::is_toolchain_std("sh1_00000000000000000000000000000000").await.unwrap());

    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let r = shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    assert_eq!(r.alias, "std");
    assert_eq!(r.verified.footprint, Vec::<String>::new());
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert!(ns.contains_key("std.List.take"), "{:?}", ns.keys().take(5).collect::<Vec<_>>());
    // Pinning again is refused.
    assert!(shadow_libs::add_std(&mut cb, "main", "human:local").await.is_err());
}

/// std's version is the toolchain's: a new crate version is a new std release (new hashes),
/// so the two change together and on purpose.
#[test]
fn std_version_is_the_toolchain_version() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    assert_eq!(shadow_libs::STD_VERSION, env!("CARGO_PKG_VERSION"));
}

/// Every std export has a `///` doc (missing docs are an error for std alone), and each
/// doc example that is a check passes.
#[tokio::test]
async fn std_is_documented_and_its_examples_pass() {
    let std = shadow_libs::std_release().await.unwrap();
    let mut cb = Codebase::new(std.store.clone());
    // The store has no docs of std: the toolchain gives them, also after something asked the store.
    assert!(cb.lib_doc_map(&std.hash).await.unwrap().is_none());
    shadow_libs::use_toolchain_docs(&mut cb).await.unwrap();
    let map = cb.lib_doc_map(&std.hash).await.unwrap().unwrap();
    let ns = cb.get_ns(std.release.ns()).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    // Trait impls (`Order.Dec`) are documented by their trait and type.
    let missing: Vec<String> = std
        .release
        .exports()
        .into_iter()
        .filter(|(n, h)| !map.names.contains_key(n) && !cb.def(h).as_term().is_some_and(|t| t.impl_.is_some()))
        .map(|(n, _)| n)
        .collect();
    assert!(missing.is_empty(), "std exports without a `///` doc: {missing:?}");
    for p in ["List", "Map", "Set", "Validate", "Url", "Dec", "Time", "Zone"] {
        assert!(map.pages.contains_key(p), "no `doc {p}` page");
    }
    let dir = tempfile::tempdir().unwrap();
    let keys = shadow_deploy::keys::Keyring::new(dir.path(), std.store.clone()).unwrap();
    let mut envs = shadow_deploy::env::Environments::new(cb, keys, Default::default());
    let r = envs.run_doc_tests(&map).await.unwrap();
    assert!(r.len() > 70, "only {} doc examples ran", r.len());
    let failed: Vec<String> = r.iter().filter(|t| !t.pass).map(|t| format!("{}: {}", t.name, t.error.clone().unwrap_or_default())).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// What the examples in the built-ins' prose work with, besides what each one makes itself.
const EXAMPLES: &str = r#"
type Todo = { title: Text, done: Bool }
table todos: Table<Text, Todo>
type State = Open | Closed
type Person = { name: Text, city: Text }
type Ticket = { state: State, by: Person }
origin Api = "https://api.example.com"
signal approved: Bool

fn home(_r: Request): Text { "home" }
fn note(r: Request): Text { "note " ++ Option.withDefault(Request.param(r, "id"), "") }
fn nothingHere(_r: Request): Response { Response.notFound("nothing here") }
fn signedIn(r: Request): Result<Text, HttpError> {
  match Request.bearer(r) { Some(token) => Ok(token), None => Err(HttpError.unauthorized("sign in first")) }
}
fn mine(token: Text, _r: Request): Text { "the notes of ${token}" }
fn titleOf(t: Todo): Text { t.title }
fn shout(t: Text): Text { Text.upper(t) }
fn theme(color: Text): Asset<Css> / {Derive} { Css.of("a { color: ${color} }") }
fn welcome(name: Text): Unit / {Log} { Log.info("welcome, ${name}") }
"#;

/// Built-ins whose prose has no example: they need a picture, another server, a handler of `Db`,
/// or the signed records of a code store.
const NO_EXAMPLE: [&str; 26] = [
    "Db.read",
    "Db.write",
    "Table.query",
    "Table.queryCount",
    "Table.ref",
    "Net.connect",
    "Net.send",
    "Net.recv",
    "Net.startTls",
    "Net.close",
    "Image.decode@1",
    "Image.width",
    "Image.height",
    "Image.crop",
    "Image.resize@1",
    "Image.encode@1",
    "CodeStore.serve",
    "CodeStore.bucket",
    "CodeStore.create",
    "CodeStore.usage",
    "CodeStore.drop",
    "Sshsig.verify",
    "Trust.checkSig",
    "Records.verify",
    "Records.keyPath",
    "Records.hash",
];

/// Every built-in has prose (shadow-lang/data/builtin_docs.json). Each line of a function's
/// examples is true, and a type's is a program that checks.
#[tokio::test]
async fn builtin_doc_examples_hold() {
    let t = shadow_lang::core::tables();
    let mut src = EXAMPLES.to_string();
    let mut lines = vec![];
    for (name, _) in &t.builtins {
        let text = shadow_lang::core::builtin_doc(name).unwrap_or_else(|| panic!("{name} has no prose in builtin_docs.json"));
        let blocks: Vec<_> = shadow_docs::code_blocks(text).into_iter().filter(|b| b.is_shadow()).collect();
        assert_eq!(blocks.is_empty(), NO_EXAMPLE.contains(&name.as_str()), "an example for {name}, or a place in NO_EXAMPLE");
        for line in blocks.iter().flat_map(|b| b.code.lines()).filter(|l| !l.trim().is_empty()) {
            src.push_str(&format!("test builtinDoc{} {{ {line} }}\n", lines.len()));
            lines.push(format!("{name}: {line}"));
        }
    }
    // A type's example is a program.
    let mut programs = vec![];
    for name in t.builtin_types.iter().chain(t.typedefs.iter().map(|(n, _)| n)) {
        let text = shadow_lang::core::builtin_doc(name).unwrap_or_else(|| panic!("{name} has no prose in builtin_docs.json"));
        programs.extend(shadow_docs::code_blocks(text).into_iter().map(|b| (name, b.code)));
    }
    shadow_deploy::platform::install();
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    for (name, program) in programs {
        cb.fork("main", name).await.unwrap();
        let e = shadow_codebase::EditRequest { source: Some(program), author: "test".into(), intent: "an example".into(), ..Default::default() };
        cb.edit(name, &e).await.unwrap_or_else(|e| panic!("the example of {name}: {e}"));
    }
    cb.edit("main", &shadow_codebase::EditRequest { source: Some(src), author: "test".into(), intent: "examples".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let keys = shadow_deploy::keys::Keyring::new(dir.path(), store).unwrap();
    let mut envs = shadow_deploy::env::Environments::new(cb, keys, Default::default());
    let r = envs.run_tests(&ns).await.unwrap();
    assert_eq!(r.len(), lines.len());
    let failed: Vec<String> =
        r.iter().filter(|t| !t.pass).map(|t| format!("{} ({:?})", lines[t.name.trim_start_matches("builtinDoc").parse::<usize>().unwrap()], t.error)).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}
