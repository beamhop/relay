//! Plugins: WebAssembly modules in the plugins folder, sandboxed, with a time limit per call and a memory limit.
//! The engine is only created once a plugin is enabled. The interface is described in plugins/README.md.
use crate::app::App;
use crate::config::Config;
use crate::event::{Event, EventRef};
use crate::http::{Req, Resp, json_reply, reply};
use crate::store::Store;
use crate::util::{Key32, hex};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;
use wasmtime::{Caller, Config as WasmConfig, Engine, Instance, Linker, Memory, Module, StoreLimits, StoreLimitsBuilder, TypedFunc};

pub enum Decision {
    Next,
    /// skip the built-in content rules
    Accept,
    Reject(String),
    Shadow,
}

const MEMORY: usize = 64 << 20;
/// Clock ticks (of 10 ms) one call may take.
const TICKS: u64 = 20;
const MAX_MESSAGE: usize = 4 << 20;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct About {
    name: String,
    version: String,
    description: String,
    settings_schema: Option<Value>,
}

struct Host {
    limits: StoreLimits,
    name: String,
    app: Arc<OnceLock<Weak<App>>>,
}
struct Running {
    store: wasmtime::Store<Host>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    on_event: Option<TypedFunc<(u32, u32), u64>>,
    can_read: Option<TypedFunc<(u32, u32), u32>>,
    on_stored: Option<TypedFunc<(u32, u32), ()>>,
    on_timer: Option<TypedFunc<(), ()>>,
    configure: Option<TypedFunc<(u32, u32), ()>>,
    http: Option<TypedFunc<(u32, u32), u64>>,
}
pub struct Plugin {
    name: String,
    reads: bool,
    writes: bool,
    stored: bool,
    run: Mutex<Running>,
}

/// What the panel shows, also for plugins that are off.
struct Entry {
    about: About,
    file: PathBuf,
    /// put there by the panel, which may also remove it
    uploaded: bool,
    error: Option<String>,
}

pub struct Plugins {
    /// the configured folder, and the one the panel uploads to
    dirs: [Option<PathBuf>; 2],
    entries: Mutex<BTreeMap<String, Entry>>,
    active: ArcSwap<Vec<Arc<Plugin>>>,
    /// some running plugin hides events from readers
    reads: AtomicBool,
    engine: OnceLock<Engine>,
    app: Arc<OnceLock<Weak<App>>>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    enabled: bool,
    values: Map<String, Value>,
}

impl Running {
    /// Copies `data` into the plugin and calls one of its functions with it.
    fn write(&mut self, data: &[u8]) -> Result<(u32, u32), String> {
        self.store.set_epoch_deadline(TICKS);
        let at = self.alloc.call(&mut self.store, data.len() as u32).map_err(|e| trap(&e))?;
        self.memory.write(&mut self.store, at as usize, data).map_err(|_| "alloc returned bad memory")?;
        Ok((at, data.len() as u32))
    }
    /// A result is `address << 32 | length`.
    fn read(&mut self, r: u64) -> Result<Vec<u8>, String> {
        let (at, n) = ((r >> 32) as usize, r as u32 as usize);
        if n > MAX_MESSAGE {
            return Err("result too large".into());
        }
        self.memory.data(&self.store).get(at..at + n).map(<[u8]>::to_vec).ok_or_else(|| "result outside memory".into())
    }
}
fn trap(e: &wasmtime::Error) -> String {
    match e.downcast_ref::<wasmtime::Trap>() {
        Some(wasmtime::Trap::Interrupt) => "took too long".into(),
        Some(t) => t.to_string(),
        None => e.to_string(),
    }
}

impl Plugins {
    pub fn new(cfg: &Config, _: &Store) -> Result<Plugins, String> {
        let p = Plugins {
            entries: Default::default(), active: Default::default(), reads: false.into(), engine: OnceLock::new(), app: Default::default(),
            dirs: [cfg.plugins_dir.clone(), Some(cfg.data_dir.join("plugins"))],
        };
        p.scan();
        Ok(p)
    }
    /// Looks for new and removed files. One uploaded in the panel wins over a configured one of the same name.
    fn scan(&self) {
        let mut found = BTreeMap::new();
        for (i, dir) in self.dirs.iter().enumerate() {
            for f in dir.iter().flat_map(std::fs::read_dir).flatten().flatten().map(|f| f.path()) {
                if f.extension().is_some_and(|e| e == "wasm") {
                    found.insert(f.file_stem().unwrap_or_default().to_string_lossy().into_owned(), (f, i == 1));
                }
            }
        }
        let mut e = self.entries.lock();
        e.retain(|n, _| found.contains_key(n));
        for (name, (file, uploaded)) in found {
            let about = About { name: name.clone(), ..Default::default() };
            let x = e.entry(name).or_insert(Entry { about, file: file.clone(), uploaded, error: None });
            (x.file, x.uploaded) = (file, uploaded);
        }
    }
    /// Every installed file by name.
    pub fn files(&self) -> Vec<(String, PathBuf)> {
        self.scan();
        self.entries.lock().iter().map(|(n, e)| (n.clone(), e.file.clone())).collect()
    }
    /// Installs a plugin or replaces it by another version, which then runs if the previous one did.
    pub async fn install(&self, app: &Arc<App>, name: &str, wasm: Vec<u8>) -> Result<(), String> {
        if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
            return Err("a plugin's name can use a-z, 0-9, - and _".into());
        }
        if !wasm.starts_with(b"\0asm") && !wasm.trim_ascii_start().starts_with(b"(") {
            return Err("this isn't a WebAssembly (.wasm) file".into());
        }
        let dir = self.dirs[1].clone().ok_or("no plugin folder")?;
        let (to, tmp) = (dir.join(format!("{name}.wasm")), dir.join(format!("{name}.new")));
        let on = self.active.load().iter().any(|p| p.name == name);
        let r = tokio::task::block_in_place(|| {
            std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&tmp, &wasm)).map_err(|e| format!("{}: {e}", tmp.display()))?;
            // nothing that can't run replaces something that does
            let about = self.load(name, &tmp).map(|x| x.0);
            let about = about.inspect_err(|_| drop(std::fs::remove_file(&tmp)))?;
            std::fs::rename(&tmp, &to).map_err(|e| e.to_string())?;
            Ok::<_, String>(about)
        });
        let about = r?;
        self.scan();
        if let Some(e) = self.entries.lock().get_mut(name) {
            (e.about, e.error) = (about, None);
        }
        if on { tokio::task::block_in_place(|| self.start_one(app, name)) } else { Ok(()) }
    }
    pub async fn uninstall(&self, app: &Arc<App>, name: &str) -> Result<(), String> {
        let file = self.entries.lock().get(name).map(|e| (e.file.clone(), e.uploaded)).ok_or("no such plugin")?;
        if !file.1 {
            return Err("this plugin comes with the relay's configuration; turn it off instead".into());
        }
        self.set_enabled(app, name, false).await?;
        std::fs::remove_file(&file.0).map_err(|e| e.to_string())?;
        self.scan();
        let n = name.to_string();
        app.writer.run(move |w| {
            w.kv_del("plugin", &n)?;
            let ns = format!("plugin-{n}");
            let mut keys = Vec::new();
            w.store.kv_scan(&ns, None, false, |k, _| {
                keys.push(k.to_string());
                true
            })?;
            keys.iter().try_for_each(|k| w.kv_del(&ns, k).map(|_| ()))
        }).await
    }

    fn engine(&self) -> Result<&Engine, String> {
        if let Some(e) = self.engine.get() {
            return Ok(e);
        }
        let mut c = WasmConfig::new();
        c.epoch_interruption(true).max_wasm_stack(512 << 10).memory_reservation(MEMORY as u64).memory_guard_size(64 << 10);
        let e = Engine::new(&c).map_err(|e| e.to_string())?;
        let clock = e.weak();
        std::thread::Builder::new().name("plugin-clock".into()).stack_size(64 << 10).spawn(move || {
            while let Some(e) = clock.upgrade() {
                e.increment_epoch();
                drop(e);
                std::thread::sleep(Duration::from_millis(10));
            }
        }).map_err(|e| e.to_string())?;
        Ok(self.engine.get_or_init(|| e))
    }

    fn load(&self, name: &str, file: &PathBuf) -> Result<(About, Plugin), String> {
        let engine = self.engine()?;
        let module = Module::from_file(engine, file).map_err(|e| format!("not a usable plugin: {e}"))?;
        let limits = StoreLimitsBuilder::new().memory_size(MEMORY).instances(1).tables(4).memories(1).build();
        let mut store = wasmtime::Store::new(engine, Host { limits, name: name.into(), app: self.app.clone() });
        store.limiter(|h| &mut h.limits);
        store.set_epoch_deadline(TICKS * 5);
        let mut l: Linker<Host> = Linker::new(engine);
        let err = |e: wasmtime::Error| trap(&e);
        l.func_wrap("beamhop", "log", |mut c: Caller<Host>, at: u32, n: u32| {
            if let Some(s) = guest(&mut c, at, n) {
                crate::log::info(&format!("plugin:{}", c.data().name), &String::from_utf8_lossy(&s[..s.len().min(2000)]));
            }
        }).map_err(err)?;
        l.func_wrap("beamhop", "now_ms", crate::util::now_ms).map_err(err)?;
        l.func_wrap("beamhop", "random", rand::random::<u64>).map_err(err)?;
        // a small store of the plugin's own, kept across restarts
        l.func_wrap("beamhop", "kv_set", |mut c: Caller<Host>, ka: u32, kn: u32, va: u32, vn: u32| {
            let (Some(k), Some(v)) = (guest(&mut c, ka, kn), guest(&mut c, va, vn)) else { return };
            let (Ok(k), Ok(v)) = (String::from_utf8(k), String::from_utf8(v)) else { return };
            if k.len() > 200 || v.len() > 64 << 10 {
                return;
            }
            if let Some(app) = c.data().app.get().and_then(Weak::upgrade) {
                let ns = format!("plugin-{}", c.data().name);
                app.writer.submit(move |w| if v.is_empty() { w.kv_del(&ns, &k).map(|_| ()) } else { w.kv_put(&ns, &k, &v) }, |_| {});
            }
        }).map_err(err)?;
        l.func_wrap("beamhop", "kv_get", |mut c: Caller<Host>, at: u32, n: u32| -> wasmtime::Result<u64> {
            let k = guest(&mut c, at, n).and_then(|k| String::from_utf8(k).ok()).filter(|k| k.len() <= 200);
            let app = c.data().app.get().and_then(Weak::upgrade);
            let (Some(k), Some(app)) = (k, app) else { return Ok(0) };
            let Some(v) = app.store.kv_get::<String>(&format!("plugin-{}", c.data().name), &k) else { return Ok(0) };
            let Some(alloc) = c.get_export("alloc").and_then(|e| e.into_func()) else { return Ok(0) };
            let at = alloc.typed::<u32, u32>(&c)?.call(&mut c, v.len() as u32)?;
            if let Some(m) = c.get_export("memory").and_then(|m| m.into_memory()) {
                m.write(&mut c, at as usize, v.as_bytes())?;
            }
            Ok((at as u64) << 32 | v.len() as u64)
        }).map_err(err)?;
        let i: Instance = l.instantiate(&mut store, &module).map_err(|e| format!("can't start: {}", trap(&e)))?;
        let memory = i.get_memory(&mut store, "memory").ok_or("the plugin exports no memory")?;
        let alloc = i.get_typed_func(&mut store, "alloc").map_err(|_| "the plugin exports no alloc function")?;
        let describe: TypedFunc<(), u64> = i.get_typed_func(&mut store, "describe").map_err(|_| "the plugin exports no describe function")?;
        macro_rules! f { ($n:expr) => { i.get_typed_func(&mut store, $n).ok() }; }
        let (on_event, can_read, on_stored, on_timer, configure, http) = (f!("on_event"), f!("can_read"), f!("on_stored"), f!("on_timer"), f!("configure"), f!("http"));
        let mut run = Running { store, memory, alloc, on_event, can_read, on_stored, on_timer, configure, http };
        let r = describe.call(&mut run.store, ()).map_err(|e| trap(&e))?;
        let mut about: About = serde_json::from_slice(&run.read(r)?).map_err(|e| format!("describe returned bad JSON: {e}"))?;
        about.name = name.into();
        let p = Plugin { name: name.into(), reads: run.can_read.is_some(), writes: run.on_event.is_some(), stored: run.on_stored.is_some(), run: Mutex::new(run) };
        Ok((about, p))
    }

    fn start_one(&self, app: &Arc<App>, name: &str) -> Result<(), String> {
        let file = self.entries.lock().get(name).map(|e| e.file.clone()).ok_or("no such plugin")?;
        let r = self.load(name, &file).and_then(|(about, p)| {
            let mut saved: Saved = app.store.kv_get("plugin", name).unwrap_or_default();
            defaults(about.settings_schema.as_ref(), &mut saved.values);
            p.configure(&saved.values)?;
            Ok((about, p))
        });
        let mut entries = self.entries.lock();
        let e = entries.get_mut(name).ok_or("no such plugin")?;
        match r {
            Ok((about, p)) => {
                (e.about, e.error) = (about, None);
                let mut v: Vec<_> = self.active.load().iter().filter(|x| x.name != name).cloned().collect();
                v.push(Arc::new(p));
                v.sort_by(|a, b| a.name.cmp(&b.name));
                self.set_active(v);
                Ok(())
            }
            Err(m) => {
                e.error = Some(m.clone());
                Err(m)
            }
        }
    }
    fn set_active(&self, v: Vec<Arc<Plugin>>) {
        self.reads.store(v.iter().any(|p| p.reads), Relaxed);
        self.active.store(Arc::new(v));
    }

    // ---------------------------------------------------------- hooks

    pub fn filters_reads(&self) -> bool {
        self.reads.load(Relaxed)
    }
    fn failed(&self, p: &Plugin, what: &str, m: &str) {
        crate::log::error("plugins", &format!("{} failed in {what}: {m}", p.name));
        // a trapped instance is unusable: start over with a fresh one
        if let Some(app) = self.app.get().and_then(Weak::upgrade) {
            app.alert("warning", &format!("Plugin {} failed", p.name), &format!("{what}: {m}"));
            let name = p.name.clone();
            app.clone().rt.spawn_blocking(move || {
                if app.plugins.active.load().iter().any(|x| x.name == name) {
                    let _ = app.plugins.start_one(&app, &name);
                }
            });
        }
    }
    /// The first plugin with an opinion decides. One that fails lets nothing through.
    pub fn write(&self, ev: &Event, ip: Option<IpAddr>, authed: &[Key32]) -> Decision {
        let active = self.active.load();
        if !active.iter().any(|p| p.writes) {
            return Decision::Next;
        }
        let v = ev.view();
        let (mut member, mut role, mut first) = (false, None, 0);
        if let Some(app) = self.app.get().and_then(Weak::upgrade) {
            member = app.users.is_member(v.pubkey());
            role = app.users.role(v.pubkey()).map(crate::admin::role_name);
            first = app.store.read().ok().and_then(|t| app.store.seen(&t, v.pubkey())).map_or(0, |s| s.0);
        }
        let mut msg = Vec::with_capacity(v.json().len() + 200);
        msg.extend_from_slice(b"{\"event\":");
        msg.extend_from_slice(v.json());
        let rest = json!({ "ip": ip.map(|i| i.to_string()), "authed": authed.iter().map(|a| hex(a)).collect::<Vec<_>>(), "member": member, "role": role, "firstSeen": first }).to_string();
        msg.push(b',');
        msg.extend_from_slice(&rest.as_bytes()[1..]);
        #[derive(Deserialize)]
        struct Answer {
            action: String,
            #[serde(default)]
            reason: String,
        }
        for p in active.iter().filter(|p| p.writes) {
            let r = (|| {
                let mut run = p.run.lock();
                let a = run.write(&msg)?;
                let f = run.on_event.clone().ok_or("no on_event")?;
                let r = f.call(&mut run.store, a).map_err(|e| trap(&e))?;
                if r == 0 {
                    return Ok(None);
                }
                serde_json::from_slice::<Answer>(&run.read(r)?).map(Some).map_err(|e| format!("bad answer: {e}"))
            })();
            match r {
                Ok(None) => {}
                Ok(Some(a)) => match a.action.as_str() {
                    "accept" => return Decision::Accept,
                    "reject" => return Decision::Reject(a.reason),
                    "shadow" => return Decision::Shadow,
                    _ => {}
                },
                Err(m) => {
                    self.failed(p, "on_event", &m);
                    return Decision::Reject("error: a relay policy failed, try again".into());
                }
            }
        }
        Decision::Next
    }
    pub fn visible(&self, e: EventRef, authed: &[Key32]) -> bool {
        if !self.filters_reads() {
            return true;
        }
        let who = json!(authed.iter().map(|a| hex(a)).collect::<Vec<_>>()).to_string();
        let msg = [b"{\"event\":", e.json(), b",\"authed\":", who.as_bytes(), b"}"].concat();
        self.active.load().iter().filter(|p| p.reads).all(|p| {
            let r = (|| {
                let mut run = p.run.lock();
                let a = run.write(&msg)?;
                let f = run.can_read.clone().ok_or("no can_read")?;
                f.call(&mut run.store, a).map_err(|e| trap(&e))
            })();
            r.map_or_else(|m| { self.failed(p, "can_read", &m); false }, |r| r != 0)
        })
    }
    pub fn stored(&self, e: &Event) {
        for p in self.active.load().iter().filter(|p| p.stored) {
            let r = (|| {
                let mut run = p.run.lock();
                let a = run.write(e.view().json())?;
                let f = run.on_stored.clone().ok_or("no on_stored")?;
                f.call(&mut run.store, a).map_err(|e| trap(&e))
            })();
            if let Err(m) = r {
                self.failed(p, "on_stored", &m);
            }
        }
    }

    // ---------------------------------------------------------- management

    pub fn list(&self) -> Vec<Value> {
        self.scan();
        let active = self.active.load();
        self.entries.lock().iter().map(|(n, e)| {
            let on = active.iter().any(|p| p.name == *n);
            json!({
                "name": n, "version": e.about.version, "description": e.about.description, "enabled": on || e.error.is_some(),
                "status": if on { "running" } else if e.error.is_some() { "error" } else { "disabled" }, "error": e.error, "uploaded": e.uploaded, "settingsSchema": e.about.settings_schema,
                "hooks": active.iter().find(|p| p.name == *n).map(|p| json!({ "write": p.writes, "read": p.reads, "stored": p.stored })),
            })
        }).collect()
    }
    pub async fn set_enabled(&self, app: &Arc<App>, name: &str, on: bool) -> Result<(), String> {
        if !self.entries.lock().contains_key(name) {
            return Err("no such plugin".into());
        }
        if on {
            tokio::task::block_in_place(|| self.start_one(app, name))?;
        } else {
            self.set_active(self.active.load().iter().filter(|p| p.name != name).cloned().collect());
            if let Some(e) = self.entries.lock().get_mut(name) {
                e.error = None;
            }
        }
        let n = name.to_string();
        app.writer.run(move |w| {
            let mut s: Saved = w.kv_get("plugin", &n)?.unwrap_or_default();
            s.enabled = on;
            w.kv_put("plugin", &n, &s)
        }).await
    }
    pub fn settings(&self, name: &str) -> Option<(Value, Value)> {
        let app = self.app.get()?.upgrade()?;
        let e = self.entries.lock();
        let schema = e.get(name)?.about.settings_schema.clone();
        let mut s: Saved = app.store.kv_get("plugin", name).unwrap_or_default();
        defaults(schema.as_ref(), &mut s.values);
        Some((Value::Object(s.values), schema.unwrap_or(Value::Null)))
    }
    pub async fn update_settings(&self, app: &Arc<App>, name: &str, patch: &Map<String, Value>) -> Result<(), String> {
        let schema = self.entries.lock().get(name).ok_or("no such plugin")?.about.settings_schema.clone();
        let mut s: Saved = app.store.kv_get("plugin", name).unwrap_or_default();
        for (k, v) in patch {
            check(schema.as_ref().map_or(&Value::Null, |s| &s["properties"][k]), v).map_err(|m| format!("{k}: {m}"))?;
            s.values.insert(k.clone(), v.clone());
        }
        defaults(schema.as_ref(), &mut s.values);
        if let Some(p) = self.active.load().iter().find(|p| p.name == name) {
            tokio::task::block_in_place(|| p.configure(&s.values))?;
        }
        let n = name.to_string();
        app.writer.run(move |w| w.kv_put("plugin", &n, &s)).await
    }
}

impl Plugin {
    fn configure(&self, values: &Map<String, Value>) -> Result<(), String> {
        let mut run = self.run.lock();
        let Some(f) = run.configure.clone() else { return Ok(()) };
        let a = run.write(&serde_json::to_vec(values).unwrap_or_default())?;
        f.call(&mut run.store, a).map_err(|e| trap(&e))
    }
    fn timer(&self) -> Result<(), String> {
        let mut run = self.run.lock();
        let Some(f) = run.on_timer.clone() else { return Ok(()) };
        run.store.set_epoch_deadline(TICKS);
        f.call(&mut run.store, ()).map_err(|e| trap(&e))
    }
}

fn guest(c: &mut Caller<Host>, at: u32, n: u32) -> Option<Vec<u8>> {
    let m = c.get_export("memory")?.into_memory()?;
    if n as usize > MAX_MESSAGE {
        return None;
    }
    m.data(&c).get(at as usize..at as usize + n as usize).map(<[u8]>::to_vec)
}

/// Fills in the schema's defaults.
fn defaults(schema: Option<&Value>, values: &mut Map<String, Value>) {
    for (k, p) in schema.and_then(|s| s["properties"].as_object()).into_iter().flatten() {
        if !values.contains_key(k) && !p["default"].is_null() {
            values.insert(k.clone(), p["default"].clone());
        }
    }
}
/// The parts of JSON Schema that plugin settings use.
fn check(s: &Value, v: &Value) -> Result<(), String> {
    if s.is_null() {
        return Err("unknown setting".into());
    }
    let ok = match s["type"].as_str() {
        Some("string") => v.is_string(),
        Some("boolean") => v.is_boolean(),
        Some("integer") => v.is_i64() || v.is_u64(),
        Some("number") => v.is_number(),
        Some("array") => v.is_array(),
        Some("object") => v.is_object(),
        _ => true,
    };
    if !ok {
        return Err(format!("must be of type {}", s["type"].as_str().unwrap_or("")));
    }
    if let Some(e) = s["enum"].as_array() {
        if !e.contains(v) {
            return Err("not one of the allowed values".into());
        }
    }
    if let Some(n) = v.as_f64() {
        if s["minimum"].as_f64().is_some_and(|m| n < m) || s["maximum"].as_f64().is_some_and(|m| n > m) {
            return Err("out of range".into());
        }
    }
    if let (Some(a), false) = (v.as_array(), s["items"].is_null()) {
        a.iter().try_for_each(|x| check(&s["items"], x))?;
    }
    Ok(())
}

/// Starts the enabled plugins and their timers.
pub fn start(app: &Arc<App>) {
    let _ = app.plugins.app.set(Arc::downgrade(app));
    let names: Vec<String> = app.plugins.entries.lock().keys().cloned().collect();
    for n in &names {
        if app.store.kv_get::<Saved>("plugin", n).is_some_and(|s| s.enabled) {
            if let Err(e) = app.plugins.start_one(app, n) {
                crate::log::error("plugins", &format!("{n}: {e}"));
                // a policy that can't run must not silently stop applying
                app.alert("critical", &format!("Plugin {n} didn't start"), &e);
            }
        }
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let a = app.clone();
            let _ = tokio::task::spawn_blocking(move || {
                for p in a.plugins.active.load().iter() {
                    if let Err(m) = p.timer() {
                        a.plugins.failed(p, "on_timer", &m);
                    }
                }
            }).await;
        }
    });
}

/// `/plugins/<name>/...`: pages a plugin serves itself.
pub async fn route(app: Arc<App>, mut r: Req) -> Resp {
    let path = r.path.clone();
    let mut it = path["/plugins/".len()..].splitn(2, '/');
    let (name, rest) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let Some(p) = app.plugins.active.load().iter().find(|p| p.name == name).cloned() else { return reply(404, "text/plain", "not found") };
    if p.run.lock().http.is_none() {
        return reply(404, "text/plain", "not found");
    }
    let body = match r.read(1 << 20).await {
        Ok(b) => b,
        Err(e) => return e,
    };
    let msg = json!({ "method": r.method.as_str(), "path": format!("/{rest}"), "query": r.query, "ip": r.ip.to_string(), "body": String::from_utf8_lossy(&body) }).to_string();
    let a = app.clone();
    let out = tokio::task::spawn_blocking(move || {
        let r = (|| {
            let mut run = p.run.lock();
            let at = run.write(msg.as_bytes())?;
            let f = run.http.clone().ok_or("no http")?;
            let r = f.call(&mut run.store, at).map_err(|e| trap(&e))?;
            serde_json::from_slice::<Value>(&run.read(r)?).map_err(|e| format!("bad answer: {e}"))
        })();
        if let Err(m) = &r {
            a.plugins.failed(&p, "http", m);
        }
        r
    }).await;
    let Ok(Ok(v)) = out else { return json_reply(502, &json!({ "error": "the plugin failed" })) };
    let status = v["status"].as_u64().filter(|s| (200..600).contains(s)).unwrap_or(200) as u16;
    // plugin pages share the panel's origin, so they never get to run scripts there
    let kind = match v["contentType"].as_str().unwrap_or("") {
        t if t.starts_with("application/json") => "application/json",
        t if t.starts_with("text/html") => "text/html; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    };
    crate::http::with(reply(status, kind, v["body"].as_str().unwrap_or("").to_string()), &[("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; img-src https: data:; sandbox"), ("access-control-allow-origin", "*")])
}
