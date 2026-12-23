//! `shadow store` / `shadow hub` on the service side: serve one store, make its tokens,
//! check a bucket.

use crate::Args;
use crate::hublink;
use crate::workspace::{R, err, err_help, workspace_root};
use shadow_codestore::tenancy;
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_store::ObjectStore;
use shadow_store::bucket::{is_bucket_url, open_bucket};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

fn vars() -> HashMap<String, String> {
    std::env::vars().collect()
}

fn bucket(address: &str, env: &HashMap<String, String>) -> R<Arc<dyn ObjectStore>> {
    Ok(Arc::new(open_bucket(address, env).map_err(|e| err("usage", e.to_string()))?))
}

fn env_objects(values: &[String]) -> R<Vec<(String, Arc<dyn ObjectStore>)>> {
    let base = vars();
    let mut out = vec![];
    for p in values.iter().flat_map(|v| v.split(',')).filter(|p| !p.is_empty()) {
        let Some(i) = p.find('=').filter(|i| *i > 0) else { return Err(err("usage", format!("--env-objects takes env=bucket, got {p}"))) };
        let env = &p[..i];
        let (vs, own) = shadow_codestore::routed::bucket_env_for(env, &base);
        if !own {
            let tag: String = env.to_uppercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            eprintln!("warning: {env}'s bucket uses the shared bucket key; set SHADOW_BUCKET_{tag}_ACCESS_KEY_ID and _SECRET_ACCESS_KEY to give it its own");
        }
        out.push((env.to_string(), bucket(&p[i + 1..], &vs)?));
    }
    Ok(out)
}

fn scopes_of(a: &Args) -> R<Vec<String>> {
    let scopes: Vec<String> = a.flag("scopes").unwrap_or("read,write").split(',').map(|x| x.trim().to_string()).collect();
    for s in &scopes {
        if !shadow_codestore::service::SCOPES.contains(&s.as_str()) {
            return Err(err("usage", format!("unknown scope {s}")));
        }
    }
    Ok(scopes)
}

const HUB_COMMANDS: [&str; 20] = [
    "login", "logout", "me", "sessions", "project", "use", "open", "token", "org", "member", "invite", "registry", "bucket", "server", "join", "serve",
    "check", "fly", "plan", "operator",
];

pub async fn store_command(a: &Args) -> R<u8> {
    let sub = a.pos.get(1).map(String::as_str).unwrap_or("");
    // Shadow Hub: its operator's commands, and a single-project store moved in.
    if a.pos.first().map(String::as_str) == Some("hub") && a.has("hub-env") {
        let dir = a.flag("dir").map(str::to_string).or_else(|| std::env::var("SHADOW_STORE_DIR").ok()).filter(|x| !x.is_empty());
        let objects = a.flag("objects").map(str::to_string);
        let ctl = || -> R<Arc<shadow_codestore::control::Control>> {
            let Some(dir) = &dir else {
                return Err(err(
                    "usage",
                    "give --dir <hub store dir> (and --objects <this Hub's bucket> when its control state is there): shadow hub project import <org>/<project> --dir .. --objects .. --from <old bucket> --from-dir <old Hub's dir> --hub-env hub",
                ));
            };
            let dir = PathBuf::from(dir);
            let dir = std::path::absolute(&dir).unwrap_or(dir);
            tenancy::open_control(&dir, objects.as_deref().map(|b| bucket(b, &vars())).transpose()?, None, None, None)
        };
        if let Some(code) = crate::hubmigrate::command(a, ctl).await? {
            return Ok(code);
        }
    }
    if let Some(code) = crate::hubaccount::hub_account_command(a).await? {
        return Ok(code);
    }
    if sub == "fly" {
        // `shadow hub fly` and `--projects`: Fly.io files whose images build and run shadow. (Shadow
        // Hub keeps its own.)
        let flag = |k: &str| a.flag(k).map(str::to_string);
        let all = |k: &str| a.all(k).to_vec();
        let toolchain = shadow_deploy::fly::default_toolchain();
        // The images build from the Rust source this binary was built from.
        if !toolchain.join("rust").join("Cargo.toml").exists() {
            let missing = if a.on("projects") { a.flag("hub").is_none_or(str::is_empty) } else { a.flag("app").is_none_or(str::is_empty) }
                || a.flag("bucket").is_none_or(str::is_empty);
            if !missing {
                return Err(err("usage", format!("shadow hub fly copies this build's source into the images, and it is not at {}", toolchain.display())));
            }
        }
        let text = shadow_deploy::fly::fly_command(&flag, &all, &toolchain)?;
        println!("{text}");
        return Ok(0);
    }
    if sub == "check" {
        let address = a.pos.get(2).cloned().or_else(|| std::env::var("SHADOW_STORE").ok());
        let Some(address) = address.filter(|x| is_bucket_url(x)) else {
            return Err(err("usage", "shadow hub check <s3://bucket/prefix | r2://.. | gs://.. | tigris://..> (or set SHADOW_STORE)"));
        };
        let b = open_bucket(&address, &vars()).map_err(|e| err("usage", e.to_string()))?;
        eprintln!("checking {} under a scratch prefix it deletes afterwards", b.url());
        let steps = shadow_store::check::check_store(&b, 8, true).await;
        for s in &steps {
            println!("{} {}{}", if s.ok { "ok  " } else { "FAIL" }, s.step, s.detail.as_ref().map(|d| format!(": {d}")).unwrap_or_default());
        }
        let bad = steps.iter().filter(|s| !s.ok).count();
        if bad > 0 {
            println!("\n{} failed: do not keep a Shadowlang store in this bucket.", hublink::count(bad, "check"));
        } else {
            println!("\nThis bucket can hold a Shadowlang store.");
        }
        return Ok(if bad > 0 { 1 } else { 0 });
    }
    if !matches!(sub, "serve" | "token") {
        let known = HUB_COMMANDS.map(str::to_string);
        let said = a.pos.iter().skip(1).take(2).cloned().collect::<Vec<_>>().join(" ");
        let help = match shadow_lang::diagnostics::close_matches(sub, &known).first() {
            Some(c) if c != sub => format!("a command with a similar name exists: `shadow hub {c}`"),
            _ => "`shadow hub help` lists every command with its arguments".into(),
        };
        return Err(err_help("usage", format!("unknown command `shadow hub {said}`"), "S0802", &[&help]));
    }
    // Without --dir, serve this workspace's own store: its service settings live in .shadow/service.
    let env_dir = std::env::var("SHADOW_STORE_DIR").ok().filter(|x| !x.is_empty());
    let own = a.flag("dir").is_none() && env_dir.is_none() && workspace_root().join("store").exists();
    let dir = a.flag("dir").map(PathBuf::from).or(env_dir.map(PathBuf::from)).or_else(|| own.then(|| workspace_root().join("service")));
    let Some(dir) = dir else { return Err(err("usage", "shadow hub serve|token --dir <path> (or run it inside a workspace to serve that workspace's store)")) };
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    let objects_flag = a.flag("objects").map(str::to_string);
    if sub == "serve" && a.on("projects") {
        return Err(err("usage", "shadow hub serve --projects (the Rust Hub) is gone: the Hub is a Shadowlang program now"));
    }
    if sub == "token" {
        let Some(principal) = a.pos.get(2) else { return Err(err("usage", "shadow hub token --dir <path> <principal> --scopes read,write")) };
        let scopes = scopes_of(a)?;
        let envs: Option<Vec<String>> = a.flag("env").map(|e| e.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
        println!("{}", add_token(&dir, principal, &scopes, envs.clone())?);
        let only = match &envs {
            Some(e) => format!("; only {}", e.join(", ")),
            None => "; every environment".into(),
        };
        eprintln!("token for {principal} ({}{only}). It is shown once; give it to that client as SHADOW_STORE_TOKEN.", scopes.join(", "));
        return Ok(0);
    }
    let port: u16 = match a.flag("port") {
        Some(p) => p.parse().map_err(|_| err("usage", format!("bad port {p}")))?,
        None => 7070,
    };
    let gc_every_ms = match a.flag("gc-every") {
        Some(d) => Some(shadow_deploy::gc::parse_duration(d)?.max(1.0) as u64),
        None => None,
    };
    let o = ServeStoreOptions {
        dir: dir.clone(),
        port,
        host: a.flag("host").map(str::to_string),
        public_url: a.flag("public-url").map(|u| u.trim_end_matches('/').to_string()),
        trust_root: a.flag("trust-root").map(str::to_string),
        objects_dir: own.then(|| workspace_root().join("store")),
        objects: objects_flag.as_deref().map(|b| bucket(b, &vars())).transpose()?,
        no_memory: a.on("no-memory"),
        gc_every_ms,
        env_objects: env_objects(a.all("env-objects"))?,
        packs: a.on("packs"),
        admin_token_file: a.on("admin-token-file"),
        tls_cert: a.flag("tls-cert").map(str::to_string),
        tls_key: a.flag("tls-key").map(str::to_string),
        ..Default::default()
    };
    let s = serve_store(o).await?;
    eprintln!("hub for {} on {}{}", dir.display(), s.url, objects_flag.map(|b| format!(", objects in {b}")).unwrap_or_default());
    let key = s.svc.hub_key();
    eprintln!("hub key: {key}\n  servers that read the bucket directly must be started with SHADOW_HUB_KEY={key}");
    if let Some(t) = &s.svc.admin_token {
        eprintln!("admin token (shown once): {t}");
    } else if a.on("admin-token-file") && dir.join("admin-token").exists() {
        eprintln!("admin token: in {}", dir.join("admin-token").display());
    }
    if let Some(u) = &s.setup_url {
        // The link carries a secret: whoever opens it first sets the trust root. Off a terminal it goes to a file.
        if std::io::stderr().is_terminal() || a.on("print-setup-link") {
            eprintln!("no trust root yet. Set it up with a passkey at:\n  {u}");
        } else {
            let f = dir.join("setup-link");
            shadow_deploy::keys::write_private(&f, &format!("{u}\n"))?;
            eprintln!("no trust root yet. The setup link (it holds a secret) is in {}; open it and use your passkey", f.display());
        }
        eprintln!("or from a client with a security key: shadow trust init --human human:you --key ~/.ssh/id_ed25519_sk (using the admin token)");
    }
    crate::wait_for_stop().await;
    eprintln!("SIGINT: stopping");
    match tokio::time::timeout(std::time::Duration::from_secs(10), s.close()).await {
        Ok(()) => Ok(0),
        Err(_) => Ok(1),
    }
}

/// `shadow serve --code-store <dir>`: serve the CodeStore effect with crate shadow-codestore's
/// store service, its control state in <dir> (or, with --code-store-objects <bucket>, in the
/// bucket under c/ and stores' objects at their locations), for the program's links at its
/// publicUrl config.
pub async fn code_store_host(a: &Args, public_url: Option<&str>) -> R<Option<(Arc<tenancy::StoreHost>, Arc<dyn shadow_server::CodeStoreHost>)>> {
    for (old, new) in [("hub-store", "code-store"), ("hub-store-objects", "code-store-objects"), ("hub-store-packs", "code-store-packs")] {
        if a.has(old) {
            return Err(err("usage", format!("--{old} is now --{new} (the HubStore effect is CodeStore)")));
        }
    }
    let Some(dir) = a.flag("code-store").filter(|d| !d.is_empty()) else {
        if a.flag("code-store-objects").is_some() {
            return Err(err("usage", "--code-store-objects goes with --code-store <dir>"));
        }
        return Ok(None);
    };
    let log: shadow_codestore::service::Log = Arc::new(|m: &str| eprintln!("{m}"));
    // Projects' garbage collection, usage reports, and
    // (tests and private deployments only) own buckets over http:// or at private addresses.
    let gc_every_ms = match a.flag("gc-every") {
        Some(d) => Some(shadow_deploy::gc::parse_duration(d)?.max(1.0) as u64),
        None => None,
    };
    let o = tenancy::HubOptions {
        dir: PathBuf::from(dir),
        public_url: public_url.map(|u| u.trim_end_matches('/').to_string()),
        objects: a.flag("code-store-objects").map(|b| bucket(b, &vars())).transpose()?,
        machine_id: a.flag("machine-id").map(str::to_string),
        gc_every_ms,
        // Projects' stores become format 2 as each starts, and their clients send and read packs.
        packs: a.on("code-store-packs"),
        on_usage: a.flag("usage-webhook").map(|u| shadow_codestore::limits::usage_webhook(u, log.clone())),
        own_buckets_allow_http: a.on("own-buckets-allow-http"),
        own_buckets_allow_private: a.on("own-buckets-allow-private"),
        log: Some(log),
        ..Default::default()
    };
    let host = Arc::new(tenancy::StoreHost::open(o).await?);
    let plug: Arc<dyn shadow_server::CodeStoreHost> = Arc::new(shadow_codestore::storehost::StorePlug(host.clone()));
    Ok(Some((host, plug)))
}
