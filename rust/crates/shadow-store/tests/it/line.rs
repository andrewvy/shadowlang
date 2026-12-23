//! A Hub over a line that fails (HttpStore): what doesn't arrive is no answer, and what may have
//! arrived is looked up.

use crate::fakehub::{FakeHub, FakeHubOptions, fake_hub};
use shadow_store::http::HttpStore;
use shadow_store::packed::INDEX_KEY;
use shadow_store::{ObjectStore, StoreError};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// The answer breaks off in the middle of its body.
    BreaksOff,
    /// The Hub does what it was asked for, and the answer is that it can't be reached.
    Lost,
    /// The Hub answers that something failed.
    Fails,
}
use Fault::*;

struct Line {
    url: String,
    /// What happens to the next answers, one after another.
    faults: Arc<Mutex<VecDeque<Fault>>>,
}

impl Line {
    fn next(&self, faults: &[Fault]) {
        self.faults.lock().unwrap().extend(faults);
    }
    fn is_through(&self) -> bool {
        self.faults.lock().unwrap().is_empty()
    }
}

fn after(text: &[u8], mark: &[u8]) -> Option<usize> {
    text.windows(mark.len()).position(|w| w == mark).map(|i| i + mark.len())
}

/// Pass one request on, and its answer back.
async fn carry(mut client: TcpStream, hub: String, faults: Arc<Mutex<VecDeque<Fault>>>) -> std::io::Result<()> {
    let mut asked = vec![];
    let head = loop {
        if client.read_buf(&mut asked).await? == 0 {
            return Ok(());
        }
        if let Some(end) = after(&asked, b"\r\n\r\n") {
            break end;
        }
    };
    let says = String::from_utf8_lossy(&asked[..head]).to_ascii_lowercase();
    let length: usize = says.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok()).unwrap_or(0);
    while asked.len() < head + length {
        client.read_buf(&mut asked).await?;
    }
    let fault = faults.lock().unwrap().pop_front();
    if fault == Some(Fails) {
        let said = r#"{"error":{"code":"store","message":"the storage doesn't answer"}}"#;
        return client.write_all(format!("HTTP/1.1 500 No\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{said}", said.len()).as_bytes()).await;
    }
    let mut to = TcpStream::connect(hub.trim_start_matches("http://")).await?;
    let first = after(&asked, b"\r\n").unwrap_or(0);
    to.write_all(&[&asked[..first], b"connection: close\r\n", &asked[first..]].concat()).await?;
    let mut answer = vec![];
    to.read_to_end(&mut answer).await?;
    if fault == Some(Lost) {
        return client.write_all(b"HTTP/1.1 503 No\r\nconnection: close\r\nretry-after: 0.01\r\ncontent-length: 0\r\n\r\n").await;
    }
    let body = after(&answer, b"\r\n\r\n").unwrap_or(0);
    let upto = if fault == Some(BreaksOff) { body + (answer.len() - body) / 2 } else { answer.len() };
    client.write_all(&answer[..upto]).await
}

async fn line_to(hub: &FakeHub) -> Line {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let faults: Arc<Mutex<VecDeque<Fault>>> = Default::default();
    let (hub, f) = (hub.url.clone(), faults.clone());
    tokio::spawn(async move {
        while let Ok((client, _)) = l.accept().await {
            tokio::spawn(carry(client, hub.clone(), f.clone()));
        }
    });
    Line { url, faults }
}

async fn setup(packs: bool) -> (FakeHub, Line, HttpStore) {
    let hub = fake_hub(FakeHubOptions { packs, ..Default::default() }).await;
    let line = line_to(&hub).await;
    let h = HttpStore::new(&line.url, Some("writer".into()), true).unwrap();
    (hub, line, h)
}

fn says(e: StoreError, what: &str) {
    assert!(e.to_string().contains(what), "{e}");
}

const HEAD: &str = "data/dev/events/news/head";

#[tokio::test]
async fn an_answer_that_breaks_off_is_no_answer() {
    let (hub, line, h) = setup(false).await;
    hub.bucket.put_if_absent(HEAD, "1204").await.unwrap();
    // It is asked for again ..
    line.next(&[BreaksOff]);
    assert_eq!(h.get(HEAD).await.unwrap().unwrap().body, "1204");
    // .. and if that doesn't help, nobody knows what the object holds. It isn't empty.
    line.next(&[BreaksOff; 4]);
    says(h.get(HEAD).await.unwrap_err(), "broke off");
    line.next(&[BreaksOff; 4]);
    says(h.list("data/").await.unwrap_err(), "broke off");
    assert_eq!(h.get(HEAD).await.unwrap().unwrap().body, "1204");
    // What a call did is not known either. It is not sent again.
    line.next(&[BreaksOff]);
    let r = h.post_json("/v1/batch", &serde_json::json!({ "puts": [] }), "a batch").await;
    says(r.unwrap_err().unwrap_err(), "broke off");
    assert_eq!(hub.count("POST /v1/batch"), 1);
}

#[tokio::test]
async fn a_pack_index_that_breaks_off_is_not_kept() {
    let (hub, line, h) = setup(true).await;
    let whole = hub.bucket.get(INDEX_KEY).await.unwrap().unwrap().body;
    h.pack_support().await.unwrap().unwrap();
    line.next(&[BreaksOff; 4]);
    says(h.get(INDEX_KEY).await.unwrap_err(), "broke off");
    for _ in 0..2 {
        assert_eq!(h.get(INDEX_KEY).await.unwrap().unwrap().body, whole);
    }
    assert_eq!(hub.count("304 GET /v1/packs/index"), 1, "read whole once: {:?}", hub.counts());
}

#[tokio::test]
async fn a_write_whose_answer_got_lost_went_in() {
    let (hub, line, h) = setup(false).await;
    line.next(&[BreaksOff]);
    let tag = h.put_if_match(HEAD, "1", None).await.unwrap().expect("it was written");
    assert_eq!(tag, hub.bucket.get(HEAD).await.unwrap().unwrap().etag);
    // Sent twice, the second is refused, as the first went in.
    line.next(&[Lost]);
    let tag = h.put_if_match(HEAD, "2", Some(&tag)).await.unwrap().expect("the first of the two wrote it");
    assert_eq!(tag, hub.bucket.get(HEAD).await.unwrap().unwrap().etag);
    line.next(&[Lost]);
    assert!(h.put_if_absent("data/dev/events/news/2", "hello").await.unwrap());
    // What somebody else wrote is not one's own.
    line.next(&[Lost]);
    assert!(!h.put_if_absent("data/dev/events/news/2", "good morning").await.unwrap());
    assert!(h.put_if_match(HEAD, "2", Some("an older one")).await.unwrap().is_none());
    assert!(line.is_through());
}

#[tokio::test]
async fn a_hub_that_fails_says_nothing_of_itself() {
    let (_hub, line, h) = setup(true).await;
    line.next(&[Fails]);
    says(h.pack_support().await.unwrap_err(), "the storage doesn't answer");
    assert!(h.pack_support().await.unwrap().is_some(), "asked again");
    line.next(&[Fails]);
    says(h.describe().await.unwrap_err(), "the storage doesn't answer");
    assert!(h.describe().await.unwrap().guarded);
}
