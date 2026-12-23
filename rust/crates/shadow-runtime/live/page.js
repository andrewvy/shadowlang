// The browser's side of `Page` (page.shd): one short function for each operation, and the queue that hands events to
// live.shd one at a time. What comes out has the type it says; text is NFC, as all Text is, but HTML is left as it came.
const { page, begin } = (() => {
  const maybe = x => x == null ? none : some(x), text = t => { t = String(t ?? ''); return joins.test(t) ? t.toWellFormed().normalize('NFC') : t; }, whole = x => Math.round(Number(x) || 0);
  const doc = document, notes = new WeakMap(), jobs = new Map(), queue = [], after = [];
  let state, step, busy = false, last = 0, eye;
  // One event at a time: moving the focus or sending a form makes the browser send another before this one is done.
  const emit = e => { queue.push(e); if (busy) return; busy = true;
    try { while (queue.length || after.length) if (queue.length) { const x = queue.shift(); try { state = step(state, x); } catch (y) { console.error(y); } } else { busy = false; after.shift()(); busy = true; } } finally { busy = false; } };
  const event = (name, more) => ({ name, id: 0, target: none, by: none, key: '', detail: '', held: new Set(), ...more });
  const heard = (name, e) => emit(event(name, { e, target: maybe(e.target?.nodeType ? e.target.nodeType === 1 ? e.target : e.target.parentElement : null), by: maybe(e.submitter), key: text(e.key),
    held: new Set([e.ctrlKey && 'ctrl', e.metaKey && 'meta', e.shiftKey && 'shift', e.altKey && 'alt', e.isComposing && 'composing', !e.button && 'main', e.state?.live && 'live']) }));
  // What answers later: a number now, an event "done" with that number when it is over.
  const later = start => { const id = ++last; start(more => { if (jobs.delete(id)) emit(event('done', { id, ...more })); }, id); return id; };
  const answer = async r => { const html = await r.text(); return { arrived: true, ok: r.ok, status: text(r.status + ' ' + r.statusText), moved: !!r.redirected, url: text(r.url), kind: text(r.headers.get('content-type')), live: text(r.headers.get('x-live')), text: text(html), html }; };
  const lost = { arrived: false, ok: false, status: '', moved: false, url: '', kind: '', live: '', text: '', html: '' };
  const pairs = l => l.map(x => [x.name, x.value]), list = xs => [...xs];
  const entries = (f, by) => [...new FormData(f, by.a[0])], field = ([name, value]) => ({ name: text(name), value: text(value) });
  const place = u => ({ href: u.href, origin: u.origin, path: u.pathname, search: u.search, hash: u.hash.slice(1) });
  const to64 = b => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''), from64 = t => Uint8Array.from(atob(String(t).replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0));
  const keys = l => (l || []).map(c => typeof c === 'string' ? { type: 'public-key', id: from64(c) } : { ...c, id: from64(c.id) });
  const passkey = async (kind, options) => {
    const o = JSON.parse(options), k = o.publicKey || o, publicKey = { ...k, challenge: from64(k.challenge) };
    if (kind === 'create') { publicKey.user = { ...k.user, id: from64(k.user.id) }; publicKey.excludeCredentials = keys(k.excludeCredentials); } else publicKey.allowCredentials = keys(k.allowCredentials);
    const c = await navigator.credentials[kind]({ publicKey }), part = n => ({ [n]: to64(c.response[n]) });
    return kind === 'create' ? { registration: { credentialId: to64(c.rawId), ...part('attestationObject'), ...part('clientDataJSON') } } : { assertion: { credentialId: to64(c.rawId), ...part('authenticatorData'), ...part('clientDataJSON'), ...part('signature') } };
  };
  const at = (n, k, allowed) => { if (!allowed.test(k)) throw Error(k); return n[k]; };
  // What the browser refuses to change stays as it is, and the rest of the event goes on.
  const quiet = f => (...a) => { try { f(...a); } catch (y) { console.error(y); } };
  const page = {
    find: (n, q) => list((n.a[0] ?? doc).querySelectorAll(q)), closest: (n, q) => maybe(n.closest?.(q)), byId: id => maybe(doc.getElementById(id)),
    near: (n, k) => maybe(at(n, k, /^(parentElement|firstChild|firstElementChild|nextSibling|nextElementSibling|previousElementSibling|content|form)$/)), all: (n, k) => list(at(n, k, /^(children|childNodes|elements|options)$/) ?? []),
    active: () => maybe(doc.activeElement), same: (a, b) => a === b, holds: (a, b) => a.contains(b),
    attr: (n, k) => { const v = n.getAttribute?.(k); return v == null ? none : some(text(v)); }, attrs: n => list([...n.attributes].map(x => ({ name: x.name, value: text(x.value) }))),
    text: (n, k) => text(at(n, k, /^(nodeName|textContent|data|value|defaultValue|type|name|href|target|action|formAction|enctype)$/)), flag: (n, k) => !!at(n, k, /^(isConnected|isContentEditable|attributes|checked|defaultChecked|selected|defaultSelected)$/),
    number: (n, k) => whole(at(n, k, /^(scroll|client)Height$/)), box: n => { const b = n.getBoundingClientRect(); return { top: whole(b.top), bottom: whole(b.bottom) }; }, style: (n, k) => text(getComputedStyle(n)[k]),
    fields: (f, by) => list(entries(f, by).filter(x => typeof x[1] === 'string').map(field)), files: (f, by) => list(entries(f, by).map(([k, v]) => field([k, typeof v === 'string' ? v : v.name]))),
    set: quiet((n, k, v) => n.setAttribute(k, v)), unset: (n, k) => n.removeAttribute(k), setText: quiet((n, k, v) => { at(n, k, /^(textContent|data|value|defaultValue)$/); n[k] = v; }), setFlag: (n, k, v) => { at(n, k, /^(hidden|disabled|checked|defaultChecked|selected|defaultSelected)$/); n[k] = v; },
    scrollBy: (n, px) => { n.scrollTop += px; }, make: tag => doc.createElement(tag), words: t => doc.createTextNode(t), mark: () => doc.createComment(''),
    insert: quiet((p, n, before) => p.insertBefore(n, before.a[0] ?? null)), replace: quiet((n, by) => n.replaceWith(by)), remove: n => n.remove(),
    html: (n, t) => { n.innerHTML = t; }, parse: t => { const x = doc.createElement('template'); x.innerHTML = t; return x.content; }, mentions: (t, letters) => t.toLowerCase().includes(letters),
    act: (n, what) => { if (/^(click|requestSubmit)$/.test(what)) after.push(() => n[what]()); else if (what === 'focusStill') n.focus({ preventScroll: true }); else if (what === 'selectAll') getSelection().selectAllChildren(n); else if (/^(focus|blur|select|reset|close|hidePopover)$/.test(what)) try { n[what](); } catch { } },
    kept: (n, k) => notes.get(n)?.[k] ?? 0, keep: (n, k, v) => { notes.set(n, { ...notes.get(n), [k]: v }); },
    here: () => place(location), address: u => { try { return some(place(new URL(u, location.href))); } catch { return none; } },
    go: quiet((how, u) => { if (how === 'reload') location.reload(); else if (how === 'assign') location.assign(u); else if (how === 'hash') location.hash = u; else if (how === 'push') history.pushState({ live: 1 }, '', u); else history.replaceState({ live: 1 }, '', u || undefined); }),
    hidden: () => doc.hidden, height: () => whole(innerHeight), params: l => new URLSearchParams(pairs(l)).toString(), param: (t, k) => maybe(new URLSearchParams(t).get(k)), escape: encodeURIComponent, unescape: t => { try { return text(decodeURIComponent(t)); } catch { return ''; } },
    ask: r => later((done, id) => { const c = new AbortController(), b = r.body, body = b.$ === 'Nothing' ? undefined : b.$ === 'Words' ? b.a[0] : b.$ === 'Params' ? new URLSearchParams(pairs(b.a[0])) : new FormData(b.a[0], b.a[1].a[0]); jobs.set(id, () => c.abort());
      fetch(r.url, { method: r.method, headers: Object.fromEntries(pairs(r.headers)), body, credentials: 'same-origin', signal: c.signal }).then(answer).catch(() => lost).then(answer => done({ answer })); }),
    abort: id => jobs.get(id)?.(),
    later: ms => later((done, id) => { const t = setTimeout(() => done({}), ms); jobs.set(id, () => clearTimeout(t)); }), stop: id => { const j = jobs.get(id); jobs.delete(id); j?.(); }, frame: () => { requestAnimationFrame(() => emit(event('frame'))); },
    copy: t => later((done, id) => { jobs.set(id, () => { }); (async () => navigator.clipboard.writeText(t))().then(() => done({ held: new Set(['ok']) }), () => done({})); }),
    passkeys: () => !!(window.PublicKeyCredential && navigator.credentials), passkey: (kind, o) => later((done, id) => { jobs.set(id, () => { }); passkey(kind, o).then(x => done({ detail: JSON.stringify(x) }), x => done({ key: text(x?.name) })); }),
    follow: u => { const id = ++last, s = new EventSource(u); jobs.set(id, s); s.onmessage = e => emit(event('heard', { id, key: 'message', detail: text(e.lastEventId) })); return id; }, hear: (id, topic) => jobs.get(id).addEventListener(topic, e => emit(event('heard', { id, key: topic, detail: text(e.lastEventId) }))),
    dial: u => { const id = ++last, s = new WebSocket(u); jobs.set(id, s); s.onopen = () => emit(event('opened', { id })); s.onmessage = e => emit(event('told', { id, detail: text(e.data) })); s.onclose = () => { jobs.delete(id); emit(event('closed', { id })); }; return id; }, tell: (id, t) => { const s = jobs.get(id); if (s?.readyState === 1) s.send(t); },
    eye: (n, on) => { eye ??= new IntersectionObserver(es => es.forEach(x => { if (x.isIntersecting) emit(event('seen', { target: some(x.target) })); }), { rootMargin: '1000px 0px' }); on ? eye.observe(n) : eye.unobserve(n); },
    listen: (n, name) => n.addEventListener(name, e => heard('app:' + name, e), true),
    name: e => e.name, id: e => e.id, target: e => e.target, by: e => e.by, key: e => e.key, held: (e, what) => e.held.has(what), detail: e => e.detail, answer: e => e.answer, prevented: e => !!e.e?.defaultPrevented, prevent: e => e.e?.preventDefault(),
  };
  const begin = (first, next) => {
    state = first(); step = next;
    for (const name of ['click', 'reset', 'keydown', 'input', 'change', 'submit']) doc.addEventListener(name, e => heard(name, e));
    doc.addEventListener('visibilitychange', () => { if (!doc.hidden) emit(event('shown')); });
    addEventListener('focus', () => emit(event('back'))); addEventListener('scroll', () => emit(event('scroll')), { passive: true }); addEventListener('popstate', e => heard('popstate', e));
    const start = () => emit(event('begin'));
    if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', start); else start();
    new MutationObserver(() => emit(event('changed'))).observe(doc.documentElement, { childList: true, subtree: true });
  };
  return { page, begin };
})();
