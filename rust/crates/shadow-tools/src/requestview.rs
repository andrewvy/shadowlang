//! Something that waits for someone, to read as text: what it changes, what people said about it,
//! how it stands and how to go on. The terminal prints it, and agents get it over MCP. A small
//! merge request shows every diff, a large one a line for each name; names that were asked for show
//! their own. What people wrote stands further in than what is said here, so it can't pass for that.

mod diff;
mod stands;
mod theirs;

pub use stands::standing;
pub use theirs::theirs;

use diff::{Too, among, definition};
use serde_json::{Value, json};
use shadow_codebase::{Change, Held};
use shadow_core::error::ShadowError;
use shadow_core::text::{self, plain};
use shadow_deploy::comments::{self, About, Comment, Verdict, is_machine};
use shadow_deploy::compare::{Entry, Outline};
use shadow_deploy::data::News;
use shadow_deploy::env::Environments;
use shadow_deploy::look::{Look, Paint, cut, width, wrap};
use shadow_deploy::propose::{not_waiting, pending_trust};
use shadow_deploy::records::Needs;
use shadow_deploy::renew::as_of_now;
use shadow_deploy::requests::{self, Request, title_of};
use shadow_deploy::review::{data_lines, format_review};
use shadow_deploy::waiting::approvals_of;
use shadow_lang::typecheck::list;

type R<T> = Result<T, Box<ShadowError>>;

/// A request whose diffs show more lines than this has a line for each name instead.
const WHOLE: usize = 400;

/// Who reads it, and so how they go on.
#[derive(Debug, Clone, Default)]
pub struct Reader {
    pub look: Look,
    /// It goes on with its tools, not with commands.
    pub agent: bool,
    /// Where a merge request is on a Hub.
    pub page: Option<String>,
}

impl Reader {
    pub fn agent(me: &str) -> Reader {
        Reader { look: Look { me: Some(me.into()), ..Look::default() }, agent: true, page: None }
    }

    /// Whether it is somebody who approves things. An agent isn't told how.
    fn approves(&self) -> bool {
        !self.agent && !self.look.me.as_deref().is_some_and(is_machine)
    }

    fn is_me(&self, principal: &str) -> bool {
        self.look.me.as_deref() == Some(principal)
    }

    /// Whether an approval of the reader's is what is missing, as far as one can tell. `by`: who
    /// asks for it, whose own may not be enough.
    pub fn can_approve(&self, approvers: &[String], needs: &Needs, approved_by: &[String], by: &[&str]) -> bool {
        let Some(me) = &self.look.me else { return self.approves() };
        let own = needs.not_initiator && needs.min <= 1 && by.iter().all(|who| who == me);
        self.approves() && approvers.contains(me) && !approved_by.contains(me) && !own
    }

    /// A command that is about this request. On the branch that it offers no number is needed.
    pub fn command(&self, verb: &str, r: &Request) -> String {
        let number = if self.look.branch.as_ref() == Some(&r.source) { String::new() } else { format!(" {}", r.n) };
        format!("shadow request {verb}{number}")
    }

    fn merge(&self, r: &Request) -> String {
        if self.agent { format!("shadow_request_merge with request {}", r.n) } else { self.command("merge", r) }
    }

    fn revise(&self, r: &Request) -> String {
        if self.agent { format!("shadow_request_merge with branch {}", r.source) } else { self.command("revise", r) }
    }

    fn view(&self, name: &str) -> String {
        if self.agent { format!("shadow_view {name}") } else { format!("shadow view {name}") }
    }

    /// How to read some of its diffs, and all of them.
    fn diffs(&self, r: &Request, name: &str) -> Vec<String> {
        if self.agent {
            return vec![format!("Read some of the diffs: shadow_requests with request {} and names [\"{name}\"]", r.n)];
        }
        let show = self.command("show", r);
        vec![format!("Read one of the diffs: {show} {name}"), format!("Read all of them: {show} --all")]
    }

    /// What comes next, as the last line.
    fn next(&self, what: &str) -> Vec<String> {
        vec![format!("Next: {}", self.look.bold(what))]
    }
}

/// `about` as text. Of a merge request `names` shows the diffs of these alone, and `all` every one.
pub async fn show(envs: &mut Environments, about: &About, names: &[&str], all: bool, to: &Reader) -> R<String> {
    let look = &to.look;
    let (what, next) = match about {
        About::Request(n) if names.is_empty() => return merge_request(envs, *n, all, to).await,
        About::Request(n) => {
            let entries = changed(envs, *n, names).await?;
            let said = comments::read(envs.cb.store.as_ref(), about).await?;
            return Ok(joined(entries.iter().map(|e| definition(to, e, &among(e, &said), None)).collect()));
        }
        About::Promotion { env, id } => {
            let r = envs.review(env, id).await?;
            let finish = match to.agent {
                true => format!("shadow_request_promotion with env {env} and request {id}"),
                false => format!("shadow env finish {env} {id}"),
            };
            let next = match approvals_of(&r.request, &r.approvals).1 {
                true => to.next(&finish),
                false if to.approves() => to.next(&format!("shadow approve {id}")),
                false => vec![format!("Once a person approved it: {finish}")],
            };
            (vec![vec![format_review(&r)]], next)
        }
        About::Trust(id) => {
            let (what, by, signed) = trust_change(envs, id).await?;
            let signed = if signed.is_empty() { String::new() } else { format!(", approved by {}", people(look, &signed)) };
            let next = if to.approves() { to.next(&format!("shadow approve {id}")) } else { vec!["It counts once a person approved it".into()] };
            (vec![what, vec![format!("Asked for by {}{signed}", look.who(&by))]], next)
        }
    };
    let said = comments::read(envs.cb.store.as_ref(), about).await?;
    Ok(joined(what.into_iter().chain(said.iter().map(|c| talk(look, c))).chain([next]).collect()))
}

/// The same for a program: everything about it.
pub async fn data(envs: &mut Environments, about: &About, names: &[&str]) -> R<Value> {
    let mut v = match about {
        About::Request(n) if !names.is_empty() => return Ok(json!(changed(envs, *n, names).await?)),
        About::Request(n) => {
            let trust = envs.trust().await?;
            let mut v = requests::view(&mut envs.cb, trust.as_deref(), *n).await?;
            v.checks = requests::checks(envs, &v).await?;
            return Ok(json!(v));
        }
        About::Promotion { env, id } => {
            let r = envs.review(env, id).await?;
            json!({ "request": r.request, "evidence": r.evidence, "matches": r.matches, "changes": r.intents, "takesBack": r.takes_back, "approvals": r.approvals })
        }
        About::Trust(id) => {
            let (what, by, signed) = trust_change(envs, id).await?;
            json!({ "id": id, "changes": what, "by": by, "approvedBy": signed })
        }
    };
    v["comments"] = json!(comments::read(envs.cb.store.as_ref(), about).await?);
    Ok(v)
}

/// What a change to who approves what says, who asked for it, and who signed it so far.
async fn trust_change(envs: &mut Environments, id: &str) -> R<(Vec<String>, String, Vec<String>)> {
    let trust = envs.trust().await?.ok_or_else(|| not_waiting(id))?;
    let store = envs.cb.store.clone();
    let se = pending_trust(store.as_ref(), id).await?;
    let now = as_of_now(store.as_ref(), &se.entry).await?;
    let signed = trust.signed_so_far(&now, &se.sigs);
    Ok((trust.describe_change(&now), now["by"].as_str().unwrap_or_default().into(), signed))
}

async fn changed(envs: &mut Environments, n: u64, names: &[&str]) -> R<Vec<Entry>> {
    let trust = envs.trust().await?;
    let entries = requests::entries(&mut envs.cb, trust.as_deref(), n, None, names).await?;
    match names.iter().find(|x| !entries.iter().any(|e| e.name == **x)) {
        Some(name) => Err(Box::new(ShadowError::simple("missing", format!("request #{n} doesn't change {name}")))),
        None => Ok(entries),
    }
}

/// Somebody at the start of a sentence.
fn begins(who: &str) -> String {
    if who == "you" { "You".into() } else { who.into() }
}

/// "you", "ada and you".
pub fn people(look: &Look, principals: &[String]) -> String {
    list(&principals.iter().map(|p| look.who(p)).collect::<Vec<_>>())
}

/// Names in a sentence: "home and router", many of them as far as `room` characters go.
pub fn these(look: &Look, names: &[String], room: usize) -> String {
    if names.len() <= 3 { list(names) } else { look.names(names, room) }
}

/// Paragraphs, without the empty ones.
pub fn joined(parts: Vec<Vec<String>>) -> String {
    parts.iter().filter(|p| !p.is_empty()).map(|p| p.join("\n")).collect::<Vec<_>>().join("\n\n")
}

async fn merge_request(envs: &mut Environments, n: u64, all: bool, to: &Reader) -> R<String> {
    let trust = envs.trust().await?;
    let room = if all { usize::MAX } else { WHOLE };
    let (mut v, o) = requests::outline(&mut envs.cb, trust.as_deref(), n, None, room).await?;
    v.checks = requests::checks(envs, &v).await?;
    let (look, r) = (&to.look, &v.request);
    let mut parts = vec![head(r, to), written(look, &r.description), brings(look, r, &v.changes), news(look, &o.data)];
    let whole = o.names.iter().all(|e| e.code.is_some());
    // What people said about a definition stands below it.
    let below = |c: &&Comment| whole && o.names.iter().any(|e| !among(e, std::slice::from_ref(*c)).is_empty());
    let target = |e: &Entry| {
        let among = |names: &[Held]| names.iter().any(|h| h.name == e.name || Some(&h.name) == e.renamed_from.as_ref());
        let too = if among(&v.held) { Some(Too::Apart(&r.target)) } else { None };
        too.or_else(|| among(&v.both).then_some(Too::Kept(&r.target)))
    };
    match whole {
        true => parts.extend(o.names.iter().map(|e| definition(to, e, &among(e, &v.comments), target(e)))),
        false => parts.extend([diff::outline(look, &o.names, target), to.diffs(r, &text::line(&o.names[0].name))]),
    }
    parts.push(rest(look, &o));
    if v.more_comments > 0 {
        parts.push(vec![look.dim(&format!("{} came before these", text::counted(v.more_comments, "comment")))]);
    }
    parts.extend(v.comments.iter().filter(|c| !below(c)).map(|c| talk(look, c)));
    parts.extend(standing(&mut envs.cb, &v, to).await?);
    Ok(joined(parts))
}

/// Its number and title, and whose it is.
fn head(r: &Request, to: &Reader) -> Vec<String> {
    let look = &to.look;
    let (number, title) = (format!("#{}", r.n), text::line(&r.title));
    let answers = r.responsible.as_deref().filter(|w| *w != r.author).map(|w| format!(" for {}", look.who(w))).unwrap_or_default();
    let revised = match &r.revisions[..] {
        [_, .., last] => {
            let who = if last.by == r.author { String::new() } else { format!(" by {}", look.who(&last.by)) };
            format!(", revised{who} {}", look.ago(&last.at))
        }
        _ => String::new(),
    };
    let whose = text::line(&format!("{} into {}, by {}{answers} {}{revised}", r.source, r.target, look.who(&r.author), look.ago(&r.created)));
    let parts: [(Paint, &str); 3] = [(Look::yellow, &number), (Look::usual, "  "), (Look::bold, &title)];
    [look.flow(0, &parts), look.flow(0, &[(Look::usual, &whose)]), to.page.iter().map(|p| look.dim(p)).collect()].concat()
}

/// What somebody wrote, further in than what is said here.
fn written(look: &Look, words: &str) -> Vec<String> {
    let room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(2).max(20));
    let words = plain(words.trim());
    words.lines().flat_map(|l| wrap(l.trim_end(), room)).map(|l| format!("  {l}").trim_end().to_string()).collect()
}

/// The changes that it brings, newest first, if they say anything that its title doesn't.
fn brings(look: &Look, r: &Request, changes: &[Change]) -> Vec<String> {
    const SHOWN: usize = 12;
    if let [one] = changes
        && title_of(&one.intent) == r.title
        && one.author == r.author
    {
        return vec![];
    }
    let shown = if changes.len() > SHOWN + 1 { SHOWN } else { changes.len() };
    let line = |c: &Change| {
        let who = if c.author == r.author { String::new() } else { format!("  {}", look.who(&c.author)) };
        let room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(4 + width(&who)).max(20));
        format!("  {}{}", look.signed('+', &cut(&title_of(&c.intent), room)), look.dim(&who))
    };
    let more = (changes.len() > shown).then(|| look.dim(&format!("    and {} more", changes.len() - shown)));
    changes.iter().rev().take(shown).map(line).chain(more).collect()
}

/// What its code does with data that no code did before. What leaves the server can't be had back.
fn news(look: &Look, all: &News) -> Vec<String> {
    let of = |sign: Paint, mark: &str, some: News| -> Vec<String> {
        let line = |l: &String| look.flow(0, &[(sign, mark), (Look::usual, " "), (Look::usual, &text::line(l))]);
        data_lines(&some).iter().flat_map(line).collect()
    };
    let does = News { sends: vec![], ..all.clone() };
    [of(Look::yellow, "!", News { sends: all.sends.clone(), ..News::default() }), of(Look::green, "+", does)].concat()
}

/// The names that only follow, and those that there was no room for.
fn rest(look: &Look, o: &Outline) -> Vec<String> {
    let mut t = vec![];
    if o.more_names > 0 {
        t.push(format!("{} more change as well", text::counted(o.more_names, "name")));
    }
    let names: Vec<String> = o.follows.iter().map(|n| text::line(n)).collect();
    if !names.is_empty() {
        let use_them = if names.len() == 1 { "uses the new version, unedited" } else { "use the new versions, unedited" };
        t.push(look.dim(&format!("{} {use_them}", look.names(&names, width(use_them) + 1))));
    }
    t
}

/// Who said something and when, and what they did with that, with how each part looks.
fn who_said(look: &Look, c: &Comment) -> Vec<(Paint, String)> {
    let (did, then) = match c.verdict {
        Some(Verdict::Changes) => (" asked for changes", ""),
        Some(Verdict::Rejected) => (" rejected it", ""),
        Some(Verdict::Reopened) => (" opened it again", ""),
        Some(Verdict::Done) => (" carried it out", ""),
        Some(Verdict::Renewed) => (" changed something else first", ", so it goes on as "),
        Some(Verdict::Renews) => (" changed something else first", ", so this goes on from "),
        Some(Verdict::Overtaken) => (" changed something else first", ""),
        None => ("", ""),
    };
    let then = if then.is_empty() { String::new() } else { format!("{then}{}", text::line(&c.text)) };
    let who = look.who(&c.author);
    let who = if did.is_empty() { who } else { begins(&who) };
    vec![(Look::bold, who), (Look::usual, did.into()), (Look::dim, format!(" {}", look.ago(&c.at))), (Look::usual, then)]
}

/// What somebody said about it, below who that was.
pub fn talk(look: &Look, c: &Comment) -> Vec<String> {
    let mut who = who_said(look, c);
    if let Some(name) = &c.name {
        let line = c.line.map(|k| format!(":{k}")).unwrap_or_default();
        let quote = c.quote.as_deref().map(str::trim).filter(|q| !q.is_empty()).map(|q| format!(", where it said `{q}`")).unwrap_or_default();
        who.push((Look::dim, text::line(&format!(", on {}{line}{quote}", diff::called(name)))));
    }
    let who: Vec<(Paint, &str)> = who.iter().map(|(paint, s)| (*paint, s.as_str())).collect();
    let words = if matches!(c.verdict, Some(Verdict::Renewed | Verdict::Renews)) { "" } else { &c.text };
    [look.flow(0, &who), written(look, words)].concat()
}
