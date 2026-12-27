//! What the database knows about blobs. Every change happens in one transaction on the writer thread.
//!
//! `blob`  sha → record                      `btime`  time/sha (newest first)
//! `bown`  pubkey/time/sha (newest first)    `bowner` sha/pubkey → upload time
//! `buse`  pubkey → [count, bytes]           `bstat`  relay-wide totals
//! `bblock` sha → who, why, when             `bheld`  sha → status a re-upload starts in
//! `bgone` pubkey/sha → when they deleted it: their older upload tokens for it are void
//! `bused` used delete tokens → expiry       `bpurge` sha → bytes still to be deleted
//! `bstrip` original sha → stored sha, `borig` stored/original: uploads whose metadata was removed
use crate::store::{Res, Store, WTx};
use crate::util::{Key32, hex, now};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status { Approved, Pending, Blocked }
impl Status {
    pub fn parse(s: &str) -> Option<Status> {
        serde_json::from_value(s.into()).ok()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blob {
    pub size: u64,
    #[serde(rename = "type")]
    pub kind: String,
    pub created: u64,
    pub status: Status,
    /// who set the current status; None when approved or held back by the settings
    pub by: Option<String>,
    /// type of the thumbnail, if there is one
    pub thumb: Option<String>,
}
impl Blob {
    pub fn hidden(&self) -> bool {
        self.status != Status::Approved
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Block {
    pub reason: String,
    pub by: String,
    pub at: u64,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// goes up with every change, so the copy in memory never goes back
    pub seq: u64,
    pub count: u64,
    pub bytes: u64,
    pub pending: u64,
    /// `image` → (count, bytes)
    pub types: BTreeMap<String, (u64, u64)>,
}

/// Reads that work inside and outside a transaction.
pub trait Kv {
    fn get<T: DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T>;
}
impl Kv for Store {
    fn get<T: DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        self.kv_get(ns, key)
    }
}
impl Kv for WTx<'_> {
    fn get<T: DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        self.kv_get(ns, key).ok().flatten()
    }
}

const END: u64 = 999_999_999_999;
/// Times count down in keys, so a forward scan starts with the newest.
fn down(t: u64) -> String {
    format!("{:012}", END - t.min(END))
}
/// What follows `prefix/` in the keys starting with it.
fn under(s: &Store, ns: &str, prefix: &str) -> Vec<String> {
    let p = format!("{prefix}/");
    let mut v = Vec::new();
    let _ = s.kv_scan(ns, Some(&p), false, |k, _| k.strip_prefix(&p).map(|r| v.push(r.to_string())).is_some());
    v
}

pub fn blob(k: &impl Kv, sha: &str) -> Option<Blob> {
    k.get("blob", sha)
}
pub fn owned_at(k: &impl Kv, sha: &str, pk: &str) -> Option<u64> {
    k.get("bowner", &format!("{sha}/{pk}"))
}
pub fn usage(k: &impl Kv, pk: &str) -> (u64, u64) {
    k.get("buse", pk).unwrap_or_default()
}
/// The stored blob an upload became, when its metadata was removed.
pub fn stripped(k: &impl Kv, original: &str) -> Option<String> {
    k.get("bstrip", original)
}
/// Whether uploading this again costs the pubkey nothing.
pub fn owns(k: &impl Kv, sha: &str, pk: &str) -> bool {
    owned_at(k, sha, pk).is_some() || stripped(k, sha).is_some_and(|s| owned_at(k, &s, pk).is_some())
}
/// On the blocklist, blocked by a moderator, or the original of such a blob.
pub fn refused(k: &impl Kv, sha: &str) -> bool {
    let hit = |s: &str| k.get::<Block>("bblock", s).is_some() || blob(k, s).is_some_and(|b| b.status == Status::Blocked);
    hit(sha) || stripped(k, sha).is_some_and(|s| hit(&s))
}
/// False when the signer deleted this blob after signing the token.
pub fn current(k: &impl Kv, sha: &str, pk: &str, signed: u64) -> bool {
    let gone = |s: &str| k.get::<u64>("bgone", &format!("{pk}/{s}")).is_some_and(|t| signed < t);
    !gone(sha) && !stripped(k, sha).is_some_and(|s| gone(&s))
}
pub fn owners(s: &Store, sha: &str) -> Vec<String> {
    let mut v: Vec<(u64, String)> = under(s, "bowner", sha).into_iter().map(|p| (owned_at(s, sha, &p).unwrap_or(0), p)).collect();
    v.sort();
    v.into_iter().map(|o| o.1).collect()
}
/// Everything a pubkey owns, newest first.
pub fn owned(s: &Store, pk: &str) -> Vec<String> {
    under(s, "bown", pk).into_iter().map(|k| k[13..].to_string()).collect()
}

pub struct Page<'a> {
    pub since: u64,
    pub until: Option<u64>,
    /// the last blob of the previous page
    pub cursor: Option<&'a str>,
    pub limit: usize,
    /// also those that aren't approved
    pub all: bool,
}
/// A pubkey's blobs, newest upload first, with their upload times.
pub fn each_owned(s: &Store, pk: &str, p: Page, mut f: impl FnMut(&str, &Blob, u64)) {
    let prefix = format!("{pk}/");
    let mut from = prefix.clone();
    if let Some(u) = p.until {
        from = from.max(format!("{pk}/{}/", down(u)));
    }
    if let Some((c, at)) = p.cursor.and_then(|c| Some((c, owned_at(s, c, pk)?))) {
        from = from.max(format!("{pk}/{}/{c}", down(at)));
    }
    let mut n = 0;
    let _ = s.kv_scan("bown", Some(&from), false, |k, _| {
        let Some(at) = k.strip_prefix(&prefix).and_then(|r| r.get(..12)?.parse::<u64>().ok()).map(|t| END - t) else { return false };
        if at < p.since || n >= p.limit {
            return false;
        }
        let sha = &k[prefix.len() + 13..];
        if let Some(b) = blob(s, sha).filter(|b| p.all || !b.hidden()) {
            f(sha, &b, at);
            n += 1;
        }
        true
    });
}
/// Blobs newest first until `f` returns false.
pub fn each_recent(s: &Store, mut f: impl FnMut(&str) -> bool) {
    let _ = s.kv_scan("btime", None, false, |k, _| f(&k[13..]));
}

/// Blobs that aren't public, and whether they have a thumbnail.
pub fn hidden(s: &Store) -> Vec<(String, bool)> {
    s.kv_list::<Blob>("blob").into_iter().filter(|b| b.1.hidden()).map(|(sha, b)| (sha, b.thumb.is_some())).collect()
}

fn count(w: &mut WTx, f: impl FnOnce(&mut Stats)) -> Res<Stats> {
    let mut s: Stats = w.get("bstat", "all").unwrap_or_default();
    s.seq += 1;
    f(&mut s);
    w.kv_put("bstat", "all", &s)?;
    Ok(s)
}
/// Kinds of media are few; whatever else an origin claims is counted together.
fn group(kind: &str) -> String {
    let t = super::mime::top(kind);
    if matches!(t, "image" | "video" | "audio" | "text" | "font" | "model") { t } else { "application" }.to_string()
}

pub fn insert(w: &mut WTx, sha: &str, b: &Blob) -> Res<Stats> {
    w.kv_put("blob", sha, b)?;
    w.kv_put("btime", &format!("{}/{sha}", down(b.created)), &())?;
    w.kv_del("bheld", sha)?;
    count(w, |s| {
        s.count += 1;
        s.bytes += b.size;
        s.pending += (b.status == Status::Pending) as u64;
        let t = s.types.entry(group(&b.kind)).or_default();
        *t = (t.0 + 1, t.1 + b.size);
    })
}
pub fn add_owner(w: &mut WTx, sha: &str, pk: &str, size: u64, at: u64) -> Res<()> {
    w.kv_put("bowner", &format!("{sha}/{pk}"), &at)?;
    w.kv_put("bown", &format!("{pk}/{}/{sha}", down(at)), &())?;
    let (n, bytes) = usage(w, pk);
    w.kv_put("buse", pk, &(n + 1, bytes + size))
}
fn drop_owner(w: &mut WTx, sha: &str, pk: &str, size: u64) -> Res<bool> {
    let Some(at) = owned_at(w, sha, pk) else { return Ok(false) };
    w.kv_del("bowner", &format!("{sha}/{pk}"))?;
    w.kv_del("bown", &format!("{pk}/{}/{sha}", down(at)))?;
    let (n, bytes) = usage(w, pk);
    if n > 1 {
        w.kv_put("buse", pk, &(n - 1, bytes.saturating_sub(size)))?;
    } else {
        w.kv_del("buse", pk)?;
    }
    Ok(true)
}
pub fn set_status(w: &mut WTx, sha: &str, status: Status, by: &str) -> Res<Option<Stats>> {
    let Some(mut b) = blob(w, sha) else { return Ok(None) };
    let was = std::mem::replace(&mut b.status, status);
    b.by = (status != Status::Approved).then(|| by.to_string());
    w.kv_put("blob", sha, &b)?;
    count(w, |s| {
        s.pending -= (was == Status::Pending) as u64;
        s.pending += (status == Status::Pending) as u64;
    }).map(Some)
}

pub fn link(w: &mut WTx, original: &str, stored: &str) -> Res<()> {
    w.kv_put("bstrip", original, &stored)?;
    w.kv_put("borig", &format!("{stored}/{original}"), &())
}
/// Forgets which originals became this blob, unless the blob exists or a block still needs it.
fn unlink(w: &mut WTx, sha: &str) -> Res<()> {
    let mut pairs: Vec<(String, String)> = under(w.store, "borig", sha).into_iter().map(|o| (o, sha.to_string())).collect();
    pairs.extend(stripped(w, sha).map(|s| (sha.to_string(), s)));
    for (original, stored) in pairs {
        if blob(w, &stored).is_none() && w.get::<Block>("bblock", &stored).is_none() && w.get::<Block>("bblock", &original).is_none() {
            w.kv_del("bstrip", &original)?;
            w.kv_del("borig", &format!("{stored}/{original}"))?;
        }
    }
    Ok(())
}
/// The pubkey's upload tokens signed before `at` can't bring this blob back, nor what it was made from.
fn void_tokens(w: &mut WTx, sha: &str, pk: &str, at: u64) -> Res<()> {
    let mut shas = under(w.store, "borig", sha);
    shas.push(sha.to_string());
    for s in shas {
        let k = format!("{pk}/{s}");
        if w.get::<u64>("bgone", &k).is_none_or(|t| t < at) {
            w.kv_put("bgone", &k, &at)?;
        }
    }
    Ok(())
}
/// A moderator's decision outlives the blob: a blocked one can't come back, a pending one comes back pending.
fn keep_decision(w: &mut WTx, sha: &str, b: &Blob, why: &str, by: Option<&str>) -> Res<()> {
    match b.status {
        Status::Blocked => {
            let by = b.by.as_deref().or(by).unwrap_or("").to_string();
            w.kv_put("bblock", sha, &Block { reason: why.into(), by, at: now() })
        }
        Status::Pending => w.kv_put("bheld", sha, &b.by),
        Status::Approved => Ok(()),
    }
}
/// Removes the record; the bytes are listed for deletion until that has happened.
fn erase(w: &mut WTx, sha: &str, b: &Blob) -> Res<Stats> {
    w.kv_del("blob", sha)?;
    w.kv_del("btime", &format!("{}/{sha}", down(b.created)))?;
    w.kv_put("bpurge", sha, &now())?;
    unlink(w, sha)?;
    count(w, |s| {
        s.count -= 1;
        s.bytes -= b.size;
        s.pending -= (b.status == Status::Pending) as u64;
        let g = group(&b.kind);
        if let Some(t) = s.types.get_mut(&g) {
            *t = (t.0 - 1, t.1 - b.size);
            if t.0 == 0 {
                s.types.remove(&g);
            }
        }
    })
}

pub enum Release {
    NotOwner,
    TokenUsed,
    /// others still own it
    Kept,
    Erased(Stats),
}
/// One owner lets go of a blob. `token`: the delete token's key and expiry; each works once per blob.
pub fn release(w: &mut WTx, sha: &str, pk: &Key32, at: u64, token: Option<(String, u64)>) -> Res<Release> {
    let pk = hex(pk);
    let Some(b) = blob(w, sha).filter(|_| owned_at(w, sha, &pk).is_some()) else { return Ok(Release::NotOwner) };
    if let Some((k, expires)) = token {
        if w.get::<u64>("bused", &k).is_some() {
            return Ok(Release::TokenUsed);
        }
        w.kv_put("bused", &k, &expires)?;
    }
    // same-blob changes are serialized by the caller, so what's committed is current
    let others = under(w.store, "bowner", sha).iter().any(|o| *o != pk);
    drop_owner(w, sha, &pk, b.size)?;
    void_tokens(w, sha, &pk, at)?;
    if others {
        return Ok(Release::Kept);
    }
    keep_decision(w, sha, &b, "blocked by a moderator, then deleted by its owner", None)?;
    erase(w, sha, &b).map(Release::Erased)
}
/// A moderator removes a blob whoever owns it. None when there was none.
pub fn remove(w: &mut WTx, sha: &str, block: bool, by: &str, at: u64) -> Res<Option<Stats>> {
    let b = blob(w, sha);
    if block {
        w.kv_put("bblock", sha, &Block { reason: "deleted by admin".into(), by: by.into(), at: now() })?;
    } else if let Some(b) = &b {
        keep_decision(w, sha, b, "blocked by a moderator, then deleted", Some(by))?;
    }
    let Some(b) = b else { return Ok(None) };
    for pk in under(w.store, "bowner", sha) {
        void_tokens(w, sha, &pk, at)?;
        drop_owner(w, sha, &pk, b.size)?;
    }
    erase(w, sha, &b).map(Some)
}
/// Refuses a file nobody has uploaded yet. False when it was refused already.
pub fn block(w: &mut WTx, sha: &str, reason: &str, by: &str) -> Res<bool> {
    if w.get::<Block>("bblock", sha).is_some() {
        return Ok(false);
    }
    w.kv_put("bblock", sha, &Block { reason: reason.into(), by: by.into(), at: now() })?;
    Ok(true)
}
pub fn unblock(w: &mut WTx, sha: &str) -> Res<bool> {
    let had = w.kv_del("bblock", sha)?;
    if had {
        unlink(w, sha)?;
    }
    Ok(had)
}
/// Drops used tokens and deletions no valid token can refer to any more.
pub fn prune(w: &mut WTx, max_age: u64) -> Res<()> {
    let t = now();
    for (ns, limit) in [("bused", t), ("bgone", t.saturating_sub(max_age))] {
        let mut old = Vec::new();
        w.store.kv_scan(ns, None, false, |k, v| {
            if serde_json::from_slice::<u64>(v).unwrap_or(0) < limit {
                old.push(k.to_string());
            }
            old.len() < 5000
        })?;
        for k in old {
            w.kv_del(ns, &k)?;
        }
    }
    Ok(())
}
