//! What a type says about its values when code runs: derived traits and typed JSON walk a value
//! by the type's declaration, and a table's rows fit its type also where they come as JSON.

use crate::regions::{check, check_stops};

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
            ("wrong", r#""next.x: expected Text, found 5""#),
            ("back", "true"),
        ],
    );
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
fn constructors_operations_and_trait_methods_are_equal_to_themselves() {
    check(
        r#"
type Msg = Typed(Text) | Sent(Text)
effect Ask { fn ask(): Int  fn tell(n: Int): Unit }
fn ctor(n: Int): fn(Text) -> Msg { if n < 3 { Typed } else { Sent } }
fn op(_n: Int): fn() -> Int / {Ask} { Ask.ask }
fn method(_n: Int): fn(Int) -> Text { Show.show }
fn plain(_n: Int): fn(Text) -> Int { Text.length }
fn named(_n: Int): fn(Int) -> Text { method(0) }

fn ctors(): List<Bool> { [ctor(1) == ctor(2), ctor(1) == ctor(3)] }
fn others(): List<Bool> { [op(1) == op(2), method(1) == method(2), plain(1) == plain(2), named(1) == method(1)] }
fn within(): List<Bool> { [[Some(ctor(1))] == [Some(ctor(2))], [Some(ctor(1))] == [Some(ctor(3))]] }
"#,
        &[("ctors", "[true, false]"), ("others", "[true, true, true, true]"), ("within", "[true, false]")],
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
fn work<a>(_x: a): Unit { () }
fn wait<a>(_x: a): Unit / {Durable} { Durable.sleep(1) }
fn queue<a: Eq>(x: a): Unit / {Jobs} { Jobs.enqueue(work, x) }
fn key(): Secret<Text> { Secret.wrap("sk_live") }
fn deep(n: Int, d: Deep): Deep { if n == 0 { d } else { deep(n - 1, In(d)) } }
fn start<a: Eq>(x: a): Text / {Workflows} { Workflows.start(wait, x) }
fn tell<a: Eq>(s: Signal<a>, x: a): Bool / {Workflows} { Workflows.signal("wf", s, x) }

fn job(): Unit / {Jobs} { queue([Some(key())]) }
fn jobInTransaction(): Option<Unit> / {Jobs} { Table.atomic(fn() => queue(key())) }
fn jobUnderAHandler(): Unit / {Db, Jobs} { handle queue(key()) with Db { write(cs) => resume(Db.write(cs)) } }
fn workflow(): Text / {Workflows} { start(key()) }
fn signal(): Bool / {Workflows} { tell(Signal.called("key"), key()) }
fn deepJob(): Unit / {Jobs} { queue(deep(1100, End)) }
fn deepWorkflow(): Text / {Workflows} { start(deep(1100, End)) }

// The secrets of an environment are there by their names.
fn named(): Unit / {Jobs, Secrets} { queue(Secrets.get("stripe")) }
"#;
    let secret = |what: &str| {
        format!(
            "{what} holds a secret, and is written down as it is: keep what the secret is found by, such as its name for Secrets.get, or the text that Seal.seal gives"
        )
    };
    let (job, workflow) = (secret("a job's argument"), secret("a workflow's argument"));
    check_stops(
        SRC,
        &[
            ("job", &job),
            ("jobInTransaction", &job),
            ("jobUnderAHandler", &job),
            ("workflow", &workflow),
            ("signal", &secret("a signal's value")),
            ("deepJob", "a job's argument is nested more than 1000 deep"),
            ("deepWorkflow", "a workflow's argument is nested more than 1000 deep"),
        ],
    );
    check(SRC, &[("named", "()")]);
}

/// A table, with what its handlers answer and what `Db.write` is given as JSON.
const ROWS: &str = r#"
type State = Open | Held(Text, Int)
type Who = { name: Text }
type Item = { qty: Int, note: Option<Text>, tags: List<Text>, state: State, by: Who, any: Json, raw: Bytes }
table items: Table<Int, Item>
table counts: Table<Text, Int>
fn item(): Item {
  Item { qty: 41, note: Some("n"), tags: ["a", "b"], state: Held("x", 2), by: Who { name: "ada" }, any: Json.from([1, 2]), raw: Bytes.fromText("hi") }
}

fn answer(value: Json): Option<Item> / {Db} {
  handle Table.get(items, 1) with Db { read(t, plan) => resume([DbRow { key: Json.from(1), value: value }]) }
}
fn put(value: Json): Bool / {Db} { Db.write([DbChange { table: Table.ref(items), key: Json.from(1), expect: ExpectAbsent, then: ThenPut(value) }]) }

// A row as a handler was given it, and one made with Json.from.
fn passedOn(): List<Bool> / {Db} {
  Table.put(items, 1, item());
  handle [Table.get(items, 1) == Some(item()), Table.rows(items) == [item()], Table.keys(items) == [1], Table.getMany(items, [2, 1]) == [None, Some(item())]]
  with Db { read(t, plan) => resume(Db.read(t, plan)) }
}
fn made(): Bool / {Db} { answer(Json.from(item())) == Some(item()) }
fn written(): List<Bool> / {Db} { [put(Json.from(item())), Table.get(items, 1) == Some(item()), put(Json.from(item()))] }
fn expected(): List<Bool> / {Db} {
  Table.put(items, 1, item());
  List.map([Json.from("no item"), Json.from(item())], fn(row) => Db.write([DbChange { table: Table.ref(items), key: Json.from(1), expect: ExpectRow(row), then: ThenDelete }]))
}

fn json(t: Text): Json { Option.withDefault(Json.parse(t), Json.from("not JSON")) }
// `item()` as a handler is given it, with one thing in it changed.
fn changed(old: Text, new: Text): Json / {Db} {
  Table.put(items, 1, item());
  json(Text.join(Text.split(Text.join(List.map(Db.read(Table.ref(items), json("{}")), fn(r) => Json.encode(r.value)), ""), old), new))
}
fn wrongInt(): Option<Item> / {Db} { answer(changed("41", "\"41\"")) }
fn wrongDeep(): Option<Item> / {Db} { answer(changed("\"ada\"", "[]")) }
fn wrongVariant(): Option<Item> / {Db} { answer(changed("Held", "Gone")) }
fn wrongSome(): Option<Item> / {Db} { answer(changed("Some", "None")) }
fn extra(): Option<Item> / {Db} { answer(changed("\"qty\":", "\"more\":1,\"qty\":")) }
fn less(): Option<Item> / {Db} { answer(json("{\"qty\": 1}")) }
fn aFunction(): Option<Int> / {Db} {
  handle Table.get(counts, "a") with Db { read(t, plan) => resume([DbRow { key: Json.from("a"), value: json("{\"$\":\"fn\",\"h\":\"sh2_0\"}") }]) }
}
fn wrongKey(): List<Text> / {Db} { handle Table.keys(counts) with Db { read(t, plan) => resume([DbRow { key: Json.from(1), value: Json.from(1) }]) } }
fn wrongWrite(): Bool / {Db} { put(changed("41", "true")) }
fn wrongWriteKey(): Bool / {Db} { Db.write([DbChange { table: Table.ref(counts), key: Json.from(1), expect: ExpectAny, then: ThenPut(Json.from(1)) }]) }
"#;

#[test]
fn rows_made_as_json_are_read_by_the_tables_type() {
    check(ROWS, &[("passedOn", "[true, true, true, true]"), ("made", "true"), ("written", "[true, true, false]"), ("expected", "[false, true]")]);
}

#[test]
fn rows_of_another_type_are_refused() {
    let read = |what: &str| format!("a row from Db.read is not one that table items holds: {what}");
    let count = "a row from Db.read is not one that table counts holds: expected ";
    check_stops(
        ROWS,
        &[
            ("wrongInt", &read("qty: expected Int, found \"41\"")),
            ("wrongDeep", &read("by.name: expected Text, found a list")),
            ("wrongVariant", &read("state: expected State, found Gone")),
            ("wrongSome", &read("note: expected an Option, found None")),
            ("extra", &read("more: Item has no such field")),
            ("less", &read("any: missing (expected any JSON)")),
            ("aFunction", &format!("{count}Int, found something else")),
            ("wrongKey", &format!("{count}Text, found 1")),
            ("wrongWrite", "a row for Db.write is not one that table items holds: qty: expected Int, found true"),
            ("wrongWriteKey", "a row for Db.write is not one that table counts holds: expected Text, found 1"),
        ],
    );
}
