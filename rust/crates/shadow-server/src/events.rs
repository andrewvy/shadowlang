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
//! HOLE_MS any reader fills it with a create-only {"hole":true} entry.

use serde_json::{Value, json};
use shadow_runtime::tables::key_name;
use shadow_runtime::value::Value as RtValue;
use shadow_store::ObjectStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::mpsc::UnboundedSender;

pub const MAX_EVENT: usize = 64 * 1024;
pub const HOLE_MS: i64 = 10_000;

#[derive(Clone, Debug)]
pub struct Delivered {
    pub topic: String,
    pub seq: i64,
    pub data: String,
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
    tx: UnboundedSender<Delivered>,
}

struct Topic {
    seen: i64,
    gap_since: Option<i64>,
    listeners: Vec<Listener>,
}

#[derive(Default)]
struct State {
    topics: HashMap<String, Topic>,
    /// The head of each topic as last read or written here: a guess for the next publish.
    heads: HashMap<String, (Option<String>, i64)>,
    next_id: u64,
    polling: bool,
    again: bool,
}

pub struct EventHub {
    store: Arc<dyn ObjectStore>,
    env: String,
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
        let hub = Arc::new(EventHub { store, env: env.into(), hole_ms, state: Mutex::new(State::default()), rt: tokio::runtime::Handle::current() });
        let weak = Arc::downgrade(&hub);
        hub.rt.spawn(async move {
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(poll_ms.max(10)));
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

    async fn get(&self, key: &str) -> Option<shadow_core::StoredObject> {
        self.store.get(key).await.ok().flatten()
    }

    /// The oldest sequence number that may still be stored (1 when nothing was collected).
    pub async fn floor(&self, topic: &str) -> Result<i64, String> {
        let o = self.get(&format!("{}floor", self.dir(topic)?)).await;
        Ok(o.and_then(|o| o.body.trim().parse::<i64>().ok()).filter(|n| *n != 0).unwrap_or(1).max(1))
    }

    pub async fn head(&self, topic: &str) -> Result<i64, String> {
        let o = self.get(&format!("{}head", self.dir(topic)?)).await;
        let seq = o.as_ref().and_then(|o| o.body.trim().parse::<i64>().ok()).unwrap_or(0);
        self.state.lock().unwrap().heads.insert(topic.into(), (o.map(|o| o.etag), seq));
        Ok(seq)
    }

    pub async fn publish(self: &Arc<Self>, topic: &str, data: &str) -> Result<i64, String> {
        if data.len() > MAX_EVENT {
            return Err(format!("event on {topic} is larger than {MAX_EVENT} bytes"));
        }
        let dir = self.dir(topic)?;
        let mut last = self.state.lock().unwrap().heads.get(topic).cloned();
        let seq;
        loop {
            let (etag, cur) = match last.take() {
                Some(l) => l,
                None => {
                    let o = self.store.get(&format!("{dir}head")).await.map_err(|e| e.to_string())?;
                    let seq = o.as_ref().and_then(|o| o.body.trim().parse::<i64>().ok()).unwrap_or(0);
                    (o.map(|o| o.etag), seq)
                }
            };
            let next = cur + 1;
            if let Some(t) = self.store.put_if_match(&format!("{dir}head"), &next.to_string(), etag.as_deref()).await.map_err(|e| e.to_string())? {
                self.state.lock().unwrap().heads.insert(topic.into(), (Some(t), next));
                seq = next;
                break;
            }
        }
        let body = json!({"data": data, "time": now_ms()}).to_string();
        self.store.put_if_absent(&format!("{dir}{seq}"), &body).await.map_err(|e| e.to_string())?;
        // Deliver here at once; other servers pick it up on their next poll.
        let me = self.clone();
        self.rt.spawn(async move { me.poll().await });
        Ok(seq)
    }

    /// Follow a topic. With `after`, entries after that sequence number are delivered first
    /// (a reconnecting client); otherwise only new ones.
    pub async fn subscribe(self: &Arc<Self>, topic: &str, tx: UnboundedSender<Delivered>, after: Option<i64>) -> Result<Subscription, String> {
        self.dir(topic)?;
        let known = self.state.lock().unwrap().topics.get(topic).map(|t| t.seen);
        let seen = match known {
            Some(s) => s,
            None => {
                let h = self.head(topic).await?;
                let mut st = self.state.lock().unwrap();
                st.topics.entry(topic.into()).or_insert(Topic { seen: h, gap_since: None, listeners: vec![] }).seen
            }
        };
        let mut from = match after {
            Some(a) if a >= 0 && a < seen => a,
            _ => seen,
        };
        // Entries below the floor were collected: resume from the oldest one kept.
        if from < seen {
            from = from.max(self.floor(topic).await? - 1);
        }
        let id = {
            let mut st = self.state.lock().unwrap();
            st.next_id += 1;
            st.next_id
        };
        // Catch this listener up from the log, then join live delivery under one lock,
        // so it sees every entry once and in order.
        let mut cur = from;
        loop {
            {
                let mut st = self.state.lock().unwrap();
                let t = st.topics.entry(topic.into()).or_insert(Topic { seen, gap_since: None, listeners: vec![] });
                if cur >= t.seen {
                    t.listeners.push(Listener { id, tx: tx.clone() });
                    break;
                }
            }
            cur += 1;
            if let Entry::Data(d) = self.entry(topic, cur).await {
                let _ = tx.send(Delivered { topic: topic.into(), seq: cur, data: d });
            }
        }
        Ok(Subscription { hub: Arc::downgrade(self), topic: topic.into(), id })
    }

    async fn entry(&self, topic: &str, seq: i64) -> Entry {
        let Ok(dir) = self.dir(topic) else { return Entry::Missing };
        let o = self.get(&format!("{dir}{seq}")).await;
        parse_entry(o.as_ref().map(|o| o.body.as_str()))
    }

    /// Deliver anything new on followed topics, in order.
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
                let Ok(head) = self.head(&topic).await else { continue };
                loop {
                    let Some(seen) = self.state.lock().unwrap().topics.get(&topic).map(|t| t.seen) else { break };
                    if seen >= head {
                        break;
                    }
                    let mut e = self.entry(&topic, seen + 1).await;
                    if let Entry::Missing = e {
                        // Collected by gc (below the floor): jump to the oldest entry kept.
                        let floor = self.floor(&topic).await.unwrap_or(1);
                        if seen + 1 < floor {
                            if let Some(t) = self.state.lock().unwrap().topics.get_mut(&topic) {
                                t.seen = (floor - 1).min(head);
                                t.gap_since = None;
                            }
                            continue;
                        }
                        // Head moved before the entry landed; if its publisher died, fill the hole.
                        let since = {
                            let mut st = self.state.lock().unwrap();
                            let Some(t) = st.topics.get_mut(&topic) else { break };
                            *t.gap_since.get_or_insert_with(now_ms)
                        };
                        if now_ms() - since < self.hole_ms {
                            break;
                        }
                        let Ok(dir) = self.dir(&topic) else { break };
                        let _ = self.store.put_if_absent(&format!("{dir}{}", seen + 1), &json!({"hole": true, "time": now_ms()}).to_string()).await;
                        e = self.entry(&topic, seen + 1).await;
                        if let Entry::Missing = e {
                            break;
                        }
                    }
                    let mut st = self.state.lock().unwrap();
                    let Some(t) = st.topics.get_mut(&topic) else { break };
                    if t.seen != seen {
                        continue; // someone else moved it
                    }
                    t.gap_since = None;
                    t.seen += 1;
                    if let Entry::Data(d) = e {
                        let ev = Delivered { topic: topic.clone(), seq: t.seen, data: d };
                        t.listeners.retain(|l| l.tx.send(ev.clone()).is_ok());
                    }
                }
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
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _s = hub.subscribe("chat", tx, None).await.unwrap();
        hub.publish("chat", "one").await.unwrap();
        hub.publish("chat", "two").await.unwrap();
        let a = rx.recv().await.unwrap();
        let b = rx.recv().await.unwrap();
        assert_eq!((a.seq, a.data.as_str(), b.seq, b.data.as_str()), (2, "one", 3, "two"));
        // A second hub (another machine) resumes after seq 1.
        let other = EventHub::new(store, "prod", 20, HOLE_MS);
        let (tx2, mut rx2) = tokio::sync::mpsc::unbounded_channel();
        let _s2 = other.subscribe("chat", tx2, Some(1)).await.unwrap();
        assert_eq!(rx2.recv().await.unwrap().data, "one");
        assert_eq!(rx2.recv().await.unwrap().data, "two");
        assert!(hub.publish("bad topic", "x").await.is_err());
    }
}
