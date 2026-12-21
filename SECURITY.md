# Security policy

Shadowlang is a prototype, and only the latest commit on `main` is supported.

## Reporting a vulnerability

Please do **not** open a public issue for a security problem. Report it privately through
GitHub's [private vulnerability reporting](https://github.com/andrewvy/shadowlang/security/advisories/new)
("Report a vulnerability" on the repository's Security tab).

Include what you found, how to reproduce it, and what an attacker could do with it. We will
acknowledge your report, keep you updated while we work on a fix, and credit you in the advisory
unless you would rather stay anonymous.

Areas where reports are especially valuable: the effect and permission checks, environment
records and the trust log (signatures, approvals, rollback protection), passkey and
security-key handling, the store service's write checks, and escaping in `Html`.
