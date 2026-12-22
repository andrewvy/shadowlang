# shadowlang/passkeys

Passkeys (WebAuthn Level 3): what a site asks a browser for, and the checks of what it answers.

It is pure: the same input gives the same answer, there is nothing to allow, and it has no tables. The app keeps the passkeys, the challenges and the sessions.

## Install

```sh
shadow lib add shadowlang/passkeys
```

## How it fits together

A form with the `live-passkey` attribute does the browser's side. Making a passkey and signing in both take two requests:

1. **Begin.** The app makes a random challenge, keeps it for a few minutes, and answers with [passkeys.creationOptions] or [passkeys.requestOptions].
2. **Finish.** The browser posts its answer. [passkeys.clientChallenge] says which challenge it signed, so the app can find that one and use it up. Then [passkeys.verifyRegistration] gives a [passkeys.Credential] to keep, or [passkeys.verifyAssertion] says who signed in.

One [passkeys.Policy] describes the site for all of them:

```shadow
passkeys.policy("example.com", ["https://example.com"]).userVerification == passkeys.Preferred
```

## What the app must do

- **Use each challenge once.** Delete it when an answer arrives, before checking the answer.
- **Keep the sign count.** Save the one that [passkeys.verifyAssertion] gives. A count that goes backwards is refused, because the key may have been copied.
- **Ask for a PIN or fingerprint where it matters.** With `userVerification: Required`, an answer without one is refused. The default accepts it and says so in `userVerified`.
- **Keep refusals to yourself.** [passkeys.describe] is for the log.

New passkeys are offered post-quantum algorithms first (ML-DSA), then the ones every device has.
