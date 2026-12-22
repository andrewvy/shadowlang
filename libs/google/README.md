# shadowlang/google

Signing in with Google, for [shadowlang/accounts](https://github.com/andrewvy/shadowlang/blob/main/libs/accounts/README.md) and [shadowlang/oauth](https://github.com/andrewvy/shadowlang/blob/main/libs/oauth/README.md).

## Install

```sh
shadow lib add shadowlang/google --allow 'Net<https://oauth2.googleapis.com>,Clock,Random'
```

In the [Google Cloud console](https://console.cloud.google.com/auth/clients), make an OAuth client of the type "Web application". With accounts, its redirect URIs are `https://acme.example/account/with/google/back` and, for your own machine, `http://localhost:8080/account/with/google/back`. Then keep its secret in the environment:

```sh
shadow secret set prod google --for https://oauth2.googleapis.com < secret.txt
```

## In an app

```text
accounts.Setup { services: [google.service("123-abc.apps.googleusercontent.com", Secrets.get("google"))], ..setup }
```

[google.workspace] lets in only the people of one Google Workspace domain, for a tool of your own company.

Google runs the mailboxes at gmail.com and those of Workspace domains, so it proves those addresses. An address elsewhere it checked once, when the account was made.
