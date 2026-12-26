//! Counters, a REQ latency histogram, and hourly / per-minute history kept in the database for the dashboard.
use crate::event::EventRef;
use crate::store::{Res, WTx};
use crate::util::{Key32, hex, now};
use hashbrown::HashMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

macro_rules! counters {
    ($($n:ident),*) => {
        #[derive(Default)]
        pub struct Counters { $(pub $n: AtomicU64),* }
        #[derive(Default, Clone, Copy)]
        pub struct Totals { $(pub $n: u64),* }
        impl Counters { pub fn totals(&self) -> Totals { Totals { $($n: self.$n.load(Relaxed)),* } } }
    };
}
counters!(events_in, events_out, reqs, rejected, bytes_in, bytes_out, blobs_uploaded, blob_bytes_served, connects);

/// What happened within one hour.
#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Hour {
    pub kinds: HashMap<u16, u64>,
    /// pubkey → (accepted, rejected)
    pub authors: HashMap<String, (u64, u64)>,
    /// "code\0reason" → count
    pub rejections: HashMap<String, u64>,
    /// "CC\0country\0city\0lat\0lon" → (connections, events)
    pub geo: HashMap<String, (u64, u64)>,
}
#[derive(Default)]
struct Live {
    kinds: HashMap<u16, u64>,
    authors: HashMap<Key32, (u64, u64)>,
    rejections: HashMap<String, u64>,
    geo: HashMap<String, (u64, u64)>,
}

/// One minute of history.
#[derive(Default, Serialize, Deserialize, Clone, Copy)]
#[serde(default)]
pub struct Minute {
    pub connections: f64,
    pub events_in: f64,
    pub events_out: f64,
    pub req: f64,
    pub rejected: f64,
    pub cpu: f64,
    pub memory: f64,
    pub req_latency_p95: f64,
    pub blobs_uploaded: f64,
    pub blob_bytes_served: f64,
}
impl Minute {
    /// (value, whether buckets add up rather than average)
    pub fn get(&self, name: &str) -> Option<(f64, bool)> {
        Some(match name {
            "connections" => (self.connections, false),
            "events_in" => (self.events_in, true),
            "events_out" => (self.events_out, true),
            "req" => (self.req, true),
            "rejected" => (self.rejected, true),
            "cpu" => (self.cpu, false),
            "memory" => (self.memory, false),
            "req_latency_p95" => (self.req_latency_p95, false),
            "blobs_uploaded" => (self.blobs_uploaded, true),
            "blob_bytes_served" => (self.blob_bytes_served, true),
            _ => return None,
        })
    }
}

/// Upper bounds of the latency buckets in microseconds.
const BOUNDS: [u64; 16] = [50, 100, 200, 400, 800, 1600, 3200, 6400, 12_800, 25_600, 51_200, 102_400, 409_600, 1_638_400, 6_553_600, u64::MAX];

#[derive(Default, Clone, Copy)]
pub struct Sample {
    pub cpu: f64,
    pub rss: u64,
    pub anon: u64,
    pub per_sec: [f64; 4],
    pub latency: [f64; 3],
}

pub struct Metrics {
    pub c: Counters,
    latency: [AtomicU64; 16],
    live: Mutex<Live>,
    pub started: Instant,
    pub sample: Mutex<Sample>,
    last: Mutex<(Totals, Instant, f64)>,
    minute: Mutex<Totals>,
}

/// Distinct authors and reasons kept per hour; the tail is dropped.
const MAX_KEYS: usize = 5000;

impl Metrics {
    pub fn new() -> Metrics {
        Metrics {
            c: Default::default(), latency: Default::default(), live: Default::default(), started: Instant::now(), sample: Default::default(),
            last: Mutex::new((Totals::default(), Instant::now(), cpu_seconds())), minute: Default::default(),
        }
    }
    pub fn accepted(&self, e: EventRef, geo: Option<String>) {
        self.c.events_in.fetch_add(1, Relaxed);
        let mut l = self.live.lock();
        *l.kinds.entry(e.kind()).or_insert(0) += 1;
        if l.authors.len() < MAX_KEYS || l.authors.contains_key(e.pubkey()) {
            l.authors.entry(*e.pubkey()).or_insert((0, 0)).0 += 1;
        }
        if let Some(g) = geo {
            l.geo.entry(g).or_insert((0, 0)).1 += 1;
        }
    }
    pub fn rejected(&self, pk: Option<&Key32>, reason: &str) {
        self.c.rejected.fetch_add(1, Relaxed);
        let code = reason.split_once(':').map_or("error", |r| r.0);
        // ids and keys in a reason would make every entry unique
        let text: String = reason.chars().take(100).collect();
        let mut l = self.live.lock();
        let key = format!("{code}\0{text}");
        if l.rejections.len() < 500 || l.rejections.contains_key(&key) {
            *l.rejections.entry(key).or_insert(0) += 1;
        } else {
            *l.rejections.entry(format!("{code}\0(other)")).or_insert(0) += 1;
        }
        if let Some(pk) = pk {
            if l.authors.len() < MAX_KEYS || l.authors.contains_key(pk) {
                l.authors.entry(*pk).or_insert((0, 0)).1 += 1;
            }
        }
    }
    pub fn connected(&self, geo: Option<String>) {
        self.c.connects.fetch_add(1, Relaxed);
        if let Some(g) = geo {
            self.live.lock().geo.entry(g).or_insert((0, 0)).0 += 1;
        }
    }
    pub fn query_done(&self, d: Duration) {
        let us = d.as_micros() as u64;
        let i = BOUNDS.iter().position(|b| us <= *b).unwrap_or(15);
        self.latency[i].fetch_add(1, Relaxed);
    }
    fn percentiles(&self, reset: bool) -> [f64; 3] {
        let v: Vec<u64> = self.latency.iter().map(|a| if reset { a.swap(0, Relaxed) } else { a.load(Relaxed) }).collect();
        let total: u64 = v.iter().sum();
        [0.5, 0.95, 0.99].map(|p| {
            let (want, mut n) = ((total as f64 * p).ceil() as u64, 0);
            for (i, c) in v.iter().enumerate() {
                n += c;
                if total > 0 && n >= want {
                    return BOUNDS[i.min(14)] as f64 / 1000.0;
                }
            }
            0.0
        })
    }

    /// Called every two seconds.
    pub fn tick(&self) {
        let t = self.c.totals();
        let mut last = self.last.lock();
        let dt = last.1.elapsed().as_secs_f64().max(0.001);
        let cpu = cpu_seconds();
        let (rss, anon) = memory();
        let rate = |a: u64, b: u64| (a - b) as f64 / dt;
        *self.sample.lock() = Sample {
            cpu: (cpu - last.2) / dt * 100.0, rss, anon, latency: self.percentiles(false),
            per_sec: [rate(t.events_in, last.0.events_in), rate(t.events_out, last.0.events_out), rate(t.reqs, last.0.reqs), rate(t.rejected, last.0.rejected)],
        };
        *last = (t, Instant::now(), cpu);
    }
    /// Called every minute: what to append to the history.
    pub fn minute(&self, connections: usize) -> Minute {
        let t = self.c.totals();
        let mut m = self.minute.lock();
        let p = std::mem::replace(&mut *m, t);
        let s = *self.sample.lock();
        Minute {
            connections: connections as f64, events_in: (t.events_in - p.events_in) as f64, events_out: (t.events_out - p.events_out) as f64,
            req: (t.reqs - p.reqs) as f64, rejected: (t.rejected - p.rejected) as f64, cpu: s.cpu, memory: s.rss as f64,
            req_latency_p95: self.percentiles(true)[1], blobs_uploaded: (t.blobs_uploaded - p.blobs_uploaded) as f64,
            blob_bytes_served: (t.blob_bytes_served - p.blob_bytes_served) as f64,
        }
    }
    /// Moves the hour's counts gathered so far into the database.
    pub fn flush(&self) -> impl FnOnce(&mut WTx) -> Res<()> + Send + 'static {
        let l = std::mem::take(&mut *self.live.lock());
        move |w| {
            if l.kinds.is_empty() && l.rejections.is_empty() && l.geo.is_empty() {
                return Ok(());
            }
            let key = format!("{:012}", now() / 3600 * 3600);
            let mut h: Hour = w.kv_get("mhour", &key)?.unwrap_or_default();
            l.kinds.into_iter().for_each(|(k, n)| *h.kinds.entry(k).or_insert(0) += n);
            l.rejections.into_iter().for_each(|(k, n)| *h.rejections.entry(k).or_insert(0) += n);
            for (k, (a, b)) in l.geo {
                let e = h.geo.entry(k).or_insert((0, 0));
                *e = (e.0 + a, e.1 + b);
            }
            for (k, (a, b)) in l.authors {
                let k = hex(&k);
                if h.authors.len() < MAX_KEYS || h.authors.contains_key(&k) {
                    let e = h.authors.entry(k).or_insert((0, 0));
                    *e = (e.0 + a, e.1 + b);
                }
            }
            w.kv_put("mhour", &key, &h)
        }
    }
    pub fn latency_buckets(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        BOUNDS.iter().zip(&self.latency).map(|(b, c)| (*b, c.load(Relaxed)))
    }
}

pub fn cpu_seconds() -> f64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage fills the struct we own
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let s = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    s(u.ru_utime) + s(u.ru_stime)
}
/// (resident, of which not backed by the database file)
pub fn memory() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        let kb = |n: &str| s.lines().find_map(|l| l.strip_prefix(n)).and_then(|v| v.trim().trim_end_matches(" kB").parse::<u64>().ok()).unwrap_or(0);
        return (kb("VmRSS:") * 1024, kb("RssAnon:") * 1024);
    }
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let peak = u.ru_maxrss as u64 * if cfg!(target_os = "macos") { 1 } else { 1024 };
    (peak, peak)
}
