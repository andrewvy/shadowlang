#!/usr/bin/env bash
# What a run of .github/workflows/release.yml makes: writes `tag` and `matrix` (the binaries to
# build) to $GITHUB_OUTPUT, and creates the tag and its release, still empty.
#
# FINAL=true releases the version in rust/Cargo.toml itself (v0.6.0), otherwise the next build of it
# (v0.6.0-pre.7). PUBLISH=false (a run on a branch) creates nothing.
set -euo pipefail
repo=${GITHUB_REPOSITORY:?}
sha=$(git rev-parse HEAD)
key=$(git rev-parse HEAD:rust | cut -c1-16)
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' rust/Cargo.toml)
[ -n "$version" ] || { echo "::error::rust/Cargo.toml has no version"; exit 1; }
echo "version $version, commit $sha, rust/ $key"

builds='[{"os":"ubuntu-latest","target":"x86_64-unknown-linux-gnu"},
  {"os":"ubuntu-latest","target":"aarch64-unknown-linux-gnu"},
  {"os":"windows-latest","target":"x86_64-pc-windows-msvc"},
  {"os":"macos-15-intel","target":"aarch64-apple-darwin"}]'
# (The Mac binary is cross-compiled on an Intel Mac: GitHub is often out of arm64 Macs for hours.)
done_with() { # <tag>
  echo "tag=$1" >> "$GITHUB_OUTPUT"
  echo "matrix=$(jq -c . <<<"$builds")" >> "$GITHUB_OUTPUT"
  echo "$1: builds $(jq -r 'map(.target) | join(", ") | if . == "" then "nothing" else . end' <<<"$builds")" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
  exit 0
}

tags=$(git tag -l "v$version" "v$version-pre.*")
last=$(git tag -l "v$version-pre.*" | sort -V | tail -1)
if [ "${FINAL:-}" = true ]; then
  tag=v$version
else
  tag=v$version-pre.$((${last##*.} + 1))
fi
[ "${PUBLISH:-}" = true ] || done_with "$tag-try"

if grep -qx "v$version" <<<"$tags"; then
  [ "$(git rev-parse "v$version:rust" | cut -c1-16)" = "$key" ] || {
    echo "::error::v$version is out: raise the version in rust/Cargo.toml (rust/corpus/README.md says what goes with it)"; exit 1; }
  tag=v$version again=1
elif [ "${FINAL:-}" != true ] && [ -n "$last" ] && [ "$(git rev-parse "$last:rust" | cut -c1-16)" = "$key" ]; then
  tag=$last again=1
fi

# This rust/ is released: only build what is missing or doesn't check out.
if [ -n "${again:-}" ]; then
  for target in $(jq -r '.[].target' <<<"$builds"); do
    if scripts/fetch-shadow.sh --check --target "$target"; then
      builds=$(jq --arg t "$target" 'map(select(.target != $t))' <<<"$builds")
    fi
  done
  gh api "repos/$repo/releases/tags/$tag" --silent && done_with "$tag"
fi

# A commit whose tests failed is no release. (Tests that still run hold up only "latest".)
ci=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&event=push" -q '.workflow_runs[0].conclusion // ""')
case "$ci" in ""|success) ;; *) echo "::error::CI on main for $sha: $ci"; exit 1 ;; esac

previous=$(git tag -l "v*" --merged HEAD | sed 's/-pre/~pre/' | sort -V | tail -1 | sed 's/~pre/-pre/')
{
  echo "\`shadow\` for Linux (x86_64 and ARM64, glibc 2.28 or newer), Windows (x86_64) and macOS (Apple Silicon), built from $sha."
  if [ -n "$previous" ] && [ "$previous" != "$tag" ]; then
    printf '\nSince %s:\n\n' "$previous"
    # (An @ in a commit's title, such as @Secret, would mention whoever has that name on GitHub.)
    git log --format='- %s' "$previous..HEAD" | head -200 | sed 's/@/\&#64;/g'
  fi
} > notes.md
gh release create "$tag" --target "$sha" --prerelease --title "Shadowlang ${tag#v}" --notes-file notes.md
done_with "$tag"
