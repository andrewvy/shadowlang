//! Code may nest `MAX_LEVELS` levels, whatever nests in it. More is refused where it goes past,
//! and never runs the parser out of stack.

use shadow_core::nested;
use shadow_lang::parse_program;
use shadow_lang::surface::MAX_LEVELS;

/// `n` levels of one shape of code, each a program of its own.
type Shape = (&'static str, fn(usize) -> String);

fn body(code: String) -> String {
    format!("fn f(x: Int): Int {{ {code} }}")
}

/// `open` n times, `middle`, `close` n times.
fn around(n: usize, open: &str, middle: &str, close: &str) -> String {
    format!("{}{middle}{}", open.repeat(n), close.repeat(n))
}

const SHAPES: [Shape; 27] = [
    ("operators", |n| body(vec!["x"; n].join(" + "))),
    ("text joined", |n| body(vec!["\"a\""; n].join(" ++ "))),
    ("pipes", |n| body(format!("x{}", " |> g()".repeat(n)))),
    ("statements", |n| body(format!("{}x", "g(x); ".repeat(n)))),
    ("lets", |n| body(format!("{}x", "let y = x; ".repeat(n)))),
    ("fields taken apart", |n| body(format!("let {{ {} }} = x; x", (0..n).map(|i| format!("a{i}")).collect::<Vec<_>>().join(", ")))),
    // The text before each `${...}` is a part too.
    ("parts of a text", |n| body(format!("\"{}\"", "a${x}".repeat(n / 2)))),
    ("calls of a call", |n| body(format!("x{}", "()".repeat(n)))),
    ("fields", |n| body(format!("x{}", ".a".repeat(n)))),
    ("question marks", |n| body(format!("x{}", "?".repeat(n)))),
    ("calls", |n| body(around(n, "g(", "x", ")"))),
    ("parentheses", |n| body(around(n, "(", "x", ")"))),
    ("blocks", |n| body(around(n, "{ ", "x", " }"))),
    ("lists", |n| body(around(n, "[", "", "]"))),
    ("records", |n| body(around(n, "R { a: ", "x", " }"))),
    ("not", |n| body(around(n, "!", "x", ""))),
    ("minus", |n| body(around(n, "- ", "x", ""))),
    ("functions", |n| body(around(n, "fn(x) => ", "x", ""))),
    ("else if", |n| body(format!("{}{{ x }}", "if x == 1 { x } else ".repeat(n)))),
    ("conditions", |n| body(around(n, "if ", "x", " { x } else { x }"))),
    ("matches", |n| body(around(n, "match x { 1 => x, _ => ", "x", " }"))),
    ("handlers", |n| body(around(n, "handle ", "x", " with Db { get(_) => resume(None) }"))),
    ("texts in texts", |n| body(around(n, "\"${", "x", "}\""))),
    // An element holds a list of what is in it.
    ("elements", |n| body(around(n / 2, "<b>", "", "</b>"))),
    ("patterns", |n| body(format!("match x {{ {} => 1, _ => 2 }}", around(n, "Some(", "y", ")")))),
    ("types", |n| format!("fn f(x: {}): Int {{ 1 }}", around(n, "List<", "Int", ">"))),
    ("effects of a type", |n| format!("fn f(x: S<{{{}}}>): Int {{ 1 }}", around(n, "E<{", "Db", "}>"))),
];

/// Run with the stack that the `shadow` command has.
fn on_mains_stack(f: impl FnOnce() + Send) {
    std::thread::scope(|s| std::thread::Builder::new().stack_size(nested::STACK).spawn_scoped(s, f).unwrap().join().unwrap());
}

#[test]
fn code_of_every_shape_may_nest_up_to_the_limit() {
    on_mains_stack(|| {
        for (shape, code) in SHAPES {
            parse_program(&code(MAX_LEVELS - 10)).unwrap_or_else(|e| panic!("{shape}: {}", e.message()));
        }
    });
}

#[test]
fn code_nested_past_the_limit_is_refused() {
    on_mains_stack(|| {
        for (shape, code) in SHAPES {
            for n in [MAX_LEVELS + 10, 20_000] {
                let e = parse_program(&code(n)).expect_err(shape);
                assert!(e.message().starts_with("code nested more than 2000 levels deep"), "{shape}, {n} levels: {}", e.message());
                assert_eq!(e.to_json()["id"], "S0109", "{shape}, {n} levels");
            }
        }
    });
}
