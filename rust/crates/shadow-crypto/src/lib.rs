//! Shadowlang's cryptography, in one place: the algorithm table (`algs`), ML-DSA
//! (`mldsa`), hashes, HMAC, constant-time comparison and signature verification
//! by complete scheme name (`schemes`).
//!
//! Everything here is pure: same input, same answer, no clock, no randomness.
//! The runtime's `Crypto.*` builtins, the passkey checks in shadow-webauthn and
//! shadow-deploy's trust log all call this crate, so a verifier exists once.
//!
//! There is no signing with secret keys here outside tests: programs never hold
//! private keys. ML-DSA signing stays in
//! `mldsa` for shadow-deploy's software keys.

pub mod algs;
pub mod mldsa;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha384, Sha512};
use sha3::{Sha3_256, Sha3_512};
use subtle::ConstantTimeEq;

// ---------- hashes ----------

/// Hash names `hash` and `hmac` know, in the order `Crypto.schemes` style lists use.
pub const HASHES: &[&str] = &["sha256", "sha384", "sha512", "sha3-256", "sha3-512"];

/// The raw digest of `data`, or None for a name this crate does not know.
pub fn hash(alg: &str, data: &[u8]) -> Option<Vec<u8>> {
    Some(match alg {
        "sha256" => Sha256::digest(data).to_vec(),
        "sha384" => Sha384::digest(data).to_vec(),
        "sha512" => Sha512::digest(data).to_vec(),
        "sha3-256" => Sha3_256::digest(data).to_vec(),
        "sha3-512" => Sha3_512::digest(data).to_vec(),
        _ => return None,
    })
}

/// A digest's length in bytes, for a known hash.
pub fn hash_len(alg: &str) -> Option<usize> {
    Some(match alg {
        "sha256" | "sha3-256" => 32,
        "sha384" => 48,
        "sha512" | "sha3-512" => 64,
        _ => return None,
    })
}

/// HMAC (RFC 2104) of `data` under `key` with a hash `hash` knows. Any key length works.
pub fn hmac(alg: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    fn run<M: Mac + hmac::digest::KeyInit>(key: &[u8], data: &[u8]) -> Vec<u8> {
        // KeyInit::new_from_slice never fails for HMAC: any key length is allowed.
        let mut m = <M as hmac::digest::KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
        m.update(data);
        m.finalize().into_bytes().to_vec()
    }
    Some(match alg {
        "sha256" => run::<Hmac<Sha256>>(key, data),
        "sha384" => run::<Hmac<Sha384>>(key, data),
        "sha512" => run::<Hmac<Sha512>>(key, data),
        "sha3-256" => run::<Hmac<Sha3_256>>(key, data),
        "sha3-512" => run::<Hmac<Sha3_512>>(key, data),
        _ => return None,
    })
}

/// Most PBKDF2 iterations accepted: more only costs time.
pub const PBKDF2_MAX_ITERATIONS: i64 = 10_000_000;
/// Longest PBKDF2 output accepted, in bytes.
pub const PBKDF2_MAX_LENGTH: i64 = 1024;

/// PBKDF2 (RFC 8018) with HMAC over a hash `hash` knows: `length` bytes derived from `password`
/// and `salt` in `iterations` rounds. None for an unknown hash, fewer than 1 or more than
/// PBKDF2_MAX_ITERATIONS rounds, or a length outside 1..=PBKDF2_MAX_LENGTH.
pub fn pbkdf2(alg: &str, password: &[u8], salt: &[u8], iterations: i64, length: i64) -> Option<Vec<u8>> {
    if !(1..=PBKDF2_MAX_ITERATIONS).contains(&iterations) || !(1..=PBKDF2_MAX_LENGTH).contains(&length) {
        return None;
    }
    let (rounds, mut out) = (iterations as u32, vec![0u8; length as usize]);
    match alg {
        "sha256" => pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, rounds, &mut out),
        "sha384" => pbkdf2::pbkdf2_hmac::<Sha384>(password, salt, rounds, &mut out),
        "sha512" => pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, rounds, &mut out),
        "sha3-256" => pbkdf2::pbkdf2_hmac::<Sha3_256>(password, salt, rounds, &mut out),
        "sha3-512" => pbkdf2::pbkdf2_hmac::<Sha3_512>(password, salt, rounds, &mut out),
        _ => return None,
    }
    Some(out)
}

/// Steps of PBKDF2: two hash blocks per round per output block of the hash.
pub fn pbkdf2_cost(alg: &str, password_len: usize, salt_len: usize, iterations: i64, length: i64) -> i64 {
    let block = hash_len(alg).unwrap_or(32) as i64;
    let blocks = (length.max(1) + block - 1) / block;
    let round = 2 * block_of(alg).1;
    hash_cost(alg, password_len) + hash_cost(alg, salt_len) + round * iterations.clamp(0, PBKDF2_MAX_ITERATIONS) * blocks
}

/// Are `a` and `b` the same bytes? Takes the same time wherever they differ, for equal lengths.
/// Different lengths answer false at once: a length is not a secret.
pub fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

// ---------- signature schemes ----------

/// A complete signature scheme: the hash, padding and encoding are part of the name, so the same
/// bytes can never be read two ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scheme {
    pub name: &'static str,
    pub post_quantum: bool,
    /// Its COSE algorithm number, where one is assigned (RFC 9053, RFC 9964).
    pub cose: Option<i64>,
    /// The steps of checking a signature of a short message, for RSA with a key of 2048 bits. A
    /// step is about 64 ns here, as for all data that a built-in goes through
    /// (shadow-runtime/src/cost.rs).
    pub cost: i64,
}

pub const MLDSA44: &str = "mldsa44";
pub const MLDSA65: &str = "mldsa65";
pub const MLDSA87: &str = "mldsa87";
pub const ED25519_MLDSA65: &str = "ed25519+mldsa65";
pub const ED25519: &str = "ed25519";
pub const ECDSA_P256_SHA256: &str = "ecdsa-p256-sha256";
pub const ECDSA_P256_SHA256_RAW: &str = "ecdsa-p256-sha256-raw";
pub const RSA_PKCS1_SHA256: &str = "rsa-pkcs1-sha256";

/// Every scheme `verify` knows, post-quantum first. This order is `Crypto.schemes()`.
pub const SCHEMES: &[Scheme] = &[
    Scheme { name: MLDSA44, post_quantum: true, cose: Some(algs::COSE_MLDSA44), cost: 1_400 },
    Scheme { name: MLDSA65, post_quantum: true, cose: Some(algs::COSE_MLDSA65), cost: 2_100 },
    Scheme { name: MLDSA87, post_quantum: true, cose: Some(algs::COSE_MLDSA87), cost: 3_400 },
    Scheme { name: ED25519_MLDSA65, post_quantum: true, cose: None, cost: 2_900 },
    Scheme { name: ED25519, post_quantum: false, cose: Some(algs::COSE_EDDSA), cost: 800 },
    Scheme { name: ECDSA_P256_SHA256, post_quantum: false, cose: Some(algs::COSE_ES256), cost: 4_000 },
    Scheme { name: ECDSA_P256_SHA256_RAW, post_quantum: false, cose: None, cost: 4_000 },
    Scheme { name: RSA_PKCS1_SHA256, post_quantum: false, cose: Some(algs::COSE_RS256), cost: 2_900 },
];

pub fn scheme(name: &str) -> Option<&'static Scheme> {
    SCHEMES.iter().find(|s| s.name == name)
}

/// The scheme a COSE algorithm number verifies with (ES256 is the DER form WebAuthn sends).
pub fn scheme_by_cose(n: i64) -> Option<&'static Scheme> {
    SCHEMES.iter().find(|s| s.cose == Some(n))
}

/// Steps of checking a signature over `message_len` bytes: the scheme's own, and hashing the message.
/// RSA takes longer the longer its key is.
pub fn verify_cost(scheme_name: &str, key_len: usize, message_len: usize) -> i64 {
    let Some(s) = scheme(scheme_name) else { return 1 };
    let message = |alg| hash_cost(alg, message_len) - hash_cost(alg, 0);
    match s.name {
        RSA_PKCS1_SHA256 => rsa_cost(key_len) + message("sha256"),
        ED25519 => s.cost + message("sha512"),
        // ML-DSA hashes with SHAKE256, which takes as long as SHA3-256.
        ED25519_MLDSA65 => s.cost + message("sha512") + message("sha3-256"),
        _ => s.cost + message(if s.post_quantum { "sha3-256" } else { "sha256" }),
    }
}

/// What the runtime charges for a signature under an RSA key that is `len` bytes long, or whose
/// signatures are: about quadratic in that, whatever the key's exponent. One that is longer than the
/// longest key is refused unused.
pub fn rsa_cost(len: usize) -> i64 {
    let used = len.min(RSA_MAX_BITS / 8 + 32) as i64;
    used * used / 25 + len as i64 / 64
}

/// Steps of `check_key`: reading the key, and finding the second coordinate of a point that comes as
/// one.
pub fn check_key_cost(scheme_name: &str, key_len: usize) -> i64 {
    let point = match scheme_name {
        ED25519 | ED25519_MLDSA65 => 80,
        ECDSA_P256_SHA256 | ECDSA_P256_SHA256_RAW if key_len == 33 => 140,
        _ => 0,
    };
    1 + key_len as i64 / 64 + point
}

/// The bytes of a hash's block, and the steps that a block takes.
fn block_of(alg: &str) -> (i64, i64) {
    match alg {
        "sha384" | "sha512" => (128, 4),
        "sha3-256" => (136, 6),
        "sha3-512" => (72, 6),
        _ => (64, 1),
    }
}

/// Steps of hashing `n` bytes with `alg`: those of its blocks.
pub fn hash_cost(alg: &str, n: usize) -> i64 {
    let (bytes, steps) = block_of(alg);
    steps * (1 + n as i64 / bytes)
}

/// Largest RSA modulus accepted, in bits: bigger keys only cost time.
pub const RSA_MAX_BITS: usize = 8192;
/// Smallest RSA modulus accepted, in bits.
pub const RSA_MIN_BITS: usize = 2048;

/// The domain-separation prefix for the hybrid: both parts sign `prefix ‖ message`, so neither
/// part of a hybrid signature verifies as a plain Ed25519 or ML-DSA-65 signature of `message`.
pub const HYBRID_PREFIX: &[u8] = b"shadowlang ed25519+mldsa65\0";

/// Why `key` would never verify under `scheme_name`, or Ok if it may.
pub fn check_key(scheme_name: &str, key: &[u8]) -> Result<(), String> {
    match scheme_name {
        MLDSA44 | MLDSA65 | MLDSA87 => {
            let level = mldsa::Level::by_name(scheme_name).expect("ML-DSA scheme names are levels");
            let want = mldsa::public_key_len(level);
            if key.len() != want {
                return Err(format!("{scheme_name} keys are {want} bytes, this one is {}", key.len()));
            }
            Ok(())
        }
        ED25519_MLDSA65 => {
            let want = 32 + mldsa::public_key_len(mldsa::Level::L65);
            if key.len() != want {
                return Err(format!("{ED25519_MLDSA65} keys are {want} bytes (Ed25519 then ML-DSA-65), this one is {}", key.len()));
            }
            check_key(ED25519, &key[..32])
        }
        ED25519 => ed25519_key(key).map(|_| ()),
        ECDSA_P256_SHA256 | ECDSA_P256_SHA256_RAW => p256_key(key).map(|_| ()),
        RSA_PKCS1_SHA256 => rsa_key(key).map(|_| ()),
        other => Err(format!("unknown signature scheme '{other}' (known: {})", SCHEMES.iter().map(|s| s.name).collect::<Vec<_>>().join(", "))),
    }
}

/// Does `signature` verify for `message` with `key` under `scheme_name`? False for a bad
/// signature, a malformed key, or a scheme this crate does not know.
pub fn verify(scheme_name: &str, key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    match scheme_name {
        MLDSA44 | MLDSA65 | MLDSA87 => {
            let level = mldsa::Level::by_name(scheme_name).expect("ML-DSA scheme names are levels");
            // Programs and passkeys sign with ML-DSA's empty context (RFC 9964).
            key.len() == mldsa::public_key_len(level) && mldsa::verify(level, key, message, b"", signature)
        }
        ED25519_MLDSA65 => {
            let pq_len = mldsa::public_key_len(mldsa::Level::L65);
            if key.len() != 32 + pq_len || signature.len() != 64 + mldsa::signature_len(mldsa::Level::L65) {
                return false;
            }
            let m = [HYBRID_PREFIX, message].concat();
            // Both parts must verify; check both so the time doesn't say which part was wrong.
            let a = ed25519_verify(&key[..32], &m, &signature[..64]);
            let b = mldsa::verify(mldsa::Level::L65, &key[32..], &m, b"", &signature[64..]);
            a & b
        }
        ED25519 => ed25519_verify(key, message, signature),
        ECDSA_P256_SHA256 => p256_verify_der(key, message, signature),
        ECDSA_P256_SHA256_RAW => p256_verify_raw(key, message, signature),
        RSA_PKCS1_SHA256 => rsa_verify(key, message, signature),
        _ => false,
    }
}

// ---------- the classical verifiers ----------

fn ed25519_key(key: &[u8]) -> Result<ed25519_dalek::VerifyingKey, String> {
    let k: [u8; 32] = key.try_into().map_err(|_| format!("ed25519 keys are 32 bytes, this one is {}", key.len()))?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&k).map_err(|_| "not an Ed25519 public key (not a point on the curve)".to_string())?;
    if vk.is_weak() {
        return Err("a small-order Ed25519 key, which anyone can sign for".into());
    }
    Ok(vk)
}

/// Ed25519 (RFC 8032) with strict verification: canonical S, no small-order keys or R.
pub fn ed25519_verify(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let Ok(vk) = ed25519_key(key) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(signature) else { return false };
    vk.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&sig)).is_ok()
}

fn p256_key(key: &[u8]) -> Result<p256::ecdsa::VerifyingKey, String> {
    if key.len() != 65 && key.len() != 33 {
        return Err(format!("P-256 keys are a 65-byte (or 33-byte compressed) SEC1 point, this one is {} bytes", key.len()));
    }
    p256::ecdsa::VerifyingKey::from_sec1_bytes(key).map_err(|_| "not a P-256 public key (not a point on the curve)".to_string())
}

/// ECDSA over P-256 with SHA-256, the signature DER-encoded (as WebAuthn and X.509 send it).
pub fn p256_verify_der(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use p256::ecdsa::signature::Verifier;
    let Ok(k) = p256_key(key) else { return false };
    let Ok(s) = p256::ecdsa::Signature::from_der(signature) else { return false };
    k.verify(message, &s).is_ok()
}

/// ECDSA over P-256 with SHA-256, the signature as 64 bytes `r ‖ s` (as COSE and JWS send it).
pub fn p256_verify_raw(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use p256::ecdsa::signature::Verifier;
    let Ok(k) = p256_key(key) else { return false };
    if signature.len() != 64 {
        return false;
    }
    let Ok(s) = p256::ecdsa::Signature::from_slice(signature) else { return false };
    k.verify(message, &s).is_ok()
}

fn rsa_key(key: &[u8]) -> Result<rsa::PublicKey, String> {
    use rsa::traits::PublicKeyParts;
    let not_one = || "not an RSA public key (a DER RSAPublicKey: modulus and exponent)".to_string();
    let k = rsa::pkcs1::RsaPublicKeyRef::try_from(key).map_err(|_| not_one())?;
    let k = rsa_of(k.modulus.as_bytes(), k.public_exponent.as_bytes()).map_err(|_| not_one())?;
    let bits = k.n().bit_width_vartime() as usize;
    if bits < RSA_MIN_BITS {
        return Err(format!("RSA keys need a modulus of at least {RSA_MIN_BITS} bits, this one has {bits}"));
    }
    if bits > RSA_MAX_BITS {
        return Err(format!("RSA keys over {RSA_MAX_BITS} bits are not accepted, this one has {bits}"));
    }
    Ok(k)
}

/// The key with this modulus and exponent. Small ones too: [`rsa_key`] says what is wrong with those.
fn rsa_of(n: &[u8], e: &[u8]) -> rsa::Result<rsa::PublicKey> {
    // The work goes by how many bytes a number is made of, and zeros before it are some.
    let number = |b: &[u8]| rsa::BoxedUint::from_be_slice_vartime(&b[b.iter().take_while(|x| **x == 0).count()..]);
    let (n, e) = (number(n), number(e));
    rsa::PublicKey::new_with_size_limits(n, e, 1..=RSA_MAX_BITS)
}

/// An RSA public key as DER `RSAPublicKey`, from its big-endian modulus and exponent (as COSE and
/// JWK keys carry them). Err when the numbers don't make a key.
pub fn rsa_der(n: &[u8], e: &[u8]) -> Result<Vec<u8>, String> {
    use rsa::pkcs1::EncodeRsaPublicKey;
    let k = rsa_of(n, e).map_err(|e| format!("bad RSA key: {e}"))?;
    k.to_pkcs1_der().map(|d| d.as_bytes().to_vec()).map_err(|e| format!("bad RSA key: {e}"))
}

/// RSASSA-PKCS1-v1_5 with SHA-256 (RS256), the key as DER `RSAPublicKey`.
pub fn rsa_verify(key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    use rsa::signature::Verifier;
    let Ok(k) = rsa_key(key) else { return false };
    let vk = rsa::pkcs1v15::VerifyingKey::<rsa::sha2::Sha256>::new(k);
    let Ok(s) = rsa::pkcs1v15::Signature::try_from(signature) else { return false };
    vk.verify(message, &s).is_ok()
}

#[cfg(test)]
mod tests;
