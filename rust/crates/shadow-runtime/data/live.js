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
const more = (a, b) => less(b, a);
const atMost = (a, b) => !less(b, a);
const joins = /[^\0-\u02ff\u0370-\u0373\u0375-\u037d\u037f-\u0386\u0388-\u0482\u2010-\u2027\u2030-\u205e\u2070-\u20cf\u2100-\u2125\u2127-\u2129\u212c-\u2328\u232b-\u2adb\u2add-\u2bff\u3001-\u3029\u4e00-\u9fff]/;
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
{const {text:E,attr:J,near:K,act:M,flag:S,held:T,insert:U,same:V,find:Z,all:Ab,set:Ac,setFlag:Ad,setText:Ae,byId:Ah,keep:Ai,kept:Aj,prevent:Ap,go:Az,remove:A0,unset:A1,key:Ba,closest:Bk,here:Bl,replace:Bm,fields:B2,active:Cp,box:Cq,detail:Cr,eye:Cs,holds:Ct,later:Cu,tell:Cv,answer:D2,ask:D3,attrs:D4,by:D5,height:D6,html:D7,make:D8,number:D9,parse:Ea,prevented:Eb,scrollBy:Ec,abort:Fk,address:Fl,copy:Fm,dial:Fn,escape:Fo,files:Fp,follow:Fq,frame:Fr,hear:Fs,hidden:Ft,id:Fu,listen:Fv,mark:Fw,mentions:Fx,name:Fy,param:Fz,params:F0,passkey:F1,passkeys:F2,stop:F3,style:F4,target:F5,unescape:F6,words:F7}=page,A=none,B=equal,C=listOf,D=some,F=Option_withDefault,H=List_fold,L=Option_andThen,N=List_filter,Q=List_append,R=cat,W=Json_from,X=List_get,Y=List_map,Af=List_contains,Ag=List_length,Ak=Json_get,Am=sub,An=Text_length,Aq=Option_isSome,Ar=Text_split,As=tag,A2=less,A3=Json_at,A4=Json_object,A5=Json_parse,A6=List_concat,Bb=add,Bc=more,Bd=Json_text,Be=Text_join,Bn=mul,Bo=Json_encode,Bp=Json_int,Bq=Json_list,Br=List_range,Bs=Option_map,B3=Text_startsWith,B4=Text_substring,B5=Text_toInt,B6=neg,Cw=Json_isNull,Cx=Text_chars,Cy=Text_contains,Cz=Text_trim,Ed=atMost,Ee=Json_bool,Ef=Json_keys,Eg=Text_lower,Eh=Text_upper,
Ei=(a,b)=>{const c=G(b,"live-events",""),d=(()=>{const d=B1(G(b,"live-topic",""));if(B(d,C([])))return C(["message"]);return d;})(),e=Dk(a.streams,e=>B(e.url,c)),f=e?a:{...a,streams:Q(a.streams,{id:Fq(c),parts:C([]),timer:0,topics:C([]),url:c})};return {apps:f.apps,moved:f.moved,onFocus:f.onFocus,onShow:f.onShow,spying:f.spying,streams:Y(f.streams,g=>{if(!B(g.url,c))return g;I(d,h=>{if((h=="message")||Af(g.topics,h))return;return Fs(g.id,h);});return {...g,parts:Q(g.parts,b),topics:A6(g.topics,d)};}),visiting:f.visiting,waits:f.waits};},
C0=a=>{const b=Ar(G(a,"live-when","")," ");if((Ag(b)==2)&&B(X(b,0),D("every"))){const c=F(X(b,1),"");if(D1(c,"s"))return Bw(0,F(B5(B4(c,0,Am(An(c),1))),0));return 0;}return 0;},
Ej=a=>P(Bj(a,b=>b)),
C1=(a,b,c,d)=>{const e=Au(De(b,c));if(e!=A){const f=e.a[0];return C7(a,b,Dp(f,B2(b,c)),d);}return a;},
Bt=a=>{const b=L(A5(a.text),b=>Ej(C([L(Ak(b,"error"),c=>Ao(c,"message")),Ao(b,"error"),Ao(b,"error_description"),Ao(b,"message")])));if(b!=A){const c=b.a[0];return c;}if(Cz(a.text)=="")return a.status;return Cz(a.text);},
B7=a=>S(a,"isContentEditable")||Af(C(["INPUT","TEXTAREA","SELECT"]),E(a,"nodeName")),
B8=a=>{const b=H(a,C([]),(b,c)=>Dk(b,d=>B(d.first,c.first))?Y(b,d=>B(d.first,c.first)?c:d):Q(b,c));return Bo(A4(Y(b,c=>c.first),Y(b,c=>c.second)));},
B9=(a,b)=>Bi(a.apps,c=>B(c.socket,b)),
Ao=(a,b)=>{const c=L(Ak(a,b),Bd);if(c.$=="Some"&&c.a[0]=="")return A;return c;},
Ek=a=>{const b=(()=>{const b=Ba(a);if(b=="ArrowDown")return 1;if(b=="ArrowUp")return B6(1);if(b=="Escape")return 0;return 2;})(),c=Cp();if(c!=A){const d=c.a[0];return (b!=2)&&Dq(Av("form[live-into]"),e=>{const f=C5(e);if(f==A)return false;const g=f.a[0],h=A6(Eq(Z(D(e),"input:not([type=hidden])"),1),Z(D(g),"a[href]")),i=H(E9(h),B6(1),(i,j)=>((i<0)&&V(j.second,d))?j.first:i);if(i<0)return false;if(b==0)M(d,"blur");else {Ap(a);{const j=X(h,Bw(0,A9(Bb(i,b),Am(Ag(h),1))));if(j!=A){const k=j.a[0];M(k,"focus");}}}return true;});}return false;},
C2=(a,b)=>({body:As("Words",b),headers:C([{name:"content-type",value:"application/json"}]),method:"POST",url:a}),
C3=a=>({value:E(a,"defaultValue"),on:S(a,"defaultChecked"),picked:S(a,"defaultSelected")}),
C4=(a,b)=>{if(Dz(a,b))return;const c=E(b,"nodeName"),d=E(b,"type");if(((c=="INPUT")||(c=="TEXTAREA"))&&(d!="checkbox")&&(d!="radio")){{const e=J(b,"value");if(e!=A){const f=e.a[0];Ae(b,"value",f);}}}if(c=="INPUT")Ad(b,"checked",O(b,"checked"));if(c=="OPTION")return Ad(b,"selected",O(b,"selected"));return;},
Aa=(a,b,c)=>{Cl(b.form,c);return A8(a,b,false);},
C5=a=>{const b=J(a,"live-into");if(b!=A&&b.a[0]=="")return A;if(b!=A){const c=b.a[0];return Ah(c);}return A;},
C6=a=>{const b=D8("p");Ac(b,"class","live-error");Ac(b,a,"");Ac(b,"role","alert");return b;},
El=(a,b)=>H(b,a,(c,d)=>{const e=d.go;return e(c);}),
Bu=(a,b,c)=>Ay(a,Cu(b),(d,e)=>c(d)),
Em=()=>({apps:C([]),moved:C([]),onFocus:C([]),onShow:C([]),spying:false,streams:C([]),visiting:0,waits:C([])}),
Ca=a=>Ag(a)==0,
Al=(a,b)=>({...a,apps:Y(a.apps,c=>V(b.root,c.root)?b:c)}),
En=(a,b,c)=>{const d=Ba(b),e=T(b,"composing"),f=((d=="Escape")&&(!e))?Bk(c,"form"):A,g=(()=>{if(f!=A){const g=f.a[0];if(Aq(Dc(a,g))){Ap(b);return Ci(a,g);}return a;}return a;})();if((d=="Enter")&&(T(b,"ctrl")||T(b,"meta"))&&(!e)&&(E(c,"nodeName")=="TEXTAREA")){{const h=K(c,"form");if(h!=A){const i=h.a[0];if(O(i,"live")){Ap(b);M(i,"requestSubmit");}}}}if(!(Eb(b)||T(b,"ctrl")||T(b,"meta")||T(b,"alt")||Ek(b)||B7(c))){{const h=P(N(Av("[live-key]"),h=>B(J(h,"live-key"),D(d))));if(h==A){}else {const i=h.a[0];Ap(b);const j=E(i,"nodeName");if((j=="A")||(j=="BUTTON"))M(i,"click");else {M(i,"focus");if(j=="INPUT")M(i,"select");}}}}return g;},
Eo=(a,b)=>H(Br(0,A9(Ag(a),Ag(b))),C([]),(c,d)=>{const e=X(a,d);if(e!=A){const f=e.a[0],g=X(b,d);if(g!=A){const h=g.a[0];return Q(c,{first:f,second:h});}return c;}return c;}),
C7=(a,b,c,d)=>{Fk(a.visiting);Ac(b,"aria-busy","true");const e=D3(Bx(c));return Ay({...a,visiting:e},e,(f,g)=>{const h=D2(g),i=B(f.visiting,e),j=(i&&h.arrived)?Dh(h.html):C([]),k=(!i)?f:Ca(j)?(()=>{Az("assign",c);return f;})():(()=>{if((G(b,"live-address","")!="off")&&(!B(c,Bl().href))){Az("stay","");Az(d,c);}return Dl(f,j);})();A1(b,"aria-busy");return k;});},
C8=a=>{const b=Ar(a,"}"),c=F(P(b),""),d="abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";if((Ag(b)<2)||(c=="")||(!Ey(Cx(c),e=>Cy(d,e))))return A;return D(At(c,Be(Bg(b,1),"}")));},
I=(a,b)=>H(a,void 0,(c,d)=>b(d)),
C9=a=>{for(;;){const b=a;const c=K(b,"parentElement");if(c==A)return A;const d=c.a[0];if(E(d,"nodeName")=="BODY")return A;if(Bc(D9(d,"scrollHeight"),D9(d,"clientHeight"))&&Af(C(["auto","scroll"]),F4(d,"overflowY")))return D(d);[a]=[d];continue;}},
Bf=(a,b)=>{const c=Bd(b);if(c!=A){const d=c.a[0];return F7(d);}const d=D8(Aw(b,0));I(Bv(b,1),e=>Ac(d,Aw(e,0),Aw(e,1)));I(Bv(b,2),e=>U(d,Bf(a,e),A));C4(a,d);return d;},
Da=a=>{const b=Bk(a,"dialog[open],[popover]");if(b!=A){const c=b.a[0];return M(c,(E(c,"nodeName")=="DIALOG")?"close":"hidePopover");}return;},
Db=(a,b,c,d,e)=>{const f=F(A5(e),A4(C([]),C([]))),g=L(Ak(f,"done"),Ee),h=Ak(f,"request");if(h!=A){const i=h.a[0];if(B(g,D(true))||Cw(i))return B0(a,b,e,Co(b));{const j=Ao(f,"message");if(j!=A){const k=j.a[0];Cl(b.form,k);}}return Dv(a,b,"get",Bo(i),d,(j,k)=>A7(j,C2(c,k),(l,m)=>(!m.arrived)?Aa(l,b,Cm()):(!m.ok)?Aa(l,b,Bt(m)):Db(l,b,c,d,m.text)));}if(B(g,D(false)))return Aa(a,b,F(Ao(f,"message"),"not finished yet"));return B0(a,b,e,Co(b));},
Dc=(a,b)=>P(N(a.moved,c=>V(c.form,b))),
Ep=(a,b)=>{const c=(()=>{const c=G(b,"live-copy","");if(c=="")return K(b,"previousElementSibling");return Ah(c);})();if(c==A)return a;const d=c.a[0];return Ay(a,Fm(E(d,"textContent")),(e,f)=>{if(T(f,"ok")){Ac(b,"live-copied","");return Bu(e,2000,g=>{A1(b,"live-copied");return g;});}M(d,"selectAll");return e;});},
Dd=(a,b,c)=>{if(!S(b,"isConnected"))return c(a,true);Ac(b,"aria-busy","true");return A7(a,Bx(G(b,"live-src","")),(d,e)=>{if(e.ok)D7(b,e.html);A1(b,"aria-busy");return c(Bh(d),e.arrived);});},
G=(a,b,c)=>F(J(a,b),c),
Bv=(a,b)=>F(L(A3(a,b),Bq),C([])),
Eq=(a,b)=>H(Br(0,A9(b,Ag(a))),C([]),(c,d)=>F(Bs(X(a,d),e=>Q(c,e)),c)),
De=(a,b)=>{if(b!=A){const c=b.a[0];if(O(c,"formaction"))return E(c,"formAction");return E(a,"action");}return E(a,"action");},
Er=(a,b)=>{if(a!=A){const c=a.a[0];return B(J(c,"id"),D(b));}return false;},
Cb=(a,b,c)=>{const d=S(b,"isConnected")?C0(b):0,e={go:e=>Cb(e,b,c)};if(d==0){Ai(b,"every",0);return a;}if(Ft())return {...a,onShow:Q(a.onShow,e)};return A7(a,Bx(G(b,"live-src","")),(f,g)=>{if(g.ok&&(!g.moved)){Cg(b,Ea(g.html));const h=Bh(f);if(g.live=="last")return {apps:h.apps,moved:h.moved,onFocus:Q(h.onFocus,{go:i=>Cb(i,b,d)}),onShow:h.onShow,spying:h.spying,streams:h.streams,visiting:h.visiting,waits:h.waits};return Cc(h,b,d);}return Cc(f,b,Bw(d,A9(Bn(c,2),60)));});},
Cc=(a,b,c)=>Bu(a,Bn(c,1000),d=>Cb(d,b,c)),
Es=(a,b)=>H(a,A,(c,d)=>B(d.first,b)?D(d.second):c),
Df=a=>{const b=Bl().hash;return Bj(B1(G(a,"live-hash","")),c=>Bs(Fz(b,c),d=>At(c,W(d))));},
Et=(a,b)=>{const c=(()=>{const c=C5(b);if(c!=A){const d=c.a[0];return Ck(a,b,"asks",120,e=>Ew(e,b,d));}return a;})();if(Ch(b)&&O(b,"live-auto"))return Ck(c,b,"asks",150,d=>S(b,"isConnected")?C1(d,b,A,"replace"):d);return c;},
Dg=(a,b)=>B(E(a,"nodeName"),E(b,"nodeName"))&&B(G(a,"id",""),G(b,"id","")),
At=(a,b)=>({first:a,second:b}),
Cd=(a,b)=>{const c=Ak(a,b);if(c==A)return "";const d=c.a[0];if(Cw(d))return "";const e=Bd(d);if(e!=A){const f=e.a[0];return f;}return Bo(d);},
Dh=a=>Fx(a,"\u003ctemplate")?Z(D(Ea(a)),"template[live-to]"):C([]),
Eu=(a,b)=>{const c=E0(a.root,F(A3(b,1),b));if(c==A)return false;const d=c.a[0],e=S(d,"attributes"),f=V(d,a.root),g=Aw(b,0);if(g=="t"){if(e)return false;const h=Aw(b,2);Ae(d,"data",h);{const i=K(d,"parentElement");if(i!=A){const j=i.a[0];if((E(j,"nodeName")=="TEXTAREA")&&(!Dz(a,j)))Ae(j,"value",h);}}return true;}if(g=="r"){if(f)return false;Bm(d,Bf(a,F(A3(b,2),b)));return true;}if(g=="a"){if((!e)||f)return false;{const h=L(A3(b,3),Bd);if(h!=A){const i=h.a[0];Ac(d,Aw(b,2),i);}else {A1(d,Aw(b,2));}}C4(a,d);return true;}if(g=="p"){I(Bv(b,2),h=>U(d,Bf(a,h),A));return true;}if(g=="x"){I(Bg(Ab(d,"childNodes"),F(L(A3(b,2),Bp),0)),A0);return true;}if(g=="k"){const h=Ab(d,"childNodes"),i=Bj(Bv(b,2),i=>{const j=Bp(i);if(j!=A){const k=j.a[0];return X(h,k);}return D(Bf(a,i));});I(h,A0);I(i,j=>U(d,j,A));return true;}return false;},
Ce=(a,b)=>{F3(b);return {...a,waits:N(a.waits,c=>!B(c.id,b))};},
Au=a=>{const b=Fl(a);if(b!=A){const c=b.a[0];if(B(c.origin,Bl().origin)&&B3(c.href,R(c.origin,"/")))return D(c);return A;}return A;},
Di=a=>{const b=Ar(a,"?"),c=F(P(b),"");if(D1(c,"/begin"))return Be(A6(C([R(B4(c,0,Am(An(c),5)),"finish")]),Bg(b,1)),"?");return a;},
Dj=a=>{const b=H(Cn("[live-src][live-events]","events"),a,Ei);I(Cn("[live-src][live-when=seen]","seen"),c=>Cs(c,true));const c=H(Av("[live-src][live-when^=\"every \"]"),b,(c,d)=>{const e=C0(d);if((e==0)||(Aj(d,"every")==1))return c;Ai(d,"every",1);return Cc(c,d,e);});return Bh(c);},
Bw=(a,b)=>Bc(a,b)?a:b,
Cf=(a,b)=>{if(!S(a,"attributes")){if(!B(E(a,"data"),E(b,"data")))return Ae(a,"data",E(b,"data"));return;}const c=Af(C(["INPUT","TEXTAREA","OPTION"]),E(a,"nodeName")),d=c&&Dn(a)&&B7(a),e=c?C3(a):{on:false,picked:false,value:""};I(D4(a),f=>{if((f.name=="open")||O(b,f.name))return;return A1(a,f.name);});I(D4(b),f=>{if((f.name=="open")||B(J(a,f.name),D(f.value)))return;return Ac(a,f.name,f.value);});Cg(a,b);if(c){const f=C3(a);if((!B(f.value,e.value))&&(!d))Ae(a,"value",f.value);if(!B(f.on,e.on))Ad(a,"checked",f.on);if(!B(f.picked,e.picked))return Ad(a,"selected",f.picked);return;}return;},
Cg=(a,b)=>{const c=N(Y(Ab(a,"children"),c=>At(G(c,"id",""),c)),c=>c.first!=""),d=N(Y(Ab(b,"children"),d=>G(d,"id","")),d=>d!=""),e=H(Ab(b,"childNodes"),K(a,"firstChild"),(e,f)=>{const g=G(f,"id",""),h=(g!="")&&Er(e,g),i=h?e:Do(e,d),j=((g=="")||h)?i:Es(c,g);if(j!=A){const k=j.a[0];if(Dg(k,f)){const l=(()=>{if(i!=A){const l=i.a[0];if(V(l,k))return K(l,"nextSibling");U(a,k,i);return i;}U(a,k,A);return A;})();Cf(k,f);return l;}U(a,f,i);return i;}U(a,f,i);return i;});return Dr(e);},
Ev=(a,b)=>{const c=Ah(F6(By(G(b,"href",""),"#")));if(c==A)return a;const d=c.a[0];if(Fb(a.last,d))return a;return {last:D(d),on:A2(Bn(Cq(d).top,4),D6())?D(b):a.on};},
Dk=(a,b)=>H(a,false,(c,d)=>c||b(d)),
Ew=(a,b,c)=>{const d=Au(E(b,"action"));if(d==A)return a;const e=d.a[0],f=Bb(Aj(b,"asked"),1);Ai(b,"asked",f);return A7(a,Bx(Dp(e,N(B2(b,A),g=>g.value!=""))),(g,h)=>{if(h.ok&&B(Aj(b,"asked"),f))D7(c,h.html);return g;});},
Ex=(a,b,c,d)=>{const e=b.form;if(!F2())return Aa(a,b,"this browser has no passkeys");const f=A6(Df(e),Du(N(b.fields,f=>f.value!="")));return Dv(a,b,Af(C(["signup","create","register"]),c)?"create":"get",d,f,(g,h)=>{const i=(()=>{const i=J(e,"live-finish");if(i!=A&&i.a[0]=="")return Di(b.action);if(i!=A){const j=i.a[0];return j;}return Di(b.action);})();return A7(g,C2(i,h),(j,k)=>{if(!k.arrived)return Aa(j,b,Cm());if(!k.ok)return Aa(j,b,Bt(k));const l=J(e,"live-next");if(l==A)return B0(j,b,k.text,Co(b));const m=l.a[0],n=Au(m);if(n==A)return Aa(j,b,"live-next is not on this site");const o=n.a[0];return Db(j,b,o.href,f,k.text);});});},
Ey=(a,b)=>H(a,true,(c,d)=>c&&b(d)),
Av=a=>Z(A,a),
O=(a,b)=>Aq(J(a,b)),
Dl=(a,b)=>{const c=P(Bj(b,c=>{const d=K(c,"content");if(d!=A){const e=d.a[0];return P(Z(D(e),"[autofocus]"));}return A;}));I(b,Fe);if(c!=A){const d=c.a[0];if(S(d,"isConnected"))M(d,"focus");else {{const e=Ah(G(d,"id",""));if(e!=A){const f=e.a[0];M(f,"focus");}}}}return Bh(a);},
Dm=a=>{const b=C9(a);if(b==A)return;const c=b.a[0],d=Cq(a),e=Cq(c),f=A9(e.bottom,D6());if(A2(d.top,Bb(e.top,40)))return Ec(c,Am(Am(d.top,e.top),40));if(Bc(d.bottom,Am(f,40)))return Ec(c,Bb(Am(d.bottom,f),40));return;},
Ez=(a,b,c,d,e)=>{const f=Dy(b.root,d,e,Af(C(["focus","blur","mouseenter","mouseleave"]),e));if(f==A)return a;const g=f.a[0],h=g.first,i=E(h,"nodeName"),j=E(h,"type");if((e=="submit")||((e=="click")&&((i=="A")||(i=="BUTTON"))))Ap(c);const k=(()=>{if(e=="input")return D(W(Dt(h,j)));if(e=="change")return D(W(Dt(h,j)));if(e=="keydown")return D(W(Ba(c)));if(e=="keyup")return D(W(Ba(c)));if(e=="submit")return A5(B8(Du(B2(h,D5(c)))));return A;})(),l=Bb(b.sent,1),m=C(["t","v","id","n"]),n=C([W("ev"),W(b.version),W(g.second),W(l)]),o=Bo((()=>{if(k!=A){const o=k.a[0];return A4(Q(m,"x"),Q(n,o));}return A4(m,n);})());Ai(h,"sent",l);const p=Al(a,{...b,sent:l}),q=F(L(J(h,"live-debounce"),B5),0);if(q>0)return Ck(p,h,"debounce",q,r=>{I(N(r.apps,s=>V(s.root,b.root)),s=>Cv(s.socket,o));return r;});Cv(b.socket,o);return p;},
E0=(a,b)=>H(F(Bq(b),C([])),D(a),(c,d)=>L(c,e=>X(Ab(e,"childNodes"),F(Bp(d),B6(1))))),
E1=a=>{if(a=="NotAllowedError")return "the passkey prompt was closed";if(a=="InvalidStateError")return "that passkey is already on this account";return "the passkey did not answer";},
Bg=(a,b)=>H(Br(Bw(b,0),Ag(a)),C([]),(c,d)=>F(Bs(X(a,d),e=>Q(c,e)),c)),
E2=(a,b,c,d)=>{const e=F(P(Ar(d,"@")),""),f=Bi(a.streams,f=>B(f.id,b));if(f==A)return a;const g=f.a[0];if((c=="message")&&(!Af(g.topics,"message"))&&(!Af(g.topics,e)))return a;const h=Ce(a,g.timer),i=Cu(100),j={apps:h.apps,moved:h.moved,onFocus:h.onFocus,onShow:h.onShow,spying:h.spying,streams:Y(h.streams,j=>B(j.id,b)?{...j,timer:i}:j),visiting:h.visiting,waits:h.waits};return Ay(j,i,(k,l)=>Cj(k,F(Bs(Bi(k.streams,m=>B(m.id,b)),m=>m.parts),C([]))));},
E3=(a,b,c)=>{const d=b.form,e=Dh(c.html);if(Ca(e)){if(!c.ok)return Aa(a,b,Cy(c.kind,"html")?c.status:Bt(c));Ax(c.moved?Au(c.url):A);return A8(a,b,true);}const f=Dq(e,f=>{const g=Ah(G(f,"live-to",""));if(g!=A){const h=g.a[0];return Ct(h,d);}return false;}),g=Dl(a,e);if(!c.ok)return A8(g,b,false);if(!(Aj(d,"again")==1)){if(b.auto&&(!f))D0(d);else M(d,"reset");}Da(d);return A8(g,b,true);},
E4=(a,b,c)=>{const d=F(A5(c),A4(C([]),C([]))),e=e=>L(Ak(d,e),Bp),f={...b,seen:F(e("ack"),b.seen)},g=F(e("v"),f.version),h=F(Ao(d,"t"),"");if(h=="full"){I(Ab(f.root,"childNodes"),A0);I(F(L(Ak(d,"c"),Bq),C([])),i=>U(f.root,Bf(f,i),A));Bz(f.root,"");return Al(a,{...f,version:g});}if(h=="patch"){const i=F(L(Ak(d,"ops"),Bq),C([]));if(B(e("from"),D(f.version))&&H(i,true,(j,k)=>j&&Eu(f,k))){Bz(f.root,"");return Al(a,{...f,version:g});}Cv(f.socket,"{\"t\":\"resync\"}");return Al(a,f);}if(h=="reload"){Ax(A);return a;}if(h=="error"){Bz(f.root,F(Ao(d,"text"),""));return Al(a,f);}return Al(a,f);},
Bx=a=>({body:As("Nothing"),headers:C([{name:"x-live",value:"1"}]),method:"GET",url:a}),
Bh=a=>{if(a.spying)return a;Fr();return {...a,spying:true};},
Dn=a=>{const b=Cp();if(b!=A){const c=b.a[0];return V(c,a);}return false;},
E5=(a,b)=>{const c=Fy(b),d=Fu(b);if(c=="done"){const e=Bi(a.waits,e=>B(e.id,d));if(e!=A){const f=e.a[0],g=f.go;return g({...a,waits:N(a.waits,h=>!B(h.id,d))},b);}return a;}if(c=="frame"){E8();return {...a,spying:false};}if(c=="begin")return Fj(a);if(c=="changed")return Dj(a);if(c=="heard")return E2(a,d,Ba(b),Cr(b));if(c=="opened"){const e=B9(a,d);if(e!=A){const f=e.a[0];A1(f.root,"live-offline");Bz(f.root,"");return Al(a,{delay:500,root:f.root,seen:f.seen,sent:f.sent,socket:f.socket,version:f.version});}return a;}if(c=="told"){const e=B9(a,d);if(e!=A){const f=e.a[0];return E4(a,f,Cr(b));}return a;}if(c=="closed"){const e=B9(a,d);if(e!=A){const f=e.a[0];return Ff(a,f);}return a;}if(c=="scroll")return Bh(a);if(c=="back")return E6(a);if(c=="shown")return El({...a,onShow:C([])},a.onShow);if(c=="popstate"){if(T(b,"live"))Ax(A);return a;}const e=F5(b);if(e==A)return a;const f=e.a[0];if(c=="seen")return Fh(a,f);if(c=="reset")return Ci(a,f);if(c=="submit"){if(O(f,"live")){Ap(b);return Fa(a,f,D5(b));}return a;}if(c=="click")return E7(a,b,f);if(c=="keydown")return En(a,b,f);if(c=="input"){const g=K(f,"form");if(g!=A){const h=g.a[0];return Et(a,h);}return a;}if(c=="change"){const g=K(f,"form");if(g!=A){const h=g.a[0];if(O(h,"live")&&O(h,"live-auto")&&(!Ch(h)))M(h,"requestSubmit");return a;}return a;}const g=P(N(a.apps,g=>Ct(g.root,f)));if(g!=A){const h=g.a[0];return Ez(a,h,b,f,By(c,"app:"));}return a;},
Do=(a,b)=>{for(;;){const c=a,d=b;if(c!=A){const e=c.a[0],f=G(e,"id","");if((f=="")||Af(d,f))return c;const g=K(e,"nextSibling");A0(e);[a,b]=[g,d];continue;}return A;}},
E6=a=>{const b=b=>{const c=Cp();if(c!=A){const d=c.a[0];return B7(d)&&Ct(b,d);}return false;},c=Cj(a,N(Av("[live-src][live-when=back]"),c=>!b(c)));return H(c.onFocus,{apps:c.apps,moved:c.moved,onFocus:C([]),onShow:c.onShow,spying:c.spying,streams:c.streams,visiting:c.visiting,waits:c.waits},(d,e)=>{const f=e.go;return f(d);});},
Dp=(a,b)=>{const c=F0(b);return R(R(a.origin,a.path),(c=="")?"":R("?",c));},
Ch=a=>B(J(a,"live"),D("parts"))&&(Eg(G(a,"method","get"))=="get"),
E7=(a,b,c)=>{const d=(()=>{const d=Bk(c,"[live-copy]");if(d!=A){const e=d.a[0];return Ep(a,e);}return a;})(),e=(()=>{const e=Bk(c,"[live-put]");if(e!=A){const f=e.a[0],g=Ah(G(f,"live-put",""));if(g!=A){const h=g.a[0];Ap(b);return Fd(d,f,h);}return d;}return d;})(),f=Bk(c,"a[live=\"parts\"]");if(f==A)return e;const g=f.a[0],h=E(g,"target"),i=(!Eb(b))&&T(b,"main")&&(!(T(b,"ctrl")||T(b,"meta")||T(b,"shift")||T(b,"alt")));if(i&&(!O(g,"download"))&&((h=="")||(h=="_self"))&&Aq(Au(E(g,"href")))){Ap(b);return C7(e,g,E(g,"href"),"push");}return e;},
By=(a,b)=>B3(a,b)?B4(a,An(b),An(a)):a,
Ci=(a,b)=>{const c=Dc(a,b);if(c==A)return a;const d=c.a[0];Bm(d.home,b);M(d.by,"focusStill");return {...a,moved:N(a.moved,e=>!V(e.form,b))};},
Aw=(a,b)=>F(L(A3(a,b),Bd),""),
Dq=(a,b)=>H(a,false,(c,d)=>c||b(d)),
E8=()=>{const a=P(Av("[live-spy]"));if(a==A)return;const b=a.a[0],c=H(Z(D(b),"a[href^=\"#\"]"),{last:A,on:A},Ev).on,d=P(Z(D(b),"[aria-current=location]")),e=(()=>{if(d!=A){const e=d.a[0];if(c!=A){const f=c.a[0];return V(e,f);}return false;}return !Aq(c);})();if(e)return;if(d!=A){const f=d.a[0];A1(f,"aria-current");}if(c!=A){const f=c.a[0];Ac(f,"aria-current","location");return Dm(f);}return;},
E9=a=>Eo(Br(0,Ag(a)),a),
Cj=(a,b)=>H(b,a,(c,d)=>Dd(c,d,(e,f)=>e)),
Ck=(a,b,c,d,e)=>{const f=Ce(a,Aj(b,c)),g=Cu(d);Ai(b,c,g);return Ay(f,g,(h,i)=>e(h));},
Dr=a=>{for(;;){const b=a;if(b!=A){const c=b.a[0],d=K(c,"nextSibling");A0(c);[a]=[d];continue;}return;}},
Ds=(a,b)=>R(F(P(a),""),Be(Y(Bg(a,1),c=>{const d=C8(c);if(d!=A){const e=d.a[0];return R(Fo(Cd(b,e.first)),e.second);}return R("{",c);}),"")),
A7=(a,b,c)=>Ay(a,D3(b),(d,e)=>c(d,D2(e))),
Fa=(a,b,c)=>{const d=O(b,"live-auto");if(Ch(b))return C1(Ce(a,Aj(b,"asks")),b,c,"push");if(Aj(b,"busy")==1){Ai(b,"again",d?1:0);return a;}Ai(b,"busy",1);const e=e=>{const f=L(c,f=>J(f,e));if(f!=A){const g=f.a[0];return D(g);}return J(b,e);},f=Eh((()=>{const f=L(c,f=>J(f,"formmethod"));if(f!=A&&f.a[0]=="")return G(b,"method","post");if(f!=A){const g=f.a[0];return g;}return G(b,"method","post");})()),g=(()=>{const g=G(b,"live","");if(g=="")return "json";return g;})(),h=B2(b,c),i=i=>C([{name:"content-type",value:i}]),j=(j,k)=>({body:k,headers:j,method:f,url:De(b,c)}),k=(()=>{if(g=="multipart")return j(C([]),As("Files",b,c));if(g=="text")return j(i("text/plain; charset=utf-8"),As("Words",(()=>{const k=P(h);if(k!=A){const l=k.a[0];return l.value;}return "";})()));if(g=="parts"){const k=(()=>{const k=L(c,k=>J(k,"formenctype"));if(k!=A&&k.a[0]=="")return E(b,"enctype");if(k!=A){const l=k.a[0];return l;}return E(b,"enctype");})();return j(C([{name:"x-live",value:"1"}]),(k=="multipart/form-data")?As("Files",b,c):As("Params",Fp(b,c)));}return j(i("application/json"),As("Words",B8(A6(Y(h,k=>At(k.name,(k.value=="")?W(A):W(k.value))),Df(b)))));})(),l={action:k.url,auto:d,buttons:Z(D(b),"button,input[type=submit]"),by:c,fields:h,form:b};I(l.buttons,m=>Ad(m,"disabled",true));if(!Ca(Z(D(b),"[live-error]")))Cl(b,"");return A7(a,k,(m,n)=>{if(!n.arrived)return Aa(m,l,Cm());if(g=="parts")return E3(m,l,n);if(!n.ok)return Aa(m,l,Bt(n));const o=J(b,"live-passkey");if(o!=A){const p=o.a[0];return Ex(m,l,p,n.text);}return B0(m,l,n.text,e("live-show"));});},
Bz=(a,b)=>{const c=(()=>{const c=K(a,"previousElementSibling");if(c!=A){const d=c.a[0];if(O(d,"live-note"))return D(d);return A;}return A;})();if(c!=A){const d=c.a[0];Ae(d,"textContent",b);return Ad(d,"hidden",b=="");}if(b=="")return;const d=C6("live-note");{const e=K(a,"parentElement");if(e!=A){const f=e.a[0];U(f,d,D(a));}}return Ae(d,"textContent",b);},
Dt=(a,b)=>((b=="checkbox")||(b=="radio"))?S(a,"checked")?"true":"false":E(a,"value"),
Du=a=>Y(a,b=>At(b.name,W(b.value))),
Cl=(a,b)=>{const c=(()=>{const c=P(Z(D(a),"[live-error]"));if(c!=A){const d=c.a[0];return d;}const d=C6("live-error");U(a,d,K(a,"firstChild"));return d;})();Ad(c,"hidden",b=="");return Ae(c,"textContent",b);},
Cm=()=>"could not reach the server",
Bi=(a,b)=>H(a,A,(c,d)=>Aq(c)?c:b(d)?D(d):A),
Ax=a=>{if(a==A)return Az("reload","");const b=a.a[0],c=Bl();if((b.hash=="")||(!B(b.path,c.path))||(!B(b.search,c.search)))return Az("assign",b.href);Az("hash",b.hash);return Az("reload","");},
Fb=(a,b)=>{if(a!=A){const c=a.a[0];return V(c,b);}return false;},
Dv=(a,b,c,d,e,f)=>Ay(a,F1(c,d),(g,h)=>{const i=A5(Cr(h));if(i!=A){const j=i.a[0];return f(g,B8(A6(e,Y(Ef(j),k=>At(k,F(Ak(j,k),j))))));}return Aa(g,b,E1(Ba(h)));}),
Cn=(a,b)=>N(Av(a),c=>{if(Aj(c,b)==0){Ai(c,b,1);return true;}return false;}),
Dw=a=>I(Ab(a,"children"),b=>{const c=J(b,"id");if(c!=A&&c.a[0]=="")return;if(c==A)return;const d=c.a[0],e=Ah(d);if(e!=A){const f=e.a[0];Cf(f,b);return A0(b);}return;}),
Ay=(a,b,c)=>({...a,waits:Q(a.waits,{go:c,id:b})}),
Dx=()=>{const a=Bl();return Fn(R(R(R("ws",By(a.origin,"http")),a.path),a.search));},
A8=(a,b,c)=>{I(b.buttons,d=>Ad(d,"disabled",false));Ai(b.form,"busy",0);const d=Aj(b.form,"again")==1;Ai(b.form,"again",0);if(b.auto&&(!c))M(b.form,"reset");else {if(d)M(b.form,"requestSubmit");}return a;},
Fc=(a,b,c)=>(b=="")?a:Be(Ar(a,b),c),
B0=(a,b,c,d)=>{const e=b.form,f=F(A5(c),A4(C([]),C([]))),g=L(d,Ah);if(g!=A){const h=g.a[0];I(Z(D(h),"[live-value]"),i=>Ae(i,"textContent",Cd(f,G(i,"live-value",""))));Ad(h,"hidden",false);}const h=(()=>{const h=b.by;if(h!=A){const i=h.a[0];if(O(i,"live-refresh")||O(i,"live-done")||O(i,"live-then"))return i;return e;}return e;})(),i=J(h,"live-refresh");if(i!=A){const j=i.a[0];if(b.auto)D0(e);else M(e,"reset");Da(e);const k=N(Bj(B1(j),Ah),k=>O(k,"live-src"));return A8(Cj(a,k),b,true);}{const j=J(h,"live-done");if(j!=A){const k=j.a[0];Ax(Au(k));}else {{const k=J(h,"live-then");if(k!=A&&k.a[0]==""){if(Aq(g))M(e,"reset");else Ax(A);}else if(k==A){if(Aq(g))M(e,"reset");else Ax(A);}else {const l=k.a[0];Ax(Au(Fi(l,f)));}}}}return A8(a,b,true);},
Co=a=>{const b=L(a.by,b=>J(b,"live-show"));if(b!=A){const c=b.a[0];return D(c);}return J(a.form,"live-show");},
Fd=(a,b,c)=>{const d=K(b,"parentElement");if(d==A)return a;const e=d.a[0],f=(()=>{const f=K(e,"nextElementSibling");if(f!=A){const g=f.a[0];return V(g,c);}return false;})(),g=Ci(a,c);if(f)return g;const h=Fw();Bm(c,h);{const i=K(e,"parentElement");if(i!=A){const j=i.a[0];U(j,c,K(e,"nextSibling"));}}const i=E(b,"name");I(Ab(c,"elements"),j=>{if((i!="")&&B(E(j,"name"),i))return Ae(j,"value",E(b,"value"));return;});{const j=P(Z(D(c),"textarea,select,input:not([type=hidden])"));if(j!=A){const k=j.a[0];M(k,"focus");}}return {apps:g.apps,moved:Q(g.moved,{by:b,form:c,home:h}),onFocus:g.onFocus,onShow:g.onShow,spying:g.spying,streams:g.streams,visiting:g.visiting,waits:g.waits};},
A9=(a,b)=>A2(a,b)?a:b,
Bj=(a,b)=>H(a,C([]),(c,d)=>{const e=b(d);if(e!=A){const f=e.a[0];return Q(c,f);}return c;}),
Fe=a=>{const b=Ah(G(a,"live-to",""));if(b==A)return;const c=b.a[0],d=K(a,"content");if(d==A)return;const e=d.a[0],f=G(a,"live-how","");if(f=="remove")return A0(c);if(f=="append"){Dw(e);return U(c,e,A);}if(f=="prepend"){Dw(e);return U(c,e,K(c,"firstChild"));}if(f=="swap"){const g=K(e,"firstElementChild");if(g!=A){const h=g.a[0];if(Dg(c,h))return Cf(c,h);return Bm(c,e);}return Bm(c,e);}return Cg(c,e);},
Ff=(a,b)=>{Ac(b.root,"live-offline","");return Bu(Al(a,{...b,delay:A9(Bn(b.delay,2),10000)}),b.delay,c=>{const d=P(N(c.apps,d=>V(b.root,d.root)));if(d!=A){const e=d.a[0];return Al(c,{delay:e.delay,root:e.root,seen:e.seen,sent:e.sent,socket:Dx(),version:e.version});}return c;});},
Dy=(a,b,c,d)=>{for(;;){const e=a,f=b,g=c,h=d;if(V(f,e))return A;const i=Bi(B1(G(f,"live-on","")),i=>B3(i,R(g,":"))),j=L(i,j=>B5(By(j,R(g,":"))));if(j!=A){const k=j.a[0];return D(At(f,k));}if(h)return A;const k=K(f,"parentElement");if(k!=A){const l=k.a[0];[a,b,c,d]=[e,l,g,h];continue;}return A;}},
B1=a=>N(Ar(H(C(["\n","\t","\r"]),a,(b,c)=>Fc(b,c," "))," "),b=>b!=""),
Fg=()=>C(["click","dblclick","focus","blur","mouseenter","mouseleave","input","change","keydown","keyup","submit"]),
Dz=(a,b)=>Dn(b)&&Bc(Aj(b,"sent"),a.seen),
Fh=(a,b)=>{Cs(b,false);return Dd(a,b,(c,d)=>d?c:Bu(c,3000,e=>{if(S(b,"isConnected"))Cs(b,true);return e;}));},
Fi=(a,b)=>{const c=Ar(a,"{"),d=((Ag(c)==2)&&B(X(c,0),D("")))?C8(F(X(c,1),"")):A;if(d!=A){const e=d.a[0];if(e.second=="")return Cd(b,e.first);return Ds(c,b);}return Ds(c,b);},
D0=a=>I(Ab(a,"elements"),b=>{const c=E(b,"type");if((c=="checkbox")||(c=="radio"))return Ad(b,"defaultChecked",S(b,"checked"));if(E(b,"nodeName")=="SELECT")return I(Ab(b,"options"),d=>Ad(d,"defaultSelected",S(d,"selected")));if(Af(C(["INPUT","TEXTAREA","OUTPUT"]),E(b,"nodeName")))return Ae(b,"defaultValue",E(b,"value"));return;}),
P=a=>X(a,0),
D1=(a,b)=>Ed(An(b),An(a))&&B(Be(Bg(Cx(a),Am(An(a),An(b))),""),b),
Fj=a=>{const b=Dj(a),c=H(Cn("[live-app]","app"),b,(c,d)=>{I(Fg(),e=>Fv(d,e));return {...c,apps:Q(c.apps,{delay:500,root:d,seen:0,sent:0,socket:Dx(),version:0})};});I(Av("[live-spy] [aria-current=page]"),Dm);return c;};
begin(Em,E5)}
})()
