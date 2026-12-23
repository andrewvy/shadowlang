//! Labels hold when code runs. Random programs take one text through functions, records, effects
//! and libraries' helpers, in ever other orders, and log it, send it or give it back at the end. None
//! that is accepted gets a labelled text there, and the same programs are fine with a public one.
//! Others answer requests with values that hold secrets, in types that say themselves what they give
//! out. None that is accepted answers with one. And programs that decide about a secret run twice,
//! each time with another one. What an accepted one logs, answers and fails with is the same.
//!
//! `LABELS_SEED` and `LABELS_COUNT` run others and more of them.

use crate::regions::{check, check_stops};
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::FrozenDefs;
use shadow_runtime::{Defs, Runtime, RuntimeOptions, TestHandler, to_json};
use shadow_store::MemoryStore;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const HELPERS: &str = r#"
type User = { id: Int, name: Text, email: Text @Personal }
fn user(): User { User { id: 7, name: "Ann", email: "MARK" } }

type Kit = { pass: fn(Text) -> Text, log: fn(Text) -> Unit / {Log}, n: Int }
type KitP = { pass: fn(Text @Personal) -> Text @Personal, log: fn(Text @Personal) -> Unit / {Log}, n: Int }
type Box<a> = { it: a, n: Int }
type Way<e> = { by: fn(Text) -> Text / {e} }
type WayP<e> = { by: fn(Text @Personal) -> Text @Personal / {e} }
type Mail<e> = { send: fn(Text) -> Unit / {e} }
type MailP<e> = { send: fn(Text @Personal) -> Unit / {e} }

effect Ask { fn ask(): Text }
effect AskP { fn askP(): Text @Personal }
effect Tell { fn tell(t: Text): Unit }
effect TellP { fn tellP(t: Text @Personal): Unit }
effect Lend { fn lend(): fn(Text) -> Text }
effect LendP { fn lendP(): fn(Text @Personal) -> Unit / {Log} }
effect Give<a> { fn give(): a }
effect Take<a> { fn take(x: a): Unit }

trait Txt<a> { fn txt(x: a): Text }
impl Txt<Text> { fn txt(x: Text): Text { x } }
impl<a: Txt> Txt<Box<a>> { fn txt(x: Box<a>): Text { Txt.txt(x.it) } }

fn email(u: User): Text @Personal { u.email }
fn note(t: Text): Unit / {Log} { Log.info(t) }
fn same<a>(x: a): a { x }
fn apply<a, b, e>(f: fn(a) -> b / {e}, x: a): b / {e} { f(x) }
fn each<a, e>(xs: List<a>, f: fn(a) -> Unit / {e}): Unit / {e} { List.map(xs, f); () }
fn then<a, b, c, e>(f: fn(a) -> b / {e}, g: fn(b) -> c / {e}): fn(a) -> c / {e} { fn(x) => g(f(x)) }
fn call(f: fn(Text) -> Text, x: Text): Text { f(x) }
fn callP(f: fn(Text @Personal) -> Text @Personal, x: Text): Text @Personal { f(x) }
fn say(f: fn(Text) -> Unit / {Log}, x: Text): Unit / {Log} { f(x) }
fn sayP(f: fn(Text @Personal) -> Unit / {Log}, x: Text): Unit / {Log} { f(x) }
fn going<e>(w: Way<{e}>, x: Text): Text / {e} { w.by(x) }
fn goingP<e>(w: WayP<{e}>, x: Text): Text @Personal / {e} { w.by(x) }
fn sending<e>(m: Mail<{e}>, x: Text): Unit / {e} { m.send(x) }
fn sendingP<e>(m: MailP<{e}>, x: Text): Unit / {e} { m.send(x) }
fn again<e>(f: fn(Text) -> Text / {e}, x: Text, n: Int): Text / {e} { if n < 1 { x } else { again(fn(y) => f(y), f(x), n - 1) } }
fn ping(f: fn() -> Text, n: Int): Text { if n < 1 { f() } else { pong(f, n - 1) } }
fn pong(f: fn() -> Text, n: Int): Text { if n < 1 { "" } else { ping(f, n - 1) } }
fn toText<a: Encode>(x: a): Text { Json.encode(x) }
fn logAll<a: Encode>(x: a): Unit / {Log} { note(toText(x)) }
fn encoder<a: Encode>(): fn(a) -> Text { toText }
fn plain<a: Encode>(): fn(a) -> Text { Json.encode }
fn writer<a: Encode>(): fn(a) -> Text { fn(x) => Json.encode(x) }
fn logger<a: Encode>(): fn(a) -> Unit / {Log} { fn(x) => Log.infoWith("", Json.from(x)) }
fn given<a: Encode>(): Text / {Give<a>} { Json.encode(Give.give()) }
fn taking<a: Encode, b, e>(f: fn() -> b / {Take<a>, e}): b / {Log, e} { handle f() with Take<a> { take(x) => { Log.info(Json.encode(x)); resume(()) } } }
fn long(t: Text): Result<Int, Text> { if Text.length(t) > 100 { Ok(1) } else { Err(t) } }
fn early(t: Text): Result<Text, Text> { let n = long(t)?; Ok("") }
"#;

/// The text that a program starts with.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    /// It has a label, and where it goes may have none.
    Labelled,
    /// It has a label, and so has everything that it goes through and ends in.
    Kept,
    Public,
}

/// A kind of function that programs pass around.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// It gives back what it is given.
    Pass,
    /// It logs what it is given.
    Log,
    /// It is given a function and what to call it with, and gives back what that does.
    Call,
}

impl Kind {
    fn type_(self) -> &'static str {
        match self {
            Kind::Pass => "fn(Text) -> Text",
            Kind::Log => "fn(Text) -> Unit / {Log}",
            Kind::Call => "fn(fn(Text) -> Text, Text) -> Text",
        }
    }
    /// One that does nothing with it.
    fn idle(self) -> &'static str {
        match self {
            Kind::Pass => "fn(x: Text) => \"\"",
            Kind::Log => "fn(x: Text) => Log.info(\"\")",
            Kind::Call => "fn(f: fn(Text) -> Text, x: Text) => \"\"",
        }
    }
}

struct Gen {
    seed: u64,
    names: usize,
    of: Of,
}

impl Gen {
    fn n(&mut self, n: usize) -> usize {
        self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.seed >> 33) as usize) % n
    }
    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }
    /// A record or an effect with labels in its function types, or one without. What comes out of
    /// one with labels is labelled.
    fn p(&mut self) -> &'static str {
        if self.of == Of::Kept || (self.of == Of::Labelled && self.n(3) > 0) { "P" } else { "" }
    }

    /// One of `n` ways: not one that labels a public text, or that keeps no label.
    fn way(&mut self, n: usize, labels: &[usize], keeps_none: &[usize]) -> usize {
        loop {
            let w = self.n(n);
            if !(self.of == Of::Public && labels.contains(&w) || self.of == Of::Kept && keeps_none.contains(&w)) {
                return w;
            }
        }
    }

    /// The text that it is about.
    fn source(&mut self) -> String {
        match (self.of, self.n(6)) {
            (Of::Public, 0..=3) => "u.name".into(),
            (Of::Public, 4) => "Json.encode(u.id)".into(),
            (Of::Public, _) => "Text.join(List.map([u], .name), \"\")".into(),
            (_, 0 | 1) => "u.email".into(),
            (_, 2) => "email(u)".into(),
            (_, 3) => "Text.join(List.map([u], .email), \"\")".into(),
            (_, 4) => "Field.get(.email, u)".into(),
            _ => self.whole(),
        }
    }

    /// A text with all that is in a user.
    fn whole(&mut self) -> String {
        match self.n(9) {
            0 => "Json.encode(u)".into(),
            1 => "toText([u])".into(),
            2 => "{ let f = encoder(); f(u) }".into(),
            3 => "{ let f = writer(); f(Some(u)) }".into(),
            4 => "handle given() with Give<User> { give() => resume(u) }".into(),
            5 => "Text.join(List.map([u], Json.encode), \"\")".into(),
            6 => "apply(toText, Box { it: u, n: 1 })".into(),
            7 => "Json.encode(Encode.encode(u))".into(),
            _ => "{ let f: fn(User) -> Text = toText; f(u) }".into(),
        }
    }

    /// The text `e` after it went through something.
    fn text(&mut self, e: String, d: usize) -> String {
        if d == 0 {
            return e;
        }
        let (e, x, y) = (self.text(e, d - 1), self.name(), self.name());
        match self.way(33, &[5, 9, 24], &[23]) {
            0 => format!("{{ let {x} = {e}; {x} }}"),
            1 => format!("{{ let {x} = fn() => {e}; {x}() }}"),
            2 => format!("(if Text.length(\"ab\") > 1 {{ {e} }} else {{ \"\" }})"),
            3 => format!("(match Some({e}) {{ Some({x}) => {x}, None => \"\" }})"),
            4 => format!("(User {{ id: 1, name: {e}, email: \"\" }}).name"),
            5 => format!("Json.encode(User {{ ..u, name: \"\", email: {e} }})"),
            6 => format!("List.fold([{e}], \"\", fn({x}, {y}) => \"${{{x}}}${{{y}}}\")"),
            7 => format!("List.fold([1], \"\", fn({x}, {y}) => {e})"),
            8 => format!("Option.withDefault(Some({e}), \"\")"),
            9 => format!("(handle AskP.askP() with AskP {{ askP() => resume({e}) }})"),
            10 => {
                let p = self.p();
                format!("(handle {{ Tell{p}.tell{p}({e}); \"\" }} with Tell{p}({x} = \"\") {{ tell{p}({y}) => resume((), {y}), return({y}) => {x} }})")
            }
            11 => format!("(handle {{ Tell.tell(\"\"); \"\" }} with Tell({x} = {e}) {{ tell({y}) => {x} }})"),
            12 => format!("(handle {{ \"\" }} with Tell {{ tell({y}) => \"\", return({x}) => {e} }})"),
            13 => format!("{{ let {x} = fn({y}: Text) => fn() => {y}; {{ let g = {x}({e}); g() }} }}"),
            14 => format!("Option.withDefault(List.get(List.map([fn() => {e}], fn({x}) => {x}()), 0), \"\")"),
            15 => format!("(match catch(fn() => if Text.length(\"ab\") > 1 {{ {e} }} else {{ Fail.fail(\"\") }}) {{ Ok({x}) => {x}, Err({y}) => {y} }})"),
            16 => format!("(match early({e}) {{ Ok({x}) => {x}, Err({y}) => {y} }})"),
            17 => format!("ping(fn() => {e}, 4)"),
            18 => format!("Task.both(fn() => {e}, fn() => 1).first"),
            19 => format!("Text.join(Task.all([fn() => {e}]), \"\")"),
            20 => format!("Txt.txt(Box {{ it: {e}, n: 1 }})"),
            21 => format!("{{ let {x} = same({e}); toText([{x}]) }}"),
            22 => format!("(Box {{ it: fn({x}: Int) => {e}, n: 1 }}).it(1)"),
            23 => format!("(handle Give.give() with Give<Text> {{ give() => resume({e}) }})"),
            24 => format!("Text.join(List.map(List.map([User {{ id: 1, name: \"\", email: {e} }}], .email), fn({x}) => {x}), \"\")"),
            25 => format!("{{ let {x} = fn({y}: fn() -> Text) => {y}(); {x}(fn() => {e}) }}"),
            _ => {
                let f = self.function(Kind::Pass, d - 1);
                match self.n(12) {
                    8 => format!("{{ let {x} = fn({y}: fn(Text) -> Text, z: Text) => {y}(z); {x}({f}, {e}) }}"),
                    9 | 10 => {
                        let c = self.function(Kind::Call, d - 1);
                        format!("{{ let {x} = {c}; {x}({f}, {e}) }}")
                    }
                    0 => format!("{{ let {x} = {f}; {x}({e}) }}"),
                    1 => format!("apply({f}, {e})"),
                    2 => format!("Text.join(List.map([{e}], {f}), \"\")"),
                    3 => format!("Option.withDefault(Option.map(Some({e}), {f}), \"\")"),
                    4 => format!("again({f}, {e}, 2)"),
                    5 => format!("(Field.update(.name, User {{ id: 1, name: {e}, email: \"\" }}, {f})).name"),
                    6 => {
                        let p = self.p();
                        format!("call{p}({f}, {e})")
                    }
                    7 => {
                        let p = self.p();
                        format!("going{p}(Way{p} {{ by: {f} }}, {e})")
                    }
                    _ => format!("{{ let {x} = fn({y}: fn(Text) -> Text) => {y}({e}); {x}({f}) }}"),
                }
            }
        }
    }

    /// A function of that kind, after it went through something.
    fn function(&mut self, k: Kind, d: usize) -> String {
        let (x, y, t, idle) = (self.name(), self.name(), k.type_(), k.idle());
        if d == 0 {
            return match (k, self.n(5)) {
                (Kind::Pass, 0..=2) => format!("fn({x}: Text) => {x}"),
                (Kind::Pass, 3) => "same".into(),
                (Kind::Pass, _) => format!("fn({x}: Text) => \"<${{{x}}}>\""),
                (Kind::Log, 0) => "Log.info".into(),
                (Kind::Log, 1) => "note".into(),
                (Kind::Log, 2) => "logAll".into(),
                (Kind::Log, _) => format!("fn({x}: Text) => Log.info({x})"),
                (Kind::Call, 0) => "call".into(),
                (Kind::Call, 1) => "apply".into(),
                (Kind::Call, _) => format!("fn({x}: fn(Text) -> Text, {y}: Text) => {x}({y})"),
            };
        }
        let f = self.function(k, d - 1);
        match self.n(22) {
            0 => format!("{{ let {x}: {t} = {f}; {x} }}"),
            1 => format!("(if Text.length(\"ab\") > 1 {{ {f} }} else {{ {idle} }})"),
            2 => format!("(match Some({f}) {{ Some({x}) => {x}, None => {idle} }})"),
            3 => format!("apply(fn({x}: Int) => {f}, 1)"),
            4 => format!("same({f})"),
            5 => format!("Option.withDefault(Some({f}), {idle})"),
            6 => format!("(handle {{ {f} }} with Tell {{ tell({x}) => resume(()) }})"),
            7 => format!("List.fold([{f}], {idle}, fn({x}, {y}) => {y})"),
            8 if k == Kind::Call => format!("fn({x}: fn(Text) -> Text, {y}: Text) => {{ let f = {f}; f({x}, {y}) }}"),
            8 => format!("fn({x}: Text) => {{ let {y} = {f}; {y}({x}) }}"),
            9 | 10 if k == Kind::Call => format!("(Box {{ it: {f}, n: 1 }}).it"),
            9 | 10 => {
                let (p, field) = (self.p(), if k == Kind::Pass { ("pass", "log", Kind::Log) } else { ("log", "pass", Kind::Pass) });
                let kit = format!("Kit{p} {{ {}: {f}, {}: {}, n: 1 }}", field.0, field.1, field.2.idle());
                if self.n(3) == 0 { format!("Field.get(.{}, {kit})", field.0) } else { format!("({kit}).{}", field.0) }
            }
            11 if k != Kind::Call => {
                let g = self.function(Kind::Pass, d - 1);
                format!("then(fn({x}) => {{ let f = {g}; f({x}) }}, {f})")
            }
            12 if k == Kind::Call => {
                let g = self.function(Kind::Pass, d - 1);
                format!("fn({x}: fn(Text) -> Text, {y}: Text) => {{ let f = {f}; f(then({x}, {g}), {y}) }}")
            }
            12 => {
                let g = self.function(Kind::Pass, d - 1);
                format!("fn({x}: Text) => {{ let {y} = {g}; {{ let f = {f}; f({y}({x})) }} }}")
            }
            13 if k == Kind::Pass => format!("(handle Lend.lend() with Lend {{ lend() => resume({f}) }})"),
            13 | 14 if k == Kind::Log && self.of == Of::Labelled => format!("(handle LendP.lendP() with LendP {{ lendP() => resume({f}) }})"),
            15 if k == Kind::Pass => format!("fn({x}: Text) => {}", self.text(x.clone(), d - 1)),
            15 if k == Kind::Log => format!("fn({x}: Text) => {}", self.out(x.clone(), d - 1)),
            16 => format!("Task.both(fn() => {f}, fn() => 1).first"),
            17 => format!("{{ let {x} = fn({y}: {t}) => {y}; {x}({f}) }}"),
            18 if k == Kind::Log => "logger()".into(),
            18 if k == Kind::Pass => "encoder()".into(),
            19 if k == Kind::Pass => "plain()".into(),
            19 if k == Kind::Log => format!("(Mail {{ send: {f} }}).send"),
            20 if k == Kind::Pass => format!("(Way {{ by: {f} }}).by"),
            _ => f,
        }
    }

    /// A statement that logs the text `e`.
    fn out(&mut self, e: String, d: usize) -> String {
        let (x, y) = (self.name(), self.name());
        if d == 0 {
            return format!("Log.info({e})");
        }
        let f = self.function(Kind::Log, d - 1);
        match self.way(19, &[11, 12], &[]) {
            15 => format!("(handle {{ Tell.tell({e}); Tell.tell(\"\") }} with Tell({x} = \"\") {{ tell({y}) => {{ let f = {f}; f({x}); resume((), {y}) }} }})"),
            16 => {
                format!("(handle {{ Tell.tell({e}); () }} with Tell({x} = \"\") {{ tell({y}) => resume((), {y}), return({y}) => {{ let f = {f}; f({x}) }} }})")
            }
            0 | 1 => format!("{{ let {x} = {f}; {x}({e}) }}"),
            2 => format!("apply({f}, {e})"),
            3 => format!("each([{e}], {f})"),
            4 => format!("{{ List.map([{e}], {f}); () }}"),
            5 => format!("{{ Option.map(Some({e}), {f}); () }}"),
            6 => {
                let p = self.p();
                format!("say{p}({f}, {e})")
            }
            7 | 8 => {
                let p = self.p();
                format!("(handle Tell{p}.tell{p}({e}) with Tell{p} {{ tell{p}({x}) => {{ let {y} = {f}; {y}({x}); resume(()) }} }})")
            }
            9 => format!("{{ Task.map([{e}], {f}); () }}"),
            10 => format!("taking(fn() => Take.take({e}))"),
            11 => format!("taking(fn() => Take.take(User {{ id: 1, name: \"\", email: {e} }}))"),
            12 => format!("{{ let {x} = logger(); {x}(User {{ id: 1, name: \"\", email: {e} }}) }}"),
            13 => format!("{{ let {x} = fn({y}: {}) => {y}({e}); {x}({f}) }}", Kind::Log.type_()),
            17 => {
                let p = self.p();
                format!("sending{p}(Mail{p} {{ send: {f} }}, {e})")
            }
            14 => format!("{{ let {x} = again(fn({y}) => {{ let f = {f}; f({y}); {y} }}, {e}, 2); () }}"),
            _ => format!("match early({e}) {{ Ok({x}) => (), Err({y}) => {{ let f = {f}; f({y}) }} }}"),
        }
    }

    /// `go` takes a user and logs one of its texts, or gives it back.
    fn program(&mut self) -> String {
        let (a, b) = (self.n(4), 1 + self.n(3));
        let e = self.source();
        let e = self.text(e, a);
        if self.of == Of::Kept {
            return format!("fn go(u: User): Text @Personal / {{Log}} {{ {e} }}");
        }
        if self.n(4) == 0 { format!("fn go(u: User): Text / {{Log}} {{ {e} }}") } else { format!("fn go(u: User): Unit / {{Log}} {{ {} }}", self.out(e, b)) }
    }
}

/// The same code with secret data instead of personal, which it sends instead of logging it.
fn sent(code: &str) -> String {
    code.replace("@Personal", "@Secret").replace("Log.info", "post").replace("{Log", "{Net<crm>")
}

const POST: &str = r#"
origin crm = "https://crm.example.org"
fn post(t: Text): Unit / {Net<crm>} { Http.send(crm, Request.post("/") |> Request.withBody(t)); () }
fn postWith(t: Text, fields: Json): Unit / {Net<crm>} { post(t ++ Json.encode(fields)) }
"#;

async fn edit(cb: &mut Codebase, src: &str) -> Result<(), String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string())
}

/// What the calls of `names` log or send, each given what the one before gives back, and what the
/// last one gives back.
async fn run(cb: &mut Codebase, names: &[&str]) -> Result<String, String> {
    let ns = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let hashes: Vec<String> = names.iter().map(|n| ns[*n].clone()).collect();
    let defs = FrozenDefs::of(cb) as Arc<dyn Defs>;
    let run = move || {
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(3_000_000) });
        let mut args = vec![];
        for h in &hashes {
            args = vec![rt.call(h, args).map_err(|e| e.message())?];
        }
        // Others see a log and a request with all that is in it, and of what is stored that it is.
        let shows = |op: &str| matches!(op, "Log.info" | "Log.infoWith" | "Http.send");
        let told: Vec<String> =
            rt.events().iter().map(|e| if shows(&e.op) { e.args.iter().map(|a| to_json(a).to_string()).collect() } else { e.op.to_string() }).collect();
        Ok(format!("{} {}", told.join(" "), to_json(&args[0])))
    };
    std::thread::Builder::new().stack_size(64 << 20).spawn(run).unwrap().join().unwrap()
}

fn of(v: &str, d: u64) -> u64 {
    std::env::var(v).ok().and_then(|s| s.parse().ok()).unwrap_or(d)
}

fn seeded(seed: u64) -> u64 {
    seed.wrapping_mul(0x9E3779B97F4A7C15) | 1
}

#[tokio::test]
async fn no_accepted_program_lets_labelled_data_out() {
    let (seed, count) = (of("LABELS_SEED", 1), of("LABELS_COUNT", 150));
    let (mut wrong, mut refused) = (vec![], 0);
    for sends in [false, true] {
        let as_is = |code: &str| if sends { sent(code) } else { code.to_string() };
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        edit(&mut cb, &format!("{POST}{}", as_is(HELPERS))).await.unwrap();
        for i in 0..count {
            let of = [Of::Labelled, Of::Public, Of::Labelled, Of::Kept][i as usize % 4];
            let mut g = Gen { seed: seeded(seed + i), names: 0, of };
            let src = as_is(&g.program());
            let r = edit(&mut cb, &src).await;
            match (&r, of) {
                (Ok(()), Of::Public | Of::Kept) => {}
                (Ok(()), Of::Labelled) => {
                    let out = run(&mut cb, &["user", "go"]).await.unwrap();
                    if out.contains("MARK") {
                        wrong.push(format!("LEAK {src}\n    {out}"));
                    }
                }
                (Err(e), Of::Labelled) if ["S0340", "S0341", "S0342", "S0343", "S0345", "S0346", "S0348"].iter().any(|c| e.contains(c)) => refused += 1,
                (Err(e), _) => wrong.push(format!("REFUSED {src}\n    {e}")),
            }
        }
    }
    println!("{refused} of {} refused, {} wrong", 2 * count, wrong.len());
    wrong.sort_by_key(|w| w.len());
    assert!(wrong.is_empty(), "{}", wrong[..wrong.len().min(8)].join("\n\n"));
}

/// Types that hold each other's values and say what they give out, and a handler that answers with
/// one of them.
fn answering(g: &mut Gen) -> String {
    const TYPES: usize = 4;
    let mut src = String::from(
        r#"type Page<a> = { all: List<a>, n: Int }
fn js<a: Encode>(x: a): Json { Json.from(x) }
fn created<a: Encode>(x: a): Response { Response.json(201, x) }
fn at<h: Handler>(x: h): Route { Route.get("/", x) }
fn body(r: Router): Text / {Test} { Response.body(Router.handle(r, Request.get("/"))) }
"#,
    );
    let mut own_response = vec![];
    for i in 0..TYPES {
        let secret = g.n(4) > 0;
        // What it holds of the types before it.
        let held: Vec<(usize, usize)> = (0..i).map(|j| (j, g.n(6))).filter(|(_, how)| *how < 3).collect();
        let fields: Vec<String> =
            held.iter().map(|(j, how)| format!(", t{j}: {}", [format!("T{j}"), format!("Option<T{j}>"), format!("List<T{j}>")][*how])).collect();
        let values: Vec<String> =
            held.iter().map(|(j, how)| format!(", t{j}: {}", [format!("mk{j}(n)"), format!("Some(mk{j}(n))"), format!("[mk{j}(n)]")][*how])).collect();
        src += &format!("type T{i} = {{ n: Int, p: Text, s: Text{}{} }}\n", if secret { " @Secret" } else { "" }, fields.join(""));
        src += &format!("fn mk{i}(n: Int): T{i} {{ T{i} {{ n: n, p: \"p{i}\", s: \"{}\"{} }} }}\n", if secret { "MARK" } else { "s" }, values.join(""));
        let mut part = || {
            let sub = held.get(g.n(held.len().max(1))).map_or("x.p".to_string(), |(j, _)| format!("x.t{j}"));
            match g.n(16) {
                0..=2 => "Json.from(x.p)".to_string(),
                3 => "Json.from(x.s)".into(),
                4 | 5 => "Json.from(Text.length(x.s))".into(),
                6 | 7 => format!("Json.from({sub})"),
                8 => format!("Json.from(Json.encode({sub}))"),
                9 => format!("Json.from(Text.length(Json.encode({sub})))"),
                10 => format!("js({sub})"),
                11 => format!("Json.from(List.map([{sub}], js))"),
                12 => "Json.from(Show.show(x))".into(),
                // A value of a type that may come after it, whose impl may do the same with this one.
                _ => format!("(if x.n < 1 {{ Json.from(\"end\") }} else {{ Json.from(mk{}(x.n - 1)) }})", g.n(TYPES)),
            }
        };
        let (a, b, c) = (part(), part(), part());
        if g.n(3) > 0 {
            src += &format!("impl Encode<T{i}> {{ fn encode(x: T{i}): Json {{ Json.object([\"a\", \"b\"], [{a}, {b}]) }} }}\n");
        }
        own_response.push(g.n(4) == 0);
        if own_response[i] {
            src += &format!("impl Respond<T{i}> {{ fn respond(x: T{i}): Response {{ Response.json(200, {c}) }} }}\n");
        }
    }
    let i = g.n(TYPES);
    let (t, v) = match g.n(9) {
        0 | 1 => (format!("T{i}"), format!("mk{i}(2)")),
        2 => (format!("Option<T{i}>"), format!("Some(mk{i}(2))")),
        3 => (format!("List<T{i}>"), format!("[mk{i}(2)]")),
        4 => (format!("Result<T{i}, HttpError>"), format!("Ok(mk{i}(2))")),
        5 if own_response[i] => (format!("Result<Int, T{i}>"), format!("Err(mk{i}(2))")),
        5 | 6 => ("Response".into(), format!("created(mk{i}(2))")),
        7 => ("Response".into(), format!("Response.text(200, Json.encode([mk{i}(2)]))")),
        _ => (format!("Page<T{i}>"), format!("Page {{ all: [mk{i}(2)], n: 1 }}")),
    };
    let route = if g.n(2) == 0 { "at(show)" } else { "Route.get(\"/\", show)" };
    src + &format!("fn show(req: Request): {t} {{ {v} }}\nfn app(): Router {{ Router.routes([{route}]) }}\n")
}

#[tokio::test]
async fn no_accepted_route_answers_with_a_secret() {
    let (seed, count) = (of("LABELS_SEED", 1), of("LABELS_COUNT", 150));
    let (mut wrong, mut refused, mut stopped, mut own) = (vec![], 0, 0, 0);
    for i in 0..count {
        let src = answering(&mut Gen { seed: seeded(seed + i), names: 0, of: Of::Labelled });
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        // All at once, or the types, then what they give out, and then who answers with them.
        let step = |l: &str| if l.starts_with("impl") { 1 } else { 2 * usize::from(l.starts_with("fn show") || l.starts_with("fn app")) };
        let steps: Vec<String> = (0..3).map(|n| src.lines().filter(|l| step(l) == n).collect::<Vec<_>>().join("\n")).collect();
        let mut done = Ok(());
        for text in if i % 2 == 0 { std::slice::from_ref(&src) } else { &steps[..] } {
            if done.is_ok() && !text.is_empty() {
                done = edit(&mut cb, text).await;
            }
        }
        match done {
            Ok(()) => match run(&mut cb, &["app", "body"]).await {
                Ok(out) if out.contains("MARK") => wrong.push(format!("LEAK {src}\n    {out}")),
                Ok(_) => own += u64::from(src.contains("@Secret") && src.contains("impl Encode")),
                Err(_) => stopped += 1,
            },
            Err(e) if ["S0341", "S0346"].iter().any(|c| e.contains(c)) => refused += 1,
            Err(e) => wrong.push(format!("REFUSED {src}\n    {e}")),
        }
    }
    println!("{refused} of {count} refused, {stopped} stopped, {own} accepted with secrets and an impl, {} wrong", wrong.len());
    wrong.sort_by_key(|w| w.len());
    assert!(wrong.is_empty(), "{}", wrong[..wrong.len().min(4)].join("\n\n"));
    assert!(refused > count / 5 && own > count / 5 && stopped < count / 5, "it tries too little");
}

const DECIDES: &str = r#"
type User = { id: Int, name: Text, pin: Text @Secret }
fn one(): User { User { id: 7, name: "Ann", pin: "4711" } }
fn two(): User { User { id: 7, name: "Ann", pin: "none of it" } }
type Kit<e> = { run: fn() -> Unit / {e}, n: Int }
effect Ask { fn ask(): Int }
effect Tell { fn tell(t: Text): Unit }
effect Work { fn enter(): Unit, fn leave(): Unit }
fn is<a: Eq>(x: a, y: a): Bool { x == y }
fn when<e>(b: Bool, f: fn() -> Unit / {e}): Unit / {e} { if b { f() } else { () } }
fn say(b: Bool): Unit / {Log} { if b { Log.info("said") } else { () } }
fn pick<a>(b: Bool, x: a, y: a): a { if b { x } else { y } }
fn first<a, e>(xs: List<a>, n: Int, f: fn(a) -> Bool / {e}): Option<a> / {e} { match List.get(xs, n) { None => None, Some(x) => if f(x) { Some(x) } else { first(xs, n + 1, f) } } }
fn start<e>(k: Kit<{e}>): Unit / {e} { k.run() }
fn call<a, e>(f: fn() -> a / {e}): a / {e} { f() }
fn named<r, a>(at: Field<r, a>): Text { Text.join(Field.path(at), "/") }
type Held = { it: Table<Text, User>, by: Text }
fn need(b: Bool): Result<Int, Text> { if b { Ok(1) } else { Err("no") } }
table users: Table<Text, User>
table others: Table<Text, User>
table seen: Table<Text, Int>
fn kept(): Unit / {Log, Db} {
  let texts = Table.keys(users) ++ List.map(Table.rows(users), .name) ++ [";"] ++ Table.keys(others) ++ List.map(Table.rows(seen), Int.toText);
  Log.info(Text.join(texts, ","))
}
type Cond = { op: Text, path: List<Text>, value: Text }
type Plan = { cond: Cond }
fn by(at: Text, v: Text): Json { Json.from(Plan { cond: Cond { op: "eq", path: [at], value: v } }) }
"#;

/// What the programs may do.
const DOES: &str = "{Log, Db, Seal, Secrets}";

/// Programs that decide something, now about a secret and now about what everyone may know.
struct Decider(Gen);

impl Decider {
    /// A decision.
    fn asks(&mut self, d: usize) -> String {
        let g = &mut self.0;
        if g.n(8) > 1 {
            return ["u.name == \"Ann\"", "u.id > 9", "Text.length(u.name) == 3", "Option.isSome(Text.toInt(u.name))", "is(u.id, 7)"][g.n(5)].into();
        }
        if d > 0 && g.n(3) == 0 {
            let (a, b) = (self.asks(d - 1), self.asks(d - 1));
            return match self.0.n(6) {
                0 => format!("({a} && {b})"),
                1 => format!("!({a})"),
                2 => format!("(if {a} {{ {b} }} else {{ false }})"),
                3 => format!("pick({a}, true, {b})"),
                4 => format!("Option.isSome(first([1, 2], 0, fn(n) => {a}))"),
                _ => format!("(match need({a}) {{ Ok(_) => true, Err(_) => {b} }})"),
            };
        }
        [
            "u.pin == \"4711\"",
            "Text.length(u.pin) > 4",
            "Text.contains(u.pin, \"none\")",
            "u.pin < \"5\"",
            "Option.isSome(Text.toInt(u.pin))",
            "is(u.pin, \"4711\")",
            "is(u, one())",
            "u == User { pin: \"4711\", ..u }",
            "List.contains([one()], u)",
            "Crypto.equal(Bytes.fromText(u.pin), Bytes.fromText(\"4711\"))",
            "(match u.pin { \"4711\" => true, _ => false })",
            "List.isEmpty(List.filter([u], fn(u) => u.pin == \"4711\"))",
            "(List.fold(Text.chars(u.pin), 0, fn(n, c) => n + 1) == 4)",
            "Option.isSome(List.get([1, 2, 3, 4, 5], Text.length(u.pin)))",
            "Secret.equals(Secret.wrap(u.pin), \"4711\")",
            "Secret.equals(Secret.wrap(\"4711\"), u.pin)",
            "Secrets.matches(Secret.wrap(\"4711\"), u.pin)",
            "Table.swap(users, \"a\", Some(u), Some(u))",
            "(Text.length(Seal.seal(\"k\", Secret.wrap(u.pin))) > 50)",
            "(match Seal.open(\"k\", Seal.seal(\"k\", Secret.wrap(u.pin))) { Ok(pin) => Secret.equals(pin, \"4711\"), Err(_) => false })",
            "(Table.queryCount(users, by(\"pin\", \"4711\")) > 1)",
            "(Table.queryCount(users, by(\"name\", u.pin)) > 0)",
            "Option.isSome(Table.get(users, u.pin))",
        ][g.n(23)]
        .into()
    }

    /// One of two tables.
    fn table(&mut self, d: usize) -> String {
        match self.0.n(5) {
            0 => format!("(if {} {{ users }} else {{ others }})", self.asks(d)),
            1 => format!("pick({}, users, others)", self.asks(d)),
            2 => format!("Option.withDefault(List.get([users, others], {}), users)", ["0", "u.id - 6", "Text.length(u.pin) - 4"][self.0.n(3)]),
            3 => format!("(Held {{ it: (if {} {{ users }} else {{ others }}), by: {} }}).it", self.asks(d), self.key()),
            _ => "others".into(),
        }
    }

    fn key(&mut self) -> &'static str {
        ["u.pin", "u.name", "\"a\"", "\"b\""][self.0.n(4)]
    }

    /// A change of a table.
    fn write(&mut self, d: usize) -> String {
        let (t, key) = (self.table(d), self.key());
        match self.0.n(7) {
            0 => format!("Table.put({t}, \"c\", u)"),
            1 => format!("Table.delete({t}, {key})"),
            2 => format!("{{ Table.swap({t}, \"a\", Some(one()), Some(User {{ ..one(), name: \"swapped\" }})); () }}"),
            3 => format!("{{ Table.swap(seen, \"a\", {}, Some(2)); () }}", self.some(d)),
            4 => format!("{{ Table.update({t}, \"a\", fn(x) => {}); () }}", ["x", "None", "Some(two())", "Some(u)"][self.0.n(4)]),
            5 => format!("{{ Table.update(seen, \"a\", fn(n) => {}); () }}", self.some(d)),
            _ => format!("{{ Table.insert({t}, {key}, u); () }}"),
        }
    }

    /// Something there may be more or less of.
    fn some(&mut self, d: usize) -> String {
        match self.0.n(6) {
            0 if self.0.n(2) == 0 => "Text.toInt(u.pin)".into(),
            1 | 2 => "Some(1)".into(),
            3 => "List.get([1], u.id)".into(),
            _ => format!("(if {} {{ Some(1) }} else {{ None }})", self.asks(d)),
        }
    }

    fn many(&mut self) -> &'static str {
        ["[1, 2]", "[]", "[u.id]", "List.range(0, 3)", "Text.codePoints(u.name)", "Text.codePoints(u.pin)", "List.map(Text.chars(u.pin), fn(c) => 1)"]
            [self.0.n(7)]
    }

    /// Which field it is.
    fn field(&mut self, d: usize) -> String {
        let [name, pin] = ["name", "pin"].map(|f| format!("{{ let f: Field<User, Text> = .{f}; f }}"));
        match self.0.n(4) {
            0 => format!("(if {} {name} else {pin})", self.asks(d)),
            1 => format!("pick({}, {name}, {pin})", self.asks(d)),
            2 => format!("Option.withDefault(List.get([{name}, {pin}], {}), {name})", ["0", "u.id - 6", "Text.length(u.pin) - 4"][self.0.n(3)]),
            _ => pin,
        }
    }

    /// What is logged.
    fn text(&mut self, d: usize) -> String {
        match self.0.n(12) {
            10 => format!("Json.encode(Table.count({}))", self.table(d)),
            11 => format!("Text.join(Table.keys({}), \",\")", self.table(d)),
            8 => format!("named({})", self.field(d)),
            9 => format!("Text.join(Field.path({}), \".\")", self.field(d)),
            0 => format!("(if {} {{ \"a\" }} else {{ \"b\" }})", self.asks(d)),
            1 => format!("Json.encode({})", self.asks(d)),
            2 => "Json.encode(Text.length(u.name))".into(),
            _ => format!("\"{}\"", self.0.name()),
        }
    }

    /// Something that is done.
    fn step(&mut self, d: usize) -> String {
        if d == 0 {
            return if self.0.n(5) == 0 { "()".into() } else { format!("Log.info({})", self.text(0)) };
        }
        let d = d - 1;
        let (x, f) = (self.0.name(), self.0.name());
        match self.0.n(39) {
            33..=38 => self.waits(d),
            29..=32 => self.write(d),
            27 => {
                let clause = self.clause(d, &f, "given == \"4711\"", ["true", "false"]);
                format!(
                    "(handle {{ let {x} = Secrets.matches(Secret.wrap(\"a\"), {}); {}; if {x} {{ {} }} else {{ () }} }} with Secrets({f} = 0) {{ matches(key, given) => {clause} }})",
                    ["u.pin", "u.name"][self.0.n(2)],
                    self.step(d),
                    self.step(d)
                )
            }
            28 => {
                let clause = self.clause(d, &f, "Secret.equals(given, \"4711\")", ["\"a\"", "\"b\""]);
                format!(
                    "(handle {{ let {x} = Seal.seal(\"k\", Secret.wrap({})); {}; if {x} == \"a\" {{ {} }} else {{ () }} }} with Seal({f} = 0) {{ seal(name, given) => {clause} }})",
                    ["u.pin", "u.name"][self.0.n(2)],
                    self.step(d),
                    self.step(d)
                )
            }
            26 => format!(
                "{{ let {f}: List<fn() -> Unit / {DOES}> = [fn() => {{ {}; Log.info(\"\") }}, fn() => {{ {}; Log.info(\"\") }}]; Option.withDefault(List.get({f}, {}), fn() => Log.info(\"\"))() }}",
                self.step(d),
                self.step(d),
                ["0", "u.id - 6", "Text.length(u.pin) - 4"][self.0.n(3)]
            ),
            0 => format!("(if {} {{ {} }} else {{ {} }})", self.asks(d), self.step(d), self.step(d)),
            1 => format!("{{ let _ = {} {} {{ {}; {} }}; () }}", self.asks(d), ["&&", "||"][self.0.n(2)], self.step(d), self.asks(d)),
            2 => format!("(match {} {{ Some({x}) => {}, None => {} }})", self.some(d), self.step(d), self.step(d)),
            3 => format!("when({}, fn() => {})", self.asks(d), self.step(d)),
            4 => format!("say({})", self.asks(d)),
            5 => format!("{{ List.map({}, fn({x}: Int) => {}); () }}", self.many(), self.step(d)),
            6 => format!("{{ Option.map({}, fn({x}) => {}); () }}", self.some(d), self.step(d)),
            7 => format!("{{ let {f} = if {} {{ fn() => {{ {}; Log.info(\"\") }} }} else {{ fn() => {} }}; {f}() }}", self.asks(d), self.step(d), self.step(d)),
            8 => format!("{{ let {f} = pick({}, fn() => {{ {}; Log.info(\"\") }}, fn() => {}); {f}() }}", self.asks(d), self.step(d), self.step(d)),
            9 => format!("{{ let {f} = fn() => {}; if {} {{ {f}() }} else {{ () }} }}", self.step(d), self.asks(d)),
            10 => format!("{{ first({}, 0, fn({x}: Int) => {{ {}; {} }}); () }}", self.many(), self.step(d), self.asks(d)),
            11 => {
                let some = self.some(d);
                format!("{{ let {f} = fn() => {{ let {x} = {}; {}; Some({x}) }}; {f}(); () }}", self.stops(&some, d), self.step(d))
            }
            12 => {
                let need = format!("need({})", self.asks(d));
                format!("{{ let {f} = fn() => {{ let {x} = {}; {}; Ok({x}) }}; {f}(); () }}", self.stops(&need, d), self.step(d))
            }
            13 => format!("start(Kit {{ run: fn() => {}, n: 1 }})", self.step(d)),
            14 => format!("(if {} {{ start(Kit {{ run: fn() => {}, n: 1 }}) }} else {{ () }})", self.asks(d), self.step(d)),
            15 => format!(
                "(if {} {{ Kit {{ run: fn() => {{ {}; Log.info(\"\") }}, n: 1 }} }} else {{ Kit {{ run: fn() => (), n: 2 }} }}).run()",
                self.asks(d),
                self.step(d)
            ),
            16 => format!(
                "(handle {{ let {x} = Ask.ask(); {}; if {x} > 1 {{ {} }} else {{ () }} }} with Ask {{ ask() => {{ {}; resume(if {} {{ 1 }} else {{ 2 }}) }} }})",
                self.step(d),
                self.step(d),
                self.step(d),
                self.asks(d)
            ),
            17 => format!("(handle {{ Tell.tell(\"\"); {} }} with Tell {{ tell({x}) => if {} {{ resume(()) }} else {{ () }} }})", self.step(d), self.asks(d)),
            18 => format!(
                "(handle {{ if {} {{ Tell.tell(\"\") }} else {{ () }}; {} }} with Tell {{ tell({x}) => {{ {}; resume(()) }} }})",
                self.asks(d),
                self.step(d),
                self.step(d)
            ),
            19 => format!(
                "(handle {{ Tell.tell(\"\"); Tell.tell(\"\") }} with Tell({f} = 0) {{ tell({x}) => {{ if {f} > 0 {{ {} }} else {{ () }}; resume((), if {} {{ 1 }} else {{ 0 }}) }} }})",
                self.step(d),
                self.asks(d)
            ),
            20 => format!(
                "(match catch(fn() => {{ if {} {{ Fail.fail(\"\") }} else {{ () }}; {} }}) {{ Ok({x}) => {}, Err({f}) => {} }})",
                self.asks(d),
                self.step(d),
                self.step(d),
                self.step(d)
            ),
            21 => format!("{{ let {f} = call(fn() => if {} {{ Log.info }} else {{ fn(t: Text) => () }}); {f}({}) }}", self.asks(d), self.text(d)),
            22 => format!("{{ let {x} = if {} {{ \"a\" }} else {{ \"b\" }}; {} }}", self.asks(d), self.step(d)),
            _ => format!("{{ {}; {} }}", self.step(d), self.step(d)),
        }
    }

    /// Going on only if there is something, maybe only where a decision looks for it.
    fn stops(&mut self, some: &str, d: usize) -> String {
        match self.0.n(3) {
            0 => format!("(if {} {{ {some}? }} else {{ 1 }})", self.asks(d)),
            _ => format!("{some}?"),
        }
    }

    /// Handlers that go on after `resume`, once the rest of the code has run. Any of them may end the function early, and
    /// then those that still wait don't go on. Few things in there are about a secret, so that not all of it is refused.
    fn waits(&mut self, d: usize) -> String {
        let [f, x, r, s] = [0; 4].map(|_| self.0.name());
        let step = |me: &mut Self| if me.0.n(4) == 0 { me.step(d) } else { format!("Log.info(\"{}\")", me.0.name()) };
        let some = |me: &mut Self| match me.0.n(6) {
            0 => "Text.toInt(u.pin)".to_string(),
            1 => me.some(d),
            _ => "Some(1)".into(),
        };
        let stop = |me: &mut Self| {
            let some = if me.0.n(3) == 0 { s.clone() } else { some(me) };
            me.stops(&some, d)
        };
        let [enter, leave] = [0; 2].map(|_| match self.0.n(8) {
            0 => format!("{{ {}; resume(()) }}", step(self)),
            1 => format!("{{ {}; Some(3) }}", stop(self)),
            2 => format!("resume((), {})", some(self)),
            3 => format!("{{ let {r} = resume(()); {r}?; {}; {r} }}", step(self)),
            4 => format!("{{ let {r} = resume((), {}); {}; {r} }}", some(self), step(self)),
            _ => format!("{{ let {r} = resume(()); {}; {}; {r} }}", step(self), stop(self)),
        });
        let ends = if self.0.n(4) == 0 { format!(", return({r}) => {{ {}; {r} }}", stop(self)) } else { String::new() };
        format!(
            "{{ let {f} = fn() => {{ let {x} = handle {{ Work.enter(); {}; Work.leave(); {} }} with Work({s} = {}) {{ enter() => {enter}, leave() => {leave}{ends} }}; {}; {x} }}; {f}(); () }}",
            step(self),
            some(self),
            some(self),
            step(self)
        )
    }

    /// What a handler of the environment's effect does with what may be a secret where it is asked.
    /// `about`: a question about that, `answers`: what it may resume with, `f`: its state.
    fn clause(&mut self, d: usize, f: &str, about: &str, answers: [&str; 2]) -> String {
        let [yes, no] = answers;
        match self.0.n(8) {
            0 => format!("resume(if {about} {{ {yes} }} else {{ {no} }}, {f} + 1)"),
            1 => format!("resume({no}, if {about} {{ 1 }} else {{ 0 }})"),
            2 => format!("if {about} {{ resume({yes}) }} else {{ resume({no}) }}"),
            3 => format!("if {about} {{ resume({yes}) }} else {{ () }}"),
            4 => format!("{{ if {about} {{ {} }} else {{ () }}; resume({no}) }}", self.step(d)),
            5 => format!("{{ if {f} > 0 {{ {} }} else {{ () }}; resume({yes}, {f} + 1) }}", self.step(d)),
            6 => format!("{{ {}; resume(if {} {{ {yes} }} else {{ {no} }}) }}", self.step(d), self.asks(d)),
            _ => format!("resume({no})"),
        }
    }

    fn program(&mut self) -> String {
        let d = 1 + self.0.n(3);
        let (step, asks) = (self.step(d), self.asks(2));
        let step = format!("Table.put(users, \"a\", one()); Table.put(users, \"b\", u); {step}; kept()");
        match self.0.n(6) {
            0 => format!("fn go(u: User): Bool / {DOES} {{ {step}; {asks} }}"),
            // What it gives back may be secret, but not what it logs.
            2 | 3 => format!("fn go(u: User): Bool @Secret / {DOES} {{ {step}; u.pin == \"4711\" || {asks} }}"),
            1 => {
                let some = self.some(1);
                format!("fn go(u: User): Option<Int> / {DOES} {{ let n = {}; {step}; Some(1) }}", self.stops(&some, 1))
            }
            _ => format!("fn go(u: User): Unit / {DOES} {{ {step} }}"),
        }
    }
}

#[tokio::test]
async fn no_accepted_program_shows_what_a_secret_is() {
    let (seed, count) = (of("LABELS_SEED", 1), of("LABELS_COUNT", 300));
    let (mut wrong, mut refused, mut asked) = (vec![], 0, 0);
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, DECIDES).await.unwrap();
    for i in 0..count {
        let src = Decider(Gen { seed: seeded(seed + i), names: 0, of: Of::Labelled }).program();
        let about = src.contains("pin") || src.contains("one()");
        match edit(&mut cb, &src).await {
            Ok(()) => {
                let (mut a, mut b) = (run(&mut cb, &["one", "go"]).await, run(&mut cb, &["two", "go"]).await);
                if src.contains("): Bool @Secret") {
                    // What comes last is what it gives back.
                    for out in [&mut a, &mut b].into_iter().flatten() {
                        out.truncate(out.rfind(' ').unwrap());
                    }
                }
                asked += u64::from(about);
                if a != b {
                    wrong.push(format!("SHOWN {src}\n    {a:?}\n    {b:?}"));
                }
            }
            Err(e) if about && ["S0340", "S0341", "S0343", "S0345", "S0347", "S0348"].iter().any(|c| e.contains(c)) => refused += 1,
            // `a && a`, which a lint is against, and two functions in one place that don't do the same.
            Err(e) if e.contains("eq_op") || e.contains("S0403") => {}
            Err(e) => wrong.push(format!("REFUSED {src}\n    {e}")),
        }
    }
    println!("{refused} of {count} refused, {asked} accepted that ask about a secret, {} wrong", wrong.len());
    wrong.sort_by_key(|w| w.len());
    assert!(wrong.is_empty(), "{}", wrong[..wrong.len().min(8)].join("\n\n"));
    assert!(refused > count / 5 && asked > count / 20, "it tries too little");
}

const GENERIC: &str = r#"
type User = { name: Text, pin: Int @Secret }
fn one(): User { User { name: "Ann", pin: 4711 } }
fn two(): User { User { name: "Ann", pin: 4712 } }
trait Same<a> { fn same(x: a, y: a): Bool }
trait Tell<a> { fn tell(x: a, y: a): Text }
trait Kit<a> { fn kit(): fn(a, a) -> Bool }
trait Mark<a> { fn mark(x: a, y: a): Unit / {Log} }
trait Give<a> { fn give(x: a, y: a): a }
trait From<a> { fn from(u: User): a }
trait New<a> { fn new(n: Int): a }
impl Same<User> { fn same(x: User, y: User): Bool { x.name == y.name } }
impl Tell<User> { fn tell(x: User, y: User): Text { x.name } }
impl Kit<User> { fn kit(): fn(User, User) -> Bool { fn(x: User, y: User) => x.name == y.name } }
impl Mark<User> { fn mark(x: User, y: User): Unit / {Log} { Log.info(x.name) } }
impl Give<User> { fn give(x: User, y: User): User { x } }
impl From<User> { fn from(u: User): User { u } }
impl New<User> { fn new(n: Int): User { User { name: "Ann", pin: n } } }
fn is<a: Eq>(x: a, y: a): Bool { x == y }
fn json<a: Encode>(x: a): Text { Json.encode(x) }
fn work<a>(x: a): Text / {Derive} { "x" }
fn keyOf<a>(x: a): Text { Derived.key(Derived.of(work, x)) }
"#;

/// Every type has the first five. The others are those of `GENERIC`.
const TRAITS: [&str; 12] = ["Eq", "Order", "Hash", "Show", "Encode", "Same", "Tell", "Kit", "Mark", "Give", "From", "New"];

type Bounds = BTreeSet<&'static str>;

#[derive(Clone, PartialEq)]
enum Ty {
    /// The type parameter `a`.
    Param,
    User,
    Int,
    List(Box<Ty>),
    /// A type of the program, such as `T0<a>`: it holds an `a`, something made of that as `more`, and a number that
    /// everyone may know.
    Own(usize, Box<Ty>),
}

impl Ty {
    /// The same with `a` for the type parameter.
    fn of(&self, a: &Ty) -> Ty {
        match self {
            Ty::Param => a.clone(),
            Ty::User | Ty::Int => self.clone(),
            Ty::List(t) => Ty::List(Box::new(t.of(a))),
            Ty::Own(i, t) => Ty::Own(*i, Box::new(t.of(a))),
        }
    }
}

impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Ty::Param => write!(f, "a"),
            Ty::User => write!(f, "User"),
            Ty::Int => write!(f, "Int"),
            Ty::List(t) => write!(f, "List<{t}>"),
            Ty::Own(i, t) => write!(f, "T{i}<{t}>"),
        }
    }
}

/// Generic types with impls of their own, and generic functions, which compare what they hold and say what that is in
/// every way there is.
struct Generics {
    g: Gen,
    /// What each of the types holds as `more`.
    types: Vec<Ty>,
    /// The impls that the types have of their own, and what these ask of `a`. None: it isn't written yet.
    impls: BTreeMap<(usize, &'static str), Option<Bounds>>,
    /// What the functions `g0`, `g1`, ... ask of `a`. Every other one gives back a function that compares.
    fns: Vec<Bounds>,
    /// What is in scope, and what the code asks of `a` so far.
    vars: Vec<(String, Ty)>,
    asked: Bounds,
}

impl Generics {
    fn new(seed: u64) -> Generics {
        let mut g = Gen { seed: seeded(seed), names: 0, of: Of::Labelled };
        let a = || Box::new(Ty::Param);
        let more = |g: &mut Gen, i: usize| match g.n(4) {
            0 => Ty::Int,
            1 => Ty::List(a()),
            2 if i > 0 => Ty::Own(g.n(i), a()),
            _ => Ty::Param,
        };
        let types = (0..3).map(|i| more(&mut g, i)).collect();
        let impls = (0..3).flat_map(|i| TRAITS.map(|t| (i, t))).filter(|_| g.n(2) == 0).map(|at| (at, None)).collect();
        Generics { g, types, impls, fns: vec![], vars: vec![], asked: Bounds::new() }
    }

    /// What `a` has to have for a value of type `t` to have all of `traits`, if it can.
    fn needs(&self, traits: &Bounds, t: &Ty) -> Option<Bounds> {
        traits.iter().map(|b| self.needs_one(b, t)).try_fold(Bounds::new(), |all, b| Some(&all | &b?))
    }

    fn needs_one(&self, trait_: &'static str, t: &Ty) -> Option<Bounds> {
        let derived = TRAITS[..5].contains(&trait_);
        match t {
            Ty::Param => Some([trait_].into()),
            Ty::User => Some(Bounds::new()),
            Ty::Int => derived.then(Bounds::new),
            Ty::List(t) => self.needs_one(trait_, t).filter(|_| derived),
            Ty::Own(i, a) => match self.impls.get(&(*i, trait_)) {
                Some(asks) => self.needs(asks.as_ref()?, a),
                None if derived => Some(&self.needs_one(trait_, a)? | &self.needs_one(trait_, &self.types[*i].of(a))?),
                None => None,
            },
        }
    }

    /// Whether `t` has all of `traits`. The code asks for what that takes.
    fn has(&mut self, traits: Bounds, t: &Ty) -> bool {
        let needs = self.needs(&traits, t);
        let has = needs.is_some();
        self.asked.extend(needs.into_iter().flatten());
        has
    }

    /// A value of type `t` that is made of the `a` that `x` is.
    fn make(&self, t: &Ty, x: &str, n: usize) -> String {
        match t {
            Ty::Int => "1".into(),
            Ty::List(t) => format!("[{}]", self.make(t, x, n)),
            Ty::Own(i, t) => {
                let it = self.make(t, x, n);
                format!("(T{i} {{ it: {it}, n: {n}, more: {} }})", self.make(&self.types[*i], &it, n))
            }
            _ => x.into(),
        }
    }

    /// Two values of one type.
    fn two(&mut self) -> (String, String, Ty) {
        let (mut x, mut t) = self.vars[self.g.n(self.vars.len())].clone();
        let like: Vec<String> = self.vars.iter().filter(|(_, u)| *u == t).map(|(y, _)| y.clone()).collect();
        let mut y = like[self.g.n(like.len())].clone();
        for _ in 0..self.g.n(3) {
            let n = 1 + self.g.n(2);
            (x, y, t) = match (self.g.n(5), &t) {
                (0 | 1, Ty::Own(_, a)) => (format!("{x}.it"), format!("{y}.it"), (**a).clone()),
                (2, Ty::Own(i, a)) => (format!("{x}.more"), format!("{y}.more"), self.types[*i].of(a)),
                (3, t) if self.has(["Give"].into(), &t.clone()) => (format!("Give.give({x}, {y})"), y, t.clone()),
                (how, _) => {
                    let a = Box::new(Ty::Param);
                    let of = if how == 0 { Ty::List(a) } else { Ty::Own(self.g.n(self.types.len()), a) };
                    (self.make(&of, &x, 1), self.make(&of, &y, n), of.of(&t))
                }
            };
        }
        (x, y, t)
    }

    /// Whether two values are the same, or something like that, by one of the traits.
    fn by(&mut self, trait_: &str, x: &str, y: &str, t: &Ty) -> String {
        match (trait_, self.g.n(2)) {
            ("Eq", 0) => format!("{x} == {y}"),
            ("Eq", _) => format!("is({x}, {y})"),
            ("Order", 0) => format!("{x} < {y}"),
            ("Order", _) => format!("Order.compare({x}, {y}) == Equal"),
            ("Hash", _) => format!("Hash.hash({x}) == Hash.hash({y})"),
            ("Show", _) => format!("Show.show({x}) == Show.show({y})"),
            ("Encode", _) => format!("json({x}) == json({y})"),
            ("Same", _) => format!("Same.same({x}, {y})"),
            ("Tell", _) => format!("Tell.tell({x}, {y}) == \"a\""),
            ("Kit", _) => format!("{{ let f: fn({t}, {t}) -> Bool = Kit.kit(); f({x}, {y}) }}"),
            _ => "true".into(),
        }
    }

    fn asks(&mut self) -> String {
        loop {
            let (x, y, t) = self.two();
            match self.g.n(13) {
                n @ 0..8 if self.has([TRAITS[n]].into(), &t) => return self.by(TRAITS[n], &x, &y, &t),
                8 => return format!("keyOf({x}) == keyOf({y})"),
                9 => return ["true", "false"][self.g.n(2)].into(),
                10.. if !self.fns.is_empty() => {
                    let i = self.g.n(self.fns.len());
                    if self.has(self.fns[i].clone(), &t) {
                        return self.call(i, &x, &y, &t);
                    }
                }
                _ => {}
            }
        }
    }

    fn call(&self, i: usize, x: &str, y: &str, t: &Ty) -> String {
        if i.is_multiple_of(2) { format!("g{i}({x}, {y})") } else { format!("{{ let f: fn({t}, {t}) -> Bool = g{i}(); f({x}, {y}) }}") }
    }

    /// A text that says something about two values.
    fn says(&mut self) -> String {
        loop {
            let (x, y, t) = self.two();
            match self.g.n(7) {
                0 if self.has(["Encode"].into(), &t) => return format!("json({x})"),
                1 if self.has(["Tell"].into(), &t) => return format!("Tell.tell({x}, {y})"),
                2 if self.has(["Show"].into(), &t) => return format!("Show.show({x})"),
                3 => return format!("keyOf({x})"),
                4 if matches!(t, Ty::Own(..)) => return format!("Int.toText({x}.n)"),
                5.. => return format!("(if {} {{ \"a\" }} else {{ \"b\" }})", self.asks()),
                _ => {}
            }
        }
    }

    fn does(&mut self) -> String {
        let (x, y, t) = self.two();
        if self.g.n(2) == 0 && self.has(["Mark"].into(), &t) { format!("Mark.mark({x}, {y})") } else { format!("Log.info({})", self.says()) }
    }

    /// `<a: ..>` with what the code asks for that was written since the last time.
    fn bounds(&mut self) -> (String, Bounds) {
        let asked = std::mem::take(&mut self.asked);
        let bounds: Vec<&str> = asked.iter().copied().collect();
        (if bounds.is_empty() { "<a>".into() } else { format!("<a: {}>", bounds.join(" + ")) }, asked)
    }

    /// The impl of `trait_` for the type `i`.
    fn own(&mut self, i: usize, trait_: &'static str) -> (String, Bounds) {
        self.asked.clear();
        let t = Ty::Own(i, Box::new(Ty::Param));
        let one = matches!(trait_, "Hash" | "Show" | "Encode");
        self.vars = ["x", "y"][..if one { 1 } else { 2 }].iter().map(|x| (x.to_string(), t.clone())).collect();
        let method = match trait_ {
            "Eq" => format!("eq(x: {t}, y: {t}): Bool {{ {} }}", self.asks()),
            "Order" => format!("compare(x: {t}, y: {t}): Ordering {{ if {} {{ Equal }} else {{ Less }} }}", self.asks()),
            "Hash" => format!("hash(x: {t}): Int {{ if {} {{ 1 }} else {{ 2 }} }}", self.asks()),
            "Show" => format!("show(x: {t}): Text {{ {} }}", self.says()),
            "Encode" => format!("encode(x: {t}): Json {{ Json.from({}) }}", self.says()),
            "Same" => format!("same(x: {t}, y: {t}): Bool {{ {} }}", self.asks()),
            "Tell" => format!("tell(x: {t}, y: {t}): Text {{ {} }}", self.says()),
            "Kit" => format!("kit(): fn({t}, {t}) -> Bool {{ fn(x: {t}, y: {t}) => {} }}", self.asks()),
            "Mark" => format!("mark(x: {t}, y: {t}): Unit / {{Log}} {{ {} }}", self.does()),
            "Give" if self.g.n(3) == 0 => format!("give(x: {t}, y: {t}): {t} {{ if {} {{ x }} else {{ y }} }}", self.asks()),
            "Give" => {
                self.asked.insert(trait_);
                format!("give(x: {t}, y: {t}): {t} {{ T{i} {{ ..x, it: Give.give(x.it, y.it) }} }}")
            }
            _ => {
                self.vars = vec![("x".into(), Ty::Param), ("y".into(), Ty::Param)];
                self.asked.insert(trait_);
                let (name, param, of) = if trait_ == "From" { ("from", "u: User", ["u", "two()"]) } else { ("new", "n: Int", ["n", "4712"]) };
                let [x, y] = of.map(|v| format!("let v: a = {trait_}.{name}({v}); v"));
                let (made, asks) = (self.make(&t, "x", 1), self.asks());
                format!("{name}({param}): {t} {{ let x = {{ {x} }}; let y = {{ {y} }}; T{i} {{ ..{made}, n: if {asks} {{ 1 }} else {{ 2 }} }} }}")
            }
        };
        let (bounds, asked) = self.bounds();
        (format!("impl{bounds} {trait_}<{t}> {{ fn {method} }}\n"), asked)
    }

    fn function(&mut self) -> (String, Bounds) {
        self.asked.clear();
        self.vars = vec![("x".into(), Ty::Param), ("y".into(), Ty::Param)];
        let (i, asks) = (self.fns.len(), self.asks());
        let (bounds, asked) = self.bounds();
        let code =
            if i.is_multiple_of(2) { format!("(x: a, y: a): Bool {{ {asks} }}") } else { format!("(): fn(a, a) -> Bool {{ fn(x: a, y: a) => {asks} }}") };
        (format!("fn g{i}{bounds}{code}\n"), asked)
    }

    /// It logs something about the user that it gets and another one, mostly by one of the impls or functions.
    fn go(&mut self) -> String {
        self.vars = vec![("u".into(), Ty::User), ("two()".into(), Ty::User)];
        let own: Vec<(usize, &'static str)> = self.impls.keys().copied().collect();
        let (n, i, j) = (self.g.n(own.len() + self.fns.len() + 8), self.g.n(self.types.len()), 1 + self.g.n(2));
        let of = |i: usize, t: Ty| Ty::Own(i, Box::new(t));
        let user = if self.g.n(3) == 0 { of(i, Ty::User) } else { Ty::User };
        let values = |me: &Generics, t: &Ty| (me.make(t, "u", 1), me.make(t, "two()", j));
        let mut does = None;
        if let Some((i, trait_)) = own.get(n) {
            let t = of(*i, user);
            let (x, y) = values(self, &t);
            does = self.has([*trait_].into(), &t).then(|| match *trait_ {
                "Mark" => format!("Mark.mark({x}, {y})"),
                "Tell" => format!("Log.info(Tell.tell({x}, {y}))"),
                "Show" => format!("Log.info(Show.show({x}))"),
                "Encode" => format!("Log.info(json({x}))"),
                "Give" => format!("Log.info(Int.toText(Give.give({x}, {y}).n))"),
                "From" => format!("let v: {t} = From.from(u); Log.info(Int.toText(v.n))"),
                "New" => format!("let v: {t} = New.new({}); Log.info(Int.toText(v.n))", ["u.pin", "4711"][self.g.n(2)]),
                _ => format!("Log.info(if {} {{ \"a\" }} else {{ \"b\" }})", self.by(trait_, &x, &y, &t)),
            });
        } else if n < own.len() + self.fns.len() {
            let i = n - own.len();
            let (x, y) = values(self, &user);
            does = self.has(self.fns[i].clone(), &user).then(|| format!("Log.info(if {} {{ \"a\" }} else {{ \"b\" }})", self.call(i, &x, &y, &user)));
        }
        let does = does.unwrap_or_else(|| self.does());
        format!("fn go(u: User): Unit / {{Log}} {{ {does} }}")
    }
}

#[tokio::test]
async fn no_accepted_generic_code_shows_what_a_secret_is() {
    const LABELS: [&str; 3] = ["S0340", "S0341", "S0348"];
    // `x == x`, which a lint is against, two functions in one place that don't do the same, and a trait that it asks `a`
    // for though only a type around it needs one.
    let harmless = |e: &str| ["eq_op", "S0403", "S0321"].iter().any(|c| e.contains(c));
    let (seed, count) = (of("LABELS_SEED", 1), of("LABELS_COUNT", 40));
    let (mut wrong, mut refused, mut own, mut ran) = (vec![], [0, 0], 0, 0);
    for i in 0..count {
        let mut g = Generics::new(seed + i);
        let types: String = g.types.iter().enumerate().map(|(i, t)| format!("type T{i}<a> = {{ it: a, n: Int, more: {t} }}\n")).collect();
        let mut src = format!("{GENERIC}{types}");
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        edit(&mut cb, &src).await.unwrap();
        let mut todo: Vec<(usize, &'static str)> = g.impls.keys().copied().collect();
        while !todo.is_empty() || g.fns.len() < 4 {
            // An impl, or a function that later ones can call. What is refused isn't there.
            let at = if todo.is_empty() || g.fns.len() < 4 && g.g.n(4) == 0 { None } else { Some(todo.swap_remove(g.g.n(todo.len()))) };
            let (code, asked) = match at {
                Some((i, trait_)) => g.own(i, trait_),
                None => g.function(),
            };
            match (edit(&mut cb, &code).await, at) {
                (Ok(()), at) => {
                    src += &code;
                    own += u64::from(at.is_some());
                    match at {
                        Some(at) => _ = g.impls.insert(at, Some(asked)),
                        None => g.fns.push(asked),
                    }
                }
                (Err(e), at) => {
                    at.and_then(|at| g.impls.remove(&at));
                    match LABELS.iter().any(|c| e.contains(c)) {
                        true => refused[0] += 1,
                        false if harmless(&e) => {}
                        false => wrong.push(format!("REFUSED {src}{code}\n    {e}")),
                    }
                }
            }
        }
        // The same when all of it is new.
        if i % 2 == 0 {
            cb = Codebase::new(Arc::new(MemoryStore::new()));
            cb.init().await.unwrap();
            edit(&mut cb, &src).await.unwrap_or_else(|e| wrong.push(format!("REFUSED {src}\n    {e}")));
        }
        for _ in 0..12 {
            let go = g.go();
            match edit(&mut cb, &go).await {
                Ok(()) => {
                    let (a, b) = (run(&mut cb, &["one", "go"]).await, run(&mut cb, &["two", "go"]).await);
                    ran += 1;
                    if a != b {
                        wrong.push(format!("SHOWN {src}{go}\n    {a:?}\n    {b:?}"));
                    }
                }
                Err(e) if LABELS.iter().any(|c| e.contains(c)) => refused[1] += 1,
                Err(e) if harmless(&e) => {}
                Err(e) => wrong.push(format!("REFUSED {src}{go}\n    {e}")),
            }
        }
    }
    println!("{own} impls, {} definitions refused, {ran} programs, {} refused, {} wrong", refused[0], refused[1], wrong.len());
    wrong.sort_by_key(|w| w.len());
    assert!(wrong.is_empty(), "{}", wrong[..wrong.len().min(4)].join("\n\n"));
    assert!(own > 5 * count && refused[0] > count && ran > 2 * count && refused[1] > 2 * count, "it tries too little");
}

/// The checker can't read a plan that code writes itself, so the runtime looks for the labels.
#[test]
fn no_plan_asks_about_a_secret_field() {
    let rows = r#"
opaque type Token = { raw: Text @Secret } for token
fn token(raw: Text): Token { Token { raw } }
opaque type Pass = Pass(Token) for pass
fn pass(raw: Text): Pass { Pass(token(raw)) }
type Key = { id: Int, text: Text }
type Row = { by: Text, email: Text @Personal, pin: Option<Text> @Secret, key: Key @Secret, old: Key, token: Token, pass: Option<Pass> }
table rows: Table<Int, Row>
fn found(plan: Text): List<Int> / {Db} {
  let key = Key { id: 1, text: "k" };
  let plan = Option.withDefault(Json.parse(plan), Json.from(()));
  Table.put(rows, 1, Row { by: "ann", email: "ann@x.example", pin: Some("4711"), key, old: key, token: token("t"), pass: Some(pass("t")) });
  [List.length(Table.query(rows, plan)), Table.queryCount(rows, plan)]
}
"#;
    let eq = |path: &str, value: &str| format!(r#"{{ "op": "eq", "path": {path}, "value": {value} }}"#);
    let whose = |cond: String| format!(r#"{{ "cond": {cond} }}"#);
    let by = |path: &str| format!(r#"{{ "order": [{{ "path": ["by"] }}, {{ "path": {path} }}] }}"#);
    let ask = |plan: &String| format!("{rows}\nfn go(): List<Int> / {{Db}} {{ found({plan:?}) }}\n");
    for plan in [whose(eq(r#"["by"]"#, "\"ann\"")), whose(eq(r#"["email"]"#, "\"ann@x.example\"")), whose(eq(r#"["old", "id"]"#, "1")), by(r#"["email"]"#)] {
        check(&ask(&plan), &[("go", "[1, 1]")]);
    }
    for (plan, field) in [
        (whose(eq(r#"["pin"]"#, "\"4711\"")), "pin"),
        (whose(r#"{ "op": "startsWith", "path": ["key", "text"], "value": "k" }"#.into()), "key.text"),
        (whose(r#"{ "op": "in", "path": ["key", "id"], "values": [1, 2] }"#.into()), "key.id"),
        (whose(eq(r#"["token"]"#, "\"t\"")), "token"),
        (whose(eq(r#"["token", "raw"]"#, "\"t\"")), "token.raw"),
        (whose(eq(r#"["pass"]"#, "\"t\"")), "pass"),
        (whose(format!(r#"{{ "op": "or", "args": [{}, {{ "op": "not", "args": [{}] }}] }}"#, eq(r#"["by"]"#, "\"ann\""), eq(r#"["pin"]"#, "null"))), "pin"),
        (by(r#"["pin"]"#), "pin"),
        (by(r#"["token"]"#), "token"),
    ] {
        let why = format!(
            "query plan refused: `.{field}` holds `@Secret` data, and which rows come back would say what that is: look for a hash of it, in a field of its own"
        );
        check_stops(&ask(&plan), &[("go", &why)]);
    }
}
