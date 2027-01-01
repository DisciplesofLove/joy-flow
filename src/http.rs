//! The local web service: the editor, its API, and the webhook addresses.
//!
//! It listens on this computer only (127.0.0.1) unless started with --open. The API refuses
//! calls made by other web pages: the Host must be this computer, a foreign Origin is turned
//! away, and anything that changes data needs the X-Joy-Flow header, which a page from
//! elsewhere can't send. Webhook addresses are the only part meant for others to call.
use crate::engine::{self, Start};
use crate::expr::text;
use crate::{creds, nodes, sched, store};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::time::Duration;

pub struct Req {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() && s.is_char_boundary(i + 1) && s.is_char_boundary(i + 3) => match u8::from_str_radix(&s[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn read_request(stream: &TcpStream) -> Option<Req> {
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    r.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h).ok()? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
        if headers.len() > 200 {
            return None;
        }
    }
    let len: usize = headers.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
    if len > 32 << 20 {
        return None;
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).ok()?;
    let (path, q) = target.split_once('?').unwrap_or((&target, ""));
    let query = q.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (url_decode(k), url_decode(v))).collect();
    Some(Req { method, path: url_decode(path), query, headers, body })
}

fn send(mut stream: &TcpStream, status: u16, kind: &str, extra: &[(String, String)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        401 => "Unauthorized",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Status",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n", body.len());
    for (k, v) in extra {
        if !k.contains(['\r', '\n', ':']) && !v.contains(['\r', '\n']) {
            head += &format!("{k}: {v}\r\n");
        }
    }
    head += "\r\n";
    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body)).and_then(|_| stream.flush());
}

fn reply(stream: &TcpStream, status: u16, v: &Value) {
    send(stream, status, "application/json", &[], v.to_string().as_bytes());
}

fn fail(stream: &TcpStream, status: u16, why: &str) {
    reply(stream, status, &json!({ "error": why }));
}

const UI: &str = include_str!("ui.html");

pub fn serve(port: u16, open: bool) -> Result<(), String> {
    // Sharing with other computers needs the network; they are then answered at /api/peer/ only.
    let shared = crate::peer::settings()["on"] == true;
    // A cloud workspace's front door may sit on another address: JOYFLOW_BIND says where to listen.
    let bind = std::env::var("JOYFLOW_BIND").ok().filter(|b| !b.trim().is_empty());
    let addr = match &bind {
        Some(b) => b.trim(),
        None if open || shared => "0.0.0.0",
        None => "127.0.0.1",
    };
    let listener = TcpListener::bind((addr, port)).map_err(|e| format!("can't listen on {addr}:{port}: {e} (is Joy Flow already running?)"))?;
    crate::oauth::PORT.store(port, Ordering::Relaxed);
    let stale = store::close_stale_runs();
    engine::SERVING.store(true, Ordering::Relaxed);
    crate::outside::set_port(port);
    let carried = engine::carry_on_stopped();
    eprintln!("joyflow: editor at http://127.0.0.1:{port}/  data in {}  up to {} runs at once{}", store::home().display(), engine::max_runs(), if stale > 0 { format!("  ({stale} runs were cut short last time, {carried} carry on)") } else { String::new() });
    std::thread::Builder::new().name("clock".into()).spawn(|| sched::run_forever()).map_err(|e| e.to_string())?;
    for stream in listener.incoming().flatten() {
        let _ = std::thread::Builder::new().name("web".into()).stack_size(1 << 20).spawn(move || {
            stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
            stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
            if let Some(req) = read_request(&stream) {
                handle(&stream, req, port, open);
            }
        });
    }
    Ok(())
}

fn body_json(req: &Req) -> Result<Value, String> {
    if req.body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(&req.body).map_err(|e| format!("the data sent is not valid JSON: {e}"))
}

fn handle(stream: &TcpStream, mut req: Req, port: u16, open: bool) {
    let path = req.path.clone();
    if let Some(what) = path.strip_prefix("/api/peer/") {
        let body = body_json(&req).unwrap_or(Value::Null);
        return match crate::peer::serve(&req.method, what, req.headers.get("authorization").map(|s| s.as_str()).unwrap_or(""), &body) {
            Ok(v) => reply(stream, 200, &v),
            Err((status, why)) => fail(stream, status, &why),
        };
    }
    // Unless started with --open, only this computer may use anything else. A front door named in
    // JOYFLOW_ALLOW_HOST (a cloud workspace's own address) is the one exception.
    let host = req.headers.get("host").cloned().unwrap_or_default().to_lowercase();
    let extra = allowed_hosts();
    let through_door = extra.iter().any(|h| *h == host);
    if !open && !through_door && !stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false) {
        return fail(stream, 403, "Only Joy Flow's sharing address answers other computers.");
    }
    // /hook/ is the address JoyCreate's own flows had; it still works.
    if let Some(rest) = path.strip_prefix("/webhook-test/").map(|r| (r, true)).or_else(|| path.strip_prefix("/webhook/").map(|r| (r, false))).or_else(|| path.strip_prefix("/hook/").map(|r| (r, false))) {
        return webhook(stream, &req, rest.0, rest.1);
    }
    if let Some(rest) = path.strip_prefix("/chat-test/").map(|r| (r, true)).or_else(|| path.strip_prefix("/chat/").map(|r| (r, false))) {
        return chat(stream, &req, rest.0, rest.1);
    }
    if let Some(rest) = path.strip_prefix("/form-test/").map(|r| (r, true)).or_else(|| path.strip_prefix("/form/").map(|r| (r, false))) {
        return form(stream, &req, rest.0, rest.1);
    }
    if let Some(id) = path.strip_prefix("/answer/") {
        return answer(stream, &req, id.trim_matches('/'));
    }
    if let Some(id) = path.strip_prefix("/resume/") {
        return resume(stream, &req, id.trim_matches('/'));
    }
    // Everything else is for this computer's own editor.
    let mut mine = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")];
    // A call made on this computer to its own address is the owner's, as it always was. One that
    // came through a front door, a tunnel or the network is somebody else until a key says who.
    let this_computer = mine.contains(&host) && !through_door && !req.headers.contains_key("x-forwarded-for") && stream.peer_addr().map(|a| a.ip().is_loopback()).unwrap_or(false);
    mine.extend(extra);
    if !open && !mine.contains(&host) {
        return fail(stream, 403, "Joy Flow's editor only answers on this computer. (A cloud front door's host name goes in JOYFLOW_ALLOW_HOST.)");
    }
    if let Some(origin) = req.headers.get("origin") {
        let origin = origin.to_lowercase();
        if !open && !mine.iter().any(|m| origin == format!("http://{m}") || origin == format!("https://{m}")) {
            return fail(stream, 403, "Another web page may not use Joy Flow.");
        }
    }
    // Company sign-in: off to the sign-in service, and back with who it is.
    if req.method == "GET" && path == "/signin" {
        return match crate::signin::start() {
            Ok(to) => send(stream, 302, "text/plain", &[("Location".into(), to)], b""),
            Err(why) => send(stream, 400, "text/html; charset=utf-8", &[], format!("<!doctype html><meta charset=utf-8><title>Joy Flow</title><body style=\"font:16px system-ui;max-width:520px;margin:12vh auto;padding:0 20px\"><h2>Could not sign in</h2><p>{}</p><p><a href=\"/\">Back</a></p>", html(&why)).as_bytes()),
        };
    }
    if req.method == "GET" && path == "/signin/back" {
        let page = match crate::signin::finish(&req.query) {
            Ok((name, key)) => {
                crate::people::note(&(name, "signed in".into()), &Req { method: "SIGNIN".into(), path: "company account".into(), query: Default::default(), headers: Default::default(), body: Vec::new() }, 200);
                format!("<!doctype html><meta charset=utf-8><title>Joy Flow</title><script>localStorage.setItem(\"joyflow-key\",\"{key}\");location.replace(\"/\")</script>")
            }
            Err(why) => format!("<!doctype html><meta charset=utf-8><title>Joy Flow</title><body style=\"font:16px system-ui;max-width:520px;margin:12vh auto;padding:0 20px\"><h2>Could not sign in</h2><p>{}</p><p><a href=\"/\">Back</a></p>", html(&why)),
        };
        return send(stream, 200, "text/html; charset=utf-8", &[("Referrer-Policy".into(), "no-referrer".into())], page.as_bytes());
    }
    // A service sends the browser back here after a one-click sign-in.
    if req.method == "GET" && path == "/oauth/callback" {
        let (status, html) = crate::oauth::finish(&req.query);
        return send(stream, status, "text/html; charset=utf-8", &[], html.as_bytes());
    }
    if req.method == "GET" && (path == "/" || path == "/index.html") {
        return send(stream, 200, "text/html; charset=utf-8", &[("Content-Security-Policy".into(), "default-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'".into())], UI.as_bytes());
    }
    if !path.starts_with("/api/") {
        return fail(stream, 404, "There is nothing at this address.");
    }
    if req.method != "GET" && !req.headers.contains_key("x-joy-flow") {
        return fail(stream, 403, "This call is missing the X-Joy-Flow header.");
    }
    let who = match crate::people::who(&req, this_computer) {
        Ok(w) => w,
        Err((status, why)) => return reply(stream, status, &json!({"error": why, "company": crate::signin::on()})),
    };
    if req.method == "GET" && path == "/api/me" {
        return reply(stream, 200, &json!({"name": who.0, "role": who.1, "shared": !crate::people::list().is_empty()}));
    }
    if let Err(why) = crate::people::may(&who.1, &req) {
        crate::people::note(&who, &req, 403);
        return fail(stream, 403, &why);
    }
    // Rights per workflow: a workflow kept for some people is not there for the others, and
    // those it is for act in it with the role it gives them. Only an owner changes that list.
    if who.1 != "owner" {
        if let Some(w) = crate::people::workflow_of(&req) {
            match crate::people::role_for(&who, &w) {
                None => return fail(stream, 404, "There is no such workflow."),
                Some(role) => {
                    if let Err(why) = crate::people::may(&role, &req) {
                        crate::people::note(&who, &req, 403);
                        return fail(stream, 403, &format!("{why} (That is your part in this workflow.)"));
                    }
                }
            }
            if req.method == "PUT" {
                if let Ok(mut b) = serde_json::from_slice::<Value>(&req.body) {
                    if b.is_object() {
                        if !b["settings"].is_object() {
                            b["settings"] = json!({});
                        }
                        match w["settings"].get("access") {
                            Some(a) => b["settings"]["access"] = a.clone(),
                            None => {
                                b["settings"].as_object_mut().map(|s| s.remove("access"));
                            }
                        }
                        req.body = b.to_string().into_bytes();
                    }
                }
            }
        }
    }
    match api(&req) {
        Ok((status, mut v)) => {
            if req.method == "GET" && path == "/api/workflows" {
                crate::people::only_theirs(&who, &mut v, "id");
            } else if req.method == "GET" && (path == "/api/runs" || path == "/api/approvals") {
                crate::people::only_theirs(&who, &mut v, "workflow_id");
            }
            crate::people::note(&who, &req, status);
            reply(stream, status, &v)
        }
        Err((status, why)) => {
            crate::people::note(&who, &req, status);
            fail(stream, status, &why)
        }
    }
}

/// Extra host names the editor answers to, from JOYFLOW_ALLOW_HOST (comma separated, for
/// example `5670--alice.joycreate.app`). The X-Joy-Flow rule stays as it is.
fn allowed_hosts() -> Vec<String> {
    std::env::var("JOYFLOW_ALLOW_HOST").unwrap_or_default().split(',').map(|h| h.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_lowercase()).filter(|h| !h.is_empty()).collect()
}

type Api = Result<(u16, Value), (u16, String)>;

fn bad(e: String) -> (u16, String) {
    (400, e)
}

fn missing(what: &str) -> (u16, String) {
    (404, format!("There is no such {what}."))
}

fn api(req: &Req) -> Api {
    let parts: Vec<&str> = req.path.trim_start_matches("/api/").split('/').filter(|p| !p.is_empty()).collect();
    let m = req.method.as_str();
    match (m, parts.as_slice()) {
        ("GET", ["status"]) => Ok((200, json!({"name": "Joy Flow", "version": env!("CARGO_PKG_VERSION"), "home": store::home().to_string_lossy(), "max_runs": engine::max_runs(), "going": engine::going().into_iter().map(|(r, w)| json!({"run": r, "workflow": w})).collect::<Vec<_>>(), "engine": nodes::engine_url(), "default_ai": nodes::default_ai(), "time": crate::clock::iso(crate::clock::now_ms()), "approvals": std::fs::read_dir(store::home().join("approvals")).into_iter().flatten().flatten().filter_map(|e| store::read_json(&e.path())).filter(|a| a["status"] == "waiting").count()}))),
        ("GET", ["node-types"]) => Ok((200, nodes::catalog())),
        ("GET", ["people"]) => Ok((200, json!({"people": crate::people::shown(), "roles": crate::people::ROLES}))),
        ("POST", ["people"]) => {
            let b = body_json(req).map_err(bad)?;
            crate::people::add_with(&text(&b["name"]), b["role"].as_str().unwrap_or("viewer"), b["email"].as_str().unwrap_or(""), b["key"] != false).map(|v| (200, v)).map_err(bad)
        }
        ("DELETE", ["people", name]) => crate::people::remove(name).map(|_| (200, json!({"ok": true}))).map_err(bad),
        ("GET", ["signin"]) => Ok((200, crate::signin::shown())),
        ("PUT", ["signin"]) => crate::signin::set(&body_json(req).map_err(bad)?).map(|v| (200, v)).map_err(bad),
        ("GET", ["audit"]) => Ok((200, crate::people::audit(req.query.get("limit").and_then(|l| l.parse().ok()).unwrap_or(200usize).min(2000)))),
        ("GET", ["doctor"]) => Ok((200, crate::backup::doctor(crate::outside::port()))),
        // JoyCreate, running beside Joy Flow, says something happened.
        ("POST", ["events"]) => {
            let b = body_json(req).map_err(bad)?;
            let event = b["event"].as_str().unwrap_or("").trim();
            if !engine::EVENTS.iter().any(|(k, _)| *k == event) {
                return Err((400, format!("Joy Flow doesn't know the event \"{event}\".")));
            }
            let runs = engine::happened(event, b["summary"].as_str().unwrap_or(""), &b["data"]);
            Ok((200, json!({"started": runs.len(), "runs": runs})))
        }
        ("GET", ["models"]) => {
            let q = |k: &str| req.query.get(k).cloned().unwrap_or_default();
            let cred = if q("credential").trim().is_empty() { None } else { Some(creds::auth(q("credential").trim()).map_err(bad)?) };
            Ok((200, nodes::models(&q("url"), &cred)))
        }
        ("GET", ["workflows"]) => {
            let going = engine::going();
            Ok((200, Value::Array(store::workflows().into_iter().map(|w| json!({"id": w["id"], "name": w["name"], "active": w["active"], "updated": w["updated"], "steps": w["nodes"].as_array().map(|n| n.len()), "triggers": w["nodes"].as_array().map(|n| n.iter().filter(|n| nodes::kind(n["type"].as_str().unwrap_or("")).map(|k| k.trigger).unwrap_or(false)).map(|n| n["type"].clone()).collect::<Vec<_>>()), "running": going.iter().filter(|(_, g)| w["id"] == g.as_str()).count()})).collect())))
        }
        ("POST", ["workflows"]) => {
            let mut w = body_json(req).map_err(bad)?;
            let mut remarks = Vec::new();
            let mut arrived = req.query.contains_key("import");
            if crate::pack::looks_like(&w) {
                // A signed package: refused if it was changed; its signer is kept with it.
                let (ours, from) = crate::pack::open(&w).map_err(bad)?;
                w = ours;
                remarks.push(if from["mine"] == true { "This package was signed on this computer.".to_string() } else if from["known"] == true { format!("Signed by {} (a signer you know). Nothing was changed since it was signed.", text(&from["signed_by"])) } else { format!("Signed by someone this computer doesn't know yet, who calls themself '{}'. Nothing was changed since it was signed. Look at what it may touch (Settings) before you run it.", text(&from["signed_by"])) });
                arrived = false;
            }
            if crate::n8n::looks_like(&w) {
                // A file exported from n8n: translated on the way in.
                let (ours, said) = crate::n8n::convert(&w).map_err(bad)?;
                w = ours;
                remarks = said;
            }
            if crate::joyflows::looks_like(&w) {
                // A flow from JoyCreate's own engine: the person's own, so it isn't held to a list.
                let (ours, said) = crate::joyflows::convert(&w).map_err(bad)?;
                w = ours;
                remarks = said;
                arrived = false;
            }
            if arrived && w["settings"]["allow"]["on"] != true {
                // A workflow from elsewhere is held to what its steps say they need.
                w["settings"]["allow"] = crate::perms::needs(&w);
                remarks.push("It may only touch what its steps name (see Settings, What this workflow may touch).".into());
            }
            // A new or brought-in workflow gets its own id and starts switched off.
            w["id"] = Value::Null;
            w["active"] = json!(false);
            let mut w = store::save_workflow(w).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            if !remarks.is_empty() {
                w["remarks"] = json!(remarks);
            }
            Ok((201, w))
        }
        ("GET", ["workflows", id]) => store::workflow(id).map(|w| (200, w)).ok_or(missing("workflow")),
        ("GET", ["workflows", id, "package"]) => Ok((200, crate::pack::pack(&store::workflow(id).ok_or(missing("workflow"))?).map_err(bad)?)),
        ("POST", ["needs"]) => Ok((200, crate::perms::needs(&body_json(req).map_err(bad)?))),
        ("GET", ["templates"]) => Ok((200, json!(crate::templates::list()))),
        ("POST", ["templates", id, "use"]) => {
            let w = store::save_workflow(crate::templates::workflow(id).map_err(bad)?).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            Ok((201, w))
        }
        ("GET", ["paid"]) => Ok((200, json!(crate::paid::list()))),
        ("GET", ["shelves"]) => Ok((200, json!(crate::shelf::list()))),
        ("POST", ["shelves"]) => crate::shelf::add(&text(&body_json(req).map_err(bad)?["address"])).map(|s| (201, s)).map_err(bad),
        ("POST", ["shelves", "remove"]) => crate::shelf::remove(&text(&body_json(req).map_err(bad)?["address"])).map(|_| (200, json!({"removed": true}))).map_err(bad),
        ("POST", ["shelves", "take"]) => {
            let b = body_json(req).map_err(bad)?;
            let (wf, from) = crate::shelf::take(&text(&b["address"]), &text(&b["package"])).map_err(bad)?;
            let mut w = store::save_workflow(wf).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            w["note"] = json!(if from["known"] == true { format!("Signed by {}, a signer you know. It arrives switched off.", text(&from["signed_by"])) } else { format!("Signed by someone this computer doesn't know yet, who calls themself '{}'. Look at what it may touch (Settings) before you switch it on.", text(&from["signed_by"])) });
            Ok((201, w))
        }
        ("GET", ["trust"]) => Ok((200, crate::pack::who().map_err(bad)?)),
        ("POST", ["trust"]) => {
            let b = body_json(req).map_err(bad)?;
            if b.get("me").is_some() {
                crate::pack::set_name(&text(&b["me"])).map_err(bad)?;
            }
            if b.get("key").is_some() {
                crate::pack::trust(&text(&b["key"]), &text(&b["name"])).map_err(bad)?;
            }
            Ok((200, crate::pack::who().map_err(bad)?))
        }
        ("GET", ["plugins"]) => Ok((200, json!(crate::plugin::list()))),
        ("POST", ["plugins"]) => {
            let b = body_json(req).map_err(bad)?;
            let wasm = crate::expr::unb64(b["wasm"].as_str().unwrap_or("")).ok_or_else(|| bad("the plug-in file did not arrive whole".into()))?;
            Ok((201, crate::plugin::add(&text(&b["name"]), &wasm).map_err(bad)?))
        }
        ("DELETE", ["plugins", name]) => Ok((200, json!({"removed": crate::plugin::remove(name)}))),
        ("GET", ["share"]) => Ok((200, crate::peer::settings())),
        ("PUT", ["share"]) => {
            let b = body_json(req).map_err(bad)?;
            Ok((200, crate::peer::save(b["on"] == true, b["steps"] == true, b["new_token"] == true).map_err(bad)?))
        }
        ("PUT", ["workflows", id]) => {
            let old = store::workflow(id).ok_or(missing("workflow"))?;
            let mut w = body_json(req).map_err(bad)?;
            w["id"] = json!(id);
            w["created"] = old["created"].clone();
            // Saving never changes the live copy: only Publish does.
            w["live"] = old["live"].clone();
            let w = store::save_workflow(w).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            Ok((200, w))
        }
        ("DELETE", ["workflows", id]) => {
            let ok = store::delete_workflow(id);
            sched::CHANGED.store(true, Ordering::Relaxed);
            if ok {
                Ok((200, json!({"deleted": id})))
            } else {
                Err(missing("workflow"))
            }
        }
        ("POST", ["workflows", id, "active"]) => {
            let mut w = store::workflow(id).ok_or(missing("workflow"))?;
            w["active"] = json!(body_json(req).map_err(bad)?["active"] == true);
            if w["active"] == true {
                crate::cases::gate(&w).map_err(bad)?;
            }
            let w = store::save_workflow(w).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            Ok((200, json!({"id": id, "active": w["active"]})))
        }
        ("POST", ["workflows", id, "run"]) => {
            let saved = store::workflow(id).ok_or(missing("workflow"))?;
            let b = body_json(req).map_err(bad)?;
            // The editor may run what is on screen before it is saved.
            // The editor asks for the draft; any other caller gets the live copy, like every other start.
            let mut wf = if b["workflow"].is_object() { b["workflow"].clone() } else if b["draft"] == true { saved } else { store::live_copy(saved) };
            wf["id"] = json!(id);
            let data = match &b["data"] {
                Value::Array(a) => a.clone(),
                Value::Null => vec![],
                o => vec![o.clone()],
            };
            let trigger = b["trigger"].as_str().map(String::from);
            engine::pick_trigger(&wf, trigger.as_deref()).map_err(bad)?;
            let start = Start { workflow: wf, trigger, mode: "manual".into(), data, respond: None, depth: 0 , resume: None };
            if req.query.get("wait").map(|w| w == "1").unwrap_or(false) {
                let run_id = store::new_id("r");
                let (record, _) = engine::run(start, run_id, Default::default());
                return Ok((200, record));
            }
            Ok((202, json!({"run": engine::spawn(start)})))
        }
        ("POST", ["workflows", id, "publish"]) => {
            // The saved draft becomes the copy that runs. Its tests come first when asked for.
            let w = store::workflow(id).ok_or(missing("workflow"))?;
            let w = crate::cases::publish(&w).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            Ok((200, json!({"id": id, "published": w["live"]["published"], "live": w["live"]})))
        }
        ("POST", ["workflows", id, "unpublish"]) => store::unpublish(id).map(|w| (200, w)).map_err(bad),
        ("POST", ["workflows", id, "tests"]) => {
            // Runs the workflow's tests: the saved ones, or those of the workflow on screen.
            let saved = store::workflow(id).ok_or(missing("workflow"))?;
            let b = body_json(req).map_err(bad)?;
            let mut wf = if b["workflow"].is_object() { b["workflow"].clone() } else { saved };
            wf["id"] = json!(id);
            Ok((200, crate::cases::run_all(&wf, b["only"].as_str())))
        }
        ("POST", ["runs", id, "as-test"]) => {
            let run = store::find_run(id).ok_or(missing("run"))?;
            let name = text(&body_json(req).map_err(bad)?["name"]);
            Ok((200, crate::cases::from_run(&run, if name.trim().is_empty() { "A run that went right" } else { name.trim() })))
        }
        ("POST", ["workflows", id, "step"]) => {
            // One step alone, fed by what the steps before it gave last time (or pinned data).
            let saved = store::workflow(id).ok_or(missing("workflow"))?;
            let b = body_json(req).map_err(bad)?;
            let mut wf = if b["workflow"].is_object() { b["workflow"].clone() } else { saved };
            wf["id"] = json!(id);
            let last = store::runs(id, 20).into_iter().find(|r| r["partial"] != true && r["steps"].as_array().map(|s| !s.is_empty()).unwrap_or(false)).and_then(|r| store::find_run(r["id"].as_str().unwrap_or("")));
            let start = engine::one_step(wf, &text(&b["node"]), b["items"].as_array().cloned(), last.as_ref()).map_err(bad)?;
            let (record, _) = engine::run(start, store::new_id("r"), Default::default());
            Ok((200, record))
        }
        ("GET", ["workflows", id, "history"]) => Ok((200, Value::Array(store::history(id)))),
        ("GET", ["workflows", id, "history", version]) => store::old_version(id, version).map(|w| (200, w)).ok_or(missing("version")),
        ("POST", ["workflows", id, "history", version, "restore"]) => {
            let now = store::workflow(id).ok_or(missing("workflow"))?;
            let mut w = store::old_version(id, version).ok_or(missing("version"))?;
            w["id"] = json!(id);
            w["active"] = now["active"].clone();
            let w = store::save_workflow(w).map_err(bad)?;
            sched::CHANGED.store(true, Ordering::Relaxed);
            Ok((200, w))
        }
        ("POST", ["runs", id, "again"]) => {
            // From the step that failed, with what the earlier steps gave then.
            let run = store::find_run(id).ok_or(missing("run"))?;
            let wf = store::workflow(run["workflow_id"].as_str().unwrap_or("")).ok_or(missing("workflow"))?;
            // A run the editor started goes again on the draft; any other on the live copy.
            let wf = if run["mode"] == "manual" { wf } else { store::live_copy(wf) };
            let b = body_json(req).map_err(bad)?;
            let (start, note) = engine::again(&run, wf, b["node"].as_str()).map_err(bad)?;
            Ok((202, json!({"run": engine::spawn(start), "note": note})))
        }
        ("POST", ["runs", id, "explain"]) => {
            let run = store::find_run(id).ok_or(missing("run"))?;
            let wf = store::workflow(run["workflow_id"].as_str().unwrap_or("")).ok_or(missing("workflow"))?;
            let b = body_json(req).map_err(bad)?;
            crate::build::explain(&run, &wf, &text(&b["ai"])).map(|v| (200, v)).map_err(bad)
        }
        ("GET", ["approvals"]) => {
            let mut all: Vec<Value> = std::fs::read_dir(store::home().join("approvals")).into_iter().flatten().flatten().filter_map(|e| store::read_json(&e.path())).collect();
            all.sort_by_key(|a| (a["status"] != "waiting", std::cmp::Reverse(text(&a["asked"]))));
            all.truncate(100);
            Ok((200, Value::Array(all)))
        }
        ("POST", ["approvals", id]) => {
            if !store::safe_id(id) {
                return Err(missing("question"));
            }
            let file = store::home().join("approvals").join(format!("{id}.json"));
            let mut a = store::read_json(&file).ok_or(missing("question"))?;
            if a["status"] != "waiting" {
                return Err(bad("This was answered already.".into()));
            }
            let b = body_json(req).map_err(bad)?;
            a["status"] = json!(if b["approve"] == true { "approved" } else { "declined" });
            a["note"] = json!(text(&b["note"]));
            a["decided"] = json!(crate::clock::iso(crate::clock::now_ms()));
            store::write_json(&file, &a).map_err(bad)?;
            sched::tend_parked(crate::clock::now_ms());
            Ok((200, a))
        }
        ("GET", ["runs"]) => {
            let limit = req.query.get("limit").and_then(|l| l.parse().ok()).unwrap_or(50usize).min(500);
            let q = |k: &str| req.query.get(k).map(|s| s.as_str()).unwrap_or("");
            if q("status").is_empty() && q("search").trim().is_empty() {
                return Ok((200, Value::Array(store::runs(q("workflow"), limit))));
            }
            Ok((200, Value::Array(store::search_runs(q("workflow"), q("status"), q("search"), limit))))
        }
        ("GET", ["tables"]) => Ok((200, crate::tables::list())),
        ("POST", ["tables"]) => {
            let b = body_json(req).map_err(bad)?;
            let cols: Vec<String> = b["columns"].as_array().into_iter().flatten().map(text).collect();
            Ok((200, crate::tables::create(&text(&b["name"]), &cols).map_err(bad)?))
        }
        ("GET", ["tables", name]) => {
            let name = crate::expr::url_decode(name);
            let limit = req.query.get("limit").and_then(|l| l.parse().ok()).unwrap_or(200usize).min(5000);
            let value = req.query.get("equals").map(|v| json!(v)).unwrap_or(Value::Null);
            let which = match req.query.get("field").map(|f| f.trim()).filter(|f| !f.is_empty()) {
                Some(f) => crate::tables::Which::Field(f, &value),
                None => crate::tables::Which::All,
            };
            crate::tables::read(&name, &which, limit, true).map_err(bad)?.map(|t| (200, t)).ok_or(missing("table"))
        }
        ("DELETE", ["tables", name]) => Ok((200, json!({"deleted": crate::tables::drop(&crate::expr::url_decode(name)).map_err(bad)?}))),
        ("POST", ["tables", name, "rows"]) => {
            let b = body_json(req).map_err(bad)?;
            let fields = b.as_object().ok_or_else(|| bad("a row is an object of column: value".into()))?;
            Ok((200, crate::tables::add(&crate::expr::url_decode(name), fields).map_err(bad)?))
        }
        ("PUT", ["tables", name, "rows", id]) => {
            let b = body_json(req).map_err(bad)?;
            let fields = b.as_object().ok_or_else(|| bad("a row is an object of column: value".into()))?;
            let id = id.parse::<u64>().map_err(|_| bad("a row's id is a number".into()))?;
            crate::tables::change(&crate::expr::url_decode(name), &crate::tables::Which::Id(id), fields, false).map_err(bad)?.pop().map(|r| (200, r)).ok_or(missing("row"))
        }
        ("DELETE", ["tables", name, "rows", id]) => {
            let id = id.parse::<u64>().map_err(|_| bad("a row's id is a number".into()))?;
            Ok((200, json!({"removed": crate::tables::remove(&crate::expr::url_decode(name), &crate::tables::Which::Id(id)).map_err(bad)?})))
        }
        ("GET", ["stats"]) => {
            let days = req.query.get("days").and_then(|d| d.parse::<f64>().ok()).filter(|d| *d > 0.0).unwrap_or(7.0).min(366.0);
            Ok((200, store::run_stats(crate::clock::now_ms() - (days * 86_400_000.0) as i64)))
        }
        ("GET", ["runs", id]) => store::find_run(id).map(|r| (200, r)).ok_or(missing("run")),
        ("GET", ["runs", id, "trace"]) => store::find_run(id).map(|r| (200, crate::outside::trace(&r))).ok_or(missing("run")),
        ("GET", ["runs", id, "receipt"]) => {
            let r = store::find_run(id).ok_or(missing("run"))?;
            if r["receipt"].is_null() {
                return Err((404, "This run has no receipt. Tick \"Keep a signed receipt of each run\" in the workflow's Settings; runs after that have one.".into()));
            }
            Ok((200, r["receipt"].clone()))
        }
        ("POST", ["receipts", "check"]) => {
            let b = body_json(req).map_err(bad)?;
            let receipt = if b["receipt"].is_object() { b["receipt"].clone() } else { b.clone() };
            crate::receipt::check(&receipt, b.get("output").filter(|o| !o.is_null())).map(|c| (200, c)).map_err(bad)
        }
        ("GET", ["workflows", id, "content-id"]) => store::workflow(id).map(|w| (200, json!({"content_id": crate::receipt::content_id(&w)}))).ok_or(missing("workflow")),
        ("POST", ["runs", id, "stop"]) => Ok((200, json!({"stopping": engine::stop(id)}))),
        ("DELETE", ["runs", id]) => {
            if store::delete_run(id) {
                Ok((200, json!({"deleted": id})))
            } else {
                Err(missing("run"))
            }
        }
        ("GET", ["apps"]) => Ok((200, crate::apps::list())),
        ("POST", ["apps"]) => {
            let a = crate::openapi::add(&body_json(req).map_err(bad)?).map_err(bad)?;
            Ok((200, a))
        }
        ("DELETE", ["apps", name]) => Ok((200, json!({"removed": crate::apps::remove_own(&crate::expr::url_decode(name))}))),
        ("GET", ["oauth"]) => Ok((200, crate::oauth::list())),
        ("POST", ["oauth", "start"]) => Ok((200, crate::oauth::start(&body_json(req).map_err(bad)?).map_err(bad)?)),
        ("GET", ["oauth", "status", state]) => Ok((200, crate::oauth::status(state))),
        ("GET", ["credentials"]) => Ok((200, json!({"saved": creds::list(), "kinds": creds::kinds()}))),
        ("POST", ["credentials"]) => {
            let b = body_json(req).map_err(bad)?;
            creds::save(&text(&b["name"]), b["kind"].as_str().unwrap_or("other"), &b["data"]).map_err(bad)?;
            Ok((201, json!({"saved": b["name"]})))
        }
        ("POST", ["credentials", name, "test"]) => {
            // Tries the connection: signs in, lists a tool server's tools, or asks an AI for its models.
            let a = match creds::auth(name) {
                Ok(a) => a,
                Err(e) => return Ok((200, json!({"ok": false, "result": e}))),
            };
            let r: Result<String, String> = match a.kind.as_str() {
                "mcp" | "mcp-web" => nodes::mcp_target("mcp.call", &Value::Null, Some(&a), &|_| Ok(String::new()), &|_| Ok(Value::Null)).and_then(|t| nodes::mcp(&t, "", &Value::Null, Duration::from_secs(30))).map(|v| format!("works, {} tools", v["tools"].as_array().map(|t| t.len()).unwrap_or(0))),
                "oauth2" => Ok("signed in and got an access token".into()),
                "ai" => nodes::chat(&nodes::Chat { history: Vec::new(), url: nodes::chat_url("", &Some(a.clone())), model: String::new(), system: String::new(), prompt: "Say OK.".into(), json: false, max_tokens: 5, temperature: 0.0, timeout: 60.0 }, &Some(a.clone())).map(|(_, info)| format!("works, model {}", text(&info["model"]))),
                _ if !a.base_url.is_empty() => {
                    let mut req = nodes::agent(&a.base_url, Duration::from_secs(20)).map_err(bad)?.get(&a.base_url);
                    for (k, v) in &a.headers {
                        req = req.set(k, v);
                    }
                    for (k, v) in &a.query {
                        req = req.query(k, v);
                    }
                    match req.call() {
                        Ok(r) => Ok(format!("the service answered {}", r.status())),
                        Err(ureq::Error::Status(c, _)) if c == 401 || c == 403 => Err(format!("the service refused the sign-in ({c})")),
                        Err(ureq::Error::Status(c, _)) => Ok(format!("the service is reachable (it answered {c} at its base address)")),
                        Err(e) => Err(format!("can't reach {}: {e}", a.base_url)),
                    }
                }
                _ => Ok("saved and readable (nothing to call until a step uses it)".into()),
            };
            Ok((200, match r {
                Ok(m) => json!({"ok": true, "result": m}),
                Err(e) => json!({"ok": false, "result": e}),
            }))
        }
        ("DELETE", ["credentials", name]) => {
            if creds::delete(name) {
                Ok((200, json!({"deleted": name})))
            } else {
                Err(missing("sign-in"))
            }
        }
        ("GET", ["ai-prices"]) => Ok((200, crate::usage::prices())),
        ("PUT", ["ai-prices"]) => crate::usage::save_prices(&body_json(req).map_err(bad)?).map(|v| (200, v)).map_err(bad),
        ("GET", ["variables"]) => Ok((200, store::variables())),
        ("PUT", ["variables"]) => {
            let b = body_json(req).map_err(bad)?;
            if !b.is_object() {
                return Err(bad("variables must be an object".into()));
            }
            store::write_json(&store::home().join("variables.json"), &b).map_err(bad)?;
            Ok((200, b))
        }
        ("POST", ["build"]) => {
            // Plain words in, a workflow for the canvas out (not saved).
            let b = body_json(req).map_err(bad)?;
            let current = Some(&b["current"]).filter(|c| c.is_object());
            crate::build::build(&text(&b["text"]), current, &text(&b["ai"])).map(|v| (200, v)).map_err(bad)
        }
        ("POST", ["mcp", "tools"]) => {
            // The editor's tool finder: the tools of the server a step's settings name.
            let b = body_json(req).map_err(bad)?;
            let p = b["params"].clone();
            let ty = text(&b["type"]);
            let saved = match p["server"].as_str().filter(|s| !s.trim().is_empty() && ty == "mcp.call") {
                Some(name) => Some(crate::creds::auth(name.trim()).map_err(bad)?),
                None => None,
            };
            let get = |name: &str| -> Result<Value, String> {
                Ok(match &p[name] {
                    Value::Null => nodes::kind(&ty).and_then(|k| k.params.as_array().and_then(|l| l.iter().find(|x| x["name"] == name)).map(|x| x["default"].clone())).unwrap_or(Value::Null),
                    v => v.clone(),
                })
            };
            let target = nodes::mcp_target(&ty, &p, saved.as_ref(), &|n| get(n).map(|v| text(&v)), &get).map_err(bad)?;
            nodes::mcp(&target, "", &Value::Null, Duration::from_secs(30)).map(|v| (200, v)).map_err(bad)
        }
        ("POST", ["try"]) => {
            // The editor's expression tester.
            let b = body_json(req).map_err(bad)?;
            struct S(Value);
            impl crate::expr::Scope for S {
                fn var(&self, n: &str) -> Value {
                    match n {
                        "json" | "item" => self.0.clone(),
                        "now" => json!(crate::clock::iso(crate::clock::now_ms())),
                        _ => Value::Null,
                    }
                }
                fn node(&self, _: &str) -> Value {
                    Value::Null
                }
            }
            match crate::expr::fill(&text(&b["text"]), &S(b["json"].clone())) {
                Ok(v) => Ok((200, json!({ "value": v }))),
                Err(e) => Ok((200, json!({ "error": e }))),
            }
        }
        _ => Err((404, "There is nothing at this address.".into())),
    }
}

fn webhook(stream: &TcpStream, req: &Req, rest: &str, test: bool) {
    let rest = rest.trim_matches('/');
    let found = (if test { store::workflows() } else { crate::limits::live_workflows() }).into_iter().find_map(|w| {
        let node = w["nodes"].as_array()?.iter().find(|n| {
            let p = &n["params"];
            let method = p["method"].as_str().unwrap_or("any");
            n["type"] == "trigger.webhook" && n["disabled"] != true && p["path"].as_str().unwrap_or("my-hook").trim_matches('/') == rest && (method == "any" || method == req.method)
        })?;
        Some((w.clone(), node.clone()))
    });
    let Some((wf, node)) = found else {
        return fail(stream, 404, if test { "No workflow has this webhook address." } else { "No switched-on workflow has this webhook address." });
    };
    // A secret may be typed, or named: {{ $secret.NAME }}.
    let read = |typed: &str| -> Result<String, String> {
        if !typed.contains("{{") {
            return Ok(typed.to_string());
        }
        {
            struct S(String);
            impl crate::expr::Scope for S {
                fn var(&self, _: &str) -> Value {
                    Value::Null
                }
                fn node(&self, _: &str) -> Value {
                    Value::Null
                }
                fn secret(&self, name: &str) -> Result<String, String> {
                    crate::nodes::secret(name, &self.0)
                }
            }
            crate::expr::fill(typed, &S(crate::expr::text(&wf["name"]))).map(|v| crate::expr::text(&v))
        }
    };
    let secret = match read(node["params"]["secret"].as_str().unwrap_or("")) {
        Ok(s) => s,
        Err(e) => return fail(stream, 500, &format!("This webhook's secret can't be read: {e}")),
    };
    let secret = secret.as_str();
    let sent = |v: Option<&String>| v.map(|s| s.as_str()) == Some(secret);
    let bearer = req.headers.get("authorization").and_then(|a| a.strip_prefix("Bearer ")).map(|t| t.trim() == secret).unwrap_or(false);
    if !secret.is_empty() && !sent(req.headers.get("x-joy-secret")) && !sent(req.headers.get("x-joy-token")) && !sent(req.query.get("secret")) && !sent(req.query.get("token")) && !bearer {
        return fail(stream, 403, "The secret is missing or wrong.");
    }
    let body: Value = if req.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&req.body).unwrap_or_else(|_| json!(String::from_utf8_lossy(&req.body)))
    };
    // A priced or licensed address runs only for a call JoyCreate has let through.
    let usd = crate::paid::price(&node);
    let licensed = crate::paid::licensed(&node);
    if (usd > 0.0 || licensed) && !crate::paid::came_paid(req.headers.get(crate::paid::HEADER)) {
        return reply(stream, 402, &crate::paid::asks(rest, usd));
    }
    // An app's own signature, checked over the bytes exactly as they arrived.
    let by = node["params"]["signed_by"].as_str().unwrap_or("");
    let signed = !by.is_empty() && by != crate::signed::BY[0];
    if signed {
        let key = match read(node["params"]["signing_secret"].as_str().unwrap_or("")) {
            Ok(s) => s,
            Err(e) => return fail(stream, 500, &format!("This webhook's signing secret can't be read: {e}")),
        };
        if let Err(e) = crate::signed::check(by, key.trim(), node["params"]["signature_header"].as_str().unwrap_or(""), &req.headers, &req.body, std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)) {
            return fail(stream, 403, &e);
        }
        if let Some(answer) = crate::signed::handshake(by, &body) {
            return reply(stream, 200, &answer);
        }
    }
    let mut headers = req.headers.clone();
    headers.remove("x-joy-secret");
    headers.remove("x-joy-token");
    // The pay key never reaches the workflow's data; who paid does.
    headers.remove(crate::paid::HEADER);
    let payer = headers.remove("x-joy-payer");
    let license = headers.remove("x-joy-license");
    if !secret.is_empty() {
        headers.remove("authorization");
    }
    let mut query = req.query.clone();
    query.remove("secret");
    if !secret.is_empty() {
        query.remove("token");
    }
    let data = vec![json!({"method": req.method, "path": rest, "query": query, "headers": headers, "body": body})];
    let mut data = data;
    if usd > 0.0 || licensed {
        data[0]["paid"] = json!({"usd": usd, "payer": payer});
        if licensed {
            // How JoyCreate let this wallet in: "license", "rent pass" or "paid use".
            data[0]["paid"]["license"] = json!(license.map(|l| l.chars().take(40).collect::<String>()));
        }
    }
    // A paid or licensed call is answered when the run has ended, so money is collected only for work that went well.
    let at_once = node["params"]["respond"] == "at once" && usd == 0.0 && !licensed;
    let (tx, rx) = std::sync::mpsc::channel();
    let limit = wf["settings"]["timeout_s"].as_u64().filter(|t| *t > 0).unwrap_or(300);
    // The same key sent again within a day starts nothing: the caller hears of the first run.
    let key = req.headers.get("idempotency-key").or_else(|| req.headers.get("x-idempotency-key")).map(|k| k.trim().to_string()).filter(|k| !k.is_empty() && k.len() <= 200);
    // A signed call's own delivery name does the same: apps send a delivery again when the answer was slow.
    let key = key.or_else(|| if signed { crate::signed::delivery(by, &req.headers, &data[0]["body"]) } else { None });
    let wid = text(&wf["id"]);
    // A call seen before is answered before the starts are counted: it starts nothing.
    if let Some(run) = key.as_ref().and_then(|k| engine::seen_call(&wid, k)) {
        return reply(stream, 200, &json!({"run": run, "status": "duplicate"}));
    }
    if let Err(e) = engine::admit(&wf) {
        return fail(stream, 429, &e);
    }
    let start = Start { workflow: wf, trigger: node["id"].as_str().map(String::from), mode: "webhook".into(), data, respond: if at_once { None } else { Some(tx) }, depth: 0, resume: None };
    let run = match key {
        Some(k) => {
            let (run, fresh) = engine::once(&wid, &k, || engine::spawn(start));
            if !fresh {
                return reply(stream, 200, &json!({"run": run, "status": "duplicate"}));
            }
            run
        }
        None => engine::spawn(start),
    };
    if at_once {
        return reply(stream, 202, &json!({"run": run, "status": "started"}));
    }
    match rx.recv_timeout(Duration::from_secs(limit + 5)) {
        Ok(answer) => {
            let status = answer["status"].as_u64().unwrap_or(200) as u16;
            let mut extra: Vec<(String, String)> = answer["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), text(v))).collect();
            extra.push(("X-Joy-Run".into(), run));
            let kind = extra.iter().position(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|i| extra.remove(i).1);
            match &answer["body"] {
                Value::String(s) => send(stream, status, kind.as_deref().unwrap_or("text/plain; charset=utf-8"), &extra, s.as_bytes()),
                o => send(stream, status, kind.as_deref().unwrap_or("application/json"), &extra, o.to_string().as_bytes()),
            }
        }
        Err(_) => reply(stream, 202, &json!({"run": run, "status": "still running"})),
    }
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A form trigger's questions: (name, label, kind, must-fill, choices).
pub fn form_fields(spec: &str) -> Vec<(String, String, String, bool, Vec<String>)> {
    let mut out = Vec::new();
    for line in spec.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // A line of dashes starts a new page of the form; words after it are the page's title.
        if line.starts_with("---") {
            out.push(("_page".to_string(), line.trim_start_matches('-').trim().to_string(), "page".to_string(), false, Vec::new()));
            continue;
        }
        let (name, rest) = line.split_once(':').unwrap_or((line, line));
        let mut label = rest.trim().to_string();
        let must = label.contains('*');
        label = label.replace('*', "").trim().to_string();
        let (mut kind, mut picks) = ("text".to_string(), Vec::new());
        if let (Some(a), true) = (label.rfind('('), label.ends_with(')')) {
            let k = label[a + 1..label.len() - 1].trim().to_string();
            if let Some(list) = k.strip_prefix("pick:") {
                kind = "pick".into();
                picks = list.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
                label = label[..a].trim().to_string();
            } else if ["long", "email", "number", "date", "yes", "file"].contains(&k.as_str()) {
                kind = k;
                label = label[..a].trim().to_string();
            }
        }
        let name: String = name.trim().chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
        if !name.is_empty() {
            out.push((name, label, kind, must, picks));
        }
    }
    out
}

/// A workflow's own form: GET shows it, POST starts a run with the answers.
/// The small page behind an approval's link. Looking at it changes nothing (chat apps open
/// links by themselves to show a preview); only pressing a button answers.
fn answer(stream: &TcpStream, req: &Req, id: &str) {
    let page = |title: &str, body: &str| format!("<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><meta name=robots content=noindex><title>{}</title><style>body{{font:16px system-ui,sans-serif;background:#0f1320;color:#e8ebf5;display:flex;justify-content:center;padding:40px 16px}}main{{width:100%;max-width:520px;background:#181d2e;border:1px solid #2a3150;border-radius:14px;padding:28px}}h1{{font-size:22px;margin:0 0 6px}}p,small{{color:#aab1c9}}pre{{white-space:pre-wrap;word-break:break-word;background:#0f1320;border:1px solid #2a3150;border-radius:8px;padding:12px;max-height:320px;overflow:auto;font-size:13px}}textarea{{width:100%;box-sizing:border-box;padding:10px;border-radius:8px;border:1px solid #2a3150;background:#0f1320;color:inherit;font:inherit;min-height:70px}}button{{margin:16px 10px 0 0;padding:11px 22px;border:0;border-radius:8px;background:#2fbf71;color:#fff;font:inherit;font-weight:600;cursor:pointer}}button.no{{background:#d9534f}}</style></head><body><main>{}</main></body></html>", html(title), body);
    let out = |status: u16, title: &str, body: &str| send(stream, status, "text/html; charset=utf-8", &[("Cache-Control".into(), "no-store".into()), ("Referrer-Policy".into(), "no-referrer".into())], page(title, body).as_bytes());
    let sent: HashMap<String, String> = String::from_utf8_lossy(&req.body).split('&').filter(|x| !x.is_empty()).map(|x| x.split_once('=').unwrap_or((x, ""))).map(|(k, v)| (url_decode(k), url_decode(v))).collect();
    let key = sent.get("key").or_else(|| req.query.get("key")).cloned().unwrap_or_default();
    let file = store::home().join("approvals").join(format!("{id}.json"));
    let found = if store::safe_id(id) { store::read_json(&file) } else { None };
    // A wrong key and a question that is not there look the same from outside.
    let Some(mut a) = found.filter(|a| crate::outside::same(&text(&a["key"]), &key)) else {
        return out(404, "Nothing to answer here", "<h1>Nothing to answer here</h1><p>This link is not right, or the question was removed.</p>");
    };
    let head = format!("<h1>{}</h1><p>{} · {}</p>", html(&text(&a["title"])), html(&text(&a["workflow_name"])), html(&text(&a["step"])));
    if a["status"] != "waiting" {
        return out(200, "Already answered", &format!("{head}<p>This was answered already: <b>{}</b>.</p>", html(&text(&a["status"]))));
    }
    if req.method != "POST" {
        return out(200, &text(&a["title"]), &format!("{head}<pre>{}</pre><form method=post><input type=hidden name=key value='{}'><textarea name=note placeholder='A note (optional)'></textarea><button name=answer value=approve>Approve</button><button class=no name=answer value=decline>Decline</button></form><small>Asked {}.</small>", html(&text(&a["message"])), html(&key), html(&text(&a["asked"]))));
    }
    let yes = match sent.get("answer").map(|s| s.as_str()) {
        Some("approve") => true,
        Some("decline") => false,
        _ => return out(400, "Not answered", &format!("{head}<p>Press Approve or Decline.</p>")),
    };
    a["status"] = json!(if yes { "approved" } else { "declined" });
    a["note"] = json!(sent.get("note").cloned().unwrap_or_default().chars().take(2000).collect::<String>());
    a["decided"] = json!(crate::clock::iso(crate::clock::now_ms()));
    a["through"] = json!("link");
    if let Err(e) = store::write_json(&file, &a) {
        return out(500, "Not saved", &format!("{head}<p>The answer could not be saved: {}</p>", html(&e)));
    }
    sched::tend_parked(crate::clock::now_ms());
    out(200, "Thank you", &format!("{head}<p>Your answer was <b>{}</b>. The workflow carries on. You can close this page.</p>", if yes { "Approve" } else { "Decline" }))
}

/// A run's own address: calling it carries on the run whose Wait step is waiting for a call.
fn resume(stream: &TcpStream, req: &Req, id: &str) {
    let key = req.query.get("key").cloned().unwrap_or_default();
    if !store::safe_id(id) || !crate::outside::same(&crate::outside::run_key(id), &key) {
        return fail(stream, 404, "No run is waiting at this address.");
    }
    let file = store::home().join("parked").join(format!("{id}.json"));
    let Some(parked) = store::read_json(&file).filter(|p| p["park"]["kind"] == "call") else {
        return fail(stream, 409, "This run is not waiting for a call right now (it has not reached its Wait step yet, or it has gone on already).");
    };
    let call = crate::outside::call_item(&req.method, &req.query, &req.body);
    let items = parked["inputs"]["main"].as_array().cloned().unwrap_or_default().iter().map(|it| {
        let mut it = crate::nodes::as_object(it);
        it["call"] = call.clone();
        it
    }).collect();
    engine::carry_on(&file, &parked, vec![("main".to_string(), items)]);
    reply(stream, 200, &json!({"ok": true, "run": id, "note": "The run carries on."}))
}

fn form(stream: &TcpStream, req: &Req, rest: &str, test: bool) {
    let rest = rest.trim_matches('/');
    let found = (if test { store::workflows() } else { crate::limits::live_workflows() }).into_iter().find_map(|w| {
        let node = w["nodes"].as_array()?.iter().find(|n| n["type"] == "trigger.form" && n["disabled"] != true && n["params"]["path"].as_str().unwrap_or("my-form").trim_matches('/') == rest)?;
        Some((w.clone(), node.clone()))
    });
    let page = |title: &str, body: &str| format!("<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>{}</title><style>body{{font:16px system-ui,sans-serif;background:#0f1320;color:#e8ebf5;display:flex;justify-content:center;padding:40px 16px}}main{{width:100%;max-width:520px;background:#181d2e;border:1px solid #2a3150;border-radius:14px;padding:28px}}h1{{font-size:22px;margin:0 0 6px}}p{{color:#aab1c9}}label{{display:block;margin:16px 0 6px;font-weight:600}}input,textarea,select{{width:100%;box-sizing:border-box;padding:10px;border-radius:8px;border:1px solid #2a3150;background:#0f1320;color:inherit;font:inherit}}input[type=checkbox]{{width:auto}}textarea{{min-height:110px}}button{{margin-top:20px;padding:11px 22px;border:0;border-radius:8px;background:#6d7cff;color:#fff;font:inherit;font-weight:600;cursor:pointer}}</style></head><body><main>{}</main></body></html>", html(title), body);
    let Some((wf, node)) = found else {
        return send(stream, 404, "text/html; charset=utf-8", &[], page("No form here", "<h1>No form here</h1><p>No switched-on workflow has a form at this address.</p>").as_bytes());
    };
    let p = |name: &str, default: &str| match &node["params"][name] {
        Value::Null => default.to_string(),
        v => text(v),
    };
    let fields = form_fields(&p("fields", "name: Your name"));
    let title = p("title", "Tell us");
    if req.method != "POST" {
        let files = fields.iter().any(|f| f.2 == "file");
        let paged = fields.iter().any(|f| f.2 == "page");
        let mut body = format!("<h1>{}</h1><p>{}</p><form method=post{}>{}", html(&title), html(&p("intro", "")), if files { " enctype='multipart/form-data'" } else { "" }, if paged { "<section class=pg>" } else { "" });
        for (name, label, kind, must, picks) in &fields {
            if kind == "page" {
                body += &format!("</section><section class=pg>{}", if label.is_empty() { String::new() } else { format!("<h2>{}</h2>", html(label)) });
                continue;
            }
            let need = if *must { " required" } else { "" };
            body += &format!("<label for='{name}'>{}{}</label>", html(label), if *must { " *" } else { "" });
            body += &match kind.as_str() {
                "long" => format!("<textarea id='{name}' name='{name}'{need}></textarea>"),
                "yes" => format!("<input type=checkbox id='{name}' name='{name}' value='yes'>"),
                "file" => format!("<input type=file id='{name}' name='{name}'{need}>"),
                "pick" => format!("<select id='{name}' name='{name}'{need}>{}</select>", picks.iter().map(|o| format!("<option>{}</option>", html(o))).collect::<String>()),
                k => format!("<input type='{k}' id='{name}' name='{name}'{need}>"),
            };
        }
        if paged {
            // One page at a time, with Back and Next; a page's must-fill questions are checked
            // before going on. Without scripts every page simply shows, one under the other.
            body += &format!("</section><div id=nav><button type=button id=bk>Back</button><span id=pn></span><button type=button id=nx>Next</button><button type=submit id=sb>{}</button></div></form><script>(()=>{{const P=[...document.querySelectorAll('section.pg')].filter(s=>s.children.length),g=i=>document.getElementById(i);let at=0;document.querySelectorAll('section.pg').forEach(s=>{{if(!s.children.length)s.remove()}});const show=()=>{{P.forEach((s,i)=>s.style.display=i==at?'':'none');g('bk').style.visibility=at?'visible':'hidden';g('nx').style.display=at<P.length-1?'':'none';g('sb').style.display=at==P.length-1?'':'none';g('pn').textContent='Page '+(at+1)+' of '+P.length}};const ok=()=>[...P[at].querySelectorAll('input,textarea,select')].every(e=>e.reportValidity());g('nx').onclick=()=>{{if(ok()){{at++;show();scrollTo(0,0)}}}};g('bk').onclick=()=>{{at--;show()}};document.forms[0].addEventListener('keydown',e=>{{if(e.key=='Enter'&&e.target.tagName!='TEXTAREA'&&at<P.length-1){{e.preventDefault();g('nx').click()}}}});show()}})()</script><style>h2{{font-size:17px;margin:18px 0 0}}#nav{{display:flex;align-items:center;gap:12px}}#nav span{{color:#aab1c9;flex:1;text-align:center;margin-top:20px}}#bk{{background:#2a3150}}</style>", html(&p("button", "Send")));
        } else {
            body += &format!("<button type=submit>{}</button></form>", html(&p("button", "Send")));
        }
        return send(stream, 200, "text/html; charset=utf-8", &[], page(&title, &body).as_bytes());
    }
    let kind_sent = req.headers.get("content-type").cloned().unwrap_or_default();
    let mut uploads: HashMap<String, (String, String, Vec<u8>)> = HashMap::new();
    let sent: HashMap<String, String> = if kind_sent.contains("json") {
        serde_json::from_slice::<Value>(&req.body).ok().and_then(|v| v.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), text(v))).collect())).unwrap_or_default()
    } else if kind_sent.starts_with("multipart/form-data") {
        let mut words = HashMap::new();
        for (name, file, kind, data) in multipart(&kind_sent, &req.body) {
            match file {
                Some(f) if !f.is_empty() => {
                    uploads.insert(name, (f, kind, data));
                }
                Some(_) => {}
                None => {
                    words.insert(name, String::from_utf8_lossy(&data).to_string());
                }
            }
        }
        words
    } else {
        String::from_utf8_lossy(&req.body).split('&').filter(|x| !x.is_empty()).map(|x| x.split_once('=').unwrap_or((x, ""))).map(|(k, v)| (url_decode(k), url_decode(v))).collect()
    };
    let mut item = serde_json::Map::new();
    let folder = store::home().join("uploads").join(store::new_id("u"));
    for (name, label, kind, must, _) in &fields {
        if kind == "page" {
            continue;
        }
        if kind == "file" {
            // The file is kept in Joy Flow's own uploads folder; the run gets where it is.
            let Some((given, mime, data)) = uploads.remove(name) else {
                if *must {
                    return send(stream, 400, "text/html; charset=utf-8", &[], page(&title, &format!("<h1>{}</h1><p>Please add a file for: {}. Go back and try again.</p>", html(&title), html(label))).as_bytes());
                }
                item.insert(name.clone(), Value::Null);
                continue;
            };
            // Only the name's last part, and only plain characters, reach the disk.
            let last = given.rsplit(['/', '\\']).next().unwrap_or("");
            let mut safe: String = last.chars().map(|c| if c.is_alphanumeric() || ['.', '-', '_', ' '].contains(&c) { c } else { '_' }).take(120).collect();
            if safe.trim_matches(['.', ' ']).is_empty() {
                safe = "file".into();
            }
            let to = folder.join(format!("{name}-{}", safe.trim_start_matches('.')));
            if let Err(e) = store::write_whole(&to, &data) {
                return send(stream, 500, "text/html; charset=utf-8", &[], page(&title, &format!("<h1>{}</h1><p>The file could not be kept: {}</p>", html(&title), html(&e))).as_bytes());
            }
            item.insert(name.clone(), json!({"name": last, "path": to.to_string_lossy(), "bytes": data.len(), "type": mime}));
            continue;
        }
        let v = sent.get(name).cloned().unwrap_or_default();
        if *must && v.trim().is_empty() {
            return send(stream, 400, "text/html; charset=utf-8", &[], page(&title, &format!("<h1>{}</h1><p>Please fill in: {}. Go back and try again.</p>", html(&title), html(label))).as_bytes());
        }
        item.insert(name.clone(), match kind.as_str() {
            "yes" => json!(v == "yes" || v == "true" || v == "on"),
            "number" => v.trim().parse::<f64>().map(crate::expr::num).unwrap_or(Value::Null),
            _ => json!(v),
        });
    }
    item.insert("sent".into(), json!(crate::clock::iso(crate::clock::now_ms())));
    if engine::admit(&wf).is_err() {
        return send(stream, 429, "text/html; charset=utf-8", &[], page(&title, &format!("<h1>{}</h1><p>This form is busy just now. Please go back and send it again in a minute.</p>", html(&title))).as_bytes());
    }
    let run = engine::spawn(Start { workflow: wf, trigger: node["id"].as_str().map(String::from), mode: "form".into(), data: vec![Value::Object(item)], ..Default::default() });
    send(stream, 200, "text/html; charset=utf-8", &[("X-Joy-Run".into(), run)], page(&title, &format!("<h1>{}</h1><p>{}</p>", html(&title), html(&p("thanks", "Thank you.")))).as_bytes());
}

/// The parts of a form sent with files: (field, file name if it is a file, its type, bytes).
pub fn multipart(content_type: &str, body: &[u8]) -> Vec<(String, Option<String>, String, Vec<u8>)> {
    let Some(b) = content_type.split(';').map(str::trim).find_map(|p| p.strip_prefix("boundary=")).map(|b| b.trim_matches('"')) else { return Vec::new() };
    let mark = format!("--{b}").into_bytes();
    let find = |hay: &[u8], needle: &[u8], from: usize| -> Option<usize> { if needle.is_empty() || hay.len() < needle.len() { None } else { (from..=hay.len() - needle.len()).find(|i| &hay[*i..*i + needle.len()] == needle) } };
    let mut out = Vec::new();
    let Some(mut at) = find(body, &mark, 0) else { return out };
    loop {
        at += mark.len();
        if body[at..].starts_with(b"--") {
            break;
        }
        let Some(end) = find(body, &mark, at) else { break };
        // A part: its own header lines, an empty line, then the bytes (a line break closes them).
        let part = &body[at..end];
        let part = part.strip_prefix(b"\r\n").unwrap_or(part);
        let part = part.strip_suffix(b"\r\n").unwrap_or(part);
        if let Some(cut) = find(part, b"\r\n\r\n", 0) {
            let head = String::from_utf8_lossy(&part[..cut]).to_string();
            let value = |line: &str, key: &str| line.split(';').map(str::trim).find_map(|p| p.strip_prefix(&format!("{key}=")).map(|v| v.trim_matches('"').to_string()));
            let disp = head.lines().find(|l| l.to_lowercase().starts_with("content-disposition:")).unwrap_or("");
            let kind = head.lines().find(|l| l.to_lowercase().starts_with("content-type:")).and_then(|l| l.split_once(':')).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
            if let Some(name) = value(disp, "name") {
                out.push((name, value(disp, "filename"), kind, part[cut + 4..].to_vec()));
            }
        }
        at = end;
    }
    out
}

/// The words of a run's result that a chat shows: the named field, else the first usual one.
pub fn chat_answer(result: &Value, field: &str) -> String {
    let item = match result {
        Value::Array(a) => a.last().cloned().unwrap_or(Value::Null),
        o => o.clone(),
    };
    let said = |v: &Value| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Null | Value::String(_) => None,
        o => Some(serde_json::to_string_pretty(o).unwrap_or_default()),
    };
    let field = field.trim();
    if !field.is_empty() {
        return said(&crate::expr::get_path(&item, field)).unwrap_or_default();
    }
    ["reply", "answer", "text", "message", "output"].iter().find_map(|k| said(&item[*k])).or_else(|| said(&item)).unwrap_or_default()
}

fn chat_file(wid: &str, session: &str) -> std::path::PathBuf {
    store::home().join("chats").join(wid).join(format!("{session}.json"))
}

/// A chat trigger: GET gives the chat page (or a session's talk so far), POST one message.
/// The message starts a run and the caller waits for what the workflow ends with.
fn chat(stream: &TcpStream, req: &Req, rest: &str, test: bool) {
    let rest = rest.trim_matches('/');
    let found = (if test { store::workflows() } else { crate::limits::live_workflows() }).into_iter().find_map(|w| {
        let node = w["nodes"].as_array()?.iter().find(|n| n["type"] == "trigger.chat" && n["disabled"] != true && n["params"]["path"].as_str().unwrap_or("my-chat").trim_matches('/') == rest)?;
        Some((w.clone(), node.clone()))
    });
    let Some((wf, node)) = found else {
        return send(stream, 404, "text/html; charset=utf-8", &[], b"<!doctype html><meta charset=utf-8><title>No chat here</title><body style='font:16px system-ui;background:#0f1320;color:#e8ebf5;padding:40px'><h1>No chat here</h1><p>No switched-on workflow has a chat at this address.</p>");
    };
    let p = |name: &str, default: &str| match &node["params"][name] {
        Value::Null => default.to_string(),
        v => text(v),
    };
    let wid = text(&wf["id"]);
    let turns = node["params"]["turns"].as_f64().unwrap_or(10.0).clamp(0.0, 100.0) as usize;
    // A session is the browser's own random name for one talk; only safe characters reach the disk.
    let safe = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(64).collect() };
    if req.method != "POST" {
        if let Some(s) = req.query.get("history") {
            let s = safe(s);
            let h = if s.is_empty() { None } else { store::read_json(&chat_file(&wid, &s)) };
            return reply(stream, 200, &json!({"history": h.unwrap_or(json!([]))}));
        }
        let page = include_str!("chat.html").replace("__TITLE__", &html(&p("title", "Chat"))).replace("__PLACEHOLDER__", &html(&p("placeholder", "Type a message"))).replace("__HELLO__", &json!(p("hello", "")).to_string().replace('<', "\\u003c"));
        return send(stream, 200, "text/html; charset=utf-8", &[], page.as_bytes());
    }
    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let message = text(&body["message"]);
    if message.trim().is_empty() {
        return fail(stream, 400, "send {\"message\": \"...\"}");
    }
    if message.len() > 100_000 {
        return fail(stream, 413, "that message is too long");
    }
    let session = Some(safe(&text(&body["session"]))).filter(|s| !s.is_empty()).unwrap_or_else(|| store::new_id("c"));
    let file = chat_file(&wid, &session);
    let mut history: Vec<Value> = if turns == 0 { vec![] } else { store::read_json(&file).and_then(|h| h.as_array().cloned()).unwrap_or_default() };
    if engine::admit(&wf).is_err() {
        return reply(stream, 429, &json!({"ok": false, "reply": "This chat is busy just now. Please send that again in a minute.", "session": session}));
    }
    let limit = wf["settings"]["timeout_s"].as_u64().filter(|t| *t > 0).unwrap_or(300);
    let (tx, rx) = std::sync::mpsc::channel();
    let item = json!({"message": message, "session": session, "history": history, "sent": crate::clock::iso(crate::clock::now_ms())});
    let run = engine::spawn(Start { workflow: wf, trigger: node["id"].as_str().map(String::from), mode: "chat".into(), data: vec![item], respond: Some(tx), depth: 0, resume: None });
    let mut keep = true;
    // The chat page asks for the answer as it is written: pieces go out as events while the
    // run works, then one last event carries the same answer a plain call gets.
    let streaming = body["stream"] == true;
    let mut out = stream;
    let first = if streaming {
        let pieces = crate::live::open(&run);
        let _ = out.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n").and_then(|_| out.flush());
        let until = std::time::Instant::now() + Duration::from_secs(limit + 5);
        let mut end = Err(std::sync::mpsc::RecvTimeoutError::Timeout);
        while std::time::Instant::now() < until {
            if let Ok(a) = rx.try_recv() {
                end = Ok(a);
                break;
            }
            match pieces.recv_timeout(Duration::from_millis(40)) {
                Ok(piece) => {
                    let _ = out.write_all(format!("data: {}\n\n", json!({ "piece": piece })).as_bytes()).and_then(|_| out.flush());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(40)),
                Err(_) => {}
            }
        }
        crate::live::close(&run);
        end
    } else {
        rx.recv_timeout(Duration::from_secs(limit + 5))
    };
    let (ok, said) = match first {
        Ok(a) if a["status"] == 200 => {
            // A workflow that ends with remember: false (a message Guardrails blocked, say)
            // keeps that turn out of the talk, so it is not handed to a later run.
            let last = match &a["body"] {
                Value::Array(items) => items.last().cloned().unwrap_or(Value::Null),
                o => o.clone(),
            };
            keep = last["remember"] != false;
            (true, chat_answer(&a["body"], &p("reply", "")))
        }
        Ok(a) if a["status"] == 202 => (true, "I have passed this on and am waiting for an answer.".to_string()),
        // The reason stays in the run's record; the person chatting is not shown the workflow's insides.
        Ok(a) => (false, if test { format!("The workflow failed: {}", text(&a["body"]["error"])) } else { "Sorry, something went wrong on my side. Please try again.".to_string() }),
        Err(_) => (false, "That is taking longer than expected. Please try again in a moment.".to_string()),
    };
    let said = if said.trim().is_empty() { "(The workflow finished without an answer.)".to_string() } else { said };
    if ok && keep && turns > 0 {
        history.push(json!({"role": "user", "content": message}));
        history.push(json!({"role": "assistant", "content": said}));
        let extra = history.len().saturating_sub(turns * 2);
        history.drain(..extra);
        store::write_json(&file, &Value::Array(history)).ok();
    }
    let last = json!({"ok": ok, "reply": said, "session": session, "run": run});
    if streaming {
        let mut last = last;
        last["done"] = json!(true);
        let _ = out.write_all(format!("data: {last}\n\n").as_bytes()).and_then(|_| out.flush());
        return;
    }
    reply(stream, 200, &last)
}

/// A plain call to the local service (the command line uses it): (status, body).
pub fn call(port: u16, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, String), String> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("Joy Flow isn't running on port {port}: {e}"))?;
    let b = body.map(|b| b.to_string()).unwrap_or_default();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Joy-Flow: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()).map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    s.read_to_end(&mut all).map_err(|e| e.to_string())?;
    let t = String::from_utf8_lossy(&all).to_string();
    let status = t.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    Ok((status, t.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default()))
}
