# Writing Shadowlang in this project

This project's code is Shadowlang: a typed, functional language for web apps with routes, typed tables, markup, live pages and background jobs built in. The project keeps its code as definitions, not files: you write them in `.shd` files and save them with `shadow save`. This page is enough for most changes.

Look the rest up by name instead of guessing: `shadow doc Table` (any function, type or module), `shadow guide migrations` (a topic of the guide), `shadow explain S0302` (an error code), `shadow find "Text -> Int"` (by type).

## Work loop

```sh
shadow ls                        # what is there; shadow ls text finds names and types that have the text
shadow view name other           # prints code; shadow callers name says who uses it
shadow eval 'greet("Ada")'       # the value of any expression, run on fakes; saves nothing
shadow lib add shadowlang/db     # once: the db.* functions, which ask a table for some of its rows
shadow env set dev --router app.router --grant "Db,Clock,Random,Events,Jobs,Net<https://hooks.example.com>"   # once
shadow save --promote            # check and save all .shd files here as one change, run the tests, serve them on dev
shadow serve dev --port 8080     # serves dev, and picks up each promote by itself
```

An edit replaces the definitions it names and leaves the others alone, so a file needs only what changes, and `shadow save file.shd` saves that one alone. What others changed since you saved a file stays as it is, and `shadow pull` brings it, and what they added, into your files. An error means nothing was saved, and comes with the fix. A line with `!` names code that still uses the old version: change it in the next edit. What you take out of a file stays on the branch until `shadow delete name` removes it. Lint warnings don't block. A failed test says which part of it was false and what the values in it were, so write tests as plain comparisons joined with `&&`. Without `--promote` (or `shadow promote`), dev keeps serving the old code.

The folder is on one branch, `main` until `shadow switch name` makes another or goes to it, which changes the files here for everybody who works in them. To leave them as they are, make a branch with `shadow fork name` and add `--on name` to each command. `shadow request open name "What it does"` offers its changes for review, `shadow request show name` has what people said about them, and `shadow request revise name` offers what you saved since.

Exit code 3 means that a person has to approve the change first, for example one to `prod`. Give them the link the command printed. Its last line says what to run once they approved.

## A whole app

```shadow
type User = { name: Text, password: Text }
type Status = Open | Done
type Task = { id: Int, list: Text, title: Text, note: Option<Text>, status: Status, by: Text, at: Int }

table users: Table<Text, User>
table sessions: Table<Text, Text>
#[db.index(.list) |> db.then(.at)]       // an index, for the tasks of one list by time
table tasks: Table<Int, Task>            // keys are Int or Text
table counters: Table<Text, Int>

type SignIn = { name: Text, password: Text }
type NewTask = { title: Text, note: Option<Text> }                        // may be missing: an Option (or null), a field with #[default(0)]
type EditTask = { title: Patch<Text>, note: Patch<Option<Text>> }         // Patch: Keep when missing, else Set(value)
type InList = { list: Text }
type TaskAt = { id: Int }
type Page = { limit: Option<Int>, q: Option<Text> }

fn auth.signUp(body: Body<SignIn>): Result<Response, HttpError> / {Db, Random} {
  let name = Text.trim(body.value.name);
  Result.ensure(name != "", HttpError.badRequest("name: must not be blank"))?;
  let user = User { name, password: Password.hash(body.value.password, Random.bytes(16)) };
  Result.ensure(Table.insert(users, name, user), HttpError.conflict("name: is taken"))?;
  Ok(auth.start(name))
}

fn auth.signIn(body: Body<SignIn>): Result<Response, HttpError> / {Db, Random} {
  let wrong = HttpError.unauthorized("wrong name or password");
  let user = Option.okOr(Table.get(users, body.value.name), wrong)?;
  Result.ensure(Password.verify(body.value.password, user.password), wrong)?;
  Ok(auth.start(user.name))
}

fn auth.start(name: Text): Response / {Db, Random} {
  let token = Bytes.hex(Random.bytes(32));
  Table.put(sessions, auth.key(token), name);
  Response.withCookieFor(Response.json(200, name), "sid", token, 604800)
}

fn auth.key(token: Text): Text { Crypto.Digest.hex(Crypto.sha256(Bytes.fromText(token))) }

// A guard: what it gives is the first argument of every handler under it. `Request.bearer(req)` reads a bearer token.
fn auth.user(req: Request): Result<User, HttpError> / {Db} {
  let out = HttpError.unauthorized("sign in first");
  let token = Option.okOr(Request.cookie(req, "sid"), out)?;
  let name = Option.okOr(Table.get(sessions, auth.key(token)), out)?;
  Option.okOr(Table.get(users, name), out)
}

fn tasks.nextId(): Int / {Db} {
  Option.withDefault(Table.update(counters, "task", fn(n: Option<Int>) => Some(Option.withDefault(n, 0) + 1)), 1)
}

fn tasks.create(u: User, at: Path<InList>, body: Body<NewTask>): Result<Response, HttpError> / {Db, Clock, Events, Jobs, Net<Hook>} {
  let title = Text.trim(body.value.title);
  Result.ensure(title != "" && Text.length(title) <= 200, HttpError.badRequest("title: must be 1 to 200 characters"))?;
  let task = Task { id: tasks.nextId(), list: at.value.list, title, note: body.value.note, status: Open, by: u.name, at: Clock.now() };
  Table.put(tasks, task.id, task);
  Events.publish("list.${task.list}", "changed");
  Jobs.enqueueAt(task.at + 86400000, tasks.remind, task.id);
  Ok(Response.json(201, task))
}

fn tasks.list(_u: User, at: Path<InList>, page: Query<Page>): List<Task> / {Db} {
  db.from(tasks)
    |> db.where(db.eq(.list, at.value.list))
    |> db.where(db.containsIgnoreCase(.title, Option.withDefault(page.value.q, "")))
    |> db.orderBy(db.desc(.at))
    |> db.limit(Int.clamp(Option.withDefault(page.value.limit, 50), 1, 100))
    |> db.all
}

fn tasks.get(_u: User, at: Path<TaskAt>): Option<Task> / {Db} { Table.get(tasks, at.value.id) }       // None answers 404

// Reads and writes that belong together go in one transaction. Err: nothing is written.
fn tasks.edit(u: User, at: Path<TaskAt>, body: Body<EditTask>): Result<Task, HttpError> / {Db} {
  Table.atomic(fn() => {
    let old = Option.okOr(Table.get(tasks, at.value.id), HttpError.notFound("no such task"))?;
    Result.ensure(old.by == u.name, HttpError.forbidden("not your task"))?;
    let new = Task { title: Patch.or(body.value.title, old.title), note: Patch.or(body.value.note, old.note), ..old };
    Table.put(tasks, new.id, new);
    Ok(new)
  })
}

// An uploaded file: a multipart form with the field `file`.
fn tasks.import(u: User, at: Path<InList>, req: Request): Result<Response, HttpError> / {Db, Clock} {
  let file = Option.okOr(Request.file(req, "file"), HttpError.badRequest("file: is missing"))?;
  let text = Option.okOr(Bytes.toText(Request.fileBytes(req, file)), HttpError.badRequest("file: must be UTF-8 text"))?;
  let titles = List.filter(Text.lines(text), fn(l) => !Text.isBlank(l));
  List.map(titles, fn(title) => {
    let id = tasks.nextId();
    Table.put(tasks, id, Task { id, list: at.value.list, title, note: None, status: Open, by: u.name, at: Clock.now() })
  });
  Ok(Response.json(200, List.length(titles)))
}

// A job: one argument, runs after the answer, survives a restart, and is tried again later when it answers `Err`.
origin Hook = "https://hooks.example.com"
fn tasks.remind(id: Int): Result<Unit, Text> / {Db, Net<Hook>} {
  let Some(task) = Table.get(tasks, id) else { Ok(()) };
  let req = Request.post("/remind") |> Request.withJson(task) |> Request.withTimeout(5000);
  let res = Result.mapErr(Http.send(Hook, req), fn(_e) => "no answer")?;
  Result.ensure(Response.isOk(res), "refused")
}

fn app.router(): Router {
  let open = Router.routes([Route.post("/sign-up", auth.signUp), Route.post("/sign-in", auth.signIn)]);
  let signedIn: Router<User> = Router.routes([
    Route.get("/lists/:list/tasks", tasks.list),
    Route.post("/lists/:list/tasks", tasks.create),
    Route.post("/lists/:list/import", tasks.import),
    Route.get("/tasks/:id", tasks.get),
    Route.patch("/tasks/:id", tasks.edit),
    Route.get("/lists/:list", board.page),
  ]);
  Router.all([open, Router.routes([Route.with(auth.user, signedIn)])])
}

test signInIsNeeded { Response.status(Router.handle(app.router(), Request.new("GET", "/lists/a/tasks", ""))) == 401 }

// A live page: it reacts, and follows what others do, with no JavaScript.
type Board = { user: User, list: Text, tasks: List<Task>, draft: Text }
type Add = { title: Text }                                                // a form's fields by name
type Msg = Typed(Text) | Added(Add) | Finished(Int) | Changed(Text)

fn board.load(user: User, list: Text): Board / {Db} {
  Board { user, list, tasks: db.from(tasks) |> db.where(db.eq(.list, list)) |> db.all, draft: "" }
}
fn board.update(m: Board, msg: Msg): Board / {Db, Clock, Events} {
  match msg {
    Typed(draft) => Board { draft, ..m },
    Added(f) => {
      let id = tasks.nextId();
      Table.put(tasks, id, Task { id, list: m.list, title: f.title, note: None, status: Open, by: m.user.name, at: Clock.now() });
      Events.publish("list.${m.list}", "changed");
      board.load(m.user, m.list)
    },
    Finished(id) => {
      Table.update(tasks, id, fn(t: Option<Task>) => Option.map(t, fn(t: Task) => Task { status: Done, ..t }));
      Events.publish("list.${m.list}", "changed");
      board.load(m.user, m.list)
    },
    Changed(_) => Board { draft: m.draft, ..board.load(m.user, m.list) },
  }
}
fn board.view(m: Board): Html<Msg> {
  <main>
    <h1>{m.list}</h1>
    <form on:submit={Added}><input name="title" value={m.draft} on:input={Typed} required /><button>Add</button></form>
    <ul>{List.map(m.tasks, fn(t: Task) => <li key={t.id}><input type="checkbox" checked={t.status == Done} on:click={Finished(t.id)} />{t.title}</li>)}</ul>
  </main>
}
fn board.page(u: User, at: Path<InList>): Response / {Db, Clock, Events} {
  Live.appWith("Tasks", fn() => board.load(u, at.value.list), board.update, board.view, fn(m: Board) => [Sub.topic("list.${m.list}", Changed)])
}
```

- **Handlers** return a `Response`, a `Result<_, HttpError>`, an `Option` (`None` is a 404), `Html`, or any other value (200 with JSON: a record is an object with exactly its fields, `None` is `null`, `Open` is `"Open"`). `Body<T>`, `Query<T>`, `Path<T>` and `FormBody<T>` answer 400 and name the field when a request doesn't fit `T`; the record is in `.value`. In a query, a path or a form a field is a `Text`, `Int`, `Bool`, a bare choice (`New | Old`), a type with an `impl Decode` such as `std.Date`, an `Option` of one, or (not in a path) a `List` of all that is sent under its name, as by boxes that share one. Take `req: Request` for anything else.
- **Effects** come after `/`: every effect a function performs, those of the functions it calls included. An environment has to grant them: `shadow promote` names the ones that are missing, and how to ask for them.
- **Tables**: `Table.get` finds a row by its key. To find rows by anything else, write a query (`db.from`), which loads only those. `Table.rows` loads the whole table. `db.with(rows, .customer, customers)` adds to each row the one that its field refers to: each has a `row` and an `other`, an `Option`.
- **Rules of a table** stand above it, and the database keeps them. `#[db.unique(.email)]`: no two rows have the same. `#[db.references(.customer, customers)]`: the field is the key of a row that exists, and deleting that row is refused, or with `|> db.cascade` deletes these along. `#[db.index(.status)]`: queries by this field don't look at every row. A write that breaks a rule answers 409 and names the field, so don't look for a double yourself first. `db.attempt(fn() => Table.insert(..))` gives an `Err` instead, whose `fields` say which.
- **Pages**: `Html.page(title, body)` is a whole page that doesn't react. Text in markup is always escaped. Pictures from other sites show only if the router names the site: `Router.images(router, ["https://images.example.com"])`. Server-sent events: `Response.events(["list.a"])`. WebSockets: `Response.socketWith(topics, onOpen, onMessage)`.

## Changing a stored type

Edit the type in place, and say in it what stored rows become:

```shadow
type State = Open | Done | #[was("Open")] Late            // a new value: what older code reads instead
type Note = {
  id: Int,
  #[was("text")] body: Text,                              // renamed
  #[default(0)] rank: Int,                                // new: plain data, for rows from before and requests without it
  due: Option<Text>,                                      // new: `None` in rows from before
  state: State,
}
```

For any other change, keep the old shape under a new name and say how to get from one to the other, and back for a rollback:

```shadow
type NoteV1 = { id: Int, text: Text }                      // exactly the old fields
type Note = { id: Int, text: Text, length: Int }
fn note.up(n: NoteV1): Note { Note { id: n.id, text: n.text, length: Text.length(n.text) } }
fn note.down(n: Note): NoteV1 { NoteV1 { id: n.id, text: n.text } }
table notes: Table<Int, Note> { from NoteV1 up note.up down note.down }
```

## Grammar

```
file     = { "use" path ["as" name] | "use" path ".{" path, .. "}" } { definition }
definition = "fn" path [ "<" a [":" Trait ["+" Trait]] , .. ">" ] "(" name ":" type, .. ")" ":" type [ "/" "{" Effect, .. "}" ] "{" block "}"
         | "type" Path [ "<" a, .. ">" ] "=" ( "{" [ "#[" expr, .. "]" ] field ":" type, .. "}" | [ "#[" expr, .. "]" ] Case [ "(" type, .. ")" ] "|" .. )
         | "table" path ":" "Table<" key "," row ">" [ "{" "from" Old "up" f "down" g "}" ]
         | "test" name "{" block "}"      | "origin" Name "=" "https://.."      | "impl" Trait "<" type ">" "{" fn.. "}"
type     = Int | Text | Bool | Unit | Bytes | Json | List<t> | Option<t> | Result<t, err> | Map<k, v> | Path [<t, ..>]
         | "fn(" t, .. ")" "->" t [ "/" "{" Effect, .. "}" ]
block    = { "let" name [":" type] "=" expr ";" | "let" pattern "=" expr "else" "{" block "}" ";" | expr ";" } expr
expr     = 12 | "text ${expr}" | true | () | [a, b] | name | path(args) | expr.field | .field (names a field, for `db`) | expr? | expr |> f(rest) | !e
         | a + b  a - b  a * b  a / b  a % b  a ++ b (two texts, or two lists)  a == b  a != b  a < b  a <= b  a && b  a || b
         | "if" e "{" block "}" "else" ( "{" block "}" | "if" .. )      | "match" e "{" pattern "=>" expr, .. "}"
         | "fn(" (name | _) [":" type], .. ")" "=>" expr      | "{" block "}"
         | Type "{" field ":" expr, name, .. , "..old" "}"       (the type's name is required; `name` alone is `name: name`)
pattern  = Case | Case(pattern, ..) | name | _ | 12 | "text"     (every case must be there; no list patterns or guards)
comment  = "//" ..      and "///" above a definition for its docs
```

There is no `return`, loop, `null`, `throw`, assignment, method call (`x.f()`), negative literal (write `0 - 1`) or floating-point number (`Dec` is exact: `Dec.parse("9.99")`). `e?` gives what is inside `Ok` or `Some`, and otherwise ends the function with the `Err` or `None`. A block's last expression has no `;`. `test` is a keyword. A local hides the functions under its name: after `let link = ..`, `link.expired(x)` reads a field of it. Only top-level functions can call themselves.

## Functions

`shadow doc List.fold` shows a type and an example. The value comes first: `List.map(xs, f)`, `List.fold(xs, start, fn(acc, x) => ..)`. A `?` marks what gives an `Option` (it isn't part of the name): `Json.parse` gives `Some` or `None`, not a `Result`.

- **List** map filter fold get? length isEmpty append concat reverse contains range(from, to) sort sortBy(xs, key) first? last? take drop find? findIndex? any all count flatMap flatten filterMap partition zip indexed chunk groupBy dedup sum
- **Option** map withDefault isSome isNone andThen okOr orElse filter toList. **Result** map mapErr andThen withDefault isOk toOption? collect ensure
- **Text** length trim lower upper split join(list, sep) contains startsWith endsWith replace substring(t, from, to) chars words lines isBlank isDigits isLetters isOnly containsIgnoreCase padStart padEnd repeat truncate slug toInt?. **Int** toText min max clamp abs pow
- **Map** empty insert get? remove has size keys values toList(pairs: `.first`, `.second`) fromList update merge. **Set** empty insert remove has toList fromList union intersect difference
- **Json** parse? encode from get? text? int? bool? list? object isNull. **Bytes** fromText toText? hex fromHex? base64 fromBase64? base64url size slice(b, from, to)
- **Table** get? getMany(t, keys) put insert(only if new: Bool) delete update?(t, key, fn(Option<row>) => Option<row>) rows keys count atomic?
- **db** (a query) from(table) where(q, condition) whereSome(q, .field, option: every row if `None`) orderBy(q, order) limit offset (what it gives) all first? count exists rows(with their keys) page(q, size, after) (conditions) eq(.field, value) ne lt le gt ge isIn(.field, list) contains containsIgnoreCase startsWith and or not (orders) asc(.field) desc (for a list of rows) with(rows, .field, table) (rules) unique(.field) index(.field) then(rule, .field) references(.field, table) mayReference(an `Option` field) cascade clear (writes) attempt(f)
- **Request** header? cookie? bearer? query? json? body(Text; at most 1 MiB without `Router.limit(router, Limits { body: 10000000 })`) bodyBytes files file? fileBytes form? method path. **Response** json(status, value) text html(status, page) bytes(status, contentType, bytes) noContent redirect withHeader withCookieFor expireCookie events status body
- **HttpError** new(status, message) badRequest unauthorized forbidden notFound conflict
- **Clock.now()** (milliseconds) **Random.bytes(n)** **Log** info(message) warn error infoWith(message, fields: Json) warnWith errorWith **Date** of? parse? iso addDays addMonths weekday **Time** iso parseIso? **Crypto** sha256(bytes: a Crypto.Digest, for Crypto.Digest.hex) hmacSha256(key, message: Bytes, for Bytes.hex) equal **Password** hash verify **Validate** required maxLength email range all **Url** encode decode? parse?
