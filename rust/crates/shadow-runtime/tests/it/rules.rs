//! The rules above a table when code runs. Tests keep them as a database does.

use crate::regions::{check, check_stops};

/// Rules as a library gives them, on fields and on fields inside records.
const PEOPLE: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn rule<k, r>(name: Text, paths: List<List<Text>>): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name, paths: paths }), tables: [] } }

type Address = { city: Text, code: Option<Int> }
type Person = { name: Text, email: Option<Text>, address: Address, born: Int }
#[
  rule("unique", [["email"]]),
  rule("unique", [["name"], ["address", "city"]]),
  rule("index", [["born"]]),
] table people: Table<Int, Person>
fn person(name: Text, email: Option<Text>, city: Text): Person {
  Person { name: name, email: email, address: Address { city: city, code: None }, born: 1990 }
}
fn ann(): Person { person("Ann", Some("ann@x.example"), "Oslo") }
fn emails(): List<Option<Text>> / {Db} { List.map(Table.rows(people), fn(p: Person) => p.email) }

fn alike(): Unit / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", ann().email, "Rome")) }
fn both(): Unit / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Ann", None, "Oslo")) }
fn oneOfTwo(): Int / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Ann", None, "Rome")); Table.put(people, 3, person("Bob", None, "Oslo")); Table.count(people) }
fn noneIsLikeNoOther(): Int / {Db} { Table.put(people, 1, person("Ann", None, "Oslo")); Table.put(people, 2, person("Bob", None, "Oslo")); Table.count(people) }
fn itself(): List<Option<Text>> / {Db} {
  Table.put(people, 1, ann());
  Table.put(people, 1, Person { born: 1991, ..ann() });
  Table.update(people, 1, fn(p) => p);
  emails()
}
fn freed(): List<Option<Text>> / {Db} {
  Table.put(people, 1, ann());
  Table.put(people, 1, person("Ann", Some("new@x.example"), "Oslo"));
  Table.put(people, 2, person("Bob", ann().email, "Rome"));
  Table.delete(people, 1);
  Table.put(people, 3, person("Ann", Some("new@x.example"), "Oslo"));
  emails()
}
// A row that is there already is not added, whatever else it is like.
fn there(): Bool / {Db} { Table.put(people, 1, ann()); Table.insert(people, 1, ann()) }
fn thereButLikeAnother(): Bool / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", None, "Rome")); Table.insert(people, 2, ann()) }
fn newButLikeAnother(): Bool / {Db} { Table.put(people, 1, ann()); Table.insert(people, 2, ann()) }
fn updated(): Option<Person> / {Db} { Table.put(people, 1, ann()); Table.update(people, 2, fn(was) => Some(ann())) }
fn swapped(): Bool / {Db} { Table.put(people, 1, ann()); Table.put(people, 2, person("Bob", None, "Rome")); Table.swap(people, 2, Some(person("Bob", None, "Rome")), Some(ann())) }
fn notSwapped(): Bool / {Db} { Table.put(people, 1, ann()); Table.swap(people, 2, Some(ann()), Some(ann())) }

// Several writes at once: all or none, each after the one before.
fn atOnce(then: fn() -> Unit / {Db}): Bool / {Db} {
  handle then() with Db(all: List<DbChange> = []) {
    read(t, plan) => resume(Db.read(t, plan)),
    write(changes) => resume(true, List.concat(all, changes)),
    return(_) => Db.write(all),
  }
}
fn noneOfThem(): Result<Bool, Json> / {Db} { Table.put(people, 3, person("Cid", None, "Rome")); Table.attempt(fn() => atOnce(fn() => { Table.delete(people, 3); Table.put(people, 1, ann()); Table.put(people, 2, ann()) })) }
fn noneOfThemThen(): List<Option<Text>> / {Db} { noneOfThem(); emails() }
fn oneAfterTheOther(): Bool / {Db} { Table.put(people, 1, ann()); atOnce(fn() => { Table.delete(people, 1); Table.put(people, 2, ann()) }) }
"#;

#[test]
fn no_two_rows_are_alike_in_a_unique_field() {
    check(
        PEOPLE,
        &[
            ("oneOfTwo", "3"),
            ("noneIsLikeNoOther", "2"),
            ("itself", r#"[Some("ann@x.example")]"#),
            ("freed", r#"[Some("ann@x.example"), Some("new@x.example")]"#),
            ("there", "false"),
            ("thereButLikeAnother", "false"),
            ("notSwapped", "false"),
            ("noneOfThem", r#"Err(Json({"rule":"unique","table":"people","fields":["email"]}))"#),
            ("noneOfThemThen", "[None]"),
            ("oneAfterTheOther", "true"),
        ],
    );
    let email = "the table people already has a row with the same `email`";
    check_stops(
        PEOPLE,
        &[
            ("alike", email),
            ("both", "the table people already has a row with the same `name` and `address.city`"),
            ("newButLikeAnother", email),
            ("updated", email),
            ("swapped", email),
        ],
    );
}

/// A test sees what a server answers to a request whose write broke a rule. What a streamed answer
/// does comes after its status, so there it stops the test.
#[test]
fn a_router_answers_a_broken_rule_with_a_conflict() {
    let src = &format!(
        r#"{PEOPLE}
type At = {{ id: Int }}
fn put(id: Int): Text / {{Db}} {{ Table.put(people, id, ann()); "added" }}
fn plain(at: Path<At>): Text / {{Db}} {{ put(at.value.id) }}
fn streamed(at: Path<At>): Response / {{Db}} {{ Response.stream(200, "text/plain", fn() => Stream.write(put(at.value.id))) }}
fn app(): Router {{ Router.layer(Router.routes([Route.put("/people/:id", plain), Route.put("/streamed/:id", streamed)]), Layer.requestId) }}
fn asked(paths: List<Text>): List<Text> / {{Db, Test}} {{
  List.map(paths, fn(path) => {{ let r = Router.handle(app(), Request.put(path)); "${{Response.status(r)}} ${{Response.body(r)}}" }})
}}
fn twice(): Bool / {{Db, Test}} {{
  asked(["/people/1", "/people/2"]) == ["200 added", "409 " ++ """{{"error":{{"code":"conflict","message":"there is already one with the same email"}}}}"""]
}}
fn ids(): List<Option<Text>> / {{Db, Test}} {{
  List.map(["/people/1", "/people/2"], fn(path) => Response.header(Router.handle(app(), Request.put(path)), "x-request-id"))
}}
fn tooLate(): List<Text> / {{Db, Test}} {{ asked(["/streamed/1", "/streamed/2"]) }}
"#
    );
    check(src, &[("twice", "true"), ("ids", r#"[Some("req-1"), Some("req-2")]"#)]);
    check_stops(src, &[("tooLate", "the table people already has a row with the same `email`")]);
}

#[test]
fn a_rule_that_can_not_be_kept_says_why() {
    let table = |rule: &str| {
        format!(
            r#"
type Address = {{ city: Text }}
type Row = {{ name: Text, file: Bytes, address: Address, tags: List<Text>, scan: Scan, pin: Text @Secret }}
type Scan = {{ page: Bytes }}
fn plan<k, r>(json: Text): TableRule<k, r> {{ TableRule {{ plan: Option.withDefault(Json.parse(json), Json.from(0)), tables: [] }} }}
#[plan("{}")] table rows: Table<Int, Row>
fn use(): Int / {{Db}} {{ Table.count(rows) }}
"#,
            rule.replace('"', "\\\"")
        )
    };
    let nine = format!(r#"{{"rule":"index","paths":[{}]}}"#, [r#"["name"]"#; 9].join(","));
    for (rule, why) in [
        (r#"{"rule":"unique","paths":[["nme"]]}"#, "can't be kept: the table's rows have no field `nme`"),
        (r#"{"rule":"unique","paths":[["address"]]}"#, "can't be kept: `.address` can't be compared: a table keeps its values as JSON"),
        (r#"{"rule":"index","paths":[["$key"]]}"#, "can't be kept: the key is one of its own"),
        (r#"{"rule":"index","paths":["name"]}"#, "can't be kept: a path is a list of field names"),
        (r#"{"rule":"index","paths":[]}"#, "can't be kept: `index` is on 1 to 8 fields, not 0"),
        (&nine, "can't be kept: `index` is on 1 to 8 fields, not 9"),
        (
            r#"{"rule":"unique","paths":[["name"]],"where":[]}"#,
            "this `shadow` doesn't know, `unique` with `where`: it may take a newer `shadow`, or an older version of the library that the rule comes from",
        ),
        (r#"{"rule":"unique","paths":[["name"]],"refused":"it is Tuesday"}"#, "can't be kept: it is Tuesday"),
        (
            r#"{"rule":"unique","paths":[["name"],["pin"]]}"#,
            "can't be kept: `.pin` holds `@Secret` data, and a write that fails would say that another row has the same: put it on a hash of it, in a field of its own",
        ),
    ] {
        check_stops(&table(rule), &[("use", &format!("the table rows has a rule that {why}"))]);
    }
    for rule in [r#"{"rule":"unique","paths":[["address","city"],["name"]],"where":null}"#, r#"{"rule":"index","paths":[["pin"]]}"#] {
        check(&table(rule), &[("use", "0")]);
    }
}

/// Customers with invoices, whose lines go with them. A quote is only a hint. Customers know who
/// brought them, and a payment has to be settled first.
const INVOICES: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>>, onDelete: Option<Text> }
fn to<k, r, t, s, e>(field: Text, table: Table<t, s, {e}>, onDelete: Option<Text>): TableRule<k, r> {
  TableRule { plan: Json.from(Plan { rule: "references", paths: [[field]], onDelete: onDelete }), tables: [Table.ref(table)] }
}

type Customer = { name: Text, by: Option<Text> }
type Invoice = { customer: Text, quote: Option<Int> }
type Line = { invoice: Int, text: Text }
type Payment = { invoice: Int, customer: Text }

#[to("by", customers, None)] table customers: Table<Text, Customer>
table quotes: Table<Int, Text>
#[to("customer", customers, Some("cascade")), to("quote", quotes, Some("clear"))] table invoices: Table<Int, Invoice>
#[to("invoice", invoices, Some("cascade"))] table lines: Table<Int, Line>
#[to("customer", customers, Some("cascade")), to("invoice", invoices, None)] table payments: Table<Int, Payment>

fn some(): Unit / {Db} {
  Table.put(customers, "ann", Customer { name: "Ann", by: None });
  Table.put(customers, "bob", Customer { name: "Bob", by: None });
  Table.put(quotes, 7, "a boat");
  Table.put(invoices, 1, Invoice { customer: "ann", quote: Some(7) });
  Table.put(invoices, 2, Invoice { customer: "bob", quote: None });
  Table.put(invoices, 3, Invoice { customer: "ann", quote: None });
  Table.put(lines, 10, Line { invoice: 1, text: "hull" });
  Table.put(lines, 20, Line { invoice: 2, text: "sail" });
  Table.put(lines, 30, Line { invoice: 3, text: "mast" })
}
fn has(): List<Int> / {Db} { List.concat(Table.keys(invoices), Table.keys(lines)) }

fn there(): List<Int> / {Db} { some(); has() }
fn noCustomer(): Unit / {Db} { some(); Table.put(invoices, 4, Invoice { customer: "cid", quote: None }) }
fn noQuote(): Option<Invoice> / {Db} { some(); Table.update(invoices, 1, fn(i) => Some(Invoice { customer: "ann", quote: Some(8) })) }
fn firstOfAll(): Unit / {Db} { Table.put(lines, 1, Line { invoice: 1, text: "early" }) }
fn itself(): Int / {Db} { Table.put(customers, "eve", Customer { name: "Eve", by: Some("eve") }); Table.delete(customers, "eve"); Table.count(customers) }
fn unlikeItself(): Unit / {Db} { Table.put(customers, "eve", Customer { name: "Eve", by: Some("Eve") }) }

// What goes with a row, and with that.
fn withoutAnn(): List<Int> / {Db} { some(); Table.delete(customers, "ann"); has() }
fn swappedOut(): List<Int> / {Db} { some(); Table.swap(customers, "ann", Table.get(customers, "ann"), None); has() }
fn updatedAway(): List<Int> / {Db} { some(); Table.update(customers, "ann", fn(c) => None); has() }
fn nobody(): List<Int> / {Db} { some(); Table.delete(customers, "zed"); has() }
fn withoutQuote(): Option<Invoice> / {Db} { some(); Table.delete(quotes, 7); Table.get(invoices, 1) }
// A customer that brought another stays, and so does all that would have gone with them.
fn brought(): Unit / {Db} { some(); Table.put(customers, "cid", Customer { name: "Cid", by: Some("ann") }); Table.delete(customers, "ann") }
fn broughtAndKept(): List<Int> / {Db} { Table.attempt(brought); some(); Table.put(customers, "cid", Customer { name: "Cid", by: Some("ann") }); Table.attempt(fn() => Table.delete(customers, "ann")); has() }
// A payment goes with its customer, but not with an invoice.
fn paid(): Unit / {Db} { some(); Table.put(payments, 1, Payment { invoice: 1, customer: "ann" }); Table.delete(invoices, 1) }
fn paidByAnn(): List<Int> / {Db} { some(); Table.put(payments, 1, Payment { invoice: 1, customer: "ann" }); Table.delete(customers, "ann"); has() }
fn paidByBob(): Unit / {Db} { some(); Table.put(payments, 1, Payment { invoice: 1, customer: "bob" }); Table.delete(customers, "ann") }
fn refused(): Result<Unit, Json> / {Db} { Table.attempt(paid) }
fn missing(): Result<Unit, Json> / {Db} { Table.attempt(noCustomer) }

// Two that brought each other, and a chain that ends where it began.
type Page = { after: Option<Int> }
#[to("after", pages, Some("cascade"))] table pages: Table<Int, Page>
fn ring(): Int / {Db} {
  Table.put(pages, 1, Page { after: None });
  Table.put(pages, 2, Page { after: Some(1) });
  Table.put(pages, 3, Page { after: Some(2) });
  Table.put(pages, 1, Page { after: Some(3) });
  Table.put(pages, 4, Page { after: None });
  Table.delete(pages, 2);
  Table.count(pages)
}
"#;

#[test]
fn what_a_row_refers_to_is_there() {
    check(
        INVOICES,
        &[("there", "[1, 2, 3, 10, 20, 30]"), ("itself", "0"), ("missing", r#"Err(Json({"rule":"references","table":"invoices","fields":["customer"]}))"#)],
    );
    let customer = "the table invoices can't take a row whose `customer` doesn't exist";
    check_stops(
        INVOICES,
        &[
            ("noCustomer", customer),
            ("noQuote", &customer.replace("customer", "quote")),
            ("firstOfAll", "the table lines can't take a row whose `invoice` doesn't exist"),
            ("unlikeItself", "the table customers can't take a row whose `by` doesn't exist"),
        ],
    );
}

#[test]
fn a_delete_takes_along_what_a_rule_says() {
    check(
        INVOICES,
        &[
            ("withoutAnn", "[2, 20]"),
            ("swappedOut", "[2, 20]"),
            ("updatedAway", "[2, 20]"),
            ("nobody", "[1, 2, 3, 10, 20, 30]"),
            ("withoutQuote", r#"Some({ customer: "ann", quote: None })"#),
            ("broughtAndKept", "[1, 2, 3, 10, 20, 30]"),
            ("paidByAnn", "[2, 20]"),
            ("refused", r#"Err(Json({"rule":"inUse","table":"payments","fields":["invoice"]}))"#),
            ("ring", "1"),
        ],
    );
    let invoice = "the row can't be deleted: it is the `invoice` of a row in the table payments";
    check_stops(
        INVOICES,
        &[("brought", "the row can't be deleted: it is the `by` of a row in the table customers"), ("paid", invoice), ("paidByBob", invoice)],
    );
}

#[test]
fn a_reference_that_can_not_be_kept_says_why() {
    let table = |plan: &str, tables: &str| {
        format!(
            r#"
type Address = {{ city: Text }}
type Row = {{ owner: Text, maybe: Option<Int>, paid: Bool, address: Address, pin: Text @Secret }}
fn plan<k, r>(json: Text, tables: List<TableRef>): TableRule<k, r> {{ TableRule {{ plan: Option.withDefault(Json.parse(json), Json.from(0)), tables: tables }} }}
table owners: Table<Text, Text>
#[plan("{}", [{tables}])] table rows: Table<Int, Row>
fn use(): Int / {{Db}} {{ Table.count(rows) }}
"#,
            plan.replace('"', "\\\"")
        )
    };
    let one = "Table.ref(owners)";
    for (plan, tables, why) in [
        (r#"{"rule":"references","paths":[["owner"]]}"#, "", "can't be kept: `references` leads to one table, not 0"),
        (r#"{"rule":"references","paths":[["owner"]]}"#, "Table.ref(owners), Table.ref(owners)", "can't be kept: `references` leads to one table, not 2"),
        (r#"{"rule":"references","paths":[["owner"],["paid"]]}"#, one, "can't be kept: `references` is on one field, not 2"),
        (
            r#"{"rule":"references","paths":[["address","city"]]}"#,
            one,
            "can't be kept: `.address.city` is a part of another field, and `references` is on one of the row's own",
        ),
        (r#"{"rule":"references","paths":[["paid"]]}"#, one, "can't be kept: `.paid` can't be the key of a table: that is an Int or a Text"),
        (r#"{"rule":"references","paths":[["owner"]],"onDelete":"clear"}"#, one, "can't be kept: `.owner` can't be cleared, because it is never `None`"),
        (
            r#"{"rule":"references","paths":[["pin"]]}"#,
            one,
            "can't be kept: `.pin` holds `@Secret` data, and a delete that fails would say that a row has it: refer to a key that is no secret",
        ),
        (
            r#"{"rule":"references","paths":[["owner"]],"onDelete":"ignore"}"#,
            one,
            "this `shadow` doesn't know, `references` with `onDelete` \"ignore\": it may take a newer `shadow`, or an older version of the library that the rule comes from",
        ),
        (
            r#"{"rule":"unique","paths":[["owner"]]}"#,
            one,
            "this `shadow` doesn't know, `unique` with other tables: it may take a newer `shadow`, or an older version of the library that the rule comes from",
        ),
        (
            r#"{"rule":"unique","paths":[["owner"]],"onDelete":"clear"}"#,
            "",
            "this `shadow` doesn't know, `unique` with `onDelete`: it may take a newer `shadow`, or an older version of the library that the rule comes from",
        ),
    ] {
        check_stops(&table(plan, tables), &[("use", &format!("the table rows has a rule that {why}"))]);
    }
    for plan in [r#"{"rule":"references","paths":[["maybe"]],"onDelete":"clear"}"#, r#"{"rule":"references","paths":[["owner"]],"onDelete":null}"#] {
        check(&table(plan, one), &[("use", "0")]);
    }
}

/// What a library has for rules, and tables with some that no version knows.
const SRC: &str = r#"
type Plan = { rule: Text }
fn rule<k, r>(name: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name }), tables: [] } }
fn endless<k, r>(n: Int): TableRule<k, r> { endless(n + 1) }

table plain: Table<Int, Text>
#[rule("newer")] table newer: Table<Int, Text>
#[TableRule { plan: Json.from([1]), tables: [] }] table odd: Table<Int, Text>
#[endless(0)] table stuck: Table<Int, Text>

fn put<e>(t: Table<Int, Text, {e}>): Int / {e} { Table.put(t, 1, "a"); Table.count(t) }
fn inPlain(): Int / {Db} { put(plain) }
fn inNewer(): Int / {Db} { put(newer) }
fn inOdd(): Int / {Db} { put(odd) }
fn inStuck(): Int / {Db} { put(stuck) }
fn reads(): Int / {Db} { put(plain) + Table.count(newer) }
"#;

#[test]
fn a_table_is_not_used_without_one_of_its_rules() {
    check(SRC, &[("inPlain", "1")]);
    let newer = "the table newer has a rule that this `shadow` doesn't know, `newer`: it may take a newer `shadow`, or an older version of the library that the rule comes from";
    check_stops(
        SRC,
        &[
            ("inNewer", newer),
            ("reads", newer),
            ("inOdd", &newer.replace("newer has", "odd has").replace("`newer`", "[1]")),
            (
                "inStuck",
                "the rules of the table stuck could not be worked out: evaluation ran out of fuel after 1,000,000 steps: an endless loop, or too much data for one run",
            ),
        ],
    );
}
