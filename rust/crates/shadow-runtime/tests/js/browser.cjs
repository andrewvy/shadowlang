// A Chrome without a window, driven over a pipe, and a small site for it. No packages.
"use strict";
const { spawn } = require("child_process"), http = require("http"), crypto = require("crypto"), fs = require("fs"), os = require("os"), path = require("path");

// Runs in each page before its own script. Short waits are over soon, and those of a second or more when a test says so
// (`tick`); both are written down. Passkeys are answered here, since a test has no finger to touch a key with.
const before = () => {
  const later = window.setTimeout, stop = window.clearTimeout, every = [], held = new Map(); let id = 0;
  window.timers = every;
  window.setTimeout = (f, ms = 0, ...a) => { if (ms) every.push(ms); if (ms < 1000) return later(f, ms / 20, ...a); held.set(--id, () => f(...a)); return id; };
  window.clearTimeout = id => { if (!held.delete(id)) stop(id); };
  window.tick = () => { const all = [...held.values()]; held.clear(); for (const f of all) f(); };
  const bytes = t => new TextEncoder().encode(t).buffer, said = b => new TextDecoder().decode(b);
  const made = (kind, response) => async ({ publicKey: k }) => {
    const { challenge, user, allowCredentials, excludeCredentials } = k, ids = l => l && l.map(c => c.type + " " + said(c.id));
    every.push(`${kind} ${said(challenge)} ${user ? said(user.id) : ""} ${JSON.stringify({ allow: ids(allowCredentials), exclude: ids(excludeCredentials) })}`);
    if (said(challenge).startsWith("no ")) throw new DOMException("no", said(challenge).slice(3));
    return { rawId: bytes("cred"), response: Object.fromEntries(response.map(n => [n, bytes(n)])) };
  };
  Object.defineProperty(navigator, "credentials", { value: { create: made("create", ["attestationObject", "clientDataJSON"]), get: made("get", ["authenticatorData", "clientDataJSON", "signature"]) } });
};

// What a page shows, a line for each tag and text; then what is in its fields, and where the reader is.
const look = () => {
  const lines = [], walk = (n, d) => {
    if (n.nodeType === 3) { if (n.data.trim()) lines.push(d + n.data.trim()); return; }
    if (n.nodeType !== 1) return;
    let line = d + "<" + n.localName + [...n.attributes].map(a => ` ${a.name}="${a.value}"`).join("") + ">";
    if ("value" in n && !["BUTTON", "LI", "OPTION"].includes(n.tagName)) line += " = " + (n.type === "checkbox" ? n.checked : n.type === "file" ? n.files.length : JSON.stringify(n.value));
    if (n.tagName === "DIALOG") line += n.open ? " open" : " shut";
    lines.push(line);
    for (const c of n.childNodes) walk(c, d + " ");
  };
  walk(document.body, "");
  const a = document.activeElement;
  return { lines, at: location.pathname + location.search + location.hash, focus: a && a !== document.body ? a.id || a.outerHTML.slice(0, 60) : "", steps: history.length, timers: window.timers.splice(0) };
};

const open = async chrome => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "live-"));
  const child = spawn(chrome, ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--no-first-run", "--window-size=900,700", "--remote-debugging-pipe", `--user-data-dir=${dir}`, "about:blank"], { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
  const waits = new Map(), hears = new Map(); let id = 0, rest = "";
  child.stdio[4].on("data", d => { rest += d; const all = rest.split("\0"); rest = all.pop(); for (const t of all) { const m = JSON.parse(t); if (m.id) { const [ok, no] = waits.get(m.id); waits.delete(m.id); m.error ? no(Error(m.error.message)) : ok(m.result); } else hears.get(m.sessionId)?.(m); } });
  const send = (method, params = {}, sessionId) => new Promise((ok, no) => { waits.set(++id, [ok, no]); child.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + "\0"); });
  const page = async () => {
    const { browserContextId } = await send("Target.createBrowserContext");
    const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const to = (m, p) => send(m, p, sessionId), errors = []; let loaded = () => { };
    hears.set(sessionId, m => { if (m.method === "Page.loadEventFired") loaded(); if (m.method === "Runtime.exceptionThrown") errors.push(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text); if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") errors.push(m.params.args.map(a => a.description ?? a.value).join(" ")); });
    await Promise.all([to("Page.enable"), to("Runtime.enable"), to("Emulation.setFocusEmulationEnabled", { enabled: true }), to("Browser.grantPermissions", { permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"], browserContextId }).catch(() => { }), to("Page.addScriptToEvaluateOnNewDocument", { source: `(${before})()` })]);
    const run = async (f, ...args) => { const r = await to("Runtime.evaluate", { expression: `(${f})(...${JSON.stringify(args)})`, awaitPromise: true, returnByValue: true, userGesture: true }); if (r.exceptionDetails) throw Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text); return r.result.value; };
    const mouse = async (q, modifiers = 0) => { const at = await run(q => { const n = document.querySelector(q); n.scrollIntoViewIfNeeded(); const b = n.getClientRects()[0]; return [b.x + b.width / 2, b.y + b.height / 2]; }, q); for (const type of ["mousePressed", "mouseReleased"]) await to("Input.dispatchMouseEvent", { type, x: at[0], y: at[1], button: "left", clickCount: 1, modifiers }); };
    const codes = { Tab: 9, Enter: 13, Escape: 27, ArrowUp: 38, ArrowDown: 40 };
    const key = async (key, modifiers = 0) => { const k = { key, modifiers, windowsVirtualKeyCode: codes[key] ?? key.toUpperCase().charCodeAt(0) }; await to("Input.dispatchKeyEvent", { type: "keyDown", ...k, ...(key.length === 1 && !modifiers ? { text: key } : {}) }); await to("Input.dispatchKeyEvent", { type: "keyUp", ...k }); };
    // A frame with an origin of its own is a target of its own, or shares this one's process.
    const frame = async q => { const { result } = await to("Runtime.evaluate", { expression: `document.querySelector(${JSON.stringify(q)})` }); return (await to("DOM.describeNode", { objectId: result.objectId })).node.frameId; };
    const within = async (id, f, ...args) => {
      const expression = `(${f})(...${JSON.stringify(args)})`;
      const own = (await send("Target.getTargets", { filter: [{}] })).targetInfos.find(t => t.targetId === id);
      const at = own ? (await send("Target.attachToTarget", { targetId: id, flatten: true })).sessionId : sessionId;
      const more = own ? {} : { contextId: (await send("Page.createIsolatedWorld", { frameId: id }, sessionId)).executionContextId };
      const r = await send("Runtime.evaluate", { expression, returnByValue: true, userGesture: true, ...more }, at);
      if (r.exceptionDetails) throw Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
      return r.result.value;
    };
    return { errors, run, frame, within, click: mouse, key, type: async t => { for (const c of t) await key(c); }, look: () => run(look), files: async (q, files) => { const { result } = await to("Runtime.evaluate", { expression: `document.querySelector(${JSON.stringify(q)})` }); await to("DOM.setFileInputFiles", { objectId: result.objectId, files }); },
      go: url => new Promise((ok, no) => { loaded = ok; to("Page.navigate", { url }).catch(no); }), close: () => send("Target.disposeBrowserContext", { browserContextId }) };
  };
  return { page, dir, close: () => new Promise(ok => { child.on("exit", () => { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }); ok(); }); send("Browser.close").catch(() => { }); }) };
};

// The site: `pages` by address, `answers` by address, and what was asked of it.
const site = (pages, answers, script) => new Promise(ready => {
  const asked = [], events = [], sockets = []; const x = { asked, events, sockets, down: false };
  const server = http.createServer((q, r) => { const parts = []; q.on("data", d => parts.push(d)); q.on("end", () => {
    const body = Buffer.concat(parts).toString(), url = new URL(q.url, "http://x"), type = (q.headers["content-type"] ?? "").split(";")[0];
    const send = (status, text, headers = {}) => { r.writeHead(status, { "content-type": "text/html; charset=utf-8", ...headers }); r.end(text); };
    const page = pages[url.pathname];
    if (page !== undefined) return send(200, `<!doctype html><html><head><script>${script}</script></head><body>${page}</body></html>`);
    if (url.pathname === "/favicon.ico") return send(404, "");
    const line = [q.method, q.url, "x-live" in q.headers ? "live" : "", type, body.replace(/------\w+/g, "--").replace(/\r\n/g, "|")].filter(Boolean).join(" ");
    // Chrome asks again by itself where the line was cut.
    if (!x.down || asked.at(-1) !== line) asked.push(line);
    if (url.pathname.startsWith("/events")) { r.writeHead(200, { "content-type": "text/event-stream" }); r.write(":\n\n"); events.push(r); return; }
    if (x.down) return q.socket.destroy();
    const answer = answers[url.pathname]; answer ? answer({ send, body, query: url.searchParams, x }) : send(404, "nothing here");
  }); });
  server.on("upgrade", (q, s) => {
    s.write(`HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${crypto.createHash("sha1").update(q.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64")}\r\n\r\n`);
    sockets.push(s); asked.push("socket " + q.headers.host.replace(/^localhost:\d+|:\d+$/, "") + q.url); let got = Buffer.alloc(0);
    s.on("error", () => { }); s.on("data", d => { got = Buffer.concat([got, d]); while (got.length > 6) { let n = got[1] & 127, at = 2; if (n === 126) { n = got.readUInt16BE(2); at = 4; } if (got.length < at + 4 + n) break; const text = Buffer.from(got.subarray(at + 4, at + 4 + n)).map((b, i) => b ^ got[at + i % 4]); if ((got[0] & 15) === 1) asked.push("sent " + text); else if ((got[0] & 15) === 8 && n > 1 && text.readUInt16BE(0) >= 3000) asked.push("goodbye " + text.readUInt16BE(0)); got = got.subarray(at + 4 + n); } });
  });
  x.tell = message => { const b = Buffer.from(JSON.stringify(message)); sockets.at(-1).write(Buffer.concat([b.length < 126 ? Buffer.from([129, b.length]) : Buffer.from([129, 126, b.length >> 8, b.length & 255]), b])); };
  x.close = () => { sockets.forEach(s => s.destroy()); server.closeAllConnections(); server.close(); };
  server.listen(0, "127.0.0.1", () => { x.url = `http://localhost:${server.address().port}`; ready(x); });
});

module.exports = { open, site };
