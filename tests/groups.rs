//! NIP-29 groups and WASM plugins.
mod common;
use beamhop::util::now;
use common::*;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_life() {
    let r = Relay::start().await;
    let (boss, ann, eve) = (key(1), key(2), key(3));
    let (mut b, mut a, mut e) = (r.connect().await, r.connect().await, r.connect().await);
    a.auth(&ann).await;
    let ev = |k: &secp256k1::Keypair, kind: u16, tags: &[&[&str]], c: &str| {
        let mut t: Vec<&[&str]> = vec![&["h", "club"]];
        t.extend(tags);
        event(k, kind, now(), &t, c)
    };
    b.refuse(&ev(&boss, 9, &[], "hi"), "invalid: group not found").await;
    b.accept(&ev(&boss, 9007, &[&["name", "Club"], &["closed"]], "")).await;
    b.refuse(&ev(&eve, 9007, &[], ""), "duplicate: group already exists").await;
    let meta = e.query(json!([{ "kinds": [39000], "#d": ["club"] }])).await;
    assert!(meta[0]["tags"].as_array().unwrap().contains(&json!(["name", "Club"])) && meta[0]["tags"].as_array().unwrap().contains(&json!(["closed"])));
    // joining a closed group: with a code, or not at all
    a.refuse(&ev(&ann, 9021, &[], "please"), "restricted: join request pending").await;
    b.accept(&ev(&boss, 9009, &[&["code", "sesame-1"]], "")).await;
    e.refuse(&ev(&eve, 9021, &[&["code", "wrong-one"]], ""), "restricted").await;
    a.accept(&ev(&ann, 9021, &[&["code", "sesame-1"]], "")).await;
    e.refuse(&ev(&eve, 9021, &[&["code", "sesame-1"]], "again"), "restricted").await;
    // invite codes are for the group's admins only
    assert!(e.query(json!([{ "kinds": [9009] }])).await.is_empty());
    let members = e.query(json!([{ "kinds": [39002], "#d": ["club"] }])).await;
    assert_eq!(members[0]["tags"].as_array().unwrap().len(), 3);
    // powers
    a.refuse(&ev(&ann, 9001, &[&["p", &pk(&boss)]], ""), "restricted: insufficient").await;
    b.accept(&ev(&boss, 9000, &[&["p", &pk(&ann), "moderator"]], "")).await;
    a.refuse(&ev(&ann, 9001, &[&["p", &pk(&boss)]], ""), "restricted: only group admins").await;
    // private: members only, stored, live and counted
    b.accept(&ev(&boss, 9002, &[&["name", "Club"], &["private"], &["restricted"]], "")).await;
    e.open("live", json!([{ "#h": ["club"] }])).await;
    let secret = ev(&ann, 9, &[], "members only");
    a.accept(&secret).await;
    e.silent().await;
    e.refuse(&ev(&eve, 9, &[], "let me in"), "restricted: not a member").await;
    assert!(e.query(json!([{ "ids": [secret["id"]] }])).await.is_empty());
    assert_eq!(a.query(json!([{ "ids": [secret["id"]] }])).await.len(), 1);
    assert_eq!(e.count(json!({ "kinds": [9] })).await, 0);
    assert!(e.count(json!({ "#h": ["club"] })).await.as_str().unwrap().starts_with("auth-required"));
    // removing a message is final
    b.accept(&ev(&boss, 9005, &[&["e", secret["id"].as_str().unwrap()]], "")).await;
    a.refuse(&secret, "blocked").await;
    // old control events can't be replayed
    a.refuse(&event(&boss, 9001, now() - 700, &[&["h", "club"], &["p", &pk(&ann)]], ""), "invalid: group control events must be recent").await;
    a.refuse(&event(&eve, 39000, now(), &[&["d", "club"]], ""), "restricted: group metadata").await;
    a.accept(&ev(&ann, 9022, &[], "")).await;
    assert!(a.query(json!([{ "#h": ["club"], "kinds": [9000] }])).await.is_empty());
    // it all survives a restart
    let mut r = r;
    r.signal("-TERM");
    r.boot().await;
    let g = r.api(&r.owner, "GET", "/admin/api/groups/club", Value::Null).await.json();
    assert_eq!((g["private"].as_bool(), g["members"].as_u64()), (Some(true), Some(1)), "{g}");
    assert_eq!(r.api(&r.owner, "DELETE", "/admin/api/groups/club", Value::Null).await.status, 200);
    let mut c = r.connect().await;
    assert!(c.query(json!([{}])).await.is_empty());
}

/// Rejects content containing "bad", hides kind 7777 from everyone, loops forever on "spin".
const WAT: &str = r#"(module
  (memory (export "memory") 2)
  (global $top (mut i32) (i32.const 4096))
  (data (i32.const 0) "{\"version\":\"1\",\"description\":\"test\",\"settingsSchema\":{\"type\":\"object\",\"properties\":{\"n\":{\"type\":\"integer\",\"default\":3,\"minimum\":0}}}}")
  (data (i32.const 512) "{\"action\":\"reject\",\"reason\":\"no bad words\"}")
  (func (export "alloc") (param i32) (result i32)
    (if (i32.gt_u (i32.add (global.get $top) (local.get 0)) (i32.const 131072)) (then (global.set $top (i32.const 4096))))
    (global.get $top) (global.set $top (i32.add (global.get $top) (local.get 0))))
  (func (export "describe") (result i64) (i64.const 133))
  (func $find (param $at i32) (param $n i32) (param $w i32) (result i32) (local $end i32)
    (local.set $end (i32.sub (i32.add (local.get $at) (local.get $n)) (i32.const 4)))
    (loop $l
      (if (i32.eq (i32.load (local.get $at)) (local.get $w)) (then (return (i32.const 1))))
      (local.set $at (i32.add (local.get $at) (i32.const 1)))
      (br_if $l (i32.lt_u (local.get $at) (local.get $end))))
    (i32.const 0))
  (func (export "on_event") (param i32 i32) (result i64)
    (if (call $find (local.get 0) (local.get 1) (i32.const 0x6e697073)) (then (loop $x (br $x))))
    (if (result i64) (call $find (local.get 0) (local.get 1) (i32.const 0x20646162)) (then (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const 43))) (else (i64.const 0))))
  (func (export "can_read") (param i32 i32) (result i32)
    (i32.eqz (call $find (local.get 0) (local.get 1) (i32.const 0x37373737)))))"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugins() {
    let mut r = Relay::start().await;
    std::fs::create_dir_all(r.dir.join("data/plugins")).unwrap();
    std::fs::write(r.dir.join("data/plugins/test.wasm"), WAT).unwrap();
    std::fs::write(r.dir.join("data/plugins/broken.wasm"), "nope").unwrap();
    let spam = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/target/wasm32-unknown-unknown/release/spam_filter.wasm");
    if spam.exists() {
        std::fs::copy(&spam, r.dir.join("data/plugins/spam-filter.wasm")).unwrap();
    }
    r.signal("-TERM");
    r.boot().await;
    let mut c = r.connect().await;
    c.accept(&note(&key(1), "bad words are fine while it's off")).await;
    let set = async |r: &Relay, n: &str, w: &str| r.api(&r.owner, "POST", &format!("/admin/api/plugins/{n}/{w}"), json!({})).await;
    assert_eq!(set(&r, "broken", "enable").await.status, 400);
    let l = set(&r, "test", "enable").await;
    assert_eq!(l.status, 200, "{}", l.text());
    let t = l.json()["items"].as_array().unwrap().iter().find(|p| p["name"] == "test").unwrap().clone();
    assert_eq!((t["status"].as_str(), t["version"].as_str()), (Some("running"), Some("1")));
    c.refuse(&note(&key(1), "a bad thing"), "blocked: no bad words").await;
    c.accept(&note(&key(1), "a good thing")).await;
    c.open("live", json!([{ "kinds": [7777, 7] }])).await;
    let hidden = event(&key(1), 7777, now(), &[], "");
    c.accept(&hidden).await;
    c.silent().await;
    assert!(c.query(json!([{ "ids": [hidden["id"]] }])).await.is_empty());
    assert_eq!(c.count(json!({ "kinds": [7777] })).await, 0);
    // settings are checked against the plugin's schema
    let s = async |v: Value| r.api(&r.owner, "PATCH", "/admin/api/plugins/test/settings", json!({ "values": v })).await;
    assert_eq!(s(json!({ "n": "x" })).await.status, 400);
    assert_eq!(s(json!({ "n": 5 })).await.json()["values"]["n"], 5);
    // one that hangs is stopped, refuses the event, and works again afterwards
    c.refuse(&note(&key(1), "spin"), "error: a relay policy failed").await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    c.refuse(&note(&key(1), "still no bad words"), "blocked: no bad words").await;
    // enabled plugins come back after a restart
    r.signal("-TERM");
    r.boot().await;
    let mut c = r.connect().await;
    c.refuse(&note(&key(1), "a bad thing 2"), "blocked: no bad words").await;
    assert_eq!(set(&r, "test", "disable").await.status, 200);
    c.accept(&note(&key(1), "a bad thing 3")).await;
    if spam.exists() {
        assert_eq!(set(&r, "spam-filter", "enable").await.status, 200);
        let mut refused = 0;
        for i in 30..36 {
            refused += !c.publish(&note(&key(i), "Buy these coins now before they are gone forever")).await.0 as u32;
        }
        assert_eq!(refused, 3);
    }
}
