//! Resources: long-lived things a server keeps open between requests, such as a database
//! driver's connection pool. A resource is a driver plus settings, named by its key (the
//! driver's hash and the settings), so two versions that use the same driver with the same
//! settings share one pool and a deploy doesn't touch it.
//!
//! A driver is Shadowlang code: `connect(origin, settings): Result<c, Text>` makes a
//! connection value (a socket plus its session state), and optional `ping(c)` and `close(c)`
//! check one before reuse and close it. A ping says whether it still works, or gives it back as it
//! is afterwards: `Bool`, or `Result<c, Text>`. The pool keeps those values. Driver code runs in a
//! runtime of its own, with its own fuel and an effect handler of the connection (so the sockets
//! it opens belong to that, not to the request that borrowed it) and only the grants the
//! pool was given, such as `Net<tcp://db:5432>`. The app's fuel and grants are not touched.
//!
//! Everything here that runs driver code must be called in an evaluation coroutine (a
//! server's request, `co::run`), since driver code waits on I/O there.

use crate::co::{co_await, in_coroutine};
use crate::eval::{Deadline, Defs, EffectHandler, Error, Runtime, RuntimeOptions, rt_error};
use crate::value::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Most connections a pool opens unless its spec says otherwise.
pub const DEFAULT_MAX: usize = 10;
/// How long a borrow waits for a connection unless the caller's deadline is sooner.
pub const DEFAULT_BORROW_MS: u64 = 5_000;
/// Fuel for one call of driver code.
pub const DRIVER_FUEL: i64 = 2_000_000;
/// Longest one call of driver code may run (it is stopped between steps after this).
pub const DRIVER_CALL_MS: u64 = 30_000;
/// A connection idle for less than this is reused without a ping, if it is quiet.
pub const PING_AFTER_MS: u64 = 1_000;
/// How long a connection has to answer a ping.
const PING_WAIT: Duration = Duration::from_secs(5);
/// The error code of a borrow that waited too long.
pub const POOL_TIMEOUT: &str = "timeout";

/// A driver's definitions, by hash.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Driver {
    pub connect: String,
    pub ping: Option<String>,
    pub close: Option<String>,
}

/// What a pool is opened from.
pub struct PoolSpec {
    /// The resource's key: the same key means the same pool (see `key`).
    pub key: String,
    pub driver: Driver,
    /// `connect`'s arguments: the origin (made by the runtime from `--db`, never by app code) and settings.
    pub origin: Value,
    pub settings: Value,
    /// Effects driver code may perform, such as `Net<tcp://db:5432>`.
    pub grants: HashSet<String>,
    pub max: usize,
    pub borrow_ms: u64,
    pub fuel: i64,
    pub call_ms: u64,
}

impl PoolSpec {
    pub fn new(driver: Driver, origin: Value, settings: Value, grants: HashSet<String>) -> PoolSpec {
        let key = key(&driver, &origin, &settings);
        PoolSpec { key, driver, origin, settings, grants, max: DEFAULT_MAX, borrow_ms: DEFAULT_BORROW_MS, fuel: DRIVER_FUEL, call_ms: DRIVER_CALL_MS }
    }
}

/// A resource's key: its driver's definitions and its settings. Same key, same pool.
pub fn key(d: &Driver, origin: &Value, settings: &Value) -> String {
    let doc = serde_json::json!({
        "connect": d.connect, "ping": d.ping, "close": d.close,
        "origin": crate::value::to_json(origin), "settings": crate::value::to_json(settings),
    });
    let mut h = sha2::Sha256::default();
    sha2::Digest::update(&mut h, doc.to_string().as_bytes());
    format!("res_{}", &hex::encode(sha2::Digest::finalize(h))[..32])
}

/// What the driver's code of one connection runs with. What it opens (sockets) closes with it.
pub trait DriverHandler: EffectHandler {
    /// Whether nothing has come in since the driver read last. If the other side hung up, it isn't.
    fn quiet(&self) -> bool {
        true
    }
    /// How long each wait may take from now on (None: as long as usual).
    fn wait_for(&self, _: Option<Duration>) {}
}

/// Makes the handler of a new connection.
pub type MakeHandler = Box<dyn Fn() -> Arc<dyn DriverHandler> + Send + Sync>;

/// One open connection.
struct Link {
    /// The driver's value for it.
    conn: Value,
    io: Arc<dyn DriverHandler>,
}

struct Idle {
    link: Link,
    since: Instant,
}

/// A pool of a driver's connections.
pub struct Pool {
    spec: PoolSpec,
    defs: Arc<dyn Defs>,
    make: MakeHandler,
    idle: Mutex<Vec<Idle>>,
    /// Connections to close at the next chance (given back outside a coroutine, or after a drain).
    doomed: Mutex<Vec<Link>>,
    permits: Arc<Semaphore>,
    /// Connections open now, idle or lent.
    open: AtomicUsize,
    lent: AtomicUsize,
    closing: AtomicBool,
}

impl Pool {
    pub fn new(defs: Arc<dyn Defs>, spec: PoolSpec, make: MakeHandler) -> Arc<Pool> {
        let permits = Arc::new(Semaphore::new(spec.max.max(1)));
        Arc::new(Pool {
            make,
            spec,
            defs,
            idle: Mutex::new(vec![]),
            doomed: Mutex::new(vec![]),
            permits,
            open: AtomicUsize::new(0),
            lent: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
        })
    }

    pub fn key(&self) -> &str {
        &self.spec.key
    }
    pub fn open_count(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
    pub fn idle_count(&self) -> usize {
        self.idle.lock().unwrap().len()
    }
    pub fn lent_count(&self) -> usize {
        self.lent.load(Ordering::SeqCst)
    }
    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    /// Run driver code `f(args)` in a runtime of the pool's own: its fuel (for `n` things), its
    /// grants, what the connection has open. It may take as long as a call usually may, or `up_to`.
    /// The memory it takes is that of the run it is called in.
    fn run(&self, io: &Arc<dyn DriverHandler>, n: usize, up_to: Option<Duration>, f: &str, args: Vec<Value>) -> Result<Value, Error> {
        let fuel = self.spec.fuel.saturating_mul(n as i64);
        let rt = Runtime::new(self.defs.clone(), RuntimeOptions { handler: io.clone(), granted: Some(self.spec.grants.clone()), fuel: Some(fuel) });
        let rt = rt.keeping_time().memory_limit(None);
        let longest = up_to.unwrap_or(Duration::from_millis(self.spec.call_ms));
        rt.set_deadline(Some(Deadline { at: Instant::now() + longest, default: false }));
        io.wait_for(up_to);
        let r = rt.call_value(&Value::fn_ref(f), args);
        io.wait_for(None);
        r
    }

    /// Open one connection and give it back, so a pool that can't connect (bad password, host
    /// down) is known before anything switches to it.
    pub fn check(self: &Arc<Self>) -> Result<(), Error> {
        let lease = self.borrow(None)?;
        lease.give_back();
        Ok(())
    }

    /// Borrow a connection, waiting until `deadline` (or the pool's own borrow time, if
    /// sooner) for one to be free. An idle one is pinged first if it has sat a while, or if
    /// something came in on it since; one that fails the ping is closed and another tried, as long
    /// as there is time. With none idle, a new one is opened.
    pub fn borrow(self: &Arc<Self>, deadline: Option<Instant>) -> Result<Lease, Error> {
        if self.is_closing() {
            return Err(rt_error("runtime", "this resource is closing: the version that used it is no longer served"));
        }
        self.close_doomed();
        let mut until = Instant::now() + Duration::from_millis(self.spec.borrow_ms);
        if let Some(d) = deadline {
            until = until.min(d);
        }
        let permit = match self.permits.clone().try_acquire_owned() {
            Ok(p) => p,
            Err(_) => {
                let wait = until.saturating_duration_since(Instant::now());
                let sem = self.permits.clone();
                match co_await(async move { tokio::time::timeout(wait, sem.acquire_owned()).await }) {
                    Ok(Ok(p)) => p,
                    Ok(Err(_)) => return Err(rt_error("runtime", "this resource is closed")),
                    Err(_) => {
                        return Err(rt_error(POOL_TIMEOUT, format!("no connection was free within {} ms (all {} in use)", wait.as_millis(), self.spec.max)));
                    }
                }
            }
        };
        loop {
            let next = self.idle.lock().unwrap().pop();
            let Some(Idle { mut link, since }) = next else { break };
            let fresh = since.elapsed() < Duration::from_millis(PING_AFTER_MS) && link.io.quiet();
            if fresh || (Instant::now() < until && self.healthy(&mut link)) {
                return Ok(self.lend(link, permit));
            }
            self.close_link(link);
        }
        // If this fails, what it opened goes with the handler.
        let io = (self.make)();
        let made = self.run(&io, 1, None, &self.spec.driver.connect, vec![self.spec.origin.clone(), self.spec.settings.clone()])?;
        match made {
            Value::Ctor(c) if c.c.as_ref() == "Ok" => {
                self.open.fetch_add(1, Ordering::SeqCst);
                Ok(self.lend(Link { conn: c.a.first().cloned().unwrap_or_default(), io }, permit))
            }
            Value::Ctor(c) if c.c.as_ref() == "Err" => {
                let why = c.a.first().and_then(|v| v.as_str()).unwrap_or("no reason given").to_string();
                Err(rt_error("runtime", format!("the driver could not connect: {why}")))
            }
            _ => Err(rt_error("runtime", "the driver's connect must return Ok(connection) or Err(reason)")),
        }
    }

    fn lend(self: &Arc<Self>, link: Link, permit: OwnedSemaphorePermit) -> Lease {
        self.lent.fetch_add(1, Ordering::SeqCst);
        Lease { pool: self.clone(), link: Some(link), broken: false, calling: false, _permit: Some(permit) }
    }

    /// Whether the driver's `ping` says this connection still works (true with no ping). What the
    /// ping read ahead is in the value that it gives back.
    fn healthy(&self, link: &mut Link) -> bool {
        let Some(ping) = &self.spec.driver.ping else { return true };
        match self.run(&link.io, 1, Some(PING_WAIT), ping, vec![link.conn.clone()]) {
            Ok(Value::Bool(b)) => b,
            Ok(Value::Ctor(c)) if c.c.as_ref() == "Ok" => {
                link.conn = c.a.first().cloned().unwrap_or_default();
                true
            }
            _ => false,
        }
    }

    /// Close a connection with the driver's `close` (now, in a coroutine; else at the next chance).
    fn close_link(&self, link: Link) {
        if !in_coroutine() {
            self.doomed.lock().unwrap().push(link);
            return;
        }
        if let Some(close) = &self.spec.driver.close {
            // A connection that won't close cleanly is dropped all the same.
            let _ = self.run(&link.io, 1, None, close, vec![link.conn]);
        }
        self.open.fetch_sub(1, Ordering::SeqCst);
    }

    fn close_doomed(&self) {
        if !in_coroutine() {
            return;
        }
        let doomed = std::mem::take(&mut *self.doomed.lock().unwrap());
        for link in doomed {
            self.close_link(link);
        }
    }

    /// Stop lending and close every idle connection; lent ones close as they come back.
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let idle = std::mem::take(&mut *self.idle.lock().unwrap());
        for i in idle {
            self.close_link(i.link);
        }
        self.close_doomed();
    }
}

/// A borrowed connection. Give it back with `give_back` (or drop it); mark it `broken` after an
/// error or a timeout so it is closed rather than reused.
pub struct Lease {
    pool: Arc<Pool>,
    link: Option<Link>,
    broken: bool,
    /// A call on it has begun and not ended.
    calling: bool,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    fn link(&self) -> &Link {
        self.link.as_ref().expect("a lease holds its connection until it ends")
    }
    /// The connection value, to pass to driver code.
    pub fn conn(&self) -> &Value {
        &self.link().conn
    }
    /// Keep a new value for the connection (driver code returned its changed session state).
    pub fn replace(&mut self, conn: Value) {
        self.link.as_mut().expect("a lease holds its connection until it ends").conn = conn;
    }
    /// Close it when it comes back instead of reusing it.
    pub fn broken(&mut self) {
        self.broken = true;
    }
    /// Run driver code with the connection as its first argument, in the pool's runtime. An
    /// error marks the connection broken.
    pub fn call(&mut self, f: &str, args: Vec<Value>) -> Result<Value, Error> {
        self.call_for(1, None, f, args)
    }
    /// The same to do `n` things in one call, with a call's fuel for each. If the other side may
    /// work on them for longer than a call usually takes, `up_to` says how long.
    pub fn call_for(&mut self, n: usize, up_to: Option<Duration>, f: &str, mut args: Vec<Value>) -> Result<Value, Error> {
        args.insert(0, self.conn().clone());
        self.calling = true;
        let r = self.pool.run(&self.link().io, n, up_to, f, args);
        self.calling = false;
        if r.is_err() {
            self.broken = true;
        }
        r
    }
    pub fn pool(&self) -> &Arc<Pool> {
        &self.pool
    }
    pub fn give_back(self) {
        drop(self)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(link) = self.link.take() else { return };
        self.pool.lent.fetch_sub(1, Ordering::SeqCst);
        if self.calling {
            // The run was dropped while it waited, as in a branch of a `Task` that is stopped. What
            // the other side still sends would answer the next question, so nothing more is asked
            // here, not even to close: its sockets go with its handler.
            drop(link);
            self.pool.open.fetch_sub(1, Ordering::SeqCst);
        } else if self.broken || self.pool.is_closing() {
            self.pool.close_link(link);
        } else {
            self.pool.idle.lock().unwrap().push(Idle { link, since: Instant::now() });
        }
        // The permit goes back after the connection is idle (or closed), so the next borrow finds it.
        self._permit.take();
    }
}

/// A server's resources, by key. A deploy opens what the new version needs before it
/// switches (`open`), then lets go of what no version served uses (`retain`); a pool let
/// go of closes its idle connections at once and the lent ones as they come back.
#[derive(Default)]
pub struct Resources {
    pools: Mutex<HashMap<String, Arc<Pool>>>,
}

impl Resources {
    pub fn new() -> Resources {
        Resources::default()
    }

    pub fn get(&self, key: &str) -> Option<Arc<Pool>> {
        self.pools.lock().unwrap().get(key).cloned()
    }

    pub fn keys(&self) -> Vec<String> {
        let mut k: Vec<String> = self.pools.lock().unwrap().keys().cloned().collect();
        k.sort();
        k
    }

    /// The pool for this spec: the one already open under its key, or a new one, checked by
    /// opening a connection. A pool that can't connect is not kept, and the error says why,
    /// so a swap that needs it doesn't happen.
    pub fn open(&self, defs: Arc<dyn Defs>, spec: PoolSpec, make: MakeHandler) -> Result<Arc<Pool>, Error> {
        if let Some(p) = self.get(&spec.key) {
            return Ok(p);
        }
        let key = spec.key.clone();
        let pool = Pool::new(defs, spec, make);
        pool.check()?;
        let mut pools = self.pools.lock().unwrap();
        // Another request may have opened it meanwhile: keep the first.
        if let Some(p) = pools.get(&key) {
            let p = p.clone();
            drop(pools);
            pool.close();
            return Ok(p);
        }
        pools.insert(key, pool.clone());
        Ok(pool)
    }

    /// Keep only the pools these keys name (what the versions still served use); close the rest.
    pub fn retain(&self, keep: &HashSet<String>) -> Vec<String> {
        let gone: Vec<Arc<Pool>> = {
            let mut pools = self.pools.lock().unwrap();
            let names: Vec<String> = pools.keys().filter(|k| !keep.contains(*k)).cloned().collect();
            names.iter().filter_map(|k| pools.remove(k)).collect()
        };
        let keys = gone.iter().map(|p| p.key().to_string()).collect();
        for p in gone {
            p.close();
        }
        keys
    }

    /// Close everything (a server shutting down, after it drained).
    pub fn close_all(&self) {
        self.retain(&HashSet::new());
    }
}
