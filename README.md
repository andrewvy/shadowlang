# Shadowlang

[![CI](https://github.com/andrewvy/shadowlang/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/andrewvy/shadowlang/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

A prototype agent-native language where the codebase is a live, content-addressed graph of typed definitions. Source control, deployment, permissioning, and observable modifications are all language features.

**Shadowlang is not a general-purpose programming language.** It is a language and runtime for building web applications: routes, pages, live views, typed tables and background jobs are built in, and the runtime serves them.

Code lives in a store of definitions kept by hash, not in files. Every function's type says what it does to the outside world, and environments grant those effects. Shipping a version means moving a signed pointer, and every deploy shows exactly what the new code can do that the old code couldn't. On a strict environment, that change waits for a person to approve it with their own passkey or security key. Agents and people work on the same codebase under those rules.

Shadowlang borrows code-by-hash from Unison and builds on decades of work on effect systems. What it adds is one system that owns the code, the permissions, the data and the deploy, so those pieces can check each other.

## A taste

Write a function and add it to the codebase:

```shadow
fn greet(name: Text): Text {
  "Hello, ${name}!"
}
```

```sh
shadow edit hello.shd
shadow run greet Ada
```

```
patch #f4ff607f41  #470e0c68ba -> #86b0fdce39
  + greet  #c1ec180f44
Hello, Ada!
```

`shadow edit` didn't save a file. It typechecked the definitions and stored each one under a hash of its content. `greet` is just a name that points at `#c1ec180f44`, so renaming it never breaks anything, and the file is now only scratch paper.

**Effects are in the type.** Anything that touches the outside world says so after the `/`, and the checker holds you to it:

```shadow
fn notes.add(id: Text, body: Text): Text / {Db, Log} {
  Db.put("note:${id}", body);
  Log.info("saved note ${id}");
  "saved ${id}"
}

test notesRoundTrip {
  let _ = notes.add("1", "buy milk");
  Db.get("note:1") == Some("buy milk")
}
```

Tests are cached by hash. When nothing a test reaches has changed, it doesn't run again.

Effects are the permission system. A function can do only what its type says, a caller's type includes the effects of everything it calls, and the checker refuses anything undeclared. You can tell what code is able to do from its signature, without reading its body.

**Network access names the destination.** Code never gets "the internet". It names each service it talks to with an `origin`, and the origin is part of the effect:

```shadow
origin Stripe = "https://api.stripe.com"

fn billing.charge(id: Text): Result<Response, HttpFailure> / {Http<Stripe>, Log} {
  Log.info("charging ${id}");
  Http.read(Stripe, Request.get("/v1/charges/${id}"))
}
```

`Http.read` can reach only that origin, and it refuses a path like `//evil.example` that would leave it. An environment grants `Http<https://api.stripe.com>`, not all of `Http`. An address known only as the program runs (a webhook a user registered) is `Net<public>`: any public address, never the server's own network. Storage narrows the same way: `Db<todos>` is one table, and `Objects<uploads/>` is one folder of files.

**Changing code never leaves a red build.** Give a function a second parameter, and its callers keep calling the old version by its hash until you update them:

```
patch #06a6e9892a  #f5ba15fdfb -> #d30d0c5166
  ~ math.square  #bf1e019c9f -> #2a455c91a2
  ! todo sumOfSquares still uses the old version: sumOfSquares: math.square takes 2 argument(s) but was given 1
```

**Shipping is a pointer move.** An environment maps routes to functions and grants effects. `promote` runs the tests, works out each route's effects, and moves the pointer. A running server picks up each new version within a second, and `shadow rollback prod` moves the pointer back in one write:

```sh
shadow env create prod --grant Db,Log --route "POST /notes/:id=notes.add"
shadow promote prod
shadow serve prod --port 8080 &
curl -X POST localhost:8080/notes/1 -d "buy milk"     # saved 1
```

**Every deploy is a diff of what the code can do.** Suppose an agent changes one line and points `Stripe` at another host. The patch lists every function that the change reaches. Then `promote` shows the permissions each route gains and loses, and stops:

```
patch #8f26ccfc57  #3ebf55b565 -> #1f5f34fad8
  ~ Stripe  #4af9d5f788 -> #d97129165c
  ↻ billing.charge  #d52ea37548 -> #6d1d02dc3c  (dependency changed)

promote prod: #3ebf55b565 -> #1f5f34fad8
  effects GET /charge/:id: {Http<https://stripe-api.example.net>, Log}  (+Http<https://stripe-api.example.net> -Http<https://api.stripe.com>)
  BLOCKED (1):
    - GET /charge/:id needs Http<https://stripe-api.example.net>, which prod does not grant
```

A new effect is caught the same way. If the agent makes `notes.add` post to a chat webhook with `Http.send`, `prod` refuses `+Net<https://chat.example>`, and promote warns that the effect can't be undone.

On a strict environment, that waits for a person, who approves the version and its new grant together. The agent can type any name it likes, but it can't touch your security key. You approve the exact change from your own device, and the approval names the code, the routes and the new host or effect. That diff is short enough to read, and it is the whole of what you need to check.

## What else it's like

- **Errors read like rustc's,** with the exact span, a `help:` line and the fix as code. They know common habits from TypeScript, Python and Rust (`return`, `elif`, `null`, `'quotes'`) and tell you what to write instead. `shadow fix` applies the safe fixes.
- **Typed holes.** Write `?describe` where you haven't decided yet. It typechecks as whatever it needs to be, and promote refuses to ship it.
- **Data that outlives a deploy.** `table todos: Table<Text, Todo>` keeps typed rows. Changing the row type means declaring a migration, and rollback keeps working: a field the older version has no room for comes back when you go forward again.
- **Web pages without a JavaScript build.** Markup is a typed `Html` value that is always escaped. Live views run The Elm Architecture on the server: `init`, `update`, `view`, and typed messages from `on:click={Add}`.
- **Find code by what it does,** not by file: `shadow find ': Text -> Option<Note>'` (by type), `'!Net'` (what can change things elsewhere), `'GET /notes/42'` (what a route reaches).
- **Branches are sets of changes.** `shadow pick` takes one change to another branch and `shadow back-out` takes one back. There are never text-merge conflicts.
- **Libraries are pinned by hash** and re-checked on install. A library may only perform the effects its pin allows.
- **Docs are values.** A `///` comment is stored by hash beside the definition it describes, its `[name]` links are checked and follow renames, and `shadow doc` and editor hovers read it.
- **Built for agents:** `shadow mcp` serves the same graph queries, edits and checks to any MCP client, and `shadow lsp` drives the VS Code extension in `editors/vscode`.

## Get started

Install `shadow` from the binaries CI builds for Linux (x86_64), macOS (Apple Silicon) and Windows (x86_64):

```sh
curl -fsSL https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.sh | sh
mkdir my-first-shadow && cd my-first-shadow && shadow init
```

On Windows, in PowerShell: `irm https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.ps1 | iex`. Anywhere else, build it with Rust ([rustup.rs](https://rustup.rs)): `cargo install --locked --git https://github.com/andrewvy/shadowlang shadow-cli`.

Then follow the **[getting-started guide](docs/getting-started.md)**. It goes from hello world to a web API with tables, live pages, approvals and rollback in about an hour. In a clone of this repository, `bash examples/demo.sh` runs the whole loop in one go.

## More docs

- [docs/getting-started.md](docs/getting-started.md): the guide, with a cheat sheet at the end
- [docs/compatibility.md](docs/compatibility.md): what will stay the same from 1.0 on
- [docs/storage.md](docs/storage.md): how a store keeps code, on disk or in a bucket
- [rust/README.md](rust/README.md): the Rust workspace, its crates and how to run the tests
- [editors/vscode/README.md](editors/vscode/README.md): the VS Code extension

## Status

Shadowlang is a prototype under rapid development, and breaking changes are expected until 1.0. From then on, [what works keeps working](docs/compatibility.md). The toolchain is written in Rust, and code runs as bytecode compiled from each hash. What it can't do yet is listed at the end of the guide, under [Limits of the prototype](docs/getting-started.md#limits-of-the-prototype). There is no built-in email or payments effect: those are libraries, an effect plus a handler per provider built on `Http.send`.

## Contributing

Issues and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers setting up, running the tests and the commit conventions. Please report security problems privately, as described in [SECURITY.md](SECURITY.md).

## License

Shadowlang is released under the [MIT License](LICENSE).
