//! Which impl code goes by where a trait has several for a type: the codebase's own, or else that of
//! a library that has neither the type nor the trait, or else that of the library that has one of
//! them. Whoever wrote one from outside did so when there was none, and what works goes on as it is
//! when a later release brings one.

use crate::manage::{add, delete, edit, fresh, id_of, ns, publish, publisher, registry, up};
use shadow_codebase::{Codebase, EditRequest, EditResult};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::keys::SoftwareSigner;
use shadow_libs::*;

const MONEY: &str = "pub opaque type Money = { cents: Int } for of, cents
pub fn of(cents: Int): Money { Money { cents: cents } }
pub fn cents(m: Money): Int { m.cents }";

/// A `Show` and an `Encode` for `ty`, which write `by` before the amount that `cents` gives.
fn impls(ty: &str, by: &str, cents: &str) -> String {
    format!(
        "impl Show<{ty}> {{ fn show(m: {ty}): Text {{ \"{by} \" ++ Int.toText({cents}(m)) }} }}
impl Encode<{ty}> {{ fn encode(m: {ty}): Text {{ \"{by} \" ++ Int.toText({cents}(m)) }} }}"
    )
}

const CODE: &str = "fn shown(): Text { Show.show(money.of(5)) }
fn written(): Json { Json.from([money.of(7)]) }
fn both(): Text { shown() ++ Json.canonical(written()) }";

/// What `CODE` defines.
const NAMES: [&str; 3] = ["shown", "written", "both"];

/// acme/money 1.0.0, and 1.1.0 with a `Show` and an `Encode` for the same `Money`.
async fn money() -> (Registry, SoftwareSigner) {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let mut lib = fresh().await;
    edit(&mut lib, MONEY).await;
    publish(&mut lib, &reg, &signer, "acme/money", "1.0.0").await.unwrap();
    edit(&mut lib, &impls("Money", "lib", "cents")).await;
    publish(&mut lib, &reg, &signer, "acme/money", "1.1.0").await.unwrap();
    (reg, signer)
}

/// A codebase that pins this release of acme/money, with these sources.
async fn app(reg: &Registry, version: &str, sources: &[&str]) -> Codebase {
    let mut cb = fresh().await;
    add_library(&mut cb, AddOptions { version: Some(version), ..add("acme/money", Some(reg), &[]) }).await.unwrap();
    for src in sources {
        edit(&mut cb, src).await;
    }
    cb
}

/// What these names hold.
async fn held(cb: &mut Codebase, names: &[&str]) -> Vec<String> {
    let ns = ns(cb).await;
    names.iter().map(|n| ns[*n].clone()).collect()
}

async fn upgraded(cb: &mut Codebase, reg: &Registry) -> EditResult {
    upgrade_library(cb, &up("money", reg)).await.unwrap().1.expect("an edit")
}

async fn save(cb: &mut Codebase, src: &str) -> std::result::Result<EditResult, Box<shadow_core::error::ShadowError>> {
    cb.edit("main", &EditRequest { source: Some(src.into()), author: "a".into(), intent: "x".into(), ..Default::default() }).await
}

fn todos(r: &EditResult) -> Vec<&str> {
    let mut names: Vec<&str> = r.todos.iter().map(|t| t.name.as_str()).collect();
    names.sort();
    names
}

/// The warnings about one impl that takes the place of another.
fn shadowed(r: &EditResult) -> Vec<String> {
    let of = r.warnings.iter().filter(|w| w["lint"] == "shadowed_impl");
    let mut out: Vec<String> = of.map(|w| format!("{}\n{}", w["message"].as_str().unwrap(), w["help"][0]["message"].as_str().unwrap())).collect();
    out.sort();
    out
}

/// The changes of `main` applied from nothing give what it holds.
async fn replays(cb: &mut Codebase) {
    let (ptr, _) = cb.get_branch("main").await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let again = cb.materialize(&heads).await.unwrap();
    assert_eq!(again, cb.get_ns(&ptr.ns).await.unwrap());
}

#[tokio::test]
async fn an_own_impl_stays_in_use_until_it_is_deleted() {
    let (reg, _) = money().await;
    let own = impls("money.Money", "app", "money.cents");
    let theirs = held(&mut app(&reg, "1.1.0", &[CODE]).await, &NAMES).await;

    let mut cb = app(&reg, "1.0.0", &[&own, CODE]).await;
    let mine = held(&mut cb, &NAMES).await;
    assert!(mine.iter().zip(&theirs).all(|(a, b)| a != b));
    let r = upgraded(&mut cb, &reg).await;
    assert!(r.todos.is_empty());
    assert_eq!(held(&mut cb, &NAMES).await, mine);
    let told = shadowed(&r);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[1].contains("`Show.money.Money` takes the place of `money.Show.Money`") && told[1].contains("`shadow delete Show.money.Money`"), "{told:?}");
    assert!(save(&mut cb, CODE).await.unwrap().noop);
    replays(&mut cb).await;

    // It is the same for who starts with the later release.
    let mut late = app(&reg, "1.1.0", &[CODE]).await;
    assert_eq!(shadowed(&edit(&mut late, &own).await).len(), 2);
    edit(&mut late, CODE).await;
    assert_eq!(held(&mut late, &NAMES).await, mine);
    replays(&mut late).await;

    // Without it the library's takes over.
    delete(&mut cb, "Show.money.Money").await;
    assert_eq!(held(&mut cb, &NAMES[..2]).await, [theirs[0].clone(), mine[1].clone()]);
    replays(&mut cb).await;
    delete(&mut cb, "Encode.money.Money").await;
    assert_eq!(held(&mut cb, &NAMES).await, theirs);
    replays(&mut cb).await;
}

/// Where nothing takes its place, an impl that code uses stays.
#[tokio::test]
async fn an_impl_that_nothing_replaces_cannot_be_deleted() {
    let (reg, _) = money().await;
    let mut cb = app(&reg, "1.0.0", &[&impls("money.Money", "app", "money.cents"), CODE]).await;
    let before = ns(&mut cb).await;
    for (name, user) in [("Show.money.Money", "shown"), ("Encode.money.Money", "written")] {
        let req = EditRequest { deletes: vec![name.into()], author: "a".into(), intent: "x".into(), ..Default::default() };
        let e = cb.edit("main", &req).await.map(|_| ()).unwrap_err().to_json().to_string();
        assert!(e.contains(&format!("{user} uses `{name}`")) && e.contains("so nothing was deleted") && e.contains("`money.Money` is opaque"), "{e}");
    }
    assert_eq!(ns(&mut cb).await, before);
    // Both go with the code.
    let deletes = NAMES.iter().chain(&["Show.money.Money", "Encode.money.Money"]).map(|n| n.to_string()).collect();
    let r = cb.edit("main", &EditRequest { deletes, author: "a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    assert!(r.todos.is_empty());
    replays(&mut cb).await;
}

/// An own impl can be the very code that the library brings later.
#[tokio::test]
async fn an_impl_that_reads_like_the_librarys_can_be_deleted() {
    let (reg, _) = money().await;
    let own = impls("money.Money", "lib", "money.cents");
    let mut cb = app(&reg, "1.0.0", &[&own, CODE]).await;
    upgraded(&mut cb, &reg).await;
    let names = ["shown", "written", "both", "money.Show.Money", "money.Encode.Money"];
    let before = held(&mut cb, &names).await;
    assert_eq!(held(&mut cb, &["Show.money.Money", "Encode.money.Money"]).await, before[3..]);
    for name in ["Show.money.Money", "Encode.money.Money"] {
        delete(&mut cb, name).await;
        assert_eq!(held(&mut cb, &names).await, before);
        replays(&mut cb).await;
    }
    // From now on the code follows the library.
    let ns = ns(&mut cb).await;
    assert_eq!(cb.callers(&ns, "money.Show.Money").await.unwrap().iter().filter(|n| !n.starts_with("money")).collect::<Vec<_>>(), ["shown"]);
}

/// acme/<name> 1.0.0, which gives acme/money 1.0.0's type a `Show` that writes `by`.
async fn between(reg: &Registry, signer: &SoftwareSigner, name: &str, by: &str) {
    let code = format!("pub fn {name}(m: money.Money): Text {{ Show.show(m) }}");
    let mut lib = app(reg, "1.0.0", &[impls("money.Money", by, "money.cents").lines().next().unwrap(), &code]).await;
    publish(&mut lib, reg, signer, &format!("acme/{name}"), "1.0.0").await.unwrap();
}

#[tokio::test]
async fn a_library_between_two_others_comes_before_theirs() {
    let (reg, signer) = money().await;
    between(&reg, &signer, "euro", "euro").await;
    between(&reg, &signer, "yen", "yen").await;
    let shown = CODE.lines().next().unwrap();
    let theirs = held(&mut app(&reg, "1.1.0", &[shown]).await, &["shown"]).await;

    let mut cb = app(&reg, "1.0.0", &[]).await;
    add_library(&mut cb, add("acme/euro", Some(&reg), &[])).await.unwrap();
    edit(&mut cb, shown).await;
    let euro = held(&mut cb, &["shown"]).await;
    let r = upgraded(&mut cb, &reg).await;
    assert!(r.todos.is_empty());
    let told = shadowed(&r);
    assert!(told.len() == 1 && told[0].contains("`euro.Show.money.Money` takes the place of `money.Show.Money`"), "{told:?}");
    assert!(told[0].contains("write an impl here"), "{told:?}");
    assert_eq!(held(&mut cb, &["shown"]).await, euro);
    assert_ne!(euro, theirs);

    // Two of them say different things, and neither comes first. One written here does.
    let (id, msg) = id_of(add_library(&mut cb, add("acme/yen", Some(&reg), &[])).await);
    assert_eq!(id, "S0322", "{msg}");
    assert!(msg.contains("`euro.Show.money.Money` and `yen.Show.money.Money`") && msg.contains("`impl Show<money.Money> { ... }`"), "{msg}");
    edit(&mut cb, impls("money.Money", "app", "money.cents").lines().next().unwrap()).await;
    assert_eq!(held(&mut cb, &["shown"]).await, euro, "code may differ on how it shows a value");
    let r = add_library(&mut cb, add("acme/yen", Some(&reg), &[])).await.unwrap().edit;
    let told = shadowed(&r);
    assert!(told.len() == 1 && told[0].contains("`Show.money.Money` takes the place of"), "{told:?}");
    for name in ["money.Show.Money", "euro.Show.money.Money", "yen.Show.money.Money"] {
        assert!(told[0].contains(&format!("`{name}`")), "{told:?}");
    }
    // While both are here, the own one has to stay.
    let req = EditRequest { deletes: vec!["Show.money.Money".into()], author: "a".into(), intent: "x".into(), ..Default::default() };
    assert_eq!(id_of(cb.edit("main", &req).await).0, "S0322");

    // Without the library between them, the code goes by the one that is left.
    remove_library(&mut cb, "main", "a", "yen").await.unwrap();
    delete(&mut cb, "Show.money.Money").await;
    let r = remove_library(&mut cb, "main", "a", "euro").await.unwrap();
    assert!(r.todos.is_empty());
    assert_eq!(held(&mut cb, &["shown"]).await, theirs);
    replays(&mut cb).await;
}

/// A later `Money` that an own impl does not fit: the code that went by it doesn't quietly go by the
/// library's.
#[tokio::test]
async fn an_impl_left_on_an_older_version_of_its_type_is_not_replaced_quietly() {
    let (reg, signer) = money().await;
    let mut lib = app(&reg, "1.1.0", &[]).await;
    remove_library(&mut lib, "main", "a", "money").await.unwrap();
    let next = MONEY.replace("cents: Int }", "cents: Int, in: Text }").replace("cents: cents }", "cents: cents, in: \"EUR\" }").replace("cents(m", "amount(m");
    edit(&mut lib, &format!("{}\n{}", next.replace("for of, cents", "for of, amount"), impls("Money", "lib", "amount"))).await;
    publish(&mut lib, &reg, &signer, "acme/money", "2.0.0").await.unwrap();

    // Whether it is called after the type's name here or after the one that a file imports.
    for (uses, own, name) in [("", "money.Money", "Show.money.Money"), ("use money.{Money}\n", "Money", "Show.Money")] {
        let own = format!("{uses}{}", impls(own, "app", "money.cents"));
        let mut cb = app(&reg, "1.0.0", &[&own, CODE]).await;
        let mine = held(&mut cb, &NAMES).await;
        let r = upgraded(&mut cb, &reg).await;
        let left = ["Encode", "Show"].map(|t| name.replace("Show", t));
        assert_eq!(todos(&r), [&left[0], &left[1], "shown", "written"]);
        let why = |n: &str| r.todos.iter().find(|t| t.name == n).unwrap().error.clone();
        assert!(why(&left[0]).contains("uses `money.cents`, which the new release no longer exports"), "{:?}", r.todos);
        assert!(why("shown").contains(&format!("it uses `{name}`, which is for another version of its type")), "{:?}", r.todos);
        assert_eq!(held(&mut cb, &NAMES).await, mine);
        replays(&mut cb).await;

        // The code is about the new `Money` once it is saved, and says so.
        let (id, msg) = id_of(save(&mut cb, CODE).await);
        assert_eq!(id, "S0507", "{msg}");
        let help = format!("to go by `money.Show.Money` from now on, delete the old one: `shadow delete {name}`");
        assert!(msg.contains(&format!("`shown` uses `{name}`, which stays on its old version")) && msg.contains(&help), "{msg}");
        // Either the old one goes ...
        for n in &left {
            delete(&mut cb, n).await;
        }
        assert_eq!(held(&mut cb, &NAMES).await, mine);
        assert!(save(&mut cb, CODE).await.unwrap().todos.is_empty());
        assert_eq!(held(&mut cb, &NAMES).await, held(&mut app(&reg, "2.0.0", &[CODE]).await, &NAMES).await);
        replays(&mut cb).await;

        // ... or it is written for the new `Money`, and counts again.
        let mut cb = app(&reg, "1.0.0", &[&own, CODE]).await;
        upgraded(&mut cb, &reg).await;
        let own = own.replace("money.cents", "money.amount");
        assert!(save(&mut cb, &format!("{own}\n{CODE}")).await.unwrap().todos.is_empty());
        assert_eq!(held(&mut cb, &NAMES).await, held(&mut app(&reg, "2.0.0", &[&own, CODE]).await, &NAMES).await);
        replays(&mut cb).await;
    }
}

/// All code has to agree on the order of a type, the library's too.
#[tokio::test]
async fn only_its_library_gives_a_type_an_order() {
    let (reg, _) = money().await;
    let mut cb = app(&reg, "1.0.0", &[]).await;
    for (impl_, trait_) in [
        ("Order<money.Money> { fn compare(a: money.Money, b: money.Money): Ordering { Order.compare(money.cents(a), money.cents(b)) } }", "Order"),
        ("Eq<money.Money> { fn eq(a: money.Money, b: money.Money): Bool { money.cents(a) == money.cents(b) } }", "Eq"),
        ("Hash<money.Money> { fn hash(m: money.Money): Int { money.cents(m) } }", "Hash"),
    ] {
        let (id, msg) = id_of(save(&mut cb, &format!("impl {impl_}")).await);
        assert_eq!(id, "S0323", "{msg}");
        assert!(msg.contains(&format!("only its library can give `money.Money` `{trait_}`")), "{msg}");
        save(&mut cb, &format!("impl mine: {impl_}")).await.unwrap();
        delete(&mut cb, "mine").await;
    }
}

/// Code that needs a trait which a library's type doesn't have is told what an app can do about it,
/// and that can be done.
#[tokio::test]
async fn a_trait_that_a_librarys_type_lacks_says_what_an_app_can_do() {
    let (reg, _) = money().await;
    let mut cb = app(&reg, "1.0.0", &[]).await;
    let wrapped = "type Price = { money: money.Money }
impl Eq<Price> { fn eq(a: Price, b: Price): Bool { money.cents(a.money) == money.cents(b.money) } }
impl Order<Price> { fn compare(a: Price, b: Price): Ordering { Order.compare(money.cents(a.money), money.cents(b.money)) } }
impl Hash<Price> { fn hash(p: Price): Int { Hash.hash(money.cents(p.money)) } }";
    let decode =
        "impl Decode<money.Money> { fn decode(j: Json): Result<money.Money, Text> { match Decode.decode(j) { Ok(n) => Ok(money.of(n)), Err(e) => Err(e) } } }";
    let own = impls("money.Money", "app", "money.cents");
    let (show, encode) = own.split_once('\n').unwrap();
    for (uses, says, advice, does) in [
        ("fn f(a: money.Money, b: money.Money): Bool { a == b }", "when two of `money.Money` are equal", "or wrap the type in one of your own", wrapped),
        ("fn f(a: money.Money, b: money.Money): Bool { a < b }", "which of two `money.Money` comes first", "or wrap the type in one of your own", wrapped),
        ("fn f(a: money.Money): Int { Hash.hash(a) }", "how to hash `money.Money`", "or wrap the type in one of your own", wrapped),
        ("fn f(a: money.Money): Text { Show.show(a) }", "how to show `money.Money`", "or write `impl Show<money.Money> { ... }` with those functions", show),
        (
            "fn f(a: money.Money): Json { Json.from(a) }",
            "how to write `money.Money` as JSON",
            "or write `impl Encode<money.Money> { ... }` with those functions",
            encode,
        ),
        (
            "fn f(j: Json): Result<money.Money, HttpError> { Json.decode(j) }",
            "how to read `money.Money` from JSON",
            "or write `impl Decode<money.Money> { ... }` with those functions",
            decode,
        ),
    ] {
        let Err(e) = save(&mut cb, uses).await else { panic!("{uses}") };
        let e = e.to_json().to_string();
        assert!(e.contains("S0321") && e.contains(&format!("its library does not say {says}: ")) && e.contains(advice) && !e.contains("`for` list"), "{e}");
        let uses = if does == wrapped { uses.replace("money.Money", "Price") } else { uses.into() };
        save(&mut cb, &format!("{does}\n{uses}")).await.unwrap();
    }
}

/// A library that shows another one's type in its own way keeps that to itself, once that has an
/// impl: whoever pins both goes on with it.
#[tokio::test]
async fn a_library_exports_no_impl_that_takes_the_place_of_another() {
    let (reg, signer) = money().await;
    let own = impls("money.Money", "shop", "money.cents");
    let code = "pub fn label(m: money.Money): Text { Show.show(m) }";
    let mut shop = app(&reg, "1.0.0", &[&own, code]).await;
    let first = publish(&mut shop, &reg, &signer, "acme/shop", "1.0.0").await.unwrap();
    let names = |r: &PublishResult| r.release.exports().keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&first), ["Encode.money.Money", "Show.money.Money", "label"]);
    upgraded(&mut shop, &reg).await;
    // Whoever used it goes by the other one, so it is a major step to take it away.
    assert_eq!(id_of(publish(&mut shop, &reg, &signer, "acme/shop", "1.0.1").await).0, "S0905");
    let next = publish(&mut shop, &reg, &signer, "acme/shop", "2.0.0").await.unwrap();
    assert_eq!(names(&next), ["label"]);

    let theirs = held(&mut app(&reg, "1.1.0", &[CODE]).await, &NAMES).await;
    let mut cb = app(&reg, "1.1.0", &[CODE]).await;
    let r = add_library(&mut cb, add("acme/shop", Some(&reg), &[])).await.unwrap().edit;
    assert!(shadowed(&r).is_empty());
    assert_eq!(held(&mut cb, &NAMES).await, theirs);
    // With the first release the code went by the shop's.
    let mut cb = app(&reg, "1.1.0", &[CODE]).await;
    let r = add_library(&mut cb, AddOptions { version: Some("1.0.0"), ..add("acme/shop", Some(&reg), &[]) }).await.unwrap().edit;
    assert_eq!(shadowed(&r).len(), 2);
    assert_ne!(held(&mut cb, &["written"]).await, theirs[1..2]);
    let r = upgrade_library(&mut cb, &up("shop", &reg)).await.unwrap().1.unwrap();
    assert!(r.todos.is_empty());
    assert_eq!(held(&mut cb, &NAMES).await, theirs);
    replays(&mut cb).await;
}

/// One side deletes the own impl, and the other writes code that goes by it.
#[tokio::test]
async fn a_merge_goes_by_the_impl_that_is_left() {
    let (reg, _) = money().await;
    let theirs = held(&mut app(&reg, "1.1.0", &[CODE]).await, &NAMES).await;
    for (code_on, deleted_on) in [("main", "x"), ("x", "main")] {
        let mut cb = app(&reg, "1.0.0", &[&impls("money.Money", "app", "money.cents")]).await;
        upgraded(&mut cb, &reg).await;
        cb.fork("main", "x").await.unwrap();
        let req = EditRequest { author: "a".into(), intent: "x".into(), ..Default::default() };
        cb.edit(code_on, &EditRequest { source: Some(CODE.into()), ..req.clone() }).await.unwrap();
        let deletes = vec!["Show.money.Money".into(), "Encode.money.Money".into()];
        cb.edit(deleted_on, &EditRequest { deletes, ..req }).await.unwrap();
        let r = cb.merge("x", "main", "a").await.unwrap();
        assert!(r.todos.is_empty());
        assert_eq!(held(&mut cb, &NAMES).await, theirs, "deleted on {deleted_on}");
        replays(&mut cb).await;
    }
}

/// A trait that is not built in: what one library's code goes by is its own, and another library
/// that brings an impl later doesn't stand in its way.
#[tokio::test]
async fn a_library_goes_on_with_its_own_impl_of_a_librarys_trait() {
    let (reg, signer) = money().await;
    let mut form = fresh().await;
    edit(&mut form, "pub trait Input<a> { fn write(x: a): Text }\npub fn field<a: Input>(x: a): Text { Input.write(x) }").await;
    publish(&mut form, &reg, &signer, "acme/form", "1.0.0").await.unwrap();
    let input = |ty: &str, by: &str| format!("use form.{{Input}}\nimpl Input<{ty}> {{ fn write(_m: {ty}): Text {{ \"{by}\" }} }}");

    let mut till = app(&reg, "1.0.0", &[]).await;
    add_library(&mut till, add("acme/form", Some(&reg), &[])).await.unwrap();
    edit(&mut till, &format!("{}\npub fn line(m: money.Money): Text {{ form.field(m) }}", input("money.Money", "till"))).await;
    publish(&mut till, &reg, &signer, "acme/till", "1.0.0").await.unwrap();
    let mut lib = fresh().await;
    edit(&mut lib, &format!("{MONEY}\n{}", impls("Money", "lib", "cents"))).await;
    add_library(&mut lib, add("acme/form", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, &input("Money", "lib")).await;
    publish(&mut lib, &reg, &signer, "acme/money", "1.2.0").await.unwrap();

    let mut cb = app(&reg, "1.0.0", &[]).await;
    for lib in ["acme/form", "acme/till"] {
        add_library(&mut cb, add(lib, Some(&reg), &[])).await.unwrap();
    }
    edit(&mut cb, "fn mine(): Text { form.field(money.of(5)) ++ till.line(money.of(5)) }").await;
    let before = held(&mut cb, &["mine"]).await;
    let r = upgraded(&mut cb, &reg).await;
    let told = shadowed(&r);
    assert!(told.len() == 1 && told[0].contains("`till.Input.money.Money` takes the place of `money.Input.Money`"), "{told:?}");
    assert_eq!(held(&mut cb, &["mine"]).await, before);
    assert!(verify_pins(&mut cb, "main").await.unwrap().iter().all(|p| p.ok));
    replays(&mut cb).await;
}

#[tokio::test]
async fn a_route_answers_through_the_impl_that_code_goes_by() {
    let (reg, signer) = (registry(), publisher("agent:acme").await);
    let respond = |ty: &str, status: u16| format!("impl Respond<{ty}> {{ fn respond(r: {ty}): Response {{ Response.json({status}, r.cents) }} }}");
    let mut lib = fresh().await;
    edit(&mut lib, "pub type Receipt = { cents: Int }").await;
    publish(&mut lib, &reg, &signer, "acme/shop", "1.0.0").await.unwrap();
    edit(&mut lib, &respond("Receipt", 201)).await;
    publish(&mut lib, &reg, &signer, "acme/shop", "1.1.0").await.unwrap();

    let mut cb = fresh().await;
    add_library(&mut cb, AddOptions { version: Some("1.0.0"), ..add("acme/shop", Some(&reg), &[]) }).await.unwrap();
    edit(&mut cb, &format!("{}\nfn paid(): shop.Receipt {{ shop.Receipt {{ cents: 5 }} }}", respond("shop.Receipt", 202))).await;
    upgrade_library(&mut cb, &up("shop", &reg)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let keys = Keyring::new(dir.path(), cb.store.clone()).unwrap();
    let mut envs = Environments::new(cb, keys, EnvOptions::default());
    envs.create("live", Some([("GET /".to_string(), "paid".to_string())].into_iter().collect()), None, None, "agent:a").await.unwrap();
    for by in ["value Respond.shop.Receipt", "value shop.Respond.Receipt"] {
        let hash = envs.cb.ns_hash_of("main").await.unwrap();
        let (evidence, ..) = envs.evaluate("live", &hash, &PromoteOptions::default()).await.unwrap();
        assert_eq!(evidence.responds.unwrap()[0].impls, [by]);
        if envs.cb.get_ns(&hash).await.unwrap().contains_key("Respond.shop.Receipt") {
            delete(&mut envs.cb, "Respond.shop.Receipt").await;
        }
    }
}
