//! Runtime settings: edited live in the admin panel and stored in the database.
use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! section {
    ($(#[$m:meta])* $name:ident { $($(#[$fm:meta])* $f:ident : $t:ty = $d:expr),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
        #[serde(rename_all = "camelCase", default, deny_unknown_fields)]
        pub struct $name { $($(#[$fm])* pub $f: $t),* }
        impl Default for $name { fn default() -> Self { $name { $($f: $d),* } } }
    };
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AccessMode { Public, Whitelist, Invite, AuthRequired }
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Who { Anyone, Members, Admins }
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FilterAction { Reject, Shadow, Report }

section!(Info {
    name: String = "beamhop relay".into(),
    description: String = "A beamhop nostr relay".into(),
    icon: String = String::new(),
    banner: String = String::new(),
    contact: String = String::new(),
    /// operator pubkey shown in the relay information document
    pubkey: String = String::new(),
    terms_of_service: String = String::new(),
    posting_policy: String = String::new(),
});
section!(Access {
    mode: AccessMode = AccessMode::Public,
    auth_for_read: bool = false,
    auth_for_write: bool = false,
    /// non-members may send notes, DMs, reactions and zaps that tag a member
    allow_inbound_to_members: bool = true,
});
section!(Limits {
    max_message_bytes: u32 = 131_072,
    max_event_bytes: u32 = 65_536,
    max_subscriptions: u32 = 30,
    max_filters: u32 = 10,
    max_limit: u32 = 500,
    default_limit: u32 = 100,
    max_event_tags: u32 = 2000,
    max_content_length: u32 = 65_536,
    min_pow_difficulty: u32 = 0,
    created_at_upper_sec: u64 = 900,
    /// 0: no limit
    created_at_lower_sec: u64 = 0,
    events_per_minute: u32 = 120,
    req_per_minute: u32 = 240,
    connections_per_ip: u32 = 20,
    /// 0: no limit
    max_connections: u32 = 0,
    /// filter values held by all open subscriptions together; 0: no limit
    max_total_filter_weight: u32 = 5_000_000,
});
section!(WordFilter {
    id: String = String::new(),
    pattern: String = String::new(),
    is_regex: bool = false,
    kinds: Vec<u16> = vec![],
    action: FilterAction = FilterAction::Reject,
    enabled: bool = true,
});
section!(Moderation {
    kind_allowlist: Vec<u16> = vec![],
    kind_blocklist: Vec<u16> = vec![],
    word_filters: Vec<WordFilter> = vec![],
    /// ban a pubkey after this many members reported it; 0: off
    auto_ban_report_threshold: u32 = 0,
});
section!(RetentionRule {
    id: String = String::new(),
    enabled: bool = true,
    kinds: Option<Vec<u16>> = None,
    max_age_days: Option<f64> = None,
    max_per_pubkey: Option<u32> = None,
    exempt_pubkeys: Vec<String> = vec![],
});
section!(Retention {
    rules: Vec<RetentionRule> = vec![],
    interval_minutes: u32 = 60,
    /// 0: keep forever
    audit_log_days: u32 = 0,
});
section!(Nip05 {
    enabled: bool = true,
    domain: String = String::new(),
    relays: Vec<String> = vec![],
});
section!(Groups {
    enabled: bool = true,
    creation: Who = Who::Members,
});
section!(Search { enabled: bool = true });
section!(Blossom {
    max_upload_bytes: u64 = 100 << 20,
    /// 0: unlimited
    default_quota_bytes: u64 = 1 << 30,
    allowed_mime_types: Vec<String> = ["image/*", "video/*", "audio/*", "application/pdf"].map(String::from).into(),
    /// keys are free, so a quota per person holds nobody back once everyone may upload
    upload_access: Who = Who::Admins,
    /// for all uploads together; 0: unlimited
    max_total_bytes: u64 = 100 << 30,
    /// no upload may leave less than this on the disk they're received on; 0: don't look
    min_free_bytes: u64 = 1 << 30,
    strip_exif: bool = false,
    thumbnails: bool = true,
    require_approval: bool = false,
});
section!(Settings {
    info: Info = Info::default(),
    access: Access = Access::default(),
    limits: Limits = Limits::default(),
    moderation: Moderation = Moderation::default(),
    retention: Retention = Retention::default(),
    nip05: Nip05 = Nip05::default(),
    groups: Groups = Groups::default(),
    search: Search = Search::default(),
    blossom: Blossom = Blossom::default(),
});

fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(cur) => merge(cur, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

impl Settings {
    /// Applies a partial update; the result is validated as a whole.
    pub fn patched(&self, patch: &Value) -> Result<Settings, String> {
        if !patch.is_object() {
            return Err("settings must be an object".into());
        }
        let mut v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        merge(&mut v, patch);
        let s: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
        s.validate()?;
        Ok(s)
    }
    fn validate(&self) -> Result<(), String> {
        let url = |n: &str, v: &str| {
            let host = v.strip_prefix("https://").or(v.strip_prefix("http://"));
            if v.is_empty() || (host.is_some_and(|h| !h.is_empty()) && !v.contains(char::is_whitespace) && !v.contains(['"', '<', '>'])) {
                Ok(())
            } else {
                Err(format!("{n} must be an http(s) URL"))
            }
        };
        let i = &self.info;
        url("info.icon", &i.icon)?;
        url("info.banner", &i.banner)?;
        url("info.termsOfService", &i.terms_of_service)?;
        url("info.postingPolicy", &i.posting_policy)?;
        if !i.pubkey.is_empty() && crate::util::parse_pubkey(&i.pubkey).is_none() {
            return Err("info.pubkey must be an npub or hex key".into());
        }
        let l = &self.limits;
        for (n, v) in [("maxMessageBytes", l.max_message_bytes), ("maxEventBytes", l.max_event_bytes), ("maxSubscriptions", l.max_subscriptions),
            ("maxFilters", l.max_filters), ("maxLimit", l.max_limit), ("defaultLimit", l.default_limit)] {
            if v == 0 {
                return Err(format!("limits.{n} must be at least 1"));
            }
        }
        if l.max_message_bytes > 64 << 20 {
            return Err("limits.maxMessageBytes must be at most 64 MiB".into());
        }
        if l.min_pow_difficulty > 256 {
            return Err("limits.minPowDifficulty must be at most 256".into());
        }
        if self.nip05.relays.iter().any(|r| !(r.starts_with("ws://") || r.starts_with("wss://"))) {
            return Err("nip05.relays must be ws(s):// URLs".into());
        }
        if self.retention.interval_minutes == 0 {
            return Err("retention.intervalMinutes must be at least 1".into());
        }
        if self.blossom.max_upload_bytes == 0 {
            return Err("blossom.maxUploadBytes must be at least 1".into());
        }
        for r in &self.retention.rules {
            if r.max_age_days.is_some_and(|d| d.is_nan() || d < 0.0) {
                return Err("a retention rule's maxAgeDays can't be negative".into());
            }
            if r.exempt_pubkeys.iter().any(|p| crate::util::parse_pubkey(p).is_none()) {
                return Err("a retention rule's exempt pubkeys must be npub or hex keys".into());
            }
        }
        for f in &self.moderation.word_filters {
            if f.enabled && f.pattern.is_empty() {
                return Err("a word filter needs a pattern".into());
            }
            if f.is_regex {
                crate::policy::regex(&f.pattern).map_err(|e| format!("word filter \"{}\": {e}", f.pattern))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn patches() {
        let s = Settings::default();
        let p = s.patched(&json!({"limits": {"maxLimit": 7}, "access": {"mode": "auth-required"}, "info": {"icon": "https://x/y.png"}})).unwrap();
        assert_eq!((p.limits.max_limit, p.limits.default_limit, p.access.mode), (7, 100, AccessMode::AuthRequired));
        for bad in [json!({"limits": {"maxLimit": 0}}), json!({"nope": 1}), json!({"info": {"icon": "javascript:1"}}), json!({"access": {"mode": "x"}}),
            json!({"moderation": {"wordFilters": [{"pattern": "(", "isRegex": true}]}}), json!([])] {
            assert!(s.patched(&bad).is_err(), "{bad}");
        }
    }
}
