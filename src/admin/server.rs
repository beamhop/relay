//! Running the relay itself from the panel: server settings, storage, the location database, upkeep, log and backups.
use super::*;
use crate::blossom::{disk::FileBody, place};
use crate::event::{Ev, Tags};
use crate::server::{self, Storage};
use crate::util::{now, random};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

fn owner(me: &Me) -> R<()> {
    if me.role == Role::Owner { Ok(()) } else { Err(forbidden("only owners can do this", "forbidden")) }
}

/// Receives an upload into a file in the data folder; removed again unless it's renamed.
async fn receive(app: &App, body: Option<Incoming>, max: u64) -> R<PathBuf> {
    let mut body = body.ok_or_else(|| bad("no file"))?;
    let path = app.base.data_dir.join(format!("upload-{}", hex(&random::<8>())));
    let mut f = std::fs::File::create(&path).map_err(|e| E(500, format!("{}: {e}", path.display()), None))?;
    let mut size = 0;
    let r = async {
        while let Some(x) = tokio::time::timeout(Duration::from_secs(60), body.frame()).await.map_err(|_| E(408, "the upload stalled".into(), None))? {
            let Ok(d) = x.map_err(|_| bad("the upload broke off"))?.into_data() else { continue };
            size += d.len() as u64;
            if size > max {
                return Err(E(413, format!("the file is larger than {} MB", max >> 20), Some("validation")));
            }
            tokio::task::block_in_place(|| f.write_all(&d)).map_err(|e| E(500, e.to_string(), None))?;
        }
        tokio::task::block_in_place(|| f.sync_all()).map_err(|e| E(500, e.to_string(), None))?;
        if size == 0 { Err(bad("the file is empty")) } else { Ok(()) }
    };
    match r.await {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// Downloads a file someone named by its address.
pub async fn fetch(app: &App, url: &str, max: u64) -> R<PathBuf> {
    let r = crate::blossom::fetch_remote(app, url).await.map_err(|e| bad(format!("the file could not be fetched: {}", e.why)))?;
    receive(app, Some(r.into_body()), max).await
}
fn use_geoip(app: &App, me: &Me, f: PathBuf) -> R<()> {
    if let Err(e) = crate::geo::read(&f) {
        let _ = std::fs::remove_file(&f);
        return Err(bad(format!("this isn't a usable location database: {e}")));
    }
    std::fs::rename(&f, server::geoip_path(&app.base)).map_err(|e| E(500, e.to_string(), None))?;
    app.geo.reload(&app.base);
    log(app, me, "server.geoip", None, json!({ "type": app.geo.kind() }));
    Ok(())
}

/// Requests whose body or answer is a file; None for any other.
pub async fn files(app: &Arc<App>, r: &mut Req, path: &str) -> Option<R<Resp>> {
    let p: Vec<String> = path.split('/').map(crate::http::unescape).collect();
    let p: Vec<&str> = p.iter().map(String::as_str).collect();
    let (what, name) = match (r.method.as_str(), &p[..]) {
        ("PUT", ["server", "geoip"]) => ("geoip", ""),
        ("PUT", ["plugins", n]) => ("plugin", *n),
        ("GET", ["server", "backup", n]) => ("backup", *n),
        ("GET", ["server", "backups", n]) => ("stored", *n),
        ("PUT", ["server", "restore", n]) => ("restore", *n),
        _ => return None,
    };
    Some(async {
        let body = r.body.take();
        let me = auth::identify(app, r, b"")?.ok_or_else(|| E(401, "sign in first".into(), Some("unauthorized")))?;
        match what {
            "geoip" => {
                owner(&me)?;
                let f = receive(app, body, 512 << 20).await?;
                use_geoip(app, &me, f)?;
                Ok(json_reply(200, &server::view(app)))
            }
            "plugin" => {
                me.need("plugins.manage")?;
                let f = receive(app, body, 32 << 20).await?;
                let b = std::fs::read(&f);
                let _ = std::fs::remove_file(&f);
                let b = b.map_err(|e| E(500, e.to_string(), None))?;
                app.plugins.install(app, name, b).await.map_err(|e| E(400, e, Some("plugin_error")))?;
                log(app, &me, "plugin.install", Some(name), json!({}));
                Ok(json_reply(200, &json!({ "items": app.plugins.list() })))
            }
            "stored" => {
                owner(&me)?;
                let at = name.parse().map_err(|_| missing("no such backup"))?;
                let (b, n, file) = crate::schedule::fetch(app, at).await.map_err(|e| E(404, e, Some("not_found")))?;
                log(app, &me, "server.backup.download", Some(&file), json!({}));
                let mut resp = Resp::new(b);
                resp.headers_mut().insert("content-type", "application/octet-stream".parse().unwrap());
                Ok(with(resp, &[("content-length", &n.to_string()), ("content-disposition", &format!("attachment; filename=\"{file}\""))]))
            }
            "restore" => {
                owner(&me)?;
                let (_, pass, address) = app.admin.restore.lock().take().filter(|t| crate::util::ct_eq(t.0.as_bytes(), name.as_bytes())).ok_or_else(|| missing("start the restore again"))?;
                let mut body = body.ok_or_else(|| bad("no file"))?;
                let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<bytes::Bytes>>(8);
                let a = app.clone();
                let work = tokio::task::spawn_blocking(move || crate::backup::stage(&a.base, Upload(rx, Default::default()), Some(&pass), address));
                loop {
                    let x = match tokio::time::timeout(Duration::from_secs(60), body.frame()).await {
                        Ok(None) => break,
                        Ok(Some(Ok(f))) => f.into_data().map_or_else(|_| Ok(Default::default()), Ok),
                        _ => Err(std::io::Error::other("the upload broke off")),
                    };
                    // it stops listening once it knows the file is no good
                    if tx.send(x).await.is_err() {
                        break;
                    }
                }
                drop(tx);
                let (h, notes) = work.await.map_err(|e| E(500, e.to_string(), None))?.map_err(|e| E(400, e, Some("restore_error")))?;
                crate::log::info("backup", &format!("restoring \"{}\" with {} events, as asked by {}", h.name, h.events, crate::util::npub(&me.pk)));
                let a = app.clone();
                tokio::spawn(async move {
                    // the answer goes out first
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    a.restart.notify_one();
                });
                Ok(json_reply(200, &json!({ "header": h, "notes": notes })))
            }
            _ => {
                owner(&me)?;
                let ok = name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit());
                if app.admin.backup.lock().running {
                    return Err(E(409, "the backup isn't ready yet".into(), Some("conflict")));
                }
                let f = backup_path(app, name);
                let (body, n) = if ok { FileBody::open(&f, None, None).ok().flatten() } else { None }.ok_or_else(|| missing("this backup was already downloaded; make a new one"))?;
                // the open file stays readable until the download ends
                let _ = std::fs::remove_file(&f);
                let mut resp = Resp::new(body);
                resp.headers_mut().insert("content-type", "application/octet-stream".parse().unwrap());
                Ok(with(resp, &[("content-length", &n.to_string()), ("content-disposition", &format!("attachment; filename=\"{}\"", file_name(app)))]))
            }
        }
    }.await)
}
/// An upload, read from another thread.
struct Upload(tokio::sync::mpsc::Receiver<std::io::Result<bytes::Bytes>>, bytes::Bytes);
impl std::io::Read for Upload {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.1.is_empty() {
            match self.0.blocking_recv() {
                Some(b) => self.1 = b?,
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.1.len());
        out[..n].copy_from_slice(&self.1.split_to(n));
        Ok(n)
    }
}
#[derive(Default, Clone, Serialize)]
pub struct Backup {
    id: String,
    running: bool,
    /// bytes of the database read so far
    done: u64,
    total: u64,
    size: Option<u64>,
    error: Option<String>,
}
fn backup_path(app: &App, id: &str) -> PathBuf {
    app.base.data_dir.join(format!("backup-{id}.beamhop"))
}
fn file_name(app: &App) -> String {
    let url = app.cfg().url();
    let host: String = url.split("://").nth(1).unwrap_or("").chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' }).collect();
    format!("{host}-{}.beamhop", now())
}
fn job(app: &App) -> Value {
    let j = app.admin.backup.lock().clone();
    let mut v = serde_json::to_value(&j).unwrap();
    if j.size.is_some() {
        // gone once it was fetched
        v["url"] = if backup_path(app, &j.id).exists() { format!("{}/admin/api/server/backup/{}", app.cfg().url(), j.id).into() } else { Value::Null };
    }
    let (files, bytes) = app.blossom.totals();
    v["left"] = json!({ "files": files, "bytes": bytes, "storage": if matches!(crate::blossom::place::main(app), Storage::S3(_)) { "s3" } else { "disk" } });
    v
}
/// Removes uploads and backups nobody finished or fetched.
pub fn sweep(app: &App, older_than: Duration) {
    for f in std::fs::read_dir(&app.base.data_dir).into_iter().flatten().flatten() {
        let n = f.file_name().to_string_lossy().into_owned();
        let old = f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e >= older_than));
        if old && (n.starts_with("upload-") || n.starts_with("backup-")) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

pub async fn storage(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> R {
    owner(me)?;
    let parse = || serde_json::from_value::<Storage>(v["storage"].clone()).map_err(|e| bad(format!("storage: {e}")));
    let fail = |e: String| E(400, e, Some("storage_error"));
    match (m, p) {
        ("GET", ["storage"]) => {}
        ("POST", ["storage", "test"]) => {
            let ms = place::test(app, parse()?).await.map_err(fail)?;
            return Ok(json!({ "ok": true, "ms": ms }));
        }
        ("PUT", ["storage"]) => {
            auth::fresh(app, me, v).await?;
            let s = parse()?;
            let (seen, bring) = (s.view(), v["move"] == true);
            // finished even if the panel is closed meanwhile
            let a = app.clone();
            tokio::spawn(async move { place::switch(&a, s, bring).await }).await.map_err(|e| E(500, e.to_string(), None))?.map_err(fail)?;
            log(app, me, "storage.switch", None, json!({ "to": seen, "move": bring }));
        }
        ("POST", ["storage", "move"]) => {
            place::begin_move(app).await.map_err(fail)?;
            log(app, me, "storage.move", None, json!({}));
        }
        ("POST", ["storage", "stop"]) => {
            place::stop_move(app).await?;
            log(app, me, "storage.stop", None, json!({}));
        }
        _ => return Err(api::no_route()),
    }
    Ok(place::view(app))
}

pub async fn database(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> R {
    use crate::database::{self as db, Existing};
    owner(me)?;
    let fail = |e: String| E(400, e, Some("database_error"));
    let target = || {
        let was = db::state(&app.store).target;
        match v["url"].as_str().map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => {
                let schema = v["schema"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("beamhop");
                Ok(crate::pg::Target { url: u.into(), schema: schema.into() }.complete(was.as_ref()))
            }
            None => was.ok_or_else(|| bad("the address of the database is missing")),
        }
    };
    let a = app.clone();
    match (m, p) {
        ("GET", ["database"]) => {}
        ("POST", ["database", "test"]) => {
            let t = target()?;
            return tokio::task::spawn_blocking(move || db::test(&a, t)).await.map_err(|e| E(500, e.to_string(), None))?.map_err(fail);
        }
        ("PUT", ["database"]) => {
            auth::fresh(app, me, v).await?;
            let existing = match v["existing"].as_str() {
                None => Existing::Refuse,
                Some("erase") => Existing::Erase,
                Some("merge") => Existing::Merge,
                _ => return Err(bad("existing must be erase or merge")),
            };
            let switch = v["switch"] != false;
            match v["to"].as_str() {
                Some("postgres") => {
                    let t = target()?;
                    let shown = t.shown();
                    tokio::spawn(async move { db::to_postgres(&a, t, existing, switch).await }).await.map_err(|e| E(500, e.to_string(), None))?.map_err(fail)?;
                    log(app, me, "database.move", None, json!({ "to": shown, "switch": switch, "existing": v["existing"] }));
                }
                Some("builtin") => {
                    let force = v["force"] == true;
                    tokio::spawn(async move { db::to_builtin(&a, switch, force).await }).await.map_err(|e| E(500, e.to_string(), None))?.map_err(fail)?;
                    log(app, me, "database.move", None, json!({ "to": "builtin", "switch": switch, "force": force }));
                }
                _ => return Err(bad("to must be postgres or builtin")),
            }
        }
        ("POST", ["database", "stop"]) => {
            db::stop(app).await?;
            log(app, me, "database.stop", None, json!({}));
        }
        _ => return Err(api::no_route()),
    }
    Ok(db::view(app))
}

pub async fn handle(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> R {
    owner(me)?;
    match (m, p) {
        ("GET", ["server"]) => Ok(server::view(app)),
        ("PATCH", ["server"]) => {
            let mut o = v["values"].as_object().cloned().ok_or_else(|| bad("values must be an object"))?;
            // the address and the proxy decide who the relay takes people for
            auth::fresh(app, me, v).await?;
            server::update(app, &o).await.map_err(bad)?;
            if let Some(t) = o.get_mut("metricsToken").filter(|t| !t.is_null()) {
                *t = "(hidden)".into();
            }
            log(app, me, "server.update", None, json!({ "values": o }));
            Ok(server::view(app))
        }
        ("POST", ["server", "geoip"]) => {
            let f = fetch(app, v["url"].as_str().unwrap_or(""), 512 << 20).await?;
            use_geoip(app, me, f)?;
            Ok(server::view(app))
        }
        ("DELETE", ["server", "geoip"]) => {
            let _ = std::fs::remove_file(server::geoip_path(&app.base));
            app.geo.reload(&app.base);
            log(app, me, "server.geoip", None, json!({ "removed": true }));
            Ok(server::view(app))
        }
        ("GET", ["server", "log"]) => Ok(json!({ "items": crate::log::recent().into_iter().map(|(t, l, s)| json!({ "at": t, "level": l, "text": s })).collect::<Vec<_>>() })),
        ("POST", ["server", "run"]) => {
            let task = v["task"].as_str().unwrap_or("");
            let out = match task {
                "retention" => json!({ "deleted": crate::jobs::retention(app).await }),
                "search" => {
                    app.writer.run(crate::search::clear).await?;
                    json!({ "ok": true })
                }
                _ => return Err(bad("unknown task")),
            };
            log(app, me, "server.run", None, json!({ "task": task }));
            Ok(out)
        }
        ("GET", ["server", "backups"]) => Ok(crate::schedule::view(app)),
        ("PUT", ["server", "backups"]) => {
            auth::fresh(app, me, v).await?;
            crate::schedule::set(app, v).await.map_err(|e| E(400, e, Some("storage_error")))?;
            let s = crate::schedule::view(app);
            log(app, me, "server.backups", None, json!({ "enabled": s["enabled"], "minute": s["minute"], "keep": s["keep"], "s3": s["s3"], "newPassphrase": v["passphrase"].as_str().is_some_and(|p| !p.is_empty()) }));
            Ok(s)
        }
        ("POST", ["server", "backups"]) => {
            crate::schedule::begin(app).map_err(|e| E(409, e, Some("conflict")))?;
            log(app, me, "server.backups.run", None, json!({}));
            Ok(crate::schedule::view(app))
        }
        ("GET", ["server", "backup"]) => Ok(job(app)),
        ("POST", ["server", "backup"]) => {
            auth::fresh(app, me, v).await?;
            let pass = v["passphrase"].as_str().filter(|p| !p.is_empty()).map(String::from);
            if pass.as_ref().is_some_and(|p| p.chars().count() < 8) {
                return Err(bad("a passphrase needs at least 8 characters"));
            }
            let id = hex(&random::<8>());
            {
                let mut j = app.admin.backup.lock();
                if j.running {
                    return Err(E(409, "a backup is already being made".into(), Some("conflict")));
                }
                sweep(app, Duration::ZERO);
                *j = Backup { id: id.clone(), running: true, total: app.store.local_bytes(), ..Default::default() };
            }
            log(app, me, "server.backup", None, json!({ "encrypted": pass.is_some() }));
            let a = app.clone();
            tokio::task::spawn_blocking(move || {
                let f = backup_path(&a, &id);
                let r = crate::backup::write_file(&a, &f, pass.as_deref(), |n| a.admin.backup.lock().done = n);
                let mut j = a.admin.backup.lock();
                j.running = false;
                match r {
                    Ok(n) => j.size = Some(n),
                    Err(e) => {
                        crate::log::error("backup", &e);
                        j.error = Some(e);
                    }
                }
            });
            Ok(job(app))
        }
        // the choices first, then the file, which is sent to the address this returns
        ("POST", ["server", "restore"]) => {
            if me.agent.is_some() {
                return Err(forbidden("restoring works in the panel only", "forbidden"));
            }
            auth::fresh(app, me, v).await?;
            let address = match v["address"].as_str() {
                Some("keep") => crate::backup::Address::Keep,
                Some("here") => crate::backup::Address::Here,
                _ => return Err(bad("address must be keep or here")),
            };
            let id = hex(&random::<16>());
            *app.admin.restore.lock() = Some((id.clone(), v["passphrase"].as_str().unwrap_or("").into(), address));
            Ok(json!({ "id": id }))
        }
        ("DELETE", ["server", "restore"]) => {
            let p = app.base.data_dir.join("before-restore");
            tokio::task::block_in_place(|| std::fs::remove_dir_all(&p)).map_err(|_| missing("there is no data from before a restore"))?;
            log(app, me, "server.restore.forget", None, json!({}));
            Ok(server::view(app))
        }
        _ => Err(api::no_route()),
    }
}

/// Changes a group by publishing the event a group admin would, signed by the relay.
async fn control(app: &Arc<App>, id: &str, kind: u16, tags: Vec<Vec<String>>) -> R<()> {
    let mut t = Tags::default();
    t.push(["h", id]);
    tags.iter().for_each(|x| t.push(x));
    // two equal changes within a second are still two events
    t.push(["via", "admin panel", &hex(&random::<6>())]);
    let ev = Ev::sign(&app.key, kind, now(), t, String::new());
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.publish(ev, 0, crate::app::Src::Import { bypass: true }, Box::new(move |ok, m| drop(tx.send((ok, m)))));
    match rx.await {
        Ok((true, _)) => Ok(()),
        Ok((false, m)) => Err(bad(m.split_once(": ").map_or(m.clone(), |x| x.1.to_string()))),
        Err(_) => Err(E(500, "the change was lost".into(), None)),
    }
}
fn metadata(v: &Value, was: &Value) -> R<Vec<Vec<String>>> {
    let mut t = vec![];
    for k in ["name", "about", "picture"] {
        let s = v.get(k).unwrap_or(&was[k]).as_str().unwrap_or("").trim();
        if s.chars().count() > 2000 {
            return Err(bad(format!("{k} is too long")));
        }
        if !s.is_empty() {
            t.push(vec![k.to_string(), s.to_string()]);
        }
    }
    for k in ["private", "closed", "restricted", "hidden"] {
        if v.get(k).unwrap_or(&was[k]) == true {
            t.push(vec![k.to_string()]);
        }
    }
    Ok(t)
}
/// Creating and editing groups; None when the path isn't one of these.
pub async fn groups(app: &Arc<App>, me: &Me, m: &str, p: &[&str], v: &Value) -> Option<R> {
    if !matches!((m, p), ("POST", ["groups"]) | ("PATCH", ["groups", _]) | ("PUT" | "DELETE", ["groups", _, "members", _])) {
        return None;
    }
    Some(async {
        me.need("groups.manage")?;
        if !app.settings().groups.enabled {
            return Err(bad("groups are turned off in the settings"));
        }
        let person = |pk: &Key32, roles: &[&str]| vec![[&["p".to_string(), hex(pk)][..], &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()].concat()];
        let id = match p {
            ["groups"] => {
                let id = v["id"].as_str().map(str::trim).filter(|i| !i.is_empty()).map_or_else(|| hex(&random::<8>()), String::from);
                let admin = v["admin"].as_str().map_or(Ok(me.pk), api::pubkey)?;
                control(app, &id, 9007, metadata(v, &Value::Null)?).await?;
                control(app, &id, 9000, person(&admin, &["admin"])).await?;
                control(app, &id, 9001, person(&app.pubkey, &[])).await?;
                log(app, me, "group.create", Some(&id), json!({ "admin": hex(&admin) }));
                id
            }
            ["groups", id] => {
                let was = app.groups.get(id).ok_or_else(|| missing("no such group"))?;
                control(app, id, 9002, metadata(v, &was)?).await?;
                log(app, me, "group.update", Some(id), v.clone());
                id.to_string()
            }
            ["groups", id, _, who] => {
                let pk = api::pubkey(who)?;
                if m == "DELETE" {
                    control(app, id, 9001, person(&pk, &[])).await?;
                } else {
                    let roles: Vec<&str> = v["roles"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    control(app, id, 9000, person(&pk, &roles)).await?;
                }
                log(app, me, if m == "DELETE" { "group.member.remove" } else { "group.member.put" }, Some(id), json!({ "pubkey": hex(&pk), "roles": v["roles"] }));
                id.to_string()
            }
            _ => unreachable!(),
        };
        app.groups.get(&id).ok_or_else(|| missing("no such group"))
    }.await)
}
