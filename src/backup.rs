//! A backup is one file with everything but the uploaded media: the database, the relay's key, settings that came from
//! the configuration, plugins and the location database. It's written in one pass while the relay runs, compressed, and
//! encrypted if there's a passphrase.
//!
//! Layout: a line naming the format, a line of JSON that says what's inside, then the content. Encrypted content is cut
//! into pieces sealed with their number and whether they're the last, so nothing can be reordered or cut off unnoticed.
//! Inside is a gzip stream of named files, ending with a hash of it all.
//!
//! Restoring unpacks next to the live data and checks everything first. Only then, and only at a start, the new data
//! takes the old one's place; what was there before is kept in `before-restore`.
use crate::app::App;
use crate::config::Config;
use crate::server::{Overrides, Storage, StorageState};
use crate::store::Store;
use crate::util::{Key32, hex, now, random, unhex};
use crate::writer::Writer;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, BufWriter, Error, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: &str = "beamhop backup 1\n";
const PIECE: usize = 64 << 10;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    pub version: String,
    pub created_at: u64,
    pub relay: String,
    pub name: String,
    pub url: Option<String>,
    pub events: u64,
    pub files: u64,
    pub file_bytes: u64,
    /// "disk" or "s3"
    pub storage: String,
    /// the folder or bucket
    pub place: String,
    /// for the passphrase; None: not encrypted
    pub salt: Option<String>,
}
/// What isn't in the database.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Carry {
    secret: String,
    owners: Vec<String>,
    /// configured values the panel could also have set
    config: Map<String, Value>,
    url: Option<String>,
    storage: Option<StorageState>,
}

// ------------------------------------------------------------------ sealing

fn key(pass: &str, salt: &str) -> Result<LessSafeKey, String> {
    use argon2::{Algorithm, Argon2, Params, Version};
    let salt = unhex::<16>(salt).ok_or("the backup's header is damaged")?;
    let mut k = [0u8; 32];
    let p = Params::new(64 << 10, 3, 1, Some(32)).map_err(|e| e.to_string())?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, p).hash_password_into(pass.as_bytes(), &salt, &mut k).map_err(|e| e.to_string())?;
    Ok(LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &k).map_err(|_| "bad key")?))
}
fn nonce(n: u64, last: bool) -> Nonce {
    let mut b = [0u8; 12];
    b[..8].copy_from_slice(&n.to_le_bytes());
    b[8] = last as u8;
    Nonce::assume_unique_for_key(b)
}
struct Seal<W: Write> {
    to: W,
    key: Option<LessSafeKey>,
    aad: Vec<u8>,
    buf: Vec<u8>,
    n: u64,
}
impl<W: Write> Seal<W> {
    fn piece(&mut self, last: bool) -> std::io::Result<()> {
        if let Some(k) = &self.key {
            k.seal_in_place_append_tag(nonce(self.n, last), Aad::from(&self.aad), &mut self.buf).map_err(|_| Error::other("encryption failed"))?;
            self.to.write_all(&(self.buf.len() as u32 | (last as u32) << 31).to_le_bytes())?;
        }
        self.to.write_all(&self.buf)?;
        self.buf.clear();
        self.n += 1;
        Ok(())
    }
    fn finish(mut self) -> std::io::Result<W> {
        self.piece(true)?;
        self.to.flush()?;
        Ok(self.to)
    }
}
impl<W: Write> Write for Seal<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        // one that's full waits, as it may turn out to be the last
        if self.buf.len() == PIECE {
            self.piece(false)?;
        }
        let n = b.len().min(PIECE - self.buf.len());
        self.buf.extend_from_slice(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct Unseal<R: Read> {
    from: R,
    key: Option<LessSafeKey>,
    aad: Vec<u8>,
    buf: Vec<u8>,
    at: usize,
    n: u64,
    last: bool,
}
impl<R: Read> Read for Unseal<R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let Some(k) = &self.key else { return self.from.read(out) };
        while self.at == self.buf.len() {
            if self.last {
                return Ok(0);
            }
            let mut l = [0u8; 4];
            self.from.read_exact(&mut l)?;
            let l = u32::from_le_bytes(l);
            self.last = l >> 31 == 1;
            let len = (l & 0x7fff_ffff) as usize;
            if !(16..=PIECE + 16).contains(&len) {
                return Err(Error::new(ErrorKind::InvalidData, "the backup is damaged"));
            }
            self.buf.resize(len, 0);
            self.from.read_exact(&mut self.buf)?;
            let why = if self.n == 0 { "wrong passphrase" } else { "the backup is damaged" };
            let plain = k.open_in_place(nonce(self.n, self.last), Aad::from(&self.aad), &mut self.buf).map_err(|_| Error::new(ErrorKind::InvalidData, why))?.len();
            self.buf.truncate(plain);
            (self.at, self.n) = (0, self.n + 1);
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

// ------------------------------------------------------------------ making one

/// Hashes everything on its way.
struct Out<W: Write>(GzEncoder<Seal<W>>, Sha256);
impl<W: Write> Out<W> {
    fn put(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.1.update(b);
        self.0.write_all(b)
    }
    fn file(&mut self, name: &str, mut from: impl Read) -> std::io::Result<()> {
        self.put(&[1])?;
        self.put(&(name.len() as u16).to_le_bytes())?;
        self.put(name.as_bytes())?;
        let mut b = vec![0; PIECE];
        loop {
            let n = from.read(&mut b)?;
            self.put(&(n as u32).to_le_bytes())?;
            if n == 0 {
                return Ok(());
            }
            self.put(&b[..n])?;
        }
    }
}
/// Configured values that differ from the defaults and that the panel could have set. The proxy belongs to the server.
fn configured(b: &Config) -> Map<String, Value> {
    let d = Config::default();
    let mut m = Map::new();
    if b.metrics_token != d.metrics_token { m.insert("metricsToken".into(), json!(b.metrics_token)); }
    if b.prometheus != d.prometheus { m.insert("prometheus".into(), json!(b.prometheus)); }
    if b.metrics_retention_days != d.metrics_retention_days { m.insert("metricsRetentionDays".into(), json!(b.metrics_retention_days)); }
    if b.push_subject != d.push_subject { m.insert("pushSubject".into(), json!(b.push_subject)); }
    let (b, d) = (&b.blossom, &d.blossom);
    let mut x = Map::new();
    if b.enabled != d.enabled { x.insert("enabled".into(), json!(b.enabled)); }
    for (k, b, d) in [("uploadsPerMinutePerIp", json!(b.uploads_per_minute_per_ip), json!(d.uploads_per_minute_per_ip)), ("uploadsPerMinutePerPubkey", json!(b.uploads_per_minute_per_pubkey), json!(d.uploads_per_minute_per_pubkey)),
        ("maxConcurrentUploads", json!(b.max_concurrent_uploads), json!(d.max_concurrent_uploads)), ("maxConcurrentUploadsPerIp", json!(b.max_concurrent_uploads_per_ip), json!(d.max_concurrent_uploads_per_ip))] {
        if b != d { x.insert(k.into(), b); }
    }
    if !x.is_empty() { m.insert("blossom".into(), x.into()); }
    m
}

/// Identifies what the configuration says of the things a backup carries, without giving any of it away.
fn fingerprint(app: &App) -> String {
    let b = &app.base;
    let v = json!([hex(&app.key.secret_key().secret_bytes()), b.url(), b.owners, configured(b), Storage::configured(b), b.geoip_db, b.plugins_dir]);
    hex(&crate::util::sha256(v.to_string().as_bytes()))
}
/// Called by the server at its start.
pub fn remember(app: &App) {
    let f = fingerprint(app);
    app.writer.submit(move |w| w.kv_put("server", "configured", &f), |_| {});
}
/// A command started from a shell may not see the variables the server was started with.
pub fn same_config(app: &App) -> Result<(), String> {
    match app.store.kv_get::<String>("server", "configured") {
        Some(f) if f != fingerprint(app) => Err("this command sees another configuration than the server, so the backup would lack things such as its address or owners; run it with the same config file and BEAMHOP_ variables, or make the backup on the Server page of the admin panel".into()),
        _ => Ok(()),
    }
}

/// Writes a backup. Takes as long as reading the database once; the relay goes on meanwhile. `seen` is told how many
/// bytes of the database are done.
pub fn write<W: Write>(app: &App, to: W, pass: Option<&str>, mut seen: impl FnMut(u64)) -> Result<W, String> {
    let e = |e: std::io::Error| format!("the backup could not be written: {e}");
    // events that are kept elsewhere come along too
    crate::database::bring_home(app)?;
    let cfg = app.cfg();
    let overrides = Overrides::load(&app.store);
    let st: StorageState = app.store.kv_get("server", "storage").unwrap_or_default();
    let main = st.main.clone().unwrap_or_else(|| Storage::configured(&app.base));
    let (files, file_bytes) = app.blossom.stored(&app.store);
    let url = (cfg.public_url.is_some() || overrides.has("publicUrl")).then(|| cfg.url());
    let salt = pass.map(|_| hex(&random::<16>()));
    let (storage, place) = match &main {
        Storage::Disk { path } => ("disk", std::path::absolute(path).unwrap_or(path.clone()).display().to_string()),
        Storage::S3(s) => ("s3", s.bucket.clone()),
    };
    let head = Header {
        version: crate::app::VERSION.into(), created_at: now(), relay: crate::util::npub(&app.pubkey), name: app.settings().info.name.clone(), url: url.clone(), events: app.store.local_len(), files, file_bytes,
        storage: storage.into(), place, salt: salt.clone(),
    };
    let head = serde_json::to_string(&head).map_err(|e| e.to_string())? + "\n";
    let carry = Carry {
        secret: hex(&app.key.secret_key().secret_bytes()), owners: app.users.owners().iter().map(|o| hex(o)).collect(), config: configured(&app.base), url,
        storage: Some(StorageState { main: Some(main), ..st }),
    };
    let key = pass.zip(salt).map(|(p, s)| key(p, &s)).transpose()?;
    let mut to = to;
    to.write_all(MAGIC.as_bytes()).and_then(|_| to.write_all(head.as_bytes())).map_err(e)?;
    let seal = Seal { to, key, aad: head.into_bytes(), buf: Vec::with_capacity(PIECE + 16), n: 0 };
    let mut o = Out(GzEncoder::new(seal, Compression::fast()), Sha256::new());
    o.file("carry.json", &serde_json::to_vec(&carry).map_err(|e| e.to_string())?[..]).map_err(e)?;
    for (name, path) in app.plugins.files() {
        o.file(&format!("plugins/{name}.wasm"), File::open(path).map_err(e)?).map_err(e)?;
    }
    let geo = crate::server::geoip_path(&app.base);
    if let Some(p) = if geo.exists() { Some(geo) } else { app.base.geoip_db.clone().filter(|p| p.exists()) } {
        o.file("geoip.mmdb", File::open(p).map_err(e)?).map_err(e)?;
    }
    // LMDB writes a compacted copy into a pipe, so no second copy is needed on disk
    let (r, w) = std::io::pipe().map_err(e)?;
    let mut w = File::from(std::os::fd::OwnedFd::from(w));
    std::thread::scope(|s| {
        let copy = s.spawn(move || app.store.env.copy_to_file(&mut w, heed::CompactionOption::Enabled).map_err(|e| format!("the database could not be read: {e}")));
        let mut r = Counted(r, 0, &mut seen);
        let done = o.file("data.mdb", &mut r).map_err(e);
        // LMDB must not be left writing into a pipe nobody reads
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        copy.join().map_err(|_| "the copy failed".to_string())??;
        done
    })?;
    o.put(&[0]).map_err(e)?;
    let hash = o.1.finalize();
    o.0.write_all(&hash).map_err(e)?;
    o.0.finish().and_then(Seal::finish).map_err(e)
}
struct Counted<'a, R, F>(R, u64, &'a mut F);
impl<R: Read, F: FnMut(u64)> Read for Counted<'_, R, F> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(b)?;
        self.1 += n as u64;
        (self.2)(self.1);
        Ok(n)
    }
}
/// Makes a file nobody else on this machine can read; removed again if writing fails.
pub fn write_file(app: &App, path: &Path, pass: Option<&str>, seen: impl FnMut(u64)) -> Result<u64, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let e = |e: std::io::Error| format!("{}: {e}", path.display());
    let f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).map_err(e)?;
    let r = write(app, BufWriter::with_capacity(256 << 10, f), pass, seen).and_then(|w| {
        let f = w.into_inner().map_err(|x| e(x.into_error()))?;
        f.sync_all().map_err(e)?;
        f.metadata().map(|m| m.len()).map_err(e)
    });
    if r.is_err() {
        let _ = std::fs::remove_file(path);
    }
    r
}

// ------------------------------------------------------------------ restoring

/// The address the restored relay goes by.
#[derive(Clone, Debug, PartialEq)]
pub enum Address {
    /// as in the backup; its domain is moved here
    Keep,
    /// as this server is configured
    Here,
}

struct In<R: Read>(R, Sha256);
impl<R: Read> In<R> {
    fn take<const N: usize>(&mut self) -> std::io::Result<[u8; N]> {
        let mut b = [0; N];
        self.0.read_exact(&mut b)?;
        self.1.update(b);
        Ok(b)
    }
}
fn folder(cfg: &Config) -> PathBuf {
    cfg.data_dir.join("restore")
}
/// Forgets a restore that wasn't completed.
pub fn clean(cfg: &Config) {
    if !folder(cfg).join("ready").exists() {
        let _ = std::fs::remove_dir_all(folder(cfg));
    }
}

/// Unpacks and checks a backup next to the live data. The next start puts it in place. Returns what the owner should
/// know, as text.
pub fn stage(cfg: &Config, from: impl Read, pass: Option<&str>, address: Address) -> Result<(Header, Vec<String>), String> {
    let dir = folder(cfg);
    let _ = std::fs::remove_dir_all(&dir);
    let r = unpack(cfg, &dir, from, pass, address);
    if r.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    r
}
fn unpack(cfg: &Config, dir: &Path, from: impl Read, pass: Option<&str>, address: Address) -> Result<(Header, Vec<String>), String> {
    let bad = |e: std::io::Error| match e.kind() {
        ErrorKind::UnexpectedEof => "the backup is incomplete".to_string(),
        ErrorKind::InvalidInput => "the backup is damaged".to_string(),
        _ => e.to_string(),
    };
    let disk = |e: std::io::Error| format!("the data could not be unpacked: {e}");
    let mut from = BufReader::with_capacity(256 << 10, from);
    let mut magic = vec![0; MAGIC.len()];
    from.read_exact(&mut magic).map_err(|_| "this isn't a beamhop backup")?;
    if magic != MAGIC.as_bytes() {
        return Err(if magic.starts_with(b"beamhop backup ") { "this backup was made by a newer version; update beamhop first" } else { "this isn't a beamhop backup" }.into());
    }
    let mut head = Vec::new();
    std::io::BufRead::read_until(&mut from.by_ref().take(64 << 10), b'\n', &mut head).map_err(bad)?;
    let h: Header = serde_json::from_slice(&head).map_err(|_| "the backup's header is damaged")?;
    let key = match (&h.salt, pass.filter(|p| !p.is_empty())) {
        (Some(s), Some(p)) => Some(key(p, s)?),
        (Some(_), None) => return Err("this backup needs its passphrase".into()),
        (None, _) => None,
    };
    let un = Unseal { from, key, aad: head, buf: vec![], at: 0, n: 0, last: false };
    let mut i = In(GzDecoder::new(un), Sha256::new());

    std::fs::create_dir_all(dir.join("db")).and_then(|_| std::fs::create_dir_all(dir.join("plugins"))).map_err(disk)?;
    private(dir);
    let mut carry = None;
    let mut b = vec![0; PIECE];
    while i.take::<1>().map_err(bad)? == [1] {
        let n = u16::from_le_bytes(i.take().map_err(bad)?) as usize;
        let mut name = vec![0; n];
        i.0.read_exact(&mut name).map_err(bad)?;
        i.1.update(&name);
        let name = String::from_utf8(name).map_err(|_| "the backup is damaged")?;
        let path = match name.as_str() {
            "carry.json" => dir.join("carry.json"),
            "data.mdb" => dir.join("db/data.mdb"),
            "geoip.mmdb" => dir.join("geoip.mmdb"),
            n => match n.strip_prefix("plugins/").filter(|p| p.ends_with(".wasm") && !p.starts_with('.') && !p.contains(['/', '\0'])) {
                Some(p) => dir.join("plugins").join(p),
                None => return Err(format!("the backup holds something unknown: {n:?}")),
            },
        };
        let mut f = File::create(&path).map_err(disk)?;
        loop {
            let n = u32::from_le_bytes(i.take().map_err(bad)?) as usize;
            if n == 0 {
                break;
            }
            let b = b.get_mut(..n).ok_or("the backup is damaged")?;
            i.0.read_exact(b).map_err(bad)?;
            i.1.update(&*b);
            f.write_all(b).map_err(disk)?;
        }
        f.sync_all().map_err(disk)?;
        if name == "carry.json" {
            carry = Some(path);
        }
    }
    let mut want = [0; 32];
    i.0.read_exact(&mut want).map_err(bad)?;
    if i.1.finalize()[..] != want {
        return Err("the backup is damaged".into());
    }
    let p = carry.ok_or("the backup is damaged")?;
    let c: Carry = serde_json::from_slice(&std::fs::read(&p).map_err(disk)?).map_err(|_| "the backup is damaged")?;
    std::fs::remove_file(&p).map_err(disk)?;
    let notes = settle(cfg, dir, &h, c, address)?;
    if !dir.join("geoip.mmdb").exists() {
        File::create(dir.join("geoip.mmdb.none")).map_err(disk)?;
    }
    let f = File::create(dir.join("ready")).map_err(disk)?;
    f.sync_all().and_then(|_| File::open(dir)?.sync_all()).map_err(disk)?;
    Ok((h, notes))
}
fn private(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

/// Fits the unpacked database to this server.
fn settle(cfg: &Config, dir: &Path, h: &Header, c: Carry, address: Address) -> Result<Vec<String>, String> {
    let mut notes = vec![];
    let store = std::sync::Arc::new(Store::open(&dir.join("db"), cfg.db_max_gib.clamp(1, 1 << 16) << 30).map_err(|e| format!("the database in the backup can't be used: {e}"))?);
    let was = c.storage.unwrap_or_default();
    let s3 = |s: &Option<Storage>| s.clone().filter(|s| matches!(s, Storage::S3(_)));
    // folders belong to the old server; buckets can be used from here just as well
    let st = StorageState { main: s3(&was.main), old: s3(&was.old), moving: false };
    let here = match st.main.clone().unwrap_or_else(|| Storage::configured(cfg)) {
        Storage::Disk { path } => std::path::absolute(&path).unwrap_or(path).display().to_string(),
        Storage::S3(s) => format!("the bucket {}", s.bucket),
    };
    if h.files > 0 {
        notes.push(match &st.main {
            Some(_) if s3(&was.old).is_some() || was.old.is_none() => format!("Uploaded files stay in {here} and keep working."),
            Some(_) => format!("Uploaded files in {here} keep working, but some were still in a folder on the old server; copy that one over and move them there."),
            None => format!("{} in the backup. Copy everything in {} on the old server to {here} on this one; until then uploads can't be opened.", if h.files == 1 { "1 uploaded file isn't".into() } else { format!("{} uploaded files aren't", h.files) }, h.place),
        });
    }
    let mut over = Overrides::load(&store);
    over.beneath(&c.config);
    let mine = cfg.url();
    match (&address, &c.url) {
        (Address::Keep, Some(u)) if *u != mine => {
            over.set("publicUrl", Some(u.as_str().into()));
            notes.push(format!("The relay goes by {u}. Point that name to this server, and stop the old one."));
        }
        _ => {
            over.set("publicUrl", None);
            if c.url.as_ref().is_some_and(|u| *u != mine) {
                notes.push(format!("The relay now goes by {mine}. Passkeys and agents' sign-ins belong to the old address and have to be set up again; people have to add the new address to their apps."));
            }
        }
    }
    if let Err(e) = over.apply(cfg) {
        return Err(format!("the settings in the backup can't be used: {e}"));
    }
    if let Some(k) = cfg.relay_secret_key.as_ref().and_then(|k| crate::util::parse_key(k, "nsec")) {
        if hex(&k) != c.secret {
            notes.push("This server's configuration sets another relay key (relaySecretKey), which wins over the one in the backup. Remove it there, or groups stop working.".into());
        }
    }
    let owners: Vec<Key32> = c.owners.iter().filter_map(|o| unhex(o)).collect();
    if owners.iter().any(|o| !cfg.owner_keys().unwrap_or_default().contains(o)) {
        notes.push("The owners of the old server are owners here too.".into());
    }
    let users = crate::users::Users::load(&store, vec![]);
    let owners: Vec<_> = owners.into_iter().map(|o| (o, users.edit(&o, |u| u.role = Some(crate::users::Role::Owner)))).collect();
    let sessions: Vec<String> = store.kv_list::<Value>("session").into_iter().map(|s| s.0).collect();
    let pushes: Vec<String> = store.kv_list::<Value>("push").into_iter().map(|s| s.0).collect();
    if crate::database::state(&store).active {
        notes.push("The old server kept its events in a Postgres database. They are in the backup, and in the built-in database here; move them on the Storage page if you like.".into());
    }
    let (w, thread) = Writer::start(store.clone(), false);
    let r = w.run_blocking(move |w| {
        w.kv_put("server", "secret", &c.secret)?;
        w.kv_put("server", "config", &over)?;
        if st.main.is_some() || st.old.is_some() { w.kv_put("server", "storage", &st)? } else { w.kv_del("server", "storage").map(|_| ())? }
        owners.iter().try_for_each(|(k, u)| crate::users::persist(w, k, u))?;
        crate::database::forget(w)?;
        // everyone signs in again
        sessions.iter().try_for_each(|s| w.kv_del("session", s).map(|_| ()))?;
        pushes.iter().try_for_each(|s| w.kv_del("push", s).map(|_| ()))
    });
    w.stop();
    let _ = thread.join();
    r?;
    Ok(notes)
}

/// Puts restored data in place, if there is any. Repeating this after an interruption at any point is fine.
pub fn finish(cfg: &Config) -> Result<bool, String> {
    let dir = folder(cfg);
    if !dir.join("ready").exists() {
        return Ok(false);
    }
    let e = |e: std::io::Error| format!("the restored data could not be put in place: {e}");
    let before = cfg.data_dir.join("before-restore");
    if !dir.join("began").exists() {
        let _ = std::fs::remove_dir_all(&before);
        std::fs::create_dir_all(&before).map_err(e)?;
        private(&before);
        File::create(dir.join("began")).and_then(|f| f.sync_all()).map_err(e)?;
    }
    for n in ["db", "plugins", "geoip.mmdb"] {
        let (new, live, old) = (dir.join(n), cfg.data_dir.join(n), before.join(n));
        let done = dir.join(format!("{n}.done"));
        // moved already, unless the backup never had one
        if done.exists() || (!new.exists() && !dir.join(format!("{n}.none")).exists()) {
            continue;
        }
        if live.exists() && !old.exists() {
            std::fs::rename(&live, &old).map_err(e)?;
        }
        if new.exists() && !live.exists() {
            std::fs::rename(&new, &live).map_err(e)?;
        }
        File::create(done).and_then(|f| f.sync_all()).map_err(e)?;
    }
    File::open(&cfg.data_dir).and_then(|d| d.sync_all()).map_err(e)?;
    std::fs::remove_dir_all(&dir).map_err(e)?;
    Ok(true)
}

/// Held by the running server, so a restore on the command line can't pull the data from under it.
pub fn lock(cfg: &Config) -> Result<File, String> {
    std::fs::create_dir_all(&cfg.data_dir).map_err(|e| format!("{}: {e}", cfg.data_dir.display()))?;
    let f = File::create(cfg.data_dir.join("lock")).map_err(|e| format!("{}: {e}", cfg.data_dir.join("lock").display()))?;
    match f.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => Err(format!("a beamhop server is already using {}", cfg.data_dir.display())),
        // some network file systems can't lock
        _ => Ok(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sealed(data: &[u8], pass: Option<&str>) -> Vec<u8> {
        let k = pass.map(|p| key(p, &"ab".repeat(16)).unwrap());
        let mut s = Seal { to: vec![], key: k, aad: b"h".to_vec(), buf: vec![], n: 0 };
        s.write_all(data).unwrap();
        s.finish().unwrap()
    }
    fn open(b: &[u8], pass: Option<&str>, aad: &[u8]) -> std::io::Result<Vec<u8>> {
        let k = pass.map(|p| key(p, &"ab".repeat(16)).unwrap());
        let mut v = vec![];
        Unseal { from: b, key: k, aad: aad.to_vec(), buf: vec![], at: 0, n: 0, last: false }.read_to_end(&mut v).map(|_| v)
    }
    #[test]
    fn sealing() {
        for n in [0, 1, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE] {
            let d: Vec<u8> = (0..n).map(|i| i as u8).collect();
            assert_eq!(open(&sealed(&d, None), None, b"h").unwrap(), d);
            let s = sealed(&d, Some("p"));
            assert_eq!(open(&s, Some("p"), b"h").unwrap(), d);
            assert!(open(&s, Some("q"), b"h").is_err() && open(&s, Some("p"), b"x").is_err() && open(&s[..s.len() - 1], Some("p"), b"h").is_err());
        }
        // whole pieces left out or swapped
        let s = sealed(&vec![7; 3 * PIECE], Some("p"));
        let one = PIECE + 20;
        assert!(open(&s[..2 * one], Some("p"), b"h").is_err() && open(&s[one..], Some("p"), b"h").is_err());
        assert!(open(&[&s[..one], &s[2 * one..]].concat(), Some("p"), b"h").is_err());
    }
}
