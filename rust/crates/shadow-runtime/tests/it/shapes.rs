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
