# shadowlang/github

Signing in with GitHub, for [shadowlang/accounts](https://github.com/andrewvy/shadowlang/blob/main/libs/accounts/README.md) and [shadowlang/oauth](https://github.com/andrewvy/shadowlang/blob/main/libs/oauth/README.md).

## Install

```sh
shadow lib add shadowlang/github --allow 'Net<https://github.com>,Net<https://api.github.com>,Clock,Random'
```

In GitHub's settings, make an [OAuth app](https://github.com/settings/developers). With accounts, its callback URL is `https://acme.example/account/with/github/back`. Make a second one for your own machine, with `http://localhost:8080/account/with/github/back`. Then keep its secret in the environment:

```sh
shadow secret set prod github --for https://github.com < secret.txt
```

## In an app

```text
accounts.Setup { services: [github.service("Ov23abc", Secrets.get("github"))], ..setup }
```

People come with the main address of their GitHub account, if GitHub has checked it. GitHub runs no mailboxes, so someone whose address already has an account in your app is sent a code by mail, the first time.
