# Library sources for tests

Copies of `shadowlang/db`, `passkeys` and `assets`, for the Rust tests and benchmarks that build on them
without a network. The libraries live in their projects on the Hub ([libs/README.md](../../libs/README.md));
these copies change only when a change to the language needs it. `libs/test.sh` tests the real releases.
