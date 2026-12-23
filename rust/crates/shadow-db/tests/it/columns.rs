//! A column holds a date, a decimal or an opaque type around one value as what stands for it: other
//! tools can read it, and a query can compare it (query.rs).

use crate::sqlite::{Fx, columns, databases, edit, ns, rows, setup_with_std, txt};
use indexmap::IndexMap;
use serde_json::{Value as Json, json};
use shadow_codebase::NsMap;
use shadow_db::PrepareStep;
use shadow_db::driver::{SqlDriver, SqlValue};

const APP: &str = r#"
use std.{Date, Dec, Duration, Instant, Map, Set, Time}

opaque type Email = { raw: Text } for email
fn email(raw: Text): Email { Email { raw: raw } }

// Around more than one value, so it is JSON.
opaque type Span = { from: Date, to: Date } for span
fn span(from: Date, to: Date): Span { Span { from, to } }

// Around one value that is JSON itself, and one that can be null.
opaque type Marks = { all: List<Text> } for marks
fn marks(all: List<Text>): Marks { Marks { all: all } }
opaque type Maybe = Maybe(Option<Marks>) for maybe
fn maybe(x: Option<Marks>): Maybe { Maybe(x) }

type Line = { costs: Dec, by: Option<Email>, on: List<Date> }
type Invoice = {
  due: Date, sent: Option<Instant>, every: Duration, total: Dec, tip: Option<Dec>, billed: Email, lines: List<Line>, covers: Span, note: Json,
  tags: Set<Text>, rates: Map<Text, Dec>, marks: Option<Maybe>, more: List<Option<Maybe>>
}
table invoices: Table<Text, Invoice>

fn day(d: Int): Date { Option.withDefault(Date.of(2026, 11, d), Date.fromDays(0)) }
fn invoice(): Invoice {
  let lines = [Line { costs: Dec.of(120, 2), by: Some(email("bob@b.c")), on: [day(1), day(2)] }, Line { costs: Dec.of(-5, 1), by: None, on: [] }];
  Invoice {
    due: day(30), sent: Some(Time.fromMs(1796029200000)), every: Duration.minutes(60), total: Dec.of(350, 2), tip: None,
    billed: email("ada@b.c"), lines, covers: span(day(1), day(30)), note: Json.from(1),
    tags: Set.fromList(["b", "a"]), rates: Map.fromList([std.Pair.of("no", Dec.of(25, 2))]),
    marks: Some(maybe(None)), more: [None, Some(maybe(None)), Some(maybe(Some(marks(["x"]))))]
  }
}
fn put(): Unit / {Db} { Table.put(invoices, "a", invoice()) }
fn get(): Option<Invoice> / {Db} { Table.get(invoices, "a") }
fn made(): Option<Invoice> { Some(invoice()) }
"#;

fn call(fx: &Fx, name: &str) -> String {
    format!("{:?}", fx.call(&ns(&fx.defs)[name], vec![]))
}

fn serve(fx: &Fx) -> Vec<PrepareStep> {
    let entries: IndexMap<String, String> = ns(&fx.defs).iter().map(|(n, h)| (n.clone(), h.clone())).collect();
    fx.tables.prepare(&entries, "v1", &["v1".into()], &[]).unwrap_or_else(|e| panic!("{}", e.message()))
}

/// The row that `put` makes, as the database has it.
fn held(db: &mut Box<dyn SqlDriver>) -> Vec<Json> {
    let sql = "SELECT due, sent, every, CAST(total AS TEXT) AS total, tip, billed, CAST(lines AS TEXT) AS lines, CAST(covers AS TEXT) AS covers, \
               CAST(tags AS TEXT) AS tags, CAST(rates AS TEXT) AS rates, CAST(marks AS TEXT) AS marks, CAST(more AS TEXT) AS more FROM invoices";
    let mut all = rows(db, sql);
    assert_eq!(all.len(), 1);
    let read = |v: SqlValue| match v {
        SqlValue::Null => Json::Null,
        SqlValue::Int(n) => n.into(),
        // JSON's null, which isn't the column's.
        SqlValue::Text(t) if t == "null" => json!({ "json": null }),
        SqlValue::Text(t) if t.starts_with(['{', '[']) => serde_json::from_str(&t).unwrap(),
        SqlValue::Text(t) => t.into(),
        v => panic!("{v:?}"),
    };
    all.remove(0).into_iter().map(read).collect()
}

fn plain() -> Vec<Json> {
    let lines = json!([{ "by": "bob@b.c", "on": ["2026-11-01", "2026-11-02"], "costs": "1.20" }, { "by": null, "on": [], "costs": "-0.5" }]);
    let covers = json!({ "from": "2026-11-01", "to": "2026-11-30" });
    let (tags, rates) = (json!(["a", "b"]), json!([{ "first": "no", "second": "0.25" }]));
    let (marks, more) = (json!({ "json": null }), json!([null, { "Some": null }, { "Some": ["x"] }]));
    let head = vec!["2026-11-30".into(), "2026-11-30T09:00:00.000Z".into(), 3_600_000.into(), "3.50".into(), Json::Null, "ada@b.c".into()];
    [head, vec![lines, covers, tags, rates, marks, more]].concat()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_reads_as_what_it_says() {
    for (url, dir) in databases() {
        let fx = setup_with_std(url, dir, APP);
        call(&fx, "put");
        assert_eq!(call(&fx, "get"), call(&fx, "made"));
        let (int, json, dec) = if fx.engine() == "postgres" { ("BIGINT", "JSONB", "NUMERIC") } else { ("INTEGER", "TEXT", "TEXT") };
        let mut db = fx.peek();
        assert_eq!(
            columns(&mut db, fx.engine(), "invoices"),
            [
                "key TEXT NOT NULL".into(),
                "billed TEXT NOT NULL".into(),
                format!("covers {json} NOT NULL"),
                "due TEXT NOT NULL".into(),
                format!("every {int} NOT NULL"),
                format!("lines {json} NOT NULL"),
                format!("marks {json}"),
                format!("more {json} NOT NULL"),
                format!("note {json} NOT NULL"),
                format!("rates {json} NOT NULL"),
                "sent TEXT".into(),
                format!("tags {json} NOT NULL"),
                format!("tip {dec}"),
                format!("total {dec} NOT NULL"),
            ]
        );
        assert_eq!(held(&mut db), plain());
        // What another tool writes has to be a value of the type.
        for (column, wrong) in [("due", "2026-02-30"), ("due", "30/11/2026"), ("sent", "2026-11-30"), ("total", "3.0000000000000000001")] {
            db.inspect(&format!("UPDATE invoices SET {column} = '{wrong}'")).unwrap();
            let e = fx.fails(&ns(&fx.defs)["get"]);
            assert!(e.contains(&format!("column {column} holds")) && e.contains(wrong) && e.contains("which is not of its type"), "{e}");
            call(&fx, "put");
        }
    }
}

/// Leave the table as an earlier build would, and restart: it kept all of these as JSON of what is
/// inside them.
fn earlier_build(fx: &mut Fx) {
    let pg = fx.engine() == "postgres";
    let mut db = fx.peek();
    let made = [
        ("billed", r#"{"raw":"ada@b.c"}"#),
        ("covers", r#"{"from":{"day":1,"month":11,"year":2026},"to":{"day":30,"month":11,"year":2026}}"#),
        ("due", r#"{"day":30,"month":11,"year":2026}"#),
        ("every", r#"{"ms":3600000}"#),
        (
            "lines",
            r#"[{"by":{"raw":"bob@b.c"},"costs":{"places":2,"units":120},"on":[{"day":1,"month":11,"year":2026},{"day":2,"month":11,"year":2026}]},{"by":null,"costs":{"places":1,"units":-5},"on":[]}]"#,
        ),
        ("marks", r#"{"Maybe":null}"#),
        ("more", r#"[null,{"Maybe":null},{"Maybe":{"all":["x"]}}]"#),
        ("note", "1"),
        ("rates", r#"{"entries":[{"first":"no","second":{"places":2,"units":25}}]}"#),
        ("sent", r#"{"ms":1796029200000}"#),
        ("tags", r#"{"items":["a","b"]}"#),
        ("tip", ""),
        ("total", r#"{"places":2,"units":350}"#),
    ];
    let of = |f: &dyn Fn(&str, &str) -> String| made.iter().map(|(n, v)| f(n, v)).collect::<Vec<_>>().join(", ");
    let column = |n: &str, _: &str| {
        let null = if ["sent", "marks", "tip"].contains(&n) { "" } else { " NOT NULL" };
        if pg { format!("{n} JSONB{null}") } else { format!("{n} TEXT{null} CHECK (json_valid({n}))") }
    };
    let (key, suffix) = if pg { ("TEXT COLLATE \"C\"", "") } else { ("TEXT", " STRICT") };
    db.inspect("DROP TABLE invoices").unwrap();
    db.inspect(&format!("CREATE TABLE invoices (key {key} PRIMARY KEY NOT NULL, {}){suffix}", of(&column))).unwrap();
    let value = |_: &str, v: &str| if v.is_empty() { "NULL".into() } else { format!("'{v}'") };
    db.inspect(&format!("INSERT INTO invoices (key, {}) VALUES ('a', {})", of(&|n, _| n.into()), of(&value))).unwrap();
    for kind in ["text", "int", "dec", "json"] {
        db.inspect(&format!(r#"UPDATE _shadow_tables SET layout = replace(layout, '"kind":{{"of":"{kind}"}}', '"kind":"json"')"#)).unwrap();
    }
    assert_eq!(rows(&mut db, "SELECT name FROM _shadow_tables WHERE layout LIKE '%\"of\"%'").len(), 0);
    fx.restart();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_an_earlier_build_wrote_gets_plain_columns() {
    for (url, dir) in databases() {
        let mut fx = setup_with_std(url, dir, APP);
        serve(&fx);
        call(&fx, "put");
        earlier_build(&mut fx);
        // Until a server prepares it, code reads and writes the table as it is.
        assert_eq!(call(&fx, "get"), call(&fx, "made"));
        call(&fx, "put");
        assert_eq!(held(&mut fx.peek())[0], json!({ "day": 30, "month": 11, "year": 2026 }));
        let steps = serve(&fx);
        assert_eq!(steps.iter().map(|s| (s.action, s.rows)).collect::<Vec<_>>(), [("rewritten", Some(1))]);
        assert_eq!(held(&mut fx.peek()), plain());
        assert_eq!(call(&fx, "get"), call(&fx, "made"));
        fx.restart();
        assert_eq!(serve(&fx).iter().map(|s| s.action).collect::<Vec<_>>(), ["kept"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_keeps_dates_and_prices_and_gives_them_back() {
    let head = r#"
use std.{Date, Dec}
opaque type Email = { raw: Text } for email
fn email(raw: Text): Email { Email { raw: raw } }
"#;
    let v1 = format!("{head}type Bill = {{ no: Int }}\ntable bills: Table<Text, Bill>\nfn count(): Int / {{Db}} {{ Table.count(bills) }}");
    let v2 = format!(
        r#"{head}type Bill = {{ no: Int, due: Option<Date>, total: Dec, by: Email }}
fn fromV1(b: BillV1): Bill {{ Bill {{ no: b.no, due: None, total: Dec.of(0, 0), by: email("") }} }}
fn toV1(b: Bill): BillV1 {{ BillV1 {{ no: b.no }} }}
table bills: Table<Text, Bill> {{ from BillV1 up fromV1 down toV1 }}
fn put(): Unit / {{Db}} {{ Table.put(bills, "a", Bill {{ no: 1, due: Date.of(2026, 11, 30), total: Dec.of(350, 2), by: email("ada@b.c") }}) }}
fn get(): Option<Bill> / {{Db}} {{ Table.get(bills, "a") }}
"#
    );
    for (url, dir) in databases() {
        let mut fx = setup_with_std(url, dir, &v1);
        let old = ns(&fx.defs);
        edit(&fx.defs, "", vec![("Bill".into(), "BillV1".into())]);
        edit(&fx.defs, &v2, vec![]);
        let new = ns(&fx.defs);
        let serve = |fx: &mut Fx, ns: &NsMap, version: &str| {
            let entries: IndexMap<String, String> = ns.iter().map(|(n, h)| (n.clone(), h.clone())).collect();
            fx.restart();
            let steps = fx.tables.prepare(&entries, version, &["v1".into(), "v2".into()], &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            (steps.iter().map(|s| (s.kept, s.restored)).collect::<Vec<_>>(), rows(&mut fx.peek(), "SELECT * FROM bills"))
        };
        serve(&mut fx, &new, "v2");
        fx.call(&new["put"], vec![]);
        let made = format!("{:?}", fx.call(&new["get"], vec![]));
        let (steps, row) = serve(&mut fx, &old, "v1");
        assert_eq!((steps, row), (vec![(1, 0)], vec![vec![txt("a"), SqlValue::Int(1)]]));
        assert_eq!(serve(&mut fx, &new, "v2").0, [(0, 1)]);
        assert_eq!(format!("{:?}", fx.call(&new["get"], vec![])), made);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_from_a_later_build_is_left_alone() {
    for (url, dir) in databases() {
        let mut fx = setup_with_std(url, dir, APP);
        call(&fx, "put");
        let update = |kind: &str| format!(r#"UPDATE _shadow_tables SET layout = replace(layout, '"kind":{{"of":"dec"}}', '"kind":{kind}')"#);
        let was = rows(&mut fx.peek(), "SELECT layout FROM _shadow_tables");
        for (kind, why) in [(r#"{"of":"text"}"#, "holds its values as this build doesn't know"), (r#""money""#, "unknown variant")] {
            fx.peek().inspect(&update(kind)).unwrap();
            assert_ne!(rows(&mut fx.peek(), "SELECT layout FROM _shadow_tables"), was);
            fx.restart();
            let e = fx.fails(&ns(&fx.defs)["get"]);
            assert!(e.contains("table invoices") && e.contains(why), "{e}");
            let back = format!(
                r#"UPDATE _shadow_tables SET layout = replace(layout, '"name":"total","field":"total","kind":{kind}', '"name":"total","field":"total","kind":{{"of":"dec"}}')"#
            );
            let tip = back.replace("total", "tip");
            fx.peek().inspect(&back).unwrap();
            fx.peek().inspect(&tip).unwrap();
        }
        fx.restart();
        assert_eq!(call(&fx, "get"), call(&fx, "made"));
    }
}
