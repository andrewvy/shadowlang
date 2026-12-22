//! Resources: long-lived things a server keeps open between requests, such as a database
//! driver's connection pool. A resource is a driver plus settings, named by its key (the
//! driver's hash and the settings), so two versions that use the same driver with the same
//! settings share one pool and a deploy doesn't touch it.
//!
//! A driver is Shadowlang code: `connect(origin, settings): Result<c, Text>` makes a
//! connection value (a socket plus its session state), and optional `ping(c)` and `close(c)`
//! check one before reuse and close it. The pool keeps those values. Driver code runs in a
//! runtime of its own, with its own fuel and the pool's own effect handler (so the sockets it
//! opens belong to the pool, not to the request that borrowed it) and only the grants the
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
/// A connection idle for less than this is reused without a ping.
pub const PING_AFTER_MS: u64 = 1_000;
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

/// Makes the effect handler a pool's driver code runs with: one per pool, so what it opens
/// (sockets) is the pool's.
pub type MakeHandler = Box<dyn FnOnce() -> Arc<dyn EffectHandler> + Send>;

struct Idle {
    conn: Value,
    since: Instant,
}

/// A pool of a driver's connections.
pub struct Pool {
    spec: PoolSpec,
    defs: Arc<dyn Defs>,
    handler: Arc<dyn EffectHandler>,
    idle: Mutex<Vec<Idle>>,
    /// Connections to close at the next chance (given back outside a coroutine, or after a drain).
    doomed: Mutex<Vec<Value>>,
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
            handler: make(),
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

    /// Run driver code `f(args)` in a runtime of the pool's own: its fuel, its handler, its grants.
    pub fn run(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
        self.run_with(self.spec.fuel, f, args)
    }

    fn run_with(&self, fuel: i64, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
        let rt = Runtime::new(self.defs.clone(), RuntimeOptions { handler: self.handler.clone(), granted: Some(self.spec.grants.clone()), fuel: Some(fuel) })
            .keeping_time();
        rt.set_deadline(Some(Deadline { at: Instant::now() + Duration::from_millis(self.spec.call_ms), default: false }));
        rt.call_value(f, args)
    }

    /// Open one connection and give it back, so a pool that can't connect (bad password, host
    /// down) is known before anything switches to it.
    pub fn check(self: &Arc<Self>) -> Result<(), Error> {
        let lease = self.borrow(None)?;
        lease.give_back();
        Ok(())
    }

    /// Borrow a connection, waiting until `deadline` (or the pool's own borrow time, if
    /// sooner) for one to be free. An idle one is pinged first if it has sat a while; one that
    /// fails the ping is closed and another tried. With none idle, a new one is opened.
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
            let Some(idle) = next else { break };
            if idle.since.elapsed() < Duration::from_millis(PING_AFTER_MS) || self.healthy(&idle.conn) {
                return Ok(self.lend(idle.conn, permit));
            }
            self.close_conn(idle.conn);
        }
        let made = self.run(&Value::fn_ref(&self.spec.driver.connect), vec![self.spec.origin.clone(), self.spec.settings.clone()])?;
        match made {
            Value::Ctor(c) if c.c.as_ref() == "Ok" => {
                self.open.fetch_add(1, Ordering::SeqCst);
                Ok(self.lend(c.a.first().cloned().unwrap_or_default(), permit))
            }
            Value::Ctor(c) if c.c.as_ref() == "Err" => {
                let why = c.a.first().and_then(|v| v.as_str()).unwrap_or("no reason given").to_string();
                Err(rt_error("runtime", format!("the driver could not connect: {why}")))
            }
            _ => Err(rt_error("runtime", "the driver's connect must return Ok(connection) or Err(reason)")),
        }
    }

    fn lend(self: &Arc<Self>, conn: Value, permit: OwnedSemaphorePermit) -> Lease {
        self.lent.fetch_add(1, Ordering::SeqCst);
        Lease { pool: self.clone(), conn: Some(conn), broken: false, _permit: Some(permit) }
    }

    /// Whether the driver's `ping` says this connection still works (true with no ping).
    fn healthy(&self, conn: &Value) -> bool {
        let Some(ping) = &self.spec.driver.ping else { return true };
        match self.run(&Value::fn_ref(ping), vec![conn.clone()]) {
            Ok(Value::Bool(b)) => b,
            Ok(Value::Ctor(c)) => c.c.as_ref() == "Ok",
            _ => false,
        }
    }

    /// Close a connection with the driver's `close` (now, in a coroutine; else at the next chance).
    fn close_conn(&self, conn: Value) {
        if !in_coroutine() {
            self.doomed.lock().unwrap().push(conn);
            return;
        }
        if let Some(close) = &self.spec.driver.close {
            // A connection that won't close cleanly is dropped all the same.
            let _ = self.run(&Value::fn_ref(close), vec![conn]);
        }
        self.open.fetch_sub(1, Ordering::SeqCst);
    }

    fn close_doomed(&self) {
        if !in_coroutine() {
            return;
        }
        let doomed = std::mem::take(&mut *self.doomed.lock().unwrap());
        for c in doomed {
            self.close_conn(c);
        }
    }

    /// Stop lending and close every idle connection; lent ones close as they come back.
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        let idle = std::mem::take(&mut *self.idle.lock().unwrap());
        for i in idle {
            self.close_conn(i.conn);
        }
        self.close_doomed();
    }
}

/// A borrowed connection. Give it back with `give_back` (or drop it); mark it `broken` after an
/// error or a timeout so it is closed rather than reused.
pub struct Lease {
    pool: Arc<Pool>,
    conn: Option<Value>,
    broken: bool,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    /// The connection value, to pass to driver code.
    pub fn conn(&self) -> &Value {
        self.conn.as_ref().expect("a lease holds its connection until it ends")
    }
    /// Keep a new value for the connection (driver code returned its changed session state).
    pub fn replace(&mut self, conn: Value) {
        self.conn = Some(conn);
    }
    /// Close it when it comes back instead of reusing it.
    pub fn broken(&mut self) {
        self.broken = true;
    }
    /// Run driver code with the connection as its first argument, in the pool's runtime. An
    /// error marks the connection broken.
    pub fn call(&mut self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
        self.call_for(1, f, args)
    }
    /// The same to do `n` things in one call, with a call's fuel for each.
    pub fn call_for(&mut self, n: usize, f: &Value, mut args: Vec<Value>) -> Result<Value, Error> {
        args.insert(0, self.conn().clone());
        let r = self.pool.run_with(self.pool.spec.fuel.saturating_mul(n as i64), f, args);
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
        let Some(conn) = self.conn.take() else { return };
        self.pool.lent.fetch_sub(1, Ordering::SeqCst);
        if self.broken || self.pool.is_closing() {
            self.pool.close_conn(conn);
        } else {
            self.pool.idle.lock().unwrap().push(Idle { conn, since: Instant::now() });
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
