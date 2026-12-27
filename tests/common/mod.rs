//! Runs the real binary on a free port with a throwaway data folder, and talks to it as clients do.
#![allow(dead_code)]
use beamhop::event::{Ev, Tags};
use beamhop::util::{hex, now};
use futures_util::{SinkExt, StreamExt};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub struct Relay {
    child: Option<Child>,
    pub port: u16,
    pub dir: PathBuf,
    pub owner: Keypair,
    env: Vec<(String, String)>,
}
pub fn key(n: u8) -> Keypair {
    Keypair::from_seckey_byte_array(SECP256K1, [n; 32]).unwrap()
}
pub fn pk(k: &Keypair) -> String {
    hex(&k.x_only_public_key().0.serialize())
}
pub const OWNER: u8 = 200;

/// A process being started holds copies of this one's sockets for a moment. If a port was just being tried out, it would
/// look taken, and connections to it would end nowhere. So the two never happen at once.
static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn spawn(c: &mut Command) -> Child {
    let _one = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    c.spawn().unwrap()
}

impl Relay {
    pub async fn start() -> Relay {
        Self::with(&[]).await
    }
    pub async fn with(env: &[(&str, &str)]) -> Relay {
        // below the range outgoing connections use, or one could take the port while a test restarts its relay
        static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
        let port = loop {
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = 12_000 + (std::process::id() as u16 % 180) * 100 + n % 100;
            let _one = STARTING.lock().unwrap_or_else(|e| e.into_inner());
            if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() {
                break p;
            }
        };
        let dir = std::env::temp_dir().join(format!("beamhop-it-{}", hex(&beamhop::util::random::<8>())));
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = Relay { child: None, port, dir, owner: key(OWNER), env: env.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };
        r.boot().await;
        r.to_postgres().await;
        r
    }
    /// With BEAMHOP_TEST_ENGINE=postgres, every test keeps its events there.
    async fn to_postgres(&self) {
        let (Ok("postgres"), Ok(url)) = (std::env::var("BEAMHOP_TEST_ENGINE").as_deref(), std::env::var("BEAMHOP_TEST_POSTGRES")) else { return };
        let schema = format!("t{}", hex(&beamhop::util::random::<8>()));
        let v = self.api(&self.owner, "PUT", "/admin/api/database", json!({ "to": "postgres", "url": url, "schema": schema })).await;
        assert_eq!(v.status, 200, "{}", v.text());
        for _ in 0..400 {
            let v = self.api(&self.owner, "GET", "/admin/api/database", Value::Null).await.json();
            if v["engine"] == "postgres" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the events didn't move to Postgres");
    }
    pub async fn boot(&mut self) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_beamhop"));
        c.env_clear().current_dir(&self.dir).env("BEAMHOP_HOST", "127.0.0.1").env("BEAMHOP_PORT", self.port.to_string())
            .env("BEAMHOP_PUBLIC_URL", self.http("")).env("BEAMHOP_DATA_DIR", self.dir.join("data")).env("BEAMHOP_OWNERS", pk(&self.owner))
            .env("BEAMHOP_LOG_LEVEL", "error").envs(self.env.iter().cloned()).stdin(Stdio::null());
        self.child = Some(spawn(&mut c));
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", self.port)).await.is_ok() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the relay didn't start");
    }
    pub fn http(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    pub fn ws(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }
    pub async fn connect(&self) -> Client {
        self.connect_with(&[]).await
    }
    pub async fn connect_with(&self, headers: &[(&'static str, &str)]) -> Client {
        let mut r = format!("{}/", self.ws()).into_client_request().unwrap();
        for (k, v) in headers {
            r.headers_mut().insert(*k, v.parse().unwrap());
        }
        let (ws, _) = tokio_tungstenite::connect_async(r).await.unwrap();
        let mut c = Client { ws, challenge: String::new(), url: self.ws() };
        let m = c.recv().await;
        assert_eq!(m[0], "AUTH");
        c.challenge = m[1].as_str().unwrap().into();
        c
    }
    pub fn signal(&mut self, sig: &str) -> std::process::ExitStatus {
        let mut c = self.child.take().unwrap();
        spawn(Command::new("kill").args([sig, &c.id().to_string()])).wait().unwrap();
        c.wait().unwrap()
    }
    pub fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }
    /// Runs a CLI command on this relay's data (the server must be stopped).
    pub fn cli(&self, args: &[&str], stdin: &str) -> (bool, String) {
        use std::io::Write;
        let mut c = spawn(Command::new(env!("CARGO_BIN_EXE_beamhop")).args(args).env_clear().current_dir(&self.dir)
            .env("BEAMHOP_DATA_DIR", self.dir.join("data")).env("BEAMHOP_PUBLIC_URL", self.http("")).env("BEAMHOP_OWNERS", pk(&self.owner))
            .envs(self.env.iter().cloned()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()));
        c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
    }

    // plain HTTP/1.1, so tests see exactly what's on the wire
    pub async fn request(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let mut h = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: {}\r\n", self.port, body.len());
        for (k, v) in headers {
            h += &format!("{k}: {v}\r\n");
        }
        s.write_all((h + "\r\n").as_bytes()).await.unwrap();
        let _ = s.write_all(body).await;
        let mut b = Vec::new();
        let _ = s.read_to_end(&mut b).await;
        let at = b.windows(4).position(|w| w == b"\r\n\r\n").expect("a response");
        let head = String::from_utf8_lossy(&b[..at]).into_owned();
        let mut body = b[at + 4..].to_vec();
        if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            body = unchunk(&body);
        }
        Reply { status: head[9..12].parse().unwrap(), head, body }
    }
    pub async fn get(&self, path: &str) -> Reply {
        self.request("GET", path, &[], b"").await
    }
    /// NIP-98 signed JSON request.
    pub async fn api(&self, k: &Keypair, method: &str, path: &str, body: Value) -> Reply {
        let b = if body.is_null() { String::new() } else { body.to_string() };
        let a = nip98(k, &self.http(path), method, b.as_bytes());
        self.request(method, path, &[("Authorization", &a), ("Content-Type", "application/json")], b.as_bytes()).await
    }
    pub async fn settings(&self, patch: Value) {
        let r = self.api(&self.owner, "PATCH", "/admin/api/settings", patch).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }
}
pub fn nip98(k: &Keypair, url: &str, method: &str, body: &[u8]) -> String {
    use base64::Engine;
    let e = event(k, 27235, now(), &[&["u", url], &["method", method], &["payload", &hex(&beamhop::util::sha256(body))], &["n", &hex(&beamhop::util::random::<8>())]], "");
    format!("Nostr {}", base64::engine::general_purpose::STANDARD.encode(e.to_string()))
}
fn unchunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let n = usize::from_str_radix(std::str::from_utf8(&b[..i]).unwrap().trim(), 16).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&b[i + 2..i + 2 + n]);
        b = &b[i + 4 + n..];
    }
    out
}
impl Drop for Relay {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub struct Reply {
    pub status: u16,
    pub head: String,
    pub body: Vec<u8>,
}
impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| panic!("not JSON ({}): {}", self.status, self.text()))
    }
    pub fn header(&self, n: &str) -> Option<&str> {
        self.head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|h| h.0.eq_ignore_ascii_case(n)).map(|h| h.1.trim())
    }
}

pub fn event(k: &Keypair, kind: u16, at: u64, tags: &[&[&str]], content: &str) -> Value {
    let mut t = Tags::default();
    for x in tags {
        t.push(*x);
    }
    let e = Ev::sign(k, kind, at, t, content.into());
    let p = e.pack(0).unwrap();
    serde_json::from_slice(p.view().json()).unwrap()
}
pub fn note(k: &Keypair, content: &str) -> Value {
    event(k, 1, now(), &[], content)
}

pub struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub challenge: String,
    pub url: String,
}
impl Client {
    pub async fn send(&mut self, v: Value) {
        self.raw(&v.to_string()).await
    }
    pub async fn raw(&mut self, s: &str) {
        self.ws.send(Message::text(s)).await.unwrap()
    }
    pub async fn next(&mut self) -> Option<Message> {
        tokio::time::timeout(Duration::from_secs(10), self.ws.next()).await.expect("no message within 10 s")?.ok()
    }
    pub async fn recv(&mut self) -> Value {
        loop {
            match self.next().await {
                Some(Message::Text(t)) => return serde_json::from_str(&t).unwrap(),
                Some(Message::Close(c)) => panic!("closed: {c:?}"),
                Some(_) => {}
                None => panic!("connection ended"),
            }
        }
    }
    /// Nothing arrives for a moment.
    pub async fn silent(&mut self) {
        if let Ok(m) = tokio::time::timeout(Duration::from_millis(250), self.ws.next()).await {
            panic!("unexpected {m:?}");
        }
    }
    /// Publishes and returns (accepted, message); other messages meanwhile are skipped.
    pub async fn publish(&mut self, e: &Value) -> (bool, String) {
        self.send(json!(["EVENT", e])).await;
        self.ok(e).await
    }
    pub async fn ok(&mut self, e: &Value) -> (bool, String) {
        loop {
            let m = self.recv().await;
            if m[0] == "OK" && m[1] == e["id"] {
                return (m[2].as_bool().unwrap(), m[3].as_str().unwrap().into());
            }
            assert_ne!(m[0], "NOTICE", "{m}");
        }
    }
    pub async fn accept(&mut self, e: &Value) {
        let r = self.publish(e).await;
        assert_eq!(r, (true, String::new()), "{e}");
    }
    /// Publishes, expecting a refusal starting with `why`.
    pub async fn refuse(&mut self, e: &Value, why: &str) {
        let r = self.publish(e).await;
        assert!(!r.0 && r.1.starts_with(why), "expected {why}, got {r:?}");
    }
    /// Stored events of a REQ, which stays open.
    pub async fn open(&mut self, id: &str, filters: Value) -> Vec<Value> {
        let mut m = vec![json!("REQ"), json!(id)];
        m.extend(filters.as_array().unwrap().iter().cloned());
        self.send(Value::Array(m)).await;
        let mut out = Vec::new();
        loop {
            let m = self.recv().await;
            match m[0].as_str().unwrap() {
                "EVENT" if m[1] == id => out.push(m[2].clone()),
                "EOSE" if m[1] == id => return out,
                "CLOSED" => panic!("{m}"),
                _ => {}
            }
        }
    }
    pub async fn query(&mut self, filters: Value) -> Vec<Value> {
        let r = self.open("q", filters).await;
        self.send(json!(["CLOSE", "q"])).await;
        r
    }
    pub async fn contents(&mut self, filters: Value) -> Vec<String> {
        self.query(filters).await.iter().map(|e| e["content"].as_str().unwrap().into()).collect()
    }
    pub async fn count(&mut self, filter: Value) -> Value {
        self.send(json!(["COUNT", "c", filter])).await;
        let m = self.recv().await;
        if m[0] == "COUNT" { m[2]["count"].clone() } else { m[2].clone() }
    }
    pub async fn auth(&mut self, k: &Keypair) {
        let e = event(k, 22242, now(), &[&["relay", &self.url.clone()], &["challenge", &self.challenge.clone()]], "");
        self.send(json!(["AUTH", e])).await;
        assert_eq!(self.ok(&e).await, (true, String::new()));
    }
}
