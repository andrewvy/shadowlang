//! Libraries where branches meet: one that both moved, and one that only one of them has.

use crate::manage::{add, color_and_paint, color_with_order, edit, fresh, id_of, publish, publisher, registry};
use shadow_codebase::{Answer, Codebase, Conflict, DocEntry, DocMap, DocObj, DocPart, EditRequest, EditResult, NsMap, Say};
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::keys::{Keyring, SoftwareSigner};
use shadow_deploy::requests::{self, Opening};
use shadow_lang::both::Part;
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

/// What somebody has to decide before main can have what `feature` has, and settling that.
async fn asked(app: &mut Codebase) -> Vec<Conflict> {
    let (ptr, _) = app.get_branch("feature").await.unwrap().unwrap();
    let heads = app.branch_heads(&ptr).await.unwrap();
    app.conflicts("main", &heads).await.unwrap()
}

async fn decide(app: &mut Codebase, say: Say) -> Result<EditResult> {
    let answers: Vec<Answer> = asked(app).await.iter().map(|c| Answer { name: c.name.clone(), seen: c.seen.clone(), says: vec![say.clone()] }).collect();
    let (ptr, _) = app.get_branch("feature").await.unwrap().unwrap();
    let heads = app.branch_heads(&ptr).await.unwrap();
    app.settle_conflicts(["feature", "main"], &heads, &answers, "human:me").await
}

#[tokio::test]
async fn somebody_says_which_version_of_a_library_it_is() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let versions = ["acme/hello 1.1.0\n", "acme/hello 2.0.0\n"];
    for (side, is, todos) in [(0, "acme/hello 1.1.0: hi one two", vec!["thrice"]), (1, "acme/hello 2.0.0: hi one three", vec![])] {
        let mut app = app(&reg, &["feature"]).await;
        upgrade(&mut app, &reg, "main", "1.1.0").await.unwrap();
        upgrade(&mut app, &reg, "feature", "2.0.0").await.unwrap();
        app.edit("feature", &on("fn thrice(): Text { hello.three() }")).await.unwrap();
        let asks = asked(&mut app).await;
        let [c] = &asks[..] else { panic!("{asks:#?}") };
        assert_eq!((c.name.as_str(), c.library), ("hello", true));
        assert_eq!(c.parts, [Part::Either { was: "acme/hello 1.0.0\n".into(), ways: versions.map(String::from).into() }]);
        let e = decide(&mut app, Say::Text("fn hello(): Int { 1 }".into())).await.unwrap_err();
        assert_eq!(e.message(), "`hello` is a library: take one of its versions");

        let r = decide(&mut app, Say::Side(side)).await.unwrap();
        assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), todos);
        assert_eq!(asked(&mut app).await, []);
        assert_eq!((held(&mut app, "feature").await, has(&mut app, "feature").await), (vec![], is.to_string()));
        assert_eq!(app.changes("feature", 1).await.unwrap().changes[0].intent, "Resolve the conflict in hello");
        app.merge("feature", "main", "human:me").await.unwrap();
        assert_eq!((held(&mut app, "main").await, has(&mut app, "main").await), (vec![], is.to_string()));
        assert_eq!(names(&mut app, "main").await, names(&mut app, "feature").await);
    }
}

#[tokio::test]
async fn a_library_that_one_side_took_away() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    for (side, is) in [(0, ": "), (1, "acme/hello 2.0.0: hi one three")] {
        let mut app = fresh().await;
        pin(&mut app, &reg, "main", "acme/hello", "1.0.0").await;
        app.fork("main", "feature").await.unwrap();
        remove_library(&mut app, "main", "human:me", "hello").await.unwrap();
        upgrade(&mut app, &reg, "feature", "2.0.0").await.unwrap();
        let asks = asked(&mut app).await;
        assert_eq!(
            asks.iter().map(|c| c.parts.clone()).collect::<Vec<_>>(),
            [[Part::Either { was: "acme/hello 1.0.0\n".into(), ways: vec![String::new(), "acme/hello 2.0.0\n".into()] }]]
        );
        decide(&mut app, Say::Side(side)).await.unwrap();
        app.merge("feature", "main", "human:me").await.unwrap();
        for branch in ["feature", "main"] {
            assert_eq!((held(&mut app, branch).await, has(&mut app, branch).await), (vec![], is.to_string()));
        }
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

/// A library goes by another alias on one branch, while another writes code with the one it had.
#[tokio::test]
async fn code_follows_a_library_to_its_new_alias() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = app(&reg, &["work"]).await;
    app.edit("work", &on("fn twice(): Text { hello.hi() ++ hello.hi() }")).await.unwrap();
    add_library(&mut app, AddOptions { version: Some("1.0.0"), alias: Some("hey"), ..add("acme/hello", Some(&reg), &[]) }).await.unwrap();
    edit(&mut app, "fn greet(): Text { hey.hi() ++ \"!\" }").await;
    remove_library(&mut app, "main", "agent:test", "hello").await.unwrap();
    for (from, into) in [("work", "main"), ("main", "work")] {
        let r = app.merge(from, into, "human:me").await.unwrap();
        assert!(r.todos.is_empty(), "{:?}", r.todos);
        let ns = names(&mut app, into).await;
        assert!(app.view(&ns, "twice").await.unwrap().contains("hey.hi() ++ hey.hi()"));
    }
    assert_eq!(names(&mut app, "main").await, names(&mut app, "work").await);
}

/// Code that is left on what a new release no longer has doesn't follow a function of the
/// codebase's own that is the same.
#[tokio::test]
async fn code_left_on_an_older_release_follows_nothing_else() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = app(&reg, &[]).await;
    upgrade(&mut app, &reg, "main", "1.1.0").await.unwrap();
    edit(&mut app, "fn mine(): Text { \"two of acme/hello\" }\nfn both(): Text { hello.two() ++ mine() }").await;
    let r = upgrade(&mut app, &reg, "main", "2.0.0").await.unwrap().unwrap();
    let [t] = &r.todos[..] else { panic!("{:?}", r.todos) };
    assert!(t.name == "both" && t.error.starts_with("uses `hello.two`, which the new release no longer exports"), "{}", t.error);
    let before = names(&mut app, "main").await;
    let r = edit(&mut app, "fn mine(): Text { \"mine\" }").await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let after = names(&mut app, "main").await;
    let two = shadow_core::short_hash(&before["mine"]);
    assert_eq!(app.view(&after, "both").await.unwrap(), format!("fn both(): Text {{\n  {two}() ++ mine()\n}}"));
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

/// The change that an operation made on a branch.
async fn made(app: &mut Codebase, r: &shadow_codebase::EditResult) -> String {
    app.change_id(r.patch.as_deref().unwrap()).await.unwrap()
}

/// The branch's changes, applied from nothing, give the names it has.
async fn adds_up(app: &mut Codebase, branch: &str) {
    let (ptr, _) = app.get_branch(branch).await.unwrap().unwrap();
    let heads = app.branch_heads(&ptr).await.unwrap();
    assert_eq!(app.materialize(&heads).await.unwrap(), names(app, branch).await, "{branch}");
}

async fn back_out(app: &mut Codebase, change: &str, branch: &str, with_dependents: bool) {
    app.back_out(change, branch, with_dependents, "human:me").await.unwrap_or_else(|e| panic!("{}", e.message()));
    adds_up(app, branch).await;
}

#[tokio::test]
async fn an_upgrade_is_backed_out_with_all_its_names() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = app(&reg, &[]).await;
    let before = names(&mut app, "main").await;
    let up = upgrade(&mut app, &reg, "main", "2.0.0").await.unwrap().unwrap();
    let up = made(&mut app, &up).await;
    app.fork("main", "older").await.unwrap();
    back_out(&mut app, &up, "main", false).await;
    assert_eq!(names(&mut app, "main").await, before);
    // A branch that has the upgrade doesn't bring it back, and loses it with this one.
    app.edit("older", &on("fn loud(): Text { greet() ++ \"!\" }")).await.unwrap();
    for (from, into) in [("older", "main"), ("main", "older")] {
        app.merge(from, into, "human:me").await.unwrap();
        adds_up(&mut app, into).await;
        assert_eq!(has(&mut app, into).await, "acme/hello 1.0.0: hi one", "{into}");
    }

    // What only the later release has goes, and so does the code that calls it.
    app.pick(&up, "main", "human:me").await.unwrap();
    assert_eq!(has(&mut app, "main").await, "acme/hello 2.0.0: hi one three");
    let r = app.edit("main", &on("fn thrice(): Text { hello.three() }")).await.unwrap();
    let thrice = shadow_core::short_hash(&made(&mut app, &r).await);
    let e = app.back_out(&up, "main", false, "human:me").await.unwrap_err();
    assert!(e.message().ends_with(&format!("1 change on 'main' builds on it: {thrice} test")), "{}", e.message());
    back_out(&mut app, &up, "main", true).await;
    assert_eq!(has(&mut app, "main").await, "acme/hello 1.0.0: hi one");
    assert!(!names(&mut app, "main").await.contains_key("thrice"));
}

#[tokio::test]
async fn backing_out_one_of_two_upgrades_leaves_the_other() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = app(&reg, &["minor", "major"]).await;
    let mut ups = vec![];
    for (branch, version) in [("minor", "1.1.0"), ("major", "2.0.0")] {
        let r = upgrade(&mut app, &reg, branch, version).await.unwrap().unwrap();
        ups.push(made(&mut app, &r).await);
        app.merge(branch, "main", "human:me").await.unwrap();
    }
    assert_eq!(held(&mut app, "main").await, ["hello"]);
    for (i, left) in ["acme/hello 2.0.0: hi one three", "acme/hello 1.1.0: hi one two"].into_iter().enumerate() {
        let on = format!("without {i}");
        app.fork("main", &on).await.unwrap();
        back_out(&mut app, &ups[i], &on, false).await;
        assert_eq!(held(&mut app, &on).await, Vec::<String>::new());
        assert_eq!(has(&mut app, &on).await, left);
        // One that was in between takes that over.
        app.merge("main", &on, "human:me").await.unwrap();
        assert_eq!(has(&mut app, &on).await, left);
        app.fork("main", &format!("into {i}")).await.unwrap();
        app.merge(&on, &format!("into {i}"), "human:me").await.unwrap();
        assert_eq!(names(&mut app, &format!("into {i}")).await, names(&mut app, &on).await);
    }
    // Settled on one of them, that is not taken back to both.
    let r = upgrade(&mut app, &reg, "main", "2.0.0").await.unwrap().unwrap();
    let settled = made(&mut app, &r).await;
    let e = app.back_out(&settled, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.message(), "without what is to be backed out, `hello` is changed two ways again");
    assert!(e.help[0].message.starts_with("acme/hello 1.1.0 or acme/hello 2.0.0; `shadow lib upgrade hello"), "{}", e.help[0].message);
}

#[tokio::test]
async fn a_library_comes_and_goes_with_the_change_that_pinned_it() {
    let reg = registry();
    greetings(&reg, &publisher("agent:acme").await, "acme/hello").await;
    let mut app = fresh().await;
    app.edit("main", &on("fn hi(): Text { \"hi\" }")).await.unwrap();
    let before = names(&mut app, "main").await;
    pin(&mut app, &reg, "main", "acme/hello", "1.0.0").await;
    let pinned = app.changes("main", 1).await.unwrap().changes.remove(0).id;
    app.edit("main", &on("fn greet(): Text { hello.hi() }")).await.unwrap();
    let with = names(&mut app, "main").await;
    let e = app.back_out(&pinned, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.code, "dependents");
    back_out(&mut app, &pinned, "main", true).await;
    assert_eq!(names(&mut app, "main").await, before);
    let out = app.changes("main", 1).await.unwrap().changes.remove(0).id;
    back_out(&mut app, &out, "main", false).await;
    assert_eq!(names(&mut app, "main").await, with);

    // One that was removed comes back, unless its names are taken.
    app.edit("main", &on("fn greet(): Text { hi() }")).await.unwrap();
    let r = remove_library(&mut app, "main", "human:me", "hello").await.unwrap();
    let removed = made(&mut app, &r).await;
    app.fork("main", "taken").await.unwrap();
    app.edit("taken", &on("fn hello.mine(): Text { \"mine\" }")).await.unwrap();
    let (id, says) = id_of(app.back_out(&removed, "taken", false, "human:me").await);
    assert_eq!(id, "S0910", "{says}");
    back_out(&mut app, &removed, "main", false).await;
    assert_eq!(has(&mut app, "main").await, "acme/hello 1.0.0: hi one");
}

/// What a library's functions do, its release says. A review leaves its names out, so a request
/// that says something else of them doesn't bring that.
#[tokio::test]
async fn a_request_brings_no_docs_of_a_librarys_names() {
    let (reg, by) = (registry(), publisher("agent:acme").await);
    greetings(&reg, &by, "acme/hello").await;
    let mut app = app(&reg, &["words"]).await;
    let said = |cb: &mut Codebase, m: &DocMap| {
        let mut m = m.clone();
        let doc = cb.put_doc(&DocObj { v: 1, part: DocPart { md: "Says hello.".into(), ..Default::default() }, ..Default::default() });
        for name in ["greet", "hello", "hello.hi"] {
            m.names.insert(name.into(), DocEntry { doc: doc.clone(), for_: None });
            m.public.insert(name.into());
        }
        Ok(m)
    };
    app.update_docs("words", &mut { said }).await.unwrap();
    let words = Opening { source: "words".into(), target: "main".into(), title: "Words".into(), description: String::new() };
    requests::open(&mut app, &words, "agent:claude", None).await.unwrap();
    let v = requests::view(&mut app, None, 1).await.unwrap();
    assert_eq!(v.names.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["greet"]);
    let (_, e) = requests::merge(&mut app, None, 1, "human:ada").await.unwrap();
    assert_eq!(e.unwrap().docs, ["greet", "pub greet"]);
    let main = app.doc_map("main").await.unwrap();
    assert!(main.names.keys().eq(["greet"]) && main.public.iter().eq(["greet"]), "{main:?}");
}
