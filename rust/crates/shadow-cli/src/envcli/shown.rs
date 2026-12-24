//! What an environment is like, a part for each thing that it has, in the words of a Hub's page.

use crate::flags::quoted;
use crate::secretcli::{places, to_set};
use shadow_core::text::line;
use shadow_deploy::limits;
use shadow_deploy::look::{Look, cut, table, width, widths, wrap};
use shadow_deploy::records::{EnvRecord, Responds, RouteChanges, Routed};
use shadow_deploy::routes::Router;
use shadow_deploy::secrets::{SecretRef, refs_of};
use shadow_deploy::util::iso;
use shadow_lang::typecheck::list;
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule::{is_schedule_key, split_key};

/// How many of a router's routes are listed, before they are only counted: agents read all of it
/// each time.
const LONG_ROUTES: usize = 20;

const NONE: &str = "None";

/// An environment, and what its record doesn't say of it. Each function is one part of the view.
pub struct Shown<'a> {
    /// How a part looks.
    pub look: Look,
    pub rec: &'a EnvRecord,
    /// What its changes need. None: nobody has to approve them.
    pub needs: Option<&'a str>,
    /// The function that gives the routes of the version that it serves, or that it would get.
    pub router: Router,
    /// Whether the next promote takes those.
    pub takes: bool,
    /// What answers each route that its router gave.
    pub routed: Vec<Routed>,
    /// The routes whose answers are made by an impl.
    pub responds: Vec<Responds>,
    /// The routes and schedules that wait for the next promote.
    pub waits: RouteChanges,
    /// Whether routes are listed however many there are.
    pub every_route: bool,
}

/// A line of a part that is a table but for some lines between its rows.
enum Line {
    Head(String),
    /// Its cells, and what is said after them as far as there is room.
    Row(Vec<String>, String),
}

impl<'a> Shown<'a> {
    pub fn new(look: Look, rec: &'a EnvRecord) -> Shown<'a> {
        let router = Router::Missing(None);
        Shown { look, rec, needs: None, router, takes: false, routed: vec![], responds: vec![], waits: RouteChanges::default(), every_route: false }
    }

    pub fn approvals(&self) -> Vec<String> {
        self.wrapped(self.needs.unwrap_or(NONE))
    }

    pub fn grants(&self) -> Vec<String> {
        let grants = line(&self.rec.config.grants.join(", "));
        self.wrapped(if grants.is_empty() { NONE } else { &grants })
    }

    pub fn routes(&self) -> Vec<String> {
        let (config, router) = (&self.rec.config.routes, self.rec.config.routes.get(ROUTER));
        let is_route = |key: &str| key != ROUTER && !is_schedule_key(key);
        let routed = |key: &str| self.routed.iter().find(|x| x.route == key);
        let row = |key: &str, f: &str, x: Option<&Routed>| Line::Row(vec![line(key), line(f), self.when(key)], self.notes(key, x));
        let mut lines: Vec<Line> = config.iter().filter(|(key, _)| is_route(key)).map(|(key, f)| row(key, f, None)).collect();
        let gone = self.waits.removed.iter().filter(|key| is_route(key) && routed(key).is_none());
        lines.extend(gone.map(|key| row(key, "", None)));

        let served = self.rec.entries.keys().filter(|key| is_route(key) && !config.contains_key(*key)).filter_map(|key| routed(key));
        let (live, left): (Vec<&Routed>, Vec<&Routed>) = served.partition(|x| Some(&x.router) == router);
        let under = |x: &&Routed| Line::Row(vec![line(&x.route), line(&x.handler), String::new()], self.notes(&x.route, Some(x)));
        if let Some(name) = router {
            let (from, when) = (line(name), self.when(ROUTER));
            if live.len() > LONG_ROUTES && !self.every_route {
                lines.push(Line::Head(format!("{} from {from}, `shadow env show {} --routes` lists them", live.len(), quoted(&self.rec.env))));
            } else {
                lines.push(Line::Head(format!("from {from}{}{when}", if when.is_empty() { "" } else { "  " })));
                lines.extend(live.iter().map(under));
            }
        }
        // Those that the next promote takes away, for their router isn't asked any more.
        for (i, x) in left.iter().enumerate() {
            if i == 0 || left[i - 1].router != x.router {
                lines.push(Line::Head(format!("from {}, {}", line(&x.router), self.look.yellow("until the next promote"))));
            }
            lines.push(under(x));
        }
        if lines.is_empty() { self.no_routes() } else { self.laid_out(lines) }
    }

    fn no_routes(&self) -> Vec<String> {
        let env = &self.rec.env;
        if let (Router::Is(name), true) = (&self.router, self.takes) {
            let next = if self.rec.ns.is_none() { "first" } else { "next" };
            return self.wrapped(&format!("{NONE} yet: the {next} promote takes those of `{name}`"));
        }
        let help = self.wrapped(&format!("help: {}", self.router.help(Some(env))));
        [
            self.wrapped(&format!("{NONE}: {}", self.router.why())),
            help.iter().map(|l| l.replacen("help:", &format!("{}:", self.look.cyan("help")), 1)).collect(),
        ]
        .concat()
    }

    pub fn schedules(&self) -> Vec<String> {
        let config = self.rec.config.routes.iter().map(|(key, f)| (key, f.as_str()));
        let all = config.chain(self.waits.removed.iter().map(|key| (key, "")));
        let row =
            |(key, f): (&String, &str)| split_key(key).map(|(name, when)| Line::Row(vec![line(name), line(when), line(f), self.when(key)], String::new()));
        self.laid_out(all.filter_map(row).collect())
    }

    /// By name: where each may go and who brought it, never a value.
    pub fn secrets(&self) -> Vec<String> {
        secret_rows(&self.look, refs_of(self.rec).iter().map(|(name, s)| (vec![], name.as_str(), s)))
    }

    pub fn limits(&self) -> Vec<String> {
        limits::told(&self.rec.config).iter().flat_map(|l| self.wrapped(l)).collect()
    }

    /// The one before first, as `shadow rollback` goes back to that. A version is there again for
    /// each change of its routes.
    pub fn rollback(&self) -> Vec<String> {
        let called = |h: &String| if Some(h) == self.rec.ns.as_ref() { "its earlier routes".into() } else { self.look.version(h) };
        self.way("rollback", self.rec.history.iter().rev().map(called).collect())
    }

    /// The versions that it was rolled back from.
    pub fn forward(&self) -> Vec<String> {
        self.way("forward", self.rec.rolled_back.iter().rev().map(|h| self.look.version(h)).collect())
    }

    fn way(&self, command: &str, to: indexmap::IndexSet<String>) -> Vec<String> {
        if to.is_empty() {
            return vec![];
        }
        let command = format!("shadow {command} {}", quoted(&self.rec.env));
        let to = self.look.names(&to.into_iter().collect::<Vec<_>>(), 5 + width(&command));
        vec![format!("to {to}  {}", self.look.dim(&command))]
    }

    /// What the next promote does to a route or a schedule. Nothing runs before the first one.
    fn when(&self, key: &str) -> String {
        let has = |of: &[String]| of.iter().any(|k| k == key);
        let does = match () {
            _ if self.rec.ns.is_none() => return String::new(),
            _ if has(&self.waits.added) => "starts",
            _ if has(&self.waits.removed) => "stops",
            _ if has(&self.waits.changed) => "changes",
            _ => return String::new(),
        };
        self.look.yellow(&format!("{does} at the next promote"))
    }

    /// What stands before a route's function, what it reads of a request, and its settings.
    fn notes(&self, route: &str, x: Option<&Routed>) -> String {
        let reads = x.map(|x| x.reads.join(", ")).filter(|r| !r.is_empty()).map(|r| format!("reads {r}"));
        let through = self.responds.iter().filter(|r| r.route == route).map(|r| format!("answers through {}", r.impls.join(", ")));
        let (chain, settings) = x.map(|x| (x.chain.clone(), x.settings.clone())).unwrap_or_default();
        line(&chain.into_iter().chain(reads).chain(settings).chain(through).collect::<Vec<_>>().join(", "))
    }

    fn laid_out(&self, lines: Vec<Line>) -> Vec<String> {
        const LEAST: usize = 20;
        let cells = |l: &Line| if let Line::Row(cells, _) = l { Some(cells.clone()) } else { None };
        let mut rows: Vec<Vec<String>> = lines.iter().filter_map(cells).collect();
        let before: usize = widths(&rows).iter().filter(|w| **w > 0).map(|w| w + 2).sum();
        let room = self.look.columns.map_or(usize::MAX, |c| c.saturating_sub(before).max(LEAST));
        let notes = lines.iter().filter_map(|l| if let Line::Row(_, notes) = l { Some(notes) } else { None });
        rows.iter_mut().zip(notes).for_each(|(row, notes)| row.push(self.look.dim(&cut(notes, room))));
        let rows = table(&rows);
        let mut rows = rows.lines().map(str::to_string);
        lines.into_iter().filter_map(|l| if let Line::Head(says) = l { Some(says) } else { rows.next() }).collect()
    }

    fn wrapped(&self, s: &str) -> Vec<String> {
        wrap(s, self.look.columns.map_or(usize::MAX, |c| c.max(20)))
    }
}

/// Secrets, each with where it may go, who brought it and when. `before`: cells in front of them.
pub fn secret_rows<'a>(look: &Look, all: impl Iterator<Item = (Vec<String>, &'a str, &'a SecretRef)>) -> Vec<String> {
    let by = |s: &SecretRef| look.dim(&format!("{}, {}", look.who(&s.by), look.ago(&iso(s.at))));
    let rows: Vec<Vec<String>> = all.map(|(before, name, s)| [before, vec![line(name), places(&s.allowed), by(s)]].concat()).collect();
    table(&rows).lines().map(str::to_string).collect()
}

/// Who changed it last, and who approved that. `revoked`: why the key that signed it no longer
/// counts. It stays what it was, whoever has the key now, so people hear of it.
pub fn by_whom(look: &Look, r: &EnvRecord, revoked: Option<&str>) -> Vec<String> {
    let approved: indexmap::IndexSet<String> = r.approvals.iter().flatten().map(|a| look.who(&a.principal)).collect();
    let approved = if approved.is_empty() { String::new() } else { format!(", approved by {}", list(&approved.into_iter().collect::<Vec<_>>())) };
    let who = look.who(&r.signer);
    let revoked = revoked.map(|why| format!("  the key of {who} was revoked since: {why}"));
    [look.dim(&format!("  last changed by {who}{approved}"))].into_iter().chain(revoked).collect()
}

/// How to give an environment the secrets of the one it is made like: they are sealed to that one.
pub fn its_own_secrets(env: &str, other: &EnvRecord) -> Vec<String> {
    let set: Vec<String> = refs_of(other).iter().map(|(name, s)| to_set(env, name, &s.allowed)).collect();
    let says = format!("{NONE}: those of {0} stay with {0}. The same for {env}:", other.env);
    if set.is_empty() { set } else { [vec![says], set].concat() }
}
