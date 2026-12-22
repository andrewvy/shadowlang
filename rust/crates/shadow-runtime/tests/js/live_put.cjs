// Runs data/live.js against a stub browser and checks a button that puts a form under the row it
// stands in (`live-put`): where the form goes, what the button writes in it, and when it goes back.
// Usage: node live_put.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

const on = {};
let active = null;
// As much of a tree as the script needs: elements that know their parent and the ones beside them.
class Node {
  constructor(tag, attrs = {}, kids = []) { Object.assign(this, { tag, attrs, kids: [], parentElement: null }); for (const k of kids) this.add(k); }
  add(k) { k.leave(); k.parentElement = this; this.kids.push(k); return k; }
  leave() { const p = this.parentElement; if (p) p.kids.splice(p.kids.indexOf(this), 1); this.parentElement = null; }
  after(k) { k.leave(); const p = this.parentElement; p.kids.splice(p.kids.indexOf(this) + 1, 0, k); k.parentElement = p; }
  replaceWith(k) { this.after(k); this.leave(); }
  get nextElementSibling() { const p = this.parentElement.kids; return p.slice(p.indexOf(this) + 1).find(k => k.tag !== "#comment") || null; }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
  closest(q) { for (let el = this; el; el = el.parentElement) if (q === "form" ? el.tag === "form" : "[" + Object.keys(el.attrs).join("][") + "]" === q) return el; return null; }
  focus() { active = this; }
}
const field = (tag, name, value) => Object.assign(new Node(tag), { name, value });
const line = field("input", "line", ""), other = field("input", "name", "chat.send"), text = field("textarea", "text", "");
const form = new Node("form", {}, [line, other, text]);
form.elements = [line, other, text];
form.querySelector = () => text;
const button = n => Object.assign(new Node("button", { "live-put": "" }), { name: "line", value: n });
const rows = ["1", "2", "-2"].map(n => new Node("div", {}, [button(n)]));
const home = new Node("div", {}, [form]), code = new Node("div", {}, rows);
rows[0].kids[0].getAttribute = rows[1].kids[0].getAttribute = rows[2].kids[0].getAttribute = () => "say";
const nothing = new Node("button", { "live-put": "" });
new Node("div", {}, [nothing]);

const g = {
  HTMLFormElement: class {},
  document: {
    readyState: "complete", documentElement: {},
    addEventListener(t, f) { (on[t] = on[t] || []).push(f); },
    querySelectorAll: () => [], querySelector: () => null,
    getElementById: id => (id === "say" ? form : null),
    createComment: () => new Node("#comment"),
  },
  MutationObserver: class { observe() {} }, IntersectionObserver: class {}, setTimeout() {}, clearTimeout() {},
  location: { href: "https://app.test/", origin: "https://app.test" }, navigator: {}, window: {}, addEventListener() {}, requestAnimationFrame() {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
let stopped = 0;
const fire = (t, e) => on[t].forEach(f => f({ preventDefault() { stopped++; }, ...e }));
const press = n => fire("click", { target: rows[n].kids[0] });
const under = () => (form.parentElement === code ? rows.indexOf(code.kids[code.kids.indexOf(form) - 1]) : form.parentElement === home ? "home" : "lost");

press(1);
assert.deepStrictEqual([under(), line.value, other.value, active === text, stopped], [1, "2", "chat.send", true, 1]);
// Another row: it moves there, with what was typed.
text.value = "why?"; press(2);
assert.deepStrictEqual([under(), line.value, text.value, home.kids.length], [2, "-2", "why?", 1]);
// Pressed again, or Escape: it goes back, and the button has the focus again.
press(2);
assert.deepStrictEqual([under(), home.kids, active === rows[2].kids[0], text.value], ["home", [form], true, "why?"]);
press(0); stopped = 0;
fire("keydown", { key: "a", target: text }); fire("keydown", { key: "Escape", target: text, isComposing: true });
assert.deepStrictEqual([under(), stopped], [0, 0]);
fire("keydown", { key: "Escape", target: text });
assert.deepStrictEqual([under(), stopped], ["home", 1]);
fire("keydown", { key: "Escape", target: text });
assert.strictEqual(stopped, 1, "Escape does what it always does once the form is back");
// A reset, which sending it with `live-refresh` does too.
press(0); fire("reset", { target: form });
assert.deepStrictEqual([under(), code.kids.length], ["home", 3]);
fire("reset", { target: form }); fire("click", { target: nothing }); fire("click", { target: null });
assert.deepStrictEqual([under(), home.kids.length], ["home", 1]);
console.log("ok");
