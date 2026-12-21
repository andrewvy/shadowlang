//! Where the CLI keeps a Shadow Hub session token: the
//! operating system's own secret store when there is one. (It was shadow-hub's; only the CLI uses it.)
//!
//!   macOS    the login Keychain (security), item "shadowlang-hub" per Hub address
//!   Linux    the Secret Service (secret-tool), when a desktop session runs one
//!   Windows  DPAPI through PowerShell: encrypted for your Windows account, kept in the session file
//!   else     the session file itself
//!
//! The token never appears on a command line: it is handed to the helper on stdin,
//! and read back from its stdout. SHADOW_HUB_VAULT=file forces the plain file.

use crate::workspace::{R, err};
use regex::Regex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

pub trait Vault: Send + Sync {
    /// "keychain", "secret-service", "dpapi" or "file".
    fn kind(&self) -> &str;
    /// Shown to the person: where their session is kept.
    fn label(&self) -> String;
    /// Keep a secret; returns what to remember in the session file to find it again.
    fn put(&self, account: &str, secret: &str) -> R<String>;
    fn get(&self, r: &str) -> Option<String>;
    fn remove(&self, r: &str);
}

const SERVICE: &str = "shadowlang-hub";
static SAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:/@-]{1,300}$").unwrap());
static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-fA-F]+$").unwrap());

fn command(cmd: &str, args: &[&str]) -> Command {
    let mut c = Command::new(cmd);
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, as windowsHide
    }
    c
}

/// Run a helper as execFileSync does: input on stdin, stdout back, stderr ignored; an error on a
/// failed start, a non-zero exit or the timeout.
fn exec(cmd: &str, args: &[&str], input: Option<&str>, stdout: bool, timeout: Duration) -> Result<String, String> {
    let mut child = command(cmd, args)
        .stdin(Stdio::piped())
        .stdout(if stdout { Stdio::piped() } else { Stdio::null() })
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take();
    let input = input.unwrap_or("").to_string();
    let writer = std::thread::spawn(move || {
        if let Some(s) = stdin.as_mut() {
            let _ = s.write_all(input.as_bytes());
        }
        drop(stdin);
    });
    let reader = child.stdout.take().map(|mut o| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = o.read_to_end(&mut b);
            b
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{cmd} timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let _ = writer.join();
    let out = reader.and_then(|r| r.join().ok()).unwrap_or_default();
    if !status.success() {
        return Err(format!("{cmd} failed: {status}"));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn run(cmd: &str, args: &[&str], input: Option<&str>) -> Result<String, String> {
    exec(cmd, args, input, true, Duration::from_secs(15))
}

fn works(cmd: &str, args: &[&str]) -> bool {
    exec(cmd, args, None, false, Duration::from_secs(5)).is_ok()
}

fn vault_err(e: String) -> Box<shadow_core::error::ShadowError> {
    err("internal", e)
}

pub struct FileVault;

impl Vault for FileVault {
    fn kind(&self) -> &str {
        "file"
    }
    fn label(&self) -> String {
        "a file only you can read".into()
    }
    fn put(&self, _account: &str, secret: &str) -> R<String> {
        Ok(secret.into())
    }
    fn get(&self, r: &str) -> Option<String> {
        (!r.is_empty()).then(|| r.to_string())
    }
    fn remove(&self, _r: &str) {}
}

pub struct Keychain;

impl Vault for Keychain {
    fn kind(&self) -> &str {
        "keychain"
    }
    fn label(&self) -> String {
        "your system keychain".into()
    }
    fn put(&self, account: &str, secret: &str) -> R<String> {
        if !SAFE.is_match(account) || !SAFE.is_match(secret) {
            return Err(err("internal", "unexpected characters in a Hub session"));
        }
        // security -i reads commands from stdin, so the secret never sits in the process list.
        let cmd = format!("add-generic-password -U -s {SERVICE} -a \"{account}\" -l \"Shadow Hub ({account})\" -w \"{secret}\"\n");
        run("security", &["-i"], Some(&cmd)).map_err(vault_err)?;
        Ok(account.into())
    }
    fn get(&self, r: &str) -> Option<String> {
        if !SAFE.is_match(r) {
            return None;
        }
        let s = run("security", &["find-generic-password", "-s", SERVICE, "-a", r, "-w"], None).ok()?;
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_string())
    }
    fn remove(&self, r: &str) {
        if SAFE.is_match(r) {
            let _ = run("security", &["delete-generic-password", "-s", SERVICE, "-a", r], None);
        }
    }
}

pub struct SecretService;

impl Vault for SecretService {
    fn kind(&self) -> &str {
        "secret-service"
    }
    fn label(&self) -> String {
        "your system keychain".into()
    }
    fn put(&self, account: &str, secret: &str) -> R<String> {
        let label = format!("--label=Shadow Hub ({account})");
        run("secret-tool", &["store", &label, "service", SERVICE, "account", account], Some(secret)).map_err(vault_err)?;
        Ok(account.into())
    }
    fn get(&self, r: &str) -> Option<String> {
        let s = run("secret-tool", &["lookup", "service", SERVICE, "account", r], None).ok()?;
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_string())
    }
    fn remove(&self, r: &str) {
        let _ = run("secret-tool", &["clear", "service", SERVICE, "account", r], None);
    }
}

pub struct Dpapi;

fn ps(script: &str, input: &str) -> Result<String, String> {
    Ok(run("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script], Some(input))?.trim().to_string())
}

impl Vault for Dpapi {
    fn kind(&self) -> &str {
        "dpapi"
    }
    fn label(&self) -> String {
        "your system keychain".into()
    }
    fn put(&self, _account: &str, secret: &str) -> R<String> {
        ps("$s=[Console]::In.ReadToEnd().Trim(); ConvertTo-SecureString $s -AsPlainText -Force | ConvertFrom-SecureString", secret).map_err(vault_err)
    }
    fn get(&self, r: &str) -> Option<String> {
        if !HEX.is_match(r) {
            return None;
        }
        let s = ps(
            "$b=[Console]::In.ReadToEnd().Trim(); $ss=ConvertTo-SecureString $b; [Runtime.InteropServices.Marshal]::PtrToStringBSTR([Runtime.InteropServices.Marshal]::SecureStringToBSTR($ss))",
            r,
        )
        .ok()?;
        (!s.is_empty()).then_some(s)
    }
    fn remove(&self, _r: &str) {}
}

/// The best place this machine offers, from the process environment and platform.
pub fn choose_vault() -> Box<dyn Vault> {
    let env: HashMap<String, String> = std::env::vars().collect();
    choose_vault_with(&env, node_platform())
}

/// Node's process.platform for this build.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    }
}

/// The best place a machine with this environment and platform ("darwin", "win32", "linux", ...)
/// offers, tried once: a store that fails a round trip isn't used.
pub fn choose_vault_with(env: &HashMap<String, String>, platform: &str) -> Box<dyn Vault> {
    if env.get("SHADOW_HUB_VAULT").map(String::as_str) == Some("file") {
        return Box::new(FileVault);
    }
    let set = |k: &str| env.get(k).is_some_and(|v| !v.is_empty());
    let candidates: [&dyn Fn() -> Option<Box<dyn Vault>>; 3] = [
        &|| (platform == "darwin" && works("security", &["help"])).then(|| Box::new(Keychain) as Box<dyn Vault>),
        &|| (platform == "win32").then(|| Box::new(Dpapi) as Box<dyn Vault>),
        &|| {
            (platform == "linux" && (set("DBUS_SESSION_BUS_ADDRESS") || set("DISPLAY") || set("WAYLAND_DISPLAY")) && works("secret-tool", &["--version"]))
                .then(|| Box::new(SecretService) as Box<dyn Vault>)
        },
    ];
    for c in candidates {
        let Some(v) = c() else { continue };
        // A round trip, so a locked or missing keyring falls back now instead of failing at the next command.
        let probe = format!("probe-{}", shadow_deploy::util::now_ms());
        let Ok(r) = v.put(&format!("{SERVICE}-probe"), &probe) else { continue };
        let ok = v.get(&r).as_deref() == Some(probe.as_str());
        v.remove(&r);
        if ok {
            return v;
        }
    }
    Box::new(FileVault)
}

/// The vault a stored session names.
pub fn vault_of(kind: Option<&str>) -> Box<dyn Vault> {
    match kind {
        Some("keychain") => Box::new(Keychain),
        Some("secret-service") => Box::new(SecretService),
        Some("dpapi") => Box::new(Dpapi),
        _ => Box::new(FileVault),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_vault_is_a_file_when_forced_and_when_there_is_no_keychain() {
        let env = |k: &str, v: &str| HashMap::from([(k.to_string(), v.to_string())]);
        assert_eq!(choose_vault_with(&env("SHADOW_HUB_VAULT", "file"), "darwin").kind(), "file");
        // Linux with no desktop session has no Secret Service to talk to.
        assert_eq!(choose_vault_with(&env("PATH", "/nonexistent"), "linux").kind(), "file");
        let f = vault_of(None);
        assert_eq!(f.put("x", "shs_abc").unwrap(), "shs_abc");
        assert_eq!(f.get("shs_abc").as_deref(), Some("shs_abc"));
        assert_eq!(f.get(""), None);
    }

    #[cfg(windows)]
    #[test]
    fn the_session_vault_on_windows_is_dpapi() {
        let v = choose_vault_with(&HashMap::new(), "win32");
        if v.kind() != "dpapi" {
            eprintln!("skipped: PowerShell's DPAPI didn't answer here");
            return;
        }
        let r = v.put("https://hub.example", "shs_secret-token_123").unwrap();
        assert!(Regex::new("^[0-9a-fA-F]+$").unwrap().is_match(&r));
        assert_eq!(vault_of(Some("dpapi")).get(&r).as_deref(), Some("shs_secret-token_123"));
        assert_eq!(v.get("not hex"), None);
    }
}
