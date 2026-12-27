//! Background upkeep: metrics, expiry, retention, idle connections.
use crate::app::App;
use crate::event::{Event, k16};
use crate::filter::Filter;
use crate::hub::Out;
use crate::util::{Key32, now, parse_pubkey};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

pub fn start(app: &Arc<App>) {
    let a = app.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(2));
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n = 0u64;
        loop {
            t.tick().await;
            n += 1;
            a.metrics.tick();
            crate::database::tick(&a, n);
            if n.is_multiple_of(5) {
                drop(flush_seen(&a));
            }
            if n.is_multiple_of(15) {
                keepalive(&a);
                purge_expired(&a);
            }
            if n.is_multiple_of(30) {
                minute(&a);
            }
        }
    });
    let a = app.clone();
    tokio::spawn(async move {
        loop {
            let m = a.settings().retention.interval_minutes as u64;
            tokio::time::sleep(Duration::from_secs(m * 60)).await;
            retention(&a).await;
        }
    });
}

/// Pings quiet clients and drops the ones that went away.
fn keepalive(app: &App) {
    let t = now();
    for c in app.hub.all() {
        let quiet = t.saturating_sub(c.last_rx.load(Relaxed));
        let stalled = c.stalled.load(Relaxed);
        if quiet > 150 || (stalled > 0 && t.saturating_sub(stalled) > 30) {
            // a stalled socket can't take a close frame: end its task
            c.gone.store(true, Relaxed);
            c.kill();
        } else if quiet > 50 {
            c.push(Out::Ping);
        }
    }
}

/// Resolves once the counts are stored; the write itself doesn't depend on being awaited.
pub fn flush_seen(app: &App) -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let m = app.users.take_touched();
    if !m.is_empty() {
        app.writer.submit(move |w| m.iter().try_for_each(|(pk, (at, n))| w.touch(pk, *at, *n as u64)), move |_| {
            let _ = tx.send(());
        });
    }
    rx
}
fn purge_expired(app: &App) {
    if app.store.remote().is_some_and(|p| p.trouble().is_some()) {
        return;
    }
    app.writer.submit(|w| w.purge_expired(now(), 5000).map(|_| ()), |_| {});
}

fn minute(app: &App) {
    app.rate.sweep();
    let m = app.metrics.minute(app.hub.conns.read().len());
    let flush = app.metrics.flush();
    let keep = app.cfg().metrics_retention_days as u64 * 86400;
    let audit = app.settings().retention.audit_log_days as u64 * 86400;
    app.writer.submit(
        move |w| {
            w.kv_put("mmin", &format!("{:012}", now() / 60 * 60), &m)?;
            flush(w)?;
            crate::groups::Groups::sweep(w)?;
            for (ns, keep) in [("mmin", keep), ("mhour", keep), ("audit", audit)] {
                if keep == 0 {
                    continue;
                }
                // audit entries are keyed by microseconds
                let limit = if ns == "audit" { format!("{:016}", (now() - keep) * 1_000_000) } else { format!("{:012}", now() - keep) };
                let mut old = Vec::new();
                w.store.kv_scan(ns, None, false, |k, _| {
                    let gone = k < limit.as_str() && old.len() < 1000;
                    if gone {
                        old.push(k.to_string());
                    }
                    gone
                })?;
                for k in old {
                    w.kv_del(ns, &k)?;
                }
            }
            Ok(())
        },
        |_| {},
    );
}

/// Applies the retention rules now. Returns how many events they removed.
pub async fn retention(app: &Arc<App>) -> usize {
    let rules = app.settings().retention.rules.clone();
    let mut total = 0;
    for r in rules.iter().filter(|r| r.enabled) {
        let mut exempt: Vec<Key32> = r.exempt_pubkeys.iter().filter_map(|p| parse_pubkey(p)).collect();
        // group state is signed by the relay and must outlive any rule
        exempt.push(app.pubkey);
        let base = Filter { kinds: r.kinds.clone().filter(|k| !k.is_empty()).map(|mut k| { k.sort_unstable(); k.into() }), ..Filter::all() };
        if let Some(days) = r.max_age_days.filter(|d| *d > 0.0) {
            let f = Filter { until: now().saturating_sub((days * 86400.0) as u64), ..base.clone() };
            let ex = exempt.clone();
            total += app.purge(vec![f], false, move |e| !ex.contains(e.pubkey())).await;
        }
        if let Some(max) = r.max_per_pubkey.filter(|m| *m > 0) {
            // only authors with more lifetime events than the cap can be over it
            let store = app.store.clone();
            let ex = exempt.clone();
            let over = app.pool.call(move || {
                let mut v = Vec::new();
                if let Ok(t) = store.read() {
                    if let Ok(it) = store.seen.iter(&t.t) {
                        for (k, b) in it.flatten() {
                            if crate::store::decode_seen(b).2 > max as u64 {
                                v.extend(<Key32>::try_from(k).ok().filter(|k| !ex.contains(k)));
                            }
                        }
                    }
                }
                v
            });
            for pk in over.await.unwrap_or_default() {
                let (store, f) = (app.store.clone(), Filter { authors: Some([k16(&pk)].into()), ..base.clone() });
                let oldest = app.pool.call(move || {
                    let mut n = 0;
                    let mut last: Option<(u64, Event)> = None;
                    let _ = store.query(vec![f], max, |e| {
                        n += 1;
                        if n == max {
                            last = Some((e.created_at(), e.to_owned()));
                        }
                    });
                    last.map(|l| l.0)
                });
                if let Some(Some(at)) = oldest.await {
                    if at > 0 {
                        let f = Filter { authors: Some([k16(&pk)].into()), until: at - 1, ..base.clone() };
                        total += app.purge(vec![f], false, |_| true).await;
                    }
                }
            }
        }
    }
    if total > 0 {
        crate::log::info("retention", &format!("deleted {total} events"));
    }
    total
}
