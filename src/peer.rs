//! Work on another computer: a step here can run a workflow (or, if that computer allows
//! it, one step) on another computer that runs Joy Flow, and get the items back.
//!
//! The other computer must have sharing switched on. It then listens on the network, but
//! answers outsiders only at /api/peer/ and only with its sharing password; the editor and
//! everything else stay on that computer alone. Whoever has the password can run that
//! computer's workflows, so it is as precious as a sign-in.
use crate::engine::{self, Ports, Start};
use crate::expr::text;
use crate::nodes::Ctx;
use crate::store;
use serde_json::{json, Value};

/// This computer's sharing settings: {"on", "token", "steps"}.
pub fn settings() -> Value {
    store::read_json(&store::home().join("share.json")).filter(Value::is_object).unwrap_or_else(|| json!({"on": false, "token": "", "steps": false}))
}

pub fn save(on: bool, steps: bool, new_token: bool) -> Result<Value, String> {
    let mut s = settings();
    s["on"] = json!(on);
    s["steps"] = json!(steps);
    if new_token || (on && s["token"].as_str().unwrap_or("").len() < 20) {
        s["token"] = json!(format!("{:016x}{:016x}{:016x}", store::random_u64(), store::random_u64(), store::random_u64()));
    }
    let file = store::home().join("share.json");
    store::write_json(&file, &s)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(s)
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A call from another computer. `auth` is its Authorization header.
pub fn serve(method: &str, what: &str, auth: &str, body: &Value) -> Result<Value, (u16, String)> {
    let s = settings();
    let token = s["token"].as_str().unwrap_or("");
    if s["on"] != true || token.len() < 20 {
        return Err((403, "This computer does not share its Joy Flow.".into()));
    }
    if !same(auth.strip_prefix("Bearer ").unwrap_or("").trim(), token) {
        // Guessing must be slow.
        std::thread::sleep(std::time::Duration::from_millis(500));
        return Err((403, "The sharing password is not right.".into()));
    }
    let items = body["items"].as_array().cloned().unwrap_or_default();
    let run = |wf: Value, trigger: Option<String>| {
        let (record, result) = engine::run(Start { workflow: wf, trigger, mode: "shared".into(), data: items.clone(), ..Default::default() }, store::new_id("r"), Default::default());
        match result {
            Ok(items) => json!({"status": "done", "items": items, "run": record["id"]}),
            Err(e) => json!({"status": record["status"], "error": e, "run": record["id"]}),
        }
    };
    match (method, what) {
        ("GET", "hello") => Ok(json!({"name": "Joy Flow", "version": env!("CARGO_PKG_VERSION"), "steps": s["steps"] == true, "busy": engine::going().len(), "workflows": store::workflows().iter().map(|w| w["name"].clone()).collect::<Vec<_>>()})),
        ("POST", "run") => {
            let which = text(&body["workflow"]);
            let wf = store::workflow(which.trim()).or_else(|| store::workflows().into_iter().find(|w| w["name"] == which.trim())).ok_or((404, format!("That computer has no workflow '{which}'.")))?;
            let wf = store::live_copy(wf);
            let trigger = wf["nodes"].as_array().into_iter().flatten().find(|x| x["type"] == "trigger.flow").and_then(|x| x["id"].as_str()).map(String::from);
            Ok(run(wf, trigger))
        }
        ("POST", "step") => {
            if s["steps"] != true {
                return Err((403, "That computer shares its workflows, not single steps.".into()));
            }
            let ty = text(&body["type"]);
            if crate::nodes::kind(&ty).map(|k| k.trigger || k.inputs.is_empty()).unwrap_or(true) {
                return Err((400, format!("'{ty}' is not a step that can be run this way.")));
            }
            let wf = json!({"id": "shared-step", "name": format!("A shared step ({ty})"), "nodes": [{"id": "in", "name": "From the other computer", "type": "trigger.manual", "params": {}}, {"id": "step", "name": ty, "type": ty, "params": body["params"]}], "edges": [{"from": "in", "out": "main", "to": "step", "in": crate::nodes::kind(&ty).map(|k| k.inputs[0]).unwrap_or("main")}]});
            Ok(run(wf, None))
        }
        _ => Err((404, "There is nothing at this address.".into())),
    }
}

/// The step: sends the items to the other computer and gives back what it answers.
pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let auth = c.credential("credential")?.ok_or("pick the other computer (a connection of kind 'Another computer running Joy Flow')")?;
    let base = text(&auth.data["url"]).trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err("the connection has no address (like http://192.168.1.20:5670)".into());
    }
    crate::perms::net(c.exec, &base)?;
    let token = text(&auth.data["token"]);
    let one = c.text("do", 0)? == "run one step there";
    let body = if one { json!({"type": c.text("step", 0)?, "params": c.raw("params"), "items": c.items()}) } else { json!({"workflow": c.text("workflow", 0)?, "items": c.items()}) };
    let url = format!("{base}/api/peer/{}", if one { "step" } else { "run" });
    let timeout = std::time::Duration::from_secs_f64(c.num("timeout", 0)?.clamp(1.0, 86_400.0));
    let answer = crate::nodes::agent(&url, timeout)?.post(&url).set("Authorization", &format!("Bearer {token}")).set("Content-Type", "application/json").send_string(&body.to_string());
    let v: Value = match answer {
        Ok(r) => r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or("the other computer's answer could not be read")?,
        Err(ureq::Error::Status(code, r)) => {
            let said: Value = r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            return Err(format!("the other computer said no ({code}): {}", said["error"].as_str().unwrap_or("no reason given")));
        }
        Err(e) => return Err(format!("can't reach the other computer at {base}: {e}")),
    };
    if v["status"] != "done" {
        return Err(format!("on the other computer: {}", v["error"].as_str().unwrap_or("the run did not finish")));
    }
    Ok(vec![("main".into(), v["items"].as_array().cloned().unwrap_or_default())])
}

/// Why a call to another computer gave nothing: it could not be reached at all (so the
/// work can go elsewhere), or it answered no (so sending it elsewhere would not help).
enum Lost {
    Away(String),
    No(String),
}

fn ask(base: &str, token: &str, get: bool, what: &str, body: &Value, timeout: std::time::Duration) -> Result<Value, Lost> {
    let url = format!("{base}/api/peer/{what}");
    let agent = crate::nodes::agent(&url, timeout).map_err(Lost::Away)?;
    let req = if get { agent.get(&url) } else { agent.post(&url) }.set("Authorization", &format!("Bearer {token}")).set("Content-Type", "application/json");
    match if get { req.call() } else { req.send_string(&body.to_string()) } {
        Ok(r) => r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or(Lost::Away("its answer could not be read".into())),
        Err(ureq::Error::Status(code, r)) => {
            let said: Value = r.into_string().ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
            Err(Lost::No(format!("it said no ({code}): {}", said["error"].as_str().unwrap_or("no reason given"))))
        }
        Err(e) => Err(Lost::Away(format!("it can't be reached: {e}"))),
    }
}

/// The pool step: several computers that run Joy Flow, used as one. The work goes to the
/// one doing least; a computer that is off or unreachable is passed over, and work that
/// was on its way to it goes to another. With "shared out", the items are dealt among all
/// that answer and worked on at the same time, and come back in their first order.
pub fn pool(c: &mut Ctx) -> Result<Ports, String> {
    let names: Vec<String> = match c.param("computers", 0)? {
        Value::Array(a) => a.iter().map(text).collect(),
        v => text(&v).split(['\n', ',']).map(|s| s.trim().to_string()).collect(),
    };
    let names: Vec<String> = names.into_iter().filter(|n| !n.is_empty()).collect();
    if names.is_empty() {
        return Err("name the computers: connections of kind 'Another computer running Joy Flow', one per line".into());
    }
    let workflow = c.text("workflow", 0)?;
    let timeout = std::time::Duration::from_secs_f64(c.num("timeout", 0)?.clamp(1.0, 86_400.0));
    let share = c.text("items", 0)?.starts_with("shared out");
    // Who is there, and how busy. A few seconds each, all asked at once.
    let mut known = Vec::new();
    for n in &names {
        let auth = crate::creds::auth(n).map_err(|e| format!("'{n}': {e}"))?;
        for v in &auth.secrets {
            if !c.exec.secrets.contains(v) {
                c.exec.secrets.push(v.clone());
            }
        }
        let base = text(&auth.data["url"]).trim().trim_end_matches('/').to_string();
        crate::perms::net(c.exec, &base)?;
        known.push((n.clone(), base, text(&auth.data["token"])));
    }
    let stop = c.exec.stop.clone();
    let hello = engine::side_by_side(&known, known.len(), &stop, |_, (_, base, token)| Ok(ask(base, token, true, "hello", &Value::Null, std::time::Duration::from_secs(4)).ok().map(|h| h["busy"].as_u64().unwrap_or(0))))?;
    let mut there: Vec<(usize, u64)> = hello.iter().enumerate().filter_map(|(i, b)| b.map(|b| (i, b))).collect();
    there.sort_by_key(|(i, b)| (*b, *i));
    if there.is_empty() {
        return Err(format!("none of the {} computers can be reached ({})", names.len(), names.join(", ")));
    }
    let order: Vec<usize> = there.iter().map(|(i, _)| *i).collect();
    // One piece of work: tried on its own computer first, then on the others in turn.
    let send = |first: usize, items: &[Value]| -> Result<(Vec<Value>, String), String> {
        let mut why = Vec::new();
        for k in 0..order.len() {
            let (name, base, token) = &known[order[(first + k) % order.len()]];
            match ask(base, token, false, "run", &json!({"workflow": workflow, "items": items}), timeout) {
                Ok(v) if v["status"] == "done" => return Ok((v["items"].as_array().cloned().unwrap_or_default(), name.clone())),
                Ok(v) => return Err(format!("on {name}: {}", v["error"].as_str().unwrap_or("the run did not finish"))),
                Err(Lost::No(e)) => return Err(format!("{name}: {e}")),
                Err(Lost::Away(e)) => why.push(format!("{name}: {e}")),
            }
        }
        Err(format!("no computer took the work ({})", why.join("; ")))
    };
    let all = c.items().to_vec();
    if !share || all.len() < 2 || order.len() < 2 {
        let (items, name) = send(0, &all)?;
        c.exec.log.push(format!("ran on {name}"));
        return Ok(vec![("main".into(), items)]);
    }
    // Dealt out evenly, in runs of neighbours so the first order is easy to keep.
    let parts = order.len().min(all.len());
    let size = all.len().div_ceil(parts);
    let chunks: Vec<&[Value]> = all.chunks(size).collect();
    let done = engine::side_by_side(&chunks, chunks.len(), &stop, |i, chunk| send(i, chunk))?;
    let mut out = Vec::new();
    for (i, (items, name)) in done.into_iter().enumerate() {
        c.exec.log.push(format!("{} item{} ran on {name}", chunks[i].len(), if chunks[i].len() == 1 { "" } else { "s" }));
        out.extend(items);
    }
    Ok(vec![("main".into(), out)])
}
