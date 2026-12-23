# Shadowlang for VS Code

Navigate and edit a content-addressed Shadowlang codebase. Everything comes from the store through `shadow lsp`, so definitions and references are exact, by hash, and never stale.

## What you get

- **Go to definition and find references** across the whole branch, exact by hash. A local variable never matches a definition with the same name.
- **Each definition is its own document**: `shadow://main/notes/add.shd`. It renders the stored definition with today's names. Save it and the change is a hash-guarded patch.
- **Hover** shows the signature, the hash, who calls it, and which live routes in which environments reach it. Irreversible effects (`Net`, `Declassify`) are flagged.
- **Code lens** on every definition: callers, the tests that reach it (directly or through other code, exact by hash), where it is live, and its hash. On a test: whether it passes and which definitions it exercises.
- **Its own sidebar** (the Shadowlang icon in the activity bar) with four views: *Codebase*, *Branches*, *Environments* and *Requests*. The status bar shows the branch and environment you are on; click either to switch. Another branch brings its files into the folder, as `shadow switch` does.
- **Code, tests and routes apart**: the *Codebase* view has a *Code* section, a *Tests* section and a *Routes* section. Route handlers in *Code* get a globe and list their routes. Each route shows the handler it is pinned to, whether that is still the branch's version, and everything it reaches. Caller counts leave tests out, and in search code ranks ahead of tests.
- **All the controls**, from the views' buttons, right-click menus and the command palette (type "Shadow"):
  - Branches: switch, fork, merge, compare two branches definition by definition, history.
  - Environments: switch, create, edit grants, add or remove routes, check what a promotion would do, promote (with your approval when the policy asks for it, and accepting replay differences if you choose), roll back, serve locally in a terminal.
  - Codebase: run tests, run a definition with test handlers, rename, delete.
- **One search box**, `Shadow: Find code` (Ctrl+Alt+F, Cmd+Alt+F on a Mac), also in Go to Symbol in Workspace (Ctrl+T):
  - `notes.add`, or just `add`: by name
  - `: Text -> Option<Note>`: by type, parameters in any order, `/ {}` for pure functions, lowercase names are type variables
  - `!Net`: everything that can change things elsewhere (send requests, open connections), and through what
  - `GET /notes/42`: the handler each environment serves for it, and everything it reaches
  - The button in the search box opens everything found in one workbench.
- **Start from a request**: the *Requests* view (or `Shadow: Start from a request`) lists recorded requests. Expand one to see exactly the definitions that ran for it, by hash, and open them, or open all of them as a workbench. Versions that have changed since are marked.
- **Workbench files**: `Shadow: Open a workbench` pulls definitions (or a query's results, or a definition and its callers) into one `.shd` file under `.shadow/work/`. Saving patches only what you changed. Each definition is guarded by the version you started from, the `//@` line above it. If an agent changed it since, the save is refused for it with who changed it and why, and quick fixes offer **Take theirs**, **Keep mine** or **Compare**.
- **Diagnostics while you type** are a dry run of the patch a save would make: type errors, unknown names with suggestions, holes and the type they need, dependents a save would leave on an old version.

## Running it

The extension runs `shadow lsp`, so it needs the `shadow` binary: install it from the repo root with `cargo install --path rust/crates/shadow-cli`, or build it there with `cargo build --release --manifest-path rust/Cargo.toml -p shadow-cli` (the extension finds `rust/target/release/shadow` in a workspace folder that is the repo, or in the repo it sits in), or set `shadowlang.path` to the binary. If the folder has no `.shadow` store yet, the server creates an empty one and tells you. To have something to browse, load the example from the repo root:

```sh
shadow save examples/app.shd
```

If the extension says the server is not running, open *View > Output > Shadowlang*: it says why (`shadow` not found, or the server's own error). Fix it, then run *Shadow: Restart the language server*.

```sh
cd editors/vscode
npm install
```

Then start VS Code with the extension loaded, on the repo root (where `.shadow` is the store):

```sh
code --extensionDevelopmentPath="$PWD" ../..
```

On Windows: `code --extensionDevelopmentPath=D:\Projects\shadowlang\editors\vscode D:\Projects\shadowlang`. Or open `editors/vscode` in VS Code and press F5, which uses `.vscode/launch.json`. To install it for everyday use: `npx @vscode/vsce package`, then *Extensions: Install from VSIX...*, and have `shadow` on your PATH (or set `shadowlang.path`).

## Settings

| Setting | Default | |
| --- | --- | --- |
| `shadowlang.home` | `.shadow` in the first workspace folder, else `$SHADOW_HOME` | The store |
| `shadowlang.path` | `rust/target/release/shadow` (or `debug`) in a workspace folder that is the repo or the repo this extension sits in, else `shadow` on the PATH | The `shadow` binary |
| `shadowlang.branch` | the folder's | The branch you browse and edit (also in the status bar). Empty: the one that `shadow switch` went to |
| `shadowlang.environment` | empty: all environments | The environment whose routes and requests you see (also in the status bar) |
| `shadowlang.identity` | `$SHADOW_AS`, else `human:<user name>` | Who your saves, promotions and approvals are signed as |
| `shadowlang.workbenchDir` | `.shadow/work` | Where workbench files go |

## Not done yet

- Comments inside a definition are not stored (text is a view), so they survive in workbench files but not in `shadow://` documents.
- "Ask in plain words" ("where do we validate emails?") is left to agents over MCP; the extension does not call a model.
- Layouts (hand-picked views by feature) and a real mounted file system are not built.
