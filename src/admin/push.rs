//! Web push to admins' devices (RFC 8030, 8291, 8292): new reports and alerts, at most one a minute per kind.
use super::*;
use crate::app::Notice;
use crate::util::now;
use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD as B64};
use bytes::Bytes;
use ring::{aead, agreement, hkdf, rand::SystemRandom, signature::{self, EcdsaKeyPair, KeyPair}};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The push services browsers use. Anything else could be an address inside our own network.
const HOSTS: [&str; 7] = ["fcm.googleapis.com", "android.googleapis.com", "updates.push.services.mozilla.com", ".push.services.mozilla.com", "web.push.apple.com", ".push.apple.com", ".notify.windows.com"];

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    endpoint: String,
    p256dh: String,
    auth: String,
    pubkey: String,
    session: Option<String>,
    topics: Vec<String>,
    created_at: u64,
}

pub struct Push {
    key: EcdsaKeyPair,
    public: String,
    /// refused deliveries in a row, by endpoint
    failures: Mutex<HashMap<String, u8>>,
}

pub fn new_key() -> Vec<u8> {
    EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new()).expect("random numbers").as_ref().to_vec()
}

impl Push {
    pub fn new(pkcs8: &[u8]) -> Result<Push, String> {
        let key = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8, &SystemRandom::new()).map_err(|e| format!("push key: {e}"))?;
        let public = B64.encode(key.public_key().as_ref());
        Ok(Push { key, public, failures: Default::default() })
    }
    /// Devices leave with the session that added them.
    pub fn drop_sessions(&self, app: &App, ids: &[String]) {
        let gone: Vec<String> = devices(app).into_iter().filter(|(_, d)| d.session.as_ref().is_some_and(|s| ids.contains(s))).map(|d| d.0).collect();
        if !gone.is_empty() {
            app.writer.submit(move |w| gone.iter().try_for_each(|g| w.kv_del("push", g).map(|_| ())), |_| {});
        }
    }
    fn vapid(&self, cfg: &crate::config::Config, endpoint: &str) -> String {
        let aud = endpoint.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
        let subject = cfg.push_subject.clone().unwrap_or_else(|| if cfg.url().starts_with("https://") { cfg.url() } else { "mailto:admin@localhost".into() });
        let head = B64.encode(r#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = B64.encode(json!({ "aud": aud, "exp": now() + 12 * 3600, "sub": subject }).to_string());
        let body = format!("{head}.{claims}");
        let sig = self.key.sign(&SystemRandom::new(), body.as_bytes()).map(|s| B64.encode(s.as_ref())).unwrap_or_default();
        format!("vapid t={body}.{sig}, k={}", self.public)
    }
}
fn devices(app: &App) -> Vec<(String, Device)> {
    app.store.kv_list("push")
}
fn host_ok(endpoint: &str) -> bool {
    let Some(h) = endpoint.strip_prefix("https://").and_then(|r| r.split('/').next()) else { return false };
    HOSTS.iter().any(|a| if a.starts_with('.') { h.ends_with(a) && h.len() > a.len() } else { h == *a })
}
fn decode(s: &str) -> Option<Vec<u8>> {
    B64.decode(s.trim_end_matches('=')).ok().or_else(|| URL_SAFE.decode(s).ok())
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}
fn expand(prk: &hkdf::Prk, info: &[&[u8]], n: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; n];
    prk.expand(info, Len(n)).ok()?.fill(&mut out).ok()?;
    Some(out)
}
/// RFC 8291: only the browser can read it, not the push service.
fn encrypt(p256dh: &[u8], auth: &[u8], text: &[u8]) -> Option<Vec<u8>> {
    let rng = SystemRandom::new();
    let ours = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).ok()?;
    let public = ours.compute_public_key().ok()?;
    let theirs = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, p256dh);
    let ikm = agreement::agree_ephemeral(ours, &theirs, |secret| {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, auth).extract(secret);
        expand(&prk, &[b"WebPush: info\0", p256dh, public.as_ref()], 32)
    }).ok()??;
    let salt = crate::util::random::<16>();
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
    let key = expand(&prk, &[b"Content-Encoding: aes128gcm\0"], 16)?;
    let nonce = expand(&prk, &[b"Content-Encoding: nonce\0"], 12)?;
    let mut body = [text, &[2]].concat();
    let k = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).ok()?);
    k.seal_in_place_append_tag(aead::Nonce::try_assume_unique_for_key(&nonce).ok()?, aead::Aad::empty(), &mut body).ok()?;
    let mut out = salt.to_vec();
    out.extend_from_slice(&4096u32.to_be_bytes());
    out.push(public.as_ref().len() as u8);
    out.extend_from_slice(public.as_ref());
    out.extend_from_slice(&body);
    Some(out)
}

/// Sends to one person's devices, whatever they subscribed to. Returns the services' answers.
async fn try_out(app: &Arc<App>, pk: &str) -> Vec<Result<u16, String>> {
    let msg = json!({ "title": "It works", "body": "Notifications from your relay arrive on this device.", "url": "/admin/account", "tag": "test" }).to_string();
    let mut out = vec![];
    for (_, d) in devices(app).into_iter().filter(|d| d.1.pubkey == pk) {
        out.push(send(app, &d, msg.as_bytes()).await);
    }
    out
}

async fn deliver(app: &Arc<App>, topic: &str, title: &str, text: &str, url: &str, tag: &str) {
    let need = if topic == "reports" { "reports.view" } else { "dashboard.view" };
    let msg = json!({ "title": title, "body": text.chars().take(300).collect::<String>(), "url": url, "tag": tag }).to_string();
    let gate = Arc::new(tokio::sync::Semaphore::new(8));
    for (id, d) in devices(app) {
        let role = crate::util::unhex::<32>(&d.pubkey).and_then(|p| app.users.role(&p));
        if !d.topics.iter().any(|t| t == topic) || !role.is_some_and(|r| permissions(r).contains(&need)) {
            continue;
        }
        let Ok(permit) = gate.clone().acquire_owned().await else { return };
        let (app, msg) = (app.clone(), msg.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let status = send(&app, &d, msg.as_bytes()).await;
            let mut f = app.admin.push.failures.lock();
            let n = f.entry(d.endpoint.clone()).or_insert(0);
            match status {
                Ok(200..=299) => *n = 0,
                // gone for good, or refused five times in a row
                Ok(404 | 410) => *n = 5,
                Ok(400 | 401 | 403) => *n += 1,
                Ok(s) => crate::log::warn("push", &format!("the push service answered {s}")),
                Err(e) => crate::log::warn("push", &e),
            }
            if *n >= 5 {
                f.remove(&d.endpoint);
                app.writer.submit(move |w| w.kv_del("push", &id).map(|_| ()), |_| {});
            } else if *n == 0 {
                f.remove(&d.endpoint);
            }
        });
    }
}
async fn send(app: &App, d: &Device, msg: &[u8]) -> Result<u16, String> {
    let (Some(k), Some(a)) = (decode(&d.p256dh), decode(&d.auth)) else { return Ok(400) };
    let body = encrypt(&k, &a, msg).ok_or("could not encrypt a push message")?;
    let r = hyper::Request::post(&d.endpoint).header("ttl", "86400").header("urgency", "normal").header("content-encoding", "aes128gcm")
        .header("content-type", "application/octet-stream").header("content-length", body.len()).header("authorization", app.admin.push.vapid(&app.cfg(), &d.endpoint))
        .body(crate::http::full(Bytes::from(body))).map_err(|e| e.to_string())?;
    let o = crate::fetch::FetchOpts { allow_private: false, timeout: Duration::from_secs(15), ports: Some(&[443]) };
    Ok(crate::fetch::send(r, o).await?.status().as_u16())
}

/// Sends the first message of a kind right away and sums up the rest once a minute.
pub fn start(app: &Arc<App>) {
    let app = app.clone();
    let mut rx = app.notices.subscribe();
    tokio::spawn(async move {
        let mut recent: HashMap<String, (Instant, u32)> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let due: Vec<(String, u32)> = recent.iter().filter(|r| r.1.0.elapsed() > Duration::from_secs(60)).map(|r| (r.0.clone(), r.1.1)).collect();
                    for (k, n) in due {
                        if n == 0 {
                            recent.remove(&k);
                            continue;
                        }
                        recent.insert(k.clone(), (Instant::now(), 0));
                        if k == "report" {
                            deliver(&app, "reports", &format!("{n} new reports"), "Waiting for review", "/admin/reports", "reports").await;
                        } else {
                            deliver(&app, "alerts", &k, &format!("{n} more in the last minute"), "/admin/", &k).await;
                        }
                    }
                }
                n = rx.recv() => {
                    let (key, topic, title, text, url) = match n {
                        Ok(Notice::Report(_)) => ("report".to_string(), "reports", "New report".to_string(), "Someone reported content on your relay".to_string(), "/admin/reports"),
                        Ok(Notice::Alert { title, message, .. }) => (title.clone(), "alerts", title, message, "/admin/"),
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        _ => continue,
                    };
                    if let Some(r) = recent.get_mut(&key) {
                        r.1 += 1;
                    } else if recent.len() < 100 {
                        recent.insert(key.clone(), (Instant::now(), 0));
                        deliver(&app, topic, &title, &text, url, &key).await;
                    }
                }
            }
        }
    });
}

pub async fn handle(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> R {
    match (m, p) {
        ("GET", ["push", "vapid"]) => Ok(json!({ "publicKey": app.admin.push.public })),
        ("POST", ["push", "subscribe"]) => {
            let s = &v["subscription"];
            let get = |x: &Value| x.as_str().filter(|s| s.len() <= 2000).unwrap_or("").to_string();
            let d = Device {
                endpoint: get(&s["endpoint"]), p256dh: get(&s["keys"]["p256dh"]), auth: get(&s["keys"]["auth"]), pubkey: me.hex(), session: me.session.as_ref().map(|s| s.0.clone()),
                topics: v["topics"].as_array().map_or(vec!["reports".into(), "alerts".into()], |t| t.iter().filter_map(|t| t.as_str().map(String::from)).collect()), created_at: now(),
            };
            if !host_ok(&d.endpoint) || decode(&d.p256dh).is_none_or(|k| k.len() != 65) || decode(&d.auth).is_none_or(|a| a.len() != 16) {
                return Err(bad("this push subscription isn't from a known browser push service"));
            }
            let id = hex(&crate::util::sha256(d.endpoint.as_bytes()));
            if devices(app).iter().filter(|x| x.1.pubkey == d.pubkey && x.0 != id).count() >= 20 {
                return Err(bad("too many devices; remove one first"));
            }
            app.writer.run(move |w| w.kv_put("push", &id, &d)).await?;
            Ok(json!({ "ok": true }))
        }
        ("POST", ["push", "test"]) => {
            let r = try_out(app, &me.hex()).await;
            if r.is_empty() {
                return Err(bad("none of your devices gets notifications yet"));
            }
            let sent = r.iter().filter(|r| matches!(r, Ok(200..=299))).count();
            let why = r.iter().find_map(|r| match r {
                Ok(200..=299) => None,
                Ok(s) => Some(format!("the push service answered {s}")),
                Err(e) => Some(e.clone()),
            });
            Ok(json!({ "sent": sent, "devices": r.len(), "error": why }))
        }
        ("POST", ["push", "unsubscribe"]) => {
            let id = hex(&crate::util::sha256(v["endpoint"].as_str().unwrap_or("").as_bytes()));
            if app.store.kv_get::<Device>("push", &id).is_some_and(|d| d.pubkey == me.hex()) {
                app.writer.run(move |w| w.kv_del("push", &id)).await?;
            }
            Ok(json!({ "ok": true }))
        }
        _ => Err(api::no_route()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn push_hosts() {
        assert!(host_ok("https://fcm.googleapis.com/fcm/send/x") && host_ok("https://wns2.notify.windows.com/w/?token=x"));
        for bad in ["http://fcm.googleapis.com/x", "https://127.0.0.1/", "https://fcm.googleapis.com.evil.com/", "https://fcm.googleapis.com:8443/", "https://.push.apple.com/", "https://x@fcm.googleapis.com/"] {
            assert!(!host_ok(bad), "{bad}");
        }
    }
    #[test]
    fn encrypts_for_the_browser() {
        let rng = SystemRandom::new();
        let browser = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let public = browser.compute_public_key().unwrap();
        let auth = [9u8; 16];
        let m = encrypt(public.as_ref(), &auth, b"hello").unwrap();
        // what the browser does
        let (salt, server) = (&m[..16], &m[21..86]);
        let ikm = agreement::agree_ephemeral(browser, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, server), |s| {
            expand(&hkdf::Salt::new(hkdf::HKDF_SHA256, &auth).extract(s), &[b"WebPush: info\0", public.as_ref(), server], 32).unwrap()
        }).unwrap();
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
        let key = expand(&prk, &[b"Content-Encoding: aes128gcm\0"], 16).unwrap();
        let nonce = expand(&prk, &[b"Content-Encoding: nonce\0"], 12).unwrap();
        let mut body = m[86..].to_vec();
        let k = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).unwrap());
        let text = k.open_in_place(aead::Nonce::try_assume_unique_for_key(&nonce).unwrap(), aead::Aad::empty(), &mut body).unwrap();
        assert_eq!(text, b"hello\x02");
    }
}
