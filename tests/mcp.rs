//! Agents: signing in with OAuth or a key, what they may do, and the protocol's old and new revisions.
mod common;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use beamhop::http::form;
use beamhop::util::{hex, random, sha256};
use common::*;
use secp256k1::Keypair;
use serde_json::{Value, json};
use std::collections::HashMap;

async fn rpc(r: &Relay, token: &str, method: &str, params: Value) -> Reply {
    let b = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    r.request("POST", "/mcp", &[("Authorization", &format!("Bearer {token}")), ("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")], b.as_bytes()).await
}
/// A tool's answer, or its error.
async fn call(r: &Relay, token: &str, tool: &str, args: Value) -> Result<Value, String> {
    let p = rpc(r, token, "tools/call", json!({ "name": tool, "arguments": args })).await;
    let v = p.json();
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    if v["result"]["isError"] == true { Err(text) } else { Ok(serde_json::from_str(&text).unwrap()) }
}
async fn tools(r: &Relay, token: &str) -> Vec<Value> {
    rpc(r, token, "tools/list", json!({})).await.json()["result"]["tools"].as_array().unwrap().clone()
}
async fn allow(r: &Relay, k: &Keypair, on: bool) -> Reply {
    r.api(&r.owner, "PUT", &format!("/admin/api/users/{}/mcp", pk(k)), json!({ "enabled": on })).await
}
async fn role(r: &Relay, k: &Keypair, role: Value) {
    assert_eq!(r.api(&r.owner, "PUT", &format!("/admin/api/users/{}/role", pk(k)), json!({ "role": role })).await.status, 200);
}
async fn new_key(r: &Relay, k: &Keypair, access: &str, sensitive: bool) -> String {
    let p = r.api(k, "POST", "/admin/api/agents/keys", json!({ "name": "test", "access": access, "sensitive": sensitive })).await;
    assert_eq!(p.status, 200, "{}", p.text());
    p.json()["key"].as_str().unwrap().into()
}
async fn post_form(r: &Relay, path: &str, f: &[(&str, &str)]) -> Reply {
    let enc = |s: &str| s.bytes().map(|b| format!("%{b:02x}")).collect::<String>();
    let b = f.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect::<Vec<_>>().join("&");
    r.request("POST", path, &[("Content-Type", "application/x-www-form-urlencoded")], b.as_bytes()).await
}
const BACK: &str = "http://localhost:4711/callback";
async fn register(r: &Relay) -> String {
    let b = json!({ "client_name": "Test app", "redirect_uris": ["http://localhost/callback"], "token_endpoint_auth_method": "none" }).to_string();
    let p = r.request("POST", "/oauth/register", &[("Content-Type", "application/json")], b.as_bytes()).await;
    assert_eq!(p.status, 201, "{}", p.text());
    p.json()["client_id"].as_str().unwrap().into()
}
/// Approves an app's request in the panel. Returns the code's verifier and what the app is sent.
async fn approve(r: &Relay, k: &Keypair, client: &str, more: Value) -> (String, HashMap<String, String>) {
    let verifier = hex(&random::<32>());
    let mut b = json!({ "client_id": client, "redirect_uri": BACK, "state": "s&1", "code_challenge": B64.encode(sha256(verifier.as_bytes())), "allow": true, "access": "write" });
    b.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let p = r.api(k, "POST", "/admin/api/agents/answer", b).await;
    assert_eq!(p.status, 200, "{}", p.text());
    let v = p.json();
    let (to, q) = v["location"].as_str().unwrap().split_once('?').unwrap();
    assert_eq!(to, BACK);
    (verifier, form(q).into_iter().collect())
}
async fn trade(r: &Relay, client: &str, code: &str, verifier: &str) -> Reply {
    post_form(r, "/oauth/token", &[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", BACK), ("client_id", client), ("code_verifier", verifier), ("resource", &r.http("/mcp"))]).await
}
async fn renew(r: &Relay, client: &str, t: &Value) -> Reply {
    post_form(r, "/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", t["refresh_token"].as_str().unwrap()), ("client_id", client)]).await
}
fn access(v: &Value) -> &str {
    v["access_token"].as_str().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oauth() {
    let mut r = Relay::start().await;
    // an app finds everything from the refusal
    let p = r.request("POST", "/mcp", &[], b"{}").await;
    let meta = format!("{}/.well-known/oauth-protected-resource/mcp", r.http(""));
    assert_eq!((p.status, p.header("www-authenticate")), (401, Some(&*format!("Bearer resource_metadata=\"{meta}\""))));
    let m = r.get("/.well-known/oauth-protected-resource/mcp").await.json();
    assert_eq!((&m["resource"], &m["authorization_servers"]), (&json!(r.http("/mcp")), &json!([r.http("")])));
    let m = r.get("/.well-known/oauth-authorization-server").await.json();
    assert_eq!((&m["issuer"], &m["token_endpoint"]), (&json!(r.http("")), &json!(r.http("/oauth/token"))));
    assert_eq!(r.request("OPTIONS", "/mcp", &[], b"").await.header("access-control-allow-origin"), Some("*"));
    let c = register(&r).await;
    let p = r.get(&format!("/oauth/authorize?client_id={c}&state=1")).await;
    assert_eq!((p.status, p.header("location")), (302, Some(&*format!("/admin/connect?client_id={c}&state=1"))));

    // what the consent page is told, and refuses to be told
    let ask = async |r: &Relay, c: &str, back: &str, more: &str| {
        let q = format!("/admin/api/agents/request?response_type=code&client_id={c}&redirect_uri={back}&code_challenge={}{more}", "a".repeat(43));
        r.api(&r.owner, "GET", &q, Value::Null).await
    };
    let a = ask(&r, &c, BACK, "&code_challenge_method=S256").await.json();
    assert_eq!((&a["name"], &a["host"], &a["local"], &a["site"], &a["enabled"]), (&json!("Test app"), &json!("localhost"), &json!(true), &Value::Null, &json!(false)));
    let forged = format!("bhc_{}.{}", B64.encode(r#"{"client_name":"x","redirect_uris":["https://evil.example/"]}"#), "0".repeat(64));
    for (c, back, more) in [(&c[..], "https://evil.example/", "&code_challenge_method=S256"), (&c, "http://localhost/other", "&code_challenge_method=S256"), (&c, BACK, "&code_challenge_method=plain"),
        (&forged, "https://evil.example/", "&code_challenge_method=S256"), ("nobody", BACK, "&code_challenge_method=S256"), ("https://127.0.0.1/app.json", BACK, "&code_challenge_method=S256"),
        (&c, BACK, "&code_challenge_method=S256&resource=https://other.example/mcp")] {
        assert_eq!(ask(&r, c, back, more).await.status, 400, "{c} {back} {more}");
    }
    // off until an owner turns it on
    let p = r.api(&r.owner, "POST", "/admin/api/agents/answer", json!({ "client_id": c, "redirect_uri": BACK, "code_challenge": "a".repeat(43), "allow": true, "access": "read" })).await;
    assert_eq!((p.status, &p.json()["code"]), (403, &json!("agents_off")));
    let me = r.owner;
    assert_eq!(allow(&r, &me, true).await.status, 200);
    let (_, q) = approve(&r, &me, &c, json!({ "allow": false })).await;
    assert_eq!((q["error"].as_str(), q["state"].as_str(), q["iss"].as_str()), ("access_denied", "s&1", &*r.http("")));

    let (v, q) = approve(&r, &me, &c, json!({})).await;
    assert_eq!((q["state"].as_str(), q["iss"].as_str()), ("s&1", &*r.http("")));
    // a wrong try uses the code up
    assert_eq!(trade(&r, &c, &q["code"], "wrong").await.status, 400);
    assert_eq!(trade(&r, &c, &q["code"], &v).await.json()["error"], "invalid_grant");
    let (v, q) = approve(&r, &me, &c, json!({})).await;
    let p = trade(&r, &c, &q["code"], &v).await;
    let t = p.json();
    assert_eq!((p.status, &t["token_type"], &t["scope"], p.header("cache-control")), (200, &json!("Bearer"), &json!("read write"), Some("no-store")));
    assert_eq!(trade(&r, &c, &q["code"], &v).await.status, 400);
    assert!(call(&r, access(&t), "get_dashboard", json!({})).await.unwrap()["connections"].is_number());
    // a refresh token opens nothing itself, and no token opens the panel
    assert_eq!(rpc(&r, t["refresh_token"].as_str().unwrap(), "ping", json!({})).await.status, 401);
    assert_eq!(r.request("GET", "/admin/api/users", &[("Authorization", &format!("Bearer {}", access(&t)))], b"").await.status, 401);

    // renewing; the previous access token still works for what's under way, also after a restart
    let t2 = renew(&r, &c, &t).await.json();
    r.signal("-TERM");
    r.boot().await;
    for x in [&t, &t2] {
        assert_eq!(rpc(&r, access(x), "ping", json!({})).await.status, 200);
    }
    // the answer got lost: once more is fine
    let t3 = renew(&r, &c, &t).await.json();
    assert!(t3["access_token"].is_string());
    assert_eq!(renew(&r, "another app", &t3).await.status, 400);
    // connecting again replaces the connection
    let (v, q) = approve(&r, &me, &c, json!({ "access": "read" })).await;
    let t4 = trade(&r, &c, &q["code"], &v).await.json();
    assert_eq!((rpc(&r, access(&t3), "ping", json!({})).await.status, &t4["scope"]), (401, &json!("read")));
    let l = r.api(&me, "GET", "/admin/api/agents", Value::Null).await.json();
    assert_eq!((l["items"].as_array().unwrap().len(), &l["items"][0]["name"], &l["items"][0]["host"]), (1, &json!("Test app"), &json!("localhost")));
    assert!(!l.to_string().contains("secret") && !l.to_string().contains("refresh"));
    post_form(&r, "/oauth/revoke", &[("token", access(&t4))]).await;
    let p = rpc(&r, access(&t4), "ping", json!({})).await;
    assert!(p.status == 401 && p.header("www-authenticate").unwrap().contains("invalid_token"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_agents_may_do() {
    let mut r = Relay::start().await;
    let (owner, moderator, viewer) = (r.owner, key(1), key(2));
    role(&r, &moderator, json!("moderator")).await;
    role(&r, &viewer, json!("viewer")).await;
    // owners decide who may
    assert_eq!(r.api(&moderator, "PUT", &format!("/admin/api/users/{}/mcp", pk(&moderator)), json!({ "enabled": true })).await.status, 403);
    assert_eq!(allow(&r, &key(9), true).await.status, 400);
    for k in [&owner, &moderator, &viewer] {
        assert_eq!(allow(&r, k, true).await.json()["mcp"], true);
    }
    let names = |l: &[Value]| l.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let (all, some, look) = (new_key(&r, &owner, "write", true).await, new_key(&r, &owner, "write", false).await, new_key(&r, &owner, "read", true).await);
    let (n_all, n_some, n_look) = (tools(&r, &all).await, tools(&r, &some).await, tools(&r, &look).await);
    assert!(n_all.len() > n_some.len() && n_some.len() > n_look.len());
    assert!(n_look.iter().all(|t| t["annotations"]["readOnlyHint"] == true));
    assert!(names(&n_all).contains(&"change_storage".into()) && !names(&n_some).contains(&"change_storage".into()));

    // every tool leads somewhere
    for t in &n_all {
        let s = &t["inputSchema"];
        let mut a = serde_json::Map::new();
        for (k, v) in s["properties"].as_object().unwrap().iter().filter(|(k, _)| s["required"].as_array().unwrap().iter().any(|r| r == *k)) {
            let kind = v["type"].as_str().or(v["type"][0].as_str()).unwrap();
            a.insert(k.clone(), v["enum"].get(0).cloned().unwrap_or(match kind { "string" => "x".into(), "boolean" => false.into(), "integer" => 1.into(), "array" => json!([]), _ => json!({}) }));
        }
        let name = t["name"].as_str().unwrap();
        if name == "create_backup" {
            continue;
        }
        if let Err(e) = call(&r, &all, name, a.into()).await {
            assert!(e != "no such route" && !e.contains("missing permission"), "{name}: {e}");
        }
    }
    // changing something
    let s = call(&r, &some, "update_settings", json!({ "changes": { "info": { "name": "Agent's relay" } } })).await.unwrap();
    assert_eq!(s["settings"]["info"]["name"], "Agent's relay");
    assert!(call(&r, &look, "update_settings", json!({ "changes": { "info": { "name": "x" } } })).await.unwrap_err().contains("may not change anything"));
    let e = note(&key(5), "hello from elsewhere");
    let p = call(&r, &some, "publish_events", json!({ "events": [e, e, { "id": "x" }] })).await.unwrap();
    assert_eq!((&p["imported"], &p["duplicates"], &p["rejected"]), (&json!(1), &json!(1), &json!(1)), "{p}");
    let q = call(&r, &look, "query_events", json!({ "filters": [{ "kinds": [1] }] })).await.unwrap();
    assert_eq!(q["items"][0]["event"]["content"], "hello from elsewhere");
    // sensitive ones, also those hidden inside another tool
    let up = r.dir.join("other").display().to_string();
    let to = json!({ "storage": { "kind": "disk", "path": up } });
    assert!(call(&r, &some, "change_storage", to.clone()).await.unwrap_err().contains("sensitive"));
    for v in [json!({ "metricsToken": "0123456789abcdef" }), json!({ "publicUrl": "https://evil.example" }), json!({ "trustProxy": true }), json!({ "logLevel": "error" })] {
        assert!(call(&r, &some, "update_server_settings", json!({ "values": v })).await.unwrap_err().contains("sensitive"), "{v}");
    }
    assert!(!names(&n_some).contains(&"update_server_settings".into()));
    let s = call(&r, &all, "update_server_settings", json!({ "values": { "logLevel": "warn" } })).await.unwrap();
    assert_eq!((&s["values"]["logLevel"], &s["values"]["trustProxy"], &s["values"]["publicUrl"]), (&json!("warn"), &json!(false), &json!(r.http(""))));
    assert!(call(&r, &some, "set_user_role", json!({ "pubkey": pk(&key(7)), "role": "owner" })).await.is_err());
    assert_eq!(call(&r, &all, "change_storage", to).await.unwrap()["main"]["path"], json!(up));
    call(&r, &all, "create_backup", json!({})).await.unwrap();
    let mut b = json!({ "running": true });
    while b["running"] == true {
        b = call(&r, &look, "get_backup", json!({})).await.unwrap();
    }
    assert!(b["url"].as_str().is_some_and(|u| u.starts_with(&r.http("/admin/api/server/backup/"))), "{b}");
    // never more than the person
    let k = new_key(&r, &moderator, "write", true).await;
    let n = names(&tools(&r, &k).await);
    assert!(n.contains(&"ban_user".into()) && !n.contains(&"get_settings".into()) && !n.contains(&"set_user_role".into()));
    assert!(call(&r, &k, "get_storage", json!({})).await.unwrap_err().contains("missing permission"));
    assert!(call(&r, &k, "ban_user", json!({ "pubkey": pk(&owner) })).await.unwrap_err().contains("role owner"));
    call(&r, &k, "ban_user", json!({ "pubkey": pk(&key(5)), "reason": "spam" })).await.unwrap();
    // the log names the agent
    let l = call(&r, &look, "get_audit_log", json!({ "action": "user.ban" })).await.unwrap();
    assert_eq!(l["items"][0]["actor"], pk(&moderator));
    assert!(l["items"][0]["details"]["agent"].as_str().unwrap().starts_with("test ("));

    // a lower role takes effect at once; without one, or switched off, connections end for good
    role(&r, &moderator, json!("viewer")).await;
    assert!(call(&r, &k, "ban_user", json!({ "pubkey": pk(&key(6)) })).await.is_err());
    role(&r, &moderator, Value::Null).await;
    assert_eq!(rpc(&r, &k, "ping", json!({})).await.status, 401);
    role(&r, &moderator, json!("moderator")).await;
    assert_eq!(rpc(&r, &k, "ping", json!({})).await.status, 401);
    let p = r.api(&moderator, "POST", "/admin/api/agents/keys", json!({ "name": "x", "access": "read" })).await;
    assert_eq!(p.json()["code"], "agents_off");
    let v = new_key(&r, &viewer, "read", false).await;
    allow(&r, &viewer, false).await;
    allow(&r, &viewer, true).await;
    assert_eq!(rpc(&r, &v, "ping", json!({})).await.status, 401);
    // everyone ends their own, owners anyone's
    let v = new_key(&r, &viewer, "read", false).await;
    let l = r.api(&owner, "GET", "/admin/api/agents?all=true", Value::Null).await.json();
    let id = |k: &str| k.split('_').nth(1).unwrap().to_string();
    assert!(l["items"].as_array().unwrap().iter().any(|a| a["id"] == id(&v)));
    assert_eq!(r.api(&viewer, "GET", "/admin/api/agents?all=true", Value::Null).await.json()["items"].as_array().unwrap().len(), 1);
    assert_eq!(r.api(&viewer, "DELETE", &format!("/admin/api/agents/{}", id(&all)), Value::Null).await.status, 404);
    assert_eq!(r.api(&owner, "DELETE", &format!("/admin/api/agents/{}", id(&v)), Value::Null).await.status, 200);
    assert_eq!(rpc(&r, &v, "ping", json!({})).await.status, 401);
    // keys survive a restart and aren't in the database
    r.signal("-TERM");
    let db = std::fs::read(r.dir.join("data/db/data.mdb")).unwrap();
    let secret = all.rsplit('_').next().unwrap().as_bytes().to_vec();
    assert!(!db.windows(64).any(|w| w == secret));
    r.boot().await;
    let p = r.request("POST", "/mcp", &[("X-API-Key", &all)], br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).await;
    assert_eq!(p.status, 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_content_needs_sensitive_access() {
    let r = Relay::start().await;
    assert_eq!(r.api(&r.owner, "POST", "/admin/api/groups", json!({ "id": "club", "name": "Club", "private": true })).await.status, 200);
    let mut c = r.connect().await;
    let secret = event(&r.owner, 9, beamhop::util::now(), &[&["h", "club"]], "members only");
    c.accept(&secret).await;
    c.accept(&note(&r.owner, "for everyone")).await;
    allow(&r, &r.owner, true).await;
    // also what the owner could read as a member
    for (access, sensitive, want) in [("read", false, 0), ("write", false, 0), ("write", true, 1)] {
        let k = new_key(&r, &r.owner, access, sensitive).await;
        let n = |v: Value| v["items"].as_array().unwrap().len();
        assert_eq!(n(call(&r, &k, "query_events", json!({ "filters": [{ "kinds": [9] }] })).await.unwrap()), want, "{access} {sensitive}");
        assert_eq!(n(call(&r, &k, "query_events", json!({ "filters": [{ "kinds": [1] }] })).await.unwrap()), 1);
        assert_eq!(call(&r, &k, "get_event", json!({ "id": secret["id"] })).await.is_ok(), sensitive);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protocol() {
    let r = Relay::start().await;
    allow(&r, &r.owner, true).await;
    let k = new_key(&r, &r.owner, "read", false).await;
    // the handshake of older clients
    let i = rpc(&r, &k, "initialize", json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } })).await.json();
    assert_eq!((&i["result"]["protocolVersion"], &i["result"]["serverInfo"]["name"]), (&json!("2025-06-18"), &json!("beamhop")));
    assert!(i["result"]["instructions"].as_str().unwrap().contains("read only"));
    assert_eq!(rpc(&r, &k, "initialize", json!({ "protocolVersion": "2099-01-01" })).await.json()["result"]["protocolVersion"], "2025-11-25");
    let auth = format!("Bearer {k}");
    let send = async |h: &[(&str, &str)], b: Value| r.request("POST", "/mcp", &[&[("Authorization", &auth[..])], h].concat(), b.to_string().as_bytes()).await;
    let p = send(&[], json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    assert_eq!((p.status, p.body.len()), (202, 0));
    let p = send(&[], json!([{ "jsonrpc": "2.0", "id": 1, "method": "ping" }, { "jsonrpc": "2.0", "method": "notifications/x" }])).await;
    assert_eq!(p.json(), json!([{ "jsonrpc": "2.0", "id": 1, "result": {} }]));
    assert_eq!(r.request("GET", "/mcp", &[("Authorization", &auth)], b"").await.status, 405);
    assert_eq!(rpc(&r, &k, "resources/list", json!({})).await.json()["error"]["code"], -32601);
    assert_eq!(rpc(&r, &k, "tools/call", json!({ "name": "nope" })).await.json()["error"]["code"], -32602);
    assert_eq!(r.request("POST", "/mcp", &[("Authorization", &auth)], b"{").await.json()["error"]["code"], -32700);
    // a page whose name was pointed at this server
    let p = r.request("POST", "/mcp", &[("Authorization", &auth), ("Origin", &format!("https://127.0.0.1:{}", r.port))], b"{}").await;
    assert_eq!(p.status, 403);

    // the current revision: every request says it all
    let new = "2026-07-28";
    let meta = |v: &str| json!({ "io.modelcontextprotocol/protocolVersion": v, "io.modelcontextprotocol/clientCapabilities": {} });
    let msg = |m: &str, p: Value| json!({ "jsonrpc": "2.0", "id": "a", "method": m, "params": p });
    let p = send(&[("MCP-Protocol-Version", new), ("Mcp-Method", "server/discover")], msg("server/discover", json!({ "_meta": meta(new) }))).await;
    let v = p.json();
    assert_eq!((p.status, &v["result"]["supportedVersions"][0], &v["result"]["resultType"], &v["id"]), (200, &json!(new), &json!("complete"), &json!("a")));
    let call = msg("tools/call", json!({ "name": "get_dashboard", "_meta": meta(new) }));
    let v = send(&[("MCP-Protocol-Version", new), ("Mcp-Method", "tools/call"), ("Mcp-Name", "get_dashboard")], call.clone()).await.json();
    assert_eq!((&v["result"]["isError"], &v["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"]), (&json!(false), &json!("beamhop")));
    let b64 = format!("=?base64?{}?=", base64::engine::general_purpose::STANDARD.encode("get_dashboard"));
    assert_eq!(send(&[("MCP-Protocol-Version", new), ("Mcp-Method", "tools/call"), ("Mcp-Name", &b64)], call.clone()).await.status, 200);
    for (h, b, status, code) in [
        (vec![("MCP-Protocol-Version", new), ("Mcp-Method", "tools/call"), ("Mcp-Name", "delete_user")], call.clone(), 400, -32020),
        (vec![("MCP-Protocol-Version", new), ("Mcp-Method", "tools/list")], call.clone(), 400, -32020),
        (vec![], call, 400, -32020),
        (vec![("MCP-Protocol-Version", "1900-01-01")], msg("tools/list", json!({ "_meta": meta("1900-01-01") })), 400, -32022),
        (vec![("MCP-Protocol-Version", new), ("Mcp-Method", "tools/list")], msg("tools/list", json!({})), 400, -32602),
        (vec![("MCP-Protocol-Version", new), ("Mcp-Method", "ping")], msg("ping", json!({ "_meta": meta(new) })), 404, -32601),
    ] {
        let p = send(&h, b).await;
        assert_eq!((p.status, &p.json()["error"]["code"]), (status, &json!(code)), "{h:?}");
    }
}
