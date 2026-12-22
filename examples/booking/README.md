# Booking

A shop that takes bookings, in one file, [`booking.shd`](booking.shd): people pick a service and a free time, sign in, pay and get a mail. The owner sees who is coming, and sets services and opening hours.

Most of it is libraries:

| Library | What it does here |
| --- | --- |
| [accounts](../../libs/accounts/README.md) | Signing in with a code or a passkey, and `accounts.signedIn` in front of the pages that need it |
| [ui](../../libs/ui/README.md), [parts](../../libs/parts/README.md) | The pages, and changing the day without loading the page again |
| [form](../../libs/form/README.md) | The owner's forms: adding a service, and the opening hours, one row for each day |
| [access](../../libs/access/README.md) | Who may see and cancel a booking, asked by the pages and the routes |
| [db](../../libs/db/README.md) | Which bookings touch a stretch of time |
| [tzdata](../../libs/tzdata/README.md), format (`shadow doc format` once pinned) | The shop's own clock, dates and prices |
| [stripe](../../libs/stripe/README.md) | The page where people pay, and refunds |
| [email](../../libs/email/README.md), [resend](../../libs/resend/README.md) | Mail |

Things worth a look:

- **Two people never get the same time.** `booking.hold` looks and writes in one transaction.
- **Paying takes a while.** A time is held for 35 minutes, and Stripe's page closes after 31. If money still arrives for a time that is gone, it goes back.
- **Stripe's event only says that something happened.** `booking.happened` asks Stripe what is true now, so it may run twice or late.
- **Mail and refunds are jobs**, queued in the transaction that made them necessary. A job that answers `Err` is tried again.
- **Clocks change.** `booking.times` skips the hour that a day in March doesn't have.

## Run it

In an empty folder:

```sh
shadow init
export SHADOW_REGISTRY=https://shadowlang-hub.fly.dev/r/public
for lib in ui form access format parts db tzdata; do shadow lib add shadowlang/$lib; done
shadow lib add shadowlang/resend --allow 'Net<https://api.resend.com>'
shadow lib add shadowlang/stripe --allow 'Net<https://api.stripe.com>,Secrets,Clock'
shadow lib add shadowlang/accounts --allow 'Clock,Log,Random,RateLimit,Test'
shadow edit <this repository>/examples/booking/booking.shd --intent "booking app"
shadow env set dev --router booking.router --schedule 'tidy=every 6 hours=accounts.tidy' \
  --grant 'Db,Db<shadowlang/accounts.*>,Jobs,Clock,Random,RateLimit,Config,Log,Secrets,Net<https://api.resend.com>,Net<https://api.stripe.com>'
shadow promote
shadow serve
```

Open http://localhost:8080/shop and sign in as `owner@example.com`. Nothing is sent from your own machine: the mail with the code is at http://localhost:8080/mailbox. Set the opening hours, add a service, and book it as someone else in another browser. People pay when they come, until you set up Stripe.

`shadow test` runs its tests, which need no accounts anywhere.

## Settings

| `--config` | Means | Without it |
| --- | --- | --- |
| `publicUrl` | The address people open it at | `http://localhost:8080` |
| `shopName`, `zone`, `currency` | The shop's name, time zone and money | `Northside Cuts`, `Europe/Oslo`, `EUR` |
| `owner` | Who may see `/shop`, by email address | `owner@example.com` |
| `mailFrom` | Sends mail through Resend from this address, with the secret `resend` | Mail is kept at `/mailbox`, on `localhost` only |
| `pay=yes` | People pay with Stripe, with the secrets `stripe` and `stripeEvents` | They pay when they come |

Point an event destination in Stripe at `/stripe`, with the thin payload, for `checkout.session.completed` and `checkout.session.async_payment_succeeded`.
