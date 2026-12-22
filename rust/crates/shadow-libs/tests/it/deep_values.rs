//! A value can nest far deeper than the stack: a list built by recursion is one constructor
//! inside the next. Comparing, showing, rendering and dropping it must not recurse per level,
//! and writing it where recursion reads it back is refused.

use crate::common::load;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions};
use std::sync::Arc;

const SRC: &str = r#"
type Chain = ChainEnd | Link(Int, Chain)
type Nest = Nest(List<Nest>)
type Price = { cents: Int }
impl Order<Price> { fn compare(a: Price, b: Price): Ordering { Order.compare(b.cents, a.cents) } }
impl Show<Price> { fn show(p: Price): Text { "$" ++ Int.toText(p.cents) } }
type Bill = Paid | Owed(Price, Bill)
type Crate<a> = { items: List<a> }
impl<a: Order> Order<Crate<a>> { fn compare(x: Crate<a>, y: Crate<a>): Ordering { Order.compare(y.items, x.items) } }
type Shelf = { crate: Crate<Shelf>, n: Int }

table dv.rows: Table<Int, Chain>

fn dv.chain(): Chain { List.fold(List.range(0, 50000), ChainEnd, fn(acc, x) => Link(x, acc)) }
fn dv.nest(): Nest { List.fold(List.range(0, 50000), Nest([]), fn(acc, i) => Nest([acc])) }
fn dv.bill(last: Bill): Bill { List.fold(List.range(0, 50000), last, fn(acc, x) => Owed(Price { cents: x }, acc)) }
fn dv.shelf(last: Int): Shelf {
  List.fold(List.range(0, 4000), Shelf { crate: Crate { items: [] }, n: last }, fn(acc, i) => Shelf { crate: Crate { items: [acc] }, n: 0 })
}
fn dv.page(): Html { List.fold(List.range(0, 50000), Html.text("end"), fn(acc, i) => Html.fragment([Html.text("x"), acc])) }

fn dv.equal(): Bool { let a = dv.chain(); let b = dv.chain(); let c = dv.nest(); let d = dv.nest(); a == b && c == d }
fn dv.unequal(): Bool { dv.chain() != Link(0, dv.chain()) }
fn dv.dropped(): Int { let c = dv.chain(); let n = dv.nest(); 1 }
fn dv.closures(): Int {
  let f = List.fold(List.range(0, 50000), fn(x: Int) => x, fn(g, i) => fn(x: Int) => g(x));
  1
}
fn dv.shown(): Bool { Text.startsWith(Show.show(dv.chain()), "Link(49999, Link(49998, ") }
fn dv.ordered(): Bool { let a = dv.chain(); let b = dv.chain(); Order.compare(a, b) == Equal }
fn dv.ownInside(): Bool { Order.compare(dv.bill(Paid), dv.bill(Owed(Price { cents: 1 }, Paid))) == Less && Text.startsWith(Show.show(dv.bill(Paid)), "Owed($49999, Owed($49998, ") }
fn dv.throughOwn(): Bool { Order.compare(dv.shelf(1), dv.shelf(2)) == Less }
fn dv.hashed(): Bool { let a = dv.chain(); let b = dv.chain(); Hash.hash(a) == Hash.hash(b) }
fn dv.rendered(): Int { Text.length(Html.render(dv.page())) }
fn dv.kept(): Unit / {Db} { Table.put(dv.rows, 1, dv.chain()) }
fn dv.jsonNested(): Json { List.fold(List.range(0, 1000), Json.from(0), fn(acc, i) => Json.from([acc])) }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn deep_values_cost_no_stack() {
    let l = load(&[SRC]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    for compiled in [false, true] {
        // A small stack: recursion once per level of these values would overflow it.
        let run = |name: &'static str| {
            let (defs, h) = (defs.clone(), l.ns[name].clone());
            std::thread::Builder::new()
                .stack_size(1 << 20)
                .spawn(move || {
                    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
                    let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(50_000_000) }).compiled(compiled);
                    rt.call(&h, vec![]).map(|v| shadow_runtime::show_value(&v)).map_err(|e| (e.code.clone(), e.message()))
                })
                .unwrap()
                .join()
                .unwrap()
        };
        let ok = |name: &'static str, want: &str| assert_eq!(run(name), Ok(want.to_string()), "{name}, compiled: {compiled}");
        ok("dv.equal", "true");
        ok("dv.unequal", "true");
        ok("dv.dropped", "1");
        ok("dv.closures", "1");
        ok("dv.shown", "true");
        ok("dv.ordered", "true");
        ok("dv.ownInside", "true");
        // Code of its own runs once per level here.
        ok("dv.throughOwn", "true");
        ok("dv.hashed", "true");
        ok("dv.rendered", "50003");
        // The result itself, shown and dropped here.
        let chain = run("dv.chain").unwrap();
        assert!(chain.ends_with(&format!("Link(0, ChainEnd{}", ")".repeat(50_000))), "compiled: {compiled}");
        assert_eq!(run("dv.kept"), Err(("limit".into(), "a row is nested more than 1000 deep".into())), "compiled: {compiled}");
        assert_eq!(run("dv.jsonNested"), Err(("runtime".into(), "value is nested too deeply to encode as JSON".into())), "compiled: {compiled}");
    }
}
