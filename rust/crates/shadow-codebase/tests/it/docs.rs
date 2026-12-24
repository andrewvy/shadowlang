//! Docs beside the code: `///` blocks stored by hash in a doc map next to the namespace,
//! links by hash that follow renames, stale docs, and docs carried through renames,
//! deletes, propagation, forks and merges.

use shadow_codebase::{Codebase, EditRequest, EditResult, LinkTo, NsMap};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

fn req(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "edit".into(), ..Default::default() }
}

async fn edit(cb: &mut Codebase, src: &str) -> EditResult {
    cb.edit("main", &req(src)).await.unwrap()
}

async fn ns(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn doc_text(cb: &mut Codebase, branch: &str, name: &str) -> Option<String> {
    let n = ns(cb, branch).await;
    let m = cb.doc_map(branch).await.unwrap();
    cb.doc_source(&n, &m, name).await.unwrap().map(|d| d.0)
}

const SRC: &str = "/// Twice `n`. See [half].
fn twice(n: Int): Int { n * 2 }

fn half(n: Int): Int { n / 2 }

/// A shape.
type Shape =
  /// A round one.
  | Circle(Int)
  | Square(Int)

/// Numbers and what to do with them.
doc Num
";

#[tokio::test]
async fn docs_are_stored_beside_the_code() {
    let mut cb = fresh().await;
    let r = edit(&mut cb, SRC).await;
    assert_eq!(r.docs, ["twice", "Shape", "doc Num"]);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Twice `n`. See [half]."));
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    let shape = cb.find_doc(&n, &m, "Shape").await.unwrap().unwrap();
    assert_eq!(shape.obj.members["Circle"].md, "A round one.");
    assert!(m.pages.contains_key("Num"));
    // The definition's hash is the same with or without its doc.
    let mut plain = fresh().await;
    edit(&mut plain, "fn twice(n: Int): Int { n * 2 }\nfn half(n: Int): Int { n / 2 }").await;
    assert_eq!(ns(&mut plain, "main").await["twice"], n["twice"]);
    // Printing writes the docs back.
    let v = cb.view_with_docs(&n, &m, "Shape").await.unwrap();
    assert!(v.starts_with("/// A shape.\ntype Shape =\n  /// A round one.\n  | Circle(Int)"), "{v}");
}

#[tokio::test]
async fn a_doc_only_change_moves_no_code() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    let before = cb.get_branch("main").await.unwrap().unwrap().0;
    let r = edit(&mut cb, "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 }").await;
    assert!(!r.noop);
    assert!(r.patch.is_none(), "no patch for a doc fix");
    assert_eq!(r.docs, ["twice"]);
    assert_eq!(cb.get_branch("main").await.unwrap().unwrap().0, before);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Two times `n`."));
    // Saving the same thing again changes nothing.
    let r = edit(&mut cb, "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 }").await;
    assert!(r.noop && r.docs.is_empty());
}

#[tokio::test]
async fn links_follow_renames_and_unknown_links_are_rejected() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    let d = cb.find_doc(&n, &m, "twice").await.unwrap().unwrap();
    assert_eq!(d.obj.part.links[0].to, LinkTo::Def { h: n["half"].clone() });
    let r = cb
        .edit("main", &EditRequest { renames: vec![("half".into(), "halve".into())], author: "agent:a".into(), intent: "rename".into(), ..Default::default() })
        .await
        .unwrap();
    assert!(!r.noop);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Twice `n`. See [halve]."));

    let e = cb.edit("main", &req("/// Uses [Lsit.length].\nfn f(): Int { 1 }")).await.unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S1002"), "{e:?}");
    assert!(e.message().contains("Lsit.length"));
    // Built-ins, effects, error codes and members all resolve.
    let r = edit(&mut cb, "/// Like [List.length], uses [Db], fails with [S0314], makes a [Shape.Circle] or [Response].\nfn g(): Int { 1 }").await;
    assert_eq!(r.docs, ["g"]);
    // Brackets that are not a name are text.
    edit(&mut cb, "/// Returns [1, 2].\nfn h(): List<Int> { [1, 2] }").await;
}

#[tokio::test]
async fn stale_docs_and_carried_docs() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    // Changing `half` gives `twice` a new hash only if it used it; here nothing uses it.
    let r = edit(&mut cb, "fn twice(n: Int): Int { n + n }").await;
    assert!(r.warnings.iter().any(|w| w["lint"] == "stale_docs"), "{:?}", r.warnings);
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    assert!(cb.find_doc(&n, &m, "twice").await.unwrap().unwrap().stale);
    // Writing the doc again makes it fresh.
    edit(&mut cb, "/// Twice `n`. See [half].\nfn twice(n: Int): Int { n + n }").await;
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    assert!(!cb.find_doc(&n, &m, "twice").await.unwrap().unwrap().stale);

    // Propagation (a dependency changed) keeps a doc fresh.
    edit(&mut cb, "fn base(): Int { 1 }\n/// Uses base.\nfn user(): Int { base() + 1 }").await;
    edit(&mut cb, "fn base(): Int { 2 }").await;
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    assert!(!cb.find_doc(&n, &m, "user").await.unwrap().unwrap().stale);

    // An empty `///` removes a doc; deleting a definition removes its doc.
    let r = edit(&mut cb, "///\nfn user(): Int { base() + 1 }").await;
    assert_eq!(r.docs, ["user"]);
    assert_eq!(doc_text(&mut cb, "main", "user").await, None);
    cb.edit("main", &EditRequest { deletes: vec!["twice".into()], author: "agent:a".into(), intent: "delete".into(), ..Default::default() }).await.unwrap();
    assert!(!cb.doc_map("main").await.unwrap().names.contains_key("twice"));
}

#[tokio::test]
async fn forks_and_merges_carry_docs() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "feature").await.unwrap();
    assert!(doc_text(&mut cb, "feature", "twice").await.is_some());
    cb.edit("feature", &req("/// Doubles `n`.\nfn twice(n: Int): Int { n + n }")).await.unwrap();
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Twice `n`. See [half]."));
    let r = cb.merge("feature", "main", "agent:a").await.unwrap();
    assert!(r.docs.contains(&"twice".to_string()), "{:?}", r.docs);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Doubles `n`."));
}

async fn on(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    cb.edit(branch, &req(src)).await.unwrap()
}

async fn merge(cb: &mut Codebase, from: &str, into: &str) -> EditResult {
    cb.merge(from, into, "agent:a").await.unwrap()
}

/// The names of a branch that are `pub`.
async fn public(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.doc_map(branch).await.unwrap().public.into_iter().collect()
}

async fn page(cb: &mut Codebase, branch: &str, name: &str) -> Option<String> {
    let n = ns(cb, branch).await;
    let hash = cb.doc_map(branch).await.unwrap().pages.get(name).cloned()?;
    Some(cb.page_source(&n, name, &hash).await.unwrap())
}

/// Names whose doc is for another version of their code.
async fn stale(cb: &mut Codebase, branch: &str) -> Vec<String> {
    let n = ns(cb, branch).await;
    cb.doc_map(branch).await.unwrap().names.iter().filter(|(name, e)| e.for_.as_ref() != n.get(*name)).map(|(name, _)| name.clone()).collect()
}

const HALF: &str = "fn half(n: Int): Int { n / 2 }";

#[tokio::test]
async fn a_merge_brings_what_only_the_branch_says_and_keeps_what_only_the_target_does() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "feature").await.unwrap();
    on(&mut cb, "feature", "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 }\n\n/// All about numbers.\ndoc Num").await;
    on(&mut cb, "feature", &format!("pub {HALF}\n\nfn third(n: Int): Int {{ n / 3 }}")).await;
    edit(&mut cb, "/// A flat shape.\ntype Shape = | Circle(Int) | Square(Int)").await;
    edit(&mut cb, &format!("/// The half of `n`.\n{HALF}")).await;

    let r = merge(&mut cb, "feature", "main").await;
    assert_eq!(r.docs, ["twice", "pub half", "doc Num"]);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Two times `n`."));
    assert_eq!(doc_text(&mut cb, "main", "Shape").await.as_deref(), Some("A flat shape."));
    assert_eq!(doc_text(&mut cb, "main", "half").await.as_deref(), Some("The half of `n`."));
    assert_eq!(public(&mut cb, "main").await, ["half"]);
    assert!(page(&mut cb, "main", "Num").await.unwrap().contains("All about numbers."));
    assert_eq!(stale(&mut cb, "main").await, [""; 0]);

    // Nothing is left to bring, and the other way only what main said meanwhile.
    let again = merge(&mut cb, "feature", "main").await;
    assert!(again.noop && again.docs.is_empty(), "{:?}", again.docs);
    let back = merge(&mut cb, "main", "feature").await;
    assert_eq!(back.docs, ["Shape", "half"]);

    // From here on each has its own again.
    on(&mut cb, "feature", "/// Double `n`.\nfn twice(n: Int): Int { n * 2 }").await;
    edit(&mut cb, &format!("/// One half of `n`.\npub {HALF}")).await;
    assert_eq!(merge(&mut cb, "feature", "main").await.docs, ["twice"]);
    assert_eq!(doc_text(&mut cb, "main", "half").await.as_deref(), Some("One half of `n`."));
}

#[tokio::test]
async fn a_branch_whose_docs_alone_differ_merges() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "docs").await.unwrap();
    on(&mut cb, "docs", "///\nfn twice(n: Int): Int { n * 2 }\n\n/// Halves.\npub fn half(n: Int): Int { n / 2 }").await;
    let before = cb.get_branch("main").await.unwrap().unwrap().0;
    assert_eq!(cb.docs_alone("docs", "main").await.unwrap(), ["half", "twice", "pub half"]);
    let r = merge(&mut cb, "docs", "main").await;
    assert!(!r.noop && r.patch.is_none(), "{r:?}");
    assert_eq!(r.docs, ["half", "twice", "pub half"]);
    assert_eq!(cb.get_branch("main").await.unwrap().unwrap().0, before);
    assert_eq!(cb.docs_alone("docs", "main").await.unwrap(), [""; 0]);
    assert_eq!(doc_text(&mut cb, "main", "twice").await, None);
    assert_eq!(doc_text(&mut cb, "main", "half").await.as_deref(), Some("Halves."));
    assert_eq!(public(&mut cb, "main").await, ["half"]);
}

#[tokio::test]
async fn docs_follow_a_name_that_the_branch_gave_to_something() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "feature").await.unwrap();
    let rename = EditRequest { renames: vec![("twice".into(), "double".into())], author: "agent:a".into(), intent: "rename".into(), ..Default::default() };
    cb.edit("feature", &rename).await.unwrap();
    // Meanwhile main says something else of it, which goes along.
    edit(&mut cb, "/// Two times `n`.\npub fn twice(n: Int): Int { n * 2 }").await;
    merge(&mut cb, "feature", "main").await;
    assert_eq!(doc_text(&mut cb, "main", "double").await.as_deref(), Some("Two times `n`."));
    assert_eq!(public(&mut cb, "main").await, ["double"]);
    assert!(!cb.doc_map("main").await.unwrap().names.contains_key("twice"));
}

#[tokio::test]
async fn what_the_other_side_says_of_the_old_name_goes_to_the_new_one() {
    let rename = async |cb: &mut Codebase, branch: &str| {
        let renames = vec![("twice".to_string(), "double".to_string())];
        cb.edit(branch, &EditRequest { renames, author: "agent:a".into(), intent: "rename".into(), ..Default::default() }).await.unwrap();
    };
    // With a change to the code or without, whichever branch has the new name.
    for code in ["n * 2", "n * 2 + 0"] {
        for renames in ["main", "feature"] {
            let mut cb = fresh().await;
            edit(&mut cb, SRC).await;
            cb.fork("main", "feature").await.unwrap();
            let says = if renames == "main" { "feature" } else { "main" };
            rename(&mut cb, renames).await;
            on(&mut cb, renames, "/// Halves `n`.\npub fn half(n: Int): Int { n / 2 }").await;
            on(&mut cb, says, &format!("/// Two times `n`.\npub fn twice(n: Int): Int {{ {code} }}")).await;
            let r = merge(&mut cb, "feature", "main").await;
            let told = if renames == "main" { vec!["double", "pub double"] } else { vec!["half", "pub half"] };
            let at = format!("{code} {renames}: {:?}", r.docs);
            assert!(told.iter().all(|t| r.docs.iter().any(|d| d == t)), "{at}");
            assert_eq!(doc_text(&mut cb, "main", "double").await.as_deref(), Some("Two times `n`."), "{at}");
            assert_eq!(doc_text(&mut cb, "main", "half").await.as_deref(), Some("Halves `n`."), "{at}");
            assert_eq!(public(&mut cb, "main").await, ["double", "half"], "{at}");
            assert!(!cb.doc_map("main").await.unwrap().names.contains_key("twice"));
            // Another merge brings nothing.
            assert_eq!(merge(&mut cb, "feature", "main").await.docs, [""; 0], "{at}");
        }
    }

    // The old name is something else by now, which has words of its own.
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "feature").await.unwrap();
    rename(&mut cb, "main").await;
    edit(&mut cb, "/// Two of them.\nfn twice(t: Text): Text { t ++ t }").await;
    on(&mut cb, "feature", "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 + 0 }").await;
    merge(&mut cb, "feature", "main").await;
    assert_eq!(doc_text(&mut cb, "main", "double").await.as_deref(), Some("Two times `n`."));
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Two of them."));
}

#[tokio::test]
async fn docs_of_code_that_only_follows_another_change_still_fit() {
    let mut cb = fresh().await;
    edit(&mut cb, "fn one(): Int { 1 }\n\nfn two(): Int { one() + one() }").await;
    cb.fork("main", "feature").await.unwrap();
    on(&mut cb, "feature", "/// Two.\nfn two(): Int { one() + one() }").await;
    // On main `two` is another version by now, which reads the same.
    edit(&mut cb, "fn one(): Int { 2 - 1 }").await;
    assert_eq!(merge(&mut cb, "feature", "main").await.docs, ["two"]);
    assert_eq!(stale(&mut cb, "main").await, [""; 0]);
    // Of code that main wrote anew the doc is for the version before.
    on(&mut cb, "feature", "/// The number two.\nfn two(): Int { one() + one() }").await;
    edit(&mut cb, "/// Two.\nfn two(): Int { 2 }").await;
    merge(&mut cb, "feature", "main").await;
    assert_eq!(doc_text(&mut cb, "main", "two").await.as_deref(), Some("The number two."));
    assert_eq!(stale(&mut cb, "main").await, ["two"]);
}

#[tokio::test]
async fn two_branches_of_main_merge_with_each_other() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "a").await.unwrap();
    cb.fork("main", "b").await.unwrap();
    on(&mut cb, "a", "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 }").await;
    on(&mut cb, "b", "/// A flat shape.\ntype Shape = | Circle(Int) | Square(Int)").await;
    assert_eq!(merge(&mut cb, "a", "b").await.docs, ["twice"]);
    assert_eq!(doc_text(&mut cb, "b", "Shape").await.as_deref(), Some("A flat shape."));
    assert_eq!(merge(&mut cb, "b", "main").await.docs, ["Shape", "twice"]);
}

#[tokio::test]
async fn a_branch_that_was_made_first_takes_mains_newer_docs_from_another_one() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "first").await.unwrap();
    edit(&mut cb, &format!("/// The half of `n`.\npub {HALF}\n\n/// Thirds.\nfn third(n: Int): Int {{ n / 3 }}")).await;
    cb.fork("main", "second").await.unwrap();
    assert_eq!(merge(&mut cb, "second", "first").await.docs, ["half", "third", "pub half"]);
    // The other way round there is nothing that the second one doesn't have.
    assert_eq!(merge(&mut cb, "first", "second").await.docs, [""; 0]);
}

#[tokio::test]
async fn what_a_branch_has_from_another_one_gives_way_to_a_newer_word() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "one").await.unwrap();
    on(&mut cb, "one", "/// Two times `n`.\nfn twice(n: Int): Int { n * 2 }").await;
    // The next step is on its way before the first one is merged, and that one is reviewed.
    cb.fork("one", "two").await.unwrap();
    on(&mut cb, "two", &format!("/// The half of `n`.\n{HALF}")).await;
    on(&mut cb, "one", "/// `n` and `n` again.\nfn twice(n: Int): Int { n * 2 }").await;
    merge(&mut cb, "one", "main").await;
    assert_eq!(merge(&mut cb, "two", "main").await.docs, ["half"]);
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("`n` and `n` again."));
}

#[tokio::test]
async fn a_branch_of_one_without_docs_brings_its_own() {
    let mut cb = fresh().await;
    edit(&mut cb, "fn twice(n: Int): Int { n * 2 }").await;
    assert!(cb.docs_ptr("main").await.unwrap().is_none());
    cb.fork("main", "feature").await.unwrap();
    on(&mut cb, "feature", "/// Two times `n`.\npub fn twice(n: Int): Int { n * 2 }").await;
    assert_eq!(merge(&mut cb, "feature", "main").await.docs, ["twice", "pub twice"]);
    assert_eq!(public(&mut cb, "main").await, ["twice"]);
}

#[tokio::test]
async fn a_branch_of_an_older_shadow_brings_docs_with_its_code_and_what_is_missing() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    cb.fork("main", "feature").await.unwrap();
    on(&mut cb, "feature", "/// Doubles `n`.\nfn twice(n: Int): Int { n + n }\n\n/// Thirds.\npub fn third(n: Int): Int { n / 3 }").await;
    on(&mut cb, "feature", &format!("/// The half.\npub {HALF}")).await;
    // An older one doesn't note what the branch began with.
    let (ptr, etag) = cb.docs_ptr("feature").await.unwrap().unwrap();
    let old = serde_json::json!({ "v": 1, "map": ptr.map, "seq": ptr.seq });
    cb.store.put_if_match("refs/docs/feature", &old.to_string(), Some(&etag)).await.unwrap().unwrap();
    edit(&mut cb, "/// A flat shape.\ntype Shape = | Circle(Int) | Square(Int)").await;

    merge(&mut cb, "feature", "main").await;
    assert_eq!(doc_text(&mut cb, "main", "twice").await.as_deref(), Some("Doubles `n`."));
    assert_eq!(doc_text(&mut cb, "main", "third").await.as_deref(), Some("Thirds."));
    assert_eq!(doc_text(&mut cb, "main", "half").await.as_deref(), Some("The half."));
    // What main says of code that the branch didn't touch stays, and so does who may use it.
    assert_eq!(doc_text(&mut cb, "main", "Shape").await.as_deref(), Some("A flat shape."));
    assert_eq!(public(&mut cb, "main").await, ["third"]);
    // The merge notes it, so the next one knows.
    on(&mut cb, "feature", &format!("///\n{HALF}")).await;
    assert_eq!(merge(&mut cb, "feature", "main").await.docs, ["half"]);
}

#[tokio::test]
async fn a_doc_with_nothing_below_it_is_an_error() {
    let mut cb = fresh().await;
    let e = cb.edit("main", &req("fn f(): Int { 1 }\n/// dangling")).await.unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S1001"), "{e:?}");
    // `////` and `//` are notes, not docs.
    edit(&mut cb, "//// a banner\n// a note\nfn g(): Int { 1 }").await;
    assert!(cb.doc_map("main").await.unwrap().names.is_empty());
    let _ = cb.store.list("refs/docs/").await.unwrap();
}

#[tokio::test]
async fn examples_become_tests_shown_values_and_checks() {
    let mut cb = fresh().await;
    edit(
        &mut cb,
        "/// Twice `n`.
///
/// ```
/// twice(2) == 4
/// twice(5)
/// ```
///
/// With the store:
///
/// ```
/// Db.put(\"k\", Int.toText(twice(1)))
/// ```
fn twice(n: Int): Int { n * 2 }
",
    )
    .await;
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    let d = cb.find_doc(&n, &m, "twice").await.unwrap().unwrap();
    let kinds: Vec<(&str, &str, bool)> = d.obj.part.examples.iter().map(|e| (e.code.as_str(), e.kind.as_str(), e.def.is_some())).collect();
    assert_eq!(kinds, [("twice(2) == 4", "test", true), ("twice(5)", "show", true), ("Db.put(\"k\", Int.toText(twice(1)))", "check", false)]);
    // The example's code is not part of the namespace.
    assert!(!n.keys().any(|k| k.contains("shadowDoc")), "{:?}", n.keys().collect::<Vec<_>>());
}

#[tokio::test]
async fn an_example_that_does_not_check_is_an_error() {
    let mut cb = fresh().await;
    let e = cb.edit("main", &req("/// ```\n/// twice(\"no\")\n/// ```\nfn twice(n: Int): Int { n * 2 }\n")).await.unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S1003"), "{}", e.message());
    assert!(cb.doc_map("main").await.unwrap().names.is_empty());
}

#[tokio::test]
async fn guides_are_checked_and_kept_beside_the_code() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    let guide =
        |text: &str| EditRequest { guides: vec![("intro".into(), text.into())], author: "agent:a".into(), intent: "guide".into(), ..Default::default() };
    let r = cb.edit("main", &guide("# Start here\n\nUse [twice].\n\n```\ntwice(2) == 4\n```\n")).await.unwrap();
    assert_eq!(r.docs, ["guide intro"]);
    assert!(r.patch.is_none(), "a guide is not a code change");
    let m = cb.doc_map("main").await.unwrap();
    let n = ns(&mut cb, "main").await;
    let h = cb.find_guide(&n, &m, "intro").await.unwrap().unwrap();
    let g = cb.get_doc(&h).await.unwrap();
    assert_eq!(g.part.links[0].name, "twice");
    assert_eq!(g.part.examples[0].kind, "test");
    // A bad link points at its line in the file.
    let e = cb.edit("main", &guide("# Start\n\nUse [twise].\n")).await.unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S1002"));
    assert_eq!(e.span.as_ref().map(|s| (s.start.line, s.start.col)), Some((3, 5)));
    // An empty file removes it.
    let r = cb.edit("main", &guide("")).await.unwrap();
    assert_eq!(r.docs, ["guide intro"]);
    assert!(cb.doc_map("main").await.unwrap().guides.is_empty());
}

#[tokio::test]
async fn using_a_deprecated_name_warns_with_what_to_use() {
    let mut cb = fresh().await;
    edit(&mut cb, "/// Old.\n///\n/// > Deprecated: use [twice].\nfn double(n: Int): Int { n + n }\n\nfn twice(n: Int): Int { n * 2 }\n").await;
    let r = edit(&mut cb, "fn quad(n: Int): Int { double(double(n)) }\n").await;
    let w: Vec<&serde_json::Value> = r.warnings.iter().filter(|w| w["lint"] == "deprecated").collect();
    assert_eq!(w.len(), 1, "{:?}", r.warnings);
    assert!(w[0].to_string().contains("`quad` uses `double`, which is deprecated") && w[0].to_string().contains("use twice."), "{}", w[0]);
    let r = edit(&mut cb, "fn quad(n: Int): Int { twice(twice(n)) }\n").await;
    assert!(r.warnings.iter().all(|w| w["lint"] != "deprecated"), "{:?}", r.warnings);
}

#[tokio::test]
async fn a_readme_is_the_front_page_and_orders_the_guides() {
    let mut cb = fresh().await;
    edit(&mut cb, SRC).await;
    let doc = |name: &str, text: &str| EditRequest {
        guides: vec![(name.into(), text.into())],
        author: "agent:a".into(),
        intent: "docs".into(),
        ..Default::default()
    };
    // A README and its guides may link each other in either order: a guide not saved yet is a link
    // `shadow doc --check` reports until it comes.
    let r = cb
        .edit(
            "main",
            &doc(
                "README",
                "# Numbers\n\nSmall helpers for [twice] and halves.\n\nRead [Zeta first](zeta.md), then [Alpha](alpha.md).\n\n```\ntwice(3) == 6\n```\n",
            ),
        )
        .await
        .unwrap();
    assert_eq!(r.docs, ["README"]);
    assert!(r.patch.is_none(), "a README is not a code change");
    cb.edit("main", &doc("alpha", "# Alpha\n\nBack to the [README](README.md).\n")).await.unwrap();
    cb.edit("main", &doc("beta", "# Beta\n\nNot linked.\n")).await.unwrap();
    cb.edit("main", &doc("zeta", "# Zeta\n\nThen [Alpha](alpha.md).\n")).await.unwrap();
    let m = cb.doc_map("main").await.unwrap();
    let readme = cb.get_doc(m.readme.as_ref().unwrap()).await.unwrap();
    assert!(readme.part.links.iter().any(|l| l.to == LinkTo::Guide { name: "zeta".into() }));
    assert_eq!(readme.part.examples[0].kind, "test");
    // Reading order: as the README links them, then the rest by name.
    assert_eq!(m.guide_order(Some(&readme)), ["zeta", "alpha", "beta"]);
    assert!(m.has_guide("README") && !m.guides.contains_key("README"));
    // The README is not a guide, and an empty one removes it.
    let r = cb.edit("main", &doc("README", "")).await.unwrap();
    assert_eq!(r.docs, ["README"]);
    assert!(cb.doc_map("main").await.unwrap().readme.is_none());
}

#[tokio::test]
async fn a_library_writes_its_own_names_as_its_users_do() {
    let mut cb = fresh().await;
    cb.update_docs("main", &mut |_, base| {
        let mut m = base.clone();
        m.lib = Some("acme/num-kit".into());
        Ok(m)
    })
    .await
    .unwrap();
    // `acme/num-kit` is pinned as `numKit`: its docs say `numKit.twice`, as an app would.
    let r = edit(&mut cb, "/// Twice `n`: `numKit.twice(2)` is 4, like [numKit.half] undone.\n///\n/// ```\n/// numKit.twice(2) == 4\n/// ```\nfn twice(n: Int): Int { n * 2 }\n\n/// Half.\nfn half(n: Int): Int { n / 2 }\n").await;
    assert_eq!(r.docs, ["twice", "half"]);
    let n = ns(&mut cb, "main").await;
    assert!(!n.contains_key("numKit.twice"), "the alias is only for docs");
    let m = cb.doc_map("main").await.unwrap();
    let f = cb.find_doc(&n, &m, "twice").await.unwrap().unwrap();
    assert_eq!(f.obj.part.links[0].to, LinkTo::Def { h: n["half"].clone() });
    assert_eq!(f.obj.part.examples[0].kind, "test");
    // Read back against the docs' namespace, the link keeps the alias.
    let shown = cb.docs_ns_of(&n, &m);
    assert!(shown.keys().take(2).all(|k| k.starts_with("numKit.")), "aliased names come first");
    assert_eq!(
        cb.doc_source(&shown, &m, "twice").await.unwrap().unwrap().0.lines().next(),
        Some("Twice `n`: `numKit.twice(2)` is 4, like [numKit.half] undone.")
    );
}

#[tokio::test]
async fn a_functions_parameters_take_their_own_docs() {
    let mut cb = fresh().await;
    let src =
        "/// Pads `t` on the left.\nfn pad(\n  /// The text to pad.\n  t: Text,\n  /// How wide the result is, in characters.\n  width: Int,\n): Text { t }";
    let r = edit(&mut cb, src).await;
    assert_eq!(r.docs, ["pad"]);
    let n = ns(&mut cb, "main").await;
    let m = cb.doc_map("main").await.unwrap();
    let d = cb.find_doc(&n, &m, "pad").await.unwrap().unwrap();
    assert_eq!(d.obj.members["t"].md, "The text to pad.");
    assert_eq!(d.obj.members["width"].md, "How wide the result is, in characters.");
    // Docs never touch the hash.
    let mut plain = fresh().await;
    edit(&mut plain, "fn pad(t: Text, width: Int): Text { t }").await;
    assert_eq!(ns(&mut plain, "main").await["pad"], n["pad"]);
    // Printing puts each doc back above its parameter.
    let v = cb.view_with_docs(&n, &m, "pad").await.unwrap();
    assert_eq!(v.trim_end(), src.replace("{ t }", "{\n  t\n}"), "{v}");
    // Saving the printed text again changes nothing.
    let again = edit(&mut cb, &v).await;
    assert!(again.noop, "{again:?}");
    // An exported function too.
    edit(&mut cb, &src.replacen("fn pad", "pub fn pad", 1)).await;
    let m = cb.doc_map("main").await.unwrap();
    let v = cb.view_with_docs(&n, &m, "pad").await.unwrap();
    assert!(v.starts_with("/// Pads `t` on the left.\npub fn pad(\n  /// The text to pad.\n  t: Text,"), "{v}");
}

#[tokio::test]
async fn parameters_keep_their_docs_where_the_head_takes_several_lines() {
    let mut cb = fresh().await;
    let src = "fn parcels.labelFor(\n  recipientsName: Text,\n  /// Without the postal code.\n  recipientsAddress: Text,\n  recipientsPostalCode: Text,\n): Text {\n  recipientsName\n}";
    edit(&mut cb, src).await;
    let (n, m) = (ns(&mut cb, "main").await, cb.doc_map("main").await.unwrap());
    assert!(cb.view(&n, "parcels.labelFor").await.unwrap().starts_with("fn parcels.labelFor(\n"));
    let v = cb.view_with_docs(&n, &m, "parcels.labelFor").await.unwrap();
    assert_eq!(v.trim_end(), src);
    assert!(edit(&mut cb, &v).await.noop);
}

#[tokio::test]
async fn docs_read_together_are_checked_like_any() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    edit(&mut cb, "/// One.\nfn one(): Int { 1 }\n\n/// Two.\nfn two(): Int { 2 }\n\n/// Three.\nfn three(): Int { 3 }").await;
    let m = cb.doc_map("main").await.unwrap();
    let doc = |n: &str| m.names[n].doc.clone();
    // Someone changes one doc in the store, and one is gone.
    let key = format!("docs/{}", doc("two"));
    let o = store.get(&key).await.unwrap().unwrap();
    store.put_if_match(&key, &o.body.replace("Two", "Too"), Some(&o.etag)).await.unwrap().unwrap();
    assert!(store.delete(&format!("docs/{}", doc("three"))).await.unwrap());

    let mut cb = Codebase::new(store.clone());
    cb.preload_docs(m.docs().cloned().collect()).await;
    assert!(store.delete(&format!("docs/{}", doc("one"))).await.unwrap());
    assert_eq!(cb.get_doc(&doc("one")).await.unwrap().part.md, "One.", "in memory");
    assert_eq!(cb.get_doc(&doc("two")).await.unwrap_err().code, "integrity");
    assert_eq!(cb.get_doc(&doc("three")).await.unwrap_err().code, "missing");
}
