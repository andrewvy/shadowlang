//! OpenSSH keys and signatures (SSHSIG), including FIDO security keys.
//!
//! Human approvals are signed by `ssh-keygen -Y sign` with an `-sk` key. This
//! module parses public keys and verifies SSHSIG blobs itself, so any machine
//! can check an approval without ssh-keygen installed, and it reads the
//! authenticator's flags: UP (someone touched the key) and UV (the right person).
//!
//! Formats: PROTOCOL.sshsig and PROTOCOL.u2f in the OpenSSH source tree.

use crate::util::{b64, b64_decode_lenient, sha256};
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use sha2::{Digest, Sha512};

pub const SK_FLAG_UP: u8 = 0x01;
pub const SK_FLAG_UV: u8 = 0x04;

pub const ED25519: &str = "ssh-ed25519";
pub const SK_ED25519: &str = "sk-ssh-ed25519@openssh.com";
pub const SK_ECDSA: &str = "sk-ecdsa-sha2-nistp256@openssh.com";
pub const ECDSA: &str = "ecdsa-sha2-nistp256";
pub const SUPPORTED_KEY_TYPES: [&str; 4] = [ED25519, SK_ED25519, SK_ECDSA, ECDSA];

// ---------- SSH wire encoding ----------

pub(crate) struct Reader<'a> {
    off: usize,
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { off: 0, buf }
    }
    pub fn u8(&mut self) -> Result<u8, String> {
        Ok(self.raw(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        let b = self.raw(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.raw(n)
    }
    pub fn str(&mut self) -> Result<String, String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    pub fn raw(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.off + n > self.buf.len() {
            return Err("truncated".into());
        }
        let b = &self.buf[self.off..self.off + n];
        self.off += n;
        Ok(b)
    }
    pub fn done(&self) -> bool {
        self.off == self.buf.len()
    }
}

pub fn ssh_string(b: &[u8]) -> Vec<u8> {
    let mut out = (b.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(b);
    out
}

// ---------- public keys ----------

#[derive(Clone, Debug)]
pub enum PubKey {
    Ed25519(VerifyingKey),
    P256(p256::ecdsa::VerifyingKey),
}

#[derive(Clone, Debug)]
pub struct SshPublicKey {
    pub key_type: String,
    /// The wire blob, as in authorized_keys after base64 decoding.
    pub blob: Vec<u8>,
    /// "SHA256:<base64>", the same fingerprint `ssh-keygen -l` prints.
    pub key_id: String,
    /// FIDO application string ("ssh:" by default) for -sk keys.
    pub application: Option<String>,
    pub key: PubKey,
    /// True for keys whose private half lives in an authenticator.
    pub hardware: bool,
    /// authorized_keys form: "<type> <base64>".
    pub text: String,
}

pub fn key_id_of(blob: &[u8]) -> String {
    format!("SHA256:{}", b64(&sha256(blob)).trim_end_matches('='))
}

/// Parse an OpenSSH public key line ("sk-ssh-ed25519@openssh.com AAAA... comment").
pub fn parse_public_key(line: &str) -> Result<SshPublicKey, String> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err("not an OpenSSH public key line".into());
    }
    parse_public_blob(&b64_decode_lenient(parts[1]))
}

pub fn parse_public_blob(blob: &[u8]) -> Result<SshPublicKey, String> {
    let mut r = Reader::new(blob);
    let key_type = r.str()?;
    let key = if key_type == ED25519 || key_type == SK_ED25519 {
        let pk = r.bytes()?;
        let arr: [u8; 32] = pk.try_into().map_err(|_| "bad ed25519 key".to_string())?;
        PubKey::Ed25519(VerifyingKey::from_bytes(&arr).map_err(|_| "bad ed25519 key".to_string())?)
    } else if key_type == SK_ECDSA || key_type == ECDSA {
        let curve = r.str()?;
        if curve != "nistp256" {
            return Err(format!("unsupported curve {curve}"));
        }
        let q = r.bytes()?;
        if q.len() != 65 || q[0] != 4 {
            return Err("bad P-256 point".into());
        }
        PubKey::P256(p256::ecdsa::VerifyingKey::from_sec1_bytes(q).map_err(|_| "bad P-256 point".to_string())?)
    } else {
        return Err(format!("unsupported key type {key_type} (supported: {})", SUPPORTED_KEY_TYPES.join(", ")));
    };
    let application = if key_type.starts_with("sk-") { Some(r.str()?) } else { None };
    if !r.done() {
        return Err("trailing bytes in public key".into());
    }
    Ok(SshPublicKey {
        hardware: key_type.starts_with("sk-"),
        text: format!("{key_type} {}", b64(blob)),
        key_id: key_id_of(blob),
        blob: blob.to_vec(),
        key_type,
        application,
        key,
    })
}

/// The SSH public key blob for an ed25519 key (an `-sk` key when `sk_application` is set).
pub fn ed25519_blob(pub_key: &VerifyingKey, sk_application: Option<&str>) -> Vec<u8> {
    let mut out = ssh_string(if sk_application.is_some() { SK_ED25519 } else { ED25519 }.as_bytes());
    out.extend(ssh_string(pub_key.as_bytes()));
    if let Some(a) = sk_application {
        out.extend(ssh_string(a.as_bytes()));
    }
    out
}

// ---------- SSHSIG ----------

const MAGIC: &[u8] = b"SSHSIG";

/// The bytes an SSHSIG signature covers.
pub fn sshsig_signed_data(message: &[u8], namespace: &str, hash_alg: &str) -> Vec<u8> {
    let h: Vec<u8> = if hash_alg == "sha256" { sha256(message).to_vec() } else { Sha512::digest(message).to_vec() };
    let mut out = MAGIC.to_vec();
    out.extend(ssh_string(namespace.as_bytes()));
    out.extend(ssh_string(b""));
    out.extend(ssh_string(hash_alg.as_bytes()));
    out.extend(ssh_string(&h));
    out
}

/// Wrap a raw SSH signature (type + body) into an SSHSIG blob.
pub fn sshsig_blob(pub_blob: &[u8], namespace: &str, signature: &[u8], hash_alg: &str) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend(1u32.to_be_bytes());
    out.extend(ssh_string(pub_blob));
    out.extend(ssh_string(namespace.as_bytes()));
    out.extend(ssh_string(b""));
    out.extend(ssh_string(hash_alg.as_bytes()));
    out.extend(ssh_string(signature));
    out
}

/// Accepts the armored form ssh-keygen writes or plain base64.
pub fn decode_sshsig(text: &str) -> Vec<u8> {
    let t = text.trim().replace("-----BEGIN SSH SIGNATURE-----", "").replace("-----END SSH SIGNATURE-----", "");
    b64_decode_lenient(&t)
}

pub fn armor_sshsig(blob: &[u8]) -> String {
    let b = b64(blob);
    let lines: Vec<&str> = b.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", lines.join("\n"))
}

/// Sign with a software ed25519 key (agents, and development-only human keys). Plain base64.
pub fn sign_software(key: &SigningKey, message: &[u8], namespace: &str) -> String {
    let data = sshsig_signed_data(message, namespace, "sha512");
    let sig = key.sign(&data);
    let mut body = ssh_string(ED25519.as_bytes());
    body.extend(ssh_string(&sig.to_bytes()));
    b64(&sshsig_blob(&ed25519_blob(&key.verifying_key(), None), namespace, &body, "sha512"))
}

#[derive(Clone, Debug, Default)]
pub struct SshsigCheck {
    pub ok: bool,
    pub error: Option<String>,
    pub key: Option<SshPublicKey>,
    /// Authenticator flags; None for software keys.
    pub flags: Option<u8>,
    pub counter: Option<u32>,
    /// Someone physically touched the authenticator (UP).
    pub present: bool,
    /// The authenticator checked a PIN or biometric (UV).
    pub verified: bool,
}

fn fail(e: impl Into<String>) -> SshsigCheck {
    SshsigCheck { error: Some(e.into()), ..Default::default() }
}

/// Verify an SSHSIG over `message` in `namespace`. `expected` pins the key; the blob's embedded key must match it.
pub fn verify_sshsig(sig_text: &str, message: &[u8], namespace: &str, expected: Option<&SshPublicKey>) -> SshsigCheck {
    match verify_inner(sig_text, message, namespace, expected) {
        Ok(c) => c,
        Err(e) => fail(e),
    }
}

fn verify_inner(sig_text: &str, message: &[u8], namespace: &str, expected: Option<&SshPublicKey>) -> Result<SshsigCheck, String> {
    let blob = decode_sshsig(sig_text);
    let mut r = Reader::new(&blob);
    if r.raw(6)? != MAGIC {
        return Ok(fail("not an SSHSIG blob"));
    }
    if r.u32()? != 1 {
        return Ok(fail("unsupported SSHSIG version"));
    }
    let pub_blob = r.bytes()?;
    let ns = r.str()?;
    r.bytes()?; // reserved
    let hash_alg = r.str()?;
    let sig_blob = r.bytes()?;
    if ns != namespace {
        return Ok(fail(format!("signature is for namespace '{ns}', not '{namespace}'")));
    }
    if hash_alg != "sha256" && hash_alg != "sha512" {
        return Ok(fail(format!("unsupported hash {hash_alg}")));
    }
    let pub_key = parse_public_blob(pub_blob)?;
    if let Some(e) = expected
        && e.blob != pub_key.blob
    {
        return Ok(fail("signed by a different key"));
    }
    let data = sshsig_signed_data(message, namespace, &hash_alg);
    let mut s = Reader::new(sig_blob);
    let sig_type = s.str()?;
    if sig_type != pub_key.key_type {
        return Ok(fail(format!("signature type {sig_type} does not match key type {}", pub_key.key_type)));
    }
    let raw = s.bytes()?;
    let ok_plain = |ok: bool, k: SshPublicKey| if ok { SshsigCheck { ok, key: Some(k), ..Default::default() } } else { fail("bad signature") };
    if pub_key.key_type == ED25519 {
        let ok = verify_ed25519(&pub_key.key, &data, raw);
        return Ok(ok_plain(ok, pub_key));
    }
    if pub_key.key_type == ECDSA {
        let ok = verify_p256_p1363(&pub_key.key, &data, &ecdsa_p1363(raw)?);
        return Ok(ok_plain(ok, pub_key));
    }
    // Security keys sign sha256(application) || flags || counter || sha256(data).
    let flags = s.u8()?;
    let counter = s.u32()?;
    let mut signed = sha256(pub_key.application.as_deref().unwrap_or("ssh:").as_bytes()).to_vec();
    signed.push(flags);
    signed.extend(counter.to_be_bytes());
    signed.extend(sha256(&data));
    let ok =
        if pub_key.key_type == SK_ED25519 { verify_ed25519(&pub_key.key, &signed, raw) } else { verify_p256_p1363(&pub_key.key, &signed, &ecdsa_p1363(raw)?) };
    if !ok {
        return Ok(fail("bad signature"));
    }
    Ok(SshsigCheck {
        ok,
        error: None,
        key: Some(pub_key),
        flags: Some(flags),
        counter: Some(counter),
        present: flags & SK_FLAG_UP != 0,
        verified: flags & SK_FLAG_UV != 0,
    })
}

pub(crate) fn verify_ed25519(key: &PubKey, data: &[u8], sig: &[u8]) -> bool {
    let PubKey::Ed25519(k) = key else { return false };
    let Ok(arr) = <[u8; 64]>::try_from(sig) else { return false };
    k.verify_strict(data, &ed25519_dalek::Signature::from_bytes(&arr)).is_ok()
}

fn verify_p256_p1363(key: &PubKey, data: &[u8], sig: &[u8]) -> bool {
    use p256::ecdsa::signature::Verifier;
    let PubKey::P256(k) = key else { return false };
    let Ok(s) = p256::ecdsa::Signature::from_slice(sig) else { return false };
    k.verify(data, &s).is_ok()
}

/// SSH encodes ECDSA signatures as mpint r, mpint s; the verifier wants r||s, 32 bytes each.
fn ecdsa_p1363(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut r = Reader::new(raw);
    let mut out = Vec::with_capacity(64);
    for _ in 0..2 {
        let mut x = r.bytes()?;
        while x.len() > 32 && x[0] == 0 {
            x = &x[1..];
        }
        if x.len() > 32 {
            return Err("bad ECDSA integer".into());
        }
        out.extend(std::iter::repeat_n(0u8, 32 - x.len()));
        out.extend_from_slice(x);
    }
    Ok(out)
}
