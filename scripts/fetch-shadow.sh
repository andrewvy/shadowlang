#!/usr/bin/env bash
# Fetch the released `shadow` binary for a commit, instead of compiling it.
#
#   scripts/fetch-shadow.sh [<commit>]     # default HEAD; prints the binary's path
#   scripts/fetch-shadow.sh --check --target <triple> [<commit>]   # CI: is there a good build?
#   scripts/fetch-shadow.sh --target x86_64-unknown-linux-gnu --out <file> [<commit>]
#                                          # write it to <file> (for example the Linux binary
#                                          # for a container image, from any machine)
#
# The Release action (.github/workflows/release.yml, which anyone who can push may run) builds shadow
# for Linux (x86_64 and ARM64), Windows x86_64 and macOS on Apple Silicon, from main. The binary depends on nothing
# outside rust/, so a commit uses the release whose rust/ folder is the same, on any branch: each
# binary's label has the git tree hash of the rust/ it was built from. (Until 0.6.0-pre.1 CI built
# every push to main, as the release shadow-<first 16 hex digits of that hash>.)
#
# Before a binary is used it must check out against its own run on main, which anyone with a write
# token could not fake: the asset was uploaded by github-actions[bot], its label names a run of
# release.yml on main (never a branch's), and that run's successful "Build <target>" job printed,
# in the log GitHub keeps for it, this exact rust/ tree and the binary's SHA-256. So a release
# made by hand, or by a branch's edited copy of the workflow, is refused, and so is a real build
# of another rust/ tree. (Whoever can push to main can still publish anything.)
#
# The binary is kept in a cache folder shared by every checkout and worktree:
#   $SHADOW_BIN_CACHE, else %LOCALAPPDATA%\shadowlang\bin on Windows, else ~/.cache/shadowlang/bin
#
# Needs git and an authenticated gh. Exits 1, printing why on stderr, when no release has the
# commit's rust/. bin/shadow calls this and falls back to cargo build.
set -euo pipefail

REPO="${SHADOW_REPO:-andrewvy/shadowlang}"
QUIET=""
CHECK=""
OUT=""
REV="HEAD"
triple=""
while [ $# -gt 0 ]; do
  case "$1" in
    -q|--quiet) QUIET=1 ;;
    --check) CHECK=1 ;;
    --target) triple="$2"; shift ;;
    --out) OUT="$2"; shift ;;
    -h|--help) sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) REV="$1" ;;
  esac
  shift
done
say() { [ -n "$QUIET" ] || echo "fetch-shadow: $*" >&2; }

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tree="$(git -C "$ROOT" rev-parse --verify --quiet "$REV:rust" 2>/dev/null)" || { say "no rust/ folder at $REV"; exit 1; }
key="${tree:0:16}"

if [ -z "$triple" ]; then
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64) triple="x86_64-unknown-linux-gnu" ;;
    Linux-aarch64) triple="aarch64-unknown-linux-gnu" ;;
    MINGW*-x86_64|MSYS*-x86_64|CYGWIN*-x86_64) triple="x86_64-pc-windows-msvc" ;;
    Darwin-arm64) triple="aarch64-apple-darwin" ;;
    *) say "no prebuilt binary for $(uname -s) $(uname -m)"; exit 1 ;;
  esac
fi
exe="shadow"; [[ "$triple" == *windows* ]] && exe="shadow.exe"
name="shadow-$triple"
asset="$name.gz"

if [ -n "${SHADOW_BIN_CACHE:-}" ]; then cache="$SHADOW_BIN_CACHE"
elif [ -n "${LOCALAPPDATA:-}" ] && command -v cygpath >/dev/null; then cache="$(cygpath -u "$LOCALAPPDATA")/shadowlang/bin"
else cache="${XDG_CACHE_HOME:-$HOME/.cache}/shadowlang/bin"; fi
dest="$cache/$key/$exe"

# A cached binary was checked when it was fetched.
if [ -n "$OUT" ] && [ -x "$dest" ]; then cp "$dest" "$OUT"; chmod +x "$OUT"; echo "$OUT"; exit 0; fi
if [ -z "$CHECK$OUT" ] && [ -x "$dest" ]; then echo "$dest"; exit 0; fi

# bin/shadow (--quiet) asks at every command: that no release has this rust/ is good for 5 minutes.
none="$cache/$key.none"
if [ -n "$QUIET" ] && [ -n "$(find "$none" -mmin -5 2>/dev/null)" ]; then exit 1; fi

command -v gh >/dev/null || { say "gh is not installed, so the prebuilt binary can't be fetched"; exit 1; }
if ! gh api "repos/$REPO" --silent >/dev/null 2>&1; then
  say "gh can't read $REPO: sign in as an account that can (gh auth login, or gh auth switch), or set GH_TOKEN"
  exit 1
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
err() { head -c 200 "$tmp/err" | tr '\n' ' '; }

# REST only (gh api): GraphQL, which `gh release download` uses, is blocked in cloud sessions.
fields='"\(.id) \($r.author.login) \(.uploader.login) \($r.tag_name) \(.label)"'
line=""
for page in 1 2 3 4 5 6 7 8 9 10; do
  found="$(gh api "repos/$REPO/releases?per_page=100&page=$page" \
    -q '(.[] | . as $r | .assets[] | select(.name == "'"$asset"'" and (.label // "" | endswith(" rust '"$key"'"))) | '"$fields"'), "releases \(length)"' 2>"$tmp/err")" \
    || { say "can't list the releases of $REPO ($(err))"; exit 1; }
  line="$(grep -v '^releases ' <<<"$found" | head -1)" || true
  if [ -n "$line" ] || [ "$(tail -1 <<<"$found")" != "releases 100" ]; then break; fi
done
if [ -z "$line" ]; then
  line="$(gh api "repos/$REPO/releases/tags/shadow-$key" \
    -q '. as $r | .assets[] | select(.name == "'"$asset"'") | '"$fields" 2>/dev/null)" || line=""
fi
if [ -z "$line" ]; then
  mkdir -p "$cache" && touch "$none"
  say "no release has rust/ $key for $triple (yet): run the Release action on main to make one"
  exit 1
fi
rm -f "$none"
read -r id author uploader tag label <<<"$line"
if [ "$author $uploader" != "github-actions[bot] github-actions[bot]" ]; then
  say "refusing $tag/$asset: not uploaded by CI ($author, $uploader)"; exit 1
fi
[[ "$label" =~ ^run\ ([0-9]+) ]] || { say "refusing $tag/$asset: its label names no CI run ($label)"; exit 1; }
run="${BASH_REMATCH[1]}"

# The run must be main's own: the Release action started on main, or (older builds) main's CI. Never
# a pull request's or a branch's run, which use their own copy of the workflow.
# shellcheck disable=SC2016
where="$(gh api "repos/$REPO/actions/runs/$run" -q '"\(.event) \(.head_branch) \(.path) \(.repository.full_name)"' 2>"$tmp/err")" \
  || { say "can't read CI run $run ($(err))"; exit 1; }
case "$where" in
  "workflow_dispatch main .github/workflows/release.yml $REPO") ;;
  "push main .github/workflows/ci.yml $REPO"|"schedule main .github/workflows/ci.yml $REPO"|"workflow_dispatch main .github/workflows/ci.yml $REPO") ;;
  *) say "refusing $tag/$asset: run $run is not main's own CI ($where)"; exit 1 ;;
esac

gh api -H "Accept: application/octet-stream" "repos/$REPO/releases/assets/$id" > "$tmp/$asset" 2>"$tmp/err" \
  || { say "downloading $asset failed: $(err)"; exit 1; }
gzip -dc "$tmp/$asset" > "$tmp/$exe"
sum="$( (sha256sum "$tmp/$exe" 2>/dev/null || shasum -a 256 "$tmp/$exe") | cut -d' ' -f1)"

# ...and its "Build <triple>" job must have printed this tree and this hash in its log.
want="shadow-build tree=$tree file=$name sha256=$sum"
jobs="$(gh api "repos/$REPO/actions/runs/$run/jobs?filter=all&per_page=100" \
  -q '.jobs[] | select(.name == "Build '"$triple"'" and .conclusion == "success") | .id' 2>"$tmp/err")" \
  || { say "can't list the jobs of CI run $run ($(err))"; exit 1; }
# Build logs hold terminal colour codes, which newer gh refuses to print without this flag.
esc=""; case "$(gh api --help 2>&1)" in *--allow-escape-sequences*) esc="--allow-escape-sequences" ;; esac
ok=""
for job in $jobs; do
  # GitHub can take a minute to make a finished job's log readable.
  for wait in 0 10 20 30; do
    sleep "$wait"
    if gh api $esc "repos/$REPO/actions/jobs/$job/logs" > "$tmp/log" 2>"$tmp/err"; then : > "$tmp/err"; break; fi
    : > "$tmp/log"
  done
  if grep -qF " $want" "$tmp/log"; then ok=1; break; fi
done
if [ -z "$ok" ]; then
  why=""; [ -s "$tmp/err" ] && why=" (reading job $job's log failed: $(err))"
  say "refusing $tag/$asset: CI run $run's build log does not show rust/ $tree with sha256 $sum$why"; exit 1
fi

if [ -n "$CHECK" ]; then say "$tag/$asset checks out against CI run $run"; exit 0; fi
chmod +x "$tmp/$exe"
if [ -n "$OUT" ]; then
  mv -f "$tmp/$exe" "$OUT"
  say "fetched $tag for rust/ $key ($triple, CI run $run) into $OUT"
  echo "$OUT"; exit 0
fi
mkdir -p "$cache/$key"
mv -f "$tmp/$exe" "$dest"
say "fetched $tag for rust/ $key ($triple, CI run $run) into $dest"
echo "$dest"
