//! Public keys in any algorithm Shadowlang knows, and checking a signature by one.
//!
//! A key is an OpenSSH key, an ML-DSA key, or both together: the hybrid
//! `ed25519+mldsa65`, whose signatures count only when both parts verify, so it
//! stays safe if either algorithm falls. Its text form is the SSH line and the
//! ML-DSA line on two lines; that is what a software key publishes and what a
//! library release names as its publisher.
//!
//! The parts of a hybrid sign under their own namespace (`<namespace>/<alg>`),
//! so a part lifted out of a hybrid signature never passes as a whole signature
//! by a key that has only that part.
//!
//! Passkeys (WebAuthn) are checked in shadow-webauthn; this module covers the
//! other formats: `sshsig`, `mldsa`, and `all` (a hybrid's parts).

use crate::sshsig::{SshPublicKey, parse_public_key, ssh_string, verify_sshsig};
use crate::trust::Signature;
use crate::util::{b64, b64_decode_lenient, b64url, sha256};
use shadow_webauthn::algs::{self, ED25519, ED25519_MLDSA65, MLDSA65, by_ssh_type};
use shadow_webauthn::mldsa::{self, Level};

/// An ML-DSA public key: "mldsa65:<base64url>".
#[derive(Clone, Debug, PartialEq)]
pub struct PqKey {
    pub level: Level,
    pub raw: Vec<u8>,
    pub text: String,
}

pub fn pq_key_text(level: Level, raw: &[u8]) -> String {
    format!("{}:{}", level.name(), b64url(raw))
}

pub fn parse_pq_key(text: &str) -> Result<PqKey, String> {
    let t = text.trim();
    let (name, body) = t.split_once(':').ok_or_else(|| format!("not an ML-DSA key: {}", short(t)))?;
    // Only levels the trust log's algorithm table names (ML-DSA-87 is for programs' Crypto.verify).
    let level = Level::by_name(name)
        .filter(|l| algs::known(l.name()))
        .ok_or_else(|| format!("unsupported post-quantum key type {name} (supported: mldsa44, mldsa65)"))?;
    let raw = b64_decode_lenient(body);
    if raw.len() != mldsa::public_key_len(level) || b64url(&raw) != body {
        return Err(format!("bad {name} key"));
    }
    Ok(PqKey { level, text: pq_key_text(level, &raw), raw })
}

fn short(t: &str) -> String {
    if t.len() > 24 { format!("{}…", &t[..24]) } else { t.to_string() }
}

/// A signer's public key, in every algorithm it signs with.
#[derive(Clone, Debug)]
pub struct PublicKey {
    pub ssh: Option<SshPublicKey>,
    pub pq: Option<PqKey>,
    /// "SHA256:<base64>": the SSH fingerprint for an SSH key alone (as `ssh-keygen -l` prints),
    /// otherwise a hash over the algorithm and every part.
    pub key_id: String,
    /// The algorithm's name in the registry (shadow_webauthn::algs).
    pub alg: &'static str,
    /// The private half lives in an authenticator.
    pub hardware: bool,
    /// One line per part: the SSH line, then the ML-DSA line.
    pub text: String,
}

/// The key made of these parts. At least one.
pub fn public_key_of(ssh: Option<&str>, pq: Option<&str>) -> Result<PublicKey, String> {
    let ssh = ssh.map(parse_public_key).transpose()?;
    let pq = pq.map(parse_pq_key).transpose()?;
    let alg: &'static str = match (&ssh, &pq) {
        (Some(s), None) => by_ssh_type(&s.key_type).map(|a| a.name).ok_or_else(|| format!("unsupported key type {}", s.key_type))?,
        (None, Some(p)) => p.level.name(),
        (Some(s), Some(p)) => {
            if by_ssh_type(&s.key_type).map(|a| a.name) != Some(ED25519) || p.level.name() != MLDSA65 || s.hardware {
                return Err(format!("unsupported hybrid {} + {} (supported: {ED25519_MLDSA65})", s.key_type, p.level.name()));
            }
            ED25519_MLDSA65
        }
        (None, None) => return Err("a key needs an SSH key or an ML-DSA key".into()),
    };
    let key_id = match (&ssh, &pq) {
        (Some(s), None) => s.key_id.clone(),
        _ => {
            let mut b = ssh_string(alg.as_bytes());
            b.extend(ssh_string(ssh.as_ref().map(|s| s.blob.as_slice()).unwrap_or_default()));
            b.extend(ssh_string(pq.as_ref().map(|p| p.raw.as_slice()).unwrap_or_default()));
            format!("SHA256:{}", b64(&sha256(&b)).trim_end_matches('='))
        }
    };
    let text = [ssh.as_ref().map(|s| s.text.clone()), pq.as_ref().map(|p| p.text.clone())].into_iter().flatten().collect::<Vec<_>>().join("\n");
    Ok(PublicKey { hardware: ssh.as_ref().is_some_and(|s| s.hardware), ssh, pq, key_id, alg, text })
}

/// Read a key's text form: an SSH line, an ML-DSA line, or both (in any order, one per line).
pub fn parse_public(text: &str) -> Result<PublicKey, String> {
    let (mut ssh, mut pq) = (None, None);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let is_pq = line.split_once(':').is_some_and(|(n, _)| Level::by_name(n).is_some());
        let slot = if is_pq { &mut pq } else { &mut ssh };
        if slot.replace(line).is_some() {
            return Err("a key has at most one SSH line and one ML-DSA line".into());
        }
    }
    public_key_of(ssh, pq)
}

/// The namespace (and ML-DSA context) a hybrid's part signs under.
pub fn part_namespace(namespace: &str, alg: &str) -> String {
    format!("{namespace}/{alg}")
}

#[derive(Clone, Debug, Default)]
pub struct Verified {
    /// An authenticator reported that someone touched it (UP).
    pub present: bool,
    /// An authenticator checked a PIN or biometric (UV).
    pub verified: bool,
    pub counter: Option<u32>,
}

/// Check a signature (any format but `webauthn`) by `pk` over `message` in `namespace`.
pub fn verify(pk: &PublicKey, sig: &Signature, message: &[u8], namespace: &str) -> Result<Verified, String> {
    if let Some(a) = sig.alg().filter(|a| *a != pk.alg) {
        return Err(format!("the signature says {a}, but key {} is {}", pk.key_id, pk.alg));
    }
    match (sig, &pk.ssh, &pk.pq) {
        (Signature::Sshsig { sig, .. }, Some(ssh), None) => check_ssh(ssh, sig, message, namespace),
        (Signature::Mldsa { sig, .. }, None, Some(pq)) => check_pq(pq, sig, message, namespace).map(|_| Verified::default()),
        (Signature::All { sigs, .. }, Some(ssh), Some(pq)) => {
            let ns = part_namespace(namespace, pk.alg);
            let ssh_part = sigs.iter().filter_map(|s| if let Signature::Sshsig { sig, .. } = s { Some(sig) } else { None }).collect::<Vec<_>>();
            let pq_part = sigs.iter().filter_map(|s| if let Signature::Mldsa { sig, .. } = s { Some(sig) } else { None }).collect::<Vec<_>>();
            let ([s], [p]) = (ssh_part.as_slice(), pq_part.as_slice()) else {
                return Err(format!("a {} signature has exactly one sshsig and one mldsa part", pk.alg));
            };
            if sigs.len() != 2 {
                return Err(format!("a {} signature has exactly one sshsig and one mldsa part", pk.alg));
            }
            check_pq(pq, p, message, &ns)?;
            check_ssh(ssh, s, message, &ns)
        }
        (s, _, _) => Err(format!("key {} signs as {}, not with a {} signature", pk.key_id, pk.alg, s.format())),
    }
}

fn check_ssh(ssh: &SshPublicKey, sig: &str, message: &[u8], namespace: &str) -> Result<Verified, String> {
    let r = verify_sshsig(sig, message, namespace, Some(ssh));
    if !r.ok {
        return Err(r.error.unwrap_or_else(|| "bad signature".into()));
    }
    Ok(Verified { present: r.present, verified: r.verified, counter: r.counter })
}

fn check_pq(pq: &PqKey, sig: &str, message: &[u8], namespace: &str) -> Result<(), String> {
    if mldsa::verify(pq.level, &pq.raw, message, namespace.as_bytes(), &b64_decode_lenient(sig)) {
        Ok(())
    } else {
        Err(format!("bad {} signature", pq.level.name()))
    }
}

/// Is this algorithm name one the registry knows? (For policies, which name algorithms.)
pub fn known_alg(name: &str) -> bool {
    algs::known(name)
}
