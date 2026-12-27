//! Command line.
use crate::app::{App, Src, VERSION};
use crate::config::Config;
use crate::event::Ev;
use crate::filter::Filter;
use crate::users::{Role, Status};
use crate::util::{Key32, hex, npub, parse_pubkey};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const HELP: &str = "beamhop - Nostr relay, Blossom media server and admin panel

  beamhop [start]                       run the server (default)
  beamhop init [--force]                write beamhop.config.json
  beamhop admin add <npub|hex> [--role owner|admin|moderator|viewer]
  beamhop admin remove <npub|hex>       remove the role, sign-ins and sessions
  beamhop admin password <npub|hex>     set a password (read from stdin)
  beamhop user ban|unban <npub|hex> [--reason text]
  beamhop settings ['<json>']           show the runtime settings, or change some
  beamhop server reset                  undo the server settings made in the admin panel
  beamhop export [--filter '<json>']    write events as JSON lines to stdout
  beamhop import [--skip-policies]      read events as JSON lines from stdin
  beamhop backup <file|-> [--encrypt]   save everything but the uploaded files; the server may keep running
  beamhop restore <file|-> [--address keep|here]
                                        continue from a backup on this server, which must be stopped. keep: the relay
                                        keeps its address (default), here: it takes the one configured on this server
  beamhop compact <folder>              write a compacted copy of the database
  beamhop --version | --help

Options: -c/--config <file>  -p/--port <n>  --host <addr>  --public-url <url>  --data-dir <folder>
         --owner <npub|hex> (repeatable)  --plugins-dir <folder>  --trust-proxy  --log-level <level>

The passphrase of a backup is read from BEAMHOP_PASSPHRASE, or asked for.
Stop the server before commands that change its database, or use the admin panel.
";

struct Args {
    words: Vec<String>,
    config: Option<PathBuf>,
    flags: Vec<(String, String)>,
    options: Vec<(String, String)>,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args { words: vec![], config: None, flags: vec![], options: vec![] };
    let mut owners: Vec<String> = vec![];
    let mut it = args;
    while let Some(x) = it.next() {
        if !x.starts_with('-') || x == "-" {
            a.words.push(x);
            continue;
        }
        let (name, inline) = match x.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (x, None),
        };
        let mut val = || inline.clone().or_else(|| it.next()).ok_or_else(|| format!("{name} needs a value"));
        match name.as_str() {
            "-c" | "--config" => a.config = Some(val()?.into()),
            "-p" | "--port" => a.flags.push(("port".into(), val()?)),
            "--host" => a.flags.push(("host".into(), val()?)),
            "--public-url" => a.flags.push(("publicUrl".into(), val()?)),
            "--data-dir" => a.flags.push(("dataDir".into(), val()?)),
            "--plugins-dir" => a.flags.push(("pluginsDir".into(), val()?)),
            "--log-level" => a.flags.push(("logLevel".into(), val()?)),
            "--trust-proxy" => a.flags.push(("trustProxy".into(), "true".into())),
            "--owner" => owners.push(val()?),
            "--role" | "--reason" | "--filter" | "--address" => {
                let v = val()?;
                a.options.push((name, v));
            }
            "--force" | "--skip-policies" | "--encrypt" => a.options.push((name, String::new())),
            "-h" | "--help" => a.words = vec!["help".into()],
            "-V" | "--version" => a.words = vec!["version".into()],
            _ => return Err(format!("unknown option {name}")),
        }
    }
    if !owners.is_empty() {
        a.flags.push(("owners".into(), owners.join(",")));
    }
    Ok(a)
}

pub fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("beamhop: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let a = parse(std::env::args().skip(1))?;
    let words: Vec<&str> = a.words.iter().map(String::as_str).collect();
    let opt = |n: &str| a.options.iter().find(|o| o.0 == n).map(|o| o.1.clone());
    match words.first().copied().unwrap_or("start") {
        "help" => {
            print!("{HELP}");
            return Ok(());
        }
        "version" => {
            println!("beamhop {VERSION}");
            return Ok(());
        }
        "init" => {
            let p = a.config.unwrap_or_else(|| "beamhop.config.json".into());
            if p.exists() && opt("--force").is_none() {
                return Err(format!("{} already exists (use --force to replace it)", p.display()));
            }
            let c = serde_json::json!({ "port": 3334, "publicUrl": "http://localhost:3334", "dataDir": "./data", "owners": [] });
            std::fs::write(&p, serde_json::to_string_pretty(&c).unwrap() + "\n").map_err(|e| format!("{}: {e}", p.display()))?;
            println!("wrote {}", p.display());
            return Ok(());
        }
        _ => {}
    }
    let cfg = Config::load(a.config.as_deref(), std::env::vars(), a.flags)?;
    crate::log::init(&cfg.log_level, cfg.log_format == "json");
    let mut b = tokio::runtime::Builder::new_multi_thread();
    if cfg.workers > 0 {
        b.worker_threads(cfg.workers);
    }
    // large files are read and written by a few blocking threads that end when idle
    let rt = b.enable_all().max_blocking_threads(32).thread_keep_alive(Duration::from_secs(5)).thread_stack_size(1 << 20).build().map_err(|e| e.to_string())?;
    let key = |i: usize| -> Result<Key32, String> {
        let s = words.get(i).ok_or("missing public key")?;
        parse_pubkey(s).ok_or_else(|| format!("\"{s}\" is not an npub or hex public key"))
    };
    let _in = rt.enter();
    match words[..] {
        [] | ["start"] => return rt.block_on(start(cfg)),
        ["restore", from] => {
            let _lock = crate::backup::lock(&cfg).map_err(|e| format!("{e}; stop it first, or restore on the Server page"))?;
            let address = match opt("--address").as_deref() {
                None | Some("keep") => crate::backup::Address::Keep,
                Some("here") => crate::backup::Address::Here,
                _ => return Err("--address must be keep or here".into()),
            };
            let open = || -> Result<Box<dyn std::io::Read>, String> {
                if from == "-" { Ok(Box::new(std::io::stdin())) } else { Ok(Box::new(std::fs::File::open(from).map_err(|e| format!("{from}: {e}"))?)) }
            };
            let mut pass = std::env::var("BEAMHOP_PASSPHRASE").ok();
            let mut r = crate::backup::stage(&cfg, open()?, pass.as_deref(), address.clone());
            if from != "-" && pass.is_none() && r.as_ref().is_err_and(|e| e.contains("needs its passphrase")) {
                pass = Some(ask("Passphrase: ")?);
                r = crate::backup::stage(&cfg, open()?, pass.as_deref(), address);
            }
            let (h, notes) = r?;
            crate::backup::finish(&cfg)?;
            println!("restored \"{}\" with {} events; start the server to go on", h.name, h.events);
            notes.iter().for_each(|n| println!("- {n}"));
            return Ok(());
        }
        _ => {}
    }
    let (app, writer) = App::open(cfg, rt.handle().clone())?;
    let r: Result<(), String> = rt.block_on(async {
        let save = |pk: Key32, f: &dyn Fn(&mut crate::users::User)| {
            let u = app.users.edit(&pk, f);
            app.writer.run(move |w| crate::users::persist(w, &pk, &u))
        };
        match words[..] {
            ["admin", "add", _] => {
                let pk = key(2)?;
                let role: Role = serde_json::from_value(opt("--role").unwrap_or("admin".into()).into()).map_err(|_| "role must be owner, admin, moderator or viewer")?;
                save(pk, &|u| u.role = Some(role)).await?;
                println!("{} is now {}", npub(&pk), serde_json::to_value(role).unwrap().as_str().unwrap());
            }
            ["admin", "remove", _] => {
                let pk = key(2)?;
                save(pk, &|u| u.role = None).await?;
                crate::admin::forget_logins(&app, pk).await?;
                println!("{} no longer has a role", npub(&pk));
            }
            ["admin", "password", _] => {
                let pk = key(2)?;
                eprint!("New password for {}: ", npub(&pk));
                let mut s = String::new();
                std::io::stdin().read_line(&mut s).map_err(|e| e.to_string())?;
                crate::admin::set_password(&app, pk, s.trim_end_matches(['\n', '\r'])).await?;
                eprintln!("password set");
            }
            ["user", "ban", _] => {
                let (pk, why) = (key(2)?, opt("--reason"));
                save(pk, &|u| {
                    u.status = Status::Banned;
                    u.ban_reason = why.clone();
                    u.allowed = false;
                }).await?;
                println!("banned {}", npub(&pk));
            }
            ["user", "unban", _] => {
                let pk = key(2)?;
                save(pk, &|u| {
                    u.status = Status::Active;
                    u.denied = false;
                    u.ban_reason = None;
                }).await?;
                println!("unbanned {}", npub(&pk));
            }
            ["settings"] => println!("{}", serde_json::to_string_pretty(&**app.settings()).unwrap()),
            ["settings", patch] => {
                let v = serde_json::from_str(patch).map_err(|e| format!("not JSON: {e}"))?;
                app.update_settings(&v).await?;
            }
            ["server", "reset"] => {
                let old = app.store.kv_get::<crate::server::StorageState>("server", "storage");
                app.writer.run(|w| w.kv_del("server", "config")).await?;
                println!("server settings are as configured again");
                if old.is_some() {
                    println!("storage was left alone, as files would get lost; change it on the Storage page");
                }
            }
            ["export"] => {
                let f = match opt("--filter") {
                    Some(s) => {
                        let v = serde_json::from_str(&s).map_err(|e| format!("--filter: {e}"))?;
                        Filter::parse(&v, app.store.seed)?
                    }
                    None => Filter::all(),
                };
                if f.search.is_some() {
                    return Err("search filters can't be exported".into());
                }
                let mut out = std::io::BufWriter::new(std::io::stdout().lock());
                let max = f.limit.unwrap_or(u32::MAX);
                app.store.query(vec![f], max, |e| {
                    let _ = out.write_all(e.json()).and_then(|_| out.write_all(b"\n"));
                }).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())?;
            }
            ["import"] => {
                let _lock = match app.store.remote() {
                    Some(_) => Some(crate::backup::lock(&app.base).map_err(|e| format!("{e}; stop it first, or publish the events to it"))?),
                    None => None,
                };
                let t = Instant::now();
                let r = import(&app, std::io::stdin().lines().map_while(Result::ok), opt("--skip-policies").is_some());
                eprintln!("imported {}, already stored {}, refused {} in {:.1} s", r.0, r.1, r.2, t.elapsed().as_secs_f64());
            }
            ["backup", to] => {
                crate::backup::same_config(&app)?;
                let pass = match std::env::var("BEAMHOP_PASSPHRASE").ok().filter(|p| !p.is_empty()) {
                    None if opt("--encrypt").is_some() => Some(ask("Passphrase: ")?),
                    p => p,
                };
                if to == "-" {
                    crate::backup::write(&app, std::io::stdout().lock(), pass.as_deref(), |_| {}).map(drop)?;
                } else {
                    let n = crate::backup::write_file(&app, std::path::Path::new(to), pass.as_deref(), |_| {})?;
                    println!("wrote {to} ({:.1} MB{})", n as f64 / 1e6, if pass.is_some() { ", encrypted" } else { ", not encrypted: it holds the relay's key and other secrets" });
                }
                let (files, _) = app.blossom.stored(&app.store);
                if files > 0 {
                    eprintln!("{} not part of it", if files == 1 { "1 uploaded file is".into() } else { format!("{files} uploaded files are") });
                }
            }
            ["compact", dir] => {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                let to = PathBuf::from(dir).join("data.mdb");
                if to.exists() {
                    return Err(format!("{} already exists", to.display()));
                }
                app.store.env.copy_to_path(&to, heed::CompactionOption::Enabled).map_err(|e| e.to_string())?;
                println!("wrote {}", to.display());
            }
            _ => return Err("unknown command; see beamhop --help".into()),
        }
        Ok(())
    });
    app.writer.stop();
    let _ = writer.join();
    if let Some(pg) = app.store.remote() {
        pg.release();
    }
    r
}

/// Verifies and stores JSON lines on all cores. Returns (stored, already there, refused).
pub fn import(app: &Arc<App>, lines: impl Iterator<Item = String>, bypass: bool) -> (usize, usize, usize) {
    let counts: Arc<[std::sync::atomic::AtomicUsize; 4]> = Default::default();
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1024);
    let rx = parking_lot::Mutex::new(rx);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get()) {
            s.spawn(|| {
                loop {
                    let Ok(line) = rx.lock().recv() else { return };
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(ev) = Ev::parse(line.trim()) else {
                        counts[2].fetch_add(1, Relaxed);
                        continue;
                    };
                    while app.writer.queued() > 20_000 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let c = counts.clone();
                    counts[3].fetch_add(1, Relaxed);
                    app.publish(ev, line.len(), Src::Import { bypass }, Box::new(move |ok, m| {
                        c[if !ok { 2 } else if m.starts_with("duplicate") { 1 } else { 0 }].fetch_add(1, Relaxed);
                        c[3].fetch_sub(1, Relaxed);
                    }));
                }
            });
        }
        for l in lines {
            if tx.send(l).is_err() {
                break;
            }
        }
        drop(tx);
    });
    while counts[3].load(Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(2));
    }
    (counts[0].load(Relaxed), counts[1].load(Relaxed), counts[2].load(Relaxed))
}

fn ask(what: &str) -> Result<String, String> {
    eprint!("{what}");
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).map_err(|e| e.to_string())?;
    let s = s.trim_end_matches(['\n', '\r']);
    if s.is_empty() { Err("a passphrase is needed".into()) } else { Ok(s.into()) }
}

/// Replaces this process by a new one, so it works however the server was started.
fn again() -> String {
    use std::os::unix::process::CommandExt;
    let p = std::env::current_exe().unwrap_or_default();
    // Linux adds this when the program was updated meanwhile
    let p = PathBuf::from(p.to_string_lossy().trim_end_matches(" (deleted)"));
    std::process::Command::new(p).args(std::env::args_os().skip(1)).exec().to_string()
}

async fn start(cfg: Config) -> Result<(), String> {
    raise_file_limit();
    let _lock = crate::backup::lock(&cfg)?;
    if crate::backup::finish(&cfg)? {
        crate::log::info("backup", "restored; the data from before is in the before-restore folder");
    }
    crate::backup::clean(&cfg);
    let listener = crate::http::listen(&cfg.host, cfg.port)?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let budget = Duration::from_millis(cfg.shutdown_timeout_ms);
    let (app, writer) = App::open(cfg, tokio::runtime::Handle::current())?;
    crate::backup::remember(&app);
    crate::jobs::start(&app);
    crate::schedule::start(&app);
    crate::database::start(&app);
    crate::admin::start(&app);
    crate::blossom::start(&app);
    crate::plugins::start(&app);
    if app.cfg().admin && app.users.owners().is_empty() && !app.users.all().iter().any(|u| u.1.role == Some(Role::Owner)) {
        crate::log::warn("admin", "no owner yet: set BEAMHOP_OWNERS=npub1... or run `beamhop admin add npub1... --role owner`");
    }
    crate::log::info("server", &format!("beamhop {VERSION} listening on {addr} as {} ({} events, relay key {})", app.cfg().ws_url(), app.store.len(), &hex(&app.pubkey)[..8]));
    let server = tokio::spawn(crate::http::run(app.clone(), listener));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| e.to_string())?;
    let restart = tokio::select! {
        _ = term.recv() => false,
        _ = tokio::signal::ctrl_c() => false,
        _ = app.restart.notified() => true,
    };
    crate::log::info("server", if restart { "restarting" } else { "shutting down" });
    let t = Instant::now();
    app.stopping.store(true, Relaxed);
    // finish what's in flight, then say goodbye
    while t.elapsed() < budget / 2 && (app.writer.queued() > 0 || crate::http::ACTIVE.load(Relaxed) > 0) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server.abort();
    drop(crate::jobs::flush_seen(&app));
    let flush = app.metrics.flush();
    let _ = tokio::time::timeout(budget / 4, app.writer.run(flush)).await;
    app.hub.all().iter().for_each(|c| c.close(1001, "relay is shutting down"));
    while t.elapsed() < budget * 3 / 4 && !app.hub.conns.read().is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    app.pool.stop();
    app.writer.stop();
    let _ = tokio::task::spawn_blocking(move || writer.join()).await;
    crate::database::close(&app);
    crate::log::info("server", "stopped");
    if restart {
        let e = again();
        crate::log::error("server", &format!("could not restart by itself: {e}"));
        // whatever watches over the server starts it again
        std::process::exit(1);
    }
    // connections still open would keep the runtime waiting
    std::process::exit(0)
}

fn raise_file_limit() {
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: both calls only read or fill the struct we own
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 {
            l.rlim_cur = if cfg!(target_os = "macos") { l.rlim_max.min(10_240) } else { l.rlim_max.min(1 << 20) };
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
}
