# shadowlang/resend

Sends [shadowlang/email](https://github.com/andrewvy/shadowlang/tree/main/libs/email) messages through [Resend](https://resend.com).

It reaches `https://api.resend.com` and nothing else, and an environment's grants say so.

## Install

```sh
shadow lib add shadowlang/resend --allow 'Net<https://api.resend.com>'
```

Verify your domain in Resend, make an API key, and store it as a secret of the environment that only this host may receive:

```sh
shadow secret set prod resend --for https://api.resend.com
```

## Sending

Wrap the code that sends mail in [resend.with]. Everything inside it can use `Email.send`:

```shadow
resend.with(Secrets.get("resend"), "hi@example.com", fn() => email.Email.send(email.message("ada@example.com", "Welcome", "Good to have you.")))
```

The route that does this performs `Net<resend.Api>` and, for the key, `Secrets`. The environment grants `Net<https://api.resend.com>` and `Secrets`.

## What to know

- A message with a key (`email.once`) is sent once in 24 hours, however often a job retries it.
- 429, 5xx and no answer come back as `TryLater`. Everything else is `Refused`, with Resend's own words.
- Attachments, tags, templates and scheduled sending aren't covered yet.
