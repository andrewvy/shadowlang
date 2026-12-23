//! References from one table to another, as the engine and its databases keep them.

use crate::races::{at_once, call};
use crate::rules::{app, make, serve, the_same_everywhere};
use crate::sqlite::{Fx, databases, edit, ns, rows};
use indexmap::IndexMap;
use shadow_db::SqlTables;
use shadow_db::driver::SqlValue;
use shadow_runtime::eval::EffectHandler;
use shadow_runtime::handlers::TestHandler;
use shadow_runtime::rules::BROKEN;
use shadow_runtime::value::{Value, show_value};
use std::sync::Arc;

/// Customers with invoices, whose lines go with them. A quote is only a hint. Customers know who
/// brought them, and a payment has to be settled first.
const SHOP: &str = r#"
type Customer = { name: Text, by: Option<Text> }
type Invoice = { customer: Text, quote: Option<Int> }
type Line = { invoice: Int, text: Text }
type Payment = { invoice: Int, customer: Text }

#[db.mayReference(.by, customers)] table customers: Table<Text, Customer>
table quotes: Table<Int, Text>
#[db.references(.customer, customers) |> db.cascade]
#[db.mayReference(.quote, quotes) |> db.clear]
table invoices: Table<Int, Invoice>
#[db.references(.invoice, invoices) |> db.cascade]
#[db.unique(.invoice) |> db.then(.text)]
table lines: Table<Int, Line>
#[db.references(.customer, customers) |> db.cascade]
#[db.references(.invoice, invoices)]
table payments: Table<Int, Payment>

fn customer(k: Text, by: Option<Text>): Unit / {Db} { Table.put(customers, k, Customer { name: Text.upper(k), by }) }
fn invoice(k: Int, customer: Text, quote: Option<Int>): Unit / {Db} { Table.put(invoices, k, Invoice { customer, quote }) }
fn line(k: Int, invoice: Int, text: Text): Unit / {Db} { Table.put(lines, k, Line { invoice, text }) }
fn seed(): Unit / {Db} {
  customer("ann", None);
  customer("bob", None);
  Table.put(quotes, 7, "a boat");
  invoice(1, "ann", Some(7));
  invoice(2, "bob", None);
  invoice(3, "ann", None);
  line(10, 1, "hull");
  line(20, 2, "sail");
  line(30, 3, "mast")
}
fn has(): Text / {Db} {
  let keys = fn(ks: List<Int>) => Text.join(List.map(ks, fn(k) => "${k}"), " ");
  "${Text.join(Table.keys(customers), " ")}: ${keys(Table.keys(invoices))}, ${keys(Table.keys(lines))}, ${Table.count(payments)}"
}
fn tried<e>(f: fn() -> Unit / {e}): Text / {e} {
  match db.attempt(f) { Ok(_) => "", Err(no) => "${no.rule} ${no.table}: ${Text.join(no.fields, ", ")}" }
}
"#;

#[test]
fn a_row_refers_to_one_that_is_there() {
    let src = r#"
fn story(): List<Text> / {Db} {
  let early = tried(fn() => invoice(1, "ann", None));
  seed();
  [
    early,
    tried(fn() => invoice(4, "cid", None)),
    tried(fn() => invoice(4, "ann", Some(8))),
    tried(fn() => { Table.update(invoices, 1, fn(i) => Option.map(i, fn(i) => Invoice { customer: "cid", ..i })); () }),
    tried(fn() => { Table.insert(invoices, 4, Invoice { customer: "cid", quote: None }); () }),
    tried(fn() => { Table.swap(invoices, 1, Table.get(invoices, 1), Some(Invoice { customer: "Ann", quote: None })); () }),
    // With a key that is there the row isn't looked at.
    tried(fn() => { Table.insert(invoices, 1, Invoice { customer: "cid", quote: None }); () }),
    // A row may refer to itself, and to one that is written just before.
    tried(fn() => customer("eve", Some("eve"))),
    tried(fn() => { customer("cid", Some("eve")); invoice(4, "cid", Some(7)) }),
    tried(fn() => { invoice(5, "dan", None); customer("dan", None) }),
    has(),
  ]
}
"#;
    let no = "references invoices: customer";
    let gives = [no, no, "references invoices: quote", no, no, no, "", "", "", no, "ann bob cid eve: 1 2 3 4, 10 20 30, 0"];
    the_same_everywhere(&format!("{SHOP}{src}"), "story", &gives);
}

#[test]
fn a_delete_goes_on_to_the_rows_that_a_rule_says() {
    let src = r#"
// Delete a customer, after something else, and say what is left. Nothing of it stays.
fn after(first: fn() -> Unit / {Db}, k: Text): Text / {Db} {
  let seen = catch(fn() => db.atomic(fn() => {
    first();
    let no = tried(fn() => Table.delete(customers, k));
    Fail.fail(if no == "" { has() } else { no })
  }));
  match seen { Ok(_) => "", Err(left) => left }
}
fn nothing(): Unit { () }
fn story(): List<Text> / {Db} {
  seed();
  let paid = fn(k: Int, invoice: Int, by: Text) => Table.put(payments, k, Payment { invoice, customer: by });
  let quote = fn() => match Option.andThen(Table.get(invoices, 1), fn(i) => i.quote) { Some(_) => "a quote", None => "no quote" };
  [
    after(nothing, "ann"),
    after(nothing, "zed"),
    // One that brought another stays, and so does all that would have gone with them.
    after(fn() => customer("cid", Some("ann")), "ann"),
    after(fn() => customer("ann", Some("ann")), "ann"),
    // A payment goes with its customer, but not with an invoice of another.
    after(fn() => paid(1, 1, "ann"), "ann"),
    after(fn() => paid(1, 1, "bob"), "ann"),
    after(fn() => { paid(1, 1, "ann"); paid(2, 2, "bob") }, "bob"),
    tried(fn() => { paid(1, 1, "ann"); Table.delete(invoices, 1) }),
    tried(fn() => { paid(1, 1, "ann"); Table.delete(payments, 1); Table.delete(invoices, 1) }),
    tried(fn() => { Table.update(invoices, 2, fn(_i) => None); () }),
    tried(fn() => { Table.swap(customers, "bob", Table.get(customers, "bob"), None); () }),
    has(),
    tried(fn() => { invoice(1, "ann", Some(7)); invoice(5, "ann", Some(7)); Table.delete(quotes, 7) }),
    "${quote()} ${Table.count(quotes)} ${has()}",
  ]
}
"#;
    let all = "ann bob: 1 2 3, 10 20 30, 0";
    let gives = [
        "bob: 2, 20, 0",
        all,
        "inUse customers: by",
        "bob: 2, 20, 0",
        "bob: 2, 20, 0",
        "inUse payments: invoice",
        "ann: 1 3, 10 30, 1",
        "inUse payments: invoice",
        "",
        "",
        "",
        "ann: 3, 30, 0",
        "",
        "no quote 0 ann: 1 3 5, 30, 0",
    ];
    the_same_everywhere(&format!("{SHOP}{src}"), "story", &gives);
}

/// More rows than one statement asks for, through three tables that end where they began.
#[test]
fn a_delete_of_many_rows_in_a_ring() {
    let src = r#"
type Page = { after: Option<Int> }
#[db.mayReference(.after, notes) |> db.cascade] table pages: Table<Int, Page>
type Note = { page: Int }
#[db.references(.page, pages) |> db.cascade] table notes: Table<Int, Note>
fn story(): List<Text> / {Db} {
  Table.put(pages, 0, Page { after: None });
  Table.put(pages, 1, Page { after: None });
  List.fold(List.range(1, 1201), (), fn(_u, k) => Table.put(notes, k, Note { page: if k <= 1100 { 0 } else { 1 } }));
  List.fold(List.range(2, 1202), (), fn(_u, k) => Table.put(pages, k, Page { after: Some(k - 1) }));
  Table.put(pages, 0, Page { after: Some(5) });
  Table.delete(notes, 1);
  let one = "${Table.count(pages)} ${Table.count(notes)}";
  Table.delete(notes, 5);
  [one, "${Table.count(pages)} ${Table.count(notes)}"]
}
"#;
    the_same_everywhere(src, "story", &["1201 1199", "101 100"]);
}

/// The references that the database keeps, by what their names begin with.
fn references(fx: &Fx) -> Vec<String> {
    let sql = match fx.engine() {
        "postgres" => {
            "SELECT conname::text AS name FROM pg_constraint WHERE contype = 'f' AND connamespace = current_schema()::regnamespace ORDER BY conname::text COLLATE \"C\""
        }
        _ => {
            "SELECT name FROM sqlite_schema WHERE type = 'trigger' AND name NOT LIKE '%\\_update' ESCAPE '\\' AND name NOT LIKE '%\\_delete' ESCAPE '\\' ORDER BY name"
        }
    };
    let text = |r: Vec<SqlValue>| if let Some(SqlValue::Text(t)) = r.into_iter().next() { t } else { panic!() };
    rows(&mut fx.peek(), sql).into_iter().map(text).map(|n| n.rsplit_once('_').unwrap().0.to_string()).collect()
}

type Version = IndexMap<String, String>;

/// The version of the app that this edit makes, by what each of these routes calls.
fn version(fx: &Fx, src: &str, routes: &[&str]) -> Version {
    edit(&fx.defs, src, vec![]);
    let ns = ns(&fx.defs);
    routes.iter().map(|r| (format!("POST /{r}"), ns[*r].clone())).collect()
}

/// What a route answers, or why it doesn't.
fn ask(fx: &Fx, tables: &Arc<SqlTables>, v: &Version, route: &str, args: Vec<Value>) -> String {
    let h = &v[&format!("POST /{route}")];
    call(fx, tables.clone(), h, args).map_or_else(|e| e.message().to_string(), |v| show_value(&v))
}

const V1: &str = r#"
type Invoice = { customer: Int, note: Text }
table customers: Table<Int, Text>
table invoices: Table<Int, Invoice>
fn meet(k: Int): Unit / {Db} { Table.put(customers, k, "somebody") }
fn sell(k: Int, customer: Int): Unit / {Db} { Table.put(invoices, k, Invoice { customer, note: "" }) }
fn leave(k: Int): List<Int> / {Db} { Table.delete(customers, k); Table.keys(invoices) }
"#;
const ROUTES: [&str; 3] = ["meet", "sell", "leave"];

/// A version with a reference that some rows break is refused, unless the environment comes back to
/// it. Then that is only for what is written from now on, until the next version.
#[test]
fn rows_that_break_a_new_reference_keep_the_version_out() {
    for db in databases() {
        let mut fx = app(db, V1);
        let v1 = version(&fx, "", &ROUTES);
        let v2 = version(&fx, "#[db.references(.customer, customers)] table invoices: Table<Int, Invoice>", &ROUTES);
        let v3 = version(&fx, "#[db.references(.customer, customers) |> db.cascade] table invoices: Table<Int, Invoice>", &ROUTES);
        let engine = fx.engine();
        let ok = |says: &[&str]| Ok(says.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let new = ok(&["a reference from `customer` to the table customers is new", "an index on `customer` is new"]);
        let gone = ok(&["the index invoices_customer_index is gone", "the reference invoices_customer_refers is gone"]);
        let refused = |n: &str| Err(format!("table invoices: {n} have a `customer` that doesn't exist, and the new version says that none may"));
        let sorted = |r: Result<Vec<String>, String>| r.map(|mut says| (says.sort(), says).1);
        let missing = "the table invoices can't take a row whose `customer` doesn't exist";
        let in_use = "the row can't be deleted: it is the `customer` of a row in the table invoices";
        let (one, two) = (|k: i64| vec![Value::Int(k)], |k: i64, c: i64| vec![Value::Int(k), Value::Int(c)]);

        assert_eq!(serve(&fx.tables, ("v1", &v1), &[], &[]), ok(&[]));
        ask(&fx, &fx.tables, &v1, "meet", one(1));
        ask(&fx, &fx.tables, &v1, "meet", one(2));
        for (k, customer) in [(1, 1), (2, 2), (3, 3), (4, 3), (5, 5)] {
            assert_eq!(ask(&fx, &fx.tables, &v1, "sell", two(k, customer)), "()");
        }
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &[]), refused("3 rows"), "{engine}");
        assert_eq!(references(&fx), [""; 0], "{engine}: nothing has changed");
        ask(&fx, &fx.tables, &v1, "sell", two(3, 1));
        ask(&fx, &fx.tables, &v1, "sell", two(4, 1));
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &[]), Err(refused("").unwrap_err().replace(" have", "1 row has")), "{engine}");
        ask(&fx, &fx.tables, &v1, "sell", two(5, 2));
        assert_eq!(sorted(serve(&fx.tables, ("v2", &v2), &["v1"], &[])), new, "{engine}");
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &[]), ok(&[]), "{engine}: they are found again");
        assert_eq!(references(&fx), ["invoices_customer_refers"], "{engine}");
        assert_eq!(ask(&fx, &fx.tables, &v2, "sell", two(6, 3)), missing, "{engine}");
        assert_eq!(ask(&fx, &fx.tables, &v2, "leave", one(1)), in_use, "{engine}");

        // Another server that is still on the version before learns it from the database.
        let other = Arc::new(SqlTables::open(fx.open(), fx.defs.clone(), "prod", None).unwrap_or_else(|e| panic!("{}", e.message())));
        assert_eq!(ask(&fx, &other, &v1, "sell", two(6, 3)), missing, "{engine}");
        assert_eq!(ask(&fx, &other, &v1, "leave", one(1)), in_use, "{engine}");
        // What a delete does is no business of the database, so only that changes.
        assert_eq!(serve(&fx.tables, ("v3", &v3), &["v1", "v2"], &[]), ok(&[]), "{engine}");
        assert_eq!(ask(&fx, &other, &v1, "leave", one(1)), "[2, 5]", "{engine}");
        assert_eq!(ask(&fx, &fx.tables, &v3, "leave", one(2)), "[]", "{engine}");

        // A reference goes with its rule.
        assert_eq!(sorted(serve(&fx.tables, ("v4", &v1), &["v1", "v2", "v3"], &[])), gone, "{engine}");
        assert_eq!(references(&fx), [""; 0], "{engine}");
        ask(&fx, &fx.tables, &v1, "meet", one(1));
        ask(&fx, &fx.tables, &v1, "sell", two(1, 1));
        ask(&fx, &fx.tables, &v1, "sell", two(2, 2));
        assert_eq!(ask(&fx, &fx.tables, &v1, "leave", one(1)), "[1, 2]", "{engine}");

        // A rollback waits for nobody, and nor does a server that starts again after it.
        let later =
            "a reference from `customer` to the table customers is only for rows written from now on, because 2 rows have a `customer` that doesn't exist";
        assert_eq!(sorted(serve(&fx.tables, ("v2", &v2), &["v1"], &["v3", "v4"])), ok(&[later, "an index on `customer` is new"]), "{engine}");
        fx.restart();
        assert_eq!(serve(&fx.tables, ("v2", &v2), &["v1"], &["v3", "v4"]), ok(&[]), "{engine}");
        assert_eq!(ask(&fx, &fx.tables, &v2, "sell", two(3, 3)), missing, "{engine}");
        ask(&fx, &fx.tables, &v2, "meet", one(1));
        assert_eq!(ask(&fx, &fx.tables, &v2, "leave", one(1)), in_use, "{engine}");
        // The version after that holds them all to it.
        assert_eq!(serve(&fx.tables, ("v5", &v3), &["v1", "v2"], &[]), refused("").map_err(|e| e.replace(" have", "1 row has")), "{engine}");
        ask(&fx, &fx.tables, &v2, "meet", one(2));
        assert_eq!(serve(&fx.tables, ("v5", &v3), &["v1", "v2"], &[]), ok(&["a reference from `customer` to the table customers is new"]), "{engine}");
        assert_eq!(ask(&fx, &fx.tables, &v3, "leave", one(1)), "[2]", "{engine}");
    }
}

/// A version that has no use for a table lets go of what it refers to.
#[test]
fn a_table_that_is_not_used_is_in_nobodys_way() {
    for db in databases() {
        let fx = app(db, V1);
        let v1 = version(&fx, "#[db.references(.customer, customers)] table invoices: Table<Int, Invoice>", &ROUTES);
        let left = "fn leave(k: Int): Int / {Db} { Table.delete(customers, k); Table.count(customers) }";
        let v2 = version(&fx, left, &["meet", "leave"]);
        serve(&fx.tables, ("v1", &v1), &[], &[]).unwrap();
        ask(&fx, &fx.tables, &v1, "meet", vec![Value::Int(1)]);
        ask(&fx, &fx.tables, &v1, "sell", vec![Value::Int(1), Value::Int(1)]);
        serve(&fx.tables, ("v2", &v2), &["v1"], &[]).unwrap();
        assert_eq!(references(&fx), [""; 0], "{}", fx.engine());
        assert_eq!(ask(&fx, &fx.tables, &v2, "leave", vec![Value::Int(1)]), "0", "{}", fx.engine());
        // The table is still there, and so is its row.
        let back = serve(&fx.tables, ("v1", &v1), &[], &["v2"]).unwrap();
        let later =
            "a reference from `customer` to the table customers is only for rows written from now on, because 1 row has a `customer` that doesn't exist";
        assert_eq!(back, [later], "{}", fx.engine());
    }
}

/// A migration that writes every row again puts another table in the old one's place, at either end
/// of a reference.
#[test]
fn a_reference_is_there_after_a_migration() {
    for db in databases() {
        let fx = app(db, V1);
        let v1 = version(&fx, "#[db.references(.customer, customers) |> db.cascade] table invoices: Table<Int, Invoice>", &ROUTES);
        serve(&fx.tables, ("v1", &v1), &[], &[]).unwrap();
        for (route, args) in [("meet", vec![1]), ("meet", vec![2]), ("sell", vec![1, 1]), ("sell", vec![2, 2]), ("sell", vec![3, 2])] {
            assert_eq!(ask(&fx, &fx.tables, &v1, route, args.into_iter().map(Value::Int).collect()), "()", "{}", fx.engine());
        }
        // The customers get other rows, then the invoices do.
        let customers = r#"
type Customer = { name: Text }
fn named(name: Text): Customer { Customer { name } }
fn name(c: Customer): Text { c.name }
table customers: Table<Int, Customer> { from Text up named down name }
fn meet(k: Int): Unit / {Db} { Table.put(customers, k, Customer { name: "somebody" }) }
"#;
        let v2 = version(&fx, customers, &ROUTES);
        edit(&fx.defs, "", vec![("Invoice".into(), "InvoiceV1".into())]);
        let invoices = r#"
type Invoice = { customer: Int, words: Text }
fn up(i: InvoiceV1): Invoice { Invoice { customer: i.customer, words: i.note } }
fn down(i: Invoice): InvoiceV1 { InvoiceV1 { customer: i.customer, note: i.words } }
#[db.references(.customer, customers) |> db.cascade]
table invoices: Table<Int, Invoice> { from InvoiceV1 up up down down }
fn sell(k: Int, customer: Int): Unit / {Db} { Table.put(invoices, k, Invoice { customer, words: "" }) }
"#;
        let v3 = version(&fx, invoices, &ROUTES);
        let missing = "the table invoices can't take a row whose `customer` doesn't exist";
        for (name, v, before, after) in [("v2", &v2, &["v1"][..], &[][..]), ("v3", &v3, &["v1", "v2"], &[]), ("v1", &v1, &[], &["v2", "v3"])] {
            serve(&fx.tables, (name, v), before, after).unwrap();
            assert_eq!(references(&fx), ["invoices_customer_refers"], "{} {name}", fx.engine());
            assert_eq!(ask(&fx, &fx.tables, v, "sell", vec![Value::Int(9), Value::Int(9)]), missing, "{} {name}", fx.engine());
        }
        // The version before the one that is served does all that too.
        assert_eq!(ask(&fx, &fx.tables, &v3, "leave", vec![Value::Int(2)]), "[1]", "{}", fx.engine());
    }
}

/// What is kept of a row for the way back goes with the row, whatever took it along.
#[test]
fn a_row_that_went_with_another_does_not_come_back() {
    for db in databases() {
        let fx = app(db, V1);
        let v1 = version(&fx, "#[db.references(.customer, customers) |> db.cascade] table invoices: Table<Int, Invoice>", &ROUTES);
        serve(&fx.tables, ("v1", &v1), &[], &[]).unwrap();
        edit(&fx.defs, "", vec![("Invoice".into(), "InvoiceV1".into())]);
        let without = r#"
type Invoice = { customer: Int }
fn up(i: InvoiceV1): Invoice { Invoice { customer: i.customer } }
fn down(i: Invoice): InvoiceV1 { InvoiceV1 { customer: i.customer, note: "" } }
#[db.references(.customer, customers) |> db.cascade]
table invoices: Table<Int, Invoice> { from InvoiceV1 up up down down }
fn sell(k: Int, customer: Int): Unit / {Db} { Table.put(invoices, k, Invoice { customer }) }
"#;
        let v2 = version(&fx, without, &ROUTES);
        for (route, args) in [("meet", vec![1]), ("meet", vec![2]), ("sell", vec![1, 1]), ("sell", vec![2, 2]), ("sell", vec![3, 2])] {
            ask(&fx, &fx.tables, &v1, route, args.into_iter().map(Value::Int).collect());
        }
        let notes = |sql: &str| {
            fx.peek().inspect(sql).unwrap();
            rows(&mut fx.peek(), "SELECT \"note\" FROM \"invoices\" ORDER BY \"key\"")
        };
        notes("UPDATE \"invoices\" SET \"note\" = 'n'");
        serve(&fx.tables, ("v2", &v2), &["v1"], &[]).unwrap();
        let kept = || rows(&mut fx.peek(), "SELECT \"key\" FROM \"_shadow_kept\" ORDER BY \"key\"").len();
        assert_eq!(kept(), 3, "{}", fx.engine());
        assert_eq!(ask(&fx, &fx.tables, &v2, "leave", vec![Value::Int(2)]), "[1]", "{}", fx.engine());
        assert_eq!(kept(), 1, "{}", fx.engine());
        for (route, args) in [("meet", vec![2]), ("sell", vec![3, 2])] {
            ask(&fx, &fx.tables, &v2, route, args.into_iter().map(Value::Int).collect());
        }
        serve(&fx.tables, ("v1", &v1), &[], &["v2"]).unwrap();
        let text = |t: &str| vec![SqlValue::Text(t.into())];
        assert_eq!(notes("SELECT 1 AS one"), [text("n"), text("")], "{}", fx.engine());
    }
}

/// Postgres cuts a name after 63 bytes.
#[test]
fn references_with_long_names() {
    let (table, field) = (format!("{}s", "table_".repeat(12)), "_field".repeat(12));
    let src = format!(
        r#"
type Row = {{ a{field}: Option<Int>, b{field}: Option<Int> }}
#[db.mayReference(.a{field}, {table})] #[db.mayReference(.b{field}, {table}) |> db.clear]
table {table}: Table<Int, Row>
fn add(k: Int, a: Option<Int>, b: Option<Int>): Text / {{Db}} {{
  match db.attempt(fn() => Table.insert({table}, k, Row {{ a{field}: a, b{field}: b }})) {{ Ok(did) => "${{did}}", Err(no) => "${{no.table}}: ${{Text.join(no.fields, ", ")}}" }}
}}
fn drop(k: Int): Text / {{Db}} {{
  match db.attempt(fn() => Table.delete({table}, k)) {{ Ok(_) => "gone", Err(no) => "${{no.rule}} ${{no.table}}: ${{Text.join(no.fields, ", ")}}" }}
}}
fn story(): List<Text> / {{Db}} {{ [add(1, None, None), add(2, Some(7), None), add(2, None, Some(7)), add(2, Some(1), None), add(3, None, Some(2)), drop(1), drop(2), drop(1)] }}"#
    );
    let (a, b) = (format!("{table}: a{field}"), format!("{table}: b{field}"));
    the_same_everywhere(&src, "story", &["true", &a, &b, "true", "true", &format!("inUse {a}"), "gone", "gone"]);
}

/// Whoever comes first decides, however many ask at once: no row is left without the one it refers to.
#[test]
fn no_row_loses_the_one_it_refers_to_in_a_race() {
    let src = format!(
        r#"{SHOP}
fn sell(k: Int, customer: Text): Text / {{Db}} {{ tried(fn() => {{ invoice(k, customer, None); line(k, k, "one") }}) }}
fn leave(k: Text): Text / {{Db}} {{ tried(fn() => Table.delete(customers, k)) }}
fn stray(): Int / {{Db}} {{
  let there = Table.keys(customers);
  let ofNobody = List.filter(Table.rows(invoices), fn(i) => !List.contains(there, i.customer));
  let all = Table.keys(invoices);
  List.length(ofNobody) + List.length(List.filter(Table.rows(lines), fn(l) => !List.contains(all, l.invoice)))
}}
fn brings(k: Text): Text / {{Db}} {{ tried(fn() => customer(k, Some("ann"))) }}
"#
    );
    for db in databases() {
        let fx = app(db, &src);
        let ns = ns(&fx.defs);
        make(&fx);
        let run = |f: &str, args: Vec<Value>| {
            let got = call(&fx, fx.tables.clone(), &ns[f], args).unwrap_or_else(|e| panic!("{} {f}: {}", fx.engine(), e.message()));
            got.as_str().map_or_else(|| show_value(&got), str::to_string)
        };
        for round in 0..6 {
            run("customer", vec![Value::text("ann"), Value::none()]);
            let got = at_once(9, |i| match i {
                4 => run("leave", vec![Value::text("ann")]),
                _ => run("sell", vec![Value::Int(round * 10 + i as i64), Value::text("ann")]),
            });
            assert_eq!(got[4], "", "{}: {got:?}", fx.engine());
            assert!(got.iter().all(|g| g.is_empty() || g == "references invoices: customer"), "{}: {got:?}", fx.engine());
            assert_eq!(run("stray", vec![]), "0", "{}: {got:?}", fx.engine());
        }
        // The same where the delete is refused if it comes second.
        for round in 0..6 {
            run("customer", vec![Value::text("ann"), Value::none()]);
            let who = format!("c{round}");
            let got = at_once(2, |i| if i == 0 { run("leave", vec![Value::text("ann")]) } else { run("brings", vec![Value::text(&who)]) });
            let said = [got[0].as_str(), got[1].as_str()];
            assert!([["", "references customers: by"], ["inUse customers: by", ""]].contains(&said), "{}: {got:?}", fx.engine());
            run("leave", vec![Value::text(&who)]);
        }
    }
}

/// Without an attempt, a request that breaks a reference fails as a whole, and says what it is.
#[test]
fn a_broken_reference_stops_the_transaction_it_is_in() {
    let src = format!(
        r#"{SHOP}
fn early(): Unit / {{Db, Fail<Text>}} {{ db.atomic(fn() => {{ customer("cid", None); invoice(9, "dan", None) }}) }}
fn late(): Unit / {{Db, Fail<Text>}} {{ db.atomic(fn() => {{ customer("cid", Some("ann")); Table.delete(customers, "ann") }}) }}
fn alone(): Unit / {{Db}} {{ Table.put(payments, 1, Payment {{ invoice: 1, customer: "ann" }}); Table.delete(invoices, 1) }}
"#
    );
    for db in databases() {
        let fx = app(db, &src);
        let ns = ns(&fx.defs);
        make(&fx);
        let in_memory: Arc<dyn EffectHandler> = Arc::new(TestHandler::new(Some(fx.defs.clone())));
        for (what, handler) in [("in memory", in_memory), (fx.engine(), fx.tables.clone())] {
            let run = |f: &str| call(&fx, handler.clone(), &ns[f], vec![]);
            run("seed").unwrap_or_else(|e| panic!("{what}: {}", e.message()));
            for (f, says) in [
                ("early", "the table invoices can't take a row whose `customer` doesn't exist"),
                ("late", "the row can't be deleted: it is the `by` of a row in the table customers"),
                ("alone", "the row can't be deleted: it is the `invoice` of a row in the table payments"),
            ] {
                let e = run(f).unwrap_err();
                assert_eq!((e.code.as_str(), e.message().as_str()), (BROKEN, says), "{what}: {f}");
            }
            assert_eq!(show_value(&run("has").unwrap()), "\"ann bob: 1 2 3, 10 20 30, 1\"", "{what}");
        }
    }
}
