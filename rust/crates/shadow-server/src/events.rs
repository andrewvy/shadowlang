//! Events: publish a message to a topic; every server of the environment
//! delivers it to the clients following that topic (server-sent events,
//! WebSockets).
//!
//! Servers share nothing but the store, so a topic is a log in the store:
//!   data/<env>/events/<topic>/head    the last sequence number (compare-and-swap)
//!   data/<env>/events/<topic>/<seq>   {"data": "...", "time": ...} (create-only)
//!   data/<env>/events/<topic>/floor   entries below it may have been removed by `shadow gc`
//! Publishing bumps head, then writes the entry. Each server polls the heads of
//! the topics its clients follow and delivers new entries in order. A publisher
//! that dies between bumping head and writing its entry leaves a hole; after
//! HOLE_MS any reader fills it with a create-only {"hole":true} entry. A publisher
//! that was only slow finds the hole, and takes another number for its event.
//!
//! A store that gives no answer says nothing about a topic, so it is asked again. Taken for a
//! topic without events, or an entry that isn't there, an outage would bring old events back or
//! lose new ones.
//!
//! What is new waits in memory only as long as the client has room for it ([Mailbox]). One that is
//! too slow for that gets the rest from the log, as if it had come back just then.

use crate::queue::{Offer, Queue};
use serde_json::{Value, json};
use shadow_core::StoredObject;
use shadow_runtime::tables::key_name;
use shadow_runtime::value::Value as RtValue;
use shadow_store::ObjectStore;
use shadow_store::recent::Recent;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

pub const MAX_EVENT: usize = 64 * 1024;
pub const HOLE_MS: i64 = 10_000;

/// How many topics' heads a server remembers for the next publish.
const HEADS: usize = 10_000;

#[derive(Clone, Debug)]
pub struct Delivered {
    pub topic: Arc<str>,
    pub seq: i64,
    pub data: Arc<str>,
}

/// Where the events of all topics that a client follows wait for it.
pub type Mailbox = Queue<Delivered>;

impl Delivered {
    fn bytes(&self) -> usize {
        self.topic.len() + self.data.len()
    }
}

enum Entry {
    Data(String),
    Hole,
    Missing,
}

fn parse_entry(body: Option<&str>) -> Entry {
    let Some(b) = body else { return Entry::Missing };
    match serde_json::from_str::<Value>(b) {
        Ok(o) => {
            if o.get("hole") == Some(&Value::Bool(true)) {
                return Entry::Hole;
            }
            match o.get("data") {
                None => Entry::Hole,
                Some(Value::String(s)) => Entry::Data(s.clone()),
                Some(v) => Entry::Data(js_string(v)),
            }
        }
        Err(_) => Entry::Hole, // damaged: skip it rather than stall the topic
    }
}

/// A head or a floor; 0 when there is none.
fn number(o: Option<&StoredObject>) -> i64 {
    o.and_then(|o| o.body.trim().parse().ok()).unwrap_or(0)
}

/// `String(v)` for a JSON value.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|x| if x.is_null() { String::new() } else { js_string(x) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

pub fn topic_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

pub fn topic_dir(env: &str, topic: &str) -> Result<String, String> {
    if !topic_ok(topic) {
        let q = serde_json::to_string(topic).unwrap_or_default();
        return Err(format!("bad topic {}", q.chars().take(80).collect::<String>()));
    }
    Ok(format!("data/{env}/events/{}/", key_name(&RtValue::text(topic)).unwrap_or_default()))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

struct Listener {
    id: u64,
    mailbox: Mailbox,
    /// It is still being told what it missed, and gets nothing else until then.
    behind: bool,
}

struct Topic {
    /// The last entry that was delivered here. None: the store hasn't said yet how far the log goes.
    seen: Option<i64>,
    /// Since when the entry after that is missing.
    gap_since: Option<i64>,
    listeners: Vec<Listener>,
}

struct State {
    topics: HashMap<String, Topic>,
    /// The head of a topic as last read or written here: a guess for the next publish.
    heads: Recent<String, (Option<String>, i64)>,
    next_id: u64,
    polling: bool,
    again: bool,
}

pub struct EventHub {
    store: Arc<dyn ObjectStore>,
    env: String,
    poll: Duration,
    hole_ms: i64,
    state: Mutex<State>,
    rt: tokio::runtime::Handle,
}

/// Stops a subscription when dropped.
pub struct Subscription {
    hub: Weak<EventHub>,
    topic: String,
    id: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(h) = self.hub.upgrade() {
            let mut st = h.state.lock().unwrap();
            if let Some(t) = st.topics.get_mut(&self.topic) {
                t.listeners.retain(|l| l.id != self.id);
                if t.listeners.is_empty() {
                    st.topics.remove(&self.topic);
                }
            }
        }
    }
}

impl EventHub {
    /// A hub for one environment. It polls the store every `poll_ms` while anyone follows a topic.
    pub fn new(store: Arc<dyn ObjectStore>, env: &str, poll_ms: u64, hole_ms: i64) -> Arc<EventHub> {
        let poll = Duration::from_millis(poll_ms.max(10));
        let state = State { topics: HashMap::new(), heads: Recent::new(HEADS), next_id: 0, polling: false, again: false };
        let hub = Arc::new(EventHub { store, env: env.into(), poll, hole_ms, state: Mutex::new(state), rt: tokio::runtime::Handle::current() });
        let weak = Arc::downgrade(&hub);
        hub.rt.spawn(async move {
            let mut iv = tokio::time::interval(poll);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                iv.tick().await;
                let Some(h) = weak.upgrade() else { break };
                if !h.state.lock().unwrap().topics.is_empty() {
                    h.poll().await;
                }
            }
        });
        hub
    }

    fn dir(&self, topic: &str) -> Result<String, String> {
        topic_dir(&self.env, topic)
    }

    async fn get(&self, key: &str) -> Result<Option<StoredObject>, String> {
        self.store.get(key).await.map_err(|e| e.to_string())
    }

    /// The oldest sequence number that may still be stored (1 when nothing was collected).
    pub async fn floor(&self, topic: &str) -> Result<i64, String> {
        let o = self.get(&format!("{}floor", self.dir(topic)?)).await?;
        Ok(number(o.as_ref()).max(1))
    }

    /// The last sequence number that was taken (0 when nothing was published).
    pub async fn head(&self, topic: &str) -> Result<i64, String> {
        let o = self.get(&format!("{}head", self.dir(topic)?)).await?;
        let seq = number(o.as_ref());
        self.state.lock().unwrap().heads.put(topic.into(), (o.map(|o| o.etag), seq), 1);
        Ok(seq)
    }

    /// Take the next sequence number.
    async fn take(&self, topic: &str) -> Result<i64, String> {
        let key = format!("{}head", self.dir(topic)?);
        let mut last = self.state.lock().unwrap().heads.get(topic).cloned();
        loop {
            let (etag, cur) = match last.take() {
                Some(l) => l,
                None => {
                    let o = self.get(&key).await?;
                    let seq = number(o.as_ref());
                    (o.map(|o| o.etag), seq)
                }
            };
            let next = cur + 1;
            if let Some(t) = self.store.put_if_match(&key, &next.to_string(), etag.as_deref()).await.map_err(|e| e.to_string())? {
                self.state.lock().unwrap().heads.put(topic.into(), (Some(t), next), 1);
                return Ok(next);
            }
        }
    }

    pub async fn publish(self: &Arc<Self>, topic: &str, data: &str) -> Result<i64, String> {
        if data.len() > MAX_EVENT {
            return Err(format!("event on {topic} is larger than {MAX_EVENT} bytes"));
        }
        let dir = self.dir(topic)?;
        let body = json!({"data": data, "time": now_ms()}).to_string();
        let seq = loop {
            let seq = self.take(topic).await?;
            let key = format!("{dir}{seq}");
            // What stands there instead is a hole, or this event, if the store's answer to an
            // earlier try got lost.
            if self.store.put_if_absent(&key, &body).await.map_err(|e| e.to_string())? || !matches!(self.entry(&key).await?, Entry::Hole) {
                break seq;
            }
        };
        // Who follows it here since before the store said where the log is begins with this one.
        if let Some(t) = self.state.lock().unwrap().topics.get_mut(topic) {
            t.seen.get_or_insert(seq - 1);
        }
        // Deliver here at once; other servers pick it up on their next poll.
        let me = self.clone();
        self.rt.spawn(async move { me.poll().await });
        Ok(seq)
    }

    /// Follow a topic. With `after`, entries after that sequence number are delivered first
    /// (a reconnecting client); otherwise only new ones. While the store gives no answer there is
    /// nothing to deliver, and it begins once the store does.
    pub async fn subscribe(self: &Arc<Self>, topic: &str, mailbox: Mailbox, after: Option<i64>) -> Result<Subscription, String> {
        self.dir(topic)?;
        let known = self.state.lock().unwrap().topics.get(topic).and_then(|t| t.seen);
        let seen = match known {
            Some(seen) => Some(seen),
            None => self.head(topic).await.ok(),
        };
        let mut st = self.state.lock().unwrap();
        st.next_id += 1;
        let id = st.next_id;
        let t = st.topics.entry(topic.into()).or_insert(Topic { seen, gap_since: None, listeners: vec![] });
        t.seen = t.seen.or(seen);
        let behind = after.filter(|a| t.seen.is_none_or(|seen| *a < seen));
        t.listeners.push(Listener { id, mailbox: mailbox.clone(), behind: behind.is_some() });
        drop(st);
        if let Some(at) = behind {
            self.rt.spawn(self.clone().catch_up(topic.into(), id, mailbox, at));
        }
        Ok(Subscription { hub: Arc::downgrade(self), topic: topic.into(), id })
    }

    /// Send a listener what came after entry `at`, from the log and as it has room for it, until it
    /// is where the others are. It joins them under one lock, so it sees every entry once and in order.
    async fn catch_up(self: Arc<Self>, topic: Arc<str>, id: u64, mailbox: Mailbox, mut at: i64) {
        let mut gap_since = None;
        loop {
            let seen = {
                let mut st = self.state.lock().unwrap();
                let Some(t) = st.topics.get_mut(&*topic) else { return };
                let Some(l) = t.listeners.iter_mut().find(|l| l.id == id) else { return };
                if t.seen.is_some_and(|seen| at >= seen) {
                    l.behind = false;
                    return;
                }
                t.seen
            };
            let next = match seen {
                Some(seen) => self.next(&topic, at, seen, &mut gap_since).await,
                None => Ok(None),
            };
            match next {
                Ok(Some((seq, data))) => {
                    at = seq;
                    if let Some(data) = data {
                        let e = Delivered { topic: topic.clone(), seq, data: data.into() };
                        let bytes = e.bytes();
                        if !mailbox.put(e, bytes).await {
                            return;
                        }
                    }
                }
                Ok(None) | Err(_) => tokio::time::sleep(self.poll).await,
            }
        }
    }

    async fn entry(&self, key: &str) -> Result<Entry, String> {
        Ok(parse_entry(self.get(key).await?.as_ref().map(|o| o.body.as_str())))
    }

    /// What comes after entry `seen` in a log that goes up to `last`: the number to go on from,
    /// and the event, unless there is none. None: it is still being written. `gap_since` is since
    /// when it has been missing.
    async fn next(&self, topic: &str, seen: i64, last: i64, gap_since: &mut Option<i64>) -> Result<Option<(i64, Option<String>)>, String> {
        let key = format!("{}{}", self.dir(topic)?, seen + 1);
        let mut e = self.entry(&key).await?;
        if let Entry::Missing = e {
            // Collected by gc (below the floor): jump to the oldest entry kept.
            let floor = self.floor(topic).await?;
            if seen + 1 < floor {
                *gap_since = None;
                return Ok(Some(((floor - 1).min(last), None)));
            }
            // Head moved before the entry landed; if its publisher died, fill the hole.
            if now_ms() - *gap_since.get_or_insert_with(now_ms) < self.hole_ms {
                return Ok(None);
            }
            self.store.put_if_absent(&key, &json!({"hole": true, "time": now_ms()}).to_string()).await.map_err(|e| e.to_string())?;
            e = self.entry(&key).await?;
        }
        let data = match e {
            Entry::Data(d) => Some(d),
            Entry::Hole => None,
            Entry::Missing => return Ok(None),
        };
        *gap_since = None;
        Ok(Some((seen + 1, data)))
    }

    /// Deliver what is new on one topic, in order.
    async fn deliver(self: &Arc<Self>, topic: &str) -> Result<(), String> {
        let head = self.head(topic).await?;
        loop {
            let (seen, mut gap_since) = {
                let mut st = self.state.lock().unwrap();
                let Some(t) = st.topics.get_mut(topic) else { return Ok(()) };
                (*t.seen.get_or_insert(head), t.gap_since)
            };
            if seen >= head {
                return Ok(());
            }
            let next = self.next(topic, seen, head, &mut gap_since).await;
            let mut st = self.state.lock().unwrap();
            let Some(t) = st.topics.get_mut(topic) else { return Ok(()) };
            if t.seen != Some(seen) {
                continue; // everyone left meanwhile, and someone else came
            }
            t.gap_since = gap_since;
            let Some((seq, data)) = next? else { return Ok(()) };
            t.seen = Some(seq);
            if let Some(data) = data {
                let e = Delivered { topic: topic.into(), seq, data: data.into() };
                t.listeners.retain_mut(|l| {
                    if l.behind {
                        return true;
                    }
                    match l.mailbox.offer(e.clone(), e.bytes()) {
                        Offer::Taken => true,
                        Offer::Gone => false,
                        Offer::NoRoom => {
                            l.behind = true;
                            self.rt.spawn(self.clone().catch_up(e.topic.clone(), l.id, l.mailbox.clone(), seq - 1));
                            true
                        }
                    }
                });
            }
        }
    }

    /// Deliver anything new on followed topics, in order. What the store doesn't answer now, the
    /// next poll asks again.
    pub async fn poll(self: &Arc<Self>) {
        {
            let mut st = self.state.lock().unwrap();
            if st.polling {
                st.again = true;
                return;
            }
            st.polling = true;
            st.again = false;
        }
        loop {
            let topics: Vec<String> = self.state.lock().unwrap().topics.keys().cloned().collect();
            for topic in topics {
                let _ = self.deliver(&topic).await;
            }
            let mut st = self.state.lock().unwrap();
            if st.again {
                st.again = false;
                continue;
            }
            st.polling = false;
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_store::MemoryStore;

    #[tokio::test]
    async fn publish_and_follow_in_order_with_resume() {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let hub = EventHub::new(store.clone(), "prod", 20, HOLE_MS);
        hub.publish("chat", "before").await.unwrap();
        let (tx, mut rx) = Mailbox::new();
        let _s = hub.subscribe("chat", tx, None).await.unwrap();
        hub.publish("chat", "one").await.unwrap();
        hub.publish("chat", "two").await.unwrap();
        let a = rx.recv().await.unwrap().it;
        let b = rx.recv().await.unwrap().it;
        assert_eq!((a.seq, &*a.data, b.seq, &*b.data), (2, "one", 3, "two"));
        // A second hub (another machine) resumes after seq 1.
        let other = EventHub::new(store, "prod", 20, HOLE_MS);
        let (tx2, mut rx2) = Mailbox::new();
        let _s2 = other.subscribe("chat", tx2, Some(1)).await.unwrap();
        assert_eq!(&*rx2.recv().await.unwrap().it.data, "one");
        assert_eq!(&*rx2.recv().await.unwrap().it.data, "two");
        assert!(hub.publish("bad topic", "x").await.is_err());
    }
}
