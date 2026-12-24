//! One WebSocket: what is said on it, what comes in, and whether the other side is still there.

use crate::queue::{EACH, WAITS};
use crate::server::OpenGuard;
use futures::stream::SplitStream;
use futures::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
use tokio_tungstenite::tungstenite::{Error, Message};

pub(crate) type Ws = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// How often the other side is asked for a sign of life. Proxies drop a connection that is silent for a minute.
pub const BEAT: Duration = Duration::from_secs(25);
/// How many times it may leave that without an answer.
const UNANSWERED: u32 = 2;
/// After so many renders the other side is asked whether it has them.
const RENDERS: u64 = 4;

/// Whatever is put in here is sent, so events and answers can come from anywhere.
#[derive(Clone)]
pub(crate) struct Out {
    to: mpsc::UnboundedSender<Message>,
    waiting: Arc<watch::Sender<Waiting>>,
}

/// What the other side hasn't taken yet.
#[derive(Clone, Copy, Default)]
struct Waiting {
    bytes: usize,
    /// How many messages it has taken so far.
    taken: u64,
}

impl Out {
    pub(crate) fn send(&self, m: Message) {
        let bytes = m.len() + EACH;
        self.waiting.send_modify(|w| w.bytes += bytes);
        if self.to.send(m).is_err() {
            // The connection is gone.
            self.waiting.send_modify(|w| w.bytes = 0);
        }
    }

    /// Waits as long as more than enough is on its way.
    pub(crate) async fn room(&self) {
        let _ = self.waiting.subscribe().wait_for(|w| w.bytes <= WAITS).await;
    }
}

pub(crate) struct Line {
    pub(crate) out: Out,
    writer: JoinHandle<()>,
    /// The writer hears when this is dropped.
    _last: oneshot::Sender<()>,
    /// The writer has it too, so the place is taken until the last word is out.
    open: Arc<Mutex<Option<OpenGuard>>>,
    input: SplitStream<Ws>,
    beat: Interval,
    unanswered: u32,
    /// How many messages the other side had taken at the last beat.
    taken: u64,
    /// Goes out with each beat. A page's script doesn't hear of pings.
    pub(crate) sign: Option<Message>,
    /// The last render of a live view that went out here, and the last one that was asked for. 0: none.
    render: u64,
    asked: u64,
}

pub(crate) enum Heard {
    Text(String),
    Binary(Vec<u8>),
    /// The other side has all that was sent up to this render.
    Has(u64),
    /// A message larger than this server takes. Nothing after it can be read.
    TooLarge,
    /// The other side is done, as a browser is with a page that the reader leaves.
    Closed,
    /// The connection is gone, but nobody said that they are done.
    Lost,
}

pub(crate) fn close_msg(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.to_string().into() }))
}

pub(crate) fn too_large() -> Message {
    close_msg(1009, "a message may have up to 16 MiB")
}

impl Line {
    pub(crate) fn new(ws: Ws, beat: Duration, open: OpenGuard) -> Line {
        let (mut sink, input) = ws.split();
        let open = Arc::new(Mutex::new(Some(open)));
        let (to, mut rx) = mpsc::unbounded_channel::<Message>();
        let waiting = Arc::new(watch::Sender::new(Waiting::default()));
        let (_last, last) = oneshot::channel::<()>();
        let left = waiting.clone();
        let sends = async move {
            while let Some(m) = rx.recv().await {
                let (bytes, closing) = (m.len() + EACH, matches!(m, Message::Close(_)));
                let sent = sink.send(m).await.is_ok();
                left.send_modify(|w| *w = Waiting { bytes: w.bytes - bytes, taken: w.taken + 1 });
                if !sent || closing {
                    break;
                }
            }
            // Nothing waits here any more, so what comes in says that the connection is gone.
            drop(rx);
            left.send_modify(|w| w.bytes = 0);
            let _ = sink.close().await;
        };
        let place = open.clone();
        let writer = tokio::spawn(async move {
            let _place = place;
            // Once nothing more is said, what is left has one more beat to go out.
            tokio::select! {
                _ = sends => {}
                _ = async { let _ = last.await; tokio::time::sleep(beat).await } => {}
            }
        });
        let mut beat = interval_at(Instant::now() + beat, beat);
        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Line { out: Out { to, waiting }, writer, _last, open, input, beat, unanswered: 0, taken: 0, sign: None, render: 0, asked: 0 }
    }

    /// What comes in next. While a lot waits to be sent nothing is read, so who never listens gets no more answers. Nothing
    /// is lost when this is dropped before it has one.
    pub(crate) async fn hear(&mut self) -> Heard {
        loop {
            tokio::select! {
                // An answer that is there already counts, however late it is read.
                biased;
                m = async { self.out.room().await; self.input.next().await } => {
                    self.unanswered = 0;
                    match m {
                        Some(Ok(Message::Text(t))) => return Heard::Text(t),
                        Some(Ok(Message::Binary(b))) => return Heard::Binary(b),
                        // Any other code is of an error, or of a proxy that starts again.
                        Some(Ok(Message::Close(c))) if c.as_ref().is_none_or(|c| matches!(c.code, CloseCode::Normal | CloseCode::Away)) => return Heard::Closed,
                        Some(Err(Error::Capacity(_))) => return Heard::TooLarge,
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return Heard::Lost,
                        // An answer has in it what the question had.
                        Some(Ok(Message::Pong(b))) => {
                            if let Ok(v) = b.try_into() {
                                return Heard::Has(u64::from_be_bytes(v));
                            }
                        }
                        Some(Ok(_)) => {}
                    }
                }
                _ = self.beat.tick() => {
                    let Waiting { bytes, taken } = *self.out.waiting.borrow();
                    // It is there and takes what it is sent, but hasn't come to the question yet.
                    if bytes > 0 && taken > self.taken {
                        self.unanswered = 0;
                    }
                    self.taken = taken;
                    if self.unanswered == UNANSWERED {
                        return Heard::Lost;
                    }
                    self.unanswered += 1;
                    self.ask();
                    if let Some(sign) = &self.sign {
                        self.out.send(sign.clone());
                    }
                }
            }
        }
    }

    fn ask(&mut self) {
        self.asked = self.render;
        let what = if self.render == 0 { vec![] } else { self.render.to_be_bytes().to_vec() };
        self.out.send(Message::Ping(what));
    }

    /// This render of a live view has gone out. Now and then the other side is asked whether it has it.
    pub(crate) fn drawn(&mut self, v: u64) {
        self.render = v;
        if v >= self.asked + RENDERS {
            self.ask();
        }
    }

    /// Lets go of a connection that is gone, with what still waits to be sent there.
    pub(crate) fn cut(self) {
        self.writer.abort();
        drop(self.open.lock().unwrap().take());
    }
}
