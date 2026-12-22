// Runs data/live.js against a stub page and checks that a `live-spy` list marks the link of the
// part being read, and keeps that link in view where the list has a scrollbar of its own, also when
// the list goes on below the window. A list of pages shows the link of the page it stands on.
// Usage: node live_spy.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

// Four parts of 500 px, one below the other, and a list 100 px high with links of 50 px.
let scrolled = 0, frame = null, onScroll = null;
const rect = (top, height) => ({ top, bottom: top + height });
const parts = Object.fromEntries(["a.b", "c", "d", "e"].map((id, i) => [id, { getBoundingClientRect: () => rect(i * 500 - scrolled, 500) }]));
let boxTop = 0;
const box = { get scrollTop() { return boxTop; }, set scrollTop(y) { boxTop = Math.min(Math.max(y, 0), 100); }, scrollHeight: 200, clientHeight: 100, parentElement: null, getBoundingClientRect: () => rect(0, 100) };
const link = (id, i) => ({
  hash: "#" + encodeURIComponent(id), attrs: {}, parentElement: box,
  setAttribute(n, v) { this.attrs[n] = v; }, removeAttribute(n) { delete this.attrs[n]; },
  getBoundingClientRect: () => rect(i * 50 - box.scrollTop, 50),
});
// The second link leads to the same part as the first, and one to a part that isn't there.
const links = [link("a.b", 0), link("a.b", 1), link("c", 2), link("gone", 2.5), link("e", 3)];
const list = { querySelectorAll: () => links, querySelector: () => links.find(l => l.attrs["aria-current"]) || null };
let page = null;
const g = {
  document: {
    readyState: "complete", documentElement: {}, body: {},
    addEventListener() {}, querySelectorAll: q => (page && q === "[live-spy] [aria-current=page]" ? [page] : []), querySelector: q => (q === "[live-spy]" ? list : null),
    getElementById: id => parts[id] || null,
  },
  getComputedStyle: () => ({ overflowY: "auto" }), innerHeight: 800,
  addEventListener(t, f) { if (t === "scroll") onScroll = f; },
  requestAnimationFrame(f) { assert.strictEqual(frame, null, "one look a frame"); frame = f; return 1; },
  MutationObserver: class { observe() {} },
  location: { href: "https://app.test/", origin: "https://app.test" },
  URL, JSON, String, Promise, Uint8Array, window: {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
const look = () => { const f = frame; frame = null; f(); return links.map(l => l.attrs["aria-current"] || ""); };
const to = y => { scrolled = y; onScroll(); onScroll(); return look(); };

assert.deepStrictEqual(look(), ["location", "", "", "", ""], "the first link of a part, as the page opens");
assert.deepStrictEqual([to(200), box.scrollTop], [["location", "", "", "", ""], 0], "the second part is still low on the screen");
assert.deepStrictEqual([to(400), box.scrollTop], [["", "", "location", "", ""], 90], "the list followed");
assert.deepStrictEqual(to(1500), ["", "", "", "", "location"]);
assert.deepStrictEqual([to(-900), box.scrollTop > 0], [["", "", "", "", ""], true], "above the first part, nothing is marked");

// As a page opens whose link is low in the list.
boxTop = 0;
frame = null;
page = links[4];
new Function(...Object.keys(g), src)(...Object.values(g));
assert.strictEqual(box.scrollTop, 100, "the list shows this page's link");

// A list that goes on below the window: the link is in the part of it that shows.
boxTop = 0;
frame = null;
g.innerHeight = 80;
page = links[2];
new Function(...Object.keys(g), src)(...Object.values(g));
assert.strictEqual(box.scrollTop, 100, "the link is above the window's end");
console.log("ok");
