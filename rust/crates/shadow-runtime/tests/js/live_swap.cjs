// Runs data/live.js against a stub browser and checks `live="parts"`: a form or link sends the
// browser's own request, the parts in the answer are fitted into the page, elements stay the
// same ones, the address follows links, and an answer with no parts is a page.
// Usage: node live_swap.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

// Just enough of the DOM: text and elements, in a tree.
class Node {
  constructor(name, attrs, kids) {
    this.nodeName = this.tagName = name.toUpperCase(); this.nodeType = name === "#text" ? 3 : 1;
    this.attrs = { ...attrs }; this.childNodes = []; this.parentNode = null;
    if (this.nodeType === 3) this.data = attrs.data; else this.append(...kids);
    if (this.nodeName === "INPUT") { this.value = this.attrs.value || ""; this.checked = "checked" in this.attrs; }
  }
  get id() { return this.attrs.id || ""; }
  get defaultValue() { return this.nodeName === "INPUT" ? this.attrs.value || "" : undefined; }
  get defaultChecked() { return this.nodeName === "INPUT" ? "checked" in this.attrs : undefined; }
  get children() { return this.childNodes.filter(n => n.nodeType === 1); }
  get firstChild() { return this.childNodes[0] || null; }
  get firstElementChild() { return this.children[0] || null; }
  get nextSibling() { const s = this.parentNode && this.parentNode.childNodes; return (s && s[s.indexOf(this) + 1]) || null; }
  get isConnected() { return this === root || !!this.parentNode && this.parentNode.isConnected; }
  get attributes() { return Object.entries(this.attrs).map(([name, value]) => ({ name, value })); }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
  hasAttribute(n) { return n in this.attrs; }
  setAttribute(n, v) { this.attrs[n] = v; }
  removeAttribute(n) { delete this.attrs[n]; }
  remove() { if (this.parentNode) { const s = this.parentNode.childNodes; s.splice(s.indexOf(this), 1); this.parentNode = null; } }
  insertBefore(n, at) {
    for (const c of n.nodeName === "#FRAGMENT" ? [...n.childNodes] : [n]) { c.remove(); c.parentNode = this; at ? this.childNodes.splice(this.childNodes.indexOf(at), 0, c) : this.childNodes.push(c); }
  }
  append(...ns) { for (const n of ns) this.insertBefore(typeof n === "string" ? new Node("#text", { data: n }) : n, null); }
  prepend(n) { this.insertBefore(n, this.firstChild); }
  replaceWith(n) { this.parentNode.insertBefore(n, this); this.remove(); }
  contains(n) { for (; n; n = n.parentNode) if (n === this) return true; return false; }
  closest(q) { const tag = (/^\w+/.exec(q) || [""])[0]; for (let n = this; n; n = n.parentNode) if (n.nodeName === tag.toUpperCase() && (tag !== "dialog" || n.hasAttribute("open"))) return n; return null; }
  *all() { for (const c of this.children) { yield c; yield* c.all(); } }
  querySelector(q) { const a = /^\[([\w-]+)\]$/.exec(q)[1]; return [...this.all()].find(n => n.hasAttribute(a)) || null; }
  querySelectorAll() { return []; }
  text() { return this.nodeType === 3 ? this.data : this.childNodes.map(n => n.text()).join(""); }
  focus() { g.document.activeElement = this; }
}
class HTMLFormElement extends Node {
  constructor(attrs, kids) { super("form", attrs, kids); this.resets = 0; }
  get action() { return "https://app.test" + this.attrs.action; }
  get enctype() { return this.attrs.enctype || "application/x-www-form-urlencoded"; }
  get elements() { return [...this.all()].filter(n => n.nodeName === "INPUT"); }
  reset() { this.resets++; for (const f of this.elements) f.value = f.defaultValue; }
}
const el = (name, attrs = {}, ...kids) => (name === "form" ? new HTMLFormElement(attrs, kids) : new Node(name, attrs, kids));
const root = el("body");
const part = (to, how, ...kids) => { const t = el("template", { "live-to": to, "live-how": how }); t.content = el("#fragment", {}, ...kids); return t; };

const on = {}, win = {}, sent = [], gone = [], past = [], timers = [];
let answer, reloads = 0;
const g = {
  HTMLFormElement,
  document: {
    readyState: "complete", documentElement: {}, activeElement: null,
    addEventListener(t, f) { (on[t] = on[t] || []).push(f); },
    querySelectorAll: () => [], getElementById: id => [...root.all()].find(n => n.id === id) || null, createElement: n => el(n),
  },
  DOMParser: class { parseFromString() { return { querySelectorAll: () => answer.parts }; } },
  MutationObserver: class { observe() {} }, AbortController,
  FormData: class { constructor(f) { this.f = f; } *[Symbol.iterator]() { for (const i of this.f.elements) yield [i.attrs.name, i.value]; } },
  fetch: async (url, o = {}) => {
    sent.push([o.method || "GET", url.replace("https://app.test", ""), o.body ? String(o.body) : null, o.headers["x-live"]]);
    const a = answer; if (a.wait) await a.wait;
    return { ok: !(a.status >= 300), status: a.status || 200, statusText: "", redirected: !!a.url, url: a.url, headers: new Map([["content-type", "text/html"]]), text: async () => (a.parts ? "<template>" : a.text || "") };
  },
  setTimeout: f => { timers.push(f); return timers.length; }, clearTimeout() {},
  location: { href: "https://app.test/todos", origin: "https://app.test", pathname: "/todos", search: "", hash: "", assign(u) { gone.push(u); }, reload() { reloads++; } },
  history: { replaceState(s, _, u) { past.push(["replace", u]); }, pushState(s, _, u) { past.push(["push", u]); } },
  navigator: {}, URL, URLSearchParams, JSON, String, Promise, Map, Set, btoa, atob, window: {}, addEventListener(t, f) { win[t] = f; }, requestAnimationFrame() {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
const settle = async () => { for (let i = 0; i < 6; i++) await new Promise(r => setImmediate(r)); };
const fire = async (t, e) => { let stopped = false; for (const f of on[t]) f({ submitter: null, preventDefault() { stopped = true; }, ...e }); await settle(); return stopped; };

(async () => {
  const row = (id, title, done) => el("li", { id }, el("input", { name: "done", ...(done ? { checked: "" } : {}) }), title);
  const form = el("form", { live: "parts", action: "/todos", method: "post" }, el("input", { name: "title", value: "" }));
  const list = el("ul", { id: "rows" }, row("a", "milk"), row("b", "bread")), count = el("p", { id: "count" }, "2 left"), aside = el("input", { name: "aside" });
  const box = el("dialog", { open: "" }, form); let closed = 0; box.close = () => { closed++; };
  root.append(count, list, box, aside);
  const [a, b] = list.children;

  // One answer changes several parts. What the browser would have sent is what is sent.
  form.elements[0].value = "eggs"; aside.value = "typed";
  answer = { parts: [part("rows", "append", row("c", "eggs"), row("b", "rye")), part("count", "inside", "3 left"), part("not-here", "inside", "x")] };
  assert.ok(await fire("submit", { target: form }));
  assert.deepStrictEqual(sent.pop(), ["POST", "/todos", "title=eggs", "1"]);
  assert.deepStrictEqual([list.text(), count.text(), form.resets, closed, aside.value, reloads], ["milkryeeggs", "3 left", 1, 1, "typed", 0]);
  assert.ok(list.children[1] === b, "a row that is there already is updated, not shown twice");

  // A refused form keeps what was typed, in the same field.
  const field = form.elements[0]; field.value = "  "; field.focus(); form.attrs.id = "new";
  answer = { status: 422, parts: [part("new", "inside", el("input", { name: "title", value: "" }), el("p", {}, "Write what to do"))] };
  await fire("submit", { target: form });
  assert.ok(form.elements[0] === field && field.value === "  " && form.resets === 1 && closed === 1 && form.text() === "Write what to do");

  // Rows stay themselves when others go, come or change places.
  const c = list.children[2]; a.childNodes[0].checked = true;
  answer = { parts: [part("rows", "inside", row("c", "eggs"), row("d", "tea"), row("a", "milk", true)), part("count", "swap", el("p", { id: "count", class: "low" }, "1 left"))] };
  await fire("submit", { target: form });
  assert.ok(list.children[0] === c && list.children[2] === a && !b.isConnected && a.childNodes[0].checked);
  assert.ok(g.document.getElementById("count") === count && count.attrs.class === "low");
  answer = { parts: [part("c", "remove")] }; await fire("submit", { target: form });
  assert.strictEqual(list.text(), "teamilk");

  // A link changes the address too. The newest answer wins, and a page is gone to.
  const link = el("a", { live: "parts" }, "Next"); link.href = "https://app.test/todos?page=2"; root.append(link);
  let free; answer = { wait: new Promise(r => { free = r; }), parts: [part("count", "inside", "old")] };
  assert.ok(await fire("click", { target: link }));
  answer = { parts: [part("count", "inside", "page 2")] }; await fire("click", { target: link });
  free(); await settle();
  assert.deepStrictEqual([count.text(), past, sent.pop()], ["page 2", [["replace", undefined], ["push", link.href]], ["GET", "/todos?page=2", null, "1"]]);
  link.attrs["live-address"] = "off"; await fire("click", { target: link }); assert.strictEqual(past.length, 2);
  assert.ok(!(await fire("click", { target: link, ctrlKey: true })), "a new tab is the browser's");
  answer = { text: "<h1>Sign in</h1>" }; await fire("click", { target: link }); assert.deepStrictEqual(gone, [link.href]);
  win.popstate({ state: null }); assert.strictEqual(reloads, 0); win.popstate({ state: { live: 1 } }); assert.strictEqual(reloads, 1);

  // A search asks while it is typed in, and the address follows without a step to go back to.
  const find = el("form", { live: "parts", "live-auto": "", action: "/todos" }, el("input", { name: "q" })); root.append(find);
  find.elements[0].form = find; find.elements[0].value = "tea"; past.length = 0; timers.length = 0;
  answer = { parts: [part("count", "inside", "1 found")] };
  await fire("input", { target: find.elements[0] }); timers.pop()(); await settle();
  assert.deepStrictEqual([sent.pop().slice(0, 2), count.text(), past[1]], [["GET", "/todos?q=tea"], "1 found", ["replace", "https://app.test/todos?q=tea"]]);

  // No parts after a form: where the server led, or why it refused.
  answer = { url: "https://app.test/signin" }; await fire("submit", { target: form }); assert.strictEqual(gone.pop(), "https://app.test/signin");
  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
