# Reference corpus (frozen)

These files record Shadowlang's observable behaviour on hand-picked and seeded
inputs. The Rust tests read them and must reproduce them exactly: every hash,
syntax tree, diagnostic, evaluation result, signature and served byte. They are
frozen fixtures: do not edit them to make a test pass. A difference means the
toolchain changed behaviour that existing stores and signatures depend on. When
a change is intended, the test that reads the file says how it differs, case by
case.

| File | What it records | Read by |
| --- | --- | --- |
| `vectors.json` | canonical JSON and `sh1_` hashes of tricky values | shadow-core `tests/corpus.rs` |
| `parse.json` | the parser's output or error for every `.shd` file, test snippet and seeded mutation | shadow-lang `tests/it/parse.rs` |
| `edits.json`, `edits/store/` | resolving, checking, linting, hashing, printing and `shadow fix` on real and mutated sources | shadow-codebase `tests/edits.rs` |
| `render.json` | how diagnostics and `shadow explain` render | shadow-lang `tests/it/render.rs` |
| `runtime.json` | test results, seeded calls, effect calls and fuel | shadow-runtime `tests/it/runtime.rs` |
| `deploy.json` | keys, SSHSIG, passkeys, trust logs and Hub signatures | shadow-deploy `tests/deploy.rs` |
| `envs.json` | stores written while promoting, configuring and rolling back | shadow-deploy `tests/envs.rs` |
| `serve.json` | a scripted HTTP session against a server | shadow-server `tests/it/serve.rs` |
| `sigv4.json` | SigV4 signatures from the S3 client | shadow-store `tests/it/bucket.rs` |
| `stores/tutorial`, `stores/demo` | whole stores: the tutorial and example app (with std), and `examples/demo.sh` | shadow-core `tests/corpus.rs`, shadow-libs `tests/std.rs` |
| `extra/*.shd` | extra sources loaded into `stores/tutorial` | (input of the above) |
| `cli/*.json`, `cli/workbench.shd` | command-line, library and MCP sessions, normalized (work folder as `<work>`) | shadow-cli `tests/reference.rs`, `tests/mcp.rs` |
| `lint_spans.json` | `shadow lint --json` on one file that exercises every expression span | shadow-lang `tests/it/lint_spans.rs` |
| `sealed.json` | values sealed with a known master key | shadow-codestore `tests/it/support.rs` |
| `std/` | an earlier release of the standard library's source | shadow-libs `tests/known_std.rs` |
| `projects/shop/` | a project saved by Shadowlang 0.3.0: its source, its store, and the rows of its environment `live` | shadow-cli `tests/it/saved.rs` |
| `projects/<version>/` | the life of an app on that version: commands, requests and answers (`story.txt`), its source, and the store, database and test keys it left | shadow-cli `tests/it/story.rs` |
| `surface/<version>.txt` | what that version has: built-ins, std, commands, options, ids of errors and lints, and words that can be names | shadow-cli `tests/it/surface.rs` |

The last two hold what [1.x promises](../../docs/compatibility.md). These commands write them for the
version in `rust/Cargo.toml`:

```sh
SHADOW_WRITE_SURFACE=1 cargo test -p shadow-cli --test it what_a_version_had
SHADOW_WRITE_STORY=1 cargo test -p shadow-cli --test it write_the_story
```

- A new number needs both. For the story, first copy the source and `story.txt` of the last version
  into the folder of the new one, and add what has come since. The commands (`$`) and the requests
  (`>`) in it are written by hand, the answers (`<`) by the test. Read them.
- The files of a released version are never written again.
- Until 1.0, a change may break them on purpose. It writes them again, and its title has a `!`.

The trust logs in `deploy.json` and the strict world in `envs.json` were re-signed once, with
regenerated test keys, when their sample principal was renamed (to `human:morgan`). Hashes, key
ids and signatures moved with it; every check, error and state they record is otherwise as frozen.

Data the toolchain embeds as source is edited by hand:
`crates/shadow-lang/data/builtins.json` (the builtin tables),
`crates/shadow-lang/data/diagnostics.json` (the error index and lint texts) and
`crates/shadow-runtime/data/` (the page script, stylesheet and security policy).
The standard library's source is `crates/shadow-libs/std/`.
