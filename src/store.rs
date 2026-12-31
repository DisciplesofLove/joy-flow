//! Everything Joy Flow keeps is plain files under one folder ($JOYFLOW_HOME, else
//! ~/.joy/flows): workflows/ID.json, runs/WORKFLOW/RUN.json, credentials.json (sealed),
//! secret.key, state.json, variables.json. Files are replaced whole (write, then rename).
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn home() -> PathBuf {
    if let Ok(h) = std::env::var("JOYFLOW_HOME") {
        return PathBuf::from(h);
    }
    PathBuf::from(user_home()).join(".joy").join("flows")
}

/// The person's own folder: $HOME, or on Windows %USERPROFILE%.
pub fn user_home() -> String {
    std::env::var("HOME").ok().filter(|h| !h.is_empty()).or_else(|| std::env::var("USERPROFILE").ok().filter(|h| !h.is_empty())).unwrap_or_else(|| "/home/terry".into())
}

/// Where JoyCreate keeps its data: ~/.local/share/joycreate-rust, or on Windows
/// %APPDATA%\joycreate-rust ($JOY_RUST_DATA_DIR says otherwise on both).
pub fn joycreate_data() -> PathBuf {
    // The Electron JoyCreate that started this Joy Flow names its own door folder.
    if let Some(d) = std::env::var_os("JOYFLOW_JOYCREATE_DATA").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("JOY_RUST_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("APPDATA").filter(|d| !d.is_empty()) {
            return PathBuf::from(d).join("joycreate-rust");
        }
    }
    PathBuf::from(user_home()).join(".local").join("share").join("joycreate-rust")
}

pub fn random_u64() -> u64 {
    let mut b = [0u8; 8];
    if fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b).ok();
    }
    u64::from_le_bytes(b)
}

static COUNT: AtomicU64 = AtomicU64::new(0);

/// A new id: sorts by time, safe as a file name.
pub fn new_id(prefix: &str) -> String {
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}{:011x}{:02x}{:06x}", crate::clock::now_ms(), n & 0xff, random_u64() & 0xff_ffff)
}

/// Only letters, digits, - and _ may be an id (it becomes a file name).
pub fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn write_whole(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("can't make {}: {e}", p.display()))?;
    }
    let tmp = path.with_extension(format!("tmp{}", COUNT.fetch_add(1, Ordering::Relaxed)));
    let done = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all().ok();
        fs::rename(&tmp, path)
    })();
    done.map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!("can't save {}: {e}", path.display())
    })
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub fn write_json(path: &Path, v: &Value) -> Result<(), String> {
    write_whole(path, serde_json::to_string_pretty(v).unwrap_or_default().as_bytes())
}

// ---- workflows ----

pub fn workflow_path(id: &str) -> PathBuf {
    home().join("workflows").join(format!("{id}.json"))
}

pub fn workflow(id: &str) -> Option<Value> {
    if !safe_id(id) {
        return None;
    }
    read_json(&workflow_path(id))
}

pub fn workflows() -> Vec<Value> {
    let mut all: Vec<Value> = fs::read_dir(home().join("workflows"))
        .map(|d| d.flatten().filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).filter_map(|e| read_json(&e.path())).collect())
        .unwrap_or_default();
    all.sort_by_key(|w| w["name"].as_str().unwrap_or("").to_lowercase());
    all
}

/// Checks and saves a workflow; gives it an id when it has none. Returns what was saved.
/// What Publish makes live: the steps, the connections and the settings as they are now.
pub fn snapshot(w: &Value) -> Value {
    json!({"nodes": w["nodes"], "edges": w["edges"], "settings": w["settings"], "published": crate::clock::iso(crate::clock::now_ms())})
}

/// The workflow as everything but the editor runs it: its live copy when it keeps one
/// (schedules, web calls, forms, events, other workflows, the API and MCP), else itself.
pub fn live_copy(mut w: Value) -> Value {
    if w["settings"]["keep_live"] == true && w["live"]["nodes"].is_array() {
        let live = w["live"].take();
        for k in ["nodes", "edges", "settings"] {
            w[k] = live[k].clone();
        }
        w["settings"]["keep_live"] = json!(true);
    }
    if let Some(o) = w.as_object_mut() {
        o.remove("live");
    }
    w
}

/// True when a workflow that keeps a live copy has changes that are not published yet.
pub fn unpublished(w: &Value) -> bool {
    w["settings"]["keep_live"] == true && w["live"]["nodes"].is_array() && ["nodes", "edges", "settings"].iter().any(|k| w[*k] != w["live"][*k])
}

/// Throws the draft's changes away: the steps go back to the live copy.
pub fn unpublish(id: &str) -> Result<Value, String> {
    let mut w = workflow(id).ok_or("there is no such workflow")?;
    if !unpublished(&w) {
        return Err("There is nothing to throw away: the draft and the live copy are the same.".into());
    }
    for k in ["nodes", "edges", "settings"] {
        w[k] = w["live"][k].clone();
    }
    save_workflow(w)
}

pub fn save_workflow(mut w: Value) -> Result<Value, String> {
    if !w.is_object() {
        return Err("a workflow must be an object".into());
    }
    if w["id"].as_str().map(|i| !safe_id(i)).unwrap_or(true) {
        w["id"] = json!(new_id("w"));
    }
    if w["name"].as_str().map(|n| n.trim().is_empty()).unwrap_or(true) {
        w["name"] = json!("My workflow");
    }
    for key in ["nodes", "edges"] {
        if !w[key].is_array() {
            w[key] = json!([]);
        }
    }
    if !w["active"].is_boolean() {
        w["active"] = json!(false);
    }
    let mut seen = std::collections::HashSet::new();
    for n in w["nodes"].as_array_mut().unwrap() {
        if !n.is_object() {
            return Err("each step of a workflow must be an object".into());
        }
        if n["id"].as_str().map(|i| i.is_empty()).unwrap_or(true) {
            n["id"] = json!(new_id("n"));
        }
        if !seen.insert(n["id"].as_str().unwrap().to_string()) {
            return Err(format!("two steps share the id {}", n["id"]));
        }
        let t = n["type"].as_str().unwrap_or("");
        if crate::nodes::kind(t).is_none() {
            return Err(format!("there is no step type '{t}'"));
        }
        if n["name"].as_str().map(|x| x.is_empty()).unwrap_or(true) {
            n["name"] = json!(crate::nodes::kind(t).unwrap().label);
        }
        if !n["params"].is_object() {
            n["params"] = json!({});
        }
    }
    for e in w["edges"].as_array().unwrap() {
        for end in ["from", "to"] {
            if !seen.contains(e[end].as_str().unwrap_or("")) {
                return Err(format!("a connection points at a step that isn't there ({})", e[end]));
            }
        }
    }
    // Checked and written under one lock, so two saves at once can't both take the last place.
    static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _saving = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let limits = crate::limits::Limits::from_env();
    if !limits.is_none() {
        limits.check(&workflows(), &w)?;
    }
    w["updated"] = json!(crate::clock::iso(crate::clock::now_ms()));
    // Draft and live: with "keep a live copy" the copy that runs changes only on Publish.
    if w["settings"]["keep_live"] == true {
        if !w["live"]["nodes"].is_array() {
            // Kept from the saved file when the caller left it out; else what is saved now goes live.
            w["live"] = w["id"].as_str().and_then(workflow).map(|old| old["live"].clone()).filter(|l| l["nodes"].is_array()).unwrap_or_else(|| snapshot(&w));
        }
    } else if let Some(o) = w.as_object_mut() {
        o.remove("live");
    }
    if w["created"].is_null() {
        w["created"] = w["updated"].clone();
    }
    // The copy being replaced goes into the workflow's history when its steps changed.
    let id = w["id"].as_str().unwrap().to_string();
    if let Some(old) = workflow(&id) {
        if ["nodes", "edges", "name", "settings"].iter().any(|k| old[*k] != w[*k]) {
            let dir = home().join("history").join(&id);
            write_json(&dir.join(format!("{:015}.json", crate::clock::now_ms())), &old).ok();
            let mut files: Vec<PathBuf> = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
            files.sort();
            let extra = files.len().saturating_sub(50);
            for f in files.into_iter().take(extra) {
                fs::remove_file(f).ok();
            }
        }
    }
    write_json(&workflow_path(&id), &w)?;
    crate::mirror::saved(&w);
    Ok(w)
}

/// Earlier versions of a workflow, newest first: (version id, saved-over time, name, steps).
pub fn history(id: &str) -> Vec<Value> {
    if !safe_id(id) {
        return vec![];
    }
    let mut files: Vec<PathBuf> = fs::read_dir(home().join("history").join(id)).into_iter().flatten().flatten().map(|e| e.path()).collect();
    files.sort();
    files.reverse();
    files.iter().filter_map(|f| {
        let v = read_json(f)?;
        let stem = f.file_stem()?.to_string_lossy().to_string();
        Some(json!({"version": stem, "replaced": crate::clock::iso(stem.parse().unwrap_or(0)), "saved": v["updated"], "name": v["name"], "steps": v["nodes"].as_array().map(|n| n.len())}))
    }).collect()
}

pub fn old_version(id: &str, version: &str) -> Option<Value> {
    if !safe_id(id) || !version.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    read_json(&home().join("history").join(id).join(format!("{version}.json")))
}

pub fn delete_workflow(id: &str) -> bool {
    safe_id(id) && {
        let name = workflow(id).map(|w| crate::expr::text(&w["name"])).unwrap_or_default();
        crate::mirror::removed(id, &name);
        fs::remove_dir_all(home().join("runs").join(id)).ok();
        fs::remove_dir_all(home().join("history").join(id)).ok();
        fs::remove_file(workflow_path(id)).is_ok()
    }
}

// ---- runs ----

pub fn run_path(workflow: &str, run: &str) -> PathBuf {
    home().join("runs").join(workflow).join(format!("{run}.json"))
}

pub fn save_run(run: &Value) -> Result<(), String> {
    let (w, r) = (run["workflow_id"].as_str().unwrap_or("none"), run["id"].as_str().unwrap_or("none"));
    write_whole(&run_path(w, r), run.to_string().as_bytes())
}

pub fn find_run(id: &str) -> Option<Value> {
    if !safe_id(id) {
        return None;
    }
    for d in fs::read_dir(home().join("runs")).ok()?.flatten() {
        let p = d.path().join(format!("{id}.json"));
        if p.exists() {
            return read_json(&p);
        }
    }
    None
}

pub fn delete_run(id: &str) -> bool {
    safe_id(id) && fs::read_dir(home().join("runs")).map(|d| d.flatten().any(|d| fs::remove_file(d.path().join(format!("{id}.json"))).is_ok())).unwrap_or(false)
}

/// The newest runs first, without their step data. `workflow` empty = all workflows.
pub fn runs(workflow: &str, limit: usize) -> Vec<Value> {
    let root = home().join("runs");
    let dirs: Vec<PathBuf> = if workflow.is_empty() {
        fs::read_dir(&root).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    } else if safe_id(workflow) {
        vec![root.join(workflow)]
    } else {
        vec![]
    };
    let mut files: Vec<PathBuf> = dirs.iter().flat_map(|d| fs::read_dir(d).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default()).filter(|p| p.extension().map(|x| x == "json").unwrap_or(false)).collect();
    // Run ids start with the time, so the file name sorts by age.
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files
        .into_iter()
        .take(limit)
        .filter_map(|p| read_json(&p))
        .map(|mut r| {
            let steps = r["steps"].as_array().map(|s| s.len()).unwrap_or(0);
            r["step_count"] = json!(steps);
            r.as_object_mut().map(|o| {
                o.remove("steps");
                o.remove("trigger_data");
            });
            r
        })
        .collect()
}

/// Keeps the newest `keep` runs of a workflow.
pub fn trim_runs(workflow: &str, keep: usize) {
    let Ok(d) = fs::read_dir(home().join("runs").join(workflow)) else { return };
    let mut files: Vec<PathBuf> = d.flatten().map(|e| e.path()).collect();
    files.sort();
    let extra = files.len().saturating_sub(keep);
    for f in files.into_iter().take(extra) {
        fs::remove_file(f).ok();
    }
}

/// At most this many of the newest runs are looked through by a search or a count.
const LOOK_THROUGH: usize = 5000;

fn run_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(home().join("runs"))
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .iter()
        .flat_map(|d| fs::read_dir(d).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>()).unwrap_or_default())
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files.truncate(LOOK_THROUGH);
    files
}

/// The run board's list: the newest runs of every workflow (or one) that have `status`
/// (empty = any; "failed" = error or interrupted) and hold `search` somewhere (any case):
/// in the workflow's name, the error, or the data a step worked on. Without step data.
pub fn search_runs(workflow: &str, status: &str, search: &str, limit: usize) -> Vec<Value> {
    let needle = search.trim().to_lowercase();
    let mut out = Vec::new();
    for f in run_files() {
        if out.len() >= limit {
            break;
        }
        let Ok(raw) = fs::read_to_string(&f) else { continue };
        if !needle.is_empty() && !raw.to_lowercase().contains(&needle) {
            continue;
        }
        let Ok(mut r) = serde_json::from_str::<Value>(&raw) else { continue };
        if !workflow.is_empty() && r["workflow_id"] != workflow {
            continue;
        }
        let st = r["status"].as_str().unwrap_or("");
        if !(status.is_empty() || st == status || status == "failed" && matches!(st, "error" | "interrupted")) {
            continue;
        }
        r["step_count"] = json!(r["steps"].as_array().map(|s| s.len()).unwrap_or(0));
        if let Some(o) = r.as_object_mut() {
            o.remove("steps");
            o.remove("trigger_data");
        }
        out.push(r);
    }
    out
}

/// How each workflow has done since `since_ms`: runs, how many failed, how long they take.
/// The workflows that fail most come first.
pub fn run_stats(since_ms: i64) -> Value {
    let since = crate::clock::iso(since_ms);
    let mut by: Vec<(String, Value)> = Vec::new();
    let mut slowest: std::collections::HashMap<String, Vec<u64>> = Default::default();
    for f in run_files() {
        let Some(r) = read_json(&f) else { continue };
        let started = r["started"].as_str().unwrap_or("");
        if started < since.as_str() || r["partial"] == true || r["mode"] == "test" {
            continue;
        }
        let wid = r["workflow_id"].as_str().unwrap_or("").to_string();
        let at = match by.iter().position(|(w, _)| *w == wid) {
            Some(i) => i,
            None => {
                by.push((wid.clone(), json!({"workflow_id": wid, "workflow_name": r["workflow_name"], "runs": 0, "ok": 0, "failed": 0, "going": 0, "last": started, "last_status": r["status"]})));
                by.len() - 1
            }
        };
        let s = &mut by[at].1;
        s["runs"] = json!(s["runs"].as_u64().unwrap_or(0) + 1);
        let key = match r["status"].as_str().unwrap_or("") {
            "success" => "ok",
            "error" | "interrupted" => "failed",
            "running" | "queued" | "waiting" => "going",
            _ => "",
        };
        if !key.is_empty() {
            s[key] = json!(s[key].as_u64().unwrap_or(0) + 1);
        }
        if key == "failed" && s["last_error"].is_null() {
            s["last_error"] = r["error"].clone();
            s["last_failed_run"] = r["id"].clone();
        }
        if key == "ok" || key == "failed" {
            slowest.entry(wid).or_default().push(r["ms"].as_u64().unwrap_or(0));
        }
        // What the run's AI steps used and how its answers were marked.
        if r["ai"].is_object() {
            let mut t = crate::usage::Tally::default();
            t.add_value(s.get("ai").unwrap_or(&Value::Null));
            t.add_value(&r["ai"]);
            s["ai"] = t.value();
        }
    }
    let mut total = json!({"runs": 0, "ok": 0, "failed": 0, "going": 0});
    for (wid, s) in by.iter_mut() {
        let done = s["ok"].as_u64().unwrap_or(0) + s["failed"].as_u64().unwrap_or(0);
        s["failed_percent"] = json!(if done == 0 { 0 } else { (s["failed"].as_u64().unwrap_or(0) * 100 + done / 2) / done });
        let mut ms = slowest.remove(wid).unwrap_or_default();
        ms.sort_unstable();
        s["avg_ms"] = json!(if ms.is_empty() { 0 } else { ms.iter().sum::<u64>() / ms.len() as u64 });
        s["slowest_ms"] = json!(ms.last().copied().unwrap_or(0));
        if s.get("ai").map(|a| a.is_object()).unwrap_or(false) {
            let mut t = crate::usage::Tally::default();
            t.add_value(total.get("ai").unwrap_or(&Value::Null));
            t.add_value(&s["ai"]);
            total["ai"] = t.value();
            // The marks themselves are not sent, only how many and their average.
            s["ai"]["scored"] = json!(s["ai"]["scores"].as_array().map(|a| a.len()).unwrap_or(0));
            s["ai"].as_object_mut().unwrap().remove("scores");
        }
        for k in ["runs", "ok", "failed", "going"] {
            total[k] = json!(total[k].as_u64().unwrap_or(0) + s[k].as_u64().unwrap_or(0));
        }
    }
    if let Some(a) = total.get_mut("ai").and_then(|a| a.as_object_mut()) {
        let n = a.remove("scores").and_then(|s| s.as_array().map(|x| x.len())).unwrap_or(0);
        a.insert("scored".into(), json!(n));
    }
    by.sort_by(|a, b| (b.1["failed"].as_u64(), b.1["runs"].as_u64()).cmp(&(a.1["failed"].as_u64(), a.1["runs"].as_u64())));
    json!({"since": since, "total": total, "workflows": by.into_iter().map(|(_, s)| s).collect::<Vec<_>>()})
}

/// Runs still marked "running" belong to an engine that stopped: say so.
pub fn close_stale_runs() -> usize {
    let mut n = 0;
    let Ok(d) = fs::read_dir(home().join("runs")) else { return 0 };
    for dir in d.flatten() {
        for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            if let Some(mut r) = read_json(&f.path()) {
                if r["status"] == "running" {
                    r["status"] = json!("interrupted");
                    r["error"] = json!("The engine stopped while this run was going.");
                    r["finished"] = json!(crate::clock::iso(crate::clock::now_ms()));
                    save_run(&r).ok();
                    n += 1;
                }
            }
        }
    }
    n
}

// ---- small key/value files ----

pub fn variables() -> Value {
    read_json(&home().join("variables.json")).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}

pub fn state() -> Value {
    read_json(&home().join("state.json")).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}

pub fn save_state(v: &Value) {
    write_json(&home().join("state.json"), v).ok();
}
