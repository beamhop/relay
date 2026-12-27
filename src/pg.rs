//! Events in a PostgreSQL database, or one that speaks its language. Plain SQL, no extensions, no prepared statements
//! and no session state, so poolers and compatible databases work too.
//!
//! Events keep the numbers and records they have in the built-in database (see `store`), and rows are found by the same
//! 8-byte keys, so both hold exactly the same thing. One relay writes at a time: it holds a lease in the `meta` row,
//! and every transaction only goes through while the lease is its own.
use crate::event::{Event, K16, is_addressable, is_replaceable, k16};
use crate::filter::Filter;
use crate::store::{Res, address_key};
use crate::util::{Key32, hex, random};
use hashbrown::{HashMap, HashSet};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{Client, Row, config::SslMode};

const VERSION: i32 = 1;
/// Connections at most; small hosted databases allow few.
const CONNS: usize = 10;
/// A lease nobody renewed for this long is free.
const STALE: &str = "interval '45 seconds'";
const READ: Duration = Duration::from_secs(10);
const WRITE: Duration = Duration::from_secs(30);
const TAKEN: &str = "another relay is using this database";
const LONG: Duration = Duration::from_secs(12 * 3600);

/// Where the database is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    /// with the password
    pub url: String,
    pub schema: String,
}
impl Target {
    fn parts(&self) -> Option<(&str, &str, Option<&str>, &str)> {
        let (scheme, rest) = self.url.split_once("://")?;
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        // a password may contain an @ that should have been escaped
        let at = rest[..end].rfind('@').or_else(|| rest.split('?').next().and_then(|r| r.rfind('@')))?;
        let (user, pass) = match rest[..at].split_once(':') {
            Some((u, p)) => (u, Some(p)),
            None => (&rest[..at], None),
        };
        Some((scheme, user, pass, &rest[at + 1..]))
    }
    /// The address without the password, for the panel and the log.
    pub fn shown(&self) -> String {
        self.parts().map_or_else(|| self.url.clone(), |(s, u, _, r)| format!("{s}://{u}@{r}"))
    }
    pub fn has_password(&self) -> bool {
        self.parts().is_some_and(|p| p.2.is_some_and(|p| !p.is_empty()))
    }
    /// Takes the password from `was` when this is the same account without one.
    pub fn complete(self, was: Option<&Target>) -> Target {
        let same = |w: &&Target| !self.has_password() && w.has_password() && host(&w.shown()) == host(&self.shown());
        match was.filter(same).and_then(|w| w.parts().and_then(|p| p.2)).zip(self.parts()) {
            Some((pass, (s, u, _, r))) => Target { url: format!("{s}://{u}:{pass}@{r}"), schema: self.schema.clone() },
            None => self,
        }
    }
    /// The configuration, and whether the server's certificate must be valid.
    fn config(&self) -> Result<(tokio_postgres::Config, bool), String> {
        if !self.url.starts_with("postgres://") && !self.url.starts_with("postgresql://") {
            return Err("the address must start with postgres://".into());
        }
        let s = self.schema.as_bytes();
        if s.is_empty() || s.len() > 60 || s[0].is_ascii_digit() || !s.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_') || self.schema.starts_with("pg_") {
            return Err("the schema is a name of a-z, 0-9 and _".into());
        }
        let (base, query) = self.url.split_once('?').unwrap_or((&self.url, ""));
        let (mut keep, mut strict) = (vec![], false);
        for p in query.split('&').filter(|p| !p.is_empty()) {
            match p.split_once('=').unwrap_or((p, "")) {
                ("sslmode", "verify-full" | "verify-ca") => {
                    strict = true;
                    keep.push("sslmode=require");
                }
                ("sslmode", "allow") => keep.push("sslmode=prefer"),
                ("password", _) => return Err("put the password before the @ of the address".into()),
                // meant for other programs
                ("pgbouncer" | "connection_limit" | "pool_timeout" | "supa" | "uselibpqcompat", _) => {}
                ("sslrootcert", "system") => strict = true,
                _ => keep.push(p),
            }
        }
        let url = if keep.is_empty() { base.to_string() } else { format!("{base}?{}", keep.join("&")) };
        let mut c: tokio_postgres::Config = url.parse().map_err(|e: tokio_postgres::Error| format!("the address can't be used: {}", why(&e)))?;
        if c.get_hosts().is_empty() || c.get_user().is_none() || c.get_dbname().is_none() {
            return Err("the address needs a user, host and database: postgres://user:password@host/database".into());
        }
        if c.get_application_name().is_none() {
            c.application_name("beamhop");
        }
        if c.get_connect_timeout().is_none() {
            c.connect_timeout(Duration::from_secs(5));
        }
        c.keepalives_idle(Duration::from_secs(30)).tcp_user_timeout(Duration::from_secs(20));
        Ok((c, strict))
    }
}
fn host(shown: &str) -> &str {
    let s = shown.split_once("://").map_or(shown, |s| s.1);
    &s[..s.find(['/', '?']).unwrap_or(s.len())]
}

fn why(e: &tokio_postgres::Error) -> String {
    if let Some(d) = e.as_db_error() {
        return d.message().to_string();
    }
    let mut s = e.to_string();
    let mut at = std::error::Error::source(e);
    while let Some(x) = at {
        let t = x.to_string();
        if !s.contains(&t) {
            s = format!("{s}: {t}");
        }
        at = x.source();
    }
    s
}

/// What went wrong, and whether trying again can help.
#[derive(Debug, Clone)]
pub struct Fail {
    pub why: String,
    kind: Kind,
}
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// no connection
    Down,
    /// the connection ended, or the server asks to try again
    Again,
    /// took too long
    Slow,
    Other,
}
impl Fail {
    pub fn new(why: impl Into<String>) -> Fail {
        Fail { why: why.into(), kind: Kind::Other }
    }
    pub fn slow(&self) -> bool {
        self.kind == Kind::Slow
    }
}
impl From<tokio_postgres::Error> for Fail {
    fn from(e: tokio_postgres::Error) -> Fail {
        let again = match e.code() {
            Some(c) => [SqlState::T_R_SERIALIZATION_FAILURE, SqlState::T_R_DEADLOCK_DETECTED, SqlState::ADMIN_SHUTDOWN, SqlState::CRASH_SHUTDOWN, SqlState::CANNOT_CONNECT_NOW, SqlState::READ_ONLY_SQL_TRANSACTION].contains(c),
            None => true,
        };
        Fail { why: why(&e), kind: if again { Kind::Again } else { Kind::Other } }
    }
}
impl From<Fail> for heed::Error {
    fn from(f: Fail) -> heed::Error {
        let k = if f.kind == Kind::Down { std::io::ErrorKind::NotConnected } else { std::io::ErrorKind::Other };
        heed::Error::Io(std::io::Error::new(k, format!("Postgres: {}", f.why)))
    }
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}
type Pr<T> = Result<T, Fail>;

/// Connections live on a thread of their own; whoever asks waits for the answer.
fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("postgres").enable_all().build().expect("postgres thread"))
}
fn wait<T>(f: impl Future<Output = T>) -> T {
    if tokio::runtime::Handle::try_current().is_ok() { tokio::task::block_in_place(|| rt().block_on(f)) } else { rt().block_on(f) }
}

// ------------------------------------------------------------------ connecting

mod tls {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use tokio_rustls::rustls::client::WebPkiServerVerifier;
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use tokio_rustls::rustls::{ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme, crypto::ring};

    pub const NONE: u8 = 0;
    pub const UNVERIFIED: u8 = 1;
    pub const VERIFIED: u8 = 2;

    /// `sslmode=require` means encrypted, whoever signed the certificate, as it does for every Postgres client. What
    /// the check found is kept, so the panel can tell.
    #[derive(Debug)]
    struct Check {
        real: Arc<WebPkiServerVerifier>,
        strict: bool,
        seen: Arc<AtomicU8>,
    }
    impl ServerCertVerifier for Check {
        fn verify_server_cert(&self, cert: &CertificateDer<'_>, more: &[CertificateDer<'_>], name: &ServerName<'_>, ocsp: &[u8], now: UnixTime) -> Result<ServerCertVerified, Error> {
            match self.real.verify_server_cert(cert, more, name, ocsp, now) {
                Ok(v) => {
                    self.seen.store(VERIFIED, Relaxed);
                    Ok(v)
                }
                Err(e) if self.strict => Err(e),
                Err(_) => {
                    self.seen.store(UNVERIFIED, Relaxed);
                    Ok(ServerCertVerified::assertion())
                }
            }
        }
        fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            self.real.verify_tls12_signature(m, c, d)
        }
        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            self.real.verify_tls13_signature(m, c, d)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.real.supported_verify_schemes()
        }
    }
    pub fn connector(strict: bool, seen: Arc<AtomicU8>) -> tokio_postgres_rustls::MakeRustlsConnect {
        // see `fetch`
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let real = WebPkiServerVerifier::builder_with_provider(roots.into(), provider.clone()).build().expect("root certificates");
        let c = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().expect("TLS versions")
            .dangerous().with_custom_certificate_verifier(Arc::new(Check { real, strict, seen })).with_no_client_auth();
        tokio_postgres_rustls::MakeRustlsConnect::new(c)
    }
}

struct Down {
    until: Instant,
    why: String,
    times: u32,
}
#[derive(Default)]
struct Lease {
    held: bool,
    /// another process took it, so it isn't just an earlier run of this relay
    lost: bool,
    batch: u64,
}

pub struct Pg {
    pub target: Target,
    cfg: tokio_postgres::Config,
    tls: tokio_postgres_rustls::MakeRustlsConnect,
    seen_tls: Arc<AtomicU8>,
    /// the schema, quoted, with a dot
    s: String,
    /// this database's events come from the same history as the local ones
    lineage: String,
    seed: u64,
    /// this installation, and this process
    holder: String,
    owner: String,
    idle: Mutex<Vec<Client>>,
    slots: tokio::sync::Semaphore,
    down: Mutex<Option<Down>>,
    attached: AtomicBool,
    next: AtomicU64,
    count: AtomicU64,
    bytes: AtomicU64,
    lease: Mutex<Lease>,
    recent: Mutex<[HashSet<K16>; 2]>,
}

/// The `meta` row.
pub struct Meta {
    pub lineage: String,
    pub seed: u64,
    pub next: u64,
    pub count: u64,
    pub batch: u64,
    pub relay: String,
    /// a relay other than this one is using the database now
    pub busy: bool,
    owner: Option<String>,
}
pub struct Tested {
    pub ms: u64,
    pub server: String,
    pub tls: &'static str,
    pub meta: Option<Meta>,
}

/// Statement arguments with their types, so nothing has to be prepared first.
#[derive(Default)]
struct Args(Vec<(Box<dyn ToSql + Sync>, Type)>);
impl Args {
    fn add(&mut self, v: impl ToSql + Sync + 'static, t: Type) -> String {
        self.0.push((Box::new(v), t));
        format!("${}", self.0.len())
    }
    fn list(&self) -> Vec<(&(dyn ToSql + Sync), Type)> {
        self.0.iter().map(|(v, t)| (&**v, t.clone())).collect()
    }
}
async fn rows(c: &Client, sql: &str, a: &Args) -> Pr<Vec<Row>> {
    Ok(c.query_typed(sql, &a.list()).await?)
}
async fn exec(c: &Client, sql: &str, a: &Args) -> Pr<u64> {
    Ok(c.execute_typed(sql, &a.list()).await?)
}

/// The first 8 bytes, as a number that sorts anyhow: it's only compared for equality.
fn k8(b: &[u8]) -> i64 {
    i64::from_be_bytes(b[..8].try_into().unwrap())
}
pub fn event_address(e: &Event) -> Option<[u8; 16]> {
    let v = e.view();
    let k = v.kind();
    (is_replaceable(k) || is_addressable(k)).then(|| {
        let d = if is_addressable(k) { v.parse().map(|p| p.d().to_owned()).unwrap_or_default() } else { String::new() };
        address_key(k, v.pubkey(), &d)
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Block {
    pub no: u64,
    pub count: u64,
    pub sum: u128,
    pub mix: u128,
}
/// Bits of an event number that stay within one block.
pub const BLOCK: u32 = 16;
impl Block {
    pub fn add(&mut self, evid: u64) {
        self.count += 1;
        self.sum += evid as u128;
        self.mix += (evid % 8191 * (evid % 8191)) as u128;
    }
}

impl Pg {
    pub fn new(target: Target, lineage: String, seed: u64, holder: String) -> Result<Pg, String> {
        let (cfg, strict) = target.config()?;
        let seen: Arc<AtomicU8> = Default::default();
        Ok(Pg {
            s: format!("\"{}\".", target.schema), cfg, tls: tls::connector(strict, seen.clone()), seen_tls: seen, lineage, seed, holder, owner: hex(&random::<16>()), target,
            idle: Default::default(), slots: tokio::sync::Semaphore::new(CONNS), down: Default::default(), attached: false.into(), next: 1.into(), count: 0.into(), bytes: 0.into(),
            lease: Default::default(), recent: Default::default(),
        })
    }
    pub fn len(&self) -> u64 {
        self.count.load(Relaxed)
    }
    pub fn size_bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }
    pub fn next(&self) -> u64 {
        self.next.load(Relaxed)
    }
    /// Why it can't be used at the moment.
    pub fn trouble(&self) -> Option<String> {
        self.down.lock().as_ref().map(|d| d.why.clone()).or_else(|| self.lease.lock().lost.then(|| TAKEN.to_string()))
    }
    pub fn tls(&self) -> &'static str {
        match self.seen_tls.load(Relaxed) {
            tls::VERIFIED => "verified",
            tls::UNVERIFIED => "unverified",
            _ => "none",
        }
    }
    fn mark(&self, why: Option<&str>) {
        let mut d = self.down.lock();
        match why {
            None => *d = None,
            Some(w) => {
                let times = d.as_ref().map_or(0, |d| d.times) + 1;
                self.attached.store(false, Relaxed);
                self.idle.lock().clear();
                *d = Some(Down { until: Instant::now() + Duration::from_secs((1 << times.min(4)).min(15)), why: w.into(), times });
            }
        }
    }

    async fn connect(&self) -> Pr<Client> {
        if self.cfg.get_ssl_mode() == SslMode::Disable {
            self.seen_tls.store(tls::NONE, Relaxed);
        }
        let r = tokio::time::timeout(Duration::from_secs(12), self.cfg.connect(self.tls.clone())).await;
        match r {
            Ok(Ok((c, driver))) => {
                rt().spawn(async move {
                    let _ = driver.await;
                });
                self.mark(None);
                Ok(c)
            }
            r => {
                let (why, full) = match r {
                    Ok(Err(e)) => (why(&e), e.code() == Some(&SqlState::TOO_MANY_CONNECTIONS)),
                    _ => ("no answer in time".into(), false),
                };
                // others may still be connected
                if !full {
                    self.mark(Some(&why));
                }
                Err(Fail { why, kind: Kind::Down })
            }
        }
    }
    /// Runs `f` on a connection. A connection that ended while it was idle is replaced quietly.
    async fn on<T>(&self, limit: Duration, f: impl AsyncFn(&Client) -> Pr<T>) -> Pr<T> {
        if let Some(d) = self.down.lock().as_ref().filter(|d| d.until > Instant::now()) {
            return Err(Fail { why: d.why.clone(), kind: Kind::Down });
        }
        let end = tokio::time::Instant::now() + limit;
        let slow = || Fail { why: "took too long".into(), kind: Kind::Slow };
        let _slot = tokio::time::timeout_at(end, self.slots.acquire()).await.map_err(|_| slow())?.expect("never closed");
        loop {
            let (c, used) = loop {
                let c = self.idle.lock().pop();
                match c {
                    Some(c) if c.is_closed() => continue,
                    Some(c) => break (c, true),
                    None => break (self.connect().await?, false),
                }
            };
            match tokio::time::timeout_at(end, f(&c)).await {
                Err(_) => {
                    let (t, tls) = (c.cancel_token(), self.tls.clone());
                    rt().spawn(async move {
                        let _ = tokio::time::timeout(Duration::from_secs(5), t.cancel_query(tls)).await;
                        drop(c);
                    });
                    return Err(slow());
                }
                Ok(Ok(v)) => {
                    self.idle.lock().push(c);
                    if self.down.lock().is_some() {
                        self.mark(None);
                    }
                    return Ok(v);
                }
                Ok(Err(_)) if used && c.is_closed() => continue,
                Ok(Err(e)) => {
                    // a transaction may be open, or the server may be going away
                    drop(c);
                    return Err(e);
                }
            }
        }
    }
    /// Reads and checks the `meta` row before the first use, and after every interruption.
    async fn attach(&self) -> Pr<()> {
        if self.attached.load(Relaxed) {
            return Ok(());
        }
        let m = self.on(READ, async |c| self.read_meta(c).await).await?;
        let Some(m) = m.filter(|m| m.lineage == self.lineage && m.seed == self.seed) else {
            return Err(Fail::new("the database no longer holds this relay's events"));
        };
        self.next.fetch_max(m.next, Relaxed);
        self.count.store(m.count, Relaxed);
        self.lease.lock().held = false;
        self.attached.store(true, Relaxed);
        Ok(())
    }
    async fn read_meta(&self, c: &Client) -> Pr<Option<Meta>> {
        let mut a = Args::default();
        let p = a.add(format!("{}meta", self.s), Type::TEXT);
        if !rows(c, &format!("SELECT to_regclass({p}) IS NOT NULL"), &a).await?[0].get::<_, bool>(0) {
            return Ok(None);
        }
        let mut a = Args::default();
        let h = a.add(self.holder.clone(), Type::TEXT);
        let q = format!("SELECT version, lineage, seed, next, count, batch, relay, owner, owner IS NOT NULL AND holder <> {h} AND beat > now() - {STALE} FROM {}meta", self.s);
        let r = rows(c, &q, &a).await?;
        let Some(r) = r.first() else { return Ok(None) };
        if r.get::<_, i32>(0) != VERSION {
            return Err(Fail::new("the tables were made by another version of beamhop"));
        }
        let n = |i: usize| r.get::<_, i64>(i) as u64;
        Ok(Some(Meta { lineage: r.get(1), seed: n(2), next: n(3), count: n(4), batch: n(5), relay: r.get(6), owner: r.get(7), busy: r.get(8) }))
    }
    pub fn meta(&self) -> Pr<Option<Meta>> {
        wait(self.on(READ, async |c| self.read_meta(c).await))
    }

    /// Connects, writes a row, reads it back and leaves nothing behind.
    pub fn test(&self) -> Pr<Tested> {
        wait(self.on(Duration::from_secs(20), async |c| {
            let r = c.query_typed("SELECT version()", &[]).await?;
            let server = r[0].get::<_, String>(0).split(" on ").next().unwrap_or("").chars().take(80).collect();
            let meta = self.read_meta(c).await?;
            c.batch_execute("BEGIN").await?;
            self.make_schema(c).await?;
            let t = format!("{}test_{}", self.s, hex(&random::<4>()));
            c.batch_execute(&format!("CREATE TABLE {t} (a int8 PRIMARY KEY, b bytea)")).await?;
            let mut a = Args::default();
            a.add(vec![1i64], Type::INT8_ARRAY);
            a.add(vec![vec![0u8, 255]], Type::BYTEA_ARRAY);
            exec(c, &format!("INSERT INTO {t} SELECT * FROM unnest($1::int8[], $2::bytea[])"), &a).await?;
            let r = c.query_typed(&format!("SELECT b FROM {t}"), &[]).await?;
            if r.len() != 1 || r[0].get::<_, Vec<u8>>(0) != [0, 255] {
                return Err(Fail::new("what was written didn't come back"));
            }
            c.batch_execute("ROLLBACK").await?;
            let t0 = Instant::now();
            c.query_typed("SELECT 1", &[]).await?;
            Ok(Tested { ms: t0.elapsed().as_millis() as u64, server, tls: self.tls(), meta })
        }))
    }
    async fn make_schema(&self, c: &Client) -> Pr<()> {
        // IF NOT EXISTS alone would still ask for the right to create one
        let r = c.query_typed("SELECT 1 FROM pg_namespace WHERE nspname = $1", &[(&self.target.schema, Type::TEXT)]).await?;
        if r.is_empty() {
            c.batch_execute(&format!("CREATE SCHEMA \"{}\"", self.target.schema)).await?;
        }
        Ok(())
    }

    /// Makes the tables, empty ones if they hold another relay's events (`erase`), and takes the lease.
    pub fn prepare(&self, relay: &str, erase: bool) -> Pr<()> {
        wait(async {
            self.on(WRITE, async |c| {
                let m = self.read_meta(c).await?;
                if m.as_ref().is_some_and(|m| m.busy) {
                    return Err(Fail::new("another relay is using this database"));
                }
                let ours = m.as_ref().is_some_and(|m| m.lineage == self.lineage && m.seed == self.seed);
                if ours {
                    return Ok(());
                }
                if m.is_some() && !erase {
                    return Err(Fail::new("the database holds another relay's events"));
                }
                let s = &self.s;
                c.batch_execute("BEGIN").await?;
                self.make_schema(c).await?;
                c.batch_execute(&format!(
                    "DROP TABLE IF EXISTS {s}meta, {s}event, {s}tag, {s}tomb;
                     CREATE TABLE {s}meta (one int4 PRIMARY KEY, version int4 NOT NULL, lineage text NOT NULL, seed int8 NOT NULL, relay text NOT NULL,
                         next int8 NOT NULL, count int8 NOT NULL, batch int8 NOT NULL, owner text, holder text, beat timestamptz NOT NULL);
                     CREATE TABLE {s}event (evid int8 PRIMARY KEY, id8 int8 NOT NULL, author int8 NOT NULL, kind int4 NOT NULL, created_at int8 NOT NULL,
                         expires int8, addr bytea, rec bytea NOT NULL);
                     CREATE TABLE {s}tag (letter int2 NOT NULL, key int8 NOT NULL, created_at int8 NOT NULL, evid int8 NOT NULL, kind int4 NOT NULL,
                         PRIMARY KEY (letter, key, created_at, evid));
                     CREATE TABLE {s}tomb (k bytea PRIMARY KEY, until int8)"
                ))
                .await?;
                let mut a = Args::default();
                a.add(VERSION, Type::INT4);
                a.add(self.lineage.clone(), Type::TEXT);
                a.add(self.seed as i64, Type::INT8);
                a.add(relay.to_string(), Type::TEXT);
                exec(c, &format!("INSERT INTO {s}meta VALUES (1, $1, $2, $3, $4, 1, 0, 0, NULL, NULL, now())"), &a).await?;
                c.batch_execute("COMMIT").await?;
                Ok(())
            })
            .await?;
            self.attach().await?;
            self.hold().await
        })
    }
    /// The indexes queries need. Made after the first copy, which is much faster than keeping them up to date meanwhile.
    pub fn index(&self) -> Pr<()> {
        let s = &self.s;
        wait(self.on(LONG, async |c| {
            for (name, on) in [
                ("event_id", "event (id8)"), ("event_time", "event (created_at, evid, author, kind)"), ("event_author", "event (author, created_at, evid)"),
                ("event_author_kind", "event (author, kind, created_at, evid)"), ("event_kind", "event (kind, created_at, evid)"),
                ("event_addr", "event (addr) WHERE addr IS NOT NULL"), ("event_expires", "event (expires) WHERE expires IS NOT NULL"),
            ] {
                // hosted databases often stop statements after a minute or two
                c.batch_execute(&format!("BEGIN; SET LOCAL statement_timeout = 0; CREATE INDEX IF NOT EXISTS {name} ON {s}{on}; COMMIT")).await?;
            }
            // only helps the planner
            let _ = c.batch_execute(&format!("ANALYZE {s}event")).await;
            let _ = c.batch_execute(&format!("ANALYZE {s}tag")).await;
            Ok(())
        }))
    }

    // -------------------------------------------------------------- the lease

    /// Takes the lease unless it's held already.
    async fn hold(&self) -> Pr<()> {
        let lost = {
            let l = self.lease.lock();
            if l.held {
                return Ok(());
            }
            l.lost
        };
        let mut a = Args::default();
        let (o, h) = (a.add(self.owner.clone(), Type::TEXT), a.add(self.holder.clone(), Type::TEXT));
        // an earlier run of this relay that didn't end properly doesn't have to be waited for
        let mine = if lost { String::new() } else { format!(" OR holder = {h}") };
        let q = format!("UPDATE {}meta SET owner = {o}, holder = {h}, beat = now() WHERE owner IS NULL OR owner = {o} OR beat < now() - {STALE}{mine} RETURNING next, count, batch", self.s);
        let r = self.on(READ, async |c| rows(c, &q, &a).await).await?;
        let Some(r) = r.first() else {
            self.lease.lock().lost = true;
            return Err(Fail::new(TAKEN));
        };
        self.next.fetch_max(r.get::<_, i64>(0) as u64, Relaxed);
        self.count.store(r.get::<_, i64>(1) as u64, Relaxed);
        *self.lease.lock() = Lease { held: true, lost: false, batch: r.get::<_, i64>(2) as u64 };
        Ok(())
    }
    fn lose(&self) -> Fail {
        let mut l = self.lease.lock();
        (l.held, l.lost) = (false, true);
        self.recent.lock().iter_mut().for_each(HashSet::clear);
        Fail::new(TAKEN)
    }
    pub fn ready(&self) -> Pr<()> {
        if self.attached.load(Relaxed) { Ok(()) } else { wait(self.attach()) }
    }
    /// Takes or keeps the lease, and notices when the database can't be reached. Called every few seconds.
    pub fn beat(&self) -> Pr<()> {
        wait(async {
            self.attach().await?;
            if !self.lease.lock().held {
                return self.hold().await;
            }
            let mut a = Args::default();
            a.add(self.owner.clone(), Type::TEXT);
            let n = self.on(READ, async |c| exec(c, &format!("UPDATE {}meta SET beat = now() WHERE owner = $1", self.s), &a).await).await?;
            if n == 0 { Err(self.lose()) } else { Ok(()) }
        })
    }
    /// Lets another relay in at once.
    pub fn release(&self) {
        if std::mem::take(&mut self.lease.lock().held) {
            let mut a = Args::default();
            a.add(self.owner.clone(), Type::TEXT);
            let _ = wait(self.on(Duration::from_secs(3), async |c| exec(c, &format!("UPDATE {}meta SET owner = NULL WHERE owner = $1", self.s), &a).await));
        }
    }
    pub fn measure(&self) {
        let q = format!("SELECT (pg_total_relation_size('{0}event') + pg_total_relation_size('{0}tag') + pg_total_relation_size('{0}tomb'))::int8", self.s);
        if let Ok(r) = wait(self.on(READ, async |c| rows(c, &q, &Args::default()).await)) {
            self.bytes.store(r[0].get::<_, i64>(0) as u64, Relaxed);
        }
    }

    // -------------------------------------------------------------- reading

    fn read<T>(&self, limit: Duration, f: impl AsyncFn(&Client) -> Pr<T>) -> Pr<T> {
        wait(async {
            self.attach().await?;
            self.on(limit, f).await
        })
    }
    /// Whether this event was stored lately. Older duplicates are found when they're written.
    pub fn stored_lately(&self, id: &Key32) -> bool {
        self.recent.lock().iter().any(|s| s.contains(&k16(id)))
    }
    pub fn by_ids(&self, ids: &[Key32]) -> Pr<Vec<(u64, Event)>> {
        let mut a = Args::default();
        a.add(ids.iter().map(|i| k8(i)).collect::<Vec<_>>(), Type::INT8_ARRAY);
        let r = self.read(READ, async |c| rows(c, &format!("SELECT evid, rec FROM {}event WHERE id8 = ANY($1)", self.s), &a).await)?;
        Ok(records(&r).filter(|e| ids.contains(e.1.view().id())).collect())
    }
    pub fn by_address(&self, addr: &[u8; 16]) -> Pr<Option<(u64, Event)>> {
        let mut a = Args::default();
        a.add(addr.to_vec(), Type::BYTEA);
        let r = self.read(READ, async |c| rows(c, &format!("SELECT evid, rec FROM {}event WHERE addr = $1", self.s), &a).await)?;
        Ok(records(&r).max_by_key(|e| e.0))
    }
    pub fn by_evids(&self, evids: &[u64]) -> Pr<Vec<(u64, Event)>> {
        let mut a = Args::default();
        a.add(evids.iter().map(|e| *e as i64).collect::<Vec<_>>(), Type::INT8_ARRAY);
        let r = self.read(WRITE, async |c| rows(c, &format!("SELECT evid, rec FROM {}event WHERE evid = ANY($1)", self.s), &a).await)?;
        Ok(records(&r).collect())
    }
    /// Events numbered above `evid`, in order.
    pub fn after(&self, evid: u64, max: usize) -> Pr<Vec<(u64, Event)>> {
        let mut a = Args::default();
        a.add(evid as i64, Type::INT8);
        a.add(max as i64, Type::INT8);
        let r = self.read(WRITE, async |c| rows(c, &format!("SELECT evid, rec FROM {}event WHERE evid > $1 ORDER BY evid LIMIT $2", self.s), &a).await)?;
        Ok(records(&r).collect())
    }
    pub fn due(&self, now: u64, max: usize) -> Pr<Vec<(u64, Event)>> {
        let mut a = Args::default();
        a.add(now as i64, Type::INT8);
        a.add(max as i64, Type::INT8);
        let r = self.read(WRITE, async |c| rows(c, &format!("SELECT evid, rec FROM {}event WHERE expires <= $1 ORDER BY expires LIMIT $2", self.s), &a).await)?;
        Ok(records(&r).collect())
    }
    pub fn author_kinds(&self, pk: &Key32) -> Pr<Vec<(u16, u64)>> {
        let mut a = Args::default();
        a.add(k8(pk), Type::INT8);
        let r = self.read(READ, async |c| rows(c, &format!("SELECT kind, count(*)::int8 FROM {}event WHERE author = $1 GROUP BY kind ORDER BY 2 DESC", self.s), &a).await)?;
        Ok(r.iter().map(|r| (r.get::<_, i32>(0) as u16, r.get::<_, i64>(1) as u64)).collect())
    }

    /// The newest `n` events matching a filter from `until` back, newest first. Fewer mean there are no more.
    pub fn page(&self, f: &Filter, until: u64, max_evid: u64, n: usize, limit: Duration) -> Pr<Vec<(u64, u64, Event)>> {
        // The usual feed, many people's newest notes: most often it's all among the newest events of the relay, and an
        // index tells whose those are. Otherwise everyone's own newest are collected below.
        let many = f.authors.as_ref().map_or(1, |a| a.len()) * f.kinds.as_ref().map_or(1, |k| k.len());
        if f.ids.is_none() && f.tags.is_empty() && f.authors.is_some() && many > 32 {
            let mut a = Args::default();
            let lim = a.add(n as i64, Type::INT8);
            let all = Filter { authors: None, kinds: None, ..f.clone() };
            let w = conditions(&self.s, &all, until, max_evid, None, "x", &mut a);
            let mut who = vec![format!("author = ANY({})", a.add(f.authors.iter().flatten().map(|k| k8(k)).collect::<Vec<_>>(), Type::INT8_ARRAY))];
            if let Some(k) = &f.kinds {
                who.push(format!("kind = ANY({})", a.add(k.iter().map(|k| *k as i32).collect::<Vec<_>>(), Type::INT4_ARRAY)));
            }
            let q = format!(
                "SELECT e.evid, e.created_at, e.rec FROM (SELECT y.created_at, y.evid FROM
                    (SELECT x.created_at, x.evid, x.author, x.kind FROM {0}event x WHERE {w} ORDER BY x.created_at DESC, x.evid DESC LIMIT 20000) y
                    WHERE {1} ORDER BY y.created_at DESC, y.evid DESC LIMIT {lim}) z
                 JOIN {0}event e ON e.evid = z.evid ORDER BY e.created_at DESC, e.evid DESC",
                self.s, who.join(" AND ")
            );
            let r = self.read(limit, async |c| rows(c, &q, &a).await)?;
            if r.len() >= n {
                return Ok(paged(&r));
            }
        }
        let s = &self.s;
        let mut a = Args::default();
        let lim = a.add(n as i64, Type::INT8);
        let order = |t: &str| format!("ORDER BY {t}.created_at DESC, {t}.evid DESC LIMIT {lim}");
        let q = if f.ids.is_some() {
            let w = conditions(s, f, until, max_evid, None, "e", &mut a);
            format!("SELECT e.evid, e.created_at, e.rec FROM {s}event e WHERE {w} {}", order("e"))
        } else {
            // Each value's own newest events come straight off an index; the newest of all of them are what's wanted.
            // The arrays are wrapped so that the planner doesn't count them and compile the query, which takes far
            // longer than running it.
            let kinds = f.kinds.as_deref();
            let (from, table, drive) = match lead(f) {
                Lead::Tag(i) => {
                    let (l, keys) = &f.tags[i];
                    let (k, l) = (a.add(keys.iter().map(|k| k8(k)).collect::<Vec<_>>(), Type::INT8_ARRAY), a.add(*l as i16, Type::INT2));
                    (format!("unnest((SELECT {k}::int8[])) a(v)"), "tag", format!("x.letter = {l} AND x.key = a.v"))
                }
                Lead::Author => {
                    let au = f.authors.as_deref().unwrap_or_default();
                    let p = a.add(au.iter().map(|k| k8(k)).collect::<Vec<_>>(), Type::INT8_ARRAY);
                    match kinds.filter(|k| k.len() * au.len() <= 20_000) {
                        Some(k) => {
                            let k = a.add(k.iter().map(|k| *k as i32).collect::<Vec<_>>(), Type::INT4_ARRAY);
                            (format!("unnest((SELECT {p}::int8[])) a(v) CROSS JOIN unnest((SELECT {k}::int4[])) k(v)"), "event", "x.author = a.v AND x.kind = k.v".into())
                        }
                        None => (format!("unnest((SELECT {p}::int8[])) a(v)"), "event", "x.author = a.v".into()),
                    }
                }
                Lead::Kind => {
                    let k = a.add(kinds.unwrap_or_default().iter().map(|k| *k as i32).collect::<Vec<_>>(), Type::INT4_ARRAY);
                    (format!("unnest((SELECT {k}::int4[])) a(v)"), "event", "x.kind = a.v".into())
                }
                Lead::Time => ("(SELECT 1) a(v)".into(), "event", "true".into()),
            };
            let w = conditions(s, f, until, max_evid, Some(lead(f)), "x", &mut a);
            format!(
                "SELECT e.evid, e.created_at, e.rec FROM (SELECT DISTINCT y.created_at, y.evid FROM {from} CROSS JOIN LATERAL
                    (SELECT x.created_at, x.evid FROM {s}{table} x WHERE {drive} AND {w} {}) y {}) z
                 JOIN {s}event e ON e.evid = z.evid ORDER BY e.created_at DESC, e.evid DESC",
                order("x"), order("y")
            )
        };
        let r = self.read(limit, async |c| rows(c, &q, &a).await)?;
        Ok(paged(&r))
    }
    /// How many events match any of the filters.
    pub fn matching(&self, filters: &[&Filter], limit: Duration) -> Pr<u64> {
        let mut a = Args::default();
        let each: Vec<String> = filters.iter().map(|f| {
            let l = if f.ids.is_some() { Lead::Time } else { lead(f) };
            let (table, drive) = match l {
                Lead::Tag(i) => {
                    let (l, keys) = &f.tags[i];
                    let (k, l) = (a.add(keys.iter().map(|k| k8(k)).collect::<Vec<_>>(), Type::INT8_ARRAY), a.add(*l as i16, Type::INT2));
                    ("tag", format!("x.letter = {l} AND x.key = ANY({k})"))
                }
                _ => ("event", "true".into()),
            };
            let w = conditions(&self.s, f, f.until.min(crate::event::MAX_TIME), u64::MAX, matches!(l, Lead::Tag(_)).then_some(l), "x", &mut a);
            format!("SELECT x.evid FROM {}{table} x WHERE {drive} AND {w}", self.s)
        }).collect();
        let q = format!("SELECT count(DISTINCT evid)::int8 FROM ({}) q", each.join(" UNION ALL "));
        let r = self.read(limit, async |c| rows(c, &q, &a).await)?;
        Ok(r[0].get::<_, i64>(0) as u64)
    }

    // -------------------------------------------------------------- comparing and copying

    /// Every block of event numbers with what tells two of them apart.
    pub fn blocks(&self) -> Pr<Vec<Block>> {
        let q = format!("SELECT evid >> {BLOCK}, count(*)::int8, sum(evid)::text, sum((evid % 8191) * (evid % 8191))::text FROM {}event GROUP BY 1 ORDER BY 1", self.s);
        let r = self.read(LONG, async |c| {
            c.batch_execute("BEGIN; SET LOCAL statement_timeout = 0").await?;
            let r = rows(c, &q, &Args::default()).await?;
            c.batch_execute("COMMIT").await?;
            Ok(r)
        })?;
        let big = |s: &str| s.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
        Ok(r.iter().map(|r| Block { no: r.get::<_, i64>(0) as u64, count: r.get::<_, i64>(1) as u64, sum: big(r.get(2)), mix: big(r.get(3)) }).collect())
    }
    pub fn evids(&self, block: u64) -> Pr<Vec<u64>> {
        let mut a = Args::default();
        a.add((block << BLOCK) as i64, Type::INT8);
        a.add(((block + 1) << BLOCK) as i64, Type::INT8);
        let r = self.read(WRITE, async |c| rows(c, &format!("SELECT evid FROM {}event WHERE evid >= $1 AND evid < $2 ORDER BY evid", self.s), &a).await)?;
        Ok(r.iter().map(|r| r.get::<_, i64>(0) as u64).collect())
    }
    pub fn tombs(&self, after: &[u8], max: usize) -> Pr<Vec<Tomb>> {
        let mut a = Args::default();
        a.add(after.to_vec(), Type::BYTEA);
        a.add(max as i64, Type::INT8);
        let r = self.read(WRITE, async |c| rows(c, &format!("SELECT k, until FROM {}tomb WHERE k > $1 ORDER BY k LIMIT $2", self.s), &a).await)?;
        Ok(r.iter().map(|r| (r.get::<_, Vec<u8>>(0), r.get::<_, Option<i64>>(1).map(|u| u as u64))).collect())
    }
    /// Copies events in and takes others out; what is already so stays.
    pub fn place(&self, add: &[(u64, Event)], remove: &[u64], tombs: &[Buried], clear_tombs: bool) -> Pr<()> {
        let gone = if remove.is_empty() { vec![] } else { self.by_evids(remove)? };
        self.fenced(async |c| {
            self.take_out(c, gone.iter().map(|g| (g.0, &g.1))).await?;
            self.put_in(c, add.iter().map(|g| (g.0, &g.1)), true).await?;
            if clear_tombs {
                exec(c, &format!("DELETE FROM {}tomb", self.s), &Args::default()).await?;
            }
            self.bury(c, tombs.iter().map(|t| (&t.0[..], t.1))).await
        })
    }
    async fn fence(&self, c: &Client) -> Pr<()> {
        let mut a = Args::default();
        a.add(self.owner.clone(), Type::TEXT);
        if exec(c, &format!("UPDATE {}meta SET beat = now() WHERE owner = $1", self.s), &a).await? == 0 { Err(self.lose()) } else { Ok(()) }
    }
    /// A transaction that may safely be repeated.
    fn fenced(&self, f: impl AsyncFn(&Client) -> Pr<()>) -> Pr<()> {
        wait(async {
            let mut n = 0;
            loop {
                let r = async {
                    self.attach().await?;
                    self.hold().await?;
                    self.on(Duration::from_secs(300), async |c| {
                        c.batch_execute("BEGIN").await?;
                        self.fence(c).await?;
                        f(c).await?;
                        Ok(c.batch_execute("COMMIT").await?)
                    }).await
                }.await;
                match r {
                    Err(e) if n < 5 && e.kind != Kind::Other => {
                        n += 1;
                        tokio::time::sleep(Duration::from_secs(1 << n)).await;
                    }
                    r => return r,
                }
            }
        })
    }
    /// The copy is complete: from here on this is where events are numbered.
    pub fn settle(&self, next: u64, count: u64) -> Pr<()> {
        let r = self.fenced(async |c| {
            let mut a = Args::default();
            a.add(next as i64, Type::INT8);
            a.add(count as i64, Type::INT8);
            exec(c, &format!("UPDATE {}meta SET next = $1, count = $2", self.s), &a).await.map(drop)
        });
        self.attached.store(false, Relaxed);
        r?;
        wait(async {
            self.attach().await?;
            self.hold().await
        })
    }

    async fn take_out(&self, c: &Client, gone: impl Iterator<Item = (u64, &Event)>) -> Pr<()> {
        let (mut ids, mut letter, mut key, mut at, mut ev) = (vec![], vec![], vec![], vec![], vec![]);
        for (evid, e) in gone {
            ids.push(evid as i64);
            for (l, k) in tag_rows(e) {
                letter.push(l);
                key.push(k);
                at.push(e.view().created_at() as i64);
                ev.push(evid as i64);
            }
        }
        if ids.is_empty() {
            return Ok(());
        }
        let mut a = Args::default();
        a.add(ids, Type::INT8_ARRAY);
        exec(c, &format!("DELETE FROM {}event WHERE evid = ANY($1)", self.s), &a).await?;
        if !ev.is_empty() {
            let mut a = Args::default();
            a.add(letter, Type::INT2_ARRAY);
            a.add(key, Type::INT8_ARRAY);
            a.add(at, Type::INT8_ARRAY);
            a.add(ev, Type::INT8_ARRAY);
            let q = format!("DELETE FROM {}tag t USING unnest($1::int2[], $2::int8[], $3::int8[], $4::int8[]) d(l, k, c, e) WHERE t.letter = d.l AND t.key = d.k AND t.created_at = d.c AND t.evid = d.e", self.s);
            exec(c, &q, &a).await?;
        }
        Ok(())
    }
    async fn put_in(&self, c: &Client, new: impl Iterator<Item = (u64, &Event)>, lenient: bool) -> Pr<()> {
        let skip = if lenient { " ON CONFLICT DO NOTHING" } else { "" };
        let mut new = new.peekable();
        while new.peek().is_some() {
            let (mut evid, mut id, mut author, mut kind, mut at, mut exp, mut addr, mut rec) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
            let (mut tl, mut tk, mut ta, mut te, mut tn) = (vec![], vec![], vec![], vec![], vec![]);
            let mut bytes = 0;
            // very large statements only cost memory, on both sides
            while bytes < 8 << 20 {
                let Some((n, e)) = new.next() else { break };
                let v = e.view();
                bytes += e.len();
                evid.push(n as i64);
                id.push(k8(v.id()));
                author.push(k8(v.pubkey()));
                kind.push(v.kind() as i32);
                at.push(v.created_at() as i64);
                exp.push((v.expiration() > 0).then_some(v.expiration() as i64));
                addr.push(event_address(e).map(|a| a.to_vec()));
                rec.push(e.0.to_vec());
                for (l, k) in tag_rows(e) {
                    tl.push(l);
                    tk.push(k);
                    ta.push(v.created_at() as i64);
                    te.push(n as i64);
                    tn.push(v.kind() as i32);
                }
            }
            let mut a = Args::default();
            a.add(evid, Type::INT8_ARRAY);
            a.add(id, Type::INT8_ARRAY);
            a.add(author, Type::INT8_ARRAY);
            a.add(kind, Type::INT4_ARRAY);
            a.add(at, Type::INT8_ARRAY);
            a.add(exp, Type::INT8_ARRAY);
            a.add(addr, Type::BYTEA_ARRAY);
            a.add(rec, Type::BYTEA_ARRAY);
            let mut b = Args::default();
            let tags = !te.is_empty();
            b.add(tl, Type::INT2_ARRAY);
            b.add(tk, Type::INT8_ARRAY);
            b.add(ta, Type::INT8_ARRAY);
            b.add(te, Type::INT8_ARRAY);
            b.add(tn, Type::INT4_ARRAY);
            let (qa, qb) = (
                format!("INSERT INTO {}event (evid, id8, author, kind, created_at, expires, addr, rec) SELECT * FROM unnest($1::int8[], $2::int8[], $3::int8[], $4::int4[], $5::int8[], $6::int8[], $7::bytea[], $8::bytea[]){skip}", self.s),
                format!("INSERT INTO {}tag (letter, key, created_at, evid, kind) SELECT * FROM unnest($1::int2[], $2::int8[], $3::int8[], $4::int8[], $5::int4[]){skip}", self.s),
            );
            // sent together
            tokio::try_join!(exec(c, &qa, &a), async { if tags { exec(c, &qb, &b).await } else { Ok(0) } })?;
        }
        Ok(())
    }
    /// Remembers deletions; None forgets one.
    async fn bury(&self, c: &Client, tombs: impl Iterator<Item = (&[u8], Option<Option<u64>>)>) -> Pr<()> {
        let (mut k, mut until, mut gone) = (vec![], vec![], vec![]);
        for (key, v) in tombs {
            match v {
                Some(u) => {
                    k.push(key.to_vec());
                    until.push(u.map(|u| u as i64));
                }
                None => gone.push(key.to_vec()),
            }
        }
        if !k.is_empty() {
            let mut a = Args::default();
            a.add(k, Type::BYTEA_ARRAY);
            a.add(until, Type::INT8_ARRAY);
            exec(c, &format!("INSERT INTO {}tomb (k, until) SELECT * FROM unnest($1::bytea[], $2::int8[]) ON CONFLICT (k) DO UPDATE SET until = excluded.until", self.s), &a).await?;
        }
        if !gone.is_empty() {
            let mut a = Args::default();
            a.add(gone, Type::BYTEA_ARRAY);
            exec(c, &format!("DELETE FROM {}tomb WHERE k = ANY($1)", self.s), &a).await?;
        }
        Ok(())
    }

    // -------------------------------------------------------------- live writes

    async fn try_commit(&self, tx: &Tx, batch: u64, next: u64, delta: i64) -> Pr<()> {
        self.on(WRITE, async |c| {
            let mut a = Args::default();
            a.add(next as i64, Type::INT8);
            a.add(delta, Type::INT8);
            a.add(batch as i64, Type::INT8);
            a.add(self.owner.clone(), Type::TEXT);
            c.batch_execute("BEGIN").await?;
            if exec(c, &format!("UPDATE {}meta SET next = $1, count = count + $2, batch = $3, beat = now() WHERE owner = $4", self.s), &a).await? == 0 {
                return Err(self.lose());
            }
            self.take_out(c, tx.gone.iter().map(|(n, e)| (*n, e))).await?;
            self.put_in(c, tx.new.iter().map(|(n, e)| (*n, e)), false).await?;
            self.bury(c, tx.buried.iter().map(|(k, v)| (&k[..], *v))).await?;
            Ok(c.batch_execute("COMMIT").await?)
        })
        .await
    }
    fn commit(&self, tx: &Tx) -> Pr<()> {
        let batch = self.lease.lock().batch + 1;
        let next = tx.next;
        let delta = tx.new.len() as i64 - tx.gone.len() as i64;
        let r = wait(async {
            let mut tries = 0;
            loop {
                match self.try_commit(tx, batch, next, delta).await {
                    Err(e) if e.kind != Kind::Other => {
                        // it may have gone through before the connection ended
                        let m = self.on(READ, async |c| self.read_meta(c).await).await;
                        match m {
                            Ok(Some(m)) if m.owner.as_deref() == Some(&self.owner) && m.batch == batch => return Ok(()),
                            Ok(_) if tries < 2 && e.kind == Kind::Again => tries += 1,
                            _ => return Err(e),
                        }
                    }
                    r => return r,
                }
            }
        });
        match &r {
            Ok(()) => {
                self.lease.lock().batch = batch;
                self.next.store(next, Relaxed);
                self.count.fetch_add(delta as u64, Relaxed);
                let mut s = self.recent.lock();
                for e in tx.gone.values() {
                    for s in s.iter_mut() {
                        s.remove(&k16(e.view().id()));
                    }
                }
                for e in tx.new.values() {
                    if s[0].len() >= 50_000 {
                        s.swap(0, 1);
                        s[0].clear();
                    }
                    s[0].insert(k16(e.view().id()));
                }
            }
            // numbers and counts are read again before the next write
            Err(_) => {
                self.attached.store(false, Relaxed);
            }
        }
        r
    }
}

fn records(r: &[Row]) -> impl Iterator<Item = (u64, Event)> {
    r.iter().map(|r| (r.get::<_, i64>(0) as u64, Event(r.get::<_, &[u8]>(1).into())))
}
fn paged(r: &[Row]) -> Vec<(u64, u64, Event)> {
    r.iter().map(|r| (r.get::<_, i64>(1) as u64, r.get::<_, i64>(0) as u64, Event(r.get::<_, &[u8]>(2).into()))).collect()
}
fn tag_rows(e: &Event) -> Vec<(i16, i64)> {
    let mut v: Vec<_> = e.view().tag_keys().map(|(l, k)| (l as i16, k8(k))).collect();
    v.sort_unstable();
    v.dedup();
    v
}
/// What a query starts from; the same choice as in the built-in database.
#[derive(Clone, Copy, PartialEq)]
enum Lead {
    Tag(usize),
    Author,
    Kind,
    Time,
}
fn lead(f: &Filter) -> Lead {
    let broad = |l: u8| matches!(l, b'p' | b't' | b'd' | b'k' | b'l' | b'L');
    let tag = f.tags.iter().enumerate().min_by_key(|(_, t)| (broad(t.0), t.1.len())).map(|t| t.0);
    let few = |f: &Filter| f.authors.as_ref().zip(f.kinds.as_ref()).is_some_and(|(a, k)| a.len() * k.len() <= 16);
    match tag {
        Some(i) if !(few(f) && broad(f.tags[i].0)) => Lead::Tag(i),
        _ if f.authors.is_some() => Lead::Author,
        _ if f.kinds.is_some() => Lead::Kind,
        _ => Lead::Time,
    }
}
/// Everything a filter asks for, except what `by` already covers. `t` is a row of `event`, or of `tag` for `Lead::Tag`.
fn conditions(s: &str, f: &Filter, until: u64, max_evid: u64, by: Option<Lead>, t: &str, a: &mut Args) -> String {
    let int = |v: u64| v.min(i64::MAX as u64) as i64;
    let keys = |v: &[K16]| v.iter().map(|k| k8(k)).collect::<Vec<i64>>();
    let mut w = vec![format!("{t}.created_at <= {}", a.add(int(until), Type::INT8))];
    if f.since > 0 {
        w.push(format!("{t}.created_at >= {}", a.add(int(f.since), Type::INT8)));
    }
    if max_evid < i64::MAX as u64 {
        w.push(format!("{t}.evid <= {}", a.add(max_evid as i64, Type::INT8)));
    }
    if let Some(v) = &f.ids {
        w.push(format!("{t}.id8 = ANY({})", a.add(keys(v), Type::INT8_ARRAY)));
    }
    let tag = matches!(by, Some(Lead::Tag(_)));
    if let Some(v) = f.authors.as_ref().filter(|_| by != Some(Lead::Author)) {
        let p = a.add(keys(v), Type::INT8_ARRAY);
        w.push(if tag { format!("EXISTS (SELECT 1 FROM {s}event o WHERE o.evid = {t}.evid AND o.author = ANY({p}))") } else { format!("{t}.author = ANY({p})") });
    }
    let done = by == Some(Lead::Kind) || (by == Some(Lead::Author) && f.kinds.as_ref().zip(f.authors.as_ref()).is_some_and(|(k, a)| k.len() * a.len() <= 20_000));
    if let Some(k) = f.kinds.as_ref().filter(|_| !done) {
        w.push(format!("{t}.kind = ANY({})", a.add(k.iter().map(|k| *k as i32).collect::<Vec<_>>(), Type::INT4_ARRAY)));
    }
    for (i, (l, v)) in f.tags.iter().enumerate() {
        if by != Some(Lead::Tag(i)) {
            let (l, v) = (a.add(*l as i16, Type::INT2), a.add(keys(v), Type::INT8_ARRAY));
            w.push(format!("EXISTS (SELECT 1 FROM {s}tag g WHERE g.letter = {l} AND g.key = ANY({v}) AND g.created_at = {t}.created_at AND g.evid = {t}.evid)"));
        }
    }
    w.join(" AND ")
}

/// A deletion that is remembered: an event's key, or an address with the time up to which it counts.
pub type Tomb = (Vec<u8>, Option<u64>);
/// A change to one; None forgets it.
pub type Buried = (Vec<u8>, Option<Option<u64>>);

/// Changes of one write transaction. They're collected here and sent at once; reads see them.
pub struct Tx {
    pg: Arc<Pg>,
    next: u64,
    new: BTreeMap<u64, Event>,
    gone: BTreeMap<u64, Event>,
    /// None: forgotten
    buried: HashMap<Vec<u8>, Option<Option<u64>>>,
    // what was read: None means it isn't there
    ids: HashMap<Key32, Option<u64>>,
    events: HashMap<u64, Event>,
    addrs: HashMap<[u8; 16], Option<u64>>,
    tombs: HashMap<Vec<u8>, Option<Option<u64>>>,
}
impl Tx {
    pub fn begin(pg: Arc<Pg>) -> Pr<Tx> {
        wait(async {
            pg.attach().await?;
            pg.hold().await
        })?;
        Ok(Tx { next: pg.next(), pg, new: Default::default(), gone: Default::default(), buried: Default::default(), ids: Default::default(), events: Default::default(), addrs: Default::default(), tombs: Default::default() })
    }
    pub fn commit(self) -> Pr<(Vec<u64>, Vec<Buried>)> {
        if !self.new.is_empty() || !self.gone.is_empty() || !self.buried.is_empty() || self.next != self.pg.next() {
            self.pg.commit(&self)?;
        }
        Ok((self.gone.into_keys().collect(), self.buried.into_iter().collect()))
    }
    /// Reads many things at once that will be asked for one by one.
    pub fn warm(&mut self, ids: &[Key32], addrs: &[[u8; 16]], tombs: &[Vec<u8>]) -> Pr<()> {
        let ids: Vec<Key32> = ids.iter().filter(|i| !self.ids.contains_key(*i)).copied().collect();
        let addrs: Vec<[u8; 16]> = addrs.iter().filter(|a| !self.addrs.contains_key(*a)).copied().collect();
        let tombs: Vec<Vec<u8>> = tombs.iter().filter(|t| !self.tombs.contains_key(*t)).cloned().collect();
        if ids.is_empty() && addrs.is_empty() && tombs.is_empty() {
            return Ok(());
        }
        let (mut a, mut b) = (Args::default(), Args::default());
        a.add(ids.iter().map(|i| k8(i)).collect::<Vec<_>>(), Type::INT8_ARRAY);
        a.add(addrs.iter().map(|x| x.to_vec()).collect::<Vec<_>>(), Type::BYTEA_ARRAY);
        b.add(tombs.clone(), Type::BYTEA_ARRAY);
        let s = &self.pg.s;
        let (qa, qb) = (
            format!("SELECT evid, rec, addr FROM {s}event WHERE id8 = ANY($1) UNION ALL SELECT evid, rec, addr FROM {s}event WHERE addr = ANY($2)"),
            format!("SELECT k, until FROM {s}tomb WHERE k = ANY($1)"),
        );
        let (found, dead) = self.pg.read(WRITE, async |c| {
            tokio::try_join!(async { if ids.is_empty() && addrs.is_empty() { Ok(vec![]) } else { rows(c, &qa, &a).await } }, async { if tombs.is_empty() { Ok(vec![]) } else { rows(c, &qb, &b).await } })
        })?;
        self.ids.extend(ids.iter().map(|i| (*i, None)));
        self.addrs.extend(addrs.iter().map(|a| (*a, None)));
        self.tombs.extend(tombs.into_iter().map(|t| (t, None)));
        for ((evid, e), r) in records(&found).zip(&found) {
            // taken out earlier in this transaction
            if self.gone.contains_key(&evid) {
                continue;
            }
            let id = *e.view().id();
            if let Some(s) = self.ids.get_mut(&id) {
                *s = Some(evid);
            }
            if let Some(s) = r.get::<_, Option<&[u8]>>(2).and_then(|a| self.addrs.get_mut(a)) {
                *s = Some(s.unwrap_or(0).max(evid));
            }
            self.events.insert(evid, e);
        }
        for r in &dead {
            self.tombs.insert(r.get(0), Some(r.get::<_, Option<i64>>(1).map(|u| u as u64)));
        }
        Ok(())
    }
    pub fn find(&mut self, id: &Key32) -> Pr<Option<u64>> {
        self.warm(&[*id], &[], &[])?;
        Ok(self.ids[id])
    }
    pub fn load(&mut self, evid: u64) -> Pr<Option<Event>> {
        if self.gone.contains_key(&evid) {
            return Ok(None);
        }
        if let Some(e) = self.new.get(&evid).or_else(|| self.events.get(&evid)) {
            return Ok(Some(e.clone()));
        }
        let e = self.pg.by_evids(&[evid])?.pop();
        if let Some((n, e)) = &e {
            self.events.insert(*n, e.clone());
        }
        Ok(e.map(|e| e.1))
    }
    pub fn at_address(&mut self, a: &[u8; 16]) -> Pr<Option<u64>> {
        self.warm(&[], &[*a], &[])?;
        Ok(self.addrs[a])
    }
    pub fn tomb(&mut self, k: &[u8]) -> Pr<Option<Option<u64>>> {
        self.warm(&[], &[], &[k.to_vec()])?;
        Ok(self.tombs[k])
    }
    pub fn set_tomb(&mut self, k: &[u8], v: Option<Option<u64>>) {
        self.tombs.insert(k.to_vec(), v);
        self.buried.insert(k.to_vec(), v);
    }
    pub fn insert(&mut self, e: &Event, addr: Option<[u8; 16]>) -> u64 {
        let evid = self.next;
        self.next += 1;
        self.ids.insert(*e.view().id(), Some(evid));
        if let Some(a) = addr {
            self.addrs.insert(a, Some(evid));
        }
        self.new.insert(evid, e.clone());
        evid
    }
    pub fn remove(&mut self, evid: u64) -> Pr<bool> {
        let Some(e) = self.load(evid)? else { return Ok(false) };
        self.ids.insert(*e.view().id(), None);
        if let Some(s) = event_address(&e).and_then(|a| self.addrs.get_mut(&a)).filter(|s| **s == Some(evid)) {
            *s = None;
        }
        if self.new.remove(&evid).is_none() {
            self.gone.insert(evid, e);
        }
        Ok(true)
    }
    pub fn due(&mut self, now: u64, max: usize) -> Pr<Vec<u64>> {
        let v = self.pg.due(now, max)?;
        Ok(v.into_iter().map(|(n, e)| {
            self.events.insert(n, e);
            n
        }).collect())
    }
}

pub fn res<T>(r: Pr<T>) -> Res<T> {
    r.map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn t(u: &str) -> Target {
        Target { url: u.into(), schema: "beamhop".into() }
    }
    #[test]
    fn addresses() {
        let a = t("postgres://me:p%40ss@db.example:6432/relay?sslmode=verify-full&pgbouncer=true");
        assert_eq!(a.shown(), "postgres://me@db.example:6432/relay?sslmode=verify-full&pgbouncer=true");
        let (c, strict) = a.config().unwrap();
        assert!(strict && c.get_password() == Some(b"p@ss") && c.get_ssl_mode() == SslMode::Require);
        // the password is only filled in for the same account on the same server
        assert_eq!(t(&a.shown()).complete(Some(&a)), a);
        assert!(!t("postgres://me@evil.example/relay").complete(Some(&a)).has_password());
        assert!(!t("postgres://you@db.example:6432/relay").complete(Some(&a)).has_password());
        assert!(!t("postgres://me:p@ss@h/d").shown().contains("ss@"));
        for bad in ["mysql://a@b/c", "postgres://h/d", "postgres://u@h", "postgres://u@h/d?password=x", "postgres://u@h/d?nonsense=1"] {
            assert!(t(bad).config().is_err(), "{bad}");
        }
        for bad in ["", "pg_x", "a\"b", "A", "1a"] {
            assert!(Target { schema: bad.into(), ..a.clone() }.config().is_err(), "{bad}");
        }
    }
}
