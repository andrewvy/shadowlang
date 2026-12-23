//! Event topics while their store gives no answer, or takes long: whoever follows one gets each
//! event once and in order, and none from before.

use crate::away::Away;

use shadow_server::events::{Delivered, EventHub, Mailbox, Subscription, topic_dir};
use shadow_server::queue::{Queued, WAITS};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

const TOPIC: &str = "room.lobby";

fn key(of: &str) -> String {
    topic_dir("prod", TOPIC).unwrap() + of
}

/// A server that publishes, and one that follows over a store that can be away.
struct Fx {
    store: Arc<MemoryStore>,
    publishes: Arc<EventHub>,
    away: Arc<Away>,
    follows: Arc<EventHub>,
}

fn setup(hole_ms: i64) -> Fx {
    let store = Arc::new(MemoryStore::new());
    let away = Away::new(store.clone());
    Fx { publishes: EventHub::new(store.clone(), "prod", 20, hole_ms), follows: EventHub::new(away.clone(), "prod", 20, hole_ms), store, away }
}

impl Fx {
    async fn publish(&self, events: &[&str]) {
        for e in events {
            self.publishes.publish(TOPIC, e).await.unwrap();
        }
    }

    async fn follow(&self, after: Option<i64>) -> (Subscription, Events) {
        let (tx, rx) = Mailbox::new();
        (self.follows.subscribe(TOPIC, tx, after).await.unwrap(), rx)
    }
}

type Events = UnboundedReceiver<Queued<Delivered>>;

/// The next `n` events, with their numbers.
async fn next(rx: &mut Events, n: usize) -> Vec<(i64, String)> {
    let mut got = vec![];
    while got.len() < n {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
            Ok(Some(e)) => got.push((e.it.seq, e.it.data.to_string())),
            _ => panic!("only {got:?} came"),
        }
    }
    got
}

fn events(e: &[(i64, &str)]) -> Vec<(i64, String)> {
    e.iter().map(|(n, d)| (*n, d.to_string())).collect()
}

#[tokio::test]
async fn following_begins_once_the_store_says_where_a_topic_is() {
    let fx = setup(10_000);
    fx.publish(&["one", "two", "three"]).await;
    fx.away.goes("data/");
    let (_new, mut new) = fx.follow(None).await;
    let (_back, mut back) = fx.follow(Some(1)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(new.try_recv().is_err() && back.try_recv().is_err());
    fx.away.is_back();
    assert_eq!(next(&mut back, 2).await, events(&[(2, "two"), (3, "three")]));
    fx.publish(&["four"]).await;
    assert_eq!(next(&mut back, 1).await, events(&[(4, "four")]));
    assert_eq!(next(&mut new, 1).await, events(&[(4, "four")]), "nothing from before it followed");
}

#[tokio::test]
async fn what_is_published_here_reaches_those_who_followed_while_the_store_was_away() {
    let fx = setup(10_000);
    fx.publish(&["one"]).await;
    fx.away.goes("data/");
    let (_s, mut rx) = fx.follow(None).await;
    fx.away.goes(&key("head"));
    assert!(fx.follows.publish(TOPIC, "two").await.is_err());
    fx.away.is_back();
    fx.follows.publish(TOPIC, "three").await.unwrap();
    assert_eq!(next(&mut rx, 1).await, events(&[(2, "three")]));
}

#[tokio::test]
async fn who_was_away_misses_nothing_when_the_store_is_too() {
    let fx = setup(10_000);
    fx.publish(&["one", "two", "three", "four"]).await;
    fx.away.goes(&key("3"));
    let (_s, mut rx) = fx.follow(Some(1)).await;
    assert_eq!(next(&mut rx, 1).await, events(&[(2, "two")]));
    fx.publish(&["five"]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rx.try_recv().is_err(), "the next is three");
    fx.away.is_back();
    assert_eq!(next(&mut rx, 3).await, events(&[(3, "three"), (4, "four"), (5, "five")]));
}

#[tokio::test]
async fn an_event_that_is_just_being_written_is_waited_for() {
    let fx = setup(10_000);
    fx.publish(&["one", "two"]).await;
    // Its publisher has the number, and writes the event now.
    let head = fx.store.get(&key("head")).await.unwrap().unwrap();
    fx.store.put_if_match(&key("head"), "3", Some(&head.etag)).await.unwrap().unwrap();
    let (_s, mut rx) = fx.follow(Some(1)).await;
    assert_eq!(next(&mut rx, 1).await, events(&[(2, "two")]));
    fx.store.put_if_absent(&key("3"), r#"{"data":"three"}"#).await.unwrap();
    assert_eq!(next(&mut rx, 1).await, events(&[(3, "three")]));
}

#[tokio::test]
async fn an_event_that_was_given_up_on_takes_another_number() {
    let fx = setup(50);
    let (_s, mut rx) = fx.follow(None).await;
    // Here the one that publishes is slow, so it has the store that can be away.
    let slow = fx.follows.clone();
    fx.away.hangs(&key("1"));
    let publishing = tokio::spawn(async move { slow.publish(TOPIC, "at last").await });
    let (tx, mut other) = Mailbox::new();
    let _o = fx.publishes.subscribe(TOPIC, tx, Some(0)).await.unwrap();
    for _ in 0..200 {
        if fx.store.get(&key("1")).await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    fx.publish(&["meanwhile"]).await;
    assert_eq!(next(&mut other, 1).await, events(&[(2, "meanwhile")]));
    fx.away.is_back();
    assert_eq!(publishing.await.unwrap().unwrap(), 3);
    assert_eq!(next(&mut other, 1).await, events(&[(3, "at last")]));
    assert_eq!(next(&mut rx, 2).await, events(&[(2, "meanwhile"), (3, "at last")]));
}

#[tokio::test]
async fn a_client_that_is_too_slow_gets_the_rest_from_the_log() {
    let fx = setup(10_000);
    let large = |n: i64| format!("{n}{}", "x".repeat(20_000));
    let (_live, mut live) = fx.follow(None).await;
    for n in 1..=100 {
        fx.follows.publish(TOPIC, &large(n)).await.unwrap();
    }
    let (_back, mut back) = fx.follow(Some(0)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for rx in [&live, &back] {
        assert!((5..=WAITS / 20_000).contains(&rx.len()), "{} of them wait in memory", rx.len());
    }
    let all: Vec<(i64, String)> = (1..=100).map(|n| (n, large(n))).collect();
    assert!(next(&mut live, 100).await == all && next(&mut back, 100).await == all);
    // Both are where the others are again.
    fx.publish(&["small"]).await;
    assert_eq!(next(&mut live, 1).await, events(&[(101, "small")]));
    assert_eq!(next(&mut back, 1).await, events(&[(101, "small")]));
}
