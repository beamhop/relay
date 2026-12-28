//! The moderation queue: NIP-56 reports (kind 1984) and what was decided about them.
use super::*;
use crate::event::{Ev, k16};
use crate::filter::Filter;
use crate::util::{now, unhex};
use std::collections::HashSet;

/// Newest reports the queue looks at.
const MAX: u32 = 20_000;

struct Report {
    id: Key32,
    by: Key32,
    target: Option<Key32>,
    event: Option<Key32>,
    blob: Option<String>,
    kind: String,
}
fn read(ev: &Ev) -> Report {
    let first = |n: &str| ev.tags.iter().find(|t| t.name() == n && !t.value().is_empty());
    let (p, e, x) = (first("p"), first("e"), first("x"));
    let kind = [e, x, p].into_iter().flatten().find_map(|t| t.get(2)).filter(|k| !k.is_empty()).unwrap_or("other");
    Report {
        id: ev.id, by: ev.pubkey, target: p.and_then(|t| unhex(t.value())), event: e.and_then(|t| unhex(t.value())),
        blob: x.map(|t| t.value().to_string()), kind: kind.chars().take(32).collect::<String>().to_lowercase(),
    }
}
/// Who a ban would hit. The `p` tag is only the reporter's claim: a stored event's author or a file's uploader decides.
fn subject(app: &Arc<App>, r: &Report) -> Option<Key32> {
    if let Some(e) = r.event.and_then(|e| app.store.get(&e).ok()?) {
        return Some(*e.view().pubkey());
    }
    if let Some(b) = r.blob.as_ref().and_then(|x| app.blossom.get(app, x)) {
        let o: Vec<Key32> = b["owners"].as_array()?.iter().filter_map(|o| unhex(o.as_str()?)).collect();
        return match r.target {
            Some(t) if o.contains(&t) => Some(t),
            _ if o.len() == 1 => Some(o[0]),
            _ => None,
        };
    }
    r.target
}
fn same(a: &Report, b: &Report) -> bool {
    match (&a.event, &a.blob) {
        (Some(_), _) => a.event == b.event,
        (None, Some(_)) => b.event.is_none() && a.blob == b.blob,
        _ => b.event.is_none() && b.blob.is_none() && a.target == b.target,
    }
}
fn view(app: &Arc<App>, eyes: &Eyes, ev: &Ev, r: &Report, st: Option<&Value>, related: usize) -> Value {
    let who = subject(app, r);
    let target = r.event.and_then(|e| app.store.get(&e).ok()?);
    let mut v = json!({
        "id": hex(&r.id), "report": ev.pack(0).map(|p| api::raw(p.view())), "reporter": hex(&r.by), "reporterProfile": profile(app, &r.by),
        "targetPubkey": who.map(|w| hex(&w)).unwrap_or_default(), "targetProfile": who.and_then(|w| profile(app, &w)), "type": r.kind,
        "status": st.map_or("open", |s| s["status"].as_str().unwrap_or("resolved")), "relatedCount": related,
    });
    if let Some(e) = r.event {
        v["targetEventId"] = hex(&e).into();
    }
    if let Some(e) = target.filter(|e| eyes.see(app, e.view())) {
        v["targetEvent"] = api::raw(e.view());
    }
    if let Some(b) = &r.blob {
        v["targetBlob"] = b.as_str().into();
    }
    if r.target != who {
        if let Some(t) = r.target {
            v["claimedPubkey"] = hex(&t).into();
            v["claimedProfile"] = profile(app, &t).into();
        }
    }
    if let Some(s) = st {
        v["resolution"] = json!({ "action": s["action"], "by": s["by"], "at": s["at"], "note": s["note"] });
    }
    v
}
fn load(app: &Arc<App>, id: &Key32) -> Option<Ev> {
    app.store.get(id).ok()??.view().parse().filter(|e| e.kind == 1984)
}
pub fn one(app: &Arc<App>, eyes: &Eyes, id: &Key32) -> Option<Value> {
    let ev = load(app, id)?;
    Some(view(app, eyes, &ev, &read(&ev), app.store.kv_get::<Value>("report", &hex(id)).as_ref(), 0))
}

fn list(app: &Arc<App>, eyes: &Eyes, r: &Req) -> R {
    let limit = r.param_as::<usize>("limit").unwrap_or(50).clamp(1, 200);
    let offset = r.param_as::<usize>("offset").unwrap_or(0);
    let status = r.param("status").filter(|s| !s.is_empty());
    let kind = r.param("type").filter(|s| !s.is_empty()).map(|k| k.to_lowercase());
    let target = r.param("target").filter(|s| !s.is_empty()).map(|t| crate::util::parse_pubkey(&t).map_or(t.to_lowercase(), |p| hex(&p)));
    let done: HashMap<String, Value> = app.store.kv_list("report").into_iter().collect();
    let mut all: Vec<Ev> = vec![];
    app.store.query(vec![Filter::kinds(&[1984])], MAX, |e| all.extend(e.parse()))?;
    let rows: Vec<(Ev, Report)> = all.into_iter().map(|e| { let r = read(&e); (e, r) }).collect();
    let st = |r: &Report| done.get(&hex(&r.id));
    let hits: Vec<&(Ev, Report)> = rows.iter().filter(|(_, r)| {
        status.as_ref().is_none_or(|s| st(r).map_or("open", |v| v["status"].as_str().unwrap_or("resolved")) == s)
            && kind.as_ref().is_none_or(|k| r.kind == *k)
            && target.as_ref().is_none_or(|t| r.event.map(|e| hex(&e)).as_ref() == Some(t) || r.blob.as_ref() == Some(t) || subject(app, r).map(|s| hex(&s)).as_ref() == Some(t))
    }).collect();
    let items: Vec<_> = hits.iter().skip(offset).take(limit).map(|(e, r)| {
        let related = rows.iter().filter(|(_, o)| st(o).is_none() && same(r, o)).count();
        view(app, eyes, e, r, st(r), related)
    }).collect();
    Ok(json!({ "items": items, "total": hits.len() }))
}

/// Closes the reports in `ids`.
async fn close(app: &Arc<App>, ids: Vec<Key32>, status: &'static str, action: &str, by: &str, note: Option<&str>) -> R<()> {
    let v = json!({ "status": status, "action": action, "by": by, "at": now(), "note": note });
    app.writer.run(move |w| ids.iter().try_for_each(|i| w.kv_put("report", &hex(i), &v))).await?;
    Ok(())
}
/// Closes every open report about an event. Returns how many.
pub async fn close_for_event(app: &Arc<App>, id: &Key32, status: &'static str, action: &str, by: &str, note: Option<&str>) -> R<usize> {
    let mut ids = vec![];
    app.store.query(vec![Filter::kinds(&[1984]).with_tag(b'e', vec![k16(id)])], 1000, |e| ids.push(*e.id()))?;
    ids.retain(|i| app.store.kv_get::<Value>("report", &hex(i)).is_none());
    let n = ids.len();
    close(app, ids, status, action, by, note).await?;
    Ok(n)
}

/// Work shared by a bulk action, so each person or item is handled once.
#[derive(Default)]
struct Done(HashSet<String>);

async fn resolve(app: &Arc<App>, me: &Me, id: &str, action: &str, note: Option<&str>, done: &mut Done) -> R<()> {
    let id = unhex::<32>(id).ok_or_else(|| bad("not a report id"))?;
    let ev = load(app, &id).ok_or_else(|| missing("no such report"))?;
    let r = read(&ev);
    let who = subject(app, &r);
    let (del, ban, media) = (action.starts_with("delete-event") || action == "delete-and-ban", matches!(action, "ban-user" | "delete-and-ban"), action == "delete-media");
    if !del && !ban && !media && action != "dismiss" {
        return Err(bad("unknown action"));
    }
    if ban {
        me.need("users.ban")?;
        let w = who.ok_or_else(|| bad("it isn't clear whom to ban; open the file's uploaders instead"))?;
        if !done.0.contains(&hex(&w)) {
            me.outranks(app, &w)?;
        }
    }
    if del && (r.event.is_some() || action == "delete-event") {
        me.need("content.delete")?;
        let e = r.event.ok_or_else(|| bad("this report isn't about an event"))?;
        if done.0.insert(hex(&e)) {
            api::delete_event(app, me, &e).await?;
        }
    }
    if media || (action == "delete-and-ban" && r.blob.is_some()) {
        me.need("media.moderate")?;
        let x = r.blob.as_ref().ok_or_else(|| bad("this report isn't about a file"))?;
        if done.0.insert(x.clone()) {
            let b = &app.blossom;
            for o in b.get(app, x).iter().flat_map(|b| b["owners"].as_array().cloned().unwrap_or_default()) {
                if let Some(o) = o.as_str().and_then(unhex) {
                    me.may_delete_from(app, &o)?;
                }
            }
            b.remove(app, x, true, &me.hex()).await?;
        }
    }
    if let (true, Some(w)) = (ban, who) {
        if done.0.insert(hex(&w)) {
            api::ban(app, &w, Some(format!("reported: {}", r.kind))).await?;
        }
    }
    close(app, vec![id], if action == "dismiss" { "dismissed" } else { "resolved" }, action, &me.hex(), note).await
}

pub async fn handle(app: &Arc<App>, me: &Me, r: &Req, m: &str, p: &[&str], v: &Value) -> R {
    me.need(if m == "GET" { "reports.view" } else { "reports.resolve" })?;
    let action = v["action"].as_str().unwrap_or("");
    let note = v["note"].as_str().filter(|n| !n.is_empty() && n.len() <= 8000);
    match (m, p) {
        ("GET", ["reports"]) => tokio::task::block_in_place(|| list(app, &me.eyes(), r)),
        ("GET", ["reports", id]) => unhex(id).and_then(|i| one(app, &me.eyes(), &i)).ok_or_else(|| missing("no such report")),
        ("POST", ["reports", "bulk-resolve"]) => {
            let ids = v["ids"].as_array().filter(|a| !a.is_empty() && a.len() <= 500).ok_or_else(|| bad("ids must list 1 to 500 reports"))?;
            let (mut ok, mut failed, mut done) = (0, vec![], Done::default());
            for id in ids {
                match resolve(app, me, id.as_str().unwrap_or(""), action, note, &mut done).await {
                    Ok(()) => ok += 1,
                    Err(e) => failed.push(json!({ "id": id, "error": e.1 })),
                }
            }
            log(app, me, "report.bulk-resolve", None, json!({ "ids": ids, "action": action, "note": note, "ok": ok, "failed": failed }));
            Ok(json!({ "ok": ok, "failed": failed }))
        }
        ("POST", ["reports", id, "resolve"]) => {
            resolve(app, me, id, action, note, &mut Done::default()).await?;
            log(app, me, "report.resolve", Some(id), json!({ "action": action, "note": note }));
            unhex(id).and_then(|i| one(app, &me.eyes(), &i)).ok_or_else(|| missing("no such report"))
        }
        _ => Err(api::no_route()),
    }
}

/// Open reports about events, for NIP-86.
pub fn open_events(app: &Arc<App>) -> R<Vec<(String, String)>> {
    let done: HashSet<String> = app.store.kv_list::<Value>("report").into_iter().map(|r| r.0).collect();
    let (mut out, mut seen) = (vec![], HashSet::new());
    app.store.query(vec![Filter::kinds(&[1984])], MAX, |e| {
        let Some(ev) = e.parse() else { return };
        let r = read(&ev);
        if let Some(t) = r.event {
            if out.len() < 1000 && !done.contains(&hex(&r.id)) && seen.insert(t) {
                out.push((hex(&t), format!("{}: {}", r.kind, ev.content).chars().take(500).collect()));
            }
        }
    })?;
    Ok(out)
}
