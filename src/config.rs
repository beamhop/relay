//! Boot-time configuration: defaults, then `beamhop.config.json`, then `BEAMHOP_*` variables, then flags.
use crate::util::{Key32, parse_pubkey};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// address users reach, e.g. https://relay.example.com
    pub public_url: Option<String>,
    pub data_dir: PathBuf,
    /// largest size the database can grow to, in GiB (address space only, not memory or disk)
    pub db_max_gib: usize,
    /// threads for network and event checks; 0: one per core
    pub workers: usize,
    /// threads running stored queries; 0: one per core
    pub query_threads: usize,
    pub trust_proxy: bool,
    pub proxy_ip_header: String,
    pub trusted_proxies: Vec<ipnet::IpNet>,
    pub relay_secret_key: Option<String>,
    pub owners: Vec<String>,
    pub admin: bool,
    pub metrics_token: Option<String>,
    pub prometheus: bool,
    pub metrics_retention_days: u32,
    pub geoip_db: Option<PathBuf>,
    pub blossom: BlossomConfig,
    pub plugins_dir: Option<PathBuf>,
    /// contact in web push requests (mailto: or https:)
    pub push_subject: Option<String>,
    pub shutdown_timeout_ms: u64,
    pub log_level: String,
    pub log_format: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct BlossomConfig {
    pub enabled: bool,
    /// default: `blobs` in the data directory
    pub path: Option<PathBuf>,
    pub s3: Option<S3Config>,
    pub uploads_per_minute_per_ip: u32,
    pub uploads_per_minute_per_pubkey: u32,
    pub max_concurrent_uploads: usize,
    pub max_concurrent_uploads_per_ip: usize,
    /// an upload or mirror source that sends nothing for this long is cut off
    pub upload_stall_ms: u64,
    /// time for a whole BUD-04 mirror transfer
    pub mirror_timeout_ms: u64,
    pub mirror_ports: Vec<u16>,
    /// lets mirroring reach this machine and private networks, on any port
    pub mirror_allow_private: bool,
}
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct S3Config {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// public base URL to redirect downloads to
    pub public_url: Option<String>,
}
impl S3Config {
    pub fn check(&self) -> Result<(), String> {
        if [&self.endpoint, &self.bucket, &self.access_key_id, &self.secret_access_key].iter().any(|v| v.trim().is_empty()) {
            return Err("S3 storage needs an endpoint, bucket, access key id and secret access key".into());
        }
        if self.bucket.contains(['/', '?', '#', ' ']) {
            return Err("the bucket is just a name, without slashes".into());
        }
        if self.public_url.as_ref().is_some_and(|u| !u.is_empty() && !u.starts_with("https://") && !u.starts_with("http://")) {
            return Err("the public address must start with https://".into());
        }
        Ok(())
    }
}
impl Default for BlossomConfig {
    fn default() -> Self {
        BlossomConfig { enabled: true, path: None, s3: None, uploads_per_minute_per_ip: 60, uploads_per_minute_per_pubkey: 60,
            max_concurrent_uploads: 32, max_concurrent_uploads_per_ip: 4, upload_stall_ms: 15_000, mirror_timeout_ms: 30_000,
            mirror_ports: vec![80, 443], mirror_allow_private: false }
    }
}
impl Default for Config {
    fn default() -> Self {
        Config {
            host: "0.0.0.0".into(), port: 3334, public_url: None, data_dir: "data".into(), db_max_gib: 1024, workers: 0, query_threads: 0,
            trust_proxy: false, proxy_ip_header: "x-forwarded-for".into(),
            trusted_proxies: ["127.0.0.0/8", "::1/128", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "fc00::/7"]
                .iter().map(|s| s.parse().unwrap()).collect(),
            relay_secret_key: None, owners: vec![], admin: true, metrics_token: None, prometheus: true, metrics_retention_days: 30,
            geoip_db: None, blossom: Default::default(), plugins_dir: None, push_subject: None, shutdown_timeout_ms: 10_000,
            log_level: "info".into(), log_format: "text".into(),
        }
    }
}

/// `BEAMHOP_PORT=80` style overrides: (variable, JSON path, is a list)
const ENV: &[(&str, &str, bool)] = &[
    ("HOST", "host", false), ("PORT", "port", false), ("PUBLIC_URL", "publicUrl", false), ("DATA_DIR", "dataDir", false),
    ("DB_MAX_GIB", "dbMaxGib", false), ("WORKERS", "workers", false), ("QUERY_THREADS", "queryThreads", false),
    ("TRUST_PROXY", "trustProxy", false), ("PROXY_IP_HEADER", "proxyIpHeader", false), ("TRUSTED_PROXIES", "trustedProxies", true),
    ("RELAY_SECRET_KEY", "relaySecretKey", false), ("OWNERS", "owners", true), ("ADMIN_ENABLED", "admin", false),
    ("METRICS_TOKEN", "metricsToken", false), ("PROMETHEUS", "prometheus", false), ("METRICS_RETENTION_DAYS", "metricsRetentionDays", false),
    ("GEOIP_DB", "geoipDb", false), ("PLUGINS_DIR", "pluginsDir", false), ("PUSH_SUBJECT", "pushSubject", false),
    ("SHUTDOWN_TIMEOUT_MS", "shutdownTimeoutMs", false), ("LOG_LEVEL", "logLevel", false), ("LOG_FORMAT", "logFormat", false),
    ("BLOSSOM_ENABLED", "blossom.enabled", false), ("BLOSSOM_PATH", "blossom.path", false),
    ("S3_ENDPOINT", "blossom.s3.endpoint", false), ("S3_REGION", "blossom.s3.region", false), ("S3_BUCKET", "blossom.s3.bucket", false),
    ("S3_ACCESS_KEY_ID", "blossom.s3.accessKeyId", false), ("S3_SECRET_ACCESS_KEY", "blossom.s3.secretAccessKey", false),
    ("S3_PUBLIC_URL", "blossom.s3.publicUrl", false),
];
const TEXT: &[&str] = &["RELAY_SECRET_KEY", "METRICS_TOKEN", "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY", "S3_BUCKET", "HOST", "DATA_DIR", "PUBLIC_URL"];

fn set(v: &mut serde_json::Value, path: &str, val: serde_json::Value) {
    let mut at = v;
    for p in path.split('.') {
        if !at.is_object() {
            *at = serde_json::json!({});
        }
        at = at.as_object_mut().unwrap().entry(p).or_insert(serde_json::Value::Null);
    }
    *at = val;
}

/// `wss://host/` → `https://host`
pub fn clean_url(u: &str) -> Result<String, String> {
    let u = u.trim().trim_end_matches('/').replace("wss://", "https://").replace("ws://", "http://");
    let host = u.strip_prefix("https://").or(u.strip_prefix("http://")).unwrap_or("");
    if host.is_empty() || host.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '?' | '#' | '@')) {
        return Err("publicUrl must be an address starting with http:// or https://".into());
    }
    Ok(u)
}

impl Config {
    /// `flags`: JSON paths set on the command line.
    pub fn load(file: Option<&Path>, env: impl Iterator<Item = (String, String)>, flags: Vec<(String, String)>) -> Result<Config, String> {
        let default = PathBuf::from("beamhop.config.json");
        let vars: Vec<(String, String)> = env.collect();
        let var = |n: &str| vars.iter().find(|v| v.0 == n).map(|v| v.1.clone());
        let named = file.map(Path::to_owned).or_else(|| var("BEAMHOP_CONFIG").map(PathBuf::from));
        let path = named.clone().or_else(|| default.exists().then_some(default));
        let mut v = match &path {
            Some(p) => {
                let s = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
                serde_json::from_str(&s).map_err(|e| format!("{}: {e}", p.display()))?
            }
            None => serde_json::json!({}),
        };
        if let Some(p) = var("PORT") {
            set(&mut v, "port", p.parse::<u16>().map_err(|_| "PORT must be a port number")?.into());
        }
        let typed = |name: &str, s: &str, list: bool| -> serde_json::Value {
            if list {
                return s.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>().into();
            }
            if TEXT.contains(&name) {
                return s.into();
            }
            match s {
                "true" | "yes" | "on" => true.into(),
                "false" | "no" | "off" => false.into(),
                _ => s.parse::<u64>().map_or_else(|_| s.into(), Into::into),
            }
        };
        for (name, path, list) in ENV {
            if let Some(s) = var(&format!("BEAMHOP_{name}")).filter(|s| !s.is_empty()) {
                set(&mut v, path, typed(name, &s, *list));
            }
        }
        for (path, s) in &flags {
            let e = ENV.iter().find(|e| e.1 == path);
            set(&mut v, path, typed(e.map_or("", |e| e.0), s, e.is_some_and(|e| e.2)));
        }
        for (k, _) in &vars {
            if let Some(n) = k.strip_prefix("BEAMHOP_") {
                if !matches!(n, "CONFIG" | "PASSPHRASE") && !ENV.iter().any(|e| e.0 == n) {
                    crate::log::warn("config", &format!("unknown variable {k} ignored"));
                }
            }
        }
        let mut c: Config = serde_json::from_value(v).map_err(|e| format!("configuration: {e}"))?;
        // relative paths belong to the config file's folder
        if let Some(dir) = path.as_deref().and_then(Path::parent).filter(|d| !d.as_os_str().is_empty()) {
            let fix = |p: &mut PathBuf| {
                if p.is_relative() {
                    *p = dir.join(&*p);
                }
            };
            fix(&mut c.data_dir);
            [&mut c.blossom.path, &mut c.geoip_db, &mut c.plugins_dir].into_iter().flatten().for_each(fix);
        }
        c.owner_keys()?;
        if let Some(u) = &mut c.public_url {
            *u = clean_url(u)?;
        }
        if let Some(s3) = &c.blossom.s3 {
            s3.check()?;
        }
        Ok(c)
    }
    pub fn owner_keys(&self) -> Result<Vec<Key32>, String> {
        self.owners.iter().map(|o| parse_pubkey(o).ok_or_else(|| format!("owner \"{o}\" is not an npub or hex public key"))).collect()
    }
    pub fn url(&self) -> String {
        self.public_url.clone().unwrap_or_else(|| format!("http://localhost:{}", self.port))
    }
    pub fn ws_url(&self) -> String {
        self.url().replacen("http", "ws", 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sources() {
        let env = [("BEAMHOP_PORT", "81"), ("BEAMHOP_OWNERS", ""), ("BEAMHOP_METRICS_TOKEN", "123"), ("BEAMHOP_TRUST_PROXY", "true"), ("BEAMHOP_PUBLIC_URL", "wss://r.example/")];
        let c = Config::load(None, env.iter().map(|(a, b)| (a.to_string(), b.to_string())), vec![("port".into(), "82".into())]).unwrap();
        assert_eq!((c.port, c.metrics_token.as_deref(), c.trust_proxy, c.url().as_str()), (82, Some("123"), true, "https://r.example"));
        assert_eq!(c.ws_url(), "wss://r.example");
        assert!(Config::load(None, [("BEAMHOP_OWNERS".to_string(), "bob".to_string())].into_iter(), vec![]).is_err());
    }
}
