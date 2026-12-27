# Plugins

A plugin is one WebAssembly file, and its file name is its name. Install, enable, configure and remove plugins on the
Plugins page of the admin panel, which keeps them in `<data dir>/plugins`. Files put there or in `pluginsDir` by hand show
up on that page too, without a restart.

Plugins run in a sandbox: no files, no network, 64 MB of memory, 200 ms per call. One that crashes or takes too long is
restarted, and the event it was looking at is refused.

## In Rust

`sdk/` does the plumbing. `spam-filter/` is a complete example.

```rust
use beamhop_plugin::{Decision, Incoming, Plugin, plugin, serde_json::Value};

#[derive(Default)]
struct NoShouting;

impl Plugin for NoShouting {
    const VERSION: &str = "1.0.0";
    const DESCRIPTION: &str = "Refuses posts in capitals.";
    type Settings = Value;
    fn on_event(&mut self, m: Incoming) -> Decision {
        let c = &m.event.content;
        if c.len() > 20 && c.to_uppercase() == *c { Decision::Reject("blocked: no shouting".into()) } else { Decision::Next }
    }
}
plugin!(NoShouting: write);
```

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/spam_filter.wasm ../data/plugins/spam-filter.wasm
```

## In any language

Strings are UTF-8 in the module's memory. A `u64` result is `address << 32 | length`; 0 means nothing.

| Export | When | Input → result |
| --- | --- | --- |
| `memory` | required | |
| `alloc(len) → address` | required | room for the relay to write into |
| `describe() → u64` | required, once | `{"version","description","settingsSchema"}` |
| `configure(at, len)` | at start and when settings change | the settings as JSON |
| `on_event(at, len) → u64` | before an event is stored | `{"event","ip","authed","member","role","firstSeen"}` → `{"action":"accept"\|"reject"\|"shadow","reason"}` or 0 |
| `can_read(at, len) → u32` | before an event is sent | `{"event","authed"}` → 0 hides it |
| `on_stored(at, len)` | after an event is stored | the event |
| `on_timer()` | every minute | |
| `http(at, len) → u64` | requests to `/plugins/<name>/…` | `{"method","path","query","ip","body"}` → `{"status","contentType","body"}` |

Imports from the module `beamhop`: `log(at, len)`, `now_ms() → u64`, `random() → u64`, `kv_set(key, len, value, len)`,
`kv_get(key, len) → u64`.

Exporting `can_read` makes every read slower, since each event passes through the plugin for each reader.
