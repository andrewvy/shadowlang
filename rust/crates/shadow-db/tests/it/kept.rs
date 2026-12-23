//! What a migration drops is kept for the way back: after a rollback, going forward again gives
//! every row the fields the older version had no room for (shadow_db::kept).

use crate::sqlite::{Fx, databases, edit, fields, ns, rows, setup_on, t, txt};
use indexmap::IndexMap;
use shadow_codebase::NsMap;
use shadow_db::driver::SqlValue;
use shadow_db::{PrepareStep, SqlTables};
use shadow_runtime::value::Value;
use std::sync::Arc;

const V1: &str = r#"
type Link = { url: Text, hits: Int }
table links: Table<Text, Link>
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0 }) }
"#;

/// Every version's: an edit that changes `Link` checks them against the new one.
const SAME: &str = r#"
fn hit(code: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, hits: x.hits + 1 }))
}
fn get(code: Text): Option<Link> / {Db} { Table.get(links, code) }
fn drop(code: Text): Unit / {Db} { Table.delete(links, code) }
fn all(): List<Link> / {Db} { Table.rows(links) }
"#;

const V2: &str = r#"
type Link = { url: Text, hits: Int, title: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0, title: "" }) }
fn name(code: Text, title: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, title: title }))
}
"#;

const V3: &str = r#"
type Link = { url: Text, hits: Int, title: Text, tags: List<Text> }
fn linkFromV2(o: LinkV2): Link { Link { url: o.url, hits: o.hits, title: o.title, tags: [] } }
fn linkToV2(l: Link): LinkV2 { LinkV2 { url: l.url, hits: l.hits, title: l.title } }
table links: Table<Text, Link> {
  from LinkV1 up linkFromV1 down linkToV1
  from LinkV2 up linkFromV2 down linkToV2
}
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0, title: "", tags: [] }) }
fn name(code: Text, title: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, title: title }))
}
fn tag(code: Text, tag: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, tags: [tag] }))
}
"#;

/// An environment that goes from version to version, each brought to the database as a server does.
struct Env {
    fx: Fx,
    versions: Vec<NsMap>,
}

impl Env {
    fn new((url, dir): (String, Option<tempfile::TempDir>), src: &str) -> Env {
        let fx = setup_on(url, dir, src, false);
        let versions = vec![ns(&fx.defs)];
        Env { fx, versions }
    }

    /// Make the next version, with the row type `Link` (or whichever) it replaces renamed.
    fn edit(&mut self, src: &str, ty: &str, old_name: &str) {
        edit(&self.fx.defs, "", vec![(ty.into(), old_name.into())]);
        edit(&self.fx.defs, src, vec![]);
        self.versions.push(ns(&self.fx.defs));
    }

    fn links(db: (String, Option<tempfile::TempDir>), n: usize) -> Env {
        let mut e = Env::new(db, &format!("{V1}{SAME}"));
        for (i, src) in [V2, V3].into_iter().take(n - 1).enumerate() {
            e.edit(&format!("{src}{SAME}"), "Link", &format!("LinkV{}", i + 1));
        }
        e
    }

    /// Serve version `v` (from 1), one of those the environment can go to being `window`.
    fn serve_in(&self, v: usize, window: &[usize]) -> Vec<PrepareStep> {
        let entries: IndexMap<String, String> = self.versions[v - 1].iter().map(|(n, h)| (n.clone(), h.clone())).collect();
        let window: Vec<String> = window.iter().map(|v| format!("v{v}")).collect();
        self.fx.tables.prepare(&entries, &format!("v{v}"), &window, &[]).unwrap_or_else(|e| panic!("{}", e.message()))
    }

    fn serve(&self, v: usize) -> Vec<PrepareStep> {
        self.serve_in(v, &(1..=self.versions.len()).collect::<Vec<_>>())
    }

    /// Call a function of version `v`, whatever the database holds.
    fn call(&self, v: usize, f: &str, args: &[&str]) -> Value {
        self.fx.call(&self.versions[v - 1][f], args.iter().map(|a| t(a)).collect())
    }

    fn get(&self, v: usize, code: &str) -> String {
        show(&self.call(v, "get", &[code]))
    }

    fn kept(&self) -> i64 {
        let n = rows(&mut self.fx.peek(), "SELECT CAST(count(*) AS TEXT) AS n FROM _shadow_kept");
        let SqlValue::Text(n) = &n[0][0] else { panic!("{n:?}") };
        n.parse().unwrap()
    }
}

fn show(v: &Value) -> String {
    fields(v).into_iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")
}

pub fn words(v: &Value) -> &str {
    let Value::Text(t) = v else { panic!("{v:?}") };
    t
}

/// (rows, kept, restored) of each step.
fn counts(steps: &[PrepareStep]) -> Vec<(usize, usize, usize)> {
    steps.iter().filter(|s| s.action == "migrated").map(|s| (s.rows.unwrap(), s.kept, s.restored)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn going_forward_after_a_rollback_gives_rows_their_dropped_fields_back() {
    for db in databases() {
        let e = Env::links(db, 2);
        e.serve(1);
        for c in ["a", "b", "c", "d"] {
            e.call(1, "add", &[c]);
        }
        assert_eq!(counts(&e.serve(2)), [(4, 0, 0)], "nothing is lost on the way up");
        for c in ["a", "b", "c"] {
            e.call(2, "name", &[c, &format!("Title {c}")]);
        }

        // back: three rows have a title the first version has no room for
        assert_eq!(counts(&e.serve(1)), [(4, 3, 0)]);
        assert_eq!(e.get(1, "a"), r#"hits 0, url "https://a""#);
        e.call(1, "hit", &["a"]);
        e.call(1, "drop", &["b"]);
        e.call(1, "drop", &["c"]);
        e.call(1, "add", &["c"]);

        // forward: the hit stays, the title is back, and a row deleted meanwhile is gone with its title
        assert_eq!(counts(&e.serve(2)), [(3, 0, 1)]);
        assert_eq!(e.get(2, "a"), r#"hits 1, title "Title a", url "https://a""#);
        assert!(matches!(e.call(2, "get", &["b"]), Value::Ctor(c) if &*c.c == "None"));
        assert_eq!(e.get(2, "c"), r#"hits 0, title "", url "https://c""#);
        assert_eq!(e.get(2, "d"), r#"hits 0, title "", url "https://d""#);
        assert_eq!(e.kept(), 0, "nothing is kept of what the table holds again");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn versions_two_steps_apart_keep_what_each_step_drops() {
    for db in databases() {
        let e = Env::links(db, 3);
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.serve(2);
        e.call(2, "name", &["a", "Notes"]);
        e.serve(3);
        e.call(3, "tag", &["a", "new"]);

        assert_eq!(counts(&e.serve(1)), [(1, 1, 0), (1, 1, 0)], "back through the second version");
        assert_eq!(e.get(1, "a"), r#"hits 0, url "https://a""#);
        e.call(1, "hit", &["a"]);
        assert_eq!(counts(&e.serve(3)), [(1, 0, 1), (1, 0, 1)]);
        assert_eq!(e.get(3, "a"), r#"hits 1, tags ["new"], title "Notes", url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_made_from_one_that_was_rolled_back_gets_what_that_one_kept() {
    for db in databases() {
        let e = Env::links(db, 3);
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.serve(2);
        e.call(2, "name", &["a", "Notes"]);
        e.serve(1);
        // the third version, which migrates from the second one's rows, is new to this database
        assert_eq!(counts(&e.serve(3)), [(1, 0, 1), (1, 0, 0)]);
        assert_eq!(e.get(3, "a"), r#"hits 0, tags [], title "Notes", url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_with_a_way_from_every_earlier_one_takes_the_newest() {
    let v3 = V3.replace("  from LinkV1 up linkFromV1 down linkToV1\n", "  from LinkV1 up straightFromV1 down straightToV1\n")
        + r#"
fn straightFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "none", tags: [] } }
fn straightToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
"#;
    for (rolled_back, db) in databases().into_iter().map(|d| (true, d)).chain(databases().into_iter().map(|d| (false, d))) {
        let mut e = Env::links(db, 2);
        e.edit(&format!("{v3}{SAME}"), "Link", "LinkV2");
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.serve(2);
        e.call(2, "name", &["a", "Notes"]);
        if rolled_back {
            e.serve(1);
        }
        assert_eq!(e.serve(3).len(), if rolled_back { 2 } else { 1 });
        assert_eq!(e.get(3, "a"), r#"hits 0, tags [], title "Notes", url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_made_after_the_rollback_wins_and_never_mixes_with_what_was_kept() {
    let v1 = r#"
type Person = { name: Text, note: Text }
table people: Table<Text, Person>
fn put(k: Text, name: Text): Unit / {Db} { Table.put(people, k, Person { name: name, note: "" }) }
fn rename(k: Text, name: Text): Option<Person> / {Db} {
  Table.update(people, k, fn(p: Option<Person>) => Option.map(p, fn(x: Person) => Person { ..x, name: name }))
}
fn get(k: Text): Option<Person> / {Db} { Table.get(people, k) }
"#;
    let v2 = r#"
type Person = { first: Text, last: Text, note: Text, title: Text }
fn fromV1(p: PersonV1): Person {
  let parts = Text.split(p.name, " ");
  Person { first: Option.withDefault(List.get(parts, 0), ""), last: Text.join(List.filter(parts, fn(x: Text) => Some(x) != List.get(parts, 0)), " "), note: p.note, title: "" }
}
fn toV1(p: Person): PersonV1 { PersonV1 { name: p.first ++ " " ++ p.last, note: p.note } }
table people: Table<Text, Person> { from PersonV1 up fromV1 down toV1 }
fn put(k: Text, name: Text): Unit / {Db} { Table.put(people, k, fromV1(PersonV1 { name: name, note: "" })) }
fn get(k: Text): Option<Person> / {Db} { Table.get(people, k) }
fn rename(k: Text, first: Text, last: Text): Option<Person> / {Db} {
  Table.update(people, k, fn(p: Option<Person>) => Option.map(p, fn(x: Person) => Person { ..x, first: first, last: last, title: "Dr" }))
}
"#;
    for db in databases() {
        let mut e = Env::new(db, v1);
        e.edit(v2, "Person", "PersonV1");
        e.serve(1);
        e.call(1, "put", &["k", "x"]);
        e.call(1, "put", &["m", "x"]);
        e.serve(2);
        e.call(2, "rename", &["k", "Mary Ann", "Smith"]);
        e.call(2, "rename", &["m", "Mary Ann", "Smith"]);
        e.serve(1);
        assert_eq!(e.get(1, "k"), r#"name "Mary Ann Smith", note """#);
        // The first name alone would still be what the migration gives, and must not come back
        // beside the new last name.
        e.call(1, "rename", &["k", "Mary Ann Jones"]);
        e.serve(2);
        assert_eq!(e.get(2, "k"), r#"first "Mary", last "Ann Jones", note "", title "Dr""#);
        assert_eq!(e.get(2, "m"), r#"first "Mary Ann", last "Smith", note "", title "Dr""#);
        // and the same for a request still on the first version
        e.call(1, "rename", &["m", "Mary Ann Jones"]);
        assert_eq!(e.get(2, "m"), r#"first "Mary", last "Ann Jones", note "", title "Dr""#);
        assert_eq!(e.get(1, "m"), r#"name "Mary Ann Jones", note """#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_the_next_version_removes_comes_back_on_a_rollback() {
    let v1 = r#"
type Task = { title: Text, done: Bool, extra: Json, due: Option<Int> }
table tasks: Table<Int, Task>
fn add(k: Int, extra: Json): Unit / {Db} { Table.put(tasks, k, Task { title: "t", done: false, extra: extra, due: Some(k) }) }
fn get(k: Int): Option<Task> / {Db} { Table.get(tasks, k) }
"#;
    let v2 = r#"
type Task = { title: Text, done: Bool }
fn fromV1(t: TaskV1): Task { Task { title: t.title, done: t.done } }
fn toV1(t: Task): TaskV1 { TaskV1 { title: t.title, done: t.done, extra: Json.from(0), due: None } }
table tasks: Table<Int, Task> { from TaskV1 up fromV1 down toV1 }
fn add(k: Int, extra: Json): Unit / {Db} { Table.put(tasks, k, Task { title: "t", done: false }) }
fn get(k: Int): Option<Task> / {Db} { Table.get(tasks, k) }
fn finish(k: Int): Option<Task> / {Db} {
  Table.update(tasks, k, fn(t: Option<Task>) => Option.map(t, fn(x: Task) => Task { ..x, done: true }))
}
"#;
    for db in databases() {
        let mut e = Env::new(db, v1);
        e.edit(v2, "Task", "TaskV1");
        e.serve(1);
        let extra = Value::Json(std::sync::Arc::new(serde_json::json!({ "z": 1, "a": [1.5, null], "file": "f".repeat(64) })));
        e.fx.call(&e.versions[0]["add"], vec![Value::Int(7), extra]);
        let before = e.fx.call(&e.versions[0]["get"], vec![Value::Int(7)]);
        assert_eq!(counts(&e.serve(2)), [(1, 1, 0)]);
        // gc finds the files that only a kept field mentions
        assert!(e.fx.tables.texts().unwrap().iter().any(|x| x.contains(&"f".repeat(64))));
        // a request still on the first version sees its row whole
        assert_eq!(show(&e.fx.call(&e.versions[0]["get"], vec![Value::Int(7)])), show(&before));
        e.fx.call(&e.versions[1]["finish"], vec![Value::Int(7)]);
        assert_eq!(counts(&e.serve(1)), [(1, 0, 1)]);
        let after = e.fx.call(&e.versions[0]["get"], vec![Value::Int(7)]);
        assert_eq!(show(&after), show(&before).replace("done false", "done true"));
    }
}

/// `sku` is `code` from the second version on, in a product and in the lines of an order, and the
/// third calls it `ref`. No version has a migration.
#[tokio::test(flavor = "multi_thread")]
async fn renamed_fields_keep_their_values_both_ways() {
    let app = |product: &str, line: &str, order: &str, name: &str| {
        format!(
            r#"
type Product = {{ {product}: Text, price: Int }}
type Line = {{ {line}: Text, qty: Int }}
type Order = {{ lines: List<Line>, gift: Option<Line>{order} }}
table products: Table<Text, Product>
table orders: Table<Text, Order>
fn put(k: Text): Unit / {{Db}} {{ Table.put(products, k, Product {{ {name}: k, price: 1 }}) }}
fn dearer(k: Text): Option<Product> / {{Db}} {{
  Table.update(products, k, fn(p: Option<Product>) => Option.map(p, fn(x: Product) => Product {{ ..x, price: x.price + 1 }}))
}}
fn get(k: Text): Option<Product> / {{Db}} {{ Table.get(products, k) }}
fn find(k: Text): Int / {{Db}} {{ List.length(List.filter(Table.rows(products), fn(p: Product) => p.{name} == k)) }}
fn first(k: Text): Text / {{Db}} {{
  match Table.get(orders, k) {{
    Some(o) => Text.join(List.map(o.lines, fn(l: Line) => l.{name}), ",") ++ "/" ++ Option.withDefault(Option.map(o.gift, fn(l: Line) => l.{name}), "-"),
    None => "none",
  }}
}}
"#
        )
    };
    let order = |name: &str, more: &str| {
        format!(
            r#"fn order(k: Text): Unit / {{Db}} {{
  Table.put(orders, k, Order {{ lines: [Line {{ {name}: k, qty: 1 }}, Line {{ {name}: "x", qty: 2 }}], gift: Some(Line {{ {name}: "g", qty: 1 }}){more} }})
}}"#
        )
    };
    let v1 = app("sku", "sku", "", "sku") + &order("sku", "");
    let v2 = app(r#"#[was("sku")] code"#, r#"#[was("sku")] code"#, ", note: Option<Text>", "code") + &order("code", ", note: Some(\"n\")");
    let both = r#"#[was("code"), was("sku")] ref"#;
    let v3 = app(both, both, ", note: Option<Text>", "ref") + &order("ref", ", note: None");
    for db in databases() {
        let mut e = Env::new(db, &v1);
        for src in [&v2, &v3] {
            edit(&e.fx.defs, src, vec![]);
            e.versions.push(ns(&e.fx.defs));
        }
        e.serve(1);
        for k in ["a", "b"] {
            e.call(1, "put", &[k]);
            e.call(1, "order", &[k]);
        }
        assert_eq!(counts(&e.serve(2)), [(2, 0, 0), (2, 0, 0)], "nothing is lost");
        assert_eq!(e.get(2, "a"), r#"code "a", price 1"#);
        assert_eq!(words(&e.call(2, "first", &["a"])), "a,x/g");
        e.call(2, "put", &["c"]);
        e.call(2, "order", &["c"]);
        e.call(2, "dearer", &["a"]);
        // A request still on the first version reads and writes the same rows.
        assert_eq!(e.get(1, "a"), r#"price 2, sku "a""#);
        e.call(1, "dearer", &["b"]);
        assert_eq!(e.get(2, "b"), r#"code "b", price 2"#);

        e.serve(1);
        assert_eq!(e.get(1, "c"), r#"price 1, sku "c""#);
        assert_eq!(words(&e.call(1, "first", &["c"])), "c,x/g");
        e.call(1, "put", &["d"]);

        // From the first version to the third, which knows both older names.
        e.serve(3);
        assert_eq!(e.get(3, "d"), r#"price 1, ref "d""#);
        assert_eq!(e.call(3, "find", &["a"]).as_int(), Some(1));
        assert_eq!(words(&e.call(3, "first", &["c"])), "c,x/g");
        e.serve(2);
        assert_eq!(e.get(2, "a"), r#"code "a", price 2"#);
        e.serve(1);
        assert_eq!(e.get(1, "a"), r#"price 2, sku "a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn code_on_another_version_reads_and_writes_whole_rows_during_the_swap() {
    for db in databases() {
        let e = Env::links(db, 3);
        e.serve(3);
        e.call(3, "add", &["a"]);
        e.call(2, "name", &["a", "Notes"]);
        e.call(3, "tag", &["a", "new"]);

        // after a rollback, a request still on a later version finds and leaves its own fields
        e.serve(1);
        assert_eq!(e.get(3, "a"), r#"hits 0, tags ["new"], title "Notes", url "https://a""#);
        e.call(3, "tag", &["a", "late"]);
        e.call(3, "hit", &["a"]);
        e.call(3, "add", &["b"]);
        e.call(3, "tag", &["b", "late"]);
        e.call(2, "name", &["b", "Late"]);
        assert_eq!(e.get(1, "a"), r#"hits 1, url "https://a""#);
        assert_eq!(e.get(2, "a"), r#"hits 1, title "Notes", url "https://a""#);
        assert_eq!(
            show(&Value::some(match e.call(3, "all", &[]) {
                Value::List(l) => l.last().unwrap().clone(),
                v => panic!("{v:?}"),
            })),
            r#"hits 0, tags ["late"], title "Late", url "https://b""#
        );
        e.serve(3);
        assert_eq!(e.get(3, "a"), r#"hits 1, tags ["late"], title "Notes", url "https://a""#);
        assert_eq!(e.get(3, "b"), r#"hits 0, tags ["late"], title "Late", url "https://b""#);

        // and one on an earlier version leaves the later fields alone
        e.call(1, "hit", &["a"]);
        assert_eq!(e.get(3, "a"), r#"hits 2, tags ["late"], title "Notes", url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_kept_goes_once_no_version_the_environment_can_go_to_uses_it() {
    for db in databases() {
        let e = Env::links(db, 3);
        e.serve(3);
        e.call(3, "add", &["a"]);
        e.call(2, "name", &["a", "Notes"]);
        e.call(3, "tag", &["a", "new"]);
        e.serve_in(2, &[3]);
        e.serve_in(1, &[2, 3]);
        assert_eq!(e.kept(), 2);
        // the third version leaves the window: only the second one's title is still kept
        e.fx.tables.prepare(&IndexMap::from([("get".to_string(), e.versions[0]["get"].clone())]), "v1", &["v2".to_string()], &[]).unwrap();
        assert_eq!(e.kept(), 1);
        e.serve_in(2, &[1]);
        assert_eq!(e.get(2, "a"), r#"hits 0, title "Notes", url "https://a""#);
        assert_eq!(e.get(3, "a"), r#"hits 0, tags [], title "Notes", url "https://a""#);
        // and with nothing to go back to, nothing is kept
        e.serve_in(1, &[]);
        assert_eq!(e.kept(), 0);
        e.serve_in(2, &[1]);
        assert_eq!(e.get(2, "a"), r#"hits 0, title "", url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_from_an_earlier_build_keeps_fields_for_the_versions_it_served() {
    let v2 = r#"
type Link = { url: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: 0 } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code }) }
fn hit(code: Text): Option<Link> / {Db} { Table.get(links, code) }
fn get(code: Text): Option<Link> / {Db} { Table.get(links, code) }
fn all(): List<Link> / {Db} { Table.rows(links) }
"#;
    for db in databases() {
        let mut e = Env::new(db, &format!("{V1}{SAME}"));
        e.edit(v2, "Link", "LinkV1");
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.call(1, "hit", &["a"]);
        // as an earlier build leaves it: no note of the versions it served
        e.fx.peek().inspect("DELETE FROM _shadow_versions").unwrap();
        assert_eq!(counts(&e.serve_in(2, &[1])), [(1, 1, 0)]);
        e.serve_in(1, &[2]);
        assert_eq!(e.get(1, "a"), r#"hits 1, url "https://a""#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_with_no_way_back_keeps_nothing() {
    let one_way = format!("{V2}{SAME}").replace(" down linkToV1", "").replace("fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }\n", "");
    for db in databases() {
        let mut e = Env::new(db, &format!("{V1}{SAME}"));
        e.edit(&one_way, "Link", "LinkV1");
        e.serve(1);
        e.call(1, "add", &["a"]);
        assert_eq!(counts(&e.serve(2)), [(1, 0, 0)]);
        assert_eq!(e.kept(), 0);
        let entries = IndexMap::from([("get".to_string(), e.versions[0]["get"].clone())]);
        let err = e.fx.tables.prepare(&entries, "v1", &["v2".into()], &[]).unwrap_err();
        assert!(err.text.contains("no migration leads from it"), "{}", err.text);
        assert_eq!(rows(&mut e.fx.peek(), "SELECT title FROM links"), [[txt("")]]);
    }
}

/// Leave the table `jobs` as an earlier build would, and restart: it kept constructors as JSON.
fn earlier_build(e: &mut Env) {
    let mut db = e.fx.peek();
    for c in ["state", "was"] {
        let sql = if e.fx.engine() == "postgres" {
            format!("ALTER TABLE jobs ALTER COLUMN {c} TYPE JSONB USING to_jsonb({c})")
        } else {
            format!("UPDATE jobs SET {c} = json_quote({c}) WHERE {c} IS NOT NULL")
        };
        db.inspect(&sql).unwrap();
    }
    db.inspect(r#"UPDATE _shadow_tables SET layout = replace(layout, '"kind":"name"', '"kind":"json"')"#).unwrap();
    e.fx.tables = Arc::new(SqlTables::open(e.fx.open(), e.fx.defs.clone(), "prod", None).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_that_an_earlier_build_wrote_gets_the_columns_of_this_one() {
    let same = r#"
type State = Waiting | Open | Done
fn finish(k: Text): Option<Job> / {Db} {
  Table.update(jobs, k, fn(j: Option<Job>) => Option.map(j, fn(x: Job) => Job { ..x, state: Done, was: Some(x.state) }))
}
fn get(k: Text): Text / {Db} { Json.encode(Table.get(jobs, k)) }
fn done(): Int / {Db} {
  Table.queryCount(jobs, Option.withDefault(Json.parse("{\"cond\": {\"op\": \"in\", \"path\": [\"state\"], \"values\": [\"Done\"]}}"), Json.from(0)))
}
fn lastWas(): Text / {Db} {
  let ranks = "[{\"value\": null, \"rank\": 0}, {\"value\": \"Waiting\", \"rank\": 1}, {\"value\": \"Open\", \"rank\": 2}, {\"value\": \"Done\", \"rank\": 3}]";
  let plan = "{\"order\": [{\"path\": [\"was\"], \"desc\": true, \"ranks\": " ++ ranks ++ "}], \"limit\": 2}";
  Json.encode(List.map(Table.query(jobs, Option.withDefault(Json.parse(plan), Json.from(0))), fn(r) => r.value.was))
}
"#;
    let v1 = r#"
type Job = { by: Text, state: State, was: Option<State> }
table jobs: Table<Text, Job>
fn add(k: Text): Unit / {Db} { Table.put(jobs, k, Job { by: "me", state: Open, was: None }) }
"#;
    let v2 = r#"
type Job = { by: Text, state: State, was: Option<State>, note: Text }
fn fromV1(j: JobV1): Job { Job { by: j.by, state: j.state, was: j.was, note: "" } }
fn toV1(j: Job): JobV1 { JobV1 { by: j.by, state: j.state, was: j.was } }
table jobs: Table<Text, Job> { from JobV1 up fromV1 down toV1 }
fn add(k: Text): Unit / {Db} { Table.put(jobs, k, Job { by: "me", state: Open, was: None, note: "of " ++ k }) }
"#;
    for db in databases() {
        let mut e = Env::new(db, &format!("{v1}{same}"));
        e.edit(&format!("{v2}{same}"), "Job", "JobV1");
        e.serve(2);
        for k in ["a", "b", "c"] {
            e.call(2, "add", &[k]);
        }
        e.call(2, "finish", &["b"]);
        e.serve(1);
        assert_eq!(e.kept(), 3);
        earlier_build(&mut e);

        let get = |e: &Env, v: usize, k: &str| e.call(v, "get", &[k]).as_str().unwrap().to_string();
        let queries = |e: &Env| (e.call(1, "done", &[]).as_int().unwrap(), e.call(1, "lastWas", &[]).as_str().unwrap().to_string());
        // Until a server prepares it, code finds what it looks for and writes as the table is.
        assert_eq!(get(&e, 1, "b"), r#"{"by":"me","state":"Done","was":"Open"}"#);
        assert_eq!(queries(&e), (1, r#"["Open",null]"#.to_string()));
        e.call(1, "finish", &["c"]);
        let held = "SELECT CAST(state AS TEXT) AS state, CAST(was AS TEXT) AS was FROM jobs ORDER BY key";
        let json = [txt("\"Open\""), txt("\"Done\"")];
        assert_eq!(rows(&mut e.fx.peek(), held), [[json[0].clone(), SqlValue::Null], [json[1].clone(), json[0].clone()], [json[1].clone(), json[0].clone()]]);

        let steps = e.serve(1);
        assert_eq!(steps.iter().map(|s| (s.action, s.rows, s.kept, s.restored)).collect::<Vec<_>>(), [("rewritten", Some(3), 0, 0)]);
        assert_eq!(rows(&mut e.fx.peek(), held), [[txt("Open"), SqlValue::Null], [txt("Done"), txt("Open")], [txt("Done"), txt("Open")]]);
        assert_eq!(get(&e, 1, "a"), r#"{"by":"me","state":"Open","was":null}"#);
        assert_eq!(queries(&e), (2, r#"["Open","Open"]"#.to_string()));
        assert_eq!(e.fx.tables.history(1).unwrap()[0].action, "rewritten");

        // What it kept for the way back is still there, also when both happen at once.
        assert_eq!(counts(&e.serve(2)), [(3, 0, 3)]);
        assert_eq!(get(&e, 2, "a"), r#"{"by":"me","note":"of a","state":"Open","was":null}"#);
        e.serve(1);
        earlier_build(&mut e);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 3)]);
        assert_eq!(get(&e, 2, "c"), r#"{"by":"me","note":"of c","state":"Done","was":"Open"}"#);
        assert_eq!(rows(&mut e.fx.peek(), held)[2], [txt("Done"), txt("Open")]);
    }
}

/// The version after [`V1`] with an optional title, which needs no migration written.
const NOTED: &str = r#"
type Link = { url: Text, hits: Int, title: Option<Text> }
table links: Table<Text, Link>
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0, title: None }) }
fn name(code: Text, title: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, title: Some(title) }))
}
fn title(code: Text): Text / {Db} { Option.withDefault(Option.andThen(Table.get(links, code), fn(l: Link) => l.title), "none") }
"#;

const NOTED_TWICE: &str = r#"
type Link = { url: Text, hits: Int, title: Option<Text>, by: Option<Text> }
table links: Table<Text, Link>
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0, title: None, by: None }) }
fn name(code: Text, title: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, title: Some(title) }))
}
fn title(code: Text): Text / {Db} { Option.withDefault(Option.andThen(Table.get(links, code), fn(l: Link) => l.title), "none") }
"#;

fn show_text(v: &Value) -> String {
    let Value::Text(t) = v else { panic!("not a text") };
    t.to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_optional_field_needs_no_migration() {
    for db in databases() {
        let mut e = Env::new(db, &format!("{V1}{SAME}"));
        for src in [NOTED, NOTED_TWICE] {
            edit(&e.fx.defs, &format!("{src}{SAME}"), vec![]);
            e.versions.push(ns(&e.fx.defs));
        }
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.call(1, "add", &["b"]);
        assert_eq!(counts(&e.serve(2)), [(2, 0, 0)]);
        assert_eq!(show_text(&e.call(2, "title", &["a"])), "none");
        e.call(2, "name", &["a", "Title a"]);
        // Code that still runs on the first version reads and writes the same rows.
        assert_eq!(e.get(1, "a"), r#"hits 0, url "https://a""#);
        e.call(1, "hit", &["a"]);
        assert_eq!(show_text(&e.call(2, "title", &["a"])), "Title a");

        // Back, and on to a third version made from the second: the title comes back.
        assert_eq!(counts(&e.serve(1)), [(2, 1, 0)]);
        assert_eq!(e.get(1, "a"), r#"hits 1, url "https://a""#);
        assert_eq!(counts(&e.serve(3)), [(2, 0, 1), (2, 0, 0)]);
        assert_eq!(show_text(&e.call(3, "title", &["a"])), "Title a");
    }
}

/// [`V1`] with a label, which needs no migration either: the rows are the same.
const LABELLED: &str = r#"
type Link = { url: Text @Personal, hits: Int }
table links: Table<Text, Link>
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0 }) }
"#;

/// The version after [`LABELLED`], with other labels and a new optional field at once.
const LABELLED_NOTED: &str = r#"
type Link = { url: Text, hits: Int @Personal, title: Option<Text> @Secret }
table links: Table<Text, Link>
fn add(code: Text): Bool / {Db} { Table.insert(links, code, Link { url: "https://" ++ code, hits: 0, title: None }) }
fn name(code: Text, title: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { ..x, title: Some(title) }))
}
fn title(code: Text): Text @Secret / {Db} { Option.withDefault(Option.andThen(Table.get(links, code), fn(l: Link) => l.title), "none") }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn other_labels_need_no_migration_and_move_no_row() {
    for db in databases() {
        // Which table it is, to the database: another one after the rows were copied.
        let which = match db.1 {
            Some(_) => "SELECT CAST(rootpage AS TEXT) AS n FROM sqlite_master WHERE name = 'links'",
            None => "SELECT CAST(CAST('links' AS regclass) AS oid) || '' AS n",
        };
        let mut e = Env::new(db, &format!("{V1}{SAME}"));
        for src in [LABELLED, LABELLED_NOTED] {
            edit(&e.fx.defs, &format!("{src}{SAME}"), vec![]);
            e.versions.push(ns(&e.fx.defs));
        }
        e.serve(1);
        e.call(1, "add", &["a"]);
        e.call(1, "add", &["b"]);
        let at_first = rows(&mut e.fx.peek(), which);
        for v in [2, 1, 2] {
            assert_eq!(counts(&e.serve(v)), [(2, 0, 0)]);
            assert_eq!(rows(&mut e.fx.peek(), which), at_first);
            // Code on either version reads and writes them.
            e.call(1, "hit", &["a"]);
            e.call(2, "hit", &["a"]);
        }
        assert_eq!(e.get(2, "a"), r#"hits 6, url "https://a""#);

        // From the last version the way back to the first passes the second, and what the
        // new field holds comes back.
        assert_eq!(counts(&e.serve(3)), [(2, 0, 0)]);
        assert_ne!(rows(&mut e.fx.peek(), which), at_first);
        e.call(3, "name", &["a", "Title a"]);
        assert_eq!(e.serve(1).iter().map(|s| s.kept).sum::<usize>(), 1);
        assert_eq!(e.get(1, "a"), r#"hits 6, url "https://a""#);
        assert_eq!(e.serve(2).len(), 1);
        assert_eq!(e.serve(3).iter().map(|s| s.restored).sum::<usize>(), 1);
        assert_eq!(show_text(&e.call(3, "title", &["a"])), "Title a");
    }
}

/// An app with jobs of this type and these states, in versions that say themselves what is new.
fn jobs(state: &str, fields: &str, given: &str) -> String {
    format!(
        r#"
type State = {state}
type Note = {{ text: Text }}
type Job = {{ hits: Int, state: State{fields} }}
table jobs: Table<Text, Job>
fn add(k: Text): Unit / {{Db}} {{ Table.put(jobs, k, Job {{ hits: 0, state: Open{given} }}) }}
fn change(k: Text, f: fn(Job) -> Job): Option<Job> / {{Db}} {{ Table.update(jobs, k, fn(j: Option<Job>) => Option.map(j, f)) }}
fn hit(k: Text): Option<Job> / {{Db}} {{ change(k, fn(j) => Job {{ ..j, hits: j.hits + 1 }}) }}
fn finish(k: Text): Option<Job> / {{Db}} {{ change(k, fn(j) => Job {{ ..j, state: Done }}) }}
fn get(k: Text): Text / {{Db}} {{ Json.encode(Table.get(jobs, k)) }}
"#
    )
}

impl Env {
    fn jobs(db: (String, Option<tempfile::TempDir>), versions: &[String]) -> Env {
        let mut e = Env::new(db, &versions[0]);
        for src in &versions[1..] {
            edit(&e.fx.defs, src, vec![]);
            e.versions.push(ns(&e.fx.defs));
        }
        e.serve(1);
        for k in ["a", "b", "c"] {
            e.call(1, "add", &[k]);
        }
        e
    }

    fn job(&self, v: usize, k: &str) -> String {
        words(&self.call(v, "get", &[k])).to_string()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_field_with_a_default_needs_no_migration() {
    let first = jobs("Open | Done", "", "");
    let fields = r#", #[default(1)] weight: Int, #[default([Note { text: "new" }])] notes: List<Note>, #[default(Some("-"))] by: Option<Text>"#;
    let second = jobs("Open | Done", fields, r#", weight: 7, notes: [], by: None"#)
        + r#"fn weigh(k: Text): Option<Job> / {Db} { change(k, fn(j) => Job { ..j, weight: 5, by: None }) }"#;
    for db in databases() {
        let e = Env::jobs(db, &[first.clone(), second.clone()]);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 0)]);
        assert_eq!(e.job(2, "a"), r#"{"by":"-","hits":0,"notes":[{"text":"new"}],"state":"Open","weight":1}"#);
        e.call(2, "weigh", &["b"]);
        e.call(2, "add", &["d"]);
        // Code that still runs on the first version reads and writes the same rows.
        e.call(1, "hit", &["b"]);
        e.call(1, "add", &["e"]);
        assert_eq!(e.job(2, "b"), r#"{"by":null,"hits":1,"notes":[{"text":"new"}],"state":"Open","weight":5}"#);
        assert_eq!(e.job(2, "e"), e.job(2, "a"), "a row of the first version's code");

        // Back: what is still the default needs no keeping.
        assert_eq!(counts(&e.serve(1)), [(5, 2, 0)]);
        assert_eq!(e.job(1, "b"), r#"{"hits":1,"state":"Open"}"#);
        e.call(1, "finish", &["b"]);
        assert_eq!(counts(&e.serve(2)), [(5, 0, 2)]);
        assert_eq!(e.job(2, "b"), r#"{"by":null,"hits":1,"notes":[{"text":"new"}],"state":"Done","weight":5}"#);
        assert_eq!(e.job(2, "d"), r#"{"by":null,"hits":0,"notes":[],"state":"Open","weight":7}"#);
        assert_eq!(e.kept(), 0);
    }
}

/// Which table `jobs` is, to the database: another one after its rows were copied.
fn which(e: &Env) -> Vec<Vec<SqlValue>> {
    rows(
        &mut e.fx.peek(),
        match e.fx.engine() {
            "postgres" => "SELECT CAST(CAST('jobs' AS regclass) AS oid) || '' AS n",
            _ => "SELECT CAST(rootpage AS TEXT) AS n FROM sqlite_master WHERE name = 'jobs'",
        },
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_constructor_needs_no_migration() {
    let late = r#"fn late(k: Text): Option<Job> / {Db} { change(k, fn(j) => Job { ..j, state: Late }) }"#;
    let versions = [
        jobs("Open | Done", "", ""),
        jobs(r#"Open | #[was("Open")] Late | Done"#, "", "") + late,
        // `Late` is gone again, and `Done` has another name.
        jobs(r#"#[was("Late")] Open | #[was("Done")] Closed"#, "", "").replace("state: Done", "state: Closed")
            + "fn late(k: Text): Option<Job> / {Db} { hit(k) }",
    ];
    for db in databases() {
        let e = Env::jobs(db, &versions);
        let at_first = which(&e);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 0)]);
        assert_eq!(which(&e), at_first, "no row changes, so they stay where they are");
        e.call(2, "late", &["a"]);
        e.call(2, "late", &["b"]);
        // To the code of the first version it is what its type says, and stays what it is.
        assert_eq!(e.job(1, "a"), r#"{"hits":0,"state":"Open"}"#);
        e.call(1, "hit", &["a"]);
        assert_eq!(e.job(2, "a"), r#"{"hits":1,"state":"Late"}"#);

        assert_eq!(counts(&e.serve(1)), [(3, 2, 0)]);
        assert_eq!(e.job(1, "a"), r#"{"hits":1,"state":"Open"}"#);
        e.call(1, "finish", &["b"]);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 1)]);
        assert_eq!(e.job(2, "a"), r#"{"hits":1,"state":"Late"}"#);
        assert_eq!(e.job(2, "b"), r#"{"hits":0,"state":"Done"}"#, "changed since");

        assert_eq!(counts(&e.serve(3)), [(3, 1, 0)]);
        assert_eq!((e.job(3, "a"), e.job(3, "b")), (r#"{"hits":1,"state":"Open"}"#.into(), r#"{"hits":0,"state":"Closed"}"#.into()));
        e.call(3, "finish", &["c"]);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 1)]);
        assert_eq!(e.job(2, "a"), r#"{"hits":1,"state":"Late"}"#);
        assert_eq!(e.job(2, "c"), r#"{"hits":0,"state":"Done"}"#);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_new_constructor_takes_is_kept_for_it() {
    // A column of names becomes one of JSON.
    let versions = [
        jobs("Open | Done", "", ""),
        jobs(r#"Open | #[was("Open")] Blocked(Note) | Done"#, "", "")
            + r#"fn block(k: Text): Option<Job> / {Db} { change(k, fn(j) => Job { ..j, state: Blocked(Note { text: k }) }) }"#,
    ];
    for db in databases() {
        let e = Env::jobs(db, &versions);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 0)]);
        e.call(2, "block", &["a"]);
        let blocked = r#"{"hits":0,"state":{"tag":"Blocked","values":[{"text":"a"}]}}"#;
        assert_eq!(e.job(2, "a"), blocked);
        assert_eq!(counts(&e.serve(1)), [(3, 1, 0)]);
        assert_eq!(e.job(1, "a"), r#"{"hits":0,"state":"Open"}"#);
        assert_eq!(counts(&e.serve(2)), [(3, 0, 1)]);
        assert_eq!(e.job(2, "a"), blocked);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_constructor_that_says_nothing_stops_the_way_back_of_its_rows_only() {
    let late = r#"fn late(k: Text): Option<Job> / {Db} { change(k, fn(j) => Job { ..j, state: Late }) }"#;
    let versions = [jobs("Open | Done", "", ""), jobs("Open | Late | Done", "", "") + late];
    for db in databases() {
        let e = Env::jobs(db, &versions);
        for v in [2, 1, 2] {
            assert_eq!(counts(&e.serve(v)), [(3, 0, 0)]);
        }
        e.call(2, "late", &["b"]);
        assert_eq!(e.job(1, "a"), r#"{"hits":0,"state":"Open"}"#);
        let entries: IndexMap<String, String> = e.versions[0].iter().map(|(n, h)| (n.clone(), h.clone())).collect();
        let failed = e.fx.tables.prepare(&entries, "v1", &["v2".into()], &[]).unwrap_err();
        let why = "a row has `Late`, and the version that it goes to has nothing for that";
        assert_eq!(failed.message(), format!("table jobs: migrating the row with key \"b\" failed: {why}"));
        assert_eq!(shadow_db::told(&failed), Some(format!("table jobs: {why}")), "without its key");
        assert_eq!(e.job(2, "b"), r#"{"hits":0,"state":"Late"}"#);
        e.call(2, "finish", &["b"]);
        assert_eq!(counts(&e.serve(1)), [(3, 0, 0)]);
    }
}
