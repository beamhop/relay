//! Live updates for the panel (Server-Sent Events).
use super::*;
use crate::app::Notice;
use bytes::Bytes;
use std::time::Duration;

struct Slot(Arc<App>, Key32);
impl Drop for Slot {
    fn drop(&mut self) {
        let mut m = self.0.admin.streams.lock();
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

pub fn open(app: &Arc<App>, mut me: Me, r: &Req) -> R<Resp> {
    me.need("dashboard.view")?;
    let events = r.param("events").as_deref() == Some("1");
    if events {
        me.need("content.view")?;
    }
    let kinds: Vec<u16> = r.param("kinds").unwrap_or_default().split(',').filter_map(|k| k.parse().ok()).collect();
    {
        let mut m = app.admin.streams.lock();
        let n = m.entry(me.pk).or_insert(0);
        if *n >= 8 {
            return Err(E(429, "too many open panels; close one".into(), Some("rate_limited")));
        }
        *n += 1;
    }
    let slot = Slot(app.clone(), me.pk);
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
    let mut notices = app.notices.subscribe();
    let app = app.clone();
    tokio::spawn(async move {
        let _slot = slot;
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut budget = 50;
        let mut eyes = me.eyes();
        let frame = |name: &str, v: &Value| Bytes::from(format!("event: {name}\ndata: {v}\n\n"));
        loop {
            tokio::select! {
                // the panel was closed
                _ = tx.closed() => return,
                _ = tick.tick() => {
                    // signed out, demoted or shutting down
                    if !auth::still_valid(&app, &me, "dashboard.view") || app.stopping.load(Relaxed) {
                        return;
                    }
                    budget = 100;
                    // a role may have changed since
                    if let Some(role) = app.users.role(&me.pk) {
                        me.role = role;
                        eyes = me.eyes();
                    }
                    if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) = tx.try_send(frame("snapshot", &api::snapshot(&app))) { return }
                }
                n = notices.recv() => {
                    let msg = match n {
                        Ok(Notice::Event { ev: Some(e), reason, ip, .. }) if events && budget > 0 && (kinds.is_empty() || kinds.contains(&e.view().kind())) && eyes.see(&app, e.view()) => {
                            budget -= 1;
                            let mut v = json!({ "event": api::raw(e.view()), "status": if reason.is_some() { "rejected" } else { "accepted" }, "reason": reason });
                            if let Some(ip) = ip {
                                v["ip"] = ip.to_string().into();
                                v["country"] = app.geo.lookup(ip).map(|g| g.code).into();
                            }
                            frame("event", &v)
                        }
                        Ok(Notice::Alert { level, title, message }) => frame("alert", &json!({ "level": level, "title": title, "message": message })),
                        Ok(Notice::Report(id)) if me.can("reports.view") => match reports::one(&app, &eyes, &id) {
                            Some(v) => frame("report", &v),
                            None => continue,
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        _ => continue,
                    };
                    // a panel that lags misses live entries, never blocks
                    let _ = tx.try_send(msg);
                }
            }
        }
    });
    let mut resp = Resp::new(api::channel_body(rx));
    resp.headers_mut().insert("content-type", "text/event-stream".parse().unwrap());
    Ok(with(resp, &[("cache-control", "no-store"), ("x-accel-buffering", "no")]))
}
