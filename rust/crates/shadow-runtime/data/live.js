(()=>{"use strict";
const Tag = class { constructor($, a) { this.$ = $; this.a = a; } };
const tag = ($, ...a) => new Tag($, a);
const none = tag("None");
const some = x => tag("Some", x);
const listOf = a => a;
const whole = b => { if (b !== BigInt.asIntN(64, b)) throw Error("Int overflow"); const n = Number(b); return Number.isSafeInteger(n) ? n : b; };
const sum = (a, b, fast, slow) => { if (typeof a == "number" && typeof b == "number") { const n = fast(a, b); if (Number.isSafeInteger(n)) return n + 0; } return whole(slow(BigInt(a), BigInt(b))); };
const add = (a, b) => sum(a, b, (x, y) => x + y, (x, y) => x + y);
const sub = (a, b) => sum(a, b, (x, y) => x - y, (x, y) => x - y);
const mul = (a, b) => sum(a, b, (x, y) => x * y, (x, y) => x * y);
const neg = a => sub(0, a);
const equal = (a, b) => {
if (a === b) return true;
if (typeof a != "object" || typeof b != "object" || !a || !b) return false;
const kind = Object.getPrototypeOf(a);
if (kind !== Object.getPrototypeOf(b)) return false;
if (kind === Array.prototype) return a.length === b.length && a.every((x, i) => equal(x, b[i]));
if (kind === Tag.prototype) return a.$ === b.$ && equal(a.a, b.a);
if (kind !== Object.prototype) throw Error("can't compare this");
const keys = Object.keys(a);
return keys.length === Object.keys(b).length && keys.every(k => Object.hasOwn(b, k) && equal(a[k], b[k]));
};
const less = (a, b) => {
if (typeof a != "string" || !/[\ud800-\uffff]/.test(a + b)) return a < b;
const x = [...a], y = [...b], i = x.findIndex((c, k) => c !== y[k]);
return i < 0 ? x.length < y.length : i < y.length && x[i].codePointAt(0) < y[i].codePointAt(0);
};
const atMost = (a, b) => !less(b, a);
const joins = /[^\0-\u02ff\u0370-\u0482\u2010-\u2027\u2030-\u205e\u2070-\u20cf\u2100-\u2bff\u3001-\u3029\u4e00-\u9fff]/;
const letters = { segment: s => (letters.made ??= new Intl.Segmenter("en", { granularity: "grapheme" })).segment(s) };
const Text_chars = s => joins.test(s) ? [...letters.segment(s)].flatMap(x => x.segment === "\r\n" ? ["\r", "\n"] : x.segment) : s.split("");
const cat = (a, b) => joins.test(b) ? (a + b).normalize("NFC") : a + b;
const Text_join = (xs, by) => xs.join(by).normalize("NFC");
const Text_length = s => joins.test(s) ? Text_chars(s).length : s.length;
const Text_substring = (s, from, to) => { from = Math.max(0, Number(from)); to = Math.max(from, Number(to)); return joins.test(s) ? Text_chars(s).slice(from, to).join("") : s.slice(from, to); };
const Text_split = (s, by) => {
if (!joins.test(s + by)) return s.split(by);
const x = Text_chars(s), y = Text_chars(by), out = [];
if (!y.length) return x;
let from = 0;
for (let i = 0; i + y.length <= x.length;) if (y.every((c, k) => c === x[i + k])) { out.push(x.slice(from, i).join("")); from = i += y.length; } else i++;
out.push(x.slice(from).join(""));
return out;
};
const Text_contains = (s, part) => s.includes(part) && (!part || !joins.test(s + part) || Text_split(s, part).length > 1);
const Text_startsWith = (s, part) => s.startsWith(part) && (!part || !joins.test(s + part) || Text_split(s, part)[0] === "");
const Text_trim = s => { if (!joins.test(s)) return s.trim(); const x = Text_chars(s), ink = c => c.trim(); return x.slice(x.findIndex(ink), x.findLastIndex(ink) + 1).join(""); };
const Text_lower = s => s.toLowerCase().normalize("NFC");
const Text_upper = s => s.toUpperCase().normalize("NFC");
const Text_toInt = s => { s = Text_trim(s); if (!/^-?\d+$/.test(s)) return none; const b = BigInt(s); return b === BigInt.asIntN(64, b) ? some(whole(b)) : none; };
const List_append = (xs, x) => [...xs, x];
const List_concat = (xs, ys) => xs.concat(ys);
const List_contains = (xs, x) => xs.some(y => equal(x, y));
const List_filter = (xs, keep) => xs.filter(x => keep(x));
const List_fold = (xs, from, f) => xs.reduce((a, x) => f(a, x), from);
const List_get = (xs, i) => i >= 0 && i < xs.length ? some(xs[i]) : none;
const List_length = xs => xs.length;
const List_map = (xs, f) => xs.map(x => f(x));
const List_range = (from, to) => { const out = []; for (let i = from; i < to; i++) out.push(i); return out; };
const Option_andThen = (o, f) => o === none ? o : f(o.a[0]);
const Option_isSome = o => o !== none;
const Option_map = (o, f) => o === none ? o : some(f(o.a[0]));
const Option_withDefault = (o, other) => o === none ? other : o.a[0];
const isObject = j => typeof j == "object" && j !== null && !Array.isArray(j);
const Json_parse = t => { try { return some(JSON.parse(t)); } catch { return none; } };
const Json_encode = j => JSON.stringify(j);
const Json_get = (j, key) => isObject(j) && Object.hasOwn(j, key) ? some(j[key]) : none;
const Json_at = (j, i) => Array.isArray(j) ? List_get(j, i) : none;
const Json_keys = j => isObject(j) ? Object.keys(j) : [];
const Json_list = j => Array.isArray(j) ? some(j) : none;
const Json_text = j => typeof j == "string" ? some(j) : none;
const Json_int = j => Number.isSafeInteger(j) ? some(j) : none;
const Json_bool = j => typeof j == "boolean" ? some(j) : none;
const Json_isNull = j => j === null;
const Json_object = (keys, values) => Object.fromEntries(keys.map((k, i) => [k, values[i]]));
const Json_from = x => {
if (x === undefined || x === none) return null;
if (Array.isArray(x)) return x.map(Json_from);
if (typeof x != "object" || x === null) return x;
if (x instanceof Tag) { if (x.$ === "Some") return Json_from(x.a[0]); throw Error("not JSON"); }
return Object.fromEntries(Object.entries(x).map(([k, y]) => [k, Json_from(y)]));
};
const { page, begin } = (() => {
const maybe = x => x == null ? none : some(x), text = t => { t = String(t ?? ''); return joins.test(t) ? t.toWellFormed().normalize('NFC') : t; }, whole = x => Math.round(Number(x) || 0);
const doc = document, notes = new WeakMap(), jobs = new Map(), queue = [], after = [];
let state, step, busy = false, last = 0, eye;
const emit = e => { queue.push(e); if (busy) return; busy = true;
try { while (queue.length || after.length) if (queue.length) { const x = queue.shift(); try { state = step(state, x); } catch (y) { console.error(y); } } else { busy = false; after.shift()(); busy = true; } } finally { busy = false; } };
const event = (name, more) => ({ name, id: 0, target: none, by: none, key: '', detail: '', held: new Set(), ...more });
const heard = (name, e) => emit(event(name, { e, target: maybe(e.target?.nodeType ? e.target.nodeType === 1 ? e.target : e.target.parentElement : null), by: maybe(e.submitter), key: text(e.key),
held: new Set([e.ctrlKey && 'ctrl', e.metaKey && 'meta', e.shiftKey && 'shift', e.altKey && 'alt', e.isComposing && 'composing', !e.button && 'main', e.state?.live && 'live']) }));
const later = start => { const id = ++last; start(more => { if (jobs.delete(id)) emit(event('done', { id, ...more })); }, id); return id; };
const answer = async (r, a) => ({ arrived: true, ok: r.ok, status: text(r.status + ' ' + r.statusText), moved: !!r.redirected, url: text(r.url), kind: text(r.headers.get('content-type')), live: text(r.headers.get('x-live')), text: text(await r.text()) });
const lost = { arrived: false, ok: false, status: '', moved: false, url: '', kind: '', live: '', text: '' };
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
const page = {
find: (n, q) => list((n.a[0] ?? doc).querySelectorAll(q)), closest: (n, q) => maybe(n.closest?.(q)), byId: id => maybe(doc.getElementById(id)),
near: (n, k) => maybe(at(n, k, /^(parentElement|firstChild|firstElementChild|nextSibling|nextElementSibling|previousElementSibling|content|form)$/)), all: (n, k) => list(at(n, k, /^(children|childNodes|elements|options)$/) ?? []),
active: () => maybe(doc.activeElement), same: (a, b) => a === b, holds: (a, b) => a.contains(b),
attr: (n, k) => { const v = n.getAttribute?.(k); return v == null ? none : some(text(v)); }, attrs: n => list([...n.attributes].map(x => ({ name: x.name, value: text(x.value) }))),
text: (n, k) => text(at(n, k, /^(nodeName|textContent|data|value|defaultValue|type|name|href|target|action|formAction|enctype)$/)), flag: (n, k) => !!at(n, k, /^(isConnected|isContentEditable|attributes|checked|defaultChecked|selected|defaultSelected)$/),
number: (n, k) => whole(at(n, k, /^(scroll|client)Height$/)), box: n => { const b = n.getBoundingClientRect(); return { top: whole(b.top), bottom: whole(b.bottom) }; }, style: (n, k) => text(getComputedStyle(n)[k]),
fields: (f, by) => list(entries(f, by).filter(x => typeof x[1] === 'string').map(field)), files: (f, by) => list(entries(f, by).map(([k, v]) => field([k, typeof v === 'string' ? v : v.name]))),
set: (n, k, v) => n.setAttribute(k, v), unset: (n, k) => n.removeAttribute(k), setText: (n, k, v) => { at(n, k, /^(textContent|data|value|defaultValue)$/); n[k] = v; }, setFlag: (n, k, v) => { at(n, k, /^(hidden|disabled|checked|defaultChecked|selected|defaultSelected)$/); n[k] = v; },
scrollBy: (n, px) => { n.scrollTop += px; }, make: tag => doc.createElement(tag), words: t => doc.createTextNode(t), mark: () => doc.createComment(''),
insert: (p, n, before) => { p.insertBefore(n, before.a[0] ?? null); }, replace: (n, by) => n.replaceWith(by), remove: n => n.remove(),
html: (n, t) => { n.innerHTML = t; }, parse: t => { const x = doc.createElement('template'); x.innerHTML = t; return x.content; },
act: (n, what) => { if (/^(click|requestSubmit)$/.test(what)) after.push(() => n[what]()); else if (what === 'focusStill') n.focus({ preventScroll: true }); else if (what === 'selectAll') getSelection().selectAllChildren(n); else if (/^(focus|blur|select|reset|close|hidePopover)$/.test(what)) try { n[what](); } catch { } },
kept: (n, k) => notes.get(n)?.[k] ?? 0, keep: (n, k, v) => { notes.set(n, { ...notes.get(n), [k]: v }); },
here: () => place(location), address: u => { try { return some(place(new URL(u, location.href))); } catch { return none; } },
go: (how, u) => { if (how === 'reload') location.reload(); else if (how === 'assign') location.assign(u); else if (how === 'hash') location.hash = u; else if (how === 'push') history.pushState({ live: 1 }, '', u); else history.replaceState({ live: 1 }, '', u || undefined); },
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
{const {text:E,attr:J,near:K,act:M,flag:R,held:S,insert:T,same:U,find:Y,all:Ac,set:Ad,setFlag:Ae,setText:Af,byId:Ai,keep:Aj,kept:Ak,prevent:Aq,go:A0,remove:A1,unset:A2,key:Ba,closest:Bj,here:Bk,replace:Bl,fields:B0,active:Co,box:Cp,detail:Cq,eye:Cr,holds:Cs,later:Ct,tell:Cu,answer:D2,ask:D3,attrs:D4,by:D5,height:D6,html:D7,make:D8,number:D9,parse:Ea,prevented:Eb,scrollBy:Ec,abort:Fj,address:Fk,copy:Fl,dial:Fm,escape:Fn,files:Fo,follow:Fp,frame:Fq,hear:Fr,hidden:Fs,id:Ft,listen:Fu,mark:Fv,name:Fw,param:Fx,params:Fy,passkey:Fz,passkeys:F0,stop:F1,style:F2,target:F3,unescape:F4,words:F5}=page,A=none,B=equal,C=listOf,D=some,F=Option_withDefault,I=List_fold,L=Option_andThen,N=List_filter,Q=List_append,V=Json_from,W=List_get,X=List_map,Z=cat,Aa=less,Ag=List_contains,Ah=List_length,Al=Json_get,An=sub,Ao=Text_length,Ar=Option_isSome,As=Text_split,At=tag,A3=Json_at,A4=Json_object,A5=Json_parse,A6=List_concat,Bb=add,Bc=Json_text,Bd=Text_join,Bm=mul,Bn=Json_encode,Bo=Json_int,Bp=Json_list,Bq=List_range,Br=Option_map,B1=Text_contains,B2=Text_substring,B3=Text_toInt,B4=neg,Cv=Json_isNull,Cw=Text_chars,Cx=Text_lower,Cy=Text_startsWith,Cz=Text_trim,Ed=atMost,Ee=Json_bool,Ef=Json_keys,Eg=Text_upper,
Eh=(a,b)=>{Ad(b.root,"live-offline","");return Bz(Am(a,{...b,delay:A9(Bm(b.delay,2),10000)}),b.delay,c=>{const d=P(N(c.apps,d=>U(b.root,d.root)));if(d!=A){const e=d.a[0];return Am(c,{delay:e.delay,root:e.root,seen:e.seen,sent:e.sent,socket:De(),version:e.version});}return c;});},
Ei=(a,b)=>{const c=G(b,"live-events",""),d=(()=>{const d=Bv(G(b,"live-topic",""));if(B(d,C([])))return C(["message"]);return d;})(),e=Di(a.streams,e=>B(e.url,c)),f=e?a:{...a,streams:Q(a.streams,{id:Fp(c),parts:C([]),timer:0,topics:C([]),url:c})};return {apps:f.apps,moved:f.moved,onFocus:f.onFocus,onShow:f.onShow,spying:f.spying,streams:X(f.streams,g=>{if(!B(g.url,c))return g;H(d,h=>{if((h=="message")||Ag(g.topics,h))return;return Fr(g.id,h);});return {...g,parts:Q(g.parts,b),topics:A6(g.topics,d)};}),visiting:f.visiting,waits:f.waits};},
Ej=a=>P(Bi(a,b=>b)),
Ek=(a,b)=>{const c=(()=>{const c=G(b,"live-copy","");if(c=="")return K(b,"previousElementSibling");return Ai(c);})();if(c==A)return a;const d=c.a[0];return Ay(a,Fl(E(d,"textContent")),(e,f)=>{if(S(f,"ok")){Ad(b,"live-copied","");return Bz(e,2000,g=>{A2(b,"live-copied");return g;});}M(d,"selectAll");return e;});},
G=(a,b,c)=>F(J(a,b),c),
El=(a,b)=>{const c=As(a,"{"),d=((Ah(c)==2)&&B(W(c,0),D("")))?C8(F(W(c,1),"")):A;if(d!=A){const e=d.a[0];if(e.second=="")return Ce(b,e.first);return Dc(c,b);}return Dc(c,b);},
B5=(a,b)=>Bh(a.apps,c=>B(c.socket,b)),
Em=()=>({apps:C([]),moved:C([]),onFocus:C([]),onShow:C([]),spying:false,streams:C([]),visiting:0,waits:C([])}),
Au=a=>{const b=Fk(a);if(b!=A){const c=b.a[0];if(B(c.origin,Bk().origin))return D(c);return A;}return A;},
C0=(a,b)=>Db(b)&&Aa(a.seen,Ak(b,"sent")),
B6=a=>{const b=I(a,C([]),(b,c)=>Di(b,d=>B(d.first,c.first))?X(b,d=>B(d.first,c.first)?c:d):Q(b,c));return Bn(A4(X(b,c=>c.first),X(b,c=>c.second)));},
En=(a,b,c)=>{const d=F(A5(c),A4(C([]),C([]))),e=e=>L(Al(d,e),Bo),f={...b,seen:F(e("ack"),b.seen)},g=F(e("v"),f.version),h=F(Ap(d,"t"),"");if(h=="full"){H(Ac(f.root,"childNodes"),A1);H(F(L(Al(d,"c"),Bp),C([])),i=>T(f.root,Be(f,i),A));Bu(f.root,"");return Am(a,{...f,version:g});}if(h=="patch"){const i=F(L(Al(d,"ops"),Bp),C([]));if(B(e("from"),D(f.version))&&I(i,true,(j,k)=>j&&Ex(f,k))){Bu(f.root,"");return Am(a,{...f,version:g});}Cu(f.socket,"{\"t\":\"resync\"}");return Am(a,f);}if(h=="reload"){Az(A);return a;}if(h=="error"){Bu(f.root,F(Ap(d,"text"),""));return Am(a,f);}return Am(a,f);},
Eo=(a,b)=>{const c=Fw(b),d=Ft(b);if(c=="done"){const e=Bh(a.waits,e=>B(e.id,d));if(e!=A){const f=e.a[0],g=f.go;return g({...a,waits:N(a.waits,h=>!B(h.id,d))},b);}return a;}if(c=="frame"){Es();return {...a,spying:false};}if(c=="begin")return Fe(a);if(c=="changed")return C9(a);if(c=="heard")return E0(a,d,Ba(b),Cq(b));if(c=="opened"){const e=B5(a,d);if(e!=A){const f=e.a[0];A2(f.root,"live-offline");Bu(f.root,"");return Am(a,{delay:500,root:f.root,seen:f.seen,sent:f.sent,socket:f.socket,version:f.version});}return a;}if(c=="told"){const e=B5(a,d);if(e!=A){const f=e.a[0];return En(a,f,Cq(b));}return a;}if(c=="closed"){const e=B5(a,d);if(e!=A){const f=e.a[0];return Eh(a,f);}return a;}if(c=="scroll")return Bg(a);if(c=="back")return Er(a);if(c=="shown")return Ff({...a,onShow:C([])},a.onShow);if(c=="popstate"){if(S(b,"live"))Az(A);return a;}const e=F3(b);if(e==A)return a;const f=e.a[0];if(c=="seen")return Et(a,f);if(c=="reset")return Ci(a,f);if(c=="submit"){if(O(f,"live")){Aq(b);return E2(a,f,D5(b));}return a;}if(c=="click")return E5(a,b,f);if(c=="keydown")return Fb(a,b,f);if(c=="input"){const g=K(f,"form");if(g!=A){const h=g.a[0];return Ev(a,h);}return a;}if(c=="change"){const g=K(f,"form");if(g!=A){const h=g.a[0];if(O(h,"live")&&O(h,"live-auto")&&(!Cg(h)))M(h,"requestSubmit");return a;}return a;}const g=P(N(a.apps,g=>Cs(g.root,f)));if(g!=A){const h=g.a[0];return E8(a,h,b,f,Cj(c,"app:"));}return a;},
Ap=(a,b)=>{const c=L(Al(a,b),Bc);if(c.$=="Some"&&c.a[0]=="")return A;return c;},
C1=a=>{const b=D8("p");Ad(b,"class","live-error");Ad(b,a,"");Ad(b,"role","alert");return b;},
C2=(a,b)=>({body:At("Words",b),headers:C([{name:"content-type",value:"application/json"}]),method:"POST",url:a}),
C3=(a,b)=>P(N(a.moved,c=>U(c.form,b))),
Ep=(a,b,c)=>{const d=Au(E(b,"action"));if(d==A)return a;const e=d.a[0],f=Bb(Ak(b,"asked"),1);Aj(b,"asked",f);return A7(a,By(Dw(e,N(B0(b,A),g=>g.value!=""))),(g,h)=>{if(h.ok&&B(Ak(b,"asked"),f))D7(c,h.text);return g;});},
B7=(a,b)=>{const c=N(X(Ac(a,"children"),c=>Av(G(c,"id",""),c)),c=>c.first!=""),d=N(X(Ac(b,"children"),d=>G(d,"id","")),d=>d!=""),e=I(Ac(b,"childNodes"),K(a,"firstChild"),(e,f)=>{const g=G(f,"id",""),h=(g!="")&&Fc(e,g),i=h?e:Dr(e,d),j=((g=="")||h)?i:Ez(c,g);if(j!=A){const k=j.a[0];if(Dj(k,f)){const l=(()=>{if(i!=A){const l=i.a[0];if(U(l,k))return K(l,"nextSibling");T(a,k,i);return i;}T(a,k,A);return A;})();B8(k,f);return l;}T(a,f,i);return i;}T(a,f,i);return i;});return Dt(e);},
B8=(a,b)=>{if(!R(a,"attributes")){if(!B(E(a,"data"),E(b,"data")))return Af(a,"data",E(b,"data"));return;}const c=Ag(C(["INPUT","TEXTAREA","OPTION"]),E(a,"nodeName")),d=c&&Db(a)&&Cl(a),e=c?Dp(a):{on:false,picked:false,value:""};H(D4(a),f=>{if((f.name=="open")||O(b,f.name))return;return A2(a,f.name);});H(D4(b),f=>{if((f.name=="open")||B(J(a,f.name),D(f.value)))return;return Ad(a,f.name,f.value);});B7(a,b);if(c){const f=Dp(a);if((!B(f.value,e.value))&&(!d))Af(a,"value",f.value);if(!B(f.on,e.on))Ae(a,"checked",f.on);if(!B(f.picked,e.picked))return Ae(a,"selected",f.picked);return;}return;},
C4=a=>{const b=Dn(a);if(b==A)return;const c=b.a[0],d=Cp(a),e=Cp(c),f=A9(e.bottom,D6());if(Aa(d.top,Bb(e.top,40)))return Ec(c,An(An(d.top,e.top),40));if(Aa(An(f,40),d.bottom))return Ec(c,Bb(An(d.bottom,f),40));return;},
Eq=(a,b)=>{const c=Ai(F4(Cj(G(b,"href",""),"#")));if(c==A)return a;const d=c.a[0];if(Fh(a.last,d))return a;return {last:D(d),on:Aa(Bm(Cp(d).top,4),D6())?D(b):a.on};},
C5=(a,b,c,d)=>{if(U(b,a))return A;const e=Bh(Bv(G(b,"live-on","")),e=>Cy(e,Z(c,":"))),f=L(e,f=>B3(Cj(f,Z(c,":"))));if(f!=A){const g=f.a[0];return D(Av(b,g));}if(d)return A;const g=K(b,"parentElement");if(g!=A){const h=g.a[0];return C5(a,h,c,d);}return A;},
Er=a=>{const b=b=>{const c=Co();if(c!=A){const d=c.a[0];return Cl(d)&&Cs(b,d);}return false;},c=Ca(a,N(Aw("[live-src][live-when=back]"),c=>!b(c)));return I(c.onFocus,{apps:c.apps,moved:c.moved,onFocus:C([]),onShow:c.onShow,spying:c.spying,streams:c.streams,visiting:c.visiting,waits:c.waits},(d,e)=>{const f=e.go;return f(d);});},
C6=(a,b,c)=>{if(!R(b,"isConnected"))return c(a,true);Ad(b,"aria-busy","true");return A7(a,By(G(b,"live-src","")),(d,e)=>{if(e.ok)D7(b,e.text);A2(b,"aria-busy");return c(Bg(d),e.arrived);});},
B9=a=>Ah(a)==0,
Ca=(a,b)=>I(b,a,(c,d)=>C6(c,d,(e,f)=>e)),
Es=()=>{const a=P(Aw("[live-spy]"));if(a==A)return;const b=a.a[0],c=I(Y(D(b),"a[href^=\"#\"]"),{last:A,on:A},Eq).on,d=P(Y(D(b),"[aria-current=location]")),e=(()=>{if(d!=A){const e=d.a[0];if(c!=A){const f=c.a[0];return U(e,f);}return false;}return !Ar(c);})();if(e)return;if(d!=A){const f=d.a[0];A2(f,"aria-current");}if(c!=A){const f=c.a[0];Ad(f,"aria-current","location");return C4(f);}return;},
Am=(a,b)=>({...a,apps:X(a.apps,c=>U(b.root,c.root)?b:c)}),
Et=(a,b)=>{Cr(b,false);return C6(a,b,(c,d)=>d?c:Bz(c,3000,e=>{if(R(b,"isConnected"))Cr(b,true);return e;}));},
A7=(a,b,c)=>Ay(a,D3(b),(d,e)=>c(d,D2(e))),
Eu=(a,b)=>I(Bq(0,A9(Ah(a),Ah(b))),C([]),(c,d)=>{const e=W(a,d);if(e!=A){const f=e.a[0],g=W(b,d);if(g!=A){const h=g.a[0];return Q(c,{first:f,second:h});}return c;}return c;}),
Ev=(a,b)=>{const c=(()=>{const c=C7(b);if(c!=A){const d=c.a[0];return Cn(a,b,"asks",120,e=>Ep(e,b,d));}return a;})();if(Cg(b)&&O(b,"live-auto"))return Cn(c,b,"asks",150,d=>R(b,"isConnected")?Dl(d,b,A,"replace"):d);return c;},
Ew=(a,b,c,d)=>{const e=b.form;if(!F0())return Ab(a,b,"this browser has no passkeys");const f=A6(Dz(e),Dq(N(b.fields,f=>f.value!="")));return Dx(a,b,Ag(C(["signup","create","register"]),c)?"create":"get",d,f,(g,h)=>{const i=(()=>{const i=J(e,"live-finish");if(i!=A&&i.a[0]=="")return Dg(b.action);if(i!=A){const j=i.a[0];return j;}return Dg(b.action);})();return A7(g,C2(i,h),(j,k)=>{if(!k.arrived)return Ab(j,b,Ck());if(!k.ok)return Ab(j,b,Bx(k));const l=J(e,"live-next");if(l==A)return Bs(j,b,k.text,Cf(b));const m=l.a[0],n=Au(m);if(n==A)return Ab(j,b,"live-next is not on this site");const o=n.a[0];return Ds(j,b,o.href,f,k.text);});});},
C7=a=>{const b=J(a,"live-into");if(b!=A&&b.a[0]=="")return A;if(b!=A){const c=b.a[0];return Ai(c);}return A;},
Bs=(a,b,c,d)=>{const e=b.form,f=F(A5(c),A4(C([]),C([]))),g=L(d,Ai);if(g!=A){const h=g.a[0];H(Y(D(h),"[live-value]"),i=>Af(i,"textContent",Ce(f,G(i,"live-value",""))));Ae(h,"hidden",false);}const h=(()=>{const h=b.by;if(h!=A){const i=h.a[0];if(O(i,"live-refresh")||O(i,"live-done")||O(i,"live-then"))return i;return e;}return e;})(),i=J(h,"live-refresh");if(i!=A){const j=i.a[0];if(b.auto)Dh(e);else M(e,"reset");Do(e);const k=N(Bi(Bv(j),Ai),k=>O(k,"live-src"));return A8(Ca(a,k),b,true);}{const j=J(h,"live-done");if(j!=A){const k=j.a[0];Az(Au(k));}else {{const k=J(h,"live-then");if(k!=A&&k.a[0]==""){if(Ar(g))M(e,"reset");else Az(A);}else if(k==A){if(Ar(g))M(e,"reset");else Az(A);}else {const l=k.a[0];Az(Au(El(l,f)));}}}}return A8(a,b,true);},
Cb=(a,b)=>N(Aw(a),c=>{if(Ak(c,b)==0){Aj(c,b,1);return true;}return false;}),
C8=a=>{const b=As(a,"}"),c=F(P(b),""),d="abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";if((Ah(b)<2)||(c=="")||(!E4(Cw(c),e=>B1(d,e))))return A;return D(Av(c,Bd(Bf(b,1),"}")));},
O=(a,b)=>Ar(J(a,b)),
C9=a=>{const b=I(Cb("[live-src][live-events]","events"),a,Ei);H(Cb("[live-src][live-when=seen]","seen"),c=>Cr(c,true));const c=I(Aw("[live-src][live-when^=\"every \"]"),b,(c,d)=>{const e=D0(d);if((e==0)||(Ak(d,"every")==1))return c;Aj(d,"every",1);return Cc(c,d,e);});return Bg(c);},
Ex=(a,b)=>{const c=E1(a.root,F(A3(b,1),b));if(c==A)return false;const d=c.a[0],e=R(d,"attributes"),f=U(d,a.root),g=Ax(b,0);if(g=="t"){if(e)return false;const h=Ax(b,2);Af(d,"data",h);{const i=K(d,"parentElement");if(i!=A){const j=i.a[0];if((E(j,"nodeName")=="TEXTAREA")&&(!C0(a,j)))Af(j,"value",h);}}return true;}if(g=="r"){if(f)return false;Bl(d,Be(a,F(A3(b,2),b)));return true;}if(g=="a"){if((!e)||f)return false;{const h=L(A3(b,3),Bc);if(h!=A){const i=h.a[0];Ad(d,Ax(b,2),i);}else {A2(d,Ax(b,2));}}Dy(a,d);return true;}if(g=="p"){H(Bt(b,2),h=>T(d,Be(a,h),A));return true;}if(g=="x"){H(Bf(Ac(d,"childNodes"),F(L(A3(b,2),Bo),0)),A1);return true;}if(g=="k"){const h=Ac(d,"childNodes"),i=Bi(Bt(b,2),i=>{const j=Bo(i);if(j!=A){const k=j.a[0];return W(h,k);}return D(Be(a,i));});H(h,A1);H(i,j=>T(d,j,A));return true;}return false;},
Cc=(a,b,c)=>Bz(a,Bm(c,1000),d=>Cd(d,b,c)),
Cd=(a,b,c)=>{const d=R(b,"isConnected")?D0(b):0,e={go:e=>Cd(e,b,c)};if(d==0){Aj(b,"every",0);return a;}if(Fs())return {...a,onShow:Q(a.onShow,e)};return A7(a,By(G(b,"live-src","")),(f,g)=>{if(g.ok&&(!g.moved)){B7(b,Ea(g.text));const h=Bg(f);if(g.live=="last")return {apps:h.apps,moved:h.moved,onFocus:Q(h.onFocus,{go:i=>Cd(i,b,d)}),onShow:h.onShow,spying:h.spying,streams:h.streams,visiting:h.visiting,waits:h.waits};return Cc(h,b,d);}return Cc(f,b,Bw(d,A9(Bm(c,2),60)));});},
Bt=(a,b)=>F(L(A3(a,b),Bp),C([])),
Ey=(a,b)=>I(Bq(0,A9(b,Ah(a))),C([]),(c,d)=>F(Br(W(a,d),e=>Q(c,e)),c)),
Da=(a,b,c,d)=>{Fj(a.visiting);Ad(b,"aria-busy","true");const e=D3(By(c));return Ay({...a,visiting:e},e,(f,g)=>{const h=D2(g),i=B(f.visiting,e),j=(i&&h.arrived)?Dk(h.text):C([]),k=(!i)?f:B9(j)?(()=>{A0("assign",c);return f;})():(()=>{if((G(b,"live-address","")!="off")&&(!B(c,Bk().href))){A0("stay","");A0(d,c);}return Du(f,j);})();A2(b,"aria-busy");return k;});},
Bu=(a,b)=>{const c=(()=>{const c=K(a,"previousElementSibling");if(c!=A){const d=c.a[0];if(O(d,"live-note"))return D(d);return A;}return A;})();if(c!=A){const d=c.a[0];Af(d,"textContent",b);return Ae(d,"hidden",b=="");}if(b=="")return;const d=C1("live-note");{const e=K(a,"parentElement");if(e!=A){const f=e.a[0];T(f,d,D(a));}}return Af(d,"textContent",b);},
Ez=(a,b)=>I(a,A,(c,d)=>B(d.first,b)?D(d.second):c),
Db=a=>{const b=Co();if(b!=A){const c=b.a[0];return U(c,a);}return false;},
Be=(a,b)=>{const c=Bc(b);if(c!=A){const d=c.a[0];return F5(d);}const d=D8(Ax(b,0));H(Bt(b,1),e=>Ad(d,Ax(e,0),Ax(e,1)));H(Bt(b,2),e=>T(d,Be(a,e),A));Dy(a,d);return d;},
Dc=(a,b)=>Z(F(P(a),""),Bd(X(Bf(a,1),c=>{const d=C8(c);if(d!=A){const e=d.a[0];return Z(Fn(Ce(b,e.first)),e.second);}return Z("{",c);}),"")),
Av=(a,b)=>({first:a,second:b}),
Dd=(a,b)=>{if(b!=A){const c=b.a[0];if(O(c,"formaction"))return E(c,"formAction");return E(a,"action");}return E(a,"action");},
Ce=(a,b)=>{const c=Al(a,b);if(c==A)return "";const d=c.a[0];if(Cv(d))return "";const e=Bc(d);if(e!=A){const f=e.a[0];return f;}return Bn(d);},
De=()=>{const a=Bk();return Fm(Z(Z(Fd(a.origin,"http","ws"),a.path),a.search));},
E0=(a,b,c,d)=>{const e=F(P(As(d,"@")),""),f=Bh(a.streams,f=>B(f.id,b));if(f==A)return a;const g=f.a[0];if((c=="message")&&(!Ag(g.topics,"message"))&&(!Ag(g.topics,e)))return a;const h=Cm(a,g.timer),i=Ct(100),j={apps:h.apps,moved:h.moved,onFocus:h.onFocus,onShow:h.onShow,spying:h.spying,streams:X(h.streams,j=>B(j.id,b)?{...j,timer:i}:j),visiting:h.visiting,waits:h.waits};return Ay(j,i,(k,l)=>Ca(k,F(Br(Bh(k.streams,m=>B(m.id,b)),m=>m.parts),C([]))));},
Ab=(a,b,c)=>{Ch(b.form,c);return A8(a,b,false);},
Df=a=>H(Ac(a,"children"),b=>{const c=J(b,"id");if(c!=A&&c.a[0]=="")return;if(c==A)return;const d=c.a[0],e=Ai(d);if(e!=A){const f=e.a[0];B8(f,b);return A1(b);}return;}),
Dg=a=>{const b=As(a,"?"),c=F(P(b),"");if(D1(c,"/begin"))return Bd(A6(C([Z(B2(c,0,An(Ao(c),5)),"finish")]),Bf(b,1)),"?");return a;},
E1=(a,b)=>I(F(Bp(b),C([])),D(a),(c,d)=>L(c,e=>W(Ac(e,"childNodes"),F(Bo(d),B4(1))))),
Bv=a=>N(As(a," "),b=>b!=""),
Bw=(a,b)=>Aa(b,a)?a:b,
Dh=a=>H(Ac(a,"elements"),b=>{const c=E(b,"type");if((c=="checkbox")||(c=="radio"))return Ae(b,"defaultChecked",R(b,"checked"));if(E(b,"nodeName")=="SELECT")return H(Ac(b,"options"),d=>Ae(d,"defaultSelected",R(d,"selected")));if(Ag(C(["INPUT","TEXTAREA","OUTPUT"]),E(b,"nodeName")))return Af(b,"defaultValue",E(b,"value"));return;}),
E2=(a,b,c)=>{const d=O(b,"live-auto");if(Cg(b))return Dl(Cm(a,Ak(b,"asks")),b,c,"push");if(Ak(b,"busy")==1){Aj(b,"again",d?1:0);return a;}Aj(b,"busy",1);const e=e=>{const f=L(c,f=>J(f,e));if(f!=A){const g=f.a[0];return D(g);}return J(b,e);},f=Eg((()=>{const f=L(c,f=>J(f,"formmethod"));if(f!=A&&f.a[0]=="")return G(b,"method","post");if(f!=A){const g=f.a[0];return g;}return G(b,"method","post");})()),g=(()=>{const g=G(b,"live","");if(g=="")return "json";return g;})(),h=B0(b,c),i=i=>C([{name:"content-type",value:i}]),j=(j,k)=>({body:k,headers:j,method:f,url:Dd(b,c)}),k=(()=>{if(g=="multipart")return j(C([]),At("Files",b,c));if(g=="text")return j(i("text/plain; charset=utf-8"),At("Words",(()=>{const k=P(h);if(k!=A){const l=k.a[0];return l.value;}return "";})()));if(g=="parts"){const k=(()=>{const k=L(c,k=>J(k,"formenctype"));if(k!=A&&k.a[0]=="")return E(b,"enctype");if(k!=A){const l=k.a[0];return l;}return E(b,"enctype");})();return j(C([{name:"x-live",value:"1"}]),(k=="multipart/form-data")?At("Files",b,c):At("Params",Fo(b,c)));}return j(i("application/json"),At("Words",B6(A6(X(h,k=>Av(k.name,(k.value=="")?V(A):V(k.value))),Dz(b)))));})(),l={action:k.url,auto:d,buttons:Y(D(b),"button,input[type=submit]"),by:c,fields:h,form:b};H(l.buttons,m=>Ae(m,"disabled",true));if(!B9(Y(D(b),"[live-error]")))Ch(b,"");return A7(a,k,(m,n)=>{if(!n.arrived)return Ab(m,l,Ck());if(g=="parts")return Fi(m,l,n);if(!n.ok)return Ab(m,l,Bx(n));const o=J(b,"live-passkey");if(o!=A){const p=o.a[0];return Ew(m,l,p,n.text);}return Bs(m,l,n.text,e("live-show"));});},
Aw=a=>Y(A,a),
Di=(a,b)=>I(a,false,(c,d)=>c||b(d)),
E3=(a,b,c)=>{const d=K(b,"parentElement");if(d==A)return a;const e=d.a[0],f=(()=>{const f=K(e,"nextElementSibling");if(f!=A){const g=f.a[0];return U(g,c);}return false;})(),g=Ci(a,c);if(f)return g;const h=Fv();Bl(c,h);{const i=K(e,"parentElement");if(i!=A){const j=i.a[0];T(j,c,K(e,"nextSibling"));}}const i=E(b,"name");H(Ac(c,"elements"),j=>{if((i!="")&&B(E(j,"name"),i))return Af(j,"value",E(b,"value"));return;});{const j=P(Y(D(c),"textarea,select,input:not([type=hidden])"));if(j!=A){const k=j.a[0];M(k,"focus");}}return {apps:g.apps,moved:Q(g.moved,{by:b,form:c,home:h}),onFocus:g.onFocus,onShow:g.onShow,spying:g.spying,streams:g.streams,visiting:g.visiting,waits:g.waits};},
Dj=(a,b)=>B(E(a,"nodeName"),E(b,"nodeName"))&&B(G(a,"id",""),G(b,"id","")),
E4=(a,b)=>I(a,true,(c,d)=>c&&b(d)),
Dk=a=>B1(Cx(a),"\u003ctemplate")?Y(D(Ea(a)),"template[live-to]"):C([]),
Dl=(a,b,c,d)=>{const e=Au(Dd(b,c));if(e!=A){const f=e.a[0];return Da(a,b,Dw(f,B0(b,c)),d);}return a;},
E5=(a,b,c)=>{const d=(()=>{const d=Bj(c,"[live-copy]");if(d!=A){const e=d.a[0];return Ek(a,e);}return a;})(),e=(()=>{const e=Bj(c,"[live-put]");if(e!=A){const f=e.a[0],g=Ai(G(f,"live-put",""));if(g!=A){const h=g.a[0];Aq(b);return E3(d,f,h);}return d;}return d;})(),f=Bj(c,"a[live=\"parts\"]");if(f==A)return e;const g=f.a[0],h=E(g,"target"),i=(!Eb(b))&&S(b,"main")&&(!(S(b,"ctrl")||S(b,"meta")||S(b,"shift")||S(b,"alt")));if(i&&(!O(g,"download"))&&((h=="")||(h=="_self"))&&Ar(Au(E(g,"href")))){Aq(b);return Da(e,g,E(g,"href"),"push");}return e;},
E6=a=>{if(a=="NotAllowedError")return "the passkey prompt was closed";if(a=="InvalidStateError")return "that passkey is already on this account";return "the passkey did not answer";},
Bx=a=>{const b=L(A5(a.text),b=>Ej(C([L(Al(b,"error"),c=>Ap(c,"message")),Ap(b,"error"),Ap(b,"error_description"),Ap(b,"message")])));if(b!=A){const c=b.a[0];return c;}if(Cz(a.text)=="")return a.status;return Cz(a.text);},
Bf=(a,b)=>I(Bq(Bw(b,0),Ah(a)),C([]),(c,d)=>F(Br(W(a,d),e=>Q(c,e)),c)),
Cf=a=>{const b=L(a.by,b=>J(b,"live-show"));if(b!=A){const c=b.a[0];return D(c);}return J(a.form,"live-show");},
E7=a=>{const b=(()=>{const b=Ba(a);if(b=="ArrowDown")return 1;if(b=="ArrowUp")return B4(1);if(b=="Escape")return 0;return 2;})(),c=Co();if(c!=A){const d=c.a[0];return (b!=2)&&Dv(Aw("form[live-into]"),e=>{const f=C7(e);if(f==A)return false;const g=f.a[0],h=A6(Ey(Y(D(e),"input:not([type=hidden])"),1),Y(D(g),"a[href]")),i=I(Fa(h),B4(1),(i,j)=>((i<0)&&U(j.second,d))?j.first:i);if(i<0)return false;if(b==0)M(d,"blur");else {Aq(a);{const j=W(h,Bw(0,A9(Bb(i,b),An(Ah(h),1))));if(j!=A){const k=j.a[0];M(k,"focus");}}}return true;});}return false;},
Cg=a=>B(J(a,"live"),D("parts"))&&(Cx(G(a,"method","get"))=="get"),
By=a=>({body:At("Nothing"),headers:C([{name:"x-live",value:"1"}]),method:"GET",url:a}),
Ch=(a,b)=>{const c=(()=>{const c=P(Y(D(a),"[live-error]"));if(c!=A){const d=c.a[0];return d;}const d=C1("live-error");T(a,d,K(a,"firstChild"));return d;})();Ae(c,"hidden",b=="");return Af(c,"textContent",b);},
Dm=(a,b)=>((b=="checkbox")||(b=="radio"))?R(a,"checked")?"true":"false":E(a,"value"),
Dn=a=>{const b=K(a,"parentElement");if(b==A)return A;const c=b.a[0];if(E(c,"nodeName")=="BODY")return A;if(Aa(D9(c,"clientHeight"),D9(c,"scrollHeight"))&&Ag(C(["auto","scroll"]),F2(c,"overflowY")))return D(c);return Dn(c);},
Ci=(a,b)=>{const c=C3(a,b);if(c==A)return a;const d=c.a[0];Bl(d.home,b);M(d.by,"focusStill");return {...a,moved:N(a.moved,e=>!U(e.form,b))};},
E8=(a,b,c,d,e)=>{const f=C5(b.root,d,e,Ag(C(["focus","blur","mouseenter","mouseleave"]),e));if(f==A)return a;const g=f.a[0],h=g.first,i=E(h,"nodeName"),j=E(h,"type");if((e=="submit")||((e=="click")&&((i=="A")||(i=="BUTTON"))))Aq(c);const k=(()=>{if(e=="input")return D(V(Dm(h,j)));if(e=="change")return D(V(Dm(h,j)));if(e=="keydown")return D(V(Ba(c)));if(e=="keyup")return D(V(Ba(c)));if(e=="submit")return A5(B6(Dq(B0(h,D5(c)))));return A;})(),l=Bb(b.sent,1),m=C(["t","v","id","n"]),n=C([V("ev"),V(b.version),V(g.second),V(l)]),o=Bn((()=>{if(k!=A){const o=k.a[0];return A4(Q(m,"x"),Q(n,o));}return A4(m,n);})());Aj(h,"sent",l);const p=Am(a,{...b,sent:l}),q=F(L(J(h,"live-debounce"),B3),0);if(q>0)return Cn(p,h,"debounce",q,r=>{H(N(r.apps,s=>U(s.root,b.root)),s=>Cu(s.socket,o));return r;});Cu(b.socket,o);return p;},
Cj=(a,b)=>Cy(a,b)?B2(a,Ao(b),Ao(a)):a,
Ax=(a,b)=>F(L(A3(a,b),Bc),""),
Do=a=>{const b=Bj(a,"dialog[open],[popover]");if(b!=A){const c=b.a[0];return M(c,(E(c,"nodeName")=="DIALOG")?"close":"hidePopover");}return;},
Dp=a=>({value:E(a,"defaultValue"),on:R(a,"defaultChecked"),picked:R(a,"defaultSelected")}),
E9=a=>{const b=Ai(G(a,"live-to",""));if(b==A)return;const c=b.a[0],d=K(a,"content");if(d==A)return;const e=d.a[0],f=G(a,"live-how","");if(f=="remove")return A1(c);if(f=="append"){Df(e);return T(c,e,A);}if(f=="prepend"){Df(e);return T(c,e,K(c,"firstChild"));}if(f=="swap"){const g=K(e,"firstElementChild");if(g!=A){const h=g.a[0];if(Dj(c,h))return B8(c,h);return Bl(c,e);}return Bl(c,e);}return B7(c,e);},
Fa=a=>Eu(Bq(0,Ah(a)),a),
H=(a,b)=>I(a,void 0,(c,d)=>b(d)),
Dq=a=>X(a,b=>Av(b.name,V(b.value))),
Dr=(a,b)=>{if(a!=A){const c=a.a[0],d=G(c,"id","");if((d=="")||Ag(b,d))return a;const e=K(c,"nextSibling");A1(c);return Dr(e,b);}return A;},
Bg=a=>{if(a.spying)return a;Fq();return {...a,spying:true};},
Ck=()=>"could not reach the server",
Bh=(a,b)=>I(a,A,(c,d)=>Ar(c)?c:b(d)?D(d):A),
A8=(a,b,c)=>{H(b.buttons,d=>Ae(d,"disabled",false));Aj(b.form,"busy",0);const d=Ak(b.form,"again")==1;Aj(b.form,"again",0);if(b.auto&&(!c))M(b.form,"reset");else {if(d)M(b.form,"requestSubmit");}return a;},
Ds=(a,b,c,d,e)=>{const f=F(A5(e),A4(C([]),C([]))),g=L(Al(f,"done"),Ee),h=Al(f,"request");if(h!=A){const i=h.a[0];if(B(g,D(true))||Cv(i))return Bs(a,b,e,Cf(b));{const j=Ap(f,"message");if(j!=A){const k=j.a[0];Ch(b.form,k);}}return Dx(a,b,"get",Bn(i),d,(j,k)=>A7(j,C2(c,k),(l,m)=>(!m.arrived)?Ab(l,b,Ck()):(!m.ok)?Ab(l,b,Bx(m)):Ds(l,b,c,d,m.text)));}if(B(g,D(false)))return Ab(a,b,F(Ap(f,"message"),"not finished yet"));return Bs(a,b,e,Cf(b));},
Dt=a=>{if(a!=A){const b=a.a[0],c=K(b,"nextSibling");A1(b);return Dt(c);}return;},
Ay=(a,b,c)=>({...a,waits:Q(a.waits,{go:c,id:b})}),
Cl=a=>R(a,"isContentEditable")||Ag(C(["INPUT","TEXTAREA","SELECT"]),E(a,"nodeName")),
Fb=(a,b,c)=>{const d=Ba(b),e=S(b,"composing"),f=((d=="Escape")&&(!e))?Bj(c,"form"):A,g=(()=>{if(f!=A){const g=f.a[0];if(Ar(C3(a,g))){Aq(b);return Ci(a,g);}return a;}return a;})();if((d=="Enter")&&(S(b,"ctrl")||S(b,"meta"))&&(!e)&&(E(c,"nodeName")=="TEXTAREA")){{const h=K(c,"form");if(h!=A){const i=h.a[0];if(O(i,"live")){Aq(b);M(i,"requestSubmit");}}}}if(!(Eb(b)||S(b,"ctrl")||S(b,"meta")||S(b,"alt")||E7(b)||Cl(c))){{const h=P(N(Aw("[live-key]"),h=>B(J(h,"live-key"),D(d))));if(h==A){}else {const i=h.a[0];Aq(b);const j=E(i,"nodeName");if((j=="A")||(j=="BUTTON"))M(i,"click");else {M(i,"focus");if(j=="INPUT")M(i,"select");}}}}return g;},
Fc=(a,b)=>{if(a!=A){const c=a.a[0];return B(J(c,"id"),D(b));}return false;},
Du=(a,b)=>{const c=P(Bi(b,c=>{const d=K(c,"content");if(d!=A){const e=d.a[0];return P(Y(D(e),"[autofocus]"));}return A;}));H(b,E9);if(c!=A){const d=c.a[0];if(R(d,"isConnected"))M(d,"focus");else {{const e=Ai(G(d,"id",""));if(e!=A){const f=e.a[0];M(f,"focus");}}}}return Bg(a);},
Dv=(a,b)=>I(a,false,(c,d)=>c||b(d)),
Dw=(a,b)=>{const c=Fy(b);return Z(Z(a.origin,a.path),(c=="")?"":Z("?",c));},
Cm=(a,b)=>{F1(b);return {...a,waits:N(a.waits,c=>!B(c.id,b))};},
Fd=(a,b,c)=>(b=="")?a:Bd(As(a,b),c),
A9=(a,b)=>Aa(a,b)?a:b,
Fe=a=>{const b=C9(a),c=I(Cb("[live-app]","app"),b,(c,d)=>{H(Fg(),e=>Fu(d,e));return {...c,apps:Q(c.apps,{delay:500,root:d,seen:0,sent:0,socket:De(),version:0})};});H(Aw("[live-spy] [aria-current=page]"),C4);return c;},
Bi=(a,b)=>I(a,C([]),(c,d)=>{const e=b(d);if(e!=A){const f=e.a[0];return Q(c,f);}return c;}),
Ff=(a,b)=>I(b,a,(c,d)=>{const e=d.go;return e(c);}),
Bz=(a,b,c)=>Ay(a,Ct(b),(d,e)=>c(d)),
Dx=(a,b,c,d,e,f)=>Ay(a,Fz(c,d),(g,h)=>{const i=A5(Cq(h));if(i!=A){const j=i.a[0];return f(g,B6(A6(e,X(Ef(j),k=>Av(k,F(Al(j,k),j))))));}return Ab(g,b,E6(Ba(h)));}),
Az=a=>{if(a==A)return A0("reload","");const b=a.a[0],c=Bk();if((b.hash=="")||(!B(b.path,c.path))||(!B(b.search,c.search)))return A0("assign",b.href);A0("hash",b.hash);return A0("reload","");},
Fg=()=>C(["click","dblclick","focus","blur","mouseenter","mouseleave","input","change","keydown","keyup","submit"]),
Fh=(a,b)=>{if(a!=A){const c=a.a[0];return U(c,b);}return false;},
Cn=(a,b,c,d,e)=>{const f=Cm(a,Ak(b,c)),g=Ct(d);Aj(b,c,g);return Ay(f,g,(h,i)=>e(h));},
Fi=(a,b,c)=>{const d=b.form,e=Dk(c.text);if(B9(e)){if(!c.ok)return Ab(a,b,B1(c.kind,"html")?c.status:Bx(c));Az(c.moved?Au(c.url):A);return A8(a,b,true);}const f=Dv(e,f=>{const g=Ai(G(f,"live-to",""));if(g!=A){const h=g.a[0];return Cs(h,d);}return false;}),g=Du(a,e);if(!c.ok)return A8(g,b,false);if(!(Ak(d,"again")==1)){if(b.auto&&(!f))Dh(d);else M(d,"reset");}Do(d);return A8(g,b,true);},
Dy=(a,b)=>{if(C0(a,b))return;const c=E(b,"nodeName"),d=E(b,"type");if(((c=="INPUT")||(c=="TEXTAREA"))&&(d!="checkbox")&&(d!="radio")){{const e=J(b,"value");if(e!=A){const f=e.a[0];Af(b,"value",f);}}}if(c=="INPUT")Ae(b,"checked",O(b,"checked"));if(c=="OPTION")return Ae(b,"selected",O(b,"selected"));return;},
Dz=a=>{const b=Bk().hash;return Bi(Bv(G(a,"live-hash","")),c=>Br(Fx(b,c),d=>Av(c,V(d))));},
D0=a=>{const b=As(G(a,"live-when","")," ");if((Ah(b)==2)&&B(W(b,0),D("every"))){const c=F(W(b,1),"");if(D1(c,"s"))return Bw(0,F(B3(B2(c,0,An(Ao(c),1))),0));return 0;}return 0;},
P=a=>W(a,0),
D1=(a,b)=>Ed(Ao(b),Ao(a))&&B(Bd(Bf(Cw(a),An(Ao(a),Ao(b))),""),b);
begin(Em,Eo)}
})()
