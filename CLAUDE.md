# Working in this repository

- Run Shadowlang with `bin/shadow` (`bin\shadow.cmd` on Windows), not `cargo run` or a
  fresh `cargo build`. When `rust/` has no local changes it downloads the release built from
  exactly this `rust/` folder (`scripts/fetch-shadow.sh`, needs a signed-in `gh`), so
  nothing compiles. It builds from source only when `rust/` has local changes or no release
  has it. `scripts/fetch-shadow.sh [<commit>]` prints the binary's path.
- Pushes to main build no binaries. When you or someone else needs one of what is on main (a Hub
  change that pins it, a benchmark, a fix for people who installed it), run the Release action; you
  don't need to ask: `gh api -X POST
  repos/andrewvy/shadowlang/actions/workflows/release.yml/dispatches -f ref=main`. It tags main's
  newest commit, and the Linux binary can be fetched some minutes later (rust/README.md, "Releases").
- If you only change `.shd` code or docs, you never need to compile Rust.
- If you change Rust, run only the tests of the crates you touch (`cargo test -p <crate>`;
  `rust/README.md`, "Fast edit, build, test") and let CI run the rest: it tests every pull
  request. CI fails on any compiler warning, clippy lint
  or unformatted code, so run `cargo fmt --all` and `cargo clippy -p <crate> --all-targets`.
  New integration tests go in `tests/it/` (listed in its `main.rs`), not as new files next to
  it, unless they change process-wide state.
- Commits and pull request titles follow Conventional Commits (`feat:`, `fix:`, `docs:`,
  `refactor:`, `test:`, `ci:`, `chore:` ..., optional scope, `!` for a breaking change; see
  CONTRIBUTING.md). CI checks both. Commits are authored as "Andrew Vy <andrew@andrewvy.com>".
- This repository is public and MIT licensed. The Shadow Hub service is not part of it: never add
  Hub code, deploy files, hostnames or credentials here. (One hostname is fine: the central Hub's,
  `https://shadowlang-hub.fly.dev`, which has the public library registry. The guides use it; running
  a Hub of one's own is only for the guide's chapter about that.)
- Landing a pull request: if CI is green on its head commit
  (`gh api repos/andrewvy/shadowlang/commits/<head sha>/check-runs`), squash-merge it with its
  Conventional Commits title (`gh api -X PUT repos/andrewvy/shadowlang/pulls/<n>/merge -f
  merge_method=squash -f commit_title="<title> (#<n>)"`) without running
  the Rust suite locally: CI tested the PR merged with main as of that run, and main's CI runs
  every test again after the push. Run tests yourself only for conflicts you resolved by hand,
  limited to the crates you touched (`cargo test -p <crate>`).
