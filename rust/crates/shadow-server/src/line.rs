//! One WebSocket: what is said on it, what comes in, and whether the other side is still there.

use crate::server::OpenGuard;
use futures::stream::SplitStream;
use futures::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

pub(crate) type Ws = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

/// How often the other side is asked for a sign of life. Proxies drop a connection that is silent for a minute.
pub const BEAT: Duration = Duration::from_secs(25);
/// How many times it may leave that without an answer.
const UNANSWERED: u32 = 2;
/// After so many renders the other side is asked whether it has them.
const RENDERS: u64 = 4;

pub(crate) struct Line {
    /// Whatever is put in here is sent, so events and answers can come from anywhere.
    pub(crate) out: mpsc::UnboundedSender<Message>,
    writer: JoinHandle<()>,
    input: SplitStream<Ws>,
    beat: Interval,
    unanswered: u32,
    /// Goes out with each beat. A page's script doesn't hear of pings.
    pub(crate) sign: Option<Message>,
    /// The last render of a live view that went out here, and the last one that was asked for. 0: none.
    render: u64,
    asked: u64,
    _open: OpenGuard,
}

pub(crate) enum Heard {
    Text(String),
    Binary(Vec<u8>),
    /// The other side has all that was sent up to this render.
    Has(u64),
    /// The other side is done, as a browser is with a page that the reader leaves.
    Closed,
    /// The connection is gone, but nobody said that they are done.
    Lost,
}

pub(crate) fn close_msg(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.to_string().into() }))
}

impl Line {
    pub(crate) fn new(ws: Ws, beat: Duration, open: OpenGuard) -> Line {
        let (mut sink, input) = ws.split();
        let (out, mut rx) = mpsc::unbounded_channel::<Message>();
        let writer = tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                let closing = matches!(m, Message::Close(_));
                if sink.send(m).await.is_err() || closing {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let mut beat = interval_at(Instant::now() + beat, beat);
        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Line { out, writer, input, beat, unanswered: 0, sign: None, render: 0, asked: 0, _open: open }
    }

    /// What comes in next. Nothing is lost when this is dropped before it has an answer.
    pub(crate) async fn hear(&mut self) -> Heard {
        loop {
            tokio::select! {
                // An answer that is there already counts, however late it is read.
                biased;
                m = self.input.next() => {
                    self.unanswered = 0;
                    match m {
                        Some(Ok(Message::Text(t))) => return Heard::Text(t),
                        Some(Ok(Message::Binary(b))) => return Heard::Binary(b),
                        // Any other code is of an error, or of a proxy that starts again.
                        Some(Ok(Message::Close(c))) if c.as_ref().is_none_or(|c| matches!(c.code, CloseCode::Normal | CloseCode::Away)) => return Heard::Closed,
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
                    if self.unanswered == UNANSWERED {
                        return Heard::Lost;
                    }
                    self.unanswered += 1;
                    self.ask();
                    if let Some(sign) = &self.sign {
                        let _ = self.out.send(sign.clone());
                    }
                }
            }
        }
    }

    fn ask(&mut self) {
        self.asked = self.render;
        let what = if self.render == 0 { vec![] } else { self.render.to_be_bytes().to_vec() };
        let _ = self.out.send(Message::Ping(what));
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
    }
}
