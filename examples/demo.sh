#!/usr/bin/env bash
# The whole loop in one go: save, promote, serve, rename, an agent's change that people approve, roll back.
# SHADOW names another binary than this checkout's.
set -u
cd "$(dirname "$0")/.."
export SHADOW_HOME="${SHADOW_HOME:-$(mktemp -d)/.shadow}"
S="${SHADOW:-./bin/shadow}"
PORT="${PORT:-8787}"
step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
up() {
  for _ in $(seq 1 50); do curl -s -o /dev/null "localhost:$1/" && return; sleep 0.1; done
  echo "Nothing answers on port $1. To try others: PORT=9000 bash examples/demo.sh"
  exit 1
}

step "1. Create a workspace and save the example app"
$S init
$S save examples/app.shd --intent "users API"
$S test

step "2. Create prod, which may use Db and Log, and promote main"
$S env create prod --grant Db,Log \
  --route "GET /hello/:name=api.hello" --route "POST /users/:id=api.createUser" \
  --route "GET /users/:id=api.getUser" --route "GET /users=api.countUsers"
$S promote prod

step "3. Serve prod and send some traffic"
$S serve prod --port "$PORT" 2>/dev/null &
SERVER=$!
trap 'kill $SERVER 2>/dev/null' EXIT
up "$PORT"
curl -s -X POST "localhost:$PORT/users/1" -d Grace; echo
curl -s -X POST "localhost:$PORT/users/2" -d Ada; echo
curl -s "localhost:$PORT/users/1"; echo
curl -s "localhost:$PORT/users"; echo

step "4. A rename changes no hashes, so nothing redeploys"
$S rename greet text.greet
$S view api.hello

step "5. A name is not a person: say who approves, and serve the store through a Hub"
# A key in a file lets this run unattended. For real use, start the Hub first: then
# `shadow trust init` uses your passkey, or --key ~/.ssh/id_ed25519_sk a security key that you touch.
$S trust init --human morgan --dev
$S hub serve --port "$((PORT + 1))" 2>"$SHADOW_HOME/hub.log" &
HUB=$!
trap 'kill $SERVER $HUB 2>/dev/null' EXIT
up "$((PORT + 1))"
export SHADOW_STORE="http://localhost:$((PORT + 1))"
export SHADOW_STORE_TOKEN="$(grep -o 'shd_[A-Za-z0-9_-]*' "$SHADOW_HOME/hub.log" | head -1)"
$S env set prod --approvals 1

step "6. An agent adds a welcome message, and a person approves and merges it"
# Http.send performs Net<origin>, which can't be undone. The hook here is this same server
# (it answers 404, which is fine for the demo); a real app would name a provider's API.
$S fork welcome --as agent:bot
$S save - --on welcome --as agent:bot --intent "Send a welcome message" <<SRC
origin Hooks = "http://localhost:$PORT"

fn api.createUser(id: Text, name: Text): Text / {Db, Log, Net<Hooks>} {
  Db.put("user:" ++ id, name);
  Log.info("created user " ++ id);
  let _ = Http.send(Hooks, Request.post("/hooks/welcome") |> Request.withBody("Welcome, " ++ name));
  "created " ++ id
}
SRC
$S request open welcome --as agent:bot
$S approve
$S request merge welcome

step "7. The agent asks to promote it, and a person approves"
$S promote prod --grant "Net<http://localhost:$PORT>" --as agent:bot
$S approve
$S env finish prod "$($S requests prod --json | grep -o 'req_[0-9a-f]*' | head -1)" --as agent:bot
curl -s -i -X POST "localhost:$PORT/users/3" -d Linus | grep -iE 'x-shadow-ns|created'

step "8. Roll back: one pointer swap, nothing to build or load"
$S rollback prod --as agent:bot   # back to the version served just before: no new approval
curl -s -i -X POST "localhost:$PORT/users/4" -d Ken | grep -iE 'x-shadow-ns|created'

step "9. What happened, and what prod is now"
$S log
$S env show prod
