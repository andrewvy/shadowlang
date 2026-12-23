// Runs data/live.js against a stub browser and checks `live-when="every 2s"`: the part is loaded
// again and again while the page is on the screen, keeps the nodes that didn't change, asks a
// server in trouble less often, and stops when the server says so or the part is gone.
// Usage: node live_every.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

// Just enough of the DOM: an element that holds text nodes.
class Part {
  constructor(attrs, ...texts) { this.attrs = attrs; this.isConnected = true; this.children = []; this.childNodes = []; texts.forEach(t => this.insertBefore(this.text(t), null)); }
  text(data) {
    const up = this, all = this.childNodes;
    return { nodeType: 3, nodeName: "#text", data, get nextSibling() { return all[all.indexOf(this) + 1] || null; }, remove() { all.splice(all.indexOf(this), 1); }, up };
  }
  get firstChild() { return this.childNodes[0] || null; }
  insertBefore(n, at) { this.childNodes.splice(at ? this.childNodes.indexOf(at) : this.childNodes.length, 0, n.up === this ? n : this.text(n.data)); }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
}
const part = new Part({ "live-src": "/steps", "live-when": "every 2s" }, "waiting");
const odd = new Part({ "live-src": "/odd", "live-when": "every 0s" });
const on = {}, fetched = [], timers = [];
let answer, changed;
const g = {
  document: {
    readyState: "complete", documentElement: {}, hidden: false,
    addEventListener(t, f, o) { if (o && o.once) on[t] = f; },
    querySelectorAll: q => (q === '[live-src][live-when^="every "]' ? [part, odd] : []),
    createElement: () => ({ set innerHTML(t) { this.content = new Part({}, ...t.split("|")); } }),
  },
  MutationObserver: class { constructor(f) { changed = f; } observe() {} },
  fetch: async (url, o) => {
    fetched.push([url, o.headers["x-live"]]);
    if (answer.down) throw new TypeError("Failed to fetch");
    return { ok: !answer.status, redirected: !!answer.moved, status: answer.status || 200, headers: new Map(answer.last ? [["x-live", "last"]] : []), text: async () => answer.text };
  },
  setTimeout: (f, ms) => { timers.push([f, ms]); return timers.length; }, clearTimeout() {},
  location: { href: "https://app.test/", origin: "https://app.test" }, URL, JSON, String, Promise, Map, Set,
  window: {}, addEventListener(t, f, o) { if (o && o.once) on[t] = f; }, requestAnimationFrame() {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
const settle = async () => { for (let i = 0; i < 6; i++) await new Promise(r => setImmediate(r)); };
// Runs the one timer there is, and answers with how long it waited and how often the server was asked.
const tick = async a => { answer = a; fetched.length = 0; assert.strictEqual(timers.length, 1); const [f, ms] = timers.pop(); f(); await settle(); return [ms, fetched.length]; };
const says = () => part.childNodes.map(n => n.data);

(async () => {
  // It asks after 2 seconds, not at once: the page came with the newest.
  assert.deepStrictEqual(fetched, []);
  assert.deepStrictEqual(await tick({ text: "web1|starting" }), [2000, 1]);
  assert.deepStrictEqual([fetched[0], says()], [["/steps", "1"], ["web1", "starting"]]);

  // What stays the same stays the same node.
  const [name, state] = part.childNodes;
  assert.deepStrictEqual(await tick({ text: "web1|runs" }), [2000, 1]);
  assert.ok(part.childNodes[0] === name && part.childNodes[1] === state);
  assert.deepStrictEqual(says(), ["web1", "runs"]);

  // A server in trouble is asked less often, and so is one that sends to its sign-in page. The page keeps what it has.
  const waits = [];
  for (const a of [{ down: true }, { status: 502 }, { moved: true, text: "Sign in" }, { status: 502 }, { status: 502 }, { status: 502 }, { text: "web1|runs" }, { text: "web1|runs" }]) waits.push((await tick(a))[0] / 1000);
  assert.deepStrictEqual([waits, says()], [[2, 4, 8, 16, 32, 60, 60, 2], ["web1", "runs"]]);

  // Out of sight nothing is asked. Back in sight, at once.
  g.document.hidden = true;
  assert.deepStrictEqual([await tick({ text: "no" }), timers.length], [[2000, 0], 0]);
  g.document.hidden = false; answer = { text: "web1|runs 2" }; on.visibilitychange(); await settle();
  assert.deepStrictEqual([fetched.length, says()], [1, ["web1", "runs 2"]]);

  // A part that is taken out of the page stops, and starts again if it is put back.
  part.isConnected = false;
  assert.deepStrictEqual([await tick({ text: "no" }), timers.length], [[2000, 0], 0]);
  part.isConnected = true; changed(); changed();
  assert.deepStrictEqual(await tick({ text: "web1" }), [2000, 1]);

  // After the last answer nothing is asked, also when the page changes elsewhere, until the reader comes back to the window.
  const back = async a => { answer = a; fetched.length = 0; const f = on.focus; delete on.focus; f(); await settle(); return [fetched.length, says(), timers.length]; };
  await tick({ text: "done", last: true }); changed();
  assert.deepStrictEqual([says(), timers.length], [["done"], 0]);
  assert.deepStrictEqual(await back({ text: "still done", last: true }), [1, ["still done"], 0]);
  // By then there may be more to come again.
  assert.deepStrictEqual(await back({ text: "starting" }), [1, ["starting"], 1]);
  assert.deepStrictEqual([await tick({ text: "done", last: true }), typeof on.focus], [[2000, 1], "function"]);

  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
