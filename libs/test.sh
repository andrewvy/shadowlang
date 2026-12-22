#!/bin/bash
# Build each blessed library in a fresh workspace, in dependency order, run its tests, publish
# it to a throwaway registry, and pin it in the next library that needs it. Then a consumer app
# pins them all and runs its own tests (libs/example).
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
  "accounts:email,passkeys,ui"
)
fail=0
for entry in "${LIBS[@]}"; do
  name=${entry%%:*}; deps=${entry#*:}
  [ -d $HERE/$name ] || continue
  W=$ROOT/$name; mkdir -p $W; cd $W
  $S init >/dev/null 2>&1
  for d in ${deps//,/ }; do $S lib add shadowlang/$d >/dev/null; done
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
if [ -d $HERE/example ]; then
  W=$ROOT/example; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
  # css comes with ui: ui's API uses css types, so adding ui pins css too.
  for d in ui highlight markdown format parts db; do [ -d $HERE/$d ] && $S lib add shadowlang/$d | grep "^also" | sed "s/^/  /"; done
  # email comes with resend, which may reach one host and no other.
  $S lib add shadowlang/resend --allow 'Net<https://api.resend.com>' | grep "^also" | sed "s/^/  /"
  # ai comes with anthropic, in the same way.
  $S lib add shadowlang/anthropic --allow 'Net<https://api.anthropic.com>' | grep "^also" | sed "s/^/  /"
  $S lib add shadowlang/stripe --allow 'Net<https://api.stripe.com>,Secrets,Clock' >/dev/null
  $S lib add shadowlang/accounts --allow 'Clock,Log,Random,RateLimit,Test' >/dev/null
  files=($HERE/example/*.shd)
  out=$($S edit "${files[@]}" 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -30; echo "EDIT FAILED: example"; exit 1; }
  res=$($S test 2>&1) || true
  echo "example: $(echo "$res" | grep -c '^✓') tests pass"
  echo "$res" | grep -v '^✓' && fail=1
fi
echo "workspaces: $ROOT"
exit $fail
