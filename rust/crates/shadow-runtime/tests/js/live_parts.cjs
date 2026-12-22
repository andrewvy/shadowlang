// Runs data/live.js against a stub browser and checks what happens without a page load: parts
// that load when they are seen (`live-when="seen"`), forms that refresh parts of the page
// (`live-refresh`), and forms that send themselves when a field changes (`live-auto`).
// Usage: node live_parts.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

const on = {}, timers = [], calls = [], observed = new Set();
let see, answers = [], reloads = 0;
class El {
  constructor(attrs) { this.attrs = attrs; this.isConnected = true; this.innerHTML = "before"; }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
  hasAttribute(n) { return n in this.attrs; }
  setAttribute(n, v) { this.attrs[n] = v; }
  removeAttribute(n) { delete this.attrs[n]; }
}
class HTMLFormElement extends El {
  constructor(attrs, box) {
    super(attrs);
    this.action = "https://app.test" + attrs.action;
    this.box = box; this.elements = [box]; box.form = this; this.said = null; this.resets = 0;
  }
  querySelectorAll() { return []; }
  querySelector(q) { return q === "[live-error]" ? this.said : null; }
  prepend(el) { this.said = el; }
  reset() { this.resets++; this.box.checked = this.box.defaultChecked; }
  requestSubmit() { this.last = on.submit({ target: this, submitter: null, preventDefault() {} }); }
}
const later = new El({ "live-src": "/later", "live-when": "seen" });
const count = new El({ "live-src": "/count", id: "count" });
const g = {
  HTMLFormElement,
  document: {
    readyState: "complete", documentElement: {},
    addEventListener(t, f) { on[t] = f; },
    querySelectorAll: q => (q === "[live-src][live-when=seen]" ? [later] : []),
    getElementById: id => (id === "count" ? count : null),
    createElement: () => new El({}),
  },
  MutationObserver: class { observe() {} },
  IntersectionObserver: class {
    constructor(f, o) { see = el => f([{ isIntersecting: true, target: el }]); this.margin = o.rootMargin; }
    observe(el) { observed.add(el); }
    unobserve(el) { observed.delete(el); }
  },
  FormData: class { constructor(f) { this.f = f; } *[Symbol.iterator]() { yield ["name", "chat.post"]; if (this.f.box.checked) yield ["on", "1"]; } },
  fetch: async (url, init = {}) => {
    calls.push([url.replace("https://app.test", ""), init.body ? JSON.parse(init.body) : (init.headers || {})["x-live"]]);
    const a = answers.shift() || [200, "<p>" + url + "</p>"];
    if (a === "down") throw new TypeError("no network");
    if (a.wait) await a.wait;
    return { ok: a[0] < 300, status: a[0], statusText: "", text: async () => a[1] };
  },
  setTimeout: f => { timers.push(f); return timers.length; }, clearTimeout() {},
  location: { href: "https://app.test/", origin: "https://app.test", hash: "", assign() {}, reload() { reloads++; } },
  URL, URLSearchParams, JSON, String, Promise, Uint8Array, btoa, atob, window: {}, addEventListener() {}, requestAnimationFrame() {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(r => setImmediate(r)); };

(async () => {
  // Nothing loads before it is seen, and then once.
  assert.ok(observed.has(later) && calls.length === 0);
  answers = ["down"]; see(later); await settle();
  assert.strictEqual(later.innerHTML, "before", "what was there stays when the server is out of reach");
  assert.ok(!observed.has(later) && !later.hasAttribute("aria-busy"));
  timers.shift()(); assert.ok(observed.has(later), "seen again, it is asked for again");
  calls.length = 0; see(later); assert.ok(later.hasAttribute("aria-busy")); await settle();
  assert.deepStrictEqual([calls, later.innerHTML, observed.size, timers.length], [[["/later", "1"]], "<p>/later</p>", 0, 0]);

  // A checkbox sends its form, and only the part it names loads again.
  const box = { type: "checkbox", checked: false, defaultChecked: false };
  const tick = new HTMLFormElement({ live: "", "live-auto": "", "live-refresh": "count gone", action: "/seen" }, box);
  const change = v => { box.checked = v; on.change({ target: box }); };
  calls.length = 0; change(true); await settle();
  assert.deepStrictEqual(calls, [["/seen", { name: "chat.post", on: "1" }], ["/count", "1"]]);
  assert.deepStrictEqual([reloads, box.defaultChecked, tick.resets, count.innerHTML], [0, true, 0, "<p>/count</p>"]);
  // Changed twice while it is being sent: sent once more, as it is then.
  let go; answers = [{ 0: 200, 1: "{}", wait: new Promise(r => { go = r; }) }];
  calls.length = 0; change(false); change(true); change(false); await settle();
  assert.strictEqual(calls.length, 1); go(); await settle();
  assert.deepStrictEqual(calls.filter(c => c[0] === "/seen"), [["/seen", { name: "chat.post" }], ["/seen", { name: "chat.post" }]]);
  assert.strictEqual(box.defaultChecked, false);
  // Refused: the box goes back, and the form says why until the next try.
  answers = [[403, '{"error":{"message":"sign in again"}}']]; calls.length = 0; change(true); await settle();
  assert.deepStrictEqual([box.checked, tick.resets, tick.said.textContent, calls.length], [false, 1, "sign in again", 1]);
  change(true); await settle();
  assert.deepStrictEqual([box.checked, tick.said.textContent, tick.said.hidden], [true, "", true]);

  // Any form can refresh parts: it is emptied, and the page stays.
  const say = new HTMLFormElement({ live: "", "live-refresh": "count", action: "/say" }, { type: "text", value: "hi", defaultValue: "" });
  calls.length = 0; say.requestSubmit(); await settle();
  assert.deepStrictEqual([calls.map(c => c[0]), say.resets, reloads], [["/say", "/count"], 1, 0]);
  // Sent twice at once, it is not sent again.
  calls.length = 0; answers = [{ 0: 200, 1: "{}", wait: new Promise(r => { go = r; }) }];
  say.requestSubmit(); say.requestSubmit(); go(); await settle();
  assert.deepStrictEqual(calls.map(c => c[0]), ["/say", "/count"]);
  // Without either attribute, the page loads again.
  const plain = new HTMLFormElement({ live: "", action: "/plain" }, { type: "text" });
  plain.requestSubmit(); await settle();
  assert.strictEqual(reloads, 1);
  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
