//! Links that let someone outside the editor move a waiting run on: the page that answers an
//! approval, and a run's own address that a Wait step can wait on. Each link carries a key that
//! cannot be guessed; nothing here changes anything without it.

use crate::expr::text;
use crate::store;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};

static PORT: AtomicU32 = AtomicU32::new(5670);

pub fn set_port(port: u16) {
    PORT.store(port as u32, Ordering::Relaxed);
}

pub fn port() -> u16 {
    PORT.load(Ordering::Relaxed) as u16
}

/// Where other people reach this Joy Flow: the variable `public_address`, else
/// $JOYFLOW_PUBLIC_URL, else this computer's own address (which only works on this computer).
pub fn base() -> String {
    let named = text(&store::variables()["public_address"]);
    let named = if named.trim().is_empty() || named == "null" { std::env::var("JOYFLOW_PUBLIC_URL").unwrap_or_default() } else { named };
    match named.trim().trim_end_matches('/') {
        "" => format!("http://127.0.0.1:{}", PORT.load(Ordering::Relaxed)),
        a => a.to_string(),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A new key nobody can guess.
pub fn key() -> String {
    format!("{:016x}{:016x}", store::random_u64(), store::random_u64())
}

/// This data folder's own secret, made on first use. Run keys are worked out from it, so a
/// step can know its run's address before the run waits.
fn secret() -> String {
    let file = store::home().join("links.key");
    if let Ok(s) = std::fs::read_to_string(&file) {
        if s.trim().len() >= 32 {
            return s.trim().to_string();
        }
    }
    let s = format!("{}{}", key(), key());
    let _ = store::write_whole(&file, s.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    s
}

pub fn run_key(run_id: &str) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, format!("{}:resume:{run_id}", secret()).as_bytes()).as_ref())[..32].to_string()
}

/// The address that carries a run on while one of its Wait steps waits for a call.
pub fn resume_url(run_id: &str) -> String {
    format!("{}/resume/{run_id}?key={}", base(), run_key(run_id))
}

pub fn answer_url(id: &str, key: &str) -> String {
    format!("{}/answer/{id}?key={key}", base())
}

/// Compares two keys without stopping at the first difference.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && !a.is_empty() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Sends a question and its link to a web address. The message is shaped so that the incoming
/// webhooks of Slack, Teams and Mattermost (`text`), Discord (`content`) and anything of your
/// own (`title`, `message`, `link`) can all read it.
pub fn tell(url: &str, title: &str, message: &str, link: &str) -> Result<(), String> {
    let words = format!("{title}\n{message}\nAnswer here: {link}");
    let body = json!({"text": words, "content": words, "title": title, "message": message, "link": link, "from": "Joy Flow"});
    match crate::nodes::agent(url, std::time::Duration::from_secs(20))?.post(url).set("Content-Type", "application/json").send_string(&body.to_string()) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, _)) => Err(format!("{url} answered {code} when sent the question")),
        Err(e) => Err(format!("can't reach {url} to send the question: {e}")),
    }
}

/// What a call to a run's address carried, for the items that go on.
pub fn call_item(method: &str, query: &std::collections::HashMap<String, String>, body: &[u8]) -> Value {
    let q: serde_json::Map<String, Value> = query.iter().filter(|(k, _)| k.as_str() != "key").map(|(k, v)| (k.clone(), json!(v))).collect();
    let body = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| if body.is_empty() { Value::Null } else { json!(String::from_utf8_lossy(body)) });
    json!({"called": true, "method": method, "query": q, "body": body})
}

/// What is sent about a finished run: when, how long, how it ended, and each step's name,
/// kind, time and item counts. The data the steps worked on is left out; it stays here.
pub fn run_summary(record: &Value) -> Value {
    let steps: Vec<Value> = record["steps"].as_array().into_iter().flatten().map(|s| json!({"name": s["name"], "type": s["type"], "ms": s["ms"], "items_in": s["items_in"], "out": s["out"], "error": s["error"]})).collect();
    json!({"from": "Joy Flow", "run": record["id"], "workflow_id": record["workflow_id"], "workflow": record["workflow_name"], "mode": record["mode"], "status": record["status"], "started": record["started"], "finished": record["finished"], "ms": record["ms"], "error": record["error"], "ai": record["ai"], "steps": steps})
}

/// Sends a finished run's summary to the address in the variable `runs_to`, if there is one
/// (`runs_to_only` set to "failed" sends failures only). It is sent from a thread of its own
/// and tried three times, so a slow or absent listener never holds a run up.
pub fn tell_run(record: &Value) {
    let vars = store::variables();
    let url = text(&vars["runs_to"]).trim().to_string();
    if url.is_empty() || url == "null" || !(url.starts_with("http://") || url.starts_with("https://")) {
        return;
    }
    if text(&vars["runs_to_only"]).trim() == "failed" && record["status"] != "error" {
        return;
    }
    let otel = text(&vars["runs_to_form"]).trim().eq_ignore_ascii_case("opentelemetry");
    let body = if otel { trace(record) } else { run_summary(record) }.to_string();
    let header = text(&vars["runs_to_header"]);
    // From the command line the program is about to end, so the record goes out before it does, once.
    let serving = crate::engine::SERVING.load(Ordering::Relaxed);
    let work = move || {
        for attempt in 0..if serving { 3u64 } else { 1 } {
            let Ok(agent) = crate::nodes::agent(&url, std::time::Duration::from_secs(15)) else { return };
            let mut req = agent.post(&url).set("Content-Type", "application/json");
            // "Name: value", for a listener that wants a key.
            if let Some((k, v)) = header.split_once(':') {
                if !k.trim().is_empty() && k != "null" {
                    req = req.set(k.trim(), v.trim());
                }
            }
            match req.send_string(&body) {
                Ok(_) => return,
                Err(ureq::Error::Status(code, _)) if code < 500 && code != 429 => {
                    eprintln!("joyflow: {url} answered {code} to a run record; not sent again");
                    return;
                }
                Err(_) if serving => std::thread::sleep(std::time::Duration::from_secs(2 + attempt * 5)),
                Err(_) => {}
            }
        }
        eprintln!("joyflow: a run record could not be sent to {url}");
    };
    if serving {
        std::thread::spawn(work);
    } else {
        work();
    }
}

fn hex_of(words: &str, n: usize) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, words.as_bytes());
    d.as_ref().iter().take(n).map(|b| format!("{b:02x}")).collect()
}

/// A run as an OpenTelemetry trace, in the JSON that a collector takes at /v1/traces: one span
/// for the run and one under it for each step. Like the run record, it carries no step data.
pub fn trace(record: &Value) -> Value {
    let attr = |k: &str, v: &Value| match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({"key": k, "value": {"intValue": n.to_string()}}),
        Value::Number(n) => json!({"key": k, "value": {"doubleValue": n}}),
        Value::Bool(b) => json!({"key": k, "value": {"boolValue": b}}),
        v => json!({"key": k, "value": {"stringValue": text(v)}}),
    };
    let nano = |ms: i64| format!("{}000000", ms.max(0));
    let run = text(&record["id"]);
    let trace_id = hex_of(&run, 16);
    let root = hex_of(&format!("{run}/run"), 8);
    let start = crate::clock::parse_iso(&text(&record["started"])).unwrap_or(0);
    let status = |failed: bool, why: &Value| if failed { json!({"code": 2, "message": text(why).chars().take(500).collect::<String>()}) } else { json!({"code": 1}) };
    let mut attrs = vec![
        attr("joyflow.run.id", &record["id"]),
        attr("joyflow.workflow.id", &record["workflow_id"]),
        attr("joyflow.workflow.name", &record["workflow_name"]),
        attr("joyflow.run.mode", &record["mode"]),
        attr("joyflow.run.status", &record["status"]),
    ];
    if let Some(ai) = record["ai"].as_object() {
        for k in ["calls", "tokens_in", "tokens_out", "cost_usd"] {
            if ai.get(k).map(|v| v.is_number()).unwrap_or(false) {
                attrs.push(attr(&format!("joyflow.ai.{k}"), &ai[k]));
            }
        }
    }
    let mut spans = vec![json!({
        "traceId": trace_id, "spanId": root, "name": text(&record["workflow_name"]), "kind": 2,
        "startTimeUnixNano": nano(start), "endTimeUnixNano": nano(start + record["ms"].as_i64().unwrap_or(0)),
        "attributes": attrs, "status": status(record["status"] == "error", &record["error"]),
    })];
    for (i, step) in record["steps"].as_array().into_iter().flatten().enumerate() {
        let at = start + step["at"].as_i64().unwrap_or(0);
        let mut a = vec![attr("joyflow.step.id", &step["node"]), attr("joyflow.step.type", &step["type"]), attr("joyflow.step.items_in", &step["items_in"]), attr("joyflow.step.tries", &step["tries"])];
        for k in ["skipped", "pinned", "waiting"] {
            if step[k] == true {
                a.push(attr(&format!("joyflow.step.{k}"), &step[k]));
            }
        }
        spans.push(json!({
            "traceId": trace_id, "spanId": hex_of(&format!("{run}/{i}"), 8), "parentSpanId": root, "name": text(&step["name"]), "kind": 1,
            "startTimeUnixNano": nano(at), "endTimeUnixNano": nano(at + step["ms"].as_i64().unwrap_or(0)),
            "attributes": a, "status": status(!step["error"].is_null(), &step["error"]),
        }));
    }
    json!({"resourceSpans": [{
        "resource": {"attributes": [attr("service.name", &json!("joyflow")), attr("service.version", &json!(env!("CARGO_PKG_VERSION")))]},
        "scopeSpans": [{"scope": {"name": "joyflow", "version": env!("CARGO_PKG_VERSION")}, "spans": spans}],
    }]})
}
