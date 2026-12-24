// The live script in Chrome: visits to pages that use each `live-` attribute. What a step changes in the page, and what it
// asks of the server, is written down and compared with live.txt.
// Usage: node live.cjs <chrome> <the script> [write]. Prints "ok", or the first steps that differ.
"use strict";
const fs = require("fs"), path = require("path"), { open, site } = require("./browser.cjs");
const [, , chrome, script, write] = process.argv, SHIFT = 8, CTRL = 2, META = 4;

const to = (id, how, html) => `<template live-to="${id}"${how && ` live-how="${how}"`}>${html}</template>`;
const json = o => ({ send }) => send(200, JSON.stringify(o), { "content-type": "application/json" });
const refuses = (status, text) => ({ send }) => send(status, text);
const b64 = t => Buffer.from(t).toString("base64url"), ada = { id: b64("human:ada"), name: "ada" };
const answers = {
  "/n": ({ send, x }) => send(200, `<b>${++x.n}</b>`),
  "/json": json({ id: "a b/é", n: 7, t: true, z: null, url: "/other?x=1" }), "/away": json({ url: "https://elsewhere.test/" }),
  "/no": refuses(422, '{"error":{"message":"too short"}}'), "/words": refuses(400, " plain words "), "/page500": refuses(500, "<h1>x</h1>"), "/silent": refuses(403, ""),
  "/rows": ({ send, body, x }) => { const n = ++x.n; send(200, to("list", "append", `<li id="i${n}">${new URLSearchParams(body).get("t")}</li><li id="i0">first, again</li>`) + to("count", "", `<b>${n}</b>`) + to("side", "swap", `<div id="side" class="c${n}"><input id="keep" value="v${n}"><details id="d"><summary>s</summary>x</details></div>`)); },
  "/less": ({ send }) => send(200, to("i0", "remove", "") + to("list", "prepend", '<li id="ix">new first</li>') + to("count", "", '<input autofocus id="af">') + to("nowhere", "", "x")),
  "/order": ({ send }) => send(200, to("list", "", '<li id="ic">c</li><li id="ib">b</li>text<li>no id</li><li id="ia" class="low"><input type="checkbox" checked></li>')),
  "/refused": ({ send }) => send(422, to("count", "", "write what to do")), "/moved": ({ send }) => send(303, "", { location: "/other?moved" }), "/plain": ({ send }) => send(200, "<h1>a page</h1>"),
  "/found": ({ send, query }) => send(200, to("count", "", `found ${query}`)), "/links": ({ send, query }) => send(200, `<a href="#1">one ${query.get("q")}</a><a href="#2">two</a>`),
  "/every": ({ send, x }) => { const a = x.every.shift() ?? "end"; if (a === "trouble") send(503, "no"); else if (a === "sign in") send(303, "", { location: "/plain" }); else send(200, `<p id="name">web1</p><p id="state">${a}</p>`, a === "end" ? { "x-live": "last" } : {}); },
  "/up/begin": json({ publicKey: { challenge: b64("c1"), user: ada, excludeCredentials: [b64("old")] } }), "/in/begin": json({ publicKey: { challenge: b64("c2"), allowCredentials: [{ type: "public-key", id: b64("mine") }] } }),
  "/later": ({ send, x }) => x.busy ? send(503, "not now") : send(200, "<b>here</b>"),
  "/finish": json({}), "/finish/no": refuses(401, '{"error":{"message":"that passkey didn\'t sign in"}}'),
  "/again/begin": json({ publicKey: { challenge: b64("no InvalidStateError"), user: ada } }), "/stop/begin": json({ publicKey: { challenge: b64("no NotAllowedError"), user: ada } }),
  "/enroll": json({ request: { publicKey: { challenge: b64("c3"), allowCredentials: [b64("cred")] } } }),
  "/sign": ({ send, x }) => send(200, JSON.stringify(++x.n % 2 ? { done: false, message: "Now someone else approves.", request: { publicKey: { challenge: b64("c4") } } } : { done: true, message: "Enrolled." })), "/sign/stays": json({ done: false, message: "Saved. It needs one more signature." }),
};

const accent = "\u0338 title=x live-src=/no style=color:red x";
Object.assign(answers, {
  "/accent": refuses(200, `<p>${accent}</p>`), "/accents": refuses(200, to("list", "append", `<li id="i2">${accent}</li>`) + to("side", "swap", `<div id="side">${accent}</div>`) + to("nowhere", "", "\u0600")), "/none": refuses(200, to("list", "", "<li>none left</li>")),
});
const form = (id, how, inside) => `<form id="${id}" ${how}>${inside}</form>`, button = (id, how = "") => `<button id="${id}" ${how}>${id}</button>`;
const count = '<div id="count" live-src="/n">0</div>', tall = n => Array.from({ length: n }, () => '<p style="height:300px">.</p>').join("");
const pages = {
  "/other": "<p>another page</p>",
  "/send": count + form("f", 'live method="post" action="/json" live-refresh="count nothing"', '<input name="a" value="1"><input name="empty"><input type="checkbox" name="c" value="y" checked>' + button("ok") + button("no", 'name="by" value="two" formaction="/no"') + button("words", 'formaction="/words"') + button("page500", 'formaction="/page500"') + button("silent", 'formaction="/silent"') + '<textarea id="area" name="t"></textarea>')
    + form("g", 'live="text" method="post" action="/json" live-done="/other"', '<input name="x" value="héllo">' + button("done") + button("then", 'live-then="/other?id={id}&n={n}&z={z}&q={ no }"') + button("link", 'live-then="{url}"') + button("away", 'formaction="/away" live-then="{url}"') + button("elsewhere", 'live-done="https://elsewhere.test/"') + button("here", 'live-done="/send#part"'))
    + form("h", 'live method="post" action="/json" live-show="shown" live-refresh="count" live-hash="tok other"', '<input name="w" value="w">' + button("show") + button("noshow", 'formaction="/no"')) + '<div id="shown" hidden><b live-value="id"></b><b live-value="n"></b><b live-value="t"></b><b live-value="z"></b><b live-value="none"></b></div>'
    + form("m", 'live="multipart" method="post" action="/json" live-refresh="count"', '<input type="file" id="up" name="up"><input name="m" value="1">' + button("file")) + `<dialog id="w">${form("d", 'live method="post" action="/json" live-refresh="count"', button("shut") + button("stays", 'formaction="/no"'))}</dialog>` + form("p", 'live method="post" action="/json"', button("reload")),
  // The name of a list, of boxes that share one, and of a field that is there twice.
  "/several": count + form("f", 'live method="post" action="/json" live-refresh="nothing"', '<select multiple name="sizes" id="sizes"><option>S<option>M<option value="">any</select>' + ["mon", "tue"].map(d => `<input type="checkbox" name="day" value="${d}" id="${d}">`).join("") + '<input type="checkbox" name="day" value="off" disabled><input type="checkbox" name="alone" value="1" id="alone"><input name="mail" id="mail"><input name="mail"><input name="name"><input type="checkbox"><input type="checkbox"><fieldset disabled><select multiple name="closed"><option selected>x</select></fieldset>' + button("ok"))
    + '<input type="checkbox" name="out" value="a" form="f" id="out"><input type="checkbox" name="out" value="b" form="f">',
  "/auto": count + form("f", 'live live-auto method="post" action="/json" live-refresh="count"', '<input type="checkbox" name="on" id="box"><select name="s" id="sel"><option>1<option>2</select>') + form("g", 'live live-auto method="post" action="/no" live-refresh="count"', '<input type="checkbox" name="on" id="bad">'),
  "/parts": count + '<ul id="list"><li id="i0">first</li><li id="ia">a</li><li id="ib">b</li></ul><div id="side"><input id="keep" value="v0"><details id="d"><summary id="sum">s</summary>x</details></div>'
    + form("f", 'live="parts" method="post" action="/rows"', '<input name="t" id="t" value="one">' + button("add") + button("less", 'formaction="/less"') + button("order", 'formaction="/order"') + button("refused", 'formaction="/refused"') + button("no", 'formaction="/no"') + button("page500", 'formaction="/page500"') + button("multi", 'formenctype="multipart/form-data"') + button("moved", 'formaction="/moved"'))
    + form("s", 'live="parts" live-auto action="/found"', '<input name="q" id="q">' + button("find")) + '<a id="a" live="parts" href="/found?a">a</a> <a id="off" live="parts" live-address="off" href="/found?off">off</a> <a id="plain" live="parts" href="/plain">plain</a>',
  "/keys": form("f", 'action="/links" live-into="found"', '<input name="q" id="q" live-key="/"><input name="e" type="hidden">') + '<div id="found"></div><input id="other"><code id="code">copy me</code>' + button("copy", "live-copy") + button("named", 'live-copy="other2"') + '<p id="other2">and me</p>' + button("k", 'live-key="k" onclick="this.title += 1"'),
  "/put": '<div id="r1">' + button("one", 'live-put="f" name="line" value="1"') + '</div><div id="r2">' + button("two", 'live-put="f" name="line" value="2"') + '</div><div id="home">' + form("f", 'live method="post" action="/json" live-refresh="nothing"', '<input type="hidden" name="line"><textarea id="t" name="t"></textarea>' + button("send") + button("undo", 'type="reset"')) + "</div>",
  "/events-page": '<div id="a" live-src="/n" live-events="/events" live-topic="issues more">a</div><div id="b" live-src="/n" live-events="/events">b</div><div id="c" live-src="/n" live-events="/events2">c</div><div id="back" live-src="/n" live-when="back">back <input id="i"></div>',
  "/every-page": '<div id="e" live-src="/every" live-when="every 2s"><p id="name">web1</p><p id="state">starting</p></div>', "/seen": tall(12) + '<div id="late" live-src="/n" live-when="seen">wait</div>', "/seen-busy": tall(12) + '<div id="late" live-src="/later" live-when="seen">wait</div>',
  "/spy": `<div id="spy" live-spy style="position:fixed;top:0;right:0;height:100px;overflow:auto">${[0, 0, 1, 2, 9, 3].map(i => `<a style="display:block;height:50px" href="#s${i}">${i}</a>`).join("")}</div><div style="height:200px"></div>${[0, 1, 2, 3].map(i => `<section id="s${i}" style="height:900px"></section>`).join("")}`,
  "/spy-short": `<div id="spy" live-spy style="position:fixed;top:0;right:0">${[0, 1, 2, 3].map(i => `<a style="display:block" id="to${i}" href="#s${i}">${i}</a>`).join("")}</div>${[0, 1, 2, 3].map(i => `<section id="s${i}" style="height:${i === 3 ? 3000 : 40}px"></section>`).join("")}`,
  "/spy-pages": `<div id="spy" live-spy style="height:100px;overflow:auto">${[0, 1, 2, 3].map(i => `<a style="display:block;height:50px" href="/p${i}"${i === 2 ? ' aria-current="page"' : ""}>${i}</a>`).join("")}</div>`,
  "/keysigns": [["up", 'live-passkey="register" action="/up/begin" live-finish="/finish" live-done="/other"'], ["in", 'live-passkey="login" action="/in/begin" live-finish="/finish" live-done="https://elsewhere.test/"'], ["fails", 'live-passkey="login" action="/in/begin" live-finish="/finish/no"'], ["again", 'live-passkey="register" action="/again/begin" live-finish="/finish"'], ["stop", 'live-passkey="register" action="/stop/begin" live-finish="/finish"'],
    ["enroll", 'live-passkey="register" live-hash="k" action="/up/begin" live-finish="/enroll" live-next="/sign" live-done="/other"'], ["stays", 'live-passkey="register" live-hash="k" action="/up/begin" live-finish="/enroll" live-next="/sign/stays" live-done="/other"'], ["off", 'live-passkey="register" action="/up/begin" live-finish="/enroll" live-next="https://elsewhere.test/"']]
    .map(([id, how]) => form(id, `live method="post" ${how}`, '<input name="handle" value="ada"><input name="label">' + button("b-" + id) + (id === "in" ? button("deny", 'formaction="/silent" formnovalidate') : ""))).join(""),
  "/accents-page": `<div id="seen" live-src="/accent" live-when="seen">wait</div><div id="every" live-src="/accent" live-when="every 2s">wait</div><ul id="list"></ul><div id="side"></div>${form("f", 'live="parts" method="post" action="/accents"', button("add") + button("clear", 'formaction="/none"'))}${form("g", 'live method="post" action="/json" live-refresh="\n seen\r\n\tevery " live-hash="a\tb\nc"', button("names"))}`,
  "/names": count + ["createElement", "createTextNode", "createComment", "addEventListener", "hidden"].map(n => `<form name="${n}"></form>`).join("") + form("f", 'live method="post" action="/json" live-refresh="count"', ["action", "addEventListener", "closest", "contains", "elements", "getAttribute", "id", "insertBefore", "nextElementSibling", "parentElement", "querySelectorAll", "remove", "setAttribute"].map(n => `<input name="${n}" value="1">`).join("") + button("ok") + button("no", 'formaction="/no"')),
  "/app": "<p>before</p><main live-app><p>old</p></main>",
};
const el = (tag, at, ...c) => [tag, Object.entries(at), c];
const app = { t: "full", v: 1, c: ["hi", el("input", { id: "i", value: "a", "live-on": "input:3 keydown:4 focus:5" }), el("p", { id: "p" }, "one", el("b", { "live-on": "click:7" }, "two")), el("form", { "live-on": "submit:9" }, el("input", { name: "x", value: "1" }), el("input", { name: "y", value: "2" }), el("input", { name: "y" }), el("button", { id: "sb", name: "by", value: "q" }, "send")), el("input", { type: "checkbox", id: "c", checked: "", "live-on": "change:11" }), el("textarea", { id: "ta", "live-on": "input:12", "live-debounce": "60" }, "text"), el("a", { id: "a", href: "/x", "live-on": "click:13" }, "link"), el("select", {}, el("option", {}, "1"), el("option", { selected: "" }, "2")), el("script", {}, "document.title = 'ran'"), el("a", { href: "javascript:alert(1)", onclick: "alert(1)" }, "bad")] };

// A view with one of each field. `at` is the number of its first event, and what the model has is in the attributes.
const order = ({ name = "", why = "", size, gift, color, rows = ["1", "2"], title = "Order", at = 1 }) => [
  el("h1", {}, title), el("svg", { viewbox: "0 0 10 10", width: "20" }, el("circle", { r: "4" })), el("label", {}, "Name ", el("input", { name: "name", value: name, "live-on": `input:${at}` })),
  el("textarea", { name: "why", "live-on": `change:${at + 1}` }, ...(why ? [why] : [])), el("select", { name: "size", "live-on": `change:${at + 2}` }, ...["S", "M", "L"].map(x => el("option", x === size ? { selected: "" } : {}, x))),
  el("label", {}, el("input", { type: "checkbox", id: "gift", ...(gift && { checked: "" }), "live-on": `click:${at + 3}` }), "Gift"), ...["red", "blue"].map((x, i) => el("input", { type: "radio", name: "color", id: x, value: x, ...(x === color && { checked: "" }), "live-on": `change:${at + 4 + i}` })),
  el("details", {}, el("summary", { id: "more" }, "More"), "text"), el("ul", {}, ...rows.map(x => el("li", { key: x }, el("input", { name: "row" })))), el("button", { id: "ok", "live-on": `click:${at + 6}` }, "Order"),
];
const html = n => typeof n === "string" ? n : `<${n[0]}${n[1].filter(([k]) => k !== "live-on").map(([k, v]) => ` ${k}="${v}"`).join("")}>${n[2].map(html).join("")}${n[0] === "input" ? "" : `</${n[0]}>`}`;
pages["/order-page"] = `<main live-app>${order({}).map(html).join("")}</main>`;

// Letters that follow each other at once, whatever the machine is doing meanwhile.
const burst = t => { for (const c of t) { const f = document.activeElement; f.value += c; f.dispatchEvent(new InputEvent("input", { bubbles: true })); } };

const visits = {
  async send({ p, step, go }) {
    await go("/send"); for (const b of ["ok", "no", "ok", "words", "page500", "silent", "show", "noshow"]) await step("click " + b, () => p.click("#" + b));
    await step("click ok twice at once", () => p.run(() => { document.getElementById("ok").click(); document.getElementById("ok").click(); }));
    await step("Enter in a text", async () => { await p.click("#area"); await p.type("a"); }); await step("Ctrl+Enter", () => p.key("Enter", CTRL)); await step("Meta+Enter", () => p.key("Enter", META));
    await step("a file", async () => { fs.writeFileSync(p.file, "hi"); await p.files("#up", [p.file]); await p.click("#file"); });
    await step("open a window", () => p.run(() => document.getElementById("w").showModal())); await step("refused in it", () => p.click("#stays")); await step("sent in it", () => p.click("#shut"));
    await go("/send#tok=a%20b&x=1"); await step("with the address's part", () => p.click("#show"));
    for (const b of ["done", "then", "link", "away", "elsewhere", "here", "reload"]) { await go("/send"); await step("leave by " + b, () => p.click("#" + b)); }
  },
  async several({ p, step, go }) {
    await go("/several"); await step("nothing", () => p.click("#ok")); for (const b of ["mon", "alone", "out"]) await p.click("#" + b); await p.run(() => { document.getElementById("sizes").value = "M"; }); await p.click("#mail"); await p.type("a"); await step("one of each", () => p.click("#ok"));
    await p.click("#tue"); await p.run(() => { for (const o of document.getElementById("sizes").options) o.selected = true; }); await step("several", () => p.click("#ok"));
  },
  async auto({ p, step, go }) {
    await go("/auto"); await step("tick", () => p.click("#box")); await step("untick", () => p.click("#box")); await step("choose", () => p.run(() => { const s = document.getElementById("sel"); s.value = "2"; s.dispatchEvent(new Event("input", { bubbles: true })); s.dispatchEvent(new Event("change", { bubbles: true })); }));
    await step("three times at once", () => p.run(() => { const b = document.getElementById("box"); b.click(); b.click(); b.click(); })); await step("refused", () => p.click("#bad"));
  },
  async parts({ p, step, go, x }) {
    await go("/parts"); await step("open something", () => p.click("#sum")); await step("type beside it", async () => { await p.click("#keep"); await p.type("ty"); });
    for (const b of ["add", "add", "order", "less", "refused", "no", "page500", "multi"]) await step("click " + b, () => p.click("#" + b));
    // Chrome may take the focus from the button while its form is sent: it is back after that.
    await step("out of reach", async () => { x.down = true; await p.click("#add"); }); x.down = false;
    await step("moved", () => p.click("#moved"));
    await go("/parts"); await step("type a search", async () => { await p.click("#q"); await p.run(burst, "tea"); }); await step("ask for it", () => p.click("#find")); await step("a link", () => p.click("#a")); await step("a link that keeps the address", () => p.click("#off"));
    await step("a link for a new tab", () => p.run(() => { const e = new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true }); addEventListener("click", x => { document.body.title = x.defaultPrevented; x.preventDefault(); }, { once: true }); document.getElementById("a").dispatchEvent(e); }));
    await step("back", () => p.run(() => history.back())); await go("/parts"); await step("a link to a page without parts", () => p.click("#plain"));
  },
  async keys({ p, step, go }) {
    await go("/keys"); await step("/", () => p.key("/")); await step("type", () => p.run(burst, "cat")); for (const k of ["ArrowDown", "ArrowDown", "ArrowDown", "ArrowUp", "ArrowUp", "Escape", "k"]) await step(k, () => p.key(k)); await step("Ctrl+k", () => p.key("k", CTRL));
    await step("k in a field", async () => { await p.click("#other"); await p.key("k"); }); await step("copy", () => p.run(async () => { document.getElementById("copy").click(); })); await step("a moment later", () => p.run(() => tick())); await step("what was copied", () => p.run(async () => { document.getElementById("other").value = await navigator.clipboard.readText().catch(e => "copied"); }));
    await step("copy by name, refused", () => p.run(() => { navigator.clipboard.writeText = async () => { throw 1; }; document.getElementById("named").click(); })); await step("what is selected", () => p.run(() => { document.getElementById("other").value = getSelection().toString(); }));
  },
  async put({ p, step, go }) {
    await go("/put"); await step("one", () => p.click("#one")); await step("type", () => p.type("why")); await step("two", () => p.click("#two")); await step("two again", () => p.click("#two")); await step("two, a third time", () => p.click("#two")); await step("Escape", () => p.key("Escape")); await step("Escape again", () => p.key("Escape"));
    await step("one", () => p.click("#one")); await step("undo", () => p.click("#undo")); await step("one", () => p.click("#one")); await step("send", () => p.click("#send"));
  },
  async events({ p, step, go, x }) {
    await go("/events-page"); const say = (i, t) => () => { x.events[i].write(t); };
    await step("an event without a name", say(0, "id: issues@3\ndata: {}\n\n")); await step("one of another topic", say(0, "id: users@3\ndata: {}\n\n")); await step("two with names", say(0, "event: more\nid: more@4\ndata: {}\n\nevent: issues\nid: issues@5\ndata: {}\n\n")); await step("one of the other address", say(1, "id: any@1\ndata: {}\n\n"));
    await step("back in the window while typing there", async () => { await p.click("#i"); await p.run(() => { dispatchEvent(new Event("focus")); }); }); await step("back in the window", async () => { await p.run(() => { document.activeElement.blur(); dispatchEvent(new Event("focus")); }); });
  },
  async every({ p, step, go, x }) {
    const tick = (now, answer) => step(now, () => { x.every = answer ? [answer] : []; return p.run(() => tick()); });
    await go("/every-page"); await p.run(() => { document.getElementById("state").mark = "the same element"; }); await tick("runs", "runs");
    for (let i = 0; i < 7; i++) await tick("trouble", "trouble"); await tick("sign in", "sign in"); await tick("runs again", "runs again"); await tick("the last"); await tick("nothing more"); await step("the same element", () => p.run(() => { document.body.title = document.getElementById("state").mark; }));
    await step("back in the window", async () => { x.every = ["one more"]; await p.run(() => { dispatchEvent(new Event("focus")); }); });
    await step("taken out of the page", () => p.run(() => { window.e = document.getElementById("e"); e.remove(); })); await tick("out of the page", "nobody asks"); await step("put back", () => p.run(() => { document.body.append(e); })); await tick("asked again", "here again");
  },
  async seen({ p, step, go, x }) {
    await go("/seen"); await step("not yet", () => p.run(() => scrollTo(0, 500))); await step("out of reach", async () => { x.down = true; await p.run(() => scrollTo(0, 3000)); }); x.down = false; await step("in reach", () => p.run(() => tick()));
    await go("/seen-busy"); await step("no answer now", async () => { x.busy = true; await p.run(() => scrollTo(0, 3000)); }); x.busy = false; await step("an answer", () => p.run(() => tick()));
    const to = y => step("at " + y, () => p.run(y => { scrollTo(0, y); return new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))).then(() => { document.body.title = document.getElementById("spy").scrollTop; }); }, y));
    await go("/spy"); for (const y of [0, 1000, 1800, 2700, 0]) await to(y); await go("/spy-short"); await step("the one asked for", () => p.click("#to1")); await to(60); await step("another one", () => p.click("#to2")); await go("/spy-pages"); await to(0);
  },
  async names({ p, step, go }) { await go("/names"); for (const b of ["ok", "no", "ok"]) await step("click " + b, () => p.click("#" + b)); },
  async accents({ p, step, go }) {
    await go("/accents-page#a=1&b=2&c=3"); await step("every", () => p.run(() => tick())); await step("add", () => p.click("#add")); await step("names", () => p.click("#names"));
    await step("a long list goes", () => p.run(() => { document.getElementById("list").innerHTML = '<li id="i">.</li>'.repeat(20000); document.getElementById("clear").click(); }));
    await go("/app", "http-status.localhost");
  },
  async passkeys({ p, step, go, x }) { for (const f of ["up", "in", "fails", "again", "stop", "enroll", "stays", "off"]) { x.n = 0; await go("/keysigns#k=secret&other=x"); await step(f, () => p.click("#b-" + f)); } await go("/keysigns"); await step("deny", () => p.click("#deny")); },
  async app({ p, step, go, x }) {
    await go("/app"); const tell = (name, o) => step(name, () => x.tell(o));
    await tell("all of it", app); await step("click", () => p.click("b")); await step("type", async () => { await p.click("#i"); await p.type("bc"); });
    await tell("a value the server hadn't heard about", { t: "patch", from: 1, v: 2, ops: [["a", [1], "value", "server"]] }); await tell("a value after it had", { t: "patch", from: 2, v: 3, ack: 99, ops: [["a", [1], "value", "server2"], ["t", [0], "ho"], ["a", [2], "title", "x"], ["p", [2], ["tail", el("i", {}, "it")]]] });
    await step("submit", () => p.click("#sb")); await step("check", () => p.click("#c")); await step("write", async () => { await p.click("#ta"); await p.run(burst, "xyz"); }); await step("link", () => p.click("#a"));
    await tell("children", { t: "patch", from: 3, v: 4, ops: [["k", [2], [3, 0, el("u", {}, "new"), 1]], ["x", [2], 3], ["r", [0], el("h1", {}, "title")], ["a", [2], "title", null]] }); await tell("text", { t: "patch", from: 4, v: 5, ops: [["t", [5, 0], "from the server"]] });
    await tell("a patch for another version", { t: "patch", from: 9, v: 10, ops: [] }); await tell("a patch that doesn't fit", { t: "patch", from: 5, v: 6, ops: [["t", [2], "x"]] }); await step("more than fits in a message", () => p.run(() => { const i = document.querySelector("#i"), was = i.value; i.value = "\\".repeat(25e5); i.dispatchEvent(new Event("input", { bubbles: true })); i.value = was; }));
    await tell("all of it again", { t: "full", v: 7, c: ["x"] }); await tell("an error", { t: "error", text: "oh no" });
    await step("hang up", () => { x.sockets.at(-1).destroy(); }); await tell("reload", { t: "reload" });
  },
  // A connection that is lost, with what the reader does before it is there, while it is gone, and after that.
  async lost({ p, step, go, x }) {
    const tell = (name, o) => step(name, () => x.tell(o)), hangUp = () => step("hang up", () => { x.sockets.at(-1).destroy(); }), full = (v, ack, o, k) => ({ t: "full", v, ack, ...(k && { k }), c: order(o) });
    await go("/order-page"); await step("type before the view is there", async () => { await p.click("[name=name]"); await p.type("ad"); });
    await tell("the view is there", full(1, 0, {}, "one")); await tell("it heard that", { t: "patch", from: 1, v: 2, ack: 1, ops: [["a", [2, 1], "value", "ad"]] });
    await step("open something", () => p.click("#more")); await step("pick", async () => { await p.click("#gift"); await p.click("#blue"); await p.run(() => { const s = document.querySelector("select"); s.value = "M"; s.dispatchEvent(new Event("input", { bubbles: true })); s.dispatchEvent(new Event("change", { bubbles: true })); }); });
    await step("type in a row", async () => { await p.click("li:last-child input"); await p.type("ro"); }); await tell("the rows move", { t: "patch", from: 2, v: 3, ack: 4, ops: [["k", [9], [["li", [["key", "3"]], [el("input", { name: "row" })]], 1, 0]]] });
    await tell("all of it, the same view", full(4, 4, { name: "ad", gift: true, color: "blue", size: "M", rows: ["4", "3", "2"], title: "Order now" }));
    await step("type a moment before it is gone", async () => { await p.click("[name=name]"); await p.type("a"); }); await hangUp();
    await step("type meanwhile", () => p.type(" l")); await step("press meanwhile", async () => { await p.click("#ok"); await p.click("#ok"); }); await step("write meanwhile", async () => { await p.click("textarea"); await p.type("why"); await p.click("#ok"); });
    await tell("it is back, and has heard the first letter", { t: "back", ack: 5 }); await tell("what came meanwhile", { t: "patch", from: 4, v: 5, ack: 5, ops: [["a", [2, 1], "value", "ada"], ["t", [0, 0], "Order again"]] }); await tell("and what it makes of the rest", { t: "patch", from: 5, v: 6, ack: 10, ops: [["a", [2, 1], "value", "ada l"], ["t", [0, 0], "Ordered"]] });
    await step("no sign of life", () => p.run(() => tick())); await step("type", async () => { await p.click("[name=name]"); await p.type("o"); });
    await tell("it is another view now", full(1, 0, { at: 21, color: "red", rows: ["2", "5"] }, "two")); await tell("it heard that", { t: "patch", from: 1, v: 2, ack: 16, ops: [["a", [2, 1], "value", "ada lo"]] });
    await hangUp(); await tell("a view that asks something else", { t: "full", v: 1, ack: 0, k: "three", c: [el("h1", {}, "Hello"), el("label", {}, "Your name ", el("input", { name: "name", value: "", "live-on": "input:1" })), el("textarea", { name: "why", "live-on": "input:2" }), el("textarea", { name: "why", "live-on": "input:3" })] });
  },
};

// The lines that went and came, in order.
const change = (a, b) => {
  let i = 0, end = 0; while (i < a.length && a[i] === b[i]) i++; while (end < a.length - i && end < b.length - i && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
  const x = a.slice(i, a.length - end), y = b.slice(i, b.length - end), t = Array.from({ length: x.length + 1 }, () => new Int32Array(y.length + 1)), out = [];
  for (let i = x.length; i--;) for (let k = y.length; k--;) t[i][k] = x[i] === y[k] ? t[i + 1][k + 1] + 1 : Math.max(t[i + 1][k], t[i][k + 1]);
  for (let i = 0, k = 0; i < x.length || k < y.length;) if (i < x.length && x[i] === y[k]) { i++; k++; } else if (k >= y.length || (i < x.length && t[i + 1][k] >= t[i][k + 1])) out.push("- " + x[i++]); else out.push("+ " + y[k++]);
  return out;
};
const visit = async (browser, name, source) => {
  const x = await site(pages, answers, source), p = await browser.page(), out = []; p.file = path.join(browser.dir, "a.txt"); x.n = 0; x.every = []; let was = { lines: [], at: "", focus: "" };
  const settled = async () => { let last, same = 0; for (let i = 0; i < 100 && same < 4; i++) { await new Promise(r => setTimeout(r, 25)); let now; try { now = JSON.stringify([await p.run(() => document.readyState === "complete" && document.documentElement.outerHTML + timers.length + location), x.asked.length]); } catch { now = undefined; } same = now !== undefined && now === last ? same + 1 : 0; last = now; } };
  const note = async (title, all) => {
    await settled(); const now = await p.look(), base = t => t.replaceAll(x.url, "");
    out.push(`## ${name}: ${title}`, ...x.asked.splice(0).sort().map(a => "asks " + base(a)), ...(now.timers.length ? ["waits " + base(now.timers.join(", "))] : []), ...(now.at !== was.at ? ["at " + now.at] : []), ...(now.focus !== was.focus ? ["focus " + (now.focus || "none")] : []), ...(all ? [] : change(was.lines, now.lines)), ...p.errors.splice(0).map(e => "ERROR " + e), ""); was = now;
  };
  try { await visits[name]({ p, x, go: async (url, host = "localhost") => { await p.go("about:blank"); await p.go(x.url.replace("localhost", host) + url); await note("open " + url, true); }, step: async (title, f) => { await f(); await note(title); } }); } finally { x.close(); await p.close(); }
  return out.join("\n");
};
(async () => {
  const browser = await open(chrome), source = fs.readFileSync(script, "utf8"), file = path.join(__dirname, "live.txt");
  const got = (await Promise.all(Object.keys(visits).map(name => visit(browser, name, source)))).join("\n");
  await browser.close();
  if (write === "write") { fs.writeFileSync(file, got); console.log("ok"); return; }
  const steps = t => t.replace(/\r\n/g, "\n").split(/^(?=## )/m), want = steps(fs.readFileSync(file, "utf8")), has = steps(got), off = has.map((s, i) => s === want[i] ? "" : `${s}\nand should be:\n${want[i]}`).filter(Boolean);
  console.log(off.length || has.length !== want.length ? `${off.length} of ${has.length} steps differ:\n${off.slice(0, 3).join("\n")}` : "ok");
})().catch(e => { console.log(e.stack); process.exit(1); });
