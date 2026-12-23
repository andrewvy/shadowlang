//! Recipes (`Derived.of`, `Derive.get`): what a run waits for counts as its own work, and what
//! comes out depends on the recipe alone, not on where or in which branch it is waited for.

use crate::durable::Mem;
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::co;
use shadow_runtime::durable::suspended;
use shadow_runtime::eval::{BACKGROUND_FUEL, DEFAULT_FUEL, fuel_by_hand};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SRC: &str = r#"
asset photo = "photo.png"

fn turns(n: Int): Int { if n == 0 { 0 } else { turns(n - 1) } }

fn slowWork(n: Int): Int { n + turns(n) }
fn slow(n: Int): Derived<Int> { Derived.of(slowWork, n) }
fn waits(n: Int): Int / {Derive} { Derive.get(slow(n)) }
fn waitsTwice(n: Int): Int / {Derive} { Derive.get(slow(n)) + Derive.get(slow(n)) }
fn many(k: Int, n: Int): Int / {Derive} { List.fold(List.range(0, k), 0, fn(sum: Int, i: Int) => sum + Derive.get(slow(n + i))) }
fn manyInBranches(k: Int, n: Int): Int / {Derive} {
  List.fold(Task.map(List.range(0, k), fn(i: Int) => Derive.get(slow(n + i))), 0, fn(sum: Int, i: Int) => sum + i)
}

// Each of them waits for the one before.
fn sumWork(n: Int): Int / {Derive} { if n == 0 { 0 } else { n + Derive.get(sum(n - 1)) } }
fn sum(n: Int): Derived<Int> { Derived.of(sumWork, n) }
fn total(n: Int): Int / {Derive} { Derive.get(sum(n)) }
fn sameInBranches(k: Int): List<Int> / {Derive} { Task.map(List.range(0, k), fn(_i: Int) => Derive.get(sum(3))) }
fn deepInBranches(k: Int): List<Int> / {Derive} { Task.map(List.range(0, k), fn(i: Int) => Derive.get(sum(20 + 40 * i))) }

fn selfWork(inBranch: Bool): Int / {Derive} {
  if inBranch { List.length(Task.all([fn() => Derive.get(self(true))])) } else { Derive.get(self(false)) }
}
fn self(inBranch: Bool): Derived<Int> { Derived.of(selfWork, inBranch) }
fn itself(inBranch: Bool): Int / {Derive} { Derive.get(self(inBranch)) }

// In a workflow: two waits with effects between them, each made with effects of its own.
fn sheetWork(css: Text): Asset<Css> / {Derive} { Css.of(Text.join(Task.all([fn() => css, fn() => " a {}"]), "")) }
fn thumbWork(p: Asset<Image>): Asset<Image> / {Derive} { Image.encode(Image.resize(Image.decode(p), 2, 2), "png", 100) }
// Large enough to be made beside the thread that asks for it.
fn posterWork(p: Asset<Image>): Asset<Image> / {Derive} { Image.encode(Image.resize(Image.decode(p), 400, 400), "png", 100) }
fn poster(): Text / {Derive} { Asset.mediaType(Derive.get(Derived.of(posterWork, photo))) }
fn styled(): Text / {Derive, Db, Durable} {
  let sheet = Derive.get(Derived.of(sheetWork, "b {}"));
  Db.put("a", "1");
  let both = Task.both(fn() => Db.get("a"), fn() => Asset.mediaType(Derive.get(Derived.of(thumbWork, photo))));
  Durable.sleep(100);
  Db.put("b", "2");
  Text.join([Asset.mediaType(sheet), Option.withDefault(both.first, "none"), both.second], " ")
}
"#;

/// The test handler; looking up what is kept takes a moment, so that other branches go on.
struct Kept {
    inner: TestHandler,
    log: Mutex<Vec<String>>,
    /// How many recipes were made.
    made: AtomicUsize,
}

impl EffectHandler for Kept {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Derive.lookup" && co::in_coroutine() {
            co::co_await(tokio::time::sleep(Duration::from_millis(1)));
        }
        if op == "Derive.keep" {
            self.made.fetch_add(1, Ordering::SeqCst);
        }
        if !op.starts_with("Derive.") {
            self.log.lock().unwrap().push(op.to_string());
        }
        self.inner.perform(op, args)
    }
}

struct Fixture {
    defs: Arc<dyn Defs>,
    ns: HashMap<String, String>,
}

fn fixture() -> Fixture {
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio.block_on(async {
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        let req = EditRequest {
            source: Some(SRC.into()),
            author: "agent:test".into(),
            intent: "test".into(),
            assets: vec![("photo.png".into(), png.into_inner())],
            ..Default::default()
        };
        cb.edit("main", &req).await.map_err(|e| format!("{}: {:?}", e.text, e.pos)).unwrap();
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        let ns = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Fixture { defs: FrozenDefs::of(&cb) as Arc<dyn Defs>, ns }
    })
}

fn kept(f: &Fixture) -> Arc<Kept> {
    Arc::new(Kept { inner: TestHandler::new(Some(f.defs.clone())), log: Mutex::new(vec![]), made: AtomicUsize::new(0) })
}

/// Call `name` in a coroutine, as a server does, with so much fuel: what it gives and what is left.
fn served(f: &Fixture, h: &Arc<Kept>, name: &str, args: &[Value], fuel: i64, j: Option<Arc<Mem>>) -> (Result<String, Error>, i64) {
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&tokio, called(f, h, name, args, fuel, j))
}

/// The same, on the executor of whoever waits for it.
async fn called(f: &Fixture, h: &Arc<Kept>, name: &str, args: &[Value], fuel: i64, j: Option<Arc<Mem>>) -> (Result<String, Error>, i64) {
    let (defs, h, hash, args) = (f.defs.clone(), h.clone(), f.ns[name].clone(), args.to_vec());
    let run = co::run(move || {
        let mut rt = Runtime::new(defs, RuntimeOptions { handler: h, granted: None, fuel: Some(fuel) });
        if let Some(j) = j {
            rt = rt.with_journal(j);
        }
        let r = rt.call(&hash, args).map(|v| shadow_runtime::value::stringify(&shadow_runtime::to_json(&v)));
        (r, rt.fuel_left())
    });
    run.await.unwrap()
}

const FUEL: i64 = 1_000_000;

/// The steps that a call takes with nothing made yet.
fn steps(f: &Fixture, name: &str, args: &[i64]) -> i64 {
    let args: Vec<Value> = args.iter().map(|n| Value::Int(*n)).collect();
    let (r, left) = served(f, &kept(f), name, &args, FUEL, None);
    r.unwrap_or_else(|e| panic!("{name}: {}", e.text));
    FUEL - left
}

#[test]
fn a_run_pays_for_the_recipes_it_waits_for() {
    let f = fixture();
    let (itself, waited) = (steps(&f, "slowWork", &[1000]), steps(&f, "waits", &[1000]));
    assert!(itself > 2000 && (waited - itself).abs() < 20, "{itself} steps, and {waited} to wait for it");
    // It is made once.
    let twice = steps(&f, "waitsTwice", &[1000]);
    assert!((twice - waited).abs() < 20, "{twice}");
    // A recipe pays for those it waits for, and the run for all of them.
    assert!(steps(&f, "total", &[60]) - steps(&f, "total", &[30]) >= 30 * 5);
    // In branches they take what they take one after the other.
    let (in_order, together) = (steps(&f, "many", &[20, 1000]), steps(&f, "manyInBranches", &[20, 1000]));
    assert!(in_order > 20 * itself && (in_order - together).abs() < 400, "{in_order} steps in order, {together} in branches");
}

#[test]
fn a_function_run_by_hand_gets_a_jobs_steps_if_it_waits() {
    let f = fixture();
    let fuel = |name: &str| fuel_by_hand(&f.defs.get(&f.ns[name]).unwrap().as_term().unwrap().sig);
    assert_eq!([fuel("waits"), fuel("slowWork")], [BACKGROUND_FUEL, DEFAULT_FUEL]);
}

#[test]
fn a_run_that_makes_too_much_stops_and_goes_on_from_there_when_it_is_tried_again() {
    let f = fixture();
    let h = kept(&f);
    let (args, fuel) = ([Value::Int(20), Value::Int(1000)], steps(&f, "waits", &[1000]) * 8);
    for _ in 0..2 {
        let e = served(&f, &h, "many", &args, fuel, None).0.unwrap_err();
        assert_eq!(e.code, "fuel");
        assert!(
            e.text.starts_with("evaluation ran out of fuel after ")
                && e.text.contains(" steps, while it made a recipe (its work is ")
                && e.text.contains("counts as work of the run that waits for it"),
            "{}",
            e.text
        );
    }
    assert_eq!(served(&f, &h, "many", &args, fuel, None).0.unwrap(), (0..20).map(|i| 1000 + i).sum::<i64>().to_string());
}

#[test]
fn branches_wait_for_recipes_apart_from_each_other() {
    let f = fixture();
    // The same one at once, also inside others.
    let (r, _) = served(&f, &kept(&f), "sameInBranches", &[Value::Int(5)], FUEL, None);
    assert_eq!(r.unwrap(), "[6,6,6,6,6]");
    // Each may wait 64 deep, however many there are.
    let (r, _) = served(&f, &kept(&f), "deepInBranches", &[Value::Int(2)], FUEL, None);
    assert_eq!(r.unwrap(), "[210,1830]");
    let deep = served(&f, &kept(&f), "total", &[Value::Int(80)], FUEL, None).0.unwrap_err();
    assert!(deep.text.contains("more than 64 deep"), "{}", deep.text);
    // One that waits for itself fails, in a branch of its own work too.
    for in_branch in [false, true] {
        let e = served(&f, &kept(&f), "itself", &[Value::Bool(in_branch)], FUEL, None).0.unwrap_err();
        assert!(e.text.contains("waits on its own output"), "{}", e.text);
    }
}

#[test]
fn a_workflow_goes_on_after_it_waited_for_recipes() {
    let f = fixture();
    let (h, j) = (kept(&f), Arc::new(Mem::default()));
    let e = served(&f, &h, "styled", &[], FUEL, Some(j.clone())).0.unwrap_err();
    assert_eq!(suspended(&e).and_then(|s| s.until), Some(100), "{}: {}", e.code, e.text);
    j.now.store(100, Ordering::SeqCst);
    let (r, _) = served(&f, &h, "styled", &[], FUEL, Some(j.clone()));
    assert_eq!(r.unwrap_or_else(|e| panic!("{}: {}", e.code, e.text)), r#""text/css 1 image/png""#);
    assert_eq!(*h.log.lock().unwrap(), ["Db.put", "Db.get", "Db.put"], "what it did before the sleep isn't done again");
}

#[test]
fn runs_that_want_the_same_picture_at_once_make_it_once_for_each_turn() {
    let f = fixture();
    let h = kept(&f);
    // Half of the cores make recipes, one each. Whoever waits for a turn finds what was made.
    let cores = std::thread::available_parallelism().unwrap().get();
    let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let all = futures::future::join_all((0..3 * cores).map(|_| called(&f, &h, "poster", &[], FUEL, None)));
    let got = tokio::task::LocalSet::new().block_on(&tokio, all);
    assert!(got.iter().all(|(r, _)| r.as_deref().is_ok_and(|v| v == r#""image/png""#)), "{got:?}");
    let made = h.made.load(Ordering::SeqCst);
    assert!((1..=cores.div_ceil(2)).contains(&made), "made {made} times with {cores} cores");
}
