//! What a request's page asks about where it is in conflict with its target, and what becomes of the
//! answers.

use crate::requests::{approve, edit, fresh, opening, person, root, say};
use serde_json::{Value, json};
use shadow_codebase::{Answer, Codebase, EditRequest, Say};
use shadow_deploy::conflicts::{Asked, MAX_ASKED, Question, asked};
use shadow_deploy::requests::{self, Request, View};
use shadow_deploy::{NS_MERGE, Trust};

const MOST: usize = 1_000_000;

/// main has `base`, a branch changes it to `ours`, and offers that. Then main has `theirs`.
async fn offered(base: &str, ours: &str, theirs: &str) -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, "main", base, "Base", "human:ada").await;
    cb.fork("main", "branch").await.unwrap();
    edit(&mut cb, "branch", ours, "Ours", "agent:claude").await;
    requests::open(&mut cb, &opening("branch", "Ours"), "agent:claude", None).await.unwrap();
    edit(&mut cb, "main", theirs, "Theirs", "human:bo").await;
    cb
}

async fn view(cb: &mut Codebase) -> View {
    requests::view(cb, None, 1).await.unwrap()
}

async fn questions(cb: &mut Codebase) -> Asked {
    let v = view(cb).await;
    asked(cb, &v, MOST).await.unwrap()
}

/// The code of a question as a page has it: "=" before what is settled, and before what a side did
/// its number.
fn page(q: &Question) -> String {
    let stretch = |mark: &str, s: &Value| match s["folded"].as_bool().unwrap() {
        true => format!("{mark} ({} lines)\n", s["lines"].as_array().unwrap().len() as u64 + s["more"].as_u64().unwrap()),
        false => s["lines"].as_array().unwrap().iter().map(|l| format!("{mark}{} {}{}\n", l["op"].as_str().unwrap(), at(l), text(l))).collect(),
    };
    let mut out = String::new();
    for part in json!(q.code).as_array().unwrap() {
        match part["ways"].as_array() {
            None => out += &stretch("=", part),
            Some(ways) => {
                for (i, way) in ways.iter().enumerate() {
                    out.extend(way["code"].as_array().unwrap().iter().map(|s| stretch(&i.to_string(), s)));
                }
            }
        }
    }
    out
}

fn text(line: &Value) -> String {
    line["s"].as_array().unwrap().iter().map(|b| b["t"].as_str().unwrap()).collect()
}

/// The number of a line, where a page can say it.
fn at(line: &Value) -> String {
    [&line["b"], &line["a"]].into_iter().find_map(Value::as_u64).map(|n| format!("{n}: ")).unwrap_or_default()
}

fn answer(q: &Question, says: Vec<Say>) -> Answer {
    Answer { name: q.name.clone(), seen: q.seen.clone(), says }
}

/// A function of twenty lines that calls `one`, with these in its third and in its sixteenth.
fn long(third: &str, sixteenth: &str) -> String {
    let line = |i: usize| match i {
        3 => format!("  let x3 = {third};\n"),
        16 => format!("  let x16 = {sixteenth};\n"),
        _ => format!("  let x{i} = n + {i};\n"),
    };
    format!("fn one(): Int {{ 1 }}\nfn long(n: Int): Int {{\n{}  x3 + x16\n}}\n", (2..=20).map(line).collect::<String>())
}

#[tokio::test]
async fn a_page_asks_about_the_spots_that_both_changed() {
    let mut cb = offered(&long("n + 3", "n + 16"), &long("n + one()", "n + 160"), &long("n + 33", "n + 1600")).await;
    let asks = questions(&mut cb).await;
    let [q] = &asks.conflicts[..] else { panic!("{asks:#?}") };
    let is = "\
=  fn long(n: Int): Int {
=    let x2 = n + 2;
0-   let x3 = n + 3;
0+   let x3 = n + 33;
1-   let x3 = n + 3;
1+   let x3 = n + one();
=    let x4 = n + 4;
=    let x5 = n + 5;
=    let x6 = n + 6;
= (6 lines)
=    let x13 = n + 13;
=    let x14 = n + 14;
=    let x15 = n + 15;
0-   let x16 = n + 16;
0+   let x16 = n + 1600;
1-   let x16 = n + 16;
1+   let x16 = n + 160;
=    let x17 = n + 17;
=    let x18 = n + 18;
=    let x19 = n + 19;
=    let x20 = n + 20;
=    x3 + x16
=  }
";
    assert_eq!((q.name.as_str(), page(q).as_str()), ("long", is));
    // Whose each way is, and why.
    let sides = json!(q.sides);
    let of = |i: usize| ["here", "author", "intent"].map(|k| sides[i][k].clone());
    assert_eq!([of(0), of(1)], [[json!(false), json!("human:bo"), json!("Theirs")], [json!(true), json!("agent:claude"), json!("Ours")]]);
    // What differs within a line is marked, and names can be links.
    let way = &json!(q.code)[1]["ways"][1];
    assert_eq!(way["text"], "  let x3 = n + one();\n");
    let bits = way["code"][0]["lines"][1]["s"].as_array().unwrap().clone();
    let changed: Vec<&Value> = bits.iter().filter(|b| b["x"] == true).collect();
    assert_eq!(changed[0], &json!({ "t": "one", "c": "n", "x": true }), "{bits:?}");
    assert_eq!((asks.more, asks.left.len()), (0, 0));
}

#[tokio::test]
async fn one_that_a_side_took_away_is_asked_about_whole() {
    let mut cb = offered("fn a(): Int { 1 }\nfn b(): Int { 2 }", "fn a(): Int { 10 }", "fn b(): Int { 20 }").await;
    cb.edit("main", &EditRequest { deletes: vec!["a".into()], author: "human:bo".into(), intent: "No a".into(), ..Default::default() }).await.unwrap();
    let asks = questions(&mut cb).await;
    let [q] = &asks.conflicts[..] else { panic!("{asks:#?}") };
    // Lines have their numbers here, as each way is all of it.
    assert_eq!(page(q), "1  1: fn a(): Int {\n1- 2:   1\n1+ 2:   10\n1  3: }\n");
    let sides = json!(q.sides);
    assert_eq!((&sides[0]["gone"], &sides[0]["intent"], &sides[1]["gone"]), (&json!(true), &json!("No a"), &Value::Null));
}

#[tokio::test]
async fn both_changes_that_do_not_check_come_with_the_reason() {
    let base = "fn f(a: Int): Int {\n  let x = a + 1;\n  let y = a + 2;\n  x * 2\n}\n";
    let mut cb = offered(base, &base.replace("x * 2", "x * 2 + y"), &base.replace("  let y = a + 2;\n", "")).await;
    let asks = json!(questions(&mut cb).await);
    let together = &asks["conflicts"][0]["together"];
    assert_eq!(together["text"], "fn f(a: Int): Int {\n  let x = a + 1;\n  x * 2 + y\n}");
    let lines = together["code"][0]["lines"].as_array().unwrap();
    assert_eq!(lines.iter().map(|l| l["op"].as_str().unwrap()).collect::<String>(), "  --+ ");
    assert_eq!((&together["wrong"]["line"], &together["wrong"]["quote"]), (&json!(3), &json!("x * 2 + y")));
    assert!(together["wrong"]["message"].as_str().unwrap().contains('y'), "{together}");
}

#[tokio::test]
async fn an_answer_goes_on_the_branch_and_the_request_offers_it() {
    let words = |a: &str, z: &str| format!("fn few(): Text {{ \"{a}\" }}\nfn many(): Text {{ \"{z}\" }}\n");
    let mut cb = offered(&words("few", "many"), &words("a few", "lots"), &words("some", "many")).await;
    let store = cb.store.clone();
    requests::looks_good(store.as_ref(), 1, "human:ada").await.unwrap();
    requests::ask_changes(store.as_ref(), 1, say("human:bo", "Say it otherwise")).await.unwrap();
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    requests::submit_approval(store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();

    let q = questions(&mut cb).await.conflicts.remove(0);
    let says = [answer(&q, vec![Say::Text("  \"a few or so\"".into())])];
    let (r, did) = requests::resolve(&mut cb, Some(&trust), 1, &says, "human:ada", Some("human:ada")).await.unwrap();
    assert!(did.held.is_empty() && did.todos.is_empty(), "{did:?}");
    let last = r.revisions.last().unwrap();
    assert_eq!((r.revisions.len(), last.by.as_str(), last.responsible.as_deref()), (2, "human:ada", Some("human:ada")));
    // Marks were for what people saw. Whoever asked for changes looks again.
    assert_eq!((r.looks_good.len(), r.asks[0].by.as_str(), r.asks[0].rev), (0, "human:bo", 1));

    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((v.held.len(), v.source_moved), (0, Some(false)));
    assert_eq!(v.changes.iter().map(|c| c.intent.as_str()).collect::<Vec<_>>(), ["Ours", "Resolve the conflict in few"]);
    // Nobody has approved that yet.
    assert!(!v.approval.as_ref().unwrap().covered);
    assert_eq!(requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap_err().code, "pending");
    requests::submit_approval(store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap();
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let both = cb.view(&main, "few").await.unwrap() + &cb.view(&main, "many").await.unwrap();
    assert!(both.contains("\"a few or so\"") && both.contains("\"lots\""), "{both}");
}

async fn stored(cb: &Codebase) -> Vec<(String, String)> {
    let mut all = vec![];
    for k in cb.store.list("").await.unwrap() {
        all.push((k.clone(), cb.store.get(&k).await.unwrap().unwrap().body));
    }
    all
}

#[tokio::test]
async fn answers_that_are_refused_change_nothing() {
    let limit = |n: i32| format!("fn limit(): Int {{ {n} }}");
    let mut cb = offered(&limit(1), &limit(2), &limit(3)).await;
    let q = questions(&mut cb).await.conflicts.remove(0);
    let one = [answer(&q, vec![Say::Side(0)])];
    let ruled = root(&[&person("human:ada", 1)], json!({ "branch": { "when": "agent", "min": 1, "notInitiator": false } }));
    let refused = async |cb: &mut Codebase, trust: Option<&Trust>, says: &[Answer]| {
        let before = stored(cb).await;
        let e = requests::resolve(cb, trust, 1, says, "human:ada", None).await.unwrap_err();
        assert_eq!(stored(cb).await, before);
        (e.code.clone(), e.message())
    };
    let own = [answer(&q, vec![Say::Text("  \"three\"".into())])];
    let (code, why) = refused(&mut cb, None, &own).await;
    assert!(code == "check" && why.starts_with("`limit`, line 2: "), "{code} {why}");
    // A branch with a rule gets its changes by a request.
    let why = "'branch' has a rule of its own, so open a request that merges 'main' into it";
    assert_eq!(refused(&mut cb, Some(&ruled), &one).await, ("policy".into(), why.into()));
    // Nobody has looked at what the branch has besides.
    edit(&mut cb, "branch", "fn new(): Int { 1 }", "New", "agent:claude").await;
    let why = "'branch' has newer changes, which `shadow request revise 1` offers";
    assert_eq!(refused(&mut cb, None, &one).await, ("stale".into(), why.into()));
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    // main has it otherwise by now.
    edit(&mut cb, "main", &limit(4), "Four", "human:bo").await;
    let why = "`limit` is not in conflict as before, because somebody changed it meanwhile";
    assert_eq!(refused(&mut cb, None, &one).await, ("stale".into(), why.into()));
    requests::close(cb.store.clone().as_ref(), 1, "human:ada").await.unwrap();
    assert_eq!(refused(&mut cb, None, &one).await, ("usage".into(), "request #1 is closed".into()));
    requests::reopen(cb.store.clone().as_ref(), 1, say("human:ada", "")).await.unwrap();
    // Without its branch there is nowhere to put it.
    cb.store.delete("refs/ns/branch").await.unwrap();
    assert_eq!(refused(&mut cb, None, &one).await, ("missing".into(), "branch 'branch' is gone".into()));
}

#[tokio::test]
async fn a_request_with_very_many_conflicts_says_how_many() {
    let all = |v: i32| (0..MAX_ASKED + 5).map(|i| format!("fn f{i:02}(): Int {{ {v} }}\n")).collect::<String>();
    let mut cb = offered(&all(1), &all(2), &all(3)).await;
    let v = view(&mut cb).await;
    let some = asked(&mut cb, &v, MOST).await.unwrap();
    assert_eq!((some.conflicts.len(), some.more), (MAX_ASKED, 5));
    let few = asked(&mut cb, &v, 10_000).await.unwrap();
    let size = serde_json::to_string(&few).unwrap().len();
    assert!(size <= 10_000 && size > 8_000 && few.conflicts.len() + few.more == MAX_ASKED + 5, "{size}");
    // Once it is closed there is nothing to decide.
    let r: Request = requests::close(cb.store.clone().as_ref(), 1, "human:ada").await.unwrap();
    let v = view(&mut cb).await;
    assert_eq!((r.state.as_str(), asked(&mut cb, &v, MOST).await.unwrap().conflicts.len()), ("closed", 0));
}
