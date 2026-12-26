# Benchmarks

beamhop 0.2 against [strfry](https://github.com/hoytech/strfry) (commit 1d71b84, just after 1.1.4) and the previous
TypeScript beamhop (0.1, on Bun 1.4 with SQLite). Same machine for all: 4 virtual cores, 16 GB of memory, Linux. The load
generator ran on that machine too and took its share of the CPU, so read these as comparisons, not as limits.

The data: 300,000 signed events from 2,000 authors, a mix of notes, replies, reactions and reposts (100,000 for the
TypeScript version, which would have needed six minutes to load them all). Rate limits were off everywhere. beamhop also kept its
full-text index up to date, which strfry doesn't have.

## Speed

| | beamhop | strfry | TypeScript |
| --- | ---: | ---: | ---: |
| Writes, 32 connections, events/s | **23,728** | 11,490 | 802 |
| Writes, one at a time, events/s | **1,846** | 1,161 | 612 |
| Events it already has, events/s | **473,324** | 23,438 | 1,183 |
| Feed: 300 authors, 50 events, requests/s | **9,740** | 2,040 | 785 |
| Thread: replies to an event, requests/s | **41,567** | 8,684 | 1,086 |
| Profile: one author's last 20, requests/s | **99,386** | 35,618 | 4,707 |
| Mentions of someone, requests/s | **36,496** | 8,240 | 1,574 |
| Latest 100 notes, requests/s | **41,130** | 4,512 | 1,086 |
| Live delivery to 1,000 subscribers, events/s | **2,692,124** | 274,800 | 88,572 |

Queries ran on 32 connections, each sending the next request when the previous one was complete. An event counts as
written once the relay answered `OK`, which beamhop and strfry only do once it is on disk.

## Memory

Private memory: what the process itself uses, without cached database pages.

| | beamhop | strfry | TypeScript |
| --- | ---: | ---: | ---: |
| Just started | **1.5 MB** | 2.7 MB | 52 MB |
| 5,000 connections with 2 subscriptions each | **32 MB** | 91 MB | 405 MB |
| Peak during live delivery | **7 MB** | 52 MB | 87 MB |
| Peak while writing | 36 MB | **30 MB** | at least 149 MB |
| Peak while answering queries | 20 MB | **8 MB** | 133 MB |
| Database on disk, 300,000 events | **347 MB** | 496 MB | |

strfry uses less while writing and answering queries at full speed: beamhop builds a search index as it writes, and prepares up
to 128 KB of results per connection.

## With more data and more connections

beamhop alone, with 3.4 million events (3.7 GB on disk):

| | |
| --- | ---: |
| Feed / thread / profile / mentions / latest, requests/s | 6,026 / 7,222 / 85,516 / 29,620 / 30,745 |
| Private memory after that | 15 MB |
| 10,000 connections with 2 subscriptions each | 67 MB |
| Importing 100,000 more events | 9 to 24 s |

Threads are slower here because each one now returns the full 200 events.

At this size the disk sets the pace of writing: every event touches about ten places in the indexes, and importing the 3 million
took 13 minutes, 3,700 events/s including the time to generate them. The test machine's disk manages about 1,600 small synced
writes a second; a local NVMe drive is much faster. strfry wasn't measured at this size, and neither relay beyond it.

## Run them yourself

```sh
cargo build --release --example load
./target/release/examples/load gen 300000 > events.jsonl
./target/release/beamhop settings '{"limits":{"eventsPerMinute":0,"reqPerMinute":0,"connectionsPerIp":0}}'
./target/release/beamhop &
./target/release/examples/load ws://127.0.0.1:3334 write --file events.jsonl
./target/release/examples/load ws://127.0.0.1:3334 query
./target/release/examples/load ws://127.0.0.1:3334 fanout
./target/release/examples/load ws://127.0.0.1:3334 idle --conns 5000
```

strfry ran with its default configuration, except that `nofiles` was set to 0 because the machine doesn't allow its default.
