//! LMDB event store. One thread writes (see `writer`); any thread reads from a snapshot without locks.
//!
//! Events get an increasing number (`evid`). Every index key ends in `created_at (5 bytes) | evid (6 bytes)`, so a
//! backwards scan of a key prefix yields newest events first. Index prefixes are 8-byte truncations; queries check
//! each candidate against the full filter, so a truncated collision costs a lookup, never a wrong result.
use crate::event::{Ev, Event, EventRef, K16, is_addressable, is_replaceable, k16, tag_key};
use crate::filter::Filter;
use crate::util::Key32;
use heed::types::{Bytes, U64};
use heed::{BoxedError, Database, DatabaseFlags, Env, EnvFlags, EnvOpenOptions, RoTxn, RwTxn, WithoutTls};
use std::collections::BinaryHeap;
use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

type Db = Database<Bytes, Bytes>;
type EvDb = Database<U64<heed::byteorder::NativeEndian>, Bytes>;
pub type Res<T> = Result<T, heed::Error>;
pub type RTxn<'a> = RoTxn<'a, WithoutTls>;

pub struct Store {
    pub env: Env<WithoutTls>,
    /// evid → record
    ev: EvDb,
    by_id: Db,
    /// value: kind
    by_time: Db,
    /// value: kind
    by_author: Db,
    by_author_kind: Db,
    by_kind: Db,
    /// letter | tag hash; value: kind
    by_tag: Db,
    /// hash of (kind, pubkey, d) → evid
    replace: Db,
    /// deleted ids and addresses
    tomb: Db,
    expiry: Db,
    /// search terms, see `search`
    pub terms: Db,
    /// namespace \0 key → JSON
    kv: Db,
    /// pubkey → first seen, last seen, lifetime event count
    pub seen: Db,
    pub seed: u64,
    pub path: std::path::PathBuf,
    count: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    New(u64),
    Replaced(u64),
    Duplicate,
    Stale,
    Deleted,
}

fn suffix(at: u64, evid: u64) -> [u8; 11] {
    let mut s = [0u8; 11];
    s[..5].copy_from_slice(&at.to_be_bytes()[3..]);
    s[5..].copy_from_slice(&evid.to_be_bytes()[2..]);
    s
}
fn split_suffix(key: &[u8]) -> (u64, u64) {
    let s = &key[key.len() - 11..];
    let mut a = [0u8; 8];
    a[3..].copy_from_slice(&s[..5]);
    let mut e = [0u8; 8];
    e[2..].copy_from_slice(&s[5..]);
    (u64::from_be_bytes(a), u64::from_be_bytes(e))
}
type Key = smallvec::SmallVec<[u8; 32]>;
fn cat(parts: &[&[u8]]) -> Key {
    let mut k = Key::new();
    for p in parts {
        k.extend_from_slice(p);
    }
    k
}
fn evid_bytes(evid: u64) -> [u8; 6] {
    evid.to_be_bytes()[2..].try_into().unwrap()
}
fn evid_from(b: &[u8]) -> u64 {
    let mut e = [0u8; 8];
    e[2..].copy_from_slice(&b[..6]);
    u64::from_be_bytes(e)
}

/// Identity of a replaceable or addressable event.
pub fn address_key(kind: u16, pubkey: &Key32, d: &str) -> [u8; 16] {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(&kind.to_be_bytes());
    h.update(pubkey);
    if is_addressable(kind) {
        h.update(d.as_bytes());
    }
    h.digest128().to_be_bytes()
}

impl Store {
    pub fn open(path: &Path, map_size: usize) -> Res<Store> {
        std::fs::create_dir_all(path).map_err(heed::Error::Io)?;
        let mut o = EnvOpenOptions::new().read_txn_without_tls();
        o.map_size(map_size).max_dbs(16).max_readers(512);
        // random reads dominate: read-ahead would only pull unrelated pages into memory
        let env = unsafe { o.flags(EnvFlags::NO_READ_AHEAD).open(path)? };
        env.clear_stale_readers()?;
        let mut w = env.write_txn()?;
        let mut db = |n: &str| env.create_database::<Bytes, Bytes>(&mut w, Some(n));
        let (by_id, by_time, by_author, by_author_kind) = (db("id")?, db("time")?, db("author")?, db("author_kind")?);
        let (by_kind, by_tag, replace, tomb) = (db("kind")?, db("tag")?, db("replace")?, db("tomb")?);
        let (expiry, terms, kv, seen) = (db("expiry")?, db("terms")?, db("kv")?, db("seen")?);
        let ev: EvDb = env.database_options().types().flags(DatabaseFlags::INTEGER_KEY).name("event").create(&mut w)?;
        let seed = match kv.get(&w, b"meta\0seed")? {
            Some(b) => u64::from_le_bytes(b.try_into().unwrap_or_default()),
            None => {
                let s: u64 = rand::random();
                kv.put(&mut w, b"meta\0seed", &s.to_le_bytes())?;
                kv.put(&mut w, b"meta\0version", b"1")?;
                s
            }
        };
        if kv.get(&w, b"meta\0version")? != Some(b"1") {
            return Err(heed::Error::Decoding(BoxedError::from("this database was written by an incompatible version")));
        }
        let count = ev.len(&w)?;
        w.commit()?;
        Ok(Store {
            env, ev, by_id, by_time, by_author, by_author_kind, by_kind, by_tag, replace, tomb, expiry, terms, kv, seen,
            seed, path: path.to_owned(), count: count.into(),
        })
    }

    pub fn read(&self) -> Res<RTxn<'_>> {
        self.env.read_txn()
    }
    pub fn len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
    pub fn size_bytes(&self) -> u64 {
        std::fs::metadata(self.path.join("data.mdb")).map_or(0, |m| {
            use std::os::unix::fs::MetadataExt;
            m.blocks() * 512
        })
    }

    pub fn find(&self, t: &RTxn, id: &Key32) -> Res<Option<u64>> {
        self.find_id(t, id)
    }
    fn find_id(&self, t: &RoTxn, id: &Key32) -> Res<Option<u64>> {
        for r in self.by_id.prefix_iter(t, &id[..8])? {
            let evid = evid_from(&r?.0[8..]);
            if let Some(rec) = self.ev.get(t, &evid)? {
                if EventRef(rec).id() == id {
                    return Ok(Some(evid));
                }
            }
        }
        Ok(None)
    }
    pub fn load<'t>(&self, t: &'t RTxn, evid: u64) -> Res<Option<EventRef<'t>>> {
        Ok(self.ev.get(t, &evid)?.map(EventRef))
    }
    pub fn get(&self, id: &Key32) -> Res<Option<Event>> {
        let t = self.read()?;
        Ok(match self.find(&t, id)? {
            Some(e) => self.load(&t, e)?.map(|r| r.to_owned()),
            None => None,
        })
    }
    pub fn has(&self, id: &Key32) -> Res<bool> {
        Ok(self.find(&self.read()?, id)?.is_some())
    }
    pub fn last_evid(&self, t: &RTxn) -> Res<u64> {
        Ok(self.ev.last(t)?.map_or(0, |(k, _)| k))
    }
    /// Records after `evid`, oldest first.
    pub fn after<'t>(&self, t: &'t RTxn, evid: u64) -> Res<impl Iterator<Item = Res<(u64, EventRef<'t>)>> + 't> {
        Ok(self.ev.range(t, &(evid + 1..))?.map(|r| r.map(|(k, v)| (k, EventRef(v)))))
    }
    /// Current version of a replaceable or addressable event.
    pub fn latest(&self, kind: u16, pubkey: &Key32, d: &str) -> Res<Option<Event>> {
        let t = self.read()?;
        let Some(b) = self.replace.get(&t, &address_key(kind, pubkey, d))? else { return Ok(None) };
        Ok(self.load(&t, evid_from(b))?.map(|r| r.to_owned()))
    }

    // -------------------------------------------------------------- key-value side

    pub fn kv_get<T: serde::de::DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        let t = self.read().ok()?;
        let b = self.kv.get(&t, &cat(&[ns.as_bytes(), b"\0", key.as_bytes()])).ok()??;
        serde_json::from_slice(b).ok()
    }
    /// All entries of a namespace, in key order.
    pub fn kv_list<T: serde::de::DeserializeOwned>(&self, ns: &str) -> Vec<(String, T)> {
        let mut out = Vec::new();
        let _ = self.kv_scan(ns, None, false, |k, v| {
            if let Ok(v) = serde_json::from_slice(v) {
                out.push((k.to_owned(), v));
            }
            true
        });
        out
    }
    /// Visits a namespace in key order (or backwards) starting after (before) `from`, until `f` returns false.
    pub fn kv_scan(&self, ns: &str, from: Option<&str>, back: bool, mut f: impl FnMut(&str, &[u8]) -> bool) -> Res<()> {
        let t = self.read()?;
        let lo = cat(&[ns.as_bytes(), b"\0"]);
        let hi = cat(&[ns.as_bytes(), b"\x01"]);
        let at = from.map(|k| cat(&[&lo, k.as_bytes()]));
        let n = lo.len();
        let mut visit = |k: &[u8], v: &[u8]| f(std::str::from_utf8(&k[n..]).unwrap_or(""), v);
        if back {
            let r = (Bound::Included(&lo[..]), Bound::Excluded(at.as_deref().unwrap_or(&hi)));
            for e in self.kv.rev_range(&t, &r)? {
                let (k, v) = e?;
                if !visit(k, v) {
                    break;
                }
            }
        } else {
            let r = (Bound::Excluded(at.as_deref().unwrap_or(&lo)), Bound::Excluded(&hi[..]));
            for e in self.kv.range(&t, &r)? {
                let (k, v) = e?;
                if !visit(k, v) {
                    break;
                }
            }
        }
        Ok(())
    }

    /// (first seen, last seen, lifetime events) of a pubkey.
    pub fn seen(&self, t: &RTxn, pk: &Key32) -> Option<(u64, u64, u64)> {
        self.seen.get(t, pk).ok()?.map(decode_seen)
    }
}

pub fn decode_seen(b: &[u8]) -> (u64, u64, u64) {
    let n = |i: usize| b.get(i..i + 8).map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()));
    (n(0), n(8), n(16))
}

// ------------------------------------------------------------------ writes

pub struct WTx<'a> {
    pub store: &'a Store,
    pub t: RwTxn<'a>,
    next: u64,
    delta: i64,
}

impl<'a> WTx<'a> {
    pub fn begin(store: &'a Store) -> Res<Self> {
        let t = store.env.write_txn()?;
        // numbers are never reused, even when the newest event was deleted: live delivery compares them
        let stored = store.ev.last(&t)?.map_or(0, |(k, _)| k);
        let mark = store.kv.get(&t, b"meta\0evid")?.map_or(0, evid_from);
        Ok(WTx { store, t, next: stored.max(mark) + 1, delta: 0 })
    }
    pub fn commit(mut self) -> Res<()> {
        self.store.kv.put(&mut self.t, b"meta\0evid", &evid_bytes(self.next - 1))?;
        self.t.commit()?;
        self.store.count.fetch_add(self.delta as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn save(&mut self, e: &Event) -> Res<Saved> {
        let s = self.store;
        let v = e.view();
        if s.find_id(&self.t, v.id())?.is_some() {
            return Ok(Saved::Duplicate);
        }
        let pk8 = &v.pubkey()[..8];
        for owner in [&[0u8; 8][..], pk8] {
            if s.tomb.get(&self.t, &cat(&[&v.id()[..16], owner]))?.is_some() {
                return Ok(Saved::Deleted);
            }
        }
        let kind = v.kind();
        let mut replaced = false;
        let addr = (is_replaceable(kind) || is_addressable(kind)).then(|| {
            let d = if is_addressable(kind) { v.parse().map(|p| p.d().to_owned()).unwrap_or_default() } else { String::new() };
            address_key(kind, v.pubkey(), &d)
        });
        if let Some(a) = &addr {
            if let Some(b) = s.tomb.get(&self.t, a)? {
                if v.created_at() <= evid_from(b) {
                    return Ok(Saved::Deleted);
                }
            }
            if let Some(old) = s.replace.get(&self.t, a)?.map(evid_from) {
                if let Some(rec) = s.ev.get(&self.t, &old)? {
                    let o = EventRef(rec);
                    if o.created_at() > v.created_at() || (o.created_at() == v.created_at() && o.id() < v.id()) {
                        return Ok(Saved::Stale);
                    }
                    self.remove(old)?;
                    replaced = true;
                }
            }
        }
        let evid = self.next;
        self.next += 1;
        let sfx = suffix(v.created_at(), evid);
        let k = kind.to_be_bytes();
        let t = &mut self.t;
        s.ev.put_with_flags(t, heed::PutFlags::APPEND, &evid, &e.0)?;
        s.by_id.put(t, &cat(&[&v.id()[..8], &evid_bytes(evid)]), &[])?;
        s.by_time.put(t, &sfx, &k)?;
        s.by_author.put(t, &cat(&[pk8, &sfx]), &k)?;
        s.by_author_kind.put(t, &cat(&[pk8, &k, &sfx]), &[])?;
        s.by_kind.put(t, &cat(&[&k, &sfx]), &[])?;
        for (l, h) in v.tag_keys() {
            s.by_tag.put(t, &cat(&[&[l], &h[..8], &sfx]), &k)?;
        }
        if let Some(a) = &addr {
            s.replace.put(t, a, &evid_bytes(evid))?;
        }
        if v.expiration() > 0 {
            s.expiry.put(t, &suffix(v.expiration(), evid), &[])?;
        }
        self.delta += 1;
        Ok(if replaced { Saved::Replaced(evid) } else { Saved::New(evid) })
    }

    pub fn find(&self, id: &Key32) -> Res<Option<u64>> {
        self.store.find_id(&self.t, id)
    }
    pub fn load(&self, evid: u64) -> Res<Option<Event>> {
        Ok(self.store.ev.get(&self.t, &evid)?.map(|r| EventRef(r).to_owned()))
    }

    /// Visits up to `max` records after `evid`, oldest first.
    pub fn each_after(&self, evid: u64, max: usize, mut f: impl FnMut(u64, EventRef)) -> Res<()> {
        for r in self.store.ev.range(&self.t, &(evid + 1..))?.take(max) {
            let (k, v) = r?;
            f(k, EventRef(v));
        }
        Ok(())
    }

    /// Deletes one event and its index entries.
    pub fn remove(&mut self, evid: u64) -> Res<bool> {
        let s = self.store;
        let Some(e) = self.load(evid)? else { return Ok(false) };
        let v = e.view();
        let sfx = suffix(v.created_at(), evid);
        let k = v.kind().to_be_bytes();
        let pk8 = &v.pubkey()[..8];
        let t = &mut self.t;
        s.ev.delete(t, &evid)?;
        s.by_id.delete(t, &cat(&[&v.id()[..8], &evid_bytes(evid)]))?;
        s.by_time.delete(t, &sfx)?;
        s.by_author.delete(t, &cat(&[pk8, &sfx]))?;
        s.by_author_kind.delete(t, &cat(&[pk8, &k, &sfx]))?;
        s.by_kind.delete(t, &cat(&[&k, &sfx]))?;
        for (l, h) in v.tag_keys() {
            s.by_tag.delete(t, &cat(&[&[l], &h[..8], &sfx]))?;
        }
        if is_replaceable(v.kind()) || is_addressable(v.kind()) {
            let d = v.parse().map(|p| p.d().to_owned()).unwrap_or_default();
            let a = address_key(v.kind(), v.pubkey(), &d);
            if s.replace.get(t, &a)?.map(evid_from) == Some(evid) {
                s.replace.delete(t, &a)?;
            }
        }
        if v.expiration() > 0 {
            s.expiry.delete(t, &suffix(v.expiration(), evid))?;
        }
        self.delta -= 1;
        Ok(true)
    }

    /// Nobody can publish this id again (`by`: only refuse it from that author, for ids not seen yet).
    pub fn tombstone(&mut self, id: &Key32, by: Option<&Key32>) -> Res<()> {
        let owner = by.map_or([0u8; 8], |p| p[..8].try_into().unwrap());
        self.store.tomb.put(&mut self.t, &cat(&[&id[..16], &owner]), &[])
    }
    pub fn untombstone(&mut self, id: &Key32) -> Res<bool> {
        self.store.tomb.delete(&mut self.t, &cat(&[&id[..16], &[0u8; 8]]))
    }

    pub fn delete_id(&mut self, id: &Key32, tombstone: bool) -> Res<bool> {
        if tombstone {
            self.tombstone(id, None)?;
        }
        match self.find(id)? {
            Some(e) => self.remove(e),
            None => Ok(false),
        }
    }

    /// NIP-09, plus gift wraps addressed to the deleter (NIP-59).
    pub fn apply_deletion(&mut self, ev: &Ev) -> Res<u32> {
        let mut n = 0;
        for t in ev.tags.iter() {
            match t.name() {
                "e" => {
                    let Some(id) = crate::util::unhex::<32>(t.value()) else { continue };
                    match self.find(&id)? {
                        Some(evid) => {
                            let Some(target) = self.load(evid)? else { continue };
                            let v = target.view();
                            let own = v.pubkey() == &ev.pubkey;
                            let wrap = v.kind() == 1059 && v.has_tag(b'p', &k16(&ev.pubkey));
                            if (own && v.kind() != 5) || wrap {
                                n += self.remove(evid)? as u32;
                                self.tombstone(&id, if own { Some(&ev.pubkey) } else { None })?;
                            }
                        }
                        None => self.tombstone(&id, Some(&ev.pubkey))?,
                    }
                }
                "a" => {
                    let mut p = t.value().splitn(3, ':');
                    let (Some(Ok(kind)), Some(pk), d) = (p.next().map(str::parse::<u16>), p.next(), p.next().unwrap_or("")) else { continue };
                    if crate::util::unhex::<32>(pk) != Some(ev.pubkey) || !(is_replaceable(kind) || is_addressable(kind)) {
                        continue;
                    }
                    let a = address_key(kind, &ev.pubkey, d);
                    if let Some(evid) = self.store.replace.get(&self.t, &a)?.map(evid_from) {
                        if self.load(evid)?.is_some_and(|e| e.view().created_at() <= ev.created_at) {
                            n += self.remove(evid)? as u32;
                        }
                    }
                    let until = self.store.tomb.get(&self.t, &a)?.map_or(0, evid_from).max(ev.created_at);
                    self.store.tomb.put(&mut self.t, &a, &evid_bytes(until))?;
                }
                _ => {}
            }
        }
        Ok(n)
    }

    pub fn purge_expired(&mut self, now: u64, max: usize) -> Res<usize> {
        let mut due = Vec::new();
        for r in self.store.expiry.iter(&self.t)? {
            let (at, evid) = split_suffix(r?.0);
            if at > now || due.len() >= max {
                break;
            }
            due.push((at, evid));
        }
        for (at, evid) in &due {
            if !self.remove(*evid)? {
                self.store.expiry.delete(&mut self.t, &suffix(*at, *evid))?;
            }
        }
        Ok(due.len())
    }

    pub fn kv_put<T: serde::Serialize>(&mut self, ns: &str, key: &str, v: &T) -> Res<()> {
        let b = serde_json::to_vec(v).map_err(|e| heed::Error::Encoding(e.into()))?;
        self.store.kv.put(&mut self.t, &cat(&[ns.as_bytes(), b"\0", key.as_bytes()]), &b)
    }
    pub fn kv_get<T: serde::de::DeserializeOwned>(&self, ns: &str, key: &str) -> Res<Option<T>> {
        let b = self.store.kv.get(&self.t, &cat(&[ns.as_bytes(), b"\0", key.as_bytes()]))?;
        Ok(b.and_then(|b| serde_json::from_slice(b).ok()))
    }
    pub fn kv_del(&mut self, ns: &str, key: &str) -> Res<bool> {
        self.store.kv.delete(&mut self.t, &cat(&[ns.as_bytes(), b"\0", key.as_bytes()]))
    }
    pub fn touch(&mut self, pk: &Key32, last: u64, events: u64) -> Res<()> {
        let (first, l, n) = self.store.seen.get(&self.t, pk)?.map_or((last, last, 0), decode_seen);
        let mut b = [0u8; 24];
        b[..8].copy_from_slice(&first.to_le_bytes());
        b[8..16].copy_from_slice(&l.max(last).to_le_bytes());
        b[16..].copy_from_slice(&(n + events).to_le_bytes());
        self.store.seen.put(&mut self.t, pk, &b)
    }
    pub fn forget(&mut self, pk: &Key32) -> Res<bool> {
        self.store.seen.delete(&mut self.t, pk)
    }
}

// ------------------------------------------------------------------ queries

/// One filter's progress through a query that may run in several slices.
pub struct Cursor {
    pub filter: Filter,
    pub left: u32,
    until: u64,
    done: bool,
}
impl Cursor {
    pub fn new(filter: Filter, default_limit: u32, max_limit: u32) -> Self {
        let left = filter.limit.unwrap_or(default_limit).min(max_limit);
        Cursor { until: filter.until.min(crate::event::MAX_TIME), done: left == 0 || filter.is_empty(), filter, left }
    }
}

/// Limits of one slice.
pub struct Budget {
    pub until: Instant,
    /// only events stored up to this number
    pub max_evid: u64,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Slice {
    Done,
    More,
}

enum Source<'t> {
    Ranges { iters: Vec<Range<'t>>, heap: BinaryHeap<(u64, u64, u32)> },
    /// sorted by time, oldest first (popped from the end)
    List(Vec<(u64, u64)>),
}
struct Range<'t> {
    it: heed::RoRevRange<'t, Bytes, Bytes>,
}

struct Scan<'t> {
    src: Source<'t>,
    /// the index value holds the kind
    kind_in_value: bool,
    kinds: Option<Box<[u16]>>,
}

impl<'t> Scan<'t> {
    fn head(&self) -> Option<u64> {
        match &self.src {
            Source::Ranges { heap, .. } => heap.peek().map(|h| h.0),
            Source::List(v) => v.last().map(|h| h.0),
        }
    }
    fn advance(it: &mut Range<'t>, kinds: Option<&[u16]>, max_evid: u64, skipped: &mut Option<u32>) -> Res<Option<(u64, u64)>> {
        loop {
            let Some(r) = it.it.next() else { return Ok(None) };
            let (k, v) = r?;
            let s = split_suffix(k);
            if s.1 > max_evid {
                continue;
            }
            if let Some(ks) = kinds {
                if v.len() == 2 && ks.binary_search(&u16::from_be_bytes([v[0], v[1]])).is_err() {
                    let Some(n) = skipped else { continue };
                    *n += 1;
                    if *n < 4096 {
                        continue;
                    }
                    // give the caller a chance to check its time budget; the full filter check drops this one
                    *n = 0;
                }
            }
            return Ok(Some(s));
        }
    }
    fn pop(&mut self, max_evid: u64, skipped: &mut Option<u32>) -> Res<Option<(u64, u64)>> {
        match &mut self.src {
            Source::List(v) => Ok(v.pop()),
            Source::Ranges { iters, heap } => {
                let Some(mut top) = heap.peek_mut() else { return Ok(None) };
                let (at, evid, i) = *top;
                let kinds = if self.kind_in_value { self.kinds.as_deref() } else { None };
                match Self::advance(&mut iters[i as usize], kinds, max_evid, skipped)? {
                    Some((a, e)) => *top = (a, e, i),
                    None => {
                        std::collections::binary_heap::PeekMut::pop(top);
                    }
                }
                Ok(Some((at, evid)))
            }
        }
    }
}

impl Store {
    fn scan<'t>(&self, t: &'t RTxn, f: &Filter, until: u64, max_evid: u64) -> Res<Scan<'t>> {
        let since = f.since.min(crate::event::MAX_TIME + 1);
        if let Some(ids) = &f.ids {
            let mut v = Vec::with_capacity(ids.len());
            for id in ids.iter() {
                for r in self.by_id.prefix_iter(t, &id[..8])? {
                    let evid = evid_from(&r?.0[8..]);
                    if evid > max_evid {
                        continue;
                    }
                    if let Some(rec) = self.load(t, evid)? {
                        if rec.created_at() <= until {
                            v.push((rec.created_at(), evid));
                        }
                    }
                }
            }
            v.sort_unstable();
            return Ok(Scan { src: Source::List(v), kind_in_value: false, kinds: None });
        }
        let kinds = f.kinds.as_deref();
        // the rarest-looking tag filter, unless a short author + kind list narrows better than a broad tag
        let tag = f.tags.iter().min_by_key(|t| (matches!(t.0, b'p' | b't' | b'd' | b'k' | b'l' | b'L') as u8, t.1.len()));
        let author_first = match (&f.authors, kinds, tag) {
            (Some(a), Some(k), Some(tg)) => a.len() * k.len() <= 16 && matches!(tg.0, b'p' | b't' | b'd' | b'k' | b'l' | b'L'),
            _ => false,
        };
        let mut prefixes: Vec<Key> = Vec::new();
        let (db, kind_in_value) = if let (Some(tg), false) = (tag, author_first) {
            prefixes.extend(tg.1.iter().map(|v| cat(&[&[tg.0], &v[..8]])));
            (&self.by_tag, true)
        } else if let Some(a) = &f.authors {
            match kinds {
                Some(k) if a.len() * k.len() <= 20_000 => {
                    for p in a.iter() {
                        prefixes.extend(k.iter().map(|k| cat(&[&p[..8], &k.to_be_bytes()])));
                    }
                    (&self.by_author_kind, false)
                }
                _ => {
                    prefixes.extend(a.iter().map(|p| cat(&[&p[..8]])));
                    (&self.by_author, true)
                }
            }
        } else if let Some(k) = kinds {
            prefixes.extend(k.iter().map(|k| cat(&[&k.to_be_bytes()])));
            (&self.by_kind, false)
        } else {
            prefixes.push(Key::new());
            (&self.by_time, true)
        };
        let lo = suffix(since, 0);
        let hi = suffix(until, (1 << 48) - 1);
        let mut iters = Vec::new();
        let mut heap = BinaryHeap::new();
        let mut skipped = None;
        for p in &prefixes {
            let (a, b) = (cat(&[p, &lo]), cat(&[p, &hi]));
            let mut r = Range { it: db.rev_range(t, &(Bound::Included(&a[..]), Bound::Included(&b[..])))? };
            let ks = if kind_in_value { kinds } else { None };
            if let Some((at, e)) = Scan::advance(&mut r, ks, max_evid, &mut skipped)? {
                heap.push((at, e, iters.len() as u32));
                iters.push(r);
            }
        }
        Ok(Scan { src: Source::Ranges { iters, heap }, kind_in_value, kinds: if kind_in_value { f.kinds.clone() } else { None } })
    }

    /// Runs a query for one slice, newest first across all filters, each event once. `emit` returns whether the
    /// event was delivered (hidden ones don't count towards a filter's limit).
    pub fn slice(&self, t: &RTxn, cur: &mut [Cursor], b: &Budget, mut emit: impl FnMut(u64, EventRef) -> Emit) -> Res<Slice> {
        let mut scans = Vec::with_capacity(cur.len());
        for (i, c) in cur.iter().enumerate() {
            if !c.done {
                scans.push((i, self.scan(t, &c.filter, c.until, b.max_evid)?));
            }
        }
        // events of one second: (id, evid, index of the cursor that matched)
        let mut group: Vec<(Key32, u64, usize)> = Vec::new();
        let mut steps = 0u32;
        let mut skipped = Some(0);
        loop {
            let Some(at) = scans.iter().filter_map(|(_, s)| s.head()).max() else { break };
            group.clear();
            for (i, s) in &mut scans {
                let mut last = u64::MAX;
                while s.head() == Some(at) {
                    let Some((_, evid)) = s.pop(b.max_evid, &mut skipped)? else { break };
                    steps += 1;
                    // several values of one filter can match the same event
                    if evid == last {
                        continue;
                    }
                    last = evid;
                    if let Some(rec) = self.load(t, evid)? {
                        if cur[*i].filter.matches(rec) {
                            group.push((*rec.id(), evid, *i));
                        }
                    }
                }
            }
            if group.len() > 1 {
                group.sort_unstable();
                group.dedup();
            }
            let mut stop = false;
            let mut g = 0;
            while g < group.len() {
                let evid = group[g].1;
                let end = g + group[g..].iter().take_while(|x| x.1 == evid).count();
                if group[g..end].iter().any(|x| cur[x.2].left > 0) {
                    if let Some(rec) = self.load(t, evid)? {
                        match emit(evid, rec) {
                            Emit::Sent => {
                                for x in &group[g..end] {
                                    cur[x.2].left = cur[x.2].left.saturating_sub(1);
                                }
                            }
                            Emit::SentAndPause => {
                                for x in &group[g..end] {
                                    cur[x.2].left = cur[x.2].left.saturating_sub(1);
                                }
                                stop = true;
                            }
                            Emit::Hidden => {}
                        }
                    }
                }
                g = end;
            }
            for (i, _) in &scans {
                let c = &mut cur[*i];
                if at == 0 || c.left == 0 {
                    c.done = true;
                } else {
                    c.until = c.until.min(at - 1);
                }
            }
            scans.retain(|(i, _)| !cur[*i].done);
            if stop || (steps >= 64 && Instant::now() >= b.until) {
                return Ok(if scans.is_empty() { Slice::Done } else { Slice::More });
            }
            if steps >= 64 {
                steps = 0;
            }
        }
        for c in cur.iter_mut() {
            c.done = true;
        }
        Ok(Slice::Done)
    }

    /// Runs a query to completion on the calling thread.
    pub fn query(&self, filters: Vec<Filter>, max: u32, mut f: impl FnMut(EventRef)) -> Res<()> {
        let t = self.read()?;
        let mut cur: Vec<Cursor> = filters.into_iter().map(|f| Cursor::new(f, max, max)).collect();
        let b = Budget { until: Instant::now() + std::time::Duration::from_secs(3600), max_evid: u64::MAX };
        while self.slice(&t, &mut cur, &b, |_, r| {
            f(r);
            Emit::Sent
        })? == Slice::More
        {}
        Ok(())
    }
    pub fn query_events(&self, filters: Vec<Filter>, max: u32) -> Res<Vec<Event>> {
        let mut v = Vec::new();
        self.query(filters, max, |r| v.push(r.to_owned()))?;
        Ok(v)
    }

    /// Counts matches without a limit. With `check`, every match is loaded and passed to it. Gives up at `deadline`.
    pub fn count(&self, filters: &[Filter], check: Option<&dyn Fn(EventRef) -> bool>, deadline: Instant) -> Res<Option<u64>> {
        let t = self.read()?;
        let mut n = 0u64;
        let mut seen = (filters.len() > 1).then(std::collections::HashSet::new);
        for f in filters.iter().filter(|f| !f.is_empty()) {
            // an index alone answers a filter whose every condition is part of its key or value
            let narrow = f.ids.is_none() && f.tags.len() + f.authors.is_some() as usize <= 1;
            if narrow && f.tags.is_empty() && f.authors.is_none() && f.kinds.is_none() && f.since == 0 && f.until >= crate::event::MAX_TIME
                && check.is_none() && filters.len() == 1
            {
                return Ok(Some(self.ev.len(&t)?));
            }
            let mut s = self.scan(&t, f, f.until.min(crate::event::MAX_TIME), u64::MAX)?;
            let (mut last, mut steps) = (u64::MAX, 0u32);
            while let Some((_, evid)) = s.pop(u64::MAX, &mut None)? {
                steps += 1;
                if steps & 1023 == 0 && Instant::now() > deadline {
                    return Ok(None);
                }
                if evid == last {
                    continue;
                }
                last = evid;
                if !narrow || check.is_some() {
                    let Some(r) = self.load(&t, evid)? else { continue };
                    if !f.matches(r) || check.is_some_and(|c| !c(r)) {
                        continue;
                    }
                }
                if seen.as_mut().is_none_or(|s| s.insert(evid)) {
                    n += 1;
                }
            }
        }
        Ok(Some(n))
    }

    /// Per-kind counts of one author's stored events, most frequent first.
    pub fn author_kinds(&self, pk: &Key32) -> Res<Vec<(u16, u64)>> {
        let t = self.read()?;
        let mut m = std::collections::BTreeMap::new();
        for r in self.by_author.prefix_iter(&t, &pk[..8])? {
            let (_, v) = r?;
            *m.entry(u16::from_be_bytes([v[0], v[1]])).or_insert(0u64) += 1;
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        Ok(v)
    }
    pub fn tag_key(&self, v: &str) -> K16 {
        tag_key(v, self.seed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Emit {
    Sent,
    SentAndPause,
    Hidden,
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::event::{Tags, tests::key};
    use std::time::Duration;

    pub fn tmp() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("beamhop-test-{}", crate::util::hex(&crate::util::random::<8>())))
    }
    fn ev(s: &Store, k: u8, kind: u16, at: u64, tags: &[&[&str]], c: &str) -> (Ev, Event) {
        let mut t = Tags::default();
        for x in tags {
            t.push(*x);
        }
        let e = Ev::sign(&key(k), kind, at, t, c.into());
        let p = e.pack(s.seed).unwrap();
        (e, p)
    }
    fn save(s: &Store, e: &Event) -> Saved {
        let mut w = WTx::begin(s).unwrap();
        let r = w.save(e).unwrap();
        w.commit().unwrap();
        r
    }
    fn q(s: &Store, f: &str) -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(f).unwrap();
        let fs = v.as_array().unwrap().iter().map(|f| Filter::parse(f, s.seed).unwrap()).collect();
        let mut out = vec![];
        s.query(fs, 1000, |r| out.push(r.parse().unwrap().content)).unwrap();
        out
    }
    fn n(s: &Store, f: &str) -> u64 {
        let v: serde_json::Value = serde_json::from_str(f).unwrap();
        let fs: Vec<_> = v.as_array().unwrap().iter().map(|f| Filter::parse(f, s.seed).unwrap()).collect();
        s.count(&fs, None, Instant::now() + Duration::from_secs(9)).unwrap().unwrap()
    }

    #[test]
    fn queries() {
        let dir = tmp();
        let s = Store::open(&dir, 1 << 30).unwrap();
        for i in 0..50u64 {
            let (_, e) = ev(&s, (i % 3) as u8 + 1, if i % 2 == 0 { 1 } else { 7 }, 1000 + i, &[&["t", if i % 5 == 0 { "five" } else { "x" }], &["t", "all"]], &i.to_string());
            assert!(matches!(save(&s, &e), Saved::New(_)));
            assert_eq!(save(&s, &e), Saved::Duplicate);
        }
        assert_eq!(s.len(), 50);
        assert_eq!(q(&s, r#"[{"limit":3}]"#), ["49", "48", "47"]);
        assert_eq!(q(&s, r##"[{"#t":["five","all"],"kinds":[7],"limit":3}]"##), ["49", "47", "45"]);
        assert_eq!(q(&s, r##"[{"#t":["five"],"until":1020}]"##), ["20", "15", "10", "5", "0"]);
        // merged newest first, each event once, every filter with its own limit
        assert_eq!(q(&s, r##"[{"kinds":[1],"limit":2},{"limit":3}]"##), ["49", "48", "47", "46"]);
        let pk = crate::util::hex(&key(1).x_only_public_key().0.serialize());
        assert_eq!(q(&s, &format!(r#"[{{"authors":["{pk}"],"kinds":[1,7],"since":1040}}]"#)), ["48", "45", "42"]);
        assert_eq!(n(&s, r##"[{"#t":["five","all"]}]"##), 50);
        assert_eq!(n(&s, r##"[{"#t":["five"],"kinds":[1]}]"##), 5);
        assert_eq!(n(&s, r#"[{"kinds":[1]},{"kinds":[7],"since":1048}]"#), 26);
        assert_eq!(n(&s, &format!(r#"[{{"authors":["{pk}"]}}]"#)), 17);
        // slices resume where they stopped
        let t = s.read().unwrap();
        let mut c = vec![Cursor::new(Filter::all(), 1000, 1000)];
        let (mut got, mut rounds) = (0, 0);
        loop {
            rounds += 1;
            let b = Budget { until: Instant::now(), max_evid: 40 };
            if s.slice(&t, &mut c, &b, |_, _| { got += 1; if got % 7 == 0 { Emit::SentAndPause } else { Emit::Sent } }).unwrap() == Slice::Done {
                break;
            }
        }
        assert!(got == 40 && rounds > 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replace_and_delete() {
        let dir = tmp();
        let s = Store::open(&dir, 1 << 30).unwrap();
        let (_, a) = ev(&s, 1, 0, 100, &[], "old");
        let (_, b) = ev(&s, 1, 0, 200, &[], "new");
        assert!(matches!(save(&s, &a), Saved::New(_)));
        assert!(matches!(save(&s, &b), Saved::Replaced(_)));
        assert_eq!(save(&s, &a), Saved::Stale);
        assert_eq!(q(&s, r#"[{"kinds":[0]}]"#), ["new"]);
        // same second: lowest id wins
        let (x, xp) = ev(&s, 2, 30000, 100, &[&["d", "k"]], "x");
        let (y, yp) = ev(&s, 2, 30000, 100, &[&["d", "k"]], "y");
        save(&s, &xp);
        save(&s, &yp);
        assert_eq!(q(&s, r##"[{"#d":["k"]}]"##), [if x.id < y.id { "x" } else { "y" }]);
        // NIP-09: own events only, and never again
        let (note, np) = ev(&s, 3, 1, 50, &[], "note");
        save(&s, &np);
        let del = |k: u8, tag: [&str; 2], at: u64| {
            let mut w = WTx::begin(&s).unwrap();
            let mut t = Tags::default();
            t.push(tag);
            let r = w.apply_deletion(&Ev::sign(&key(k), 5, at, t, String::new())).unwrap();
            w.commit().unwrap();
            r
        };
        let id = crate::util::hex(&note.id);
        assert_eq!(del(4, ["e", &id], 60), 0);
        assert_eq!(del(3, ["e", &id], 60), 1);
        assert_eq!(save(&s, &np), Saved::Deleted);
        let addr = format!("30000:{}:k", crate::util::hex(&x.pubkey));
        assert_eq!(del(2, ["a", &addr], 150), 1);
        assert_eq!(save(&s, &xp), Saved::Deleted);
        let (_, z) = ev(&s, 2, 30000, 151, &[&["d", "k"]], "z");
        assert!(matches!(save(&s, &z), Saved::New(_)));
        let (_, e) = ev(&s, 5, 1, 10, &[&["expiration", "500"]], "e");
        save(&s, &e);
        let mut w = WTx::begin(&s).unwrap();
        assert_eq!((w.purge_expired(499, 10).unwrap(), w.purge_expired(500, 10).unwrap()), (0, 1));
        w.commit().unwrap();
        assert_eq!(s.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
