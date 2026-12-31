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
