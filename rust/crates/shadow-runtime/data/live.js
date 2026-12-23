(()=>{"use strict";
const streams=new Map();
// Whether the server answered.
async function refresh(el){if(!el.isConnected)return true;el.setAttribute("aria-busy","true");try{const r=await fetch(el.getAttribute("live-src"),{headers:{"x-live":"1"},credentials:"same-origin"});if(r.ok)el.innerHTML=await r.text();return true}catch(e){return false}finally{el.removeAttribute("aria-busy");spySoon()}}
function follow(el){if(el.__live)return;el.__live=1;const url=el.getAttribute("live-events"),topics=(el.getAttribute("live-topic")||"message").split(/\s+/).filter(Boolean);
let s=streams.get(url);if(!s){s={es:new EventSource(url),els:new Set(),topics:new Set(),t:0};streams.set(url,s);const go=()=>{clearTimeout(s.t);s.t=setTimeout(()=>s.els.forEach(refresh),100)};s.go=go;
// Unnamed events (Response.events) arrive as "message", their topic in the id ("topic@seq").
s.es.addEventListener("message",e=>{const t=String(e.lastEventId||"").split("@")[0];if(s.topics.has("message")||s.topics.has(t))go()})}
s.els.add(el);for(const t of topics){if(s.topics.has(t))continue;s.topics.add(t);if(t!=="message")s.es.addEventListener(t,s.go)}}
// `live-when="seen"`: loaded once, about a screen before it scrolls into view; again if the server was out of reach.
let eye;
function watch(el){if(el.__seen)return;el.__seen=1;eye=eye||new IntersectionObserver(es=>{for(const e of es)if(e.isIntersecting){const t=e.target;eye.unobserve(t);refresh(t).then(ok=>{if(!ok)setTimeout(()=>{if(t.isConnected)eye.observe(t)},3000)})}},{rootMargin:"1000px 0px"});eye.observe(el)}
// `live-when="back"`: loaded again when the reader comes back to this window, unless they are typing in it.
const typing=t=>!!t&&(t.isContentEditable||/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
addEventListener("focus",()=>{const a=document.activeElement;for(const el of document.querySelectorAll("[live-src][live-when=back]"))if(!(typing(a)&&el.contains(a)))refresh(el)});
// `live-when="every 2s"`: loaded again every 2 seconds while this page is on the screen, until an answer says `x-live: last`; from then on when the reader comes back to this window. What an answer doesn't change stays the same element. A server that is out of reach, refuses or sends elsewhere (to sign in, say) is asked less and less often, down to once a minute.
const seconds=el=>+(/^every ([1-9]\d*)s$/.exec(el.getAttribute("live-when"))||[])[1]||0;
function every(el){let wait=seconds(el);if(!wait||el.__every)return;el.__every=1;
const next=()=>setTimeout(run,wait*1000);
async function run(){const s=el.isConnected&&seconds(el);if(!s){el.__every=0;return}
if(document.hidden){document.addEventListener("visibilitychange",run,{once:true});return}
let last=false;wait=Math.max(s,Math.min(wait*2,60));
try{const r=await fetch(el.getAttribute("live-src"),{headers:{"x-live":"1"},credentials:"same-origin"});
if(r.ok&&!r.redirected){const t=document.createElement("template");t.innerHTML=await r.text();morphIn(el,t.content);spySoon();wait=s;last=r.headers.get("x-live")==="last"}}catch(x){}
if(last)addEventListener("focus",run,{once:true});else next()}
next()}
// `live-spy`: a list of links to parts of this page. The one being read is marked aria-current, and stays in view where the list scrolls by itself. In a list of other pages, the one marked as this page comes into view as the page opens.
let spying=0;
function inView(on){let box=on.parentElement;while(box&&box!==document.body&&!(box.scrollHeight>box.clientHeight&&/auto|scroll/.test(getComputedStyle(box).overflowY)))box=box.parentElement;
if(!box||box===document.body)return;const a=on.getBoundingClientRect(),b=box.getBoundingClientRect(),end=Math.min(b.bottom,innerHeight);
if(a.top<b.top+40)box.scrollTop-=b.top+40-a.top;else if(a.bottom>end-40)box.scrollTop+=a.bottom-end+40}
function spy(){spying=0;const list=document.querySelector("[live-spy]");if(!list)return;let on=null,last=null;
for(const a of list.querySelectorAll('a[href^="#"]')){const t=document.getElementById(decodeURIComponent(a.hash.slice(1)));if(!t||t===last)continue;last=t;if(t.getBoundingClientRect().top<innerHeight/4)on=a}
const was=list.querySelector("[aria-current=location]");if(was===on)return;was?.removeAttribute("aria-current");if(!on)return;on.setAttribute("aria-current","location");inView(on)}
function spySoon(){spying=spying||requestAnimationFrame(spy)}
addEventListener("scroll",spySoon,{passive:true});
function scan(){document.querySelectorAll("[live-src][live-events]").forEach(follow);document.querySelectorAll("[live-src][live-when=seen]").forEach(watch);document.querySelectorAll('[live-src][live-when^="every "]').forEach(every);spySoon()}
function say(f,msg){let el=f.querySelector("[live-error]");if(!el){el=document.createElement("p");el.className="live-error";el.setAttribute("live-error","");el.setAttribute("role","alert");f.prepend(el)}el.hidden=!msg;el.textContent=msg}
const b64u=b=>btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g,"-").replace(/\//g,"_").replace(/=+$/,"");
const unb64u=t=>Uint8Array.from(atob(String(t).replace(/-/g,"+").replace(/_/g,"/")),c=>c.charCodeAt(0));
const why=(text,r)=>{try{const j=JSON.parse(text);const m=j&&(j.error&&(j.error.message||j.error)||j.error_description||j.message);if(typeof m==="string"&&m)return m}catch(x){}return text.trim()||r.status+" "+r.statusText};
const hashed=f=>{const o={},h=new URLSearchParams(location.hash.slice(1));for(const n of(f.getAttribute("live-hash")||"").split(/\s+/))if(n&&h.get(n)!==null)o[n]=h.get(n);return o};
const same=t=>{try{const u=new URL(t,location.href);return u.origin===location.origin?u.href:null}catch(x){return null}};
// Goes to a page of this site, else loads this one again. A part of this same page is loaded again too: an address that differs only after the # loads nothing by itself.
const go=u=>{if(!u)return location.reload();const n=new URL(u);if(!n.hash||n.pathname!==location.pathname||n.search!==location.search)return location.assign(u);location.hash=n.hash;location.reload()};
const creds=l=>(l||[]).map(c=>typeof c==="string"?{type:"public-key",id:unb64u(c)}:{...c,id:unb64u(c.id)});
async function passkey(kind,opts){const k=opts.publicKey||opts;const pk={...k,challenge:unb64u(k.challenge)};
if(kind==="create"){pk.user={...k.user,id:unb64u(k.user.id)};pk.excludeCredentials=creds(k.excludeCredentials);
const c=await navigator.credentials.create({publicKey:pk});return{registration:{credentialId:b64u(c.rawId),attestationObject:b64u(c.response.attestationObject),clientDataJSON:b64u(c.response.clientDataJSON)}}}
pk.allowCredentials=creds(k.allowCredentials);const c=await navigator.credentials.get({publicKey:pk});
return{assertion:{credentialId:b64u(c.rawId),authenticatorData:b64u(c.response.authenticatorData),clientDataJSON:b64u(c.response.clientDataJSON),signature:b64u(c.response.signature)}}}
const closed=x=>{const n=x&&x.name;return n==="NotAllowedError"?"the passkey prompt was closed":n==="InvalidStateError"?"that passkey is already on this account":"the passkey did not answer"};
// `live-copy="id"`: a button that copies the text of that element, or of the one before it when it names none.
document.addEventListener("click",async e=>{const b=e.target&&e.target.closest&&e.target.closest("[live-copy]");if(!b)return;
const id=b.getAttribute("live-copy"),el=id?document.getElementById(id):b.previousElementSibling;if(!el)return;
try{await navigator.clipboard.writeText(el.textContent);b.setAttribute("live-copied","");setTimeout(()=>b.removeAttribute("live-copied"),2000)}catch(x){getSelection().selectAllChildren(el)}});
// `live-put="id"`: a button that puts the form with this id right under the row it stands in, with its own value in the field it names and the cursor in the first field to fill in. Pressed again, or on Escape, the form goes back where it was, with what was typed; so it does on a reset, and once it was sent.
const back=f=>{const h=f&&f.__home;if(!h)return false;f.__home=null;h.replaceWith(f);f.__by.focus({preventScroll:true});return true};
document.addEventListener("click",e=>{const b=e.target&&e.target.closest&&e.target.closest("[live-put]"),f=b&&document.getElementById(b.getAttribute("live-put"));if(!f)return;e.preventDefault();
const row=b.parentElement,here=row.nextElementSibling===f;back(f);if(here)return;f.__by=b;f.replaceWith(f.__home=document.createComment(""));row.after(f);
for(const c of f.elements)if(b.name&&c.name===b.name)c.value=b.value;const first=f.querySelector("textarea,select,input:not([type=hidden])");if(first)first.focus()});
document.addEventListener("reset",e=>{back(e.target)});
document.addEventListener("keydown",e=>{const f=e.key==="Escape"&&!e.isComposing&&e.target&&e.target.closest&&e.target.closest("form");if(back(f))e.preventDefault()});
// Ctrl+Enter or ⌘+Enter sends the form whose text someone is writing.
document.addEventListener("keydown",e=>{const f=e.key==="Enter"&&(e.ctrlKey||e.metaKey)&&!e.isComposing&&e.target&&e.target.tagName==="TEXTAREA"&&e.target.form;if(f&&f.hasAttribute("live")){e.preventDefault();f.requestSubmit()}});
// `live-into="id"`: a form that asks (method get) while it is typed in. That element shows the newest answer; the arrow keys go from the field to the links in it, and Escape leaves.
const into=f=>{const id=f&&f.getAttribute&&f.getAttribute("live-into");return id?document.getElementById(id):null};
async function ask(f,el){const to=same(f.action);if(!to)return;const u=new URL(to),n=f.__asked=(f.__asked||0)+1;u.search=new URLSearchParams([...new FormData(f)].filter(p=>typeof p[1]==="string"&&p[1]!==""));
try{const r=await fetch(u.href,{headers:{"x-live":"1"},credentials:"same-origin"}),text=await r.text();if(r.ok&&f.__asked===n)el.innerHTML=text}catch(x){}}
document.addEventListener("input",e=>{const f=e.target&&e.target.form,el=into(f);if(el){clearTimeout(f.__asks);f.__asks=setTimeout(()=>ask(f,el),120)}});
const step=e=>{const d={ArrowDown:1,ArrowUp:-1,Escape:0}[e.key],at=document.activeElement;if(d===undefined||!at)return false;
for(const f of document.querySelectorAll("form[live-into]")){const el=into(f);if(!el)continue;const to=[f.querySelector("input:not([type=hidden])"),...el.querySelectorAll("a[href]")],i=to.indexOf(at);
if(i<0)continue;if(d){e.preventDefault();to[Math.max(0,Math.min(i+d,to.length-1))].focus()}else at.blur();return true}return false};
// `live-key="/"`: that key goes to the field, with what is in it selected, or presses the link or button, while nothing is being typed.
document.addEventListener("keydown",e=>{if(e.defaultPrevented||e.ctrlKey||e.metaKey||e.altKey||step(e)||typing(e.target))return;
for(const el of document.querySelectorAll("[live-key]"))if(el.getAttribute("live-key")===e.key){e.preventDefault();if(/^(A|BUTTON)$/.test(el.tagName))el.click();else{el.focus();if(el.tagName==="INPUT")el.select()}return}});
// The window (a dialog or a popover) that a form was sent from closes, where the page stays.
const shut=f=>{const w=f.closest("dialog[open],[popover]");try{if(w)w.tagName==="DIALOG"?w.close():w.hidePopover()}catch(x){}};
// What a form holds now is what a reset goes back to.
const keep=f=>{for(const c of f.elements){if(c.type==="checkbox"||c.type==="radio")c.defaultChecked=c.checked;else if(c.tagName==="SELECT")for(const o of c.options)o.defaultSelected=o.selected;else if("defaultValue"in c)c.defaultValue=c.value}};
// `live="parts"`: a form or a link that changes parts of this page. The request is the one the browser makes without this script, plus `x-live: 1`. The answer
// holds `<template live-to="id" live-how="append">` for each part; an answer with none is a page, and is gone to.
const pieces=text=>/<template\b/i.test(text)?[...new DOMParser().parseFromString(text,"text/html").querySelectorAll("template[live-to]")]:[];
// `a` becomes what `b` says and stays the same element, so the reader keeps their focus, their scrolling and what they typed. What they opened stays open.
const alike=(a,b)=>a.nodeType===b.nodeType&&a.nodeName===b.nodeName&&(a.id||"")===(b.id||"");
function morph(a,b){if(a.nodeType!==1){if(a.data!==b.data)a.data=b.data;return}
const held=a===document.activeElement&&typing(a),was=a.defaultValue,on=a.defaultChecked,picked=a.tagName==="OPTION"&&a.defaultSelected;
for(const x of[...a.attributes])if(x.name!=="open"&&!b.hasAttribute(x.name))a.removeAttribute(x.name);
for(const x of[...b.attributes])if(x.name!=="open"&&a.getAttribute(x.name)!==x.value)a.setAttribute(x.name,x.value);
morphIn(a,b);
if(was!==undefined&&!held&&a.defaultValue!==was)a.value=a.defaultValue;if(on!==undefined&&a.defaultChecked!==on)a.checked=a.defaultChecked;if(a.tagName==="OPTION"&&a.defaultSelected!==picked)a.selected=a.defaultSelected}
function morphIn(a,b){const named=new Map(),wanted=new Set();for(const c of a.children)if(c.id)named.set(c.id,c);for(const c of b.children)if(c.id)wanted.add(c.id);
let at=a.firstChild;for(const n of[...b.childNodes]){while(at&&at.id&&!wanted.has(at.id)){const gone=at;at=at.nextSibling;gone.remove()}
const m=n.id?named.get(n.id):at;if(!m||!alike(m,n)){a.insertBefore(n,at);continue}
if(m===at)at=at.nextSibling;else a.insertBefore(m,at);morph(m,n)}
while(at){const gone=at;at=at.nextSibling;gone.remove()}}
function put(t){const el=document.getElementById(t.getAttribute("live-to")),how=t.getAttribute("live-how"),c=t.content;if(!el)return;
if(how==="remove"){el.remove();return}
if(how==="append"||how==="prepend"){for(const n of[...c.children]){const old=n.id&&document.getElementById(n.id);if(old){morph(old,n);n.remove()}}el[how](c)}
else if(how==="swap"){const n=c.firstElementChild;if(n&&alike(el,n))morph(el,n);else el.replaceWith(c)}
else morphIn(el,c)}
function putAll(all){const fresh=all.map(t=>t.content.querySelector("[autofocus]")).find(Boolean);all.forEach(put);if(fresh){const el=fresh.isConnected?fresh:fresh.id&&document.getElementById(fresh.id);if(el)el.focus()}spySoon()}
// A link, or a form that asks (method get). The newest wins. The address follows, unless `live-address="off"`; going back loads that page again.
let asking;
async function visit(el,url,how){if(asking)asking.abort();const mine=asking=new AbortController();el.setAttribute("aria-busy","true");
try{const r=await fetch(url,{headers:{"x-live":"1"},credentials:"same-origin",signal:mine.signal}),all=pieces(await r.text());if(asking!==mine)return;
if(!all.length){location.assign(url);return}
if(el.getAttribute("live-address")!=="off"&&url!==location.href){history.replaceState({live:1},"");history[how]({live:1},"",url)}putAll(all)}
catch(x){if(asking===mine)location.assign(url)}finally{el.removeAttribute("aria-busy")}}
addEventListener("popstate",e=>{if(e.state&&e.state.live)location.reload()});
document.addEventListener("click",e=>{const a=e.target&&e.target.closest&&e.target.closest('a[live="parts"]');
if(!a||e.defaultPrevented||e.button||e.ctrlKey||e.metaKey||e.shiftKey||e.altKey||a.hasAttribute("download")||(a.target&&a.target!=="_self")||!same(a.href))return;
e.preventDefault();visit(a,a.href,"pushState")});
const asks=f=>f&&f.getAttribute("live")==="parts"&&(f.getAttribute("method")||"get").toLowerCase()==="get";
function search(f,sub,how){const to=same(sub&&sub.hasAttribute("formaction")?sub.formAction:f.action);if(!to)return;const u=new URL(to);u.hash="";
u.search=new URLSearchParams([...new FormData(f,sub||undefined)].filter(p=>typeof p[1]==="string"));visit(f,u.href,how)}
document.addEventListener("input",e=>{const f=e.target&&e.target.form;if(asks(f)&&f.hasAttribute("live-auto")){clearTimeout(f.__asks);f.__asks=setTimeout(()=>{if(f.isConnected)search(f,null,"replaceState")},150)}});
// `live-auto`: sent whenever one of its fields changes; what changes while it is being sent goes next.
document.addEventListener("change",e=>{const f=e.target&&e.target.form;if(f&&f.hasAttribute("live")&&f.hasAttribute("live-auto")&&!asks(f))f.requestSubmit()});
document.addEventListener("submit",async e=>{const f=e.target;if(!(f instanceof HTMLFormElement)||!f.hasAttribute("live"))return;e.preventDefault();if(asks(f)){clearTimeout(f.__asks);search(f,e.submitter,"pushState");return}
const auto=f.hasAttribute("live-auto");if(f.__busy){f.__again=auto;return}f.__busy=true;let sent=false;
const sub=e.submitter||null,attr=n=>sub&&sub.hasAttribute(n)?sub.getAttribute(n):f.getAttribute(n);
const action=sub&&sub.hasAttribute("formaction")?sub.formAction:f.action,method=((sub&&sub.getAttribute("formmethod"))||f.getAttribute("method")||"post").toUpperCase();
const mode=f.getAttribute("live")||"json",fd=new FormData(f,sub||undefined),headers={};let body;
if(mode==="multipart")body=fd;else if(mode==="text"){const v=[...fd.values()].find(x=>typeof x==="string");body=v===undefined?"":v;headers["content-type"]="text/plain; charset=utf-8"}
else if(mode==="parts"){headers["x-live"]="1";if((sub&&sub.getAttribute("formenctype")||f.enctype)==="multipart/form-data")body=fd;else body=new URLSearchParams([...fd].map(([k,v])=>[k,typeof v==="string"?v:v.name]))}
else{const o={};for(const[k,v]of fd)if(typeof v==="string")o[k]=v===""?null:v;body=JSON.stringify({...o,...hashed(f)});headers["content-type"]="application/json"}
const btns=[...f.querySelectorAll("button,input[type=submit]")];btns.forEach(b=>b.disabled=true);if(f.querySelector("[live-error]"))say(f,"");
try{let r=await fetch(action,{method,headers,body,credentials:"same-origin"});let text=await r.text();
if(mode==="parts"){const all=pieces(text);if(!all.length){if(!r.ok)say(f,/html/.test(r.headers.get("content-type"))?r.status+" "+r.statusText:why(text,r));else{sent=true;go(r.redirected?same(r.url):null)}return}
const inside=all.some(t=>{const el=document.getElementById(t.getAttribute("live-to"));return el&&el.contains(f)});putAll(all);if(!r.ok)return;sent=true;
if(!f.__again){if(auto&&!inside)keep(f);else f.reset()}shut(f);return}
if(!r.ok){say(f,why(text,r));return}
const pk=f.getAttribute("live-passkey");
if(pk!==null){if(!window.PublicKeyCredential||!navigator.credentials){say(f,"this browser has no passkeys");return}
const kind=/^(signup|create|register)$/.test(pk)?"create":"get";let answer;
try{answer=await passkey(kind,JSON.parse(text))}catch(x){say(f,closed(x));return}
const o=hashed(f);for(const[k,v]of fd)if(typeof v==="string"&&v!=="")o[k]=v;
const finish=f.getAttribute("live-finish")||action.replace(/\/begin(?=$|\?)/,"/finish");
r=await fetch(finish,{method:"POST",headers:{"content-type":"application/json"},body:JSON.stringify({...o,...answer}),credentials:"same-origin"});text=await r.text();
if(!r.ok){say(f,why(text,r));return}
const next=f.getAttribute("live-next");if(next!==null){const nu=same(next);if(!nu){say(f,"live-next is not on this site");return}let d={};try{d=JSON.parse(text)||{}}catch(x){}
while(d.request&&d.done!==true){if(typeof d.message==="string")say(f,d.message);let more;
try{more=await passkey("get",d.request)}catch(x){say(f,closed(x));return}
r=await fetch(nu,{method:"POST",headers:{"content-type":"application/json"},body:JSON.stringify({...o,...more}),credentials:"same-origin"});text=await r.text();
if(!r.ok){say(f,why(text,r));return}try{d=JSON.parse(text)||{}}catch(x){d={}}}
if(d.done===false){say(f,typeof d.message==="string"?d.message:"not finished yet");return}}}
sent=true;let data={};try{data=JSON.parse(text)||{}}catch(x){}
const val=k=>data[k]==null?"":String(data[k]);
// `live-show="id"`: that element shows what the server answered, each `live-value="key"` in it one value. For what is seen once and belongs in no address.
const show=attr("live-show"),box=show&&document.getElementById(show);if(box){for(const el of box.querySelectorAll("[live-value]"))el.textContent=val(el.getAttribute("live-value"));box.hidden=false}
// `live-refresh="id id"`: these parts load again (from their `live-src`) instead of the page.
const after=sub&&["live-refresh","live-done","live-then"].some(n=>sub.hasAttribute(n))?sub:f,parts=after.getAttribute("live-refresh");if(parts!==null){if(auto)keep(f);else f.reset();shut(f);for(const id of parts.split(/\s+/)){const el=id&&document.getElementById(id);if(el&&el.hasAttribute("live-src"))refresh(el)}return}
const done=after.getAttribute("live-done");if(done!==null){go(same(done));return}
const then=after.getAttribute("live-then");if(box&&!then){f.reset();return}if(!then){location.reload();return}
const whole=/^\{(\w+)\}$/.exec(then);
go(same(whole?val(whole[1]):then.replace(/\{(\w+)\}/g,(_,k)=>encodeURIComponent(val(k)))))}
catch(x){say(f,"could not reach the server")}finally{btns.forEach(b=>b.disabled=false);f.__busy=false;
const again=f.__again;f.__again=false;if(auto&&!sent)f.reset();else if(again)f.requestSubmit()}});
function app(root){if(root.__app)return;root.__app=1;let ws,v=0,delay=500,seq=0,acked=0;const timers=new Map(),lastN=new WeakMap();
const at=p=>{let n=root;for(const i of p)n=n&&n.childNodes[i];return n};
const sync=el=>{const t=el.tagName;if(el===document.activeElement&&(lastN.get(el)||0)>acked)return;if((t==="INPUT"||t==="TEXTAREA")&&el.type!=="checkbox"&&el.type!=="radio"&&el.hasAttribute("value"))el.value=el.getAttribute("value");if(t==="INPUT")el.checked=el.hasAttribute("checked");if(t==="OPTION")el.selected=el.hasAttribute("selected")};
const build=x=>{if(typeof x==="string")return document.createTextNode(x);const el=document.createElement(x[0]);for(const[k,a]of x[1])el.setAttribute(k,a);for(const c of x[2])el.appendChild(build(c));sync(el);return el};
const apply=ops=>{for(const o of ops){const n=at(o[1]);if(!n)return false;const k=o[0];
if(k==="t"){if(n.nodeType!==3)return false;n.data=o[2];const p=n.parentNode;if(p&&p.tagName==="TEXTAREA"&&!(p===document.activeElement&&(lastN.get(p)||0)>acked))p.value=o[2]}
else if(k==="r"){if(n===root)return false;n.replaceWith(build(o[2]))}
else if(k==="a"){if(n.nodeType!==1||n===root)return false;if(o[3]===null)n.removeAttribute(o[2]);else n.setAttribute(o[2],o[3]);sync(n)}
else if(k==="p")for(const c of o[2])n.appendChild(build(c));
else if(k==="x"){while(n.childNodes.length>o[2])n.lastChild.remove()}
else if(k==="k"){const old=[...n.childNodes];n.replaceChildren(...o[2].map(s=>typeof s==="number"?old[s]:build(s)))}else return false}return true};
const note=t=>{let el=root.previousElementSibling;if(!el||!el.hasAttribute("live-note")){if(!t)return;el=document.createElement("p");el.className="live-error";el.setAttribute("live-note","");el.setAttribute("role","alert");root.before(el)}el.textContent=t;el.hidden=!t};
const send=m=>{if(ws&&ws.readyState===1)ws.send(JSON.stringify(m))};
const connect=()=>{const u=new URL(location.href);u.protocol=u.protocol==="https:"?"wss:":"ws:";u.hash="";ws=new WebSocket(u.href);
ws.onopen=()=>{delay=500;root.removeAttribute("live-offline");note("")};
ws.onmessage=e=>{let m;try{m=JSON.parse(e.data)}catch(x){return}
if(typeof m.ack==="number")acked=m.ack;
if(m.t==="full"){v=m.v;root.replaceChildren(...m.c.map(build));note("")}
else if(m.t==="patch"){if(m.from!==v||!apply(m.ops)){send({t:"resync"});return}v=m.v;note("")}
else if(m.t==="reload")location.reload();else if(m.t==="error")note(m.text)};
ws.onclose=()=>{root.setAttribute("live-offline","");setTimeout(connect,delay);delay=Math.min(delay*2,10000)}};
const fire=(e,el,name,id)=>{let x;
if(name==="submit"||(name==="click"&&(el.tagName==="A"||el.tagName==="BUTTON")))e.preventDefault();
if(name==="input"||name==="change")x=el.type==="checkbox"||el.type==="radio"?(el.checked?"true":"false"):String(el.value);
else if(name==="keydown"||name==="keyup")x=e.key;
else if(name==="submit"){x={};for(const[k,a]of new FormData(el,e.submitter||undefined))if(typeof a==="string")x[k]=a}
const m={t:"ev",v,id:+id,n:++seq};if(x!==undefined)m.x=x;lastN.set(el,seq);const d=+(el.getAttribute("live-debounce")||0);
if(d>0){clearTimeout(timers.get(el));timers.set(el,setTimeout(()=>send(m),d))}else send(m)};
const still=new Set(["focus","blur","mouseenter","mouseleave"]);
for(const name of["click","dblclick","focus","blur","mouseenter","mouseleave","input","change","keydown","keyup","submit"])root.addEventListener(name,e=>{let el=e.target;
while(el&&el!==root){if(el.nodeType===1){const on=" "+(el.getAttribute("live-on")||"")+" ",i=on.indexOf(" "+name+":");if(i>=0){fire(e,el,name,on.slice(i+name.length+2,on.indexOf(" ",i+1)));return}}if(still.has(name))return;el=el.parentNode}},true);
connect()}
const scanApps=()=>document.querySelectorAll("[live-app]").forEach(app);
function begin(){scan();scanApps();document.querySelectorAll("[live-spy] [aria-current=page]").forEach(inView)}
if(document.readyState==="loading")document.addEventListener("DOMContentLoaded",begin);else begin()
new MutationObserver(scan).observe(document.documentElement,{childList:true,subtree:true});
})();