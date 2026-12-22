//! `shadow guide` answers from the language's guide a topic at a time, and `shadow doc` turns to
//! it for what has no definition to show.

use std::path::Path;
use std::process::Command;

fn shadow(work: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output();
    let o = o.unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn the_guide_answers_by_topic() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    // It needs no workspace.
    let (ok, all) = shadow(work, &["guide"]);
    assert!(ok && all.contains("Changing the row type"), "{all}");
    let (ok, one) = shadow(work, &["guide", "change", "a", "row", "type"]);
    assert!(ok && one.contains("**Changing the row type.**") && one.len() < 12_000, "{one}");
    let (ok, none) = shadow(work, &["guide", "zebras"]);
    assert!(!ok && none.contains("`shadow guide` lists its topics"), "{none}");

    assert!(shadow(work, &["init"]).0);
    let (ok, doc) = shadow(work, &["doc", "origin"]);
    assert!(ok && doc.starts_with("From the guide") && doc.contains("origin Stripe"), "{doc}");
    // What is built in has a page, which says where the guide has more.
    let (ok, doc) = shadow(work, &["doc", "FormBody"]);
    assert!(ok && doc.starts_with("type FormBody<a> = {") && doc.ends_with("More in the guide: shadow guide FormBody\n"), "{doc}");
    assert!(shadow(work, &["guide", "FormBody"]).1.contains("Reading JSON bodies"));
    // A definition's own docs come first, and a name nobody has is still an error.
    assert!(shadow(work, &["doc", "std.List.take"]).1.starts_with("std.List.take"));
    let (ok, typo) = shadow(work, &["doc", "Lisst.take"]);
    assert!(!ok && typo.contains("S0504"), "{typo}");
}
