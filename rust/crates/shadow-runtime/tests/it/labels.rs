//! Labels hold when code runs. Random programs take one text through functions, records, effects
//! and libraries' helpers, in ever other orders, and log it, send it or give it back at the end. None
//! that is accepted gets a labelled text there, and the same programs are fine with a public one.
//! Others answer requests with values that hold secrets, in types that say themselves what they give
//! out. None that is accepted answers with one.
//!
//! `LABELS_SEED` and `LABELS_COUNT` run others and more of them.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::FrozenDefs;
use shadow_runtime::{Defs, Runtime, RuntimeOptions, TestHandler, to_json};
use shadow_store::MemoryStore;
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
fn logger<a: Encode>(): fn(a) -> Unit / {Log} { fn(x) => Log.info(Json.encode(x)) }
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
        let told: Vec<String> = rt.events().iter().map(|e| e.args.iter().map(|a| to_json(a).to_string()).collect()).collect();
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
                (Err(e), Of::Labelled) if ["S0340", "S0341", "S0342", "S0343", "S0345", "S0346"].iter().any(|c| e.contains(c)) => refused += 1,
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
