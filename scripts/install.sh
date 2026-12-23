#!/bin/sh
# Install the `shadow` command from the binaries CI publishes on GitHub, with nothing to compile.
#
#   curl -fsSL https://raw.githubusercontent.com/andrewvy/shadowlang/main/scripts/install.sh | sh
#
# It picks the build of main's current rust/ folder (the newest build, if main's is still being
# made), checks the download against the SHA-256 published beside it, and puts `shadow` in
# ~/.local/bin. Builds exist for Linux x86_64 (glibc 2.39 or newer), macOS on Apple Silicon and
# Windows x86_64 (use scripts/install.ps1 there). Anywhere else, build from source:
#   cargo install --locked --git https://github.com/andrewvy/shadowlang shadow-cli
#
# On a server, with arguments (`curl ... | sh -s -- join ...`), it puts `shadow` in /usr/local/bin and
# asks for root with sudo if it has to:
#   join <token> --hub <address> [..]   then serves an environment here (`shadow hub join`)
#   update                              then starts the environments that this machine serves again
#
# Settings, as environment variables (with `curl ... | VAR=value sh`):
#   SHADOW_INSTALL_DIR  where to put `shadow` (default ~/.local/bin)
#   SHADOW_RELEASE      a release tag to install, such as shadow-f78bc7526bfd27b2
#   GITHUB_TOKEN        sent to the GitHub API if set, for its higher rate limit
set -eu
{ # Nothing runs before the whole script is here.

REPO="${SHADOW_REPO:-andrewvy/shadowlang}"

say() { echo "shadow install: $*" >&2; }
die() { say "$*"; exit 1; }

for_server="${1:-}"
case "$for_server" in
  ""|join|update) ;;
  *) die "it takes no arguments, or \`join <token> --hub <address>\` or \`update\` on a server" ;;
esac
# A service is root's to make. Without systemd, or with --no-service, whoever runs this serves.
as_root=""
case " $* " in
  *" --no-service "*) ;;
  *)
    if [ -n "$for_server" ] && [ "$(id -u)" != 0 ] && [ -d /run/systemd/system ] && command -v sudo >/dev/null 2>&1; then
      as_root="sudo"
    fi ;;
esac
if [ -n "$for_server" ] && { [ -n "$as_root" ] || [ "$(id -u)" = 0 ]; }; then
  DIR="${SHADOW_INSTALL_DIR:-/usr/local/bin}"
else
  DIR="${SHADOW_INSTALL_DIR:-$HOME/.local/bin}"
fi

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64|Linux-amd64) triple="x86_64-unknown-linux-gnu" ;;
  Darwin-arm64|Darwin-aarch64) triple="aarch64-apple-darwin" ;;
  MINGW*|MSYS*|CYGWIN*) die "on Windows, run scripts/install.ps1 in PowerShell instead" ;;
  *) die "there is no prebuilt shadow for $(uname -s) $(uname -m); build it from source with:
  cargo install --locked --git https://github.com/$REPO shadow-cli" ;;
esac
asset="shadow-$triple"

if command -v curl >/dev/null 2>&1; then
  get() { curl -fsSL ${2:+-H "$2"} "$1"; }
elif command -v wget >/dev/null 2>&1; then
  get() { wget -q -O - ${2:+--header="$2"} "$1"; }
else
  die "needs curl or wget"
fi
command -v gzip >/dev/null 2>&1 || die "needs gzip"
auth=""
[ -n "${GITHUB_TOKEN:-}" ] && auth="Authorization: Bearer $GITHUB_TOKEN"
api() { get "https://api.github.com/repos/$REPO/$1" "$auth"; }

# Releases are named shadow-<first 16 hex digits of the git tree hash of rust/>.
if [ -n "${SHADOW_RELEASE:-}" ]; then
  tags="$SHADOW_RELEASE"
else
  main="$(api git/trees/main 2>/dev/null \
    | awk '/"path": *"rust",/ { f = 1 } f && /"sha":/ { gsub(/[^0-9a-f]/, "", $2); print substr($2, 1, 16); exit }')" || main=""
  newest="$(api 'releases?per_page=30' 2>/dev/null \
    | awk -F'"' '/"tag_name":/ { t = $4 } t != "" && /"created_at":/ { print $4, t; t = "" }' \
    | grep ' shadow-' | sort -r | cut -d' ' -f2 | head -5)" || newest=""
  tags="$( { [ -n "$main" ] && echo "shadow-$main"; echo "$newest"; } | awk 'NF && !seen[$0]++')"
  [ -n "$tags" ] || die "couldn't list the releases of $REPO (GitHub's API rate limit? set GITHUB_TOKEN)"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
base="https://github.com/$REPO/releases/download"
found=""
for tag in $tags; do
  if get "$base/$tag/$asset.sha256" > "$tmp/sha256" 2>/dev/null \
    && get "$base/$tag/$asset.gz" > "$tmp/shadow.gz" 2>/dev/null; then
    found="$tag"; break
  fi
done
[ -n "$found" ] || die "no release has $asset yet (tried: $(echo $tags))"

gzip -dc "$tmp/shadow.gz" > "$tmp/shadow"
want="$(cut -d' ' -f1 < "$tmp/sha256")"
got="$( (sha256sum "$tmp/shadow" 2>/dev/null || shasum -a 256 "$tmp/shadow") | cut -d' ' -f1)"
[ -n "$want" ] && [ "$want" = "$got" ] || die "$found/$asset does not match its published SHA-256, so it was not installed"

# It has to run here before it takes the place of the one you have.
first=""
[ -e "$DIR/shadow" ] || first=1
$as_root mkdir -p "$DIR"
new="$DIR/.shadow-new-$$"
trap 'rm -rf "$tmp"; [ ! -e "$new" ] || $as_root rm -f "$new"' EXIT
# Copied, not moved: SELinux lets no service run a file that came from /tmp.
$as_root cp "$tmp/shadow" "$new"
$as_root chmod 755 "$new"
version="$("$new" version 2>&1)" || die "the build for $triple doesn't run on this machine, so it was not installed:
  $version
On Linux it needs glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40). Elsewhere, build it from source:
  cargo install --locked --git https://github.com/$REPO shadow-cli"
$as_root mv -f "$new" "$DIR/shadow"
say "installed $version ($found, $triple) to $DIR/shadow"

case "$for_server" in
  join)
    rm -rf "$tmp"
    trap - EXIT
    exec $as_root "$DIR/shadow" hub "$@" ;;
  update)
    units="$(grep -ls '^ExecStart=.*shadow serve ' /etc/systemd/system/shadow*.service)" || say "no service here runs it: start your own again"
    for unit in $units; do
      unit="$(basename "$unit")"
      $as_root systemctl restart "$unit"
      say "started $unit again"
    done
    exit 0 ;;
esac

case ":$PATH:" in
  *":$DIR:"*) ;;
  *)
    case "$DIR" in "$HOME"/*) shown="\$HOME${DIR#"$HOME"}" ;; *) shown="$DIR" ;; esac
    case "${SHELL:-}" in
      */fish) add="fish_add_path \"$shown\"" ;;
      */zsh) add="echo 'export PATH=\"$shown:\$PATH\"' >> ~/.zshrc" ;;
      *) add="echo 'export PATH=\"$shown:\$PATH\"' >> ~/.bashrc" ;;
    esac
    echo "
Put it on your PATH, then open a new terminal:
  $add" >&2 ;;
esac
[ -z "$first" ] || echo "
Start a project:
  mkdir hello && cd hello && shadow init" >&2
exit 0
}
