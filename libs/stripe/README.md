# shadowlang/stripe

Takes payments and runs subscriptions through [Stripe](https://docs.stripe.com/api): its checkout page, its billing page, refunds, and the events it reports.

Card numbers never reach your app. The library reaches `https://api.stripe.com` and nothing else, and an environment's grants say so.

## Install

```sh
shadow lib add shadowlang/stripe --allow 'Net<https://api.stripe.com>,Secrets,Clock'
shadow secret set prod stripe --for https://api.stripe.com
shadow secret set prod stripeEvents --for signing
```

The first secret is an API key. A restricted key that may only do what your app needs is safer than the account's secret key. The second is the signing secret (`whsec_...`) of the event destination that you make in Stripe's Workbench. Choose the thin payload there.

## Taking a payment

Wrap the code that asks Stripe in [stripe.with], open a checkout page, and send the buyer to it:

```text
use stripe.{Stripe}

fn shop.buy(order: Text): Response / {Stripe} {
  let page = stripe.buy(order, [stripe.costing("Mug", 1250, "eur", 2)], "https://example.com/thanks") |> stripe.withBack("https://example.com/cart");
  match stripe.checkout(page) {
    Ok(s) => stripe.go(Option.withDefault(s.url, "/cart")),
    Err(p) => Response.text(502, "Paying doesn't work right now"),
  }
}
```

Use [stripe.go] rather than a redirect. A page's security policy keeps its forms on its own site, so in Chrome a form that ends in a redirect to Stripe does nothing at all.

If you hold something while the buyer pays, such as a seat, close the page before you let go of it: [stripe.openUntil] takes 30 minutes to 24 hours from now.

[stripe.subscribe] does the same for a subscription, with prices from your account ([stripe.priced]). [stripe.billing] opens the page where a customer changes their card or cancels.

## Knowing that it is paid

Anyone can open your thank-you page, so go by what Stripe says. It calls a route of yours when something happens:

```text
fn shop.events(req: Request): Response / {Net<stripe.Api>, Secrets, Clock, Jobs} {
  match stripe.event(Secrets.get("stripeEvents"), req) {
    Ok(e) => { let _job = Jobs.enqueue(shop.happened, e.about); Response.text(200, "") },
    Err(why) => Response.text(400, why),
  }
}
```

[stripe.event] passes only what Stripe signed in the last five minutes. Events come more than once and out of order, so don't act on the event itself. Read what it is about with [stripe.session] or [stripe.subscription], and write down what is true now. That is right however often it happens.

The `ref` that you gave the checkout comes back on both, to find your own order or user by.

Listen for `checkout.session.completed` and `checkout.session.async_payment_succeeded` for payments, and `customer.subscription.updated` and `customer.subscription.deleted` for subscriptions.

## Tests

[stripe.scripted] answers in place of Stripe, and [stripe.signed] makes a request that your event route takes for Stripe's:

```shadow
stripe.scripted([Ok(Json.object(["id", "payment_status"], [Json.from("cs_1"), Json.from("paid")]))], fn() => stripe.session("cs_1")).calls != []
```

## What to know

- Amounts are whole numbers of the currency's smallest unit: 1250 is 12.50 euros, and 1250 yen.
- 409, 429, 5xx and no answer come back as `TryLater`. Everything else is `Refused`, with Stripe's own words.
- [stripe.read] and [stripe.change] reach the rest of Stripe's API.
- It asks for Stripe's API version `2026-12-16.endive`, whatever your account's default is.
