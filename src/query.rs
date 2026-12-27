//! Stored queries. They run on their own threads in short slices, so a slow scan or a cold disk never holds up the
//! network threads, and a client that reads slowly holds neither a snapshot nor more than one page of results.
use crate::app::App;
use crate::event::EventRef;
use crate::filter::Filter;
use crate::hub::{Conn, Out};
use crate::store::{Budget, Cursor, Emit, Slice};
use crate::util::Key32;
use parking_lot::{Condvar, Mutex};
use smallvec::SmallVec;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Task = Box<dyn FnOnce() + Send>;
#[derive(Default)]
pub struct Pool {
    q: Mutex<(VecDeque<Task>, bool)>,
    cv: Condvar,
    threads: std::sync::atomic::AtomicUsize,
}
impl Pool {
    pub fn start(threads: usize) -> Arc<Pool> {
        let p = Arc::new(Pool::default());
        p.grow(threads);
        p
    }
    /// Sees to it that there are at least so many threads.
    pub fn grow(self: &Arc<Self>, threads: usize) {
        for i in self.threads.fetch_max(threads, std::sync::atomic::Ordering::Relaxed)..threads {
            let p = self.clone();
            std::thread::Builder::new().name(format!("query-{i}")).stack_size(1 << 20).spawn(move || p.work()).expect("query thread");
        }
    }
    fn work(&self) {
        loop {
            let mut g = self.q.lock();
            let t = loop {
                if let Some(t) = g.0.pop_front() {
                    break t;
                }
                if g.1 {
                    return;
                }
                self.cv.wait(&mut g);
            };
            drop(g);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(t)).is_err() {
                crate::log::error("query", "a query panicked");
            }
        }
    }
    pub fn run(&self, t: impl FnOnce() + Send + 'static) {
        self.q.lock().0.push_back(Box::new(t));
        self.cv.notify_one();
    }
    pub async fn call<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.run(move || {
            let _ = tx.send(f());
        });
        rx.await.ok()
    }
    pub fn stop(&self) {
        self.q.lock().1 = true;
        self.cv.notify_all();
    }
}

/// A REQ whose stored events are being sent.
pub struct Req {
    pub sub: u32,
    /// JSON-escaped subscription id
    pub name: Arc<[u8]>,
    pub cursors: Vec<Cursor>,
    pub search: Vec<Filter>,
    pub authed: SmallVec<[Key32; 1]>,
    pub started: Instant,
    pub sent: u32,
    pub hidden: u32,
    pub max_evid: Option<u64>,
    /// time spent running, for the per-address budget
    pub spent: Duration,
}
pub struct Page {
    pub sub: u32,
    /// WebSocket frames, ready to send
    pub bytes: Vec<u8>,
    pub events: u32,
    /// events numbered up to this were part of the query
    pub snapshot: u64,
    /// what's left to run; None once EOSE was sent
    pub rest: Option<Box<Req>>,
}

const PAGE_BYTES: usize = 128 << 10;
/// Events a client isn't allowed to see that one REQ will skip while filling its limit.
const MAX_HIDDEN: u32 = 5000;

pub fn run(app: &Arc<App>, conn: Arc<Conn>, mut r: Box<Req>) {
    let app = app.clone();
    app.clone().pool.run(move || {
        if conn.gone.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let page = step(&app, &conn, &mut r);
        let sub = r.sub;
        let done = |mut bytes: Vec<u8>, name: &[u8], err: bool| {
            let mut m = Vec::with_capacity(name.len() + 40);
            if err {
                m.extend_from_slice(b"[\"CLOSED\",\"");
                m.extend_from_slice(name);
                m.extend_from_slice(b"\",\"error: query failed\"]");
            } else {
                m.extend_from_slice(b"[\"EOSE\",\"");
                m.extend_from_slice(name);
                m.extend_from_slice(b"\"]");
            }
            crate::ws::text(&mut bytes, &m);
            bytes
        };
        let p = match page {
            Ok((bytes, events, Slice::More)) => Page { sub, bytes, events, snapshot: r.max_evid.unwrap_or(0), rest: Some(r) },
            Ok((bytes, events, Slice::Done)) => {
                app.metrics.query_done(r.started.elapsed());
                app.charge_query(&conn, r.spent);
                Page { sub, bytes: done(bytes, &r.name, false), events, snapshot: r.max_evid.unwrap_or(0), rest: None }
            }
            Err(e) => {
                if app.store.remote().and_then(|p| p.trouble()).is_none() {
                    crate::log::error("query", &e.to_string());
                }
                Page { sub, bytes: done(Vec::new(), &r.name, true), events: 0, snapshot: u64::MAX, rest: None }
            }
        };
        conn.push(Out::Page(Box::new(p)));
    });
}

fn step(app: &App, conn: &Conn, r: &mut Req) -> crate::store::Res<(Vec<u8>, u32, Slice)> {
    let t0 = Instant::now();
    let t = app.store.read()?;
    let max_evid = match r.max_evid {
        Some(e) => e,
        None => app.store.last_evid(&t)?,
    };
    r.max_evid = Some(max_evid);
    let mut bytes = Vec::new();
    let mut events = 0;
    let (name, authed) = (r.name.clone(), r.authed.clone());
    let mut hidden = r.hidden;
    let now = crate::util::now();
    let visible = |e: EventRef| (e.expiration() == 0 || e.expiration() > now) && app.visible(e, &authed);
    let mut emit = |e: EventRef| {
        crate::ws::event(&mut bytes, &name, e.json());
        events += 1;
        bytes.len() >= PAGE_BYTES
    };
    for f in std::mem::take(&mut r.search) {
        let limit = f.limit.unwrap_or(100).min(100) as usize;
        crate::search::search(&app.store, &t, &f, limit, t0 + Duration::from_millis(300), visible, |e| {
            emit(e);
            Emit::Sent
        })?;
    }
    let b = Budget { until: t0 + Duration::from_millis(10), max_evid };
    let s = app.store.slice(&t, &mut r.cursors, &b, |_, e| {
        if !visible(e) {
            hidden += 1;
            return if hidden > MAX_HIDDEN { Emit::SentAndPause } else { Emit::Hidden };
        }
        if emit(e) { Emit::SentAndPause } else { Emit::Sent }
    })?;
    let _ = conn;
    r.hidden = hidden;
    r.sent += events;
    r.spent += t0.elapsed();
    let s = if hidden > MAX_HIDDEN || r.spent > Duration::from_secs(20) { Slice::Done } else { s };
    Ok((bytes, events, s))
}
