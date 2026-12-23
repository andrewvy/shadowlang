//! Waiting here for people. A command that needs someone's approval says what waits and where they
//! approve it. For a person at the terminal it opens that page in their browser, waits, and carries
//! on once they approved. For an agent or a script it ends there, unless `--wait` was given.

use crate::admin::{Landed, load_pending_trust, parse_ttl, sign_and_land};
use crate::hubaccount::{bold, dim, green, open_browser, red};
use crate::servers;
use crate::term::{answer, aside, look};
use crate::workspace::{R, Workspace, err, err_help, remember_trust_root};
use crate::{Args, out, to_v};
use serde_json::{Map, Value, json};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::nested;
use shadow_deploy::brings;
use shadow_deploy::comments::{self, About, Comment, is_person};
use shadow_deploy::env::Promoted;
use shadow_deploy::look::Look;
use shadow_deploy::propose;
use shadow_deploy::records::{Approval, EnvRecord, Evidence, PendingRequest, record_hash_is};
use shadow_deploy::renew;
use shadow_deploy::requests::{self, Request};
use shadow_deploy::tables::{self, Done};
use shadow_deploy::trust::{SignedEntry, Trust, trust_seq_key};
use shadow_deploy::util::{handle, iso_now};
use shadow_deploy::waiting::brief;
use shadow_deploy::{NS_TRUST, approved_with};
use shadow_store::StoreError;
use std::cell::RefCell;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

/// What a command ends with when it waits for people: an approval, or someone who can give one.
pub const WAITS: u8 = 3;
/// What to do once a change to the trust log is approved, when that is all the command does.
pub const ONCE: &str = "It counts once it is approved.";
/// How long `--wait` waits when it doesn't say.
const PATIENCE: Duration = Duration::from_secs(60 * 60);
/// A Shadow Hub's page carries a change out right after the approval. It gets this long to.
const PAGE_FINISHES: Duration = Duration::from_secs(5);
/// A store asks again for what waits for an environment right after it changed. It gets this long to.
const STORE_ASKS_AGAIN: Duration = Duration::from_secs(20);

/// How long this command waits for people; None when it only says what waits.
fn patience(ws: &Workspace, a: &Args, json: bool) -> R<Option<Duration>> {
    if a.on("no-wait") {
        return Ok(None);
    }
    match a.flag("wait") {
        Some("true") => Ok(Some(PATIENCE)),
        Some(t) => Ok(Some(Duration::from_millis(parse_ttl(t)?.unsigned_abs()))),
        None => Ok((!json && person_here(ws)).then_some(PATIENCE)),
    }
}

/// A person runs this command and reads what it says. (A secret's value may come from a pipe.)
fn person_here(ws: &Workspace) -> bool {
    is_person(&ws.identity) && std::io::stderr().is_terminal()
}

// ---------- waiting ----------

enum Wait<T> {
    Got(T),
    Over,
    Stopped,
}

/// Ctrl-C ends a wait. At any other time it ends the command, as if nothing listened for it.
static WAITING: AtomicBool = AtomicBool::new(false);

fn listen_for_ctrl_c() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tokio::spawn(async {
            while tokio::signal::ctrl_c().await.is_ok() {
                if !WAITING.load(Ordering::SeqCst) {
                    std::process::exit(130);
                }
            }
        });
    });
}

/// Asks `look` every so often until it finds something, for as long as `patience`. A store that
/// can't be reached for a moment is asked again.
async fn until<T>(patience: Duration, every: Duration, mut look: impl AsyncFnMut() -> R<Option<T>>) -> R<Wait<T>> {
    listen_for_ctrl_c();
    let start = Instant::now();
    let looking = async {
        let mut missed = 0;
        loop {
            match look().await {
                Ok(Some(x)) => return Ok(Wait::Got(x)),
                Ok(None) => missed = 0,
                Err(e) if e.code == "store" && missed < 20 => missed += 1,
                Err(e) => return Err(e),
            }
            let waited = start.elapsed();
            if waited >= patience {
                return Ok(Wait::Over);
            }
            let pause = if missed > 0 || waited > Duration::from_secs(120) { every.max(Duration::from_secs(5)) } else { every };
            tokio::time::sleep(pause.min(patience - waited)).await;
        }
    };
    WAITING.store(true, Ordering::SeqCst);
    let r = tokio::select! {
        r = looking => r,
        _ = tokio::signal::ctrl_c() => Ok(Wait::Stopped),
    };
    WAITING.store(false, Ordering::SeqCst);
    r
}

/// Somebody's yes, and what tells it from another one of theirs.
struct Vote {
    who: String,
    mark: String,
}

fn votes(given: &[Approval]) -> Vec<Vote> {
    given.iter().map(|a| Vote { who: a.principal.clone(), mark: a.sig.to_string() }).collect()
}

fn marks(votes: &[Vote]) -> Vec<String> {
    votes.iter().map(|v| v.mark.clone()).collect()
}

/// What a look at something that waits found.
enum Found<T> {
    /// It is done, and who approved it.
    Done(T, Vec<String>),
    /// More people approved it.
    Approved(Vec<Vote>),
}

enum Settled<T> {
    Done(T),
    Rejected(Box<ShadowError>),
    Over,
    Stopped,
}

/// Waits until `look` says it is done. Once people approved it, `again` does it here, unless the
/// page they approved it on does. `seen` are the approvals it had before.
async fn settle<T>(
    ws: &mut Workspace,
    patience: Duration,
    seen: Vec<String>,
    look: impl AsyncFn(&mut Workspace, &[String]) -> R<Option<Found<T>>>,
    again: impl AsyncFn(&mut Workspace) -> R<T>,
) -> R<Settled<T>> {
    match wait_for_people(ws, patience, seen, look, again).await {
        Err(e) if e.code == "rejected" => Ok(Settled::Rejected(e)),
        r => r,
    }
}

async fn wait_for_people<T>(
    ws: &mut Workspace,
    patience: Duration,
    mut seen: Vec<String>,
    look: impl AsyncFn(&mut Workspace, &[String]) -> R<Option<Found<T>>>,
    again: impl AsyncFn(&mut Workspace) -> R<T>,
) -> R<Settled<T>> {
    let start = Instant::now();
    let mut said: Vec<String> = vec![];
    let mut thank = |who: Vec<String>| {
        let new: Vec<String> = who.into_iter().filter(|w| !said.contains(w)).collect();
        if !new.is_empty() {
            eprintln!("{} Approved by {}.", green("✓"), names(&new));
            said.extend(new);
        }
    };
    let page = match &ws.hub {
        Some(h) if h.url.contains("/p/") => PAGE_FINISHES,
        _ => Duration::ZERO,
    };
    loop {
        let left = patience.saturating_sub(start.elapsed());
        let given = match until(left, Duration::from_secs(2), async || look(ws, &seen).await).await? {
            Wait::Got(Found::Done(x, who)) => {
                thank(who);
                return Ok(Settled::Done(x));
            }
            Wait::Got(Found::Approved(given)) => given,
            Wait::Over => return Ok(Settled::Over),
            Wait::Stopped => return Ok(Settled::Stopped),
        };
        seen.extend(marks(&given));
        thank(given.into_iter().map(|v| v.who).collect());
        let done = async || match look(ws, &seen).await? {
            Some(Found::Done(x, _)) => Ok(Some(x)),
            _ => Ok(None),
        };
        if let Wait::Got(x) = until(page, Duration::from_millis(500), done).await? {
            return Ok(Settled::Done(x));
        }
        match again(ws).await {
            Ok(x) => return Ok(Settled::Done(x)),
            Err(e) if e.code == "pending" => eprintln!("{}", still(&e)),
            // Both did it at once: whoever was second reads what the first one made. Or something
            // else came first, and this may go on.
            Err(e) => match look(ws, &seen).await {
                Ok(Some(Found::Done(x, _))) => return Ok(Settled::Done(x)),
                Ok(_) if e.code == "stale" => {}
                _ => return Err(e),
            },
        }
    }
}

/// What it waits for after an approval that wasn't enough.
fn still(e: &ShadowError) -> String {
    let have = e.detail.get("approvedBy").and_then(Value::as_array).map_or(0, Vec::len) as i64;
    let needed = e.detail.get("needs").and_then(|n| n.get("min").unwrap_or(n).as_i64()).unwrap_or(0);
    if have < needed { format!("  {have} of {needed} approvals. Waiting for the rest.") } else { format!("  {}", e.message()) }
}

// ---------- asking ----------

/// People by their handles: "ada", "ada and bob", "ada, bob and carol".
fn names(who: &[String]) -> String {
    list(who, "and")
}

fn list(who: &[String], last: &str) -> String {
    match who.split_last() {
        None => String::new(),
        Some((one, [])) => handle(one).to_string(),
        Some((one, rest)) => format!("{} {last} {}", rest.iter().map(|w| handle(w)).collect::<Vec<_>>().join(", "), handle(one)),
    }
}

fn approvals(n: i64) -> String {
    if n == 1 { "an approval".into() } else { format!("{n} approvals") }
}

/// Says where it is approved, and opens the page when the person here is one who can. `not` are
/// people whose approval doesn't count for it, `key` the command that approves with a security key.
fn point(ws: &Workspace, a: &Args, trust: &Trust, not: &[&str], link: Option<&str>, key: &str) {
    let people: Vec<String> = trust.human_principals().into_iter().filter(|p| !not.contains(&p.as_str())).collect();
    let me = people.contains(&ws.identity);
    match link {
        _ if people.is_empty() => eprintln!("Nobody else can approve it yet. Someone who can approves another person's key: shadow trust add-key human:<name>"),
        None => eprintln!("{} can approve it: {key}", list(&people, "or")),
        Some(l) if me && person_here(ws) && !a.on("no-browser") && open_browser(l) => eprintln!("Approve it with your passkey in the browser, at\n  {l}"),
        Some(l) if me && person_here(ws) => eprintln!("Open this to approve it with your passkey:\n  {l}"),
        Some(l) => eprintln!("{} can approve it with a passkey:\n  {l}", list(&people, "or")),
    }
    eprintln!("\nWaiting {}", dim("· Ctrl-C to stop, it stays open"));
}

/// It wasn't approved while the command waited: what to do later, and the command's exit code.
fn unsettled(stopped: bool, later: &str) -> u8 {
    eprintln!("{} {later}", if stopped { "\nStopped waiting." } else { "Nobody approved it yet." });
    if stopped { 130 } else { WAITS }
}

/// Somebody rejected it while the command waited: who, why, and the command's exit code.
fn refused(e: ShadowError, json: bool) -> R<u8> {
    if json {
        return Err(Box::new(e));
    }
    let text = |k: &str| e.detail.get(k).map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).unwrap_or_default();
    let why = text("why");
    let id = if e.detail.contains_key("trust") { text("trust") } else { text("request") };
    eprintln!("{} Rejected by {}{}", red("✗"), handle(&text("by")), if why.is_empty() { ".".to_string() } else { format!(": {why}") });
    eprintln!("{}", dim(&format!("  shadow reopen {id} opens it again")));
    Ok(1)
}

// ---------- a change to an environment ----------

/// What came of a change to an environment that needs approval.
pub enum Change {
    Done(Box<EnvRecord>),
    /// It still waits. The command ends with this code.
    Waits(u8),
}

/// `e` says that a change to an environment needs approval. Says where, waits for it, and does it
/// with `again` once people approved it. `later` is what to do when nobody waits here, if carrying
/// out the request isn't all of it.
pub async fn change(
    ws: &mut Workspace,
    a: &Args,
    json: bool,
    e: &ShadowError,
    later: Option<&str>,
    again: impl AsyncFn(&mut Workspace, &str) -> R<EnvRecord>,
) -> R<Change> {
    let text = |k: &str| e.detail.get(k).and_then(Value::as_str).unwrap_or_default();
    let (env, id) = (text("env"), text("request"));
    let finish = |id: &str| later.map_or_else(|| format!("Once it is approved: {}", finish_with(env, id)), str::to_string);
    let link = match &ws.hub {
        Some(h) => h.approval_link(env, id).await.ok(),
        None => None,
    };
    let Some(patience) = patience(ws, a, json)? else {
        let says = match ws.envs.pending(env, id).await? {
            Some(req) if !json => {
                let them = if req.needs.min > 1 { "them" } else { "it" };
                let first = format!("{}. Request {id} waits for {them}.", needs(&req));
                let look = look(ws);
                [vec![first], does(ws, &look, &req).await].concat().join("\n")
            }
            _ => e.message(),
        };
        waits(e, &says, link.as_deref(), &finish(id), json);
        return Ok(Change::Waits(WAITS));
    };
    let req = ws.envs.pending(env, id).await?.ok_or_else(|| err("missing", format!("{env} has no request {id}")))?;
    let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    eprintln!("{}", bold(&needs(&req)));
    for line in does(ws, &aside(), &req).await {
        eprintln!("{line}");
    }
    eprintln!();
    let asked = [req.initiator.as_str(), req.responsible.as_deref().unwrap_or_default()];
    point(ws, a, &trust, if req.needs.not_initiator { &asked } else { &[] }, link.as_deref(), &format!("shadow approve {id}"));
    let seen = marks(&votes(&ws.envs.approvals_for(env, id).await?));
    let on = Asked::new(req);
    let look = async |ws: &mut Workspace, seen: &[String]| change_now(ws, &on, seen).await;
    let again = async |ws: &mut Workspace| {
        let id = on.borrow().what.id.clone();
        again(ws, &id).await
    };
    let settled = settle(ws, patience, seen, look, again).await?;
    let later = finish(&on.borrow().what.id);
    match settled {
        Settled::Done(r) => Ok(Change::Done(Box::new(r))),
        Settled::Rejected(e) => Ok(Change::Waits(refused(*e, json)?)),
        Settled::Stopped => Ok(Change::Waits(unsettled(true, &later))),
        Settled::Over if json => {
            waits(e, "", link.as_deref(), &later, json);
            Ok(Change::Waits(WAITS))
        }
        Settled::Over => Ok(Change::Waits(unsettled(false, &later))),
    }
}

fn needs(req: &PendingRequest) -> String {
    format!("This change to {} needs {}", req.env, approvals(req.needs.min))
}

/// What a change to an environment would do there, and why it needs an approval.
async fn does(ws: &mut Workspace, look: &Look, req: &PendingRequest) -> Vec<String> {
    let kept = match &req.kept {
        Some(h) if req.kind == "promote" => evidence(ws, h).await.ok(),
        _ => None,
    };
    let Some(e) = kept else { return brief(&req.needs.reasons).iter().map(|why| format!("  {why}")).collect() };
    let more = ws.envs.unrouted(look, &req.env, req.ns.as_deref(), &req.entries).await;
    [brings::asks(look, &e, &req.needs.reasons), more].concat()
}

/// What a command waits for: a request to an environment, or a trust change by its id.
#[derive(Clone)]
struct Asked<T> {
    what: T,
    /// Since when something else came first.
    moved: Option<Instant>,
}

impl<T> Asked<T> {
    fn new(what: T) -> RefCell<Self> {
        RefCell::new(Asked { what, moved: None })
    }

    /// Something else came first, as `changed` tells. The id of what this goes on as, by what the
    /// store noted in `said`; None while it has yet to. Err: it is over.
    fn goes_on<'a>(&mut self, said: &'a [Comment], changed: &str) -> R<Option<&'a str>> {
        if let Some(over) = comments::overtaken(said) {
            return Err(err("stale", format!("{changed} while this waited. {}", over.text)));
        }
        let next = comments::renewed(said);
        if next.is_none() && self.moved.get_or_insert_with(Instant::now).elapsed() >= STORE_ASKS_AGAIN {
            return Err(err("stale", format!("{changed} while this waited, so it has to be asked for again: run the command again")));
        }
        Ok(next)
    }
}

/// How a change to an environment stands: carried out, approved by more people, or neither. When
/// something else changes the environment first, `on` is what it goes on as from then on.
async fn change_now(ws: &mut Workspace, on: &RefCell<Asked<PendingRequest>>, seen: &[String]) -> R<Option<Found<EnvRecord>>> {
    let req = on.borrow().what.clone();
    let (env, about) = (&req.env, About::promotion(&req.env, &req.id));
    let (cur, _) = ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("{env} was deleted while this waited")))?;
    if record_hash_is(&req.prev, &cur) {
        comments::refuse_over(ws.store.as_ref(), &about).await?;
        return Ok(more(votes(&ws.envs.approvals_for(env, &req.id).await?), seen));
    }
    let said = comments::read(ws.store.as_ref(), &about).await?;
    let has_it = cur.ns == req.ns && cur.entries == req.entries && to_v(&cur.config) == to_v(&req.config);
    if has_it || comments::done(&said).is_some() {
        let who = cur.approvals.iter().flatten().filter(|a| a.field("request") == Some(req.id.as_str())).map(|a| a.principal.clone()).collect();
        return Ok(Some(Found::Done(cur, who)));
    }
    let changed = format!("{} changed {env}", handle(&cur.signer));
    let Some(next) = on.borrow_mut().goes_on(&said, &changed)? else { return Ok(None) };
    let next = ws.envs.pending(env, next).await?.ok_or_else(|| err("missing", format!("{env} has no request {next}")))?;
    let free = next.needs.min == 0;
    if free {
        eprintln!("{changed} meanwhile, and this needs no approval any more.");
    } else {
        let link = match &ws.hub {
            Some(h) => h.approval_link(env, &next.id).await.ok(),
            None => None,
        };
        let there = link.unwrap_or_else(|| format!("shadow approve {}", next.id));
        let does = does(ws, &aside(), &next).await.join("\n");
        eprintln!("{changed} meanwhile. This goes on, to be approved as {env} is now:\n{does}\n  {there}");
    }
    *on.borrow_mut() = Asked { what: next, moved: None };
    Ok(free.then(|| Found::Approved(vec![])))
}

fn more<T>(given: Vec<Vote>, seen: &[String]) -> Option<Found<T>> {
    let new: Vec<Vote> = given.into_iter().filter(|v| !seen.contains(&v.mark)).collect();
    (!new.is_empty()).then_some(Found::Approved(new))
}

/// A change waits, and nobody here waits for it: what an agent or a script reads. `says`: what it
/// would do.
fn waits(e: &ShadowError, says: &str, link: Option<&str>, later: &str, json: bool) {
    let text = |k: &str| e.detail.get(k).and_then(Value::as_str).unwrap_or_default();
    let mut data = Map::new();
    data.insert("pending".into(), json!(true));
    data.extend(e.detail.clone());
    data.insert("link".into(), json!(link));
    let how = how(link, &format!("shadow approve {}", text("request")));
    out(json, &format!("{says}\n\n{how}\n{later}"), Value::Object(data));
}

/// What a promote did, from the record it left.
pub async fn promoted(ws: &Workspace, record: EnvRecord) -> R<Promoted> {
    let evidence_hash = record.evidence.clone().unwrap_or_default();
    Ok(Promoted { record, evidence: evidence(ws, &evidence_hash).await?, evidence_hash })
}

async fn evidence(ws: &Workspace, hash: &str) -> R<Evidence> {
    let o = ws.store.get(&format!("evidence/{hash}")).await.map_err(|e| err("store", e.to_string()))?;
    let o = o.ok_or_else(|| err("missing", format!("no evidence {hash}")))?;
    nested::from_str(&o.body).map_err(|e| err("integrity", e.to_string()))
}

// ---------- a merge request ----------

/// `e` says that merge request `n` can't merge yet. When it is an approval that is missing, says
/// where, waits for it and merges with `again`. None: it still waits, and the command said so.
pub async fn merge(
    ws: &mut Workspace,
    a: &Args,
    json: bool,
    n: u64,
    e: Box<ShadowError>,
    again: impl AsyncFn(&mut Workspace) -> R<(Request, Value)>,
) -> R<Result<(Request, Value), u8>> {
    // Else it waits for something other than approvals, such as changes a person asked for. A Hub
    // on an older build says so in words alone.
    if !e.detail.contains_key("needs") && !e.message().contains("approval") {
        return Err(e);
    }
    let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    let link = match &ws.hub {
        Some(h) => h.merge_approval_link(n).await.ok(),
        None => None,
    };
    let (r, _) = requests::get(ws.store.as_ref(), n).await?.ok_or_else(|| err("missing", format!("there is no request #{n}")))?;
    let rule = trust.branches.get(&r.target).cloned().unwrap_or_default();
    let needs_it = format!("needs {} to merge into {}", approvals(rule.min), r.target);
    let key = format!("shadow approve {n}");
    let say = || {
        let mut data = Map::from_iter([("pending".to_string(), json!(true))]);
        data.extend(e.detail.clone());
        data.insert("link".into(), json!(link));
        out(json, &format!("#{n} {needs_it}.\n\n{}\nOnce it is approved, run the same command again.", how(link.as_deref(), &key)), Value::Object(data));
        Ok(Err(WAITS))
    };
    let Some(patience) = patience(ws, a, json)? else { return say() };
    eprintln!("{} {}\n", bold(&format!("#{n} {}", r.title)), dim(&format!("· {needs_it}")));
    let asked = [r.author.as_str(), r.responsible.as_deref().unwrap_or_default()];
    point(ws, a, &trust, if rule.not_initiator == Some(true) { &asked } else { &[] }, link.as_deref(), &key);
    let seen = marks(&votes(&requests::approvals(ws.store.as_ref(), n).await?));
    let look = async |ws: &mut Workspace, seen: &[String]| {
        Ok(merge_now(ws, n, seen).await?.map(|f| match f {
            Found::Done(r, who) => {
                let v = json!({ "request": r });
                Found::Done((r, v), who)
            }
            Found::Approved(v) => Found::Approved(v),
        }))
    };
    let later = format!("Once it is approved: shadow request merge {n}");
    Ok(match settle(ws, patience, seen, look, again).await? {
        Settled::Done(v) => Ok(v),
        Settled::Rejected(e) => Err(refused(*e, json)?),
        Settled::Stopped => Err(unsettled(true, &later)),
        Settled::Over if json => return say(),
        Settled::Over => Err(unsettled(false, &later)),
    })
}

async fn merge_now(ws: &mut Workspace, n: u64, seen: &[String]) -> R<Option<Found<Request>>> {
    let store = ws.store.as_ref();
    let (r, _) = requests::get(store, n).await?.ok_or_else(|| err("missing", format!("there is no request #{n}")))?;
    if let Some(m) = &r.merged {
        let who = m.approved_by.clone();
        return Ok(Some(Found::Done(r, who)));
    }
    if r.state != "open" {
        comments::refuse_over(store, &About::Request(n)).await?;
        return Err(err("stale", format!("request #{n} was closed while this waited")));
    }
    Ok(more(votes(&requests::approvals(store, n).await?), seen))
}

// ---------- approving on the page ----------

/// Someone approves a promotion or a merge request with a passkey: the page to do it on, and once
/// they did, what it led to.
pub async fn on_the_page(ws: &mut Workspace, a: &Args, json: bool, about: &About) -> R<u8> {
    let Some(h) = ws.hub.clone() else { return Err(err("usage", "this store has no page to approve on: give a security key with --key")) };
    let link = match about {
        About::Request(n) => h.merge_approval_link(*n).await,
        About::Promotion { env, id } => h.approval_link(env, id).await,
        About::Trust(id) => h.trust_approval_link(id).await,
    };
    let link = link.map_err(|e| err("store", e.to_string()))?;
    let Some(patience) = patience(ws, a, json)? else {
        out(json, &format!("Approve it with your passkey:\n  {link}"), json!({ "url": link }));
        return Ok(0);
    };
    let trust = ws.envs.trust().await?.ok_or_else(|| err("usage", "nobody can approve changes here yet: shadow trust init"))?;
    let say = |ws: &Workspace, what: &[String]| {
        if let Some((first, rest)) = what.split_first() {
            eprintln!("{}", bold(first));
            rest.iter().for_each(|l| eprintln!("{l}"));
            eprintln!();
        }
        point(ws, a, &trust, &[], Some(&link), "");
    };
    let since = iso_now();
    // Whether it was done as well, by the page.
    let approved = async |_: &mut Workspace| Ok(None);
    let mut switched = None;
    let done = match about {
        About::Promotion { env, id } => {
            let req = ws.envs.pending(env, id).await?.ok_or_else(|| err("missing", format!("{env} has no request {id}")))?;
            let version = look(ws).bold_version(req.ns.as_deref().unwrap_or_default());
            let now = match req.kind.as_str() {
                "configure" => format!("{env} has the change"),
                "rollback" => format!("{env} is back on {version}"),
                _ => format!("{env} is now {version}"),
            };
            let lines = [vec![ws.envs.title(&req).await?], does(ws, &aside(), &req).await].concat();
            say(ws, &lines);
            let seen = marks(&votes(&ws.envs.approvals_for(env, id).await?));
            let on = Asked::new(req);
            let look = async |ws: &mut Workspace, seen: &[String]| Ok(change_now(ws, &on, seen).await?.map(done_there));
            let settled = settle(ws, patience, seen, look, approved).await?;
            let on = &on.borrow().what;
            let says = if on.kind == "configure" { servers::HAS } else { servers::RUNS };
            switched = matches!(settled, Settled::Done(Some(()))).then_some((env, says));
            settled.said(now, finish_with(env, &on.id))
        }
        About::Request(n) => {
            let r = requests::get(ws.store.as_ref(), *n).await?.map(|(r, _)| format!("Merge {} into {}: {}", r.source, r.target, r.title));
            say(ws, &r.into_iter().collect::<Vec<_>>());
            let seen = marks(&votes(&requests::approvals(ws.store.as_ref(), *n).await?));
            let look = async |ws: &mut Workspace, seen: &[String]| Ok(merge_now(ws, *n, seen).await?.map(done_there));
            settle(ws, patience, seen, look, approved).await?.said(format!("#{n} is merged"), format!("shadow request merge {n}"))
        }
        About::Trust(id) => {
            let (se, _) = load_pending_trust(ws.store.as_ref(), id).await?.ok_or_else(|| err("missing", format!("no pending trust change {id}")))?;
            let now = renew::as_of_now(ws.store.as_ref(), &se.entry).await?;
            let mut what = what_it_does(ws, &trust, &now).await?;
            what.iter_mut().skip(1).for_each(|l| l.insert_str(0, "  "));
            say(ws, &what);
            let seen = seen_of(&se);
            let on = Asked::new(id.clone());
            let look = async |ws: &mut Workspace, seen: &[String]| Ok(trust_now(ws, &on, seen).await?.map(done_there));
            let settled = settle(ws, patience, seen, look, approved).await?;
            settled.said("The trust log has it".into(), format!("shadow approve {}", on.borrow().what))
        }
    };
    match done {
        Ok(text) => {
            let data = json!({ "url": link, "approved": true });
            if let Some((env, says)) = switched
                && let Some((r, _)) = ws.envs.get(env).await?
            {
                let got = if says == servers::RUNS { tables::evidence(&*ws.store, &r).await.unwrap_or_default() } else { None };
                return Ok(servers::tell(ws, json, &text, data, Done { record: &r, got: got.as_ref(), since: &since }, says).await);
            }
            out(json, &text, data);
            Ok(0)
        }
        Err(Settled::Rejected(e)) => refused(*e, json),
        Err(s) => Ok(unsettled(matches!(s, Settled::Stopped), "The page is where you left it.")),
    }
}

fn done_there<T>(f: Found<T>) -> Found<Option<()>> {
    match f {
        Found::Done(_, who) => Found::Done(Some(()), who),
        Found::Approved(v) => Found::Approved(v),
    }
}

impl Settled<Option<()>> {
    /// What to say: `done` when the page did it as well, else the command that does. Err when it
    /// isn't approved.
    fn said(self, done: String, next: String) -> Result<String, Self> {
        match self {
            Settled::Done(Some(())) => Ok(answer().done(&done)),
            Settled::Done(None) => Ok(format!("Finish with: {next}")),
            s => Err(s),
        }
    }
}

/// The command that carries out a change once it is approved: that one, whatever its environment
/// would be asked for by then.
pub fn finish_with(env: &str, id: &str) -> String {
    format!("shadow env finish {env} {id}")
}

// ---------- the trust log ----------

/// What a trust change does, and what people approve along with it.
pub async fn what_it_does(ws: &mut Workspace, trust: &Trust, entry: &Value) -> R<Vec<String>> {
    let more = approved_with(&mut ws.envs.cb, trust, entry).await?;
    Ok([trust.describe_change(entry), more].concat())
}

/// A trust change that may still wait for people: says what it does and where they approve it, and
/// waits for them. Err(code): it isn't in the log yet, and the command said so. `later` is what to
/// do once it is.
pub async fn trust_change(ws: &mut Workspace, a: &Args, json: bool, mut r: Landed, later: &str) -> R<Result<Landed, u8>> {
    if r.landed {
        return Ok(Ok(r));
    }
    r.link = match &ws.hub {
        Some(h) => h.trust_approval_link(&r.id).await.ok(),
        None => None,
    };
    let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    let (se, _) = load_pending_trust(ws.store.as_ref(), &r.id).await?.ok_or_else(|| err("missing", format!("no pending trust change {}", r.id)))?;
    let entry = renew::as_of_now(ws.store.as_ref(), &se.entry).await?;
    let what = what_it_does(ws, &trust, &entry).await?;
    let (first, rest) = what.split_first().map(|(f, r)| (f.as_str(), r)).unwrap_or_default();
    let needs = approvals(trust.policy.threshold);
    let key = format!("shadow approve {}", r.id);
    let more: String = rest.iter().map(|l| format!("\n  {l}")).collect();
    r.message = format!("{first}: it needs {needs}.{more}\n\n{}\n{later}", how(r.link.as_deref(), &key));
    let Some(patience) = patience(ws, a, json)? else {
        out(json, &r.message, to_v(&r));
        return Ok(Err(WAITS));
    };
    eprintln!("{} {}", bold(first), dim(&format!("· needs {needs}")));
    for l in rest {
        eprintln!("  {l}");
    }
    eprintln!();
    point(ws, a, &trust, &[], r.link.as_deref(), &key);
    let seen = seen_of(&se);
    let on = Asked::new(r.id.clone());
    let look = async |ws: &mut Workspace, seen: &[String]| trust_now(ws, &on, seen).await;
    let again = async |ws: &mut Workspace| {
        let id = on.borrow().what.clone();
        let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
        let (se, _) = load_pending_trust(ws.store.as_ref(), &id).await?.ok_or_else(|| err("missing", format!("no pending trust change {id}")))?;
        let done = sign_and_land(ws.store.as_ref(), &trust, se.entry.clone(), &[]).await?;
        if done.landed { Ok(se) } else { Err(err("pending", done.message)) }
    };
    Ok(match settle(ws, patience, seen, look, again).await? {
        Settled::Done(se) => Ok(Landed { landed: true, id: on.into_inner().what, message: propose::landed(&trust, &se.entry), link: r.link }),
        Settled::Rejected(e) => Err(refused(*e, json)?),
        Settled::Stopped => Err(unsettled(true, later)),
        Settled::Over if json => {
            out(json, &r.message, to_v(&r));
            Err(WAITS)
        }
        Settled::Over => Err(unsettled(false, later)),
    })
}

/// Where a person approves what waits, for an agent or a script to pass on.
fn how(link: Option<&str>, key: &str) -> String {
    match link {
        Some(l) => format!("A person approves it with their passkey:\n  {l}\nor with a security key:\n  {key}"),
        None => format!("A person approves it on their own device, with their security key:\n  {key}"),
    }
}

/// Who signed a trust change that needs more people: ", approved by ada". `now`: what they sign.
pub fn so_far(trust: &Trust, now: &Value, se: &SignedEntry) -> String {
    let (who, _) = trust.humans_who_signed(now, NS_TRUST, &se.sigs, None);
    if who.is_empty() { String::new() } else { format!(", approved by {}", names(&who)) }
}

/// The people who signed a trust change.
fn signers(trust: &Trust, se: &SignedEntry) -> Vec<Vote> {
    let who = |s: &Value| s.get("keyId").and_then(Value::as_str).and_then(|k| trust.keys.get(k)).map(|k| k.principal.clone());
    se.sigs.iter().filter_map(|s| Some(Vote { who: who(s).filter(|w| is_person(w))?, mark: s.to_string() })).collect()
}

fn seen_of(se: &SignedEntry) -> Vec<String> {
    se.sigs.iter().map(|s| s.to_string()).collect()
}

/// How a trust change stands, as `change_now` tells it of a change to an environment.
async fn trust_now(ws: &mut Workspace, on: &RefCell<Asked<String>>, seen: &[String]) -> R<Option<Found<SignedEntry>>> {
    let (store, id) = (ws.store.clone(), on.borrow().what.clone());
    let Some((waiting, _)) = load_pending_trust(store.as_ref(), &id).await? else { return Err(err("missing", format!("no pending trust change {id}"))) };
    let seq = waiting.entry.get("seq").and_then(Value::as_i64).unwrap_or_default();
    let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
    let about = About::Trust(id);
    let said = comments::read(store.as_ref(), &about).await?;
    let Some(o) = store.get(&trust_seq_key(seq)).await.map_err(|e| err("store", e.to_string()))? else {
        // Someone signed it with what its environment serves by now, and it waits for more people so.
        if let Some(next) = comments::renewed(&said) {
            let before: Vec<String> = signers(&trust, &waiting).into_iter().map(|v| v.who).collect();
            if !before.is_empty() {
                eprintln!("{} changed after {} approved this, so it needs that again.", waiting.entry["env"].as_str().unwrap_or("It"), names(&before));
            }
            *on.borrow_mut() = Asked { what: next.into(), moved: None };
            return Ok(None);
        }
        comments::refuse_over(store.as_ref(), &about).await?;
        return Ok(more(signers(&trust, &waiting), seen));
    };
    let landed: SignedEntry = serde_json::from_str(&o.body).map_err(|e| err("integrity", format!("trust entry {seq} is not readable: {e}")))?;
    let who: Vec<String> = signers(&trust, &landed).into_iter().map(|v| v.who).collect();
    if renew::same_change(&landed.entry, &waiting.entry) {
        return Ok(Some(Found::Done(landed, who)));
    }
    let by = who.last().map(String::as_str).or_else(|| landed.entry.get("by")?.as_str()).unwrap_or("someone");
    let changed = format!("{} changed the trust log", handle(by));
    let Some(next) = on.borrow_mut().goes_on(&said, &changed)?.map(str::to_string) else { return Ok(None) };
    let link = match &ws.hub {
        Some(h) => h.trust_approval_link(&next).await.ok(),
        None => None,
    };
    eprintln!("{changed} meanwhile. This goes on, to be approved here:\n  {}", link.unwrap_or_else(|| format!("shadow approve {next}")));
    *on.borrow_mut() = Asked { what: next, moved: None };
    Ok(None)
}

/// This project's trust log. When nobody can approve here yet, says where `who` sets that up, and
/// waits until they have. Err(code): there is none yet.
pub async fn trust_log(ws: &mut Workspace, a: &Args, json: bool, who: &str) -> R<Result<Arc<Trust>, u8>> {
    if let Some(t) = ws.envs.trust().await? {
        return Ok(Ok(t));
    }
    let Some(h) = ws.hub.clone() else {
        return Err(Box::new(ShadowError::new(
            "usage",
            "a Hub holds a change back until a person approves it, and this project is only on this computer",
            None,
            Map::new(),
            DiagParts::default().help(vec![
                Help::msg("`shadow hub login <address>`, then `shadow hub project create`, puts it on a Hub"),
                Help::msg("`shadow hub serve` runs a store of your own that checks approvals; `shadow trust init` there says who can approve"),
            ]),
        )));
    };
    if !is_person(who) {
        return Err(err("usage", "nobody can approve changes here yet. A person sets that up with: shadow trust init"));
    }
    let link = h.enroll_link(who, true).await.map_err(|e| match e {
        StoreError::Guard(_) => err_help(
            "auth",
            "nobody can approve changes here yet, and only an admin of this project can set that up",
            "S0603",
            &["an admin runs `shadow trust init`"],
        ),
        e => err("store", e.to_string()),
    })?;
    let Some(patience) = patience(ws, a, json)? else {
        out(json, &format!("Nobody can approve changes here yet. Set up who can, with your passkey:\n  {link}"), json!({ "url": link }));
        return Ok(Err(WAITS));
    };
    eprintln!("{}\n", bold("Nobody can approve changes here yet"));
    if person_here(ws) && !a.on("no-browser") && open_browser(&link) {
        eprintln!("Set up who can, with your passkey, in the browser, at\n  {link}");
    } else {
        eprintln!("Open this to set up who can, with your passkey:\n  {link}");
    }
    eprintln!("\nWaiting {}", dim("· Ctrl-C to stop"));
    match until(patience, Duration::from_secs(2), async || ws.envs.trust().await).await? {
        Wait::Got(t) => {
            remember_trust_root(ws).await;
            eprintln!("{} {} can approve changes now.\n", green("✓"), names(&t.human_principals()));
            Ok(Ok(t))
        }
        Wait::Over => Ok(Err(unsettled(false, "Run the same command again once it is set up."))),
        Wait::Stopped => Ok(Err(unsettled(true, "Run the same command again once it is set up."))),
    }
}
