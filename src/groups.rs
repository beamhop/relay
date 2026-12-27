//! NIP-29 relay-based groups. State lives in memory (every read checks it) and changes inside the same transaction
//! that stores the event causing them, so neither can exist without the other.
use crate::event::{Ev, Event, EventRef, K16, Tags, k16, tag_key};
use crate::filter::Filter;
use crate::settings::{AccessMode, Who};
use crate::store::{Res, Saved, Store, WTx};
use crate::util::{Key32, hex, now, sha256, unhex};
use hashbrown::HashMap;
use parking_lot::RwLock;
use secp256k1::Keypair;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub const PUT_USER: u16 = 9000;
pub const REMOVE_USER: u16 = 9001;
pub const EDIT: u16 = 9002;
pub const DELETE_EVENT: u16 = 9005;
pub const CREATE: u16 = 9007;
pub const DELETE_GROUP: u16 = 9008;
pub const INVITE: u16 = 9009;
pub const JOIN: u16 = 9021;
pub const LEAVE: u16 = 9022;
const META: [u16; 4] = [39000, 39001, 39002, 39003];
const NOT_FOUND: &str = "invalid: group not found";
const ROLES: [(&str, &str); 2] = [("admin", "Full control over the group"), ("moderator", "Can add and remove members, create invites and delete events")];

pub fn is_control(k: u16) -> bool {
    (9000..=9022).contains(&k)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub about: String,
    pub picture: String,
    pub banner: String,
    pub private: bool,
    pub closed: bool,
    pub restricted: bool,
    pub hidden: bool,
    pub supported_kinds: Option<Vec<u16>>,
    pub created_at: u64,
    pub created_by: String,
    /// sha256 of unused invite codes
    pub invites: Vec<String>,
    /// created_at of the newest relay-signed metadata event
    pub meta_at: u64,
    #[serde(skip)]
    pub members: BTreeMap<Key32, Vec<String>>,
}
impl Group {
    fn has(&self, pk: &Key32) -> bool {
        self.members.contains_key(pk)
    }
    fn can(&self, pk: &Key32, kind: u16) -> bool {
        self.members.get(pk).is_some_and(|r| {
            r.iter().any(|r| r == "admin" || (r == "moderator" && matches!(kind, PUT_USER | REMOVE_USER | DELETE_EVENT | INVITE)))
        })
    }
    fn is_admin(&self, pk: &Key32) -> bool {
        self.members.get(pk).is_some_and(|r| r.iter().any(|r| r == "admin"))
    }
    /// A metadata event carries the full set: whatever it leaves out is cleared.
    fn apply(&mut self, t: &Tags) {
        let s = |n: &str| t.find(n).unwrap_or("").to_string();
        self.name = Some(s("name")).filter(|n| !n.is_empty()).unwrap_or_else(|| self.id.clone());
        (self.about, self.picture, self.banner) = (s("about"), s("picture"), s("banner"));
        (self.private, self.closed, self.restricted, self.hidden) = (t.has("private"), t.has("closed"), t.has("restricted"), t.has("hidden"));
        self.supported_kinds = t.iter().find(|t| t.name() == "supported_kinds").map(|t| t.iter().skip(1).filter_map(|k| k.parse().ok()).collect());
    }
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "name": self.name, "about": self.about, "picture": self.picture, "private": self.private, "closed": self.closed,
            "restricted": self.restricted, "hidden": self.hidden, "members": self.members.len(), "createdAt": self.created_at,
            "admins": self.members.iter().filter(|m| !m.1.is_empty()).map(|m| hex(m.0)).collect::<Vec<_>>(),
        })
    }
}

/// Who sent a group event and what the relay lets them do.
pub struct Actor {
    pub member: bool,
    pub staff: bool,
    /// a client connection or plugin, as opposed to an admin import
    pub untrusted: bool,
    pub creation: Who,
    pub mode: AccessMode,
}

pub struct Groups {
    map: RwLock<HashMap<K16, Group>>,
    /// any group is private or hidden
    guarded: AtomicBool,
    relay: Key32,
    seed: u64,
    d_key: u8,
}

/// What a stored group event led to.
#[derive(Default)]
pub struct Effects {
    pub publish: Vec<(u64, Event)>,
    /// stored and relayed, but answered with this refusal
    pub pending: Option<&'static str>,
}

fn code_hash(c: &str) -> String {
    hex(&sha256(c.as_bytes()))
}
fn member_key(id: &str, pk: &Key32) -> String {
    format!("{id}/{}", hex(pk))
}

impl Groups {
    pub fn load(store: &Store, relay: Key32) -> Groups {
        let g = Groups { map: Default::default(), guarded: false.into(), relay, seed: store.seed, d_key: b'd' };
        g.reload(store);
        g
    }
    fn reload(&self, store: &Store) {
        let mut m = HashMap::new();
        for (id, g) in store.kv_list::<Group>("group") {
            m.insert(self.key(&id), g);
        }
        for (k, roles) in store.kv_list::<Vec<String>>("gmember") {
            if let Some((id, pk)) = k.rsplit_once('/') {
                if let (Some(g), Some(pk)) = (m.get_mut(&self.key(id)), unhex(pk)) {
                    g.members.insert(pk, roles);
                }
            }
        }
        *self.map.write() = m;
        self.update_guard();
    }
    pub fn is_guarded(&self) -> bool {
        self.guarded.load(Relaxed)
    }
    fn update_guard(&self) {
        self.guarded.store(self.map.read().values().any(|g| g.private || g.hidden), Relaxed);
    }
    fn key(&self, id: &str) -> K16 {
        tag_key(id, self.seed)
    }

    // ---------------------------------------------------------- reading

    pub fn can_read(&self, e: EventRef, authed: &[Key32]) -> bool {
        let k = e.kind();
        if k == INVITE {
            if authed.contains(e.pubkey()) {
                return true;
            }
            let m = self.map.read();
            return e.tag_keys().filter(|t| t.0 == b'h').filter_map(|t| m.get(t.1)).any(|g| authed.iter().any(|a| g.can(a, INVITE)));
        }
        if !self.guarded.load(Relaxed) {
            return true;
        }
        let meta = META.contains(&k) && e.pubkey() == &self.relay;
        let mut lock = None;
        for (l, v) in e.tag_keys() {
            if l != b'h' && !(meta && l == self.d_key) {
                continue;
            }
            let m = lock.get_or_insert_with(|| self.map.read());
            let Some(g) = m.get(v) else { continue };
            let secret = if l == b'h' { g.private || (g.hidden && is_control(k)) } else { g.hidden };
            if secret && !authed.iter().any(|a| g.has(a)) {
                return false;
            }
        }
        true
    }
    /// Whether a filter could match group events this reader may not see.
    pub fn may_hide(&self, f: &Filter) -> bool {
        if f.kinds.as_ref().is_none_or(|k| k.contains(&INVITE)) {
            return true;
        }
        self.guarded.load(Relaxed)
    }
    /// Private or hidden group content.
    pub fn is_secret(&self, e: EventRef) -> bool {
        let m = self.map.read();
        e.tag_keys().any(|(l, v)| l == b'h' && m.get(v).is_some_and(|g| g.private || g.hidden))
    }
    /// The filter names a private group none of `authed` belongs to.
    pub fn denies(&self, f: &Filter, authed: &[Key32]) -> bool {
        let m = self.map.read();
        f.tag(b'h').is_some_and(|h| h.iter().any(|k| m.get(k).is_some_and(|g| g.private && !authed.iter().any(|a| g.has(a)))))
    }
    pub fn list(&self) -> Vec<serde_json::Value> {
        let m = self.map.read();
        let mut v: Vec<_> = m.values().collect();
        v.sort_by_key(|g| std::cmp::Reverse(g.created_at));
        v.into_iter().map(Group::view).collect()
    }
    pub fn get(&self, id: &str) -> Option<serde_json::Value> {
        let m = self.map.read();
        let g = m.get(&self.key(id))?;
        let mut v = g.view();
        v["memberList"] = g.members.iter().map(|(p, r)| serde_json::json!({ "pubkey": hex(p), "roles": r })).collect();
        Some(v)
    }

    // ---------------------------------------------------------- writing

    /// Quick check on the connection's thread for ordinary events; control events are decided in `commit`.
    pub fn check(&self, ev: &Ev, a: &Actor, enabled: bool) -> Result<bool, String> {
        let k = ev.kind;
        if (39000..=39009).contains(&k) && (a.untrusted || ev.pubkey != self.relay) {
            return Err("restricted: group metadata events are generated by the relay".into());
        }
        let control = is_control(k);
        let mut hs = ev.tags.values("h");
        let Some(h) = hs.next() else { return if control { Err("invalid: missing group h tag".into()) } else { Ok(false) } };
        if control && !enabled {
            return Err("restricted: groups are disabled on this relay".into());
        }
        let m = self.map.read();
        if hs.any(|x| x != h) {
            // with groups off, only groups that still exist need protecting
            if !enabled && !ev.tags.values("h").any(|h| m.contains_key(&self.key(h))) {
                return Ok(false);
            }
            return Err("invalid: an event may only reference one group (h tag)".into());
        }
        let g = m.get(&self.key(h));
        if control && a.untrusted && ev.created_at + 600 < now() {
            return Err("invalid: group control events must be recent (late publication)".into());
        }
        let Some(g) = g else {
            return if k == CREATE { Ok(true) } else if enabled { Err(NOT_FOUND.into()) } else { Ok(false) };
        };
        let member = g.has(&ev.pubkey) || a.staff;
        if g.hidden && !member && k != JOIN {
            return Err(NOT_FOUND.into());
        }
        if ev.pubkey != self.relay && ev.created_at + 3600 < now() {
            return Err("invalid: group event created_at is too old (late publication)".into());
        }
        if control {
            return Ok(true);
        }
        if g.restricted && !member {
            return Err("restricted: not a member of this group".into());
        }
        if g.supported_kinds.as_ref().is_some_and(|s| !s.contains(&k)) {
            return Err(format!("restricted: kind {k} is not supported by this group"));
        }
        Ok(false)
    }

    /// `previous` tags must name recent events of this group.
    pub fn check_previous(&self, store: &Store, ev: &Ev) -> Result<(), &'static str> {
        let refs: Vec<&str> = ev.tags.iter().filter(|t| t.name() == "previous").flat_map(|t| t.iter().skip(1)).filter(|v| !v.is_empty()).collect();
        if refs.is_empty() {
            return Ok(());
        }
        if refs.len() > 50 {
            return Err("invalid: too many previous references (max 50)");
        }
        if refs.iter().any(|r| r.len() < 8 || r.len() > 64 || !r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) {
            return Err("invalid: malformed previous tag");
        }
        let mut ids = Vec::new();
        let h = ev.tags.find("h").unwrap_or("");
        let recent = Filter { since: now().saturating_sub(86400), ..Filter::all() };
        for (f, n) in [(Filter::all().with_tag(b'h', vec![self.key(h)]), 100), (recent, 500)] {
            let _ = store.query(vec![f], n, |e| {
                if self.can_read(e, &[ev.pubkey]) && !matches!(e.kind(), 4 | 1059) {
                    ids.push(e.id_hex());
                }
            });
        }
        if refs.iter().all(|r| ids.iter().any(|i| i.starts_with(r))) { Ok(()) } else { Err("invalid: previous tag references an event not found on this relay") }
    }

    /// Stores a control event and applies it. Runs on the writer thread, so changes never race.
    pub fn commit(&self, w: &mut WTx, relay: &Keypair, ev: &Ev, packed: &Event, a: &Actor) -> Res<Result<(Saved, Effects), String>> {
        let id = ev.tags.find("h").unwrap_or("").to_string();
        let key = self.key(&id);
        let applied = format!("{:016x}{}", ev.created_at, hex(&ev.id));
        if w.kv_get::<bool>("gapplied", &applied)?.is_some() {
            return Ok(Err("duplicate: group control event was already processed".into()));
        }
        let mut g = match (self.map.read().get(&key).cloned(), ev.kind) {
            (Some(_), CREATE) => return Ok(Err("duplicate: group already exists".into())),
            (Some(g), _) => g,
            (None, CREATE) => Group { id: id.clone(), name: id.clone(), created_at: ev.created_at, created_by: hex(&ev.pubkey), ..Default::default() },
            (None, _) => return Ok(Err(NOT_FOUND.into())),
        };
        let mut fx = Effects::default();
        let me = ev.pubkey;
        let admin = a.staff || g.is_admin(&me);
        let mut meta: Vec<u16> = vec![];
        let mut put: Vec<(Key32, Option<Vec<String>>)> = vec![];
        let mut notice: Option<(u16, Key32)> = None;
        let mut purge = false;
        macro_rules! no { ($m:expr) => { return Ok(Err($m.to_string())) }; }
        if (9000..=9020).contains(&ev.kind) && ev.kind != CREATE && !a.staff && !g.can(&me, ev.kind) {
            no!("restricted: insufficient group permissions");
        }
        if matches!(ev.kind, CREATE | EDIT) && (ev.tags.has("parent") || ev.tags.has("child")) {
            no!("invalid: subgroups are not supported");
        }
        let people = || ev.tags.iter().filter(|t| t.name() == "p");
        match ev.kind {
            CREATE => {
                if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                    no!("invalid: group id must match [a-zA-Z0-9_-]{1,64}");
                }
                let ok = a.staff || a.creation == Who::Anyone || (a.creation == Who::Members && (a.member || a.mode == AccessMode::Public));
                if !ok {
                    no!("restricted: you are not allowed to create groups on this relay");
                }
                g.apply(&ev.tags);
                put.push((me, Some(vec!["admin".into()])));
                meta.extend(META);
            }
            EDIT => {
                g.apply(&ev.tags);
                meta.push(39000);
            }
            PUT_USER => {
                for t in people() {
                    let Some(pk) = unhex::<32>(t.value()) else { no!("invalid: bad pubkey in p tag") };
                    let roles: Vec<String> = t.iter().skip(2).filter(|r| !r.is_empty()).map(Into::into).collect();
                    if !admin && (!roles.is_empty() || g.members.get(&pk).is_some_and(|r| !r.is_empty())) {
                        no!("restricted: only group admins can assign roles");
                    }
                    if let Some(r) = roles.iter().find(|r| !ROLES.iter().any(|x| x.0 == *r)) {
                        no!(format!("invalid: unknown role \"{r}\""));
                    }
                    put.push((pk, Some(roles)));
                }
                if put.is_empty() {
                    no!("invalid: put-user requires a p tag");
                }
                meta.extend([39001, 39002]);
            }
            REMOVE_USER => {
                for t in people() {
                    let Some(pk) = unhex::<32>(t.value()) else { no!("invalid: bad pubkey in p tag") };
                    if g.is_admin(&pk) && !admin {
                        no!("restricted: only group admins can remove admins");
                    }
                    put.push((pk, None));
                }
                if put.is_empty() {
                    no!("invalid: remove-user requires a p tag");
                }
                meta.extend([39001, 39002]);
            }
            DELETE_EVENT => {
                let ids: Vec<Key32> = ev.tags.values("e").filter_map(unhex).collect();
                if ids.is_empty() {
                    no!("invalid: delete-event requires an e tag");
                }
                for e in ids {
                    if let Some(evid) = w.find(&e)? {
                        if w.load(evid)?.is_some_and(|x| x.view().has_tag(b'h', &key)) {
                            w.delete_id(&e, true)?;
                        }
                    }
                }
            }
            DELETE_GROUP => {
                if !admin {
                    no!("restricted: only group admins can delete the group");
                }
                purge = true;
            }
            INVITE => {
                let c = ev.tags.find("code").unwrap_or("");
                if c.chars().count() < 6 || c.len() > 128 {
                    no!("invalid: create-invite requires a code tag of 6 to 128 characters");
                }
                let h = code_hash(c);
                if !g.invites.contains(&h) {
                    g.invites.push(h);
                }
            }
            JOIN => {
                if g.has(&me) {
                    no!("duplicate: already a member of this group");
                }
                let used = ev.tags.find("code").map(code_hash).and_then(|h| g.invites.iter().position(|i| *i == h));
                if let Some(i) = used {
                    g.invites.remove(i);
                }
                if g.closed && used.is_none() {
                    if g.hidden {
                        no!(NOT_FOUND);
                    }
                    // stored and relayed for the group's admins to act on
                    fx.pending = Some("restricted: join request pending admin approval");
                } else {
                    put.push((me, Some(vec![])));
                    notice = Some((PUT_USER, me));
                    meta.push(39002);
                }
            }
            LEAVE => {
                if !g.has(&me) {
                    no!("invalid: not a member of this group");
                }
                put.push((me, None));
                notice = Some((REMOVE_USER, me));
                meta.extend([39001, 39002]);
            }
            k => no!(format!("invalid: unsupported group moderation kind {k}")),
        }
        let saved = w.save(packed)?;
        match saved {
            Saved::New(_) => {}
            Saved::Deleted => no!("blocked: this event has been deleted"),
            _ => no!("duplicate: already have this event"),
        }
        w.kv_put("gapplied", &applied, &true)?;
        if purge {
            self.purge(w, &g)?;
            self.map.write().remove(&key);
            self.update_guard();
            return Ok(Ok((saved, fx)));
        }
        for (pk, roles) in put {
            match roles {
                Some(r) => {
                    w.kv_put("gmember", &member_key(&id, &pk), &r)?;
                    g.members.insert(pk, r);
                }
                None => {
                    w.kv_del("gmember", &member_key(&id, &pk))?;
                    g.members.remove(&pk);
                }
            }
        }
        if let Some((kind, pk)) = notice {
            let mut t = Tags::default();
            t.push(["h", &id]);
            t.push(["p", &hex(&pk)]);
            self.publish(w, relay, &mut fx, kind, now(), t, String::new())?;
        }
        if !meta.is_empty() {
            g.meta_at = now().max(g.meta_at + 1);
            for k in meta {
                let (tags, content) = metadata(&g, k);
                self.publish(w, relay, &mut fx, k, g.meta_at, tags, content)?;
            }
        }
        w.kv_put("group", &id, &g)?;
        self.map.write().insert(key, g);
        self.update_guard();
        Ok(Ok((saved, fx)))
    }

    fn publish(&self, w: &mut WTx, relay: &Keypair, fx: &mut Effects, kind: u16, at: u64, tags: Tags, content: String) -> Res<()> {
        let e = Ev::sign(relay, kind, at, tags, content);
        if let Some(p) = e.pack(self.seed) {
            if let Saved::New(n) | Saved::Replaced(n) = w.save(&p)? {
                fx.publish.push((n, p));
            }
        }
        Ok(())
    }

    fn purge(&self, w: &mut WTx, g: &Group) -> Res<()> {
        let key = self.key(&g.id);
        let fs = vec![Filter::all().with_tag(b'h', vec![key]), Filter::kinds(&META).with_authors(&[self.relay]).with_tag(b'd', vec![key])];
        // reads the last committed state: nothing newer can exist, this thread is the only writer
        let evs = w.store.query_events(fs, u32::MAX)?;
        w.warm(&evs.iter().map(|e| *e.view().id()).collect::<Vec<_>>(), &[])?;
        for e in evs {
            w.delete_id(e.view().id(), false)?;
        }
        for pk in g.members.keys() {
            w.kv_del("gmember", &member_key(&g.id, pk))?;
        }
        w.kv_del("group", &g.id)?;
        Ok(())
    }
    /// Admin deletion.
    pub fn delete(&self, w: &mut WTx, id: &str) -> Res<bool> {
        let Some(g) = self.map.read().get(&self.key(id)).cloned() else { return Ok(false) };
        self.purge(w, &g)?;
        self.map.write().remove(&self.key(id));
        self.update_guard();
        Ok(true)
    }
    /// The transaction failed after memory changed: read everything back.
    pub fn recover(&self, store: &Store) {
        self.reload(store);
    }
    /// Forgets which control events were applied once they're too old to be accepted again.
    pub fn sweep(w: &mut WTx) -> Res<()> {
        let limit = format!("{:016x}", now().saturating_sub(7200));
        let mut old = Vec::new();
        w.store.kv_scan("gapplied", None, false, |k, _| {
            if k >= limit.as_str() {
                return false;
            }
            old.push(k.to_string());
            old.len() < 10_000
        })?;
        for k in old {
            w.kv_del("gapplied", &k)?;
        }
        Ok(())
    }
}

fn metadata(g: &Group, kind: u16) -> (Tags, String) {
    let mut t = Tags::default();
    t.push(["d", &g.id]);
    let mut content = String::new();
    match kind {
        39000 => {
            t.push(["name", &g.name]);
            for (n, v) in [("about", &g.about), ("picture", &g.picture), ("banner", &g.banner)] {
                if !v.is_empty() {
                    t.push([n, v]);
                }
            }
            for (n, on) in [("private", g.private), ("closed", g.closed), ("restricted", g.restricted), ("hidden", g.hidden)] {
                if on {
                    t.push([n]);
                }
            }
            if let Some(k) = &g.supported_kinds {
                t.push(std::iter::once("supported_kinds".to_string()).chain(k.iter().map(|k| k.to_string())));
            }
        }
        39001 => {
            content = format!("admins of {}", g.id);
            for (pk, r) in g.members.iter().filter(|m| !m.1.is_empty()) {
                t.push(["p".to_string(), hex(pk)].into_iter().chain(r.iter().cloned()));
            }
        }
        39002 => {
            content = format!("members of {}", g.id);
            for pk in g.members.keys() {
                t.push(["p", &hex(pk)]);
            }
        }
        _ => {
            content = format!("roles of {}", g.id);
            for (n, d) in ROLES {
                t.push(["role", n, d]);
            }
        }
    }
    (t, content)
}

/// Encrypted messages are only delivered to the people in them.
pub fn dm_visible(e: EventRef, authed: &[Key32]) -> bool {
    match e.kind() {
        4 | 1059 | 21059 => {
            (e.kind() == 4 && authed.contains(e.pubkey())) || authed.iter().any(|a| e.has_tag(b'p', &k16(a)))
        }
        _ => true,
    }
}
