//! `#[db.unique(.number)]` above a table: its rules are code. They are checked against its rows,
//! are a part of its hash, and move with what they call. A table that one names goes by the name
//! it was made with, so that tables can point at each other.

use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap};
use shadow_store::MemoryStore;
use std::sync::Arc;

/// What a library has for rules.
const RULES: &str = "fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }
fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [Table.ref(t)] } }
fn strict<k, r>(rule: TableRule<k, r>): TableRule<k, r> { TableRule { plan: rule.plan, tables: rule.tables } }
";

const SHOP: &str = "type Customer = { name: Text }
type Invoice = { number: Text, customer: Int }
table customers: Table<Int, Customer>
#[unique(.number)]
#[points(.customer, customers)]
table invoices: Table<Int, Invoice>
fn numbers(): List<Text> / {Db<invoices>} { List.map(Table.rows(invoices), fn(x) => x.number) }
";

fn request(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

fn delete(names: &[&str]) -> EditRequest {
    EditRequest { source: None, deletes: names.iter().map(|n| n.to_string()).collect(), ..request("") }
}

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    edit(&mut cb, RULES).await;
    cb
}

async fn shop() -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, SHOP).await;
    cb
}

async fn edit_on(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    cb.edit(branch, &request(src)).await.unwrap_or_else(|e| panic!("{src}: {}", e.to_json()))
}

async fn edit(cb: &mut Codebase, src: &str) -> EditResult {
    edit_on(cb, "main", src).await
}

/// The error that refuses a request, as JSON.
async fn refused(cb: &mut Codebase, req: &EditRequest) -> String {
    match cb.edit("main", req).await {
        Ok(_) => panic!("{:?} {:?} was accepted", req.source, req.deletes),
        Err(e) => e.to_json().to_string(),
    }
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn ns(cb: &mut Codebase) -> NsMap {
    ns_of(cb, "main").await
}

/// How `name` reads with its docs.
async fn view(cb: &mut Codebase, name: &str) -> String {
    let ns = ns(cb).await;
    let docs = cb.doc_map("main").await.unwrap();
    cb.view_with_docs(&ns, &docs, name).await.unwrap()
}

/// The hash of `name` once `src` is saved.
async fn saved(cb: &mut Codebase, src: &str, name: &str) -> String {
    edit(cb, src).await;
    ns(cb).await[name].clone()
}

/// The names of `after` that hold another hash than in `before`.
fn moved<'a>(before: &NsMap, after: &'a NsMap) -> Vec<&'a str> {
    let mut out: Vec<&str> = after.iter().filter(|(n, h)| before.get(*n).is_some_and(|b| b != *h)).map(|(n, _)| n.as_str()).collect();
    out.sort();
    out
}

#[tokio::test]
async fn rules_print_back_as_they_were_written() {
    let mut cb = shop().await;
    let plain = saved(&mut cb, "table invoices: Table<Int, Invoice>", "invoices").await;
    let src = "/// What was sold.\n#[unique(.number)]\n#[points(.customer, customers) |> strict]\npub table invoices: Table<Int, Invoice>";
    let hash = saved(&mut cb, src, "invoices").await;
    assert_eq!(view(&mut cb, "invoices").await, src);
    // One bracket for all, and the doc below it.
    let same = "#[unique(.number), points(.customer, customers) |> strict,]\n/// What was sold.\npub table invoices: Table<Int, Invoice>";
    assert_eq!(saved(&mut cb, same, "invoices").await, hash);
    assert_eq!(view(&mut cb, "invoices").await, src);
    // Each of many as it is.
    let rules = ["unique(.number)", "points(.customer, customers)", "unique(.customer)", "points(.customer, customers) |> strict", "unique(.number) |> strict"];
    let many = format!("#[{}]\ntable many: Table<Int, Invoice>", rules.join("]\n#["));
    saved(&mut cb, &many, "many").await;
    assert_eq!(view(&mut cb, "many").await, many);

    // A table without rules is stored as it always was, and one with them in a form that a version
    // which would leave them out refuses to read.
    assert_ne!(plain, hash);
    for (h, form, has) in [(&plain, "\"v\":1", false), (&hash, "\"v\":2", true)] {
        let body = cb.store.get(&format!("defs/{h}")).await.unwrap().unwrap().body;
        assert!(body.contains(form) && body.contains("\"rules\"") == has, "{body}");
    }
    // Taking them out gives the table that it was.
    assert_eq!(saved(&mut cb, "table invoices: Table<Int, Invoice>", "invoices").await, plain);
}

#[tokio::test]
async fn a_rule_has_to_fit_its_table() {
    let mut cb = shop().await;
    let other = "type Label = { text: Text }\nimpl FieldAttribute<Label> {}\nfn label(text: Text): Label { Label { text: text } }
fn other(): TableRule<Int, Customer> { unique(.name) }\nfn noted(): TableRule<Int, Invoice> / {Log} { Log.info(\"x\"); unique(.number) }";
    edit(&mut cb, other).await;
    let mut wrong = vec![];
    for (src, id, want) in [
        ("#[unique(.nme)] table t: Table<Int, Invoice>", "S0303", "`Invoice` has no field `nme`"),
        ("#[unique] table t: Table<Int, Invoice>", "S0302", "TableRule<Int, Invoice>"),
        ("#[7] table t: Table<Int, Invoice>", "S0302", "expected `TableRule<Int, Invoice>`"),
        ("#[other()] table t: Table<Int, Invoice>", "S0302", "expected `TableRule<Int, Invoice>`"),
        ("#[unique(.number), other()] table t: Table<Int, Invoice>", "S0302", "expected `TableRule<Int, Invoice>`"),
        ("#[points(.number, customers)] table t: Table<Int, Invoice>", "S0302", "expected `Int`, found `Text`"),
        ("#[points(.customer, gone)] table t: Table<Int, Invoice>", "S0201", "unknown name `gone`"),
        ("#[noted()] table t: Table<Int, Invoice>", "S0401", "can't perform effects, and those of `t` perform `Log`"),
        // Attributes stand above a table, or before a field, and each says something about one of them.
        ("#[label(\"No.\")] table t: Table<Int, Invoice>", "S0302", "`Label` says something about a field: write it before one"),
        ("type T = { #[unique(.number)] number: Text }", "S0328", "write it above the table"),
        ("type T = { #[unique] number: Text }", "S0328", "write it above the table"),
        ("type T = { #[label(\"No.\"), other() |> strict] number: Text, #[unique(.at)] at: Int }", "S0328", "write it above the table"),
        ("#[was(\"bills\")] table t: Table<Int, Invoice>", "S0328", "`was` is an attribute of a field, not of a table"),
        ("#[unique(.number)] fn f(): Int { 1 }", "S0328", "or above a table"),
        ("#[unique(.number)] pub fn f(): Int { 1 }", "S0328", "or above a table"),
        ("#[unique(.number)] type T = { number: Text }", "S0328", "or above a table"),
        ("#[unique(.number)] opaque type T = { number: Text } for f", "S0328", "or above a table"),
        ("#[unique(.number)] test t { true }", "S0328", "or above a table"),
        ("#[unique(.number)] effect E { fn op(): Int }", "S0328", "or above a table"),
        ("#[unique(.number)] trait T<a> { fn op(x: a): Int }", "S0328", "or above a table"),
        ("#[unique(.number)] impl Show<Invoice> { fn show(x: Invoice): Text { x.number } }", "S0328", "or above a table"),
        ("pub #[unique(.number)] table t: Table<Int, Invoice>", "S0328", "stand above its `pub`"),
        ("#[unique(.number)] pub #[unique(.number)] table t: Table<Int, Invoice>", "S0328", "stand above its `pub`"),
        // What the table can't have before it is made.
        (
            "fn mine(): Int / {Db<t>} { Table.count(t) }\nfn rule(): TableRule<Int, Invoice> { let _ = mine; unique(.number) }\n#[rule()] table t: Table<Int, Invoice>",
            "",
            "one of its rules calls `rule`",
        ),
    ] {
        let e = refused(&mut cb, &request(src)).await;
        // There is no value yet that could be converted.
        if !e.contains(want) || !e.contains(id) || e.contains("withDefault") {
            wrong.push(format!("{src}: wanted {id} {want}\n  {e}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_table_moves_with_what_its_rules_call() {
    let mut cb = shop().await;
    let before = ns(&mut cb).await;
    let unique = "fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from([Field.path(f)]), tables: [] } }";
    let r = edit(&mut cb, unique).await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let after = ns(&mut cb).await;
    assert_eq!(moved(&before, &after), ["invoices", "numbers", "unique"]);
    // The same as if it was written so.
    let mut again = fresh().await;
    edit(&mut again, unique).await;
    edit(&mut again, SHOP).await;
    assert_eq!(ns(&mut again).await["numbers"], after["numbers"]);

    // It is among those who call it, and what it can't do without.
    assert_eq!(cb.callers(&after, "unique").await.unwrap(), ["invoices"]);
    assert_eq!(cb.callers(&after, "customers").await.unwrap(), ["invoices"]);
    assert_eq!(cb.deps(&after, "invoices").await.unwrap(), ["Invoice", "customers", "points", "unique"]);

    // Under a new name, its text has it.
    cb.edit("main", &EditRequest { source: None, renames: vec![("unique".into(), "db.once".into())], ..request("") }).await.unwrap();
    let text = view(&mut cb, "invoices").await;
    assert!(text.starts_with("#[db.once(.number)]\n"), "{text}");
    assert_eq!(ns(&mut cb).await["invoices"], after["invoices"]);
}

#[tokio::test]
async fn a_rule_names_a_table_by_the_name_it_was_made_with() {
    let mut cb = shop().await;
    let before = ns(&mut cb).await;
    // Its rows change, and who points at it doesn't.
    edit(&mut cb, "type Customer = { name: Text, email: Text }").await;
    let after = ns(&mut cb).await;
    assert_eq!(moved(&before, &after), ["Customer", "customers"]);
    // Nor does it when it is called something else.
    cb.edit("main", &EditRequest { source: None, renames: vec![("customers".into(), "clients".into())], ..request("") }).await.unwrap();
    assert_eq!(ns(&mut cb).await["invoices"], before["invoices"]);
    let text = view(&mut cb, "invoices").await;
    assert!(text.contains("#[points(.customer, clients)]"), "{text}");
    assert_eq!(saved(&mut cb, &text, "invoices").await, before["invoices"]);
    // A new table under the old name is another one.
    edit(&mut cb, "table customers: Table<Int, Customer>").await;
    assert_eq!(view(&mut cb, "invoices").await, text);
    assert_ne!(saved(&mut cb, &text.replace("clients", "customers"), "invoices").await, before["invoices"]);
    assert!(view(&mut cb, "invoices").await.contains("#[points(.customer, customers)]"));
}

/// A database that a version runs on has them all, whoever uses it: `with_named_tables`.
#[tokio::test]
async fn a_version_has_the_tables_that_only_a_rule_names() {
    let mut cb = shop().await;
    edit(
        &mut cb,
        "type Region = { name: Text }
type Customer = { name: Text, region: Int }
table regions: Table<Int, Region>
#[points(.region, regions)] table customers: Table<Int, Customer>
fn names(): List<Text> / {Db<customers>} { List.map(Table.rows(customers), fn(x) => x.name) }
fn other(): Int { 1 }",
    )
    .await;
    cb.edit("main", &EditRequest { source: None, renames: vec![("customers".into(), "clients".into())], ..request("") }).await.unwrap();
    let with = async |cb: &mut Codebase, names: &[&str]| {
        let ns = ns(cb).await;
        let is = |h: &String| ns.iter().find(|(_, x)| *x == h).map(|(n, _)| n.clone()).unwrap();
        // One that has nothing loaded yet, as a server that starts.
        let entries = names.iter().map(|n| ns[*n].clone()).collect();
        let all = Codebase::new(cb.store.clone()).with_named_tables(&ns, entries).await.unwrap();
        all.iter().map(is).collect::<Vec<_>>()
    };
    assert_eq!(with(&mut cb, &["other"]).await, ["other"]);
    assert_eq!(with(&mut cb, &["numbers"]).await, ["numbers", "clients", "regions"]);
    assert_eq!(with(&mut cb, &["names", "numbers"]).await, ["names", "numbers", "regions"]);
    // `names` no longer fits, so it stays on the table that it was written for: there is only one.
    let r = edit(&mut cb, "type Customer = { called: Text, region: Int }").await;
    assert_eq!(r.todos.len(), 1, "{:?}", r.todos);
    assert_eq!(with(&mut cb, &["names", "numbers"]).await, ["names", "numbers", "regions"]);
    assert_eq!(with(&mut cb, &["numbers"]).await, ["numbers", "clients", "regions"]);
}

#[tokio::test]
async fn tables_can_point_at_each_other_and_at_themselves() {
    let mut cb = fresh().await;
    let src = "type Room = { floor: Int, next: Int }
type Floor = { lobby: Int }
#[points(.floor, floors)]
#[points(.next, rooms)]
table rooms: Table<Int, Room>
#[points(.lobby, rooms)]
table floors: Table<Int, Floor>
fn all(): Int / {Db<floors>, Db<rooms>} { Table.count(rooms) + Table.count(floors) }";
    edit(&mut cb, src).await;
    let before = ns(&mut cb).await;
    for name in ["rooms", "floors"] {
        let text = view(&mut cb, name).await;
        assert_eq!(saved(&mut cb, &text, name).await, before[name], "{text}");
    }
    edit(&mut cb, "type Room = { floor: Int, next: Int, beds: Int }").await;
    let after = ns(&mut cb).await;
    assert_eq!(moved(&before, &after), ["Room", "all", "rooms"]);
    // Their text saves everything again, in whatever order.
    let mut again = fresh().await;
    let mut texts = vec![];
    for name in ["all", "floors", "rooms", "Floor", "Room"] {
        texts.push(view(&mut cb, name).await);
    }
    edit(&mut again, &texts.join("\n")).await;
    assert_eq!(moved(&after, &ns(&mut again).await), Vec::<&str>::new());
}

#[tokio::test]
async fn what_a_rule_names_is_not_taken_away() {
    let mut cb = shop().await;
    for (names, want) in [(vec!["customers"], "invoices uses `customers`"), (vec!["unique"], "invoices uses `unique`")] {
        let e = refused(&mut cb, &delete(&names)).await;
        assert!(e.contains(want), "{names:?}: {e}");
    }
    let e = refused(&mut cb, &request("fn customers(): Int { 1 }")).await;
    assert!(e.contains("`customers` is no table any more, but a rule of `invoices` names it"), "{e}");
    // Both at once, or with the rule changed.
    let both = EditRequest { deletes: vec!["customers".into()], ..request("#[unique(.number)] table invoices: Table<Int, Invoice>") };
    cb.edit("main", &both).await.unwrap();
    let mut cb = shop().await;
    cb.edit("main", &delete(&["customers", "invoices", "numbers"])).await.unwrap();
    // One that points at itself goes alone.
    edit(&mut cb, "type Place = { within: Int }\n#[points(.within, places)] table places: Table<Int, Place>").await;
    cb.edit("main", &delete(&["places"])).await.unwrap();
}

#[tokio::test]
async fn a_table_that_others_point_at_keeps_its_keys() {
    let mut cb = shop().await;
    let e = refused(&mut cb, &request("table customers: Table<Text, Customer>")).await;
    assert!(e.contains("S0302") && e.contains("a rule of the table `invoices` names `customers`, and does not fit its new type"), "{e}");
    assert!(e.contains("change `invoices` in the same edit"), "{e}");
    // Together with who points at it, or with the type of its rows.
    edit(&mut cb, "table customers: Table<Text, Customer>\ntype Invoice = { number: Text, customer: Text }").await;
    let mut cb = shop().await;
    edit(&mut cb, "table customers: Table<Text, Customer>\n#[unique(.number)] table invoices: Table<Int, Invoice>").await;
}

#[tokio::test]
async fn a_table_whose_rules_no_longer_fit_stays_as_it_was() {
    let mut cb = shop().await;
    let before = ns(&mut cb).await;
    let r = edit(&mut cb, "type Invoice = { ref: Text, customer: Int }").await;
    assert!(matches!(&r.todos[..], [t] if t.name == "invoices" && t.error.contains("`Invoice` has no field `number`")), "{:?}", r.todos);
    // With the rows that it had, so that what uses it still does.
    let after = ns(&mut cb).await;
    assert_eq!(moved(&before, &after), ["Invoice"]);
    let r = edit(&mut cb, "#[unique(.ref)]\n#[points(.customer, customers)]\ntable invoices: Table<Int, Invoice>").await;
    assert_eq!(r.todos.len(), 1, "{:?}", r.todos);
    let r = edit(&mut cb, "fn numbers(): List<Text> / {Db<invoices>} { List.map(Table.rows(invoices), fn(x) => x.ref) }").await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
}

#[tokio::test]
async fn merges_bring_rules_and_what_they_call_together() {
    let mut cb = shop().await;
    cb.fork("main", "left").await.unwrap();
    cb.fork("main", "right").await.unwrap();
    let unique = "fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from([Field.path(f)]), tables: [] } }";
    edit_on(&mut cb, "left", unique).await;
    edit_on(&mut cb, "right", "type Refund = { number: Text }\n#[unique(.number)] table refunds: Table<Int, Refund>").await;
    for (from, into) in [("left", "right"), ("right", "left")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert!(r.todos.is_empty(), "{:?}", r.todos);
    }
    let (left, right) = (ns_of(&mut cb, "left").await, ns_of(&mut cb, "right").await);
    assert_eq!(left, right);
    let mut again = fresh().await;
    for src in [unique, SHOP, "type Refund = { number: Text }\n#[unique(.number)] table refunds: Table<Int, Refund>"] {
        edit(&mut again, src).await;
    }
    assert_eq!(moved(&left, &ns(&mut again).await), Vec::<&str>::new());
}

/// One branch gives a table other keys, and the other branch points at it: no edit saw both.
#[tokio::test]
async fn a_rule_that_does_not_fit_what_another_branch_did_is_a_todo() {
    let shop = "type Customer = { name: Text }\ntable customers: Table<Int, Customer>\nfn other(): Int { 1 }";
    let invoices = "type Invoice = { customer: Int }\n#[points(.customer, customers)] table invoices: Table<Int, Invoice>";
    for both_have_it in [false, true] {
        let mut cb = fresh().await;
        edit(&mut cb, shop).await;
        if both_have_it {
            edit(&mut cb, "type Invoice = { customer: Int }\ntable invoices: Table<Int, Invoice>").await;
        }
        for branch in ["keys", "rule", "aside"] {
            cb.fork("main", branch).await.unwrap();
        }
        edit_on(&mut cb, "keys", "table customers: Table<Text, Customer>").await;
        edit_on(&mut cb, "rule", invoices).await;
        for (from, into) in [("keys", "rule"), ("rule", "keys")] {
            let r = cb.merge(from, into, "human:me").await.unwrap();
            let said: Vec<String> = r.todos.iter().map(|t| format!("{}: {}", t.name, t.error)).collect();
            assert_eq!(said, ["invoices: a rule of it no longer fits `customers`: expected `Text`, found `Int`"], "{from} into {into}");
        }
        assert_eq!(ns_of(&mut cb, "keys").await, ns_of(&mut cb, "rule").await);
        edit_on(&mut cb, "aside", "fn other(): Int { 2 }").await;
        let r = cb.merge("aside", "rule", "human:me").await.unwrap();
        assert!(r.todos.is_empty(), "{:?}", r.todos);
        // Text that is written again has to fit.
        let e = cb.edit("rule", &request(invoices)).await.unwrap_err().to_json().to_string();
        assert!(e.contains("expected `Text`, found `Int`"), "{e}");
        edit_on(&mut cb, "rule", &invoices.replace("customer: Int", "customer: Text")).await;
    }
}

#[tokio::test]
async fn a_rule_goes_by_the_eq_that_its_type_has_now() {
    let types = "type Email = { raw: Text }
type User = { email: Email }
fn once<k, r, a: Eq>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }";
    let table = "#[once(.email)] table users: Table<Int, User>";
    let own = "impl Eq<Email> { fn eq(a: Email, b: Email): Bool { Text.lower(a.raw) == Text.lower(b.raw) } }";
    let mut cb = fresh().await;
    edit(&mut cb, types).await;
    for branch in ["left", "right"] {
        cb.fork("main", branch).await.unwrap();
    }
    edit(&mut cb, table).await;
    let before = ns(&mut cb).await;
    edit(&mut cb, own).await;
    let after = ns(&mut cb).await;
    assert_eq!(moved(&before, &after), ["users"]);

    // Two branches that bring one half each come to the same.
    edit_on(&mut cb, "left", own).await;
    edit_on(&mut cb, "right", table).await;
    for (from, into) in [("left", "right"), ("right", "left")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert!(r.todos.is_empty(), "{:?}", r.todos);
        assert_eq!(ns_of(&mut cb, into).await["users"], after["users"], "{from} into {into}");
    }
    cb.edit("main", &delete(&["Eq.Email"])).await.unwrap();
    assert_eq!(ns(&mut cb).await["users"], before["users"]);
}

#[tokio::test]
async fn a_rule_on_a_table_that_another_branch_deleted_is_a_todo() {
    let mut cb = fresh().await;
    edit(&mut cb, "type Customer = { name: Text }\ntable customers: Table<Int, Customer>\nfn other(): Int { 1 }").await;
    cb.fork("main", "less").await.unwrap();
    cb.fork("main", "more").await.unwrap();
    cb.edit("less", &delete(&["customers"])).await.unwrap();
    edit_on(&mut cb, "more", "type Invoice = { customer: Int }\n#[points(.customer, customers)] table invoices: Table<Int, Invoice>").await;
    for (from, into) in [("less", "more"), ("more", "less")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert!(matches!(&r.todos[..], [t] if t.name == "invoices" && t.error.starts_with("uses `customers`, which is gone")), "{:?}", r.todos);
    }
    assert_eq!(ns_of(&mut cb, "less").await, ns_of(&mut cb, "more").await);
    // Later merges have nothing to do with it.
    cb.fork("main", "aside").await.unwrap();
    edit_on(&mut cb, "aside", "fn other(): Int { 2 }").await;
    let r = cb.merge("aside", "more", "human:me").await.unwrap();
    assert!(r.todos.is_empty(), "{:?}", r.todos);
}
