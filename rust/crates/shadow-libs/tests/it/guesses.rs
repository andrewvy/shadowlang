//! What people guess who know other languages, or who don't quite remember a name. Each is told what
//! that is here, or how a value becomes one of the type that is wanted, and most of it can be fixed
//! by `shadow fix --maybe`.

use crate::common::{Loaded, load};
use serde_json::{Value, json};
use shadow_codebase::fix::FixOptions;
use shadow_codebase::{Codebase, EditRequest};
use shadow_lang::core::{function_names, is_builtin_type, typedef_key};
use shadow_lang::diagnostics::to_diag;
use shadow_lang::foreign::names::{FUNCTIONS, Here, MODULES, TYPES};
use shadow_lang::lint::{Level, LintConfig};
use std::collections::{BTreeMap, BTreeSet};

/// What a function gives (and does), what somebody wrote in it, words of the answer, and what it
/// reads after the fix, "" without one.
type Guess = (&'static str, &'static str, &'static str, &'static str);

const APP: &str = r#"
type User = { name: Text, age: Int, done: Bool, state: State }
type State = | Open | Closed
type Id = | Id(Int)
type Cart = { items: List<Int> }
type Pet = { name: Text, age: Int }
type Circle = { r: Int }
type Shape = | Round(Circle) | Flat
type Figure = | Circle | Square
type Event = | Click | Typed(Text) | Sent(Text)
type Tree<a> = | Leaf(a) | Node(List<Tree<a>>)
type Money = { cents: Int }
table users: Table<Text, User>
fn Cart.total(c: Cart): Int { List.sum(c.items) }
fn shopView(): Html { <p>Hi</p> }
fn shop.init(): Int { 1 }
fn twice(n: Int): Int { n * 2 }
fn one(): Int { 1 }
fn load(): Result<Int, Text> { Ok(1) }
fn fetch(): Result<Int, HttpError> { Ok(1) }
fn local.take(n: Int): Int { n }
fn page(r: Request): Response { Response.text(200, Request.path(r)) }
"#;

const GIVEN: &str = "t: Text, n: Int, b: Bool, xs: List<Int>, ts: List<Text>, o: Option<Int>, r: Result<Int, Text>, d: Dec, j: Json, m: Map<Text, Int>, u: User, person: User, name: Text, age: Int, c: Cart, i: Id, st: State, day: Date, at: Instant, h: Html, by: Bytes, key: Secret<Text>, req: Request, res: Response, local: Text, friend: Option<User>, found: Result<User, Text>, all: List<User>, round: Circle, money: Money, route: Route, router: Router";

/// Names that nothing has.
const NAMES: &[Guess] = &[
    ("Int", "Math.max(n, 2)", "it is called `Int.max` here", "Int.max(n, 2)"),
    ("Text", "Int.toString(n)", "it is called `Int.toText` here", "Int.toText(n)"),
    ("Text", "Text.fromInt(n)", "it is called `Int.toText` here", "Int.toText(n)"),
    ("Text", "str(n)", "it is called `Text.of` here", "Text.of(n)"),
    ("Text", "Text.toUpperCase(t)", "it is called `Text.upper` here", "Text.upper(t)"),
    ("Text", "Text.to_upper_case(t)", "it is called `Text.upper` here", "Text.upper(t)"),
    ("Text", "text.upper(t)", "it is called `Text.upper` here", "Text.upper(t)"),
    ("Bool", "Text.includes(t, \"a\")", "it is called `Text.contains` here", "Text.contains(t, \"a\")"),
    ("List<Int>", "List.push(xs, 1)", "it is called `List.append` here", "List.append(xs, 1)"),
    ("Int", "List.reduce(xs, 0, fn(a, b) => a + b)", "it is called `List.fold` here", "List.fold(xs, 0, fn(a, b) => a + b)"),
    ("Option<Int>", "List.head(xs)", "it is called `List.first` here", "List.first(xs)"),
    ("Int", "Option.getOrElse(o, 0)", "it is called `Option.withDefault` here", "Option.withDefault(o, 0)"),
    ("Result<Int, Text>", "Error(\"no\")", "it is called `Err` here", "Err(\"no\")"),
    ("Option<Int>", "Just(1)", "it is called `Some` here", "Some(1)"),
    ("Text", "JSON.stringify(j)", "it is called `Json.encode` here", "Json.encode(j)"),
    ("Option<Json>", "JSON.parse(t)", "it is called `Json.parse` here", "Json.parse(t)"),
    ("Text", "Request.text(req)", "it is called `Request.body` here", "Request.body(req)"),
    ("Int / {Log}", "print(\"no\"); 1", "it is called `Log.info` here", "Log.info(\"no\"); 1"),
    ("Int / {Log}", "console.log(t); 1", "it is called `Log.info` here", "Log.info(t); 1"),
    ("Int / {Log}", "console.error(t); 1", "it is called `Log.error` here", "Log.error(t); 1"),
    ("Int / {Log}", "logger.warning(t); 1", "it is called `Log.warn` here", "Log.warn(t); 1"),
    ("Int / {Clock}", "Date.now()", "it is called `Clock.now` here", "Clock.now()"),
    ("Unit / {Db}", "Table.set(users, t, u)", "it is called `Table.put` here", "Table.put(users, t, u)"),
    ("List<User> / {Db}", "Table.entries(users)", "it is called `Table.rows` here", "Table.rows(users)"),
    ("Route", "Router.get(\"/\", page)", "it is called `Route.get` here", "Route.get(\"/\", page)"),
    ("Router", "Router.new([route])", "it is called `Router.routes` here", "Router.routes([route])"),
    // Types as functions.
    ("Text", "Text(n)", "it is called `Text.of` here", "Text.of(n)"),
    ("Option<Int>", "Int(t)", "it is called `Text.toInt` here", "Text.toInt(t)"),
    ("Option<Dec>", "Dec(t)", "it is called `Dec.parse` here", "Dec.parse(t)"),
    ("Json", "Json(n)", "it is called `Json.from` here", "Json.from(n)"),
    ("Router", "Router([route])", "it is called `Router.routes` here", "Router.routes([route])"),
    // Names that std had before.
    ("List<Int>", "List.unique(xs)", "it is called `List.dedup` here", "List.dedup(xs)"),
    ("List<Text>", "std.Text.graphemes(t)", "it is called `Text.chars` here", "Text.chars(t)"),
    ("Ordering", "Dec.compare(d, d)", "it is called `Order.compare` here", "Order.compare(d, d)"),
    // Slips.
    ("List<Text>", "Text.splt(t, \",\")", "a builtin with a similar name exists: `Text.split`", "Text.split(t, \",\")"),
    ("List<Int>", "List.fitler(xs, fn(x) => x > 1)", "with a similar name exists: `List.filter`", "List.filter(xs, fn(x) => x > 1)"),
    ("List<Int>", "std.List.tkae(xs, 1)", "with a similar name exists: `List.take`", "List.take(xs, 1)"),
    ("List<Int>", "std.Lsit.take(xs, 1)", "with a similar name exists: `List.take`", "List.take(xs, 1)"),
    ("Int", "twcie(n)", "a definition with a similar name exists: `twice`", "twice(n)"),
    ("Int", "cart.total(c)", "it is called `Cart.total` here", "Cart.total(c)"),
    ("Html", "shop.view()", "a definition with a similar name exists: `shopView`", "shopView()"),
    ("Text", "locla", "a local binding with a similar name exists: `local`", "local"),
    ("Text", "persno.name", "a local binding with a similar name exists: `person`", "person.name"),
    // Values.
    ("Bool", "True", "booleans are lowercase", "true"),
    ("Option<Int>", "NULL", "absent values are `None` in an `Option<T>`", "None"),
    ("Pet", "Pet(name, age)", "`Pet` is a type; a value of it is written `Pet { age: .., name: .. }`", "Pet { name, age }"),
    ("Cart", "let itms = xs; Cart { items }", "short for `items: items`, but there is no `items` here", "let itms = xs; Cart { items: itms }"),
    ("Cart", "Cart([])", "`Cart` is a type; a value of it is written `Cart { items: .. }`", "Cart { items: [] }"),
];

/// Names without anything that is just another name for the same.
const WORDS: &[Guess] = &[
    ("Int", "panic(\"no\")", "a function that can fail gives a `Result<Int, Text>`", ""),
    ("Response", "Http.post(\"https://example.com\", \"a\")", "declare `origin Api = \"https://api.example.com\"`, then call `Http.send(", ""),
    ("Response", "Response(t)", "`Response.text(200, \"hi\")` answers with a text", ""),
    ("Option<Int>", "Option(n)", "`Some(x)`, or `None`", ""),
    ("Bool", "Text.isEmpty(t)", "`t == \"\"`", ""),
    ("Bool", "std.Dec.lessThan(d, d)", "`a < b` says whether `a` is less", ""),
    ("List<Int>", "List.compact([o])", "`List.filterMap(xs, fn(x) => x)`", ""),
    ("Int", "len(t)", "`List.length(xs)`, or `Text.length(t)`", ""),
    ("Int", "max(n, 2)", "write the one that is meant in full: `Dec.max`, `Int.max`, `List.max`", ""),
    ("Int", "assert(n == 1); n", "a test is true or false", ""),
    ("Text", "format(\"hi %d\", n)", "values go into a text as in `\"Hi ${name}\"`", ""),
    ("Text", "uuid()", "a random id is `Bytes.hex(Random.bytes(16))`", ""),
    ("Int", "Text.frobnicate(t)", "`Text` has bytes, chars, codePoints, contains", ""),
    ("Int", "frobnicate(t)", "define it in the same patch", ""),
    ("Int", "frobnicate", "bind it with `let frobnicate = ..;`, or take it as a parameter", ""),
    ("Router", "Router.add(router, route)", "`Router.routes([Route.get(\"/\", home)])` takes all the routes, in a list", ""),
    // A record has its fields in no order.
    ("Pet", "Pet(t, n)", "`Pet` is a type; a value of it is written `Pet { age: .., name: .. }`", ""),
    ("State", "State(1)", "`State` is a type, whose values are `Open`, `Closed`", ""),
    ("Text", "this.name", "there are no methods; pass the record as a parameter", ""),
];

/// Values used as if they had methods, and where one of another type is wanted.
const VALUES: &[Guess] = &[
    // Methods.
    ("List<Text>", "t.split(\",\")", "there are no methods: call `Text.split` with it", "Text.split(t, \",\")"),
    ("Text", "t.toUpperCase()", "call `Text.upper` with it", "Text.upper(t)"),
    ("Text", "t.trim().replace(\"a\", \"b\").toLowerCase()", "call `Text.trim` with it", "Text.lower(Text.replace(Text.trim(t), \"a\", \"b\"))"),
    ("Text", "t.length.toString()", "call `Text.length` with it", "Int.toText(Text.length(t))"),
    ("Int", "xs.length", "call `List.length` with it", "List.length(xs)"),
    ("List<Int>", "xs.filter(fn(x) => x > 1).map(fn(x) => x + 1)", "call `List.filter` with it", "List.map(List.filter(xs, fn(x) => x > 1), fn(x) => x + 1)"),
    ("List<Int>", "xs.map(fn(x) => x + 1).map(fn(x) => x * 2)", "call `List.map` with it", "List.map(List.map(xs, fn(x) => x + 1), fn(x) => x * 2)"),
    ("Text", "t.trim().trim()", "call `Text.trim` with it", "Text.trim(Text.trim(t))"),
    ("Int", "xs.reduce(fn(a, b) => a + b, 0)", "call `List.fold` with it", "List.fold(xs, 0, fn(a, b) => a + b)"),
    ("Text", "ts.join(\", \")", "call `Text.join` with it", "Text.join(ts, \", \")"),
    ("Int", "o.unwrapOr(0)", "call `Option.withDefault` with it", "Option.withDefault(o, 0)"),
    ("Int", "o.unwrap()", "`Option.withDefault(x, 0)` gives a value for `None`", ""),
    ("Int", "r.unwrap()", "`r?` hands an error on to the caller", ""),
    ("Map<Text, Int>", "m.set(\"a\", 1)", "call `Map.insert` with it", "Map.insert(m, \"a\", 1)"),
    ("Int", "m.length", "call `Map.size` with it", "Map.size(m)"),
    ("Option<Json>", "j.name", "read a field of JSON with `Json.get`", "Json.get(j, \"name\")"),
    ("Text", "req.body", "call `Request.body` with it", "Request.body(req)"),
    ("Option<Text>", "req.query(\"page\")", "call `Request.query` with it", "Request.query(req, \"page\")"),
    ("Option<Text>", "req.query.page", "say which one, as in `Request.query(x, \"id\")`", "Request.query(req, \"page\")"),
    ("Option<Text>", "req.headers.get(\"etag\")", "say which one, as in `Request.header(x, \"id\")`", "Request.header(req, \"etag\")"),
    ("Int", "res.status", "call `Response.status` with it", "Response.status(res)"),
    ("Text", "d.toFixed(2)", "call `Dec.fixed` with it", "Dec.fixed(d, 2)"),
    ("Text", "n.toFixed(2)", "`Dec.fixed(d, 2)` writes a `Dec` with two places", ""),
    ("Int", "day.getFullYear()", "call `Date.year` with it", "Date.year(day)"),
    ("Text", "at.toISOString()", "call `Time.iso` with it", "Time.iso(at)"),
    ("Instant", "at.add(Duration.days(1))", "call `Time.add` with it", "Time.add(at, Duration.days(1))"),
    ("Int", "by.length", "call `Bytes.size` with it", "Bytes.size(by)"),
    ("Option<User> / {Db}", "users.get(\"a\")", "call `Table.get` with it", "Table.get(users, \"a\")"),
    ("List<User> / {Db}", "users.all().filter(fn(x) => x.done)", "call `Table.rows` with it", "List.filter(Table.rows(users), fn(x) => x.done)"),
    ("Option<User> / {Db}", "users.find(fn(x) => x.done)", "`Table.get(notes, key)` reads one row", ""),
    ("Int", "c.total()", "call `Cart.total` with it", "Cart.total(c)"),
    ("Int", "c.items.length", "call `List.length` with it", "List.length(c.items)"),
    ("Int", "local.take(3)", "`local` is a local here, which hides `local.take`", ""),
    // Fields.
    ("Text", "u.nme", "a field with a similar name exists: `name`", "u.name"),
    ("Text", "u.getName()", "a field with a similar name exists: `name`", "u.name"),
    ("Bool", "u.isDone()", "a field with a similar name exists: `done`", "u.done"),
    ("Text", "u.name()", "this is a value already: leave out the `()`", "u.name"),
    ("Text", "u |> .name", "a field is read with a dot: `x.name`", "u.name"),
    ("User", "u.setName(\"Ada\")", "no value changes: `User { ..x, name: .. }` is a copy", "User { ..u, name: \"Ada\" }"),
    ("Cart", "c.setItems([1])", "no value changes: `Cart { items: .. }` is a copy", "Cart { items: [1] }"),
    // What is in a value has the field.
    ("Text", "friend.name", "there may be no `User`: `Option.map(x, fn(value) => value.name)` reads it if there is one", ""),
    ("User", "User { ..friend, age: 1 }", "`Option.map(x, fn(value) => User { ..value, .. })` copies it if there is one", ""),
    ("Bool / {Db}", "Table.update(users, t, fn(u) => User { ..u, age: 1 })", "`Option.map(x, fn(value) => User { ..value, .. })`", ""),
    ("Text", "found.name", "and `match x { Ok(value) => .., Err(why) => .. }` looks at both cases", ""),
    ("List<Text>", "all.name", "each item has one: `List.map(xs, fn(x) => x.name)`", ""),
    // What every value has elsewhere.
    ("User", "u.clone()", "so none has to be copied", "u"),
    ("Bool", "!u.equals(u)", "two values are compared with `==`", "!(u == u)"),
    ("Text", "u.toString()", "say how a `User` is written: `impl ToText<User> {", ""),
    ("Json", "u.toJSON()", "call `Json.from` with it", "Json.from(u)"),
    ("Int", "xs(0)", "`List.get(xs, 0)` reads one item, as an `Option`", ""),
    // Answers of a server.
    ("Response", "\"hi\"", "answer with plain text", "Response.text(200, \"hi\")"),
    ("Response", "<p>Hi</p>", "answer with a page", "Response.html(200, <p>Hi</p>)"),
    ("Response", "xs", "answer with JSON", "Response.json(200, xs)"),
    ("Response", "\"<p>${t}</p>\"", "write the markup itself, without quotes", "Response.html(200, <p>{t}</p>)"),
    ("Response", "Response.html(<p>Hi</p>)", "say the status first", "Response.html(200, <p>Hi</p>)"),
    ("Response", "Response.html(\"<p>Hi</p>\")", "say the status first", "Response.html(200, <p>Hi</p>)"),
    ("Response", "Response.json(u)", "say the status first", "Response.json(200, u)"),
    ("Html", "t", "write the text into the page", "Html.text(t)"),
    ("Html", "\"<p class=\\\"a\\\">Hi</p>\"", "write the markup itself, without quotes", "<p class=\"a\">Hi</p>"),
    ("Html", "\"<p>Hi</p><p>Ho</p>\"", "write the markup itself, without quotes", ""),
    ("Html", "\"<!DOCTYPE html><html></html>\"", "a page is `Html.page(\"Title\", <p>..</p>)`", ""),
    ("Html", "[h, h]", "put the pieces together", "Html.fragment([h, h])"),
    ("Response", "404", "an answer is more than its status", ""),
    ("Router", "[route]", "make a router of the routes", "Router.routes([route])"),
    ("Router", "route", "make a router of the route", "Router.routes([route])"),
    ("Route", "router", "`Router.nest(\"/path\", router)` makes a route of a router", ""),
    // Where there may be no value.
    ("Result<Int, Text>", "n", "wrap the value in `Ok`", "Ok(n)"),
    ("Result<Int, Text>", "\"no\"", "wrap the error in `Err`", "Err(\"no\")"),
    ("Int", "load()", "look at both cases first: `match x { Ok(value) => .., Err(why) => .. }`", ""),
    ("Text", "\"n: \" ++ o", "look at both cases first: `match x { Some(value) => .., None => .. }`", ""),
    ("Result<Int, Text>", "Ok(load() + 1)", "`?` takes the value out", "Ok(load()? + 1)"),
    ("Option<Int>", "Some(load()? + 1)", "make an `Option` of it, which drops the error", "Some(Result.toOption(load())? + 1)"),
    ("Result<Int, Text>", "Ok(o? + 1)", "say what the error is where there is no value", ""),
    ("Result<Int, HttpError>", "Ok(load()? + 1)", "turn the error into an `HttpError` first", "Ok(Result.mapErr(load(), HttpError.badRequest)? + 1)"),
    ("Result<Int, Text>", "fetch()", "take the text of the error first", "Result.mapErr(fetch(), fn(why) => why.message)"),
    ("Int", "load()?", "make the return type `Result<Int, Text>`, or handle the error with `match`", ""),
    // Conditions.
    ("Int", "if t { 1 } else { 2 }", "ask if the text has any characters", "if t != \"\" { 1 } else { 2 }"),
    ("Int", "if !t { 1 } else { 2 }", "ask if the text is empty", "if t == \"\" { 1 } else { 2 }"),
    ("Int", "if n { 1 } else { 2 }", "ask if it is not zero", "if n != 0 { 1 } else { 2 }"),
    ("Bool", "!xs", "ask if the list is empty", "List.isEmpty(xs)"),
    ("Bool", "!o", "ask if there is no value", "Option.isNone(o)"),
    ("Bool", "1 < n < 3", "compare twice, with `&&` between them", ""),
    ("Int", "o || 0", "say what to take if there is none", "Option.withDefault(o, 0)"),
    ("Text", "b && \"yes\"", "choose with `if`", "if b { \"yes\" } else { \"\" }"),
    ("Html", "<p>{b && t}</p>", "choose with `if`", "<p>{if b { t } else { \"\" }}</p>"),
    ("Html", "<p class={b && \"on\"}>Hi</p>", "choose with `if`", "<p class={if b { \"on\" } else { \"\" }}>Hi</p>"),
    ("Html", "<p class={[\"a\", t]}>Hi</p>", "join the texts, with a space between them", "<p class={Text.join([\"a\", t], \" \")}>Hi</p>"),
    ("Text", "\"hi %s\" % t", "a value goes into a text as it is, as in `\"Hi ${name}\"`", ""),
    // Numbers.
    ("Dec", "d * 2", "for a `Dec` it is `Dec.mul`", "Dec.mul(d, Dec.fromInt(2))"),
    ("Dec", "(d + d) * d", "for a `Dec` it is `Dec.add`", "Dec.mul((Dec.add(d, d)), d)"),
    ("Dec", "d / 2", "for a `Dec` it is `Dec.div`, which has type `", ""),
    ("Dec", "-d", "for a `Dec` it is `Dec.neg`", "Dec.neg(d)"),
    ("Bool", "5 < d", "convert the number with `Dec.fromInt`", "Dec.fromInt(5) < d"),
    ("Dec", "n", "convert it with `Dec.fromInt`", "Dec.fromInt(n)"),
    ("Dec", "\"-1.50\"", "write the number, without quotes: `Dec.of(-150, 2)`", "Dec.of(-150, 2)"),
    ("Int", "\"5\"", "write the number, without quotes: `5`", "5"),
    ("Int", "d", "take the whole part", "Dec.toInt(d)"),
    ("Dec", "t", "convert it with `Dec.parse`, and give a value for what is no `Dec`", ""),
    ("Int", "1 + b", "choose a number for each", "1 + (if b { 1 } else { 0 })"),
    // Times.
    ("Text", "day", "write it as text", "Date.iso(day)"),
    ("Date", "day + 7", "`Date.addDays(d, 7)` is a week later", "Date.addDays(day, 7)"),
    ("Int", "at", "take the milliseconds since 1970", "Time.toMs(at)"),
    ("Instant", "at + 1000", "`Time.add(t, Duration.minutes(5))` is a later time", ""),
    ("Instant / {Clock}", "Clock.now()", "take it as milliseconds since 1970", "Time.fromMs(Clock.now())"),
    // JSON.
    ("Text", "j", "write the JSON as text", "Json.encode(j)"),
    ("Json", "u", "convert it with `Json.from`", "Json.from(u)"),
    ("User", "j", "`Json.decode(json)` reads a `User` from it, as a `Result<User, HttpError>`", ""),
    ("Result<User, HttpError>", "j", "decode the JSON into the type", "Json.decode(j)"),
    ("Result<User, Text>", "j", "decode the JSON into the type", "Result.mapErr(Json.decode(j), fn(why) => why.message)"),
    // Types of the program.
    ("Bool", "st == \"open\"", "the cases of `State` are no texts: write `Open`", "st == Open"),
    ("State", "\"other\"", "a value of `State` is one of `Open`, `Closed`", ""),
    ("Int", "match st { \"open\" => 1, _ => 2 }", "the cases of `State` are no texts: write `Open`", "match st { Open => 1, _ => 2 }"),
    ("Int", "i", "take out what is in the `Id`", "match i { Id(value) => value }"),
    ("Id", "5", "wrap the value in `Id`", "Id(5)"),
    ("Shape", "round", "wrap the value in `Round`", "Round(round)"),
    ("Tree<Int>", "n", "wrap the value in `Leaf`", "Leaf(n)"),
    ("Patch<Text>", "t", "wrap the value in `Set`", "Set(t)"),
    ("Event", "t", "each of `Typed(..)`, `Sent(..)` holds a `Text`: write the one that is meant", ""),
    ("Figure", "round", "`Circle` is a case of `Figure` that holds nothing", ""),
    ("Money", "n", "make a `Money` of it", "Money { cents: n }"),
    ("Int", "money + 1", "take its `cents`", "money.cents + 1"),
    ("Int", "if u { 1 } else { 2 }", "take its `done`", "if u.done { 1 } else { 2 }"),
    ("Text", "u", "say how a `User` is written", ""),
    // Functions.
    ("Int", "one", "call the function", "one()"),
    ("Int", "twice", "this is the function: call it with what it takes, `(Int)`", ""),
    ("List<Int>", "List.map(xs, twice(1))", "give the function itself, without calling it", ""),
    ("List<Int>", "List.map(xs, twice())", "give the function itself, without calling it", "List.map(xs, twice)"),
    ("List<Int>", "Task.all([one()])", "a list of functions is wanted here", "Task.all([fn() => one()])"),
    ("fn() -> Int", "let y = n + 1; y", "a function is wanted here", "let y = n + 1; fn() => y"),
    // The part of a value that is of another type.
    ("Option<Int>", "Some(\"5\")", "write the number, without quotes: `5`", "Some(5)"),
    ("Option<Int>", "if b { Some(n) } else { Some(\"5\") }", "write the number, without quotes: `5`", "if b { Some(n) } else { Some(5) }"),
    ("Result<Int, Text>", "Err(5)", "convert the number to text", "Err(Int.toText(5))"),
    ("List<Int>", "[1, \"5\"]", "write the number, without quotes: `5`", "[1, 5]"),
    ("List<Option<Int>>", "[Some(1), Some(\"5\")]", "write the number, without quotes: `5`", "[Some(1), Some(5)]"),
    ("List<Int>", "List.filter(xs, fn(x) => x + 1)", "expected `fn(Int) -> Bool`, found `fn(Int) -> Int`", "List.filter(xs, fn(x) => (x + 1) != 0)"),
    // The branch or the item that isn't what is wanted around it, also where it comes first.
    ("Text", "let x: Text = if b { n } else { \"a\" }; x", "convert the number to text", "let x: Text = if b { Int.toText(n) } else { \"a\" }; x"),
    ("Text", "Text.upper(match n { 1 => n, _ => \"a\" })", "convert the number to text", "Text.upper(match n { 1 => Int.toText(n), _ => \"a\" })"),
    ("Bool", "t == (if b { n } else { \"a\" })", "convert the number to text", "t == (if b { Int.toText(n) } else { \"a\" })"),
    ("Pet", "Pet { name: if b { n } else { \"a\" }, age }", "convert the number to text", "Pet { name: if b { Int.toText(n) } else { \"a\" }, age }"),
    ("Event", "Typed(if b { n } else { \"a\" })", "convert the number to text", "Typed(if b { Int.toText(n) } else { \"a\" })"),
    ("Tree<Text>", "Leaf(if b { n } else { \"a\" })", "convert the number to text", "Leaf(if b { Int.toText(n) } else { \"a\" })"),
    ("Option<Text>", "Some(if b { n } else { \"a\" })", "convert the number to text", "Some(if b { Int.toText(n) } else { \"a\" })"),
    ("Text", "Option.withDefault(List.first(ts), if b { n } else { t })", "to text", "Option.withDefault(List.first(ts), if b { Int.toText(n) } else { t })"),
    ("List<Text>", "List.map(xs, fn(x) => if b { x } else { t })", "convert the number to text", "List.map(xs, fn(x) => if b { Int.toText(x) } else { t })"),
    ("List<Text>", "[n, \"a\", \"b\"]", "convert the number to text", "[Int.toText(n), \"a\", \"b\"]"),
    ("Text", "Text.join([n, \"a\"], \", \")", "convert the number to text", "Text.join([Int.toText(n), \"a\"], \", \")"),
    (
        "Text",
        "Text.join([if b { n } else { 1 }, \"a\"], \", \")",
        "convert the number to text",
        "Text.join([Int.toText(if b { n } else { 1 }), \"a\"], \", \")",
    ),
    // What the fix is written into goes on around it.
    ("Pet", "let name = 5; Pet { name, age }", "convert the number to text", "let name = 5; Pet { name: Int.toText(name), age }"),
    ("Text", "let x = 5; x", "convert the number to text", "let x = 5; Int.toText(x)"),
    ("Bool", "(if b { 1 } else { 2 }) == b", "choose a number for each", "(if b { 1 } else { 2 }) == (if b { 1 } else { 0 })"),
    ("Bool", "b && (match n { 1 => 2, _ => 3 })", "ask if it is not zero", "b && ((match n { 1 => 2, _ => 3 }) != 0)"),
    ("Int", "(fn() => n)", "the value itself is wanted here: leave out the `fn() =>`", "(n)"),
    // Blocks that give nothing.
    ("Result<Unit, Text>", " ", "wrap the value in `Ok`", "Ok(())"),
    ("Result<Unit, Text> / {Log}", "Log.info(t);", "wrap the value in `Ok`", "Log.info(t); Ok(())"),
    ("Int", "if b { } else { 1 }", "the block is empty: write what it gives, or a typed hole to keep going", ""),
    ("Int", "let x = n + 1;", "the block ends with a `let`: write what it gives after that, as in `x`", "let x = n + 1; x"),
    ("Int", "let x = t;", "the block ends with a `let`: write what it gives after that", ""),
    ("Int / {Log}", "Log.info(t);", "the block ends with a `;`: write what it gives after that", ""),
    ("Int / {Log}", "Log.info(t); n + 1;", "remove this `;` to return the value of the expression before it", "Log.info(t); n + 1"),
    // Patterns.
    ("Int", "match t { 0 => 1, _ => 2 }", "a text has quotes: `\"0\"`", "match t { \"0\" => 1, _ => 2 }"),
    ("Int", "match n { \"1\" => 1, _ => 2 }", "a number has no quotes: `1`", "match n { 1 => 1, _ => 2 }"),
    ("Int", "match o { 1 => 1, _ => 2 }", "there may be no value: `Some(1)`", "match o { Some(1) => 1, _ => 2 }"),
    // Pages with events.
    ("Html<Event>", "<button on:click={1}>Yes</button>", "its events are of the type `Int`, and those of the page `Event`: `Html.map` makes", ""),
    ("Html<Shape>", "<button on:click={round}>Yes</button>", "`Html.map` makes one of the other", "Html.map(<button on:click={round}>Yes</button>, Round)"),
    ("Response", "Response.html(200, <button on:click={Click}>Yes</button>)", "here goes a page without any: they need a live view", ""),
    // Lists and texts.
    ("Text", "ts", "join the texts", "Text.join(ts, \", \")"),
    ("Text", "if n > 1 { n } else { \"a\" }", "convert the number to text", "if n > 1 { Int.toText(n) } else { \"a\" }"),
    ("List<Pair<Text, Int>>", "m", "convert it with `Map.toList`", "Map.toList(m)"),
    ("Set<Text>", "ts", "convert it with `Set.fromList`", "Set.fromList(ts)"),
    ("Set<Text>", "Set([t])", "a set is made with `Set.fromList([..])`", ""),
    ("List<Int>", "xs + xs", "join lists with `++`", "xs ++ xs"),
    ("List<Int>", "xs ++ 4", "make a one-item list", "xs ++ [4]"),
    ("Bytes", "t", "convert it with `Text.bytes`", "Text.bytes(t)"),
    ("Text", "key", "read only with `declassify(", ""),
    ("Text", "\"n: \" ++ xs |> List.length |> Int.toText", "`|>` takes all that is on its left, with the `++`", "\"n: \" ++ (xs |> List.length |> Int.toText)"),
    // `Table.atomic` gave an `Option` before 1.0.
    (
        "Text / {Db}",
        "match Table.atomic(fn() => Table.count(users)) { Some(n) => \"${n}\", None => \"busy\" }",
        "`Table.tryAtomic` gives an `Option`",
        "match Table.tryAtomic(fn() => Table.count(users)) { Some(n) => \"${n}\", None => \"busy\" }",
    ),
    (
        "Text / {Db}",
        "match Table.atomic(fn() => Table.get(users, t)) { Some(Some(u)) => u.name, Some(None) => \"no\", None => \"busy\" }",
        "`Table.tryAtomic` gives an `Option`",
        "match Table.tryAtomic(fn() => Table.get(users, t)) { Some(Some(u)) => u.name, Some(None) => \"no\", None => \"busy\" }",
    ),
    (
        "Int / {Db}",
        "let done = Table.atomic(fn() => Table.count(users)); let k = done; Option.withDefault(k, 0)",
        "`Table.tryAtomic` gives an `Option`",
        "let done = Table.tryAtomic(fn() => Table.count(users)); let k = done; Option.withDefault(k, 0)",
    ),
    ("Option<Int> / {Db}", "Table.atomic(fn() => Table.count(users))", "`Table.tryAtomic` gives an `Option`", "Table.tryAtomic(fn() => Table.count(users))"),
    ("Option<Text> / {Db}", "Table.atomic(fn() => Table.count(users))", "expected `Option<Text>`, found `Int`", ""),
    (
        "Bool / {Db}",
        "Table.atomic(fn() => Table.count(users)) == Some(n)",
        "`Table.tryAtomic` gives an `Option`",
        "Table.tryAtomic(fn() => Table.count(users)) == Some(n)",
    ),
    (
        "Option<Int> / {Db}",
        "Some(Table.atomic(fn() => Table.count(users))?)",
        "`Table.tryAtomic` gives an `Option`",
        "Some(Table.tryAtomic(fn() => Table.count(users))?)",
    ),
    // There is always a value here.
    ("Bool", "n == Some(1)", "leave out the `Some`", "n == 1"),
    ("Bool", "b != Some(n == 1)", "leave out the `Some`", "b != (n == 1)"),
    ("Bool", "Text.toInt(t) == Some(n + 1) && n == Some(n + 1)", "leave out the `Some`", "Text.toInt(t) == Some(n + 1) && n == (n + 1)"),
    ("Bool / {Db}", "Table.count(users) != None", "so it is never `None`", ""),
    ("Option<Int>", "let k = List.sum(xs)?; Some(k)", "leave out the `?`", "let k = List.sum(xs); Some(k)"),
    ("Result<Int, Text> / {Db}", "Table.put(users, t, u)?; Ok(1)", "leave out the `?`", "Table.put(users, t, u); Ok(1)"),
    ("Result<Int, Text>", "Ok(load? + 1)", "call the function", "Ok(load()? + 1)"),
    // Arguments in another order.
    ("List<Int>", "List.map(fn(x) => x + 1, xs)", "in another order: `List.map` has type `fn(List<a>, fn(a) -> b / {e})", "List.map(xs, fn(x) => x + 1)"),
    ("Int", "List.fold(fn(a, b) => a + b, xs, 0)", "in another order: `List.fold` has type `", "List.fold(xs, 0, fn(a, b) => a + b)"),
    ("Int", "xs |> List.fold(fn(a, b) => a + b, 0)", "in another order: `List.fold` has type `", "xs |> List.fold(0, fn(a, b) => a + b)"),
    ("List<Int>", "List.take(2, xs)", "in another order: `List.take` has type `", "List.take(xs, 2)"),
    ("Map<Text, Int>", "Map.insert(\"a\", 1, m)", "in another order: `Map.insert` has type `", "Map.insert(m, \"a\", 1)"),
    ("Response", "Response.html(<p>Hi</p>, 200)", "in another order: `Response.html` has type `", "Response.html(200, <p>Hi</p>)"),
    // Any of them could be a key or a row, but for what the table says.
    ("Unit / {Db}", "Table.put(u, \"a\", users)", "in another order: `Table.put` has type `", "Table.put(users, \"a\", u)"),
    ("Unit / {Db}", "Table.put(users, u, \"a\")", "in another order: `Table.put` has type `", "Table.put(users, \"a\", u)"),
    ("Map<Text, Int>", "Map.insert(m, 1, \"a\")", "in another order: `Map.insert` has type `", "Map.insert(m, \"a\", 1)"),
];

/// A type that nothing is called, words of the answer, and the type after the fix.
const OTHER_TYPES: &[(&str, &str, &str)] = &[
    ("int", "it is called `Int` here", "Int"),
    ("String", "it is called `Text` here", "Text"),
    ("Float", "it is called `Dec` here", "Dec"),
    ("boolean", "it is called `Bool` here", "Bool"),
    ("Array<Int>", "it is called `List` here", "List<Int>"),
    ("Maybe<Int>", "it is called `Option` here", "Option<Int>"),
    ("Dict<Text, Int>", "it is called `Map` here", "Map<Text, Int>"),
    ("HttpRequest", "it is called `Request` here", "Request"),
    ("Usr", "a type with a similar name exists: `User`", "User"),
    ("Result<Int>", "say what the errors are too, as in `Result<Int, Text>`", "Result<Int, Text>"),
    ("Promise<Int>", "a call gives its value, not a promise of one", ""),
    ("Task<Int>", "a call gives its value, not a promise of one", ""),
    ("any", "`Json` is data of any shape", ""),
    ("Nope", "declare it in the same patch: `type Nope = ", ""),
];

/// What the edit says of each of the functions in `source`, as text.
async fn said(cb: &mut Codebase, source: &str) -> BTreeMap<String, String> {
    let req = EditRequest { source: Some(source.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() };
    let Err(refused) = cb.edit("main", &req).await else { return BTreeMap::new() };
    let all = to_diag(&refused.to_json());
    let errors = all["errors"].as_array().cloned().unwrap_or_else(|| vec![all.clone()]);
    let words = |e: &Value| [&e["label"], &e["help"], &e["notes"]].map(Value::to_string).join("\n").replace("\\\"", "\"");
    errors.iter().map(|e| (e["def"].as_str().unwrap_or_default().to_string(), words(e))).collect()
}

/// Save one function for each of these, `f000` and so on, and hold what is said to the words, and
/// the file after `shadow fix --maybe` to the fixes.
async fn check(all: &[(String, &str, String)]) {
    let mut cb = load(&[APP]).await.cb;
    let source: String = all.iter().enumerate().map(|(i, (written, ..))| format!("fn f{i:03}{written}\n")).collect();
    let said = said(&mut cb, &source).await;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    // Most of what the functions are given is used by none of them.
    let lints = LintConfig { levels: Some([("unused_variable".to_string(), Level::Allow)].into()), allow: None };
    let after = cb.fix_source(&ns, &source, &FixOptions { maybe: true, lints: Some(lints), ..Default::default() }).await.unwrap();
    let short = |text: &str| text.replace(GIVEN, "..");
    let mut wrong = vec![];
    for (i, ((written, words, fixed), line)) in all.iter().zip(after.source.lines()).enumerate() {
        let name = format!("f{i:03}");
        let mut say = |what: String| wrong.push(format!("{}\n    {}", short(written), short(&what)));
        match said.get(&name) {
            None => say("is no mistake".into()),
            Some(said) if !said.contains(words) => say(format!("says {said}\n    without {words}")),
            _ => {}
        }
        let want = if fixed.is_empty() { written } else { fixed };
        if line != format!("fn {name}{want}") {
            say(format!("becomes {line}\n    and not {want}"));
        }
        let left = after.remaining.iter().find(|e| e["def"] == name.as_str() && e["severity"] != "warning");
        if let Some(e) = left.filter(|_| !fixed.is_empty()) {
            say(format!("is still wrong as {line}\n    {e}"));
        }
    }
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Each of the guesses in a function that is given one of everything.
fn functions(guesses: &[Guess]) -> Vec<(String, &'static str, String)> {
    let one = |gives: &str, code: &str| if code.is_empty() { String::new() } else { format!("({GIVEN}): {gives} {{ {code} }}") };
    guesses.iter().map(|(gives, written, words, fixed)| (one(gives, written), *words, one(gives, fixed))).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_from_elsewhere_or_with_a_slip_is_known() {
    check(&functions(NAMES)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_has_no_name_here_is_put_into_words() {
    check(&functions(WORDS)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_value_of_the_wrong_type_is_told_how_it_becomes_the_right_one() {
    check(&functions(VALUES)).await;
}

/// Where the body is right, what is said of it has its fix in the signature.
#[tokio::test(flavor = "multi_thread")]
async fn a_signature_that_says_too_little_is_fixed() {
    let functions = [
        ("(): Html { <button on:click={Click}>+</button> }", "with `Html<Event>`", "(): Html<Event> { <button on:click={Click}>+</button> }"),
        // All that goes into a page has the same events.
        (
            "(t: Text, h: Html, o: Option<Html>): Html { <p on:click={Typed(t)}>{h}{Option.withDefault(o, h)}</p> }",
            "with `Html<Event>`",
            "(t: Text, h: Html<Event>, o: Option<Html<Event>>): Html<Event> { <p on:click={Typed(t)}>{h}{Option.withDefault(o, h)}</p> }",
        ),
        (
            "(ts: List<Text>): List<Html> { List.map(ts, fn(t) => <li on:click={Typed(t)}>{t}</li>) }",
            "with `List<Html<Event>>`",
            "(ts: List<Text>): List<Html<Event>> { List.map(ts, fn(t) => <li on:click={Typed(t)}>{t}</li>) }",
        ),
        ("(): Attribute { Html.on(\"click\", Click) }", "with `Attribute<Event>`", "(): Attribute<Event> { Html.on(\"click\", Click) }"),
        (
            "(): Int / {Db, Fail<Int>} { Fail.fail(\"no\") }",
            "or make it the `Fail<Int>` that the signature has",
            "(): Int / {Fail<Text>, Db} { Fail.fail(\"no\") }",
        ),
        ("(): Int { Fail.fail(None) }", "with a type where this has a `_`: `/ {Fail<Option<_>>}`", ""),
    ];
    check(&functions.map(|(written, words, fixed)| (written.to_string(), words, fixed.to_string()))).await;
}

/// What is wrong with one of the effects of a set is said there, and put right there.
#[tokio::test(flavor = "multi_thread")]
async fn an_effect_is_fixed_where_it_stands() {
    let functions = [
        ("(): Int / {Clock, Fail<Txt>} { 1 }", "a type with a similar name exists: `Text`", "(): Int / {Clock, Fail<Text>} { 1 }"),
        ("(): Int / {Fail<List<Usr>>, Log} { 1 }", "a type with a similar name exists: `User`", "(): Int / {Fail<List<User>>, Log} { 1 }"),
        ("(g: fn() -> Int / {Fail<Txt>}): Int { 1 }", "a type with a similar name exists: `Text`", "(g: fn() -> Int / {Fail<Text>}): Int { 1 }"),
        ("(): Int / {Clock, Clok, Log} { 1 }", "an effect with a similar name exists: `Clock`", "(): Int / {Clock, Clock, Log} { 1 }"),
        ("(): Int / {Clock, Fial<Text>} { 1 }", "an effect with a similar name exists: `Fail`", "(): Int / {Clock, Fail<Text>} { 1 }"),
        ("(): Int / {Clock, log} { 1 }", "the effect is `Log`, with a capital letter", "(): Int / {Clock, Log} { 1 }"),
        ("(): Int / {Clock, Db<usres>} { 1 }", "did you mean `Db<users>`?", "(): Int / {Clock, Db<users>} { 1 }"),
        (
            "(): Int { handle 1 with Fial<Text> { fail(_e) => 2 } }",
            "a local effect with a similar name exists: `Fail`",
            "(): Int { handle 1 with Fail<Text> { fail(_e) => 2 } }",
        ),
        ("(): Int / {Clock, Fail<Text, Int>} { 1 }", "write `Fail<T>`", ""),
    ];
    check(&functions.map(|(written, words, fixed)| (written.to_string(), words, fixed.to_string()))).await;
}

/// What a call leaves out gets a hole in the place that it has, going by the types of the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_argument_is_a_hole_where_it_goes() {
    let calls = [
        ("List.take(xs)", "List.take(xs, ?arg2)"),
        ("List.take(xs,)", "List.take(xs, ?arg2,)"),
        ("List.take((xs))", "List.take((xs), ?arg2)"),
        ("List.take(2)", "List.take(?arg1, 2)"),
        ("List.take()", "List.take(?arg1, ?arg2)"),
        ("xs |> List.take", "xs |> List.take(?arg2)"),
        ("xs |> List.take()", "xs |> List.take(?arg2)"),
        ("List.fold(xs, fn(a, b) => a + b)", "List.fold(xs, ?arg2, fn(a, b) => a + b)"),
        ("xs |> List.fold(fn(a, b) => a + b)", "xs |> List.fold(?arg2, fn(a, b) => a + b)"),
        ("xs |> List.fold(0)", "xs |> List.fold(0, ?arg3)"),
        ("Response.error(\"no\")", "Response.error(?arg1, \"no\")"),
        ("Map.insert(m, 1)", "Map.insert(m, ?arg2, 1)"),
        ("Map.insert(m, \"a\")", "Map.insert(m, \"a\", ?arg3)"),
        // It isn't clear how to pipe the second of two.
        ("2 |> List.take", "2 |> List.take"),
    ];
    let mut cb = load(&[]).await.cb;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for (written, fixed) in calls {
        let source = |body: &str| format!("fn f(xs: List<Int>, m: Map<Text, Int>): Int {{ let _x = {body}; List.length(xs) + Map.size(m) }}");
        let r = cb.fix_source(&ns, &source(written), &FixOptions { holes: true, ..Default::default() }).await.unwrap();
        assert_eq!(r.source, source(fixed));
    }
}

/// A file of an app as somebody else would write it. What is said of the last chain has no edit,
/// which would take the comment out.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_full_of_methods_is_fixed() {
    let written = r##"
type Order = { id: Int, customer: Text, paid: Bool, cents: Int }

fn total(orders: List<Order>): Int {
  orders
    .filter(fn(o) => o.paid)
    .map(fn(o) => o.cents)
    .sum()
}

fn line(o: Order): Text {
  // The number comes first.
  "#" ++ o.id.toString() ++ " " ++ o.customer.trim().toUpperCase()
}

fn page(req: Request, orders: List<Order>): Response {
  let name = req.query("name").unwrapOr("nobody");
  if name.length == 0 {
    Response.html("<p>Who?</p>")
  } else {
    Response.json(orders.filter(fn(o) => o.customer == name))
  }
}

fn payers(orders: List<Order>): Text {
  orders.map(fn(o) => o.customer)
    // Each of them once.
    .distinct()
    .join(", ")
}
"##;
    let fixed = r##"
type Order = { id: Int, customer: Text, paid: Bool, cents: Int }

fn total(orders: List<Order>): Int {
  List.sum(List.map(List.filter(orders, fn(o) => o.paid), fn(o) => o.cents))
}

fn line(o: Order): Text {
  // The number comes first.
  "#" ++ Int.toText(o.id) ++ " " ++ Text.upper(Text.trim(o.customer))
}

fn page(req: Request, orders: List<Order>): Response {
  let name = Option.withDefault(Request.query(req, "name"), "nobody");
  if Text.length(name) == 0 {
    Response.html(200, <p>Who?</p>)
  } else {
    Response.json(200, List.filter(orders, fn(o) => o.customer == name))
  }
}

fn payers(orders: List<Order>): Text {
  List.map(orders, fn(o) => o.customer)
    // Each of them once.
    .distinct()
    .join(", ")
}
"##;
    let mut cb = load(&[]).await.cb;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let r = cb.fix_source(&ns, written, &FixOptions { maybe: true, ..Default::default() }).await.unwrap();
    assert_eq!(r.source, fixed);
    let [left] = &r.remaining[..] else { panic!("{:?}", r.remaining) };
    assert_eq!((&left["def"], &left["help"]), (&json!("payers"), &json!([{"message": "there are no methods: call `List.dedup` with it"}])));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_type_from_elsewhere_is_known() {
    let one = |t: &str| if t.is_empty() { String::new() } else { format!("(_x: {t}): Int {{ 1 }}") };
    check(&OTHER_TYPES.iter().map(|(written, words, fixed)| (one(written), *words, one(fixed))).collect::<Vec<_>>()).await;
}

/// Each name of another language is in the tables once, isn't also one of ours, and leads to
/// something that is there. So does what the words show as code.
#[tokio::test(flavor = "multi_thread")]
async fn the_tables_of_other_names_fit_the_names_here() {
    let Loaded { cb, ns: names } = load(&[]).await;
    let is_std_type = |n: &str| names.get(&format!("std.{n}")).is_some_and(|h| cb.is_type_hash(h));
    let is_type = |n: &str| n == "Never" || is_builtin_type(n) || typedef_key(n).is_some() || is_std_type(n);
    let ours = names.keys().map(|n| n.strip_prefix("std.").unwrap_or(n).to_string()).filter(|n| !is_type(n));
    let functions: BTreeSet<String> = ours.chain(function_names().chain(["Ok", "Err", "Some", "Fail.fail", "Order.compare"]).map(String::from)).collect();
    let is_module = |n: &str| functions.iter().any(|f| f.strip_prefix(n).is_some_and(|rest| rest.starts_with('.')));
    let code = regex::Regex::new(r"\b[A-Z][A-Za-z]*\.[a-z][A-Za-z]*").unwrap();
    let (mut wrong, mut seen) = (vec![], BTreeSet::new());
    for (module, others, here) in FUNCTIONS {
        for other in others.split(' ') {
            let whole = if module.is_empty() { other.to_string() } else { format!("{module}.{other}") };
            if functions.contains(&whole) {
                wrong.push(format!("{whole} is one of ours"));
            }
            // In a module, a name is the same in any case.
            if !seen.insert(if module.is_empty() { whole.clone() } else { whole.replace('_', "").to_lowercase() }) {
                wrong.push(format!("{whole} is there twice"));
            }
        }
        let shown: Vec<&str> = match here {
            Here::Named(n) => vec![n],
            Here::Written(words) => code.find_iter(words).map(|m| m.as_str()).collect(),
        };
        wrong.extend(shown.iter().filter(|n| !functions.contains(**n)).map(|n| format!("{module}.{others} leads to {n}, which isn't there")));
    }
    let types = TYPES.iter().map(|(others, here)| (others, if let Here::Named(n) = here { Some(*n) } else { None }));
    for (kind, (others, here), is_ours) in
        types.map(|t| ("type", t, &is_type as &dyn Fn(&str) -> bool)).chain(MODULES.iter().map(|(others, n)| ("module", (others, Some(*n)), &is_module as _)))
    {
        for other in others.split(' ') {
            if is_ours(other) {
                wrong.push(format!("the {kind} {other} is one of ours"));
            }
            if !seen.insert(format!("{kind} {other}")) {
                wrong.push(format!("the {kind} {other} is there twice"));
            }
        }
        if let Some(n) = here.filter(|n| !is_ours(n)) {
            wrong.push(format!("the {kind} {others} leads to {n}, which isn't there"));
        }
    }
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
}
