//! Sizes are checked before a value is built: an oversized text, encoding or row is a `limit`
//! error, not an allocation.

use crate::common::load;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions};
use std::sync::Arc;

// `tree(40)` holds 2^40 leaves in 41 distinct values, since each level uses the one below twice.
const SRC: &str = r#"
type Tree = Leaf | Node(Tree, Tree)

table lt.rows: Table<Int, Tree>

fn lt.tree(n: Int): Tree { if n == 0 { Leaf } else { let t = lt.tree(n - 1); Node(t, t) } }
fn lt.page(n: Int): Html { if n == 0 { Html.text("leaf") } else { let t = lt.page(n - 1); Html.fragment([t, t]) } }

fn lt.joined(): Text { Text.join(std.List.repeat(std.Text.repeat("x", 1000000), 1000), "") }
fn lt.replaced(): Text { std.Text.replace(std.Text.repeat("a", 100000), "a", std.Text.repeat("b", 100000)) }
fn lt.repeated(): Text { std.Text.repeat(std.Text.repeat("x", 100), 200000) }
fn lt.padded(): Text { std.Text.padStart("x", 200000, std.Text.repeat("-", 100)) }
fn lt.encoded(): Text { Json.encode(lt.tree(40)) }
fn lt.converted(): Json { Json.from(lt.tree(40)) }
fn lt.rendered(): Text { Html.render(lt.page(40)) }
fn lt.stored(): Unit / {Db} { Table.put(lt.rows, 1, lt.tree(40)) }

fn lt.fits(): Int { Text.length(Text.join(std.List.repeat(std.Text.repeat("é", 1000), 1000), "")) }
"#;

const TOO_LONG: &str = "a Text grew past 16777216 characters";

#[tokio::test(flavor = "multi_thread")]
async fn oversized_values_are_refused_before_they_are_built() {
    let l = load(&[SRC]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    for compiled in [false, true] {
        let run = |name: &str| {
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(5_000_000) }).compiled(compiled);
            rt.call(&l.ns[name], vec![]).map(|v| v.as_int()).map_err(|e| (e.code.clone(), e.message()))
        };
        for (name, message) in [
            ("lt.joined", TOO_LONG),
            ("lt.replaced", TOO_LONG),
            ("lt.repeated", TOO_LONG),
            ("lt.padded", TOO_LONG),
            ("lt.encoded", "a value's JSON grew past 64 MiB"),
            ("lt.converted", "a value's JSON grew past 64 MiB"),
            ("lt.rendered", "a Text of HTML grew past 64 MiB"),
            ("lt.stored", "a row grew past 64 MiB"),
        ] {
            assert_eq!(run(name), Err(("limit".into(), message.into())), "{name}, compiled: {compiled}");
        }
        assert_eq!(run("lt.fits"), Ok(Some(1_000_000)), "compiled: {compiled}");
    }
}
