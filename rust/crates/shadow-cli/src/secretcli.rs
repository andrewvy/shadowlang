//! `shadow secret ..`: what an environment's code uses and nobody reads. A value is typed at a
//! prompt or read from stdin, sealed here to the environment's public key, and never printed or
//! sent anywhere in the clear. Each change is a signed record. Where changes need approval it waits
//! for that, because a swapped key can do as much harm as swapped code.

use crate::approve::Change;
use crate::envcli::secret_rows;
use crate::flags::{no_verb, quoted};
use crate::term::look;
use crate::workspace::{DEV_ENV, R, Workspace, err, err_help};
use crate::{Args, finish_when_approved, out, saving, servers, typed};
use serde_json::{Map, Value, json};
use shadow_core::text::line;
use shadow_deploy::keys::write_private;
use shadow_deploy::records::EnvRecord;
use shadow_deploy::secrets::{
    KEY_PREFIX, SIGNING, SecretRef, check_name, env_public_key, generate, key_fingerprint, key_opens, normalize_origin, object_key, public_of, refs_of, seal,
};
use shadow_deploy::tables::Done;
use shadow_deploy::util::{iso_now, now_ms};
use shadow_lang::diagnostics::close_matches;
use shadow_lang::typecheck::list;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};

const VERBS: &[&str] = &["ls", "set", "rm", "keygen"];

pub(crate) async fn command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let words = &a.pos[1..];
    let verb = words.first().map_or("ls", String::as_str);
    let Some(env) = words.get(1).map(|w| w.trim()).filter(|w| !w.is_empty()) else {
        return match verb {
            "ls" => of_all(ws, json).await,
            verb if VERBS.contains(&verb) || verb == "delete" => {
                let more = if verb == "keygen" { "" } else { " API_KEY" };
                Err(err_help("usage", "say which environment", "S0801", &[&format!("`shadow secret {verb} prod{more}`"), "`shadow env` lists them"]))
            }
            other => Err(no_verb("secret", other, VERBS)),
        };
    };
    if verb != "delete" && !VERBS.contains(&verb) {
        return Err(no_verb("secret", verb, VERBS));
    }
    let (r, _) = ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("no environment {env}")))?;
    adopt_env_key(ws, &r);
    match verb {
        "ls" => of_one(ws, &r, json),
        "keygen" => keygen(ws, a, &r, json).await,
        "set" => set(ws, a, &r, json).await,
        _ => remove(ws, a, &r, json).await,
    }
}

/// The secret that a command names after its environment.
fn named<'a>(a: &'a Args, env: &str) -> R<&'a str> {
    let words = &a.pos[3.min(a.pos.len())..];
    let env = quoted(env);
    let Some(first) = words.first() else {
        let help = format!("`shadow secret set {env} API_KEY --for https://api.example.com`");
        return Err(err_help("usage", "say what the secret is called", "S0801", &[&help]));
    };
    let name = first.split('=').next().unwrap_or_default();
    // Whatever follows would be its value.
    if name.len() < first.len() || words.len() > 1 {
        let help = format!("`shadow secret set {env} {} --for https://api.example.com` asks for it, or reads it from a file: `< key.txt`", quoted(name));
        let says = "a secret's value doesn't go on the command line, which your shell keeps in its history";
        return Err(err_help("usage", says, "S0801", &[&help]));
    }
    check_name(name)?;
    Ok(name)
}

/// Where a secret may go: "for https://api.example.com", "only to sign with".
pub fn places(allowed: &[String]) -> String {
    let to: Vec<String> = allowed.iter().filter(|o| *o != SIGNING).map(|o| line(o)).collect();
    match (to.is_empty(), to.len() < allowed.len()) {
        (true, true) => "only to sign with".into(),
        (true, false) => "for nothing".into(),
        (false, signs) => format!("for {}{}", list(&to), if signs { ", and to sign with" } else { "" }),
    }
}

/// `shadow secret set <env> <name> [--for <origin>|signing]`. The first one of an environment comes
/// with the key that all of them are sealed to.
async fn set(ws: &mut Workspace, a: &Args, r: &EnvRecord, json: bool) -> R<u8> {
    let (env, since) = (&r.env, iso_now());
    let name = named(a, env)?;
    let mut refs = refs_of(r);
    let mut allowed = vec![];
    for to in a.all("for").iter().flat_map(|s| s.split(',')).map(str::trim).filter(|s| !s.is_empty()) {
        allowed.push(normalize_origin(to)?);
    }
    if allowed.is_empty() {
        let Some(had) = refs.get(name) else {
            let help = ["`--for https://api.example.com`: the code can send it there and nowhere else", "`--for signing`: the code can only sign with it"];
            return Err(err_help("usage", format!("say where {name} may go"), "S0801", &help));
        };
        allowed = had.allowed.clone();
    }
    let value = if std::io::stdin().is_terminal() {
        typed::hidden(name, &format!("shadow secret set {} {name} --for {} < <file>", quoted(env), allowed.join(",")))?
    } else {
        let mut value = String::new();
        std::io::stdin().read_to_string(&mut value).map_err(|e| err("io", e.to_string()))?;
        value.strip_suffix('\n').map(|v| v.strip_suffix('\r').unwrap_or(v)).unwrap_or(&value).to_string()
    };
    if value.is_empty() {
        let help = format!("type it when you are asked, or give a file: `shadow secret set {} {name} --for {} < key.txt`", quoted(env), allowed.join(","));
        return Err(err_help("usage", format!("the value of {name} is empty"), "S0801", &[&help]));
    }

    let has = env_public_key(r);
    let key = if has.is_none() { Some(NewKey::first(ws, env)?) } else { None };
    let public = key.as_ref().map(|k| k.public.clone()).or(has).unwrap_or_default();
    let (sealed, digest) = seal(&public, env, name, value.as_bytes())?;
    drop(value);
    ws.store.put_if_absent(&object_key(env, &digest), &sealed).await.map_err(|e| err("store", e.to_string()))?;
    let is_new = refs.insert(name.into(), SecretRef { hash: digest.clone(), allowed: allowed.clone(), by: ws.identity.clone(), at: now_ms() }).is_none();
    let r = match change(ws, a, json, env, key.as_ref(), json!(refs)).await? {
        Change::Done(r) => r,
        Change::Waits(code) => return Ok(code),
    };
    let look = look(ws);
    let what = if is_new { format!("the secret {}", look.bold(name)) } else { format!("a new value for {}", look.bold(name)) };
    let mut lines = vec![look.done(&format!("{env} has {what}, {}", places(&allowed)))];
    if key.is_some() {
        lines.extend(about_key(ws, env));
    }
    let data = json!({ "env": env, "name": name, "hash": digest, "for": allowed, "seq": r.seq });
    Ok(servers::tell(ws, json, &lines.join("\n"), data, Done { record: &r, got: None, since: &since }, servers::HAS).await)
}

async fn remove(ws: &mut Workspace, a: &Args, r: &EnvRecord, json: bool) -> R<u8> {
    let (env, since) = (&r.env, iso_now());
    let name = named(a, env)?;
    let mut refs = refs_of(r);
    if refs.shift_remove(name).is_none() {
        let help = match close_matches(name, &refs.keys().cloned().collect::<Vec<_>>()).first() {
            Some(other) => format!("a secret with a similar name exists: `{other}`"),
            None => format!("`shadow secret ls {}` lists those it has", quoted(env)),
        };
        return Err(err_help("missing", format!("{env} has no secret {name}"), "S0504", &[&help]));
    }
    let left = if refs.is_empty() { Value::Null } else { json!(refs) };
    let r = match change(ws, a, json, env, None, left).await? {
        Change::Done(r) => r,
        Change::Waits(code) => return Ok(code),
    };
    let look = look(ws);
    let text = look.done(&format!("{env} no longer has the secret {}", look.bold(name)));
    Ok(servers::tell(ws, json, &text, json!({ "env": env, "removed": name }), Done { record: &r, got: None, since: &since }, servers::HAS).await)
}

/// `shadow secret keygen <env>`: the key for its secrets before the first of them, or with `--force`
/// another one, which none of those it has are sealed to.
async fn keygen(ws: &mut Workspace, a: &Args, r: &EnvRecord, json: bool) -> R<u8> {
    let (env, refs) = (&r.env, refs_of(r));
    let another = env_public_key(r).is_some();
    if another && !a.on("force") {
        let help = "`--force` makes another one, and each of its secrets has to be set again then";
        return Err(err_help("exists", format!("{env} has a key for its secrets already"), "S0505", &[help]));
    }
    let key = NewKey::make(ws, env)?;
    match change(ws, a, json, env, Some(&key), Value::Null).await? {
        Change::Done(_) => {}
        Change::Waits(code) => return Ok(code),
    }
    let look = look(ws);
    let mut lines = vec![look.done(&format!("{env} has {} key for its secrets", if another { "another" } else { "a" }))];
    lines.extend(about_key(ws, env));
    if !refs.is_empty() {
        lines.push("\nIts secrets have to be set again:".into());
        lines.extend(refs.iter().map(|(name, s)| format!("  {}", to_set(env, name, &s.allowed))));
    }
    let file = env_key_path(&ws.root, env).display().to_string();
    out(json, &lines.join("\n"), json!({ "env": env, "publicKey": key.public, "keyFile": file }));
    Ok(0)
}

/// The command that sets a secret.
pub fn to_set(env: &str, name: &str, allowed: &[String]) -> String {
    let to: String = allowed.iter().map(|o| format!(" --for {}", quoted(o))).collect();
    format!("shadow secret set {} {}{to}", quoted(env), quoted(name))
}

fn of_one(ws: &Workspace, r: &EnvRecord, json: bool) -> R<u8> {
    let (look, refs) = (look(ws), refs_of(r));
    let mut lines = secret_rows(&look, refs.iter().map(|(name, s)| (vec![], name.as_str(), s)));
    if lines.is_empty() {
        lines.push(format!("{} has no secrets", r.env));
    } else if let Some(public) = env_public_key(r) {
        let here = key_here(&ws.root, &r.env, &key_fingerprint(&public)).is_some();
        let place = if here { format!("is in {}", saving::from_here(&env_key_path(&ws.root, &r.env))) } else { "isn't in this project's folder".into() };
        lines.extend([String::new(), look.dim(&format!("The key that opens them {place}"))]);
    }
    out(json, &lines.join("\n"), listed(r));
    Ok(0)
}

fn listed(r: &EnvRecord) -> Value {
    json!({ "env": r.env, "publicKey": env_public_key(r), "secrets": refs_of(r) })
}

/// The secrets of every environment.
async fn of_all(ws: &mut Workspace, json: bool) -> R<u8> {
    let mut all = vec![];
    for env in ws.envs.list().await? {
        all.extend(ws.envs.get(&env).await?.map(|(r, _)| (refs_of(&r), r)));
    }
    let look = look(ws);
    let cells = all.iter().flat_map(|(refs, r)| {
        let env = |i: usize| vec![if i == 0 { look.bold(&r.env) } else { String::new() }];
        refs.iter().enumerate().map(move |(i, (name, s))| (env(i), name.as_str(), s))
    });
    let mut lines = secret_rows(&look, cells);
    if lines.is_empty() {
        lines.push("No environment has secrets".into());
    }
    out(json, &lines.join("\n"), all.iter().map(|(_, r)| listed(r)).collect());
    Ok(0)
}

/// Change what an environment has of secrets, and their key where a new one comes with that.
async fn change(ws: &mut Workspace, a: &Args, json: bool, env: &str, key: Option<&NewKey>, secrets: Value) -> R<Change> {
    let who = ws.identity.clone();
    let mut set = Map::from_iter([("secrets".to_string(), secrets)]);
    set.extend(key.map(|k| ("secretsKey".to_string(), json!(format!("{KEY_PREFIX}{}", k.public)))));
    let done = match ws.envs.set_config(env, set, &who, None).await {
        Ok(r) => Ok(Change::Done(Box::new(r))),
        // A secret sealed again is another ciphertext, so this one is finished by its request.
        Err(e) if e.code == "pending" => finish_when_approved(ws, a, json, &e).await,
        Err(e) => Err(e),
    };
    match (&done, key) {
        (Ok(Change::Done(r)), _) => adopt_env_key(ws, r),
        (Ok(Change::Waits(_)), Some(k)) if !json => {
            println!("\nThe key that opens it is new, and in {} until then.", saving::from_here(&k.file));
        }
        (Err(_), Some(k)) => k.forget(),
        _ => {}
    }
    done
}

// ---------- the key that opens them ----------

/// A key that an environment doesn't have yet. Its private half is in a file of its own until the
/// environment names the public one, so a change that waits or is refused leaves the one before in
/// place.
struct NewKey {
    public: String,
    file: PathBuf,
    /// Whether it was here before this command.
    waited: bool,
}

impl NewKey {
    fn make(ws: &Workspace, env: &str) -> R<NewKey> {
        let (private, public) = generate();
        let file = fresh_key_path(&env_key_path(&ws.root, env), &public);
        std::fs::create_dir_all(file.parent().unwrap_or(&ws.root)).map_err(|e| err("io", e.to_string()))?;
        write_private(&file, &private)?;
        Ok(NewKey { public, file, waited: false })
    }

    /// For the first secret of an environment. One that came with another secret, which waits for
    /// an approval, is for this one too: they are all sealed to one key.
    fn first(ws: &Workspace, env: &str) -> R<NewKey> {
        let key = env_key_path(&ws.root, env);
        let files = std::fs::read_dir(key.parent().unwrap_or(&ws.root)).into_iter().flatten().flatten().map(|f| f.path());
        let waits = |file: PathBuf| {
            let public = public_of(std::fs::read_to_string(&file).ok()?.trim()).ok()?;
            (fresh_key_path(&key, &public) == file).then_some(NewKey { public, file, waited: true })
        };
        match files.filter_map(waits).next() {
            Some(key) => Ok(key),
            None => NewKey::make(ws, env),
        }
    }

    /// The change that would have brought it didn't go through.
    fn forget(&self) {
        if !self.waited {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// Where a new key is, and who needs it.
fn about_key(ws: &Workspace, env: &str) -> Vec<String> {
    let (look, file) = (look(ws), saving::from_here(&env_key_path(&ws.root, env)));
    let mut lines = vec![look.below(&format!("The key that opens its secrets is new, in {file}."))];
    if env != DEV_ENV {
        let (takes, nowhere) = match &ws.hub {
            Some(_) => ("`shadow hub server add` takes it to a server.", "nowhere else, not on the Hub either"),
            None => ("Its servers need it: --env-key-file, or SHADOW_ENV_KEY.", "nowhere else"),
        };
        lines.push(look.below(&format!("{takes} It is {nowhere}, so keep it.")));
    }
    lines
}

/// Where this workspace keeps an environment's private key.
pub fn env_key_path(root: &Path, env: &str) -> PathBuf {
    root.join("env-keys").join(format!("{env}.key"))
}

/// Where a new private key waits for the environment to name its public half.
fn fresh_key_path(key: &Path, public: &str) -> PathBuf {
    waiting_key_path(key, &key_fingerprint(public))
}

fn waiting_key_path(key: &Path, fingerprint: &str) -> PathBuf {
    key.with_extension(format!("key.{}", fingerprint.get(..12).unwrap_or(fingerprint)))
}

/// The environment names the public half of a key that waited here: from now on it is its key.
pub fn adopt_env_key(ws: &Workspace, r: &EnvRecord) {
    if let Some(public) = env_public_key(r) {
        adopt(&env_key_path(&ws.root, &r.env), &key_fingerprint(&public));
    }
}

fn adopt(key: &Path, fingerprint: &str) {
    let _ = std::fs::rename(waiting_key_path(key, fingerprint), key);
}

/// The private key kept under `root` that opens what is sealed to the one with this fingerprint.
pub fn key_here(root: &Path, env: &str, sealed_to: &str) -> Option<String> {
    let file = env_key_path(root, env);
    // It may have been approved after the command that made it had ended.
    adopt(&file, sealed_to);
    std::fs::read_to_string(file).ok().filter(|k| key_opens(k, sealed_to))
}
