//! `shadow hub server`: the machines that run a project. `ssh` here is a script that runs on this
//! machine what it should run there, and GitHub is a folder; the installer is the real one.

use crate::common::client;
use crate::join::{World, port};
use serde_json::{Value, json};
use shadow_deploy::look::Look;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `ssh [options] -- <host> <command>`. What joins goes on in the background, as a service does.
const SSH: &str = r#"#!/bin/sh
for last; do :; done
case " $* " in
  *" -G "*) echo "hostname 127.0.0.1"; exit ;;
  *" -O exit "*) exit ;;
  *nowhere*) echo "ssh: Could not resolve hostname nowhere" >&2; exit 255 ;;
esac
cd "$MACHINE"
export HOME="$MACHINE" PATH="$MACHINE/bin:$PATH" SHADOW_INSTALL_DIR="$MACHINE/installed"
case "$last" in
  *" join "*) ;;
  *) exec sh -c "$last" ;;
esac
setsid sh -c "$last" > log 2>&1 < /dev/null &
echo $! >> pids
until grep -q "^serving " log; do
  kill -0 $! 2>/dev/null || { cat log >&2; exit 1; }
  sleep 0.05
done
"#;

/// The installer, and one build that is the `shadow` under test.
const CURL: &str = r#"#!/bin/sh
for u; do :; done
case "$u" in
  */scripts/install.sh) cat "$INSTALLER" ;;
  */git/trees/main) printf '"path": "rust",\n"sha": "aaaaaaaaaaaaaaaaaaaaaaaa",\n' ;;
  */shadow-aaaaaaaaaaaaaaaa/*.sha256) sha256sum release ;;
  */shadow-aaaaaaaaaaaaaaaa/*.gz) gzip -c release ;;
  *) exit 22 ;;
esac
"#;

/// Another machine, for as long as the test needs it.
struct Machine(PathBuf);

impl Machine {
    fn new() -> Machine {
        let dir = crate::common::tmp();
        std::fs::create_dir(dir.join("bin")).unwrap();
        for (file, text) in [("bin/ssh", SSH), ("bin/curl", CURL)] {
            program(&dir.join(file), text);
        }
        program(&dir.join("release"), &format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_shadow")));
        Machine(dir)
    }

    /// `shadow hub server ..` in Morgan's folder, with this machine behind `ssh`: how it ended, and
    /// what it said.
    fn server(&self, w: &World, args: &[&str]) -> (i32, String) {
        let mut c: Command = w.shadow(&[&["hub", "server"], args].concat());
        let path = format!("{}:{}", self.0.join("bin").display(), std::env::var("PATH").unwrap());
        let installer = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/install.sh");
        let o = c.env("PATH", path).env("MACHINE", &self.0).env("INSTALLER", installer).output().unwrap();
        (o.status.code().unwrap(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.0.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
    }

    /// Ends what runs on it, as a shutdown does.
    fn stop(&self) {
        for pid in std::fs::read_to_string(self.0.join("pids")).unwrap_or_default().lines() {
            let _ = Command::new("kill").args(["--", &format!("-{pid}")]).status();
        }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn program(at: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(at, text).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_is_added_over_ssh_with_the_key_of_its_secrets() {
    let (w, m) = (World::new().await, Machine::new());
    let of = ["--env", "prod"];
    let run = |args: &[&str]| m.server(&w, &[args, &of].concat());
    assert_eq!(run(&["ls"]).1, "ada/web has no server. `shadow hub server add` adds one.\n");
    // Nothing is used up when `ssh` doesn't get there.
    let (code, said) = run(&["add", "root@nowhere"]);
    assert_eq!((code, said.contains("ssh didn't get in to root@nowhere")), (1, true), "{said}");
    assert!(w.hub.lock().unwrap().open.is_empty());

    w.morgan(&["secret", "keygen", "prod"]);
    std::fs::write(w.work.join("mail"), "m41l").unwrap();
    let value = std::fs::File::open(w.work.join("mail")).unwrap();
    w.morgan_types(&["secret", "set", "prod", "mail_key", "--for", "https://mail.example.com"], value.into());
    // Root has a folder for all of a machine's servers, which this machine may have as well.
    let its = m.0.join("servers").display().to_string();
    let (code, said) = run(&["add", "root@web1", "--name", "web1", "--no-service", "--port", &port(), "--dir", &its]);
    assert_eq!(code, 0, "{said}");
    let at = said.lines().find_map(|l| l.strip_prefix("✓ ")?.strip_suffix(" answers from here")).unwrap_or_else(|| panic!("{said}"));
    assert_eq!(client().get(format!("{at}/")).send().await.unwrap().text().await.unwrap(), "prod");
    let key = std::fs::read_to_string(w.work.join(".shadow/env-keys/prod.key")).unwrap();
    assert_eq!(m.read("servers/ada/web/prod/env-keys/prod.key").trim(), key.trim());
    assert!(!m.read("log").contains(key.trim()) && !said.contains(key.trim()));

    // Everyone who has the project sees what runs.
    let (_, listed) = run(&["ls"]);
    let ns = json_of(&w, &["env", "show", "prod"])["ns"].clone();
    let runs = Look::default().version(ns.as_str().unwrap());
    assert_eq!(listed.split_whitespace().collect::<Vec<_>>().join(" "), format!("web1 prod {runs} {at}"));
    let all: Value = serde_json::from_str(&run(&["ls", "--json"]).1).unwrap();
    assert_eq!((&all[0]["name"], &all[0]["running"], &all[0]["shared"]), (&json!("web1"), &json!(true), &json!(false)));

    // A second one would have other rows. The one that is there can join again.
    let (code, said) = run(&["add", "root@web2", "--name", "web2", "--no-service", "--dir", &its]);
    assert_eq!((code, said.contains("web1 serves prod with its rows on its own disk, so another server would have other rows")), (1, true), "{said}");
    assert!(run(&["add"]).1.contains("web1 serves prod with its rows on its own disk"));

    // The copy of the key that went along is gone with the command that brought it.
    m.stop();
    while m.0.join(".shadow-prod.key").exists() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let (code, said) = run(&["rm", "web1"]);
    assert_eq!((code, said.contains("sudo systemctl disable --now shadow-web-prod")), (0, true), "{said}");
    assert!(w.hub.lock().unwrap().tokens.is_empty());
    assert_eq!(run(&["ls"]).1, "ada/web has no server. `shadow hub server add` adds one.\n");
    assert!(run(&["rm", "web1"]).1.contains("ada/web has no server web1"));
    w.svc.close().await;
}

fn json_of(w: &World, args: &[&str]) -> Value {
    serde_json::from_str(&w.morgan(&[args, &["--json"]].concat())).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_line_for_a_server_carries_its_options() {
    let (w, m) = (World::new().await, Machine::new());
    let run = |args: &[&str]| m.server(&w, args);
    let (code, said) = run(&["add"]);
    assert_eq!((code, said.contains("which environment? ada/web has prod and staging")), (1, true), "{said}");
    let (code, said) = run(&["add", "--env", "live"]);
    assert_eq!((code, said.contains("ada/web has no environment live, only ")), (1, true), "{said}");
    // The Hub's own line is short. One with options is the installer's.
    let (code, said) = run(&["add", "--env", "prod"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains(&format!("  curl -fsSL {}/install.sh | sh -s -- join sj_prod0\n", w.url)), "{said}");
    let line = json_of(&w, &["hub", "server", "add", "--env", "prod", "--db", "postgres://app:pw@db/web", "--config", "greeting=it's me"]);
    let install = line["install"].as_str().unwrap();
    let options = format!("| sh -s -- join sj_prod1 --hub {} --db postgres://app:pw@db/web --config 'greeting=it'\\''s me'", w.url);
    assert!(install.starts_with("curl -fsSL https://raw.githubusercontent.com/") && install.ends_with(&options), "{install}");
    w.svc.close().await;
}
