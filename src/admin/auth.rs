//! Signing in: Nostr keys (NIP-98 over a challenge), password with optional TOTP, passkeys; and the sessions they start.
use super::*;
use crate::event::Ev;
use crate::util::{ct_eq, ip_bytes, ip_key, now, random, sha256, unhex};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::hmac;

const SESSION_SEC: u64 = 7 * 86400;
const CHALLENGE_SEC: u64 = 300;
/// A login this recent is proof enough to change how one signs in.
const FRESH_SEC: u64 = 600;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Logins {
    /// "salt$hash" in hex
    pub password: Option<String>,
    pub password_at: u64,
    pub totp: Option<String>,
    pub passkeys: Vec<Passkey>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Passkey {
    pub id: String,
    pub name: String,
    pub key: webauthn::PublicKey,
    pub counter: u32,
    pub created_at: u64,
    pub last_used_at: Option<u64>,
}
fn logins(app: &App, pk: &Key32) -> Logins {
    app.store.kv_get("login", &hex(pk)).unwrap_or_default()
}
/// Changes someone's sign-in methods in one transaction.
async fn edit<T: Send + 'static>(app: &App, pk: &Key32, f: impl FnOnce(&mut Logins) -> T + Send + 'static) -> Result<T, String> {
    let k = hex(pk);
    app.writer.run(move |w| {
        let mut l: Logins = w.kv_get("login", &k)?.unwrap_or_default();
        let r = f(&mut l);
        w.kv_put("login", &k, &l)?;
        Ok(r)
    }).await
}

pub async fn forget_logins(app: &App, pk: Key32) -> Result<(), String> {
    end_sessions(app, |_, s| s.pubkey == hex(&pk)).await?;
    agents::end(app, |a| a.pubkey == hex(&pk)).await?;
    app.writer.run(move |w| {
        let l: Logins = w.kv_get("login", &hex(&pk))?.unwrap_or_default();
        for k in &l.passkeys {
            w.kv_del("passkey", &hex(&sha256(k.id.as_bytes())))?;
        }
        w.kv_del("login", &hex(&pk)).map(|_| ())
    }).await
}
async fn end_sessions(app: &App, pick: impl Fn(&str, &Session) -> bool) -> Result<usize, String> {
    let ids: Vec<String> = {
        let mut m = app.admin.sessions.write();
        let ids: Vec<String> = m.iter().filter(|(k, s)| pick(k, s)).map(|(k, _)| k.clone()).collect();
        ids.iter().for_each(|i| {
            m.remove(i);
        });
        ids
    };
    let n = ids.len();
    app.admin.push.drop_sessions(app, &ids);
    app.writer.run(move |w| ids.iter().try_for_each(|i| w.kv_del("session", i).map(|_| ()))).await?;
    Ok(n)
}
pub fn sweep(app: &Arc<App>) {
    let t = now();
    app.admin.used.lock().retain(|_, until| *until > t);
    app.admin.pending.lock().retain(|_, v| v.1 > t);
    if app.admin.sessions.read().values().any(|s| s.expires_at <= t) {
        let a = app.clone();
        tokio::spawn(async move { end_sessions(&a, |_, s| s.expires_at <= t).await });
    }
}

// ------------------------------------------------------------------ who is asking

fn cookie<'a>(r: &'a Req, name: &str) -> Option<&'a str> {
    r.header("cookie")?.split(';').filter_map(|c| c.trim().split_once('=')).find(|c| c.0 == name).map(|c| c.1)
}
fn same_origin(app: &App, r: &Req) -> bool {
    let origin = app.cfg().url();
    let origin = origin.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
    r.header("x-requested-with") == Some("beamhop") || r.header("origin") == Some(&origin)
}
/// Identifies the caller. Requests that change something must prove they don't come from another site.
pub fn identify(app: &App, r: &Req, body: &[u8]) -> R<Option<Me>> {
    let mutating = !matches!(r.method, Method::GET | Method::HEAD);
    if let Some(n) = crate::http::nip98(app, r, body) {
        let pk = n.map_err(|m| E(401, m, Some("unauthorized")))?;
        return Ok(app.users.role(&pk).filter(|_| !banned(app, &pk)).map(|role| Me { pk, role, session: None, ip: r.ip, agent: None }));
    }
    if mutating {
        if !same_origin(app, r) {
            return Err(forbidden("send the header X-Requested-With: beamhop", "csrf"));
        }
        let json = r.header("content-type").is_some_and(|c| c.starts_with("application/json") || c.starts_with("application/x-ndjson"));
        if !body.is_empty() && !json {
            return Err(E(415, "the body must be JSON".into(), Some("validation")));
        }
    }
    let Some(id) = cookie(r, "bh_session").map(|t| hex(&sha256(t.as_bytes()))) else { return Ok(None) };
    let t = now();
    let Some(s) = app.admin.sessions.read().get(&id).cloned().filter(|s| s.expires_at > t) else { return Ok(None) };
    let Some(pk) = unhex::<32>(&s.pubkey) else { return Ok(None) };
    if t > s.last_seen_at + 60 {
        if let Some(x) = app.admin.sessions.write().get_mut(&id) {
            x.last_seen_at = t;
            x.ip = r.ip.to_string();
            let (x, id) = (x.clone(), id.clone());
            app.writer.submit(move |w| w.kv_put("session", &id, &x), |_| {});
        }
    }
    Ok(app.users.role(&pk).filter(|_| !banned(app, &pk)).map(|role| Me { pk, role, session: Some((id, s)), ip: r.ip, agent: None }))
}
pub fn banned(app: &App, pk: &Key32) -> bool {
    !app.users.owners().contains(pk) && app.users.get(pk).is_some_and(|u| u.denied || u.status == crate::users::Status::Banned)
}
/// Whether a stream opened with this session may stay open.
pub fn still_valid(app: &App, me: &Me, need: &str) -> bool {
    let role = app.users.role(&me.pk).filter(|_| !banned(app, &me.pk));
    role.is_some_and(|r| permissions(r).contains(&need)) && me.session.as_ref().is_none_or(|(id, _)| app.admin.sessions.read().contains_key(id))
}

// ------------------------------------------------------------------ sessions

fn set_cookie(app: &App, resp: Resp, name: &str, value: &str, age: u64) -> Resp {
    let secure = if app.cfg().url().starts_with("https://") { "; Secure" } else { "" };
    let mut resp = resp;
    if let Ok(v) = format!("{name}={value}; Path=/admin; HttpOnly; SameSite=Strict; Max-Age={age}{secure}").parse() {
        resp.headers_mut().append("set-cookie", v);
    }
    resp
}
async fn sign_in(app: &App, r: &Req, pk: Key32, method: &str) -> R<Resp> {
    let role = app.users.role(&pk).filter(|_| !banned(app, &pk)).ok_or_else(|| forbidden("this key has no role on this relay", "not_admin"))?;
    let token = hex(&random::<32>());
    let id = hex(&sha256(token.as_bytes()));
    let t = now();
    let s = Session {
        pubkey: hex(&pk), method: method.into(), created_at: t, last_seen_at: t, expires_at: t + SESSION_SEC, ip: r.ip.to_string(),
        user_agent: r.header("user-agent").map(|u| u.chars().take(300).collect()),
    };
    let (k, v) = (id.clone(), s.clone());
    app.writer.run(move |w| w.kv_put("session", &k, &v)).await?;
    app.admin.sessions.write().insert(id.clone(), s.clone());
    let me = Me { pk, role, session: Some((id, s)), ip: r.ip, agent: None };
    log(app, &me, "auth.login", None, json!({ "method": method }));
    Ok(set_cookie(app, json_reply(200, &json!({ "me": view(app, &me) })), "bh_session", &token, SESSION_SEC))
}
pub fn view(app: &App, me: &Me) -> Value {
    let l = logins(app, &me.pk);
    json!({
        "pubkey": me.hex(), "role": role_name(me.role), "permissions": permissions(me.role), "hasPassword": l.password.is_some(), "hasTotp": l.totp.is_some(),
        "passkeys": l.passkeys.iter().map(|p| json!({ "id": p.id, "name": p.name, "createdAt": p.created_at, "lastUsedAt": p.last_used_at })).collect::<Vec<_>>(),
        "profile": profile(app, &me.pk),
    })
}

// ------------------------------------------------------------------ challenges and limits

pub fn mac(app: &App, m: &str) -> String {
    hex(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &app.admin.secret), m.as_bytes()).as_ref())
}
/// Self-contained, so pending logins take no memory.
fn challenge(app: &App, purpose: &str) -> (String, u64) {
    let exp = now() + CHALLENGE_SEC;
    let body = format!("{}.{exp}", hex(&random::<16>()));
    (format!("{body}.{}", &mac(app, &format!("{purpose}|{body}"))[..32]), exp)
}
fn open_challenge(app: &App, purpose: &str, c: &str) -> R<()> {
    let expired = || E(401, "the sign-in request expired, try again".into(), Some("invalid_challenge"));
    let (body, sig) = c.rsplit_once('.').ok_or_else(expired)?;
    let exp: u64 = body.rsplit_once('.').and_then(|b| b.1.parse().ok()).ok_or_else(expired)?;
    if !ct_eq(sig.as_bytes(), &mac(app, &format!("{purpose}|{body}")).as_bytes()[..32]) || exp < now() {
        return Err(expired());
    }
    if app.admin.used.lock().insert(c.to_string(), exp + 1).is_some() {
        return Err(expired());
    }
    Ok(())
}
pub fn limit(app: &App, what: &str, key: &[u8], per_min: f32) -> R<()> {
    if app.rate.take(app.rate.key(what, &[key]), per_min, per_min, 1.0) {
        return Ok(());
    }
    Err(E(429, "too many attempts, try again in a minute".into(), Some("rate_limited")))
}

// ------------------------------------------------------------------ passwords and codes

fn hash(pw: &str, salt: &[u8]) -> Result<[u8; 32], String> {
    let mut out = [0u8; 32];
    let p = Params::new(19 << 10, 2, 1, Some(32)).map_err(|e| e.to_string())?;
    Argon2::new(Algorithm::Argon2id, Version::V0x13, p).hash_password_into(pw.as_bytes(), salt, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}
async fn hash_password(app: &App, pw: &str) -> Result<String, String> {
    let _one = app.admin.hashing.acquire().await.map_err(|e| e.to_string())?;
    let pw = pw.to_string();
    tokio::task::spawn_blocking(move || {
        let salt = random::<16>();
        Ok(format!("{}${}", hex(&salt), hex(&hash(&pw, &salt)?)))
    }).await.map_err(|e| e.to_string())?
}
/// Takes equally long whether or not there is a password to compare with.
async fn check_password(app: &App, stored: Option<&str>, pw: &str) -> bool {
    let Ok(_one) = app.admin.hashing.acquire().await else { return false };
    let (s, pw) = (stored.map(String::from), pw.to_string());
    tokio::task::spawn_blocking(move || {
        let parts = s.as_deref().and_then(|s| s.split_once('$')).and_then(|(a, b)| Some((unhex::<16>(a)?, unhex::<32>(b)?)));
        let (salt, want) = parts.unwrap_or(([0; 16], [0; 32]));
        let same = hash(&pw, &salt).is_ok_and(|h| ct_eq(&h, &want));
        same && parts.is_some()
    }).await.unwrap_or(false)
}
pub async fn set_password(app: &App, pk: Key32, pw: &str) -> Result<(), String> {
    if pw.chars().count() < 10 || pw.len() > 1024 {
        return Err("a password needs at least 10 characters".into());
    }
    let h = hash_password(app, pw).await?;
    edit(app, &pk, move |l| {
        l.password = Some(h);
        l.password_at = now();
    }).await?;
    end_sessions(app, |_, s| s.pubkey == hex(&pk)).await?;
    Ok(())
}

const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
fn base32(b: &[u8]) -> String {
    let (mut out, mut acc, mut n) = (String::new(), 0u32, 0);
    for &x in b {
        acc = acc << 8 | x as u32;
        n += 8;
        while n >= 5 {
            n -= 5;
            out.push(B32[(acc >> n & 31) as usize] as char);
        }
    }
    if n > 0 {
        out.push(B32[(acc << (5 - n) & 31) as usize] as char);
    }
    out
}
fn unbase32(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut n) = (vec![], 0u32, 0);
    for v in s.bytes().filter_map(|c| B32.iter().position(|b| *b == c)) {
        acc = acc << 5 | v as u32;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push((acc >> n) as u8);
        }
    }
    out
}
fn totp(secret: &str, step: u64) -> String {
    let h = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &unbase32(secret)), &step.to_be_bytes());
    let h = h.as_ref();
    let o = (h[19] & 15) as usize;
    let n = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]) % 1_000_000;
    format!("{n:06}")
}
/// Each code works once.
fn check_totp(app: &App, pk: &Key32, secret: &str, code: &str) -> R<()> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let step = now() / 30;
    let hit = [step, step - 1, step + 1].into_iter().find(|s| ct_eq(totp(secret, *s).as_bytes(), code.as_bytes()));
    let Some(s) = hit else { return Err(E(401, "wrong authenticator code".into(), Some("invalid_totp"))) };
    if app.admin.used.lock().insert(format!("totp|{}|{s}", hex(pk)), now() + 120).is_some() {
        return Err(E(400, "this code was already used; wait for the next one".into(), Some("totp_reused")));
    }
    Ok(())
}

/// Changing how one signs in needs more than a session cookie, which could be stolen.
pub async fn fresh(app: &App, me: &Me, body: &Value) -> R<()> {
    if let Some(a) = &me.agent {
        return if a.sensitive { Ok(()) } else { Err(forbidden("this connection may not use sensitive tools; the admin can connect again and allow it", "forbidden")) };
    }
    let Some((_, s)) = &me.session else { return Ok(()) };
    if now() - s.created_at <= FRESH_SEC {
        return Ok(());
    }
    let ask = || forbidden("enter your current password, or sign in again", "reauth_required");
    let l = logins(app, &me.pk);
    let pw = body["currentPassword"].as_str().ok_or_else(ask)?;
    // a password set during this session doesn't vouch for the session
    if l.password.is_none() || l.password_at >= s.created_at {
        return Err(ask());
    }
    limit(app, "reauth", &me.pk, 5.0)?;
    if check_password(app, l.password.as_deref(), pw).await { Ok(()) } else { Err(forbidden("the current password is wrong", "invalid_credentials")) }
}

// ------------------------------------------------------------------ routes

fn rp_id(app: &App) -> String {
    let u = app.cfg().url();
    let h = u.split("://").nth(1).unwrap_or("").split('/').next().unwrap_or("");
    if h.starts_with('[') { h.into() } else { h.split(':').next().unwrap_or("").into() }
}
fn origin(app: &App) -> String {
    app.cfg().url().splitn(4, '/').take(3).collect::<Vec<_>>().join("/")
}

/// Routes that work without a session; None when the path isn't one.
pub async fn public(app: &App, r: &Req, path: &str, body: &Value) -> Option<R<Resp>> {
    let ip = ip_bytes(ip_key(r.ip));
    Some(match (r.method.as_str(), path) {
        ("GET", "auth/challenge") => (|| {
            limit(app, "challenge", &ip, 60.0)?;
            let (c, exp) = challenge(app, "nostr");
            Ok(json_reply(200, &json!({ "challenge": c, "expiresAt": exp, "url": format!("{}/admin/api/auth/nostr", app.cfg().url()) })))
        })(),
        ("POST", "auth/nostr") => async {
            limit(app, "login", &ip, 20.0)?;
            let ev = Ev::parse(&body["event"].to_string()).map_err(|e| bad(e.reason))?;
            let deny = |m: String| E(401, m, Some("invalid_credentials"));
            crate::http::check_nip98(&ev, &format!("{}/admin/api/auth/nostr", app.cfg().url()), "POST", None).map_err(deny)?;
            open_challenge(app, "nostr", ev.tags.find("challenge").unwrap_or(""))?;
            sign_in(app, r, ev.pubkey, "nostr").await
        }.await,
        ("POST", "auth/password") => async {
            limit(app, "login", &ip, 20.0)?;
            let who = body["login"].as_str().unwrap_or("").trim();
            let pw = body["password"].as_str().filter(|p| p.len() <= 1024).unwrap_or("");
            let name = who.split('@').next().unwrap_or("").to_lowercase();
            let pk = crate::util::parse_pubkey(who).or_else(|| app.users.by_nip05(&name));
            // counted per account, however it's written, and per address: guessing locks out the guesser, not the owner
            let account = pk.map_or_else(|| name.into_bytes(), |p| p.to_vec());
            limit(app, "loginas", &[&ip[..], &account].concat(), 10.0)?;
            let l = pk.map(|p| logins(app, &p)).unwrap_or_default();
            let ok = check_password(app, l.password.as_deref(), pw).await;
            let Some(pk) = pk.filter(|_| ok) else { return Err(E(401, "wrong login or password".into(), Some("invalid_credentials"))) };
            if let Some(secret) = &l.totp {
                match body["totp"].as_str().filter(|c| !c.is_empty()) {
                    None => return Err(E(401, "enter the code from your authenticator app".into(), Some("totp_required"))),
                    Some(c) => {
                        // from all addresses together: whoever gets here knows the password, and a code is short
                        limit(app, "totp", &pk, 5.0)?;
                        check_totp(app, &pk, secret, c)?
                    }
                }
            }
            sign_in(app, r, pk, "password").await
        }.await,
        ("POST", "auth/passkey/login/options") => (|| {
            limit(app, "challenge", &ip, 60.0)?;
            // passkeys are discoverable, so nobody has to say who they are and nothing is revealed
            let (c, _) = challenge(app, "passkey");
            Ok(json_reply(200, &json!({ "challenge": B64.encode(&c), "rpId": rp_id(app), "userVerification": "preferred", "timeout": 120_000, "allowCredentials": [] })))
        })(),
        ("POST", "auth/passkey/login/verify") => async {
            limit(app, "login", &ip, 20.0)?;
            let deny = |m: &str| E(401, m.into(), Some("passkey_failed"));
            let resp = &body["response"];
            let id = resp["id"].as_str().filter(|i| i.len() <= 400).unwrap_or("");
            let owner: Option<String> = app.store.kv_get("passkey", &hex(&sha256(id.as_bytes())));
            let pk = owner.and_then(|o| unhex::<32>(&o)).ok_or_else(|| deny("this passkey isn't registered here"))?;
            let l = logins(app, &pk);
            let key = l.passkeys.iter().find(|k| k.id == id).ok_or_else(|| deny("this passkey isn't registered here"))?;
            let (c, counter) = webauthn::verify_login(resp, &key.key, &origin(app), &rp_id(app)).map_err(|m| deny(&m))?;
            open_challenge(app, "passkey", &c)?;
            // authenticators that count sign-ins must count upwards; a step back means a copied key
            if counter != 0 && counter <= key.counter {
                return Err(deny("this passkey looks copied; remove it and add it again"));
            }
            let id = id.to_string();
            edit(app, &pk, move |l| {
                if let Some(k) = l.passkeys.iter_mut().find(|k| k.id == id) {
                    k.counter = counter;
                    k.last_used_at = Some(now());
                }
            }).await?;
            sign_in(app, r, pk, "passkey").await
        }.await,
        ("POST", "auth/logout") => async {
            if let Some(t) = cookie(r, "bh_session") {
                let id = hex(&sha256(t.as_bytes()));
                end_sessions(app, |k, _| k == id).await?;
            }
            Ok(set_cookie(app, json_reply(200, &json!({ "ok": true })), "bh_session", "", 0))
        }.await,
        _ => return None,
    })
}

/// Managing one's own sign-in methods and sessions; None when the path isn't one of these.
pub async fn own(app: &App, me: &Me, method: &str, path: &str, body: &Value) -> Option<R> {
    let current = me.session.as_ref().map(|s| s.0.as_str());
    Some(match (method, path) {
        ("GET", "auth/me") => Ok(view(app, me)),
        ("GET", "auth/sessions") => {
            let mut v: Vec<_> = app.admin.sessions.read().iter().filter(|(_, s)| s.pubkey == me.hex()).map(|(id, s)| {
                let mut o = serde_json::to_value(s).unwrap();
                o["id"] = id.as_str().into();
                o["current"] = (current == Some(id)).into();
                o
            }).collect();
            v.sort_by_key(|s| std::cmp::Reverse(s["createdAt"].as_u64()));
            Ok(json!({ "items": v }))
        }
        ("POST", "auth/sessions/end-others") => {
            let n = end_sessions(app, |k, s| s.pubkey == me.hex() && current != Some(k)).await;
            n.map(|n| json!({ "ended": n })).map_err(E::from)
        }
        ("DELETE", p) if p.starts_with("auth/sessions/") => {
            let id = &p["auth/sessions/".len()..];
            match end_sessions(app, |k, s| k == id && s.pubkey == me.hex()).await {
                Ok(0) => Err(missing("no such session")),
                Ok(_) => Ok(json!({ "ok": true })),
                Err(e) => Err(e.into()),
            }
        }
        ("POST", "auth/password/set") => async {
            fresh(app, me, body).await?;
            let pw = body["password"].as_str().unwrap_or("");
            if pw.chars().count() < 10 || pw.len() > 1024 {
                return Err(bad("a password needs at least 10 characters"));
            }
            let h = hash_password(app, pw).await?;
            edit(app, &me.pk, move |l| {
                l.password = Some(h);
                l.password_at = now();
            }).await?;
            end_sessions(app, |k, s| s.pubkey == me.hex() && current != Some(k)).await?;
            log(app, me, "auth.password.set", None, json!({}));
            Ok(json!({ "me": view(app, me) }))
        }.await,
        ("POST", "auth/totp/setup") => async {
            fresh(app, me, body).await?;
            if let Some(s) = logins(app, &me.pk).totp {
                limit(app, "reauth", &me.pk, 5.0)?;
                check_totp(app, &me.pk, &s, body["code"].as_str().unwrap_or(""))?;
            }
            let secret = base32(&random::<20>());
            app.admin.pending.lock().insert((me.pk, "totp"), (secret.clone(), now() + 900));
            let name = app.settings().info.name.replace(|c: char| !c.is_alphanumeric(), "%20");
            Ok(json!({ "secret": secret, "uri": format!("otpauth://totp/{name}:{}?secret={secret}&issuer={name}", &crate::util::npub(&me.pk)[..16]) }))
        }.await,
        ("POST", "auth/totp/enable") => async {
            let s = app.admin.pending.lock().get(&(me.pk, "totp")).filter(|p| p.1 > now()).map(|p| p.0.clone()).ok_or_else(|| bad("start the setup again"))?;
            limit(app, "reauth", &me.pk, 5.0)?;
            check_totp(app, &me.pk, &s, body["code"].as_str().unwrap_or(""))?;
            app.admin.pending.lock().remove(&(me.pk, "totp"));
            edit(app, &me.pk, move |l| l.totp = Some(s)).await?;
            log(app, me, "auth.totp.enable", None, json!({}));
            Ok(json!({ "me": view(app, me) }))
        }.await,
        ("POST", "auth/totp/disable") => async {
            let s = logins(app, &me.pk).totp.ok_or_else(|| bad("two-factor codes are already off"))?;
            limit(app, "reauth", &me.pk, 5.0)?;
            check_totp(app, &me.pk, &s, body["code"].as_str().unwrap_or(""))?;
            edit(app, &me.pk, |l| l.totp = None).await?;
            log(app, me, "auth.totp.disable", None, json!({}));
            Ok(json!({ "me": view(app, me) }))
        }.await,
        ("POST", "auth/passkey/register/options") => async {
            fresh(app, me, body).await?;
            let c = B64.encode(random::<32>());
            app.admin.pending.lock().insert((me.pk, "passkey"), (c.clone(), now() + CHALLENGE_SEC));
            let p = profile(app, &me.pk).unwrap_or_default();
            let name = p["name"].as_str().map_or_else(|| crate::util::npub(&me.pk)[..20].to_string(), String::from);
            Ok(json!({
                "challenge": c, "rp": { "id": rp_id(app), "name": app.settings().info.name }, "user": { "id": B64.encode(me.pk), "name": name, "displayName": name },
                "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }, { "type": "public-key", "alg": -8 }, { "type": "public-key", "alg": -257 }],
                "excludeCredentials": logins(app, &me.pk).passkeys.iter().map(|k| json!({ "type": "public-key", "id": k.id })).collect::<Vec<_>>(),
                "authenticatorSelection": { "residentKey": "required", "requireResidentKey": true, "userVerification": "preferred" }, "attestation": "none", "timeout": 120_000,
            }))
        }.await,
        ("POST", "auth/passkey/register/verify") => async {
            let c = app.admin.pending.lock().remove(&(me.pk, "passkey")).filter(|p| p.1 > now()).ok_or_else(|| bad("the request expired, try again"))?.0;
            let fail = |m: String| E(400, m, Some("passkey_failed"));
            let (id, key, counter) = webauthn::verify_registration(&body["response"], &c, &origin(app), &rp_id(app)).map_err(fail)?;
            let name: String = body["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Passkey").chars().take(100).collect();
            let (pk, me_hex) = (me.pk, me.hex());
            let added = app.writer.run(move |w| {
                let ix = hex(&sha256(id.as_bytes()));
                let mut l: Logins = w.kv_get("login", &me_hex)?.unwrap_or_default();
                if w.kv_get::<String>("passkey", &ix)?.is_some() || l.passkeys.len() >= 20 {
                    return Ok(false);
                }
                l.passkeys.push(Passkey { id, name, key, counter, created_at: now(), last_used_at: None });
                w.kv_put("login", &me_hex, &l)?;
                w.kv_put("passkey", &ix, &hex(&pk))?;
                Ok(true)
            }).await?;
            if !added {
                return Err(bad("this passkey is already registered"));
            }
            log(app, me, "auth.passkey.add", None, json!({}));
            Ok(json!({ "me": view(app, me) }))
        }.await,
        ("DELETE", p) if p.starts_with("auth/passkey/") => async {
            fresh(app, me, body).await?;
            let id = p["auth/passkey/".len()..].to_string();
            let i = id.clone();
            let gone = edit(app, &me.pk, move |l| {
                let n = l.passkeys.len();
                l.passkeys.retain(|k| k.id != i);
                l.passkeys.len() < n
            }).await?;
            if !gone {
                return Err(missing("no such passkey"));
            }
            app.writer.run(move |w| w.kv_del("passkey", &hex(&sha256(id.as_bytes())))).await?;
            log(app, me, "auth.passkey.remove", None, json!({}));
            Ok(json!({ "me": view(app, me) }))
        }.await,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn totp_vectors() {
        // RFC 6238, SHA-1, last six digits
        let s = base32(b"12345678901234567890");
        assert_eq!(unbase32(&s), b"12345678901234567890");
        assert_eq!(totp(&s, 59 / 30), "287082");
        assert_eq!(totp(&s, 1111111109 / 30), "081804");
    }
    #[test]
    fn password_hashes() {
        let h = hash("correct horse", &[1; 16]).unwrap();
        assert!(h == hash("correct horse", &[1; 16]).unwrap() && h != hash("correct horse", &[2; 16]).unwrap());
    }
}
