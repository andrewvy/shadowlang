//! `shadow hub server`: the machines that run a project's environments, for its admins. What happens
//! on such a machine is `shadow hub join` (joining.rs): `add` has it run there over SSH, or gives
//! the line to run.

use crate::hubaccount::{client, enc, green, hub_api, hub_session, project_of, red, server_name};
use crate::hublink::list;
use crate::servers::{self, Server, Wanted};
use crate::workspace::{DEV_ENV, R, err, err_help, workspace_root};
use crate::{Args, env_key_path, format, joining, out};
use serde::Deserialize;
use serde_json::{Value, json};
use shadow_core::short_hash;
use shadow_deploy::secrets::key_opens;
use shadow_deploy::util::{count, now_ms, parse_iso};
use shadow_server::HEALTH_PATH;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "shadow hub server add [<user@host>] [--env prod] | server ls | server update <user@host> | server rm <name>, for this folder's project or --project <org>/<project>";
/// Where a server gets `shadow` from. It also joins it, and starts its services again after an update.
const INSTALLER: &str = "https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.sh";
/// The options that go on to `shadow hub join`, besides `--config` and the switches.
const PASSED_ON: &[&str] = &["name", "port", "host", "db", "data", "client-ip-header", "dir"];
/// How long the line to run on a server works.
const LINE_WORKS: Duration = Duration::from_secs(15 * 60);
/// From a server's join to its first word about what it runs.
const STARTING: Duration = Duration::from_secs(60);

pub async fn server_command(a: &Args) -> R<u8> {
    let at = |i: usize| a.pos.get(i).map(String::as_str);
    match (at(2), at(3), at(4)) {
        (Some("add"), host, None) => add(a, host).await,
        (Some("ls") | None, None, None) => ls(a).await,
        (Some("update"), Some(host), None) => Ssh::to(host, a.flag("ssh-key"))?.run(&installer("update", None)),
        (Some("rm"), Some(name), None) => rm(a, name).await,
        _ => Err(err("usage", USAGE)),
    }
}

/// A project on the Hub that this terminal is signed in to.
struct Project {
    hub: String,
    /// `<org>/<project>`.
    slug: String,
}

/// What a server signs in with.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    id: String,
    principal: String,
    envs: Vec<String>,
    last_used: Option<String>,
}

impl Token {
    /// The server that has it.
    fn name(&self) -> &str {
        self.principal.trim_start_matches("runtime:")
    }
}

impl Project {
    fn of(a: &Args) -> R<Project> {
        let s = hub_session()?;
        let slug = project_of(&s, a.flag("project"), USAGE)?;
        Ok(Project { hub: s.url, slug })
    }

    /// What the Hub itself has about it.
    fn api(&self, path: &str) -> String {
        let (org, project) = self.slug.split_once('/').unwrap_or_default();
        format!("/v1/hub/orgs/{}/projects/{}{path}", enc(org), enc(project))
    }

    async fn tokens(&self) -> R<Vec<Token>> {
        let mut all: Vec<Token> = read(hub_api("GET", &self.api("/tokens"), None).await?)?;
        all.retain(|t| t.principal.starts_with("runtime:"));
        Ok(all)
    }

    async fn envs(&self) -> R<Vec<Env>> {
        read(hub_api("GET", &format!("/p/{}/v1/deploy/envs", self.slug), None).await?["envs"].take())
    }

    /// The servers with one of these tokens that run `env` now.
    async fn servers(&self, env: &str, tokens: &[Token]) -> R<Vec<Server>> {
        let got = hub_api("GET", &format!("/p/{}/v1/deploy/servers?env={}", self.slug, enc(env)), None).await?;
        Ok(servers::read(not_removed(&got["servers"], tokens)).unwrap_or_default())
    }
}

/// The Hub's list without those that were removed: it goes on with them for some seconds.
fn not_removed(servers: &Value, tokens: &[Token]) -> Value {
    let stays = |by: &str| !by.starts_with("runtime:") || tokens.iter().any(|t| t.principal == by);
    servers.as_array().into_iter().flatten().filter(|s| s["by"].as_str().is_some_and(stays)).cloned().collect()
}

/// An environment, and the servers that run it now.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Env {
    #[serde(flatten)]
    wants: Wanted,
    /// The fingerprint of the key that its secrets are sealed to.
    secrets_key: Option<String>,
    #[serde(default)]
    servers: Value,
}

fn read<T: serde::de::DeserializeOwned>(v: Value) -> R<T> {
    serde_json::from_value(v).map_err(|e| err("internal", format!("the Hub's answer can't be read: {e}")))
}

// ---------- add ----------

async fn add(a: &Args, host: Option<&str>) -> R<u8> {
    let p = Project::of(a)?;
    let env = environment(&p, a.flag("env")).await?;
    match host {
        Some(host) => over_ssh(a, &p, &env, host).await,
        None => by_hand(a, &p, &env).await,
    }
}

/// The environment to serve: the one that is named, or the only one besides `dev`.
async fn environment(p: &Project, named: Option<&str>) -> R<Env> {
    let mut all = p.envs().await?;
    let names = |all: &[Env]| list(&all.iter().map(|e| e.wants.env.clone()).collect::<Vec<_>>());
    if let Some(name) = named {
        let has = names(&all);
        return all
            .into_iter()
            .find(|e| e.wants.env == name)
            .ok_or_else(|| err_help("missing", format!("{} has no environment {name}, only {has}", p.slug), "S0801", &["`shadow env create` makes one"]));
    }
    all.retain(|e| e.wants.env != DEV_ENV);
    match all.len() {
        1 => Ok(all.remove(0)),
        0 => Err(err_help("missing", format!("{} has no environment for a server yet", p.slug), "S0801", &["`shadow env create prod` makes one"])),
        _ => Err(err_help("usage", format!("which environment? {} has {}", p.slug, names(&all)), "S0801", &["name it: `--env prod`"])),
    }
}

/// Each of its options as it goes on to `shadow hub join`.
fn passed_on(a: &Args) -> Vec<String> {
    let mut args: Vec<String> = PASSED_ON.iter().filter_map(|f| Some([format!("--{f}"), a.flag(f)?.to_string()])).flatten().collect();
    args.extend(a.all("config").iter().flat_map(|c| ["--config".to_string(), c.clone()]));
    args.extend(["no-service", "force"].iter().filter(|f| a.on(f)).map(|f| format!("--{f}")));
    args
}

/// Servers whose databases aren't the same have rows that aren't either: what to say about one
/// more of them for `env`. None: it is the first, or it shares its rows with the others.
fn apart(env: &str, here: &[Server], db: Option<&str>) -> Option<String> {
    let own = db.is_none_or(|u| u.starts_with("sqlite:"));
    let on_disk = here.iter().find(|s| s.shared == Some(false));
    let shares = here.iter().find(|s| s.shared == Some(true));
    match (on_disk, shares) {
        (Some(s), _) => Some(format!("{} serves {env} with its rows on its own disk, so another server would have other rows", s.name)),
        (None, Some(s)) if own => Some(format!("{} serves {env} with its rows in a database, so a server without `--db` would have other rows", s.name)),
        _ => None,
    }
}

async fn join_token(p: &Project, env: &str) -> R<Value> {
    hub_api("POST", &p.api(&format!("/envs/{}/join", enc(env))), Some(json!({}))).await
}

/// A line for someone to run on the server, and what became of it.
async fn by_hand(a: &Args, p: &Project, env: &Env) -> R<u8> {
    let (name, before) = (&env.wants.env, p.tokens().await?);
    let here = p.servers(name, &before).await?;
    let j = join_token(p, name).await?;
    let more = passed_on(a);
    // The Hub's own line is the short one.
    let line = if more.is_empty() {
        j["install"].as_str().unwrap_or_default().to_string()
    } else {
        let args = [vec![j["token"].as_str().unwrap_or_default().to_string(), "--hub".into(), p.hub.clone()], more].concat();
        format!("curl -fsSL {INSTALLER} | sh -s -- join {}", args.iter().map(|x| quoted(x)).collect::<Vec<_>>().join(" "))
    };
    if a.on("json") {
        out(true, "", json!({ "project": p.slug, "env": name, "install": line, "expires": j["expires"] }));
        return Ok(0);
    }
    if let Some(apart) = apart(name, &here, a.flag("db")) {
        eprintln!("{} {apart}.\n  Servers that share an app share its database: add each with the same `--db postgres://..`\n", red("!"));
    }
    eprintln!("Run this on the server, for {name} of {}. It works once, for 15 minutes:\n", p.slug);
    println!("  {line}\n");
    if a.on("no-wait") || !std::io::stderr().is_terminal() {
        return Ok(0);
    }
    eprintln!("Waiting for the server. Ctrl-C ends the wait, not the line.");
    let t0 = Instant::now();
    let new = loop {
        if let Some(new) = joined(p, name, &before).await? {
            break new;
        }
        if t0.elapsed() > LINE_WORKS {
            return Err(err_help("auth", "nobody used the line while it worked", "S0801", &["`shadow hub server add` makes another one"]));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    let wants = &env.wants;
    let known = |s: &Server| s.is_on(wants) || s.stays(wants).is_some();
    let mut s = says(p, wants, &new, STARTING, known).await?;
    if s.as_ref().is_some_and(Server::is_keyless) {
        let mine = secrets_key(a, env)?.map(|_| format!(" It is here: {}", env_key_path(&workspace_root(), name).display()));
        println!("{} {} needs the key that opens the secrets of {name}.{}", red("!"), new.name(), mine.unwrap_or_default());
        s = says(p, wants, &new, LINE_WORKS, |s| known(s) && !s.is_keyless()).await?;
    }
    match s {
        Some(s) => {
            println!("{} {}", if s.is_on(wants) { green("✓") } else { red("!") }, servers::line(&s, wants));
            from_here(&s, None).await;
        }
        None => println!("{} {} joined. `shadow hub server ls` says when it runs {name}", green("✓"), new.name()),
    }
    Ok(0)
}

/// The new token among them: the one of the server that just joined `env`.
async fn joined(p: &Project, env: &str, before: &[Token]) -> R<Option<Token>> {
    let new = |t: &Token| t.envs.iter().any(|e| e == env) && !before.iter().any(|b| b.id == t.id);
    Ok(p.tokens().await?.into_iter().find(new))
}

/// The server with this new token, once what it says is `enough`. None: not in this time.
async fn says(p: &Project, wants: &Wanted, new: &Token, within: Duration, enough: impl Fn(&Server) -> bool) -> R<Option<Server>> {
    let (t0, mut started) = (Instant::now(), false);
    while t0.elapsed() < within {
        // Until it asks for something itself, a server of that name is the one from before.
        started = started || p.tokens().await?.iter().any(|t| t.id == new.id && t.last_used.is_some());
        let here = if started { p.servers(&wants.env, std::slice::from_ref(new)).await? } else { vec![] };
        if let Some(s) = here.into_iter().find(|s| s.by == new.principal && enough(s)) {
            return Ok(Some(s));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(None)
}

/// Whether people get to it: on its address, or where `ssh` found it.
async fn from_here(s: &Server, ssh: Option<String>) {
    let Some(at) = s.at.clone() else { return };
    let other = ssh.and_then(|host| {
        let mut u = url::Url::parse(&at).ok()?;
        u.set_host(Some(&host)).ok()?;
        Some(u.as_str().trim_end_matches('/').to_string())
    });
    for at in [Some(at.clone()), other].into_iter().flatten() {
        if answers(&at).await {
            println!("{} {at} answers from here", green("✓"));
            return;
        }
    }
    let port = url::Url::parse(&at).ok().and_then(|u| u.port_or_known_default()).unwrap_or(80);
    println!("{} {at} doesn't answer from here. Let port {port} in: a cloud's machines have a firewall of their own", red("!"));
}

async fn answers(at: &str) -> bool {
    let Ok(http) = client() else { return false };
    let Ok(r) = http.get(format!("{at}{HEALTH_PATH}")).timeout(Duration::from_secs(5)).send().await else { return false };
    // Not a proxy on the way that says it can't be reached.
    r.text().await.ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v["env"].is_string())
}

// ---------- over SSH ----------

async fn over_ssh(a: &Args, p: &Project, env: &Env, host: &str) -> R<u8> {
    let name = &env.wants.env;
    let ssh = Ssh::to(host, a.flag("ssh-key"))?;
    let key = secrets_key(a, env)?;
    let before = p.tokens().await?;
    eprintln!("{name} of {} on {host}", p.slug);

    // First what it is called, so nothing is used up when `ssh` can't get in.
    let said = ssh.ask("uname -n", "")?;
    let called = server_name(Some(a.flag("name").or(said.trim().split('.').next()).unwrap_or(host)));
    let others: Vec<Server> = p.servers(name, &before).await?.into_iter().filter(|s| s.by != format!("runtime:{called}")).collect();
    if let Some(apart) = apart(name, &others, a.flag("db")).filter(|_| !a.on("force")) {
        let share = "servers that share an app share its database: add each with the same `--db postgres://..`";
        return Err(err_help("usage", apart, "S0801", &[share, "`--force` adds it all the same, to move the app there for example"]));
    }

    // The key goes along where no list of processes shows it.
    let file = format!("\"$HOME/.shadow-{name}.key\"");
    if let Some(key) = &key {
        ssh.ask(&format!("umask 077; cat > {file}"), key)?;
    }
    let token = join_token(p, name).await?["token"].as_str().unwrap_or_default().to_string();
    let mut join = [vec![token, "--hub".into(), p.hub.clone()], passed_on(a)].concat();
    if a.flag("name").is_none() {
        join.extend(["--name".into(), called]);
    }
    let join = join.iter().map(|x| quoted(x)).collect::<Vec<_>>().join(" ");
    let code = ssh.run(&installer(&format!("join {join}"), key.is_some().then_some(&file)))?;
    if code != 0 {
        return Ok(code);
    }
    let new = joined(p, name, &before).await?.ok_or_else(|| err("internal", format!("{host} didn't join, though its command says so")))?;
    if let Some(s) = says(p, &env.wants, &new, STARTING, |s| s.is_on(&env.wants) || s.stays(&env.wants).is_some()).await? {
        println!();
        from_here(&s, ssh.address()).await;
    }
    Ok(0)
}

/// The installer as it runs on a server, with a key that is gone afterwards.
fn installer(does: &str, key: Option<&String>) -> String {
    let mut lines = vec![format!("s=$(if command -v curl >/dev/null 2>&1; then curl -fsSL {INSTALLER}; else wget -qO- {INSTALLER}; fi) || exit 1")];
    let mut last = format!("printf '%s\\n' \"$s\" | sh -s -- {does}");
    if let Some(file) = key {
        lines.insert(0, format!("trap 'rm -f {file}' EXIT\ntrap 'exit 130' HUP INT TERM"));
        last += &format!(" --env-key-file {file}");
    }
    lines.push(last);
    lines.join("\n")
}

/// The key that opens the environment's secrets, if it has some and the key is here: the one that is
/// named, or the one that `shadow secret keygen` left in this folder.
fn secrets_key(a: &Args, env: &Env) -> R<Option<String>> {
    let Some(sealed_to) = &env.secrets_key else { return Ok(None) };
    if let Some(f) = a.flag("env-key-file") {
        let key = std::fs::read_to_string(f).map_err(|e| err("usage", format!("--env-key-file {f}: {e}")))?;
        return if key_opens(&key, sealed_to) {
            Ok(Some(key))
        } else {
            Err(err("usage", format!("--env-key-file {f} isn't the key of {}'s secrets", env.wants.env)))
        };
    }
    Ok(std::fs::read_to_string(env_key_path(&workspace_root(), &env.wants.env)).ok().filter(|k| key_opens(k, sealed_to)))
}

/// A machine that `ssh` gets to. The connection stays open from one command to the next, so a
/// password is asked for once.
struct Ssh {
    host: String,
    key: Option<String>,
    /// The folder with the connection's socket.
    open: Option<PathBuf>,
}

impl Ssh {
    fn to(host: &str, key: Option<&str>) -> R<Ssh> {
        if host.starts_with('-') || host.chars().any(char::is_whitespace) {
            return Err(err("usage", format!("`{host}` is not a machine that `ssh` gets to, such as root@203.0.113.7")));
        }
        // A socket's path has little room, and the folder for temporary files can be far down.
        #[cfg(unix)]
        let open = {
            use std::os::unix::fs::DirBuilderExt;
            let dir = PathBuf::from(format!("/tmp/shadow-ssh-{}-{}", std::process::id(), now_ms()));
            std::fs::DirBuilder::new().mode(0o700).create(&dir).ok().map(|_| dir)
        };
        #[cfg(not(unix))]
        let open = None;
        Ok(Ssh { host: host.into(), key: key.map(str::to_string), open })
    }

    fn command(&self) -> Command {
        let mut c = Command::new("ssh");
        c.args(["-o", "ConnectTimeout=20"]);
        if let Some(k) = &self.key {
            c.args(["-i", k]);
        }
        if let Some(dir) = &self.open {
            c.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60", "-o"]).arg(format!("ControlPath={}/s", dir.display()));
        }
        c
    }

    fn there(&self, mut c: Command, script: &str) -> Command {
        c.arg("--").arg(&self.host).arg(format!("sh -c {}", quoted(script)));
        c
    }

    /// What this prints there, given `input`.
    fn ask(&self, script: &str, input: &str) -> R<String> {
        let mut child = self.there(self.command(), script).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| err("io", format!("ssh: {e}")))?;
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(input.as_bytes());
        }
        let o = child.wait_with_output().map_err(|e| err("io", format!("ssh: {e}")))?;
        if !o.status.success() {
            return Err(err_help("unavailable", format!("ssh didn't get in to {}", self.host), "S0801", &["`ssh` to it has to work here first"]));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }

    /// Runs this there, for the person to see and to answer (`sudo` may ask for a password).
    fn run(&self, script: &str) -> R<u8> {
        let mut c = self.command();
        if std::io::stdin().is_terminal() {
            c.args(["-t", "-o", "LogLevel=ERROR"]);
        }
        let status = self.there(c, script).stdout(std::io::stderr()).status().map_err(|e| err("io", format!("ssh: {e}")))?;
        Ok(status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1))
    }

    /// The host that a name of someone's `ssh` settings stands for.
    fn address(&self) -> Option<String> {
        let o = Command::new("ssh").args(["-G", "--", &self.host]).stderr(Stdio::null()).output().ok()?;
        String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("hostname ")).map(|h| h.trim().to_string())
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        if let Some(dir) = &self.open {
            let _ = self.command().args(["-O", "exit", "--", &self.host]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// One word for a shell.
fn quoted(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if !s.is_empty() && s.chars().all(plain) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

// ---------- ls and rm ----------

async fn ls(a: &Args) -> R<u8> {
    let p = Project::of(a)?;
    let (mut tokens, mut envs) = (p.tokens().await?, p.envs().await?);
    envs.retain(|e| a.flag("env").is_none_or(|only| only == e.wants.env));
    // One that joined again is there once, as it was seen last.
    tokens.sort_by(|a, b| b.last_used.cmp(&a.last_used));
    let (mut rows, mut all, mut old) = (vec![], vec![], false);
    for e in &envs {
        let run = not_removed(&e.servers, &tokens);
        let (env, here) = (&e.wants.env, servers::read(run.clone()).unwrap_or_default());
        for s in &here {
            let note = match s.stays(&e.wants) {
                _ if s.is_on(&e.wants) => String::new(),
                Some(why) => why,
                None if s.shared.is_none() => "its shadow is too old to say what it runs".into(),
                None if s.ns.is_none() => "is starting".into(),
                None => "is getting a newer one ready".into(),
            };
            old = old || s.is_too_old();
            let runs = s.ns.as_deref().map(short_hash).unwrap_or_default();
            rows.push(vec![s.name.clone(), env.clone(), runs, s.at.clone().unwrap_or_default(), note]);
        }
        all.extend(run.as_array().into_iter().flatten().map(|s| with(s, json!({ "env": env, "running": true }))));
        let mut named: Vec<&str> = here.iter().map(|s| s.by.as_str()).collect();
        for t in tokens.iter().filter(|t| t.envs.is_empty() || t.envs.contains(env)) {
            if named.contains(&t.principal.as_str()) {
                continue;
            }
            named.push(&t.principal);
            let name = t.name();
            let seen = t.last_used.as_deref().and_then(parse_iso).map(|at| format!("last seen {}", ago(now_ms() - at)));
            rows.push(vec![name.into(), env.clone(), String::new(), String::new(), seen.unwrap_or_else(|| "never seen".into())]);
            all.push(json!({ "name": name, "by": t.principal, "env": env, "running": false, "lastSeen": t.last_used }));
        }
    }
    let mut text = if rows.is_empty() { format!("{} has no server. `shadow hub server add` adds one.", p.slug) } else { format::table(&rows) };
    if old {
        text += &format!(
            "\n\n`shadow hub server update <user@host>` brings a server's shadow up to date, and so does this line on it:\n\n  curl -fsSL {INSTALLER} | sh -s -- update"
        );
    }
    out(a.on("json"), &text, json!(all));
    Ok(0)
}

fn with(a: &Value, more: Value) -> Value {
    let mut all = a.as_object().cloned().unwrap_or_default();
    all.extend(more.as_object().cloned().unwrap_or_default());
    Value::Object(all)
}

/// `5 minutes ago`, for this many milliseconds.
fn ago(ms: i64) -> String {
    let minutes = (ms / 60_000).max(1);
    let (n, unit) = match minutes {
        0..=119 => (minutes, "minute"),
        120..=2879 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    format!("{} ago", count(n, unit))
}

async fn rm(a: &Args, name: &str) -> R<u8> {
    let p = Project::of(a)?;
    let name = name.trim_start_matches("runtime:");
    let mut its = p.tokens().await?;
    its.retain(|t| t.name() == name && a.flag("env").is_none_or(|e| t.envs.iter().any(|x| x == e)));
    if its.is_empty() {
        return Err(err_help("missing", format!("{} has no server {name}", p.slug), "S0801", &["`shadow hub server ls` lists them"]));
    }
    let mut envs: Vec<String> = its.iter().flat_map(|t| t.envs.clone()).collect();
    envs.sort();
    envs.dedup();
    for t in &its {
        hub_api("DELETE", &p.api(&format!("/tokens/{}", enc(&t.id))), None).await?;
    }
    let project = p.slug.split('/').next_back().unwrap_or_default();
    let units: Vec<String> = envs.iter().map(|e| joining::unit(project, e)).collect();
    let text = format!(
        "{} {name} gets nothing new any more. It serves what it has until it is stopped, there:\n\n  sudo systemctl disable --now {}\n\n  Its data stays in {}",
        green("✓"),
        units.join(" "),
        list(&envs.iter().map(|e| format!("{}/{}/{e}", joining::BASE, p.slug)).collect::<Vec<_>>())
    );
    out(a.on("json"), &text, json!({ "removed": name, "envs": envs }));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_reads_back_what_was_quoted() {
        for (word, as_one) in [("8080", "8080"), ("postgres://app:p@db/web", "postgres://app:p@db/web"), ("a b", "'a b'"), ("it's", r"'it'\''s'"), ("", "''")] {
            assert_eq!(quoted(word), as_one);
        }
        assert_eq!(quoted("$(reboot);`x`"), "'$(reboot);`x`'");
    }

    #[test]
    fn servers_of_one_environment_share_their_rows() {
        let server = |shared: Value| read::<Server>(json!({ "name": "web1", "by": "runtime:web1", "shared": shared })).unwrap();
        let (own, shares, old) = (json!(false), json!(true), json!(null));
        let is_apart = |here: Value, db: Option<&str>| apart("prod", &[server(here)], db).is_some();
        let postgres = Some("postgres://db/web");
        assert!(is_apart(own.clone(), None) && is_apart(own, postgres), "nobody gets to rows on another machine's disk");
        assert!(is_apart(shares.clone(), None) && is_apart(shares.clone(), Some("sqlite:web.db")) && !is_apart(shares, postgres));
        assert!(!is_apart(old, None) && apart("prod", &[], None).is_none());
    }

    #[test]
    fn a_time_ago_has_one_unit() {
        let minute = 60_000;
        let shown = [0, minute, 5 * minute, 119 * minute, 120 * minute, 47 * 60 * minute, 48 * 60 * minute].map(ago);
        assert_eq!(shown, ["1 minute ago", "1 minute ago", "5 minutes ago", "119 minutes ago", "2 hours ago", "47 hours ago", "2 days ago"]);
    }
}
