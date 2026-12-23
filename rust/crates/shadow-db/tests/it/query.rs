//! Typed queries: the `db` library (rust/test-libs/db.shd, pure Shadowlang) builds plans, the
//! runtime checks them, and a table's store answers them. The conformance suite: every
//! query, on bundled SQLite and on tables kept in an object store, must give exactly what
//! `db.eval` (the library's own Shadowlang meaning of the query) gives over the same rows.

use crate::common;
use shadow_codebase::{Codebase, EditRequest, NsMap};

use common::DRIVERS;
use shadow_core::ast::Def;
use shadow_db::SqlTables;
use shadow_db::columns::{TypeEnv, layout_of};
use shadow_db::driver::open_database;
use shadow_db::query::{can_run, select};
use shadow_runtime::eval::{Defs, EffectHandler, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{CodebaseDefs, TestHandler};
use shadow_runtime::plan;
use shadow_runtime::tables::block_on;
use shadow_runtime::value::{Value, to_json};
use shadow_store::MemoryStore;
use std::collections::HashSet;
use std::sync::Arc;

const APP: &str = r#"
use std.{Date, Dec, Duration, Instant, Time}

type Size = Small | Medium | Large
type State = Open | Waiting | Done | Dropped

type Geo = { lat: Int, lng: Option<Int> }
type Spot<a> = { city: Text, open: Bool, kind: a, was: Option<a>, seal: Bytes, geo: Geo }

type Todo = { title: Text, done: Bool, due: Option<Int>, prio: Int, tag: Text, size: Size, state: Option<State>, raw: Bytes, at: Spot<Size> }
table todos: Table<Text, Todo>

// An order of its own: who waits comes first, and what is over is all the same.
fn place(s: State): Int { match s { Waiting => 0, Open => 1, Done => 2, Dropped => 2 } }
impl Eq<State> { fn eq(a: State, b: State): Bool { place(a) == place(b) } }
impl Order<State> { fn compare(a: State, b: State): Ordering { Order.compare(place(a), place(b)) } }

// A record in the row has the row's other values once more, one of them two levels down.
fn todo(title: Text, done: Bool, due: Option<Int>, prio: Int, tag: Text, size: Size, state: Option<State>, raw: List<Int>): Todo {
  let raw = Option.withDefault(Bytes.fromList(raw), Bytes.fromText(""));
  let was = if done { Some(size) } else { None };
  let at = Spot { city: title, open: done, kind: size, was, seal: raw, geo: Geo { lat: prio, lng: due } };
  Todo { title, done, due, prio, tag, size, state, raw, at }
}

// Awkward values: empty text, accents, a character above U+FFFF and one just below it
// (they order differently by code point than by UTF-16), the largest and smallest Int,
// None, bytes that are no text, and equal sort keys.
fn seed(): Unit / {Db} {
  Table.put(todos, "a", todo("Abc", false, Some(3), 1, "a", Large, Some(Open), [0]));
  Table.put(todos, "b", todo("abc", true, None, 1, "é", Small, Some(Dropped), [255, 0]));
  Table.put(todos, "c", todo("", false, Some(5), -9223372036854775808, "", Medium, None, []));
  Table.put(todos, "d", todo("😀 smile", false, Some(5), 9223372036854775807, "a", Large, Some(Waiting), [127, 255]));
  Table.put(todos, "e", todo("！wide", true, None, 2, "b", Small, Some(Done), [128]));
  Table.put(todos, "f", todo("éclair", false, Some(1), 2, "é", Medium, Some(Waiting), [0, 0]));
  Table.put(todos, "g", todo("Ab", true, Some(9), 0, "c", Large, Some(Dropped), [255]));
  Table.put(todos, "h", todo("x%_y", false, None, 1, "a", Medium, None, [0]))
}

fn base(): List<TableRow<Text, Todo>> / {Db} { db.rows(db.from(todos)) }

// Texts to look through: one in a column of its own, and once more inside a record.
type Within = { text: Text }
type Word = { text: Text, within: Within }
table words: Table<Int, Word>

fn seedWords(texts: List<Text>): Unit / {Db} {
  let _ = List.map(std.List.indexed(texts), fn(p) => Table.put(words, p.first, Word { text: p.second, within: Within { text: p.second } }));
  ()
}

fn looking(op: Text, part: Text): List<db.Cond<Word>> {
  match op {
    "contains" => [db.contains(.text, part), db.contains(.within.text, part)],
    "startsWith" => [db.startsWith(.text, part), db.startsWith(.within.text, part)],
    _ => [db.containsIgnoreCase(.text, part), db.containsIgnoreCase(.within.text, part)],
  }
}

fn found(op: Text, part: Text): List<List<Int>> / {Db} {
  List.map(looking(op, part), fn(c) => List.map(db.rows(db.from(words) |> db.where(c)), fn(w) => w.key))
}

fn meant(op: Text, part: Text): List<List<Int>> / {Db} {
  let all = db.rows(db.from(words));
  List.map(looking(op, part), fn(c) => List.map(db.eval(db.from(words) |> db.where(c), all), fn(w) => w.key))
}

// Whether there is any row, whatever else the query says of how many and which.
fn anyThere(): List<Bool> / {Db} {
  let tagged = fn(tag: Text) => db.from(todos) |> db.where(db.eq(.tag, tag));
  [db.exists(db.from(todos)), db.exists(tagged("a") |> db.orderBy(db.desc(.title)) |> db.offset(100) |> db.limit(0)), db.exists(tagged("z"))]
}

// Rows and what they point to: by a field, and by one inside a row with its key.
table tags: Table<Text, Text>
fn tagged(): List<Text> / {Db} {
  Table.put(tags, "a", "first");
  Table.put(tags, "é", "accent");
  let called = fn(t: Option<Text>) => Option.withDefault(t, "-");
  let some = db.from(todos) |> db.orderBy(db.asc(.title)) |> db.limit(5);
  List.concat(
    List.map(db.all(some) |> db.with(.tag, tags), fn(x) => "${x.row.title}=${called(x.other)}"),
    List.map(db.rows(some) |> db.with(.value.at.city, tags), fn(x) => "${x.row.key}=${called(x.other)}"),
  )
}

// Types that stand for one value: std's, and opaque ones that say a query may go by what is in them.
opaque type Email = { raw: Text } for email, byRaw, Eq.Email, Order.Email, Column.Email
fn email(raw: Text): Email { Email { raw: raw } }
impl Eq<Email> { fn eq(a: Email, b: Email): Bool { a.raw == b.raw } }
impl Order<Email> { fn compare(a: Email, b: Email): Ordering { Order.compare(a.raw, b.raw) } }
impl Column<Email> {}

opaque type Price = Price(Dec) for price, amount, Column.Price
fn price(d: Dec): Price { Price(d) }
fn amount(p: Price): Dec { match p { Price(d) => d } }
impl Eq<Price> { fn eq(a: Price, b: Price): Bool { amount(a) == amount(b) } }
impl Order<Price> { fn compare(a: Price, b: Price): Ordering { Order.compare(amount(a), amount(b)) } }
impl Column<Price> {}

// Around a record, which a table keeps without the type around it.
opaque type Place = { geo: Geo } for placeAt, byLat
fn placeAt(lat: Int): Place { Place { geo: Geo { lat, lng: None } } }

type Stay = { from: Date, until: Option<Instant>, takes: Duration, costs: Price, by: Option<Email>, place: Place }
type Booking = { day: Date, at: Option<Instant>, takes: Duration, costs: Dec, tip: Option<Dec>, by: Email, paid: Option<Price>, place: Place, stay: Stay }
table bookings: Table<Text, Booking>

fn day(y: Int, m: Int, d: Int): Date { Option.withDefault(Date.of(y, m, d), Date.fromDays(0)) }

// The record in the row has the row's other values once more.
fn booking(day: Date, at: Option<Int>, takes: Int, costs: Dec, tip: Option<Dec>, by: Text): Booking {
  let at = Option.map(at, fn(ms: Int) => Time.fromMs(ms));
  let takes = Duration.ms(takes);
  let place = placeAt(Text.length(by));
  let stay = Stay { from: day, until: at, takes, costs: price(costs), by: if by == "" { None } else { Some(email(by)) }, place };
  Booking { day, at, takes, costs, tip, by: email(by), paid: Option.map(tip, fn(t: Dec) => price(t)), place, stay }
}

// Years that don't have four digits, decimals that are one number with another number of zeros,
// more digits than a float has, negative ones, and the ends of what each type holds.
fn seedBookings(): Unit / {Db} {
  Table.put(bookings, "a", booking(day(2026, 11, 30), Some(1796029200000), 60000, Dec.of(350, 2), Some(Dec.of(5, 1)), "ada@b.c"));
  Table.put(bookings, "b", booking(day(2026, 12, 1), None, 0, Dec.of(35, 1), None, "Ada@b.c"));
  Table.put(bookings, "c", booking(day(9999, 12, 31), Some(253402300799999), -1, Dec.of(-35, 1), Some(Dec.of(50, 2)), ""));
  Table.put(bookings, "d", booking(day(10000, 1, 1), Some(253402300800000), 9223372036854775807, Dec.of(9223372036854775807, 0), Some(Dec.of(0, 0)), "é@b.c"));
  Table.put(bookings, "e", booking(day(0 - 44, 3, 15), Some(0 - 63554457600000), -9223372036854775808, Dec.of(9223372036854775806, 0), Some(Dec.of(0, 2)), "zoe@b.c"));
  Table.put(bookings, "f", booking(day(999, 1, 2), Some(-1), 3600000, Dec.of(1, 18), None, "zoe@b.c"));
  Table.put(bookings, "g", booking(day(0, 2, 29), Some(0), 60000, Dec.of(10, 0), Some(Dec.of(-1, 18)), "bob@b.c"));
  Table.put(bookings, "h", booking(day(2026, 11, 30), Some(1796029200001), 60001, Dec.of(9, 0), Some(Dec.of(500, 3)), "bob@b.c"))
}

fn baseBookings(): List<TableRow<Text, Booking>> / {Db} { db.rows(db.from(bookings)) }

// Only the type's own code sees what is inside one.
fn byRaw(): db.Query<Text, Booking, {Db<bookings>}> { db.from(bookings) |> db.where(db.contains(.by.raw, "o")) |> db.orderBy(db.desc(.by.raw)) }
fn byLat(): db.Query<Text, Booking, {Db<bookings>}> { db.from(bookings) |> db.where(db.gt(.place.geo.lat, 0)) |> db.orderBy(db.desc(.stay.place.geo.lat)) }
"#;

/// The queries the suite runs, as Shadowlang expressions over `todos` or `bookings`.
const QUERIES: &[&str] = &[
    "db.from(todos)",
    "db.from(todos) |> db.where(db.eq(.done, false))",
    "db.from(todos) |> db.where(db.ne(.done, false))",
    "db.from(todos) |> db.where(db.lt(.due, Some(5)))",
    "db.from(todos) |> db.where(db.le(.due, Some(5)))",
    "db.from(todos) |> db.where(db.gt(.due, Some(3)))",
    "db.from(todos) |> db.where(db.ge(.due, Some(5)))",
    "db.from(todos) |> db.where(db.eq(.due, None))",
    "db.from(todos) |> db.where(db.ne(.due, None))",
    "db.from(todos) |> db.where(db.lt(.due, None))",
    "db.from(todos) |> db.where(db.ge(.due, None))",
    "db.from(todos) |> db.where(db.not(db.lt(.due, Some(5))))",
    "db.from(todos) |> db.where(db.not(db.eq(.due, Some(5))))",
    "db.from(todos) |> db.where(db.gt(.prio, 0)) |> db.orderBy(db.desc(.prio))",
    "db.from(todos) |> db.where(db.lt(.prio, -9223372036854775807))",
    "db.from(todos) |> db.where(db.gt(.prio, 9223372036854775806))",
    "db.from(todos) |> db.where(db.isIn(.tag, [\"a\", \"é\", \"\"]))",
    "db.from(todos) |> db.where(db.isIn(.tag, []))",
    "db.from(todos) |> db.where(db.isIn(.due, [None, Some(3)]))",
    "db.from(todos) |> db.where(db.contains(.title, \"\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"b\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"%\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"_\"))",
    "db.from(todos) |> db.where(db.startsWith(.title, \"Ab\"))",
    "db.from(todos) |> db.where(db.startsWith(.title, \"é\"))",
    "db.from(todos) |> db.where(db.not(db.contains(.title, \"b\")))",
    "db.from(todos) |> db.where(db.containsIgnoreCase(.title, \"AB\"))",
    "db.from(todos) |> db.where(db.not(db.containsIgnoreCase(.title, \"É\")))",
    "db.from(todos) |> db.where(db.containsIgnoreCase(.title, \"\\u{0}\"))",
    "db.from(todos) |> db.whereSome(.tag, None)",
    "db.from(todos) |> db.whereSome(.tag, Some(\"a\")) |> db.whereSome(.due, Some(None))",
    "db.from(todos) |> db.where(db.or(db.eq(.done, true), db.contains(.title, \"😀\")))",
    "db.from(todos) |> db.where(db.and(db.eq(.done, false), db.lt(.due, Some(5))))",
    "db.from(todos) |> db.where(db.eq(.done, false)) |> db.where(db.ne(.tag, \"a\"))",
    "db.from(todos) |> db.orderBy(db.asc(.title))",
    "db.from(todos) |> db.orderBy(db.desc(.title))",
    "db.from(todos) |> db.orderBy(db.asc(.due))",
    "db.from(todos) |> db.orderBy(db.desc(.due))",
    "db.from(todos) |> db.orderBy(db.asc(.done)) |> db.orderBy(db.desc(.prio))",
    "db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.prio)) |> db.limit(3) |> db.offset(1)",
    "db.from(todos) |> db.orderBy(db.asc(.tag)) |> db.offset(2)",
    "db.from(todos) |> db.limit(0)",
    // No text in a table has a NUL character, and it comes before every other one.
    "db.from(todos) |> db.where(db.eq(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.ne(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.lt(.title, \"Ab\\u{0}c\"))",
    "db.from(todos) |> db.where(db.le(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.gt(.title, \"Ab\\u{0}c\"))",
    "db.from(todos) |> db.where(db.not(db.ge(.title, \"Ab\\u{0}\")))",
    "db.from(todos) |> db.where(db.isIn(.title, [\"Ab\\u{0}\", \"Abc\", \"\\u{0}\"]))",
    "db.from(todos) |> db.where(db.contains(.title, \"\\u{0}\"))",
    "db.from(todos) |> db.where(db.not(db.startsWith(.title, \"Ab\\u{0}\")))",
    "db.from(todos) |> db.where(db.eq(.done, false)) |> db.orderBy(db.asc(.prio)) |> db.limit(2)",
    // Constructors go by the order they are declared in, and by a type's own `Eq` and `Order`.
    "db.from(todos) |> db.where(db.eq(.size, Medium))",
    "db.from(todos) |> db.where(db.ne(.size, Medium))",
    "db.from(todos) |> db.where(db.lt(.size, Large))",
    "db.from(todos) |> db.where(db.le(.size, Small))",
    "db.from(todos) |> db.where(db.gt(.size, Large))",
    "db.from(todos) |> db.where(db.not(db.ge(.size, Medium)))",
    "db.from(todos) |> db.where(db.isIn(.size, [Large, Small, Large]))",
    "db.from(todos) |> db.where(db.isIn(.size, []))",
    "db.from(todos) |> db.where(db.eq(.state, Some(Done)))",
    "db.from(todos) |> db.where(db.ne(.state, Some(Done)))",
    "db.from(todos) |> db.where(db.eq(.state, None))",
    "db.from(todos) |> db.where(db.gt(.state, None))",
    "db.from(todos) |> db.where(db.lt(.state, Some(Open)))",
    "db.from(todos) |> db.where(db.not(db.lt(.state, Some(Open))))",
    "db.from(todos) |> db.where(db.isIn(.state, [None, Some(Dropped)]))",
    "db.from(todos) |> db.orderBy(db.asc(.size))",
    "db.from(todos) |> db.orderBy(db.desc(.size)) |> db.limit(4)",
    "db.from(todos) |> db.orderBy(db.asc(.state)) |> db.orderBy(db.asc(.title))",
    "db.from(todos) |> db.where(db.ne(.tag, \"c\")) |> db.orderBy(db.desc(.state)) |> db.orderBy(db.desc(.size)) |> db.limit(5) |> db.offset(1)",
    "db.from(todos) |> db.orderBy(db.asc(.state)) |> db.offset(3)",
    "db.from(todos) |> db.where(db.eq(.raw, Bytes.fromText(\"\")))",
    "db.from(todos) |> db.where(db.gt(.raw, Bytes.fromText(\"\\u{7f}\")))",
    "db.from(todos) |> db.orderBy(db.desc(.raw))",
    // A field inside another.
    "db.from(todos) |> db.where(db.eq(.at.city, \"éclair\"))",
    "db.from(todos) |> db.where(db.gt(.at.city, \"abc\")) |> db.orderBy(db.desc(.at.city))",
    "db.from(todos) |> db.where(db.isIn(.at.city, [\"\", \"x%_y\", \"Ab\\u{0}\"]))",
    "db.from(todos) |> db.where(db.not(db.contains(.at.city, \"b\")))",
    "db.from(todos) |> db.where(db.startsWith(.at.city, \"😀 \"))",
    "db.from(todos) |> db.where(db.eq(.at.open, true))",
    "db.from(todos) |> db.orderBy(db.desc(.at.open))",
    "db.from(todos) |> db.where(db.ge(.at.geo.lat, 9223372036854775807))",
    "db.from(todos) |> db.where(db.lt(.at.geo.lat, 2)) |> db.orderBy(db.asc(.at.geo.lat))",
    "db.from(todos) |> db.where(db.isIn(.at.geo.lat, [2, 0]))",
    "db.from(todos) |> db.where(db.eq(.at.geo.lng, None))",
    "db.from(todos) |> db.where(db.ne(.at.geo.lng, Some(5)))",
    "db.from(todos) |> db.where(db.not(db.gt(.at.geo.lng, Some(3)))) |> db.orderBy(db.desc(.at.geo.lng))",
    "db.from(todos) |> db.where(db.isIn(.at.geo.lng, [None, Some(9)]))",
    "db.from(todos) |> db.where(db.lt(.at.kind, Large)) |> db.orderBy(db.desc(.at.kind))",
    "db.from(todos) |> db.where(db.ne(.at.was, Some(Small)))",
    "db.from(todos) |> db.orderBy(db.asc(.at.was)) |> db.orderBy(db.desc(.at.geo.lat)) |> db.limit(5)",
    "db.from(todos) |> db.where(db.eq(.at.seal, Bytes.fromText(\"\")))",
    "db.from(todos) |> db.where(db.eq(.done, false)) |> db.orderBy(db.desc(.at.seal))",
    // Dates, times and decimals of std, and opaque types around one value.
    "db.from(bookings) |> db.orderBy(db.asc(.day))",
    "db.from(bookings) |> db.orderBy(db.desc(.day)) |> db.limit(3)",
    "db.from(bookings) |> db.where(db.eq(.day, day(2026, 11, 30)))",
    "db.from(bookings) |> db.where(db.ne(.day, day(0 - 44, 3, 15)))",
    "db.from(bookings) |> db.where(db.ge(.day, day(2026, 12, 1)))",
    "db.from(bookings) |> db.where(db.lt(.day, day(999, 1, 2)))",
    "db.from(bookings) |> db.where(db.isIn(.day, [day(10000, 1, 1), day(0, 2, 29), day(2027, 1, 1)]))",
    "db.from(bookings) |> db.orderBy(db.asc(.at))",
    "db.from(bookings) |> db.where(db.gt(.at, Some(Time.fromMs(0)))) |> db.orderBy(db.desc(.at))",
    "db.from(bookings) |> db.where(db.le(.at, Some(Time.fromMs(1796029200000))))",
    "db.from(bookings) |> db.where(db.eq(.at, None))",
    "db.from(bookings) |> db.orderBy(db.desc(.takes))",
    "db.from(bookings) |> db.where(db.le(.takes, Duration.minutes(1)))",
    "db.from(bookings) |> db.orderBy(db.asc(.costs))",
    "db.from(bookings) |> db.orderBy(db.desc(.costs)) |> db.offset(1)",
    "db.from(bookings) |> db.where(db.eq(.costs, Dec.of(3500, 3)))",
    "db.from(bookings) |> db.where(db.ne(.costs, Dec.of(35, 1)))",
    "db.from(bookings) |> db.where(db.gt(.costs, Dec.of(9223372036854775806, 0)))",
    "db.from(bookings) |> db.where(db.not(db.lt(.costs, Dec.of(9, 0))))",
    "db.from(bookings) |> db.where(db.isIn(.costs, [Dec.of(100, 1), Dec.of(350, 2)]))",
    "db.from(bookings) |> db.where(db.eq(.tip, Some(Dec.of(5, 1))))",
    "db.from(bookings) |> db.where(db.lt(.tip, Some(Dec.of(0, 0))))",
    "db.from(bookings) |> db.where(db.isIn(.tip, [None, Some(Dec.of(0, 1))]))",
    "db.from(bookings) |> db.orderBy(db.desc(.tip))",
    "db.from(bookings) |> db.where(db.eq(.by, email(\"zoe@b.c\")))",
    "db.from(bookings) |> db.where(db.gt(.by, email(\"bob@b.c\"))) |> db.orderBy(db.asc(.by))",
    "db.from(bookings) |> db.where(db.eq(.by, email(\"bob\\u{0}\")))",
    "db.from(bookings) |> db.where(db.eq(.paid, Some(price(Dec.of(500, 3)))))",
    "db.from(bookings) |> db.orderBy(db.asc(.paid))",
    "db.from(bookings) |> db.orderBy(db.asc(.stay.from))",
    "db.from(bookings) |> db.where(db.le(.stay.from, day(2026, 11, 30)))",
    "db.from(bookings) |> db.where(db.ge(.stay.until, Some(Time.fromMs(-1)))) |> db.orderBy(db.desc(.stay.until))",
    "db.from(bookings) |> db.where(db.eq(.stay.until, None))",
    "db.from(bookings) |> db.orderBy(db.asc(.stay.takes))",
    "db.from(bookings) |> db.orderBy(db.asc(.stay.costs))",
    "db.from(bookings) |> db.where(db.eq(.stay.costs, price(Dec.of(3500, 3))))",
    "db.from(bookings) |> db.where(db.isIn(.stay.costs, [price(Dec.of(90, 1)), price(Dec.of(35, 1))]))",
    "db.from(bookings) |> db.where(db.ne(.stay.by, Some(email(\"bob@b.c\"))))",
    "db.from(bookings) |> db.orderBy(db.desc(.stay.by))",
    "byRaw()",
    "byLat()",
];

fn source() -> String {
    let mut s = format!("{APP}\n");
    for (i, q) in QUERIES.iter().enumerate() {
        let (row, table, base) = if q.contains("todos") { ("Todo", "todos", "base") } else { ("Booking", "bookings", "baseBookings") };
        s.push_str(&format!(
            "fn q{i}(): db.Query<Text, {row}, {{Db<{table}>}}> {{ {q} }}\nfn run{i}(): List<TableRow<Text, {row}>> / {{Db}} {{ db.rows(q{i}()) }}\nfn eval{i}(): List<TableRow<Text, {row}>> / {{Db}} {{ db.eval(q{i}(), {base}()) }}\nfn count{i}(): Int / {{Db}} {{ db.count(q{i}()) }}\nfn evalCount{i}(): Int / {{Db}} {{ List.length(db.eval(db.offset(q{i}(), 0), {base}())) }}\n"
        ));
    }
    // Paging: pages of two, in two orders, put together, are the whole query.
    s.push_str(
        r#"
fn pages<r, e>(q: db.Query<Text, r, {e}>, after: Option<db.Cursor>, fuel: Int): List<r> / {e} {
  let p = db.page(q, 2, after);
  match p.next {
    Some(c) => if fuel > 0 {
      // Through the cursor's text, as a client would hand it back.
      let Some(again) = db.cursorFrom(db.cursorText(c)) else { [] };
      List.concat(p.rows, pages(q, Some(again), fuel - 1))
    } else { p.rows },
    None => p.rows,
  }
}
fn paged0(): List<Todo> / {Db} { pages(db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.title)), None, 20) }
fn whole0(): List<Todo> / {Db} { db.all(db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.title))) }
fn paged1(): List<Todo> / {Db} { pages(db.from(todos) |> db.where(db.ne(.tag, "c")) |> db.orderBy(db.desc(.prio)), None, 20) }
fn whole1(): List<Todo> / {Db} { db.all(db.from(todos) |> db.where(db.ne(.tag, "c")) |> db.orderBy(db.desc(.prio))) }
fn paged2(): List<Todo> / {Db} { pages(db.from(todos) |> db.orderBy(db.asc(.state)) |> db.orderBy(db.desc(.size)), None, 20) }
fn whole2(): List<Todo> / {Db} { db.all(db.from(todos) |> db.orderBy(db.asc(.state)) |> db.orderBy(db.desc(.size))) }
fn paged3(): List<Todo> / {Db} { pages(db.from(todos) |> db.orderBy(db.desc(.state)) |> db.orderBy(db.asc(.raw)), None, 20) }
fn whole3(): List<Todo> / {Db} { db.all(db.from(todos) |> db.orderBy(db.desc(.state)) |> db.orderBy(db.asc(.raw))) }
fn paged4(): List<Todo> / {Db} { pages(db.from(todos) |> db.orderBy(db.desc(.at.geo.lng)) |> db.orderBy(db.asc(.at.city)), None, 20) }
fn whole4(): List<Todo> / {Db} { db.all(db.from(todos) |> db.orderBy(db.desc(.at.geo.lng)) |> db.orderBy(db.asc(.at.city))) }
fn paged5(): List<Booking> / {Db} { pages(db.from(bookings) |> db.orderBy(db.asc(.costs)) |> db.orderBy(db.desc(.day)), None, 20) }
fn whole5(): List<Booking> / {Db} { db.all(db.from(bookings) |> db.orderBy(db.asc(.costs)) |> db.orderBy(db.desc(.day))) }
fn paged6(): List<Booking> / {Db} { pages(db.from(bookings) |> db.orderBy(db.desc(.stay.by)) |> db.orderBy(db.desc(.tip)), None, 20) }
fn whole6(): List<Booking> / {Db} { db.all(db.from(bookings) |> db.orderBy(db.desc(.stay.by)) |> db.orderBy(db.desc(.tip))) }
fn firstOpen(): Option<Todo> / {Db} { db.first(db.from(todos) |> db.where(db.eq(.done, false)) |> db.orderBy(db.asc(.title))) }
"#,
    );
    s
}

fn codebase() -> (Arc<CodebaseDefs>, NsMap) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    block_on(cb.init()).unwrap();
    block_on(shadow_libs::add_std(&mut cb, "main", "human:a")).unwrap();
    common::pin_db(&mut cb);
    let req = EditRequest { source: Some(source()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    if let Err(e) = block_on(cb.edit("main", &req)) {
        panic!("{e}");
    }
    let h = block_on(cb.ns_hash_of("main")).unwrap();
    let ns = block_on(cb.get_ns(&h)).unwrap();
    (CodebaseDefs::new(cb), ns)
}

fn call(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, name: &str) -> serde_json::Value {
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: Some(HashSet::from(["Db".to_string()])), fuel: Some(50_000_000) });
    match rt.call(&ns[name], vec![]) {
        Ok(v) => to_json(&v),
        Err(e) => panic!("{name}: {}", e.message()),
    }
}

fn conformance(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, what: &str) {
    call(defs, handler.clone(), ns, "seed");
    call(defs, handler.clone(), ns, "seedBookings");
    let mut bad = vec![];
    for (i, q) in QUERIES.iter().enumerate() {
        let got = call(defs, handler.clone(), ns, &format!("run{i}"));
        let want = call(defs, handler.clone(), ns, &format!("eval{i}"));
        if got != want {
            bad.push(format!("{q}\n  {what}: {}\n  db.eval: {}", keys(&got), keys(&want)));
        }
        let n = call(defs, handler.clone(), ns, &format!("count{i}"));
        let qn = QUERIES[i];
        // count ignores limit and offset; the reference with offset 0 and no limit is only comparable without a limit.
        if !qn.contains("db.limit") {
            let want_n = call(defs, handler.clone(), ns, &format!("evalCount{i}"));
            if n != want_n {
                bad.push(format!("count of {q}: {what} {n}, db.eval {want_n}"));
            }
        }
    }
    // A few answers spelled out, so a reference that is wrong in the same way as a driver still fails.
    for (q, want) in [
        ("db.from(todos) |> db.orderBy(db.asc(.title))", "[c, g, a, b, h, f, e, d]"),
        ("db.from(todos) |> db.where(db.lt(.due, Some(5)))", "[a, b, e, f, h]"),
        ("db.from(todos) |> db.orderBy(db.desc(.due))", "[g, c, d, a, f, b, e, h]"),
        ("db.from(todos) |> db.where(db.startsWith(.title, \"Ab\"))", "[a, g]"),
        ("db.from(todos) |> db.where(db.contains(.title, \"%\"))", "[h]"),
        ("db.from(todos) |> db.where(db.containsIgnoreCase(.title, \"AB\"))", "[a, b, g]"),
        ("db.from(todos) |> db.whereSome(.tag, Some(\"a\")) |> db.whereSome(.due, Some(None))", "[h]"),
        ("db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.prio)) |> db.limit(3) |> db.offset(1)", "[b, h, f]"),
        ("db.from(todos) |> db.where(db.lt(.size, Large))", "[b, c, e, f, h]"),
        ("db.from(todos) |> db.orderBy(db.asc(.size))", "[b, e, c, f, h, a, d, g]"),
        ("db.from(todos) |> db.where(db.eq(.state, Some(Done)))", "[b, e, g]"),
        ("db.from(todos) |> db.where(db.lt(.state, Some(Open)))", "[c, d, f, h]"),
        ("db.from(todos) |> db.orderBy(db.asc(.state)) |> db.orderBy(db.asc(.title))", "[c, h, f, d, a, g, b, e]"),
        ("db.from(todos) |> db.orderBy(db.desc(.raw))", "[b, g, e, d, f, a, h, c]"),
        ("db.from(todos) |> db.where(db.gt(.at.city, \"abc\")) |> db.orderBy(db.desc(.at.city))", "[d, e, f, h]"),
        ("db.from(todos) |> db.where(db.lt(.at.geo.lat, 2)) |> db.orderBy(db.asc(.at.geo.lat))", "[c, g, a, b, h]"),
        ("db.from(todos) |> db.where(db.lt(.at.kind, Large)) |> db.orderBy(db.desc(.at.kind))", "[c, f, h, b, e]"),
        ("db.from(bookings) |> db.orderBy(db.asc(.day))", "[e, g, f, a, h, b, c, d]"),
        ("db.from(bookings) |> db.orderBy(db.asc(.at))", "[b, e, f, g, a, h, c, d]"),
        ("db.from(bookings) |> db.orderBy(db.asc(.costs))", "[c, f, a, b, h, g, e, d]"),
        ("db.from(bookings) |> db.where(db.eq(.costs, Dec.of(3500, 3)))", "[a, b]"),
        ("db.from(bookings) |> db.where(db.eq(.tip, Some(Dec.of(5, 1))))", "[a, c, h]"),
        ("db.from(bookings) |> db.orderBy(db.asc(.stay.from))", "[e, g, f, a, h, b, c, d]"),
        ("db.from(bookings) |> db.orderBy(db.asc(.stay.costs))", "[c, f, a, b, h, g, e, d]"),
        ("byRaw()", "[e, f, g, h]"),
        ("byLat()", "[a, b, e, f, g, h, d]"),
    ] {
        let i = QUERIES.iter().position(|x| *x == q).unwrap();
        let got = keys(&call(defs, handler.clone(), ns, &format!("run{i}")));
        assert_eq!(got, want, "{what}: {q}");
    }
    for p in 0..=6 {
        let paged = call(defs, handler.clone(), ns, &format!("paged{p}"));
        let whole = call(defs, handler.clone(), ns, &format!("whole{p}"));
        if paged != whole {
            bad.push(format!("paging {p}: {what} pages {paged}\n  whole {whole}"));
        }
    }
    let first = call(defs, handler.clone(), ns, "firstOpen");
    assert!(first.to_string().contains("\"\""), "{what}: first open todo by title is the empty title: {first}");
    assert_eq!(call(defs, handler.clone(), ns, "anyThere"), serde_json::json!([true, true, false]), "{what}");
    let tagged = ["=-", "Ab=-", "Abc=first", "abc=accent", "x%_y=first", "c=-", "g=-", "a=-", "b=-", "h=-"];
    assert_eq!(call(defs, handler.clone(), ns, "tagged"), serde_json::json!(tagged), "{what}");
    bad.extend(words(defs, &handler, ns, what));
    assert!(bad.is_empty(), "{} of {} queries differ on {what}:\n{}", bad.len(), QUERIES.len(), bad.join("\n"));
}

/// Every text looked for in every other: where a store finds it, and where `db.eval` does.
///
/// A small letter without a capital of its own is left out, such as "ǰ". `Text.lower` makes it of
/// "J̌", and a database leaves that as a "j" and an accent. So the database finds a "j" there.
const WORDS: &[&str] = &[
    "",
    "a",
    "ABC abc",
    "%_\\",
    "Éclair",
    "éCLAIR",
    "ΟΔΟΣ ΣΟΦΟΥ",
    "οδός",
    "σ",
    "ς",
    "Straße",
    "STRASSE",
    "STRAẞE",
    "İstanbul",
    "istanbul",
    "ISTANBUL",
    "ıi",
    "👍🏽 ok",
    "👍",
    "OK",
    "🇳🇴🇸🇪",
    "🇴🇸",
    "कि",
    "क",
    "X\u{331}y",
    "x",
    "\u{331}",
    "ǅ",
    "Ǆ",
    "Å",
    "Ⅷ ⓐ",
    "ⅷ Ⓐ",
    "𐐀",
    "𐐨",
];

fn words(defs: &Arc<CodebaseDefs>, handler: &Arc<dyn EffectHandler>, ns: &NsMap, what: &str) -> Vec<String> {
    let ask = |name: &str, args: Vec<Value>| {
        let rt =
            Runtime::new(defs.clone(), RuntimeOptions { handler: handler.clone(), granted: Some(HashSet::from(["Db".to_string()])), fuel: Some(50_000_000) });
        to_json(&rt.call(&ns[name], args).unwrap_or_else(|e| panic!("{name}: {}", e.message())))
    };
    ask("seedWords", vec![Value::list(WORDS.iter().map(Value::text).collect())]);
    let mut bad = vec![];
    for op in ["contains", "startsWith", "containsIgnoreCase"] {
        for part in WORDS {
            let [found, meant] = ["found", "meant"].map(|f| ask(f, vec![Value::text(op), Value::text(part)]));
            if found != meant {
                bad.push(format!("{op} {part:?}: {what} {found}, db.eval {meant}"));
            }
        }
    }
    // A few spelled out.
    let at = |xs: &[&str]| -> serde_json::Value {
        let keys: Vec<usize> = xs.iter().map(|x| WORDS.iter().position(|w| w == x).unwrap()).collect();
        serde_json::json!([keys, keys])
    };
    for (op, part, want) in [
        ("contains", "👍", at(&["👍🏽 ok", "👍"])),
        ("startsWith", "क", at(&["कि", "क"])),
        ("containsIgnoreCase", "éCLAIR", at(&["Éclair", "éCLAIR"])),
        ("containsIgnoreCase", "STRAẞE", at(&["Straße", "STRAẞE"])),
        ("containsIgnoreCase", "ISTANBUL", at(&["istanbul", "ISTANBUL"])),
        ("containsIgnoreCase", "ς", at(&["ΟΔΟΣ ΣΟΦΟΥ", "οδός", "ς"])),
        ("containsIgnoreCase", "𐐨", at(&["𐐀", "𐐨"])),
    ] {
        assert_eq!(ask("found", vec![Value::text(op), Value::text(part)]), want, "{what}: {op} {part}");
    }
    bad
}

/// The keys of a list of TableRow records, for readable failures.
fn keys(v: &serde_json::Value) -> String {
    let ks: Vec<String> = v.as_array().map(|a| a.iter().map(|r| r["f"]["key"].as_str().unwrap_or("?").to_string()).collect()).unwrap_or_default();
    format!("[{}]", ks.join(", "))
}

#[test]
fn queries_on_sqlite_match_the_reference() {
    let (defs, ns) = codebase();
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}", dir.path().join("app.db").display());
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
    conformance(&defs, tables, &ns, "sqlite");
}

#[test]
fn queries_on_postgres_match_the_reference() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let (defs, ns) = codebase();
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
    conformance(&defs, tables, &ns, "postgres");
}

#[test]
fn queries_on_store_tables_match_the_reference() {
    let (defs, ns) = codebase();
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    conformance(&defs, handler, &ns, "store tables");
}

/// The database compares every one of these fields itself, also inside another, except for bytes
/// in JSON: those are base64.
#[test]
fn a_database_compares_what_its_columns_hold() {
    let (defs, ns) = codebase();
    let types = TypeEnv::new(defs.clone());
    // How SQLite and Postgres sort by a field, if they can.
    let by = |table: &str, path: &[&str]| {
        let def = defs.get(&ns[table]).unwrap();
        let Def::Table(t) = &*def else { panic!("{table} is a table") };
        types.load(&t.row).unwrap();
        let layout = layout_of(&types, &t.key, &t.row).unwrap();
        let plan = plan::check(&serde_json::json!({ "order": [{ "path": path }] }), &*defs, t).unwrap();
        can_run(&layout, &plan).then(|| {
            let read = select(&layout, table, layout.names(), &plan, false).unwrap();
            let sqlite = shadow_db::sql::render(&shadow_db_sqlite::DIALECT, &read).remove(0).0;
            let postgres = shadow_db_postgres::render(&read).unwrap().remove(0).0;
            [sqlite, postgres].map(|sql| sql.split_once(" ORDER BY ").unwrap().1.split_once(" ASC").unwrap().0.to_string())
        })
    };
    let sorts = |sqlite: &str, postgres: &str| Some([sqlite.to_string(), postgres.to_string()]);
    assert_eq!(by("todos", &["at", "geo", "lat"]), sorts(r#"("at" ->> '$."geo"."lat"')"#, r#"("at" #>> '{"geo", "lat"}')::bigint"#));
    assert_eq!(by("todos", &["at", "seal"]), None);
    assert_eq!(by("bookings", &["day"]), sorts(r#""day""#, r#""day" COLLATE "C""#));
    assert_eq!(by("bookings", &["takes"]), sorts(r#""takes""#, r#""takes""#));
    assert_eq!(by("bookings", &["tip"]), sorts(r#""tip" COLLATE shadow_dec"#, r#""tip""#));
    assert_eq!(by("bookings", &["stay", "costs"]), sorts(r#"("stay" ->> '$."costs"') COLLATE shadow_dec"#, r#"("stay" #>> '{"costs"}')::numeric"#));
    // What is inside an opaque type is what its column holds.
    assert_eq!(by("bookings", &["by", "raw"]), sorts(r#""by""#, r#""by" COLLATE "C""#));
    assert_eq!(by("bookings", &["by", "raw"]), by("bookings", &["by"]));
    assert_eq!(by("bookings", &["stay", "by"]), sorts(r#"("stay" ->> '$."by"')"#, r#"("stay" #>> '{"by"}') COLLATE "C""#));
    assert_eq!(by("bookings", &["place", "geo", "lat"]), sorts(r#"("place" ->> '$."lat"')"#, r#"("place" #>> '{"lat"}')::bigint"#));
    assert_eq!(by("bookings", &["stay", "place", "geo", "lat"]), sorts(r#"("stay" ->> '$."place"."lat"')"#, r#"("stay" #>> '{"place", "lat"}')::bigint"#));
    // A part of a date isn't in any column by itself. Only std's own code could ask for one.
    assert_eq!(by("bookings", &["day", "year"]), None);
    assert_eq!(by("bookings", &["stay", "from", "year"]), None);
    // A search in any letter case has the database make the small letters of both.
    let def = defs.get(&ns["todos"]).unwrap();
    let Def::Table(t) = &*def else { panic!("todos is a table") };
    types.load(&t.row).unwrap();
    let layout = layout_of(&types, &t.key, &t.row).unwrap();
    let asked = serde_json::json!({ "cond": { "op": "containsIgnoreCase", "path": ["at", "city"], "value": "Os" } });
    let read = select(&layout, "todos", layout.names(), &plan::check(&asked, &*defs, t).unwrap(), true).unwrap();
    let sqlite = shadow_db::sql::render(&shadow_db_sqlite::DIALECT, &read).remove(0);
    let postgres = shadow_db_postgres::render(&read).unwrap().remove(0);
    let wher = |sql: &str| sql.split_once(" WHERE ").unwrap().1.to_string();
    assert_eq!(wher(&sqlite.0), r#"instr(shadow_lower(("at" ->> '$."city"')), shadow_lower(?)) > 0"#);
    assert_eq!(wher(&postgres.0), r#"strpos(lower(("at" #>> '{"city"}') COLLATE "und-x-icu"), lower($1 COLLATE "und-x-icu")) > 0"#);
}

#[test]
fn a_plan_that_does_not_fit_the_table_is_refused() {
    let (defs, ns) = codebase();
    let handler: Arc<dyn EffectHandler> = Arc::new(TestHandler::new(Some(defs.clone())));
    let table = Value::fn_ref(ns["todos"].clone());
    let plan = |j: serde_json::Value| Value::json(j);
    for (p, why) in [
        (serde_json::json!({"cond": {"op": "eq", "path": ["nope"], "value": 1}}), "no field `nope`"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["prio"], "value": "x"}}), "is not a value of the field"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["prio"], "value": null}}), "is not a value of the field"),
        (serde_json::json!({"cond": {"op": "contains", "path": ["due"], "value": "1"}}), "reads a Text field"),
        (serde_json::json!({"cond": {"op": "contains", "path": ["size"], "value": "S"}}), "reads a Text field"),
        (serde_json::json!({"cond": {"op": "containsIgnoreCase", "path": ["size"], "value": "S"}}), "`containsIgnoreCase` reads a Text field"),
        (
            serde_json::json!({"cond": {"op": "soundsLike", "path": ["title"], "value": "S"}}),
            "unknown condition `soundsLike`, which a newer shadowlang/db may ask for",
        ),
        (serde_json::json!({"cond": {"op": "eq", "path": ["size"], "value": "Huge"}}), "is not a value of the field"),
        // Which constructor comes first is for the type to say.
        (serde_json::json!({"cond": {"op": "lt", "path": ["size"], "value": "Large"}}), "name those to look for, with `in`"),
        (serde_json::json!({"order": [{"path": ["size"]}]}), "in which order its values go (`ranks`)"),
        (serde_json::json!({"order": [{"path": ["prio"], "ranks": [{"value": 1, "rank": 0}]}]}), "sorted by value, without `ranks`"),
        (serde_json::json!({"order": [{"path": ["size"], "ranks": [{"value": "Small", "rank": 0}]}]}), "ranks every value it can have"),
        (
            serde_json::json!({"order": [{"path": ["size"], "ranks": [{"value": "Small", "rank": 0}, {"value": "Small", "rank": 1}, {"value": "Large", "rank": 2}]}]}),
            "has two ranks",
        ),
        (
            serde_json::json!({"order": [{"path": ["state"], "ranks": [
                {"value": "Open", "rank": 0}, {"value": "Waiting", "rank": 1}, {"value": "Done", "rank": 2}, {"value": "Dropped", "rank": 2}, {"value": null, "rank": 0}
            ]}]}),
            "None comes before every other value",
        ),
        (serde_json::json!({"cond": {"op": "eq", "path": ["at", "nope"], "value": 1}}), "no field `at.nope`"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["title", "city"], "value": 1}}), "no field `title.city`"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["at"], "value": 1}}), "`.at` can't be compared"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["at", "geo"], "value": 1}}), "`.at.geo` can't be compared"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["at", "geo", "lat"], "value": "x"}}), "not a value of the field `at.geo.lat`"),
        (serde_json::json!({"limit": 10001}), "at most 10000"),
        (serde_json::json!({"sql": "DROP TABLE todos"}), "unknown part `sql`"),
    ] {
        let err = handler.perform("Table.query", &[table.clone(), plan(p.clone())]).unwrap_err();
        assert!(err.message().contains(why), "{p}: {}", err.message());
    }
}
