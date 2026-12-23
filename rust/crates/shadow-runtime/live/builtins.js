// Shadowlang's built-ins in JavaScript: the same answers, down to the last digit and the last character.
// One `const` at the start of a line for each; the script gets those that it uses. Names have three letters or more:
// shorter ones are for what to_js.shd names.

// ---------- values: a list is an Array, a record an object, and anything a type makes by name is a Tag ----------
const Tag = class { constructor($, a) { this.$ = $; this.a = a; } };
const tag = ($, ...a) => new Tag($, a);
const none = tag("None");
const some = x => tag("Some", x);
const listOf = a => a;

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
  if (a === b) return true;
  if (typeof a != "object" || typeof b != "object" || !a || !b) return false;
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
const Text_trim = s => { if (!joins.test(s)) return s.trim(); const x = Text_chars(s), ink = c => c.trim(); return x.slice(x.findIndex(ink), x.findLastIndex(ink) + 1).join(""); };
const Text_lower = s => s.toLowerCase().normalize("NFC");
const Text_upper = s => s.toUpperCase().normalize("NFC");
const Text_toInt = s => { s = Text_trim(s); if (!/^-?\d+$/.test(s)) return none; const b = BigInt(s); return b === BigInt.asIntN(64, b) ? some(whole(b)) : none; };

// ---------- lists ----------
const List_append = (xs, x) => [...xs, x];
const List_concat = (xs, ys) => xs.concat(ys);
const List_contains = (xs, x) => xs.some(y => equal(x, y));
const List_filter = (xs, keep) => xs.filter(x => keep(x));
const List_fold = (xs, from, f) => xs.reduce((a, x) => f(a, x), from);
const List_get = (xs, i) => i >= 0 && i < xs.length ? some(xs[i]) : none;
const List_length = xs => xs.length;
const List_map = (xs, f) => xs.map(x => f(x));
const List_range = (from, to) => { const out = []; for (let i = from; i < to; i++) out.push(i); return out; };

// ---------- options ----------
const Option_andThen = (o, f) => o === none ? o : f(o.a[0]);
const Option_isSome = o => o !== none;
const Option_map = (o, f) => o === none ? o : some(f(o.a[0]));
const Option_withDefault = (o, other) => o === none ? other : o.a[0];

// ---------- JSON ----------
const isObject = j => typeof j == "object" && j !== null && !Array.isArray(j);
const Json_parse = t => { try { return some(JSON.parse(t)); } catch { return none; } };
const Json_encode = j => JSON.stringify(j);
const Json_get = (j, key) => isObject(j) && Object.hasOwn(j, key) ? some(j[key]) : none;
const Json_at = (j, i) => Array.isArray(j) ? List_get(j, i) : none;
const Json_keys = j => isObject(j) ? Object.keys(j) : [];
const Json_list = j => Array.isArray(j) ? some(j) : none;
const Json_text = j => typeof j == "string" ? some(j) : none;
const Json_int = j => Number.isSafeInteger(j) ? some(j) : none;
const Json_bool = j => typeof j == "boolean" ? some(j) : none;
const Json_isNull = j => j === null;
const Json_object = (keys, values) => Object.fromEntries(keys.map((k, i) => [k, values[i]]));
// `()` and None are null; what a type makes by any other name isn't used, and refused.
const Json_from = x => {
  if (x === undefined || x === none) return null;
  if (Array.isArray(x)) return x.map(Json_from);
  if (typeof x != "object" || x === null) return x;
  if (x instanceof Tag) { if (x.$ === "Some") return Json_from(x.a[0]); throw Error("not JSON"); }
  return Object.fromEntries(Object.entries(x).map(([k, y]) => [k, Json_from(y)]));
};
