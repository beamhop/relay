//! Write beamhop plugins in Rust. Implement [`Plugin`] and hand it to [`plugin!`]; see `plugins/spam-filter`.
//! The raw interface, for other languages, is described in `plugins/README.md`.
pub use serde;
pub use serde_json;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[derive(Deserialize, Clone, Debug)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
}
/// An event on its way in.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Incoming {
    pub event: Event,
    /// None for events that didn't come from a client connection
    pub ip: Option<String>,
    /// pubkeys the connection proved to own
    pub authed: Vec<String>,
    pub member: bool,
    pub role: Option<String>,
    /// when the relay first accepted something from this author (unix seconds, 0: never)
    pub first_seen: u64,
}
pub enum Decision {
    /// no opinion: later plugins and the relay's own rules decide
    Next,
    /// skip later plugins and the content rules
    Accept,
    Reject(String),
    /// tell the author it was accepted, but drop it
    Shadow,
}
#[derive(Deserialize, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub ip: String,
    pub body: String,
}
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
}

/// Every hook has a default; export only the ones you use with `plugin!(Type: write, read, stored, timer, http)`.
pub trait Plugin: Default {
    const VERSION: &str;
    const DESCRIPTION: &str;
    type Settings: DeserializeOwned;
    /// JSON Schema of the settings; the admin panel builds a form from it.
    fn schema() -> Value {
        Value::Null
    }
    fn configure(&mut self, _: Self::Settings) {}
    fn on_event(&mut self, _: Incoming) -> Decision {
        Decision::Next
    }
    /// Whether a reader, known by the pubkeys it authenticated as, may see this event.
    fn can_read(&mut self, _: Event, _authed: Vec<String>) -> bool {
        true
    }
    fn on_stored(&mut self, _: Event) {}
    /// Once a minute.
    fn on_timer(&mut self) {}
    /// Requests to /plugins/<name>/...
    fn http(&mut self, _: Request) -> Response {
        Response { status: 404, content_type: "text/plain", body: "not found".into() }
    }
}

#[cfg(target_arch = "wasm32")]
mod host {
    #[link(wasm_import_module = "beamhop")]
    unsafe extern "C" {
        pub fn log(at: *const u8, n: usize);
        pub fn now_ms() -> u64;
        pub fn random() -> u64;
        pub fn kv_set(k: *const u8, kn: usize, v: *const u8, vn: usize);
        pub fn kv_get(k: *const u8, kn: usize) -> u64;
    }
}
#[cfg(not(target_arch = "wasm32"))]
mod host {
    //! stand-ins, so plugins can be unit-tested natively
    pub unsafe fn log(_: *const u8, _: usize) {}
    pub unsafe fn now_ms() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
    }
    pub unsafe fn random() -> u64 {
        4
    }
    pub unsafe fn kv_set(_: *const u8, _: usize, _: *const u8, _: usize) {}
    pub unsafe fn kv_get(_: *const u8, _: usize) -> u64 {
        0
    }
}
pub fn log(m: &str) {
    unsafe { host::log(m.as_ptr(), m.len()) }
}
pub fn now_ms() -> u64 {
    unsafe { host::now_ms() }
}
pub fn random() -> u64 {
    unsafe { host::random() }
}
/// Keeps a value across restarts; an empty one deletes it.
pub fn kv_set(k: &str, v: &str) {
    unsafe { host::kv_set(k.as_ptr(), k.len(), v.as_ptr(), v.len()) }
}
pub fn kv_get(k: &str) -> Option<String> {
    let r = unsafe { host::kv_get(k.as_ptr(), k.len()) };
    if r == 0 { None } else { Some(String::from_utf8_lossy(&take((r >> 32) as u32, r as u32)).into_owned()) }
}

#[doc(hidden)]
pub fn alloc(n: u32) -> u32 {
    let b = vec![0u8; n as usize].into_boxed_slice();
    Box::leak(b).as_mut_ptr() as usize as u32
}
/// Takes back a buffer the host filled.
#[doc(hidden)]
pub fn take(at: u32, n: u32) -> Vec<u8> {
    // SAFETY: `at` came from `alloc(n)`, and the host hands each buffer over once
    unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at as usize as *mut u8, n as usize)) }.into_vec()
}
/// The host copies results out right after the call, so one buffer is enough.
#[doc(hidden)]
pub fn give(v: Vec<u8>) -> u64 {
    thread_local!(static LAST: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) });
    LAST.with(|l| {
        *l.borrow_mut() = v;
        let b = l.borrow();
        (b.as_ptr() as usize as u64) << 32 | b.len() as u64
    })
}
#[doc(hidden)]
pub fn describe<P: Plugin>() -> u64 {
    give(json!({ "version": P::VERSION, "description": P::DESCRIPTION, "settingsSchema": P::schema() }).to_string().into_bytes())
}
#[doc(hidden)]
pub fn answer(d: Decision) -> u64 {
    match d {
        Decision::Next => 0,
        Decision::Accept => give(br#"{"action":"accept"}"#.to_vec()),
        Decision::Shadow => give(br#"{"action":"shadow"}"#.to_vec()),
        Decision::Reject(r) => give(json!({ "action": "reject", "reason": r }).to_string().into_bytes()),
    }
}
#[doc(hidden)]
pub fn respond(r: Response) -> u64 {
    give(json!({ "status": r.status, "contentType": r.content_type, "body": r.body }).to_string().into_bytes())
}

/// `plugin!(MyPlugin: write, timer)` exports the named hooks.
#[macro_export]
macro_rules! plugin {
    ($t:ty $(: $($h:ident),+)?) => {
        thread_local!(static PLUGIN: std::cell::RefCell<$t> = std::cell::RefCell::new(<$t>::default()));
        #[unsafe(no_mangle)]
        pub extern "C" fn alloc(n: u32) -> u32 { $crate::alloc(n) }
        #[unsafe(no_mangle)]
        pub extern "C" fn describe() -> u64 { $crate::describe::<$t>() }
        #[unsafe(no_mangle)]
        pub extern "C" fn configure(at: u32, n: u32) {
            match $crate::serde_json::from_slice(&$crate::take(at, n)) {
                Ok(s) => PLUGIN.with(|p| $crate::Plugin::configure(&mut *p.borrow_mut(), s)),
                Err(e) => { $crate::log(&format!("bad settings: {e}")); panic!() }
            }
        }
        $($($crate::plugin!(@ $h);)+)?
    };
    (@ write) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn on_event(at: u32, n: u32) -> u64 {
            let m = $crate::serde_json::from_slice(&$crate::take(at, n)).unwrap();
            $crate::answer(PLUGIN.with(|p| $crate::Plugin::on_event(&mut *p.borrow_mut(), m)))
        }
    };
    (@ read) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn can_read(at: u32, n: u32) -> u32 {
            #[derive($crate::serde::Deserialize)]
            #[serde(crate = "beamhop_plugin::serde")]
            struct M { event: $crate::Event, authed: Vec<String> }
            let m: M = $crate::serde_json::from_slice(&$crate::take(at, n)).unwrap();
            PLUGIN.with(|p| $crate::Plugin::can_read(&mut *p.borrow_mut(), m.event, m.authed)) as u32
        }
    };
    (@ stored) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn on_stored(at: u32, n: u32) {
            let e = $crate::serde_json::from_slice(&$crate::take(at, n)).unwrap();
            PLUGIN.with(|p| $crate::Plugin::on_stored(&mut *p.borrow_mut(), e))
        }
    };
    (@ timer) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn on_timer() { PLUGIN.with(|p| $crate::Plugin::on_timer(&mut *p.borrow_mut())) }
    };
    (@ http) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn http(at: u32, n: u32) -> u64 {
            let r = $crate::serde_json::from_slice(&$crate::take(at, n)).unwrap();
            $crate::respond(PLUGIN.with(|p| $crate::Plugin::http(&mut *p.borrow_mut(), r)))
        }
    };
}
