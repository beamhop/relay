# How it works

One process, one port, one LMDB database (events can live in Postgres instead). The numbers behind these choices are in [BENCHMARKS.md](BENCHMARKS.md).

## Threads

| Threads | Do |
| --- | --- |
| network (one per core) | HTTP, WebSocket framing, parsing, checks, signatures |
| `query-*` (one per core) | stored queries, COUNT, sync |
| `writer` | every database write |
| `delivery` | answers (`OK`) and live delivery after each commit |
| `plugin-clock` | only while a plugin is enabled: stops calls that take too long |

## An event's path

1. `conn.rs` reads a frame into a buffer shared by all connections on that thread. Nothing is kept for a connection
   between complete messages.
2. `event.rs` parses it and builds a *record*: fixed header, a 17-byte key per single-letter tag, then the event's JSON.
   The same bytes are matched against filters, stored, and sent to clients.
3. `app.rs` (`admit`) runs the checks, cheapest first; the signature check comes after everything that could refuse the
   event more cheaply. Then plugins, then the built-in content rules.
4. `writer.rs` commits. While one transaction is being synced to disk, new events queue up and go into the next one
   together, so throughput rises with load and every `OK` still means "on disk".
5. `hub.rs` finds the subscriptions that want it. Each filter is indexed by its most selective condition, so an event is
   compared with a few candidates, not with every open subscription.

## Storage (`store.rs`)

Events are numbered in order of arrival. Index keys end in `created_at | number`, so reading an index backwards gives
newest first:

| Index | Key prefix |
| --- | --- |
| `id` | id |
| `time` | |
| `author`, `author_kind` | pubkey, pubkey + kind |
| `kind` | kind |
| `tag` | letter + hash of the value |
| `replace` | hash of kind + pubkey + `d` → current version |
| `expiry` | expiration time |
| `terms` | search word → compressed event numbers |

Prefixes are cut to 8 bytes. Every candidate is checked against the whole filter, so a collision costs one lookup.
Tag hashes are seeded per database, so nobody can prepare collisions.

`kv` holds everything else as JSON: settings, users, sessions, groups, reports, audit log, metrics history.

## Queries (`query.rs`)

A REQ runs in slices of about 10 ms or 128 KB. Between slices it holds no snapshot and no memory beyond its position, so
slow readers and huge results can't exhaust anything. The next slice only runs once the client took the previous one.

Subscriptions are registered before the first snapshot is taken. Live events that arrive while stored ones are still being
sent are held back, and dropped if the snapshot already contained them, so nothing is missed or sent twice.

## Search (`search.rs`)

Built in the background by the writer when it is idle, about two bytes per word. A search walks the rarest word's list
and checks the other words on the events themselves.

## What is kept in memory

Connections and their subscriptions, people with a record (roles, bans, allow list), groups, settings, and rate limits.
Resident memory also counts database pages the system has cached; it takes those back whenever it needs memory. The panel
and `/metrics` show both numbers.

## Unsafe code

Opening LMDB, `getrusage`, `setrlimit`, `prctl`, and a zeroed struct for each of the libc calls. Signature checks and LMDB are C
libraries (libsecp256k1, LMDB). Everything else is safe Rust.

## Changing storage

Uploads can move to another folder or bucket while the relay runs. New files go to the new place at once; the old one
stays as a fallback for reads. A background task then takes each file under its lock, copies it, checks the copy's hash
and only then deletes the original, so stopping at any point loses nothing and the move continues after a restart. A
switch waits for uploads that are just being stored, so no file ends up recorded but in neither place.

## Events in Postgres (`pg.rs`, `database.rs`)

Only events move; `kv`, `terms` and `seen` stay in LMDB. `Snap` and `WTx` decide once per use where events come from. Both
databases hold the same records under the same event numbers, so running queries, live subscriptions and the search
index carry over a switch.

- **Tables**: `event` (record plus the 8-byte keys of the indexes above), `tag`, `tomb`, and `meta`, one row with the next
  number, the count and the lease. Statements are sent with their types and nothing is prepared, as poolers need it.
- **One writer**: every transaction updates `meta` where the lease is still its own, or fails. A lease that wasn't renewed
  for 45 seconds is free; the same installation gets its own back at once after a crash.
- **Writes**: a batch reads all it needs in one round trip, decides in memory, and is sent as one transaction. If the
  connection ends during the commit, the batch number in `meta` tells whether it went through. Events and other
  changes don't share a batch there, so an outage only fails what needs events. For those that need both (groups),
  Postgres commits first.
- **Queries** fetch a page of at most 200 events per slice and filter, down to a whole second.
- **Moving**: event numbers are compared in blocks of 65,536 by count and sums; blocks that differ are compared number by
  number, and only the difference is copied. Deletions meanwhile are noted in a journal and repeated. The last few
  changes are copied between two write transactions, and then the switch is flipped. Interrupted copies go on after a
  restart.
- **History**: a random `lineage` tells whether two databases belong together. It changes on a restore, and when Postgres is
  given up, because the numbers mean different events from then on.

## Agents (`admin/mcp.rs`, `admin/agents.rs`)

`/mcp` speaks the stateless 2026-07-28 revision of the Model Context Protocol as well as the older ones that start with
`initialize`. Each tool is a row in a table that names one of the panel's API routes, so there is one set of permission
checks and one audit log. The relay is its own OAuth server: apps identify themselves with a metadata document or by
registering, which returns their data signed instead of storing it. Tokens are kept as hashes. A refresh token that
turns up a second time ends the connection.

## Backups (`backup.rs`)

LMDB writes a compacted snapshot into a pipe, from where it's compressed, encrypted if there's a passphrase
(Argon2id, ChaCha20-Poly1305 in numbered pieces) and written out, so no second copy is needed. A restore is unpacked and
checked next to the live data, which is swapped by renaming folders at the next start; the relay starts itself again for
that.
