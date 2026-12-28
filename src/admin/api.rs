//! REST routes under /admin/api.
use super::*;
use crate::app::{IpRule, IpRules, Src, VERSION, parse_cidr};
use crate::event::{Ev, EventRef, k16};
use crate::filter::Filter;
use crate::http::Invite;
use crate::metrics::{Hour, Minute};
use crate::store::{Budget, Cursor, Emit, Slice, decode_seen};
use crate::users::{RateOverride, Status, User};
use crate::util::{now, npub, parse_pubkey, unhex};
use bytes::Bytes;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use std::time::{Duration, Instant};

pub async fn handle(app: &Arc<App>, r: &mut Req, path: &str) -> R<Resp> {
    if path == "events/import" && r.method == Method::POST {
        return import(app, r).await;
    }
    if let Some(x) = server::files(app, r, path).await {
        return x;
    }
    let body = r.read(4 << 20).await.map_err(|_| E(413, "the body is too large".into(), Some("validation")))?;
    let v: Value = if body.is_empty() { Value::Null } else { serde_json::from_slice(&body).map_err(|_| bad("the body must be JSON"))? };
    let public = path.starts_with("auth/") && !matches!(path, "auth/me");
    if public {
        if r.method != Method::GET {
            // logins included: another site must not be able to submit them
            auth::identify(app, r, &body)?;
        }
        if let Some(x) = auth::public(app, r, path, &v).await {
            return x;
        }
    }
    let me = auth::identify(app, r, &body)?.ok_or_else(|| E(401, "sign in first".into(), Some("unauthorized")))?;
    if let Some(x) = auth::own(app, &me, r.method.as_str(), path, &v).await {
        return x.map(|v| json_reply(200, &v));
    }
    let parts: Vec<String> = path.split('/').map(crate::http::unescape).collect();
    let p: Vec<&str> = parts.iter().map(String::as_str).collect();
    let m = r.method.as_str();
    match (m, &p[..]) {
        ("GET", ["stream"]) => return stream::open(app, me, r),
        ("GET", ["events", "export"]) => return export(app, &me, r),
        ("GET", ["media", sha, "raw"]) => {
            me.need("media.view")?;
            let b = &app.blossom;
            return Ok(b.raw(app, sha, r).await);
        }
        _ => {}
    }
    let out = dispatch(app, &me, r, &p, &v).await?;
    let created = m == "POST" && matches!(p[..], ["users"] | ["invites"] | ["ip-rules"]);
    Ok(json_reply(if created { 201 } else { 200 }, &out))
}

/// Everything that takes and returns JSON; also what agents use.
pub async fn dispatch(app: &Arc<App>, me: &Me, r: &Req, p: &[&str], v: &Value) -> R {
    let m = r.method.as_str();
    match p[0] {
        "users" | "admins" => users(app, me, r, m, p, v).await,
        "events" => events(app, me, r, m, p, v).await,
        "reports" => reports::handle(app, me, r, m, p, v).await,
        "media" => media(app, me, r, m, p, v).await,
        "push" => push::handle(app, me, m, p, v).await,
        "plugins" => plugins(app, me, m, p, v).await,
        "storage" => server::storage(app, me, m, p, v).await,
        "database" => server::database(app, me, m, p, v).await,
        "server" => server::handle(app, me, m, p, v).await,
        "metrics" => metrics(app, me, r, m, p).await,
        "agents" => agents::handle(app, me, r, m, p, v).await,
        _ => misc(app, me, r, m, p, v).await,
    }
}

pub fn no_route() -> E {
    missing("no such route")
}
pub fn pubkey(s: &str) -> R<Key32> {
    parse_pubkey(s).ok_or_else(|| bad("not an npub or hex public key"))
}
fn page(r: &Req, def: usize, max: usize) -> (usize, usize) {
    (r.param_as::<usize>("limit").unwrap_or(def).clamp(1, max), r.param_as::<usize>("offset").unwrap_or(0))
}

// ------------------------------------------------------------------ users

fn user_view(app: &App, pk: &Key32, u: &User, seen: (u64, u64, u64)) -> Value {
    let mut v = serde_json::to_value(u).unwrap();
    v["pubkey"] = hex(pk).into();
    v["role"] = app.users.role(pk).map(role_name).into();
    v["firstSeenAt"] = seen.0.into();
    v["lastSeenAt"] = seen.1.into();
    v["eventCount"] = seen.2.into();
    if let Some(p) = profile(app, pk) {
        v["profile"] = p;
    }
    v
}
fn one_user(app: &App, pk: &Key32) -> Value {
    let u = app.users.get(pk).unwrap_or_default();
    let seen = app.store.read().ok().and_then(|t| app.store.seen(&t, pk)).unwrap_or_default();
    user_view(app, pk, &u, seen)
}
/// Changes a user record in memory and on disk.
pub async fn change(app: &App, pk: &Key32, f: impl FnOnce(&mut User)) -> R<Arc<User>> {
    let u = app.users.edit(pk, f);
    let (k, save) = (*pk, u.clone());
    app.writer.run(move |w| crate::users::persist(w, &k, &save)).await?;
    Ok(u)
}
/// Bans someone and ends their connections; they also leave the allow list, or an unban would let them straight back in.
pub async fn ban(app: &App, pk: &Key32, reason: Option<String>) -> R<usize> {
    change(app, pk, |u| {
        u.status = Status::Banned;
        u.ban_reason = reason;
        u.allowed = false;
        u.allow_reason = None;
    }).await?;
    Ok(app.hub.disconnect("blocked: pubkey is banned", |c| c.authed.read().contains(pk)))
}
pub async fn delete_events_of(app: &Arc<App>, pk: &Key32) -> usize {
    app.purge(vec![Filter::all().with_authors(&[*pk])], false, |_| true).await
}
async fn delete_user(app: &Arc<App>, me: &Me, pk: &Key32) -> R {
    me.outranks(app, pk)?;
    if app.users.role(pk).is_some() {
        me.need("admins.manage")?;
    }
    auth::forget_logins(app, *pk).await?;
    let k = *pk;
    app.users.drop(pk);
    app.writer.run(move |w| {
        w.kv_del("user", &hex(&k))?;
        w.forget(&k)
    }).await?;
    let disconnected = app.hub.disconnect("blocked: account removed", |c| c.authed.read().contains(pk));
    let events = delete_events_of(app, pk).await;
    let media = app.blossom.remove_owner(app, pk).await?;
    Ok(json!({ "deletedEvents": events, "deletedMedia": media, "disconnected": disconnected }))
}

struct Row(Key32, Arc<User>, (u64, u64, u64));
fn list_users(app: &App, r: &Req) -> R {
    let (limit, offset) = page(r, 50, 500);
    let q = r.param("search").map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let (status, role, tag, allowed) = (r.param("status"), r.param("role"), r.param("tag"), r.param_as::<bool>("allowed"));
    let sort = r.param("sort").unwrap_or_default();
    let mut named = std::collections::HashSet::new();
    if let Some(q) = &q {
        named.extend(parse_pubkey(q));
        let t = app.store.read()?;
        let f = Filter { search: Some(crate::search::query_terms(q).into()), ..Filter::kinds(&[0]) };
        crate::search::search(&app.store, &t, &f, 500, Instant::now() + Duration::from_millis(500), |_| true, |e| {
            named.insert(*e.pubkey());
            Emit::Sent
        })?;
    }
    let keep = |pk: &Key32, u: &User| {
        status.as_ref().is_none_or(|s| serde_json::to_value(u.status).unwrap() == *s)
            && role.as_ref().is_none_or(|x| app.users.role(pk).map(role_name) == Some(x))
            && tag.as_ref().is_none_or(|t| u.tags.contains(t))
            && allowed.is_none_or(|a| u.allowed == a)
            && q.as_ref().is_none_or(|q| {
                named.contains(pk) || hex(pk).starts_with(q.as_str()) || u.notes.to_lowercase().contains(q.as_str())
                    || u.nip05_name.as_deref().is_some_and(|n| n.contains(q.as_str())) || u.tags.iter().any(|t| t.to_lowercase().contains(q.as_str()))
            })
    };
    let mut known: HashMap<Key32, Arc<User>> = app.users.all().into_iter().collect();
    for o in app.users.owners() {
        known.entry(*o).or_default();
    }
    let none = Arc::new(User::default());
    let mut rows = Vec::new();
    let t = app.store.read()?;
    for e in app.store.seen.iter(&t.t)? {
        let (k, b) = e?;
        let Ok(pk) = Key32::try_from(k) else { continue };
        let u = known.remove(&pk).unwrap_or_else(|| none.clone());
        if keep(&pk, &u) {
            rows.push(Row(pk, u, decode_seen(b)));
        }
    }
    rows.extend(known.into_iter().filter(|(k, u)| keep(k, u)).map(|(k, u)| {
        let at = u.created_at;
        Row(k, u, (at, 0, 0))
    }));
    rows.sort_by_key(|r| std::cmp::Reverse((match sort.as_str() { "firstSeen" => r.2.0, "eventCount" => r.2.2, _ => r.2.1 }, r.0)));
    let total = rows.len();
    let items: Vec<_> = rows.iter().skip(offset).take(limit).map(|r| user_view(app, &r.0, &r.1, r.2)).collect();
    Ok(json!({ "items": items, "total": total }))
}

fn text(v: &Value, name: &str, max: usize) -> R<Option<String>> {
    match &v[name] {
        Value::Null => Ok(None),
        Value::String(s) if s.chars().count() <= max => Ok(Some(s.clone())),
        _ => Err(bad(format!("{name} must be text of at most {max} characters"))),
    }
}
fn tags(v: &Value) -> R<Option<Vec<String>>> {
    match v {
        Value::Null => Ok(None),
        _ => {
            let t: Vec<String> = serde_json::from_value(v.clone()).map_err(|_| bad("tags must be a list of texts"))?;
            let mut t: Vec<String> = t.into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
            t.dedup();
            if t.len() > 50 || t.iter().any(|t| t.chars().count() > 64) { Err(bad("at most 50 tags of 64 characters")) } else { Ok(Some(t)) }
        }
    }
}
async fn patch_user(app: &App, me: &Me, pk: &Key32, v: &Value) -> R {
    if *pk == me.pk {
        if me.role != Role::Owner && ["rateLimit", "blossomQuota", "allowed", "denied"].iter().any(|k| v.get(k).is_some()) {
            return Err(forbidden("you can't change your own limits or access", "forbidden_target"));
        }
    } else {
        me.outranks(app, pk)?;
    }
    if *pk == me.pk && v["denied"] == true {
        return Err(forbidden("you can't deny yourself", "forbidden_target"));
    }
    let notes = text(v, "notes", 10_000)?;
    let tags = tags(&v["tags"])?;
    let rate: Option<Option<RateOverride>> = v.get("rateLimit").map(|x| serde_json::from_value(x.clone())).transpose().map_err(|_| bad("bad rateLimit"))?;
    let quota: Option<Option<u64>> = v.get("blossomQuota").map(|x| serde_json::from_value(x.clone())).transpose().map_err(|_| bad("bad blossomQuota"))?;
    let name: Option<Option<String>> = v.get("nip05Name").map(|x| serde_json::from_value(x.clone())).transpose().map_err(|_| bad("bad nip05Name"))?;
    let name = name.map(|n| n.map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()));
    if let Some(Some(n)) = &name {
        if n.len() > 64 || !n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b)) || n == "_" {
            return Err(bad("a NIP-05 name can use a-z, 0-9, - _ and ."));
        }
        if app.users.by_nip05(n).is_some_and(|o| o != *pk) {
            return Err(E(409, "this NIP-05 name is taken".into(), Some("conflict")));
        }
    }
    let flag = |k: &str| v.get(k).map(|b| b.as_bool().ok_or_else(|| bad(format!("{k} must be true or false")))).transpose();
    let (allowed, denied) = (flag("allowed")?, flag("denied")?);
    change(app, pk, |u| {
        if let Some(x) = notes { u.notes = x }
        if let Some(x) = tags { u.tags = x }
        if let Some(x) = rate { u.rate_limit = x.filter(|r| r.events_per_minute.is_some() || r.req_per_minute.is_some()) }
        if let Some(x) = quota { u.blossom_quota = x }
        if let Some(x) = name { u.nip05_name = x }
        if let Some(x) = allowed { u.allowed = x }
        if let Some(x) = denied { u.denied = x }
    }).await?;
    Ok(one_user(app, pk))
}

async fn users(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    if m == "GET" {
        let _ = crate::jobs::flush_seen(app).await;
    }
    match (m, p) {
        ("GET", ["users"]) => {
            me.need("users.view")?;
            tokio::task::block_in_place(|| list_users(app, r))
        }
        ("GET", ["admins"]) => {
            me.need("users.view")?;
            let mut v: Vec<(Role, Key32)> = app.users.all().iter().filter_map(|(k, _)| Some((app.users.role(k)?, *k))).collect();
            v.extend(app.users.owners().iter().map(|o| (Role::Owner, *o)));
            v.sort_by(|a, b| b.cmp(a));
            v.dedup();
            Ok(json!({ "items": v.iter().map(|x| {
                let mut u = one_user(app, &x.1);
                // set in the configuration file, so not changeable here
                u["configured"] = app.users.owners().contains(&x.1).into();
                u
            }).collect::<Vec<_>>() }))
        }
        ("POST", ["users"]) => {
            me.need("users.edit")?;
            let pk = pubkey(v["pubkey"].as_str().unwrap_or(""))?;
            let out = patch_user(app, me, &pk, v).await?;
            log(app, me, "user.create", Some(&hex(&pk)), v.clone());
            Ok(out)
        }
        ("POST", ["users", "bulk"]) => bulk(app, me, v).await,
        (_, ["users", k, rest @ ..]) => {
            let pk = pubkey(k)?;
            let id = hex(&pk);
            match (m, rest) {
                ("GET", []) => {
                    me.need("users.view")?;
                    let mut u = one_user(app, &pk);
                    let kinds = app.store.author_kinds(&pk)?;
                    let end = Instant::now() + Duration::from_secs(2);
                    let n = |f: Filter| app.store.count(&[f], None, end).ok().flatten().unwrap_or(0);
                    let (blobs, bytes) = app.blossom.usage(app, &pk);
                    u["npub"] = npub(&pk).into();
                    u["stats"] = json!({
                        "eventCount": kinds.iter().map(|k| k.1).sum::<u64>(), "kinds": kinds.iter().map(|k| json!({ "kind": k.0, "count": k.1 })).collect::<Vec<_>>(),
                        "blobCount": blobs, "blobBytes": bytes, "reportsAgainst": n(Filter::kinds(&[1984]).with_tag(b'p', vec![k16(&pk)])),
                        "reportsFiled": n(Filter::kinds(&[1984]).with_authors(&[pk])),
                    });
                    Ok(u)
                }
                ("PATCH", []) => {
                    me.need("users.edit")?;
                    let u = patch_user(app, me, &pk, v).await?;
                    log(app, me, "user.update", Some(&id), v.clone());
                    Ok(u)
                }
                ("DELETE", []) => {
                    me.need("users.delete")?;
                    let out = delete_user(app, me, &pk).await?;
                    log(app, me, "user.delete", Some(&id), out.clone());
                    Ok(out)
                }
                ("POST", ["ban"]) => {
                    me.need("users.ban")?;
                    me.outranks(app, &pk)?;
                    let (ev, md) = (v["deleteEvents"] == true, v["deleteMedia"] == true);
                    if ev { me.need("content.delete")? }
                    if md { me.need("media.moderate")? }
                    let gone = ban(app, &pk, text(v, "reason", 1000)?.filter(|r| !r.is_empty())).await?;
                    let events = if ev { delete_events_of(app, &pk).await } else { 0 };
                    let media = if md { app.blossom.remove_owner(app, &pk).await? } else { 0 };
                    log(app, me, "user.ban", Some(&id), json!({ "reason": v["reason"], "disconnected": gone, "deletedEvents": events, "deletedMedia": media }));
                    Ok(one_user(app, &pk))
                }
                ("POST", [what @ ("unban" | "mute" | "unmute")]) => {
                    me.need("users.ban")?;
                    me.outranks(app, &pk)?;
                    set_status(app, &pk, what).await?;
                    log(app, me, &format!("user.{what}"), Some(&id), json!({}));
                    Ok(one_user(app, &pk))
                }
                ("PUT", ["role"]) => {
                    me.need("admins.manage")?;
                    let role: Option<Role> = serde_json::from_value(v["role"].clone()).map_err(|_| bad("role must be owner, admin, moderator, viewer or null"))?;
                    if app.users.owners().contains(&pk) {
                        return Err(forbidden("this owner is set in the configuration file", "config_owner"));
                    }
                    let was = app.users.role(&pk);
                    let owners = app.users.owners().len() + app.users.all().iter().filter(|u| u.1.role == Some(Role::Owner) && u.0 != pk).count();
                    if was == Some(Role::Owner) && role != Some(Role::Owner) && owners == 0 {
                        return Err(E(409, "a relay needs at least one owner".into(), Some("last_owner")));
                    }
                    change(app, &pk, |u| {
                        u.role = role;
                        u.mcp &= role.is_some();
                    }).await?;
                    if role.is_none() {
                        auth::forget_logins(app, pk).await?;
                    }
                    log(app, me, "user.role", Some(&id), json!({ "from": was.map(role_name), "to": role.map(role_name) }));
                    Ok(one_user(app, &pk))
                }
                ("PUT", ["mcp"]) => {
                    let on = v["enabled"].as_bool().ok_or_else(|| bad("enabled must be true or false"))?;
                    agents::allow(app, me, &pk, on).await?;
                    Ok(one_user(app, &pk))
                }
                ("GET", ["events"]) => {
                    me.need("users.view")?;
                    me.need("content.view")?;
                    let mut f = Filter::all().with_authors(&[pk]);
                    if let Some(k) = r.param("kinds") {
                        let mut k: Vec<u16> = k.split(',').filter_map(|k| k.parse().ok()).collect();
                        k.sort_unstable();
                        f.kinds = Some(k.into());
                    }
                    f.until = r.param_as("until").unwrap_or(u64::MAX);
                    let v = app.store.query_events(vec![f], page(r, 50, 500).0 as u32)?;
                    let eyes = me.eyes();
                    Ok(json!({ "items": v.iter().filter(|e| eyes.see(app, e.view())).map(|e| raw(e.view())).collect::<Vec<_>>() }))
                }
                _ => Err(no_route()),
            }
        }
        _ => Err(no_route()),
    }
}
async fn set_status(app: &App, pk: &Key32, what: &str) -> R<()> {
    change(app, pk, |u| match what {
        "mute" => u.status = Status::Muted,
        "unban" if u.status == Status::Banned => {
            u.status = Status::Active;
            u.ban_reason = None;
        }
        "unmute" if u.status == Status::Muted => u.status = Status::Active,
        _ => {}
    }).await.map(|_| ())
}

async fn bulk(app: &Arc<App>, me: &Me, v: &Value) -> R {
    let action = v["action"].as_str().unwrap_or("");
    me.need(match action {
        "ban" | "unban" | "mute" | "unmute" => "users.ban",
        "allow" | "disallow" | "deny" | "undeny" | "add-tag" | "remove-tag" => "users.edit",
        "delete-events" => "content.delete",
        "delete" => "users.delete",
        _ => return Err(bad("unknown action")),
    })?;
    let list = v["pubkeys"].as_array().filter(|a| !a.is_empty() && a.len() <= 1000).ok_or_else(|| bad("pubkeys must list 1 to 1000 keys"))?;
    let tag = v["tag"].as_str().map(str::trim).filter(|t| !t.is_empty() && t.len() <= 64).map(String::from);
    if action.ends_with("-tag") && tag.is_none() {
        return Err(bad("tag required"));
    }
    let reason = text(v, "reason", 1000)?;
    let t0 = Instant::now();
    let (mut ok, mut failed, mut remaining) = (vec![], vec![], vec![]);
    for (i, k) in list.iter().enumerate() {
        if t0.elapsed() > Duration::from_secs(20) {
            remaining = list[i..].to_vec();
            break;
        }
        let one = async {
            let pk = pubkey(k.as_str().unwrap_or(""))?;
            match action {
                "delete-events" => {
                    me.may_delete_from(app, &pk)?;
                    delete_events_of(app, &pk).await;
                }
                "delete" => {
                    delete_user(app, me, &pk).await?;
                }
                _ => {
                    if pk != me.pk || me.role != Role::Owner || !matches!(action, "allow" | "disallow" | "add-tag" | "remove-tag") {
                        me.outranks(app, &pk)?;
                    }
                    match action {
                        "ban" => {
                            ban(app, &pk, reason.clone()).await?;
                        }
                        "unban" | "mute" | "unmute" => set_status(app, &pk, action).await?,
                        _ => {
                            let tag = tag.clone().unwrap_or_default();
                            change(app, &pk, |u| match action {
                                "allow" | "disallow" => u.allowed = action == "allow",
                                "deny" | "undeny" => u.denied = action == "deny",
                                "add-tag" if !u.tags.contains(&tag) => u.tags.push(tag),
                                "remove-tag" => u.tags.retain(|t| *t != tag),
                                _ => {}
                            }).await?;
                        }
                    }
                }
            }
            Ok::<_, E>(hex(&pk))
        };
        match one.await {
            Ok(k) => ok.push(k),
            Err(e) => failed.push(json!({ "pubkey": k, "error": e.1 })),
        }
    }
    log(app, me, &format!("user.bulk.{action}"), None, json!({ "pubkeys": ok, "failed": failed, "remaining": remaining, "reason": v["reason"], "tag": v["tag"] }));
    let mut o = json!({ "ok": ok.len(), "failed": failed });
    if !remaining.is_empty() {
        o["remaining"] = remaining.into();
    }
    Ok(o)
}

// ------------------------------------------------------------------ events

pub fn raw(e: EventRef) -> Value {
    serde_json::from_slice(e.json()).unwrap_or(Value::Null)
}
pub fn filters(app: &App, v: &Value) -> R<Vec<Filter>> {
    let a = v.as_array().filter(|a| !a.is_empty() && a.len() <= 20).ok_or_else(|| bad("filters must list 1 to 20 filters"))?;
    a.iter().map(|f| Filter::parse(f, app.store.seed).map_err(bad)).collect()
}
fn event_view(app: &App, e: EventRef) -> Value {
    let end = Instant::now() + Duration::from_millis(200);
    let reports = app.store.count(&[Filter::kinds(&[1984]).with_tag(b'e', vec![k16(e.id())])], None, end).ok().flatten().unwrap_or(0);
    json!({ "event": raw(e), "author": profile(app, e.pubkey()), "reports": reports })
}
fn event_id(s: &str) -> R<Key32> {
    unhex(s).ok_or_else(|| bad("not an event id"))
}

pub async fn delete_event(app: &App, me: &Me, id: &Key32) -> R<bool> {
    let Some(e) = app.store.get(id)? else { return Ok(false) };
    me.may_delete_from(app, e.view().pubkey())?;
    let id = *id;
    Ok(app.writer.run(move |w| w.delete_id(&id, false)).await?)
}

async fn events(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    match (m, p) {
        ("POST", ["events", "query"]) => {
            me.need("content.view")?;
            let limit = v["limit"].as_u64().unwrap_or(100).clamp(1, 500) as u32;
            let fs = filters(app, &v["filters"])?;
            let (a, eyes) = (app.clone(), me.eyes());
            app.pool.call(move || -> R {
                let mut out = vec![];
                let (search, plain): (Vec<_>, Vec<_>) = fs.into_iter().partition(|f| f.search.as_ref().is_some_and(|s| !s.is_empty()));
                let t = a.store.read()?;
                for f in search {
                    let n = f.limit.unwrap_or(limit).min(limit) as usize;
                    crate::search::search(&a.store, &t, &f, n, Instant::now() + Duration::from_secs(2), |e| eyes.see(&a, e), |e| {
                        out.push(event_view(&a, e));
                        Emit::Sent
                    })?;
                }
                let mut cur: Vec<_> = plain.into_iter().map(|f| Cursor::new(f, limit, limit)).collect();
                let b = Budget { until: Instant::now() + Duration::from_secs(5), max_evid: u64::MAX };
                a.store.slice(&t, &mut cur, &b, |_, e| {
                    if !eyes.see(&a, e) {
                        return Emit::Hidden;
                    }
                    if out.len() < limit as usize {
                        out.push(event_view(&a, e));
                    }
                    Emit::Sent
                })?;
                Ok(json!({ "items": out }))
            }).await.ok_or_else(|| E(500, "query failed".into(), None))?
        }
        ("POST", ["events", "delete"]) => {
            me.need("content.delete")?;
            let mut n = 0;
            if let Some(ids) = v["ids"].as_array() {
                for id in ids.iter().take(5000) {
                    n += delete_event(app, me, &event_id(id.as_str().unwrap_or(""))?).await? as usize;
                }
            }
            if !v["filters"].is_null() {
                let fs = filters(app, &v["filters"])?;
                if fs.iter().any(|f| f.search.is_some()) {
                    return Err(bad("a search can't be deleted as a whole; select the events instead"));
                }
                // people of the same or a higher rank keep their events
                let safe: Vec<Key32> = app.users.all().into_iter().map(|u| u.0).chain(app.users.owners().iter().copied())
                    .filter(|k| me.may_delete_from(app, k).is_err()).collect();
                n += app.purge(fs, false, move |e| !safe.contains(e.pubkey())).await;
            }
            log(app, me, "event.delete", None, json!({ "ids": v["ids"], "filters": v["filters"], "reason": v["reason"], "deleted": n }));
            Ok(json!({ "deleted": n }))
        }
        ("POST", ["events", "add"]) => {
            me.need("content.import")?;
            let l = v["events"].as_array().filter(|l| !l.is_empty() && l.len() <= 500).ok_or_else(|| bad("events must list 1 to 500 events"))?;
            let bypass = v["bypassPolicies"] == true;
            let (mut new, mut dup, mut errors, mut wait) = (0, 0, vec![], vec![]);
            for e in l {
                let s = e.to_string();
                match Ev::parse(&s) {
                    Ok(ev) => {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        wait.push((hex(&ev.id), rx));
                        app.publish(ev, s.len(), Src::Import { bypass }, Box::new(move |ok, m| drop(tx.send((ok, m.to_string())))));
                    }
                    Err(x) => errors.push(json!({ "id": e["id"], "error": x.reason })),
                }
            }
            for (id, rx) in wait {
                match rx.await {
                    Ok((true, m)) if m.starts_with("duplicate") => dup += 1,
                    Ok((true, _)) => new += 1,
                    Ok((false, m)) => errors.push(json!({ "id": id, "error": m })),
                    Err(_) => errors.push(json!({ "id": id, "error": "lost" })),
                }
            }
            log(app, me, "event.import", None, json!({ "imported": new, "duplicates": dup, "rejected": errors.len(), "bypassPolicies": bypass }));
            Ok(json!({ "imported": new, "duplicates": dup, "rejected": errors.len(), "errors": errors }))
        }
        ("GET", ["events", "bans"]) => {
            me.need("content.view")?;
            let mut b: Vec<Value> = app.store.kv_list::<Value>("eban").into_iter().map(|(id, mut v)| {
                v["id"] = id.into();
                v
            }).collect();
            b.sort_by_key(|b| std::cmp::Reverse(b["at"].as_u64()));
            b.truncate(page(r, 200, 1000).0);
            Ok(json!({ "items": b }))
        }
        ("POST", ["events", "bans"]) => {
            me.need("content.delete")?;
            let id = event_id(v["id"].as_str().unwrap_or("").trim())?;
            let reason = text(v, "reason", 500)?.unwrap_or_default();
            ban_event(app, me, &id, &reason).await?;
            log(app, me, "event.ban", Some(&hex(&id)), json!({ "reason": reason }));
            Ok(json!({ "ok": true }))
        }
        ("DELETE", ["events", "bans", id]) => {
            me.need("content.delete")?;
            if !lift_ban(app, me, &event_id(id)?).await? {
                return Err(missing("this event isn't banned"));
            }
            log(app, me, "event.unban", Some(id), json!({ "reason": v["reason"] }));
            Ok(json!({ "ok": true }))
        }
        ("GET", ["events", id]) => {
            me.need("content.view")?;
            let e = app.store.get(&event_id(id)?)?.filter(|e| me.eyes().see(app, e.view())).ok_or_else(|| missing("no such event"))?;
            Ok(event_view(app, e.view()))
        }
        ("DELETE", ["events", id]) => {
            me.need("content.delete")?;
            let gone = delete_event(app, me, &event_id(id)?).await?;
            log(app, me, "event.delete", Some(id), json!({ "reason": v["reason"], "deleted": gone as u8 }));
            Ok(json!({ "deleted": gone as u8 }))
        }
        _ => Err(no_route()),
    }
}
/// Refuses an event id from now on. A ban by a higher rank stays theirs.
pub async fn ban_event(app: &App, me: &Me, id: &Key32, reason: &str) -> R<()> {
    match app.store.get(id)? {
        Some(e) => me.may_delete_from(app, e.view().pubkey())?,
        None if me.role != Role::Owner => return Err(forbidden("banning an event that isn't stored here needs the owner role", "forbidden")),
        None => {}
    }
    let (id, b) = (*id, json!({ "reason": reason, "by": me.hex(), "at": now(), "byRole": role_name(me.role) }));
    app.writer.run(move |w| {
        if w.kv_get::<Value>("eban", &hex(&id))?.is_none() {
            w.kv_put("eban", &hex(&id), &b)?;
        }
        w.delete_id(&id, true)
    }).await?;
    Ok(())
}
pub async fn lift_ban(app: &App, me: &Me, id: &Key32) -> R<bool> {
    let Some(b) = app.store.kv_get::<Value>("eban", &hex(id)) else { return Ok(false) };
    if serde_json::from_value::<Role>(b["byRole"].clone()).is_ok_and(|r| r > me.role) {
        return Err(forbidden(format!("this event was banned by someone with the role {}", b["byRole"].as_str().unwrap_or("")), "forbidden_target"));
    }
    let id = *id;
    app.writer.run(move |w| {
        w.kv_del("eban", &hex(&id))?;
        w.untombstone(&id)
    }).await?;
    Ok(true)
}

fn export(app: &Arc<App>, me: &Me, r: &Req) -> R<Resp> {
    me.need("content.export")?;
    let fs = match r.param("filters") {
        Some(s) => filters(app, &serde_json::from_str(&s).map_err(|_| bad("filters must be JSON"))?)?,
        None => vec![Filter::all()],
    };
    if fs.iter().any(|f| f.search.is_some()) {
        return Err(bad("a search can't be exported"));
    }
    log(app, me, "event.export", None, json!({ "filters": r.param("filters") }));
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(2);
    let a = app.clone();
    tokio::spawn(async move {
        let mut cur: Vec<_> = fs.into_iter().map(|f| Cursor::new(f, u32::MAX, u32::MAX)).collect();
        loop {
            // one snapshot per page: a slow download never holds one open
            let b = a.clone();
            let page = a.pool.call(move || {
                let mut out = Vec::new();
                let t = b.store.read()?;
                let lim = Budget { until: Instant::now() + Duration::from_millis(50), max_evid: u64::MAX };
                let s = b.store.slice(&t, &mut cur, &lim, |_, e| {
                    out.extend_from_slice(e.json());
                    out.push(b'\n');
                    if out.len() > 256 << 10 { Emit::SentAndPause } else { Emit::Sent }
                })?;
                Ok::<_, heed::Error>((cur, out, s))
            }).await;
            let Some(Ok((c, out, s))) = page else { return };
            cur = c;
            if (!out.is_empty() && tx.send(out.into()).await.is_err()) || s == Slice::Done {
                return;
            }
        }
    });
    let mut resp = Resp::new(channel_body(rx));
    resp.headers_mut().insert("content-type", "application/x-ndjson".parse().unwrap());
    Ok(with(resp, &[("content-disposition", &format!("attachment; filename=\"events-{}.jsonl\"", now()))]))
}
/// A response body fed from a channel.
pub fn channel_body(rx: tokio::sync::mpsc::Receiver<Bytes>) -> crate::http::Body {
    struct S(tokio::sync::mpsc::Receiver<Bytes>);
    impl futures_core::Stream for S {
        type Item = Result<Frame<Bytes>, std::io::Error>;
        fn poll_next(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context) -> std::task::Poll<Option<Self::Item>> {
            self.0.poll_recv(cx).map(|b| b.map(|b| Ok(Frame::data(b))))
        }
    }
    StreamBody::new(S(rx)).boxed_unsync()
}
async fn import(app: &Arc<App>, r: &mut Req) -> R<Resp> {
    let Some(mut body) = r.body.take() else { return Err(bad("no body")) };
    // streamed, so a NIP-98 payload hash can't be checked before the first events are in
    let me = auth::identify(app, r, b"")?.ok_or_else(|| E(401, "sign in first".into(), Some("unauthorized")))?;
    me.need("content.import")?;
    let bypass = r.param("bypassPolicies").as_deref() == Some("true");
    let counts: Arc<Mutex<(usize, usize, usize, Vec<String>)>> = Default::default();
    let gate = Arc::new(tokio::sync::Semaphore::new(2000));
    let mut rest: Vec<u8> = Vec::new();
    let mut size = 0;
    let max = app.settings().limits.max_event_bytes as usize + 1024;
    loop {
        let f = tokio::time::timeout(Duration::from_secs(60), body.frame()).await.map_err(|_| E(408, "the upload stalled".into(), None))?;
        let last = f.is_none();
        if let Some(f) = f {
            let Ok(d) = f.map_err(|_| bad("the upload broke off"))?.into_data() else { continue };
            size += d.len();
            if size > 1 << 30 {
                return Err(E(413, "an import can be at most 1 GiB".into(), Some("validation")));
            }
            rest.extend_from_slice(&d);
        }
        let mut at = 0;
        while let Some(n) = rest[at..].iter().position(|b| *b == b'\n').or_else(|| (last && at < rest.len()).then(|| rest.len() - at)) {
            let line = &rest[at..at + n];
            at = (at + n + 1).min(rest.len());
            let Ok(s) = std::str::from_utf8(line) else { continue };
            if s.trim().is_empty() {
                continue;
            }
            match Ev::parse(s.trim()) {
                Ok(ev) => {
                    let permit = gate.clone().acquire_owned().await.unwrap();
                    let (c, id) = (counts.clone(), hex(&ev.id));
                    app.publish(ev, line.len(), Src::Import { bypass }, Box::new(move |ok, m| {
                        let mut c = c.lock();
                        if !ok {
                            c.2 += 1;
                            if c.3.len() < 20 {
                                c.3.push(format!("{}: {m}", &id[..12]));
                            }
                        } else if m.starts_with("duplicate") { c.1 += 1 } else { c.0 += 1 }
                        drop(permit);
                    }));
                }
                Err(e) => {
                    let mut c = counts.lock();
                    c.2 += 1;
                    if c.3.len() < 20 {
                        c.3.push(e.reason.into());
                    }
                }
            }
        }
        rest.drain(..at);
        if rest.len() > max * 2 {
            return Err(bad("a line is longer than any event may be"));
        }
        if last {
            break;
        }
    }
    let _ = gate.acquire_many(2000).await;
    let c = std::mem::take(&mut *counts.lock());
    let out = json!({ "imported": c.0, "duplicates": c.1, "rejected": c.2, "errors": c.3 });
    log(app, &me, "event.import", None, json!({ "imported": c.0, "duplicates": c.1, "rejected": c.2, "bypassPolicies": bypass }));
    Ok(json_reply(200, &out))
}

// ------------------------------------------------------------------ media

fn may_moderate_blob(app: &App, me: &Me, blob: &Value) -> R<()> {
    for o in blob["owners"].as_array().into_iter().flatten().filter_map(|o| unhex(o.as_str()?)) {
        me.may_delete_from(app, &o)?;
    }
    // undoing a decision takes at least the rank of whoever made it
    if let Some(by) = blob["moderatedBy"].as_str().and_then(unhex) {
        if by != me.pk && app.users.role(&by).is_some_and(|r| r > me.role) {
            return Err(forbidden("someone with a higher role decided this", "forbidden_target"));
        }
    }
    Ok(())
}
async fn media(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    let b = &app.blossom;
    me.need(if m == "GET" { "media.view" } else { "media.moderate" })?;
    let blob = |sha: &str| b.get(app, sha).ok_or_else(|| missing("no such file"));
    match (m, p) {
        ("GET", ["media"]) => {
            let (limit, offset) = page(r, 50, 200);
            let q = crate::blossom::ListQuery {
                pubkey: r.param("pubkey").map(|p| pubkey(&p)).transpose()?, status: r.param("status"), kind: r.param("type").map(|t| t.trim_end_matches('*').to_string()), limit, offset,
            };
            let (items, total) = tokio::task::block_in_place(|| b.list(app, q));
            Ok(json!({ "items": items, "total": total }))
        }
        ("GET", ["media", "stats"]) => Ok(tokio::task::block_in_place(|| b.stats(app))),
        ("GET", ["media", "blocklist"]) => Ok(json!({ "items": b.blocklist(app) })),
        ("POST", ["media", "blocklist"]) => {
            let sha = v["sha256"].as_str().unwrap_or("").trim().to_lowercase();
            event_id(&sha).map_err(|_| bad("not a SHA-256 hash"))?;
            if let Some(x) = b.get(app, &sha) {
                may_moderate_blob(app, me, &x)?;
            }
            let reason = text(v, "reason", 500)?.unwrap_or_default();
            b.block(app, &sha, &reason, &me.hex()).await?;
            log(app, me, "media.block", Some(&sha), json!({ "reason": reason }));
            Ok(json!({ "ok": true }))
        }
        ("DELETE", ["media", "blocklist", sha]) => {
            if !b.unblock(app, sha).await? {
                return Err(missing("this file isn't blocked"));
            }
            log(app, me, "media.unblock", Some(sha), json!({}));
            Ok(json!({ "ok": true }))
        }
        ("POST", ["media", "bulk"]) => {
            let action = v["action"].as_str().unwrap_or("");
            let list = v["sha256s"].as_array().filter(|a| a.len() <= 500).ok_or_else(|| bad("sha256s must list up to 500 files"))?;
            let (mut ok, mut failed) = (0, vec![]);
            for s in list {
                let sha = s.as_str().unwrap_or("");
                let one = async {
                    may_moderate_blob(app, me, &blob(sha)?)?;
                    match action {
                        "approve" => b.set_status(app, sha, "approved", &me.hex()).await?,
                        "block" => b.set_status(app, sha, "blocked", &me.hex()).await?,
                        "delete" => {
                            b.remove(app, sha, false, &me.hex()).await?;
                        }
                        _ => return Err(bad("action must be approve, block or delete")),
                    }
                    Ok::<_, E>(())
                };
                match one.await {
                    Ok(()) => ok += 1,
                    Err(e) => failed.push(json!({ "sha256": sha, "error": e.1 })),
                }
            }
            log(app, me, &format!("media.bulk.{action}"), None, json!({ "sha256s": list, "ok": ok, "failed": failed }));
            Ok(json!({ "ok": ok, "failed": failed }))
        }
        ("GET", ["media", sha]) => blob(sha),
        ("POST", ["media", sha, "status"]) => {
            let s = v["status"].as_str().filter(|s| matches!(*s, "approved" | "pending" | "blocked")).ok_or_else(|| bad("status must be approved, pending or blocked"))?;
            may_moderate_blob(app, me, &blob(sha)?)?;
            b.set_status(app, sha, s, &me.hex()).await?;
            log(app, me, "media.status", Some(sha), json!({ "status": s }));
            blob(sha)
        }
        ("DELETE", ["media", sha]) => {
            let block = r.param("block").as_deref() == Some("true");
            may_moderate_blob(app, me, &blob(sha)?)?;
            let gone = b.remove(app, sha, block, &me.hex()).await?;
            log(app, me, "media.delete", Some(sha), json!({ "block": block }));
            Ok(json!({ "deleted": gone }))
        }
        _ => Err(no_route()),
    }
}

// ------------------------------------------------------------------ plugins

async fn plugins(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> R {
    me.need(if m == "GET" { "plugins.view" } else { "plugins.manage" })?;
    match (m, p) {
        ("GET", ["plugins"]) => Ok(json!({ "items": app.plugins.list() })),
        ("POST", ["plugins", name, what @ ("enable" | "disable")]) => {
            app.plugins.set_enabled(app, name, *what == "enable").await.map_err(|e| E(400, e, Some("plugin_error")))?;
            log(app, me, &format!("plugin.{what}"), Some(name), json!({}));
            Ok(json!({ "items": app.plugins.list() }))
        }
        ("POST", ["plugins"]) => {
            let (name, url) = (v["name"].as_str().unwrap_or(""), v["url"].as_str().unwrap_or(""));
            let f = server::fetch(app, url, 32 << 20).await?;
            let b = std::fs::read(&f);
            let _ = std::fs::remove_file(&f);
            app.plugins.install(app, name, b.map_err(|e| E(500, e.to_string(), None))?).await.map_err(|e| E(400, e, Some("plugin_error")))?;
            log(app, me, "plugin.install", Some(name), json!({ "url": url }));
            Ok(json!({ "items": app.plugins.list() }))
        }
        ("DELETE", ["plugins", name]) => {
            app.plugins.uninstall(app, name).await.map_err(|e| E(400, e, Some("plugin_error")))?;
            log(app, me, "plugin.remove", Some(name), json!({}));
            Ok(json!({ "items": app.plugins.list() }))
        }
        ("GET", ["plugins", name, "settings"]) => {
            let (values, schema) = app.plugins.settings(name).ok_or_else(|| missing("no such plugin"))?;
            Ok(json!({ "values": values, "schema": schema }))
        }
        ("PATCH", ["plugins", name, "settings"]) => {
            let patch = v["values"].as_object().ok_or_else(|| bad("values must be an object"))?;
            app.plugins.update_settings(app, name, patch).await.map_err(|e| E(400, e, Some("validation")))?;
            log(app, me, "plugin.settings", Some(name), json!({ "fields": patch.keys().collect::<Vec<_>>() }));
            let (values, schema) = app.plugins.settings(name).ok_or_else(|| missing("no such plugin"))?;
            Ok(json!({ "values": values, "schema": schema }))
        }
        _ => Err(no_route()),
    }
}

// ------------------------------------------------------------------ dashboard

pub fn snapshot(app: &App) -> Value {
    let conns = app.hub.conns.read();
    let authed = conns.values().filter(|c| !c.authed.read().is_empty()).count();
    let s = *app.metrics.sample.lock();
    let (files, bytes) = app.blossom.totals();
    let r = |x: f64| (x * 100.0).round() / 100.0;
    json!({
        "at": now(), "uptimeSec": app.metrics.started.elapsed().as_secs(), "connections": conns.len(), "authedConnections": authed,
        "subscriptions": app.hub.subs.load(Relaxed), "eventsInPerSec": r(s.per_sec[0]), "eventsOutPerSec": r(s.per_sec[1]), "reqPerSec": r(s.per_sec[2]),
        "rejectedPerSec": r(s.per_sec[3]), "totalEvents": app.store.len(), "dbBytes": app.store.size_bytes(), "mediaBytes": bytes, "mediaCount": files,
        "cpuPercent": r(s.cpu), "memoryRss": s.rss, "memoryPrivate": s.anon, "writeQueue": app.writer.queued(),
        "reqLatencyP50": s.latency[0], "reqLatencyP95": s.latency[1], "reqLatencyP99": s.latency[2],
    })
}

async fn metrics(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str]) -> R {
    me.need("dashboard.view")?;
    let ("GET", ["metrics", what]) = (m, p) else { return Err(no_route()) };
    let to = r.param_as::<u64>("to").unwrap_or_else(now);
    let from = r.param_as::<u64>("from").unwrap_or(to.saturating_sub(86400)).min(to);
    if *what == "series" {
        let name = r.param("name").unwrap_or_default();
        Minute::default().get(&name).ok_or_else(|| bad("unknown metric"))?;
        let step = r.param_as::<u64>("step").unwrap_or(((to - from) / 200).max(60)).max(60) / 60 * 60;
        let mut b: std::collections::BTreeMap<u64, (f64, u32)> = Default::default();
        app.store.kv_scan("mmin", Some(&format!("{:012}", from.saturating_sub(1))), false, |k, v| {
            let t: u64 = k.parse().unwrap_or(0);
            if t > to {
                return false;
            }
            if let Some((x, _)) = serde_json::from_slice::<Minute>(v).ok().and_then(|m| m.get(&name)) {
                let e = b.entry(t / step * step).or_default();
                *e = (e.0 + x, e.1 + 1);
            }
            true
        })?;
        let sum = Minute::default().get(&name).is_some_and(|m| m.1);
        let points: Vec<_> = b.into_iter().map(|(t, (v, n))| json!({ "t": t, "v": if sum { v } else { v / n as f64 } })).collect();
        return Ok(json!({ "name": name, "points": points }));
    }
    let mut all = Hour::default();
    app.store.kv_scan("mhour", Some(&format!("{:012}", (from / 3600 * 3600).saturating_sub(1))), false, |k, v| {
        if k.parse::<u64>().unwrap_or(0) > to {
            return false;
        }
        let Ok(h) = serde_json::from_slice::<Hour>(v) else { return true };
        h.kinds.into_iter().for_each(|(k, n)| *all.kinds.entry(k).or_insert(0) += n);
        h.rejections.into_iter().for_each(|(k, n)| *all.rejections.entry(k).or_insert(0) += n);
        for (src, dst) in [(h.authors, &mut all.authors), (h.geo, &mut all.geo)] {
            for (k, (a, b)) in src {
                let e = dst.entry(k).or_insert((0, 0));
                *e = (e.0 + a, e.1 + b);
            }
        }
        true
    })?;
    let limit = page(r, 50, 500).0;
    let mut items: Vec<(u64, Value)> = match *what {
        "kinds" => all.kinds.into_iter().map(|(k, n)| (n, json!({ "kind": k, "count": n }))).collect(),
        "rejections" => all.rejections.into_iter().map(|(k, n)| {
            let (code, reason) = k.split_once('\0').unwrap_or(("", &k));
            (n, json!({ "code": code, "reason": reason, "count": n }))
        }).collect(),
        "top-pubkeys" => all.authors.into_iter().map(|(k, (a, b))| (a + b, json!({ "pubkey": k, "events": a, "rejected": b }))).collect(),
        "geo" => all.geo.into_iter().filter_map(|(k, (c, e))| {
            let f: Vec<&str> = k.split('\0').collect();
            let [code, country, city, lat, lon] = f[..] else { return None };
            Some((c + e, json!({ "country": code, "countryName": country, "city": city, "lat": lat.parse::<f64>().ok()?, "lon": lon.parse::<f64>().ok()?, "connections": c, "events": e })))
        }).collect(),
        _ => return Err(no_route()),
    };
    items.sort_by_key(|i| std::cmp::Reverse(i.0));
    items.truncate(if *what == "geo" { 1000 } else { limit });
    let items: Vec<Value> = items.into_iter().map(|(_, mut v)| {
        if *what == "top-pubkeys" {
            if let Some(p) = v["pubkey"].as_str().and_then(unhex).and_then(|p| profile(app, &p)) {
                v["profile"] = p;
            }
        }
        v
    }).collect();
    Ok(json!({ "items": items }))
}

// ------------------------------------------------------------------ the rest

pub async fn put_ip_rule(app: &App, rule: IpRule) -> R<usize> {
    let net = parse_cidr(&rule.cidr).ok_or_else(|| bad("not an IP address or CIDR range"))?;
    let rule = IpRule { cidr: cidr(net), created_at: now(), ..rule };
    app.writer.run(move |w| w.kv_put("iprule", &rule.cidr.clone(), &rule)).await?;
    reload_ip_rules(app);
    Ok(app.hub.disconnect("blocked: address not allowed", |c| app.ip_rules.load().blocked(c.ip).is_some()))
}
pub async fn drop_ip_rule(app: &App, s: &str) -> R<bool> {
    let net = parse_cidr(s).ok_or_else(|| bad("not an IP address or CIDR range"))?;
    let gone = app.writer.run(move |w| w.kv_del("iprule", &cidr(net))).await?;
    reload_ip_rules(app);
    Ok(gone)
}
fn cidr(n: ipnet::IpNet) -> String {
    if n.prefix_len() == n.max_prefix_len() { n.addr().to_string() } else { n.to_string() }
}
fn reload_ip_rules(app: &App) {
    let v: Vec<IpRule> = app.store.kv_list("iprule").into_iter().map(|r| r.1).collect();
    app.ip_rules.store(Arc::new(IpRules::new(&v)));
}

async fn misc(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    if let Some(x) = server::groups(app, me, m, p, v).await {
        return x;
    }
    match (m, p) {
        ("GET", ["dashboard", "snapshot"]) => {
            me.need("dashboard.view")?;
            Ok(snapshot(app))
        }
        ("GET", ["system"]) => {
            me.need("dashboard.view")?;
            let (rss, anon) = crate::metrics::memory();
            Ok(json!({
                "name": app.settings().info.name, "version": VERSION, "uptimeSec": app.metrics.started.elapsed().as_secs(), "dbEngine": if app.store.remote().is_some() { "postgres" } else { "lmdb" },
                "dbBytes": app.store.size_bytes(), "events": app.store.len(), "nips": crate::http::nips(app), "relayPubkey": hex(&app.pubkey),
                "publicUrl": app.cfg().url(), "wsUrl": app.cfg().ws_url(), "blossomEnabled": app.cfg().blossom.enabled, "geoipEnabled": app.geo.enabled(), "pushEnabled": true,
                "searchEnabled": app.settings().search.enabled, "memoryRss": rss, "memoryPrivate": anon, "cpus": std::thread::available_parallelism().map_or(1, |n| n.get()),
            }))
        }
        ("GET", ["connections"]) => {
            me.need("connections.manage")?;
            let mut v: Vec<_> = app.hub.all();
            v.sort_by_key(|c| std::cmp::Reverse(c.since_ms));
            Ok(json!({ "items": v.iter().take(2000).map(|c| {
                let mut o = json!({
                    "id": c.id.to_string(), "ip": c.ip.to_string(), "userAgent": c.user_agent, "authedPubkeys": c.authed.read().iter().map(|p| hex(p)).collect::<Vec<_>>(),
                    "subscriptions": c.subs.load(Relaxed), "connectedAt": c.since_ms, "messagesIn": c.msgs_in.load(Relaxed), "messagesOut": c.msgs_out.load(Relaxed),
                });
                if let Some(g) = app.geo.lookup(c.ip) {
                    o["geo"] = json!({ "country": g.code, "city": g.city });
                }
                o
            }).collect::<Vec<_>>(), "total": v.len() }))
        }
        ("DELETE", ["connections", id]) => {
            me.need("connections.manage")?;
            let n = app.hub.disconnect("closed by an admin", |c| c.id.to_string() == *id);
            if n == 0 {
                return Err(missing("no such connection"));
            }
            log(app, me, "connection.close", Some(id), json!({}));
            Ok(json!({ "disconnected": n }))
        }
        ("POST", ["connections", "disconnect"]) => {
            me.need("connections.manage")?;
            let pk = v["pubkey"].as_str().map(pubkey).transpose()?;
            let ip = v["ip"].as_str().map(|s| s.parse::<IpAddr>().map_err(|_| bad("bad ip"))).transpose()?;
            if pk.is_none() && ip.is_none() {
                return Err(bad("pubkey or ip required"));
            }
            let n = app.hub.disconnect("closed by an admin", |c| pk.is_some_and(|p| c.authed.read().contains(&p)) || ip == Some(c.ip));
            log(app, me, "connection.close", None, json!({ "pubkey": v["pubkey"], "ip": v["ip"], "disconnected": n }));
            Ok(json!({ "disconnected": n }))
        }
        ("GET", ["invites"]) => {
            me.need("invites.manage")?;
            let mut l: Vec<Invite> = app.store.kv_list("invite").into_iter().map(|i| i.1).collect();
            l.sort_by_key(|i| std::cmp::Reverse(i.created_at));
            Ok(json!({ "items": l.iter().map(|i| invite_view(app, i)).collect::<Vec<_>>() }))
        }
        ("POST", ["invites"]) => {
            me.need("invites.manage")?;
            let n = v["count"].as_u64().unwrap_or(1).clamp(1, 100);
            let uses = v["maxUses"].as_u64().unwrap_or(1).clamp(1, 1_000_000) as u32;
            let expires = v["expiresAt"].as_u64().filter(|e| *e > 0);
            if expires.is_some_and(|e| e <= now()) {
                return Err(bad("the expiry date is in the past"));
            }
            let note = text(v, "note", 500)?.unwrap_or_default();
            let made: Vec<Invite> = (0..n).map(|_| Invite {
                code: hex(&crate::util::random::<12>()), created_by: me.hex(), created_at: now(), max_uses: uses, uses: 0, expires_at: expires, note: note.clone(),
            }).collect();
            let save = made.clone();
            app.writer.run(move |w| save.iter().try_for_each(|i| w.kv_put("invite", &i.code, i))).await?;
            log(app, me, "invite.create", None, json!({ "count": n, "maxUses": uses, "note": note }));
            Ok(json!({ "items": made.iter().map(|i| invite_view(app, i)).collect::<Vec<_>>() }))
        }
        ("DELETE", ["invites", code]) => {
            me.need("invites.manage")?;
            let c = code.to_string();
            if !app.writer.run(move |w| w.kv_del("invite", &c)).await? {
                return Err(missing("no such invite"));
            }
            log(app, me, "invite.revoke", Some(code), json!({}));
            Ok(json!({ "ok": true }))
        }
        ("GET", ["ip-rules"]) => {
            me.need("ip.manage")?;
            Ok(json!({ "items": app.store.kv_list::<IpRule>("iprule").into_iter().map(|r| r.1).collect::<Vec<_>>() }))
        }
        ("POST", ["ip-rules"]) => {
            me.need("ip.manage")?;
            let action = v["action"].as_str().filter(|a| matches!(*a, "allow" | "block")).ok_or_else(|| bad("action must be allow or block"))?;
            let net = parse_cidr(v["cidr"].as_str().unwrap_or("")).ok_or_else(|| bad("not an IP address or CIDR range"))?;
            let broad = net.prefix_len() < if net.addr().is_ipv4() { 16 } else { 48 };
            if action == "allow" && broad && v["confirmBroad"] != true {
                return Err(E(400, "this range is very large; everyone in it would skip all limits".into(), Some("broad_allow_rule")));
            }
            let rule = IpRule { cidr: net.to_string(), action: action.into(), reason: text(v, "reason", 500)?.unwrap_or_default(), created_at: 0 };
            let n = put_ip_rule(app, rule).await?;
            log(app, me, "ip.add", Some(&net.to_string()), json!({ "action": action, "reason": v["reason"], "disconnected": n }));
            Ok(json!({ "items": app.store.kv_list::<IpRule>("iprule").into_iter().map(|r| r.1).collect::<Vec<_>>() }))
        }
        ("DELETE", ["ip-rules", c]) | ("DELETE", ["ip-rules", c, _]) => {
            me.need("ip.manage")?;
            let c = if p.len() == 3 { format!("{c}/{}", p[2]) } else { c.to_string() };
            if !drop_ip_rule(app, &c).await? {
                return Err(missing("no such rule"));
            }
            log(app, me, "ip.remove", Some(&c), json!({}));
            Ok(json!({ "ok": true }))
        }
        ("GET", ["groups"]) => {
            me.need("groups.view")?;
            Ok(json!({ "items": app.groups.list() }))
        }
        ("GET", ["groups", id]) => {
            me.need("groups.view")?;
            app.groups.get(id).ok_or_else(|| missing("no such group"))
        }
        ("DELETE", ["groups", id]) => {
            me.need("groups.manage")?;
            let (a, g) = (app.clone(), id.to_string());
            if !app.writer.run(move |w| a.groups.delete(w, &g)).await? {
                return Err(missing("no such group"));
            }
            log(app, me, "group.delete", Some(id), json!({}));
            Ok(json!({ "ok": true }))
        }
        ("GET", ["settings"]) => {
            me.need("settings.view")?;
            Ok(json!({ "settings": &**app.settings() }))
        }
        ("PATCH", ["settings"]) => {
            me.need("settings.edit")?;
            let s = app.update_settings(v).await.map_err(bad)?;
            log(app, me, "settings.update", None, json!({ "patch": v }));
            Ok(json!({ "settings": &*s }))
        }
        ("GET", ["audit"]) => {
            me.need("audit.view")?;
            // entries still on their way to the disk belong here too
            let _ = app.writer.run(|_| Ok(())).await;
            let limit = page(r, 50, 200).0;
            let (actor, action, target) = (r.param("actor"), r.param("action"), r.param("target"));
            let before = r.param_as::<u64>("before").map(|b| format!("{b:016}"));
            let mut out: Vec<Value> = vec![];
            app.store.kv_scan("audit", before.as_deref(), true, |_, b| {
                if let Ok(e) = serde_json::from_slice::<Value>(b) {
                    let has = |k: &str, want: &Option<String>| want.as_ref().is_none_or(|w| e[k].as_str().is_some_and(|s| s.starts_with(w.as_str())));
                    if has("actor", &actor) && has("action", &action) && has("target", &target) {
                        out.push(e);
                    }
                }
                out.len() < limit
            })?;
            Ok(json!({ "items": out }))
        }
        _ => Err(no_route()),
    }
}
fn invite_view(app: &App, i: &Invite) -> Value {
    let mut v = serde_json::to_value(i).unwrap();
    v["url"] = format!("{}/invite/{}", app.cfg().url(), i.code).into();
    v
}
