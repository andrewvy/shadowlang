//! What people say about something that waits for approval: a merge request (`requests/<n>`), a
//! promotion (`pending/<env>/<id>`) or a trust change (`pendingtrust/<id>`). Each comment is an
//! object of its own, written once and numbered in the order they came:
//!
//! - `comments/<n>/<nnnnnn>` on a merge request;
//! - `comments/env/<env>/<id>/<nnnnnn>` on a promotion;
//! - `comments/trust/<id>/<nnnnnn>` on a trust change.
//!
//! A promotion and a trust change are named by what they hold, so nothing in them can change.
//! That one is rejected is said here instead: the last comment with a verdict decides, and while
//! that is `rejected` nobody can approve it or carry it out. A merge request also says it itself.
//! The store notes here what became of one: that it was carried out, or what something else that
//! came first made of it.

use crate::compare::{is_page, page, page_text};
use crate::records::{EnvRecord, PendingRequest, record_hash_is};
use crate::trust::{SignedEntry, trust_seq_key};
use crate::{Result, err, store_err};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, DocMap, NsMap};
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::nested;
use shadow_store::{ObjectStore, PARALLEL_READS};
use std::collections::{BTreeMap, HashMap};

/// Longest comment, and longest line of code it quotes.
pub const MAX_TEXT: usize = 20_000;
pub const MAX_QUOTE: usize = 500;
/// Comments read of one thing, the newest ones.
pub const MAX_COMMENTS: usize = 500;
/// Characters a page reads at once of what people wrote, and how many a text keeps that is cut.
pub(crate) const MAX_TALK: usize = 60_000;
pub(crate) const MAX_CUT: usize = 200;

/// What a comment decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// Something has to change first.
    Changes,
    Rejected,
    Reopened,
    /// It was carried out: by whom, and when. Only the store says so, like the ones below.
    Done,
    /// Something else came first, and it goes on as the one that the text names: who came first,
    /// and when.
    Renewed,
    /// The other side of that: it is what the one that the text names goes on as.
    Renews,
    /// Something else came first, and that ended it: who came first, when, and why it is over.
    Overtaken,
}

impl Verdict {
    /// The store notes it, nobody says it.
    pub fn is_note(self) -> bool {
        self.ends() || self == Verdict::Renews
    }

    /// Nobody can approve it or carry it out any more.
    fn ends(self) -> bool {
        matches!(self, Verdict::Done | Verdict::Renewed | Verdict::Overtaken)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<String>,
    /// Empty only beside a verdict that needs no reason.
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// The definition it is about, by name and the hash it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The line of that definition it is about, counted from 1, and what the line said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    pub at: String,
    /// The text as blocks a page can lay out, its names linked (`shadow_docs::render::message`):
    /// only in what a page reads.
    #[serde(skip_deserializing, skip_serializing_if = "Value::is_null")]
    pub doc: Value,
    /// Only how it begins, in plain text: the rest was left out.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

impl Comment {
    pub fn by(author: &str, responsible: Option<&str>, text: &str) -> Comment {
        Comment {
            author: author.into(),
            responsible: responsible.map(str::to_string),
            text: text.trim().into(),
            at: crate::util::iso_now(),
            ..Default::default()
        }
    }

    /// Why it can't be stored.
    pub fn problem(&self) -> Option<String> {
        if self.author.is_empty() {
            return Some("a comment needs an author".into());
        }
        if self.text.trim().is_empty() && !matches!(self.verdict, Some(Verdict::Rejected | Verdict::Reopened | Verdict::Done)) {
            return Some(if self.verdict.is_some() { "say what should change" } else { "a comment needs some text" }.into());
        }
        if self.text.chars().count() > MAX_TEXT {
            return Some(format!("a comment is at most {MAX_TEXT} characters"));
        }
        if self.line == Some(0) || self.line.is_some() && (self.name.is_none() || self.hash.is_none()) {
            return Some("a comment on a line names the definition, its hash and a line counted from 1".into());
        }
        if self.quote.as_ref().is_some_and(|q| self.line.is_none() || q.chars().count() > MAX_QUOTE) {
            return Some(format!("a comment quotes the line it is on, at most {MAX_QUOTE} characters of it"));
        }
        None
    }
}

/// A person, not an agent or a server.
pub fn is_person(principal: &str) -> bool {
    principal.starts_with("human:")
}

/// Whether it is an agent or a runtime, for which someone else answers.
pub fn is_machine(principal: &str) -> bool {
    principal.starts_with("agent:") || principal.starts_with("runtime:")
}

/// What a comment is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum About {
    Request(u64),
    Promotion { env: String, id: String },
    Trust(String),
}

impl About {
    pub fn promotion(env: &str, id: &str) -> About {
        About::Promotion { env: env.into(), id: id.into() }
    }

    /// Where its comments are.
    pub fn prefix(&self) -> String {
        match self {
            About::Request(n) => format!("comments/{n}/"),
            About::Promotion { env, id } => format!("comments/env/{env}/{id}/"),
            About::Trust(id) => format!("comments/trust/{id}/"),
        }
    }

    /// Its number or its id.
    pub fn id(&self) -> String {
        match self {
            About::Request(n) => n.to_string(),
            About::Promotion { id, .. } | About::Trust(id) => id.clone(),
        }
    }

    /// Which one it is, in the detail of an error.
    pub(crate) fn detail(&self) -> Map<String, Value> {
        let v = match self {
            About::Request(n) => json!({ "request": n }),
            About::Promotion { env, id } => json!({ "env": env, "request": id }),
            About::Trust(id) => json!({ "trust": id }),
        };
        v.as_object().cloned().unwrap_or_default()
    }

    /// Another one of the same kind, for the same environment when it is for one.
    pub fn another(&self, id: &str) -> About {
        match self {
            About::Promotion { env, .. } => About::promotion(env, id),
            _ => About::Trust(id.into()),
        }
    }

    /// In words, as a sentence begins or goes on.
    pub fn said(&self) -> String {
        match self {
            About::Request(n) => format!("request #{n}"),
            About::Promotion { env, id } => format!("request {id} for {env}"),
            About::Trust(id) => format!("trust change {id}"),
        }
    }
}

/// Whether `id` looks like the id of something that people decide about: a merge request's number,
/// `req_..` or a trust change's.
pub fn is_id(id: &str) -> bool {
    number(id).is_some() || id.starts_with("req_") || is_trust_id(id)
}

fn number(id: &str) -> Option<u64> {
    let n = id.strip_prefix('#').unwrap_or(id);
    if n.len() <= 12 { n.parse().ok() } else { None }
}

fn is_trust_id(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What `id` names. `env`: the environment that a `req_..` is for, when it is known.
pub async fn named(store: &dyn ObjectStore, id: &str, env: Option<&str>) -> Result<About> {
    if let Some(n) = number(id) {
        return Ok(About::Request(n));
    }
    if is_trust_id(id) {
        return Ok(About::Trust(id.into()));
    }
    let keys = match env {
        Some(env) => vec![format!("pending/{env}/{id}")],
        None => store.list("pending/").await.map_err(store_err)?,
    };
    let env = keys.iter().find_map(|k| k.strip_prefix("pending/")?.strip_suffix(id)?.strip_suffix('/')).filter(|_| !id.is_empty());
    env.map(|env| About::promotion(env, id)).ok_or_else(|| err("missing", format!("there is no request {id}")))
}

/// What the comment under this key is about, and its number; None when it isn't one's key.
pub fn place(key: &str) -> Option<(About, &str)> {
    let rest = key.strip_prefix("comments/")?;
    let (on, id) = rest.rsplit_once('/')?;
    if id.is_empty() || id.len() > 80 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return None;
    }
    let part = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    let about = match on.split('/').collect::<Vec<_>>()[..] {
        [n] => About::Request(crate::requests::number_of_key(&format!("requests/{n}"))?),
        ["env", env, id] if part(env) && part(id) => About::promotion(env, id),
        ["trust", id] if part(id) => About::Trust(id.into()),
        _ => return None,
    };
    Some((about, id))
}

/// Keep a comment under the next number.
pub async fn add(store: &dyn ObjectStore, about: &About, mut c: Comment) -> Result<Comment> {
    if let Some(why) = c.problem() {
        return Err(err("usage", why));
    }
    let prefix = about.prefix();
    for _ in 0..8 {
        let have = store.list(&prefix).await.map_err(store_err)?.iter().filter(|k| place(k).is_some()).count();
        c.id = format!("{:06}", have + 1);
        let body = serde_json::to_string(&c).expect("comment json");
        if store.put_if_absent(&format!("{prefix}{}", c.id), &body).await.map_err(store_err)? {
            return Ok(c);
        }
    }
    Err(err("contention", format!("too many comments on {} at once; try again", about.said())))
}

/// The comments on it, oldest first: the newest MAX_COMMENTS.
pub async fn read(store: &dyn ObjectStore, about: &About) -> Result<Vec<Comment>> {
    let mut keys: Vec<String> =
        store.list(&about.prefix()).await.map_err(store_err)?.into_iter().filter(|k| place(k).is_some_and(|(a, _)| a == *about)).collect();
    keys.sort();
    keys.drain(..keys.len().saturating_sub(MAX_COMMENTS));
    let mut out = vec![];
    for some in keys.chunks(PARALLEL_READS) {
        for c in join_all(some.iter().map(|k| one(store, k))).await {
            out.extend(c?);
        }
    }
    Ok(out)
}

async fn one(store: &dyn ObjectStore, key: &str) -> Result<Option<Comment>> {
    let Some(o) = store.get(key).await.map_err(store_err)? else { return Ok(None) };
    let Ok(mut c) = serde_json::from_str::<Comment>(&o.body) else { return Ok(None) };
    c.id = place(key).map(|(_, id)| id.to_string()).unwrap_or_default();
    Ok(Some(c))
}

/// How many comments came before the ones read: they are numbered from 1.
pub fn before(read: &[Comment]) -> usize {
    read.first().and_then(|c| c.id.parse::<usize>().ok()).map_or(0, |n| n.saturating_sub(1))
}

/// Their texts as blocks, with the names that `kind` knows linked (`shadow_docs::render::message`).
pub fn lay_out(comments: &mut [Comment], kind: &dyn Fn(&str) -> Option<&'static str>) {
    for c in comments {
        c.doc = shadow_docs::render::message(&c.text, kind);
    }
}

/// Keeps only how older comments begin, when there is very much to read.
pub fn shorten(comments: &mut [Comment]) {
    let mut left = MAX_TALK;
    for c in comments.iter_mut().rev() {
        let n = c.text.chars().count();
        if n <= left {
            left -= n;
        } else if n > MAX_CUT {
            (c.text, c.doc, c.cut) = (gist(&c.text), Value::Null, true);
        }
    }
}

/// How a message in Markdown begins, as one line of plain text.
pub fn gist(md: &str) -> String {
    let text = shadow_docs::render::plain(&shadow_docs::tree::parse(md), &|_| Default::default());
    begin(&text.split_whitespace().collect::<Vec<_>>().join(" "), MAX_CUT)
}

/// The first characters of a text that is longer.
pub(crate) fn begin(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => text[..at].trim_end().to_string(),
        None => text.to_string(),
    }
}

/// The comment that rejects it, while that is the last word.
pub fn last_word(comments: &[Comment]) -> Option<&Comment> {
    comments.iter().rev().find(|c| c.verdict.is_some()).filter(|c| c.verdict == Some(Verdict::Rejected))
}

/// How many of these people wrote: the rest are the store's notes.
pub fn by_people(comments: &[Comment]) -> usize {
    comments.iter().filter(|c| !c.verdict.is_some_and(Verdict::is_note)).count()
}

/// What says that it was carried out.
pub fn done(comments: &[Comment]) -> Option<&Comment> {
    comments.iter().rev().find(|c| c.verdict == Some(Verdict::Done))
}

/// The one it goes on as, since something else came first.
pub fn renewed(comments: &[Comment]) -> Option<&str> {
    comments.iter().rev().find(|c| c.verdict == Some(Verdict::Renewed)).map(|c| c.text.as_str())
}

/// What says which one it was before something else came first.
pub fn renews(comments: &[Comment]) -> Option<&Comment> {
    comments.iter().rev().find(|c| c.verdict == Some(Verdict::Renews))
}

/// What says that something else ended it, and why.
pub fn overtaken(comments: &[Comment]) -> Option<&Comment> {
    comments.iter().rev().find(|c| c.verdict == Some(Verdict::Overtaken))
}

/// What it goes on as now: itself, unless something else came first.
pub async fn newest(store: &dyn ObjectStore, about: &About) -> Result<About> {
    let mut seen = vec![about.clone()];
    loop {
        let on = seen.last().expect("it starts with one");
        let said = read(store, on).await?;
        let Some(next) = renewed(&said).map(|id| on.another(id)) else { return Ok(on.clone()) };
        if seen.contains(&next) {
            return Ok(next);
        }
        seen.push(next);
    }
}

/// `from` goes on as `to`, since `by` came first with something else: each says so of the other,
/// and what people said about it is said about that one as well.
pub async fn go_on(store: &dyn ObjectStore, from: &About, to: &About, by: &str) -> Result<()> {
    for c in read(store, from).await?.into_iter().filter(|c| !c.verdict.is_some_and(Verdict::is_note)) {
        add(store, to, c).await?;
    }
    note(store, to, Verdict::Renews, by, &from.id()).await?;
    note(store, from, Verdict::Renewed, by, &to.id()).await
}

/// What became of it, as the store notes it: `by` whom, and in `text` what the verdict says there.
pub async fn note(store: &dyn ObjectStore, about: &About, verdict: Verdict, by: &str, text: &str) -> Result<()> {
    add(store, about, Comment { verdict: Some(verdict), ..Comment::by(by, None, text) }).await.map(|_| ())
}

/// The environment whose change came before it. None when another change to the trust log did.
async fn env_first(store: &dyn ObjectStore, about: &About) -> Option<String> {
    match about {
        About::Request(_) => None,
        About::Promotion { env, .. } => Some(env.clone()),
        // Its place in the log is free still, so only what its environment serves can have changed.
        About::Trust(id) => {
            let se: SignedEntry = json_at(store, &format!("pendingtrust/{id}")).await.ok()??;
            let free = store.get(&trust_seq_key(se.entry.get("seq")?.as_i64()?)).await.ok()?.is_none();
            se.entry.get("env").and_then(Value::as_str).filter(|_| free).map(str::to_string)
        }
    }
}

/// That something else came before it, as a sentence begins.
pub async fn after_what(store: &dyn ObjectStore, about: &About) -> String {
    let first = env_first(store, about).await.map_or("Something else landed".into(), |env| format!("{env} changed"));
    let it = match about {
        About::Promotion { id, .. } => format!("request {id}"),
        _ => about.said(),
    };
    format!("{first} since {it} was made")
}

/// Why nobody can approve, reject or carry out what was asked for before something else changed its
/// environment or the trust log.
pub async fn outdated(store: &dyn ObjectStore, about: &About) -> Box<ShadowError> {
    let why = async {
        let said = read(store, about).await?;
        let changed = after_what(store, about).await;
        let mut detail = about.detail();
        let what = if done(&said).is_some() {
            format!("{} was carried out already", about.said())
        } else if renewed(&said).is_some() {
            let now = newest(store, about).await?.id();
            detail.insert("renewed".into(), json!(now));
            format!("{changed}. It goes on as {now}")
        } else if let Some(c) = overtaken(&said) {
            format!("{changed}. {}", c.text)
        } else {
            format!("{changed}: ask for it again")
        };
        Ok(Box::new(ShadowError::new("stale", what, None, detail, DiagParts::default())))
    };
    why.await.unwrap_or_else(|e| e)
}

/// Who rejected a promotion or a trust change, and why, unless it was reopened since.
pub async fn rejection(store: &dyn ObjectStore, about: &About) -> Result<Option<Comment>> {
    Ok(last_word(&read(store, about).await?).cloned())
}

/// Err when nobody may approve it or carry it out: it is over, or rejected and nobody reopened it.
pub async fn refuse_over(store: &dyn ObjectStore, about: &About) -> Result<()> {
    let said = read(store, about).await?;
    if let Some(c) = last_word(&said) {
        return Err(rejected(about, &c.author, &why(c)));
    }
    if said.iter().any(|c| c.verdict.is_some_and(Verdict::ends)) { Err(outdated(store, about).await) } else { Ok(()) }
}

/// The error that says so, and in its detail what was rejected.
pub(crate) fn rejected(about: &About, by: &str, why: &str) -> Box<ShadowError> {
    let mut detail = about.detail();
    detail.insert("by".into(), json!(by));
    detail.insert("why".into(), json!(why.trim_start_matches(": ")));
    Box::new(ShadowError::new("rejected", format!("{by} rejected {}{why}", about.said()), None, detail, DiagParts::default()))
}

/// ": its reason", in one line.
pub fn why(c: &Comment) -> String {
    let text = gist(&c.text);
    if text.is_empty() { String::new() } else { format!(": {text}") }
}

/// Err unless a promotion or a trust change still waits for people: its environment is as it was
/// when it was asked for, or no other entry took its place in the trust log.
async fn need_waiting(store: &dyn ObjectStore, about: &About) -> Result<()> {
    let missing = || err("missing", format!("there is no {}", about.said()));
    let waits = match about {
        About::Request(_) => true,
        About::Promotion { env, id } => {
            let r: PendingRequest = json_at(store, &format!("pending/{env}/{id}")).await?.ok_or_else(missing)?;
            json_at::<EnvRecord>(store, &format!("refs/env/{env}")).await?.is_some_and(|cur| record_hash_is(&r.prev, &cur))
        }
        About::Trust(id) => {
            let se: SignedEntry = json_at(store, &format!("pendingtrust/{id}")).await?.ok_or_else(missing)?;
            let seq = se.entry.get("seq").and_then(Value::as_i64).unwrap_or_default();
            store.get(&trust_seq_key(seq)).await.map_err(store_err)?.is_none() && renewed(&read(store, about).await?).is_none()
        }
    };
    if waits { Ok(()) } else { Err(outdated(store, about).await) }
}

async fn json_at<T: serde::de::DeserializeOwned>(store: &dyn ObjectStore, key: &str) -> Result<Option<T>> {
    let Some(o) = store.get(key).await.map_err(store_err)? else { return Ok(None) };
    nested::from_str(&o.body).map(Some).map_err(|e| err("integrity", format!("{key} is not readable: {e}")))
}

/// The code before or after what something would bring, with its docs where a review shows them:
/// what a comment is about.
#[derive(Debug, Clone, Default)]
pub struct Reviewed {
    pub ns: NsMap,
    pub docs: Option<DocMap>,
}

impl From<NsMap> for Reviewed {
    fn from(ns: NsMap) -> Reviewed {
        Reviewed { ns, docs: None }
    }
}

impl Reviewed {
    /// The hash of a definition, a page or a guide.
    pub fn get(&self, name: &str) -> Option<&String> {
        if is_page(name) { page(self.docs.as_ref()?, name) } else { self.ns.get(name) }
    }
}

/// Before and after what it would bring.
pub async fn versions(cb: &mut Codebase, about: &About) -> Result<[Reviewed; 2]> {
    let missing = || err("missing", format!("there is no {}", about.said()));
    match about {
        About::Request(n) => {
            let (r, _) = crate::requests::get(cb.store.as_ref(), *n).await?.ok_or_else(missing)?;
            crate::requests::versions(cb, &r).await
        }
        About::Promotion { env, id } => {
            let r: PendingRequest = json_at(cb.store.as_ref(), &format!("pending/{env}/{id}")).await?.ok_or_else(missing)?;
            let before = match &r.from {
                Some(ns) => cb.get_ns(ns).await?,
                None => NsMap::default(),
            };
            let after = match &r.ns {
                Some(ns) => cb.get_ns(ns).await?,
                None => before.clone(),
            };
            Ok([before.into(), after.into()])
        }
        About::Trust(_) => Err(err("usage", "a trust change has no definitions to comment on")),
    }
}

/// What line `k` of a definition says as its review shows it, counted from 1.
pub async fn line_of(cb: &mut Codebase, of: &Reviewed, name: &str, k: u32) -> Result<String> {
    let source = match (&of.docs, of.get(name)) {
        (Some(_), Some(hash)) if is_page(name) => page_text(cb, &of.ns, name, hash).await?,
        (Some(docs), _) => {
            cb.load_ns(&of.ns).await?;
            cb.preload_docs(docs.names.get(name).map(|e| e.doc.clone()).into_iter().collect()).await;
            cb.documented(&cb.with_its_docs(&of.ns, Some(docs)), name)
        }
        (None, _) => cb.view(&of.ns, name).await?,
    };
    let line = (k as usize).checked_sub(1).and_then(|i| source.lines().nth(i));
    let line = line.ok_or_else(|| err("missing", format!("{name} has {} lines", source.lines().count())))?;
    Ok(line.trim_end().chars().take(MAX_QUOTE).collect())
}

/// The comment with what its line says, when it names one without quoting it. A page that shows an
/// earlier revision names a version that isn't here any more: that comment stays without.
pub async fn quoted(cb: &mut Codebase, about: &About, c: Comment) -> Result<Comment> {
    let (Some(k), Some(name), Some(hash), None) = (c.line, &c.name, &c.hash, &c.quote) else { return Ok(c) };
    let [before, after] = versions(cb, about).await?;
    let Some(of) = [&after, &before].into_iter().find(|v| v.get(name) == Some(hash)) else { return Ok(c) };
    let quote = line_of(cb, of, name, k).await?;
    Ok(Comment { quote: Some(quote), ..c })
}

/// What a list shows of what was said about one.
#[derive(Debug, Clone, Default)]
pub struct Said {
    /// How many comments it has.
    pub comments: usize,
    pub rejected: Option<Comment>,
    pub done: Option<Comment>,
    /// The request it goes on as.
    pub renewed: Option<String>,
    pub overtaken: Option<Comment>,
}

/// What was said about each promotion (`env` true) or trust change, by key (`<env>/<id>` or `<id>`).
pub async fn overview(store: &dyn ObjectStore, env: bool) -> Result<HashMap<String, Said>> {
    let prefix = if env { "comments/env/" } else { "comments/trust/" };
    let mut on: BTreeMap<String, About> = BTreeMap::new();
    let mut count: HashMap<String, usize> = HashMap::new();
    for k in store.list(prefix).await.map_err(store_err)? {
        let Some((about, _)) = place(&k) else { continue };
        let key = k[prefix.len()..].rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
        *count.entry(key.clone()).or_default() += 1;
        on.insert(key, about);
    }
    let mut out = HashMap::new();
    let on: Vec<(String, About)> = on.into_iter().collect();
    for some in on.chunks(PARALLEL_READS) {
        for ((key, _), all) in some.iter().zip(join_all(some.iter().map(|(_, about)| read(store, about))).await) {
            let all = all?;
            let notes = all.iter().filter(|c| c.verdict.is_some_and(Verdict::is_note)).count();
            let comments = count.get(key).copied().unwrap_or_default() - notes;
            let (rejected, done) = (last_word(&all).cloned(), done(&all).cloned());
            let (renewed, overtaken) = (renewed(&all).map(str::to_string), overtaken(&all).cloned());
            out.insert(key.clone(), Said { comments, rejected, done, renewed, overtaken });
        }
    }
    Ok(out)
}

/// Say something about a promotion or a trust change, whether it still waits or not.
pub async fn comment(store: &dyn ObjectStore, about: &About, c: Comment) -> Result<Comment> {
    match need_waiting(store, about).await {
        Err(e) if e.code != "stale" => Err(e),
        _ => add(store, about, Comment { verdict: None, ..c }).await,
    }
}

/// Reject a promotion or a trust change that waits.
pub async fn reject(store: &dyn ObjectStore, about: &About, c: Comment) -> Result<Comment> {
    need_waiting(store, about).await?;
    refuse_over(store, about).await?;
    add(store, about, Comment { verdict: Some(Verdict::Rejected), ..c }).await
}

/// Take a rejection back. Only a person can when a person rejected it.
pub async fn reopen(store: &dyn ObjectStore, about: &About, c: Comment) -> Result<Comment> {
    let Some(was) = rejection(store, about).await? else { return Err(err("usage", format!("{} isn't rejected", about.said()))) };
    if let Some(why) = may_not_reopen(&was, &c.author) {
        return Err(err("guard", why));
    }
    need_waiting(store, about).await?;
    add(store, about, Comment { verdict: Some(Verdict::Reopened), ..c }).await
}

/// Why `who` can't take back this rejection.
pub fn may_not_reopen(was: &Comment, who: &str) -> Option<String> {
    (is_person(&was.author) && !is_person(who)).then(|| format!("{} rejected it{}. Only a person can reopen it", was.author, why(was)))
}
