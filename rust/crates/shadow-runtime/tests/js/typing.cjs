// An island (`typing.shd`) whose text field answers some keys itself, and which keeps its text in the address, in Chrome.
// Usage: node typing.cjs <chrome> <case.json>. Prints "ok", or what differs.
"use strict";
const http = require("http"), fs = require("fs"), { open } = require("./browser.cjs");
const [, , chrome, file] = process.argv, { csp, code, script, page } = JSON.parse(fs.readFileSync(file, "utf8"));

(async () => {
  const server = http.createServer((q, r) => { const [type, body] = q.url === code ? ["text/javascript", script] : ["text/html", page]; r.writeHead(200, { "content-type": type + "; charset=utf-8", "content-security-policy": csp }); r.end(body); });
  await new Promise(ok => server.listen(0, "127.0.0.1", ok));
  const browser = await open(chrome), p = await browser.page(), wrong = [], url = `http://localhost:${server.address().port}/`, ctrl = 2, shift = 8;
  const is = (what, now, want) => { if (JSON.stringify(now) !== JSON.stringify(want)) wrong.push(`${what}: ${JSON.stringify(now)}, not ${JSON.stringify(want)}`); };
  // The text with `|` around what is chosen, or where the caret is; and whether the model has the same.
  const shown = (id = "text") => p.run(id => { const { value: v, selectionStart: a, selectionEnd: b } = document.getElementById(id); return v.slice(0, a) + "|" + (a < b ? v.slice(a, b) + "|" : "") + v.slice(b) + (v === document.getElementById("model").textContent ? "" : " (not the model's)"); }, id);
  const choose = (a, b = a, id = "text") => p.run((a, b, id) => { const n = document.getElementById(id); n.focus(); n.setSelectionRange(a, b); }, a, b, id);
  const undo = () => p.run(() => { document.execCommand("undo"); }), at = () => p.run(() => document.activeElement.id), last = () => p.run(() => JSON.parse(document.getElementById("last").textContent || "null"));
  const soon = () => p.run(() => new Promise(r => setTimeout(r, 900))), hash = () => p.run(() => location.hash), told = () => p.run(() => [...document.querySelectorAll("#at li")].map(n => n.textContent).filter(t => !/^(blur|changed .*)$/.test(t)));
  await p.go(url + "#first"); for (let i = 0; i < 100 && !(await told()).length; i++) await soon();

  await choose(3); await p.key("Tab"); is("Tab", [await shown(), await at()], ["one  |\ntwo", "text"]); is("what it told", await last(), { key: "Tab", before: "one", chosen: "", after: "\ntwo" });
  await p.type("x"); is("typed after it", await shown(), "one  x|\ntwo");
  await undo(); await undo(); is("undone", await shown(), "one|\ntwo");
  await choose(1, 5); await p.key("Tab"); is("with some of it chosen", await shown(), "o|[ne\n  t]|wo"); is("what that told", await last(), { key: "Tab", before: "o", chosen: "ne\nt", after: "wo" });
  await undo(); is("that undone", (await shown()).replace(/\|/g, ""), "one\ntwo");
  await choose(0); await p.key("Tab"); await p.key("Tab", shift); is("Shift and Tab", await shown(), "|one\ntwo"); is("its name", (await last()).key, "Shift+Tab");
  await p.key("e", ctrl); is("a change after the caret", await shown(), "|one\nthree"); await undo();
  await choose(4); await p.run(() => { document.execCommand("insertText", false, "  "); }); await choose(4); await p.key("Tab"); is("in front of the same", await shown(), "one\n  |  two");
  await choose(5); await p.key("Tab", shift); is("from inside of what goes", await shown(), "one\n|two");
  await p.key("b", ctrl); is("all of it gone", await shown(), "|"); await undo(); is("and back", (await shown()).replace(/\|/g, ""), "one\ntwo");
  // Letters of several parts, and keys that are the browser's.
  await choose(7); await p.run(() => { document.execCommand("insertText", false, "\u{1F469}\u200D\u{1F680}e\u0301"); }); await p.key("Tab"); is("other letters", [(await shown()).normalize("NFC"), (await last()).before], ["one\ntwo\u{1F469}\u200D\u{1F680}\u00e9  |", "one\ntwo\u{1F469}\u200D\u{1F680}\u00e9"]);
  const was = await last(); await p.type("b"); await p.key("Enter"); is("other keys", await last(), was);
  await p.run(() => { const e = new KeyboardEvent("keydown", { key: "Tab", isComposing: true, bubbles: true, cancelable: true }); document.getElementById("text").dispatchEvent(e); window.kept = !e.defaultPrevented; }); is("a key of a letter in the making", [await p.run(() => window.kept), await last()], [true, was]);
  // The view says when the browser has its key back.
  await p.key("Escape"); await p.key("Tab"); is("the way out", await at(), "late");
  // What was typed before a key comes before it, however long it would have waited.
  await p.run(() => { const n = document.getElementById("late"); n.value = "abc"; n.setSelectionRange(3, 3); n.dispatchEvent(new InputEvent("input", { bubbles: true })); }); await p.key("Tab"); is("typed before a key", await shown("late"), "abc  |"); await p.run(() => window.tick()); await soon(); is("and not again after it", await shown("late"), "abc  |");

  // The address: nothing while the view says nothing.
  is("an address that is left alone", [await hash(), await told()], ["#first", ["first"]]);
  const steps = await p.run(() => history.length);
  await p.click("#keep"); await soon(); is("an address that is kept", await hash(), "#abc%20%20");
  await choose(0); await p.type("z"); await soon(); is("with each change", [await hash(), await p.run(() => history.length), await told()], ["#zabc%20%20", steps, ["first"]]);
  // A link goes where it leads, and the address is the view's again.
  await p.run(() => { location.hash = "model"; }); await soon(); await soon(); is("after a link", [await hash(), await told()], ["#zabc%20%20", ["first", "model"]]);
  await p.click("#keep"); await p.run(() => { location.hash = "mine"; }); await soon(); is("left alone again", await hash(), "#mine");
  await p.click("#keep"); await p.key("b", ctrl); await p.run(() => document.getElementById("text").focus()); await p.key("b", ctrl); await soon(); is("nothing to keep", await p.run(() => location.href), url);
  // A part that is gone keeps nothing.
  await p.type("q"); await p.run(() => { document.querySelector("live-island").remove(); history.replaceState(null, "", "/#other"); }); await soon(); is("after the island", await hash(), "#other");
  // A long text in a box that scrolls: the caret comes into view, and nobody hears that the field was left for that.
  const q = await browser.page(); await q.go(url); for (let i = 0; i < 100 && !(await q.run(() => document.querySelector("#at li"))); i++) await q.run(() => new Promise(r => setTimeout(r, 900)));
  await q.run(() => { const n = document.getElementById("text"), box = n.parentNode; box.style = "height: 200px; overflow: auto"; n.style = "height: 6000px; overflow: hidden; line-height: 20px"; n.value = "//" + "\n".repeat(250); n.dispatchEvent(new InputEvent("input", { bubbles: true })); n.focus(); n.setSelectionRange(252, 252); box.scrollTop = 0; });
  await q.key("Enter"); is("the caret in view", await q.run(() => { const n = document.getElementById("text"); return [n.parentNode.scrollTop > 4000, n.value.length, n.selectionStart, document.activeElement === n, document.getElementById("at").textContent]; }), [true, 253, 253, true, ""]);
  await q.click("#keep"); is("a change is told once, when the field is left", await q.run(() => [...document.querySelectorAll("#at li")].map(n => n.textContent)), ["", "changed 253", "blur"]);
  // What isn't a key, though the view names none.
  await q.run(() => { document.getElementById("late").setAttribute("live-keys", ""); const e = new KeyboardEvent("keydown", { key: "", bubbles: true, cancelable: true }); window.before = document.getElementById("last").textContent; document.getElementById("late").dispatchEvent(e); window.taken = e.defaultPrevented; });
  is("an event without a key", await q.run(() => [window.taken, document.getElementById("last").textContent === window.before]), [false, true]);
  // An address that begins like another site's.
  const o = await browser.page(); await o.go(url + "/app.example/other?x#y"); for (let i = 0; i < 100 && !(await o.run(() => document.querySelector("#at li"))); i++) await o.run(() => new Promise(r => setTimeout(r, 900)));
  await o.run(() => { document.getElementById("text").focus(); }); await o.key("b", ctrl); await o.click("#keep"); await o.run(() => new Promise(r => setTimeout(r, 900))); is("nothing to keep there", await o.run(() => location.href), url + "/app.example/other?x");
  is("errors", [...o.errors, ...p.errors, ...q.errors], []);
  await browser.close(); server.closeAllConnections(); server.close();
  console.log(wrong.length ? wrong.join("\n") : "ok");
})().catch(e => { console.log(e.stack); process.exit(1); });
