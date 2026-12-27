//! Keeping the events in Postgres. Needs BEAMHOP_TEST_POSTGRES=postgres://user:password@host/database; every test makes
//! schemas of its own there. Without it, these tests do nothing.
mod common;
use beamhop::util::{hex, now, random};
use common::*;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

fn url() -> Option<String> {
    std::env::var("BEAMHOP_TEST_POSTGRES").ok().filter(|u| !u.is_empty())
}
fn schema() -> String {
    format!("t{}", hex(&random::<8>()))
}
async fn put(r: &Relay, v: Value) -> Reply {
    r.api(&r.owner, "PUT", "/admin/api/database", v).await
}
async fn view(r: &Relay) -> Value {
    r.api(&r.owner, "GET", "/admin/api/database", Value::Null).await.json()
}
/// Waits for a copy to end and returns the view.
async fn moved(r: &Relay) -> Value {
    for _ in 0..600 {
        let v = view(r).await;
        if v["move"]["running"] == false {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the copy took too long: {}", view(r).await);
}
async fn all(r: &Relay) -> Vec<String> {
    let mut c = r.connect().await;
    let mut v: Vec<String> = c.query(json!([{ "limit": 5000 }])).await.iter().map(|e| e["id"].as_str().unwrap().into()).collect();
    v.sort();
    v
}
async fn search(r: &Relay, q: &str) -> usize {
    r.connect().await.query(json!([{ "search": q }])).await.len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn there_and_back() {
    let Some(url) = url() else { return };
    let schema = schema();
    let mut r = Relay::start().await;
    r.settings(json!({ "limits": { "eventsPerMinute": 0, "reqPerMinute": 0, "maxLimit": 5000 } })).await;
    let mut c = r.connect().await;
    let mut notes = vec![];
    for i in 0..700u64 {
        let e = event(&key(1 + (i % 5) as u8), 1, now() - 3600 + i * 2, &[&["t", if i % 2 == 0 { "even" } else { "odd" }]], &format!("note number{i}"));
        c.send(json!(["EVENT", e])).await;
        notes.push(e);
    }
    for e in &notes {
        assert!(c.ok(e).await.0);
    }
    c.accept(&event(&key(1), 0, now() - 50, &[], "{\"name\":\"old\"}")).await;
    let gone = &notes[3];
    c.accept(&event(&key(4), 5, now(), &[&["e", gone["id"].as_str().unwrap()]], "")).await;
    r.api(&r.owner, "POST", "/admin/api/groups", json!({ "id": "club", "name": "Club" })).await;

    // only owners, and only addresses that work
    r.api(&r.owner, "PUT", &format!("/admin/api/users/{}/role", pk(&key(9))), json!({ "role": "admin" })).await;
    assert_eq!(r.api(&key(9), "GET", "/admin/api/database", Value::Null).await.status, 403);
    let t = r.api(&r.owner, "POST", "/admin/api/database/test", json!({ "url": url, "schema": schema })).await.json();
    assert!(t["ok"] == true && t["holds"].is_null() && t["server"].as_str().unwrap().contains("PostgreSQL"), "{t}");
    for bad in ["mysql://a@b/c", "postgres://a@127.0.0.1:1/x"] {
        let e = r.api(&r.owner, "POST", "/admin/api/database/test", json!({ "url": bad })).await;
        assert!(e.status == 400 && e.json()["code"] == "database_error", "{}", e.text());
        assert_eq!(put(&r, json!({ "to": "postgres", "url": bad })).await.status, 400);
    }

    // people go on writing, deleting and listening while it moves
    let mut live = r.connect().await;
    live.open("live", json!([{ "kinds": [1], "#t": ["busy"] }])).await;
    let done = Arc::new(AtomicBool::new(false));
    let (ws, stop) = (r.connect().await, done.clone());
    let busy = tokio::spawn(async move {
        let mut c = ws;
        let mut kept = vec![];
        let mut i = 0;
        while !stop.load(Relaxed) || i < 100 {
            let e = event(&key(7), 1, now(), &[&["t", "busy"]], &format!("busy {i}"));
            c.accept(&e).await;
            if i % 3 == 0 {
                c.accept(&event(&key(7), 5, now(), &[&["e", e["id"].as_str().unwrap()]], "")).await;
            } else {
                kept.push(e["id"].as_str().unwrap().to_string());
            }
            i += 1;
        }
        (i, kept)
    });
    let v = put(&r, json!({ "to": "postgres", "url": url, "schema": schema })).await;
    assert_eq!(v.status, 200, "{}", v.text());
    assert_eq!(put(&r, json!({ "to": "postgres", "url": url, "schema": schema })).await.status, 400);
    let v = moved(&r).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    done.store(true, Relaxed);
    let (sent, kept) = busy.await.unwrap();
    assert!(v["engine"] == "postgres" && v["move"]["error"].is_null() && v["move"]["done"].as_u64().unwrap() >= 700, "{v}");
    for i in 0..sent {
        assert_eq!(live.recv().await[2]["content"], format!("busy {i}"));
    }
    let mut stored = c.query(json!([{ "#t": ["busy"], "kinds": [1], "limit": 5000 }])).await.iter().map(|e| e["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    stored.sort();
    let mut kept = kept;
    kept.sort();
    assert_eq!(stored, kept);

    // everything works as before
    assert_eq!(c.count(json!({ "#t": ["even"] })).await, 350);
    assert_eq!(c.contents(json!([{ "kinds": [1], "#t": ["even", "odd"], "limit": 2 }])).await, ["note number699", "note number698"]);
    c.refuse(gone, "blocked").await;
    assert_eq!(c.publish(&notes[5]).await, (true, "duplicate: already have this event".into()));
    c.accept(&event(&key(1), 0, now() - 40, &[], "{\"name\":\"new\"}")).await;
    assert_eq!(c.contents(json!([{ "kinds": [0] }])).await, ["{\"name\":\"new\"}"]);
    c.accept(&event(&key(3), 1, now(), &[], "written in postgres")).await;
    let h = r.api(&r.owner, "PATCH", "/admin/api/groups/club", json!({ "name": "Renamed" })).await;
    assert!(h.status == 200 && c.query(json!([{ "kinds": [39000], "#d": ["club"] }])).await[0]["tags"].to_string().contains("Renamed"));
    assert_eq!(search(&r, "number642").await, 1);
    for _ in 0..100 {
        if search(&r, "postgres").await == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(search(&r, "postgres").await, 1);
    let s = r.api(&r.owner, "GET", "/admin/api/system", Value::Null).await.json();
    assert_eq!(s["dbEngine"], "postgres");
    assert_eq!(s["events"].as_u64().unwrap() as usize, all(&r).await.len());
    assert!(!view(&r).await.to_string().contains("password\":"));

    // a restart, also after a crash
    let before = all(&r).await;
    r.signal("-KILL");
    r.boot().await;
    assert_eq!(all(&r).await, before);
    r.connect().await.accept(&note(&key(5), "after the crash")).await;
    r.signal("-TERM");
    let out = r.cli(&["export"], "");
    assert!(out.0 && out.1.contains("after the crash") && out.1.contains("note number42\""));
    r.boot().await;
    // a command can't write behind the server's back
    let n = note(&key(6), "imported").to_string();
    assert!(!r.cli(&["import"], &n).0);

    // stopping when nothing runs has no later effect
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/database/stop", json!({})).await.status, 200);
    // a backup holds what is in Postgres, and is restored into the built-in database
    let file = r.dir.join("b.beamhop");
    let b = r.cli(&["backup", file.to_str().unwrap()], "");
    assert!(b.0, "{}", b.1);
    let expect = all(&r).await;
    let mut other = Relay::start().await;
    other.signal("-TERM");
    let o = other.cli(&["restore", file.to_str().unwrap(), "--address", "here"], "");
    assert!(o.0 && o.1.contains("built-in database here"), "{}", o.1);
    other.boot().await;
    let v = view(&other).await;
    assert!(v["engine"] == "lmdb" && v["postgres"].is_null());
    assert_eq!(all(&other).await, expect);
    // it's another relay now: it can't take the first one's database
    let t = put(&other, json!({ "to": "postgres", "url": url, "schema": schema, "existing": "erase" })).await;
    assert!(t.status == 400 && t.text().contains("another relay is using"), "{}", t.text());

    // and back, with what happened meanwhile
    c = r.connect().await;
    c.accept(&event(&key(1), 5, now(), &[&["e", notes[0]["id"].as_str().unwrap()]], "")).await;
    c.accept(&note(&key(5), "just before going back")).await;
    let before = all(&r).await;
    assert_eq!(put(&r, json!({ "to": "builtin" })).await.status, 200);
    let v = moved(&r).await;
    assert!(v["engine"] == "lmdb" && v["move"]["error"].is_null() && v["move"]["done"].as_u64().unwrap() < 200, "{v}");
    assert_eq!(all(&r).await, before);
    c.refuse(&notes[0], "blocked").await;
    c.accept(&note(&key(5), "in the built-in one again")).await;
    // there once more: only the difference is copied
    let before = all(&r).await;
    assert_eq!(put(&r, json!({ "to": "postgres" })).await.status, 200);
    let v = moved(&r).await;
    assert!(v["engine"] == "postgres" && v["move"]["done"].as_u64().unwrap() < 20, "{v}");
    assert_eq!(all(&r).await, before);
}

/// Passes connections on to the database until it's cut.
async fn proxy(to: String) -> (u16, Arc<AtomicBool>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let cut = Arc::new(AtomicBool::new(false));
    let c = cut.clone();
    tokio::spawn(async move {
        loop {
            let (mut a, _) = l.accept().await.unwrap();
            let (to, c) = (to.clone(), c.clone());
            tokio::spawn(async move {
                if c.load(Relaxed) {
                    return;
                }
                let Ok(mut b) = tokio::net::TcpStream::connect(to).await else { return };
                let watch = async {
                    while !c.load(Relaxed) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                tokio::select! { _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}, _ = watch => {} }
            });
        }
    });
    (port, cut)
}
fn through(url: &str, port: u16) -> (String, String) {
    let (head, rest) = url.split_at(url.rfind('@').unwrap() + 1);
    let (host, db) = rest.split_once('/').unwrap();
    let to = if host.contains(':') { host.to_string() } else { format!("{host}:5432") };
    (format!("{head}127.0.0.1:{port}/{db}"), to)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn outage() {
    let Some(url) = url() else { return };
    let (port, cut) = proxy(through(&url, 0).1).await;
    let url = through(&url, port).0;
    let mut r = Relay::start().await;
    let mut c = r.connect().await;
    c.accept(&note(&key(1), "before")).await;
    assert_eq!(put(&r, json!({ "to": "postgres", "url": url, "schema": schema() })).await.status, 200);
    assert_eq!(moved(&r).await["engine"], "postgres");
    c.accept(&note(&key(1), "there")).await;
    let held = all(&r).await;

    cut.store(true, Relaxed);
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.refuse(&note(&key(1), "lost"), "error: could not store").await;
    c.send(json!(["REQ", "x", {}])).await;
    let m = c.recv().await;
    assert!(m[0] == "CLOSED" && m[2].as_str().unwrap().starts_with("error"), "{m}");
    // the panel goes on
    r.settings(json!({ "info": { "name": "Still here" } })).await;
    let v = view(&r).await;
    assert!(v["trouble"].is_string(), "{v}");
    assert_eq!(r.get("/health").await.status, 503);
    // also when it starts like this
    r.signal("-TERM");
    r.boot().await;
    assert!(view(&r).await["trouble"].is_string());
    r.settings(json!({ "info": { "name": "Even now" } })).await;

    cut.store(false, Relaxed);
    for _ in 0..200 {
        if r.get("/health").await.status == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    c = r.connect().await;
    c.accept(&note(&key(1), "back")).await;
    assert_eq!(all(&r).await.len(), held.len() + 1);
    // nothing to give up while it works
    assert_eq!(put(&r, json!({ "to": "builtin", "force": true })).await.status, 400);

    cut.store(true, Relaxed);
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.refuse(&note(&key(1), "lost again"), "error").await;
    assert_eq!(put(&r, json!({ "to": "builtin" })).await.status, 400);
    let v = put(&r, json!({ "to": "builtin", "force": true })).await;
    assert_eq!(v.status, 200, "{}", v.text());
    // what was there at the last copy
    assert_eq!(c.contents(json!([{ "kinds": [1] }])).await, ["before"]);
    c.accept(&note(&key(1), "on its own")).await;
    // the two went separate ways, so it isn't taken for the same data
    cut.store(false, Relaxed);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let v = put(&r, json!({ "to": "postgres" })).await;
    assert!(v.status == 400 && v.text().contains("another relay's events"), "{}", v.text());
    // merging brings back what only Postgres had
    assert_eq!(put(&r, json!({ "to": "postgres", "existing": "merge" })).await.status, 200);
    let v = moved(&r).await;
    assert!(v["engine"] == "postgres", "{v}");
    let mut l = c.contents(json!([{ "kinds": [1] }])).await;
    l.sort();
    assert_eq!(l, ["back", "before", "on its own", "there"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_copy() {
    let Some(url) = url() else { return };
    let schema = schema();
    let mut r = Relay::start().await;
    r.signal("-TERM");
    let lines: String = (0..6000).map(|i| event(&key(1 + (i % 9) as u8), 1, now() - 9000 + i, &[&["t", "x"]], &format!("event {i}")).to_string() + "\n").collect();
    assert!(r.cli(&["import"], &lines).0);
    r.boot().await;
    // slowed down by a lock on the table it writes to
    let (c, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    assert_eq!(put(&r, json!({ "to": "postgres", "url": url, "schema": schema, "switch": false })).await.status, 200);
    assert!(moved(&r).await["engine"] == "lmdb");
    c.batch_execute(&format!("DELETE FROM {schema}.event WHERE evid % 3 = 0; DELETE FROM {schema}.tag WHERE evid % 3 = 0")).await.unwrap();
    c.batch_execute(&format!("BEGIN; LOCK TABLE {schema}.event IN SHARE MODE")).await.unwrap();
    assert_eq!(put(&r, json!({ "to": "postgres" })).await.status, 200);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let v = view(&r).await;
    assert!(v["move"]["running"] == true && v["move"]["total"] == 2000, "{v}");
    r.signal("-KILL");
    c.batch_execute("COMMIT").await.unwrap();
    // goes on by itself
    r.boot().await;
    let v = moved(&r).await;
    assert!(v["engine"] == "postgres" && v["events"] == 6000, "{v}");
    let mut c = r.connect().await;
    assert_eq!(c.count(json!({ "#t": ["x"] })).await, 6000);
}
