//! What a column of a database holds for the types of std. The runtime knows these types by their
//! hashes and writes them in Rust (`shadow_lang::column`, `shadow_runtime::cells`): the hashes are
//! the right ones, and what it writes, reads and compares is what std's own functions say.

use crate::common::load;
use serde_json::{Value as J, json};
use shadow_codebase::def_key_with;
use shadow_core::ast::StoredDef;
use shadow_core::hash::VERSIONS;
use shadow_lang::column::{ColumnType, STD_TYPES, StdType};
use shadow_lang::core::pairs;
use shadow_runtime::Value;
use shadow_runtime::cells::Cell;
use std::cmp::Ordering;

const TYPES: [(&str, StdType); 6] = [
    ("Date", StdType::Date),
    ("Instant", StdType::Instant),
    ("Duration", StdType::Duration),
    ("Dec", StdType::Dec),
    ("Crypto.Digest", StdType::Digest),
    ("Crypto.PublicKey", StdType::PublicKey),
];

#[tokio::test]
async fn std_types_are_known_by_their_hashes() {
    let l = load(&[]).await;
    let mut right = vec![];
    for v in VERSIONS {
        for (name, t) in TYPES {
            let def = (*l.cb.def(&l.ns[&format!("std.{name}")])).clone();
            right.push((def_key_with(v, &StoredDef::One { v: 1, def }), name, t));
        }
    }
    let known: Vec<_> = STD_TYPES.iter().map(|(h, name, t)| (h.to_string(), *name, *t)).collect();
    let lines: Vec<String> = right.iter().map(|(h, name, t)| format!("    ({h:?}, {name:?}, StdType::{t:?}),")).collect();
    assert_eq!(known, right, "STD_TYPES should be\n{}", lines.join("\n"));
}

/// `Task.both` gives the language's own `Pair`, which is the one that std declares.
#[tokio::test]
async fn the_language_has_the_pair_of_std() {
    let l = load(&["fn swapped(): std.Pair<Text, Int> { std.Pair.swap(Task.both(fn() => 1, fn() => \"a\")) }"]).await;
    let def = (*l.cb.def(&l.ns["std.Pair"])).clone();
    let right: Vec<_> = VERSIONS.iter().map(|v| def_key_with(v, &StoredDef::One { v: 1, def: def.clone() })).collect();
    assert_eq!(pairs().map(|(h, _)| h.to_string()).collect::<Vec<_>>(), right, "`PAIRS` in core.rs should have these");
}

/// `#[default("2026-01-31")] a: Date` is written as JSON has it, and is the value that std makes of
/// it, also in JSON that leaves the field out.
#[tokio::test]
async fn defaults_of_std_types_are_the_values_that_std_makes() {
    let l = load(&[r#"
use std.{Date, Dec, Duration, Instant, Time}
type T = {
  #[default("2026-01-31")] a: Date,
  #[default("2026-01-31T09:00:00Z")] b: Instant,
  #[default(60000)] c: Duration,
  #[default("-9.90")] d: Dec,
  #[default([Some("1.5"), None])] e: List<Option<Dec>>
}
fn t.a(): Option<Date> { Date.parse("2026-01-31") }
fn t.b(): Option<Instant> { Json.decode(Json.from("2026-01-31T09:00:00.000Z")) |> Result.toOption }
fn t.c(): Option<Duration> { Some(Duration.ms(60000)) }
fn t.d(): Option<Dec> { Dec.parse("-9.90") }
fn t.e(): Option<List<Option<Dec>>> { Some([Dec.parse("1.5"), None]) }
fn t.read(): Result<T, HttpError> { Json.decode(Json.object([], [])) }
fn t.same(): Bool { match t.read() { Ok(x) => Some(x.a) == t.a() && Some(x.b) == t.b() && Some(x.c) == t.c() && Some(x.d) == t.d() && Some(x.e) == t.e(), Err(_) => false } }
"#])
    .await;
    assert!(matches!(l.call("t.same", vec![]), Ok(Value::Bool(true))), "{:?}", l.call("t.read", vec![]));
    let def = l.cb.def(&l.ns["T"]);
    let given = def.as_type().unwrap().defaults.clone().unwrap();
    assert_eq!(given.len(), 5);
    for (f, j) in given {
        let made = l.call(&format!("t.{f}"), vec![]).unwrap();
        assert!(shadow_runtime::value_equals(&made, &Value::some(shadow_runtime::from_json(&j).unwrap())), "{f}: {j} is not {made:?}");
    }
}

const SRC: &str = r#"
use std.{Date, Dec, Duration, Instant, Time}
use std.Crypto.{Digest, PublicKey}

fn t.says<a: Encode + Eq + Order>(x: a, y: a): List<Json> { [Json.from(x), Json.from(x == y), Json.from(Order.compare(x, y))] }

fn t.date(y: Int, m: Int, d: Int): Option<Date> { Date.of(y, m, d) }
fn t.dates(x: Date, y: Date): List<Json> { t.says(x, y) }
fn t.instant(ms: Int): Option<Instant> { Some(Time.fromMs(ms)) }
fn t.instants(x: Instant, y: Instant): List<Json> { t.says(x, y) }
fn t.duration(ms: Int): Option<Duration> { Some(Duration.ms(ms)) }
fn t.durations(x: Duration, y: Duration): List<Json> { t.says(x, y) }
fn t.dec(units: Int, places: Int): Option<Dec> { Some(Dec.of(units, places)) }
fn t.decs(x: Dec, y: Dec): List<Json> { t.says(x, y) }
fn t.digest(text: Text): Option<Digest> { Digest.parse(text) }
fn t.digests(x: Digest, y: Digest): List<Json> { t.says(x, y) }
fn t.key(text: Text): Option<PublicKey> { PublicKey.parse(text) }
fn t.keys(x: PublicKey, y: PublicKey): List<Json> { t.says(x, y) }
"#;

/// A year of the second kind has a text of its own in a column, so that texts are in the order of
/// their dates: std has `+010000-01-01` and `-000044-03-15` for those.
#[derive(Clone, Copy, PartialEq)]
enum Text {
    AsStd,
    Own,
}

#[tokio::test(flavor = "multi_thread")]
async fn columns_hold_what_std_says() {
    let l = load(&[SRC]).await;
    let int = |ns: &[i64]| ns.iter().map(|n| Value::Int(*n)).collect::<Vec<_>>();
    let all = |t: Text, of: Vec<Vec<Value>>| of.into_iter().map(move |args| (t, args)).collect::<Vec<_>>();
    let days =
        [[0, 1, 1], [1, 12, 31], [999, 2, 3], [1969, 12, 31], [1970, 1, 1], [2024, 2, 29], [2026, 11, 29], [2026, 11, 30], [2026, 12, 1], [9999, 12, 31]];
    let far = [[-10_000, 12, 31], [-44, 3, 15], [-1, 12, 31], [10_000, 1, 1], [292_277_024, 5, 6]];
    let ms = [-62_167_219_200_000, -86_400_001, -1, 0, 1, 999, 951_782_400_123, 1_796_029_200_000, 253_402_300_799_999];
    let far_ms = [-62_167_219_200_001, 253_402_300_800_000, 9_000_000_000_000_000];
    let decs = [
        [350, 2],
        [35, 1],
        [351, 2],
        [3, 0],
        [0, 0],
        [0, 2],
        [-5, 1],
        [-50, 2],
        [-3, 0],
        [1, 18],
        [i64::MAX, 0],
        [i64::MAX, 18],
        [-i64::MAX, 3],
        [7, 3],
        [10, 0],
    ];
    let texts = |ts: &[&str]| ts.iter().map(|t| vec![Value::text(*t)]).collect::<Vec<_>>();
    let digest = |b: &str| format!("sha256:{}", b.repeat(32));
    let (d1, d2, d3) = (digest("00"), digest("a7"), digest("a8"));
    let keys = ["ed25519:11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo", "ed25519:PUAXw-hDiVqStwqnTRt-vJyYLM8uxJaMwM1V8Sr0Zgw"];
    type Case<'a> = (StdType, &'a str, &'a str, Vec<(Text, Vec<Value>)>);
    let cases: Vec<Case> = vec![
        (StdType::Date, "t.date", "t.dates", [all(Text::AsStd, days.map(|d| int(&d)).into()), all(Text::Own, far.map(|d| int(&d)).into())].concat()),
        (
            StdType::Instant,
            "t.instant",
            "t.instants",
            [all(Text::AsStd, ms.map(|n| int(&[n])).into()), all(Text::Own, far_ms.map(|n| int(&[n])).into())].concat(),
        ),
        (StdType::Duration, "t.duration", "t.durations", all(Text::AsStd, [i64::MIN, -1, 0, 1, 60_000, i64::MAX].map(|n| int(&[n])).into())),
        (StdType::Dec, "t.dec", "t.decs", all(Text::AsStd, decs.map(|d| int(&d)).into())),
        (StdType::Digest, "t.digest", "t.digests", all(Text::AsStd, texts(&[&d1, &d2, &d3]))),
        (StdType::PublicKey, "t.key", "t.keys", all(Text::AsStd, texts(&keys))),
    ];
    for (std, make, says, args) in cases {
        let t = ColumnType::Std(std);
        let values: Vec<(Text, Value)> = args
            .into_iter()
            .map(|(text, args)| {
                let shown = format!("{make}({args:?})");
                let made = l.call(make, args).unwrap();
                let Value::Ctor(c) = &made else { panic!("{shown}") };
                (text, c.a.first().unwrap_or_else(|| panic!("{shown} is None")).clone())
            })
            .collect();
        for (text, x) in &values {
            let cell = Cell::of(&t, x).unwrap_or_else(|| panic!("{x:?} has no cell"));
            let shown = format!("{:?}", cell.json());
            assert_eq!(Cell::read(&t, &cell.json()), Some(cell.clone()), "{shown}");
            assert_eq!(format!("{:?}", cell.clone().value(&t).unwrap()), format!("{x:?}"), "{shown}");
            for (_, y) in &values {
                let said = l.call(says, vec![x.clone(), y.clone()]).unwrap();
                let said: Vec<J> = said.as_list().unwrap().iter().map(|j| if let Value::Json(j) = j { (**j).clone() } else { panic!("{j:?}") }).collect();
                let other = Cell::of(&t, y).unwrap();
                assert_eq!(cell.json() == said[0], *text == Text::AsStd, "std writes {}, and a column holds {shown}", said[0]);
                let order = match cell.cmp(&other) {
                    Ordering::Less => "Less",
                    Ordering::Equal => "Equal",
                    Ordering::Greater => "Greater",
                };
                assert_eq!(json!([cell == other, order]), json!([said[1], said[2]]), "{shown} and {:?}", other.json());
            }
        }
    }
}
