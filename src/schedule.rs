//! A backup every day to an S3 bucket, always encrypted. The newest few are kept; only ones made here are ever deleted.
use crate::app::App;
use crate::blossom::s3::{Parts, S3};
use crate::config::S3Config;
use crate::util::{hex, now, random};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const DAY: u64 = 86400;
/// After a failure.
const AGAIN: u64 = 3600;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Plan {
    pub enabled: bool,
    /// of the day, UTC
    pub minute: u32,
    pub keep: u32,
    pub s3: S3Config,
    pub passphrase: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Made {
    pub key: String,
    pub size: u64,
    pub at: u64,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Runs {
    /// newest first
    pub items: Vec<Made>,
    /// when the last try began
    pub tried: u64,
    pub error: Option<String>,
}
#[derive(Clone, Default, Serialize)]
pub struct Progress {
    pub running: bool,
    pub done: u64,
    pub total: u64,
}
pub type State = Mutex<Progress>;

fn plan(app: &App) -> Plan {
    app.store.kv_get("server", "backups").unwrap_or_default()
}
fn runs(app: &App) -> Runs {
    app.store.kv_get("server", "backup-runs").unwrap_or_default()
}
/// The latest time of day `minute` that isn't after `t`.
fn slot(t: u64, minute: u32) -> u64 {
    let m = minute as u64 * 60;
    (t + DAY - m) / DAY * DAY + m - DAY
}
fn due(p: &Plan, r: &Runs, t: u64) -> bool {
    p.enabled && (r.tried < slot(t, p.minute) || (r.error.is_some() && t >= r.tried + AGAIN))
}

pub fn view(app: &App) -> Value {
    let (p, r) = (plan(app), runs(app));
    let mut s3 = serde_json::to_value(&p.s3).unwrap_or_default();
    if let Some(o) = s3.as_object_mut() {
        o.remove("secretAccessKey");
        o.remove("publicUrl");
        o.insert("secretSet".into(), (!p.s3.secret_access_key.is_empty()).into());
    }
    json!({
        "enabled": p.enabled, "minute": p.minute, "keep": if p.keep == 0 { 7 } else { p.keep }, "s3": s3, "passphraseSet": !p.passphrase.is_empty(), "items": r.items, "error": r.error,
        "triedAt": Some(r.tried).filter(|t| *t > 0), "nextAt": p.enabled.then(|| if r.error.is_some() { (r.tried + AGAIN).min(slot(now(), p.minute) + DAY) } else { slot(now(), p.minute) + DAY }),
        "progress": &*app.admin.scheduled.lock(),
    })
}

/// Saves a plan after trying the bucket. Secrets left empty stay as they are.
pub async fn set(app: &App, v: &Value) -> Result<(), String> {
    let old = plan(app);
    let mut p = old.clone();
    let num = |k: &str, was: u32, max: u64| match &v[k] {
        Value::Null => Ok(was),
        n => n.as_u64().filter(|n| *n <= max).map(|n| n as u32).ok_or(format!("{k} must be a number up to {max}")),
    };
    p.enabled = v["enabled"].as_bool().unwrap_or(old.enabled);
    p.minute = num("minute", old.minute, 1439)?;
    p.keep = num("keep", if old.keep == 0 { 7 } else { old.keep }, 365)?.max(1);
    if !v["s3"].is_null() {
        let mut s: S3Config = serde_json::from_value(v["s3"].clone()).map_err(|e| format!("s3: {e}"))?;
        s.public_url = None;
        p.s3 = crate::blossom::place::complete_s3(app, s, Some(&old.s3))?;
    }
    if let Some(s) = v["passphrase"].as_str().filter(|s| !s.is_empty()) {
        if s.chars().count() < 8 {
            return Err("the passphrase needs at least 8 characters".into());
        }
        p.passphrase = s.into();
    }
    if p.enabled {
        if p.passphrase.is_empty() {
            return Err("choose a passphrase; the backups contain the relay's keys".into());
        }
        p.s3.check()?;
        S3::new(&p.s3)?.check().await?;
    }
    let mut r = runs(app);
    if p.enabled && (!old.enabled || old.minute != p.minute) {
        // the first one comes at the chosen time, not at once
        r.tried = r.tried.max(now());
    }
    r.error = None;
    app.writer.run(move |w| {
        w.kv_put("server", "backups", &p)?;
        w.kv_put("server", "backup-runs", &r)
    }).await
}

/// Makes one now, in the background.
pub fn begin(app: &Arc<App>) -> Result<(), String> {
    let p = plan(app);
    if p.passphrase.is_empty() || p.s3.bucket.is_empty() {
        return Err("set up the bucket first".into());
    }
    {
        let mut s = app.admin.scheduled.lock();
        if s.running {
            return Err("a backup is already being made".into());
        }
        *s = Progress { running: true, done: 0, total: app.store.local_bytes() };
    }
    let app = app.clone();
    tokio::spawn(async move {
        let mut before = runs(&app);
        let t = now();
        let r = one(&app, &p, t).await;
        let failed = r.is_err();
        match r {
            Ok(m) => {
                crate::log::info("backup", &format!("stored {} ({:.1} MB)", m.key, m.size as f64 / 1e6));
                before.items.insert(0, m);
                before.error = None;
                prune(&p, &mut before).await;
            }
            Err(e) => {
                // told once, not every hour
                if before.error.is_none() {
                    app.alert("critical", "The daily backup failed", &e);
                } else {
                    crate::log::error("backup", &e);
                }
                before.error = Some(e);
            }
        }
        before.tried = t;
        if let Err(e) = app.writer.run(move |w| w.kv_put("server", "backup-runs", &before)).await {
            crate::log::error("backup", &e);
        }
        app.admin.scheduled.lock().running = false;
        if failed {
            crate::log::info("backup", "trying again in an hour");
        }
    });
    Ok(())
}
async fn one(app: &Arc<App>, p: &Plan, t: u64) -> Result<Made, String> {
    let s3 = Arc::new(S3::new(&p.s3)?);
    let host: String = app.cfg().url().split("://").nth(1).unwrap_or("").chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '-' }).collect();
    let key = format!("beamhop-backups/{host}-{}-{}.beamhop", crate::blossom::s3::timestamp(t), hex(&random::<4>()));
    let (a, k, pass, rt) = (app.clone(), key.clone(), p.passphrase.clone(), tokio::runtime::Handle::current());
    let size = tokio::task::spawn_blocking(move || {
        // as S3 takes 10,000 parts at most
        let part = ((a.store.local_bytes().max(a.store.size_bytes()) / 4 * 5 + (4 << 30)) / 9500).max(8 << 20) as usize;
        let mut to = Parts::new(s3, k, part, rt);
        let r = crate::backup::write(&a, &mut to, Some(&pass), |n| a.admin.scheduled.lock().done = n).map(drop);
        match r {
            Ok(()) => to.finish(),
            Err(e) => {
                to.abort();
                Err(e)
            }
        }
    }).await.map_err(|e| e.to_string())??;
    Ok(Made { key, size, at: t })
}
async fn prune(p: &Plan, r: &mut Runs) {
    let Ok(s3) = S3::new(&p.s3) else { return };
    while r.items.len() > p.keep.max(1) as usize {
        let old = r.items.last().unwrap();
        if let Err(e) = s3.delete_key(&old.key).await {
            // tried again after the next one
            crate::log::warn("backup", &format!("an old backup could not be deleted: {e}"));
            return;
        }
        r.items.pop();
    }
}
/// One of those listed: its content, size and file name.
pub async fn fetch(app: &App, at: u64) -> Result<(crate::http::Body, u64, String), String> {
    let m = runs(app).items.into_iter().find(|m| m.at == at).ok_or("no such backup")?;
    let b = S3::new(&plan(app).s3)?.get_key(&m.key).await?.ok_or("this backup is no longer in the bucket")?;
    Ok((b, m.size, m.key.rsplit('/').next().unwrap_or("").into()))
}

pub fn start(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if due(&plan(&app), &runs(&app), now()) {
                let _ = begin(&app);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn times() {
        let t = 1_798_761_600; // midnight
        assert_eq!((slot(t, 0), slot(t - 1, 0), slot(t + 3600, 60), slot(t + 3599, 60)), (t, t - DAY, t + 3600, t + 3600 - DAY));
        let p = Plan { enabled: true, minute: 60, ..Default::default() };
        let r = |tried, bad: bool| Runs { tried, error: bad.then(String::new), ..Default::default() };
        // once a day, also after being switched off at that time
        assert!(due(&p, &r(t, false), t + 3600) && !due(&p, &r(t + 3600, false), t + 3700) && due(&p, &r(t - 9 * DAY, false), t));
        // sooner after a failure
        assert!(!due(&p, &r(t + 3600, true), t + 3700) && due(&p, &r(t + 3600, true), t + 7200));
        assert!(!due(&Plan::default(), &r(0, false), t));
    }
}
