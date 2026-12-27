//! NIP-86: relay management for other Nostr apps, with the same rules as the panel.
use super::*;
use crate::app::IpRule;
use crate::users::Status;
use crate::util::{parse_pubkey, unhex};

const METHODS: [(&str, &str); 21] = [
    ("banpubkey", "users.ban"), ("unbanpubkey", "users.ban"), ("listbannedpubkeys", "users.view"), ("allowpubkey", "users.edit"),
    ("unallowpubkey", "users.edit"), ("listallowedpubkeys", "users.view"), ("listeventsneedingmoderation", "reports.view"),
    ("allowevent", "reports.resolve"), ("banevent", "content.delete"), ("unbanevent", "content.delete"), ("listbannedevents", "content.view"),
    ("changerelayname", "settings.edit"), ("changerelaydescription", "settings.edit"), ("changerelayicon", "settings.edit"), ("allowkind", "settings.edit"),
    ("disallowkind", "settings.edit"), ("listallowedkinds", "settings.view"), ("listdisallowedkinds", "settings.view"), ("blockip", "ip.manage"),
    ("unblockip", "ip.manage"), ("listblockedips", "ip.manage"),
];

pub async fn nip86(app: Arc<App>, mut r: Req) -> Resp {
    let out = |status: u16, v: Value| reply(status, "application/nostr+json+rpc", v.to_string());
    let Ok(body) = r.read(1 << 20).await else { return out(413, json!({ "result": null, "error": "request too large" })) };
    let me = match crate::http::nip98(&app, &r, &body) {
        None => return out(401, json!({ "result": null, "error": "unauthorized: missing NIP-98 authorization" })),
        Some(Err(e)) => return out(401, json!({ "result": null, "error": format!("unauthorized: {e}") })),
        Some(Ok(pk)) => match app.users.role(&pk) {
            Some(role) => Me { pk, role, session: None, ip: r.ip, agent: None },
            None => return out(403, json!({ "result": null, "error": "forbidden: not an admin" })),
        },
    };
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return out(400, json!({ "result": null, "error": "invalid JSON" })) };
    match call(&app, &me, v["method"].as_str().unwrap_or(""), &v["params"]).await {
        Ok(x) => out(200, json!({ "result": x })),
        Err(e) => out(if e.0 == 403 { 403 } else { 200 }, json!({ "result": null, "error": e.1 })),
    }
}

async fn call(app: &Arc<App>, me: &Me, method: &str, p: &Value) -> R {
    if method == "supportedmethods" {
        return Ok(METHODS.iter().filter(|m| me.can(m.1)).map(|m| m.0).collect());
    }
    let perm = METHODS.iter().find(|m| m.0 == method).ok_or_else(|| bad(format!("unsupported method: {method}")))?.1;
    me.need(perm)?;
    let arg = p[0].as_str().unwrap_or("");
    let why = p[1].as_str().unwrap_or("");
    let person = || parse_pubkey(arg).ok_or_else(|| bad("invalid pubkey"));
    let event = || unhex::<32>(arg).ok_or_else(|| bad("invalid event id"));
    let note = |action: &str, target: &str| log(app, me, action, Some(target), json!({ "via": "nip86", "reason": why }));
    let people = |pick: &dyn Fn(&crate::users::User) -> Option<String>| -> Value {
        app.users.all().iter().filter_map(|(k, u)| pick(u).map(|r| json!({ "pubkey": hex(k), "reason": r }))).collect()
    };
    match method {
        "banpubkey" => {
            let pk = person()?;
            me.outranks(app, &pk)?;
            api::ban(app, &pk, Some(why.to_string()).filter(|w| !w.is_empty())).await?;
            note("user.ban", &hex(&pk));
        }
        "unbanpubkey" => {
            let pk = person()?;
            me.outranks(app, &pk)?;
            api::change(app, &pk, |u| {
                if u.status == Status::Banned {
                    u.status = Status::Active;
                    u.ban_reason = None;
                }
            }).await?;
            note("user.unban", &hex(&pk));
        }
        "listbannedpubkeys" => return Ok(people(&|u| (u.status == Status::Banned).then(|| u.ban_reason.clone().unwrap_or_default()))),
        "allowpubkey" | "unallowpubkey" => {
            let pk = person()?;
            if pk != me.pk || me.role != Role::Owner {
                me.outranks(app, &pk)?;
            }
            let allow = method == "allowpubkey";
            let banned = app.users.get(&pk).is_some_and(|u| u.status == Status::Banned);
            if allow && banned {
                me.need("users.ban")?;
            }
            api::change(app, &pk, |u| {
                u.allowed = allow;
                u.allow_reason = Some(why.to_string()).filter(|w| allow && !w.is_empty());
                if allow && banned {
                    u.status = Status::Active;
                    u.ban_reason = None;
                }
            }).await?;
            note(if allow { "user.allow" } else { "user.disallow" }, &hex(&pk));
        }
        "listallowedpubkeys" => return Ok(people(&|u| u.allowed.then(|| u.allow_reason.clone().unwrap_or_default()))),
        "listeventsneedingmoderation" => return Ok(reports::open_events(app)?.into_iter().map(|(id, reason)| json!({ "id": id, "reason": reason })).collect()),
        "allowevent" => {
            let id = event()?;
            api::lift_ban(app, me, &id).await?;
            reports::close_for_event(app, &id, "dismissed", "dismiss", &me.hex(), Some(why)).await?;
            note("event.allow", arg);
        }
        "banevent" => {
            let id = event()?;
            api::ban_event(app, me, &id, why).await?;
            reports::close_for_event(app, &id, "resolved", "delete-event", &me.hex(), Some(why)).await?;
            note("event.ban", arg);
        }
        "unbanevent" => {
            api::lift_ban(app, me, &event()?).await?;
            note("event.unban", arg);
        }
        "listbannedevents" => return Ok(app.store.kv_list::<Value>("eban").into_iter().map(|(id, b)| json!({ "id": id, "reason": b["reason"] })).collect()),
        "changerelayname" | "changerelaydescription" | "changerelayicon" => {
            let field = &method["changerelay".len()..];
            if arg.len() > 2000 {
                return Err(bad("too long"));
            }
            let patch = json!({ "info": { field: arg } });
            app.update_settings(&patch).await.map_err(bad)?;
            log(app, me, "settings.update", None, json!({ "via": "nip86", "patch": patch }));
        }
        "allowkind" | "disallowkind" => {
            let k = p[0].as_u64().and_then(|k| u16::try_from(k).ok()).ok_or_else(|| bad("invalid kind"))?;
            let m = app.settings().moderation.clone();
            let (mut allow, mut block) = (m.kind_allowlist, m.kind_blocklist);
            let on = method == "allowkind";
            block.retain(|x| *x != k);
            // an empty allow list means every kind, so it neither starts nor ends here
            if on && !allow.is_empty() && !allow.contains(&k) {
                allow.push(k);
            }
            if !on {
                block.push(k);
                if allow.len() > 1 {
                    allow.retain(|x| *x != k);
                }
            }
            let patch = json!({ "moderation": { "kindAllowlist": allow, "kindBlocklist": block } });
            app.update_settings(&patch).await.map_err(bad)?;
            log(app, me, "settings.update", None, json!({ "via": "nip86", "patch": patch }));
        }
        "listallowedkinds" => return Ok(json!(app.settings().moderation.kind_allowlist)),
        "listdisallowedkinds" => return Ok(json!(app.settings().moderation.kind_blocklist)),
        "blockip" => {
            api::put_ip_rule(app, IpRule { cidr: arg.into(), action: "block".into(), reason: why.into(), created_at: 0 }).await?;
            note("ip.add", arg);
        }
        "unblockip" => {
            api::drop_ip_rule(app, arg).await?;
            note("ip.remove", arg);
        }
        _ => {
            let r: Vec<IpRule> = app.store.kv_list("iprule").into_iter().map(|r| r.1).collect();
            return Ok(r.iter().filter(|r| r.action == "block").map(|r| json!({ "ip": r.cidr, "reason": r.reason })).collect());
        }
    }
    Ok(true.into())
}
