// Shadowlang's built-ins in JavaScript: the same answers, down to the last digit and the last character.
// One `const` at the start of a line for each; the script gets those that it uses. Names have three letters or more:
// shorter ones are for what to_js.shd names.

// ---------- values: a list is an Array, a record an object, and anything a type makes by name is a Tag ----------
const Tag = class { constructor($, a) { this.$ = $; this.a = a; } };
const tag = ($, ...a) => new Tag($, a);
// None is null, or undefined where that is what the browser says. `Some(x)` is x itself; only what could be taken for a None,
// or for such a box, is put in a box. A type's own names are texts, so 0 is none of them.
const boxed = x => x instanceof Tag && x.$ === 0;
const some = x => x == null || boxed(x) ? tag(0, x) : x;
const un = x => boxed(x) ? x.a[0] : x;

// ---------- whole numbers: numbers while they are exact, BigInt past 2^53, an error past 64 bits ----------
const whole = b => { if (b !== BigInt.asIntN(64, b)) throw Error("Int overflow"); const n = Number(b); return Number.isSafeInteger(n) ? n : b; };
const sum = (a, b, fast, slow) => { if (typeof a == "number" && typeof b == "number") { const n = fast(a, b); if (Number.isSafeInteger(n)) return n + 0; } return whole(slow(BigInt(a), BigInt(b))); };
const add = (a, b) => sum(a, b, (x, y) => x + y, (x, y) => x + y);
const sub = (a, b) => sum(a, b, (x, y) => x - y, (x, y) => x - y);
const mul = (a, b) => sum(a, b, (x, y) => x * y, (x, y) => x * y);
const div = (a, b) => { if (b === 0) throw Error("divided by 0"); return sum(a, b, (x, y) => Math.trunc(x / y), (x, y) => x / y); };
const rem = (a, b) => { if (b === 0) throw Error("divided by 0"); return sum(a, b, (x, y) => x % y, (x, y) => x % y); };
const neg = a => sub(0, a);
const Int_toText = String;

// ---------- comparing ----------
// What isn't made of values, such as an element of the page, can't be compared.
const equal = (a, b) => {
  if (a == null || b == null) return a == b;
  if (a === b) return true;
  if (typeof a != "object" || typeof b != "object") return false;
  const kind = Object.getPrototypeOf(a);
  if (kind !== Object.getPrototypeOf(b)) return false;
  if (kind === Array.prototype) return a.length === b.length && a.every((x, i) => equal(x, b[i]));
  if (kind === Tag.prototype) return a.$ === b.$ && equal(a.a, b.a);
  if (kind !== Object.prototype) throw Error("can't compare this");
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every(k => Object.hasOwn(b, k) && equal(a[k], b[k]));
};
// Text is ordered by code point. JavaScript orders by UTF-16 unit, which differs from U+D800 on.
const less = (a, b) => {
  if (typeof a != "string" || !/[\ud800-\uffff]/.test(a + b)) return a < b;
  const x = [...a], y = [...b], i = x.findIndex((c, k) => c !== y[k]);
  return i < 0 ? x.length < y.length : i < y.length && x[i].codePointAt(0) < y[i].codePointAt(0);
};
const more = (a, b) => less(b, a);
const atMost = (a, b) => !less(b, a);
const atLeast = (a, b) => !less(a, b);

// ---------- text: always NFC, and counted in characters as people see them ----------
// Whether a unit might join its neighbour. These never do, and NFC leaves each as it is: Latin, Greek, punctuation, arrows, Chinese characters.
const joins = /[^\0-\u02ff\u0370-\u0373\u0375-\u037d\u037f-\u0386\u0388-\u0482\u2010-\u2027\u2030-\u205e\u2070-\u20cf\u2100-\u2125\u2127-\u2129\u212c-\u2328\u232b-\u2adb\u2add-\u2bff\u3001-\u3029\u4e00-\u9fff]/;
// Made when it is first needed: most pages never do, and it takes some milliseconds.
const letters = { segment: s => (letters.made ??= new Intl.Segmenter("en", { granularity: "grapheme" })).segment(s) };
const Text_chars = s => joins.test(s) ? [...letters.segment(s)].flatMap(x => x.segment === "\r\n" ? ["\r", "\n"] : x.segment) : s.split("");
const cat = (a, b) => joins.test(b) ? (a + b).normalize("NFC") : a + b;
const Text_join = (xs, by) => xs.join(by).normalize("NFC");
const Text_length = s => joins.test(s) ? Text_chars(s).length : s.length;
const Text_substring = (s, from, to) => { from = Math.max(0, Number(from)); to = Math.max(from, Number(to)); return joins.test(s) ? Text_chars(s).slice(from, to).join("") : s.slice(from, to); };
// Where a text is in another one as whole characters: an accent or a joiner beside it makes it another character.
const Text_split = (s, by) => {
  if (!joins.test(s + by)) return s.split(by);
  const x = Text_chars(s), y = Text_chars(by), out = [];
  if (!y.length) return x;
  let from = 0;
  for (let i = 0; i + y.length <= x.length;) if (y.every((c, k) => c === x[i + k])) { out.push(x.slice(from, i).join("")); from = i += y.length; } else i++;
  out.push(x.slice(from).join(""));
  return out;
};
const Text_contains = (s, part) => s.includes(part) && (!part || !joins.test(s + part) || Text_split(s, part).length > 1);
const Text_startsWith = (s, part) => s.startsWith(part) && (!part || !joins.test(s + part) || Text_split(s, part)[0] === "");
const Text_codePoints = s => Array.from(s, c => c.codePointAt(0));
const Text_utf8 = s => [...new TextEncoder().encode(s)];
const Text_fromCodePoints = l => { try { const s = String.fromCodePoint(...l.map(Number)); return s.isWellFormed() ? s.normalize("NFC") : null; } catch { return null; } };
const Text_trim = s => { if (!joins.test(s)) return s.trim(); const x = Text_chars(s), ink = c => c.trim(); return x.slice(x.findIndex(ink), x.findLastIndex(ink) + 1).join(""); };
const Text_lower = s => s.toLowerCase().normalize("NFC");
const Text_upper = s => s.toUpperCase().normalize("NFC");
const Text_toInt = s => { s = Text_trim(s); if (!/^-?\d+$/.test(s)) return null; const b = BigInt(s); return b === BigInt.asIntN(64, b) ? whole(b) : null; };

// ---------- lists ----------
const List_append = (xs, x) => [...xs, x];
const List_concat = (xs, ys) => [...xs, ...ys];
const List_length = xs => xs.length;
// Only for a list that nobody else has.
const List_extend = (xs, ys) => { for (const y of ys) xs.push(y); return xs; };
const List_contains = (xs, x) => xs.some(y => equal(x, y));
const List_filter = (xs, keep) => xs.filter(x => keep(x));
const List_fold = (xs, from, f) => xs.reduce((a, x) => f(a, x), from);
const List_get = (xs, i) => i >= 0 && i < xs.length ? some(xs[i]) : null;
const List_map = (xs, f) => xs.map(x => f(x));
const List_range = (from, to) => { const out = []; for (let i = from; i < to; i = add(i, 1)) out.push(i); return out; };

const List_reverse = xs => xs.toReversed();
const List_sum = xs => xs.reduce(add, 0);
const List_isEmpty = xs => !xs.length;
const List_sort = (xs, order) => [...xs].sort(order);
// Of those that are equal, the first.
const List_max = (xs, order) => xs.length ? some(xs.reduce((a, x) => order(x, a) > 0 ? x : a)) : null;
const List_min = (xs, order) => xs.length ? some(xs.reduce((a, x) => order(x, a) < 0 ? x : a)) : null;
const List_containsBy = (xs, x, same) => xs.some(y => same(y, x));
const List_dedupBy = (xs, same) => { const out = []; for (const x of xs) if (!out.some(y => same(y, x))) out.push(x); return out; };
const List_dedup = xs => List_dedupBy(xs, equal);

// ---------- impls made from what a type looks like: `same..` compares two, `by..` says which comes first, `show..` writes one out ----------
const sameList = same => (a, b) => a.length === b.length && a.every((x, i) => same(x, b[i]));
const sameOption = same => (a, b) => a == null || b == null ? a == b : same(un(a), un(b));
const sameFields = fields => (a, b) => fields.every(([k, same]) => same(a[k], b[k]));
const sameTag = tags => (a, b) => a.$ === b.$ && tags.find(t => t[0] === a.$)[1].every((same, i) => same(a.a[i], b.a[i]));
const last = (f, by) => (...a) => f(...a, by);
const unlike = same => (a, b) => !same(a, b);
const before = order => (a, b) => order(a, b) < 0;
const by = (a, b) => less(a, b) ? -1 : less(b, a) ? 1 : 0;
const byOwn = compare => (a, b) => ({ Less: -1, Equal: 0, Greater: 1 })[compare(a, b).$];
const ordering = order => (a, b) => tag(["Less", "Equal", "Greater"][Math.sign(order(a, b)) + 1]);
const byList = order => (a, b) => { for (let i = 0; i < a.length && i < b.length; i++) { const n = order(a[i], b[i]); if (n) return n; } return a.length - b.length; };
const byOption = order => (a, b) => a == null || b == null ? (a != null) - (b != null) : order(un(a), un(b));
const byFields = fields => (a, b) => { for (const [k, order] of fields) { const n = order(a[k], b[k]); if (n) return n; } return 0; };
const byTag = tags => (a, b) => {
  const at = x => tags.findIndex(t => t[0] === x.$), i = at(a);
  if (a.$ !== b.$) return i - at(b);
  for (const [k, order] of tags[i][1].entries()) { const n = order(a.a[k], b.a[k]); if (n) return n; }
  return 0;
};
const showText = t => JSON.stringify(t);
const showList = show => xs => "[" + xs.map(x => show(x)).join(", ") + "]";
const showOption = show => x => x == null ? "None" : "Some(" + show(un(x)) + ")";
const showFields = (name, fields) => x => name + " { " + fields.map(([k, show]) => k + ": " + show(x[k])).join(", ") + " }";
const showTag = tags => x => { const shows = tags.find(t => t[0] === x.$)[1]; return x.$ + (shows.length ? "(" + shows.map((show, i) => show(x.a[i])).join(", ") + ")" : ""); };
// JSON read as a value: `read..` gives it back, or throws all that is wrong in it, each as `[where, what]`.
const Misread = class { constructor(wrong) { this.wrong = wrong; } };
const misread = (says, at = "") => { throw new Misread([[at, says]]); };
// The first 20 of what is wrong.
const told = wrong => wrong.slice(0, 20).concat(wrong.length > 20 ? "and more" : []).join("; ");
const readParts = (parts, read, at) => {
  const out = [], wrong = [];
  for (const [i, part] of parts.entries()) {
    try { out.push(read(part, i)); } catch (e) { if (!(e instanceof Misread)) throw e; for (const [inside, says] of e.wrong) wrong.push([at(part, i) + inside, says]); }
    if (wrong.length > 20) break;
  }
  if (wrong.length) throw new Misread(wrong);
  return out;
};
const found = j => {
  if (j === null || typeof j == "object") return j ? Array.isArray(j) ? "a list" : "an object" : "null";
  const t = Json_encode(j);
  return Text_length(t) > 40 ? Text_substring(t, 0, 40) + "..." : t;
};
const expected = (what, j, at) => misread("expected " + what + ", found " + found(j), at);
const readText = j => typeof j == "string" ? j : expected("Text", j);
const readBool = j => typeof j == "boolean" ? j : expected("Bool", j);
const readUnit = j => j === null ? void 0 : expected("null", j);
const readInt = j => {
  if (typeof j != "number" && typeof j != "bigint") expected("Int", j);
  if (Json_int(j) !== null) return j;
  if (typeof j == "bigint" || Number.isInteger(j)) misread("expected Int, found a number too big for Int");
  expected("Int (a whole number)", j);
};
const readList = read => j => Array.isArray(j) ? readParts(j, x => read(x), (_, i) => "[" + i + "]") : expected("a list", j);
const readOption = read => j => j === null ? null : some(read(j));
// A field that isn't there is its default, if it has one.
const readFields = (name, fields) => j => {
  if (!isObject(j)) expected("an object (" + name.replace(/~\d+$/, "") + ")", j);
  return Object.fromEntries(readParts(fields, ([k, read, word, ...by]) => [k, Object.hasOwn(j, k) ? read(j[k]) : by.length ? by[0] : word ? misread("missing (expected " + word + ")") : null], ([k]) => "." + k));
};
const readTag = tags => j => {
  const bare = typeof j == "string", name = bare ? j : isObject(j) && Object.hasOwn(j, "tag") ? j.tag : 0, it = tags.find(t => t[0] === name);
  if (!it) expected("one of " + tags.map(([k, reads]) => reads.length ? '{"tag": ' + JSON.stringify(k) + ", ...}" : JSON.stringify(k)).join(", "), j);
  const reads = it[1], xs = (!bare && Object.hasOwn(j, "values") ? j.values : null) ?? [], n = reads.length;
  if (!Array.isArray(xs)) expected("a list", xs, ".values");
  if (xs.length !== n) misread(name + " takes " + n + " value" + (n === 1 ? "" : "s") + ", found " + xs.length);
  return tag(name, ...readParts(reads, (read, i) => read(xs[i]), (_, i) => ".values[" + i + "]"));
};
// By an impl of the type's own. Its messages, and those of a part that is given, name the place from there.
const readOwn = read => j => { const r = read(j); return r.$ === "Err" ? misread(r.a[0]) : r.a[0]; };
const readPart = read => readOwn(reading(read));
const reading = read => j => {
  try { return tag("Ok", read(j)); } catch (e) { if (e instanceof Misread) return tag("Err", told(e.wrong.map(([at, says]) => (at && at.replace(/^\./, "") + ": ") + says))); throw e; }
};
const decode = read => j => { const r = reading(read)(j); return r.$ === "Ok" ? r : tag("Err", { code: "bad_request", message: r.a[0], status: 400 }); };
// What a box, a choice or another program sends for a Bool, or null.
const yesOrNo = t => /^(true|on|yes|1)$/i.test(t) || (/^(false|off|no|0)$/i.test(t) ? false : null);
// The text that was sent for a field of a form, read as its type, or what is wrong with it.
const sentInt = t => Text_toInt(t) ?? misread(" must be a whole number");
const sentBool = t => yesOrNo(Text_trim(t)) ?? misread(" must be true or false");
// As JSON would have it: as this text, without spaces that were typed around it, as the number that it is, or as yes or no.
// The first that the type takes is meant. If it takes none, the error is what it says of the first: for a type `around` a
// number (1) or a Bool (2) that is the one it is about.
const sentAs = (read, around) => t => {
  const trimmed = Text_trim(t), n = Text_toInt(t), yes = yesOrNo(trimmed);
  const texts = trimmed === t ? [t] : [t, trimmed], number = n === null ? [] : [n], truth = yes === null ? [] : [yes];
  let said;
  for (const j of around === 1 ? [...number, ...texts, ...truth] : around ? [...truth, ...texts, ...number] : [...texts, ...number, ...truth]) {
    const r = reading(read)(j);
    if (r.$ === "Ok") return r.a[0];
    said ??= ": " + r.a[0];
  }
  misread(said);
};
// What was sent for a field and is no text is null.
const noText = " is not UTF-8 text";
// All that was sent for a field that is a list. A blank is as if it was left out, unless the type has a value for it.
const gap = {};
const every = (all, read) => readParts(all, t => {
  if (t === null) misread(noText);
  try { return read(t); } catch (e) { if (Text_trim(t) || !(e instanceof Misread)) throw e; return gap; }
}, (_, i) => "[" + i + "]").filter(x => x !== gap);
// A form's fields, as a record has them. Each has a name, what reads it, what a blank is, and its default: 0 a blank is read
// as well, 1 it is as if it was left out, unless the type has a value for it, 2 it is the None of an Option, and 3 the field
// is a list. What was sent under a name is a text, or a list of them if there were several.
const form = fields => got => {
  if (!isObject(got)) return tag("Err", "the form sent no fields");
  const out = {}, wrong = [];
  for (const [name, read, blank, ...by] of fields) {
    const all = Object.hasOwn(got, name) ? [got[name]].flat().filter(t => t === null || typeof t == "string") : [];
    const sent = all.length ? all[0] : null, ink = sent !== null && (!blank || Text_trim(sent));
    const none = () => by.length ? by[0] : blank === 2 ? null : misread(" is required");
    try {
      if (blank === 3) out[name] = every(all, read);
      else if (all.length > 1) misread(" takes 1 value, found " + all.length);
      else if (all[0] === null) misread(noText);
      else if (ink) out[name] = some(read(sent));
      else if (sent === null) out[name] = none();
      else if (blank === 2) out[name] = null;
      else { const r = reading(read)(sent); out[name] = r.$ === "Ok" ? r.a[0] : none(); }
    } catch (e) { if (!(e instanceof Misread)) throw e; for (const [at, says] of e.wrong) wrong.push(name + at + says); }
  }
  return wrong.length ? tag("Err", told(wrong)) : tag("Ok", out);
};

// ---------- ending early: `?`, and `Fail` up to the `catch` around it ----------
const Quit = class { constructor(value) { this.value = value; } };
const Fault = class { constructor(value) { this.value = value; } };
const had = o => { if (o == null) throw new Quit(o); return un(o); };
const went = r => { if (r.$ === "Err") throw new Quit(r); return r.a[0]; };
const early = f => { try { return f(); } catch (e) { if (e instanceof Quit) return e.value; throw e; } };
const fault = e => { throw new Fault(e); };
const catch_ = f => { try { return tag("Ok", f()); } catch (e) { if (e instanceof Fault) return tag("Err", e.value); throw e; } };

// ---------- options ----------
const Option_andThen = (o, f) => o == null ? o : f(un(o));
const Option_isSome = o => o != null;
const Option_map = (o, f) => o == null ? o : some(f(un(o)));
const Option_withDefault = (o, other) => o == null ? other : un(o);

// ---------- JSON ----------
const isObject = j => typeof j == "object" && j !== null && !Array.isArray(j);
// Whole numbers past 2^53 stay exact, in what is read and in what is written, and one too large for any number is no JSON.
// JavaScript's own JSON would lose digits, and make it infinite.
const exact = x => { const b = BigInt(x); return Number.isSafeInteger(Number(b)) || b !== BigInt.asIntN(64, b) && b !== BigInt.asUintN(64, b) ? Number(x) : b; };
const reread = t => {
  const ts = t.match(/"(?:[^"\\]|\\.)*"|[-\w.+]+|[^\s,:]/g);
  let i = 0;
  const next = () => {
    const x = ts[i++], out = [];
    if (x === "[") { while (ts[i] !== "]") out.push(next()); i++; return out; }
    if (x === "{") { while (ts[i] !== "}") out.push([next(), next()]); i++; return Object.fromEntries(out); }
    const j = /^-?\d+$/.test(x) ? exact(x) : JSON.parse(x);
    if (j === 1 / 0 || j === -1 / 0) throw j;
    return j;
  };
  return next();
};
// What the interpreter refuses as well: half of a character (`"\\ud83d"`), and more than 127 levels.
const refused = t => {
  let deep = 0;
  for (const [x] of t.matchAll(/"(?:[^"\\]|\\.)*"|[[{\]}]/g)) {
    if (x === "[" || x === "{") { if (++deep > 127) return true; }
    else if (x === "]" || x === "}") deep--;
    else if (/\\u[dD][89a-fA-F]/.test(x) && !JSON.parse(x).isWellFormed()) return true;
  }
  return false;
};
const Json_parse = t => { try { const j = JSON.parse(t); return refused(t) ? null : some(/\d{16}|[eE]\+?\d{3}/.test(t) ? reread(t) : j); } catch { return null; } };
const Json_encode = j => {
  try { return JSON.stringify(j); } catch { }
  return typeof j == "bigint" ? String(j) : Array.isArray(j) ? "[" + j.map(Json_encode).join() + "]" : "{" + Object.entries(j).map(([k, x]) => JSON.stringify(k) + ":" + Json_encode(x)).join() + "}";
};
const Json_write = x => Json_encode(Json_from(x));
const Json_get = (j, key) => isObject(j) && Object.hasOwn(j, key) ? some(j[key]) : null;
const Json_at = (j, i) => Array.isArray(j) ? List_get(j, i) : null;
const Json_keys = j => isObject(j) ? Object.keys(j) : [];
const Json_list = j => Array.isArray(j) ? j : null;
const Json_text = j => typeof j == "string" ? j : null;
const Json_int = j => Number.isSafeInteger(j) || typeof j == "bigint" && j === BigInt.asIntN(64, j) ? j : null;
const Json_bool = j => typeof j == "boolean" ? j : null;
const Json_isNull = j => j === null;
const Json_object = (keys, values) => Object.fromEntries(keys.map((k, i) => [k, values[i]]));
// `()` and None are null, and what a type makes by any other name is that name, with what it holds.
const Json_from = x => {
  if (x == null) return null;
  if (Array.isArray(x)) return x.map(Json_from);
  if (typeof x != "object") return x;
  if (x instanceof Tag) { if (boxed(x)) return Json_from(un(x)); return x.a.length ? { tag: x.$, values: x.a.map(Json_from) } : x.$; }
  return Object.fromEntries(Object.entries(x).map(([k, y]) => [k, Json_from(y)]));
};
