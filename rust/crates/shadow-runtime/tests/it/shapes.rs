//! What a type says about its values when code runs: derived traits and typed JSON walk a value
//! by the type's declaration.

use crate::regions::check;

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
