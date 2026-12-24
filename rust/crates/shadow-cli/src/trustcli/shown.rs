//! How the trust log stands: who can approve changes, and what needs that, in the words of a Hub's
//! page.

use super::needed;
use crate::term::look;
use crate::workspace::{R, Workspace};
use serde_json::Value;
use shadow_core::text::{line, start};
use shadow_deploy::look::{Look, cut, table, width, wrap};
use shadow_deploy::trust::{AlgPolicy, Trust, TrustKey};
use shadow_deploy::util::{count, day, now_ms, parse_iso};

/// How much of a key's id is shown. A command takes it as well.
const ID: usize = 20;

pub async fn view(ws: &mut Workspace, t: &Trust) -> R<String> {
    let look = look(ws);
    let part = look.of_part();
    let of = |people: bool| t.keys.values().filter(move |k| k.is_human() == people);
    let id = |k: &TrustKey| part.dim(&start(&k.key_id, ID));
    let mut approvers = lines(&of(true).map(|k| vec![part.who(&k.principal), how(&part, t, k), id(k)]).collect::<Vec<_>>());
    let agents: Vec<_> = of(false).map(|k| (part.who(&k.principal), format!("{} {}", how(&part, t, k), id(k)))).collect();
    if t.policy.require_uv {
        approvers.push(part.dim("Each approval takes a PIN or a biometric check"));
    }
    let gone = t.revoked.iter().map(|(id, (k, why))| vec![part.who(&k.principal), part.dim(&start(id, ID)), cut(&line(why), 40)]);

    let changed = t.log.last().and_then(|e| e.entry.get("time")).and_then(Value::as_str).map(|at| format!(", the last one {}", part.ago(at)));
    let mut log = vec![format!("{}{}", count(t.seq + 1, "change"), changed.unwrap_or_default()), format!("root {}", t.root)];
    if t.dev {
        log.push(part.yellow("Only to try it out: with a key in a file, nobody has to be there to approve"));
    }
    let parts = vec![
        ("Approvers", approvers),
        ("Agents", beside(&part, &agents)),
        ("Approvals", approvals(ws, t, &part).await?),
        ("Keys", t.policy.algorithms.as_ref().map(|a| algorithms(&part, a)).unwrap_or_default()),
        ("Revoked", lines(&gone.collect::<Vec<_>>())),
        ("Hub key", t.hub_key.iter().map(|k| start(k, ID).into_owned()).collect()),
        ("Trust log", log),
    ];
    Ok(look.labelled(parts).join("\n"))
}

fn lines(rows: &[Vec<String>]) -> Vec<String> {
    table(rows).lines().map(str::to_string).collect()
}

/// The beginning of a key's id, as a command takes it.
pub fn id(k: &TrustKey) -> String {
    k.key_id.chars().take(ID).collect()
}

/// What a key is, and until when it counts: `passkey "Laptop"`, `may change staging, until 23
/// January 2027`.
pub fn how(look: &Look, t: &Trust, k: &TrustKey) -> String {
    let is = match &k.label {
        _ if !k.is_human() => format!("may {}", line(&k.may())),
        Some(label) if k.webauthn.is_some() => format!("passkey \"{}\"", line(label)),
        _ if k.webauthn.is_some() => "passkey".into(),
        _ if k.presence == "none" => "key in a file".into(),
        _ => "security key".into(),
    };
    // Which algorithm it has matters where there is a rule for that.
    let alg = t.policy.algorithms.is_some().then(|| k.alg());
    let ends = k.expires.as_deref().and_then(parse_iso).map(|at| match at <= now_ms() {
        true => look.yellow(&format!("ended {}", day(at))),
        false => format!("until {}", day(at)),
    });
    [Some(is), alg, ends].into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// Each way that code goes live or into a branch, and what it needs. A branch without a rule needs
/// nothing, so beside `main` only those with one are here.
async fn approvals(ws: &mut Workspace, t: &Trust, look: &Look) -> R<Vec<String>> {
    let mut envs = ws.envs.list().await?;
    let to_come: Vec<String> = t.envs.keys().filter(|e| !envs.contains(e)).cloned().collect();
    envs.extend(to_come);
    let mut rows = vec![];
    for env in envs {
        rows.push((line(&env), needed(ws, Some(t), &env).await?));
    }
    let branches = std::iter::once("main").chain(t.branches.keys().map(String::as_str).filter(|b| *b != "main"));
    rows.extend(branches.map(|b| (format!("branch {}", line(b)), t.branch_rule(b).map(|r| r.words()))));
    rows.push(("trust log".into(), Some(format!("{} for every change", count(t.policy.threshold, "approval")))));
    let rows: Vec<_> = rows.into_iter().map(|(name, words)| (name, words.unwrap_or_else(|| look.dim("None")))).collect();
    Ok(beside(look, &rows))
}

/// The rules for the algorithms that keys and signatures may use.
pub fn algorithms(look: &Look, a: &AlgPolicy) -> Vec<String> {
    let one_of = |who: &str, l: &Option<Vec<String>>| l.as_ref().map(|l| (who.to_string(), l.join(" or ")));
    let all = |what: &str, l: &[String]| (!l.is_empty()).then(|| (what.to_string(), l.join(", ")));
    let rules = [
        one_of("people", &a.human),
        one_of("agents", &a.agent),
        one_of("Hub", &a.hub),
        all("retired", &a.retired),
        all("distrusted", &a.distrusted),
        a.require_post_quantum.then(|| ("all".into(), "post-quantum".into())),
    ];
    let rules: Vec<_> = rules.into_iter().flatten().collect();
    if rules.is_empty() { vec!["any algorithm".into()] } else { beside(look, &rules) }
}

/// Names, and beside each what is said of it, which goes on below where it is long.
fn beside(look: &Look, rows: &[(String, String)]) -> Vec<String> {
    let before = 2 + rows.iter().map(|(name, _)| width(name)).max().unwrap_or(0);
    let room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(before).max(20));
    let cells = |(name, says): &(String, String)| {
        let named = |i: usize| if i == 0 { name.clone() } else { String::new() };
        wrap(says, room).into_iter().enumerate().map(|(i, l)| vec![named(i), l]).collect::<Vec<_>>()
    };
    lines(&rows.iter().flat_map(cells).collect::<Vec<_>>())
}
