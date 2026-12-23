//! A definition can't be called what code would take for something else.

use shadow_codebase::{CbResult, Codebase, EditRequest, EditResult, NsMap};
use shadow_lang::diagnostics::{apply_edits, to_diag};
use shadow_store::MemoryStore;
use std::sync::Arc;

const APP: &str = "type Shape = Circle(Int) | Dot
trait Says<a> { fn says(x: a): Text }
effect Ask { fn ask(q: Text): Int }
type Size = { n: Int }
fn round(n: Int): Shape { Shape.Circle(n) }
fn loud<a: Says>(x: a): Text { Says.says(x) }
fn age(): Int / {Ask} { Ask.ask(\"age\") }
fn four(): Int { handle age() with Ask { ask(q) => resume(4) } }
fn wide(s: Size): Bool { true }
fn double(n: Int): Int { n * 2 }
fn eight(): Int { double(four()) }";

async fn codebase(src: &str) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, "main", src).await.unwrap();
    cb
}

fn request() -> EditRequest {
    EditRequest { author: "human:me".into(), intent: "x".into(), ..Default::default() }
}

async fn edit(cb: &mut Codebase, branch: &str, src: &str) -> CbResult<EditResult> {
    cb.edit(branch, &EditRequest { source: Some(src.into()), ..request() }).await
}

async fn rename(cb: &mut Codebase, from: &str, to: &str) -> CbResult<EditResult> {
    cb.edit("main", &EditRequest { renames: vec![(from.into(), to.into())], ..request() }).await
}

async fn ns(cb: &mut Codebase) -> NsMap {
    cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap()
}

/// Every definition is what its own text gives.
async fn reads_back(cb: &mut Codebase, after: &str) {
    let was = ns(cb).await;
    let names: Vec<String> = was.keys().cloned().collect();
    for name in names {
        let text = cb.view(&was, &name).await.unwrap();
        edit(cb, "main", &text).await.unwrap_or_else(|e| panic!("after {after}:\n{text}\n{}", e.to_json()));
        assert_eq!(ns(cb).await, was, "after {after}:\n{text}");
    }
}

#[tokio::test]
async fn no_definition_gets_a_name_that_means_something_else() {
    let refused = [
        ("fn Says.says(x: Int): Text { \"\" }", "`Says.says` is a method of the trait `Says`"),
        ("fn Ask.ask(q: Text): Int { 1 }", "`Ask.ask` is an operation of the effect `Ask`"),
        ("table Shape.Dot: Table<Text, Int>", "`Shape.Dot` is a constructor of the type `Shape`"),
        ("trait double<a> { fn b(x: a): Int }\nfn double.b(): Int { 1 }", "`double.b` is a method of the trait `double`"),
        // Those that a function has already, and one that is the language's.
        ("fn Says.loudly(x: Int): Int { x }\ntrait Says<a> { fn says(x: a): Text\nfn loudly(x: a): Text }", "`Says.loudly` is a method"),
        ("trait Json<a> { fn encode(x: a): Text }", "the trait `Json` can't have a method `encode`: `Json.encode` is the language's own"),
        ("type Http = Read | other", "the constructor `other` needs a capital letter"),
        ("type Found = None | Got(Int)", "the type `Found` can't have a constructor `None`: that is always the language's own"),
        ("type Done = Ok | Failed(Text)", "the type `Done` can't have a constructor `Ok`"),
        ("test Says.says { true }", "`Says.says` is a method of the trait `Says`"),
        ("type Text = { n: Int }", "a type can't be called `Text`"),
        ("type List<a> = { all: a }", "a type can't be called `List`"),
        ("effect Log { fn note(t: Text): Unit }", "an effect can't be called `Log`"),
        ("fn resume(n: Int): Int { n }", "a function can't be called `resume`"),
        ("table resume: Table<Text, Int>", "a table can't be called `resume`"),
        ("fn builtin.half(n: Int): Int { n / 2 }", "a function can't be called `builtin.half`"),
    ];
    let mut cb = codebase(APP).await;
    let was = ns(&mut cb).await;
    for (src, says) in refused {
        let Err(e) = edit(&mut cb, "main", src).await else { panic!("{src}") };
        assert_eq!(e.id.as_deref(), Some("S0206"), "{src}\n{}", e.to_json());
        assert!(e.message().contains(says) && e.pos.is_some(), "{src}\n{}", e.to_json());
    }
    let renames = [
        ("double", "Says.says"),
        ("double", "Ask.ask"),
        ("double", "Shape.Circle"),
        ("double", "resume"),
        ("double", "let"),
        ("double", "use"),
        ("double", "to double"),
        ("double", "builtin.double"),
        ("Size", "Text"),
        ("Size", "Option"),
        ("Size", "a"),
        ("Size", "shapes.size"),
        ("Ask", "Db"),
        ("Ask", "ask"),
    ];
    for (from, to) in renames {
        let Err(e) = rename(&mut cb, from, to).await else { panic!("{from} is called {to}") };
        assert_eq!(e.id.as_deref(), Some("S0206"), "{to}\n{}", e.to_json());
    }
    assert_eq!(ns(&mut cb).await, was);

    // What the trait gets once there is a function of the name.
    edit(&mut cb, "main", "fn Says.loudly(x: Int): Int { x }").await.unwrap();
    let Err(e) = edit(&mut cb, "main", "trait Says<a> { fn says(x: a): Text\nfn loudly(x: a): Text }").await else { panic!("two of a name") };
    assert!(e.message().contains("the trait `Says` can't have a method `loudly`"), "{}", e.to_json());
}

/// `type UserId = Text` would be a type with one value, called `Text`.
#[tokio::test]
async fn a_type_is_no_second_name_for_another() {
    let mut cb = codebase(APP).await;
    let was = ns(&mut cb).await;
    let fixes = [
        ("type UserId = Text", Some("type UserId = UserId(Text)")),
        ("type shop.UserId = Text", Some("type shop.UserId = UserId(Text)")),
        ("type Look = Shape", Some("type Look = Look(Shape)")),
        ("type Page = Html", Some("type Page = Page(Html)")),
        ("type Box<a> = a", Some("type Box<a> = Box(a)")),
        ("type Nobody = Never", Some("type Nobody = Nobody(Never)")),
        // Both in one file, whichever comes first.
        ("type Mail = Email\ntype Email = { to: Text }", Some("type Mail = Mail(Email)\ntype Email = { to: Text }")),
        ("type Found = Option", None),
        ("type Both = Pair", None),
    ];
    for (src, fixed) in fixes {
        let Err(e) = edit(&mut cb, "main", src).await else { panic!("{src}") };
        let d = to_diag(&e.to_json());
        assert_eq!((&d["id"], &d["message"]), (&"S0102".into(), &"a type has no second name".into()), "{d}");
        assert_eq!(d["help"][1]["edits"].as_array().map(|edits| apply_edits(src, edits)).as_deref(), fixed, "{d}");
    }
    assert_eq!(ns(&mut cb).await, was);
    // What is no type can be a constructor, and so can a type's name beside others or with something in it.
    let fine = "type Unit1 = Unit1\ntype shop.Open = Open\ntype Level = Says\ntype Kind = Text | Shape\ntype Block = Shape(Text)";
    edit(&mut cb, "main", fine).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    reads_back(&mut cb, fine).await;
}

/// Any other name can be given, also one that the language has.
#[tokio::test]
async fn code_reads_back_whatever_else_is_there() {
    let uses = "fn same<a: Eq>(x: a, y: a): Bool { Eq.eq(x, y) }
fn order(x: Int, y: Int): Ordering { Order.compare(x, y) }
fn fails(t: Text): Int / {Fail<Text>} { Fail.fail(t) }
fn never(t: Text): Never / {Fail<Text>} { Fail.fail(t) }
table sizes: Table<Text, Size>
fn from(n: Int): Int { n }
fn uses(): Int { from(3) }";
    let steps = [
        "fn Eq.eq(x: Int, y: Int): Bool { false }",
        "fn Order.compare(x: Int, y: Int): Ordering { Greater }",
        "fn Fail.fail(t: Text): Int { 1 }",
        "type Never = { n: Int }",
        "type Table = { n: Int }",
        "trait Json<a> { fn say(x: a): Text }",
        "type Fail = { n: Int }",
        "fn Shape.area(s: Shape): Int { 1 }",
        "fn Circle(n: Int): Int { n }",
        "type Ring = Circle(Int) | Hole",
        "fn wide.resume(s: Size): Bool { false }",
        "test resume { four() == 4 }",
        "trait Text<a> { fn say(x: a): Bool }",
        "effect Http2 { fn read(u: Text): Text }",
    ];
    let mut cb = codebase(&format!("{APP}\n{uses}")).await;
    for src in steps {
        edit(&mut cb, "main", src).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
        reads_back(&mut cb, src).await;
    }
    for (from, to) in [("Size", "Ordering"), ("Ask", "shop.Ask"), ("double", "List.length"), ("round", "Some"), ("wide", "shop.Size.wide")] {
        rename(&mut cb, from, to).await.unwrap_or_else(|e| panic!("{to}\n{}", e.to_json()));
        reads_back(&mut cb, to).await;
    }
}

/// Either branch is fine without the other's.
#[tokio::test]
async fn a_merge_brings_no_two_things_of_one_name() {
    let mut cb = codebase(APP).await;
    cb.fork("main", "side").await.unwrap();
    edit(&mut cb, "side", "trait Says<a> { fn says(x: a): Text\nfn loudly(x: a): Text }").await.unwrap();
    edit(&mut cb, "main", "fn Says.loudly(x: Int): Int { x }").await.unwrap();
    let Err(e) = cb.merge("side", "main", "human:me").await else { panic!("two of a name") };
    assert_eq!(e.id.as_deref(), Some("S0206"), "{}", e.to_json());
    rename(&mut cb, "Says.loudly", "shout").await.unwrap();
    cb.merge("side", "main", "human:me").await.unwrap();
}
