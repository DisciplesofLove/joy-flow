//! The clock-work: starts active workflows by schedule, when files change, and at start-up.
use crate::clock;
use crate::engine::{self, Start};
use crate::nodes;
use crate::store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Set when a workflow was saved, so the list is read again at once.
pub static CHANGED: AtomicBool = AtomicBool::new(true);

fn fire(w: &Value, node: &Value, mode: &str, data: Vec<Value>) -> Option<String> {
    let id = w["id"].as_str().unwrap_or("");
    if w["settings"]["one_at_a_time"] == true && engine::is_going(id) {
        return None;
    }
    if engine::admit(w).is_err() {
        return None;
    }
    Some(engine::spawn(Start { workflow: w.clone(), trigger: node["id"].as_str().map(String::from), mode: mode.into(), data, respond: None, depth: 0 , resume: None }))
}

/// One run for one item; when the workflow runs one at a time, the item waits for the
/// run before it instead of being dropped (it is already marked as seen).
fn fire_waiting(w: &Value, node: &Value, mode: &str, item: Value) {
    let id = w["id"].as_str().unwrap_or("");
    while w["settings"]["one_at_a_time"] == true && engine::is_going(id) {
        std::thread::sleep(Duration::from_millis(500));
    }
    fire(w, node, mode, vec![item]);
}

fn p<'a>(node: &'a Value, name: &str, default: &'a str) -> String {
    match &node["params"][name] {
        Value::Null => default.to_string(),
        v => crate::expr::text(v),
    }
}

/// Whether a schedule step is due. `last` is when it last fired (ms); it is set when it
/// fires, and on first sight (a new schedule waits one full interval).
pub fn due(node: &Value, now_ms: i64, last: &mut Option<i64>) -> Result<bool, String> {
    let mode = p(node, "mode", "every");
    if mode == "every" {
        let n = p(node, "every", "15").parse::<f64>().map_err(|_| "the schedule's number isn't a number")?;
        let unit = match p(node, "unit", "minutes").as_str() {
            "seconds" => 1000.0,
            "hours" => 3_600_000.0,
            "days" => 86_400_000.0,
            _ => 60_000.0,
        };
        let every = ((n * unit) as i64).max(1000);
        return Ok(match *last {
            None => {
                *last = Some(now_ms);
                false
            }
            Some(l) if now_ms - l >= every || now_ms < l => {
                *last = Some(now_ms);
                true
            }
            _ => false,
        });
    }
    let secs = now_ms.div_euclid(1000);
    let local = clock::local_parts(secs);
    let line = cron_line(node)?;
    let minute = secs.div_euclid(60) * 60_000;
    if clock::cron_matches(&line, &local)? && *last != Some(minute) {
        *last = Some(minute);
        return Ok(true);
    }
    Ok(false)
}

/// A daily, weekly or cron schedule as one cron line.
fn cron_line(node: &Value) -> Result<String, String> {
    Ok(match p(node, "mode", "every").as_str() {
        "cron" => p(node, "cron", "0 9 * * *"),
        m => {
            let time = p(node, "time", "09:00");
            let (h, min) = time.trim().split_once(':').and_then(|(h, m)| Some((h.trim().parse::<u32>().ok()?, m.trim().parse::<u32>().ok()?))).ok_or("the time of day must look like 09:30")?;
            format!("{min} {h} * * {}", if m == "weekly" { p(node, "days", "mon").replace(' ', "") } else { "*".into() })
        }
    })
}

/// The latest time a clock schedule was due in (from_ms, to_ms), looking back a week at most.
pub fn missed(node: &Value, from_ms: i64, to_ms: i64) -> Option<i64> {
    if p(node, "mode", "every") == "every" {
        return None;
    }
    let line = cron_line(node).ok()?;
    let mut minute = to_ms.div_euclid(60_000) - 1;
    let first = (from_ms.max(to_ms - 7 * 86_400_000)).div_euclid(60_000) + 1;
    while minute >= first {
        if clock::cron_matches(&line, &clock::local_parts(minute * 60)).ok()? {
            return Some(minute * 60_000);
        }
        minute -= 1;
    }
    None
}

/// Carries on the runs that were set aside and are now due (a wait that is over, an
/// approval that was answered).
pub fn tend_parked(now: i64) -> usize {
    let mut n = 0;
    for (file, parked) in engine::parked() {
        let items = parked["inputs"]["main"].as_array().cloned().unwrap_or_default();
        let ports = match parked["park"]["kind"].as_str().unwrap_or("") {
            "wait" if parked["park"]["until"].as_i64().unwrap_or(0) <= now => Some(vec![("main".to_string(), items)]),
            "call" if parked["park"]["until"].as_i64().map(|u| u <= now).unwrap_or(false) => Some(vec![("main".to_string(), items.iter().map(|it| { let mut it = nodes::as_object(it); it["call"] = serde_json::json!({"called": false}); it }).collect())]),
            "approval" => nodes::approval_answer(parked["park"]["id"].as_str().unwrap_or(""), &items),
            _ => None,
        };
        if let Some(ports) = ports {
            engine::carry_on(&file, &parked, ports);
            n += 1;
        }
    }
    n
}

/// The new messages for an email trigger (none on the first look, which only notes where the folder stands).
pub fn new_mail(node: &Value, key: &str) -> Result<Vec<Value>, String> {
    static BUSY: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    {
        let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if busy.iter().any(|k| k == key) {
            return Ok(vec![]);
        }
        busy.push(key.to_string());
    }
    let result = (|| {
        let name = p(node, "credential", "");
        if name.is_empty() {
            return Err("pick an email connection (kind: Email account)".to_string());
        }
        let acct = crate::creds::auth(&name)?.data;
        let most = p(node, "most", "20").parse::<f64>().unwrap_or(20.0).max(1.0) as usize;
        let about = p(node, "containing", "").to_lowercase();
        let mut items = crate::mail::new_mail(&acct, &p(node, "folder", "INBOX"), key, most)?;
        items.retain(|m| about.is_empty() || crate::expr::text(&m["from"]).to_lowercase().contains(&about) || crate::expr::text(&m["subject"]).to_lowercase().contains(&about));
        Ok(items)
    })();
    BUSY.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k != key);
    result
}

/// The entries of a feed that weren't there at the last look (none on the first look,
/// which only notes what is there). What was seen is kept in feeds.json.
pub fn new_entries(node: &Value, trigger: &str) -> Result<Vec<Value>, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let url = p(node, "url", "");
    // A changed address starts over with a fresh first look, as a changed folder does.
    let key = &format!("{trigger}\n{url}");
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("'{url}' is not a feed address"));
    }
    let xml = match nodes::agent(&url, Duration::from_secs(60))?.get(&url).set("User-Agent", "Joy-Flow").call() {
        Ok(r) => r.into_string().map_err(|e| format!("{url}: the answer broke off: {e}"))?,
        Err(ureq::Error::Status(code, _)) => return Err(format!("{url} answered {code}")),
        Err(e) => return Err(format!("can't reach {url}: {e}")),
    };
    let entries = crate::apps::feed(&xml);
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = store::home().join("feeds.json");
    let mut all = store::read_json(&file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    // History kept under the trigger alone (from before it was tied to the address, or
    // brought in by a JoyCreate import) carries over once to the current address.
    if !all[key].is_array() && all[trigger].is_array() {
        all[key] = all[trigger].take();
        if let Some(o) = all.as_object_mut() {
            o.remove(trigger);
        }
    }
    let first = !all[key].is_array();
    let mut seen: Vec<String> = all[key].as_array().map(|a| a.iter().map(crate::expr::text).collect()).unwrap_or_default();
    let fresh: Vec<Value> = entries.into_iter().filter(|e| !seen.contains(&crate::expr::text(&e["id"]))).collect();
    seen.extend(fresh.iter().map(|e| crate::expr::text(&e["id"])));
    let skip = seen.len().saturating_sub(2_000);
    all[key] = json!(seen[skip..]);
    store::write_json(&file, &all)?;
    Ok(if first { vec![] } else { fresh })
}

/// Whether a folder trigger may look in `folder`: the same rule perms::file applies to steps.
fn may_read(w: &Value, folder: &str) -> Result<(), String> {
    let a = &w["settings"]["allow"];
    if a["on"] != true {
        return Ok(());
    }
    let tidy = |p: &str| {
        let mut out = std::path::PathBuf::new();
        for c in nodes::path(p).components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                o => out.push(o),
            }
        }
        out
    };
    let p = tidy(folder);
    let list: Vec<String> = match &a["folders"] {
        Value::Array(v) => v.iter().map(crate::expr::text).collect(),
        Value::String(s) => s.lines().map(String::from).collect(),
        _ => vec![],
    };
    let ok = !p.starts_with(tidy(&store::home().to_string_lossy())) && list.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).any(|f| p.starts_with(tidy(f.strip_suffix(" (read only)").unwrap_or(f))));
    if ok {
        Ok(())
    } else {
        Err(format!("this workflow is not allowed to read {} (see Settings, What this workflow may touch)", p.display()))
    }
}

type Snapshot = HashMap<String, (i64, u64)>;

fn look(folder: &str, pattern: &str) -> Snapshot {
    let mut s = Snapshot::new();
    for e in std::fs::read_dir(nodes::path(folder)).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !pattern.is_empty() && !name.contains(pattern) {
            continue;
        }
        if let Ok(m) = e.metadata() {
            if m.is_file() {
                let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
                s.insert(e.path().to_string_lossy().to_string(), (t, m.len()));
            }
        }
    }
    s
}

/// What changed between two looks at a folder, as items.
pub fn changes(old: &Snapshot, new: &Snapshot, events: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let item = |event: &str, path: &str, size: u64| json!({"event": event, "path": path, "name": std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string()), "size": size});
    for (path, (t, size)) in new {
        match old.get(path) {
            None if events.contains("added") => out.push(item("added", path, *size)),
            Some((ot, os)) if (ot != t || os != size) && events.contains("changed") => out.push(item("changed", path, *size)),
            _ => {}
        }
    }
    if events.contains("removed") {
        out.extend(old.keys().filter(|k| !new.contains_key(*k)).map(|k| item("removed", k, 0)));
    }
    out.sort_by_key(|i| i["path"].as_str().unwrap_or("").to_string());
    out
}

/// Whether `JOYFLOW_CATCH_UP` asks for every schedule to catch up.
pub fn catch_up_from(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true" | "yes" | "on"))
}

/// Once a day, from eight in the morning by this computer's clock: what failed in the
/// last day, as one notification (title, body). Nothing when all went well, or with
/// `JOYFLOW_DAILY_NOTE=off`. `state["noted_day"]` remembers the day it was last looked at.
pub fn daily_note(state: &mut Value, now: i64) -> Option<(String, String)> {
    let day = clock::format(now, "%Y-%m-%d");
    if state["noted_day"] == day.as_str() || clock::format(now, "%H").parse::<u32>().unwrap_or(0) < 8 {
        return None;
    }
    state["noted_day"] = json!(day);
    if std::env::var("JOYFLOW_DAILY_NOTE").map(|v| v.trim().eq_ignore_ascii_case("off")).unwrap_or(false) {
        return None;
    }
    let stats = store::run_stats(now - 86_400_000);
    let failed = stats["total"]["failed"].as_u64().unwrap_or(0);
    if failed == 0 {
        return None;
    }
    let which: Vec<String> = stats["workflows"].as_array().into_iter().flatten().filter(|w| w["failed"].as_u64().unwrap_or(0) > 0).take(5).map(|w| format!("{} ({} of {})", crate::expr::text(&w["workflow_name"]), w["failed"], w["runs"])).collect();
    Some((format!("Joy Flow: {failed} run{} failed in the last day", if failed == 1 { "" } else { "s" }), format!("{}. Open \"All runs\" in the editor to see why.", which.join(", "))))
}

pub fn run_forever() -> ! {
    let mut state = store::state();
    if !state["fired"].is_object() {
        state["fired"] = json!({});
    }
    let mut workflows: Vec<Value> = Vec::new();
    let mut loaded = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
    let mut folders: HashMap<String, (Instant, Snapshot)> = HashMap::new();
    let mut watched: HashMap<String, (Instant, Value)> = HashMap::new();
    let mut watched_params: HashMap<String, Value> = HashMap::new();
    let mut mail: HashMap<String, Instant> = HashMap::new();
    let mut first = true;
    let mut complained: HashMap<String, String> = HashMap::new();
    // JOYFLOW_CATCH_UP=1: every schedule that was due while this was off runs
    // once at start, as if each had "run once when it is back" ticked. For a
    // host that is switched off between jobs and started for them (a cloud
    // workspace that sleeps), where being a little late must not mean never.
    let catch_up_all = catch_up_from(std::env::var("JOYFLOW_CATCH_UP").ok().as_deref());
    let seen = state["seen"].as_i64();
    let mut seen_saved = Instant::now();
    loop {
        tend_parked(clock::now_ms());
        if CHANGED.swap(false, Ordering::Relaxed) || loaded.elapsed() > Duration::from_secs(15) {
            workflows = crate::limits::live_workflows();
            loaded = Instant::now();
        }
        let now = clock::now_ms();
        let mut dirty = false;
        for w in &workflows {
            for node in w["nodes"].as_array().into_iter().flatten().filter(|n| n["disabled"] != true) {
                let key = format!("{}/{}", w["id"].as_str().unwrap_or(""), node["id"].as_str().unwrap_or(""));
                match node["type"].as_str().unwrap_or("") {
                    "trigger.start" if first => {
                        fire(w, node, "start", vec![json!({"started": clock::iso(now)})]);
                    }
                    "trigger.schedule" => {
                        let mut last = state["fired"][&key].as_i64();
                        let before = last;
                        if first && (node["params"]["catch_up"] == true || catch_up_all) {
                            // The computer was off when this was due: once, now.
                            if let Some(was) = seen.and_then(|s| missed(node, s, now)).filter(|was| last.map(|l| l < *was).unwrap_or(true)) {
                                fire(w, node, "schedule", vec![json!({"time": clock::iso(now), "local": clock::format(now, "%Y-%m-%d %H:%M:%S"), "missed": true, "was_due": clock::iso(was)})]);
                                last = Some(was);
                            }
                        }
                        match due(node, now, &mut last) {
                            Ok(true) => {
                                fire(w, node, "schedule", vec![json!({"time": clock::iso(now), "local": clock::format(now, "%Y-%m-%d %H:%M:%S")})]);
                            }
                            Ok(false) => {}
                            Err(e) => {
                                if complained.insert(key.clone(), e.clone()).as_ref() != Some(&e) {
                                    eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]);
                                }
                            }
                        }
                        if last != before {
                            state["fired"][&key] = json!(last);
                            dirty = true;
                        }
                    }
                    "trigger.files" => {
                        let every = p(node, "every", "10").parse::<f64>().unwrap_or(10.0).max(1.0);
                        let (folder, pattern, events) = (p(node, "folder", ""), p(node, "pattern", ""), p(node, "events", "added or changed"));
                        if let Err(e) = may_read(w, &folder) {
                            if complained.insert(key.clone(), e.clone()).as_ref() != Some(&e) {
                                eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]);
                            }
                            continue;
                        }
                        // A changed folder or pattern starts over with a fresh first look.
                        let key = format!("{key}\n{folder}\n{pattern}");
                        match folders.get_mut(&key) {
                            None => {
                                folders.insert(key, (Instant::now(), look(&folder, &pattern)));
                            }
                            Some((when, old)) if when.elapsed().as_secs_f64() >= every => {
                                let new = look(&folder, &pattern);
                                let items = changes(old, &new, &events);
                                // A run that couldn't start (one at a time) leaves the changes to be seen at the next look.
                                let new = if items.is_empty() || fire(w, node, "files", items.clone()).is_some() { new } else { old.clone() };
                                *when = Instant::now();
                                *old = new;
                                if !items.is_empty() {
                                    // Fired above, before the snapshot moves on.
                                }
                            }
                            _ => {}
                        }
                    }
                    "trigger.watch" => {
                        if p(node, "what", "").starts_with("a command") {
                            let line = p(node, "command", "");
                            if let Err(e) = crate::perms::program_wf(w, line.split_whitespace().next().unwrap_or("")) {
                                if complained.insert(key.clone(), e.clone()).as_ref() != Some(&e) {
                                    eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]);
                                }
                                continue;
                            }
                        }
                        if p(node, "what", "").starts_with("a file") && w["settings"]["allow"]["on"] == true {
                            // The allow-list's folders hold for the file a watch reads, as for a file step.
                            let target = nodes::path(&p(node, "path", ""));
                            let folders: Vec<String> = match &w["settings"]["allow"]["folders"] {
                                Value::Array(v) => v.iter().map(crate::expr::text).collect(),
                                Value::String(s) => s.lines().map(String::from).collect(),
                                _ => vec![],
                            };
                            let inside = !target.components().any(|c| c == std::path::Component::ParentDir) && !target.starts_with(store::home()) && folders.iter().map(|f| f.trim().trim_end_matches(" (read only)").trim()).any(|f| !f.is_empty() && target.starts_with(nodes::path(f)));
                            if !inside {
                                let e = format!("this workflow is not allowed to read {} (see Settings, What this workflow may touch)", target.display());
                                if complained.insert(key.clone(), e.clone()).as_ref() != Some(&e) {
                                    eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]);
                                }
                                continue;
                            }
                        }
                        let every = p(node, "every", "5").parse::<f64>().unwrap_or(5.0).max(1.0);
                        if watched_params.get(&key) != Some(&node["params"]) {
                            // New settings: take a fresh first look rather than compare against the old target.
                            watched.remove(&key);
                            watched_params.insert(key.clone(), node["params"].clone());
                        }
                        match watched.get_mut(&key) {
                            None => {
                                watched.insert(key, (Instant::now(), crate::watch::look(node)));
                            }
                            Some((when, old)) if when.elapsed().as_secs_f64() >= every => {
                                let new = crate::watch::look(node);
                                let items = crate::watch::happened(node, old, &new);
                                *when = Instant::now();
                                *old = new;
                                if !items.is_empty() {
                                    fire(w, node, "watch", items);
                                }
                            }
                            _ => {}
                        }
                    }
                    "trigger.rss" => {
                        let every = (p(node, "every", "15").parse::<f64>().unwrap_or(15.0) * 60.0).max(30.0);
                        if mail.get(&key).map(|t| t.elapsed().as_secs_f64() >= every).unwrap_or(true) {
                            mail.insert(key.clone(), Instant::now());
                            let (w, node) = (w.clone(), node.clone());
                            std::thread::spawn(move || match crate::perms::net_wf(&w, &p(&node, "url", "")).and_then(|_| new_entries(&node, &key)) {
                                // One run per entry, oldest first.
                                Ok(items) => {
                                    for item in items.into_iter().rev() {
                                        fire_waiting(&w, &node, "rss", item);
                                    }
                                }
                                Err(e) => eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]),
                            });
                        }
                    }
                    "trigger.app" => {
                        let every = (p(node, "every", "5").parse::<f64>().unwrap_or(5.0) * 60.0).max(20.0);
                        if mail.get(&key).map(|t| t.elapsed().as_secs_f64() >= every).unwrap_or(true) {
                            mail.insert(key.clone(), Instant::now());
                            let (w, node) = (w.clone(), node.clone());
                            std::thread::spawn(move || match crate::apps::new_in_app(&w, &node, &key) {
                                // One run per entry, oldest first (lists come newest first).
                                Ok(items) => {
                                    for item in items.into_iter().rev() {
                                        fire_waiting(&w, &node, "app", item);
                                    }
                                }
                                Err(e) => eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]),
                            });
                        }
                    }
                    "trigger.email" => {
                        let every = (p(node, "every", "5").parse::<f64>().unwrap_or(5.0) * 60.0).max(10.0);
                        if mail.get(&key).map(|t| t.elapsed().as_secs_f64() >= every).unwrap_or(true) {
                            mail.insert(key.clone(), Instant::now());
                            // The mail server may be slow; the clock-work must not wait for it.
                            let (w, node) = (w.clone(), node.clone());
                            std::thread::spawn(move || match new_mail(&node, &key) {
                                Ok(items) if !items.is_empty() => {
                                    // One at a time: wait for the run that is going, rather than losing the mail already taken.
                                    while fire(&w, &node, "email", items.clone()).is_none() {
                                        std::thread::sleep(Duration::from_secs(1));
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => eprintln!("joyflow: {} / {}: {e}", w["name"], node["name"]),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        first = false;
        if seen_saved.elapsed() > Duration::from_secs(30) {
            // When the clock-work was last awake, so missed schedules can be told after a restart.
            state["seen"] = json!(now);
            seen_saved = Instant::now();
            dirty = true;
            if let Some((title, body)) = daily_note(&mut state, now) {
                crate::nodes::notify(&title, &body);
            }
        }
        if dirty {
            store::save_state(&state);
        }
        // Wake at the top of the next second, so minute schedules fire on the minute.
        std::thread::sleep(Duration::from_millis((1000 - clock::now_ms().rem_euclid(1000)) as u64 + 5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_waits_one_interval_then_fires() {
        let n = json!({"params": {"mode": "every", "every": 2, "unit": "minutes"}});
        let mut last = None;
        assert!(!due(&n, 1_000_000, &mut last).unwrap());
        assert!(!due(&n, 1_000_000 + 119_000, &mut last).unwrap());
        assert!(due(&n, 1_000_000 + 120_000, &mut last).unwrap());
        assert!(!due(&n, 1_000_000 + 121_000, &mut last).unwrap());
    }
    #[test]
    fn daily_fires_once_in_its_minute() {
        std::env::set_var("JOYFLOW_UTC_OFFSET", "-300");
        // 2026-12-01 14:30:00 UTC is 09:30 at UTC-5.
        let t = clock::parse_iso("2026-12-01T14:30:00Z").unwrap();
        let n = json!({"params": {"mode": "daily", "time": "09:30"}});
        let mut last = None;
        assert!(!due(&n, t - 1000, &mut last).unwrap());
        assert!(due(&n, t, &mut last).unwrap());
        assert!(!due(&n, t + 30_000, &mut last).unwrap());
        assert!(!due(&n, t + 60_000, &mut last).unwrap());
        let weekly = json!({"params": {"mode": "weekly", "time": "09:30", "days": "sat, sun"}});
        assert!(!due(&weekly, t, &mut None).unwrap());
        let weekly = json!({"params": {"mode": "weekly", "time": "09:30", "days": "mon,tue"}});
        assert!(due(&weekly, t, &mut None).unwrap());
        assert!(due(&json!({"params": {"mode": "daily", "time": "soon"}}), t, &mut None).is_err());
        std::env::remove_var("JOYFLOW_UTC_OFFSET");
    }
    #[test]
    fn folder_changes() {
        let old = Snapshot::from([("/d/a".into(), (1, 5)), ("/d/b".into(), (1, 5))]);
        let new = Snapshot::from([("/d/a".into(), (2, 6)), ("/d/c".into(), (1, 1))]);
        let all = changes(&old, &new, "added or changed");
        assert_eq!(all.iter().map(|i| (i["event"].as_str().unwrap(), i["name"].as_str().unwrap())).collect::<Vec<_>>(), [("changed", "a"), ("added", "c")]);
        assert_eq!(changes(&old, &new, "added").len(), 1);
        assert_eq!(changes(&old, &new, "removed")[0]["name"], "b");
    }
}
