# Shadow chat

A live chat room in one file, [`chat.shd`](chat.shd): rooms, display names, who is here, and
messages that show up in every open tab as soon as they are sent. There is no JavaScript of its
own. Each page is a live view (`Live.appWith`): the server keeps the page's model, runs `update`
for each message, and sends only what changed.

What it uses:

- **Typed tables** for messages and rooms (`table chatMessages: Table<Text, ChatMessage>`), read
  newest first with a typed query plan (`Table.query`).
- **Events** to tell every page in a room about a new message (`Events.publish` and
  `Sub.topic`), and to say who is still here (`Sub.every` sends a heartbeat every 10 seconds).
- **A cookie** for your name, set by a plain form (`POST /join`).
- **`RateLimit`** so one address can't flood a room.
- **A schedule** that deletes messages older than a week.
- **A router** (`chat.routes`) with five routes.

## Run it

In an empty folder:

```sh
shadow init --no-app
shadow save <this repository>/examples/chat/chat.shd --intent "chat room"
shadow env set dev --router chat.routes --grant Db,Events,Clock,Random,RateLimit,Log,Config \
  --schedule "prune=every hour=chat.prune"
shadow promote
shadow serve
```

Open http://localhost:8080 in two browsers, pick a name in each, and talk. `shadow serve --config codeUrl=<url>` adds a link to where the code is kept, such as its project on a Shadow Hub, beside the GitHub link.

`shadow test` runs its tests: room names, grouping, posting, presence and the name cookie.

## Ship it

Behind a Shadow Hub the steps are the same, in a folder that uses a project
(`shadow hub project create` makes one from what the folder holds), with an environment such as
`live` in place of `dev`. The
server that serves it reads the project with a runtime token and keeps the rows in SQLite next to
itself:

```sh
SHADOW_STORE=https://<hub>/p/<org>/<project> SHADOW_STORE_TOKEN=<runtime token> \
  shadow serve live --host 0.0.0.0 --port 8080 --data /data
```
