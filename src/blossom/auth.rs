//! BUD-11: kind 24242 authorization events.
use super::E;
use crate::event::Ev;
use crate::util::{Key32, now};
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::{Engine, alphabet};

/// `created_at` must be in the past; this absorbs client clocks running fast.
pub const SKEW: u64 = 30;
/// No token may be valid for longer: from now, and from its own `created_at`.
pub const MAX_LIFETIME: u64 = 24 * 3600;

pub struct Auth {
    pub pubkey: Key32,
    pub id: Key32,
    pub created_at: u64,
    pub expiration: u64,
    /// lowercase `x` tags
    pub hashes: Vec<String>,
}

const B64: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true));

/// None without a Nostr authorization header. `sha`: the hash the request is about, which the token must name if it
/// names any (`need_x`: it must name it).
pub fn check(header: Option<&str>, verb: &str, domains: &[String], sha: Option<&str>, need_x: bool) -> Result<Option<Auth>, E> {
    let Some((scheme, token)) = header.and_then(|h| h.trim().split_once(char::is_whitespace)) else { return Ok(None) };
    if !scheme.eq_ignore_ascii_case("nostr") {
        return Ok(None);
    }
    let no = |m: &str| Err(E::new(401, m));
    let Ok(raw) = B64.decode(token.trim().replace('-', "+").replace('_', "/")) else { return no("invalid authorization token encoding") };
    let Some(ev) = std::str::from_utf8(&raw).ok().and_then(|s| Ev::parse(s).ok()) else { return no("invalid authorization event") };
    if ev.kind != 24242 {
        return no("invalid auth kind");
    }
    if ev.compute_id() != ev.id || !ev.verify_sig() {
        return no("invalid auth signature");
    }
    let t = now();
    if ev.created_at > t + SKEW {
        return no("auth created_at is in the future");
    }
    let digits = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some(exp) = ev.tags.find("expiration").filter(digits).map(|s| s.parse().unwrap_or(u64::MAX)) else { return no("auth missing expiration") };
    if exp <= t {
        return no("auth expired");
    }
    if exp > t + MAX_LIFETIME || exp > ev.created_at + MAX_LIFETIME + SKEW {
        return no("auth expiration too far in the future (max 86400s)");
    }
    if !ev.tags.values("t").any(|v| v == verb) {
        return Err(E::new(401, format!("auth t tag must be '{verb}'")));
    }
    if ev.tags.has("server") && !ev.tags.values("server").any(|s| domains.contains(&host(s))) {
        return no("auth not valid for this server");
    }
    let hashes: Vec<String> = ev.tags.values("x").filter(|x| !x.is_empty()).map(str::to_ascii_lowercase).collect();
    // an upload token without one would let anyone holding it store anything in the signer's name
    if hashes.is_empty() && (verb == "upload" || need_x) {
        return no("auth missing x tag");
    }
    if sha.is_some_and(|s| !hashes.is_empty() && !hashes.iter().any(|h| h == s)) {
        return no("auth x tag does not match blob");
    }
    Ok(Some(Auth { pubkey: ev.pubkey, id: ev.id, created_at: ev.created_at, expiration: exp, hashes }))
}

/// Clients put a host, `host:port` or a whole URL in the `server` tag.
fn host(s: &str) -> String {
    let s = s.to_ascii_lowercase();
    match s.parse::<hyper::Uri>() {
        Ok(u) if u.scheme().is_some() => crate::fetch::host_header(&u),
        _ => s.trim_end_matches('/').to_string(),
    }
}
/// What `server` tags may say to mean this server.
pub fn domains(public_url: &str) -> Vec<String> {
    let Ok(u) = public_url.to_ascii_lowercase().parse::<hyper::Uri>() else { return vec![] };
    let mut v = vec![u.host().unwrap_or("").to_string(), crate::fetch::host_header(&u)];
    v.dedup();
    v
}
