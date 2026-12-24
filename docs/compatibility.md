# What stays the same in Shadowlang 1.x

Shadowlang is at 0.7. Until 1.0, any version may change anything, and a new one can ask you to change your code. This page is the promise that starts with 1.0:

**What works with one 1.x version works with every later 1.x version.** To update, you replace the `shadow` program. You don't change your code, and no table has to migrate.

## What stays

- **Your source.** What one version accepts, the later ones accept too, and it does the same. New versions add functions, types, effects and impls. If your code has one of the same name already, or an `impl` for the same type, yours is the one it uses. No other word becomes reserved.
- **Saved code.** A definition keeps its hash, and the hash keeps its meaning. Environments, rollbacks to a version from years ago and workflows that have waited for months go on with the code they were made with.
- **Your data.** A new version reads the tables, files, events, jobs and sealed secrets that an older one wrote, as they are. While you update, servers of two versions can work on one database.
- **Approvals.** What people signed stays signed: promotions, rules, keys and releases.
- **Libraries.** A library is pinned by its hash, so nothing moves until you run `shadow lib upgrade`. The same goes for the standard library. It has the number of the `shadow` that brings it, and a 1.x release only adds to it.
- **What your app answers.** The same request gets the same status, headers and body from the same code.
- **Limits and costs.** A limit on size or time can go up, never down, and nothing costs more steps than before.
- **Commands.** The commands, their options and exit codes, the fields of `--json` and of a server's log as JSON, the environment variables, and `/.well-known/shadow/health`, where a server says how it is.
- **The examples of the reference.** Nearly every built-in has one in `shadow doc`. What they say is true in every later version.

## What can change

- There can be more of everything: functions, commands, options, fields in JSON. A program that reads JSON should skip the fields it doesn't know.
- A new lint can warn about your code. It stops nothing, unless you ask for that.
- Messages, help and logs are for people, and their words can change. That includes the message of a `400` when a request doesn't fit a type. Programs should go by its `code`, by the id of an error, such as `S0302`, or by `--json`.
- What a server adds to an answer by itself: headers that your code didn't set, and the script and style that `Html.page` puts in a page.
- What a server answers below `/_shadow/` and `/.well-known/shadow/`. It keeps these paths for itself, and no route can have one.
- Speed and memory use.
- Facts that others keep: Unicode's characters, the rules of time zones, which certificates are trusted.

Three kinds of fixes may refuse code that was accepted, or change what it does. The release notes name each one and say what to do.

1. **A security hole** is closed, whatever depends on it.
2. **Code that should never have passed the checker**, because it breaks a rule that the guide states, is refused when you save or promote it. What is live already goes on.
3. **A result that contradicts the docs** becomes what they say. Saved code gets the fix too.

## What the promise leaves out

- Versions before 1.0. The notes of 1.0 will say how to move to it.
- The libraries `shadowlang/*` and others from a registry. Each has its own number, which says what a release breaks.
- What only tools and libraries use: the interface of database drivers, the plans that `Table.query` and a `TableRule` take (a library writes them for you), `CodeStore`, `Trust` and `Records`, and the messages of `shadow mcp` and `shadow lsp`.
- Changing the files in `.shadow/` by hand. The commands read and write them for you.

## When an older version meets something newer

A new version can write what an older one doesn't know, such as code that uses a new function. The older one never guesses. It stops and says that it needs an update (`S0612`), and nothing is damaged. A server that is too old for a version keeps serving the one it has.

So update the servers first, one after the other, and then the computers and CI jobs that promote to them. You can go back to the version you had, as long as nothing has used what was new.

## How the promise is kept

Each version leaves two things in this repository, and every later build is tested against all of them:

- [`rust/corpus/projects/`](../rust/corpus/projects) has an app as that version left it: its code, its database, and every request it got with the answer it gave. A new build has to go on from there, and to make the app again from its source, on SQLite and on Postgres. Both have to give the same answers. The app's tests include the examples of that version's reference.
- [`rust/corpus/surface/`](../rust/corpus/surface) lists every built-in, everything in the standard library, every command with its options, and every word that can be a name. None of them may be missing later.

Both are there today, before 1.0, for the version that is being made.
