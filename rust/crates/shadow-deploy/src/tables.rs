//! What became of an environment's tables once it is on another version. A server makes them what
//! the version needs before it serves it, and says in the store what that did, or that it couldn't
//! and goes on with the version before ([`shadow_runtime::tablecheck::SqlState`]).

use crate::Result;
use crate::look::Look;
use crate::records::{EnvRecord, Evidence};
use crate::util::count;
use serde_json::Value;
use shadow_core::{nested, short_hash};
use shadow_runtime::tablecheck::{Did, Moved, SqlState, read_sql_state};
use shadow_store::ObjectStore;
use std::time::Duration;
use tokio::time::Instant;

/// How long to wait for a server to say something about the tables.
const SOON: Duration = Duration::from_secs(3);
/// The same for one that couldn't change them before: it tries again by itself.
const AGAIN: Duration = Duration::from_secs(15);
const LOOK: Duration = Duration::from_millis(100);

/// What a command did to an environment, which may need its tables to change.
pub struct Done<'a> {
    pub record: &'a EnvRecord,
    /// The evidence for its version, if it got that by this.
    pub got: Option<&'a Evidence>,
    /// When the command started: what a server said before then is about an earlier try.
    pub since: &'a str,
}

/// What a server says of the tables of a version.
#[derive(Default)]
pub struct Tables {
    /// What happens to each table that changes: in rows, or in words if no server has said so yet.
    pub lines: Vec<String>,
    pub moved: Vec<Moved>,
    pub stays: Option<Stays>,
}

/// A server could not make the tables what a version needs, so it goes on with another one.
pub struct Stays {
    /// The version that the tables are at.
    pub on: Option<String>,
    /// What keeps it from the new one.
    pub why: String,
}

/// What keeps a server from changing its tables, if it doesn't say.
pub const NOT_CHANGED: &str = "its tables couldn't be changed, its log says why";

impl Stays {
    pub fn line(&self, look: &Look) -> String {
        let on = self.on.as_deref().map_or("serves nothing yet".into(), |on| format!("stays on {}", look.version(on)));
        format!("the server {on}: {}", self.why)
    }
}

/// The evidence for the version that an environment has.
pub async fn evidence(store: &dyn ObjectStore, r: &EnvRecord) -> Result<Option<Evidence>> {
    let Some(h) = &r.evidence else { return Ok(None) };
    let kept = store.get(&format!("evidence/{h}")).await.map_err(crate::store_err)?;
    Ok(kept.and_then(|o| nested::from_str(&o.body).ok()))
}

/// Whether a server has to do something to a table before it can serve this version.
pub fn change(e: &Evidence) -> bool {
    e.tables.iter().flatten().any(|t| (!t["served"].is_null() && t["served"] != t["row"]) || t.get("rules").is_some())
}

/// What came of the environment's tables. If they have to change, this waits until a server serves
/// the version or says that it can't, for up to `patience` once one says that it is at it. `say`
/// is told what this waits for if that takes more than a moment.
pub async fn after(store: &dyn ObjectStore, d: Done<'_>, patience: Duration, say: impl Fn(&str)) -> Result<Tables> {
    let r = d.record;
    // Without a state no server has kept tables here, or it keeps them where this doesn't look.
    let (Some(ns), Some(mut state)) = (&r.ns, read_sql_state(store, &r.env).await?) else { return Ok(Tables::default()) };
    let failed = |s: &SqlState| s.failed.clone().filter(|f| f.version == *ns);
    // Then this only has something to say if a server couldn't change them before.
    let again = d.got.is_none();
    if again && failed(&state).is_none() {
        return Ok(Tables::default());
    }
    let kept = if again { evidence(store, r).await? } else { None };
    let evidence = d.got.or(kept.as_ref());
    let changes: Vec<Change> = evidence.iter().flat_map(|e| e.tables.iter().flatten()).filter_map(Change::read).collect();
    if changes.is_empty() && state.failed.is_none() {
        return Ok(Tables::default());
    }
    let before = failed(&state).map(|f| f.at).filter(|at| at.as_str() < d.since);
    let mut wait = if again { AGAIN } else { SOON };
    if again {
        say("its tables couldn't be changed before, so this waits for the next try");
    }
    let mut going = false;
    let t0 = Instant::now();
    let done = loop {
        if state.version.as_ref() == Some(ns) {
            break true;
        }
        if failed(&state).is_some_and(|f| Some(f.at) != before) || t0.elapsed() > wait {
            break false;
        }
        if !going && state.going.as_ref() == Some(ns) {
            (going, wait) = (true, wait.max(patience));
            say("a server is changing the tables, and that takes a while");
        }
        tokio::time::sleep(LOOK).await;
        state = read_sql_state(store, &r.env).await?.unwrap_or(state);
    };
    if let Some(f) = failed(&state).filter(|_| !done) {
        let why = f.why.unwrap_or_else(|| NOT_CHANGED.into());
        return Ok(Tables { stays: Some(Stays { on: state.version, why }), ..Tables::default() });
    }
    // They can be at this version since earlier: a server never got to the one between.
    let (moved, did) = if done && state.at.as_str() >= d.since { (state.moved, state.did) } else { Default::default() };
    let back = evidence.is_some_and(|e| e.kind == "rollback");
    let lines = changes.iter().flat_map(|c| if done { c.did(&r.env, back, &moved, &did) } else { c.to_come(&r.env, back) }).collect();
    Ok(Tables { lines, moved, stays: None })
}

/// What came of the tables in lines, for who can't wait for as long as it takes: an editor, an
/// agent's tool.
pub async fn lines(store: &dyn ObjectStore, d: Done<'_>) -> Vec<String> {
    let of = after(store, d, AGAIN, |_| ()).await.unwrap_or_default();
    let stays = of.stays.map(|s| format!("{}. Once that is put right, it goes on by itself.", s.line(&Look::default())));
    of.lines.into_iter().chain(stays).collect()
}

/// What a change of version does to a table that has rows, or had some.
struct Change {
    /// The name it was made with, and what the version calls it.
    made: String,
    name: String,
    /// The shape its rows go to, unless they are in it.
    to: Option<String>,
    /// What the type of that shape is called.
    row_name: Option<String>,
    drops: String,
    renamed: String,
    /// Its rules change.
    rules: bool,
}

impl Change {
    /// From what the evidence says of a table. None if nothing about it changes in the database.
    fn read(t: &Value) -> Option<Change> {
        let text = |k: &str| t[k].as_str().map(str::to_string);
        let list = |k: &str| t[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
        let (made, row, shapes) = (text("name")?, text("row")?, list("shapes"));
        let renamed = t["renamed"].as_array().into_iter().flatten();
        let to = shapes.iter().any(|s| *s != row).then_some(row);
        let rules = !shapes.is_empty() && t["rules"].as_array().is_some_and(|r| !r.is_empty());
        (to.is_some() || rules).then(|| Change {
            name: text("called").unwrap_or_else(|| made.clone()),
            row_name: text("rowName"),
            drops: list("drops").join(", "),
            renamed: renamed.filter_map(|r| Some(format!("; {} is now {}", r["was"].as_str()?, r["now"].as_str()?))).collect(),
            made,
            to,
            rules,
        })
    }

    /// `to the new Todo`, `back to the earlier Todo`. A shape on the way there has no name any more.
    fn way(&self, tag: &str, back: bool) -> String {
        let named = self.row_name.as_ref().filter(|_| self.to.as_deref() == Some(tag));
        let shape = named.map_or_else(|| short_hash(tag), |n| format!("the {} {n}", if back { "earlier" } else { "new" }));
        format!("{} {shape}", if back { "back to" } else { "to" })
    }

    /// A line for each step of its rows and for each index, as the server that did it says.
    fn did(&self, env: &str, back: bool, moved: &[Moved], did: &[Did]) -> Vec<String> {
        let steps: Vec<&Moved> = moved.iter().filter(|m| m.table == self.made).collect();
        let step = |m: &&Moved| {
            let mut out = format!("table {}: {} moved {}", self.name, count(m.rows as i64, "row"), self.way(&m.to, back));
            if steps.len() == 1 {
                out += &self.renamed;
            }
            if m.restored > 0 {
                out += &format!("; {} got {} kept fields back", m.restored, if m.restored == 1 { "its" } else { "their" });
            }
            if m.kept > 0 {
                let what = if self.drops.is_empty() || steps.len() > 1 { String::new() } else { format!(" ({})", self.drops) };
                out += &format!("; {} had fields it has no room for{what}, kept for `{}`", m.kept, again(env, back));
            }
            out
        };
        let rest = did.iter().filter(|d| d.table == self.made).map(|d| format!("table {}: {}", self.name, d.what));
        steps.iter().map(step).chain(rest).collect()
    }

    /// The same before any server has the version.
    fn to_come(&self, env: &str, back: bool) -> Vec<String> {
        let rows = self.to.as_ref().map(|to| {
            let without = if self.drops.is_empty() { String::new() } else { format!("; without {}, which is kept for `{}`", self.drops, again(env, back)) };
            format!("table {}: its rows move {} when a server serves this version{}{without}", self.name, self.way(to, back), self.renamed)
        });
        let rules = self.rules.then(|| format!("table {}: its rules change when a server serves this version", self.name));
        rows.into_iter().chain(rules).collect()
    }
}

/// The command that undoes this.
fn again(env: &str, back: bool) -> String {
    format!("shadow {} {env}", if back { "forward" } else { "rollback" })
}
