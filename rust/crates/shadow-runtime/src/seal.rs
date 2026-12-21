//! The `Seal` effect: secrets sealed under the server's master key.
//!
//! - `Seal.seal(context, plain: Secret<Text>): Text`
//! - `Seal.open(context, sealed): Result<Secret<Text>, Text>`
//!
//! AES-256-GCM with the context as additional data, written `base64(iv(12) | tag(16) |
//! ciphertext)`: the format Shadow Hub's control state and own-bucket keys use, so their sealed
//! values open here (contexts `shadowlang-control\n<key>` and
//! `shadowlang-own-bucket\n<project>\n<canonical address>`).
//!
//! The master key is 32 bytes: `SHADOW_MASTER_KEY` (base64), else `SHADOW_HUB_MASTER_KEY` (its
//! older name), else a file (`shadow serve --master-key-file`), made on first use.

use crate::eval::{Error, rt_error};
use crate::value::Value;
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The variables a master key is read from, in order.
pub const MASTER_KEY_VARS: [&str; 2] = ["SHADOW_MASTER_KEY", "SHADOW_HUB_MASTER_KEY"];

/// Longest context, and most bytes of plaintext one call seals.
pub const MAX_CONTEXT: usize = 4096;
pub const MAX_PLAIN: usize = 16 * 1024 * 1024;

/// `base64(iv | tag | ciphertext)` of `plain` under `key`, with `aad` as additional data.
pub fn seal_with(key: &[u8; 32], iv: [u8; 12], aad: &[u8], plain: &[u8]) -> String {
    let c = Aes256Gcm::new_from_slice(key).expect("a 32-byte key");
    let ct_tag = c.encrypt(Nonce::from_slice(&iv), Payload { msg: plain, aad }).expect("AES-GCM encryption");
    let (ct, tag) = ct_tag.split_at(ct_tag.len() - 16);
    let mut out = Vec::with_capacity(28 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(tag);
    out.extend_from_slice(ct);
    base64::engine::general_purpose::STANDARD.encode(&out)
}

/// The plaintext of a sealed value, or None if it doesn't open (damaged, wrong key, wrong context).
pub fn open_with(key: &[u8; 32], aad: &[u8], sealed: &str) -> Option<Vec<u8>> {
    let b = shadow_webauthn::b64_decode_lenient(sealed);
    if b.len() < 28 {
        return None;
    }
    let c = Aes256Gcm::new_from_slice(key).ok()?;
    let mut ct_tag = b[28..].to_vec();
    ct_tag.extend_from_slice(&b[12..28]);
    c.decrypt(Nonce::from_slice(&b[..12]), Payload { msg: &ct_tag, aad }).ok()
}

/// A master key from its base64 text.
pub fn parse_key(text: &str, from: &str) -> Result<[u8; 32], String> {
    let k = shadow_webauthn::b64_decode_lenient(text.trim());
    k.try_into().map_err(|_| format!("{from} must be 32 bytes, base64 (openssl rand -base64 32)"))
}

/// Where a server's master key comes from, read the first time something is sealed or opened.
#[derive(Clone, Default)]
pub struct MasterKey {
    file: Option<PathBuf>,
    vars: Vec<(String, String)>,
    cell: Arc<Mutex<Option<[u8; 32]>>>,
}

impl MasterKey {
    /// From the variables (`SHADOW_MASTER_KEY`, `SHADOW_HUB_MASTER_KEY`), else this file.
    pub fn new(vars: impl IntoIterator<Item = (String, String)>, file: Option<PathBuf>) -> MasterKey {
        let vars = vars.into_iter().filter(|(k, v)| MASTER_KEY_VARS.contains(&k.as_str()) && !v.is_empty()).collect();
        MasterKey { file, vars, cell: Default::default() }
    }

    /// A fixed key (tests).
    pub fn fixed(key: [u8; 32]) -> MasterKey {
        MasterKey { cell: Arc::new(Mutex::new(Some(key))), ..Default::default() }
    }

    pub fn get(&self) -> Result<[u8; 32], String> {
        let mut m = self.cell.lock().unwrap();
        if let Some(k) = *m {
            return Ok(k);
        }
        let k = self.load()?;
        *m = Some(k);
        Ok(k)
    }

    fn load(&self) -> Result<[u8; 32], String> {
        for name in MASTER_KEY_VARS {
            if let Some((_, v)) = self.vars.iter().find(|(k, _)| k == name) {
                return parse_key(v, name);
            }
        }
        let Some(f) = &self.file else {
            return Err("Seal needs a master key: set SHADOW_MASTER_KEY (32 bytes, base64), or start the server with --master-key-file <path>".into());
        };
        if !f.exists() {
            make_key_file(f)?;
        }
        let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
        parse_key(&text, &f.display().to_string())
    }
}

/// A new master key file (mode 0600 where there are modes), base64.
fn make_key_file(f: &Path) -> Result<(), String> {
    use std::io::Write;
    if let Some(dir) = f.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let key: [u8; 32] = {
        let mut k = [0u8; 32];
        getrandom(&mut k)?;
        k
    };
    let mut file = match o.open(f) {
        Ok(file) => file,
        // Made meanwhile by another process: read that one.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", f.display())),
    };
    file.write_all(format!("{}\n", base64::engine::general_purpose::STANDARD.encode(key)).as_bytes()).map_err(|e| format!("{}: {e}", f.display()))
}

fn getrandom(out: &mut [u8]) -> Result<(), String> {
    use aes_gcm::aead::rand_core::RngCore;
    aes_gcm::aead::OsRng.try_fill_bytes(out).map_err(|e| format!("the system's random generator failed: {e}"))
}

fn check_context(op: &str, context: &str) -> Result<(), Error> {
    if context.is_empty() || context.len() > MAX_CONTEXT {
        return Err(rt_error("runtime", format!("{op}: the context is 1 to {MAX_CONTEXT} bytes, saying what the secret is for (such as \"backups\\nkey\")")));
    }
    Ok(())
}

/// One `Seal.*` call. `iv` makes the nonce of a seal (random when served, seeded in tests).
pub fn perform(key: &MasterKey, op: &str, args: &[Value], iv: impl FnOnce() -> Result<[u8; 12], Error>) -> Result<Value, Error> {
    let context = args.first().and_then(|v| v.as_str()).unwrap_or_default();
    check_context(op, context)?;
    let master = || key.get().map_err(|e| rt_error("config", e));
    match op {
        "Seal.seal" => {
            // Sealing it again would make a copy that no longer says where it may go.
            if let Some(n) = args.get(1).and_then(Value::env_secret_name) {
                return Err(rt_error("runtime", format!("secret {n} is already sealed to the environment; Seal.seal is for secrets the program holds")));
            }
            let plain = match args.get(1) {
                Some(Value::Secret(v)) => v.as_str().unwrap_or_default().to_string(),
                _ => return Err(rt_error("runtime", "Seal.seal seals a Secret<Text>")),
            };
            if plain.len() > MAX_PLAIN {
                return Err(rt_error("runtime", format!("Seal.seal: the secret is {} bytes, more than {MAX_PLAIN}", plain.len())));
            }
            Ok(Value::text(seal_with(&master()?, iv()?, context.as_bytes(), plain.as_bytes())))
        }
        "Seal.open" => {
            let sealed = args.get(1).and_then(|v| v.as_str()).unwrap_or_default();
            let k = master()?;
            Ok(match open_with(&k, context.as_bytes(), sealed).map(String::from_utf8) {
                Some(Ok(p)) => Value::ctor("Ok", vec![Value::Secret(Arc::new(Value::text(p)))]),
                Some(Err(_)) => Value::ctor("Err", vec![Value::text("the sealed value is not text")]),
                None => {
                    Value::ctor("Err", vec![Value::text("it does not open with this server's master key and that context (a wrong key or context, or damage)")])
                }
            })
        }
        _ => Err(rt_error("runtime", format!("no Seal operation {op}"))),
    }
}

/// A fresh random nonce, from the system's secure generator.
pub fn random_iv() -> Result<[u8; 12], Error> {
    let mut iv = [0u8; 12];
    getrandom(&mut iv).map_err(|e| rt_error("runtime", e))?;
    Ok(iv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(s: &str) -> Value {
        Value::Secret(Arc::new(Value::text(s)))
    }

    #[test]
    fn seal_then_open_and_refuse_another_context() {
        let k = MasterKey::fixed([7; 32]);
        let sealed = perform(&k, "Seal.seal", &[Value::text("ctx\na"), secret("hello")], random_iv).unwrap();
        let s = sealed.as_str().unwrap().to_string();
        let opened = perform(&k, "Seal.open", &[Value::text("ctx\na"), Value::text(&s)], random_iv).unwrap();
        let Value::Ctor(c) = &opened else { panic!() };
        assert_eq!(&*c.c, "Ok");
        let Value::Secret(v) = &c.a[0] else { panic!() };
        assert_eq!(v.as_str(), Some("hello"));
        let other = perform(&k, "Seal.open", &[Value::text("ctx\nb"), Value::text(&s)], random_iv).unwrap();
        let Value::Ctor(c) = &other else { panic!() };
        assert_eq!(&*c.c, "Err");
        let wrong = MasterKey::fixed([8; 32]);
        let Value::Ctor(c) = perform(&wrong, "Seal.open", &[Value::text("ctx\na"), Value::text(&s)], random_iv).unwrap() else { panic!() };
        assert_eq!(&*c.c, "Err");
    }

    #[test]
    fn keys_from_variables_and_files() {
        let k = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        let m = MasterKey::new([("SHADOW_HUB_MASTER_KEY".to_string(), k.clone())], None);
        assert_eq!(m.get().unwrap(), [1; 32]);
        let m = MasterKey::new(
            [("SHADOW_MASTER_KEY".to_string(), base64::engine::general_purpose::STANDARD.encode([2u8; 32])), ("SHADOW_HUB_MASTER_KEY".to_string(), k)],
            None,
        );
        assert_eq!(m.get().unwrap(), [2; 32], "the neutral name wins");
        assert!(MasterKey::new([], None).get().is_err());
        let dir = std::env::temp_dir().join(format!("shadow-seal-{}", std::process::id()));
        let f = dir.join("master.key");
        let a = MasterKey::new([], Some(f.clone())).get().unwrap();
        let b = MasterKey::new([], Some(f.clone())).get().unwrap();
        assert_eq!(a, b, "made once, then read");
        let _ = std::fs::remove_dir_all(dir);
    }
}
