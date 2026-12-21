#!/usr/bin/env bash
# Which Rust tests a pull request needs, as a cargo-nextest filterset (CI uses this; pushes to main
# always run every test).
#
#   scripts/ci-test-filter.sh <base commit> [<head commit>]
#
# Prints `all()` when the change can affect anything (Cargo files, the golden corpus, CI itself),
# `none()` when it touches nothing a test reads (README, CLAUDE.md, editors/), and otherwise
# `rdeps(=<crate>) | ...`: the tests of every crate the change touches and of every crate that
# depends on one. A file outside rust/ selects the crates whose code mentions its top-level folder
# as a path (`join("hub")`, `../examples/`, `"docs/...`), which over-selects rather than misses.
set -euo pipefail
BASE=${1:?usage: scripts/ci-test-filter.sh <base commit> [<head commit>]}
HEAD=${2:-HEAD}
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

declare -A crates=()
all=""
while IFS= read -r f; do
  case "$f" in
    rust/Cargo.toml|rust/Cargo.lock|rust/corpus/*|rust/.config/*|.github/*|scripts/ci-*) all=1 ;;
    rust/crates/*) c=${f#rust/crates/}; crates[${c%%/*}]=1 ;;
    rust/*) ;;  # rust/README.md and the like
    *)
      top=${f%%/*}
      # shellcheck disable=SC2016  # a sed program, not shell
      while IFS= read -r c; do [ -n "$c" ] && crates[$c]=1; done < <(
        grep -rlE "(join\\(\"|\\.\\./|\")$(printf '%s' "$top" | sed 's/[.[\*^$()+?{|]/\\&/g')([/\"])" rust/crates --include=*.rs 2>/dev/null |
          cut -d/ -f3 | sort -u)
      ;;
  esac
done < <(git diff --name-only "$BASE"..."$HEAD")

if [ -n "$all" ]; then echo "all()"; exit 0; fi
if [ ${#crates[@]} -eq 0 ]; then echo "none()"; exit 0; fi
expr=""
for c in $(printf '%s\n' "${!crates[@]}" | sort); do
  [ -d "rust/crates/$c" ] || continue
  expr+="${expr:+ | }rdeps(=$c)"
done
echo "${expr:-none()}"
