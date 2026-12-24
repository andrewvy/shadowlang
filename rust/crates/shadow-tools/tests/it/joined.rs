//! What two people changed in one definition of a branch that both save to: it gets both changes
//! where they go together.

use crate::saved::{Folder, World, conflicts, names, to, world};
use shadow_codebase::EditRequest;
use shadow_tools::saved::{Options, Replace};

const FILE: &str = r#"/// What it costs.
fn cost(n: Int): Int {
  let each = 3;
  let post = 4;
  n * each + post
}

fn total(): Int { cost(2) }
"#;

/// Two folders that have a file as it is on main.
async fn two(text: &str) -> (World, Folder, Folder) {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    for who in [&morgan, &ada] {
        w.save(who, "app.shd", text).await;
    }
    (w, morgan, ada)
}

#[tokio::test]
async fn two_changes_at_different_spots_are_both_saved() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let mine = FILE.replace("post = 4", "post = 40").replace("cost(2)", "cost(5)");
    let done = w.save(&morgan, "app.shd", &mine).await;
    assert_eq!((names(&done.joined), names(&done.left)), (vec!["cost"], vec![]));
    assert_eq!(done.joined[0].by.as_ref().map(|by| by.0.as_str()), Some("human:ada"));
    let both = "/// What it costs.\nfn cost(n: Int): Int {\n  let each = 30;\n  let post = 40;\n  n * each + post\n}";
    assert_eq!(w.source("cost").await.as_deref(), Some(both));
    assert!(w.has("total", "cost(5)").await);

    // The file has only its own change. Saved again, that stays as it is.
    let again = w.save(&morgan, "app.shd", &mine).await;
    assert!(again.edit.noop && again.joined.is_empty() && names(&again.left) == ["cost"]);
    let (text, took, _) = w.pull(&morgan, "app.shd", &mine).await;
    assert!(names(&took) == ["cost"] && text.starts_with(both), "{text}");
    let after = w.save(&morgan, "app.shd", &text).await;
    assert!(after.edit.noop && after.left.is_empty());
}

#[tokio::test]
async fn a_file_that_was_not_brought_up_to_date_goes_on_from_what_it_said() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let mine = FILE.replace("post = 4", "post = 40");
    w.save(&morgan, "app.shd", &mine).await;
    // One more change, at the same spot, and at one more.
    let more = mine.replace("post = 40", "post = 41").replace("+ post", "+ post + 1");
    assert_eq!(names(&w.save(&morgan, "app.shd", &more).await.joined), ["cost"]);
    assert!(w.has("cost", "each = 30;\n  let post = 41;\n  n * each + post + 1").await);
    // Saving something else keeps in mind what it said.
    let other = more.replace("cost(2)", "cost(3)");
    assert_eq!(names(&w.save(&morgan, "app.shd", &other).await.left), ["cost"]);
    // What is taken back there is taken back on the branch, and only that.
    assert_eq!(names(&w.save(&morgan, "app.shd", &other.replace(" + 1", "")).await.joined), ["cost"]);
    assert!(w.has("cost", "each = 30;\n  let post = 41;\n  n * each + post\n").await);
    let first = FILE.replace("cost(2)", "cost(3)");
    w.save(&morgan, "app.shd", &first).await;
    assert!(w.has("cost", "each = 30;\n  let post = 4;\n").await, "{:?}", w.source("cost").await);
}

#[tokio::test]
async fn what_the_branch_takes_back_stays_so() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let mine = FILE.replace("post = 4", "post = 40");
    w.save(&morgan, "app.shd", &mine).await;
    w.edit("human:ada", EditRequest { source: Some(FILE.into()), ..Default::default() }).await;
    let done = w.save(&morgan, "app.shd", &mine).await;
    assert_eq!((done.edit.noop, names(&done.left), names(&done.joined)), (true, vec!["cost"], vec![]));
    let done = w.save(&morgan, "app.shd", &mine.replace("+ post", "+ post + 1")).await;
    assert_eq!(names(&done.joined), ["cost"]);
    assert!(w.has("cost", "each = 3;\n  let post = 4;\n  n * each + post + 1").await);
}

#[tokio::test]
async fn a_pull_says_that_a_save_keeps_both() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let mine = FILE.replace("let post = 4", "// Dear.\n  let post = 40");
    let files = [shadow_tools::saved::File { path: "app.shd", label: "app.shd", text: &mine, assets: &[], guide: None }];
    let pull = w.pulled(&morgan, &files, shadow_tools::saved::Bring::Changes).await;
    let got = &pull.files[0];
    assert!(got.text.is_none() && got.both.is_empty() && names(&got.fits) == ["cost"]);
    pull.keep(&morgan.notes, &["app.shd"], "main");
    assert_eq!(names(&w.save(&morgan, "app.shd", &mine).await.joined), ["cost"]);
    assert!(w.has("cost", "each = 30;\n  let post = 40;\n").await);
}

#[tokio::test]
async fn docs_and_pub_go_with_the_code() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("What it costs.", "What it costs, in cents.").replace("fn cost", "pub fn cost")).await;
    let mine = FILE.replace("post = 4", "post = 40");
    assert_eq!(names(&w.save(&morgan, "app.shd", &mine).await.joined), ["cost"]);
    assert!(w.has("cost", "/// What it costs, in cents.").await && w.has("cost", "post = 40").await);
    let public = w.envs.cb.doc_map("main").await.unwrap().public.contains("cost");
    assert!(public);

    // Both changed the words.
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("it costs", "it costs, in cents").replace("each = 3", "each = 30")).await;
    let e = w.refused(&morgan, "app.shd", &FILE.replace("it costs", "we ask").replace("post = 4", "post = 40")).await;
    assert_eq!(conflicts(&e), ["cost"]);
}

#[tokio::test]
async fn fields_that_both_added_keep_their_docs() {
    let text = "type Row = {\n  /// Its name.\n  name: Text,\n  /// How many.\n  n: Int,\n}\n";
    let (mut w, morgan, ada) = two(text).await;
    w.save(&ada, "app.shd", &text.replace("  n: Int,\n", "  n: Int,\n  /// Hers.\n  size: Int,\n")).await;
    let mine = text.replace("How many", "How many there are").replace("  n: Int,\n", "  n: Int,\n  /// Mine.\n  color: Text,\n");
    assert_eq!(names(&w.save(&morgan, "app.shd", &mine).await.joined), ["Row"]);
    let now = w.source("Row").await.unwrap();
    for doc in ["/// Its name.\n  name", "/// How many there are.\n  n:", "/// Hers.\n  size", "/// Mine.\n  color"] {
        assert!(now.contains(doc), "{now}");
    }
}

#[tokio::test]
async fn what_does_not_go_together_is_refused_as_before() {
    // One spot.
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let e = w.refused(&morgan, "app.shd", &FILE.replace("each = 3", "each = 5")).await;
    assert_eq!((e.text.as_str(), conflicts(&e)), ("`cost` was changed here and on main", vec!["cost"]));

    // Two spots that don't check together.
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("  let each = 3;\n", "").replace("n * each", "n * 3")).await;
    let mine = FILE.replace("  let post = 4", "  let post = each + 1");
    let e = w.refused(&morgan, "app.shd", &mine).await;
    assert_eq!((e.text.as_str(), conflicts(&e)), ("`cost` was changed here and on main", vec!["cost"]));
    assert_eq!(e.span.map(|s| s.start.line), Some(2));
    assert!(w.has("cost", "n * 3").await && !w.has("cost", "each").await);
    let both = Options { replace: Replace::Both, ..to("main") };
    w.try_save(&morgan, "app.shd", &mine, both).await.unwrap();
    assert!(w.has("cost", "post = each + 1").await);
}

#[tokio::test]
async fn an_error_of_the_file_itself_is_told_as_one() {
    let (mut w, morgan, ada) = two(FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let mine = FILE.replace("post = 4", "post = 40").replace("cost(2)", "cost(\"two\")");
    let e = w.refused(&morgan, "app.shd", &mine).await;
    assert!(e.code == "check" && e.text.contains("total: mismatched types") && e.text.contains("(line 8, "), "{e:?}");
    assert!(w.has("cost", "post = 4;\n").await);
}

#[tokio::test]
async fn an_edit_of_an_older_version_is_put_together_too() {
    let (mut w, morgan, ada) = two(FILE).await;
    let base = w.envs.cb.ns_hash_of("main").await.unwrap();
    w.save(&ada, "app.shd", &FILE.replace("each = 3", "each = 30")).await;
    let from = |text: String| (text, Options { base: Some(&base), ..to("main") });
    let (text, o) = from("fn cost(n: Int): Int {\n  let each = 3;\n  let post = 40;\n  n * each + post\n}\n".into());
    assert_eq!(names(&w.try_save(&morgan, "part.shd", &text, o).await.unwrap().joined), ["cost"]);
    assert!(w.has("cost", "What it costs.\nfn cost(n: Int): Int {\n  let each = 30;\n  let post = 40;\n").await);
    // It is not known which docs its author has seen.
    w.save(&ada, "docs.shd", "/// Hers.\nfn cost(n: Int): Int {\n  let each = 30;\n  let post = 40;\n  n * each + post\n}\n").await;
    let (text, o) = from(FILE.replace("post = 4", "post = 41"));
    let e = w.try_save(&morgan, "other.shd", &text, o).await.err().expect("it is refused");
    assert_eq!(conflicts(&e), ["cost"]);
}
