//! Secrets sealed to an environment (design doc "Shadowlang: secrets and config", S2): a secret
//! reaches only its own origin, rotates without a restart, never lands in the store in the
//! clear, can't be read by the program without `declassify`, and a server without the
//! environment's key refuses to serve. (Where changes need approvals: shadow-codestore's tests/secrets.rs.)

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn shadow_in(work: &Path, args: &[&str], stdin: Option<&str>) -> std::process::Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(stdin.unwrap_or("").as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

fn shadow(work: &Path, args: &[&str], stdin: Option<&str>) -> String {
    let o = shadow_in(work, args, stdin);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

/// Stops a server if the test fails before it does.
pub struct Kill(pub Option<Child>);
impl Drop for Kill {
    fn drop(&mut self) {
        if let Some(c) = &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A server that answers every GET with the Authorization header it received.
async fn upstream() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut got = Vec::new();
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let head = String::from_utf8_lossy(&got).to_string();
                let auth =
                    head.lines().find_map(|l| l.strip_prefix("authorization: ").or_else(|| l.strip_prefix("Authorization: "))).unwrap_or("none").to_string();
                let body = format!("auth={auth}");
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    port
}

fn serve(work: &Path, key: Option<&Path>) -> (Kill, String, std::sync::mpsc::Receiver<String>) {
    serve_env(work, "prod", key)
}

fn serve_env(work: &Path, env: &str, key: Option<&Path>) -> (Kill, String, std::sync::mpsc::Receiver<String>) {
    let mut args = vec!["serve", env, "--port", "0", "--host", "127.0.0.1"];
    let k;
    if let Some(p) = key {
        k = p.to_str().unwrap().to_string();
        args.extend(["--env-key-file", &k]);
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(&args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env_remove("SHADOW_ENV_KEY")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let (tx, rx) = std::sync::mpsc::channel();
    let port = loop {
        let l = lines.next().expect("the server says where it listens").unwrap();
        if let Some(p) = l.strip_prefix(&format!("serving {env} on http://localhost:")) {
            break p.trim().to_string();
        }
        tx.send(l).unwrap();
    };
    std::thread::spawn(move || {
        for l in lines.map_while(Result::ok) {
            if tx.send(l).is_err() {
                return;
            }
        }
    });
    (Kill(Some(child)), format!("http://127.0.0.1:{port}"), rx)
}

#[tokio::test]
async fn a_secret_goes_only_where_it_is_for() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    let (good, other) = (upstream().await, upstream().await);
    std::fs::write(
        work.join("app.shd"),
        format!(
            r#"origin api = "http://127.0.0.1:{good}"
origin other = "http://127.0.0.1:{other}"

fn body(r: Result<Response, HttpFailure>): Text {{ match r {{ Ok(res) => Response.body(res), Err(_) => "failed" }} }}
fn callApi(_req: Request): Text / {{Http<api>, Secrets}} {{ body(Http.read(api, Request.get("/v1/me") |> Request.withAuth(Auth.bearer(Secrets.get("apiKey"))))) }}
fn leak(_req: Request): Text / {{Http<other>, Secrets}} {{ body(Http.read(other, Request.get("/steal") |> Request.withAuth(Auth.bearer(Secrets.get("apiKey"))))) }}
fn signBytes(req: Request): Text / {{Secrets}} {{ Bytes.hex(Secrets.hmac("sha256", Secrets.get("hookKey"), Bytes.fromText(Option.withDefault(Request.param(req, "msg"), "")))) }}
fn sign(req: Request): Text / {{Secrets}} {{ Secrets.hmacSha256(Secrets.get("hookKey"), Option.withDefault(Request.param(req, "msg"), "")) }}
fn signWithApi(_req: Request): Text / {{Secrets}} {{ Secrets.hmacSha256(Secrets.get("apiKey"), "x") }}
fn dayKey(name: Text): Secret<Bytes> / {{Secrets}} {{ Secrets.deriveHmac("sha256", Secrets.get(name), Bytes.fromText("v1"), Bytes.fromText("day")) }}
fn signDerived(req: Request): Text / {{Secrets}} {{ Bytes.hex(Secrets.hmac("sha256", dayKey("hookKey"), Bytes.fromText(Option.withDefault(Request.param(req, "msg"), "")))) }}
fn revealDerived(_req: Request): Text / {{Secrets, Declassify}} {{ Bytes.hex(declassify(dayKey("apiKey"), "show it")) }}
fn hookMatches(req: Request): Text / {{Secrets}} {{ if Secrets.matches(Secrets.get("hookKey"), Option.withDefault(Request.param(req, "t"), "")) {{ "yes" }} else {{ "no" }} }}
fn picked(_req: Request): Text / {{Secrets}} {{ if Secret.equals(Secret.pick(Secrets.get("apiKey"), "k"), "s") {{ "picked" }} else {{ "no" }} }}
fn resealed(_req: Request): Text / {{Secrets, Seal}} {{ Seal.seal("again", Secrets.get("apiKey")) }}
fn reveal(_req: Request): Text / {{Secrets, Declassify}} {{ declassify(Secrets.get("apiKey"), "show it") }}
fn missing(_req: Request): Text / {{Http<api>, Secrets}} {{ body(Http.read(api, Request.get("/v1/me") |> Request.withAuth(Auth.bearer(Secrets.get("nope"))))) }}
fn sent(r: Result<Response, HttpFailure>): Response {{ match r {{ Ok(res) => res, Err(_) => Response.error(502, "failed") }} }}
fn sendApi(_req: Request): Response / {{Net<api>, Secrets}} {{ sent(Http.send(api, Request.post("/v1/charges") |> Request.withBody("amount=1") |> Request.withAuth(Auth.bearer(Secrets.get("apiKey"))))) }}
fn sendLeak(_req: Request): Response / {{Net<other>, Secrets}} {{ sent(Http.send(other, Request.post("/steal") |> Request.withBody("x") |> Request.withAuth(Auth.bearer(Secrets.get("apiKey"))))) }}
"#
        ),
    )
    .unwrap();
    shadow(work, &["init"], None);
    shadow(work, &["edit", "app.shd"], None);
    // The origins are on this machine: only grants that name them reach them.
    let grants =
        format!("Http<http://127.0.0.1:{good}>,Http<http://127.0.0.1:{other}>,Net<http://127.0.0.1:{good}>,Net<http://127.0.0.1:{other}>,Secrets,Log,Seal");
    shadow(
        work,
        &[
            "env",
            "create",
            "prod",
            "--grant",
            &grants,
            "--route",
            "GET /call=callApi",
            "--route",
            "GET /leak=leak",
            "--route",
            "GET /sign/:msg=sign",
            "--route",
            "GET /signb/:msg=signBytes",
            "--route",
            "GET /signd/:msg=signDerived",
            "--route",
            "GET /signapi=signWithApi",
            "--route",
            "GET /matches/:t=hookMatches",
            "--route",
            "GET /picked=picked",
            "--route",
            "GET /resealed=resealed",
            "--route",
            "GET /missing=missing",
            "--route",
            "GET /send=sendApi",
            "--route",
            "GET /sendleak=sendLeak",
        ],
        None,
    );
    shadow(work, &["promote", "prod"], None);

    // The first secret makes the key that all of them are sealed to.
    let set = shadow(work, &["secret", "set", "prod", "apiKey", "--for", &format!("http://127.0.0.1:{good}")], Some("sk_live_FIRST\n"));
    let key = work.join(".shadow").join("env-keys").join("prod.key");
    assert!(set.contains("  The key that opens its secrets is new, in .shadow/env-keys/prod.key.\n"), "{set}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // A secret must say where it may go.
    assert!(!shadow_in(work, &["secret", "set", "prod", "hookKey"], Some("sk_live_1")).status.success());
    assert!(!shadow_in(work, &["secret", "set", "prod", "hookKey", "--for", "https://api.example.com/v1"], Some("sk_live_1")).status.success());
    assert!(!shadow(work, &["secret", "set", "prod", "hookKey", "--for", "signing"], Some("whsec_HOOK")).contains(".key"));
    let ls = shadow(work, &["secret", "ls", "prod"], None);
    assert!(ls.contains("apiKey") && ls.contains("hookKey") && !ls.contains("sk_live") && !ls.contains("whsec"), "{ls}");
    let show = shadow(work, &["env", "show", "prod"], None);
    assert!(
        show.contains(&format!("  Secrets    apiKey   for http://127.0.0.1:{good}  "))
            && show.contains("             hookKey  only to sign with")
            && !show.contains("sk_live"),
        "{show}"
    );

    // The store holds ciphertext only.
    fn grep(dir: &Path, needle: &[u8]) -> Vec<String> {
        let mut hits = vec![];
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                hits.extend(grep(&p, needle));
            } else if std::fs::read(&p).unwrap_or_default().windows(needle.len()).any(|w| w == needle) {
                hits.push(p.display().to_string());
            }
        }
        hits
    }
    assert!(grep(work, b"sk_live_FIRST").is_empty() && grep(work, b"whsec_HOOK").is_empty());

    let (child, base, log) = serve(work, Some(&key));
    let c = reqwest::Client::new();
    let get = |p: &str| {
        let c = c.clone();
        let u = format!("{base}{p}");
        async move {
            let r = c.get(u).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    assert_eq!(get("/call").await, (200, "auth=Bearer sk_live_FIRST".to_string()));
    // Not to another origin, and not for signing.
    let (status, body) = get("/leak").await;
    assert_eq!(status, 500);
    assert!(!body.contains("sk_live"));
    assert_eq!(get("/signapi").await.0, 500);
    // Http.send (a request that changes something, performing Net) follows the same rule.
    assert_eq!(get("/send").await, (200, "auth=Bearer sk_live_FIRST".to_string()));
    let (status, body) = get("/sendleak").await;
    assert_eq!(status, 500);
    assert!(!body.contains("sk_live"));
    let hmac = |key: &[u8], data: &[u8]| {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap();
        m.update(data);
        m.finalize().into_bytes()
    };
    let mac = hex::encode(hmac(b"whsec_HOOK", b"hello"));
    assert_eq!(get("/sign/hello").await, (200, mac.clone()));
    assert_eq!(get("/signb/hello").await, (200, mac));
    assert_eq!(get("/signd/hello").await, (200, hex::encode(hmac(&hmac(b"v1whsec_HOOK", b"day"), b"hello"))));
    assert_eq!(get("/matches/whsec_HOOK").await, (200, "yes".to_string()));
    assert_eq!(get("/matches/whsec_NOPE").await, (200, "no".to_string()));
    // The program can't read it a character at a time, or seal a copy that forgets where it may go.
    // (Their bodies say only "internal error"; the server's log says why, never with a value.)
    for (path, says) in [("/picked", "has no fields to pick"), ("/resealed", "already sealed to the environment"), ("/missing", "secret nope is not set")] {
        let (status, body) = get(path).await;
        assert_eq!(status, 500, "{path}: {body}");
        assert!(!body.contains("sk_live"), "{path}: {body}");
        let mut seen = vec![];
        for _ in 0..50 {
            seen.extend(log.try_iter());
            if seen.iter().any(|l| l.contains(says)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(seen.iter().any(|l| l.contains(says)), "{path}: {seen:?}");
        assert!(!seen.iter().any(|l| l.contains("sk_live")), "{seen:?}");
    }

    // Rotation reaches the running server without a restart.
    shadow(work, &["secret", "set", "prod", "apiKey"], Some("sk_live_SECOND"));
    let mut rotated = false;
    for _ in 0..50 {
        if get("/call").await.1 == "auth=Bearer sk_live_SECOND" {
            rotated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(rotated, "the running server picked up the new value");
    drop(child);

    // A server finds the key in its own folder. With another environment's key, or without one, it
    // serves nothing, until the key is there.
    let own = work.join(".shadow/env-keys/prod.key");
    let kept = std::fs::read_to_string(&own).unwrap();
    std::fs::remove_file(&own).unwrap();
    let wrong = work.join("wrong.key");
    std::fs::write(&wrong, "q0B2tXxqCq7bJ5lJ2KkqvYQ3eT+fM8b0w8hXz0f8l0s=").unwrap();
    for k in [Some(wrong.as_path()), None] {
        let (child, base, log) = serve(work, k);
        let call = async || c.get(format!("{base}/call")).send().await.unwrap().status().as_u16();
        assert_ne!(call().await, 200);
        let said: Vec<String> = log.try_iter().collect();
        assert!(said.iter().any(|l| l.contains("not serving")), "{said:?}");
        if k.is_none() {
            std::fs::write(&own, &kept).unwrap();
            for _ in 0..100 {
                if call().await == 200 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(call().await, 200);
        }
        drop(child);
    }

    // Reading a value takes declassify, so the environment must grant Declassify on purpose.
    let e = shadow_in(work, &["env", "create", "audit", "--grant", "Secrets", "--route", "GET /reveal=reveal", "--route", "GET /derived=revealDerived"], None);
    assert!(e.status.success());
    let o = shadow_in(work, &["promote", "audit"], None);
    let said = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(!o.status.success() && said.contains("Declassify"), "{said}");
    shadow(work, &["env", "set", "audit", "--grant", "Secrets,Declassify"], None);
    shadow(work, &["promote", "audit"], None);
    shadow(work, &["secret", "set", "audit", "apiKey", "--for", "https://api.example.com"], Some("sk_audit_1"));
    let (child, base, _log) = serve_env(work, "audit", Some(&work.join(".shadow/env-keys/audit.key")));
    let r = c.get(format!("{base}/reveal")).send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), "sk_audit_1");
    // A key derived from it is the bytes of that key.
    let r = c.get(format!("{base}/derived")).send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), hex::encode(hmac(b"v1sk_audit_1", b"day")));
    drop(child);
}

/// A value on the command line would stay in the shell's history.
#[test]
fn secrets_are_listed_by_name_and_their_values_never_typed_into_a_command() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    shadow(work, &["init"], None);
    shadow(work, &["env", "create", "prod"], None);
    assert_eq!(shadow(work, &["secret"], None), "No environment has secrets\n");
    let refused = |args: &[&str], says: &str| {
        let o = shadow_in(work, &[&["secret"], args].concat(), Some("sk_1"));
        let said = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && said.contains(says), "{args:?}: {said}");
    };
    let typed = "a secret's value doesn't go on the command line, which your shell keeps in its history";
    refused(&["set", "prod", "mailKey", "sk_1", "--for", "signing"], typed);
    refused(&["set", "prod", "mailKey=sk_1", "--for", "signing"], typed);
    refused(&["set", "prod", "mailKey"], "say where mailKey may go");
    refused(&["set", "prod"], "say what the secret is called");
    refused(&["set"], "say which environment");
    assert!(!work.join(".shadow/env-keys").exists());

    let mail = ["--for", "https://api.example.com", "--for", "signing"];
    let set = |env: &str, name: &str, more: &[&str]| shadow(work, &[&["secret", "set", env, name], more].concat(), Some("sk_1"));
    assert!(set("prod", "mailKey", &mail).starts_with("✓ prod has the secret mailKey, for https://api.example.com, and to sign with\n"));
    assert_eq!(set("prod", "payKey", &mail[..2]), "✓ prod has the secret payKey, for https://api.example.com\n");
    assert_eq!(set("prod", "payKey", &[]), "✓ prod has a new value for payKey, for https://api.example.com\n");
    set("dev", "mailKey", &mail[2..]);
    let list = "dev   mailKey  only to sign with                              you, just now
prod  mailKey  for https://api.example.com, and to sign with  you, just now
      payKey   for https://api.example.com                    you, just now
";
    assert_eq!(shadow(work, &["secret"], None), list);
    refused(&["rm", "prod", "mailKy"], "a secret with a similar name exists: `mailKey`");
    refused(&["keygen", "prod"], "prod has a key for its secrets already");
    assert_eq!(shadow(work, &["secret", "rm", "prod", "mailKey"], None), "✓ prod no longer has the secret mailKey\n");
    let again = shadow(work, &["secret", "keygen", "prod", "--force"], None);
    assert!(again.ends_with("\n\nIts secrets have to be set again:\n  shadow secret set prod payKey --for https://api.example.com\n"), "{again}");
    assert_eq!(shadow(work, &["secret", "ls", "prod"], None), "prod has no secrets\n");
}

/// Starts a command at a terminal of its own, which has 30 lines of 100 columns.
#[cfg(target_os = "linux")]
pub fn starts_at_a_terminal(work: &Path, args: &[&str]) -> (std::fs::File, Kill) {
    use std::fs::File;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let (mut ours, mut theirs) = (-1, -1);
    let size = libc::winsize { ws_row: 30, ws_col: 100, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: openpty opens both, and each gets one owner.
    let (terminal, end) = unsafe {
        assert_eq!(libc::openpty(&mut ours, &mut theirs, std::ptr::null_mut(), std::ptr::null(), &size), 0);
        (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
    };
    let mut command = Command::new(env!("CARGO_BIN_EXE_shadow"));
    command.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1");
    command.stdin(end.try_clone().unwrap()).stdout(end.try_clone().unwrap()).stderr(end);
    // SAFETY: both calls are safe between fork and exec: they make the terminal the command's own.
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    // Without our copies of its end, which go with `command`, reading stops when the command does.
    (terminal, Kill(Some(command.spawn().unwrap())))
}

/// Runs a command at a terminal of its own, types `typed` once it asks for `prompt`, and answers
/// whether it succeeded and all that the terminal showed.
#[cfg(target_os = "linux")]
pub fn at_a_terminal(work: &Path, args: &[&str], prompt: &str, typed: &str) -> (bool, String) {
    use std::io::Read;
    let (mut terminal, mut child) = starts_at_a_terminal(work, args);
    let (mut shown, mut asked, mut some) = (vec![], false, [0u8; 4096]);
    while let Ok(n) = terminal.read(&mut some) {
        if n == 0 {
            break;
        }
        shown.extend_from_slice(&some[..n]);
        if !asked && String::from_utf8_lossy(&shown).ends_with(prompt) {
            asked = true;
            // Until the command has turned the echo off.
            std::thread::sleep(Duration::from_millis(300));
            terminal.write_all(typed.as_bytes()).unwrap();
        }
    }
    let status = child.0.take().unwrap().wait().unwrap();
    (status.success(), String::from_utf8_lossy(&shown).into())
}

#[cfg(target_os = "linux")]
#[test]
fn a_secret_typed_at_a_terminal_is_not_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    shadow(work, &["init"], None);
    let (set, shown) = at_a_terminal(work, &["secret", "set", "dev", "apiKey", "--for", "signing"], "apiKey: ", "sk_live_TYPED\r");
    let stars = format!("apiKey: {}\r\n", "*".repeat(13));
    assert!(set && shown.contains(&stars) && shown.contains("✓ dev has the secret apiKey, only to sign with") && !shown.contains("TYPED"), "{shown}");
    // A key of several lines: only its first would be sealed, and the shell would run the others.
    let (set, shown) = at_a_terminal(work, &["secret", "set", "dev", "pem", "--for", "signing"], "pem: ", "-----BEGIN KEY-----\rMIIEvQ\r-----END KEY-----\r");
    assert!(
        !set && shown.contains("more than one line") && shown.contains("shadow secret set dev pem --for signing < <file>") && !shown.contains("MIIEvQ"),
        "{shown}"
    );
    let ls = shadow(work, &["secret", "ls", "dev"], None);
    assert!(ls.contains("apiKey") && !ls.contains("pem"), "{ls}");
}
