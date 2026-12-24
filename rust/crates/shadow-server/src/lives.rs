//! The live views that are open on this server (live.rs has what one does at each step). A view goes on for a while when
//! its connection is lost: in a tunnel, from one network to another, when a proxy starts again. It hears of what it
//! follows meanwhile, and its browser comes back to the same model.
//!
//! Whoever comes back has to have the view's key, which was sent over the first connection and nowhere else. And the route
//! has to give them the same view: the same functions with the same values in them. So somebody who signed out meanwhile,
//! or in as another user, gets a view of their own.

use crate::events::{Mailbox, Subscription};
use crate::line::{Heard, Line, close_msg, too_large};
use crate::live::{LiveIo, LiveSession, Step, SubChange};
use crate::server::{Held, Outcome, Req, ServerIo, State, follow, keeps_model, policy_of, stopped};
use crate::wire::{LiveSpec, StreamSpec};
use rand::RngCore;
use shadow_core::hash::short_hash;
use shadow_core::log::{Level, Line as LogLine};
use shadow_deploy::records::EnvRecord;
use shadow_runtime::eval::rt_error;
use shadow_runtime::value::same_function;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

/// How long a view whose connection was lost waits for its browser.
pub const WAITS: Duration = Duration::from_secs(5 * 60);
/// How long a browser that comes back has to say which view it had.
const FIRST_WORD: Duration = Duration::from_secs(10);
/// The script adds this to the address when it comes back. The key follows over the socket, so no log ever has it.
const BACK: &str = "live-back=1";
/// The script looks for another connection when it hasn't heard this for a while.
const BEAT: &str = r#"{"t":"beat"}"#;

/// The page's own address, when a browser asks for it to come back to the view it had there.
pub(crate) fn comes_back(uri: &str) -> Option<String> {
    let own = uri.strip_suffix(BACK)?;
    own.strip_suffix(['?', '&']).map(String::from)
}

/// A browser that opened a live view: its connection, what it asked for, and what the route gave it.
pub(crate) struct Visit {
    pub(crate) line: Line,
    pub(crate) req: Req,
    pub(crate) spec: LiveSpec,
    /// What the page may load and who may frame it. A browser goes by the one that the page came with.
    pub(crate) policy: Option<String>,
    pub(crate) rec: Arc<EnvRecord>,
    pub(crate) route: String,
}

/// A browser at the door of a view that it had before.
struct Return {
    visit: Visit,
    /// The render that it shows.
    shown: u64,
    /// Gets the visit back if the view isn't theirs any more.
    refused: oneshot::Sender<Visit>,
}

/// The views that run here, by their keys.
#[derive(Default)]
pub(crate) struct Lives(Mutex<Running>);

#[derive(Default)]
struct Running {
    doors: HashMap<String, mpsc::UnboundedSender<Return>>,
    /// The keys of those without a connection, in the order in which they lost it.
    waiting: BTreeMap<u64, String>,
    tickets: u64,
}

impl Lives {
    fn begin(&self, key: &str) -> mpsc::UnboundedReceiver<Return> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.0.lock().unwrap().doors.insert(key.into(), tx);
        rx
    }

    fn door(&self, key: &str) -> Option<mpsc::UnboundedSender<Return>> {
        self.0.lock().unwrap().doors.get(key).cloned()
    }

    fn waits(&self, key: &str) -> u64 {
        let mut l = self.0.lock().unwrap();
        l.tickets += 1;
        let ticket = l.tickets;
        l.waiting.insert(ticket, key.into());
        ticket
    }

    fn goes_on(&self, ticket: u64) {
        self.0.lock().unwrap().waiting.remove(&ticket);
    }

    fn end(&self, key: &str, ticket: Option<u64>) {
        let mut l = self.0.lock().unwrap();
        l.doors.remove(key);
        if let Some(t) = ticket {
            l.waiting.remove(&t);
        }
    }

    /// A view that waits takes a place as an open stream does, until one needs it: then those that have waited longest go,
    /// until `most` places are enough.
    pub(crate) fn make_room(&self, open: usize, most: usize) {
        let mut l = self.0.lock().unwrap();
        while open + l.waiting.len() > most
            && let Some((_, key)) = l.waiting.pop_first()
        {
            l.doors.remove(&key);
        }
    }
}

/// Serves a live view to a browser, or lets it go on with the one that it had.
pub(crate) async fn serve(st: Arc<State>, mut visit: Visit, back: bool) {
    visit.line.sign = Some(Message::Text(BEAT.into()));
    let visit = if back { come_back(&st, visit).await } else { Some(visit) };
    if let Some(visit) = visit {
        st.make_room();
        run(st, visit).await;
    }
}

/// None: the view that this browser had goes on there.
async fn come_back(st: &Arc<State>, mut visit: Visit) -> Option<Visit> {
    let said = match tokio::time::timeout(FIRST_WORD, visit.line.hear()).await {
        Ok(Heard::Text(said)) => said,
        Ok(Heard::Closed | Heard::Lost) => return None,
        _ => return Some(visit),
    };
    let said: serde_json::Value = serde_json::from_str(&said).unwrap_or_default();
    let (Some(key), Some(shown)) = (said["k"].as_str(), said["v"].as_u64()) else { return Some(visit) };
    let Some(door) = st.lives.door(key) else { return Some(visit) };
    let (refused, answer) = oneshot::channel();
    match door.send(Return { visit, shown, refused }) {
        Ok(()) => answer.await.ok(),
        Err(gone) => Some(gone.0.visit),
    }
}

async fn run(st: Arc<State>, visit: Visit) {
    let mut key = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut key);
    let key = hex::encode(key);
    let mut door = st.lives.begin(&key);
    let (events, mut event) = Mailbox::new();
    let (steps, mut step) = mpsc::unbounded_channel::<Step>();
    let mut stop = st.stop.subscribe();
    let mut held = st.held.subscribe();
    // Another version may have come since the route gave this view.
    held.mark_changed();
    let mut view = View {
        given: (visit.spec.clone(), visit.rec.clone()),
        session: Some(LiveSession::new(visit.spec, key.clone())),
        st: st.clone(),
        key,
        route: visit.route,
        req: visit.req,
        rec: visit.rec,
        policy: visit.policy,
        outdated: false,
        line: Some(visit.line),
        waits: None,
        events,
        steps,
        topics: HashMap::new(),
        timers: HashMap::new(),
        tasks: HashMap::new(),
    };
    // One step at a time, in order.
    let mut on = view.step(Step::Start).await;
    while on {
        let until = view.waits.map(|(until, _)| until);
        on = tokio::select! {
            heard = async { match &mut view.line { Some(line) => line.hear().await, None => std::future::pending().await } } => match heard {
                Heard::Text(t) => view.step(Step::Receive(t)).await,
                Heard::Binary(_) => view.close(1003, "a live view takes text messages"),
                Heard::Has(v) => view.has(v).await,
                Heard::TooLarge => {
                    view.say(too_large());
                    false
                }
                // The page was closed, or the reader went somewhere else.
                Heard::Closed => false,
                Heard::Lost => view.wait(),
            },
            Some(e) = event.recv() => view.step(Step::Topic(format!("topic:{}", e.it.topic), e.it.data.to_string())).await,
            Some(s) = step.recv() => view.step(s).await,
            Ok(()) = held.changed() => {
                let now = held.borrow_and_update().clone();
                view.move_to(now).await
            }
            came = door.recv() => match came {
                // Whoever comes back was given a view by the version that is served now.
                Some(r) => {
                    let now = held.borrow_and_update().clone();
                    view.move_to(now).await;
                    view.take_up(r).await
                }
                // Another stream needs the place.
                None if view.line.is_none() => false,
                // Its browser was back before that was heard.
                None => {
                    door = st.lives.begin(&view.key);
                    true
                }
            },
            _ = async { match until { Some(t) => tokio::time::sleep_until(t).await, None => std::future::pending().await } } => false,
            _ = stopped(&mut stop) => view.close(1001, "server stopping"),
        };
    }
    st.lives.end(&view.key, view.waits.map(|(_, ticket)| ticket));
    for (_, t) in view.timers.into_iter().chain(view.tasks) {
        t.abort();
    }
    // Whoever was at the door by now gets a view of their own.
    door.close();
    while let Ok(r) = door.try_recv() {
        let _ = r.refused.send(r.visit);
    }
}

struct View {
    st: Arc<State>,
    key: String,
    route: String,
    /// The request that opened it, or that came back to it last. The route is asked again with it.
    req: Req,
    rec: Arc<EnvRecord>,
    /// What the route gave its browser when that was here first, or when it came back last, and the version that gave it.
    given: (LiveSpec, Arc<EnvRecord>),
    policy: Option<String>,
    /// The version that is served now has no use for this model. The page was told to load again.
    outdated: bool,
    /// None only while a step runs.
    session: Option<LiveSession>,
    line: Option<Line>,
    /// Without a connection: until when it waits for one, and its ticket in [Lives].
    waits: Option<(Instant, u64)>,
    events: Mailbox,
    steps: mpsc::UnboundedSender<Step>,
    topics: HashMap<String, Subscription>,
    timers: HashMap<String, JoinHandle<()>>,
    tasks: HashMap<String, JoinHandle<()>>,
}

/// Each of these says whether the view goes on.
impl View {
    fn say(&self, m: Message) {
        if let Some(line) = &self.line {
            line.out.send(m);
        }
    }

    fn close(&self, code: u16, why: &str) -> bool {
        self.say(close_msg(code, why));
        false
    }

    async fn has(&mut self, v: u64) -> bool {
        let waits = self.session.as_mut().is_some_and(|s| s.has(v));
        !waits || self.step(Step::More).await
    }

    /// The connection is lost.
    fn wait(&mut self) -> bool {
        if let Some(line) = self.line.take() {
            line.cut();
        }
        let Some(session) = self.session.as_mut().filter(|s| s.drawn() > 0 && !self.outdated) else { return false };
        session.unseen = true;
        self.waits = Some((Instant::now() + self.st.live_waits, self.st.lives.waits(&self.key)));
        true
    }

    /// Its browser is back, with a new connection. The server may not have noticed that the one before is gone.
    async fn take_up(&mut self, r: Return) -> bool {
        if !self.is_for(&r.visit).await {
            self.st.log.info(format!("{} live view starts anew: its route gives another view than before the connection was lost", self.route));
            let _ = r.refused.send(r.visit);
            return false;
        }
        if let Some(line) = self.line.replace(r.visit.line) {
            line.cut();
        }
        if let Some((_, ticket)) = self.waits.take() {
            self.st.lives.goes_on(ticket);
        }
        self.req = r.visit.req;
        self.given = (r.visit.spec, r.visit.rec);
        self.step(Step::Back(r.shown)).await
    }

    /// Whether the route gives this browser the view that runs here. If something that it read for the view is another by now,
    /// the answer is no: that may be the session of somebody who signed out. The request from before would get the view of a
    /// guest then, as this one does, so asking the route again with that says nothing.
    async fn is_for(&self, visit: &Visit) -> bool {
        let Some(session) = &self.session else { return false };
        let here = !self.outdated && visit.rec.ns == self.rec.ns && visit.policy == self.policy;
        if !here || !self.same(&session.spec, &visit.spec).await {
            return false;
        }
        // A promote that moved the view here did ask with the request from before.
        let (given, rec) = &self.given;
        rec.ns == self.rec.ns
            || match self.ask(Some(rec), &visit.req).await {
                Some(spec) => self.same(given, &spec).await,
                None => false,
            }
    }

    async fn same(&self, a: &LiveSpec, b: &LiveSpec) -> bool {
        let (a, b) = (a.clone(), b.clone());
        let subs = |a: &LiveSpec, b: &LiveSpec| match (&a.subs, &b.subs) {
            (Some(a), Some(b)) => same_function(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let same = move || same_function(&a.init, &b.init) && same_function(&a.update, &b.update) && same_function(&a.view, &b.view) && subs(&a, &b);
        self.st.pool.run(same).await.unwrap_or(false)
    }

    /// What the route gives this request in a version that was served before, or in the one that is served now. None if that is
    /// no live view on a page with the same policy.
    async fn ask(&self, version: Option<&Arc<EnvRecord>>, req: &Req) -> Option<LiveSpec> {
        match self.st.answer_on(version.cloned(), req.again(), true).await {
            Ok(Outcome::Stream { spec: StreamSpec::Live(spec), headers, rec, .. }) => {
                (policy_of(&headers) == self.policy && version.is_none_or(|v| v.ns == rec.ns)).then_some(spec)
            }
            _ => None,
        }
    }

    /// A promote moves the view to the new version. If update still takes the same model and message types, and the page keeps
    /// its policy, the model carries over and the browser gets only what the new view changed. Otherwise the page is loaded
    /// again and starts from init.
    async fn move_to(&mut self, now: Option<Held>) -> bool {
        let Some(now) = now.filter(|n| n.rec.ns.is_some() && n.rec.ns != self.rec.ns) else { return true };
        let was = std::mem::replace(&mut self.rec, now.rec.clone());
        let next = self.ask(None, &self.req).await;
        let keeps = match (&self.session, &next) {
            (Some(s), Some(next)) => {
                let (before, after, defs) = (s.spec.clone(), next.clone(), self.st.defs.clone());
                self.st.pool.run(move || keeps_model(&defs, &before, &after)).await.unwrap_or(false)
            }
            _ => false,
        };
        self.outdated = !keeps;
        let Some(spec) = next.filter(|_| keeps) else {
            self.say(Message::Text(r#"{"t":"reload"}"#.into()));
            return self.line.is_some();
        };
        let version = |rec: &EnvRecord| short_hash(rec.ns.as_deref().unwrap_or_default());
        self.st.log.info(format!("{} live view moved from {} to {}, keeping its model", self.route, version(&was), version(&self.rec)));
        self.step(Step::Swap(spec)).await
    }

    fn io(&self) -> ServerIo {
        ServerIo { st: self.st.clone(), rec: self.rec.clone(), route: self.route.clone(), out: Default::default() }
    }

    /// Runs one step in an evaluation coroutine.
    async fn step(&mut self, step: Step) -> bool {
        let Some(mut session) = self.session.take() else { return false };
        let io = self.io();
        let ran = self.st.pool.run(move || {
            session.run(&io, step);
            (session, io.out.into_inner())
        });
        match ran.await {
            Ok((mut session, said)) => {
                for m in said {
                    self.say(Message::Text(m));
                }
                if let Some(line) = &mut self.line {
                    line.drawn(session.drawn());
                }
                let changes = std::mem::take(&mut session.changes);
                self.session = Some(session);
                for c in changes {
                    self.change(c).await;
                }
                true
            }
            Err(e) => {
                self.st.log.write(LogLine::new(Level::Error, format!("{} live view stopped: {e}", self.route)).with("route", self.route.as_str()));
                self.close(1011, "internal error")
            }
        }
    }

    /// Starts or stops what the model asks for.
    async fn change(&mut self, c: SubChange) {
        match c {
            SubChange::Topic { key, topic } => {
                if let Some(s) = follow(&self.st, &topic, &self.events, None).await {
                    self.topics.insert(key, s);
                }
            }
            SubChange::Every { key, ms } => {
                let (steps, k) = (self.steps.clone(), key.clone());
                let t = tokio::spawn(async move {
                    let mut iv = tokio::time::interval(Duration::from_millis(ms));
                    iv.tick().await;
                    loop {
                        iv.tick().await;
                        if steps.send(Step::Every(k.clone())).is_err() {
                            break;
                        }
                    }
                });
                if let Some(old) = self.timers.insert(key, t) {
                    old.abort();
                }
            }
            SubChange::Task { key, run, work } => {
                // Its own coroutine, so the page keeps answering while it runs.
                let (io, steps, k, pool) = (self.io(), self.steps.clone(), key.clone(), self.st.pool.clone());
                let t = tokio::spawn(async move {
                    let out = pool.run(move || io.apply(&work, vec![])).await.unwrap_or_else(|e| Err(rt_error("runtime", e)));
                    let _ = steps.send(Step::Task(k, run, out));
                });
                if let Some(old) = self.tasks.insert(key, t) {
                    old.abort();
                }
            }
            SubChange::Stop { key } => {
                self.topics.remove(&key);
                for t in [self.timers.remove(&key), self.tasks.remove(&key)].into_iter().flatten() {
                    t.abort();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_of_a_browser_that_comes_back() {
        for (uri, own) in [("/shop?live-back=1", "/shop"), ("/shop?q=a&live-back=1", "/shop?q=a"), ("/live-back=1?live-back=1", "/live-back=1")] {
            assert_eq!(comes_back(uri).as_deref(), Some(own));
        }
        for uri in ["/shop", "/shop?q=a", "/live-back=1", "/shop?live-back=1&q=a", "/shop?q=live-back=1", "/shop?live-back=12"] {
            assert_eq!(comes_back(uri), None, "{uri}");
        }
    }
}
