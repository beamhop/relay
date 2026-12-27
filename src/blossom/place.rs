//! Where blobs are kept, and moving them somewhere else while the server runs.
//!
//! After a switch new files go to the new place. Those in the old one keep being served from there until each has been
//! copied, checked against its hash and only then deleted, so an interruption at any point loses nothing.
use super::disk::{self, FileBody, Got, Sink};
use super::meta::{self, Blob};
use super::s3::{Payload, S3};
use super::{E, R, blocking};
use crate::app::App;
use crate::config::S3Config;
use crate::http::Body;
use crate::server::{Storage, StorageState, free_space};
use http_body_util::BodyExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

pub type Opened = (Body, Option<u64>, bool);

pub struct Place {
    pub what: Storage,
    /// disk: the root; S3: a local folder for files on their way
    root: PathBuf,
    s3: Option<S3>,
}
pub struct Places {
    pub main: Place,
    /// holds files that weren't moved yet
    pub old: Option<Place>,
}
impl Places {
    /// The bucket's own address for a blob, once all blobs are there.
    pub fn redirect(&self, sha: &str) -> Option<String> {
        if self.old.is_some() { None } else { self.main.s3.as_ref()?.public_url(sha) }
    }
}

impl Place {
    pub fn new(what: &Storage, tmp: &Path) -> Result<Place, String> {
        let (root, s3) = match what {
            Storage::Disk { path } => (path.clone(), None),
            Storage::S3(c) => {
                c.check()?;
                (tmp.to_owned(), Some(S3::new(c)?))
            }
        };
        Ok(Place { what: what.clone(), root, s3 })
    }
    pub fn name(&self) -> String {
        match &self.what {
            Storage::Disk { path } => path.display().to_string(),
            Storage::S3(c) => format!("bucket {} at {}", c.bucket, c.endpoint),
        }
    }
    pub fn tmp(&self) -> &Path {
        &self.root
    }
    pub fn sweep(&self) -> std::io::Result<usize> {
        disk::sweep(&self.root)
    }
    /// Writes, reads back and removes a small file.
    pub async fn check(&self) -> Result<(), String> {
        if let Some(s) = &self.s3 {
            return s.check().await;
        }
        let root = self.root.clone();
        let r = tokio::task::spawn_blocking(move || {
            let key = format!("check-{}", crate::util::hex(&crate::util::random::<6>()));
            disk::store_bytes(&root, &key, b"ok")?;
            let same = std::fs::read(disk::path(&root, &key))? == b"ok";
            disk::remove(&root, &key)?;
            if same { Ok(()) } else { Err(std::io::Error::other("what was read isn't what was written")) }
        });
        r.await.map_err(|e| e.to_string())?.map_err(|e| format!("{}: {e}", self.root.display()))
    }

    pub async fn put(&self, got: &Arc<Got>, hidden: bool, kind: &str) -> R<()> {
        if let Some(s3) = &self.s3 {
            return Ok(s3.put(&got.sha, false, hidden, Payload::File(&got.temp.file, got.size, &got.sha), kind).await?);
        }
        let (root, got) = (self.root.clone(), got.clone());
        Ok(blocking(move || disk::store(&root, &got.sha, &got.temp)).await??)
    }
    pub async fn put_thumb(&self, sha: &str, hidden: bool, b: Vec<u8>, kind: &str) -> R<()> {
        if let Some(s3) = &self.s3 {
            return Ok(s3.put(sha, true, hidden, Payload::Bytes(&b.into()), kind).await?);
        }
        let (root, key) = (self.root.clone(), format!("{sha}.thumb.webp"));
        Ok(blocking(move || disk::store_bytes(&root, &key, &b)).await??)
    }
    pub async fn has(&self, sha: &str, b: &Blob) -> R<bool> {
        if let Some(s3) = &self.s3 {
            return Ok(s3.has(sha, b.hidden(), b.size).await?);
        }
        let (p, size) = (disk::path(&self.root, sha), b.size);
        blocking(move || std::fs::metadata(p).is_ok_and(|m| m.len() == size)).await
    }
    pub async fn open(&self, sha: &str, b: &Blob, thumb: bool, range: Option<(u64, u64)>) -> R<Option<Opened>> {
        if let Some(s3) = &self.s3 {
            return Ok(s3.get(sha, thumb, b.hidden(), range).await?);
        }
        let p = disk::path(&self.root, &if thumb { format!("{sha}.thumb.webp") } else { sha.to_string() });
        let size = (!thumb).then_some(b.size);
        let r = blocking(move || FileBody::open(&p, size, range)).await??;
        Ok(r.map(|(b, n)| (b, Some(n), range.is_some())))
    }
    pub async fn erase(&self, sha: &str) -> Result<(), String> {
        if let Some(s3) = &self.s3 {
            return s3.delete(sha).await;
        }
        let (root, sha) = (self.root.clone(), sha.to_string());
        tokio::task::spawn_blocking(move || disk::remove(&root, &sha).and(disk::remove(&root, &format!("{sha}.thumb.webp"))))
            .await.unwrap_or_else(|_| Err(std::io::Error::other("task failed"))).map_err(|e| e.to_string())
    }
    pub async fn hide(&self, sha: &str, hidden: bool, thumb: bool) -> Result<(), String> {
        match &self.s3 {
            Some(s) => s.hide(sha, hidden, thumb).await,
            None => Ok(()),
        }
    }
}

// ------------------------------------------------------------------ switching

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub running: bool,
    pub done: usize,
    pub total: usize,
    pub bytes: u64,
    pub failed: usize,
    pub error: Option<String>,
    #[serde(skip)]
    pub stop: bool,
}

/// Completes what the panel sent: a secret left empty stays as it is.
fn complete(app: &App, s: Storage) -> Result<Storage, String> {
    match s {
        Storage::Disk { path } => {
            if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) {
                return Err("give the folder's full path, starting with /".into());
            }
            Ok(Storage::Disk { path })
        }
        Storage::S3(c) => complete_s3(app, c, None).map(Storage::S3),
    }
}
/// `also`: other settings whose secret may be used again.
pub fn complete_s3(app: &App, mut c: S3Config, also: Option<&S3Config>) -> Result<S3Config, String> {
    for v in [&mut c.endpoint, &mut c.region, &mut c.bucket, &mut c.access_key_id, &mut c.secret_access_key] {
        *v = v.trim().to_string();
    }
    c.endpoint = c.endpoint.trim_end_matches('/').into();
    c.public_url = c.public_url.map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
    if c.secret_access_key.is_empty() {
        let p = app.blossom.places.load();
        // only for the same account: a secret must not be sent to another server
        let media = [Some(&p.main), p.old.as_ref()].into_iter().flatten().filter_map(|p| if let Storage::S3(o) = &p.what { Some(o) } else { None });
        let known = also.into_iter().chain(media).find(|o| !o.secret_access_key.is_empty() && o.endpoint.trim_end_matches('/') == c.endpoint && o.access_key_id == c.access_key_id);
        c.secret_access_key = known.ok_or("enter the secret access key")?.secret_access_key.clone();
    }
    c.check()?;
    Ok(c)
}
/// The same files, though perhaps with other credentials.
fn same(a: &Storage, b: &Storage) -> bool {
    match (a, b) {
        (Storage::Disk { path: a }, Storage::Disk { path: b }) => a.components().eq(b.components()),
        (Storage::S3(a), Storage::S3(b)) => a.bucket == b.bucket && a.endpoint.trim_end_matches('/') == b.endpoint.trim_end_matches('/'),
        _ => false,
    }
}

/// Where new files go.
pub fn main(app: &App) -> Storage {
    app.blossom.places.load().main.what.clone()
}
pub fn view(app: &App) -> Value {
    let p = app.blossom.places.load();
    let (files, bytes) = app.blossom.totals();
    let free = |p: &Place| if let Storage::Disk { path } = &p.what { free_space(path) } else { None };
    json!({
        "enabled": app.cfg().blossom.enabled, "url": app.cfg().url(), "main": p.main.what.view(), "old": p.old.as_ref().map(|o| o.what.view()),
        "configured": Storage::configured(&app.base).view(), "files": files, "bytes": bytes, "freeBytes": free(&p.main), "move": &*app.blossom.moving.lock(),
        "defaultPath": std::path::absolute(app.base.data_dir.join("blobs")).unwrap_or_default(),
    })
}
/// Tries a storage without using it. Returns how long that took in milliseconds.
pub async fn test(app: &App, s: Storage) -> Result<u64, String> {
    let s = complete(app, s)?;
    let t = Instant::now();
    Place::new(&s, &app.base.data_dir.join("blobs"))?.check().await?;
    Ok(t.elapsed().as_millis() as u64)
}

/// Uses another storage from now on. `bring`: also move the files that are already there.
pub async fn switch(app: &Arc<App>, s: Storage, bring: bool) -> Result<(), String> {
    let b = &app.blossom;
    let _one = b.switching.lock().await;
    let s = complete(app, s)?;
    let tmp = app.base.data_dir.join("blobs");
    let next = Place::new(&s, &tmp)?;
    next.check().await?;
    next.sweep_new().await;
    let now = b.places.load_full();
    let mut st = StorageState { main: Some(s.clone()), old: now.old.as_ref().map(|o| o.what.clone()), moving: false };
    if !same(&now.main.what, &s) {
        if b.moving.lock().running {
            return Err("files are still being moved; wait for that or stop it first".into());
        }
        match &now.old {
            // back to where the files were: what was uploaded meanwhile is now the part to move
            Some(o) if !same(&o.what, &s) => return Err(format!("some files are still in {}; move them first", o.name())),
            _ => {}
        }
        st.old = (b.totals().0 > 0).then(|| now.main.what.clone());
        st.moving = bring && st.old.is_some();
    } else if st.old.is_some() {
        st.moving = bring || b.moving.lock().running;
    }
    let old = st.old.as_ref().map(|o| Place::new(o, &tmp)).transpose()?;
    let (save, go) = (st.clone(), st.moving);
    // waits for uploads being stored, and holds up new ones for a moment
    let _gate = b.gate.write().await;
    if let (Some(from), Some(to)) = (&now.main.s3, &next.s3) {
        if same(&now.main.what, &s) && from.hides_differently(to) {
            for (sha, thumb) in meta::hidden(&app.store) {
                to.adopt(from, &sha, thumb).await?;
            }
        }
    }
    app.writer.run(move |w| w.kv_put("server", "storage", &save)).await?;
    b.places.store(Arc::new(Places { main: next, old }));
    crate::log::info("blossom", &format!("files are now stored in {}", b.places.load().main.name()));
    if go {
        start_move(app);
    }
    Ok(())
}
impl Place {
    async fn sweep_new(&self) {
        let root = self.root.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::create_dir_all(root.join("tmp"))).await;
    }
}

pub async fn begin_move(app: &Arc<App>) -> Result<(), String> {
    if app.blossom.places.load().old.is_none() {
        return Err("there are no files to move".into());
    }
    remember(app, true).await?;
    start_move(app);
    Ok(())
}
pub async fn stop_move(app: &App) -> Result<(), String> {
    app.blossom.moving.lock().stop = true;
    remember(app, false).await
}
async fn remember(app: &App, moving: bool) -> Result<(), String> {
    app.writer.run(move |w| {
        let mut s: StorageState = w.kv_get("server", "storage")?.unwrap_or_default();
        s.moving = moving;
        w.kv_put("server", "storage", &s)
    }).await
}

pub fn start_move(app: &Arc<App>) {
    {
        let mut m = app.blossom.moving.lock();
        if m.running {
            m.stop = false;
            return;
        }
        *m = Progress { running: true, ..Default::default() };
    }
    let app = app.clone();
    tokio::spawn(async move {
        let r = run(&app).await;
        let mut m = app.blossom.moving.lock();
        m.running = false;
        if let Err(e) = r {
            m.error = Some(e.why);
        }
        let (n, failed) = (m.done, m.failed);
        drop(m);
        if failed > 0 {
            app.alert("warning", "Some files weren't moved", &format!("{failed} files are still in the old storage; try again on the Storage page"));
        } else {
            crate::log::info("blossom", &format!("moved {n} files"));
        }
    });
}

async fn run(app: &Arc<App>) -> R<()> {
    let b = &app.blossom;
    let mut shas = Vec::new();
    meta::each_recent(&app.store, |s| {
        shas.push(s.to_string());
        true
    });
    b.moving.lock().total = shas.len();
    for sha in shas {
        if b.moving.lock().stop || app.stopping.load(Relaxed) {
            return Ok(());
        }
        let r = one(app, &sha).await;
        let mut m = b.moving.lock();
        m.done += 1;
        match r {
            Ok(n) => m.bytes += n,
            Err(e) => {
                m.failed += 1;
                m.error = Some(format!("{sha}: {}", e.why));
            }
        }
    }
    if b.moving.lock().failed > 0 {
        return remember(app, false).await.map_err(E::from);
    }
    // uploads never go to the old place, so nothing can have been added to it
    let _one = b.switching.lock().await;
    app.writer.run(|w| {
        let mut s: StorageState = w.kv_get("server", "storage")?.unwrap_or_default();
        (s.old, s.moving) = (None, false);
        w.kv_put("server", "storage", &s)
    }).await?;
    let p = b.places.load_full();
    b.places.store(Arc::new(Places { main: Place::new(&p.main.what, p.main.tmp())?, old: None }));
    Ok(())
}

/// Moves one blob; nobody can delete or hide it meanwhile. Returns the bytes copied.
async fn one(app: &Arc<App>, sha: &str) -> R<u64> {
    let b = &app.blossom;
    let _lock = b.locks.take(sha).await;
    let p = b.places.load_full();
    let (Some(old), Some(row)) = (&p.old, meta::blob(&*app.store, sha)) else { return Ok(0) };
    let mut copied = 0;
    if !p.main.has(sha, &row).await? {
        let (mut body, ..) = old.open(sha, &row, false, None).await?.ok_or_else(|| E::new(500, "the file is missing from the old storage"))?;
        let root = p.main.tmp().to_owned();
        let mut sink = blocking(move || Sink::new(&root)).await??;
        while let Some(f) = body.frame().await {
            let Ok(d) = f.map_err(|e| E::new(500, format!("reading failed: {e}")))?.into_data() else { continue };
            sink = blocking(move || sink.write(&d).map(|_| sink)).await??;
        }
        let got = sink.finish();
        if got.sha != sha {
            return Err(E::new(500, "the file in the old storage is damaged"));
        }
        copied = got.size;
        p.main.put(&Arc::new(got), row.hidden(), &row.kind).await?;
        if !p.main.has(sha, &row).await? {
            return Err(E::new(500, "the copy could not be found afterwards"));
        }
    }
    if let Some(kind) = &row.thumb {
        if let Some((t, ..)) = old.open(sha, &row, true, None).await? {
            let t = http_body_util::Limited::new(t, 8 << 20).collect().await.map_err(|e| E::new(500, format!("reading a thumbnail failed: {e}")))?;
            p.main.put_thumb(sha, row.hidden(), t.to_bytes().to_vec(), kind).await?;
        }
    }
    old.erase(sha).await.map_err(|e| E::new(500, format!("copied, but not deleted from the old storage: {e}")))?;
    Ok(copied)
}
