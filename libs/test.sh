#!/bin/bash
# Build each blessed library in a fresh workspace, in dependency order, run its tests, publish
# it to a throwaway registry, and pin it in the next library that needs it. Then the apps in
# libs/example and examples/booking pin them and run their own tests.
#
# A library listed in libs/published lives in a project on a Hub, not here. Its release, named
# there by version and hash, is downloaded from the Hub's public registry (or the one
# SHADOW_LIBS_REGISTRY names), checked definition by definition with this build, and its own tests
# run. With SHADOW_LIBS_REGISTRY= (empty, to work offline) these libraries, and the apps that need
# them, are skipped.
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
FROM=${SHADOW_LIBS_REGISTRY-https://shadowlang-hub.fly.dev/r/public}
# What libs/published says of a library ("0.1.0 sh2_.."), nothing for one built from its folder.
published() { sed -n "s/^$1  *//p" $HERE/published; }
# Whether this run can't have a library: it's published, and there is no registry to get it from.
missing() { [ -z "$FROM" ] && [ -n "$(published $1)" ]; }
# Pin a library in this workspace; the arguments after its name go to `shadow lib add`. A
# published one must be the very release libs/published names.
add() {
  local name=$1 version release; shift
  read -r version release <<<"$(published $name)" || true
  [ -n "$version" ] || { $S lib add shadowlang/$name "$@"; return; }
  $S lib add shadowlang/$name "$@" --version $version --registry $FROM || return 1
  $S lib ls --json | tr -d ' \n' | grep -q "\"name\":\"shadowlang/$name\",\"version\":\"$version\",\"release\":\"$release\"" ||
    { echo "$name $version from $FROM is not the release libs/published names ($release)" >&2; return 1; }
}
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
  "parts:"
  "tzdata:"
  "email:"
  "resend:email"
  "postmark:email"
  "ai:"
  "anthropic:ai"
  "stripe:"
  "accounts:email,passkeys,ui"
  "token:db"
)
# The effects an app allows a library, the same everywhere.
allowed() {
  case $1 in
    resend) echo 'Net<https://api.resend.com>' ;;
    anthropic) echo 'Net<https://api.anthropic.com>' ;;
    stripe) echo 'Net<https://api.stripe.com>,Secrets,Clock' ;;
    token) echo 'Clock,Random' ;;
    accounts) echo 'Clock,Log,Random,RateLimit,Test' ;;
  esac
}
fail=0
for entry in "${LIBS[@]}"; do
  name=${entry%%:*}; deps=${entry#*:}
  [ -d $HERE/$name ] || continue
  W=$ROOT/$name; mkdir -p $W; cd $W
  $S init >/dev/null 2>&1
  for d in ${deps//,/ }; do add $d >/dev/null; done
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
# The published ones: each release as an app gets it, and its own tests on this build.
while read -r name version _ <&3; do
  case $name in ''|'#'*) continue ;; esac
  if missing $name; then echo "$name $version: skipped, SHADOW_LIBS_REGISTRY is empty"; continue; fi
  W=$ROOT/$name; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
  out=$(add $name --allow "$(allowed $name)" 2>&1) || { echo "$out" | head -30; echo "ADD FAILED: $name $version"; exit 1; }
  res=$($S lib test $name 2>&1) || true
  # Its last line counts them ("5/5 pass").
  count=$(echo "$res" | tail -1)
  echo "$name $version, published: $count"
  [[ $count =~ ^([1-9][0-9]*)/([0-9]+)\ pass$ && ${BASH_REMATCH[1]} = "${BASH_REMATCH[2]}" ]] || { echo "$res" | grep -v '^ok'; fail=1; }
done 3< $HERE/published
# An app that uses them, in a workspace of its own: $1 is its name, $2 its folder, then the
# libraries it adds.
app() {
  local name=$1 dir=$2; shift 2
  for d in "$@"; do
    if missing $d; then echo "$name: skipped, it needs $d, which is published, and SHADOW_LIBS_REGISTRY is empty"; return 0; fi
  done
  W=$ROOT/$name; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
  for d in "$@"; do
    # css comes with ui (its API uses css types), email with resend and ai with anthropic.
    out=$(add $d --allow "$(allowed $d)" 2>&1) || { echo "$out" | head -30; echo "ADD FAILED: $d"; exit 1; }
    echo "$out" | grep "^also" | sed "s/^/  /" || true
  done
  files=($dir/*.shd)
  out=$($S edit "${files[@]}" 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -30; echo "EDIT FAILED: $name"; exit 1; }
  res=$($S test 2>&1) || true
  echo "$name: $(echo "$res" | grep -c '^✓') tests pass"
  echo "$res" | grep -v '^✓' && fail=1
  return 0
}
app example $HERE/example ui form highlight markdown format parts db token records resend anthropic stripe accounts
app booking $HERE/../examples/booking ui form access format parts db tzdata resend stripe accounts
echo "workspaces: $ROOT"
exit $fail
