//! `shadow env ..`: environments, what each may do and serves, and what its changes need. `shown`
//! says what one is like.

pub mod changed;
mod shown;

use crate::approve::Change;
use crate::commands;
use crate::flags::{no_verb, quoted};
use crate::secretcli::adopt_env_key;
use crate::term::look;
use crate::trustcli::{of_env, set_env_rule, sets_a_rule};
use crate::workspace::{R, Workspace, err, err_help};
use crate::{Args, RUN_AGAIN, finish_when_approved, out, requestcli, servers, standing, to_v};
use serde_json::{Map, Value};
use shadow_codebase::TableNames;
use shadow_core::ast::Def;
use shadow_core::error::Help;
use shadow_core::text::line;
use shadow_deploy::comments::About;
use shadow_deploy::env::{SetConfig, routed_of};
use shadow_deploy::limits;
use shadow_deploy::records::{Entries, EnvRecord};
use shadow_deploy::routes::{Router, has_routes};
use shadow_deploy::tables::{self, Done};
use shadow_deploy::util::iso_now;
use shadow_runtime::router::{ROUTER, route_key};
use shadow_runtime::schedule::{self, is_schedule_key, split_key};
use shown::Shown;
pub use shown::secret_rows;

pub(crate) async fn command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let Some((verb, words)) = a.pos[1..].split_first() else { return standing::environments(ws, a.flag("on"), json).await };
    let env = words.first().map(|w| w.trim()).filter(|w| !w.is_empty());
    match (verb.as_str(), env) {
        ("ls", _) => standing::environments(ws, a.flag("on"), json).await,
        ("show", Some(env)) => show(ws, a, env, json).await,
        ("create", Some(env)) => create(ws, a, env, json).await,
        ("set", Some(env)) => set(ws, a, env, json).await,
        ("rm" | "delete" | "remove", Some(env)) => remove(ws, a, env, json).await,
        ("finish", Some(env)) => match words.get(1) {
            Some(id) => finish(ws, a, env, id, json).await,
            None => Err(err_help("usage", "say which change it is", "S0801", &["`shadow requests` lists what waits, with the id of each"])),
        },
        (verb, None) if commands::has("env", verb) => {
            Err(err_help("usage", "say which environment", "S0801", &[&format!("`shadow env {verb} prod`"), "`shadow env` lists them"]))
        }
        (other, _) => {
            let mut e = no_verb("env", other);
            if ws.envs.get(other).await?.is_some() {
                e.help = vec![Help::msg(format!("`shadow env show {}` says what that is like", quoted(other)))];
            }
            Err(e)
        }
    }
}

/// What `--grant` names. `Net<Resend>`, as code says it, is the address that the origin `Resend`
/// stands for in this version.
pub async fn granted(ws: &mut Workspace, a: &Args, version: &str) -> R<Vec<String>> {
    let mut all: Vec<String> = a.all("grant").iter().flat_map(|g| g.split(',')).map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
    for grant in &mut all {
        let Some((effect, name)) = grant.strip_suffix('>').and_then(|g| g.split_once('<')) else { continue };
        if !matches!(effect.trim_start_matches('+'), "Net" | "Http") {
            continue;
        }
        let names = ws.envs.cb.get_ns(version).await?;
        let Some(hash) = names.get(name) else { continue };
        ws.envs.cb.load_shallow([hash]).await?;
        let stands_for = ws.envs.cb.try_def(hash).and_then(|d| if let Def::Type(t) = &*d { t.origin.clone() } else { None });
        if let Some(address) = stands_for {
            *grant = format!("{effect}<{address}>");
        }
    }
    Ok(all)
}

/// What the options of `create` and `set` ask for.
struct Asked<'a> {
    /// Routes, schedules and the router, as a record keeps them.
    routes: Entries,
    /// The schedules among them, by name.
    schedules: Vec<&'a str>,
    grants: Option<Vec<String>>,
    steps: Vec<(limits::Of, Option<i64>)>,
}

impl<'a> Asked<'a> {
    async fn of(ws: &mut Workspace, a: &'a Args) -> R<Asked<'a>> {
        let mut routes = Entries::new();
        for given in a.all("route") {
            let (route, f) = given.rsplit_once('=').map(|(route, f)| (route.trim(), f.trim())).unwrap_or((given.trim(), ""));
            let route = route_key(route).map_err(|m| err("usage", format!("--route '{given}': {m}")))?;
            if f.is_empty() {
                return Err(err("usage", format!("--route '{given}' names no function: write it as in --route \"{route}=api.hello\"")));
            }
            routes.insert(route, f.into());
        }
        // Kept beside the routes: --schedule "nightly=daily at 03:00 America/New_York=reports.nightly".
        let mut schedules = vec![];
        for s in a.all("schedule") {
            let parts: Vec<&str> = s.splitn(3, '=').map(str::trim).collect();
            let [name, when, f] = parts[..] else {
                return Err(err(
                    "usage",
                    format!("--schedule takes \"<name>=<when>=<function>\", as in --schedule \"nightly=daily at 03:00 UTC=reports.nightly\"; got '{s}'"),
                ));
            };
            let when = schedule::parse(when).map_err(|m| err("config", format!("schedule {name}: {m}")))?;
            schedules.push(name);
            routes.insert(schedule::key_of(name, &when), f.into());
        }
        // The function whose routes it takes as well, at each promote.
        if let Some(f) = a.flag("router").map(str::trim) {
            if f.is_empty() || f == "true" {
                return Err(err("usage", "--router takes the name of a router function, as in --router app.router (--no-router stops using one)"));
            }
            routes.insert(ROUTER.into(), f.into());
        }
        let mut steps = vec![];
        for of in limits::ALL {
            if let Some(says) = a.flag(of.flag()) {
                steps.push((of, limits::asked(of, says)?));
            }
        }
        let main = ws.envs.cb.ns_hash_of("main").await?;
        let grants = granted(ws, a, &main).await?;
        Ok(Asked { routes, schedules, grants: a.has("grant").then_some(grants), steps })
    }

    /// What it may do then: the effects that are named, or with a `+` before each, what it may do
    /// now (`has`) and those as well.
    fn grants(&self, has: Vec<String>) -> R<Vec<String>> {
        let Some(given) = &self.grants else { return Ok(has) };
        let more: Vec<&str> = given.iter().filter_map(|g| g.strip_prefix('+')).collect();
        if more.is_empty() {
            return Ok(given.clone());
        }
        if more.len() < given.len() {
            return Err(err("usage", "--grant takes everything the environment may do, as in Db,Log, or only what to add, as in +Log"));
        }
        let new: Vec<String> = more.into_iter().filter(|g| !has.iter().any(|h| h == g)).map(str::to_string).collect();
        Ok([has, new].concat())
    }
}

async fn create(ws: &mut Workspace, a: &Args, env: &str, json: bool) -> R<u8> {
    let mut asked = Asked::of(ws, a).await?;
    // Run again after an approval of the rule, it finds that one and goes on.
    if sets_a_rule(a)
        && let Err(code) = set_env_rule(ws, env, a, json, RUN_AGAIN).await?
    {
        return Ok(code);
    }
    // Like another environment, and what is named here on top.
    let mut secrets = vec![];
    let mut first = SetConfig::default();
    if let Some(other) = a.flag("like") {
        first = ws.envs.like(other).await?;
        asked.routes = first.routes.take().into_iter().flatten().chain(asked.routes).collect();
        secrets = shown::its_own_secrets(env, &there(ws, other).await?);
    }
    let grants = asked.grants(first.grants.unwrap_or_default())?;
    let steps = limits::with(&first.extra, &asked.steps);
    if !has_routes(&asked.routes)
        && let Router::Is(name) = router_of_main(ws).await?
    {
        asked.routes.insert(ROUTER.into(), name);
    }
    let who = ws.identity.clone();
    let extra = (!steps.is_null()).then(|| (limits::KEY.to_string(), steps)).into_iter().collect();
    let r = ws.envs.create_with(env, SetConfig { routes: Some(asked.routes), grants: Some(grants), policy: None, extra }, &who).await?;

    let (look, needs) = (look(ws), needs(ws, &r).await?);
    let like = a.flag("like").map(|other| format!(", like {}", line(other))).unwrap_or_default();
    let view = Shown { needs: needs.as_deref(), router: router_of_main(ws).await?, ..Shown::new(look.of_part(), &r) };
    let approvals = if needs.is_none() && ["prod", "production"].contains(&env) {
        let hub = if ws.hub.is_some() { "" } else { ", with a Hub" };
        vec![format!("None: anyone who works on this project can change {env}, agents too"), format!("`shadow env set {env} --approvals 1` asks for one{hub}")]
    } else {
        view.approvals()
    };
    let parts = vec![
        ("Approvals", approvals),
        ("Grants", view.grants()),
        ("Routes", view.routes()),
        ("Schedules", view.schedules()),
        ("Secrets", secrets),
        ("Limits", view.limits()),
    ];
    let next = format!("\nNext: {}", look.bold(&format!("shadow promote {env}")));
    let text = [vec![look.done(&format!("Created {}{like}\n", look.bold(env)))], look.labelled(parts), vec![next]].concat();
    out(json, &text.join("\n"), to_v(&r));
    Ok(0)
}

/// The function that gives the routes of `main` as it is now.
async fn router_of_main(ws: &mut Workspace) -> R<Router> {
    let main = ws.envs.cb.ns_hash_of("main").await?;
    let main = ws.envs.cb.get_ns(&main).await?;
    ws.envs.router_in(&main).await
}

async fn set(ws: &mut Workspace, a: &Args, env: &str, json: bool) -> R<u8> {
    let since = iso_now();
    let asked = Asked::of(ws, a).await?;
    let cur = there(ws, env).await?;
    let to_drop = ["unroute", "unschedule", "no-router"].iter().any(|flag| a.has(flag));
    let nothing = asked.routes.is_empty() && asked.grants.is_none() && asked.steps.is_empty() && !to_drop;
    if sets_a_rule(a) {
        // One is in the trust log and the other in the environment, and people approve each.
        let help = "what its changes need goes into a command of its own";
        return if nothing { of_env(ws, a, env, json).await } else { Err(err_help("usage", "these are two changes", "S0801", &[help])) };
    }
    if nothing {
        let help = [format!("`shadow env set {} --grant +Clock` lets it do one thing more", quoted(env)), "`shadow help env` has all that it takes".into()];
        return Err(err_help("usage", format!("say what to change on {env}"), "S0801", &[&help[0], &help[1]]));
    }
    let routes = with_routes(&cur, a, &asked)?;
    let grants = asked.grants(cur.config.grants.clone())?;
    let extra = if asked.steps.is_empty() { Map::new() } else { Map::from_iter([(limits::KEY.to_string(), limits::with(&cur.config.extra, &asked.steps))]) };
    let change = SetConfig { routes: Some(routes), grants: Some(grants), policy: None, extra };
    let who = ws.identity.clone();
    let r = match ws.envs.reconfigure(env, change, &who, None).await {
        Ok(r) => r,
        Err(e) if e.code == "pending" => match finish_when_approved(ws, a, json, &e).await? {
            Change::Done(r) => *r,
            Change::Waits(code) => return Ok(code),
        },
        Err(e) => return Err(e),
    };
    let look = look(ws);
    let waits = !ws.envs.staged_routes(&r).await?.is_empty();
    let mut lines = match r.seq == cur.seq {
        true => vec![format!("{env} is like that already")],
        false => vec![look.done(&format!("Changed {}", look.bold(env)))],
    };
    lines.extend(changed::between(&look, &cur.config, &r.config).into_iter().map(|l| format!("  {l}")));
    if r.seq != cur.seq && !waits {
        return Ok(servers::tell(ws, json, &lines.join("\n"), to_v(&r), Done { record: &r, got: None, since: &since }, servers::HAS).await);
    }
    if waits {
        lines.push(format!("\nNext: {}, which changes its routes", look.bold(&format!("shadow promote {env}"))));
    }
    out(json, &lines.join("\n"), to_v(&r));
    Ok(0)
}

/// The routes that an environment has now, changed as the options say.
fn with_routes(cur: &EnvRecord, a: &Args, asked: &Asked) -> R<Entries> {
    let env = &cur.env;
    let mut routes = cur.config.routes.clone();
    if a.on("no-router") && routes.shift_remove(ROUTER).is_none() {
        return Err(err("missing", format!("{env} has no router")));
    }
    for r in a.all("unroute").iter().map(|r| r.trim()) {
        let key = if routes.contains_key(r) { r.to_string() } else { route_key(r).unwrap_or_default() };
        if is_schedule_key(r) || r == ROUTER || routes.shift_remove(&key).is_none() {
            let its: Vec<String> = routes.keys().filter(|k| !is_schedule_key(k) && *k != ROUTER).cloned().collect();
            return Err(err("missing", format!("{env} has no --route {r} (its routes: {})", its.join(", "))));
        }
    }
    let named = |k: &str, name: &str| split_key(k).is_some_and(|(n, _)| n == name);
    for name in a.all("unschedule").iter().flat_map(|s| s.split(',')).map(str::trim).filter(|s| !s.is_empty()) {
        let before = routes.len();
        routes.retain(|k, _| !named(k, name));
        if routes.len() == before {
            return Err(err("missing", format!("{env} has no schedule named {name}")));
        }
    }
    // A schedule set again under the same name replaces the one before.
    routes.retain(|k, _| !asked.schedules.iter().any(|name| named(k, name)));
    routes.extend(asked.routes.clone());
    Ok(routes)
}

async fn there(ws: &mut Workspace, env: &str) -> R<EnvRecord> {
    Ok(ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("no environment {env}")))?.0)
}

/// What changes to an environment need, in words. None: nobody has to approve them.
pub async fn needs(ws: &mut Workspace, r: &EnvRecord) -> R<Option<String>> {
    let Some(trust) = ws.envs.trust().await? else { return Ok(None) };
    let Some(mut rule) = trust.rule(&r.env).cloned() else { return Ok(None) };
    if let Some(ns) = r.ns.as_ref().filter(|_| !rule.writes.is_empty()) {
        let ns = ws.envs.cb.get_ns(ns).await?;
        ws.envs.cb.load_ns(&ns).await?;
        let names = TableNames::new(&ws.envs.cb, &ns);
        rule.writes = rule.writes.iter().map(|made| names.called(made)).collect();
    }
    Ok(Some(rule.words(trust.humans())))
}

async fn show(ws: &mut Workspace, a: &Args, env: &str, json: bool) -> R<u8> {
    let r = there(ws, env).await?;
    if json {
        out(json, "", to_v(&r));
        return Ok(0);
    }
    let look = look(ws);
    let revoked = ws.envs.trust().await?.zip(r.key_id.as_deref()).and_then(|(t, key)| t.revoked_for(key).map(line));
    let mut lines = vec![standing::head(ws, env, a.flag("on")).await?];
    lines.extend(shown::by_whom(&look, &r, revoked.as_deref()));
    if r.ns.is_some() {
        lines.extend(servers::of(ws, &r).await.iter().map(|l| format!("  {l}")));
    }
    let needs = needs(ws, &r).await?;
    // Which values answer through an impl, as the evidence of the last promote names them.
    let evidence = tables::evidence(&*ws.envs.cb.store, &r).await?;
    let takes = ws.envs.takes_routes(&r, &r.config).await?;
    let router = match r.ns.as_ref().filter(|_| !takes) {
        Some(ns) => {
            let ns = ws.envs.cb.get_ns(ns).await?;
            ws.envs.router_in(&ns).await?
        }
        None => router_of_main(ws).await?,
    };
    let view = Shown {
        needs: needs.as_deref(),
        router,
        takes,
        routed: routed_of(&mut ws.envs.cb, &r).await?,
        responds: evidence.and_then(|e| e.responds).unwrap_or_default(),
        waits: ws.envs.staged_routes(&r).await?,
        every_route: a.on("routes"),
        ..Shown::new(look.of_part(), &r)
    };
    let parts = vec![
        ("Approvals", view.approvals()),
        ("Grants", view.grants()),
        ("Routes", view.routes()),
        ("Schedules", view.schedules()),
        ("Secrets", view.secrets()),
        ("Limits", view.limits()),
        ("Rollback", view.rollback()),
        ("Forward", view.forward()),
    ];
    lines.push(String::new());
    lines.extend(look.labelled(parts));
    out(json, &lines.join("\n"), Value::Null);
    Ok(0)
}

/// Carry out a change that people approved.
async fn finish(ws: &mut Workspace, a: &Args, env: &str, id: &str, json: bool) -> R<u8> {
    let since = iso_now();
    let who = ws.identity.clone();
    let id = requestcli::newest(ws, About::promotion(env, id)).await?.id();
    let kind = ws.envs.pending(env, &id).await?.map(|r| r.kind).unwrap_or_default();
    let r = match ws.envs.finish(env, &id, &who, None).await {
        Err(e) if e.code == "pending" => match finish_when_approved(ws, a, json, &e).await? {
            Change::Done(r) => *r,
            Change::Waits(code) => return Ok(code),
        },
        r => r?,
    };
    adopt_env_key(ws, &r);
    let look = look(ws);
    let version = look.bold_version(r.ns.as_deref().unwrap_or_default());
    let did = look.done(&match kind.as_str() {
        "promote" => format!("{env} is now {version}"),
        "rollback" => format!("{env} is back on {version}"),
        _ => format!("{env} has the change"),
    });
    let (got, says) = match kind.as_str() {
        "configure" => (None, servers::HAS),
        _ => (tables::evidence(&*ws.store, &r).await.unwrap_or_default(), servers::RUNS),
    };
    Ok(servers::tell(ws, json, &did, to_v(&r), Done { record: &r, got: got.as_ref(), since: &since }, says).await)
}

async fn remove(ws: &mut Workspace, a: &Args, env: &str, json: bool) -> R<u8> {
    let who = ws.identity.clone();
    let r = ws.envs.remove(env, &who, a.on("force")).await?;
    let look = look(ws);
    let served = r.ns.as_deref().map(|ns| format!(", which served {}", look.version(ns))).unwrap_or_default();
    let kept = look.dim(&format!("  Its data stays in data/{env}/: an environment made as {env} again starts with it."));
    out(json, &format!("{}\n{kept}", look.done(&format!("Deleted {env}{served}"))), to_v(&r));
    Ok(0)
}
