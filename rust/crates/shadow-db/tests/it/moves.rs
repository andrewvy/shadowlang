//! A migration writes rows many at a time: every value must read the same afterwards, whatever
//! it holds and however many rows there are.

use crate::sqlite::{databases, edit, ns, setup_on};
use indexmap::IndexMap;
use shadow_runtime::value::Value;

/// More rows than a migration reads at once, with text that SQL and arrays write specially.
const THINGS: &str = r#"
fn awkward(i: Int): Text {
  match i % 8 {
    0 => "",
    1 => "NULL",
    2 => "she said \"hi\"",
    3 => "back\\slash \\",
    4 => "{a,b}, 'c'",
    5 => "two\nlines",
    6 => "naïve 🙂",
    _ => "\\x00 $1 %s",
  }
}
fn note(i: Int): Option<Text> { if i % 3 == 0 { None } else { Some(awkward(i)) } }
fn fill(): Unit / {Db} { List.fold(List.range(0, 510), (), fn(acc, i) => Table.put(things, i, thing(i))) }
fn same(): Bool / {Db} { Table.rows(things) == List.map(List.range(0, 510), fn(i) => thing(i)) }
fn long(i: Int): Text { List.fold(List.range(0, 18), "\"" ++ Int.toText(i), fn(t, j) => t ++ t) }
fn big(): Unit / {Db} { List.fold(List.range(0, 6), (), fn(acc, i) => Table.put(things, 510 + i, Thing { ..thing(i), name: long(i) })) }
fn stillBig(): Bool / {Db} { List.map(List.range(0, 6), fn(i) => Option.map(Table.get(things, 510 + i), fn(t) => t.name)) == List.map(List.range(0, 6), fn(i) => Some(long(i))) }
"#;

const V1: &str = r#"
type Thing = { data: Bytes, n: Int, name: Text, note: Option<Text>, ok: Bool, tags: List<Text> }
table things: Table<Int, Thing>
fn thing(i: Int): Thing { Thing { data: Bytes.fromText(awkward(i)), n: 0 - i * 1000003, name: awkward(i + 2), note: note(i), ok: i % 2 == 0, tags: [awkward(i), awkward(i + 1)] } }
"#;

const V2: &str = r#"
type Thing = { data: Bytes, extra: Option<Text>, n: Int, name: Text, note: Option<Text>, ok: Bool, tags: List<Text> }
fn up(o: ThingV1): Thing { Thing { data: o.data, extra: o.note, n: o.n, name: o.name, note: o.note, ok: o.ok, tags: o.tags } }
fn down(t: Thing): ThingV1 { ThingV1 { data: t.data, n: t.n, name: t.name, note: t.note, ok: t.ok, tags: t.tags } }
table things: Table<Int, Thing> { from ThingV1 up up down down }
fn thing(i: Int): Thing { Thing { data: Bytes.fromText(awkward(i)), extra: note(i), n: 0 - i * 1000003, name: awkward(i + 2), note: note(i), ok: i % 2 == 0, tags: [awkward(i), awkward(i + 1)] } }
"#;

#[test]
fn rows_written_many_at_a_time_keep_every_value() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &format!("{V1}{THINGS}"), false);
        let v1 = ns(&fx.defs);
        edit(&fx.defs, "", vec![("Thing".into(), "ThingV1".into())]);
        edit(&fx.defs, &format!("{V2}{THINGS}"), vec![]);
        let v2 = ns(&fx.defs);
        let serve = |v: &shadow_codebase::NsMap, name: &str| {
            let entries: IndexMap<String, String> = v.iter().map(|(n, h)| (n.clone(), h.clone())).collect();
            let steps = fx.tables.prepare(&entries, name, &["v1".into(), "v2".into()], &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            steps.iter().map(|s| (s.action, s.rows, s.kept, s.restored)).collect::<Vec<_>>()
        };
        let yes = |h: &str| matches!(fx.call(h, vec![]), Value::Bool(true));
        serve(&v1, "v1");
        fx.call(&v1["fill"], vec![]);
        assert_eq!(serve(&v2, "v2"), [("migrated", Some(510), 0, 0)], "{}", fx.engine());
        assert!(yes(&v2["same"]), "{}", fx.engine());
        // Rows too big to go in one statement together.
        fx.call(&v2["big"], vec![]);
        assert_eq!(serve(&v1, "v1"), [("migrated", Some(516), 0, 0)], "{}", fx.engine());
        assert!(yes(&v1["stillBig"]), "{}", fx.engine());
    }
}
