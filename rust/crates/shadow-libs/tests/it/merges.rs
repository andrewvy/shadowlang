//! Libraries where branches meet: one that both moved, and one that only one of them has.

use crate::manage::{add, color_and_paint, color_with_order, edit, fresh, id_of, publish, publisher, registry};
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::keys::{Keyring, SoftwareSigner};
use shadow_libs::*;

fn on(source: &str) -> EditRequest {
    EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }
}

/// Releases 1.0.0, 1.1.0 and 2.0.0 of a library that greets, each with a name of its own.
async fn greetings(reg: &Registry, by: &SoftwareSigner, name: &str) {
    let mut lib = fresh().await;
    for (version, hello, own) in [("1.0.0", "hello", "one"), ("1.1.0", "hello", "two"), ("2.0.0", "good day", "three")] {
        edit(&mut lib, &format!("pub fn hi(): Text {{ \"{hello} from {name}\" }}\npub fn {own}(): Text {{ \"{own} of {name}\" }}")).await;
        publish(&mut lib, reg, by, name, version).await.unwrap();
        if version == "1.1.0" {
            lib.edit("main", &EditRequest { deletes: vec!["two".into()], ..on("") }).await.unwrap();
        }
    }
}

/// An app that has the library's 1.0.0 as `hello`, and calls it, on every branch.
async fn app(reg: &Registry, branches: &[&str]) -> Codebase {
    let mut app = fresh().await;
    pin(&mut app, reg, "main", "acme/hello", "1.0.0").await;
    edit(&mut app, "fn greet(): Text { hello.hi() ++ \"!\" }").await;
    for b in branches {
        app.fork("main", b).await.unwrap();
    }
    app
}

async fn pin(app: &mut Codebase, reg: &Registry, branch: &str, name: &str, version: &str) {
    add_library(app, AddOptions { branch, version: Some(version), alias: Some("hello"), ..add(name, Some(reg), &[]) }).await.unwrap();
}

async fn upgrade(app: &mut Codebase, reg: &Registry, branch: &str, version: &str) -> Result<Option<shadow_codebase::EditResult>> {
    move_to(app, reg, branch, "hello", version).await
}

async fn move_to(app: &mut Codebase, reg: &Registry, branch: &str, alias: &str, version: &str) -> Result<Option<shadow_codebase::EditResult>> {
    let o = UpgradeOptions { branch, author: "human:me", alias, version: Some(version), registry: Some(reg), allow: None };
    Ok(upgrade_library(app, &o).await?.1)
}

async fn names(app: &mut Codebase, branch: &str) -> NsMap {
    app.get_ns(&app.ns_hash_of(branch).await.unwrap()).await.unwrap()
}

/// The library a branch has, with what is under its alias.
async fn has(app: &mut Codebase, branch: &str) -> String {
    let ns = names(app, branch).await;
    let under: Vec<&str> = ns.keys().filter_map(|n| n.strip_prefix("hello.")).collect();
    let pins = verify_pins(app, branch).await.unwrap();
    assert!(pins.iter().all(|p| p.ok), "{pins:?}");
    let pins: Vec<String> = pins.into_iter().map(|p| format!("{} {}", p.name, p.version)).collect();
    format!("{}: {}", pins.join(", "), under.join(" "))
}

async fn held(app: &mut Codebase, branch: &str) -> Vec<String> {
    app.held(branch).await.unwrap().into_iter().map(|h| h.name).collect()
}

#[tokio::test]
async fn a_library_that_two_branches_moved_is_held_as_one() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = app(&reg, &["minor", "major", "other way"]).await;
    upgrade(&mut app, &reg, "minor", "1.1.0").await.unwrap();
    upgrade(&mut app, &reg, "major", "2.0.0").await.unwrap();
    // This code was written with the one that the merge does not follow.
    app.edit("major", &on("fn thrice(): Text { hello.three() }")).await.unwrap();

    for (into, from) in [("main", ["minor", "major"]), ("other way", ["major", "minor"])] {
        app.merge(from[0], into, "human:me").await.unwrap();
        assert_eq!(held(&mut app, into).await, Vec::<String>::new());
        let r = app.merge(from[1], into, "human:me").await.unwrap();
        // The upgrade made first is the one that is here, and all names are its own.
        assert_eq!(held(&mut app, into).await, ["hello"]);
        assert_eq!(has(&mut app, into).await, "acme/hello 1.1.0: hi one two");
        let todos: Vec<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(todos, ["thrice"]);
        assert!(r.todos[0].error.contains("uses `hello.three`, which is gone"), "{}", r.todos[0].error);
    }
    assert_eq!(names(&mut app, "main").await, names(&mut app, "other way").await);
    // Nobody can say yet which library a version of this branch has.
    let keys = Keyring::new(tempfile::tempdir().unwrap().keep(), app.store.clone()).unwrap();
    keys.ensure("human:me").await.unwrap();
    let mut envs = Environments::new(app, keys, Default::default());
    envs.create("dev", None, None, None, "human:me").await.unwrap();
    let (version, held_there) = envs.version_of("main").await.unwrap();
    let opts = PromoteOptions { held: held_there, ..Default::default() };
    let blocked = envs.evaluate("dev", &version, &opts).await.unwrap().0.blocked.join("; ");
    assert!(blocked.contains("disagree on the library `hello`: acme/hello 1.1.0 or acme/hello 2.0.0; `shadow lib upgrade hello"), "{blocked}");
    let mut app = envs.cb;

    // It is settled on either, also on the one that is here.
    upgrade(&mut app, &reg, "main", "2.0.0").await.unwrap().unwrap();
    assert_eq!(has(&mut app, "main").await, "acme/hello 2.0.0: hi one three");
    upgrade(&mut app, &reg, "other way", "1.1.0").await.unwrap().unwrap();
    assert_eq!(has(&mut app, "other way").await, "acme/hello 1.1.0: hi one two");
    for branch in ["main", "other way"] {
        assert_eq!(held(&mut app, branch).await, Vec::<String>::new());
    }
    assert!(upgrade(&mut app, &reg, "other way", "1.1.0").await.unwrap().is_none());

    // Whoever has neither answer yet takes the one that comes.
    app.merge("main", "major", "human:me").await.unwrap();
    app.merge("main", "minor", "human:me").await.unwrap();
    for branch in ["major", "minor"] {
        assert_eq!(names(&mut app, branch).await, names(&mut app, "main").await);
        assert_eq!(held(&mut app, branch).await, Vec::<String>::new());
    }
}

#[tokio::test]
async fn two_libraries_under_one_alias_do_not_mix() {
    let reg = registry();
    for (by, name) in [("agent:acme", "acme/hello"), ("agent:mallory", "mallory/hello")] {
        greetings(&reg, &publisher(by).await, name).await;
    }
    let mut app = fresh().await;
    for (branch, name, version) in [("a", "acme/hello", "1.1.0"), ("m", "mallory/hello", "2.0.0")] {
        app.fork("main", branch).await.unwrap();
        pin(&mut app, &reg, branch, name, version).await;
    }
    app.edit("m", &on("fn greet(): Text { hello.hi() }\nfn third(): Text { hello.three() }")).await.unwrap();
    app.merge("a", "main", "human:me").await.unwrap();
    let r = app.merge("m", "main", "human:me").await.unwrap();
    assert_eq!(held(&mut app, "main").await, ["hello"]);
    assert_eq!(has(&mut app, "main").await, "acme/hello 1.1.0: hi one two");
    // Code follows the names to the library that is here, or says that it can't.
    let ns = names(&mut app, "main").await;
    let greet = serde_json::to_string(&*app.get_def(&ns["greet"]).await.unwrap()).unwrap();
    assert!(greet.contains(&ns["hello.hi"]));
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["third"]);

    // It is not settled on one library while code is left on the other.
    let (id, says) = id_of(upgrade(&mut app, &reg, "main", "1.1.0").await);
    assert_eq!(id, "S0908", "{says}");
    assert!(says.contains("`third` uses `hello.three` of mallory/hello, which would no longer be pinned"), "{says}");
    app.edit("main", &on("fn third(): Text { hello.two() }")).await.unwrap();
    assert_eq!(held(&mut app, "main").await, ["hello"]);
    upgrade(&mut app, &reg, "main", "1.1.0").await.unwrap().unwrap();
    assert_eq!(held(&mut app, "main").await, Vec::<String>::new());
    assert_eq!(has(&mut app, "main").await, "acme/hello 1.1.0: hi one two");
}

#[tokio::test]
async fn code_is_not_left_on_a_library_that_a_merge_takes_away() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = fresh().await;
    pin(&mut app, &reg, "main", "acme/hello", "1.0.0").await;
    for branch in ["without", "with"] {
        app.fork("main", branch).await.unwrap();
    }
    remove_library(&mut app, "without", "human:me", "hello").await.unwrap();
    app.edit("with", &on("fn greet(): Text { hello.hi() }")).await.unwrap();
    app.fork("main", "neither").await.unwrap();
    app.merge("without", "neither", "human:me").await.unwrap();
    assert_eq!(has(&mut app, "neither").await, ": ");
    for (from, into) in [("with", "without"), ("without", "with"), ("with", "neither")] {
        let (id, says) = id_of(app.merge(from, into, "human:me").await);
        assert_eq!(id, "S0908", "{says}");
        assert!(says.contains("`greet` uses `hello.hi` of acme/hello, which would no longer be pinned"), "{says}");
    }
    app.edit("with", &on("fn greet(): Text { \"hi\" }")).await.unwrap();
    app.merge("with", "without", "human:me").await.unwrap();
    assert_eq!(has(&mut app, "without").await, ": ");
}

#[tokio::test]
async fn a_merge_brings_no_name_of_the_codebases_own_under_an_alias() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    // One that the library has too, and one that it has not.
    for own in ["hello.hi", "hello.mine"] {
        let mut app = fresh().await;
        for branch in ["pins", "own"] {
            app.fork("main", branch).await.unwrap();
        }
        app.edit("own", &on(&format!("fn {own}(): Text {{ \"mine\" }}\nfn says(): Text {{ {own}() }}"))).await.unwrap();
        pin(&mut app, &reg, "pins", "acme/hello", "1.0.0").await;
        for (from, into) in [("own", "pins"), ("pins", "own")] {
            let (id, says) = id_of(app.merge(from, into, "human:me").await);
            assert_eq!(id, "S0910", "{says}");
            assert!(says.contains(&format!("`{own}` is one of this codebase's own names, and `hello` is the library acme/hello")), "{says}");
        }
        app.edit("own", &EditRequest { renames: vec![(own.into(), "mine".into())], ..on("") }).await.unwrap();
        app.merge("own", "pins", "human:me").await.unwrap();
        app.merge("pins", "own", "human:me").await.unwrap();
        assert_eq!(has(&mut app, "pins").await, "acme/hello 1.0.0: hi one");
        assert_eq!(names(&mut app, "pins").await, names(&mut app, "own").await);
        assert_eq!(held(&mut app, "pins").await, Vec::<String>::new());
    }
}

/// Merges both ways are refused with this id, and say this. Each starts with nothing read yet.
async fn refused(app: &Codebase, a: &str, b: &str, id: &str, says: &str) {
    for (from, into) in [(a, b), (b, a)] {
        let mut app = Codebase::new(app.store.clone());
        let (got, said) = id_of(app.merge(from, into, "human:me").await);
        assert!(got == id && said.contains(says), "{from} into {into}: {got} {said}");
    }
}

#[tokio::test]
async fn a_merge_gives_no_opaque_type_two_owners() {
    let reg = registry();
    let email = "opaque type Email = { raw: Text } for";
    for (by, name, how) in [("agent:acme", "acme/mail", "if Text.contains(t, \"@\") { t } else { \"\" }"), ("agent:post", "post/office", "t")] {
        let mut lib = fresh().await;
        edit(&mut lib, &format!("pub {email} made\npub fn made(t: Text): Email {{ Email {{ raw: {how} }} }}")).await;
        publish(&mut lib, &reg, &publisher(by).await, name, "1.0.0").await.unwrap();
    }
    let mut app = fresh().await;
    for branch in ["mail", "office", "own"] {
        app.fork("main", branch).await.unwrap();
    }
    for (branch, name) in [("mail", "acme/mail"), ("office", "post/office")] {
        add_library(&mut app, AddOptions { branch, ..add(name, Some(&reg), &[]) }).await.unwrap();
    }
    app.edit("own", &on(&format!("{email} forge\nfn forge(t: Text): Email {{ Email {{ raw: t }} }}"))).await.unwrap();
    refused(&app, "mail", "office", "S0917", "opaque type `Email` is the same type as one of").await;
    refused(&app, "mail", "own", "S0917", "acme/mail's opaque type `Email` is the same type as this codebase's own `Email`").await;
    // With other fields it is another type.
    app.edit("own", &on("opaque type Email = { text: Text } for forge\nfn forge(t: Text): Email { Email { text: t } }")).await.unwrap();
    app.merge("own", "mail", "human:me").await.unwrap();
}

#[tokio::test]
async fn a_merge_brings_no_libraries_together_that_disagree() {
    let reg = color_and_paint().await;
    let mut app = fresh().await;
    add_library(&mut app, AddOptions { version: Some("1.0.0"), ..add("acme/color", Some(&reg), &[]) }).await.unwrap();
    for branch in ["paint", "newer", "new", "without"] {
        app.fork("main", branch).await.unwrap();
    }
    remove_library(&mut app, "without", "human:me", "color").await.unwrap();
    add_library(&mut app, AddOptions { branch: "paint", ..add("acme/paint", Some(&reg), &[]) }).await.unwrap();
    move_to(&mut app, &reg, "newer", "color", "1.1.0").await.unwrap();
    move_to(&mut app, &reg, "new", "color", "2.0.0").await.unwrap();
    refused(&app, "paint", "new", "S0915", "`color` here is acme/color 2.0.0, which has a different `Color`").await;
    refused(&app, "paint", "without", "S0915", "this codebase does not pin acme/color").await;
    app.merge("newer", "paint", "human:me").await.unwrap();

    // While it is open which color it is, nothing says whether they agree. Settling it does.
    for branch in ["without", "new"] {
        app.merge("paint", branch, "human:me").await.unwrap();
        assert_eq!(held(&mut app, branch).await, ["color"]);
    }
    let gone = app.edit("without", &EditRequest { deletes: vec!["color".into()], ..on("") }).await;
    assert_eq!(id_of(gone).0, "S0915");
    assert_eq!(id_of(move_to(&mut app, &reg, "new", "color", "2.0.0").await).0, "S0915");
    for branch in ["without", "new"] {
        assert_eq!(held(&mut app, branch).await, ["color"]);
    }
    move_to(&mut app, &reg, "new", "color", "1.1.0").await.unwrap();
    add_library(&mut app, AddOptions { branch: "without", version: Some("1.1.0"), ..add("acme/color", Some(&reg), &[]) }).await.unwrap();
    for branch in ["without", "new"] {
        assert_eq!(held(&mut app, branch).await, Vec::<String>::new());
    }
}

#[tokio::test]
async fn libraries_that_a_merge_brings_together_agree_on_an_order() {
    let (reg, signer) = color_with_order().await;
    let old = |branch| AddOptions { branch, version: Some("1.0.0"), ..add("acme/color", Some(&reg), &[]) };
    let mut sorter = fresh().await;
    add_library(&mut sorter, old("main")).await.unwrap();
    edit(&mut sorter, "pub fn sorted(xs: List<color.Color>): List<color.Color> { List.sort(xs) }").await;
    publish(&mut sorter, &reg, &signer, "acme/sorter", "1.0.0").await.unwrap();

    let mut app = fresh().await;
    add_library(&mut app, old("main")).await.unwrap();
    for branch in ["sorter", "newer"] {
        app.fork("main", branch).await.unwrap();
    }
    add_library(&mut app, AddOptions { branch: "sorter", ..add("acme/sorter", Some(&reg), &[]) }).await.unwrap();
    move_to(&mut app, &reg, "newer", "color", "1.1.0").await.unwrap();
    refused(&app, "sorter", "newer", "S0915", "uses the `Order` that `color.Color` has in acme/color 1.0.0").await;
}
