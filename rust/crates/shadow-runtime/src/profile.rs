//! An opt-in profile of where served requests spend their time: `SHADOW_PROFILE=<file>` makes
//! every run count, per named function (by hash, inclusive of what it calls), per builtin and per
//! effect operation, how often it ran and for how long, and write the totals to `<file>` (the
//! slowest first) every two seconds. Off, it costs one relaxed load per call.
//!
//! Only wall-clock time is recorded, never used: evaluation takes the same steps with or without
//! it, so pure evaluation stays deterministic.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 0: not checked yet, 1: off, 2: on.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Whether this process records a profile.
#[inline]
pub fn on() -> bool {
    match STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os("SHADOW_PROFILE").is_some_and(|v| !v.is_empty());
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Tally {
    n: u64,
    t: Duration,
}

thread_local! {
    static LOCAL: RefCell<HashMap<String, Tally>> = RefCell::new(HashMap::new());
}

struct Global {
    all: HashMap<String, Tally>,
    written: Instant,
}

fn global() -> &'static Mutex<Global> {
    static G: OnceLock<Mutex<Global>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(Global { all: HashMap::new(), written: Instant::now() }))
}

/// Count one call of `what` that took `t`. `what` is `fn <hash>`, `builtin <name>` or `effect <op>`.
pub fn add(what: &str, t: Duration) {
    LOCAL.with(|l| {
        let mut l = l.borrow_mut();
        match l.get_mut(what) {
            Some(x) => {
                x.n += 1;
                x.t += t;
            }
            None => {
                l.insert(what.to_string(), Tally { n: 1, t });
            }
        }
    });
}

/// Count one call straight into the process's totals (for threads that never end a run).
pub fn add_global(what: &str, t: Duration) {
    if !on() {
        return;
    }
    let mut g = global().lock().unwrap();
    let e = g.all.entry(what.to_string()).or_default();
    e.n += 1;
    e.t += t;
}

/// Time `f` as `what`, when profiling.
#[inline]
pub fn time<T>(what: impl FnOnce() -> String, f: impl FnOnce() -> T) -> T {
    if !on() {
        return f();
    }
    let t0 = Instant::now();
    let out = f();
    add(&what(), t0.elapsed());
    out
}

/// Move this thread's counts into the process's, and write the file if two seconds have passed.
/// Called when a run ends.
pub fn flush() {
    if !on() {
        return;
    }
    let mine = LOCAL.with(|l| std::mem::take(&mut *l.borrow_mut()));
    let mut g = global().lock().unwrap();
    for (k, v) in mine {
        let e = g.all.entry(k).or_default();
        e.n += v.n;
        e.t += v.t;
    }
    if g.written.elapsed() >= Duration::from_secs(2) {
        g.written = Instant::now();
        let mut rows: Vec<(&String, &Tally)> = g.all.iter().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1.t));
        let mut out = String::from("total ms\tcalls\tus/call\twhat\n");
        for (k, v) in rows.iter().take(200) {
            out.push_str(&format!("{:.1}\t{}\t{:.2}\t{k}\n", v.t.as_secs_f64() * 1000.0, v.n, v.t.as_secs_f64() * 1e6 / v.n.max(1) as f64));
        }
        if let Some(p) = std::env::var_os("SHADOW_PROFILE") {
            let _ = std::fs::write(p, out);
        }
    }
}
