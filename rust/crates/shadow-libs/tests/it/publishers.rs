//! Releases that a person's passkeys publish: signed, followed, handed over from a key, proposed.

use crate::common::fake::{Alg, Fake, ORIGIN, RP, UP, UV};
use crate::manage::{add, edit, fresh, id_of, publish, publisher, registry};
use serde_json::{Value, json};
use shadow_deploy::keys::Sign;
use shadow_deploy::webauthn::{Assertion, WebAuthnCredential, known_credential};
use shadow_libs::*;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

fn passkey(n: u8) -> Fake {
    Fake { seed: [n; 32], id: vec![n; 8], ..Fake::new(Alg::Es256) }
}

fn cred(k: &Fake) -> WebAuthnCredential {
    known_credential(&crate::common::fake::b64(&k.id), &k.cose_key(), RP, &[ORIGIN.into()]).unwrap()
}

fn sign_with(k: &mut Fake, release: &Value, flags: u8) -> Value {
    let a: Assertion = serde_json::from_value(k.assert(&release_challenge(release), flags)).unwrap();
    signed_with_passkey(release, &a)
}

/// Propose `version` and publish it as a person whose passkeys are `all`, signing with `k`.
async fn approve(cb: &mut shadow_codebase::Codebase, reg: &Registry, version: &str, all: &[WebAuthnCredential], k: &mut Fake) -> Result<Value> {
    let p = propose_library(cb, ProposeOptions { branch: "main", name: "acme/text", version, registry: reg, notes: None }).await?;
    let (_, handoff) = reg.may_sign("acme/text", all).await?;
    let signed = sign_with(k, &release_by_passkeys(&p.proposal.release, all, handoff), UP | UV);
    publish_signed(reg, &signed, &p.proposal.objects).await?;
    Ok(signed)
}

fn up<'a>(reg: &'a Registry) -> UpgradeOptions<'a> {
    UpgradeOptions { branch: "main", author: "human:me", alias: "text", version: None, registry: Some(reg), allow: None }
}

#[tokio::test]
async fn a_person_publishes_with_a_passkey_and_the_next_release_may_name_others() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let (mut laptop, mut phone) = (passkey(1), passkey(2));
    approve(&mut lib, &reg, "1.0.0", &[cred(&laptop)], &mut laptop).await.unwrap();
    let mut app = fresh().await;
    // A pin that takes only releases a person was there to sign takes this one.
    add_library(&mut app, AddOptions { require_human: true, ..add("acme/text", Some(&reg), &[]) }).await.unwrap();

    // The person adds a phone. The laptop's passkey signs the release that names both...
    let both = [cred(&laptop), cred(&phone)];
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
    assert_eq!(id_of(approve(&mut lib, &reg, "1.0.1", &[cred(&phone)], &mut phone).await).0, "S0902");
    approve(&mut lib, &reg, "1.0.1", &both, &mut laptop).await.unwrap();
    // ...and from then on either does, also when the laptop is gone.
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!!\" }").await;
    approve(&mut lib, &reg, "1.0.2", &[cred(&phone)], &mut phone).await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!!!\" }").await;
    assert_eq!(id_of(approve(&mut lib, &reg, "1.0.3", &[cred(&laptop)], &mut laptop).await).0, "S0902");

    let (plan, _) = upgrade_library(&mut app, &up(&reg)).await.unwrap();
    assert_eq!(plan.to.release.version(), "1.0.2");
    add_library(&mut fresh().await, add("acme/text", Some(&reg), &[])).await.unwrap();
}

#[tokio::test]
async fn a_key_hands_its_library_over_once_and_is_not_needed_again() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let key = publisher("agent:acme").await;
    publish(&mut lib, &reg, &key, "acme/text", "1.0.0").await.unwrap();
    let mut app = fresh().await;
    add_library(&mut app, add("acme/text", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;

    let (mut laptop, phone) = (passkey(1), passkey(2));
    let (id, help) = id_of(approve(&mut lib, &reg, "1.0.1", &[cred(&laptop)], &mut laptop).await);
    assert!(id == "S0902" && help.contains("shadow lib handover acme/text"), "{help}");
    // Only the key that publishes it can hand it over.
    let stranger = publisher("agent:else").await;
    assert_eq!(id_of(hand_over(&reg, "acme/text", &stranger, &[cred(&laptop)]).await).0, "S0902");
    hand_over(&reg, "acme/text", &key, &[cred(&laptop)]).await.unwrap();
    // Someone else's passkey gains nothing from it, and one added since still counts beside it.
    assert_eq!(id_of(reg.may_sign("acme/text", &[cred(&phone)]).await).0, "S0902");
    approve(&mut lib, &reg, "1.0.1", &[cred(&laptop), cred(&phone)], &mut laptop).await.unwrap();

    let (plan, _) = upgrade_library(&mut app, &up(&reg)).await.unwrap();
    assert_eq!(plan.to.release.version(), "1.0.1");
    add_library(&mut fresh().await, add("acme/text", Some(&reg), &[])).await.unwrap();
    // The key has retired: a release it signs is refused.
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"?\" }").await;
    let (id, help) = id_of(publish(&mut lib, &reg, &key, "acme/text", "1.0.2").await);
    assert!(id == "S0902" && help.contains("shadow lib propose"), "{help}");
}

#[tokio::test]
async fn a_library_handed_over_again_takes_every_passkey_named_since() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let key = publisher("agent:acme").await;
    publish(&mut lib, &reg, &key, "acme/text", "1.0.0").await.unwrap();
    let mut keys: Vec<Fake> = (1..=6).map(passkey).collect();
    let all: Vec<WebAuthnCredential> = keys.iter().map(cred).collect();
    // Handoffs are listed by hash, so with six to one passkey each the last one is rarely first.
    for one in &all {
        hand_over(&reg, "acme/text", &key, std::slice::from_ref(one)).await.unwrap();
    }
    hand_over(&reg, "acme/text", &key, &all).await.unwrap();
    assert_eq!(reg.may_sign("acme/text", &all).await.unwrap().0, all);
    // One of them alone still may, and its release stands.
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) ++ \"!\" }").await;
    approve(&mut lib, &reg, "1.0.1", &all, &mut keys[5]).await.unwrap();
}

#[tokio::test]
async fn a_passkey_signature_counts_only_as_the_release_says() {
    let mut lib = fresh().await;
    edit(&mut lib, "pub fn shout(t: Text): Text { Text.upper(t) }").await;
    let reg = registry();
    let (mut mine, mut theirs) = (passkey(1), passkey(2));
    let p = propose_library(&mut lib, ProposeOptions { branch: "main", name: "acme/text", version: "1.0.0", registry: &reg, notes: None }).await.unwrap();
    let release = release_by_passkeys(&p.proposal.release, &[cred(&mine)], None);
    let good = sign_with(&mut mine, &release, UP | UV);
    assert_eq!(check_release_signature(&good), Ok(true));

    let refused = |signed: &Value, why: &str| {
        let e = check_release_signature(signed).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    // A touch without a PIN, fingerprint or face.
    refused(&sign_with(&mut mine, &release, UP), "without checking who was there");
    // Another passkey than the ones named, and one that says it is the named one.
    refused(&sign_with(&mut theirs, &release, UP | UV), "does not name");
    let mut posing = Fake { id: mine.id.clone(), ..passkey(2) };
    refused(&sign_with(&mut posing, &release, UP | UV), "does not verify");
    // Signed at another site.
    let mut elsewhere = Fake { origin: "https://evil.test".into(), ..passkey(1) };
    refused(&sign_with(&mut elsewhere, &release, UP | UV), "does not verify");
    // A record changed after it was signed, or whose id is of other passkeys.
    let mut changed = good.clone();
    changed["release"]["version"] = json!("1.0.1");
    refused(&changed, "does not verify");
    let mut renamed = good.clone();
    renamed["release"]["publisher"]["keyId"] = json!("passkeys:00");
    refused(&renamed, "not that of its passkeys");
    let mut none = good.clone();
    none["release"]["publisher"]["passkeys"] = json!([]);
    refused(&none, "1 to 50 passkeys");
    // A key's signature on a release that names passkeys.
    let key = publisher("agent:acme").await;
    let sig = key.sign(shadow_core::hash::canonical(&release).as_bytes(), NS_RELEASE).unwrap();
    refused(&json!({ "release": release, "sig": sig.to_value() }), "another kind of key");
}

#[tokio::test]
async fn a_proposal_brings_what_the_registry_lacks_and_is_checked_against_the_newest_release() {
    let mut dep = fresh().await;
    edit(&mut dep, "pub fn twice(t: Text): Text { t ++ t }").await;
    let reg = registry();
    let key = publisher("agent:acme").await;
    publish(&mut dep, &reg, &key, "acme/twice", "1.0.0").await.unwrap();
    let mut lib = fresh().await;
    add_library(&mut lib, add("acme/twice", Some(&reg), &[])).await.unwrap();
    edit(&mut lib, "pub fn shout(t: Text): Text { twice.twice(Text.upper(t)) }").await;
    let options = |version| ProposeOptions { branch: "main", name: "acme/text", version, registry: &reg, notes: None };
    let p = propose_library(&mut lib, options("1.0.0")).await.unwrap().proposal;
    // Nothing is in the registry yet, and what the dependency brought isn't sent again.
    assert!(reg.store.list("pkgs/acme/text/").await.unwrap().is_empty());
    let ns = p.release["ns"].as_str().unwrap();
    assert!(p.objects.contains_key(&format!("ns/{ns}")) && !p.objects.keys().any(|k| k.starts_with("releases/")), "{:?}", p.objects.keys());

    let with = |objects: &std::collections::BTreeMap<String, String>| {
        let objects = objects.clone();
        let from = reg.store.clone();
        async move {
            let store = MemoryStore::new();
            for k in from.list("").await.unwrap() {
                store.put_if_absent(&k, &from.get(&k).await.unwrap().unwrap().body).await.unwrap();
            }
            for (k, b) in &objects {
                store.put_if_absent(k, b).await.unwrap();
            }
            Registry::new(Arc::new(store) as Arc<dyn ObjectStore>, "with the proposal")
        }
    };
    let seen = review_proposal(&with(&p.objects).await, &p.release).await.unwrap();
    assert_eq!((seen.diff.added, seen.previous), (vec!["shout".to_string()], None));
    // One that lost an object can't be reviewed.
    let mut short = p.objects.clone();
    short.remove(&format!("ns/{ns}"));
    assert!(review_proposal(&with(&short).await, &p.release).await.is_err());

    // A proposal made before another release landed is out of date.
    let mut me = passkey(1);
    approve(&mut lib, &reg, "1.0.0", &[cred(&me)], &mut me).await.unwrap();
    let mut late = p.release.clone();
    late["version"] = json!("1.1.0");
    let (id, why) = id_of(review_proposal(&with(&p.objects).await, &late).await);
    assert!(id == "S0905" && why.contains("does not follow 1.0.0"), "{why}");
}
