// How the live script starts: what of the page it hears.
const begin = (first, next) => {
  model = first(); update = next;
  for (const name of ['click', 'reset', 'keydown', 'input', 'change', 'submit']) doc.addEventListener(name, e => heard(name, e));
  doc.addEventListener('visibilitychange', () => { if (!doc.hidden) send('shown'); });
  for (const name of ['focus', 'online']) addEventListener(name, () => send('back')); addEventListener('scroll', () => send('scroll'), { passive: true }); addEventListener('popstate', e => heard('popstate', e));
  const start = () => send('begin');
  if (doc.readyState === 'loading') doc.addEventListener('DOMContentLoaded', start); else start();
  new MutationObserver(() => send('changed')).observe(doc.documentElement, { childList: true, subtree: true });
};
