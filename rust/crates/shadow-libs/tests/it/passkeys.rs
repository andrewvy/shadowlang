//! shadowlang/passkeys (C3): published, pinned and called as an
//! app would, with software passkeys for every algorithm it accepts.

use crate::common;

use common::fake::{self, AT, Alg, BE, BS, ED, Fake, UP, UV};
use serde_json::{Value as J, json};
use shadow_runtime::Value;

const APP: &str = r#"
fn app.policy(uv: Text): passkeys.Policy {
  let p = passkeys.policy("hub.test", ["https://hub.test"]);
  // Every algorithm, ML-DSA-87 too (the default list leaves it out).
  passkeys.Policy { ..p, algorithms: List.append(passkeys.defaultAlgorithms(), 0 - 50), userVerification: if uv == "required" { passkeys.Verification.Required } else if uv == "discouraged" { passkeys.Verification.Discouraged } else { passkeys.Verification.Preferred } }
}

fn app.challenge(t: Text): Bytes { Option.withDefault(std.Bytes.fromBase64url(t), Bytes.fromText("")) }

fn app.show(r: passkeys.Registration): Text {
  let c = r.credential;
  "ok " ++ Int.toText(c.alg) ++ " " ++ c.id ++ " count " ++ Int.toText(c.signCount) ++ " uv " ++ Text.of(r.userVerified)
    ++ " be " ++ Text.of(c.backupEligible) ++ " fmt " ++ r.format ++ " key " ++ std.Bytes.base64url(c.publicKey)
}

fn app.registerDefault(response: Json, challenge: Text): Text {
  match passkeys.verifyRegistration(passkeys.policy("hub.test", ["https://hub.test"]), response, app.challenge(challenge)) {
    Ok(r) => app.show(r),
    Err(why) => "err " ++ passkeys.describe(why),
  }
}

fn app.register(uv: Text, response: Json, challenge: Text): Text {
  match passkeys.verifyRegistration(app.policy(uv), response, app.challenge(challenge)) {
    Ok(r) => app.show(r),
    Err(why) => "err " ++ passkeys.describe(why),
  }
}

// Register, then sign in with that credential (its count set to `count`).
fn app.signIn(uv: Text, reg: Json, regChallenge: Text, assertion: Json, challenge: Text, count: Int): Text {
  match passkeys.verifyRegistration(app.policy("preferred"), reg, app.challenge(regChallenge)) {
    Err(why) => "register failed: " ++ passkeys.describe(why),
    Ok(r) => match passkeys.verifyAssertion(app.policy(uv), assertion, passkeys.Credential { ..r.credential, signCount: count }, app.challenge(challenge)) {
      Ok(s) => "ok count " ++ Int.toText(s.signCount) ++ " uv " ++ Text.of(s.userVerified) ++ " backedUp " ++ Text.of(s.backedUp),
      Err(why) => "err " ++ passkeys.describe(why),
    },
  }
}

fn app.creation(uv: Text, challenge: Text): Json {
  passkeys.creationOptions(app.policy(uv), passkeys.User { id: Bytes.fromText("human:ada"), name: "ada", displayName: "Ada" }, app.challenge(challenge), [])
}

fn app.request(challenge: Text): Json { passkeys.requestOptions(app.policy("required"), app.challenge(challenge), []) }

fn app.clientChallenge(response: Json): Text { Option.withDefault(passkeys.clientChallenge(response), "none") }
"#;

const CH: &str = "Y2hhbGxlbmdl"; // "challenge"
const CH2: &str = "c2lnbmlu"; // "signin"

fn text(v: Result<Value, String>) -> String {
    v.unwrap().as_str().unwrap().to_string()
}

fn json_of(v: Value) -> J {
    match v {
        Value::Json(j) => (*j).clone(),
        other => panic!("not Json: {}", shadow_runtime::value::show_value(&other)),
    }
}

async fn app() -> common::Loaded {
    common::load_with_passkeys(&[APP]).await
}

fn register(l: &common::Loaded, uv: &str, response: J, challenge: &str) -> String {
    text(l.call("app.register", vec![Value::text(uv), Value::json(response), Value::text(challenge)]))
}

fn sign_in(l: &common::Loaded, uv: &str, f: &Fake, assertion: J, challenge: &str, count: i64) -> String {
    text(l.call(
        "app.signIn",
        vec![Value::text(uv), Value::json(f.register(CH)), Value::text(CH), Value::json(assertion), Value::text(challenge), Value::Int(count)],
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn every_algorithm_registers_and_signs_in() {
    let l = app().await;
    for alg in fake::ALL {
        let mut f = Fake::new(alg);
        let r = register(&l, "required", f.register(CH), CH);
        assert!(r.starts_with(&format!("ok {} AQIDBAUGBwg count 0 uv true be false fmt none key ", alg.cose())), "{alg:?}: {r}");
        // The key is kept exactly as the authenticator sent it.
        assert!(r.ends_with(&fake::b64(&f.cose_key())), "{alg:?}: {r}");
        let a = f.assert(CH2, UP | UV);
        assert_eq!(sign_in(&l, "required", &f, a, CH2, 0), "ok count 1 uv true backedUp false", "{alg:?}");
        // Another key's signature is refused (RSA's test key is fixed, so flip a bit there).
        let mut other = Fake::new(alg);
        other.seed = [9u8; 32];
        other.counter = 5;
        let mut a = other.assert(CH2, UP | UV);
        if alg == Alg::Rs256 {
            let mut sig = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, a["signature"].as_str().unwrap()).unwrap();
            sig[10] ^= 1;
            a["signature"] = json!(fake::b64(&sig));
        }
        assert_eq!(sign_in(&l, "required", &f, a, CH2, 0), "err bad signature", "{alg:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn user_verification_follows_the_policy() {
    let l = app().await;
    let mut f = Fake::new(Alg::Es256);
    // Presence alone: refused when required, accepted and reported otherwise.
    assert!(register(&l, "required", f.register_with(CH, UP | AT), CH).contains("did not verify the user"));
    assert!(register(&l, "preferred", f.register_with(CH, UP | AT), CH).contains(" uv false "));
    assert!(register(&l, "discouraged", f.register_with(CH, UP | AT), CH).starts_with("ok "));
    let a = f.assert(CH2, UP);
    assert!(sign_in(&l, "required", &f, a, CH2, 0).contains("did not verify the user"));
    let a = f.assert(CH2, UP);
    assert_eq!(sign_in(&l, "preferred", &f, a, CH2, 0), "ok count 2 uv false backedUp false");
    // No presence at all is never accepted.
    assert!(register(&l, "discouraged", f.register_with(CH, UV | AT), CH).contains("user presence"));
    let a = f.assert(CH2, UV);
    assert!(sign_in(&l, "discouraged", &f, a, CH2, 0).contains("user presence"));
}

#[tokio::test(flavor = "multi_thread")]
async fn registrations_are_refused_when_anything_is_off() {
    let l = app().await;
    let f = Fake::new(Alg::EdDsa);
    assert_eq!(register(&l, "preferred", f.register(CH), CH2), "err the challenge does not match");
    let mut elsewhere = Fake::new(Alg::EdDsa);
    elsewhere.origin = "https://evil.test".into();
    assert_eq!(register(&l, "preferred", elsewhere.register(CH), CH), "err origin https://evil.test is not allowed");
    let mut other_rp = Fake::new(Alg::EdDsa);
    other_rp.rp = "evil.test".into();
    assert_eq!(register(&l, "preferred", other_rp.register(CH), CH), "err the passkey is for a different relying party");
    // A get answer posted as a registration.
    let cd = f.client_data("webauthn.get", CH);
    let auth = f.auth_data(UP | UV | AT, true);
    assert!(register(&l, "preferred", f.registration(&Fake::attestation(&auth), &cd), CH).contains("webauthn.get request"));
    // Cross-origin, and topOrigin.
    for extra in [json!({"crossOrigin": true}), json!({"topOrigin": "https://evil.test"}), json!({"crossOrigin": "yes"})] {
        let mut cd: J = serde_json::from_slice(&f.client_data("webauthn.create", CH)).unwrap();
        for (k, v) in extra.as_object().unwrap() {
            cd[k] = v.clone();
        }
        let r = register(&l, "preferred", f.registration(&Fake::attestation(&auth), cd.to_string().as_bytes()), CH);
        assert_eq!(r, "err cross-origin requests are not accepted", "{extra}");
    }
    // The id the browser names must be the one in the authenticator data.
    let mut reg = f.register(CH);
    reg["credentialId"] = json!("AQIDBAUGBwk");
    assert_eq!(register(&l, "preferred", reg, CH), "err signed by a different credential");
    // Backed up without being backup eligible.
    assert!(register(&l, "preferred", f.register_with(CH, UP | UV | AT | BS), CH).contains("backup eligible"));
    assert!(register(&l, "preferred", f.register_with(CH, UP | UV | AT | BE | BS), CH).contains(" be true "));
    // No attested credential.
    assert!(register(&l, "preferred", f.register_with(CH, UP | UV), CH).contains("no credential"));
    // Junk.
    assert!(register(&l, "preferred", json!({"nope": 1}), CH).starts_with("err not a passkey answer"));
    let mut padded = f.register(CH);
    padded["attestationObject"] = json!(format!("{}=", padded["attestationObject"].as_str().unwrap()));
    assert!(register(&l, "preferred", padded, CH).contains("not base64url"));
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_and_algorithms_are_checked() {
    let l = app().await;
    let f = Fake::new(Alg::Es256);
    // An algorithm the policy doesn't offer: ML-DSA-87 isn't in the default list.
    let r = text(l.call("app.registerDefault", vec![Value::json(Fake::new(Alg::MlDsa87).register(CH)), Value::text(CH)]));
    assert_eq!(r, "err unsupported passkey algorithm -50");
    let r = text(l.call("app.registerDefault", vec![Value::json(Fake::new(Alg::MlDsa65).register(CH)), Value::text(CH)]));
    assert!(r.starts_with("ok -49"), "{r}");
    // An EC2 key that claims EdDSA.
    let bad = fake::map(&[
        (fake::int(1), fake::int(2)),
        (fake::int(3), fake::int(-8)),
        (fake::int(-1), fake::int(1)),
        (fake::int(-2), fake::bytes(&[1; 32])),
        (fake::int(-3), fake::bytes(&[2; 32])),
    ]);
    let mut auth = f.auth_data(UP | UV | AT, false);
    auth.extend([0u8; 16]);
    auth.extend(8u16.to_be_bytes());
    auth.extend(&f.id);
    auth.extend(&bad);
    let r = register(&l, "preferred", f.registration(&Fake::attestation(&auth), &f.client_data("webauthn.create", CH)), CH);
    assert_eq!(r, "err not a passkey answer: an EC2 key must be P-256 (crv 1) with ES256 (alg -7)", "EdDSA is offered, so the key itself is refused");
    // Extensions may follow the key only with the ED flag.
    let mut with_ext = f.auth_data(UP | UV | AT | ED, true);
    with_ext.extend(fake::map(&[(fake::text("credProtect"), fake::int(2))]));
    assert!(register(&l, "preferred", f.registration(&Fake::attestation(&with_ext), &f.client_data("webauthn.create", CH)), CH).starts_with("ok -7"));
    let mut trailing = f.auth_data(UP | UV | AT, true);
    trailing.push(0);
    assert!(register(&l, "preferred", f.registration(&Fake::attestation(&trailing), &f.client_data("webauthn.create", CH)), CH).contains("bytes after"));
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_ins_are_refused_when_anything_is_off() {
    let l = app().await;
    let mut f = Fake::new(Alg::Es256);
    let a = f.assert(CH2, UP | UV);
    assert_eq!(sign_in(&l, "preferred", &f, a, CH, 0), "err the challenge does not match");
    // The sign count must move forward (unless the authenticator keeps none).
    let a = f.assert(CH2, UP | UV);
    assert!(sign_in(&l, "preferred", &f, a, CH2, 5).contains("went from 5 to 2"));
    let mut no_counter = Fake::new(Alg::Es256);
    no_counter.counter = 0;
    let auth = no_counter.auth_data(UP | UV, false);
    let a = no_counter.assertion(&auth, &no_counter.client_data("webauthn.get", CH2));
    assert_eq!(sign_in(&l, "preferred", &no_counter, a, CH2, 0), "ok count 0 uv true backedUp false");
    // A tampered client data no longer matches the signature.
    let mut a = f.assert(CH2, UP | UV);
    a["clientDataJSON"] = json!(fake::b64(&f.client_data("webauthn.get", "c2lnbmlv")));
    assert_eq!(sign_in(&l, "preferred", &f, a, "c2lnbmlv", 0), "err bad signature");
    // Another credential's id.
    let mut a = f.assert(CH2, UP | UV);
    a["credentialId"] = json!("other");
    assert_eq!(sign_in(&l, "preferred", &f, a, CH2, 0), "err signed by a different credential");
    // Synced passkeys report backup state.
    let a = f.assert(CH2, UP | UV | BE | BS);
    assert_eq!(sign_in(&l, "preferred", &f, a, CH2, 0), "ok count 5 uv true backedUp true");
}

#[tokio::test(flavor = "multi_thread")]
async fn options_are_what_live_passkey_forms_expect() {
    let l = app().await;
    let o = json_of(l.call("app.creation", vec![Value::text("required"), Value::text(CH)]).unwrap());
    let pk = &o["publicKey"];
    assert_eq!(pk["challenge"], CH);
    assert_eq!(pk["rp"], json!({"id": "hub.test", "name": "hub.test"}));
    assert_eq!(pk["user"]["id"], fake::b64(b"human:ada"));
    assert_eq!(pk["authenticatorSelection"]["userVerification"], "required");
    assert_eq!(pk["attestation"], "none");
    let algs: Vec<i64> = pk["pubKeyCredParams"].as_array().unwrap().iter().map(|p| p["alg"].as_i64().unwrap()).collect();
    assert_eq!(algs, [-49, -48, -7, -8, -257, -50]);
    assert!(pk["pubKeyCredParams"].as_array().unwrap().iter().all(|p| p["type"] == "public-key"));
    let o = json_of(l.call("app.request", vec![Value::text(CH2)]).unwrap());
    assert_eq!(o["publicKey"]["rpId"], "hub.test");
    assert_eq!(o["publicKey"]["userVerification"], "required");
    let f = Fake::new(Alg::EdDsa);
    assert_eq!(text(l.call("app.clientChallenge", vec![Value::json(f.register(CH))])), CH);
    assert_eq!(text(l.call("app.clientChallenge", vec![Value::json(json!({}))])), "none");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_runs_its_own_tests_and_costs_little_fuel() {
    let l = app().await;
    let f = Fake::new(Alg::MlDsa65);
    let fuel = l.fuel("app.register", vec![Value::text("required"), Value::json(f.register(CH)), Value::text(CH)]);
    assert!(fuel < 200_000, "an ML-DSA-65 registration took {fuel} fuel");
    eprintln!("ML-DSA-65 registration: {fuel} fuel");
}
