//! Small shared helpers: hex, time, bech32 keys, address keys, rate buckets.
use std::net::{IpAddr, Ipv6Addr};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Key32 = [u8; 32];

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn hex(b: &[u8]) -> String {
    faster_hex::hex_string(b)
}
pub fn push_hex(out: &mut Vec<u8>, b: &[u8]) {
    let at = out.len();
    out.resize(at + b.len() * 2, 0);
    let _ = faster_hex::hex_encode(b, &mut out[at..]);
}
/// Decodes exactly `N` bytes of lowercase hex.
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != N * 2 || b.iter().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let mut out = [0u8; N];
    faster_hex::hex_decode(b, &mut out).ok()?;
    Some(out)
}
pub fn unhex_vec(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = vec![0u8; s.len() / 2];
    faster_hex::hex_decode(s.as_bytes(), &mut out).ok()?;
    Some(out)
}

pub fn sha256(b: &[u8]) -> Key32 {
    use sha2::Digest;
    sha2::Sha256::digest(b).into()
}

/// Accepts 64-character hex or a bech32 key with the given prefix (`npub` / `nsec`).
pub fn parse_key(s: &str, hrp: &str) -> Option<Key32> {
    let s = s.trim();
    if let Some(k) = unhex::<32>(&s.to_ascii_lowercase()) {
        return Some(k);
    }
    let (h, data) = bech32::decode(s).ok()?;
    if h.as_str() != hrp {
        return None;
    }
    data.try_into().ok()
}
pub fn parse_pubkey(s: &str) -> Option<Key32> {
    parse_key(s, "npub")
}
pub fn npub(k: &Key32) -> String {
    bech32::encode::<bech32::Bech32>(bech32::Hrp::parse_unchecked("npub"), k).unwrap_or_default()
}

pub fn random<const N: usize>() -> [u8; N] {
    rand::random()
}

/// Compares secrets without leaking how many leading bytes match.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Rate limits treat an IPv6 /64 as one client.
pub fn ip_key(ip: IpAddr) -> IpAddr {
    match canonical(ip) {
        IpAddr::V6(v) => {
            let mut s = v.segments();
            s[4..].fill(0);
            IpAddr::V6(Ipv6Addr::from(s))
        }
        v4 => v4,
    }
}
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}
/// Addresses outbound fetches must never reach.
pub fn is_private(ip: IpAddr) -> bool {
    match canonical(ip) {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() || v.is_broadcast()
                || v.is_multicast() || v.is_documentation() || o[0] == 0 || o[0] >= 240
                || (o[0] == 100 && (64..128).contains(&o[1])) || (o[0] == 198 && (o[1] & 0xfe) == 18)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            v.is_loopback() || v.is_unspecified() || v.is_multicast() || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80 || (s[0] == 0x2001 && s[1] == 0xdb8)
                || (s[0] == 0x64 && s[1] == 0xff9b) || s[0] == 0x2002 || (s[0] == 0x2001 && s[1] == 0)
        }
    }
}

/// `wss://Host/path/` and `https://host/path` name the same relay.
pub fn same_relay_url(a: &str, b: &str) -> bool {
    fn norm(u: &str) -> String {
        let u = u.trim();
        let (scheme, rest) = u.split_once("://").unwrap_or(("", u));
        let (host, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, ""),
        };
        let secure = matches!(scheme.to_ascii_lowercase().as_str(), "wss" | "https");
        let host = host.to_ascii_lowercase();
        let host = host.strip_suffix(if secure { ":443" } else { ":80" }).unwrap_or(&host);
        format!("{}|{}{}", secure, host, path.trim_end_matches('/'))
    }
    norm(a) == norm(b)
}

/// Token bucket refilled continuously; `per_min` tokens a minute, holding at most `burst`.
#[derive(Clone, Copy)]
pub struct Bucket {
    tokens: f32,
    at: u64,
}
impl Bucket {
    pub fn full(burst: f32) -> Self {
        Self { tokens: burst, at: now_ms() }
    }
    pub fn take(&mut self, per_min: f32, burst: f32, cost: f32) -> bool {
        let t = now_ms();
        let gained = t.saturating_sub(self.at) as f32 * per_min / 60_000.0;
        self.tokens = (self.tokens + gained).min(burst);
        self.at = t;
        if self.tokens < cost || self.tokens < 0.0 {
            return false;
        }
        self.tokens -= cost;
        true
    }
    pub fn idle_ms(&self) -> u64 {
        now_ms().saturating_sub(self.at)
    }
}

/// Keyed token buckets, spread over shards so connections rarely contend.
pub struct RateLimiter {
    shards: Vec<parking_lot::Mutex<hashbrown::HashMap<u128, Bucket>>>,
    seed: u64,
}
impl Default for RateLimiter {
    fn default() -> Self {
        Self { shards: (0..32).map(|_| Default::default()).collect(), seed: rand::random() }
    }
}
impl RateLimiter {
    pub fn key(&self, kind: &str, parts: &[&[u8]]) -> u128 {
        let mut h = xxhash_rust::xxh3::Xxh3::with_seed(self.seed);
        h.update(kind.as_bytes());
        for p in parts {
            h.update(&[0xff]);
            h.update(p);
        }
        h.digest128()
    }
    /// A limit of 0 means unlimited.
    pub fn take(&self, key: u128, per_min: f32, burst: f32, cost: f32) -> bool {
        if per_min <= 0.0 {
            return true;
        }
        let mut s = self.shards[(key as usize) & 31].lock();
        s.entry(key).or_insert_with(|| Bucket::full(burst)).take(per_min, burst, cost)
    }
    /// Spends tokens after the fact; the bucket can go into debt.
    pub fn charge(&self, key: u128, per_min: f32, burst: f32, cost: f32) {
        let mut s = self.shards[(key as usize) & 31].lock();
        let b = s.entry(key).or_insert_with(|| Bucket::full(burst));
        b.take(per_min, burst, 0.0);
        b.tokens -= cost;
    }
    pub fn sweep(&self) {
        for s in &self.shards {
            let mut s = s.lock();
            s.retain(|_, b| b.idle_ms() < 3_700_000 && (b.idle_ms() < 120_000 || b.tokens < 0.5));
            if s.capacity() > 64 && s.capacity() > s.len() * 4 {
                s.shrink_to_fit();
            }
        }
    }
}

pub fn ip_bytes(ip: IpAddr) -> [u8; 16] {
    match ip {
        IpAddr::V4(v) => v.to_ipv6_mapped().octets(),
        IpAddr::V6(v) => v.octets(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relay_urls() {
        assert!(same_relay_url("wss://Relay.example.com/", "https://relay.example.com"));
        assert!(same_relay_url("ws://a:80", "ws://a/"));
        assert!(!same_relay_url("ws://a", "wss://a"));
        assert!(!same_relay_url("ws://a.b", "ws://b"));
    }
    #[test]
    fn keys() {
        let k = [7u8; 32];
        assert_eq!(parse_pubkey(&npub(&k)), Some(k));
        assert_eq!(parse_pubkey(&hex(&k)), Some(k));
        assert_eq!(unhex::<2>("ABcd"), None);
    }
    #[test]
    fn private_ranges() {
        for ip in ["127.0.0.1", "10.1.1.1", "169.254.169.254", "::1", "fd00::1", "::ffff:10.0.0.1", "100.64.0.1", "0.0.0.0"] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        assert!(!is_private("1.1.1.1".parse().unwrap()));
        assert!(!is_private("2606:4700::1".parse().unwrap()));
    }
}
