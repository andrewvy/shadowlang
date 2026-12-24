# How a store keeps code: formats 1 and 2

A Shadowlang store is a set of keyed objects with two write rules: an object is created once
and never changed (`If-None-Match: *`), and the few pointers that move (branches, environments,
indexes) move by compare-and-swap (`If-Match`). Folders, buckets (S3, R2, GCS and other S3-compatible services) and Hubs
all keep to them. This page is about how a store keeps code (definitions, namespaces and
patches), which is most of what it holds and all that `shadow ls`, `view`, `test`, `edit` and a
server's first load read.

In a folder, an object is the file whose path is its key. A few names differ. Files that end in
`.lock` and `.tmp` are the store's own while it writes, so a part of a key that ends like that gets a
`=` (`uploads/yarn.lock` is `uploads/yarn.lock=`). On Windows, characters that a file name can't have
are written as `%XX`.

| | Format 1 | Format 2 (new workspaces, or `shadow store upgrade`) |
| --- | --- | --- |
| Definitions, namespaces, patches | one loose JSON object each (`defs/<hash>`, `ns/<hash>`, `patches/<hash>`) | written in packs (`packs/sh2_<sha256 hex>`), found by `packs/index` and its lists; loose objects still read |
| A namespace | the whole map of names each time | the whole map, or the change from an earlier one |
| Reading a codebase cold | one GET per definition | the index and one GET per pack |
| An edit's upload | one PUT per new object | one pack and the index |
| Who reads it | every build | this build and newer; a Hub only through its pack endpoints |

Hashes do not change. An object's key is the hash of its canonical JSON (`sh2_`, or `sh1_` for what older builds wrote) whether it is loose
or in a pack, compression never touches what is hashed, and the codebase checks every definition
and namespace against its key when it accepts one, exactly as before. A pack is checked against
its own name (`sh2_` and the sha256 of its bytes, a versioned digest like every other hash) before anything is read from it.

## Format 2 step by step

### Packs

A pack holds many objects in one binary object, `packs/sh2_<sha256 hex of its bytes>`
(`rust/crates/shadow-store/src/pack.rs`). Integers are little-endian:

```
magic "SHPK" | version u8 (1) | flags u8 (bit 0: a dictionary) | dictionary sha256 (32 bytes, zeros without one)
blocks   zstd frames, one after another
index    one zstd frame (no dictionary): block count u32, then per block: offset u64, frame length u32,
         length u32; object count u32, then per object: key length u16, key (UTF-8), block u32,
         offset in the block u32, length u32
trailer  index frame length u32 | index length u32 | sha256 of every byte before it (32 bytes)
```

Objects are sorted by key and grouped into blocks of at least 64 KB, one after the other, and
each block is one zstd frame at level 9 with the dictionary. Reading one object decompresses at
most its block, and the blocks used last stay in memory (16 MiB for all the packs of a process).
Writing the same objects gives the same bytes, so the same pack name. A pack that is cut short,
has a bad trailer, an index that points outside its blocks, keys out of order, objects that
overlap or a body over 64 MB is refused.

On the Hub codebase (490 objects, 844 KB of JSON), a pack is 103 KB, 8.2 times smaller. One
zstd frame per object would be 6.1 times smaller with the dictionary and 3.2 times without.

### The dictionary

zstd compresses small objects much better with a dictionary of what they usually contain.
`crates/shadow-store/dict/shadow-1.zdict` (32 KB) was trained on std and the Hub codebase by
`shadow-bench dict` (training is deterministic) and is built into the binary. A dictionary is
named by the sha256 of its bytes. A pack names the one it was compressed with, the store keeps a
copy as `dicts/sh2_<sha256 hex>` (written at upgrade, or by the first pack that uses it), and a build
that meets a pack with a dictionary it lacks reads it from `dicts/` and checks it against its
name. A future dictionary can therefore come in without breaking stores written with this one.

### The index

`packs/index` is the one object of format 2 that changes, always by compare-and-swap:

```json
{ "v": 2,
  "dicts": ["sh2_<64 hex>"],
  "packs": { "sh2_<64 hex>": { "size": 1195, "keys": ["defs/sh2_...", "ns/sh2_..."] } },
  "lists": ["sh2_<64 hex>"],
  "retired": [ { "at": 1766217600000, "packs": ["sh2_<64 hex>"], "lists": ["sh2_<64 hex>"], "loose": ["defs/sh2_..."] } ],
  "older": "sh2_<64 hex>" }
```

Every command reads the index and every write replaces it, so it stays small however much the store
holds: it has only the keys of the newest packs itself, 256 at most. The keys of all others are in
its [lists](#lists). `retired` says what others took the place of, for a repack to delete. Once
that is more than 256 names, they go into a record that never changes either
(`{"v":1,"retired":[...],"older":"..."}`), and `older` names the last of those.

An index without `lists`, `older` and retired lists is version 1. That is all that builds from
before the lists read. They refuse version 2, and say that `shadow` needs an update. This build
reads both, and gives lists only to an index that has some already.

### Lists

A list says which pack holds each of many objects, about 36 bytes for each. It is stored like a
pack, as `packs/sh2_<sha256 hex of its bytes>` (`rust/crates/shadow-store/src/keylist.rs`):

```
magic "SHLS" | version u8 (1)
packs:  count u32, then per pack, by name: name length u8, name (UTF-8), bytes as stored u64
kinds:  count u32, then per kind: length u8, what its keys start with (UTF-8, `defs/sh2_`),
        bytes of a digest u8, key count u32
keys:   the keys of one kind after another, each kind's in order: digest | place of the pack u32
others: count u32, then per key that doesn't end in a digest, in order: key length u16, key, place u32
```

A list never changes, so whoever has one never reads it again. A write moves packs into a new list
where the index has too many keys, and puts eight lists of about the same length together, so that a
store with a million objects has a few dozen lists. A list that another took the place of is retired,
like a pack.

`meta/format` holds `2` once a store is upgraded. Without it a store is format 1, and every call
goes straight through to it.

### Writing

A batch of objects (`put_many`, which every edit, propagate, merge and library install uses)
is split: definitions, namespaces and patches go into one new pack, everything else is written
loose as before. The pack is created (create-only), then added to the index by compare-and-swap;
two writers that race both retry until both packs are listed, and neither returns before its
pack is in the index. So a branch pointer, moved only after the batch is written, never names
code another reader can't find. An edit therefore writes the pack, the index and the branch
pointer, and now and then a list, which it stores before the index that names it.

When there are eight or more packs under 512 KB, the next write folds them into its own pack and
marks them retired, so the number of packs stays small without anyone running `repack`.

A single object written on its own (`put_if_absent`) is written loose; it is still read.

### Reading

The first read of a code object reads `meta/format` and `packs/index` (in parallel with the
first other read a command makes, such as its branch pointer). After that:

1. a key in the index is read from its pack, which is fetched whole. The packs used last stay in
   memory, 64 MiB for all the stores of a process;
2. the first key that isn't there makes it read the lists, all at once, which stay in memory too;
3. any other key is read loose (objects written before the upgrade, or by an older build);
4. a key found nowhere makes it read the index once more, since another writer may have added a
   pack since, and a long-running server would otherwise miss it.

`list` returns the keys of the index and its lists and the loose keys together.

Locally (a workspace folder, or `SHADOW_HOME/cache` in front of a remote store) packs are files
like any other object. The cache keeps `packs/` and `dicts/` too, and serves a cached copy only
while it still matches its name; a copy that doesn't is dropped and read again, and bytes that
don't match their name are never kept.

### Names that share a hash

Code refers to code by hash, and names whose definitions have the same body hold the same hash.
Where that leaves open which of them a definition was written with, the namespace keeps the name
beside its map (`rust/crates/shadow-codebase/src/names.rs`), so that an edit of one name moves
that name's callers and nobody else's:

```json
{"v":1,"names":{"a":"sh2_1...","b":"sh2_1...","c":"sh2_2..."},"written":{"c":{"sh2_1...":"b"}}}
```

Without an entry, a definition is taken to call a hash by the first name that holds it. The key
of a namespace with `written` is the hash of `{"ns": names, "written": written}`; most have
nothing to keep, and are stored and hashed as their names alone. Builds from before this read
those, and refuse one that has `written`. A library release has the names only.

### Namespaces as changes

A namespace maps every name of a branch to a hash, so each edit writes the whole map again
though it changes a few names. In a format 2 store, a namespace in a pack may instead be stored
as the change from one written or read before (`rust/crates/shadow-store/src/nsdelta.rs`):

```json
{"v":2,"base":"<ns hash>","add":{"name":"sh1_...",...},"remove":["name",...]}
```

Its `written`, if it has any, goes along whole. Its key is still the hash of the full namespace.
The store rebuilds that, `{"v":1,"names":{...}}` with names in UTF-16 order, before anything else
sees it, so the codebase checks its hash as it always has, and code that copies objects to another store
(library publishing, a server's kept copies, a Hub) gets the whole namespace. A namespace is
stored whole when its chain of bases would pass 32 links, when the change is more than half the
map, or when rebuilding it would not give back the exact same bytes. A namespace is never a
change from itself, and one read whole from a Hub (not from a pack) is never a base: the Hub
may keep it at the end of a chain the client has not seen. If a Hub refuses a pack for a
namespace sent as a change, the client sends its namespaces whole. Format 1 stores never get
a change. On the Hub codebase, the 12 namespaces of its seeding take 146 KB whole and 31 KB as
changes.

`shadow init` makes a new workspace's own store (`.shadow/store`) format 2 from the start, so
a workspace is a few pack files rather than one file per definition: that matters where opening
a file is slow (Windows), and costs nothing measurable elsewhere. Each write packs its own
objects at zstd level 3 (level 9 made a packed edit slower than writing loose files), and
`shadow store repack` packs everything at level 9. `SHADOW_STORE_FORMAT=1 shadow init` keeps
loose objects, for a store that builds before format 2 must read. Buckets and Hubs are not
changed by `init`.

## Upgrading a store

```
shadow store info [<dir>|<bucket>]        # format, packs, loose objects
shadow store upgrade [<dir>|<bucket>]     # writes meta/format = 2 and packs the code there is
shadow store repack [<dir>|<bucket>] [--grace 1d]
shadow store verify [<dir>]               # packs and dictionaries against their names, every object against its key
```

With no address, these act on the workspace's store (`SHADOW_STORE`, the config's `store`, or
`.shadow/store`). `upgrade`:

1. checks that the store keeps binary objects, and refuses a Hub's store: a Hub upgrades its own
   bucket (`PackHost::enable`, see [Hub pack endpoints](#hub-pack-endpoints));
2. writes `meta/format` = 2 by compare-and-swap, uploads the dictionary and lists it in the index;
3. packs every loose definition, namespace and patch into one pack. The loose copies stay, listed
   as retired, so a build that hasn't been updated keeps working until `repack` removes them.

Builds before this one don't know `meta/format` and find new code missing (`missing defs/...`).
Update every machine that reads the store first, including any server that serves from it.

**Hubs upgrade their own stores.** Shadow Hub (`shadow serve hub --code-store <dir>
--code-store-packs`, the Shadowlang Hub) and `shadow hub serve --packs` offer the pack endpoints
below: with the option, each project's store becomes format 2 when the Hub starts serving it
(the loose code there is packed, and the loose copies stay until a repack), and its clients send
and read packs. Library registries keep loose objects. Without the option, a Hub still reads
every store through its packs, so one made format 2 some other way loses nothing, but it doesn't
offer the endpoints and its clients keep writing loose objects.

Don't run `shadow store upgrade` on a Hub's bucket: its projects live under `p/<id>/` there, so
the bucket's own root holds no code to pack, and builds before this one, serving a project
upgraded behind their back, would stop finding the code written after it. Start the Hub with the
option instead. `upgrade` refuses the workspace's own store when the workspace has a
`.shadow/service` folder (from `shadow hub serve`) unless you pass `--force`, but it can't know
about a Hub that serves a bucket from another machine.

## Hub pack endpoints

A Hub (or any service that holds a bucket for its clients) can offer format 2 to them: clients
then upload one pack instead of one object per definition and read a codebase in a few requests.
`shadow_store::packhost::PackHost` does the store's part, as plain functions over an ObjectStore
with no HTTP in them; the service maps them onto the endpoints below. The client side is
`HttpStore` (`rust/crates/shadow-store/src/http.rs`) under a `PackedStore`, and
`rust/crates/shadow-store/tests/common/fakehub.rs` is a small service that implements this
contract for tests.

**A Hub can't trust a client's pack.** Everything it holds is checked as if each object had been
written on its own, and the Hub stores packs it writes itself, never the bytes it was sent.

### Turning it on

1. Make the bucket format 2 with `PackHost::enable()`. It writes `meta/format` = 2, uploads the
   dictionary and packs the loose code already there (the loose copies stay until a repack).
2. Read every object through `PackHost::store()`: `GET /v1/o`, `/v1/list`, `/v1/batch` and the
   service's own reads (bundles, promote, gc). Packed objects come out of packs, and namespaces
   stored as changes come out whole. A Hub that keeps reading the bucket directly loses every
   definition written after step 1.
3. Refuse client writes to the keys only the Hub writes, `PackHost::reserved(key)`
   (`meta/format`, `packs/*`, `dicts/*`), on `PUT /v1/o/..` and in `/v1/batch`, with 403
   `guard`. Otherwise a write token could point the index at anything. Shadow Hub refuses them
   whether or not it offers packs.
4. Advertise it in `GET /v1/info`, from `PackHost::support()`:

   ```json
   { "guarded": true, "version": 1, "...": "...",
     "packs": { "v": 1, "dicts": ["sh2_<64 hex>"], "maxBytes": 921600, "maxObjects": 5000 } }
   ```

   A client uses the pack endpoints only when `packs.v` is 1. Without the field (an older Hub,
   or a bucket still format 1) it keeps today's calls: `/v1/batch` of loose objects and
   `GET /v1/o` one object at a time.

Shadow Hub's store service does all of this (`ServeStoreOptions::packs`, in
`rust/crates/shadow-codestore/src/service.rs`). Two things it needed besides: every store wrapper
between it and the bucket (the lease's memory, a project's prefix, per-environment buckets)
passes `get_bytes` and `put_bytes_if_absent` on, and the Shadowlang Hub's `CodeStore.serve`
carries binary bodies both ways. A request body that isn't UTF-8 rides along with the Request
(unseen by the program) and goes to the store service as it came, and a response body that
isn't UTF-8 is sent as it is instead of becoming a Text.

### `POST /v1/packs`: upload a pack

The request body is the pack's bytes (`content-type: application/octet-stream`; the format is in
[Packs](#packs)). The answer is 200 with:

```json
{ "pack": "<name of the pack the Hub wrote, or null if it had every object>",
  "objects": 120, "written": 3, "index": "<tag of packs/index after the write>" }
```

The Hub runs these checks, in this order, and writes nothing unless all of them pass:

1. **Token.** Like `/v1/batch`: 401 without a known token.
2. **Size before reading.** Read at most `maxBytes` of the body (413 `too_large` past it). The
   default is 900 KiB, under the 1 MB that a proxy's replay to another machine can carry.
3. **Structure** (`PackHost::accept` from here to step 7). The pack parses: magic, version, the
   sha256 trailer over every byte, an index whose blocks and objects fall inside the file, one
   after the other, keys sorted and unique (400 `usage`). Its index is at most 16 times as large as
   it was sent, and 64 KiB: names are hashes, which don't get much smaller. It holds at most
   `maxObjects` objects, and at most 32 MiB once decompressed, read from its index before anything
   is decompressed (413). A large pack then waits until the Hub has room in memory for it, beside
   what others send (`shadow_store::room`).
4. **Keys.** Only `defs/`, `ns/` and `patches/`, each one folder and one file name with nothing
   that climbs out (400 `usage`). Refs, data, trust records, releases, bundles and pending
   requests never come in a pack.
5. **Dictionary.** None, or one listed in `packs.dicts` (422 `hash`). Clients can't upload
   dictionaries.
6. **Content.** Every namespace stored as a change is rebuilt from its base, found in the same
   pack or in the store (a namespace the store already has counts as the store keeps it, not
   as the pack sent it), through at most 32 links inside the pack, with loops refused. One
   whose chain, counted through the store, would pass 32 links is stored whole instead: a
   client counts links from what it has seen, which can be fewer (503 `unavailable` if there is no
   room for those now). Then every object is checked against its key with
   `shadow_core::verify::check_object`, namespaces in full. One object that fails refuses the whole
   pack (422 `hash`). So does one that would take more than 256 MiB of memory once it is read, which
   is about 1.3 million values (413, before anything is read).
7. **The caller's rights, per key.** `accept(bytes, allow)` calls `allow(key, body)` for every
   object, with the body in full. The service does there what it does for each item of
   `/v1/batch`: `scope_allows(token, "PUT", key)` (a token's environments included), then the
   `write_check` hook (for example the registry rule on which org may publish code). Any refusal
   refuses the whole pack (403 `guard`). Per-principal stamping (`responsible`) applies only to
   `pending/` records, which a pack never holds. Count the request, its bytes and its objects
   against the caller's plan as `/v1/batch` does.
8. **Store.** The objects the index lacks go into a new pack written by the Hub (its own bytes,
   named by their sha256): created once, then added to `packs/index` by compare-and-swap,
   retried on conflict. Small packs are folded in, so a Hub on several machines needs no lock.

Errors are JSON, `{"error": {"code": "...", "message": "..."}}`, with the status and code from
`packhost::Refusal`: 400 `usage`, 403 `guard`, 409 `format` (the bucket is still format 1),
413 `too_large`, 422 `hash`, 500 `store`, 503 `unavailable`.

### `GET /v1/packs/index`

The bucket's `packs/index` (format in [The index](#the-index)) with its `ETag`, from
`PackHost::index()`. It needs read scope, like `GET /v1/o` of a code key; a token limited to
environments may read it, since it lists code only. With `If-None-Match` equal to the current
tag, the Hub answers 304 and no body. A client sends that when it reads the index again, after
finding an object missing. Clients never write the index: only the Hub does, in step 8.

A client asks with `?v=2` when it reads lists. Without that, an index that has some comes as version
1, which lists every pack with its keys (`PackHost::index_for`), for builds from before the lists.

### `GET /v1/packs/<name>` and `GET /v1/dicts/<name>`

The bytes of a pack, a list or a dictionary (`PackHost::pack`, `PackHost::dictionary`). The name is
`sh2_` and 64 lowercase hex characters (anything else gets 404). The answer has read scope and
`cache-control: private, max-age=31536000, immutable` (private: a pack is a project's code, and
only its tokens may read it). The client checks the bytes against the
name, and then each object against its key, so a Hub (or anything between it and the client)
can't hand it different code.

### Repacking

There is no endpoint. The Hub runs `PackHost::repack(grace)` as an upkeep job, with `gc`
(`--gc-every`, once a day on the live Hub), with a grace of a day, so a client holding an older
index still finds the packs it lists. The first repack after a store is upgraded deletes the
loose copies the upgrade left.
A client's `shadow store repack` refuses a store that takes packs.

### What the client does

- **First call of a process.** It reads `/v1/info` once (alongside its first read).
- **`put_many`** (every edit, merge, library install). Definitions, namespaces and patches go
  in packs within `maxBytes` and `maxObjects`, sent at once alongside a `/v1/batch` for the rest
  (bundles, test results). Branch pointers move afterwards, as before. It doesn't read the index
  to write.
- **Reads.** The index, then whole packs, each kept in the local cache (`SHADOW_HOME/cache`) and
  checked against its name. Keys not in the index are read loose from `GET /v1/o`.

Measured with `shadow-bench hub` (the Hub codebase, 492 objects; the fake Hub waits before each
request; Windows laptop, release build, median of 3):

| Latency | | Loose (Hub without packs) | Packs |
| --- | --- | --- | --- |
| 100 ms | upload | 435 ms, 4 requests, 1065 KB sent | 355 ms, 4 requests, 97 KB sent |
| | cold load | 3169 ms, 466 requests, 663 KB received | 337 ms, 4 requests, 114 KB received |
| 20 ms | upload | 110 ms | 111 ms |
| | cold load | 681 ms | 94 ms |

A loose upload is already few requests (`/v1/batch` takes 1000 objects or 512 KiB a call), so
uploading gains mostly bytes. A cold load gains the most: the index and one pack instead of one
request per definition.

### Known limits

- `packs/index` lists every key, about 46 bytes per object (1 MB at 22,000 objects). The Hub
  rewrites it on every pack, and a client reads it in full on a cold start, then only when it
  changed (304 otherwise). Splitting it by pack or by key prefix would bound both. That isn't
  needed at the Hub codebase's size, so it isn't done yet.
- A client of a Hub without packs makes one more request per process (`GET /v1/info`). It runs
  alongside the first read, but when a process starts by writing it costs a round trip (one of
  the loose upload's 4 requests above).

## Repacking

`shadow store repack` packs every live pack and every loose code object not yet in a pack into
one new pack, and lists what it replaced as retired with the time. Then it deletes whatever was
retired longer ago than the grace period (`--grace`, a day by default, like `gc`'s floor):
retired packs and lists, and loose objects that are still in a live pack. A reader that loaded
the index just before a repack can still read the old packs for that long. Deleted entries are
dropped from `retired`, and records with nothing left to delete are deleted too.

`repack --grace 0` deletes at once; use it only when nothing else is reading the store.

## Measurements

`rust/crates/shadow-bench` measures a sample codebase (std plus `bench/bugboard.shd` by default, or
the files in `SHADOW_BENCH_FILES`; the figures below are for one of 492 objects, 468 definitions,
848 KB) through a store that waits a set time before each request, as a bucket
or a Hub far away does. Run it with

```
cargo run --release -p shadow-bench -- --latency 0,20,100 --format 1,2 --runs 5
cargo run --release -p shadow-bench -- local --objects 22000     # files vs SQLite vs packs on local disk
```

- **load**: a fresh process lists the main branch with every definition (`shadow ls` cold);
- **upload**: the whole codebase into an empty store (a seed, a library install);
- **edit**: one changed definition with its namespace, patch and branch pointer.

On a Windows 11 laptop (Dec 2026, release build, median of 5 runs, requests in brackets):

| Latency | | Format 1 | Format 2 |
| --- | --- | --- | --- |
| 0 ms | load | 24 ms (465 GET) | 26 ms (4 GET) |
| | upload | 0.4 ms (492 PUT) | 12 ms (2 GET, 4 PUT) |
| | edit | 24 ms (469) | 27 ms (7) |
| 20 ms | load | 663 ms | 66 ms |
| | upload | 653 ms | 114 ms |
| | edit | 703 ms | 128 ms |
| 100 ms | load | 3145 ms | 226 ms |
| | upload | 3215 ms | 514 ms |
| | edit | 3346 ms | 529 ms |

A format 2 load reads `meta/format`, `packs/index`, the branch pointer and one pack. An upload
reads the format and the index and writes the pack, the index and the branch pointers; an edit
also reads the branch and its namespace. Without latency, decompressing costs a few
milliseconds.

The same laptop's `shadow` in a workspace holding the Hub codebase (local folder store,
median of 7):

| | Format 1 (496 files, 1.9 MB) | Format 2, repacked (76 files, 295 KB) |
| --- | --- | --- |
| `shadow ls` | 88 ms | 73 ms |
| `shadow view hub.b64.encode` | 87 ms | 72 ms |
| `shadow test` | 88 ms | 74 ms |

### Files, SQLite or packs on local disk

`shadow-bench local` writes and reads 22,000 code objects (37 MB of JSON) on the same laptop's
disk (best of 3):

| | Write all | Read all | Size |
| --- | --- | --- | --- |
| One file each (format 1 folder) | 8.9 s | 0.98 s | 37 MB in 22,000 files |
| One SQLite table (WAL, one transaction) | 0.37 s | 0.20 s | 64 MB |
| Packs (format 2 folder) | 0.42 s | 0.13 s | 4 MB in one pack |

On this Windows machine, creating a file costs about 0.4 ms, so writing one file per object is
what is slow; reading is less so. Packs remove that cost as well as SQLite does, and they
are also what a bucket needs, so a format 2 folder store or cache gets the same speed without a
second storage engine to keep. A SQLite store is not worth adding for code.

Writing three objects into that 22,000-object store takes 21 ms, most of it rewriting
`packs/index`, which lists every key (1 MB at 22,000 objects, about 46 bytes per object). A
store far larger than the Hub's would want an index split by pack or by key prefix.

## What stays the same

- Hashes and canonical JSON: unchanged, and the golden corpus still checks them.
- The store's two write rules: packs and dictionaries are created once, and the index moves by
  compare-and-swap only.
- Loose `defs/` and `ns/` objects stay readable forever.
- The codebase checks every definition and namespace it accepts against its key; the local
  cache's own integrity rule is unchanged.
