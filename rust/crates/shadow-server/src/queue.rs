//! What waits for a client, with room for so many bytes. Whoever has more for it waits too, or finds another way: a client
//! that reads slowly, or not at all, fills no memory here.

use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// So much may wait for one client, in bytes.
pub const WAITS: usize = 256 * 1024;
/// What each thing that waits takes besides its own bytes.
pub const EACH: usize = 128;

pub struct Queue<T> {
    to: UnboundedSender<Queued<T>>,
    room: Arc<Semaphore>,
}

/// It takes its room until it is dropped.
pub struct Queued<T> {
    pub it: T,
    _room: OwnedSemaphorePermit,
}

pub enum Offer {
    Taken,
    NoRoom,
    /// Nobody takes anything out any more.
    Gone,
}

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self {
        Queue { to: self.to.clone(), room: self.room.clone() }
    }
}

/// Something that is larger than all the room waits there alone.
fn takes(bytes: usize) -> u32 {
    (bytes + EACH).min(WAITS) as u32
}

impl<T> Queue<T> {
    pub fn new() -> (Queue<T>, UnboundedReceiver<Queued<T>>) {
        let (to, from) = unbounded_channel();
        (Queue { to, room: Arc::new(Semaphore::new(WAITS)) }, from)
    }

    /// Once there is room for it. False: nobody takes anything out any more.
    pub async fn put(&self, it: T, bytes: usize) -> bool {
        let room = self.room.clone().acquire_many_owned(takes(bytes)).await;
        room.is_ok_and(|room| self.to.send(Queued { it, _room: room }).is_ok())
    }

    /// Now, or not at all.
    pub fn offer(&self, it: T, bytes: usize) -> Offer {
        if self.to.is_closed() {
            return Offer::Gone;
        }
        let Ok(room) = self.room.clone().try_acquire_many_owned(takes(bytes)) else { return Offer::NoRoom };
        if self.to.send(Queued { it, _room: room }).is_ok() { Offer::Taken } else { Offer::Gone }
    }

    pub async fn closed(&self) {
        self.to.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn what_has_no_room_waits_until_something_is_taken_out() {
        let (to, mut from) = Queue::new();
        let half = WAITS / 2 - EACH;
        assert!(to.put(1, half).await && matches!(to.offer(2, half), Offer::Taken));
        assert!(matches!(to.offer(3, 0), Offer::NoRoom));
        let put = tokio::spawn({
            let to = to.clone();
            async move { to.put(3, 10 * WAITS).await }
        });
        let one = from.recv().await.unwrap();
        drop(from.recv().await.unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(from.try_recv().is_err(), "it takes all the room, and some is still taken");
        drop(one);
        assert_eq!(from.recv().await.unwrap().it, 3);
        assert!(put.await.unwrap());
        // It holds nobody up that nothing is taken out any more.
        assert!(to.put(4, WAITS).await);
        let put = tokio::spawn({
            let to = to.clone();
            async move { to.put(5, 1).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(from);
        assert!(!put.await.unwrap() && matches!(to.offer(6, 0), Offer::Gone));
    }
}
