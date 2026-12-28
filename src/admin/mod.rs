//! Admin panel: static files, REST API under /admin/api, live stream, NIP-86.
mod agents;
mod api;
mod auth;
mod mcp;
mod nip86;
mod push;
mod reports;
mod server;
mod stream;
mod webauthn;

use crate::app::App;
use crate::http::{Req, Resp, json_reply, reply, with};
use crate::store::Store;
use crate::users::Role;
use crate::util::{Key32, hex, now_ms};
use crate::writer::Writer;
use hyper::Method;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub use auth::{forget_logins, set_password};
pub use nip86::nip86;
pub use {agents::route as oauth, mcp::route as mcp};

/// An API refusal: status, message, machine-readable code.
pub struct E(pub u16, pub String, pub Option<&'static str>);
pub type R<T = Value> = Result<T, E>;
impl From<String> for E {
    fn from(m: String) -> E {
        E(500, m, None)
    }
}
impl From<heed::Error> for E {
    fn from(e: heed::Error) -> E {
        if matches!(&e, heed::Error::Io(e) if e.kind() == std::io::ErrorKind::NotConnected) {
            return E(503, "the Postgres database can't be reached at the moment".into(), Some("database_down"));
        }
        crate::log::error("admin", &e.to_string());
        E(500, "database error".into(), None)
    }
}
fn bad(m: impl Into<String>) -> E {
    E(400, m.into(), Some("validation"))
}
fn missing(m: &str) -> E {
    E(404, m.into(), Some("not_found"))
}
fn forbidden(m: impl Into<String>, code: &'static str) -> E {
    E(403, m.into(), Some(code))
}

const PERMISSIONS: [&str; 26] = [
    "dashboard.view", "connections.manage", "users.view", "users.edit", "users.ban", "users.delete", "invites.manage", "ip.manage", "content.view", "content.private",
    "content.delete", "content.import", "content.export", "reports.view", "reports.resolve", "media.view", "media.moderate", "groups.view",
    "groups.manage", "settings.view", "settings.edit", "admins.manage", "plugins.view", "plugins.manage", "plugins.use", "audit.view",
];
pub fn permissions(r: Role) -> Vec<&'static str> {
    PERMISSIONS.into_iter().filter(|p| match r {
        Role::Owner => true,
        Role::Admin => *p != "admins.manage",
        Role::Moderator => matches!(*p, "dashboard.view" | "users.view" | "users.edit" | "users.ban" | "invites.manage" | "content.view" | "content.private" | "content.delete"
            | "reports.view" | "reports.resolve" | "media.view" | "media.moderate" | "groups.view" | "plugins.use"),
        Role::Viewer => matches!(*p, "dashboard.view" | "users.view" | "content.view" | "reports.view" | "media.view" | "groups.view" | "settings.view" | "plugins.view"),
    }).collect()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub pubkey: String,
    pub method: String,
    pub created_at: u64,
    pub last_seen_at: u64,
    pub expires_at: u64,
    pub ip: String,
    pub user_agent: Option<String>,
}

pub struct Admin {
    /// signs login challenges
    secret: [u8; 32],
    sessions: RwLock<HashMap<String, Session>>,
    /// challenges and TOTP steps that were already used → when to forget them
    used: Mutex<HashMap<String, u64>>,
    /// pending passkey registrations and TOTP secrets per admin
    pending: Mutex<HashMap<(Key32, &'static str), (String, u64)>>,
    /// password hashing takes 19 MiB: one at a time
    hashing: tokio::sync::Semaphore,
    streams: Mutex<HashMap<Key32, u32>>,
    push: push::Push,
    /// connected agents by id, and approvals whose tokens weren't fetched yet by the code's hash
    agents: RwLock<HashMap<String, agents::Agent>>,
    codes: Mutex<HashMap<String, agents::Code>>,
    backup: Mutex<server::Backup>,
    /// the daily one
    pub scheduled: crate::schedule::State,
    /// a restore about to be uploaded: id, passphrase, address
    restore: Mutex<Option<(String, String, crate::backup::Address)>>,
    seq: AtomicU64,
}

impl Admin {
    pub fn new(store: &Store, writer: &Writer) -> Result<Admin, String> {
        let get = |name: &'static str, make: &dyn Fn() -> Vec<u8>| -> Result<Vec<u8>, String> {
            if let Some(v) = store.kv_get::<String>("admin", name).and_then(|s| crate::util::unhex_vec(&s)) {
                return Ok(v);
            }
            let v = make();
            let s = hex(&v);
            writer.run_blocking(move |w| w.kv_put("admin", name, &s))?;
            Ok(v)
        };
        let secret = get("challenge-key", &|| crate::util::random::<32>().to_vec())?;
        let vapid = get("vapid", &push::new_key)?;
        let t = crate::util::now();
        Ok(Admin {
            secret: secret.try_into().map_err(|_| "bad admin key in the database")?,
            sessions: RwLock::new(store.kv_list::<Session>("session").into_iter().filter(|s| s.1.expires_at > t).collect()),
            used: Default::default(), pending: Default::default(), hashing: tokio::sync::Semaphore::new(1), streams: Default::default(),
            push: push::Push::new(&vapid)?, agents: RwLock::new(store.kv_list("agent").into_iter().collect()), codes: Default::default(), backup: Default::default(), scheduled: Default::default(), restore: Default::default(), seq: 0.into(),
        })
    }
}

/// Who makes a request.
pub struct Me {
    pub pk: Key32,
    pub role: Role,
    /// id and data of the panel session; None for NIP-98 requests
    pub session: Option<(String, Session)>,
    pub ip: IpAddr,
    pub agent: Option<Via>,
}
/// The agent an admin acts through.
pub struct Via {
    pub id: String,
    pub name: String,
    pub write: bool,
    pub sensitive: bool,
}
impl Me {
    pub fn can(&self, p: &str) -> bool {
        permissions(self.role).contains(&p)
    }
    pub fn need(&self, p: &str) -> R<()> {
        if self.can(p) { Ok(()) } else { Err(forbidden(format!("missing permission {p}"), "forbidden")) }
    }
    pub fn hex(&self) -> String {
        hex(&self.pk)
    }
    /// Which stored events this request may show.
    pub fn eyes(&self) -> Eyes {
        let all = self.can("content.private");
        match &self.agent {
            None if all => Eyes(None),
            None => Eyes(Some(vec![self.pk])),
            Some(a) if all && a.sensitive => Eyes(None),
            // not even what the admin could read as a member: it would end up in a model's context
            Some(_) => Eyes(Some(vec![])),
        }
    }
    /// Moderation goes down the ranks only.
    pub fn outranks(&self, app: &App, target: &Key32) -> R<()> {
        if *target == self.pk {
            return Err(forbidden("you can't moderate yourself", "forbidden_target"));
        }
        match app.users.role(target) {
            Some(r) if app.users.owners().contains(target) || (r >= self.role) => {
                Err(forbidden(format!("this user has the role {}", role_name(r)), "forbidden_target"))
            }
            _ => Ok(()),
        }
    }
    /// Deleting content: your own, or that of people ranked below you.
    pub fn may_delete_from(&self, app: &App, author: &Key32) -> R<()> {
        if self.role == Role::Owner || *author == self.pk { Ok(()) } else { self.outranks(app, author) }
    }
}
/// None sees everything; otherwise what a client signed in with these keys could read, so no private groups or messages
/// of others.
pub struct Eyes(Option<Vec<Key32>>);
impl Eyes {
    pub fn see(&self, app: &App, e: crate::event::EventRef) -> bool {
        self.0.as_ref().is_none_or(|k| app.visible(e, k))
    }
}
pub fn role_name(r: Role) -> &'static str {
    match r { Role::Owner => "owner", Role::Admin => "admin", Role::Moderator => "moderator", Role::Viewer => "viewer" }
}

pub fn audit(app: &App, actor: &str, action: &str, target: Option<&str>, details: Value, ip: Option<IpAddr>) {
    // ids stay below 2^53, so browsers read them exactly
    let id = now_ms() * 1000 + app.admin.seq.fetch_add(1, Relaxed) % 1000;
    let e = json!({ "id": id, "at": now_ms() / 1000, "actor": actor, "action": action, "target": target, "details": details, "ip": ip.map(|i| i.to_string()) });
    app.writer.submit(move |w| w.kv_put("audit", &format!("{id:016}"), &e), |_| {});
}
fn log(app: &App, me: &Me, action: &str, target: Option<&str>, mut details: Value) {
    if let (Some(a), Some(d)) = (&me.agent, details.as_object_mut()) {
        d.insert("agent".into(), format!("{} ({})", a.name, a.id).into());
    }
    audit(app, &me.hex(), action, target, details, Some(me.ip));
}

/// A person's kind 0 profile, reduced to what the panel shows.
pub fn profile(app: &App, pk: &Key32) -> Option<Value> {
    let ev = app.store.latest(0, pk, "").ok()??.view().parse()?;
    let v: Value = serde_json::from_str(&ev.content).ok()?;
    let mut o = serde_json::Map::new();
    for k in ["name", "display_name", "picture", "about", "nip05", "banner", "website"] {
        if let Some(s) = v[k].as_str().filter(|s| !s.is_empty()) {
            o.insert(k.into(), s.chars().take(2000).collect::<String>().into());
        }
    }
    Some(Value::Object(o))
}

include!(concat!(env!("OUT_DIR"), "/ui.rs"));
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob: https: http:; media-src 'self' data: blob: https: http:; font-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn ui(r: &Req) -> Resp {
    if r.path == "/admin" {
        return with(crate::http::empty(308), &[("location", "/admin/")]);
    }
    if r.method != Method::GET && r.method != Method::HEAD {
        return reply(405, "text/plain", "method not allowed");
    }
    let name = &r.path["/admin/".len()..];
    let find = |n: &str| FILES.iter().find(|f| f.0 == n);
    let (file, page) = match find(name).filter(|_| !name.is_empty()) {
        Some(f) => (f, false),
        // the panel's own routes
        None if !name.rsplit('/').next().unwrap_or("").contains('.') => match find("index.html") {
            Some(f) => (f, true),
            None => return reply(503, "text/plain", "this build doesn't include the admin panel; run the ui build first"),
        },
        None => return reply(404, "text/plain", "not found"),
    };
    let kind = match file.0.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8", "js" => "text/javascript; charset=utf-8", "css" => "text/css; charset=utf-8", "svg" => "image/svg+xml",
        "json" => "application/json", "webmanifest" => "application/manifest+json", "png" => "image/png", "ico" => "image/x-icon", "woff2" => "font/woff2",
        _ => "application/octet-stream",
    };
    let etag = format!("\"{}\"", &hex(&crate::util::sha256(file.2))[..20]);
    let hashed = name.starts_with("assets/");
    let cache = if hashed { "public, max-age=31536000, immutable" } else { "no-cache" };
    let mut h = vec![("etag", etag.as_str()), ("cache-control", cache), ("referrer-policy", "no-referrer")];
    if page || file.0.ends_with(".html") {
        h.extend([("content-security-policy", CSP), ("x-frame-options", "DENY")]);
    }
    if r.header("if-none-match") == Some(&etag) {
        return with(crate::http::empty(304), &h);
    }
    if file.1 {
        h.push(("content-encoding", "gzip"));
    }
    with(reply(200, kind, file.2), &h)
}

pub async fn route(app: Arc<App>, mut r: Req) -> Resp {
    let Some(path) = r.path.strip_prefix("/admin/api/").map(str::to_string) else { return ui(&r) };
    let out = api::handle(&app, &mut r, &path).await;
    let resp = match out {
        Ok(x) => x,
        Err(E(status, error, code)) => {
            let mut b = json!({ "error": error });
            if let Some(c) = code {
                b["code"] = c.into();
            }
            let resp = json_reply(status, &b);
            if status == 429 { with(resp, &[("retry-after", "60")]) } else { resp }
        }
    };
    if resp.headers().contains_key("cache-control") { resp } else { with(resp, &[("cache-control", "no-store")]) }
}

pub fn start(app: &Arc<App>) {
    server::sweep(app, std::time::Duration::ZERO);
    push::start(app);
    let a = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            auth::sweep(&a);
            agents::sweep(&a);
            server::sweep(&a, std::time::Duration::from_secs(3600));
        }
    });
}
