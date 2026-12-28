//! The media server, over real connections.
mod common;
use base64::Engine;
use beamhop::blossom::ListQuery;
use beamhop::util::{hex, now, random, sha256};
use bytes::Bytes;
use common::*;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response};
use secp256k1::Keypair;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A relay with these settings and this `blossom` configuration, without upload rate limits unless given.
async fn relay(settings: Value, blossom: Value) -> Relay {
    relay_with(&[], settings, blossom).await
}
async fn relay_with(env: &[(&str, &str)], settings: Value, blossom: Value) -> Relay {
    let mut r = Relay::with(env).await;
    set(&mut r, json!({ "blossom": { "uploadAccess": "members" } }), json!({})).await;
    set(&mut r, settings, blossom).await;
    r
}
async fn set(r: &mut Relay, settings: Value, blossom: Value) {
    r.signal("-TERM");
    let mut b = json!({ "uploadsPerMinutePerIp": 0, "uploadsPerMinutePerPubkey": 0 });
    b.as_object_mut().unwrap().extend(blossom.as_object().unwrap().clone());
    std::fs::write(r.dir.join("beamhop.config.json"), json!({ "blossom": b }).to_string()).unwrap();
    let (ok, out) = r.cli(&["settings", &settings.to_string()], "");
    assert!(ok, "{out}");
    r.boot().await;
}
fn sha(b: &[u8]) -> String {
    hex(&sha256(b))
}
fn token(e: Value) -> String {
    format!("Nostr {}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(e.to_string()))
}
fn auth_with(k: &Keypair, verb: &str, hashes: &[&str], at: u64, exp: u64, extra: &[&[&str]]) -> String {
    let exp = exp.to_string();
    let nonce = hex(&random::<8>());
    let mut t: Vec<Vec<&str>> = vec![vec!["t", verb], vec!["expiration", &exp], vec!["n", &nonce]];
    t.extend(hashes.iter().map(|h| vec!["x", h]));
    t.extend(extra.iter().map(|e| e.to_vec()));
    let t: Vec<&[&str]> = t.iter().map(|t| &t[..]).collect();
    token(event(k, 24242, at, &t, "test"))
}
fn auth(k: &Keypair, verb: &str, hashes: &[&str]) -> String {
    auth_with(k, verb, hashes, now(), now() + 600, &[])
}
async fn put(r: &Relay, k: &Keypair, b: &[u8], kind: &str) -> Reply {
    r.request("PUT", "/upload", &[("Authorization", &auth(k, "upload", &[&sha(b)])), ("Content-Type", kind)], b).await
}
async fn del(r: &Relay, k: &Keypair, h: &str) -> Reply {
    r.request("DELETE", &format!("/{h}"), &[("Authorization", &auth(k, "delete", &[h]))], b"").await
}
async fn as_user(r: &Relay, k: &Keypair, path: &str, verb: &str) -> Reply {
    r.request("GET", path, &[("Authorization", &auth(k, verb, &[]))], b"").await
}
#[track_caller]
fn refused(p: &Reply, status: u16, why: &str) {
    assert_eq!((p.status, p.header("x-reason")), (status, Some(why)));
    assert_eq!(p.header("access-control-allow-origin"), Some("*"));
}
/// Never the same bytes twice, with a PNG's signature.
fn png_bytes() -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec(), random::<64>().to_vec()].concat()
}
/// A picture that decodes.
fn picture(w: u32, h: u32, f: image::ImageFormat, alpha: u8) -> Vec<u8> {
    let seed = random::<3>();
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 255 / w) as u8 ^ seed[0], (y * 255 / h) as u8, seed[1], alpha]));
    let mut out = std::io::Cursor::new(Vec::new());
    let img = image::DynamicImage::from(img);
    let img = if f == image::ImageFormat::Jpeg { img.to_rgb8().into() } else { img };
    img.write_to(&mut out, f).unwrap();
    out.into_inner()
}
/// Files in the storage folder.
fn files(r: &Relay) -> Vec<String> {
    fn walk(d: PathBuf, out: &mut Vec<String>) {
        for f in std::fs::read_dir(d).into_iter().flatten().flatten() {
            if f.path().is_dir() { walk(f.path(), out) } else { out.push(f.file_name().into_string().unwrap()) }
        }
    }
    let mut v = vec![];
    walk(r.dir.join("data/blobs"), &mut v);
    v
}
async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{what}");
}
#[cfg(not(target_os = "linux"))]
fn anon_kb(pid: u32) -> u64 {
    let o = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8(o.stdout).unwrap().trim().parse().unwrap()
}
#[cfg(target_os = "linux")]
fn anon_kb(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    s.lines().find_map(|l| l.strip_prefix("RssAnon:")).unwrap().trim().trim_end_matches(" kB").parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_and_download() {
    let r = relay(json!({}), json!({})).await;
    let (u, d) = (key(1), png_bytes());
    let h = sha(&d);
    let p = put(&r, &u, &d, "application/pdf").await;
    assert_eq!(p.status, 201, "{}", p.text());
    let j = p.json();
    // the type comes from the bytes, not the label
    let url = r.http(&format!("/{h}.png"));
    assert_eq!((&j["sha256"], &j["size"], &j["type"], &j["url"]), (&json!(h), &json!(d.len()), &json!("image/png"), &json!(url)));
    assert_eq!(j["nip94"], json!([["url", url], ["m", "image/png"], ["x", h], ["size", d.len().to_string()]]));
    assert!(j["uploaded"].as_u64().unwrap().abs_diff(now()) < 5);
    assert_eq!(put(&r, &u, &d, "").await.status, 200);
    until("only the blob is stored", || files(&r) == std::slice::from_ref(&h)).await;
    assert!(r.dir.join(format!("data/blobs/{}/{}/{h}", &h[..2], &h[2..4])).exists());

    for path in [format!("/{h}"), format!("/{h}.png"), format!("/{h}.tar.gz")] {
        let g = r.get(&path).await;
        assert_eq!((g.status, &g.body), (200, &d));
        for (k, v) in [("content-type", "image/png"), ("etag", &format!("\"{h}\"")), ("cache-control", "public, max-age=31536000, immutable"), ("accept-ranges", "bytes"),
            ("content-length", &d.len().to_string()), ("x-content-type-options", "nosniff"), ("content-security-policy", "default-src 'none'; sandbox"),
            ("content-disposition", "inline"), ("access-control-allow-origin", "*"), ("cross-origin-resource-policy", "cross-origin")] {
            assert_eq!(g.header(k), Some(v), "{k}");
        }
    }
    let g = r.request("HEAD", &format!("/{h}"), &[], b"").await;
    assert_eq!((g.status, g.header("content-length"), g.body.len()), (200, Some(&*d.len().to_string()), 0));
    let n = d.len();
    for (range, want) in [("bytes=0-9", Some((0, 9))), ("bytes=10-", Some((10, n - 1))), ("bytes=-5", Some((n - 5, n - 1))), ("bytes=0-99999999999999999999999", Some((0, n - 1))), ("bytes=0-0,5-6", None), ("bytes=9-3", None)] {
        let g = r.request("GET", &format!("/{h}"), &[("Range", range)], b"").await;
        let (a, z) = want.unwrap_or((0, n - 1));
        assert_eq!((g.status, &g.body[..]), (if want.is_some() { 206 } else { 200 }, &d[a..=z]), "{range}");
        assert_eq!(g.header("content-range").map(String::from), want.map(|w| format!("bytes {}-{}/{n}", w.0, w.1)));
        let e = r.request("HEAD", &format!("/{h}"), &[("Range", range)], b"").await;
        assert_eq!((e.status, e.header("content-length"), e.header("content-range")), (g.status, g.header("content-length"), g.header("content-range")));
    }
    let g = r.request("GET", &format!("/{h}"), &[("Range", &format!("bytes={n}-"))], b"").await;
    refused(&g, 416, "range not satisfiable");
    assert_eq!(g.header("content-range"), Some(&*format!("bytes */{n}")));
    let tag = format!("\"{h}\"");
    for (t, status) in [(tag.clone(), 206), (format!("W/{tag}"), 200), ("Wed, 21 Oct 2015 07:28:00 GMT".into(), 200)] {
        assert_eq!(r.request("GET", &format!("/{h}"), &[("Range", "bytes=0-1"), ("If-Range", &t)], b"").await.status, status);
    }
    for t in [tag.clone(), format!("\"x\", W/{tag}"), "*".into()] {
        let g = r.request("GET", &format!("/{h}"), &[("If-None-Match", &t)], b"").await;
        assert_eq!((g.status, g.header("etag"), g.header("access-control-allow-origin"), g.body.len()), (304, Some(&*tag), Some("*"), 0));
    }
    refused(&r.request("GET", &format!("/{h}"), &[("Sec-Fetch-Dest", "script")], b"").await, 403, "blobs can't be loaded as scripts");
    refused(&r.get(&format!("/{}", "0".repeat(64))).await, 404, "blob not found");
    for p in [format!("/{}", h.to_uppercase()), format!("/{h}."), format!("/{h}%2f..%2fdb"), format!("/{h}/../../db/data.mdb"), "/..%2f..%2fetc%2fpasswd".into(), "/tmp".into()] {
        assert_eq!(r.get(&p).await.status, 404, "{p}");
    }
    for p in ["/upload", "/mirror", "/media", &format!("/{h}"), &format!("/list/{h}")] {
        let o = r.request("OPTIONS", p, &[("Origin", "https://x.example"), ("Access-Control-Request-Method", "PUT")], b"").await;
        assert_eq!((o.status, o.header("access-control-allow-methods")), (204, Some("GET, HEAD, PUT, DELETE, OPTIONS")));
    }
    refused(&r.request("PUT", "/media", &[], b"x").await, 404, "not supported by this server");
    refused(&r.get("/upload").await, 405, "use PUT /upload");
    // counted, and still there after a restart
    let mut r = r;
    let m = r.get("/metrics").await.text();
    assert!(m.contains("beamhop_blobs_uploaded_total 1\n") && !m.contains("beamhop_blob_bytes_served_total 0\n"), "{m}");
    r.signal("-TERM");
    r.boot().await;
    assert_eq!(r.get(&format!("/{h}")).await.body, d);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorization() {
    let r = relay(json!({}), json!({})).await;
    let (u, d) = (key(1), png_bytes());
    let (h, t) = (sha(&d), now());
    let up = async |a: &str| r.request("PUT", "/upload", &[("Authorization", a)], &d).await;
    refused(&r.request("PUT", "/upload", &[], &d).await, 401, "authorization required");
    for (a, why) in [
        (auth_with(&u, "upload", &[&h], t - 60, t - 1, &[]), "auth expired"),
        (auth_with(&u, "upload", &[&h], t + 300, t + 600, &[]), "auth created_at is in the future"),
        (auth_with(&u, "upload", &[&h], t, t + 90_000, &[]), "auth expiration too far in the future (max 86400s)"),
        (auth_with(&u, "upload", &[&h], t - 90_000, t + 60, &[]), "auth expiration too far in the future (max 86400s)"),
        (auth(&u, "delete", &[&h]), "auth t tag must be 'upload'"),
        (auth(&u, "upload", &[]), "auth missing x tag"),
        (auth(&u, "upload", &[&"0".repeat(64)]), "auth x tag does not match blob"),
        (auth_with(&u, "upload", &[&h], t, t + 60, &[&["server", "other.example"]]), "auth not valid for this server"),
        (token(event(&u, 24242, t, &[&["t", "upload"], &["x", &h]], "")), "auth missing expiration"),
        (token(event(&u, 27235, t, &[&["t", "upload"], &["x", &h]], "")), "invalid auth kind"),
        ("Nostr !!".into(), "invalid authorization token encoding"),
        ("Nostr e30".into(), "invalid authorization event"),
        ({
            let mut e = event(&u, 24242, t, &[&["t", "upload"], &["x", &h], &["expiration", &(t + 60).to_string()]], "");
            e["content"] = "changed".into();
            token(e)
        }, "invalid auth signature"),
    ] {
        refused(&up(&a).await, 401, why);
    }
    until("refused uploads leave nothing", || files(&r).is_empty()).await;
    let x = async |v: &str| r.request("PUT", "/upload", &[("Authorization", &auth(&u, "upload", &[&h])), ("X-SHA-256", v)], &d).await;
    refused(&x("zz").await, 400, "invalid X-SHA-256 header");
    refused(&x(&"0".repeat(64)).await, 401, "auth x tag does not match blob");
    let two = auth(&u, "upload", &[&h, &"0".repeat(64)]);
    refused(&r.request("PUT", "/upload", &[("Authorization", &two), ("X-SHA-256", &"0".repeat(64))], &d).await, 409, "X-SHA-256 does not match body");
    refused(&r.request("PUT", "/upload", &[("Authorization", &two)], b"").await, 400, "empty body");
    let port = format!("127.0.0.1:{}", r.port);
    for s in ["127.0.0.1", &port, &format!("http://{port}/")] {
        let p = up(&auth_with(&u, "upload", &[&h.to_uppercase()], t, t + 60, &[&["server", "x.example"], &["server", s]])).await;
        assert!(p.status < 300, "{s}: {}", p.text());
    }
    // the preflight applies the same rules
    let head = async |h: &[(&str, &str)]| r.request("HEAD", "/upload", h, b"").await;
    let (n, a) = ("0".repeat(63) + "1", auth(&u, "upload", &[&("0".repeat(63) + "1")]));
    refused(&head(&[]).await, 400, "missing X-SHA-256 header");
    refused(&head(&[("X-SHA-256", &n)]).await, 411, "missing X-Content-Length header");
    refused(&head(&[("X-SHA-256", &n), ("X-Content-Length", "1e3")]).await, 400, "invalid X-Content-Length header");
    refused(&head(&[("X-SHA-256", &n), ("X-Content-Length", "10")]).await, 401, "authorization required");
    refused(&head(&[("X-SHA-256", &n), ("X-Content-Length", "10"), ("Authorization", &auth(&u, "upload", &[&h]))]).await, 401, "auth x tag does not match blob");
    refused(&head(&[("X-SHA-256", &n), ("X-Content-Length", "10"), ("X-Content-Type", "text/html"), ("Authorization", &a)]).await, 415, "type text/html is not allowed");
    refused(&head(&[("X-SHA-256", &n), ("X-Content-Length", "999999999999"), ("Authorization", &a)]).await, 413, "blob too large (max 104857600 bytes)");
    assert_eq!(head(&[("X-SHA-256", &n), ("X-Content-Length", "10"), ("X-Content-Type", "image/png"), ("Authorization", &a)]).await.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_may_upload() {
    let mut r = relay(json!({ "access": { "mode": "whitelist" } }), json!({})).await;
    let (d, own) = (png_bytes(), key(OWNER));
    refused(&put(&r, &key(1), &d, "").await, 403, "uploads are restricted to members");
    assert_eq!(put(&r, &own, &d, "").await.status, 201);
    set(&mut r, json!({ "blossom": { "uploadAccess": "anyone" } }), json!({})).await;
    assert_eq!(put(&r, &key(1), &d, "").await.status, 200);
    r.signal("-TERM");
    assert!(r.cli(&["user", "ban", &pk(&key(1))], "").0);
    set_stopped(&mut r, json!({ "access": { "mode": "public" }, "blossom": { "uploadAccess": "admins" } })).await;
    refused(&put(&r, &key(1), &d, "").await, 403, "pubkey is banned");
    refused(&put(&r, &key(2), &d, "").await, 403, "uploads are restricted to admins");
    assert_eq!(put(&r, &own, &png_bytes(), "").await.status, 201);
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn strangers_cannot_fill_the_disk() {
    // as installed, a new key gets nothing
    let r = Relay::start().await;
    refused(&put(&r, &key(1), &png_bytes(), "").await, 403, "uploads are restricted to admins");
    assert_eq!(put(&r, &r.owner, &png_bytes(), "").await.status, 201);
    drop(r);

    const FULL: &str = "this server has no space left for uploads";
    let mut r = relay(json!({ "blossom": { "uploadAccess": "anyone", "maxTotalBytes": 500_000 } }), json!({})).await;
    let blob = |n: usize| {
        let mut b = png_bytes();
        b.resize(n, 7);
        b
    };
    // everyone together, whatever each has left
    let first = blob(300_000);
    assert_eq!(put(&r, &key(1), &first, "").await.status, 201);
    let second = blob(250_000);
    refused(&put(&r, &key(2), &second, "").await, 507, FULL);
    refused(&chunked(&r, &auth(&key(2), "upload", &[&sha(&second)]), &second).await, 507, FULL);
    let pre = [("X-SHA-256", &*sha(&second)), ("X-Content-Length", "250000"), ("Authorization", &auth(&key(2), "upload", &[&sha(&second)]))];
    refused(&r.request("HEAD", "/upload", &pre, b"").await, 507, FULL);
    // what's here already takes no more room
    assert_eq!(put(&r, &key(2), &first, "").await.status, 200);
    // racing uploads by different people can't get past it together
    let racers = [blob(150_000), blob(150_000)];
    let (x, y) = (key(3), key(4));
    let (a, b) = tokio::join!(put(&r, &x, &racers[0], ""), put(&r, &y, &racers[1], ""));
    let mut s = [a.status, b.status];
    s.sort();
    assert_eq!(s, [201, 507]);
    assert_eq!(files(&r).len(), 2);
    // a disk that's nearly full takes nothing, and keeps nothing of what it refused
    set(&mut r, json!({ "blossom": { "maxTotalBytes": 0, "minFreeBytes": 1u64 << 50 } }), json!({})).await;
    refused(&put(&r, &key(5), &second, "").await, 507, FULL);
    refused(&r.request("HEAD", "/upload", &pre, b"").await, 507, FULL);
    until("leftovers to go", || files(&r).len() == 2).await;
    set(&mut r, json!({ "blossom": { "minFreeBytes": 0 } }), json!({})).await;
    assert_eq!(put(&r, &key(5), &second, "").await.status, 201);
}
async fn set_stopped(r: &mut Relay, settings: Value) {
    assert!(r.cli(&["settings", &settings.to_string()], "").0);
    r.boot().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits() {
    let mut r = relay(json!({ "blossom": { "maxUploadBytes": 300_000, "defaultQuotaBytes": 500_000 } }), json!({ "uploadStallMs": 700, "maxConcurrentUploadsPerIp": 2 })).await;
    let u = key(1);
    let blob = |n: usize| {
        let mut b = png_bytes();
        b.resize(n, 7);
        b
    };
    refused(&put(&r, &u, &blob(300_001), "").await, 413, "blob too large (max 300000 bytes)");
    // the same without a Content-Length, cut off as it arrives
    let big = blob(3_000_000);
    refused(&chunked(&r, &auth(&u, "upload", &[&sha(&big)]), &big).await, 413, "blob too large (max 300000 bytes)");
    let first = blob(300_000);
    assert_eq!(chunked(&r, &auth(&u, "upload", &[&sha(&first)]), &first).await.status, 201);
    let second = blob(250_000);
    refused(&put(&r, &u, &second, "").await, 413, "storage quota exceeded (300000/500000 bytes used)");
    refused(&chunked(&r, &auth(&u, "upload", &[&sha(&second)]), &second).await, 413, "storage quota exceeded (300000/500000 bytes used)");
    let pre = [("X-SHA-256", &*sha(&second)), ("X-Content-Length", "250000"), ("Authorization", &auth(&u, "upload", &[&sha(&second)]))];
    refused(&r.request("HEAD", "/upload", &pre, b"").await, 413, "storage quota exceeded (300000/500000 bytes used)");
    // what's already theirs is free, other people have their own quota, and deleting makes room
    assert_eq!(put(&r, &u, &first, "").await.status, 200);
    assert_eq!(put(&r, &key(2), &second, "").await.status, 201);
    // racing uploads can't get past it together
    let racers: Vec<Vec<u8>> = (0..4).map(|_| blob(150_000)).collect();
    let (a, b) = tokio::join!(put(&r, &u, &racers[0], ""), put(&r, &u, &racers[1], ""));
    let mut s = [a.status, b.status];
    s.sort();
    assert_eq!(s, [201, 413]);
    assert_eq!(del(&r, &u, &sha(&first)).await.status, 200);
    assert_eq!(put(&r, &u, &racers[2], "").await.status, 201);

    refused(&put(&r, &u, b"<!doctype html><script>1</script>", "image/png").await, 415, "type application/octet-stream is not allowed");
    refused(&put(&r, &u, b"hello", "text/plain").await, 415, "type text/plain is not allowed");

    // senders that stop are cut off, and only so many may send at once
    let t = Instant::now();
    let slow = async |n: u8| {
        let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
        let a = auth(&key(n), "upload", &[&"0".repeat(64)]);
        s.write_all(format!("PUT /upload HTTP/1.1\r\nHost: x\r\nAuthorization: {a}\r\nContent-Length: 1000\r\n\r\n12345").as_bytes()).await.unwrap();
        let mut b = vec![];
        let _ = s.read_to_end(&mut b).await;
        (String::from_utf8_lossy(&b[9..12]).into_owned(), t.elapsed())
    };
    let third = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        put(&r, &key(5), &blob(1000), "").await
    };
    let (a, b, c) = tokio::join!(slow(3), slow(4), third);
    refused(&c, 429, "too many uploads in progress, slow down");
    assert!(a.0 == "408" && b.0 == "408" && a.1 < Duration::from_secs(3), "{a:?} {b:?}");
    assert_eq!(put(&r, &key(5), &blob(1000), "").await.status, 201);

    // a client asking first isn't told to go ahead with what's refused anyway
    let p = r.request("PUT", "/upload", &[("Expect", "100-continue")], b"").await;
    refused(&p, 401, "authorization required");
    let a = auth(&key(6), "upload", &[&sha(&big)]);
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    s.write_all(format!("PUT /upload HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nAuthorization: {a}\r\nContent-Length: {}\r\n\r\n", big.len()).as_bytes()).await.unwrap();
    let mut o = String::new();
    s.read_to_string(&mut o).await.unwrap();
    assert!(o.starts_with("HTTP/1.1 413") && !o.contains("100 Continue"), "{o}");

    // a client that goes away leaves nothing
    let before = files(&r).len();
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    let a = auth(&u, "upload", &[&"0".repeat(64)]);
    s.write_all(format!("PUT /upload HTTP/1.1\r\nHost: x\r\nAuthorization: {a}\r\nContent-Length: 200000\r\n\r\n").as_bytes()).await.unwrap();
    s.write_all(&[7; 150_000]).await.unwrap();
    until("a temp file", || files(&r).len() == before + 1).await;
    drop(s);
    until("the temp file is removed", || files(&r).len() == before).await;
    // nor does a killed server, once it starts again
    std::fs::write(r.dir.join("data/blobs/tmp/left"), b"x").unwrap();
    set(&mut r, json!({}), json!({ "uploadsPerMinutePerPubkey": 2 })).await;
    until("what the killed server left is removed", || files(&r).len() == before).await;
    for want in [413, 413, 429] {
        assert_eq!(put(&r, &u, &blob(300_001), "").await.status, want);
    }
}
/// An upload that doesn't say how long it is.
async fn chunked(r: &Relay, auth: &str, b: &[u8]) -> Reply {
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    s.write_all(format!("PUT /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAuthorization: {auth}\r\nTransfer-Encoding: chunked\r\n\r\n").as_bytes()).await.unwrap();
    for c in b.chunks(50_000) {
        let _ = s.write_all(&[format!("{:x}\r\n", c.len()).as_bytes(), c, b"\r\n"].concat()).await;
    }
    let _ = s.write_all(b"0\r\n\r\n").await;
    let mut o = vec![];
    let _ = s.read_to_end(&mut o).await;
    let at = o.windows(4).position(|w| w == b"\r\n\r\n").expect("a response");
    let head = String::from_utf8_lossy(&o[..at]).into_owned();
    Reply { status: head[9..12].parse().unwrap(), head, body: o[at + 4..].to_vec() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_content() {
    let r = relay(json!({ "blossom": { "allowedMimeTypes": [] } }), json!({})).await;
    for (body, declared, stored, served, attached) in [
        ("<svg xmlns='http://www.w3.org/2000/svg'><script>1</script></svg>", "image/svg+xml", "image/svg+xml", "image/svg+xml", true),
        ("<?xml version=\"1.0\"?><!-- x --><svg><script>1</script></svg>", "image/png", "image/svg+xml", "image/svg+xml", true),
        ("<!-- x --><svg><script>1</script></svg>", "text/plain", "image/svg+xml", "image/svg+xml", true),
        ("<!doctype html><script>1</script>", "text/html", "text/html", "text/html", true),
        ("<!doctype html><script>2</script>", "image/png", "application/octet-stream", "application/octet-stream", true),
        ("alert(1)", "text/javascript", "text/javascript", "text/plain; charset=utf-8", true),
        ("<html><script>1</script>", "text/plain", "text/plain", "text/plain", false),
        ("\0asm\x01\0\0\0", "", "application/wasm", "application/octet-stream", true),
    ] {
        let p = put(&r, &key(1), body.as_bytes(), declared).await;
        assert_eq!((p.status, &p.json()["type"]), (201, &json!(stored)), "{body}");
        let g = r.get(&format!("/{}.html", sha(body.as_bytes()))).await;
        assert_eq!((g.header("content-type"), g.header("x-content-type-options"), g.header("content-security-policy")), (Some(served), Some("nosniff"), Some("default-src 'none'; sandbox")));
        assert_eq!(g.header("content-disposition").unwrap().starts_with("attachment; filename=\""), attached);
    }
    // browsers won't play a sandboxed media document
    let mp4 = b"\0\0\0\x18ftypisom\0\0\0\0";
    assert_eq!(put(&r, &key(1), mp4, "").await.json()["type"], "video/mp4");
    assert_eq!(r.get(&format!("/{}", sha(mp4))).await.header("content-security-policy"), Some("default-src 'none'; media-src 'self'"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_and_listing() {
    let mut r = relay(json!({}), json!({})).await;
    let (a, b, d) = (key(1), key(2), png_bytes());
    let h = sha(&d);
    let old_upload = auth_with(&a, "upload", &[&h], now() - 5, now() + 600, &[]);
    assert_eq!(put(&r, &a, &d, "").await.status, 201);
    refused(&del(&r, &b, &h).await, 403, "you do not own this blob");
    refused(&r.request("DELETE", &format!("/{h}"), &[], b"").await, 401, "authorization required");
    refused(&r.request("DELETE", &format!("/{h}"), &[("Authorization", &auth(&a, "delete", &[]))], b"").await, 401, "auth missing x tag");
    refused(&r.request("DELETE", &format!("/{h}"), &[("Authorization", &auth(&a, "upload", &[&h]))], b"").await, 401, "auth t tag must be 'delete'");
    refused(&del(&r, &a, &"0".repeat(64)).await, 404, "blob not found");
    // it stays until the last owner lets go
    assert_eq!(put(&r, &b, &d, "").await.status, 200);
    let used = auth(&a, "delete", &[&h]);
    let gone = |t: String| { let (r, h) = (&r, &h); async move { r.request("DELETE", &format!("/{h}"), &[("Authorization", &t)], b"").await } };
    assert_eq!(gone(used.clone()).await.status, 200);
    assert_eq!(r.get(&format!("/{h}")).await.body, d);
    assert_eq!(r.get(&format!("/list/{}", pk(&a))).await.text(), "[]");
    // neither the used token nor an upload token from before works again
    refused(&r.request("PUT", "/upload", &[("Authorization", &old_upload)], &d).await, 401, "auth token predates your deletion of this blob; sign a new one");
    assert_eq!(put(&r, &a, &d, "").await.status, 200);
    refused(&gone(used.clone()).await, 401, "auth token already used");
    r.signal("-TERM");
    r.boot().await;
    let replay = r.request("DELETE", &format!("/{h}"), &[("Authorization", &used)], b"").await;
    refused(&replay, 401, "auth token already used");
    for k in [&a, &b] {
        assert_eq!(del(&r, k, &h).await.status, 200);
    }
    refused(&r.get(&format!("/{h}")).await, 404, "blob not found");
    until("the bytes are gone", || files(&r).is_empty()).await;

    // newest first, in pages
    let mut all = vec![];
    for _ in 0..5 {
        let d = png_bytes();
        let p = put(&r, &a, &d, "").await;
        all.push((std::cmp::Reverse(p.json()["uploaded"].as_u64().unwrap()), sha(&d)));
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    all.sort();
    let want: Vec<&str> = all.iter().map(|x| &*x.1).collect();
    let list = async |q: &str| -> Vec<String> {
        let p = r.get(&format!("/list/{}{q}", pk(&a))).await;
        assert_eq!((p.status, p.header("access-control-allow-origin")), (200, Some("*")), "{q} {}", p.text());
        p.json().as_array().unwrap().iter().map(|b| b["sha256"].as_str().unwrap().into()).collect()
    };
    assert_eq!(list("").await, want);
    assert_eq!(list("?limit=2").await, want[..2]);
    assert_eq!(list(&format!("?limit=2&cursor={}", want[1])).await, want[2..4]);
    assert_eq!(list(&format!("?cursor={}", want[4])).await, [""; 0]);
    let t = all[2].0.0;
    let times = |f: &dyn Fn(u64) -> bool| -> Vec<&str> { all.iter().filter(|x| f(x.0.0)).map(|x| &*x.1).collect() };
    assert_eq!(list(&format!("?since={t}")).await, times(&|x| x >= t));
    assert_eq!(list(&format!("?until={t}")).await, times(&|x| x <= t));
    assert_eq!(list("?until=99999999999999999999&limit=99999999999999999999").await, want);
    for q in ["cursor=..%2f..", "since=-1", "until=1e999", "limit=abc"] {
        assert_eq!(r.get(&format!("/list/{}?{q}", pk(&a))).await.status, 400, "{q}");
    }
    assert_eq!(r.get(&format!("/list/{}", pk(&key(9)))).await.text(), "[]");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_uploads_and_deletes() {
    let r = relay(json!({}), json!({ "maxConcurrentUploadsPerIp": 0 })).await;
    let d = png_bytes();
    let keys: Vec<Keypair> = (1..=12).map(key).collect();
    let all = futures_util::future::join_all(keys.iter().map(|k| put(&r, k, &d, ""))).await;
    assert_eq!(all.iter().filter(|p| p.status == 201).count(), 1);
    assert!(all.iter().all(|p| p.status < 300));
    until("only the blob is left", || files(&r) == [sha(&d)]).await;
    for _ in 0..15 {
        let d = png_bytes();
        let h = sha(&d);
        assert_eq!(put(&r, &keys[0], &d, "").await.status, 201);
        let (x, y) = tokio::join!(del(&r, &keys[0], &h), put(&r, &keys[1], &d, ""));
        assert!(x.status == 200 && y.status < 300, "{} {}", x.status, y.status);
        assert_eq!(r.get(&format!("/{h}")).await.body, d);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thumbnails() {
    use image::ImageFormat::*;
    let r = relay(json!({}), json!({})).await;
    for (d, kind) in [(picture(1600, 800, Jpeg, 255), "image/jpeg"), (picture(900, 1800, Png, 100), "image/webp"), (picture(700, 700, Gif, 255), ""), (picture(640, 480, WebP, 255), ""), (picture(20, 10, Png, 255), "")] {
        let p = put(&r, &key(1), &d, "").await;
        let h = sha(&d);
        let thumb = format!("/thumb/{h}.webp");
        assert!(p.json()["nip94"].as_array().unwrap().contains(&json!(["thumb", r.http(&thumb)])), "{}", p.text());
        let g = r.get(&thumb).await;
        let t = g.header("content-type").unwrap();
        assert!(g.status == 200 && (t == kind || kind.is_empty()), "{t}");
        assert_eq!(g.header("etag"), Some(&*format!("\"{h}.thumb\"")));
        let (big, small) = (image::load_from_memory(&d).unwrap(), image::load_from_memory(&g.body).unwrap());
        assert_eq!(image::guess_format(&g.body).unwrap().to_mime_type(), t);
        assert_eq!(small.width().max(small.height()), 320.min(big.width().max(big.height())));
        assert!((big.width() as f32 / big.height() as f32 - small.width() as f32 / small.height() as f32).abs() < 0.02);
        let e = r.request("HEAD", &thumb, &[], b"").await;
        assert_eq!(e.header("content-length"), Some(&*g.body.len().to_string()));
        assert_eq!(del(&r, &key(1), &h).await.status, 200);
        assert_eq!(r.get(&thumb).await.status, 404);
    }
    // turned as the camera held it
    let d = with_exif(&picture(800, 400, Jpeg, 255), 6);
    assert_eq!(put(&r, &key(1), &d, "").await.status, 201);
    let t = image::load_from_memory(&r.get(&format!("/thumb/{}.webp", sha(&d))).await.body).unwrap();
    assert_eq!((t.width(), t.height()), (160, 320));
    // a small file that claims to be huge, and one that isn't a picture
    let mut bomb = picture(8, 8, Png, 255);
    bomb[16..24].copy_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0]);
    for d in [bomb, png_bytes(), b"\xff\xd8\xff\xe0junk".to_vec()] {
        let p = put(&r, &key(1), &d, "").await;
        assert!(p.status == 201 && !p.text().contains("thumb"), "{}", p.text());
    }
    until("only blobs and thumbnails", || files(&r).len() == 5).await;
}
fn with_exif(jpeg: &[u8], orientation: u8) -> Vec<u8> {
    let mut x = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    x.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
    x.extend(b"GPS-Leak");
    [&jpeg[..2], &[0xff, 0xe1], &(x.len() as u16 + 2).to_be_bytes(), &x, &jpeg[2..]].concat()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metadata_removal() {
    let mut r = relay(json!({}), json!({})).await;
    let u = key(1);
    let clean = picture(64, 64, image::ImageFormat::Jpeg, 255);
    let photo = with_exif(&clean, 1);
    // off: stored as it came
    let p = put(&r, &u, &photo, "").await.json();
    assert_eq!(p["sha256"], sha(&photo));
    assert_eq!(del(&r, &u, &sha(&photo)).await.status, 200);
    set(&mut r, json!({ "blossom": { "stripExif": true } }), json!({})).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let old = auth(&u, "upload", &[&sha(&photo)]);
    let p = put(&r, &u, &photo, "").await;
    assert_eq!((p.status, &p.json()["sha256"]), (201, &json!(sha(&clean))));
    assert!(p.json()["nip94"].as_array().unwrap().contains(&json!(["ox", sha(&photo)])));
    assert_eq!(r.get(&format!("/{}", sha(&clean))).await.body, clean);
    assert_eq!(r.get(&format!("/{}", sha(&photo))).await.status, 404);
    assert_eq!(put(&r, &u, &clean, "").await.status, 200);
    // deleting the clean copy also voids tokens for the original
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(del(&r, &u, &sha(&clean)).await.status, 200);
    refused(&r.request("PUT", "/upload", &[("Authorization", &old)], &photo).await, 401, "auth token predates your deletion of this blob; sign a new one");
    let turned = put(&r, &u, &with_exif(&clean, 6), "").await.json();
    let got = r.get(&format!("/{}", turned["sha256"].as_str().unwrap())).await.body;
    assert!(got.len() == clean.len() + 36 && !got.windows(8).any(|w| w == b"GPS-Leak"));
    // what can't be cleaned is refused
    let junk = [b"\xff\xd8\xff\xe0\0\x02\0", &photo[2..]].concat();
    for d in [junk, b"II*\0\x08\0\0\0\0\0\0\0\0\0".to_vec(), b"\0\0\0\x18ftypheic\0\0\0\0Exif\0\0".to_vec()] {
        let p = put(&r, &u, &d, "").await;
        assert!(p.status == 415 && p.text().contains("carries metadata"), "{}", p.text());
    }
}

/// An HTTP server for the relay to fetch from.
async fn origin<F, B>(f: F) -> u16
where
    F: Fn(Request<Bytes>) -> std::pin::Pin<Box<dyn Future<Output = Response<B>> + Send>> + Send + Sync + 'static,
    B: hyper::body::Body<Data = Bytes, Error = std::io::Error> + Send + 'static,
{
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let f = Arc::new(f);
    tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let f = f.clone();
            let svc = hyper::service::service_fn(move |r: Request<hyper::body::Incoming>| {
                let f = f.clone();
                async move {
                    let (p, b) = r.into_parts();
                    let b = b.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
                    Ok::<_, std::convert::Infallible>(f(Request::from_parts(p, b)).await)
                }
            });
            tokio::spawn(hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(s), svc));
        }
    });
    port
}
fn bytes_body(b: impl Into<Bytes>) -> beamhop::http::Body {
    beamhop::http::full(b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mirroring() {
    let mut r = relay(json!({}), json!({})).await;
    let mirror = async |r: &Relay, url: &str, hash: &str| {
        let b = json!({ "url": url }).to_string();
        r.request("PUT", "/mirror", &[("Authorization", &auth(&key(1), "upload", &[hash])), ("Content-Type", "application/json")], b.as_bytes()).await
    };
    let any = "ab".repeat(32);
    let local = format!("http://127.0.0.1:{}/", r.port);
    for t in ["http://127.0.0.1/", "http://127.1/", "http://2130706433/", "http://0x7f000001/", "http://0177.0.0.1/", "http://0.0.0.0/", "http://localhost/", "http://LOCALHOST./",
        "http://foo.localhost/", "http://169.254.169.254/latest/", "http://[::ffff:a9fe:a9fe]/", "http://[::1]/", "http://[::]/", "http://[::ffff:127.0.0.1]/", "http://[64:ff9b::7f00:1]/",
        "http://[2002:7f00:1::]/", "http://[fd00::1]/", "http://[fe80::1]/", "http://10.0.0.1/", "http://172.16.0.1/", "http://192.168.1.1/", "http://100.64.0.1/", "http://198.18.0.1/",
        "http://224.0.0.1/", "http://255.255.255.255/", "http://user:pass@127.0.0.1/", &local, "https://127.0.0.1:443/", "http://8.8.8.8:22/", "https://1.1.1.1:8443/", "http://[2606:4700::1111]:25/"] {
        // macOS reads this one as 177.0.0.1, a public address
        if cfg!(target_os = "macos") && t.contains("0177") {
            continue;
        }
        let p = mirror(&r, t, &any).await;
        assert_eq!((p.status, p.header("x-reason")), (403, Some("mirror target not allowed")), "{t}");
    }
    for t in ["file:///etc/passwd", "gopher://127.0.0.1/", "ftp://8.8.8.8/", "data:text/plain,hi", "javascript:alert(1)", "not a url", "http://[::1", ""] {
        assert_eq!(mirror(&r, t, &any).await.status, 400, "{t}");
    }
    let raw = async |r: &Relay, b: &[u8]| r.request("PUT", "/mirror", &[("Authorization", &auth(&key(1), "upload", &[&any]))], b).await;
    refused(&raw(&r, b"{").await, 400, "invalid JSON body");
    refused(&raw(&r, b"{}").await, 400, "missing url");
    refused(&r.request("PUT", "/mirror", &[], b"{}").await, 401, "authorization required");

    set(&mut r, json!({ "blossom": { "maxUploadBytes": 300_000 } }), json!({ "mirrorAllowPrivate": true, "uploadStallMs": 600, "mirrorTimeoutMs": 1500 })).await;
    let d = picture(32, 32, image::ImageFormat::Png, 255);
    let served = d.clone();
    let port = origin(move |q| {
        let d = served.clone();
        Box::pin(async move {
            let to = |l: &str| Response::builder().status(302).header("location", l).body(bytes_body("")).unwrap();
            // sends this many chunks, this far apart
            let drip = |n: usize, size: usize, ms: u64| {
                let s = futures_util::stream::unfold(0, move |i| async move {
                    if i == n {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    Some((Ok(hyper::body::Frame::data(Bytes::from(vec![7u8; size]))), i + 1))
                });
                Response::new(http_body_util::StreamBody::new(s).boxed_unsync())
            };
            match q.uri().path() {
                "/a/blob" => Response::builder().header("content-type", "image/png").body(bytes_body(d)).unwrap(),
                "/hop" => to("a/next"),
                "/a/next" => to("blob?x"),
                "/loop" => to("/loop"),
                "/scheme" => to("ftp://127.0.0.1/x"),
                "/huge" => Response::new(bytes_body(vec![0; 400_000])),
                "/endless" => drip(usize::MAX, 64 << 10, 0),
                "/trickle" => drip(usize::MAX, 1, 200),
                "/stall" => drip(1, 1, 5000),
                "/silent" => std::future::pending().await,
                "/liar" => Response::builder().header("content-type", "image/png").body(bytes_body("<html><script>1</script>")).unwrap(),
                _ => Response::builder().status(500).body(bytes_body("secret detail")).unwrap(),
            }
        })
    }).await;
    let at = |p: &str| format!("http://127.0.0.1:{port}{p}");
    let p = mirror(&r, &at("/hop"), &sha(&d)).await;
    assert_eq!((p.status, &p.json()["type"], &p.json()["sha256"]), (201, &json!("image/png"), &json!(sha(&d))), "{}", p.text());
    assert_eq!(mirror(&r, &at("/a/blob"), &sha(&d)).await.status, 200);
    refused(&mirror(&r, &at("/a/blob"), &any).await, 409, "mirrored blob hash does not match auth x tag");
    refused(&mirror(&r, &at("/missing"), &any).await, 502, "mirror source returned an error");
    refused(&mirror(&r, &at("/loop"), &any).await, 502, "too many redirects");
    refused(&mirror(&r, &at("/scheme"), &any).await, 400, "mirror url must be http(s)");
    refused(&mirror(&r, &at("/huge"), &any).await, 413, "blob too large (max 300000 bytes)");
    refused(&mirror(&r, &at("/endless"), &any).await, 413, "blob too large (max 300000 bytes)");
    refused(&mirror(&r, &at("/liar"), &sha(b"<html><script>1</script>")).await, 415, "type application/octet-stream is not allowed");
    for (p, why) in [("/stall", "mirror source too slow"), ("/trickle", "mirror fetch timed out"), ("/silent", "mirror fetch timed out")] {
        let t = Instant::now();
        refused(&mirror(&r, &at(p), &any).await, 504, why);
        assert!(t.elapsed() < Duration::from_secs(3));
    }
    until("nothing is left over", || files(&r).iter().all(|f| f.starts_with(&sha(&d)))).await;
}

/// The relay inside this process, for what only the admin panel reaches.
async fn in_process(settings: Value) -> (Arc<beamhop::app::App>, Relay) {
    // borrowed for its folder and its HTTP client
    let mut r = Relay::start().await;
    r.signal("-TERM");
    let l = beamhop::http::listen("127.0.0.1", 0).unwrap();
    r.port = l.local_addr().unwrap().port();
    let mut c = beamhop::config::Config { data_dir: r.dir.join("inner"), owners: vec![pk(&key(OWNER))], public_url: Some(r.http("")), ..Default::default() };
    c.blossom.uploads_per_minute_per_ip = 0;
    let (app, _) = beamhop::app::App::open(c, tokio::runtime::Handle::current()).unwrap();
    app.update_settings(&json!({ "blossom": { "uploadAccess": "members" } })).await.unwrap();
    app.update_settings(&settings).await.unwrap();
    beamhop::blossom::start(&app);
    tokio::spawn(beamhop::http::run(app.clone(), l));
    (app, r)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moderation() {
    let (app, r) = in_process(json!({ "blossom": { "requireApproval": true } })).await;
    let b = &app.blossom;
    let (u, own, d) = (key(1), key(OWNER), picture(400, 400, image::ImageFormat::Png, 255));
    let (h, by) = (sha(&d), "mod");
    let path = format!("/{h}");
    let upk = beamhop::util::parse_pubkey(&pk(&u)).unwrap();
    assert_eq!(put(&r, &u, &d, "").await.status, 201);
    // pending: only for its owner and staff
    refused(&r.get(&path).await, 404, "blob not found");
    assert_eq!(as_user(&r, &key(2), &path, "get").await.status, 404);
    refused(&del(&r, &key(2), &h).await, 404, "blob not found");
    let mine = as_user(&r, &u, &path, "get").await;
    assert_eq!((mine.status, mine.header("cache-control")), (200, Some("private, no-store")));
    assert_eq!(as_user(&r, &own, &format!("/thumb/{h}.webp"), "get").await.status, 200);
    let list = format!("/list/{}", pk(&u));
    assert_eq!(r.get(&list).await.text(), "[]");
    assert_eq!(as_user(&r, &u, &list, "list").await.json()[0]["sha256"], h);
    let rec = b.get(&app, &h).unwrap();
    assert_eq!((&rec["status"], &rec["owners"], &rec["moderatedBy"], &rec["hasThumbnail"], &rec["thumbnailUrl"]), (&json!("pending"), &json!([pk(&u)]), &Value::Null, &json!(true), &json!(r.http(&format!("/thumb/{h}.webp")))));
    assert_eq!(b.stats(&app), json!({ "count": 1, "bytes": d.len(), "byType": [{ "type": "image", "count": 1, "bytes": d.len() }], "pending": 1 }));
    // deleting and uploading again doesn't get around the review, even when it's off by now
    app.update_settings(&json!({ "blossom": { "requireApproval": false } })).await.unwrap();
    assert_eq!(del(&r, &u, &h).await.status, 200);
    assert_eq!((b.totals(), b.usage(&app, &upk)), ((0, 0), (0, 0)));
    assert_eq!(put(&r, &u, &d, "").await.status, 201);
    assert_eq!(b.get(&app, &h).unwrap()["status"], "pending");
    b.set_status(&app, &h, "approved", by).await.unwrap();
    assert_eq!(r.get(&path).await.body, d);
    // blocked: only staff, and nobody uploads it
    b.set_status(&app, &h, "blocked", by).await.unwrap();
    assert_eq!(b.get(&app, &h).unwrap()["moderatedBy"], by);
    assert_eq!((r.get(&path).await.status, as_user(&r, &u, &path, "get").await.status, as_user(&r, &own, &path, "get").await.status), (404, 404, 200));
    refused(&put(&r, &key(2), &d, "").await, 403, "blob is blocked on this server");
    assert!(b.set_status(&app, &h, "nope", by).await.is_err() && b.set_status(&app, &"0".repeat(64), "blocked", by).await.is_err());
    // its owner may still delete it, which leaves the hash on the blocklist
    assert_eq!(del(&r, &u, &h).await.status, 200);
    let l = b.blocklist(&app);
    assert_eq!((l.len(), &l[0]["sha256"], &l[0]["blockedBy"]), (1, &json!(h), &json!(by)));
    refused(&put(&r, &u, &d, "").await, 403, "blob is blocked on this server");
    assert!(b.unblock(&app, &h).await.unwrap() && !b.unblock(&app, &h).await.unwrap());
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(put(&r, &u, &d, "").await.status, 201);

    // removed by a moderator, with and without a block
    let e = png_bytes();
    assert_eq!(put(&r, &u, &e, "").await.status, 201);
    assert!(b.remove(&app, &sha(&e), true, by).await.unwrap());
    refused(&put(&r, &key(2), &e, "").await, 403, "blob is blocked on this server");
    let pre = [("X-SHA-256", &*sha(&e)), ("X-Content-Length", "9"), ("Authorization", &auth(&u, "upload", &[&sha(&e)]))];
    refused(&r.request("HEAD", "/upload", &pre, b"").await, 403, "blob is blocked on this server");
    assert!(!b.remove(&app, &"0".repeat(64), false, by).await.unwrap());
    // lists
    let text = b"%PDF-1.7 x".to_vec();
    assert_eq!(put(&r, &key(2), &text, "").await.status, 201);
    assert_eq!(put(&r, &key(2), &d, "").await.status, 200);
    let list = |q: ListQuery| { let (v, n) = b.list(&app, ListQuery { limit: if q.limit == 0 { 50 } else { q.limit }, ..q }); (v.iter().map(|b| b["sha256"].as_str().unwrap().to_string()).collect::<Vec<_>>(), n) };
    assert_eq!(list(ListQuery::default()).1, 2);
    assert_eq!((list(ListQuery { limit: 1, ..Default::default() }).0.len(), list(ListQuery { offset: 2, ..Default::default() }).0.len()), (1, 0));
    assert_eq!(list(ListQuery { kind: Some("application/".into()), ..Default::default() }), (vec![sha(&text)], 1));
    assert_eq!(list(ListQuery { pubkey: Some(upk), ..Default::default() }), (vec![h.clone()], 1));
    assert_eq!(list(ListQuery { status: Some("pending".into()), ..Default::default() }).1, 0);
    // a pubkey's blobs: shared ones stay
    assert_eq!(b.usage(&app, &upk), (1, d.len() as u64));
    assert_eq!(b.remove_owner(&app, &upk).await.unwrap(), 1);
    assert_eq!((r.get(&path).await.status, b.totals().0), (200, 2));
    assert_eq!(b.remove_owner(&app, &beamhop::util::parse_pubkey(&pk(&key(2))).unwrap()).await.unwrap(), 2);
    assert_eq!(b.totals(), (0, 0));
    assert_eq!(b.stats(&app)["byType"], json!([]));
    // a block racing an upload never leaves the blob behind
    for _ in 0..10 {
        let d = png_bytes();
        let h = sha(&d);
        let (p, _) = tokio::join!(put(&r, &u, &d, ""), b.remove(&app, &h, true, by));
        assert!(matches!(p.status, 201 | 403));
        assert_eq!(r.get(&format!("/{h}")).await.status, 404);
        assert!(!app.cfg().data_dir.join(format!("blobs/{}/{}/{h}", &h[..2], &h[2..4])).exists());
    }
}

/// Pseudo-random, so the size on the wire is the size in memory if anything held on to it.
fn noise(at: u64, out: &mut [u8]) {
    for (i, w) in out.chunks_mut(8).enumerate() {
        let x = (at + i as u64 * 8 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        w.copy_from_slice(&(x ^ x >> 29).to_le_bytes()[..w.len()]);
    }
}
const BIG: u64 = 80 << 20;
fn big(seed: u64) -> (String, impl Fn(u64, &mut [u8])) {
    use sha2::Digest;
    let fill = move |at: u64, b: &mut [u8]| {
        noise(at + (seed << 40), b);
        if at == 0 {
            b[..12].copy_from_slice(b"\0\0\0\x18ftypisom");
        }
    };
    let (mut h, mut b) = (sha2::Sha256::new(), vec![0; 1 << 20]);
    for i in 0..BIG >> 20 {
        fill(i << 20, &mut b);
        h.update(&b);
    }
    (hex(&h.finalize()), fill)
}
async fn send_big(r: &Relay, seed: u64) -> String {
    let (h, fill) = tokio::task::spawn_blocking(move || big(seed)).await.unwrap();
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    let a = auth(&key(1), "upload", &[&h]);
    s.write_all(format!("PUT /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nAuthorization: {a}\r\nContent-Length: {BIG}\r\n\r\n").as_bytes()).await.unwrap();
    let mut b = vec![0; 1 << 20];
    for i in 0..BIG >> 20 {
        fill(i << 20, &mut b);
        s.write_all(&b).await.unwrap();
    }
    let mut o = String::new();
    s.read_to_string(&mut o).await.unwrap();
    assert!(o.starts_with("HTTP/1.1 201"), "{o}");
    h
}
async fn read_big(r: &Relay, h: &str, seed: u64) {
    let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
    s.write_all(format!("GET /{h} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut s = tokio::io::BufReader::with_capacity(1 << 20, s);
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        tokio::io::AsyncBufReadExt::read_line(&mut s, &mut line).await.unwrap();
    }
    use sha2::Digest;
    let (mut x, mut b, mut n) = (sha2::Sha256::new(), vec![0; 1 << 20], 0);
    loop {
        let k = s.read(&mut b).await.unwrap();
        if k == 0 {
            break;
        }
        x.update(&b[..k]);
        n += k as u64;
    }
    assert_eq!((n, hex(&x.finalize())), (BIG, h.to_string()), "{seed}");
}
/// Runs `f`, returning the relay's private memory before and at its highest, in KiB.
async fn peak<T>(r: &Relay, f: impl Future<Output = T>) -> (u64, u64, T) {
    let (pid, before) = (r.pid(), anon_kb(r.pid()));
    let (top, stop) = (Arc::new(AtomicU64::new(before)), Arc::new(AtomicBool::new(false)));
    let (t, s) = (top.clone(), stop.clone());
    let w = std::thread::spawn(move || {
        while !s.load(Relaxed) {
            t.fetch_max(anon_kb(pid), Relaxed);
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let v = f.await;
    stop.store(true, Relaxed);
    w.join().unwrap();
    (before, top.load(Relaxed), v)
}

/// Huge pages make every thread's heap start at 2 MiB, which hides what transfers themselves need.
const SMALL_PAGES: &[(&str, &str)] = &[("MIMALLOC_ALLOW_THP", "0")];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_files_stay_out_of_memory() {
    for (env, one, six) in [(SMALL_PAGES, 4 << 10, 8 << 10), (&[][..], 16 << 10, 40 << 10)] {
        let r = relay_with(env, json!({ "blossom": { "defaultQuotaBytes": 0 } }), json!({})).await;
        r.get("/").await;
        let (idle, up, h) = peak(&r, send_big(&r, 1)).await;
        let (_, down, _) = peak(&r, read_big(&r, &h, 1)).await;
        let (_, many, _) = peak(&r, async { tokio::join!(send_big(&r, 2), send_big(&r, 3), send_big(&r, 4), read_big(&r, &h, 1), read_big(&r, &h, 1), read_big(&r, &h, 1)) }).await;
        eprintln!("RssAnon {env:?}: idle {idle} KiB, 80 MiB upload {up}, download {down}, three of each at once {many}");
        assert!(up.max(down) < idle + one && many < idle + six);
        // a client that hangs up halfway doesn't bother anyone, and the end of a file is as quick to get as its start
        let mut s = TcpStream::connect(("127.0.0.1", r.port)).await.unwrap();
        s.write_all(format!("GET /{h} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
        s.read_exact(&mut [0; 1000]).await.unwrap();
        drop(s);
        let g = r.request("GET", &format!("/{h}"), &[("Range", "bytes=-100000")], b"").await;
        let mut want = vec![0; 1 << 20];
        big(1).1(BIG - (1 << 20), &mut want);
        assert!(g.status == 206 && g.body == want[(1 << 20) - 100_000..]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_pictures_decode_in_little_memory() {
    let r = relay_with(SMALL_PAGES, json!({}), json!({})).await;
    let photo = tokio::task::spawn_blocking(|| picture(6000, 4000, image::ImageFormat::Jpeg, 255)).await.unwrap();
    let (idle, top, p) = peak(&r, put(&r, &key(1), &photo, "")).await;
    assert!(p.text().contains("thumb"));
    eprintln!("RssAnon: idle {idle} KiB, thumbnail of a 24-megapixel JPEG {top}");
    // 72 MB as pixels
    assert!(top < idle + (32 << 10));
}

// ------------------------------------------------------------------ S3

#[derive(Default)]
struct Bucket {
    objects: BTreeMap<String, (Bytes, String)>,
    log: Vec<String>,
    /// answers to give instead, first to last
    fail: Vec<u16>,
}
/// Enough of S3 to store, read, copy and delete; checks what requests must carry.
async fn fake_s3() -> (u16, Arc<Mutex<Bucket>>) {
    let state = Arc::new(Mutex::new(Bucket::default()));
    let s = state.clone();
    let port = origin(move |q: Request<Bytes>| {
        let mut b = s.lock().unwrap();
        let h = |n: &str| q.headers().get(n).map(|v| v.to_str().unwrap().to_string());
        let key = q.uri().path().strip_prefix("/media/").unwrap_or("?").to_string();
        let say = |n: u16, d: Bytes| Response::builder().status(n).body(Full::new(d).map_err(|e| match e {}).boxed_unsync()).unwrap();
        b.log.push(format!("{} {key}", q.method()));
        let a = h("authorization").unwrap_or_default();
        let signed = a.starts_with("AWS4-HMAC-SHA256 Credential=id/") && a.contains("/eu-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;");
        let r = if !b.fail.is_empty() {
            say(b.fail.remove(0), "<Error>".into())
        } else if !signed || h("x-amz-content-sha256") != Some(sha(q.body())) {
            say(403, "<Error><Code>SignatureDoesNotMatch</Code></Error>".into())
        } else {
            match q.method().as_str() {
                // several parts put together
                "POST" if q.uri().query() == Some("uploads=") => say(200, "<R><UploadId>a+b/c</UploadId></R>".into()),
                "POST" => {
                    let n = q.body().windows(6).filter(|w| w == b"<Part>").count();
                    let all: Vec<u8> = (1..=n).flat_map(|i| b.objects.remove(&format!("part-{i}")).unwrap().0).collect();
                    b.objects.insert(key, (all.into(), "application/octet-stream".into()));
                    say(200, "<CompleteMultipartUploadResult/>".into())
                }
                "PUT" if q.uri().query().is_some() => {
                    let n = q.uri().query().unwrap().strip_prefix("partNumber=").unwrap().strip_suffix("&uploadId=a%2Bb%2Fc").unwrap().to_string();
                    b.objects.insert(format!("part-{n}"), (q.body().clone(), String::new()));
                    let mut r = say(200, Bytes::new());
                    r.headers_mut().insert("etag", format!("\"{n}\"").parse().unwrap());
                    r
                }
                "PUT" => match h("x-amz-copy-source") {
                    Some(from) => match b.objects.get(from.strip_prefix("/media/").unwrap()).cloned() {
                        Some(o) => {
                            b.objects.insert(key, o);
                            say(200, "<CopyObjectResult/>".into())
                        }
                        None => say(404, "<Error><Code>NoSuchKey</Code></Error>".into()),
                    },
                    None => {
                        b.objects.insert(key, (q.body().clone(), h("content-type").unwrap()));
                        say(200, Bytes::new())
                    }
                },
                "DELETE" => {
                    b.objects.remove(&key);
                    say(204, Bytes::new())
                }
                _ => match (b.objects.get(&key), h("range")) {
                    (None, _) => say(404, Bytes::new()),
                    (Some((d, _)), Some(r)) => {
                        let (x, y) = r.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                        say(206, d.slice(x.parse::<usize>().unwrap()..=y.parse::<usize>().unwrap()))
                    }
                    (Some((d, _)), None) => say(200, d.clone()),
                },
            }
        };
        Box::pin(async move { r })
    }).await;
    (port, state)
}
fn s3_config(port: u16, public: Option<&str>) -> Value {
    json!({ "s3": { "endpoint": format!("http://127.0.0.1:{port}"), "region": "eu-1", "bucket": "media", "accessKeyId": "id", "secretAccessKey": "secret", "publicUrl": public } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn s3_storage() {
    let (port, s3) = fake_s3().await;
    let r = relay_with(SMALL_PAGES, json!({ "blossom": { "allowedMimeTypes": [], "defaultQuotaBytes": 0 } }), s3_config(port, None)).await;
    let keys = || s3.lock().unwrap().objects.keys().cloned().collect::<Vec<_>>();
    until("the check at start", || s3.lock().unwrap().log.iter().any(|l| l.starts_with("DELETE beamhop-startup-check-"))).await;
    let (u, d) = (key(1), picture(500, 300, image::ImageFormat::Png, 255));
    let h = sha(&d);
    assert_eq!(put(&r, &u, &d, "").await.status, 201);
    assert_eq!(keys(), [h.clone(), format!("{h}.thumb.webp")]);
    assert_eq!(r.get(&format!("/{h}")).await.body, d);
    let g = r.request("GET", &format!("/{h}"), &[("Range", "bytes=5-9")], b"").await;
    assert_eq!((g.status, g.header("content-range"), &g.body[..]), (206, Some(&*format!("bytes 5-9/{}", d.len())), &d[5..10]));
    assert_eq!(r.get(&format!("/thumb/{h}.webp")).await.status, 200);
    // an object that vanished: missing until someone uploads it again
    s3.lock().unwrap().objects.remove(&h);
    refused(&r.get(&format!("/{h}")).await, 404, "blob data missing");
    assert_eq!(put(&r, &key(2), &d, "").await.status, 200);
    assert_eq!(r.get(&format!("/{h}")).await.body, d);
    for k in [&u, &key(2)] {
        assert_eq!(del(&r, k, &h).await.status, 200);
    }
    until("the objects are deleted", || keys().is_empty()).await;
    // a hiccup is retried, an outage refuses the upload and leaves no record
    let e = png_bytes();
    s3.lock().unwrap().fail = vec![500, 503];
    assert_eq!(put(&r, &u, &e, "").await.status, 201);
    let f = png_bytes();
    s3.lock().unwrap().fail = vec![500, 500, 500];
    refused(&put(&r, &u, &f, "").await, 500, "internal error");
    assert_eq!(r.get(&format!("/{}", sha(&f))).await.status, 404);
    assert_eq!(r.get(&format!("/list/{}", pk(&u))).await.json().as_array().unwrap().len(), 1);
    // large ones pass through without being held here
    let (a, b, h) = peak(&r, send_big(&r, 7)).await;
    let (_, c, _) = peak(&r, read_big(&r, &h, 7)).await;
    eprintln!("RssAnon with S3: idle {a} KiB, 80 MiB upload {b} KiB, download {c} KiB");
    assert!(b.max(c) < a + (6 << 10));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_with_a_public_address() {
    let (port, s3) = fake_s3().await;
    let set = json!({ "blossom": { "allowedMimeTypes": [], "requireApproval": true } });
    let mut r = relay(set, s3_config(port, Some("https://cdn.example/"))).await;
    let keys = || s3.lock().unwrap().objects.keys().cloned().collect::<Vec<_>>();
    let (u, d, svg) = (key(1), picture(400, 400, image::ImageFormat::Png, 255), b"<svg><script>1</script></svg>");
    let h = sha(&d);
    assert_eq!(put(&r, &u, &d, "").await.status, 201);
    // where nobody can guess it
    assert!(keys().iter().all(|k| k.starts_with("quarantine-") && !k.contains(&h)), "{:?}", keys());
    assert_eq!(as_user(&r, &u, &format!("/{h}"), "get").await.body, d);
    let bare = json!({ "blossom": { "requireApproval": false } });
    change(&mut r, bare).await;
    assert_eq!(put(&r, &u, svg, "").await.status, 201);
    assert_eq!(s3.lock().unwrap().objects[&sha(svg)].1, "application/octet-stream");
    assert_eq!(r.get(&format!("/{}", sha(svg))).await.body, svg);
    let e = png_bytes();
    assert_eq!(put(&r, &u, &e, "").await.status, 201);
    let g = r.get(&format!("/{}.png", sha(&e))).await;
    assert_eq!((g.status, g.header("location")), (307, Some(&*format!("https://cdn.example/{}", sha(&e)))));
    // approving moves it to its public key, blocking moves it back
    r.signal("-TERM");
    let mut c = beamhop::config::Config { data_dir: r.dir.join("data"), ..Default::default() };
    c.blossom.s3 = Some(serde_json::from_value(s3_config(port, Some("https://cdn.example/"))["s3"].clone()).unwrap());
    let (app, _) = beamhop::app::App::open(c, tokio::runtime::Handle::current()).unwrap();
    let b = &app.blossom;
    b.set_status(&app, &h, "approved", "mod").await.unwrap();
    assert!(keys().contains(&h) && keys().contains(&format!("{h}.thumb.webp")) && !keys().iter().any(|k| k.starts_with("quarantine-")));
    b.set_status(&app, &h, "blocked", "mod").await.unwrap();
    assert!(!keys().contains(&h) && !keys().contains(&format!("{h}.thumb.webp")));
    assert!(b.remove(&app, &h, false, "mod").await.unwrap());
    assert!(!keys().iter().any(|k| k.starts_with("quarantine-")));
}
async fn change(r: &mut Relay, settings: Value) {
    r.signal("-TERM");
    set_stopped(r, settings).await;
}

// ------------------------------------------------------------------ the panel's Storage page

async fn storage(r: &Relay, method: &str, path: &str, v: Value) -> Reply {
    r.api(&r.owner, method, &format!("/admin/api/storage{path}"), v).await
}
async fn moved(r: &Relay) -> Value {
    for _ in 0..400 {
        let v = storage(r, "GET", "", Value::Null).await.json();
        if v["move"]["running"] == false {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("still moving");
}
fn bucket(port: u16, public: Option<&str>, secret: &str) -> Value {
    let mut v = s3_config(port, public)["s3"].clone();
    (v["kind"], v["secretAccessKey"]) = ("s3".into(), secret.into());
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switching_storage() {
    let (port, s3) = fake_s3().await;
    let mut r = relay(json!({ "blossom": { "allowedMimeTypes": [] } }), json!({})).await;
    let keys = || s3.lock().unwrap().objects.keys().cloned().collect::<Vec<_>>();
    let u = key(1);
    let mut all: Vec<Vec<u8>> = (0..12).map(|_| png_bytes()).collect();
    all.push(picture(500, 300, image::ImageFormat::Png, 255));
    for d in &all {
        assert_eq!(put(&r, &u, d, "").await.status, 201);
    }
    let served = async |r: &Relay, all: &[Vec<u8>]| {
        for d in all {
            assert!(r.get(&format!("/{}", sha(d))).await.body == *d);
        }
        assert_eq!(r.get(&format!("/thumb/{}.webp", sha(&all[12]))).await.status, 200);
    };
    // only owners, and nothing changes unless the new place works
    assert_eq!(r.api(&key(2), "GET", "/admin/api/storage", Value::Null).await.status, 401);
    for (v, why) in [(json!({ "kind": "disk", "path": "relative" }), "full path"), (json!({ "kind": "disk", "path": "/proc/nope" }), "/proc/nope"),
        (json!({ "kind": "s3", "endpoint": "http://127.0.0.1:1", "bucket": "b" }), "secret"), (bucket(1, None, "x"), "S3")] {
        let t = storage(&r, "POST", "/test", json!({ "storage": v })).await;
        assert!(t.status == 400 && t.json()["error"].as_str().unwrap().contains(why), "{}", t.text());
        assert_eq!(storage(&r, "PUT", "", json!({ "storage": v })).await.status, 400);
    }
    assert_eq!(storage(&r, "POST", "/test", json!({ "storage": bucket(port, None, "secret") })).await.json()["ok"], true);
    // without moving: new files go to the bucket, the others are still served from disk, also after a restart
    let v = storage(&r, "PUT", "", json!({ "storage": bucket(port, None, "secret"), "move": false })).await;
    assert_eq!(v.status, 200, "{}", v.text());
    assert!(!v.text().contains("\"secret\"") && v.json()["main"]["secretSet"] == true && v.json()["old"]["kind"] == "disk");
    all.push(png_bytes());
    assert_eq!(put(&r, &u, &all[13], "").await.status, 201);
    assert_eq!(keys(), [sha(&all[13])]);
    r.signal("-TERM");
    r.boot().await;
    served(&r, &all).await;
    // moving, while everything stays available; one that fails is kept and tried again
    s3.lock().unwrap().fail = vec![500, 500, 500];
    assert_eq!(storage(&r, "POST", "/move", json!({})).await.status, 200);
    let v = moved(&r).await;
    assert!(v["move"]["failed"] == 1 && v["old"]["kind"] == "disk", "{v}");
    served(&r, &all).await;
    storage(&r, "POST", "/move", json!({})).await;
    served(&r, &all).await;
    let v = moved(&r).await;
    assert_eq!((&v["move"]["failed"], &v["old"]), (&json!(0), &Value::Null), "{v}");
    assert_eq!((files(&r).len(), keys().len()), (0, 15));
    served(&r, &all).await;
    // and back to another folder, with a deletion in between
    let dir = r.dir.join("elsewhere");
    assert_eq!(storage(&r, "PUT", "", json!({ "storage": { "kind": "disk", "path": dir }, "move": true })).await.status, 200);
    let gone = all.pop().unwrap();
    assert_eq!(del(&r, &u, &sha(&gone)).await.status, 200);
    assert_eq!(moved(&r).await["old"], Value::Null);
    until("the bucket is empty", || keys().is_empty()).await;
    served(&r, &all).await;
    assert_eq!(r.get(&format!("/{}", sha(&gone))).await.status, 404);
    // a damaged file isn't passed on
    let h = sha(&all[0]);
    std::fs::write(dir.join(&h[..2]).join(&h[2..4]).join(&h), vec![0; all[0].len()]).unwrap();
    storage(&r, "PUT", "", json!({ "storage": { "kind": "disk", "path": r.dir.join("third") }, "move": true })).await;
    let v = moved(&r).await;
    assert!(v["move"]["failed"] == 1 && v["move"]["error"].as_str().unwrap().contains("damaged"), "{v}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_files_follow_new_credentials() {
    let (port, s3) = fake_s3().await;
    let r = relay(json!({ "blossom": { "allowedMimeTypes": [], "requireApproval": true } }), s3_config(port, Some("https://cdn.example"))).await;
    let (u, d) = (key(1), png_bytes());
    assert_eq!(put(&r, &u, &d, "").await.status, 201);
    let before = s3.lock().unwrap().objects.keys().next().unwrap().clone();
    let v = storage(&r, "PUT", "", json!({ "storage": bucket(port, Some("https://cdn.example"), "another secret") })).await;
    assert_eq!(v.status, 200, "{}", v.text());
    assert!(v.json()["old"].is_null() && !s3.lock().unwrap().objects.contains_key(&before));
    assert_eq!(as_user(&r, &u, &format!("/{}", sha(&d)), "get").await.body, d);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn daily_backups() {
    let (port, s3) = fake_s3().await;
    let r = relay(json!({ "limits": { "maxContentLength": 100_000, "maxEventBytes": 200_000, "maxMessageBytes": 250_000 } }), json!({})).await;
    // enough that doesn't compress for more than one part
    let mut c = r.connect().await;
    let mut lines = String::new();
    for _ in 0..180 {
        lines += &format!("{}\n", note(&key(1), &(0..90_000).map(|_| (33 + random::<1>()[0] % 90) as char).filter(|c| *c != '"' && *c != '\\').collect::<String>()));
    }
    let a = nip98(&r.owner, &r.http("/admin/api/events/import?bypassPolicies=true"), "POST", b"");
    let p = r.request("POST", "/admin/api/events/import?bypassPolicies=true", &[("Authorization", &a), ("Content-Type", "application/x-ndjson")], lines.as_bytes()).await;
    assert_eq!(p.json()["imported"], 180, "{}", p.text());
    let api = async |m: &str, v: Value| r.api(&r.owner, m, "/admin/api/server/backups", v).await;
    let mut b = bucket(port, None, "secret");
    b.as_object_mut().unwrap().remove("kind");
    for (v, why) in [(json!({ "enabled": true, "s3": b }), "passphrase"), (json!({ "enabled": true, "s3": b, "passphrase": "short" }), "8 characters"), (json!({ "enabled": true, "minute": 1440 }), "minute"),
        (json!({ "enabled": true, "passphrase": "long enough", "s3": { "endpoint": "http://127.0.0.1:1", "bucket": "b", "accessKeyId": "i", "secretAccessKey": "s" } }), "S3")] {
        let p = api("PUT", v).await;
        assert!(p.status == 400 && p.json()["error"].as_str().unwrap().contains(why), "{}", p.text());
    }
    assert_eq!(api("POST", json!({})).await.status, 409);
    let p = api("PUT", json!({ "enabled": true, "minute": 200, "keep": 2, "s3": b, "passphrase": "long enough" })).await;
    let v = p.json();
    assert!(p.status == 200 && !p.text().contains("long enough") && !p.text().contains("\"secret\"") && v["nextAt"].as_u64().unwrap() > now(), "{v}");
    // later changes don't need the secrets again
    assert_eq!(api("PUT", json!({ "keep": 2, "s3": { "endpoint": b["endpoint"], "region": "eu-1", "bucket": "media", "accessKeyId": "id" } })).await.status, 200);
    let run = async || {
        assert_eq!(api("POST", json!({})).await.status, 200);
        loop {
            let v = api("GET", Value::Null).await.json();
            if v["progress"]["running"] == false {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };
    let keys = || s3.lock().unwrap().objects.keys().filter(|k| k.starts_with("beamhop-backups/")).cloned().collect::<Vec<_>>();
    let v = run().await;
    assert!(v["error"].is_null() && v["items"][0]["size"].as_u64().unwrap() > 9 << 20, "{v}");
    assert!(s3.lock().unwrap().log.iter().any(|l| l.starts_with("POST ")), "in parts");
    // a failure leaves nothing behind and is shown
    s3.lock().unwrap().fail = vec![403];
    let v = run().await;
    assert!(v["error"].as_str().unwrap().contains("403") && keys().len() == 1, "{v}");
    // only the newest two stay
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        run().await;
    }
    let v = api("GET", Value::Null).await.json();
    assert_eq!((v["items"].as_array().unwrap().len(), keys().len(), &v["error"]), (2, 2, &Value::Null), "{v}");
    assert_eq!(c.query(json!([{ "limit": 1 }])).await.len(), 1);
    // and what's there can be restored
    let path = format!("/admin/api/server/backups/{}", v["items"][0]["at"]);
    let d = r.api(&r.owner, "GET", &path, Value::Null).await;
    assert_eq!(d.body.len() as u64, v["items"][0]["size"].as_u64().unwrap());
    let cfg = beamhop::config::Config { data_dir: r.dir.join("elsewhere"), ..Default::default() };
    let (h, _) = tokio::task::spawn_blocking(move || beamhop::backup::stage(&cfg, &d.body[..], Some("long enough"), beamhop::backup::Address::Here)).await.unwrap().unwrap();
    assert_eq!(h.events, 180);
}
