//! Everything the parts of the relay share, and the path an event takes from arrival to delivery.
use crate::config::Config;
use crate::event::{Ev, Event, EventRef, Tags, is_ephemeral};
use crate::filter::Filter;
use crate::groups::{Actor, Groups, dm_visible};
use crate::hub::{Conn, Hub};
use crate::metrics::Metrics;
use crate::plugins::{Decision, Plugins};
use crate::policy::{Policy, Verdict};
use crate::query::Pool;
use crate::settings::{AccessMode, Settings};
use crate::store::{Saved, Store};
use crate::users::{Status, Users};
use crate::util::{Key32, RateLimiter, hex, ip_bytes, now, same_relay_url};
use crate::writer::Writer;
use arc_swap::ArcSwap;
use hashbrown::HashMap;
use parking_lot::Mutex;
use secp256k1::Keypair;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SOFTWARE: &str = "https://github.com/beamhop/relay";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpRule {
    pub cidr: String,
    /// "block" or "allow"
    pub action: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub created_at: u64,
}
#[derive(Default)]
pub struct IpRules(Vec<(ipnet::IpNet, bool, String)>);
impl IpRules {
    pub fn new(rules: &[IpRule]) -> IpRules {
        IpRules(rules.iter().filter_map(|r| Some((parse_cidr(&r.cidr)?, r.action == "allow", r.reason.clone()))).collect())
    }
    pub fn allowed(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|r| r.1 && r.0.contains(&ip))
    }
    /// The block rule covering `ip`, unless an allow rule does too.
    pub fn blocked(&self, ip: IpAddr) -> Option<&str> {
        let hit = self.0.iter().find(|r| !r.1 && r.0.contains(&ip))?;
        (!self.allowed(ip)).then_some(&hit.2)
    }
}
pub fn parse_cidr(s: &str) -> Option<ipnet::IpNet> {
    let s = s.trim();
    s.parse::<ipnet::IpNet>().ok().map(|n| n.trunc()).or_else(|| s.parse::<IpAddr>().ok().map(|ip| crate::util::canonical(ip).into()))
}

/// Things the admin panel shows as they happen.
#[derive(Clone)]
pub enum Notice {
    Event { ev: Option<Event>, json: Option<Arc<str>>, reason: Option<String>, ip: Option<IpAddr> },
    Alert { level: &'static str, title: String, message: String },
    /// a NIP-56 report was stored
    Report(Key32),
}

pub struct App {
    /// what the configuration file, variables and flags say
    pub base: Config,
    /// the same with the panel's changes
    cfg: ArcSwap<Config>,
    pub store: Arc<Store>,
    pub writer: Writer,
    pub pool: Arc<Pool>,
    settings: ArcSwap<Settings>,
    policy: ArcSwap<Policy>,
    pub ip_rules: ArcSwap<IpRules>,
    pub users: Users,
    pub groups: Groups,
    pub hub: Hub,
    pub rate: RateLimiter,
    pub metrics: Metrics,
    pub plugins: Plugins,
    pub key: Keypair,
    pub pubkey: Key32,
    pub notices: tokio::sync::broadcast::Sender<Notice>,
    pub blossom: crate::blossom::Blossom,
    pub admin: crate::admin::Admin,
    pub geo: crate::geo::Geo,
    pub database: crate::database::Database,
    /// recently relayed ephemeral events, so replays aren't delivered twice
    ephemeral: Mutex<HashMap<Key32, u64>>,
    pub neg_items: AtomicUsize,
    pub stopping: AtomicBool,
    /// asks for a restart of the whole process
    pub restart: tokio::sync::Notify,
    pub rt: tokio::runtime::Handle,
}

pub enum Src<'a> {
    Conn(&'a Arc<Conn>),
    /// admin import; `bypass` skips access rules and content policies
    Import { bypass: bool },
    Plugin,
}
type Answer = Box<dyn FnOnce(bool, String) + Send>;

impl App {
    pub fn open(cfg: Config, rt: tokio::runtime::Handle) -> Result<(Arc<App>, std::thread::JoinHandle<()>), String> {
        let dir = cfg.data_dir.display().to_string();
        let err = |e: heed::Error| format!("cannot open the database in {dir}: {e}");
        let store = Arc::new(Store::open(&cfg.data_dir.join("db"), cfg.db_max_gib.clamp(1, 1 << 16) << 30).map_err(err)?);
        let settings = match store.kv_get::<serde_json::Value>("settings", "runtime") {
            Some(v) => Settings::default().patched(&v).map_err(|e| format!("stored settings are invalid: {e}"))?,
            None => Settings::default(),
        };
        let (writer, handle) = Writer::start(store.clone(), settings.search.enabled);
        let secret = match cfg.relay_secret_key.clone().or_else(|| store.kv_get("server", "secret")) {
            Some(s) => crate::util::parse_key(&s, "nsec").ok_or("relaySecretKey is not an nsec or hex key")?,
            None => {
                let k = secp256k1::SecretKey::new(&mut secp256k1::rand::rng()).secret_bytes();
                writer.run_blocking(move |w| w.kv_put("server", "secret", &hex(&k)))?;
                k
            }
        };
        crate::database::open(&store, &writer)?;
        let base = cfg;
        let cfg = crate::server::Overrides::load(&store).apply(&base).unwrap_or_else(|e| {
            crate::log::error("server", &format!("settings from the panel ignored: {e}"));
            base.clone()
        });
        crate::log::init(&cfg.log_level, cfg.log_format == "json");
        let key = Keypair::from_seckey_byte_array(secp256k1::SECP256K1, secret).map_err(|_| "relaySecretKey is not a valid key")?;
        let pubkey = key.x_only_public_key().0.serialize();
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
        let pool = Pool::start(if cfg.query_threads > 0 { cfg.query_threads } else { threads.max(2) });
        let rules: Vec<IpRule> = store.kv_list("iprule").into_iter().map(|r| r.1).collect();
        let app = App {
            users: Users::load(&store, cfg.owner_keys()?),
            groups: Groups::load(&store, pubkey),
            policy: ArcSwap::from_pointee(Policy::new(&settings.moderation)),
            settings: ArcSwap::from_pointee(settings),
            ip_rules: ArcSwap::from_pointee(IpRules::new(&rules)),
            blossom: crate::blossom::Blossom::new(&cfg, store.kv_get("server", "storage").unwrap_or_default())?,
            admin: crate::admin::Admin::new(&store, &writer)?,
            plugins: Plugins::new(&cfg, &store)?,
            geo: crate::geo::Geo::open(&cfg),
            database: Default::default(),
            hub: Hub::default(), rate: Default::default(), metrics: Metrics::new(), key, pubkey, notices: tokio::sync::broadcast::channel(256).0,
            ephemeral: Default::default(), neg_items: 0.into(), stopping: false.into(), restart: Default::default(), cfg: ArcSwap::from_pointee(cfg), base, store, writer, pool, rt,
        };
        if app.store.remote().is_some() {
            app.pool.grow(crate::database::QUERIES);
        }
        Ok((Arc::new(app), handle))
    }

    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.load_full()
    }
    pub fn set_cfg(&self, c: Config) {
        crate::log::init(&c.log_level, c.log_format == "json");
        self.blossom.set_url(&c.url());
        self.cfg.store(Arc::new(c));
    }
    pub fn settings(&self) -> arc_swap::Guard<Arc<Settings>> {
        self.settings.load()
    }
    pub async fn update_settings(&self, patch: &serde_json::Value) -> Result<Arc<Settings>, String> {
        let next = Arc::new(self.settings.load().patched(patch)?);
        let save = next.clone();
        self.writer.run(move |w| w.kv_put("settings", "runtime", &*save)).await?;
        self.policy.store(Arc::new(Policy::new(&next.moderation)));
        self.writer.search.store(next.search.enabled, Relaxed);
        self.settings.store(next.clone());
        Ok(next)
    }

    pub fn alert(&self, level: &'static str, title: &str, message: &str) {
        crate::log::warn("alert", &format!("{title}: {message}"));
        let _ = self.notices.send(Notice::Alert { level, title: title.into(), message: message.into() });
    }

    // ---------------------------------------------------------- reading

    pub fn visible(&self, e: EventRef, authed: &[Key32]) -> bool {
        dm_visible(e, authed) && self.groups.can_read(e, authed) && self.plugins.visible(e, authed)
    }
    /// Query time is budgeted per address: 15 s a minute.
    pub fn charge_query(&self, c: &Conn, d: std::time::Duration) {
        if !c.trusted {
            self.rate.charge(self.rate.key("qms", &[&ip_bytes(c.key)]), 15_000.0, 30_000.0, d.as_secs_f32() * 1000.0);
        }
    }
    /// Charges a read; None when it's allowed, otherwise the refusal.
    pub fn read_denied(&self, c: &Conn, authed: &[Key32]) -> Option<&'static str> {
        let s = self.settings();
        if (s.access.auth_for_read || s.access.mode == AccessMode::AuthRequired) && authed.is_empty() {
            return Some("auth-required: authentication is required to read from this relay");
        }
        let (limit, own) = self.read_limit(c, authed)?;
        let busy = "rate-limited: too many requests";
        if !self.rate.take(self.rate.key("req", &[&c.id.to_le_bytes()]), limit, limit.min(120.0), 1.0) {
            return Some(busy);
        }
        let ip = ip_bytes(c.key);
        if !own && !self.rate.take(self.rate.key("reqip", &[&ip]), limit * 4.0, (limit * 4.0).min(480.0), 1.0) {
            return Some(busy);
        }
        self.out_of_time(c)
    }
    /// Requests a minute, and whether that's this person's own limit; None: unlimited.
    fn read_limit(&self, c: &Conn, authed: &[Key32]) -> Option<(f32, bool)> {
        if c.trusted {
            return None;
        }
        let (mut limit, mut own) = (self.settings().limits.req_per_minute as f32, false);
        for pk in authed {
            if self.users.is_staff(pk) {
                return None;
            }
            if let Some(n) = self.users.get(pk).and_then(|u| u.rate_limit.as_ref()?.req_per_minute) {
                limit = n as f32;
                own = true;
            }
        }
        (limit != 0.0).then_some((limit, own))
    }
    /// The refusal once an address has used up its time on the query threads.
    fn out_of_time(&self, c: &Conn) -> Option<&'static str> {
        let k = self.rate.key("qms", &[&ip_bytes(c.key)]);
        (!self.rate.take(k, 15_000.0, 30_000.0, 1.0)).then_some("rate-limited: your queries take too long, narrow them")
    }
    /// Like `read_denied`, for another round of a sync that was allowed. A large one takes hundreds, so only their time counts.
    pub fn round_denied(&self, c: &Conn, authed: &[Key32]) -> Option<&'static str> {
        self.read_limit(c, authed)?;
        self.out_of_time(c)
    }

    // ---------------------------------------------------------- writing

    /// Takes an event through every check, stores it, answers through `done`, then delivers it.
    pub fn publish(self: &Arc<Self>, ev: Ev, bytes: usize, src: Src, done: Answer) {
        let ip = if let Src::Conn(c) = &src { Some(c.ip) } else { None };
        match self.admit(&ev, bytes, &src) {
            Admit::Reject(reason) => {
                self.reject(&ev, None, &reason, ip);
                done(false, reason)
            }
            Admit::Answer(m) => done(true, m.into()),
            Admit::Shadow(e, why) => {
                self.reject(&ev, Some(&e), &format!("shadow: {why}"), ip);
                done(true, String::new())
            }
            Admit::Store { packed, report, quiet, actor } => self.store_event(ev, packed, report, quiet, actor, ip, done),
        }
    }

    pub fn reject(&self, ev: &Ev, packed: Option<&Event>, reason: &str, ip: Option<IpAddr>) {
        self.metrics.rejected(Some(&ev.pubkey), reason);
        if self.notices.receiver_count() > 0 {
            let p = packed.cloned().or_else(|| ev.pack(self.store.seed));
            let _ = self.notices.send(Notice::Event { ev: p, json: None, reason: Some(reason.into()), ip });
        }
    }

    fn admit(&self, ev: &Ev, bytes: usize, src: &Src) -> Admit {
        let s = self.settings();
        let l = &s.limits;
        let bypass = matches!(src, Src::Import { bypass: true });
        let conn = if let Src::Conn(c) = src { Some(*c) } else { None };
        macro_rules! no { ($($m:tt)*) => { return Admit::Reject(format!($($m)*)) }; }
        if ev.kind == 22242 {
            no!("invalid: AUTH events must be sent in an AUTH message");
        }
        if bytes > l.max_event_bytes as usize {
            no!("invalid: event is too large (max {} bytes)", l.max_event_bytes);
        }
        if ev.tags.len() > l.max_event_tags as usize {
            no!("invalid: too many tags (max {})", l.max_event_tags);
        }
        if ev.content.len() > l.max_content_length as usize && ev.content.chars().count() > l.max_content_length as usize {
            no!("invalid: content is too long (max {})", l.max_content_length);
        }
        let t = now();
        if ev.created_at > t + l.created_at_upper_sec {
            no!("invalid: created_at is too far in the future");
        }
        if conn.is_some() && l.created_at_lower_sec > 0 && ev.created_at + l.created_at_lower_sec < t {
            no!("invalid: created_at is too far in the past");
        }
        if ev.expiration().is_some_and(|e| e <= t) {
            no!("invalid: event has expired");
        }
        // NIP-62 requests to this relay and NIP-09 deletions work whatever the author's standing
        let vanish = ev.kind == 62;
        if vanish && !ev.tags.values("relay").any(|r| r == "ALL_RELAYS" || same_relay_url(r, &self.cfg().ws_url())) {
            no!("invalid: request to vanish is not addressed to this relay");
        }
        let cleanup = vanish || ev.kind == 5;
        if conn.is_some() && !vanish && l.min_pow_difficulty > 0 {
            if let Err(m) = pow(ev, l.min_pow_difficulty) {
                return Admit::Reject(m);
            }
        }
        let user = self.users.get(&ev.pubkey);
        let mut quiet = false;
        let mut muted = false;
        if let (Some(u), false) = (&user, bypass) {
            if u.denied && !cleanup {
                no!("blocked: pubkey is not allowed on this relay");
            }
            if u.status == Status::Banned && !cleanup {
                match &u.ban_reason {
                    Some(r) if !r.is_empty() => no!("blocked: pubkey is banned ({r})"),
                    _ => no!("blocked: pubkey is banned"),
                }
            }
            muted = u.status == Status::Muted && !cleanup;
            quiet = u.denied || u.status != Status::Active;
        }
        if !vanish && self.users.vanished_at(&ev.pubkey).is_some_and(|v| ev.created_at <= v) {
            no!("blocked: pubkey has requested to vanish from this relay");
        }
        let authed = conn.map(|c| c.authed()).unwrap_or_default();
        if conn.is_some() {
            if !vanish {
                if let Some(m) = self.access_denied(&s, ev, &authed) {
                    return Admit::Reject(m.into());
                }
            }
            if ev.tags.has("-") && !authed.contains(&ev.pubkey) {
                if vanish {
                    quiet = true;
                } else if authed.is_empty() {
                    no!("auth-required: this event may only be published by its author");
                } else {
                    no!("restricted: this event may only be published by its author");
                }
            }
            if matches!(ev.kind, 6 | 16) && embeds_protected(&ev.content) {
                no!("blocked: reposts may not embed a protected event");
            }
        }
        let Some(packed) = ev.pack(self.store.seed) else { no!("invalid: bad event id or signature") };
        const DUP: &str = "duplicate: already have this event";
        if is_ephemeral(ev.kind) {
            if self.ephemeral.lock().get(&ev.id).is_some_and(|u| *u > t) {
                return Admit::Answer(DUP);
            }
        } else if self.store.has(&ev.id).unwrap_or(false) {
            return Admit::Answer(DUP);
        }
        if let Some(c) = conn {
            let ok = if vanish {
                self.rate.take(self.rate.key("vanish", &[&ip_bytes(c.key)]), 10.0, 10.0, 1.0)
            } else {
                self.event_rate_ok(ev, c, &authed, l.events_per_minute as f32, user.as_deref())
            };
            if !ok {
                no!("rate-limited: slow down, too many events");
            }
        }
        if !ev.verify_sig() {
            no!("invalid: bad event id or signature");
        }
        if muted {
            return Admit::Shadow(packed, "pubkey muted".into());
        }
        let actor = Actor {
            member: self.users.is_member(&ev.pubkey), staff: self.users.is_staff(&ev.pubkey) || bypass, untrusted: !matches!(src, Src::Import { .. }),
            creation: s.groups.creation, mode: s.access.mode,
        };
        let control = match self.groups.check(ev, &actor, s.groups.enabled) {
            Ok(c) => c,
            Err(m) => return Admit::Reject(m),
        };
        if ev.tags.has("previous") && ev.tags.has("h") {
            if let Err(m) = self.groups.check_previous(&self.store, ev) {
                return Admit::Reject(m.into());
            }
        }
        if ev.kind == crate::groups::CREATE && conn.is_some() && !actor.staff {
            if !self.rate.take(self.rate.key("newgroup", &[&ev.pubkey]), 10.0 / 60.0, 10.0, 1.0) {
                no!("rate-limited: too many groups created, try again later");
            }
        }
        if let (Some(c), crate::groups::JOIN, true) = (conn, ev.kind, ev.tags.has("code")) {
            if !self.rate.take(self.rate.key("joincode", &[&ip_bytes(c.key)]), 10.0, 10.0, 1.0) {
                no!("rate-limited: too many invite code attempts, try again later");
            }
        }
        let mut report = None;
        if !bypass && !vanish {
            let accepted = match self.plugins.write(&packed, conn.map(|c| c.ip), &authed) {
                Decision::Next => false,
                Decision::Accept => true,
                Decision::Reject(r) => return Admit::Reject(with_prefix(&r)),
                Decision::Shadow => return Admit::Shadow(packed, "plugin policy".into()),
            };
            if !accepted {
                match self.policy.load().check(ev) {
                    Verdict::Pass => {}
                    Verdict::Reject(r) => return Admit::Reject(r),
                    Verdict::Shadow(r) => return Admit::Shadow(packed, r),
                    Verdict::Report(r) => report = Some(r),
                }
            }
        }
        if vanish && (ev.content.len() > 1024 || ev.tags.len() > 64 || !matches!(self.policy.load().check(ev), Verdict::Pass | Verdict::Report(_))) {
            quiet = true;
        }
        Admit::Store { packed, report, quiet, actor: control.then_some(actor) }
    }

    fn event_rate_ok(&self, ev: &Ev, c: &Conn, authed: &[Key32], def: f32, user: Option<&crate::users::User>) -> bool {
        if c.trusted || self.users.is_staff(&ev.pubkey) {
            return true;
        }
        // anyone can re-send someone's events, so an author's own allowance is only charged on connections proven theirs
        let ip = ip_bytes(c.key);
        let key = if authed.contains(&ev.pubkey) { self.rate.key("ev", &[&ev.pubkey]) } else { self.rate.key("ev", &[&ev.pubkey, &ip]) };
        let own = user.and_then(|u| u.rate_limit.as_ref()?.events_per_minute);
        let limit = own.map_or(def, |n| n as f32);
        self.rate.take(key, limit, limit, 1.0) && (own.is_some() || self.rate.take(self.rate.key("evip", &[&ip]), def * 4.0, def * 4.0, 1.0))
    }

    fn access_denied(&self, s: &Settings, ev: &Ev, authed: &[Key32]) -> Option<&'static str> {
        const AUTH: &str = "auth-required: authentication is required to publish to this relay";
        if s.access.auth_for_write && authed.is_empty() {
            return Some(AUTH);
        }
        match s.access.mode {
            AccessMode::Public => None,
            AccessMode::AuthRequired => {
                if authed.is_empty() {
                    Some(AUTH)
                } else if authed.contains(&ev.pubkey) || matches!(ev.kind, 1059 | 21059) {
                    None
                } else {
                    Some("restricted: event author must match the authenticated pubkey")
                }
            }
            m => {
                if self.users.is_member(&ev.pubkey) {
                    return None;
                }
                let inbox = s.access.allow_inbound_to_members && matches!(ev.kind, 1 | 4 | 6 | 7 | 16 | 1059 | 1111 | 9735);
                if inbox && ev.tags.values("p").take(20).filter_map(crate::util::unhex).any(|p| self.users.is_member(&p)) {
                    return None;
                }
                Some(if m == AccessMode::Invite {
                    "restricted: this relay is invite-only; redeem an invite code first"
                } else {
                    "restricted: you are not a member of this relay"
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn store_event(self: &Arc<Self>, ev: Ev, packed: Event, report: Option<String>, quiet: bool, actor: Option<Actor>, ip: Option<IpAddr>, done: Answer) {
        let app = self.clone();
        if is_ephemeral(ev.kind) {
            let t = now();
            let mut seen = self.ephemeral.lock();
            if seen.len() > 50_000 {
                seen.retain(|_, u| *u > t);
            }
            if seen.len() <= 50_000 && seen.insert(ev.id, t + 300).is_some_and(|u| u > t) {
                return done(true, "duplicate: already have this event".into());
            }
            drop(seen);
            done(true, String::new());
            self.accepted(u64::MAX, &packed, ip);
            return;
        }
        let finish = move |app: &Arc<App>, r: Result<Saved, String>, packed: &Event, ev: &Ev, pending: Option<&'static str>| match r {
            Ok(Saved::New(n) | Saved::Replaced(n)) => {
                match pending {
                    Some(p) => done(false, p.into()),
                    None => done(true, String::new()),
                }
                app.accepted(n, packed, ip);
                app.after(ev, packed, report);
            }
            Ok(Saved::Duplicate) => done(true, "duplicate: already have this event".into()),
            Ok(Saved::Stale) => done(true, "duplicate: a newer version of this event exists".into()),
            Ok(Saved::Deleted) => {
                app.reject(ev, Some(packed), "blocked: this event has been deleted", ip);
                done(false, "blocked: this event has been deleted".into())
            }
            Err(m) => {
                app.reject(ev, Some(packed), &m, ip);
                done(false, m)
            }
        };
        const FAILED: &str = "error: could not store the event, try again";
        if let Some(actor) = actor {
            let slot = Arc::new(Mutex::new(None));
            let (put, a, e, p) = (slot.clone(), app.clone(), ev.clone(), packed.clone());
            self.writer.submit(
                move |w| {
                    *put.lock() = Some(a.groups.commit(w, &a.key, &e, &p, &actor)?);
                    Ok(())
                },
                move |ok| {
                    if !ok {
                        app.groups.recover(&app.store);
                        return finish(&app, Err(FAILED.into()), &packed, &ev, None);
                    }
                    match slot.lock().take() {
                        Some(Ok((s, fx))) => {
                            finish(&app, Ok(s), &packed, &ev, fx.pending);
                            fx.publish.iter().for_each(|(n, e)| app.deliver(*n, e));
                        }
                        Some(Err(m)) => finish(&app, Err(m), &packed, &ev, None),
                        None => finish(&app, Err(FAILED.into()), &packed, &ev, None),
                    }
                },
            );
            return;
        }
        if ev.kind == 5 || ev.kind == 62 {
            let known = ev.kind == 5 || self.users.get(&ev.pubkey).is_some()
                || self.store.query_events(vec![Filter::all().with_authors(&[ev.pubkey])], 1).is_ok_and(|v| !v.is_empty());
            if ev.kind == 62 && known {
                self.users.set_vanished(ev.pubkey, ev.created_at.max(self.users.vanished_at(&ev.pubkey).unwrap_or(0)));
            }
            let slot = Arc::new(Mutex::new(None));
            let (put, e, p) = (slot.clone(), ev.clone(), packed.clone());
            self.writer.submit(
                move |w| {
                    if e.kind == 5 {
                        w.apply_deletion(&e)?;
                    } else if known {
                        w.kv_put("vanish", &hex(&e.pubkey), &e.created_at)?;
                    }
                    let keep = !quiet && known;
                    *put.lock() = Some(if keep { Some(w.save(&p)?) } else { None });
                    Ok(())
                },
                move |ok| {
                    let r = slot.lock().take().filter(|_| ok);
                    match r {
                        Some(Some(s)) => finish(&app, Ok(s), &packed, &ev, None),
                        // took effect, but isn't kept or relayed
                        Some(None) => finish(&app, Ok(Saved::Duplicate), &packed, &ev, None),
                        None => return finish(&app, Err(FAILED.into()), &packed, &ev, None),
                    }
                    if ev.kind == 62 && known {
                        let a = app.clone();
                        app.rt.spawn(async move { a.vanish(ev.pubkey, ev.created_at).await });
                    }
                },
            );
            return;
        }
        self.writer.save(packed, move |r, packed| {
            // a vanish request may have been processed while this event was on its way
            if let Ok(Saved::New(_) | Saved::Replaced(_)) = r {
                if app.users.vanished_at(&ev.pubkey).is_some_and(|v| ev.created_at <= v) {
                    let id = ev.id;
                    app.writer.submit(move |w| w.delete_id(&id, false).map(|_| ()), |_| {});
                    return finish(&app, Err("blocked: pubkey has requested to vanish from this relay".into()), &packed, &ev, None);
                }
            }
            finish(&app, r, &packed, &ev, None)
        });
    }

    async fn vanish(self: Arc<Self>, pk: Key32, until: u64) {
        let own = Filter { until, ..Filter::all().with_authors(&[pk]) };
        let n = self.purge(vec![own], false, |e| e.kind() != 62).await;
        let wraps = Filter { until, ..Filter::kinds(&[1059]).with_tag(b'p', vec![crate::event::k16(&pk)]) };
        let m = self.purge(vec![wraps], true, |_| true).await;
        crate::log::info("relay", &format!("request to vanish by {}: {} events deleted", hex(&pk), n + m));
    }

    /// Deletes everything matching, in batches that let other writes through. Returns how many.
    pub async fn purge(self: &Arc<Self>, filters: Vec<Filter>, tombstone: bool, keep_if_false: impl Fn(EventRef) -> bool + Send + Sync + 'static) -> usize {
        let pick = Arc::new(keep_if_false);
        let mut total = 0;
        let mut until = u64::MAX;
        loop {
            let (store, fs, pick) = (self.store.clone(), filters.clone(), pick.clone());
            let page = self.pool.call(move || {
                let fs = fs.into_iter().map(|f| Filter { until: f.until.min(until), limit: None, ..f }).collect();
                let mut ids = Vec::new();
                let (mut n, mut oldest, mut newest) = (0u32, u64::MAX, 0);
                let _ = store.query(fs, 2000, |e| {
                    n += 1;
                    oldest = oldest.min(e.created_at());
                    newest = newest.max(e.created_at());
                    if pick(e) {
                        ids.push(*e.id());
                    }
                });
                (ids, n, oldest, newest)
            });
            let Some((ids, n, oldest, newest)) = page.await else { return total };
            if n == 0 {
                return total;
            }
            let count = ids.len();
            if count > 0 {
                let r = self.writer.run(move |w| {
                    w.warm(&ids, &[])?;
                    for id in &ids {
                        w.delete_id(id, tombstone)?;
                    }
                    Ok(())
                });
                if r.await.is_err() {
                    return total;
                }
            }
            total += count;
            // the deleted ones are gone from the next page; step past kept ones
            until = if count > 0 && oldest == newest { oldest } else if oldest == newest || count == 0 { oldest.saturating_sub(1) } else { oldest };
            if until == 0 && count == 0 {
                return total;
            }
        }
    }

    fn accepted(&self, evid: u64, e: &Event, ip: Option<IpAddr>) {
        self.metrics.accepted(e.view(), ip.and_then(|ip| self.geo.key(ip)));
        if evid != u64::MAX {
            self.users.touch(e.view().pubkey());
        }
        self.deliver(evid, e);
        if self.notices.receiver_count() > 0 {
            let _ = self.notices.send(Notice::Event { ev: Some(e.clone()), json: None, reason: None, ip });
        }
    }
    pub fn deliver(&self, evid: u64, e: &Event) {
        let v = e.view();
        let open = !matches!(v.kind(), 4 | 1059 | 21059 | 9009) && !self.plugins.filters_reads() && !self.groups.is_guarded();
        self.hub.deliver(e, evid, |c| open || self.visible(v, &c.authed.read()));
    }

    /// Follow-up work once an event is stored.
    fn after(self: &Arc<Self>, ev: &Ev, packed: &Event, flagged: Option<String>) {
        if ev.kind == 1984 {
            let _ = self.notices.send(Notice::Report(ev.id));
            self.maybe_auto_ban(ev);
        }
        if let Some(why) = flagged {
            self.alert("warning", "Content flagged by word filter", &format!("{why} matched event {} (kind {}) by {}", hex(&ev.id), ev.kind, hex(&ev.pubkey)));
            // reports are public: none for content that isn't
            if !matches!(ev.kind, 4 | 1059) && !self.groups.is_secret(packed.view()) {
                let mut t = Tags::default();
                t.push(["e", &hex(&ev.id), "other"]);
                t.push(["p", &hex(&ev.pubkey), "other"]);
                let r = Ev::sign(&self.key, 1984, now(), t, format!("{why} matched this event (kind {})", ev.kind));
                if let Some(p) = r.pack(self.store.seed) {
                    let app = self.clone();
                    self.writer.save(p, move |s, _| {
                        if let Ok(Saved::New(_)) = s {
                            let _ = app.notices.send(Notice::Report(r.id));
                        }
                    });
                }
            }
        }
        self.plugins.stored(packed);
    }

    /// NIP-56: ban a pubkey once enough different members reported it.
    fn maybe_auto_ban(self: &Arc<Self>, report: &Ev) {
        let need = self.settings().moderation.auto_ban_report_threshold as usize;
        let Some(target) = report.tags.values("p").next().and_then(crate::util::unhex::<32>) else { return };
        if need == 0 || !self.users.is_member(&report.pubkey) || self.users.is_staff(&target) || target == self.pubkey {
            return;
        }
        let app = self.clone();
        self.pool.run(move || {
            let mut who = std::collections::HashSet::new();
            let f = Filter::kinds(&[1984]).with_tag(b'p', vec![crate::event::k16(&target)]);
            let _ = app.store.query(vec![f], 5000, |e| {
                if app.users.is_member(e.pubkey()) {
                    who.insert(*e.pubkey());
                }
            });
            if who.len() < need || app.users.get(&target).is_some_and(|u| u.status == Status::Banned) {
                return;
            }
            let u = app.users.edit(&target, |u| {
                u.status = Status::Banned;
                u.ban_reason = Some(format!("auto-banned after {} reports", who.len()));
            });
            app.writer.submit(move |w| crate::users::persist(w, &target, &u), |_| {});
            app.hub.disconnect("blocked: pubkey is banned", |c| c.authed.read().contains(&target));
            app.alert("warning", "User auto-banned", &format!("{} was banned after {} reports", hex(&target), who.len()));
        });
    }
}

enum Admit {
    Reject(String),
    /// nothing to do, answered with OK true
    Answer(&'static str),
    Shadow(Event, String),
    Store { packed: Event, report: Option<String>, quiet: bool, actor: Option<Actor> },
}

fn with_prefix(r: &str) -> String {
    let known = ["invalid", "pow", "duplicate", "blocked", "rate-limited", "auth-required", "restricted", "error", "mute"];
    match r.split_once(':') {
        Some((p, _)) if known.contains(&p) => r.into(),
        _ => format!("blocked: {r}"),
    }
}

/// NIP-70: "If a repost of a protected event embeds the event anyway, relays SHOULD summarily reject it."
fn embeds_protected(content: &str) -> bool {
    content.starts_with('{') && Ev::parse(content).is_ok_and(|e| e.tags.has("-"))
}

/// NIP-13
fn pow(ev: &Ev, need: u32) -> Result<(), String> {
    let mut bits = 0;
    for b in ev.id {
        bits += b.leading_zeros();
        if b != 0 {
            break;
        }
    }
    if bits < need {
        return Err(format!("pow: difficulty {bits} is less than {need}"));
    }
    let target = ev.tags.iter().find(|t| t.name() == "nonce").and_then(|t| t.get(2)).and_then(|v| v.parse::<u32>().ok());
    match target {
        Some(t) if t < need => Err(format!("pow: committed target difficulty {t} is less than {need}")),
        None => Err("pow: missing nonce tag with a committed target difficulty".into()),
        _ => Ok(()),
    }
}
