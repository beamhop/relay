//! The event store. One thread writes (see `writer`); any thread reads from a snapshot without locks.
//!
//! LMDB holds everything unless an owner moved the events to a Postgres database (see `pg`). Then `Snap` and `WTx` take
//! events from there, under the same numbers, and the rest stays in LMDB.
//!
//! Events get an increasing number (`evid`). Every index key ends in `created_at (5 bytes) | evid (6 bytes)`, so a
//! backwards scan of a key prefix yields newest events first. Index prefixes are 8-byte truncations; queries check
//! each candidate against the full filter, so a truncated collision costs a lookup, never a wrong result.
use crate::event::{Ev, Event, EventRef, K16, is_addressable, is_replaceable, k16, tag_key};
use crate::filter::Filter;
use crate::pg::{Block, Buried, Pg, Tomb, Tx, event_address, res};
use crate::util::Key32;
use arc_swap::ArcSwapOption;
use heed::types::{Bytes, DecodeIgnore, U64};
use heed::{BoxedError, Database, Env, EnvFlags, EnvOpenOptions, IntegerComparator, RoTxn, RwTxn, WithoutTls};
use std::collections::BinaryHeap;
use std::ops::Bound;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

type Db = Database<Bytes, Bytes>;
type EvDb = Database<U64<heed::byteorder::NativeEndian>, Bytes, IntegerComparator>;
pub type Res<T> = Result<T, heed::Error>;
pub type RTxn<'a> = RoTxn<'a, WithoutTls>;

/// A view of the data. Where the events are doesn't change during its life.
pub struct Snap<'a> {
    pub t: RTxn<'a>,
    pg: Option<Arc<Pg>>,
}
/// Deletions while events are being copied elsewhere, to be repeated there.
#[derive(Default)]
pub struct Journal {
    pub removed: Vec<u64>,
    pub tombs: Vec<Buried>,
}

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
    /// holds the events instead of this one
    remote: ArcSwapOption<Pg>,
    pub journal: parking_lot::Mutex<Option<Journal>>,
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

fn tomb_key(id: &Key32, owner: &[u8; 8]) -> [u8; 24] {
    let mut k = [0; 24];
    k[..16].copy_from_slice(&id[..16]);
    k[16..].copy_from_slice(owner);
    k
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
        let ev: EvDb = env.database_options().types().key_comparator::<IntegerComparator>().name("event").create(&mut w)?;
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
            seed, path: path.to_owned(), count: count.into(), remote: Default::default(), journal: Default::default(),
        })
    }

    pub fn read(&self) -> Res<Snap<'_>> {
        Ok(Snap { t: self.env.read_txn()?, pg: self.remote() })
    }
    pub fn remote(&self) -> Option<Arc<Pg>> {
        self.remote.load_full()
    }
    /// Only between two write transactions.
    pub fn set_remote(&self, pg: Option<Arc<Pg>>) {
        self.remote.store(pg);
    }
    pub fn len(&self) -> u64 {
        self.remote().map_or_else(|| self.local_len(), |p| p.len())
    }
    /// Events in the built-in database, whichever is in use.
    pub fn local_len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
    pub fn size_bytes(&self) -> u64 {
        self.remote().map_or_else(|| self.local_bytes(), |p| p.size_bytes())
    }
    pub fn local_bytes(&self) -> u64 {
        std::fs::metadata(self.path.join("data.mdb")).map_or(0, |m| {
            use std::os::unix::fs::MetadataExt;
            m.blocks() * 512
        })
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
    fn local<'t>(&self, t: &'t RoTxn, evid: u64) -> Res<Option<EventRef<'t>>> {
        Ok(self.ev.get(t, &evid)?.map(EventRef))
    }
    /// Passes on those of the events that exist, in the order asked for.
    pub fn each(&self, t: &Snap, evids: &[u64], mut f: impl FnMut(u64, EventRef)) -> Res<()> {
        if let Some(pg) = &t.pg {
            let m: hashbrown::HashMap<u64, Event> = res(pg.by_evids(evids))?.into_iter().collect();
            evids.iter().filter_map(|e| m.get(e).map(|x| (*e, x.view()))).for_each(|(e, x)| f(e, x));
            return Ok(());
        }
        for e in evids {
            if let Some(r) = self.local(&t.t, *e)? {
                f(*e, r);
            }
        }
        Ok(())
    }
    pub fn get(&self, id: &Key32) -> Res<Option<Event>> {
        let t = self.read()?;
        if let Some(pg) = &t.pg {
            return Ok(res(pg.by_ids(&[*id]))?.pop().map(|e| e.1));
        }
        Ok(match self.find_id(&t.t, id)? {
            Some(e) => self.local(&t.t, e)?.map(|r| r.to_owned()),
            None => None,
        })
    }
    /// Whether an event is known to be stored. Never waits: a remote database may answer no to old ones, which are then
    /// found when they're written.
    pub fn has(&self, id: &Key32) -> Res<bool> {
        match self.remote() {
            Some(pg) => Ok(pg.stored_lately(id)),
            None => Ok({
                let t = self.env.read_txn()?;
                self.find_id(&t, id)?.is_some()
            }),
        }
    }
    pub fn last_evid(&self, t: &Snap) -> Res<u64> {
        match &t.pg {
            Some(pg) => res(pg.ready()).map(|_| pg.next() - 1),
            None => Ok(self.ev.last(&t.t)?.map_or(0, |(k, _)| k)),
        }
    }
    /// Current version of a replaceable or addressable event.
    pub fn latest(&self, kind: u16, pubkey: &Key32, d: &str) -> Res<Option<Event>> {
        let t = self.read()?;
        let a = address_key(kind, pubkey, d);
        if let Some(pg) = &t.pg {
            return Ok(res(pg.by_address(&a))?.map(|e| e.1));
        }
        let Some(b) = self.replace.get(&t.t, &a)? else { return Ok(None) };
        Ok(self.local(&t.t, evid_from(b))?.map(|r| r.to_owned()))
    }

    // -------------------------------------------------------------- key-value side

    pub fn kv_get<T: serde::de::DeserializeOwned>(&self, ns: &str, key: &str) -> Option<T> {
        let t = self.env.read_txn().ok()?;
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
        let t = self.env.read_txn()?;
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
    pub fn seen(&self, t: &Snap, pk: &Key32) -> Option<(u64, u64, u64)> {
        self.seen.get(&t.t, pk).ok()?.map(decode_seen)
    }

    fn link(&self, t: &mut RwTxn, evid: u64, e: &Event, addr: Option<[u8; 16]>, newest: bool) -> Res<()> {
        let v = e.view();
        let sfx = suffix(v.created_at(), evid);
        let k = v.kind().to_be_bytes();
        let pk8 = &v.pubkey()[..8];
        self.ev.put_with_flags(t, if newest { heed::PutFlags::APPEND } else { heed::PutFlags::empty() }, &evid, &e.0)?;
        self.by_id.put(t, &cat(&[&v.id()[..8], &evid_bytes(evid)]), &[])?;
        self.by_time.put(t, &sfx, &k)?;
        self.by_author.put(t, &cat(&[pk8, &sfx]), &k)?;
        self.by_author_kind.put(t, &cat(&[pk8, &k, &sfx]), &[])?;
        self.by_kind.put(t, &cat(&[&k, &sfx]), &[])?;
        for (l, h) in v.tag_keys() {
            self.by_tag.put(t, &cat(&[&[l], &h[..8], &sfx]), &k)?;
        }
        if let Some(a) = &addr {
            if newest || self.replace.get(t, a)?.is_none_or(|b| evid_from(b) < evid) {
                self.replace.put(t, a, &evid_bytes(evid))?;
            }
        }
        if v.expiration() > 0 {
            self.expiry.put(t, &suffix(v.expiration(), evid), &[])?;
        }
        Ok(())
    }
    fn unlink(&self, t: &mut RwTxn, evid: u64) -> Res<bool> {
        let Some(e) = self.local(t, evid)?.map(|r| r.to_owned()) else { return Ok(false) };
        let v = e.view();
        let sfx = suffix(v.created_at(), evid);
        let k = v.kind().to_be_bytes();
        let pk8 = &v.pubkey()[..8];
        self.ev.delete(t, &evid)?;
        self.by_id.delete(t, &cat(&[&v.id()[..8], &evid_bytes(evid)]))?;
        self.by_time.delete(t, &sfx)?;
        self.by_author.delete(t, &cat(&[pk8, &sfx]))?;
        self.by_author_kind.delete(t, &cat(&[pk8, &k, &sfx]))?;
        self.by_kind.delete(t, &cat(&[&k, &sfx]))?;
        for (l, h) in v.tag_keys() {
            self.by_tag.delete(t, &cat(&[&[l], &h[..8], &sfx]))?;
        }
        if let Some(a) = event_address(&e) {
            if self.replace.get(t, &a)?.map(evid_from) == Some(evid) {
                self.replace.delete(t, &a)?;
            }
        }
        if v.expiration() > 0 {
            self.expiry.delete(t, &suffix(v.expiration(), evid))?;
        }
        Ok(true)
    }

    // -------------------------------------------------------------- comparing and copying the built-in database

    /// See `Pg::blocks`.
    pub fn blocks(&self) -> Res<Vec<Block>> {
        let t = self.env.read_txn()?;
        let mut v: Vec<Block> = Vec::new();
        for r in self.ev.remap_data_type::<DecodeIgnore>().iter(&t)? {
            let evid = r?.0;
            let no = evid >> crate::pg::BLOCK;
            if v.last().is_none_or(|b| b.no != no) {
                v.push(Block { no, count: 0, sum: 0, mix: 0 });
            }
            v.last_mut().unwrap().add(evid);
        }
        Ok(v)
    }
    pub fn evids(&self, block: u64) -> Res<Vec<u64>> {
        let t = self.env.read_txn()?;
        let r = block << crate::pg::BLOCK..(block + 1) << crate::pg::BLOCK;
        self.ev.remap_data_type::<DecodeIgnore>().range(&t, &r)?.map(|r| r.map(|r| r.0)).collect()
    }
    pub fn local_after(&self, evid: u64, max: usize) -> Res<Vec<(u64, Event)>> {
        let t = self.env.read_txn()?;
        self.ev.range(&t, &(evid + 1..))?.take(max).map(|r| r.map(|(k, v)| (k, EventRef(v).to_owned()))).collect()
    }
    pub fn local_by_evids(&self, evids: &[u64]) -> Res<Vec<(u64, Event)>> {
        let t = self.env.read_txn()?;
        evids.iter().filter_map(|e| self.local(&t, *e).map(|r| r.map(|r| (*e, r.to_owned()))).transpose()).collect()
    }
    pub fn tombs(&self, after: &[u8], max: usize) -> Res<Vec<Tomb>> {
        let t = self.env.read_txn()?;
        // an empty key isn't one LMDB can look for
        let r = (if after.is_empty() { Bound::Unbounded } else { Bound::Excluded(after) }, Bound::Unbounded);
        self.tomb.range(&t, &r)?.take(max).map(|r| r.map(|(k, v)| (k.to_vec(), (v.len() == 6).then(|| evid_from(v))))).collect()
    }
    /// Copies events in and takes others out; what is already so stays.
    pub fn place(&self, add: &[(u64, Event)], remove: &[u64], tombs: &[Buried], clear_tombs: bool) -> Res<()> {
        let mut t = self.env.write_txn()?;
        for e in remove {
            self.unlink(&mut t, *e)?;
        }
        for (n, e) in add {
            self.link(&mut t, *n, e, event_address(e), false)?;
        }
        if clear_tombs {
            self.tomb.clear(&mut t)?;
        }
        for (k, until) in tombs {
            match until {
                Some(u) => self.tomb.put(&mut t, k, u.map(evid_bytes).as_ref().map_or(&[], |b| &b[..]))?,
                None => drop(self.tomb.delete(&mut t, k)?),
            }
        }
        let n = self.ev.len(&t)?;
        t.commit()?;
        self.count.store(n, Ordering::Relaxed);
        Ok(())
    }
    /// Number the next event gets here.
    pub fn local_next(&self) -> Res<u64> {
        let t = self.env.read_txn()?;
        let mark = self.kv.get(&t, b"meta\0evid")?.map_or(0, evid_from);
        Ok(self.ev.last(&t)?.map_or(0, |(k, _)| k).max(mark) + 1)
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
    pg: Option<Arc<Pg>>,
    /// changes for the remote database, from the first time events are needed
    tx: Option<Box<Tx>>,
    /// deletions in the built-in one
    done: Journal,
}

impl<'a> WTx<'a> {
    pub fn begin(store: &'a Store) -> Res<Self> {
        let t = store.env.write_txn()?;
        // numbers are never reused, even when the newest event was deleted: live delivery compares them
        let stored = store.ev.last(&t)?.map_or(0, |(k, _)| k);
        let mark = store.kv.get(&t, b"meta\0evid")?.map_or(0, evid_from);
        Ok(WTx { store, t, next: stored.max(mark) + 1, delta: 0, pg: store.remote(), tx: None, done: Journal::default() })
    }
    pub fn commit(mut self) -> Res<()> {
        if let Some(tx) = self.tx.take() {
            // first, so that nothing here says more than what the other database knows
            (self.done.removed, self.done.tombs) = res(tx.commit())?;
        }
        if self.pg.is_none() {
            self.set_next(self.next)?;
        }
        self.t.commit()?;
        self.store.count.fetch_add(self.delta as u64, Ordering::Relaxed);
        if let Some(j) = &mut *self.store.journal.lock() {
            j.removed.append(&mut self.done.removed);
            j.tombs.append(&mut self.done.tombs);
        }
        Ok(())
    }
    /// The number the next event gets in the built-in database.
    pub fn set_next(&mut self, next: u64) -> Res<()> {
        self.next = next;
        self.store.kv.put(&mut self.t, b"meta\0evid", &evid_bytes(next - 1))
    }
    fn tx(&mut self) -> Res<Option<&mut Tx>> {
        if let (Some(pg), None) = (&self.pg, &self.tx) {
            self.tx = Some(Box::new(res(Tx::begin(pg.clone()))?));
        }
        Ok(self.tx.as_deref_mut())
    }

    /// Fetches what saving these events will look at, in one go. Only a remote database needs that.
    pub fn warm_saves(&mut self, evs: &[&Event]) -> Res<()> {
        let Some(tx) = self.tx()? else { return Ok(()) };
        let (mut ids, mut addrs, mut tombs) = (vec![], vec![], vec![]);
        for e in evs {
            let v = e.view();
            ids.push(*v.id());
            tombs.extend([[0u8; 8], v.pubkey()[..8].try_into().unwrap()].map(|o| tomb_key(v.id(), &o).to_vec()));
            if let Some(a) = event_address(e) {
                addrs.push(a);
                tombs.push(a.to_vec());
            }
        }
        res(tx.warm(&ids, &addrs, &tombs))
    }
    /// The same for finding or deleting events.
    pub fn warm(&mut self, ids: &[Key32], addrs: &[[u8; 16]]) -> Res<()> {
        match self.tx()? {
            Some(tx) => res(tx.warm(ids, addrs, &addrs.iter().map(|a| a.to_vec()).collect::<Vec<_>>())),
            None => Ok(()),
        }
    }
    fn tomb(&mut self, k: &[u8]) -> Res<Option<Option<u64>>> {
        if let Some(tx) = self.tx()? {
            return res(tx.tomb(k));
        }
        Ok(self.store.tomb.get(&self.t, k)?.map(|v| (v.len() == 6).then(|| evid_from(v))))
    }
    fn set_tomb(&mut self, k: &[u8], v: Option<Option<u64>>) -> Res<()> {
        if let Some(tx) = self.tx()? {
            tx.set_tomb(k, v);
            return Ok(());
        }
        self.done.tombs.push((k.to_vec(), v));
        match v {
            Some(u) => self.store.tomb.put(&mut self.t, k, u.map(evid_bytes).as_ref().map_or(&[], |b| &b[..])),
            None => self.store.tomb.delete(&mut self.t, k).map(|_| ()),
        }
    }
    fn at_address(&mut self, a: &[u8; 16]) -> Res<Option<u64>> {
        match self.tx()? {
            Some(tx) => res(tx.at_address(a)),
            None => Ok(self.store.replace.get(&self.t, a)?.map(evid_from)),
        }
    }

    pub fn save(&mut self, e: &Event) -> Res<Saved> {
        let v = e.view();
        if self.find(v.id())?.is_some() {
            return Ok(Saved::Duplicate);
        }
        for owner in [[0u8; 8], v.pubkey()[..8].try_into().unwrap()] {
            if self.tomb(&tomb_key(v.id(), &owner))?.is_some() {
                return Ok(Saved::Deleted);
            }
        }
        let mut replaced = false;
        let addr = event_address(e);
        if let Some(a) = &addr {
            if self.tomb(a)?.is_some_and(|until| v.created_at() <= until.unwrap_or(0)) {
                return Ok(Saved::Deleted);
            }
            if let Some(old) = self.at_address(a)? {
                if let Some(o) = self.load(old)? {
                    let o = o.view();
                    if o.created_at() > v.created_at() || (o.created_at() == v.created_at() && o.id() < v.id()) {
                        return Ok(Saved::Stale);
                    }
                    self.remove(old)?;
                    replaced = true;
                }
            }
        }
        let evid = if let Some(tx) = self.tx()? {
            tx.insert(e, addr)
        } else {
            let evid = self.next;
            self.next += 1;
            self.store.link(&mut self.t, evid, e, addr, true)?;
            self.delta += 1;
            evid
        };
        Ok(if replaced { Saved::Replaced(evid) } else { Saved::New(evid) })
    }

    pub fn find(&mut self, id: &Key32) -> Res<Option<u64>> {
        match self.tx()? {
            Some(tx) => res(tx.find(id)),
            None => self.store.find_id(&self.t, id),
        }
    }
    pub fn load(&mut self, evid: u64) -> Res<Option<Event>> {
        match self.tx()? {
            Some(tx) => res(tx.load(evid)),
            None => Ok(self.store.local(&self.t, evid)?.map(|r| r.to_owned())),
        }
    }

    /// Visits up to `max` stored records after `evid`, oldest first.
    pub fn each_after(&self, evid: u64, max: usize, mut f: impl FnMut(u64, EventRef)) -> Res<()> {
        if let Some(pg) = &self.pg {
            res(pg.after(evid, max))?.iter().for_each(|(n, e)| f(*n, e.view()));
            return Ok(());
        }
        for r in self.store.ev.range(&self.t, &(evid + 1..))?.take(max) {
            let (k, v) = r?;
            f(k, EventRef(v));
        }
        Ok(())
    }

    /// Deletes one event and its index entries.
    pub fn remove(&mut self, evid: u64) -> Res<bool> {
        if let Some(tx) = self.tx()? {
            return res(tx.remove(evid));
        }
        let gone = self.store.unlink(&mut self.t, evid)?;
        if gone {
            self.delta -= 1;
            self.done.removed.push(evid);
        }
        Ok(gone)
    }

    /// Nobody can publish this id again (`by`: only refuse it from that author, for ids not seen yet).
    pub fn tombstone(&mut self, id: &Key32, by: Option<&Key32>) -> Res<()> {
        let owner = by.map_or([0u8; 8], |p| p[..8].try_into().unwrap());
        self.set_tomb(&tomb_key(id, &owner), Some(None))
    }
    /// Takes over a deletion another relay remembered.
    pub fn add_tomb(&mut self, k: &[u8], until: Option<u64>) -> Res<()> {
        let was = self.tomb(k)?.flatten();
        self.set_tomb(k, Some(was.max(until)))
    }
    pub fn untombstone(&mut self, id: &Key32) -> Res<bool> {
        let k = tomb_key(id, &[0u8; 8]);
        let was = self.tomb(&k)?.is_some();
        if was {
            self.set_tomb(&k, None)?;
        }
        Ok(was)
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
        let address = |v: &str| {
            let mut p = v.splitn(3, ':');
            let (Some(Ok(kind)), Some(pk), d) = (p.next().map(str::parse::<u16>), p.next(), p.next().unwrap_or("")) else { return None };
            let own = crate::util::unhex::<32>(pk) == Some(ev.pubkey) && (is_replaceable(kind) || is_addressable(kind));
            own.then(|| address_key(kind, &ev.pubkey, d))
        };
        self.warm(&ev.tags.values("e").filter_map(crate::util::unhex).collect::<Vec<_>>(), &ev.tags.values("a").filter_map(address).collect::<Vec<_>>())?;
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
                    let Some(a) = address(t.value()) else { continue };
                    if let Some(evid) = self.at_address(&a)? {
                        if self.load(evid)?.is_some_and(|e| e.view().created_at() <= ev.created_at) {
                            n += self.remove(evid)? as u32;
                        }
                    }
                    let until = self.tomb(&a)?.flatten().unwrap_or(0).max(ev.created_at);
                    self.set_tomb(&a, Some(Some(until)))?;
                }
                _ => {}
            }
        }
        Ok(n)
    }

    pub fn purge_expired(&mut self, now: u64, max: usize) -> Res<usize> {
        if let Some(tx) = self.tx()? {
            let due = res(tx.due(now, max))?;
            due.iter().try_for_each(|e| res(tx.remove(*e)).map(|_| ()))?;
            return Ok(due.len());
        }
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
                    if let Some(rec) = self.local(t, evid)? {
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
    pub fn slice(&self, t: &Snap, cur: &mut [Cursor], b: &Budget, emit: impl FnMut(u64, EventRef) -> Emit) -> Res<Slice> {
        if let Some(pg) = &t.pg {
            return res(self.slice_remote(pg, cur, b, emit));
        }
        let t = &t.t;
        let mut scans = Vec::with_capacity(cur.len());
        for (i, c) in cur.iter().enumerate() {
            if !c.done {
                scans.push((i, self.scan(t, &c.filter, c.until, b.max_evid)?));
            }
        }
        self.merge(cur, scans, b, 0, |e| self.local(t, e), emit)
    }
    /// One page of each filter, read ahead.
    fn slice_remote(&self, pg: &Pg, cur: &mut [Cursor], b: &Budget, emit: impl FnMut(u64, EventRef) -> Emit) -> Result<Slice, crate::pg::Fail> {
        // internal queries take everything anyway; a client's page is full long before that
        let most = if b.until > Instant::now() + std::time::Duration::from_secs(1) { 1000 } else { 200 };
        let mut events = hashbrown::HashMap::new();
        let mut scans = Vec::new();
        let mut floor = 0;
        for (i, c) in cur.iter().enumerate().filter(|(_, c)| !c.done) {
            let mut n = (c.left as usize).saturating_add(8).min(most);
            loop {
                let mut v = pg.page(&c.filter, c.until, b.max_evid, n, std::time::Duration::from_secs(15))?;
                if v.len() >= n {
                    // the oldest second may be cut off, and has to be whole
                    let last = v.last().map_or(0, |e| e.0);
                    let whole = v.iter().take_while(|e| e.0 > last).count();
                    if whole == 0 {
                        n *= 4;
                        continue;
                    }
                    v.truncate(whole);
                    floor = floor.max(last + 1);
                }
                scans.push((i, Scan { src: Source::List(v.iter().rev().map(|e| (e.0, e.1)).collect()), kind_in_value: false, kinds: None }));
                events.extend(v.into_iter().map(|e| (e.1, e.2)));
                break;
            }
        }
        self.merge(cur, scans, b, floor, |e| Ok(events.get(&e).map(|e: &Event| e.view())), emit).map_err(|e| crate::pg::Fail::new(e.to_string()))
    }
    /// The newest events across all scans, down to the second `floor`.
    fn merge<'r>(&self, cur: &mut [Cursor], mut scans: Vec<(usize, Scan)>, b: &Budget, floor: u64, load: impl Fn(u64) -> Res<Option<EventRef<'r>>>, mut emit: impl FnMut(u64, EventRef) -> Emit) -> Res<Slice> {
        // events of one second: (id, evid, index of the cursor that matched)
        let mut group: Vec<(Key32, u64, usize)> = Vec::new();
        let mut steps = 0u32;
        let mut skipped = Some(0);
        while let Some(at) = scans.iter().filter_map(|(_, s)| s.head()).max().filter(|at| *at >= floor) {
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
                    if let Some(rec) = load(evid)? {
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
                    if let Some(rec) = load(evid)? {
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
        if floor > 0 && !scans.is_empty() {
            for (i, _) in &scans {
                cur[*i].until = cur[*i].until.min(floor - 1);
            }
            return Ok(Slice::More);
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
        let snap = self.read()?;
        if let Some(pg) = &snap.pg {
            return self.count_remote(pg, &snap, filters, check, deadline);
        }
        let t = snap.t;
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
                    let Some(r) = self.local(&t, evid)? else { continue };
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

    fn count_remote(&self, pg: &Pg, t: &Snap, filters: &[Filter], check: Option<&dyn Fn(EventRef) -> bool>, deadline: Instant) -> Res<Option<u64>> {
        let fs: Vec<&Filter> = filters.iter().filter(|f| !f.is_empty()).collect();
        if fs.is_empty() {
            return Ok(Some(0));
        }
        let Some(check) = check else {
            return match pg.matching(&fs, deadline.saturating_duration_since(Instant::now())) {
                Err(e) if e.slow() => Ok(None),
                r => res(r).map(Some),
            };
        };
        let mut cur: Vec<Cursor> = fs.into_iter().map(|f| Cursor::new(Filter { limit: None, ..f.clone() }, u32::MAX, u32::MAX)).collect();
        let mut n = 0;
        let b = Budget { until: Instant::now() + std::time::Duration::from_secs(3600), max_evid: u64::MAX };
        while self.slice(t, &mut cur, &b, |_, e| {
            n += check(e) as u64;
            Emit::Sent
        })? == Slice::More
        {
            if Instant::now() > deadline {
                return Ok(None);
            }
        }
        Ok(Some(n))
    }

    /// Per-kind counts of one author's stored events, most frequent first.
    pub fn author_kinds(&self, pk: &Key32) -> Res<Vec<(u16, u64)>> {
        if let Some(pg) = self.remote() {
            return res(pg.author_kinds(pk));
        }
        let t = self.env.read_txn()?;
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
        stores(|s| queries_on(&s));
    }
    fn queries_on(s: &Store) {
        for i in 0..50u64 {
            let (_, e) = ev(s, (i % 3) as u8 + 1, if i % 2 == 0 { 1 } else { 7 }, 1000 + i, &[&["t", if i % 5 == 0 { "five" } else { "x" }], &["t", "all"]], &i.to_string());
            assert!(matches!(save(s, &e), Saved::New(_)));
            assert_eq!(save(s, &e), Saved::Duplicate);
        }
        assert_eq!(s.len(), 50);
        assert_eq!(q(s, r#"[{"limit":3}]"#), ["49", "48", "47"]);
        assert_eq!(q(s, r##"[{"#t":["five","all"],"kinds":[7],"limit":3}]"##), ["49", "47", "45"]);
        assert_eq!(q(s, r##"[{"#t":["five"],"until":1020}]"##), ["20", "15", "10", "5", "0"]);
        // merged newest first, each event once, every filter with its own limit
        assert_eq!(q(s, r##"[{"kinds":[1],"limit":2},{"limit":3}]"##), ["49", "48", "47", "46"]);
        let pk = crate::util::hex(&key(1).x_only_public_key().0.serialize());
        assert_eq!(q(s, &format!(r#"[{{"authors":["{pk}"],"kinds":[1,7],"since":1040}}]"#)), ["48", "45", "42"]);
        assert_eq!(n(s, r##"[{"#t":["five","all"]}]"##), 50);
        assert_eq!(n(s, r##"[{"#t":["five"],"kinds":[1]}]"##), 5);
        assert_eq!(n(s, r#"[{"kinds":[1]},{"kinds":[7],"since":1048}]"#), 26);
        assert_eq!(n(s, &format!(r#"[{{"authors":["{pk}"]}}]"#)), 17);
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
    }

    #[test]
    fn replace_and_delete() {
        stores(|s| replace_and_delete_on(&s));
    }
    fn replace_and_delete_on(s: &Store) {
        let (_, a) = ev(s, 1, 0, 100, &[], "old");
        let (_, b) = ev(s, 1, 0, 200, &[], "new");
        assert!(matches!(save(s, &a), Saved::New(_)));
        assert!(matches!(save(s, &b), Saved::Replaced(_)));
        assert_eq!(save(s, &a), Saved::Stale);
        assert_eq!(q(s, r#"[{"kinds":[0]}]"#), ["new"]);
        // same second: lowest id wins
        let (x, xp) = ev(s, 2, 30000, 100, &[&["d", "k"]], "x");
        let (y, yp) = ev(s, 2, 30000, 100, &[&["d", "k"]], "y");
        save(s, &xp);
        save(s, &yp);
        assert_eq!(q(s, r##"[{"#d":["k"]}]"##), [if x.id < y.id { "x" } else { "y" }]);
        // NIP-09: own events only, and never again
        let (note, np) = ev(s, 3, 1, 50, &[], "note");
        save(s, &np);
        let del = |k: u8, tag: [&str; 2], at: u64| {
            let mut w = WTx::begin(s).unwrap();
            let mut t = Tags::default();
            t.push(tag);
            let r = w.apply_deletion(&Ev::sign(&key(k), 5, at, t, String::new())).unwrap();
            w.commit().unwrap();
            r
        };
        let id = crate::util::hex(&note.id);
        assert_eq!(del(4, ["e", &id], 60), 0);
        assert_eq!(del(3, ["e", &id], 60), 1);
        assert_eq!(save(s, &np), Saved::Deleted);
        let addr = format!("30000:{}:k", crate::util::hex(&x.pubkey));
        assert_eq!(del(2, ["a", &addr], 150), 1);
        assert_eq!(save(s, &xp), Saved::Deleted);
        let (_, z) = ev(s, 2, 30000, 151, &[&["d", "k"]], "z");
        assert!(matches!(save(s, &z), Saved::New(_)));
        let (_, e) = ev(s, 5, 1, 10, &[&["expiration", "500"]], "e");
        save(s, &e);
        let mut w = WTx::begin(s).unwrap();
        assert_eq!((w.purge_expired(499, 10).unwrap(), w.purge_expired(500, 10).unwrap()), (0, 1));
        w.commit().unwrap();
        assert_eq!(s.len(), 2);
    }

    /// Whatever is asked, both databases give the same answer, before and after deletions and copying.
    #[test]
    fn both_agree() {
        use rand::{Rng, SeedableRng};
        let Some((pg, dir)) = remote_store() else { return };
        let other = tmp();
        let own = Store::open(&other, 1 << 30).unwrap();
        own.env.write_txn().and_then(|mut t| {
            own.kv.put(&mut t, b"meta\0seed", &pg.seed.to_le_bytes())?;
            t.commit()
        }).unwrap();
        drop(own);
        let own = Store::open(&other, 1 << 30).unwrap();
        assert_eq!(own.seed, pg.seed);
        let mut r = rand::rngs::StdRng::seed_from_u64(7);
        let mut all = vec![];
        for batch in 0..12 {
            let evs: Vec<Event> = (0..80).map(|i| {
                let kind = [0, 1, 1, 1, 7, 7, 3, 10002, 30023, 30000][r.random_range(0..10)];
                let n = r.random_range(0..4);
                let tags: Vec<[String; 2]> = (0..n).map(|_| [["t", "e", "p", "d", "expiration"][r.random_range(0..5)].to_string(), r.random_range(1..9).to_string()]).collect();
                let tags: Vec<Vec<&str>> = tags.iter().map(|t| t.iter().map(String::as_str).collect()).collect();
                ev(&own, r.random_range(1..6), kind, 1000 + r.random_range(0..200), &tags.iter().map(|t| &t[..]).collect::<Vec<_>>(), &format!("{batch}.{i}")).1
            }).collect();
            let gone: Vec<Key32> = all.iter().filter(|_| r.random_range(0..10) == 0).copied().collect();
            all.extend(evs.iter().map(|e| *e.view().id()));
            let out: Vec<Vec<String>> = [&own, &pg].map(|s| {
                let mut w = WTx::begin(s).unwrap();
                w.warm_saves(&evs.iter().collect::<Vec<_>>()).unwrap();
                let mut out: Vec<String> = evs.iter().chain(&evs[..5]).map(|e| format!("{:?}", w.save(e).unwrap())).collect();
                out.extend(gone.iter().map(|g| w.delete_id(g, g[0] % 2 == 0).unwrap().to_string()));
                out.push(w.purge_expired(r.random_range(0..1), 100).unwrap().to_string());
                w.commit().unwrap();
                out
            }).into();
            assert_eq!(out[0], out[1]);
        }
        assert!(own.len() == pg.len() && own.len() > 200);
        let same = |a: &Store, b: &Store, r: &mut rand::rngs::StdRng| {
            for _ in 0..600 {
                let one = |r: &mut rand::rngs::StdRng| {
                    let mut f = serde_json::json!({});
                    let pick = |r: &mut rand::rngs::StdRng| (0..r.random_range(1..4)).map(|_| r.random_range(1..9).to_string()).collect::<Vec<_>>();
                    if r.random_range(0..3) == 0 { f["kinds"] = serde_json::json!((0..r.random_range(1..4)).map(|_| [0, 1, 7, 3, 30023][r.random_range(0..5)]).collect::<Vec<_>>()); }
                    if r.random_range(0..3) == 0 { f["authors"] = (0..[1, 2, 3, 60][r.random_range(0..4)]).map(|i| crate::util::hex(&key(if i > 9 { i } else { r.random_range(1..7) }).x_only_public_key().0.serialize())).collect::<Vec<_>>().into(); }
                    if r.random_range(0..3) == 0 { f["#t"] = pick(r).into(); }
                    if r.random_range(0..4) == 0 { f["#e"] = pick(r).into(); }
                    if r.random_range(0..4) == 0 { f["since"] = r.random_range(1000..1200).into(); }
                    if r.random_range(0..4) == 0 { f["until"] = r.random_range(1000..1200).into(); }
                    if r.random_range(0..9) == 0 { f["ids"] = all.iter().filter(|i| i[0] < 60).map(|i| crate::util::hex(i)).collect::<Vec<_>>().into(); }
                    if r.random_range(0..2) == 0 { f["limit"] = r.random_range(1..60).into(); }
                    f
                };
                let fs: Vec<_> = (0..r.random_range(1..3)).map(|_| one(r)).collect();
                let f = serde_json::Value::from(fs).to_string();
                assert_eq!(q(a, &f), q(b, &f), "{f}");
                assert_eq!(n(a, &f), n(b, &f), "{f}");
            }
        };
        same(&own, &pg, &mut r);
        assert_eq!(own.blocks().unwrap(), pg.remote().unwrap().blocks().unwrap());
        assert_eq!(own.tombs(&[], 9999).unwrap(), pg.remote().unwrap().tombs(&[], 9999).unwrap());
        // the copy of a copy
        let third = tmp();
        let c = Store::open(&third, 1 << 30).unwrap();
        let evs = pg.remote().unwrap().after(0, 9999).unwrap();
        c.place(&evs, &[], &[], false).unwrap();
        let c = Store { seed: own.seed, ..c };
        assert_eq!(c.blocks().unwrap(), own.blocks().unwrap());
        same(&own, &c, &mut r);
        [dir, other, third].iter().for_each(|d| std::fs::remove_dir_all(d).unwrap());
    }

    /// Runs a test on the built-in database, and on Postgres if there is one for tests.
    fn stores(f: impl Fn(Store)) {
        let dir = tmp();
        f(Store::open(&dir, 1 << 30).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
        if let Some((s, dir)) = remote_store() {
            f(s);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    fn remote_store() -> Option<(Store, std::path::PathBuf)> {
        let url = std::env::var("BEAMHOP_TEST_POSTGRES").ok()?;
        let dir = tmp();
        let s = Store::open(&dir, 1 << 30).unwrap();
        let schema = format!("t{}", crate::util::hex(&crate::util::random::<8>()));
        let pg = Pg::new(crate::pg::Target { url, schema }, "l".into(), s.seed, "h".into()).unwrap();
        pg.prepare("npub", false).unwrap();
        pg.index().unwrap();
        s.set_remote(Some(Arc::new(pg)));
        Some((s, dir))
    }
}
