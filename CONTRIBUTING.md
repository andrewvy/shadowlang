# Contributing to Shadowlang

Thanks for your interest in Shadowlang. It is a prototype under rapid development, so breaking
changes are expected and welcome when they make the language better. Before you start on
something large, open an issue so we can agree on the approach first.

## Setting up

You need git, a Rust toolchain ([rustup.rs](https://rustup.rs)) and, to use the prebuilt
binaries, the [GitHub CLI](https://cli.github.com) signed in (`gh auth login`).

```sh
git clone https://github.com/andrewvy/shadowlang && cd shadowlang
bin/shadow version            # bin\shadow.cmd on Windows
```

`bin/shadow` runs the `shadow` binary for your checkout. When `rust/` has no local changes it
downloads the release that was built from exactly that `rust/` folder, so nothing compiles. When
there is none, or once you change Rust code, it builds from source with the `quick` profile, which
rebuilds in seconds.

If you only change `.shd` code or docs, you never need to compile Rust.

## Repository layout

| Path | What it is |
| --- | --- |
| `rust/` | The toolchain: the `shadow` command, runtime, language server, MCP server ([rust/README.md](rust/README.md)) |
| `libs/` | The blessed `shadowlang/*` libraries: which releases CI tests against, and apps that use them. Their source is in their projects on the Hub ([libs/README.md](libs/README.md)) |
| `docs/` | The getting-started guide and reference docs |
| `examples/` | The example app, the tutorial files and an end-to-end demo (`examples/demo.sh`) |
| `editors/vscode/` | The VS Code extension |
| `bench/` | Programs the benchmarks run |
| `scripts/` | Installing and fetching released binaries, and CI helpers |

## Tests

Run the tests of the crates you change, and let CI run the rest:

```sh
cd rust
cargo test -p shadow-runtime          # or: cargo nextest run -p shadow-runtime
```

New integration tests go in the crate's `tests/it/` folder and are listed in its `main.rs`
(see "Fast edit, build, test" in [rust/README.md](rust/README.md)). `libs/test.sh` tests
the libraries with your build.

CI runs every test on each pull request, and fails it on a compiler warning, a clippy lint or
unformatted code. Before you push:

```sh
cd rust
cargo fmt --all
cargo clippy -p shadow-runtime --all-targets
```

## What 1.x keeps

[docs/compatibility.md](docs/compatibility.md) says what will not change once 1.0 is out. Two tests in
`shadow-cli` hold every build to it, today for the version that is being made: one plays an app's
saved story, the other goes through a list of all there is
([rust/corpus/README.md](rust/corpus/README.md) says how to write them again until 1.0).

Some changes break the promise although they look like additions:

- a new constructor or field in a public type of std or in a built-in type: a `match` on it, or code
  that makes one, stops compiling. A new way for a request to fail goes into
  `Unreachable`, with a text;
- an `Eq`, `Order`, `Hash`, `Encode` or `Decode` of its own for a type of std that went by its
  structure: all code follows it, and compares or writes the type another way;
- a lint in the group `correctness`: it refuses code;
- a word that becomes reserved;
- another form of a column, a stored record or a hash. A part of a record that readers may not leave
  out raises its `v`, so that older versions stop there instead of guessing;
- a lower limit or a higher step price;
- a change to a std function, unless it fixes something the docs say. Give the better one a new name.

What is only new needs no change to the list or the story. A release writes both for its number, and
from 1.0 on std's hash belongs to its number too.

## Commits and pull requests

We use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/). Every commit
subject and every pull request title looks like:

```
<type>(<optional scope>): <what changes, in the imperative>
```

| Type | For |
| --- | --- |
| `feat` | A new feature for users of the language, CLI or libraries |
| `fix` | A bug fix |
| `docs` | Documentation only |
| `refactor` | A code change that neither fixes a bug nor adds a feature |
| `perf` | A performance improvement |
| `test` | Adding or fixing tests |
| `build` | The build system or dependencies |
| `ci` | CI configuration and scripts |
| `chore` | Anything else that doesn't change what ships |
| `style` | Formatting only |
| `revert` | Reverting an earlier commit |

The scope is optional and names the area, such as a crate without its `shadow-` prefix or a
library: `fix(runtime): ...`, `feat(lsp): ...`, `docs(guide): ...`. Mark a breaking change with
`!` after the type or scope (`feat(store)!: ...`) and explain it in a `BREAKING CHANGE:` footer.

Examples:

```
feat(http): answer HEAD for every GET route
fix(lsp): keep hover docs after a rename
docs(guide): show origins with UpperCamelCase names
refactor(codebase)!: store namespaces as change lists
```

CI checks the pull request title and each commit in it (merge commits excepted). Pull requests
are squash-merged, so the title becomes the commit on `main`: make it describe the whole change.

A good pull request:

- does one thing, and says why in its description;
- includes tests for new behaviour and for the bug it fixes;
- updates the docs (`docs/getting-started.md`, a library's README) when behaviour users see changes.

## Releases

Nothing builds binaries when a pull request lands. The Release action does, whenever someone needs
a build of what is on main: it tags main's newest commit (`v0.6.0-pre.7`), and builds and publishes
`shadow`. Run it from the Actions page, or as [rust/README.md](rust/README.md#releases) shows.

## Reporting bugs and security issues

Open an issue with the steps to reproduce, what you expected and what happened instead. Please
report security vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
