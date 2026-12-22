// Runs data/live.js against a stub browser and checks that `live-events` elements refresh on
// both unnamed events (Response.events: "message", topic in the id) and named ones
// (Response.namedEvents), and only for the topics they follow.
// Usage: node live_events.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

const sources = [];
class EventSource {
  constructor(url) { this.url = url; this.on = {}; sources.push(this); }
  addEventListener(t, f) { (this.on[t] ||= []).push(f); }
  emit(t, id) { (this.on[t] || []).forEach(f => f({ type: t, lastEventId: id, data: "{}" })); }
}
const el = (attrs) => ({
  attrs, isConnected: true, innerHTML: "",
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; },
  setAttribute(n, v) { this.attrs[n] = v; },
  removeAttribute(n) { delete this.attrs[n]; },
});
const issues = el({ "live-src": "/issues/list", "live-events": "/events", "live-topic": "issues" });
const any = el({ "live-src": "/all", "live-events": "/events2" });
const fetched = [];
const timers = [];
const g = {
  document: {
    readyState: "complete", documentElement: {},
    addEventListener() {},
    querySelectorAll: (q) => (q === "[live-src][live-events]" ? [issues, any] : []),
  },
  MutationObserver: class { observe() {} },
  EventSource,
  fetch: async (url) => { fetched.push(url); return { ok: true, text: async () => "<p>" + url + "</p>" }; },
  setTimeout: (f) => { timers.push(f); return timers.length; },
  clearTimeout: () => {},
  location: { href: "https://app.test/", origin: "https://app.test" },
  URL, JSON, String, Promise, Uint8Array,
  window: {}, addEventListener() {}, requestAnimationFrame() {},
};
new Function(...Object.keys(g), src)(...Object.values(g));
const flush = async () => { while (timers.length) timers.shift()(); await new Promise(r => setImmediate(r)); };

(async () => {
  assert.strictEqual(sources.length, 2);
  const [s1, s2] = sources;
  // Unnamed event for the followed topic: refresh.
  s1.emit("message", "issues@3"); await flush();
  assert.deepStrictEqual(fetched, ["/issues/list"]);
  // Unnamed event for another topic: nothing.
  fetched.length = 0; s1.emit("message", "users@4"); await flush();
  assert.deepStrictEqual(fetched, []);
  // Named event (Response.namedEvents): refresh.
  s1.emit("issues", "issues@5"); await flush();
  assert.deepStrictEqual(fetched, ["/issues/list"]);
  assert.strictEqual(issues.innerHTML, "<p>/issues/list</p>");
  // No live-topic: every unnamed event refreshes.
  fetched.length = 0; s2.emit("message", "whatever@1"); await flush();
  assert.deepStrictEqual(fetched, ["/all"]);
  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
