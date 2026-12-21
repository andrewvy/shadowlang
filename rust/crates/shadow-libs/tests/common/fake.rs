//! Software passkeys: what a browser's navigator.credentials answers for a passkey made with each
//! algorithm the passkeys library accepts, with fixed keys so tests need no randomness.
#![allow(dead_code)]

use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub const ORIGIN: &str = "https://hub.test";
pub const RP: &str = "hub.test";
pub const UP: u8 = 0x01;
pub const UV: u8 = 0x04;
pub const BE: u8 = 0x08;
pub const BS: u8 = 0x10;
pub const AT: u8 = 0x40;
pub const ED: u8 = 0x80;

pub fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

// ---------- a CBOR encoder, enough for COSE keys and attestation objects ----------

pub fn head(major: u8, n: u64) -> Vec<u8> {
    let m = major << 5;
    match n {
        0..=23 => vec![m | n as u8],
        24..=0xff => vec![m | 24, n as u8],
        0x100..=0xffff => [vec![m | 25], (n as u16).to_be_bytes().to_vec()].concat(),
        0x10000..=0xffff_ffff => [vec![m | 26], (n as u32).to_be_bytes().to_vec()].concat(),
        _ => [vec![m | 27], n.to_be_bytes().to_vec()].concat(),
    }
}
pub fn int(n: i64) -> Vec<u8> {
    if n >= 0 { head(0, n as u64) } else { head(1, (-1 - n) as u64) }
}
pub fn bytes(b: &[u8]) -> Vec<u8> {
    [head(2, b.len() as u64), b.to_vec()].concat()
}
pub fn text(s: &str) -> Vec<u8> {
    [head(3, s.len() as u64), s.as_bytes().to_vec()].concat()
}
pub fn map(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut out = head(5, entries.len() as u64);
    for (k, v) in entries {
        out.extend(k);
        out.extend(v);
    }
    out
}

// ---------- keys ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alg {
    Es256,
    EdDsa,
    Rs256,
    MlDsa44,
    MlDsa65,
    MlDsa87,
}

pub const ALL: [Alg; 6] = [Alg::Es256, Alg::EdDsa, Alg::Rs256, Alg::MlDsa44, Alg::MlDsa65, Alg::MlDsa87];

impl Alg {
    pub fn cose(self) -> i64 {
        match self {
            Alg::Es256 => -7,
            Alg::EdDsa => -8,
            Alg::Rs256 => -257,
            Alg::MlDsa44 => -48,
            Alg::MlDsa65 => -49,
            Alg::MlDsa87 => -50,
        }
    }
    fn level(self) -> Option<shadow_crypto::mldsa::Level> {
        use shadow_crypto::mldsa::Level;
        match self {
            Alg::MlDsa44 => Some(Level::L44),
            Alg::MlDsa65 => Some(Level::L65),
            Alg::MlDsa87 => Some(Level::L87),
            _ => None,
        }
    }
}

fn rsa_key() -> &'static rsa::RsaPrivateKey {
    static K: OnceLock<rsa::RsaPrivateKey> = OnceLock::new();
    K.get_or_init(|| {
        use rand_chacha::rand_core::SeedableRng;
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(7);
        rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap()
    })
}

pub struct Fake {
    pub alg: Alg,
    pub seed: [u8; 32],
    pub id: Vec<u8>,
    pub counter: u32,
    pub origin: String,
    pub rp: String,
}

impl Fake {
    pub fn new(alg: Alg) -> Fake {
        Fake { alg, seed: [7u8; 32], id: vec![1, 2, 3, 4, 5, 6, 7, 8], counter: 0, origin: ORIGIN.into(), rp: RP.into() }
    }

    /// The COSE_Key the authenticator sends.
    pub fn cose_key(&self) -> Vec<u8> {
        match self.alg {
            Alg::Es256 => {
                let k = p256::ecdsa::SigningKey::from_bytes(&self.seed.into()).unwrap();
                let p = k.verifying_key().to_encoded_point(false);
                map(&[(int(1), int(2)), (int(3), int(-7)), (int(-1), int(1)), (int(-2), bytes(p.x().unwrap())), (int(-3), bytes(p.y().unwrap()))])
            }
            Alg::EdDsa => {
                let k = ed25519_dalek::SigningKey::from_bytes(&self.seed);
                map(&[(int(1), int(1)), (int(3), int(-8)), (int(-1), int(6)), (int(-2), bytes(&k.verifying_key().to_bytes()))])
            }
            Alg::Rs256 => {
                use rsa::traits::PublicKeyParts;
                let k = rsa_key().to_public_key();
                map(&[(int(1), int(3)), (int(3), int(-257)), (int(-1), bytes(&k.n().to_bytes_be())), (int(-2), bytes(&k.e().to_bytes_be()))])
            }
            a => {
                let pk = shadow_crypto::mldsa::public_key(a.level().unwrap(), &self.seed);
                map(&[(int(1), int(7)), (int(3), int(a.cose())), (int(-1), bytes(&pk))])
            }
        }
    }

    pub fn sign(&self, m: &[u8]) -> Vec<u8> {
        match self.alg {
            Alg::Es256 => {
                use p256::ecdsa::signature::Signer;
                let k = p256::ecdsa::SigningKey::from_bytes(&self.seed.into()).unwrap();
                let s: p256::ecdsa::Signature = k.sign(m);
                s.to_der().as_bytes().to_vec()
            }
            Alg::EdDsa => {
                use ed25519_dalek::Signer;
                ed25519_dalek::SigningKey::from_bytes(&self.seed).sign(m).to_bytes().to_vec()
            }
            Alg::Rs256 => {
                use rsa::signature::{SignatureEncoding, Signer};
                let k = rsa::pkcs1v15::SigningKey::<Sha256>::new(rsa_key().clone());
                k.sign(m).to_vec()
            }
            a => shadow_crypto::mldsa::sign(a.level().unwrap(), &self.seed, m, b"").unwrap(),
        }
    }

    pub fn client_data(&self, ty: &str, challenge: &str) -> Vec<u8> {
        json!({ "type": ty, "challenge": challenge, "origin": self.origin, "crossOrigin": false }).to_string().into_bytes()
    }

    pub fn auth_data(&self, flags: u8, attested: bool) -> Vec<u8> {
        let mut a = sha(self.rp.as_bytes());
        a.push(flags);
        a.extend(self.counter.to_be_bytes());
        if attested {
            a.extend([0u8; 16]);
            a.extend((self.id.len() as u16).to_be_bytes());
            a.extend(&self.id);
            a.extend(self.cose_key());
        }
        a
    }

    pub fn attestation(auth: &[u8]) -> Vec<u8> {
        map(&[(text("fmt"), text("none")), (text("attStmt"), map(&[])), (text("authData"), bytes(auth))])
    }

    /// What navigator.credentials.create() answers, as live.js posts it.
    pub fn register(&self, challenge: &str) -> Value {
        self.register_with(challenge, UP | UV | AT)
    }

    pub fn register_with(&self, challenge: &str, flags: u8) -> Value {
        let auth = self.auth_data(flags, flags & AT != 0);
        self.registration(&Self::attestation(&auth), &self.client_data("webauthn.create", challenge))
    }

    pub fn registration(&self, attestation: &[u8], client_data: &[u8]) -> Value {
        json!({ "credentialId": b64(&self.id), "attestationObject": b64(attestation), "clientDataJSON": b64(client_data) })
    }

    /// What navigator.credentials.get() answers: the counter moves on by one each time.
    pub fn assert(&mut self, challenge: &str, flags: u8) -> Value {
        self.counter += 1;
        let auth = self.auth_data(flags, false);
        let cdj = self.client_data("webauthn.get", challenge);
        self.assertion(&auth, &cdj)
    }

    pub fn assertion(&self, auth: &[u8], client_data: &[u8]) -> Value {
        let signed = [auth.to_vec(), sha(client_data)].concat();
        json!({ "credentialId": b64(&self.id), "authenticatorData": b64(auth), "clientDataJSON": b64(client_data), "signature": b64(&self.sign(&signed)) })
    }
}
