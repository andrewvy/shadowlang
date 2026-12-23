//! A server that keeps many projects runs code of theirs itself: their tests, the examples in
//! their docs, their routers, the rules of their tables. Each run may hold as much memory as a
//! request may, so they take turns: as many run at once as the machine has memory and cores for.
//!
//! Whoever has a turn waits for nothing but their run. Anything else may be held by somebody who
//! waits for a turn.

use crate::memory;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

/// The turns that can be had at the same time in this process.
static TURNS: LazyLock<Semaphore> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    Semaphore::new(at_once(memory::of_machine(), cores))
});

/// One for each GiB of memory, as far as there are cores for them.
fn at_once(memory: Option<u64>, cores: usize) -> usize {
    memory.map_or(cores, |bytes| bytes.div_ceil(1 << 30) as usize).clamp(1, cores)
}

/// How long a turn lasts. A run that began in it goes on to its end, which its steps bound.
const LASTS: Duration = Duration::from_secs(1);

/// The turns of one piece of work, such as all tests of a project. In each it runs as many of them
/// as there is time for, then it lets others go first.
pub struct Turns {
    all: &'static Semaphore,
    lasts: Duration,
    now: Option<Turn>,
}

struct Turn {
    held: Arc<SemaphorePermit<'static>>,
    began: Instant,
}

impl Default for Turns {
    fn default() -> Turns {
        Turns { all: &TURNS, lasts: LASTS, now: None }
    }
}

impl Turns {
    /// Whether it is its turn, with time left for another run.
    pub fn is_on(&self) -> bool {
        self.now.as_ref().is_some_and(|t| t.began.elapsed() < self.lasts)
    }

    /// Run `f` when it is its turn, on a thread where that holds up nobody else. The error says
    /// that it panicked, and how.
    pub async fn run<T: Send + 'static>(&mut self, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        if !self.is_on() {
            self.now = None;
            let held = self.all.acquire().await.map_err(|e| e.to_string())?;
            self.now = Some(Turn { held: Arc::new(held), began: Instant::now() });
        }
        let held = self.now.as_ref().map(|t| t.held.clone());
        shadow_store::off_thread(move || {
            // The turn is over when the run is, not when nobody waits for it any more.
            let _held = held;
            f()
        })
        .await
    }
}

/// Run `f` alone in a turn, as [`Turns::run`] does.
pub async fn in_turn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    Turns::default().run(f).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::time::timeout;

    #[test]
    fn a_small_machine_runs_one_at_a_time() {
        let mib = |n: u64| Some(n << 20);
        assert_eq!([mib(470), mib(985), mib(1970), mib(16_000)].map(|memory| at_once(memory, 4)), [1, 1, 2, 4]);
        assert_eq!([at_once(mib(16_000), 1), at_once(None, 4)], [1, 4]);
    }

    #[tokio::test]
    async fn a_run_keeps_its_turn_until_it_ends() {
        static ONE: Semaphore = Semaphore::const_new(1);
        let turns = || Turns { all: &ONE, lasts: LASTS, now: None };
        let soon = Duration::from_millis(50);
        let (end, ends) = std::sync::mpsc::channel::<()>();
        // Whoever asked for the first one goes away while it runs.
        assert!(timeout(soon, turns().run(move || ends.recv())).await.is_err());
        let mut next = turns();
        let mut next = std::pin::pin!(next.run(|| "ran"));
        assert!(timeout(soon, &mut next).await.is_err());
        end.send(()).unwrap();
        assert_eq!(next.await, Ok("ran"));
    }

    #[tokio::test]
    async fn whoever_had_a_turn_lets_others_go_first() {
        static ONE: Semaphore = Semaphore::const_new(1);
        let ran = Mutex::new(String::new());
        let work = async |name: char, lasts: Duration| {
            let mut turns = Turns { all: &ONE, lasts, now: None };
            for _ in 0..3 {
                let name = turns.run(move || name).await.unwrap();
                ran.lock().unwrap().push(name);
            }
        };
        let two = async |lasts: Duration| {
            tokio::join!(work('a', lasts), work('b', lasts));
            std::mem::take(&mut *ran.lock().unwrap())
        };
        assert_eq!([two(Duration::ZERO).await, two(Duration::MAX).await], ["ababab", "aaabbb"]);
    }

    #[tokio::test]
    async fn a_crash_ends_the_run_and_its_turn() {
        static ONE: Semaphore = Semaphore::const_new(1);
        let mut turns = Turns { all: &ONE, lasts: Duration::ZERO, now: None };
        let crashed = turns
            .run(|| {
                if ONE.available_permits() == 0 {
                    panic!("no")
                }
            })
            .await;
        assert!(crashed.unwrap_err().contains("panicked"));
        assert_eq!(turns.run(|| 1).await, Ok(1));
    }
}
