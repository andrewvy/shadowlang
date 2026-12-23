//! Code that could only fail once it runs is refused when it is saved.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

const TYPES: &str = "type One = { a: Int }
type Hidden = { name: Text, run: List<Option<fn(Int) -> Int>> }
type Nest<a> = Leaf(a) | More(Nest<fn() -> a>)
type Page = { title: Text, body: Html<Never> }
table ones: Table<Int, One>
effect Ask { fn ask(): Int }
effect Quit { fn quit(): Never }";

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, TYPES).await.unwrap();
    cb
}

/// Save `src`: the error of an edit that fails to check, as JSON (message, label, notes, help).
async fn edit(cb: &mut Codebase, src: &str) -> Result<(), String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string())
}

/// Each source is refused, with an error that says all of this.
async fn all_refused(cases: &[(&str, &[&str])]) {
    let mut cb = codebase().await;
    for (src, says) in cases {
        let e = match edit(&mut cb, src).await {
            Ok(()) => panic!("expected this to be refused:\n{src}"),
            Err(e) => e,
        };
        for part in *says {
            assert!(e.contains(part), "{src}\nwants {part}\ngot {e}");
        }
    }
}

async fn all_fine(sources: &[&str]) {
    let mut cb = codebase().await;
    for src in sources {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
    }
}

#[tokio::test]
async fn a_match_on_a_record_needs_an_arm() {
    all_refused(&[("fn f(o: One): Int { match o { } }", &["S0306", "a match on `One` needs a `_` arm"])]).await;
    all_fine(&["fn f(o: One): Int { match o { x => x.a } }"]).await;
}

#[tokio::test]
async fn tables_and_field_paths_have_only_eq() {
    all_refused(&[
        ("fn f(): Text { Show.show(ones) }", &["S0321", "`Table` has no `Show`"]),
        ("fn f(): Int { Hash.hash([ones]) }", &["S0321", "`Table` has no `Hash`"]),
        ("fn f(a: Field<One, Int>): Ordering { Order.compare(a, .a) }", &["S0321", "`Field` has no `Order`"]),
        ("type At = { by: Field<One, Int> }\nfn f(j: Json): Result<At, HttpError> { Json.decode(j) }", &["S0321", "`Field` has no `Decode`"]),
    ])
    .await;
    all_fine(&["type At = { on: Table<Int, One>, by: Field<One, Int> }\nfn f(x: At, y: At): Bool { Eq.eq(x, y) }"]).await;
}

#[tokio::test]
async fn rows_hold_only_what_a_table_can() {
    all_refused(&[
        ("table t: Table<Int, Hidden>", &["rows are data, and Hidden holds a function, which cannot be stored"]),
        ("table t: Table<Int, Nest<Int>>", &["holds a function"]),
        ("table t: Table<Int, Page>", &["rows are data, and Page holds markup, which cannot be stored"]),
        ("type Held = Held(Table<Int, One>)\ntable t: Table<Int, Held>", &["holds a table"]),
        ("table t: Table<Int, List<Field<One, Int>>>", &["holds a field path"]),
        ("table t: Table<Int, Option<Derived<Text>>>", &["holds a recipe"]),
        ("type Seen = { req: Request }\ntable t: Table<Int, Seen>", &["holds a request"]),
        (
            "table t: Table<Int, Secret<Text>>",
            &["rows are data, and Secret<Text> holds a secret, which cannot be stored: keep the text that `Seal.seal` gives"],
        ),
        ("type Login = { name: Text, keys: List<Option<Secret<Text>>> }\ntable t: Table<Int, Login>", &["Login holds a secret"]),
        (
            "opaque type Key = { key: Secret<Text> } for keyOf\nfn keyOf(key: Secret<Text>): Key { Key { key: key } }\ntable t: Table<Int, Key>",
            &["Key holds a secret"],
        ),
    ])
    .await;
    all_fine(&["type Kept = { a: Bytes, b: Json, c: Option<List<One>>, d: Result<Int, Text>, e: Pair<Unit, Bool> }\ntable t: Table<Text, Kept>"]).await;
}

#[tokio::test]
async fn a_handler_of_db_only_passes_keys_rows_and_plans_on() {
    let read = |does: &str| {
        format!(
            "fn f(): Int / {{Db, Log}} {{ handle Table.count(ones) with Db {{ read(t, plan) => {{ let rows = Db.read(t, plan); {does}; resume(rows) }} }} }}"
        )
    };
    let write = |does: &str| {
        format!("fn f(): Unit / {{Db, Log}} {{ handle Table.put(ones, 1, One {{ a: 1 }}) with Db {{ write(cs) => {{ {does}; resume(Db.write(cs)) }} }} }}")
    };
    let note = "a handler of `Db` can hold a `DbValue` back or pass it on, but not look inside";
    let refused = [
        (read("List.map(rows, fn(r) => r.value.a)"), vec!["S0326", "`DbValue` is opaque", note]),
        (read("List.map(rows, fn(r) => Log.info(Json.encode(r.value)))"), vec!["S0321", note]),
        (read("List.map(rows, fn(r) => r.value == r.value)"), vec!["S0321", note]),
        (read("Log.info(Show.show(rows))"), vec!["S0321", "`DbKey`"]),
        (read("Log.info(Json.encode(plan))"), vec!["S0321", "`DbPlan`"]),
        (write("List.map(cs, fn(c) => match c.then { ThenPut(row) => Log.info(Show.show(row)), _ => () })"), vec!["S0321", note]),
        (write("List.map(cs, fn(c) => c.key == c.key)"), vec!["S0321", "`DbKey`"]),
        // None can be made, from JSON or as a row's type is.
        (write("Db.write(List.map(cs, fn(c) => DbChange { ..c, then: ThenPut(One { a: 2 }) }))"), vec!["S0302", "expected `DbValue`, found `One`"]),
        ("fn f(): List<DbRow> / {Db} { Db.read(Table.ref(ones), Json.from([1])) }".into(), vec!["S0302", "expected `DbPlan`, found `Json`"]),
        ("fn f(j: Json): Result<DbRow, HttpError> { Json.decode(j) }".into(), vec!["S0321", "`DbKey` is opaque"]),
        // Or kept for later.
        ("table t: Table<Int, DbRow>".into(), vec!["rows are data, and DbRow holds a value of type `DbKey`, which cannot be stored"]),
        ("fn work(r: DbRow): Unit { () }\nfn f(r: DbRow): Unit / {Jobs} { Jobs.enqueue(work, r) }".into(), vec!["S0406", "holds a value of type `DbKey`"]),
    ];
    let refused: Vec<(&str, &[&str])> = refused.iter().map(|(src, says)| (src.as_str(), says.as_slice())).collect();
    all_refused(&refused).await;
    let held = "fn f(): Int / {Db} {
  handle { Table.put(ones, 1, One { a: 1 }); Table.count(ones) } with Db(held: List<DbChange> = []) {
    read(t, plan) => { let rows = Db.read(t, plan); resume(List.filter(rows, fn(_r) => t == Table.ref(ones))) },
    write(cs) => resume(true, List.concat(held, List.map(cs, fn(c) => DbChange { ..c, expect: ExpectAny }))),
    return(n) => { Db.write(held); n },
  }
}";
    all_fine(&[held]).await;
}

#[tokio::test]
async fn a_rule_of_a_table_goes_by_its_keys_and_rows() {
    let unique = "fn unique<k, r, a: Eq + Column>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [] } }";
    let points = "fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: Json.from(Field.path(f)), tables: [Table.ref(t)] } }";
    let with = |src: &str| format!("{unique}\n{points}\ntype Two = {{ one: Int, name: Text, many: List<Int> }}\n{src}");
    let refused: Vec<(String, Vec<&str>)> = vec![
        (with("fn f(): TableRule<Int, Two> { unique(.nme) }"), vec!["`Two` has no field `nme`"]),
        (with("fn f(): TableRule<Int, Two> { unique(.many) }"), vec!["S0321", "Column"]),
        (with("fn f(): TableRule<Int, Two> { points(.name, ones) }"), vec!["S0302", "expected"]),
        // It is a rule of that table, and no row can hold it.
        (with("fn f(r: TableRule<Int, One>): TableRule<Int, Two> { r }"), vec!["S0302", "expected `TableRule<Int, Two>`"]),
        ("table t: Table<Int, TableRule<Int, One>>".into(), vec!["holds a value of type `TableRef`, which cannot be stored"]),
    ];
    let refused: Vec<(&str, &[&str])> = refused.iter().map(|(src, says)| (src.as_str(), says.as_slice())).collect();
    all_refused(&refused).await;
    all_fine(&[&with("fn f(): List<TableRule<Int, Two>> { [unique(.name), points(.one, ones)] }")]).await;
}

#[tokio::test]
async fn recipes_are_named_and_hold_only_data() {
    all_refused(&[
        (
            "fn work(h: Hidden): Int { 1 }\nfn f(h: Hidden): Derived<Int> { Derived.of(work, h) }",
            &["S0407", "a recipe's input must be plain data", "holds a function"],
        ),
        (
            "fn work(n: Int): Page { Page { title: \"\", body: <b>x</b> } }\nfn f(): Derived<Page> { Derived.of(work, 1) }",
            &["S0407", "a recipe's output must be plain data", "holds markup"],
        ),
        // What the input is made of can be known only later.
        (
            "fn work<a>(xs: List<a>): Int { 1 }\nfn f(g: fn(Int) -> Int): Int { let xs = []; let r = Derived.of(work, xs); List.length(List.append(xs, g)) }",
            &["S0407", "holds a function"],
        ),
        (
            "fn work<a: Show>(x: a): Text { Show.show(x) }\nfn f(): Derived<Text> { Derived.of(work, 1) }",
            &["S0407", "`Derived.of` needs a function without trait bounds", "any type with `Show`"],
        ),
        ("fn f(): Derived<Int> { let of = Derived.of; of(fn(n: Int) => n, 1) }", &["S0407", "`Derived.of` can only be called"]),
    ])
    .await;
    all_fine(&["type In = { src: Asset<Image>, also: List<Derived<Asset<Image>>>, raw: Bytes }\nfn work(i: In): Asset<Image> { i.src }\nfn f(i: In): Derived<Asset<Image>> { Derived.of(work, i) }"]).await;
}

#[tokio::test]
async fn islands_are_named_and_pure_and_start_with_data() {
    let app = "fn start(n: Int): Int { n }\nfn turn(n: Int, more: Int): Int { n + more }\nfn draw(n: Int): Html<Int> { <b on:click={1}>{n}</b> }\n";
    let with = |src: &str| format!("{app}{src}");
    let card = "opaque type Card = { digits: Text } for card.make, card.shown\nfn card.make(n: Text): Card { Card { digits: n } }\n";
    let refused: Vec<(String, Vec<&str>)> = vec![
        (
            with("fn f(by: Int): Html<Never> { Island.of(start, fn(n: Int, more: Int) => n + more * by, draw, 1) }"),
            vec!["S0409", "`Island.of` needs named functions", "goes in the input"],
        ),
        (with("fn f(view: fn(Int) -> Html<Int>): Html<Never> { Island.of(start, turn, view, 1) }"), vec!["S0409", "not a top-level function"]),
        (with("fn f(): Html<Never> { let of = Island.of; of(start, turn, draw, 1) }"), vec!["S0409", "`Island.of` can only be called"]),
        (
            with("fn any<a: ToText>(x: a): Int { Text.length(\"${x}\") }\nfn f(): Html<Never> { Island.of(any, turn, draw, 1) }"),
            vec!["S0409", "`Island.of` needs a function without trait bounds"],
        ),
        (
            with("fn from(g: fn(Int) -> Int): Int { g(1) }\nfn f(g: fn(Int) -> Int): Html<Never> { Island.of(from, turn, draw, g) }"),
            vec!["S0409", "an island's input must be plain data", "holds a function"],
        ),
        (
            with("fn from(b: Bytes): Int { Bytes.size(b) }\nfn f(b: Bytes): Html<Never> { Island.of(from, turn, draw, b) }"),
            vec!["S0409", "holds a value of type `Bytes`"],
        ),
        (with("fn from(s: Secret<Text>): Int { 1 }\nfn f(s: Secret<Text>): Html<Never> { Island.of(from, turn, draw, s) }"), vec!["S0409", "holds a secret"]),
        (
            with("fn now(n: Int): Int / {Clock} { Clock.now() }\nfn f(): Html<Never> / {Clock} { Island.of(now, turn, draw, 1) }"),
            vec!["S0403", "performs `Clock`"],
        ),
        (
            with("fn from<a>(x: a): Int { 1 }\nfn f<a>(x: a): Html<Never> { Island.of(from, turn, draw, x) }"),
            vec!["S0409", "there for every reader to see", "of any type"],
        ),
        (with("fn from<a>(x: a): Int { 1 }\nfn f<a>(x: a): Html<Never> { Island.of(from, turn, draw, [Some(x)]) }"), vec!["S0409", "of any type"]),
        (
            with(&format!("{card}fn from(c: Card): Int {{ 1 }}\nfn f(c: Card): Html<Never> {{ Island.of(from, turn, draw, c) }}")),
            vec!["S0409", "holds a `Card`, which is opaque"],
        ),
        (
            with(&format!(
                "{card}type Box<a> = {{ it: Option<a> }}\ntype Deck = {{ all: List<Box<Card>> }}\nfn from(d: Deck): Int {{ 1 }}\nfn f(d: Deck): Html<Never> {{ Island.of(from, turn, draw, d) }}"
            )),
            vec!["S0409", "holds a `Card`, which is opaque"],
        ),
    ];
    let refused: Vec<(&str, &[&str])> = refused.iter().map(|(src, says)| (src.as_str(), says.as_slice())).collect();
    all_refused(&refused).await;
    all_fine(&[&with("type In = { from: Option<Int>, all: List<Json>, by: Result<Text, Bool> }\nfn from(i: In): Int { Option.withDefault(i.from, 0) }\nfn f(i: In): Html<Never> { Island.of(from, turn, draw, i) }"),
        &with("type Box<a> = { it: Option<a> }\nfn from(b: Box<List<Int>>): Int { 1 }\nfn f(): Html<Never> { Island.of(from, turn, draw, Box { it: Some([1]) }) }"),
        // The type names the function with the call.
        &with(&format!("{card}fn from(c: Card): Int {{ 1 }}\nfn card.shown(c: Card): Html<Never> {{ Island.of(from, turn, draw, c) }}")),
    ]).await;
}

#[tokio::test]
async fn jobs_and_workflows_are_named_and_carry_only_data() {
    all_refused(&[
        ("fn work<a: Show>(x: a): Unit { () }\nfn f(): Unit / {Jobs} { Jobs.enqueue(work, 1) }", &["S0406", "`Jobs.enqueue` needs a function without trait bounds"]),
        ("fn work<a: Eq>(x: a): Unit / {Durable} { Durable.sleep(1) }\nfn f(): Text / {Workflows} { Workflows.start(work, 1) }", &["S0406", "`Workflows.start` needs a function without trait bounds", "a workflow is kept by"]),
        ("fn f(): Unit / {Jobs} { let later = Jobs.enqueue; later(fn(n: Int) => (), 1) }", &["S0406", "`Jobs.enqueue` can only be called"]),
        ("fn f(go: fn(fn(Int) -> Unit, Int) -> Text / {Workflows}): Text / {Workflows} { go(fn(n) => (), 1) }\nfn g(): Text / {Workflows} { f(Workflows.start) }", &["S0406", "`Workflows.start` can only be called"]),
        ("fn work(h: Html<Int>): Unit { () }\nfn f(h: Html<Int>): Unit / {Jobs} { Jobs.enqueueAt(5, work, h) }", &["S0406", "a job's argument must be plain data", "holds markup"]),
        ("fn f(s: Signal<Html<Int>>, h: Html<Int>): Bool / {Workflows} { Workflows.signal(\"wf\", s, h) }", &["S0406", "a signal's value must be plain data"]),
        // Secrets would be written down as they are.
        (
            "type Login = { key: Secret<Text> }\nfn work(l: Login): Unit { () }\nfn f(l: Login): Unit / {Jobs} { Jobs.enqueue(work, l) }",
            &["S0406", "a job's argument must be plain data", "this holds a secret", "the text that `Seal.seal` gives"],
        ),
        (
            "fn work<a>(x: a): Unit / {Durable} { Durable.sleep(1) }\nfn f(k: Secret<Text>): Text / {Workflows} { Workflows.start(work, Some(k)) }",
            &["S0406", "a workflow's argument must be plain data", "this holds a secret"],
        ),
        (
            "fn work(n: Int): Secret<Text> / {Durable, Random} { Durable.sleep(n); Signing.newKey() }\nfn f(): Text / {Random, Workflows} { Workflows.start(work, 1) }",
            &["S0406", "a workflow's result must be plain data", "what this gives holds a secret"],
        ),
        ("fn f(s: Signal<Secret<Text>>, k: Secret<Text>): Bool / {Workflows} { Workflows.signal(\"wf\", s, k) }", &["S0406", "a signal's value must be plain data", "this holds a secret"]),
    ])
    .await;
    all_fine(&[
        "fn work<a>(x: a): Unit { () }\nfn f(): Unit / {Jobs} { Jobs.enqueue(work, 1); Jobs.enqueue(work, ones) }",
        "fn send(n: Int): Unit { () }\nfn f(ns: List<Int>): List<Unit> / {Jobs} { List.map(ns, fn(n) => Jobs.enqueue(send, n)) }",
        "fn poll(n: Int): Never / {Durable} { Durable.sleep(n); poll(n) }\nfn f(): Text / {Workflows} { Workflows.start(poll, 1) }",
    ])
    .await;
}

#[tokio::test]
async fn a_task_branch_handles_what_has_an_answer() {
    all_refused(&[
        (
            "fn f(): Int { handle Task.both(fn() => Ask.ask(), fn() => 2).first with Ask { ask() => resume(40) } }",
            &["S0336", "a branch of `Task.both` performs `Ask` for a handler outside it", "this performs `Ask`", "handle `Ask` inside the branch"],
        ),
        // Whoever calls it would have to handle it outside the branch.
        ("fn f(xs: List<Int>, g: fn(Int) -> Int / {Ask}): List<Int> / {Ask} { Task.map(xs, g) }", &["S0336", "a branch of `Task.map` performs `Ask`"]),
        ("fn f(fs: List<fn() -> Int / {Ask}>): List<Int> / {Ask} { let all = Task.all; all(fs) }", &["S0336", "`Task.all`"]),
        ("fn f(): Option<Int> / {Durable, Clock} { Durable.sleep(5); Task.timeout(5, fn() => 1) }", &["S0336", "`Task.timeout` can't run in a workflow"]),
    ])
    .await;
    all_fine(&[
        "fn f(): Int { Task.both(fn() => handle Ask.ask() with Ask { ask() => resume(40) }, fn() => 2).first }",
        "fn f(): Int { handle { let xs = Task.all([fn() => Quit.quit()]); 0 } with Quit { quit() => 1 } }",
        "fn f(): Result<List<Int>, Text> { catch(fn() => Task.all([fn() => Fail.fail(\"no\")])) }",
        "fn f<e>(g: fn() -> Int / {e}): Int / {e} { Task.race([g, g]) }",
    ])
    .await;
}

#[tokio::test]
async fn keys_are_text_or_bytes_and_reasons_are_written() {
    all_refused(&[
        (
            "fn f(b: Bytes): Bytes / {Secrets} { Secrets.hmac(\"sha256\", Secret.wrap(1), b) }",
            &["S0302", "`Secrets.hmac` takes a key of text or bytes", "this is a `Secret<Int>`"],
        ),
        ("fn f<a>(k: Secret<a>, b: Bytes): Secret<Bytes> { Secrets.deriveHmac(\"sha256\", k, b, b) }", &["S0302", "this is a `Secret<a>`"]),
        ("fn f(s: Secret<Text>, why: Text): Text / {Declassify} { let open = declassify; open(s, why) }", &["S0327", "`declassify` can only be called"]),
        ("fn f(xs: List<Text>): List<Text> / {Declassify} { let g = asPublic; List.map(xs, fn(x) => g(x, x)) }", &["S0327", "`asPublic` can only be called"]),
    ])
    .await;
    all_fine(&[
        "fn f(k: Secret<Text>, b: Bytes): Bytes / {Secrets} { Secrets.hmac(\"sha256\", k, b) }",
        "fn f(k: Secret<Bytes>, b: Bytes): Bytes / {Secrets} { let sign = Secrets.hmac; sign(\"sha256\", k, b) }",
    ])
    .await;
}

#[tokio::test]
async fn an_unknown_name_may_be_a_librarys_that_is_not_there() {
    let add = "if it is from the library shadowlang/db, add that first: `shadow lib add shadowlang/db`";
    all_refused(&[
        ("fn f(): Int { db.count(1) }", &["S0201", "unknown name `db.count`", add]),
        ("fn f(q: db.Query<Int, One>): Int { 1 }", &["S0202", "unknown type `db.Query`", add]),
        ("use db.{from}\nfn f(): Int { from(1) }", &["S0911", "cannot import `db.from`", add]),
        // A name of the language is close too.
        ("fn f(k: Text): Option<Text> / {Db} { db.get(k) }", &["S0201", "`Db.get`", add]),
    ])
    .await;

    // `cache` is no library, and `db` has names of this codebase.
    let mut cb = codebase().await;
    edit(&mut cb, "fn db.open(): Int { 1 }").await.unwrap();
    for src in ["fn f(): Int { cache.lookup(1) }", "fn f(): Int { db.somethingElse(1) }"] {
        let e = edit(&mut cb, src).await.unwrap_err();
        assert!(e.contains("S0201") && !e.contains("lib add"), "{e}");
    }
}

#[tokio::test]
async fn an_unknown_type_is_unknown_with_type_arguments_too() {
    all_refused(&[
        ("fn f(xs: Lis<Int>): Int { 1 }", &["S0202", "unknown type `Lis`", "a type with a similar name exists: `List`"]),
        ("fn f(x: Nothing<Text, Int>): Int { 1 }", &["S0202", "unknown type `Nothing`", "`type Nothing<a, b> = { field: Text }`"]),
        ("fn f(x: Int<Int>): Int { 1 }", &["S0302", "`Int` takes 0 type arguments, found 1"]),
        ("fn f(x: One<Int>): Int { 1 }", &["S0302", "`One` takes 0 type arguments, found 1"]),
    ])
    .await;
}
