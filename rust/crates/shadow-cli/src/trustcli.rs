//! `shadow trust ..`: who can approve changes, and what needs that. It is in the project's trust
//! log, whose entries people who can approve already have signed. `shown` says how it stands now.

mod shown;

use crate::admin::{Landed, RuleFlags, env_rule, key_for, list_pending_trust, parse_ttl, pending_trust, sign_and_land, trust_init};
use crate::envcli::needs;
use crate::flags::{no_verb, quoted};
use crate::requestcli::{self, of_these};
use crate::term::{self, look};
use crate::workspace::{R, Workspace, err, err_help, human_keys, human_signer, write_config};
use crate::{Args, approve, out, saving, to_v};
use serde_json::{Map, Value, json};
use shadow_codebase::TableNames;
use shadow_core::error::Help;
use shadow_core::text::line;
use shadow_deploy::comments::About;
use shadow_deploy::keys::expand_home;
use shadow_deploy::look::Look;
use shadow_deploy::records::{EnvRecord, adoption_of};
use shadow_deploy::renew;
use shadow_deploy::trust::{AlgPolicy, BranchRule, EnvRule, Trust, TrustKey, branch_name_ok};
use shadow_deploy::util::{count, day, handle, iso, now_ms};
use shadow_deploy::{Sign, SshKeygenSigner, approved_with};
use shadow_lang::core::table_library;
use shadow_lang::diagnostics::close_matches;

const VERBS: &[&str] = &["show", "init", "env", "branch", "add-key", "revoke", "pending", "sign", "hub", "algorithms"];

/// The options that say what changes to an environment need.
const RULE: &[&str] = &["approvals", "min", "strict", "approve", "writes", "irreversible-min", "not-initiator", "rollback", "relaxed", "off"];

pub(crate) async fn command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let verb = a.pos.get(1).map_or("show", String::as_str);
    let what = a.pos.get(2).map(|w| w.trim()).filter(|w| !w.is_empty());
    let say = |what: &str, help: &str| Err(err_help("usage", format!("say {what}"), "S0801", &[help]));
    match (verb, what) {
        ("show", _) => show(ws, json).await,
        ("init", _) => init(ws, a, json).await,
        ("env", Some(env)) => of_env(ws, a, env, json).await,
        ("branch", Some(branch)) => of_branch(ws, a, branch, json).await,
        ("add-key", Some(who)) => add_key(ws, a, who, json).await,
        ("revoke", Some(key)) => revoke(ws, a, key, json).await,
        ("pending", _) => pending(ws, json).await,
        ("sign", Some(id)) => {
            let id = requestcli::newest(ws, About::Trust(id.into())).await?.id();
            sign(ws, a, &id, json).await
        }
        ("hub" | "gate", key) => hub_key(ws, a, key, json).await,
        ("algorithms", _) => algorithms(ws, a, json).await,
        ("env", None) => say("which environment", "`shadow trust env prod --approvals 1` asks for one before anything in prod changes"),
        ("branch", None) => say("which branch", "`shadow trust branch main --approvals 1` asks for one before an agent's change gets into main"),
        ("add-key", None) => say("whose key it is", "`shadow trust add-key ada`"),
        ("revoke", None) => say("which key", "`shadow trust` lists them"),
        ("sign", None) => say("which change", "`shadow trust pending` lists those that wait"),
        (other, _) => Err(no_verb("trust", other, VERBS)),
    }
}

/// The trust log of a project where somebody can approve already.
async fn log(ws: &mut Workspace) -> R<std::sync::Arc<Trust>> {
    let none = || err_help("usage", "nobody can approve changes here yet", "S0607", &["`shadow trust init` sets up who can"]);
    ws.envs.trust().await?.ok_or_else(none)
}

async fn show(ws: &mut Workspace, json: bool) -> R<u8> {
    let Some(t) = ws.envs.trust().await? else {
        if ws.hub.is_none() {
            return Err(approve::takes_a_hub());
        }
        let next = format!("Next: {} sets up who can", look(ws).bold("shadow trust init"));
        out(json, &format!("Nobody can approve changes here yet\n\n{next}"), Value::Null);
        return Ok(0);
    };
    let revoked = |(id, (k, why)): (&String, &(TrustKey, String))| json!({ "keyId": id, "principal": k.principal, "reason": why });
    let data = json!({
        "root": t.root, "seq": t.seq, "keys": t.keys.values().collect::<Vec<_>>(), "envs": to_v(&t.envs), "branches": to_v(&t.branches),
        "policy": to_v(&t.policy), "dev": t.dev, "hubKey": t.hub_key, "revoked": t.revoked.iter().map(revoked).collect::<Vec<_>>(),
    });
    out(json, &shown::view(ws, &t).await?, data);
    Ok(0)
}

/// `shadow trust init`: on a Hub with a passkey, else with security keys, or with a key in a file
/// to try it out (`--dev`).
async fn init(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let me = (ws.hub.is_some() || a.on("dev")).then(|| ws.identity.clone()).filter(|me| me.starts_with("human:"));
    let named = a.flag("human").map(person);
    let Some(who) = named.or(me) else {
        let help = [
            "`shadow trust init --human ada --key ~/.ssh/id_ed25519_sk`: with a security key",
            "`shadow trust init --human ada --dev`: with a key in a file, to try it out",
        ];
        return Err(err_help("usage", "say who can approve", "S0801", &help));
    };
    let (dev, files) = (a.on("dev"), a.all("key"));
    if !dev && files.is_empty() && ws.hub.is_some() {
        if ws.envs.trust().await?.is_some() {
            let help = ["`shadow trust` says who", "`shadow trust add-key <name>` adds someone"];
            return Err(err_help("exists", "people can approve changes here already", "S0505", &help));
        }
        return Ok(match approve::trust_log(ws, a, json, &who).await? {
            Ok(t) => {
                out(json, &shown::view(ws, &t).await?, json!({ "root": t.root }));
                0
            }
            Err(code) => code,
        });
    }
    let mut holders: Vec<Box<dyn Sign>> = vec![];
    if dev {
        holders.push(Box::new(ws.envs.keys.ensure(&who).await?));
    } else if files.is_empty() {
        let help = "`ssh-keygen -t ed25519-sk -O verify-required` makes one, and `--key ~/.ssh/id_ed25519_sk` names it";
        return Err(err_help("usage", "approving takes a security key", "S0801", &[help]));
    }
    for file in files.iter().filter(|_| !dev) {
        holders.push(Box::new(SshKeygenSigner::new(&who, &expand_home(file).to_string_lossy())?));
    }
    let threshold = a.flag("threshold").and_then(|t| t.parse().ok());
    let t = trust_init(ws.store.as_ref(), &holders.iter().map(|h| h.as_ref()).collect::<Vec<_>>(), dev, threshold).await?;
    ws.config.insert("trustRoot".into(), json!(t.root));
    ws.config.entry("identity").or_insert_with(|| json!(who));
    if let Some(file) = files.first().filter(|_| !dev) {
        let mut keys = human_keys(ws);
        keys.insert(who.clone(), kept(file));
        ws.config.insert("humanKeys".into(), Value::Object(keys));
    }
    write_config(&ws.root, &ws.config)?;

    let look = look(ws);
    let name_of = if look.who(&who) == "you" { "You".into() } else { look.who(&who) };
    let mut lines = vec![look.done(&format!("{name_of} can approve changes now")), String::new(), shown::view(ws, &t).await?, String::new()];
    if !dev && files.len() == 1 {
        lines.push(format!(
            "Add another key now, or losing this one locks you out: {}",
            look.bold(&format!("shadow trust add-key {} --key <file>", quoted(&name(&who))))
        ));
    }
    lines.push(format!("Give each server the root, and it takes no other log than this one: SHADOW_TRUST_ROOT={}", t.root));
    out(json, &lines.join("\n"), json!({ "root": t.root }));
    Ok(0)
}

/// `ada` and `human:ada` are the same person.
fn person(who: &str) -> String {
    if who.contains(':') { who.into() } else { format!("human:{who}") }
}

fn name(principal: &str) -> String {
    principal.split_once(':').map_or(principal, |(_, name)| name).into()
}

// ---------- what needs an approval ----------

/// Whether the options of a command say what changes to its environment need.
pub fn sets_a_rule(a: &Args) -> bool {
    RULE.iter().any(|flag| a.has(flag))
}

/// Whether they say that its changes need nobody.
fn asks_nobody(a: &Args) -> bool {
    a.on("relaxed") || a.on("off") || a.flag("approvals") == Some("0")
}

fn number(a: &Args, flag: &str) -> R<Option<i64>> {
    a.flag(flag).map(|v| v.parse::<i64>().map_err(|_| err("usage", format!("--{flag} takes a number, not {v}")))).transpose()
}

/// `shadow trust env <env>`, and `shadow env set <env>` with one of the options for its rule.
/// Without one it says what the rule is.
pub async fn of_env(ws: &mut Workspace, a: &Args, env: &str, json: bool) -> R<u8> {
    if !sets_a_rule(a) {
        let trust = ws.envs.trust().await?;
        let rule = trust.as_ref().and_then(|t| t.rule(env));
        if rule.is_none() && ws.envs.get(env).await?.is_none() {
            return Err(err("missing", format!("no environment {env}")));
        }
        let words = needed(ws, trust.as_deref(), env).await?;
        out(json, &format!("{env} needs {}", words.as_deref().unwrap_or("no approvals")), json!({ "env": env, "rule": rule }));
        return Ok(0);
    }
    let r = match set_env_rule(ws, env, a, json, approve::ONCE).await? {
        Ok(r) => r,
        Err(code) => return Ok(code),
    };
    let look = look(ws);
    let mut says = look.done(&r.message);
    if ws.envs.get(env).await?.is_none() {
        says += &format!("\n  There is no {} yet: {}", line(env), look.bold(&format!("shadow env create {}", quoted(env))));
    }
    out(json, &says, to_v(&r));
    Ok(0)
}

/// What changes to `env` need, in words. None: nobody has to approve them.
async fn needed(ws: &mut Workspace, trust: Option<&Trust>, env: &str) -> R<Option<String>> {
    match ws.envs.get(env).await? {
        Some((r, _)) => needs(ws, &r).await,
        None => Ok(trust.and_then(|t| Some(t.rule(env)?.words(t.humans())))),
    }
}

/// Says in the trust log what changes to `env` need. Err(code): nobody can approve changes here
/// yet, and the command said how to set that up.
pub async fn set_env_rule(ws: &mut Workspace, env: &str, a: &Args, json: bool, later: &str) -> R<Result<Landed, u8>> {
    let approvals = number(a, "approvals")?.or(number(a, "min")?);
    let mut rule = None;
    if !asks_nobody(a) {
        rule = Some(env_rule(RuleFlags {
            approve: a.flag("approve").map(str::to_string),
            writes: a.all("writes").iter().flat_map(|w| w.split(',')).map(str::trim).filter(|w| !w.is_empty()).map(str::to_string).collect(),
            min: approvals,
            irreversible_min: number(a, "irreversible-min")?,
            not_initiator: a.on("not-initiator").then_some(true),
            rollback: a.flag("rollback").map(str::to_string),
        })?);
    }
    if let Some(r) = rule.as_mut().filter(|r| !r.writes.is_empty()) {
        r.writes = made_as(ws, env, a.flag("on").unwrap_or("main"), &r.writes).await?;
    }
    let had = ws.envs.trust().await?;
    let same = rule.as_ref() == had.as_ref().and_then(|t| t.rule(env)).map(|r| EnvRule { adopt: None, ..r.clone() }).as_ref();
    // Where approvals don't cover what an environment serves, the rule set again approves that.
    if same && ws.envs.get(env).await.is_ok() {
        return Ok(Ok(unchanged(had.as_deref(), &json!({ "op": "env", "env": env, "rule": rule }))));
    }
    if let Some(r) = rule.as_mut()
        && let Some(cur) = ws.store.get(&format!("refs/env/{env}")).await.map_err(|e| err("store", e.to_string()))?
        && let Ok(rec) = serde_json::from_str::<EnvRecord>(&cur.body)
    {
        r.adopt = adoption_of(&rec);
    }
    // Setting up who approves takes a person's time, so it comes once the rule is known to be right.
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(Err(code)),
    };
    if let Some(r) = &rule {
        can_meet(ws, &trust, env, r.min, r.not_initiator)?;
    }
    let entry = entry(&trust, &who, "env", json!({ "env": env, "rule": rule }));
    let signers = approvers(ws, a, a.flag("key")).await?;
    if let Some(r) = rule.filter(|_| !signers.is_empty()) {
        let serves = r.adopt.map(|a| format!("It serves {}.", term::aside().version(&a.ns)));
        let as_it_is: Vec<String> = serves.into_iter().chain(approved_with(&mut ws.envs.cb, &trust, &entry).await?).collect();
        if !as_it_is.is_empty() {
            eprintln!("Signing this also approves {} as it is now:", line(env));
            as_it_is.iter().for_each(|l| eprintln!("{}", term::aside().below(l)));
        }
    }
    let r = signed(ws, &trust, entry, None, &signers).await?;
    approve::trust_change(ws, a, json, r, later).await
}

/// `shadow trust branch <branch>`: which changes get into a branch only through a merge request that
/// people approved.
async fn of_branch(ws: &mut Workspace, a: &Args, branch: &str, json: bool) -> R<u8> {
    if !branch_name_ok(branch) {
        return Err(err("usage", format!("no branch can be called {}", line(branch))));
    }
    if !["approvals", "always", "not-initiator", "off"].iter().any(|flag| a.has(flag)) {
        let trust = ws.envs.trust().await?;
        let rule = trust.as_ref().and_then(|t| t.branch_rule(branch));
        if rule.is_none() {
            // It is there, or this says that it isn't.
            ws.envs.cb.ns_hash_of(branch).await?;
        }
        let words = rule.map_or_else(|| "no approvals".into(), |r| r.words());
        out(json, &format!("branch {branch} needs {words}"), json!({ "branch": branch, "rule": rule }));
        return Ok(0);
    }
    let when = if a.on("always") { "always" } else { "agent" };
    let rule = BranchRule { when: when.into(), min: number(a, "approvals")?.unwrap_or(1), not_initiator: a.on("not-initiator").then_some(true) };
    let rule = (!asks_nobody(a)).then_some(rule);
    let had = ws.envs.trust().await?;
    if rule.as_ref() == had.as_ref().and_then(|t| t.branch_rule(branch)) {
        return landed(ws, a, json, unchanged(had.as_deref(), &json!({ "op": "branch", "branch": branch, "rule": rule }))).await;
    }
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(code),
    };
    if let Some(r) = &rule {
        can_meet(ws, &trust, branch, r.min, r.not_initiator)?;
    }
    add(ws, a, json, &trust, "branch", json!({ "branch": branch, "rule": rule })).await
}

/// A rule that takes more people than there are would let nothing change any more.
fn can_meet(ws: &Workspace, trust: &Trust, what: &str, min: i64, not_initiator: Option<bool>) -> R<()> {
    trust.can_meet(what, min, not_initiator).map_err(|mut e| {
        let key = if ws.hub.is_some() { "" } else { " --key <file>" };
        e.help.push(Help::msg(format!("`shadow trust add-key <name>{key}` adds someone who can")));
        e
    })
}

/// The names that these tables were made with, which they keep when they are renamed.
async fn made_as(ws: &mut Workspace, env: &str, branch: &str, tables: &[String]) -> R<Vec<String>> {
    let mut versions = vec![ws.envs.cb.ns_hash_of(branch).await?];
    versions.extend(ws.envs.get(env).await?.and_then(|(cur, _)| cur.ns));
    let mut names = vec![];
    for h in versions {
        let ns = ws.envs.cb.get_ns(&h).await?;
        ws.envs.cb.load_ns(&ns).await?;
        names.push(TableNames::new(&ws.envs.cb, &ns));
    }
    let mut out: Vec<String> = vec![];
    for t in tables {
        let Some(made) = names.iter().find_map(|n| n.made(t)) else {
            let (all, mut e) = (names[0].all(), err("missing", format!("{branch} has no table '{t}'")));
            match close_matches(t, &all).first() {
                Some(c) => e.help.push(Help::msg(format!("a table with a similar name exists: `{c}`"))),
                None if !all.is_empty() => e.notes.push(format!("tables: {}", all.join(", "))),
                None => {}
            }
            return Err(e);
        };
        if made != t && table_library(made).is_none() {
            eprintln!("The table {t} was made as {made}. The rule keeps that name, so it holds however the table is renamed.");
        }
        if !out.iter().any(|x| x == made) {
            out.push(made.to_string());
        }
    }
    Ok(out)
}

// ---------- entries of the log ----------

fn entry(trust: &Trust, who: &str, op: &str, says: Value) -> Value {
    let mut entry = Map::from_iter([("op".to_string(), json!(op))]);
    entry.extend(says.as_object().cloned().unwrap_or_default());
    trust.next(entry, who)
}

/// An entry with the signatures that can be given here: `new`, for the key that it adds, and those
/// of people who can approve.
async fn signed(ws: &Workspace, trust: &Trust, entry: Value, new: Option<&dyn Sign>, others: &[Box<dyn Sign>]) -> R<Landed> {
    let others = others.iter().map(|s| s.as_ref()).filter(|s| new.is_none_or(|new| new.key_id() != s.key_id()));
    sign_and_land(ws.store.as_ref(), trust, entry, &new.into_iter().chain(others).collect::<Vec<_>>()).await
}

/// What a command answers that asks for the rule there is.
fn unchanged(trust: Option<&Trust>, entry: &Value) -> Landed {
    let what = trust.map_or_else(|| "nothing needs approvals".into(), |t| t.after(entry));
    Landed { landed: true, id: trust.map(|t| t.head.clone()).unwrap_or_default(), message: format!("Nothing changed: {what}"), link: None }
}

/// Add an entry, and say what is so then.
async fn add(ws: &mut Workspace, a: &Args, json: bool, trust: &Trust, op: &str, says: Value) -> R<u8> {
    let entry = entry(trust, &ws.identity, op, says);
    let signers = approvers(ws, a, a.flag("key")).await?;
    let r = signed(ws, trust, entry, None, &signers).await?;
    landed(ws, a, json, r).await
}

/// Say how a change to the log went, after waiting for the people it needs when someone is here to.
async fn landed(ws: &mut Workspace, a: &Args, json: bool, r: Landed) -> R<u8> {
    match approve::trust_change(ws, a, json, r, approve::ONCE).await? {
        Ok(r) => out(json, &look(ws).done(&r.message), to_v(&r)),
        Err(code) => return Ok(code),
    }
    Ok(0)
}

/// Humans who sign trust changes from this machine: --by/--key, or the configured keys;
/// under a development root, a software human key held here.
async fn approvers(ws: &mut Workspace, a: &Args, key: Option<&str>) -> R<Vec<Box<dyn Sign>>> {
    let hk = human_keys(ws);
    let by = a.flag("by").map(person).or_else(|| {
        if ws.identity.starts_with("human:") && (hk.contains_key(&ws.identity) || key.is_some()) {
            Some(ws.identity.clone())
        } else {
            hk.keys().next().cloned()
        }
    });
    let Some(by) = by else {
        let Some(t) = ws.envs.trust().await? else { return Ok(vec![]) };
        if !t.dev {
            return Ok(vec![]);
        }
        let mut cands = vec![ws.identity.clone()];
        cands.extend(t.human_principals());
        let mine = cands.into_iter().find(|p| p.starts_with("human:") && ws.envs.keys.has(p) && !t.keys_of(p).is_empty());
        return Ok(match mine {
            Some(p) => vec![human_signer(ws, &p, None).await?],
            None => vec![],
        });
    };
    Ok(vec![human_signer(ws, &by, key).await?])
}

async fn pending(ws: &mut Workspace, json: bool) -> R<u8> {
    let trust = log(ws).await?;
    let list = list_pending_trust(ws.store.as_ref(), &trust).await?;
    let mut all = ws.envs.waiting(None).await?;
    all.retain(|w| w.kind == "trust");
    let says = if all.is_empty() { "Nothing waits".into() } else { of_these(ws, &all).await? };
    out(json, &says, to_v(&list));
    Ok(0)
}

/// Sign a change to the log that waits.
pub async fn sign(ws: &mut Workspace, a: &Args, id: &str, json: bool) -> R<u8> {
    let trust = log(ws).await?;
    let se = pending_trust(ws.store.as_ref(), id).await?;
    let entry = renew::as_of_now(ws.store.as_ref(), &se.entry).await?;
    let mut what = approve::what_it_does(ws, &trust, &entry).await?;
    what.iter_mut().skip(1).for_each(|l| *l = term::aside().below(l));
    eprintln!("{}\n", what.join("\n"));
    let signers = approvers(ws, a, a.flag("key")).await?;
    let r = signed(ws, &trust, entry, None, &signers).await?;
    landed(ws, a, json, r).await
}

// ---------- keys ----------

async fn add_key(ws: &mut Workspace, a: &Args, who: &str, json: bool) -> R<u8> {
    let (who, files) = (person(who), a.all("key"));
    if !who.starts_with("human:") {
        let help = format!("`shadow agent enroll {}` gives an agent its key", quoted(&who));
        return Err(err_help("usage", "only people can approve", "S0801", &[&help]));
    }
    let trust = log(ws).await?;
    let Some(first) = files.first() else {
        let Some(h) = &ws.hub else {
            let help = format!("`shadow trust add-key {} --key <file>` names their security key", quoted(&name(&who)));
            return Err(err_help("usage", "say which key", "S0801", &[&help]));
        };
        let link = h.enroll_link(&who, false).await.map_err(|e| err("store", e.to_string()))?;
        out(json, &format!("Open this link where you'll use the new passkey:\n  {link}"), json!({}));
        return Ok(0);
    };
    let new = SshKeygenSigner::new(&who, &expand_home(first).to_string_lossy())?;
    let entry = entry(&trust, &ws.identity, "enroll", json!({ "key": key_for(&new, "human", None, None)? }));
    let others = approvers(ws, a, files.get(1).map(String::as_str)).await?;
    let r = signed(ws, &trust, entry, Some(&new), &others).await?;
    landed(ws, a, json, r).await
}

/// The file of a key as the project's config names it, for commands in every folder.
fn kept(file: &str) -> Value {
    let file = expand_home(file);
    json!(std::path::absolute(&file).unwrap_or(file).to_string_lossy())
}

/// `shadow key use <name> <file>`: the security key that someone approves with on this computer.
pub fn use_key(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let [verb, who, file] = [1, 2, 3].map(|i| a.pos.get(i).map(String::as_str).unwrap_or_default());
    if verb != "use" {
        return Err(no_verb("key", verb, &["use"]));
    }
    let who = person(who);
    let signer = SshKeygenSigner::new(&who, &expand_home(file).to_string_lossy())?;
    let mut keys = human_keys(ws);
    keys.insert(who.clone(), kept(file));
    ws.config.insert("humanKeys".into(), Value::Object(keys));
    write_config(&ws.root, &ws.config)?;
    let look = look(ws);
    let mut lines = vec![look.done(&format!("{} approves with {file} here", handle(&who)))];
    if !signer.pub_key.hardware {
        lines.push(format!("  {} a key in a file: it doesn't count where approving takes a security key", look.yellow("!")));
    }
    out(json, &lines.join("\n"), json!({ "principal": who, "keyId": signer.key_id() }));
    Ok(0)
}

/// `key`: its id or how that begins, or whose it is when they have no other.
async fn revoke(ws: &mut Workspace, a: &Args, key: &str, json: bool) -> R<u8> {
    let trust = log(ws).await?;
    let start = key.trim_end_matches('…');
    let begins = |k: &TrustKey| start.len() > "SHA256:".len() && k.key_id.starts_with(start);
    let mut found: Vec<&TrustKey> = trust.keys.get(start).into_iter().collect();
    if found.is_empty() {
        let is_whose = |k: &TrustKey| k.principal == start || handle(&k.principal) == start || name(&k.principal) == start;
        found = trust.keys.values().filter(|k| is_whose(k) || begins(k)).collect();
    }
    let id = match found[..] {
        [k] => k.key_id.clone(),
        [] => return Err(err_help("missing", format!("no key here is {}", line(key)), "S0504", &["`shadow trust` lists them"])),
        _ => {
            let how = |k: &&TrustKey| format!("`shadow trust revoke {}`: {}", shown::id(k), shown::how(&Look::default(), &trust, k));
            let help: Vec<String> = found.iter().map(how).collect();
            let says = format!("{} has {}, say which", line(key), count(found.len() as i64, "key"));
            return Err(err_help("usage", says, "S0801", &help.iter().map(String::as_str).collect::<Vec<_>>()));
        }
    };
    add(ws, a, json, &trust, "revoke", json!({ "keyId": id, "reason": a.flag("reason").unwrap_or("revoked") })).await.map_err(|mut e| {
        if e.code == "trust" && e.help.is_empty() {
            e.help.push(Help::msg("`shadow trust add-key <name>` adds another one that can approve"));
        }
        e
    })
}

/// `shadow agent enroll <agent:name> [--scopes env:staging] [--ttl 30d]`.
pub async fn enroll_agent(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let said = |i: usize| a.pos.get(i).map(String::as_str).unwrap_or_default();
    if said(1) != "enroll" {
        return Err(no_verb("agent", said(1), &["enroll"]));
    }
    let principal = if said(2).contains(':') { said(2).to_string() } else { format!("agent:{}", said(2)) };
    if !principal.starts_with("agent:") {
        return Err(err("usage", "agent principals look like agent:name"));
    }
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(code),
    };
    let mut agent = ws.envs.keys.ensure(&principal).await?;
    if trust.is_over(&agent.key_id) {
        agent = ws.envs.keys.renew(&principal).await?;
    }
    let scopes: Vec<String> = a.flag("scopes").unwrap_or("").split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
    let ends = now_ms() + parse_ttl(a.flag("ttl").unwrap_or("30d"))?;
    // Without scopes it isn't limited to some environments. An empty list would leave it none.
    let key = key_for(&agent, "agent", (!scopes.is_empty()).then_some(scopes), Some(iso(ends)))?;
    let entry = entry(&trust, &who, "enroll", json!({ "key": key }));
    let others = approvers(ws, a, a.flag("key")).await?;
    let r = signed(ws, &trust, entry, Some(&agent), &others).await?;
    let r = match approve::trust_change(ws, a, json, r, approve::ONCE).await? {
        Ok(r) => r,
        Err(code) => return Ok(code),
    };
    let look = look(ws);
    let has = look.done(&format!("{} has a key until {}", look.bold(&principal), day(ends)));
    out(json, &format!("{has}\n  It may {}.\n  The key is in {}.", key.may(), saving::from_here(&ws.root.join("keys"))), to_v(&r));
    Ok(0)
}

// ---------- what else the log says ----------

async fn hub_key(ws: &mut Workspace, a: &Args, key: Option<&str>, json: bool) -> R<u8> {
    let trust = log(ws).await?;
    let info = ws.store.describe().await.ok();
    let key = match key {
        _ if a.on("none") => None,
        // The hybrid key a hub with an Ed25519-only key is ready to move to: it signs with it from
        // the moment this entry lands, and signs its records again.
        _ if a.on("next") => {
            let now = info.as_ref().and_then(|i| i.hub_key.clone()).map_or_else(|| "it says none".into(), |k| format!("it signs with {k}"));
            let none = || err("usage", format!("the Hub has no other key to move to: {now}"));
            Some(info.as_ref().and_then(|i| i.next_hub_key.clone()).ok_or_else(none)?)
        }
        Some(key) => Some(key.to_string()),
        None => {
            let help =
                ["`shadow trust hub ed25519:<key>` names one", "`shadow trust hub --none` takes the key out: the one that the Hub says is its own counts then"];
            let none = || err_help("usage", "this project isn't on a Hub that says which key it signs with", "S0801", &help);
            Some(info.and_then(|i| i.hub_key).ok_or_else(none)?)
        }
    };
    add(ws, a, json, &trust, "hub", json!({ "key": key })).await
}

/// `shadow trust algorithms [--human a,b] [--agent a,b] [--hub a,b] [--retire a] [--distrust a]
/// [--allow a] [--require-post-quantum on|off] [--any]`.
async fn algorithms(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let trust = log(ws).await?;
    let mut pol = if a.on("any") { AlgPolicy::default() } else { trust.policy.algorithms.clone().unwrap_or_default() };
    let list = |v: &str| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
    for (flag, slot) in [("human", &mut pol.human), ("agent", &mut pol.agent), ("hub", &mut pol.hub)] {
        match a.flag(flag) {
            Some("any") => *slot = None,
            Some(v) => *slot = Some(list(v)),
            None => {}
        }
    }
    pol.retired.extend(a.all("retire").iter().flat_map(|v| list(v)));
    pol.distrusted.extend(a.all("distrust").iter().flat_map(|v| list(v)));
    let back = a.allowed();
    pol.retired.retain(|x| !back.contains(x));
    pol.distrusted.retain(|x| !back.contains(x));
    pol.retired.dedup();
    pol.distrusted.dedup();
    match a.flag("require-post-quantum") {
        Some("on" | "true" | "yes") => pol.require_post_quantum = true,
        Some("off" | "false" | "no") => pol.require_post_quantum = false,
        Some(v) => return Err(err("usage", format!("--require-post-quantum on|off, not {v}"))),
        None => {}
    }
    pol.validate().map_err(|e| err("usage", e))?;
    if pol == trust.policy.algorithms.clone().unwrap_or_default() {
        let look = look(ws);
        let says = look.labelled(vec![("Keys", shown::algorithms(&look.of_part(), &pol))]).join("\n");
        // Without an option it only says what they are.
        let asked = ["human", "agent", "hub", "retire", "distrust", "allow", "require-post-quantum", "any"].iter().any(|flag| a.has(flag));
        let says = if asked { format!("The rules are like that already\n\n{says}") } else { says };
        out(json, &says, to_v(&pol));
        return Ok(0);
    }
    let value = if pol == AlgPolicy::default() { Value::Null } else { to_v(&pol) };
    add(ws, a, json, &trust, "policy", json!({ "policy": { "algorithms": value } })).await
}
