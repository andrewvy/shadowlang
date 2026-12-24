//! `shadow call <env> <fn> [args..] --grant <effects>`: run one function of a promoted
//! environment once, as that environment's server would run it: the code the environment serves
//! (not the branch), its tables where `shadow serve` keeps them (this folder, `--data` /
//! SHADOW_DATA, or `--db` / SHADOW_DB), its `--config` settings, and only the effects named with
//! `--grant` (each one the environment itself grants). For an app's one-off tasks on the machine
//! that holds its data: a first admin token, a backfill, a repair.

use crate::Args;
use crate::logs::plainly;
use crate::workspace::{Data, Error, R, Workspace, err, err_help, open_data_store, open_workspace, open_workspace_with};
use shadow_codebase::Codebase;
use shadow_core::ast::{Def, Type};
use shadow_deploy::limits::{self, Of};
use shadow_runtime::handlers::FrozenDefs;
use shadow_runtime::{CodebaseDefs, Defs, Value as V};
use std::collections::HashSet;
use std::sync::Arc;

type Lease = Option<Arc<shadow_codestore::coherent::CoherentStore>>;

/// The current workspace, with its environments' data where `shadow serve` keeps it (--data / SHADOW_DATA).
/// With --data-lease, as a server started with it: its writes wait for the data store's lease
/// (refused while a server holds it, whose memory they would leave behind).
async fn data_workspace(a: &Args, env: &str) -> R<(Workspace, Lease)> {
    let data = a.flag("data").map(str::to_string).or_else(|| std::env::var("SHADOW_DATA").ok()).filter(|d| !d.is_empty());
    match data {
        None if a.on("data-lease") => Err(err("usage", "--data-lease goes with --data <bucket or folder>")),
        None => Ok((open_workspace(None, a.flag("as"))?, None)),
        Some(d) => {
            let mut data_store = open_data_store(&d)?;
            let mut lease = None;
            if a.on("data-lease") {
                let l = crate::workspace::lease_data_store(data_store, &plainly().about("env", env)).await;
                data_store = l.clone();
                lease = Some(l);
            }
            Ok((open_workspace_with(None, a.flag("as"), Data::Named, |code| Ok(Arc::new(shadow_server::KeptStore::new(code, data_store))))?, lease))
        }
    }
}

/// Give the lease up once the call is done (after an error it runs out by itself, in seconds).
async fn release(lease: Lease) {
    if let Some(l) = lease {
        l.stop().await;
    }
}

/// What a function of an environment takes: its hash and parameter types.
pub struct Served {
    name: String,
    pub hash: String,
    pub params: Vec<Type>,
    ret: Type,
    ns: shadow_codebase::NsMap,
    /// The steps that it may take.
    steps: i64,
}

/// What a command may take where a job of its environment may not take more: somebody waits for it.
const STEPS: i64 = 4_000_000_000;

/// The function `name` as the environment `env` serves it.
async fn served(ws: &mut Workspace, env: &str, name: &str) -> R<Served> {
    let (rec, _) = ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("no environment {env} in this workspace")))?;
    let Some(ns_hash) = rec.ns.clone() else { return Err(err("missing", format!("{env} serves nothing yet: promote it first"))) };
    let ns = ws.envs.cb.get_ns(&ns_hash).await?;
    let (name, h) =
        ws.envs.cb.lookup(&ns, name).await.map_err(|_| err("missing", format!("{env} does not serve {name}: promote the version that has it first")))?;
    let def = ws.envs.cb.get_def(&h).await?;
    let Def::Fn(td) = &*def else { return Err(err("usage", format!("{name} is not a function"))) };
    let (params, ret) = match &td.sig {
        Type::Fn { params, ret, .. } => (params.clone(), (**ret).clone()),
        t => (vec![], t.clone()),
    };
    Ok(Served { name, hash: h, params, ret, ns, steps: limits::steps(&rec.config, Of::Job).max(STEPS) })
}

/// Call `name` as the environment `env` serves it, with its tables where `shadow serve` keeps them
/// (and --db / SHADOW_DB as `shadow serve` takes it), granting only `grants`. Answers the value.
pub async fn call_in_env(a: &Args, env: &str, name: &str, args: Vec<V>, grants: &[&str]) -> R<V> {
    let (mut ws, lease) = data_workspace(a, env).await?;
    let f = served(&mut ws, env, name).await?;
    let v = run(a, &mut ws, env, &f, None, args, grants).await;
    release(lease).await;
    Ok(v?.0)
}

/// The code that is called. No server may have moved the rows of its tables yet: the types of an
/// earlier version, which they are of then, come from the store.
struct Called {
    code: Arc<FrozenDefs>,
    earlier: Arc<CodebaseDefs>,
}

impl Called {
    fn of(cb: &Codebase) -> Called {
        Called { code: FrozenDefs::of(cb), earlier: CodebaseDefs::new(Codebase::new(cb.store.clone())) }
    }
}

impl Defs for Called {
    fn get(&self, h: &str) -> Result<Arc<Def>, Error> {
        self.code.0.get(h).map_or_else(|| self.earlier.get(h), |d| Ok(d.clone()))
    }
    fn asset_bytes(&self, sha: &str) -> Result<Option<Vec<u8>>, Error> {
        self.code.asset_bytes(sha)
    }
    fn shape_tags(&self, t: &Type) -> Vec<String> {
        self.code.shape_tags(t)
    }
}

/// Calls `f`, and `write` with what it answers (with what is in it, for an `Ok`).
async fn run(a: &Args, ws: &mut Workspace, env: &str, f: &Served, write: Option<String>, args: Vec<V>, grants: &[&str]) -> R<(V, Option<V>)> {
    let h = &f.hash;
    ws.envs.cb.storage_closure(std::iter::once(h).chain(&write)).await?;
    // No server may have made these yet.
    let uses = ws.envs.cb.with_named_tables(&f.ns, vec![h.clone()]).await?;
    // The tables as this version has them itself: a function that an edit left behind uses one as it was.
    ws.envs.cb.load_ns(&f.ns).await?;
    let code = ws.envs.cb.closure(&uses).await?;
    let libs = shadow_codebase::libs_of(&f.ns, &ws.envs.cb);
    let own = |h: &String| f.ns.values().any(|x| x == h) || libs.values().any(|l| l.tables.iter().flatten().any(|(_, x)| x == h));
    let own: Vec<String> = ws.envs.cb.tables_used(&f.ns, &code).tables.into_values().flatten().filter(own).collect();
    let defs: Arc<dyn Defs> = Arc::new(Called::of(&ws.envs.cb));
    let config = shadow_runtime::handlers::config_from(std::env::vars(), a.all("config")).map_err(|e| err("usage", e))?;
    let store = ws.store.clone();
    let sql = match crate::open_db(a, &ws.root, env, true)? {
        None => None,
        Some((_, db)) => {
            let (d, st, e) = (defs.clone(), store.clone(), env.to_string());
            let open = move || {
                let t = shadow_db::SqlTables::open(db, d, &e, Some(st))?;
                t.make_missing(&uses)?;
                match t.not_moved(&own)? {
                    None => Ok(t),
                    // What this version adds to a row would be lost on its way into them.
                    Some(table) => Err(err_help(
                        "migration",
                        format!("the rows of table {table} are not yet as the version that {e} serves has them"),
                        "S0704",
                        &[&format!("a server moves them when it starts: `shadow serve {e}`")],
                    )),
                }
            };
            Some(Arc::new(tokio::task::spawn_blocking(open).await.map_err(|e| err("runtime", e.to_string()))??))
        }
    };
    let events = shadow_server::events::EventHub::new(store.clone(), env, 1000, 0);
    let uploads = Arc::new(shadow_server::handler::Uploads::default());
    let handler = Arc::new(shadow_server::handler::LiveHandler::new(store, env, defs.clone(), events, uploads, plainly()).with_sql(sql).with_config(config));
    let granted: HashSet<String> = grants.iter().map(|g| g.to_string()).collect();
    let (h, steps, more) = (h.to_string(), f.steps, limits::command(env, Of::Job));
    let res = tokio::task::spawn_blocking(move || {
        let options = shadow_runtime::RuntimeOptions { handler, granted: Some(granted), fuel: Some(steps) };
        let rt = shadow_runtime::Runtime::new(defs, options).more_steps_with(&more);
        let v = rt.call(&h, args)?;
        let written = match (&write, &v) {
            (None, _) => None,
            (_, V::Ctor(c)) if &*c.c == "Err" => None,
            (Some(w), V::Ctor(c)) if &*c.c == "Ok" => Some(rt.call(w, c.a.to_vec())),
            (Some(w), v) => Some(rt.call(w, vec![v.clone()])),
        };
        Ok::<_, Error>((v, written.transpose()?))
    })
    .await
    .map_err(|e| err("runtime", e.to_string()))?;
    match res {
        Err(e) => Err(ws.envs.cb.located(&f.ns, e, Some(&f.name)).await),
        ok => ok,
    }
}

/// `shadow call <env> <fn> [args..] --grant A,B [--data ..] [--db ..] [--config k=v ..]`.
/// A Text argument is taken as written, a Request as `shadow run` takes one, anything else as JSON.
/// Prints a Text answer as is and any other as the JSON an API answers it with (or as `shadow run`
/// shows it, if it has none); a Result's Ok is printed, its Err fails the command.
pub async fn call_command(a: &Args) -> R<u8> {
    let usage = "shadow call <env> <function> [args..] --grant Db,Random [--data <bucket or folder>] [--db ..] [--config name=value ..]";
    let (Some(env), Some(name)) = (a.pos.get(1), a.pos.get(2)) else { return Err(err("usage", usage)) };
    let Some(grant) = a.flag("grant").filter(|g| !g.is_empty() && *g != "true") else {
        return Err(err("usage", format!("name the effects this call may use with --grant (each one the environment grants, or --grant none): {usage}")));
    };
    let grants: Vec<String> = if grant == "none" { vec![] } else { grant.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect() };
    let (mut ws, lease) = data_workspace(a, env).await?;
    let (rec, _) = ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("no environment {env} in this workspace")))?;
    if let Some(g) = grants.iter().find(|g| !rec.config.grants.contains(g)) {
        return Err(err(
            "usage",
            format!(
                "{env} does not grant {g} (it grants {}): a call gets no more than its environment",
                if rec.config.grants.is_empty() { "nothing".to_string() } else { rec.config.grants.join(", ") }
            ),
        ));
    }
    let f = served(&mut ws, env, name).await?;
    let raw = &a.pos[3..];
    let args = crate::args_of(name, &f.params, raw)?;
    let g: Vec<&str> = grants.iter().map(String::as_str).collect();
    let ret = match &f.ret {
        Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => &a[0],
        t => t,
    };
    ws.envs.cb.load_ns(&f.ns).await?;
    let write = ws.envs.cb.json_writer(&f.ns, ret, name).ok();
    let v = run(a, &mut ws, env, &f, write, args, &g).await;
    release(lease).await;
    let (v, written) = v?;
    let v = match &v {
        V::Ctor(c) if &*c.c == "Ok" => c.a.first().cloned().unwrap_or(V::Unit),
        V::Ctor(c) if &*c.c == "Err" => {
            let why = c.a.first().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| shadow_runtime::show_value(x))).unwrap_or_default();
            return Err(err("failed", format!("{name}: {why}")));
        }
        _ => v,
    };
    // What has no JSON is shown as `shadow run` shows it.
    let (wire, shown) = match &written {
        Some(V::Json(j)) => ((**j).clone(), serde_json::to_string_pretty(&**j).unwrap_or_default()),
        _ => (shadow_runtime::show_value(&v).into(), shadow_runtime::show_value(&v)),
    };
    if a.on("json") {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "value": wire })).unwrap_or_default());
    } else if !matches!(v, V::Unit) {
        crate::term::value(v.as_str().unwrap_or(&shown));
    }
    Ok(0)
}
