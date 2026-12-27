//! Moving the events between the built-in database and a Postgres one while the relay runs.
//!
//! Both hold the same events under the same numbers, so a copy starts by comparing the two block by block and moves
//! only what differs; one that was interrupted, or is years old, simply goes on. Changes made meanwhile are repeated at
//! the end, the last of them while writing waits for a moment, and then the relay uses the other database. The one it
//! leaves stays as it was, so going back is as quick.
use crate::app::App;
use crate::event::{Ev, Event};
use crate::pg::{Block, Buried, Pg, Target, res};
use crate::store::{Journal, Res, Store, WTx};
use crate::util::{hex, now, random};
use crate::writer::Writer;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

/// Threads for queries while each of them waits for another machine.
pub const QUERIES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Postgres,
    Builtin,
}
/// What to do with the events of another relay in the database.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Existing {
    #[default]
    Refuse,
    Erase,
    /// take them over first
    Merge,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Task {
    to: Side,
    /// use the other database afterwards
    switch: bool,
    #[serde(default)]
    existing: Existing,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub target: Option<Target>,
    /// the events are in `target`
    pub active: bool,
    /// goes on after a restart
    task: Option<Task>,
    /// when the database that isn't in use was last the same
    copied_at: Option<u64>,
}
#[derive(Clone, Default, Serialize)]
pub struct Progress {
    running: bool,
    to: Option<Side>,
    switch: bool,
    /// comparing, merging, copying, indexing or finishing
    phase: &'static str,
    done: u64,
    total: u64,
    #[serde(rename = "startedAt")]
    started_at: u64,
    error: Option<String>,
}
#[derive(Default)]
pub struct Database {
    progress: Mutex<Progress>,
    stop: AtomicBool,
    /// one copy at a time
    copying: Mutex<()>,
    /// a database being copied to, not in use yet
    next: Mutex<Option<Arc<Pg>>>,
    checking: AtomicBool,
    told: AtomicBool,
}

pub fn state(s: &Store) -> State {
    s.kv_get("server", "database").unwrap_or_default()
}
/// The history the local events belong to, and this installation.
fn identity(s: &Store) -> (String, String) {
    (s.kv_get("meta", "lineage").unwrap_or_default(), s.kv_get("meta", "instance").unwrap_or_default())
}
fn connect(s: &Store, t: Target) -> Result<Arc<Pg>, String> {
    let (lineage, instance) = identity(s);
    Pg::new(t, lineage, s.seed, instance).map(Arc::new)
}
/// Called once the store is open, before anything needs events.
pub fn open(s: &Arc<Store>, w: &Writer) -> Result<(), String> {
    if identity(s).0.is_empty() {
        w.run_blocking(|w| {
            w.kv_put("meta", "lineage", &hex(&random::<16>()))?;
            w.kv_put("meta", "instance", &hex(&random::<16>()))
        })?;
    }
    let st = state(s);
    if let (true, Some(t)) = (st.active, st.target) {
        let pg = connect(s, t)?;
        if let Err(e) = pg.ready() {
            crate::log::error("database", &format!("{} can't be reached: {e}; trying again", pg.target.shown()));
        }
        s.set_remote(Some(pg));
    }
    Ok(())
}
/// A restored backup is another history from here on, and has nothing to do with the old server's database.
pub fn forget(w: &mut WTx) -> Res<()> {
    for (ns, k) in [("meta", "lineage"), ("meta", "instance"), ("server", "database")] {
        w.kv_del(ns, k)?;
    }
    Ok(())
}
pub fn start(app: &Arc<App>) {
    // claims the database before anyone else can
    if let Some(p) = app.store.remote() {
        let _ = p.beat();
    }
    if let Some(t) = state(&app.store).task {
        begin(app, t);
    }
}
pub fn close(app: &App) {
    for pg in app.store.remote().into_iter().chain(app.database.next.lock().take()) {
        pg.release();
    }
}

/// Every two seconds.
pub fn tick(app: &Arc<App>, n: u64) {
    let d = &app.database;
    let (pg, next) = (app.store.remote(), d.next.lock().clone());
    if (pg.is_none() && next.is_none()) || (!n.is_multiple_of(5) && pg.as_ref().is_none_or(|p| p.trouble().is_none())) || d.checking.swap(true, Relaxed) {
        return;
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(p) = next {
            let _ = p.beat();
        }
        if let Some(p) = pg {
            let r = p.beat();
            match (&r, app.database.told.load(Relaxed)) {
                (Err(e), false) if p.trouble().is_some() => {
                    app.database.told.store(true, Relaxed);
                    app.alert("critical", "The database can't be reached", &format!("{e}. New events are refused until it's back."));
                }
                (Ok(()), true) => {
                    app.database.told.store(false, Relaxed);
                    app.alert("info", "The database is back", "Events are stored and served again.");
                }
                _ => {}
            }
            if r.is_ok() && (n.is_multiple_of(30) || p.size_bytes() == 0) {
                p.measure();
                // someone may have put an older copy of the database in place
                if app.store.kv_get::<u64>("meta", "indexed").unwrap_or(0) >= p.next() {
                    app.writer.submit(crate::search::clear, |_| {});
                }
            }
        }
        app.database.checking.store(false, Relaxed);
    });
}

// ------------------------------------------------------------------ what the panel does

pub fn view(app: &App) -> Value {
    let st = state(&app.store);
    let pg = app.store.remote();
    let p = app.database.progress.lock().clone();
    json!({
        "engine": if pg.is_some() { "postgres" } else { "lmdb" }, "events": app.store.len(), "bytes": app.store.size_bytes(),
        "builtin": { "events": app.store.local_len(), "bytes": app.store.local_bytes() },
        "postgres": st.target.map(|t| json!({ "url": t.shown(), "schema": t.schema, "passwordSet": t.has_password(), "tls": pg.as_ref().map(|p| p.tls()) })),
        "trouble": pg.and_then(|p| p.trouble()), "copiedAt": st.copied_at, "move": p,
    })
}
pub fn test(app: &App, t: Target) -> Result<Value, String> {
    let pg = connect(&app.store, t)?;
    let r = pg.test().map_err(|e| e.why)?;
    let mine = identity(&app.store).0;
    let holds = r.meta.map(|m| json!({ "own": m.lineage == mine && m.seed == app.store.seed, "relay": m.relay, "events": m.count, "busy": m.busy }));
    Ok(json!({ "ok": true, "ms": r.ms, "server": r.server, "tls": r.tls, "holds": holds }))
}

async fn save(app: &App, f: impl FnOnce(&mut State) + Send + 'static) -> Result<(), String> {
    app.writer.run(move |w| change(w, f)).await
}
fn change(w: &mut WTx, f: impl FnOnce(&mut State)) -> Res<()> {
    let mut s: State = w.kv_get("server", "database")?.unwrap_or_default();
    f(&mut s);
    w.kv_put("server", "database", &s)
}
fn idle(app: &App) -> Result<(), String> {
    if app.database.progress.lock().running { Err("events are being copied; wait for that or stop it first".into()) } else { Ok(()) }
}

pub async fn to_postgres(app: &Arc<App>, t: Target, existing: Existing, switch: bool) -> Result<(), String> {
    idle(app)?;
    let (a, to) = (app.clone(), t.clone());
    let pg = tokio::task::spawn_blocking(move || -> Result<Arc<Pg>, String> {
        let pg = connect(&a.store, to)?;
        let holds = pg.test().map_err(|e| e.why)?.meta;
        let own = holds.as_ref().is_some_and(|m| m.lineage == identity(&a.store).0 && m.seed == a.store.seed);
        if holds.as_ref().is_some_and(|m| m.busy) {
            return Err("another relay is using this database; give this one a schema of its own".into());
        }
        if let Some(now) = a.store.remote() {
            // the same data at another address, or with another password
            if !own || holds.is_some_and(|m| m.next < now.next()) {
                return Err("this database doesn't hold the relay's events as they are now; go back to the built-in database first, and from there to this one".into());
            }
        } else if holds.is_some() && !own && existing == Existing::Refuse {
            return Err("this database holds another relay's events; choose what to do with them, or use another schema".into());
        }
        Ok(pg)
    }).await.map_err(|e| e.to_string())??;
    if app.store.remote().is_some() {
        return app.writer.alone(move |s| {
            let old = s.remote();
            if let Some(p) = &old {
                p.release();
            }
            s.set_remote(None);
            let mut r = pg.ready().map_err(|e| e.why);
            if r.is_ok() {
                r = keep(s, |w| change(w, |s| s.target = Some(t)));
            }
            s.set_remote(if r.is_ok() { Some(pg) } else { old });
            r
        }).await?;
    }
    let task = Task { to: Side::Postgres, switch, existing };
    let keep = task.clone();
    save(app, move |s| {
        s.target = Some(t);
        s.task = Some(keep);
    }).await?;
    begin(app, task);
    Ok(())
}
/// `force`: the other database is gone for good, so go on with what is here.
pub async fn to_builtin(app: &Arc<App>, switch: bool, force: bool) -> Result<(), String> {
    let Some(pg) = app.store.remote() else { return Err("the built-in database is already in use".into()) };
    if force {
        if pg.trouble().is_none() {
            return Err("the Postgres database can be reached, so nothing has to be given up; switch normally".into());
        }
        stop(app).await?;
        // a copy that was running gives up first
        while app.database.progress.lock().running {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        app.writer.alone(move |s| {
            let next = pg.next().max(s.kv_get::<u64>("meta", "indexed").unwrap_or(0) + 1).max(s.local_next().map_err(|e| e.to_string())?);
            s.set_remote(None);
            let r = keep(s, |w| {
                w.set_next(next)?;
                // the two go separate ways from here
                w.kv_put("meta", "lineage", &hex(&random::<16>()))?;
                change(w, |s| (s.active, s.task, s.copied_at) = (false, None, None))
            });
            if r.is_err() {
                s.set_remote(Some(pg));
            }
            r
        }).await??;
        app.database.told.store(false, Relaxed);
        crate::log::warn("database", "using the built-in database, without what was only in Postgres");
        return Ok(());
    }
    idle(app)?;
    pg.beat().map_err(|e| e.why)?;
    let task = Task { to: Side::Builtin, switch, existing: Existing::Refuse };
    let keep = task.clone();
    save(app, move |s| s.task = Some(keep)).await?;
    begin(app, task);
    Ok(())
}
pub async fn stop(app: &App) -> Result<(), String> {
    app.database.stop.store(true, Relaxed);
    save(app, |s| s.task = None).await
}

/// Changes the state from the writer's own thread.
fn keep(s: &Store, f: impl FnOnce(&mut WTx) -> Res<()>) -> Result<(), String> {
    WTx::begin(s).and_then(|mut w| {
        f(&mut w)?;
        w.commit()
    }).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ copying

const STOPPED: &str = "stopped";

fn begin(app: &Arc<App>, t: Task) {
    {
        let mut p = app.database.progress.lock();
        if p.running {
            return;
        }
        *p = Progress { running: true, to: Some(t.to), switch: t.switch, phase: "comparing", started_at: now(), ..Default::default() };
    }
    app.database.stop.store(false, Relaxed);
    let app = app.clone();
    std::thread::Builder::new().name("copy".into()).spawn(move || {
        let mut tries = 0;
        let r = loop {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&app, &t))).unwrap_or_else(|_| Err("copying failed unexpectedly".into()));
            let Err(e) = &r else { break r };
            let down = app.database.next.lock().clone().or_else(|| app.store.remote()).is_some_and(|p| p.trouble().is_some());
            if !down || tries >= 40 || stopped(&app) {
                break r;
            }
            // an interruption: goes on where it was
            tries += 1;
            app.database.progress.lock().error = Some(format!("{e}; trying again"));
            for _ in 0..15 {
                if !stopped(&app) {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        };
        if app.stopping.load(Relaxed) {
            return;
        }
        if let Some(p) = app.database.next.lock().take() {
            p.release();
        }
        let _ = app.writer.run_blocking(|w| change(w, |s| s.task = None));
        let mut p = app.database.progress.lock();
        p.running = false;
        p.error = r.err().filter(|e| e != STOPPED);
        let (error, n) = (p.error.clone(), p.done);
        drop(p);
        let name = if t.to == Side::Postgres { "Postgres" } else { "the built-in database" };
        match error {
            Some(e) => app.alert("warning", "The events couldn't be moved", &format!("{e}. The relay goes on with the database it had.")),
            None if stopped(&app) => crate::log::info("database", "copying stopped"),
            None if t.switch => app.alert("info", "Database changed", &format!("Events are now in {name}. {n} were copied.")),
            None => crate::log::info("database", &format!("copied {n} events to {name}")),
        }
    }).expect("copy thread");
}
fn stopped(app: &App) -> bool {
    app.database.stop.load(Relaxed) || app.stopping.load(Relaxed)
}

fn run(app: &Arc<App>, t: &Task) -> Result<(), String> {
    let _one = app.database.copying.lock();
    let pg = match t.to {
        Side::Builtin => app.store.remote().ok_or("the built-in database is already in use")?,
        Side::Postgres => {
            let pg = app.database.next.lock().clone();
            match pg {
                Some(p) => p,
                None => {
                    let p = connect(&app.store, state(&app.store).target.ok_or("no database was chosen")?)?;
                    *app.database.next.lock() = Some(p.clone());
                    p
                }
            }
        }
    };
    if t.to == Side::Postgres {
        let holds = pg.meta().map_err(|e| e.why)?;
        let (lineage, instance) = identity(&app.store);
        if let Some(m) = holds.filter(|m| m.lineage != lineage || m.seed != app.store.seed) {
            if t.existing == Existing::Merge && !m.busy {
                merge(app, &Pg::new(pg.target.clone(), m.lineage, m.seed, instance)?, m.count)?;
            }
        }
        pg.prepare(&crate::util::npub(&app.pubkey), t.existing != Existing::Refuse).map_err(|e| e.why)?;
    }
    let c = Copy { app, pg: &pg, up: t.to == Side::Postgres, backup: false };
    let _journal = Recording::start(&app.store);
    let mark = c.all()?;
    if !t.switch {
        return c.level(mark);
    }
    app.database.progress.lock().phase = "finishing";
    let (a, p, up) = (app.clone(), pg.clone(), c.up);
    let (tx, rx) = std::sync::mpsc::channel();
    app.rt.spawn(async move {
        let b = a.clone();
        let r = a.writer.alone(move |s| finish(&Copy { app: &b, pg: &p, up, backup: false }, s, mark, &p)).await;
        let _ = tx.send(r.unwrap_or_else(Err));
    });
    rx.recv().map_err(|_| "the relay is stopping")??;
    if t.to == Side::Postgres {
        app.database.next.lock().take();
        app.pool.grow(QUERIES);
    }
    Ok(())
}
/// Runs between two write transactions.
fn finish(c: &Copy, s: &Store, mark: u64, pg: &Arc<Pg>) -> Result<(), String> {
    if stopped(c.app) {
        return Err(STOPPED.into());
    }
    c.catch_up(mark, 0)?;
    let text = |e: heed::Error| e.to_string();
    if c.up {
        pg.settle(s.local_next().map_err(text)?, s.local_len()).map_err(|e| e.why)?;
        keep(s, |w| change(w, |s| (s.active, s.task, s.copied_at) = (true, None, Some(now()))))?;
        s.set_remote(Some(pg.clone()));
    } else {
        let next = pg.next().max(s.local_next().map_err(text)?);
        s.set_remote(None);
        let r = keep(s, |w| {
            w.set_next(next)?;
            change(w, |s| (s.active, s.task, s.copied_at) = (false, None, Some(now())))
        });
        if r.is_err() {
            s.set_remote(Some(pg.clone()));
            return r;
        }
        pg.release();
    }
    Ok(())
}
/// Brings the built-in database up to date for a backup. Does nothing while it's the one in use.
pub fn bring_home(app: &App) -> Result<(), String> {
    let Some(pg) = app.store.remote() else { return Ok(()) };
    let _one = app.database.copying.try_lock_for(Duration::from_secs(10)).ok_or("events are being copied at the moment; try again when that's done")?;
    let c = Copy { app, pg: &pg, up: false, backup: true };
    let _journal = Recording::start(&app.store);
    let mark = c.all()?;
    c.level(mark)
}

/// Deletions are noted down as long as this lives.
struct Recording<'a>(&'a Store);
impl<'a> Recording<'a> {
    fn start(s: &'a Store) -> Self {
        *s.journal.lock() = Some(Journal::default());
        Recording(s)
    }
}
impl Drop for Recording<'_> {
    fn drop(&mut self) {
        *self.0.journal.lock() = None;
    }
}

struct Copy<'a> {
    app: &'a App,
    pg: &'a Pg,
    /// from the built-in database to Postgres
    up: bool,
    /// for a backup, which stopping a move doesn't concern
    backup: bool,
}
impl Copy<'_> {
    fn s(&self) -> &Store {
        &self.app.store
    }
    fn blocks(&self, postgres: bool) -> Result<Vec<Block>, String> {
        if postgres { res(self.pg.blocks()) } else { self.s().blocks() }.map_err(|e| e.to_string())
    }
    fn evids(&self, postgres: bool, block: u64) -> Result<Vec<u64>, String> {
        if postgres { res(self.pg.evids(block)) } else { self.s().evids(block) }.map_err(|e| e.to_string())
    }
    fn place(&self, add: &[(u64, Event)], remove: &[u64], tombs: &[Buried], clear: bool) -> Result<(), String> {
        if self.up { res(self.pg.place(add, remove, tombs, clear)) } else { self.s().place(add, remove, tombs, clear) }.map_err(|e| e.to_string())
    }
    fn stopped(&self) -> bool {
        self.app.stopping.load(Relaxed) || (!self.backup && stopped(self.app))
    }
    fn phase(&self, p: &'static str) {
        self.progress(|x| x.phase = p);
    }
    /// What the panel shows is about moves only.
    fn progress(&self, f: impl FnOnce(&mut Progress)) {
        if !self.backup {
            f(&mut self.app.database.progress.lock());
        }
    }

    /// Makes both the same, but for what changed since. Returns the number up to which they are.
    fn all(&self) -> Result<u64, String> {
        let text = |e: heed::Error| e.to_string();
        self.phase("comparing");
        let mark = if self.up { self.s().local_next().map_err(text)? } else { self.pg.ready().map_err(|e| e.why)?; self.pg.next() } - 1;
        self.differences()?;
        let mut from = vec![];
        loop {
            let v = if self.up { self.s().tombs(&from, 5000) } else { res(self.pg.tombs(&from, 5000)) }.map_err(text)?;
            let first = from.is_empty();
            let Some(last) = v.last() else {
                if first {
                    self.place(&[], &[], &[], true)?;
                }
                break;
            };
            from = last.0.clone();
            self.place(&[], &[], &v.into_iter().map(|(k, u)| (k, Some(u))).collect::<Vec<_>>(), first)?;
        }
        if self.up {
            self.phase("indexing");
            self.pg.index().map_err(|e| e.why)?;
        }
        self.phase("copying");
        let mark = self.catch_up(mark, 200)?;
        // looks at everything once more: what is off now was changed at the wrong moment
        self.phase("comparing");
        for _ in 0..3 {
            if self.differences()? == 0 {
                break;
            }
        }
        self.catch_up(mark, 200)
    }
    /// Copies what the other database lacks and removes what it has too much. Returns how much that was.
    fn differences(&self) -> Result<u64, String> {
        let (from, to) = (self.blocks(!self.up)?, self.blocks(self.up)?);
        let have: HashMap<u64, Block> = to.iter().map(|b| (b.no, *b)).collect();
        let want: HashMap<u64, Block> = from.iter().map(|b| (b.no, *b)).collect();
        let count = |m: &HashMap<u64, Block>, no: &u64| m.get(no).map_or(0, |b| b.count);
        let mut nos: Vec<u64> = from.iter().chain(&to).filter(|b| have.get(&b.no) != want.get(&b.no)).map(|b| b.no).collect();
        nos.sort_unstable();
        nos.dedup();
        self.progress(|p| {
            p.total += nos.iter().map(|n| count(&want, n).saturating_sub(count(&have, n))).sum::<u64>();
            p.phase = if nos.is_empty() { "comparing" } else { "copying" };
        });
        let mut changed = 0;
        let mut size = 500;
        for no in nos {
            let (from, to) = (self.evids(!self.up, no)?, self.evids(self.up, no)?);
            let extra: Vec<u64> = to.iter().filter(|e| from.binary_search(e).is_err()).copied().collect();
            let missing: Vec<u64> = from.iter().filter(|e| to.binary_search(e).is_err()).copied().collect();
            changed += (extra.len() + missing.len()) as u64;
            for x in extra.chunks(1000) {
                self.place(&[], x, &[], false)?;
            }
            let mut left = &missing[..];
            while !left.is_empty() {
                if self.stopped() {
                    return Err(STOPPED.into());
                }
                let (some, rest) = left.split_at(size.min(left.len()));
                left = rest;
                let evs = if self.up { self.s().local_by_evids(some) } else { res(self.pg.by_evids(some)) }.map_err(|e| e.to_string())?;
                self.place(&evs, &[], &[], false)?;
                self.count(evs.len());
                // pieces of a few megabytes
                let bytes: usize = evs.iter().map(|e| e.1.len()).sum();
                size = if bytes > 6 << 20 { (size / 2).max(8) } else if bytes < 2 << 20 { (size * 2).min(2000) } else { size };
            }
        }
        Ok(changed)
    }
    fn count(&self, n: usize) {
        self.progress(|p| {
            p.done += n as u64;
            p.total = p.total.max(p.done);
            p.error = None;
        });
    }
    /// Repeats what happened since number `mark`, until no more than `few` new events are left at once.
    fn catch_up(&self, mut mark: u64, few: usize) -> Result<u64, String> {
        loop {
            if few > 0 && self.stopped() {
                return Err(STOPPED.into());
            }
            // deletions first: an event read after this and deleted later is in the next round
            let j = self.s().journal.lock().as_mut().map(std::mem::take).unwrap_or_default();
            let evs = if self.up { self.s().local_after(mark, 500) } else { res(self.pg.after(mark, 500)) }.map_err(|e| e.to_string())?;
            if evs.is_empty() && j.removed.is_empty() && j.tombs.is_empty() {
                return Ok(mark);
            }
            self.place(&evs, &j.removed, &j.tombs, false)?;
            self.count(evs.len());
            mark = evs.last().map_or(mark, |e| e.0);
            if few > 0 && evs.len() < few {
                return Ok(mark);
            }
        }
    }
    /// Ends a copy that isn't followed by a switch.
    fn level(&self, mark: u64) -> Result<(), String> {
        self.catch_up(mark, 200)?;
        if self.up {
            self.pg.settle(self.s().local_next().map_err(|e| e.to_string())?, self.s().local_len()).map_err(|e| e.why)?;
        }
        let next = self.pg.next();
        let up = self.up;
        self.app.writer.run_blocking(move |w| {
            if !up {
                w.set_next(next)?;
            }
            change(w, |s| s.copied_at = Some(now()))
        })
    }
}

/// Stores another relay's events in the built-in database, as if they had been imported.
fn merge(app: &App, other: &Pg, count: u64) -> Result<(), String> {
    {
        let mut p = app.database.progress.lock();
        (p.phase, p.done, p.total) = ("merging", 0, count);
    }
    let mut from = vec![];
    loop {
        let v = other.tombs(&from, 5000).map_err(|e| e.why)?;
        let Some(last) = v.last() else { break };
        from = last.0.clone();
        app.writer.run_blocking(move |w| v.iter().try_for_each(|(k, u)| w.add_tomb(k, *u)))?;
    }
    let mut mark = 0;
    loop {
        if stopped(app) {
            return Err(STOPPED.into());
        }
        let evs = other.after(mark, 500).map_err(|e| e.why)?;
        let Some(last) = evs.last() else { break };
        mark = last.0;
        let n = evs.len() as u64;
        // tag keys differ from relay to relay
        let seed = app.store.seed;
        let evs: Vec<Event> = evs.iter().filter_map(|e| Ev::parse(e.1.view().json_str()).ok()?.pack(seed)).collect();
        app.writer.run_blocking(move |w| evs.iter().try_for_each(|e| w.save(e).map(|_| ())))?;
        app.database.progress.lock().done += n;
    }
    let mut p = app.database.progress.lock();
    (p.done, p.total) = (0, 0);
    Ok(())
}
