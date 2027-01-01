//! People and roles. Joy Flow is one person's program until that person adds others: each
//! gets a name, a role and a key of their own. From then on every call to the API that does
//! not come from this computer itself must carry a key, and may do only what its role allows.
//!
//! owner:  everything, including people, connections, sharing and variables.
//! editor: make, change, delete and run workflows, tables, tests and templates.
//! runner: look at everything a viewer sees, run saved workflows, stop runs, answer approvals.
//! viewer: look at workflows and runs; change nothing.

use crate::expr::text;
use crate::http::Req;
use crate::store;
use serde_json::{json, Value};

pub const ROLES: [&str; 4] = ["owner", "editor", "runner", "viewer"];

fn file() -> std::path::PathBuf {
    store::home().join("people.json")
}

pub fn list() -> Vec<Value> {
    store::read_json(&file()).and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn hash(key: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, key.trim().as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn save(people: &[Value]) -> Result<(), String> {
    store::write_json(&file(), &Value::Array(people.to_vec()))
}

/// The people as shown to an owner: never the keys' fingerprints.
pub fn shown() -> Value {
    Value::Array(list().iter().map(|p| json!({"name": p["name"], "role": p["role"], "added": p["added"]})).collect())
}

/// Adds a person (or gives an existing one a new key and role). The key is given back once;
/// only its fingerprint is kept.
pub fn add(name: &str, role: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 60 || name.chars().any(|c| c.is_control()) {
        return Err("give the person a name (up to 60 characters)".into());
    }
    if !ROLES.contains(&role) {
        return Err(format!("the role must be one of: {}", ROLES.join(", ")));
    }
    let mut people = list();
    people.retain(|p| !text(&p["name"]).eq_ignore_ascii_case(name));
    // The first person must be an owner, or nobody could add the next one from outside.
    if people.iter().all(|p| p["role"] != "owner") && role != "owner" {
        return Err("the first person to add must be an owner (for example yourself), so that someone can manage the others".into());
    }
    let key = format!("jf_{}{}", crate::outside::key(), &crate::outside::key()[..8]);
    people.push(json!({"name": name, "role": role, "key_sha256": hash(&key), "added": crate::clock::iso(crate::clock::now_ms())}));
    save(&people)?;
    Ok(json!({"name": name, "role": role, "key": key}))
}

pub fn remove(name: &str) -> Result<(), String> {
    let mut people = list();
    let before = people.len();
    people.retain(|p| !text(&p["name"]).eq_ignore_ascii_case(name.trim()));
    if people.len() == before {
        return Err("there is nobody by that name".into());
    }
    if !people.is_empty() && people.iter().all(|p| p["role"] != "owner") {
        return Err("that is the last owner. Remove the others first, or make someone else an owner.".into());
    }
    save(&people)
}

/// Who a call is from: (name, role). `this_computer` is true for a call made on this computer
/// to its own address, which is the owner's as it always was. With nobody added, every call
/// the engine already lets in is the owner's too.
pub fn who(req: &Req, this_computer: bool) -> Result<(String, String), (u16, String)> {
    let people = list();
    if people.is_empty() || this_computer {
        return Ok(("this computer".into(), "owner".into()));
    }
    let given = req.headers.get("x-joy-key").cloned().or_else(|| req.headers.get("authorization").and_then(|a| a.strip_prefix("Bearer ").map(String::from))).unwrap_or_default();
    if given.trim().is_empty() {
        return Err((401, "This Joy Flow is shared: sign in with your key.".into()));
    }
    let h = hash(&given);
    match people.iter().find(|p| crate::outside::same(&text(&p["key_sha256"]), &h)) {
        Some(p) => Ok((text(&p["name"]), text(&p["role"]))),
        None => Err((401, "That key is not known here. Ask the owner for a new one.".into())),
    }
}

/// Whether a role may make this call. Returns why not, in words for the person.
pub fn may(role: &str, req: &Req) -> Result<(), String> {
    if role == "owner" {
        return Ok(());
    }
    let parts: Vec<&str> = req.path.trim_start_matches("/api/").split('/').filter(|p| !p.is_empty()).collect();
    let get = req.method == "GET";
    let first = parts.first().copied().unwrap_or("");
    // The owner's alone: who is let in, saved sign-ins, what other computers may do, and values
    // every workflow reads.
    let owners = matches!(first, "people" | "audit" | "share") || (!get && matches!(first, "credentials" | "oauth" | "trust" | "plugins" | "variables" | "ai-prices" | "apps" | "shelves" | "mcp"));
    if owners {
        return Err("Only an owner can do that.".into());
    }
    if role == "editor" {
        return Ok(());
    }
    // Variables can hold tokens, and a waiting question carries the link that answers it.
    if get && first == "variables" || (get && first == "approvals" && role == "viewer") {
        return Err(format!("Your role ({role}) cannot see that."));
    }
    if get {
        return Ok(());
    }
    if role == "runner" {
        // Running what is saved, stopping, answering. A call that carries a workflow of its own
        // in its body would run steps nobody saved, so that is an editor's.
        let carries = serde_json::from_slice::<Value>(&req.body).map(|b| b.get("workflow").is_some()).unwrap_or(false);
        let ok = match parts.as_slice() {
            ["workflows", _, "run"] | ["workflows", _, "tests"] => !carries,
            ["runs", _, "stop"] | ["runs", _, "again"] | ["runs", _, "explain"] | ["approvals", _] => true,
            _ => false,
        };
        return if ok { Ok(()) } else { Err("Your role (runner) can run saved workflows, stop runs and answer approvals, but not change things.".into()) };
    }
    Err("Your role (viewer) can look, but not run or change anything.".into())
}

/// Every call that changes something is written down: who, what, when, how it went.
pub fn note(who: &(String, String), req: &Req, status: u16) {
    if req.method == "GET" {
        return;
    }
    let file = store::home().join("audit.jsonl");
    // One older file is kept when this one passes four megabytes.
    if std::fs::metadata(&file).map(|m| m.len() > 4 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&file, store::home().join("audit.1.jsonl"));
    }
    let line = json!({"at": crate::clock::iso(crate::clock::now_ms()), "who": who.0, "role": who.1, "did": format!("{} {}", req.method, req.path), "status": status});
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{line}");
    }
}

/// The newest lines of that record, newest first.
pub fn audit(limit: usize) -> Value {
    let words = std::fs::read_to_string(store::home().join("audit.jsonl")).unwrap_or_default();
    Value::Array(words.lines().rev().take(limit).filter_map(|l| serde_json::from_str(l).ok()).collect())
}
