//! Keys on this machine.
//!
//! Software keys (ed25519 files) sign environment records and patches. They
//! carry no authority by themselves: what a key may do comes from the trust
//! log. Anyone can mint one, which is why a software key never counts as a
//! human. Human approvals come from a security key through `ssh-keygen -Y sign`
//! (or a passkey on the approval page); only a key handle sits on disk.

use crate::sigs::{parse_public, part_namespace, pq_key_text, public_key_of};
use crate::sshsig::{SshPublicKey, ed25519_blob, parse_public_blob, parse_public_key, sign_software, verify_sshsig};
use crate::trust::{Signature, principal_name_ok, signed_bytes};
use crate::util::b64url;
use crate::{Result, err, store_err};
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::EncodePrivateKey;
use ed25519_dalek::pkcs8::spki::der::pem::LineEnding;
use ed25519_dalek::pkcs8::{DecodePrivateKey, KeypairBytes};
use rand_core::{OsRng, RngCore};
use serde_json::Value;
use shadow_store::ObjectStore;
use shadow_webauthn::algs::{ED25519_MLDSA65, by_ssh_type};
use shadow_webauthn::mldsa::{self, Level};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Where a software key's public half is published, so anyone can verify records it signed.
pub fn pub_key_path(key_id: &str) -> String {
    let id = key_id.strip_prefix("SHA256:").unwrap_or(key_id);
    format!("keys/{}.pub", id.replace('/', "_").replace('+', "-"))
}

/// Is this text the public key that its path in the store names?
pub fn check_pub_key(path: &str, text: &str) -> std::result::Result<(), String> {
    let key = parse_public(text).map_err(|e| format!("{path}: {e}"))?;
    if pub_key_path(&key.key_id) == path { Ok(()) } else { Err(format!("{path}: key fingerprint does not match its name")) }
}

/// Read an ed25519 private key in PKCS#8 PEM, the form Node writes.
pub fn read_pem_key(pem: &str) -> Result<SigningKey> {
    SigningKey::from_pkcs8_pem(pem).map_err(|e| err("auth", format!("not an ed25519 private key: {e}")))
}

/// PKCS#8 v1 PEM (no public key inside), byte for byte what Node's `export({type: "pkcs8", format: "pem"})` writes.
pub fn write_pem_key(key: &SigningKey) -> Result<String> {
    let kp = KeypairBytes { secret_key: key.to_bytes(), public_key: None };
    kp.to_pkcs8_pem(LineEnding::LF).map(|z| z.to_string()).map_err(|e| err("auth", format!("could not encode a key: {e}")))
}

pub fn generate_key() -> SigningKey {
    SigningKey::generate(&mut OsRng)
}

/// Write a file only the owner can read. It is replaced in one step: who reads it meanwhile gets
/// the old text or the new one, never a part, and so does who finds it after a crash.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    let put = |path: &Path| {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        o.open(path)?.write_all(text.as_bytes())
    };
    let replace = |file: &Path| {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let mut part = file.as_os_str().to_owned();
        part.push(format!(".{}-{}.part", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
        let part = PathBuf::from(part);
        let done = put(&part).and_then(|()| belongs_like(&part, file)).and_then(|()| std::fs::rename(&part, file));
        done.inspect_err(|_| drop(std::fs::remove_file(&part)))
    };
    let written = match std::fs::symlink_metadata(path) {
        Err(_) => replace(path),
        // A link stays one, to the file that is replaced. A pipe or a terminal is written to.
        Ok(_) => match std::fs::canonicalize(path).ok().filter(|file| file.is_file()) {
            Some(file) => replace(&file),
            None => put(path),
        },
    };
    // The file may be this user's to write and its folder not, or the file another user's.
    let written = written.or_else(|e| if e.kind() == ErrorKind::PermissionDenied { put(path) } else { Err(e) });
    written.map_err(|e| err("io", format!("could not write {}: {e}", path.display())))
}

/// Gives `part` the owner and the rights of the file it is to replace, if there is one.
#[cfg(unix)]
fn belongs_like(part: &Path, file: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, chown};
    let Ok(old) = std::fs::metadata(file) else { return Ok(()) };
    let new = std::fs::metadata(part)?;
    if (new.uid(), new.gid()) != (old.uid(), old.gid()) {
        chown(part, Some(old.uid()), Some(old.gid()))?;
    }
    std::fs::set_permissions(part, old.permissions())
}

#[cfg(not(unix))]
fn belongs_like(_: &Path, _: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Something that signs payloads: a software key, a security key through ssh-keygen, a test stand-in.
pub trait Sign: Send + Sync {
    fn principal(&self) -> &str;
    fn key_id(&self) -> &str;
    /// OpenSSH public key line.
    fn public_key(&self) -> &str;
    fn sign(&self, message: &[u8], namespace: &str) -> Result<Signature>;
}

/// Sign a JSON payload.
pub fn sign_payload(s: &dyn Sign, payload: &Value, namespace: &str) -> Result<Signature> {
    s.sign(&signed_bytes(payload), namespace)
}

/// A software key: Ed25519, and for keys made now also ML-DSA-65, signing as the
/// hybrid ed25519+mldsa65 (both parts must verify).
#[derive(Clone)]
pub struct SoftwareSigner {
    pub principal: String,
    pub key_id: String,
    /// The SSH line, then the ML-DSA line for a hybrid (crate::sigs text form).
    pub public_key: String,
    key: SigningKey,
    pq: Option<[u8; 32]>,
}

impl SoftwareSigner {
    /// An Ed25519-only key (one made before hybrid keys, or a test's).
    pub fn new(principal: &str, key: SigningKey) -> SoftwareSigner {
        let pk = parse_public_blob(&ed25519_blob(&key.verifying_key(), None)).expect("an ed25519 blob parses");
        SoftwareSigner { principal: principal.into(), key_id: pk.key_id, public_key: pk.text, key, pq: None }
    }
    /// A hybrid key: Ed25519 plus the ML-DSA-65 key made from `seed`.
    pub fn hybrid(principal: &str, key: SigningKey, seed: [u8; 32]) -> SoftwareSigner {
        let ssh = parse_public_blob(&ed25519_blob(&key.verifying_key(), None)).expect("an ed25519 blob parses");
        let pq = pq_key_text(Level::L65, &mldsa::public_key(Level::L65, &seed));
        let pk = public_key_of(Some(&ssh.text), Some(&pq)).expect("an ed25519 + mldsa65 key is a hybrid");
        SoftwareSigner { principal: principal.into(), key_id: pk.key_id, public_key: pk.text, key, pq: Some(seed) }
    }
    pub fn signing_key(&self) -> &SigningKey {
        &self.key
    }
    pub fn is_hybrid(&self) -> bool {
        self.pq.is_some()
    }
}

impl Sign for SoftwareSigner {
    fn principal(&self) -> &str {
        &self.principal
    }
    fn key_id(&self) -> &str {
        &self.key_id
    }
    fn public_key(&self) -> &str {
        &self.public_key
    }
    fn sign(&self, message: &[u8], namespace: &str) -> Result<Signature> {
        let Some(seed) = &self.pq else {
            return Ok(Signature::Sshsig { key_id: self.key_id.clone(), sig: sign_software(&self.key, message, namespace), alg: Some("ed25519".into()) });
        };
        let ns = part_namespace(namespace, ED25519_MLDSA65);
        let pq = mldsa::sign(Level::L65, seed, message, ns.as_bytes()).map_err(|e| err("auth", e))?;
        let parts = vec![
            Signature::Sshsig { key_id: self.key_id.clone(), sig: sign_software(&self.key, message, &ns), alg: Some("ed25519".into()) },
            Signature::Mldsa { key_id: self.key_id.clone(), alg: Level::L65.name().into(), sig: b64url(&pq) },
        ];
        Ok(Signature::All { key_id: self.key_id.clone(), alg: ED25519_MLDSA65.into(), sigs: parts })
    }
}

/// The algorithm new software keys use: SHADOW_KEY_ALG, or the hybrid ed25519+mldsa65.
/// ("ed25519" makes the keys made before hybrids, for tests that replay their output.)
pub fn new_key_alg() -> Result<&'static str> {
    match std::env::var("SHADOW_KEY_ALG").ok().as_deref() {
        None | Some("") | Some(ED25519_MLDSA65) => Ok(ED25519_MLDSA65),
        Some("ed25519") => Ok("ed25519"),
        Some(o) => Err(err("usage", format!("SHADOW_KEY_ALG={o}: new software keys can be ed25519+mldsa65 (the default) or ed25519"))),
    }
}

/// Software ed25519 keys in a directory, one file per principal name.
pub struct Keyring {
    pub dir: PathBuf,
    pub store: Arc<dyn ObjectStore>,
}

impl Keyring {
    pub fn new(dir: impl Into<PathBuf>, store: Arc<dyn ObjectStore>) -> Result<Keyring> {
        let dir = dir.into();
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&dir).map_err(|e| err("auth", format!("could not make {}: {e}", dir.display())))?;
        Ok(Keyring { dir, store })
    }

    fn file(&self, principal: &str) -> Result<PathBuf> {
        if !principal_name_ok(principal) {
            return Err(err("auth", format!("principal must look like human:name or agent:name, got '{principal}'")));
        }
        Ok(self.dir.join(format!("{}.pem", principal.replacen(':', "_", 1))))
    }

    pub fn has(&self, principal: &str) -> bool {
        self.file(principal).is_ok_and(|f| f.exists())
    }

    /// The ML-DSA half of a principal's key, next to its .pem file.
    fn pq_file(&self, principal: &str) -> Result<PathBuf> {
        Ok(self.file(principal)?.with_extension("mldsa65"))
    }

    /// Make the key if needed (a hybrid, for a new one) and publish its public half. Returns the signer.
    pub async fn ensure(&self, principal: &str) -> Result<SoftwareSigner> {
        let f = self.file(principal)?;
        if !f.exists() {
            if new_key_alg()? == ED25519_MLDSA65 {
                write_private(&self.pq_file(principal)?, &crate::hub::new_pq_seed_text())?;
            }
            write_private(&f, &write_pem_key(&generate_key())?)?;
        }
        let s = self.load(principal)?;
        self.store.put_if_absent(&pub_key_path(&s.key_id), &format!("{}\n", s.public_key)).await.map_err(store_err)?;
        Ok(s)
    }

    /// A new key for a principal whose own can't sign any more. The old one stays beside it, as `.old`.
    pub async fn renew(&self, principal: &str) -> Result<SoftwareSigner> {
        for f in [self.pq_file(principal)?, self.file(principal)?] {
            if f.exists() {
                let mut old = f.clone().into_os_string();
                old.push(".old");
                std::fs::rename(&f, old).map_err(|e| err("auth", format!("could not put {} aside: {e}", f.display())))?;
            }
        }
        self.ensure(principal).await
    }

    pub fn load(&self, principal: &str) -> Result<SoftwareSigner> {
        let f = self.file(principal)?;
        if !f.exists() {
            return Err(err("auth", format!("no key for {principal} on this machine")));
        }
        let pem = std::fs::read_to_string(&f).map_err(|e| err("auth", format!("could not read {}: {e}", f.display())))?;
        let pq = self.pq_file(principal)?;
        if pq.exists() {
            let seed = std::fs::read_to_string(&pq).map_err(|e| err("auth", format!("could not read {}: {e}", pq.display())))?;
            return Ok(SoftwareSigner::hybrid(principal, read_pem_key(&pem)?, crate::hub::read_pq_seed(&seed)?));
        }
        Ok(SoftwareSigner::new(principal, read_pem_key(&pem)?))
    }
}

pub fn expand_home(p: &str) -> PathBuf {
    match p.strip_prefix('~') {
        Some(rest) => {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
            PathBuf::from(home).join(rest.trim_start_matches(['/', '\\']))
        }
        None => PathBuf::from(p),
    }
}

/// A human's security key, used through OpenSSH. `key_file` is the key handle
/// `ssh-keygen -t ed25519-sk` wrote; the public key sits next to it with ".pub".
/// Each signature asks for a touch, and for a PIN or fingerprint when the key
/// was made with -O verify-required.
pub struct SshKeygenSigner {
    pub principal: String,
    pub key_file: PathBuf,
    pub pub_key: SshPublicKey,
}

impl SshKeygenSigner {
    pub fn new(principal: &str, key_file: &str) -> Result<SshKeygenSigner> {
        let mut kf = expand_home(key_file);
        let pub_file = if kf.extension().is_some_and(|e| e == "pub") { kf.clone() } else { PathBuf::from(format!("{}.pub", kf.display())) };
        if !pub_file.exists() {
            return Err(err("auth", format!("no public key at {}", pub_file.display())));
        }
        let text = std::fs::read_to_string(&pub_file).map_err(|e| err("auth", format!("could not read {}: {e}", pub_file.display())))?;
        let pub_key = parse_public_key(&text).map_err(|e| err("auth", e))?;
        if kf.extension().is_some_and(|e| e == "pub") {
            kf.set_extension("");
        }
        Ok(SshKeygenSigner { principal: principal.into(), key_file: kf, pub_key })
    }
}

/// A new folder for temporary files that nobody else on this computer can look into, or could have
/// put there before.
fn private_folder(name: &str) -> std::io::Result<PathBuf> {
    let mut nonce = [0u8; 16];
    OsRng.fill_bytes(&mut nonce);
    let dir = std::env::temp_dir().join(format!("{name}-{}", hex::encode(nonce)));
    let folder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let folder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut folder = folder;
        folder.mode(0o700);
        folder
    };
    folder.create(&dir)?;
    Ok(dir)
}

impl Sign for SshKeygenSigner {
    fn principal(&self) -> &str {
        &self.principal
    }
    fn key_id(&self) -> &str {
        &self.pub_key.key_id
    }
    fn public_key(&self) -> &str {
        &self.pub_key.text
    }
    fn sign(&self, message: &[u8], namespace: &str) -> Result<Signature> {
        let dir = private_folder("shadow-sign").map_err(|e| err("auth", format!("could not make a folder to sign in: {e}")))?;
        let msg = dir.join("payload");
        let run = || -> Result<Signature> {
            std::fs::write(&msg, message).map_err(|e| err("auth", e.to_string()))?;
            if self.pub_key.hardware {
                eprintln!("Touch your security key to sign as {} ({})...", self.principal, self.pub_key.key_id);
            }
            // stdin and stderr stay attached to the terminal so ssh-keygen can ask for a PIN.
            let st = std::process::Command::new("ssh-keygen")
                .args(["-Y", "sign", "-f"])
                .arg(&self.key_file)
                .args(["-n", namespace])
                .arg(&msg)
                .stdout(std::process::Stdio::piped())
                .status()
                .map_err(|e| err("auth", format!("could not run ssh-keygen (OpenSSH 8.9 or later is needed): {e}")))?;
            if !st.success() {
                let code = st.code().map(|c| c.to_string()).unwrap_or_else(|| "null".into());
                return Err(err("auth", format!("ssh-keygen did not sign (exit {code}). Was the key touched?")));
            }
            let sig = std::fs::read_to_string(format!("{}.sig", msg.display())).map_err(|e| err("auth", e.to_string()))?;
            let check = verify_sshsig(&sig, message, namespace, Some(&self.pub_key));
            if !check.ok {
                return Err(err("auth", format!("ssh-keygen produced a signature this machine cannot verify: {}", check.error.unwrap_or_default())));
            }
            if self.pub_key.hardware && !check.present {
                return Err(err("auth", "the security key signed without a touch (no presence flag); refusing"));
            }
            Ok(Signature::Sshsig { key_id: self.pub_key.key_id.clone(), sig, alg: by_ssh_type(&self.pub_key.key_type).map(|a| a.name.to_string()) })
        };
        let r = run();
        let _ = std::fs::remove_dir_all(&dir);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_folder_for_temporary_files_is_new_and_only_its_owners() {
        use std::os::unix::fs::PermissionsExt;
        let dirs = [private_folder("shadow-test").unwrap(), private_folder("shadow-test").unwrap()];
        assert_ne!(dirs[0], dirs[1]);
        for dir in dirs {
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            std::fs::remove_dir(dir).unwrap();
        }
    }
}
