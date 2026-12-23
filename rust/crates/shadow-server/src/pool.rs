//! Evaluation threads. Each runs a single-threaded async runtime, and each job runs
//! in its own coroutine there (shadow_runtime::co): a job that waits on the store or
//! the network is suspended and the thread runs other jobs meanwhile. Fuel ticks
//! also let other jobs run, so one long computation does not hold up the rest.
//!
//! What a job waits for runs on the thread's own stack, not on the coroutine's. With `CodeStore`
//! that is a whole code store, which walks through code that people wrote: it needs as much stack
//! as any other place that does.

use shadow_core::nested;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{mpsc, oneshot};

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Worker {
    tx: mpsc::UnboundedSender<Job>,
    busy: Arc<AtomicUsize>,
}

pub struct Pool {
    workers: Vec<Worker>,
    next: AtomicUsize,
}

impl Pool {
    /// `threads` evaluation threads (0: one per CPU).
    pub fn new(threads: usize) -> Arc<Pool> {
        let n = if threads == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) } else { threads };
        let workers = (0..n)
            .map(|i| {
                let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
                let busy = Arc::new(AtomicUsize::new(0));
                let busy2 = busy.clone();
                std::thread::Builder::new()
                    .name(format!("shadow-eval-{i}"))
                    .stack_size(nested::STACK)
                    .spawn(move || {
                        let rt =
                            tokio::runtime::Builder::new_current_thread().thread_stack_size(nested::STACK).enable_all().build().expect("an evaluation runtime");
                        let local = tokio::task::LocalSet::new();
                        local.block_on(&rt, async move {
                            while let Some(job) = rx.recv().await {
                                let busy = busy2.clone();
                                tokio::task::spawn_local(async move {
                                    let _ = shadow_runtime::co::run(job).await;
                                    busy.fetch_sub(1, Ordering::Relaxed);
                                });
                            }
                        });
                    })
                    .expect("starting an evaluation thread");
                Worker { tx, busy }
            })
            .collect();
        Arc::new(Pool { workers, next: AtomicUsize::new(0) })
    }

    /// Run `f` in a coroutine on the least busy evaluation thread. Err if it panicked.
    pub async fn run<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        let (tx, rx) = oneshot::channel();
        // Least busy, starting from a rotating point so ties spread out.
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let n = self.workers.len();
        let w = (0..n).map(|i| &self.workers[(start + i) % n]).min_by_key(|w| w.busy.load(Ordering::Relaxed)).expect("at least one evaluation thread");
        w.busy.fetch_add(1, Ordering::Relaxed);
        let job: Job = Box::new(move || {
            let _ = tx.send(f());
        });
        if w.tx.send(job).is_err() {
            w.busy.fetch_sub(1, Ordering::Relaxed);
            return Err("the evaluation threads have stopped".into());
        }
        rx.await.map_err(|_| "evaluation stopped unexpectedly (a bug in the runtime)".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_runtime::co::co_await;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn many_waiting_jobs_share_one_thread() {
        let pool = Pool::new(1);
        let t0 = std::time::Instant::now();
        let jobs: Vec<_> = (0..200u64)
            .map(|i| {
                let pool = pool.clone();
                tokio::spawn(async move {
                    pool.run(move || {
                        co_await(tokio::time::sleep(std::time::Duration::from_millis(50)));
                        i * 2
                    })
                    .await
                })
            })
            .collect();
        let mut sum = 0;
        for j in jobs {
            sum += j.await.unwrap().unwrap();
        }
        assert_eq!(sum, (0..200u64).map(|i| i * 2).sum::<u64>());
        assert!(t0.elapsed() < std::time::Duration::from_millis(2000), "they waited together, not one after another");
    }

    /// Half of `nested::STACK` is what the deepest code there may be takes.
    #[tokio::test]
    async fn what_a_job_waits_for_has_the_stack_that_deep_code_takes() {
        fn descend(to: usize) -> usize {
            let here = std::hint::black_box([0u8; 1024]);
            let at = here.as_ptr() as usize;
            if at <= to { at } else { descend(to).min(at) }
        }
        let deep = || {
            let here = std::hint::black_box(0u8);
            let top = &raw const here as usize;
            top - descend(top - nested::STACK / 2) >= nested::STACK / 2
        };
        let pool = Pool::new(1);
        assert_eq!(pool.run(move || co_await(async move { deep() })).await, Ok(true));
        assert_eq!(pool.run(move || co_await(async move { tokio::task::spawn_blocking(deep).await.unwrap() })).await, Ok(true));
    }
}
