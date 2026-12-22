//! `shadow hub join`: this machine becomes a server of an environment. The Hub's install script runs
//! it with a one-use token. What belongs to the server is in a folder of its own,
//! `<base>/<org>/<project>/<env>`, so one machine can have several:
//!
//! - `config.json` and `store-token`: the project's store, and the server's own token for it. The
//!   ones from before it joined again are in `store-token.before` until the Hub took them back;
//! - `env`: its options, as the variables of `shadow serve`. People change them there;
//! - `env-keys/<env>.key`: what opens the environment's secrets, once it is there;
//! - `data/`: rows, events and files, and a copy of each version that it verified.
//!
//! As root on a machine that runs systemd it becomes a service. Anywhere else it serves until it is
//! stopped. The same line again starts what is there already, so a container can have it as its command.

use crate::hubaccount::{client, dim, green, host_of, post_json, red, server_name};
use crate::workspace::{R, env_var, err, err_help, read_config, write_config};
use crate::{Args, DB_DRIVERS, FIRST_PORT, db_url, env_key_path, flags, open_db_url, port_flag, typed, write_private};
use serde_json::{Value, json};
use shadow_core::hash::sha256_hex;
use shadow_core::short_hash;
use shadow_deploy::secrets::key_opens;
use shadow_runtime::netguard::is_public;
use shadow_server::{HEALTH_PATH, tells};
use shadow_store::http::{HttpStore, encode_component};
use std::net::{IpAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The options of `shadow serve` that a join takes, besides `--config` and `--env-key-file`.
const TAKES: &[&str] = &["port", "host", "data", "db", "client-ip-header"];
/// The folder of all servers of a machine that has them as services.
pub const BASE: &str = "/var/lib/shadow";
/// Where systemd reads the services that a machine's owner made.
const UNITS: &str = "/etc/systemd/system";
/// Whom services run as.
const ACCOUNT: &str = "shadowlang";
/// How long a server gets to start: it may have much code to fetch, and tables to make.
const STARTING: Duration = Duration::from_secs(60);

/// A server on this machine.
#[derive(Debug, PartialEq)]
struct Server {
    dir: PathBuf,
    /// `<org>/<project>`.
    project: String,
    env: String,
}

impl Server {
    /// The ones below `base`.
    fn all(base: &Path) -> Vec<Server> {
        let inside = |dirs: Vec<PathBuf>| -> Vec<PathBuf> {
            let all = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path());
            all.filter(|p| p.is_dir()).collect()
        };
        let mut dirs = inside(inside(inside(vec![base.into()])));
        dirs.retain(|d| d.join("config.json").is_file());
        dirs.sort();
        dirs.into_iter().filter_map(Server::at).collect()
    }

    fn at(dir: PathBuf) -> Option<Server> {
        let mut last = dir.components().rev().filter_map(|c| c.as_os_str().to_str());
        let (env, project, org) = (last.next()?.to_string(), last.next()?, last.next()?);
        let project = format!("{org}/{project}");
        Some(Server { dir, project, env })
    }

    fn setting(&self, k: &str) -> String {
        read_config(&self.dir).get(k).and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// `runtime:web1`, whom its token is for.
    fn principal(&self) -> String {
        self.setting("identity")
    }

    fn name(&self) -> String {
        self.principal().trim_start_matches("runtime:").to_string()
    }

    fn vars(&self) -> Vec<(String, String)> {
        variables(&std::fs::read_to_string(self.dir.join("env")).unwrap_or_default())
    }

    fn port(&self) -> Option<u16> {
        value(&self.vars(), "SHADOW_PORT")?.parse().ok()
    }

    /// Its own token, and with `before` the ones that it had before it joined again.
    fn tokens(&self, before: bool) -> Vec<String> {
        let files = ["store-token", "store-token.before"].into_iter().take(if before { 2 } else { 1 });
        let text: String = files.filter_map(|f| std::fs::read_to_string(self.dir.join(f)).ok()).collect();
        text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    }

    /// Its store, asked with its own token.
    async fn asks(&self, path: &str) -> Option<Value> {
        let store = HttpStore::new(&self.setting("store"), self.tokens(false).pop(), true).ok()?;
        store.get_json(path).await.ok()
    }
}

pub async fn hub_join(a: &Args) -> R<u8> {
    let usage = || {
        let help = "\"Add a server\" on the environment's page gives the whole line";
        err_help("usage", "shadow hub join <token> --hub <address> takes a join token and its Hub", "S0801", &[help])
    };
    let token = a.pos.get(2).filter(|t| t.starts_with("sj_")).ok_or_else(usage)?;
    let hub = a.flag("hub").map(str::to_string).or_else(|| env_var("SHADOW_HUB_URL")).unwrap_or_default();
    let hub = Some(hub.trim_end_matches('/')).filter(|h| h.starts_with("http://") || h.starts_with("https://")).ok_or_else(usage)?;
    HttpStore::new(hub, None, env_var("SHADOW_ALLOW_HTTP").as_deref() == Some("1")).map_err(|e| err("config", e.to_string()))?;
    let a = &flags::with_variables(a, TAKES, env_var);
    let base = match a.flag("dir") {
        Some(d) => PathBuf::from(d),
        None if root() => BASE.into(),
        None => PathBuf::from(env_var("HOME").unwrap_or_default()).join(".local/share/shadow"),
    };
    let base = std::path::absolute(&base).map_err(|e| err("io", format!("{}: {e}", base.display())))?;
    let service = root() && !a.on("no-service") && Path::new("/run/systemd/system").is_dir();

    let (id, here) = (sha256_hex(token), Server::all(&base));
    let s = match here.into_iter().find(|s| s.setting("joined") == id) {
        Some(s) => s,
        None => {
            check(a, &base, service)?;
            enter(a, hub, token, &id, &base).await?
        }
    };
    let vars = settle(&s, a, &base)?;
    eprintln!("{} Joined {} as {}, a server of {}", green("✓"), s.project, s.name(), s.env);
    if service {
        let runs = as_a_service(&s, &vars).await;
        give_back(hub, &s).await;
        runs
    } else {
        give_back(hub, &s).await;
        here_and_now(&s, vars)
    }
}

/// The tokens that this server had before it joined again end now. A Hub that doesn't know how to
/// take them back keeps them until somebody removes them there.
async fn give_back(hub: &str, s: &Server) {
    let Ok(c) = client() else { return };
    let now = s.tokens(false);
    for token in s.tokens(true).iter().filter(|t| !now.contains(t)) {
        if c.post(format!("{hub}/v1/hub/leave")).bearer_auth(token).send().await.is_err() {
            return;
        }
    }
    let _ = std::fs::remove_file(s.dir.join("store-token.before"));
}

/// What is wrong on this machine is found before the token is spent.
fn check(a: &Args, base: &Path, service: bool) -> R<()> {
    if base.join("config.json").exists() {
        let help = "stop it (`systemctl disable --now shadow`) and move its files somewhere else, or name another folder with `--dir`";
        return Err(err_help("config", format!("{} has a server that an older shadow set up", base.display()), "S0801", &[help]));
    }
    if service && !base.to_string_lossy().bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)) {
        return Err(err("usage", format!("`--dir {}`: a service's folder has only letters, digits, dots and dashes in its name", base.display())));
    }
    std::fs::create_dir_all(base).map_err(|e| err("io", format!("{}: {e}", base.display())))?;
    if let Some(port) = port_flag(a)?
        && !Server::all(base).iter().any(|s| s.port() == Some(port))
        && !free(port)
    {
        let help = "`--port` can name another one. Without it, a join takes the first free one from 8080";
        return Err(err_help("usage", format!("port {port} is taken on this machine"), "S0801", &[help]));
    }
    if let Some(u) = db_url(a, base, "app", false)?
        && shadow_db::load_driver(&u, &DB_DRIVERS, None, None)?.name != "sqlite"
    {
        open_db_url(&u)?.connect().map_err(|e| err("unavailable", format!("can't use {}: {e}", shadow_db::safe_url(&u))))?;
    }
    shadow_runtime::handlers::config_from([], a.all("config")).map_err(|e| err("usage", e))?;
    env_key(a)?;
    Ok(())
}

fn env_key(a: &Args) -> R<Option<String>> {
    let read = |f| std::fs::read_to_string(f).map_err(|e| err("usage", format!("--env-key-file {f}: {e}")));
    a.flag("env-key-file").map(read).transpose()
}

/// Spends the join token for a token of the server's own, and keeps that in a folder for it.
async fn enter(a: &Args, hub: &str, token: &str, id: &str, base: &Path) -> R<Server> {
    // Another machine of the same name gets a second one. This one is known by the tokens it has.
    let had: Vec<String> = Server::all(base).iter().flat_map(|s| s.tokens(true)).map(|t| sha256_hex(&t)).collect();
    let asks = json!({ "token": token, "name": server_name(a.flag("name")), "had": had });
    let (status, j) =
        post_json(&client()?, &format!("{hub}/v1/hub/join"), asks).await.map_err(|e| err("unavailable", format!("can't reach {}: {e}", host_of(hub))))?;
    if !(200..300).contains(&status) {
        return Err(err("auth", j.pointer("/error/message").and_then(Value::as_str).unwrap_or("the Hub refused this join token")));
    }
    let field = |k: &str| j[k].as_str().unwrap_or_default();
    // They become the names of folders.
    let named = |s: &str| !s.is_empty() && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let (org, project) = field("project").split_once('/').unwrap_or_default();
    if ![org, project, field("env")].into_iter().all(named) || field("store").is_empty() || field("token").is_empty() {
        return Err(err("internal", "the Hub's answer had no store, token, project or environment"));
    }
    let dir = base.join(org).join(project).join(field("env"));
    let made = std::fs::create_dir_all(&dir);
    // Its rows and tokens are nobody else's on this machine.
    #[cfg(unix)]
    let made = made.and_then(|_| std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)));
    made.map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
    let s = Server::at(dir).ok_or_else(|| err("internal", "a server's folder has three names"))?;
    let (dir, before) = (&s.dir, s.tokens(true));
    if !before.is_empty() {
        write_private(&dir.join("store-token.before"), &(before.join("\n") + "\n"))?;
    }
    write_private(&dir.join("store-token"), &format!("{}\n", field("token")))?;
    let mut c = read_config(dir);
    for (k, v) in [("store", field("store")), ("identity", field("principal")), ("joined", id)] {
        c.insert(k.into(), json!(v));
    }
    write_config(dir, &c)?;
    Ok(s)
}

/// Keeps the options that this join was given beside the ones the server has, and picks a port and
/// a folder for its data if it has none. Answers all of them.
fn settle(s: &Server, a: &Args, base: &Path) -> R<Vec<(String, String)>> {
    let file = s.dir.join("env");
    let about = "The options of `shadow serve` as variables, and settings: SHADOW_CONFIG_<name>=<value>.\n# Start the server again after a change.";
    let mut text = std::fs::read_to_string(&file).unwrap_or_else(|_| format!("# {about}\n"));
    for flag in TAKES {
        if let Some(v) = a.flag(flag) {
            let folder = *flag == "data" && !v.contains("://");
            let whole = std::path::absolute(v).ok().filter(|_| folder).map(|p| p.display().to_string());
            text = with(&text, &flags::variable(flag), &whole.unwrap_or_else(|| v.into()))?;
        }
    }
    for (k, v) in a.all("config").iter().filter_map(|c| c.split_once('=')) {
        text = with(&text, &format!("SHADOW_CONFIG_{k}"), v)?;
    }
    if value(&variables(&text), "SHADOW_DATA").is_none() {
        text = with(&text, "SHADOW_DATA", &s.dir.join("data").display().to_string())?;
    }
    let vars = variables(&text);
    if let Some(had) = rows(s, &s.vars())
        && rows(s, &vars).is_some_and(|has| has != had)
        && !a.on("force")
    {
        let help = "`--force` starts with the other ones, and these stay where they are";
        return Err(err_help("usage", format!("the rows of {} are in {had}, and with these options it would have other ones", s.env), "S0801", &[help]));
    }
    let others: Vec<Server> = Server::all(base).into_iter().filter(|o| o != s).collect();
    let taken = |port: u16| others.iter().find(|o| o.port() == Some(port));
    match value(&vars, "SHADOW_PORT").map(|p| p.parse()) {
        Some(Ok(port)) => {
            if let Some(o) = taken(port) {
                return Err(err_help(
                    "usage",
                    format!("port {port} is for {} of {} on this machine", o.env, o.project),
                    "S0801",
                    &["name another with `--port`"],
                ));
            }
        }
        Some(Err(_)) => return Err(err("config", format!("{}: SHADOW_PORT has to be a number up to 65535", file.display()))),
        None => {
            let port = (FIRST_PORT..).find(|p| taken(*p).is_none() && free(*p)).unwrap_or(FIRST_PORT);
            text = with(&text, "SHADOW_PORT", &port.to_string())?;
        }
    }
    write_private(&file, &text)?;
    let keys = s.dir.join("env-keys");
    std::fs::create_dir_all(&keys).map_err(|e| err("io", format!("{}: {e}", keys.display())))?;
    if let Some(key) = env_key(a)? {
        write_private(&env_key_path(&s.dir, &s.env), &key)?;
    }
    Ok(variables(&text))
}

/// Where a server with these options has its rows, without who it signs in there as.
fn rows(s: &Server, vars: &[(String, String)]) -> Option<String> {
    match value(vars, "SHADOW_DB") {
        Some(db) => {
            let mut at = url::Url::parse(db).ok()?;
            let _ = at.set_username("").and_then(|_| at.set_password(None));
            Some(at.into())
        }
        None => value(vars, "SHADOW_DATA").filter(|d| !d.contains("://")).map(|d| format!("{d}/sqlite/{}.db", s.env)),
    }
}

/// Whether nobody listens on this port here.
fn free(port: u16) -> bool {
    TcpListener::bind(("::", port)).or_else(|_| TcpListener::bind(("0.0.0.0", port))).is_ok()
}

fn root() -> bool {
    #[cfg(unix)]
    return unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    false
}

// ---------- the `env` file ----------

/// Its variables, as systemd reads them: a line each, a value in quotes if it needs them.
fn variables(text: &str) -> Vec<(String, String)> {
    let lines = text.lines().map(str::trim).filter(|l| !l.starts_with(['#', ';']));
    let bare = |v: &str| ['"', '\''].iter().find_map(|q| v.strip_prefix(*q)?.strip_suffix(*q)).unwrap_or(v).to_string();
    lines.filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), bare(v.trim()))).collect()
}

fn value<'a>(vars: &'a [(String, String)], name: &str) -> Option<&'a str> {
    vars.iter().rfind(|(k, v)| k == name && !v.is_empty()).map(|(_, v)| v.as_str())
}

/// The file with this variable in place of what it had, everything else as it was.
fn with(text: &str, name: &str, value: &str) -> R<String> {
    let quoted = value.contains(['\\', '"', '\'']) || value.trim() != value;
    if value.contains('\n') || quoted && value.contains('\'') {
        return Err(err("usage", format!("{name}: a server's `env` file can't hold a value with a line break or a single quote")));
    }
    let line = if quoted { format!("{name}='{value}'") } else { format!("{name}={value}") };
    let has = |l: &str| l.split_once('=').is_some_and(|(k, _)| k.trim() == name);
    let mut lines: Vec<&str> = text.lines().filter(|l| !has(l)).collect();
    lines.insert(text.lines().position(has).unwrap_or(lines.len()), &line);
    Ok(lines.join("\n") + "\n")
}

// ---------- serving ----------

/// Serves until it is stopped.
fn here_and_now(s: &Server, vars: Vec<(String, String)>) -> R<u8> {
    eprintln!("  It serves until you stop it, and the same line starts it again.\n");
    let exe = std::env::current_exe().map_err(|e| err("io", e.to_string()))?;
    let mut c = Command::new(exe);
    c.args(["serve", &s.env]).env("SHADOW_HOME", &s.dir).envs(vars).current_dir(&s.dir);
    #[cfg(unix)]
    return Err(err("io", std::os::unix::process::CommandExt::exec(&mut c).to_string()));
    #[cfg(not(unix))]
    Ok(c.status().map_err(|e| err("io", e.to_string()))?.code().unwrap_or(1) as u8)
}

/// Has systemd run it, from now on and whenever the machine starts, and waits until it serves.
async fn as_a_service(s: &Server, vars: &[(String, String)]) -> R<u8> {
    let exe = program()?;
    let account = account();
    if account.is_none() {
        eprintln!("  It runs as root: the user `{ACCOUNT}` couldn't be made here.");
    }
    let (data, port) = (value(vars, "SHADOW_DATA").unwrap_or_default(), value(vars, "SHADOW_PORT").unwrap_or_default());
    if !data.contains("://") {
        std::fs::create_dir_all(data).map_err(|e| err("io", format!("{data}: {e}")))?;
    }
    if let Some(user) = account {
        run("chown", &["-R", &format!("{user}:"), &s.dir.display().to_string()])?;
        // A volume that moved here has the files of a user of the machine before.
        let ours = |d: &Path| d.join("sqlite").is_dir() || std::fs::read_dir(d).is_ok_and(|mut d| d.next().is_none());
        if ours(Path::new(data)) {
            run("chown", &["-R", &format!("{user}:"), data])?;
        }
    }
    let unit = unit_name(s, |name| std::fs::read_to_string(format!("{UNITS}/{name}.service")).ok());
    let file = format!("{UNITS}/{unit}.service");
    std::fs::write(&file, unit_text(s, &unit, &exe, account)).map_err(|e| err("io", format!("{file}: {e}")))?;
    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", "--quiet", &unit])?;
    run("systemctl", &["restart", &unit])?;

    let (name, host) = (s.name(), value(vars, "SHADOW_HOST"));
    let Some(mut health) = started(host, port, &unit, |_| true).await else {
        eprintln!("{} {name} doesn't answer on port {port}. The end of its log:\n", red("✗"));
        // Of its last try: the ones before it say the same, and an earlier server's end isn't its.
        let run_id = run("systemctl", &["show", "-p", "InvocationID", "--value", &unit]).unwrap_or_default();
        let last = format!("_SYSTEMD_INVOCATION_ID={}", run_id.trim());
        for line in run("journalctl", &[&last, "-n", "20", "--no-pager", "-o", "cat"]).unwrap_or_default().lines() {
            eprintln!("  {line}");
        }
        eprintln!("\n  systemd goes on trying. Its options are in {}", s.dir.join("env").display());
        return Ok(1);
    };
    let keyless = |h: &Value| h["stays"] == "secrets";
    let asked = keyless(&health);
    if asked && takes_key(s, account).await? {
        health = started(host, port, &unit, |h| !keyless(h)).await.unwrap_or(health);
    }
    let (at, hint) = address(s, port).await;
    let on = health["ns"].as_str().map(short_hash);
    match (on, health["stays"].as_str()) {
        (Some(ns), None) => println!("{} {name} runs {ns} at {at}", green("✓")),
        (None, None) => println!("{} {name} is ready at {at}, and {env} has no version yet: `shadow promote {env}`", green("✓"), env = s.env),
        (_, Some("secrets")) if asked => {}
        (_, Some(_)) => println!("{} {name}: {}", red("!"), health["status"].as_str().unwrap_or_default()),
    }
    if let Some(hint) = hint {
        println!("  {}", dim(&hint));
    }
    let sudo = if env_var("SUDO_USER").is_some() { "sudo " } else { "" };
    println!("\n  Options  {}, then {sudo}systemctl restart {unit}", s.dir.join("env").display());
    println!("  Data     {data}");
    println!("  Log      {sudo}journalctl -fu {unit}");
    Ok(0)
}

/// A server without the key that opens the secrets of its environment: says where to find it, and
/// takes it at the terminal. Whether the server has it now.
async fn takes_key(s: &Server, account: Option<&str>) -> R<bool> {
    let (name, env, file) = (s.name(), &s.env, env_key_path(&s.dir, &s.env));
    println!("{} {name} needs the key that opens the secrets of {env}: .shadow/env-keys/{env}.key, where `shadow secret keygen {env}` ran", red("!"));
    let user = account.unwrap_or("root");
    let put = format!("sudo install -o {user} -m 600 {env}.key {}/", s.dir.join("env-keys").display());
    let envs = s.asks("/v1/deploy/envs").await.unwrap_or_default();
    let mine = envs["envs"].as_array().into_iter().flatten().find(|e| e["env"] == json!(env));
    let sealed_to = mine.and_then(|e| e["secretsKey"].as_str());
    while std::fs::File::open("/dev/tty").is_ok() {
        let Ok(key) = typed::hidden("Paste it here, or press Enter to do it later", &put) else { break };
        if key.trim().is_empty() {
            break;
        }
        if sealed_to.is_some_and(|to| !key_opens(&key, to)) {
            eprintln!("That isn't the key of {env}.");
            continue;
        }
        write_private(&file, &key)?;
        run("chown", &[&format!("{user}:"), &file.display().to_string()])?;
        return Ok(true);
    }
    println!("  With that file here, this gives it to {name}:\n\n  {put}");
    Ok(false)
}

/// `shadow`, where a service can run it: not in someone's home folder.
fn program() -> R<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| err("io", e.to_string()))?;
    let shared = PathBuf::from("/usr/local/bin/shadow");
    if exe == shared || ["/usr", "/opt"].iter().any(|d| exe.starts_with(d)) {
        return Ok(exe);
    }
    // Beside it first: a file that runs can't be written, only replaced.
    let new = shared.with_extension("new");
    std::fs::copy(&exe, &new).and_then(|_| std::fs::rename(&new, &shared)).map_err(|e| err("io", format!("{}: {e}", shared.display())))?;
    Ok(shared)
}

/// The user that services run as, made if need be. None: this machine doesn't let us.
fn account() -> Option<&'static str> {
    let there = || run("id", &["-u", ACCOUNT]).is_ok();
    if !there() {
        let _ = run("useradd", &["--system", "--user-group", "--no-create-home", "--home-dir", "/", "--shell", "/usr/sbin/nologin", ACCOUNT]);
    }
    there().then_some(ACCOUNT)
}

/// What the service of a project's environment is called: `shadow-notes-prod`.
pub fn unit(project: &str, env: &str) -> String {
    format!("shadow-{project}-{env}")
}

/// The same for this server, with its organization too if the name is another server's.
fn unit_name(s: &Server, has: impl Fn(&str) -> Option<String>) -> String {
    let (org, project) = s.project.split_once('/').unwrap_or_default();
    let name = unit(project, &s.env);
    let home = format!("SHADOW_HOME={}\n", s.dir.display());
    if has(&name).is_none_or(|text| text.contains(&home)) { name } else { unit(&format!("{org}-{project}"), &s.env) }
}

fn unit_text(s: &Server, unit: &str, exe: &Path, account: Option<&str>) -> String {
    let (dir, exe) = (s.dir.display(), exe.display());
    let user = account.map(|u| format!("User={u}\n")).unwrap_or_default();
    format!(
        "# Made by `shadow hub join`. `systemctl edit {unit}` changes it, and {dir}/env has the options of `shadow serve`.
[Unit]
Description={} {} (Shadowlang)
Wants=network-online.target
After=network-online.target
StartLimitIntervalSec=0

[Service]
{user}Environment=SHADOW_HOME={dir}
Environment=SHADOW_CACHE_DIR={dir}/cache
EnvironmentFile={dir}/env
WorkingDirectory={dir}
ExecStart={exe} serve {}
Restart=always
RestartSec=2
UMask=0077
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=full
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
AmbientCapabilities=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
",
        s.project, s.env, s.env
    )
}

/// What the server says of itself once it serves, or knows why it can't, and that is `enough`.
/// None: it doesn't start.
async fn started(host: Option<&str>, port: &str, unit: &str, enough: impl Fn(&Value) -> bool) -> Option<Value> {
    let any = |h: &&str| !matches!(*h, "0.0.0.0" | "::" | "[::]");
    let url = format!("http://{}:{port}{HEALTH_PATH}", host.filter(any).unwrap_or("127.0.0.1"));
    let http = reqwest::Client::builder().timeout(Duration::from_secs(5)).no_proxy().build().ok()?;
    let t0 = Instant::now();
    while t0.elapsed() < STARTING {
        if let Ok(r) = http.get(&url).send().await {
            let serves = r.status().is_success();
            let health: Value = serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or_default();
            if (serves || health["stays"].is_string()) && enough(&health) {
                return Some(health);
            }
        }
        let again = run("systemctl", &["show", "-p", "NRestarts", "--value", unit]).ok().and_then(|n| n.trim().parse::<u32>().ok());
        if again.is_some_and(|n| n > 2) {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    None
}

/// Where others reach it, as its Hub lists it, or else this machine's own address. And what to look
/// at when it can't be reached there.
async fn address(s: &Server, port: &str) -> (String, Option<String>) {
    let store = s.setting("store");
    let own = tokio::task::spawn_blocking(move || tells::own_address(&store));
    let own = own.await.ok().flatten().map(|(here, _)| here);
    let listed = async || -> Option<String> {
        for _ in 0..4 {
            let all = s.asks(&format!("/v1/deploy/servers?env={}", encode_component(&s.env))).await?;
            let me = all["servers"].as_array()?.iter().find(|x| x["by"] == json!(s.principal()) && x["host"] == json!(server_name(None)));
            if let Some(at) = me.and_then(|x| x["at"].as_str()) {
                return Some(at.to_string());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        None
    };
    let at = listed().await.unwrap_or_else(|| tells::address("http", own.unwrap_or(IpAddr::from([127, 0, 0, 1])), port.parse().unwrap_or(FIRST_PORT)));
    let outside = url::Url::parse(&at).ok().and_then(|u| u.host_str()?.trim_matches(['[', ']']).parse::<IpAddr>().ok()).is_some_and(is_public);
    let hint = outside && own.is_some_and(|ip| !is_public(ip));
    (at, hint.then(|| format!("If it doesn't open, let port {port} in: a cloud's machines have a firewall of their own.")))
}

/// What a program of this machine prints, or its error.
fn run(program: &str, args: &[&str]) -> R<String> {
    let out = Command::new(program).args(args).output().map_err(|e| err("io", format!("{program}: {e}")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(err("io", format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_env_file_keeps_what_people_wrote() {
        let mut text = "# ours\nSHADOW_PORT=8080\n\nAWS_REGION = eu-west-1\n".to_string();
        for (k, v) in [("SHADOW_PORT", "80"), ("SHADOW_DB", "postgres://app:a%20b$c@db/app"), ("SHADOW_CONFIG_name", "Ada's"), ("SHADOW_CONFIG_path", r"C:\x ")]
        {
            text = with(&text, k, v).unwrap_or(text);
        }
        assert_eq!(
            text, "# ours\nSHADOW_PORT=80\n\nAWS_REGION = eu-west-1\nSHADOW_DB=postgres://app:a%20b$c@db/app\nSHADOW_CONFIG_path='C:\\x '\n",
            "a single quote is the one thing that has no place in it"
        );
        let vars = variables(&text);
        assert_eq!((value(&vars, "AWS_REGION"), value(&vars, "SHADOW_CONFIG_path"), value(&vars, "ours")), (Some("eu-west-1"), Some(r"C:\x "), None));
        assert!(with("", "A", "two\nlines").is_err());
    }

    #[test]
    fn where_the_rows_are_has_no_password_in_it() {
        let s = Server::at("/srv/ada/web/prod".into()).unwrap();
        let at = |vars: &str| rows(&s, &variables(vars));
        let own = Some("/srv/data/sqlite/prod.db".to_string());
        assert_eq!((at(""), at("SHADOW_DATA=/srv/data")), (None, own));
        let shared = "SHADOW_DATA=/srv/data\nSHADOW_DB=postgres://";
        assert_eq!(at(&format!("{shared}app:old@db:5432/web")).as_deref(), Some("postgres://db:5432/web"));
        assert_eq!(at(&format!("{shared}app:old@db/web")), at(&format!("{shared}app:new@db/web")));
    }

    #[test]
    fn each_server_is_a_service_of_its_own() {
        let at = |dir: &str| Server::at(dir.into()).unwrap();
        let prod = at("/var/lib/shadow/ada/web/prod");
        assert_eq!((prod.project.as_str(), prod.env.as_str()), ("ada/web", "prod"));
        assert_eq!(unit_name(&prod, |_| None), "shadow-web-prod");
        let text = unit_text(&prod, "shadow-web-prod", Path::new("/usr/local/bin/shadow"), Some(ACCOUNT));
        for line in ["User=shadowlang", "Environment=SHADOW_HOME=/var/lib/shadow/ada/web/prod", "ExecStart=/usr/local/bin/shadow serve prod"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        // The same again keeps its name. Another organization's project of that name gets its own.
        let there = |_: &str| Some(text.clone());
        assert_eq!(unit_name(&prod, there), "shadow-web-prod");
        assert_eq!(unit_name(&at("/var/lib/shadow/acme/web/prod"), there), "shadow-acme-web-prod");
        assert!(!unit_text(&prod, "u", Path::new("/usr/bin/shadow"), None).contains("User="));
    }
}
