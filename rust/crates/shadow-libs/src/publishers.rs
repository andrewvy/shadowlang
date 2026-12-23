//! Who publishes a library: a key, or a person's passkeys.
//!
//! A release names its publisher and carries that publisher's signature. A person with several
//! passkeys is one publisher: the record holds them all, any one of them signs, and the next
//! release may name other passkeys as long as one that the last release named signed it. A name
//! moves from a key to another publisher with a handoff that the old key signs, made with the
//! release or ahead of it (`shadow lib handover`), so the old key needn't be there to publish.

use crate::*;
use shadow_deploy::keys::Sign;
use shadow_deploy::webauthn::{Assertion, WebAuthnCredential, sha256, verify_assertion};
use shadow_deploy::{util::b64url, webauthn_challenge};

/// The most passkeys one release may name.
const MAX_PASSKEYS: usize = 50;

/// Where a registry keeps the handoffs of a library that no release carries yet.
pub fn handoffs_prefix(name: &str) -> String {
    format!("handoffs/{name}/")
}

/// These passkeys as a release's publisher: in one order, under an id that names exactly them.
pub fn passkey_publisher(passkeys: &[WebAuthnCredential]) -> Value {
    let mut all = passkeys.to_vec();
    all.sort_by(|a, b| a.credential_id.cmp(&b.credential_id));
    all.dedup_by(|a, b| a.credential_id == b.credential_id);
    let list = json!(all);
    let id = format!("passkeys:{}", sha256(canonical(&list).as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>());
    json!({ "keyId": id, "passkeys": list })
}

/// The passkeys a publisher record names (none when it is a key), refusing a record whose id is
/// not theirs.
fn passkeys_in(publisher: &Value) -> std::result::Result<Vec<WebAuthnCredential>, String> {
    let Some(list) = publisher.get("passkeys") else { return Ok(vec![]) };
    let all: Vec<WebAuthnCredential> = serde_json::from_value(list.clone()).map_err(|e| format!("the publisher's passkeys do not parse: {e}"))?;
    if all.is_empty() || all.len() > MAX_PASSKEYS {
        return Err(format!("a publisher has 1 to {MAX_PASSKEYS} passkeys"));
    }
    if passkey_publisher(&all) != *publisher {
        return Err("the publisher's id is not that of its passkeys".into());
    }
    Ok(all)
}

/// Is the release signed by the publisher it names (or built by the toolchain, unsigned)?
/// Ok(true) if a person was there to sign it.
pub fn check_release_signature(signed: &Value) -> std::result::Result<bool, String> {
    let r = &signed["release"];
    ShadowError::check_form(r, 1, "the release").map_err(|e| e.text)?;
    if r["v"] != json!(1) || !r["name"].is_string() || !r["version"].is_string() {
        return Err("not a release record".into());
    }
    let sig = signed.get("sig").filter(|s| !s.is_null());
    if r["publisher"].get("toolchain").is_some() {
        return if sig.is_some() { Err("a toolchain release carries no signature".into()) } else { Ok(false) };
    }
    let Some(sig) = sig else { return Err("the release is not signed".into()) };
    let sig = parse_signature(sig).map_err(|e| format!("the release signature does not parse: {e}"))?;
    let human = if r["publisher"].get("passkeys").is_some() {
        check_passkey_signature(r, &sig)?;
        true
    } else {
        if matches!(sig, Signature::Webauthn { .. }) {
            return Err("the release is signed with a passkey, but names a key as its publisher".into());
        }
        let pubk = parse_public(r["publisher"]["publicKey"].as_str().unwrap_or_default()).map_err(|e| format!("the publisher key does not parse: {e}"))?;
        if pubk.key_id != r["publisher"]["keyId"].as_str().unwrap_or_default() || sig.key_id() != pubk.key_id {
            return Err("the release names a different key than the one that signed it".into());
        }
        let c = sigs::verify(&pubk, &sig, &signed_bytes(r), NS_RELEASE).map_err(|e| format!("the signature does not verify: {e}"))?;
        pubk.hardware && c.present
    };
    if let Some(h) = r.get("handoff") {
        check_handoff(signed, h)?;
    }
    Ok(human)
}

/// [check_release_signature] for a release that is to be installed.
pub(crate) fn check_signed(signed: &Value) -> Result<bool> {
    check_release_signature(signed).map_err(|e| {
        let r = Release(signed["release"].clone());
        lib_error("S0902", format!("{} {}: {e}", r.name(), r.version()), &["do not install it; ask the publisher where it came from"], &[])
    })
}

/// A passkey's signature over a release counts when the release names the passkey and the
/// person unlocked it (a touch alone is not enough: anyone holding a security key can touch it).
fn check_passkey_signature(r: &Value, sig: &Signature) -> std::result::Result<(), String> {
    let passkeys = passkeys_in(&r["publisher"])?;
    let Signature::Webauthn { key_id, authenticator_data, client_data_json, signature, .. } = sig else {
        return Err("the release names passkeys as its publisher, but another kind of key signed it".into());
    };
    let Some(cred) = passkeys.iter().find(|c| *key_id == passkey_id(c)) else {
        return Err("the release was signed with a passkey that it does not name".into());
    };
    let a = Assertion {
        credential_id: cred.credential_id.clone(),
        authenticator_data: authenticator_data.clone(),
        client_data_json: client_data_json.clone(),
        signature: signature.clone(),
    };
    let c = verify_assertion(&a, cred, &webauthn_challenge(r, NS_RELEASE));
    if !c.ok {
        return Err(format!("the signature does not verify: {}", c.error.unwrap_or_else(|| "bad signature".into())));
    }
    if !c.present || !c.verified {
        return Err("the passkey signed without checking who was there (no PIN, fingerprint or face)".into());
    }
    Ok(())
}

fn passkey_id(c: &WebAuthnCredential) -> String {
    format!("webauthn:{}", c.credential_id)
}

/// The passkey that signed a release, if one did. Only of a release whose signature was checked.
fn signing_passkey(signed: &Value) -> Option<WebAuthnCredential> {
    let id = signed["sig"]["keyId"].as_str()?;
    passkeys_in(&signed["release"]["publisher"]).ok()?.into_iter().find(|c| passkey_id(c) == id)
}

/// Does the handoff a release carries hold? Its key signed the library's name over to this
/// publisher, or to passkeys (`to`) that include the one that signed this release.
fn check_handoff(signed: &Value, handoff: &Value) -> std::result::Result<(), String> {
    let r = &signed["release"];
    let to = match handoff.get("to") {
        None => r["publisher"]["keyId"].as_str().unwrap_or_default().to_string(),
        Some(to) => {
            if !signing_passkey(signed).is_some_and(|c| passkeys_in(to).is_ok_and(|all| all.contains(&c))) {
                return Err("the handoff is to other passkeys than the one that signed the release".into());
            }
            to["keyId"].as_str().unwrap_or_default().to_string()
        }
    };
    check_handoff_signature(r["name"].as_str().unwrap_or_default(), &to, handoff)
}

fn check_handoff_signature(name: &str, to: &str, handoff: &Value) -> std::result::Result<(), String> {
    let from = &handoff["from"];
    let pubk = parse_public(from["publicKey"].as_str().unwrap_or_default()).map_err(|e| format!("the handoff key does not parse: {e}"))?;
    let sig = parse_signature(&handoff["sig"]).map_err(|e| format!("the handoff signature does not parse: {e}"))?;
    if from["keyId"].as_str() != Some(pubk.key_id.as_str()) || sig.key_id() != pubk.key_id || matches!(sig, Signature::Webauthn { .. }) {
        return Err("the handoff names a different key than the one that signed it".into());
    }
    sigs::verify(&pubk, &sig, &signed_bytes(&json!({ "name": name, "to": to })), NS_HANDOFF)
        .map(|_| ())
        .map_err(|e| format!("the handoff signature does not verify: {e}"))
}

/// `from` hands the library `name` over to the publisher whose id is `to`, as a release by that
/// publisher carries it.
pub(crate) fn make_handoff(name: &str, to: &str, from: &dyn Sign) -> Result<Value> {
    let sig = from.sign(&signed_bytes(&json!({ "name": name, "to": to })), NS_HANDOFF).map_err(|e| lib_error("S0902", e.message(), &[], &[]))?;
    Ok(json!({ "from": { "keyId": from.key_id(), "publicKey": from.public_key() }, "sig": sig.to_value() }))
}

/// Check a handoff kept in a registry under `key`: to passkeys, signed, and named by its own hash.
pub fn check_kept_handoff(key: &str, handoff: &Value) -> std::result::Result<(), String> {
    let (name, id) = key.strip_prefix("handoffs/").and_then(|k| k.rsplit_once('/')).ok_or("not a handoff's key")?;
    if hash_of(handoff) != id {
        return Err("the handoff does not hash to its key".into());
    }
    if passkeys_in(&handoff["to"])?.is_empty() {
        return Err("a handoff that is kept is to passkeys".into());
    }
    check_handoff_signature(name, handoff["to"]["keyId"].as_str().unwrap_or_default(), handoff)
}

/// Sign a library that `from` publishes over to a person's passkeys and keep that in the
/// registry, where their first release of it finds it. From then on `from` isn't needed.
pub async fn hand_over(reg: &Registry, name: &str, from: &dyn Sign, to: &[WebAuthnCredential]) -> Result<()> {
    check_lib_name(name)?;
    let Some(now) = reg.publisher_now(name).await? else {
        return Err(lib_error(
            "S0906",
            format!("no library `{name}` in the registry at {}", reg.r#where),
            &["only a published library needs handing over"],
            &[],
        ));
    };
    if now.key_id() != from.key_id() {
        return Err(lib_error(
            "S0902",
            format!("{name} is published by {}, not by {}", now.key_id(), from.key_id()),
            &["hand it over with the key that signs its releases (`--key <file>`)"],
            &[],
        ));
    }
    if to.is_empty() {
        return Err(lib_error("S0902", format!("there is no passkey to hand {name} over to"), &[], &[]));
    }
    let to = passkey_publisher(to);
    let mut handoff = make_handoff(name, to["keyId"].as_str().unwrap_or_default(), from)?;
    handoff["to"] = to;
    reg.store.put_if_absent(&format!("{}{}", handoffs_prefix(name), hash_of(&handoff)), &handoff.to_string()).await.map_err(store_err)?;
    Ok(())
}

/// Who publishes a library now: the publisher of its newest release, or the owner of a name
/// that has none yet.
pub enum PublisherNow {
    /// A key, or a name whose first release never landed.
    Key(String),
    Passkeys(String, Vec<WebAuthnCredential>),
}

impl PublisherNow {
    pub fn key_id(&self) -> &str {
        match self {
            PublisherNow::Key(id) | PublisherNow::Passkeys(id, _) => id,
        }
    }
}

impl Registry {
    pub async fn publisher_now(&self, name: &str) -> Result<Option<PublisherNow>> {
        if self.versions(name).await?.is_empty() {
            return Ok(self.owner(name).await?.map(PublisherNow::Key));
        }
        let (_, h) = self.release_of(name, None).await?;
        let signed = load_release(self.store.as_ref(), &h).await?;
        let r = Release(signed["release"].clone());
        let passkeys = passkeys_in(&r.0["publisher"]).map_err(|e| lib_error("S0902", format!("{name} {}: {e}", r.version()), &[], &[]))?;
        Ok(Some(if passkeys.is_empty() { PublisherNow::Key(r.publisher()) } else { PublisherNow::Passkeys(r.publisher(), passkeys) }))
    }

    /// Which of a person's passkeys may sign the next release of `name`, and the handoff that the
    /// release must carry for it.
    pub async fn may_sign(&self, name: &str, passkeys: &[WebAuthnCredential]) -> Result<(Vec<WebAuthnCredential>, Option<Value>)> {
        let among = |all: &[WebAuthnCredential]| passkeys.iter().filter(|c| all.contains(c)).cloned().collect::<Vec<_>>();
        let from = match self.publisher_now(name).await? {
            None => return Ok((passkeys.to_vec(), None)),
            Some(PublisherNow::Passkeys(_, all)) => {
                let mine = among(&all);
                if mine.is_empty() {
                    return Err(lib_error(
                        "S0902",
                        format!("the last release of {name} was signed with someone else's passkeys, or with ones you no longer have here"),
                        &["one of the passkeys that the last release names must sign the next one"],
                        &[],
                    ));
                }
                return Ok((mine, None));
            }
            Some(PublisherNow::Key(id)) => id,
        };
        // A library may be handed over again, after a passkey was added: the handoff that lets the
        // most of them sign counts, whatever order the store lists them in.
        let mut best: Option<(Vec<WebAuthnCredential>, Value)> = None;
        for key in self.store.list(&handoffs_prefix(name)).await.map_err(store_err)? {
            let Some(handoff) = get_json(self.store.as_ref(), &key).await? else { continue };
            if handoff["from"]["keyId"].as_str() != Some(from.as_str()) || check_kept_handoff(&key, &handoff).is_err() {
                continue;
            }
            let mine = among(&passkeys_in(&handoff["to"]).unwrap_or_default());
            if mine.len() > best.as_ref().map_or(0, |(most, _)| most.len()) {
                best = Some((mine, handoff));
            }
        }
        if let Some((mine, handoff)) = best {
            return Ok((mine, Some(handoff)));
        }
        Err(lib_error(
            "S0902",
            format!("{name} belongs to the key {from}, which has not handed it over to your passkeys"),
            &[&format!("where that key is, run `shadow lib handover {name}`")],
            &[],
        ))
    }
}

/// An unsigned release as this person's: their passkeys named as its publisher, with the handoff
/// that brings the library to them if it needs one. What comes back is what a passkey signs.
pub fn release_by_passkeys(release: &Value, passkeys: &[WebAuthnCredential], handoff: Option<Value>) -> Value {
    let mut r = release.clone();
    r["publisher"] = passkey_publisher(passkeys);
    if let Some(h) = handoff {
        r["handoff"] = h;
    }
    r
}

/// The challenge a browser asks the passkey to sign for this release.
pub fn release_challenge(release: &Value) -> String {
    b64url(&webauthn_challenge(release, NS_RELEASE))
}

/// A release with what the browser answered as its signature.
pub fn signed_with_passkey(release: &Value, a: &Assertion) -> Value {
    json!({ "release": release, "sig": {
        "keyId": format!("webauthn:{}", a.credential_id), "format": "webauthn",
        "authenticatorData": a.authenticator_data, "clientDataJSON": a.client_data_json, "signature": a.signature,
    } })
}

/// Does `next` come from the publisher of `prev`, the release it follows? The same publisher, one
/// that `prev`'s handed the library to, or passkeys where one that `prev` names signed.
pub(crate) fn follows(next: &Value, prev: &Value) -> bool {
    let (n, p) = (&next["release"], &prev["release"]);
    let before = p["publisher"]["keyId"].as_str().unwrap_or_default();
    n["publisher"]["keyId"].as_str() == Some(before)
        || n["handoff"]["from"]["keyId"].as_str() == Some(before)
        || signing_passkey(next).is_some_and(|c| passkeys_in(&p["publisher"]).is_ok_and(|all| all.contains(&c)))
}

/// Does this signed release descend from `owner`? Each step back must be a release by the same
/// publisher or one it leads on to (`follows`), so a release cannot borrow the owner's history by
/// naming one of its releases as `previous`.
pub async fn handed_over(store: &dyn ObjectStore, signed: &Value, owner: &str) -> bool {
    let name = signed["release"]["name"].clone();
    let mut cur = signed.clone();
    for _ in 0..10000 {
        if check_release_signature(&cur).is_err() || cur["release"]["name"] != name {
            return false;
        }
        let r = &cur["release"];
        if r["publisher"]["keyId"].as_str() == Some(owner) || r["handoff"]["from"]["keyId"].as_str() == Some(owner) {
            return true;
        }
        let Some(prev) = r["previous"].as_str() else { return false };
        let Ok(prev) = load_release(store, prev).await else { return false };
        if !follows(&cur, &prev) {
            return false;
        }
        cur = prev;
    }
    false
}
