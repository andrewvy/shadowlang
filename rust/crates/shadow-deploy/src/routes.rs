//! Which function gives an app its routes, where nobody said it.

use crate::Result;
use crate::env::Environments;
use crate::jobs::name_of;
use crate::records::{Entries, EnvConfig, EnvRecord};
use shadow_codebase::{NsMap, libs_of};
use shadow_core::ast::{Def, TermDef, Type};
use shadow_lang::typecheck::list;
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule::is_schedule_key;
use std::collections::HashSet;

/// The function of a version that gives its routes.
pub enum Router {
    Is(String),
    /// There is none, and maybe a function that can answer a request.
    Missing(Option<String>),
    /// Any of these could be it.
    Several(Vec<String>),
}

impl Router {
    /// Why a version has no routes.
    pub fn why(&self) -> String {
        match self {
            Router::Is(name) => format!("nobody said that it takes those of `{name}`"),
            Router::Missing(_) => "nothing says which function answers which address".into(),
            Router::Several(names) => format!("{} each give some", list(names)),
        }
    }

    /// What helps, for an environment if there is one.
    pub fn help(&self, env: Option<&str>) -> String {
        let set = |name: &str| env.map(|env| format!("`shadow env set {env} --router {name}`"));
        match self {
            Router::Is(name) => set(name).unwrap_or_default(),
            Router::Missing(page) => {
                format!("add `fn router(): Router {{ Router.routes([Route.get(\"/\", {})]) }}`", page.as_deref().unwrap_or("home"))
            }
            Router::Several(names) => {
                let all: Vec<String> = names.iter().map(|n| format!("{n}()")).collect();
                let or = names.first().and_then(|n| set(n)).map(|set| format!(", or say which one it takes: {set}")).unwrap_or_default();
                format!("join them, `fn router(): Router {{ Router.all([{}]) }}`{or}", all.join(", "))
            }
        }
    }
}

/// Whether requests are answered here. Schedules, and what waiting jobs run, are kept beside routes.
pub fn has_routes(entries: &Entries) -> bool {
    entries.keys().any(|key| !is_schedule_key(key) && name_of(key).is_none())
}

/// Whether an environment can take its routes from this function: it takes nothing, performs no
/// effects and returns a `Router`.
pub(crate) fn gives_routes(t: &TermDef) -> bool {
    matches!(&t.sig, Type::Fn { params, ret, eff } if params.is_empty() && eff.is_empty() && matches!(&**ret, Type::Named { h, .. } if h == "Router"))
}

/// Whether its routes wait for what a guard passes on: a `Router<User>` is a part of an app.
fn waits_for_guard(t: &TermDef) -> bool {
    let Type::Fn { ret, .. } = &t.sig else { return false };
    matches!(&**ret, Type::Named { args: Some(a), .. } if a.first().is_some_and(|c| !matches!(c, Type::Unit)))
}

/// Whether a function with this type can answer a browser that asks for a page.
fn is_page(sig: &Type) -> bool {
    let Type::Fn { params, ret, .. } = sig else { return false };
    let page = matches!(&**ret, Type::Response) || matches!(&**ret, Type::Named { h, .. } if h == "Html");
    page && matches!(params.as_slice(), [] | [Type::Request])
}

impl Environments {
    /// The function that gives the routes of a version: the one that is called `router`, or the only
    /// one for a whole app that no other uses.
    pub async fn router_in(&mut self, names: &NsMap) -> Result<Router> {
        self.cb.load_ns(names).await?;
        let libs = libs_of(names, &self.cb);
        let own = |name: &str| !name.split_once('.').is_some_and(|(alias, _)| libs.contains_key(alias));
        let (mut all, mut pages) = (vec![], vec![]);
        for (name, hash) in names.iter().filter(|(name, _)| own(name)) {
            let Def::Fn(f) = &*self.cb.def(hash) else { continue };
            if gives_routes(f) && (name == "router" || !waits_for_guard(f)) {
                all.push((name.clone(), hash.clone()));
            } else if is_page(&f.sig) {
                pages.push(name.clone());
            }
        }
        if all.iter().any(|(name, _)| name == "router") {
            return Ok(Router::Is("router".into()));
        }
        // One can put others together.
        let mut used: HashSet<String> = HashSet::new();
        for (name, hash) in all.iter().filter(|_| all.len() > 1) {
            used.extend(self.cb.reach(names, name, hash).await?.into_iter().map(|(other, _)| other).filter(|other| other != name));
        }
        let mut names: Vec<String> = all.into_iter().map(|(name, _)| name).filter(|name| !used.contains(name)).collect();
        Ok(match names.len() {
            0 => Router::Missing(pages.iter().find(|p| *p == "home").or(pages.first()).cloned()),
            1 => Router::Is(names.remove(0)),
            _ => Router::Several(names),
        })
    }

    /// Whether the next promote with this configuration takes the routes of the version's router: the
    /// environment never had one, and nobody approves what it serves. People who do say that themselves.
    pub async fn takes_routes(&mut self, cur: &EnvRecord, config: &EnvConfig) -> Result<bool> {
        let mut had = cur.entry_history.iter().flatten().flatten().chain([&cur.entries, &config.routes]);
        Ok(!had.any(has_routes) && self.rule(&cur.env).await?.is_none())
    }

    /// What an environment serves with this version.
    pub(crate) async fn with_router(&mut self, cur: &EnvRecord, mut config: EnvConfig, names: &NsMap) -> Result<EnvConfig> {
        if self.takes_routes(cur, &config).await?
            && let Router::Is(name) = self.router_in(names).await?
        {
            config.routes.insert(ROUTER.into(), name);
        }
        Ok(config)
    }
}
