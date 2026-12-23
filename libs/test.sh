#!/bin/bash
# Test the blessed libraries with a build of shadow, then the apps in libs/example and
# examples/booking, which pin them and run their own tests.
#
# The libraries live in their projects on the Hub. libs/published names a release of each, by
# version and hash: it is downloaded from the Hub's public registry (or the one
# SHADOW_LIBS_REGISTRY names), checked definition by definition with this build, and its own tests
# run. With SHADOW_LIBS_REGISTRY= (empty, to work offline) everything is skipped.
#   libs/test.sh                  # uses rust/target/release/shadow
#   SHADOW=shadow libs/test.sh    # any other build
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
S=${SHADOW:-$HERE/../rust/target/release/shadow}
FROM=${SHADOW_LIBS_REGISTRY-https://shadowlang-hub.fly.dev/r/public}
[ -n "$FROM" ] || { echo "example, booking and the libraries: skipped, SHADOW_LIBS_REGISTRY is empty"; exit 0; }
export SHADOW_REGISTRY=$FROM
ROOT=$(mktemp -d)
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
# Whether this workspace pins the very release libs/published names.
pinned() { $S lib ls --json | tr -d ' \n' | grep -q "\"name\":\"shadowlang/$1\",\"version\":\"$2\",\"release\":\"$3\""; }
# All in one workspace, so that what they share is downloaded once: each release as an app gets it,
# and its own tests on this build.
W=$ROOT/all; mkdir -p $W; cd $W; $S init >/dev/null 2>&1
while read -r name version release <&3; do
  case $name in ''|'#'*) continue ;; esac
  # One that another library brought along already is left as it is.
  if ! pinned $name $version $release; then
    out=$($S lib add shadowlang/$name --version $version --allow "$(allowed $name)" 2>&1) || { echo "$out" | head -30; echo "ADD FAILED: $name $version"; exit 1; }
    pinned $name $version $release || { echo "$name $version from $FROM is not the release libs/published names ($release)"; exit 1; }
  fi
  tests "$name $version" $S lib test $name
done 3< $HERE/published
# An app that uses them, in a copy of that workspace: $1 is its name, $2 its folder.
app() {
  local name=$1 dir=$2 out
  cp -r $ROOT/all $ROOT/$name; cd $ROOT/$name
  out=$($S edit $dir/*.shd 2>&1) || { echo "$out" | grep -v "^  [+~-] " | head -30; echo "EDIT FAILED: $name"; exit 1; }
  tests $name $S test
}
app example $HERE/example
app booking $HERE/../examples/booking
echo "workspaces: $ROOT"
exit $fail
