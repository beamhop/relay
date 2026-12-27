//! The writer thread. Jobs that arrive while a transaction is being synced to disk are committed together in the next
//! one, so throughput grows with load while every acknowledged event is durable.
use crate::event::Event;
use crate::store::{Res, Saved, Store, WTx};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

type Work = Box<dyn FnOnce(&mut WTx) -> Res<()> + Send>;
type Done = Box<dyn FnOnce(bool) + Send>;

enum Job {
    /// `done` runs after the commit, on the delivery thread
    Save(Event, Box<dyn FnOnce(Result<Saved, String>, Event) + Send>),
    Run(Work, Done),
    /// between two transactions, with everything before it written
    Alone(Box<dyn FnOnce(&Store) + Send>),
    Stop,
}

#[derive(Clone)]
pub struct Writer {
    tx: Sender<Job>,
    queued: Arc<AtomicUsize>,
    pub search: Arc<AtomicBool>,
}

const MAX_BATCH: usize = 2000;

impl Writer {
    pub fn start(store: Arc<Store>, search: bool) -> (Writer, std::thread::JoinHandle<()>) {
        let (tx, rx) = channel();
        let w = Writer { tx, queued: Default::default(), search: Arc::new(search.into()) };
        let (q, s) = (w.queued.clone(), w.search.clone());
        let h = std::thread::Builder::new().name("writer".into()).spawn(move || run(&store, rx, &q, &s)).expect("writer thread");
        (w, h)
    }
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }
    pub fn save(&self, e: Event, done: impl FnOnce(Result<Saved, String>, Event) + Send + 'static) {
        self.queued.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Job::Save(e, Box::new(done)));
    }
    pub fn submit(&self, work: impl FnOnce(&mut WTx) -> Res<()> + Send + 'static, done: impl FnOnce(bool) + Send + 'static) {
        self.queued.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Job::Run(Box::new(work), Box::new(done)));
    }
    /// Runs `f` in a write transaction; resolves once it's on disk.
    pub async fn run<T: Send + 'static>(&self, f: impl FnOnce(&mut WTx) -> Res<T> + Send + 'static) -> Result<T, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let slot = Arc::new(parking_lot::Mutex::new(None));
        let put = slot.clone();
        self.submit(
            move |w| {
                *put.lock() = Some(f(w)?);
                Ok(())
            },
            move |ok| {
                let _ = tx.send(if ok { slot.lock().take() } else { None });
            },
        );
        rx.await.ok().flatten().ok_or_else(|| "database write failed".to_string())
    }
    /// The same for threads outside the async runtime.
    pub fn run_blocking<T: Send + 'static>(&self, f: impl FnOnce(&mut WTx) -> Res<T> + Send + 'static) -> Result<T, String> {
        let (tx, rx) = channel();
        let slot = Arc::new(parking_lot::Mutex::new(None));
        let put = slot.clone();
        self.submit(
            move |w| {
                *put.lock() = Some(f(w)?);
                Ok(())
            },
            move |ok| {
                let _ = tx.send(if ok { slot.lock().take() } else { None });
            },
        );
        rx.recv().ok().flatten().ok_or_else(|| "database write failed".to_string())
    }
    /// Runs `f` while nothing is being written; writes wait for it.
    pub async fn alone<T: Send + 'static>(&self, f: impl FnOnce(&Store) -> T + Send + 'static) -> Result<T, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.queued.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(Job::Alone(Box::new(move |s| drop(tx.send(f(s))))));
        rx.await.map_err(|_| "database write failed".to_string())
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Job::Stop);
    }
}

type Finished = Vec<Box<dyn FnOnce() + Send>>;

fn run(store: &Store, rx: Receiver<Job>, queued: &AtomicUsize, search: &AtomicBool) {
    // answers and live delivery happen on their own thread, so the next commit can start right away
    let (out, finished) = channel::<Finished>();
    let delivery = std::thread::Builder::new()
        .name("delivery".into())
        .spawn(move || {
            for batch in finished {
                for f in batch {
                    f();
                }
            }
        })
        .expect("delivery thread");
    let mut index_done = false;
    let mut since_index = 0;
    let mut stopping = false;
    while !stopping {
        let first = if index_done || !search.load(Ordering::Relaxed) {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(Duration::from_millis(20))
        };
        let mut jobs = match first {
            Ok(j) => vec![j],
            Err(RecvTimeoutError::Timeout) => {
                index_done = index(store, 500);
                since_index = 0;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while jobs.len() < MAX_BATCH {
            match rx.try_recv() {
                Ok(j) => jobs.push(j),
                Err(_) => break,
            }
        }
        let n = jobs.len();
        queued.fetch_sub(jobs.iter().filter(|j| !matches!(j, Job::Stop)).count(), Ordering::Relaxed);
        let mut jobs = std::collections::VecDeque::from(jobs);
        while let Some(j) = jobs.pop_front() {
            let mut batch = vec![match j {
                Job::Stop => {
                    stopping = true;
                    continue;
                }
                Job::Alone(f) => {
                    f(store);
                    continue;
                }
                j => j,
            }];
            // A remote database can fail at any time. What doesn't concern events must not fail with it, so only
            // plain events share a transaction there.
            let remote = store.remote().is_some();
            let save = matches!(batch[0], Job::Save(..));
            while let Some(j) = jobs.pop_front_if(|j| if remote { save && matches!(j, Job::Save(..)) } else { matches!(j, Job::Save(..) | Job::Run(..)) }) {
                batch.push(j);
            }
            let _ = out.send(write(store, batch, remote && save));
        }
        index_done = false;
        since_index += n;
        if since_index >= 20_000 && search.load(Ordering::Relaxed) {
            index_done = index(store, since_index);
            since_index = 0;
        }
    }
    drop(out);
    let _ = delivery.join();
    let _ = store.env.force_sync();
}

/// One transaction. Returns what to do once it's over.
fn write(store: &Store, jobs: Vec<Job>, warm: bool) -> Finished {
    let mut done: Finished = Vec::with_capacity(jobs.len());
    let ok = Arc::new(AtomicBool::new(false));
    let mut failed: Option<String> = None;
    let mut w = match WTx::begin(store) {
        Ok(w) => Some(w),
        Err(e) => {
            failed = Some(e.to_string());
            None
        }
    };
    if let (Some(w), true) = (&mut w, warm) {
        let evs: Vec<&Event> = jobs.iter().filter_map(|j| if let Job::Save(e, _) = j { Some(e) } else { None }).collect();
        if let Err(e) = w.warm_saves(&evs) {
            failed = Some(e.to_string());
        }
    }
    for j in jobs {
        match j {
            Job::Save(e, cb) => {
                let r = match (&mut w, &failed) {
                    (Some(w), None) => w.save(&e).map_err(|e| {
                        failed = Some(e.to_string());
                        String::new()
                    }),
                    _ => Err(String::new()),
                };
                let ok = ok.clone();
                done.push(Box::new(move || {
                    let r = if ok.load(Ordering::Acquire) { r } else { Err("error: could not store the event, try again".into()) };
                    cb(r, e)
                }));
            }
            Job::Run(work, cb) => {
                if let (Some(w), None) = (&mut w, &failed) {
                    if let Err(e) = work(w) {
                        failed = Some(e.to_string());
                    }
                }
                let ok = ok.clone();
                done.push(Box::new(move || cb(ok.load(Ordering::Acquire))));
            }
            Job::Alone(_) | Job::Stop => unreachable!("handled by the caller"),
        }
    }
    if failed.is_none() {
        match w.take().map(|w| w.commit()) {
            Some(Ok(())) => ok.store(true, Ordering::Release),
            Some(Err(e)) => failed = Some(e.to_string()),
            None => {}
        }
    }
    if let Some(e) = failed {
        // an outage is reported once, not for every event
        if store.remote().and_then(|p| p.trouble()).is_none() {
            crate::log::error("storage", &format!("write failed: {e}"));
        }
    }
    done
}

/// Returns whether the search index has caught up.
fn index(store: &Store, max: usize) -> bool {
    // a remote database sends them all over again, so not too many at once
    let max = if store.remote().is_some() { max.min(1000) } else { max };
    let r = WTx::begin(store).and_then(|mut w| {
        let n = crate::search::index_some(&mut w, max)?;
        if n > 0 {
            w.commit()?;
        }
        Ok(n)
    });
    match r {
        Ok(n) => n < max,
        Err(e) => {
            if store.remote().and_then(|p| p.trouble()).is_none() {
                crate::log::error("search", &format!("indexing failed: {e}"));
            }
            true
        }
    }
}
