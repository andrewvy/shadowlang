//! Whose name a library goes by, and the ones that it brings along.

use crate::manage::{add, edit, fresh, id_of, ns, publish, publisher, registry};
use shadow_codebase::Codebase;
use shadow_deploy::keys::SoftwareSigner;
use shadow_libs::*;
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashMap;
use std::sync::Arc;

/// `Color`, with a `black` that is `r` red.
fn color(r: u8) -> String {
    format!("pub type Color = {{ r: Int }}\npub fn black(): Color {{ Color {{ r: {r} }} }}")
}

/// Publish `source` as acme/color.
async fn publish_color(reg: &Registry, by: &SoftwareSigner, version: &str, source: &str) -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, source).await;
    publish(&mut cb, reg, by, "acme/color", version).await.unwrap();
    cb
}

/// Someone's workspace that pins acme/color from `reg` and uses it.
async fn paint(reg: &Registry, source: &str) -> Codebase {
    let mut cb = fresh().await;
    add_library(&mut cb, add("acme/color", Some(reg), &[])).await.unwrap();
    edit(&mut cb, source).await;
    cb
}

const IN_ITS_API: &str = "pub fn same(c: color.Color): color.Color { c }";

/// Put a release in a registry as someone who can write there does, without this toolchain's checks.
async fn copy(from: &Registry, to: &Registry, name: &str) {
    let (version, hash) = from.release_of(name, None).await.unwrap();
    fetch_release(from.store.clone(), to.store.as_ref(), &hash).await.unwrap();
    for key in [format!("pkgs/{name}/owner"), format!("pkgs/{name}/versions/{version}")] {
        to.store.put_if_absent(&key, &from.store.get(&key).await.unwrap().unwrap().body).await.unwrap();
    }
}

fn up<'a>(alias: &'a str, reg: &'a Registry) -> UpgradeOptions<'a> {
    UpgradeOptions { branch: "main", author: "human:me", alias, version: None, registry: Some(reg), allow: None }
}

#[tokio::test]
async fn a_library_brings_another_along_only_under_a_name_its_signer_owns() {
    let (acme, mallory) = (publisher("agent:acme").await, publisher("agent:mallory").await);
    let reg = registry();
    publish_color(&reg, &acme, "1.0.0", &color(0)).await;
    // In a registry of their own, mallory has another acme/color.
    let own = registry();
    publish_color(&own, &mallory, "1.0.0", &color(7)).await;
    let stolen = format!("acme/color 1.0.0 along, signed by {}, but acme/color belongs to {}", mallory.key_id, acme.key_id);
    // Its types may be in the library's API, or it may be out of sight.
    for (name, source) in [("mallory/paint", IN_ITS_API), ("mallory/tint", "pub fn red(): Int { color.black().r }")] {
        let mut lib = paint(&own, source).await;
        let (id, msg) = id_of(publish(&mut lib, &reg, &mallory, name, "1.0.0").await);
        assert!(id == "S0902" && msg.contains(&stolen) && msg.contains("nobody could add it from this registry"), "{msg}");
        publish(&mut lib, &own, &mallory, name, "1.0.0").await.unwrap();
        copy(&own, &reg, name).await;
        let mut app = fresh().await;
        let (id, msg) = id_of(add_library(&mut app, add(name, Some(&reg), &[])).await);
        assert!(id == "S0902" && msg.contains(&format!("{name} 1.0.0 brings {stolen}")), "{msg}");
        assert_eq!(shadow_codebase::libs_of(&ns(&mut app).await, &app).len(), 0);
    }
    // With acme's own release it is fine.
    publish(&mut paint(&reg, IN_ITS_API).await, &reg, &mallory, "mallory/fair", "1.0.0").await.unwrap();
    let added = add_library(&mut fresh().await, add("mallory/fair", Some(&reg), &[])).await.unwrap();
    assert_eq!((added.also[0].name.as_str(), added.also[0].publisher.as_str(), added.also[0].listed), ("acme/color", acme.key_id.as_str(), true));
}

#[tokio::test]
async fn an_upgrade_is_checked_for_the_names_it_brings_too() {
    let (acme, mallory) = (publisher("agent:acme").await, publisher("agent:mallory").await);
    let (reg, own) = (registry(), registry());
    publish_color(&reg, &acme, "1.0.0", &color(0)).await;
    publish_color(&own, &mallory, "1.0.0", &color(7)).await;
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn one(): Int { 1 }").await;
    publish(&mut lib, &own, &mallory, "mallory/paint", "1.0.0").await.unwrap();
    copy(&own, &reg, "mallory/paint").await;
    let mut app = fresh().await;
    add_library(&mut app, add("mallory/paint", Some(&reg), &[])).await.unwrap();
    add_library(&mut lib, add("acme/color", Some(&own), &[])).await.unwrap();
    edit(&mut lib, IN_ITS_API).await;
    publish(&mut lib, &own, &mallory, "mallory/paint", "1.1.0").await.unwrap();
    copy(&own, &reg, "mallory/paint").await;
    let (id, msg) = id_of(upgrade_library(&mut app, &up("paint", &reg)).await);
    assert!(id == "S0902" && msg.contains("mallory/paint 1.1.0 brings acme/color 1.0.0 along"), "{msg}");
}

#[tokio::test]
async fn what_a_library_brings_is_the_release_that_the_registry_has() {
    let acme = publisher("agent:acme").await;
    let (reg, beside) = (registry(), registry());
    publish_color(&reg, &acme, "1.0.0", &color(0)).await;
    // The same key, but not what it published here as 1.0.0, or a version that isn't here.
    for (version, r, id, says) in
        [("1.0.0", 7, "S0902", "brings another acme/color 1.0.0 along"), ("1.1.0", 0, "S0906", "needs acme/color 1.1.0, which the registry at")]
    {
        let beside = if version == "1.0.0" { registry() } else { beside.clone() };
        publish_color(&beside, &acme, version, &color(r)).await;
        let mut lib = paint(&beside, IN_ITS_API).await;
        let (got, msg) = id_of(publish(&mut lib, &reg, &acme, "acme/paint", "1.0.0").await);
        assert!(got == id && msg.contains(says), "{got}: {msg}");
    }
    // A name that was handed on is its new owner's.
    let next = publisher("agent:next").await;
    let mut cb = fresh().await;
    edit(&mut cb, &format!("{}\npub fn white(): Color {{ Color {{ r: 255 }} }}", color(0))).await;
    let handoff =
        PublishOptions { branch: "main", name: "acme/color", version: "1.1.0", registry: &reg, signer: &next, handoff: Some(&acme), time: None, notes: None };
    publish_library(&mut cb, handoff).await.unwrap();
    publish(&mut paint(&reg, IN_ITS_API).await, &reg, &acme, "acme/paint", "1.0.0").await.unwrap();
    let added = add_library(&mut fresh().await, add("acme/paint", Some(&reg), &[])).await.unwrap();
    assert_eq!((added.also[0].version.as_str(), added.also[0].publisher.as_str()), ("1.1.0", next.key_id.as_str()));
}

#[tokio::test]
async fn a_name_that_no_registry_knows_is_whose_the_pin_says() {
    let (acme, mallory) = (publisher("agent:acme").await, publisher("agent:mallory").await);
    let (reg, theirs, own) = (registry(), registry(), registry());
    publish_color(&theirs, &acme, "1.0.0", &color(0)).await;
    publish_color(&own, &mallory, "1.0.0", &color(0)).await;
    publish(&mut paint(&own, IN_ITS_API).await, &reg, &mallory, "mallory/paint", "1.0.0").await.unwrap();
    // Nothing says that it isn't mallory's, so the answer says that nobody was there to ask.
    let added = add_library(&mut fresh().await, add("mallory/paint", Some(&reg), &[])).await.unwrap();
    let said = added.also[0].to_string();
    assert!(!added.also[0].listed && said.contains("no registry here has acme/color") && said.contains(&mallory.key_id), "{said}");
    // An app that has acme's own knows better.
    let mut app = fresh().await;
    add_library(&mut app, add("acme/color", Some(&theirs), &[])).await.unwrap();
    let (id, msg) = id_of(add_library(&mut app, add("mallory/paint", Some(&reg), &[])).await);
    assert!(id == "S0902" && msg.contains(&format!("acme/color belongs to {}", acme.key_id)), "{msg}");
}

#[tokio::test]
async fn a_registry_answers_a_name_with_a_release_of_that_name() {
    let mallory = publisher("agent:mallory").await;
    let reg = registry();
    publish_color(&reg, &mallory, "1.0.0", &color(7)).await;
    let (_, hash) = reg.release_of("acme/color", None).await.unwrap();
    reg.store.put_if_absent("pkgs/mallory/paint/versions/1.0.0", &format!("\"{hash}\"")).await.unwrap();
    let (id, msg) = id_of(add_library(&mut fresh().await, add("mallory/paint", Some(&reg), &[])).await);
    assert!(id == "S0902" && msg.contains("answered mallory/paint with acme/color"), "{msg}");
}

/// The registries of one Hub, by their addresses.
fn hub(names: &[&str]) -> HashMap<String, Registry> {
    let at = |n: &&str| format!("https://hub.example/r/{n}");
    let plain: HashMap<String, Registry> = names.iter().map(|n| (at(n), Registry::new(Arc::new(MemoryStore::new()) as Arc<dyn ObjectStore>, at(n)))).collect();
    let all = plain.clone();
    plain
        .into_iter()
        .map(|(url, r)| {
            (url, {
                let all = all.clone();
                r.opening(move |u| all.get(u).cloned())
            })
        })
        .collect()
}

#[tokio::test]
async fn on_a_hub_a_names_own_registry_and_the_public_one_say_whose_it_is() {
    let (acme, mallory) = (publisher("agent:acme").await, publisher("agent:mallory").await);
    for home in ["acme", "public"] {
        let hub = hub(&["acme", "public", "mallory"]);
        let at = |n: &str| &hub[&format!("https://hub.example/r/{n}")];
        publish_color(at(home), &acme, "1.0.0", &color(0)).await;
        assert_eq!(at("mallory").home_of("acme/color").await.r#where, at(home).r#where);
        let own = registry();
        publish_color(&own, &mallory, "1.0.0", &color(7)).await;
        publish(&mut paint(&own, IN_ITS_API).await, &own, &mallory, "mallory/paint", "1.0.0").await.unwrap();
        // mallory's own registry holds only mallory's libraries, and knows nothing of acme.
        copy(&own, at("mallory"), "mallory/paint").await;
        let from = at("public").home_of("mallory/paint").await;
        assert_eq!(from.r#where, at("mallory").r#where);
        let from = &hub[&from.r#where];
        let (id, msg) = id_of(add_library(&mut fresh().await, add("mallory/paint", Some(from), &[])).await);
        assert!(id == "S0902" && msg.contains("acme/color belongs to"), "{home}: {msg}");
    }
}
