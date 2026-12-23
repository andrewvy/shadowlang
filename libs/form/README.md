# shadowlang/form

Say once which fields of a record a form fills in. The same value draws the form, reads what was sent, checks it, and draws it again with what is wrong next to each field.

It is pure: no effects to allow, no tables. The pages are `shadowlang/ui`'s, and work without JavaScript.

## Install

```sh
shadow lib add shadowlang/form
```

## A form

```text
type Service = {
  #[form.longest(80)] name: Text,
  #[form.label("Takes"), form.between(5, 480)] minutes: Int,
  #[form.atLeast(std.Dec.of(0, 0))] price: std.Dec,
  note: Option<Text>,
  shown: Bool,
}

table services: Table<Text, Service>

fn blank(): Service { Service { name: "", minutes: 30, price: std.Dec.of(0, 0), note: None, shown: true } }

fn serviceForm(now: Service): form.Form<Service> {
  form.over(now)
    |> form.ask(.name)
    |> form.ask(.minutes)
    |> form.ask(.price) |> form.help("In euros, such as 25.50.")
    |> form.ask(.note) |> form.lines(3)
}

fn page(status: Int, f: form.Form<Service>): Response {
  Response.html(status, ui.page("Add a service", ui.topBar(ui.bar("Acme")), ui.noHead(), form.show(f, "/services", "Add service")))
}

fn ask(): Response { page(200, serviceForm(blank())) }

fn add(req: Request): Response / {Db<services>, Random} {
  match form.read(serviceForm(blank()), req) {
    Ok(s) => { Table.put(services, Bytes.hex(Random.bytes(6)), s); Response.redirectWith(303, "/services") },
    Err(f) => page(422, f),
  }
}
```

To edit a row, start from it instead: `serviceForm(row)`.

- **A field's rules and label stand before it in its type**, in `#[..]`, so every form that asks for the field has them. Without a [form.label], people see the field's name in words: "Price", or "Last counted" for `lastCounted`.
- [form.field] takes a label and rules for one form alone: `form.field(f, .minutes, "Minutes", [form.between(5, 480)])`. Use it for a type that isn't yours.
- The fields are paths into the record, so a misspelt one, or a rule for another type, is an error when the code is saved.
- **What the form doesn't ask for can't be changed by whoever sends it.** `shown` stays as it was in the record given to [form.over], even if a request has a field of that name.
- The browser checks what it can (required, least, most, length) before it sends anything, and [form.read] checks all of it again.
- What someone types comes without the spaces around it.

## Fields

What a field looks like follows from its type:

| Type | In the browser | Left empty |
| --- | --- | --- |
| `Text`, `Int`, `std.Date`, `std.Dec` | a line, a number, a date, an amount | "Fill this in" |
| `Bool` | a checkbox | false |
| `Option` of one of these | the same | `None` |

[form.pick] asks for one of a few values, and accepts no other:

```text
form.pick(f, .role, "Role", [form.Choice { value: Member, label: "Member" }, form.Choice { value: Admin, label: "Admin" }])
```

A type of your own is a field once it says how it is written and read:

```text
use form.{Input}

impl Input<Email> {
  fn kind(_like: Option<Email>): Text { "email" }
  fn write(e: Email): Text { e.address }
  fn read(typed: Text): Result<Email, Text> { std.Option.okOr(Email.parse(typed), "Give an email address") }
}
```

## Rules

- For one field: [form.longest], [form.atLeast], [form.atMost], [form.between], and [form.must] for your own.
- About the record as a whole: `form.also(.end, "End after you start", fn(x) => x.end > x.start)` shows the message at that field.
- What only the app can know, after reading: `form.wrong(f, .name, "That name is taken")`, and draw the form again.

[form.problems] lists what is wrong, for tests and for an answer in JSON.

## Several in one page

[form.named] puts a name before the fields, so one `<form>` can ask for the same things for each day or each guest. Read each of them from the same request:

```text
let days = List.map(week, fn(d) => form.read(form.over(blankDay) |> form.named(d) |> form.ask(.opens), req));
```

The name goes to the fields that are added after it. [form.fields] draws the fields without the `<form>` around them, and [form.cells] only their inputs, for the cells of a table row. The [booking example](https://github.com/andrewvy/shadowlang/tree/main/examples/booking) asks for its opening hours that way.
