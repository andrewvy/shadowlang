# Shadowlang in Rust

The Rust workspace is Shadowlang: the `shadow` command, its language server, MCP
server, HTTP runtime, and the code store service a Hub serves projects with. A
golden corpus (`corpus/`, below) pins its observable behaviour.

Stores written by earlier versions read and check unchanged: `sh1_` hashes, the
store layout and the Hub API are stable. New code is written with `sh2_`
hashes (all 256 bits of SHA-256), and `shadow store rehash` moves an existing
store over.

## Build and install

    cargo build --release -p shadow-cli          # target/release/shadow
    cargo install --path crates/shadow-cli       # or put shadow on your PATH

From the repository root, `bin/shadow` (`bin\shadow.cmd` on Windows) runs shadow
for this checkout without compiling it when it can (see below), and otherwise builds
it with the `quick` profile: optimized like release but without link-time
optimization, and incremental, so after an edit in `shadow-runtime` it relinks in
about 9 seconds instead of about 5 minutes (4 cores). Release builds (`--release`)
are for what ships, such as CI's binaries.

## Fast edit, build, test

Measured on 4 cores (Linux), editing one function in a crate and rebuilding:

| | before | now |
| --- | --- | --- |
| Rebuild `shadow` (debug) after a `shadow-runtime` edit | 9.1 s | 7.5 s |
| Rebuild `shadow-server`'s tests after a `shadow-runtime` edit | 29.5 s | 5.8 s |
| Rebuild `shadow-server`'s tests after a `shadow-core` edit | 33.1 s | 8.0 s |
| Rebuild `bin/shadow`'s binary after a `shadow-runtime` edit | 313 s (release) | 9 s (`quick`) |
| Clean build of every test | over 46 GB, ran out of disk | 148 s, 7.5 GB |

What did it:
- Debug info is line tables only (`[profile.dev]` in `Cargo.toml`): file:line in panics and
  backtraces, half the link time and disk. `CARGO_PROFILE_DEV_DEBUG=2` for a debugger.
- Each crate's integration tests are one test binary, `tests/it/main.rs` with a module per
  file, so a change links one program per crate instead of one per file (123 binaries are
  now 28). A test file that changes process-wide state (`set_write_version`, environment
  variables, the working directory) stays a binary of its own next to `tests/it/`, since
  the tests in one binary share a process. Add new test files to `tests/it/` and list them
  in its `main.rs`.
- Run one crate's tests while you work: `cargo test -p shadow-runtime`, or
  `cargo nextest run -p shadow-runtime` (CI's runner). The whole suite is for CI.
- CI treats compiler warnings and clippy lints as errors and checks formatting, so any of them
  fails the pull request. `cargo fmt --all` formats (`rustfmt.toml`: wide lines, 160 columns),
  and `cargo clippy -p <crate> --all-targets` shows a crate's lints. Where a lint is wrong for
  the code, say why with `#[expect(clippy::<lint>, reason = "...")]`.

Tried and left out: mold (no faster than the default rust-lld here) and opt-level 1 for
local builds (tests run 3x faster, but a clean build took 302 s instead of 100 s and an
edit 29 s instead of 2 s; CI uses it, since it builds once and runs everything).

### WebAssembly

The checker, the interpreter with tables in memory, and the language server also compile for
`wasm32-wasip1`, so Shadowlang can run in a browser. There is one thread there, no socket and no
bucket: those parts are left out with `cfg(target_family = "wasm")`. CI lints that build; to try it,
`cargo check --target wasm32-wasip1 -p shadow-lsp -p shadow-libs`.

### Running `shadow` fast in scripts

- `shadow save a.shd b.shd docs/intro.md` makes one edit per file, in order, in one process:
  ending where running `shadow save` once per file ends, without starting a
  process and loading the workspace each time. The first file that fails stops it (the files
  before it stay saved). `libs/test.sh` loads its files this way.
- `SHADOW_TIMING=1` prints where a command's time went to stderr: process start and opening the
  workspace, the command, how many store reads and writes it made, and the total.
- `shadow` keeps the std it builds in the user's cache folder (`SHADOW_CACHE_DIR`, else
  `~/.cache/shadowlang`, `~/Library/Caches/shadowlang` or `%LOCALAPPDATA%\shadowlang`), so
  `shadow init` doesn't build std from source in each new workspace. `SHADOW_NO_CACHE=1` turns
  it off.

## Releases

CI (`.github/workflows/ci.yml`) only tests. Binaries come from the Release action
(`.github/workflows/release.yml`), which tags main's newest commit and builds `shadow` for Linux
(x86_64 and ARM64, with glibc 2.28 or newer), Windows x86_64 and macOS on Apple Silicon (elsewhere,
build from source). Run it whenever
someone needs a build of what is on main, from the Actions page or with:

    gh api -X POST repos/andrewvy/shadowlang/actions/workflows/release.yml/dispatches -f ref=main

Each run makes the next build of the version in `rust/Cargo.toml`: `v0.6.0-pre.1`, `v0.6.0-pre.2`
and so on, which `shadow version` says too. With `-f 'inputs[final]=true'` it makes `v0.6.0`
itself; then the version has to go up before the next release
([corpus/README.md](corpus/README.md) says what goes with that).

A binary can be fetched as soon as it is built, Linux first. Once all are there and
CI's tests of that commit have passed, the release becomes GitHub's latest. If `rust/` is the same
as in the newest release, a run only builds the binaries that release lacks.

    scripts/fetch-shadow.sh [<commit>]     # prints the path of the binary for HEAD (or <commit>)
    scripts\fetch-shadow.ps1 [-Commit <c>] # the same on Windows

The binary depends on nothing outside `rust/`, so both find the release that was built from the
same `rust/` folder, by its git tree hash (`git rev-parse <commit>:rust`), for any commit on any
branch. Both need `git` and a signed-in `gh`, and keep binaries in a cache shared by every checkout
and worktree (`$SHADOW_BIN_CACHE`, else `%LOCALAPPDATA%\shadowlang\bin` on Windows, else
`~/.cache/shadowlang/bin`). They exit 1 when no release has that `rust/`. A binary is used only if
it checks out against its own run on main, which a write token can't fake: it was uploaded by
`github-actions[bot]`, its label names a run of `release.yml` on main, and that run's successful
`Build <target>` job printed this `rust/` tree and the binary's SHA-256 in the log GitHub keeps for
it (`shadow-build tree=... file=... sha256=...`). So a release made by hand or by a branch's edited
workflow is refused, and so is a real build of another `rust/` tree. (A signing key kept in Actions
would be readable from any branch, so the build log stands in for a signature. Whoever can push to
main can still publish anything.) Job logs are kept 90 days; after that a binary stops checking out,
and the next run of the Release action on that `rust/` builds it again. Until 0.6.0-pre.1, CI
published every push to main as `shadow-<first 16 hex digits of the tree hash>`; both scripts
still find those.

`bin/shadow` uses the released binary whenever `rust/` has no uncommitted or untracked
changes and a release has it, and builds from source otherwise. `SHADOW_BUILD=1` makes it always
build; `SHADOW_NO_BUILD=1` makes it fail instead of building. A released binary can't run
`shadow hub fly`, which copies the Rust source the binary was built from: build from
source for that.

## CI's tests

CI runs the tests with [cargo-nextest](https://nexte.st) (`rust/.config/nextest.toml`,
profile `ci`) and a Postgres server, so the Postgres driver's tests run too. Compiling is most of a
run, so only the dependencies, the checker and the interpreter are optimized
(`rust/.config/ci.toml`). A pull request runs only the tests of the crates it changes and of
the crates that depend on them, plus those whose code reads a changed top-level folder
(`scripts/ci-test-filter.sh`); pushes to main run everything.

CI caches with `Swatinem/rust-cache` (dependencies, saved from main only so pull
requests reuse it and never write a cache main reads) and `sccache` on the GitHub
Actions cache (the workspace's own libraries, so unchanged ones don't
recompile; GitHub keeps a pull request's entries to that pull request).

## Layout

| Path | What it is |
| --- | --- |
| `crates/shadow-core` | Canonical JSON, versioned hashes (`sh2_` written, `sh1_` read), `stripNames`/`defKey`, content-address checks, the file store, the stored AST types |
| `crates/shadow-store` | The store interface; memory, directory and bucket stores (S3, R2, GCS and other S3-compatible services) with SigV4; the local cache; format 2 (code in zstd packs, namespaces as changes: see `docs/storage.md`); the store check |
| `crates/shadow-lang` | The front end: lexer, parser, name resolution, typechecker, label checks, lints, printer and diagnostics |
| `crates/shadow-codebase` | Definitions by hash, namespaces, branches, and edits: resolve, check, lint and hash a patch, propagate it to dependents, move a branch by compare-and-swap; change sets (`changes.rs`: commuting changes, pick, back-out, held conflicts) |
| `crates/shadow-runtime` | The tier 1 bytecode compiler (`compile.rs`, on by default) and the evaluator it falls back to (in coroutines), jets, builtins, effect handlers, typed tables in the store, promote/rollback table checks. `live/` is the script of every page, in Shadowlang: `data/live.js` is made from it (`LIVE_SCRIPT=write cargo test -p shadow-libs --test it live_script`) |
| `crates/shadow-deploy` | Keys, SSHSIG, passkeys, the trust log, Hub records, environments (promote, configure, rollback, approvals, evidence), upkeep, deployment files |
| `crates/shadow-server` | The HTTP runtime: follows an environment's pointer, live views, events, pull and keep, migrate on swap, TLS |
| `crates/shadow-libs` | Libraries: the standard library (its source is `crates/shadow-libs/std/`), registries, publish, fetch, verify, pin, upgrade, remove |
| `crates/shadow-db` | Typed tables in a SQL database: the driver interface (typed statements; each driver writes its own SQL), one column per field, migrate on swap (no database code of its own) |
| `crates/shadow-db-sqlite` | The SQLite driver (its own SQLite build) |
| `crates/shadow-db-postgres` | The Postgres driver: written in Shadowlang (`crates/shadow-libs/libs/postgres`: the wire protocol, and the SQL for every statement the engine asks for), run in a sandbox of its own over a pool of connections |
| `crates/shadow-tools` | Search (names, types, effects, routes) and the workbench: scratch files of definitions saved back with per-definition version guards |
| `crates/shadow-lsp` | The language server (`shadow lsp`) the VS Code extension in `editors/vscode` talks to |
| `crates/shadow-mcp` | The MCP server for agents (`shadow mcp`) |
| `crates/shadow-codestore` | A Shadowlang code store's own rules, served over HTTP: a guarded store (hub-signed records that never go backwards, tokens limited to environments, a bucket lease with an in-memory copy, one bucket per environment), the passkey checks for approvals, environment calls and upkeep run next to the bucket, packs, and the watch stream servers follow. The generic `CodeStore` effect (`shadow serve --code-store`) and the single-project `shadow hub serve` run it. Its host (`tenancy::StoreHost`) serves many stores in one process behind `CodeStore`, spread over machines by lease, with usage per owner, the checks of a store's own bucket (`CodeStore.bucket`) and the sealed control state; the program in front (such as Shadow Hub) keeps which stores there are and where |
| `crates/shadow-cli` | The `shadow` binary |
| `crates/shadow-bench` | Store benchmarks: a sample codebase (`bench/bugboard.shd`, or `SHADOW_BENCH_FILES`) through a slow store (`--latency 0,20,100 --format 1,2`), files vs SQLite vs packs on local disk (`local`), and a fake Hub with and without pack endpoints (`hub`) |
| `corpus/` | The golden corpus, frozen (see `corpus/README.md`) |

## The golden corpus

`corpus/` holds the recorded output for hand-picked and seeded inputs: hashes of
tricky values, whole stores, syntax trees and errors, edits, rendered
diagnostics, evaluation results, signatures, a served HTTP session, and
command-line and MCP sessions. `cargo test` checks that the toolchain reproduces
every one of them. They are never regenerated: a difference means a change in
behaviour that existing stores and signatures depend on. `corpus/README.md`
lists each file and the test that reads it.

## Tests

    cargo test --workspace          # everything, including servers, Hubs and fake buckets in-process
    cargo fmt --all --check
    cargo clippy --workspace --all-targets
    cargo check --target x86_64-pc-windows-gnu   # Windows build check from Linux (needs mingw-w64)

## Commands

`shadow help all` lists every command. A few:

    shadow store verify [<store dir>]   # every immutable object hashes to its key, every pack to its name
    shadow store upgrade [<dir>|<bucket>]   # format 2: code in packs (docs/storage.md); not for a store a Hub serves
    shadow store repack [<dir>|<bucket>] [--grace 1d]   # one pack; delete what was replaced before the grace period
    shadow store info [<dir>|<bucket>]
    shadow store rehash                 # move this workspace's store to sh2 hashes
    shadow hash [<file>|-]              # content hash of a JSON value
    shadow serve [env] --db sqlite:app.db  # typed tables in SQLite (or SHADOW_DB)
    shadow gc [env] [--dry-run] [--events 7d] [--files 1d] [--db <url>]
    shadow find "Text -> Option<Note>" | "!Net" | "GET /links/42" | notes.add
    shadow scratch notes.add notes.show --out wb.shd   # or --find <query>, --callers <name>
    shadow save wb.shd
    shadow lib publish acme/text 1.0.0 --registry ../registry   # or SHADOW_REGISTRY
    shadow lib add acme/text --allow Log                       # also ls, show, diff, upgrade, remove, test, verify, search
    shadow hub serve [--dir <hub dir>] [--port 7070] [--objects s3://..] [--env-objects prod=..]   # this workspace's store without --dir
    shadow hub token --dir <hub dir> agent:bot --scopes write [--env dev]
    shadow hub check s3://bucket/prefix
    shadow hub login hub.example.com                      # `shadow help hub` lists the rest

App data is moving to SQLite next to the server by default, with Postgres by
choice and nothing in the Hub.

Databases written by earlier versions are served. A table that one of them kept
with other columns is rewritten when a server prepares it, and from then on that
version can't read it. Drivers are built in and chosen by URL scheme;
SHADOW_DB_DRIVER (an old way to load a driver from a file, pinned by sha256) is
refused rather than ignored.

