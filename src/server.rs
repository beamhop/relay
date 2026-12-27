//! Server settings changed in the admin panel. They take the place of what the configuration file, variables and flags
//! say, without a restart; removing one brings the configured value back.
use crate::app::App;
use crate::config::{Config, S3Config};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// Keys the panel may set, all of them fields of the configuration.
#[cfg(test)]
const KEYS: [&str; 11] = ["publicUrl", "trustProxy", "proxyIpHeader", "trustedProxies", "prometheus", "metricsToken", "metricsRetentionDays", "pushSubject", "logLevel", "logFormat", "blossom"];
#[cfg(test)]
const MEDIA: [&str; 5] = ["enabled", "uploadsPerMinutePerIp", "uploadsPerMinutePerPubkey", "maxConcurrentUploads", "maxConcurrentUploadsPerIp"];

/// Where uploaded files are kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Storage {
    Disk { path: PathBuf },
    S3(S3Config),
}
impl Storage {
    pub fn configured(cfg: &Config) -> Storage {
        match &cfg.blossom.s3 {
            Some(s) => Storage::S3(s.clone()),
            None => Storage::Disk { path: cfg.blossom.path.clone().unwrap_or_else(|| cfg.data_dir.join("blobs")) },
        }
    }
    /// For the panel: everything but the secret.
    pub fn view(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            if o.remove("secretAccessKey").is_some() {
                o.insert("secretSet".into(), true.into());
            }
        }
        v
    }
}
/// The panel's choice; `old` still holds files that weren't moved yet.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageState {
    pub main: Option<Storage>,
    pub old: Option<Storage>,
    /// files are being moved from `old` to `main`
    pub moving: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Overrides(Map<String, Value>);

impl Overrides {
    pub fn load(s: &Store) -> Overrides {
        s.kv_get("server", "config").unwrap_or_default()
    }
    /// The configuration with these changes applied, checked as a whole.
    pub fn apply(&self, base: &Config) -> Result<Config, String> {
        let mut c = base.clone();
        for (k, v) in &self.0 {
            let bad = |e: serde_json::Error| format!("{k}: {e}");
            macro_rules! set { ($f:expr) => { $f = serde_json::from_value(v.clone()).map_err(bad)? }; }
            match k.as_str() {
                "publicUrl" => {
                    let u: String = serde_json::from_value(v.clone()).map_err(bad)?;
                    c.public_url = Some(crate::config::clean_url(&u)?);
                }
                "trustProxy" => set!(c.trust_proxy),
                "proxyIpHeader" => {
                    set!(c.proxy_ip_header);
                    if c.proxy_ip_header.is_empty() || !c.proxy_ip_header.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                        return Err("proxyIpHeader must be a header name".into());
                    }
                }
                "trustedProxies" => {
                    let l: Vec<String> = serde_json::from_value(v.clone()).map_err(bad)?;
                    c.trusted_proxies = l.iter().map(|s| crate::app::parse_cidr(s).ok_or_else(|| format!("\"{s}\" is not an address or range"))).collect::<Result<_, _>>()?;
                }
                "prometheus" => set!(c.prometheus),
                "metricsToken" => {
                    let t: String = serde_json::from_value(v.clone()).map_err(bad)?;
                    if t.len() < 16 && !t.is_empty() {
                        return Err("a metrics token needs at least 16 characters".into());
                    }
                    c.metrics_token = Some(t).filter(|t| !t.is_empty());
                }
                "metricsRetentionDays" => {
                    set!(c.metrics_retention_days);
                    if c.metrics_retention_days == 0 {
                        return Err("metrics must be kept for at least a day".into());
                    }
                }
                "pushSubject" => {
                    let s: String = serde_json::from_value(v.clone()).map_err(bad)?;
                    if !s.is_empty() && !s.starts_with("mailto:") && !s.starts_with("https://") {
                        return Err("the contact for push services must start with mailto: or https://".into());
                    }
                    c.push_subject = Some(s).filter(|s| !s.is_empty());
                }
                "logLevel" => {
                    set!(c.log_level);
                    if !["debug", "info", "warn", "error"].contains(&c.log_level.as_str()) {
                        return Err("logLevel must be debug, info, warn or error".into());
                    }
                }
                "logFormat" => {
                    set!(c.log_format);
                    if !["text", "json"].contains(&c.log_format.as_str()) {
                        return Err("logFormat must be text or json".into());
                    }
                }
                "blossom" => {
                    let b = v.as_object().ok_or("blossom must be an object")?;
                    for (k, v) in b {
                        let bad = |e: serde_json::Error| format!("blossom.{k}: {e}");
                        macro_rules! set { ($f:expr) => { $f = serde_json::from_value(v.clone()).map_err(bad)? }; }
                        match k.as_str() {
                            "enabled" => set!(c.blossom.enabled),
                            "uploadsPerMinutePerIp" => set!(c.blossom.uploads_per_minute_per_ip),
                            "uploadsPerMinutePerPubkey" => set!(c.blossom.uploads_per_minute_per_pubkey),
                            "maxConcurrentUploads" => {
                                set!(c.blossom.max_concurrent_uploads);
                                if c.blossom.max_concurrent_uploads == 0 {
                                    return Err("at least one upload must be possible at a time".into());
                                }
                            }
                            "maxConcurrentUploadsPerIp" => set!(c.blossom.max_concurrent_uploads_per_ip),
                            _ => return Err(format!("unknown setting blossom.{k}")),
                        }
                    }
                }
                _ => return Err(format!("unknown setting {k}")),
            }
        }
        Ok(c)
    }
    /// Merges a change; null brings a configured value back.
    fn patched(&self, patch: &Map<String, Value>) -> Overrides {
        fn merge(to: &mut Map<String, Value>, from: &Map<String, Value>) {
            for (k, v) in from {
                match v {
                    Value::Null => {
                        to.remove(k);
                    }
                    Value::Object(o) => {
                        let mut inner = to.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
                        merge(&mut inner, o);
                        if inner.is_empty() { to.remove(k); } else { to.insert(k.clone(), inner.into()); }
                    }
                    _ => {
                        to.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        let mut n = self.0.clone();
        merge(&mut n, patch);
        Overrides(n)
    }
    pub fn has(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    pub fn set(&mut self, k: &str, v: Option<Value>) {
        match v {
            Some(v) => drop(self.0.insert(k.into(), v)),
            None => drop(self.0.remove(k)),
        }
    }
    /// Adds values that aren't set here.
    pub fn beneath(&mut self, m: &Map<String, Value>) {
        *self = Overrides(m.clone()).patched(&self.0);
    }
    fn names(&self) -> Vec<String> {
        self.0.iter().flat_map(|(k, v)| match v.as_object() {
            Some(o) => o.keys().map(|x| format!("{k}.{x}")).collect(),
            None => vec![k.clone()],
        }).collect()
    }
}

pub async fn update(app: &App, patch: &Map<String, Value>) -> Result<(), String> {
    let next = Overrides::load(&app.store).patched(patch);
    let cfg = next.apply(&app.base)?;
    app.writer.run(move |w| w.kv_put("server", "config", &next)).await?;
    app.set_cfg(cfg);
    Ok(())
}

/// What the panel shows: values in use, which of them were set here, and what only the configuration decides.
pub fn view(app: &App) -> Value {
    let c = app.cfg();
    let b = &app.base;
    json!({
        "values": {
            "publicUrl": c.url(), "trustProxy": c.trust_proxy, "proxyIpHeader": c.proxy_ip_header, "trustedProxies": c.trusted_proxies, "prometheus": c.prometheus,
            "metricsRetentionDays": c.metrics_retention_days, "pushSubject": c.push_subject.clone().unwrap_or_default(), "logLevel": c.log_level, "logFormat": c.log_format,
            "blossom": {
                "enabled": c.blossom.enabled, "uploadsPerMinutePerIp": c.blossom.uploads_per_minute_per_ip, "uploadsPerMinutePerPubkey": c.blossom.uploads_per_minute_per_pubkey,
                "maxConcurrentUploads": c.blossom.max_concurrent_uploads, "maxConcurrentUploadsPerIp": c.blossom.max_concurrent_uploads_per_ip,
            },
        },
        "url": b.url(), "events": app.store.len(), "beforeRestore": b.data_dir.join("before-restore").exists(),
        "metricsTokenSet": c.metrics_token.is_some(),
        "changed": Overrides::load(&app.store).names(),
        "geoip": { "enabled": app.geo.enabled(), "uploaded": geoip_path(b).exists(), "built": app.geo.built(), "type": app.geo.kind() },
        "fixed": {
            "host": b.host, "port": b.port, "dataDir": std::path::absolute(&b.data_dir).unwrap_or(b.data_dir.clone()), "workers": b.workers, "queryThreads": b.query_threads,
            "dbMaxGib": b.db_max_gib, "shutdownTimeoutMs": b.shutdown_timeout_ms, "owners": b.owner_keys().unwrap_or_default().iter().map(|k| crate::util::hex(k)).collect::<Vec<_>>(),
        },
    })
}
/// A location database uploaded in the panel.
pub fn geoip_path(c: &Config) -> PathBuf {
    c.data_dir.join("geoip.mmdb")
}

/// Bytes free for new files in the folder's file system.
pub fn free_space(p: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    // the folder may not exist yet
    let p = p.ancestors().find(|p| p.exists())?;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid string and statvfs fills the struct we own
    (unsafe { libc::statvfs(c.as_ptr(), &mut s) } == 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overrides() {
        let base = Config::default();
        let o = |v: Value| Overrides::default().patched(v.as_object().unwrap());
        let a = o(json!({ "publicUrl": "wss://r.example/", "trustedProxies": ["10.0.0.1"], "blossom": { "enabled": false } }));
        let c = a.apply(&base).unwrap();
        assert_eq!((c.url().as_str(), c.trusted_proxies.len(), c.blossom.enabled), ("https://r.example", 1, false));
        assert_eq!(a.names(), ["blossom.enabled", "publicUrl", "trustedProxies"]);
        // null brings the configured value back
        let b = a.patched(json!({ "publicUrl": null, "blossom": { "enabled": null } }).as_object().unwrap());
        assert_eq!((b.apply(&base).unwrap().url(), b.names().len()), (base.url(), 1));
        for bad in [json!({ "port": 1 }), json!({ "publicUrl": "ftp://x" }), json!({ "logLevel": "loud" }), json!({ "metricsToken": "short" }), json!({ "trustedProxies": ["x"] }),
            json!({ "blossom": { "path": "/etc" } }), json!({ "proxyIpHeader": "a b" })] {
            assert!(o(bad.clone()).apply(&base).is_err(), "{bad}");
        }
        for k in KEYS {
            assert!(!o(json!({ k: {} })).apply(&base).is_err_and(|e| e.starts_with("unknown")), "{k}");
        }
        for k in MEDIA {
            assert!(!o(json!({ "blossom": { k: "x" } })).apply(&base).is_err_and(|e| e.starts_with("unknown")), "{k}");
        }
        let s = Storage::S3(S3Config { secret_access_key: "s3cret".into(), bucket: "b".into(), ..Default::default() }).view();
        assert!(!s.to_string().contains("s3cret") && s["secretSet"] == true && s["bucket"] == "b");
    }
}
