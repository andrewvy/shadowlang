//! A step is about the same amount of work whatever takes it: builtins, native std functions and
//! `==` pay for the size of what they are given (`shadow-runtime/src/cost.rs`).
//!
//! Each `cost.*` function below makes its data from `n` and calls one builtin `k` times on it, so
//! the difference between two `k`s is what one call takes. To see what a step of each covers on
//! your machine (run by hand, since times differ between machines):
//!
//! cargo test --profile quick -p shadow-libs --test it costs:: -- --ignored --nocapture

use crate::common::{Loaded, load_with, photo};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value, show_value};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

const SRC: &str = r#"
type cost.R = { id: Int, name: Text }
type cost.Box = { a: Json }
type cost.Tree = Leaf | Node(cost.Tree, cost.Tree)

fn cost.text(n: Int): Text { std.Text.repeat("abcdefgh", n / 8) }
fn cost.accented(n: Int): Text { std.Text.repeat("åßcdéfgh", n / 11) }
fn cost.csv(n: Int): Text { std.Text.repeat("abcdefg,", n / 8) }
fn cost.ints(n: Int): List<Int> { List.range(0, n) }
fn cost.mixed(n: Int): List<Int> { List.map(List.range(0, n), fn(i: Int) => i * 7919 % 10007) }
fn cost.texts(n: Int): List<Text> { List.map(List.range(0, n), fn(i: Int) => "item number " ++ Int.toText(i)) }
fn cost.records(n: Int): List<cost.R> { List.map(List.range(0, n), fn(i: Int) => cost.R { id: i * 7919 % 10007, name: "item number " ++ Int.toText(i) }) }
fn cost.json(n: Int): Json { Json.from(cost.records(n / 32)) }
fn cost.decoded(j: Json): Result<List<cost.R>, HttpError> { Json.decode(j) }
fn cost.shown<a: Show>(x: a): Text { Show.show(x) }
fn cost.bytes(n: Int): Bytes { Bytes.fromText(cost.text(n)) }
fn cost.items(n: Int): List<Html<Never>> { List.map(cost.texts(n), fn(x: Text) => <li>{x}</li>) }
fn cost.answer(n: Int): Response { List.fold(List.range(0, n), Response.ok("hi"), fn(r: Response, i: Int) => Response.withHeader(r, "x-" ++ Int.toText(i), "v")) }
fn cost.key(): Secret<Text> / {Random} { Signing.newKey() }

// 2^n leaves in n + 1 distinct values, since each level uses the one below twice.
fn cost.tree(n: Int): cost.Tree { if n == 0 { Leaf } else { let t = cost.tree(n - 1); Node(t, t) } }
fn cost.walkEqual(): Bool { let a = cost.tree(40); let b = cost.tree(40); a == b }
fn cost.walkSame(): Bool { let a = cost.tree(40); let b = a; a == b }
fn cost.walkContains(): Bool { List.contains([cost.tree(40)], cost.tree(40)) }
fn cost.walkDedup(): List<cost.Tree> { List.dedup([cost.tree(40), cost.tree(40)]) }
fn cost.walkSort(): List<cost.Tree> { List.sort([cost.tree(40), cost.tree(40)]) }
fn cost.walkMax(): Option<cost.Tree> { List.max([cost.tree(40), cost.tree(40)]) }
fn cost.walkCompare(): Bool { Order.compare(cost.tree(40), cost.tree(40)) == Equal }
fn cost.walkShow(): Text { cost.shown(cost.tree(40)) }
fn cost.walkHash(): Int { Hash.hash(cost.tree(40)) }

// `k` calls of `f`, whose answers say whether to count.
fn cost.times(k: Int, f: fn(Int) -> Bool): Int { List.fold(List.range(0, k), 0, fn(a: Int, i: Int) => if f(i) { a + 1 } else { a }) }

// ---------- texts ----------
fn cost.t.concat(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => (t ++ "x") == "") }
fn cost.t.concatMark(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => (t ++ "\u{301}") == "") }
fn cost.t.length(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.length(t) == 0) }
fn cost.t.upper(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => Text.upper(t) == "") }
fn cost.t.upperAccented(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.upper(t) == "") }
fn cost.t.trim(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.trim(t) == "") }
fn cost.t.contains(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => Text.contains(t, "hz")) }
fn cost.t.containsAccented(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.contains(t, "hz")) }
fn cost.t.containsHalves(k: Int, n: Int): Int { let t = std.Text.repeat("🇳🇴", n / 8); let half = std.Text.repeat("🇴🇳", n / 16); cost.times(k, fn(i: Int) => Text.contains(t, half)) }
fn cost.t.startsWith(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.startsWith(t, "å")) }
fn cost.t.split(k: Int, n: Int): Int { let t = cost.csv(n); cost.times(k, fn(i: Int) => List.isEmpty(Text.split(t, ","))) }
fn cost.t.chars(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => List.isEmpty(Text.chars(t))) }
fn cost.t.charsAccented(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => List.isEmpty(Text.chars(t))) }
fn cost.t.substring(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => Text.substring(t, 1, 5) == "") }
fn cost.t.codePoints(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => List.isEmpty(Text.codePoints(t))) }
fn cost.t.fromCodePoints(k: Int, n: Int): Int { let xs = Text.codePoints(cost.text(n)); cost.times(k, fn(i: Int) => Text.fromCodePoints(xs) == None) }
fn cost.t.join(k: Int, n: Int): Int { let xs = Text.split(cost.csv(n), ","); cost.times(k, fn(i: Int) => Text.join(xs, ",") == "") }
fn cost.t.toInt(k: Int, n: Int): Int { let t = std.Text.repeat("1", n); cost.times(k, fn(i: Int) => Text.toInt(t) == None) }
fn cost.t.equal(k: Int, n: Int): Int { let a = cost.text(n); let b = cost.text(n); cost.times(k, fn(i: Int) => a == b) }

// ---------- native std functions ----------
fn cost.s.endsWith(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => std.Text.endsWith(t, "h")) }
fn cost.s.lines(k: Int, n: Int): Int { let t = std.Text.repeat("abcdefg\n", n / 8); cost.times(k, fn(i: Int) => List.isEmpty(std.Text.lines(t))) }
fn cost.s.words(k: Int, n: Int): Int { let t = std.Text.repeat("abcdefg ", n / 8); cost.times(k, fn(i: Int) => List.isEmpty(std.Text.words(t))) }
fn cost.s.pad(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => std.Text.padStart("x", n, "0") == "") }
fn cost.s.padAccented(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => std.Text.padStart("x", n / 2, "é") == "") }
fn cost.s.repeat(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => std.Text.repeat("abcdefgh", n / 8) == "") }
fn cost.s.repeatAccented(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => std.Text.repeat("åßcdéfgh", n / 11) == "") }
fn cost.s.replace(k: Int, n: Int): Int { let t = cost.csv(n); cost.times(k, fn(i: Int) => std.Text.replace(t, ",", "; ") == "") }
fn cost.s.replaceAccented(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => std.Text.replace(t, "c", "k") == "") }
fn cost.s.truncate(k: Int, n: Int): Int { let t = cost.accented(n); cost.times(k, fn(i: Int) => std.Text.truncate(t, 10) == "") }
fn cost.s.take(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(std.List.take(xs, n - 1))) }
fn cost.s.drop(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(std.List.drop(xs, 1))) }
fn cost.s.repeated(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => List.isEmpty(std.List.repeat("x", n))) }
fn cost.s.flatten(k: Int, n: Int): Int { let xs = std.List.repeat(cost.ints(100), n / 100); cost.times(k, fn(i: Int) => List.isEmpty(std.List.flatten(xs))) }
fn cost.s.flatMap(k: Int, n: Int): Int { let xs = cost.ints(100); let ys = cost.ints(n / 100); cost.times(k, fn(i: Int) => List.isEmpty(std.List.flatMap(ys, fn(y: Int) => xs))) }
fn cost.s.indexed(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(std.List.indexed(xs))) }
fn cost.s.zip(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(std.List.zip(xs, xs))) }

// ---------- lists ----------
fn cost.l.append(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(List.append(xs, i))) }
fn cost.l.appendRecords(k: Int, n: Int): Int { let xs = cost.records(n); let r = cost.R { id: 1, name: "a" }; cost.times(k, fn(i: Int) => List.isEmpty(List.append(xs, r))) }
fn cost.l.concat(k: Int, n: Int): Int { let xs = cost.texts(n); cost.times(k, fn(i: Int) => List.isEmpty(List.concat(xs, xs))) }
fn cost.l.reverse(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(List.reverse(xs))) }
fn cost.l.sum(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.sum(xs) == 1) }
fn cost.l.range(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => List.isEmpty(List.range(0, n))) }
fn cost.l.map(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(List.map(xs, fn(x: Int) => x))) }
fn cost.l.filter(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(List.filter(xs, fn(x: Int) => true))) }
fn cost.l.fold(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.fold(xs, 0, fn(a: Int, x: Int) => a) == 1) }
fn cost.l.equal(k: Int, n: Int): Int { let a = cost.ints(n); let b = cost.ints(n); cost.times(k, fn(i: Int) => a == b) }
fn cost.l.equalRecords(k: Int, n: Int): Int { let a = cost.records(n); let b = cost.records(n); cost.times(k, fn(i: Int) => a == b) }
fn cost.l.contains(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.contains(xs, 0 - 1)) }
fn cost.l.containsRecord(k: Int, n: Int): Int { let xs = cost.records(n); let r = cost.R { id: 0 - 1, name: "a" }; cost.times(k, fn(i: Int) => List.contains(xs, r)) }
fn cost.l.max(k: Int, n: Int): Int { let xs = cost.texts(n); cost.times(k, fn(i: Int) => List.max(xs) == None) }
fn cost.l.sort(k: Int, n: Int): Int { let xs = cost.mixed(n); cost.times(k, fn(i: Int) => List.isEmpty(List.sort(xs))) }
fn cost.l.sortTexts(k: Int, n: Int): Int { let xs = List.map(cost.mixed(n), Int.toText); cost.times(k, fn(i: Int) => List.isEmpty(List.sort(xs))) }
fn cost.l.sortRecords(k: Int, n: Int): Int { let xs = cost.records(n); cost.times(k, fn(i: Int) => List.isEmpty(List.sort(xs))) }
fn cost.l.dedup(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(List.dedup(xs))) }
fn cost.l.dedupRecords(k: Int, n: Int): Int { let xs = cost.records(n); cost.times(k, fn(i: Int) => List.isEmpty(List.dedup(xs))) }
fn cost.l.show(k: Int, n: Int): Int { let xs = cost.records(n); cost.times(k, fn(i: Int) => cost.shown(xs) == "") }

// ---------- maps and sets ----------
fn cost.map(n: Int): std.Map<Int, Int> { std.Map.fromList(List.map(List.range(0, n), fn(i: Int) => std.Pair.of(i * 2, i))) }
fn cost.set(n: Int): std.Set<cost.R> { std.Set.fromList(cost.records(n)) }
fn cost.m.get(k: Int, n: Int): Int { let m = cost.map(n); cost.times(k, fn(i: Int) => std.Map.get(m, n + 1) == Some(0)) }
fn cost.m.insert(k: Int, n: Int): Int { let m = cost.map(n); cost.times(k, fn(i: Int) => std.Map.isEmpty(std.Map.insert(m, n + 1, i))) }
fn cost.m.replace(k: Int, n: Int): Int { let m = cost.map(n); cost.times(k, fn(i: Int) => std.Map.isEmpty(std.Map.insert(m, n, i))) }
fn cost.m.remove(k: Int, n: Int): Int { let m = cost.map(n); cost.times(k, fn(i: Int) => std.Map.isEmpty(std.Map.remove(m, n))) }
fn cost.m.has(k: Int, n: Int): Int { let s = cost.set(n); let r = cost.R { id: n / 2, name: "a" }; cost.times(k, fn(i: Int) => std.Set.has(s, r)) }
fn cost.m.add(k: Int, n: Int): Int { let s = cost.set(n); let r = cost.R { id: n / 2, name: "a" }; cost.times(k, fn(i: Int) => std.Set.isEmpty(std.Set.insert(s, r))) }
fn cost.m.fill(k: Int, n: Int): Int { cost.times(k, fn(i: Int) => std.Map.isEmpty(List.fold(cost.mixed(n), std.Map.empty(), fn(m: std.Map<Int, Int>, x: Int) => std.Map.insert(m, x, x)))) }

// ---------- bytes ----------
fn cost.b.fromText(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => Bytes.size(Bytes.fromText(t)) == 0) }
fn cost.b.toText(k: Int, n: Int): Int { let b = Bytes.fromText(cost.accented(n)); cost.times(k, fn(i: Int) => Bytes.toText(b) == None) }
fn cost.b.slice(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Bytes.size(Bytes.slice(b, 1, n)) == 0) }
fn cost.b.concat(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Bytes.size(Bytes.concat(b, b)) == 0) }
fn cost.b.join(k: Int, n: Int): Int { let bs = std.List.repeat(cost.bytes(64), n / 64); cost.times(k, fn(i: Int) => Bytes.size(Bytes.join(bs)) == 0) }
fn cost.b.find(k: Int, n: Int): Int { let b = cost.bytes(n); let c = Bytes.fromText("hz"); cost.times(k, fn(i: Int) => Bytes.find(b, c, 0) == Some(0)) }
fn cost.b.toList(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => List.isEmpty(Bytes.toList(b))) }
fn cost.b.fromList(k: Int, n: Int): Int { let xs = Bytes.toList(cost.bytes(n)); cost.times(k, fn(i: Int) => Bytes.fromList(xs) == None) }
fn cost.b.base64(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Bytes.base64(b) == "") }
fn cost.b.fromBase64(k: Int, n: Int): Int { let t = Bytes.base64(cost.bytes(n)); cost.times(k, fn(i: Int) => Bytes.fromBase64(t) == None) }
fn cost.b.hex(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Bytes.hex(b) == "") }
fn cost.b.events(k: Int, n: Int): Int { let b = Bytes.fromText(std.Text.repeat("data: hello world\n\n", n / 19)); cost.times(k, fn(i: Int) => List.isEmpty(EventDecoder.feed(EventDecoder.new(), b).events)) }

// ---------- JSON ----------
fn cost.j.parse(k: Int, n: Int): Int { let t = Json.encode(cost.json(n)); cost.times(k, fn(i: Int) => Json.parse(t) == None) }
fn cost.j.encode(k: Int, n: Int): Int { let xs = cost.records(n / 32); cost.times(k, fn(i: Int) => Json.encode(xs) == "") }
fn cost.j.encodeText(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => Json.encode(t) == "") }
fn cost.j.from(k: Int, n: Int): Int { let xs = cost.records(n / 32); cost.times(k, fn(i: Int) => Json.isNull(Json.from(xs))) }
fn cost.j.get(k: Int, n: Int): Int { let j = Json.from(cost.Box { a: cost.json(n) }); cost.times(k, fn(i: Int) => Option.isSome(Json.get(j, "a"))) }
fn cost.j.list(k: Int, n: Int): Int { let j = cost.json(n); cost.times(k, fn(i: Int) => Json.list(j) == None) }
fn cost.j.equal(k: Int, n: Int): Int { let a = cost.json(n); let b = cost.json(n); cost.times(k, fn(i: Int) => a == b) }
fn cost.j.canonical(k: Int, n: Int): Int { let j = cost.json(n); cost.times(k, fn(i: Int) => Json.canonical(j) == "") }
fn cost.j.without(k: Int, n: Int): Int { let j = cost.json(n); cost.times(k, fn(i: Int) => Json.isNull(Json.without(j, "x"))) }
fn cost.j.hash(k: Int, n: Int): Int { let j = cost.json(n); cost.times(k, fn(i: Int) => Hash.of(j) == "") }
fn cost.j.matches(k: Int, n: Int): Int { let j = cost.json(n); let h = Hash.of(j); cost.times(k, fn(i: Int) => Hash.matches(h, j)) }
fn cost.j.decode(k: Int, n: Int): Int { let j = cost.json(n); cost.times(k, fn(i: Int) => match cost.decoded(j) { Ok(_) => true, Err(_) => false }) }

// ---------- pages, requests and answers ----------
fn cost.w.renderText(k: Int, n: Int): Int { let t = cost.text(n); cost.times(k, fn(i: Int) => Html.render(<p>{t}</p>) == "") }
fn cost.w.renderList(k: Int, n: Int): Int { let xs = cost.items(n / 32); let h = <ul>{xs}</ul>; cost.times(k, fn(i: Int) => Html.render(h) == "") }
fn cost.w.children(k: Int, n: Int): Int { let xs = cost.items(n); cost.times(k, fn(i: Int) => Html.render(Html.map(Html.fragment([Html.el("br", [], []), Html.text("a")]), fn(m: Never) => m)) == "" || List.isEmpty([Html.el("ul", [], xs)])) }
fn cost.w.attributes(k: Int, n: Int): Int { let xs = List.map(cost.ints(n), fn(i: Int) => Html.attr("data-" ++ Int.toText(i), "v")); cost.times(k, fn(i: Int) => List.isEmpty([Html.el("ul", xs, [])])) }
fn cost.w.answerHtml(k: Int, n: Int): Int { let xs = cost.items(n / 32); let h = <ul>{xs}</ul>; cost.times(k, fn(i: Int) => Response.status(Response.html(200, h)) == 0) }
fn cost.w.answerJson(k: Int, n: Int): Int { let xs = cost.records(n / 32); cost.times(k, fn(i: Int) => Response.status(Response.json(200, xs)) == 0) }
fn cost.w.withHeader(k: Int, n: Int): Int { let r = cost.answer(n); cost.times(k, fn(i: Int) => Response.status(Response.withHeader(r, "y", "z")) == 0) }
fn cost.w.header(k: Int, n: Int): Int { let r = cost.answer(n); cost.times(k, fn(i: Int) => Response.header(r, "nope") == None) }
fn cost.w.headerNames(k: Int, n: Int): Int { let r = cost.answer(n); cost.times(k, fn(i: Int) => List.isEmpty(Response.headerNames(r))) }
fn cost.w.withQuery(k: Int, n: Int): Int { let r = List.fold(cost.ints(n), Request.get("/"), fn(r: Request, i: Int) => Request.withQuery(r, Int.toText(i), "v")); cost.times(k, fn(i: Int) => Request.path(Request.withQuery(r, "y", "z")) == "") }
fn cost.w.requestJson(k: Int, n: Int): Int { let r = Request.new("POST", "/", Json.encode(cost.json(n))); cost.times(k, fn(i: Int) => Request.json(r) == None) }
fn cost.w.cookie(k: Int, n: Int): Int { let r = Request.withHeader(Request.get("/"), "cookie", std.Text.repeat("a=b; ", n / 5)); cost.times(k, fn(i: Int) => Request.cookie(r, "c") == None) }
fn cost.w.secretEquals(k: Int, n: Int): Int { let t = cost.text(n); let s = Secret.wrap(t); cost.times(k, fn(i: Int) => Secret.equals(s, t)) }

// ---------- signatures, hashes, tasks ----------
fn cost.c.hash(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Crypto.hash("sha256", b) == None) }
fn cost.c.sha3(k: Int, n: Int): Int { let b = cost.bytes(n); cost.times(k, fn(i: Int) => Crypto.hash("sha3-512", b) == None) }
fn cost.c.task(k: Int, n: Int): Int { let xs = cost.ints(n); cost.times(k, fn(i: Int) => List.isEmpty(Task.map(xs, fn(x: Int) => x))) }
fn cost.c.sign(k: Int, n: Int): Int / {Random} { let key = cost.key(); let b = cost.bytes(n); cost.times(k, fn(i: Int) => match Signing.sign(key, b) { Ok(_) => true, Err(_) => false }) }
fn cost.c.verify(k: Int, n: Int): Int / {Random} { let key = cost.key(); let b = cost.bytes(n); let p = Signing.publicKey(key) |> std.Result.withDefault(""); let s = Signing.sign(key, b) |> std.Result.withDefault(""); cost.times(k, fn(i: Int) => Signing.verify(p, b, s)) }
fn cost.c.publicKey(k: Int, n: Int): Int / {Random} { let key = cost.key(); cost.times(k, fn(i: Int) => match Signing.publicKey(key) { Ok(_) => true, Err(_) => false }) }

// ---------- pictures of n pixels ----------
asset cost.photo = "photo.png"
fn cost.picture(n: Int): Pixels / {Derive} { Image.resize(Image.decode(cost.photo), n / 20, 20) }
fn cost.wide(p: Pixels): Bool { Image.width(p) > 0 }
fn cost.drawn(k: Int, f: fn(Int) -> Bool / {Derive}): Int / {Derive} { List.fold(List.range(0, k), 0, fn(a: Int, i: Int) => if f(i) { a + 1 } else { a }) }
fn cost.p.decodeJpeg(k: Int, n: Int): Int / {Derive} { let a = Image.encode(cost.picture(n), "jpeg", 80); cost.drawn(k, fn(i: Int) => cost.wide(Image.decode(a))) }
fn cost.p.decodePng(k: Int, n: Int): Int / {Derive} { let a = Image.encode(cost.picture(n), "png", 80); cost.drawn(k, fn(i: Int) => cost.wide(Image.decode(a))) }
fn cost.p.crop(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => cost.wide(Image.crop(p, 0, 0, n / 20, 19))) }
fn cost.p.grow(k: Int, n: Int): Int / {Derive} { let p = Image.decode(cost.photo); cost.drawn(k, fn(i: Int) => cost.wide(Image.resize(p, n / 20, 20))) }
fn cost.p.shrink(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => cost.wide(Image.resize(p, 8, 8))) }
fn cost.p.avif(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => Asset.size(Image.encode(p, "avif", 60)) > 0) }
fn cost.p.avifGood(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => Asset.size(Image.encode(p, "avif", 100)) > 0) }
fn cost.p.jpeg(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => Asset.size(Image.encode(p, "jpeg", 80)) > 0) }
fn cost.p.png(k: Int, n: Int): Int / {Derive} { let p = cost.picture(n); cost.drawn(k, fn(i: Int) => Asset.size(Image.encode(p, "png", 100)) > 0) }
"#;

/// The answer, the steps used and the seconds of one run, in a coroutine as a server runs it
/// (where each branch of a `Task` call gets one of its own).
fn run(defs: &Arc<dyn Defs>, h: &str, k: i64, n: i64, compiled: bool) -> (String, i64, f64) {
    const FUEL: i64 = 10_000_000_000;
    let (defs, h) = (defs.clone(), h.to_string());
    let body = move || {
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(FUEL) }).compiled(compiled);
        let t = Instant::now();
        let r = rt.call(&h, vec![Value::Int(k), Value::Int(n)]);
        let secs = t.elapsed().as_secs_f64();
        (r.map(|v| show_value(&v)).unwrap_or_else(|e| format!("{}: {}", e.code, e.text)), FUEL - rt.fuel_left(), secs)
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(shadow_runtime::co::run(body)).unwrap()
}

async fn loaded() -> (Loaded, Arc<dyn Defs>, Vec<String>) {
    shadow_deploy::platform::install();
    let l = load_with(&[SRC], false, vec![("photo.png".into(), photo())]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let names = l.ns.keys().filter(|n| n.strip_prefix("cost.").is_some_and(|n| n.contains('.'))).cloned().collect();
    (l, defs, names)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_pays_for_the_size_of_its_data_compiled_or_not() {
    let (l, defs, names) = loaded().await;
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let h = &l.ns[name];
                    let call = |n: i64| {
                        let (a, once, _) = run(&defs, h, 1, n, true);
                        let (b, evaluated, _) = run(&defs, h, 1, n, false);
                        assert_eq!((name, &a, once), (name, &b, evaluated), "compiled and evaluated differ for n = {n}");
                        assert!(a.parse::<i64>().is_ok(), "{name} answered {a}");
                        run(&defs, h, 3, n, true).1 - run(&defs, h, 2, n, true).1
                    };
                    let (small, large) = (call(200), call(2000));
                    // A key is as large as another, and adding to a list copies its last block.
                    let grows = !["publicKey", "l.append", "l.appendRecords"].iter().any(|s| name.ends_with(s));
                    assert!(small > 0 && (!grows || large > small), "{name}: a call takes {small} steps on 200, {large} on 2000");
                }
            });
        }
    });
}

/// A value that holds the same part many times is quick to build and endless to walk.
#[tokio::test(flavor = "multi_thread")]
async fn a_walk_over_a_value_stops_with_the_run() {
    let (l, defs, _) = loaded().await;
    let walks: Vec<_> = l.ns.keys().filter(|n| n.starts_with("cost.walk")).collect();
    assert_eq!(walks.len(), 9);
    for name in walks {
        for compiled in [false, true] {
            let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(500_000) });
            let e = rt.compiled(compiled).call(&l.ns[name], vec![]).map(|v| show_value(&v)).expect_err(name);
            assert_eq!(e.code, "fuel", "{name}, compiled: {compiled}: {}", e.text);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn what_a_step_covers() {
    let (l, defs, names) = loaded().await;
    let only = std::env::var("COST").unwrap_or_default(); // a part of the names to run
    // On a thread of its own: `run` starts an executor, which a test's own thread already has.
    std::thread::scope(|s| {
        s.spawn(|| {
            println!("{:28} {:>9} {:>12} {:>12} {:>9}", "", "n", "steps/call", "us/call", "ns/step");
            for name in names.iter().filter(|n| n.contains(&only)) {
                let h = &l.ns[name];
                let n = if name.contains(".c.") || ["eader", "Query", "eaderNames"].iter().any(|s| name.ends_with(s)) { 2_000 } else { 50_000 };
                // As many calls as take 5 ms, on data large enough that the call is all there is.
                let time = |k: i64| run(&defs, h, k, n, true).2;
                let once = time(1).min(time(1));
                let mut k = 2;
                while k < 5_000 && time(1 + k) - once < 0.005 {
                    k *= 3;
                }
                let best = |k: i64| (0..3).map(|_| run(&defs, h, k, n, true)).min_by(|a, b| a.2.total_cmp(&b.2)).unwrap();
                let ((_, f0, t0), (a, f, t)) = (best(1), best(1 + k));
                let (steps, us) = ((f - f0) as f64 / k as f64, (t - t0) * 1e6 / k as f64);
                println!("{name:28} {n:9} {steps:12.0} {us:12.2} {:9.1}   {}", us * 1000.0 / steps, &a[..a.len().min(40)]);
            }
        });
    });
}
