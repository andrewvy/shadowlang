// Runs data/live.js against a stub browser and checks what happens without a page load: parts
// that load when they are seen (`live-when="seen"`) or when the reader comes back to the window
// (`live-when="back"`), forms that refresh parts of the page (`live-refresh`), show what the
// server answered (`live-show`), are sent when a field changes (`live-auto`) or on Ctrl+Enter,
// close the window they are in, or lead to a part of the same page, buttons that copy
// (`live-copy`), forms that ask while they are typed in (`live-into`), and keys (`live-key`).
// Usage: node live_parts.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

const on = {}, win = {}, timers = [], calls = [], observed = new Set();
let see, answers = [], reloads = 0;
const gone = [];
class El {
  constructor(attrs) { this.attrs = attrs; this.isConnected = true; this.innerHTML = "before"; }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
  hasAttribute(n) { return n in this.attrs; }
  setAttribute(n, v) { this.attrs[n] = v; }
  removeAttribute(n) { delete this.attrs[n]; }
  closest(q) { return q === "dialog[open],[popover]" ? this.window || null : null; }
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
const steps = new El({ "live-src": "/steps", "live-when": "back" });
const count = new El({ "live-src": "/count", id: "count" });
// What a new token's form shows: the token and whose it is, hidden until there is one.
const values = [new El({ "live-value": "token" }), new El({ "live-value": "who" }), new El({ "live-value": "none" })];
const made = new El({ id: "made" }); made.hidden = true; made.querySelectorAll = () => values;
const command = new El({ id: "command" }); command.textContent = "shadow hub login";
const keyed = [], copied = [], selected = [], finders = [];
const found = new El({ id: "found" });
let clipboard = { writeText: async t => { copied.push(t); } };
const g = {
  HTMLFormElement,
  document: {
    readyState: "complete", documentElement: {},
    addEventListener(t, f) { const was = on[t]; on[t] = was ? e => Promise.all([was(e), f(e)]) : f; },
    querySelectorAll: q => (q === "[live-src][live-when=seen]" ? [later] : q === "[live-src][live-when=back]" ? [steps] : q === "[live-key]" ? keyed : q === "form[live-into]" ? finders : []),
    getElementById: id => ({ count, made, command, found })[id] || null,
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
  location: { href: "https://app.test/settings", origin: "https://app.test", pathname: "/settings", search: "", hash: "", assign(u) { gone.push(u); }, reload() { reloads++; } },
  navigator: { get clipboard() { return clipboard; } }, getSelection: () => ({ selectAllChildren(el) { selected.push(el); } }),
  URL, URLSearchParams, JSON, String, Promise, Uint8Array, btoa, atob, window: {}, addEventListener(t, f) { win[t] = f; }, requestAnimationFrame() {},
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

  // Coming back to the window loads what may have changed meanwhile, but not from under someone typing.
  const button = { tagName: "BUTTON" }, field = { tagName: "INPUT" };
  steps.contains = el => el === button || el === field;
  for (const a of [null, button, field, { tagName: "INPUT" }]) { g.document.activeElement = a; win.focus(); }
  await settle();
  assert.deepStrictEqual([calls.length, calls.at(-1), steps.innerHTML], [4, ["/steps", "1"], "<p>/steps</p>"]);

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
  // Sent from a window, it closes that, unless the server refused.
  let shut = 0; say.window = { tagName: "DIV", hidePopover() { shut++; } };
  answers = [[400, '{"error":{"message":"say something"}}']]; say.requestSubmit(); await settle();
  assert.deepStrictEqual([shut, say.said.textContent], [0, "say something"]);
  say.requestSubmit(); await settle(); assert.strictEqual(shut, 1);
  say.window = { tagName: "DIALOG", close() { shut++; } }; say.requestSubmit(); await settle();
  say.window = { tagName: "DIV", hidePopover() { throw new Error("closed already"); } }; say.requestSubmit(); await settle();
  assert.deepStrictEqual([shut, say.said.textContent], [2, ""]); say.window = null;
  // What one of its buttons says comes next stands in place of what the form says.
  const other = new El({ "live-then": "{next}", formaction: "/ask" }); other.formAction = "https://app.test/ask";
  calls.length = 0; answers = [[200, '{"next":"/asked"}']]; await on.submit({ target: say, submitter: other, preventDefault() {} });
  assert.deepStrictEqual([calls.map(c => c[0]), gone.splice(0), reloads], [["/ask"], ["https://app.test/asked"], 0]);
  // Ctrl+Enter or ⌘+Enter in its text sends it.
  const text = { tagName: "TEXTAREA", form: say }; let sent = 0;
  const enter = more => on.keydown({ key: "Enter", target: text, preventDefault() { sent++; }, ...more });
  calls.length = 0;
  for (const more of [{}, { ctrlKey: true, isComposing: true }, { metaKey: true, target: { tagName: "INPUT", form: say } }, { ctrlKey: true, target: { tagName: "TEXTAREA", form: new El({}) } }]) enter(more);
  await settle(); assert.deepStrictEqual([sent, calls.length], [0, 0]);
  enter({ metaKey: true }); await settle(); assert.deepStrictEqual([sent, calls.map(c => c[0])], [1, ["/say", "/count"]]);
  // An answer that is seen once: shown in the page, in no address, and the parts it names load again.
  const token = new HTMLFormElement({ live: "", "live-show": "made", "live-refresh": "count", action: "/tokens" }, { type: "text" });
  calls.length = 0; answers = [[200, '{"token":"tok_1 <b>","who":"agent:ada","next":"/x"}']]; token.requestSubmit(); await settle();
  assert.deepStrictEqual([values.map(v => v.textContent), made.hidden, token.resets, reloads], [["tok_1 <b>", "agent:ada", ""], false, 1, 0]);
  assert.deepStrictEqual(calls.map(c => c[0]), ["/tokens", "/count"]);
  made.hidden = true; delete token.attrs["live-refresh"]; answers = [[200, '{"token":"tok_2"}']]; token.requestSubmit(); await settle();
  assert.deepStrictEqual([values[0].textContent, made.hidden, token.resets, reloads], ["tok_2", false, 2, 0]);
  made.hidden = true; answers = [[403, '{"error":{"message":"only admins"}}']]; token.requestSubmit(); await settle();
  assert.deepStrictEqual([token.said.textContent, made.hidden, token.resets], ["only admins", true, 2]);

  // A copy button: the element it names, or the one before it. It says so for a moment, and
  // selects the text where the clipboard is out of reach.
  const press = async b => { await on.click({ target: { closest: q => (q === "[live-copy]" ? b : null) }, preventDefault() {} }); };
  const named = new El({ "live-copy": "command" }), beside = new El({ "live-copy": "" });
  beside.previousElementSibling = values[0];
  timers.length = 0; await press(named); await press(beside); await press(null);
  assert.deepStrictEqual([copied, named.hasAttribute("live-copied"), timers.length], [["shadow hub login", "tok_2"], true, 2]);
  timers.shift()(); assert.ok(!named.hasAttribute("live-copied"));
  clipboard = undefined; await press(named);
  assert.deepStrictEqual([selected, named.hasAttribute("live-copied")], [[command], false]);

  // A key goes to a field, to write over what is in it, or presses a link, but not while something
  // is typed or with a modifier.
  let stopped = 0; const went = [];
  const key = (k, more) => on.keydown({ key: k, target: { tagName: "BODY" }, preventDefault() { stopped++; }, ...more });
  const search = new El({ "live-key": "/" }), next = new El({ "live-key": "n" });
  Object.assign(search, { tagName: "INPUT", focus() { went.push("search"); }, select() { went.push("all of it"); } }); Object.assign(next, { tagName: "A", click() { went.push("next"); } });
  keyed.push(search, next);
  key("/"); key("n"); key("x"); key("/", { ctrlKey: true }); key("n", { target: { tagName: "INPUT" } }); key("n", { target: { tagName: "P", isContentEditable: true } });
  assert.deepStrictEqual([went, stopped], [["search", "all of it", "next"], 2]);

  // A form that asks while it is typed in: once for several keys in a row, and an answer that comes
  // after a newer question's is left out.
  const type = { type: "search", checked: false }, links = [{}, {}];
  const finder = new HTMLFormElement({ "live-into": "found", action: "/find" }, type);
  finder.querySelector = () => type; found.querySelectorAll = () => links; finders.push(finder);
  timers.length = calls.length = 0; let late;
  answers = [{ 0: 200, 1: "old", wait: new Promise(r => { late = r; }) }, [200, "new"], [500, "no"]];
  on.input({ target: type }); assert.deepStrictEqual([timers.length, calls.length], [1, 0]);
  timers.shift()(); type.checked = true; on.input({ target: type }); timers.shift()(); await settle(); late(); await settle();
  assert.deepStrictEqual([calls, found.innerHTML], [[["/find?name=chat.post", "1"], ["/find?name=chat.post&on=1", "1"]], "new"]);
  on.input({ target: type }); timers.shift()(); await settle(); on.input({ target: box }); on.input({ target: {} });
  assert.deepStrictEqual([found.innerHTML, timers.length, reloads], ["new", 0, 0]);
  // The arrow keys go from its field to what it found and back, Escape leaves.
  const doc = g.document; let left = 0;
  [type, ...links].forEach((el, i) => Object.assign(el, { tagName: i ? "A" : "INPUT", at: i, focus() { doc.activeElement = this; }, blur() { left++; doc.activeElement = { tagName: "BODY" }; } }));
  type.focus(); stopped = 0; const walk = [];
  for (const k of ["ArrowUp", "ArrowDown", "ArrowDown", "ArrowDown", "ArrowUp", "Escape", "ArrowDown"]) { key(k, { target: doc.activeElement }); walk.push(doc.activeElement.at); }
  assert.deepStrictEqual([walk, stopped, left], [[0, 1, 2, 2, 1, undefined, undefined], 5, 1]);

  // Without any of these, the page loads again.
  const plain = new HTMLFormElement({ live: "", action: "/plain" }, { type: "text" });
  plain.requestSubmit(); await settle();
  assert.strictEqual(reloads, 1);
  // One that leads to a part of this same page loads it again too: the address alone would load nothing.
  const stay = new HTMLFormElement({ live: "", "live-then": "{next}", action: "/revoke" }, { type: "text" });
  for (const to of ["/settings#tokens", "/settings?x=1#tokens", "/other#tokens", "/settings"]) { answers = [[200, JSON.stringify({ next: to })]]; stay.requestSubmit(); await settle(); }
  assert.deepStrictEqual([reloads, g.location.hash, gone], [2, "#tokens", ["/settings?x=1#tokens", "/other#tokens", "/settings"].map(x => "https://app.test" + x)]);
  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
