# Getting started with Shadowlang

Shadowlang is a typed, functional language for web applications. Three things set it apart: your code is kept as definitions rather than files, every function says in its type what it does to the outside world, and shipping a version means moving a pointer. Documentation is part of the codebase too: docs are values tied to the hash of the code they describe, so they can't silently go out of date, their examples run as tests, and every form of documentation, from editor hovers to release changelogs, is generated from them.

This guide takes you from "Hello, world!" to an app that a team and its agents ship together. You should be comfortable with a terminal and have written code in at least one other language.

| Part | Sections | What you can do then | |
| --- | --- | --- | --- |
| **First steps** | [1](#1-set-up) to [9](#9-shipping-environments-promote-and-rollback) | Write and test code, change it safely, ship it and roll it back | In order. Plan for about an hour |
| **Building a web app** | [10](#10-answering-requests-http-and-json) to [13](#13-work-outside-requests) | JSON APIs, tables, pages and work in the background | Each lesson has a project of its own, so take the ones you need |
| **Working together** | [14](#14-working-with-others-people-and-agents) to [16](#16-running-it-for-real-servers-settings-and-secrets) | Branches, reviews, agents, approvals and servers | In order, with the project of the first part, on the Hub |
| **Going deeper** | [17](#17-more-power-generics-traits-your-own-effects-and-labels) to [19](#19-using-your-own-local-hub) | Generics, traits, effects and labels of your own, libraries, and a Hub that you run yourself | When you need it |
| **Looking things up** | [20](#20-cheat-sheet) | Syntax, functions, commands and limits | |

Building a small app of your own after section 9 is a good way to find out which of the later lessons you need. Each of them begins with what you use every day; what comes further down is there for when you look for it.

You type the commands as they stand here, and the output shown comes from real runs. Ids and times differ on your computer, and so do versions once your code does.

You can also read the guide from the terminal, a topic at a time: `shadow guide` lists the topics, and `shadow guide change a row type` prints the ones about that.

**Contents**

*First steps*

1. [Set up](#1-set-up)
2. [Hello, world](#2-hello-world)
3. [Values, functions and lists](#3-values-functions-and-lists)
4. [Records, variants and pattern matching](#4-records-variants-and-pattern-matching)
5. [Tests and typed holes](#5-tests-and-typed-holes)
6. [Effects: talking to the outside world](#6-effects-talking-to-the-outside-world)
7. [Changing code that already exists](#7-changing-code-that-already-exists)
8. [Reading error messages](#8-reading-error-messages)
9. [Shipping: environments, promote and rollback](#9-shipping-environments-promote-and-rollback)

*Building a web app*

10. [Answering requests: HTTP and JSON](#10-answering-requests-http-and-json)
11. [Keeping data: typed tables](#11-keeping-data-typed-tables)
12. [Web pages](#12-web-pages)
13. [Work outside requests](#13-work-outside-requests)

*Working together*

14. [Working with others, people and agents](#14-working-with-others-people-and-agents)
15. [The safety net: approvals](#15-the-safety-net-approvals)
16. [Running it for real: servers, settings and secrets](#16-running-it-for-real-servers-settings-and-secrets)

*Going deeper*

17. [More power: generics, traits, your own effects and labels](#17-more-power-generics-traits-your-own-effects-and-labels)
18. [Sharing code: the standard library and libraries](#18-sharing-code-the-standard-library-and-libraries)
19. [Using your own local Hub](#19-using-your-own-local-hub)

*Looking things up*

20. [Cheat sheet](#20-cheat-sheet)

---

## 1. Set up

Install the `shadow` command. It is released for Linux (x86_64 and ARM64), macOS (Apple Silicon) and Windows (x86_64), and an install script downloads the latest release, checks it against its published SHA-256 and puts it on your PATH:

```sh
# macOS / Linux: installs to ~/.local/bin
curl -fsSL https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.sh | sh
```

```powershell
# Windows PowerShell: installs to %LOCALAPPDATA%\Programs\shadow and adds it to your PATH
irm https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.ps1 | iex
```

If the script prints a line that adds a folder to your PATH, run that line, then open a new terminal and check with `shadow version`. `shadow` alone shows the commands to start with, and `shadow help <command>` says all that one does. Run the install command again to update. They are also on the repository's [releases page](https://github.com/andrewvy/shadowlang/releases), each with a `.gz` binary and its `.sha256` for every platform, if you'd rather download one yourself. The Linux builds need glibc 2.28 or newer (Ubuntu 20.04, Debian 10, RHEL 8 or later), so they don't run on Alpine.

**Building from source.** On any other platform, or to run a version you changed, you need a **Rust toolchain** (install it from [rustup.rs](https://rustup.rs); Shadowlang uses the 2024 edition):

```sh
cargo install --locked --git https://github.com/andrewvy/shadowlang shadow-cli
```

That puts `shadow` in `~/.cargo/bin`, which rustup adds to your PATH. In a clone of the repository, `cargo install --path rust/crates/shadow-cli` does the same from your checkout, and the `bin/` folder has wrappers (`bin/shadow`, `bin\shadow.cmd`) that use the release of that exact checkout and only compile when there is none, such as when you've changed the Rust code. [CONTRIBUTING.md](../CONTRIBUTING.md) has the details.

Now make a folder for this guide, and get [its example files](../examples/tutorial) into it:

```sh
mkdir learn-shadowlang && cd learn-shadowlang
curl -fsSLo examples.tar.gz https://github.com/andrewvy/shadowlang/archive/refs/heads/main.tar.gz
tar -xzf examples.tar.gz --strip-components=2 shadowlang-main/examples/tutorial
```

They are in the folder `tutorial` now. Beside it, make a project, which has a folder of its own:

```sh
mkdir my-first-shadow && cd my-first-shadow
shadow init
```

```
✓ Made a project in this folder
  app.shd     a page to start from
  AGENTS.md   tells coding agents how to work here

Next: shadow dev
```

`app.shd` is a small web app, and the next section begins with it. A folder that has `.shd` files already starts with those instead (`--no-app` writes no page anywhere).

`AGENTS.md` is a short introduction to Shadowlang for coding agents such as Claude Code or Codex: an example app, the grammar and the most used functions. Add your project's own rules to it. `CLAUDE.md` has Claude Code read the same file. A folder that has an `AGENTS.md` keeps it, and `--no-agents` writes neither.

A new project has a branch, `main`, where your code goes, with the standard library there as `std` (section 18). It also has an environment called `dev`, for running the app on your own computer. An *effect* is something code does to the outside world, such as writing to the database (section 6). `dev` allows the effects that most apps need and that can be undone, and never waits for anyone's approval. Section 9 covers environments. (Pass `--no-dev` to skip making one.)

Commands work in the folders inside your project too. What `shadow` itself needs is in the folder `.shadow`, which you never have to open.

> **Windows tip:** in Windows PowerShell, `curl` is an alias for something else. Type `curl.exe` wherever this guide says `curl`, and run commands that are joined with `&&` one at a time.

---

## 2. Hello, world

`shadow dev` serves the app in this folder, and follows its files while you write them:

```sh
shadow dev
```

```
http://localhost:8080 · follows app.shd · Ctrl-C to stop

✓ app.shd  4 definitions, 1 test passes
```

Open http://localhost:8080 in a browser. It says "Hello, world!". This is the whole app, in `app.shd`:

```shadow
fn router(): Router {
  Router.routes([
    Route.get("/", home),
  ])
}

fn home(): Html {
  Html.page("Hello", <main>
    <h1>{greet("world")}</h1>
  </main>)
}

fn greet(name: Text): Text {
  "Hello, ${name}!"
}

test greet.works {
  greet("Ada") == "Hello, Ada!"
}
```

A few things to notice:

- `fn name(params): ReturnType { body }` defines a function. Top-level functions always spell out their types.
- A block's value is its last expression. There is no `return`.
- `"Hello, ${name}!"` puts a value into text. `${...}` holds any `Text`, `Int` or `Bool` (or a type with `impl ToText`), and `\${` writes the characters themselves. `++` joins text too, and lists: `"Hello, " ++ name ++ "!"` is the same.
- `router` says which function answers which address, and `home` answers with a page. You write HTML right in the code, and `{...}` puts a value into it. Sections 10 and 12 have more on both.
- `test` says what has to be true. The tests run after each change.

Leave the page open, change `Hello` to `Good morning` in `greet`, and save the file. The page says "Good morning, world!" about half a second later, and the terminal says:

```
✓ app.shd  ~ greet

✗ 1 test fails
  greet.works: `greet("Ada") == "Hello, Ada!"` is false
    `greet("Ada")` is "Good morning, Ada!"
```

The test still expects the old greeting. Put the new one there as well, and it passes. When there is a mistake in a file, such as a name that doesn't exist, the terminal and the page say what and where, and the app stays as it was until you put it right.

More about `shadow dev`:

- It follows all `.shd` files in the project's folder, or only those you name (`shadow dev app.shd`).
- It has a database of its own, in `.shadow/dev`, and keeps the rows from one run to the next. `shadow dev --empty` starts with an empty one.
- Code may do everything that can be undone. Anything else, such as a request to another website, needs your word once: `shadow dev --grant 'Net<https://api.example.com>'`.
- Its routes, secrets and settings are those of the `dev` environment. Where `dev` has no routes, the function `router` gives them.
- Only your computer reaches it. `--host 0.0.0.0` opens it to your network, to try the app on a phone.

Stop it with Ctrl-C. It says that there is something left to do:

```
app.shd isn't saved yet: shadow save
```

So far your project has none of this code. `shadow dev` only tries it out, and `shadow save` adds it to the project. Then any function can be run by its name:

```sh
shadow save
shadow run greet Ada
```

```
✓ main is now proud-raven e2654d
  + router, home, greet, greet.works
Good morning, Ada!
```

### What just happened

This is the one idea that makes Shadowlang different, so it's worth a minute.

`shadow save` didn't store your file. It checked the code in it, and stored each definition **by a hash of its content**. The name `greet` is just a label pointing at that hash:

```sh
shadow ls
```

```
greet        #6dc7db08b5  fn(Text) -> Text
greet.works  #0957566388  test
home         #b34fb98187  fn() -> Html
router       #69848d3167  fn() -> Router
std          #1b4a5a53ee  library shadowlang/std 0.7.0
```

The table of all your names and their hashes is a *version* of your app, and it has a hash of its own. `proud-raven e2654d` is a name made from that hash and its first digits, so the same code has the same name on every computer, in the history, on your servers and in your browser. What you saved is a *change* (a *patch*), which works like a commit: it moved the branch `main` to this version. The unit is always a definition, never a line of text.

Your `app.shd` is now just a copy to work with. You could delete it. To see the code again, ask the codebase:

```sh
shadow view greet
```

Save a second time, and there is nothing to do:

```sh
shadow save
```

```
main has all of app.shd already
```

Same code, same hash. That stays true if you reformat the file, add comments, or rename a parameter (`name` to `who`). None of those change what the code means, so none of them change the hash.

Alone, `shadow save` is for all `.shd` files of the project, the same that `shadow dev` follows. They are saved as one change, so they may use each other, and if one has an error, nothing is saved. `shadow save app.shd` saves only that file.

What you take out of a file stays on `main`, and `shadow save` names it. `shadow delete greet` removes it there. For a file that you deleted, `shadow delete old.shd` removes all that it had.

### Put it on the Hub

So far the project is only on your computer. **[Shadow Hub](https://shadowlang-hub.fly.dev)** is where it lives online. The Hub keeps your code with its history and shows it in your browser. Other people and agents work on the project with you there, changes are reviewed and approved there, and your servers ask it which version to run. The app itself, and its data, stay on machines of yours.

First [make an account](https://shadowlang-hub.fly.dev/signup). It takes a name and a passkey, there are no passwords, and for now an invite. Add a second passkey that you keep somewhere else, because losing your only one loses the account.

> **No invite yet?** Go on with *Serving a version*, below. Everything up to section 13 works without the Hub, and what you make goes along when you put the project there later.

Then sign in this terminal:

```sh
shadow hub login
```

```
Your one-time code: BXKD-TRMV

Opened https://shadowlang-hub.fly.dev/device in your browser. Type the code there.

⠹ Waiting for you to confirm in your browser · 9:41 left · Ctrl-C to cancel
✓ Signed in to shadowlang-hub.fly.dev as you.

This folder keeps its code on this machine. To put it on the Hub:
  shadow hub project create my-first-shadow
```

Type only a code that your own terminal shows, never one from a message or a link: it is what ties this browser to this terminal. A sign-in lasts 30 days, and `shadow hub logout` ends it. In a terminal without a browser, over SSH for example, open the address on any device.

Now make a project there, from inside your folder. It gets the folder's name, unless you give it another:

```sh
shadow hub project create
```

```
✓ Created you/my-first-shadow.
✓ Brought 4 definitions, their history and environment dev.
✓ This folder now uses you/my-first-shadow.
  https://shadowlang-hub.fly.dev/you/my-first-shadow
```

What the folder already has goes along: its branches with their history, its docs, and its environments. Rows that your app saved stay on your computer. From now on, every `shadow save` is on the Hub too. Open the address, or type `shadow hub open`, and click through your code. Only you can see the project, until you invite someone (section 14) or make it public.

### Serving a version

`shadow dev` is for you. Other people get a version that you picked, which an environment points at. Point `dev` at what `main` has now, and run its server:

```sh
shadow promote
shadow serve
```

```
✓ dev is now proud-raven e2654d
  + Add router and 2 more

  + GET /
  1 test passes
```

http://localhost:8080 has your page again, this time from the project and not from the file: `shadow serve` runs the app on your computer, and follows what `dev` points at. `promote` ran the test, and checked that `home` can answer `GET /`. It took the routes from `router`, as `dev` had none of its own.

An environment can also give a function an address by itself. In a second terminal:

```sh
shadow env set dev --route "GET /hello/:name=greet"
shadow promote
curl localhost:8080/hello/Ada         # Good morning, Ada!
```

A route is `"METHOD /path=function"`. Each `:name` in the path becomes an argument, so `/hello/Ada` calls `greet("Ada")`, and a function that returns `Text` answers `200 OK` with plain text. The server got the new version within a second, without a restart. Stop it with Ctrl-C when you're done.

`shadow save --promote` saves and promotes at once. Section 9 has more on shipping, and says when to use a router and when `--route`.

---

## 3. Values, functions and lists

This is [`02-basics.shd`](../examples/tutorial/02-basics.shd). Copy it into your project, or type it to get a feel for the language:

```shadow
// Numbers, text, booleans, let, if, and lists.

fn square(n: Int): Int {
  n * n
}

fn describe(n: Int): Text {
  let kind = if n % 2 == 0 { "even" } else { "odd" };
  Int.toText(n) ++ " is " ++ kind
}

fn fizz(n: Int): Text {
  if n % 15 == 0 {
    "FizzBuzz"
  } else if n % 3 == 0 {
    "Fizz"
  } else if n % 5 == 0 {
    "Buzz"
  } else {
    Int.toText(n)
  }
}

fn fizzbuzz(upTo: Int): Text {
  let numbers = List.range(1, upTo + 1);
  let words = List.map(numbers, fizz);
  Text.join(words, " ")
}

fn sumOfSquares(xs: List<Int>): Int {
  List.fold(xs, 0, fn(total: Int, x: Int) => total + square(x))
}

fn factorial(n: Int): Int {
  if n <= 1 { 1 } else { n * factorial(n - 1) }
}
```

```sh
cp ../tutorial/02-basics.shd basics.shd
shadow save
shadow run fizzbuzz 15
shadow run describe 7
shadow run sumOfSquares "[1,2,3]"
shadow run factorial 10
```

```
✓ main is now sandy-clover eb91d6
  + square, describe, fizz, fizzbuzz, sumOfSquares, factorial
1 2 Fizz 4 Buzz Fizz 7 8 Fizz Buzz 11 Fizz 13 14 FizzBuzz
7 is odd
14
3628800
```

The pieces:

| You write | Meaning |
| --- | --- |
| `Int`, `Text`, `Bool`, `Unit` | Whole numbers, strings, `true`/`false`, and "nothing" written `()` |
| `List<Int>` | A list. Literals look like `[1, 2, 3]` |
| `let x = value;` | Name a value inside a block. Bindings never change. |
| `if c { a } else { b }` | An expression: both branches must have the same type. `else if` chains work. |
| `fn(n: Int) => n + 1` | An anonymous function (a lambda). Passed straight to a function, it may leave out its parameter types, which come from that function: `List.map(numbers, fn(n) => n + 1)`. A parameter that isn't used can be `_`: `fn(_, total) => total`. To pass a function that already has a name, write the name: `List.map(numbers, fizz)`. |
| `xs \|> List.map(fizz) \|> List.length` | A pipe: the value on the left goes in as the first argument, so this is `List.length(List.map(xs, fizz))`. `x \|> f` is `f(x)`. It binds looser than any other operator (`a + b \|> f` is `f(a + b)`), and code prints back the way you wrote it, pipe or nested call. |
| `List.map`, `List.filter`, `List.fold` | The usual list tools. See the [cheat sheet](#20-cheat-sheet) for the rest, and the standard library (section 18) for `List.take`, `List.sortBy` and friends. |

There are no loops and no variables that change. Where you'd write a loop, use `List.map`, `List.filter` or `List.fold` (a "reduce" that carries a running value, here the total), or recursion. Recursion works as you'd expect (`factorial` calls itself). Functions that call each other also work, and they get stored as a single unit with one hash.

**An `Int` has 64 bits.** It runs from -9223372036854775808 to 9223372036854775807, and keeps every digit in a table and in JSON. Arithmetic that would leave that range stops with an error instead of wrapping around. A browser's JavaScript rounds the whole numbers above 2^53 in the JSON it reads, so send it longer ids as `Text`.

**When code stops with an error**, the error shows the line it was on, and the notes below say which calls led there:

```sh
shadow run sumOfSquares "[3, 5000000000]"
```

```
error[S0704]: Int overflow: 5000000000 * 5000000000 does not fit in a 64-bit whole number
 --> square:2:3
  |
2 |   n * n
  |   ^^^^^
  |
  = note: called from `sumOfSquares`, line 2: `square(x)`

For more information about this error, try `shadow explain S0704`.
```

Lines count from the start of each function, as `shadow view square` prints it. A test that stops with an error says the same, and so does a server's log.

**Text is Unicode.** A character is what a person sees as one character, so emoji, flags and accented letters are never cut in half: `Text.length("👍🏽") == 1`, `Text.length("🇳🇴🇸🇪") == 2`, and `Text.substring`, `Text.split` and `Text.contains` work in whole characters. Text is also kept in one canonical form (Unicode NFC), so "é" typed as one character or as "e" plus an accent is the same Text, compares equal and gives the same hash. When you need the lower levels, `Text.codePoints(t)` gives the Unicode code points as `Int`s and `std.Text.bytes(t)` the UTF-8 bytes. Escapes in text are `\n`, `\t`, `\r`, `\"`, `\\` and `\u{1F600}` for any code point. A backslash before anything else is an error (`S0108`), so that `"\d+"` never turns into `d+`: write `\\d+`, or a raw text. Source can't hold a character that nobody sees, such as a zero-width space or one that turns the direction of the text around it, since code with one could read differently from what it does (`S0113`). Write it as an escape, `"\u{200b}"`, or have `shadow fix` do that.

**Raw text** starts with `"""` and ends at the next `"""`. Inside it, `"` and `\` are plain characters and `${` is not special, so JSON and CSS read as written. It may span lines: a line break right after the opening quotes is dropped, and when the closing quotes sit on their own line, their indent comes off every line.

When you pass arguments to `shadow run`, Text parameters take your words as typed. Everything else is read as JSON, which is why the list is quoted: `"[1,2,3]"`.

**To try code out without saving it**, use `shadow eval`. It gives the value of any expression, which may use everything that is saved in your project:

```sh
shadow eval 'List.range(1, 6) |> List.map(square)'
```

```
[1, 4, 9, 16, 25]
```

`shadow repl` is the same as a prompt that stays open. It shows the type of each value, and a `let` keeps one for later:

```text
> let small = List.range(1, 6)
small : List<Int> = [1, 2, 3, 4, 5]
> fn cube(n: Int): Int { n * square(n) }
✓ cube : fn(Int) -> Int
> List.map(small, cube)
[1, 8, 27, 64, 125] : List<Int>
> :save cube
```

While you type, the line below the prompt shows what the function takes, what type the code has, or what is wrong with it. Tab completes names, Ctrl-R searches what you typed before, and code goes on to the next line until its brackets are closed. Nothing that you define is in your project until `:save` puts it there, and `shadow pull` then writes it to a file. `:help` lists the other commands, and Ctrl-D leaves. Like `shadow run`, both use fakes, so nothing you try touches real data.

---

## 4. Records, variants and pattern matching

Real programs need their own types. This is [`03-data.shd`](../examples/tutorial/03-data.shd):

```shadow
type Priority = Low | Medium | High

type Task = {
  title: Text,
  done: Bool,
  priority: Priority,
}

fn priorityLabel(p: Priority): Text {
  match p {
    Low => "low",
    Medium => "medium",
    High => "HIGH",
  }
}

fn showTask(t: Task): Text {
  let box = if t.done { "[x]" } else { "[ ]" };
  box ++ " " ++ t.title ++ " (" ++ priorityLabel(t.priority) ++ ")"
}

fn sampleTasks(): List<Task> {
  [
    Task { title: "Write the parser", done: true, priority: High },
    Task { title: "Add generics", done: false, priority: Medium },
    Task { title: "Pick a logo", done: false, priority: Low },
  ]
}

fn openTasks(ts: List<Task>): List<Task> {
  List.filter(ts, fn(t: Task) => !t.done)
}

fn report(): Text {
  Text.join(List.map(openTasks(sampleTasks()), showTask), "\n")
}

// Option is how Shadowlang says "maybe there is no value". There is no null.
fn parseAge(input: Text): Text {
  match Text.toInt(input) {
    Some(n) => if n >= 18 { "adult" } else { "minor" },
    None => "not a number: " ++ input,
  }
}
```

```sh
cp ../tutorial/03-data.shd data.shd
shadow save
shadow run report
shadow run parseAge 42
shadow run parseAge abc
```

```
✓ main is now regal-crane e716e7
  + Priority, Task, priorityLabel, showTask, sampleTasks, openTasks, report, parseAge
[ ] Add generics (medium)
[ ] Pick a logo (low)
adult
not a number: abc
```

- `type Task = { ... }` is a **record**. Build one with `Task { title: ..., done: ..., priority: ... }` (in any field order) and read fields with `t.title`. A field may be named with a keyword, such as `type` or `fn`, which JSON formats often need: `type Cred = { type: Text, alg: Int }`, `Cred { type: "public-key", alg: -7 }`, `c.type`. A field named like the value you put in it can be written once: `Task { title, done, priority: High }`. A record with one such field takes a trailing comma, `Note { body, }`.
- `let { title, done: finished } = t;` reads fields into names in one step.
- `type Priority = Low | Medium | High` is a **variant** (also called an enum, a tagged union or a sum type). `Low`, `Medium` and `High` are its *constructors*, and they can carry values too: `type Shape = Circle(Int) | Rect(Int, Int)`.
- A type has no second name, so `type UserId = Text` is refused. `type UserId = UserId(Text)` is a type of its own, which no other `Text` can be mistaken for.
- `match` picks the first arm whose pattern fits. Patterns can be constructors (`Some(n)`), literals (`0`, `"yes"`, `true`), a name that captures the value, or `_` for "anything". A constructor starts with a capital letter and a name doesn't, so `low => 1` would take every priority there is. An arm like that is refused, unless it uses `low`.
- `match` must be **exhaustive**. Leave out `Medium` above and the patch is rejected with `missing: Medium`. The arms are looked at together, also inside of what they name: `Ok(true)`, `Ok(false)` and `Err(e)` take every `Result<Bool, Text>`, and without the second it says `missing: Ok(false)`.
- `Option<T>` is either `Some(value)` or `None`. Functions that might not have an answer, like `Text.toInt` or `List.get`, return one.
- `let Some(n) = Text.toInt(input) else { "not a number" };` takes the value out, or makes the whole block the `else` value when it doesn't match. It works with any one pattern, as in `let Ok(user) = load(id) else { Response.notFound() };`.

---

## 5. Tests and typed holes

Tests are definitions too. Each one is a block that returns `Bool`. A test may perform any effect without saying so, so no other code can call one (S0408): what a test and a function both need goes in a function. This is [`04-tests.shd`](../examples/tutorial/04-tests.shd):

```shadow
test squareOfThree {
  square(3) == 9
}

test fizzbuzzFirstFifteen {
  fizzbuzz(15) == "1 2 Fizz 4 Buzz Fizz 7 8 Fizz Buzz 11 Fizz 13 14 FizzBuzz"
}

test openTasksSkipsDone {
  List.length(openTasks(sampleTasks())) == 2
}

// A typed hole: the code still typechecks and the patch tells you what type belongs here.
fn shout(t: Text): Text {
  if Text.length(t) == 0 { "" } else { ?loud }
}
```

```sh
cp ../tutorial/04-tests.shd tests.shd
shadow save
shadow test
shadow test fizz
```

```
✓ main is now starry-basin f686a5
  + squareOfThree, fizzbuzzFirstFifteen, openTasksSkipsDone, shout
  ? hole ?loud in shout has type Text
✓ all 4 tests pass (1 cached)
✓ fizzbuzzFirstFifteen  (cached)
```

`shadow test` runs all tests: these three and `greet.works` from section 2. With a name it runs the tests that use that definition, directly or through others, and those with the name in their own.

**What "cached" means.** A test's hash includes the hashes of everything it calls, all the way down. If the hash hasn't changed, nothing the test depends on has changed, so its old result is still right and the test doesn't run again. `greet.works` ran when you promoted. Change `fizz`, and only the tests that `shadow test fizz` lists run again.

**When a test fails**, it says which part of it was false and what the values in that part were. With a 3 in place of the 2, `openTasksSkipsDone` gives:

```
✗ openTasksSkipsDone
  `List.length(openTasks(sampleTasks())) == 3` is false
    `List.length(openTasks(sampleTasks()))` is 2
    `openTasks(sampleTasks())` is [Task { done: false, priority: Medium, title: "Add generics" }, Task { done: false, priority: Low, title: "Pick a logo" }]

1 of 4 tests fails
```

So a test needs no messages of its own: write plain comparisons, and join several with `&&`. It then names the one that was false.

**Holes.** `?loud` is a typed hole: a placeholder for code you haven't written yet. The program still typechecks, the patch tells you the hole needs a `Text`, and everything that doesn't reach the hole runs normally. If a running program does reach it, you get a clear `reached hole ?loud` error. Holes let you (or an agent) sketch a design top-down and fill it in later. You can't ship a hole that live traffic could reach; section 9 covers that.

### Docs are values too

In most languages a doc comment is text that tools scrape out of files, so it drifts from the code it describes. In Shadowlang a doc is a value in the codebase, like a function. It is stored by hash and tied to the hash of the definition it describes. Write one with `///` above a definition (plain `//` stays a private note that is never stored). Give `factorial` one, in `basics.shd`:

```shadow
/// The product of all whole numbers from 1 to `n`.
///
/// ```
/// factorial(4) == 24
/// factorial(0) == 1
/// ```
///
/// To add numbers up instead, see [sumOfSquares].
fn factorial(n: Int): Int {
  if n <= 1 { 1 } else { n * factorial(n - 1) }
}
```

```sh
shadow save --intent "document factorial"
shadow doc factorial
shadow test
```

```
✓ Saved the docs. The code is the same, so there is nothing to promote
  ~ docs of factorial
factorial : fn(Int) -> Int
fn · #bb2259cc51.0

The product of all whole numbers from 1 to `n`.

    factorial(4) == 24
    factorial(0) == 1

To add numbers up instead, see sumOfSquares.
✓ all 4 tests and both examples in docs pass (4 cached)
```

Because the codebase knows exactly what each doc describes, a lot comes for free:

- **Docs can't silently go stale.** A doc records the hash of the definition it was written for. Change `factorial` and the doc is flagged as possibly out of date, in `shadow doc`, in the patch and on the Hub, until someone looks at it again: they change it or, when it is still right, say so with `shadow save basics.shd --replace=factorial`. Fixing a typo in a doc changes no code hash, reruns no test and needs no promote.
- **Examples are tests.** Each `==` line in a code block runs with `shadow test`, cached by hash like any other test, so an example that stops being true fails the build. A plain expression shows its computed result, and an example with effects is typechecked.
- **Links follow the code.** `[sumOfSquares]` is saved as a hash, so a rename never breaks it and the doc always shows the current name.
- **Generated in every form, from one source.** The same doc becomes `shadow doc` in the terminal, your editor's hover, answers for agents over MCP, the Hub's pages and plain Markdown or a static site (`shadow doc --out`). Each one fills in what the code already knows: the signature, the effects, the labels, and the version a name first appeared in. For an app, the Hub also builds pages from its routes, tables and environments, so your API reference writes itself from the code you ship.
- **Releases come with real changelogs.** Since both the code and its docs are hashed, the difference between two library releases is exact: `shadow lib diff` and `shadow lib upgrade` list each name that was added, removed or changed type, its doc changes beside it, and whether the release should be a major, minor or patch version.

`///` also works above types, tables, tests, record fields, variants and a function's parameters (put the parameters one per line, each doc above its own). A namespace gets its overview page from a `doc` declaration (`///` lines above `doc math`), and longer guides are Markdown files in a `docs/` folder, checked the same way.

---

## 6. Effects: talking to the outside world

So far every function has been *pure*: same input, same output, no side effects. Anything that touches the outside world is an **effect**, and it must appear in the function's signature after a `/`. The type says what the function may do, and callers inherit it. This is [`05-effects.shd`](../examples/tutorial/05-effects.shd), the start of a notes app:

```shadow
fn notes.add(id: Text, body: Text): Text / {Db, Log} {
  Db.put("note:" ++ id, body);
  Log.info("saved note " ++ id);
  "saved " ++ id
}

fn notes.get(id: Text): Text / {Db} {
  match Db.get("note:" ++ id) {
    Some(body) => body,
    None => "no note " ++ id,
  }
}

fn notes.count(): Text / {Db} {
  Int.toText(List.length(Db.keys("note:"))) ++ " notes"
}

// Calling an effectful function makes you effectful too.
fn notes.addTwice(id: Text, body: Text): Text / {Db, Log} {
  let _ = notes.add(id ++ "-a", body);
  notes.add(id ++ "-b", body)
}

test notesRoundTrip {
  let _ = notes.add("1", "buy milk");
  notes.get("1") == "buy milk"
}
```

```sh
cp ../tutorial/05-effects.shd notes.shd
shadow save
shadow test notes.add
shadow run notes.add 1 "buy milk"
```

```
✓ main is now mild-lynx d1c795
  + notes.add, notes.get, notes.count, notes.addTwice, notesRoundTrip
✓ notesRoundTrip
saved note 1
saved 1
```

- `/ {Db, Log}` says "this function reads or writes the database and writes logs". The typechecker checks this claim. If you forget `Log`, the patch is rejected and the error tells you exactly what to add.
- Effects travel upward. `notes.addTwice` calls `notes.add`, so it needs `{Db, Log}` too.
- `expr;` runs something for its effect and throws the result away. `let _ = expr;` does the same thing.
- Dotted names like `notes.add` are just names. They group related code; there are no modules to import.
- Tests may use any effect. They run against fake, in-memory handlers, so `notesRoundTrip` never touches a real database. `shadow run` uses the same fakes, and shows what the function logs.

The built-in effects are listed below. The last column says whether an effect can be taken back once it has happened: a bad database write can be corrected, but a request that sent an email or charged a card can't be unsent. Effects that can't be undone get extra checks before they ship (section 15).

| Effect | Operations | Can it be undone? |
| --- | --- | --- |
| `Db` | `Db.get`, `Db.put`, `Db.delete`, `Db.keys`, and every `Table.*` operation | Yes |
| `Http` | `Http.read` (GET and HEAD requests, which change nothing elsewhere) | Yes (reads only) |
| `Clock` | `Clock.now` | Yes |
| `Random` | `Random.int`, `Random.bytes` | Yes |
| `Log` | `Log.info`, `Log.warn`, `Log.error`, and each with fields: `Log.infoWith`, `Log.warnWith`, `Log.errorWith` | Yes |
| `Config` | `Config.get` (settings the operator gave the server) | Yes |
| `RateLimit` | `RateLimit.take` (counters the server keeps) | Yes |
| `Objects` | `Objects.get`, `Objects.putIfAbsent`, `Objects.putIfMatch`, `Objects.list`, `Objects.delete` (an object store the server names) | Yes |
| `Seal` | `Seal.seal`, `Seal.open` (secrets sealed under the server's master key) | Yes |
| `Secrets` | `Secrets.get`, `Secrets.hmac`, `Secrets.matches`, and sending a request with `Request.withAuth` (API keys sealed to the environment, used without reading them) | Yes |
| `Events` | `Events.publish` (live updates, section 12) | Yes |
| `Jobs` | `Jobs.enqueue` and friends (work that runs after the request, section 13) | Yes |
| `Net` | `Http.send` and `Http.forward` (requests that change something elsewhere), `Net.connect` and friends (raw connections, for database drivers) | **No** |
| `Declassify` | `declassify` (reading the value inside a secret) | **No** |

There is no built-in `Email` or `Payments`. Sending email or charging a card is a call to some provider's API, so it is a library: an effect such as `Email` that says *what* the code needs, and a handler per provider that says *how*, built on `Http.send` (section 17, *Email, payments and other services*).

Why go to this trouble? Because effects double as **permissions**. An environment such as `prod` grants a set of effects, and code that needs more simply can't be shipped there without a human saying yes. You'll see this in section 15.

### Doing things at once

You can skip this part until your code waits for more than one thing. There is no `async` or `await`. An effect call such as `Db.get` simply waits, and only your request pauses while it does: the server keeps answering everyone else. When you want to wait for several things at the same time, hand the work to `Task` as functions:

```shadow
fn notes.pair(a: Text, b: Text): Text / {Db} {
  let both = Task.both(fn() => notes.get(a), fn() => notes.get(b));
  both.first ++ "\n" ++ both.second
}

fn notes.many(ids: List<Text>): List<Text> / {Db} {
  Task.map(ids, fn(id: Text) => notes.get(id))
}
```

`Task.both` and `Task.all` run their functions at once and give back every result, in order: a `Pair` and a list. `Task.map` is `List.map` with up to 8 calls in flight. `Task.race` keeps the first to succeed, and `Task.timeout(800, f)` answers `None` if `f` takes longer than 800 ms. `Task.race` needs at least one function: with an empty list it fails, as there is nothing to give back. For rows, `Table.getMany(table, keys)` reads them all in one trip.

- **There are no future or promise values.** You get plain results back, so nothing can be forgotten, stored, or keep running after the request ends. Work that should outlive the request is a job (section 13).
- **Concurrency isn't an effect.** A `Task` call performs exactly what its functions perform, so `notes.pair` needs only `{Db}`. `Task.timeout` adds `Clock`, because it reads the time.
- **A failure stops the others**, and the whole call fails with that error. A function that is stopped finishes the effect it already started (a write, an email) and then ends, so nothing is cut off halfway.
- **Tests stay predictable.** Under `shadow test` and `shadow run`, the functions run one after another in order.

In a live view (section 12), `Sub.task` does the same for slow work: it runs the work and sends the result back to `update` as a message, so the page never waits.

---

## 7. Changing code that already exists

Because names point at hashes, some changes that are scary elsewhere are free here.

### Renaming

```sh
shadow rename square math.square
shadow view sumOfSquares
```

```
✓ main is now bold-prairie 886019
  ~ square → math.square
fn sumOfSquares(xs: List<Int>): Int {
  List.fold(xs, 0, fn(total: Int, x: Int) => total + math.square(x))
}
```

No hash changed, so nothing needs retesting or redeploying. Every place that used `square` now *shows* `math.square`, because names are looked up when code is displayed, not when it is stored.

Your files still say `square`. `shadow pull` brings what changed on `main` into them:

```sh
shadow pull
```

```
✓ basics.shd has what changed on main
  ~ square → math.square  Rename square to math.square  you  just now
✓ tests.shd has what changed on main
  ~ squareOfThree
```

A type or a table you rename is still the same one. What you then declare under its old name is a new one, even if it looks the same.

### Replacing a definition

To change a function, change it in its file and save. Make `High` print more calmly, in `data.shd`:

```shadow
fn priorityLabel(p: Priority): Text {
  match p {
    Low => "low",
    Medium => "medium",
    High => "high!",
  }
}
```

```sh
shadow save --intent "calmer labels"
```

```
✓ main is now curious-lotus 9a46a3
  ~ priorityLabel
    used by showTask, report
```

`--intent`, or `-m` for short, gives the change words of its own, for the history. Without it, `shadow` writes some.

`~` is your change. `report` uses `showTask`, which uses `priorityLabel`, so both of them use the new one from now on, which gives them new hashes too. You didn't touch them, and you didn't have to. That holds for a file with all of them too: only what reads differently is your change. Section 14 says what happens when somebody else changes `main` in the meantime.

Two functions with the same body have the same hash, but they are still two functions. A caller stays with the name it was written with: editing one of them moves that one's callers and leaves the other's alone.

### When a change breaks callers

Now try a change that breaks the callers. This time take the function out of the codebase, into a file of its own. That is how you change code that none of your files have:

```sh
shadow scratch math.square --out edit.shd
```

Give it a second parameter in `edit.shd`. Leave the `//@` line above it, which says the version you started from:

```shadow
fn math.square(n: Int, times: Int): Int {
  n * n * times
}
```

```sh
shadow save edit.shd --intent "experiment"
shadow run sumOfSquares "[1,2,3]"
```

```
✓ main is now floral-hill a83285
  ~ math.square
  ! squareOfThree still uses the old version: `math.square` takes 2 arguments but 1 was given
  ! sumOfSquares still uses the old version: `math.square` takes 2 arguments but 1 was given
14
```

Nothing is broken. `sumOfSquares` keeps calling the *old* `math.square` by its hash, so it still gives `14`. You get a to-do list instead of a red build, and you can fix the callers when you're ready by editing them. (Callers in the file that you save have to fit at once. Had you made the change in `basics.shd`, where `sumOfSquares` is too, `shadow save` would have shown you the call to fix.)

A to-do also goes away by itself: when a later change makes a caller fit again, the caller moves to the new version along with that change. And some only wait for another one. One that says ``it uses `label`, which has to follow first`` is done as soon as `label` is.

That was only an experiment, so take it back. Remove `times` again in `edit.shd`, save, and delete the file:

```shadow
fn math.square(n: Int): Int {
  n * n
}
```

```sh
shadow save edit.shd --intent "back to one parameter"
rm edit.shd
```

```
✓ main is now curious-lotus 9a46a3
  ~ math.square
```

That is the version from before the experiment, `curious-lotus`, because the code is the same again.

Types work the same way. If `type Part` becomes `type Part<a>`, a type or table that uses `Part` stays on the old one, as a to-do, until you write what its parts are of: `Part<Int>`.

New code is checked against the version it will really call. If it passes a value of a changed type to a function that is still on the old one, the patch is refused (`S0507`), and the error names the function to change along with it.

### History

Every change is kept, with who made it and why:

```sh
shadow log
```

```
main  ○  back to one parameter         you  just now   curious-lotus 9a46a3
      ○  experiment                    you  2 min ago  floral-hill a83285
      ○  calmer labels                 you  4 min ago  curious-lotus 9a46a3
      ○  Rename square to math.square  you  6 min ago  bold-prairie 886019
      ○  Add notes.add and 3 more      you  9 min ago  mild-lynx d1c795
      ...
dev   ●  Add router and 2 more         you  1 h ago    proud-raven e2654d
```

`dev` still serves what you promoted in section 2, so it is beside that change.

A version goes by its name, or by the digits after it, wherever a command takes a branch: `shadow diff bold-prairie main` says what changed since that one, and `shadow view priorityLabel --on bold-prairie` prints the function as it was. Other useful questions to ask the codebase:

```sh
shadow callers greet       # who uses greet?
shadow deps fizzbuzz       # what does fizzbuzz use?
shadow pack fizzbuzz       # fizzbuzz plus everything it depends on, as text
```

---

## 8. Reading error messages

Every error has the same shape: a code, a one-line message, the lines it points at with a label under the exact spot, and a `help:` line with the fix, often shown as the corrected line. Here are the common ones. There is nothing to do in this part, unless you want to see them for yourself: put the code in a file such as `bad.shd`, run `shadow save bad.shd`, and delete the file afterwards.

**Wrong type**

```shadow
fn bad(n: Int): Text {
  n + 1
}
```

```
error[S0302]: mismatched types
 --> bad.shd:2:3  (in `bad`)
  |
1 | fn bad(n: Int): Text {
  |                 ---- expected `Text` because of this return type
2 |   n + 1
  |   ^^^^^ expected `Text`, found `Int`
  |
help: convert the number to text
  |
2 |   Int.toText(n + 1)
  |   ~~~~~~~~~~~~~~~~~

error: 1 definition failed to check; nothing was saved

For more information about this error, try `shadow explain S0302`.
```

The `^^^` line is the problem; the `---` line is why. `shadow explain S0302` prints a longer explanation with examples.

**Undeclared effect**

```shadow
fn save(x: Text): Text {
  Db.put("k", x);
  x
}
```

```
error[S0401]: undeclared effect `Db` in `save`
 --> save.shd:2:3  (in `save`)
  |
1 | fn save(x: Text): Text {
  |                   ---- the signature declares no effects
2 |   Db.put("k", x);
  |   ^^^^^^^^^^^^^^ `Db.put` performs `Db`
  |
  = note: effects are permissions: environments grant them and promotion checks them, so every effect a function performs is in its signature
help: declare it in the signature: `/ {Db}`
  |
1 | fn save(x: Text): Text / {Db} {
  |                       +++++++
```

**Typo in a name**

```shadow
fn hello(): Text {
  gret("Ada")
}
```

```
error[S0201]: unknown name `gret`
 --> typo.shd:2:3  (in `hello`)
  |
2 |   gret("Ada")
  |   ^^^^ not found on this branch
  |
help: a definition with a similar name exists: `greet`
  |
2 |   greet("Ada")
  |   ~~~~~
```

Fields, types, constructors, effects, branches, environments and even commands (`shadow promte`) get the same close-match help.

**Habits from other languages**

```shadow
fn double(n: Int): Int {
  return n * 2
}
```

```
error[S0102]: `return` is not Shadowlang
 --> ret.shd:2:3
  |
2 |   return n * 2
  |   ^^^^^^ not a keyword here
  |
help: the last expression of a block is its value; drop `return`
  |
2 |   return n * 2
  |   ------- remove this
```

The same kind of hint appears for `const`, `var`, `function`, `def`, `null`, `throw`, loops, `class`, `import`, `'single quotes'`, `->` before a return type, `and`/`or`/`not`, `elif`, `True`, `===`, `let mut`, and `+` on text.

**A `match` that misses a case**

```shadow
fn priorityLabel(p: Priority): Text {
  match p {
    Low => "low",
    High => "HIGH",
  }
}
```

```
error[S0306]: match is not exhaustive; missing: Medium
 --> label.shd:2:9  (in `priorityLabel`)
  |
2 |   match p {
  |         ^ `Medium` not covered
  |
help: add an arm for `Medium`; the typed hole keeps the patch checking until you fill it
  |
4 |     High => "HIGH", Medium => ?todo,
  |                   +++++++++++++++++
```

Fixes that would leave something for you to decide use a typed hole such as `?todo`. The patch still checks, and the hole shows up as a to-do until you fill it.

When a patch fails, *nothing* in it is applied, and every failing definition is listed, so you can fix them all and resubmit. Add `--json` to any command to get the same errors as structured data with exact edits, which is what agents and the VS Code quick fixes use. Fixes marked `"applicability": "machine"` are safe to apply as they are.

### Warnings, and `shadow fix`

Some code checks but is probably not what you meant. Shadowlang flags it with a *lint*. Save this as `tidy.shd`:

```shadow
fn countOf(n: Int, unit: Text): Text {
  let label = Int.toText(n);
  if n > 1 == true { label ++ " items" } else { label ++ " item" }
}
```

```sh
shadow save tidy.shd
```

```
✓ main is now mild-birch d10982
  + countOf

warning[unused_variable]: unused parameter `unit`
 --> tidy.shd:1:20  (in `countOf`)
  |
1 | fn countOf(n: Int, unit: Text): Text {
  |                    ^^^^ never used in the body
  |
  = note: `unused_variable` is a warning by default (suspicious lints); `shadow lint allow unused_variable --in countOf` silences it here
help: if it is unused on purpose, name it `_unit`
  |
1 | fn countOf(n: Int, _unit: Text): Text {
  |                    ~~~~~

warning[bool_comparison]: comparing with `true`
 --> tidy.shd:3:6  (in `countOf`)
  |
3 |   if n > 1 == true { label ++ " items" } else { label ++ " item" }
  |      ^^^^^^^^^^^^^ this comparison is not needed
  |
  = note: `bool_comparison` is a warning by default (complexity lints); `shadow lint allow bool_comparison --in countOf` silences it here
help: write `n > 1`
  |
3 |   if n > 1 { label ++ " items" } else { label ++ " item" }
  |      ~~~~~

warning: `tidy.shd` generated 2 warnings (run `shadow fix tidy.shd` to apply 2 suggestions)
```

Warnings never block a patch: it went in. To apply the fixes, do what the last line says:

```sh
shadow fix tidy.shd
```

```
fixed tidy.shd: 2 fixes
  tidy.shd:1  [unused_variable] if it is unused on purpose, name it `_unit` (in countOf)
  tidy.shd:3  [bool_comparison] write `n > 1` (in countOf)

the file checks with no warnings
```

`shadow fix` rewrites the file, checks it again, and repeats until nothing more applies. It never changes the branch, so save afterwards. It only applies fixes marked safe to apply as they are. `--maybe` adds fixes that are probably right (such as removing an effect you declared but don't use yet), `--holes` adds ones that leave a `?todo` for you, and `--dry-run` shows the diff without writing. It also applies the safe fixes for errors, such as `->` before a return type.

```sh
shadow save
```

Every lint has a level: `allow` (off), `warn`, or `deny` (the patch is rejected). Lints come in groups that set the default:

| Group | Default | What it catches |
|---|---|---|
| `correctness` | deny | code that is almost certainly wrong, such as `a.day == a.day` (`eq_op`) |
| `suspicious` | warn | unused parameters, bindings and effects, unreachable match arms, statements with no effect, `if` with two equal branches, a whole table read for some of its rows |
| `style` | warn | names in the wrong case, `let x = e; x`, `fn(n: Int) => f(n)` where `f` would do |
| `complexity` | warn | `ok == true`, `if c { true } else { false }` |
| `pedantic` | allow | stricter rules you turn on yourself, such as `shadowed_name` |

```sh
shadow lint list                                    # every lint, its group and level
shadow lint set style allow                         # this workspace: no style warnings
shadow lint set unused_effect deny                  # this workspace: reject unused effects
shadow lint allow unused_variable --in countOf --reason "kept for the API"
shadow save tidy.shd -D unused_variable             # one run: -A allow, -W warn, -D deny
shadow lint                                         # lint everything on the branch
shadow explain unused_effect                        # what a lint means and why
```

Levels live in `.shadow/config.json`, so they apply to everything you run in this workspace, including VS Code and agents using `shadow mcp`. In VS Code warnings show as yellow squiggles, each fix is a quick fix, and **Source Action → Apply N safe fixes** does what `shadow fix` does.

---

## 9. Shipping: environments, promote and rollback

An **environment** such as `prod` is a pointer to a version, plus three settings: which URL routes call which functions, which effects it grants, and whose approval a change needs. Deploying is just moving that pointer, and rolling back is just moving it back.

You already have one: `dev`, which `init` made and section 2 served. `promote`, `check` and `serve` use `dev` when you don't name an environment. `dev` never waits for anybody, and failing tests don't keep a version out of it. `prod` is where the safety checks bite, so this section uses it.

Create `prod`. It grants only `Db` and `Log`, and maps three routes to the notes functions from section 6:

```sh
shadow env create prod --grant Db,Log \
  --route "POST /notes/:id=notes.add" \
  --route "GET /notes/:id=notes.get" \
  --route "GET /notes=notes.count"

shadow promote prod
```

```
✓ Created prod

  Approvals  None: anyone who works on this project can change prod, agents too
             `shadow env set prod --approvals 1` asks for one
  Grants     Db, Log
  Routes     POST /notes/:id  notes.add
             GET /notes/:id   notes.get
             GET /notes       notes.count

Next: shadow promote prod

✓ prod is now placid-jasper dc3a8d
  + Change countOf
  + Add countOf
  + back to one parameter
  + experiment
  + calmer labels
    and 7 more

  + POST /notes/:id  writes the key-value store; uses Log
  + GET /notes/:id   reads the key-value store
  + GET /notes       reads the key-value store
  all 5 tests pass
  no server runs it yet, add one: https://shadowlang-hub.fly.dev/you/my-first-shadow/environments?env=prod
```

After a promote come first the changes that `prod` got, and then what they mean for everyone else: its routes, and what each does with data. `+` is new, `~` is changed, `-` is gone, and `!` asks for your attention.

Before moving the pointer, `promote` gathered **evidence**: it ran the tests, worked out which effects each route uses and what data it reads and writes, and checked that `prod` grants all of the effects. Every promotion is signed and chained to the one before, so the record shows what changed and when. `Approvals` comes back in section 15: for now anyone can change `prod`.

The next environment doesn't have to be spelled out. `shadow env create staging --like prod` gives `staging` the routes and schedules of `prod`, and those of its grants that the code it serves uses. `--route` and `--grant +Clock` add to that.

`prod` has a version now, and no server that runs it. Section 16 puts one on a machine that other people can reach. To try it, your own computer will do. Start the server in a second terminal, in the same folder, and send it some traffic:

```sh
shadow serve prod --port 8080
```

```sh
curl -X POST localhost:8080/notes/1 -d "buy milk"     # saved 1
curl localhost:8080/notes/1                            # buy milk
curl localhost:8080/notes/2                            # no note 2
```

`:id` in a route becomes the function's first argument, and the body of a POST becomes the last one. A route like that is the shortest way to give one function an address, and the lessons that show a single feature use it to stay small. An app with more than a few addresses keeps them in its code, in a `router` as in section 2, where a handler can also read headers, answer with any status and be tested. Section 10 builds one.

Each response carries `x-shadow-ns` and `x-shadow-hash` headers saying exactly which version answered.

`shadow serve` listens on every address the machine has, IPv6 and IPv4, so other machines on your network can reach it too. On a machine with no IPv6 it falls back to IPv4 (`0.0.0.0`) by itself, and on Windows it always uses IPv4. Pass `--host 127.0.0.1` to keep it to this machine. `GET /.well-known/shadow/health` says which version is being served (`{"env":"prod","ns":"sh2_...","seq":1,"stays":null,"hub":null,"status":"serving #dc3a8d..."}`), and answers `503` until there is one, so it is the path to give a load balancer's health check. `stays` names what keeps it from a newer version: `"update"` (its `shadow` is too old for it), `"tables"` (they couldn't be changed) or `"secrets"` (it can't open them).

**The server's log.** The server's terminal now shows what `notes.add` logged:

```
2026-12-24T18:05:12.345Z INFO  [prod] saved note 1
```

What the server says itself starts with `prod:`, such as which request failed, why, and in which line of your code. It is a `WARN` if the server carries on without your help, and an `ERROR` if somebody should look at it. For whatever collects your logs, `shadow serve prod --log json` writes each line as one JSON object. It has the `time`, the `level`, the `env`, `by` (`app` for what your code logs, else `server`) and the `message`, and besides that what there is to search for: `route`, `request` (the id from `Layer.requestId`), `error` (the id that the visitor got), `at` (where in the code), `version`, `def`, `job`, `schedule`, `workflow` or `table`.

Your code writes the other levels with `Log.warn(message)` and `Log.error(message)`. `Log.infoWith`, `Log.warnWith` and `Log.errorWith` also take fields, for what you'll search the log by:

```shadow
Log.infoWith("saved note", Json.object(["id", "size"], [Json.from(id), Json.from(Text.length(body))]))
```

That is `[prod] saved note id=1 size=5` in the terminal. As JSON its `message` is `saved note`, and its `fields` are `{"id":"1","size":5}`.

Now change the message for a note that is missing, in `notes.shd`:

```shadow
fn notes.get(id: Text): Text / {Db} {
  match Db.get("note:" ++ id) {
    Some(body) => body,
    None => "note " ++ id ++ " not found",
  }
}
```

```sh
shadow save --intent "clearer missing-note message"
shadow promote prod
```

```
✓ main is now airy-bluff 018b3b
  ~ notes.get
    used by notesRoundTrip
✓ prod is now airy-bluff 018b3b
  + clearer missing-note message
  ~ GET /notes/:id runs changed code
  all 5 tests pass
```

```sh
curl localhost:8080/notes/2                            # note 2 not found
```

`shadow env ls` says what each environment serves and how far that is behind `main`. You promoted only `prod` since section 2, so `dev` is still where it was:

```sh
shadow env ls
```

```
dev   proud-raven e2654d  main, 11 behind   Add router and 2 more
prod  airy-bluff 018b3b   main, up to date  clearer missing-note message
```

The server never restarted. It reads the pointer again every second, so it was serving the new version before you finished typing. (A script that promotes and then calls the server at once can pass `--notify http://localhost:8080` to `promote`, which tells the server to look now.) A request that was already running when you promoted finishes on the version it started with, and a request never writes anything from a version older than the one live when it arrived.

Changed your mind?

```sh
shadow rollback prod
curl localhost:8080/notes/2                            # no note 2
```

```
✓ prod is back on placid-jasper dc3a8d
  - clearer missing-note message
```

There is nothing to rebuild or reload. The old code is still there under its hash, so rollback only moves the pointer back. `shadow env show prod` shows what is live and which versions are in the rollback window.

`shadow rollback prod --to <version>` goes back several versions in one step, to any in that window. Changed your mind again?

```sh
shadow forward prod
```

That serves the version you rolled back from, and `--to` picks another one you left (`shadow env show prod` lists them). Going forward is a promote of that version, so its tests and checks run, and it waits for an approval where changes need one.

That is the whole everyday loop: write in your files with `shadow dev` beside you, `shadow save`, `shadow promote`, and `shadow rollback` when something is wrong. From here on the lessons are about what to build with it. Stop the server with Ctrl-C before you go on.

---

## 10. Answering requests: HTTP and JSON

This part of the guide builds things with a web server. Each lesson has a small project of its own, beside `my-first-shadow`, and they all begin the same way: make a folder, copy the lesson's file into it, and run `shadow dev`. Keep that running in one terminal and send requests from a second one. Change the file while you read, and see what becomes of it. End a lesson with Ctrl-C, since they all use the same port.

### Real answers: status codes, headers and JSON

So far every handler returned `Text`, which the server sends as `200 OK`. A missing note should be a `404`, a bad request a `400`, and a client that wants data should get JSON. This is the notes app again, with real answers. From the folder `my-first-shadow`:

```sh
mkdir ../answers && cd ../answers
cp ../tutorial/06-http.shd notes.shd
shadow init
shadow env set dev --route "POST /notes/:id=notes.create" --route "GET /notes/:id=notes.find" \
  --route "POST /import=notes.import" --route "GET /search=notes.search"
shadow dev
```

These are the important parts of [`06-http.shd`](../examples/tutorial/06-http.shd):

```shadow
type Note = { id: Text, body: Text }

// Some(note) is sent as JSON; None becomes a 404.
fn notes.find(id: Text): Option<Note> / {Db} {
  Option.map(Db.get("note:" ++ id), fn(body: Text) => Note { id: id, body: body })
}

// Pick the status code yourself with Response.
fn notes.create(id: Text, body: Text): Response / {Db, Log} {
  if Text.trim(body) == "" {
    Response.badRequest("a note needs some text")
  } else {
    match Db.get("note:" ++ id) {
      Some(_) => Response.conflict("note " ++ id ++ " already exists"),
      None => {
        Db.put("note:" ++ id, body);
        Log.info("saved note " ++ id);
        Response.withHeader(Response.created("saved " ++ id), "Location", "/notes/" ++ id)
      },
    }
  }
}

// Take one Request to see the query string, headers and body.
fn notes.search(req: Request): List<Text> / {Db} {
  let q = Option.withDefault(Request.query(req, "q"), "");
  List.filter(Db.keys("note:"), fn(k: Text) => Text.contains(k, q))
}
```

Try it from the second terminal:

```sh
curl -i -X POST localhost:8080/notes/1 -d "buy milk"   # 201 Created, Location: /notes/1
curl -i -X POST localhost:8080/notes/1 -d "buy eggs"   # 409 Conflict: note 1 already exists
curl -i -X POST localhost:8080/notes/2 -d ""           # 400 Bad Request
curl localhost:8080/notes/1                             # {"body":"buy milk","id":"1"}
curl -i localhost:8080/notes/3                          # 404 Not Found
curl -X POST localhost:8080/import -d '{"id": "4", "body": "call mom"}'   # 201, {"body":"call mom","id":"4"}
curl "localhost:8080/search?q=1"                        # ["note:1"]
```

`notes.import` in the file reads a JSON body: `Request.json(req)` gives an `Option<Json>`, and `Json.get`, `Json.text` and `Option.andThen` pick fields out of it without a pile of nested `match`es. For an API there is a shorter way, which also answers a body that doesn't fit: see [Reading JSON bodies](#reading-json-bodies-extractors-and-httperror) below.

What a handler returns decides the answer:

| Handler returns | The client gets |
| --- | --- |
| `Text` | `200`, plain text |
| `Response` | exactly that status, headers and body |
| `Option<T>` | `None` is a `404`; `Some(x)` is answered as `x` |
| `Unit` | `204 No Content` |
| `Result<T, HttpError>` or `Result<T, Response>` | `Ok(x)` is answered as `x` would be; `Err(e)` is the error (below) |
| `HttpError` | its JSON error, `{"error": {"code": ..., "message": ...}}`, with its status |
| a type of your own with an `impl Respond` | what that answers ([below](#reading-json-bodies-extractors-and-httperror)), also inside an `Option` or a `Result` |
| anything else (records, lists, numbers, variants) | `200`, JSON |

Every error is JSON in one form, `{"error": {"code": "not_found", "message": "no note n7"}}`. `Response.badRequest`, `.unauthorized`, `.forbidden`, `.notFound` and `.conflict` make one, and so does `Response.error(status, message)`, which takes any status from 400 to 599. What the server answers itself has this form too: for a `None`, for a body that is too large, or when your code fails. A browser that asks for a page gets those as a page. For a page of your own, answer with HTML (`Response.html`, section 12). The code is a short word for the status: `bad_request` (400), `unauthorized` (401), `forbidden` (403), `not_found` (404), `method_not_allowed` (405), `timeout` (408), `conflict` (409), `gone` (410), `too_large` (413), `invalid` (422), `rate_limited` (429), `internal` (500), `not_implemented` (501), `bad_gateway` (502), `unavailable` (503), `gateway_timeout` (504) and a few more; any other status gets `client_error` or `server_error`.

A handler takes one `Text` or `Int` per `:param` (plus the body, as `Text`, for `POST`, `PUT` and `PATCH`), or a single `Request`, or typed parameters such as `Body<T>` and `Path<T>`, as the next part shows. `promote` refuses a route whose handler takes anything else, and two routes that match the same requests, like `GET /:code` and `GET /:id`. A literal path wins over a parameter, so `GET /notes` and `GET /:code` can live side by side. Between routes with as many literal parts, the one whose literal comes first wins: `GET /posts/:id` answers `/posts/edit`, `GET /:page/edit` doesn't. The order in which you list routes never matters.

A path is written as it reads: `GET /café` answers a browser that asks for `/caf%C3%A9`. A path that no request can reach is refused when you set the route or promote it, such as `/users/{id}` for `/users/:id`. So is one below `/_shadow` and `/.well-known/shadow`, which the server keeps for itself.

The server keeps you safe from a few classic mistakes:

- A request body over 1 MiB (or the route's `Router.limit`, below) gets `413` before any code runs. One that breaks off before its end, as when a phone loses its connection, gets `400`, and one of which nothing more comes for 30 seconds gets `408`. Your code never sees half a request.
- Header values with line breaks are refused (no header injection), and code can't set the headers the server owns, such as `content-length` or `x-shadow-*`, `content-security-policy` or `x-content-type-options` (every response is sent with `nosniff`). What other sites may do is said with [`Router.cors`](#one-router-for-the-whole-app-guards-layers-and-a-fallback), and headers that have browsers turn to another site, such as `reporting-endpoints`, are refused. So is HTML as a `Content-Type`: make pages with markup and `Response.html`, which escapes what goes in. Anything else that a browser would run, such as SVG, XML or JavaScript, is sent as a download.
- A redirect to a path stays on your site. `Response.redirect("/" ++ next)` with a `next` of `/example.com` would go to `//example.com`, which browsers read as another site, so it is refused. Check an address that comes whole from a request with `std.Url.isLocalPath` first.
- An answer that isn't a page has a Content-Security-Policy too, so nothing in it loads from another site when somebody opens it in a tab. What `Http.read` or `Http.send` gave you can be returned as it is, and follows the same rules: the headers that code can't set are left out, and a page is a download.
- If your code fails, the client gets a `500` that says only `internal error (error <id>)`; a browser gets a page with that id. The real error goes to the server log under the same id, with the line it was on and the calls that led there. On `dev`, opened on your own machine, the page says all of that too.

`Response`, `Request` and `Json` are ordinary values, so tests can check them. Once the code is saved, `shadow run` takes a request as text, like `shadow run notes.search "GET /search?q=1"`, or as JSON with `method`, `path`, `headers` and `body`:

```shadow
test createdNotesAre201ThenConflict {
  let first = notes.create("7", "call mom");
  let again = notes.create("7", "call dad");
  Response.status(first) == 201 && Response.status(again) == 409 && Response.header(first, "location") == Some("/notes/7")
}
```

**Number parameters.** A path parameter can be `Int` as well as `Text`: `fn items.get(id: Int)` behind `GET /items/:id` gets `42` for `/items/42`, and `/items/abc` is answered `400` before your code runs.

**The rest of the path.** A route's last segment can be `*name`: `GET /files/*path` matches `/files/a` and `/files/a/b/c`, and the handler's `path` parameter (always `Text`) gets the rest of the path, decoded, joined by `/`. It needs at least one segment, and a route that matches without a wildcard wins over one that needs it.

A path is matched as it was sent, segment by segment: `/notes//7` is not `/notes/7`, and `Request.path(req)` is the path that the route was found by. Only a slash at its end makes no difference, and several at its start count as one.

### Reading JSON bodies: extractors and HttpError

An API handler usually needs to know who is calling, read a path parameter and decode a JSON body, and each step can fail with its own answer. Ask for each one as a typed parameter, called an *extractor*, and the server fills them in before the handler runs.

This lesson is [`14-json-api.shd`](../examples/tutorial/14-json-api.shd). Its routes are in a router, so there are none to set:

```sh
mkdir ../items && cd ../items
cp ../tutorial/14-json-api.shd items.shd
shadow init
shadow dev
```

```shadow
type NewItem = { title: Text, due: Option<Int>, tags: List<Text> }
type Item = { list: Text, title: Text, due: Int, tags: List<Text>, by: Text }
type ListAt = { list: Text }           // the route's :list

fn items.create(who: Caller, at: Path<ListAt>, body: Body<NewItem>): Result<Response, HttpError> / {Db} {
  let new = body.value;
  if Text.trim(new.title) == "" {
    Err(HttpError.new(422, "title: must not be empty"))
  } else {
    let item = Item { list: at.value.list, title: new.title, due: Option.withDefault(new.due, 0), tags: new.tags, by: who.name };
    Db.put("item:" ++ item.list ++ ":" ++ item.title, Json.encode(item));
    Ok(Response.json(201, item))
  }
}

fn items.router(): Router {
  Router.routes([Route.post("/lists/:list/items", items.create)])
}
```

`Caller` is your own type, so you say how to get one from a request with an `Extract` impl:

```shadow
type Caller = { name: Text }

// Who is calling: the bearer token's owner, or a 401.
impl Extract<Caller> {
  fn extract(req: Request): Result<Caller, HttpError> {
    match Request.bearer(req) {
      Some(t) => if t == "s3cret" { Ok(Caller { name: "ann" }) } else { Err(HttpError.unauthorized("unknown token")) },
      None => Err(HttpError.unauthorized("send Authorization: Bearer <token>")),
    }
  }
}
```

Send it a body that fits, one that doesn't, and one from a stranger:

```sh
curl -X POST localhost:8080/lists/home/items -H "authorization: Bearer s3cret" -d '{"title": "milk", "tags": ["shop"]}'
curl -X POST localhost:8080/lists/home/items -H "authorization: Bearer s3cret" -d '{"tags": [7]}'
curl -X POST localhost:8080/lists/home/items -d '{"title": "milk", "tags": []}'
```

```
{"by":"ann","due":0,"list":"home","tags":["shop"],"title":"milk"}
{"error":{"code":"bad_request","message":"tags[0]: expected Text, found 7; title: missing (expected Text)"}}
{"error":{"code":"unauthorized","message":"send Authorization: Bearer <token>"}}
```

For the last two the handler never ran.

The extractors are run left to right, and the first one that fails is the answer:

| Parameter | Filled from |
| --- | --- |
| `Body<T>` | the body, decoded from JSON into `T` |
| `Query<T>` | the query string, into a record of texts, numbers, dates, choices and the like, each of which may be an `Option` (`?page=two` is a `400`, `query: page must be a whole number`) |
| `Path<T>` | the route's `:params` and `*rest`, into a record with one field per parameter. Promote checks that every field is a parameter of the route, so a typo is caught before anything is served. |
| `FormBody<T>` | a urlencoded or multipart form body, into a record of the same kinds of fields as `Query` |
| your own type | its `impl Extract<T>`. The impl reads only the request and performs no effects; for a check that needs `Db` or `Config`, such as looking a session up, use a guard (below). |
| `Request` | the whole request, for anything the others don't cover |

`Body`, `Query`, `Path` and `FormBody` are records with one field, `value`. Each failure is a `400` whose message says what is wrong and where: `title: missing (expected Text)`, `due: expected Int, found "7"`, `tags[1]: expected Text, found 7`, `the body is not valid JSON`. It lists everything that doesn't fit, up to 20 places, so a client can put them all right at once. A body that isn't sent as a form, such as JSON, is a `415` for a `FormBody`. Fields of an `Option` type may be missing or `null`, and fields the record doesn't name are ignored. `shadow env show dev` and the approval screen say what each route of a router reads (`POST /lists/:list/items  items.create  reads Caller, path ListAt, body NewItem`). For an environment that serves your app, `shadow doc --app dev` lists what every route takes and answers, and `shadow doc --openapi dev` writes the same as an OpenAPI 3.1 document for other tools.

- What decodes: `Int`, `Text`, `Bool`, `Json` (anything), `Bytes` (base64 text), `List`, `Option`, records of those, and variants written the way `Json.from` writes them (`"Bug"`, or `{"tag": "Other", "values": ["x"]}`). This is the built-in trait `Decode`, which a type gets from its structure like `Eq`. A record with a function inside has none, and neither has an opaque type: write `impl Decode<Email> { fn decode(j: Json): Result<Email, Text> { ... } }` (and name `Decode.Email` in the type's `for` list) to decode one through your own checks. A record with an `Email` in it then decodes that field through them too, as one with a `std.Date` reads `"2026-11-30"`.
- What is written: the same types, by `Json.from(x)`, `Json.encode(x)`, `Response.json(status, x)` and the answer of a handler. This is the built-in trait `Encode`. An opaque type has none until you say how it is written, because its structure is for its own functions only: `impl Encode<Email> { fn encode(e: Email): Text { e.address } }`, named in the `for` list as `Encode.Email` if it looks inside. `encode` may give a `Text`, an `Int`, a `Bool`, or any `Json`. Every record, list and answer that holds an `Email` then writes that. `Json.object(names, values)` makes an object whose field names your code works out.
- A query, a path and a form send texts, and the type of each field reads its own. That can be a `Text`, an `Int`, a `Bool`, a type of yours whose constructors take no arguments, one with an `impl Decode`, such as an `Email` or a `std.Date`, or an `Option` or a `List` of one of these. So `type Search = { from: std.Date, most: Option<std.Dec>, sort: Sort }`, with `type Sort = Newest | Oldest`, fits `?from=2026-11-30&sort=Newest`, and `?from=today&sort=Newest` is a `400`, `query: from: expected a date such as 2026-12-20`. Each is written as in JSON, so a `std.Duration` is a number of milliseconds. A record, a `std.Set` or a `std.Map` can't come from a form, which the checker says.
- A query and a form can send several values under one name, as a group of boxes or a `<select multiple>` does. A `List` has all of them, in order: with `days: List<Day>`, `?days=Mon&days=Tue` is `[Mon, Tue]`, and without any `days` the list is empty, whatever its default. Values that are empty are left out, but for a `List<Text>`. A field that isn't a list takes one: `?page=1&page=2` is a `400`, `query: page takes 1 value, found 2`. By hand, `Request.queryAll(req, "days")` and `Request.formAll(req, "days")` give every text, and `Request.query` and `Request.form` the first. A path has one text for each of its names.
- A field with a default may be left out: `type Search = { q: Text, #[default(1)] page: Int }` has `page: 1` for `?q=milk`, and `?page=2` is a `400`, `query: q is required`. That holds for JSON, a query and a form. A `null` is still what it always is. A query or a form can also send a field empty: a text is `""` then, an `Option` is `None`, and a number, a date or a choice is its default. The default is plain data, and it also says what the field is in rows that were stored before it ([Changing the row type](#changing-the-row-type)).
- A `Bool` in a query or a form is `true` for `true`, `on`, `yes` and `1`, `false` for `false`, `off`, `no` and `0`, and anything else is a `400`. Browsers don't send a box that isn't checked, so one that is left out is `false`, whatever its default says.
- Text is UTF-8. What isn't, such as an `é` from a program that still sends Latin-1, is a `400` where your code reads it as text, by hand as well: `the body is not UTF-8 text`, `query: q is not UTF-8 text`. `Request.bodyBytes(req)` has the body as it came.
- A field a request may leave out unchanged, as in the body of a `PATCH`, is a `Patch<Text>`: `Keep` when the field is missing, `Set("new")` when it has a value, and a `400` when it is `null`. A field that may be set to `null` is a `Patch<Option<Text>>`, and `null` is `Set(None)`. `std.Patch.or(body.value.title, note.title)` is the new value, or the old one for `Keep`.
- std's types say it for themselves: a `std.Date` is `"2026-11-30"`, a `std.Instant` `"2026-12-20T09:00:00.000Z"`, a `std.Duration` its milliseconds, a `std.Dec` its exact digits as text (`"9.99"`), a `std.Set` a list, and a `std.Map` an object when its keys are written as text or as whole numbers (`{"oslo": 3}`), otherwise a list of `{"first": key, "second": value}`.
- Inside a handler you can still decode by hand. `Request.decode(req)` reads the body into the record the caller asks for, with an annotation (`let body: NewItem = Request.decode(req)?;`), `Json.decode(j)` does the same for a `Json` you already have, and `Request.bearer(req)` is the token of `Authorization: Bearer ...`, or `None`. On an `Err`, `?` returns that error from the function at once, and otherwise it unwraps the `Ok` value.
- `HttpError` is a record, `{ status: Int, code: Text, message: Text }`. Make one with `HttpError.new(status, message)` (the code is the status's word, as for `Response.error`), `.badRequest`, `.unauthorized`, `.forbidden`, `.notFound`, `.conflict`, or as a record literal for a code of your own. `Response.fromError(e)` turns one into a `Response` by hand. Its status must be 400 to 599.
- To stop a handler in one line, `let note = std.Option.okOr(Table.get(notes, id), HttpError.notFound("no such note"))?;` takes what must exist, and `std.Result.ensure(note.owner == caller.id, HttpError.forbidden("not yours"))?;` checks what must hold.

A `Result` whose error is not an `HttpError` (or a `Response`) has no answer of its own, so `promote` refuses it as a handler. `?` on such a `Result` inside a handler says how to convert it: `std.Result.mapErr(r, HttpError.badRequest)?`. It refuses an error further inside too, as in `Option<Result<Text, HttpError>>`, because that would go out as data with a `200`: return a `Result<Option<Text>, HttpError>`. When nothing says which record to decode into, the checker asks for the annotation (`S0324`).

A handler that takes typed parameters works the same in a router and on a `--route`. Only a `--route` can also pass the path's parts and the body by place, as at the start of this section, and then all of them: next to a `Body<T>`, read the path with `Path<T>`.

Or give your own type an answer with the built-in trait `Respond`. Promote looks for an impl for the handler's declared return type (or, for a `Result`, for its `Ok` and its `Err` types) and serves the route through it:

```shadow
type OAuthError = { error: Text, description: Text }
impl Respond<OAuthError> { fn respond(e: OAuthError): Response { Response.json(400, e) } }

fn auth.token(form: FormBody<TokenForm>): Result<Text, OAuthError> { ... }   // Err(e) answers 400 {"error": ...}
```

`promote` says `POST /token answers auth.token through err Respond.OAuthError`, and the route's hash includes the impl's, so changing the impl changes the routes it answers (and they need approval like any other change). The same goes for `Extract` impls. Only your own types are looked up: `Text`, `HttpError`, `Response` and the other built-in types answer as before. An `Option<Order>` is answered through the impl for `Order` as well, and its `None` is a `404`. A `List<Order>` is JSON.

### One router for the whole app: guards, layers and a fallback

Once an app has more than a few routes, two things repeat: the `--route` lines, and the first lines of every handler (who is calling, logging). A **router** is the routes as a value, built by one function. A **guard** runs before the handlers under it and hands them a value, and a **layer** wraps them, to do something before and after each one.

[`15-routers.shd`](../examples/tutorial/15-routers.shd) is a notes API with both:

```sh
mkdir ../router && cd ../router
cp ../tutorial/15-routers.shd notes.shd
shadow init
shadow dev
```

This is the heart of it. Your file has the bodies left out here, written as `...`:

```shadow
type Caller = { name: Text, admin: Bool }
type NoteAt = { id: Text }

// A guard: Ok(caller) goes to every handler under it, as its first argument;
// Err is the answer, and the handler never runs.
fn notes.caller(req: Request): Result<Caller, HttpError> { ... }

// A guard inside another gets the outer one's value first.
fn notes.admin(c: Caller, _req: Request): Result<Caller, HttpError> {
  if c.admin { Ok(c) } else { Err(HttpError.forbidden("admins only")) }
}

// A layer: generic over what it wraps, so a route's effects are Log and the handler's.
// <e> is an effect variable (section 17): whatever effects `next` has, the layer has too.
fn notes.logged<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Log, e} {
  let res = next(req);
  Log.info(Request.method(req) ++ " " ++ Request.path(req) ++ " " ++ Int.toText(Response.status(res)));
  res
}

fn notes.list(_c: Caller): List<Text> / {Db} { Db.keys("note:") }
fn notes.show(_c: Caller, at: Path<NoteAt>): Option<Json> / {Db} { Option.andThen(Db.get("note:" ++ at.value.id), Json.parse) }

fn notes.router(): Router {
  let signedIn: Router<Caller> = Router.routes([
    Route.get("/", notes.list),
    Route.post("/", notes.create),
    Route.get("/:id", notes.show),
    Route.with(notes.admin, Router.routes([Route.delete("/:id", notes.remove)])),
  ]);
  let app = Router.all([
    Router.routes([Route.get("/", notes.home), Route.any("/health", notes.health)]),
    Router.routes([Router.nest("/notes", Router.routes([Route.with(notes.caller, signedIn)]))]),
  ]);
  Router.fallback(Router.layer(app, notes.logged), notes.missing)
}
```

The other handlers (`notes.create`, `notes.remove`, `notes.home`, `notes.health`, `notes.missing`) are ordinary functions of the same kind.

```sh
curl localhost:8080/notes                                                     # 401: the guard's Err
curl localhost:8080/notes -H "authorization: Bearer bob-token"                # []
curl -X DELETE localhost:8080/notes/milk -H "authorization: Bearer bob-token" # 403 admins only: the inner guard
curl -i -X PUT localhost:8080/notes                                           # 405, with allow: GET, HEAD, POST, OPTIONS
curl localhost:8080/nope                                                      # 404: the fallback
```

The terminal with `shadow dev` shows what the layer logs for each of them. An environment that never had a route takes those of the function called `router`, or of the only router the code has, as `dev` does here. For another one, say which: `shadow env set dev --router notes.router`.

`Router<Caller>` is a router whose handlers expect a `Caller` first, and `Route.with(notes.caller, signedIn)` is what supplies one. The checker follows this, so a handler under the wrong guard is a type error at `shadow save`, pointing at the router function. A bare `Router` means `Router<Unit>`: routes that need nothing in front of them, which is what `--router` takes.

`promote` runs `notes.router()` once and checks every route it produces as if it were a `--route`: the handler's extractors and return type, overlapping routes, and the effects of everything in front of the handler against the grants (`GET /notes: {Db, Log}`: `Db` from the handler, `Log` from the layer). The server then serves that table, so a router costs nothing per request. Stop `shadow dev`, put the app on `dev`, and look at what runs for each route:

```sh
shadow save --promote
shadow env show dev
```

```
  Routes     from notes.router
             GET /              notes.home     layer notes.logged
             ANY /health        notes.health   layer notes.logged
             GET /notes         notes.list     layer notes.logged, guard notes.caller
             POST /notes        notes.create   layer notes.logged, guard notes.caller, reads body NewNote
             GET /notes/:id     notes.show     layer notes.logged, guard notes.caller, reads path NoteAt
             DELETE /notes/:id  notes.remove   layer notes.logged, guard notes.caller, guard notes.admin, reads path NoteAt
             FALLBACK           notes.missing
```

That is enough to build an API with. The rest of this lesson says what else routers can do.

- `Route.get/post/put/patch/delete(pattern, handler)`, and `Route.any` for every method (a route for the method itself wins over it). Patterns are those of `--route`: `:name` segments and a last `*rest`.
- `Router.routes([...])` makes a router, `Router.nest("/notes", r)` mounts one under a prefix, and `Router.all([a, b, c])` joins a list of routers (at most one of them may have a fallback). `Router.merge(a, b)` joins two.
- `Route.with(guard, r)`: a guard is `fn(req: Request): Result<c, HttpError>` (or `Result<c, Response>`). Its `Ok` value is the first argument of each handler under it, followed by the handler's extractors. A guard inside another takes the outer one's value first: `fn(outer: C, req: Request): Result<d, HttpError>`.
  A guard is also how an app hands its own functions and tables to routes it didn't write. A library's handlers take a value with an effect variable, `fn auth.ask<e>(s: auth.Setup<{e}>, req: Request): Response / {e}`, its routes are a `Router<auth.Setup<{e}>>`, and the app mounts them under a guard that returns, say, an `auth.Setup<{Net<Mail>, Secrets}>`. Each route then performs exactly what that type names.
- `Router.layer(r, layer)`: a layer is `fn(req: Request, next: fn(Request) -> Response / {e}): Response / {..., e}`. It wraps every route of `r` (the fallback too, if `r` has it). The last layer added is the outermost.
- `Router.fallback(r, handler)` answers what no route matches. Only the outermost router has one. Without one, an unmatched request gets a JSON `404` (`{"error":{"code":"not_found","message":"no route for GET /nope"}}`); a browser gets a page. On `dev`, opened on your own machine, that page lists the routes there are.
- **Methods.** A path that matches with the wrong method gets `405` with an `Allow` header, before the fallback. A `GET` route also answers `HEAD` (with no body), and `OPTIONS` gets `204` with `Allow` unless a route or a CORS policy answers it.
- Handlers, guards, layers and extractor impls in a router must be named functions, not lambdas, so the evidence can name them. A router function takes nothing and performs no effects (`fn notes.router(): Router`). Routes from a router and `--route`s can be mixed, but not for the same route. `--no-router` stops using it, and `--unroute "GET /x"` drops one `--route`.
- Builtin layers:
  - `Layer.rateLimit(key, perMinute, burst)`, with `key` a function from the request to a text, such as `fn app.ip(req: Request): Text { "ip:" ++ Request.clientIp(req) }`. Over the limit it answers `429` with `retry-after`, and the routes need the `RateLimit` grant. `Layer.rateLimitBy(rule, refuse)` does the same with the bucket and rate from `rule: fn(Request) -> RateRule` per request (which may have effects such as `Config`), and the refusal from `refuse: fn(Int) -> HttpError`, given the seconds to wait.
  - `Layer.sameOrigin(["https://app.example"])` refuses a state-changing request whose `Origin` header is not listed: the rule against cross-site form posts riding on a cookie. `Layer.requireHeader("x-app-page", "1")` refuses a request without that header.
  - `Layer.timeout(2000)` stops what it wraps after 2000 ms of wall time and answers `503`, with `retry-after` only if nothing had been changed yet. Writes already made are not undone. It only counts time when serving: in tests it does nothing. A request without this layer is stopped the same way after 60 seconds, and the layer takes the place of that limit, so it can also allow more (up to 600000 ms). The limit is for working out the answer: a streamed body, a socket, an open live view and work in the background go on for as long as they need.
  - `Layer.requestId` takes `x-request-id` from the request (if your proxy sets one) or makes one, puts it on the response and on every line of the log that is about that request. `Request.id(req)` reads it (`None` without the layer). In tests the ids are numbered, `req-1`, `req-2`, so answers stay the same from run to run.
  - `Layer.securityHeaders(SecurityHeaders { hsts, frameAncestors, referrerPolicy })` adds the headers pages usually want, with checked values, unless the handler set them itself: `hsts` is the `Strict-Transport-Security` max-age in seconds (0 for none), `frameAncestors` lists who may show the page in a frame (`["none"]`, `["self"]` or origins), and `referrerPolicy` is a `Referrer-Policy` value such as `"strict-origin-when-cross-origin"`. Without the layer nobody may show a page in a frame, and its `Referrer-Policy` is `same-origin`. `nosniff` and a Content-Security-Policy are always set.
  - `Layer.etag` gives a `200` answer to `GET` an `ETag` (the body's sha256) and answers `304` when the browser already has it. Because handlers are pure, the same code and request give the same body, so this is exact.
- The server compresses text, JSON and HTML answers of 1 KiB or more with `gzip` or `br` when the client accepts it. Event streams, sockets and files that are already compressed are left alone. A compressed answer's `ETag` becomes weak (`W/"..."`), and `Layer.etag` still matches it.

**Body limits, CORS and pictures.** Some rules hold whatever a handler does, so they are route settings rather than layers. Write them on a router, and they apply to every route in it. [`16-web-settings.shd`](../examples/tutorial/16-web-settings.shd) is an app that uses them, with a test for each:

```shadow
fn app.router(): Router {
  let api = Router.cors(Router.routes([...]), Cors {
    origins: ["https://app.example"], methods: ["GET", "POST"], headers: ["content-type"],
    credentials: false, maxAge: 600,
  });
  let imports = Router.limit(Router.routes([Route.post("/import", app.import)]), Limits { body: 8 * 1024 * 1024 });
  let pages = Router.images(Router.routes([Route.get("/", app.home)]), ["https://images.example.com"]);
  Router.all([api, imports, pages])
}
```

`Router.limit(r, Limits { body })` is the largest body the routes of `r` read, from 0 to 32 MiB, or to 1 TiB for a route that reads its body [as it arrives](#streaming-requests-that-arrive-in-parts). Without it the limit is 1 MiB, and 10 MiB for multipart uploads. A live view goes by it too: its page sends that much text at once, from a form or a field, and says so when it is more. `Router.cors(r, Cors { ... })` lets pages from the listed origins call those routes from the browser: the server answers the browser's preflight `OPTIONS` request from the policy, and adds `Access-Control-Allow-Origin` to answers for a listed origin. Any other origin gets no CORS headers, so the browser blocks it. A limit on an inner router wins over one around it, and a route takes one CORS policy. Promote refuses `credentials: true` with `origins: ["*"]` (browsers refuse it too) and two different policies on one path, since the browser's preflight asks the path. CORS opens reading to other origins, not writing: keep `Layer.sameOrigin` on cookie-authenticated routes that change things. `Router.handle` applies the same settings, so a test can send a preflight or an oversized body.

`Router.images(r, sites)` names the other sites whose pictures the pages of `r` show. Without it, browsers show only the app's own pictures (assets, uploads, routes) and those written into the page as `data:`. `"https://*.example.com"` stands for every site below example.com, and `["*"]` for any site at all. A router inside another one adds its sites to those of the outer one. What a page loads later (`live-src`, section 12) goes by the settings of the page it is in, and an address of your own that redirects to another site counts as that site. `shadow dev` prints a line when a browser leaves a picture out.

Settings are signed into the environment record with the routes. The review of a version shows which ones it changes (`pictures from https://images.example.com: GET /`, `calls by pages of https://app.example (GET, POST; header content-type): POST /notes`). A new site and wider CORS count as doing more than before, so an environment that asks people to approve only that asks for these too.

**Testing a whole router.** Guards, extractors and handlers are plain functions, so tests can call them one at a time (`notes.admin(Caller { name: "bob", admin: false }, req)`). To test what the server would do, with guards, layers, `405`s and the fallback, send a request through the router:

```shadow
test deleteNeedsAToken {
  let res = Router.handle(notes.router(), Request.new("DELETE", "/notes/n1", ""));
  Response.status(res) == 401          // notes.caller refuses before notes.admin runs
}
```

`Router.handle` flattens the router exactly as promote does and runs the matching route with the test's fake effects. It answers as the server answers a program, so an error is JSON there, never a page, and a write that breaks a rule of its table is a `409`. It performs the `Test` effect, which no environment can grant, so only tests can call it.

### Cookies and uploads

[`08-live.shd`](../examples/tutorial/08-live.shd) is a small chat room, which signs people in with a cookie and takes files. The next section goes on with it, for its live updates.

```sh
mkdir ../chat && cd ../chat
cp ../tutorial/08-live.shd chat.shd
shadow init
shadow env set dev --route "POST /login=chat.login" --route "POST /rooms/:room=chat.post" \
  --route "GET /rooms/:room/events=chat.follow" --route "GET /rooms/:room/socket=chat.socket" \
  --route "POST /files=chat.upload" --route "GET /files/:sha=chat.file"
shadow dev
```

**Cookies.** `Response.withCookie(res, name, value)` sets one with safe defaults, and `Request.cookie(req, name)` reads it back. `Response.withCookieFor` adds a lifetime in seconds, and `Response.expireCookie` removes one. The value can be any text. What a cookie can't hold is encoded on its way (`Ann Lee` as `Ann%20Lee`), so a value can't smuggle in extra attributes. Cookies are `Secure`, except when the request came over plain HTTP to a loopback address (`localhost`, `127.0.0.1` or `[::1]`, with no proxy headers): browsers and HTTP clients drop `Secure` cookies sent over `http://`, so a local `shadow serve` leaves it off and sign-in works there too. Over HTTPS, or from any other host, it stays.

```sh
curl -si -X POST localhost:8080/login -d "name=ada"
```

```
set-cookie: name=ada; Path=/; HttpOnly; SameSite=Lax
hello ada
```

To choose the attributes yourself, `Response.withCookieOpts(res, name, value, opts)` takes a `CookieOptions` record. Start from `Cookie.defaults()` and change what you need: `CookieOptions { sameSite: "Strict", maxAge: Some(604800), ..Cookie.defaults() }` is a week-long session cookie that browsers never send with a request from another site. `sameSite` is `Strict`, `Lax` or `None`; `httpOnly: false` lets the page's script read the cookie; `path` must start with `/`, and a name starting with `__Host-` needs path `/`. `Secure` is not an option: every cookie has it, with the same loopback exception as above. `maxAge: Some(0)` removes the cookie.

`Request.form(req, name)` reads a field from a urlencoded form, like the one above, or from a multipart form.

**Uploads.** A `multipart/form-data` request may be up to 10 MiB, with up to 1,000 fields and files. Each file is an `Upload` record with `field`, `filename`, `contentType`, `size` and `sha256`. `Request.file(req, "file")` finds the one in a form field, and `Request.files(req)` lists them all. `Request.fileBytes(req, upload)` is what is in it, as `Bytes`. The chat room keeps pictures: `curl -F "file=@pic.png" localhost:8080/files` answers with the address of the one you sent, such as `/files/98ea6e4f216f2fb4...`. This handler reads a text file instead:

```shadow
fn imports.create(req: Request): Response {
  let Some(file) = Request.file(req, "file") else { Response.badRequest("attach a file in the field file") };
  let Some(text) = Bytes.toText(Request.fileBytes(req, file)) else { Response.badRequest("the file is not UTF-8 text") };
  Response.ok("${file.filename} has ${List.length(Text.split(text, "\n"))} lines")
}
```

The bytes stay in the server's memory for that request only. `Files.save(upload)` keeps them, stored under their sha256, and needs `Db`. In a test, `Request.withFile(req, "file", "a.csv", "text/csv", "sku,qty\nA1,3")` attaches a file. `Response.file(sha, contentType)` serves a stored file, always with `nosniff`. HTML, SVG, XML and scripts are sent as downloads, never shown inline, so an uploaded page can't run as your site.

That holds each file in memory. For videos, backups and other large files, `Files.receive(req)` saves them as they arrive instead, 4 MiB at a time:

```shadow
table videos: Table<Text, Upload>

fn videos.create(req: Request): Result<Response, HttpError> / {Db, Receive} {
  let sent = Files.receive(req)?;
  let Some(video) = Request.file(sent, "video") else { Err(HttpError.badRequest("attach a video")) };
  Table.put(videos, video.sha256, video);
  Ok(Response.created(video.sha256))
}

fn videos.router(): Router {
  Router.limit(Router.routes([Route.post("/videos", videos.create)]), Limits { body: 5 * 1024 * 1024 * 1024 })
}
```

It gives back the request with its form read, so `Request.form`, `Request.file` and `Request.files` work on it as above, and each file is saved already, as `Files.save` would. A body that is not a multipart form, such as `curl --data-binary @film.mp4`, is one file with no name. When the body is over the limit, breaks off or is no valid form, `?` answers with that error and nothing of an unfinished file is kept. `Response.file` sends a large file in parts too. To look at a body yourself as it comes, see [Streaming](#streaming-requests-that-arrive-in-parts).

---

## 11. Keeping data: typed tables

Apps keep their data in tables. This lesson is a to-do list that grows: it gets a search, a limit, and a new field after there are rows. It uses `shadow promote` and `shadow serve` rather than `shadow dev`, because what happens to the rows when a new version goes live is half of the lesson.

### Data that outlives a deploy: typed tables

`Db` stores plain text under text keys, so nothing checks what you put there. A **table** holds rows of one declared type, and the type checker knows it. This is [`07-tables.shd`](../examples/tutorial/07-tables.shd):

```shadow
type Todo = { title: Text, done: Bool }

// The table's name is where its rows live. Keys are Text or Int.
table todos: Table<Text, Todo>

// insert only creates: it answers false when the id is taken.
fn todos.add(id: Text, title: Text): Response / {Db} {
  if Table.insert(todos, id, Todo { title: title, done: false }) {
    Response.created("added " ++ id)
  } else {
    Response.conflict("todo " ++ id ++ " already exists")
  }
}

fn todos.get(id: Text): Option<Todo> / {Db} {
  Table.get(todos, id)
}

// update reads the row, runs a pure function, and writes only if nobody
// changed the row in between; otherwise it reads again and retries.
fn todos.finish(id: Text): Option<Todo> / {Db} {
  Table.update(todos, id, fn(t: Option<Todo>) => Option.map(t, fn(x: Todo) => Todo { title: x.title, done: true }))
}

fn todos.open(): List<Todo> / {Db} {
  List.filter(Table.rows(todos), fn(t: Todo) => !t.done)
}
```

Table operations use the `Db` effect, so the same grants apply. `Table.get`, `put`, `delete`, `keys`, `rows` and `count` do what they say. Two of them matter when many requests, or many servers, write at once:

- `Table.insert` only creates. If two requests insert the same key at the same moment, exactly one gets `true`.
- `Table.update` and `Table.swap` only write if the row is still what they read, so concurrent updates never lose a write. A counter bumped by 20 requests at once ends at 20. If others keep changing the row before `Table.update` is done, it gives up in the end: nothing is written, and the request is answered with `503`.

Give tables, and the fields of a row, names that differ in more than their case. `user` and `User` are one table to SQLite, so `promote` refuses a version that has both.

Serve it:

```sh
mkdir ../todos && cd ../todos
cp ../tutorial/07-tables.shd todos.shd
shadow init
shadow env set dev --route "POST /todos/:id=todos.add" --route "GET /todos/:id=todos.get" --route "GET /todos=todos.open"
shadow save --promote
shadow serve
```

Then use it from the second terminal, in the same folder. Keep the server running for the rest of the lesson; it goes along with each version you promote.

```sh
curl -X POST localhost:8080/todos/1 -d "water plants"   # added 1
curl -X POST localhost:8080/todos/1 -d "again"          # todo 1 already exists (409)
curl localhost:8080/todos                               # [{"done":false,"title":"water plants"}]
```

### Queries, rules and joins

**Some of the rows.** `todos.open` loads the whole table and keeps some of it. That is fine for a few hundred rows. For more, have the database look: with the library `shadowlang/db` you write a query, and only the rows that it finds are loaded. Section 18 has more on libraries; adding one is a single command:

```sh
shadow lib add shadowlang/db
```

Add this at the end of `todos.shd`:

```shadow
type Search = { q: Option<Text> }

/// The first twenty open todos with this in the title, by title.
fn todos.search(search: Query<Search>): List<Todo> / {Db} {
  db.from(todos)
    |> db.where(db.eq(.done, false))
    |> db.where(db.containsIgnoreCase(.title, Option.withDefault(search.value.q, "")))
    |> db.orderBy(db.asc(.title))
    |> db.limit(20)
    |> db.all
}
```

```sh
shadow env set dev --route "GET /search=todos.search"
shadow save --promote
curl "localhost:8080/search?q=PLANTS"                   # [{"done":false,"title":"water plants"}]
```

`.title` names a field of the row, and the checker knows its type, so `db.eq(.done, "no")` is an error. Several `db.where` must all hold; `db.or` and `db.not` make other conditions, and `db.whereSome(.list, wanted)` keeps every row when `wanted` is `None`. In place of `db.all`, `db.first` gives one row or `None`, `db.exists` whether there is one, `db.count` how many there are, and `db.page` a page and where the next one starts. `shadow doc db` has the rest. For a row whose key you know, `Table.get` is quicker still.

Once the library is there, `shadow save` warns about code that loads a whole table to use some of its rows (`whole_table`, section 8).

**Rules that every row keeps.** Some things have to be true of every row, whichever code writes it: no two customers have the same address, and an invoice belongs to a customer who exists. The same library has rules for that, which stand above a table in `#[..]`:

```shadow
type Customer = { name: Text, email: Text }
type Invoice = { number: Text, customer: Int, status: Text, due: Text }

#[db.unique(.email)]
table customers: Table<Int, Customer>

#[db.unique(.number), db.references(.customer, customers)]
#[db.index(.status) |> db.then(.due)]
table invoices: Table<Int, Invoice>
```

- **`db.unique`**: no two rows have the same in this field. With `|> db.then(.other)`, no two have the same in both.
- **`db.references`** (a foreign key): the field holds the key of a row in the other table, and that row exists. An invoice for a customer who doesn't exist is not written, and a customer who has invoices is not deleted. With `|> db.cascade`, the invoices are deleted along with their customer. An `Option` field takes `db.mayReference` instead, and with `|> db.clear` it becomes `None` when the row it refers to is deleted.
- **`db.index`**: the database finds rows by these fields without looking at all of them. No answer changes, only how fast a query gives it, which shows from about ten thousand rows on.

The database keeps these rules, so they also hold when two requests write at the same moment. Tests keep them too. A write that breaks a rule is not made, and its request gets a `409` that names the field:

```
{"error":{"code":"conflict","message":"there is already one with the same email"}}
```

To answer in your own words, write inside `db.attempt`. Its `Err` has the `rule`, the `table` and the `fields` (of one rule, if the write breaks several):

```shadow
fn customers.join(id: Int, customer: Customer): Response / {Db} {
  match db.attempt(fn() => Table.insert(customers, id, customer)) {
    Ok(_) => Response.created("welcome"),
    Err(no) => Response.conflict("somebody else has this ${Text.join(no.fields, " and ")}"),
  }
}
```

A table that has rows already can get a rule. If some of them break it, `promote` says so, and the server stays on the version before until they are put right:

```
  the server stays on lively-brook c68ccf: table customers: 2 rows have the same `email` as another row, and the new version says that no two may
```

A rollback waits for nobody. If rows written since then break a rule of the version it goes back to, that version runs without the rule, and the server's log says so. A reference still holds there for every row that is written from then on. The next version that you promote is held to all of its rules again.

**Joins.** `db.with` adds to each row of a list the one that it refers to, and reads all of those at once:

```shadow
/// The first fifty open invoices, each with its customer.
fn invoices.open(): List<db.With<Invoice, Customer>> / {Db} {
  db.from(invoices)
    |> db.where(db.eq(.status, "open"))
    |> db.orderBy(db.asc(.due))
    |> db.limit(50)
    |> db.all
    |> db.with(.customer, customers)
}
```

Of each item of this list, `row` is the invoice and `other` its customer, an `Option`.

### Several rows at once

Those change one row each. When what you write depends on other rows, or several changes belong together, put it all in one **transaction**. This is [`17-transactions.shd`](../examples/tutorial/17-transactions.shd), which goes with the todos:

```sh
cp ../tutorial/17-transactions.shd limited.shd
shadow save
shadow test todos.addLimited
```

```shadow
// At most 100 open todos: two requests can't both take the last place.
fn todos.addLimited(id: Text, title: Text): Response / {Db} {
  let added = Table.atomic(fn() => {
    if List.length(todos.open()) < 100 { Table.insert(todos, id, Todo { title: title, done: false }) } else { false }
  });
  if added { Response.created("added " ++ id) } else { Response.conflict("no room for " ++ id) }
}
```

`Table.atomic(f)` runs `f` as if nothing else were running, and gives what `f` gives. `f` sees the rows as they were at one moment, plus its own changes, and those go in together when it ends. If `f` fails or answers `Err`, none of them do, so it can answer `Err("no room")` after it has written something. Any other answer keeps the changes, `None` too. Something that has to stay although the answer is no, such as a count of failed tries, is written after the transaction.

- **It may run more than once.** When another request changes what `f` read, `f` starts again on the rows as they are now. If that happens 20 times in a row, `Table.atomic` fails, and the request is answered with 503 and "try again". Where your code can do something better then, `Table.tryAtomic` gives `None` instead, and otherwise `Some` with the result.
- **It only touches tables.** Nothing else can be taken back, so `Http.send`, `Db.put` or saving a file inside `f` is an error. Queue a job there instead (section 13): it is queued only if the transaction goes in.
- **Keep it short.** With SQLite, everyone else who writes to the tables or runs a `Table.atomic` waits until `f` ends. With Postgres they carry on, but the more rows `f` reads, the likelier it has to run again.

A `Table.atomic` inside another is part of it. If the inner one answers `Err`, or fails and the outer one catches that, only the inner one's changes are taken back. What a function writes that runs later, such as the body of `Response.stream`, is not part of the transaction.

### Changing the row type

Rows written today will still be there after the next deploy. For most changes, the new type itself says what becomes of them:

```shadow
type State = Open | Done | #[was("Open")] Late    // a new value, which the version before reads as `Open`

type Todo = {
  #[was("title")] text: Text,                     // a field with another name
  #[default(0)] rank: Int,                        // a new field, which is 0 in rows from before
  due: Option<Text>,                              // a new field that may be missing
  state: State,
}
```

The rows move by that at the next `promote`, and a rollback takes them back. "Renaming a field", "A new field with a default" and "New values", below, have the details. Other labels on the fields (section 17) leave the rows as they are.

Any other change needs a migration: two functions, one for the way there and one for the way back. To see how, give todos a due date. Change the type in `todos.shd`:

```shadow
type Todo = { title: Text, done: Bool, due: Text }
```

`shadow save` now names every place that makes a `Todo` without one. Write `due: ""` in those of `todos.add`, of the test in `todos.shd` and of `todos.addLimited` in `limited.shd`. In `todos.finish`, copy what the row has: `Todo { done: true, ..x }`. Then:

```sh
shadow save --intent "todos have a due date"
shadow promote
```

The code is saved, but `promote` stops it, because the rows on `dev` are of the old type:

```
✗ stately-cedar f78ed8 can't go to dev yet
  ✗ table todos: dev holds rows written as an earlier Todo, and no migration leads from them to the
    new Todo
    help: with `#[default("")]` before `due` (or as an `Option`), the rows need none; otherwise name
          the earlier type (`shadow rename '#b7faa7078c' TodoV1`), write functions from TodoV1 to
          Todo and back, and declare them in the table: `from TodoV1 up todoFromV1 down todoToV1`
```

Here a default would do. When the new field has to be worked out from the others, write the migration. The old `Todo` still exists under its hash. Give it a name:

```sh
shadow rename '#b7faa7078c' TodoV1
```

Then add the two conversions to `todos.shd`, and list them in the table that is there:

```shadow
fn todoFromV1(old: TodoV1): Todo {
  Todo { title: old.title, done: old.done, due: "" }
}

fn todoToV1(t: Todo): TodoV1 {
  TodoV1 { title: t.title, done: t.done }
}

table todos: Table<Text, Todo> {
  from TodoV1 up todoFromV1 down todoToV1
}
```

```sh
shadow save --intent "bring the todos along" --promote
```

```
✓ dev is now loyal-tundra 48f64e
  + bring the todos along
  + Add TodoV1
  + todos have a due date
  + Add todos.addLimited
  ~ POST /todos/:id, GET /todos/:id, GET /todos, GET /search run changed code
  both tests pass
  table todos: 1 row moved to the new Todo
```

Before serving the new version, the server migrated the table: in one transaction, every row went through `todoFromV1`, and no request ran on the new version until that had finished. With many rows that takes a while. Until then the version before goes on answering, also on a server that starts meanwhile, and a write waits for up to 20 seconds. After that it is not made, and its request is answered with `503`.

```sh
curl localhost:8080/todos/1     # {"done":false,"due":"","title":"water plants"}
curl -X POST localhost:8080/todos/2 -d "call mom"   # added 2
```

Migrations must be pure functions of one row (no effects), so the server can run them inside that transaction and run them again if it has to. The `down` function is what makes rollback safe. Roll back, and the server brings the table back through `down` before the old version serves, so it reads rows the new one wrote:

```sh
shadow rollback dev
curl localhost:8080/todos       # [{"done":false,"title":"water plants"},{"done":false,"title":"call mom"}]
```

The old `Todo` has no room for `due`, so the rows lose it, but the database doesn't. What a migration drops is kept beside the table. Had one of the two been due on Friday, `rollback` would say so:

```text
  table todos: 2 rows moved back to the earlier Todo; 1 had fields it has no room for (due), kept for `shadow forward dev`
```

`shadow forward dev` then gives the row its Friday back. It works in both directions: if the new type leaves out a field, a rollback brings its values back. Changes made in between win. A field that was changed keeps the change, and a row that was deleted stays deleted. A kept field goes for good once no version you can roll back or go forward to uses it.

Without a `down`, the change is **one-way**: nothing is kept, and what `up` drops is gone. `promote` then wants `--one-way`, and where changes need approvals it also asks a person. Once the table has moved to the new shape, `rollback` refuses, because the old code couldn't read it. You roll forward with a fix instead.

**Renaming a field.** What follows is for looking up; you can stop the server and go on to the next section. Write the old name before the field, and the rows move by themselves, in both directions:

```shadow
type Todo = { #[was("title")] text: Text, done: Bool }
```

```
  table todos: rows an earlier Todo (#b7faa7078c) -> Todo (#d7da0bf924), title is now text
```

A rollback gives the field its old name back, with the values the new version wrote. If you rename it again, name both, the newest first: `#[was("text"), was("title")] summary: Text`. If you leave `was` out, `promote` stops the change and suggests it when one field went and one of the same type came. It works for a record inside a row too, but not for an opaque type or a type that contains itself. Once no environment has rows with the old name, you can take `was` out again; that moves no rows.

`#[..]` is an **attribute**: it says something about the field, for whoever looks at the type. `was` and `default` are built in, and libraries define others (section 17). Above a table, `#[..]` holds the rules that its rows keep.

**A new field with a default.** `#[default(..)]` says what a new field is in the rows from before:

```shadow
type Todo = { title: Text, done: Bool, #[default(0)] rank: Int }
```

A default is plain data, written as in code: a number, a text, a list, a record, or a constructor such as `Low` or `Some("later")`. For a date, a time or a decimal, write what JSON has for it: `#[default("2026-01-01")] since: Date`, `#[default("0.00")] price: Dec`. A request that leaves the field out gets the default too ([Reading JSON bodies](#reading-json-bodies-extractors-and-httperror)). Code that makes a `Todo` still writes every field, so you can't forget the new one. Once every environment has the field, you can take the default out again; that moves no rows.

**New values.** A type such as `Open | Done` can get another value, and the rows stay as they are. But after a rollback, the version before would find a value in them that it doesn't know. So say what it reads instead:

```shadow
type State = Open | Done | #[was("Open")] Late
```

After a rollback, a todo that is `Late` is `Open`, and `shadow forward` makes it `Late` again. That also holds for what a value has with it, as in `#[was("Open")] Blocked(Text)`. Without `was`, `promote` stops and asks for it. If no value fits, promote with `--one-way`: then a rollback works as long as no row has the new value.

`was` also says what became of a value that is gone. `#[was("Done")] Closed` is its new name, and with `#[was("Late")] Open` the late ones are open from now on.

**Renaming a table.** `shadow rename todos tasks` changes what your code calls the table and nothing else. Its rows stay where they are, and nothing migrates. The database and your environments go on calling it by the name it was made with, so its SQL table is still `todos` and the grant for it is still `Db<todos>`. Commands that name the grant say which table it is: ``Db<todos> (the table `tasks`)``.

A `todos` you declare after that is another table, and it starts empty. The database and the grants call it `todos~2`; your code never sees the number.

A table that a new version no longer uses is not deleted: `promote` says so (`- table todos, its rows stay`). It also tells you when a version brings such a table back, because then its old rows are back too.

### Where the rows are

Tables live in a SQLite database next to the server, `.shadow/data/<env>/app.db` (or inside the folder `--data` names, section 16). There is nothing to install or run. Each table is an ordinary SQL table with one column per field, so `sqlite3`, backups and any SQL tool see your data as it is:

```
$ sqlite3 .shadow/data/dev/app.db
sqlite> .schema todos
CREATE TABLE "todos" (
  "key" TEXT PRIMARY KEY NOT NULL,
  "done" INTEGER NOT NULL CHECK ("done" IN (0, 1)),
  "due" TEXT NOT NULL,
  "title" TEXT NOT NULL
) STRICT;
```

`Int` becomes an integer column, `Text` text, `Bool` 0 or 1, `Bytes` a blob, and an `Option` a column that may be NULL. A type whose constructors take no arguments, such as `type Priority = Low | High`, is kept as their names (`High`). std's dates and numbers are what they are in JSON: a `Date` is the text `2026-11-30`, an `Instant` `2026-12-20T09:00:00.000Z`, a `Duration` its milliseconds, and a `Dec` `3.50` (a `NUMERIC` in Postgres, and text in SQLite, which has no exact decimals). An opaque type around one value is kept as that value: an `Email` with an `address` inside is just `ada@example.com`, and a `std.Set` is a list. Lists, records, other variants and `Json` are plain JSON (`["a","b"]`, `{"Closed":"dup"}`). Fields come in name order.

A query (the library `shadowlang/db`) compares and sorts by every field that isn't kept as JSON, and by those inside a record, such as `.address.city`. Code that asks it for one of the others is refused when you save it (`S0321`).

A database compares what is in the column and can't ask your type's `Eq` and `Order`. For an opaque type they may say something else, as an `Email` that ignores capitals does. So a query takes one only if its own module says that they go by the value inside: `impl Column<Email> {}`, with `Column.Email` in the type's `for` list. That also lets anyone who has an `Email` read this value, as a query has to, so leave it out for a type that hides what it holds.

**Your own managed database.** To keep the rows in a Postgres you run or rent instead, give the server its connection:

```sh
shadow serve prod --db postgres://app@db.example.com/myapp    # or SHADOW_DB=postgres://...
```

The same types become `BIGINT`, `TEXT`, `BOOLEAN`, `BYTEA` and `JSONB`. This is also how several machines serve one environment: they all point at the same database.

Rows mean the same on every database. `JSONB` keeps the names of an object in an order of its own, so two `Json` values with the same names and values are equal (`==`) in whatever order they are written. Postgres has no text with a NUL character (`\u{0}`), so no table takes one, in a row or in a key.

A password goes in the URL (`postgres://app:secret@db.example.com:5432/myapp`), its `/`, `?`, `@`, `:` and `%` written as `%2F`, `%3F`, `%40`, `%3A` and `%25`, and signing in uses SCRAM-SHA-256, Postgres's default. The connection uses TLS when the server offers it, and checks the server's certificate; without TLS, `shadow serve` says so when it starts. Add `?sslmode=require` to refuse a server without TLS, or `?sslmode=disable` for a database on the same private network that has no TLS. Each server keeps up to 10 connections open and shares them between requests; `?pool=30` changes that. When the database has restarted, the server connects to it again by itself.

Either way, migrations run on swap as above. If any row fails, nothing changes and the server keeps serving the version it had, also after a restart. `promote` then ends with an error (exit code 1) that says why, and the server's log names the row. The server tries again by itself. `promote` and `rollback` check the migration paths against what the database holds (the server tells the Hub) without opening it, so a one-way change blocks rollback straight away. Run `shadow gc` with the same `--data` or `--db` as the server, so it can see which stored files the rows use.

A database belongs to one environment: pointing `dev` at `prod`'s database is refused. Database support comes in separate **drivers**, versioned on their own, so a new database release never waits for a new Shadowlang. The SQLite and Postgres drivers are built into `shadow`, and a URL's scheme picks the driver.

---

## 12. Web pages

Shadowlang has three ways to make a page react, and all of them are written in Shadowlang:

| | What it is for | Where its state is |
| --- | --- | --- |
| **Forms and live updates** | Most pages: lists, forms, dashboards | in your tables and the address |
| **Live views** | A page that answers each click and keystroke | on the server, one for each open page |
| **Islands** | A part of a page that needs no server, such as a calculator | in the browser |

Start with the first; the others build on its markup.

### Web pages: markup, forms and live updates

A handler can answer with a web page. You write HTML right in the code, and the checker treats it like any other value of type `Html`. [`11-html.shd`](../examples/tutorial/11-html.shd) is a guestbook:

```sh
mkdir ../guestbook && cd ../guestbook
cp ../tutorial/11-html.shd book.shd
shadow init
shadow env set dev --route "GET /book=book.page" --route "GET /entries=book.list" \
  --route "POST /entries=book.sign" --route "GET /events=book.events"
shadow dev
```

Open `http://localhost:8080/book` in a browser, sign the book, and the list updates in every open tab.

**Markup.** Markup starts wherever a value can start, with `<` right before a tag name:

```shadow
fn book.entry(e: GuestEntry): Html {
  <li><strong>{e.name}</strong>: {e.message}</li>
}
```

- Text between tags is written as is. `{value}` puts a value in: `Text`, `Int`, `Html`, or a `List` or `Option` of them (`None` shows nothing). So `<ul>{List.map(all, book.entry)}</ul>` makes a list.
- Attributes are quoted text (`class="muted"`) or a `{value}` (`href={url}`). Quoted text is taken as it stands, so a text with a value in it goes in braces: `href={"/book/${id}"}`. An attribute's value may be `Text`, `Int`, `Bool` or an `Option` of them. `false` and `None` leave the attribute out, so `checked={done}` does what you mean. An attribute on its own, like `required`, is `true`. An element has each attribute once, so all its classes go into one `class`.
- Every element closes with its own name, or with `/>` when it has no children. `<br>`, `<input>`, `<img>` and the other void elements need neither.
- `<>...</>` groups elements without a wrapper. `&amp;`, `&lt;`, `&middot;` and friends work in text.
- Line breaks and the indentation around them are dropped, and text on one line is kept as written.
- Components are plain functions that return `Html`, called inside braces: `{layout("Home", body)}`. Element names are always lower case, so `<Layout>` is an error that says so.

`Html.page(title, body)` wraps a body in a whole page, with the doctype, the character set, the viewport, the title, a small stylesheet so the page looks decent before you style it (classes `row`, `card`, `muted`, `badge`), and the live script (below). `Html.render(html)` gives the HTML as text, for tests.

**Answering with a page.** A handler that returns `Html` answers `200` with it. `Response.html(status, html)` picks the status. A fragment, such as `book.list`, is a fine answer too.

**Escaping is automatic.** All text is escaped when the page is sent, so a name like `<b>Ada</b>` shows up as those characters and never as bold text. There is no way to put raw HTML into a page. Links in `href`, `src`, `action` and similar attributes keep only `http`, `https`, `mailto` and `tel` addresses or paths; a `javascript:` link becomes `about:invalid` and goes nowhere. Markup can't build `<script>`, `<base>`, `<object>`, `<embed>`, `on*` attributes like `onclick` or a `rel` that has browsers turn to another site early, like `prefetch` (`S0111` says what to do instead). Every page also carries a Content-Security-Policy that lets no script run except the live script, by its hash, as a second line of defence. It also has a page load nothing from other sites, except pictures of those that [`Router.images`](#one-router-for-the-whole-app-guards-layers-and-a-fallback) names.

**Labels.** Markup is ordinary code, so labels (`@Personal`, `@Secret`: section 17) follow data into a page. A function that puts a `@Personal` field into its `Html` must say so in its signature, and so must every function that passes that page along:

```shadow
fn card(u: User): Html { <p>{u.name}</p> }                       // fine: name is Public
fn me(u: User): Html @Personal { <p>{u.name} ({u.email})</p> }   // must be labelled
```

A route may answer with a `@Personal` page, not with a `@Secret` one.

**Your own types.** A record has no look of its own, so `{issue}` is an error with a hint. Show a field, or give the type one look for everyone with an impl:

```shadow
impl Render<Tag> { fn render(t: Tag): Html { <span class="badge">{t.name}</span> } }
```

`AttributeValue` is the same idea for attribute values.

A function that shows whatever has a look says so with a bound, as in `fn box<t: Render>(x: t): Html { <div>{x}</div> }`. `Render` gives markup without events, so markup with `on:` attributes (below) goes to a function that takes it as `Html`: `fn card(body: Html): Html { <div>{body}</div> }`.

**Forms and live updates.** Pages get their behaviour from a few `live` attributes, read by the live script. Without the script, the page still works as a plain page.

| Attribute | What it does |
| --- | --- |
| `<form live action="/issues" method="post">` | Sends the form with `fetch` as JSON (empty fields are `null`, and a `<select multiple>` or boxes that share a name are a list of what is chosen), then reloads the page. Ctrl+Enter or ⌘+Enter in a `textarea` of it sends it too. |
| `live="text"` / `live="multipart"` | Sends the form's one text field as the plain body, or sends the form as multipart (for file inputs). |
| `live-then="/issues/{id}"` | After a 2xx answer, goes here instead of reloading. `{id}` is filled from the JSON answer, escaped as one piece of the link. `live-then="{next}"` alone goes to the link the answer names in `next`, as it is, if it is on the same site (anything else reloads). |
| `live-done="/welcome"` | After a 2xx answer, goes to this path on the same site (anything else reloads). A submit button can have its own `live-done`, `live-then` or `live-refresh`, which then stands in place of the form's, as `formaction` does. |
| `<form live live-passkey="signup" action="/v1/signup/begin">` | Signs up or in with a passkey. The form goes to `action`, whose JSON answer holds the `publicKey` options (challenge and ids in base64url); the browser asks for a passkey (`signup`, `create` or `register` make one, anything else uses one); then the form's fields plus `registration` or `assertion` (each part base64url) go to the same URL with `/begin` changed to `/finish`, or to `live-finish`. Check them with the `passkeys` library (`shadow lib add shadowlang/passkeys`). The script adds no header of its own: every program on a site runs the same script, so nothing it sends can tell one program's pages from another's. |
| `<p live-error>` | Where an error answer's text is shown. The script adds one at the top of the form if there is none. |
| `<section live-src="/entries" live-events="/events" live-topic="guestbook">` | Reloads the section's content from `live-src` whenever the event stream at `live-events` sends an event on one of the topics (space separated). An element that is loading has `aria-busy`. |
| `<div live-src="/entries/older" live-when="seen">` | Loads the section's content once, shortly before it scrolls into view: for the parts of a long page. What it holds until then (a link to the same content, say) is what a reader without the script keeps. A server that is out of reach or answers 503 is asked again after a few seconds. |
| `<div live-src="/steps" live-when="back">` | Loads the section's content again whenever the reader comes back to the window, unless they are typing in it: for what they changed elsewhere, such as in a terminal. |
| `<div live-src="/build/7" live-when="every 2s">` | Loads the section's content again every 2 seconds while the page is on the screen: for what is still going on and sends no events. What an answer doesn't change stays as it is, with the reader's focus and what they typed. An answer with the header `x-live: last` ends that, as `Response.withHeader(Response.html(200, done), "x-live", "last")` does: from then on the content is loaded when the reader comes back to the window. |
| `<nav live-spy>` | A list of links to parts of the page (`#intro`): the link of the part being read has `aria-current="location"`, for the stylesheet to mark: the one someone followed while that part starts in view, else the last that starts near the top. A list with a scrollbar of its own keeps it in view. In a list of links to other pages, the one you mark with `aria-current="page"` is in view as the page opens. |
| `live-refresh="entries count"` | On a form: after a 2xx answer, loads the elements with these ids again from their `live-src`, instead of the page. The form is emptied, and the `dialog` or `popover` it is in closes. |
| `live-show="new-token"` | On a form: after a 2xx answer, shows the element with this id (give it `hidden`) instead of loading the page again. Each element in it with `live-value="token"` holds the answer's `token`, as text. For what is shown once and belongs in no address, such as a new key. Works together with `live-refresh`. |
| `<form live live-auto action="/done">` | Sends the form whenever one of its fields changes, such as a checkbox. If the server refuses, the field goes back to what it was and the form says why. |
| `<form live="parts" action="/todos" method="post">` | Sends the form as the browser would, plus the header `x-live: 1`, and changes the parts of the page that the answer names. See below. |
| `<a live="parts" href="/todos?page=2">` | The same for a link, or for a form with `method="get"`. The address changes with it, so reload and Back work; `live-address="off"` leaves it. With `live-auto`, a `get` form asks while someone types. |
| `<button type="button" live-copy="command">` | Copies the text of the element with this id, or, with `live-copy=""`, of the element before the button. For two seconds the button has `live-copied`, for the stylesheet to show it. |
| `<button type="button" live-put="note" name="line" value="12">` | Puts the form with the id `note` right under the row the button is in (its parent), with `12` in the form's field `line` and the cursor in its first field. For a list where any row can be answered or edited: one form serves them all. Pressing the button again or Escape puts the form back where it was, and so does a reset button in it, or sending it with `live-refresh`. |
| `<form action="/find" live-into="found">` | Asks for the form's `action` with its fields (`/find?q=ada`) while someone types in it, and shows the newest answer in the element with this id. The server sees the header `x-live: 1` and answers with that part alone. The arrow keys go from the field to the links in the answer, Escape leaves. Sent with Enter, or without the script, it opens `/find?q=ada` as a page. |
| `<input type="search" live-key="/">` | Pressing that key goes to the field while nothing is being typed, and selects what is in it. On a link or a button, it presses it. |
| `<nav live-prefetch>` | Links to paths on this site inside it (or a link with the attribute itself) are fetched while the pointer rests on one, so the next page is usually there by the click. Put it on a part whose links only show pages: a `GET` that changes something would run on hover. `live-prefetch="off"` opts a link or a part back out. Browsers without speculation rules (Firefox today) load the page on click as before. |

**From page to page.** Plain links between pages can look like one app that stays open, with nothing of your own in the browser. `<style>{"@view-transition { navigation: auto; }"}</style>` on both pages makes the browser keep what is the same on them, such as a header, still on the screen and fade the rest, and `live-prefetch` has the next page ready by the click. Pages made with `ui.page` of `shadowlang/ui` have the first already.

So a form can call the same JSON API your tests and scripts use, and a list can follow `Events.publish` without any code of your own in the browser.

**Changing parts of a page.** For pages that should react without being loaded again, but need no state of their own on the server, use `live="parts"`. The answer to such a form or link is HTML that says where each piece goes: `<template live-to="count" live-how="inside">3 left</template>`. `live-how` is `inside` (all that the element with that id holds), `swap` (the element itself), `append`, `prepend` or `remove`, and one answer may hold any number of them. Elements that are still there stay the same ones, so focus, scrolling and typed text survive. An answer without such pieces is a page, and the browser goes there. The library `shadowlang/parts` writes these answers and gives browsers without the script a plain page:

```shadow
fn todos.remove(req: Request): Response / {Db} {
  let id = Option.withDefault(Request.param(req, "id"), "");
  Table.delete(todos, id);
  parts.answer(req, "/todos", [parts.remove("todo-" ++ id), todos.count()])
}
```

[`libs/example/todos.shd`](../libs/example/todos.shd) is a whole page made this way. Use a live view (next) when the page keeps state between clicks that belongs in no table and no address.

### Live updates: events and sockets

The chat room of [Cookies and uploads](#cookies-and-uploads) tells everybody in a room what somebody wrote. Go back to it, and run it again:

```sh
cd ../chat
shadow dev
```

**Live updates.** `Events.publish(topic, text)` sends a message to everyone following a topic. It uses the `Events` effect, which environments grant like any other. There are two ways to follow:

- `Response.events(topics)` answers with server-sent events. A browser reads them with `new EventSource("/rooms/lobby/events")` and `onmessage`. Events have no name; each one's id (`lastEventId` in the browser) is `topic@seq`, so a stream that follows several topics can still tell them apart. `Response.namedEvents(topics)` names each event after its topic instead (an `event: room.lobby` line): read those with `addEventListener("room.lobby", ...)`, since `onmessage` doesn't see named events.
- `Response.socket(topics, onMessage)` accepts a WebSocket. Each message the client sends runs `onMessage`, and the texts it returns go back to that client. `onMessage`'s effects count as the route's effects, so promote checks them like any others.
- `Response.socketWith(topics, onOpen, onMessage)` does the same, and also runs `onOpen()` once as soon as the socket opens; the texts it returns are sent before any reply or topic event (return `[]` to send nothing). It runs with the same grants as `onMessage`, and if it fails the socket closes with 1011. `Response.binarySocketWith` is its binary twin (below).

```sh
curl -N localhost:8080/rooms/lobby/events &
curl -X POST localhost:8080/rooms/lobby -b "name=ada" -d "anyone around?"
```

```
id: room.lobby@1
data: ada: anyone around?
```

Topics live with the app's data (section 16), so every server of an environment delivers every message, whichever server it was published on. Each event has an id. A browser that reconnects sends the last one back and gets what it missed, as long as `shadow gc` hasn't removed it yet (section 16). Only pages from your own site can open a WebSocket, because browsers send cookies along with cross-site sockets. A socket stays on the version that accepted it, like a request that is still running. The server asks each open one for a sign of life every 25 seconds, so that proxies don't close it, and lets go of one that gives none.

A client that reads slowly misses nothing. At most 256 KB wait for it in the server's memory, and what comes after that is read from the topic's log once there is room. While more than that is on its way to a socket, the server takes no messages from it.

**Binary messages.** `Response.socket` takes text only. `Response.binarySocket(topics, onMessage)` also takes binary messages: `onMessage` gets a `SocketMessage`, either `TextMessage(text)` or `BinaryMessage(bytes)`, and returns a list of them. `Bytes` is raw data: `Bytes.fromText` and `Bytes.toText` (UTF-8, `None` if it isn't), `Bytes.size`, `Bytes.get(b, i)`, `Bytes.slice(b, from, to)`, `Bytes.concat`, `Bytes.fromList`/`toList` (numbers 0 to 255), `Bytes.base64`/`fromBase64` and `Bytes.hex`, plus `std.Bytes` and `std.Crypto` for base64url and hashes. Tables can hold `Bytes`, and JSON shows them as base64. A message of either kind may have up to 16 MiB; a larger one closes the socket with the code 1009.

```shadow
fn pipe.socket(name: Text): Response {
  Response.binarySocket([], fn(m: SocketMessage) => {
    match m {
      TextMessage(t) => [TextMessage("got " ++ t)],
      BinaryMessage(b) => [TextMessage(std.Crypto.Digest.text(std.Crypto.sha256(b)))],
    }
  })
}
```

### Live views: pages that keep state

For a page that reacts to every click and keystroke, write a live view. It runs on the server and has four parts: a model (the page's state), messages (what happened, such as a click), an `update` that makes the next model, and a `view` that draws it. The browser only shows what changed, and you write no JavaScript. [`12-live-views.shd`](../examples/tutorial/12-live-views.shd) is a shopping list:

```sh
mkdir ../shop && cd ../shop
cp ../tutorial/12-live-views.shd shop.shd
shadow init
shadow env set dev --route "GET /shop=shop.page"
shadow dev
```

Open `http://localhost:8080/shop` in two tabs and add items.

```shadow
type ShopMsg = Typed(Text) | Added(NewItem) | Toggled(Int) | Cleared | Shared(Text)

fn shop.update(m: Shopping, msg: ShopMsg): Shopping / {Events} {
  match msg {
    Typed(t) => Shopping { draft: t, ..m },
    ...
  }
}

fn shop.view(m: Shopping): Html<ShopMsg> {
  <form on:submit={Added}><input name="text" value={m.draft} on:input={Typed} /><button>Add</button></form>
}

fn shop.page(): Response / {Events} {
  Live.appWith("Shopping", shop.init, shop.update, shop.view, shop.subs)
}
```

- **Messages are typed.** `Html<ShopMsg>` is a page whose events send `ShopMsg` values. `on:click={Cleared}` sends a message; `on:input={Typed}` and `on:keydown={Pressed}` send a function of the text (the field's value, the key's name); `on:submit={Added}` reads the form's fields into a record, here `NewItem { text: Text }`. A field can be of the same types as in a `FormBody` ([Reading JSON bodies](#reading-json-bodies-extractors-and-httperror)), a `List` for several choices too, and a number that is none, or a date, is an error that the page shows. A message of the wrong type is a type error. Events: `click`, `dblclick`, `focus`, `blur`, `mouseenter`, `mouseleave`, `input`, `change`, `keydown`, `keyup`, `submit`.
- **A constructor is a function** when it isn't called, so `Typed` is a `fn(Text) -> ShopMsg`. This works everywhere: `List.map(xs, Some)`.
- **`T { f: x, ..m }`** is `m` with `f` changed: every field not written is copied from `m`, and so is one that the type gets later.
- **Helpers stay simple.** In a function that returns markup, bare `Html` means "any message type": `fn heading(n: Int): Html` has no events and fits in any view, and `fn card(body: Html): Html` passes on whatever events `body` has. Everywhere else (a function that returns something else, like `fn shell(body: Html): Response`, a record field, a `let`) bare `Html` has no events at all, and `Response.html` takes only that kind. A part with its own message type goes in through `Html.map(part, Wrapped)`.
- **`update` does the work.** It may perform the route's effects (`Db`, `Events`, `Log`...), declared in its signature as usual. There is no command type to learn. `view` must be pure.
- **Subscriptions.** `Live.appWith` takes a fifth function, `subscriptions(model)`, listing what else sends messages: `Sub.topic("issues", Changed)` for each event on a topic, `Sub.every(5000, Tick)` for a timer, `Sub.task("search:" ++ q, fn() => search(q), Found)` for slow work whose result comes back as a message (the page keeps answering meanwhile). It is asked again after every update, so a view can start and stop following things: a task starts when its key appears, its result goes to the function it was started with, and when its key goes its answer is dropped. Subscriptions may name the route's effects, for the work their tasks do.
- **Keys.** Give list rows a `key` attribute and a row keeps its element (and its focus) when rows are added, removed or reordered.
- `live-debounce="300"` on an input waits for a pause in typing before sending.

**How it runs.** The first `GET` runs `init` and `view` and answers a plain page, so the page shows before any script runs. The live script then opens a WebSocket to the same URL; the server runs `init` again for that connection and keeps the model in memory. Each event goes to the server, `update` makes the new model, and the server sends only what changed in the page. Every open page has a model of its own.

**When the connection is lost.** In a tunnel, or when a proxy starts again, the page stays as it is and the script looks for another connection. The view waits on the server for five minutes and goes on following its topics and timers. When its browser is back, the page shows what changed meanwhile, and what was typed and clicked is sent then, each thing once. After that time, or when it finds a server that was started again or another one, the page starts from `init`; what was typed stays in its fields, and the new view is told. So what must not be lost belongs in a table, and not only in the model.

- Read the time, a random value, a fresh token or a row that changes often in `init`, not in the route's function. A view goes on only for a browser that the route gives the same view, with the same values in its functions, so that somebody who signed out meanwhile, or in as somebody else, doesn't get it back. The log says so when a view starts anew for that reason.
- Give fields that ask for different things different names or labels: that is how the script finds the field that something was typed in.
- Without a connection, the element around the view has the attribute `live-offline`, for your CSS: `[live-offline] { opacity: 0.6 }`.

**Events are capabilities.** The page never holds a message. An event is sent as a number naming a handler of a recent render, and the server looks the message up in its own table, so a browser can only trigger what the view offered it, with the values the view chose. Numbers from a render too old to remember get the current page back instead. Text from the browser (a field, a form) is checked, size-limited and decoded on the server.

**Deploys.** Open pages follow promotes. If the new version's `update` takes the same model and message types (same hashes), the model carries over and the page changes in place. If they changed, the page reloads and starts from `init`. A page made by a helper that takes any model type (`fn page<m>(init: fn() -> m, ...)`) keeps its model only while its functions stay the same.

**Testing.** `update` and `view` are plain functions: call them in tests, and use `Html.render(view(m))` to look at the page as text.

### Islands: parts of a page that run in the browser

A live view asks the server about every click. Some parts of a page don't need it: a calculator, a filter over a list that is already there, a form that shows more fields as you go. Make such a part an **island**: `Island.of(init, update, view, input)` puts it in any page, and from then on it runs in the browser, in Shadowlang. There is no JavaScript to write and nothing to build. [`18-islands.shd`](../examples/tutorial/18-islands.shd) splits a bill:

```sh
mkdir ../bill && cd ../bill
cp ../tutorial/18-islands.shd bill.shd
shadow init
shadow env set dev --route "GET /bill=bill.page"
shadow dev
```

It is at http://localhost:8080/bill. Stop the server while the page is open, and the page goes on working.

```shadow
fn bill.init(names: List<Text>): Bill { ... }
fn bill.update(m: Bill, msg: BillMsg): Bill { ... }
fn bill.view(m: Bill): Html<BillMsg> { ... }

fn bill.page(): Response {
  Response.html(200, Html.page("Split the bill", <main>
    <h1>Split the bill</h1>
    {Island.of(bill.init, bill.update, bill.view, ["Ada", "Grace"])}
  </main>))
}
```

The three functions have the shape that a live view's have, with the same messages, events, `key` and `live-debounce`. What differs:

| | Live view | Island |
| --- | --- | --- |
| Runs | on the server, over a WebSocket | in the browser, also when the connection is gone |
| `update` may | perform the route's effects | only make the next model: `init`, `update` and `view` are pure, and each has a name of its own |
| Is | a whole page | a part of any page, also of a live view, as often as you like |
| Starts with | what the server knows | `input`, which `init` takes: any plain data |

- **The page is there at once.** The server draws the first view, and the browser takes it up as it is.
- **Everything in an island is public.** Whoever opens the page can read its code and its `input`, and can change what it does. So check what it sends you, as with any request. A secret in the input is refused, and so are code that makes one and an opaque type that the function with the call can't open. Say what type the input has: a type parameter could be anything.
- **To the server and back.** Let a plain form in the island send what was made: `<form method="post" action="/bills"><input type="hidden" name="cents" value={m.cents} />...`. Or use a live view for the part that needs tables.
- **An island in a live view** keeps its state while the page around it changes. It starts again when its `input` is another one.
- **Lists stay quick.** What a part of the view reads tells when to draw it again, and a row whose data is the same isn't drawn again. Rows are the same as long as `update` leaves them alone, so give `List.map` the model's own list where you can, and a list made anew for each view (such as `std.List.indexed(m.rows)`) only where it is short.
- **An error** in `update` or `view`, such as a division by 0, leaves the last page and its model, and says so below. There is no limit on steps in a browser: a loop that never ends hangs the page.

**Work in the background.** An island can hand long work to a WebAssembly module, its *engine*, and be told what comes of it. Declare the file as an asset, and let the view say what to ask:

```shadow
asset solver = "solver.wasm"

<div live-engine={solver} live-ask={m.question} on:answer={Solved} on:broken={Failed}></div>
```

When `live-ask` changes, the engine gets the new text, and its answer comes as a message with a `Text`. An answer to an older question is dropped, so the last one asked is the last one told. `on:broken` says why there is none: the next question starts the engine anew. All elements with the same asset share one engine, which keeps its memory for as long as one of them is on the page. It runs in a worker beside the page and reaches nothing but a clock and random numbers. The module exports `memory`, `room(size)` for where to write a question in UTF-8, `ask(at, size)` for the size of the answer and `answer()` for where that is; it can be built for `wasm32-wasip1`.

**A page of its own.** `<iframe title="Preview" live-page={m.html} on:visit={Visited}></iframe>` shows HTML that the island made. That page is shut off from yours: its scripts don't run, and it loads nothing. When the reader follows a link or sends a form in it, `on:visit` gets JSON with `method`, `url` and `body`, and the island decides what to show next.

**The address.** `on:address={Opened}` on any element gets what the page's address holds after `#`, as the browser writes it, when the island starts and when it changes. A link such as `<a href={"#" ++ m.name}>` sets it. Browsers don't send that part to a server, so what a reader shares this way stays between them and whoever has the link.

`live-fragment={m.code}` keeps a text there: a reload or a bookmark has it, and `on:address` gets it back. It makes no step in the browser's history. `None` leaves the address alone, which is what a view wants until it has read what a link brought. When a server answers a reload with a redirect, browsers take the text along, also to another site, unless the redirect's own address has a `#`.

**Keys in a text field.** `live-keys` names keys that the view answers in place of the browser, and `on:press` gets JSON with `key` and the field's text in three parts: `before` what is chosen (or the caret), `chosen`, and `after`:

```shadow
<textarea live-keys="Tab Shift+Tab" on:press={Pressed} on:input={Typed}>{m.code}</textarea>
```

Keys have the names that browsers give them, after `Ctrl+`, `Meta+`, `Alt+` and `Shift+`, in this order. When the new model has another text, the caret stays in front of what comes after it, or else behind what comes before it, and the reader can undo the change, unless it is 200 lines or more. Someone who uses only a keyboard leaves a field with Tab, so give them a way out where you take it, such as Escape.

These do nothing in a live view.

**What runs there.** Records, types, `match`, generics, traits, `?`, regular `Text`, `List`, `Option`, `Json` and `Int` functions, and what `std` and libraries make of them. Effects, `Bytes`, hashes, a type's own `Eq` inside another comparison and a `catch` around a function that was passed in don't. Nor do `live-src` and the other attributes that load or change a part of a page: the island changes its part itself. `live-copy` works as elsewhere. `shadow promote` makes the script of every island and refuses the ones it can't make, with the reason: `an island: this can't run in a browser: ...`. A script of its own is about 8 KB compressed for a small island, kept by the browser for good.

**Testing.** The same functions run on the server, so `shadow test` tests them like any other.

---

## 13. Work outside requests

Not everything an app does is an answer to a request. Jobs run right after one, schedules run at set times, and workflows can take days. None of them needs another service beside your app.

### Work outside requests: schedules and jobs

Some work shouldn't make a request wait (sending a welcome mail), and some work has no request at all (a nightly report). Jobs and schedules cover both. They run inside your own `shadow serve` processes, on your own infrastructure: the servers share the work through the app's data store (section 16), so any number of them can run and each job or scheduled run happens once. Nothing runs on the Hub, and a Hub that is down doesn't stop them. [`13-background.shd`](../examples/tutorial/13-background.shd) has both:

```sh
mkdir ../members && cd ../members
cp ../tutorial/13-background.shd members.shd
shadow init
shadow env set dev --route "POST /members/:id=members.join"
shadow dev
```

```shadow
fn members.welcome(id: Text): Unit / {Db, Log} {
  ...
}

fn members.join(id: Text, email: Text): Response / {Db, Jobs, Log} {
  if Table.insert(members, id, Member { email: email, welcomed: false }) {
    Jobs.enqueue(members.welcome, id);
    Response.created(id)
  } else {
    Response.conflict(id ++ " has already joined")
  }
}
```

```sh
curl -X POST localhost:8080/members/ada -d "ada@example.com"     # ada
```

The answer comes at once, and then `shadow dev` shows what the job logs: `welcome mail for ada@example.com`.

**Jobs.** `Jobs.enqueue(f, x)` queues `f(x)` to run after the request has answered. `f` must be a top-level function that takes one argument, written in the call by its name and without trait bounds, and `x` must be plain data (no functions, markup or secrets). `Jobs.enqueueAt(at, f, x)` waits until `at` (milliseconds since 1970, like `Clock.now()`), and `Jobs.enqueueOnce(key, f, x)` queues only if no job with that key is waiting or running, returning `true` when it queued.

- **Jobs start on time.** The server that queued a job starts it at once, or within a few milliseconds of its `at`. When a job has to be tried again after a delay of your own, let it queue itself: `Jobs.enqueueAt(Clock.now() + 1000, notify, id)`. Any other server of the environment looks for work once a second, so a job isn't lost if the one that queued it stops.
- **Effects add up.** Queuing a job needs the `Jobs` effect, and the job's own effects count as the caller's: `members.join` declares `Db` and `Log` because `members.welcome` performs them. So promote checks a job's effects against the environment's grants like any other call.
- **Jobs run the current code.** A job is queued by name. If a promote changes `members.welcome`, jobs still waiting run the new version. Promote refuses to remove a function that has jobs waiting, to change the type of its argument, to take that argument's label away, or to give it effects that the environment doesn't grant; drop the jobs with `shadow jobs drop <env> <function>` or `shadow promote --drop-pending <function>`. A workflow that started before such a promote may still queue a job after it: that job runs the old function, since its argument is made for that one. Jobs can wait for a function that no route queues any more. If a promote changes that one, the evidence shows what it does now as `job members.welcome (queued earlier)`, like a route.
- **Failures are retried.** A job that fails is tried again after 10 s, 20 s, 40 s and so on, up to 5 attempts. After that it is listed by `shadow jobs` as failed, with the error id from the server log, and `shadow jobs retry <env> <n>` runs it again. Since a job can run again after a crash, write jobs so that running twice is harmless (here: check `welcomed` first).
- **A job can ask for another try.** A job that answers a `Result` has failed when the answer is `Err`, so it is tried again like the others: `Err("the mail provider is busy")`. Answer `Ok(())` for what trying again won't mend. What the `Err` holds isn't written down anywhere, because it may be personal, so log what you want to know. The same goes for a schedule.
- **Jobs queued in a transaction go in with it.** Inside `Table.atomic`, a job is queued only if the transaction goes in, and once however many times it runs: the job is written to the database with the rows. A transaction can't send email or charge a card, because it may run again or write nothing: queue a job that does it.
- **In tests, jobs are queued but never run.** Test the job function on its own.

**Schedules.** A schedule maps a time to a function, the way a route maps a path to one:

```sh
shadow env set dev --schedule "report=every minute=members.report"
```

`shadow dev` runs it from now on, and logs `0 member(s) not welcomed by ...` as the next minute begins. On an environment that `shadow serve` runs, a schedule goes live at the next promote, like a route. For the real report, say when it should run, stop `shadow dev`, and promote:

```sh
shadow env set dev --schedule "report=daily at 08:00 Europe/Paris=members.report"
shadow save --promote
shadow schedules dev
```

The function takes nothing, or one `Int`: the planned time of the run. Times are written in plain words:

| Schedule | Means |
| --- | --- |
| `every minute`, `every 15 minutes`, `every hour`, `every 6 hours` | at fixed steps (counted from midnight UTC, 1970) |
| `daily at 08:00 UTC`, `daily at 09:00, 17:30 America/New_York` | every day, in that time zone |
| `weekdays at 07:00 Asia/Tokyo`, `weekends at 10:00 UTC` | Monday to Friday, or Saturday and Sunday |
| `weekly on monday, thursday at 12:00 UTC` | those days |
| `monthly on day 1 at 00:00 UTC` | that day of the month |
| `cron 30 2 * * 1-5 Europe/Berlin` | a cron line, then its time zone |

A time of day always needs a time zone. When clocks move forward, a time that doesn't exist runs at the next minute that does; when they move back, a time that happens twice runs once. `shadow schedules` lists each schedule's next three runs and how its last five went. `shadow env set dev --unschedule report` removes one.

- **One run at a time.** If a run is still going when the next is due, the next is skipped. If every server was down, only the latest missed run happens when one comes back, not each one missed.
- **A failed run is tried again**, 10 and then 20 seconds later, so up to 3 attempts in all.

**Running them.** `shadow serve` runs jobs and schedules unless you pass `--no-background` (for a server that should only answer requests), and runs at most 16 at a time (`--jobs N`). Like requests, each run starts on the version currently promoted, and a run that started keeps its version until it finishes. With `--data`, the queue lives in the app's own store next to its other data.

### Work that takes days: workflows

A job runs once, start to finish. Some work has to wait in the middle: send a welcome mail, wait three days, then send a reminder unless the person has activated their account. A workflow is a function that can do that. It sleeps and waits for things to happen, and it keeps going through restarts and deploys:

```shadow
signal onboarding.activated: Bool

origin MailApi = "https://mail.example"

type Mail = { to: Text, text: Text }

fn onboarding.mail(to: Text, text: Text): Unit / {Net<MailApi>, Secrets} {
  let req = Request.post("/v1/messages") |> Request.withJson(Mail { to, text }) |> Request.withAuth(Auth.bearer(Secrets.get("mailKey")));
  let _ = Http.send(MailApi, req);   // the rest goes on even if this mail fails
}

fn onboarding.run(id: Text): Unit / {Net<MailApi>, Secrets, Durable} {
  onboarding.mail(id, "Welcome!");
  Durable.sleep(3 * 24 * 3600 * 1000);
  match Durable.wait(onboarding.activated, 7 * 24 * 3600 * 1000) {
    Some(true) => onboarding.mail(id, "Glad you're here"),
    _ => onboarding.mail(id, "Still want to try it?"),
  }
}

fn onboarding.start(id: Text, body: Text): Response / {Net<MailApi>, Secrets, Workflows} {
  Response.created(Workflows.start(onboarding.run, id))
}

fn onboarding.activate(run: Text, body: Text): Response / {Workflows} {
  if Workflows.signal(run, onboarding.activated, true) { Response.ok("thanks") } else { Response.notFound("no such run") }
}
```

- **Starting one.** `Workflows.start(f, x)` starts `f(x)` and returns the run's id. Like a job, `f` must be a top-level function of one argument, `x` and what `f` returns must be plain data, and the workflow's effects count as the caller's, so the environment must grant them. A new workspace's `dev` doesn't grant `Workflows` yet: `shadow env show dev` lists what it grants, and `shadow env set dev --grant` with that list plus `Workflows` adds it.
- **Sleeping and waiting.** `Durable.sleep(ms)` pauses the run. `Durable.wait(signal, ms)` waits until someone sends that signal to the run, and gives `Some(value)`, or `None` if `ms` passes first. A signal is declared with the type of what is sent with it (`signal onboarding.activated: Bool`), so the sender and the waiter agree. That type must be plain data, like the argument of a job. `Workflows.signal(run, signal, value)` sends one, and returns `false` if the run has ended or its code has no such signal. Each send goes to one wait. One that comes while nothing waits for it, early or after a wait gave up, is kept for the next.
- **Changing what a signal carries.** A signal declared with another type is another signal, also under the same name, so a run that started before is never sent what its code doesn't expect. To reach those runs too, keep the old signal under another name: `shadow rename onboarding.activated onboarding.activatedV1`, declare the new one, and send whichever the run takes: `Workflows.signal(run, onboarding.activated, by) || Workflows.signal(run, onboarding.activatedV1, true)`.
- **Only workflows have `Durable`.** No environment grants it, so a route or a job that sleeps is refused at promote.
- **How it survives a restart.** The server records the result of every effect a run performs. To carry on after a sleep, a wait or a crash, it runs the function again from the start, and each effect that already happened answers from that record instead of happening again. Your code is pure between effects, so it takes the same path. There's nothing extra to write: no step names, no rules to remember. An effect that was cut off by a crash before it was recorded runs again, so `Http.send` carries an `Idempotency-Key` header that is the same when a call runs again: an API that honours it, as Stripe and most email services do, acts once.
- **Secrets stay out of the record.** A key that a run makes (`Signing.newKey`) is recorded sealed with the server's master key, as `Seal.seal` would, so the server needs one: without it the run fails, and says so. What only opens a secret (`Secrets.get`, `Seal.open`, `declassify`) runs again each time, so a run that slept for a month sends the API key the environment has now.
- **Doing things at once.** Inside a workflow, `Durable.all(fs)` is `Task.all` where one branch can sleep or wait without stopping the others. `Task.race` and `Task.timeout` are refused there, since which branch wins depends on timing; use `Durable.wait` with a time limit instead.
- **A run keeps its code.** A workflow that started stays on the version of the function it started with, even after promotes and rollbacks, so the record of what it did always matches the code that reads it. Runs started after a promote use the new code. A run still obeys the environment's grants as they are now.
- **Transactions.** A `Table.atomic` in a workflow is recorded as one effect, once it is in. If other requests keep getting in its way, the run tries again later, as after a failure.
- **Failures are retried** like jobs: up to 5 attempts, with growing waits in between. `shadow workflows [env]` lists the runs that haven't ended and what each is waiting for, and `shadow workflows cancel <env> <run>` stops one.
- **In tests**, `Workflows.start` starts nothing. Call the workflow function directly: its sleeps end at once and its waits give `None`.

---

## 14. Working with others, people and agents

Shadowlang is built so that people and AI agents can edit the same codebase safely. This part goes on in the project that you began with, and from here on it has to be on the Hub ([section 2](#put-it-on-the-hub)):

```sh
cd ../my-first-shadow
```

### Branches

What isn't ready for `main` goes on a branch. `shadow switch louder` makes one and has your folder work on it, in no time, because a branch only points to a version. From then on every command is about `louder`: `save`, `test`, `run`, `log`, and a `shadow dev` that runs goes along. `shadow promote` puts it on your `dev` environment, while `shadow promote prod` still takes `main`.

`shadow switch main` goes back, with your files: each branch has its own. What you haven't saved stays with the branch that you wrote it on, and is there when you come back.

Try it by filling in the `?loud` hole from section 5. Make a branch, which your folder then works on:

```sh
shadow switch louder
```

Change `shout` in `tests.shd`:

```shadow
fn shout(t: Text): Text {
  if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!" }
}
```

```sh
shadow save --intent "Fill the hole"
shadow run shout hey        # HEY!
shadow switch main          # shout has its hole again, in your files too
shadow merge louder         # and now it is filled here as well
```

`shadow branches` lists them, with how far each is ahead of `main` or behind it, and `shadow diff main louder` compares two. For one command about another branch, add `--on louder`. An agent that works in your folder does it that way too, since a switch is for everybody who uses the folder: `shadow fork agent/x` makes a branch and stays on yours.

Once `main` has all of a branch, the list only names it, and `shadow branch rm --merged` deletes all of those. `shadow branch rm louder` deletes any one, and says what `main` doesn't have of it. Only the name goes: the code and its history stay, an environment that runs one of its versions goes on with it, and `shadow branch restore louder` brings the branch back as it was.

### Merging

Two people may change the same definition. Where they changed different spots of it, such as two new routes in one `router`, the merge keeps both changes and says so. Where one side renamed a definition and the other changed it, it has the new name and the change. If both gave it a new name, it has both, and if one side deleted it and the other only renamed it, it stays under the new name and the merge says so. Changes to different definitions never get in each other's way, not even when their lines stand next to each other. Docs, guides and what is `pub` come along: if both sides changed the same doc, the branch you merge wins.

Where both changed the same spot, you decide. The merge says where, and your file has both versions there, with what it was before between them. Say that ada shouted louder on her branch, and you did on `main`:

```text
fn shout(t: Text): Text {
<<<<<<< main: "Two are enough" by you
  if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!!" }
||||||| before
  if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!" }
=======
  if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!!!" }
>>>>>>> louder: "Shout louder" by ada
}
```

Many editors know these lines and have buttons for them. Write the spot as it should be, one of the two or something new, take the marked lines out, and `shadow save`. Nothing of a file is saved while it has such lines, and until you have decided, nothing that uses `shout` can be promoted.

Settle it on your branch, and nobody else sees it. `shadow merge main` brings what `main` has to `louder` and into your files. Once they are saved, `shadow merge louder` goes through. From `louder`, a merge that would leave a conflict on `main` changes nothing and says this.

When code from one side doesn't fit what the other side changed or deleted, the merge gives you a to-do, as a change of your own does (section 7): that code keeps running what it was written with until it fits again. Code that calls something deleted is such a to-do too. It never switches by itself to another definition that has the old name by now: you save it again, or give the name to something while it is free.

A branch is a set of changes, so you can also move one change at a time: `shadow changes` lists a branch's changes, `shadow pick <change> --into main` brings one over with whatever it depends on, and `shadow back-out <change>` takes one back while later work stays. A back-out is a change too: `shadow request open` can offer it, and merging a branch that still has the old change doesn't bring that back. To have it again, pick it.

### Having somebody look first

`shadow request open` offers the changes of the branch that you are on, so that others can look at them before they reach `main`. Say you went on with `louder`, offered it, and ada had a look. Then `shadow request show` prints:

```
#1  Shout louder
louder into main, by you 5 min ago

~ shout  +1 -1, no test reaches it
       1  fn shout(t: Text): Text {
  -    2    if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!" }
  +    2    if Text.length(t) == 0 { "" } else { Text.upper(t) ++ "!!!" }
       >  ada asked for changes just now: Two are enough
       3  }

✓ It checks with main as it is now, and all 6 tests pass
! ada asked for changes

Next: change louder, then shadow request revise
```

A command that names no request is about the one of your branch, and `show` ends with what comes next. Here you would change `shout` in its file, `shadow save` it, and offer the branch as it is now with `shadow request revise`. Once ada says that it looks good, `shadow request merge` brings it to `main`. A request has a page on the Hub as well (`shadow hub open`, then **Requests**), and all of this works there too.

`shadow requests` lists what others offer, and `shadow request show 1` shows one of them, by its number or by its branch. A large one starts with an outline, and `shadow request show 1 shout` has the diff of what you name. Then say what you think of it:

```sh
shadow request comment 1 "What about an empty text?" --about shout:2   # on that line; without --about, on all of it
shadow request ask 1 "Two are enough" --about shout:2                  # what should change first
shadow request looks-good 1
shadow request reject 1 "We don't shout here"                          # closes it, until somebody opens it again
```

### Files that others change too

Your file has more in it than your change: also what somebody else, or an agent, has changed on `main` since you last saved it. `shadow save` remembers what the file said then. So it saves what you changed, and leaves the rest as it is on `main`:

```
✓ main is now daring-orchard 1cd41a
  ~ home
    used by router
  ! greet and greet.works are newer on main and stay as they are there: "Greet in the evening" by agent:helper, 5 min ago
    shadow pull app.shd brings this into the file
```

`shadow pull app.shd` writes the newer `greet` and its test into your file. `shadow pull` alone does so in all files of the project, and brings what is new on `main` too: a function goes into the file that has the ones named like it, a test below what it tests, and a large new part gets a file of its own. What you took out of your files stays out, unless you ask for it with `--all`.

To go back to the ones in your file on purpose, name them: `shadow save app.shd --replace=greet,greet.works`.

If you both changed `greet`, `main` gets both changes, as in a merge, and `save` says so. Your file has only yours until you pull. Where both changed the same spot, or the two changes don't check together, nothing is saved. The error shows what `main` has, and `shadow pull app.shd` writes both versions into the file, as a merge does:

```
error[S0501]: `greet` was changed here and on main
  --> app.shd:16:4
   |
16 | fn greet(name: Text): Text {
   |    ^^^^^
   |
   = note: on main: "Greet in the evening" by agent:helper, 5 min ago
   = note: main has it as

      fn greet(name: Text): Text {
        "Good evening, ${name}!"
      }

help: `shadow pull app.shd` writes both versions into app.shd, for you to decide
help: to keep what app.shd has, leave it so: `shadow save app.shd --replace`
```

A file that was never saved in your folder, such as one that somebody sent you, is compared with what `main` had before. If it has a definition as that was before, it may be an old copy, so nothing is saved either. `shadow pull` brings it up to date. If you went back on purpose, `--replace` saves it as it is.

An agent that reads the code at some version and sends its edit later says so with `--base <version>`, by the version's name or its digits. What others changed since is then kept, put together with the edit, or refused in the same way.

Nobody's work is silently overwritten, and lines that only stand next to each other never conflict.

### Other people, and other computers

Your projects are in an organization with your name, and only its members see them. Invite somebody with a link that works once:

```sh
shadow hub invite you
```

```
https://shadowlang-hub.fly.dev/signup?invite=shi_…
Send it to one person. It makes their account and adds them to you as member; it works once, until 2026-12-31.
```

`shadow hub org create acme` makes an organization for a team, `shadow hub project create acme/shop` a project in it, and `shadow hub project public you/myapp` lets anybody look at one.

On another computer, or to work on a project that somebody else made, clone it:

```sh
shadow clone you/myapp
```

```
✓ Cloned you/myapp into myapp: 11 definitions on main, environment dev.
  https://shadowlang-hub.fly.dev/you/myapp

  app.shd     Note, router, home, greet and 7 more
  AGENTS.md   tells coding agents how to work here

Next:
  cd myapp
  shadow dev
```

The address of its page does as well, and signs you in on the way if this terminal isn't yet. The Hub keeps definitions, not files, so a clone writes them into files anew: one file for a small project, and for a bigger one a file for each first part of the names, so that `notes.add` is in `notes.shd`. Guides are in `docs/`. Move definitions to other files as you like, they are known by their names. `shadow hub use you/myapp` is for a folder that has your files already, and `shadow hub` says who is signed in and which project this folder uses.

**In a browser**, the pages of the Hub show what the commands do:

- **A project** opens on its environments: one line of `main`'s changes with each environment on the change it serves, so you see what is live, what isn't yet, and how far behind an environment is. One that serves another branch has a line of its own beside it.
- **Requests** are merges and promotions that wait for someone. A review shows each changed definition with its tests, and what the new version may do that the old one couldn't. Comment on a line, ask for changes, reject it, or approve it with your passkey.
- **Environments** goes to any version, newer or older, and shows an environment's routes, schedules, grants and servers.
- **Code** has every name with its source, docs, versions and tests, what it uses and what uses it. Add `?at=` to the address with a branch, `env:prod` or a hash to see another state.
- **Settings** has the tokens that agents, CI and servers use, the people who can approve, and what needs their approval.
- **Search** (the field at the top of every page, or the `/` key) finds while you type, in the project or library you are looking at or in everything you may see: names, words from docs, types (`: Text -> Int`), effects (`!Net`) and routes (`GET /notes`), as `shadow find` does.

A version has the same name there as in your terminal, such as `proud-raven e2654d`, with a square in a color of its own to tell it apart.

### Connecting an agent

An agent that works in your folder's terminal uses the same commands as you do, and `AGENTS.md` tells it how. It says who it is with `--as agent:claude`, or `SHADOW_AS=agent:claude` in its environment, so that the history shows what it did.

An agent, or a CI job, that works by itself doesn't sign in as you. Give it a token of its own:

```sh
shadow hub token create agent:claude
```

```
shd_…
✓ A token for agent:claude in you/my-first-shadow (read, write). It is shown once.

Where agent:claude runs, set:
  SHADOW_STORE=https://shadowlang-hub.fly.dev/p/you/my-first-shadow
  SHADOW_STORE_TOKEN=<the token>
  SHADOW_AS=agent:claude
```

With these, every `shadow` command works on the project as that agent, from any folder. `shadow mcp` also runs an MCP server, for any agent that speaks MCP (Claude Code, for example). It has tools to list, view and query the code, submit edits, run tests, check evidence, and request a promotion. Add it to the agent's MCP config:

```json
{
  "mcpServers": {
    "shadowlang": {
      "command": "shadow",
      "args": ["mcp"],
      "env": {
        "SHADOW_STORE": "https://shadowlang-hub.fly.dev/p/you/my-first-shadow",
        "SHADOW_STORE_TOKEN": "<the token>",
        "SHADOW_AS": "agent:claude"
      }
    }
  }
}
```

The agent can do everything you've done in this guide, and where changes need approvals its promotes become requests: it gets the request and the link to pass on to you, never a command that approves. Only your passkey can do that. `shadow hub token ls` lists the tokens, and `shadow hub token rm` ends one.

---

## 15. The safety net: approvals

Every promote gathers *evidence* before the pointer moves: the tests, which effects each route gains or loses, what it does with your data, holes still reachable from a route, route changes, and which definitions may newly look inside an opaque type. You've seen it print each time. Failing tests, holes and effects the environment doesn't grant all block a promote to `prod`.

Shadowlang doesn't record or replay production traffic. For metrics and request traces, use the observability tools you already have. The server's log goes to stderr, and with `--log json` they can read that too ([section 9](#9-shipping-environments-promote-and-rollback)).

### Approvals: "should this code be allowed to do that?"

So that what follows is about one change, bring `prod` up to date first:

```sh
shadow promote prod
```

Now suppose a helper agent decides that `notes.add` should post every new note to your team's chat. You play the agent here, which is what `--as agent:helper` says. It takes the function out of the codebase:

```sh
shadow scratch notes.add --out chat.shd
```

And it has this in `chat.shd` when it is done:

```shadow
origin Chat = "https://chat.example"

fn notes.add(id: Text, body: Text): Text / {Db, Log, Net<Chat>} {
  Db.put("note:" ++ id, body);
  Log.info("saved note " ++ id);
  let _ = Http.send(Chat, Request.post("/hooks/notes") |> Request.withBody("New note: " ++ body));
  "saved " ++ id
}
```

```sh
shadow save chat.shd --as agent:helper --intent "post new notes to chat"
shadow promote prod --as agent:helper
```

```
✓ main is now bold-dune 089fb9
  ~ notes.add
  + Chat
    used by notesRoundTrip
  ! notes.addTwice still uses the old version: undeclared effect `Net<Chat>` in `notes.addTwice`
✗ bold-dune 089fb9 can't go to prod yet
  ✗ POST /notes/:id needs Net<https://chat.example>, which prod does not grant
    help: a person can promote it with `--grant 'Net<https://chat.example>'`, which grants that with this version
```

Two things happened:

1. **The patch flagged a ripple effect.** `notes.addTwice` calls `notes.add` but only declares `{Db, Log}`. It stays on the old `notes.add` and shows up as a to-do, so posting can't sneak in through a caller that never asked for it.
2. **`prod` doesn't grant `Net<https://chat.example>`**, so the change stays out. `shadow check prod` adds why that is worth a thought: `! a rollback can't undo what it sends to https://chat.example`.

Here is the uncomfortable part. So far nothing stops the agent from adding that `--grant` itself. `--as agent:helper` is only a label: anything that can run commands in your terminal can type any name it likes, and use the Hub as you. A name isn't a person.

So an environment can ask for something an agent can't produce: the approval of a person, who uses their passkey in a browser. The Hub checks every change, so one lands only with that approval. Ask for it on `prod`:

```sh
shadow env set prod --approvals 1
```

```
Nobody can approve changes here yet

Open this to set up who can, with your passkey:
  https://shadowlang-hub.fly.dev/p/you/my-first-shadow/setup#k=8cmApL1xJ1VWtxiZ4dMYGi9dBxSL9J0b

Waiting · Ctrl-C to stop
✓ you can approve changes now.

Require approvals for prod · needs an approval
  Every change to prod needs an approval.
  Rolling back to a version that was approved before needs no new approval.
  It also approves what prod serves now, playful-walnut 5d79c9, as it is.
  prod may use Db and Log.
```

It opens two pages in your browser and waits for you at each. On the first, **Become the first approver** enrolls your passkey. From then on an agent's changes to `main` need your approval too (*Requests into main*, below). On the second, **Approve** signs the new rule with it:

```
✓ Approved by you.
✓ prod needs 1 approval for every change
```

Until now anybody could change what `prod` may use, its secrets and its settings, so what is set by then is listed for whoever signs, and so is code that may do something other than it says. For an environment that serves nothing yet, the approval of its first version shows it. `shadow trust` shows at any time who can approve, and what needs that.

Now the agent asks for its change, with the grant that it needs:

```sh
shadow promote prod --grant 'Net<https://chat.example>' --as agent:helper
```

```
This change to prod needs an approval. Request req_55cd3cc0ad29b776 waits for it.
  + may use Net<https://chat.example>
  ~ POST /notes/:id  now uses https://chat.example
  ! a rollback can't undo what it sends to https://chat.example

A person approves it with their passkey:
  https://shadowlang-hub.fly.dev/p/you/my-first-shadow/approve/prod/req_55cd3cc0ad29b776#k=8cmApL1xJ1VWtxiZ4dMYGi9dBxSL9J0b
```

Nothing changed yet. The agent's command ends there with exit code 3, so the agent can pass the link on to you. `shadow requests` lists everything that waits for someone, and so does **Requests** on the project's page.

Open the link. The page says first what changes for everyone else: that `prod` may now use `Net<https://chat.example>`, that `POST /notes/:id` does, and that a rollback can't undo what it sends. Below that is each definition that changed, with the lines, and what the Hub's own run of the tests says. **Approve and promote** asks for your passkey, and puts it live. **Reject** says no, and **Comment** asks a question first.

```sh
shadow env ls
```

```
dev   proud-raven e2654d  main, 13 behind                   Add router and 2 more
prod  bold-dune 089fb9    main, up to date  needs approval  post new notes to chat
```

That is the version you approved, even if `main` had moved on since. With **Approve only**, somebody else can finish it later, the agent included, because the approval is what counts: `shadow env finish prod req_55cd3cc0ad29b776`.

The same review is in your terminal, with `shadow request show`, and `shadow approve` opens the page. When you run a command like that `promote` yourself, it opens the page for you, waits there, and carries on as soon as you approved:

```sh
shadow promote prod --grant 'Net<https://chat.example>'
```

```
This change to prod needs an approval
  + may use Net<https://chat.example>
  ~ POST /notes/:id  now uses https://chat.example
  ! a rollback can't undo what it sends to https://chat.example

you can approve it with a passkey:
  https://shadowlang-hub.fly.dev/p/you/my-first-shadow/approve/prod/req_55cd3cc0ad29b776#k=8cmApL1xJ1VWtxiZ4dMYGi9dBxSL9J0b

Waiting · Ctrl-C to stop, it stays open
✓ Approved by you.
```

Every command that needs an approval does so: merging a request, setting a secret, changing what an environment asks for. `--wait` (or `--wait=10m`) has an agent or a script wait the same way, and `--no-wait` never waits.

What makes this hold:

- **An approval is for one exact change.** It signs the version, the routes, the grants, the state of `prod` it started from and the evidence it saw, and it expires after an hour. If someone pushes a different version, the approval doesn't fit it.
- **What waits goes on waiting.** When something else changes `prod` first, the Hub asks for the rest again, from what `prod` is by then, with everything that was said about it. The link stays good, and approvals given before don't count any more. A request ends there only when nothing of it is left to do, when both changed the same thing, or when it would no longer go through, and it says which.
- **The touch is the proof.** The Hub only counts signatures that say "a person was present", from passkeys that you enrolled. They are in a signed list, the *trust log*, which every machine that runs your code checks. An agent can mint as many keys named `human:you` as it likes; none of them are enrolled.
- **The Hub makes the change itself.** `shadow promote`, `rollback` and `env set` only ask it to. It works out what `prod` would serve, checks that, and writes both the request that waits for you and, once you approved, the new version. It takes neither from a client.
- **What a review says is checked first.** Before it asks, the Hub saves the code that a change brings again from its own text, and holds each new library against its signed release. What doesn't come out the same is at the top of the review, under `NOT CONFIRMED`, and needs an approval under every rule. A merge request into a branch that needs approvals says it too.
- **Servers check too.** `shadow serve` and every other command refuse an environment that needs approvals when its record isn't covered by them, so going around the Hub doesn't help.
- **Going back needs no new approval** when people approved that version with the policy, settings and secrets that `prod` has now. It comes back with what they approved for it: a grant that a later version was given goes with that version, and `rollback` says so. If the policy, a setting or a secret changed since, going back waits for a person too.
- **No is an answer too.** `shadow reject req_55cd3cc0ad29b776 "not before Monday"` closes a request: approvals no longer count for it, and asking again says who rejected it and why. Only a person can open it again with `shadow reopen`, when a person rejected it.
- **Riskier changes need more people.** Once two or more people are enrolled, code that can reach an effect that can't be undone (`Net`, `Declassify`) needs two of them, and the person who asked for the change can't be the only one who approves it. Add a member of your organization with `shadow trust add-key sam`.

Two more rules worth knowing: environments whose name starts with `sandbox` can never be granted an effect that can't be undone, and on `prod` a promote is blocked while any typed hole is reachable from a route.

`shadow check prod` gathers all of this evidence without moving anything. It's a good habit before a promote.

### Requests into main

Once somebody can approve changes in a project, an agent's changes reach `main` through a request that a person approves. The agent works on its own branch and runs `shadow request open agent/x`, with a title when the branch has more than one change: `shadow request open agent/x "Remind people of their todos"`. You read it as any other, with its docs and whether the result typechecks and passes its tests, and approve it with `shadow approve <n>` or on its page. Then you or the agent can merge it: `shadow request merge <n>`. Once you asked for changes, no agent can, until you say that it looks good.

An approval lasts while other changes go into `main`. Only when one of them changes a definition that the request changes too, so that the merge puts the two together (section 14), somebody has to approve what that gives.

Your own edits to `main` need no approval, and a request with only people's changes needs none either. An agent may merge such a request, unless the merge has to put a definition together: then a person merges it.

A change records who wrote it, and the Hub takes from an agent's token only changes an agent wrote: give an agent with its own token the same name in `SHADOW_AS` (section 14). `shadow trust branch main --approvals 2 --always` asks for two people on every change, and `shadow trust branch main --off` drops the rule.

### What a change does with your data

The effect `Db<bookings>` says that a route may use the table `bookings`. It doesn't say whether it reads the bookings or deletes them. So `check` and `promote` say of each route which tables it reads and which it writes, and which labelled data (section 17) leaves the server with it:

```
  ~ POST /bookings  now sends Member.email (personal) to https://mail.example; writes members
```

- It is there for each route and schedule that is new or runs other code, and tells only what the version served now doesn't do. `approve` shows it first: `! POST /bookings now sends Member.email (personal) to https://mail.example; writes members`.
- Everything that the route reaches counts: its guards and layers, the libraries it calls and the jobs it starts. Like the effects, it is what the code may do, so it can say too much but not too little.
- `any table` stands for code that takes any table it is given (`Table<Text, r>`) or works on tables by itself with `Db.read` and `Db.write`. `Db.put` and `Db.get` use the key-value store.
- A merge request says the same of each function that it changes: beside its name, `shadow request show` has `now writes members`.

### Ask only about the changes that matter

With `--approvals 1` a person approves every change to `prod`. Once agents promote many small changes a day, most of them say nothing new to whoever reads them. A rule can ask for less:

```sh
shadow env set prod --approvals 1 --approve widening --writes payments
```

Now a change waits for a person when it lets `prod` do more:

- It has new effects, grants or routes, points a route at another function, brings in code from a new publisher, or changes the policy, a setting or a secret.
- A route or a schedule writes a table that it didn't write before, sends labelled data somewhere new, or calls it public (`asPublic`). A table that is only read doesn't count.
- A field, an operation or a function is no longer `@Secret` or `@Personal`. From then on nothing would tell you where that data goes, so the evidence does it now: `Member.key is no longer secret`. It counts whatever the rows of a table go on with: a field with another name (`Member.contact, which was email, is no longer personal`), a type that was made anew under the old name, and a field that is back after versions without it.
- A migration is one-way.

`--writes` names the tables that are worth a look each time. Every change to the code that writes `payments` waits too, even if it does nothing new: the route itself, a function that it calls, a library, or a migration of the table's rows.

```
This change to prod needs an approval. Request req_0f3e1701cdcd898a waits for it.
  ~ POST /pay runs changed code
  the code that writes payments changes: POST /pay
```

Everything else lands as soon as its tests pass. `shadow check prod` says beforehand whether a change has to wait, and why. A rule holds for the table, not for its name, so renaming `payments` doesn't get around it.

### New routes go live through promote too

Adding a route is a new way in from the outside, so it gets the same checks as a code change. `shadow env set` only stages it:

```sh
shadow env set prod --route "GET /stats=notes.count" --as agent:helper
```

```
✓ Changed prod
  + GET /stats  notes.count

Next: shadow promote prod, which changes its routes
```

Nothing that `prod` serves has changed yet: `shadow env show prod` says that the route starts at the next promote. That one, `shadow promote prod`, runs the tests, works out the new route's effects, and waits for your approval (`+ GET /stats  reads the key-value store`). Pointing a route at a different function works the same way. So does taking one away. A rollback puts back exactly the routes that were served before.

---

## 16. Running it for real: servers, settings and secrets

Until now the app ran on your own computer. This section is for when other people use your app: where it runs, where its rows are, how it gets its API keys, and what keeps one request from using up the machine. Nothing here has to be typed along.

### Servers: where your app runs

The Hub decides which version each environment is on. The app itself runs on machines of yours: a virtual machine of any cloud, or a computer under your desk. This turns one into a server of `prod`, over SSH:

```sh
shadow hub server add root@203.0.113.7 --env prod
```

```
prod of morgan/notes on root@203.0.113.7
✓ Joined morgan/notes as web1, a server of prod
✓ web1 runs kind-jasmine c2b963 at http://203.0.113.7:8080

  Options  /var/lib/shadow/morgan/notes/prod/env, then systemctl restart shadow-notes-prod
  Data     /var/lib/shadow/morgan/notes/prod/data
  Log      journalctl -fu shadow-notes-prod

✓ http://203.0.113.7:8080 answers from here
```

From now on it follows `prod`: what you promote runs there a second later, and a rollback as well. Without a machine's name, `shadow hub server add` prints a line that you run there yourself, as "Add a server" on the environment's page does. That line works once, for 15 minutes.

- **What it needs.** Linux on x86-64, and a way out to the Hub and to GitHub. Where systemd runs, the server is a service that starts with the machine. Anywhere else, in a container for example, it serves until it is stopped, and the same line starts it again.
- **Options.** `--port`, `--db`, `--data` and `--config name=value` mean what they mean for `shadow serve`. The server keeps them as variables in its `env` file, so a restart is all it takes to change one.
- **HTTPS.** Have a web server in front that looks after certificates, such as [Caddy](https://caddyserver.com): `caddy reverse-proxy --from app.example.com --to :8080`. Add the server with `--config publicUrl=https://app.example.com`, the address that everyone gets to see, and with `--client-ip-header x-forwarded-for`, which has the visitor's.
- **Secrets.** If `prod` has some, the key that opens them goes along from this folder. If it isn't here, the server asks for it.
- **More than one.** Servers of one environment share their rows in a Postgres, and files and the job queue in a bucket: add each with the same `--db` and `--data` (see below).
- **Later.** `shadow hub server ls` lists the servers with the version that each one runs, `shadow hub server update root@web1` brings one's `shadow` up to date, and `shadow hub server rm web1` ends its access.

### Where your app's data lives

The Hub holds your code, and what your environments serve and allow. It never holds your app's data, so a token for the Hub doesn't let anyone read or change that. It lives with the servers that run the app, on the machine's own disk unless you say otherwise: `shadow serve prod` keeps the rows of its tables in a SQLite database, `.shadow/data/prod/app.db`, and the rest beside it, in `.shadow/data/prod/files`. That is uploaded files, what `Db.put` stores, events, jobs, schedules and workflow runs.

`--data` (or `SHADOW_DATA`) moves that folder, for example to a mounted volume so it survives a new machine image. `--db` (or `SHADOW_DB`) puts the rows in your own managed Postgres instead (section 11).

```sh
shadow serve prod                                            # .shadow/data/prod/ on this machine
shadow serve prod --data /data/prod                          # a mounted volume
shadow serve prod --db postgres://app@db.example.com/myapp   # your own managed Postgres
```

SQLite and a folder serve one machine. To run several servers for one environment, point them all at the same Postgres with `--db`, and at one bucket with `--data s3://myapp-data/prod`: that is how they share rows, and files, events and the job queue. Without `--data`, each would keep its own files, run its own jobs and run every schedule.

With `--data`, that place also keeps a copy of each version the server verifies: the signed environment record, the trust log and the code it serves. So a request never waits on the Hub. While the Hub is down, running servers keep serving, a machine that restarts or a new one starts from the kept copy, and the Hub is asked again at most once a second. The health check then adds `"hub": {"reachable": false, "downSince": "..."}`, and its status says `Hub unreachable since ...`.

A server tells the Hub which version it runs. `shadow promote prod` waits until all of them are on the new one. If some can't go along, it names them and ends with exit code 1:

```
✓ prod is now kind-jasmine c2b963
  web1 runs it
  web2 stays on bold-dune 089fb9: its shadow is too old for it, `shadow hub server ls` says how to update it
```

Give `shadow check`, `promote`, `rollback`, `jobs` and `gc` the same `--data` (or `SHADOW_DATA`), so the table checks count the rows where the app keeps them, `shadow jobs` reads the right queue and `shadow gc` finds the files. Without it, run `shadow jobs` and `shadow gc` in the folder that the server runs from. A promote made anywhere else can't see which jobs wait. If it removes the function of one, that job fails, and one whose function takes another argument now runs the function that it was queued with.

### Settings and secrets

**Settings.** Values that differ between deployments, such as a public URL or whether sign-ups are open, come from `Config.get(name)`, which answers an `Option<Text>`. The operator sets them when starting the server, with `shadow serve prod --config publicUrl=https://hub.example --config signups=open` or with `SHADOW_CONFIG_publicUrl=...` variables (a flag wins over a variable of the same name). They are fixed while the server runs. `Config.get` performs the `Config` effect, so the environment must grant it, and a function that reads a setting says so in its type, like one that reads the clock. Tests see no settings (`shadow run --config name=value` gives some). Names are letters, digits, `_`, `.` and `-`. Keep secrets out of them: any code the environment lets read settings can log one. `shadow init` does not grant `Config` (or `RateLimit`) to `dev`; add them with `shadow env set dev --grant +Config,+RateLimit`.

**API keys and other secrets for an environment.** An API key is set on the environment, not in code: `shadow secret set prod stripeKey --for https://api.stripe.com` asks for the value without showing it (or takes it from a file: `< key.txt`), seals it on your machine and sends only ciphertext, so the Hub can't read it, and the signed environment record pins which ciphertext is current. The first secret of `prod` makes the key pair that all of them are sealed to (post-quantum, X-Wing: X25519 + ML-KEM-768). Its private half goes only to prod's servers: it is in `.shadow/env-keys/prod.key`, where `shadow serve prod` finds it and `shadow hub server add` takes it from (`SHADOW_ENV_KEY` holds it, or `--env-key-file <path>` names it, where that is easier). It is nowhere else, so keep it. `shadow secret keygen prod --force` makes another one, and then each secret has to be set again. `--for` says where the key may go: one or more origins, or `signing`. In code, `Secrets.get("stripeKey")` is a `Secret<Text>` that holds only the name: `Http.read(Stripe, Request.get("/v1/balance") |> Request.withAuth(Auth.bearer(Secrets.get("stripeKey"))))` sends it as `Authorization: Bearer` (`Auth.basic`, `Auth.header` and `Auth.query` for other APIs), and the server puts the value in only if the request goes to an origin the secret is for (and never follows a redirect). `Secrets.hmac("sha256", key, bytes)` signs and `Secrets.matches(key, text)` compares in constant time, for secrets set `--for signing`; `Secrets.deriveHmac` derives a key from one without reading it, for signing schemes such as AWS Signature Version 4. The program can't map, seal or store such a secret, and reading the value takes `declassify`, so the environment must grant the irreversible `Declassify`. Servers pick up a new value within a second, without a restart, and keep the ciphertexts beside their kept copy of the record. `shadow secret ls` lists names, where each may go and who set it, never values, for all environments or for the one you name. Where changes need approvals, a change to a secret needs one like a code change does, and the approval covers exactly the ciphertext it was asked for. If you didn't wait for it, `shadow env finish prod <request>` writes it once it is approved. In tests each secret is a placeholder named for it.

### Limits: rates, steps, memory and time

**Rate limits.** `RateLimit.take(key, perMinute, burst)` answers 0 and uses a token when the call may go ahead, or answers the whole seconds to wait. Each key has a token bucket that holds `burst` tokens and refills at `perMinute`; a refused take uses nothing. The server keeps the buckets in memory, apart for each environment: a restart, or another machine, starts afresh, so use it to slow down guessing and floods, not to count anything that must add up. Keys are up to 512 bytes; `perMinute` and `burst` are 1 to 1,000,000. In tests the clock stands still, so a spent bucket stays spent.

```shadow
fn signin(req: Request): Response / {RateLimit} {
  let wait = RateLimit.take("ip:" ++ Request.clientIp(req), 30, 10);
  if wait > 0 { Response.withHeader(Response.text(429, "slow down"), "retry-after", Int.toText(wait)) } else { Response.ok("go on") }
}
```

**Who is calling.** `Request.clientIp(req)` is the address of the machine on the other end of the connection. Behind a proxy that is the proxy, so tell the server which header the proxy puts the real address in: `shadow serve prod --client-ip-header x-real-ip`. Only that header is believed, never `X-Forwarded-For` or any other a caller could send itself; if it holds a list, the last address (the one your proxy added) is used.

Evaluation runs on a step budget called *fuel*, so a runaway loop stops with an error instead of hanging the server. A request, a test and `shadow run` get 20,000,000 steps, about a second of work, and enough to go through a 1 MB CSV a character at a time. A job gets 1,000,000,000, about a minute, and so does `shadow run` with a function that may wait for recipes (its effects include `Derive`).

An environment can have other limits. With `shadow env set prod --request-steps 50000000` a request may take 50,000,000 steps there, and so may one event of a live view. `--job-steps` sets how many a job may take, and with it a scheduled run, a recipe, and a workflow each time it goes on. `default` instead of a number goes back. The limits are part of the environment, like its grants: every server goes by them, `shadow env show prod` lists them, `shadow env create staging --like prod` takes them along, and where a change needs an approval, so does one of them. More steps give a request no more time: it is stopped after 60 seconds, unless a `Layer.timeout` says otherwise.

What a run waits for counts as its own work: a job that calls `Derive.get` pays the steps of making what the recipe describes, unless that is made already. A recipe that a page links gets as many steps as a job. Work on a picture takes steps for its pixels: a JPEG of 800 by 600 takes 240,000, and an AVIF, which searches long for a small file, 30,000,000. A server makes pictures beside the threads that answer requests, with at most half of the machine's cores.

A call of a builtin is one step, and more when it has much to go through: `List.contains` takes a step or two on a list of ten numbers, and about 1,250 on one of 10,000. Lists, Maps and Sets share what they have in common with the ones they were made from, so adding an item takes a few steps however many there are. `==`, `Json.parse`, `Html.render` and the rest pay for the size of their data in the same way, so a step stands for a similar amount of work wherever it is spent. The price depends on the values alone, so a run takes the same steps on every machine. A jet charges fuel in proportion to its work too, but less than evaluating the definition step by step, so a loop that ran out of fuel in std's own code can finish with the jet.

A run of any kind may also hold at most 256 MiB of memory, and code that comes to hold more stops with a `limit` error. `shadow serve --request-memory <MiB>` sets another limit for a server's requests, live view steps and jobs (0: none). Code may nest 2,000 levels deep, which leaves room for close to 2,000 statements in a row (`shadow explain S0109`), and what one column of a table holds may nest 1,000. The types in a definition may not grow far larger than its code (`S0315`).

To see where a served program spends its time, run `shadow serve` with `SHADOW_PROFILE=<file>`: every two seconds the file gets each function (by hash), builtin and effect with its calls and time, slowest first. Profiling only reads the clock, so the program runs exactly the same steps with it on.

A pure function that takes nothing, like a page's fixed markup (`fn landing(): Html { <div>...</div> }`), is computed once per server thread and remembered by its hash: it can only ever compute the same value. Each later call still charges the fuel computing it took, so a run finishes, or runs out of fuel, exactly where it would have.

### HTTPS, and cleaning up

**HTTP/2.** `shadow serve --tls-cert cert.pem --tls-key key.pem` serves HTTP/2 over TLS, and still answers HTTP/1.1 (and WebSockets) on the same port. Without a certificate it serves plain HTTP/1.1, which is what you want behind a proxy that handles TLS.

**Cleaning up.** Event topics and saved files grow until something removes them. `shadow gc` does:

```sh
shadow gc dev --dry-run
shadow gc dev --events 7d --files 1d
```

```
dev
  events: removed 1204 old entries from 3 topics
    room.lobby: 1180 (kept 1181..1422)
  files: 12 stored, 9 in use, removed 2, 1 unused but inside the grace period
```

Event entries older than `--events` (7 days by default) go. A browser that was away longer resumes from the oldest message kept. A file stays as long as its sha256 appears anywhere in the environment's data (a table row, an event) or in code the environment serves or could roll back to. Others go once their last `Files.save` is more than `--files` ago (1 day by default), so a request that saved a file but hasn't stored its row yet never loses it. Uploads that never finished because a server stopped go after the same time. Run it from a scheduled job; it is safe to run on several machines at once.

### Keys and signatures

- **Signatures survive a broken algorithm.** New software keys and Hub keys sign with Ed25519 and ML-DSA-65 together, so a signature holds as long as either algorithm does, and passkeys that offer ML-DSA are preferred. `shadow trust algorithms` decides which signature algorithms count for people (`--human`), agents (`--agent`) and the Hub (`--hub`), retires one (`--retire`: no new keys, old signatures stay valid) or distrusts a broken one everywhere at once (`--distrust`), and can require post-quantum signatures (`--require-post-quantum on`). It is a signed entry in the trust log like any other, and it refuses a policy that would leave nobody able to sign.
- **What a key signed outlives it.** An agent's enrolled key ends after 30 days (`shadow agent enroll agent:claude --ttl 90d`), or when somebody revokes it (`shadow trust revoke claude`, with a name or the beginning of a key's id). It changes nothing from then on, and the environments that it changed before stay as they are until somebody else changes them. Enrolling the agent again gives it a new key.

---

## 17. More power: generics, traits, your own effects and labels

Everything so far used the types the language gives you. This section shows how to write your own generic code, give types behaviour with traits, define effects of your own, narrow an effect to one table or one website, and mark data as personal or secret. It uses what you know from the first part, and you don't need all of it at once: read about generics and `Result` first, and come back for the rest when you want it. Most of the examples are in [`09-types.shd`](../examples/tutorial/09-types.shd):

```sh
mkdir ../types && cd ../types
cp ../tutorial/09-types.shd types.shd
shadow init
shadow save
shadow test
```

### Generics

A type or function can take type parameters in `<..>`. Callers never write them: the checker works them out at each call.

```shadow
type Pair<a, b> = { first: a, second: b }

fn swap<a, b>(p: Pair<a, b>): Pair<b, a> {
  Pair { first: p.second, second: p.first }
}
```

`Result<a, e>` is built in, with `Ok(value)` and `Err(problem)`. Put `?` after a `Result` (or an `Option`) to hand back the `Err` (or `None`) at once and carry on with the value otherwise:

```shadow
fn ageGap(a: Text, b: Text): Result<Int, Text> {
  let x = readAge(a)?;
  let y = readAge(b)?;
  Ok(if x > y { x - y } else { y - x })
}
```

A line that only calls such a function, like `Http.send(Mail, req);`, throws the `Result` away, and with it the news that something failed. It gets a warning (`unused_result`). Where it really doesn't matter, say so: `let _ = Http.send(Mail, req);`.

Renaming a type parameter changes no hash. A function that serves a route can't be generic: a route must say exactly what it takes and returns. (Behind a guard, a handler may leave its effects to the guard's value: see section 10.)

### Effect variables

A function that calls a callback performs whatever the callback does. Say so with an effect variable, written in the effect set like a type parameter:

```shadow
fn twice<a, e>(x: a, f: fn(a) -> a / {e}): a / {e} {
  f(f(x))
}
```

`twice(n, fn(x: Int) => x * 2)` is pure. `twice(msg, fn(t: Text) => { Log.info(t); t })` performs `Log`, and the caller has to declare it. An effect can never hide inside a function value: passing a callback that sends email to a function that promises to be pure is an error (`S0403`). The built-in `List.map`, `List.filter`, `List.fold` and friends work the same way.

A type that holds functions can have an effect variable too. The type says what running those functions performs:

```shadow
type Mailer<e> = { from: Text, deliver: fn(Text, Text) -> Unit / {e} }

fn welcome<e>(m: Mailer<{e}>, to: Text): Unit / {e} { m.deliver(to, "Welcome, from ${m.from}") }

fn logged(): Mailer<{Log}> { Mailer { from: "us", deliver: fn(to: Text, text: Text) => Log.info("${to}: ${text}") } }
```

`welcome(logged(), "ann")` performs `Log`. Effects are always in braces, as an argument too: `Mailer<{Log}>`, `Mailer<{Net<Mail>, Secrets}>`, `Mailer<{}>` for one that performs nothing. The effects have to be the same where a type is expected, not fewer: a function that takes any mailer takes a `Mailer<{e}>`.

### Traits

A **trait** names something a type can do, like an interface. `Eq`, `Order`, `Hash` and `Show` are built in, and work on your own records and variants without any code, as long as they contain no functions. Write an **impl** to give a type your own version, or to give it a trait of your own:

```shadow
trait Describe<a> {
  fn describe(x: a): Text
}

impl Describe<Planet> {
  fn describe(p: Planet): Text { p.name ++ " (" ++ Int.toText(p.moons) ++ " moons)" }
}

fn describeAll<a: Describe>(xs: List<a>): Text {
  Text.join(List.map(xs, fn(x: a) => Describe.describe(x)), ", ")
}
```

`<a: Describe>` is a **bound**: `describeAll` takes a list of anything that has a `Describe` impl, and the checker refuses a call with a type that has none (`S0321`).

A method can perform effects. The trait names them, as in `fn save(x: a): Unit / {Db<notes>, Fail<Text>}`: an impl may perform those and no others, and a function that calls the method has them in its own signature.

The built-in traits of a record use the impls of the types inside: with an `impl Show<Planet>`, a list or a record of planets shows them that way too. In the few cases where there is no end to the types inside, `S0323` asks for an impl of the record's own.

A generic function may only do with an `a` what its bounds say. One that writes it as JSON needs `<a: Encode>`, one that compares it with `==` needs `<a: Eq>`, and one that sorts it or compares it with `<` needs `<a: Order>`.

Each trait and type has at most one impl that everyone gets (`S0322` if you write a second). It is stored under the name `Describe.Planet`, and goes along when you rename the trait or the type. When the checker picks an impl, it writes that impl's hash into the caller. An impl you write later counts for existing code too: what used the built-in one moves to yours, for the type or for one that holds it, as the callers of a function move when you change it. All code has to agree on how a type is compared: a `std.Map` is kept in the order of its keys, and can't be read in another. So `using` can't give one call of `std.Map.insert` an `Order` of its own (`S0325`), and a library's type keeps the built-in one its library was made with (`S0323`).

When a type changes and its impl can't move with it, the code that uses that impl stays on the old version too, as a to-do, and `promote` refuses a route that would have to do without it: the built-in one never quietly takes its place. Change the impl to fit the new type, and that code follows. For another way of doing it, write a **named impl** and ask for it with `using`:

```shadow
impl byName: Order<Planet> {
  fn compare(x: Planet, y: Planet): Ordering { Order.compare(x.name, y.name) }
}

fn alphabetical(): Text { describeAll(List.sort(planets(), using byName)) }
```

You can write an impl for a library's type too, such as a `Show` for the `Money` of a library `money`. If a later release brings one of its own, your code still goes by yours, and `shadow lib upgrade` tells you (`shadowed_impl`). To go by the library's from then on, delete yours with `shadow delete Show.money.Money`: the code that uses it moves over. When two libraries each bring an impl for a type of a third, write your own, which takes the place of both. Only `Eq`, `Order` and `Hash` have to come from the type's own library (`S0323`), since its code compares values too: to compare them in another way, wrap the type in one of yours.

`==` asks a type's `Eq`, and `<`, `<=`, `>` and `>=` ask its `Order`: the same ones `List.contains` and `List.sort` go by. With this impl two addresses are equal however they are capitalized, and so are two records that differ in nothing else:

```shadow
type Email = { address: Text }

impl Eq<Email> {
  fn eq(x: Email, y: Email): Bool { Text.lower(x.address) == Text.lower(y.address) }
}
```

`std.Dec.of(350, 2) == std.Dec.of(35, 1)` is true for the same reason, since 3.50 and 3.5 are the same price, and `<` works on prices, dates, times and durations. A type without an impl of its own is compared by its structure: numbers by size, texts by their code points (so `"Z" < "a"`), lists item by item, variants in the order they are declared (`None` before any `Some`), and records field by field, in the alphabetical order of the field names. When that is not the order you want, write an `impl Order`.

A function can't be compared, nor can a record that holds one, nor a `Secret` (`S0321`; `Secret.equals` compares a secret with a text). `x == None` and `xs == []` ask only whether there is anything, so they work whatever the type inside. Pages, requests and responses can be compared: a function inside one, such as that of an `on:input`, is the same as another when it is the same code with the same values in it. An `eq` compares what is inside its two values, as the one above does. `x == y` in there would ask the same `eq` again and never end, so an edit that says so is refused (`endless_recursion`), also where it does so through another function.

An `opaque type Token = { .. } for issue, spend` can be built, read and matched only by the definitions listed after `for`. `Secret<a>` is opaque to everyone. It has no `Show`, so a secret can't end up in text by accident. Read one with `declassify(s, "reason")`, which performs the irreversible `Declassify` effect.

The list says whom you trust with the type, not what the type is, so letting one more definition in changes neither the type nor its callers. Declare the type again with the longer list: the edit says `+ peek may look inside Token`, and so does the next promote, if a route reaches `peek`. A definition can come off the list once it no longer looks inside. A library's types are open to that library only.

### Your own effects

`Fail<e>` is built in. `Fail.fail(problem)` stops, and `catch` turns everything that might fail into a `Result`:

```shadow
fn port(t: Text): Int / {Fail<Text>} {
  match Text.toInt(t) {
    Some(n) => n,
    None => Fail.fail("bad port: " ++ t),
  }
}

fn ports(xs: List<Text>): Result<List<Int>, Text> {
  catch(fn() => List.map(xs, port))
}
```

Declare an effect of your own with `effect`. The code that performs it says *what* it needs, and a `handle` around that code says *how*:

```shadow
effect Counter {
  fn next(): Int
}

fn numbered(xs: List<Text>): List<Text> / {Counter} {
  List.map(xs, fn(x: Text) => Int.toText(Counter.next()) ++ ". " ++ x)
}

fn countFrom(start: Int, xs: List<Text>): List<Text> {
  handle numbered(xs) with Counter(n = start) {
    next() => resume(n, n + 1),
  }
}
```

A clause does one of two things. It can give a value back to the code that asked, with `resume(value)` (`resume(value, newState)` also updates the handler's state). Or it can end the whole `handle` with its own value. An operation that returns `Never` (the type with no values, so the call never comes back), like `Fail.fail`, can only do the second. An optional `return(v) => ..` clause transforms the body's result.

`resume` usually is a clause's last step. It can also be the value of a `let`, and then the clause carries on: `resume` runs the rest of the handled code first and gives back what the `handle` ended with. That's how a handler wraps the work that comes after an operation, or does something once it's finished:

```shadow
effect Span {
  fn enter(name: Text): Unit
}

fn outline(): Text {
  handle Int.toText(steps()) with Span {
    enter(name) => {
      let rest = resume(());
      "${name}(${rest})"
    },
  }
}
```

If `steps` enters `"load"` and then `"save"` and ends with `42`, `outline()` is `"load(save(42))"`: each clause finishes after everything that ran after it, the innermost first. The code after `resume` runs where the `handle` is, so it may use effects from outside it, such as `Log`. A clause resumes at most once on any path (`S0332`), so the rest of the handled code never runs twice. A `?` in the handled code or in a clause ends the whole function, and then no clause that still waits in `resume` carries on.

A handler's state takes its type from its starting value. When that is an empty list, write the type: `with Users(seen: List<User> = [])`.

What a function performs is its caller's business. A helper may `catch` a failure of its own, and a function it is given can still fail past it:

```shadow
fn atLeastZero<e>(f: fn() -> Int / {e}): Int / {e} {
  let checked = catch(fn() => {
    let n = f();
    if n < 0 { Fail.fail("negative") } else { n }
  });
  match checked { Ok(n) => n, Err(_) => 0 }
}

fn onFire(): Int / {Fail<Text>} { Fail.fail("the disk is on fire") }

fn reading(): Result<Int, Text> { catch(fn() => atLeastZero(onFire)) }
```

`atLeastZero(fn() => 0 - 4)` is `0`, and `reading()` is `Err("the disk is on fire")`: `{e}` stands for effects that `atLeastZero` doesn't know, so they go to the handlers around its call and skip the ones inside. A helper that is there to handle what `f` performs names the effect in `f`'s type: `f: fn() -> Int / {Fail<Text>, e}`. A `catch` or `handle` that nothing can reach is an error (`S0334`).

The functions that a `Task` call runs at once handle their effects inside: a handler around the call would answer them in an order that depends on timing. For an effect of your own that is an error (`S0336`); with a handler of a built-in effect such as `Db` around the call, a function that performs it fails when it runs. A failure is the exception, since it ends the whole call: `catch(fn() => Task.all(fs))` works.

An effect has one type at a time: a function can't perform both `Fail<Int>` and `Fail<Text>` (`S0333`). Use one type for both, such as a variant with a constructor for each, or `catch` one before the other joins it.

A function that runs later handles its effects inside as well. The body of `Response.stream`, what a socket or a live view runs, the work of `Sub.task`, a job, and a route's handlers, guards and layers all run once the call that they are given to has ended, and with it any `catch` or `handle` around it. So `catch(fn() => Response.stream(200, "text/csv", writeRows))` is an error (`S0337`), and `Response.stream(200, "text/csv", fn() => match catch(writeRows) { .. })` works.

A handler can also **wrap** a built-in effect that can be undone, such as `Db`. Its clauses see each operation first, and inside a clause the same operation goes on outwards, in the end to the environment. Operations it has no clause for pass straight through. Here reads are counted on their way to the database:

```shadow
fn countingReads<a, e>(f: fn() -> a / {Db, e}): a / {Db, Log, e} {
  handle f() with Db(n = 0) {
    get(k) => resume(Db.get(k), n + 1),
    return(v) => { Log.info("reads: ${n}"); v },
  }
}
```

Wrapping never changes what code may do. The `handle` still performs `Db`, even when a clause answers without asking the database, so the environment must still grant it and the effect delta still shows it. `Net` and `Declassify` can't be undone, so they can't be wrapped (`S0330`): code that was approved to send a request really sends it. Only operations whose types are fixed can have clauses, such as `Db.get`, `Db.put`, `Db.delete` and `Db.keys`. The types of the `Table.*` operations depend on the table, so they all arrive at two clauses of `Db`, `read(table, plan)` and `write(changes)`. The keys, rows and query plans in them come sealed: such a handler can count them, hold them back and pass them on to the same table with `Db.read` and `Db.write`, but it can't look inside or make one. A handler that wraps also sees what a function it is given performs, whether or not that function's type names the effect.

A handler sees what runs while it is there. A function that runs later would go past it, to the environment, so a handler can't be around a call that is given one which performs what it answers (`S0337`). Put it inside, as in `Response.stream(200, "text/csv", fn() => forCustomer(id, writeRows))`. The same goes for a layer that wraps the requests it passes on: a promote refuses a route behind it whose streamed body, socket or live view performs such an operation. Jobs and workflows run on their own, and a handler around the call that starts one is not meant for it.

[`16-effects.shd`](../examples/tutorial/16-effects.shd) goes further, from basic to advanced: swapping a table-backed handler for a fake in tests (dependency injection), fakes that record the emails they would have sent, handlers that stop early, a cache stacked on top of another handler, generic effects, and picking a handler from the server's settings.

### Email, payments and other services: effects from libraries

Shadowlang has no built-in `Email` or `Payments`. A service like that is an effect anyone can declare, plus a handler per provider. The effect is what the rest of your code sees, so changing provider, or using a fake in tests, touches one function:

```shadow
effect Email {
  fn send(to: Text, subject: Text, text: Text): Unit
}

fn users.welcome(to: Text): Unit / {Email} {
  Email.send(to, "Welcome", "Glad you're here.")
}

origin Resend = "https://api.resend.com"

type ResendMail = { from: Text, to: Text, subject: Text, text: Text }

// One provider: Resend's API, with the key sealed to the environment.
fn email.viaResend<a, e>(f: fn() -> a / {Email, e}): a / {Net<Resend>, Secrets, e} {
  handle f() with Email {
    send(to, subject, text) => {
      let mail = ResendMail { from: "hello@example.com", to, subject, text };
      let req = Request.post("/emails") |> Request.withJson(mail) |> Request.withAuth(Auth.bearer(Secrets.get("resendKey")));
      // `send` can't say that a mail failed. Give it a `Result` where somebody should know.
      let _ = Http.send(Resend, req);
      resume(())
    },
  }
}
```

`Http.send(origin, request)` sends a request the program built and gives back `Ok(response)`, or `Err` with an `HttpFailure` when no answer came (`TimedOut`, `Unreachable`, `TooLarge` and so on); a 404 or 500 is still a response. `Request.withAuth(Auth.bearer(secret))` adds a key, and the server puts it on the wire only if the secret is for that origin, so the code never reads it (`Auth.basic`, `Auth.header` and `Auth.query` cover other APIs). `Http.send` performs `Net<origin>`, which can't be undone, so the environment has to grant it, promoting code that newly reaches it needs a person's approval where changes need them, a transaction refuses it, and in a workflow it carries an `Idempotency-Key`. A route that sends a welcome mail is `email.viaResend(fn() => users.welcome(to))`; a test handles `Email` with a fake that records what it would have sent instead. In tests, `Http.send` itself sends nothing and answers, as JSON, the request it would have sent.

Libraries like this, with an effect and providers for the usual services, are meant to be published like any other (section 18).

### Effects narrowed to one table or one website

A table operation performs `Db<todos>`, not just `Db`, and you can declare that in the signature. A function that talks to another service names it with an **origin**:

```shadow
origin Stripe = "https://api.stripe.com"

fn balance(): Result<Response, HttpFailure> / {Http<Stripe>} { Http.read(Stripe, Request.get("/v1/balance")) }
```

`Http.read` only reaches that origin. It refuses a path like `//evil.example` or `@evil.example`. An environment can grant `Http<https://api.stripe.com>` or `Db<todos>` instead of all of `Http` or `Db`, and `Objects<uploads/>` (every key under a prefix) instead of all of `Objects`. Changing the origin's URL changes the effect of every function that uses it, so the change shows up at the next promote.

`Http.forward(origin, req)` passes a request on as it came, and gives back the other server's answer with its pages and their scripts. To a browser they are your app's own, so forward only to a server that you trust as you trust your own.

**Tables passed to a function.** A function can take a table: `Table<Text, r>`, for any row type `r`. Without more, its signature says `Db`, since it could be any table. To let each caller perform only what its own table needs, give the table's effect a name:

```shadow
fn newest<r, e>(t: Table<Text, r, {e}>, n: Int): List<r> / {e} {
  std.List.take(List.reverse(Table.rows(t)), n)
}

fn recent(): List<Todo> / {Db<todos>} { newest(todos, 10) }
```

`Table<k, r>` is short for `Table<k, r, {Db}>`.

**Addresses known only as the program runs.** A webhook your users register, or a link to preview, has no origin you could declare. `Origin.parse(url)` makes one as the program runs, and a call on it performs `Net<public>` (or `Http<public>` for a read): it may reach any address on the public internet, and nothing else. The server resolves the name itself, refuses loopback, private and link-local addresses (the cloud's metadata service among them) and ports other than 80 and 443, and connects only to the address it checked. A bare `Http` or `Net` grant reaches public addresses in the same way; only a grant that names an origin reaches a private one, such as a database on your internal network. It does so for code that says it: a function that calls the origin by its name (`Net<Db>`), or one that says a bare `Net`, as a driver does that connects to whatever origin it is given. An address made as the program runs never gets there, whatever the environment grants to other code. So an environment that needs approvals (section 15) asks a person before it gets one, also beside `Http<public>`. Since it is an effect, the escape hatch shows up like any other: in signatures, in `shadow find '!Net'` and in the review before a promote.

```shadow
fn hooks.deliver(url: Text, body: Text): Result<Response, HttpFailure> / {Net<public>} {
  match Origin.parse(url) {
    Ok(o) => Http.send(o, Request.post("/") |> Request.withBody(body)),
    Err(why) => Err(Unreachable(why)),
  }
}
```

### Streaming: answers that arrive in parts

`Http.read` and `Http.send` read a whole answer, up to 1 MiB. Large downloads and the token-by-token answers of a language model come in parts, so `Http.readStream` and `Http.sendStream` read them as they arrive, with no size limit. There is no stream value to hold on to. You pass two functions instead. `start` gets the status and headers and gives back the first state. `step` gets the state and each part (`Bytes`) as it arrives. Each one returns `Continue(state)` to read on or `Stop(state)` to close the connection early. The call gives back the last state, or an `HttpFailure`: `TimedOut` when no part comes for 30 seconds, or for as long as `Request.withTimeout(req, ms)` says.

On the serving side, `Response.stream(status, type, body)` sends the status and headers at once and then runs `body`. Each `Stream.write(text)`, `Stream.writeBytes(bytes)` or `Stream.event(name, data)` goes to the client as soon as it is made. `Stream.event` writes a server-sent event, so give the answer the type `text/event-stream`. `EventDecoder.feed` turns the parts of someone else's event stream back into events, and keeps half an event until the rest arrives. Put the two together and you can pass a model's answer on to the browser as it is written:

```shadow
origin chat.Llm = "https://api.llm.example"
type chat.Seen = { decoder: EventDecoder, words: Int }

fn chat.answer(req: Request): Response / {Net<chat.Llm>} {
  Response.stream(200, "text/event-stream", fn() => {
    let ask = Request.post("/v1/chat") |> Request.withBody(Request.body(req));
    let _ = Http.sendStream(chat.Llm, ask,
      fn(res: Response) => if Response.isOk(res) { Continue(chat.Seen { decoder: EventDecoder.new(), words: 0 }) } else { Stop(chat.Seen { decoder: EventDecoder.new(), words: 0 }) },
      fn(seen: chat.Seen, part: Bytes) => {
        let got = EventDecoder.feed(seen.decoder, part);
        let _ = List.map(got.events, fn(e: ServerEvent) => Stream.event("token", e.data));
        Continue(chat.Seen { decoder: got.decoder, words: seen.words + List.length(got.events) })
      });
    Stream.event("done", "")
  })
}
```

`Stream` is an effect that only `Response.stream` handles, so a function that writes says so in its signature (`/ {Stream}`) and can only be called from inside a streamed body. While a body waits on the network, no thread waits with it, and `Task.timeout` and `Task.race` work inside it as anywhere else. When the client goes away, the body's next write fails and the body stops there. When the body fails, the answer breaks off: the browser says that the download failed, and `fetch` gives an error, instead of half an export that looks like all of it. `Router.handle` in a test runs the body and collects its parts into the answer's body. A stream can't run inside a workflow, since a step that runs again after a crash can't read the same stream twice.

### Streaming: requests that arrive in parts

A request's body is read into memory before your code runs. A route can read it as it arrives instead, so an import can be larger than memory. `Request.readStream(req, start, step)` works as `Http.readStream` does: `step` gets the state and each part, and returns `Continue(state)` or `Stop(state)`. Parts are cut anywhere, also in the middle of a line or a character, so keep what is left over in the state:

```shadow
type stock.Import = { rows: Int, rest: Bytes }

fn stock.row(line: Text): Unit / {Log} { Log.info(line) }

// Handles each whole line in `bytes`, and keeps what comes after the last one.
fn stock.lines(s: stock.Import, bytes: Bytes): stock.Import / {Log} {
  match Bytes.find(bytes, Bytes.fromText("\n"), 0) {
    None => stock.Import { ..s, rest: bytes },
    Some(end) => {
      stock.row(Option.withDefault(Bytes.toText(Bytes.slice(bytes, 0, end)), ""));
      stock.lines(stock.Import { ..s, rows: s.rows + 1 }, Bytes.slice(bytes, end + 1, Bytes.size(bytes)))
    },
  }
}

fn stock.import(req: Request): Result<Text, HttpError> / {Log, Receive} {
  let start = stock.Import { rows: 0, rest: Bytes.fromText("") };
  let done = Request.readStream(req, start, fn(s: stock.Import, part: Bytes) => Continue(stock.lines(s, Bytes.concat(s.rest, part))))?;
  Ok("${done.rows} rows")
}

fn stock.router(): Router {
  Router.limit(Router.routes([Route.post("/import", stock.import)]), Limits { body: 1024 * 1024 * 1024 })
}

test stock.importsEachLine {
  Response.body(Router.handle(stock.router(), Request.new("POST", "/import", "pen,3\nink,5\n"))) == "2 rows"
}
```

`Request.readForm(req, start, step)` does the same for a multipart form. Its parts are `FormField(name, value)`, and for each file `FileStart(field, filename, contentType)`, its contents as `FilePart(bytes)`s, then `FileEnd`. `Files.receive(req)` saves the files of a form for you (see Uploads). Either way the text fields of a form may have 10 MiB together, however large its files are.

All three perform `Receive`. No environment has to grant it, and only a route has a body to read. A route that performs it:

- Reads its body itself, once, so `Request.body`, `Request.json` and the rest fail in it. Checks that only need the headers, such as a sign-in guard, run before any of the body is read.
- Takes a body up to its `Router.limit`, which may be up to 1 TiB. A request that says it is longer gets `413` before any code runs. One that turns out longer ends the read with an `HttpError`: `413`, or `408` when nothing comes for 30 seconds, or `400` when the client goes away.
- Isn't timed while it waits for the client, unless a `Layer.timeout` is around it, and gets 20 more steps for each byte it reads.

What `step` did before an error stays done. If half an import is no use, give its rows an import id and use only those of an import that ended. `Response.stream` can read the request while it answers. In a test, `Router.handle` gives even a short body in two parts, so code that loses what a part cuts in half fails there.

### Labels: personal and secret data

A record field, parameter or result can carry a label: `@Personal` for data about a person, `@Secret` for keys and passwords. So can what a function type or an operation of your own effect takes and gives back. Unlabelled data is Public.

```shadow
type Member = { id: Text, email: Text @Personal, apiKey: Text @Secret }

fn contact(m: Member): Text @Personal { m.email }
```

The checker follows labelled data and enforces a few rules:

- **Logs and event topics take only Public data** (`S0340`). `Log.info(m.email)` is an error, and so is publishing it with `Events.publish`, since every follower of a topic gets its events. So is `Log.info(Json.encode(m))`, because turning a whole value into text or JSON carries the labels of every field inside it. Where the type has an `impl Encode` of its own, what that gives out counts instead. The rule also holds through a function that logs or publishes its parameter, and through a callback.
- **Secrets stay on the server** (`S0346`). What a route answers, and what a request to another server carries, may be personal but not secret. A handler that returns a `Member` answers with all of it, so no route can have one. Return a type without the key, or say once what a `Member` looks like from outside:

  ```shadow
  impl Encode<Member> { fn encode(m: Member): Json { Json.object(["id", "email"], [Json.from(m.id), Json.from(m.email)]) } }
  ```

  The same goes for a streamed answer, a socket, a live view and a guard's refusal. Promote checks it again, for a handler that only the environment names (`--route`) and for an impl that has changed since. A key that another server asks for is best kept as an environment secret: `Request.withAuth` sends it without your code reading it.
- **What is stored keeps its label** (`S0347`). A row that is read back has the labels of its type's fields, and no others. So labelled data goes into a table only in a field with that label. `Table.put(notes, id, Note { by: m.email })` is an error until `Note` says `by: Text @Personal`. The same goes for what a table's migrations give back and for what `Workflows.signal` sends. A job runs later, maybe as newer code, so its parameter needs the label, as in `fn remind(email: Text @Personal)`. A key, a text in `Db.put`, an object, a file and an asset have no place for a label: they may hold personal data, but no secrets. Seal it to keep it there: `asPublic(Seal.seal("keys", Secret.wrap(m.apiKey)), "only this server can open it")`.
- **Results say what they carry** (`S0341`). A function may pass on what its parameters carry, but if it reads a labelled field and returns it, the result's label must say so, as `contact` does. The error's help shows you the label to add.
- **A labelled parameter limits what it accepts** (`S0342`). `fn mail(to: Text @Personal)` refuses `@Secret` data.
- **A function that comes as a value says what it takes** (`S0345`). Of a parameter such as `send`, the checker knows only the type, and it may log what it is given. So it takes labelled data only if its type has the label, and then nobody can pass a function there that logs it. The same goes for the operations of your own effects, which any handler may answer. Those of the environment that a handler may answer, such as `Db.get` and `RateLimit.take`, may be given personal data, but no secrets. A function type that performs nothing, such as `fn(Text) -> Int`, needs no label: all it can do is give the data back.

  ```shadow
  fn remind<e>(m: Member, send: fn(Text @Personal) -> Unit / {e}): Unit / {e} { send(m.email) }

  effect Mail { fn mail(to: Text @Personal, body: Text): Unit }
  ```
- **A router has no label**, whatever its routes answer. A layer around them sees the answers, so what `next` gives back counts as personal data there: log its status, not its body. What a guard lets through must be Public, or a record with the label on its field.
- **Questions about personal data are Public.** Lengths and yes/no tests such as `Text.contains(m.email, "@work.example")` or `a == b` don't carry the `@Personal` label, so you can count, compare and branch freely.
- **What a secret decides is secret** (`S0348`). Asked often enough, yes and no give a whole key away. So `m.apiKey == given` is secret itself, and so is what an `if`, a `match` or a `?` makes of it. While a secret decides, code may compute, but it can't log, touch a table or send a request. Nor can it decide whether a transaction or a job answers `Err`, since that takes writes back or has the job run again. Whoever gives a key may know whether it is right, so say that where you check it:

  ```shadow
  fn enter(m: Member, given: Text): Unit / {Log, Declassify} {
    if asPublic(m.apiKey == given, "whoever signs in learns whether the key is right") { Log.info("${m.id} is in") } else { () }
  }
  ```

  Which rows a query finds is decided too. So no query looks for rows by a `@Secret` field, or sorts by one. To find a member by a key, keep the key's hash in a field without the label, and look for that.

  The same goes for what an operation is asked to do. A secret can't choose the table that is read or written, the row that `Table.delete` deletes, the run that `Workflows.signal` goes to, or when a job runs. `Table.swap` changes a row only if all of it is as expected, so it isn't for rows with a `@Secret` field. `Table.update` sees the row that is there, and can go by another field, such as a version number.

  `Secrets.matches(Secrets.get("webhook"), given)` needs no `asPublic`: nothing there has a label, and code can't take a `Secret` apart. Wrapping labelled data in a `Secret` doesn't take its label off, and neither does sealing it. How long code takes, and whether it fails on its own, as in a division by zero, is not checked.

Printing a value with a derived `Show` masks labelled fields: `Member { apiKey: <masked>, email: <masked>, id: "m1" }`. When labelled data really may go somewhere, say why in the code with `asPublic(value, "reason")`, as in `asPublic(Response.json(201, m), "a new key, shown once to its owner")`. It performs the irreversible `Declassify` effect, so it appears in the effect delta, and in approvals. The reason is recorded, never the value.

The review of a change says where labelled data goes: which fields a route answers with, which it sends to which server, and what the code calls public and why (section 15, *What a change does with your data*). It also says which data has lost its label.

Code without labels keeps exactly the hashes it had before labels existed.

### Attributes: facts about a field

An **attribute** stands before a field and says something about it, for a library to read. With `shadowlang/form`, a field's name and rules are written once, in the type, and every form and list that shows the field has them:

```text
type Item = {
  #[form.longest(80)] name: Text,
  #[form.label("In stock"), form.atLeast(0)] count: Int,
}

fn itemForm(x: Item): form.Form<Item> { form.over(x) |> form.ask(.name) |> form.ask(.count) }
```

What is between `#[` and `]` is a value, or several with commas, so `form.label` is an ordinary function and the checker looks at its argument. An attribute does nothing by itself: it counts only where a function asks for it.

To define one, say that the values of a type can be attributes, with `impl FieldAttribute`. To read them, ask the field:

```shadow
type Measure = { name: Text }
impl FieldAttribute<Measure> {}
fn unit(name: Text): Measure { Measure { name } }

type Parcel = { #[unit("kg")] weight: Int, #[unit("cm")] height: Int, count: Int }

fn withUnit<r: Attributes>(x: r, at: Field<r, Int>): Text {
  let units: List<Measure> = Field.attributes(at);
  Text.join(List.concat([Int.toText(Field.get(at, x))], List.map(units, fn(u) => u.name)), " ")
}

test withUnitAsksTheField { withUnit(Parcel { weight: 3, height: 20, count: 1 }, .weight) == "3 kg" }
```

`Field.attributes` gives those of the type that you ask for, here `Measure`, in the order they are written, and an empty list if there are none. The bound `r: Attributes` says that a function reads them, and every record type has it. An attribute with a type parameter has to fit the field: `form.atLeast(0)` is a `Rule<Int>`, so before a `Text` it is an error.

A library's attributes are not part of the type's hash. They are kept beside it as `Attributes.Item`, which is what a review shows when one changes, along with the functions that read it. Stored rows and functions that only use the field stay as they are. `was` and `default` are the exceptions: they say how rows move to the type, and are part of it.

**A label or an attribute?** Ask whether it is still true after the value is copied somewhere else. An e-mail address is personal wherever it goes, so `@Personal` is a label, and the checker follows it. That a form calls it "E-mail" is about the field, so `#[form.label("E-mail")]` is an attribute, and only the code that asks for it knows. The error for a mix-up shows the right form.

### Object stores, sealing and signatures

**Objects.** A program that keeps files, blobs or its own data layout reaches an object store through the `Objects` effect: `Objects.get(key)` answers `Option<StoredObject>` (`{ body, etag }`), `Objects.putIfAbsent(key, body)` writes only a new key (`false` if it exists), `Objects.putIfMatch(key, body, etag)` writes only if the object still has that tag (`None` as the tag: only if there is no object) and answers the new tag or `None` when someone changed it meanwhile, `Objects.list(prefix, cursor)` answers an `ObjectPage` (`{ keys, next }`: at most 1000 keys in byte order after the cursor; pass `next` back for the rest), and `Objects.delete(key)` answers whether there was one. Bodies are text (base64 for bytes). The store is the one `shadow serve prod --objects <bucket or folder>` names (`s3://`, `r2://`, `gs://` or a path; or `SHADOW_OBJECTS`), the same backends as `--data`; tests get an empty store in memory. Keys are parts joined by `/` (none empty, `.` or `..`, no `\` or control characters, up to 1024 bytes). An environment can grant `Objects<uploads/>` instead of all of `Objects`: then every call's key (a listing's prefix) must start with `uploads/`, checked as the call runs, so code typed `/ {Objects}` is fine there. A compare-and-swap loop:

```shadow
fn bump(key: Text): Int / {Objects} {
  match Objects.get(key) {
    None => if Objects.putIfAbsent(key, "1") { 1 } else { bump(key) },
    Some(o) => {
      let n = Option.withDefault(Text.toInt(o.body), 0) + 1;
      match Objects.putIfMatch(key, Int.toText(n), Some(o.etag)) { Some(_) => n, None => bump(key) }
    },
  }
}
```

**Sealed secrets.** `Seal.seal(context, secret)` encrypts a `Secret<Text>` under the server's master key (AES-256-GCM, with `context` as additional data: say what the secret is for, such as `"backups\n" ++ name`), and `Seal.open(context, sealed)` gives it back as a `Secret<Text>`, or `Err` for another context, another key or damage. The master key is 32 bytes, base64, in `SHADOW_MASTER_KEY` (`SHADOW_HUB_MASTER_KEY` is the same setting under its older name), else in the file `shadow serve --master-key-file <path>` names (made on first use). Every machine of an app needs the same key. Tests use a fixed test key. That sealed text is how to keep a secret: a `Secret` itself can't be in a table's row, nor in what a job, a workflow or a signal carries, since those are written down as they are. A secret stays a `Secret`: `Secret.pick(s, name)` picks a field out of sealed JSON and the answer is secret too, `Secret.equals(s, text)` compares in constant time, and only `declassify` (the `Declassify` grant) lets the program see one. `Secret.map(s, f)` works inside a secret with your own pure function, so it performs `Declassify` too: the function sees the value, and a mapped first letter compared with `Secret.equals` would read the secret one letter at a time.

**Keys and signatures.** `Signing.newKey()` (effect `Random`) makes a hybrid key, Ed25519 and ML-DSA-65 together, kept as a `Secret<Text>` (PEM text), which `Seal.seal` can store. `Signing.publicKey(key)` answers `ed25519+mldsa65:<base64url>.<base64url>`, `Signing.sign(key, bytes)` a signature with both parts (`<ed25519>.<mldsa65>`, base64url), and `Signing.verify(publicKey, bytes, sig)` checks it, true only if both parts check. Ed25519-only keys made before (`ed25519:<base64url>`) still sign and verify. `Signing.sshsig(key, bytes, namespace)` signs as an SSHSIG with the key's Ed25519 half, since SSH signatures have no post-quantum form yet, which `Sshsig.verify(sig, bytes, namespace, publicKeyLine)` checks (answering the key id). The key never leaves its `Secret`. What is signed is usually canonical JSON: `Json.canonical(j)` is exactly what hashes and signatures are computed over, and `Json.without(j, field)` drops one field. `Hash.of(j)` is the content hash this build writes (`sh1_...`); check a stored hash with `Hash.matches(h, j)`, which uses the version `h` names, never by comparing it with `Hash.of`.

**The platform's checks.** The rules servers and the CLI use for trust and environment records are builtins too, pure: `Trust.verify(log, pinnedRoot)` replays a trust log (its entries `{entry, sigs}` in order) and answers a summary (`root`, `head`, `seq`, `humans`, `keys`, `hubKey`, ..) or why it is refused; `Trust.checkSig(log, pinnedRoot, payload, namespace, sig, now)` checks one signature (SSHSIG or passkey) by a key in that log and answers `{keyId, principal, human, present}`; `Records.verify(record, log, pinnedRoot, publishedKey)` checks an environment record's own signature (by its enrolled key, else by the published key, the object at `Records.keyPath(record)`); `Records.hash(record)` is what the next record's `prev` names.

---

## 18. Sharing code: the standard library and libraries

Code moves between codebases as **libraries**: a signed release of one codebase's names, pinned in another by hash. The standard library is one too, and `shadow init` pins it for you: `shadow ls` listed it in section 2 as `std`, and `shadow lib show std` says what it has.

### Using the standard library

A library's names are used in full, under its alias. This is from [`10-libraries.shd`](../examples/tutorial/10-libraries.shd):

```shadow
fn topWords(text: Text, n: Int): List<std.Pair<Text, Int>> {
  let counts = std.List.frequencies(std.Text.words(Text.lower(text)));
  let byCount = std.List.sortBy(std.Map.toList(counts), fn(p: std.Pair<Text, Int>) => 0 - p.second);
  std.List.take(byCount, n)
}
```

```sh
mkdir ../words && cd ../words
cp ../tutorial/10-libraries.shd words.shd
shadow init
shadow save
shadow run topWords "the cat and the hat" 1
```

```
[{ first: "the", second: 2 }]
```

The `std.` can be left out: `List.take`, `Map.insert`, `Pair<Text, Int>` and `Date.addMonths` mean std's when nothing else has that name. A name of your own always comes first, and if you define a type called `Date`, no `Date.` name is std's any more. `shadow view` shows the full names.

### Shorter names: `use`

Other libraries' names, and parts of std's, need a `use` line to be written short. A file can start with several:

```shadow
use std.List
use std.{Map, Text.words}

fn topWords(text: Text, n: Int): List<std.Pair<Text, Int>> {
  let counts = List.frequencies(words(Text.lower(text)));
  let byCount = List.sortBy(Map.toList(counts), fn(p: std.Pair<Text, Int>) => 0 - p.second);
  List.take(byCount, n)
}
```

- `use std.List` lets the file write `List.take` for `std.List.take`. It sits beside the builtin `List.map` and `List.fold`, so the two read as one `List`.
- `use std.{Map, Text.words}` imports several names at once, each under its last part: `Map.toList`, `words`.
- `use std.Text.slug as slugify` imports one name under a name you pick.
- Full names always work too, with or without imports.

Imports are only a way of writing. `shadow save` turns every name into the hash it stands for before anything is stored, so this `topWords` has exactly the same hash as the one above, and `shadow view` shows it with full names. A `use` line is never saved: it belongs to the file you are editing. In a workbench file, `use` lines go at the top, above the first `//@` marker, and apply to every definition in it.

A short name must mean one thing in its file. Importing a name that the file or the branch already uses is refused:

```shadow
use std.List.take

fn take(n: Int): Int { n }
```

```
error[S0912]: `use std.List.take` would make `take` mean two things
 --> short.shd:1:1
  |
1 | use std.List.take
  | ^^^^^^^^^^^^^ this file defines `take`
  |
help: import it under another name: `use std.List.take as listTake`
help: or write `std.List.take` in full where you use it
```

When a `use` line makes a name mean both a builtin and something of yours (say `use my.Text`, where `my.Text.chars` sits beside the builtin `Text.chars`), the call is refused (S0913) and the help offers both full names; the builtin's is `builtin.Text.chars`. std itself never repeats a builtin's name, so importing part of std makes nothing ambiguous.

Everything the language names can be written that way: `builtin.Result`, `builtin.Fail`, `builtin.Some`. Without it, a name is yours if you have defined it. Where only a trait or an effect can stand, a type of yours doesn't count: with a `type Order` of your own, `impl Order<Order>` still says how to order it. Code you already saved is never affected by any of this: it holds hashes, not names. So if you add a `Result` of your own, `shadow view` shows `builtin.Result` in the functions that used the language's, and what it shows can be saved again as it is.

Some names can't be given to anything else, as code would then read as something it isn't (S0206): a trait's methods, an effect's operations and a type's constructors (`Show.show`, `Shape.Circle`), `resume`, the types that always mean the language's, such as `Text` and `List`, and the effects an environment grants, such as `Db`. That goes for edits, renames and merges alike.

An import nothing in the file uses gets an `unused_import` warning. Writing a library's name short without the import gets an error whose help has the full name and the `use` line that would bring it in. In the editor, hover, go to definition and completion all follow the file's `use` lines.

`shadow lib show std` lists every name with its type. What's in it:

| Part | Names |
| --- | --- |
| `std.Pair` | `Pair { first, second }`, `Pair.of`, `Pair.swap` |
| `std.Int` | `min`, `max`, `clamp`, `abs`, `sign`, `pow` |
| `std.Option` | `isNone`, `toList`, `orElse`, `filter`, `okOr` |
| `std.Result` | `isOk`, `map`, `mapErr`, `andThen`, `withDefault`, `toOption`, `collect` (the first `Err` wins), `ensure(ok, err)` (stop with `err` unless `ok`) |
| `std.List` | `take`, `drop`, `first`, `last`, `find`, `findIndex`, `any`, `all`, `count`, `flatMap`, `flatten`, `filterMap`, `partition`, `zip`, `indexed`, `chunk`, `repeat`, `sortBy`, `groupBy`, `frequencies` |
| `std.Text` | `isBlank`, `repeat`, `replace`, `padStart`, `padEnd`, `words`, `lines`, `endsWith`, `truncate`, `slug`, `indexOf`, `containsIgnoreCase`, `isDigits`, `isLetters`, `isOnly` |
| `std.Map` | an opaque sorted map: `empty`, `insert`, `get`, `remove`, `has`, `size`, `isEmpty`, `keys`, `values`, `toList`, `fromList`, `update`, `map`, `filter`, `merge` |
| `std.Set` | an opaque sorted set: `empty`, `insert`, `remove`, `has`, `size`, `isEmpty`, `toList`, `fromList`, `union`, `intersect`, `difference` |
| `std.Dec` | exact decimal numbers for money: `of(999, 2)` is 9.99, `parse`, `add`, `sub`, `mul`, `div(a, b, places)`, `round`, `fixed(d, 2)` ("9.90"), `shortest` (3.50 as 3.5), `toUnits` (cents), `fromJson`, `toJson` |
| `std.Time`, `std.Duration`, `std.Date` | instants and durations (`Time.iso`, `Time.parseIso`, `Time.add`, `Duration.minutes(5)`), calendar dates (`Date.of`, `Date.addMonths`, `Date.weekday`), and time zones (`Zone`, `Time.inZone`, `Time.fromLocal`) |
| `std.Url` | `encode`, `decode`, `query(pairs)`, `parseQuery`, `parse` into parts, `isLocalPath` (the check before a redirect) |
| `std.Validate` | `required`, `minLength`, `maxLength`, `email`, `range`, `oneOf`, `problem`, `all` (collects every problem), `messages` |
| `std.Bytes` | `base64url`, `fromBase64url`, `fromHex`, `startsWith`, `byteAt` |
| `std.Password` | `hash(password, Random.bytes(16))` makes the text to store, `verify(password, stored)` checks it |
| `std.Crypto` | hashes, HMAC and signature checks (`shadow lib show std` lists them) |

Every function in it is pure. Functions that take a callback (`std.List.find`) have the callback's effects and no others. `std.Map` is opaque: only its own functions see inside, whatever you name yours.

There is no floating-point number. Prices, ratings and anything else written with a point are `std.Dec`, which is exact, so `0.1 + 0.2` is `0.3`:

```shadow
fn receipt(prices: List<Text>): Text {
  let total = std.Dec.sum(std.List.filterMap(prices, std.Dec.parse));
  "Total: ${std.Dec.fixed(total, 2)} (${std.Dec.toUnits(total, 2)} cents)"
}
```

A `Dec` keeps the zeros at its end, so a price of 3.50 is written `3.50`, in text and in JSON. They make no difference to its value, so `==` and `<` ignore them.

Times work the same way: `std.Time.fromMs(Clock.now())` is the instant now (std itself never reads the clock), `std.Time.iso` writes it as `2026-12-20T15:03:19.000Z`, and `std.Time.add(t, std.Duration.days(30))` is a month of days later. A named time zone such as `Europe/Oslo` comes from the `shadowlang/tzdata` library, which ships the IANA time zone data as `std.Zone` values.

A library's variants can be used by their bare names (`HalfEven`, `Monday`). If your own code has a constructor with the same name, yours wins, so a new std never breaks it; write the library's in full (`std.Dec.Rounding.Down`) to pick that one.

Many std functions, such as `std.List.take`, `std.List.find` and `std.Text.replace` (all of `std.Int` but `pow`, most of `std.List` and `std.Text`, and finding, adding and removing in `std.Map` and `std.Set`), also run as native code, called *jets*. The runtime finds a jet by the definition's hash, so your own function named `List.take` is never mistaken for one, and a jet gives exactly the values, errors and effects the definition would, calling its callbacks in the same order. You don't have to do anything to use them.

Library names are read-only. Defining `std.List.take` yourself is refused:

```shadow
fn std.List.take(n: Int): Int { n }
```

```
error[S0901]: `std.List.take` belongs to the library `std` (shadowlang/std 0.7.0), which this codebase cannot edit
 --> mine.shd:1:1
  |
1 | fn std.List.take(n: Int): Int { n }
  | ^ inside a library
  |
  = note: library code changes only by upgrading the library, so every codebase that pins a release runs exactly what was published
help: define your own version under another name, such as `my.List.take`
```

The standard library is built from the toolchain's source on your machine, so it is the same release, with the same hash, everywhere that runs the same toolchain. (`shadow init --no-std` skips it, and `shadow lib add std` adds it later.)

### Publishing a library

Any branch can be published: `shadow lib publish` takes `main`, or another one with `--on`. Its exports are the names written `pub`; everything else is private: the library's own code can use it, but others can't. Marking a name `pub` never changes its hash, and an export can't mention a private type in its signature (S0914). A library can keep tables of its own ("Libraries that keep data" below). All of its code has to be up to date: what an edit left on an older version, as a to-do, has to be changed before you publish.

Libraries live in a **registry**. The Hub has one for each organization, which only its members can read, and a public one for everybody. This section uses your own.

A library is a project like any other:

```sh
mkdir ../greetings && cd ../greetings
```

Put this in `greetings.shd`:

```shadow
pub fn hello(name: Text): Text { "Hello, " ++ tidy(name) ++ "!" }

fn tidy(name: Text): Text { std.Text.truncate(Text.trim(name), 40) }

pub fn welcome(_name: Text): Unit / {Log} { Log.info("welcomed someone") }

test helloTidies { hello("  Ada ") == "Hello, Ada!" }
```

Say which registry this folder uses, and publish:

```sh
shadow init
shadow save
shadow hub registry you
shadow lib publish you/greetings 1.0.0
```

```
shadow lib now uses https://shadowlang-hub.fly.dev/r/you (private to you)
published you/greetings 1.0.0 (release #f65d6b94ef) to https://shadowlang-hub.fly.dev/r/you, signed by SHA256:GNDke0DT...
  2 exports, performs {Log}
  no README: a README.md says what the library is for and how to start, on the registry and in `shadow doc` (`shadow save README.md`)
```

A library's front page is its `README.md`. Save one with `shadow save README.md` (and longer guides with `shadow save docs/<slug>.md`, linked from it as `[the guide](slug.md)`), and run `shadow lib name you/greetings` once so its docs can write your names the way your users will (`greetings.hello("Ada")`). The README ships in the release: its first paragraph is the summary `shadow lib search` shows, and `shadow doc greetings` or its page in the [registry](https://shadowlang-hub.fly.dev/registry) shows the rest. `--notes changes.md` adds release notes.

The release is signed with your workspace key (`--key ~/.ssh/id_ed25519_sk` signs with a security key instead). The first key to publish a name owns it in that registry; nobody else can publish versions of it. A version, once published, never changes.

`shadow hub registry public` has a folder use the public registry, and `shadow hub registry acme` that of another organization. A library is looked up in its owner's registry first (`acme/auth` in acme's, if you can read it), then in the public one. Names of organizations are unique on the Hub, so nobody else can slip in an `acme/auth` of their own. A library in the public registry can't depend on one from a private registry (S0916).

### Adding a library

In the project that wants to use it, name the registry as well:

```sh
cd ../words
shadow hub registry you
shadow lib add you/greetings
```

```
error[S0904]: you/greetings 1.0.0 performs effects this codebase has not allowed it: `Log`
  = note: its exported code performs {Log}
  = note: libraries are pure unless allowed; environments must still grant whatever they do
help: if that is what you expect from it, allow it: `--allow "Log"`
```

A library may do only what you allow. Its **footprint** is every effect its exported code performs, narrowed where the code narrows it (`Http<https://api.example.com>`, never just `Http` when it only talks to one site). If `Log` is what you expect from it, allow it:

```sh
shadow lib add you/greetings --allow Log
```

```
added greetings: you/greetings 1.0.0 (#f65d6b94ef), signed by SHA256:GNDke0DT... (software key)
  2 names under greetings.*, every definition re-checked here; performs {Log}
```

"Re-checked here" means what it says. Installing doesn't trust what the registry says about types, effects or labels. Every definition is saved again on your machine, from the text that a reader sees, and must come out with the same hash, so a release can't hide an effect behind a false signature. Then use it like any other name. Add this to `words.shd`, and save:

```shadow
fn greetAll(names: List<Text>): List<Text> { List.map(names, greetings.hello) }
```

```sh
shadow save
shadow run greetAll '["Ada", "Grace"]'       # ["Hello, Ada!", "Hello, Grace!"]
```

Each pin remembers the registry it came from, and upgrades go back there. `shadow lib ls` lists what's pinned, `shadow lib test greetings` runs the library's own tests, and `shadow lib verify` checks every pin again from its hash up. `shadow ls` shows each library as one row.

### Libraries that keep data

Some libraries need tables: accounts have users and sessions. The library declares them like any others, and its functions use them. Give the branch the library's name first, since its tables carry it:

```
shadow lib name you/guestbook
```

```shadow
pub type Visitor = { name: Text }
pub table visitors: Table<Text, Visitor>
table counts: Table<Text, Int>

pub fn sign(name: Text): Unit / {Db<visitors>, Db<counts>} {
  Table.put(visitors, name, Visitor { name });
  Table.put(counts, "all", Table.count(visitors))
}
pub fn total(): Int / {Db<counts>} { Option.withDefault(Table.get(counts, "all"), 0) }
test signs { sign("Ada"); total() == 1 }
```

An app that adds it declares nothing. It calls the functions, and reads the tables that are `pub`:

```shadow
fn signBook(name: Text): Unit / {Db<guestbook.*>} { guestbook.sign(name) }
fn known(name: Text): Bool / {Db<guestbook.visitors>} { Option.isSome(Table.get(guestbook.visitors, name)) }
```

The tables live in the app's own database, as `you_guestbook_visitors` and `you_guestbook_counts`. `Db<guestbook.*>` stands for all of them, private ones included. A library needs no `--allow` for its own tables, since it can reach no others, but the environment must grant them under the library's full name: `--grant "Db<you/guestbook.*>"`, or one at a time with `Db<you/guestbook.visitors>`.

An app has one of each of these tables, so all libraries in it that use you/guestbook must agree on them (S0915). To work on the app's own tables, a library takes them as arguments (`Table<k, r, {e}>`, section 17).

**When the library changes its rows**, it brings the migration. To publish a `Visitor` with another field, save the new type, name the old one (`shadow rename '#<hash>' VisitorV1`), and give the table the way there and back:

```shadow
pub type Visitor = { name: Text, from: Text }
fn visitorFromV1(v: VisitorV1): Visitor { Visitor { name: v.name, from: "" } }
fn visitorToV1(v: Visitor): VisitorV1 { VisitorV1 { name: v.name } }

pub table visitors: Table<Text, Visitor> { from VisitorV1 up visitorFromV1 down visitorToV1 }
```

An app that upgrades gets new tables and migrations with the release, and its rows move at the next `promote`, like those of its own tables. New `Option` fields, other labels, and what `#[was(..)]` and `#[default(..)]` say need no migration, as in an app. A release that would leave rows behind can't be published (S0918).

### Upgrading

You are the publisher again:

```sh
cd ../greetings
```

Change `hello` in `greetings.shd` to take a greeting, and its test with it:

```shadow
pub fn hello(name: Text, greeting: Text): Text { greeting ++ ", " ++ tidy(name) ++ "!" }

test helloTidies { hello("  Ada ", "Hello") == "Hello, Ada!" }
```

Then try to call that a minor release:

```sh
shadow save
shadow lib publish you/greetings 1.1.0
```

```
error[S0905]: you/greetings 1.1.0 is a minor step from 1.0.0, but this release changes the type of `hello`, which needs a major step
help: publish it as 2.0.0
```

The version number is checked against the change: removing or retyping an export is major, adding one is minor, new code behind the same types is a patch. Publish it as 2.0.0, and go back to the app. There you see what an upgrade would do before doing it:

```sh
shadow lib publish you/greetings 2.0.0
cd ../words
shadow lib diff greetings
```

```
greetings: you/greetings 1.0.0 -> 2.0.0, signed by SHA256:GNDke0DT... (software key)
  ! hello  (type changed: callers are re-checked)
  this is a major change
```

`shadow lib upgrade greetings` is one patch, like any other change (section 7): the pin moves, your code moves to the new definitions, and code that no longer checks stays on the old version as a to-do:

```sh
shadow lib upgrade greetings
```

```
✓ main is now plush-beaver df0873
  ~ greetings (1 name)
  ! greetAll still uses the old version: mismatched types, expected `fn(Text) -> _`, found `fn(Text, Text) -> Text`
```

When two branches each moved the same library, a merge holds it as one conflict, under its alias. The branch has one of the two releases, whole, and nothing is promoted until `shadow lib upgrade` or `shadow lib remove` settles which one stays.

An upgrade is refused if the new release brings an effect you haven't allowed (`--allow` it on the upgrade), if it doesn't descend from the release you pinned (each release names the one before it, so a registry can't hand you an older or unrelated one as "newer"), or if it is signed by a different key without the old key's handoff (`shadow lib publish --handoff-key <old key>`). A release that was made with a newer `shadow` than yours is refused too (S0612), and the help names the newest one that yours can take.

A release can also wait for a person: `shadow lib propose you/greetings 2.1.0` makes it without signing it and prints a page that shows what it changes, and someone who publishes for `you` approves it there with a passkey. Until then nobody can install it. An agent's project token is enough to propose. If a key signed the earlier releases, `shadow lib handover you/greetings` gives the library to your passkeys first, once, on the machine that has the key.

A library's variant constructors are used bare (`Success`) or under its alias (`ui.Success`), in code and in patterns, the second when a type of yours has a constructor with the same name.

When a library's API uses another library's types, as `shadowlang/ui` takes `css.Color` values, adding it pins that library too, because you need it to make those values:

```
shadow lib add shadowlang/ui
```

```
added ui: shadowlang/ui 0.1.0 (#2f126865ee), signed by SHA256:+1Lwvb30... (software key)
  168 names under ui.*, every definition re-checked here; performs {}
also pinned css: shadowlang/css 0.1.0 (#96ebfe2a76), because ui's API uses `css.Color`
```

Libraries that share a type must agree on it. They're compared by type hash, not version number, so a newer css next to ui is fine as long as the types ui uses haven't changed, nor the `Eq`, `Order` and `Hash` it uses for them. If they have, the add, upgrade, remove or merge that would break it is refused with S0915. The help then names the releases that fit. Often neither library can go first, and both move in one patch:

```
shadow lib upgrade css ui
```

`ui@0.2.0` takes that release instead of the latest one, here and in `shadow lib add`. A dependency that never shows in a library's API stays private to it, and can be any version.

Every library that another one brings along, shown or private, must be the release that its registry has under that name and version, signed by the name's owner. Otherwise the add or upgrade is refused with S0902, and the Hub doesn't take the release at all.

The project keeps a few **blessed libraries** under `shadowlang/*`, such as `shadowlang/db` (typed queries over tables), `shadowlang/css` (styles as values with hashed class names) and `shadowlang/ui` (Shadow Hub's design system); [`libs/`](../libs/README.md) lists them all. If you have set no registry, `shadow lib add shadowlang/db` finds them in the public one. If you have, name that one with `--registry https://shadowlang-hub.fly.dev/r/public`. They are written and released in public projects on the Hub, and `shadow doc db` reads the docs of one you have added.

### Libraries and environments

When a promote changes which library code is served, the evidence says so: which library, which versions, who signed it and what it may do. Where changes need approvals, code from a publisher that the environment has never served needs one, and the approval screen shows the publisher:

```
  ! library greetings: you/greetings 1.0.0 added, signed by SHA256:GNDke0DT... (a publisher this environment has not served before), may perform {Log}
```

Allowing an effect in a pin doesn't grant it anywhere: the environment still has to grant `Log` for code that uses `greetings.welcome` to run there.

---

## 19. Using your own local Hub

This is for when you know Shadowlang well, and want to run the Hub's part yourself: to keep code and approvals on your own machines, to work where there is no internet, or to try out approvals without an account. Everybody else can skip it, because the Hub at [shadowlang-hub.fly.dev](https://shadowlang-hub.fly.dev) does all of this for you.

`shadow hub serve` is a small Hub for one project. It holds the code and the environments, checks every change, asks for approvals and signs what it accepts. It has a page to approve a change on. It has no accounts, no organizations and no pages to browse code, so the commands `shadow hub login`, `clone` and `invite` don't work with it.

### Starting it

Begin with a project of its own, with an environment that serves something:

```sh
mkdir ../my-hub && cd ../my-hub
shadow init
shadow save
shadow env create prod --grant Db,Log
shadow promote prod
```

A project that isn't on a Hub keeps its code in its folder, in `.shadow/store`. Whoever can write there can change anything, so such a project can't ask for approvals. In a second terminal, in the same folder, put a Hub in front of it:

```sh
shadow hub serve
```

```
signed 2 existing environment records with the hub key: dev, prod
hub for .shadow/service on http://localhost:7070
hub key: ed25519+mldsa65:g3ATZ1K-LGf_yg9iVyy5…
  servers that read the bucket directly must be started with SHADOW_HUB_KEY=ed25519+mldsa65:g3ATZ1K-LGf_yg9iVyy5…
admin token (shown once): shd_<the admin token it printed>
no trust root yet. The setup link (it holds a secret) is in .shadow/service/setup-link; open it and use your passkey
or from a client with a security key: shadow trust init --human human:you --key ~/.ssh/id_ed25519_sk (using the admin token)
```

The Hub's key is shortened here. It is an Ed25519 key and an ML-DSA-65 key together, about 2,600 characters, because the Hub signs with both. It signs every environment record that it accepts and never lets a record go backwards, and your project remembers that key the first time it connects. So somebody who can write its files still can't put code live, or roll you back by copying an old record in.

### Who can approve

Say who counts as a person who can approve. This is the *trust root*, the first entry of a signed log of people and their keys. Back in your first terminal, pick one way:

- **A passkey.** Open the link in `.shadow/service/setup-link`.
- **A security key** with SSH. Make an SSH key that lives on it with `ssh-keygen -t ed25519-sk -O verify-required`, then run `shadow trust init --human you --key ~/.ssh/id_ed25519_sk` and touch the key when it blinks. For this the terminal has to use the Hub already, as below.
- **Just trying it out?** This uses a key in a file. Nobody has to be there to approve then, so it is only for learning. The Hub takes no such key from outside, so run it before the terminal uses the Hub:

```sh
shadow trust init --human you --dev
```

```
✓ You can approve changes now

  Approvers  you  key in a file  SHA256:2GmzyOUsOxmyb…
  Approvals  dev          None
             prod         None
             branch main  1 approval for an agent's changes
             trust log    1 approval for every change
  Trust log  1 change, the last one just now
             root sh2_3ccfa3f0285f5faf8f002e5204aac210f9a14bd1fc12ac588586242b46634d2d
             Only to try it out: with a key in a file, nobody has to be there to approve

Give each server the root, and it takes no other log than this one: SHADOW_TRUST_ROOT=sh2_3ccfa3f0285f5faf8f002e5204aac210f9a14bd1fc12ac588586242b46634d2d
```

Every machine that runs your code checks records against this root hash, so a different root swapped in later is noticed.

### Working through it

Send your commands through the Hub, in each terminal that you use:

```sh
export SHADOW_STORE=http://localhost:7070          # PowerShell: $env:SHADOW_STORE = "http://localhost:7070"
export SHADOW_STORE_TOKEN=shd_<the admin token it printed>
```

From now on every command for this project has to go through it. One that writes to the folder directly makes a record that the Hub didn't sign, and the Hub then refuses it as changed behind its back (`S0608`). An agent, or a server, gets a token of its own instead of yours: `shadow hub token agent:claude --scopes read,write` and `shadow hub token runtime:web1 --scopes runtime` make one, in the folder that the Hub serves.

Approvals work as in section 15:

```sh
shadow env set prod --approvals 1
```

```
Signing this also approves prod as it is now:
  It serves robust-cloud e81089.
  prod may use Db and Log.
✓ prod needs 1 approval for every change
```

Change `Hello` to `Good evening` in `greet` and in its test, in `app.shd`, and offer the change:

```sh
shadow save --intent "Greet in the evening"
shadow promote prod --no-wait
```

```
✓ main is now silver-willow effb18
  ~ greet, greet.works
    used by router, home
This change to prod needs an approval. Request req_0f3e1701cdcd898a waits for it.
  ~ GET / runs changed code

A person approves it with their passkey:
  http://localhost:7070/approve/prod/req_0f3e1701cdcd898a#k=4fyH5oL07yjbibIXK4_j2C9IF0ataJuj
or with a security key:
  shadow approve req_0f3e1701cdcd898a
Once it is approved: shadow env finish prod req_0f3e1701cdcd898a
```

With a key of yours, rather than a passkey, you approve in the terminal:

```sh
shadow approve req_0f3e1701cdcd898a
```

`approve` rebuilds the evidence on your machine and shows you what the change does: what the outside world will see first, then the checks (run fresh, never taken from a cache), then the code, and the requester's own description last, marked as unchecked. Then it asks for your touch:

```
PROMOTE prod: #e810895bb9 -> #effb186e50   request req_0f3e1701cdcd898a
needs 1 human approval

What changes for the outside world
  nothing new: no new effects, routes or grants

Checks (run just now, not taken from a cache)
  tests: 1/1 pass

Code: 0 added, 4 changed, 0 removed
  ~ greet
  ~ greet.works
  ~ home
  ~ router

Why it is needed: routes pointed at other code: GET /

Asked for by human:you (key SHA256:NdQMyRkRaYaMpiSfq1HykI1VzkHFnHaorHmbDnY+SOs). Their own words follow; Shadowlang did not check them:
  human:you: "Greet in the evening"

✓ Approved: Promote prod: Greet in the evening

Next: shadow env finish prod req_0f3e1701cdcd898a
```

```sh
shadow env finish prod req_0f3e1701cdcd898a
```

```
✓ prod is now silver-willow effb18
```

### On a server

Approvals only protect you when an agent can't reach the Hub's files, so run it somewhere else: on another machine, in a container, or as another user. There it can keep the project in a bucket (S3, R2, GCS and others that speak S3), and it is the only thing that holds the bucket's keys. `shadow hub check s3://myapp/shadow` says whether a bucket will do.

```text
shadow hub serve --dir /srv/shadow --objects s3://myapp/shadow --host 0.0.0.0 --public-url https://shadow.example.com
```

- **HTTPS.** `--tls-cert` and `--tls-key` give it a certificate, or have a web server in front that looks after that.
- **Your app's servers** get a token that can only serve: `shadow hub token --dir /srv/shadow runtime:web1 --scopes runtime --env prod`. There you run `shadow serve prod`, with `SHADOW_STORE`, `SHADOW_STORE_TOKEN` and the `SHADOW_TRUST_ROOT` that `shadow trust` shows.
- **A bucket for each environment.** With `--env-objects prod=s3://myapp-prod/shadow`, a key for one can't touch another.
- **Name the Hub in the trust log** with `shadow trust hub`, signed like any other entry. From then on a server that has only `SHADOW_TRUST_ROOT` refuses any environment record the Hub didn't sign. A project from before Hub keys were hybrid has an Ed25519 key alone (`ed25519:...`): `shadow trust hub --next` names the hybrid one that its Hub keeps ready, and the Hub signs with it from that moment.

### Libraries without the Hub

A registry can also be a folder or a bucket. Name it once, and `shadow lib publish`, `search` and `add` use it:

```sh
export SHADOW_REGISTRY=~/shadow-registry     # or "registry" in .shadow/config.json, or --registry
```

The first key to publish a name owns it in that registry.

### How code is kept

- **In packs.** A new project keeps its code in zstd-compressed packs (store format 2) instead of one object per definition, and `shadow store upgrade` moves an older store over. `shadow store repack` merges packs and `shadow store info` reports what a store holds. Older builds can't read an upgraded store. [docs/storage.md](storage.md) has the format.
- **By hashes that name their version.** New code is hashed as `sh2_` (all 256 bits of SHA-256). Stores made with older builds use `sh1_` (cut to 128 bits), which stays readable. `shadow store rehash` moves a store over in one step, which takes one approval where changes need them. Approvals still waiting at the switch have to be given again, and cached test results run once more.
- **In another place.** `SHADOW_HOME` names another folder than `.shadow`, and `SHADOW_STORE` a bucket, without a Hub in front (`s3://bucket/prefix`, `r2://`, `gs://`, or `?endpoint=` for another service, with `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`). Everybody who has the bucket's keys can then change everything, with any key. To keep somebody out, take away their access to the bucket too.

---

## 20. Cheat sheet

### Syntax

```shadow
// comment
fn name(a: Int, b: Text): Text / {Db, Log} { ... }   // function with effects
test name { expr == expected }                       // test
type Point = { x: Int, y: Int }                      // record type
type Shape = Circle(Int) | Rect(Int, Int) | Empty    // variant type
table todos: Table<Text, Todo>                       // typed table (Text or Int keys)
table todos: Table<Text, Todo> { from TodoV1 up todoFromV1 down todoToV1 }   // with a migration
#[db.unique(.email)] table people: Table<Int, Person>   // a rule that every row keeps, from the library shadowlang/db
type Pair<a, b> = { first: a, second: b }            // generic type
fn first<a, b>(p: Pair<a, b>): a { p.first }         // generic function
fn each<a, e>(xs: List<a>, f: fn(a) -> Unit / {e}): Unit / {e} { ... }   // effect variable
type Mailer<e> = { deliver: fn(Text) -> Unit / {e} }    // a type that takes effects: Mailer<{Net<Mail>}>
fn total<k, r, e>(t: Table<k, r, {e}>): Int / {e} { Table.count(t) }   // any table: performs Db<todos> for todos
trait Describe<a> { fn describe(x: a): Text }        // trait
impl Describe<Planet> { fn describe(p: Planet): Text { p.name } }   // the impl everyone gets
impl Encode<Token> { fn encode(t: Token): Text { t.raw } }          // how an opaque type is written as JSON
impl Column<Email> {}                                // a query may compare emails by the value inside them
impl byName: Order<Planet> { ... }                   // named impl: List.sort(xs, using byName)
impl Eq<Email> { fn eq(x: Email, y: Email): Bool { ... } }   // what == goes by, as < goes by Order
fn describeAll<a: Describe>(xs: List<a>): Text { ... }   // bound
effect Counter { fn next(): Int }                    // your own effect
origin Stripe = "https://api.stripe.com"             // a website, for Http<Stripe> (Net<public>: any public address)
type Member = { id: Text, email: Text @Personal }    // labelled field (@Personal, @Secret)
type Todo = { #[was("title")] text: Text }           // renamed field: stored rows move without a migration
type Todo = { #[default(0)] rank: Int }              // what it is in rows from before, and in requests without it
type State = Open | #[was("Open")] Late              // new value: what the version before reads instead
type Item = { #[form.atLeast(0)] count: Int }        // attribute of a library, read with Field.attributes(at)
opaque type Token = { raw: Text } for issue, spend   // only issue and spend see inside
std.List.take(xs, 2)  List.take(xs, 2)               // a library's name in full; std's also without `std.`
use ui.{Line, page}                                  // at the top of a file: ui.page as page
use std.{Map, Text.words}  use std.Text.slug as slug // several names; one name, renamed
<p class="note">Hi {name}</p>                        // markup: an Html value, escaped when sent
<input checked={done} required />  <>...</>          // Bool attributes, fragment
<button on:click={Add}>+</button>                     // an event of a live view (Html<Msg>)
<input on:input={Typed} />  <form on:submit={Saved}> // events with text, or the form as a record

let x = 1;                      // binding (inside a block)
expr;                           // run for effect, discard result
if c { a } else if d { b } else { e }
match v { Circle(r) => r, Rect(w, _) => w, _ => 0 }
fn(x: Int) => x * 2             // lambda
List.map(xs, fn(x) => x * 2)    // lambda whose types come from List.map
"Hi ${name}, ${n} left"         // text with values in it (\${ for the characters)
xs |> List.map(f) |> List.length // pipe: List.length(List.map(xs, f))
"""{"raw": "text"}"""           // raw text: no escapes, may span lines
"tab\t, line\n, \u{1F600}"       // escapes: \n \t \r \" \\ \${ and \u{code point}
let Some(x) = e else { d };     // unwrap, or the block is d
let { a, b: c } = r;            // read fields a and b into a and c
Task { title, done }            // short for Task { title: title, done: done }
Point { x: 1, y: 2 }            // record literal, its fields run as written; p.x reads one
Point { x: 5, ..p }             // p with x changed
List.map(xs, Some)              // a constructor not called is a function
[1, 2, 3]                       // list
Some(1)   None                  // Option
?name                           // typed hole
readAge(t)?                     // the value of Ok/Some, or return the Err/None now
handle body() with Counter(n = 0) { next() => resume(n, n + 1), return(v) => v }
handle body() with Span { enter(n) => { let rest = resume(()); rest } }   // carry on after the rest
handle body() with Users(seen: List<User> = []) { ... }   // state with a written type
```

Operators, from loosest to tightest: `||`, `&&`, `==` `!=`, `<` `<=` `>` `>=`, `+` `-` `++`, `*` `/` `%`. Unary: `!` and `-`. Integer division, `7 / 2`, rounds toward zero; `//` starts a comment. `==` and `!=` go by the type's `Eq`, and `<`, `<=`, `>` and `>=` by its `Order`.

### Types

`Int`, `Text`, `Bool`, `Unit`, `List<T>`, `Option<T>`, `Result<T, E>`, `Secret<T>`, `Ordering` (`Less`, `Equal`, `Greater`), `Request`, `Response`, `Json`, `Table<K, R>`, `Bytes`, `SocketMessage` (`TextMessage`, `BinaryMessage`), `Html<msg>`, `Attribute<msg>` (bare `Html` in a signature: any message type; elsewhere: none), `Sub<msg>`, `Never`, your own record and variant types (generic or not), and function types like `fn(Int, Int) -> Int` or `fn(Text) -> Unit / {Log}`. Any type can carry a label: `Text @Personal`, `Text @Secret`.

Built-in traits: `Eq` (what `==` asks), `Order` (what `<` and `List.sort` ask), `Hash`, `Show`, `Render` and `AttributeValue` for what markup may show, `Form` for records a form (or `Request.decodeQuery`) fills in, `Encode` for what `Json.from`, `Json.encode`, `Response.json` and a handler's answer write as JSON, `Decode` for what `Request.decode` and `Json.decode` read from it, `Respond` for your own types a handler returns, `Column` for the types of the fields that a query can compare (an opaque type gets it with `impl Column<Email> {}`), `FieldAttribute` for the types whose values can stand in `#[..]` before a field, and `Attributes` for records whose attributes a function reads. Built-in effect: `Fail<e>`, with `catch(fn() => ..)` returning a `Result`.

### Built-in functions

`shadow doc Text.split` says what one of these does and shows an example, and `shadow doc FormBody` does the same for a type or trait that is built in.

| Group | Functions |
| --- | --- |
| Text | `Text.length` (in characters: `"👍🏽"` is 1), `Text.upper`, `Text.lower`, `Text.trim`, `Text.contains`, `Text.startsWith`, `Text.split` (these match whole characters only, so `"👍🏽"` does not contain `"👍"`), `Text.join`, `Text.chars` (its characters, as `Text.length` counts them), `Text.substring(t, start, end)` (the characters from `start` up to `end`, each clamped to the text, and none when `end <= start`: `Text.substring("shs_abc", 4, 7) == "abc"`), `Text.codePoints` (the Unicode code points, as `Int`s), `Text.fromCodePoints` (returns `Option<Text>`), `Text.toInt` (returns `Option<Int>`), `Int.toText`; in std, `std.Text.reverse`, `.bytes` (UTF-8, as `Bytes`) |
| List | `List.length`, `List.isEmpty`, `List.get` (returns `Option`), `List.append`, `List.concat`, `List.reverse`, `List.range(from, toExclusive)`, `List.sum`, `List.map`, `List.filter`, `List.fold` |
| Option | `Option.withDefault`, `Option.isSome`, `Option.map`, `Option.andThen` |
| Response | `Response.ok`, `.created`, `.noContent()`, `.redirect(url)`, `.badRequest`, `.unauthorized`, `.forbidden`, `.notFound`, `.conflict`, `.text(status, body)`, `.json(status, value)`, `.error(status, message)` (a JSON error body), `.fromError(e)` (the same, from an `HttpError`), `.withHeader(r, name, value)`, `.status`, `.body`, `.header` |
| HttpError | the record `{ status, code, message }`; `HttpError.new(status, message)`, `.badRequest(message)`, `.unauthorized`, `.forbidden`, `.notFound`, `.conflict` |
| Request | `Request.method`, `.path`, `.param`, `.query`, `.header`, `.body`, `.json`, `.cookie`, `.form`, `.files`, `.bearer` (the token of `Authorization: Bearer`, an `Option`), `.need(req, name)` (a path parameter as `Result<Text, HttpError>`), `.decode` (the JSON body as the record the caller wants, `Result<a, HttpError>`), `.decodeQuery` (the query string as one), `.clientIp` (the caller's address: from the header named by `shadow serve --client-ip-header`, else the socket's peer; `""` in tests); for tests `Request.new(method, path, body)`, `.withHeader`, `.withParam`, `.withCookie`, `.withFile(req, field, filename, type, content)`, `.withClientIp(req, ip)` |
| Routers | `Route.get/post/put/patch/delete/any(pattern, handler)`, `Router.routes(list)`, `Router.nest(prefix, r)`, `Router.all(list)`, `Router.merge(a, b)`, `Route.with(guard, r)`, `Router.layer(r, layer)`, `Router.fallback(r, handler)`, `Router.limit(r, Limits { body })`, `Router.cors(r, Cors { origins, methods, headers, credentials, maxAge })`, `Router.images(r, sites)`, `Router<c>` (a bare `Router` is `Router<Unit>`); in tests `Router.handle(r, req)` (effect `Test`); handler parameters `Body<T>`, `Query<T>`, `Path<T>`, `FormBody<T>`, `Request`, or your own type with `impl Extract<T> { fn extract(req: Request): Result<T, HttpError> { ... } }`; builtin layers `Layer.rateLimit(key, perMinute, burst)` (effect `RateLimit`), `Layer.rateLimitBy(rule, refuse)` (with `RateRule { key, perMinute, burst }`), `Layer.sameOrigin(origins)`, `Layer.requireHeader(name, value)`, `Layer.timeout(ms)` (`503` when serving takes longer), `Layer.requestId` (with `Request.id(req)`), `Layer.securityHeaders(SecurityHeaders { hsts, frameAncestors, referrerPolicy })`, `Layer.etag`; `impl Respond<T> { fn respond(x: T): Response { ... } }` answers a handler's `T`, also as the `Ok` or `Err` of a `Result` or in an `Option` |
| Live and files | `Response.withCookie(r, name, value)`, `.withCookieFor(r, name, value, seconds)`, `.expireCookie(r, name)`, `.withCookieOpts(r, name, value, opts)` with a `CookieOptions { path, sameSite, httpOnly, maxAge }` record (`Cookie.defaults()` is `Path=/`, `SameSite=Lax`, `HttpOnly`, no `Max-Age`; `sameSite` is `Strict`, `Lax` or `None`; a `__Host-` cookie needs path `/`; Secure as for every cookie), `.file(sha, type)`, `.events(topics)`, `.namedEvents(topics)`, `.socket(topics, onMessage)`, `.binarySocket(topics, onMessage)`, `.socketWith(topics, onOpen, onMessage)`, `.binarySocketWith(topics, onOpen, onMessage)`; `Request.file(req, field)` and `Request.fileBytes(req, upload)` read an upload, `Files.save(upload)` (effect `Db`) keeps it, `Files.receive(req)` (effects `Db` and `Receive`) saves a request's files as they arrive, `Events.publish(topic, text)` (effect `Events`) |
| Html | `Html.page(title, body)`, `Html.render(html)`, `Html.map(html, f)`, `Html.static(html)`, `Response.html(status, html)`; markup turns into `Html.el`, `Html.attr`, `Html.text`, `Html.of`, `Html.fragment`, `Html.on`, `Html.onText` and `Html.onSubmit` |
| Jobs (effect `Jobs`) | `Jobs.enqueue(f, x)`, `Jobs.enqueueAt(at, f, x)`, `Jobs.enqueueOnce(key, f, x)` (returns `Bool`) |
| Workflows | `Workflows.start(f, x)` (the run's id), `Workflows.signal(run, signal, value)` (returns `Bool`), `signal name: Type` (declares a `Signal<Type>`); in a workflow (effect `Durable`): `Durable.sleep(ms)`, `Durable.wait(signal, ms)` (an `Option`), `Durable.all(fs)` |
| Live views | `Live.app(title, init, update, view)`, `Live.appWith(title, init, update, view, subscriptions)`, `Sub.topic(topic, f)`, `Sub.every(ms, msg)`, `Sub.task(key, work, done)` |
| Islands | `Island.of(init, update, view, input)` (a part of a page that runs in the browser) |
| Task | `Task.both(f, g)` (a `Pair`), `Task.all(fs)`, `Task.map(xs, f)` (8 at once), `Task.mapUpTo(xs, limit, f)` (1 to 16), `Task.race(fs)`, `Task.timeout(ms, f)` (an `Option`, effect `Clock`); at most 16 functions of one request wait at once |
| Bytes | `Bytes.fromText`, `.toText` (returns `Option`), `.size`, `.get(b, i)`, `.slice(b, from, to)`, `.concat`, `.fromList`, `.toList`, `.base64`, `.fromBase64`, `.hex`, `.readUint(b, at, n)` and `.readInt` (big-endian, n = 1, 2, 4 or 8; `None` past the end); `std.Bytes.base64url`, `.fromBase64url`, `.fromHex`, `.startsWith` |
| Keys, hashes, trust | `Signing.newKey()` (effect `Random`), `Signing.publicKey(key)`, `Signing.sign(key, bytes)`, `Signing.verify(publicKey, bytes, sig)`, `Signing.sshsig(key, bytes, namespace)`, `Sshsig.verify(sig, bytes, namespace, publicKeyLine)` (keys are `Secret<Text>`); `Json.canonical`, `Json.without(j, field)`, `Hash.of(j)`, `Hash.matches(h, j)`; `Trust.verify(log, pinnedRoot)`, `Trust.checkSig(log, pinnedRoot, payload, namespace, sig, now)`, `Records.verify(record, log, pinnedRoot, publishedKey)`, `Records.keyPath`, `Records.hash` |
| Passkeys and crypto | The shadowlang/passkeys library checks passkey sign-up and sign-in (WebAuthn), and refuses a passkey that did not verify the user; `std.Crypto` has digests, HMAC and signature checks over the `Crypto.*` builtins |
| Json | `Json.parse`, `Json.encode(value)`, `Json.from(value)`, `Json.object(names, values)`, `Json.get(j, key)`, `Json.at(j, i)`, `Json.text`, `Json.int`, `Json.bool`, `Json.list`, `Json.keys`, `Json.isNull`, `Json.decode(j)` (into the record the caller wants, `Result<a, HttpError>`) |
| Table (effect `Db`) | `Table.get`, `.getMany(t, keys)` (a list of `Option`s, in the keys' order), `.put`, `.insert` (create only, returns `Bool`), `.delete`, `.keys`, `.rows`, `.count`, `.update(t, key, fn)` (retries on conflict), `.swap(t, key, expected, next)`, `.atomic(f)` (a transaction: `f`'s changes go in together or not at all; `None` if others kept getting in its way) |
| Effects | `Db.get/put/delete/keys`, `Http.read(origin, req)` (GET or HEAD; `Ok(response)`, or `Err` with an `HttpFailure` such as `TimedOut` after 30 s, or after the time in `Request.withTimeout`, up to 10 minutes), `Clock.now`, `Random.int`, `Random.bytes(n)` (n bytes, 0 to 65536, from the system's secure generator when served; seeded in tests), `Config.get(name)` (an `Option<Text>`: `shadow serve --config name=value` or `SHADOW_CONFIG_<name>`, fixed while the server runs; none in tests unless `shadow run --config`), `RateLimit.take(key, perMinute, burst)` (0 to go ahead, else seconds to wait; buckets kept by the server), `Objects.get/putIfAbsent/putIfMatch/list/delete` (the store `shadow serve --objects` names; `Objects<prefix/>` grants narrow it), `Seal.seal(context, secret)` and `Seal.open(context, sealed)` (the master key `SHADOW_MASTER_KEY` or `--master-key-file`), `CodeStore.serve(req, store, path, caller)`, `CodeStore.create(store)` and `CodeStore.usage(store)` (a Shadowlang code store with its write checks, environments, trust and passkey pages, served by the runtime's store service: only with `shadow serve --code-store <dir>`; the Shadowlang Hub in `hub/` serves its projects with them), `Log.info(message)`, `Log.warn` and `Log.error`, `Log.infoWith(message, fields)`, `Log.warnWith` and `Log.errorWith` (`fields` is a `Json`), `Http.send(origin, req)` (a request that changes something elsewhere: performs `Net<origin>`, which can't be undone; the answer is read whole, up to 1 MiB, as text and `Response.bodyBytes`; redirects are answered, not followed), requests built with `Request.get/post/put/patch/delete/head` and `Request.withJson/withBody/withBytes/withFormField/withQuery/withHeader/withAuth/withTimeout`, `Origin.parse(url)` for an address known only as the program runs (`Net<public>`: public addresses only), and `Http.readStream/sendStream(origin, req, start, step)` to read an answer part by part (`Continue(state)` or `Stop(state)`; no size limit) |
| Streaming | `Response.stream(status, type, fn() => ...)` (a body written as it goes, with `Stream.write`, `Stream.writeBytes` and `Stream.event(name, data)`), `EventDecoder.new()` and `EventDecoder.feed(decoder, bytes)` (server-sent events back out of the parts of a stream: `{ decoder, events }`); `Request.readStream(req, start, step)` and `Request.readForm(req, start, step)` (effect `Receive`) to read a request's body as it arrives |
| Traits and data | `Eq.eq`, `Order.compare`, `Hash.hash`, `Show.show`, `List.sort`, `List.contains`, `List.dedup`, `List.max`, `List.min`, `Secret.wrap`, `Secret.pick(s, name)`, `Secret.equals(s, text)`, `Secret.map(s, f)` (effect `Declassify`), `declassify(s, "reason")` and `asPublic(x, "reason")` (effect `Declassify`) |

### Commands

| Task | Command |
| --- | --- |
| Help | `shadow` (the commands to start with), `shadow help <command>`, `shadow help all` |
| Start | `shadow init` (a page to start from in `app.shd`, `AGENTS.md`, branch `main` with `std` pinned, and a `dev` environment; `--no-app`, `--no-agents` and `--no-dev` leave one out); `shadow clone <org>/<project> [folder]` for one that is on the Hub |
| Try it as you write | `shadow dev [file.shd ..]` serves the app from your files and follows them, without saving (`--empty`, `--grant effect`, `--port N`, `--host 0.0.0.0`) |
| Add or change code | `shadow save [-m "why"] [--promote]` for all your files as one change, `shadow save a.shd b.shd` for some (or `shadow edit`, the same command); without a file of it, `shadow scratch name --out edit.shd`, then `shadow save edit.shd` |
| What others changed | stays when you save; `shadow pull` brings it into your files, with what is new on the branch (`--all`: with everything that no file has), `shadow pull file.shd` only into one, with both versions of a spot that you changed too; `shadow save file.shd --replace` when what the file has should stay; in a folder without code, `shadow pull` writes all of the project's |
| Warnings and fixes | `shadow fix file.shd [--maybe] [--dry-run]`, `shadow lint [file]`, `shadow lint list`, `shadow lint set <lint> allow/warn/deny`, `-A/-W/-D <lint>` |
| Explain | `shadow explain S0302`, `shadow explain unused_effect` |
| Rename / delete | `shadow rename old new` (or `shadow rename '#hash' Name` to name an old version), `shadow delete name`, `shadow delete old.shd` for all that a file had which is gone |
| Look around | `shadow ls` (once there are many, only their names; `shadow ls <text>` says what those with the text in their name or type are, `--long` what all are), `shadow find ': Text -> Int'` (by type, or by effect: `'!Net'`), `shadow view name`, `shadow callers name`, `shadow deps name`, `shadow pack name` |
| Run and test | `shadow run name args...`, `shadow eval 'code'` (without saving it; `-` reads it from a pipe), `shadow repl` (a prompt; `:help` lists its commands), `shadow test`, `shadow test name` (the tests that use `name`) |
| Doing things at once | `Task.both(f, g)`, `Task.all(fs)`, `Task.map(xs, f)` (8 at a time), `Task.mapUpTo(xs, limit, f)`, `Task.race(fs)`, `Task.timeout(ms, f)` (an `Option`, adds `Clock`), `Table.getMany(t, keys)`, `Sub.task(key, work, done)` in live views |
| Docs | `/// text` above a definition (code blocks are checked, `[name]` links follow renames), `doc namespace` for an overview page, guides in `docs/*.md`, `shadow doc name`; `shadow guide words` for this guide |
| History | `shadow log [branch]`, `shadow diff a b`. A version goes by its name (`keen-meadow`), the first digits of its hash, or a branch or environment that has it |
| Branches | `shadow switch name` (work on it here, a new one or one that is there: your files go along), `shadow fork [from] new` (make one and stay on yours), `shadow merge from [into]` (your files have it too, and both versions of a spot that both sides changed), `shadow branches` (what each has now, and how far that is ahead of `main` or behind it), `shadow branch rm name` or `rm --merged` (delete one, or all that `main` has everything of), `shadow branch restore [name]` (bring one back; alone, which ones there are), `shadow changes [branch]`, `shadow pick <change> --into <branch>`, `shadow back-out <change>` |
| Environments | `shadow env ls` (what each serves, and how far that is behind `main`), `shadow env create/set/show`, `shadow env rm <env> [--force]` (deletes its pointer, so `env ls` no longer lists it; its data under `data/<env>/` stays. One whose changes need approvals is refused: take that off first with `shadow env set <env> --approvals 0`. One that serves code needs `--force`, since a server following it keeps serving that version until it restarts. On the Hub this needs an admin.) |
| Ship | `shadow check [env]`, `shadow promote [env] [--grant effect] [--one-way] [--notify url]`, `shadow rollback env [--to version]`, `shadow forward env [--to version]`, `shadow serve [env] --port N [--host 127.0.0.1] [--log json] [--tls-cert c.pem --tls-key k.pem] [--db postgres://...]` (env defaults to `dev`; health at `/.well-known/shadow/health`) |
| Where app data lives | SQLite at `.shadow/data/<env>/app.db` on the serving machine, files beside it; `--data <folder or volume>` (or `SHADOW_DATA`) moves the folder, `--db postgres://...` (or `SHADOW_DB`) uses your own managed Postgres, a bucket in `--data` for files when several machines serve one env (tables then need `--db`). Never in the Hub. The same flags for `check`, `promote`, `rollback`, `jobs` and `gc` |
| Routers | `shadow env set env --router function` (its routes come from `function(): Router` at each promote; an environment that never had a route takes those of `router()` by itself), `--no-router`, `--unroute "GET /path"`; `shadow env show env` says what runs for each route, and which answer through an `impl Respond` (more than 20 are only counted: add `--routes`) |
| Schedules and jobs | `shadow env set env --schedule "name=when=function"`, `--unschedule name`, `shadow schedules [env]`, `shadow jobs [env]`, `shadow jobs retry env n`, `shadow jobs drop env n` (or a function name), `shadow promote --drop-pending function`, `shadow serve --no-background`, `--jobs N` |
| Workflows | `shadow workflows [env]`, `shadow workflows cancel env run` (grant `Workflows` to start them) |
| Data upkeep | `shadow gc [env] [--events 7d] [--files 1d] [--dry-run]` (with the server's `--data` or `--db`) |
| Requests | `shadow requests [env]` (merge requests, changes to environments and to who approves what), `shadow request open [<branch>] ["title"]` (by itself the one you are on), `shadow request show [<id>] [name..]`, `shadow request comment/ask/looks-good/revise/merge/reject/close/reopen [<id>]`, `shadow approve [<id>]`. Without an id they are about the request of your branch |
| Approvals | `--wait` or `--no-wait` on any command that needs one, `shadow env finish <env> <id>` once it is approved, `shadow env set <env> --approvals N` (0 for none) with `--approve widening`, `--writes table`, `--not-initiator`, `shadow trust branch <branch> [--approvals N] [--always] [--not-initiator] \| --off`, `shadow trust` (who can approve, and what needs it) |
| Secrets | `shadow secret set env name --for https://api.example` (or `--for signing`; type the value when asked, or give a file: `< key.txt`), `shadow secret ls [env]`, `shadow secret rm env name`, `shadow secret keygen env --force` (another key: each has to be set again) |
| Who approves | `shadow trust` (who can, and what needs it), `shadow trust init`, `shadow trust add-key <name>`, `shadow trust revoke <name>` |
| The Hub | `shadow hub login`, `shadow hub`, `shadow hub project create [<org>/<name>]`, `shadow hub project ls`, `shadow clone <org>/<name>`, `shadow hub use <org>/<name>`, `shadow hub open`, `shadow hub invite <org>`, `shadow hub org create <name>`, `shadow hub token create <agent:name>`, `shadow hub registry <org>`, `shadow hub logout` |
| A Hub of your own | `shadow hub serve [--dir <folder>] [--objects <bucket>]`, `shadow hub check <bucket>`, `shadow hub token <who> --scopes read,write`, `shadow trust init --human you [--key <key>]`, `shadow trust hub`; `SHADOW_STORE` and `SHADOW_STORE_TOKEN` to use it (section 19) |
| Servers | `shadow hub server add [<user@host>] [--env prod]` (over SSH, or a line to run there), `shadow hub server ls`, `shadow hub server update <user@host>`, `shadow hub server rm <name>`, `shadow hub join <token> --hub <address>` on the machine itself |
| Libraries | `shadow lib ls`, `shadow lib add owner/name [--allow "Log"]`, `shadow lib show std`, `shadow lib diff/upgrade/remove alias`, `shadow lib test alias`, `shadow lib verify`, `shadow lib publish owner/name 1.0.0`, `shadow lib propose owner/name 1.0.0`, `shadow lib proposed`, `shadow lib handover owner/name`, `shadow lib search` (registry from `SHADOW_REGISTRY` or `--registry`; `shadowlang/*` needs none) |
| Agents | `shadow mcp` |

Common flags: `--on <branch>` (another than the one you are on), `--as <principal>` (a label for who acted; it grants nothing), `--json`.

### Limits of the prototype

Until 1.0, a new version can ask you to change your code. [What stays the same in 1.x](compatibility.md) says what 1.0 will promise.

A handler's clause resumes at most once, so you can't write backtracking search with handlers yet, and a producer can't be paused and picked up later from outside its `handle` (as zipping two generators would need). A live view's model lives in the memory of one server: when that starts again, open pages start from `init`, and a promote that changes the model's type loads them again (there is no model migration yet). Labels don't follow time: how long code takes, and whether it fails on its own, may say something about a secret. Two types can't refer to each other. There's no shared audit log of releases yet: a registry you don't run can still withhold a new version from you (it can't forge one). A table's key type can't change. Outside a transaction, jobs are queued separately from table writes, so a request that fails after `Jobs.enqueue` still leaves the job queued, and promote's check of waiting jobs sees the queue only when the Hub and the servers share the environment's store.
