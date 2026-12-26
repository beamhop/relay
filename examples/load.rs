//! Load generator for any Nostr relay.
//!
//!   cargo run --release --example load -- ws://127.0.0.1:3334 [write|dup|query|fanout|idle|all] [--events N] [--conns N]
//!       [--file events.jsonl]
//!
//! `gen N` prints N signed events as JSON lines, so relays can be compared on the same data.
use beamhop::event::{Ev, Tags};
use beamhop::util::{hex, now};
use futures_util::{SinkExt, StreamExt};
use secp256k1::{Keypair, SECP256K1};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

const AUTHORS: usize = 2000;
fn author(i: usize) -> Keypair {
    let mut k = [7u8; 32];
    k[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
    Keypair::from_seckey_byte_array(SECP256K1, k).unwrap()
}
/// xorshift, so every run generates the same events
fn rnd(s: &mut u64) -> usize {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    (*s >> 1) as usize
}
/// A mix resembling a public relay: notes, replies, reactions, reposts, with a few very active authors.
fn event(i: usize, base: u64, keys: &[Keypair]) -> Ev {
    let mut s = 0x9e3779b97f4a7c15u64 ^ (i as u64 + 1).wrapping_mul(0xbf58476d1ce4e5b9);
    rnd(&mut s);
    let r = rnd(&mut s) % 1000;
    let a = (r * r / 1000 * AUTHORS / 1000).min(AUTHORS - 1);
    let hexid = |s: &mut u64| hex(&beamhop::util::sha256(&((rnd(s) % 5000) as u64).to_be_bytes()));
    let mut t = Tags::default();
    let kind = match rnd(&mut s) % 10 { 0..=3 => 7, 4 => 6, _ => 1 };
    if kind != 1 || rnd(&mut s).is_multiple_of(2) {
        t.push(["e", &hexid(&mut s), "wss://relay.example.com", "root"]);
        t.push(["p", &hex(&keys[rnd(&mut s) % AUTHORS].x_only_public_key().0.serialize())]);
    }
    const W: [&str; 24] = ["nostr", "bitcoin", "relay", "today", "the", "a", "of", "good", "morning", "zap", "coffee", "people", "building", "open", "protocol", "client", "and", "to", "with", "🎉", "really", "nice", "network", "freedom"];
    if rnd(&mut s).is_multiple_of(5) {
        t.push(["t", W[rnd(&mut s) % 24]]);
    }
    let mut c = String::new();
    if kind == 7 {
        c.push('+');
    } else {
        for _ in 0..5 + rnd(&mut s) % 60 {
            c.push_str(W[rnd(&mut s) % 24]);
            c.push(' ');
        }
    }
    Ev::sign(&keys[a], kind, base - 86400 * 30 + (i as u64 * 7) % (86400 * 30), t, c)
}
fn generate(n: usize, seed: usize) -> Vec<String> {
    let keys: Vec<Keypair> = (0..AUTHORS).map(author).collect();
    let base = now();
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let mut out = Vec::with_capacity(n);
    std::thread::scope(|s| {
        let h: Vec<_> = (0..cores).map(|c| {
            let keys = &keys;
            s.spawn(move || (n * c / cores..n * (c + 1) / cores).map(|i| {
                let e = event(i + seed, base, keys);
                String::from_utf8(e.pack(0).unwrap().view().json().to_vec()).unwrap()
            }).collect::<Vec<_>>())
        }).collect();
        h.into_iter().for_each(|h| out.extend(h.join().unwrap()));
    });
    out
}

async fn connect(url: &str) -> Ws {
    let c = WebSocketConfig::default().read_buffer_size(16 << 10).write_buffer_size(0);
    for i in 0..50 {
        match tokio_tungstenite::connect_async_with_config(url, Some(c), true).await {
            Ok(w) => return w.0,
            Err(e) if i == 49 => panic!("connect: {e}"),
            Err(_) => tokio::time::sleep(Duration::from_millis(20 * i)).await,
        }
    }
    unreachable!()
}
fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(0.0)
}
fn report(name: &str, s: String) {
    println!("{name:<10} {s}");
}

/// EVENT → OK, with up to `window` unanswered per connection.
async fn write(url: &str, name: &str, events: Arc<Vec<String>>, conns: usize, window: usize) {
    let t = Instant::now();
    let tasks: Vec<_> = (0..conns).map(|c| {
        let (url, events) = (url.to_string(), events.clone());
        tokio::spawn(async move {
            let mut ws = connect(&url).await;
            let mine: Vec<&String> = events.iter().skip(c).step_by(conns).collect();
            let (mut sent, mut done, mut refused, mut lat) = (0, 0, 0, Vec::new());
            let mut at = std::collections::VecDeque::new();
            while done < mine.len() {
                while sent < mine.len() && sent - done < window {
                    ws.feed(Message::text(format!("[\"EVENT\",{}]", mine[sent]))).await.unwrap();
                    at.push_back(Instant::now());
                    sent += 1;
                }
                ws.flush().await.unwrap();
                match ws.next().await {
                    Some(Ok(Message::Text(m))) if m.starts_with("[\"OK\"") => {
                        done += 1;
                        lat.push(at.pop_front().unwrap().elapsed().as_secs_f64() * 1000.0);
                        if !m.contains(",true,") {
                            refused += 1;
                            if refused == 1 { eprintln!("{m}") }
                        }
                    }
                    Some(Ok(_)) => {}
                    e => panic!("{e:?}"),
                }
            }
            (lat, refused)
        })
    }).collect();
    let (mut lat, mut refused) = (vec![], 0);
    for t in tasks {
        let r = t.await.unwrap();
        lat.extend(r.0);
        refused += r.1;
    }
    let s = t.elapsed().as_secs_f64();
    report(name, format!("{:>8.0} events/s   p50 {:.1} ms  p99 {:.1} ms{}", events.len() as f64 / s, pct(&mut lat, 0.5), pct(&mut lat, 0.99), if refused > 0 { format!("  REFUSED {refused}") } else { String::new() }));
}

/// REQ → EOSE for the queries clients run most.
async fn query(url: &str, conns: usize, secs: f64) {
    let pks: Arc<Vec<String>> = Arc::new((0..AUTHORS).map(|i| hex(&author(i).x_only_public_key().0.serialize())).collect());
    let shapes: [(&str, fn(&mut u64, &[String]) -> String); 5] = [
        ("feed", |s, p| { let o = rnd(s) % (AUTHORS - 300); format!(r#"{{"kinds":[1,6],"authors":["{}"],"limit":50}}"#, p[o..o + 300].join("\",\"")) }),
        ("thread", |s, _| format!(r##"{{"kinds":[1,7],"#e":["{}"],"limit":200}}"##, hex(&beamhop::util::sha256(&((rnd(s) % 5000) as u64).to_be_bytes())))),
        ("profile", |s, p| format!(r#"{{"authors":["{}"],"limit":20}}"#, p[rnd(s) % AUTHORS])),
        ("mentions", |s, p| format!(r##"{{"kinds":[1,6,7],"#p":["{}"],"limit":50}}"##, p[rnd(s) % AUTHORS])),
        ("global", |_, _| r#"{"kinds":[1],"limit":100}"#.into()),
    ];
    for (name, f) in shapes {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        let tasks: Vec<_> = (0..conns).map(|c| {
            let (url, pks) = (url.to_string(), pks.clone());
            tokio::spawn(async move {
                let mut ws = connect(&url).await;
                let (mut s, mut lat, mut events) = (c as u64 * 77 + 5, vec![], 0usize);
                while Instant::now() < end {
                    let q = f(&mut s, &pks);
                    let t = Instant::now();
                    ws.send(Message::text(format!("[\"REQ\",\"q\",{q}]"))).await.unwrap();
                    loop {
                        match ws.next().await {
                            Some(Ok(Message::Text(m))) if m.starts_with("[\"EVENT\"") => events += 1,
                            Some(Ok(Message::Text(m))) if m.starts_with("[\"EOSE\"") => break,
                            Some(Ok(Message::Text(m))) if m.starts_with("[\"CLOSED\"") => panic!("{m}"),
                            Some(Ok(_)) => {}
                            e => panic!("{e:?}"),
                        }
                    }
                    lat.push(t.elapsed().as_secs_f64() * 1000.0);
                    ws.send(Message::text("[\"CLOSE\",\"q\"]")).await.unwrap();
                }
                (lat, events)
            })
        }).collect();
        let (mut lat, mut events) = (vec![], 0);
        for t in tasks {
            let r = t.await.unwrap();
            lat.extend(r.0);
            events += r.1;
        }
        let n = lat.len();
        report(name, format!("{:>8.0} req/s   {:>9.0} events/s   p50 {:.2} ms  p99 {:.2} ms", n as f64 / secs, events as f64 / secs, pct(&mut lat, 0.5), pct(&mut lat, 0.99)));
    }
}

/// Live delivery of a few events to many subscribers.
async fn fanout(url: &str, conns: usize, events: usize) {
    let got = Arc::new(AtomicUsize::new(0));
    let mut subs = vec![];
    for _ in 0..conns {
        let mut ws = connect(url).await;
        ws.send(Message::text(r#"["REQ","l",{"kinds":[1111],"limit":0}]"#)).await.unwrap();
        while !matches!(ws.next().await, Some(Ok(Message::Text(m))) if m.starts_with("[\"EOSE\"")) {}
        let got = got.clone();
        subs.push(tokio::spawn(async move {
            while let Some(Ok(m)) = ws.next().await {
                if matches!(&m, Message::Text(m) if m.starts_with("[\"EVENT\"")) {
                    got.fetch_add(1, Relaxed);
                }
            }
        }));
    }
    let mut ws = connect(url).await;
    let k = author(5);
    let evs: Vec<_> = (0..events).map(|i| Ev::sign(&k, 1111, now(), Tags::default(), format!("{i} {}", "x".repeat(200))).pack(0).unwrap()).collect();
    let t = Instant::now();
    for e in &evs {
        ws.feed(Message::text(format!("[\"EVENT\",{}]", e.view().json_str()))).await.unwrap();
    }
    ws.flush().await.unwrap();
    while got.load(Relaxed) < conns * events && t.elapsed() < Duration::from_secs(60) {
        tokio::time::sleep(Duration::from_millis(1)).await;
        while let Ok(Some(_)) = tokio::time::timeout(Duration::ZERO, ws.next()).await {}
    }
    let (n, s) = (got.load(Relaxed), t.elapsed().as_secs_f64());
    report("fanout", format!("{:>8.0} deliveries/s   {conns} subscribers × {events} events, {n} arrived in {s:.2} s", n as f64 / s));
    subs.iter().for_each(|s| s.abort());
}

/// Opens connections with a typical set of subscriptions and holds them.
async fn idle(url: &str, conns: usize, hold: u64) {
    let pks: Vec<String> = (0..AUTHORS).map(|i| hex(&author(i).x_only_public_key().0.serialize())).collect();
    let t = Instant::now();
    let mut all = vec![];
    for c in 0..conns {
        let mut ws = connect(url).await;
        let o = c % (AUTHORS - 150);
        ws.send(Message::text(format!(r#"["REQ","feed",{{"kinds":[1,6],"authors":["{}"],"limit":1}}]"#, pks[o..o + 150].join("\",\"")))).await.unwrap();
        ws.send(Message::text(format!(r##"["REQ","notif",{{"#p":["{}"],"limit":1}}]"##, pks[o]))).await.unwrap();
        let mut n = 0;
        while n < 2 {
            if matches!(ws.next().await, Some(Ok(Message::Text(m))) if m.starts_with("[\"EOSE\"")) {
                n += 1;
            }
        }
        all.push(ws);
    }
    report("idle", format!("{conns} connections with 2 subscriptions each, opened in {:.1} s; holding {hold} s", t.elapsed().as_secs_f64()));
    tokio::time::sleep(Duration::from_secs(hold)).await;
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let opt = |n: &str| a.iter().position(|x| x == n).and_then(|i| a.get(i + 1)).cloned();
    let num = |n: &str, d: usize| opt(n).map_or(d, |v| v.parse().expect("a number"));
    if a.first().is_some_and(|x| x == "gen") {
        use std::io::Write;
        let mut o = std::io::BufWriter::new(std::io::stdout().lock());
        generate(a[1].parse().unwrap(), num("--seed", 0)).iter().for_each(|e| writeln!(o, "{e}").unwrap());
        return;
    }
    let url = a.first().expect("relay URL").clone();
    let what = a.get(1).filter(|w| !w.starts_with("--")).map_or("all", String::as_str);
    let has = |w: &str| what == "all" || what == w;
    if has("write") || what == "dup" {
        let ev = Arc::new(match opt("--file") {
            Some(f) => std::fs::read_to_string(f).unwrap().lines().map(String::from).collect(),
            None => generate(num("--events", 50_000), num("--seed", 10_000_000)),
        });
        if has("write") {
            let one = Arc::new(ev[..200.min(ev.len())].to_vec());
            write(url.as_str(), "write-1", one, 1, 1).await;
            write(url.as_str(), "write", Arc::new(ev[200.min(ev.len())..].to_vec()), num("--conns", 32), 64).await;
        }
        write(url.as_str(), "duplicate", ev, num("--conns", 32), 64).await;
    }
    if has("query") {
        query(&url, num("--conns", 32), num("--secs", 3) as f64).await;
    }
    if has("fanout") {
        fanout(&url, num("--subs", 1000), num("--live", 500)).await;
    }
    if what == "idle" {
        idle(&url, num("--conns", 5000), num("--hold", 20) as u64).await;
    }
}
