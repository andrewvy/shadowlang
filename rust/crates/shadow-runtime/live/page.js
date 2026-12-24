// The browser's side of `Page` (page.shd): one short function for each operation, `Page_` and its name, and the queue that
// hands events to live.shd one at a time. What comes out has the type it says; text is NFC, as all Text is, but HTML is left
// as it came. One `const` or `let` at the start of a line for each; the script gets those that it uses.
// A form gives its fields by their names before its own properties, and so does the document with its forms and pictures: a
// field may be called `remove`. This gives what the browser means by a name.
const real = n => n === document || n instanceof HTMLFormElement ? new Proxy(n, { get: (_, k) => { const x = Reflect.get(Object.getPrototypeOf(n), k, n); return typeof x == 'function' ? x.bind(n) : x; }, set: (_, k, v) => Reflect.set(Object.getPrototypeOf(n), k, v, n) }) : n;
const doc = real(document);
const plain = t => { t = String(t ?? ''); return joins.test(t) ? t.toWellFormed().normalize('NFC') : t; };
const orNone = t => t == null ? null : plain(t);
const round = x => Math.round(Number(x) || 0);

// ---------- events ----------
let model = 0;
let update = 0;
let busy = false;
const queue = [];
const after = [];
// One event at a time: moving the focus or sending a form makes the browser send another before this one is done.
const emit = e => {
  queue.push(e);
  if (busy) return;
  busy = true;
  try {
    while (queue.length || after.length) if (queue.length) { const x = queue.shift(); try { model = update(model, x); } catch (y) { console.error(y); } } else { busy = false; after.shift()(); busy = true; }
  } finally { busy = false; }
};
const send = (name, more) => emit({ name, id: 0, target: null, by: null, key: '', detail: '', held: [], ...more });
const elementAt = n => { const { nodeType, parentElement } = real(n) ?? {}; return nodeType === 1 ? n : nodeType ? parentElement : null; };
const heard = (name, e) => send(name, { e, target: elementAt(e.target), by: e.submitter, key: plain(e.key),
  held: [e.ctrlKey && 'ctrl', e.metaKey && 'meta', e.shiftKey && 'shift', e.altKey && 'alt', (e.isComposing || e.keyCode === 229) && 'composing', !e.button && 'main', e.state?.live && 'live'] });
const Page_name = e => e.name;
const Page_id = e => e.id;
const Page_target = e => e.target;
const Page_by = e => e.by;
const Page_key = e => e.key;
const Page_held = (e, what) => e.held.includes(what);
const Page_detail = e => e.detail;
const Page_answer = e => e.answer;
const Page_prevented = e => !!e.e?.defaultPrevented;
const Page_prevent = e => e.e?.preventDefault();
const Page_listen = (n, name) => real(n).addEventListener(name, e => heard('app:' + name, e), true);

// ---------- what answers later: a number now, an event "done" with that number when it is over ----------
const jobs = new Map();
let latest = 0;
const later = start => { const id = ++latest; start(more => { if (jobs.delete(id)) send('done', { id, ...more }); }, id); return id; };
const Page_later = ms => later((done, id) => { const t = setTimeout(() => done({}), ms); jobs.set(id, () => clearTimeout(t)); });
const Page_stop = id => { const j = jobs.get(id); jobs.delete(id); j?.(); };
const Page_abort = id => jobs.get(id)?.();
const Page_frame = () => { requestAnimationFrame(() => send('frame')); };

// ---------- asking the server ----------
const params = l => new URLSearchParams(l.map(x => [x.name, x.value]));
const Page_params = l => params(l).toString();
const Page_param = (t, k) => orNone(new URLSearchParams(t).get(k));
const lost = { arrived: false, ok: false, status: '', moved: false, url: '', kind: '', live: '', text: '', html: '' };
const reply = async r => { const html = await r.text(); return { arrived: true, ok: r.ok, status: plain(r.status + ' ' + r.statusText), moved: !!r.redirected, url: plain(r.url), kind: plain(r.headers.get('content-type')), live: plain(r.headers.get('x-live')), text: plain(html), html }; };
const Page_ask = r => later((done, id) => {
  const c = new AbortController(), [x, by] = r.body.a, kind = r.body.$, body = kind === 'Nothing' ? undefined : kind === 'Words' ? x : kind === 'Params' ? params(x) : new FormData(x, by);
  jobs.set(id, () => c.abort());
  fetch(r.url, { method: r.method, headers: r.headers.map(x => [x.name, x.value]), body, credentials: 'same-origin', signal: c.signal }).then(reply).catch(() => lost).then(answer => done({ answer }));
});
const Page_follow = u => { const id = ++latest, s = new EventSource(u); jobs.set(id, s); s.onmessage = e => send('heard', { id, key: 'message', detail: plain(e.lastEventId) }); return id; };
const Page_hear = (id, topic) => jobs.get(id).addEventListener(topic, e => send('heard', { id, key: topic, detail: plain(e.lastEventId) }));
// 4000 says that this page comes back. After any other goodbye the server forgets the view.
const Page_dial = u => { const id = ++latest, s = new WebSocket(u); jobs.set(id, Object.assign(() => s.close(4000), { s })); s.onopen = () => send('opened', { id }); s.onmessage = e => send('told', { id, detail: plain(e.data) }); s.onclose = () => { jobs.delete(id); send('closed', { id }); }; return id; };
const Page_tell = (id, t) => { const s = jobs.get(id)?.s; if (s?.readyState === 1) s.send(t); };
// A message has 16 MiB at most (server.rs), and each of these takes up to three bytes.
const Page_fits = t => t.length <= 5e6;

// ---------- the page ----------
// A property that `Page` may read or change. The name of any other is an error.
const at = (n, k, allowed) => { if (!allowed.test(k)) throw Error(k); return real(n)[k]; };
// What the browser refuses to change stays as it is, and the rest of the event goes on.
const quiet = f => (...a) => { try { f(...a); } catch (y) { console.error(y); } };
const Page_find = (n, q) => [...real(n ?? doc).querySelectorAll(q)];
const Page_closest = (n, q) => real(n).closest?.(q);
const Page_byId = id => doc.getElementById(id);
const Page_near = (n, k) => at(n, k, /^(parentElement|firstChild|firstElementChild|nextSibling|nextElementSibling|previousElementSibling|content|form)$/);
const Page_all = (n, k) => [...at(n, k, /^(children|childNodes|elements|options)$/) ?? []];
const Page_active = () => doc.activeElement;
const Page_same = (a, b) => a === b;
const Page_equal = (a, b) => real(a).isEqualNode(b);
const Page_holds = (a, b) => real(a).contains(b);
const Page_attr = (n, k) => orNone(real(n).getAttribute?.(k));
const Page_attrs = n => [...real(n).attributes].map(x => ({ name: x.name, value: plain(x.value) }));
const Page_text = (n, k) => plain(at(n, k, /^(nodeName|textContent|data|value|defaultValue|type|name|href|target|action|formAction|enctype)$/));
const Page_flag = (n, k) => !!at(n, k, /^(isConnected|isContentEditable|attributes|checked|defaultChecked|selected|defaultSelected)$/);
const Page_number = (n, k) => round(at(n, k, /^(scroll|client)Height$/));
const Page_box = n => { const b = real(n).getBoundingClientRect(); return { top: round(b.top), bottom: round(b.bottom) }; };
const Page_style = (n, k) => plain(getComputedStyle(n)[k]);
const fields = l => l.map(([name, value]) => ({ name: plain(name), value: plain(value) }));
const Page_fields = (f, by) => fields([...new FormData(f, by)].filter(x => typeof x[1] === 'string'));
const Page_files = (f, by) => fields([...new FormData(f, by)].map(([k, v]) => [k, v.name ?? v]));
const Page_set = quiet((n, k, v) => real(n).setAttribute(k, v));
const cases = new Map();
const cased = (n, k) => { if (/xhtml$/.test(real(n).namespaceURI)) return k; if (!cases.has(k)) cases.set(k, inner('<svg ' + k + '>').attributes[0].name); return cases.get(k); };
const Page_put = quiet((n, k, v) => real(n).setAttribute(cased(n, k), v));
const Page_drop = (n, k) => real(n).removeAttribute(cased(n, k));
const Page_refuse = why => { throw Error(why); };
const Page_unset = (n, k) => real(n).removeAttribute(k);
// The caret stays as far from the end as it was.
const Page_setText = quiet((n, k, v) => {
  at(n, k, /^(textContent|data|value|defaultValue)$/);
  const after = k === 'value' && n === doc.activeElement && n.selectionEnd != null ? n.value.length - n.selectionEnd : null;
  real(n)[k] = v;
  if (after != null) { const to = Math.max(0, n.value.length - after); n.setSelectionRange(to, to); }
});
// What is typed in a field changes with as little as it takes, as if the reader had typed that: it can be undone, and what was
// chosen stays chosen. The caret stays in front of what comes after it, or else behind what comes before it. No page hears of
// it, as of any other change that code makes.
let writing = false;
const due = new WeakSet();
// A change that nobody was told of is told when the reader leaves the field, as the browser would have.
const owe = n => {
  if (due.has(n)) return;
  due.add(n);
  const pay = e => {
    if (writing || e.target !== n) return;
    for (const x of ['blur', 'change']) removeEventListener(x, pay, true);
    due.delete(n);
    if (e.type === 'blur') n.dispatchEvent(new Event('change', { bubbles: true }));
  };
  for (const x of ['blur', 'change']) addEventListener(x, pay, true);
};
const Page_write = quiet((n, v) => {
  const was = n.value, told = ['input', 'change', 'blur', 'focusout', 'focus', 'focusin'], still = e => { e.stopImmediatePropagation(); if (e.type === 'change') owe(n); };
  if (plain(was) === v) return;
  if (n !== doc.activeElement || n.selectionEnd == null) { n.value = v; return; }
  const from = n.selectionStart, end = n.selectionEnd, most = Math.min(was.length, v.length);
  let a = 0, b = 0;
  while (a < most && was[a] === v[a]) a++;
  while (b < most - a && was[was.length - 1 - b] === v[v.length - 1 - b]) b++;
  const put = v.slice(a, v.length - b);
  for (const x of told) addEventListener(x, still, true);
  writing = true;
  try {
    // Chrome takes a second over 500 lines.
    if (put.length < 50000 && put.split('\n').length < 200) { n.setSelectionRange(a, was.length - b); doc.execCommand(put ? 'insertText' : 'delete', false, put); }
    if (n.value !== v) n.value = v;
    const late = v.length - was.length + end, to = v.endsWith(was.slice(end)) ? late : v.startsWith(was.slice(0, end)) ? end : Math.max(a, late);
    n.setSelectionRange(from < end ? Math.min(from, to) : to, to);
    // A caret that is on another line now comes into view, which a browser does by itself only for a field that gets the focus.
    if (from === end && put.includes('\n')) { n.blur(); n.focus(); }
  } finally { writing = false; for (const x of told) removeEventListener(x, still, true); }
});
// What is in a field before what is chosen (or the caret), that, and what comes after it.
const Page_parts = n => { const { value, selectionStart: a, selectionEnd: b } = real(n), t = String(value ?? ''); return [t.slice(0, a ?? t.length), t.slice(a ?? t.length, b ?? t.length), t.slice(b ?? t.length)].map(plain); };
const Page_setFlag = (n, k, v) => { at(n, k, /^(hidden|disabled|checked|defaultChecked|selected|defaultSelected)$/); real(n)[k] = v; };
const Page_scrollBy = (n, px) => { real(n).scrollTop += px; };
const Page_make = t => doc.createElement(t);
// Drawings and formulas have elements of their own, whose names and attributes the browser knows best: `viewbox` is `viewBox`.
const inner = p => { const t = doc.createElement('template'); t.innerHTML = p; return t.content.firstChild; };
const Page_makeIn = (p, t) => { const of = /[^/]*$/.exec(real(p).namespaceURI)[0]; return (t === 'svg' || t === 'math' ? inner('<' + t + '>') : of === 'svg' ? inner('<svg><' + t + '>').firstChild : of === 'MathML' ? inner('<math><' + t + '>').firstChild : 0) || doc.createElement(t); };
const Page_words = t => doc.createTextNode(t);
const Page_mark = () => doc.createComment('');
const Page_insert = quiet((p, n, before) => real(p).insertBefore(n, before));
const Page_replace = quiet((n, by) => real(n).replaceWith(by));
const Page_remove = n => real(n).remove();
const Page_html = (n, t) => { real(n).innerHTML = t; };
const Page_parse = t => { const x = doc.createElement('template'); x.innerHTML = t; return x.content; };
const Page_mentions = (t, letters) => t.toLowerCase().includes(letters);
const Page_act = (n, what) => { if (/^(click|requestSubmit)$/.test(what)) after.push(() => real(n)[what]()); else if (what === 'focusStill') real(n).focus({ preventScroll: true }); else if (what === 'selectAll') getSelection().selectAllChildren(n); else if (/^(focus|blur|select|reset|close|hidePopover)$/.test(what)) try { real(n)[what](); } catch { } };
const notes = new WeakMap();
const Page_kept = (n, k) => notes.get(n)?.[k] ?? 0;
const Page_keep = (n, k, v) => { notes.set(n, { ...notes.get(n), [k]: v }); };
// The one place that adds a script: the page's policy lets this script do so, and its address is one that only islands have.
const Page_island = (code, of) => later((done, id) => {
  jobs.set(id, () => { });
  if (!/^\/_shadow\/i\/[0-9a-f]{64}$/.test(code)) throw Error(code);
  const s = doc.createElement('script'); s.src = code; s.of = of; s.onload = () => { s.remove(); done({ held: ['ok'] }); }; s.onerror = () => { s.remove(); done({}); }; doc.head.append(s);
});
let eye = 0;
const Page_eye = (n, on) => { eye ||= new IntersectionObserver(es => es.forEach(x => { if (x.isIntersecting) send('seen', { target: x.target }); }), { rootMargin: '1000px 0px' }); on ? eye.observe(n) : eye.unobserve(n); };

// ---------- engines and frames ----------
// WebAssembly that answers questions (engine.js), one worker for each module. It is done with an element's question before it
// gets that element's next one, and only the newest one waits. It goes when no element on the page asks it anything.
const engines = new Map();
const engineOf = url => {
  if (!/^\/_shadow\/a\/[0-9a-f]{64}\.wasm$/.test(url)) throw Error(url);
  let g = engines.get(url);
  if (g) return g;
  const waits = new Map(), all = new Set();
  let worker = null, now = null;
  const stop = () => { worker?.terminate(); worker = now = null; };
  const next = () => {
    if (now || !waits.size) return;
    const [n, question] = waits.entries().next().value;
    waits.delete(n); now = n;
    if (!worker) {
      worker = new Worker('/_shadow/engine.js');
      worker.onmessage = ({ data: { answer, broken } }) => said(broken == null ? 'app:answer' : 'app:broken', answer ?? broken);
      worker.onerror = () => said('app:broken', 'The engine did not start');
    }
    worker.postMessage({ url, question });
  };
  // One that broke starts anew with the next question.
  const said = (name, t) => { const n = now; now = null; if (name === 'app:broken') stop(); if (all.has(n) && !waits.has(n) && real(n).isConnected) send(name, { target: n, detail: plain(t) }); next(); };
  const tidy = () => { for (const n of all) if (!real(n).isConnected) { all.delete(n); waits.delete(n); } if (!all.size) { stop(); gone.disconnect(); engines.delete(url); } };
  const gone = new MutationObserver(tidy);
  gone.observe(document, { childList: true, subtree: true });
  engines.set(url, g = { ask: (n, question) => { all.add(n); waits.delete(n); waits.set(n, question); next(); }, leave: n => { if (all.delete(n)) { waits.delete(n); tidy(); } } });
  return g;
};
// An element asks one engine at a time, and none without an address.
const Page_engine = (n, url, question) => { for (const [u, g] of engines) if (u !== url) g.leave(n); if (url) engineOf(url).ask(n, question); };
// A page made in the tab, in a frame that shares nothing with this one. Its own policy lets it load nothing and run one script
// (bridge.js), which tells of the links and forms that the reader uses. Both come before all that the page holds, so nothing in
// it can take them out.
const frames = new WeakMap();
const framed = html => `<!doctype html><meta http-equiv="content-security-policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src data:; form-action 'none'; base-uri 'none'; script-src '` + bridge[0] + `'">` + '<scr' + 'ipt>' + bridge[1] + '<\/script>' + html;
const heardFrame = e => {
  const f = [...doc.querySelectorAll('iframe')].find(f => f.contentWindow === e.source), { method, url, body } = e.data ?? {};
  if (f && frames.has(f) && f.srcdoc && [method, url, body].every(x => typeof x === 'string')) send('app:visit', { target: f, detail: plain(JSON.stringify({ method, url, body })) });
};
const Page_frameOf = (n, html) => {
  if (!frames.size) { frames.size = 1; addEventListener('message', heardFrame); }
  const page = framed(html);
  let f = frames.get(n);
  if (!f) {
    frames.set(n, f = {});
    // A page that loads after this one is one that it went to by itself. This one comes back, but not without end.
    n.addEventListener('load', () => { if (!n.srcdoc) return; if (!f.there) f.there = 1; else if (f.back++ < 3) { f.there = 0; n.srcdoc = n.srcdoc; } });
  }
  n.setAttribute('sandbox', 'allow-scripts allow-forms');
  if (n.srcdoc !== page) { f.there = f.back = 0; n.srcdoc = page; }
};

// ---------- the window ----------
const place = u => ({ href: u.href, origin: u.origin, path: u.pathname, search: u.search, hash: u.hash.slice(1) });
const Page_here = () => place(location);
const Page_address = u => { try { return place(new URL(u, location.href)); } catch { return null; } };
const Page_go = quiet((how, u) => { if (how === 'reload') location.reload(); else if (how === 'assign') location.assign(u); else if (how === 'hash') location.hash = u; else if (how === 'push') history.pushState({ live: 1 }, '', u); else history.replaceState({ live: 1 }, '', u || undefined); });
// A browser takes only so many changes of the address, so it changes once they pause, and only while `n` is on the page.
let settling = 0;
const Page_keepHash = (n, t) => { clearTimeout(settling); if (t != null) settling = setTimeout(quiet(() => { const to = t && '#' + t.replace(/[\0- ]/g, escape); if (real(n).isConnected && location.hash !== to) history.replaceState(history.state, '', to || location.href.split('#')[0]); }), 200); };
const Page_hidden = () => doc.hidden;
const Page_height = () => round(innerHeight);
const Page_escape = encodeURIComponent;
const Page_unescape = t => { try { return plain(decodeURIComponent(t)); } catch { return ''; } };
const Page_copy = t => later((done, id) => { jobs.set(id, () => { }); (async () => navigator.clipboard.writeText(t))().then(() => done({ held: ['ok'] }), () => done({})); });

// ---------- passkeys: the browser takes and gives bytes, the server base64url ----------
const to64 = b => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const from64 = t => Uint8Array.from(atob(String(t).replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
const known = l => (l || []).map(c => typeof c === 'string' ? { type: 'public-key', id: from64(c) } : { ...c, id: from64(c.id) });
const passkey = async (kind, options) => {
  const o = JSON.parse(options), k = o.publicKey || o, make = kind === 'create', list = make ? 'excludeCredentials' : 'allowCredentials', publicKey = { ...k, challenge: from64(k.challenge), [list]: known(k[list]) };
  if (make) publicKey.user = { ...k.user, id: from64(k.user.id) };
  const c = await navigator.credentials[kind]({ publicKey }), said = { credentialId: to64(c.rawId) };
  for (const n of make ? ['attestationObject', 'clientDataJSON'] : ['authenticatorData', 'clientDataJSON', 'signature']) said[n] = to64(c.response[n]);
  return { [make ? 'registration' : 'assertion']: said };
};
const Page_passkeys = () => !!(window.PublicKeyCredential && navigator.credentials);
const Page_passkey = (kind, o) => later((done, id) => { jobs.set(id, () => { }); passkey(kind, o).then(x => done({ detail: JSON.stringify(x) }), x => done({ key: plain(x?.name) })); });
