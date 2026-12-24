//! Live views: The Elm Architecture, run by the server.
//!
//! A GET renders the first view as a plain page. The page's live script then opens a
//! WebSocket to the same URL, and the server keeps the model for that connection:
//! init() -> model once; view(model) -> Html<msg> after every change (only what changed
//! is sent); update(model, msg) -> model for every event the browser sends.
//!
//! Events are capabilities: each `on:click={Add}` is sent as a number that names a
//! handler of a recent render, and the server looks the message up in its own table.
//!
//! The session here is plain data and synchronous; the server (lives.rs) runs each step in an
//! evaluation coroutine and starts and stops the subscriptions it asks for.

use crate::wire::LiveSpec;
use serde_json::{Value as J, json};
use shadow_runtime::eval::{Error, check_size, rt_error};
use shadow_runtime::island::TAG;
use shadow_runtime::router::bytes_text;
use shadow_runtime::value::{Value, stringify, utf16_len};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

/// A node as the browser builds it: text, or [tag, attributes, children].
#[derive(Clone, PartialEq, Debug)]
pub enum LNode {
    Text(String),
    El(String, Vec<(String, String)>, Vec<LNode>),
}

impl LNode {
    pub fn to_json(&self) -> J {
        match self {
            LNode::Text(s) => J::String(s.clone()),
            LNode::El(t, a, c) => json!([t, a.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(), nodes_json(c)]),
        }
    }
    fn key(&self) -> Option<&str> {
        match self {
            LNode::Text(_) => None,
            LNode::El(_, a, _) => a.iter().find(|(k, _)| k == "key").map(|(_, v)| v.as_str()),
        }
    }
}

pub fn nodes_json(ns: &[LNode]) -> J {
    J::Array(ns.iter().map(LNode::to_json).collect())
}

/// One change to the page, by path (child indexes from the app's root element).
#[derive(Debug, PartialEq)]
pub enum Op {
    Text(Vec<usize>, String),
    Replace(Vec<usize>, LNode),
    Attr(Vec<usize>, String, Option<String>),
    Append(Vec<usize>, Vec<LNode>),
    Keep(Vec<usize>, usize),
    Keyed(Vec<usize>, Vec<KeyedChild>),
}

#[derive(Debug, PartialEq)]
pub enum KeyedChild {
    Old(usize),
    New(LNode),
}

impl Op {
    fn to_json(&self) -> J {
        match self {
            Op::Text(p, t) => json!(["t", p, t]),
            Op::Replace(p, n) => json!(["r", p, n.to_json()]),
            Op::Attr(p, k, v) => json!(["a", p, k, v]),
            Op::Append(p, ns) => json!(["p", p, nodes_json(ns)]),
            Op::Keep(p, n) => json!(["x", p, n]),
            Op::Keyed(p, spec) => json!([
                "k",
                p,
                spec.iter()
                    .map(|s| match s {
                        KeyedChild::Old(i) => json!(i),
                        KeyedChild::New(n) => n.to_json(),
                    })
                    .collect::<Vec<_>>()
            ]),
        }
    }
}

/// An event of a render: what it sends, and the Html.map functions its message goes through (innermost first).
#[derive(Clone)]
pub struct Bound {
    pub h: Value,
    pub maps: Vec<Value>,
}

/// The deepest elements may nest in a live view: the browser's copy is built, compared and sent
/// level by level. Fragments and `Html.map` add no level, so they may nest as deep as they like.
pub const MAX_ELEMENT_DEPTH: usize = 512;

/// Lay out a view for the browser: fragments flattened, neighbouring text joined (as the
/// DOM would), and each event given a number, written in the `live-on` attribute. None when
/// elements nest past [MAX_ELEMENT_DEPTH].
pub fn layout(n: &Value) -> Option<(Vec<LNode>, HashMap<usize, Bound>)> {
    struct L {
        /// In an island (`Island.of`): its events are heard in the browser, not here.
        apart: bool,
        next: usize,
        handlers: HashMap<usize, Bound>,
    }
    fn go(l: &mut L, x: &Value, maps: Rc<Vec<Value>>, into: &mut Vec<LNode>, depth: usize) -> Option<()> {
        // Fragments and maps wait on a list: a view built by recursion nests them as deep as it
        // has rows. Only an element's children recurse.
        let mut next = vec![(x, maps)];
        while let Some((x, maps)) = next.pop() {
            match x {
                Value::Text(s) => {
                    if s.is_empty() {
                        continue;
                    }
                    if let Some(LNode::Text(last)) = into.last_mut() {
                        last.push_str(s);
                    } else {
                        into.push(LNode::Text(s.to_string()));
                    }
                }
                Value::List(xs) => next.extend(xs.iter().rev().map(|c| (c, maps.clone()))),
                Value::Obj(f) => {
                    if f.contains_key("page") {
                        next.push((f.get("body").unwrap_or(&Value::Unit), maps));
                        continue;
                    }
                    if let Some(m) = f.get("map") {
                        let mut inner = vec![m.clone()];
                        inner.extend(maps.iter().cloned());
                        next.push((f.get("c").unwrap_or(&Value::Unit), Rc::new(inner)));
                        continue;
                    }
                    if depth >= MAX_ELEMENT_DEPTH {
                        return None;
                    }
                    let tag = f.get("e").and_then(|e| e.as_str()).unwrap_or_default().to_string();
                    let mut a: Vec<(String, String)> = f
                        .get("a")
                        .and_then(|a| a.as_list())
                        .unwrap_or_default()
                        .iter()
                        .map(|kv| {
                            let kv = kv.as_list().unwrap_or_default();
                            (
                                kv.first().and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                                kv.get(1).and_then(|x| x.as_str()).unwrap_or_default().to_string(),
                            )
                        })
                        .collect();
                    if let Some(on) = f.get("on").and_then(|o| o.as_list()).filter(|_| !l.apart)
                        && !on.is_empty()
                    {
                        let ids: Vec<String> = on
                            .iter()
                            .map(|p| {
                                let p = p.as_list().unwrap_or_default();
                                let id = l.next;
                                l.next += 1;
                                l.handlers.insert(id, Bound { h: p.get(1).cloned().unwrap_or_default(), maps: maps.to_vec() });
                                format!("{}:{id}", p.first().and_then(|x| x.as_str()).unwrap_or_default())
                            })
                            .collect();
                        a.push(("live-on".into(), ids.join(" ")));
                    }
                    let mut kids = Vec::new();
                    let around = l.apart;
                    l.apart |= tag == TAG;
                    for c in f.get("c").and_then(|c| c.as_list()).unwrap_or_default() {
                        go(l, c, maps.clone(), &mut kids, depth + 1)?;
                    }
                    l.apart = around;
                    into.push(LNode::El(tag, a, kids));
                }
                _ => {}
            }
        }
        Some(())
    }
    let mut l = L { apart: false, next: 0, handlers: HashMap::new() };
    let mut nodes = Vec::new();
    go(&mut l, n, Rc::default(), &mut nodes, 0)?;
    Some((nodes, l.handlers))
}

fn unique_keys(ns: &[LNode]) -> bool {
    let mut seen = HashSet::new();
    ns.iter().all(|n| n.key().is_some_and(|k| seen.insert(k)))
}

/// What to change to turn one list of children into another. Children that all have a
/// `key` attribute are matched by key, so a row keeps its element when rows move.
pub fn diff_children(a: &[LNode], b: &[LNode], path: &[usize], ops: &mut Vec<Op>) {
    if !a.is_empty() && !b.is_empty() && unique_keys(a) && unique_keys(b) {
        let at: HashMap<&str, usize> = a.iter().enumerate().map(|(i, n)| (n.key().unwrap_or_default(), i)).collect();
        let spec: Vec<Option<usize>> = b.iter().map(|n| at.get(n.key().unwrap_or_default()).copied()).collect();
        let moved = spec.len() != a.len() || spec.iter().enumerate().any(|(i, s)| *s != Some(i));
        if moved {
            ops.push(Op::Keyed(
                path.to_vec(),
                spec.iter()
                    .zip(b)
                    .map(|(s, n)| match s {
                        Some(i) => KeyedChild::Old(*i),
                        None => KeyedChild::New(n.clone()),
                    })
                    .collect(),
            ));
        }
        for (i, n) in b.iter().enumerate() {
            if let Some(s) = spec[i] {
                let mut p = path.to_vec();
                p.push(i);
                diff_node(&a[s], n, &p, ops);
            }
        }
        return;
    }
    let m = a.len().min(b.len());
    for i in 0..m {
        let mut p = path.to_vec();
        p.push(i);
        diff_node(&a[i], &b[i], &p, ops);
    }
    if b.len() > m {
        ops.push(Op::Append(path.to_vec(), b[m..].to_vec()));
    } else if a.len() > m {
        ops.push(Op::Keep(path.to_vec(), m));
    }
}

fn diff_node(a: &LNode, b: &LNode, path: &[usize], ops: &mut Vec<Op>) {
    match (a, b) {
        (LNode::Text(x), LNode::Text(y)) => {
            if x != y {
                ops.push(Op::Text(path.to_vec(), y.clone()));
            }
        }
        (LNode::El(ta, aa, ca), LNode::El(tb, ab, cb)) => {
            if ta != tb || a.key() != b.key() {
                ops.push(Op::Replace(path.to_vec(), b.clone()));
                return;
            }
            // An island draws itself. One that starts with something else is another one.
            if ta == TAG {
                if aa != ab {
                    ops.push(Op::Replace(path.to_vec(), b.clone()));
                }
                return;
            }
            // As a Map: the last of a repeated name wins, in first-seen order.
            let as_map = |xs: &[(String, String)]| {
                let mut m: indexmap::IndexMap<String, String> = indexmap::IndexMap::new();
                for (k, v) in xs {
                    m.insert(k.clone(), v.clone());
                }
                m
            };
            let old = as_map(aa);
            let now = as_map(ab);
            for (k, v) in &now {
                if old.get(k) != Some(v) {
                    ops.push(Op::Attr(path.to_vec(), k.clone(), Some(v.clone())));
                }
            }
            for k in old.keys() {
                if !now.contains_key(k) {
                    ops.push(Op::Attr(path.to_vec(), k.clone(), None));
                }
            }
            diff_children(ca, cb, path, ops);
        }
        _ => ops.push(Op::Replace(path.to_vec(), b.clone())),
    }
}

/// How many renders' events stay valid: a click on a page a few changes old still means what it showed. A browser that is
/// that many behind gets no more until it has caught up.
const KEEP_RENDERS: u64 = 16;
/// The same for a browser that comes back, maybe more than once before the server hears of what was done there.
const KEEP_BEFORE: usize = 64;
/// The bytes of patches that are kept for a browser that comes back, or as many as the page has if that is more.
const KEEP_PATCHES: usize = 16 * 1024;
/// Sub.every waits at least this long between messages.
pub const MIN_EVERY_MS: u64 = 1000;

/// What a session needs from the server for one step.
pub trait LiveIo {
    /// Call a Shadowlang function value (init, update, view, a message function).
    fn apply(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error>;
    /// Send one JSON message to the browser.
    fn send(&self, text: String);
    /// Report a failure in user code: returns what to tell the user, the details go to the log.
    fn fail(&self, wher: &str, e: &Error) -> String;
    /// Decode a submitted form into the record on:submit asked for. Err: a message for the user.
    fn form(&self, fields: serde_json::Map<String, J>, dict: &Value) -> Result<Result<Value, String>, Error>;
}

/// A subscription the server should start or stop.
#[derive(Debug, Clone)]
pub enum SubChange {
    Topic {
        key: String,
        topic: String,
    },
    Every {
        key: String,
        ms: u64,
    },
    /// Run `work` once, with the route's grants, and come back with Step::Task.
    Task {
        key: String,
        run: u64,
        work: Value,
    },
    Stop {
        key: String,
    },
}

struct SubEntry {
    send: Value,
    /// Which run of a task this waits for: a key can go and come back before an answer is read.
    run: u64,
}

/// What a render hears, by the numbers that the page has for it.
type Events = HashMap<usize, Bound>;

/// What one browser has of a live view: its model, and the events of its recent renders.
pub struct LiveSession {
    pub model: Value,
    pub spec: LiveSpec,
    /// Goes to the browser with the first page. With it, it can come back when its connection was lost.
    key: String,
    /// Nobody is there to see it: the model goes on, and nothing is drawn.
    pub unseen: bool,
    v: u64,
    /// The newest render that the browser is known to have.
    got: u64,
    /// The browser is too far behind for another render. Once it isn't it gets all of the page (true), or what changed.
    owes: Option<bool>,
    nodes: Vec<LNode>,
    renders: BTreeMap<u64, Events>,
    /// The renders that a browser may have shown when its connection was lost. The events that it made then still have to
    /// come, and each of them makes another render.
    before: BTreeMap<u64, Events>,
    /// The last patches as they were sent, each from one render to the next. A lost connection may not have brought them.
    patches: VecDeque<String>,
    /// The browser's count of the last event handled, sent back with each render.
    ack: i64,
    subs: indexmap::IndexMap<String, SubEntry>,
    /// Tasks started so far.
    runs: u64,
    /// Subscriptions to start or stop, taken by the server after each step.
    pub changes: Vec<SubChange>,
}

/// One step of a session.
pub enum Step {
    Start,
    Receive(String),
    /// An event on a followed topic: the subscription's key and the event's data.
    Topic(String, String),
    /// A Sub.every timer fired.
    Every(String),
    /// A Sub.task's work ended: its key, which run it was, and what it gave back.
    Task(String, u64, Result<Value, Error>),
    /// Carry on with a new version's functions and the same model.
    Swap(LiveSpec),
    /// The browser is back after its connection was lost, and shows this render.
    Back(u64),
    /// The browser has caught up, and can get what it wasn't sent.
    More,
}

impl LiveSession {
    pub fn new(spec: LiveSpec, key: String) -> LiveSession {
        LiveSession {
            model: Value::Unit,
            spec,
            key,
            unseen: false,
            v: 0,
            got: 0,
            owes: None,
            nodes: vec![],
            renders: BTreeMap::new(),
            before: BTreeMap::new(),
            patches: VecDeque::new(),
            ack: 0,
            subs: indexmap::IndexMap::new(),
            runs: 0,
            changes: vec![],
        }
    }

    /// Run a step; a failure is reported to the browser and the session goes on.
    pub fn run(&mut self, io: &dyn LiveIo, step: Step) {
        let r = match step {
            Step::Start => self.start(io),
            Step::Receive(t) => self.receive(io, &t),
            Step::Topic(key, data) => match self.subs.get(&key).map(|e| e.send.clone()) {
                Some(f) => io.apply(&f, vec![Value::text(data)]).and_then(|m| self.dispatch(io, m)),
                None => Ok(()),
            },
            Step::Every(key) => match self.subs.get(&key).map(|e| e.send.clone()) {
                Some(m) => self.dispatch(io, m),
                None => Ok(()),
            },
            // A task's answer goes to `done` only if the model still asks for it.
            Step::Task(key, run, out) => match (self.subs.get(&key).filter(|e| e.run == run).map(|e| e.send.clone()), out) {
                (Some(done), Ok(v)) => io.apply(&done, vec![v]).and_then(|m| self.dispatch(io, m)),
                (Some(_), Err(e)) => Err(e),
                (None, _) => Ok(()),
            },
            Step::Swap(spec) => {
                self.spec = spec;
                self.show(io, false).and_then(|_| self.resubscribe(io))
            }
            Step::Back(shown) => {
                self.unseen = false;
                // The first of the patches that it hasn't got, if all of those are still here.
                let missed = self.v.checked_sub(shown).and_then(|n| self.patches.len().checked_sub(n as usize));
                let newest = if missed.is_some() { self.v } else { shown };
                self.before.append(&mut self.renders);
                self.before.retain(|r, _| *r <= newest);
                while self.before.len() > KEEP_BEFORE {
                    self.before.pop_first();
                }
                self.got = self.got.max(shown.min(self.v));
                // What it did meanwhile comes next, from the first event that isn't handled yet.
                io.send(json!({ "t": "back", "ack": self.ack }).to_string());
                for patch in missed.into_iter().flat_map(|n| self.patches.range(n..)) {
                    io.send(patch.clone());
                }
                self.draw(io, missed.is_none())
            }
            Step::More if self.owes.is_some() => self.show(io, false),
            Step::More => Ok(()),
        };
        if let Err(e) = r {
            io.send(json!({ "t": "error", "text": io.fail("live view", &e) }).to_string());
        }
    }

    /// The number of the last render. 0: there is none yet, so there is nothing to come back to.
    pub fn drawn(&self) -> u64 {
        self.v
    }

    /// The browser has this render. Whether it waits for more.
    pub fn has(&mut self, v: u64) -> bool {
        self.got = self.got.max(v.min(self.v));
        self.owes.is_some()
    }

    fn start(&mut self, io: &dyn LiveIo) -> Result<(), Error> {
        self.model = io.apply(&self.spec.init, vec![])?;
        self.show(io, true)?;
        self.resubscribe(io)
    }

    /// Ask subscriptions(model) what to follow now: start the new ones, stop the ones
    /// it no longer lists, and keep the rest running.
    fn resubscribe(&mut self, io: &dyn LiveIo) -> Result<(), Error> {
        // Without `subs` it follows nothing, whatever the version before followed.
        let want = match self.spec.subs.clone() {
            Some(subs) => io.apply(&subs, vec![self.model.clone()])?,
            None => Value::Unit,
        };
        let mut seen: HashSet<String> = HashSet::new();
        for sv in want.as_list().unwrap_or_default() {
            let Value::Ctor(c) = sv else { continue };
            let arg = c.a.first().cloned().unwrap_or_default();
            let send = c.a.get(1).cloned().unwrap_or_default();
            let (key, change) = match &*c.c {
                "Sub.topic" => {
                    let t = arg.as_str().unwrap_or_default().to_string();
                    (format!("topic:{t}"), SubChange::Topic { key: format!("topic:{t}"), topic: t })
                }
                "Sub.every" => {
                    let ms = arg.as_int().unwrap_or(MIN_EVERY_MS as i64).max(0) as u64;
                    (format!("every:{ms}"), SubChange::Every { key: format!("every:{ms}"), ms: ms.max(MIN_EVERY_MS) })
                }
                // Sub.task(key, work, done): started when its key appears, kept while it stays, stopped
                // (its answer dropped) when it goes. The entry keeps the `done` that came with the
                // work: a later one under this key may take another type.
                "Sub.task" => {
                    let k = format!("task:{}", arg.as_str().unwrap_or_default());
                    if seen.insert(k.clone()) && !self.subs.contains_key(&k) {
                        self.runs += 1;
                        let done = c.a.get(2).cloned().unwrap_or_default();
                        self.subs.insert(k.clone(), SubEntry { send: done, run: self.runs });
                        self.changes.push(SubChange::Task { key: k, run: self.runs, work: send });
                    }
                    continue;
                }
                _ => continue,
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            match self.subs.get_mut(&key) {
                Some(cur) => cur.send = send,
                None => {
                    self.subs.insert(key, SubEntry { send, run: 0 });
                    self.changes.push(change);
                }
            }
        }
        let gone: Vec<String> = self.subs.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        for k in gone {
            self.subs.shift_remove(&k);
            self.changes.push(SubChange::Stop { key: k });
        }
        Ok(())
    }

    /// Draws, if there is somebody to see it. A browser that is far behind would only fall further back: it gets the model as
    /// it is once it has caught up.
    fn show(&mut self, io: &dyn LiveIo, full: bool) -> Result<(), Error> {
        if self.unseen {
            return Ok(());
        }
        if self.v >= self.got + KEEP_RENDERS {
            self.owes = Some(full || self.owes == Some(true));
            return Ok(());
        }
        self.draw(io, full)
    }

    /// Render the model; send all of it, or only what changed since the last render.
    fn draw(&mut self, io: &dyn LiveIo, full: bool) -> Result<(), Error> {
        let mut full = self.owes.take() == Some(true) || full;
        let h = io.apply(&self.spec.view, vec![self.model.clone()])?;
        if h.tag() != Some("html") {
            return Err(rt_error("runtime", "view did not return Html"));
        }
        let n = h.field("n").unwrap_or(&Value::Unit);
        check_size(n, "a page's HTML")?;
        let Some((nodes, handlers)) = layout(n) else {
            return Err(rt_error("limit", format!("a live view's elements nest more than {MAX_ELEMENT_DEPTH} deep")));
        };
        let from = self.v;
        self.v += 1;
        let v = self.v;
        self.renders.insert(v, handlers);
        let got = self.got;
        self.renders.retain(|r, _| r + KEEP_RENDERS > got);
        let mut ops = Vec::new();
        if !full {
            diff_children(&self.nodes, &nodes, &[], &mut ops);
        }
        let page = nodes_json(&nodes);
        let ops_json = J::Array(ops.iter().map(Op::to_json).collect());
        // A patch bigger than the page is not worth it.
        let size = if full { 0 } else { utf16_len(&stringify(&page)) };
        if !full && utf16_len(&stringify(&ops_json)) > size {
            full = true;
        }
        self.nodes = nodes;
        let msg = if from == 0 {
            json!({ "t": "full", "v": v, "ack": self.ack, "k": self.key, "c": page })
        } else if full {
            json!({ "t": "full", "v": v, "ack": self.ack, "c": page })
        } else {
            json!({ "t": "patch", "from": from, "v": v, "ack": self.ack, "ops": ops_json })
        };
        let msg = stringify(&msg);
        if full {
            self.patches.clear();
        } else {
            self.patches.push_back(msg.clone());
            while self.patches.len() > KEEP_RENDERS as usize || self.patches.iter().map(String::len).sum::<usize>() > size.max(KEEP_PATCHES) {
                self.patches.pop_front();
            }
        }
        io.send(msg);
        Ok(())
    }

    /// Run update with a message, then show the new model. Failures keep the old model.
    fn dispatch(&mut self, io: &dyn LiveIo, msg: Value) -> Result<(), Error> {
        match io.apply(&self.spec.update, vec![self.model.clone(), msg]) {
            Ok(m) => self.model = m,
            Err(e) => {
                io.send(json!({ "t": "error", "text": io.fail("update", &e) }).to_string());
                return Ok(());
            }
        }
        self.show(io, false)?;
        self.resubscribe(io)
    }

    /// A message from the browser: an event, or a request to resend the page whole.
    fn receive(&mut self, io: &dyn LiveIo, text: &str) -> Result<(), Error> {
        let Ok(J::Object(m)) = serde_json::from_str::<J>(text) else { return Ok(()) };
        let t = m.get("t").and_then(|t| t.as_str());
        if t == Some("resync") {
            return self.show(io, true);
        }
        let (Some(J::Number(v)), Some(J::Number(id))) = (m.get("v"), m.get("id")) else { return Ok(()) };
        if t != Some("ev") {
            return Ok(());
        }
        if let Some(J::Number(n)) = m.get("n")
            && let Some(f) = n.as_f64()
            && f.fract() == 0.0
            && f.abs() <= 9007199254740991.0
        {
            self.ack = f as i64;
        }
        let as_index = |x: &serde_json::Number| x.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as u64);
        let from = as_index(v).unwrap_or(0);
        // Too old to trust: send the page as it is now.
        let Some(table) = self.renders.get(&from).or_else(|| self.before.get(&from)) else { return self.show(io, true) };
        let b = as_index(id).and_then(|i| table.get(&(i as usize))).cloned();
        if !self.before.contains_key(&from) {
            self.before.clear();
        }
        let Some(b) = b else { return Ok(()) };
        let kind = b.h.field("k").and_then(|k| k.as_str()).unwrap_or_default().to_string();
        let mut msg = match kind.as_str() {
            "msg" => b.h.field("v").cloned().unwrap_or_default(),
            "text" => {
                let Some(J::String(x)) = m.get("x") else { return Ok(()) };
                if x.len() > self.spec.limit {
                    return self.too_long(io);
                }
                io.apply(b.h.field("f").unwrap_or(&Value::Unit), vec![Value::text(x)])?
            }
            _ => {
                let Some((fields, size)) = form_fields(m.get("x")) else { return Ok(()) };
                if size > self.spec.limit {
                    return self.too_long(io);
                }
                let r = match io.form(fields, b.h.field("d").unwrap_or(&Value::Unit))? {
                    Ok(r) => r,
                    Err(text) => {
                        io.send(json!({ "t": "error", "text": text }).to_string());
                        return Ok(());
                    }
                };
                io.apply(b.h.field("f").unwrap_or(&Value::Unit), vec![r])?
            }
        };
        for f in &b.maps {
            msg = io.apply(f, vec![msg])?;
        }
        self.dispatch(io, msg)
    }

    /// What was typed or sent does nothing, so whoever did it is told.
    fn too_long(&self, io: &dyn LiveIo) -> Result<(), Error> {
        let text = format!("too long to be sent: this page takes {} of text at most", bytes_text(self.spec.limit as u64));
        io.send(json!({ "t": "error", "text": text }).to_string());
        Ok(())
    }
}

/// A submitted form as the browser sends it, and the bytes of text in it: field name to text, or to a list of texts where
/// the form has several of that name.
fn form_fields(x: Option<&J>) -> Option<(serde_json::Map<String, J>, usize)> {
    let Some(J::Object(o)) = x else { return None };
    let mut size = 0;
    for (k, v) in o {
        size += k.len();
        for one in v.as_array().map_or(std::slice::from_ref(v), Vec::as_slice) {
            size += one.as_str()?.len();
        }
    }
    Some((o.clone(), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(t: &str, a: &[(&str, &str)], c: Vec<LNode>) -> LNode {
        LNode::El(t.into(), a.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), c)
    }

    #[test]
    fn diffs_keyed_children() {
        let a =
            vec![el("ul", &[], vec![el("li", &[("key", "1")], vec![LNode::Text("one".into())]), el("li", &[("key", "2")], vec![LNode::Text("two".into())])])];
        let b = vec![el(
            "ul",
            &[],
            vec![el("li", &[("key", "2")], vec![LNode::Text("two!".into())]), el("li", &[("key", "3")], vec![LNode::Text("three".into())])],
        )];
        let mut ops = vec![];
        diff_children(&a, &b, &[], &mut ops);
        let j: Vec<J> = ops.iter().map(Op::to_json).collect();
        assert_eq!(stringify(&J::Array(j)), r#"[["k",[0],[1,["li",[["key","3"]],["three"]]]],["t",[0,0,0],"two!"]]"#);
        let mut ops = vec![];
        diff_children(&[LNode::Text("a".into()), LNode::Text("b".into())], &[LNode::Text("a".into())], &[], &mut ops);
        assert_eq!(ops, vec![Op::Keep(vec![], 1)]);
    }

    /// Functions are named by text here. The model is the last message; `subs` asks for one task,
    /// unless the model is "none".
    struct Named;

    impl LiveIo for Named {
        fn apply(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
            Ok(match f.as_str().unwrap() {
                "init" => Value::text("start"),
                "update" => args[1].clone(),
                "view" => Value::obj([("$", Value::text("html")), ("n", args[0].clone())].into_iter().collect()),
                "none" => Value::list(vec![]),
                subs if subs.starts_with("subs") && args[0].as_str() == Some("none") => Value::list(vec![]),
                subs if subs.starts_with("subs") => {
                    Value::list(vec![Value::ctor("Sub.task", vec![Value::text("load"), Value::text("work"), Value::text(format!("done of {subs}"))])])
                }
                done => Value::text(format!("{done}: {}", args[0].as_str().unwrap())),
            })
        }
        fn send(&self, _: String) {}
        fn fail(&self, wher: &str, e: &Error) -> String {
            panic!("{wher}: {}", e.text)
        }
        fn form(&self, _: serde_json::Map<String, J>, _: &Value) -> Result<Result<Value, String>, Error> {
            unreachable!()
        }
    }

    #[test]
    fn a_task_answers_the_function_it_was_started_with() {
        let spec = |subs: Option<&str>| LiveSpec {
            title: String::new(),
            init: Value::text("init"),
            update: Value::text("update"),
            view: Value::text("view"),
            subs: subs.map(Value::text),
            limit: 10,
        };
        let started = |s: &mut LiveSession| match std::mem::take(&mut s.changes).pop() {
            Some(SubChange::Task { key, run, .. }) => (key, run),
            c => panic!("{c:?}"),
        };
        let model = |s: &LiveSession| s.model.as_str().unwrap().to_string();
        let answer = |t: &str| Ok(Value::text(t));
        let mut s = LiveSession::new(spec(Some("subs 1")), "key".into());
        s.run(&Named, Step::Start);
        let (key, first) = started(&mut s);

        // Another version of the page names another function for the task that still runs.
        s.run(&Named, Step::Swap(spec(Some("subs 2"))));
        assert!(s.changes.is_empty());
        s.run(&Named, Step::Task(key.clone(), first, answer("a")));
        assert_eq!(model(&s), "done of subs 1: a");

        // The key goes and comes back: an answer from before is dropped.
        s.dispatch(&Named, Value::text("none")).unwrap();
        s.dispatch(&Named, Value::text("again")).unwrap();
        let (_, second) = started(&mut s);
        s.run(&Named, Step::Task(key.clone(), first, answer("late")));
        assert_eq!(model(&s), "again");
        s.run(&Named, Step::Task(key.clone(), second, answer("b")));
        assert_eq!(model(&s), "done of subs 2: b");

        // A version that follows nothing stops what the one before followed.
        s.run(&Named, Step::Swap(spec(None)));
        assert!(matches!(&s.changes[..], [SubChange::Stop { key: k }] if *k == key));
    }

    /// A button, and how often it was pressed. What goes to the browser is kept.
    #[derive(Default)]
    struct Pressed(std::cell::RefCell<Vec<J>>);

    impl LiveIo for Pressed {
        fn apply(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
            Ok(match f.as_str().unwrap() {
                "init" => Value::text(""),
                "update" => Value::text(format!("{}{}", args[0].as_str().unwrap(), args[1].as_str().unwrap())),
                _ => {
                    let msg = Value::obj([("k", Value::text("msg")), ("v", Value::text("+"))].into_iter().collect());
                    let on = Value::list(vec![Value::list(vec![Value::text("click"), msg])]);
                    let label = Value::text(format!("pressed {}", args[0].as_str().unwrap()));
                    let button = [("e", Value::text("button")), ("on", on), ("c", Value::list(vec![label]))];
                    Value::obj([("$", Value::text("html")), ("n", Value::obj(button.into_iter().collect()))].into_iter().collect())
                }
            })
        }
        fn send(&self, text: String) {
            self.0.borrow_mut().push(serde_json::from_str(&text).unwrap());
        }
        fn fail(&self, wher: &str, e: &Error) -> String {
            panic!("{wher}: {}", e.text)
        }
        fn form(&self, _: serde_json::Map<String, J>, _: &Value) -> Result<Result<Value, String>, Error> {
            unreachable!()
        }
    }

    #[test]
    fn a_browser_comes_back_to_the_render_that_it_shows() {
        let spec =
            LiveSpec { title: String::new(), init: Value::text("init"), update: Value::text("update"), view: Value::text("view"), subs: None, limit: 10 };
        let mut s = LiveSession::new(spec, "key".into());
        let io = Pressed::default();
        let press = |s: &mut LiveSession, v: u64, n: u64| s.run(&io, Step::Receive(json!({ "t": "ev", "v": v, "id": 0, "n": n }).to_string()));
        let said = || std::mem::take(&mut *io.0.borrow_mut());
        s.run(&io, Step::Start);
        let page = |text: &str| json!([["button", [["live-on", "click:0"]], [text]]]);
        assert_eq!(said(), [json!({ "t": "full", "v": 1, "ack": 0, "k": "key", "c": page("pressed ") })]);

        // Pressed many times in a stall, on the page that was there before it. It gets no more until it has some of that.
        let patch = |from: u64, ack: u64, text: &str| json!({ "t": "patch", "from": from, "v": from + 1, "ack": ack, "ops": [["t", [0, 0], text]] });
        for n in 1..=20 {
            press(&mut s, 1, n);
        }
        assert_eq!(said().last().unwrap(), &patch(15, 15, "pressed +++++++++++++++"));
        assert!(s.has(4));
        s.run(&io, Step::More);
        assert_eq!(said(), [patch(16, 20, "pressed ++++++++++++++++++++")]);
        assert!(!s.has(16));

        // Nothing is drawn while nobody is there, and nothing is lost.
        s.unseen = true;
        s.dispatch(&io, Value::text("a")).unwrap();
        assert_eq!(said(), [J::Null; 0]);
        s.run(&io, Step::Back(17));
        let text = "pressed ++++++++++++++++++++a";
        assert_eq!(said(), [json!({ "t": "back", "ack": 20 }), patch(17, 20, text)]);

        // Patches that a browser didn't get are sent again as they were. It can press on what those show, too.
        s.unseen = true;
        s.run(&io, Step::Back(16));
        let nothing = json!({ "t": "patch", "from": 18, "v": 19, "ack": 20, "ops": [] });
        assert_eq!(said(), [json!({ "t": "back", "ack": 20 }), patch(16, 20, &text[..28]), patch(17, 20, text), nothing]);
        assert!(s.before.contains_key(&18));

        // A browser that shows an older render gets the page whole. What it did on that one still counts, also after more
        // renders than are kept, and after another connection was lost.
        s.unseen = true;
        s.run(&io, Step::Back(2));
        assert_eq!(said(), [json!({ "t": "back", "ack": 20 }), json!({ "t": "full", "v": 20, "ack": 20, "c": page(text) })]);
        s.unseen = true;
        s.run(&io, Step::Back(2));
        for n in 21..=60 {
            press(&mut s, 2, n);
        }
        assert_eq!(s.model.as_str().unwrap().len(), 61);
        // Not on one that it can't have shown. It is sent the page whole, once it has caught up.
        press(&mut s, 20, 61);
        assert_eq!((s.model.as_str().unwrap().len(), s.v), (61, 33));
        assert!(s.has(33));
        said();
        s.run(&io, Step::More);
        assert_eq!(said(), [json!({ "t": "full", "v": 34, "ack": 61, "c": page(&format!("{text}{}", "+".repeat(40))) })]);
        press(&mut s, 34, 62);
        assert_eq!((s.model.as_str().unwrap().len(), s.before.len()), (62, 0));
    }

    #[test]
    fn deep_views_lay_out_on_a_small_stack() {
        fn element(kids: Vec<Value>) -> Value {
            Value::obj([("e", Value::text("div")), ("c", Value::list(kids))].into_iter().collect())
        }
        let nested = |n: usize| (0..n).fold(Value::text("end"), |inner, _| element(vec![inner]));
        // The smallest stack a thread that renders a live view may have.
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                // Fragments nest as deep as a view built by recursion makes them.
                let fragments = (0..100_000).fold(Value::text("end"), |inner, _| Value::list(vec![Value::text("x"), inner]));
                let (nodes, _) = layout(&element(vec![fragments])).unwrap();
                assert_eq!(nodes, vec![el("div", &[], vec![LNode::Text("x".repeat(100_000) + "end")])]);
                // Elements nest to a limit, which the diff and the JSON sent to the browser handle too.
                let (nodes, _) = layout(&nested(MAX_ELEMENT_DEPTH)).unwrap();
                let mut ops = vec![];
                diff_children(&nodes, &nodes.clone(), &[], &mut ops);
                assert!(ops.is_empty());
                assert!(stringify(&nodes_json(&nodes)).len() > MAX_ELEMENT_DEPTH);
                assert!(layout(&nested(MAX_ELEMENT_DEPTH + 1)).is_none());
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
