// Islands (`Island.of`) in Chrome: one draws a page for each number, and has to show what the interpreter renders for it.
// Usage: node island.cjs <chrome> <cases.json>. Prints "ok", or what differs.
"use strict";
const http = require("http"), fs = require("fs"), { open } = require("./browser.cjs");
const [, , chrome, file] = process.argv, { csp, starts } = JSON.parse(fs.readFileSync(file, "utf8"));

// Runs in the page. What is in an element: tags, attributes, text and what its fields show. `html` is how the interpreter
// writes it, read by the browser.
const helpers = () => {
  // On a page, a `<` in a stylesheet is written as CSS writes it, and texts that follow each other are made NFC one by one.
  const show = n => n.nodeType === 3 ? JSON.stringify((n.parentNode?.nodeName === "STYLE" ? n.data.replaceAll("\\3C ", "<").replaceAll("\\338 ", "\u0338") : n.data).normalize("NFC")) : n.nodeType !== 1 ? "?" + n.nodeName : [`<${n.nodeName}${n.namespaceURI.endsWith("xhtml") ? "" : " " + n.namespaceURI.slice(-6)}`, ...[...n.attributes].map(a => `${a.name}=${JSON.stringify(a.value)}`).sort(), ...("value" in n && /INPUT|TEXTAREA|SELECT/.test(n.nodeName) ? ["shows " + JSON.stringify(n.value), n.checked] : []), ">"].join(" ") + [...n.childNodes].map(show).join("") + "</>";
  const drawn = () => document.getElementById("drawn"), inside = n => [...n.childNodes].map(show).join("\n");
  const read = html => { const d = document.createElement("div"); d.innerHTML = html; return inside(d); };
  const differ = (what, html) => { const now = inside(drawn()), want = read(html); if (now === want) return ""; const a = now.split("\n"), b = want.split("\n"), i = b.findIndex((l, i) => l !== a[i]); const from = Math.max([...(b[i] ?? "")].findIndex((c, k) => c !== a[i]?.[k]) - 200, 0), part = l => (l ?? "nothing").slice(from, from + 500); return `${what}:\n${part(a[i])}\nand should be\n${part(b[i])}`; };
  const type = t => { const go = document.getElementById("go"); go.value = t; go.dispatchEvent(new InputEvent("input", { bubbles: true })); };
  const heard = () => document.getElementById("heard").textContent;
  // Each element, or 150 of many, hears a click that is meant for it, or else the nearest one around it does.
  let clicked = 0;
  const clicks = () => { const on = [...drawn().querySelectorAll("input")].map(n => [n, n.checked]); try { const all = [...drawn().querySelectorAll("*")], step = Math.max(all.length / 150, 1); for (let i = (clicked += 7) % step; i < all.length; i += step) { const n = all[Math.floor(i)], by = n.closest("[data-m]")?.getAttribute("data-m") ?? heard(); n.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true })); if (heard() !== by) return `a click on ${show(n).slice(0, 200)} was heard as ${heard()}, not ${by}`; } return ""; } finally { for (const [n, v] of on) n.checked = v; } };
  Object.assign(window, { differ, type, heard, clicks });
};

(async () => {
  const errors = [], server = http.createServer((q, r) => {
    const script = starts.find(s => s.code === q.url)?.script; if (script) { r.writeHead(200, { "content-type": "text/javascript; charset=utf-8" }); return r.end(script); }
    const page = starts[q.url.slice(1)]; r.writeHead(page ? 200 : 404, { "content-type": "text/html; charset=utf-8", "content-security-policy": csp }); r.end(page?.page ?? "");
  });
  await new Promise(ok => server.listen(0, "127.0.0.1", ok));
  const browser = await open(chrome), url = `http://localhost:${server.address().port}/`;
  const work = starts.map((_, i) => i), one = async () => {
    const p = await browser.page();
    for (let i; (i = work.shift()) !== undefined;) {
      const start = starts[i];
      await p.go(url + i); await p.run(helpers);
      errors.push(...await p.run(async (at, html, states) => {
        const out = [], first = document.getElementById("drawn").firstChild;
        for (let k = 0; k < 100 && !window.differ; k++) await new Promise(r => setTimeout(r, 10));
        // The script has started once it hears what is typed.
        const go = document.getElementById("go"), was = go.value; for (let k = 0; k < 200 && heard() !== "ready"; k++) { await new Promise(r => setTimeout(r, 10)); type("ready"); }
        type(was); out.push(differ(`${at}, as it was sent`, html));
        if (heard() !== "") return [`${at} did not start`];
        for (const { n, html } of states) { type(String(n)); out.push(differ(`${at}, then ${n}`, html)); const said = clicks(); if (said) out.push(`${at}, then ${n}: ${said}`); type(String(n)); out.push(differ(`${at}, after the clicks on ${n}`, html)); if (out.some(x => x)) break; }
        if (out.some(x => x)) return out.filter(x => x);
        const note = () => document.querySelector("[live-note]")?.textContent ?? "", send = () => document.getElementById("send").click(), form = document.getElementById("form").elements;
        const is = (what, now, want) => { if (now !== want) out.push(`${at}, ${what}: ${JSON.stringify(now)}, not ${JSON.stringify(want)}`); };
        send(); is("a form", heard(), '{"a":"x","b":1,"c":false}'); form.a.value = "e\u0301"; form.c.checked = true; form.b.value = ""; send(); is("a form filled in", heard(), '{"a":"\u00e9","b":null,"c":true}');
        form.b.value = "one"; send(); is("a form with a mistake", heard() + " " + !!note(), '{"a":"\u00e9","b":null,"c":true} true'); form.b.value = "2"; send(); is("the form again", heard() + note(), '{"a":"\u00e9","b":2,"c":true}');
        // An error leaves the model as it was.
        type("1"); const before = document.getElementById("drawn").innerHTML; type("stop"); is("an error", note() + heard() + (document.getElementById("drawn").innerHTML === before), "Something went wrong here.true"); type("ready"); is("after it", note() + heard(), "ready");
        return out.filter(x => x);
      }, start.of, start.html, start.states));
      errors.push(...p.errors.splice(0).filter(e => !e.startsWith("Error: divided by 0")).map(e => `${start.of}: ${e}`));
    }
  };
  await Promise.all([one(), one(), one()]);
  await browser.close(); server.closeAllConnections(); server.close();
  console.log(errors.length ? `${errors.length} differ:\n${errors.slice(0, 3).join("\n\n")}` : "ok");
})().catch(e => { console.log(e.stack); process.exit(1); });
