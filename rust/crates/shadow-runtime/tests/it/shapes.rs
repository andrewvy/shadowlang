//! What a type says about its values when code runs: derived traits and typed JSON walk a value
//! by the type's declaration, and a table's rows fit its type also where they come as JSON.

use crate::regions::{check, check_stops, run, saved_as};
use shadow_core::ast::Def;
use shadow_runtime::{Defs, Runtime};
use std::sync::Arc;

#[test]
fn a_type_inside_itself_has_arguments_of_its_own() {
    check(
        r#"
type Two<a, b> = { x: a, y: b, next: Option<Two<b, a>> }
type Row<a, b> = End | Cell(a, Row<b, a>)
fn two(): Two<Int, Text> { Two { x: 1, y: "a", next: Some(Two { x: "b", y: 2, next: Some(Two { x: 3, y: "c", next: None }) }) } }
fn row(last: Int): Row<Int, Text> { Cell(1, Cell("b", Cell(last, End))) }

fn shown(): List<Text> { [Show.show(two()), Show.show(row(3))] }
fn compared(): List<Bool> { [Eq.eq(two(), two()), Eq.eq(row(3), row(3)), Eq.eq(row(3), row(4)), Order.compare(row(3), row(20)) == Less, Hash.hash(row(3)) == Hash.hash(row(4))] }

fn read(t: Text): Text {
  let found: Result<Two<Int, Text>, HttpError> = Json.decode(Option.withDefault(Json.parse(t), Json.from(0)));
  match found { Ok(v) => Show.show(v), Err(e) => e.message }
}
fn right(): Text { read("{\"x\": 1, \"y\": \"a\", \"next\": {\"x\": \"b\", \"y\": 2}}") }
fn wrong(): Text { read("{\"x\": 1, \"y\": \"a\", \"next\": {\"x\": 5, \"y\": \"q\"}}") }
fn back(): Bool { let found: Result<Two<Int, Text>, HttpError> = Json.decode(Json.from(two())); found == Ok(two()) }
"#,
        &[
            (
                "shown",
                r#"["Two { next: Some(Two { next: Some(Two { next: None, x: 3, y: \"c\" }), x: \"b\", y: 2 }), x: 1, y: \"a\" }", "Cell(1, Cell(\"b\", Cell(3, End)))"]"#,
            ),
            ("compared", "[true, true, false, true, false]"),
            ("right", r#""Two { next: Some(Two { next: None, x: \"b\", y: 2 }), x: 1, y: \"a\" }""#),
            ("wrong", r#""next.x: expected Text, found 5; next.y: expected Int, found \"q\"""#),
            ("back", "true"),
        ],
    );
}

/// A page that takes nothing is made once, and remembered with what it links, since whoever runs it has to make that.
#[test]
fn a_page_that_is_remembered_says_what_it_links() {
    let (defs, ns) = saved_as(
        r#"
fn draw(n: Int): Asset<Css> / {Derive} { Css.of("b { width: ${n}px }") }
fn sheet(n: Int): Html { <link rel="stylesheet" href={Derived.of(draw, n)}/> }
fn page(): Html { <div>{sheet(1)}{sheet(2)}</div> }
fn home(): Response { Response.html(200, page()) }
"#,
        false,
    );
    for compiled in [false, true] {
        for name in ["page", "home", "home", "page"] {
            let rt = Runtime::pure(defs.clone()).compiled(compiled);
            rt.call(&ns[name], vec![]).unwrap();
            assert_eq!(rt.take_linked().len(), 2, "{name}, compiled: {compiled}");
        }
    }
}

/// The type `line` as an earlier version could leave it, once the type of its field had got a
/// parameter: it gives that nothing.
struct Older {
    defs: Arc<dyn Defs>,
    line: String,
}

impl Defs for Older {
    fn get(&self, h: &str) -> Result<Arc<Def>, shadow_runtime::Error> {
        let d = self.defs.get(h)?;
        if h != self.line {
            return Ok(d);
        }
        let mut td = serde_json::to_value(&*d).unwrap();
        *td.pointer_mut("/record/0/1/args").unwrap() = serde_json::Value::Null;
        Ok(Arc::new(serde_json::from_value(td).unwrap()))
    }
}

#[test]
fn a_type_that_an_earlier_version_left_without_an_argument_stops_the_code() {
    let src = r#"
type Part<a> = { x: a }
type Line = { part: Part<Int> }
fn read<a: Decode>(t: Text, _like: a): Result<Line, HttpError> { Json.decode(Option.withDefault(Json.parse(t), Json.from(0))) }
fn text(): Text { match read("{\"part\": {\"x\": \"a\"}}", "b") { Ok(l) => Json.encode(l), Err(e) => e.message } }
"#;
    let (defs, ns) = saved_as(src, false);
    let older: Arc<dyn Defs> = Arc::new(Older { defs: defs.clone(), line: ns["Line"].clone() });
    for (defs, want) in [(defs, r#""part.x: expected Int, found \"a\"""#), (older, "Part is given 0 of the types it takes: save the code that names it again")]
    {
        for compiled in [true, false] {
            assert_eq!(run(&defs, &ns["text"], 10_000_000, compiled).0, want, "compiled: {compiled}");
        }
    }
}

#[test]
fn tables_paths_and_recipes_are_equal_to_themselves() {
    check(
        r#"
type One = { a: Int, b: Int }
table ones: Table<Int, One>
table others: Table<Int, One>
fn a(): Field<One, Int> { .a }
fn b(): Field<One, Int> { .b }
fn work(n: Int): Text { Int.toText(n) }
fn same<a: Eq>(x: a, y: a): Bool { Eq.eq(x, y) }

fn tables(): List<Bool> { [same(ones, ones), same(ones, others)] }
fn paths(): List<Bool> { [same(a(), a()), same(a(), b()), same([Some(a())], [Some(a())])] }
fn recipes(): List<Bool> { [same(Derived.of(work, 1), Derived.of(work, 1)), same(Derived.of(work, 1), Derived.of(work, 2))] }
"#,
        &[("tables", "[true, false]"), ("paths", "[true, false, true]"), ("recipes", "[true, false]")],
    );
}

#[test]
fn requests_responses_and_markup_are_compared_by_what_they_hold() {
    check(
        r#"
type Msg = Typed(Text) | Sent(Text) | Cleared
fn sends(n: Int): fn(Text) -> Msg { if n < 3 { Typed } else { Sent } }
fn field(n: Int): Html<Msg> { <input name="q" on:input={sends(n)} /> }
fn button(n: Int): Html<Msg> { <button on:click={Cleared}>{n}</button> }
type Page = { status: Int, answer: Response }

fn markup(): List<Bool> { [field(1) == field(2), field(1) == field(3), [Some(field(1))] == [Some(field(2))], button(1) == button(2), button(1) != button(1 + 0)] }
fn requests(): List<Bool> { [Request.get("/a") == Request.get("/" ++ "a"), Request.get("/a") == Request.get("/b"), Request.get("/a") != Request.post("/a")] }
fn answers(): List<Bool> {
  let page = fn(t: Text) => Page { status: 200, answer: Response.text(200, t) };
  let a = Response.text(200, "a");
  [a == Response.text(200, "a"), a == Response.text(201, "a"), page("a") == page("" ++ "a"), [page("a")] == [page("b")]]
}
"#,
        &[("markup", "[true, false, true, false, false]"), ("requests", "[true, false, true]"), ("answers", "[true, false, true, false]")],
    );
}

#[test]
fn a_match_that_is_complete_only_inside_its_patterns_finds_the_arm() {
    const SRC: &str = r#"
type Light = Red | Amber | Green
type Two<a, b> = Two(a, b)
fn turn(x: Two<Light, Result<Bool, Text>>): Text {
  match x {
    Two(Red, Ok(true)) => "go",
    Two(Red, Ok(false)) => "stay",
    Two(_, Err("")) => "ask",
    Two(_, Err(why)) => why,
    Two(Amber, _) => "slow",
    Two(Green, Ok(run)) => if run { "run" } else { "walk" },
  }
}
fn all(): List<List<Text>> {
  let answers = [Ok(true), Ok(false), Err(""), Err("closed")];
  List.map([Red, Amber, Green], fn(l: Light) => List.map(answers, fn(a: Result<Bool, Text>) => turn(Two(l, a))))
}"#;
    check(SRC, &[("all", r#"[["go", "stay", "ask", "closed"], ["slow", "slow", "ask", "closed"], ["run", "walk", "ask", "closed"]]"#)]);
}

/// Two buttons that look the same are not equal when a click sends something else. Where the
/// function of an event is written makes no difference, nor does what else is in scope there.
#[test]
fn markup_is_the_same_only_when_its_events_send_the_same() {
    check(
        r#"
type Msg = Typed(Text) | Sent(Text) | Named(Int, Text)
fn same<a: Eq>(x: a, y: a): Bool { x == y }
fn typed(): Html<Msg> { <input on:input={fn(t: Text) => Typed(t)} /> }
fn sent(): Html<Msg> { <input on:input={fn(t: Text) => Sent(t)} /> }
fn typedToo(n: Int): Html<Msg> { let m = n + 1; if m > 0 { <input on:input={fn(t: Text) => Typed(t)} /> } else { sent() } }
fn code(): List<Bool> { [same(typed(), typed()), typed() == typedToo(1), typed() == sent(), [Some(typed())] == [Some(sent())], typed() != sent()] }

fn ending(end: Text, _n: Int): Html<Msg> { <input on:input={fn(t: Text) => Typed(t ++ end)} /> }
fn endingToo(end: Text): Html<Msg> { <input on:input={fn(t: Text) => Typed(t ++ end)} /> }
fn starting(start: Text): Html<Msg> { <input on:input={fn(t: Text) => Typed(start ++ t)} /> }
fn held(): List<Bool> {
  [ending("a", 1) == ending("a", 2), ending("a", 1) == ending("b", 1), ending("a", 1) == endingToo("a"), endingToo("a") == endingToo("b"), endingToo("a") == starting("a")]
}

fn both(a: Int, b: Text): Html<Msg> { <input on:input={fn(t: Text) => match Text.toInt(t) { Some(n) => Named(n + a, b), None => Named(a, t ++ b) }} /> }
fn bothToo(b: Text, a: Int): Html<Msg> { <input on:input={fn(t: Text) => match Text.toInt(t) { Some(n) => Named(n + a, b), None => Named(a, t ++ b) }} /> }
fn inOrder(): List<Bool> { [both(1, "x") == bothToo("x", 1), both(1, "x") == bothToo("x", 2), both(1, "x") == bothToo("y", 1)] }

// A lambda in a handler's clause is made by the evaluator, the others by compiled code.
effect Ask { fn ask(): Html<Msg> }
fn asked(end: Text): Html<Msg> {
  handle Ask.ask() with Ask { ask() => resume(<input on:input={fn(t: Text) => Typed(t ++ end)} />) }
}
fn evaluated(): List<Bool> { [same(asked("a"), asked("a")), asked("a") == asked("b"), asked("a") == endingToo("a"), endingToo("b") == asked("a")] }

fn shown<a: Show>(x: a): Html<Msg> { <input on:input={fn(t: Text) => Typed(t ++ Show.show(x))} /> }
type Loud = { n: Int }
impl Show<Loud> { fn show(l: Loud): Text { "!" ++ Int.toText(l.n) } }
impl quiet: Show<Loud> { fn show(l: Loud): Text { Int.toText(l.n) } }
fn byImpl(): List<Bool> {
  let l = Loud { n: 1 };
  let quietly = shown(l, using quiet);
  [same(shown(1), shown(1)), shown(1) == shown(2), shown(l) == shown(Loud { n: 1 }), shown(l) == quietly]
}

fn evens(n: Int): Html<Msg> { if n == 0 { <input on:input={fn(t: Text) => if Html.render(odds(0)) == t { Typed("") } else { Typed(t) }} /> } else { odds(n - 1) } }
fn odds(n: Int): Html<Msg> { if n == 0 { <input on:input={fn(t: Text) => if Html.render(evens(0)) == t { Typed("") } else { Typed(t) }} /> } else { evens(n - 1) } }
fn inCycles(): List<Bool> { [evens(0) == odds(1), evens(0) == odds(0)] }

fn files(): Response { Response.stream(200, "text/plain", fn() => Stream.write("a")) }
fn files2(): Response { Response.stream(200, "text/plain", fn() => Stream.write("b")) }
fn streams(): List<Bool> { [same(files(), files()), files() == files2()] }
"#,
        &[
            ("code", "[true, true, false, false, true]"),
            ("held", "[true, false, true, false, false]"),
            ("inOrder", "[true, false, false]"),
            ("evaluated", "[true, false, true, false]"),
            ("byImpl", "[true, false, true, false]"),
            ("inCycles", "[true, false]"),
            ("streams", "[true, false]"),
        ],
    );
}

/// A price is the same however many places it is written with; a day comes as text.
const PRICE_AND_DAY: &str = r#"
opaque type Price = { units: Int, places: Int } for price.of, price.cents, Eq.Price
fn price.of(units: Int, places: Int): Price { Price { units: units, places: places } }
fn price.cents(p: Price): Int { if p.places == 0 { p.units * 100 } else { if p.places == 1 { p.units * 10 } else { p.units } } }
impl Eq<Price> { fn eq(a: Price, b: Price): Bool { price.cents(a) == price.cents(b) } }
impl Order<Price> { fn compare(a: Price, b: Price): Ordering { Order.compare(price.cents(a), price.cents(b)) } }
impl Hash<Price> { fn hash(a: Price): Int { price.cents(a) } }
impl Show<Price> { fn show(p: Price): Text { "$" ++ Int.toText(price.cents(p)) } }
impl Decode<Price> {
  fn decode(j: Json): Result<Price, Text> { match Json.int(j) { Some(n) => Ok(price.of(n, 2)), None => Err("expected a price in cents") } }
}

opaque type Day = { n: Int } for day.of, day.n
fn day.of(n: Int): Day { Day { n: n } }
fn day.n(d: Day): Int { d.n }
impl Eq<Day> { fn eq(a: Day, b: Day): Bool { day.n(a) == day.n(b) } }
impl Order<Day> { fn compare(a: Day, b: Day): Ordering { Order.compare(day.n(b), day.n(a)) } }
impl Hash<Day> { fn hash(a: Day): Int { day.n(a) } }
impl Show<Day> { fn show(d: Day): Text { "day " ++ Int.toText(day.n(d)) } }
impl Decode<Day> {
  fn decode(j: Json): Result<Day, Text> {
    match Json.text(j) {
      Some(t) => match Text.toInt(t) { Some(n) => Ok(day.of(n)), None => Err("expected a day, found " ++ t) },
      None => Err("expected a day as text"),
    }
  }
}
"#;

#[test]
fn a_derived_trait_uses_the_impls_of_the_types_inside() {
    check(
        &format!(
            "{PRICE_AND_DAY}{}",
            r#"
type Room = Single | Double(Price)
type Booking = { day: Day, price: Price, room: Room, extras: List<Price>, note: Option<Day> }
fn booking(on: Int, units: Int, places: Int): Booking {
  let p = price.of(units, places);
  Booking { day: day.of(on), price: p, room: Double(p), extras: [p], note: Some(day.of(on)) }
}

fn shown(): Text { Show.show(booking(3, 35, 1)) }
fn equal(): List<Bool> { [Eq.eq(booking(3, 35, 1), booking(3, 350, 2)), Eq.eq(booking(3, 35, 1), booking(3, 36, 1)), Eq.eq([booking(1, 1, 0)], [booking(1, 100, 2)])] }
fn hashed(): Bool { Hash.hash(booking(3, 35, 1)) == Hash.hash(booking(3, 350, 2)) }
// The later day comes first.
fn sorted(): List<Int> { List.sort([booking(1, 2, 0), booking(3, 1, 0), booking(1, 15, 1)]) |> List.map(fn(b) => price.cents(b.price)) }

fn read(t: Text): Text {
  let found: Result<List<Booking>, HttpError> = Json.decode(Option.withDefault(Json.parse(t), Json.from(0)));
  match found { Ok(v) => Show.show(v), Err(e) => e.message }
}
fn right(): Text { read("[{\"day\": \"7\", \"price\": 350, \"room\": {\"tag\": \"Double\", \"values\": [100]}, \"extras\": [1, 2]}]") }
fn wrong(): Text { read("[{\"day\": \"7\", \"price\": 350, \"room\": \"Single\", \"extras\": [1, \"2\"]}]") }
fn wrongDay(): Text { read("[{\"day\": \"soon\", \"price\": 350, \"room\": \"Single\", \"extras\": []}]") }
"#
        ),
        &[
            ("shown", r#""Booking { day: day 3, extras: [$350], note: Some(day 3), price: $350, room: Double($350) }""#),
            ("equal", "[true, false, true]"),
            ("hashed", "true"),
            ("sorted", "[100, 150, 200]"),
            ("right", r#""[Booking { day: day 7, extras: [$1, $2], note: None, price: $350, room: Double($100) }]""#),
            ("wrong", r#""[0].extras[1]: expected a price in cents""#),
            ("wrongDay", r#""[0].day: expected a day, found soon""#),
        ],
    );
}

#[test]
fn a_derived_trait_follows_impls_through_generic_and_recursive_types() {
    check(
        &format!(
            "{PRICE_AND_DAY}{}",
            r#"
// The same items in any order are the same bag.
opaque type Bag<a> = { items: List<a> } for bag.of, bag.items
fn bag.of<a>(items: List<a>): Bag<a> { Bag { items: items } }
fn bag.items<a>(b: Bag<a>): List<a> { b.items }
fn bag.inside<a: Eq>(xs: List<a>, ys: List<a>): Bool { List.length(List.filter(xs, fn(x) => List.length(List.filter(ys, fn(y) => Eq.eq(x, y))) == 0)) == 0 }
impl<a: Eq> Eq<Bag<a>> { fn eq(x: Bag<a>, y: Bag<a>): Bool { bag.inside(bag.items(x), bag.items(y)) && bag.inside(bag.items(y), bag.items(x)) } }
impl<a: Show> Show<Bag<a>> { fn show(b: Bag<a>): Text { "Bag" ++ Show.show(bag.items(b)) } }
impl<a: Order> Order<Bag<a>> { fn compare(x: Bag<a>, y: Bag<a>): Ordering { Order.compare(bag.items(x), bag.items(y)) } }
// Reading a bag puts its items in order.
impl<a: Decode + Order> Decode<Bag<a>> {
  fn decode(j: Json): Result<Bag<a>, Text> { let r: Result<List<a>, Text> = Decode.decode(j); Ok(bag.of(List.sort(r?))) }
}

// A type inside itself, by way of a bag.
type Tree = { name: Text, on: Day, kids: Bag<Tree> }
fn leaf(name: Text): Tree { Tree { name: name, on: day.of(1), kids: bag.of([]) } }
fn tree(kids: List<Tree>): Tree { Tree { name: "top", on: day.of(2), kids: bag.of(kids) } }
fn trees(): List<Bool> { [Eq.eq(tree([leaf("a"), tree([leaf("b"), leaf("c")])]), tree([tree([leaf("c"), leaf("b")]), leaf("a")])), Eq.eq(tree([leaf("a")]), tree([leaf("b")]))] }
fn shownTree(): Text { Show.show(tree([leaf("a")])) }

// Generic code, with a type of its own around the parameter and an impl beside it.
type Page<a> = { items: Bag<a>, first: Option<a>, at: Day }
fn page<a>(items: List<a>): Page<a> { Page { items: bag.of(items), first: List.get(items, 0), at: day.of(5) } }
fn same<a: Eq>(x: Page<a>, y: Page<a>): Bool { Eq.eq(x, y) }
fn pages(): List<Bool> { [
  same(page([price.of(1, 0), price.of(2, 0)]), page([price.of(100, 2), price.of(20, 1)])),
  same(page([1, 2]), page([2, 1])),
  same(page([page([1, 2, 3])]), page([page([1, 3, 2])])),
] }
fn showPage<a: Show>(p: Page<a>): Text { Show.show(p) }
fn shownPages(): List<Text> { [showPage(page([price.of(1, 0)])), showPage(page([page([true])]))] }

fn decodePage<a: Decode + Order>(j: Json): Result<Page<a>, HttpError> { Json.decode(j) }
fn read(t: Text): Json { Option.withDefault(Json.parse(t), Json.from(0)) }
fn readPrices(): Text { let p: Result<Page<Price>, HttpError> = decodePage(read("{\"items\": [3, 1, 2], \"at\": \"4\"}")); match p { Ok(p) => Show.show(p), Err(e) => e.message } }
fn readTree(): Text {
  let p: Result<List<Page<Day>>, HttpError> = Json.decode(read("[{\"items\": [\"1\", \"9\"], \"first\": \"2\", \"at\": \"4\"}]"));
  match p { Ok(p) => Show.show(p), Err(e) => e.message }
}
fn misread(): Text { let p: Result<Page<Page<Price>>, HttpError> = Json.decode(read("{\"items\": [], \"first\": {\"items\": [1, \"x\"], \"at\": \"4\"}, \"at\": \"4\"}")); match p { Ok(p) => Show.show(p), Err(e) => e.message } }

// An impl for one use of a generic type.
type Two<a, b> = { a: a, b: b }
impl Show<Two<Text, Int>> { fn show(t: Two<Text, Int>): Text { "named " ++ t.a } }
type Both = { x: Two<Text, Int>, y: Two<Int, Int> }
fn both(): Text { Show.show(Both { x: Two { a: "n", b: 1 }, y: Two { a: 2, b: 3 } }) }
"#
        ),
        &[
            ("trees", "[true, false]"),
            ("shownTree", r#""Tree { kids: Bag[Tree { kids: Bag[], name: \"a\", on: day 1 }], name: \"top\", on: day 2 }""#),
            ("pages", "[true, false, true]"),
            (
                "shownPages",
                r#"["Page { at: day 5, first: Some($100), items: Bag[$100] }", "Page { at: day 5, first: Some(Page { at: day 5, first: Some(true), items: Bag[true] }), items: Bag[Page { at: day 5, first: Some(true), items: Bag[true] }] }"]"#,
            ),
            ("readPrices", r#""Page { at: day 4, first: None, items: Bag[$1, $2, $3] }""#),
            ("readTree", r#""[Page { at: day 4, first: Some(day 2), items: Bag[day 9, day 1] }]""#),
            ("misread", r#""first.items: [1]: expected a price in cents""#),
            ("both", r#""Both { x: named n, y: Two { a: 2, b: 3 } }""#),
        ],
    );
}

#[test]
fn equals_and_less_than_go_by_a_types_own_eq_and_order() {
    check(
        &format!(
            "{PRICE_AND_DAY}{}",
            r#"
type Line = { item: Text, on: Option<Day>, price: Price }
type Paid = Cash(Price) | Later(Day, Price) | Free
fn line(units: Int, places: Int, on: Int): Line { Line { item: "cup", on: Some(day.of(on)), price: price.of(units, places) } }
fn every(a: Price, b: Price): List<Bool> { [a == b, a != b, a < b, a <= b, a > b, a >= b] }
fn alike(): List<Bool> { every(price.of(35, 1), price.of(350, 2)) }
fn cheaper(): List<Bool> { every(price.of(35, 1), price.of(4, 0)) }
fn dearer(): List<Bool> { every(price.of(4, 0), price.of(35, 1)) }

// The later day comes first, inside other types too.
fn days(): List<Bool> { [day.of(2) < day.of(1), Some(day.of(2)) < Some(day.of(1)), [day.of(3), day.of(1)] < [day.of(2)], day.of(1) <= day.of(2), None < Some(day.of(1))] }
fn lines(): List<Bool> { [
  line(35, 1, 1) == line(350, 2, 1), line(35, 1, 1) != line(350, 2, 2), line(35, 1, 2) < line(1, 0, 1), line(35, 1, 1) < line(1, 0, 1),
  [line(35, 1, 1)] == [line(350, 2, 1)], Ok(line(1, 0, 1)) == Err(line(1, 0, 1)),
] }
fn free(): Paid { Free }
fn payments(): List<Bool> { [
  Cash(price.of(1, 0)) == Cash(price.of(10, 1)), Later(day.of(2), price.of(1, 0)) > Later(day.of(1), price.of(1, 0)), Free > Cash(price.of(9, 0)), free() == Free,
] }

// Conditions, and code for any type.
fn which(x: Price, y: Price): Text { if x < y { "first" } else { if x == y { "either" } else { "second" } } }
fn conditions(): List<Text> { [which(price.of(1, 0), price.of(2, 0)), which(price.of(1, 0), price.of(100, 2)), which(price.of(2, 0), price.of(100, 2))] }
fn least<a: Order>(x: a, y: a): a { if y < x { y } else { x } }
fn within<a: Eq>(xs: List<a>, x: a): Bool { List.fold(xs, false, fn(found, y) => found || y == x) }
fn generic(): List<Int> { [price.cents(least(price.of(2, 0), price.of(150, 2))), day.n(least(day.of(1), day.of(2))), least(2, 1)] }
fn found(): List<Bool> { [within([price.of(1, 0), price.of(2, 0)], price.of(20, 1)), within([Some(day.of(1))], None), within(["a", "b"], "b"), within([[price.of(10, 1)]], [price.of(1, 0)])] }

// Whether there is anything, whatever it is.
type Hook = { run: fn(Int) -> Int }
fn hook(): Option<Hook> { Some(Hook { run: fn(n: Int) => n }) }
fn hooks(): List<Hook> { [Hook { run: fn(n: Int) => n }] }
fn missing<a>(x: Option<a>, xs: List<a>): List<Bool> { [x == None, None != x, xs == [], [] != xs] }
fn anything(): List<List<Bool>> { [missing(hook(), []), missing(None, hooks()), [hook() == None], missing(Some(day.of(1)), [day.of(1)])] }

// Text goes by its characters' code points and Bool false first, as in a table.
fn plain(): List<Bool> { ["Z" < "a", "a" < "ab", false < true, [1, 2] < [1, 10], Some(1) > None, Bytes.fromText("a") < Bytes.fromText("b"), nothing() <= ()] }
fn nothing(): Unit { () }
"#
        ),
        &[
            ("alike", "[true, false, false, true, false, true]"),
            ("cheaper", "[false, true, true, true, false, false]"),
            ("dearer", "[false, true, false, false, true, true]"),
            ("days", "[true, true, true, false, true]"),
            ("lines", "[true, true, true, false, true, false]"),
            ("payments", "[true, false, true, true]"),
            ("conditions", r#"["first", "either", "second"]"#),
            ("generic", "[150, 2, 1]"),
            ("found", "[true, false, true, true]"),
            ("anything", "[[false, true, true, false], [true, false, false, true], [false], [false, true, false, true]]"),
            ("plain", "[true, true, true, true, true, true, true]"),
        ],
    );
}

/// Two notes are equal if their texts are, however often they were seen.
const NOTES: &str = r#"
type Note = { text: Text, seen: Int }
impl Eq<Note> { fn eq(a: Note, b: Note): Bool { a.text == b.text } }
impl Order<Note> { fn compare(a: Note, b: Note): Ordering { Order.compare(b.text, a.text) } }
table notes: Table<Text, Note>
fn note(text: Text, seen: Int): Note { Note { text: text, seen: seen } }
fn seen(k: Text): Int / {Db} { match Table.get(notes, k) { Some(n) => n.seen, None => -1 } }
"#;

#[test]
fn a_comparison_is_the_same_inside_a_transaction_and_a_handler() {
    check(
        &format!(
            "{NOTES}{}",
            r#"
fn start(): Unit / {Db} { Table.put(notes, "a", note("x", 1)); Table.put(notes, "b", note("y", 1)); }
fn same(): List<Bool> / {Db} { [Table.get(notes, "a") == Some(note("x", 9)), Table.rows(notes) == [note("x", 0), note("y", 0)], note("y", 1) < note("x", 1)] }

fn outside(): List<Bool> / {Db} { start(); same() }
fn inTransaction(): Option<List<Bool>> / {Db} { start(); Table.atomic(same) }
fn inUpdate(): Option<Note> / {Db} { start(); Table.update(notes, "a", fn(n) => if n == Some(note("x", 7)) { Some(note("equal", 2)) } else { None }) }
fn underAHandler(): List<Bool> / {Db} { start(); handle same() with Db { read(t, plan) => resume(Db.read(t, plan)) } }
// A handler that compares, itself.
fn inAHandler(): Int / {Db} {
  start();
  handle seen("a") with Db {
    read(t, plan) => { let known = note("y", 1) == note("y", 2) && note("z", 1) < note("y", 1); resume(if known { Db.read(t, plan) } else { [] }) },
  }
}
"#
        ),
        &[
            ("outside", "[true, true, true]"),
            ("inTransaction", "Some([true, true, true])"),
            ("inUpdate", r#"Some({ seen: 2, text: "equal" })"#),
            ("underAHandler", "[true, true, true]"),
            ("inAHandler", "1"),
        ],
    );
}

#[test]
fn a_conditional_write_goes_by_what_is_stored_not_by_a_types_own_eq() {
    check(
        &format!(
            "{NOTES}{}",
            r#"
// Equal to the row that is there, and not what was read: another writer got in between.
fn swaps(): List<Bool> / {Db} {
  Table.put(notes, "a", note("x", 1));
  [Table.swap(notes, "a", Some(note("x", 0)), Some(note("x", 5))), Table.swap(notes, "a", Some(note("x", 1)), Some(note("x", 5))), seen("a") == 5, Table.swap(notes, "a", Some(note("x", 1)), None)]
}
fn write(seen: Int): Bool / {Db} { handle Table.swap(notes, "a", Some(note("x", seen)), None) with Db { write(cs) => resume(Db.write(cs)) } }
fn writes(): List<Bool> / {Db} { Table.put(notes, "a", note("x", 1)); [write(0), write(1)] }
// A change to an equal row is a change.
fn updates(): List<Int> / {Db} {
  Table.put(notes, "a", note("x", 1));
  Table.update(notes, "a", fn(n) => Option.map(n, fn(n) => Note { ..n, seen: n.seen + 1 }));
  [seen("a"), match Table.atomic(fn() => { Table.put(notes, "a", note("x", 9)); seen("a") }) { Some(n) => n, None => 0 }, seen("a")]
}
"#
        ),
        &[("swaps", "[false, true, true, false]"), ("writes", "[false, true]"), ("updates", "[2, 9, 9]")],
    );
}

/// Types with JSON of their own: text, a whole number, a boolean, or anything.
const WRITTEN: &str = r#"
opaque type Price = { units: Int, places: Int } for price.of, price.text
fn price.of(units: Int, places: Int): Price { Price { units: units, places: places } }
fn price.text(p: Price): Text { Int.toText(p.units) ++ "e-" ++ Int.toText(p.places) }
impl Encode<Price> { fn encode(p: Price): Text { price.text(p) } }
impl Decode<Price> {
  fn decode(j: Json): Result<Price, Text> {
    let parts = Text.split(Option.withDefault(Json.text(j), ""), "e-");
    match [Option.andThen(List.get(parts, 0), Text.toInt), Option.andThen(List.get(parts, 1), Text.toInt)] {
      ns => match List.get(ns, 0) { Some(Some(u)) => match List.get(ns, 1) { Some(Some(p)) => Ok(price.of(u, p)), _ => Err("expected a price") }, _ => Err("expected a price") }
    }
  }
}
opaque type Day = { n: Int } for day.of, Encode.Day, Decode.Day
fn day.of(n: Int): Day { Day { n: n } }
impl Encode<Day> { fn encode(d: Day): Int { d.n } }
impl Decode<Day> { fn decode(j: Json): Result<Day, Text> { match Json.int(j) { Some(n) => Ok(Day { n: n }), None => Err("expected a day") } } }
opaque type Flag = { on: Bool } for flag.of, Encode.Flag
fn flag.of(on: Bool): Flag { Flag { on: on } }
impl Encode<Flag> { fn encode(f: Flag): Bool { f.on } }
// The same items in any order are the same bag, so it is written in one order.
opaque type Bag<a> = { items: List<a> } for bag.of, bag.items
fn bag.of<a>(items: List<a>): Bag<a> { Bag { items: items } }
fn bag.items<a>(b: Bag<a>): List<a> { b.items }
impl<a: Encode + Order> Encode<Bag<a>> { fn encode(b: Bag<a>): Json { Json.from(List.sort(bag.items(b))) } }
"#;

#[test]
fn a_type_is_written_as_its_own_module_says() {
    check(
        &format!(
            "{WRITTEN}{}",
            r#"
type Kind = Free | Paid(Price, Int)
type Line = { item: Text, price: Price, was: Option<Price>, days: List<Day>, kind: Kind, flag: Flag }
type Tree = { on: Day, kids: List<Tree> }
type Row<a> = { row: a, more: List<a>, note: Option<Text> }
fn line(): Line { Line { item: "cup", price: price.of(350, 2), was: None, days: [day.of(1), day.of(2)], kind: Paid(price.of(1, 0), 3), flag: flag.of(true) } }
fn tree(): Tree { Tree { on: day.of(1), kids: [Tree { on: day.of(2), kids: [] }] } }
fn row<a>(x: a): Row<a> { Row { row: x, more: [x], note: None } }

fn one(): List<Text> { [Json.encode(price.of(350, 2)), Json.encode(day.of(3)), Json.encode(flag.of(false)), Json.encode(bag.of([3, 1, 2]))] }
fn within(): Text { Json.encode(line()) }
fn recursive(): Text { Json.encode(tree()) }
fn generic(): Text { Json.encode([row(day.of(1)), row(day.of(2))]) }
// Code for any type is given how it is written.
fn out<a: Encode>(x: a): Text { Json.encode(Some(x)) }
fn outRow<a: Encode>(x: a): Json { Json.from(row(x)) }
fn through(): List<Text> { [out(price.of(1, 0)), out(5), out(bag.of(["b", "a"])), Json.encode(outRow(price.of(2, 1))), Json.encode(outRow("t"))] }
fn passed(): List<Json> { List.map([day.of(1), day.of(2)], Json.from) }
fn direct(): Json { Encode.encode(line().price) }
// The four functions that write JSON.
fn answered(): Text { Response.body(Response.json(200, line().days)) }
fn sent(): Text { Request.body(Request.withJson(Request.post("/"), price.of(7, 0))) }

// What is written is read back.
fn back(t: Text): Text {
  let r: Result<Row<Price>, HttpError> = Json.decode(Option.withDefault(Json.parse(t), Json.from(0)));
  match r { Ok(x) => Json.encode(x), Err(e) => e.message }
}
fn again(): Bool { let t = Json.encode(row(price.of(350, 2))); back(t) == t }
fn refused(): Text { back("{\"row\":\"1e-0\",\"more\":[\"1e-0\",\"free\"]}") }
"#
        ),
        &[
            ("one", r#"["\"350e-2\"", "3", "false", "[1,2,3]"]"#),
            (
                "within",
                r#""{\"days\":[1,2],\"flag\":true,\"item\":\"cup\",\"kind\":{\"tag\":\"Paid\",\"values\":[\"1e-0\",3]},\"price\":\"350e-2\",\"was\":null}""#,
            ),
            ("recursive", r#""{\"kids\":[{\"kids\":[],\"on\":2}],\"on\":1}""#),
            ("generic", r#""[{\"more\":[1],\"note\":null,\"row\":1},{\"more\":[2],\"note\":null,\"row\":2}]""#),
            (
                "through",
                r#"["\"1e-0\"", "5", "[\"a\",\"b\"]", "{\"more\":[\"2e-1\"],\"note\":null,\"row\":\"2e-1\"}", "{\"more\":[\"t\"],\"note\":null,\"row\":\"t\"}"]"#,
            ),
            ("passed", "[Json(1), Json(2)]"),
            ("direct", r#"Json("350e-2")"#),
            ("answered", r#""[1,2]""#),
            ("sent", r#""\"7e-0\"""#),
            ("again", "true"),
            ("refused", r#""more[1]: expected a price""#),
        ],
    );
}

#[test]
fn json_made_by_a_types_own_encode_is_held_to_the_limits_of_any_json() {
    check_stops(
        r#"
opaque type Big = { text: Text } for big.of, Encode.Big
fn big.of(n: Int, text: Text): Big { if n == 0 { Big { text: text } } else { big.of(n - 1, text ++ text) } }
impl Encode<Big> { fn encode(b: Big): Text { b.text } }
opaque type Deep = { n: Int } for deep.of, Encode.Deep
fn deep.of(n: Int): Deep { Deep { n: n } }
fn deep.json(n: Int, j: Json): Json { if n == 0 { j } else { deep.json(n - 1, Json.from([j])) } }
impl Encode<Deep> { fn encode(d: Deep): Json { deep.json(d.n, Json.from(1)) } }

// Each part is within them, but not all of it together.
fn many(): Json { let b = big.of(18, "0123456789abcdef"); Json.from(List.map(List.range(0, 17), fn(_i) => b)) }
fn nested(): Json { Json.from([deep.of(256)]) }
"#,
        &[("many", "a value's JSON grew past 64 MiB"), ("nested", "value is nested too deeply to encode as JSON")],
    );
}

#[test]
fn an_object_is_made_of_names_and_values() {
    check(
        r#"
fn made(): Text { Json.encode(Json.object(["b", "a", "b"], [Json.from(1), Json.from([2]), Json.from("last")])) }
fn uneven(): List<Text> { [Json.encode(Json.object(["a", "b"], [Json.from(1)])), Json.encode(Json.object([], [Json.from(1)]))] }
// In the order that reading its text gives, so it is the same value.
fn same(): Bool { Json.parse("{\"10\":1,\"9\":2,\"a\":3}") == Some(Json.object(["a", "10", "9"], [Json.from(3), Json.from(1), Json.from(2)])) }
"#,
        &[("made", r#""{\"b\":\"last\",\"a\":[2]}""#), ("uneven", r#"["{\"a\":1}", "{}"]"#), ("same", "true")],
    );
}

#[test]
fn a_record_literal_runs_its_fields_as_they_are_written() {
    check(
        r#"
effect Ticket { fn next(): Int }
type Four = { a: Int, b: Int, c: Int, d: Int }
type Pair<a> = { second: a, first: a }
fn from1<a>(f: fn() -> a / {Ticket}): a { handle f() with Ticket(n = 1) { next() => resume(n, n + 1) } }
fn zero(): Four { Four { a: 0, b: 0, c: 0, d: 0 } }

fn written(): Four { from1(fn() => Four { d: Ticket.next(), a: Ticket.next(), c: 9, b: Ticket.next() }) }
fn byName(): Four { from1(fn() => Four { a: Ticket.next(), b: Ticket.next(), c: Ticket.next(), d: Ticket.next() }) }
fn changed(): Four { from1(fn() => Four { c: Ticket.next(), a: Ticket.next(), ..zero() }) }
fn inside(): Four { from1(fn() => Four { d: { let x = Ticket.next(); x * 10 }, c: List.sum([Ticket.next(), Ticket.next()]), ..zero() }) }
fn both<a, e>(f: fn() -> a / {e}, g: fn() -> a / {e}): Pair<a> / {e} { Pair { second: g(), first: f() } }
fn passed(): Pair<Int> { from1(fn() => both(Ticket.next, Ticket.next)) }

// The first `?` that is written leaves first, before what comes after it runs.
fn fails(t: Text): Result<Int, Text> { Err(t) }
fn leaves(): Result<Four, Text> { Ok(Four { d: fails("d")?, a: fails("a")?, b: 1, c: 1 }) }
fn leavesFirst(): Int { from1(fn() => { let f = fn(r: Result<Int, Text>) => Ok(Four { b: r?, a: Ticket.next(), ..zero() }); let _r = f(fails("b")); Ticket.next() }) }

// It is the same record, whatever order its fields ran in.
fn same(): Bool { written() == Four { a: 2, b: 3, c: 9, d: 1 } }
fn json(): Text { Json.encode(written()) }
"#,
        &[
            ("written", "{ a: 2, b: 3, c: 9, d: 1 }"),
            ("byName", "{ a: 1, b: 2, c: 3, d: 4 }"),
            ("changed", "{ a: 2, b: 0, c: 1, d: 0 }"),
            ("inside", "{ a: 0, b: 0, c: 5, d: 10 }"),
            ("passed", "{ first: 2, second: 1 }"),
            ("leaves", r#"Err("d")"#),
            ("leavesFirst", "1"),
            ("same", "true"),
            ("json", r#""{\"a\":2,\"b\":3,\"c\":9,\"d\":1}""#),
        ],
    );
}

#[test]
fn what_a_job_or_a_workflow_carries_is_whole_and_holds_no_secret() {
    // Code for any type hides from the checker what it passes on.
    const SRC: &str = r#"
type Deep = End | In(Deep)
type Key = { of: Secret<Text> }
impl Eq<Key> { fn eq(a: Key, b: Key): Bool { false } }
fn work<a>(_x: a): Unit { () }
fn wait<a>(_x: a): Unit / {Durable} { Durable.sleep(1) }
fn queue<a: Eq>(x: a): Unit / {Jobs} { Jobs.enqueue(work, x) }
fn key(): Key { Key { of: Secret.wrap("sk_live") } }
fn deep(n: Int, d: Deep): Deep { if n == 0 { d } else { deep(n - 1, In(d)) } }
fn start<a: Eq>(x: a): Text / {Workflows} { Workflows.start(wait, x) }
fn tell<a: Eq>(s: Signal<a>, x: a): Bool / {Workflows} { Workflows.signal("wf", s, x) }

fn job(): Unit / {Jobs} { queue([Some(key())]) }
fn jobInTransaction(): Option<Unit> / {Jobs} { Table.atomic(fn() => queue(key())) }
fn jobUnderAHandler(): Unit / {Db, Jobs} { handle queue(key()) with Db { write(cs) => resume(Db.write(cs)) } }
fn workflow(): Text / {Workflows} { start(key()) }
fn deepJob(): Unit / {Jobs} { queue(deep(1100, End)) }
fn deepWorkflow(): Text / {Workflows} { start(deep(1100, End)) }
signal sent: Deep
fn deepSignal(): Bool / {Workflows} { tell(sent, deep(1100, End)) }

// The secrets of an environment are there by their names.
fn named(): Unit / {Jobs, Secrets} { queue(Key { of: Secrets.get("stripe") }) }

// Nor can it be what is only there while the program runs.
type Hook = { run: fn(Int) -> Int }
impl Eq<Hook> { fn eq(a: Hook, b: Hook): Bool { true } }
fn closure(): Unit / {Jobs} { queue([Hook { run: fn(n: Int) => n + 1 }]) }
fn twice(n: Int): Int { n * 2 }
fn function(): Unit / {Jobs} { queue(Hook { run: twice }) }
fn request(): Unit / {Jobs} { queue(Some(Request.get("/"))) }
fn response(): Text / {Workflows} { start(Response.text(200, "x")) }
fn bold(): Html<Text> { <b on:click={"hi"}>hi</b> }
fn markup(): Unit / {Jobs} { queue(bold()) }
"#;
    let secret = |what: &str| {
        format!(
            "{what} holds a secret, and is written down as it is: keep what the secret is found by, such as its name for Secrets.get, or the text that Seal.seal gives"
        )
    };
    let (job, workflow) = (secret("a job's argument"), secret("a workflow's argument"));
    let gone = |what: &str, held: &str| format!("{what} holds {held}, which can't be written down and read back later: keep the data it is made from");
    let gone = [("a job's argument", "a function"), ("a job's argument", "a request"), ("a workflow's argument", "a response"), ("a job's argument", "markup")]
        .map(|(what, held)| gone(what, held));
    check_stops(
        SRC,
        &[
            ("job", &job),
            ("jobInTransaction", &job),
            ("jobUnderAHandler", &job),
            ("workflow", &workflow),
            ("deepJob", "a job's argument is nested more than 1000 deep"),
            ("deepWorkflow", "a workflow's argument is nested more than 1000 deep"),
            ("deepSignal", "a signal's value is nested more than 1000 deep"),
            ("closure", &gone[0]),
            ("function", &gone[0]),
            ("request", &gone[1]),
            ("response", &gone[2]),
            ("markup", &gone[3]),
        ],
    );
    check(SRC, &[("named", "()")]);
}

#[test]
fn a_secret_is_changed_by_the_programs_own_function() {
    check(
        r#"
fn upper(s: Secret<Text>): Secret<Text> / {Declassify} { Secret.map(s, Text.upper) }
fn mapped(): List<Bool> / {Declassify} { [Secret.equals(upper(Secret.wrap("abc")), "ABC"), Secret.equals(upper(Secret.wrap("abc")), "abc")] }
fn twice(): Bool / {Declassify} { Secret.equals(Secret.map(upper(Secret.wrap("abc")), fn(t: Text) => t ++ "d"), "ABCd") }
fn ofItsLength(): Bool / {Declassify} { Secret.equals(Secret.map(Secret.map(Secret.wrap("abc"), Text.length), Int.toText), "3") }
"#,
        &[("mapped", "[true, false]"), ("twice", "true"), ("ofItsLength", "true")],
    );
    // One of the environment stays with the server.
    check_stops(
        r#"fn sealed(): Secret<Text> / {Declassify, Secrets} { Secret.map(Secrets.get("stripe"), Text.upper) }"#,
        &[("sealed", "secret stripe is sealed to the environment, so it can't be mapped: send it with Request.withAuth or sign with Secrets.hmacSha256")],
    );
}

#[test]
fn a_key_derived_from_a_secret_opens_as_its_bytes() {
    const KEYS: &str = r#"
fn b(t: Text): Bytes { Bytes.fromText(t) }
fn next(k: Secret<Bytes>, data: Text): Secret<Bytes> { Secrets.deriveHmac("sha256", k, b(""), b(data)) }
fn own(): Secret<Bytes> { next(Secrets.deriveHmac("sha256", Secret.wrap("abc"), b("v1"), b("day")), "region") }
fn sealed(): Secret<Bytes> / {Secrets} { next(Secrets.deriveHmac("sha256", Secrets.get("stripe"), b("v1"), b("day")), "region") }
"#;
    check(
        &format!(
            r#"{KEYS}
fn mac(key: Bytes, data: Text): Bytes {{ Option.withDefault(Crypto.hmac("sha256", key, b(data)), b("")) }}
fn right(key: Text): Bytes {{ mac(mac(b(key), "day"), "region") }}
fn opened(k: Secret<Bytes>, key: Text): List<Bool> / {{Declassify}} {{
  let bytes = declassify(k, "to compare it");
  [bytes == right(key), Bytes.size(bytes) == 32, Bytes.hex(bytes) == Bytes.hex(right(key)), Json.encode(bytes) == Json.encode(right(key))]
}}
fn openedOwn(): List<Bool> / {{Declassify}} {{ opened(own(), "v1abc") }}
fn openedSealed(): List<Bool> / {{Declassify, Secrets}} {{ opened(sealed(), "v1<secret stripe>") }}
fn mapped(): Bool / {{Declassify}} {{ Secret.equals(Secret.map(own(), Bytes.hex), Bytes.hex(right("v1abc"))) }}
fn signs(): List<Bool> / {{Secrets}} {{
  [Secrets.hmac("sha256", own(), b("m")) == mac(right("v1abc"), "m"), Secrets.hmac("sha256", sealed(), b("m")) == mac(right("v1<secret stripe>"), "m")]
}}
"#
        ),
        &[("openedOwn", "[true, true, true, true]"), ("openedSealed", "[true, true, true, true]"), ("mapped", "true"), ("signs", "[true, true]")],
    );
    // What comes from a secret of the environment stays with the server like the secret itself.
    check_stops(
        &format!("{KEYS}\nfn mapped(): Secret<Text> / {{Declassify, Secrets}} {{ Secret.map(sealed(), Bytes.hex) }}"),
        &[("mapped", "this key is derived from secret stripe, which is sealed to the environment, so it can't be mapped: sign with Secrets.hmac")],
    );
}

#[test]
fn a_key_derived_many_times_takes_steps_and_no_stack() {
    let (defs, ns) = saved_as(
        r#"
fn b(t: Text): Bytes { Bytes.fromText(t) }
fn next(k: Secret<Bytes>): Secret<Bytes> { Secrets.deriveHmac("sha256", k, b(""), b("day")) }
fn chain(k: Secret<Bytes>, n: Int): Secret<Bytes> { if n == 0 { k } else { chain(next(k), n - 1) } }
fn sealed(n: Int): Secret<Bytes> / {Secrets} { chain(Secrets.deriveHmac("sha256", Secrets.get("stripe"), b("v1"), b("day")), n) }
fn long(): Int / {Secrets} { Bytes.size(Secrets.hmac("sha256", sealed(50000), b("m"))) }
fn sign(k: Secret<Bytes>, n: Int): Int / {Secrets} { if n == 0 { 0 } else { Bytes.size(Secrets.hmac("sha256", k, b("m"))); sign(k, n - 1) } }
fn often(): Int / {Secrets} { sign(sealed(1000), 100) }
"#,
        false,
    );
    for compiled in [true, false] {
        assert_eq!(run(&defs, &ns["long"], 10_000_000, compiled).0, "32", "compiled: {compiled}");
        let (said, _) = run(&defs, &ns["often"], 100_000, compiled);
        assert!(said.contains("ran out of fuel"), "compiled: {compiled}: {said}");
    }
}

#[test]
fn events_and_uploads_are_values_like_any_other() {
    check(
        r#"
fn read(t: Text): DecodedEvents { EventDecoder.feed(EventDecoder.new(), Bytes.fromText(t)) }
fn events(): List<ServerEvent> { read("data: hi\n\nevent: end\nid: 7\ndata: bye\n\n").events }
fn again(): List<ServerEvent> { [ServerEvent { event: "", data: "hi", id: "" }, ServerEvent { event: "end", data: "bye", id: "7" }] }
fn compared(): List<Bool> { [events() == again(), Json.encode(events()) == Json.encode(again())] }
fn changed(): List<Text> { List.map(events(), fn(e: ServerEvent) => (ServerEvent { ..e, event: "x" }).event ++ e.data) }

fn files(): List<Upload> { Request.files(Request.withFile(Request.post("/"), "photo", "a.txt", "text/plain", "hi")) }
fn copies(): List<Upload> {
  List.map(files(), fn(u: Upload) => Upload { field: "photo", filename: "a.txt", contentType: "text/plain", size: 2, sha256: u.sha256 })
}
fn uploads(): List<Bool> { [files() == copies(), Json.encode(files()) == Json.encode(copies())] }
"#,
        &[
            ("events", r#"[{ data: "hi", event: "", id: "" }, { data: "bye", event: "end", id: "7" }]"#),
            ("compared", "[true, true]"),
            ("changed", r#"["xhi", "xbye"]"#),
            ("uploads", "[true, true]"),
        ],
    );
}

/// Tables whose rows and keys a handler of `Db` passes on.
const ROWS: &str = r#"
type State = Open | Held(Text, Int)
type Who = { name: Text }
type Item = { qty: Int, note: Option<Text>, tags: List<Text>, state: State, by: Who, any: Json, raw: Bytes }
table items: Table<Int, Item>
table others: Table<Int, Item>
fn item(): Item {
  Item { qty: 41, note: Some("n"), tags: ["a", "b"], state: Held("x", 2), by: Who { name: "ada" }, any: Json.from([1, 2]), raw: Bytes.fromText("hi") }
}
fn passing<a>(f: fn() -> a / {Db}): a / {Db} { handle f() with Db { read(t, plan) => resume(Db.read(t, plan)), write(cs) => resume(Db.write(cs)) } }

fn read(): List<Bool> / {Db} {
  Table.put(items, 1, item());
  passing(fn() => [Table.get(items, 1) == Some(item()), Table.rows(items) == [item()], Table.keys(items) == [1], Table.getMany(items, [2, 1]) == [None, Some(item())]])
}
fn written(): List<Bool> / {Db} {
  passing(fn() => {
    let other = Item { ..item(), qty: 1 };
    let first = [Table.insert(items, 1, item()), Table.insert(items, 1, other), Table.swap(items, 1, Some(other), None), Table.swap(items, 1, Some(item()), Some(other))];
    Table.put(items, 2, item());
    Table.delete(items, 1);
    List.concat(first, [Table.rows(items) == [item()], Table.swap(items, 2, Some(item()), None), Table.count(items) == 0])
  })
}
// A handler takes rows apart and puts them together again, as long as they stay in their table.
fn mixed(): List<Int> / {Db} {
  List.map([1, 2, 3], fn(n) => Table.put(items, n, Item { ..item(), qty: n }));
  let backwards = handle Table.rows(items) with Db {
    read(t, plan) => {
      let rows = Db.read(t, plan);
      resume(List.map(List.reverse(rows), fn(r) => DbRow { key: r.key, value: r.value }))
    },
  };
  List.map(backwards, .qty)
}

// The same keys, rows and plans, for a table they are not from.
fn otherPlan(): Int / {Db} { handle Table.count(items) with Db { read(_, plan) => resume(Db.read(Table.ref(others), plan)) } }
fn answered(f: fn() -> Int / {Db}): Int / {Db} {
  Table.put(others, 1, item());
  let rows = handle { Table.rows(others); [] } with Db(all: List<DbRow> = []) { read(t, plan) => { let rows = Db.read(t, plan); resume(rows, rows) }, return(_) => all };
  handle f() with Db { read(_, _) => resume(rows) }
}
fn otherGet(): Int / {Db} { answered(fn() => match Table.get(items, 1) { Some(i) => i.qty, None => 0 }) }
fn otherKeys(): Int / {Db} { answered(fn() => List.length(Table.keys(items))) }
fn otherMany(): Int / {Db} { answered(fn() => List.length(Table.getMany(items, [1]))) }
fn moved(f: fn(DbChange, DbChange) -> DbChange): Int / {Db} {
  let changes = handle { Table.put(items, 1, item()); Table.swap(others, 1, Some(item()), Some(item())); [] }
  with Db(all: List<DbChange> = []) { write(cs) => resume(true, List.concat(all, cs)), return(_) => all };
  let changed = Option.andThen(List.get(changes, 0), fn(a) => Option.map(List.get(changes, 1), fn(b) => f(a, b)));
  match changed { Some(c) => if Db.write([c]) { 0 } else { 1 }, None => 2 }
}
fn otherKey(): Int / {Db} { moved(fn(a, b) => DbChange { ..a, key: b.key }) }
fn otherRow(): Int / {Db} { moved(fn(a, b) => DbChange { ..a, then: b.then }) }
fn otherExpected(): Int / {Db} { moved(fn(a, b) => DbChange { ..a, expect: b.expect }) }
fn otherTable(): Int / {Db} { moved(fn(a, b) => DbChange { ..a, table: b.table }) }
"#;

#[test]
fn a_handler_passes_rows_on_as_they_are() {
    check(ROWS, &[("read", "[true, true, true, true]"), ("written", "[true, false, false, true, true, true, true]"), ("mixed", "[3, 2, 1]")]);
}

#[test]
fn what_a_handler_passes_on_stays_in_its_table() {
    let stops = |part: &str, from: &str, to: &str| {
        format!("{part} of table {from} was passed on to table {to}: a handler of Db can pass it on only to where it came from")
    };
    check_stops(
        ROWS,
        &[
            ("otherPlan", &stops("a plan", "items", "others")),
            ("otherGet", &stops("a row", "others", "items")),
            ("otherKeys", &stops("a key", "others", "items")),
            ("otherMany", &stops("a key", "others", "items")),
            ("otherKey", &stops("a key", "others", "items")),
            ("otherRow", &stops("a row", "others", "items")),
            ("otherExpected", &stops("a row", "others", "items")),
            ("otherTable", &stops("a key", "items", "others")),
        ],
    );
}

#[test]
fn a_type_with_effects_keeps_its_own_impl_inside_another() {
    check(
        r#"
opaque type Conn<e> = { send: fn(Text) -> Int / {e}, key: Text } for conn, connName
fn conn<e>(key: Text, send: fn(Text) -> Int / {e}): Conn<{e}> { Conn { send: send, key: key } }
fn connName<e>(_c: Conn<{e}>): Text { "conn" }
impl<e> Show<Conn<{e}>> { fn show(c: Conn<{e}>): Text { connName(c) } }
impl<e> Encode<Conn<{e}>> { fn encode(c: Conn<{e}>): Json { Json.from(connName(c)) } }
impl<e> Eq<Conn<{e}>> { fn eq(a: Conn<{e}>, b: Conn<{e}>): Bool { connName(a) == connName(b) } }
impl<e> Order<Conn<{e}>> { fn compare(a: Conn<{e}>, b: Conn<{e}>): Ordering { Order.compare(connName(a), connName(b)) } }
impl<e> Hash<Conn<{e}>> { fn hash(a: Conn<{e}>): Int { Hash.hash(connName(a)) } }
table links: Table<Text, Int>
fn count(_t: Text): Int / {Db<links>} { Table.count(links) }

// The effects are written in the type around it, given to it, or both.
type App = { c: Conn<{Db<links>}>, n: Int }
type Of<e> = { a: Conn<{e}>, b: List<Conn<{Db<links>}>> }
type Box<a> = { x: a }
impl<a: Eq> Show<Box<a>> { fn show(b: Box<a>): Text { let _same = Eq.eq(b.x, b.x); "same" } }
type Boxed = { x: Box<Conn<{Db<links>}>>, y: Int }
fn app(): App { App { c: conn("hunter2", count), n: 1 } }
fn of(): Of<{}> { Of { a: conn("hunter2", fn(_t) => 1), b: [conn("hunter3", count)] } }
fn boxed(): Boxed { Boxed { x: Box { x: conn("hunter2", count) }, y: 2 } }

fn shown(): List<Text> { [Show.show(app()), Show.show(of()), Show.show(boxed()), Show.show([conn("hunter2", count)])] }
fn written(): List<Text> { [Json.encode(app()), Json.encode(of())] }
fn compared(): List<Bool> { [Eq.eq(app(), app()), Eq.eq(of(), of()), Order.compare(app(), app()) == Equal, Hash.hash(app()) == Hash.hash(app())] }
"#,
        &[
            ("shown", r#"["App { c: conn, n: 1 }", "Of { a: conn, b: [conn] }", "Boxed { x: same, y: 2 }", "[conn]"]"#),
            ("written", r#"["{\"c\":\"conn\",\"n\":1}", "{\"a\":\"conn\",\"b\":[\"conn\"]}"]"#),
            ("compared", "[true, true, true, true]"),
        ],
    );
}

#[test]
fn a_rule_of_a_table_names_its_fields_and_other_tables() {
    check(
        r#"
type Customer = { name: Text }
type Place = { city: Text }
type Invoice = { number: Text, customer: Int, sent: Place }
type Plan = { rule: Text, paths: List<List<Text>> }
table customers: Table<Int, Customer>
table invoices: Table<Int, Invoice>
fn rule<k, r>(rule: Text, paths: List<List<Text>>, tables: List<TableRef>): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule, paths }), tables } }
fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { rule("unique", [Field.path(f)], []) }
fn references<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { rule("references", [Field.path(f)], [Table.ref(t)]) }

fn rules(): List<TableRule<Int, Invoice>> { [unique(.number), unique(.sent.city), references(.customer, customers)] }
fn plans(): List<Text> { List.map(rules(), fn(x) => Json.encode(x.plan)) }
fn named(): List<Bool> { List.map(rules(), fn(x) => x.tables == [Table.ref(customers)]) }
"#,
        &[
            (
                "plans",
                r#"["{\"paths\":[[\"number\"]],\"rule\":\"unique\"}", "{\"paths\":[[\"sent\",\"city\"]],\"rule\":\"unique\"}", "{\"paths\":[[\"customer\"]],\"rule\":\"references\"}"]"#,
            ),
            ("named", "[false, false, true]"),
        ],
    );
}
