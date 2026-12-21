//! Known-answer tests from Project Wycheproof (github.com/C2SP/wycheproof, testvectors_v1):
//! ECDSA P-256 (DER and r‖s), Ed25519, RSA PKCS#1 v1.5 with SHA-256 and ML-DSA-44/65/87.
//! The files in tests/vectors are trimmed copies: key, message, signature, expected answer and
//! Wycheproof's test id, so a failure can be looked up in the original file.

use serde_json::Value;

fn cases(name: &str) -> Vec<Value> {
    let path = format!("{}/tests/vectors/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    v["cases"].as_array().unwrap().clone()
}

fn hex(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}

fn run(scheme: &str, file: &str) {
    let all = cases(file);
    let mut wrong = vec![];
    for c in &all {
        let (key, msg, sig, want, id) = (hex(&c[0]), hex(&c[1]), hex(&c[2]), c[3].as_bool().unwrap(), &c[4]);
        if shadow_crypto::verify(scheme, &key, &msg, &sig) != want {
            wrong.push(format!("tcId {id} (want {want})"));
        }
    }
    assert!(wrong.is_empty(), "{scheme}: {} of {} cases disagree with Wycheproof: {}", wrong.len(), all.len(), wrong.join(", "));
}

#[test]
fn ecdsa_p256_sha256_der() {
    run("ecdsa-p256-sha256", "ecdsa-p256-sha256");
}

#[test]
fn ecdsa_p256_sha256_raw() {
    run("ecdsa-p256-sha256-raw", "ecdsa-p256-sha256-raw");
}

#[test]
fn ed25519() {
    run("ed25519", "ed25519");
}

#[test]
fn rsa_pkcs1_sha256() {
    run("rsa-pkcs1-sha256", "rsa-pkcs1-sha256");
}

/// ML-DSA cases may carry a context string; `verify` itself always uses the empty one (as
/// passkeys and programs do), so cases with a context go through `mldsa::verify` directly.
#[test]
fn mldsa() {
    use shadow_crypto::mldsa::{self, Level};
    for (scheme, level) in [("mldsa44", Level::L44), ("mldsa65", Level::L65), ("mldsa87", Level::L87)] {
        let all = cases(scheme);
        let mut wrong = vec![];
        for c in &all {
            let (key, msg, sig, want, id, ctx) = (hex(&c[0]), hex(&c[1]), hex(&c[2]), c[3].as_bool().unwrap(), &c[4], hex(&c[5]));
            let got = if ctx.is_empty() { shadow_crypto::verify(scheme, &key, &msg, &sig) } else { mldsa::verify(level, &key, &msg, &ctx, &sig) };
            if got != want {
                wrong.push(format!("tcId {id} (want {want})"));
            }
        }
        assert!(wrong.is_empty(), "{scheme}: {} of {} cases disagree with Wycheproof: {}", wrong.len(), all.len(), wrong.join(", "));
    }
}
