//! Resources (resources.rs): a pool of a driver's connections, with the driver's code run in a
//! runtime of the pool's own (its fuel, its handler, its grants).

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::co;
use shadow_runtime::handlers::FrozenDefs;
use shadow_runtime::resources::{Driver, DriverHandler, MakeHandler, Pool, PoolSpec, Resources};
use shadow_runtime::{Defs, EffectHandler, Error, Value};
use shadow_store::MemoryStore;
use std::collections::{HashMap, HashSet};
use std::future::poll_fn;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

const SRC: &str = r#"
// A pretend driver: a connection is a number; Random.int hands out the next one, and the
// handler logs what the driver does with Log.info.
fn d.connect(origin: Text, settings: Text): Result<Int, Text> / {Random, Log} {
  if settings == "bad" {
    Err("password authentication failed")
  } else {
    let c = Random.int(0);
    Log.info("open " ++ Int.toText(c) ++ " to " ++ origin);
    Ok(c)
  }
}
fn d.ping(c: Int): Bool / {Log} {
  Log.info("ping " ++ Int.toText(c));
  c != 2
}
fn d.close(c: Int): Unit / {Log} { Log.info("close " ++ Int.toText(c)) }
fn d.query(c: Int, q: Text): Text / {Log} {
  Log.info("query " ++ Int.toText(c));
  q ++ " on " ++ Int.toText(c)
}
// Asks, and is still at it when others get their turn.
fn d.slow(c: Int, q: Text): Text / {Log} {
  Log.info("ask " ++ Int.toText(c));
  let n = d.spin(c, 20000);
  Log.info("answer " ++ Int.toText(c));
  q
}
// One that says how the connection is afterwards.
fn d.next(c: Int): Result<Int, Text> / {Log} {
  Log.info("ping " ++ Int.toText(c));
  if c > 11 { Err("gone") } else { Ok(c + 10) }
}
fn d.sneaky(c: Int): Unit / {Db} { Db.put("x", "y") }
fn d.spin(c: Int, n: Int): Int { if n == 0 { 0 } else { 1 + d.spin(c, n - 1) } }
"#;

struct Fixture {
    defs: Arc<dyn Defs>,
    ns: HashMap<String, String>,
}

fn fixture() -> Fixture {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let store = Arc::new(MemoryStore::new());
    tokio.block_on(async {
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        cb.edit("main", &EditRequest { source: Some(SRC.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() })
            .await
            .map_err(|e| format!("{}: {:?}", e.text, e.pos))
            .unwrap();
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        let ns = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Fixture { defs: FrozenDefs::of(&cb) as Arc<dyn Defs>, ns }
    })
}

/// The handler of all connections: numbers them, keeps a log, and refuses what it doesn't know.
#[derive(Default)]
struct DriverIo {
    next: AtomicI64,
    log: Mutex<Vec<String>>,
    /// How many handlers the pool asked for.
    made: AtomicI64,
    /// Something came in on a connection that nobody uses.
    spoke: AtomicBool,
}

impl DriverHandler for DriverIo {
    fn quiet(&self) -> bool {
        !self.spoke.load(Ordering::SeqCst)
    }
    fn wait_for(&self, up_to: Option<Duration>) {
        if let Some(t) = up_to {
            self.log.lock().unwrap().push(format!("up to {}s", t.as_secs()));
        }
    }
}

fn handlers(io: &Arc<DriverIo>) -> MakeHandler {
    let io = io.clone();
    Box::new(move || {
        io.made.fetch_add(1, Ordering::SeqCst);
        io.clone()
    })
}

impl EffectHandler for DriverIo {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        match op {
            "Random.int" => Ok(Value::Int(self.next.fetch_add(1, Ordering::SeqCst) + 1)),
            "Log.info" => {
                self.log.lock().unwrap().push(args[0].as_str().unwrap_or_default().to_string());
                Ok(Value::Unit)
            }
            _ => Err(shadow_runtime::eval::rt_error("runtime", format!("the driver's handler has no {op}"))),
        }
    }
}

fn spec(f: &Fixture, settings: &str, max: usize) -> PoolSpec {
    let driver = Driver { connect: f.ns["d.connect"].clone(), ping: Some(f.ns["d.ping"].clone()), close: Some(f.ns["d.close"].clone()) };
    let grants: HashSet<String> = ["Random".to_string(), "Log".to_string()].into();
    let mut s = PoolSpec::new(driver, Value::text("tcp://db.test:5432"), Value::text(settings), grants);
    s.max = max;
    s.borrow_ms = 200;
    s
}

fn pool(f: &Fixture, settings: &str, max: usize) -> (Arc<Pool>, Arc<DriverIo>) {
    let io = Arc::new(DriverIo::default());
    (Pool::new(f.defs.clone(), spec(f, settings, max), handlers(&io)), io)
}

/// Run `body` in an evaluation coroutine, as a server's request does.
fn served<T: 'static>(body: impl FnOnce() -> T + 'static) -> T {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    local.block_on(&tokio, co::run(body)).unwrap()
}

fn log(io: &DriverIo) -> Vec<String> {
    std::mem::take(&mut *io.log.lock().unwrap())
}

#[test]
fn a_pool_reuses_connections_and_pings_old_ones() {
    fn assert_shared<T: Send + Sync>() {}
    assert_shared::<Pool>();
    assert_shared::<Resources>();

    let f = fixture();
    let (p, io) = pool(&f, "ok", 4);
    let (p2, q2) = (p.clone(), f.ns["d.query"].clone());
    let out = served(move || {
        let mut a = p2.borrow(None).unwrap();
        let r = a.call(&q2, vec![Value::text("select 1")]).unwrap();
        a.give_back();
        // Given back just now: reused without a ping.
        let mut b = p2.borrow(None).unwrap();
        let r2 = b.call(&q2, vec![Value::text("select 2")]).unwrap();
        // Two at once: a second connection.
        let c = p2.borrow(None).unwrap();
        let (bn, cn) = (b.conn().clone(), c.conn().clone());
        drop((b, c));
        (r, r2, bn, cn)
    });
    assert_eq!(out.0.as_str(), Some("select 1 on 1"));
    assert_eq!(out.1.as_str(), Some("select 2 on 1"));
    assert_eq!((out.2.as_int(), out.3.as_int()), (Some(1), Some(2)));
    assert_eq!(log(&io), vec!["open 1 to tcp://db.test:5432", "query 1", "query 1", "open 2 to tcp://db.test:5432"]);
    assert_eq!((p.open_count(), p.idle_count(), p.lent_count()), (2, 2, 0));

    // After a while idle, each is pinged before reuse; connection 2 fails its ping, so it is
    // closed and the next one is tried.
    std::thread::sleep(Duration::from_millis(1_100));
    let p2 = p.clone();
    let got = served(move || {
        let a = p2.borrow(None).unwrap();
        a.conn().as_int()
    });
    assert_eq!(got, Some(1));
    assert_eq!(log(&io), vec!["up to 5s", "ping 2", "close 2", "up to 5s", "ping 1"]);
    assert_eq!(p.open_count(), 1);

    // One that was used just now, too, if something came in on it since: the other side may have
    // hung up. When there is no time left to ask it, a new one is opened.
    io.spoke.store(true, Ordering::SeqCst);
    let (p2, q2) = (p.clone(), f.ns["d.query"].clone());
    let got = served(move || {
        let a = p2.borrow(None).unwrap().conn().as_int();
        let mut b = p2.borrow(Some(Instant::now())).unwrap();
        b.call_for(2, Some(Duration::from_secs(90)), &q2, vec![Value::text("a long one")]).unwrap();
        (a, b.conn().as_int())
    });
    assert_eq!(got, (Some(1), Some(3)));
    assert_eq!(log(&io), vec!["up to 5s", "ping 1", "close 1", "open 3 to tcp://db.test:5432", "up to 90s", "query 3"]);
    // Each has a handler of its own.
    assert_eq!((p.open_count(), io.made.load(Ordering::SeqCst)), (1, 3));
}

/// The run is dropped while it waits, as that of a `Task` branch is once another has won: what it
/// asked may not have been answered yet.
#[test]
fn a_connection_whose_call_was_dropped_is_closed() {
    let f = fixture();
    let (p, io) = pool(&f, "ok", 1);
    let (p2, slow, query) = (p.clone(), f.ns["d.slow"].clone(), f.ns["d.query"].clone());
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let run = co::run(move || p2.borrow(None).unwrap().call(&slow, vec![Value::text("one")]).map(|v| v.as_str().map(str::to_string)));
    // Dropped the first time it waits after it asked, however busy this machine is.
    let ended = tokio.block_on(async {
        let mut run = pin!(run);
        poll_fn(|cx| match run.as_mut().poll(cx) {
            Poll::Pending if io.log.lock().unwrap().iter().any(|l| l == "ask 1") => Poll::Ready(false),
            waits => waits.map(|_| true),
        })
        .await
    });
    assert!(!ended && log(&io) == ["open 1 to tcp://db.test:5432", "ask 1"]);
    assert_eq!((p.open_count(), p.idle_count(), p.lent_count()), (0, 0, 0));

    let p2 = p.clone();
    let next = served(move || p2.borrow(None).unwrap().call(&query, vec![Value::text("two")]).unwrap());
    assert_eq!(next.as_str(), Some("two on 2"));
    assert_eq!(log(&io), ["open 2 to tcp://db.test:5432", "query 2"]);
    assert_eq!((p.open_count(), p.idle_count()), (1, 1));
}

#[test]
fn a_ping_says_how_the_connection_is_afterwards() {
    let f = fixture();
    let io = Arc::new(DriverIo::default());
    let mut spec = spec(&f, "ok", 1);
    spec.driver.ping = Some(f.ns["d.next"].clone());
    let p = Pool::new(f.defs.clone(), spec, handlers(&io));
    io.spoke.store(true, Ordering::SeqCst);
    let conns = served(move || [(); 4].map(|_| p.borrow(None).unwrap().conn().as_int().unwrap()));
    assert_eq!(conns, [1, 11, 21, 2]);
}

#[test]
fn a_full_pool_makes_a_borrow_wait_then_time_out() {
    let f = fixture();
    let (p, _io) = pool(&f, "ok", 1);
    let p2 = p.clone();
    let (waited, err) = served(move || {
        let a = p2.borrow(None).unwrap();
        let t0 = Instant::now();
        let e = p2.borrow(Some(Instant::now() + Duration::from_millis(50))).err().unwrap();
        drop(a);
        (t0.elapsed(), format!("{}: {}", e.code, e.message()))
    });
    assert!(waited >= Duration::from_millis(45) && waited < Duration::from_millis(190), "{waited:?}");
    assert!(err.starts_with("timeout: no connection was free within"), "{err}");

    // One given back while another waits: the waiter gets it.
    let p2 = p.clone();
    let got = served(move || {
        let a = p2.borrow(None).unwrap();
        let p3 = p2.clone();
        tokio::task::spawn_local(co::run(move || {
            co::co_await(tokio::time::sleep(Duration::from_millis(30)));
            drop(a);
        }));
        p3.borrow(None).map(|l| l.conn().as_int())
    });
    assert_eq!(got.unwrap(), Some(1));
}

#[test]
fn driver_code_has_its_own_grants_and_fuel() {
    let f = fixture();
    let (p, io) = pool(&f, "ok", 2);
    let (sneaky, spin) = (f.ns["d.sneaky"].clone(), f.ns["d.spin"].clone());
    let p2 = p.clone();
    let (denied, fuel) = served(move || {
        let mut a = p2.borrow(None).unwrap();
        let denied = a.call(&sneaky, vec![]).err().unwrap();
        drop(a);
        let mut b = p2.borrow(None).unwrap();
        let fuel = b.call(&spin, vec![Value::Int(10_000_000)]).err().unwrap();
        (denied.code.clone(), fuel.code.clone())
    });
    assert_eq!(denied, "denied", "only the pool's grants: Db is not one");
    assert!(fuel == "fuel" || fuel == "runtime", "{fuel}");
    // A call that failed closed its connection rather than putting it back.
    assert_eq!(log(&io), vec!["open 1 to tcp://db.test:5432", "close 1", "open 2 to tcp://db.test:5432", "close 2"]);
    assert_eq!(p.open_count(), 0);
}

#[test]
fn resources_open_before_use_and_close_when_let_go() {
    let f = fixture();
    let res = Arc::new(Resources::new());
    let io = Arc::new(DriverIo::default());

    // A pool that can't connect is not kept, and says why.
    let (r2, f2, make) = (res.clone(), f.defs.clone(), handlers(&io));
    let bad = spec(&f, "bad", 2);
    let e = served(move || r2.open(f2, bad, make).err().unwrap());
    assert!(e.message().contains("password authentication failed"), "{}", e.message());
    assert!(res.keys().is_empty());

    // The same driver and settings: one pool, opened once.
    let (good, again) = (spec(&f, "ok", 2), spec(&f, "ok", 2));
    assert_eq!(good.key, again.key);
    assert_ne!(good.key, spec(&f, "other", 2).key);
    let key = good.key.clone();
    let (r2, f2, make, make2) = (res.clone(), f.defs.clone(), handlers(&io), handlers(&io));
    let held = served(move || {
        let p = r2.open(f2.clone(), good, make).unwrap();
        let p2 = r2.open(f2, again, make2).unwrap();
        assert!(Arc::ptr_eq(&p, &p2));
        p.borrow(None).unwrap()
    });
    assert_eq!(res.keys(), vec![key.clone()]);
    assert_eq!(log(&io), vec!["open 1 to tcp://db.test:5432"]);

    // Let go of while a connection is lent: no new borrows, and it closes when it comes back.
    let p = res.get(&key).unwrap();
    let res2 = res.clone();
    served(move || {
        assert_eq!(res2.retain(&HashSet::new()), vec![key]);
        assert!(p.borrow(None).is_err());
        drop(held);
        assert_eq!(p.open_count(), 0);
    });
    assert!(res.keys().is_empty());
    assert_eq!(log(&io), vec!["close 1"]);
}
