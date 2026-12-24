//! A built-in pays for the size of everything it is given, not only of what it is mostly for: the
//! name of a header can be as long as a page.
//!
//! The programs come from the table of built-ins, so a new one is held to this too. Each calls one
//! built-in with one argument large and the others small. What it takes is compared for two sizes.

use crate::common::load_with;
use shadow_core::ast::Type;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const HELPERS: &str = r#"
type big.Rec = { name: Text }
type big.Loop = { me: big.Loop }
fn big.text(n: Int): Text { std.Text.repeat("abcdefgh", n / 8) }
fn big.texts(n: Int): List<Text> { List.append(List.map(List.range(0, n / 20), fn(i: Int) => "x" ++ Int.toText(i)), big.text(n)) }
fn big.sites(n: Int): List<Text> { List.map(List.range(0, n), fn(i: Int) => "https://s" ++ Int.toText(i) ++ ".example") }
fn big.json(n: Int): Json { Json.object(big.texts(n), List.map(big.texts(n), Json.from)) }
fn big.page(n: Int): Html<Text> { <ul>{List.map(big.texts(n), fn(t: Text) => <li>{t}</li>)}</ul> }
fn big.request(n: Int): Request {
  let r = Request.post("/?" ++ Text.join(big.texts(n), "=v&")) |> Request.withFormField("a", big.text(n));
  let all = List.fold(big.texts(n), r, fn(r: Request, t: Text) => Request.withFile(Request.withParam(Request.withHeader(r, t, "v"), t, "v"), t, "a.txt", "text/plain", "hi"));
  all |> Request.withHeader("cookie", std.Text.repeat("a=b; ", n / 5)) |> Request.withHeader("authorization", "Bearer " ++ big.text(n))
}
fn big.answer(n: Int): Response { List.fold(big.texts(n), Response.ok(big.text(n)), fn(r: Response, t: Text) => Response.withHeader(r, t, "v")) }
fn big.hello(r: Request): Response { Response.ok("hi") }
fn big.guard(r: Request): Result<Unit, Response> { Ok(()) }
fn big.pass(r: Request, next: fn(Request) -> Response): Response { next(r) }
fn big.routes(n: Int): List<Route> { List.map(big.texts(n), fn(t: Text) => Route.get("/" ++ t, big.hello)) }
fn big.router(n: Int): Router { List.fold(List.range(0, n / 20), Router.routes(big.routes(n)), fn(r: Router, i: Int) => Router.layer(r, big.pass)) }
fn big.path(n: Int): Field<big.Loop, big.Loop> { List.fold(List.range(0, n / 20), .me, fn(p: Field<big.Loop, big.Loop>, i: Int) => Field.then(.me, p)) }
fn big.cors(origins: List<Text>): Cors { Cors { origins: origins, methods: ["GET"], headers: [], credentials: false, maxAge: 60 } }
fn big.framed(by: List<Text>): SecurityHeaders { SecurityHeaders { hsts: 0, frameAncestors: by, referrerPolicy: "no-referrer" } }
fn big.upload(t: Text): Upload { match Request.file(Request.withFile(Request.post("/"), "f", "a.png", "image/png", t), "f") { Some(u) => u, None => big.upload(t ++ "a") } }
fn big.times(k: Int, f: fn(Int) -> Bool): Int { List.fold(List.range(0, k), 0, fn(a: Int, i: Int) => if f(i) { a + 1 } else { a }) }
"#;

/// A small value of each type, and a large one of the size `n` where there can be one.
const VALUES: &[(&str, &str, &str)] = &[
    ("Int", "3", ""),
    ("Bool", "true", ""),
    ("Unit", "()", ""),
    ("Text", "\"ab\"", "big.text(n)"),
    ("Bytes", "Bytes.fromText(\"ab\")", "Bytes.fromText(big.text(n))"),
    ("Json", "Json.from(1)", "big.json(n)"),
    ("List<Int>", "[1, 2]", "List.range(0, n)"),
    ("List<Text>", "[\"a\", \"b\"]", "big.texts(n)"),
    ("List<Bytes>", "[Bytes.fromText(\"ab\")]", "List.map(big.texts(n), Bytes.fromText)"),
    ("List<Json>", "[Json.from(1)]", "[big.json(n)]"),
    ("Option<Text>", "Some(\"ab\")", "Some(big.text(n))"),
    ("Secret<Text>", "Secret.wrap(\"ab\")", "Secret.wrap(big.text(n))"),
    ("Request", "Request.get(\"/\")", "big.request(n)"),
    ("Response", "Response.ok(\"hi\")", "big.answer(n)"),
    ("HttpError", "HttpError.badRequest(\"no\")", "HttpError.badRequest(big.text(n))"),
    ("Html<Text>", "<b>x</b>", "big.page(n)"),
    ("Html<Never>", "<b>x</b>", "<b>{big.text(n)}</b>"),
    ("List<Html<Text>>", "[<b>x</b>]", "List.map(big.texts(n), fn(t: Text) => <li>{t}</li>)"),
    ("List<Attribute<Text>>", "[Html.attr(\"id\", \"v\")]", "List.map(big.texts(n), fn(t: Text) => Html.attr(t, t))"),
    ("Router<Unit>", "big.router(1)", "big.router(n)"),
    ("List<Router<Unit>>", "[big.router(1)]", "[big.router(n)]"),
    ("List<Route<Unit>>", "big.routes(1)", "big.routes(n)"),
    ("fn(Request) -> Response", "big.hello", ""),
    ("fn(Request) -> Result<Unit, Response>", "big.guard", ""),
    ("Limits", "Limits { body: 3 }", ""),
    ("RateRule", "RateRule { key: \"a\", perMinute: 1, burst: 1 }", ""),
    ("Cors", "big.cors([\"https://a.example\"])", "big.cors(big.sites(n))"),
    ("SecurityHeaders", "big.framed([\"none\"])", "big.framed(big.sites(n))"),
    ("Auth", "Auth.bearer(Secret.wrap(\"a\"))", "Auth.bearer(Secret.wrap(big.text(n)))"),
    ("CookieOptions", "Cookie.defaults()", ""),
    ("EventDecoder", "EventDecoder.new()", "EventDecoder.feed(EventDecoder.new(), Bytes.fromText(\"data: \" ++ big.text(n))).decoder"),
    ("Upload", "big.upload(\"a\")", "big.upload(big.text(n))"),
    ("Field<big.Rec, Text>", ".name", ""),
    ("Field<big.Loop, big.Loop>", ".me", "big.path(n)"),
    ("big.Rec", "big.Rec { name: \"a\" }", "big.Rec { name: big.text(n) }"),
];

/// Where not any value of the type will do: the built-in, which argument, a small and a large one.
const VALID: &[(&str, usize, &str, &str)] = &[
    ("HttpError.new", 1, "400", ""),
    ("Response.bytes", 1, "200", ""),
    ("Response.error", 1, "400", ""),
    ("Response.html", 1, "200", ""),
    ("Response.json", 1, "200", ""),
    ("Response.redirectWith", 1, "302", ""),
    ("Response.stream", 1, "200", ""),
    ("Response.text", 1, "200", ""),
    ("Sub.every", 1, "1000", ""),
    ("Request.decode", 1, "Request.get(\"/\")", "Request.withBody(Request.post(\"/\"), big.text(n))"),
    ("Request.json", 1, "Request.get(\"/\")", "Request.withBody(Request.post(\"/\"), big.text(n))"),
    ("Layer.sameOrigin", 1, "[\"https://a.example\"]", "big.sites(n)"),
    ("Router.images", 2, "[\"https://a.example\"]", "big.sites(n / 20)"),
    ("Router.nest", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.any", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.delete", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.get", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.patch", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.post", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    ("Route.put", 1, "\"/ab\"", "\"/\" ++ big.text(n)"),
    // These are never large: a name of a few characters, or at most 32 topics.
    ("Response.binarySocket", 1, "[\"a\"]", ""),
    ("Response.binarySocketWith", 1, "[\"a\"]", ""),
    ("Response.events", 1, "[\"a\"]", ""),
    ("Response.file", 1, "std.Text.repeat(\"a\", 64)", ""),
    ("Response.namedEvents", 1, "[\"a\"]", ""),
    ("Response.socket", 1, "[\"a\"]", ""),
    ("Response.socketWith", 1, "[\"a\"]", ""),
    ("Crypto.verify", 1, "\"ed25519\"", ""),
    ("Secrets.deriveHmac", 1, "\"sha256\"", ""),
    ("Sub.task", 1, "\"a\"", ""),
    ("Sub.topic", 1, "\"a\"", ""),
];

/// They are given functions to run, pictures, tables, or what a call before them made.
const NOT_HERE: &str = "
    catch Task.all Task.race Asset. Derived. Image. Island. Table. Records.
    Field.attach Field.attributes Field.values Request.fileBytes";

/// The size of these arguments has nothing to do with the work: the built-in keeps them as they
/// are, looks at a part, or stops where the other argument ends.
const KEPT: &str = "
    ==#1 ==#2 !=#1 !=#2 <#1 <#2 <=#1 <=#2 >#1 >#2 >=#1 >=#2
    Auth.basic#2 Auth.bearer#1 Auth.header#2 Auth.query#2
    Bytes.get#1 Bytes.readInt#1 Bytes.readUint#1 Bytes.size#1 Bytes.slice#1
    Crypto.hash#1 Crypto.hmac#1 Crypto.pbkdf2#1 Crypto.pbkdf2#2 Crypto.pbkdf2#3
    Crypto.verify#2 Crypto.verify#4
    Field.get#2 Field.path#1 Field.set#2 Field.set#3 Field.update#2
    Html.map#1 Html.of#1 Html.on#2 Html.page#1 Html.page#2 Html.static#1 Html.text#1
    Json.at#1 Json.bool#1 Json.decode#1 Json.get#1 Json.int#1 Json.isNull#1 Json.text#1
    Layer.etag#1 Layer.requestId#1
    List.append#2 List.contains#2 List.fold#2 List.get#1 List.isEmpty#1 List.length#1
    Option.andThen#1 Option.isSome#1 Option.map#1 Option.withDefault#1 Option.withDefault#2
    Request.body#1 Request.clientIp#1 Request.header#1 Request.id#1 Request.method#1 Request.need#1
    Request.param#1 Request.path#1 Request.query#1 Request.queryAll#1 Request.withAuth#1
    Request.withAuth#2 Request.withBody#1 Request.withBytes#3 Request.withClientIp#1 Request.withTimeout#1
    Response.body#1 Response.bytes#3 Response.isOk#1 Response.status#1
    Secret.wrap#1 Sub.every#2 Text.contains#2 Text.of#1
    Trust.checkSig#2 Trust.checkSig#4 Trust.verify#2";

fn listed(list: &'static str) -> impl Iterator<Item = &'static str> + Clone {
    list.split_whitespace()
}

/// The type in a program's words. A type parameter is `Text`, unless something else is asked of it.
fn written(name: &str, t: &Type) -> String {
    let all = |ts: &[Type]| ts.iter().map(|t| written(name, t)).collect::<Vec<_>>().join(", ");
    match t {
        Type::List { a } => format!("List<{}>", written(name, a)),
        Type::Option { a } => format!("Option<{}>", written(name, a)),
        Type::Named { h, args: Some(args) } if !args.is_empty() => format!("{h}<{}>", all(args)),
        Type::Named { h, .. } => h.clone(),
        Type::Fn { params, ret, .. } => format!("fn({}) -> {}", all(params), written(name, ret)),
        Type::Gen { n } => match (name, n.as_str()) {
            ("Field.then" | "Field.path", _) => "big.Loop",
            ("Request.decodeQuery", _) => "big.Rec",
            (_, "r") if name.starts_with("Field.") => "big.Rec",
            (_, "h") => "fn(Request) -> Response",
            (_, "g") => "fn(Request) -> Result<Unit, Response>",
            _ if name.starts_with("Rout") => "Unit",
            _ => "Text",
        }
        .into(),
        other => format!("{other:?}"),
    }
}

/// The small and the large value of an argument.
fn values(name: &str, i: usize, t: &Type) -> (String, &'static str) {
    if let Some(v) = VALID.iter().find(|v| v.0 == name && v.1 == i) {
        return (v.2.into(), v.3);
    }
    let w = written(name, t);
    match (VALUES.iter().find(|v| v.0 == w), t) {
        (Some(v), _) => (v.1.into(), v.2),
        (None, Type::List { .. }) => ("[]".into(), ""),
        (None, Type::Fn { params, ret, .. }) => {
            let ps: Vec<String> = params.iter().enumerate().map(|(i, p)| format!("p{i}: {}", written(name, p))).collect();
            (format!("(fn({}) => {})", ps.join(", "), values(name, 0, ret).0), "")
        }
        _ => panic!("{name}: say in VALUES what a small and a large {w} are"),
    }
}

/// The built-in and the argument that is large, as `Text.split#2`, and the function `(k, n)` that makes the call `k` times.
fn calls() -> Vec<(String, String)> {
    let mut out = vec![];
    for (name, b) in &shadow_lang::core::tables().builtins {
        let Type::Fn { params, eff, ret } = &b.sig else { continue };
        let not_here = listed(NOT_HERE).any(|n| if n.ends_with('.') { name.starts_with(n) } else { name == n });
        if not_here || eff.iter().any(|e| !e.starts_with('$')) {
            continue;
        }
        let args: Vec<_> = params.iter().enumerate().map(|(i, p)| (format!("x{i}: {}", written(name, p)), values(name, i + 1, p))).collect();
        let xs: Vec<String> = (0..args.len()).map(|i| format!("x{i}")).collect();
        let call = match &xs[..] {
            _ if name.starts_with(char::is_alphabetic) => format!("{name}({})", xs.join(", ")),
            [a] => format!("{name}{a}"),
            _ => xs.join(&format!(" {name} ")),
        };
        for (i, (_, (_, large))) in args.iter().enumerate().filter(|(_, (_, (_, large)))| !large.is_empty()) {
            let lets: String =
                args.iter().enumerate().map(|(j, (x, (small, _)))| format!("let {x} = {}; ", if i == j { large } else { small.as_str() })).collect();
            let code = format!("{{ {lets}big.times(k, fn(i: Int) => {{ let r: {} = {call}; false }}) }}", written(name, ret));
            out.push((format!("{name}#{}", i + 1), code));
        }
    }
    out
}

/// The steps that one more call takes.
fn price(defs: &Arc<dyn Defs>, h: &str, n: i64) -> Result<i64, String> {
    const FUEL: i64 = 1_000_000_000;
    let steps = |k: i64| {
        let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(FUEL) });
        rt.call(h, vec![Value::Int(k), Value::Int(n)]).map_err(|e| e.text.clone())?;
        Ok::<_, String>(FUEL - rt.fuel_left())
    };
    Ok(steps(2)? - steps(1)?)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_builtin_pays_for_each_of_its_arguments() {
    shadow_deploy::platform::install();
    let calls = calls();
    let source: String = calls.iter().enumerate().map(|(i, (_, code))| format!("fn big.c{i}(k: Int, n: Int): Int {code}\n")).collect();
    let l = load_with(&[HELPERS, &source], false, vec![]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let (next, wrong) = (AtomicUsize::new(0), Mutex::new(vec![]));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some((i, (of, code))) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, calls.get(i)?))) {
                    let h = &l.ns[&format!("big.c{i}")];
                    let said = match (price(&defs, h, 200), price(&defs, h, 2_000)) {
                        (Ok(small), Ok(large)) if (large > small) != listed(KEPT).any(|k| k == of) => continue,
                        (Ok(small), Ok(large)) => format!("{of} takes {small} steps on 200, {large} on 2,000"),
                        (Err(e), _) | (_, Err(e)) => format!("{of}: {e}\n    in {code}"),
                    };
                    wrong.lock().unwrap().push(said);
                }
            });
        }
    });
    let mut wrong = wrong.into_inner().unwrap();
    wrong.extend(listed(KEPT).filter(|k| !calls.iter().any(|(of, _)| of == k)).map(|k| format!("{k} is in KEPT, and no built-in has it")));
    wrong.sort();
    assert!(wrong.is_empty(), "price these in shadow-runtime/src/cost.rs, or say in KEPT that they are only kept:\n{}", wrong.join("\n"));
}
