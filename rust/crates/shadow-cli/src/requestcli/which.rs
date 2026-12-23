//! What a command is about, of all that waits for someone. An id names it, and so does the branch
//! that a merge request offers. A command that names neither is about the request of the branch
//! that this folder is on, so nobody has to look up a number.

use super::offered;
use crate::Args;
use crate::workspace::{R, Workspace, err, err_help};
use shadow_core::text::line;
use shadow_deploy::comments::{self, About, is_id};
use shadow_deploy::look::Look;
use shadow_deploy::requests::{self, Request};
use shadow_deploy::waiting::Waiting;

/// How many an error names when it asks which one.
const NAMED: usize = 3;

/// What `id` names: a merge request's number, a change to an environment's `req_..` or a trust
/// change's id. One that something else came before is named by what it goes on as.
pub async fn by_id(ws: &Workspace, a: &Args, id: &str) -> R<About> {
    let about = comments::named(ws.store.as_ref(), id, a.flag("env")).await?;
    newest(ws, about).await
}

/// What it goes on as, if something else came first. Says so.
pub async fn newest(ws: &Workspace, about: About) -> R<About> {
    let now = comments::newest(ws.store.as_ref(), &about).await?;
    if now != about {
        eprintln!("{}. It goes on as {}.", comments::after_what(ws.store.as_ref(), &about).await, now.id());
    }
    Ok(now)
}

/// The branch that a command is about when it names none.
pub fn branch<'a>(ws: &'a Workspace, a: &'a Args) -> &'a str {
    a.flag("on").unwrap_or_else(|| ws.branch())
}

/// What `shadow request <verb>` is about, and those of its words that don't say so.
pub async fn which<'a>(ws: &Workspace, a: &Args, verb: &str, words: &'a [String]) -> R<(About, &'a [String])> {
    if let Some((id, rest)) = words.split_first().filter(|(first, _)| is_id(first)) {
        return Ok((by_id(ws, a, id).await?, rest));
    }
    let store = ws.store.as_ref();
    let open = requests::list(store, Some("open")).await?;
    if let Some((first, rest)) = words.split_first() {
        // What somebody says, and the names of definitions, are no branch as a rule.
        let named = match verb {
            "comment" | "ask" => rest.len() == 1,
            "reject" | "reopen" => rest.len() <= 1,
            _ => true,
        };
        let some = if named { of(&open, first) } else { vec![] };
        if !some.is_empty() {
            return Ok((About::Request(one(&some, verb, first)?.n), rest));
        }
        let is_text = match verb {
            "comment" | "ask" | "reject" | "reopen" | "show" => true,
            // One word that is no branch is one with a mistake in it.
            "looks-good" | "close" => first.contains(' ') || !rest.is_empty(),
            _ => false,
        };
        if !is_text {
            let text = format!("no open request offers {}", line(first));
            return Err(err_help("missing", text, "S0504", &["`shadow requests` lists them, and a number or a branch names one"]));
        }
    }
    let here = branch(ws, a);
    let some = of(&open, here);
    offered::note(ws, here, some.first().map(|r| r.n));
    if verb != "reopen" && !some.is_empty() {
        return Ok((About::Request(one(&some, verb, here)?.n), words));
    }
    // It may have ended meanwhile. What came of it can still be read.
    let ended = requests::list(store, None).await?.into_iter().find(|r| r.source == here && r.state != "open");
    match ended {
        Some(r) if verb == "show" || verb == "reopen" && r.state == "closed" => Ok((About::Request(r.n), words)),
        ended => Err(none(verb, here, ended.as_ref(), &open)),
    }
}

fn of<'a>(open: &'a [Request], branch: &str) -> Vec<&'a Request> {
    open.iter().filter(|r| r.source == branch).collect()
}

/// The only one. A branch can be offered to several others.
fn one<'a>(some: &[&'a Request], verb: &str, branch: &str) -> R<&'a Request> {
    if let [one] = some {
        return Ok(one);
    }
    let help: Vec<String> = some.iter().take(NAMED).map(|r| format!("`shadow request {verb} {}` is for the one into {}", r.n, r.target)).collect();
    let help: Vec<&str> = help.iter().map(String::as_str).collect();
    Err(err_help("usage", format!("{branch} is offered {} times, so say which request", some.len()), "S0801", &help))
}

/// Why the branch of this folder doesn't say which one.
fn none(verb: &str, branch: &str, ended: Option<&Request>, open: &[Request]) -> Box<shadow_core::error::ShadowError> {
    let was = |r: &Request| match (&r.merged, &r.closed) {
        (Some(_), _) => format!(": #{} is merged", r.n),
        (_, Some(d)) if d.rejected => format!(": #{} was rejected", r.n),
        _ => format!(": #{} is closed", r.n),
    };
    let was = ended.map(was).unwrap_or_default();
    if verb == "reopen" {
        return err("usage", format!("{branch} has no closed request{was}"));
    }
    let offers = "`shadow request open` offers its changes".to_string();
    let some = open.iter().take(NAMED).map(|r| format!("`shadow request {verb} {}` is for {}: {}", r.n, r.source, line(&r.title)));
    let help: Vec<String> = if branch == "main" { some.collect() } else { vec![offers] };
    let help: Vec<&str> = help.iter().map(String::as_str).collect();
    let text = match (branch, open.is_empty()) {
        ("main", true) => "there are no open requests".into(),
        ("main", false) => "this folder is on main, so say which request".into(),
        _ => format!("{branch} has no open request{was}"),
    };
    err_help("usage", text, "S0801", &help)
}

/// What `shadow approve` alone is for: the request of the branch that this folder is on when that
/// needs an approval, else the only thing that does.
pub async fn to_approve(ws: &mut Workspace, a: &Args, look: &Look) -> R<About> {
    let all = ws.envs.waiting(a.flag("env")).await?;
    let here = branch(ws, a);
    let needs: Vec<&Waiting> = all.iter().filter(|w| w.needs.min > 0 && !w.approved).collect();
    let own = needs.iter().find(|w| w.source.as_deref() == Some(here));
    match (own, &needs[..]) {
        (Some(w), _) | (None, [w]) => Ok(about(w)),
        (None, []) => Err(err("usage", "nothing waits for an approval")),
        (None, some) => {
            let help: Vec<String> = some.iter().take(NAMED).map(|w| format!("`shadow approve {}` is for: {}", w.id, line(&w.title))).collect();
            let help: Vec<&str> = help.iter().map(String::as_str).collect();
            let and = if some.len() > NAMED { look.dim(" (`shadow requests` lists them)") } else { String::new() };
            Err(err_help("usage", format!("{} changes wait for an approval, so say which{and}", some.len()), "S0801", &help))
        }
    }
}

/// What one of a list is.
fn about(w: &Waiting) -> About {
    match (w.kind.as_str(), &w.env, w.id.parse()) {
        ("merge", _, Ok(n)) => About::Request(n),
        ("trust", ..) | (_, None, _) => About::Trust(w.id.clone()),
        (_, Some(env), _) => About::promotion(env, &w.id),
    }
}
