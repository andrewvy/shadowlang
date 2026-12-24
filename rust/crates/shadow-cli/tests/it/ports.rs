//! Ports for the servers that a test starts, maybe much later.

use std::net::TcpListener;
use std::sync::atomic::{AtomicU16, Ordering};

/// The first of `n` free ports in a row. Whatever asks the system for any free port, as many tests
/// do and every request, gets one above 32,767. So nothing takes these before the server starts.
/// Test processes that run at the same time look in different places.
pub fn free_ports(n: u16) -> u16 {
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    let own = 10_000 + (std::process::id() % 1_000) as u16 * 20;
    let free = |p| TcpListener::bind(("127.0.0.1", p)).is_ok();
    std::iter::repeat_with(|| own + TAKEN.fetch_add(n, Ordering::Relaxed)).find(|&first| (first..first + n).all(free)).unwrap()
}
