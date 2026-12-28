# beamhop

A [Nostr](https://github.com/nostr-protocol/nips) relay, [Blossom](https://github.com/hzrd149/blossom) media server and
admin panel in a single binary, built for speed and low memory use.

- **Fast**: see the [benchmarks](docs/BENCHMARKS.md) against strfry and the previous TypeScript version.
- **Small**: about 2 MB of memory when idle, plus about 6 KB per connection.
- **Durable**: an event is on disk before the relay says `OK`.

| | |
| --- | --- |
| Relay | NIPs 1, 4, 5, 9, 11, 13, 17, 29, 40, 42, 45, 50, 56, 59, 62, 70, 77, 86, 98 |
| Media | BUD-01, 02, 04, 06, 08, 11, 12 on local disk or S3; thumbnails, quotas, optional metadata stripping |
| Admin | live dashboard, users and roles, reports, content, media, groups, invites, address rules, settings, audit log; sign in with a Nostr key, password + authenticator app, or passkey; installable, with push notifications |
| Agents | everything in the panel through [MCP](#let-an-agent-manage-it) at `/mcp`, with OAuth or API keys |
| Plugins | sandboxed [WebAssembly](plugins/README.md), with a spam filter included |

## Run it

With Docker:

```sh
docker build -t beamhop .
docker run -d --name beamhop -p 3334:3334 -v beamhop-data:/data \
  -e BEAMHOP_OWNERS=npub1... -e BEAMHOP_PUBLIC_URL=https://relay.example.com beamhop
```

From source (Rust 1.98+, a C compiler, and [Bun](https://bun.sh) for the admin panel):

```sh
(cd ui && bun install && bun run build)
cargo build --release
BEAMHOP_OWNERS=npub1... ./target/release/beamhop
```

Clients connect to `ws://localhost:3334`; the panel is at <http://localhost:3334/admin/>. Linux and macOS, x64 and arm64.

Put a reverse proxy with TLS in front of it, set `BEAMHOP_PUBLIC_URL` to the address people use, and set
`BEAMHOP_TRUST_PROXY=true` so limits apply to each visitor rather than to the proxy. With Caddy:

```
relay.example.com {
    reverse_proxy localhost:3334
}
```

## Configure it

Everything except what's needed to start is changed live in the panel: limits, access, content rules and retention under
Settings, where events and uploads are kept (see below; both move while the relay runs) under Storage,
and the public address, proxy, metrics, log, location database and backups under Server.

The first values come from `beamhop.config.json`, then environment variables, then flags. What an owner changes in the
panel wins over them; `beamhop server reset`, with the relay stopped, undoes the Server page if it locked you out.

Only staff can upload files until you change that under Settings, Media. Keys are free to make, so when everyone may
upload, the quota per person holds nobody back: all uploads together stay below 100 GiB, and 1 GiB of the disk stays free,
unless you choose other limits.

| Variable | In the file | Default |
| --- | --- | --- |
| `BEAMHOP_PORT`, `BEAMHOP_HOST` | `port`, `host` | `3334`, `0.0.0.0` |
| `BEAMHOP_PUBLIC_URL` | `publicUrl` | `http://localhost:<port>` |
| `BEAMHOP_OWNERS` | `owners` | comma-separated npub or hex keys with full access |
| `BEAMHOP_DATA_DIR` | `dataDir` | `data` |
| `BEAMHOP_TRUST_PROXY` | `trustProxy` | `false` |
| `BEAMHOP_PROXY_IP_HEADER` | `proxyIpHeader` | `x-forwarded-for` (its last entry) |
| `BEAMHOP_TRUSTED_PROXIES` | `trustedProxies` | loopback and private networks |
| `BEAMHOP_RELAY_SECRET_KEY` | `relaySecretKey` | created on first start |
| `BEAMHOP_ADMIN_ENABLED` | `admin` | `true` |
| `BEAMHOP_METRICS_TOKEN` | `metricsToken` | unset: `/metrics` only answers this machine |
| `BEAMHOP_METRICS_RETENTION_DAYS` | `metricsRetentionDays` | `30` |
| `BEAMHOP_GEOIP_DB` | `geoipDb` | path of a GeoLite2 or DB-IP city `.mmdb` file, for the map |
| `BEAMHOP_PLUGINS_DIR` | `pluginsDir` | `plugins` in the data folder |
| `BEAMHOP_BLOSSOM_ENABLED`, `BEAMHOP_BLOSSOM_PATH` | `blossom.enabled`, `blossom.path` | `true`, `blobs` in the data folder |
| `BEAMHOP_S3_ENDPOINT`, `_REGION`, `_BUCKET`, `_ACCESS_KEY_ID`, `_SECRET_ACCESS_KEY`, `_PUBLIC_URL` | `blossom.s3.*` | unset: local disk |
| `BEAMHOP_PUSH_SUBJECT` | `pushSubject` | contact address sent to push services |
| `BEAMHOP_WORKERS`, `BEAMHOP_QUERY_THREADS` | `workers`, `queryThreads` | one per core |
| `BEAMHOP_DB_MAX_GIB` | `dbMaxGib` | `1024`: largest size the database may reach |
| `BEAMHOP_LOG_LEVEL`, `BEAMHOP_LOG_FORMAT` | `logLevel`, `logFormat` | `info`, `text` (or `json`) |

## Keep events in Postgres

Events are in a built-in database (LMDB) in the data folder, which is the fastest and needs no care. An owner can move them
to PostgreSQL, or a compatible database, on the Storage page: enter `postgres://user:password@host/database`, test it, and
watch the copy. The relay keeps running and changes over when everything is there. Going back works the same way, and
only copies what changed.

- Settings, people, groups, sessions and the search index stay in the data folder, so keep that too.
- The built-in database keeps the copy it had. Backups bring it up to date first, so they are complete, and restore into it.
- While Postgres can't be reached, new events are refused, never lost silently, and the panel still works. If it's gone for
  good, the panel can go on with the older copy.
- Every query waits for the network: put the database close to the relay. One relay at a time uses a schema.
- Add `?sslmode=require` to encrypt the connection, or `verify-full` to also insist on a valid certificate. Poolers such as
  PgBouncer work, in transaction mode too. The user needs the right to create a schema, or an existing one to use.

## Let an agent manage it

An owner turns agents on per admin, on the Admins page. Then add `https://relay.example.com/mcp` to Claude or another
MCP client: it opens the panel, where you choose between read-only and full access, and whether it may do sensitive things such
as changing roles or storage, or reading private groups and messages. For clients that can't open a sign-in page, create an API key on the Agents page:

```sh
claude mcp add --transport http relay https://relay.example.com/mcp                     # signs in with OAuth
claude mcp add --transport http relay https://relay.example.com/mcp --header "Authorization: Bearer bhk_..."
```

An agent never can do more than the admin it acts for, and the audit log names it.

## Move it to another server

A backup is one file with the events, people, settings, groups, plugins and the relay's own key. Make and restore it on
the Server page, or:

```sh
beamhop backup relay.beamhop --encrypt     # while the relay runs, with the configuration the server has
beamhop restore relay.beamhop              # on the new server, before starting it; --address here to not keep the address
```

**Uploaded files are not part of it.** Files in an S3 bucket stay there and keep working. For files on disk, copy the
folder shown on the Storage page (`blobs` in the data folder) to the new server yourself.

The Server page also sets up **daily backups to an S3 bucket**: encrypted, with the newest few kept.

What belongs to the machine isn't carried over: port, data folder, threads and proxy settings from the configuration.
Stop the old relay before the new one takes over its name.

## Look after it

```sh
beamhop admin add npub1... --role moderator
beamhop admin password npub1...            # reads the password from stdin
beamhop user ban npub1... --reason spam
beamhop settings '{"limits":{"maxLimit":1000}}'
beamhop export > events.jsonl
beamhop import < events.jsonl
beamhop server reset                       # server settings as configured again, with the relay stopped
beamhop compact folder/                    # a compacted copy of the database; safe while the relay runs
```

Stop the relay before commands that change its data, or use the panel.

- `GET /health` answers 200 when the database responds, `GET /health/live` whenever the process does.
- `GET /metrics` is for Prometheus. `beamhop_memory_private_bytes` is what the relay itself uses;
  `beamhop_memory_rss_bytes` includes cached database pages, which the system takes back when it needs them.
- To move the events of a previous beamhop version, run `beamhop export` there and `beamhop import` here.

## Develop

```sh
cargo test --profile fast                                # unit and end-to-end tests
cargo run --release --example load -- ws://127.0.0.1:3334   # load generator, works with any relay
(cd ui && bun run dev)                                   # panel with live reload
```

[How it works](docs/ARCHITECTURE.md) · [Benchmarks](docs/BENCHMARKS.md) · [Plugins](plugins/README.md) · MIT licensed
