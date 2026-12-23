// An island (`engine.shd`) that asks an engine, shows a page in a frame and hears the address, in Chrome.
// Usage: node engine.cjs <chrome> <case.json>. Prints "ok", or what differs.
"use strict";
const http = require("http"), fs = require("fs"), { open } = require("./browser.cjs");
const [, , chrome, file] = process.argv, { csp, code, script, page, engine, wasm, worker, workerCsp } = JSON.parse(fs.readFileSync(file, "utf8"));

(async () => {
  const asked = [], server = http.createServer((q, r) => {
    asked.push(q.url);
    const [type, body, policy] = q.url === code ? ["text/javascript", script] : q.url === engine ? ["application/wasm", Buffer.from(wasm, "base64")] : q.url === "/_shadow/engine.js" ? ["text/javascript", worker, workerCsp] : ["text/html; charset=utf-8", q.url === "/" ? page : "elsewhere", csp];
    r.writeHead(200, { "content-type": type, ...(policy ? { "content-security-policy": policy } : {}) }); r.end(body);
  });
  await new Promise(ok => server.listen(0, "127.0.0.1", ok));
  const browser = await open(chrome), p = await browser.page(), wrong = [], url = `http://localhost:${server.address().port}/`;
  const is = (what, now, want) => { if (JSON.stringify(now) !== JSON.stringify(want)) wrong.push(`${what}: ${JSON.stringify(now)}, not ${JSON.stringify(want)}`); };
  const said = () => p.run(() => [...document.querySelectorAll("#said li")].map(n => n.textContent));
  // Waits for the list to have this many.
  const until = async n => { for (let i = 0; i < 100; i++) { const all = await said(); if (all.length >= n) return all; await p.run(() => new Promise(r => setTimeout(r, 900))); } return said(); };
  const set = (id, t) => p.run((id, t) => { const n = document.getElementById(id); n.value = t; n.dispatchEvent(new InputEvent("input", { bubbles: true })); }, id, t);
  await p.go(url + "#code=a%20b");
  is("at the start", (await until(2)).sort(), ["at code=a%20b", "said first"]);
  await p.run(() => { location.hash = "two"; }); is("another address", (await until(3)).at(-1), "at two");
  await set("ask", "e\u0301 <b>"); is("an answer", (await until(4)).at(-1), "said \u00e9 <b>");
  // Only the answer to the newest question comes, and the ones between aren't asked.
  await set("ask", "slow"); await set("ask", "between"); await set("ask", "last"); is("the newest", (await until(5)).slice(4), ["said last"]);
  await set("ask", "!"); is("one that breaks", (await until(6)).at(-1), "broke");
  await set("ask", "again"); is("after it", (await until(7)).at(-1), "said again");
  // An engine that nobody asks any more goes, and a new one comes with the next element.
  await p.click("#away"); await p.click("#away"); is("a new element", (await until(8)).at(-1), "said again");
  is("engines", asked.filter(u => u === "/_shadow/engine.js").length, 3);

  // The frame: it runs the bridge alone, and loads nothing.
  const inside = async (f, ...a) => { const id = await p.frame("#frame"); return p.within(id, f, ...a); };
  const visit = async (n, f, ...a) => { await inside(f, ...a); return JSON.parse((await until(n)).at(-1)); };
  is("a page", await inside(() => document.getElementById("p").textContent), "first");
  await set("page", `<!doctype html><script>document.title = "ran"</script><img src="/picture" onerror="document.title = 'ran'"><img src="https://elsewhere.test/x"><link rel="stylesheet" href="/style"><a id="a" href="/next?x=1">Next</a><form action="/send?old=1"><input name="q" value="a b"><button id="get" name="by" value="1">Get</button></form><form method="post" action="/send"><input name="q" value="é&"><button id="post">Send</button><button id="other" formaction="/else" formmethod="get">Else</button></form><svg><a href="/drawn"><text id="t" y="20">x</text></a></svg>`);
  for (let i = 0; i < 8; i++) await p.run(() => new Promise(r => setTimeout(r, 900)));
  is("a link", await visit(9, () => document.getElementById("a").click()), { method: "GET", url: "/next?x=1", body: "" });
  is("a form", await visit(10, () => document.getElementById("get").click()), { method: "GET", url: "/send?q=a+b&by=1", body: "" });
  is("a form that posts", await visit(11, () => document.getElementById("post").click()), { method: "POST", url: "/send", body: "q=%C3%A9%26" });
  is("another button", await visit(12, () => document.getElementById("other").click()), { method: "GET", url: "/else?q=%C3%A9%26", body: "" });
  is("a link in a drawing", await visit(13, () => document.getElementById("t").dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }))), { method: "GET", url: "/drawn", body: "" });
  // Text before the doctype, names that hide what the bridge calls, links of other kinds, and an end that is left open.
  await set("page", `\u00a0\v<!doctype html><img src="/picture"><link rel="stylesheet" href="/style"><p id="p">second</p><map><area id="area" href="/area"></map><svg><a xlink:href="/xlink"><text id="x" y="20">x</text></a></svg><div id="host"><template shadowrootmode="open"><a href="/shadow">s</a></template></div><a href="/hidden"><form id="hides"><input name="closest"><input name="getAttribute"></form></a><!-- <a`);
  const there = async (f, want) => { for (let i = 0; i < 30; i++) { await p.run(() => new Promise(r => setTimeout(r, 300))); try { if (await inside(f) === want) return want; } catch { } } return "not there"; };
  is("the second page", await there(() => document.getElementById("p")?.textContent, "second"), "second");
  const click = { bubbles: true, cancelable: true, composed: true };
  is("an area", await visit(14, () => document.getElementById("area").click()), { method: "GET", url: "/area", body: "" });
  is("an older link in a drawing", await visit(15, c => document.getElementById("x").dispatchEvent(new MouseEvent("click", c)), click), { method: "GET", url: "/xlink", body: "" });
  is("a link in a shadow root", await visit(16, () => document.getElementById("host").shadowRoot.querySelector("a").click()), { method: "GET", url: "/shadow", body: "" });
  is("a link around a form", await visit(17, c => document.getElementById("hides").dispatchEvent(new MouseEvent("click", c)), click), { method: "GET", url: "/hidden", body: "" });
  // A page that goes elsewhere by itself is put back.
  await set("page", `<p id="p">third</p><div id="host"><template shadowrootmode="closed"><a href="/closed">s</a></template></div>`);
  is("the third page", await there(() => document.getElementById("p")?.textContent, "third"), "third");
  await inside(() => { location.href = "/closed"; }); await p.run(() => new Promise(r => setTimeout(r, 900)));
  is("the page is back", await there(() => document.getElementById("p")?.textContent, "third"), "third");
  is("each was told once", (await said()).length, 17);
  asked.splice(asked.indexOf("/closed"), 1);
  is("what ran in it", await inside(() => [document.title, origin, (() => { try { return parent.document.title; } catch { return "shut off"; } })()]), ["", "null", "shut off"]);
  is("what was asked for", asked.filter(u => !["/", "/favicon.ico", code, engine, "/_shadow/engine.js"].includes(u)), []);
  // A button that sends no form does what else it does: here, it closes the menu it is in.
  const menu = () => p.run(() => document.getElementById("menu").matches(":popover-open"));
  const before0 = (await said()).length; await p.click("#open"); const opened = await menu(); await p.click("#pick"); is("a button of a menu", [opened, await menu(), (await until(before0 + 1)).at(-1)], [true, false, "said picked"]);
  // Another window's messages are nobody's.
  const before = (await said()).length;
  await p.run(() => { postMessage({ method: "GET", url: "/forged", body: "" }, "*"); return new Promise(r => setTimeout(r, 900)); });
  is("a message from elsewhere", (await said()).length, before);
  is("errors", p.errors.filter(e => !/unreachable/.test(e)), []);
  // Without a page of its own, the frame is what the view says.
  await set("page", "-"); is("its sandbox", await p.run(() => { const f = document.getElementById("frame"); return [f.getAttribute("sandbox"), f.hasAttribute("srcdoc")]; }), ["", false]);
  await browser.close(); server.closeAllConnections(); server.close();
  console.log(wrong.length ? wrong.join("\n") : "ok");
})().catch(e => { console.log(e.stack); process.exit(1); });
