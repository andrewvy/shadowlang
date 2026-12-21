#!/usr/bin/env bash
# End-to-end walkthrough: edit, promote, serve, rename, strict environments and approval, rollback.
set -u
cd "$(dirname "$0")/.."
export SHADOW_HOME="${SHADOW_HOME:-$(mktemp -d)/.shadow}"
S="./bin/shadow"
PORT="${PORT:-8787}"
step() { printf '\n\033[1m== %s\033[0m\n' "$*"; }

step "1. Create a workspace and load the example app"
$S init
$S edit examples/app.shd --intent "users API"
$S test

step "2. Create prod (grants Db and Log) and promote main"
$S env create prod --grant Db,Log \
  --route "GET /hello/:name=api.hello" --route "POST /users/:id=api.createUser" \
  --route "GET /users/:id=api.getUser" --route "GET /users=api.countUsers"
$S promote prod

step "3. Serve prod and send some traffic"
$S serve prod --port "$PORT" 2>/dev/null &
SERVER=$!
trap 'kill $SERVER 2>/dev/null' EXIT
sleep 1
curl -s -X POST "localhost:$PORT/users/1" -d Grace; echo
curl -s -X POST "localhost:$PORT/users/2" -d Ada; echo
curl -s "localhost:$PORT/users/1"; echo
curl -s "localhost:$PORT/users"; echo

step "4. A rename changes no hashes, so nothing redeploys"
$S rename greet text.greet
$S view api.hello

step "5. A name is not a person: put the store behind a pointer service and make prod strict"
# --dev uses a software key so the demo runs unattended. For real use: --key ~/.ssh/id_ed25519_sk
# (a security key you touch) or the setup link the service prints (a passkey / Windows Hello).
$S store serve --port "$((PORT + 1))" 2>"$SHADOW_HOME/service.log" &
SVC=$!
trap 'kill $SERVER $SVC 2>/dev/null' EXIT
sleep 1
export SHADOW_STORE="http://localhost:$((PORT + 1))"
export SHADOW_STORE_TOKEN="$(grep -o 'shd_[A-Za-z0-9_-]*' "$SHADOW_HOME/service.log" | head -1)"
$S trust init --human human:morgan --dev
$S trust env prod --strict
# The newest pending request's id (the first "id" in `shadow requests --json`).
pending() { $S requests prod --json | grep -o '"id": *"[^"]*"' | head -1 | sed 's/.*"\([^"]*\)"$/\1/'; }

step "6. An agent adds a welcome message: each step waits for a person"
# Http.send performs Net<origin>, which can't be undone. The hook here is this same server
# (it answers 404, which is fine for the demo); a real app would name a provider's API.
cat > /tmp/shadow-welcome.shd <<SRC
origin hooks = "http://localhost:$PORT"

fn api.createUser(id: Text, name: Text): Text / {Db, Log, Net<hooks>} {
  Db.put("user:" ++ id, name);
  Log.info("created user " ++ id);
  Http.send(hooks, Request.post("/hooks/welcome") |> Request.withBody("Welcome, " ++ name));
  "created " ++ id
}
SRC
$S edit /tmp/shadow-welcome.shd --as agent:bot --intent "welcome message"
$S env set prod --grant "Db,Log,Net<http://localhost:$PORT>" --as agent:bot
$S approve "$(pending)" --env prod
$S env set prod --grant "Db,Log,Net<http://localhost:$PORT>" --as agent:bot
$S promote prod --as agent:bot
$S approve "$(pending)" --env prod
$S promote prod --as agent:bot
curl -s -i -X POST "localhost:$PORT/users/3" -d Linus | grep -iE 'x-shadow-ns|created'

step "7. Roll back: one pointer swap, nothing to build or load"
$S rollback prod --as agent:bot   # back to the version served just before: no new approval
curl -s -i -X POST "localhost:$PORT/users/4" -d Ken | grep -iE 'x-shadow-ns|created'

step "8. History"
$S log
$S env show prod
