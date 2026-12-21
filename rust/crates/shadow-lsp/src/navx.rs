//! The navigation parts the language server uses that shadow-tools does not
//! offer (its route helpers are private there):
//! the tests index, every route with what it reaches, handlers by name, and
//! where a definition is live.

use crate::server::R;
use crate::util::js_sort;
use serde_json::{Map, Value, json};
use shadow_codebase::NsMap;
use shadow_core::ast::Def;
use shadow_core::short_hash;
use shadow_deploy::env::Environments;
use shadow_deploy::records::EnvRecord;
use shadow_lang::core::direct_deps;
use std::collections::HashMap;

/// hash -> names of the tests whose dependency closure reaches it.
pub async fn tests_index(envs: &mut Environments, ns_hash: &str) -> R<HashMap<String, Vec<String>>> {
    let cb = &mut envs.cb;
    let ns = cb.get_ns(ns_hash).await?;
    cb.load_ns(&ns).await?;
    // Object.entries(ns).sort(): entries compare as "name,hash".
    let mut entries: Vec<(String, String)> = ns.iter().map(|(n, h)| (n.clone(), h.clone())).collect();
    entries.sort_by(|a, b| shadow_core::hash::utf16_cmp(&format!("{},{}", a.0, a.1), &format!("{},{}", b.0, b.1)));
    let mut idx: HashMap<String, Vec<String>> = HashMap::new();
    for (name, h) in entries {
        if !matches!(*cb.def(&h), Def::Test(_)) {
            continue;
        }
        for x in cb.closure(std::slice::from_ref(&h)).await? {
            if x == h {
                continue;
            }
            idx.entry(x.clone()).or_default().push(name.clone());
            let d = cb.def(&x);
            if !matches!(*d, Def::Type(_)) {
                for t in direct_deps(&d).1 {
                    let l = idx.entry(t).or_default();
                    if !l.contains(&name) {
                        l.push(name.clone());
                    }
                }
            }
        }
    }
    Ok(idx)
}

pub struct RouteRow {
    pub route: String,
    pub name: String,
    pub pinned: Option<String>,
    pub staged: Option<&'static str>,
}

/// Live and configured routes together, each with the change waiting for the next promote.
async fn route_rows(envs: &mut Environments, rec: &EnvRecord) -> R<Vec<RouteRow>> {
    let staged = envs.staged_routes(rec).await?;
    let served = match &rec.ns {
        Some(h) => envs.cb.get_ns(h).await?,
        None => NsMap::new(),
    };
    let names = envs.cb.names(&served);
    use shadow_lang::print::Names;
    let mut routes: Vec<String> = vec![];
    for r in rec.config.routes.keys().chain(rec.entries.keys()) {
        if !routes.contains(r) {
            routes.push(r.clone());
        }
    }
    js_sort(&mut routes);
    Ok(routes
        .into_iter()
        .map(|route| {
            let pinned = rec.entries.get(&route).cloned();
            let name = rec.config.routes.get(&route).cloned().unwrap_or_else(|| {
                let p = pinned.clone().unwrap_or_default();
                names.term(&p).unwrap_or_else(|| short_hash(&p).to_string())
            });
            let staged = if staged.added.contains(&route) {
                Some("added")
            } else if staged.removed.contains(&route) {
                Some("removed")
            } else if staged.changed.contains(&route) {
                Some("changed")
            } else {
                None
            };
            RouteRow { route, name, pinned, staged }
        })
        .collect())
}

async fn reach_names(envs: &mut Environments, hash: &str, ns: &NsMap) -> R<Vec<String>> {
    use shadow_lang::print::Names;
    let closure = envs.cb.closure(&[hash.to_string()]).await?;
    let names = envs.cb.names(ns);
    let mut out: Vec<String> = closure.iter().map(|h| names.term(h).unwrap_or_else(|| short_hash(h).to_string())).collect();
    js_sort(&mut out);
    Ok(out)
}

/// Every route in every environment: the handler, whether it is live, and what it reaches (as JSON, in a fixed key order).
pub async fn routes(envs: &mut Environments, branch: &str) -> R<Vec<Map<String, Value>>> {
    use shadow_lang::print::Names;
    let h = envs.cb.ns_hash_of(branch).await?;
    let branch_ns = envs.cb.get_ns(&h).await?;
    envs.cb.load_ns(&branch_ns).await?;
    let mut out = vec![];
    for env in envs.list().await? {
        let Some((rec, _)) = envs.get(&env).await? else { continue };
        let env_ns = match &rec.ns {
            Some(h) => envs.cb.get_ns(h).await?,
            None => NsMap::new(),
        };
        envs.cb.load_ns(&env_ns).await?;
        for row in route_rows(envs, &rec).await? {
            let hash = row.pinned.clone().or_else(|| branch_ns.get(&row.name).cloned());
            let shown = match &row.pinned {
                Some(p) => envs.cb.names(&env_ns).term(p).unwrap_or_else(|| row.name.clone()),
                None => row.name.clone(),
            };
            let reaches = match &hash {
                Some(h) => reach_names(envs, h, if row.pinned.is_some() { &env_ns } else { &branch_ns }).await?,
                None => vec![],
            };
            let current = hash.is_some() && branch_ns.get(&shown) == hash.as_ref();
            let mut m = Map::new();
            m.insert("env".into(), json!(env));
            m.insert("route".into(), json!(row.route));
            m.insert("name".into(), json!(shown));
            m.insert("hash".into(), json!(hash));
            m.insert("live".into(), json!(row.pinned.is_some()));
            m.insert("reaches".into(), json!(reaches));
            m.insert("current".into(), json!(current));
            if let Some(s) = row.staged {
                m.insert("staged".into(), json!(s));
                if s == "changed" {
                    m.insert("stagedName".into(), json!(row.name));
                }
            }
            out.push(m);
        }
    }
    Ok(out)
}

/// Branch definition name -> the routes ("prod GET /x") that name it as their handler.
pub async fn handlers(envs: &mut Environments) -> R<HashMap<String, Vec<String>>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for env in envs.list().await? {
        let Some((rec, _)) = envs.get(&env).await? else { continue };
        for (route, name) in &rec.config.routes {
            out.entry(name.clone()).or_default().push(format!("{env} {route}"));
        }
    }
    Ok(out)
}

/// One environment's reach: its seq and namespace when computed, and hash -> routes.
type Reach = (i64, Option<String>, HashMap<String, Vec<String>>);

/// Per environment: which routes reach each hash, kept until the environment moves.
#[derive(Default)]
pub struct ReachCache {
    by_env: HashMap<String, Reach>,
}

#[derive(Clone, Debug)]
pub struct Deployment {
    pub env: String,
    pub routes: Vec<String>,
}

/// Environments and routes whose live entry points reach this definition.
pub async fn deployments(envs: &mut Environments, cache: &mut ReachCache, hash: &str) -> R<Vec<Deployment>> {
    let mut out = vec![];
    for env in envs.list().await? {
        let Some((rec, _)) = envs.get(&env).await? else { continue };
        let fresh = matches!(cache.by_env.get(&env), Some((seq, ns, _)) if *seq == rec.seq && *ns == rec.ns);
        if !fresh {
            let mut by_hash: HashMap<String, Vec<String>> = HashMap::new();
            for (route, entry) in &rec.entries {
                for h in envs.cb.closure(std::slice::from_ref(entry)).await? {
                    by_hash.entry(h).or_default().push(route.clone());
                }
            }
            cache.by_env.insert(env.clone(), (rec.seq, rec.ns.clone(), by_hash));
        }
        if let Some(routes) = cache.by_env[&env].2.get(hash) {
            let mut routes = routes.clone();
            js_sort(&mut routes);
            out.push(Deployment { env, routes });
        }
    }
    Ok(out)
}
