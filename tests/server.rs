//! Running the relay from the panel: server settings, plugins, groups, bans, upkeep and backups.
mod common;
use base64::Engine;
use beamhop::util::{hex, now};
use common::*;
use secp256k1::Keypair;
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_settings() {
    let mut r = Relay::with(&[("BEAMHOP_METRICS_TOKEN", "from-the-environment")]).await;
    let url = r.http("");
    let set = async |r: &Relay, v: Value| r.api(&r.owner, "PATCH", "/admin/api/server", json!({ "values": v })).await;
    r.api(&r.owner, "PUT", &format!("/admin/api/users/{}/role", pk(&key(1))), json!({ "role": "admin" })).await;
    assert_eq!(r.api(&key(1), "GET", "/admin/api/server", Value::Null).await.status, 403);
    for bad in [json!({ "logLevel": "loud" }), json!({ "dataDir": "/" }), json!({ "publicUrl": "nope" })] {
        assert_eq!(set(&r, bad).await.status, 400);
    }
    // takes effect at once, over what the environment says
    let v = set(&r, json!({ "metricsToken": "sixteen characters or more", "trustProxy": true, "blossom": { "enabled": false } })).await;
    assert!(v.status == 200 && !v.text().contains("sixteen"), "{}", v.text());
    let metrics = async |r: &Relay, t: &str| r.request("GET", "/metrics", &[("Authorization", &format!("Bearer {t}"))], b"").await.status;
    assert_eq!((metrics(&r, "sixteen characters or more").await, metrics(&r, "from-the-environment").await), (200, 401));
    assert!(r.get(&format!("/{}", "ab".repeat(32))).await.text() == "not found");
    let _c = r.connect_with(&[("x-forwarded-for", "9.9.9.9, 8.8.8.8")]).await;
    let l = r.api(&r.owner, "GET", "/admin/api/connections", Value::Null).await.json();
    assert_eq!(l["items"][0]["ip"], "8.8.8.8");
    r.signal("-TERM");
    r.boot().await;
    assert_eq!(metrics(&r, "sixteen characters or more").await, 200);
    // back to the configured value
    let v = set(&r, json!({ "metricsToken": null, "blossom": { "enabled": null } })).await.json();
    assert_eq!(v["changed"], json!(["trustProxy"]));
    assert_eq!(metrics(&r, "from-the-environment").await, 200);
    // a new address is what logins, invites and AUTH use from now on
    let n = "http://relay.test:81";
    assert_eq!(set(&r, json!({ "publicUrl": n })).await.json()["values"]["publicUrl"], n);
    let a = r.request("GET", "/admin/api/server", &[("Authorization", &nip98(&r.owner, &format!("{n}/admin/api/server"), "GET", b""))], b"").await;
    assert_eq!(a.status, 200);
    assert_eq!(r.api(&r.owner, "GET", "/admin/api/server", Value::Null).await.status, 401);
    assert!(r.get("/").await.text().contains("ws://relay.test:81"));
    // the way out when that locked someone out
    r.signal("-TERM");
    assert!(r.cli(&["server", "reset"], "").0);
    r.boot().await;
    assert_eq!(r.api(&r.owner, "GET", "/admin/api/server", Value::Null).await.json()["values"]["publicUrl"], url);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upkeep() {
    let r = Relay::start().await;
    let mut c = r.connect().await;
    for i in 0..5u64 {
        c.accept(&event(&key(1), 1, now() - i * 86400 * 3, &[], &format!("needle {i}"))).await;
    }
    r.settings(json!({ "retention": { "rules": [{ "id": "a", "maxAgeDays": 4 }] } })).await;
    let run = async |t: &str| r.api(&r.owner, "POST", "/admin/api/server/run", json!({ "task": t })).await.json();
    assert_eq!(run("retention").await["deleted"], 3);
    assert_eq!(run("search").await["ok"], true);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(c.query(json!([{ "search": "needle" }])).await.len(), 2);
    let l = r.api(&r.owner, "GET", "/admin/api/server/log", Value::Null).await.json();
    assert!(l["items"].is_array());
    // not a location database
    let u = r.http("/admin/api/server/geoip");
    let g = r.request("PUT", "/admin/api/server/geoip", &[("Authorization", &nip98(&r.owner, &u, "PUT", b""))], b"junk").await;
    assert!(g.status == 400 && !r.dir.join("data/geoip.mmdb").exists());
    let left: Vec<_> = std::fs::read_dir(r.dir.join("data")).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).filter(|f| f.starts_with("upload-") || f.starts_with("backup-")).collect();
    assert!(left.is_empty(), "{left:?}");
}

const PLUGIN: &str = r#"(module (memory (export "memory") 2)
  (data (i32.const 0) "{\"version\":\"VER\"}") (data (i32.const 512) "{\"action\":\"reject\",\"reason\":\"VER\"}")
  (func (export "alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "describe") (result i64) (i64.const 17))
  (func (export "on_event") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const 34))))"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installing_plugins() {
    let r = Relay::start().await;
    let send = async |name: &str, body: &str| {
        let p = format!("/admin/api/plugins/{name}");
        r.request("PUT", &p, &[("Authorization", &nip98(&r.owner, &r.http(&p), "PUT", b""))], body.as_bytes()).await
    };
    for (n, b) in [("Bad%20Name", PLUGIN), ("..%2Fx", PLUGIN), ("junk", "junk")] {
        let x = send(n, b).await;
        assert!(x.status == 400, "{n}: {}", x.text());
    }
    let x = send("gate", &PLUGIN.replace("VER", "1.0")).await;
    assert_eq!(x.status, 200, "{}", x.text());
    let p = x.json()["items"][0].clone();
    assert_eq!((&p["name"], &p["version"], &p["status"], &p["uploaded"]), (&json!("gate"), &json!("1.0"), &json!("disabled"), &json!(true)));
    let mut c = r.connect().await;
    r.api(&r.owner, "POST", "/admin/api/plugins/gate/enable", json!({})).await;
    c.refuse(&note(&key(1), "a"), "blocked: 1.0").await;
    // a new version replaces the running one, a broken one doesn't
    assert_eq!(send("gate", &PLUGIN.replace("VER", "2.0")).await.status, 200);
    c.refuse(&note(&key(1), "b"), "blocked: 2.0").await;
    assert_eq!(send("gate", "broken").await.status, 400);
    c.refuse(&note(&key(1), "c"), "blocked: 2.0").await;
    assert_eq!(r.api(&r.owner, "DELETE", "/admin/api/plugins/gate", json!({})).await.json()["items"], json!([]));
    c.accept(&note(&key(1), "d")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn groups_and_bans() {
    let r = Relay::start().await;
    let own = async |m: &str, p: &str, v: Value| r.api(&r.owner, m, &format!("/admin/api/{p}"), v).await;
    let g = own("POST", "groups", json!({ "id": "club", "name": "Club", "closed": true, "admin": pk(&key(1)) })).await;
    let j = g.json();
    assert_eq!((&j["name"], &j["closed"], &j["memberList"]), (&json!("Club"), &json!(true), &json!([{ "pubkey": pk(&key(1)), "roles": ["admin"] }])), "{j}");
    assert_eq!(own("POST", "groups", json!({ "id": "club" })).await.json()["error"], "group already exists");
    let m = own("PUT", &format!("groups/club/members/{}", pk(&key(2))), json!({ "roles": ["moderator"] })).await.json();
    assert_eq!(m["members"], 2);
    assert_eq!(own("PUT", &format!("groups/club/members/{}", pk(&key(2))), json!({ "roles": ["king"] })).await.status, 400);
    // what isn't mentioned stays
    let e = own("PATCH", "groups/club", json!({ "about": "Rope", "private": true })).await.json();
    assert_eq!((&e["name"], &e["about"], &e["closed"], &e["private"]), (&json!("Club"), &json!("Rope"), &json!(true), &json!(true)));
    let d = own("DELETE", &format!("groups/club/members/{}", pk(&key(2))), json!({})).await.json();
    assert_eq!(d["members"], 1);
    // clients see it as any other group
    let mut c = r.connect().await;
    c.auth(&key(1)).await;
    c.accept(&event(&key(1), 9, now(), &[&["h", "club"]], "hi")).await;
    assert_eq!(c.query(json!([{ "kinds": [39000], "#d": ["club"] }])).await.len(), 1);
    // an event and a file can be refused before anyone has sent them
    let n = note(&key(3), "not yet");
    assert_eq!(own("POST", "events/bans", json!({ "id": n["id"], "reason": "known scam" })).await.status, 200);
    c.refuse(&n, "blocked").await;
    let h = hex(&beamhop::util::sha256(b"file"));
    assert_eq!(own("POST", "media/blocklist", json!({ "sha256": h, "reason": "malware" })).await.status, 200);
    assert_eq!(own("GET", "media/blocklist", Value::Null).await.json()["items"][0]["reason"], "malware");
    assert_eq!(own("POST", "media/blocklist", json!({ "sha256": "x" })).await.status, 400);
    assert_eq!(own("POST", "push/test", json!({})).await.status, 400);
}

async fn make_backup(r: &Relay, k: &Keypair, pass: &str) -> Vec<u8> {
    let p = r.api(k, "POST", "/admin/api/server/backup", json!({ "passphrase": pass })).await;
    assert_eq!(p.status, 200, "{}", p.text());
    for _ in 0..200 {
        let j = r.api(k, "GET", "/admin/api/server/backup", Value::Null).await.json();
        if j["running"] == false {
            let url = j["url"].as_str().unwrap_or_else(|| panic!("{j}")).to_string();
            let path = &url[url.find("/admin").unwrap()..];
            let d = r.request("GET", path, &[("Authorization", &nip98(k, &url, "GET", b""))], b"").await;
            assert_eq!((d.status, d.body.len() as u64), (200, j["size"].as_u64().unwrap()));
            assert!(d.header("content-disposition").unwrap().contains(".beamhop"));
            // it's gone after that
            assert_eq!(r.api(k, "GET", path, Value::Null).await.status, 404);
            return d.body;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the backup took too long");
}
async fn restore(r: &Relay, data: &[u8], pass: &str, address: &str) -> Reply {
    let id = r.api(&r.owner, "POST", "/admin/api/server/restore", json!({ "passphrase": pass, "address": address })).await.json();
    let path = format!("/admin/api/server/restore/{}", id["id"].as_str().unwrap());
    r.request("PUT", &path, &[("Authorization", &nip98(&r.owner, &r.http(&path), "PUT", b""))], data).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_to_another_server() {
    // the old server: its owner and token are configured, everything else was done in the panel
    let mut old = Relay::with(&[("BEAMHOP_METRICS_TOKEN", "from-the-old-server")]).await;
    let (admin, author) = (key(1), key(2));
    let mut c = old.connect().await;
    for i in 0..50 {
        c.accept(&note(&author, &format!("note {i}"))).await;
    }
    old.settings(json!({ "info": { "name": "Moving relay" }, "blossom": { "uploadAccess": "members" } })).await;
    old.api(&old.owner, "PUT", &format!("/admin/api/users/{}/role", pk(&admin)), json!({ "role": "admin" })).await;
    old.api(&old.owner, "POST", "/admin/api/groups", json!({ "id": "club", "name": "Club" })).await;
    old.request("PUT", "/admin/api/plugins/gate", &[("Authorization", &nip98(&old.owner, &old.http("/admin/api/plugins/gate"), "PUT", b""))], PLUGIN.as_bytes()).await;
    let file = b"%PDF-1.4 a file".to_vec();
    let h = hex(&beamhop::util::sha256(&file));
    let exp = (now() + 600).to_string();
    let a = base64::engine::general_purpose::STANDARD.encode(event(&author, 24242, now(), &[&["t", "upload"], &["expiration", &exp], &["x", &h]], "up").to_string());
    let up = old.request("PUT", "/upload", &[("Authorization", &format!("Nostr {a}"))], &file).await;
    assert_eq!(up.status, 201, "{:?}", up.header("x-reason"));
    let own_key = old.request("GET", "/", &[("Accept", "application/nostr+json")], b"").await.json()["self"].clone();
    assert_eq!(old.api(&admin, "POST", "/admin/api/server/backup", json!({})).await.status, 403);
    assert_eq!(old.api(&old.owner, "POST", "/admin/api/server/backup", json!({ "passphrase": "short" })).await.status, 400);
    let open = make_backup(&old, &old.owner, "").await;
    let shut = make_backup(&old, &old.owner, "correct horse").await;
    let secret = std::str::from_utf8(&open[..400]).unwrap_or("").to_string();
    assert!(!secret.contains("secretKey") && open.starts_with(b"beamhop backup 1\n{"));
    let boss = old.owner;

    // a fresh one, with an owner of its own
    let new = Relay::with(&[]).await;
    new.connect().await.accept(&note(&key(9), "was here before")).await;
    let owner = new.owner;
    let mut cut = shut.clone();
    cut.truncate(shut.len() - 100);
    let mut bent = shut.clone();
    let mid = bent.len() / 2;
    bent[mid] ^= 1;
    for (d, pass, why) in [(&b"junk that is long enough"[..], "", "isn't a beamhop backup"), (&shut, "", "passphrase"), (&shut, "wrong horse", "wrong passphrase"), (&cut, "correct horse", "incomplete"), (&bent, "correct horse", ""), (&open[..open.len() - 60], "", "incomplete")] {
        let p = restore(&new, d, pass, "keep").await;
        assert!(p.status == 400 && p.json()["error"].as_str().unwrap().contains(why), "{why}: {}", p.text());
        assert!(!new.dir.join("data/restore").exists());
    }
    assert_eq!(new.connect().await.query(json!([{ "kinds": [1] }])).await.len(), 1);
    let mut watching = new.connect().await;
    let p = restore(&new, &shut, "correct horse", "here").await;
    assert_eq!(p.status, 200, "{}", p.text());
    let notes = p.json()["notes"].to_string();
    assert!(notes.contains("1 uploaded file isn't in the backup") && notes.contains("now goes by"), "{notes}");
    // it restarts by itself
    while watching.next().await.is_some() {}
    for _ in 0..200 {
        if let Ok(mut s) = tokio::net::TcpStream::connect(("127.0.0.1", new.port)).await {
            use tokio::io::AsyncWriteExt;
            let _ = s.write_all(b"").await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut c = new.connect().await;
    assert_eq!(c.query(json!([{ "kinds": [1], "limit": 100 }])).await.len(), 50);
    let i = new.request("GET", "/", &[("Accept", "application/nostr+json")], b"").await.json();
    assert_eq!((&i["name"], &i["self"]), (&json!("Moving relay"), &own_key));
    // both owners, the admin, the group, the plugin and the configured token came along
    for k in [&owner, &boss] {
        assert_eq!(new.api(k, "GET", "/admin/api/server", Value::Null).await.status, 200);
    }
    assert_eq!(new.api(&admin, "GET", "/admin/api/settings", Value::Null).await.status, 200);
    assert_eq!(new.api(&owner, "GET", "/admin/api/groups/club", Value::Null).await.json()["name"], "Club");
    assert_eq!(new.api(&owner, "GET", "/admin/api/plugins", Value::Null).await.json()["items"][0]["name"], "gate");
    assert_eq!(new.request("GET", "/metrics", &[("Authorization", "Bearer from-the-old-server")], b"").await.status, 200);
    // the file is there as soon as the folder was copied
    assert_eq!(new.get(&format!("/{h}")).await.status, 404);
    assert!(std::process::Command::new("cp").arg("-r").arg(old.dir.join("data/blobs")).arg(new.dir.join("data/")).status().unwrap().success());
    assert_eq!(new.get(&format!("/{h}")).await.body, file);
    // the data from before can be thrown away
    assert!(new.dir.join("data/before-restore/db/data.mdb").exists() && !new.dir.join("data/restore").exists());
    assert_eq!(new.api(&owner, "GET", "/admin/api/server", Value::Null).await.json()["beforeRestore"], true);
    assert_eq!(new.api(&owner, "DELETE", "/admin/api/server/restore", json!({})).await.json()["beforeRestore"], false);

    // on the command line, also while the old one runs; here the address moves along
    let to = old.dir.join("x.beamhop");
    let (ok, out) = old.cli(&["backup", to.to_str().unwrap()], "");
    assert!(ok && out.contains("not encrypted") && out.contains("1 uploaded file is not part of it"), "{out}");
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_beamhop")).args(["backup", "y"]).env_clear().env("BEAMHOP_DATA_DIR", old.dir.join("data")).current_dir(&old.dir).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("another configuration") && !old.dir.join("y").exists());
    let mut third = Relay::with(&[]).await;
    let (ok, out) = third.cli(&["restore", to.to_str().unwrap()], "");
    assert!(!ok && out.contains("already using"), "{out}");
    third.signal("-TERM");
    let (ok, out) = third.cli(&["restore", to.to_str().unwrap()], "");
    assert!(ok && out.contains("with 5") && out.contains(&format!("goes by {}", old.http(""))), "{out}");
    third.boot().await;
    assert_eq!(third.connect().await.query(json!([{ "kinds": [1], "limit": 100 }])).await.len(), 50);
    let url = old.http("/admin/api/server");
    let v = third.request("GET", "/admin/api/server", &[("Authorization", &nip98(&boss, &url, "GET", b""))], b"").await.json();
    assert_eq!(v["values"]["publicUrl"], json!(old.http("")));
    old.signal("-TERM");
}
