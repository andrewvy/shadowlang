//! C4 of the std.Crypto and passkeys design: the passkeys library against the Rust checks it replaces
//! (shadow_webauthn, as the Passkey.* builtins used it before they were removed), on valid software passkeys and on
//! mutations of their answers: every flag combination, truncations, flipped bytes, other ids.
//!
//! The rule: the library never accepts what the Rust checks refuse. Where the library refuses
//! more, it is one of the stricter checks the design lists (BS without BE, bytes after the key or
//! the authenticator data, non-canonical base64url, a key that isn't valid, a COSE key whose kty,
//! crv and alg disagree), and those are counted, not hidden.

use crate::common;

use common::fake::{self, AT, Alg, Fake, UP, UV};
use serde_json::{Value as J, json};
use shadow_runtime::Value;
use shadow_webauthn::{Assertion, Registration, verify_assertion, verify_registration};

const APP: &str = r#"
fn diff.policy(): passkeys.Policy { passkeys.Policy { ..passkeys.policy("hub.test", ["https://hub.test"]), userVerification: passkeys.Verification.Required } }
fn diff.challenge(t: Text): Bytes { Option.withDefault(std.Bytes.fromBase64url(t), Bytes.fromText("")) }
fn diff.register(response: Json, challenge: Text): Text {
  match passkeys.verifyRegistration(diff.policy(), response, diff.challenge(challenge)) {
    Ok(r) => "ok",
    Err(why) => passkeys.describe(why),
  }
}
fn diff.signIn(reg: Json, regChallenge: Text, assertion: Json, challenge: Text): Text {
  match passkeys.verifyRegistration(diff.policy(), reg, diff.challenge(regChallenge)) {
    Err(why) => "register: " ++ passkeys.describe(why),
    Ok(r) => match passkeys.verifyAssertion(diff.policy(), assertion, r.credential, diff.challenge(challenge)) {
      Ok(_) => "ok",
      Err(why) => passkeys.describe(why),
    },
  }
}
"#;

const CH: &str = "Y2hhbGxlbmdl";
const CH2: &str = "c2lnbmlu";

/// What the Passkey.verifyRegistration builtin accepted (after PR 3: UV required).
fn rust_register(r: &J) -> bool {
    let Ok(reg) = serde_json::from_value::<Registration>(r.clone()) else { return false };
    let ch = shadow_webauthn::b64_decode_lenient(CH);
    match verify_registration(&reg, &ch, fake::RP, &[fake::ORIGIN.to_string()]) {
        Ok((cred, flags)) => flags & UV != 0 && shadow_webauthn::algs::passkey_supported(cred.alg),
        Err(_) => false,
    }
}

/// What Passkey.verifyAssertion accepted for a credential registered from `reg` with count 0.
fn rust_sign_in(reg: &J, a: &J) -> bool {
    let reg: Registration = serde_json::from_value(reg.clone()).unwrap();
    let (cred, _) = verify_registration(&reg, &shadow_webauthn::b64_decode_lenient(CH), fake::RP, &[fake::ORIGIN.to_string()]).unwrap();
    let Ok(a) = serde_json::from_value::<Assertion>(a.clone()) else { return false };
    let c = verify_assertion(&a, &cred, &shadow_webauthn::b64_decode_lenient(CH2));
    // The stored count is 0, so any count moves forward (and 0 stays 0 for authenticators without one).
    c.ok && c.present && c.verified
}

#[derive(Default, Debug)]
struct Tally {
    cases: usize,
    both_accept: usize,
    both_refuse: usize,
    library_stricter: Vec<String>,
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_never_accepts_what_the_rust_checks_refuse() {
    let l = common::load_with_passkeys(&[APP]).await;
    let lib = |name: &str, args: Vec<Value>| l.call(name, args).unwrap().as_str().unwrap().to_string();
    let mut t = Tally::default();
    let mut wrong = vec![];
    // ML-DSA-87 is left out: the Rust checks have no COSE number for it.
    for alg in [Alg::Es256, Alg::EdDsa, Alg::Rs256, Alg::MlDsa44, Alg::MlDsa65] {
        let f = Fake::new(alg);
        let cd = f.client_data("webauthn.create", CH);
        let auth = f.auth_data(UP | UV | AT, true);
        let mut regs: Vec<(String, J)> = vec![("valid".into(), f.registration(&Fake::attestation(&auth), &cd))];
        for flags in 0..=255u8 {
            let mut a = auth.clone();
            a[32] = flags;
            regs.push((format!("flags {flags:#04x}"), f.registration(&Fake::attestation(&a), &cd)));
        }
        for n in (0..auth.len()).step_by(if auth.len() > 400 { 97 } else { 7 }).chain(30..60) {
            regs.push((format!("authData cut to {n}"), f.registration(&Fake::attestation(&auth[..n.min(auth.len())]), &cd)));
        }
        for i in (0..auth.len().min(140)).chain([auth.len() - 1]) {
            let mut a = auth.clone();
            a[i] ^= 0x01;
            regs.push((format!("authData byte {i} flipped"), f.registration(&Fake::attestation(&a), &cd)));
        }
        let mut other_id = regs[0].1.clone();
        other_id["credentialId"] = json!("AQIDBAUGBwk");
        regs.push(("other id".into(), other_id));
        for (what, r) in &regs {
            let ours = lib("diff.register", vec![Value::json(r.clone()), Value::text(CH)]) == "ok";
            let theirs = rust_register(r);
            t.cases += 1;
            match (ours, theirs) {
                (true, true) => t.both_accept += 1,
                (false, false) => t.both_refuse += 1,
                (true, false) => wrong.push(format!("{alg:?} registration, {what}: the library accepts, Rust refuses")),
                (false, true) => {
                    t.library_stricter.push(format!("{alg:?} registration, {what}: {}", lib("diff.register", vec![Value::json(r.clone()), Value::text(CH)])))
                }
            }
        }

        // Sign-ins against the valid registration.
        let reg = regs[0].1.clone();
        let mut g = Fake::new(alg);
        g.counter = 1;
        let acd = g.client_data("webauthn.get", CH2);
        let aauth = g.auth_data(UP | UV, false);
        let mut asserts: Vec<(String, J)> = vec![("valid".into(), g.assertion(&aauth, &acd))];
        for flags in 0..=255u8 {
            let mut a = aauth.clone();
            a[32] = flags;
            asserts.push((format!("flags {flags:#04x}"), g.assertion(&a, &acd)));
        }
        for n in 0..aauth.len() {
            asserts.push((format!("authData cut to {n}"), g.assertion(&aauth[..n], &acd)));
        }
        for i in 0..aauth.len() {
            // Flipped after signing: the signature no longer covers it.
            let mut a = g.assertion(&aauth, &acd);
            let mut raw = fake::sha(b"");
            raw.clear();
            raw.extend(base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, a["authenticatorData"].as_str().unwrap()).unwrap());
            raw[i] ^= 0x01;
            a["authenticatorData"] = json!(fake::b64(&raw));
            asserts.push((format!("authData byte {i} flipped"), a));
        }
        let mut zero = Fake::new(alg);
        zero.counter = 0;
        asserts.push(("count 0".into(), zero.assertion(&zero.auth_data(UP | UV, false), &acd)));
        for (what, a) in &asserts {
            let ours = lib("diff.signIn", vec![Value::json(reg.clone()), Value::text(CH), Value::json(a.clone()), Value::text(CH2)]) == "ok";
            let theirs = rust_sign_in(&reg, a);
            t.cases += 1;
            match (ours, theirs) {
                (true, true) => t.both_accept += 1,
                (false, false) => t.both_refuse += 1,
                (true, false) => wrong.push(format!("{alg:?} sign-in, {what}: the library accepts, Rust refuses")),
                (false, true) => t.library_stricter.push(format!(
                    "{alg:?} sign-in, {what}: {}",
                    lib("diff.signIn", vec![Value::json(reg.clone()), Value::text(CH), Value::json(a.clone()), Value::text(CH2)])
                )),
            }
        }
    }
    eprintln!(
        "{} cases: {} accepted by both, {} refused by both, {} refused only by the library",
        t.cases,
        t.both_accept,
        t.both_refuse,
        t.library_stricter.len()
    );
    for s in &t.library_stricter {
        eprintln!("  stricter: {s}");
    }
    assert!(wrong.is_empty(), "{} cases the library accepts but Rust refuses:\n{}", wrong.len(), wrong.join("\n"));
    assert!(t.both_accept >= 10, "{t:?}");
    // Every case the library alone refuses is one of the documented stricter checks.
    // The Rust checks don't check a key at registration (only at the first sign-in), nor that
    // COSE's kty, crv and alg agree; the library does both.
    let documented =
        ["backup eligible", "bytes after", "not base64url", "not a point on the curve", "not an RSA public key", "must be P-256", "must be Ed25519"];
    let undocumented: Vec<_> = t.library_stricter.iter().filter(|s| !documented.iter().any(|d| s.contains(d))).collect();
    assert!(undocumented.is_empty(), "the library refuses these for reasons the design doesn't list:\n{undocumented:#?}");
}
