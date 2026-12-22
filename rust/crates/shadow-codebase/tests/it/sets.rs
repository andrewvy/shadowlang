//! Sets of tables: `tables Store { .. }` declares them, `tables acct: Store` makes them.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::{Def, TableDef};
use shadow_store::MemoryStore;
use std::sync::Arc;

const STORE: &str = r#"
type User = { email: Text }
type Session = { user: Text }
tables Store {
  users: Table<Text, User>,
  sessions: Table<Text, Session>
}
fn signUp<e>(s: Store<{e}>, email: Text): Unit / {e} { Table.put(s.users, email, User { email: email }) }
fn sessions<e>(s: Store<{e}>): Int / {e} { Table.count(s.sessions) }
"#;

const MADE: &str = "tables acct: Store";

async fn codebase(src: &[&str]) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for s in src {
        edit(&mut cb, s).await.unwrap_or_else(|e| panic!("{s}\n{e}"));
    }
    cb
}

fn request() -> EditRequest {
    EditRequest { author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

async fn send(cb: &mut Codebase, req: EditRequest) -> Result<bool, String> {
    let r = cb.edit("main", &req).await.map_err(|e| e.to_json().to_string())?;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    Ok(r.noop)
}

/// Save `src`: whether it changed nothing, or the error as JSON.
async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    send(cb, EditRequest { source: Some(src.into()), ..request() }).await
}

async fn refused(cb: &mut Codebase, req: EditRequest, says: &[&str]) {
    let shown = format!("{:?}", req.source);
    let e = match send(cb, req).await {
        Ok(_) => panic!("expected this to be refused: {shown}"),
        Err(e) => e,
    };
    for part in says {
        assert!(e.contains(part), "{shown}\nwants {part}\ngot {e}");
    }
}

fn src(s: &str) -> EditRequest {
    EditRequest { source: Some(s.into()), ..request() }
}

async fn ns(cb: &mut Codebase) -> shadow_codebase::NsMap {
    let h = cb.ns_hash_of("main").await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn view(cb: &mut Codebase, name: &str) -> String {
    let ns = ns(cb).await;
    cb.view(&ns, name).await.unwrap()
}

async fn names(cb: &mut Codebase) -> Vec<String> {
    let mut v: Vec<String> = ns(cb).await.keys().cloned().collect();
    v.sort();
    v
}

async fn table(cb: &mut Codebase, name: &str) -> TableDef {
    let ns = ns(cb).await;
    match &*cb.get_def(&ns[name]).await.unwrap() {
        Def::Table(t) => t.clone(),
        d => panic!("{name} is no table: {d:?}"),
    }
}

#[tokio::test]
async fn a_set_is_made_of_ordinary_tables() {
    for srcs in [vec![STORE, MADE], vec![&*format!("{STORE}\n{MADE}")]] {
        let mut cb = codebase(&srcs).await;
        let t = table(&mut cb, "acct.users").await;
        assert_eq!((t.name.as_str(), t.of.unwrap().field.as_str()), ("acct.users", "users"));
        // The record of them is named like the set, and performs the effect of the whole set.
        edit(&mut cb, "fn join(email: Text): Unit / {Db<acct.*>} { signUp(acct, email) }").await.unwrap();
        // A table on its own is as narrow as any other, and the set's effect covers it.
        edit(&mut cb, "fn one(): Int / {Db<acct.users>} { Table.count(acct.users) }\nfn two(): Int / {Db<acct.*>} { one() + sessions(acct) }").await.unwrap();
        edit(&mut cb, "fn all(): Int / {Db} { two() }\ntest counts { all() == 0 }").await.unwrap();
        for s in [
            ("fn less(): Int / {Db<acct.users>} { sessions(acct) }", "Db<acct.*>"),
            ("table links: Table<Text, User>\nfn other(): Int / {Db<acct.*>} { Table.count(links) }", "Db<links>"),
        ] {
            refused(&mut cb, src(s.0), &["S0401", s.1]).await;
        }
        assert_eq!(view(&mut cb, "acct").await, "tables acct: Store");
        assert_eq!(view(&mut cb, "Store").await, "tables Store {\n  sessions: Table<Text, Session>,\n  users: Table<Text, User>\n}");
        assert!(view(&mut cb, "two").await.contains("sessions(acct)"));
        // What is printed reads back as what is stored.
        let again = [view(&mut cb, "Store").await, view(&mut cb, "acct").await, view(&mut cb, "two").await].join("\n");
        assert!(edit(&mut cb, &again).await.unwrap(), "{again}");
    }
}

#[tokio::test]
async fn migrations_come_with_the_declaration() {
    let mut cb = codebase(&[STORE, MADE, "fn join(email: Text): Unit / {Db<acct.*>} { signUp(acct, email) }"]).await;
    let old = table(&mut cb, "acct.users").await;
    let v2 = r#"
type UserV1 = { email: Text }
type User = { email: Text, name: Text }
fn up(u: UserV1): User { User { email: u.email, name: "" } }
fn down(u: User): UserV1 { UserV1 { email: u.email } }
tables Store {
  users: Table<Text, User> { from UserV1 up up down down },
  sessions: Table<Text, Session>,
  invites: Table<Text, Text>
}
fn signUp<e>(s: Store<{e}>, email: Text): Unit / {e} { Table.put(s.users, email, User { email: email, name: "" }) }
"#;
    edit(&mut cb, v2).await.unwrap();
    let new = table(&mut cb, "acct.users").await;
    assert_eq!(new.name, old.name);
    assert_ne!(new.row, old.row);
    let from = new.from.unwrap();
    assert_eq!((from.len(), &from[0].to), (1, &new.row));
    table(&mut cb, "acct.invites").await;
    assert!(view(&mut cb, "Store").await.contains("users: Table<Text, User> {\n    from UserV1 up up down down\n  }"));
    // A table that the declaration gives up goes from the set too.
    edit(&mut cb, "tables Store { users: Table<Text, User> }\nfn sessions<e>(s: Store<{e}>): Int / {e} { Table.count(s.users) }").await.unwrap();
    let left: Vec<String> = names(&mut cb).await.into_iter().filter(|n| n.starts_with("acct") || n.starts_with("Store")).collect();
    assert_eq!(left, ["Store", "Store.users", "acct", "acct.users"]);
}

#[tokio::test]
async fn a_set_moves_as_one() {
    let mut cb = codebase(&[STORE, MADE, "fn join(email: Text): Unit / {Db<acct.*>} { signUp(acct, email) }"]).await;
    send(&mut cb, EditRequest { renames: vec![("acct".into(), "people".into())], ..request() }).await.unwrap();
    assert_eq!(view(&mut cb, "join").await, "fn join(email: Text): Unit / {Db<people.*>} {\n  signUp(people, email)\n}");
    assert_eq!(table(&mut cb, "people.users").await.name, "acct.users");
    // Another set of that name is one of its own.
    edit(&mut cb, "tables acct: Store\nfn second(): Int / {Db<acct.*>} { sessions(acct) }").await.unwrap();
    assert_eq!(table(&mut cb, "acct.users").await.name, "acct~2.users");
    refused(&mut cb, src("fn third(): Int / {Db<acct.*>} { sessions(people) }"), &["S0401", "Db<people.*>"]).await;

    refused(&mut cb, EditRequest { renames: vec![("people.users".into(), "users".into())], ..request() }, &["S0918", "on its own"]).await;
    refused(&mut cb, EditRequest { deletes: vec!["people.users".into()], ..request() }, &["S0918", "on its own"]).await;
    refused(&mut cb, EditRequest { deletes: vec!["people".into()], ..request() }, &["join uses"]).await;
    send(&mut cb, EditRequest { deletes: vec!["people".into(), "join".into()], ..request() }).await.unwrap();
    assert!(!names(&mut cb).await.iter().any(|n| n.starts_with("people")));
}

#[tokio::test]
async fn nothing_else_becomes_part_of_a_set() {
    let mut cb = codebase(&[STORE, MADE, "table links: Table<Text, Text>\nfn taken.users(): Int { 1 }"]).await;
    for (s, says) in [
        ("table acct.users: Table<Text, User>", &["S0918", "can't be written on its own"][..]),
        ("table Store.users: Table<Text, User>", &["S0918", "tables Store"]),
        ("table acct.extra: Table<Text, User>", &["S0918", "Db<acct.*>"]),
        ("fn acct(): Int { 1 }", &["S0918", "shadow delete acct"]),
        ("type Store = { n: Int }", &["S0918"]),
        ("tables taken: Store", &["S0918", "taken.users"]),
        ("tables more: User", &["S0918", "did you mean `Store`"]),
        ("tables more: Stor", &["S0918", "did you mean `Store`"]),
        ("tables Empty {}", &["S0918", "no tables"]),
        ("tables Odd { a: Text }", &["S0302"]),
        ("tables Two { a: Table<Text, Text>, a: Table<Text, Text> }", &["S0918", "two tables"]),
        ("tables Fns { a: Table<Text, fn() -> Int> }", &["S0302", "function"]),
        // How to make a table is not a table.
        ("fn no(): Int / {Db} { Table.count(Store.users) }", &["S0201"]),
        ("fn no(): Int / {Db<Store.users>} { 1 }", &["S0405", "names no table"]),
        ("fn no(): Int / {Db<links.*>} { 1 }", &["S0405", "not a set of tables"]),
    ] {
        refused(&mut cb, src(s), says).await;
    }
}

#[tokio::test]
async fn an_impl_for_a_set_is_for_its_tables() {
    let mut cb = codebase(&[]).await;
    let base = "type Note = { text: Text }\ntables Store { a: Table<Text, Note>, b: Table<Text, Note> }\ntables acct: Store\ntable other: Table<Text, Note>\ntrait Size<s> { fn size(x: s): Int / {Db<acct.*>} }\nimpl Size<Table<Text, Note, {Db<acct.*>}>> { fn size(t: Table<Text, Note, {Db<acct.*>}>): Int / {Db<acct.*>} { Table.count(t) } }\nfn all(): Int / {Db<acct.*>} { Size.size(acct.a) + Size.size(acct.b) }";
    edit(&mut cb, base).await.unwrap();
    let e = edit(&mut cb, "fn no(): Int / {Db<acct.*>} { Size.size(other) }").await.unwrap_err();
    assert!(e.contains("S0321"), "{e}");
}

/// Labels are on the fields of the rows, where every table made from the declaration has them.
#[tokio::test]
async fn labels_belong_to_the_rows_of_a_set() {
    let mut cb = codebase(&[]).await;
    for ty in ["Table<Text, User> @Personal", "Table<Text, User @Personal>", "Table<Text @Secret, User>"] {
        let e = edit(&mut cb, &format!("type User = {{ email: Text }}\ntables Store {{ users: {ty} }}")).await.unwrap_err();
        assert!(e.contains("S0344"), "{ty}: {e}");
    }
    let base = "type User = { email: Text @Personal }\ntables Store { users: Table<Text, User> }\ntables acct: Store\nfn first<e>(s: Store<{e}>): Text @Personal / {e} { match Table.get(s.users, \"a\") { Some(u) => u.email, None => \"\" } }";
    edit(&mut cb, base).await.unwrap();
    let e = edit(&mut cb, "fn shown(): Text / {Db<acct.*>} { first(acct) }").await.unwrap_err();
    assert!(e.contains("Personal"), "{e}");
    let e = edit(&mut cb, "fn shown(): Text / {Db<acct.*>} { match Table.get(acct.users, \"a\") { Some(u) => u.email, None => \"\" } }").await.unwrap_err();
    assert!(e.contains("Personal"), "{e}");
}
