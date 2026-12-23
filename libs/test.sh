#!/bin/bash
# Test the blessed libraries with a build of shadow, then the apps in libs/example and
# examples/booking, which pin them and run their own tests.
#
# A library with a folder here is built in a fresh workspace, in dependency order, tested, and
# published to a throwaway registry, where the next one that needs it pins it.
#
# A library listed in libs/published lives in a project on a Hub. Its release, named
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
# Whether this workspace pins the very release libs/published names.
pinned() { $S lib ls --json | tr -d ' \n' | grep -q "\"name\":\"shadowlang/$1\",\"version\":\"$2\",\"release\":\"$3\""; }
# Pin a library in this workspace, with the effects it may have. One that another brought along
# already is left as it is.
add() {
  local name=$1 version release; shift
  read -r version release <<<"$(published $name)" || true
  [ -n "$version" ] || { $S lib add shadowlang/$name --allow "$(allowed $name)"; return; }
  pinned $name $version $release && return
  $S lib add shadowlang/$name --allow "$(allowed $name)" --version $version --registry $FROM || return 1
  pinned $name $version $release || { echo "$name $version from $FROM is not the release libs/published names ($release)" >&2; return 1; }
}
# The ones with a folder here. name:deps ; order matters
LIBS=(
  "ai:"
  "anthropic:ai"
)
# The effects an app allows a library, the same everywhere.
allowed() {
  case $1 in
    resend) echo 'Net<https://api.resend.com>' ;;
    anthropic) echo 'Net<https://api.anthropic.com>' ;;
    postmark) echo 'Net<https://api.postmarkapp.com>' ;;
    stripe) echo 'Net<https://api.stripe.com>,Secrets,Clock' ;;
    assets) echo 'Derive' ;;
    token) echo 'Clock,Random' ;;
    accounts) echo 'Clock,Log,Random,RateLimit,Test' ;;
  esac
}
fail=0
# Run tests with the command after the name: their last line when all pass (there has to be one), else all it says.
tests() {
  local name=$1 res; shift
  if res=$("$@" 2>&1) && [[ $res = *✓* ]]; then echo "$name: $(echo "$res" | tail -1)"; else echo "$name:"; echo "$res"; fail=1; fi
}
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
  tests $name $S test
  $S lib publish shadowlang/$name 0.1.0 | head -2 | sed 's/^/  /'
done
# The published ones, all in one workspace, so that what they share is downloaded once: each
# release as an app gets it, and its own tests on this build.
W=$ROOT/all; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
while read -r name version _ <&3; do
  case $name in ''|'#'*) continue ;; esac
  if missing $name; then echo "$name $version: skipped, SHADOW_LIBS_REGISTRY is empty"; continue; fi
  out=$(add $name 2>&1) || { echo "$out" | head -30; echo "ADD FAILED: $name $version"; exit 1; }
  tests "$name $version, published" $S lib test $name
done 3< $HERE/published
if [ -n "$FROM" ]; then
  for entry in "${LIBS[@]}"; do
    name=${entry%%:*}
    out=$(add $name 2>&1) || { echo "$out" | head -30; echo "ADD FAILED: $name"; exit 1; }
  done
fi
# An app that uses them, in a copy of that workspace: $1 is its name, $2 its folder.
app() {
  local name=$1 dir=$2 out
  if [ -z "$FROM" ]; then echo "$name: skipped, it needs published libraries, and SHADOW_LIBS_REGISTRY is empty"; return 0; fi
  cp -r $ROOT/all $ROOT/$name; cd $ROOT/$name
  out=$($S edit $dir/*.shd 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -30; echo "EDIT FAILED: $name"; exit 1; }
  tests $name $S test
}
app example $HERE/example
app booking $HERE/../examples/booking
echo "workspaces: $ROOT"
exit $fail
