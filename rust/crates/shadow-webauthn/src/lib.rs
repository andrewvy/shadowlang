//! WebAuthn: passkeys, used from a browser.
//!
//! The Hub serves an approval page; the browser asks the authenticator to sign
//! a challenge that is the hash of the approval payload. This module checks the
//! result: the signature, the relying party, the origin, and the UP/UV flags.
//! It also reads the public key out of a registration. Only what Shadowlang
//! needs is implemented: "none" attestation and the algorithms in `algs`
//! (ES256, EdDSA, RS256, and ML-DSA-44/65 for post-quantum passkeys).

// The algorithm table and the verifiers live in shadow-crypto, shared with the runtime's
// Crypto builtins; these names stay so callers keep `shadow_webauthn::algs`.
pub use shadow_crypto::{algs, mldsa};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const FLAG_UP: u8 = 0x01;
pub const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

pub const ALG_ES256: i64 = algs::COSE_ES256;
pub const ALG_EDDSA: i64 = algs::COSE_EDDSA;
pub const ALG_RS256: i64 = algs::COSE_RS256;
pub const ALG_MLDSA44: i64 = algs::COSE_MLDSA44;
pub const ALG_MLDSA65: i64 = algs::COSE_MLDSA65;

pub fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

/// Decode base64 the way Node's `Buffer.from(s, "base64")` does: both alphabets,
/// whitespace and junk skipped, stop at the first `=`, a trailing partial group dropped.
pub fn b64_decode_lenient(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

pub fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

// ---------- a small CBOR decoder (RFC 8949 subset) ----------

#[derive(Clone, Debug, PartialEq)]
pub enum Cbor {
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Bool(bool),
    Null,
}

impl Cbor {
    pub fn get(&self, k: &Cbor) -> Option<&Cbor> {
        match self {
            // A later duplicate key wins, as with JavaScript's Map.set.
            Cbor::Map(m) => m.iter().rev().find(|(x, _)| x == k).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn int(&self, k: i128) -> Option<&Cbor> {
        self.get(&Cbor::Int(k))
    }
    pub fn text(&self, k: &str) -> Option<&Cbor> {
        self.get(&Cbor::Text(k.into()))
    }
}

/// Decode one item from the front of `buf`. Trailing bytes are allowed.
pub fn cbor_decode(buf: &[u8]) -> Result<Cbor, String> {
    let mut off = 0;
    item(buf, &mut off, 0)
}

fn need(buf: &[u8], off: usize, n: usize) -> Result<(), String> {
    if off.checked_add(n).is_none_or(|e| e > buf.len()) { Err("CBOR: truncated".into()) } else { Ok(()) }
}

fn arg(buf: &[u8], off: &mut usize, info: u8) -> Result<u64, String> {
    if info < 24 {
        return Ok(info as u64);
    }
    let n = match info {
        24 => 1,
        25 => 2,
        26 => 4,
        27 => 8,
        _ => return Err("CBOR: indefinite lengths are not supported".into()),
    };
    need(buf, *off, n)?;
    let mut v = 0u64;
    for i in 0..n {
        v = (v << 8) | buf[*off + i] as u64;
    }
    *off += n;
    Ok(v)
}

fn item(buf: &[u8], off: &mut usize, depth: usize) -> Result<Cbor, String> {
    if depth > 64 {
        return Err("CBOR: nested too deeply".into());
    }
    need(buf, *off, 1)?;
    let b = buf[*off];
    *off += 1;
    let (major, info) = (b >> 5, b & 31);
    Ok(match major {
        0 => Cbor::Int(arg(buf, off, info)? as i128),
        1 => Cbor::Int(-1 - arg(buf, off, info)? as i128),
        2 | 3 => {
            let n = arg(buf, off, info)? as usize;
            need(buf, *off, n)?;
            let v = buf[*off..*off + n].to_vec();
            *off += n;
            if major == 2 { Cbor::Bytes(v) } else { Cbor::Text(String::from_utf8_lossy(&v).into_owned()) }
        }
        4 => {
            let n = arg(buf, off, info)?;
            let mut out = Vec::new();
            for _ in 0..n {
                out.push(item(buf, off, depth + 1)?);
            }
            Cbor::Array(out)
        }
        5 => {
            let n = arg(buf, off, info)?;
            let mut out = Vec::new();
            for _ in 0..n {
                let k = item(buf, off, depth + 1)?;
                out.push((k, item(buf, off, depth + 1)?));
            }
            Cbor::Map(out)
        }
        7 => match info {
            20 => Cbor::Bool(false),
            21 => Cbor::Bool(true),
            22 => Cbor::Null,
            _ => return Err("CBOR: unsupported simple value".into()),
        },
        _ => return Err(format!("CBOR: unsupported major type {major}")),
    })
}

// ---------- COSE keys ----------

#[derive(Clone, Debug)]
pub struct CoseKey {
    pub alg: i64,
    /// The key as a JSON Web Key, the form the trust log stores.
    pub jwk: Value,
}

fn bytes_of(c: Option<&Cbor>) -> Result<&[u8], String> {
    match c {
        Some(Cbor::Bytes(b)) => Ok(b),
        _ => Err("COSE key field is not bytes".into()),
    }
}

fn cose_to_jwk(m: &Cbor) -> Result<CoseKey, String> {
    let kty = m.int(1);
    let alg = match m.int(3) {
        Some(Cbor::Int(a)) => *a as i64,
        _ => 0,
    };
    let crv = m.int(-1);
    let jwk = match (kty, crv) {
        (Some(Cbor::Int(2)), Some(Cbor::Int(1))) => json!({"kty": "EC", "crv": "P-256", "x": b64url(bytes_of(m.int(-2))?), "y": b64url(bytes_of(m.int(-3))?)}),
        (Some(Cbor::Int(1)), Some(Cbor::Int(6))) => json!({"kty": "OKP", "crv": "Ed25519", "x": b64url(bytes_of(m.int(-2))?)}),
        (Some(Cbor::Int(3)), _) => json!({"kty": "RSA", "n": b64url(bytes_of(m.int(-1))?), "e": b64url(bytes_of(m.int(-2))?)}),
        // AKP (algorithm key pair, draft-ietf-cose-dilithium): the public key in -1, its algorithm in 3.
        (Some(Cbor::Int(7)), _) => {
            let Some(level) = algs::by_cose(alg).and_then(|a| mldsa::Level::by_name(a.name)) else {
                return Err(format!("unsupported AKP algorithm {alg}"));
            };
            let pk = bytes_of(m.int(-1))?;
            if pk.len() != mldsa::public_key_len(level) {
                return Err("bad ML-DSA key".into());
            }
            json!({"kty": "AKP", "alg": level.name(), "pub": b64url(pk)})
        }
        _ => {
            let k = match kty {
                Some(Cbor::Int(i)) => i.to_string(),
                _ => "undefined".into(),
            };
            return Err(format!("unsupported COSE key (kty {k})"));
        }
    };
    Ok(CoseKey { alg, jwk })
}

// ---------- authenticator data ----------

#[derive(Clone, Debug)]
pub struct AuthData {
    pub rp_id_hash: Vec<u8>,
    pub flags: u8,
    pub counter: u32,
    pub credential_id: Option<Vec<u8>>,
    pub public_key: Option<CoseKey>,
}

pub fn parse_auth_data(b: &[u8]) -> Result<AuthData, String> {
    if b.len() < 37 {
        return Err("authenticator data too short".into());
    }
    let mut out = AuthData {
        rp_id_hash: b[..32].to_vec(),
        flags: b[32],
        counter: u32::from_be_bytes([b[33], b[34], b[35], b[36]]),
        credential_id: None,
        public_key: None,
    };
    if out.flags & FLAG_AT != 0 {
        let mut off = 37 + 16; // aaguid
        need(b, off, 2).map_err(|_| "authenticator data too short".to_string())?;
        let len = u16::from_be_bytes([b[off], b[off + 1]]) as usize;
        off += 2;
        let end = (off + len).min(b.len());
        out.credential_id = Some(b[off.min(b.len())..end].to_vec());
        off += len;
        // The COSE key is the first CBOR item after the id; extensions may follow it.
        out.public_key = Some(cose_to_jwk(&cbor_decode(b.get(off..).unwrap_or(&[]))?)?);
    }
    Ok(out)
}

// ---------- registration and assertion ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WebAuthnCredential {
    /// base64url credential id
    pub credential_id: String,
    pub alg: i64,
    pub jwk: Value,
    pub rp_id: String,
    /// Origins the approval page may be served from, such as "http://localhost:7070".
    pub origins: Vec<String>,
}

impl WebAuthnCredential {
    /// Whether the two are one passkey: one public key, whatever id each of them has for it.
    pub fn is_same_key(&self, other: &WebAuthnCredential) -> bool {
        let numbers = |c: &WebAuthnCredential| {
            ["x", "y", "n", "e", "pub"].map(|k| jwk_bytes(&c.jwk, k).map_or(vec![], |b| b.into_iter().skip_while(|b| *b == 0).collect()))
        };
        self.alg == other.alg && numbers(self) == numbers(other)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    pub credential_id: String,
    pub attestation_object: String,
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assertion {
    pub credential_id: String,
    pub authenticator_data: String,
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    pub signature: String,
}

fn check_client_data(raw: &str, ty: &str, challenge: &[u8], origins: &[String]) -> Result<(), String> {
    let text = String::from_utf8_lossy(&b64_decode_lenient(raw)).into_owned();
    let cd: Value = serde_json::from_str(&text).map_err(|e| format!("clientDataJSON is not JSON: {e}"))?;
    let field = |k: &str| match cd.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => "undefined".into(),
    };
    if cd.get("type").and_then(Value::as_str) != Some(ty) {
        return Err(format!("clientData type is {}, expected {ty}", field("type")));
    }
    if cd.get("challenge").and_then(Value::as_str) != Some(b64url(challenge).as_str()) {
        return Err("challenge does not match".into());
    }
    let origin = cd.get("origin").and_then(Value::as_str);
    if !origin.is_some_and(|o| origins.iter().any(|x| x == o)) {
        return Err(format!("origin {} is not allowed (allowed: {})", field("origin"), origins.join(", ")));
    }
    let truthy = match cd.get("crossOrigin") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        _ => true,
    };
    if truthy {
        return Err("cross-origin requests are not accepted".into());
    }
    Ok(())
}

/// Read the new credential's public key from a registration and check it was made for this challenge.
pub fn verify_registration(reg: &Registration, challenge: &[u8], rp_id: &str, origins: &[String]) -> Result<(WebAuthnCredential, u8), String> {
    check_client_data(&reg.client_data_json, "webauthn.create", challenge, origins)?;
    let att = cbor_decode(&b64_decode_lenient(&reg.attestation_object))?;
    let auth = parse_auth_data(bytes_of(att.text("authData")).map_err(|_| "attestation has no authData".to_string())?)?;
    if auth.rp_id_hash != sha256(rp_id.as_bytes()) {
        return Err("registration is for a different relying party".into());
    }
    if auth.flags & FLAG_UP == 0 {
        return Err("the authenticator did not report user presence".into());
    }
    let (Some(id), Some(pk)) = (auth.credential_id, auth.public_key) else { return Err("registration has no credential".into()) };
    if b64url(&id) != reg.credential_id {
        return Err("credential id mismatch".into());
    }
    Ok((WebAuthnCredential { credential_id: reg.credential_id.clone(), alg: pk.alg, jwk: pk.jwk, rp_id: rp_id.into(), origins: origins.to_vec() }, auth.flags))
}

/// A passkey registered here before, from its id and the COSE key its registration carried.
pub fn known_credential(credential_id: &str, cose: &[u8], rp_id: &str, origins: &[String]) -> Result<WebAuthnCredential, String> {
    let id = b64_decode_lenient(credential_id);
    if id.is_empty() || b64url(&id) != credential_id {
        return Err("the credential id is not base64url".into());
    }
    let pk = cose_to_jwk(&cbor_decode(cose)?)?;
    Ok(WebAuthnCredential { credential_id: credential_id.into(), alg: pk.alg, jwk: pk.jwk, rp_id: rp_id.into(), origins: origins.to_vec() })
}

#[derive(Clone, Debug, Default)]
pub struct AssertionCheck {
    pub ok: bool,
    pub error: Option<String>,
    pub present: bool,
    pub verified: bool,
    pub counter: u32,
    pub flags: u8,
}

/// Verify a WebAuthn assertion over `challenge` (the hash of what is being approved).
pub fn verify_assertion(a: &Assertion, cred: &WebAuthnCredential, challenge: &[u8]) -> AssertionCheck {
    match assertion_inner(a, cred, challenge) {
        Ok(c) => c,
        Err(e) => AssertionCheck { error: Some(e), ..Default::default() },
    }
}

fn assertion_inner(a: &Assertion, cred: &WebAuthnCredential, challenge: &[u8]) -> Result<AssertionCheck, String> {
    if a.credential_id != cred.credential_id {
        return Err("signed by a different credential".into());
    }
    check_client_data(&a.client_data_json, "webauthn.get", challenge, &cred.origins)?;
    let auth_data = b64_decode_lenient(&a.authenticator_data);
    let auth = parse_auth_data(&auth_data)?;
    if auth.rp_id_hash != sha256(cred.rp_id.as_bytes()) {
        return Err("assertion is for a different relying party".into());
    }
    let mut signed = auth_data.clone();
    signed.extend(sha256(&b64_decode_lenient(&a.client_data_json)));
    let sig = b64_decode_lenient(&a.signature);
    let ok = match cred.alg {
        ALG_EDDSA => verify_jwk_ed25519(&cred.jwk, &signed, &sig)?,
        ALG_ES256 => verify_jwk_es256(&cred.jwk, &signed, &sig)?,
        ALG_RS256 => verify_jwk_rs256(&cred.jwk, &signed, &sig)?,
        // A passkey signs with ML-DSA's empty context (draft-ietf-cose-dilithium).
        ALG_MLDSA44 => mldsa::verify(mldsa::Level::L44, &jwk_bytes(&cred.jwk, "pub")?, &signed, b"", &sig),
        ALG_MLDSA65 => mldsa::verify(mldsa::Level::L65, &jwk_bytes(&cred.jwk, "pub")?, &signed, b"", &sig),
        _ => false,
    };
    if !ok {
        return Err("bad signature".into());
    }
    Ok(AssertionCheck { ok, error: None, present: auth.flags & FLAG_UP != 0, verified: auth.flags & FLAG_UV != 0, counter: auth.counter, flags: auth.flags })
}

fn jwk_bytes(jwk: &Value, k: &str) -> Result<Vec<u8>, String> {
    jwk.get(k).and_then(Value::as_str).map(b64_decode_lenient).ok_or_else(|| format!("JWK has no {k}"))
}

fn verify_jwk_ed25519(jwk: &Value, data: &[u8], sig: &[u8]) -> Result<bool, String> {
    let x = jwk_bytes(jwk, "x")?;
    shadow_crypto::check_key(shadow_crypto::ED25519, &x).map_err(|_| "bad Ed25519 key".to_string())?;
    Ok(shadow_crypto::ed25519_verify(&x, data, sig))
}

fn verify_jwk_es256(jwk: &Value, data: &[u8], sig: &[u8]) -> Result<bool, String> {
    let (x, y) = (jwk_bytes(jwk, "x")?, jwk_bytes(jwk, "y")?);
    if x.len() != 32 || y.len() != 32 {
        return Err("bad P-256 key".into());
    }
    let q = [&[4u8][..], &x, &y].concat();
    shadow_crypto::check_key(shadow_crypto::ECDSA_P256_SHA256, &q).map_err(|_| "bad P-256 key".to_string())?;
    Ok(shadow_crypto::p256_verify_der(&q, data, sig))
}

fn verify_jwk_rs256(jwk: &Value, data: &[u8], sig: &[u8]) -> Result<bool, String> {
    let k = shadow_crypto::rsa_der(&jwk_bytes(jwk, "n")?, &jwk_bytes(jwk, "e")?)?;
    shadow_crypto::check_key(shadow_crypto::RSA_PKCS1_SHA256, &k)?;
    Ok(shadow_crypto::rsa_verify(&k, data, sig))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://hub.test";
    const RP: &str = "hub.test";

    fn bstr(b: &[u8]) -> Vec<u8> {
        let mut out = if b.len() < 24 {
            vec![0x40 | b.len() as u8]
        } else if b.len() < 256 {
            vec![0x58, b.len() as u8]
        } else {
            vec![0x59, (b.len() >> 8) as u8, b.len() as u8]
        };
        out.extend(b);
        out
    }
    fn tstr(s: &str) -> Vec<u8> {
        let mut out = vec![0x60 | s.len() as u8];
        out.extend(s.as_bytes());
        out
    }
    fn client_data(ty: &str, challenge: &[u8]) -> String {
        b64url(json!({ "type": ty, "challenge": b64url(challenge), "origin": ORIGIN, "crossOrigin": false }).to_string().as_bytes())
    }

    /// An ML-DSA-65 passkey, as a passkey manager that makes post-quantum passkeys sends it.
    #[test]
    fn an_mldsa65_passkey_registers_and_signs() {
        let seed = [9u8; 32];
        let pk = mldsa::public_key(mldsa::Level::L65, &seed);
        // COSE AKP key {1: 7, 3: -49, -1: pub}
        let mut cose = vec![0xa3, 0x01, 0x07, 0x03, 0x38, 48, 0x20];
        cose.extend(bstr(&pk));
        let id = vec![5u8; 16];
        let mut auth = sha256(RP.as_bytes()).to_vec();
        auth.push(FLAG_UP | FLAG_UV | FLAG_AT);
        auth.extend(0u32.to_be_bytes());
        auth.extend([0u8; 16]);
        auth.extend((id.len() as u16).to_be_bytes());
        auth.extend(&id);
        auth.extend(cose);
        let mut att = vec![0xa3];
        att.extend(tstr("fmt"));
        att.extend(tstr("none"));
        att.extend(tstr("attStmt"));
        att.push(0xa0);
        att.extend(tstr("authData"));
        att.extend(bstr(&auth));
        let challenge = [1u8; 32];
        let reg = Registration { credential_id: b64url(&id), attestation_object: b64url(&att), client_data_json: client_data("webauthn.create", &challenge) };
        let (cred, _) = verify_registration(&reg, &challenge, RP, &[ORIGIN.into()]).unwrap();
        assert_eq!(cred.alg, ALG_MLDSA65);
        assert_eq!(cred.jwk["kty"], "AKP");

        let challenge = [2u8; 32];
        let mut auth = sha256(RP.as_bytes()).to_vec();
        auth.push(FLAG_UP | FLAG_UV);
        auth.extend(1u32.to_be_bytes());
        let cdj = client_data("webauthn.get", &challenge);
        let signed = [auth.clone(), sha256(&b64_decode_lenient(&cdj)).to_vec()].concat();
        let sig = mldsa::sign(mldsa::Level::L65, &seed, &signed, b"").unwrap();
        let a = Assertion { credential_id: b64url(&id), authenticator_data: b64url(&auth), client_data_json: cdj.clone(), signature: b64url(&sig) };
        let c = verify_assertion(&a, &cred, &challenge);
        assert!(c.ok && c.present && c.verified, "{:?}", c.error);
        let other = mldsa::sign(mldsa::Level::L65, &[8u8; 32], &signed, b"").unwrap();
        let bad = Assertion { signature: b64url(&other), ..a };
        assert!(!verify_assertion(&bad, &cred, &challenge).ok);
    }

    #[test]
    fn an_rsa_passkey_has_a_key_of_2048_bits_or_more() {
        let vectors = concat!(env!("CARGO_MANIFEST_DIR"), "/../shadow-crypto/tests/vectors/rsa-pkcs1-sha256.json");
        let vectors: Value = serde_json::from_slice(&std::fs::read(vectors).unwrap()).unwrap();
        let hex = |i: usize| -> Vec<u8> {
            let s = vectors["cases"][0][i].as_str().unwrap();
            (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
        };
        // The key is DER: the modulus and the exponent, each after a header.
        let (key, sig) = (hex(0), hex(2));
        let jwk = json!({ "n": b64url(&key[9..265]), "e": b64url(&key[267..]) });
        assert_eq!(verify_jwk_rs256(&jwk, b"", &sig), Ok(true));
        assert_eq!(verify_jwk_rs256(&jwk, b"x", &sig), Ok(false));

        let mut n = [0; 128];
        (n[0], n[127]) = (0x80, 1);
        let short = verify_jwk_rs256(&json!({ "n": b64url(&n), "e": "AQAB" }), b"", &sig);
        assert!(short.unwrap_err().contains("at least 2048 bits"));
    }

    #[test]
    fn a_passkey_is_the_same_one_whatever_id_its_record_has() {
        let cred = |id: &str, jwk: Value| WebAuthnCredential { credential_id: id.into(), alg: ALG_ES256, jwk, rp_id: RP.into(), origins: vec![] };
        let one = cred("AQID", json!({ "kty": "EC", "crv": "P-256", "x": "AQ", "y": "Ag" }));
        assert!(one.is_same_key(&cred("BAUG", json!({ "y": "AAI", "x": "AQ==" }))));
        assert!(!one.is_same_key(&cred("AQID", json!({ "x": "AQ", "y": "Aw" }))));
    }
}
