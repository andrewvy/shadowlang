//! The memory that a store service has for what people send it. A few bytes can stand for a great
//! many: a pack is compressed, and a list of small lists takes fifty times its text once it is read.
//! So each request says what it takes, and waits until there is room for that.

use shadow_core::nested::values;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// What requests keep at the same time, in bytes, and what they read at the same time.
const ALL: usize = 128 << 20;

/// The most that one object may take while it is read, in bytes. Only small ones are read beside it.
pub const MOST: usize = 2 * ALL;

/// What takes less, in bytes, has room at any time: nobody waits with it for the large ones of others.
const SMALL: usize = 256 << 10;

/// What a value takes once it is read, in bytes: itself, and its part of the list that it is in.
const VALUE: usize = 190;

/// Room for the requests of one store, or of several.
#[derive(Clone)]
pub struct Room {
    kept: Arc<Semaphore>,
    read: Arc<Semaphore>,
}

impl Default for Room {
    fn default() -> Room {
        let all = || Arc::new(Semaphore::new(kib(ALL)));
        Room { kept: all(), read: all() }
    }
}

/// The part of a room that something has, until this is dropped.
pub struct Place {
    of: Arc<Semaphore>,
    has: Option<OwnedSemaphorePermit>,
}

impl Room {
    /// Waits for room to keep `bytes`. A request asks for this before it reads any of them, and only
    /// once: two that waited for more would wait for each other.
    pub async fn keep(&self, bytes: usize) -> Place {
        Place::of(&self.kept, bytes).await
    }

    /// Waits for room to read what [`takes`] `bytes`. A request asks for nothing else until it has
    /// dropped this.
    pub async fn read(&self, bytes: usize) -> Place {
        Place::of(&self.read, bytes).await
    }
}

impl Place {
    async fn of(all: &Arc<Semaphore>, bytes: usize) -> Place {
        let has = match bytes {
            ..SMALL => None,
            _ => Some(all.clone().acquire_many_owned(kib(bytes.min(ALL)) as u32).await.expect("nobody closes it")),
        };
        Place { of: all.clone(), has }
    }

    /// Makes it larger by `bytes`, if there is room for that now.
    pub fn grow(&mut self, bytes: usize) -> bool {
        let Ok(more) = self.of.clone().try_acquire_many_owned(kib(bytes.min(MOST)) as u32) else { return false };
        match &mut self.has {
            Some(has) => has.merge(more),
            None => self.has = Some(more),
        }
        true
    }
}

fn kib(bytes: usize) -> usize {
    bytes.div_ceil(1024)
}

/// What `json` takes once it is read, in bytes: about that, and seldom more.
pub fn takes(json: &str) -> usize {
    json.len() + values(json) * VALUE
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn requests_wait_for_room() {
        let room = Room::default();
        let soon = |bytes: usize| timeout(Duration::from_millis(20), room.keep(bytes));
        let half = soon(ALL / 2).await.unwrap();
        let other = soon(ALL / 2).await.unwrap();
        assert!(soon(SMALL).await.is_err());
        // What is small has room at any time, and what is read has a room of its own.
        soon(SMALL - 1).await.unwrap();
        let alone = timeout(Duration::from_millis(20), room.read(MOST)).await.unwrap();
        assert!(timeout(Duration::from_millis(20), room.read(SMALL)).await.is_err());
        drop((half, other, alone));
        drop(soon(MOST).await.unwrap());
        // One can only have more while the others leave some.
        let (mut one, half) = (soon(1).await.unwrap(), soon(ALL / 2).await.unwrap());
        assert!(one.grow(ALL / 4) && one.grow(ALL / 4) && !one.grow(1));
        drop(half);
        assert!(one.grow(ALL / 2) && !one.grow(1));
        drop(one);
        soon(MOST).await.unwrap();
    }

    #[test]
    fn a_text_takes_what_its_values_do() {
        assert_eq!(takes("\"[,[,\""), 6 + VALUE);
        assert_eq!(takes("[[0],[0]]"), 9 + 5 * VALUE);
    }
}
