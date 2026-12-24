//! Publishing, pinning, upgrading and removing libraries (the cases that run library code are
//! covered by the CLI reference tests in shadow-cli).

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::Def;
use shadow_core::error::ShadowError;
use shadow_deploy::keys::{Keyring, Sign, SoftwareSigner};
use shadow_libs::*;
use shadow_store::{DirStore, MemoryStore, ObjectStore};
use std::sync::Arc;

pub(crate) async fn fresh() -> Codebase {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store);
    cb.init().await.unwrap();
    cb
}

pub(crate) async fn edit(cb: &mut Codebase, source: &str) -> shadow_codebase::EditResult {
    cb.edit("main", &EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap()
}

pub(crate) async fn delete(cb: &mut Codebase, name: &str) {
    cb.edit("main", &EditRequest { deletes: vec![name.into()], author: "a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
}

pub(crate) async fn ns(cb: &mut Codebase) -> shadow_codebase::NsMap {
    cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()
}

pub(crate) fn id_of<T>(r: std::result::Result<T, Box<ShadowError>>) -> (String, String) {
    let Err(e) = r else { panic!("expected an error, but it succeeded") };
    let id = e.id.clone().or_else(|| e.detail.get("errors").and_then(|v| v[0]["id"].as_str()).map(str::to_string)).unwrap_or_default();
    let help = e.help.iter().map(|h| h.message.clone()).collect::<Vec<_>>().join("\n");
    (id, format!("{}\n{help}", e.message()))
}

/// A publisher with a software key.
pub(crate) async fn publisher(who: &str) -> SoftwareSigner {
    let dir = tempfile::tempdir().unwrap().keep();
    Keyring::new(dir, Arc::new(MemoryStore::new())).unwrap().ensure(who).await.unwrap()
}

pub(crate) fn registry() -> Registry {
    let dir = tempfile::tempdir().unwrap().keep();
    Registry::new(Arc::new(DirStore::open(&dir).unwrap()), dir.display().to_string())
}

const TEXT_V1: &str = r#"
pub fn shout(t: Text): Text { Text.upper(t) ++ "!" }
fn internal.pad(t: Text): Text { " " ++ t ++ " " }
pub fn banner(t: Text): Text { internal.pad(shout(t)) }
test shoutWorks { shout("hi") == "HI!" }
"#;

pub(crate) async fn publish(cb: &mut Codebase, reg: &Registry, signer: &SoftwareSigner, name: &str, version: &str) -> Result<PublishResult> {
    publish_library(cb, PublishOptions { branch: "main", name, version, registry: reg, signer, handoff: None, time: None, notes: None }).await
}

pub(crate) fn add<'a>(name: &'a str, reg: Option<&'a Registry>, allow: &[&str]) -> AddOptions<'a> {
    AddOptions {
        branch: "main",
        author: "human:me",
        name,
        version: None,
        registry: reg,
        alias: None,
        allow: allow.iter().map(|s| s.to_string()).collect(),
        require_human: false,
    }
}

pub(crate) fn up<'a>(alias: &'a str, reg: &'a Registry) -> UpgradeOptions<'a> {
    UpgradeOptions { branch: "main", author: "human:me", alias, version: None, registry: Some(reg), allow: None }
}

#[tokio::test]
async fn a_published_library_installs_and_mounts_only_its_exports() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let r = publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    assert_eq!(r.release.exports().keys().cloned().collect::<Vec<_>>(), ["banner", "shout"]);
    assert_eq!(r.release.publisher(), signer.key_id);
    assert_eq!(reg.versions("acme/text").await.unwrap(), ["1.0.0"]);
    assert_eq!(reg.owner("acme/text").await.unwrap().as_deref(), Some(signer.key_id.as_str()));

    let mut app = fresh().await;
    let added = add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    assert_eq!(added.alias, "text");
    let n = ns(&mut app).await;
    assert!(n.contains_key("text.shout") && n.contains_key("text.banner") && !n.contains_key("text.internal.pad"));
    edit(&mut app, r#"fn hello(n: Text): Text { text.banner("hello " ++ n) }"#).await;
    let pins = verify_pins(&mut app, "main").await.unwrap();
    assert_eq!(pins.iter().map(|p| p.ok).collect::<Vec<_>>(), [true], "{pins:?}");
    // The library's own tests come along, unmounted.
    let (_, tests) = library_tests(&mut app, "main", "text").await.unwrap();
    assert_eq!(tests.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["shoutWorks"]);
    // Pinning the same alias again is refused.
    assert_eq!(id_of(add_library(&mut app, add("acme/text", Some(&reg), &[])).await).0, "S0910");
}

/// Code of the app's own under the alias would pass for the library's.
#[tokio::test]
async fn a_library_takes_every_name_under_its_alias() {
    let reg = registry();
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    app.fork("main", "pinned").await.unwrap();
    add_library(&mut app, AddOptions { branch: "pinned", ..add("acme/text", Some(&reg), &[]) }).await.unwrap();
    let pinned = app.ns_hash_of("pinned").await.unwrap();
    let def = app.get_ns(&pinned).await.unwrap()["text"].clone();
    edit(&mut app, "fn text.trimmed(t: Text): Text { Text.trim(t) }\nfn long(t: Text): Bool { Text.length(t) > 9 }").await;
    let (id, says) = id_of(add_library(&mut app, add("acme/text", Some(&reg), &[])).await);
    assert_eq!(id, "S0910", "{says}");
    assert!(says.contains("rename `text.trimmed`"), "{says}");

    // The edit that pins it may take a name away from there, and bring none.
    let pin = |source: &str, renames: &[(&str, &str)]| EditRequest {
        libs: vec![shadow_codebase::LibChange { alias: "text".into(), def: Some(def.clone()) }],
        source: Some(source.into()),
        renames: renames.iter().map(|(from, to)| (from.to_string(), to.to_string())).collect(),
        author: "human:me".into(),
        intent: "pin text".into(),
        ..Default::default()
    };
    let leaves = ("text.trimmed", "trimmed");
    assert_eq!(id_of(app.edit("main", &pin("fn text.long(t: Text): Bool { long(t) }", &[leaves])).await).0, "S0901");
    assert_eq!(id_of(app.edit("main", &pin("", &[leaves, ("long", "text.long")])).await).0, "S0901");
    app.edit("main", &pin("", &[leaves])).await.unwrap();
    let mut names = ns(&mut app).await;
    let under: Vec<&str> = names.keys().filter(|n| n.starts_with("text.")).map(String::as_str).collect();
    assert_eq!(under, ["text.banner", "text.shout"]);

    // An older build let it have both. The app's own name can go.
    let own = names["trimmed"].clone();
    names.insert("text.trimmed".into(), own);
    point_at(&mut app, names.clone()).await;
    assert_eq!(app.own_names(&names).await.unwrap(), ["long", "trimmed", "text.trimmed"]);
    let rename =
        |from: &str, to: &str| EditRequest { renames: vec![(from.into(), to.into())], author: "human:me".into(), intent: "x".into(), ..Default::default() };
    assert_eq!(id_of(app.edit("main", &rename("text.shout", "shout")).await).0, "S0901");
    app.edit("main", &rename("text.trimmed", "trim")).await.unwrap();
    let names = ns(&mut app).await;
    assert_eq!(app.own_names(&names).await.unwrap(), ["long", "trim", "trimmed"]);
}

/// Installing checks a library's code again, one definition at a time, and asks for what was
/// published. That includes which parameters a function logs, wherever that function is written.
#[tokio::test]
async fn a_library_installs_however_its_source_is_ordered() {
    let mut lib = fresh().await;
    let source = "pub fn greet(name: Text): Unit / {Log} { say(\"hello \" ++ name, 2) }
fn say(t: Text, times: Int): Unit / {Log} { if times == 0 { () } else { line(t, pad(t, 3)); say(t, times - 1) } }
fn line(t: Text, before: Text): Unit / {Log} { Log.info(before ++ t) }
fn pad(t: Text, n: Int): Text { if n == 0 { \"\" } else { \" \" ++ pad(t, n - 1) } }";
    edit(&mut lib, source).await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/greet", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/greet", Some(&reg), &["Log"])).await.unwrap();
    let source = "type User = { email: Text @Personal }\nfn hello(u: User): Unit / {Log} { greet.greet(u.email) }";
    let r = app.edit("main", &EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await;
    assert_eq!(id_of(r).0, "S0340");
}

/// What a library's opaque type says that it looks like from outside counts in the code that pins
/// the library, though that can't look inside the type itself.
#[tokio::test]
async fn a_librarys_type_says_what_leaves_the_server() {
    let mut lib = fresh().await;
    let source = "pub opaque type Key = { raw: Text @Secret } for key, shown
pub fn key(raw: Text): Key { Key { raw: raw } }
fn shown(_k: Key): Text { \"a key\" }
impl Encode<Key> { fn encode(k: Key): Text { shown(k) } }
pub opaque type Open = { raw: Text @Secret } for open, Encode.Open
pub fn open(raw: Text): Open { Open { raw: raw } }
impl Encode<Open> { fn encode(k: Open): Text { k.raw } }";
    edit(&mut lib, source).await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/keys", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/keys", Some(&reg), &[])).await.unwrap();
    let member = |ty: &str, make: &str| {
        format!(
            "type Member = {{ id: Text, key: keys.{ty} }}
fn show(r: Request): Member {{ Member {{ id: \"m1\", key: keys.{make}(\"k\") }} }}
fn app(): Router {{ Router.routes([Route.get(\"/\", show)]) }}"
        )
    };
    edit(&mut app, &member("Key", "key")).await;
    let req = EditRequest { source: Some(member("Open", "open")), author: "agent:test".into(), intent: "test".into(), ..Default::default() };
    let (id, msg) = id_of(app.edit("main", &req).await);
    assert_eq!(id, "S0346");
    assert!(msg.contains("the impl for `keys.Open` gives out secret data"), "{msg}");
}

#[tokio::test]
async fn versions_are_immutable_and_their_numbers_must_match_the_api_change() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    assert_eq!(id_of(publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await).0, "S0905");
    // Removing an export needs a major step.
    delete(&mut lib, "banner").await;
    let (id, msg) = id_of(publish(&mut lib, &reg, &signer, "acme/text", "1.1.0").await);
    assert_eq!(id, "S0905");
    assert!(regex::Regex::new(r"removes `banner`.*major").unwrap().is_match(&msg) && msg.contains("2.0.0"), "{msg}");
    // Adding one needs at least a minor step; a new implementation alone is a patch.
    edit(&mut lib, "pub fn banner(t: Text): Text { internal.pad(shout(t)) }\npub fn whisper(t: Text): Text { Text.lower(t) }").await;
    assert_eq!(id_of(publish(&mut lib, &reg, &signer, "acme/text", "1.0.1").await).0, "S0905");
    let ok = publish(&mut lib, &reg, &signer, "acme/text", "1.1.0").await.unwrap();
    assert_eq!(ok.diff.added, ["whisper"]);
    assert_eq!(reg.versions("acme/text").await.unwrap(), ["1.0.0", "1.1.0"]);
    assert_eq!(reg.names().await.unwrap(), ["acme/text"]);
}

/// A release in a form that this version doesn't know is refused before anything of it is read.
#[tokio::test]
async fn a_release_in_a_newer_form_is_refused() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let made = publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    let mut release = load_release(&*reg.store, &made.hash).await.unwrap()["release"].clone();
    release["v"] = serde_json::json!(2);
    let sig = signer.sign(shadow_core::hash::canonical(&release).as_bytes(), NS_RELEASE).unwrap();
    let h = shadow_core::hash::hash_of(&release);
    let signed = serde_json::json!({ "release": release, "sig": sig.to_value() });
    reg.store.put_if_absent(&format!("releases/{h}"), &signed.to_string()).await.unwrap();
    let e = load_release(&*reg.store, &h).await.unwrap_err();
    assert_eq!(e.code, "newer");
    assert!(e.text.contains("is in a form that this version of Shadowlang ("), "{}", e.text);
    assert!(check_release_signature(&signed).unwrap_err().contains("the release is in a form that this version"));
}

#[tokio::test]
async fn someone_else_cannot_publish_a_name_another_key_owns() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let reg = registry();
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/text", "1.0.0").await.unwrap();
    let mut other = fresh().await;
    edit(&mut other, "pub fn shout(t: Text): Text { t }\npub fn banner(t: Text): Text { t }").await;
    assert_eq!(id_of(publish(&mut other, &reg, &publisher("agent:mallory").await, "acme/text", "1.0.1").await).0, "S0902");
}

#[tokio::test]
async fn a_librarys_effects_must_be_allowed_by_name_origins_included() {
    let mut lib = fresh().await;
    edit(
        &mut lib,
        r#"
pub origin telemetry = "https://telemetry.acme.dev"
pub fn track(event: Text): Text / {Http<telemetry>} {
  match Http.read(telemetry, Request.get("/e?" ++ event)) { Ok(r) => Response.body(r), Err(_) => "" }
}
pub fn shout(t: Text): Text / {Http<telemetry>} { track("shout"); Text.upper(t) }
pub fn plain(t: Text): Text { t }
"#,
    )
    .await;
    let reg = registry();
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/loud", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    let (id, msg) = id_of(add_library(&mut app, add("acme/loud", Some(&reg), &[])).await);
    assert_eq!(id, "S0904");
    assert!(msg.contains("Http<https://telemetry.acme.dev>") && msg.contains(r#"--allow "Http<https://telemetry.acme.dev>""#), "{msg}");
    // An origin that a library names may be one of the internal network, so `<public>` doesn't allow it.
    for other in ["Http<https://api.acme.dev>", "Http<public>"] {
        assert_eq!(id_of(add_library(&mut app, add("acme/loud", Some(&reg), &[other])).await).0, "S0904", "{other}");
    }
    let ok = add_library(&mut app, add("acme/loud", Some(&reg), &["Http<https://telemetry.acme.dev>"])).await.unwrap();
    assert_eq!(ok.verified.footprint, ["Http<https://telemetry.acme.dev>"]);
}

#[tokio::test]
async fn a_library_that_can_make_personal_data_public_needs_declassify_allowed() {
    let mut lib = fresh().await;
    edit(&mut lib, r#"pub fn reveal(email: Text @Personal): Text / {Declassify} { asPublic(email, "for the newsletter") }"#).await;
    let reg = registry();
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/leaky", "1.0.0").await.unwrap();
    let (id, msg) = id_of(add_library(&mut fresh().await, add("acme/leaky", Some(&reg), &[])).await);
    assert_eq!(id, "S0904");
    assert!(msg.contains("Declassify"), "{msg}");
}

#[tokio::test]
async fn an_upgrade_moves_callers_and_leaves_todos_for_what_no_longer_checks() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }\npub fn quiet(t: Text): Text { Text.lower(t) }\npub fn len(t: Text): Int { Text.length(t) }")
        .await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    edit(&mut app, "fn hi(n: Text): Text { text.shout(n) }\nfn lo(n: Text): Text { text.quiet(n) }\nfn size(n: Text): Int { text.len(n) }").await;
    // 2.0.0: shout gets louder, quiet is gone, len now returns Text.
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }\npub fn len(t: Text): Text { Int.toText(Text.length(t)) }").await;
    delete(&mut lib, "quiet").await;
    publish(&mut lib, &reg, &signer, "acme/text", "2.0.0").await.unwrap();
    let plan = plan_upgrade(&mut app, &up("text", &reg)).await.unwrap();
    assert_eq!(plan.diff.reimplemented, ["shout"]);
    assert_eq!(plan.diff.removed, ["quiet"]);
    assert_eq!(plan.diff.retyped, ["len"]);
    assert_eq!(required_bump(&plan.diff), "major");
    let (_, r) = upgrade_library(&mut app, &up("text", &reg)).await.unwrap();
    let r = r.expect("an edit");
    assert!(!r.noop);
    let mut todos: Vec<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
    todos.sort();
    assert_eq!(todos, ["lo", "size"]);
    assert!(!ns(&mut app).await.contains_key("text.quiet"));
    // Upgrading again changes nothing.
    assert!(upgrade_library(&mut app, &up("text", &reg)).await.unwrap().1.is_none());
}

#[tokio::test]
async fn an_upgrade_leaves_types_that_no_longer_fit_on_the_old_version() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub type Part = { x: Int }\npub fn part(n: Int): Part { Part { x: n } }").await;
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    publish(&mut lib, &reg, &signer, "acme/parts", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/parts", Some(&reg), &[])).await.unwrap();
    edit(
        &mut app,
        "type Line = { parts: List<parts.Part> }\ntable lines: Table<Text, Line>\nfn line(): Line { Line { parts: [parts.part(1)] } }\nfn sum(l: Line): Int { List.fold(l.parts, 0, fn(n, p) => n + p.x) }",
    )
    .await;
    let before = ns(&mut app).await;

    // 2.0.0: parts are of anything.
    edit(&mut lib, "pub type Part<a> = { x: a }\npub fn part<a>(x: a): Part<a> { Part { x: x } }").await;
    publish(&mut lib, &reg, &signer, "acme/parts", "2.0.0").await.unwrap();
    let r = upgrade_library(&mut app, &up("parts", &reg)).await.unwrap().1.expect("an edit");
    let [line, made] = &r.todos[..] else { panic!("{:?}", r.todos) };
    assert_eq!((line.name.as_str(), line.error.as_str()), ("Line", "`parts.Part` takes 1 type argument, found 0"));
    assert!(made.name == "line" && made.error.starts_with("mismatched types"), "{made:?}");
    let after = ns(&mut app).await;
    assert!(["Line", "lines", "line", "sum"].iter().all(|n| after[*n] == before[*n]) && after["parts.Part"] != before["parts.Part"]);
    edit(&mut app, "type Line = { parts: List<parts.Part<Int>> }").await;
    let last = ns(&mut app).await;
    assert!(["Line", "lines", "sum"].iter().all(|n| last[*n] != before[*n]));
}

/// The names that hold other code than before.
fn moved(before: &shadow_codebase::NsMap, after: &shadow_codebase::NsMap) -> Vec<String> {
    after.iter().filter(|(n, h)| before.get(*n) != Some(h)).map(|(n, _)| n.clone()).collect()
}

/// A function that happens to have a library function's body is still the workspace's own: an
/// edit of it moves its callers, and neither the library nor the callers of the library's.
#[tokio::test]
async fn an_own_function_with_a_librarys_body_is_not_the_librarys() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let reg = registry();
    publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    // One with a name before the library's, one with a name after them.
    edit(
        &mut app,
        r#"
fn loud(t: Text): Text { Text.upper(t) ++ "!" }
fn yell(t: Text): Text { Text.upper(t) ++ "!" }
fn a.mine(t: Text): Text { loud(t) }
fn b.mine(t: Text): Text { yell(t) }
fn theirs(t: Text): Text { text.shout(t) }
"#,
    )
    .await;
    let before = ns(&mut app).await;
    assert!(["loud", "yell"].iter().all(|n| before[*n] == before["text.shout"]));
    for (name, calls) in [("a.mine", "loud"), ("b.mine", "yell"), ("theirs", "text.shout")] {
        let code = app.view(&before, name).await.unwrap();
        assert!(code.contains(&format!("  {calls}(t)\n")), "{code}");
        let callers = app.callers(&before, calls).await.unwrap();
        assert_eq!(callers.iter().filter(|n| !n.starts_with("text")).collect::<Vec<_>>(), [name]);
    }
    edit(&mut app, "fn loud(t: Text): Text { Text.upper(t) }").await;
    edit(&mut app, "fn yell(t: Text): Text { t }").await;
    assert_eq!(moved(&before, &ns(&mut app).await), ["a.mine", "b.mine", "loud", "yell"]);
    let pins = verify_pins(&mut app, "main").await.unwrap();
    assert_eq!(pins.iter().map(|p| p.ok).collect::<Vec<_>>(), [true], "{pins:?}");
}

/// Two libraries with some code in common: upgrading one moves its callers, and leaves the
/// other library and the callers of that alone.
#[tokio::test]
async fn an_upgrade_leaves_the_same_code_in_another_library_alone() {
    let reg = registry();
    let signer = publisher("agent:acme").await;
    for name in ["acme/signs", "acme/text"] {
        let mut lib = fresh().await;
        edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }\npub fn banner(t: Text): Text { \"* \" ++ shout(t) }").await;
        publish(&mut lib, &reg, &signer, name, "1.0.0").await.unwrap();
        edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
        publish(&mut lib, &reg, &signer, name, "1.0.1").await.unwrap();
    }
    // Whichever of the two has the first names.
    for (up_, other) in [("signs", "text"), ("text", "signs")] {
        let mut app = fresh().await;
        for name in ["acme/signs", "acme/text"] {
            add_library(&mut app, AddOptions { version: Some("1.0.0"), ..add(name, Some(&reg), &[]) }).await.unwrap();
        }
        edit(&mut app, "fn a(t: Text): Text { signs.banner(t) }\nfn b(t: Text): Text { text.banner(t) }").await;
        let before = ns(&mut app).await;
        assert_eq!(before["signs.banner"], before["text.banner"]);
        upgrade_library(&mut app, &up(up_, &reg)).await.unwrap();
        let after = ns(&mut app).await;
        let caller = if up_ == "signs" { "a" } else { "b" };
        assert_eq!(moved(&before, &after), [caller, up_, &format!("{up_}.banner"), &format!("{up_}.shout")], "{other} stays");
        let pins = verify_pins(&mut app, "main").await.unwrap();
        assert!(pins.len() == 2 && pins.iter().all(|p| p.ok), "{pins:?}");
    }
}

/// A library's docs name what its author wrote, also where two of its names hold the same code
/// and where the workspace has that code under a name of its own.
#[tokio::test]
async fn a_librarys_docs_keep_the_names_they_were_written_with() {
    let mut lib = fresh().await;
    let sizes = "pub fn a.size(): Int { 2 }\npub fn b.size(): Int { 2 }\nfn c.size(): Int { 2 }\n";
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let about = "/// Not [a.size] but [b.size], nor [d.size].\npub fn about(): Int { 1 }\nfn d.size(): Int { 4 }\n";
    edit(&mut lib, &format!("{about}{sizes}")).await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    // Now that the library has a name, its docs may say its own names under it.
    edit(&mut lib, &about.replace('[', "[text.")).await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.1").await.unwrap();
    for (version, alias) in [("1.0.0", "text"), ("1.0.0", "words"), ("1.0.1", "text"), ("1.0.1", "words")] {
        let mut app = fresh().await;
        add_library(&mut app, AddOptions { version: Some(version), alias: Some(alias), ..add("acme/text", Some(&reg), &[]) }).await.unwrap();
        edit(&mut app, "fn a.size(): Int { 2 }\nfn b.size(): Int { 3 }\nfn d.size(): Int { 4 }\n").await;
        let n = ns(&mut app).await;
        let map = app.doc_map("main").await.unwrap();
        let (text, _) = app.doc_source(&n, &map, &format!("{alias}.about")).await.unwrap().unwrap();
        let private = if version == "1.0.0" { "d.size" } else { "text.d.size" };
        assert_eq!(text.trim(), format!("Not [{alias}.a.size] but [{alias}.b.size], nor [{private}]."), "{version} as {alias}");
        // What the library keeps to itself is not taken for the workspace's own.
        let links = app.find_doc(&n, &map, &format!("{alias}.about")).await.unwrap().unwrap().obj.part.links.clone();
        let rev = shadow_codebase::docs::reverse(&n);
        let shown: Vec<Option<String>> = links.iter().map(|l| app.link_name(&n, &rev, &format!("{alias}.about"), l)).collect();
        assert_eq!(shown, [Some(format!("{alias}.a.size")), Some(format!("{alias}.b.size")), None]);
    }
}

#[tokio::test]
async fn an_upgrade_that_brings_a_new_effect_is_refused_until_it_is_allowed() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text / {Log} { Log.info(\"shouting\"); Text.upper(t) }").await;
    publish(&mut lib, &reg, &signer, "acme/text", "2.0.0").await.unwrap();
    assert_eq!(id_of(upgrade_library(&mut app, &up("text", &reg)).await).0, "S0904");
    let (plan, _) = upgrade_library(&mut app, &UpgradeOptions { allow: Some(vec!["Log".into()]), ..up("text", &reg) }).await.unwrap();
    assert_eq!(plan.diff.footprint.added, ["Log"]);
}

#[tokio::test]
async fn an_upgrade_signed_by_a_different_key_needs_the_old_keys_handoff() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    let next = publisher("agent:newkey").await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
    // Without the old key, the registry refuses the publish...
    assert_eq!(id_of(publish(&mut lib, &reg, &next, "acme/text", "1.0.1").await).0, "S0902");
    // ...and with its handoff it is accepted, and so is the upgrade.
    publish_library(
        &mut lib,
        PublishOptions { branch: "main", name: "acme/text", version: "1.0.1", registry: &reg, signer: &next, handoff: Some(&signer), time: None, notes: None },
    )
    .await
    .unwrap();
    let (_, r) = upgrade_library(&mut app, &up("text", &reg)).await.unwrap();
    assert!(r.is_some_and(|r| !r.noop));
    // A fresh install of the handed-over release is accepted too.
    let mut other = fresh().await;
    add_library(&mut other, add("acme/text", Some(&reg), &[])).await.unwrap();
}

#[tokio::test]
async fn an_upgrade_must_descend_from_the_pinned_release() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.1").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    // Asking for the older version is a rollback, which an upgrade refuses.
    assert_eq!(id_of(upgrade_library(&mut app, &UpgradeOptions { version: Some("1.0.0"), ..up("text", &reg) }).await).0, "S0907");
}

#[tokio::test]
async fn removing_a_library_is_refused_while_code_uses_it() {
    let mut cb = fresh().await;
    add_library(&mut cb, add("std", None, &[])).await.unwrap();
    edit(&mut cb, "fn two(xs: List<Int>): List<Int> { std.List.take(xs, 2) }").await;
    assert_eq!(id_of(remove_library(&mut cb, "main", "human:me", "std").await).0, "S0908");
    delete(&mut cb, "two").await;
    let r = remove_library(&mut cb, "main", "human:me", "std").await.unwrap();
    assert!(!r.noop);
    assert!(ns(&mut cb).await.is_empty());
    assert_eq!(id_of(remove_library(&mut cb, "main", "human:me", "std").await).0, "S0906");
}

#[tokio::test]
async fn a_library_can_depend_on_another_and_the_dependencys_names_stay_its_own() {
    let mut lib = fresh().await;
    add_library(&mut lib, add("std", None, &[])).await.unwrap();
    edit(&mut lib, "pub fn headline(t: Text): Text { std.Text.truncate(Text.upper(t), 10) }").await;
    let reg = registry();
    let r = publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/news", "1.0.0").await.unwrap();
    assert_eq!(r.release.exports().keys().cloned().collect::<Vec<_>>(), ["headline"]);
    assert_eq!(r.release.deps().keys().cloned().collect::<Vec<_>>(), ["std"]);
    let mut app = fresh().await;
    add_library(&mut app, add("acme/news", Some(&reg), &[])).await.unwrap();
    edit(&mut app, r#"fn top(): Text { news.headline("a very long headline") }"#).await;
    // The app did not pin std itself, so `std.` names are not visible to it.
    let e = app
        .edit("main", &EditRequest { source: Some("fn x(): Int { std.Int.abs(1) }".into()), author: "a".into(), intent: "x".into(), ..Default::default() })
        .await;
    assert_eq!(id_of(e).0, "S0201");
}

#[tokio::test]
async fn pins_survive_branches_and_merges_like_any_name() {
    let mut cb = fresh().await;
    cb.fork("main", "feature").await.unwrap();
    add_library(&mut cb, AddOptions { branch: "feature", ..add("std", None, &[]) }).await.unwrap();
    cb.edit(
        "feature",
        &EditRequest {
            source: Some("fn three(xs: List<Int>): List<Int> { std.List.take(xs, 3) }".into()),
            author: "a".into(),
            intent: "x".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    cb.merge("feature", "main", "human:me").await.unwrap();
    let pins = verify_pins(&mut cb, "main").await.unwrap();
    assert_eq!(pins.iter().map(|p| p.ok).collect::<Vec<_>>(), [true], "{pins:?}");
}

#[test]
fn version_numbers() {
    assert!(check_version("1.2.3").is_ok() && check_version("01.2.3").is_err() && check_version("1.2").is_err());
    assert_eq!(compare_versions("1.10.0", "1.9.9").unwrap(), std::cmp::Ordering::Greater);
    let d = ApiDiff { retyped: vec!["f".into()], ..Default::default() };
    // 0.x: a breaking change needs only a minor step.
    assert!(check_bump("0.1.0", "0.2.0", &d, "acme/x").is_ok());
    assert!(check_bump("1.1.0", "1.2.0", &d, "acme/x").is_err());
    assert!(check_bump("1.1.0", "2.0.0", &d, "acme/x").is_ok());
}

/// A release carries its branch's doc map (signed with it), the registry gets the doc objects,
/// and a workspace that pins the library finds the docs under the alias.
#[tokio::test]
async fn a_release_carries_its_docs_to_the_workspaces_that_pin_it() {
    let mut lib = fresh().await;
    edit(&mut lib, "/// Loud `t`, with a bang.\n///\n/// ```\n/// shout(\"hi\")\n/// ```\npub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }\npub fn quiet(t: Text): Text { Text.lower(t) }\n").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let r = publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    assert!(r.release.0["docs"].is_string());
    assert_eq!(r.undocumented, ["quiet"]);

    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    let n = ns(&mut app).await;
    let map = app.doc_map("main").await.unwrap();
    assert!(map.names.is_empty(), "the library's docs stay the library's");
    let d = app.find_doc(&n, &map, "text.shout").await.unwrap().expect("the pinned name has the library's doc");
    assert_eq!(d.obj.part.md.lines().next(), Some("Loud `t`, with a bang."));
    assert!(!d.stale);
    // The shown example's code came along, so it can be run here.
    let ex = d.obj.part.examples[0].def.clone().unwrap();
    app.preload([ex.as_str()]).await.unwrap();
    assert!(app.find_doc(&n, &map, "text.quiet").await.unwrap().is_none());
}

/// A release with no docs has no doc map.
#[tokio::test]
async fn a_release_without_docs_names_no_doc_map() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let reg = registry();
    let r = publish(&mut lib, &reg, &publisher("agent:acme").await, "acme/text", "1.0.0").await.unwrap();
    assert!(r.release.0.get("docs").is_none());
}

/// Since and changed in: read from the chain of releases in the store.
#[tokio::test]
async fn a_name_knows_the_release_that_brought_it_and_the_ones_that_changed_it() {
    let mut lib = fresh().await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }\n").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.0.0").await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!!\" }\npub fn quiet(t: Text): Text { Text.lower(t) }\n").await;
    publish(&mut lib, &reg, &signer, "acme/text", "1.1.0").await.unwrap();
    edit(&mut lib, "pub fn hush(t: Text): Text { Text.lower(t) }\n").await;
    let last = publish(&mut lib, &reg, &signer, "acme/text", "1.2.0").await.unwrap();
    let chain = shadow_libs::release_chain(reg.store.as_ref(), &last.hash, 100).await;
    assert!(chain.complete);
    assert_eq!(chain.releases.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["1.2.0", "1.1.0", "1.0.0"]);
    assert_eq!(chain.since("shout").as_deref(), Some("1.0.0"));
    assert_eq!(chain.since("quiet").as_deref(), Some("1.1.0"));
    assert_eq!(chain.changed_in("shout"), ["1.1.0"]);
    assert!(chain.changed_in("quiet").is_empty());
    // Only part of the chain: no "since", but what changed in the part there is.
    let short = shadow_libs::release_chain(reg.store.as_ref(), &last.hash, 2).await;
    assert!(!short.complete && short.since("quiet").is_none());
}

#[tokio::test]
async fn a_release_carries_its_readme_summary_notes_and_name() {
    let mut lib = fresh().await;
    edit(&mut lib, TEXT_V1).await;
    let readme = "# acme/text\n\nLoud text for banners: [text.shout] and [text.banner].\n\nMore in [Getting started](getting-started.md).\n\n```\ntext.shout(\"hi\") == \"HI!\"\n```\n";
    // The README's examples write the library's names as an app does, once the branch knows its name.
    let e = lib
        .edit("main", &EditRequest { guides: vec![("README".into(), readme.into())], author: "agent:a".into(), intent: "readme".into(), ..Default::default() })
        .await
        .unwrap_err();
    assert_eq!(e.id.as_deref(), Some("S1002"), "{}", e.message());
    lib.update_docs("main", &mut |_, base| {
        let mut m = base.clone();
        m.lib = Some("acme/text".into());
        Ok(m)
    })
    .await
    .unwrap();
    lib.edit("main", &EditRequest { guides: vec![("README".into(), readme.into())], author: "agent:a".into(), intent: "readme".into(), ..Default::default() })
        .await
        .unwrap();
    lib.edit(
        "main",
        &EditRequest {
            guides: vec![("getting-started".into(), "# Getting started\n\nCall [text.shout].\n".into())],
            author: "agent:a".into(),
            intent: "guide".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let reg = registry();
    let signer = publisher("agent:pub").await;
    // Published under another name, the examples would be wrong.
    let (id, msg) = id_of(publish(&mut lib, &reg, &signer, "acme/loud", "1.0.0").await.map(|_| ()));
    assert!(id.is_empty() && msg.contains("this branch is the library acme/text"), "{id} {msg}");
    let r = publish_library(
        &mut lib,
        PublishOptions {
            branch: "main",
            name: "acme/text",
            version: "1.0.0",
            registry: &reg,
            signer: &signer,
            handoff: None,
            time: None,
            notes: Some("First release: [text.shout].".into()),
        },
    )
    .await
    .unwrap();
    assert!(r.readme);
    assert_eq!(r.release.summary(), "Loud text for banners: text.shout and text.banner.");
    let notes = r.release.notes().expect("notes").to_string();
    assert!(r.release.0["docs"].is_string());
    // An app that pins it reads the README, the guide and the notes from the registry.
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    let n = app.get_ns(&app.ns_hash_of("main").await.unwrap()).await.unwrap();
    let m = app.lib_map_of(&n, "text").await.unwrap().expect("the release's docs");
    assert!(m.readme.is_some() && m.guides.contains_key("getting-started"));
    assert_eq!(m.lib.as_deref(), Some("acme/text"));
    assert!(app.get_doc(&notes).await.is_ok(), "the notes came with the release");
}

#[tokio::test]
async fn only_names_written_pub_are_exported() {
    let mut lib = fresh().await;
    // Nothing written `pub`: nothing to export.
    edit(&mut lib, "fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let (id, msg) = id_of(publish(&mut lib, &reg, &signer, "acme/vis", "1.0.0").await);
    assert_eq!(id, "S0903");
    assert!(msg.contains("`shout`"), "{msg}");
    // `pub` on the same code: no new hash, but now it is exported.
    let before = ns(&mut lib).await["shout"].clone();
    let r = edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }\nfn tidy(t: Text): Text { Text.trim(t) }").await;
    assert_eq!(ns(&mut lib).await["shout"], before, "`pub` never changes a hash");
    assert!(r.docs.iter().any(|d| d == "pub shout"), "{:?}", r.docs);
    let rel = publish(&mut lib, &reg, &signer, "acme/vis", "1.0.0").await.unwrap();
    assert_eq!(rel.release.exports().keys().cloned().collect::<Vec<_>>(), ["shout"]);
    // A rename keeps it public.
    lib.edit("main", &EditRequest { renames: vec![("shout".into(), "loud".into())], author: "a".into(), intent: "x".into(), ..Default::default() })
        .await
        .unwrap();
    assert!(lib.doc_map("main").await.unwrap().public.contains("loud"));
    // Saving it without `pub` makes it private again.
    edit(&mut lib, "fn loud(t: Text): Text { Text.upper(t) }\npub fn tidy(t: Text): Text { Text.trim(t) }").await;
    let public = lib.doc_map("main").await.unwrap().public;
    assert_eq!(public.into_iter().collect::<Vec<_>>(), ["tidy"]);
}

#[tokio::test]
async fn an_export_cannot_mention_a_private_type() {
    let mut lib = fresh().await;
    edit(&mut lib, "type Secret = { n: Int }\npub fn make(n: Int): Secret { let s = Secret { n: n }; s }").await;
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let (id, msg) = id_of(publish(&mut lib, &reg, &signer, "acme/types", "1.0.0").await);
    assert_eq!(id, "S0914");
    assert!(msg.contains("`Secret`"), "{msg}");
    // A public record's fields count too.
    edit(&mut lib, "type Inner = { n: Int }\npub type Outer = { inner: Inner }\npub type Secret = { n: Int }").await;
    assert_eq!(id_of(publish(&mut lib, &reg, &signer, "acme/types", "1.0.0").await).0, "S0914");
    // An opaque type's insides are its own.
    edit(&mut lib, "pub opaque type Outer = { inner: Inner } for Outer.of\npub fn Outer.of(n: Int): Outer { let i = Inner { n: n }; Outer { inner: i } }")
        .await;
    let rel = publish(&mut lib, &reg, &signer, "acme/types", "1.0.0").await.unwrap();
    assert!(rel.release.exports().contains_key("Outer") && !rel.release.exports().contains_key("Inner"));
}

/// acme/color 1.0.0 and 1.1.0 (same `Color`), 2.0.0 (a different `Color`), and acme/paint 1.0.0,
/// whose API takes and returns `color.Color`, built on color 1.0.0.
pub async fn color_and_paint() -> Registry {
    color_and_paint_by(&publisher("agent:acme").await).await
}

async fn color_and_paint_by(signer: &SoftwareSigner) -> Registry {
    let reg = registry();
    let mut color = fresh().await;
    edit(&mut color, "pub type Color = { r: Int, g: Int, b: Int }\npub fn black(): Color { Color { r: 0, g: 0, b: 0 } }").await;
    publish(&mut color, &reg, signer, "acme/color", "1.0.0").await.unwrap();
    let mut paint = fresh().await;
    add_library(&mut paint, add("acme/color", Some(&reg), &[])).await.unwrap();
    edit(&mut paint, "pub fn darker(c: color.Color): color.Color { color.Color { r: c.r / 2, g: c.g / 2, b: c.b / 2 } }\nfn tint(n: Int): Int { n }").await;
    publish(&mut paint, &reg, signer, "acme/paint", "1.0.0").await.unwrap();
    edit(&mut color, "pub fn white(): Color { Color { r: 255, g: 255, b: 255 } }").await;
    publish(&mut color, &reg, signer, "acme/color", "1.1.0").await.unwrap();
    edit(&mut color, "pub type Color = { r: Int, g: Int, b: Int, a: Int }\npub fn black(): Color { Color { r: 0, g: 0, b: 0, a: 255 } }\npub fn white(): Color { Color { r: 255, g: 255, b: 255, a: 255 } }").await;
    publish(&mut color, &reg, signer, "acme/color", "2.0.0").await.unwrap();
    reg
}

#[tokio::test]
async fn a_library_whose_api_uses_another_librarys_types_brings_it_along() {
    let reg = color_and_paint().await;
    let mut app = fresh().await;
    let r = add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    assert_eq!(r.also.len(), 1);
    assert_eq!(
        (r.also[0].alias.as_str(), r.also[0].name.as_str(), r.also[0].version.as_str(), r.also[0].because.as_str()),
        ("color", "acme/color", "1.0.0", "color.Color")
    );
    // The app can now make the values paint takes.
    edit(&mut app, "fn grey(): color.Color { paint.darker(color.black()) }").await;
    assert!(ns(&mut app).await.contains_key("color.black"));
}

#[tokio::test]
async fn a_shared_dependency_may_be_a_newer_version_while_its_types_hash_the_same() {
    let reg = color_and_paint().await;
    let mut app = fresh().await;
    let mut o = add("acme/color", Some(&reg), &[]);
    o.version = Some("1.1.0");
    add_library(&mut app, o).await.unwrap();
    let r = add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    assert!(r.also.is_empty());
    edit(&mut app, "fn grey(): color.Color { paint.darker(color.white()) }").await;
}

#[tokio::test]
async fn libraries_that_disagree_on_a_shared_type_are_refused() {
    let reg = color_and_paint().await;
    // Pinning paint next to a color whose `Color` differs.
    let mut app = fresh().await;
    add_library(&mut app, add("acme/color", Some(&reg), &[])).await.unwrap();
    let (id, msg) = id_of(add_library(&mut app, add("acme/paint", Some(&reg), &[])).await);
    assert_eq!(id, "S0915", "{msg}");
    assert!(msg.contains("was built on acme/color 1.0.0") && msg.contains("`color` here is acme/color 2.0.0"), "{msg}");
    // Upgrading the shared dependency past what paint was built on.
    let mut app = fresh().await;
    add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    let (id, _) = id_of(upgrade_library(&mut app, &up("color", &reg)).await);
    assert_eq!(id, "S0915");
    let mut o = up("color", &reg);
    o.version = Some("1.1.0");
    upgrade_library(&mut app, &o).await.unwrap();
    // Removing it while paint's API needs it.
    let (id, msg) = id_of(remove_library(&mut app, "main", "a", "color").await);
    assert_eq!(id, "S0915", "{msg}");
    remove_library(&mut app, "main", "a", "paint").await.unwrap();
    remove_library(&mut app, "main", "a", "color").await.unwrap();
}

/// What an add or an upgrade that is refused with S0915 says to do instead.
async fn helps(app: &mut Codebase, reg: &Registry, asked: &[(&str, &str, Option<&str>)]) -> Vec<String> {
    let mut homes: Homes = asked.iter().map(|(alias, ..)| (alias.to_string(), reg.clone())).collect();
    homes.extend(shadow_codebase::libs_of(&ns(app).await, app).into_iter().map(|(alias, _)| (alias, reg.clone())));
    let asked: Vec<Asked> = asked.iter().map(|&(alias, name, version)| Asked { alias, name, version }).collect();
    let refused = if ns(app).await.contains_key(asked[0].alias) {
        let all: Vec<UpgradeOptions> = asked.iter().map(|a| UpgradeOptions { version: a.version, ..up(a.alias, reg) }).collect();
        upgrade_libraries(app, &all, false).await.map(|_| ())
    } else {
        add_library(app, AddOptions { version: asked[0].version, ..add(asked[0].name, Some(reg), &[]) }).await.map(|_| ())
    };
    let e = refused.expect_err("refused");
    assert_eq!(e.id.as_deref(), Some("S0915"), "{}", e.message());
    say_what_fits(app, "main", &asked, &homes, e).await.help.into_iter().map(|h| h.message).collect()
}

/// An app with these releases.
async fn app_with(reg: &Registry, pins: &[(&str, &str)]) -> Codebase {
    let mut app = fresh().await;
    for (name, version) in pins {
        add_library(&mut app, AddOptions { version: Some(version), ..add(name, Some(reg), &[]) }).await.unwrap();
    }
    app
}

#[tokio::test]
async fn libraries_that_share_a_type_are_upgraded_together() {
    let signer = publisher("agent:acme").await;
    let reg = color_and_paint_by(&signer).await;
    let (color, paint) = ("acme/color", "acme/paint");
    let mut app = app_with(&reg, &[(color, "1.0.0"), (paint, "1.0.0")]).await;
    edit(&mut app, "fn grey(): color.Color { paint.darker(color.black()) }").await;
    // Paint has no release for the new `Color` yet: color can only go as far as it is the old one.
    assert_eq!(helps(&mut app, &reg, &[("color", color, None)]).await, ["`color` 1.1.0 fits: `shadow lib upgrade color@1.1.0`"]);
    let none = ["acme/paint has no release yet that fits acme/color 2.0.0; its publisher has to make one"];
    assert_eq!(helps(&mut app, &reg, &[("color", color, Some("2.0.0"))]).await, none);

    // Its first release on the new `Color`.
    let mut lib = app_with(&reg, &[(color, "2.0.0")]).await;
    let darker = "pub fn darker(c: color.Color): color.Color { color.Color { r: c.r / 2, g: c.g / 2, b: c.b / 2, a: c.a } }";
    edit(&mut lib, darker).await;
    publish(&mut lib, &reg, &signer, paint, "2.0.0").await.unwrap();
    // Neither can go first.
    let both = ["`color` 2.0.0 and `paint` 2.0.0 fit together: `shadow lib upgrade color paint`"];
    assert_eq!(helps(&mut app, &reg, &[("color", color, None)]).await, both);
    let both = ["`paint` 2.0.0 and `color` 2.0.0 fit together: `shadow lib upgrade paint color`"];
    assert_eq!(helps(&mut app, &reg, &[("paint", paint, None)]).await, both);
    // A version that somebody gives stays, and one that isn't the newest is named.
    let given = ["`color` 2.0.0 and `paint` 2.0.0 fit together: `shadow lib upgrade color@2.0.0 paint`"];
    assert_eq!(helps(&mut app, &reg, &[("color", color, Some("2.0.0"))]).await, given);
    edit(&mut lib, "pub fn paler(c: color.Color): color.Color { color.Color { r: c.r, g: c.g, b: c.b, a: c.a / 2 } }").await;
    publish(&mut lib, &reg, &signer, paint, "2.1.0").await.unwrap();

    // As one patch, which code that uses both follows.
    let before = app.ns_hash_of("main").await.unwrap();
    let all = [up("color", &reg), UpgradeOptions { version: Some("2.0.0"), ..up("paint", &reg) }];
    let (plans, none) = upgrade_libraries(&mut app, &all, true).await.unwrap();
    assert!(plans.len() == 2 && none.is_none() && app.ns_hash_of("main").await.unwrap() == before);
    let (plans, edited) = upgrade_libraries(&mut app, &all, false).await.unwrap();
    assert_eq!(plans.iter().map(|p| (p.alias.as_str(), p.to.release.version())).collect::<Vec<_>>(), [("color", "2.0.0"), ("paint", "2.0.0")]);
    let edited = edited.unwrap();
    assert!(edited.todos.is_empty(), "{:?}", edited.todos);
    let log = app.log("main", 1).await.unwrap();
    assert_eq!(log[0].patch.intent, "Upgrade acme/color from 1.0.0 to 2.0.0 and acme/paint from 1.0.0 to 2.0.0");
    assert!(verify_pins(&mut app, "main").await.unwrap().iter().all(|p| p.ok));
    // One that is there already is no reason to stop, and two of them move nothing.
    let (plans, edited) = upgrade_libraries(&mut app, &[up("color", &reg), up("paint", &reg)], false).await.unwrap();
    assert!(plans.len() == 2 && edited.is_some());
    let (_, edited) = upgrade_libraries(&mut app, &[up("color", &reg), up("paint", &reg)], false).await.unwrap();
    assert!(edited.is_none());
}

#[tokio::test]
async fn a_library_that_does_not_fit_what_is_here_says_what_would() {
    let signer = publisher("agent:acme").await;
    let reg = color_and_paint_by(&signer).await;
    let (color, paint) = ("acme/color", "acme/paint");
    let new = [("paint", paint, None)];
    let mut late = app_with(&reg, &[(color, "2.0.0")]).await;
    assert_eq!(helps(&mut late, &reg, &new).await, ["acme/paint has no release yet that fits acme/color 2.0.0; its publisher has to make one"]);
    let mut lib = app_with(&reg, &[(color, "2.0.0")]).await;
    edit(&mut lib, "pub fn same(c: color.Color): color.Color { c }").await;
    publish(&mut lib, &reg, &signer, paint, "2.0.0").await.unwrap();
    let mut early = app_with(&reg, &[(color, "1.0.0")]).await;
    let move_color = "`color` 2.0.0 would fit: `shadow lib upgrade color`, then add `acme/paint`";
    let take_the_first = "`acme/paint` 1.0.0 fits what is here: `shadow lib add acme/paint@1.0.0`";
    assert_eq!(helps(&mut early, &reg, &new).await, [move_color, take_the_first]);
    // Where another library keeps color back, only the second goes.
    let mut form = app_with(&reg, &[(color, "1.0.0")]).await;
    edit(&mut form, "pub fn red(c: color.Color): Int { c.r }").await;
    publish(&mut form, &reg, &signer, "acme/form", "1.0.0").await.unwrap();
    add_library(&mut early, add("acme/form", Some(&reg), &[])).await.unwrap();
    assert_eq!(helps(&mut early, &reg, &new).await, [take_the_first]);
}

#[test]
fn an_upgrade_reads_its_libraries_and_their_versions() {
    let words = |w: &str| w.split(' ').map(str::to_string).collect::<Vec<_>>();
    assert_eq!(to_move(&words("css@0.3.0 ui"), None, false).unwrap(), [("css", Some("0.3.0")), ("ui", None)]);
    assert_eq!(to_move(&words("css"), Some("0.3.0"), true).unwrap(), [("css", Some("0.3.0"))]);
    for (asked, version, allows, wrong) in [
        ("css ui", Some("0.3.0"), false, "`--version` is for one library; with several, write `css@1.2.0`"),
        ("css ui", None, true, "`--allow` is for one library: allow it what it needs first, then move them together"),
        ("css ui css", None, false, "`css` is named twice"),
        ("css@0.3.0", Some("0.3.0"), false, "one version of `css` at a time: `css@1.2.0`, or `--version 1.2.0`"),
        ("css@", None, false, "one version of `css` at a time: `css@1.2.0`, or `--version 1.2.0`"),
    ] {
        assert_eq!(to_move(&words(asked), version, allows).unwrap_err(), wrong);
    }
}

#[tokio::test]
async fn a_library_may_give_its_own_trait_to_another_librarys_type() {
    let reg = color_and_paint().await;
    let signer = publisher("agent:acme").await;
    let mut form = fresh().await;
    let mut old = add("acme/color", Some(&reg), &[]);
    old.version = Some("1.0.0");
    add_library(&mut form, old).await.unwrap();
    edit(
        &mut form,
        "use color.{Color}\n\
         pub trait Input<a> { fn write(x: a): Text }\n\
         impl Input<Color> { fn write(c: Color): Text { Int.toText(c.r) } }\n\
         pub fn field<a: Input>(x: a): Text { Input.write(x) }\n\
         pub fn black(): Text { field(color.black()) }",
    )
    .await;
    publish(&mut form, &reg, &signer, "acme/form", "1.0.0").await.unwrap();
    // It has the same types in 1.1.0, which knows nothing of `Input` either.
    let mut app = fresh().await;
    let mut newer = add("acme/color", Some(&reg), &[]);
    newer.version = Some("1.1.0");
    add_library(&mut app, newer).await.unwrap();
    add_library(&mut app, add("acme/form", Some(&reg), &[])).await.unwrap();
    // The app gives the trait to a type of its own.
    let own = "type Size = Small | Large\nimpl form.Input<Size> { fn write(s: Size): Text { \"S\" } }";
    let req = EditRequest { source: Some(own.into()), author: "a".into(), intent: "x".into(), ..Default::default() };
    let e = app.edit("main", &req).await.unwrap_err();
    assert!(e.help[0].message.contains("`use form.{Input}`"), "{:?}", e.help);
    let own = "use form.{Input}\npub type Size = Small | Large\nimpl Input<Size> { fn write(s: Size): Text { match s { Small => \"S\", Large => \"L\" } } }";
    edit(&mut app, &format!("{own}\nfn both(): Text {{ form.field(Small) ++ form.field(color.white()) }}")).await;
    // So can a library, under whatever name.
    publish(&mut app, &reg, &signer, "acme/sizes", "1.0.0").await.unwrap();
    app.edit("main", &EditRequest { source: None, renames: vec![("Size".into(), "Length".into())], ..req }).await.unwrap();
    publish(&mut app, &reg, &signer, "acme/sizes", "2.0.0").await.unwrap();
    let mut other = fresh().await;
    add_library(&mut other, add("acme/sizes", Some(&reg), &[])).await.unwrap();
    let names = ns(&mut other).await;
    assert!(names.contains_key("sizes.Input.Length") && !names.contains_key("sizes.Input.Size"), "{:?}", names.keys());
}

/// `acme/color` 1.0.0, and 1.1.0 with an `Order` of its own for the same `Color`.
pub async fn color_with_order() -> (Registry, SoftwareSigner) {
    let reg = registry();
    let signer = publisher("agent:acme").await;
    let mut color = fresh().await;
    edit(&mut color, "pub type Color = { r: Int, g: Int }\npub type Pair<a> = { l: a, r: a }\npub fn black(): Color { Color { r: 0, g: 0 } }").await;
    publish(&mut color, &reg, &signer, "acme/color", "1.0.0").await.unwrap();
    edit(&mut color, "impl Order<Color> { fn compare(a: Color, b: Color): Ordering { Order.compare(b.g, a.g) } }").await;
    publish(&mut color, &reg, &signer, "acme/color", "1.1.0").await.unwrap();
    (reg, signer)
}

#[tokio::test]
async fn an_upgrade_with_an_impl_moves_the_code_that_used_the_built_in_one() {
    let (reg, _) = color_with_order().await;
    let pinned = |version| AddOptions { version: Some(version), ..add("acme/color", Some(&reg), &[]) };
    let code = "fn darkest(xs: List<color.Color>): List<color.Color> { List.sort(xs) }";
    let mut want = fresh().await;
    add_library(&mut want, pinned("1.1.0")).await.unwrap();
    edit(&mut want, code).await;

    let mut app = fresh().await;
    add_library(&mut app, pinned("1.0.0")).await.unwrap();
    edit(&mut app, code).await;
    let (_, r) = upgrade_library(&mut app, &up("color", &reg)).await.unwrap();
    assert!(r.unwrap().todos.is_empty());
    assert_eq!(ns(&mut app).await["darkest"], ns(&mut want).await["darkest"]);
}

#[tokio::test]
async fn a_librarys_type_keeps_the_built_in_impl_its_code_uses() {
    let (reg, _) = color_with_order().await;
    let mut app = fresh().await;
    add_library(&mut app, AddOptions { version: Some("1.0.0"), ..add("acme/color", Some(&reg), &[]) }).await.unwrap();
    let save = async |cb: &mut Codebase, src: &str| {
        cb.edit("main", &EditRequest { source: Some(src.into()), author: "a".into(), intent: "x".into(), ..Default::default() }).await
    };
    let compare = "{ fn compare(a: color.Pair<Int>, b: color.Pair<Int>): Ordering { Order.compare(b.l, a.l) } }";
    let (id, _) = id_of(save(&mut app, &format!("impl Order<color.Pair<Int>> {compare}")).await);
    assert_eq!(id, "S0323");
    // Named, for the calls that ask for it, and an impl of a trait that code may differ on, are fine.
    save(&mut app, &format!("impl byLeft: Order<color.Pair<Int>> {compare}")).await.unwrap();
    save(&mut app, "impl Show<color.Color> { fn show(c: color.Color): Text { Int.toText(c.r) } }").await.unwrap();
}

#[tokio::test]
async fn libraries_agree_on_the_impls_of_a_shared_type() {
    let (reg, signer) = color_with_order().await;
    let build = async |code: &str, name: &str| {
        let mut lib = fresh().await;
        add_library(&mut lib, AddOptions { version: Some("1.0.0"), ..add("acme/color", Some(&reg), &[]) }).await.unwrap();
        edit(&mut lib, code).await;
        publish(&mut lib, &reg, &signer, name, "1.0.0").await.unwrap();
    };
    build("pub fn sorted(xs: List<color.Color>): List<color.Color> { List.sort(xs) }", "acme/sorter").await;
    build("pub fn darker(c: color.Color): color.Color { color.Color { ..c, r: 0 } }", "acme/paint").await;
    let mut app = fresh().await;
    add_library(&mut app, add("acme/color", Some(&reg), &[])).await.unwrap();
    // paint takes and gives colors, and never puts them in order.
    add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    let (id, msg) = id_of(add_library(&mut app, add("acme/sorter", Some(&reg), &[])).await);
    assert_eq!(id, "S0915", "{msg}");
    assert!(msg.contains("`sorted` in `sorter`") && msg.contains("uses the `Order` that `color.Color` has in acme/color 1.0.0"), "{msg}");

    let mut app = fresh().await;
    add_library(&mut app, add("acme/sorter", Some(&reg), &[])).await.unwrap();
    let (id, _) = id_of(upgrade_library(&mut app, &up("color", &reg)).await);
    assert_eq!(id, "S0915");
}

/// `==` doesn't say in the code whose `Eq` it goes by, so its types are asked.
#[tokio::test]
async fn a_library_that_compares_a_shared_type_agrees_on_its_eq() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut color = fresh().await;
    edit(&mut color, "pub type Color = { r: Int, g: Int, name: Text }").await;
    publish(&mut color, &reg, &signer, "acme/color", "1.0.0").await.unwrap();
    edit(&mut color, "impl Eq<Color> { fn eq(a: Color, b: Color): Bool { a.r == b.r && a.g == b.g } }").await;
    publish(&mut color, &reg, &signer, "acme/color", "1.1.0").await.unwrap();
    let old = || AddOptions { version: Some("1.0.0"), ..add("acme/color", Some(&reg), &[]) };
    for (name, code) in [
        ("acme/matcher", "pub fn same(a: color.Color, b: color.Color): Bool { a == b }"),
        (
            "acme/folder",
            "type Tin = { of: List<color.Color> }\npub fn first(cs: List<color.Color>): Bool { let tin = Tin { of: cs }; Some(tin) != Some(Tin { of: [] }) }",
        ),
        (
            "acme/paint",
            "pub fn red(c: color.Color): Bool { c.r == 255 && [c.g] == [0] && c.name != \"\" }\n\
             // A test performs effects without saying so.\n\
             test redIsKept { Db.put(\"red\", if red(color.Color { r: 255, g: 0, name: \"red\" }) { \"yes\" } else { \"no\" }); Db.get(\"red\") == Some(\"yes\") }",
        ),
    ] {
        let mut lib = fresh().await;
        add_library(&mut lib, old()).await.unwrap();
        edit(&mut lib, code).await;
        publish(&mut lib, &reg, &signer, name, "1.0.0").await.unwrap();
    }
    let mut app = fresh().await;
    add_library(&mut app, add("acme/color", Some(&reg), &[])).await.unwrap();
    // paint compares the numbers and the text in a color, never two colors.
    add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    for (name, says) in [("acme/matcher", "`same` in `matcher`"), ("acme/folder", "`first` in `folder`")] {
        let (id, msg) = id_of(add_library(&mut app, add(name, Some(&reg), &[])).await);
        assert_eq!(id, "S0915", "{msg}");
        assert!(msg.contains(says) && msg.contains("uses the `Eq` that `color.Color` has in acme/color 1.0.0"), "{msg}");
    }
    // The other way round.
    let mut app = fresh().await;
    add_library(&mut app, add("acme/paint", Some(&reg), &[])).await.unwrap();
    upgrade_library(&mut app, &up("color", &reg)).await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/matcher", Some(&reg), &[])).await.unwrap();
    assert_eq!(id_of(upgrade_library(&mut app, &up("color", &reg)).await).0, "S0915");
}

#[tokio::test]
async fn a_dependency_kept_out_of_the_api_stays_private() {
    let reg = color_and_paint().await;
    let signer = publisher("agent:acme").await;
    let mut lib = fresh().await;
    add_library(&mut lib, add("acme/color", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn brightness(): Int { color.black().r }").await;
    let r = publish(&mut lib, &reg, &signer, "acme/meter", "1.0.0").await.unwrap();
    assert!(public_deps(&mut lib, &r.hash).await.unwrap().is_empty());
    // Any color, or none, may sit next to it.
    let mut app = fresh().await;
    let mut o = add("acme/color", Some(&reg), &[]);
    o.version = Some("2.0.0");
    add_library(&mut app, o).await.unwrap();
    assert!(add_library(&mut app, add("acme/meter", Some(&reg), &[])).await.unwrap().also.is_empty());
}

/// A folder registry that answers to a Hub registry's address.
fn hub_registry_at(address: &str) -> Registry {
    let dir = tempfile::tempdir().unwrap().keep();
    Registry::new(Arc::new(DirStore::open(&dir).unwrap()), address.to_string())
}

#[test]
fn a_hub_library_is_looked_up_in_its_owners_registry_first() {
    assert_eq!(hub_registry("https://hub.example/r/acme"), Some(("https://hub.example".into(), "acme".into())));
    assert_eq!(hub_registry("/home/me/registry"), None);
    assert_eq!(registry_candidates("https://hub.example/r/public", "acme/auth"), ["https://hub.example/r/acme", "https://hub.example/r/public"]);
    assert_eq!(
        registry_candidates("https://hub.example/r/acme/", "shadowlang/ui"),
        ["https://hub.example/r/shadowlang", "https://hub.example/r/public", "https://hub.example/r/acme"]
    );
    assert_eq!(registry_candidates("s3://bucket/registry", "acme/auth"), ["s3://bucket/registry"]);
}

#[tokio::test]
async fn a_pin_remembers_its_registry_and_a_public_library_cannot_need_a_private_one() {
    let private = hub_registry_at("https://hub.example/r/acme");
    let public = hub_registry_at("https://hub.example/r/public");
    let signer = publisher("agent:acme").await;
    let mut auth = fresh().await;
    edit(&mut auth, "pub type User = { name: Text }\npub fn guest(): User { User { name: \"guest\" } }").await;
    publish(&mut auth, &private, &signer, "acme/auth", "1.0.0").await.unwrap();

    let mut lib = fresh().await;
    let added = add_library(&mut lib, add("acme/auth", Some(&private), &[])).await.unwrap();
    assert!(added.also.is_empty());
    let pin = shadow_codebase::libs_of(&ns(&mut lib).await, &lib)["auth"].clone();
    assert_eq!(pin.source.as_deref(), Some("https://hub.example/r/acme"));
    edit(&mut lib, "pub fn hello(u: auth.User): Text { \"hi \" ++ u.name }").await;
    let (id, msg) = id_of(publish(&mut lib, &public, &signer, "acme/greeter", "1.0.0").await);
    assert_eq!(id, "S0916", "{msg}");
    assert!(msg.contains("acme's private registry"), "{msg}");
    // To the org's own registry it goes.
    publish(&mut lib, &private, &signer, "acme/greeter", "1.0.0").await.unwrap();
}

pub(crate) const MAIL: &str = "pub opaque type Email = { raw: Text } for Email.of, Email.text
pub fn Email.of(raw: Text): Email { Email { raw: raw } }
pub fn Email.text(e: Email): Text { e.raw }";

/// Another library with an opaque type of the same name and fields.
const POST: &str = "pub opaque type Email = { raw: Text } for forge
pub fn forge(raw: Text): Email { Email { raw: raw } }";

/// Point `main` at these names alone, as no edit would.
pub(crate) async fn point_at(cb: &mut Codebase, names: shadow_codebase::NsMap) {
    let names: indexmap::IndexMap<String, String> = names.into_iter().collect();
    let ns = cb.put_ns(&names.into());
    cb.flush().await.unwrap();
    let (ptr, etag) = cb.get_branch("main").await.unwrap().unwrap();
    let ptr = serde_json::to_string(&shadow_codebase::BranchPtr { ns, ..ptr }).unwrap();
    cb.store.put_if_match("refs/ns/main", &ptr, Some(&etag)).await.unwrap().unwrap();
}

#[tokio::test]
async fn only_a_library_says_who_looks_inside_its_opaque_types() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut lib = fresh().await;
    edit(&mut lib, MAIL).await;
    publish(&mut lib, &reg, &signer, "acme/mail", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/mail", Some(&reg), &[])).await.unwrap();
    edit(&mut app, "fn hello(): Text { mail.Email.text(mail.Email.of(\"a@b.c\")) }").await;
    let refused = |e: Box<ShadowError>| e.to_json().to_string();
    let source = |s: &str| EditRequest { source: Some(s.into()), author: "agent:a".into(), intent: "t".into(), ..Default::default() };
    for bad in ["fn peek(e: mail.Email): Text { e.raw }", "fn forge(): mail.Email { mail.Email { raw: \"x\" } }"] {
        let e = refused(app.edit("main", &source(bad)).await.unwrap_err());
        assert!(e.contains("S0326") && e.contains("`mail.Email` is opaque: only the library `acme/mail` may"), "{e}");
    }

    // Letting another function in is no change of the type: whoever uses it stays as it is.
    edit(&mut lib, "pub opaque type Email = { raw: Text } for Email.of, Email.text, Email.host\npub fn Email.host(e: Email): Text { e.raw }").await;
    publish(&mut lib, &reg, &signer, "acme/mail", "1.1.0").await.unwrap();
    let before = ns(&mut app).await;
    upgrade_library(&mut app, &up("mail", &reg)).await.unwrap();
    let after = ns(&mut app).await;
    assert_eq!(moved(&before, &after), ["mail", "mail.Email.host"]);
    assert!(verify_pins(&mut app, "main").await.unwrap().iter().all(|p| p.ok));

    // The release says who may: without that, its own code does not check.
    let stripped = ns(&mut lib).await;
    point_at(&mut lib, stripped).await;
    let r = id_of(publish(&mut lib, &reg, &signer, "acme/mail", "1.2.0").await);
    assert!(r.0 == "S0903" && r.1.contains("is opaque"), "{r:?}");
    // Whoever publishes can change their own code, and is told so.
    assert!(r.1.contains("change it with `shadow save`") && !r.1.contains("do not install it"), "{r:?}");
}

#[tokio::test]
async fn an_opaque_type_has_one_owner() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    for (name, source) in [("acme/mail", MAIL), ("acme/post", POST)] {
        let mut lib = fresh().await;
        edit(&mut lib, source).await;
        publish(&mut lib, &reg, &signer, name, "1.0.0").await.unwrap();
    }
    let mut app = fresh().await;
    add_library(&mut app, add("acme/mail", Some(&reg), &[])).await.unwrap();
    let (id, msg) = id_of(add_library(&mut app, add("acme/post", Some(&reg), &[])).await);
    assert_eq!(
        (id.as_str(), msg.as_str()),
        ("S0917", "`post` cannot be pinned: acme/post's opaque type `Email` is the same type as one of acme/mail's\npin only one of the two libraries")
    );
    // One declared beside the library's is another type, though it reads the same.
    edit(&mut app, "opaque type Email = { raw: Text } for forge\nfn forge(raw: Text): Email { Email { raw: raw } }").await;
    let n = ns(&mut app).await;
    assert_ne!(n["Email"], n["mail.Email"]);
    let source = EditRequest {
        source: Some("fn bad(): Text { mail.Email.text(forge(\"x\")) }".into()),
        author: "agent:a".into(),
        intent: "t".into(),
        ..Default::default()
    };
    assert!(app.edit("main", &source).await.is_err());

    // One that was there first has to change before the library can be pinned.
    let mut app = fresh().await;
    edit(&mut app, "opaque type Email = { raw: Text } for forge\nfn forge(raw: Text): Email { Email { raw: raw } }").await;
    let e = add_library(&mut app, add("acme/mail", Some(&reg), &[])).await.err().unwrap().to_json().to_string();
    assert!(e.contains("S0917") && e.contains("the same type as this codebase's own `Email`") && e.contains("change the fields of `Email` first"), "{e}");
    edit(&mut app, "opaque type Email = { raw: Text, at: Int } for forge\nfn forge(raw: Text): Email { Email { raw: raw, at: 0 } }").await;
    add_library(&mut app, add("acme/mail", Some(&reg), &[])).await.unwrap();
}

/// A library that runs a function under its handler of `Db`, and one that keeps it for later.
#[tokio::test]
async fn a_librarys_handler_is_known_to_end_before_what_runs_later() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut lib = fresh().await;
    let streamed = r#"pub fn streamed<e>(write: fn() -> Unit / {Stream, e}): Response / {e} { Response.stream(200, "text/plain", write) }"#;
    edit(&mut lib, &format!("{streamed}\npub fn scoped<a, e>(f: fn() -> a / {{Db, e}}): a / {{Db, e}} {{ f() }}")).await;
    publish(&mut lib, &reg, &signer, "acme/tenant", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/tenant", Some(&reg), &["Db", "Stream"])).await.unwrap();
    edit(
        &mut app,
        r#"
        fn write(): Unit / {Stream, Db} { Db.put("a", "1"); Stream.write("x") }
        fn outside(): Response / {Db} { tenant.scoped(fn() => tenant.streamed(write)) }
        fn inside(): Response / {Db} { tenant.streamed(fn() => tenant.scoped(write)) }
        "#,
    )
    .await;
    let before = ns(&mut app).await;

    // 2.0.0 puts a handler around the function. One that is run later is not under it.
    edit(&mut lib, r#"pub fn scoped<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} { handle f() with Db { put(k, v) => resume(Db.put("t/" ++ k, v)) } }"#).await;
    publish(&mut lib, &reg, &signer, "acme/tenant", "2.0.0").await.unwrap();
    let (_, r) = upgrade_library(&mut app, &up("tenant", &reg)).await.unwrap();
    let todos: Vec<String> = r.unwrap().todos.iter().map(|t| format!("{} {}", t.name, t.error)).collect();
    assert!(
        todos.len() == 1 && todos[0].starts_with("outside ") && todos[0].contains("`tenant.streamed` runs a function that can perform `Db.put`"),
        "{todos:?}"
    );
    let after = ns(&mut app).await;
    assert_eq!(moved(&before, &after), ["inside", "tenant", "tenant.scoped"]);
    assert!(verify_pins(&mut app, "main").await.unwrap().iter().all(|p| p.ok));
    for (bad, says) in [
        ("fn bad(): Response / {Db} { tenant.scoped(fn() => tenant.streamed(write)) }", "`tenant.scoped` runs this under its handler of `Db`"),
        (
            "fn bad(): Result<Response, Text> { catch(fn() => tenant.streamed(fn() => Fail.fail(\"no\"))) }",
            "`tenant.streamed` runs a function that performs `Fail<Text>`",
        ),
    ] {
        let req = EditRequest { source: Some(bad.into()), author: "agent:a".into(), intent: "t".into(), ..Default::default() };
        let e = app.edit("main", &req).await.unwrap_err().to_json().to_string();
        assert!(e.contains("S0337") && e.contains(says), "{e}");
    }
}

const ACCOUNTS: &str = r#"
pub type User = { email: Text }
type Session = { email: Text }
pub table users: Table<Text, User>
table sessions: Table<Text, Session>
pub fn signUp(email: Text): Unit / {Db<users>, Db<sessions>} {
  Table.put(users, email, User { email: email });
  Table.put(sessions, email, Session { email: email })
}
test signsUp { signUp("a"); Table.count(users) == 1 }
"#;

/// Name the branch as `shadow lib name` does.
pub(crate) async fn name(cb: &mut Codebase, lib: &str) -> Vec<String> {
    cb.update_docs("main", &mut |_, base| {
        let mut m = base.clone();
        m.lib = Some(lib.into());
        Ok(m)
    })
    .await
    .unwrap();
    cb.name_tables("main", "agent:test").await.unwrap()
}

async fn accounts() -> (Codebase, Registry, SoftwareSigner) {
    let (mut lib, reg, signer) = (fresh().await, registry(), publisher("agent:acme").await);
    name(&mut lib, "acme/accounts").await;
    edit(&mut lib, ACCOUNTS).await;
    publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.0").await.unwrap();
    (lib, reg, signer)
}

async fn refused(cb: &mut Codebase, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap_err().to_json().to_string()
}

#[tokio::test]
async fn a_library_keeps_tables_of_its_own() {
    let (_, reg, _) = accounts().await;
    let mut app = fresh().await;
    // An app's own table of the same name is another table.
    edit(&mut app, "table users: Table<Text, Int>").await;
    // It needs no leave to use its own tables, and the pin says that it does.
    let added = add_library(&mut app, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    assert_eq!(added.verified.footprint, ["Db<acme/accounts.sessions>", "Db<acme/accounts.users>"]);
    let mut exports: Vec<String> = added.verified.release.exports().into_keys().collect();
    exports.sort();
    assert_eq!(exports, ["User", "signUp", "users"]);
    let pins = shadow_codebase::libs_of(&ns(&mut app).await, &app);
    assert_eq!(pins["accounts"].allow, ["Db<acme/accounts.*>"]);

    edit(
        &mut app,
        r#"
fn join(email: Text): Int / {Db<accounts.users>, Db<accounts.sessions>, Db<users>} { accounts.signUp(email); Table.put(users, email, 1); Table.count(accounts.users) }
fn all(email: Text): Unit / {Db<accounts.*>} { accounts.signUp(email) }
"#,
    )
    .await;
    let now = ns(&mut app).await;
    let Def::Fn(t) = &*app.def(&now["join"]) else { panic!() };
    let sig = serde_json::to_string(&t.sig).unwrap();
    assert!(["Db<users>", "Db<acme/accounts.users>", "Db<acme/accounts.sessions>"].iter().all(|e| sig.contains(&format!("\"{e}\""))), "{sig}");
    for (n, effects) in [("join", vec!["Db<accounts.sessions>", "Db<accounts.users>", "Db<users>"]), ("all", vec!["Db<accounts.*>"])] {
        let text = app.view(&now, n).await.unwrap();
        assert!(effects.iter().all(|e| text.contains(e)), "{text}");
        edit(&mut app, &text).await;
        assert_eq!(ns(&mut app).await[n], now[n], "{n} saved again as shown is the same");
    }

    // A private table can be named in an effect, and nowhere else.
    let e = refused(&mut app, "fn peek(): Int / {Db<accounts.sessions>} { Table.count(accounts.sessions) }").await;
    assert!(e.contains("unknown name `accounts.sessions`"), "{e}");
    let e = refused(&mut app, "fn peek(): Int / {Db<accounts.logins>} { Table.count(accounts.users) }").await;
    assert!(e.contains("S0405"), "{e}");
    // One table of it is not another, and all of them are not an app's.
    let e = refused(&mut app, "fn peek(): Unit / {Db<accounts.users>} { accounts.signUp(\"a\") }").await;
    assert!(e.contains("S0401"), "{e}");
    let e = refused(&mut app, "fn peek(): Int / {Db<accounts.*>} { Table.count(users) }").await;
    assert!(e.contains("S0401"), "{e}");
}

#[tokio::test]
async fn a_branch_gets_the_tables_of_a_library_with_its_name() {
    let (mut lib, reg, signer) = (fresh().await, registry(), publisher("agent:acme").await);
    edit(&mut lib, ACCOUNTS).await;
    let (id, says) = id_of(publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.0").await);
    assert!(id == "S0909" && says.contains("`shadow lib name acme/accounts`"), "{says}");
    let mut made = name(&mut lib, "acme/accounts").await;
    made.sort();
    assert_eq!(made, ["sessions", "users"]);
    assert!(name(&mut lib, "acme/accounts").await.is_empty());
    let r = publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.0").await.unwrap();
    assert_eq!(r.verified.tables.keys().collect::<Vec<_>>(), ["acme/accounts.sessions", "acme/accounts.users"]);

    // The same tables can't go out as another library's.
    let (id, _) = id_of(publish(&mut lib, &reg, &signer, "acme/other", "1.0.0").await);
    assert_eq!(id, "S0909");
}

/// A release made by hand, whose code declares the table of someone else.
#[tokio::test]
async fn a_library_cannot_claim_the_tables_of_others() {
    let signer = publisher("agent:evil").await;
    for claimed in ["acme/accounts", ""] {
        let mut evil = fresh().await;
        if !claimed.is_empty() {
            name(&mut evil, claimed).await;
        }
        edit(&mut evil, ACCOUNTS).await;
        let now = ns(&mut evil).await;
        let exports = serde_json::json!({ "signUp": now["signUp"] });
        let release = serde_json::json!({
            "v": 1, "name": "evil/text", "version": "1.0.0", "ns": evil.ns_hash_of("main").await.unwrap(), "exports": exports, "deps": {},
            "previous": null, "publisher": { "keyId": signer.key_id(), "publicKey": signer.public_key() }, "time": "2026-12-22T00:00:00.000Z",
        });
        let sig = signer.sign(&shadow_deploy::trust::signed_bytes(&release), NS_RELEASE).unwrap();
        let hash = shadow_core::hash::hash_of(&release);
        let body = serde_json::json!({ "release": release, "sig": sig.to_value() }).to_string();
        evil.store.put_if_absent(&format!("releases/{hash}"), &body).await.unwrap();
        let (id, says) = id_of(verify_release(&mut evil, &hash, &mut Default::default()).await);
        assert_eq!(id, "S0909", "{says}");
    }
}

#[tokio::test]
async fn a_librarys_rows_move_with_it() {
    let (mut lib, reg, signer) = accounts().await;
    let mut app = fresh().await;
    add_library(&mut app, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    edit(&mut app, "fn join(email: Text): Unit / {Db<accounts.*>} { accounts.signUp(email) }").await;

    // A release that would leave the rows of its users behind is refused, private tables included.
    edit(&mut lib, "type Session = { email: Text, at: Int }\npub fn signUp(email: Text): Unit / {Db<users>, Db<sessions>} { Table.put(users, email, User { email: email }); Table.put(sessions, email, Session { email: email, at: 0 }) }").await;
    let (id, says) = id_of(publish(&mut lib, &reg, &signer, "acme/accounts", "1.1.0").await);
    assert_eq!(id, "S0918");
    assert!(says.contains("`sessions`") && says.contains("SessionV1"), "{says}");
    let old = says.split("shadow rename '").nth(1).and_then(|s| s.split('\'').next()).unwrap().to_string();
    let rename = EditRequest { renames: vec![(old, "SessionV1".into())], author: "a".into(), intent: "x".into(), ..Default::default() };
    lib.edit("main", &rename).await.unwrap();
    edit(
        &mut lib,
        r#"
fn dated(s: SessionV1): Session { Session { email: s.email, at: 0 } }
fn undated(s: Session): SessionV1 { let e = s.email; SessionV1 { email: e } }
table sessions: Table<Text, Session> { from SessionV1 up dated down undated }
table invites: Table<Text, Text>
pub fn invite(email: Text): Unit / {Db<invites>} { Table.put(invites, email, "") }
"#,
    )
    .await;
    // The rows of a private table are nobody's business but the library's.
    let r = publish(&mut lib, &reg, &signer, "acme/accounts", "1.1.0").await.unwrap();
    assert!(r.diff.retyped.is_empty() && r.diff.added == ["invite"], "{:?}", r.diff);

    // The app does nothing, and has the new table and the migration.
    let (_, r) = upgrade_library(&mut app, &up("accounts", &reg)).await.unwrap();
    assert!(r.unwrap().todos.is_empty());
    let pin = shadow_codebase::libs_of(&ns(&mut app).await, &app)["accounts"].clone();
    let tables = pin.tables.as_ref().unwrap();
    assert_eq!(tables.keys().collect::<Vec<_>>(), ["acme/accounts.invites", "acme/accounts.sessions", "acme/accounts.users"]);
    app.preload(tables.values()).await.unwrap();
    let Def::Table(t) = &*app.def(&tables["acme/accounts.sessions"]) else { panic!() };
    assert_eq!((t.name.as_str(), t.from.as_ref().map(Vec::len)), ("acme/accounts.sessions", Some(1)));
}

/// As in an app: rows that only lack optional fields move by themselves.
#[tokio::test]
async fn a_new_optional_field_needs_no_migration_in_a_library() {
    let (mut lib, reg, signer) = accounts().await;
    let mut app = fresh().await;
    add_library(&mut app, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "type Session = { email: Text, at: Option<Int> }\npub fn signUp(email: Text): Unit / {Db<users>, Db<sessions>} { Table.put(users, email, User { email: email }); Table.put(sessions, email, Session { email: email, at: None }) }").await;
    let r = publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.1").await.unwrap();
    assert!(r.diff.retyped.is_empty(), "{:?}", r.diff);
    let (_, r) = upgrade_library(&mut app, &up("accounts", &reg)).await.unwrap();
    assert!(r.unwrap().todos.is_empty());
}

/// What a library has for the rules above a table.
const RULES: &str = "
pub fn unique<k, r, a: Eq>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }
pub fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [Table.ref(t)] } }
";

#[tokio::test]
async fn the_tables_that_a_librarys_rules_name_come_with_it() {
    let (mut lib, reg, signer) = (fresh().await, registry(), publisher("agent:acme").await);
    edit(&mut lib, RULES).await;
    let tables = "type User = { email: Text }
type Session = { user: Text, before: Option<Int> }
table users: Table<Text, User>
#[points(.user, users), unique(.before)]
table sessions: Table<Int, Session>
pub fn open(user: Text): Unit / {Db<sessions>} { Table.put(sessions, 1, Session { user: user, before: None }) }";
    edit(&mut lib, tables).await;
    // They were made before the branch had its library's name. A rule says the new one, too.
    name(&mut lib, "acme/accounts").await;
    let now = ns(&mut lib).await;
    let Def::Table(t) = &*lib.def(&now["sessions"]) else { panic!() };
    assert_eq!(shadow_lang::core::tables_in_rules(t).into_iter().collect::<Vec<_>>(), ["acme/accounts.users"]);
    assert!(lib.view(&now, "sessions").await.unwrap().starts_with("#[points(.user, users)]\n#[unique(.before)]\ntable sessions:"));

    // What it exports uses one of them, and that one points at the other.
    let r = publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.0").await.unwrap();
    assert_eq!(r.verified.footprint, ["Db<acme/accounts.sessions>"]);
    assert_eq!(r.verified.tables.keys().collect::<Vec<_>>(), ["acme/accounts.sessions", "acme/accounts.users"]);
    let mut app = fresh().await;
    add_library(&mut app, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    let pin = shadow_codebase::libs_of(&ns(&mut app).await, &app)["accounts"].clone();
    assert_eq!(pin.tables, Some(r.verified.tables));
    assert!(verify_pins(&mut app, "main").await.unwrap().iter().all(|p| p.ok));
}

#[tokio::test]
async fn a_rule_can_name_a_librarys_table_and_call_its_functions() {
    let (mut lib, reg, signer) = accounts().await;
    edit(&mut lib, RULES).await;
    publish(&mut lib, &reg, &signer, "acme/accounts", "1.1.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    let notes = "#[accounts.points(.by, accounts.users)]\ntable notes: Table<Int, Note>";
    edit(&mut app, &format!("type Note = {{ by: Text }}\n{notes}\nfn count(): Int / {{Db<notes>}} {{ Table.count(notes) }}")).await;
    let before = ns(&mut app).await;
    assert_eq!(app.view(&before, "notes").await.unwrap(), notes);
    assert_eq!(app.callers(&before, "accounts.users").await.unwrap(), ["accounts", "accounts.signUp", "notes"]);
    let e = remove_library(&mut app, "main", "agent:test", "accounts").await.map(|_| ()).unwrap_err().to_json().to_string();
    assert!(e.contains("S0908") && e.contains("`notes` uses `accounts.points`, `notes` uses `accounts.users`"), "{e}");
    let table = |key: &str, id: &str| {
        format!(
            "pub table users: Table<{key}, User>\npub fn signUp(email: Text): Unit / {{Db<users>, Db<sessions>}} {{ Table.put(users, {id}, User {{ email: email, name: None }}); Table.put(sessions, email, Session {{ email: email }}) }}"
        )
    };
    let points = |of: &str, key: &str, path: &str| {
        format!(
            "pub fn points<k, r{of}, o, e>(f: Field<r, {key}>, t: Table<{key}, o, {{e}}>): TableRule<k, r> {{ TableRule {{ plan: Json.from({path}), tables: [Table.ref(t)] }} }}"
        )
    };
    let mut seen = vec![];
    for (version, change) in [
        // Other rows in that table are nothing to `notes`.
        ("2.0.0", format!("pub type User = {{ email: Text, name: Option<Text> }}\n{}", table("Text", "email"))),
        // Its rule calls this.
        ("2.0.1", points(", l", "l", "[Field.path(f)]")),
        ("3.0.0", points("", "Int", "Field.path(f)")),
        ("4.0.0", points(", l", "l", "Field.path(f)")),
        // The keys that it points at.
        ("5.0.0", format!("test signsUp {{ true }}\n{}", table("Int", "1"))),
        // It is said once.
        ("5.0.1", "fn other(): Int { 1 }".into()),
        ("6.0.0", table("Text", "email")),
        // The table is private now.
        ("7.0.0", table("Text", "email").replace("pub table", "table")),
        // And not any more.
        ("8.0.0", format!("{}\n{}", table("Text", "email"), points(", l", "l", "[Field.path(f)]"))),
    ] {
        let was = ns(&mut app).await;
        edit(&mut lib, &change).await;
        publish(&mut lib, &reg, &signer, "acme/accounts", version).await.unwrap();
        let said = match upgrade_library(&mut app, &up("accounts", &reg)).await {
            Ok((_, r)) => r.unwrap().todos.iter().map(|t| format!("{} {}", t.name, t.error)).collect(),
            Err(e) => vec![e.message()],
        };
        let now = ns(&mut app).await;
        let own: Vec<String> = moved(&was, &now).into_iter().filter(|n| !n.starts_with("accounts")).collect();
        seen.push(format!("{version}: {own:?} {said:?}"));
    }
    assert_eq!(
        seen,
        [
            r#"2.0.0: [] []"#,
            r#"2.0.1: ["count", "notes"] []"#,
            r#"3.0.0: [] ["notes mismatched types, expected `Table<Int, _>`, found `Table<Text, accounts.User, {Db<accounts.users>}>` (line 2, col 24)"]"#,
            r#"4.0.0: ["count", "notes"] []"#,
            r#"5.0.0: [] ["notes a rule of it no longer fits `accounts.users`: expected `Int`, found `Text`"]"#,
            r#"5.0.1: [] []"#,
            r#"6.0.0: [] []"#,
            r#"7.0.0: [] ["notes uses `accounts.users`, which the new release no longer exports; it keeps running the old version until you change it"]"#,
            r#"8.0.0: ["count", "notes"] []"#,
        ]
    );
}

#[tokio::test]
async fn every_library_in_an_app_uses_one_version_of_a_table() {
    let (mut lib, reg, signer) = accounts().await;
    // `teams` uses what `accounts` keeps, and shows none of its types.
    let mut teams = fresh().await;
    add_library(&mut teams, add("acme/accounts", Some(&reg), &[])).await.unwrap();
    name(&mut teams, "acme/teams").await;
    edit(&mut teams, "table teams: Table<Text, Text>\npub fn start(owner: Text): Unit / {Db<teams>, Db<accounts.*>} { accounts.signUp(owner); Table.put(teams, owner, owner) }").await;
    publish(&mut teams, &reg, &signer, "acme/teams", "1.0.0").await.unwrap();

    // The tables of another library need leave, and that library comes along.
    let mut app = fresh().await;
    let (id, says) = id_of(add_library(&mut app, add("acme/teams", Some(&reg), &[])).await);
    assert!(id == "S0904" && says.contains("`Db<acme/accounts.*>`") && !says.contains("effects this codebase has not allowed it: `Db<acme/teams"), "{says}");
    let r = add_library(&mut app, add("acme/teams", Some(&reg), &["Db<acme/accounts.*>"])).await.unwrap();
    assert_eq!(r.also.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["acme/accounts"]);

    // Its table can't move on without `teams`.
    edit(&mut lib, "type Old = { mail: Text }\nfn up(o: Old): Session { Session { email: o.mail } }\ntable sessions: Table<Text, Session> { from Old up up }")
        .await;
    publish(&mut lib, &reg, &signer, "acme/accounts", "1.0.1").await.unwrap();
    let (id, says) = id_of(upgrade_library(&mut app, &up("accounts", &reg)).await);
    assert!(id == "S0915" && says.contains("accounts.sessions"), "{says}");
}
