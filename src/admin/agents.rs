//! Who may use the relay through an agent (MCP): connections made with OAuth, API keys, and the endpoints for both.
//!
//! The relay is its own authorization server. Apps are identified by a metadata document they host, or by registering
//! first; a registration is a signed text the app keeps, so strangers can't fill the database. Approving happens in the
//! panel. Tokens carry the id of their connection and are stored as hashes only.
use super::*;
use crate::blossom::parse_url;
use crate::http::{empty, form};
use crate::util::{ct_eq, ip_bytes, ip_key, now, random, sha256, unhex};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use http_body_util::BodyExt;
use std::time::Duration;

const ACCESS_SEC: u64 = 3600;
/// An app that isn't used this long has to ask again.
const IDLE_SEC: u64 = 60 * 86400;
const CODE_SEC: u64 = 120;
/// An app whose connection broke while it renewed may repeat that with the previous token for a moment.
const GRACE_SEC: u64 = 60;
const MAX_PER_ADMIN: usize = 50;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    pub pubkey: String,
    pub name: String,
    /// "oauth" or "key"
    pub kind: String,
    /// where the browser was sent after approving, or empty
    pub host: String,
    pub client: String,
    pub write: bool,
    pub sensitive: bool,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
    pub last_ip: Option<String>,
    pub expires_at: Option<u64>,
    /// hashes: the key, or access tokens with when they expire
    secrets: Vec<(String, u64)>,
    refresh: Option<String>,
    refresh_before: Option<(String, u64)>,
}
impl Agent {
    fn view(&self) -> Value {
        json!({
            "id": self.id, "pubkey": self.pubkey, "name": self.name, "kind": self.kind, "host": self.host, "write": self.write, "sensitive": self.sensitive,
            "createdAt": self.created_at, "lastUsedAt": self.last_used_at, "lastIp": self.last_ip, "expiresAt": self.expires_at,
        })
    }
    fn scope(&self) -> &'static str {
        match (self.write, self.sensitive) { (_, true) => "read write sensitive", (true, _) => "read write", _ => "read" }
    }
}
/// An approved request, waiting for the app to fetch its tokens.
pub struct Code {
    agent: Agent,
    redirect: String,
    challenge: String,
    until: u64,
}
struct Client {
    name: String,
    redirects: Vec<String>,
}

fn hash(s: &str) -> String {
    hex(&sha256(s.as_bytes()))
}
fn token(kind: &str, id: &str) -> String {
    format!("{kind}_{id}_{}", hex(&random::<32>()))
}
/// The connection a token of this kind belongs to; whether the token is valid is another matter.
fn id_of<'a>(t: &'a str, kinds: &[&str]) -> Option<&'a str> {
    let (k, rest) = t.split_once('_')?;
    kinds.contains(&k).then(|| rest.split_once('_').map(|r| r.0)).flatten()
}
pub fn enabled(app: &App, pk: &Key32) -> bool {
    app.users.get(pk).is_some_and(|u| u.mcp)
}
fn endpoint(app: &App) -> String {
    format!("{}/mcp", app.cfg().url())
}

async fn save(app: &App, a: Agent) -> Result<(), String> {
    app.admin.agents.write().insert(a.id.clone(), a.clone());
    app.writer.run(move |w| w.kv_put("agent", &a.id, &a)).await
}
/// Ends connections; their tokens stop working at once.
pub async fn end(app: &App, pick: impl Fn(&Agent) -> bool) -> Result<usize, String> {
    let ids: Vec<String> = {
        let mut m = app.admin.agents.write();
        let ids: Vec<String> = m.values().filter(|a| pick(a)).map(|a| a.id.clone()).collect();
        ids.iter().for_each(|i| drop(m.remove(i)));
        ids
    };
    // approved, but not fetched yet
    app.admin.codes.lock().retain(|_, c| !pick(&c.agent));
    let n = ids.len();
    if n > 0 {
        app.writer.run(move |w| ids.iter().try_for_each(|i| w.kv_del("agent", i).map(|_| ()))).await?;
    }
    Ok(n)
}
pub fn sweep(app: &Arc<App>) {
    let t = now();
    app.admin.codes.lock().retain(|_, c| c.until > t);
    let old = move |a: &Agent| a.expires_at.is_some_and(|e| e <= t);
    if app.admin.agents.read().values().any(old) {
        let app = app.clone();
        tokio::spawn(async move { end(&app, old).await });
    }
}

/// The caller of /mcp. The answer says where to sign in otherwise.
pub fn identify(app: &App, r: &Req) -> Result<Me, Resp> {
    let given = r.header("authorization").and_then(|a| a.split_once(' ')).filter(|a| a.0.eq_ignore_ascii_case("bearer")).map(|a| a.1.trim()).or(r.header("x-api-key"));
    let deny = |why: &str| {
        let base = app.cfg().url();
        let err = if why.is_empty() { String::new() } else { format!(", error=\"invalid_token\", error_description=\"{why}\"") };
        let b = json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32600, "message": if why.is_empty() { "sign in first" } else { why } } });
        with(json_reply(401, &b), &[("www-authenticate", &format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"{err}"))])
    };
    let Some(t) = given else { return Err(deny("")) };
    let found = (|| {
        let h = hash(t);
        let now = now();
        let mut m = app.admin.agents.write();
        let a = m.get_mut(id_of(t, &["bhk", "bha"])?)?;
        if a.expires_at.is_some_and(|e| e <= now) || !a.secrets.iter().any(|s| s.1 > now && ct_eq(s.0.as_bytes(), h.as_bytes())) {
            return None;
        }
        let pk = unhex::<32>(&a.pubkey)?;
        let role = app.users.role(&pk).filter(|_| !auth::banned(app, &pk) && enabled(app, &pk))?;
        if a.last_used_at.is_none_or(|l| now > l + 60) {
            a.last_used_at = Some(now);
            a.last_ip = Some(r.ip.to_string());
            let a = a.clone();
            // a connection ended meanwhile stays ended
            app.writer.submit(move |w| if w.kv_get::<Value>("agent", &a.id)?.is_some() { w.kv_put("agent", &a.id, &a) } else { Ok(()) }, |_| {});
        }
        Some(Me { pk, role, session: None, ip: r.ip, agent: Some(Via { id: a.id.clone(), name: a.name.clone(), write: a.write, sensitive: a.sensitive }) })
    })();
    match found {
        Some(me) => Ok(me),
        None if auth::limit(app, "mcptoken", &ip_bytes(ip_key(r.ip)), 60.0).is_err() => Err(reply(429, "text/plain", "too many attempts, try again in a minute")),
        None => Err(deny("the token expired or was revoked")),
    }
}

// ------------------------------------------------------------------ apps

/// Where an app may have the browser sent: https, this computer, or an address only the app itself opens.
fn good_redirect(u: &str) -> bool {
    if u.len() > 1000 || u.contains('#') || u.bytes().any(|b| !b.is_ascii_graphic()) {
        return false;
    }
    match u.split_once(':').map(|s| (s.0.to_ascii_lowercase(), s.1)) {
        Some((s, _)) if s == "https" => parse_url(u).is_some(),
        Some((s, _)) if s == "http" => parse_url(u).is_some_and(|u| loopback(u.host().unwrap_or(""))),
        Some((s, rest)) => {
            rest.starts_with('/') && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
                && !["javascript", "data", "file", "blob", "about", "vbscript", "view-source", "filesystem", "ws", "wss", "ftp"].contains(&s.as_str())
        }
        None => false,
    }
}
fn loopback(h: &str) -> bool {
    matches!(h, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}
/// The same address; apps on this computer may use another port each time.
fn matches(known: &str, asked: &str) -> bool {
    if known == asked {
        return true;
    }
    let (Some(a), Some(b)) = (parse_url(known), parse_url(asked)) else { return false };
    let host = |u: &hyper::Uri| u.host().unwrap_or("").to_string();
    a.scheme_str() == Some("http") && b.scheme_str() == Some("http") && loopback(&host(&a)) && host(&a) == host(&b) && a.path_and_query() == b.path_and_query()
        && !b.authority().is_some_and(|x| x.as_str().contains('@'))
}
fn read_client(v: &Value) -> Result<Client, String> {
    let redirects: Vec<String> = v["redirect_uris"].as_array().into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect();
    if redirects.is_empty() || redirects.len() > 20 || !redirects.iter().all(|u| good_redirect(u)) {
        return Err("redirect_uris must list 1 to 20 https, loopback or app addresses".into());
    }
    let name: String = v["client_name"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(80).collect();
    Ok(Client { name: name.trim().into(), redirects })
}
async fn client(app: &App, id: &str) -> Result<Client, String> {
    if let Some(x) = id.strip_prefix("bhc_") {
        let bad = || "this app has to register with the relay again".to_string();
        let (body, sig) = x.split_once('.').ok_or_else(bad)?;
        if !ct_eq(sig.as_bytes(), auth::mac(app, &format!("client|{body}")).as_bytes()) {
            return Err(bad());
        }
        let b = B64.decode(body).map_err(|_| bad())?;
        return read_client(&serde_json::from_slice(&b).map_err(|_| bad())?);
    }
    let url = parse_url(id).filter(|u| u.scheme_str() == Some("https") && u.path().len() > 1 && id.len() <= 500 && !id.contains(['#', '@'])).ok_or("unknown app")?;
    let req = hyper::Request::builder().uri(url).header("accept", "application/json").header("user-agent", "beamhop").body(crate::http::full("")).map_err(|e| e.to_string())?;
    let o = crate::fetch::FetchOpts { allow_private: false, timeout: Duration::from_secs(8), ports: None };
    let r = crate::fetch::send(req, o).await.map_err(|e| format!("the app's description could not be loaded: {e}"))?;
    if r.status() != 200 {
        return Err(format!("the app's description could not be loaded: {}", r.status().as_u16()));
    }
    let b = tokio::time::timeout(Duration::from_secs(8), http_body_util::Limited::new(r.into_body(), 32 << 10).collect()).await
        .ok().and_then(Result::ok).ok_or("the app's description could not be loaded")?.to_bytes();
    let v: Value = serde_json::from_slice(&b).map_err(|_| "the app's description isn't JSON")?;
    if v["client_id"] != id {
        return Err("the app's description is for another app".into());
    }
    read_client(&v)
}
fn host(u: &str) -> String {
    match parse_url(u) {
        Some(x) if matches!(x.scheme_str(), Some("http" | "https")) => x.host().unwrap_or("").into(),
        _ => format!("{}:", u.split(':').next().unwrap_or("")),
    }
}
async fn asked(app: &App, id: &str, redirect: &str) -> R<Client> {
    let c = client(app, id).await.map_err(bad)?;
    if !good_redirect(redirect) || !c.redirects.iter().any(|k| matches(k, redirect)) {
        return Err(bad("the app asked to be answered at an address it isn't known by"));
    }
    Ok(c)
}

// ------------------------------------------------------------------ OAuth

fn oops(status: u16, code: &str, why: &str) -> Resp {
    json_reply(status, &json!({ "error": code, "error_description": why }))
}
pub fn cors(r: Resp) -> Resp {
    with(r, &[("access-control-allow-origin", "*"), ("access-control-allow-methods", "GET, POST, OPTIONS"), ("access-control-max-age", "86400"), ("access-control-expose-headers", "WWW-Authenticate"),
        ("access-control-allow-headers", "Authorization, Content-Type, Accept, X-API-Key, MCP-Protocol-Version, Mcp-Method, Mcp-Name, Mcp-Session-Id, Last-Event-ID")])
}
/// /oauth/… and /.well-known/oauth-…
pub async fn route(app: Arc<App>, mut r: Req) -> Resp {
    if r.method == Method::OPTIONS {
        return cors(empty(204));
    }
    let base = app.cfg().url();
    let path = r.path.clone();
    let get = r.method == Method::GET || r.method == Method::HEAD;
    let resp = match path.trim_end_matches("/mcp") {
        "/.well-known/oauth-protected-resource" if get => json_reply(200, &json!({
            "resource": endpoint(&app), "authorization_servers": [base], "bearer_methods_supported": ["header"], "resource_name": app.settings().info.name,
        })),
        "/.well-known/oauth-authorization-server" if get => json_reply(200, &json!({
            "issuer": base, "authorization_endpoint": format!("{base}/oauth/authorize"), "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"), "revocation_endpoint": format!("{base}/oauth/revoke"), "response_types_supported": ["code"],
            "response_modes_supported": ["query"], "grant_types_supported": ["authorization_code", "refresh_token"], "token_endpoint_auth_methods_supported": ["none"],
            "revocation_endpoint_auth_methods_supported": ["none"], "code_challenge_methods_supported": ["S256"], "scopes_supported": ["read", "write", "sensitive"],
            "client_id_metadata_document_supported": true, "authorization_response_iss_parameter_supported": true,
        })),
        // asked in the panel, where one is signed in
        "/oauth/authorize" if get => return with(empty(302), &[("location", &format!("/admin/connect?{}", r.query)), ("cache-control", "no-store")]),
        "/oauth/register" | "/oauth/token" | "/oauth/revoke" if r.method == Method::POST => {
            if auth::limit(&app, "oauth", &ip_bytes(ip_key(r.ip)), 60.0).is_err() {
                return cors(with(oops(429, "temporarily_unavailable", "too many requests, try again in a minute"), &[("retry-after", "60")]));
            }
            match r.read(16 << 10).await {
                Err(e) => e,
                Ok(b) if path == "/oauth/register" => register(&app, &b),
                Ok(b) => {
                    let f = form(&String::from_utf8_lossy(&b));
                    if path == "/oauth/token" { tokens(&app, &r, &f).await } else { revoke(&app, field(&f, "token")).await }
                }
            }
        }
        _ => oops(404, "not_found", "no such address"),
    };
    cors(with(resp, &[("cache-control", "no-store")]))
}
fn register(app: &App, b: &[u8]) -> Resp {
    let v: Value = match serde_json::from_slice(b) {
        Ok(v) => v,
        Err(_) => return oops(400, "invalid_client_metadata", "the body must be JSON"),
    };
    match read_client(&v) {
        Err(e) => oops(400, "invalid_redirect_uri", &e),
        Ok(c) => {
            let body = B64.encode(json!({ "client_name": c.name, "redirect_uris": c.redirects }).to_string());
            let sig = auth::mac(app, &format!("client|{body}"));
            json_reply(201, &json!({
                "client_id": format!("bhc_{body}.{sig}"), "client_id_issued_at": now(), "client_name": c.name, "redirect_uris": c.redirects,
                "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none",
            }))
        }
    }
}
fn field<'a>(f: &'a [(String, String)], n: &str) -> &'a str {
    f.iter().find(|p| p.0 == n).map_or("", |p| p.1.as_str())
}
async fn tokens(app: &App, r: &Req, f: &[(String, String)]) -> Resp {
    let get = |n| field(f, n);
    let bad = |why: &str| oops(400, "invalid_grant", why);
    if !matches!(get("resource").trim_end_matches('/'), "" | "/") && ![endpoint(app), app.cfg().url()].iter().any(|u| u.eq_ignore_ascii_case(get("resource").trim_end_matches('/'))) {
        return oops(400, "invalid_target", "this relay only gives access to itself");
    }
    let access = |a: &mut Agent| {
        let t = token("bha", &a.id);
        a.secrets.retain(|s| s.1 > now());
        // several requests may still be under way with the previous one
        if a.secrets.len() > 3 {
            a.secrets.remove(0);
        }
        a.secrets.push((hash(&t), now() + ACCESS_SEC));
        a.expires_at = Some(now() + IDLE_SEC);
        t
    };
    let (a, at, rt) = match get("grant_type") {
        "authorization_code" => {
            // removed whatever comes next: a code works once
            let Some(c) = app.admin.codes.lock().remove(&hash(get("code"))).filter(|c| c.until > now()) else { return bad("the code expired or was already used") };
            if c.agent.client != get("client_id") || c.redirect != get("redirect_uri") {
                return bad("the code belongs to another request");
            }
            if !ct_eq(B64.encode(sha256(get("code_verifier").as_bytes())).as_bytes(), c.challenge.as_bytes()) {
                return bad("code_verifier doesn't match");
            }
            let mut a = c.agent;
            let (at, rt) = (access(&mut a), token("bhr", &a.id));
            a.refresh = Some(hash(&rt));
            a.last_ip = Some(r.ip.to_string());
            (a, at, rt)
        }
        "refresh_token" => {
            let h = hash(get("refresh_token"));
            let expired = || bad("the connection ended; ask for access again");
            let Some(id) = id_of(get("refresh_token"), &["bhr"]) else { return expired() };
            let stolen = {
                let mut m = app.admin.agents.write();
                let Some(a) = m.get_mut(id).filter(|a| a.expires_at.is_none_or(|e| e > now())) else { return expired() };
                if a.client != get("client_id") && !get("client_id").is_empty() {
                    return expired();
                }
                let before = a.refresh_before.as_ref().filter(|b| b.0 == h).map(|b| b.1);
                if a.refresh.as_ref() == Some(&h) || before.is_some_and(|t| now() <= t + GRACE_SEC) {
                    let (at, rt) = (access(a), token("bhr", id));
                    if before.is_none() {
                        a.refresh_before = Some((h, now()));
                    }
                    a.refresh = Some(hash(&rt));
                    Ok((a.clone(), at, rt))
                } else {
                    Err(before.is_some())
                }
            };
            match stolen {
                Ok(x) => x,
                Err(used) => {
                    // a token that was already exchanged is in two hands: neither keeps access
                    if used {
                        let id = id.to_string();
                        let _ = end(app, move |a| a.id == id).await;
                    }
                    return expired();
                }
            }
        }
        _ => return oops(400, "unsupported_grant_type", "use authorization_code or refresh_token"),
    };
    let Some(pk) = unhex::<32>(&a.pubkey).filter(|p| app.users.role(p).is_some() && enabled(app, p) && !auth::banned(app, p)) else {
        return bad("agents aren't turned on for this admin");
    };
    let scope = a.scope();
    if get("grant_type") == "authorization_code" {
        // connecting the same app again replaces its previous connection
        let (id, client, who) = (a.id.clone(), a.client.clone(), hex(&pk));
        let _ = end(app, move |o| o.kind == "oauth" && o.client == client && o.pubkey == who && o.id != id).await;
    }
    if let Err(e) = save(app, a).await {
        return oops(500, "server_error", &e);
    }
    json_reply(200, &json!({ "access_token": at, "token_type": "Bearer", "expires_in": ACCESS_SEC, "refresh_token": rt, "scope": scope }))
}
async fn revoke(app: &App, t: &str) -> Resp {
    let h = hash(t);
    if let Some(id) = id_of(t, &["bha", "bhr"]).map(String::from) {
        let _ = end(app, move |a| a.id == id && (a.refresh.as_ref() == Some(&h) || a.secrets.iter().any(|s| s.0 == h))).await;
    }
    json_reply(200, &json!({}))
}

// ------------------------------------------------------------------ the panel's side

fn with_query(u: &str, q: &[(&str, &str)]) -> String {
    let mut o = u.to_string();
    for (k, v) in q.iter().filter(|p| !p.1.is_empty()) {
        o.push(if o.contains('?') { '&' } else { '?' });
        o += k;
        o.push('=');
        for b in v.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { o.push(b as char) } else { o += &format!("%{b:02X}") }
        }
    }
    o
}
/// Turns agent access on or off for an admin. Off also ends their connections.
pub async fn allow(app: &App, me: &Me, pk: &Key32, on: bool) -> R<()> {
    me.need("admins.manage")?;
    if on && app.users.role(pk).is_none() {
        return Err(bad("only people with a role can use agents"));
    }
    api::change(app, pk, |u| u.mcp = on).await?;
    let ended = if on { 0 } else { end(app, |a| a.pubkey == hex(pk)).await? };
    log(app, me, if on { "agents.allow" } else { "agents.forbid" }, Some(&hex(pk)), json!({ "ended": ended }));
    Ok(())
}

pub async fn handle(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    // an agent must not give itself, or others, more access
    if me.agent.is_some() {
        return Err(forbidden("connections are managed in the panel only", "forbidden"));
    }
    let new = |name: &str, kind: &str| -> R<Agent> {
        let (write, sensitive) = match v["access"].as_str() {
            Some("read") => (false, false),
            Some("write") => (true, v["sensitive"] == true),
            _ => return Err(bad("access must be read or write")),
        };
        if !enabled(app, &me.pk) {
            return Err(forbidden("agents aren't turned on for you; an owner can do that on the Admins page", "agents_off"));
        }
        if app.admin.agents.read().values().filter(|a| a.pubkey == me.hex()).count() >= MAX_PER_ADMIN {
            return Err(bad("you have too many connections; end some first"));
        }
        Ok(Agent {
            id: hex(&random::<8>()), pubkey: me.hex(), name: name.chars().filter(|c| !c.is_control()).take(80).collect(), kind: kind.into(), host: String::new(), client: String::new(), write, sensitive,
            created_at: now(), last_used_at: None, last_ip: None, expires_at: None, secrets: vec![], refresh: None, refresh_before: None,
        })
    };
    match (m, p) {
        ("GET", ["agents"]) => {
            let all = me.can("admins.manage") && r.param("all").as_deref() == Some("true");
            let mut l: Vec<Agent> = app.admin.agents.read().values().filter(|a| all || a.pubkey == me.hex()).cloned().collect();
            l.sort_by_key(|a| std::cmp::Reverse(a.created_at));
            Ok(json!({ "enabled": enabled(app, &me.pk), "url": endpoint(app), "items": l.iter().map(Agent::view).collect::<Vec<_>>() }))
        }
        ("POST", ["agents", "keys"]) => {
            let name = v["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("give the key a name"))?;
            let days = v["expiresDays"].as_u64();
            let mut a = new(name, "key")?;
            auth::fresh(app, me, v).await?;
            let key = token("bhk", &a.id);
            a.expires_at = days.map(|d| now() + d.clamp(1, 3650) * 86400);
            a.secrets = vec![(hash(&key), u64::MAX)];
            let out = a.view();
            log(app, me, "agents.key", Some(&a.id), json!({ "name": a.name, "scope": a.scope(), "expiresAt": a.expires_at }));
            save(app, a).await?;
            Ok(json!({ "key": key, "item": out }))
        }
        ("DELETE", ["agents", id]) => {
            let any = me.can("admins.manage");
            let who = me.hex();
            if end(app, |a| a.id == *id && (any || a.pubkey == who)).await? == 0 {
                return Err(missing("no such connection"));
            }
            log(app, me, "agents.end", Some(id), json!({}));
            Ok(json!({ "ok": true }))
        }
        // the consent page: who is asking, and the answer
        ("GET", ["agents", "request"]) => {
            let get = |n: &str| r.param(n).unwrap_or_default();
            auth::limit(app, "agentreq", &me.pk, 30.0)?;
            let c = asked(app, &get("client_id"), &get("redirect_uri")).await?;
            if get("response_type") != "code" || get("code_challenge_method") != "S256" || get("code_challenge").len() != 43 {
                return Err(bad("the app's request is incomplete: it must use a code with an S256 challenge"));
            }
            let res = get("resource");
            if !res.is_empty() && ![endpoint(app), app.cfg().url()].iter().any(|u| u.eq_ignore_ascii_case(res.trim_end_matches('/'))) {
                return Err(bad(format!("the app asked for access to {res}, which isn't this relay ({})", endpoint(app))));
            }
            let id = get("client_id");
            Ok(json!({
                "name": c.name, "host": host(&get("redirect_uri")), "local": parse_url(&get("redirect_uri")).is_some_and(|u| loopback(u.host().unwrap_or(""))),
                // only a description hosted by the app proves where it's from
                "site": if id.starts_with("https://") { Some(host(&id)) } else { None }, "enabled": enabled(app, &me.pk),
            }))
        }
        ("POST", ["agents", "answer"]) => {
            let get = |n: &str| v[n].as_str().unwrap_or("");
            let (id, redirect) = (get("client_id"), get("redirect_uri"));
            let c = asked(app, id, redirect).await?;
            let base = app.cfg().url();
            if v["allow"] != true {
                return Ok(json!({ "location": with_query(redirect, &[("error", "access_denied"), ("state", get("state")), ("iss", &base)]) }));
            }
            if get("code_challenge").len() != 43 {
                return Err(bad("the app's request is incomplete"));
            }
            let name = if c.name.is_empty() { host(redirect) } else { c.name };
            let mut a = new(&name, "oauth")?;
            auth::fresh(app, me, v).await?;
            (a.client, a.host) = (id.into(), host(redirect));
            log(app, me, "agents.connect", Some(&a.id), json!({ "name": a.name, "scope": a.scope(), "host": a.host }));
            let code = hex(&random::<32>());
            app.admin.codes.lock().insert(hash(&code), Code { agent: a, redirect: redirect.into(), challenge: get("code_challenge").into(), until: now() + CODE_SEC });
            Ok(json!({ "location": with_query(redirect, &[("code", &code), ("state", get("state")), ("iss", &base)]) }))
        }
        _ => Err(api::no_route()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redirects() {
        for (u, ok) in [("https://claude.ai/api/mcp/auth_callback", true), ("http://localhost:3118/callback", true), ("http://127.0.0.1/cb", true), ("http://[::1]:9/cb", true), ("cursor://anysphere.cursor-mcp/oauth", true),
            ("com.example.app:/cb", true), ("http://example.com/cb", false), ("http://localhost.evil.com/", false), ("javascript:alert(1)", false), ("javascript://x/%0aalert(1)", false), ("JavaScript:/x", false), ("data:/x", false),
            ("https://a.example/#x", false), ("https://", false), ("", false), ("https://a b", false), ("//x", false)] {
            assert_eq!(good_redirect(u), ok, "{u}");
        }
        assert!(matches("http://localhost/cb", "http://localhost:5000/cb") && matches("http://127.0.0.1:1/cb", "http://127.0.0.1:2/cb"));
        for (a, b) in [("https://a.example/cb", "https://a.example:444/cb"), ("https://a.example/cb", "https://a.example/cb/x"), ("http://localhost/cb", "http://127.0.0.1/cb"), ("http://localhost/cb", "http://localhost/other"),
            ("http://localhost/cb", "http://x@localhost/cb")] {
            assert!(!matches(a, b), "{a} {b}");
        }
        assert_eq!(with_query("https://a/x?y=1", &[("code", "a&b"), ("state", "")]), "https://a/x?y=1&code=a%26b");
        assert_eq!((host("https://a.example/x").as_str(), host("cursor://x/y").as_str()), ("a.example", "cursor:"));
    }
    #[test]
    fn descriptions() {
        let c = read_client(&json!({ "client_name": "An\napp", "redirect_uris": ["https://a.example/cb"] })).unwrap();
        assert_eq!((c.name.as_str(), c.redirects.len()), ("Anapp", 1));
        for v in [json!({}), json!({ "redirect_uris": [] }), json!({ "redirect_uris": ["https://a.example/cb", "http://a.example/cb"] })] {
            assert!(read_client(&v).is_err(), "{v}");
        }
    }
    #[test]
    fn ids() {
        let t = token("bha", "0123");
        assert_eq!((id_of(&t, &["bha"]), id_of(&t, &["bhk"]), id_of("x", &["bha"])), (Some("0123"), None, None));
    }
}
