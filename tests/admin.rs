//! The admin API: sign-in, roles, moderation, settings, and NIP-86.
mod common;
use beamhop::util::{hex, now};
use common::*;
use serde_json::{Value, json};

struct Browser<'a> {
    r: &'a Relay,
    cookie: String,
}
impl Browser<'_> {
    async fn send(&self, method: &str, path: &str, body: Value) -> Reply {
        let b = if body.is_null() { String::new() } else { body.to_string() };
        self.r.request(method, &format!("/admin/api/{path}"), &[("Cookie", &self.cookie), ("X-Requested-With", "beamhop"), ("Content-Type", "application/json")], b.as_bytes()).await
    }
}
fn cookie(r: &Reply) -> String {
    r.header("set-cookie").unwrap().split(';').next().unwrap().into()
}
async fn sign_in<'a>(r: &'a Relay, k: &secp256k1::Keypair) -> Result<Browser<'a>, Reply> {
    let c = r.get("/admin/api/auth/challenge").await.json();
    let e = event(k, 27235, now(), &[&["u", c["url"].as_str().unwrap()], &["method", "POST"], &["challenge", c["challenge"].as_str().unwrap()]], "");
    let x = r.request("POST", "/admin/api/auth/nostr", &[("X-Requested-With", "beamhop"), ("Content-Type", "application/json")], json!({ "event": e }).to_string().as_bytes()).await;
    if x.status != 200 {
        return Err(x);
    }
    assert!(x.header("set-cookie").unwrap().contains("HttpOnly; SameSite=Strict"));
    // the same signed event can't be replayed
    let again = r.request("POST", "/admin/api/auth/nostr", &[("X-Requested-With", "beamhop")], json!({ "event": e }).to_string().as_bytes()).await;
    assert_ne!(again.status, 200);
    Ok(Browser { r, cookie: cookie(&x) })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signing_in() {
    let mut r = Relay::start().await;
    assert_eq!(r.get("/admin/api/auth/me").await.status, 401);
    assert_eq!(sign_in(&r, &key(1)).await.err().unwrap().json()["code"], "not_admin");
    let b = sign_in(&r, &r.owner).await.ok().unwrap();
    let me = b.send("GET", "auth/me", Value::Null).await.json();
    assert_eq!((me["role"].as_str(), me["pubkey"].as_str()), (Some("owner"), Some(pk(&r.owner).as_str())));
    // another site can't act with the cookie
    let x = r.request("PATCH", "/admin/api/settings", &[("Cookie", &b.cookie), ("Content-Type", "text/plain"), ("Origin", "https://evil.example")], b"{}").await;
    assert_eq!(x.json()["code"], "csrf");
    // password with a second factor
    assert_eq!(b.send("POST", "auth/password/set", json!({ "password": "short" })).await.status, 400);
    assert_eq!(b.send("POST", "auth/password/set", json!({ "password": "correct horse battery" })).await.status, 200);
    let login = async |v: Value| r.request("POST", "/admin/api/auth/password", &[("X-Requested-With", "beamhop"), ("Content-Type", "application/json")], v.to_string().as_bytes()).await;
    assert_eq!(login(json!({ "login": pk(&r.owner), "password": "wrong password" })).await.status, 401);
    let p = login(json!({ "login": pk(&r.owner), "password": "correct horse battery" })).await;
    assert_eq!(p.status, 200, "{}", p.text());
    let sessions = b.send("GET", "auth/sessions", Value::Null).await.json();
    assert_eq!(sessions["items"].as_array().unwrap().len(), 2);
    assert_eq!(b.send("POST", "auth/sessions/end-others", Value::Null).await.json()["ended"], 1);
    let b2 = Browser { r: &r, cookie: cookie(&p) };
    assert_eq!(b2.send("GET", "auth/me", Value::Null).await.status, 401);
    let t = b.send("POST", "auth/totp/setup", json!({})).await.json();
    assert!(t["uri"].as_str().unwrap().contains(t["secret"].as_str().unwrap()));
    assert_eq!(b.send("POST", "auth/totp/enable", json!({ "code": "000000" })).await.json()["code"], "invalid_totp");
    let o = b.send("POST", "auth/passkey/register/options", json!({})).await.json();
    assert_eq!(o["rp"]["id"], "127.0.0.1");
    // sessions survive a restart, and end on logout
    let c = b.cookie.clone();
    r.signal("-TERM");
    r.boot().await;
    let b = Browser { r: &r, cookie: c };
    assert_eq!(b.send("GET", "auth/me", Value::Null).await.status, 200);
    assert_eq!(b.send("POST", "auth/logout", Value::Null).await.status, 200);
    assert_eq!(b.send("GET", "auth/me", Value::Null).await.status, 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roles_and_moderation() {
    let r = Relay::start().await;
    let (own, admin, moderator, user) = (r.owner, key(11), key(12), key(13));
    let role = async |by: &secp256k1::Keypair, who: &secp256k1::Keypair, role: Value| r.api(by, "PUT", &format!("/admin/api/users/{}/role", pk(who)), json!({ "role": role })).await;
    assert_eq!(role(&own, &admin, json!("admin")).await.status, 200);
    assert_eq!(role(&own, &moderator, json!("moderator")).await.status, 200);
    assert_eq!(role(&admin, &user, json!("viewer")).await.status, 403);
    assert_eq!(role(&own, &own, json!(null)).await.json()["code"], "config_owner");
    let mut c = r.connect().await;
    let spam = note(&user, "spam");
    c.accept(&spam).await;
    c.accept(&note(&admin, "from an admin")).await;
    c.auth(&user).await;
    // ranks: a moderator can't touch an admin, or their posts
    let ban = async |by: &secp256k1::Keypair, who: &secp256k1::Keypair, v: Value| r.api(by, "POST", &format!("/admin/api/users/{}/ban", pk(who)), v).await;
    assert_eq!(ban(&moderator, &admin, json!({})).await.json()["code"], "forbidden_target");
    assert_eq!(ban(&user, &moderator, json!({})).await.status, 401);
    let b = ban(&moderator, &user, json!({ "reason": "spam", "deleteEvents": true })).await;
    assert_eq!((b.status, b.json()["status"].as_str()), (200, Some("banned")), "{}", b.text());
    while c.next().await.is_some_and(|m| !m.is_close()) {}
    let mut c = r.connect().await;
    c.refuse(&note(&user, "more"), "blocked: pubkey is banned (spam)").await;
    assert!(c.query(json!([{ "authors": [pk(&user)] }])).await.is_empty());
    r.api(&moderator, "POST", &format!("/admin/api/users/{}/unban", pk(&user)), json!({})).await;
    r.api(&moderator, "POST", &format!("/admin/api/users/{}/mute", pk(&user)), json!({})).await;
    c.accept(&note(&user, "into the void")).await;
    assert!(c.query(json!([{ "authors": [pk(&user)] }])).await.is_empty());
    r.api(&moderator, "POST", &format!("/admin/api/users/{}/unmute", pk(&user)), json!({})).await;
    // bulk, with what was refused
    let x = r.api(&moderator, "POST", "/admin/api/users/bulk", json!({ "pubkeys": [pk(&user), pk(&admin), "junk"], "action": "add-tag", "tag": "watch" })).await.json();
    assert_eq!((x["ok"].as_u64(), x["failed"].as_array().unwrap().len()), (Some(1), 2), "{x}");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let l = r.api(&own, "GET", "/admin/api/users?tag=watch", Value::Null).await.json();
    assert_eq!((l["total"].as_u64(), l["items"][0]["pubkey"].as_str()), (Some(1), Some(pk(&user).as_str())));
    // reports: the reported event's author is the subject, whatever the p tag claims
    let bad = note(&user, "bad thing");
    c.accept(&bad).await;
    let rep = event(&key(20), 1984, now(), &[&["e", bad["id"].as_str().unwrap(), "illegal"], &["p", &pk(&admin)]], "look");
    c.accept(&rep).await;
    let q = r.api(&moderator, "GET", "/admin/api/reports?status=open", Value::Null).await.json();
    assert_eq!((q["total"].as_u64(), q["items"][0]["type"].as_str(), q["items"][0]["targetPubkey"].as_str(), q["items"][0]["claimedPubkey"].as_str()),
        (Some(1), Some("illegal"), Some(pk(&user).as_str()), Some(pk(&admin).as_str())));
    let x = r.api(&moderator, "POST", &format!("/admin/api/reports/{}/resolve", rep["id"].as_str().unwrap()), json!({ "action": "delete-and-ban" })).await;
    assert_eq!(x.json()["status"], "resolved", "{}", x.text());
    c.refuse(&note(&user, "x"), "blocked").await;
    assert_eq!(r.api(&moderator, "GET", "/admin/api/reports?status=open", Value::Null).await.json()["total"], 0);
    // everything left a trace
    let a = r.api(&own, "GET", "/admin/api/audit?limit=100", Value::Null).await.json();
    let actions: Vec<&str> = a["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    for want in ["user.role", "user.ban", "user.mute", "user.bulk.add-tag", "report.resolve"] {
        assert!(actions.contains(&want), "{want} missing in {actions:?}");
    }
    assert_eq!(r.api(&moderator, "GET", "/admin/api/audit", Value::Null).await.status, 403);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_take_effect() {
    let r = Relay::start().await;
    let mut c = r.connect().await;
    assert_eq!(r.api(&r.owner, "PATCH", "/admin/api/settings", json!({ "limits": { "maxLimit": 0 } })).await.status, 400);
    r.settings(json!({ "info": { "name": "Test <relay>" }, "moderation": { "kindBlocklist": [7], "wordFilters": [
        { "id": "a", "pattern": "casino" }, { "id": "b", "pattern": "^vi.gra", "isRegex": true, "action": "shadow" }, { "id": "c", "pattern": "maybe", "action": "report" }] } })).await;
    let n = r.request("GET", "/", &[("Accept", "application/nostr+json")], b"").await;
    assert_eq!(n.json()["name"], "Test <relay>");
    assert!(r.get("/").await.text().contains("Test &#60;relay&#62;"));
    c.refuse(&event(&key(1), 7, now(), &[], "+"), "blocked: kind 7").await;
    c.refuse(&note(&key(1), "best CASINO ever"), "blocked: content").await;
    let hidden = note(&key(1), "Viagra");
    c.accept(&hidden).await;
    assert!(c.query(json!([{ "ids": [hidden["id"]] }])).await.is_empty());
    c.accept(&note(&key(1), "maybe fine")).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(r.api(&r.owner, "GET", "/admin/api/reports", Value::Null).await.json()["total"], 1);
    // access modes
    r.settings(json!({ "access": { "mode": "invite" } })).await;
    c.refuse(&note(&key(2), "hi"), "restricted: this relay is invite-only").await;
    let i = r.api(&r.owner, "POST", "/admin/api/invites", json!({ "maxUses": 1 })).await.json()["items"][0].clone();
    assert!(r.get(&format!("/invite/{}", i["code"].as_str().unwrap())).await.text().contains("Join Test"));
    let join = async |k: u8| r.api(&key(k), "POST", "/invite/redeem", json!({ "code": i["code"] })).await;
    assert_eq!(join(2).await.json()["ok"], true);
    assert_eq!(join(3).await.status, 400);
    c.accept(&note(&key(2), "hi")).await;
    c.accept(&event(&key(3), 1, now(), &[&["p", &pk(&key(2))]], "hello member")).await;
    r.settings(json!({ "access": { "mode": "auth-required" } })).await;
    c.send(json!(["REQ", "x", {}])).await;
    assert!(c.recv().await[2].as_str().unwrap().starts_with("auth-required"));
    c.refuse(&note(&key(2), "hi 2"), "auth-required").await;
    c.auth(&key(2)).await;
    c.accept(&note(&key(2), "hi 3")).await;
    r.settings(json!({ "access": { "mode": "public" }, "limits": { "minPowDifficulty": 8, "eventsPerMinute": 3 } })).await;
    c.refuse(&event(&key(4), 1, now(), &[], "no work"), "pow:").await;
    r.settings(json!({ "limits": { "minPowDifficulty": 0 } })).await;
    let mut limited = 0;
    for i in 0..6 {
        limited += c.publish(&note(&key(5), &format!("n{i}"))).await.1.starts_with("rate-limited") as u32;
    }
    assert_eq!(limited, 3);
    // NIP-05
    r.api(&r.owner, "PATCH", &format!("/admin/api/users/{}", pk(&key(2))), json!({ "nip05Name": "bob" })).await;
    let n = r.get("/.well-known/nostr.json?name=bob").await.json();
    assert_eq!(n["names"]["bob"], pk(&key(2)));
    // retention
    r.settings(json!({ "retention": { "rules": [{ "id": "x", "kinds": [1], "maxPerPubkey": 1 }] } })).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_ips_and_streams() {
    let r = Relay::start().await;
    let mut c = r.connect().await;
    let lines: String = (0..50).map(|i| format!("{}\n", note(&key(1), &i.to_string()))).collect::<String>() + "junk\n";
    let (h, p) = (r.http("/admin/api/events/import"), "/admin/api/events/import");
    let x = r.request("POST", p, &[("Authorization", &nip98(&r.owner, &h, "POST", b"")), ("Content-Type", "application/x-ndjson")], lines.as_bytes()).await.json();
    assert_eq!((x["imported"].as_u64(), x["rejected"].as_u64()), (Some(50), Some(1)), "{x}");
    let e = r.api(&r.owner, "GET", "/admin/api/events/export", Value::Null).await;
    assert_eq!(e.text().lines().count(), 50);
    let q = r.api(&r.owner, "POST", "/admin/api/events/query", json!({ "filters": [{ "kinds": [1] }], "limit": 5 })).await.json();
    let id = q["items"][0]["event"]["id"].as_str().unwrap().to_string();
    assert_eq!(q["items"].as_array().unwrap().len(), 5);
    assert_eq!(r.api(&r.owner, "DELETE", &format!("/admin/api/events/{id}"), json!({})).await.json()["deleted"], 1);
    let d = r.api(&r.owner, "POST", "/admin/api/events/delete", json!({ "filters": [{ "authors": [pk(&key(1))] }] })).await.json();
    assert_eq!(d["deleted"], 49);
    // live stream
    let (s, path) = (r.http("/admin/api/stream?events=1"), "/admin/api/stream?events=1");
    let auth = nip98(&r.owner, &s, "GET", b"");
    let heard = async {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut t = tokio::net::TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
        t.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\n\r\n").as_bytes()).await.unwrap();
        let mut all = String::new();
        let mut b = [0; 4096];
        while !(all.contains("event: snapshot") && all.contains("hello stream")) {
            let n = tokio::time::timeout(std::time::Duration::from_secs(5), t.read(&mut b)).await.expect(&all).unwrap();
            all += &String::from_utf8_lossy(&b[..n]);
        }
    };
    let say = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        c.accept(&note(&key(1), "hello stream")).await;
    };
    tokio::join!(heard, say);
    let snap = r.api(&r.owner, "GET", "/admin/api/dashboard/snapshot", Value::Null).await.json();
    assert_eq!((snap["totalEvents"].as_u64(), snap["connections"].as_u64()), (Some(1), Some(1)));
    // address rules: the panel stays reachable
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/ip-rules", json!({ "cidr": "0.0.0.0/0", "action": "allow" })).await.json()["code"], "broad_allow_rule");
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/ip-rules", json!({ "cidr": "127.0.0.0/8", "action": "block", "reason": "test" })).await.status, 201);
    while c.next().await.is_some_and(|m| !m.is_close()) {}
    assert_eq!(r.get("/").await.status, 403);
    assert_eq!(r.api(&r.owner, "DELETE", "/admin/api/ip-rules/127.0.0.0%2F8", Value::Null).await.status, 200);
    assert_eq!(r.get("/").await.status, 200);
    // connections
    let _c = r.connect_with(&[("user-agent", "tester")]).await;
    let l = r.api(&r.owner, "GET", "/admin/api/connections", Value::Null).await.json();
    assert_eq!(l["items"][0]["userAgent"], "tester");
}

/// What the panel's live stream says until `end` appears in it.
async fn listen(r: &Relay, k: &secp256k1::Keypair, end: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let path = "/admin/api/stream?events=1";
    let auth = nip98(k, &r.http(path), "GET", b"");
    let mut t = tokio::net::TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    t.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\n\r\n").as_bytes()).await.unwrap();
    let (mut all, mut b) = (String::new(), [0; 4096]);
    while !all.contains(end) {
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), t.read(&mut b)).await.expect(&all).unwrap();
        assert!(n > 0, "{all}");
        all += &String::from_utf8_lossy(&b[..n]);
    }
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viewers_see_no_private_content() {
    let r = Relay::start().await;
    let (ann, viewer, inside, moderator) = (key(1), key(2), key(3), key(4));
    for (k, role) in [(&viewer, "viewer"), (&inside, "viewer"), (&moderator, "moderator")] {
        assert_eq!(r.api(&r.owner, "PUT", &format!("/admin/api/users/{}/role", pk(k)), json!({ "role": role })).await.status, 200);
    }
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/groups", json!({ "id": "club", "name": "Club", "private": true, "admin": pk(&ann) })).await.status, 200);
    assert_eq!(r.api(&r.owner, "PUT", &format!("/admin/api/groups/club/members/{}", pk(&inside)), json!({ "roles": [] })).await.status, 200);
    let mut c = r.connect().await;
    let secret = event(&ann, 9, now(), &[&["h", "club"]], "members only pineapple");
    let dm = event(&ann, 4, now(), &[&["p", &pk(&key(9))]], "ciphertext?iv=x");
    let id = secret["id"].as_str().unwrap().to_string();
    let report = event(&key(5), 1984, now(), &[&["e", &id, "spam"], &["p", &pk(&ann)]], "");
    for e in [&secret, &dm, &note(&ann, "public pineapple"), &report] {
        c.accept(e).await;
    }
    r.api(&r.owner, "POST", "/admin/api/server/run", json!({ "task": "search" })).await;
    let query = async |k: &secp256k1::Keypair, f: Value| r.api(k, "POST", "/admin/api/events/query", json!({ "filters": [f] })).await.json()["items"].as_array().unwrap().len();
    let rid = report["id"].as_str().unwrap();
    // (who, group messages, direct messages)
    for (k, group, dms) in [(&viewer, 0, 0), (&inside, 1, 0), (&moderator, 1, 1), (&r.owner, 1, 1)] {
        assert_eq!((query(k, json!({ "kinds": [9] })).await, query(k, json!({ "kinds": [4] })).await, query(k, json!({ "kinds": [1] })).await), (group, dms, 1));
        assert_eq!(r.api(k, "GET", &format!("/admin/api/events/{id}"), Value::Null).await.status, if group == 1 { 200 } else { 404 });
        let l = r.api(k, "GET", &format!("/admin/api/users/{}/events?kinds=1,4,9", pk(&ann)), Value::Null).await.json();
        assert_eq!(l["items"].as_array().unwrap().len(), 1 + group + dms);
        for p in [r.api(k, "GET", &format!("/admin/api/reports/{rid}"), Value::Null).await.json(), r.api(k, "GET", "/admin/api/reports", Value::Null).await.json()["items"][0].clone()] {
            assert_eq!((p["targetEventId"].as_str(), p["targetEvent"].is_object()), (Some(id.as_str()), group == 1), "{p}");
        }
        // the index is built in the background
        let mut n = 0;
        for _ in 0..100 {
            n = query(k, json!({ "search": "pineapple" })).await;
            if n == 1 + group {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(n, 1 + group);
    }
    // the live stream too
    let say = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        c.accept(&event(&ann, 9, now(), &[&["h", "club"]], "whispered")).await;
        c.accept(&note(&ann, "said aloud")).await;
    };
    let (a, b, _) = tokio::join!(listen(&r, &viewer, "said aloud"), listen(&r, &moderator, "said aloud"), say);
    assert!(!a.contains("whispered") && b.contains("whispered"));
}

/// The panel stays reachable from a blocked address, and nothing else does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_addresses() {
    let r = Relay::start().await;
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/ip-rules", json!({ "cidr": "127.0.0.0/8", "action": "block" })).await.status, 201);
    const RPC: (&str, &str) = ("Content-Type", "application/nostr+json+rpc");
    let ws = [("Upgrade", "websocket"), ("Connection", "Upgrade"), ("Sec-WebSocket-Version", "13"), ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="), RPC];
    for path in ["/", "/admin/", "/mcp"] {
        for method in ["GET", "POST"] {
            assert_ne!(r.request(method, path, &ws, b"").await.status, 101, "{method} {path}");
        }
    }
    assert_eq!(r.request("GET", "/", &ws, b"").await.status, 403);
    assert_eq!(r.request("POST", "/", &ws, b"").await.status, 403);
    for (method, path) in [("GET", "/"), ("PUT", "/upload"), ("GET", "/.well-known/nostr.json"), ("POST", "/invite/redeem"), ("POST", "/upload")] {
        assert_eq!(r.request(method, path, &[RPC], b"").await.status, 403, "{method} {path}");
    }
    // the ways to lift the rule still work
    assert_eq!(r.get("/admin/api/auth/challenge").await.status, 200);
    let b = json!({ "method": "unblockip", "params": ["127.0.0.0/8"] }).to_string();
    let a = nip98(&r.owner, &r.http("/"), "POST", b.as_bytes());
    assert_eq!(r.request("POST", "/", &[("Authorization", &a), RPC], b.as_bytes()).await.json()["result"], true);
    r.connect_with(&[("content-type", RPC.1)]).await;
}

fn totp(secret: &str) -> String {
    let mut bits = 0u64;
    let (mut n, mut k) = (0, vec![]);
    for c in secret.bytes() {
        bits = bits << 5 | b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".iter().position(|b| *b == c).unwrap() as u64;
        n += 5;
        if n >= 8 {
            n -= 8;
            k.push((bits >> n) as u8);
        }
    }
    let h = ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &k), &(now() / 30).to_be_bytes());
    let h = h.as_ref();
    let o = (h[19] & 15) as usize;
    format!("{:06}", (u32::from_be_bytes(h[o..o + 4].try_into().unwrap()) & 0x7fff_ffff) % 1_000_000)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guessing_passwords() {
    let r = Relay::with(&[("BEAMHOP_TRUST_PROXY", "true")]).await;
    let b = sign_in(&r, &r.owner).await.ok().unwrap();
    assert_eq!(b.send("POST", "auth/password/set", json!({ "password": "correct horse battery" })).await.status, 200);
    let me = pk(&r.owner);
    assert_eq!(r.api(&r.owner, "PATCH", &format!("/admin/api/users/{me}"), json!({ "nip05Name": "boss" })).await.status, 200);
    let login = async |ip: String, v: Value| {
        let h = [("X-Requested-With", "beamhop"), ("Content-Type", "application/json"), ("X-Forwarded-For", ip.as_str())];
        r.request("POST", "/admin/api/auth/password", &h, v.to_string().as_bytes()).await
    };
    // other ways to write the name are the same account
    let mut wrong = vec![];
    for i in 0..14 {
        let who = match i % 4 { 0 => "boss".to_string(), 1 => format!("BOSS@x{i}"), 2 => me.clone(), _ => format!("boss@{i}") };
        wrong.push(login("9.9.9.9".into(), json!({ "login": who, "password": "wrong password" })).await.status);
    }
    assert_eq!((wrong.iter().filter(|s| **s == 401).count(), wrong[13]), (10, 429), "{wrong:?}");
    // names nobody has are no different
    let mut nobody = vec![];
    for i in 0..12 {
        nobody.push(login("9.9.9.8".into(), json!({ "login": format!("nobody@{i}"), "password": "wrong password" })).await.status);
    }
    assert_eq!((nobody[9], nobody[11]), (401, 429));
    // many addresses guessing don't lock the owner out
    for i in 0..20 {
        assert_eq!(login(format!("9.9.8.{i}"), json!({ "login": "boss", "password": "wrong password" })).await.status, 401);
    }
    assert_eq!(login("8.8.8.8".into(), json!({ "login": "boss", "password": "correct horse battery" })).await.status, 200);
    // with the password known, codes can't be tried from many addresses either
    let b = sign_in(&r, &r.owner).await.ok().unwrap();
    let t = b.send("POST", "auth/totp/setup", json!({})).await.json();
    let on = b.send("POST", "auth/totp/enable", json!({ "code": totp(t["secret"].as_str().unwrap()) })).await;
    assert_eq!(on.status, 200, "{}", on.text());
    let mut codes = vec![];
    for i in 0..7 {
        codes.push(login(format!("9.9.7.{i}"), json!({ "login": format!("boss@{i}"), "password": "correct horse battery", "totp": "x" })).await.status);
    }
    assert_eq!(codes, [401, 401, 401, 401, 401, 429, 429]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn management_rpc() {
    let r = Relay::start().await;
    let call = async |k: &secp256k1::Keypair, m: &str, p: Value| {
        let b = json!({ "method": m, "params": p }).to_string();
        let a = nip98(k, &r.http("/"), "POST", b.as_bytes());
        r.request("POST", "/", &[("Authorization", &a), ("Content-Type", "application/nostr+json+rpc")], b.as_bytes()).await
    };
    assert_eq!(call(&key(1), "supportedmethods", json!([])).await.status, 403);
    assert!(call(&r.owner, "supportedmethods", json!([])).await.json()["result"].as_array().unwrap().contains(&json!("banpubkey")));
    let mut c = r.connect().await;
    let e = note(&key(2), "x");
    c.accept(&e).await;
    assert_eq!(call(&r.owner, "banevent", json!([e["id"], "no"])).await.json()["result"], true);
    c.refuse(&e, "blocked").await;
    assert_eq!(call(&r.owner, "listbannedevents", json!([])).await.json()["result"][0]["reason"], "no");
    call(&r.owner, "allowevent", json!([e["id"]])).await;
    c.accept(&e).await;
    call(&r.owner, "banpubkey", json!([pk(&key(2)), "bye"])).await;
    assert_eq!(call(&r.owner, "listbannedpubkeys", json!([])).await.json()["result"], json!([{ "pubkey": pk(&key(2)), "reason": "bye" }]));
    call(&r.owner, "allowpubkey", json!([pk(&key(2))])).await;
    c.accept(&note(&key(2), "back")).await;
    call(&r.owner, "changerelayname", json!(["Renamed"])).await;
    call(&r.owner, "disallowkind", json!([42])).await;
    c.refuse(&event(&key(2), 42, now(), &[], ""), "blocked: kind 42").await;
    assert!(call(&r.owner, "nope", json!([])).await.json()["error"].as_str().unwrap().contains("unsupported"));
    // a token is good for one request
    let b = json!({ "method": "listbannedpubkeys", "params": [] }).to_string();
    let a = nip98(&r.owner, &r.http("/"), "POST", b.as_bytes());
    let h = [("Authorization", a.as_str()), ("Content-Type", "application/nostr+json+rpc")];
    assert_eq!(r.request("POST", "/", &h, b.as_bytes()).await.status, 200);
    assert_eq!(r.request("POST", "/", &h, b.as_bytes()).await.status, 401);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli() {
    let mut r = Relay::start().await;
    let mut c = r.connect().await;
    c.accept(&note(&key(1), "keep me")).await;
    r.signal("-TERM");
    let (ok, out) = r.cli(&["export"], "");
    assert!(ok && out.contains("keep me"), "{out}");
    let extra = note(&key(2), "imported").to_string();
    assert!(r.cli(&["import"], &format!("{extra}\n{extra}\nbroken\n")).1.contains("imported 1, already stored 1, refused 1"));
    assert!(r.cli(&["admin", "add", &pk(&key(5)), "--role", "moderator"], "").0);
    assert!(r.cli(&["admin", "password", &pk(&key(5))], "a long password\n").0);
    assert!(r.cli(&["user", "ban", &pk(&key(1)), "--reason", "cli"], "").0);
    assert!(!r.cli(&["admin", "add", "nobody"], "").0);
    assert!(!r.cli(&["frobnicate"], "").0);
    let dir = r.dir.join("copy/db");
    assert!(r.cli(&["compact", dir.to_str().unwrap()], "").0);
    r.boot().await;
    let mut c = r.connect().await;
    c.refuse(&note(&key(1), "x"), "blocked: pubkey is banned (cli)").await;
    assert_eq!(c.query(json!([{}])).await.len(), 2);
    let x = r.request("POST", "/admin/api/auth/password", &[("X-Requested-With", "beamhop"), ("Content-Type", "application/json")],
        json!({ "login": pk(&key(5)), "password": "a long password" }).to_string().as_bytes()).await;
    assert_eq!(x.json()["me"]["role"], "moderator");
    let _ = hex(&[]);
}
