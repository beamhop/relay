//! NIP-01 and the other relay NIPs, over real connections.
mod common;
use beamhop::util::now;
use common::*;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_and_query() {
    let r = Relay::start().await;
    let (mut a, mut b) = (r.connect().await, r.connect().await);
    let t = now();
    for i in 0..5u64 {
        a.accept(&event(&key(1), 1, t - 10 + i, &[&["t", "x"], &["e", &"ab".repeat(32)]], &format!("n{i}"))).await;
    }
    assert_eq!(b.contents(json!([{ "limit": 2 }])).await, ["n4", "n3"]);
    assert_eq!(b.contents(json!([{ "#t": ["x"], "until": t - 9 }])).await, ["n1", "n0"]);
    assert_eq!(b.contents(json!([{ "#e": ["ab".repeat(32)], "since": t - 7, "authors": [pk(&key(1))] }])).await, ["n4", "n3"]);
    assert!(b.query(json!([{ "authors": [pk(&key(2))] }])).await.is_empty());
    // stored exactly as signed, unicode and control characters included
    let odd = event(&key(1), 1, t, &[&["alt", "a\"b\\\n\u{1}"]], "tab\t \u{7f} 🎉 \u{2028} </script>");
    a.accept(&odd).await;
    assert_eq!(b.query(json!([{ "ids": [odd["id"]] }])).await, std::slice::from_ref(&odd));
    assert_eq!(a.publish(&odd).await, (true, "duplicate: already have this event".into()));
    // live delivery once per subscription, in both the stored and the live part
    assert_eq!(b.open("live", json!([{ "kinds": [1], "limit": 1 }, { "#t": ["y"], "limit": 0 }])).await.len(), 1);
    let e = event(&key(3), 1, t, &[&["t", "y"]], "live");
    a.accept(&e).await;
    assert_eq!(b.recv().await, json!(["EVENT", "live", e]));
    b.silent().await;
    // replacing a subscription drops the old filters
    assert!(b.open("live", json!([{ "kinds": [7], "limit": 0 }])).await.is_empty());
    a.accept(&note(&key(3), "not for b")).await;
    b.silent().await;
    b.send(json!(["CLOSE", "live"])).await;
    a.accept(&event(&key(3), 7, t, &[], "+")).await;
    b.silent().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_input() {
    let r = Relay::start().await;
    let mut c = r.connect().await;
    for bad in ["nope", "{}", "[]", "[1]", "[\"WHAT\"]", "[\"EVENT\"]", "[\"REQ\"]", "[\"REQ\",5]"] {
        c.raw(bad).await;
        assert_eq!(c.recv().await[0], "NOTICE", "{bad}");
    }
    for (f, why) in [(json!({ "ids": ["xy"] }), "invalid"), (json!({ "kinds": ["1"] }), "invalid"), (json!({ "limit": -1 }), "invalid"), (json!({ "bogus": [] }), "invalid"), (json!([]), "invalid")] {
        c.send(json!(["REQ", "s", f])).await;
        let m = c.recv().await;
        assert!(m[0] == "CLOSED" && m[1] == "s" && m[2].as_str().unwrap().starts_with(why), "{m}");
    }
    c.send(json!(["REQ", "x".repeat(65), {}])).await;
    assert_eq!(c.recv().await[0], "CLOSED");
    let good = note(&key(1), "hi");
    let edit = |k: &str, v: serde_json::Value| {
        let mut e = good.clone();
        e[k] = v;
        e
    };
    c.refuse(&edit("content", json!("changed")), "invalid: bad event id").await;
    c.refuse(&edit("sig", json!("00".repeat(64))), "invalid: bad event id or signature").await;
    c.refuse(&edit("kind", json!(70000)), "invalid: bad kind").await;
    c.refuse(&edit("created_at", json!("now")), "invalid: bad created_at").await;
    c.refuse(&edit("tags", json!([[1]])), "invalid: tags").await;
    c.refuse(&event(&key(1), 1, now() + 5000, &[], ""), "invalid: created_at").await;
    c.refuse(&event(&key(1), 1, now(), &[&["expiration", "5"]], ""), "invalid: event has expired").await;
    c.refuse(&event(&key(1), 1, now(), &[], &"x".repeat(70_000)), "invalid: event is too large").await;
    c.refuse(&event(&key(1), 1, now(), &[], "a\0b"), "invalid: content must not contain NUL").await;
    c.raw(&format!("[\"EVENT\",{}]", good.to_string().replace("\"hi\"", "\"\\ud800\""))).await;
    assert_eq!(c.recv().await[2], false);
    // too big for any message: told why, then closed
    c.raw(&format!("[\"EVENT\",\"{}\"]", "x".repeat(200_000))).await;
    assert_eq!(c.recv().await[0], "NOTICE");
    assert!(matches!(c.next().await, Some(Message::Close(Some(f))) if u16::from(f.code) == 1009));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kinds() {
    let r = Relay::start().await;
    let (mut a, mut b) = (r.connect().await, r.connect().await);
    let (k, t) = (key(1), now());
    // replaceable
    a.accept(&event(&k, 0, t - 5, &[], "old")).await;
    a.accept(&event(&k, 0, t, &[], "new")).await;
    assert_eq!(a.publish(&event(&k, 0, t - 3, &[], "late")).await, (true, "duplicate: a newer version of this event exists".into()));
    assert_eq!(b.contents(json!([{ "kinds": [0] }])).await, ["new"]);
    // addressable, per d tag
    for (d, at, c) in [("a", 5, "a1"), ("b", 4, "b1"), ("a", 1, "a2")] {
        a.accept(&event(&k, 30023, t - at, &[&["d", d]], c)).await;
    }
    assert_eq!(b.contents(json!([{ "kinds": [30023] }])).await, ["a2", "b1"]);
    // ephemeral: delivered, never stored, once
    b.open("e", json!([{ "kinds": [20001] }])).await;
    let e = event(&k, 20001, t, &[], "psst");
    a.accept(&e).await;
    assert_eq!(b.recv().await[2], e);
    assert!(a.publish(&e).await.1.starts_with("duplicate"));
    b.silent().await;
    assert!(a.query(json!([{ "kinds": [20001] }])).await.is_empty());
    // NIP-09
    let mine = note(&k, "mine");
    let other = note(&key(2), "other");
    a.accept(&mine).await;
    a.accept(&other).await;
    let ids = [mine["id"].as_str().unwrap(), other["id"].as_str().unwrap()];
    a.accept(&event(&k, 5, t, &[&["e", ids[0]], &["e", ids[1]], &["a", &format!("30023:{}:a", pk(&k))]], "")).await;
    assert_eq!(b.contents(json!([{ "kinds": [1, 30023] }])).await, ["other", "b1"]);
    a.refuse(&mine, "blocked: this event has been deleted").await;
    a.refuse(&event(&k, 30023, t - 1, &[&["d", "a"]], "a2"), "blocked").await;
    a.accept(&event(&k, 30023, t + 1, &[&["d", "a"]], "a3")).await;
    // a deletion that arrives before its target
    let later = note(&k, "later");
    a.accept(&event(&k, 5, t, &[&["e", later["id"].as_str().unwrap()]], "early")).await;
    a.refuse(&later, "blocked").await;
    // NIP-40
    let soon = event(&k, 1, t, &[&["expiration", &(t + 2).to_string()]], "soon gone");
    a.accept(&soon).await;
    assert_eq!(b.query(json!([{ "ids": [soon["id"]] }])).await.len(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(3100)).await;
    assert!(b.query(json!([{ "ids": [soon["id"]] }])).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_and_private_messages() {
    let r = Relay::start().await;
    let (alice, bob, eve) = (key(1), key(2), key(3));
    let (mut a, mut b, mut e) = (r.connect().await, r.connect().await, r.connect().await);
    // anonymous readers are asked to authenticate, others just don't see them
    e.send(json!(["REQ", "s", { "kinds": [4, 1059] }])).await;
    assert!(e.recv().await[2].as_str().unwrap().starts_with("auth-required"));
    b.auth(&bob).await;
    e.auth(&eve).await;
    b.open("in", json!([{ "#p": [pk(&bob)] }])).await;
    e.open("in", json!([{ "#p": [pk(&bob)] }])).await;
    let dm = event(&alice, 4, now(), &[&["p", &pk(&bob)]], "secret");
    let wrap = event(&key(9), 1059, now(), &[&["p", &pk(&bob)]], "wrapped");
    a.accept(&dm).await;
    a.accept(&wrap).await;
    assert_eq!([b.recv().await[2].clone(), b.recv().await[2].clone()], [dm.clone(), wrap.clone()]);
    e.silent().await;
    assert!(e.query(json!([{ "ids": [dm["id"], wrap["id"]] }])).await.is_empty());
    assert_eq!(b.query(json!([{ "ids": [dm["id"], wrap["id"]] }])).await.len(), 2);
    assert!(a.query(json!([{ "ids": [dm["id"]] }])).await.is_empty());
    // counts don't leak them either
    assert_eq!(e.count(json!({})).await, 0);
    assert_eq!(b.count(json!({})).await, 2);
    assert!(e.count(json!({ "kinds": [1059], "#p": [pk(&bob)] })).await.as_str().unwrap().starts_with("restricted"));
    // a recipient can delete a gift wrap (NIP-59)
    b.accept(&event(&bob, 5, now(), &[&["e", wrap["id"].as_str().unwrap()]], "")).await;
    assert_eq!(b.query(json!([{ "kinds": [1059], "#p": [pk(&bob)] }])).await.len(), 0);
    // bad AUTH events
    for (tags, why) in [([["relay", r.ws().as_str()], ["challenge", "wrong"]], "invalid: challenge"), ([["relay", "wss://other"], ["challenge", e.challenge.clone().as_str()]], "invalid: relay")] {
        let ev = event(&alice, 22242, now(), &[&tags[0], &tags[1]], "");
        e.send(json!(["AUTH", ev])).await;
        assert!(e.ok(&ev).await.1.starts_with(why));
    }
    // NIP-70
    let p = event(&alice, 1, now(), &[&["-"]], "protected");
    a.refuse(&p, "auth-required").await;
    e.refuse(&p, "restricted").await;
    a.auth(&alice).await;
    a.accept(&p).await;
    e.refuse(&event(&eve, 6, now(), &[], &p.to_string()), "blocked: reposts").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn count_search_and_vanish() {
    let r = Relay::start().await;
    let mut c = r.connect().await;
    let (k, t) = (key(1), now());
    for i in 0..20u64 {
        c.accept(&event(&k, if i % 2 == 0 { 1 } else { 7 }, t - i, &[&["t", "a"]], if i == 4 { "The Quick brown fox" } else { "nothing here" })).await;
    }
    assert_eq!(c.count(json!({ "kinds": [1] })).await, 10);
    assert_eq!(c.count(json!({ "#t": ["a"], "kinds": [7], "since": t - 3 })).await, 2);
    assert_eq!(c.count(json!({ "authors": [pk(&k)] })).await, 20);
    let live = event(&key(2), 1, t, &[], "quick reply");
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert_eq!(c.open("s", json!([{ "search": "quick FOX language:en" }])).await.len(), 1);
    assert_eq!(c.contents(json!([{ "search": "quic" }])).await, ["The Quick brown fox"]);
    c.open("s", json!([{ "search": "quick" }])).await;
    c.send(json!(["EVENT", live])).await;
    let (x, y) = (c.recv().await, c.recv().await);
    assert!([&x, &y].iter().any(|m| m[0] == "EVENT" && m[2] == live), "{x} {y}");
    // NIP-62
    c.refuse(&event(&k, 62, t, &[&["relay", "wss://elsewhere"]], ""), "invalid: request to vanish").await;
    c.accept(&event(&k, 62, t, &[&["relay", &r.ws()]], "bye")).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(c.contents(json!([{ "authors": [pk(&k)] }])).await, ["bye"]);
    c.refuse(&event(&k, 1, t - 1, &[], "back"), "blocked: pubkey has requested to vanish").await;
    c.accept(&event(&k, 1, t + 1, &[], "new life")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn negentropy_sync() {
    use negentropy::{Id, Negentropy, NegentropyStorageVector};
    let r = Relay::start().await;
    let mut c = r.connect().await;
    let mut mine = NegentropyStorageVector::new();
    let mut missing = Vec::new();
    let t = now();
    for i in 0..100u64 {
        let e = event(&key(1), 1, t - i, &[], &i.to_string());
        c.accept(&e).await;
        let id = beamhop::util::unhex::<32>(e["id"].as_str().unwrap()).unwrap();
        if i % 10 == 0 { missing.push(Id::from_byte_array(id)) } else { mine.insert(t - i, Id::from_byte_array(id)).unwrap() }
    }
    mine.seal().unwrap();
    let mut n = Negentropy::owned(mine, 0).unwrap();
    let mut out = n.initiate().unwrap();
    let (mut have, mut need) = (vec![], vec![]);
    c.send(json!(["NEG-OPEN", "n", { "kinds": [1] }, beamhop::util::hex(&out)])).await;
    loop {
        let m = c.recv().await;
        assert_eq!(m[0], "NEG-MSG", "{m}");
        match n.reconcile_with_ids(&beamhop::util::unhex_vec(m[2].as_str().unwrap()).unwrap(), &mut have, &mut need).unwrap() {
            Some(o) => out = o,
            None => break,
        }
        c.send(json!(["NEG-MSG", "n", beamhop::util::hex(&out)])).await;
    }
    need.sort();
    missing.sort();
    assert!(have.is_empty() && need == missing, "{} {}", have.len(), need.len());
    c.send(json!(["NEG-CLOSE", "n"])).await;
    c.send(json!(["NEG-MSG", "n", "61"])).await;
    assert_eq!(c.recv().await[0], "NEG-ERR");
}

/// A sync may take many rounds, but no more of the query threads' time than queries may.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn negentropy_is_limited() {
    // inside this process, to use up an address's time without taking it
    let mut r = Relay::start().await;
    r.signal("-TERM");
    let l = beamhop::http::listen("127.0.0.1", 0).unwrap();
    r.port = l.local_addr().unwrap().port();
    let c = beamhop::config::Config { data_dir: r.dir.join("inner"), public_url: Some(r.http("")), ..Default::default() };
    let (app, _) = beamhop::app::App::open(c, tokio::runtime::Handle::current()).unwrap();
    app.update_settings(&json!({ "limits": { "reqPerMinute": 5 } })).await.unwrap();
    tokio::spawn(beamhop::http::run(app.clone(), l));
    let mut c = r.connect().await;
    c.accept(&note(&key(1), "x")).await;
    // one range over everything, with a fingerprint that never matches
    let m = format!("61000001{}", "00".repeat(16));
    c.send(json!(["NEG-OPEN", "n", {}, m])).await;
    assert_eq!(c.recv().await[0], "NEG-MSG");
    for _ in 0..200 {
        c.send(json!(["NEG-MSG", "n", m])).await;
        assert_eq!(c.recv().await[0], "NEG-MSG");
    }
    let other = beamhop::hub::Conn::new(u64::MAX, "127.0.0.1".parse().unwrap(), "", false);
    app.charge_query(&other, std::time::Duration::from_secs(60));
    for (q, no) in [(json!(["NEG-MSG", "n", m]), "NEG-ERR"), (json!(["NEG-OPEN", "o", {}, m]), "NEG-ERR"), (json!(["REQ", "q", {}]), "CLOSED")] {
        c.send(q).await;
        let a = c.recv().await;
        assert!(a[0] == no && a[2].as_str().unwrap().starts_with("rate-limited: your queries take too long"), "{a}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn durable_across_kill() {
    let mut r = Relay::start().await;
    let mut c = r.connect().await;
    let evs: Vec<_> = (0..200).map(|i| note(&key(1 + (i % 9) as u8), &i.to_string())).collect();
    for e in &evs[..100] {
        c.send(json!(["EVENT", e])).await;
    }
    let mut acked = 0;
    while acked < 60 {
        if c.recv().await[0] == "OK" { acked += 1 }
    }
    r.signal("-KILL");
    r.boot().await;
    let mut c = r.connect().await;
    assert!(c.query(json!([{ "limit": 500 }])).await.len() >= acked);
    for e in &evs[100..] {
        c.accept(e).await;
    }
    // a polite stop says goodbye and exits cleanly
    let h = tokio::spawn(async move { loop { if let Some(Message::Close(f)) = c.next().await { return u16::from(f.unwrap().code) } } });
    assert!(tokio::task::block_in_place(|| r.signal("-TERM")).success());
    assert_eq!(h.await.unwrap(), 1001);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_surface() {
    let r = Relay::start().await;
    let n = r.request("GET", "/", &[("Accept", "application/nostr+json")], b"").await;
    assert_eq!((n.status, n.header("access-control-allow-origin")), (200, Some("*")));
    assert!(n.json()["supported_nips"].as_array().unwrap().contains(&json!(77)));
    assert!(r.get("/").await.text().contains(&r.ws()));
    assert_eq!(r.get("/health").await.json()["status"], "ok");
    assert!(r.get("/metrics").await.text().contains("beamhop_connections 0"));
    assert_eq!(r.request("GET", "/metrics", &[("X-Forwarded-For", "1.2.3.4")], b"").await.status, 401);
    assert_eq!(r.get("/.well-known/nostr.json?name=x").await.json()["names"], json!({}));
    assert_eq!(r.get("/nope").await.status, 404);
    let h = r.request("HEAD", "/health/live", &[], b"").await;
    assert!(h.status == 200 && h.body.is_empty());
}
