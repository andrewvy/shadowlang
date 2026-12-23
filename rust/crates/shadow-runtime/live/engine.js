// What a page's engine (`live-engine`) runs in: a WebAssembly module in a worker, which takes a question as text and gives an
// answer. It has a clock, random numbers and its own memory. The policy that this file is served with lets it fetch the module;
// the module itself can reach nothing but what is listed here.
//
// A module gives `memory`, `room(size)` for where a question goes, `ask(at, size)` for the size of its answer, and `answer()`
// for where that is. It may be made for `wasip1`.
let ask;
const load = async url => {
  const wasm = await WebAssembly.compileStreaming(fetch(url));
  let memory;
  const bytes = () => new Uint8Array(memory.buffer), view = () => new DataView(memory.buffer), text = (at, size) => new TextDecoder().decode(bytes().slice(at, at + size));
  const numbers = (...all) => { for (const [at, n] of all) view().setUint32(at, n, true); return 0; };
  const known = {
    clock_time_get: (which, _, out) => { view().setBigUint64(out, BigInt(Math.round((which ? performance.now() : Date.now()) * 1e6)), true); return 0; },
    random_get: (at, n) => { for (let i = 0; i < n; i += 65536) crypto.getRandomValues(bytes().subarray(at + i, at + Math.min(n, i + 65536))); return 0; },
    environ_sizes_get: (count, size) => numbers([count, 0], [size, 0]),
    environ_get: () => 0,
    // One folder, "/", with nothing in it.
    fd_prestat_get: (fd, out) => fd === 3 ? numbers([out, 0], [out + 4, 1]) : 8,
    fd_prestat_dir_name: (_, at) => { bytes()[at] = 47; return 0; },
    path_create_directory: () => 0,
    path_filestat_get: () => 44,
    path_open: () => 44,
    fd_write: (_, parts, n, out) => {
      let size = 0, said = '';
      for (let i = 0; i < n; i++) { const at = view().getUint32(parts + 8 * i, true), long = view().getUint32(parts + 8 * i + 4, true); said += text(at, long); size += long; }
      console.warn(said);
      return numbers([out, size]);
    },
  };
  const imports = Object.create(null);
  for (const { module, name } of WebAssembly.Module.imports(wasm)) (imports[module] ??= Object.create(null))[name] = Object.hasOwn(known, name) ? known[name] : () => 52;
  const { exports } = await WebAssembly.instantiate(wasm, imports);
  memory = exports.memory;
  exports._initialize?.();
  return question => {
    const q = new TextEncoder().encode(question), at = exports.room(q.length);
    bytes().set(q, at);
    const size = exports.ask(at, q.length);
    return text(exports.answer(), size);
  };
};
onmessage = async ({ data: { url, question } }) => {
  try { ask ??= await load(url); postMessage({ answer: ask(question) }); } catch (e) { postMessage({ broken: String(e?.message ?? e) }); }
};
