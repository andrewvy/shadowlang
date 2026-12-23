//! Shadow Hub as a person: `shadow hub` (where you are), login, me, sessions, org, member,
//! invite, project, use, open, token, bucket and registry.
//!
//! Signing in is the OAuth 2.0 device authorization grant (RFC 8628): the terminal gets a short
//! code, the browser opens on the Hub's confirm page, you type the code and confirm with your
//! passkey, and the terminal, which has been polling, receives a session. No password or token
//! is ever typed or pasted.

use crate::clone::{Wrote, has_no_code, is_empty, says, write_branch};
use crate::flags::quoted;
use crate::hublink::{Linked, Own, count, link, list};
use crate::term::aside;
use crate::workspace::{R, err, err_help, folder_of, open_workspace, read_config, workspace_root, write_config};
use crate::{Args, starter};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_deploy::look::Look;
use shadow_tools::folder;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) fn bold(s: &str) -> String {
    aside().bold(s)
}
pub(crate) fn green(s: &str) -> String {
    aside().green(s)
}
pub(crate) fn red(s: &str) -> String {
    aside().red(s)
}
pub(crate) fn dim(s: &str) -> String {
    aside().dim(s)
}

fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn home() -> PathBuf {
    crate::workspace::home().unwrap_or_else(|| PathBuf::from("."))
}

// ---------- the session ----------

/// Where `shadow hub login` keeps the session for this user: the Hub's address and a reference to the token.
pub fn hub_session_file() -> PathBuf {
    env_var("SHADOW_HUB_SESSION").map(PathBuf::from).unwrap_or_else(|| home().join(".config").join("shadowlang").join("hub.json"))
}

#[derive(Serialize, Deserialize, Default)]
struct HubSessionFile {
    url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handle: Option<String>,
    /// Where the token is kept (vault.rs); the file holds only a reference to it, except for kind "file".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r#ref: Option<String>,
    /// Sessions written before the OS secret stores were used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

#[derive(Clone, Debug)]
pub struct HubSession {
    pub url: String,
    pub token: String,
    pub handle: Option<String>,
    /// Where the token is kept, in words (shown after login).
    #[allow(dead_code)]
    pub vault: String,
}

static CACHE: Mutex<Option<(PathBuf, Option<HubSession>)>> = Mutex::new(None);

/// The signed-in Shadow Hub session, if any: its address and token, read from wherever it is kept.
pub fn read_hub_session() -> Option<HubSession> {
    let f = hub_session_file();
    if let Some((at, s)) = CACHE.lock().unwrap().as_ref()
        && *at == f
    {
        return s.clone();
    }
    let out = (|| {
        let s: HubSessionFile = serde_json::from_str(&std::fs::read_to_string(&f).ok()?).ok()?;
        let v = crate::vault::vault_of(s.vault.as_deref());
        let token = s.token.clone().or_else(|| s.r#ref.as_deref().and_then(|r| v.get(r)))?;
        (!s.url.is_empty()).then(|| HubSession { url: s.url, token, handle: s.handle, vault: v.label() })
    })();
    *CACHE.lock().unwrap() = Some((f, out.clone()));
    out
}

/// Keep a new session: the token in the best secret store this machine has, a pointer to it in the session file.
fn write_hub_session(url: &str, token: &str, handle: &str) -> R<String> {
    clear_hub_session();
    let v = crate::vault::choose_vault();
    let r = v.put(url, token)?;
    let f = hub_session_file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d).map_err(|e| err("io", format!("{}: {e}", d.display())))?;
    }
    let body = HubSessionFile { url: url.into(), handle: Some(handle.into()), vault: Some(v.kind().to_string()), r#ref: Some(r), token: None };
    shadow_deploy::keys::write_private(&f, &serde_json::to_string_pretty(&body).unwrap_or_default())?;
    *CACHE.lock().unwrap() = None;
    Ok(v.label())
}

pub fn clear_hub_session() {
    let f = hub_session_file();
    if let Ok(t) = std::fs::read_to_string(&f)
        && let Ok(s) = serde_json::from_str::<HubSessionFile>(&t)
        && let Some(r) = &s.r#ref
    {
        crate::vault::vault_of(s.vault.as_deref()).remove(r);
    }
    let _ = std::fs::remove_file(&f);
    *CACHE.lock().unwrap() = None;
}

/// The session token for a store or registry address on the signed-in Hub (`<hub>/p/..` or `<hub>/r/..`).
pub fn hub_token_for(url: &str, kind: &str) -> Option<String> {
    let s = read_hub_session()?;
    url.trim_end_matches('/').starts_with(&format!("{}/{kind}/", s.url)).then_some(s.token)
}

pub fn hub_session() -> R<HubSession> {
    read_hub_session()
        .ok_or_else(|| err_help("auth", "not signed in to a Hub", "S0801", &["sign this terminal in with your passkey: `shadow hub login <address>`"]))
}

pub fn client() -> R<reqwest::Client> {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).build().map_err(|e| err("internal", e.to_string()))
}

/// One call of the Hub's API as the person who is signed in here.
pub async fn hub_api(method: &str, p: &str, body: Option<Value>) -> R<Value> {
    let s = hub_session()?;
    call_api(&s.url, &s.token, method, p, body).await
}

/// One call of the Hub's API (docs/hub-api.md) with this bearer token: the JSON answer, or the
/// Hub's {"error": {"message"}} as an error.
pub async fn call_api(url: &str, token: &str, method: &str, p: &str, body: Option<Value>) -> R<Value> {
    let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut rq = client()?.request(m, format!("{url}{p}")).bearer_auth(token).header("content-type", "application/json");
    if let Some(b) = body {
        rq = rq.body(b.to_string());
    }
    let r = rq.send().await.map_err(|e| err("unavailable", format!("can't reach {url}: {e}")))?;
    let status = r.status().as_u16();
    let said = r.text().await.map_err(|e| err("unavailable", format!("the answer of {url} broke off: {e}")))?;
    let j: Value = serde_json::from_str(&said).unwrap_or(json!({}));
    if !(200..300).contains(&status) {
        let failed = j.pointer("/error/detail/failed").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut msg = j.pointer("/error/message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("HTTP {status}"));
        for f in failed {
            msg += &format!("\n  {}: {}", f["step"].as_str().unwrap_or(""), f["detail"].as_str().unwrap_or("failed"));
        }
        return Err(err(
            match status {
                401 => "auth",
                404 => "missing",
                _ => "usage",
            },
            msg,
        ));
    }
    Ok(j)
}

/// Who is signed in, and their passkeys, as a library's releases name them.
pub async fn my_passkeys() -> R<(String, Vec<shadow_deploy::webauthn::WebAuthnCredential>)> {
    let r = hub_api("GET", "/v1/hub/publisher", None).await?;
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let origins: Vec<String> = r["origins"].as_array().map(|a| a.iter().filter_map(|o| o.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let mut all = vec![];
    for k in r["passkeys"].as_array().cloned().unwrap_or_default() {
        let key = shadow_deploy::util::b64_decode_lenient(&text(&k, "publicKey"));
        let c = shadow_deploy::webauthn::known_credential(&text(&k, "credentialId"), &key, &text(&r, "rpId"), &origins);
        all.push(c.map_err(|e| err("internal", format!("the Hub answered a passkey that can't be read: {e}")))?);
    }
    Ok((text(&r, "handle"), all))
}

pub fn enc(s: &str) -> String {
    shadow_store::http::encode_component(s)
}

pub fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .map(|u| match u.port() {
            Some(p) => format!("{}:{p}", u.host_str().unwrap_or("")),
            None => u.host_str().unwrap_or("").to_string(),
        })
        .unwrap_or_else(|| url.to_string())
}

/// Open a web page in the person's browser, when there is one to open: not over SSH, not in CI.
pub fn open_browser(url: &str) -> bool {
    let ok = (url.starts_with("http://") || url.starts_with("https://")) && !url.chars().any(|c| c.is_whitespace() || "\"'<>".contains(c));
    if !ok {
        return false;
    }
    if env_var("SHADOW_NO_BROWSER").as_deref() == Some("1")
        || env_var("CI").is_some()
        || env_var("SSH_CONNECTION").is_some()
        || env_var("SSH_TTY").is_some()
        || env_var("BROWSER").as_deref() == Some("none")
    {
        return false;
    }
    let (cmd, args): (String, Vec<String>) = if let Some(b) = env_var("BROWSER") {
        (b, vec![url.into()])
    } else if cfg!(target_os = "macos") {
        ("open".into(), vec![url.into()])
    } else if cfg!(windows) {
        ("rundll32".into(), vec!["url.dll,FileProtocolHandler".into(), url.into()])
    } else if env_var("DISPLAY").is_some() || env_var("WAYLAND_DISPLAY").is_some() {
        ("xdg-open".into(), vec![url.into()])
    } else {
        return false;
    };
    std::process::Command::new(cmd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// A page of the project whose store is at `store`, when that is a project on a Shadow Hub.
pub fn page(store: &str, path: &str) -> Option<String> {
    let (hub, slug) = store.split_once("/p/")?;
    Some(format!("{hub}/{}{path}", slug.trim_end_matches('/')))
}

fn ask(question: &str, dflt: bool) -> bool {
    eprint!("{question}");
    let mut a = String::new();
    if std::io::stdin().read_line(&mut a).is_err() {
        return dflt;
    }
    let a = a.trim().to_lowercase();
    if a.is_empty() { dflt } else { a.starts_with('y') }
}

fn hostname() -> String {
    env_var("COMPUTERNAME")
        .or_else(|| env_var("HOSTNAME"))
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()))
        .unwrap_or_else(|| "this machine".into())
}

/// What a server is called on its environment's page: `name`, or this machine's own name, with only
/// lowercase letters, digits and dashes.
pub fn server_name(name: Option<&str>) -> String {
    let raw = name.map(str::to_string).unwrap_or_else(|| hostname().split('.').next().unwrap_or_default().to_string());
    let kept: String = raw.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-').take(40).collect();
    if kept.is_empty() { "server".into() } else { kept }
}

fn mmss(ms: i64) -> String {
    let s = (ms.max(0) as f64 / 1000.0).round() as i64;
    format!("{}:{:02}", s / 60, s % 60)
}

pub async fn post_json(http: &reqwest::Client, url: &str, body: Value) -> Result<(u16, Value), reqwest::Error> {
    let r = http.post(url).header("content-type", "application/json").body(body.to_string()).send().await?;
    let status = r.status().as_u16();
    Ok((status, serde_json::from_str(&r.text().await?).unwrap_or(json!({}))))
}

/// An address on a Hub from what someone typed or copied: `hub.example.com`, `localhost:8080`, or
/// that of any of its pages. Without a scheme it is https, except for this machine.
fn address(typed: &str) -> Option<url::Url> {
    let t = typed.trim();
    let here = ["localhost", "127.0.0.1", "[::1]"].iter().any(|h| t.strip_prefix(h).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/'])));
    let full = if t.contains("://") { t.to_string() } else { format!("{}://{t}", if here { "http" } else { "https" }) };
    url::Url::parse(&full).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

/// The Hub's own address in one of these.
fn hub_address(typed: &str) -> Option<String> {
    Some(address(typed)?.origin().ascii_serialization())
}

/// The Hub that has a project, when that is named by the address of its page:
/// `hub.example.com/acme/chat`.
pub fn named_hub(project: &str) -> Option<String> {
    let first = project.split('/').next().filter(|first| !first.starts_with('.'))?;
    hub_address(project).filter(|_| first.contains(['.', ':']) || first == "localhost")
}

/// How one types a Hub's address.
pub fn typed(url: &str) -> &str {
    url.strip_prefix("https://").unwrap_or(url)
}

/// The address of the Hub that someone names.
pub fn hub_url(named: &str) -> R<String> {
    let Some(url) = hub_address(named) else {
        return Err(err_help(
            "usage",
            format!("`{named}` is not a Hub's address"),
            "S0801",
            &["it looks like `hub.example.com`: `shadow hub login <address>`"],
        ));
    };
    // The rule every store follows: no plain HTTP except to this machine or a private network.
    shadow_store::http::HttpStore::new(&url, None, env_var("SHADOW_ALLOW_HTTP").as_deref() == Some("1")).map_err(|e| err("config", e.to_string()))?;
    Ok(url)
}

/// `shadow hub login [address]`: sign this terminal in.
pub async fn hub_login(url_arg: Option<&str>, no_browser: bool, force: bool) -> R<u8> {
    let prev = read_hub_session();
    let Some(typed) = url_arg.map(str::to_string).or_else(|| env_var("SHADOW_HUB_URL")).or_else(|| prev.as_ref().map(|p| p.url.clone())) else {
        return Err(err_help("usage", "which Hub?", "S0801", &["its address is the one you open in a browser: `shadow hub login <address>`"]));
    };
    let url = hub_url(&typed)?;
    let host = host_of(&url);

    // Already signed in here: say so, and only start over if asked.
    if let Some(p) = &prev
        && p.url == url
        && !force
        && let Ok(r) = client()?.get(format!("{url}/v1/hub/me")).bearer_auth(&p.token).send().await
        && r.status().is_success()
    {
        let me: Value = r.text().await.ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(json!({}));
        eprintln!("{} Already signed in to {host} as {}.", green("✓"), bold(me["handle"].as_str().unwrap_or("?")));
        if !std::io::stdin().is_terminal() || !ask("Sign in as someone else? (y/N) ", false) {
            return Ok(0);
        }
    }
    let Some(me) = sign_in(&url, no_browser).await? else { return Ok(130) };
    let projects = my_projects(&me).await.unwrap_or_default();
    eprintln!("\n{}", next_step(&workspace_root(), &url, &projects));
    Ok(0)
}

/// Sign this terminal in to the Hub at `url`, in the browser. Who it is then, as the Hub says it,
/// or None when they changed their mind.
pub async fn sign_in(url: &str, no_browser: bool) -> R<Option<Value>> {
    let (host, http) = (host_of(url), client()?);
    let (status, start) = post_json(&http, &format!("{url}/v1/hub/device"), json!({ "client": format!("shadow CLI on {}", hostname()) }))
        .await
        .map_err(|e| err("unavailable", format!("can't reach {host}: {e}")))?;
    let (Some(device_code), Some(user_code), 200) = (start["deviceCode"].as_str(), start["userCode"].as_str(), status) else {
        return Err(err(
            "unavailable",
            start.pointer("/error/message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("{host} answered {status}")),
        ));
    };
    let (device_code, user_code) = (device_code.to_string(), user_code.to_string());
    // The page to open is built here from the address you gave, never taken from the server's answer.
    // The code is never put in the link: you type it, so a link someone else sends can't carry theirs.
    let page = format!("{url}/device");
    let deadline = Instant::now() + Duration::from_secs(start["expiresIn"].as_f64().unwrap_or(600.0) as u64);
    let mut interval = Duration::from_secs(start["interval"].as_f64().unwrap_or(2.0).max(1.0) as u64);

    eprintln!("\nYour one-time code: {}\n", bold(&user_code));
    let opened = !no_browser && open_browser(&page);
    if opened {
        eprintln!("Opened {page} in your browser. Type the code there.");
    } else {
        eprintln!("Open {} in a browser and type the code there.", bold(&page));
    }
    eprintln!();
    let left = || mmss(deadline.saturating_duration_since(Instant::now()).as_millis() as i64);
    eprintln!("Waiting for you to confirm in your browser {}", dim(&format!("· {} left · Ctrl-C to cancel", left())));
    let expired = || err("auth", "The code expired before anyone confirmed it. Run shadow hub login again.");
    let mut backoff = Duration::ZERO;
    let poll = async {
        loop {
            if Instant::now() > deadline {
                return Err(expired());
            }
            tokio::time::sleep(interval + backoff).await;
            let (status, r) = match post_json(&http, &format!("{url}/v1/hub/device/token"), json!({ "deviceCode": device_code })).await {
                Ok(x) => x,
                Err(_) => {
                    // The network blinked: keep the code, wait longer each time, up to 30 s.
                    backoff = if backoff.is_zero() { Duration::from_secs(2) } else { (backoff * 2).min(Duration::from_secs(30)) };
                    eprintln!("Can't reach {host}, trying again in {} s", (interval + backoff).as_secs());
                    continue;
                }
            };
            if status == 200
                && let Some(token) = r["token"].as_str()
            {
                return Ok(token.to_string());
            }
            backoff = Duration::ZERO;
            match r["error"].as_str().unwrap_or("") {
                "authorization_pending" => continue,
                "slow_down" => {
                    interval = (interval + Duration::from_secs(5)).max(Duration::from_secs(r["interval"].as_f64().unwrap_or(0.0) as u64));
                    continue;
                }
                "access_denied" => {
                    return Err(err("auth", "Sign-in was denied in the browser. If that wasn't you, nothing was shared; run shadow hub login to try again."));
                }
                "expired_token" => return Err(expired()),
                _ => {}
            }
            if status == 429 || status >= 500 {
                backoff = if backoff.is_zero() { Duration::from_secs(2) } else { (backoff * 2).min(Duration::from_secs(30)) };
                continue;
            }
            let why = r["error_description"]
                .as_str()
                .or_else(|| r.pointer("/error/message").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| format!("{host} answered {status}"));
            return Err(err("auth", why));
        }
    };
    let token = tokio::select! {
        t = poll => t?,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("Cancelled. Nothing was signed in.");
            return Ok(None);
        }
    };
    let me: Value = http
        .get(format!("{url}/v1/hub/me"))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| err("unavailable", e.to_string()))?
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(json!({}));
    let handle = me["handle"].as_str().unwrap_or("").to_string();
    let vault = write_hub_session(url, &token, &handle)?;
    eprintln!("{} Signed in to {host} as {}.", green("✓"), bold(&handle));
    eprintln!("{}", dim(&format!("  Your session is kept in {vault}.")));
    Ok(Some(me))
}

/// What to do in this folder, for someone signed in to the Hub at `url` with these projects.
fn next_step(root: &Path, url: &str, projects: &[String]) -> String {
    let store = read_config(root).get("store").and_then(Value::as_str).map(str::to_string);
    if let Some(s) = &store {
        return match s.strip_prefix(&format!("{url}/p/")) {
            Some(slug) => format!("{} uses {}\n  {url}/{slug}", folder_of(root), bold(slug)),
            None => format!("{} uses {s}", folder_of(root)),
        };
    }
    let name = folder_project(root).unwrap_or_else(|| "<name>".into());
    if root.join("store").exists() {
        return format!("{} keeps its code on this machine. To put it on the Hub:\n  shadow hub project create {name}", folder_of(root));
    }
    // Files without a store came with git, say. Who has none gets a project in a folder of its own.
    let files = root.parent().and_then(|folder| folder.read_dir().ok());
    let files = files.is_some_and(|mut all| all.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "shd"))));
    match projects {
        [] => format!("To make a project in this folder:\n  shadow hub project create {name}"),
        [one] if files => format!("To work on a project in this folder:\n  shadow hub use {one}"),
        _ if files => "To work on one of your projects in this folder:\n  shadow hub use <org>/<project>".into(),
        [one] => format!("To work on your project:\n  shadow clone {one}"),
        _ => "To work on one of your projects:\n  shadow clone <org>/<project>".into(),
    }
}

/// A project name from the name of the folder a workspace is in.
pub fn folder_project(root: &Path) -> Option<String> {
    let root = std::path::absolute(root).ok()?;
    let dir = if root.file_name().is_some_and(|n| n == ".shadow") { root.parent()? } else { &root };
    let name = dir.file_name()?.to_str()?.to_lowercase();
    let words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let name: String = words.join("-").chars().take(39).collect();
    let name = name.trim_end_matches('-').to_string();
    (!name.is_empty()).then_some(name)
}

/// The projects of your organizations, as `<org>/<project>`.
async fn my_projects(me: &Value) -> R<Vec<String>> {
    let mut out = vec![];
    for o in me["orgs"].as_array().into_iter().flatten() {
        let org = o["slug"].as_str().unwrap_or("");
        // A Hub from before its answer named them is asked for each organization.
        let names = match o["projects"].as_array() {
            Some(l) => l.clone(),
            None => hub_api("GET", &format!("/v1/hub/orgs/{}", enc(org)), None).await?["projects"].as_array().cloned().unwrap_or_default(),
        };
        out.extend(names.iter().filter_map(Value::as_str).map(|p| format!("{org}/{p}")));
    }
    Ok(out)
}

/// The project someone means: `<org>/<project>`, a project of their own by its name alone, or the
/// address of its page.
pub fn project_slug(s: &HubSession, name: &str) -> R<String> {
    let own = s.handle.as_deref().unwrap_or_default();
    let hub = named_hub(name);
    let page = hub.as_ref().and_then(|_| address(name)).map(|u| u.path().trim_matches('/').to_string());
    let page = page.as_deref().map(|p| p.strip_prefix("p/").unwrap_or(p));
    let parts: Vec<&str> = page.unwrap_or(name).split('/').collect();
    let (org, project) = match parts[..] {
        [project] if !own.is_empty() && page.is_none() => (own, project),
        [org, project] => (org, project),
        [org, project, ..] if page.is_some() => (org, project),
        _ => ("", ""),
    };
    if !slug_ok(org) || !slug_ok(project) {
        return Err(err_help(
            "usage",
            format!("`{name}` is not a project's name"),
            "S0801",
            &["a project is `<org>/<name>`, or just `<name>` when it is your own: lowercase letters, digits and dashes"],
        ));
    }
    let slug = format!("{org}/{project}");
    if let Some(hub) = hub.filter(|hub| *hub != s.url) {
        let help = format!("sign in there first: `shadow hub login {}`", typed(&hub));
        return Err(err_help("auth", format!("{slug} is on {}, and you are signed in to {}", host_of(&hub), host_of(&s.url)), "S0801", &[&help]));
    }
    Ok(slug)
}

/// The project this folder uses on the Hub you are signed in to.
fn folder_uses(s: &HubSession) -> Option<String> {
    let cfg = read_config(&workspace_root());
    cfg.get("store").and_then(Value::as_str)?.strip_prefix(&format!("{}/p/", s.url)).map(str::to_string)
}

/// The project that a command is about: the one it names, or else the one this folder uses.
pub fn project_of(s: &HubSession, named: Option<&str>, usage: &str) -> R<String> {
    match named {
        Some(n) => project_slug(s, n),
        None => folder_uses(s).ok_or_else(|| err_help("usage", "this folder uses no project: say which", "S0801", &[usage])),
    }
}

/// `shadow hub`: who you are, what this folder uses, and your projects.
async fn status(json: bool) -> R<u8> {
    let Some(s) = read_hub_session() else {
        crate::out(json, "Not signed in to a Hub.\n\n  shadow hub login <address>   sign this terminal in with your passkey", json!({ "signedIn": false }));
        return Ok(0);
    };
    let me = hub_api("GET", "/v1/hub/me", None).await?;
    let handle = me["handle"].as_str().unwrap_or("");
    let projects = my_projects(&me).await?;
    let uses = folder_uses(&s);
    let mut text = format!("{} on {}\n\n{}", bold(handle), s.url, next_step(&workspace_root(), &s.url, &projects));
    if !projects.is_empty() {
        text += &format!("\n\nProjects\n  {}", projects.join("\n  "));
    }
    text += &format!("\n\n{}", dim("shadow hub help   every command"));
    crate::out(json, &text, json!({ "signedIn": true, "hub": s.url, "handle": handle, "project": uses, "projects": projects }));
    Ok(0)
}

/// Refuse a project that isn't there. A Hub answers for one that you can't see as for one that it
/// doesn't have. `command` takes the name of one.
pub async fn can_see(s: &HubSession, slug: &str, command: &str) -> R<()> {
    let Err(e) = hub_api("GET", &format!("/p/{slug}/v1/info"), None).await else { return Ok(()) };
    if e.code != "missing" {
        return Err(e);
    }
    let projects = my_projects(&hub_api("GET", "/v1/hub/me", None).await?).await?;
    let help = match shadow_lang::diagnostics::close_matches(slug, &projects).first() {
        Some(c) => format!("you have one with a similar name: `{command} {c}`"),
        None if command == "shadow clone" => "`shadow hub` lists your projects".into(),
        None => format!("make it with `shadow hub project create {slug}`"),
    };
    Err(err_help("missing", format!("no project {slug} on {}, or not one you can see", host_of(&s.url)), "S0504", &[&help]))
}

/// Point this folder at a project (hublink.rs). One that is new and empty gets its code as files.
async fn use_project(s: &HubSession, slug: &str, own: Own, json: bool) -> R<()> {
    let root = workspace_root();
    let new = !root.exists();
    let linked = link(root.clone(), slug, &format!("{}/p/{slug}", s.url), s.handle.as_deref().unwrap_or_default(), own).await?;
    // A token kept beside the workspace would be used before the session; one that only copies it goes.
    let old = root.join("store-token");
    if std::fs::read_to_string(&old).is_ok_and(|t| t.trim() == s.token) {
        let _ = std::fs::remove_file(&old);
    }
    let wrote = match new && root.parent().is_some_and(is_empty) && has_no_code(&root) {
        true => write_branch(&mut open_workspace(Some(root.clone()), None)?, "main").await?,
        false => Wrote::default(),
    };
    joined(s, slug, &root, &linked, &wrote, Joined { folder: None, branch: "main", new, json })
}

/// How a folder got its project.
pub struct Joined<'a> {
    /// The one that was made for it, as it was named.
    pub folder: Option<&'a str>,
    /// The branch that its files are of.
    pub branch: &'a str,
    /// It had none before.
    pub new: bool,
    pub json: bool,
}

/// Give a folder what a new one starts with, and say what the project has, what came along from the
/// folder and what is in it now.
pub fn joined(s: &HubSession, slug: &str, root: &Path, l: &Linked, wrote: &Wrote, how: Joined<'_>) -> R<()> {
    let page = format!("{}/{slug}", s.url);
    let empty = l.definitions == 0 && l.brought.is_none() && wrote.files.is_empty();
    let started = if how.new { starter::write(root, empty, true)? } else { vec![] };
    if how.json {
        let brought =
            l.brought.as_ref().map(|b| json!({ "definitions": b.definitions, "branches": b.branches, "environments": b.environments, "review": b.to_review }));
        let files: Vec<&str> = wrote.files.iter().map(|(path, _)| path.as_str()).chain(started).collect();
        let mut v = json!({
            "project": slug,
            "page": page,
            "store": format!("{}/p/{slug}", s.url),
            "branch": folder::branch(&read_config(root)),
            "definitions": l.definitions,
            "environments": l.environments,
            "brought": brought,
            "notes": l.notes,
            "files": files,
        });
        if let Some(folder) = how.folder {
            v["folder"] = json!(folder);
        }
        if !wrote.behind.is_empty() {
            v["leftOut"] = wrote.behind.iter().map(|(name, old)| json!({ "name": name, "usesOlder": old })).collect();
        }
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return Ok(());
    }
    if let Some(b) = &l.brought {
        let mut what = match b.definitions {
            0 => vec!["your docs".to_string()],
            1 => vec!["1 definition".into(), "its history".into()],
            n => vec![count(n, "definition"), "their history".into()],
        };
        what.extend(b.branches.iter().filter(|x| *x != "main" && Some(*x) != b.to_review.as_ref()).map(|x| format!("branch {x}")));
        what.extend(b.environments.iter().map(|e| format!("environment {e}")));
        let as_branch = b.to_review.as_ref().map(|r| format!(" as branch {r}")).unwrap_or_default();
        eprintln!("{} Brought {}{as_branch}.", green("✓"), list(&what));
    }
    let envs = match l.environments.as_slice() {
        [] => String::new(),
        [one] => format!(", environment {one}"),
        many => format!(", environments {}", list(many)),
    };
    let there = match l.definitions {
        _ if l.brought.is_some() => ".".into(),
        0 => ". It has no code yet.".into(),
        n => format!(": {} on main{envs}.", count(n, "definition")),
    };
    let here = folder_of(root);
    let away = how.folder.filter(|_| here != "This folder");
    match (how.folder, away) {
        (Some(_), Some(folder)) => eprintln!("{} Cloned {} into {folder}{there}", green("✓"), bold(slug)),
        (Some(_), None) => eprintln!("{} Cloned {} into this folder{there}", green("✓"), bold(slug)),
        _ => eprintln!("{} {here} now uses {}{there}", green("✓"), bold(slug)),
    }
    eprintln!("{}", dim(&format!("  {page}")));
    if l.left {
        eprintln!("  Its own code is still in {}.", root.join("store").display());
    }
    for n in &l.notes {
        eprintln!("  {n}");
    }
    if let Some(b) = l.brought.as_ref().and_then(|b| b.to_review.as_ref()) {
        eprintln!("\nThis folder works on {b} now. To have it reviewed and merged into main:\n  shadow request open \"First code\"");
    }
    let look = Look { branch: Some(folder::branch(&read_config(root)).into()), ..aside() };
    let files = says(&look, how.branch, wrote, starter::rows(&look, &started));
    if !files.is_empty() {
        eprintln!("\n{}", files.join("\n"));
    }
    let on = look.on(how.branch);
    let mut next = vec![];
    next.extend(away.map(|folder| format!("cd {}", quoted(folder))));
    if wrote.files.is_empty() && !empty && has_no_code(root) {
        next.push(format!("shadow pull{on}"));
    } else if wrote.app || empty {
        next.push(format!("shadow dev{on}"));
    }
    match &next[..] {
        [] => {}
        [one] if one.starts_with("shadow pull") => eprintln!("\nIts code as files: {}", bold(one)),
        [one] => eprintln!("\nNext: {}", bold(one)),
        all => eprintln!("\nNext:\n  {}", all.iter().map(|one| bold(one)).collect::<Vec<_>>().join("\n  ")),
    }
    Ok(())
}

// ---------- the operator, over the Hub's API ----------

/// Who acts for the Hub's operator: its address and operator token (shh_..).
struct Operator {
    url: String,
    token: String,
}

/// The operator token, when this command has one: SHADOW_HUB_OPERATOR_TOKEN, or the first line
/// of --operator-token-file (never a flag's value, which other users of the machine can see).
fn operator_token(a: &Args) -> R<Option<String>> {
    if let Some(f) = a.flag("operator-token-file").filter(|f| !f.is_empty() && *f != "true") {
        let t = std::fs::read_to_string(f).map_err(|e| err("io", format!("--operator-token-file {f}: {e}")))?;
        let t = t.lines().next().unwrap_or("").trim().to_string();
        return if t.is_empty() { Err(err("usage", format!("--operator-token-file {f} is empty"))) } else { Ok(Some(t)) };
    }
    Ok(env_var("SHADOW_HUB_OPERATOR_TOKEN").map(|t| t.trim().to_string()))
}

/// The Hub an operator command goes to: --hub-url, else SHADOW_HUB_URL, else the Hub this
/// terminal is signed in to; and the operator token.
fn operator(a: &Args) -> R<Operator> {
    let Some(token) = operator_token(a)? else {
        return Err(err(
            "auth",
            "this needs the Hub's operator token: set SHADOW_HUB_OPERATOR_TOKEN or pass --operator-token-file <file> (the first one is made on the Hub's machine)",
        ));
    };
    let url = a
        .flag("hub-url")
        .filter(|u| *u != "true")
        .map(str::to_string)
        .or_else(|| env_var("SHADOW_HUB_URL"))
        .or_else(|| read_hub_session().map(|s| s.url))
        .unwrap_or_default();
    let url = url.trim_end_matches('/').to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(err("usage", "which Hub? pass --hub-url https://<hub> or set SHADOW_HUB_URL"));
    }
    // The rule every store follows: no plain HTTP except to this machine or a private network.
    shadow_store::http::HttpStore::new(&url, None, env_var("SHADOW_ALLOW_HTTP").as_deref() == Some("1")).map_err(|e| err("config", e.to_string()))?;
    Ok(Operator { url, token })
}

/// `shadow hub operator rotate | plan <org> <plan> | token --project <org>/<project> <principal> |
/// project delete <org>/<project> | org delete <org>`, and `invite` with an operator token: the operator's calls of the Hub's API (docs/hub-api.md).
/// None for anything else.
async fn operator_command(a: &Args) -> R<Option<u8>> {
    let p = |i: usize| a.pos.get(i).map(String::as_str);
    let sub = p(1).unwrap_or("");
    if sub == "operator" && p(2) == Some("rotate") {
        let o = operator(a)?;
        let r = call_api(&o.url, &o.token, "POST", "/v1/hub/operator/rotate", Some(json!({}))).await?;
        let t = r["token"].as_str().unwrap_or_default().to_string();
        // With a token file, the new token goes back into it, not to the terminal.
        if let Some(f) = a.flag("operator-token-file").filter(|f| !f.is_empty() && *f != "true")
            && shadow_deploy::keys::write_private(Path::new(f), &format!("{t}\n")).is_ok()
        {
            eprintln!("The new operator token is in {f}. Every older one stopped working, the one this used too.");
            return Ok(Some(0));
        }
        println!("{t}");
        eprintln!("Every older operator token stopped working, the one this used too. Keep this one somewhere safe.");
        return Ok(Some(0));
    }
    if sub == "plan" {
        let (Some(org), Some(plan)) = (p(2), p(3)) else { return Err(err("usage", "shadow hub plan <org> <free|pro|unlimited>")) };
        let o = operator(a)?;
        call_api(&o.url, &o.token, "POST", "/v1/hub/plan", Some(json!({ "org": org, "plan": plan }))).await?;
        println!("{org} is on the {plan} plan");
        return Ok(Some(0));
    }
    if sub == "project" && p(2) == Some("delete") {
        let usage = || err("usage", "shadow hub project delete <org>/<project> [--yes]   (the Hub's operator, with SHADOW_HUB_OPERATOR_TOKEN)");
        let slug = p(3).ok_or_else(usage)?;
        let (org, name) = slug.split_once('/').ok_or_else(usage)?;
        if org.is_empty() || name.is_empty() || name.contains('/') {
            return Err(usage());
        }
        let o = operator(a)?;
        if !confirmed(a, slug, &format!("This deletes {} on {} for good: its code, environments, data, keys and tokens.", bold(slug), host_of(&o.url)))? {
            return Ok(Some(1));
        }
        let r = call_api(&o.url, &o.token, "DELETE", &format!("/v1/hub/projects/{}/{}", enc(org), enc(name)), Some(json!({ "confirm": slug }))).await?;
        let n = |k: &str| r[k].as_i64().unwrap_or(0);
        eprintln!("{} Deleted {} ({}, {}).", green("✓"), bold(slug), count(n("objects"), "object"), count(n("tokens"), "token"));
        if let Some(b) = r["ownBucket"].as_str() {
            eprintln!("Its objects in its org's own bucket {b} were left there; the Hub no longer keeps that bucket's key.");
        }
        return Ok(Some(0));
    }
    if sub == "org" && p(2) == Some("delete") {
        let usage = || err("usage", "shadow hub org delete <org> [--yes]   (the Hub's operator, with SHADOW_HUB_OPERATOR_TOKEN)");
        let org = p(3).filter(|o| !o.is_empty() && !o.contains('/')).ok_or_else(usage)?;
        let o = operator(a)?;
        if !confirmed(
            a,
            org,
            &format!(
                "This deletes the organization {} on {} for good, with every project in it (code, environments, data, keys, tokens) and its private library registry. Its members keep their accounts.",
                bold(org),
                host_of(&o.url)
            ),
        )? {
            return Ok(Some(1));
        }
        let r = call_api(&o.url, &o.token, "DELETE", &format!("/v1/hub/operator/orgs/{}", enc(org)), Some(json!({ "confirm": org }))).await?;
        let n = |k: &str| r[k].as_i64().unwrap_or(0);
        let projects: Vec<&str> = r["projects"].as_array().map(|l| l.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        eprintln!(
            "{} Deleted {} ({}{}, {}, {}).",
            green("✓"),
            bold(org),
            count(projects.len(), "project"),
            if projects.is_empty() { String::new() } else { format!(": {}", projects.join(", ")) },
            count(n("objects") + n("libraryObjects"), "object"),
            count(n("tokens"), "token")
        );
        eprintln!("{}", dim(&format!("  Its name stays taken, so nobody else can become {org}.")));
        return Ok(Some(0));
    }
    if sub == "token"
        && let Some(project) = a.flag("project")
    {
        let Some(principal) = p(2) else {
            return Err(err("usage", "shadow hub token --project <org>/<project> <agent:name|runtime:name> --scopes read,write [--env dev,..]"));
        };
        let o = operator(a)?;
        let list = |v: &str| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
        let scopes = list(a.flag("scopes").unwrap_or("read,write"));
        let envs = a.flag("env").map(list);
        let mut body = json!({ "project": project, "principal": principal, "scopes": scopes });
        if let Some(e) = &envs {
            body["envs"] = json!(e);
        }
        let r = call_api(&o.url, &o.token, "POST", "/v1/hub/operator/tokens", Some(body)).await?;
        println!("{}", r["token"].as_str().unwrap_or_default());
        let only = match &envs {
            Some(e) => format!("; only {}", e.join(", ")),
            None => "; every environment".into(),
        };
        eprintln!("token for {principal} in {project} ({}{only}). It is shown once.", scopes.join(", "));
        return Ok(Some(0));
    }
    Ok(None)
}

/// There is no undo: a person types the name again; a script says --yes. False: nothing to do.
fn confirmed(a: &Args, name: &str, what: &str) -> R<bool> {
    if a.on("yes") {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(err("usage", format!("deleting {name} can't be undone: run it in a terminal to confirm, or add --yes")));
    }
    eprintln!("{what}");
    eprint!("Type {name} to go ahead: ");
    let mut typed = String::new();
    let _ = std::io::stdin().read_line(&mut typed);
    if typed.trim() != name {
        eprintln!("Nothing was deleted.");
        return Ok(false);
    }
    Ok(true)
}

/// An organization's or a project's name, as the Hub takes them.
pub fn slug_ok(s: &str) -> bool {
    (1..=39).contains(&s.len()) && !s.starts_with('-') && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// The commands a person runs against a Hub. None for the ones that run a Hub instead.
pub async fn hub_account_command(a: &Args) -> R<Option<u8>> {
    let pos = &a.pos;
    let p = |i: usize| pos.get(i).map(String::as_str);
    let sub = p(1).unwrap_or("");
    if sub == "login" {
        return Ok(Some(hub_login(p(2), a.on("no-browser"), a.on("force")).await?));
    }
    if sub == "join" {
        return Ok(Some(crate::joining::hub_join(a).await?));
    }
    if sub == "server" {
        return Ok(Some(crate::machines::server_command(a).await?));
    }
    if sub == "logout" {
        let Some(s) = read_hub_session() else {
            eprintln!("Not signed in to a Shadow Hub.");
            return Ok(Some(0));
        };
        let _ = hub_api("POST", "/v1/hub/signout", None).await;
        clear_hub_session();
        eprintln!("Signed out of {}. The session is gone from this machine and the Hub.", host_of(&s.url));
        return Ok(Some(0));
    }
    if sub.is_empty() && pos.first().map(String::as_str) == Some("hub") {
        return Ok(Some(status(a.on("json")).await?));
    }
    if sub == "token" && matches!(p(2), Some("create" | "ls" | "rm")) && !a.has("dir") {
        return Ok(Some(project_tokens(a).await?));
    }
    // The operator's commands go to the Hub's API, unless --dir names a store's own directory
    // (`shadow hub token --dir`, a single-project store) or --hub-env runs them in the Hub's
    // environment (deprecated).
    let rust_dir = a.has("dir") || env_var("SHADOW_STORE_DIR").is_some();
    if !rust_dir
        && !a.has("hub-env")
        && let Some(code) = operator_command(a).await?
    {
        return Ok(Some(code));
    }
    if sub == "invite" && !a.has("dir") {
        // With an operator token, as the operator: anyone into any org, or an account of their own.
        let op = match operator_token(a)? {
            Some(_) => Some(operator(a)?),
            None => None,
        };
        let api = |method: &'static str, path: String, body: Option<Value>| {
            let op = op.as_ref().map(|o| (o.url.clone(), o.token.clone()));
            async move {
                match op {
                    Some((url, token)) => call_api(&url, &token, method, &path, body).await,
                    None => hub_api(method, &path, body).await,
                }
            }
        };
        if p(2) == Some("ls") {
            let q = p(3).map(|o| format!("?org={}", enc(o))).unwrap_or_default();
            let list = api("GET", format!("/v1/hub/invites{q}"), None).await?;
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                eprintln!("No open invites.");
            }
            for i in list {
                let to = match i["org"].as_str() {
                    Some(o) => format!("{o} as {}", i["role"].as_str().unwrap_or("member")),
                    None => "an account".into(),
                };
                let note = i["note"].as_str().map(|n| format!("  ({n})")).unwrap_or_default();
                println!("{}  {to}  until {}{note}", i["id"].as_str().unwrap_or(""), i["expires"].as_str().unwrap_or("").chars().take(10).collect::<String>());
            }
            return Ok(Some(0));
        }
        if p(2) == Some("rm")
            && let Some(id) = p(3)
        {
            api("DELETE", format!("/v1/hub/invites/{}", enc(id)), None).await?;
            eprintln!("{} Withdrawn. That link no longer works.", green("✓"));
            return Ok(Some(0));
        }
        let org = p(2).or(a.flag("org"));
        if org.is_none() && op.is_none() {
            return Err(err(
                "usage",
                "shadow hub invite <org> [--role member|viewer|admin|owner] [--note who-for] | invite ls [org] | invite rm <id>  (an operator, with SHADOW_HUB_OPERATOR_TOKEN: invite [<org>] for an account of their own or into any org)",
            ));
        }
        let role = a.flag("role").unwrap_or("member");
        let mut body = match org {
            Some(o) => json!({ "org": o, "role": role }),
            None => json!({}),
        };
        if let Some(n) = a.flag("note") {
            body["note"] = json!(n);
        }
        if let Some(d) = a.flag("days") {
            body["days"] = json!(d.parse::<f64>().map_err(|_| err("usage", format!("bad --days {d}")))?);
        }
        let r = api("POST", "/v1/hub/invites".into(), Some(body)).await?;
        println!("{}", r["link"].as_str().unwrap_or(""));
        let until = r["expires"].as_str().unwrap_or("").chars().take(10).collect::<String>();
        let what = match org {
            Some(o) => format!("It makes their account and adds them to {o} as {role}"),
            None => "It makes their account".into(),
        };
        eprintln!("{}", dim(&format!("Send it to one person. {what}; it works once, until {until}.")));
        return Ok(Some(0));
    }
    if sub == "me" || sub == "whoami" {
        let me = hub_api("GET", "/v1/hub/me", None).await?;
        println!("{} on {}", me["handle"].as_str().unwrap_or(""), hub_session()?.url);
        for o in me["orgs"].as_array().cloned().unwrap_or_default() {
            println!("  {:<24} {}", o["slug"].as_str().unwrap_or(""), o["role"].as_str().unwrap_or(""));
        }
        let n = me["newSignIns"].as_u64().unwrap_or(0);
        if n > 0 {
            eprintln!("{}", dim(&format!("{n} other sign-in{} this week. See them with: shadow hub sessions", if n == 1 { "" } else { "s" })));
        }
        return Ok(Some(0));
    }
    if sub == "sessions" {
        if p(2) == Some("rm")
            && let Some(id) = p(3)
        {
            hub_api("DELETE", &format!("/v1/hub/sessions/{}", enc(id)), None).await?;
            eprintln!("{} Signed out that session.", green("✓"));
            return Ok(Some(0));
        }
        if p(2).is_some() {
            return Err(err("usage", "shadow hub sessions | sessions rm <id>"));
        }
        let r = hub_api("GET", "/v1/hub/sessions", None).await?;
        for x in r["sessions"].as_array().cloned().unwrap_or_default() {
            let when = x["created"].as_str().map(|c| c.chars().take(16).collect::<String>().replace('T', " ")).unwrap_or_else(|| "earlier".into());
            println!(
                "{}  {}  {when} UTC  {}{}{}",
                x["id"].as_str().unwrap_or(""),
                if x["kind"].as_str() == Some("cli") { "terminal" } else { "browser " },
                x["client"].as_str().unwrap_or(""),
                x["ip"].as_str().map(|i| format!("  from {i}")).unwrap_or_default(),
                if x["current"].as_bool() == Some(true) { "  (this one)" } else { "" }
            );
        }
        eprintln!("{}", dim("End one with: shadow hub sessions rm <id>"));
        return Ok(Some(0));
    }
    if sub == "org" {
        if p(2) == Some("create")
            && let Some(name) = p(3)
        {
            hub_api("POST", "/v1/hub/orgs", Some(json!({ "slug": name }))).await?;
            println!("created {name}; you are its owner");
            return Ok(Some(0));
        }
        if p(2) == Some("show")
            && let Some(name) = p(3)
        {
            let o = hub_api("GET", &format!("/v1/hub/orgs/{}", enc(name)), None).await?;
            let slug = o["slug"].as_str().unwrap_or("");
            let members: Vec<String> = o["members"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|m| format!("  {:<24} {}", m["handle"].as_str().unwrap_or("null"), m["role"].as_str().unwrap_or("")))
                .collect();
            let projects: Vec<String> =
                o["projects"].as_array().cloned().unwrap_or_default().iter().map(|x| format!("  {slug}/{}", x.as_str().unwrap_or(""))).collect();
            println!(
                "{slug} (you: {})\nmembers:\n{}\nprojects:\n{}",
                o["role"].as_str().unwrap_or(""),
                members.join("\n"),
                if projects.is_empty() { "  (none)".to_string() } else { projects.join("\n") }
            );
            return Ok(Some(0));
        }
        return Err(err("usage", "shadow hub org create <name> | org show <name>"));
    }
    if sub == "member" {
        let (op, org, handle) = (p(2), p(3), p(4));
        let role = a.flag("role").unwrap_or("member");
        if let (Some("add"), Some(org), Some(handle)) = (op, org, handle) {
            hub_api("POST", &format!("/v1/hub/orgs/{}/members", enc(org)), Some(json!({ "handle": handle, "role": role }))).await?;
            println!("{handle} is {role} in {org}");
            return Ok(Some(0));
        }
        if let (Some("rm"), Some(org), Some(handle)) = (op, org, handle) {
            let r = hub_api("DELETE", &format!("/v1/hub/orgs/{}/members/{}", enc(org), enc(handle)), None).await?;
            let n = r["revokedTokens"].as_u64().unwrap_or(0);
            println!("removed {handle} from {org}{}", if n > 0 { format!("; revoked {} issued to them", count(n, "token")) } else { String::new() });
            return Ok(Some(0));
        }
        return Err(err("usage", "shadow hub member add <org> <handle> [--role owner|admin|member|viewer] | member rm <org> <handle>"));
    }
    if sub == "project" && p(2) == Some("create") && !a.has("dir") {
        return Ok(Some(create_project(a, p(3)).await?));
    }
    if sub == "project" && matches!(p(2), None | Some("ls")) {
        let projects = my_projects(&hub_api("GET", "/v1/hub/me", None).await?).await?;
        crate::out(a.on("json"), &projects.join("\n"), json!(projects));
        if projects.is_empty() && !a.on("json") {
            eprintln!("No projects yet. Make one with: shadow hub project create <name>");
        }
        return Ok(Some(0));
    }
    if sub == "project"
        && let Some(v @ ("public" | "private")) = p(2)
        && let Some(slug) = p(3)
    {
        // Who may look at a project's pages: its org (private, the default) or anyone (public).
        let (org, name) = slug.split_once('/').unwrap_or((slug, ""));
        if org.is_empty() || name.is_empty() {
            return Err(err("usage", "shadow hub project public|private <org>/<name>"));
        }
        hub_api("POST", &format!("/v1/hub/orgs/{}/projects/{}/visibility", enc(org), enc(name)), Some(json!({ "visibility": v }))).await?;
        let who = if v == "public" {
            "anyone can see its code, environments and requests; tokens, settings and data stay private"
        } else {
            "only members of its org can see it"
        };
        eprintln!("{} {slug} is {v}: {who}.", green("✓"));
        return Ok(Some(0));
    }
    if sub == "bucket"
        && let Some(slug) = p(3)
    {
        // An org's own bucket for a project. The key comes from the environment, never the command line
        // (which other users of the machine can see), and the Hub never shows it again.
        let (org, name) = slug.split_once('/').unwrap_or((slug, ""));
        let at = format!("/v1/hub/orgs/{}/projects/{}/bucket", enc(org), enc(name));
        match p(2) {
            Some("show") => {
                let b = hub_api("GET", &at, None).await?;
                match b["address"].as_str() {
                    Some(addr) => println!(
                        "{slug} keeps its objects in {addr} (key …{}, set {})",
                        b["keyHint"].as_str().filter(|h| !h.is_empty()).unwrap_or("removed"),
                        b["set"].as_str().unwrap_or("")
                    ),
                    None => println!("{slug} keeps its objects in the Hub's bucket"),
                }
                return Ok(Some(0));
            }
            Some("rm") => {
                println!("{}", hub_api("DELETE", &at, None).await?["message"].as_str().unwrap_or(""));
                return Ok(Some(0));
            }
            Some("set") if p(4).is_some() => {
                let (Some(id), Some(secret)) = (env_var("AWS_ACCESS_KEY_ID"), env_var("AWS_SECRET_ACCESS_KEY")) else {
                    return Err(err("usage", "set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY to a key that reaches only this bucket"));
                };
                let r = hub_api("POST", &at, Some(json!({ "address": p(4), "accessKeyId": id, "secretAccessKey": secret }))).await?;
                println!(
                    "{} now keeps its objects in {} (key …{}). The Hub stores the key sealed and won't show it again.",
                    r["project"].as_str().unwrap_or(""),
                    r["address"].as_str().unwrap_or(""),
                    r["keyHint"].as_str().unwrap_or("")
                );
                return Ok(Some(0));
            }
            _ => return Err(err("usage", "shadow hub bucket set <org>/<project> <bucket address> | bucket show <org>/<project> | bucket rm <org>/<project>")),
        }
    }
    if sub == "registry"
        && let Some(name) = p(2)
    {
        // Use the Hub's public registry, or an org's private one, for `shadow lib` in this workspace.
        let s = hub_session()?;
        if !slug_ok(name) {
            return Err(err("usage", "shadow hub registry public | shadow hub registry <org>"));
        }
        let root = workspace_root();
        let mut cfg = read_config(&root);
        let reg = format!("{}/r/{name}", s.url);
        cfg.insert("registry".into(), json!(reg));
        write_config(&root, &cfg)?;
        println!("shadow lib now uses {reg}{}", if name == "public" { String::new() } else { format!(" (private to {name})") });
        return Ok(Some(0));
    }
    if sub == "use" {
        let s = hub_session()?;
        let Some(name) = p(2) else {
            let projects = my_projects(&hub_api("GET", "/v1/hub/me", None).await?).await?;
            let known =
                if projects.is_empty() { "you have none yet: `shadow hub project create <name>`".into() } else { format!("yours: {}", projects.join(", ")) };
            return Err(err_help("usage", "which project? `shadow hub use <org>/<project>`", "S0801", &[&known]));
        };
        let slug = project_slug(&s, name)?;
        let own = match a.flag("bring") {
            Some("true") => {
                return Err(err_help("usage", "--bring takes the name of the branch to make", "S0801", &[&format!("`shadow hub use {slug} --bring my-work`")]));
            }
            Some(b) => Own::As(b.to_string()),
            None if a.on("leave") => Own::Leave,
            None => Own::Ask,
        };
        can_see(&s, &slug, "shadow hub use").await?;
        use_project(&s, &slug, own, a.on("json")).await?;
        return Ok(Some(0));
    }
    if sub == "open" {
        let s = hub_session()?;
        let slug = match p(2) {
            Some(n) => Some(project_slug(&s, n)?),
            None => folder_uses(&s),
        };
        let page = match slug {
            Some(slug) => format!("{}/{slug}", s.url),
            None => s.url,
        };
        if a.on("no-browser") || !open_browser(&page) {
            println!("{page}");
        }
        return Ok(Some(0));
    }
    Ok(None)
}

/// `shadow hub project create [<name>]`: make a project, named after this folder unless a name is
/// given, and switch the folder to it with the code it has.
async fn create_project(a: &Args, name: Option<&str>) -> R<u8> {
    let s = hub_session()?;
    let json = a.on("json");
    let root = workspace_root();
    let Some(name) = name.map(str::to_string).or_else(|| folder_project(&root)) else {
        return Err(err("usage", "shadow hub project create [<org>/]<name>"));
    };
    let slug = project_slug(&s, &name)?;
    let (org, project) = slug.split_once('/').unwrap_or_default();
    let r = hub_api("POST", &format!("/v1/hub/orgs/{}/projects", enc(org)), Some(json!({ "name": project }))).await?;
    let slug = r["project"].as_str().unwrap_or(&slug).to_string();
    let page = format!("{}/{slug}", s.url);
    if !json {
        eprintln!("{} Created {}.", green("✓"), bold(&slug));
    }
    let uses = read_config(&root).get("store").and_then(Value::as_str).map(str::to_string);
    let elsewhere = env_var("SHADOW_STORE").or(uses).filter(|_| !a.on("link"));
    // Not in the home folder: what is made there is a project's name, not a place to keep it.
    let at_home = root.parent() == Some(home().as_path()) && !root.exists();
    if a.on("no-link") || elsewhere.is_some() || at_home {
        if json {
            println!("{}", serde_json::to_string_pretty(&json!({ "project": slug, "page": page })).unwrap_or_default());
            return Ok(0);
        }
        if let Some(e) = elsewhere {
            eprintln!("  {} still uses {e}.", folder_of(&root));
        }
        eprintln!("\nTo work on it:\n  shadow clone {slug}\n{}", dim(&format!("  {page}")));
        return Ok(0);
    }
    match use_project(&s, &slug, Own::Ask, json).await {
        Ok(_) => Ok(0),
        Err(mut e) => {
            e.help.push(shadow_core::error::Help::msg(format!("{slug} is made. To carry on from here: `shadow hub use {slug}`")));
            Err(e)
        }
    }
}

/// `shadow hub token create|ls|rm`: a project's tokens, for agents and servers.
async fn project_tokens(a: &Args) -> R<u8> {
    let usage = "shadow hub token create [<org>/<project>] <agent:name|runtime:name> [--scopes read,write] [--env dev,staging] | token ls [<org>/<project>] | token rm [<org>/<project>] <id>";
    let s = hub_session()?;
    let json = a.on("json");
    let op = a.pos.get(2).map(String::as_str).unwrap_or("");
    let mut rest: Vec<&str> = a.pos.iter().skip(3).map(String::as_str).collect();
    // The project comes first when it is named; else it is the one this folder uses.
    let named = match (op, &rest[..]) {
        ("ls", [_]) | (_, [_, _]) => Some(rest.remove(0)),
        _ => a.flag("project"),
    };
    let slug = project_of(&s, named, usage)?;
    let (org, project) = slug.split_once('/').unwrap_or_default();
    let at = format!("/v1/hub/orgs/{}/projects/{}/tokens", enc(org), enc(project));
    let words = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    match (op, &rest[..]) {
        ("ls", []) => {
            let l = hub_api("GET", &at, None).await?;
            let rows: Vec<String> = l
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    let envs = words(&t["envs"]);
                    format!(
                        "{}  {:<20} {}  {}",
                        t["id"].as_str().unwrap_or(""),
                        t["principal"].as_str().unwrap_or(""),
                        words(&t["scopes"]).join(","),
                        if envs.is_empty() { "every environment".into() } else { envs.join(",") }
                    )
                })
                .collect();
            if rows.is_empty() && !json {
                eprintln!("No tokens in {slug}.");
                return Ok(0);
            }
            crate::out(json, &rows.join("\n"), l);
            Ok(0)
        }
        ("rm", [id]) => {
            hub_api("DELETE", &format!("{at}/{}", enc(id)), None).await?;
            crate::out(json, &format!("{} That token no longer works.", green("✓")), json!({ "removed": id }));
            Ok(0)
        }
        ("create", [principal]) => {
            let runtime = principal.starts_with("runtime:");
            let split = |v: &str| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
            let scopes = split(a.flag("scopes").unwrap_or(if runtime { "runtime" } else { "read,write" }));
            let envs = a.flag("env").map(split).unwrap_or_default();
            let mut body = json!({ "principal": principal, "scopes": scopes });
            if !envs.is_empty() {
                body["envs"] = json!(envs);
            }
            let r = hub_api("POST", &at, Some(body)).await?;
            let token = r["token"].as_str().unwrap_or_default();
            let store = format!("{}/p/{slug}", s.url);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "token": token, "store": store, "principal": principal, "scopes": scopes, "envs": envs }))
                        .unwrap_or_default()
                );
                return Ok(0);
            }
            println!("{token}");
            let only = if envs.is_empty() { String::new() } else { format!(", only in {}", list(&envs)) };
            eprintln!("{} A token for {principal} in {slug} ({}{only}). It is shown once.", green("✓"), scopes.join(", "));
            eprintln!("\nWhere {principal} runs, set:\n  SHADOW_STORE={store}\n  SHADOW_STORE_TOKEN=<the token>\n  SHADOW_AS={principal}");
            Ok(0)
        }
        _ => Err(err("usage", usage)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hubs_address_is_taken_as_people_write_it() {
        let at = |s: &str| hub_address(s).unwrap_or_else(|| "none".into());
        assert_eq!(at("hub.example.com"), "https://hub.example.com");
        assert_eq!(at(" https://hub.example.com/ "), "https://hub.example.com");
        assert_eq!(at("https://hub.example.com/ada/notes?x=1"), "https://hub.example.com");
        assert_eq!(at("localhost:8080"), "http://localhost:8080");
        assert_eq!(at("127.0.0.1:7070/signin"), "http://127.0.0.1:7070");
        assert_eq!(at("[::1]:7070"), "http://[::1]:7070");
        assert_eq!(at("localhost.example.com"), "https://localhost.example.com");
        assert_eq!(at("http://10.0.0.4:7070"), "http://10.0.0.4:7070");
        for bad in ["", "ftp://hub.example.com", "a b"] {
            assert_eq!(at(bad), "none", "{bad}");
        }
    }

    #[test]
    fn a_project_is_named_in_full_by_its_name_or_by_its_page() {
        let s = HubSession { url: "https://hub.test".into(), token: "t".into(), handle: Some("ada".into()), vault: String::new() };
        let of = |n: &str| project_slug(&s, n).unwrap_or_else(|_| "none".into());
        assert_eq!(of("acme/site"), "acme/site");
        assert_eq!(of("notes"), "ada/notes");
        assert_eq!(of("https://hub.test/acme/site"), "acme/site");
        assert_eq!(of("https://hub.test/acme/site/requests/4"), "acme/site");
        assert_eq!(of("https://hub.test/p/acme/site/"), "acme/site");
        for bad in ["", "acme/", "acme/site/extra", "Acme/site", "-x", "https://hub.test/acme", "https://else.test/acme/site"] {
            assert_eq!(of(bad), "none", "{bad}");
        }
    }

    #[test]
    fn a_project_is_named_after_its_folder() {
        let of = |p: &str| folder_project(Path::new(p)).unwrap_or_default();
        assert_eq!(of("/work/My Notes_2/.shadow"), "my-notes-2");
        assert_eq!(of("/work/shop"), "shop");
        assert_eq!(of("/work/日本/.shadow"), "");
    }
}
