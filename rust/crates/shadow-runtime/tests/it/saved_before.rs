//! Code that an earlier version saved goes on doing what it did, where a built-in has changed.

use crate::regions::{run, saved_as};

/// `Html.map` took the function first, and `Task.mapUpTo` the limit.
#[test]
fn arguments_in_the_order_they_had() {
    let now = r#"
fn page(): Text { Html.render(Html.map(<button on:click={1}>Add</button>, Int.toText)) }
fn some(): List<Int> { Task.mapUpTo([1, 2, 3], 2, fn(n: Int) => n * 10) }
fn tooMany(): List<Int> { Task.mapUpTo([1], 17, fn(n: Int) => n) }
"#;
    let before = r#"
fn page(): Text { Html.render(Html.map(Int.toText, <button on:click={1}>Add</button>)) }
fn some(): List<Int> { Task.mapUpTo(2, [1, 2, 3], fn(n: Int) => n * 10) }
fn tooMany(): List<Int> { Task.mapUpTo(17, [1], fn(n: Int) => n) }
"#;
    for (src, saved_before) in [(now, false), (before, true)] {
        let (defs, ns) = saved_as(src, saved_before);
        let page = r#""<button>Add</button>""#;
        for (name, want) in [("page", page), ("some", "[10, 20, 30]"), ("tooMany", "Task.mapUpTo: the limit is 1 to 16, not 17")] {
            for compiled in [true, false] {
                assert_eq!(run(&defs, &ns[name], 10_000_000, compiled).0, want, "{name}, before: {saved_before}, compiled: {compiled}");
            }
        }
    }
}
