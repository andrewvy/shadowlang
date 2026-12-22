#!/bin/bash
# Build each blessed library in a fresh workspace, in dependency order, run its tests, publish
# it to a throwaway registry, and pin it in the next library that needs it. Then the apps in
# libs/example and examples/booking pin them and run their own tests.
#   libs/test.sh                  # uses rust/target/release/shadow
#   SHADOW=shadow libs/test.sh    # any other build
set -e
# A glob that matches nothing is no file (a library without docs/ or a README).
shopt -s nullglob
HERE=$(cd "$(dirname "$0")" && pwd)
S=${SHADOW:-$HERE/../rust/target/release/shadow}
ROOT=$(mktemp -d)
export SHADOW_REGISTRY=$ROOT/registry
mkdir -p $SHADOW_REGISTRY
# name deps... ; order matters
LIBS=(
  "db:"
  "css:"
  "ui:css"
  "form:ui"
  "records:db,form,ui"
  "access:"
  "highlight:css"
  "markdown:css"
  "assets:"
  "passkeys:"
  "format:"
  "parts:"
  "tzdata:"
  "email:"
  "resend:email"
  "postmark:email"
  "ai:"
  "anthropic:ai"
  "stripe:"
  "oauth:"
  "google:oauth"
  "github:oauth"
  "accounts:email,passkeys,ui,oauth"
  "token:db"
)
fail=0
for entry in "${LIBS[@]}"; do
  name=${entry%%:*}; deps=${entry#*:}
  [ -d $HERE/$name ] || continue
  W=$ROOT/$name; mkdir -p $W; cd $W
  $S init >/dev/null 2>&1
  for d in ${deps//,/ }; do
    case $d in oauth) allow='Clock,Random' ;; *) allow= ;; esac
    $S lib add shadowlang/$d ${allow:+--allow "$allow"} >/dev/null
  done
  # Named first, so its docs' examples write its names as its users do (css.px(4)).
  $S lib name shadowlang/$name >/dev/null
  # Its code, then its docs (the guides, then the README that links them): one edit per file,
  # in this order, in one `shadow edit`.
  files=($HERE/$name/*.shd $HERE/$name/docs/*.md $HERE/$name/README.md)
  out=$($S edit "${files[@]}" 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -${LINES_PER:-30}; echo "EDIT FAILED: $name"; exit 1; }
  res=$($S test 2>&1) || true
  pass=$(echo "$res" | grep -c '^✓' || true); bad=$(echo "$res" | grep -v '^✓' | grep -c . || true)
  echo "$name: $pass tests pass$( [ $bad -gt 0 ] && echo ", $bad failing" )"
  [ $bad -gt 0 ] && { echo "$res" | grep -v '^✓'; fail=1; }
  $S lib publish shadowlang/$name 0.1.0 | head -2 | sed 's/^/  /'
done
# An app that uses them, in a workspace of its own: $1 is its name, $2 its folder, then the
# libraries it adds. What an app allows a library is the same everywhere.
app() {
  local name=$1 dir=$2; shift 2
  [ -d $dir ] || return 0
  W=$ROOT/$name; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
  for d in "$@"; do
    [ -d $HERE/$d ] || continue
    case $d in
      # css comes with ui (its API uses css types), email with resend and ai with anthropic.
      resend) allow='Net<https://api.resend.com>' ;;
      anthropic) allow='Net<https://api.anthropic.com>' ;;
      stripe) allow='Net<https://api.stripe.com>,Secrets,Clock' ;;
      token) allow='Clock,Random' ;;
      google) allow='Net<https://oauth2.googleapis.com>,Clock,Random' ;;
      github) allow='Net<https://github.com>,Net<https://api.github.com>,Clock,Random' ;;
      accounts) allow='Clock,Log,Random,RateLimit,Test' ;;
      *) allow= ;;
    esac
    $S lib add shadowlang/$d ${allow:+--allow "$allow"} | grep "^also" | sed "s/^/  /" || true
  done
  files=($dir/*.shd)
  out=$($S edit "${files[@]}" 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -30; echo "EDIT FAILED: $name"; exit 1; }
  res=$($S test 2>&1) || true
  echo "$name: $(echo "$res" | grep -c '^✓') tests pass"
  echo "$res" | grep -v '^✓' && fail=1
  return 0
}
app example $HERE/example ui form highlight markdown format parts db token records resend anthropic stripe google github accounts
app booking $HERE/../examples/booking ui form access format parts db tzdata resend stripe accounts
echo "workspaces: $ROOT"
exit $fail
