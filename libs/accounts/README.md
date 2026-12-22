# shadowlang/accounts

People who sign in to an app, with a code sent by email, a passkey, or their account at Google, GitHub or another service. No passwords.

It brings its own tables and its own pages: signing in and up, and an account page with someone's name, passkeys, other ways to sign in and the browsers they are signed in on. An app says how mail goes out and which of its routes need someone signed in.

## Install

```sh
shadow lib add shadowlang/accounts --allow 'Clock,Log,Random,RateLimit,Test'
shadow lib add shadowlang/resend --allow 'Net<https://api.resend.com>'
shadow env set dev --grant 'Db<shadowlang/accounts.*>,Clock,Log,Random,RateLimit,Config,Secrets,Net<https://api.resend.com>' \
  --schedule 'tidy=every 6 hours=accounts.tidy'
```

`Test` is for [accounts.asUser], which only tests can call: no environment grants it. The schedule clears away old sessions and codes.

## In an app

Two guards do it. One gives the library its [accounts.Setup], and [accounts.signedIn] gives your own routes the person who is signed in:

```text
fn app.mail(m: email.Message @Personal): Result<Text, email.Problem> @Personal / {Net<resend.Api>, Secrets} {
  resend.with(Secrets.get("resend"), "hi@acme.example", fn() => email.Email.send(m))
}

fn app.accounts(_req: Request): Result<accounts.Setup<{Net<resend.Api>, Secrets}>, HttpError> / {Config} {
  Ok(accounts.setup("Acme", Option.withDefault(Config.get("publicUrl"), "http://localhost:8080"), app.mail))
}

fn app.home(me: accounts.User, _req: Request): Response { Response.ok("Hello, ${me.name}") }

fn app.router(): Router {
  Router.routes([
    Route.with(app.accounts, accounts.routes()),
    Route.with(accounts.signedIn, Router.routes([Route.get("/", app.home)])),
  ])
}
```

A page sends whoever isn't signed in to `/account/signin` and brings them back; any other request is answered 401. On a page that anyone may see, [accounts.who] says who is there, if anyone.

The second argument of [accounts.setup] is the address people open the app at. Passkeys belong to it, and forms from anywhere else are refused, so it has to be right: `http://localhost:8080` on your own machine, `https://acme.example` when it is live.

## Other services

`services` in the setup puts "Continue with Google" and the like on the sign-in page, and lets people add them to the account they have:

```text
accounts.Setup {
  services: [google.service("123-abc.apps.googleusercontent.com", Secrets.get("google")), github.service("Ov23abc", Secrets.get("github"))],
  ..accounts.setup("Acme", origin, app.mail)
}
```

The setup's type then names what they reach too: `accounts.Setup<{Net<google.Api>, Net<github.Site>, Net<github.Api>, Net<resend.Api>, Secrets}>`. Each service has to know where people come back to, which is `/account/with/google/back` on your site for Google. The README of [google](https://github.com/andrewvy/shadowlang/blob/main/libs/google/README.md) and of [github](https://github.com/andrewvy/shadowlang/blob/main/libs/github/README.md) says where to put that, and [oauth](https://github.com/andrewvy/shadowlang/blob/main/libs/oauth/README.md) how to describe a service of your own.

## Who may sign up

Anyone, unless the setup says `Invited`, with the addresses that need no invitation, such as your own:

```text
accounts.Setup { who: accounts.Invited(["ada@acme.example"]), ..accounts.setup("Acme", origin, app.mail) }
```

Everyone else needs [accounts.invite], which sends them a mail, or [accounts.allow], which doesn't. Call them from a route of yours that only the right people reach.

## Your own data about people

[accounts.users] is a table like yours, by id. Keep a [accounts.User]'s `id` in your rows, since the address may change one day. The address is `@Personal`, so it can't end up in a log, and a function that puts it in a page says so in its type.

[accounts.remove] deletes an account with its passkeys and sessions. What your tables say about that person is yours to delete.

## Your own pages

The pages are made of [shadowlang/ui](https://github.com/andrewvy/shadowlang/blob/main/libs/ui/README.md). `page` in the setup puts them in your own frame, with your bar and theme:

```text
accounts.Setup { page: fn(title, body) => ui.pageWith(app.theme(), [], title, app.bar(), ui.noHead(), body), ..accounts.setup("Acme", origin, app.mail) }
```

## Testing

[accounts.asUser] is a request from someone who is signed in:

```text
test homeSaysHello {
  let res = Router.handle(app.router(), accounts.asUser(Request.new("GET", "/", ""), "ada@example.com"));
  Response.body(res) == "Hello, ada"
}
```

## How it keeps accounts safe

- **Codes.** Eight digits that work once, for 10 minutes, in the browser that asked, with five tries. An address gets five mails an hour.
- **Nobody learns who has an account.** Every address gets the same answer and a mail.
- **Sessions.** The cookie holds a random token, and the table only its hash. A session ends after 30 days unused, or a year.
- **Other services.** An account is tied to someone's id at the service, never to an address that can change. A service that runs the mailbox, as Google does for Gmail, proves the address. Any other checked it once: that starts an account, but getting into one that is there takes a code by mail, the first time. When someone first proves by code an address that only such a service had vouched for, every way in from before ends, passkeys too.
- **Passkeys.** Each challenge is used once. Whoever has an account is told by mail when a passkey or a service is added to it.

Behind a proxy, start the server with `--client-ip-header`: tries are also counted by network address, and without it everyone shares one.

Someone who keeps asking for codes to another person's address can use up its five mails, and that person has to wait or use a passkey. Changing one's address isn't there yet.
