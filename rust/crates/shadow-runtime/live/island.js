// How an island's script starts: with the elements that live.shd gives it, and what the server put in them.
const given = j => {
  if (Array.isArray(j)) return j.map(given);
  if (typeof j != "object" || j === null) return j;
  const { $: kind, a } = j;
  if (kind === 0) return tag(0, given(a));
  if (kind === 1) return BigInt(a);
  if (kind === 2) return un(Json_parse(a));
  if (kind !== undefined) return tag(kind, ...given(a));
  return Object.fromEntries(Object.entries(j).map(([k, x]) => [k, given(x)]));
};
const identical = (a, b) => a === b;
const dataFirst = (a, b) => Array.isArray(a) ? { first: a, second: b } : { first: b, second: a };
// What `f` made of the things in a list, kept for the next time: a view is pure, so the same thing looks the same as long as
// what `f` reads around it (`held`) is the same. `site` is another one for each place in the code (a template's strings are).
const drawn = new WeakMap();
const rows = site => (held, xs, f) => {
  let k = drawn.get(site);
  if (!k || held.some((x, i) => x !== k.held[i])) drawn.set(site, k = { held, known: new WeakMap(), plain: new Map() });
  if (k.xs !== xs) {
    // Texts and numbers are kept until the next list, the rest as long as it is there.
    const was = k.plain, now = k.plain = new Map();
    k.all = xs.map(x => {
      const own = typeof x == "object" && x !== null, by = own ? k.known : now;
      let y = by.get(x);
      if (!y) by.set(x, y = (own ? null : was.get(x)) ?? f(x));
      return y;
    });
    k.xs = xs;
  }
  return k.all;
};
// A part of a view, for as long as what it reads is the same.
const part = site => (held, make) => {
  let k = drawn.get(site);
  if (!k || held.some((x, i) => x !== k.held[i])) drawn.set(site, k = { held, all: make() });
  return k.all;
};
const begin = (first, next, init, turn, view) => {
  const read = n => given(JSON.parse(n.getAttribute("input")));
  model = first();
  addEventListener('hashchange', () => send("moved"));
  update = (s, e) => { try { return next(read, init, turn, view, s, e); } catch (y) { console.error(y); return next(read, init, turn, view, s, { ...e, name: "failed" }); } };
  for (const target of doc.currentScript.of) send("begin", { target });
};
