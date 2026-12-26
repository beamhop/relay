//! Open connections and live delivery. Subscriptions are indexed by their most selective condition, so an event only
//! meets the few that could want it, not all of them.
use crate::event::{Event, K16, k16};
use crate::filter::Filter;
use crate::util::{Key32, Bucket, now};
use hashbrown::HashMap;
use parking_lot::{Mutex, RwLock};
use smallvec::SmallVec;
use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use tokio::sync::Notify;

/// Something for a connection's task to send or act on.
pub enum Out {
    /// one text message
    Text(Vec<u8>),
    Live { sub: u32, evid: u64, ev: Event },
    /// OK for an EVENT, which no longer counts as in flight
    Ok(Vec<u8>),
    Page(Box<crate::query::Page>),
    /// a COUNT finished
    QueryDone(Vec<u8>),
    Neg(Box<crate::conn::NegReady>),
    Ping,
    Close(u16, String),
}

#[derive(Default)]
struct Mail {
    q: VecDeque<Out>,
    live_bytes: usize,
    /// since when live events have been dropped
    congested: u64,
}

pub struct Conn {
    pub id: u64,
    pub ip: IpAddr,
    /// `ip` with IPv6 cut to its /64
    pub key: IpAddr,
    pub user_agent: Box<str>,
    pub since_ms: u64,
    /// allow-listed address: exempt from limits
    pub trusted: bool,
    pub gone: AtomicBool,
    pub authed: RwLock<SmallVec<[Key32; 1]>>,
    pub msgs_in: AtomicU32,
    pub msgs_out: AtomicU32,
    pub subs: AtomicU32,
    pub last_rx: AtomicU64,
    /// since when the client hasn't taken any data although some is waiting; 0: not stalled
    pub stalled: AtomicU64,
    pub bucket: Mutex<Bucket>,
    mail: Mutex<Mail>,
    pub wake: Notify,
    /// fires when the connection must end without another word
    dead: Notify,
}

const SOFT_LIMIT: usize = 1 << 20;

impl Conn {
    pub fn new(id: u64, ip: IpAddr, user_agent: &str, trusted: bool) -> Conn {
        Conn {
            id, ip, key: crate::util::ip_key(ip), user_agent: user_agent.chars().take(200).collect::<String>().into(), since_ms: crate::util::now_ms(),
            trusted, gone: false.into(), authed: Default::default(), msgs_in: 0.into(), msgs_out: 0.into(), subs: 0.into(),
            last_rx: now().into(), stalled: 0.into(), bucket: Mutex::new(Bucket::full(1200.0)), mail: Default::default(), wake: Notify::new(), dead: Notify::new(),
        }
    }
    pub fn push(&self, o: Out) {
        if self.gone.load(Relaxed) {
            return;
        }
        self.mail.lock().q.push_back(o);
        self.wake.notify_one();
    }
    /// Live events are dropped while the client lags far behind; one that never catches up is disconnected.
    pub fn push_live(&self, sub: u32, evid: u64, ev: &Event) -> bool {
        if self.gone.load(Relaxed) {
            return false;
        }
        let mut m = self.mail.lock();
        if m.live_bytes > SOFT_LIMIT {
            if m.congested == 0 {
                m.congested = now();
            } else if now() - m.congested > 30 {
                m.q.clear();
                m.live_bytes = 0;
                m.q.push_back(Out::Close(1008, "slow consumer".into()));
                self.wake.notify_one();
            }
            return false;
        }
        m.congested = 0;
        m.live_bytes += ev.len();
        m.q.push_back(Out::Live { sub, evid, ev: ev.clone() });
        drop(m);
        self.wake.notify_one();
        true
    }
    pub fn pop(&self) -> Option<Out> {
        let mut m = self.mail.lock();
        let o = m.q.pop_front();
        if let Some(Out::Live { ev, .. }) = &o {
            m.live_bytes -= ev.len();
        }
        if m.q.is_empty() && m.q.capacity() > 16 {
            m.q = VecDeque::new();
        }
        o
    }
    pub fn text(&self, v: serde_json::Value) {
        self.push(Out::Text(v.to_string().into_bytes()));
    }
    pub fn close(&self, code: u16, reason: &str) {
        self.push(Out::Close(code, reason.into()));
    }
    pub fn kill(&self) {
        self.dead.notify_one();
    }
    pub async fn killed(&self) {
        self.dead.notified().await
    }
    pub fn authed(&self) -> SmallVec<[Key32; 1]> {
        self.authed.read().clone()
    }
}

type List = SmallVec<[u32; 4]>;
struct Entry {
    filter: Filter,
    conn: Arc<Conn>,
    sub: u32,
}
#[derive(Default)]
struct Index {
    entries: Vec<Option<Entry>>,
    free: Vec<u32>,
    ids: HashMap<K16, List>,
    authors: HashMap<K16, List>,
    tags: HashMap<(u8, K16), List>,
    kinds: HashMap<u16, List>,
    rest: List,
    weight: usize,
}
fn unlist<K: std::hash::Hash + Eq>(m: &mut HashMap<K, List>, k: &K, i: u32) {
    if let Some(l) = m.get_mut(k) {
        l.retain(|x| *x != i);
        if l.is_empty() {
            m.remove(k);
        }
    }
}
impl Index {
    /// Calls `f` for every key the filter is listed under.
    fn keys(f: &Filter, mut on: impl FnMut(Slot)) {
        if let Some(v) = &f.ids {
            v.iter().for_each(|k| on(Slot::Id(*k)));
        } else if let Some((l, v)) = f.tags.iter().min_by_key(|t| t.1.len()) {
            v.iter().for_each(|k| on(Slot::Tag(*l, *k)));
        } else if let Some(v) = &f.authors {
            v.iter().for_each(|k| on(Slot::Author(*k)));
        } else if let Some(v) = &f.kinds {
            v.iter().for_each(|k| on(Slot::Kind(*k)));
        } else {
            on(Slot::Rest);
        }
    }
    fn add(&mut self, filter: Filter, conn: Arc<Conn>, sub: u32) -> u32 {
        let i = self.free.pop().unwrap_or_else(|| {
            self.entries.push(None);
            self.entries.len() as u32 - 1
        });
        self.weight += filter.weight();
        Self::keys(&filter, |s| match s {
            Slot::Id(k) => self.ids.entry(k).or_default().push(i),
            Slot::Author(k) => self.authors.entry(k).or_default().push(i),
            Slot::Tag(l, k) => self.tags.entry((l, k)).or_default().push(i),
            Slot::Kind(k) => self.kinds.entry(k).or_default().push(i),
            Slot::Rest => self.rest.push(i),
        });
        self.entries[i as usize] = Some(Entry { filter, conn, sub });
        i
    }
    fn remove(&mut self, i: u32) {
        let Some(e) = self.entries[i as usize].take() else { return };
        self.weight -= e.filter.weight();
        Self::keys(&e.filter, |s| match s {
            Slot::Id(k) => unlist(&mut self.ids, &k, i),
            Slot::Author(k) => unlist(&mut self.authors, &k, i),
            Slot::Tag(l, k) => unlist(&mut self.tags, &(l, k), i),
            Slot::Kind(k) => unlist(&mut self.kinds, &k, i),
            Slot::Rest => self.rest.retain(|x| *x != i),
        });
        self.free.push(i);
    }
}
enum Slot {
    Id(K16),
    Author(K16),
    Tag(u8, K16),
    Kind(u16),
    Rest,
}

#[derive(Default)]
pub struct Hub {
    index: RwLock<Index>,
    pub conns: RwLock<HashMap<u64, Arc<Conn>>>,
    per_ip: Mutex<HashMap<IpAddr, u32>>,
    next: AtomicU64,
    pub subs: AtomicU32,
}

impl Hub {
    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Relaxed) + 1
    }
    /// Counts a new connection against its address; false when that's over `per_ip` (0: no limit).
    pub fn admit(&self, c: &Arc<Conn>, per_ip: u32, total: u32) -> bool {
        let mut m = self.per_ip.lock();
        let site = m.entry(c.ip).or_insert(0);
        if !c.trusted && ((per_ip > 0 && *site >= per_ip) || (total > 0 && self.conns.read().len() as u32 >= total)) {
            if *site == 0 {
                m.remove(&c.ip);
            }
            return false;
        }
        *site += 1;
        if c.key != c.ip {
            // one subscriber usually owns a whole /64
            let lan = m.entry(c.key).or_insert(0);
            if !c.trusted && per_ip > 0 && *lan >= per_ip * 4 {
                Self::release(&mut m, c.ip);
                return false;
            }
            *lan += 1;
        }
        self.conns.write().insert(c.id, c.clone());
        true
    }
    fn release(m: &mut HashMap<IpAddr, u32>, k: IpAddr) {
        if let Some(n) = m.get_mut(&k) {
            *n -= 1;
            if *n == 0 {
                m.remove(&k);
            }
        }
    }
    pub fn leave(&self, c: &Conn) {
        c.gone.store(true, Relaxed);
        let mut m = self.per_ip.lock();
        Self::release(&mut m, c.ip);
        if c.key != c.ip {
            Self::release(&mut m, c.key);
        }
        drop(m);
        let mut conns = self.conns.write();
        conns.remove(&c.id);
        if conns.capacity() > 256 && conns.capacity() > conns.len() * 4 {
            conns.shrink_to_fit();
        }
    }

    pub fn weight(&self) -> usize {
        self.index.read().weight
    }
    pub fn subscribe(&self, conn: &Arc<Conn>, sub: u32, filters: &[Filter]) -> SmallVec<[u32; 1]> {
        self.subs.fetch_add(1, Relaxed);
        conn.subs.fetch_add(1, Relaxed);
        let mut ix = self.index.write();
        filters.iter().filter(|f| !f.is_empty()).map(|f| ix.add(f.clone(), conn.clone(), sub)).collect()
    }
    pub fn unsubscribe(&self, conn: &Conn, handles: &[u32]) {
        self.subs.fetch_sub(1, Relaxed);
        conn.subs.fetch_sub(1, Relaxed);
        let mut ix = self.index.write();
        handles.iter().for_each(|h| ix.remove(*h));
    }

    /// Queues an event for every matching subscription; returns how many.
    pub fn deliver(&self, ev: &Event, evid: u64, visible: impl Fn(&Conn) -> bool) -> u32 {
        let v = ev.view();
        let mut hits: SmallVec<[u32; 32]> = SmallVec::new();
        let ix = self.index.read();
        let mut add = |l: Option<&List>| {
            if let Some(l) = l {
                hits.extend_from_slice(l);
            }
        };
        if !ix.ids.is_empty() {
            add(ix.ids.get(&k16(v.id())));
        }
        if !ix.authors.is_empty() {
            add(ix.authors.get(&k16(v.pubkey())));
        }
        if !ix.tags.is_empty() {
            for (l, k) in v.tag_keys() {
                add(ix.tags.get(&(l, *k)));
            }
        }
        add(ix.kinds.get(&v.kind()));
        add(Some(&ix.rest));
        hits.sort_unstable();
        hits.dedup();
        let mut text = None;
        let mut done: SmallVec<[(u64, u32); 32]> = SmallVec::new();
        for i in hits {
            let Some(e) = &ix.entries[i as usize] else { continue };
            if !e.filter.matches(v) {
                continue;
            }
            if e.filter.search.is_some() {
                let t = text.get_or_insert_with(|| v.parse().map(|p| crate::search::text_of(&p)).unwrap_or_default());
                if !e.filter.matches_search(|| t.clone()) {
                    continue;
                }
            }
            // several filters of one subscription can match
            if done.contains(&(e.conn.id, e.sub)) || !visible(&e.conn) {
                continue;
            }
            if e.conn.push_live(e.sub, evid, ev) {
                done.push((e.conn.id, e.sub));
            }
        }
        done.len() as u32
    }

    pub fn all(&self) -> Vec<Arc<Conn>> {
        self.conns.read().values().cloned().collect()
    }
    pub fn disconnect(&self, reason: &str, pick: impl Fn(&Conn) -> bool) -> usize {
        let v: Vec<_> = self.all().into_iter().filter(|c| pick(c)).collect();
        v.iter().for_each(|c| c.close(1008, reason));
        v.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Ev, Tags, tests::key};
    #[test]
    fn delivery() {
        let hub = Hub::default();
        let mk = |ip: &str| Arc::new(Conn::new(hub.next_id(), ip.parse().unwrap(), "", false));
        let (a, b) = (mk("1.1.1.1"), mk("1.1.1.1"));
        assert!(hub.admit(&a, 1, 0) && !hub.admit(&b, 1, 0) && hub.admit(&b, 2, 0));
        let mut t = Tags::default();
        t.push(["t", "x"]);
        let ev = Ev::sign(&key(1), 1, 5, t, "Hello world".into()).pack(1).unwrap();
        let f = |s: &str| Filter::parse(&serde_json::from_str(s).unwrap(), 1).unwrap();
        let pk = crate::util::hex(ev.view().pubkey());
        let h1 = hub.subscribe(&a, 1, &[f(r##"{"#t":["x"]}"##), f(r#"{"kinds":[1]}"#)]);
        let h2 = hub.subscribe(&b, 2, &[f(&format!(r#"{{"authors":["{pk}"],"kinds":[7]}}"#))]);
        let h3 = hub.subscribe(&b, 3, &[f(r#"{"search":"hel"}"#)]);
        assert_eq!(hub.deliver(&ev, 1, |_| true), 2);
        assert_eq!(hub.deliver(&ev, 1, |c| c.id == b.id), 1);
        assert!(matches!(a.pop(), Some(Out::Live { sub: 1, .. })) && a.pop().is_none());
        for (c, h) in [(&a, h1), (&b, h2), (&b, h3)] {
            hub.unsubscribe(c, &h);
        }
        assert_eq!((hub.deliver(&ev, 1, |_| true), hub.weight()), (0, 0));
        hub.leave(&a);
        hub.leave(&b);
        assert!(hub.per_ip.lock().is_empty());
    }
}
