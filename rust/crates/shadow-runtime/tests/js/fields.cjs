// The fields of an island (`fields.shd`) in Chrome, used as a reader does: with keys and a mouse.
// Usage: node fields.cjs <chrome> <case.json>. Prints "ok", or what differs.
"use strict";
const http = require("http"), fs = require("fs"), { open } = require("./browser.cjs");
const [, , chrome, file] = process.argv, { csp, code, script, page, kinds, names } = JSON.parse(fs.readFileSync(file, "utf8"));

(async () => {
  // `/slow` stops in the middle of the first island for a while.
  const half = page.indexOf('<ul') + 40, server = http.createServer((q, r) => { if (q.url === "/slow") { r.writeHead(200, { "content-type": "text/html; charset=utf-8", "content-security-policy": csp }); r.write(page.slice(0, half)); return setTimeout(() => r.end(page.slice(half)), 400); } const [type, body] = q.url === code ? ["text/javascript", script] : q.url === kinds.code ? ["text/javascript", kinds.script] : q.url === "/kinds" ? ["text/html", kinds.page] : q.url === names.code ? ["text/javascript", names.script] : q.url === "/names" ? ["text/html", names.page] : ["text/html", q.url === "/" ? page : "elsewhere"]; r.writeHead(200, { "content-type": type + "; charset=utf-8", "content-security-policy": csp }); r.end(body); });
  await new Promise(ok => server.listen(0, "127.0.0.1", ok));
  const browser = await open(chrome), p = await browser.page(), wrong = [];
  const is = (what, now, want) => { if (JSON.stringify(now) !== JSON.stringify(want)) wrong.push(`${what}: ${JSON.stringify(now)}, not ${JSON.stringify(want)}`); };
  const said = () => p.run(() => document.getElementById("said").textContent), get = (id, key) => p.run((id, key) => document.getElementById(id)[key], id, key), soon = () => p.run(() => new Promise(r => setTimeout(r, 900)));
  await p.go(`http://localhost:${server.address().port}/`);
  for (let i = 0; i < 100; i++) { await p.click("#b1"); if (await said()) break; await soon(); }
  await p.click("#clear"); is("a cleared page", await said(), "");
  // A field that sends what is typed shows what became of it, and the caret stays.
  await p.click("#upper"); await p.type("abxc"); is("typed", await get("upper", "value"), "ABC");
  await p.run(() => document.getElementById("upper").setSelectionRange(1, 1)); await p.type("d"); is("typed in the middle", [await get("upper", "value"), await get("upper", "selectionStart")], ["ADBC", 2]);
  // What the reader wrote where the view says nothing is theirs.
  await p.click("#plain"); await p.type("mine"); await p.click("#row2"); await p.type("two"); await p.click("#free"); is("a free box", [await said(), await get("free", "checked")], ["list, ticked true", true]);
  // A box says what the view says.
  await p.click("#tick"); is("a box that the view holds", [await said(), await get("tick", "checked")], ["list, ticked true, ticked box", false]);
  await p.click("#radio-x"); is("a choice", [await get("radio-x", "checked"), await get("radio-y", "checked")], [true, false]);
  await p.run(() => { const n = document.getElementById("pick"); n.value = "c"; n.dispatchEvent(new Event("change", { bubbles: true })); }); is("a list", [await said(), await get("pick", "value")], ["list, ticked true, ticked box, picked c", "c"]);
  await p.click("#clear"); is("after all of it", [await get("plain", "value"), await get("row2", "value"), await get("free", "checked"), await get("upper", "value"), await get("radio-x", "checked"), await get("area", "value")], ["mine", "two", true, "", false, ""]);
  await p.click("#area"); await p.type("hi"); is("a text", [await get("area", "value"), await get("area2", "textContent")], ["hi", "hi"]); await p.click("#clear"); is("a text cleared", await get("area", "value"), "");
  // Several keys, one message. The pause is over when the test says so, however slowly the keys come.
  const pause = async () => { await p.run(() => window.tick()); await soon(); };
  await p.click("#wait"); await p.type("te"); await soon(); await p.type("a"); is("no pause yet", await said(), ""); await pause(); is("a pause", await said(), "waited tea");
  await p.type("s"); await p.run(() => document.getElementById("keys").dispatchEvent(new FocusEvent("focus"))); is("typed while another message came", [await get("wait", "value"), await said()], ["teas", "waited tea, focus"]);
  // A click doesn't overtake what was typed before it.
  await p.click("#turn"); is("a click before the pause", [await get("wait", "value"), await said()], ["teas", "waited tea, focus, waited teas"]); await pause(); is("the pause after it", await said(), "waited tea, focus, waited teas"); await p.click("#clear");
  // Keys, and events that don't go up.
  await p.click("#keys"); await p.type("a"); await p.key("Escape"); await p.click("#plain"); is("keys", await said(), "focus, key a, key Escape, blur"); await p.click("#clear");
  // The nearest one hears it.
  await p.click("#b2 i"); await p.click("#s2"); await p.click("#link"); is("clicks", [await said(), await p.run(() => location.pathname)], ["row 2, list, link", "/"]);
  // Rows that move keep what is in them, and the reader stays where they were.
  const rows = () => p.run(() => [...document.querySelector("live-island ul").children].map(n => n.textContent).join("")), mark = await p.run(() => { window.rows = [1, 2, 3, 4].map(n => document.getElementById("row" + n)); return rows.length; });
  is("rows", [mark, await rows()], [4, "4s3s2s1s"]); await p.click("#turn"); is("turned", await rows(), "1s2s3s4s"); await p.click("#swap"); is("swapped", await rows(), "2s3s4s1s"); await p.click("#less"); is("one less", await rows(), "3s4s1s");
  is("the same rows", await p.run(() => rows.map(n => n.isConnected && document.getElementById(n.id) === n)), [true, false, true, true]);
  await p.click("#row3"); await p.type("x"); await p.run(() => document.getElementById("swap").click()); is("moved another", [await rows(), await get("row3", "value")], ["4s1s3s", "x"]);
  // What didn't change isn't drawn again, but for what else it shows.
  const cards = () => p.run(() => document.getElementById("cards").textContent), press = id => p.run(id => document.getElementById(id).click(), id);
  is("cards", await cards(), "c1*a11b11c2a21b21c3a31b31"); await press("choose2"); is("another card", await cards(), "c1a12b12c2*a22b22c3a32b32"); await press("rename3"); await press("rename2"); is("cards with new names", await cards(), "c1a12b12c2!*a22b22c3!a32b32"); await press("choose1"); is("the first card again", await cards(), "c1*a11b11c2!a21b21c3!a31b31");
  // The other island goes its own way, and an error is said where it happened.
  await p.run(() => { const all = document.querySelectorAll("live-island"); all[1].querySelector("#clear").click(); all[1].querySelector("#break").click(); }); is("an error", await p.run(() => [...document.querySelectorAll("live-island")].map(n => n.querySelector("[live-note]")?.textContent ?? "")), ["", "Something went wrong here."]);
  await p.click("#turn"); is("the first goes on", await rows(), "3s1s4s"); is("errors", p.errors.filter(e => !e.includes("divided by 0")), []);
  // A page that comes slowly is whole before an island takes it up.
  const slow = await browser.page(); await slow.go(`http://localhost:${server.address().port}/slow`); await slow.run(() => new Promise(r => setTimeout(r, 900)));
  await slow.click("#b2"); is("a slow page", await slow.run(() => [document.querySelectorAll("li").length, document.querySelectorAll("#said")[0].textContent, document.querySelectorAll("main").length]), [5, "row 2", 2]);
  // What the server put in the input is the same thing in the browser.
  const k = await browser.page(); await k.go(`http://localhost:${server.address().port}/kinds`); await k.run(() => new Promise(r => setTimeout(r, 300))); await k.click("#go");
  const [here, there] = await k.run(() => ["live-island li, live-island p", "main > ul > li, main > p"].map(q => [...document.querySelectorAll(q)].map(n => n.textContent))); is("rows of the input", here.length, 5); is("the input", here, there);
  // Forms and fields may be called what they like. What the test asks the page for is hidden by those names as well.
  const n = await browser.page(); await n.go(`http://localhost:${server.address().port}/names`); await n.run(() => new Promise(r => setTimeout(r, 300)));
  const byId = (id, does) => n.run((id, does) => { const get = id => Document.prototype.getElementById.call(document, id), x = get(id); if (does === "type") { const f = HTMLFormElement.prototype[Symbol.iterator].call(get("f")).next().value; f.value = "2"; f.dispatchEvent(new InputEvent("input", { bubbles: true })); } else if (does) x.click(); const y = get(id); return y instanceof HTMLFormElement ? "form" : y?.textContent ?? "none"; }, id, does);
  await byId("send", "click"); is("a form with names of its own", await byId("said"), '{"action":"1","children":1,"elements":1,"remove":"1"}'); await byId("f", "type"); is("a field in it", await byId("said"), "typed 2");
  await byId("turn", "click"); is("the form is gone", [await byId("gone"), await byId("f")], ["gone", "none"]); await byId("turn", "click"); is("the form is back", [await byId("gone"), await byId("f")], ["none", "form"]); is("errors with names", n.errors, []);
  await browser.close(); server.closeAllConnections(); server.close();
  console.log(wrong.length ? wrong.join("\n") : "ok");
})().catch(e => { console.log(e.stack); process.exit(1); });
