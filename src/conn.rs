//! One client connection: reads frames, runs client messages, writes replies. An idle connection keeps no buffers.
use crate::app::{App, Src};
use crate::event::{Ev, EventRef, k16, push_escaped};
use crate::filter::Filter;
use crate::hub::{Conn, Out};
use crate::query::{self, Req};
use crate::store::Cursor;
use crate::util::{Key32, hex, ip_bytes, now, same_relay_url};
use crate::ws::{self, Frame};
use negentropy::{Id, Negentropy, NegentropyStorageVector};
use serde_json::{Value, json, value::RawValue};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

thread_local! {
    /// shared by all connections served on a thread; only touched between awaits
    static READ: RefCell<Vec<u8>> = RefCell::new(vec![0; 64 << 10]);
    static WRITE: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(64 << 10));
}

const MAX_SUB_ID: usize = 64;
const MAX_WEIGHT: usize = 20_000;
const MAX_INFLIGHT: u32 = 1000;
const MAX_NEG_ITEMS: usize = 500_000;
const NEG_BUDGET: usize = 2_000_000;

struct Sub {
    key: u32,
    id: Box<str>,
    name: Arc<[u8]>,
    handles: SmallVec<[u32; 1]>,
    weight: u32,
    /// stored events are still being sent
    pending: bool,
    /// live events numbered up to this were already part of the stored results
    snapshot: u64,
    held: Vec<(u64, crate::event::Event)>,
}

type Neg = Negentropy<'static, NegentropyStorageVector>;
pub struct NegSession {
    neg: Neg,
    items: usize,
    opened: Instant,
    used: Instant,
    app: Arc<App>,
}
impl Drop for NegSession {
    fn drop(&mut self) {
        self.app.neg_items.fetch_sub(self.items, Relaxed);
    }
}
pub struct NegReady {
    id: Box<str>,
    serial: u32,
    session: Option<Box<NegSession>>,
    reply: Vec<u8>,
}
struct NegSlot {
    id: Box<str>,
    serial: u32,
    /// None while a query thread works on it
    session: Option<Box<NegSession>>,
}

pub struct Client {
    app: Arc<App>,
    conn: Arc<Conn>,
    io: TcpStream,
    /// an incomplete frame
    rbuf: Vec<u8>,
    /// a message split over several frames
    frag: Option<Vec<u8>>,
    /// what the socket hasn't taken yet, from `wpos`
    wbuf: Vec<u8>,
    wpos: usize,
    subs: Vec<Sub>,
    next_sub: u32,
    weight: usize,
    waiting: VecDeque<Box<Req>>,
    running: bool,
    inflight: u32,
    negs: Vec<NegSlot>,
    challenge: Box<str>,
    refused: u32,
    closing: bool,
}

pub async fn serve(app: Arc<App>, conn: Arc<Conn>, io: TcpStream, early: Vec<u8>) {
    let challenge = hex(&crate::util::random::<16>());
    let mut c = Client {
        app: app.clone(), conn: conn.clone(), io, rbuf: early, frag: None, wbuf: Vec::new(), wpos: 0, subs: Vec::new(), next_sub: 0, weight: 0,
        waiting: VecDeque::new(), running: false, inflight: 0, negs: Vec::new(), challenge: challenge.into(), refused: 0, closing: false,
    };
    conn.text(json!(["AUTH", c.challenge]));
    let ended = tokio::select! {
        r = c.run() => r,
        _ = conn.killed() => Err(io::ErrorKind::TimedOut.into()),
    };
    if let Err(e) = ended {
        crate::log::debug("relay", &format!("connection {} from {}: {e}", conn.id, conn.ip));
    }
    for s in &c.subs {
        app.hub.unsubscribe(&conn, &s.handles);
    }
    app.hub.leave(&conn);
}

fn msg(v: Value) -> Vec<u8> {
    v.to_string().into_bytes()
}
fn ok(id: &str, accepted: bool, m: &str) -> Vec<u8> {
    let mut o = Vec::with_capacity(90 + m.len());
    o.extend_from_slice(b"[\"OK\",\"");
    push_escaped(&mut o, id);
    o.extend_from_slice(if accepted { b"\",true,\"" } else { b"\",false,\"" });
    push_escaped(&mut o, m);
    o.extend_from_slice(b"\"]");
    o
}

impl Client {
    async fn run(&mut self) -> io::Result<()> {
        if !self.rbuf.is_empty() {
            let mut b = std::mem::take(&mut self.rbuf);
            self.consume(&mut b);
        }
        loop {
            while self.wbuf.is_empty() {
                if !self.pump()? {
                    break;
                }
            }
            if self.closing && self.wbuf.is_empty() {
                use tokio::io::AsyncWriteExt;
                let _ = tokio::time::timeout(Duration::from_secs(2), self.io.shutdown()).await;
                return Ok(());
            }
            let blocked = !self.wbuf.is_empty();
            tokio::select! {
                biased;
                r = self.io.writable(), if blocked => { r?; self.flush()?; }
                _ = self.conn.wake.notified() => {}
                // a client that doesn't read isn't read from either
                r = self.io.readable(), if !blocked && self.inflight < MAX_INFLIGHT && !self.closing => {
                    r?;
                    if !self.read()? { return Ok(()); }
                }
            }
        }
    }

    // ---------------------------------------------------------- output

    /// Sends what's in the mailbox. False when it was empty.
    fn pump(&mut self) -> io::Result<bool> {
        let mut out = WRITE.with(|w| std::mem::take(&mut *w.borrow_mut()));
        out.clear();
        let mut any = false;
        while out.len() < 256 << 10 {
            let Some(o) = self.conn.pop() else { break };
            any = true;
            self.handle_out(o, &mut out);
            if self.closing {
                break;
            }
        }
        let r = if out.is_empty() { Ok(0) } else { self.write_now(&out) };
        if let Ok(n) = r {
            if n < out.len() {
                self.wbuf = out[n..].to_vec();
                self.wpos = 0;
                self.conn.stalled.store(now(), Relaxed);
            }
            self.app.metrics.c.bytes_out.fetch_add(out.len() as u64, Relaxed);
        }
        if out.capacity() > 1 << 20 {
            out = Vec::with_capacity(64 << 10);
        }
        WRITE.with(|w| *w.borrow_mut() = out);
        r.map(|_| any)
    }
    fn write_now(&self, mut b: &[u8]) -> io::Result<usize> {
        let total = b.len();
        while !b.is_empty() {
            match self.io.try_write(b) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => b = &b[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(total - b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        let n = self.write_now(&self.wbuf[self.wpos..])?;
        self.wpos += n;
        if self.wpos == self.wbuf.len() {
            self.wbuf = Vec::new();
            self.wpos = 0;
            self.conn.stalled.store(0, Relaxed);
        } else if n > 0 {
            self.conn.stalled.store(now(), Relaxed);
        }
        Ok(())
    }

    fn handle_out(&mut self, o: Out, out: &mut Vec<u8>) {
        let sent = |n: u32| self.conn.msgs_out.fetch_add(n, Relaxed);
        match o {
            Out::Text(t) => {
                sent(1);
                ws::text(out, &t);
            }
            Out::Ok(t) => {
                sent(1);
                self.inflight -= 1;
                ws::text(out, &t);
            }
            Out::Live { sub, evid, ev } => {
                let Some(s) = self.subs.iter_mut().find(|s| s.key == sub) else { return };
                if s.pending {
                    if s.held.len() < 1000 {
                        s.held.push((evid, ev));
                    }
                } else if evid > s.snapshot {
                    sent(1);
                    self.app.metrics.c.events_out.fetch_add(1, Relaxed);
                    ws::event(out, &s.name, ev.view().json());
                }
            }
            Out::Page(p) => {
                self.running = false;
                if let Some(s) = self.subs.iter_mut().find(|s| s.key == p.sub) {
                    sent(p.events + 1);
                    self.app.metrics.c.events_out.fetch_add(p.events as u64, Relaxed);
                    out.extend_from_slice(&p.bytes);
                    s.snapshot = p.snapshot;
                    match p.rest {
                        Some(r) => self.waiting.push_back(r),
                        None => {
                            s.pending = false;
                            for (evid, ev) in std::mem::take(&mut s.held) {
                                if evid > s.snapshot {
                                    sent(1);
                                    ws::event(out, &s.name, ev.view().json());
                                }
                            }
                        }
                    }
                }
                self.next_query();
            }
            Out::QueryDone(t) => {
                sent(1);
                ws::text(out, &t);
                self.running = false;
                self.next_query();
            }
            Out::Neg(r) => {
                let r = *r;
                if let Some(i) = self.negs.iter().position(|n| n.id == r.id && n.serial == r.serial) {
                    sent(1);
                    ws::text(out, &r.reply);
                    match r.session {
                        Some(s) => self.negs[i].session = Some(s),
                        None => {
                            self.negs.swap_remove(i);
                        }
                    }
                }
            }
            Out::Ping => {
                ws::header(out, 9, 0);
                self.negs.retain(|n| n.session.as_ref().is_none_or(|s| s.used.elapsed() < Duration::from_secs(60) && s.opened.elapsed() < Duration::from_secs(300)));
            }
            Out::Close(code, reason) => {
                ws::close(out, code, &reason);
                self.closing = true;
            }
        }
    }
    /// One query at a time per connection; several REQs take turns page by page.
    fn next_query(&mut self) {
        while !self.running {
            let Some(r) = self.waiting.pop_front() else { return };
            if self.subs.iter().any(|s| s.key == r.sub) {
                self.running = true;
                query::run(&self.app, self.conn.clone(), r);
            }
        }
    }

    // ---------------------------------------------------------- input

    /// False at end of stream.
    fn read(&mut self) -> io::Result<bool> {
        if self.rbuf.is_empty() {
            let mut b = READ.with(|r| std::mem::take(&mut *r.borrow_mut()));
            if b.is_empty() {
                b = vec![0; 64 << 10];
            }
            let r = self.io.try_read(&mut b);
            if let Ok(n) = r {
                self.consume(&mut b[..n]);
            }
            READ.with(|r| *r.borrow_mut() = b);
            return self.after_read(r);
        }
        let mut b = std::mem::take(&mut self.rbuf);
        let want = match ws::parse(&mut b, self.max_frame()) {
            Frame::Partial(n) => n.saturating_sub(b.len()).clamp(4096, 1 << 20),
            _ => 4096,
        };
        b.reserve(want);
        let r = self.io.try_read_buf(&mut b);
        if matches!(r, Ok(n) if n > 0) {
            self.consume(&mut b);
        } else {
            self.rbuf = b;
        }
        self.after_read(r)
    }
    fn after_read(&mut self, r: io::Result<usize>) -> io::Result<bool> {
        match r {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.conn.last_rx.store(now(), Relaxed);
                self.app.metrics.c.bytes_in.fetch_add(n as u64, Relaxed);
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(true),
            Err(e) => Err(e),
        }
    }
    fn max_frame(&self) -> usize {
        self.app.settings().limits.max_message_bytes as usize
    }

    /// Handles all complete frames in `b` and keeps the rest.
    fn consume(&mut self, b: &mut [u8]) {
        let max = self.max_frame();
        let mut at = 0;
        while at < b.len() && !self.closing {
            match ws::parse(&mut b[at..], max) {
                Frame::Partial(_) => {
                    self.rbuf = b[at..].to_vec();
                    return;
                }
                Frame::Bad(code, why) => {
                    if code == 1009 {
                        self.notice(&format!("invalid: message is too large (max {max} bytes)"));
                    }
                    self.conn.close(code, why);
                    return;
                }
                Frame::Ok { op, fin, start, end } => {
                    let (s, e) = (at + start, at + end);
                    at = e;
                    match (op, fin, self.frag.is_some()) {
                        (1, true, false) => self.message(&b[s..e]),
                        (1, false, false) => self.frag = Some(b[s..e].to_vec()),
                        (0, _, true) => {
                            let f = self.frag.as_mut().unwrap();
                            if f.len() + (e - s) > max {
                                self.conn.close(1009, "message too big");
                                return;
                            }
                            f.extend_from_slice(&b[s..e]);
                            if fin {
                                let m = self.frag.take().unwrap();
                                self.message(&m);
                            }
                        }
                        (2, _, _) => return self.conn.close(1003, "text messages only"),
                        (8, _, _) => {
                            let code = if e - s >= 2 { u16::from_be_bytes([b[s], b[s + 1]]) } else { 1000 };
                            return self.conn.close(if matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999) { code } else { 1002 }, "");
                        }
                        (9, _, _) => {
                            let mut m = Vec::new();
                            ws::header(&mut m, 10, e - s);
                            m.extend_from_slice(&b[s..e]);
                            // control frames go out as they are, ahead of queued messages
                            if self.wbuf.is_empty() && self.write_now(&m).is_ok_and(|n| n == m.len()) {
                                continue;
                            }
                        }
                        (10, _, _) => {}
                        _ => return self.conn.close(1002, "unexpected frame"),
                    }
                }
            }
        }
    }

    fn notice(&self, m: &str) {
        self.conn.text(json!(["NOTICE", m]));
    }
    fn closed(&self, id: &str, why: &str) {
        self.conn.text(json!(["CLOSED", id, why]));
    }

    fn message(&mut self, b: &[u8]) {
        self.conn.msgs_in.fetch_add(1, Relaxed);
        let Ok(s) = std::str::from_utf8(b) else { return self.conn.close(1007, "invalid UTF-8") };
        let Ok(parts) = serde_json::from_str::<SmallVec4>(s) else { return self.notice("invalid: message must be a JSON array starting with a string") };
        let parts = parts.0;
        let kind = parts.first().and_then(|p| serde_json::from_str::<String>(p.get()).ok());
        let Some(kind) = kind else { return self.notice("invalid: message must be a JSON array starting with a string") };
        let text = |i: usize| parts.get(i).and_then(|p| serde_json::from_str::<String>(p.get()).ok());
        if self.app.stopping.load(Relaxed) {
            let m = "error: relay is shutting down";
            return match kind.as_str() {
                "EVENT" => self.conn.push(Out::Text(ok(&event_id(parts.get(1)), false, m))),
                "REQ" | "COUNT" => self.closed(&text(1).unwrap_or_default(), m),
                _ => {}
            };
        }
        if !matches!(kind.as_str(), "CLOSE" | "NEG-CLOSE") && !self.message_allowed() {
            let m = "rate-limited: too many messages, slow down";
            self.app.metrics.rejected(None, m);
            self.refused += 1;
            if self.refused > 3000 {
                return self.conn.close(1008, m);
            }
            return match kind.as_str() {
                "EVENT" | "AUTH" => self.conn.push(Out::Text(ok(&event_id(parts.get(1)), false, m))),
                "NEG-OPEN" | "NEG-MSG" => self.neg_error(&text(1).unwrap_or_default(), m),
                _ => self.closed(&text(1).unwrap_or_default(), m),
            };
        }
        match kind.as_str() {
            "EVENT" | "AUTH" => {
                let [_, raw] = parts[..] else { return self.notice(&format!("invalid: {kind} message must have exactly one event")) };
                match Ev::parse(raw.get()) {
                    Ok(ev) if kind == "AUTH" => self.auth(ev),
                    Ok(ev) => self.event(ev, raw.get().len()),
                    Err(e) => {
                        self.app.metrics.rejected(None, e.reason);
                        match e.id.or_else(|| Some(event_id(parts.get(1)))).filter(|id| !id.is_empty()) {
                            Some(id) if id.len() <= 64 => self.conn.push(Out::Text(ok(&id, false, e.reason))),
                            _ => self.notice(e.reason),
                        }
                    }
                }
            }
            "REQ" | "COUNT" | "CLOSE" | "NEG-OPEN" | "NEG-MSG" | "NEG-CLOSE" => {
                let id = match text(1) {
                    Some(id) if !id.is_empty() && id.chars().count() <= MAX_SUB_ID => id,
                    Some(id) if matches!(kind.as_str(), "REQ" | "COUNT") => {
                        return self.closed(&id.chars().take(MAX_SUB_ID).collect::<String>(), "invalid: subscription id must be 1 to 64 characters");
                    }
                    _ => return self.notice("invalid: subscription id must be a string of 1 to 64 characters"),
                };
                match kind.as_str() {
                    "CLOSE" => self.unsubscribe(&id),
                    "NEG-CLOSE" => self.negs.retain(|n| *n.id != *id),
                    "NEG-OPEN" => match (parts.get(2), text(3), parts.len()) {
                        (Some(f), Some(m), 4) => self.neg_open(&id, f, &m),
                        _ => self.neg_error(&id, "invalid: malformed NEG-OPEN"),
                    },
                    "NEG-MSG" => match (text(2), parts.len()) {
                        (Some(m), 3) => self.neg_msg(&id, &m),
                        _ => self.neg_error(&id, "invalid: malformed NEG-MSG"),
                    },
                    _ => {
                        let max = self.app.settings().limits.max_filters as usize;
                        let raw = &parts[2..];
                        if raw.is_empty() {
                            return self.closed(&id, "invalid: at least one filter is required");
                        }
                        if raw.len() > max {
                            return self.closed(&id, &format!("invalid: too many filters (max {max})"));
                        }
                        let fs: Result<Vec<Filter>, String> = raw.iter().map(|r| self.filter(r)).collect();
                        match fs {
                            Err(e) => self.closed(&id, &e),
                            Ok(f) if kind == "REQ" => self.req(&id, f),
                            Ok(f) => self.count(&id, f),
                        }
                    }
                }
            }
            k => self.notice(&format!("invalid: unknown message type \"{}\"", k.chars().take(32).collect::<String>())),
        }
    }
    fn filter(&self, r: &RawValue) -> Result<Filter, String> {
        let v: Value = serde_json::from_str(r.get()).map_err(|_| "invalid: malformed filter")?;
        Filter::parse(&v, self.app.store.seed)
    }

    /// Bounds messages of any kind, before any work is done for them.
    fn message_allowed(&self) -> bool {
        let s = self.app.settings();
        let (e, r) = (s.limits.events_per_minute, s.limits.req_per_minute);
        if self.conn.trusted || e == 0 || r == 0 {
            return true;
        }
        let limit = ((e + r) as f32).max(1200.0);
        if self.conn.bucket.lock().take(limit, limit, 1.0) {
            let k = self.app.rate.key("msg", &[&ip_bytes(self.conn.key)]);
            if self.app.rate.take(k, limit * 4.0, limit * 4.0, 1.0) {
                return true;
            }
        }
        self.conn.authed.read().iter().any(|p| self.app.users.is_staff(p) || self.app.users.get(p).is_some_and(|u| u.rate_limit.is_some()))
    }

    // ---------------------------------------------------------- messages

    fn event(&mut self, ev: Ev, bytes: usize) {
        let id = hex(&ev.id);
        let conn = self.conn.clone();
        self.inflight += 1;
        let app = self.app.clone();
        app.publish(ev, bytes, Src::Conn(&self.conn), Box::new(move |accepted, m| conn.push(Out::Ok(ok(&id, accepted, &m)))));
    }

    fn auth(&mut self, ev: Ev) {
        let id = hex(&ev.id);
        let r = (|| {
            if ev.kind != 22242 {
                return Err("invalid: AUTH event must be kind 22242");
            }
            if ev.created_at.abs_diff(now()) > 600 {
                return Err("invalid: AUTH event created_at is too far from the current time");
            }
            if ev.tags.find("challenge") != Some(&*self.challenge) {
                return Err("invalid: challenge does not match");
            }
            if !ev.tags.find("relay").is_some_and(|r| same_relay_url(r, &self.app.cfg().ws_url())) {
                return Err("invalid: relay tag does not match this relay");
            }
            if ev.compute_id() != ev.id || !ev.verify_sig() {
                return Err("invalid: bad event id or signature");
            }
            if self.app.users.get(&ev.pubkey).is_some_and(|u| u.denied || u.status == crate::users::Status::Banned) {
                return Err("blocked: pubkey is banned");
            }
            let mut a = self.conn.authed.write();
            if !a.contains(&ev.pubkey) {
                if a.len() >= 10 {
                    return Err("restricted: too many authenticated pubkeys on this connection (max 10)");
                }
                a.push(ev.pubkey);
            }
            Ok(())
        })();
        self.conn.push(Out::Text(ok(&id, r.is_ok(), r.err().unwrap_or(""))));
    }

    fn unsubscribe(&mut self, id: &str) {
        if let Some(i) = self.subs.iter().position(|s| *s.id == *id) {
            let s = self.subs.swap_remove(i);
            self.weight -= s.weight as usize;
            self.app.hub.unsubscribe(&self.conn, &s.handles);
        }
    }

    fn req(&mut self, id: &str, filters: Vec<Filter>) {
        self.unsubscribe(id);
        self.app.metrics.c.reqs.fetch_add(1, Relaxed);
        let authed = self.conn.authed();
        if let Some(m) = self.app.read_denied(&self.conn, &authed) {
            return self.closed(id, m);
        }
        if authed.is_empty() && filters.iter().any(|f| f.kinds.as_ref().is_some_and(|k| !k.is_empty() && k.iter().all(|k| matches!(k, 4 | 1059 | 21059)))) {
            return self.closed(id, "auth-required: authentication is required to read direct messages");
        }
        let s = self.app.settings();
        if self.subs.len() >= s.limits.max_subscriptions as usize {
            return self.closed(id, &format!("restricted: too many subscriptions (max {})", s.limits.max_subscriptions));
        }
        let weight: usize = filters.iter().map(Filter::weight).sum();
        if self.weight + weight > MAX_WEIGHT {
            return self.closed(id, &format!("restricted: too many filter values on this connection (max {MAX_WEIGHT})"));
        }
        if filters.iter().any(|f| f.search.is_some()) {
            if !s.search.enabled {
                return self.closed(id, "restricted: search is disabled on this relay");
            }
            let k = self.app.rate.key("search", &[&ip_bytes(self.conn.key)]);
            if !self.conn.trusted && !self.app.rate.take(k, 60.0, 20.0, 1.0) {
                return self.closed(id, "rate-limited: too many searches, slow down");
            }
        }
        let total = s.limits.max_total_filter_weight as usize;
        if total > 0 && self.app.hub.weight() + weight > total {
            return self.closed(id, "rate-limited: the relay has too many open subscriptions, try again later");
        }
        let mut name = Vec::new();
        push_escaped(&mut name, id);
        self.next_sub += 1;
        let key = self.next_sub;
        // subscribed before the snapshot is taken: nothing falls between stored and live results
        let handles = self.app.hub.subscribe(&self.conn, key, &filters);
        let name: Arc<[u8]> = name.into();
        let (max, def) = (s.limits.max_limit, s.limits.default_limit.min(s.limits.max_limit));
        let none = filters.iter().all(|f| f.limit == Some(0) || f.is_empty());
        self.weight += weight;
        self.subs.push(Sub { key, id: id.into(), name: name.clone(), handles, weight: weight as u32, pending: !none, snapshot: 0, held: Vec::new() });
        if none {
            let mut m = b"[\"EOSE\",\"".to_vec();
            m.extend_from_slice(&name);
            m.extend_from_slice(b"\"]");
            return self.conn.push(Out::Text(m));
        }
        let (search, plain): (Vec<_>, Vec<_>) = filters.into_iter().partition(|f| f.search.as_ref().is_some_and(|q| !q.is_empty()));
        let cursors = plain.into_iter().map(|f| Cursor::new(f, def, max)).collect();
        self.waiting.push_back(Box::new(Req { sub: key, name, cursors, search, authed, started: Instant::now(), sent: 0, hidden: 0, max_evid: None, spent: Duration::ZERO }));
        self.next_query();
    }

    fn count(&mut self, id: &str, filters: Vec<Filter>) {
        self.app.metrics.c.reqs.fetch_add(1, Relaxed);
        let authed = self.conn.authed();
        if let Some(m) = self.app.read_denied(&self.conn, &authed).or_else(|| self.count_denied(&filters, &authed)) {
            return self.closed(id, m);
        }
        if filters.iter().any(|f| f.search.is_some()) {
            return self.closed(id, "unsupported: search results can't be counted");
        }
        let (app, conn, id) = (self.app.clone(), self.conn.clone(), id.to_string());
        self.app.pool.run(move || {
            let t = Instant::now();
            let n = count_visible(&app, &filters, &authed, t + Duration::from_secs(5));
            app.charge_query(&conn, t.elapsed());
            app.metrics.query_done(t.elapsed());
            conn.push(Out::Text(match n {
                Ok(Some(n)) => msg(json!(["COUNT", id, { "count": n }])),
                Ok(None) => msg(json!(["CLOSED", id, "restricted: filter matches too many events to count; narrow it"])),
                Err(e) => {
                    crate::log::error("query", &e.to_string());
                    msg(json!(["CLOSED", id, "error: count failed"]))
                }
            }));
        });
    }
    /// Private messages and groups can't be counted by outsiders: even a number says something.
    fn count_denied(&self, filters: &[Filter], authed: &[Key32]) -> Option<&'static str> {
        let own = |v: Option<&[crate::event::K16]>| v.is_some_and(|v| !v.is_empty() && v.iter().all(|k| authed.iter().any(|a| k16(a) == *k)));
        for f in filters {
            let has = |k: u16| f.kinds.as_ref().is_some_and(|ks| ks.contains(&k));
            if (has(1059) && !own(f.tag(b'p'))) || (has(4) && !own(f.tag(b'p')) && !own(f.authors.as_deref())) {
                return Some(if authed.is_empty() {
                    "auth-required: authentication is required to count direct messages"
                } else {
                    "restricted: direct messages can only be counted for your own pubkey"
                });
            }
            if self.app.groups.denies(f, authed) {
                return Some(if authed.is_empty() { "auth-required: this group is private" } else { "restricted: not a member of this group" });
            }
        }
        None
    }

    // ---------------------------------------------------------- NIP-77

    fn neg_error(&mut self, id: &str, why: &str) {
        self.negs.retain(|n| *n.id != *id);
        self.conn.text(json!(["NEG-ERR", id, why]));
    }
    fn neg_open(&mut self, id: &str, raw: &RawValue, m: &str) {
        self.negs.retain(|n| *n.id != *id);
        let filter = match self.filter(raw) {
            Ok(f) => f,
            Err(e) => return self.neg_error(id, &e),
        };
        let Some(m) = crate::util::unhex_vec(m) else { return self.neg_error(id, "invalid: negentropy message must be hex") };
        let authed = self.conn.authed();
        if let Some(e) = self.app.read_denied(&self.conn, &authed) {
            return self.neg_error(id, e);
        }
        if filter.search.is_some() {
            return self.neg_error(id, "unsupported: search filters cannot be used for sync");
        }
        if self.negs.len() >= 2 {
            return self.neg_error(id, "blocked: too many negentropy sessions (max 2)");
        }
        self.next_sub += 1;
        let serial = self.next_sub;
        self.negs.push(NegSlot { id: id.into(), serial, session: None });
        let (app, conn, id) = (self.app.clone(), self.conn.clone(), Box::<str>::from(id));
        self.app.pool.run(move || {
            let t = Instant::now();
            let (session, reply) = match neg_start(&app, filter, &authed, &m) {
                Ok((s, r)) => (Some(Box::new(s)), msg(json!(["NEG-MSG", id, hex(&r)]))),
                Err(e) => (None, msg(json!(["NEG-ERR", id, e]))),
            };
            app.charge_query(&conn, t.elapsed());
            conn.push(Out::Neg(Box::new(NegReady { id, serial, session, reply })));
        });
    }
    fn neg_msg(&mut self, id: &str, m: &str) {
        let Some(m) = crate::util::unhex_vec(m) else { return self.neg_error(id, "invalid: negentropy message must be hex") };
        if let Some(e) = self.app.round_denied(&self.conn, &self.conn.authed()) {
            return self.neg_error(id, e);
        }
        let Some(slot) = self.negs.iter_mut().find(|n| *n.id == *id) else { return self.neg_error(id, "closed: no such negentropy session") };
        let Some(mut s) = slot.session.take() else { return self.neg_error(id, "invalid: wait for the previous reply first") };
        let serial = slot.serial;
        let (app, conn, id) = (self.app.clone(), self.conn.clone(), Box::<str>::from(id));
        self.app.pool.run(move || {
            let t = Instant::now();
            s.used = t;
            let (session, reply) = match s.neg.reconcile(&m) {
                Ok(r) => (Some(s), msg(json!(["NEG-MSG", id, hex(&r)]))),
                Err(e) => (None, msg(json!(["NEG-ERR", id, format!("invalid: {e}")]))),
            };
            app.charge_query(&conn, t.elapsed());
            conn.push(Out::Neg(Box::new(NegReady { id, serial, session, reply })));
        });
    }
}

fn neg_start(app: &Arc<App>, mut f: Filter, authed: &[Key32], m: &[u8]) -> Result<(NegSession, Vec<u8>), String> {
    f.limit = None;
    let mut ids: Vec<(u64, Key32)> = Vec::new();
    app.store.query(vec![f], MAX_NEG_ITEMS as u32 + 1, |e| {
        if app.visible(e, authed) {
            ids.push((e.created_at(), *e.id()));
        }
    })
    .map_err(|_| "error: query failed")?;
    if ids.len() > MAX_NEG_ITEMS {
        return Err("blocked: too many results".into());
    }
    let items = ids.len();
    let mut s = NegentropyStorageVector::with_capacity(items);
    for (at, id) in ids.into_iter().rev() {
        s.insert(at, Id::from_byte_array(id)).map_err(|e| format!("error: {e}"))?;
    }
    s.seal().map_err(|e| format!("error: {e}"))?;
    // counted from here on; the session gives it back when dropped
    let held = app.neg_items.fetch_add(items, Relaxed) + items;
    let neg = Negentropy::owned(s, 60_000).map_err(|e| {
        app.neg_items.fetch_sub(items, Relaxed);
        format!("error: {e}")
    })?;
    let mut s = NegSession { neg, items, opened: Instant::now(), used: Instant::now(), app: app.clone() };
    if held > NEG_BUDGET {
        return Err("rate-limited: relay is busy with other syncs, try again later".into());
    }
    let r = s.neg.reconcile(m).map_err(|e| format!("invalid: {e}"))?;
    Ok((s, r))
}

/// Exact count of what this reader may see, or None when that takes too long.
pub fn count_visible(app: &App, filters: &[Filter], authed: &[Key32], deadline: Instant) -> crate::store::Res<Option<u64>> {
    let check = |e: EventRef| app.visible(e, authed);
    if app.plugins.filters_reads() || app.groups.is_guarded() || filters.len() > 1 {
        return app.store.count(filters, Some(&check), deadline);
    }
    let Some(total) = app.store.count(filters, None, deadline)? else { return Ok(None) };
    // hidden ones are few and of known kinds, so counting them apart keeps the rest an index-only scan
    let private: Vec<u16> = [4, 1059, 9009].into_iter().filter(|k| filters[0].kinds.as_ref().is_none_or(|ks| ks.contains(k))).collect();
    if private.is_empty() {
        return Ok(Some(total));
    }
    let f = Filter { kinds: Some(private.into()), ..filters[0].clone() };
    let hidden = app.store.count(&[f], Some(&|e| !check(e)), deadline)?;
    Ok(hidden.map(|h| total.saturating_sub(h)))
}

fn event_id(p: Option<&&RawValue>) -> String {
    #[derive(serde::Deserialize)]
    struct Id {
        id: String,
    }
    p.and_then(|p| serde_json::from_str::<Id>(p.get()).ok()).map(|i| i.id.chars().take(64).collect()).unwrap_or_default()
}

/// The elements of a client message, unparsed.
struct SmallVec4<'a>(SmallVec<[&'a RawValue; 4]>);
impl<'de> serde::Deserialize<'de> for SmallVec4<'de> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = SmallVec<[&'de RawValue; 4]>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut s: A) -> Result<Self::Value, A::Error> {
                let mut v = SmallVec::new();
                while let Some(x) = s.next_element()? {
                    v.push(x);
                }
                Ok(v)
            }
        }
        d.deserialize_seq(V).map(SmallVec4)
    }
}
