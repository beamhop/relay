//! HTTP on the relay's one port: WebSocket upgrades, the information document, probes, invites, and the routes of
//! the media server and admin panel.
use crate::app::{App, SOFTWARE, VERSION};
use crate::event::Ev;
use crate::hub::Conn;
use crate::settings::AccessMode;
use crate::util::{Key32, canonical, hex, ip_bytes, now, parse_pubkey, sha256};
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

pub type Body = UnsyncBoxBody<Bytes, std::io::Error>;
pub type Resp = Response<Body>;

pub struct Req {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub headers: HeaderMap,
    /// None once taken
    pub body: Option<Incoming>,
    pub ip: IpAddr,
    /// the socket peer is this machine and no proxy headers are present
    pub local: bool,
}
impl Req {
    pub fn header(&self, n: impl AsRef<str>) -> Option<&str> {
        self.headers.get(n.as_ref())?.to_str().ok()
    }
    pub async fn read(&mut self, max: usize) -> Result<Bytes, Resp> {
        match self.body.take() {
            Some(b) => read_body(b, max).await,
            None => Ok(Bytes::new()),
        }
    }
    pub fn param(&self, name: &str) -> Option<String> {
        form(&self.query).into_iter().find(|p| p.0 == name).map(|p| p.1)
    }
    pub fn param_as<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        self.param(name)?.parse().ok()
    }
}
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let h = |c: u8| (c as char).to_digit(16);
        if let (b'%', Some(Some(a)), Some(Some(c))) = (b[i], b.get(i + 1).map(|c| h(*c)), b.get(i + 2).map(|c| h(*c))) {
            out.push((a * 16 + c) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
pub fn form(q: &str) -> Vec<(String, String)> {
    q.split('&').filter(|p| !p.is_empty()).map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (unescape(&k.replace('+', " ")), unescape(&v.replace('+', " ")))
    }).collect()
}

pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).map_err(|e: Infallible| match e {}).boxed_unsync()
}
pub fn reply(status: u16, kind: &'static str, b: impl Into<Bytes>) -> Resp {
    let mut r = Response::new(full(b));
    *r.status_mut() = StatusCode::from_u16(status).unwrap();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    r.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}
pub fn json_reply(status: u16, v: &Value) -> Resp {
    reply(status, "application/json", v.to_string())
}
pub fn empty(status: u16) -> Resp {
    let mut r = Response::new(full(Bytes::new()));
    *r.status_mut() = StatusCode::from_u16(status).unwrap();
    r
}
pub fn with(mut r: Resp, h: &[(&'static str, &str)]) -> Resp {
    for (k, v) in h {
        if let Ok(v) = HeaderValue::from_str(v) {
            r.headers_mut().insert(HeaderName::from_static(k), v);
        }
    }
    r
}
fn cors(r: Resp) -> Resp {
    with(r, &[("access-control-allow-origin", "*"), ("access-control-allow-headers", "Authorization, Content-Type, *"), ("access-control-allow-methods", "GET, POST, OPTIONS")])
}
/// Reads a body of at most `max` bytes.
pub async fn read_body(b: Incoming, max: usize) -> Result<Bytes, Resp> {
    let read = http_body_util::Limited::new(b, max).collect();
    match tokio::time::timeout(Duration::from_secs(60), read).await {
        Ok(Ok(c)) => Ok(c.to_bytes()),
        Ok(Err(e)) if e.is::<http_body_util::LengthLimitError>() => Err(json_reply(413, &json!({ "error": "body too large" }))),
        Ok(Err(_)) => Err(json_reply(400, &json!({ "error": "could not read the body" }))),
        Err(_) => Err(json_reply(408, &json!({ "error": "body took too long" }))),
    }
}
pub fn escape(s: &str) -> String {
    s.chars().map(|c| if matches!(c, '&' | '<' | '>' | '"' | '\'') { format!("&#{};", c as u32) } else { c.to_string() }).collect()
}

/// NIP-98: signed HTTP requests. Each token works once.
#[derive(Default)]
pub struct Tokens(Mutex<HashMap<Key32, u64>>);
static USED: std::sync::LazyLock<Tokens> = std::sync::LazyLock::new(Tokens::default);

pub fn nip98(app: &App, r: &Req, body: &[u8]) -> Option<Result<Key32, String>> {
    let v = r.header("authorization")?;
    let b64 = v.strip_prefix("Nostr ").or_else(|| v.strip_prefix("nostr "))?;
    Some((|| {
        let raw = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| "malformed authorization header")?;
        let ev = std::str::from_utf8(&raw).ok().and_then(|s| Ev::parse(s).ok()).ok_or("malformed authorization event")?;
        let q = if r.query.is_empty() { String::new() } else { format!("?{}", r.query) };
        let url = format!("{}{}{q}", app.cfg().url(), r.path);
        check_nip98(&ev, &url, r.method.as_str(), Some(body))?;
        Ok(ev.pubkey)
    })())
}
pub fn check_nip98(ev: &Ev, url: &str, method: &str, body: Option<&[u8]>) -> Result<(), String> {
    if ev.kind != 27235 {
        return Err("authorization event must be kind 27235".into());
    }
    if ev.created_at.abs_diff(now()) > 60 {
        return Err("authorization event is too old or too new; check your clock".into());
    }
    if ev.tags.find("u").map(|u| u.trim_end_matches('/')) != Some(url.trim_end_matches('/')) {
        return Err(format!("authorization event is for another URL (expected {url})"));
    }
    if !ev.tags.find("method").is_some_and(|m| m.eq_ignore_ascii_case(method)) {
        return Err("authorization event is for another method".into());
    }
    if let (Some(p), Some(b)) = (ev.tags.find("payload"), body) {
        if p != hex(&sha256(b)) {
            return Err("authorization event is for another body".into());
        }
    } else if body.is_some_and(|b| !b.is_empty()) {
        return Err("authorization event needs a payload tag".into());
    }
    if ev.compute_id() != ev.id || !ev.verify_sig() {
        return Err("bad authorization signature".into());
    }
    let mut u = USED.0.lock();
    let t = now();
    u.retain(|_, at| *at + 150 > t);
    if u.insert(ev.id, t).is_some() {
        return Err("authorization event was already used".into());
    }
    Ok(())
}

// ------------------------------------------------------------------ server

pub fn listen(host: &str, port: u16) -> Result<TcpListener, String> {
    let addr: SocketAddr = if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
        .parse().map_err(|_| format!("bad listen address {host}:{port}"))?;
    (|| {
        let s = socket2::Socket::new(socket2::Domain::for_address(addr), socket2::Type::STREAM, None)?;
        s.set_reuse_address(true)?;
        s.set_nonblocking(true)?;
        s.bind(&addr.into())?;
        s.listen(4096)?;
        TcpListener::from_std(s.into())
    })().map_err(|e: std::io::Error| format!("cannot listen on {addr}: {e}"))
}

/// Requests being answered, for a graceful stop.
pub static ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// Counts down on drop: hyper drops the handler when the client goes away.
struct Active;
impl Active {
    fn new() -> Active {
        ACTIVE.fetch_add(1, Relaxed);
        Active
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Relaxed);
    }
}

pub async fn run(app: Arc<App>, l: TcpListener) {
    loop {
        let (io, peer) = match l.accept().await {
            Ok(c) => c,
            Err(e) => {
                crate::log::warn("http", &format!("accept failed: {e}"));
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let app = app.clone();
        let _ = io.set_nodelay(true);
        let svc = hyper::service::service_fn(move |r| {
            let app = app.clone();
            async move {
                let _active = Active::new();
                Ok::<_, Infallible>(handle(app, r, peer.ip()).await)
            }
        });
        let c = hyper::server::conn::http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(20))
            .max_buf_size(32 << 10)
            .serve_connection(TokioIo::new(io), svc)
            .with_upgrades();
        tokio::spawn(async move {
            let _ = c.await;
        });
    }
}

fn client_ip(app: &App, h: &HeaderMap, peer: IpAddr) -> (IpAddr, bool) {
    let peer = canonical(peer);
    let forwarded = h.contains_key("x-forwarded-for") || h.contains_key("x-real-ip") || h.contains_key("forwarded");
    let local = peer.is_loopback() && !forwarded && !app.cfg().trust_proxy;
    if !app.cfg().trust_proxy || !app.cfg().trusted_proxies.iter().any(|n| n.contains(&peer)) {
        return (peer, local);
    }
    // the rightmost entry is the one our proxy appended; the rest is whatever the client claims
    let name = app.cfg().proxy_ip_header.to_ascii_lowercase();
    let last = h.get_all(&name).iter().next_back().and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit(',').next());
    let ip = last.or_else(|| if h.contains_key(&name) { None } else { h.get("x-real-ip")?.to_str().ok() }).and_then(|v| v.trim().parse().ok());
    (ip.map_or(peer, canonical), local)
}

/// A NIP-86 request, which only goes to one address. The type alone proves nothing: anyone can send it with anything.
fn is_rpc(method: &Method, path: &str, h: &HeaderMap) -> bool {
    method == Method::POST && path == "/" && !h.contains_key(header::UPGRADE) && h.get(header::CONTENT_TYPE).is_some_and(|c| c.as_bytes().starts_with(b"application/nostr+json+rpc"))
}

async fn handle(app: Arc<App>, mut r: Request<Incoming>, peer: IpAddr) -> Resp {
    let (ip, local) = client_ip(&app, r.headers(), peer);
    let path = r.uri().path().to_string();
    let probe = path.starts_with("/health") || path == "/metrics";
    let admin = path == "/admin" || path.starts_with("/admin/") || path == "/mcp" || path.starts_with("/oauth/") || is_rpc(r.method(), &path, r.headers());
    if app.stopping.load(Relaxed) && !probe {
        return with(reply(503, "text/plain", "shutting down"), &[("retry-after", "5")]);
    }
    if !probe && !admin {
        // the panel stays reachable, so a rule that blocks its author can be lifted
        if let Some(why) = app.ip_rules.load().blocked(ip) {
            return reply(403, "text/plain; charset=utf-8", format!("blocked: {why}"));
        }
    }
    if r.headers().get(header::UPGRADE).is_some_and(|u| u.as_bytes().eq_ignore_ascii_case(b"websocket")) {
        return upgrade(app, &mut r, ip);
    }
    let (p, body) = r.into_parts();
    let head = p.method == Method::HEAD;
    let req = Req { method: p.method, path, query: p.uri.query().unwrap_or("").into(), headers: p.headers, body: Some(body), ip, local };
    let mut resp = route(app, req).await;
    if head {
        // hyper derives the length from the body, which HEAD must not send
        let size = hyper::body::Body::size_hint(resp.body()).exact();
        if let (Some(n), false) = (size, resp.headers().contains_key(header::CONTENT_LENGTH)) {
            resp.headers_mut().insert(header::CONTENT_LENGTH, n.into());
        }
        *resp.body_mut() = full(Bytes::new());
    }
    resp
}

fn upgrade(app: Arc<App>, r: &mut Request<Incoming>, ip: IpAddr) -> Resp {
    let h = r.headers();
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).unwrap_or("");
    let key = get("sec-websocket-key").to_string();
    if r.method() != Method::GET || r.uri().path() != "/" || key.len() != 24 {
        return reply(400, "text/plain", "bad WebSocket request");
    }
    if get("sec-websocket-version") != "13" {
        return with(reply(426, "text/plain", "WebSocket version 13 required"), &[("sec-websocket-version", "13")]);
    }
    let trusted = app.ip_rules.load().allowed(ip);
    let conn = Arc::new(Conn::new(app.hub.next_id(), ip, get("user-agent"), trusted));
    let s = app.settings();
    if !app.hub.admit(&conn, s.limits.connections_per_ip, s.limits.max_connections) {
        app.metrics.rejected(None, "rate-limited: too many connections");
        return with(reply(429, "text/plain", "too many connections"), &[("retry-after", "30")]);
    }
    app.metrics.connected(app.geo.key(ip));
    let up = hyper::upgrade::on(r);
    tokio::spawn(async move {
        let io = match tokio::time::timeout(Duration::from_secs(20), up).await {
            Ok(Ok(u)) => u.downcast::<TokioIo<TcpStream>>().ok(),
            _ => None,
        };
        match io {
            // boxed on its own task, so the HTTP machinery is freed for the connection's lifetime
            Some(p) => {
                let early = if p.read_buf.is_empty() { Vec::new() } else { p.read_buf.to_vec() };
                tokio::spawn(crate::conn::serve(app, conn, p.io.into_inner(), early));
            }
            None => app.hub.leave(&conn),
        }
    });
    with(empty(101), &[("upgrade", "websocket"), ("connection", "Upgrade"), ("sec-websocket-accept", &crate::ws::accept_key(&key))])
}

async fn route(app: Arc<App>, r: Req) -> Resp {
    let get = r.method == Method::GET || r.method == Method::HEAD;
    let path = r.path.clone();
    match path.as_str() {
        "/" => {
            if r.method == Method::OPTIONS {
                return cors(empty(204));
            }
            if is_rpc(&r.method, &r.path, &r.headers) && app.cfg().admin {
                return cors(crate::admin::nip86(app, r).await);
            }
            if !get {
                return reply(405, "text/plain", "method not allowed");
            }
            if r.header("accept").is_some_and(|a| a.contains("application/nostr+json")) {
                return cors(reply(200, "application/nostr+json; charset=utf-8", nip11(&app).to_string()));
            }
            landing(&app)
        }
        "/health" if get => {
            let (a, t0) = (app.clone(), std::time::Instant::now());
            let ok = tokio::time::timeout(Duration::from_secs(2), app.pool.call(move || a.store.read().and_then(|t| a.store.last_evid(&t)).is_ok())).await;
            let ok = matches!(ok, Ok(Some(true))) && !app.stopping.load(Relaxed);
            let status = if app.stopping.load(Relaxed) { "stopping" } else if ok { "ok" } else { "database unavailable" };
            json_reply(if ok { 200 } else { 503 }, &json!({ "status": status, "version": VERSION, "uptimeSec": app.metrics.started.elapsed().as_secs(), "dbMs": t0.elapsed().as_millis() as u64 }))
        }
        "/health/live" if get => json_reply(200, &json!({ "status": "ok" })),
        "/metrics" if get && app.cfg().prometheus => prometheus(&app, &r),
        "/.well-known/nostr.json" => {
            if r.method == Method::OPTIONS { cors(empty(204)) } else { cors(nip05(&app, &r)) }
        }
        "/favicon.ico" => reply(404, "text/plain", ""),
        "/invite/redeem" => match r.method {
            Method::POST => cors(redeem(app, r).await),
            Method::OPTIONS => cors(empty(204)),
            _ => reply(405, "text/plain", "method not allowed"),
        },
        p if p.starts_with("/invite/") && get => invite_page(&app, &unescape(&p[8..])),
        p if (p == "/admin" || p.starts_with("/admin/")) && app.cfg().admin => crate::admin::route(app, r).await,
        "/mcp" | "/mcp/" if app.cfg().admin => crate::admin::mcp(app, r).await,
        p if app.cfg().admin && (p.starts_with("/oauth/") || p.starts_with("/.well-known/oauth-")) => crate::admin::oauth(app, r).await,
        p if p.starts_with("/plugins/") => crate::plugins::route(app, r).await,
        _ if app.cfg().blossom.enabled => crate::blossom::route(app, r).await,
        _ => reply(404, "text/plain", "not found"),
    }
}

pub fn nips(app: &App) -> Vec<u16> {
    let s = app.settings();
    [1, 4, 5, 9, 11, 13, 17, 29, 40, 42, 45, 50, 56, 59, 62, 70, 77, 86, 98].into_iter()
        .filter(|n| match n { 5 => s.nip05.enabled, 29 => s.groups.enabled, 50 => s.search.enabled, 86 | 98 => app.cfg().admin, _ => true })
        .collect()
}
pub fn nip11(app: &App) -> Value {
    let s = app.settings();
    let (i, l, a) = (&s.info, &s.limits, &s.access);
    let mut d = json!({
        "name": i.name, "description": i.description, "supported_nips": nips(app), "software": SOFTWARE, "version": VERSION, "self": hex(&app.pubkey),
        "limitation": {
            "max_message_length": l.max_message_bytes, "max_subscriptions": l.max_subscriptions, "max_filters": l.max_filters, "max_limit": l.max_limit,
            "default_limit": l.default_limit, "max_subid_length": 64, "max_event_tags": l.max_event_tags, "max_content_length": l.max_content_length,
            "min_pow_difficulty": l.min_pow_difficulty, "auth_required": a.mode == AccessMode::AuthRequired || (a.auth_for_read && a.auth_for_write),
            "payment_required": false, "restricted_writes": a.mode != AccessMode::Public || a.auth_for_write, "created_at_upper_limit": l.created_at_upper_sec,
        },
    });
    if l.created_at_lower_sec > 0 {
        d["limitation"]["created_at_lower_limit"] = l.created_at_lower_sec.into();
    }
    if let Some(p) = parse_pubkey(&i.pubkey) {
        d["pubkey"] = hex(&p).into();
    }
    for (k, v) in [("contact", &i.contact), ("icon", &i.icon), ("banner", &i.banner), ("posting_policy", &i.posting_policy), ("terms_of_service", &i.terms_of_service)] {
        if !v.is_empty() {
            d[k] = v.as_str().into();
        }
    }
    d
}

fn host_of(s: &str) -> String {
    let s = s.split_once("://").map_or(s, |x| x.1);
    let s = s.split('/').next().unwrap_or("");
    let s = if s.starts_with('[') { s.split(']').next().unwrap_or("").trim_start_matches('[') } else { s.split(':').next().unwrap_or("") };
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}
fn nip05(app: &App, r: &Req) -> Resp {
    let s = app.settings();
    let no = |m: &str| json_reply(404, &json!({ "error": m }));
    if !s.nip05.enabled {
        return no("NIP-05 disabled");
    }
    let domain = host_of(&s.nip05.domain);
    if !domain.is_empty() {
        let ok = [domain, host_of(&app.cfg().url())];
        let hosts = [r.header("host"), r.header("x-forwarded-host").and_then(|h| h.split(',').next())];
        if !hosts.iter().flatten().any(|h| ok.contains(&host_of(h))) {
            return no("NIP-05 is not served for this host");
        }
    }
    let name = r.param("name").unwrap_or_default().to_lowercase();
    let mut names = serde_json::Map::new();
    if let (true, Some(p)) = (name.is_empty() || name == "_", parse_pubkey(&s.info.pubkey)) {
        names.insert("_".into(), hex(&p).into());
    }
    if let Some(p) = Some(&name).filter(|n| !n.is_empty() && *n != "_").and_then(|n| app.users.by_nip05(n)) {
        names.insert(name, hex(&p).into());
    }
    let mut urls = vec![app.cfg().ws_url()];
    urls.extend(s.nip05.relays.iter().filter(|u| **u != urls[0]).cloned().collect::<Vec<_>>());
    let relays: serde_json::Map<_, _> = names.values().map(|p| (p.as_str().unwrap().to_string(), json!(urls))).collect();
    json_reply(200, &json!({ "names": names, "relays": relays }))
}

fn prometheus(app: &App, r: &Req) -> Resp {
    let ok = match &app.cfg().metrics_token {
        Some(t) => r.header("authorization").and_then(|a| a.strip_prefix("Bearer ")).is_some_and(|a| crate::util::ct_eq(a.as_bytes(), t.as_bytes())),
        None => r.local,
    };
    if !ok {
        return with(reply(401, "text/plain", "unauthorized"), &[("www-authenticate", "Bearer")]);
    }
    use std::fmt::Write;
    let t = app.metrics.c.totals();
    let (rss, anon) = crate::metrics::memory();
    let mut o = String::new();
    let mut m = |name: &str, kind: &str, help: &str, v: f64| {
        let _ = writeln!(o, "# HELP beamhop_{name} {help}\n# TYPE beamhop_{name} {kind}\nbeamhop_{name} {v}");
    };
    m("connections", "gauge", "Open WebSocket connections", app.hub.conns.read().len() as f64);
    m("subscriptions", "gauge", "Open subscriptions", app.hub.subs.load(Relaxed) as f64);
    m("events_stored", "gauge", "Events in the database", app.store.len() as f64);
    m("db_bytes", "gauge", "Database size on disk", app.store.size_bytes() as f64);
    m("write_queue", "gauge", "Writes waiting for the next commit", app.writer.queued() as f64);
    m("memory_rss_bytes", "gauge", "Resident memory, including cached database pages", rss as f64);
    m("memory_private_bytes", "gauge", "Resident memory excluding file-backed pages", anon as f64);
    m("cpu_seconds_total", "counter", "CPU time used", crate::metrics::cpu_seconds());
    m("connects_total", "counter", "WebSocket connections accepted", t.connects as f64);
    m("events_in_total", "counter", "Events accepted", t.events_in as f64);
    m("events_out_total", "counter", "Events sent to clients", t.events_out as f64);
    m("requests_total", "counter", "REQ and COUNT messages", t.reqs as f64);
    m("rejected_total", "counter", "Events and messages refused", t.rejected as f64);
    m("bytes_in_total", "counter", "WebSocket bytes received", t.bytes_in as f64);
    m("bytes_out_total", "counter", "WebSocket bytes sent", t.bytes_out as f64);
    m("blobs_uploaded_total", "counter", "Media files stored", t.blobs_uploaded as f64);
    m("blob_bytes_served_total", "counter", "Media bytes sent", t.blob_bytes_served as f64);
    let _ = writeln!(o, "# HELP beamhop_query_seconds Time from REQ to EOSE\n# TYPE beamhop_query_seconds histogram");
    let mut n = 0;
    for (b, c) in app.metrics.latency_buckets() {
        n += c;
        let le = if b == u64::MAX { "+Inf".into() } else { (b as f64 / 1e6).to_string() };
        let _ = writeln!(o, "beamhop_query_seconds_bucket{{le=\"{le}\"}} {n}");
    }
    let _ = writeln!(o, "beamhop_query_seconds_count {n}");
    reply(200, "text/plain; version=0.0.4", o)
}

const STYLE: &str = "body{font:16px/1.6 system-ui,sans-serif;max-width:34rem;margin:12vh auto;padding:0 1.25rem;color:#16181d;background:#fafaf8}h1{font-size:1.75rem;line-height:1.2;margin:0 0 .5rem}code{background:#0001;padding:.15rem .4rem;border-radius:4px;word-break:break-all}a{color:inherit}img{width:64px;height:64px;border-radius:12px;object-fit:cover}button{font:inherit;padding:.6rem 1.1rem;border:0;border-radius:8px;background:#16181d;color:#fff;cursor:pointer}button:disabled{opacity:.5}@media(prefers-color-scheme:dark){body{color:#e9e9e6;background:#14161a}code{background:#fff2}button{background:#e9e9e6;color:#14161a}}";

fn page(title: &str, body: &str, script: &str) -> Resp {
    let hash = base64::engine::general_purpose::STANDARD.encode(sha256(script.as_bytes()));
    let csp = format!("default-src 'none'; img-src https: http: data:; style-src 'unsafe-inline'; script-src 'sha256-{hash}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'");
    let s = if script.is_empty() { String::new() } else { format!("<script>{script}</script>") };
    let html = format!("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title><style>{STYLE}</style></head><body>{body}{s}</body></html>");
    with(reply(200, "text/html; charset=utf-8", html), &[("content-security-policy", &csp), ("referrer-policy", "no-referrer")])
}
fn landing(app: &App) -> Resp {
    let s = app.settings();
    let i = &s.info;
    let mut b = String::new();
    if !i.icon.is_empty() {
        b += &format!("<img src=\"{}\" alt=\"\">", escape(&i.icon));
    }
    b += &format!("<h1>{}</h1><p>{}</p><p>Add this relay to your Nostr client:<br><code>{}</code></p>", escape(&i.name), escape(&i.description), escape(&app.cfg().ws_url()));
    let mut links = vec![];
    if !i.posting_policy.is_empty() {
        links.push(format!("<a href=\"{}\">Posting policy</a>", escape(&i.posting_policy)));
    }
    if !i.terms_of_service.is_empty() {
        links.push(format!("<a href=\"{}\">Terms of service</a>", escape(&i.terms_of_service)));
    }
    if !links.is_empty() {
        b += &format!("<p>{}</p>", links.join(" · "));
    }
    page(&escape(&i.name), &b, "")
}

// ------------------------------------------------------------------ invites

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    pub code: String,
    pub created_by: String,
    pub created_at: u64,
    pub max_uses: u32,
    pub uses: u32,
    pub expires_at: Option<u64>,
    pub note: String,
}

async fn redeem(app: Arc<App>, mut r: Req) -> Resp {
    let no = |c: u16, m: &str| json_reply(c, &json!({ "ok": false, "error": m }));
    if !app.rate.take(app.rate.key("redeem", &[&ip_bytes(crate::util::ip_key(r.ip))]), 20.0, 20.0, 1.0) {
        return no(429, "rate-limited: too many attempts");
    }
    let bytes = match r.read(4096).await {
        Ok(b) => b,
        Err(e) => return e,
    };
    let pk = match nip98(&app, &r, &bytes) {
        Some(Ok(p)) => p,
        Some(Err(e)) => return no(401, &e),
        None => return no(401, "authorization required"),
    };
    let Some(code) = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v["code"].as_str().map(String::from)).filter(|c| !c.is_empty() && c.len() <= 256) else {
        return no(400, "missing invite code");
    };
    if app.users.get(&pk).is_some_and(|u| u.denied || u.status == crate::users::Status::Banned) {
        return no(403, "pubkey is banned");
    }
    if app.users.is_member(&pk) {
        return json_reply(200, &json!({ "ok": true, "pubkey": hex(&pk), "alreadyMember": true }));
    }
    let a = app.clone();
    let done = app.writer.run(move |w| {
        let Some(mut i) = w.kv_get::<Invite>("invite", &code)? else { return Ok(false) };
        if i.uses >= i.max_uses || i.expires_at.is_some_and(|e| e <= now()) {
            return Ok(false);
        }
        i.uses += 1;
        w.kv_put("invite", &code, &i)?;
        let u = a.users.edit(&pk, |u| {
            u.allowed = true;
            u.invited_by = Some(i.created_by.clone());
        });
        crate::users::persist(w, &pk, &u)?;
        Ok(true)
    });
    match done.await {
        Ok(true) => json_reply(200, &json!({ "ok": true, "pubkey": hex(&pk) })),
        Ok(false) => no(400, "invalid, expired or exhausted invite code"),
        Err(e) => no(503, &e),
    }
}

const INVITE_JS: &str = r#"const code=decodeURIComponent(location.pathname.slice(8)),url=document.body.querySelector("[data-url]").dataset.url,msg=document.getElementById("msg"),btn=document.getElementById("go");const say=t=>{msg.textContent=t};btn.onclick=async()=>{if(!window.nostr)return say("No Nostr browser extension found (for example Alby or nos2x).");btn.disabled=true;try{const body=JSON.stringify({code});const h=[...new Uint8Array(await crypto.subtle.digest("SHA-256",new TextEncoder().encode(body)))].map(b=>b.toString(16).padStart(2,"0")).join("");const ev=await window.nostr.signEvent({kind:27235,created_at:Math.floor(Date.now()/1000),content:"",tags:[["u",url],["method","POST"],["payload",h]]});const r=await(await fetch("/invite/redeem",{method:"POST",headers:{Authorization:"Nostr "+btoa(JSON.stringify(ev)),"Content-Type":"application/json"},body})).json();if(r.ok)say(r.alreadyMember?"You're already a member. You can publish to this relay.":"Welcome! You can now publish to this relay.");else{say("Could not join: "+r.error);btn.disabled=false}}catch(e){say("Could not join: "+(e&&e.message||e));btn.disabled=false}};"#;

fn invite_page(app: &App, code: &str) -> Resp {
    if code.is_empty() || code.len() > 256 {
        return reply(404, "text/plain", "not found");
    }
    let name = escape(&app.settings().info.name);
    let b = format!("<h1>Join {name}</h1><p>You've been invited to publish to <code>{}</code>.</p><p>Invite code: <code>{}</code></p><p><button id=\"go\" data-url=\"{}/invite/redeem\">Join with Nostr extension</button></p><p id=\"msg\" role=\"status\"></p>", escape(&app.cfg().ws_url()), escape(code), escape(&app.cfg().url()));
    with(page(&format!("Join {name}"), &b, INVITE_JS), &[("cache-control", "no-store")])
}
