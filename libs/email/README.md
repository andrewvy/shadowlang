# shadowlang/email

A message, the effect that sends it, and an outbox for tests.

An app says what to send and never who delivers it. One line at the edge of the app picks a provider's library, and only that library can reach the provider.

## Install

Add the provider you use. It brings this library along:

```sh
shadow lib add shadowlang/resend --allow 'Net<https://api.resend.com>'
```

This library is pure: no effects to allow, no tables.

## Sending

[email.message] is a plain text message, and [email.withHtml] adds an HTML version. The code that sends performs `Email`:

```text
use email.{Email}

fn members.welcome(address: Text): Bool / {Email} {
  let m = email.message(address, "Welcome", "Good to have you.") |> email.withHtml(<p>Good to have you.</p>);
  match Email.send(m) { Ok(_) => true, Err(_) => false }
}

fn members.join(req: Request): Response / {Net<resend.Api>, Secrets} {
  let address = Option.withDefault(Request.form(req, "email"), "");
  let sent = resend.with(Secrets.get("resend"), "hi@example.com", fn() => members.welcome(address));
  Response.text(if sent { 200 } else { 502 }, "")
}
```

A message is plain data, so a job can carry it and the person doesn't wait for the provider. A job may run twice: name the message with [email.once], and a provider that keeps such keys sends it once.

## When it isn't taken

`send` gives the provider's id for the message, or a [email.Problem]. `Refused` won't get better by trying again; `TryLater` might, and [email.canRetry] tells them apart. An address that isn't exactly one is refused before it leaves, so what a stranger typed can't add recipients:

```shadow
email.wrongWith(email.message("ada@example.com, bo@example.com", "Hi", "")) == Some("something that isn't exactly one address")
```

Mail is personal data, and so is what a provider says of it, which may repeat an address. So neither can be logged by accident, and a function that gives back what `send` answered says so in its type: `Result<Text, email.Problem> @Personal`. Log [email.canRetry] instead.

## Testing

[email.outbox] runs code and keeps its mail, and [email.failing] is a provider that takes nothing:

```shadow
let ran = email.outbox(fn() => email.Email.send(email.message("ada@example.com", "Welcome", "Hi")));
List.map(ran.sent, fn(m) => m.to) == [["ada@example.com"]]
```

## Writing a provider

A provider is a function that handles `Email`. [shadowlang/resend](https://github.com/andrewvy/shadowlang/blob/main/libs/resend/resend.shd) is under 100 lines: ask [email.wrongWith] first, send the request to one named origin, and turn the answer into an id or a [email.Problem].
