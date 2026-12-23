//! Environments: signed compare-and-swap pointer records.
//!
//! An environment is a namespace hash bound to routes, granted effects and a
//! policy. Promote and rollback are one conditional write to refs/env/<name>.
//! Every record is signed and chains to the record it replaced.
//!
//! Strict environments are named in the trust log, not chosen by a name like
//! "prod". A change to what a strict environment serves needs approvals from
//! enrolled humans over a payload that binds the exact change.

use crate::comments::{self, About};
use crate::compare::History;
use crate::confirm::unconfirmed;
use crate::data;
use crate::hub::verify_hub;
use crate::jobs::{self, Runs};
use crate::keys::{Keyring, Sign, published_key};
use crate::lineage::{self, Moves};
use crate::look::Look;
use crate::records::*;
use crate::review::{called, data_lines, lowered_line, served, settings_line};
use crate::routes::gives_routes;
use crate::settings;
use crate::testruns::{self, Test, TestTime, Tests};
use crate::trust::{EnvRule, NS_APPROVE, Signature, Trust, parse_signature, signed_bytes};
use crate::util::{count, iso, iso_now, now_ms, people, unknown_field};
use crate::{Result, err, store_err};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value, json};
use shadow_codebase::rehash::Rehash;
use shadow_codebase::{Codebase, EnvBase, Held, NsMap, TableNames, grant_form, readable};
use shadow_core::ast::{Def, Expr, ExprKind, Label, LibDef, Param, TermDef, Type, plain_name};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::hash::is_hash_like;
use shadow_core::{canonical, nested, short_hash};
use shadow_lang::core::{
    answers_json, eff_base, eff_index, eff_param, eff_param_index, effect_info, grant_includes, granted_effects, is_eff_param, is_local_eff, msg_only_param,
    normalize_origin, origin_eff, plain_encode, subst_params,
};
use shadow_lang::diagnostics::close_matches;
use shadow_lang::labels;
use shadow_lang::print::Names;
use shadow_lang::typecheck::{TResult, TypeEnv, impl_head};
use shadow_runtime::eval::{Runtime, RuntimeOptions};
use shadow_runtime::handlers::{FrozenDefs, TestHandler, config_name_ok};
use shadow_runtime::http::{ambiguous_routes, return_problem, route_signature_problem, type_tag_of};
use shadow_runtime::schedule::split_key;
use shadow_runtime::tablecheck::{CheckKind, Draft, check_tables, moved_tables};
use shadow_runtime::turns::{Turns, in_turn};
use shadow_runtime::value::Value as RtValue;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// How many pure page functions promote runs looking for static recipes, and how many recipes it makes.
const MAX_STATIC_PAGES: usize = 2000;
const MAX_STATIC_RECIPES: usize = 2000;

/// Schedules sit in the routes map as `SCHEDULE <name> <when>`: each must read as a
/// schedule, and two must not share a name (their runs are recorded by name).
pub fn check_schedules(routes: &Entries) -> Result<()> {
    use shadow_runtime::schedule;
    let mut seen = std::collections::HashSet::new();
    for k in routes.keys().filter(|k| schedule::is_schedule_key(k)) {
        let Some((name, when)) = schedule::split_key(k) else {
            return Err(err("config", format!("'{k}' is not a schedule: write `SCHEDULE <name> <when>`")));
        };
        if !schedule::name_ok(name) {
            return Err(err("config", format!("schedule name '{name}' may only hold letters, digits, -, _ and . (64 at most)")));
        }
        let s = schedule::parse(when).map_err(|m| err("config", format!("schedule {name}: {m}")))?;
        if s.text != when {
            return Err(err("config", format!("schedule {name}: write it as `{}`", s.text)));
        }
        if !seen.insert(name.to_string()) {
            return Err(err("config", format!("two schedules are named {name}: give each its own name")));
        }
    }
    Ok(())
}

/// A Hub that changes environments itself. With one, create, configure, promote and
/// rollback are single calls: the Hub builds the evidence next to the bucket.
#[async_trait]
pub trait RemoteEnvs: Send + Sync {
    async fn env_call(&self, env: &str, op: &str, body: Value) -> Result<Value>;
    /// POST to another of the Hub's calls, such as `/v1/requests/<n>/merge`.
    async fn call(&self, path: &str, _body: Value) -> Result<Value> {
        Err(err("usage", format!("this store can't answer {path}")))
    }
    /// GET one of them, such as `/v1/deploy/line`.
    async fn ask(&self, path: &str) -> Result<Value> {
        Err(err("usage", format!("this store can't answer {path}")))
    }
}

#[derive(Default)]
pub struct EnvOptions {
    /// The trust root this process pins. None: accept the store's root on first sight.
    pub trust_root: Option<String>,
    /// The Hub key this process pins. None: use the key the store reports. Some(None): do not check.
    pub hub_key: Option<Option<String>>,
    pub remote: Option<Arc<dyn RemoteEnvs>>,
    /// The most time one round of tests may take; past it, the rest don't run (`TestResult::late`).
    pub test_budget_ms: Option<i64>,
}

#[derive(Default, Clone)]
pub struct PromoteOptions {
    /// Run tests without the shared cache, so an approver never trusts results someone else wrote.
    pub fresh: bool,
    /// Accept a table change the version served now could not read back.
    pub one_way: bool,
    /// On a Hub: the person behind the token asking.
    pub responsible: Option<String>,
    /// Queued jobs for these function names may be lost by this promote ("*": any).
    pub drop_pending: Vec<String>,
    /// What the environment may do from this version on, beside what it may do now: the version
    /// and the grants it needs land as one change, which people approve as a whole.
    pub grant: Vec<String>,
    /// Conflicts that the branch being checked or promoted holds (`Environments::version_of`): a
    /// version whose entry points reach a held name, or any of its candidates, is blocked until a
    /// change resolves it. So is every version of a branch that holds which library an alias is.
    pub held: Vec<Held>,
    /// The version is one that somebody is still writing (`shadow dev`), for an environment on
    /// their own machine. Its tests are left to them.
    pub draft: Option<Draft>,
}

pub struct Promoted {
    pub record: EnvRecord,
    pub evidence: Evidence,
    pub evidence_hash: String,
}

impl Promoted {
    /// Whether it changed the environment, which can serve all of it already.
    pub fn changed(&self) -> bool {
        self.record.evidence.as_deref() == Some(self.evidence_hash.as_str())
    }

    /// What it did, in one line.
    pub fn did(&self, look: &Look) -> String {
        let (env, version) = (&self.record.env, look.bold_version(self.record.ns.as_deref().unwrap_or_default()));
        if self.changed() { look.done(&format!("{env} is now {version}")) } else { format!("{env} is on {version} already: nothing to promote") }
    }
}

pub struct Review {
    pub request: PendingRequest,
    /// Rebuilt here, and with why tests failed (`explained`), which is no part of `core`.
    pub evidence: Evidence,
    pub core: String,
    /// The evidence rebuilt here hashes to what the request claims.
    pub matches: bool,
    /// What the changes say that it brings, and the ones that it takes back, newest first
    /// (`lineage::Moves`). Not checked.
    pub intents: Vec<Value>,
    pub takes_back: Vec<Value>,
    pub defs: DefChanges,
    pub approvals: Vec<Approval>,
}

#[derive(Default, Debug, Clone, serde::Serialize)]
pub struct DefChanges {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

pub struct Need {
    pub needed: bool,
    pub min: i64,
    pub not_initiator: bool,
    pub reasons: Vec<String>,
    pub carry: Option<Vec<Approval>>,
    /// What would be served whose code may do something else than it says.
    pub unconfirmed: Vec<Unconfirmed>,
}

impl Need {
    /// What a request for it waits for.
    pub(crate) fn needs(&self) -> Needs {
        if self.needed {
            Needs { min: self.min, not_initiator: self.not_initiator, reasons: self.reasons.clone() }
        } else {
            Needs { min: 0, not_initiator: false, reasons: vec![] }
        }
    }
}

type Listener = Box<dyn Fn(&str) + Send + Sync>;

pub struct Environments {
    pub cb: Codebase,
    pub keys: Keyring,
    trust_root: Option<String>,
    trust_cache: Option<Arc<Trust>>,
    hub_key: Option<Option<String>>,
    remote: Option<Arc<dyn RemoteEnvs>>,
    test_budget_ms: Option<i64>,
    /// The newest record seen per environment: a record older than it is a replay and is refused.
    newest: HashMap<String, (i64, String)>,
    listeners: Vec<Listener>,
}

/// A version's entry points under an environment's configuration, and what blocks them.
struct EntryPoints {
    entries: Entries,
    routed: Vec<Routed>,
    responds: Vec<Responds>,
    settings: RouteSettingsMap,
    blocked: Vec<String>,
}

/// What an environment must grant beside these for code that performs `eff`.
fn not_granted(grants: &[String], eff: &[String]) -> Vec<String> {
    let covered = |e: &String| e == shadow_runtime::receive::RECEIVE || shadow_lang::core::grant_allows_code(grants, e);
    granted_effects(eff).into_iter().filter(|e| !covered(e)).collect()
}

/// Those of these effects that an environment can grant.
fn as_grants(eff: Vec<String>) -> Vec<String> {
    uniq(eff.into_iter().filter(|g| check_grant(g).is_ok()))
}

/// An environment's configuration with these granted too.
fn with_grants(rec: &EnvRecord, more: &[String]) -> Result<EnvConfig> {
    let mut config = rec.config.clone();
    for g in more {
        check_grant(g)?;
        if !grant_includes(&config.grants, g) {
            config.grants.push(g.clone());
        }
    }
    if config.grants != rec.config.grants {
        Environments::sandbox_check(&rec.env, &config.grants)?;
    }
    Ok(config)
}

/// What a promote that waits is to grant beside what its environment does now. Nothing else of the
/// configuration can come with one.
fn grants_asked(cur: &EnvRecord, req: &PendingRequest) -> Result<Vec<String>> {
    let rest = EnvConfig { grants: cur.config.grants.clone(), ..req.config.clone() };
    match req.config.grants.strip_prefix(&cur.config.grants[..]) {
        Some(more) if same_json(&rest, &cur.config) => Ok(more.to_vec()),
        _ => Err(err("auth", format!("request {} carries a different config than {} has", req.id, cur.env))),
    }
}

fn check_grant(g: &str) -> Result<()> {
    if effect_info(g).is_none() {
        return Err(err("config", format!("unknown effect '{g}'")));
    }
    if eff_base(g) == "Durable" {
        return Err(err("config", "Durable is never granted: only a workflow has it, as it runs (start one with Workflows.start)"));
    }
    if eff_base(g) == shadow_runtime::receive::RECEIVE {
        return Err(err("config", "Receive needs no grant: every route may read the request it answers"));
    }
    if !shadow_lang::core::grantable(g) {
        return Err(err("config", format!("no environment can grant '{g}': it is the effect of test-only builtins (Router.handle), so only tests perform it")));
    }
    let Some(ix) = eff_index(g) else { return Ok(()) };
    let base = eff_base(g);
    let ident = |s: &str| {
        let mut c = s.chars();
        c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '.')
    };
    // A library's table is `acme/accounts.users`, and `acme/accounts.*` are all of them.
    let table = match shadow_lang::core::table_library(ix) {
        Some((lib, table)) if lib.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'/') => table,
        Some(_) => "",
        None => ix,
    };
    if base == "Db" && (ident(plain_name(table)) || (table == "*" && ix != "*")) {
        return Ok(());
    }
    if (base == "Http" || base == "Net") && (ix == shadow_lang::core::PUBLIC || normalize_origin(ix).as_deref() == Some(ix)) {
        return Ok(());
    }
    if base == "Objects" && shadow_lang::core::object_prefix_ok(ix) {
        return Ok(());
    }
    Err(Box::new(ShadowError::new(
        "config",
        format!(
            "'{g}' is not a grant: narrow Db to a table (Db<links>), to a library's table (Db<acme/accounts.users>) or all of its tables (Db<acme/accounts.*>), Http or Net to an origin (Net<https://api.example.com>) or to public (Net<public>, any address on the public internet) or Objects to a key prefix ending in / (Objects<uploads/>)"
        ),
        None,
        Map::new(),
        DiagParts { id: Some("S0405".into()), ..Default::default() },
    )))
}

fn reversible(e: &str) -> bool {
    effect_info(e).is_some_and(|i| i.reversible)
}

fn sig_eff(t: &Type) -> Vec<String> {
    match t {
        Type::Fn { eff, .. } => eff.clone(),
        _ => vec![],
    }
}

fn sig_params(t: &Type) -> Vec<String> {
    match t {
        Type::Fn { params, .. } => params.iter().map(type_tag_of).collect(),
        _ => vec![],
    }
}

fn dedup_sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    v.dedup();
    v
}

fn uniq(v: impl IntoIterator<Item = String>) -> Vec<String> {
    let s: IndexSet<String> = v.into_iter().collect();
    s.into_iter().collect()
}

/// Fuel for evaluating an environment's router function at promote.
const ROUTER_FUEL: i64 = 1_000_000;

fn lit_text(s: &str) -> Expr {
    Expr::new(ExprKind::Lit { v: json!(s), raw: false })
}

/// A builtin layer's argument as a literal: text, a whole number, or a list of them.
fn lit_expr(j: &serde_json::Value) -> Expr {
    match j {
        serde_json::Value::Array(a) => Expr::new(ExprKind::List { items: a.iter().map(lit_expr).collect() }),
        other => Expr::new(ExprKind::Lit { v: other.clone(), raw: false }),
    }
}

/// A builtin layer's argument as the evidence shows it: JSON, and a record as
/// `{hsts: 0, referrerPolicy: "no-referrer"}`.
fn shown_arg(v: &RtValue) -> String {
    match v {
        RtValue::Rec(f) => format!("{{{}}}", f.to_fields().iter().map(|(k, x)| format!("{k}: {}", shown_arg(x))).collect::<Vec<_>>().join(", ")),
        other => shadow_runtime::value::to_json(other).to_string(),
    }
}

/// A step in front of a router's handler: a named function (None when it is not one, already
/// reported), or a builtin layer with its arguments as expressions.
enum Step {
    Named(Option<String>),
    /// `exprs` is None for a layer that is the builtin itself (`Layer.etag`), written as a reference.
    Builtin {
        name: &'static str,
        exprs: Option<Vec<Expr>>,
        shown: String,
        uses: Vec<String>,
    },
}

fn ref_to(h: &str) -> Expr {
    Expr::new(ExprKind::Ref { h: h.to_string(), d: None })
}

/// A guard or a handler as it runs in one route, behind a guard that passes on a `ctx`: with the
/// effect parameters that this settles filled in, and which those are. `fn signIn<e>(s: Setup<{e}>,
/// req: Request): Response / {e}` behind a guard that gives a `Setup<{Net<api>}>` performs `Net<api>`.
fn after_guard(mut t: Arc<TermDef>, ctx: &Option<Type>) -> (Arc<TermDef>, BTreeSet<usize>) {
    let mut found = BTreeMap::new();
    if let (Some(ctx), Type::Fn { params, .. }) = (ctx, &t.sig)
        && let Some(first) = params.first()
    {
        settle_effects(first, ctx, &mut found);
        // The parameters that are still open stay what they are.
        let args: Vec<Type> = t
            .tparams
            .iter()
            .flatten()
            .enumerate()
            .map(|(i, p)| match found.get(&i) {
                Some(eff) => Type::of_effects(eff.clone()),
                None if p.eff => Type::of_effects(vec![eff_param(i)]),
                None => Type::Param { i: i as u32 },
            })
            .collect();
        // Where the guard's value is of another type, that is said of the types as written.
        if subst_params(first, &args) == *ctx {
            let sig = subst_params(&t.sig, &args);
            Arc::make_mut(&mut t).sig = sig;
        } else {
            found.clear();
        }
    }
    (t, found.into_keys().collect())
}

/// What the effect parameters in `want` stand for where a `given` is passed: all that is performed
/// there. Whether the two are the same type then is for the caller to check.
fn settle_effects(want: &Type, given: &Type, found: &mut BTreeMap<usize, Vec<String>>) {
    match (want, given) {
        (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => settle_effects(a, b, found),
        (Type::Named { args: Some(a), .. }, Type::Named { args: Some(b), .. }) => a.iter().zip(b).for_each(|(a, b)| settle_effects(a, b, found)),
        (Type::Fn { params: pa, ret: ra, eff: ea }, Type::Fn { params: pb, ret: rb, eff: eb }) => {
            pa.iter().zip(pb).for_each(|(a, b)| settle_effects(a, b, found));
            settle_effects(ra, rb, found);
            for e in ea.iter().filter(|e| is_eff_param(e)) {
                found.entry(eff_param_index(e)).or_insert_with(|| eb.clone());
            }
        }
        _ => {}
    }
}

/// The definition a route behind guards or layers is served by: `fn(req: Request): Response`
/// with the chain's effects, whose body hands the chain (guards and layers in order, by hash)
/// and the handler to `Router.serve`. Its hash is fixed by theirs, so the same router always
/// flattens to the same table.
///
/// What the handler's value is answered through (`resp`) are the call's dictionaries, with their
/// roles its fourth argument, so the hashes of the impls in them fix this one's too. Without
/// any, the call is the three-argument one routes have always had, so their hashes do not move.
fn chain_def(steps: Vec<Expr>, handler: &str, eff: Vec<String>, resp: &[Answer], extract: &[Expr]) -> Def {
    // What it answers through, by role, then one extractor dictionary per handler parameter (`arg`).
    let mut dicts: Vec<Answer> = resp.to_vec();
    dicts.extend(extract.iter().map(|e| ("arg", e.clone())));
    let serve = Expr::new(ExprKind::Builtin {
        name: shadow_runtime::router::SERVE.to_string(),
        d: (!dicts.is_empty()).then(|| dicts.iter().map(|(_, e)| e.clone()).collect()),
    });
    let mut args = vec![Expr::new(ExprKind::List { items: steps }), ref_to(handler), Expr::new(ExprKind::Local { i: 0 })];
    if !dicts.is_empty() {
        args.push(Expr::new(ExprKind::List { items: dicts.iter().map(|(r, _)| lit_text(r)).collect() }));
    }
    let call = Expr::new(ExprKind::Call { f: Box::new(serve), args, using: None, pipe: false });
    let body = Expr::new(ExprKind::Lam { params: vec![Param { n: "req".into(), t: Type::Request, inferred: false }], body: Box::new(call) });
    let sig = Type::Fn { params: vec![Type::Request], ret: Box::new(Type::Response), eff };
    Def::Fn(Arc::new(TermDef { sig, body, tparams: None, impl_: None, labels: None, spans: None }))
}

/// A builtin with these dictionaries (`None` without any).
fn builtin_with(name: &str, resp: &[Answer]) -> Expr {
    let d = (!resp.is_empty()).then(|| resp.iter().map(|(_, d)| d.clone()).collect());
    Expr::new(ExprKind::Builtin { name: name.to_string(), d })
}

/// What each answers (`"value"`, `"ok"`, `"err"`), in the order of the dictionaries.
fn roles(resp: &[Answer]) -> Expr {
    Expr::new(ExprKind::List { items: resp.iter().map(|(r, _)| lit_text(r)).collect() })
}

/// The definition a route with nothing in front of its handler is served by when the handler's
/// value is answered through dictionaries: the handler's parameters (so the server passes
/// what it passed the handler), its effects, and a body that answers its value through them:
/// `fn(id: Text): Response { Router.respond(h(id), ["value"]) }`.
fn respond_def(handler: &str, t: &TermDef, resp: &[Answer]) -> Option<Def> {
    let Type::Fn { params, eff, .. } = &t.sig else { return None };
    let names: Vec<String> = match &t.body.k {
        ExprKind::Lam { params: ps, .. } if ps.len() == params.len() => ps.iter().map(|p| p.n.clone()).collect(),
        _ => (0..params.len()).map(|i| format!("p{i}")).collect(),
    };
    let n = params.len() as u32;
    let call = Expr::new(ExprKind::Call {
        f: Box::new(ref_to(handler)),
        args: (0..n).map(|k| Expr::new(ExprKind::Local { i: n - 1 - k })).collect(),
        using: None,
        pipe: false,
    });
    let answer =
        Expr::new(ExprKind::Call { f: Box::new(builtin_with(shadow_runtime::router::RESPOND, resp)), args: vec![call, roles(resp)], using: None, pipe: false });
    let ps = params.iter().zip(names).map(|(t, n)| Param { n, t: t.clone(), inferred: false }).collect();
    let body = Expr::new(ExprKind::Lam { params: ps, body: Box::new(answer) });
    let sig = Type::Fn { params: params.clone(), ret: Box::new(Type::Response), eff: eff.clone() };
    Some(Def::Fn(Arc::new(TermDef { sig, body, tparams: None, impl_: None, labels: None, spans: None })))
}

/// What a definition made for a route (`chain_def`, `respond_def`) serves.
pub struct Behind<'a> {
    /// The handler it calls.
    pub handler: &'a str,
    /// What is in front of it, outermost first, of what is a definition: `("guard", hash)` or
    /// `("layer", hash)`.
    pub chain: Vec<(&'a str, &'a str)>,
    /// The guards in front of it, outermost first. Each can answer in its place.
    pub guards: Vec<&'a str>,
    /// Layers are in front of it, which can answer in its place too.
    pub layered: bool,
    /// Those of them that are definitions.
    pub layers: Vec<&'a str>,
    /// The parts of its value (`value`, `ok`, `err`) that the program's `impl Respond` answers.
    pub responds: Vec<&'a str>,
}

/// Reads a definition made for a route back; `None` for any other, a handler served as it is.
pub fn behind<'a>(cb: &Codebase, d: &'a Def) -> Option<Behind<'a>> {
    let ExprKind::Lam { body, .. } = &d.as_term()?.body.k else { return None };
    let ExprKind::Call { f, args, .. } = &body.k else { return None };
    let ExprKind::Builtin { name, d } = &f.k else { return None };
    let (handler, steps, roles) = match (name.as_str(), args.first().map(|a| &a.k)) {
        (shadow_runtime::router::SERVE, Some(ExprKind::List { items })) => (args.get(1)?, items.as_slice(), args.get(3)),
        (shadow_runtime::router::RESPOND, Some(ExprKind::Call { f, .. })) => (&**f, &[][..], args.get(1)),
        _ => return None,
    };
    let ExprKind::Ref { h: handler, .. } = &handler.k else { return None };
    let text = |e: &'a Expr| if let ExprKind::Lit { v, .. } = &e.k { v.as_str() } else { None };
    // Each step is `["guard", f]` or `["layer", f]`.
    let step = |step: &'a Expr| {
        let ExprKind::List { items } = &step.k else { return None };
        let ExprKind::Ref { h, .. } = &items.get(1)?.k else { return None };
        Some((text(items.first()?)?, h.as_str()))
    };
    let chain: Vec<(&str, &str)> = steps.iter().filter_map(step).collect();
    let named = |kind: &str| -> Vec<&'a str> { chain.iter().filter(|(k, _)| *k == kind).map(|(_, h)| *h).collect() };
    let guards = named("guard");
    let roles = match roles.map(|r| &r.k) {
        Some(ExprKind::List { items }) => items.as_slice(),
        _ => &[],
    };
    let own = |d: &Expr| matches!(&d.k, ExprKind::Ref { h, .. } if cb.try_def(h).is_some_and(|d| d.as_term().and_then(|t| t.impl_.as_ref()).is_some_and(|i| i.trait_ == "Respond")));
    let responds = roles.iter().zip(d.iter().flatten()).filter(|(_, d)| own(d)).filter_map(|(r, _)| text(r)).collect();
    Some(Behind { handler, layered: guards.len() < steps.len(), guards, layers: named("layer"), responds, chain })
}

/// What answers each route that `rec` has from its router. The evidence of the promote that
/// brought its version says so; after a rollback it is read back from what is served, which
/// leaves out what a handler reads and the route's settings.
pub async fn routed_of(cb: &mut Codebase, rec: &EnvRecord) -> Result<Vec<Routed>> {
    let said = match &rec.evidence {
        Some(h) => get_json::<Evidence>(cb, &format!("evidence/{h}")).await?.and_then(|(e, _)| e.routed),
        None => None,
    };
    let (None, Some(router), Some(ns)) = (&said, rec.config.routes.get(shadow_runtime::router::ROUTER), &rec.ns) else {
        return Ok(said.unwrap_or_default());
    };
    let ns = cb.get_ns(ns).await?;
    let own: Vec<(&String, &String)> = rec.entries.iter().filter(|(route, _)| !rec.config.routes.contains_key(*route)).collect();
    cb.preload(own.iter().map(|(_, h)| h.as_str())).await?;
    let names = cb.names(&ns);
    let name = |h: &str| names.term(h).unwrap_or_else(|| short_hash(h));
    let routed = own.into_iter().filter_map(|(route, h)| {
        let d = cb.try_def(h)?;
        let made = behind(cb, &d);
        Some(Routed {
            route: route.clone(),
            router: router.clone(),
            handler: name(made.as_ref().map_or(h.as_str(), |m| m.handler)),
            chain: made.iter().flat_map(|m| &m.chain).map(|(kind, h)| format!("{kind} {}", name(h))).collect(),
            reads: vec![],
            settings: vec![],
        })
    });
    Ok(routed.collect())
}

/// An empty dictionary, for a handler parameter no dictionary fills (a `Request`, or the
/// value a guard passes on).
fn no_dict() -> Expr {
    Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d: vec![] })
}

/// The `:name` and `*name` parameters of a route's pattern (`GET /notes/:id`).
fn pattern_params(key: &str) -> Vec<String> {
    let pattern = key.split_once(' ').map(|(_, p)| p).unwrap_or_default();
    pattern.split('/').filter_map(|s| s.strip_prefix(':').or_else(|| s.strip_prefix('*'))).map(str::to_string).collect()
}

fn bounded_impl(route: &str, name: &str) -> String {
    format!("{route} answers through {name}, which has trait bounds of its own; a route has no dictionaries to give it, so write an impl for the concrete type")
}

/// A canonical `impl Respond<T>` of the namespace: its hash and name, and whether it has trait
/// bounds of its own (a route has no dictionaries to give it).
struct RespondImpl {
    h: String,
    name: String,
    bounded: bool,
}

/// The impls of `Respond` a handler's declared return type answers through, by role: the
/// whole value, else the `Ok` and the `Err` of a `Result`. Only the program's own types are
/// looked up: a builtin type (Text, HttpError, Option ...) keeps its builtin answer.
fn responders<'a>(ret: &Type, impls: &'a HashMap<String, RespondImpl>) -> Vec<(&'static str, &'a RespondImpl)> {
    let own = |t: &Type| match t {
        Type::Named { h, .. } if !shadow_lang::core::is_builtin_typedef(h) => impls.get(h),
        _ => None,
    };
    if let Some(i) = own(ret) {
        return vec![("value", i)];
    }
    match ret {
        Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => {
            [("ok", own(&a[0])), ("err", own(&a[1]))].into_iter().filter_map(|(r, i)| i.map(|i| (r, i))).collect()
        }
        _ => vec![],
    }
}

/// A part of a handler's value (`value`, `ok`, `err`), and the dictionary it is answered through.
type Answer = (&'static str, Expr);

/// What the value of a handler that returns `ret` is answered through: the program's impls of
/// `Respond` for it (`found`), and the `Encode` of what is answered as JSON. Plain data is written
/// the same without one, so there is none for it. Fails with why it can't be written.
fn answered_through(ret: &Type, found: &[(&'static str, &RespondImpl)], encode: &dyn Fn(&Type) -> TResult<Expr>) -> std::result::Result<Vec<Answer>, String> {
    let mut out: Vec<Answer> = found.iter().map(|(r, i)| (*r, ref_to(&i.h))).collect();
    if let Some((role, t)) = answers_json(ret)
        && !found.iter().any(|(r, _)| *r == role || *r == "value")
    {
        let d = encode(t).map_err(|e| std::iter::once(e.message()).chain(e.notes.iter().cloned()).collect::<Vec<_>>().join("; "))?;
        if plain_encode(&d).is_none() {
            out.insert(0, (role, d));
        }
    }
    Ok(out)
}

pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(cb: &Codebase, key: &str) -> Result<Option<(T, String)>> {
    let Some(o) = cb.store.get(key).await.map_err(store_err)? else { return Ok(None) };
    let v = nested::from_str(&o.body).map_err(|e| err("integrity", format!("{key} is not readable: {e}")))?;
    Ok(Some((v, o.etag)))
}

/// Libraries whose exported code is reachable from these entry points, by alias.
pub async fn served_libraries(cb: &mut Codebase, ns_hash: Option<&str>, entries: &Entries) -> Result<IndexMap<String, Arc<LibDef>>> {
    let mut out = IndexMap::new();
    let Some(ns_hash) = ns_hash else { return Ok(out) };
    if entries.is_empty() {
        return Ok(out);
    }
    let ns = cb.get_ns(ns_hash).await?;
    let mut closure: Option<IndexSet<String>> = None;
    for (alias, h) in ns.iter().filter(|(n, _)| !n.contains('.')) {
        let d = cb.get_def(h).await?;
        let Def::Lib(l) = &*d else { continue };
        if closure.is_none() {
            let roots: Vec<String> = entries.values().cloned().collect();
            closure = Some(cb.closure(&roots).await?);
        }
        if l.exports.values().any(|x| closure.as_ref().is_some_and(|c| c.contains(x))) {
            out.insert(alias.clone(), l.clone());
        }
    }
    Ok(out)
}

/// What changes in served library code between two versions.
pub async fn library_changes(cb: &mut Codebase, before: (Option<&str>, &Entries), after: (Option<&str>, &Entries)) -> Result<Vec<LibraryChange>> {
    let a = served_libraries(cb, before.0, before.1).await?;
    let b = served_libraries(cb, after.0, after.1).await?;
    let known: Vec<&String> = a.values().map(|l| &l.publisher).collect();
    let mut out = vec![];
    for (alias, l) in &b {
        let old = a.values().find(|o| o.name == l.name).or_else(|| a.get(alias));
        if let Some(o) = old
            && o.release == l.release
            && same_json(&o.allow, &l.allow)
        {
            continue;
        }
        out.push(LibraryChange {
            alias: alias.clone(),
            name: l.name.clone(),
            before: old.map(|o| o.version.clone()),
            after: Some(l.version.clone()),
            publisher: l.publisher.clone(),
            new_publisher: l.publisher != "toolchain" && !known.contains(&&l.publisher),
            allow: l.allow.clone(),
        });
    }
    for (alias, l) in &a {
        if b.values().any(|n| n.name == l.name) {
            continue;
        }
        out.push(LibraryChange {
            alias: alias.clone(),
            name: l.name.clone(),
            before: Some(l.version.clone()),
            after: None,
            publisher: l.publisher.clone(),
            new_publisher: false,
            allow: l.allow.clone(),
        });
    }
    // localeCompare on aliases, which are plain identifiers.
    out.sort_by(|x, y| x.alias.to_lowercase().cmp(&y.alias.to_lowercase()).then(x.alias.cmp(&y.alias)));
    Ok(out)
}

/// Verify a record's own signature. v1 records use the old published-key scheme.
pub async fn verify_record_sig(cb: &Codebase, trust: Option<&Trust>, rec: &EnvRecord) -> std::result::Result<(), String> {
    let unsigned = rec.unsigned();
    if rec.v == 1 || rec.sig.is_string() {
        let pub_obj = cb.store.get(&format!("keys/{}.pub", rec.signer)).await.map_err(|e| e.to_string())?;
        let Some(p) = pub_obj else { return Err(format!("no public key for {}", rec.signer)) };
        return verify_v1(&p.body, &canonical(&unsigned), rec.sig.as_str().unwrap_or(""));
    }
    let Ok(sig) = parse_signature(&rec.sig) else { return Err("record names no signing key".into()) };
    let Some(kid) = rec.key_id.as_deref().filter(|k| *k == sig.key_id()) else { return Err("record names no signing key".into()) };
    if let Some(t) = trust {
        if t.keys.contains_key(kid) {
            // A stored record: one signed before its algorithm was retired stays valid.
            let c = t.check_stored(&unsigned, NS_RECORD, &rec.sig, Some(now_ms()));
            return if c.ok { Ok(()) } else { Err(c.error.unwrap_or_default()) };
        }
        if t.revoked.contains_key(kid) {
            return Err(format!("record signed by revoked key {kid}"));
        }
    }
    let pk = published_key(&*cb.store, kid).await.map_err(|e| e.message())?;
    let Some(pk) = pk else { return Err(format!("key {kid} is neither enrolled nor published")) };
    if matches!(sig, Signature::Webauthn { .. }) {
        return Err("a passkey must be enrolled to sign records".into());
    }
    if trust.and_then(|t| t.policy.algorithms.as_ref()).is_some_and(|p| p.distrusts(pk.alg)) {
        return Err(format!("key {kid} uses {}, which this project's trust policy distrusts", pk.alg));
    }
    crate::sigs::verify(&pk, &sig, &signed_bytes(&unsigned), NS_RECORD).map(|_| ())
}

/// v1 records: base64 ed25519 over canonical JSON, with a PEM (SPKI) public key.
fn verify_v1(pem: &str, msg: &str, sig: &str) -> std::result::Result<(), String> {
    use ed25519_dalek::pkcs8::DecodePublicKey;
    let k = ed25519_dalek::VerifyingKey::from_public_key_pem(pem.trim()).map_err(|e| e.to_string())?;
    let raw = crate::util::b64_decode_lenient(sig);
    let arr: [u8; 64] = raw.try_into().map_err(|_| "bad signature".to_string())?;
    k.verify_strict(msg.as_bytes(), &ed25519_dalek::Signature::from_bytes(&arr)).map_err(|_| "bad signature".to_string())
}

impl Environments {
    pub fn new(cb: Codebase, keys: Keyring, opts: EnvOptions) -> Environments {
        Environments {
            cb,
            keys,
            trust_root: opts.trust_root,
            trust_cache: None,
            hub_key: opts.hub_key,
            remote: opts.remote,
            test_budget_ms: opts.test_budget_ms,
            newest: HashMap::new(),
            listeners: vec![],
        }
    }

    fn store(&self) -> Arc<dyn shadow_store::ObjectStore> {
        self.cb.store.clone()
    }

    /// Hear about environment records this process writes.
    /// The most time one round of tests may take from now on (None: no limit).
    pub fn set_test_budget(&mut self, ms: Option<i64>) {
        self.test_budget_ms = ms;
    }

    /// The Hub this store is behind, if any.
    pub fn remote(&self) -> Option<Arc<dyn RemoteEnvs>> {
        self.remote.clone()
    }

    pub fn on_write(&mut self, f: impl Fn(&str) + Send + Sync + 'static) {
        self.listeners.push(Box::new(f));
    }

    fn notify(&self, env: &str) {
        for l in &self.listeners {
            l(env);
        }
    }

    async fn via_hub(&self, env: &str, op: &str, body: Value) -> Result<Option<Value>> {
        let Some(r) = &self.remote else { return Ok(None) };
        let v = r.env_call(env, op, body).await.map_err(|e| older_hub(e, env, op))?;
        self.notify(env);
        Ok(Some(v))
    }

    /// The current trust log, or None when this store has none (then no environment is strict).
    pub async fn trust(&mut self) -> Result<Option<Arc<Trust>>> {
        if let Some(t) = &self.trust_cache {
            // Cheap check for new entries: one read of the next sequence number.
            let next = self.store().get(&crate::trust::trust_seq_key(t.seq + 1)).await.map_err(store_err)?;
            if next.is_none() {
                return Ok(Some(t.clone()));
            }
        }
        let t = Trust::load(&*self.store(), self.trust_root.as_deref()).await?;
        if let Some(t) = &t
            && self.trust_root.is_none()
        {
            self.trust_root = Some(t.root.clone()); // trust on first use, then pinned for this process
        }
        self.trust_cache = t.map(Arc::new);
        Ok(self.trust_cache.clone())
    }

    /// The Hub key records must carry, if any: named in the trust log, pinned, or the store's own.
    pub async fn hub(&mut self, trust: Option<&Trust>) -> Result<Option<String>> {
        if let Some(k) = trust.and_then(|t| t.hub_key.clone()) {
            return Ok(Some(k));
        }
        if self.hub_key.is_none() {
            // What the store says counts from then on. One that doesn't answer is asked again.
            let Ok(info) = self.store().describe().await else { return Ok(None) };
            self.hub_key = Some(info.hub_key);
        }
        Ok(self.hub_key.clone().flatten())
    }

    pub async fn rule(&mut self, env: &str) -> Result<Option<EnvRule>> {
        Ok(self.trust().await?.and_then(|t| t.rule(env).cloned()))
    }

    pub async fn get(&mut self, env: &str) -> Result<Option<(EnvRecord, String)>> {
        let Some((stored, etag)) = get_json::<Value>(&self.cb, &format!("refs/env/{env}")).await? else { return Ok(None) };
        let rec = known_record(env, stored)?;
        let trust = self.trust().await?;
        if let Some(hub) = self.hub(trust.as_deref()).await?
            && let Err(why) = verify_hub(&rec.to_value(), &hub)
        {
            return Err(err("auth", format!("environment record for {env} is not trusted: {why}")));
        }
        let h = record_hash(&rec);
        if let Some((seq, hash)) = self.newest.get(env)
            && (rec.seq < *seq || (rec.seq == *seq && h != *hash))
        {
            return Err(err(
                "auth",
                format!("environment record for {env} went backwards (record {} after record {seq}): an old record was put back", rec.seq),
            ));
        }
        self.newest.insert(env.to_string(), (rec.seq, h));
        if let Err(why) = verify_record_sig(&self.cb, trust.as_deref(), &rec).await {
            return Err(err("auth", format!("environment record for {env} has an invalid signature: {why}")));
        }
        if let Some(t) = &trust
            && let Some(rule) = t.rule(env)
        {
            check_vouched_for(t, rule, &rec)?;
        }
        Ok(Some((rec, etag)))
    }

    pub async fn list(&self) -> Result<Vec<String>> {
        Ok(self.store().list("refs/env/").await.map_err(store_err)?.into_iter().map(|k| k["refs/env/".len()..].to_string()).collect())
    }

    async fn write(&mut self, mut rec: EnvRecord, etag: Option<&str>) -> Result<EnvRecord> {
        // Servers load a version with one read of its bundle. Written before the pointer moves;
        // a failure only costs them speed.
        if rec.ns.is_some() {
            let _ = self.cb.put_bundle(rec.entries.values()).await;
        }
        let signer = self.keys.ensure(&rec.signer).await?;
        rec.v = 2;
        rec.key_id = Some(signer.key_id.clone());
        rec.sig = Value::Null;
        rec.hub = None;
        let sig = signer.sign(&signed_bytes(&rec.unsigned()), NS_RECORD)?;
        rec.sig = sig.to_value();
        let body = serde_json::to_string(&rec).map_err(|e| err("internal", e.to_string()))?;
        let ok = match self.store().put_if_match(&format!("refs/env/{}", rec.env), &body, etag).await {
            Ok(r) => r,
            Err(e) => return Err(err("guard", e.to_string())),
        };
        if ok.is_none() {
            return Err(err("raced", format!("environment {} changed while this update was in flight; retry", rec.env)));
        }
        self.notify(&rec.env);
        Ok(rec)
    }

    /// Strict environments can only live behind a Hub, which checks every write.
    async fn require_guard(&self, env: &str) -> Result<()> {
        if !self.store().describe().await.map_err(store_err)?.guarded {
            return Err(err(
                "policy",
                format!(
                    "{env} is strict, and strict environments need a hub: a plain store accepts any write. Serve this store with 'shadow hub serve' and point SHADOW_STORE at it."
                ),
            ));
        }
        Ok(())
    }

    fn sandbox_check(env: &str, grants: &[String]) -> Result<()> {
        if env.starts_with("sandbox") {
            let bad: Vec<&String> = grants.iter().filter(|g| !reversible(g)).collect();
            if !bad.is_empty() {
                return Err(err(
                    "policy",
                    format!("sandboxes never hold irreversible effects ({})", bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
                ));
            }
        }
        Ok(())
    }

    /// What an environment that is to be like `other` starts with: its routes and schedules, and
    /// those of its grants that the code it serves uses, or all of them while it serves none.
    pub async fn like(&mut self, other: &str) -> Result<(Entries, Vec<String>)> {
        let (rec, _) = self.get(other).await?.ok_or_else(|| err("missing", format!("no environment {other}")))?;
        self.cb.preload(rec.entries.values()).await?;
        let used: Vec<String> = uniq(rec.entries.values().flat_map(|h| self.effects_of(h)));
        let uses = |g: &String| used.iter().any(|e| shadow_lang::core::grant_allows_code([g], e));
        let grants = rec.config.grants.iter().filter(|g| rec.entries.is_empty() || uses(g)).cloned().collect();
        Ok((rec.config.routes, grants))
    }

    pub async fn create(&mut self, env: &str, routes: Option<Entries>, grants: Option<Vec<String>>, policy: Option<Policy>, signer: &str) -> Result<EnvRecord> {
        if let Some(r) = &routes {
            check_schedules(r)?;
        }
        let mut cfg = Map::new();
        if let Some(r) = &routes {
            cfg.insert("routes".into(), serde_json::to_value(r).unwrap_or(Value::Null));
        }
        if let Some(g) = &grants {
            cfg.insert("grants".into(), json!(g));
        }
        if let Some(p) = &policy {
            cfg.insert("policy".into(), serde_json::to_value(p).unwrap_or(Value::Null));
        }
        if let Some(r) = self.via_hub(env, "create", json!({"config": cfg, "signer": signer})).await? {
            return record_of(&r);
        }
        let strict = self.rule(env).await?.is_some();
        if strict {
            self.require_guard(env).await?;
        }
        // Quality checks default to strict for strict environments and for anything named like production.
        let strict_checks = strict || env == "prod" || env == "production";
        let config = EnvConfig {
            routes: routes.unwrap_or_default(),
            grants: grants.unwrap_or_default(),
            policy: policy.unwrap_or_else(|| if strict_checks { Policy::strict() } else { Policy::relaxed() }),
            extra: Map::new(),
        };
        for g in &config.grants {
            check_grant(g)?;
        }
        Self::sandbox_check(env, &config.grants)?;
        if self.store().get(&format!("refs/env/{env}")).await.map_err(store_err)?.is_some() {
            return Err(err("exists", format!("environment {env} already exists")));
        }
        let rec = EnvRecord {
            v: 2,
            env: env.into(),
            seq: 0,
            ns: None,
            entries: Entries::new(),
            config,
            history: vec![],
            entry_history: None,
            approval_history: None,
            approvals: None,
            evidence: None,
            prev: None,
            route_settings: None,
            route_settings_history: None,
            rolled_back: vec![],
            jobs: None,
            signer: signer.into(),
            key_id: None,
            sig: Value::Null,
            hub: None,
            extra: Map::new(),
        };
        self.write(rec, None).await
    }

    /// Change routes, grants or policy. Route changes are staged until the next promote. One that
    /// changes nothing writes nothing, as a new record ends the approvals given until then.
    pub async fn configure(
        &mut self,
        env: &str,
        routes: Option<Entries>,
        grants: Option<Vec<String>>,
        policy: Option<Policy>,
        signer: &str,
        responsible: Option<&str>,
    ) -> Result<EnvRecord> {
        if let Some(r) = &routes {
            check_schedules(r)?;
        }
        let mut change = Map::new();
        if let Some(r) = &routes {
            change.insert("routes".into(), serde_json::to_value(r).unwrap_or(Value::Null));
        }
        if let Some(g) = &grants {
            change.insert("grants".into(), json!(g));
        }
        if let Some(p) = &policy {
            change.insert("policy".into(), serde_json::to_value(p).unwrap_or(Value::Null));
        }
        if let Some(r) = self.via_hub(env, "configure", json!({"change": change, "signer": signer})).await? {
            return record_of(&r);
        }
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let mut config = cur.config.clone();
        if let Some(r) = routes {
            config.routes = r;
        }
        if let Some(g) = grants {
            config.grants = g;
        }
        if let Some(p) = policy {
            config.policy = p;
        }
        for g in &config.grants {
            check_grant(g)?;
        }
        Self::sandbox_check(env, &config.grants)?;
        if same_config(&config, &cur.config) {
            return Ok(cur);
        }
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.config = config.clone();
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        let evidence = config_evidence(&cur, &config);
        Ok(self.commit(&cur, &etag, next, evidence, signer, "configure", responsible).await?.record)
    }

    /// Set or remove (null) config keys beyond routes, grants and policy: `secrets`,
    /// `secretsKey` and `settings`. Each change is a new signed record, and on a strict
    /// environment it waits for humans like any other change (the approval binds the new
    /// values' hash). Secret values are sealed before they get here: these keys hold only the
    /// hashes of sealed objects and where each may go.
    pub async fn set_config(&mut self, env: &str, set: Map<String, Value>, signer: &str, responsible: Option<&str>) -> Result<EnvRecord> {
        check_config_extra(&set)?;
        if let Some(r) = self.via_hub(env, "configure", json!({"change": {"extra": set}, "signer": signer})).await? {
            return record_of(&r);
        }
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let mut config = cur.config.clone();
        for (k, v) in set {
            if v.is_null() {
                config.extra.remove(&k);
            } else {
                let v = if k == "secrets" { crate::secrets::brought_by(v, &cur, signer) } else { v };
                config.extra.insert(k, v);
            }
        }
        if same_config(&config, &cur.config) {
            return Ok(cur);
        }
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.config = config.clone();
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        let evidence = config_evidence(&cur, &config);
        Ok(self.commit(&cur, &etag, next, evidence, signer, "configure", responsible).await?.record)
    }

    /// Carry out a request that people approved, as it was asked for. (A promote or a rollback can
    /// be run again instead; a configure can't always be, because a secret sealed again is a
    /// different ciphertext.)
    pub async fn finish(&mut self, env: &str, id: &str, signer: &str, responsible: Option<&str>) -> Result<EnvRecord> {
        if let Some(r) = self.via_hub(env, "finish", json!({"request": id, "signer": signer})).await? {
            return record_of(&r);
        }
        let req = self.pending(env, id).await?.ok_or_else(|| err("missing", format!("{env} has no request {id}")))?;
        comments::refuse_over(self.store().as_ref(), &About::promotion(env, id)).await?;
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        if !record_hash_is(&req.prev, &cur) {
            return Err(comments::outdated(self.store().as_ref(), &About::promotion(env, id)).await);
        }
        match (req.kind.as_str(), &req.ns) {
            ("configure", _) => {}
            ("promote", Some(ns)) => {
                let (grant, responsible) = (grants_asked(&cur, &req)?, responsible.map(str::to_string));
                // Whoever asked for it said yes to a table change that can't be taken back.
                let asked = PromoteOptions { one_way: true, grant, responsible, ..Default::default() };
                return Ok(self.promote(env, ns, signer, asked).await?.record);
            }
            ("rollback", Some(ns)) => return self.rollback(env, Some(ns), signer, responsible).await,
            (kind, _) => return Err(err("usage", format!("request {id} is a {kind}: run that command again to finish it"))),
        }
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.config = req.config.clone();
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        let evidence = config_evidence(&cur, &req.config);
        Ok(self.commit(&cur, &etag, next, evidence, signer, "configure", responsible).await?.record)
    }

    /// Route changes configured on an environment that are not live yet.
    pub async fn staged_routes(&mut self, rec: &EnvRecord) -> Result<RouteChanges> {
        let served = match &rec.ns {
            Some(ns) => self.cb.get_ns(ns).await?,
            None => NsMap::new(),
        };
        let mut out = RouteChanges::default();
        for (route, name) in &rec.config.routes {
            match rec.entries.get(route) {
                None => out.added.push(route.clone()),
                Some(h) if served.get(name) != Some(h) => out.changed.push(route.clone()),
                _ => {}
            }
        }
        // A router's routes are known only once promote evaluates it: while one is configured,
        // the routes it gave last time are not staged removals.
        let routed = rec.config.routes.contains_key(shadow_runtime::router::ROUTER);
        for route in rec.entries.keys() {
            if !rec.config.routes.contains_key(route) && !(routed && route != shadow_runtime::router::ROUTER) {
                out.removed.push(route.clone());
            }
        }
        Ok(out)
    }

    async fn resolve_entries(&mut self, env: &str, ns: &NsMap, routes: &Entries) -> Result<Entries> {
        let mut out = Entries::new();
        for (route, name) in routes {
            let Some(h) = ns.get(name) else { return Err(self.no_function(env, ns, route, name)) };
            let d = self.cb.get_def(h).await?;
            let what = match &*d {
                Def::Fn(t) => {
                    self.entry_problem(ns, route, name, t, &|_| false)?;
                    out.insert(route.clone(), h.clone());
                    continue;
                }
                Def::Test(_) => "test",
                Def::Type(_) => "type",
                Def::Table(_) => "table",
                Def::Lib(_) => "library",
            };
            let mut detail = Map::new();
            detail.insert("route".into(), json!(route));
            detail.insert("name".into(), json!(name));
            let help = match what {
                "test" => vec![Help::msg(format!("write a function with what '{name}' does, and route to it: its signature says what it performs"))],
                _ => vec![],
            };
            let parts = DiagParts { id: Some(if what == "test" { "S0408" } else { "S0307" }.into()), help: Some(help), ..Default::default() };
            let message = format!("route {route} points at '{name}', which is a {what}; routes need a function");
            return Err(Box::new(ShadowError::new("config", message, None, detail, parts)));
        }
        Ok(out)
    }

    /// That a version doesn't have the function that a route, a schedule or the router is
    /// configured with, and the command for another one that it may be, or for doing without.
    fn no_function(&self, env: &str, ns: &NsMap, route: &str, name: &str) -> Box<ShadowError> {
        let router = route == shadow_runtime::router::ROUTER;
        let fits = |h: &str| matches!(self.cb.try_def(h).as_deref(), Some(Def::Fn(t)) if !router || gives_routes(t));
        let all: Vec<String> = ns.iter().filter(|(_, h)| fits(h)).map(|(n, _)| n.clone()).collect();
        let only = if router && all.len() == 1 { all.first() } else { None };
        let near = close_matches(name, &all).first().or(only).cloned();
        let says = match router {
            true => format!("{env} takes its routes from `{name}`, which this version doesn't have"),
            false => format!("{} of {env} runs `{name}`, which this version doesn't have", called(route)),
        };
        let (runs, without) = match split_key(route) {
            _ if router => ("--router ".into(), "--no-router".into()),
            Some((schedule, when)) => (format!("--schedule \"{schedule}={when}="), format!("--unschedule {schedule}")),
            None => (format!("--route \"{route}="), format!("--unroute \"{route}\"")),
        };
        let end = if router { "" } else { "\"" };
        let help = match near {
            Some(n) => format!("it has `{n}`: `shadow env set {env} {runs}{n}{end}`"),
            None => format!("save a `{name}`, or do without: `shadow env set {env} {without}`"),
        };
        let mut e = err("missing", says);
        e.detail.extend([("route".to_string(), json!(route)), ("name".to_string(), json!(name))]);
        e.help.push(Help::msg(help));
        e
    }

    /// Why a function cannot be an entry point, as an error: generic (environments grant
    /// concrete effects and serve concrete types), or performing a local effect it does not
    /// handle. `known` says which effect parameters it may have: a layer any, since it runs what
    /// it wraps, and a handler or guard those that the guard in front of it settles.
    fn entry_problem(&self, ns: &NsMap, route: &str, name: &str, t: &TermDef, known: &dyn Fn(usize) -> bool) -> Result<()> {
        if let Some(tp) = &t.tparams
            && tp
                .iter()
                .enumerate()
                .any(|(i, p)| (p.eff && !known(i)) || p.bounds.as_ref().is_some_and(|b| !b.is_empty()) || (!p.eff && !msg_only_param(&t.sig, i as u32)))
        {
            let names: Vec<&str> = tp.iter().map(|p| p.n.as_str()).collect();
            let mut detail = Map::new();
            detail.insert("route".into(), json!(route));
            detail.insert("name".into(), json!(name));
            return Err(Box::new(ShadowError::new(
                "config",
                format!("route {route} points at '{name}', which is generic (<{}>); routes need a concrete function", names.join(", ")),
                None,
                detail,
                DiagParts {
                    id: Some("S0313".into()),
                    help: Some(vec![Help::msg(format!("add a non-generic function that calls '{name}' with concrete types, and route to it"))]),
                    ..Default::default()
                },
            )));
        }
        // A local effect is the program's own business: it must be handled before it reaches a route.
        let local: Vec<String> = sig_eff(&t.sig).into_iter().filter(|e| is_local_eff(e)).collect();
        if !local.is_empty() {
            let tparams: Vec<String> = t.tparams.iter().flatten().map(|p| p.n.clone()).collect();
            let names = self.cb.names(ns);
            let shown: Vec<String> = local.iter().map(|e| shadow_lang::print::print_effect(e, &tparams, Some(&names))).collect();
            let mut detail = Map::new();
            detail.insert("route".into(), json!(route));
            detail.insert("name".into(), json!(name));
            detail.insert("effects".into(), json!(shown));
            let first = shown[0].split('<').next().unwrap_or("").to_string();
            return Err(Box::new(ShadowError::new(
                "config",
                format!("route {route} points at '{name}', which performs {} without handling it", shown.join(", ")),
                None,
                detail,
                DiagParts {
                    id: Some("S0404".into()),
                    help: Some(vec![Help::msg(format!(
                        "handle it inside '{name}' (`handle ... with {first} {{ ... }}`, or `catch(fn() => ...)` for Fail), or route to a wrapper that does"
                    ))]),
                    ..Default::default()
                },
            )));
        }
        Ok(())
    }

    /// The routes of the environment's router function (`--router`), added to `entries`. The
    /// function is evaluated here, once, with no effects granted and a fuel budget, and its
    /// value flattened: a route with nothing in front of its handler points at the handler, as
    /// a `--route` would; one behind guards or layers at a definition made for it, whose body
    /// runs the chain and whose effects are the chain's together. Problems with a route are
    /// blocks, as for `--route`; what each route runs goes into the evidence.
    #[allow(clippy::too_many_arguments)]
    async fn expand_router(
        &mut self,
        ns: &NsMap,
        routes: &Entries,
        entries: &mut Entries,
        blocked: &mut Vec<String>,
        impls: &HashMap<String, RespondImpl>,
        responds: &mut Vec<Responds>,
        settings: &mut RouteSettingsMap,
    ) -> Result<Vec<Routed>> {
        use shadow_runtime::router::{ROUTER, check_settings, flatten};
        let (Some(name), Some(h)) = (routes.get(ROUTER).cloned(), entries.get(ROUTER).cloned()) else { return Ok(vec![]) };
        self.cb.preload([h.as_str()]).await?;
        let d = self.cb.get_def(&h).await?;
        let shape_ok = matches!(&*d, Def::Fn(t) if gives_routes(t));
        if !shape_ok {
            blocked.push(format!("the router {name} must be a function that takes nothing, performs no effects and returns a Router, as in `fn {name}(): Router {{ Router.routes([...]) }}`"));
            return Ok(vec![]);
        }
        // A `Router<c>` for any c but Unit has routes waiting for a guard's value nothing passes on.
        if let Def::Fn(t) = &*d
            && let Type::Fn { ret, .. } = &t.sig
            && let Type::Named { args: Some(a), .. } = &**ret
            && let Some(c) = a.first().filter(|c| !matches!(c, Type::Unit))
        {
            let names = self.cb.names(ns);
            let shown = shadow_lang::print::print_type(c, &names, None, &[]);
            blocked.push(format!("the router {name} returns Router<{shown}>: its routes take the {shown} a guard passes on, so put them under Route.with(guard, ...) and return a Router"));
            return Ok(vec![]);
        }
        let defs = FrozenDefs::of(&self.cb);
        let h2 = h.clone();
        let run = in_turn(move || {
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs, RuntimeOptions { handler, granted: Some(std::collections::HashSet::new()), fuel: Some(ROUTER_FUEL) });
            rt.call(&h2, vec![]).map_err(|e| e.message()).and_then(|v| flatten(&v))
        });
        let flat = match run.await {
            Ok(Ok(f)) => f,
            Ok(Err(m)) => {
                blocked.push(format!("the router {name} could not be evaluated: {m}"));
                return Ok(vec![]);
            }
            Err(e) => {
                blocked.push(format!("the router {name} could not be evaluated: it crashed ({e})"));
                return Ok(vec![]);
            }
        };
        if let Err(m) = check_settings(&flat) {
            blocked.push(format!("{name}: {m}"));
            return Ok(vec![]);
        }
        let names = self.cb.names(ns);
        let fn_name = |h: &str| shadow_lang::print::Names::term(&names, h).unwrap_or_else(|| short_hash(h));
        let show = |t: &Type| shadow_lang::print::print_type(t, &names, None, &[]);
        let extract_impls = self.trait_impls(ns, "Extract");
        let base = EnvBase::new(&self.cb, ns);
        let (pending, tables) = Default::default();
        let env = shadow_codebase::Env::with_base(&self.cb, ns, &pending, &tables, &base);
        let mut routed = vec![];
        let mut built: Vec<(String, std::result::Result<String, Def>)> = vec![];
        let mut seen = std::collections::HashSet::new();
        for r in flat {
            let key = r.key.clone();
            if !seen.insert(key.clone()) {
                blocked.push(format!("{name} has two routes for {key}; keep one"));
                continue;
            }
            if entries.contains_key(&key) {
                blocked.push(format!("{key} is both a --route of this environment and a route of {name}; drop one"));
                continue;
            }
            // Every step is a named function, so the evidence can name it and its hash is its own.
            let mut problems = vec![];
            let mut named = |role: &str, v: &RtValue| -> Option<String> {
                match v.bare() {
                    RtValue::Fn(f) if f.dicts.is_none() => Some(f.h.clone()),
                    RtValue::Fn(_) => {
                        problems.push(format!("{key} in {name}: its {role} has trait bounds; a router's functions must be concrete"));
                        None
                    }
                    RtValue::Clo(_) => {
                        problems.push(format!("{key} in {name}: its {role} is a lambda; a router's handlers, guards and layers are named top-level functions, so the evidence can name them"));
                        None
                    }
                    other => {
                        problems.push(format!("{key} in {name}: its {role} is {}, not a named function", shadow_runtime::show_value(other)));
                        None
                    }
                }
            };
            let handler = named("handler", &r.handler);
            // A builtin layer (Layer.sameOrigin(...)) is written back as the call that made it;
            // the functions it takes (a rate limit's key, or its rule and refusal) are named like
            // any other step, and their effects are the route's.
            let chain: Vec<(String, Step)> = r
                .chain
                .iter()
                .map(|(k, f)| match shadow_runtime::router::builtin_layer(f) {
                    Some((b, None)) if k == "layer" => (k.clone(), Step::Builtin { name: b, exprs: None, shown: b.to_string(), uses: vec![] }),
                    Some((b, Some(args))) if k == "layer" => {
                        let mut exprs = vec![];
                        let mut shown = vec![];
                        let mut uses = vec![];
                        for a in &args {
                            match a.bare() {
                                RtValue::Fn(_) | RtValue::Clo(_) => {
                                    let h = named(&format!("{b}'s function"), a).unwrap_or_default();
                                    exprs.push(ref_to(&h));
                                    shown.push(fn_name(&h));
                                    uses.push(h);
                                }
                                other => {
                                    let j = shadow_runtime::value::to_json(other);
                                    shown.push(shown_arg(other));
                                    exprs.push(lit_expr(&j));
                                }
                            }
                        }
                        (k.clone(), Step::Builtin { name: b, exprs: Some(exprs), shown: format!("{b}({})", shown.join(", ")), uses })
                    }
                    _ => (k.clone(), Step::Named(named(k, f))),
                })
                .collect();
            if !problems.is_empty() {
                blocked.extend(problems);
                continue;
            }
            let handler = handler.unwrap_or_default();
            let term = |h: &str| self.cb.try_def(h).and_then(|d| d.as_term().cloned());
            let mut effects: Vec<String> = vec![];
            let mut ctx: Option<Type> = None;
            let mut shown_chain = vec![];
            let mut steps = vec![];
            // Takes one Request, or the guard's value and a Request.
            let takes = |params: &[Type], ctx: &Option<Type>| -> std::result::Result<(), String> {
                match (params, ctx) {
                    ([Type::Request], _) => Ok(()),
                    ([c, Type::Request], Some(want)) if c == want => Ok(()),
                    ([c, Type::Request], Some(want)) => Err(format!("takes {} first, but the guard in front of it passes on {}", show(c), show(want))),
                    ([_, Type::Request], None) => Err("takes a guard's value first, but no guard (Route.with) is in front of it".to_string()),
                    _ => Err(format!(
                        "takes {}; it must take one Request, or a guard's value and then a Request",
                        if params.is_empty() { "nothing".to_string() } else { params.iter().map(show).collect::<Vec<_>>().join(", ") }
                    )),
                }
            };
            for (kind, step) in &chain {
                let h = match step {
                    Step::Named(h) => h.clone().unwrap_or_default(),
                    Step::Builtin { name: b, exprs, shown, uses } => {
                        shown_chain.push(format!("layer {shown}"));
                        if *b == "Layer.rateLimit" || *b == "Layer.rateLimitBy" {
                            effects.push("RateLimit".into());
                        }
                        for u in uses {
                            if let Some(t) = term(u) {
                                self.entry_problem(ns, &key, &fn_name(u), &t, &|_| false)?;
                                if let Type::Fn { eff, .. } = &t.sig {
                                    effects.extend(eff.iter().cloned());
                                }
                            }
                        }
                        let bref = Expr::new(ExprKind::Builtin { name: b.to_string(), d: None });
                        let call = match exprs {
                            Some(args) => Expr::new(ExprKind::Call { f: Box::new(bref), args: args.clone(), using: None, pipe: false }),
                            None => bref,
                        };
                        steps.push(Expr::new(ExprKind::List { items: vec![lit_text(kind), call] }));
                        continue;
                    }
                };
                let fname = fn_name(&h);
                shown_chain.push(format!("{kind} {fname}"));
                let Some(t) = term(&h) else {
                    problems.push(format!("{key} in {name}: its {kind} {fname} is not a function"));
                    continue;
                };
                let (t, known) = after_guard(t, &ctx);
                self.entry_problem(ns, &key, &fname, &t, &|i| kind == "layer" || known.contains(&i))?;
                problems.extend(self.answers_secrets(&env, kind, &h).map(|m| format!("{key} in {name}: {m}")));
                let Type::Fn { params, ret, eff } = &t.sig else { continue };
                effects.extend(eff.iter().filter(|e| !shadow_lang::core::is_eff_param(e)).cloned());
                if kind == "guard" {
                    if let Err(m) = takes(params, &ctx) {
                        problems.push(format!("{key} in {name}: the guard {fname} {m}"));
                    }
                    match &**ret {
                        Type::Named { h: rh, args: Some(a) } if rh == "Result" && a.len() == 2 && shadow_runtime::http::answers(ret) == shadow_runtime::http::Answers::Result => ctx = Some(a[0].clone()),
                        other => problems.push(format!("{key} in {name}: the guard {fname} returns {}; a guard returns Result<c, HttpError> (or Result<c, Response>): Ok(c) lets the request through, Err answers it", show(other))),
                    }
                } else {
                    let ok = matches!(&params[..], [Type::Request, Type::Fn { params: np, ret: nr, .. }] if matches!(&np[..], [Type::Request]) && matches!(**nr, Type::Response))
                        && matches!(**ret, Type::Response);
                    if !ok {
                        problems.push(format!(
                            "{key} in {name}: the layer {fname} has type {}; a layer is fn(Request, fn(Request) -> Response / {{e}}) -> Response / {{e, ...}}",
                            show(&t.sig)
                        ));
                    }
                }
                steps.push(shadow_core::ast::Expr::new(ExprKind::List { items: vec![lit_text(kind), ref_to(&h)] }));
            }
            let hname = fn_name(&handler);
            let Some(t) = term(&handler) else {
                blocked.push(format!("{key} in {name}: its handler {hname} is not a function"));
                continue;
            };
            let (t, known) = after_guard(t, &ctx);
            self.entry_problem(ns, &key, &hname, &t, &|i| known.contains(&i))?;
            // A route with nothing in front of its handler gets its impls later, as a --route does.
            let mut resp: Vec<Answer> = vec![];
            let mut extract: Vec<Expr> = vec![];
            let mut reads: Vec<String> = vec![];
            // A handler that takes anything but one Request is served through Router.serve,
            // which fills its parameters: the guard's value, then each extractor.
            let plain = matches!(&t.sig, Type::Fn { params, .. } if matches!(&params[..], [Type::Request]));
            let classic = matches!(&t.sig, Type::Fn { params, .. } if matches!(&params[..], [Type::Request]) || (matches!(&params[..], [_, Type::Request]) && ctx.is_some()));
            if let Type::Fn { params, .. } = &t.sig
                && !classic
            {
                let decode = |t: &Type| self.cb.dictionary(ns, &base, "Decode", t, &format!("Body<{}>", show(t)));
                match self.extractors(&key, params, &ctx, &extract_impls, &decode, &show) {
                    Ok((x, r)) => {
                        extract = x;
                        reads = r;
                    }
                    Err(m) => problems.push(format!("{key} in {name}: the handler {hname} {m}")),
                }
            }
            if let Type::Fn { params, ret, eff } = &t.sig {
                if chain.is_empty() && plain {
                    // Served as a --route would be; the checks every entry gets run later. Only
                    // the shape that needs a guard is caught here, with its own message.
                    if let [_, Type::Request] = &params[..] {
                        problems.push(format!("{key} in {name}: the handler {hname} takes a guard's value first, but no guard (Route.with) is in front of it"));
                    }
                } else {
                    if classic && let Err(m) = takes(params, &ctx) {
                        problems.push(format!("{key} in {name}: the handler {hname} {m}"));
                    }
                    problems.extend(self.answers_secrets(&env, "handler", &handler).map(|m| format!("{key} in {name}: {m}")));
                    let found = responders(ret, impls);
                    problems.extend(found.iter().filter(|(_, i)| i.bounded).map(|(_, i)| bounded_impl(&key, &i.name)));
                    if !found.iter().any(|(r, _)| *r == "err") {
                        problems.extend(return_problem(&key, ret, |e| show(e)));
                    }
                    if !found.is_empty() {
                        responds.push(Responds {
                            route: key.clone(),
                            handler: hname.clone(),
                            impls: found.iter().map(|(r, i)| format!("{r} {}", i.name)).collect(),
                        });
                    }
                    let encode = |t: &Type| self.cb.dictionary(ns, &base, "Encode", t, &hname);
                    match answered_through(ret, &found, &encode) {
                        Ok(r) => resp = r,
                        Err(m) => problems.push(format!("{key} in {name}: what the handler {hname} returns can't be answered: {m}")),
                    }
                }
                effects.extend(eff.iter().cloned());
            }
            let named = chain.iter().filter_map(|(_, step)| if let Step::Named(Some(h)) = step { Some(h) } else { None });
            let named: Vec<&String> = named.chain([&handler]).collect();
            problems.extend(self.past_layers(ns, &named).into_iter().map(|m| format!("{key} in {name}: {m}")));
            if !problems.is_empty() {
                blocked.extend(problems);
                continue;
            }
            if !r.settings.is_empty() {
                settings.insert(key.clone(), r.settings.clone());
            }
            routed.push(Routed { route: key.clone(), router: name.clone(), handler: hname, chain: shown_chain, reads, settings: r.settings.describe() });
            built.push((key, if chain.is_empty() && plain { Ok(handler) } else { Err(chain_def(steps, &handler, dedup_sorted(effects), &resp, &extract)) }));
        }
        // In the router's order: the handler itself, or the definition made for its chain.
        for (key, target) in built {
            let h = match target {
                Ok(h) => h,
                Err(def) => self.cb.put_built(def),
            };
            entries.insert(key, h);
        }
        self.cb.flush().await?;
        Ok(routed)
    }

    /// The layers of a route with a handler of their own around something that runs once the route
    /// has answered, such as the body of a streamed answer: that would go past the handler.
    /// `steps` are the route's layers and guards, outermost first, and its handler.
    fn past_layers(&self, ns: &NsMap, steps: &[&String]) -> Vec<String> {
        let term = |h: &str| self.cb.try_def(h).and_then(|d| d.as_term().cloned());
        let layers: Vec<_> =
            steps.iter().enumerate().filter_map(|(i, h)| Some((i, term(h).filter(|t| t.labels.as_ref().is_some_and(|l| l.under.is_some()))?))).collect();
        if layers.is_empty() {
            return vec![];
        }
        let (pending, tables) = Default::default();
        let env = shadow_codebase::Env::new(&self.cb, ns, &pending, &tables);
        let names = self.cb.names(ns);
        let name = |h: &str| shadow_lang::print::Names::term(&names, h).unwrap_or_else(|| short_hash(h));
        let mut problems = vec![];
        for (i, layer) in &layers {
            let past = steps[i + 1..].iter().find_map(|h| Some((h, shadow_lang::later::past_layer(layer, h, &env)?)));
            if let Some((h, op)) = past {
                problems.push(format!(
                    "{} leaves a function to run once it has answered, which can perform {op}, and the handler of {} in the layer {} has ended by then; put a handler inside that function, and this route outside the layer",
                    name(h),
                    shadow_lang::core::effect_of_op(&op),
                    name(steps[*i])
                ));
            }
        }
        problems
    }

    /// Why a route can't answer with what `h` gives back, its handler, or a guard or layer in front
    /// of that: there is secret data in it. An edit refuses the same where code makes the route. This
    /// is for a `--route`, and for an impl that was changed since.
    fn answers_secrets(&self, env: &shadow_codebase::Env, kind: &str, h: &str) -> Option<String> {
        let d = self.cb.try_def(h)?;
        let t = d.as_term()?;
        let Type::Fn { ret, .. } = &t.sig else { return None };
        let why = if t.labels.as_ref().and_then(|l| l.ret).is_some_and(|l| l > Label::Personal) {
            "its result is labelled @Secret".to_string()
        } else {
            let (what, _) = labels::answered(ret, kind == "guard", env).into_iter().find(|(_, l)| *l > Label::Personal)?;
            let name = what.show(&|h| Some(env.type_name(h))).unwrap_or_default();
            if matches!(what, labels::Source::Impl(_)) { format!("the impl for {name} gives it out") } else { format!("it holds {name}") }
        };
        let name = shadow_lang::print::Names::term(env, h).unwrap_or_else(|| short_hash(h));
        Some(format!(
            "the {kind} {name} answers with secret data: {why}; leave it out, or say why it may leave with asPublic(Response.json(200, value), \"reason\")"
        ))
    }

    /// The dictionaries `Router.serve` fills a handler's parameters with, one per parameter, and
    /// what they read, for the evidence. The first parameter is the guard's value when a guard is
    /// in front of the handler; the others are `Body<T>` (the JSON body, through `Decode`),
    /// `Query<T>`, `Path<T>`, `FormBody<T>` (through `Form`), `Request`, or a type with an
    /// `impl Extract`. `Path<T>` must name only the route's own parameters.
    #[allow(clippy::too_many_arguments)]
    fn extractors(
        &self,
        key: &str,
        params: &[Type],
        ctx: &Option<Type>,
        extract: &HashMap<String, RespondImpl>,
        decode: &dyn Fn(&Type) -> TResult<Expr>,
        show: &dyn Fn(&Type) -> String,
    ) -> std::result::Result<(Vec<Expr>, Vec<String>), String> {
        let mut out = vec![];
        let mut reads = vec![];
        for (i, p) in params.iter().enumerate() {
            if i == 0
                && let Some(c) = ctx
            {
                if p != c {
                    return Err(format!("takes {} first, but the guard in front of it passes on {}", show(p), show(c)));
                }
                out.push(no_dict());
                continue;
            }
            let wrapped = shadow_runtime::router::wrapper(p);
            let inner = match p {
                Type::Named { args: Some(a), .. } if wrapped.is_some() => a[0].clone(),
                _ => Type::Unit,
            };
            match (p, wrapped) {
                (Type::Request, _) => {
                    reads.push("the request".into());
                    out.push(no_dict());
                }
                (_, Some("Body")) => {
                    reads.push(format!("body {}", show(&inner)));
                    out.push(decode(&inner).map_err(|e| format!("reads {}: {}", show(p), e.message()))?);
                }
                (_, Some(w)) => {
                    if w == "Path" {
                        let have = pattern_params(key);
                        let fields: Vec<String> = match &inner {
                            Type::Named { h, .. } => match self.cb.try_def(h).as_deref() {
                                Some(Def::Type(td)) => td.record.iter().flatten().map(|(n, _)| n.clone()).collect(),
                                _ => vec![],
                            },
                            _ => vec![],
                        };
                        let missing: Vec<&String> = fields.iter().filter(|f| !have.contains(f)).collect();
                        if !missing.is_empty() {
                            let names: Vec<String> = missing.iter().map(|m| format!(":{m}")).collect();
                            let has = if have.is_empty() { "none".to_string() } else { have.iter().map(|h| format!(":{h}")).collect::<Vec<_>>().join(", ") };
                            return Err(format!("reads {} from the path, but the route has no {} (it has {has})", show(p), names.join(", ")));
                        }
                    }
                    let what = match w {
                        "Query" => "query",
                        "Path" => "path",
                        _ => "form",
                    };
                    reads.push(format!("{what} {}", show(&inner)));
                    out.push(Expr::new(ExprKind::Derive { trait_: "Form".into(), ty: inner.clone(), d: vec![] }));
                }
                _ => match p {
                    Type::Named { h, .. } if extract.contains_key(h) => {
                        let i = &extract[h];
                        if i.bounded {
                            return Err(format!(
                                "takes {} through {}, which has trait bounds of its own; write an impl for the concrete type",
                                show(p),
                                i.name
                            ));
                        }
                        reads.push(show(p));
                        out.push(ref_to(&i.h));
                    }
                    _ if i == 0 => {
                        return Err(format!(
                            "takes {} first, but no guard (Route.with) is in front of it to pass one on, and {} has no `impl Extract`",
                            show(p),
                            show(p)
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "takes {}, which no extractor fills: use Body<T>, Query<T>, Path<T>, FormBody<T>, Request, or a type with `impl Extract`",
                            show(p)
                        ));
                    }
                },
            }
        }
        Ok((out, reads))
    }

    /// The impls of `Respond` that the code of a namespace goes by, by the hash of the type they
    /// answer for.
    fn respond_impls(&self, ns: &NsMap) -> HashMap<String, RespondImpl> {
        self.trait_impls(ns, "Respond")
    }

    /// The impls of a builtin trait that the code of a namespace goes by, by the hash of their type.
    fn trait_impls(&self, ns: &NsMap, trait_: &str) -> HashMap<String, RespondImpl> {
        let of = |(name, h): (&str, &str)| {
            let t = self.cb.try_def(h).and_then(|d| d.as_term().cloned())?;
            let Some(Type::Named { h: ty, .. }) = impl_head(&t) else { return None };
            let bounded = t.tparams.iter().flatten().any(|p| p.bounds.as_ref().is_some_and(|b| !b.is_empty()));
            Some((ty.clone(), RespondImpl { h: h.to_string(), name: name.to_string(), bounded }))
        };
        self.cb.impls_of(ns, trait_).into_iter().filter_map(of).collect()
    }

    /// Routes with nothing in front of their handler (`--route`s, and a router's plain routes)
    /// whose handler's value is answered through dictionaries, an impl of `Respond` or the
    /// `Encode` of more than plain data: each is served by a definition made for it
    /// (`respond_def`) instead of the handler itself. Other routes point at their handler.
    async fn answer_through_impls(
        &mut self,
        ns: &NsMap,
        entries: &mut Entries,
        blocked: &mut Vec<String>,
        impls: &HashMap<String, RespondImpl>,
        responds: &mut Vec<Responds>,
    ) -> Result<()> {
        let names = self.cb.names(ns);
        let base = EnvBase::new(&self.cb, ns);
        let (pending, tables) = Default::default();
        let env = shadow_codebase::Env::with_base(&self.cb, ns, &pending, &tables, &base);
        let mut made = vec![];
        for (route, h) in entries.iter() {
            if route == shadow_runtime::router::ROUTER {
                continue;
            }
            let Some(t) = self.cb.try_def(h).and_then(|d| d.as_term().cloned()) else { continue };
            // What a handler with type parameters returns is not known, and no route may have one.
            let Type::Fn { ret, .. } = &t.sig else { continue };
            if shadow_runtime::schedule::is_schedule_key(route) {
                let secret = t.labels.as_ref().and_then(|l| l.ret).is_some_and(|l| l > Label::Personal);
                if secret && matches!(&**ret, Type::Named { h, .. } if h == "Result") {
                    blocked.push(format!(
                        "{} runs again after an `Err`, and what it answers is labelled @Secret, so that would show something secret; if anyone may know what is decided there, say so with asPublic(value, \"reason\")",
                        called(route)
                    ));
                }
                continue;
            }
            if t.tparams.is_some() && answers_json(ret).is_some() {
                continue;
            }
            if let Some(m) = self.answers_secrets(&env, "handler", h) {
                blocked.push(format!("{route}: {m}"));
                continue;
            }
            let found = responders(ret, impls);
            if let Some((_, i)) = found.iter().find(|(_, i)| i.bounded) {
                blocked.push(bounded_impl(route, &i.name));
                continue;
            }
            let handler = shadow_lang::print::Names::term(&names, h).unwrap_or_else(|| short_hash(h));
            let resp = match answered_through(ret, &found, &|t| self.cb.dictionary(ns, &base, "Encode", t, &handler)) {
                Ok(r) if r.is_empty() => continue,
                Ok(r) => r,
                Err(m) => {
                    blocked.push(format!("{route}: what {handler} returns can't be answered: {m}"));
                    continue;
                }
            };
            let Some(def) = respond_def(h, &t, &resp) else { continue };
            if !found.is_empty() {
                responds.push(Responds { route: route.clone(), handler, impls: found.iter().map(|(r, i)| format!("{r} {}", i.name)).collect() });
            }
            made.push((route.clone(), def));
        }
        for (route, def) in made {
            let h = self.cb.put_built(def);
            entries.insert(route, h);
        }
        self.cb.flush().await?;
        Ok(())
    }

    // ---------- evidence ----------

    pub async fn run_tests(&mut self, ns: &NsMap) -> Result<Vec<TestResult>> {
        let tests = self.tests(ns).await?;
        tests.run(self.test_budget_ms.map(TestTime::of)).await
    }

    /// Every test, run now. Approvers use this so a cached result someone else wrote never decides what they see.
    pub async fn run_tests_fresh(&mut self, ns: &NsMap) -> Result<Vec<TestResult>> {
        self.cb.load_ns(ns).await?;
        let tests = self.tests_of(ns).into_iter().map(|t| (t, None)).collect();
        self.run_new(tests, self.test_budget_ms.map(TestTime::of)).await
    }

    /// The tests of a namespace with all they need, to run while others use these environments.
    pub async fn tests(&mut self, ns: &NsMap) -> Result<Tests> {
        self.cb.load_ns(ns).await?;
        Ok(Tests { tests: self.tests_of(ns), defs: FrozenDefs::of(&self.cb), store: self.store() })
    }

    /// Every test's result, when each was kept from an earlier run; None when one would have to run.
    pub async fn kept_tests(&mut self, ns: &NsMap) -> Result<Option<Vec<TestResult>>> {
        self.cb.load_ns(ns).await?;
        let tests = self.tests_of(ns);
        Ok(testruns::kept(&*self.store(), tests).await.into_iter().map(|(_, r)| r).collect())
    }

    /// The tests of a namespace, by name.
    pub(crate) fn tests_of(&self, ns: &NsMap) -> Vec<Test> {
        let mut tests: Vec<Test> = ns.iter().filter(|(_, h)| matches!(*self.cb.def(h), Def::Test(_))).map(|(n, h)| (n.clone(), h.clone())).collect();
        tests.sort_by(|a, b| shadow_core::hash::utf16_cmp(&a.0, &b.0).then(shadow_core::hash::utf16_cmp(&a.1, &b.1)));
        tests
    }

    /// The results of these tests: kept ones, and those of the others, which run now.
    pub(crate) async fn results(&mut self, tests: Vec<Test>) -> Result<Vec<TestResult>> {
        let tests = testruns::kept(&*self.store(), tests).await;
        let results = self.run_new(tests, None).await?;
        testruns::keep(&*self.store(), &results).await;
        Ok(results)
    }

    /// Run those of these tests that have no result yet.
    async fn run_new(&mut self, tests: Vec<(Test, Option<TestResult>)>, time: Option<TestTime>) -> Result<Vec<TestResult>> {
        let new: Vec<String> = tests.iter().filter(|(_, kept)| kept.is_none()).map(|((_, h), _)| h.clone()).collect();
        self.cb.preload(new).await?;
        testruns::run_new(&FrozenDefs::of(&self.cb), tests, time).await
    }

    /// One test by hash, using and filling the same cache as run_tests.
    pub async fn run_test(&mut self, name: &str, h: &str) -> Result<TestResult> {
        Ok(self.results(vec![(name.into(), h.into())]).await?.remove(0))
    }

    /// The checks in a branch's doc examples, as (label, test hash): `doc List.take`,
    /// `doc List.take #2` for a second one.
    pub async fn doc_tests(&mut self, map: &shadow_codebase::DocMap) -> Result<Vec<(String, String)>> {
        let mut out = vec![];
        self.cb.preload_docs(map.docs().cloned().collect()).await;
        let docs: Vec<(String, String)> = map
            .names
            .iter()
            .map(|(n, e)| (n.clone(), e.doc.clone()))
            .chain(map.pages.iter().map(|(n, h)| (format!("doc {n}"), h.clone())))
            .chain(map.guides.iter().map(|(n, h)| (format!("guide {n}"), h.clone())))
            .collect();
        for (name, h) in docs {
            let obj = self.cb.get_doc(&h).await?;
            let parts = std::iter::once((name.clone(), &obj.part)).chain(obj.members.iter().map(|(m, p)| (format!("{name}.{m}"), p)));
            for (label, part) in parts {
                let tests: Vec<&String> = part.examples.iter().filter(|e| e.kind == "test").filter_map(|e| e.def.as_ref()).collect();
                for (i, t) in tests.iter().enumerate() {
                    let label = if label.starts_with("doc ") || label.starts_with("guide ") { label.clone() } else { format!("doc {label}") };
                    out.push((if i == 0 { label } else { format!("{label} #{}", i + 1) }, t.to_string()));
                }
            }
        }
        Ok(out)
    }

    /// Run a branch's doc examples that are checks, cached by hash like tests.
    pub async fn run_doc_tests(&mut self, map: &shadow_codebase::DocMap) -> Result<Vec<TestResult>> {
        let tests = self.doc_tests(map).await?;
        self.results(tests).await
    }

    /// The values of doc examples that show one, by the example's stored function: computed
    /// once (pure, with a step budget) and kept in the store by hash.
    pub async fn doc_results(&mut self, hashes: &[String]) -> HashMap<String, std::result::Result<String, String>> {
        let mut out = HashMap::new();
        let keys: Vec<String> = hashes.iter().map(|h| format!("docresults/{h}")).collect();
        let kept = self.cb.store.get_bodies(&keys).await;
        for ((h, key), kept) in hashes.iter().zip(keys).zip(kept) {
            if out.contains_key(h) {
                continue;
            }
            if let Ok(Some(body)) = kept
                && let Ok(v) = nested::from_str::<Value>(&body)
            {
                let r = match (v.get("ok").and_then(Value::as_str), v.get("error").and_then(Value::as_str)) {
                    (Some(t), _) => Ok(t.to_string()),
                    (_, Some(e)) => Err(e.to_string()),
                    _ => continue,
                };
                out.insert(h.clone(), r);
                continue;
            }
            if self.cb.preload([h.as_str()]).await.is_err() || self.cb.storage_closure([h.as_str()]).await.is_err() {
                continue;
            }
            let defs = FrozenDefs::of(&self.cb);
            let hh = h.clone();
            let r = in_turn(move || {
                let handler = Arc::new(TestHandler::new(Some(defs.clone())));
                let rt = Runtime::new(defs, RuntimeOptions { handler, granted: Some(Default::default()), fuel: Some(1_000_000) });
                rt.call(&hh, vec![]).map(|v| shadow_runtime::show_value(&v)).map_err(|e| e.message())
            })
            .await
            .unwrap_or_else(|e| Err(format!("the example crashed: {e}")));
            let body = match &r {
                Ok(t) => json!({ "ok": t }),
                Err(e) => json!({ "error": e }),
            };
            let _ = self.store().put_if_absent(&key, &body.to_string()).await;
            out.insert(h.clone(), r);
        }
        out
    }

    /// The effects a definition performs, as environments grant them.
    pub fn effects_of(&self, h: &str) -> Vec<String> {
        match self.cb.try_def(h).as_deref() {
            Some(Def::Fn(t)) | Some(Def::Test(t)) => dedup_sorted(sig_eff(&t.sig).iter().map(|e| grant_form(&self.cb, e)).collect()),
            _ => vec![],
        }
    }

    /// The version that a branch is at or an environment serves, or one by its hash, the first
    /// digits of that or its name; and the conflicts that the branch holds: what to check or
    /// promote (see `PromoteOptions::held`).
    pub async fn version_of(&mut self, from: &str) -> Result<(String, Vec<Held>)> {
        let ns = match self.cb.ns_hash_of(from).await {
            Err(e) if e.code == "missing" => {
                if let Some((cur, _)) = readable(self.get(from).await)?.flatten()
                    && let Some(ns) = &cur.ns
                {
                    return Ok((ns.clone(), vec![]));
                }
                return Ok((self.meant(from).await?.ok_or(e)?, vec![]));
            }
            ns => ns?,
        };
        let held = if ns == from { vec![] } else { self.cb.held(from).await? };
        Ok((ns, held))
    }

    /// Why conflicts that the promoted branch holds block a version with these entry points.
    async fn held_back(&mut self, held: &[Held], ns: &NsMap, roots: &[String]) -> Result<Vec<String>> {
        let mut out = vec![];
        if held.is_empty() {
            return Ok(out);
        }
        let reached = self.cb.storage_closure(roots.iter()).await?;
        for h in held {
            let who: Vec<String> = h.candidates.iter().map(|c| short_hash(&c.change)).collect();
            let who = who.join(" and ");
            if let Some(what) = self.cb.held_library(h).await? {
                out.push(format!("changes {who} disagree on the library `{}`: {what}", h.name));
                continue;
            }
            let hashes = h.candidates.iter().filter_map(|c| c.hash.as_deref()).chain(ns.get(&h.name).map(String::as_str));
            if hashes.into_iter().any(|x| reached.contains(x.rsplit_once('.').map_or(x, |(k, _)| k))) {
                out.push(format!("`{}` is held as a conflict between changes {who}; edit it to settle on one", h.name));
            }
        }
        Ok(out)
    }

    /// Gather evidence for moving `env` to `ns_hash` without moving anything.
    pub async fn evaluate(&mut self, env: &str, ns_hash: &str, opts: &PromoteOptions) -> Result<(Evidence, Entries, EnvRecord, String)> {
        let ph = crate::timing::Phases::new("evaluate");
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        ph.done("environment record");
        let ns = self.cb.get_ns(ns_hash).await?;
        self.cb.load_ns(&ns).await?;
        let config = self.with_router(&cur, with_grants(&cur, &opts.grant)?, &ns).await?;
        ph.done("load code");
        let EntryPoints { entries, routed, responds, settings: route_settings, mut blocked } = self.entry_points(env, &ns, &config).await?;
        let roots = self.cb.with_named_tables(&ns, entries.values().cloned().collect()).await?;
        ph.done("entries and router");

        let holes = self.cb.reachable_holes(&roots).await?;
        if !holes.is_empty() && config.policy.block_holes {
            blocked.push(format!("{} reachable from entry points", count(holes.len(), "hole")));
        }
        blocked.extend(self.held_back(&opts.held, &ns, &roots).await?);
        ph.done("holes");
        let tests = match opts.fresh {
            // Whoever writes it sees it first, and then how its tests do.
            _ if opts.draft.is_some() => vec![],
            true => self.run_tests_fresh(&ns).await?,
            false => self.run_tests(&ns).await?,
        };
        // Static recipes: made here, before the swap, so no visitor waits for one.
        let (outputs, recipe_problems) = self.static_outputs(&roots, &cur).await?;
        // What runs a recipe knows code by its hash.
        let named = |word: &str| match ns.iter().find(|(_, h)| h.as_str() == word) {
            Some((name, _)) => name.to_string(),
            None if word.starts_with("sh2_") => short_hash(word).to_string(),
            None => word.to_string(),
        };
        blocked.extend(recipe_problems.iter().map(|p| p.split(' ').map(named).collect::<Vec<_>>().join(" ")));
        ph.done("static recipes");
        ph.done("tests");
        if config.policy.require_tests {
            let failing: Vec<&str> = tests.iter().filter(|t| t.fails()).map(|t| t.name.as_str()).collect();
            if !failing.is_empty() {
                blocked.push(format!("failing tests: {}", failing.join(", ")));
            }
            blocked.extend(no_time(&tests).map(|late| match opts.fresh {
                true => late,
                false => format!("{late}: try again, and only those will"),
            }));
        }
        for (route, h) in &entries {
            let d = self.cb.get_def(h).await?;
            let problem = match &*d {
                Def::Fn(t) | Def::Test(t) => route_signature_problem(route, &sig_params(&t.sig)).or_else(|| match &t.sig {
                    Type::Fn { ret, .. } if !shadow_runtime::schedule::is_schedule_key(route) => return_problem(route, ret, |e| match e {
                        Type::Named { h, .. } => self.type_names(&ns).get(h).cloned().unwrap_or_else(|| h.clone()),
                        other => type_tag_of(other),
                    }),
                    _ => None,
                }),
                other => Some(format!("{route} points at a {}, not a function", def_kind(other))),
            };
            blocked.extend(problem);
        }
        let routes: Vec<&String> = entries.keys().collect();
        for (a, b) in ambiguous_routes(&routes) {
            blocked.push(format!("{a} and {b} match the same requests; drop one, or give one a literal path segment"));
        }

        let old_entries = cur.entries.clone();
        if !old_entries.is_empty() {
            self.cb.preload(old_entries.values()).await?;
        }
        // Code that only waiting jobs run is looked at like an entry point's.
        let jobs = jobs::next(&mut self.cb, &cur, None, (&ns, &entries)).await?;
        let (does, did) = (jobs::with(&entries, &jobs.is), jobs::with(&old_entries, &jobs.was));
        ph.done("waiting jobs");
        let table_names = TableNames::new(&self.cb, &ns);
        let mut ungranted = vec![];
        let mut effect_delta = vec![];
        for (route, h) in entries.iter().filter(|(r, _)| *r != shadow_runtime::router::ROUTER) {
            let after = self.effects_of(h);
            let before = old_entries.get(route).map(|o| self.effects_of(o)).unwrap_or_default();
            // A route may always read its own request (Receive); nothing else has one to read.
            let schedule = shadow_runtime::schedule::is_schedule_key(route);
            let receives = shadow_runtime::receive::receives(&after);
            if receives && schedule {
                blocked.push(format!("{route} reads a request's body (Receive), but a schedule runs with no request"));
            }
            if let Err(m) = shadow_runtime::router::check_limit(route, &route_settings.get(route).cloned().unwrap_or_default(), receives) {
                blocked.push(m);
            }
            let lacks = not_granted(&config.grants, &after);
            if !lacks.is_empty() {
                let named: Vec<String> = lacks.iter().map(|e| table_names.grant(e)).collect();
                blocked.push(format!("{} needs {}, which {env} does not grant", called(route), named.join(", ")));
                ungranted.extend(lacks);
            }
            // No request waits on a transform: only jobs, schedules and other recipes wait.
            // (A route that queues a job takes on the job's effects, so a route that also performs
            // Jobs may only be queueing the wait; the server refuses Derive in requests either way.)
            let waits = after.iter().any(|e| e == "Derive" || e.starts_with("Derive<"));
            let queues = after.iter().any(|e| e == "Jobs" || e.starts_with("Jobs<"));
            if !schedule && waits && !queues {
                blocked.push(format!(
                    "{route} waits on a recipe (Derive); a request never waits on a transform, so link the recipe in markup or wait on it in a job"
                ));
            }
            effect_delta.push(EffectDelta::between(route, before, after));
        }
        for (key, h) in &jobs.is {
            let after = self.effects_of(h);
            let before = jobs.was.get(key).map(|o| self.effects_of(o)).unwrap_or_default();
            effect_delta.push(EffectDelta::between(key, before, after));
        }
        let irreversible = uniq(effect_delta.iter().flat_map(|d| d.after.clone()).filter(|e| !reversible(e)));
        ph.done("signatures and effects");

        // Every row this environment holds must stay readable by what will be served.
        let now = match &cur.ns {
            Some(h) => self.cb.get_ns(h).await?,
            None => NsMap::new(),
        };
        let before_roots = self.cb.with_named_tables(&now, old_entries.values().cloned().collect()).await?;
        let type_names = self.type_names(&ns);
        let store = self.store();
        let named = |h: &str| ns.iter().find(|(_, x)| *x == h).map(|(n, _)| n.clone());
        let name_of = |h: &str| type_names.get(h).cloned().or_else(|| named(h));
        let kind = opts.draft.as_ref().map_or(CheckKind::Promote, CheckKind::Draft);
        let found = check_tables(&mut self.cb, &*store, env, &before_roots, &roots, kind, opts.one_way, &name_of, &table_names).await?;
        blocked.extend(found.blocked);
        let left = self.left_tables(cur.ns.as_deref(), found.left).await?;
        ph.done("tables");

        // Queued jobs run what their function's name is in the version served when they run.
        let (stuck, lacks) = self.check_queued_jobs(env, &jobs, &config.grants, &table_names, opts).await?;
        blocked.extend(stuck);
        ungranted.extend(lacks);
        ph.done("queued jobs");

        // Routes that change which code is reachable from outside.
        let staged = self.staged_routes(&cur).await?;
        let mut route_changes = RouteChanges::default();
        for route in entries.keys() {
            if !old_entries.contains_key(route) {
                route_changes.added.push(route.clone());
            } else if staged.changed.contains(route) {
                route_changes.changed.push(route.clone());
            }
        }
        for route in old_entries.keys() {
            if !entries.contains_key(route) {
                route_changes.removed.push(route.clone());
            }
        }
        let libraries = library_changes(&mut self.cb, (cur.ns.as_deref(), &did), (Some(ns_hash), &does)).await?;
        ph.done("routes and libraries");
        let roots: Vec<String> = does.values().cloned().collect();
        let inside = self.let_inside(cur.ns.as_deref(), &ns, &roots).await?;
        ph.done("opaque types");
        let uses = data::changes(&mut self.cb, (&now, &did), (&ns, &does)).await?;
        let lowered = data::lowered(&mut self.cb, (&now, &did), (&ns, &does)).await?;
        ph.done("data");

        let mut evidence = Evidence::new(env, cur.ns.clone(), ns_hash.to_string(), "promote", Some(entries.clone()));
        evidence.data = data::told(&self.cb, &now, &ns, &uses);
        evidence.lowered = lowered;
        evidence.tests = tests;
        evidence.effect_delta = effect_delta;
        evidence.irreversible = irreversible;
        evidence.holes = holes.into_iter().map(|(hash, name)| Hole { hash, name }).collect();
        evidence.blocked = blocked;
        evidence.ungranted = as_grants(ungranted);
        if config.grants != cur.config.grants {
            evidence.grants = Some(GrantChange::between(&cur.config.grants, &config.grants));
        }
        if !route_changes.is_empty() {
            evidence.routes = Some(route_changes);
        }
        let other = |(key, h): &(&String, &String)| old_entries.get(*key).is_some_and(|was| was != *h) && *key != shadow_runtime::router::ROUTER;
        evidence.changed_code = entries.iter().filter(other).map(|(key, _)| key.clone()).collect();
        if !found.tables.is_empty() {
            evidence.tables = Some(found.tables.iter().map(|t| serde_json::to_value(t).unwrap_or(Value::Null)).collect());
        }
        evidence.left = left;
        evidence.inside = inside;
        if !libraries.is_empty() {
            evidence.libraries = Some(libraries);
        }
        if !outputs.is_empty() {
            evidence.outputs = Some(outputs);
        }
        if !routed.is_empty() {
            evidence.routed = Some(routed);
        }
        if !responds.is_empty() {
            evidence.responds = Some(responds);
        }
        if !route_settings.is_empty() {
            evidence.route_settings = Some(route_settings);
        }
        evidence.settings_change = settings::changes((&old_entries, cur.route_settings.as_ref()), (&entries, evidence.route_settings.as_ref()));
        if let Some(rule) = self.rule(env).await? {
            // Whoever approves the first version approves with it what its environment was given before.
            if cur.ns.is_none() {
                evidence.grants = (!config.grants.is_empty()).then(|| GrantChange::between(&[], &config.grants));
                evidence.config_change = ConfigChange::between(&Map::new(), &config.extra);
            }
            let trust = self.trust().await?.ok_or_else(|| err("internal", "no trust log"))?;
            let mut history = cur.history.clone();
            history.extend(cur.ns.clone());
            let next = NextView { ns: Some(ns_hash), entries: &entries, config: &config, history: &history, settings: evidence.route_settings.as_ref() };
            let need = approval_needed_for(&mut self.cb, &trust, &rule, &cur, &next).await?;
            evidence.unconfirmed = need.unconfirmed;
            if need.needed {
                evidence.approval = Some(ApprovalNeed { needed: true, min: need.min, not_initiator: need.not_initiator, reasons: need.reasons });
            }
        }
        ph.done("approval rule");
        ph.total();
        Ok((evidence, entries, cur, etag))
    }

    /// A version's entry points, as `config` routes them.
    async fn entry_points(&mut self, env: &str, ns: &NsMap, config: &EnvConfig) -> Result<EntryPoints> {
        check_schedules(&config.routes)?;
        let mut entries = self.resolve_entries(env, ns, &config.routes).await?;
        let mut blocked = vec![];
        blocked.extend(mixed_hash_versions(ns, &self.cb));
        let impls = self.respond_impls(ns);
        let mut responds = vec![];
        let mut settings = RouteSettingsMap::new();
        let routed = self.expand_router(ns, &config.routes, &mut entries, &mut blocked, &impls, &mut responds, &mut settings).await?;
        self.answer_through_impls(ns, &mut entries, &mut blocked, &impls, &mut responds).await?;
        Ok(EntryPoints { entries, routed, responds, settings, blocked })
    }

    /// The grants a version needs that `env` doesn't have, worked out without running anything: a
    /// promote of it is refused unless it brings them along (`PromoteOptions::grant`).
    pub async fn ungranted(&mut self, env: &str, ns_hash: &str) -> Result<Vec<String>> {
        let Some((cur, _)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let ns = self.cb.get_ns(ns_hash).await?;
        self.cb.load_ns(&ns).await?;
        let to = self.entry_points(env, &ns, &cur.config).await?;
        self.cb.preload(to.entries.values()).await?;
        let serves = to.entries.iter().filter(|(route, _)| *route != shadow_runtime::router::ROUTER);
        Ok(as_grants(serves.flat_map(|(_, h)| not_granted(&cur.config.grants, &self.effects_of(h))).collect()))
    }

    /// Jobs waiting in `env`'s queue must still find their function, taking the same argument, in
    /// the version about to be served, and may do all that it does there. Why some don't, and what
    /// they would have to be granted.
    async fn check_queued_jobs(
        &mut self,
        env: &str,
        next: &jobs::Next,
        grants: &[String],
        tables: &TableNames,
        opts: &PromoteOptions,
    ) -> Result<(Vec<String>, Vec<String>)> {
        let store = self.store();
        let pending = shadow_runtime::background::pending(&*store, env).await.map_err(store_err)?;
        let mut waiting: IndexMap<&(Vec<String>, Runs), usize> = IndexMap::new();
        for job in pending.iter().filter_map(|p| next.jobs.get(&p.entry.f)) {
            *waiting.entry(job).or_insert(0) += 1;
        }
        let mut out = vec![];
        let mut ungranted = vec![];
        for ((names, runs), n) in waiting {
            if opts.drop_pending.iter().any(|d| names.contains(d) || d == "*") {
                continue;
            }
            let name = &names[0];
            let jobs = format!("{n} queued job{} call{} {name}", if n == 1 { "" } else { "s" }, if n == 1 { "s" } else { "" });
            let fix = format!(
                "let {} finish first, or drop {} (`shadow jobs drop {env} {name}`, or promote with --drop-pending {name})",
                if n == 1 { "it" } else { "them" },
                if n == 1 { "it" } else { "them" }
            );
            match runs {
                Runs::Nothing => out.push(format!("{jobs}, which this version does not have: {fix}")),
                Runs::TakesOther => out.push(format!("{jobs}, whose argument type this version changes: {fix}")),
                // It can't tell which of them it is, and runs the code it was queued with.
                Runs::Unclear => {}
                Runs::This(h) => {
                    self.cb.get_def(h).await?;
                    let lacks = not_granted(grants, &self.effects_of(h));
                    if !lacks.is_empty() {
                        let needs: Vec<String> = lacks.iter().map(|e| tables.grant(e)).collect();
                        out.push(format!("{jobs}, which needs {} in this version, and {env} does not grant that: grant it, {fix}", needs.join(", ")));
                        ungranted.extend(lacks);
                    }
                }
            }
        }
        Ok((out, ungranted))
    }

    /// Hash -> name for every type in a namespace, with replaced versions as "an earlier X".
    fn type_names(&self, ns: &NsMap) -> HashMap<String, String> {
        let names = self.cb.names(ns);
        let mut out = HashMap::new();
        for d in self.cb.defs_snapshot().keys() {
            if let Some(n) = names.type_(d) {
                out.insert(d.clone(), if ns.get(&n) == Some(d) { n } else { format!("an earlier {n}") });
            }
        }
        // The rows of a library's private tables: their types have no name here.
        for (alias, pin) in shadow_codebase::libs_of(ns, &self.cb) {
            for h in pin.tables.iter().flatten().map(|(_, h)| h) {
                if let Some(Def::Table(t)) = self.cb.try_def(h).as_deref()
                    && let Type::Named { h, .. } = &t.row
                    && let Some(Def::Type(row)) = self.cb.try_def(h).as_deref()
                    && ns.get(out.get(h).map_or("", String::as_str)) != Some(h)
                {
                    out.insert(h.clone(), format!("{alias}.{}", plain_name(&row.name)));
                }
            }
        }
        out
    }

    /// Promote: gather evidence, then one signed compare-and-swap of the environment pointer.
    /// On a strict environment this either completes with approvals already given for exactly
    /// this change, or stops with a pending request (error code "pending").
    pub async fn promote(&mut self, env: &str, ns_hash: &str, signer: &str, opts: PromoteOptions) -> Result<Promoted> {
        let mut body = json!({"ns": ns_hash, "signer": signer});
        if opts.fresh {
            body["fresh"] = json!(true);
        }
        if opts.one_way {
            body["oneWay"] = json!(true);
        }
        if let Some(r) = &opts.responsible {
            body["responsible"] = json!(r);
        }
        if !opts.drop_pending.is_empty() {
            body["dropPending"] = json!(opts.drop_pending);
        }
        if !opts.grant.is_empty() {
            body["grant"] = json!(opts.grant);
        }
        if !opts.held.is_empty() {
            body["held"] = json!(opts.held);
        }
        if let Some(r) = self.via_hub(env, "promote", body).await? {
            return promoted_of(&r);
        }
        let (evidence, entries, cur, etag) = self.evaluate(env, ns_hash, &opts).await?;
        let ph = crate::timing::Phases::new("promote");
        let evidence_hash = evidence.hash();
        let settings = evidence.route_settings.clone();
        let differs = cur.ns.as_deref() != Some(ns_hash) || !same_json(&cur.entries, &entries) || !same_json(&cur.route_settings, &settings);
        if !differs && !opts.fresh && evidence.blocked.is_empty() && evidence.grants.is_none() && self.has_what_it_makes(&cur, &evidence).await? {
            return Ok(Promoted { record: cur, evidence, evidence_hash });
        }
        self.put_evidence(&evidence_hash, &evidence).await?;
        ph.done("evidence written");
        if !evidence.blocked.is_empty() {
            let mut detail = Map::new();
            detail.insert("evidence".into(), json!(evidence_hash));
            detail.insert("blocked".into(), json!(evidence.blocked));
            if !evidence.ungranted.is_empty() {
                detail.insert("ungranted".into(), json!(evidence.ungranted));
            }
            return Err(Box::new(ShadowError::new(
                "blocked",
                format!("promotion of {} to {env} blocked:\n  - {}", short_hash(ns_hash), evidence.blocked.join("\n  - ")),
                None,
                detail,
                DiagParts::default(),
            )));
        }
        let changed = cur.ns.is_some() && differs;
        let eh = align_history(cur.history.len(), cur.entry_history.as_ref());
        let ah = align_history(cur.history.len(), cur.approval_history.as_ref());
        // Settings history is kept once any version has had settings, so rollback restores them.
        let keep_sh = cur.route_settings_history.is_some() || cur.route_settings.is_some() || settings.is_some();
        let sh = align_history(cur.history.len(), cur.route_settings_history.as_ref());
        let (history, entry_history, approval_history, settings_history) = if changed {
            let mut h = cur.history.clone();
            h.push(cur.ns.clone().unwrap_or_default());
            let mut e = eh;
            e.push(Some(cur.entries.clone()));
            let mut a = ah;
            a.push(cur.approvals.clone());
            let mut s = sh;
            s.push(cur.route_settings.clone());
            (last10(h), last10(e), last10(a), last10(s))
        } else {
            (cur.history.clone(), eh, ah, sh)
        };
        let ns = self.cb.get_ns(ns_hash).await?;
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.ns = Some(ns_hash.to_string());
        next.config = self.with_router(&cur, next.config, &ns).await?;
        next.jobs = jobs::next(&mut self.cb, &cur, None, (&ns, &entries)).await?.for_record(&history);
        next.entries = entries;
        if let Some(g) = &evidence.grants {
            next.config.grants = g.after.clone();
        }
        next.history = history;
        next.entry_history = Some(entry_history);
        next.approval_history = Some(approval_history);
        next.route_settings = settings;
        next.route_settings_history = if keep_sh { Some(settings_history) } else { None };
        next.rolled_back = left_versions(&cur.rolled_back, &[], ns_hash);
        next.evidence = Some(evidence_hash);
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        let r = self.commit(&cur, &etag, next, evidence, signer, "promote", opts.responsible.as_deref()).await;
        ph.done("record written");
        ph.total();
        r
    }

    /// Whether the evidence that `rec` names has what a promote leaves in there for servers, as `e`
    /// has it: what answers each route, and the outputs of recipes. That of an older build can lack some.
    async fn has_what_it_makes(&self, rec: &EnvRecord, e: &Evidence) -> Result<bool> {
        let Some(h) = &rec.evidence else { return Ok(false) };
        let Some((had, _)) = get_json::<Evidence>(&self.cb, &format!("evidence/{h}")).await? else { return Ok(false) };
        Ok(same_json(&(&had.routed, &had.responds, &had.outputs), &(&e.routed, &e.responds, &e.outputs)))
    }

    /// The outputs of the recipes a version's pages link with inputs fixed in the code, made now
    /// on this machine: every pure definition that takes nothing and can give a page or a recipe
    /// is run, the recipes it links are made (or taken from the version served now), and their
    /// files are kept by hash under `cache/outputs/`. So are the scripts of all islands. One that fails blocks the promote.
    async fn static_outputs(&mut self, roots: &[String], cur: &EnvRecord) -> Result<(Vec<Value>, Vec<String>)> {
        fn gives_page(t: &Type) -> bool {
            match t {
                Type::Response => true,
                Type::Named { h, args } => h == "Html" || h == "Derived" || args.iter().flatten().any(gives_page),
                Type::List { a } | Type::Option { a } => gives_page(a),
                _ => false,
            }
        }
        let reached = self.cb.storage_closure(roots.iter()).await?;
        let defs = FrozenDefs::of(&self.cb);
        let mut cands: Vec<String> = defs
            .0
            .iter()
            .filter(|(h, d)| {
                reached.contains(h.as_str())
                    && matches!(&***d, Def::Fn(t) if matches!(&t.sig, Type::Fn { params, ret, eff } if params.is_empty() && eff.is_empty() && gives_page(ret)))
            })
            .map(|(h, _)| h.clone())
            .collect();
        cands.sort();
        // The scripts of islands are made from the code alone, whatever page they are on.
        let ours = |h: &str| reached.contains(h.split('.').next().unwrap_or(h));
        let mut islands: Vec<_> = defs.0.iter().filter(|(h, _)| ours(h)).flat_map(|(h, d)| shadow_runtime::island::recipes_in(h, d)).collect();
        islands.sort_by(|a, b| a.key.cmp(&b.key));
        if cands.is_empty() && islands.is_empty() {
            return Ok((vec![], vec![]));
        }
        // What the version served now already made: kept, not made again.
        let mut before = HashMap::new();
        if let Some(eh) = &cur.evidence
            && let Ok(Some(o)) = self.store().get(&format!("evidence/{eh}")).await
            && let Ok(e) = nested::from_str::<Evidence>(&o.body)
        {
            for x in e.outputs.unwrap_or_default() {
                if let (Some(k), Some(v)) = (x["key"].as_str(), x.get("value")) {
                    before.insert(k.to_string(), v.clone());
                }
            }
        }
        let handler = Arc::new(shadow_runtime::handlers::StaticHandler::new(self.store(), before));
        let mut turns = Turns::default();
        let mut linked: Vec<_> = islands.into_iter().map(Arc::new).collect();
        for h in cands.into_iter().take(MAX_STATIC_PAGES) {
            let (defs, handler) = (defs.clone(), handler.clone());
            // Pages are pure: run with nothing granted, and keep the recipes they link.
            let links = turns.run(move || {
                let rt = Runtime::new(defs, RuntimeOptions { handler, granted: Some(HashSet::new()), fuel: Some(1_000_000) });
                let itself = if let Ok(RtValue::Derived(d)) = rt.call(&h, vec![]) { Some(d) } else { None };
                itself.into_iter().chain(rt.take_linked()).collect::<Vec<_>>()
            });
            linked.extend(links.await.map_err(|e| err("internal", e))?);
        }
        let mut seen = HashSet::new();
        let mut outputs = vec![];
        let mut problems = vec![];
        for d in linked.into_iter().filter(|d| seen.insert(d.key.clone())).take(MAX_STATIC_RECIPES) {
            let (defs, handler, recipe) = (defs.clone(), handler.clone(), d.clone());
            let made = turns.run(move || {
                let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: None });
                rt.realize(&recipe).map(|v| shadow_runtime::value::to_json(&v))
            });
            match made.await.map_err(|e| err("internal", e))? {
                Ok(v) => outputs.push(json!({ "key": d.hex(), "value": v })),
                Err(e) if d.work == shadow_runtime::island::WORK => problems.push(format!("an island: {}", e.text)),
                Err(e) => problems.push(format!("recipe {} ({}) failed: {}", short_hash(&d.key), short_hash(&d.work), e.text)),
            }
        }
        Ok((outputs, problems))
    }

    pub(crate) async fn put_evidence(&self, h: &str, e: &Evidence) -> Result<()> {
        let body = serde_json::to_string(e).map_err(|x| err("internal", x.to_string()))?;
        self.store().put_if_absent(&format!("evidence/{h}"), &body).await.map_err(store_err)?;
        Ok(())
    }

    pub(crate) async fn put_pending(&self, r: &PendingRequest) -> Result<()> {
        let body = serde_json::to_string(r).map_err(|e| err("internal", e.to_string()))?;
        self.store().put_if_absent(&format!("pending/{}/{}", r.env, r.id), &body).await.map_err(store_err)?;
        Ok(())
    }

    /// Write `next`, or, if the trust log says this change needs humans, use the approvals
    /// given for it or open a pending request.
    #[allow(clippy::too_many_arguments)]
    async fn commit(
        &mut self,
        cur: &EnvRecord,
        etag: &str,
        mut next: EnvRecord,
        mut evidence: Evidence,
        signer: &str,
        kind: &str,
        responsible: Option<&str>,
    ) -> Result<Promoted> {
        let env = cur.env.clone();
        let trust = self.trust().await?;
        let rule = trust.as_ref().and_then(|t| t.rule(&env).cloned());
        let mut evidence_hash = evidence.hash();
        let (Some(trust), Some(rule)) = (trust, rule) else {
            next.approvals = None;
            let record = self.write(next, Some(etag)).await?;
            return Ok(Promoted { record, evidence, evidence_hash });
        };
        self.require_guard(&env).await?;
        let need = approval_needed_for(&mut self.cb, &trust, &rule, cur, &NextView::of(&next)).await?;
        if !need.needed {
            next.approvals = need.carry;
            let record = self.write(next, Some(etag)).await?;
            return Ok(Promoted { record, evidence, evidence_hash });
        }
        let prev = record_hash(cur);
        let id = request_id_of(&env, &prev, next.ns.as_deref(), &next.entries, &next.config);
        let waiting = self.pending(&env, &id).await?;
        // The same permissions in another order are the same request, in the order that people see.
        if let Some(r) = waiting.as_ref().filter(|r| r.config.grants != next.config.grants) {
            next.config.grants = r.config.grants.clone();
            let had: &[String] = if cur.ns.is_some() { &cur.config.grants } else { &[] };
            evidence.grants = Some(GrantChange::between(had, &next.config.grants));
            evidence_hash = evidence.hash();
        }
        let core = evidence_core_hash(&evidence);
        let signer_key = self.keys.ensure(signer).await?;
        if waiting.is_none() {
            self.put_evidence(&evidence_hash, &evidence).await?;
            let req = PendingRequest {
                v: 1,
                id: id.clone(),
                env: env.clone(),
                kind: kind.into(),
                prev: prev.clone(),
                from: cur.ns.clone(),
                ns: next.ns.clone(),
                entries: next.entries.clone(),
                config: next.config.clone(),
                evidence: core.clone(),
                kept: Some(evidence_hash.clone()),
                before: Some(entry_changes(&cur.entries, &next.entries)),
                initiator: signer.into(),
                initiator_key: signer_key.key_id.clone(),
                responsible: responsible.map(str::to_string),
                created: iso_now(),
                needs: need.needs(),
                extra: Map::new(),
            };
            self.put_pending(&req).await?;
        }
        let req = self.pending(&env, &id).await?.ok_or_else(|| err("missing", format!("pending request {id} vanished")))?;
        // Asking again doesn't reopen it: whoever asks reads why it was rejected first.
        comments::refuse_over(self.store().as_ref(), &About::promotion(&env, &id)).await?;
        let approvals = self.approvals_for(&env, &id).await?;
        let usable: Vec<Approval> =
            approvals.iter().filter(|a| a.field("evidence") == Some(core.as_str()) && a.field("prev") == Some(prev.as_str())).cloned().collect();
        let mut resp = IndexMap::new();
        resp.insert(id.clone(), req.responsible.clone());
        let cover = approvals_cover(
            &trust,
            &rule,
            &Served { env: &env, ns: next.ns.as_deref(), entries: &next.entries, config: &next.config },
            Some(&usable),
            &CoverOpts {
                now: Some(now_ms()),
                prev: Some(&prev),
                min: Some(need.min),
                not_initiator: need.not_initiator,
                fresh: true,
                responsible: Some(&resp),
                also_not: responsible,
            },
        );
        if !cover.ok {
            let stale: Vec<String> = approvals.iter().filter(|a| a.field("evidence") != Some(core.as_str())).map(|a| a.principal.clone()).collect();
            let so_far = if cover.humans.is_empty() { String::new() } else { format!("; approved so far by {}", cover.humans.join(", ")) };
            let stale_t =
                if stale.is_empty() { String::new() } else { format!("; the evidence changed since {} approved, so they must look again", stale.join(", ")) };
            let mut detail = Map::new();
            detail.insert("request".into(), json!(id));
            detail.insert("env".into(), json!(env));
            detail.insert("needs".into(), serde_json::to_value(&req.needs).unwrap_or(Value::Null));
            detail.insert("approvedBy".into(), json!(cover.humans));
            detail.insert("problems".into(), json!(cover.problems));
            detail.insert("evidence".into(), json!(evidence_hash));
            return Err(Box::new(ShadowError::new(
                "pending",
                format!(
                    "{env} needs {} for this change ({}). Request {id} is waiting{so_far}{stale_t}.",
                    count(need.min, "human approval"),
                    need.reasons.join("; ")
                ),
                None,
                detail,
                DiagParts::default(),
            )));
        }
        let used: Vec<Approval> = usable.into_iter().filter(|a| cover.humans.contains(&a.principal)).collect();
        evidence.approvals = used.iter().map(|a| UsedApproval { principal: a.principal.clone(), key_id: a.key_id() }).collect();
        evidence_hash = evidence.hash();
        self.put_evidence(&evidence_hash, &evidence).await?;
        // A change of configuration leaves what the version served is known by: its routes, its
        // tests and its static outputs are in the evidence of the promote that brought it.
        if kind != "configure" {
            next.evidence = Some(evidence_hash.clone());
        }
        next.approvals = Some(used);
        let record = self.write(next, Some(etag)).await?;
        Ok(Promoted { record, evidence, evidence_hash })
    }

    // ---------- pending requests and approvals ----------

    pub async fn pending(&self, env: &str, id: &str) -> Result<Option<PendingRequest>> {
        let stored = get_json::<Value>(&self.cb, &format!("pending/{env}/{id}")).await?;
        stored.map(|(r, _)| known_request(r)).transpose()
    }

    pub async fn approvals_for(&self, env: &str, id: &str) -> Result<Vec<Approval>> {
        let mut out = vec![];
        for k in self.store().list(&format!("approvals/{env}/{id}/")).await.map_err(store_err)? {
            if let Some((a, _)) = get_json::<Approval>(&self.cb, &k).await? {
                out.push(a);
            }
        }
        Ok(out)
    }

    /// What carrying out `req` would do to its environment, worked out from the store alone.
    /// `fresh` runs every test again, as someone who approves it needs; otherwise results kept
    /// from earlier runs count. An approval covers the version, the entry points and the
    /// configuration that the request names, so one that is not about exactly those is refused.
    pub async fn evidence_of(&mut self, cur: &EnvRecord, req: &PendingRequest, fresh: bool) -> Result<Evidence> {
        let other = |what: &str| err("auth", format!("request {} {what}; refusing to show it", req.id));
        if req.from != cur.ns {
            return Err(other(&format!("says that {} serves another version now than it does", cur.env)));
        }
        if req.kind == "promote" {
            let Some(ns) = req.ns.clone() else { return Err(err("usage", "a promote request names no namespace")) };
            let asked = PromoteOptions { fresh, one_way: true, drop_pending: vec!["*".into()], grant: grants_asked(cur, req)?, ..Default::default() };
            let (evidence, entries, ..) = self.evaluate(&cur.env, &ns, &asked).await?;
            // It would look like evidence of something else.
            if let Some(late) = no_time(&evidence.tests) {
                let then =
                    if fresh { format!("`shadow approve {}` gives them all the time they take", req.id) } else { "try again, and only those will".into() };
                return Err(err("unavailable", format!("{late}: {then}")));
            }
            if entries != req.entries {
                return Err(other(&format!("would serve other code than the routes of {} give in version {}", cur.env, short_hash(&ns))));
            }
            return Ok(evidence);
        }
        let ns = req.ns.as_deref().unwrap_or_default();
        if matches!(req.kind.as_str(), "rollback" | "rehash") && !same_json(&req.config, &cur.config) {
            return Err(other(&format!("is a {}, but changes the configuration of {} too", req.kind, cur.env)));
        }
        match req.kind.as_str() {
            "rollback" => match self.goes_back_to(cur, req).await? {
                Some(at) => self.rollback_evidence(cur, at, &req.entries).await,
                None => Err(other(&format!("would serve something that {} never served as version {}", cur.env, short_hash(ns)))),
            },
            "rehash" => {
                // Re-derive the move from the content alone: same code, new hashes, or refuse.
                let mut rh = Rehash::new(self.store(), shadow_core::hash::write_version(), true);
                rh.use_stored_map = false;
                let (to, entries, _, _) = rehash_parts(&mut rh, cur).await?;
                if ns != to || req.entries != entries {
                    return Err(other(&format!("is not {}'s code under new hashes: re-deriving it gives {}", cur.env, short_hash(&to))));
                }
                Ok(rehash_evidence(cur, to, entries))
            }
            _ if req.ns != cur.ns || req.entries != cur.entries => Err(other(&format!("changes what {} serves, not only its configuration", cur.env))),
            _ => Ok(config_evidence(cur, &req.config)),
        }
    }

    /// Where in the history of its environment the version is that a request to roll back brings
    /// back, entry points included. None: it is not there.
    async fn goes_back_to(&mut self, cur: &EnvRecord, req: &PendingRequest) -> Result<Option<usize>> {
        for at in (0..cur.history.len()).rev().filter(|i| Some(&cur.history[*i]) == req.ns.as_ref()) {
            if self.restored(cur, at).await? == req.entries {
                return Ok(Some(at));
            }
        }
        Ok(None)
    }

    /// Why a request needs people, and how many: by the rule and what the request would do, not by
    /// what whoever wrote it says.
    pub async fn needs_of(&mut self, cur: &EnvRecord, req: &PendingRequest, evidence: &Evidence) -> Result<Needs> {
        let trust = self.trust().await?;
        let Some((trust, rule)) = trust.as_ref().and_then(|t| Some((t, t.rule(&cur.env)?))) else { return Ok(req.needs.clone()) };
        let back = if req.kind == "rollback" { self.goes_back_to(cur, req).await? } else { None };
        let history: Vec<String> = match back {
            Some(at) => cur.history[..at].to_vec(),
            None => cur.history.iter().chain(&cur.ns).cloned().collect(),
        };
        let settings = settings_after(cur, back, evidence);
        let next = NextView { ns: req.ns.as_deref(), entries: &req.entries, config: &req.config, history: &history, settings: settings.as_ref() };
        Ok(approval_needed_for(&mut self.cb, trust, rule, cur, &next).await?.needs())
    }

    /// Rebuild a request's evidence on this machine, from the store, with fresh test runs,
    /// and check it matches what the request claims. This is what an approver is shown.
    pub async fn review(&mut self, env: &str, id: &str) -> Result<Review> {
        let Some(mut req) = self.pending(env, id).await? else { return Err(err("missing", format!("no pending request {id} for {env}"))) };
        if !request_id_matches(id, &req.env, &req.prev, req.ns.as_deref(), &req.entries, &req.config) {
            return Err(err("auth", format!("request {id} does not match its own contents; refusing to show it")));
        }
        let Some((cur, _)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        if !record_hash_is(&req.prev, &cur) {
            return Err(comments::outdated(self.store().as_ref(), &About::promotion(env, id)).await);
        }
        comments::refuse_over(self.store().as_ref(), &About::promotion(env, id)).await?;
        let evidence = self.evidence_of(&cur, &req, true).await?;
        req.needs = self.needs_of(&cur, &req, &evidence).await?;
        let core = evidence_core_hash(&evidence);
        let moves = Moves::of(&self.cb, &mut History::default(), &req).await;
        let (intents, takes_back) = (lineage::said(&moves.brings), lineage::said(&moves.takes_back));
        let defs = match &req.ns {
            Some(ns) => self.def_changes(req.from.as_deref(), ns).await?,
            None => DefChanges::default(),
        };
        let approvals = self.approvals_for(env, id).await?;
        let matches = evidence_core_hash_is(&req.evidence, &evidence);
        let evidence = self.explained(&evidence).await;
        Ok(Review { matches, request: req, evidence, core, intents, takes_back, defs, approvals })
    }

    /// The payload a human signs for a request they reviewed.
    pub fn approval_payload(review: &Review, ttl_minutes: f64) -> Value {
        let r = &review.request;
        let b = binding_of(&r.env, r.ns.as_deref(), &r.entries, &r.config);
        let mut nonce = [0u8; 12];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut nonce);
        let mut p = json!({
            "v": 1, "kind": "approve", "env": r.env, "request": r.id, "prev": r.prev,
            "ns": b.ns, "entries": b.entries, "grants": b.grants, "policy": b.policy,
            "evidence": review.core, "initiator": r.initiator,
            "expires": iso(now_ms() + (ttl_minutes * 60_000.0) as i64),
            "nonce": crate::util::b64url(&nonce),
        });
        // The secrets and settings the approver saw, so the approval covers exactly them.
        if let Some(c) = b.config {
            p["config"] = json!(c);
        }
        p
    }

    /// Approve with a security key. The caller shows the review first.
    pub async fn approve(&mut self, review: &Review, human: &dyn Sign, ttl_minutes: Option<f64>) -> Result<Approval> {
        if !review.matches {
            return Err(err(
                "auth",
                format!(
                    "the evidence rebuilt on this machine does not match request {}; refusing to approve something other than what will run",
                    review.request.id
                ),
            ));
        }
        let trust = self.trust().await?;
        let Some(trust) = trust.filter(|t| t.rule(&review.request.env).is_some()) else {
            return Err(err("usage", format!("{} is not strict; nothing to approve", review.request.env)));
        };
        let payload = Self::approval_payload(review, ttl_minutes.unwrap_or(trust.policy.approval_ttl_minutes));
        let sig = human.sign(&signed_bytes(&payload), NS_APPROVE)?;
        self.submit_approval(Approval { principal: human.principal().to_string(), payload, sig: sig.to_value() }).await
    }

    /// Store an approval after checking it is a real human's.
    pub async fn submit_approval(&mut self, a: Approval) -> Result<Approval> {
        let Some(trust) = self.trust().await? else { return Err(err("usage", "this store has no trust log")) };
        let c = trust.check(&a.payload, NS_APPROVE, &a.sig, Some(now_ms()), false);
        if !c.ok {
            return Err(err("auth", format!("approval does not verify: {}", c.error.unwrap_or_default())));
        }
        let k = c.key.clone().unwrap_or_else(unreachable_key);
        if !c.human {
            return Err(err("auth", format!("{} is not an enrolled human key, or the key was not touched", k.principal)));
        }
        if k.principal != a.principal {
            return Err(err("auth", format!("approval names {} but key {} belongs to {}", a.principal, a.key_id(), k.principal)));
        }
        let key = format!(
            "approvals/{}/{}/{}-{}",
            a.field("env").unwrap_or(""),
            a.field("request").unwrap_or(""),
            safe_key_id(&a.key_id()),
            a.field("nonce").unwrap_or("")
        );
        let body = serde_json::to_string(&a).map_err(|e| err("internal", e.to_string()))?;
        self.store().put_if_absent(&key, &body).await.map_err(store_err)?;
        Ok(a)
    }

    async fn def_changes(&mut self, from: Option<&str>, to: &str) -> Result<DefChanges> {
        let a = match from {
            Some(f) => self.cb.get_ns(f).await?,
            None => NsMap::new(),
        };
        let b = self.cb.get_ns(to).await?;
        let mut names: Vec<String> = a.keys().chain(b.keys()).cloned().collect::<IndexSet<_>>().into_iter().collect();
        names.sort_by(|x, y| shadow_core::hash::utf16_cmp(x, y));
        let relisted = if a.friends() == b.friends() { vec![] } else { self.cb.relisted(&a, &b).await? };
        let mut out = DefChanges::default();
        for n in names {
            match (a.get(&n), b.get(&n)) {
                (x, y) if x == y && !relisted.contains(&n) => {}
                (None, _) => out.added.push(n),
                (_, None) => out.removed.push(n),
                _ => out.changed.push(n),
            }
        }
        Ok(out)
    }

    /// Delete an environment: remove its pointer record, so `env ls` no longer lists it and
    /// a new `create` may use the name again. Its data (data/<env>/: tables, events, files)
    /// and the code it served stay in the store. Refused for a strict environment (it is named
    /// in the trust log: make it relaxed there first, which its humans sign), and, unless
    /// `force`, for one that serves a version: a server following it would keep serving that
    /// version until it restarts. Behind a Hub this is one call, which needs an admin token.
    /// Returns the record that was removed.
    pub async fn remove(&mut self, env: &str, signer: &str, force: bool) -> Result<EnvRecord> {
        if let Some(r) = self.via_hub(env, "delete", json!({"signer": signer, "force": force})).await? {
            self.newest.remove(env);
            return record_of(&r);
        }
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        if self.rule(env).await?.is_some() {
            return Err(err(
                "policy",
                format!(
                    "{env} is strict, so it can't be deleted: the trust log names it. Make it relaxed first with `shadow trust env {env} --relaxed` (signed like any trust change), then delete it"
                ),
            ));
        }
        if let Some(ns) = cur.ns.as_deref().filter(|_| !force) {
            return Err(err(
                "policy",
                format!(
                    "{env} serves {}, and a server following it would keep serving that version until it restarts. Stop its servers, then delete it with --force",
                    short_hash(ns)
                ),
            ));
        }
        let key = format!("refs/env/{env}");
        // Only the record read above: if it changed meanwhile, look again.
        match self.store().get(&key).await.map_err(store_err)? {
            Some(o) if o.etag == etag => {}
            _ => return Err(err("raced", format!("environment {env} changed while it was being deleted; retry"))),
        }
        if !self.store().delete(&key).await.map_err(store_err)? {
            return Err(err("missing", format!("no environment {env}")));
        }
        self.newest.remove(env);
        self.notify(env);
        Ok(cur)
    }

    /// Rollback: move the pointer back to a version served before (`to`, in the rollback window;
    /// None: the one served just before). Nothing to build or load. The versions it leaves are
    /// kept in the record, so the environment can go forward to them again ([Self::forward_version]).
    pub async fn rollback(&mut self, env: &str, to: Option<&str>, signer: &str, responsible: Option<&str>) -> Result<EnvRecord> {
        // A Hub of before versions had names knows one by its hash alone.
        let whole = match to {
            Some(to) if self.remote.is_some() => self.get(env).await?.and_then(|(cur, _)| Some(cur.history[find_version(&cur.history, to).ok()??].clone())),
            _ => None,
        };
        let to = whole.as_deref().or(to);
        // A call of its own when it names a version: a Hub that can't go to one refuses it,
        // rather than rolling back to the version before.
        let (op, body) = match to {
            None => ("rollback", json!({"signer": signer})),
            Some(to) => ("rollback-to", json!({"signer": signer, "to": to})),
        };
        if let Some(r) = self.via_hub(env, op, body).await? {
            return record_of(&r);
        }
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let at = match to {
            None => cur.history.len().checked_sub(1).ok_or_else(|| err("missing", format!("{env} has no earlier version to roll back to")))?,
            Some(to) => match find_version(&cur.history, to).map_err(|m| err("usage", m))? {
                Some(i) => i,
                None => {
                    let ahead = find_version(&cur.rolled_back, to).map_err(|m| err("usage", m))?.is_some();
                    return Err(err(
                        "missing",
                        if ahead {
                            format!("{env} was rolled back from {to}; go forward to it with `shadow forward {env} --to {to}`")
                        } else {
                            format!("{to} is not in {env}'s rollback window (`shadow env show {env}` lists it)")
                        },
                    ));
                }
            },
        };
        let target = cur.history[at].clone();
        let entries = self.restored(&cur, at).await?;
        let mut evidence = self.rollback_evidence(&cur, at, &entries).await?;
        // The version comes back with its static outputs: kept ones are reused, collected ones made again.
        let after: Vec<String> = entries.values().cloned().collect();
        self.cb.preload(after.iter()).await?;
        let (outputs, recipe_problems) = self.static_outputs(&after, &cur).await?;
        evidence.blocked.extend(recipe_problems);
        if !outputs.is_empty() {
            evidence.outputs = Some(outputs);
        }
        let mut next = self.back_at(&cur, at, entries).await?;
        next.config.grants = self.granted_before(&cur, at, &next).await?;
        if next.config.grants != cur.config.grants {
            evidence.grants = Some(GrantChange::between(&cur.config.grants, &next.config.grants));
        }
        let evidence_hash = evidence.hash();
        self.put_evidence(&evidence_hash, &evidence).await?;
        if !evidence.blocked.is_empty() {
            let mut detail = Map::new();
            detail.insert("evidence".into(), json!(evidence_hash));
            detail.insert("blocked".into(), json!(evidence.blocked));
            return Err(Box::new(ShadowError::new(
                "blocked",
                format!("rollback of {env} to {} blocked:\n  - {}", short_hash(&target), evidence.blocked.join("\n  - ")),
                None,
                detail,
                DiagParts::default(),
            )));
        }
        next.seq = cur.seq + 1;
        next.evidence = Some(evidence_hash);
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        Ok(self.commit(&cur, &etag, next, evidence, signer, "rollback", responsible).await?.record)
    }

    /// What `next` may do, which goes back to the version at `at` in the history of `cur`. Where anyone may go back to
    /// what people approved, that is no more than they let that version do: what they granted since then was for the
    /// versions after it, and with that one it would need a new approval.
    async fn granted_before(&mut self, cur: &EnvRecord, at: usize, next: &EnvRecord) -> Result<Vec<String>> {
        let now = &next.config.grants;
        let trust = self.trust().await?;
        let rule = trust.as_ref().and_then(|t| Some((t, t.rule(&cur.env).filter(|r| r.rollback == "anyone")?)));
        let Some((trust, rule)) = rule else { return Ok(now.clone()) };
        let had = align_history(cur.history.len(), cur.approval_history.as_ref()).swap_remove(at);
        let let_do = had.iter().flatten().map(Approval::grants).chain(rule.adopt.iter().map(|a| a.grants.clone()));
        let lacks = |grants: &[String]| -> Vec<String> { next.entries.values().flat_map(|h| not_granted(grants, &self.effects_of(h))).collect() };
        for may in let_do {
            // What both let it do.
            let mut grants: Vec<String> = now.iter().filter(|g| grant_includes(&may, g)).cloned().collect();
            for g in may.iter().filter(|g| grant_includes(now, g)) {
                if !grant_includes(&grants, g) {
                    grants.push(g.clone());
                }
            }
            let config = EnvConfig { grants, ..next.config.clone() };
            let served = Served { env: &cur.env, ns: next.ns.as_deref(), entries: &next.entries, config: &config };
            let vouched_for = approved_before(trust, rule, &served, had.as_deref()) || adopted(rule, served.ns, served.entries, &config);
            // A version that would stop working without a grant it has now is for people to look at.
            if vouched_for && lacks(&config.grants) == lacks(now) {
                return Ok(config.grants);
            }
        }
        Ok(now.clone())
    }

    /// `cur` gone back to the version at `at` in its history, with the `entries` it had then.
    async fn back_at(&mut self, cur: &EnvRecord, at: usize, entries: Entries) -> Result<EnvRecord> {
        let ns = self.cb.get_ns(&cur.history[at]).await?;
        let mut next = cur.clone();
        next.ns = Some(cur.history[at].clone());
        next.jobs = jobs::next(&mut self.cb, cur, Some(at), (&ns, &entries)).await?.for_record(&cur.history[..at]);
        next.entries = entries;
        next.history = cur.history[..at].to_vec();
        next.entry_history = Some(align_history(cur.history.len(), cur.entry_history.as_ref())[..at].to_vec());
        next.approval_history = Some(align_history(cur.history.len(), cur.approval_history.as_ref())[..at].to_vec());
        let left: Vec<String> = cur.history[at + 1..].iter().cloned().chain(cur.ns.clone()).collect();
        next.rolled_back = left_versions(&cur.rolled_back, &left, &cur.history[at]);
        if cur.route_settings_history.is_some() || cur.route_settings.is_some() {
            next.route_settings = cur.settings_at(at);
            next.route_settings_history = Some(align_history(cur.history.len(), cur.route_settings_history.as_ref())[..at].to_vec());
        }
        Ok(next)
    }

    /// What a server serves that can't serve `cur` yet, as its tables are still at an earlier
    /// `version`: that one, as after a rollback to it. None if `cur` can't go back to it.
    pub async fn before(&mut self, cur: &EnvRecord, version: &str) -> Result<Option<EnvRecord>> {
        let Some(at) = cur.history.iter().rposition(|h| h == version) else { return Ok(None) };
        let entries = self.restored(cur, at).await?;
        let mut was = self.back_at(cur, at, entries).await?;
        was.seq = cur.seq - 1;
        Ok(Some(was))
    }

    /// The entry points that a rollback to the version at `at` in the history brings back: exactly
    /// what was served then, routes included. Records from before entryHistory existed fall back to
    /// today's live routes, resolved in the old namespace.
    async fn restored(&mut self, cur: &EnvRecord, at: usize) -> Result<Entries> {
        if let Some(e) = align_history(cur.history.len(), cur.entry_history.as_ref()).swap_remove(at) {
            return Ok(e);
        }
        let live: Entries = cur.config.routes.iter().filter(|(r, _)| cur.entries.contains_key(*r)).map(|(a, b)| (a.clone(), b.clone())).collect();
        let ns = self.cb.get_ns(&cur.history[at]).await?;
        self.resolve_entries(&cur.env, &ns, &live).await
    }

    /// Evidence of a rollback to the version at `at` in the history, serving `entries`: what it does to
    /// the tables, whose rows, those written since included, the version restored must be able to read.
    pub(crate) async fn rollback_evidence(&mut self, cur: &EnvRecord, at: usize, entries: &Entries) -> Result<Evidence> {
        let target = &cur.history[at];
        let mut evidence = Evidence::new(&cur.env, cur.ns.clone(), target.clone(), "rollback", Some(entries.clone()));
        evidence.settings_change = settings::changes((&cur.entries, cur.route_settings.as_ref()), (entries, cur.settings_at(at).as_ref()));
        let tns = self.cb.get_ns(target).await?;
        self.cb.load_ns(&tns).await?;
        let type_names = self.type_names(&tns);
        let store = self.store();
        let now = match &cur.ns {
            Some(h) => self.cb.get_ns(h).await?,
            None => NsMap::new(),
        };
        let before = self.cb.with_named_tables(&now, cur.entries.values().cloned().collect()).await?;
        let after = self.cb.with_named_tables(&tns, entries.values().cloned().collect()).await?;
        let type_name = |t: &str| type_names.get(t).cloned();
        let table_names = TableNames::new(&self.cb, &tns);
        let found = check_tables(&mut self.cb, &*store, &cur.env, &before, &after, CheckKind::Rollback, false, &type_name, &table_names).await?;
        evidence.blocked = found.blocked;
        if !found.tables.is_empty() {
            evidence.tables = Some(found.tables.iter().map(|t| serde_json::to_value(t).unwrap_or(Value::Null)).collect());
        }
        evidence.left = self.left_tables(cur.ns.as_deref(), found.left).await?;
        evidence.inside = self.let_inside(cur.ns.as_deref(), &tns, &after).await?;
        if cur.ns.is_some() {
            evidence.lowered = data::lowered(&mut self.cb, (&now, &cur.entries), (&tns, entries)).await?;
        }
        Ok(evidence)
    }

    /// Who may look inside an opaque type in `next` and could not in the version served now
    /// (`now`), among what `roots` reach. Types new in `next` are not in question, nor is code
    /// that could before under another name.
    async fn let_inside(&mut self, now: Option<&str>, next: &NsMap, roots: &[String]) -> Result<Vec<Inside>> {
        let Some(now) = now else { return Ok(vec![]) };
        let now = self.cb.get_ns(now).await?;
        let (was, is) = (self.cb.load_opaque_types(&now).await?, self.cb.load_opaque_types(next).await?);
        let mut out = vec![];
        for (made, t) in is {
            let Some(was) = was.get(&made) else { continue };
            let could: HashSet<&String> = was.friends.iter().filter_map(|f| now.get(f)).collect();
            let by: Vec<String> = t.friends.into_iter().filter(|f| !was.friends.contains(f) && next.get(f).is_some_and(|h| !could.contains(h))).collect();
            if !by.is_empty() {
                out.push(Inside { ty: t.name, by });
            }
        }
        if !out.is_empty() {
            let reached = self.cb.storage_closure(roots.iter()).await?;
            for x in &mut out {
                x.by.retain(|f| next.get(f).is_some_and(|h| reached.contains(h)));
            }
            out.retain(|x| !x.by.is_empty());
        }
        Ok(out)
    }

    /// The tables a change of version leaves, with what the version served now (`ns`) calls them.
    async fn left_tables(&mut self, ns: Option<&str>, left: Vec<String>) -> Result<Vec<LeftTable>> {
        let Some(ns) = ns.filter(|_| !left.is_empty()) else { return Ok(vec![]) };
        let ns = self.cb.get_ns(ns).await?;
        self.cb.load_ns(&ns).await?;
        let names = TableNames::new(&self.cb, &ns);
        Ok(left.into_iter().map(|table| LeftTable { called: Some(names.called(&table)).filter(|n| *n != table), table }).collect())
    }

    /// The version to promote to undo a rollback: `to`, one of those `env` was rolled back from
    /// (None: the one it was rolled back from last). Going forward is a promote of that version,
    /// with its checks and the approvals a strict environment asks for.
    pub async fn forward_version(&mut self, env: &str, to: Option<&str>) -> Result<String> {
        let Some((cur, _)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        let found = match to {
            None => cur.rolled_back.len().checked_sub(1),
            Some(to) => find_version(&cur.rolled_back, to).map_err(|m| err("usage", m))?,
        };
        found.map(|i| cur.rolled_back[i].clone()).ok_or_else(|| match to {
            None => err("missing", format!("{env} was not rolled back, so there is no version to go forward to")),
            Some(to) => err("missing", format!("{env} was not rolled back from {to} (`shadow env show {env}` lists the versions it was)")),
        })
    }
}

impl Environments {
    /// Move an environment to the same code under the hash version `rh` writes (`shadow store
    /// rehash`). A strict environment needs its humans to approve the move once, as any
    /// change; what they are shown is re-derived, so they approve "same code, new hashes".
    /// None if the environment serves nothing, or already serves the rehashed version; in a
    /// dry run, Some(from, to) without writing anything.
    pub async fn rehash(&mut self, env: &str, rh: &mut Rehash, signer: &str) -> Result<Option<RehashMove>> {
        if self.remote.is_some() {
            let r = self.via_hub(env, "rehash", json!({ "signer": signer, "dryRun": rh.is_dry_run(), "to": rh.target().name })).await?.unwrap_or(Value::Null);
            let m = &r["moved"];
            if m.is_null() {
                return Ok(None);
            }
            let record = match m.get("record").filter(|v| !v.is_null()) {
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| err("store", format!("the Hub's rehash answer: {e}")))?),
                None => None,
            };
            let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            return Ok(Some(RehashMove { from: s("from"), to: s("to"), record }));
        }
        let Some((cur, etag)) = self.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
        if cur.ns.is_none() {
            return Ok(None);
        }
        let (ns, entries, history, entry_history) = rehash_parts(rh, &cur).await?;
        let mut rolled_back = Vec::with_capacity(cur.rolled_back.len());
        for h in &cur.rolled_back {
            rolled_back.push(rh.hash(h).await?);
        }
        let ns_for_record = ns.clone();
        if cur.ns.as_deref() == Some(ns.as_str()) && cur.entries == entries && cur.history == history && cur.rolled_back == rolled_back {
            return Ok(None);
        }
        let from = cur.ns.clone().unwrap_or_default();
        if rh.is_dry_run() {
            return Ok(Some(RehashMove { from, to: ns, record: None }));
        }
        // A job that waits still names its function by the old hash.
        let mut jobs = cur.jobs.clone();
        if let Some(jobs) = &mut jobs {
            for run in jobs.values_mut().flatten() {
                *run = rh.rewrite_text(run).await?;
            }
        }
        rh.flush().await?;
        let evidence = rehash_evidence(&cur, ns.clone(), entries.clone());
        let evidence_hash = evidence.hash();
        self.put_evidence(&evidence_hash, &evidence).await?;
        let mut next = cur.clone();
        next.seq = cur.seq + 1;
        next.ns = Some(ns_for_record);
        next.entries = entries;
        next.history = history;
        next.entry_history = entry_history;
        next.rolled_back = rolled_back;
        next.jobs = jobs;
        next.evidence = Some(evidence_hash);
        next.prev = Some(record_hash(&cur));
        next.signer = signer.into();
        next.key_id = None;
        let p = self.commit(&cur, &etag, next, evidence, signer, "rehash", None).await?;
        Ok(Some(RehashMove { from, to: ns, record: Some(p.record) }))
    }
}

/// What `Environments::rehash` did to an environment.
pub struct RehashMove {
    pub from: String,
    pub to: String,
    /// The new record; None in a dry run.
    pub record: Option<EnvRecord>,
}

/// What a record serves, and served before, under the version `rh` writes.
async fn rehash_parts(rh: &mut Rehash, cur: &EnvRecord) -> Result<(String, Entries, Vec<String>, Option<Vec<Option<Entries>>>)> {
    async fn entries_of(rh: &mut Rehash, e: &Entries) -> Result<Entries> {
        let mut out = Entries::new();
        for (k, v) in e {
            out.insert(k.clone(), rh.rewrite_text(v).await?);
        }
        Ok(out)
    }
    let ns = rh.hash(cur.ns.as_deref().unwrap_or_default()).await?;
    let entries = entries_of(rh, &cur.entries).await?;
    let mut history = Vec::with_capacity(cur.history.len());
    for h in &cur.history {
        history.push(if h.is_empty() { h.clone() } else { rh.hash(h).await? });
    }
    let entry_history = match &cur.entry_history {
        None => None,
        Some(list) => {
            let mut out = Vec::with_capacity(list.len());
            for e in list {
                out.push(match e {
                    Some(e) => Some(entries_of(rh, e).await?),
                    None => None,
                });
            }
            Some(out)
        }
    };
    Ok((ns, entries, history, entry_history))
}

fn unreachable_key() -> crate::trust::TrustKey {
    crate::trust::TrustKey {
        key_id: String::new(),
        principal: "?".into(),
        kind: "agent".into(),
        ssh: None,
        pq: None,
        webauthn: None,
        presence: "none".into(),
        scopes: None,
        expires: None,
        label: None,
    }
}

fn last10<T>(mut v: Vec<T>) -> Vec<T> {
    let n = v.len();
    if n > 10 {
        v.drain(..n - 10);
    }
    v
}

fn def_kind(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Type(_) => "type",
        Def::Table(_) => "table",
        Def::Lib(_) => "lib",
    }
}

fn record_of(v: &Value) -> Result<EnvRecord> {
    serde_json::from_value(v.get("record").cloned().unwrap_or(Value::Null)).map_err(|e| err("hub", format!("the hub answered with an unreadable record: {e}")))
}

/// The builtins of routers (HTTP library phase 2): an older Hub does not know them.
const ROUTER_BUILTINS: &[&str] = &["Router", "Route", "Handler"];

/// A Hub that is too old for what a call sent. It says so itself (S0612), unless it was built before
/// 1.0: that one reads a builtin it does not have as a reference to a missing definition, and
/// refuses the promote with "definition Router is not in the store".
/// A real missing definition shows as a hash (`#0a1b2c3d4e`); a builtin's name is the sign of
/// an older Hub, so the error says that, and what to do.
fn older_hub(e: crate::Error, env: &str, op: &str) -> crate::Error {
    let message = e.message();
    if e.code == "newer" {
        return Box::new(ShadowError::new(
            "hub",
            format!("the Hub is older than this shadow ({}): {message}", env!("CARGO_PKG_VERSION")),
            None,
            Map::new(),
            DiagParts {
                help: Some(vec![Help::msg("upgrade the Hub to a build of this version (or newer); nothing was changed by this call")]),
                ..Default::default()
            },
        ));
    }
    let Some(name) = message.strip_prefix("definition ").and_then(|m| m.strip_suffix(" is not in the store")) else { return e };
    let known = shadow_lang::core::is_builtin_typedef(name) || shadow_lang::core::is_builtin_type(name) || shadow_lang::core::builtin(name).is_some();
    if e.code != "missing" || name.starts_with('#') || !known {
        return e;
    }
    let base = name.split('.').next().unwrap_or(name);
    let mut help = vec![Help::msg("upgrade the Hub to a build of this version (or newer); nothing was changed by this call")];
    if ROUTER_BUILTINS.contains(&base) {
        help.insert(
            0,
            Help::msg(format!(
                "routers (`--router`, Router, Route, Layer) need a Hub from HTTP library phase 2 or later. Until it is upgraded, serve {env} with --route keys (`shadow env set {env} --no-router --route \"GET /=...\"`) and promote a branch without router code: such a Hub cannot load any definition that uses them"
            )),
        );
    }
    let mut detail = Map::new();
    detail.insert("builtin".into(), json!(name));
    detail.insert("hubSaid".into(), json!(message));
    Box::new(ShadowError::new(
        "hub",
        format!("the Hub is older than this shadow: it does not know the builtin `{name}`, which code in this {op} uses (the Hub said: {message})"),
        None,
        detail,
        DiagParts { help: Some(help), ..Default::default() },
    ))
}

fn promoted_of(v: &Value) -> Result<Promoted> {
    let record = record_of(v)?;
    let evidence = serde_json::from_value(v.get("evidence").cloned().unwrap_or(Value::Null))
        .map_err(|e| err("hub", format!("the hub answered with unreadable evidence: {e}")))?;
    let evidence_hash = v.get("evidenceHash").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(Promoted { record, evidence, evidence_hash })
}

/// Whether two configurations are the same. The order of grants says nothing.
fn same_config(a: &EnvConfig, b: &EnvConfig) -> bool {
    sorted(&a.grants) == sorted(&b.grants) && a.routes == b.routes && a.policy == b.policy && a.extra == b.extra
}

/// What it does to give an environment another configuration.
pub fn config_evidence(rec: &EnvRecord, config: &EnvConfig) -> Evidence {
    let mut e = Evidence::new(&rec.env, rec.ns.clone(), rec.ns.clone().unwrap_or_default(), "configure", Some(rec.entries.clone()));
    e.irreversible = uniq(config.grants.iter().filter(|g| !reversible(g)).cloned());
    e.grants = Some(GrantChange::between(&rec.config.grants, &config.grants));
    if !same_json(&rec.config.policy, &config.policy) {
        e.policy_change = Some(PolicyChange { before: rec.config.policy.clone(), after: config.policy.clone() });
    }
    e.config_change = ConfigChange::between(&rec.config.extra, &config.extra);
    e
}

/// A namespace's own definitions must share one hash version: a definition's hash covers its
/// dependencies' hashes, so an sh2 definition over sh1 ones is only as strong as those.
/// Libraries keep the version they were signed in until their publisher re-releases them.
pub fn mixed_hash_versions(ns: &NsMap, cb: &Codebase) -> Option<String> {
    let libs = shadow_codebase::libs_of(ns, cb);
    let own = ns.iter().filter(|(n, _)| !libs.keys().any(|a| *n == a || n.strip_prefix(a.as_str()).is_some_and(|r| r.starts_with('.'))));
    let mut by_version: IndexMap<&'static str, Vec<&str>> = IndexMap::new();
    for (n, h) in own {
        if let Some((v, _)) = shadow_core::hash::split_hash(h) {
            by_version.entry(v.name).or_default().push(n);
        }
    }
    if by_version.len() < 2 {
        return None;
    }
    let mut parts: Vec<String> = by_version
        .iter()
        .map(|(v, names)| {
            format!(
                "{v} ({}{})",
                names.iter().take(3).copied().collect::<Vec<_>>().join(", "),
                if names.len() > 3 { format!(" and {} more", names.len() - 3) } else { String::new() }
            )
        })
        .collect();
    parts.sort();
    Some(format!(
        "this version mixes hash versions: {}; run `shadow store rehash` to move the store to {}",
        parts.join(" and "),
        shadow_core::hash::current_version()
    ))
}

fn rehash_evidence(rec: &EnvRecord, to: String, entries: Entries) -> Evidence {
    Evidence::new(&rec.env, rec.ns.clone(), to, "rehash", Some(entries))
}

/// The config keys beyond routes, grants and policy that `set_config` takes, and their shapes.
pub const CONFIG_EXTRA_KEYS: [&str; 3] = ["secrets", "secretsKey", "settings"];

/// An environment's record as it is stored, when this version knows all that it asks for (S0612).
/// A server that left a part out would serve something else than was promoted.
pub fn known_record(env: &str, stored: Value) -> Result<EnvRecord> {
    let newer = |what: String| Box::new(ShadowError::newer(what));
    ShadowError::check_form(&stored, 2, format!("the record of environment {env}"))?;
    let rec: EnvRecord = serde_json::from_value(stored).map_err(|e| match unknown_field(&e) {
        Some(k) => newer(format!("environment {env} sets `{k}` for a route, which")),
        None => err("integrity", format!("the record of environment {env} is not readable: {e}")),
    })?;
    known_config(env, &rec.config)?;
    Ok(rec)
}

/// Refuse a configuration that sets something this version doesn't know.
fn known_config(env: &str, c: &EnvConfig) -> Result<()> {
    match c.extra.keys().find(|k| !CONFIG_EXTRA_KEYS.contains(&k.as_str())) {
        Some(k) => Err(Box::new(ShadowError::newer(format!("environment {env} sets `{k}`, which")))),
        None => Ok(()),
    }
}

/// A request as it is stored, when this version knows all that it asks for: what it can't show,
/// nobody should approve.
pub fn known_request(stored: Value) -> Result<PendingRequest> {
    ShadowError::check_form(&stored, 1, "the request")?;
    let r: PendingRequest = serde_json::from_value(stored).map_err(|e| err("integrity", format!("the request is not readable: {e}")))?;
    known_config(&r.env, &r.config)?;
    Ok(r)
}

fn check_config_extra(set: &Map<String, Value>) -> Result<()> {
    for (k, v) in set {
        if !CONFIG_EXTRA_KEYS.contains(&k.as_str()) {
            return Err(err("usage", format!("config key {k} is not one an environment holds ({})", CONFIG_EXTRA_KEYS.join(", "))));
        }
        if v.is_null() {
            continue;
        }
        match k.as_str() {
            "secretsKey" => {
                if !v.as_str().is_some_and(|s| s.starts_with(crate::secrets::KEY_PREFIX)) {
                    return Err(err("usage", format!("secretsKey is a public key ({}<base64>)", crate::secrets::KEY_PREFIX)));
                }
            }
            "secrets" => crate::secrets::check_refs(v)?,
            _ => {
                let Some(set) = v.as_object() else { return Err(err("usage", format!("{k} is an object"))) };
                if let Some(name) = set.keys().find(|n| !config_name_ok(n)) {
                    return Err(err("usage", format!("bad name {name:?} in {k}: letters, digits, _ . and - only, up to 128")));
                }
            }
        }
    }
    Ok(())
}

/// Why a change to secrets or settings needs humans, one line per kind: names only, never values.
pub fn config_change_reasons(c: &ConfigChange) -> Vec<String> {
    let mut out = vec![];
    for (k, after) in &c.after {
        let before = c.before.get(k).unwrap_or(&Value::Null);
        match k.as_str() {
            "secretsKey" => {
                out.push(if before.is_null() { "secrets get a key to be sealed to".into() } else { "the key secrets are sealed to changes".into() })
            }
            "secrets" | "settings" => {
                let obj = |v: &Value| v.as_object().cloned().unwrap_or_default();
                let (b, a) = (obj(before), obj(after));
                let mut parts = vec![];
                for (n, v) in &a {
                    match b.get(n) {
                        None => parts.push(format!("+{n}")),
                        Some(o) if canonical(o) != canonical(v) => {
                            // A secret whose value stays and whose origins change says so.
                            let what = if k == "secrets" && o.get("hash") == v.get("hash") { "where it may go" } else { "new value" };
                            parts.push(format!("~{n} ({what})"))
                        }
                        _ => {}
                    }
                }
                for n in b.keys().filter(|n| !a.contains_key(*n)) {
                    parts.push(format!("-{n}"));
                }
                out.push(format!("{k} change: {}", parts.join(", ")));
            }
            other => out.push(format!("config {other} changes")),
        }
    }
    out
}

/// What a change will serve, for deciding whether it needs humans.
pub struct NextView<'a> {
    pub ns: Option<&'a str>,
    pub entries: &'a Entries,
    pub config: &'a EnvConfig,
    pub history: &'a [String],
    pub settings: Option<&'a RouteSettingsMap>,
}

impl<'a> NextView<'a> {
    pub fn of(next: &'a EnvRecord) -> NextView<'a> {
        NextView { ns: next.ns.as_deref(), entries: &next.entries, config: &next.config, history: &next.history, settings: next.route_settings.as_ref() }
    }
}

/// The route settings that `cur` has once a change with this evidence is made, which goes back to the version at `back` in
/// its history if it is a rollback.
pub(crate) fn settings_after(cur: &EnvRecord, back: Option<usize>, evidence: &Evidence) -> Option<RouteSettingsMap> {
    match back {
        Some(at) => cur.settings_at(at),
        None if evidence.kind == "promote" => evidence.route_settings.clone(),
        None => cur.route_settings.clone(),
    }
}

/// Whether the approvals that a version had still cover all that it is served with when it comes back. The servers ask
/// the same of the record before they serve it, so these come back with it only then.
fn approved_before(trust: &Trust, rule: &EnvRule, served: &Served, approvals: Option<&[Approval]>) -> bool {
    approvals.is_some_and(|a| !a.is_empty()) && approvals_cover(trust, rule, served, approvals, &CoverOpts::default()).ok
}

/// The approval rule, shared by clients and the Hub. A change needs humans unless it only
/// stages routes or narrows grants, or it is a rollback to a version in the rollback window
/// and the rule lets anyone roll back.
pub async fn approval_needed_for(cb: &mut Codebase, trust: &Trust, rule: &EnvRule, old: &EnvRecord, next: &NextView<'_>) -> Result<Need> {
    let humans = trust.human_principals().len() as i64;
    async fn effects(cb: &mut Codebase, h: &str) -> Result<Vec<String>> {
        let d = cb.get_def(h).await?;
        Ok(match &*d {
            Def::Fn(t) | Def::Test(t) => sig_eff(&t.sig),
            _ => vec![],
        })
    }
    async fn code(cb: &mut Codebase, ns: Option<&str>) -> Result<NsMap> {
        Ok(match ns {
            Some(ns) => cb.get_ns(ns).await?,
            None => NsMap::new(),
        })
    }
    let same_served = next.ns == old.ns.as_deref() && same_json(next.entries, &old.entries) && same_json(&next.settings, &old.route_settings.as_ref());
    let narrower = next.config.grants.iter().all(|g| grant_includes(&old.config.grants, g));
    let same_policy = same_json(&next.config.policy, &old.config.policy);
    // Secrets, the key they are sealed to, and settings: a change to any of them changes what
    // the code does or where a key may go as surely as a code change, so it needs humans.
    let config_change = ConfigChange::between(&old.config.extra, &next.config.extra);
    let same_config = config_change.is_none();
    let eh = align_history(old.history.len(), old.entry_history.as_ref());
    // A rollback leaves the history before the version it restores, so its length says which.
    let at = next.history.len();
    let is_rollback = at < old.history.len()
        && next.ns == Some(old.history[at].as_str())
        && same_json(&next.history.to_vec(), &old.history[..at].to_vec())
        && same_json(&Some(next.entries.clone()), &eh[at])
        && same_json(&next.settings, &old.settings_at(at).as_ref())
        && narrower
        && same_policy
        && same_config;

    let (old_ns, next_ns) = if same_served { Default::default() } else { (code(cb, old.ns.as_deref()).await?, code(cb, next.ns).await?) };
    // Code that only waiting jobs run counts like an entry point's. What they run in a version
    // that comes back was looked at when that was promoted.
    let jobs = if same_served || is_rollback { jobs::Next::default() } else { jobs::next(cb, old, None, (&next_ns, next.entries)).await? };
    let (does, did) = (jobs::with(next.entries, &jobs.is), jobs::with(&old.entries, &jobs.was));

    // Irreversible effects reachable from what will be served raise the bar.
    let mut irreversible = false;
    for h in does.values() {
        if effects(cb, h).await?.iter().any(|e| effect_info(e).is_some_and(|i| !i.reversible)) {
            irreversible = true;
        }
    }
    // So does newly granting one: the grant is the permission the code will use.
    if next.config.grants.iter().any(|g| !grant_includes(&old.config.grants, g) && effect_info(g).is_some_and(|i| !i.reversible)) {
        irreversible = true;
    }
    let min = if irreversible { rule.min.max(rule.irreversible_min.unwrap_or(2).min(humans)) } else { rule.min };
    let not_initiator = rule.not_initiator.unwrap_or(irreversible && humans >= 2);
    let need = |needed: bool, reasons: Vec<String>, carry: Option<Vec<Approval>>| Need { needed, min, not_initiator, reasons, carry, unconfirmed: vec![] };

    if same_served && narrower && same_policy && same_config {
        return Ok(need(false, vec![], old.approvals.clone()));
    }
    if is_rollback && rule.rollback == "anyone" {
        let carry = align_history(old.history.len(), old.approval_history.as_ref())[at].clone();
        let served = Served { env: &old.env, ns: next.ns, entries: next.entries, config: next.config };
        if approved_before(trust, rule, &served, carry.as_deref()) {
            return Ok(need(false, vec![], carry));
        }
        // Back to the version the environment served when it became strict, which its humans vouched for.
        if adopted(rule, next.ns, next.entries, next.config) {
            return Ok(need(false, vec![], None));
        }
    }

    let (mut reasons, mut doubts) = (vec![], vec![]);
    if is_rollback {
        reasons.push(
            "rollback (the rule asks for a human, or the version being restored was never approved with the policy, secrets and settings served now)"
                .to_string(),
        );
    }
    if !narrower {
        let w: Vec<&String> = next.config.grants.iter().filter(|g| !grant_includes(&old.config.grants, g)).collect();
        reasons.push(format!("grants widen: +{}", w.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", +")));
    }
    if !same_policy {
        reasons.push("policy changes".into());
    }
    if let Some(c) = &config_change {
        reasons.extend(config_change_reasons(c));
    }
    if !same_served {
        if old.ns.is_none() {
            reasons.push("first promotion".into());
        }
        let new_routes: Vec<&String> = next.entries.keys().filter(|r| !old.entries.contains_key(*r)).collect();
        // A route is repointed when what it serves went by another name before.
        let was = |route: &str| next.config.routes.get(route).and_then(|n| old_ns.get(n));
        let repointed: Vec<&String> =
            next.entries.keys().filter(|r| old.entries.get(*r).is_some_and(|o| Some(o) != next.entries.get(*r) && was(r) != Some(o))).collect();
        for (what, keys) in [("new routes", new_routes), ("routes pointed at other code", repointed)] {
            let keys: Vec<String> = keys.into_iter().filter_map(|k| served(k)).collect();
            if !keys.is_empty() {
                reasons.push(format!("{what}: {}", keys.join(", ")));
            }
        }
        let names = TableNames::new(cb, &next_ns);
        let mut widened = vec![];
        for (route, h) in &does {
            let after = effects(cb, h).await?;
            let before = match did.get(route) {
                Some(o) => effects(cb, o).await?,
                None => vec![],
            };
            let mut add = vec![];
            for e in after.iter().filter(|e| !before.contains(e)) {
                if let Some((_, origin)) = origin_eff(e).filter(|(_, h)| is_hash_like(h)) {
                    cb.get_def(origin).await?;
                }
                add.push(names.effect(&grant_form(cb, e)));
            }
            if !add.is_empty() {
                widened.push(format!("{} +{{{}}}", called(route), add.join(", ")));
            }
        }
        if !widened.is_empty() {
            reasons.push(format!("effects widen: {}", widened.join("; ")));
        }
        // The same effects let a route read a table and delete its rows.
        let changes = data::changes(cb, (&old_ns, &did), (&next_ns, &does)).await?;
        let wider = data::wider(&data::told(cb, &old_ns, &next_ns, &changes));
        reasons.extend(data_lines(&wider).into_iter().map(|line| format!("now {line}")));
        // A page's pictures can take data to the sites that they come from.
        let settings = settings::changes((&old.entries, old.route_settings.as_ref()), (next.entries, next.settings));
        reasons.extend(settings.iter().filter(|x| x.wider).map(settings_line));
        // Nothing says any more where data goes that has lost its label, so this is when to ask.
        reasons.extend(data::lowered(cb, (&old_ns, &did), (&next_ns, &does)).await?.iter().map(lowered_line));
        let before = cb.with_named_tables(&old_ns, old.entries.values().cloned().collect()).await?;
        let after = cb.with_named_tables(&next_ns, next.entries.values().cloned().collect()).await?;
        let moved = moved_tables(cb, &before, &after).await?;
        let one_way: Vec<&str> = moved.iter().filter(|(_, one_way)| *one_way).map(|(table, _)| table.as_str()).collect();
        if !is_rollback && !one_way.is_empty() {
            reasons.push(format!("one-way table change: {} (the version served now could not read the new rows)", one_way.join(", ")));
        }
        if rule.approve == "widening" && !rule.writes.is_empty() {
            let gone = data::gone(cb, (&old_ns, &old.entries), next.entries).await?;
            for table in &rule.writes {
                let writers =
                    changes.iter().filter(|c| data::writes(&c.now, table) || c.was.as_ref().is_some_and(|w| data::writes(w, table))).map(|c| &c.route);
                let writers: Vec<String> = writers.chain(gone.iter().filter(|(_, did)| data::writes(did, table)).map(|(r, _)| r)).map(|r| called(r)).collect();
                if !writers.is_empty() {
                    reasons.push(format!("the code that writes {} changes: {}", names.called(table), writers.join(", ")));
                }
                let rows: Vec<String> = moved.iter().map(|(t, _)| t).filter(|t| data::is_table(t, table)).map(|t| names.called(t)).collect();
                if !rows.is_empty() {
                    reasons.push(format!("the rows of {} change", rows.join(", ")));
                }
            }
        }
        // Code from a publisher this environment has never served is a new party to trust.
        let fresh: Vec<LibraryChange> =
            library_changes(cb, (old.ns.as_deref(), &did), (next.ns, &does)).await?.into_iter().filter(|l| l.new_publisher).collect();
        if !fresh.is_empty() {
            let list: Vec<String> =
                fresh.iter().map(|l| format!("{} {} signed by {}", l.name, l.after.clone().unwrap_or_else(|| "null".into()), l.publisher)).collect();
            reasons.push(format!("code from a new publisher: {}", list.join(", ")));
        }
        // All of the above goes by what the code says of itself.
        if !is_rollback {
            doubts = unconfirmed(cb, (&old_ns, &did), (&next_ns, &does)).await?;
            if !doubts.is_empty() {
                const SOME: usize = 8;
                let names: Vec<&str> = doubts.iter().take(SOME).map(|x| x.name.as_str()).collect();
                let more = if doubts.len() > SOME { format!(" and {} more", doubts.len() - SOME) } else { String::new() };
                reasons.push(format!("code that may not do what it says: {}{more}", names.join(", ")));
            }
        }
        if rule.approve != "widening" && reasons.is_empty() {
            reasons.push(format!("{} approves every change to what it serves", old.env));
        }
    }
    if irreversible && !reasons.is_empty() && (min > rule.min || not_initiator) {
        reasons.push(format!("irreversible effects reachable, so {}{}", people(min), if not_initiator { ", not the initiator alone" } else { "" }));
    }
    let needed = !reasons.is_empty();
    Ok(Need { unconfirmed: doubts, ..need(needed, reasons, None) })
}

/// A Hub changes environments itself: one call each, made next to the bucket.
#[cfg(not(target_family = "wasm"))]
#[async_trait::async_trait]
impl RemoteEnvs for shadow_store::http::HttpStore {
    async fn env_call(&self, env: &str, op: &str, body: Value) -> Result<Value> {
        shadow_store::http::HttpStore::env_call(self, env, op, &body).await.map_err(refused)
    }

    async fn call(&self, path: &str, body: Value) -> Result<Value> {
        self.post_json(path, &body, path).await.map_err(refused)
    }

    async fn ask(&self, path: &str) -> Result<Value> {
        self.get_json(path).await.map_err(refused)
    }
}

#[cfg(not(target_family = "wasm"))]
fn refused(e: std::result::Result<shadow_store::http::HubError, shadow_store::StoreError>) -> crate::Error {
    match e {
        Ok(h) => Box::new(ShadowError::new(&h.code, h.message, None, h.detail, DiagParts::default())),
        Err(e) => store_err(e),
    }
}
