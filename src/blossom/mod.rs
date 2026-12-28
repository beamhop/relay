//! Blossom media server: BUD-01/02/04/06/08/11/12. Uploads stream to a temp file while they're hashed and downloads
//! are sent a chunk at a time, so memory doesn't depend on the size of files.
mod auth;
pub mod disk;
mod media;
mod meta;
mod mime;
pub mod place;
pub mod s3;

use crate::app::App;
use crate::config::Config;
use crate::fetch::{self, FetchOpts};
use crate::http::{Body, Req, Resp, empty, form, full, reply, with};
use crate::settings::{AccessMode, Who};
use crate::users::{Role, Status as UserStatus};
use crate::util::{Key32, hex, ip_bytes, ip_key, is_private, now};
use bytes::Bytes;
use disk::{CHUNK, Chunk, Got, Sink};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::{Method, StatusCode, Uri};
use meta::{Blob, Release, Stats, Status};
use parking_lot::Mutex;
use crate::server::{Storage, StorageState, free_space};
use arc_swap::ArcSwap;
use place::{Place, Places};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// A refusal: status and reason. Anything unexpected is a 500 whose cause only goes to the log.
pub struct E {
    pub status: u16,
    pub why: String,
}
impl E {
    fn new(status: u16, why: impl Into<String>) -> E {
        E { status, why: why.into() }
    }
}
impl From<String> for E {
    fn from(cause: String) -> E {
        crate::log::error("blossom", &cause);
        E::new(500, "internal error")
    }
}
impl From<std::io::Error> for E {
    fn from(e: std::io::Error) -> E {
        format!("storage: {e}").into()
    }
}
type R<T> = Result<T, E>;

const CORS: &[(&str, &str)] = &[
    ("access-control-allow-origin", "*"),
    ("access-control-allow-headers", "Authorization, Content-Type, X-SHA-256, X-Content-Type, X-Content-Length, Range, If-None-Match, *"),
    ("access-control-allow-methods", "GET, HEAD, PUT, DELETE, OPTIONS"),
    ("access-control-expose-headers", "X-Reason, Content-Length, Content-Range, Accept-Ranges, ETag, Location"),
    ("access-control-max-age", "86400"),
];
const BLOCKED: &str = "blob is blocked on this server";
const STALE: &str = "auth token predates your deletion of this blob; sign a new one";
const BUSY: &str = "server busy, retry later";

#[derive(Default)]
pub struct ListQuery {
    pub pubkey: Option<Key32>,
    /// approved, pending or blocked
    pub status: Option<String>,
    /// start of the type, e.g. `image/`
    pub kind: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

pub struct Blossom {
    places: ArcSwap<Places>,
    /// held while a blob is stored and recorded, so a switch never happens in between
    gate: tokio::sync::RwLock<()>,
    /// one switch at a time
    switching: tokio::sync::Mutex<()>,
    pub moving: Mutex<place::Progress>,
    /// the relay's address, and the host names uploads may be signed for
    address: ArcSwap<(String, Vec<String>)>,
    /// uploads being received, per address
    receiving: Mutex<HashMap<IpAddr, usize>>,
    locks: Locks,
    /// pictures decoded at once: each can take up to 128 MiB
    decoding: Semaphore,
    totals: Mutex<Stats>,
    warned: AtomicBool,
}

/// One lock per blob, for changes that touch both its bytes and its record.
#[derive(Default)]
struct Locks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);
struct Lock<'a>(&'a Locks, String, Option<tokio::sync::OwnedMutexGuard<()>>);
impl Locks {
    async fn take(&self, sha: &str) -> Lock<'_> {
        let m = self.0.lock().entry(sha.to_string()).or_default().clone();
        let g = m.lock_owned().await;
        Lock(self, sha.to_string(), Some(g))
    }
}
impl Drop for Lock<'_> {
    fn drop(&mut self) {
        self.2 = None;
        let mut m = self.0.0.lock();
        if m.get(&self.1).is_some_and(|l| Arc::strong_count(l) == 1) {
            m.remove(&self.1);
        }
    }
}

/// An upload being received; gives its place back on drop.
struct Slot<'a>(&'a Blossom, IpAddr);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut m = self.0.receiving.lock();
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> R<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("a task failed: {e}").into())
}
/// Runs to the end even when the client goes away, so bytes and records never disagree.
async fn detached<T: Send + 'static>(f: impl Future<Output = T> + Send + 'static) -> R<T> {
    tokio::spawn(f).await.map_err(|e| format!("a task failed: {e}").into())
}

/// Checks the storage and starts the upkeep. Only for the server, not for other commands on the same data.
pub fn start(app: &Arc<App>) {
    let b = &app.blossom;
    b.note(app.store.kv_get("bstat", "all").unwrap_or_default());
    let p = b.places.load_full();
    for at in [Some(&p.main), p.old.as_ref()].into_iter().flatten() {
        match at.sweep() {
            Ok(0) => {}
            Ok(n) => crate::log::info("blossom", &format!("removed {n} interrupted uploads")),
            Err(e) => crate::log::error("blossom", &format!("{} is not writable, uploads will fail: {e}", at.name())),
        }
    }
    let app = app.clone();
    tokio::spawn(async move {
        let b = &app.blossom;
        if let Err(e) = b.places.load_full().main.check().await {
            crate::log::error("blossom", &format!("storage is not usable, uploads will fail: {e}"));
        }
        if app.store.kv_get::<StorageState>("server", "storage").is_some_and(|s| s.moving) {
            place::start_move(&app);
        }
        loop {
            for (sha, _) in app.store.kv_list::<u64>("bpurge").into_iter().take(1000) {
                let _lock = b.locks.take(&sha).await;
                if meta::blob(&*app.store, &sha).is_none() {
                    b.erase(&app, &sha).await;
                } else {
                    app.writer.submit(move |w| w.kv_del("bpurge", &sha).map(|_| ()), |_| {});
                }
            }
            app.writer.submit(|w| meta::prune(w, auth::MAX_LIFETIME + 2 * auth::SKEW), |_| {});
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
}

impl Blossom {
    pub fn new(cfg: &Config, chosen: StorageState) -> Result<Blossom, String> {
        let tmp = cfg.data_dir.join("blobs");
        let main = Place::new(&chosen.main.unwrap_or_else(|| Storage::configured(cfg)), &tmp)?;
        let old = chosen.old.map(|o| Place::new(&o, &tmp)).transpose()?;
        let b = Blossom {
            places: ArcSwap::from_pointee(Places { main, old }), gate: Default::default(), switching: Default::default(), moving: Default::default(), address: Default::default(),
            receiving: Default::default(), locks: Default::default(), decoding: Semaphore::new(2), totals: Default::default(), warned: false.into(),
        };
        b.set_url(&cfg.url());
        Ok(b)
    }
    pub fn set_url(&self, url: &str) {
        self.address.store(Arc::new((url.to_string(), auth::domains(url))));
    }
    fn note(&self, s: Stats) {
        let mut t = self.totals.lock();
        if s.seq > t.seq {
            *t = s;
        }
    }

    // -------------------------------------------------------------- bytes

    /// Where files are received and changed before they're stored.
    fn tmp(&self) -> PathBuf {
        self.places.load().main.tmp().to_owned()
    }
    /// Stores a received file. The temp file is gone afterwards or removed with `got`.
    async fn put(&self, got: &Arc<Got>, hidden: bool, kind: &str) -> R<()> {
        self.places.load_full().main.put(got, hidden, kind).await
    }
    async fn put_thumb(&self, sha: &str, hidden: bool, b: Vec<u8>, kind: &str) -> R<()> {
        self.places.load_full().main.put_thumb(sha, hidden, b, kind).await
    }
    /// Whether the bytes are there, all of them.
    async fn has(&self, sha: &str, b: &Blob) -> R<bool> {
        let p = self.places.load_full();
        if p.main.has(sha, b).await? {
            return Ok(true);
        }
        match &p.old {
            Some(o) => o.has(sha, b).await,
            None => Ok(false),
        }
    }
    /// (body, its length if known, whether it's the range asked for)
    async fn open(&self, sha: &str, b: &Blob, thumb: bool, range: Option<(u64, u64)>) -> R<Option<place::Opened>> {
        let p = self.places.load_full();
        let r = p.main.open(sha, b, thumb, range).await;
        match (&p.old, r) {
            (Some(o), Ok(None) | Err(_)) => match o.open(sha, b, thumb, range).await? {
                Some(x) => Ok(Some(x)),
                // moved between the two looks
                None => p.main.open(sha, b, thumb, range).await,
            },
            (_, r) => r,
        }
    }
    /// Deletes the bytes of a blob without a record, under its lock. On failure the upkeep tries again.
    async fn erase(&self, app: &App, sha: &str) {
        let p = self.places.load_full();
        let mut r = p.main.erase(sha).await;
        if let Some(o) = &p.old {
            r = o.erase(sha).await.and(r);
        }
        let sha = sha.to_string();
        match r {
            Ok(()) => app.writer.submit(move |w| w.kv_del("bpurge", &sha).map(|_| ()), |_| {}),
            Err(e) => {
                crate::log::error("blossom", &format!("deleting {sha} failed, will retry: {e}"));
                app.writer.submit(move |w| w.kv_put("bpurge", &sha, &now()), |_| {});
            }
        }
    }

    // -------------------------------------------------------------- admission

    fn slot(&self, app: &App, ip: IpAddr) -> R<Slot<'_>> {
        let cfg = app.cfg();
        let c = &cfg.blossom;
        let ip = ip_key(ip);
        let mut m = self.receiving.lock();
        if m.values().sum::<usize>() >= c.max_concurrent_uploads {
            return Err(E::new(503, BUSY));
        }
        let n = m.entry(ip).or_insert(0);
        if c.max_concurrent_uploads_per_ip > 0 && *n >= c.max_concurrent_uploads_per_ip {
            return Err(E::new(429, "too many uploads in progress, slow down"));
        }
        *n += 1;
        Ok(Slot(self, ip))
    }
    fn ip_rate(&self, app: &App, ip: IpAddr) -> R<()> {
        if !app.cfg().trust_proxy && is_private(ip) && !self.warned.swap(true, Relaxed) {
            crate::log::warn("blossom", &format!("uploads arrive from {ip}: behind a reverse proxy set trustProxy, or all clients share one set of upload limits"));
        }
        let n = app.cfg().blossom.uploads_per_minute_per_ip as f32;
        let ok = app.rate.take(app.rate.key("blobip", &[&ip_bytes(ip_key(ip))]), n, n, 1.0);
        if ok { Ok(()) } else { Err(E::new(429, "too many uploads, slow down")) }
    }
    fn pubkey_rate(&self, app: &App, pk: &Key32) -> R<()> {
        let n = app.cfg().blossom.uploads_per_minute_per_pubkey as f32;
        if app.rate.take(app.rate.key("blobpk", &[pk]), n, n, 1.0) { Ok(()) } else { Err(E::new(429, "too many uploads, slow down")) }
    }
    /// `what` arrives from the client: a slow or stalled sender is cut off, and nothing past `max` is kept.
    /// Neither is anything that would leave less than `floor` bytes on the disk.
    async fn receive(&self, body: &mut Incoming, max: u64, too_big: impl Fn() -> E, stall: Duration, floor: u64) -> R<Got> {
        const MIN_RATE: u64 = 4096;
        let root = Arc::new(self.tmp());
        let dir = root.clone();
        let mut sink = blocking(move || Sink::new(&dir)).await??;
        let mut buf = Chunk::new();
        let (mut total, started) = (0u64, Instant::now());
        loop {
            let frame = match tokio::time::timeout(stall, body.frame()).await {
                Err(_) => return Err(E::new(408, "upload stalled")),
                Ok(None) => None,
                Ok(Some(Err(_))) => return Err(E::new(499, "connection closed while receiving the body")),
                Ok(Some(Ok(f))) => Some(f),
            };
            let d = frame.as_ref().and_then(|f| f.data_ref()).map_or(&[][..], |d| d);
            total += d.len() as u64;
            if total > max {
                return Err(too_big());
            }
            let s = started.elapsed().as_secs();
            if s > 30 && total < MIN_RATE * s {
                return Err(E::new(408, "upload too slow"));
            }
            // written before the buffer would have to grow past a chunk
            if !buf.0.is_empty() && (frame.is_none() || buf.0.len() + d.len() > CHUNK) {
                let dir = root.clone();
                (sink, buf) = blocking(move || {
                    // looked at again for every piece, as other uploads take their share meanwhile
                    if !fits_disk(&dir, buf.0.len() as u64, floor) {
                        return Err(no_space());
                    }
                    let r = sink.write(&buf.0);
                    buf.0.clear();
                    r.map(|_| (sink, buf)).map_err(E::from)
                }).await??;
            }
            if frame.is_none() {
                return Ok(sink.finish());
            }
            buf.0.extend_from_slice(d);
        }
    }

    // -------------------------------------------------------------- what clients see

    fn url(&self, sha: &str, kind: &str) -> String {
        format!("{}/{sha}.{}", self.address.load().0, mime::ext(kind))
    }
    fn thumb_url(&self, sha: &str) -> String {
        format!("{}/thumb/{sha}.webp", self.address.load().0)
    }
    /// BUD-02 blob descriptor
    fn descriptor(&self, sha: &str, b: &Blob, uploaded: u64, original: Option<&str>) -> Value {
        let url = self.url(sha, &b.kind);
        let mut t = vec![json!(["url", url]), json!(["m", b.kind]), json!(["x", sha]), json!(["size", b.size.to_string()])];
        t.extend(original.map(|o| json!(["ox", o])));
        t.extend(b.thumb.as_ref().map(|_| json!(["thumb", self.thumb_url(sha)])));
        json!({ "url": url, "sha256": sha, "size": b.size, "type": b.kind, "uploaded": uploaded, "nip94": t })
    }
    fn record(&self, app: &App, sha: &str, b: &Blob) -> Value {
        let mut v = json!({
            "sha256": sha, "size": b.size, "type": b.kind, "owners": meta::owners(&app.store, sha), "createdAt": b.created, "status": b.status,
            "moderatedBy": b.by, "hasThumbnail": b.thumb.is_some(), "url": self.url(sha, &b.kind),
        });
        if b.thumb.is_some() {
            v["thumbnailUrl"] = self.thumb_url(sha).into();
        }
        v
    }

    // -------------------------------------------------------------- for the admin panel

    /// (one page, how many match), newest first.
    pub fn list(&self, app: &Arc<App>, q: ListQuery) -> (Vec<Value>, usize) {
        let s = &*app.store;
        let kind = q.kind.as_deref().unwrap_or("").trim_end_matches('*').to_ascii_lowercase();
        let status = q.status.as_deref().filter(|s| !s.is_empty());
        let fits = |b: &Blob| b.kind.starts_with(&kind) && status.is_none_or(|x| Status::parse(x) == Some(b.status));
        let (mut page, mut total) = (Vec::new(), 0);
        let mut take = |sha: &str, b: Blob| {
            if total >= q.offset && page.len() < q.limit {
                page.push((sha.to_string(), b));
            }
            total += 1;
        };
        if let Some(pk) = &q.pubkey {
            for sha in meta::owned(s, &hex(pk)) {
                if let Some(b) = meta::blob(s, &sha).filter(fits) {
                    take(&sha, b);
                }
            }
        } else if kind.is_empty() && status.is_none() {
            let mut n = 0;
            meta::each_recent(s, |sha| {
                if n >= q.offset {
                    page.extend(meta::blob(s, sha).map(|b| (sha.to_string(), b)));
                }
                n += 1;
                page.len() < q.limit
            });
            page.truncate(q.limit);
            total = self.stats_of(app).count as usize;
        } else {
            meta::each_recent(s, |sha| {
                if let Some(b) = meta::blob(s, sha).filter(fits) {
                    take(sha, b);
                }
                true
            });
        }
        (page.iter().map(|(sha, b)| self.record(app, sha, b)).collect(), total)
    }
    pub fn get(&self, app: &Arc<App>, sha: &str) -> Option<Value> {
        meta::blob(&*app.store, sha).map(|b| self.record(app, sha, &b))
    }
    fn stats_of(&self, app: &App) -> Stats {
        app.store.kv_get("bstat", "all").unwrap_or_default()
    }
    pub fn stats(&self, app: &Arc<App>) -> Value {
        let s = self.stats_of(app);
        let mut t: Vec<_> = s.types.into_iter().collect();
        t.sort_by_key(|t| std::cmp::Reverse(t.1.1));
        let t: Vec<_> = t.into_iter().map(|(k, (n, b))| json!({ "type": k, "count": n, "bytes": b })).collect();
        json!({ "count": s.count, "bytes": s.bytes, "byType": t, "pending": s.pending })
    }
    /// (blobs, bytes)
    /// The same from the database, for commands.
    pub fn stored(&self, s: &crate::store::Store) -> (u64, u64) {
        let t: Stats = s.kv_get("bstat", "all").unwrap_or_default();
        (t.count, t.bytes)
    }
    pub fn totals(&self) -> (u64, u64) {
        let t = self.totals.lock();
        (t.count, t.bytes)
    }
    /// (blobs, bytes) of one pubkey
    pub fn usage(&self, app: &Arc<App>, pk: &Key32) -> (u64, u64) {
        meta::usage(&*app.store, &hex(pk))
    }
    pub async fn set_status(&self, app: &Arc<App>, sha: &str, status: &str, by: &str) -> Result<(), String> {
        let status = Status::parse(status).ok_or("status must be approved, pending or blocked")?;
        let (app, sha, by) = (app.clone(), sha.to_string(), by.to_string());
        detached(async move {
            let b = &app.blossom;
            let _gate = b.gate.read().await;
            let _lock = b.locks.take(&sha).await;
            let row = meta::blob(&*app.store, &sha).ok_or("blob not found")?;
            // out of public reach before the status says so
            let p = b.places.load_full();
            let mut found = false;
            for at in [Some(&p.main), p.old.as_ref()].into_iter().flatten() {
                if p.old.is_none() || at.has(&sha, &row).await.unwrap_or(false) {
                    at.hide(&sha, status != Status::Approved, row.thumb.is_some()).await?;
                    found = true;
                }
            }
            if !found {
                return Err("the file is missing from the storage".into());
            }
            let s = app.writer.run(move |w| meta::set_status(w, &sha, status, &by)).await?;
            b.note(s.ok_or("blob not found")?);
            Ok(())
        }).await.map_err(|e| e.why)?
    }
    /// Removes a blob whoever owns it; `block`: it can't be uploaded again. False when there was none.
    pub async fn remove(&self, app: &Arc<App>, sha: &str, block: bool, by: &str) -> Result<bool, String> {
        let (app, sha, by) = (app.clone(), sha.to_string(), by.to_string());
        detached(async move {
            let b = &app.blossom;
            let _lock = b.locks.take(&sha).await;
            let s = sha.clone();
            // owners who sign a new token right away aren't refused over a slow clock
            let done = app.writer.run(move |w| meta::remove(w, &s, block, &by, now() - auth::SKEW)).await?;
            let Some(s) = done else { return Ok(false) };
            b.note(s);
            b.erase(&app, &sha).await;
            Ok(true)
        }).await.map_err(|e| e.why)?
    }
    /// Takes a pubkey off all its blobs; those nobody else owns are deleted. Returns how many it had.
    pub async fn remove_owner(&self, app: &Arc<App>, pk: &Key32) -> Result<usize, String> {
        let mut n = 0;
        for sha in meta::owned(&app.store, &hex(pk)) {
            let r = detached(release(app.clone(), sha, *pk, now() - auth::SKEW, None)).await.map_err(|e| e.why)??;
            n += !matches!(r, Release::NotOwner) as usize;
        }
        Ok(n)
    }
    /// Hashes that can't be uploaded, latest first.
    pub fn blocklist(&self, app: &Arc<App>) -> Vec<Value> {
        let mut v = app.store.kv_list::<meta::Block>("bblock");
        v.sort_by_key(|b| std::cmp::Reverse(b.1.at));
        v.into_iter().map(|(sha, b)| json!({ "sha256": sha, "reason": b.reason, "blockedBy": b.by, "createdAt": b.at })).collect()
    }
    /// Refuses a hash; a blob that's already here goes too. False when it was refused already.
    pub async fn block(&self, app: &Arc<App>, sha: &str, reason: &str, by: &str) -> Result<bool, String> {
        let (s, why, who) = (sha.to_string(), reason.to_string(), by.to_string());
        let new = app.writer.run(move |w| meta::block(w, &s, &why, &who)).await?;
        if meta::blob(&*app.store, sha).is_some() {
            self.remove(app, sha, true, by).await?;
        }
        Ok(new)
    }
    pub async fn unblock(&self, app: &Arc<App>, sha: &str) -> Result<bool, String> {
        let _lock = self.locks.take(sha).await;
        let sha = sha.to_string();
        app.writer.run(move |w| meta::unblock(w, &sha)).await
    }
    /// The bytes whatever the status, for a caller who has checked the requester; `?thumb=1` for the thumbnail.
    pub async fn raw(&self, app: &Arc<App>, sha: &str, r: &Req) -> Resp {
        let go = async {
            not_a_script(r)?;
            let b = meta::blob(&*app.store, sha).ok_or(E::new(404, "blob not found"))?;
            self.serve(app, r, sha, &b, r.param("thumb").as_deref() == Some("1"), "private, max-age=300").await
        };
        go.await.unwrap_or_else(|e: E| reason(e.status, &e.why))
    }

    // -------------------------------------------------------------- serving

    /// Files come from strangers but are served from our origin: never sniffed, never run.
    async fn serve(&self, app: &App, r: &Req, sha: &str, b: &Blob, thumb: bool, cache: &str) -> R<Resp> {
        let kind = if thumb { b.thumb.as_deref().ok_or(E::new(404, "thumbnail not found"))? } else { &b.kind };
        let (etag, name) = if thumb { (format!("\"{sha}.thumb\""), format!("{sha}.thumb")) } else { (format!("\"{sha}\""), sha.to_string()) };
        let inline = mime::inline_safe(kind);
        let place = if inline { "inline".into() } else { format!("attachment; filename=\"{name}.{}\"", mime::ext(kind)) };
        let head = |status: u16, body: Body| {
            let mut p = with(empty(status), &[
                ("content-type", mime::served_as(kind)), ("etag", &etag), ("cache-control", cache), ("x-content-type-options", "nosniff"),
                ("content-security-policy", mime::csp(kind)), ("cross-origin-resource-policy", "cross-origin"), ("content-disposition", &place),
            ]);
            *p.body_mut() = body;
            p
        };
        let nothing = || full(Bytes::new());
        if r.header("if-none-match").is_some_and(|h| h.split(',').map(str::trim).any(|t| t == "*" || t.trim_start_matches("W/") == etag)) {
            return Ok(head(304, nothing()));
        }
        // the bucket's own address doesn't send our headers, so only for types that are safe without
        if let Some(u) = self.places.load().redirect(sha).filter(|_| !thumb && inline && cache.starts_with("public")) {
            return Ok(with(head(307, nothing()), &[("location", &u), ("accept-ranges", "bytes")]));
        }
        let is_head = r.method == Method::HEAD;
        if thumb {
            let (body, n, _) = self.open(sha, b, true, None).await?.ok_or(E::new(404, "thumbnail not found"))?;
            if !is_head {
                app.metrics.c.blob_bytes_served.fetch_add(n.unwrap_or(0), Relaxed);
            }
            let p = head(200, if is_head { nothing() } else { body });
            return Ok(match n {
                Some(n) => with(p, &[("content-length", &n.to_string())]),
                None => p,
            });
        }
        // a range of something else than what the client has is no use to it
        let range = r.header("range").filter(|_| r.header("if-range").is_none_or(|t| t.trim() == etag));
        let range = match parse_range(range, b.size) {
            Range::Whole => None,
            Range::Part(a, z) => Some((a, z)),
            Range::Unsatisfiable => return Ok(with(reason(416, "range not satisfiable"), &[("content-range", &format!("bytes */{}", b.size))])),
        };
        let (body, part) = if is_head {
            (nothing(), range.is_some())
        } else {
            let (body, _, part) = self.open(sha, b, false, range).await?.ok_or(E::new(404, "blob data missing"))?;
            (body, part)
        };
        let (status, n) = match range {
            Some((a, z)) if part => (206, z - a + 1),
            _ => (200, b.size),
        };
        if !is_head {
            app.metrics.c.blob_bytes_served.fetch_add(n, Relaxed);
        }
        let p = with(head(status, body), &[("content-length", &n.to_string()), ("accept-ranges", "bytes")]);
        Ok(match range {
            Some((a, z)) if part => with(p, &[("content-range", &format!("bytes {a}-{z}/{}", b.size))]),
            _ => p,
        })
    }
}

fn not_a_script(r: &Req) -> R<()> {
    if r.header("sec-fetch-dest").is_some_and(mime::is_script_dest) { Err(E::new(403, "blobs can't be loaded as scripts")) } else { Ok(()) }
}

enum Range {
    Whole,
    Part(u64, u64),
    Unsatisfiable,
}
/// A single `bytes=` range; several, or a malformed one, get the whole blob as RFC 9110 allows.
fn parse_range(h: Option<&str>, size: u64) -> Range {
    let spec = h.and_then(|h| h.trim().split_once('=')).filter(|h| h.0.trim().eq_ignore_ascii_case("bytes")).and_then(|h| h.1.split_once('-'));
    let Some((a, z)) = spec.map(|(a, z)| (a.trim(), z.trim())) else { return Range::Whole };
    if (a.is_empty() && z.is_empty()) || !a.bytes().chain(z.bytes()).all(|b| b.is_ascii_digit()) {
        return Range::Whole;
    }
    let n = |s: &str| s.parse::<u64>().unwrap_or(u64::MAX);
    let (from, to) = if a.is_empty() {
        if n(z) == 0 {
            return Range::Unsatisfiable;
        }
        (size.saturating_sub(n(z)), u64::MAX)
    } else {
        (n(a), if z.is_empty() { u64::MAX } else { n(z) })
    };
    if to < from {
        Range::Whole
    } else if from >= size {
        Range::Unsatisfiable
    } else {
        Range::Part(from, to.min(size - 1))
    }
}

fn reason(status: u16, why: &str) -> Resp {
    let h: String = why.chars().take(512).map(|c| if (' '..='~').contains(&c) { c } else if c.is_whitespace() { ' ' } else { '?' }).collect();
    let mut r = with(reply(200, "text/plain; charset=utf-8", why.to_string()), &[("x-reason", &h)]);
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    r
}
fn json_ok(status: u16, body: String) -> Resp {
    reply(status, "application/json", body)
}

// ------------------------------------------------------------------ routes

pub async fn route(app: Arc<App>, mut r: Req) -> Resp {
    let mut resp = match handle(&app, &mut r).await {
        Ok(p) => p,
        Err(e) => reason(e.status, &e.why),
    };
    for (k, v) in CORS {
        resp.headers_mut().insert(HeaderName::from_static(k), HeaderValue::from_static(v));
    }
    // Refused before the body was read: keep reading for a while, or the connection is reset and many clients never see
    // the answer. Those that wait for a go-ahead haven't sent anything.
    let waits = r.headers.contains_key("expect");
    if let Some(mut b) = r.body.take().filter(|b| !waits && !hyper::body::Body::is_end_stream(b)) {
        tokio::spawn(tokio::time::timeout(Duration::from_secs(10), async move {
            let mut n = 0;
            while let Some(Ok(f)) = b.frame().await {
                n += f.data_ref().map_or(0, |d| d.len());
                if n > 32 << 20 {
                    break;
                }
            }
        }));
    }
    resp
}

fn is_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// The hash in `<sha256>`, `<sha256>.png` or `<sha256>.tar.gz`.
fn blob_name(p: &str) -> Option<&str> {
    let (sha, rest) = p.split_at_checked(64)?;
    let ext = |e: &str| (1..=16).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric());
    let ok = rest.is_empty() || rest.strip_prefix('.').is_some_and(|r| r.split('.').count() <= 2 && r.split('.').all(ext));
    (ok && is_sha(sha)).then_some(sha)
}

async fn handle(app: &Arc<App>, r: &mut Req) -> R<Resp> {
    let path = r.path.clone();
    let p = path.strip_prefix('/').unwrap_or("");
    let blob = blob_name(p);
    let thumb = p.strip_prefix("thumb/").and_then(|p| p.strip_suffix(".webp")).filter(|s| is_sha(s));
    let list = p.strip_prefix("list/").filter(|s| is_sha(s));
    // BUD-05 and BUD-09 aren't implemented; clients probing for them get an answer they can read
    if blob.is_none() && thumb.is_none() && list.is_none() && !matches!(p, "upload" | "mirror" | "media" | "report") {
        return Err(E::new(404, "not found"));
    }
    if matches!(p, "media" | "report") && r.method != Method::OPTIONS {
        return Err(E::new(404, "not supported by this server"));
    }
    match (r.method.as_str(), p) {
        ("OPTIONS", _) => Ok(empty(204)),
        ("PUT", "upload") => upload(app, r).await,
        ("HEAD", "upload") => preflight(app, r),
        ("GET", "upload") => Err(E::new(405, "use PUT /upload")),
        ("PUT", "mirror") => mirror(app, r).await,
        ("GET" | "HEAD", _) if let Some(sha) = blob.or(thumb) => {
            not_a_script(r)?;
            let b = visible(app, r, sha)?;
            let cache = if b.hidden() { "private, no-store" } else { "public, max-age=31536000, immutable" };
            app.blossom.serve(app, r, sha, &b, thumb.is_some(), cache).await
        }
        ("DELETE", _) if let Some(sha) = blob => delete(app, r, sha).await,
        ("GET" | "HEAD", _) if let Some(pk) = list => list_owned(app, r, pk).await,
        _ => Err(E::new(405, "method not allowed")),
    }
}

fn check_auth(app: &App, r: &Req, verb: &str, sha: Option<&str>, need_x: bool) -> R<Option<auth::Auth>> {
    auth::check(r.header("authorization"), verb, &app.blossom.address.load().1, sha, need_x)
}
fn need_auth(app: &App, r: &Req, verb: &str, sha: Option<&str>, need_x: bool) -> R<auth::Auth> {
    check_auth(app, r, verb, sha, need_x)?.ok_or(E::new(401, "authorization required"))
}
/// Anyone with a role in the admin panel may look at what isn't approved.
fn is_staff(app: &App, pk: &Key32) -> bool {
    app.users.owners().contains(pk) || app.users.get(pk).is_some_and(|u| u.role.is_some() && u.status != UserStatus::Banned && !u.denied)
}

/// Approved blobs are for everyone, pending ones for owners and staff, blocked ones for staff. Everyone else gets the
/// same answer as for a blob that doesn't exist.
fn visible(app: &App, r: &Req, sha: &str) -> R<Blob> {
    // before looking the blob up, so timing doesn't tell either; a bad token counts as none
    let viewer = check_auth(app, r, "get", Some(sha), false).ok().flatten().map(|a| (is_staff(app, &a.pubkey), meta::owned_at(&*app.store, sha, &hex(&a.pubkey)).is_some()));
    meta::blob(&*app.store, sha).filter(|b| match (b.status, viewer) {
        (Status::Approved, _) => true,
        (Status::Pending, Some((staff, owner))) => staff || owner,
        (Status::Blocked, Some((staff, _))) => staff,
        _ => false,
    }).ok_or(E::new(404, "blob not found"))
}

fn may_upload(app: &App, pk: &Key32) -> R<()> {
    let u = app.users.get(pk);
    if u.as_ref().is_some_and(|u| u.status == UserStatus::Banned || u.denied) {
        return Err(E::new(403, "pubkey is banned"));
    }
    let s = app.settings();
    let admin = app.users.role(pk).is_some_and(|r| r > Role::Viewer);
    match s.blossom.upload_access {
        Who::Anyone => Ok(()),
        Who::Admins if admin => Ok(()),
        Who::Admins => Err(E::new(403, "uploads are restricted to admins")),
        // on a public relay everyone counts as a member, as for groups
        Who::Members if app.users.is_member(pk) || s.access.mode == AccessMode::Public => Ok(()),
        Who::Members => Err(E::new(403, "uploads are restricted to members")),
    }
}
/// Bytes a pubkey may store. Its own quota wins, and 0 there means nothing; the default's 0 means unlimited.
fn quota(app: &App, pk: &Key32) -> u64 {
    match (app.users.get(pk).and_then(|u| u.blossom_quota), app.settings().blossom.default_quota_bytes) {
        (Some(q), _) => q,
        (None, 0) => u64::MAX,
        (None, q) => q,
    }
}
fn over_quota(used: u64, quota: u64) -> E {
    E::new(413, format!("storage quota exceeded ({used}/{quota} bytes used)"))
}
fn no_space() -> E {
    E::new(507, "this server has no space left for uploads")
}
fn fits_disk(dir: &std::path::Path, size: u64, floor: u64) -> bool {
    floor == 0 || free_space(dir).is_none_or(|n| n >= floor.saturating_add(size))
}
/// Bytes that all uploads together may still take.
fn total_left(app: &App) -> u64 {
    match app.settings().blossom.max_total_bytes {
        0 => u64::MAX,
        max => max.saturating_sub(app.blossom.totals().1),
    }
}
fn too_large(max: u64) -> E {
    E::new(413, format!("blob too large (max {max} bytes)"))
}
fn check_blob(app: &App, sha: &str, a: &auth::Auth) -> R<()> {
    if meta::refused(&*app.store, sha) {
        return Err(E::new(403, BLOCKED));
    }
    if !meta::current(&*app.store, sha, &hex(&a.pubkey), a.created_at) {
        return Err(E::new(401, STALE));
    }
    Ok(())
}
fn sha_header(r: &Req) -> R<Option<String>> {
    match r.header("x-sha-256").map(str::to_ascii_lowercase) {
        Some(h) if !is_sha(&h) => Err(E::new(400, "invalid X-SHA-256 header")),
        h => Ok(h),
    }
}
fn digits(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().unwrap_or(u64::MAX))
}

/// BUD-06: would this upload be accepted?
fn preflight(app: &App, r: &Req) -> R<Resp> {
    let s = app.settings();
    let sha = sha_header(r)?.ok_or(E::new(400, "missing X-SHA-256 header"))?;
    let size = digits(r.header("x-content-length").ok_or(E::new(411, "missing X-Content-Length header"))?).ok_or(E::new(400, "invalid X-Content-Length header"))?;
    if size == 0 {
        return Err(E::new(400, "empty blob"));
    }
    let a = need_auth(app, r, "upload", Some(&sha), true)?;
    may_upload(app, &a.pubkey)?;
    if size > s.blossom.max_upload_bytes {
        return Err(too_large(s.blossom.max_upload_bytes));
    }
    if let Some(t) = mime::normalize(r.header("x-content-type")).filter(|t| !mime::allowed(t, &s.blossom.allowed_mime_types)) {
        return Err(E::new(415, format!("type {t} is not allowed")));
    }
    check_blob(app, &sha, &a)?;
    let (pk, quota) = (hex(&a.pubkey), quota(app, &a.pubkey));
    let used = meta::usage(&*app.store, &pk).1;
    if !meta::owns(&*app.store, &sha, &pk) && used.saturating_add(size) > quota {
        return Err(over_quota(used, quota));
    }
    if meta::blob(&*app.store, &sha).is_none() && (size > total_left(app) || !fits_disk(&app.blossom.tmp(), size, s.blossom.min_free_bytes)) {
        return Err(no_space());
    }
    Ok(empty(200))
}

/// How much of a body to take: (limit, the refusal beyond it). Quota doesn't matter when whatever arrives is already
/// the pubkey's, nor the total when it's already here.
fn room(app: &App, a: &auth::Auth) -> (u64, impl Fn() -> E + Send + Sync + use<>) {
    let max = app.settings().blossom.max_upload_bytes;
    let pk = hex(&a.pubkey);
    let quota = if a.hashes.iter().all(|h| meta::owns(&*app.store, h, &pk)) { u64::MAX } else { quota(app, &a.pubkey) };
    let used = meta::usage(&*app.store, &pk).1;
    let left = quota.saturating_sub(used);
    let total = if a.hashes.iter().all(|h| meta::blob(&*app.store, h).is_some()) { u64::MAX } else { total_left(app) };
    (max.min(left).min(total), move || if total < max.min(left) { no_space() } else if left < max { over_quota(used, quota) } else { too_large(max) })
}

async fn upload(app: &Arc<App>, r: &mut Req) -> R<Resp> {
    let b = &app.blossom;
    b.ip_rate(app, r.ip)?;
    let sha = sha_header(r)?;
    let a = need_auth(app, r, "upload", sha.as_deref(), true)?;
    b.pubkey_rate(app, &a.pubkey)?;
    may_upload(app, &a.pubkey)?;
    let len = r.header("content-length").and_then(digits);
    let max = app.settings().blossom.max_upload_bytes;
    if len.is_some_and(|n| n > max) {
        return Err(too_large(max));
    }
    if let Some(s) = &sha {
        check_blob(app, s, &a)?;
    }
    let (room, too_big) = room(app, &a);
    if len.is_some_and(|n| n > room) {
        return Err(too_big());
    }
    let _slot = b.slot(app, r.ip)?;
    let declared = r.header("content-type").map(String::from);
    let body = r.body.as_mut().ok_or(E::new(400, "empty body"))?;
    let got = match b.receive(body, room, too_big, Duration::from_millis(app.cfg().blossom.upload_stall_ms), app.settings().blossom.min_free_bytes).await {
        Err(e) => {
            // nothing more to wait for from a stalled client
            r.body.take_if(|_| e.status == 408);
            return Err(e);
        }
        Ok(g) => g,
    };
    if got.size == 0 {
        return Err(E::new(400, "empty body"));
    }
    if sha.is_some_and(|s| s != got.sha) {
        return Err(E::new(409, "X-SHA-256 does not match body"));
    }
    if !a.hashes.contains(&got.sha) {
        return Err(E::new(401, "auth x tag does not match blob"));
    }
    let i = Ingest { pk: a.pubkey, signed: a.created_at, declared, mirror: false };
    detached(ingest(app.clone(), got, i)).await?
}

/// BUD-04: fetches a blob from another server.
async fn mirror(app: &Arc<App>, r: &mut Req) -> R<Resp> {
    let b = &app.blossom;
    let cfg = app.cfg();
    let c = &cfg.blossom;
    b.ip_rate(app, r.ip)?;
    let a = need_auth(app, r, "upload", None, false)?;
    b.pubkey_rate(app, &a.pubkey)?;
    may_upload(app, &a.pubkey)?;
    if a.hashes.iter().any(|h| meta::refused(&*app.store, h)) {
        return Err(E::new(403, BLOCKED));
    }
    // the one that arrives is checked again
    if !a.hashes.iter().any(|h| meta::current(&*app.store, h, &hex(&a.pubkey), a.created_at)) {
        return Err(E::new(401, STALE));
    }
    let stall = Duration::from_millis(c.upload_stall_ms);
    let body = match r.body.take() {
        Some(x) => tokio::time::timeout(stall, http_body_util::Limited::new(x, 16 << 10).collect()).await.map_err(|_| E::new(408, "upload stalled"))?
            .map_err(|_| E::new(413, "request too large"))?.to_bytes(),
        None => Bytes::new(),
    };
    let body: Value = serde_json::from_slice(&body).map_err(|_| E::new(400, "invalid JSON body"))?;
    let url = body["url"].as_str().ok_or(E::new(400, "missing url"))?;

    let _slot = b.slot(app, r.ip)?;
    let fetch = async {
        let res = fetch_remote(app, url).await?;
        let len = hyper::body::Body::size_hint(res.body()).exact();
        let declared = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(String::from);
        let (room, too_big) = room(app, &a);
        if len.is_some_and(|n| n > room) {
            return Err(too_big());
        }
        let got = b.receive(&mut res.into_body(), room, too_big, stall, app.settings().blossom.min_free_bytes).await.map_err(|e| match e.status {
            // the origin's doing, not our client's
            408 => E::new(504, "mirror source too slow"),
            499 => E::new(502, "mirror download failed"),
            _ => e,
        })?;
        Ok((got, declared))
    };
    let (got, declared) = tokio::time::timeout(Duration::from_millis(c.mirror_timeout_ms), fetch).await.map_err(|_| E::new(504, "mirror fetch timed out"))??;
    if !a.hashes.contains(&got.sha) {
        return Err(E::new(409, "mirrored blob hash does not match auth x tag"));
    }
    let i = Ingest { pk: a.pubkey, signed: a.created_at, declared, mirror: true };
    detached(ingest(app.clone(), got, i)).await?
}

/// Follows redirects itself, so every address on the way is checked.
pub async fn fetch_remote(app: &App, url: &str) -> R<hyper::Response<Incoming>> {
    let cfg = app.cfg();
    let c = &cfg.blossom;
    let mut url = parse_url(url).ok_or(E::new(400, "invalid mirror url"))?;
    for _ in 0..=5 {
        if !matches!(url.scheme_str(), Some("http" | "https")) {
            return Err(E::new(400, "mirror url must be http(s)"));
        }
        let req = hyper::Request::builder().uri(&url).header("accept", "*/*").header("user-agent", "beamhop (+blossom mirror)").body(full(Bytes::new()))
            .map_err(|_| E::new(400, "invalid mirror url"))?;
        let ports = (!c.mirror_allow_private).then_some(&c.mirror_ports[..]);
        let opts = FetchOpts { allow_private: c.mirror_allow_private, timeout: Duration::from_millis(c.mirror_timeout_ms), ports };
        let res = fetch::send(req, opts).await.map_err(|e| {
            crate::log::debug("blossom", &format!("mirror: {e}"));
            // what exactly went wrong would tell the client about our network
            match e.as_str() {
                fetch::REFUSED => E::new(403, "mirror target not allowed"),
                fetch::TIMEOUT => E::new(504, "mirror fetch timed out"),
                _ => E::new(502, "mirror fetch failed"),
            }
        })?;
        if res.status().is_success() {
            return Ok(res);
        }
        match res.headers().get("location").and_then(|l| l.to_str().ok()).filter(|_| res.status().is_redirection()) {
            Some(l) => url = join(&url, l).ok_or(E::new(502, "mirror source returned an error"))?,
            None => return Err(E::new(502, "mirror source returned an error")),
        }
    }
    Err(E::new(502, "too many redirects"))
}
/// An absolute address, with characters that should have been escaped but weren't.
pub fn parse_url(s: &str) -> Option<Uri> {
    let s: String = s.trim().bytes().map(|b| if b.is_ascii_graphic() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    s.parse::<Uri>().ok().filter(|u| u.scheme().is_some() && u.host().is_some_and(|h| !h.is_empty()))
}
fn join(base: &Uri, to: &str) -> Option<Uri> {
    let (scheme, auth) = (base.scheme_str()?, base.authority()?);
    let head = to.split(['/', '?', '#']).next().unwrap_or("");
    if head.contains(':') {
        return parse_url(to);
    }
    parse_url(&if to.starts_with("//") {
        format!("{scheme}:{to}")
    } else if to.starts_with('/') {
        format!("{scheme}://{auth}{to}")
    } else if to.starts_with('?') {
        format!("{scheme}://{auth}{}{to}", base.path())
    } else {
        format!("{scheme}://{auth}{}/{to}", base.path().rsplit_once('/').map_or("", |p| p.0))
    })
}

// ------------------------------------------------------------------ storing

struct Ingest {
    pk: Key32,
    /// when the token was signed
    signed: u64,
    declared: Option<String>,
    /// stored exactly as it came, and the origin's type is preferred
    mirror: bool,
}

/// Type and metadata: (type, the file without its metadata if that changed it).
fn inspect(got: &Got, i: &Ingest, root: &std::path::Path, list: &[String], strip: bool) -> R<(String, Option<Got>)> {
    // SAFETY: nothing else knows this file, so it doesn't change while it's mapped
    let map = unsafe { memmap2::Mmap::map(&*got.temp.file)? };
    let d = &map[..];
    let check = |t: &str| if mime::allowed(t, list) { Ok(()) } else { Err(E::new(415, format!("type {t} is not allowed"))) };
    let (sniffed, declared) = (mime::sniff(d), mime::normalize(i.declared.as_deref()));
    let kind = match (sniffed, declared) {
        // an origin's label isn't a way around the list: what the bytes are must be allowed too
        (Some(s), Some(t)) if i.mirror && t != mime::OCTETS && s != "image/svg+xml" => {
            check(s)?;
            t
        }
        (Some(s), _) => s.into(),
        (None, t) => mime::unrecognised(d, t.as_deref()),
    };
    check(&kind)?;
    if !strip || i.mirror {
        return Ok((kind, None));
    }
    let refuse = || E::new(415, format!("this {kind} file carries metadata (EXIF/XMP, possibly location) that this server can't remove; convert it to JPEG, PNG or WebP before uploading"));
    if media::unstrippable(d, &kind) {
        return Err(refuse());
    }
    if !media::strippable(&kind) {
        return Ok((kind, None));
    }
    let Some(pieces) = media::strip(d, &kind) else {
        return if media::leftover(d, &kind) { Err(refuse()) } else { Ok((kind, None)) };
    };
    let mut out = Sink::new(root)?;
    let mut buf = Vec::with_capacity(CHUNK);
    for c in pieces.iter().flat_map(|p| p.chunks(CHUNK)) {
        if buf.len() + c.len() > CHUNK {
            out.write(&buf)?;
            buf.clear();
        }
        buf.extend_from_slice(c);
    }
    out.write(&buf)?;
    let out = out.finish();
    // SAFETY: as above
    if out.size == 0 || media::leftover(&unsafe { memmap2::Mmap::map(&*out.temp.file)? }, &kind) {
        return Err(refuse());
    }
    Ok((kind, Some(out)))
}

/// From a received file to a stored blob: type rules, metadata, quota, thumbnail, bytes, record.
async fn ingest(app: Arc<App>, got: Got, i: Ingest) -> R<Resp> {
    let b = &app.blossom;
    let s = app.settings().blossom.clone();
    let (pk, signed, quota, max_total) = (hex(&i.pk), i.signed, quota(&app, &i.pk), s.max_total_bytes);
    let allowed = |k: &crate::store::Store, sha: &str| {
        if meta::refused(k, sha) {
            return Err(E::new(403, BLOCKED));
        }
        if meta::current(k, sha, &pk, signed) { Ok(()) } else { Err(E::new(401, STALE)) }
    };
    allowed(&app.store, &got.sha)?;
    let original = got.sha.clone();
    let root = b.tmp();
    let (got, kind) = blocking(move || {
        inspect(&got, &i, &root, &s.allowed_mime_types, s.strip_exif).map(|(kind, new)| (new.unwrap_or(got), kind))
    }).await??;
    let (sha, size) = (got.sha.clone(), got.size);
    let ox = (sha != original).then_some(original);
    if ox.is_some() {
        allowed(&app.store, &sha)?;
    }
    let used = meta::usage(&*app.store, &pk).1;
    if meta::owned_at(&*app.store, &sha, &pk).is_none() && used.saturating_add(size) > quota {
        return Err(over_quota(used, quota));
    }
    let got = Arc::new(got);
    // before taking the lock, so a slow one doesn't hold up moderation
    let mut thumb = None;
    if s.thumbnails && media::has_thumbnail(&kind) && meta::blob(&*app.store, &sha).is_none() {
        let _one = b.decoding.acquire().await;
        let (got, kind) = (got.clone(), kind.clone());
        thumb = blocking(move || media::thumbnail(&got.temp.path, &kind)).await.ok().flatten();
    }

    let _gate = b.gate.read().await;
    let _lock = b.locks.take(&sha).await;
    // a block or a deletion may have come in meanwhile
    allowed(&app.store, &sha)?;
    let old = meta::blob(&*app.store, &sha);
    let new = match &old {
        Some(row) => {
            if !b.has(&sha, row).await? {
                b.put(&got, row.hidden(), &row.kind).await?;
            }
            None
        }
        None => {
            // deleting a blob held for review and uploading it again doesn't skip the review
            let held = app.store.kv_get::<Option<String>>("bheld", &sha);
            let status = if held.is_some() || app.settings().blossom.require_approval { Status::Pending } else { Status::Approved };
            let mut row = Blob { size, kind, created: now(), status, by: held.flatten(), thumb: None };
            b.put(&got, row.hidden(), &row.kind).await?;
            if let Some((bytes, kind)) = thumb {
                if b.put_thumb(&sha, row.hidden(), bytes, kind).await.is_ok() {
                    row.thumb = Some(kind.into());
                }
            }
            Some(row)
        }
    };
    drop(got);

    let (tx_sha, tx_pk, tx_ox, tx_new) = (sha.clone(), pk.clone(), ox.clone(), new.clone());
    let done = app.writer.run(move |w| {
        // every hash involved, as the original isn't covered by the lock
        for s in [Some(&tx_sha), tx_ox.as_ref()].into_iter().flatten() {
            if meta::refused(w, s) {
                return Ok(Err((403, BLOCKED.to_string())));
            }
            if !meta::current(w, s, &tx_pk, signed) {
                return Ok(Err((401, STALE.to_string())));
            }
        }
        let owned = meta::owned_at(w, &tx_sha, &tx_pk);
        let used = meta::usage(w, &tx_pk).1;
        if owned.is_none() && used.saturating_add(size) > quota {
            let e = over_quota(used, quota);
            return Ok(Err((e.status, e.why)));
        }
        if tx_new.is_some() && max_total > 0 && w.kv_get::<Stats>("bstat", "all")?.unwrap_or_default().bytes.saturating_add(size) > max_total {
            let e = no_space();
            return Ok(Err((e.status, e.why)));
        }
        let stats = match &tx_new {
            Some(row) => Some(meta::insert(w, &tx_sha, row)?),
            None => None,
        };
        let at = owned.unwrap_or_else(now);
        if owned.is_none() {
            meta::add_owner(w, &tx_sha, &tx_pk, size, at)?;
        }
        if let Some(o) = &tx_ox {
            meta::link(w, o, &tx_sha)?;
        }
        Ok(Ok((at, stats)))
    }).await;
    let refused = match done {
        Ok(Ok((at, stats))) => {
            if let Some(s) = stats {
                b.note(s);
                app.metrics.c.blobs_uploaded.fetch_add(1, Relaxed);
            }
            let created = new.is_some();
            let row = new.or(old).unwrap();
            return Ok(json_ok(if created { 201 } else { 200 }, b.descriptor(&sha, &row, at, ox.as_deref()).to_string()));
        }
        Ok(Err((status, why))) => E::new(status, why),
        Err(e) => e.into(),
    };
    // bytes without a record would never be found again
    if new.is_some() && meta::blob(&*app.store, &sha).is_none() {
        b.erase(&app, &sha).await;
    }
    Err(refused)
}

async fn release(app: Arc<App>, sha: String, pk: Key32, at: u64, token: Option<(String, u64)>) -> Result<Release, String> {
    let b = &app.blossom;
    let _lock = b.locks.take(&sha).await;
    let s = sha.clone();
    let r = app.writer.run(move |w| meta::release(w, &s, &pk, at, token)).await?;
    if let Release::Erased(s) = &r {
        b.note(s.clone());
        b.erase(&app, &sha).await;
    }
    Ok(r)
}

async fn delete(app: &Arc<App>, r: &Req, sha: &str) -> R<Resp> {
    let a = need_auth(app, r, "delete", Some(sha), true)?;
    let missing = || E::new(404, "blob not found");
    let not_yours = |b: &Blob| if b.hidden() { missing() } else { E::new(403, "you do not own this blob") };
    let b = meta::blob(&*app.store, sha).ok_or_else(missing)?;
    // the token's clock is the signer's, like that of the upload tokens this makes void
    let token = Some((format!("{}:{sha}", hex(&a.id)), a.expiration));
    match detached(release(app.clone(), sha.to_string(), a.pubkey, a.created_at, token)).await?? {
        Release::NotOwner => Err(not_yours(&b)),
        Release::TokenUsed => Err(E::new(401, "auth token already used")),
        Release::Kept | Release::Erased(_) => Ok(empty(200)),
    }
}

/// BUD-12, with BUD-02's `since` and `until`.
async fn list_owned(app: &Arc<App>, r: &Req, pk: &str) -> R<Resp> {
    if !app.rate.take(app.rate.key("bloblist", &[&ip_bytes(ip_key(r.ip))]), 120.0, 120.0, 1.0) {
        return Err(E::new(429, "too many list requests, slow down"));
    }
    let all = check_auth(app, r, "list", None, false).ok().flatten().is_some_and(|a| hex(&a.pubkey) == pk || is_staff(app, &a.pubkey));
    let q = form(&r.query);
    let get = |n: &str| q.iter().find(|p| p.0 == n).map(|p| p.1.as_str()).filter(|v| !v.is_empty());
    let int = |n: &str| get(n).map(|v| digits(v).ok_or_else(|| E::new(400, format!("invalid {n}")))).transpose();
    let cursor = get("cursor").map(str::to_ascii_lowercase);
    if cursor.as_ref().is_some_and(|c| !is_sha(c)) {
        return Err(E::new(400, "invalid cursor"));
    }
    let (since, until, limit) = (int("since")?.unwrap_or(0), int("until")?, int("limit")?.unwrap_or(10_000).clamp(1, 10_000) as usize);
    let (app, pk) = (app.clone(), pk.to_string());
    let out = blocking(move || {
        let b = &app.blossom;
        let mut out = String::from("[");
        meta::each_owned(&app.store, &pk, meta::Page { since, until, cursor: cursor.as_deref(), limit, all }, |sha, row, at| {
            if out.len() > 1 {
                out.push(',');
            }
            out += &b.descriptor(sha, row, at, None).to_string();
        });
        out + "]"
    }).await?;
    Ok(json_ok(200, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_and_ranges() {
        let h = "ab".repeat(32);
        for (p, ok) in [("", true), (".png", true), (".tar.gz", true), (".", false), ("..png", false), (".a.b.c", false), ("0", false), (".p%2f", false)] {
            assert_eq!(blob_name(&format!("{h}{p}")).is_some(), ok, "{p}");
        }
        assert!(blob_name(&h.to_uppercase()).is_none() && blob_name("é").is_none());
        let r = |h: &str| match parse_range(Some(h), 100) {
            Range::Whole => "whole".into(),
            Range::Unsatisfiable => "none".into(),
            Range::Part(a, b) => format!("{a}-{b}"),
        };
        let huge = "9".repeat(30);
        for (h, want) in [("bytes=0-9", "0-9"), ("bytes=10-", "10-99"), ("bytes=-5", "95-99"), ("BYTES=90-500", "90-99"), ("bytes=100-", "none"), ("bytes=-0", "none"),
            ("bytes=9-3", "whole"), ("bytes=0-1,3-4", "whole"), ("bytes=-", "whole"), ("items=0-1", "whole"), ("bytes=1e3-", "whole"), ("bytes=0--1", "whole")] {
            assert_eq!(r(h), want, "{h}");
        }
        assert_eq!((r(&format!("bytes=0-{huge}")), r(&format!("bytes={huge}-")), r(&format!("bytes=-{huge}"))), ("0-99".into(), "none".into(), "0-99".into()));
    }
    #[test]
    fn redirects() {
        let b = parse_url("http://a.example/x/y?q").unwrap();
        for (to, want) in [("/z", "http://a.example/z"), ("z", "http://a.example/x/z"), ("?p", "http://a.example/x/y?p"), ("//b/z", "http://b/z"), ("https://c/", "https://c/")] {
            assert_eq!(join(&b, to).unwrap().to_string(), want);
        }
        for bad in ["not a url", "http://[::1", "data:text/plain,hi", "javascript:alert(1)", "/x", ""] {
            assert!(parse_url(bad).is_none(), "{bad}");
        }
    }
}
