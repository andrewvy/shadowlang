//! `shadow branch rm` and `shadow branch restore`, and what else says that a branch was deleted.

use crate::edit_files::{fails, ok, run_in};
use crate::switch::{answer, project, read, write};
use serde_json::{Value, json};
use std::path::Path;

const APP: &str = "fn hello(): Text {
  \"Hello\"
}
";

fn code(name: &str) -> String {
    format!("fn {name}(): Int {{\n  1\n}}\n")
}

/// What it printed, with `V` for a version and `T` for how long ago that was.
fn said(work: &Path, args: &[&str]) -> Vec<String> {
    let version = regex::Regex::new("[a-z]+-[a-z]+ [0-9a-f]{6}").unwrap();
    let ago = regex::Regex::new("just now|[0-9]+ min ago").unwrap();
    ok(work, args).lines().map(|l| ago.replace_all(&version.replace_all(l, "V"), "T").into_owned()).collect()
}

/// A branch with a file of its own, one change for each name. The folder is on main afterwards.
fn branch(w: &Path, name: &str, names: &[&str]) {
    ok(w, &["switch", name, "--new"]);
    for n in names {
        write(w, &format!("{n}.shd"), &code(n));
        ok(w, &["save", "--intent", &format!("Add {n}")]);
    }
    ok(w, &["switch", "main"]);
}

#[test]
fn a_branch_is_deleted_and_brought_back() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["env", "create", "dev"]);
    branch(w, "cart", &["count", "total"]);
    // Something nobody saved waits for the branch.
    ok(w, &["switch", "cart"]);
    write(w, "tax.shd", &code("tax"));
    ok(w, &["promote"]);
    ok(w, &["switch", "main"]);

    assert_eq!(
        said(w, &["branch", "rm", "cart"]),
        [
            "✓ Deleted cart, with 2 changes that main doesn't have:",
            "  - Add total",
            "  - Add count",
            "  dev serves it, and nothing changes there",
            "  ! tax isn't saved to cart, and comes back with it",
            "  shadow branch restore cart brings it back"
        ]
    );
    assert_eq!(said(w, &["branches"]), ["main  V  Start"]);
    let dev = &answer(w, &["env", "ls"])[0];
    assert_eq!((&dev["branch"], &dev["branchDeleted"], &dev["ahead"]), (&json!("cart"), &json!(true), &json!(2)));
    assert_eq!(said(w, &["env", "ls"]), ["dev  V  cart (deleted), 2 ahead  Add total"]);
    assert!(said(w, &["log"])[0].contains("cart (deleted), 2 ahead"));

    let e = fails(w, &["merge", "cart"]);
    assert!(e.contains("no branch named 'cart'") && e.contains("help: you deleted it ") && e.contains("`shadow branch restore cart` brings it back"), "{e}");
    assert_eq!(said(w, &["branch", "restore"]), ["cart  V  deleted T by you  Add total"]);
    assert_eq!(said(w, &["branch", "restore", "cart"]), ["✓ cart is back, at V", "  shadow switch cart goes to it"]);
    ok(w, &["switch", "cart"]);
    assert_eq!((read(w, "tax.shd"), read(w, "count.shd")), (code("tax"), code("count")));
    assert_eq!(said(w, &["branch", "restore"]), ["No branch was deleted"]);
}

#[test]
fn the_merged_ones_go_together() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    for name in ["cart", "tax", "loud"] {
        branch(w, name, &[&format!("{name}.it")]);
    }
    for name in ["cart", "tax"] {
        ok(w, &["merge", name]);
    }
    branch(w, "new", &[]);
    let short = |lines: Vec<String>| lines.iter().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
    let listed = short(said(w, &["branches"]));
    let new = "new V main has all of it Merge tax: Add tax.it";
    assert_eq!(listed[1..], [new, "loud V 1 ahead, 2 behind Add loud.it", "merged: tax, cart", "shadow branch rm --merged deletes them"]);
    let all = short(said(w, &["branches", "--all"]));
    assert_eq!(all[2..4], ["loud V 1 ahead, 2 behind Add loud.it", "tax V main has all of it Add tax.it"], "{all:?}");
    assert_eq!(all.len(), 5);

    // The one that the folder is on stays, and is said.
    ok(w, &["switch", "cart"]);
    assert_eq!(said(w, &["branch", "rm", "--merged"]), ["✓ Deleted tax, main has all of it", "  ! cart stays: this folder is on it"]);
    ok(w, &["switch", "main"]);
    let did = answer(w, &["branch", "rm", "--merged"]);
    assert_eq!((&did["deleted"][0]["branch"], &did["deleted"][0]["lost"], &did["kept"]), (&json!("cart"), &json!([]), &json!([])));
    assert_eq!(said(w, &["branch", "rm", "--merged"]), ["Nothing to delete: no branch is merged"]);
    let left: Vec<Value> = answer(w, &["branches"]).as_array().unwrap().iter().map(|b| json!([b["branch"], b["merged"]])).collect();
    assert_eq!(left, [json!(["main", false]), json!(["new", false]), json!(["loud", false])]);
}

#[test]
fn a_folder_whose_branch_was_deleted_says_so() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    branch(w, "cart", &["count"]);
    ok(w, &["switch", "cart"]);
    // Somebody else deletes it from another folder of the same project.
    let config = std::fs::read_to_string(w.join(".shadow/config.json")).unwrap();
    std::fs::write(w.join(".shadow/config.json"), config.replace("\"cart\"", "\"main\"")).unwrap();
    ok(w, &["branch", "rm", "cart", "--as", "human:morgan"]);
    std::fs::write(w.join(".shadow/config.json"), config).unwrap();

    for args in [&["save"][..], &["ls"], &["test"], &["log"], &["dev"], &["switch", "more"]] {
        let e = fails(w, args);
        assert!(e.contains("this folder is on `cart`, which morgan deleted "), "{args:?}: {e}");
        assert!(e.contains("`shadow switch main` goes to main") && e.contains("`shadow branch restore cart` brings it back"), "{args:?}: {e}");
    }
    ok(w, &["switch", "main"]);
    // A new one with its name is another one.
    let made = said(w, &["switch", "cart"]);
    assert_eq!(
        made,
        [
            "✓ Made cart from main, at V",
            "  Another cart was deleted T: shadow branch restore cart cart-2 brings it back",
            "  shadow request open offers what you save on it to main"
        ]
    );
    assert!(fails(w, &["branch", "restore", "cart"]).contains("there is a branch `cart` again"));
    assert_eq!(said(w, &["branch", "restore", "cart", "cart-2"]), ["✓ cart is back as cart-2, at V", "  shadow switch cart-2 goes to it"]);
}

#[test]
fn what_cant_be_deleted_says_why() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    branch(w, "cart", &["count"]);
    ok(w, &["request", "open", "cart"]);
    branch(w, "idea", &["idea"]);
    for (args, why, help) in [
        (&["branch", "rm"][..], "name the branches to delete", "`shadow branch rm --merged` deletes all that main has everything of"),
        (&["branch", "rm", "cart", "--merged"], "name branches, or say `--merged`", "`shadow branch rm louder` deletes one"),
        (&["branch", "rm", "main"], "`main` can't be deleted: every project has it", ""),
        (&["branch", "rm", "card"], "there is no branch `card`", "a branch with a similar name is there: `cart`"),
        (&["branch", "rm", "cart"], "request #1 still offers cart: Add count", "`shadow request close 1` takes the offer back"),
        (&["branch", "cart"], "there is no `shadow branch cart`", "`shadow switch cart` goes to that branch, or makes it"),
        (&["branch", "-d", "cart"], "`shadow branch` has no flag `-d`", "`shadow branch rm <branch>` deletes one"),
        (&["branch", "restore", "idea"], "`idea` isn't deleted", "`shadow switch idea` goes to it"),
        (&["branch", "restore", "nope"], "no branch `nope` was deleted", "`shadow branch restore` lists those that were"),
        (&["branch", "restore", "idea", "a b"], "a branch can't be called `a b`", "`a-b`"),
    ] {
        let e = fails(w, args);
        assert!(e.contains(why) && e.contains(help), "{args:?}: {e}");
    }
    ok(w, &["switch", "idea"]);
    assert!(fails(w, &["branch", "rm", "idea"]).contains("this folder is on idea"));
    ok(w, &["switch", "main"]);

    // Of several, those that can go do.
    let o = run_in(w, "", &["branch", "rm", "cart", "idea"]);
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(o.status.code(), Some(1), "{text}");
    assert!(
        text.starts_with("✓ Deleted idea, with 1 change that main doesn't have:")
            && text.ends_with("  ! cart stays: request #1 still offers cart: Add count\n"),
        "{text}"
    );
}
