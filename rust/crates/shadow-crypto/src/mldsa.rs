//! ML-DSA (FIPS 204) signing and verification, through RustCrypto's ml-dsa crate.
//!
//! Keys are kept as their 32-byte seed (FIPS 204's ξ), the smallest form and the
//! one every implementation can expand. Signatures are deterministic over a
//! message and a context string of at most 255 bytes.

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa44, MlDsa65, MlDsa87, MlDsaParams, Signature, SigningKey, VerifyingKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    L44,
    L65,
    L87,
}

impl Level {
    pub fn by_name(name: &str) -> Option<Level> {
        match name {
            crate::algs::MLDSA44 => Some(Level::L44),
            crate::algs::MLDSA65 => Some(Level::L65),
            crate::algs::MLDSA87 => Some(Level::L87),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::L44 => crate::algs::MLDSA44,
            Level::L65 => crate::algs::MLDSA65,
            Level::L87 => crate::algs::MLDSA87,
        }
    }
}

fn signing_key<P: MlDsaParams>(seed: &[u8; 32]) -> SigningKey<P> {
    SigningKey::<P>::from_seed(&(*seed).into())
}

/// The public key (FIPS 204 encoding) of the key made from `seed`.
pub fn public_key(level: Level, seed: &[u8; 32]) -> Vec<u8> {
    fn pk<P: MlDsaParams>(seed: &[u8; 32]) -> Vec<u8> {
        signing_key::<P>(seed).expanded_key().verifying_key().encode().to_vec()
    }
    match level {
        Level::L44 => pk::<MlDsa44>(seed),
        Level::L65 => pk::<MlDsa65>(seed),
        Level::L87 => pk::<MlDsa87>(seed),
    }
}

/// Sign `message` under `context`. Err only for a context over 255 bytes.
pub fn sign(level: Level, seed: &[u8; 32], message: &[u8], context: &[u8]) -> Result<Vec<u8>, String> {
    fn s<P: MlDsaParams>(seed: &[u8; 32], m: &[u8], ctx: &[u8]) -> Result<Vec<u8>, String> {
        let k = signing_key::<P>(seed);
        let sig = k.expanded_key().sign_deterministic(m, ctx).map_err(|_| "ML-DSA context is longer than 255 bytes".to_string())?;
        Ok(sig.encode().to_vec())
    }
    match level {
        Level::L44 => s::<MlDsa44>(seed, message, context),
        Level::L65 => s::<MlDsa65>(seed, message, context),
        Level::L87 => s::<MlDsa87>(seed, message, context),
    }
}

/// Does `sig` verify for `message` under `context` with this public key? Malformed input is false.
pub fn verify(level: Level, public: &[u8], message: &[u8], context: &[u8], sig: &[u8]) -> bool {
    fn v<P: MlDsaParams>(public: &[u8], m: &[u8], ctx: &[u8], sig: &[u8]) -> bool {
        let Ok(pk) = EncodedVerifyingKey::<P>::try_from(public) else { return false };
        let Ok(es) = EncodedSignature::<P>::try_from(sig) else { return false };
        let Some(sig) = Signature::<P>::decode(&es) else { return false };
        VerifyingKey::<P>::decode(&pk).verify_with_context(m, ctx, &sig)
    }
    match level {
        Level::L44 => v::<MlDsa44>(public, message, context, sig),
        Level::L65 => v::<MlDsa65>(public, message, context, sig),
        Level::L87 => v::<MlDsa87>(public, message, context, sig),
    }
}

/// The public key's length in bytes, to reject a wrong-sized key early.
pub fn public_key_len(level: Level) -> usize {
    match level {
        Level::L44 => 1312,
        Level::L65 => 1952,
        Level::L87 => 2592,
    }
}

/// A signature's length in bytes.
pub fn signature_len(level: Level) -> usize {
    match level {
        Level::L44 => 2420,
        Level::L65 => 3309,
        Level::L87 => 4627,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_verifies_in_every_level() {
        for level in [Level::L44, Level::L65, Level::L87] {
            let seed = [7u8; 32];
            let pk = public_key(level, &seed);
            assert_eq!(pk.len(), public_key_len(level));
            let sig = sign(level, &seed, b"hello", b"shadowlang-env").unwrap();
            assert_eq!(sig.len(), signature_len(level));
            assert!(verify(level, &pk, b"hello", b"shadowlang-env", &sig));
            assert!(!verify(level, &pk, b"hellp", b"shadowlang-env", &sig));
            assert!(!verify(level, &pk, b"hello", b"shadowlang-trust", &sig), "the context is part of what is signed");
            assert!(!verify(level, &pk[1..], b"hello", b"shadowlang-env", &sig));
            assert!(!verify(level, &pk, b"hello", b"shadowlang-env", &sig[1..]));
            assert_eq!(sign(level, &seed, b"hello", b"shadowlang-env").unwrap(), sig, "deterministic");
        }
    }
}
