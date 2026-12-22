// Runs data/live.js against a stub browser and checks the passkey ceremony of a
// `live-passkey` form: begin, navigator.credentials, finish, then `live-done`.
// Usage: node live_passkey.cjs <path to live.js>. Prints "ok" or throws.
"use strict";
const fs = require("fs");
const assert = require("assert");
const src = fs.readFileSync(process.argv[2], "utf8");

let submit;
const calls = [];
const g = {
  document: {
    readyState: "complete",
    documentElement: {},
    addEventListener: (t, f) => { if (t === "submit") submit = f; },
    querySelectorAll: () => [],
    createElement: () => ({ setAttribute() {}, set textContent(v) { g.shown = v; } }),
  },
  MutationObserver: class { observe() {} },
  location: { href: "https://hub.test/signup", origin: "https://hub.test", hash: "", assign(u) { g.went = u; }, reload() { g.reloaded = true; } },
  btoa: s => Buffer.from(s, "binary").toString("base64"),
  atob: s => Buffer.from(s, "base64").toString("binary"),
  URL, Uint8Array, JSON, String, Promise,
  window: { PublicKeyCredential: function () {} }, addEventListener() {}, requestAnimationFrame() {},
};
class HTMLFormElement {
  constructor(attrs, fields) { this.attrs = attrs; this.fields = fields; this.action = "https://hub.test" + attrs.action; }
  hasAttribute(n) { return n in this.attrs; }
  getAttribute(n) { return n in this.attrs ? this.attrs[n] : null; }
  querySelectorAll() { return []; }
  querySelector() { return { set textContent(v) { g.shown = v; } }; }
  prepend() {}
}
g.HTMLFormElement = HTMLFormElement;
g.FormData = class { constructor(f) { this.f = f; } *[Symbol.iterator]() { yield* Object.entries(this.f.fields); } values() { return Object.values(this.f.fields)[Symbol.iterator](); } };
const buf = s => new Uint8Array(Buffer.from(s)).buffer;
g.navigator = { credentials: {
  create: async ({ publicKey }) => {
    calls.push(["create", Buffer.from(publicKey.challenge).toString(), Buffer.from(publicKey.user.id).toString()]);
    return { rawId: buf("cred"), response: { attestationObject: buf("att"), clientDataJSON: buf("cdj") } };
  },
  get: async ({ publicKey }) => {
    calls.push(["get", Buffer.from(publicKey.challenge).toString()]);
    return { rawId: buf("cred"), response: { authenticatorData: buf("ad"), clientDataJSON: buf("cdj"), signature: buf("sig") } };
  },
} };
const b64u = s => Buffer.from(s).toString("base64url");
let answers;
g.fetch = async (url, init) => {
  calls.push(["fetch", url, init.method, init.headers["x-shadow-hub-page"] || "", init.body]);
  const [status, body] = answers.shift();
  return { ok: status < 300, status, statusText: "", text: async () => body };
};
new Function(...Object.keys(g), src)(...Object.values(g));

(async () => {
  // Sign-up: begin with the form's fields, create a passkey, finish with it, go to live-done.
  answers = [[200, JSON.stringify({ publicKey: { challenge: b64u("chal"), user: { id: b64u("human:ada"), name: "ada" }, excludeCredentials: [] } })], [200, '{"handle":"ada"}']];
  const f = new HTMLFormElement({ live: "", "live-passkey": "signup", action: "/v1/hub/signup/begin", method: "post", "live-done": "/welcome" }, { handle: "ada", invite: "inv1" });
  await submit({ target: f, preventDefault() {}, submitter: null });
  assert.deepStrictEqual(calls[0], ["fetch", "https://hub.test/v1/hub/signup/begin", "POST", "", '{"handle":"ada","invite":"inv1"}']);
  assert.deepStrictEqual(calls[1], ["create", "chal", "human:ada"]);
  assert.strictEqual(calls[2][1], "https://hub.test/v1/hub/signup/finish");
  // Never the Hub page header: site programs on the Hub's origin run this script too.
  assert.strictEqual(calls[2][3], "");
  assert.deepStrictEqual(JSON.parse(calls[2][4]), { handle: "ada", invite: "inv1", registration: { credentialId: b64u("cred"), attestationObject: b64u("att"), clientDataJSON: b64u("cdj") } });
  assert.strictEqual(g.went, "https://hub.test/welcome");

  // Sign-in: get, finish with the assertion; live-done elsewhere is refused (reload instead).
  calls.length = 0; g.went = undefined;
  answers = [[200, JSON.stringify({ publicKey: { challenge: b64u("c2"), allowCredentials: [] } })], [200, "{}"]];
  const s = new HTMLFormElement({ live: "", "live-passkey": "signin", action: "/v1/hub/signin/begin", method: "post", "live-done": "https://evil.test/" }, {});
  await submit({ target: s, preventDefault() {}, submitter: null });
  assert.deepStrictEqual(calls[1], ["get", "c2"]);
  assert.deepStrictEqual(JSON.parse(calls[2][4]).assertion, { credentialId: b64u("cred"), authenticatorData: b64u("ad"), clientDataJSON: b64u("cdj"), signature: b64u("sig") });
  assert.strictEqual(g.went, undefined);
  assert.strictEqual(g.reloaded, true);

  // A refused finish shows the JSON error's message and goes nowhere.
  calls.length = 0; g.went = undefined;
  answers = [[200, JSON.stringify({ publicKey: { challenge: b64u("c3") } })], [401, '{"error":{"code":"auth","message":"that passkey didn\'t sign in"}}']];
  await submit({ target: s, preventDefault() {}, submitter: null });
  assert.strictEqual(g.shown, "that passkey didn't sign in");
  assert.strictEqual(g.went, undefined);

  // A passkey the account already has is said to be one; what else went wrong stays general.
  const create = g.navigator.credentials.create;
  for (const [name, said] of [["InvalidStateError", "that passkey is already on this account"], ["NotAllowedError", "the passkey prompt was closed"], ["DataError", "the passkey did not answer"]]) {
    g.navigator.credentials.create = async () => { throw Object.assign(new Error("no"), { name }); };
    answers = [[200, JSON.stringify({ publicKey: { challenge: b64u("c0"), user: { id: b64u("human:ada"), name: "ada" } } })]];
    await submit({ target: f, preventDefault() {}, submitter: null });
    assert.deepStrictEqual([g.shown, answers.length], [said, 0]);
  }
  g.navigator.credentials.create = create;

  // The submitter's formaction and live-done win; still no Hub page header, even if asked.
  calls.length = 0;
  answers = [[200, "{}"]];
  const d = new HTMLFormElement({ live: "", "live-hub": "", "x-shadow-hub-page": "1", action: "/v1/hub/device/approve", method: "post", "live-done": "/device/done" }, { userCode: "BCDF-GHJK" });
  const deny = { hasAttribute: n => n === "formaction" || n === "live-done", getAttribute: n => (n === "live-done" ? "/device/denied" : null), formAction: "https://hub.test/v1/hub/device/deny" };
  await submit({ target: d, preventDefault() {}, submitter: deny });
  assert.deepStrictEqual(calls[0].slice(0, 4), ["fetch", "https://hub.test/v1/hub/device/deny", "POST", ""]);
  assert.strictEqual(g.went, "https://hub.test/device/denied");
  calls.length = 0;
  answers = [[200, "{}"]];
  await submit({ target: new HTMLFormElement({ live: "", action: "/notes", method: "post" }, { t: "x" }), preventDefault() {}, submitter: null });
  assert.strictEqual(calls[0][3], "");

  // A store's setup page: the link key comes from the fragment (live-hash), never a URL; the
  // finish answers another assertion to make ({request}), and live-next takes each one until done.
  calls.length = 0; g.went = undefined; g.shown = undefined;
  g.location.hash = "#k=secret&other=x";
  answers = [
    [200, JSON.stringify({ publicKey: { challenge: b64u("c4"), user: { id: b64u("human:ada"), name: "ada" } } })],
    [200, JSON.stringify({ entry: {}, request: { publicKey: { challenge: b64u("c5"), allowCredentials: ["cred"] } } })],
    [200, JSON.stringify({ done: false, message: "Now an enrolled human approves adding this key.", request: { publicKey: { challenge: b64u("c6") } } })],
    [200, JSON.stringify({ done: true, message: "Enrolled human:ada." })],
  ];
  const e = new HTMLFormElement({ live: "", "live-passkey": "register", "live-hash": "k", action: "/p/a/b/ui/enroll/begin", "live-finish": "/p/a/b/ui/enroll/register", "live-next": "/p/a/b/ui/trust/sign", method: "post", "live-done": "/a/b/trust" }, { principal: "human:ada", label: "" });
  await submit({ target: e, preventDefault() {}, submitter: null });
  assert.deepStrictEqual(JSON.parse(calls[0][4]), { principal: "human:ada", label: null, k: "secret" });
  assert.ok(!calls[0][1].includes("secret"));
  assert.deepStrictEqual(calls.filter(c => c[0] !== "fetch").map(c => c.slice(0, 2)), [["create", "c4"], ["get", "c5"], ["get", "c6"]]);
  const posts = calls.filter(c => c[0] === "fetch");
  assert.deepStrictEqual(posts.map(c => c[1]), ["https://hub.test/p/a/b/ui/enroll/begin", "/p/a/b/ui/enroll/register", "https://hub.test/p/a/b/ui/trust/sign", "https://hub.test/p/a/b/ui/trust/sign"]);
  assert.strictEqual(JSON.parse(posts[1][4]).k, "secret");
  assert.ok(JSON.parse(posts[1][4]).registration);
  assert.deepStrictEqual(Object.keys(JSON.parse(posts[2][4])).sort(), ["assertion", "k", "principal"]);
  assert.strictEqual(g.shown, "Now an enrolled human approves adding this key.");
  assert.strictEqual(g.went, "https://hub.test/a/b/trust");

  // Not done and nothing more to sign: say so, and stay.
  calls.length = 0; g.went = undefined;
  answers = [
    [200, JSON.stringify({ publicKey: { challenge: b64u("c7"), user: { id: b64u("human:ada"), name: "ada" } } })],
    [200, JSON.stringify({ request: { publicKey: { challenge: b64u("c8") } } })],
    [200, JSON.stringify({ done: false, message: "Saved. It still needs a signature from an enrolled human using a security key." })],
  ];
  await submit({ target: e, preventDefault() {}, submitter: null });
  assert.strictEqual(g.shown, "Saved. It still needs a signature from an enrolled human using a security key.");
  assert.strictEqual(g.went, undefined);

  // live-then: a piece of a link is escaped; a link that is one {name} alone is the answer's own
  // link, as it is, when it stays on this site.
  const then = async (attr, body) => {
    g.went = undefined; g.reloaded = false;
    answers = [[200, body]];
    await submit({ target: new HTMLFormElement({ live: "", action: "/v1/x", method: "post", "live-then": attr }, {}), preventDefault() {}, submitter: null });
  };
  await then("/issues/{id}", '{"id":"a/b c"}');
  assert.strictEqual(g.went, "https://hub.test/issues/a%2Fb%20c");
  await then("{next}", '{"next":"/acme/board/environments?env=live&join=j1"}');
  assert.strictEqual(g.went, "https://hub.test/acme/board/environments?env=live&join=j1");
  await then("{next}", '{"next":"https://evil.test/x"}');
  assert.strictEqual(g.went, undefined);
  assert.strictEqual(g.reloaded, true);
  g.location.hash = "";
  console.log("ok");
})().catch(e => { console.error(e); process.exit(1); });
