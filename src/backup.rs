//! Everything Joy Flow keeps, in one file, and back again; and a health check that says in
//! plain words what works and what does not.

use crate::store;
use serde_json::{json, Map, Value};
use std::path::{Component, Path};

/// Folders left out: work in progress and caches that are made again by themselves.
const SKIP: [&str; 3] = ["going", "browser", "doc-index"];
/// The files that hold secrets or keys. A backup has them (it would not be a backup
/// without), so the file is for you alone.
const SECRET: [&str; 6] = ["credentials.json", "secret.key", "signing.key", "paid.key", "links.key", "share.json"];

fn walk(dir: &Path, at: &str, with_runs: bool, out: &mut Vec<(String, std::path::PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        let rel = if at.is_empty() { name.clone() } else { format!("{at}/{name}") };
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            if at.is_empty() && (SKIP.contains(&name.as_str()) || (name == "runs" && !with_runs)) {
                continue;
            }
            walk(&e.path(), &rel, with_runs, out);
        } else if kind.is_file() {
            out.push((rel, e.path()));
        }
    }
}

/// Writes the whole data folder into one file. Gives back what went in.
pub fn make(home: &Path, file: &Path, with_runs: bool) -> Result<Value, String> {
    if !home.is_dir() {
        return Err(format!("there is no Joy Flow data at {}", home.display()));
    }
    let mut list = Vec::new();
    walk(home, "", with_runs, &mut list);
    let mut files = Map::new();
    let (mut bytes, mut secrets) = (0u64, 0);
    let own = file.canonicalize().ok();
    for (rel, path) in list {
        if own.is_some() && path.canonicalize().ok() == own {
            continue;
        }
        let data = std::fs::read(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
        bytes += data.len() as u64;
        if SECRET.contains(&rel.as_str()) {
            secrets += 1;
        }
        files.insert(rel, match String::from_utf8(data) {
            Ok(t) => json!({ "t": t }),
            Err(e) => json!({ "b": crate::expr::b64(e.as_bytes()) }),
        });
    }
    let n = files.len();
    let all = json!({"joyflow_backup": 1, "made": crate::clock::iso(crate::clock::now_ms()), "version": env!("CARGO_PKG_VERSION"), "with_runs": with_runs, "files": files});
    store::write_whole(file, all.to_string().as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(json!({"file": file.to_string_lossy(), "files": n, "bytes": bytes, "holds_secrets": secrets > 0, "with_runs": with_runs}))
}

/// Puts a backup's files into a data folder. A file that is already there is never replaced:
/// it is passed over and counted, so restoring twice, or into a folder in use, loses nothing.
pub fn restore(file: &Path, home: &Path) -> Result<Value, String> {
    let all: Value = serde_json::from_slice(&std::fs::read(file).map_err(|e| format!("can't read {}: {e}", file.display()))?).map_err(|_| "that file is not a Joy Flow backup".to_string())?;
    if all["joyflow_backup"] != 1 || !all["files"].is_object() {
        return Err("that file is not a Joy Flow backup".into());
    }
    let (mut put, mut kept, mut refused) = (0, Vec::new(), Vec::new());
    for (rel, v) in all["files"].as_object().into_iter().flatten() {
        // Only plain paths inside the data folder: no "..", no drive, no leading slash.
        let p = Path::new(rel);
        let plain = !rel.is_empty() && !rel.contains('\\') && !rel.contains(':') && p.components().all(|c| matches!(c, Component::Normal(_)));
        let data = match (v["t"].as_str(), v["b"].as_str()) {
            (Some(t), _) => Some(t.as_bytes().to_vec()),
            (_, Some(b)) => crate::expr::unb64(b),
            _ => None,
        };
        let (true, Some(data)) = (plain, data) else {
            refused.push(rel.clone());
            continue;
        };
        let to = home.join(p);
        if to.exists() {
            kept.push(rel.clone());
            continue;
        }
        store::write_whole(&to, &data)?;
        #[cfg(unix)]
        if SECRET.contains(&rel.as_str()) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600));
        }
        put += 1;
    }
    Ok(json!({"restored": put, "already_there": kept, "refused": refused, "made": all["made"], "from_version": all["version"], "into": home.to_string_lossy()}))
}

/// The health check: each line says what was looked at, whether it is fine, and what to do.
/// `port` is where the engine should be listening.
pub fn doctor(port: u16) -> Value {
    crate::outside::set_port(port);
    let home = store::home();
    let mut out = Vec::new();
    let mut add = |what: &str, ok: Option<bool>, note: String| out.push(json!({"check": what, "ok": ok, "note": note}));
    // The data folder can be written to.
    let probe = home.join(format!(".doctor-{}", store::random_u64()));
    let can = store::write_whole(&probe, b"ok").is_ok();
    let _ = std::fs::remove_file(&probe);
    add("Data folder", Some(can), if can { home.to_string_lossy().to_string() } else { format!("Joy Flow can't write to {}. Check the folder's permissions and free space.", home.display()) });
    // Every workflow file can be read.
    let (mut good, mut on, mut broken) = (0, 0, Vec::new());
    for e in std::fs::read_dir(home.join("workflows")).into_iter().flatten().flatten() {
        if e.path().extension().map(|x| x == "json").unwrap_or(false) {
            match store::read_json(&e.path()) {
                Some(w) => {
                    good += 1;
                    on += (w["active"] == true) as u32;
                }
                None => broken.push(e.file_name().to_string_lossy().to_string()),
            }
        }
    }
    add("Workflows", Some(broken.is_empty()), if broken.is_empty() { format!("{good} saved, {on} switched on") } else { format!("{good} can be read; these files are damaged: {}", broken.join(", ")) });
    // The engine is running (schedules, webhooks and waits only work while it is).
    let engine = crate::http::call(port, "GET", "/api/status", None).ok().and_then(|(s, b)| if s == 200 { serde_json::from_str::<Value>(&b).ok() } else { None });
    match &engine {
        Some(s) if s["version"] == env!("CARGO_PKG_VERSION") => add("Engine", Some(true), format!("running on port {port}, version {}", env!("CARGO_PKG_VERSION"))),
        Some(s) => add("Engine", Some(false), format!("running on port {port}, but it is version {} and this program is {}. Restart Joy Flow so the new one runs.", crate::expr::text(&s["version"]), env!("CARGO_PKG_VERSION"))),
        None => add("Engine", Some(false), format!("not running on port {port}. Schedules, web addresses, chats and waiting runs only work while it runs: start it with `joyflow serve`.")),
    }
    // Runs set aside, questions waiting, runs that stopped in the middle.
    let count = |dir: &str| std::fs::read_dir(home.join(dir)).into_iter().flatten().flatten().filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).count();
    let waiting = std::fs::read_dir(home.join("approvals")).into_iter().flatten().flatten().filter_map(|e| store::read_json(&e.path())).filter(|a| a["status"] == "waiting").count();
    add("Waiting runs", None, format!("{} set aside (waits, approvals, calls), {} question{} waiting for an answer", count("parked"), waiting, if waiting == 1 { "" } else { "s" }));
    let stuck = count("going");
    if engine.is_none() && stuck > 0 {
        add("Runs cut short", Some(false), format!("{stuck} run{} stopped in the middle when Joy Flow last stopped. They carry on when it starts.", if stuck == 1 { "" } else { "s" }));
    }
    // What the last day looked like.
    let day = crate::clock::now_ms() - 86_400_000;
    let (mut runs, mut failed) = (0, 0);
    for w in std::fs::read_dir(home.join("runs")).into_iter().flatten().flatten() {
        for r in std::fs::read_dir(w.path()).into_iter().flatten().flatten() {
            let recent = r.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64 >= day).unwrap_or(false);
            if recent {
                runs += 1;
                failed += store::read_json(&r.path()).map(|v| v["status"] == "error").unwrap_or(false) as u32;
            }
        }
    }
    add("Last 24 hours", Some(failed == 0), format!("{runs} run{}, {failed} failed{}", if runs == 1 { "" } else { "s" }, if failed > 0 { " (see All runs, Failed)" } else { "" }));
    // The local AI answers.
    let ai = crate::nodes::engine_url();
    let models = format!("{ai}/v1/models");
    let reach = crate::nodes::agent(&models, std::time::Duration::from_secs(3)).ok().and_then(|a| a.get(&models).call().ok()).is_some();
    add("Local AI", if reach { Some(true) } else { None }, if reach { format!("Joy Engine answers at {ai}") } else { format!("nothing answers at {ai}. AI steps need Joy Engine (or JoyCreate) running, or an AI connection of their own.") });
    // Python for the Python step.
    match crate::code::find_python("") {
        Ok(p) => add("Python", Some(true), format!("found ({p}); the Python step can run")),
        Err(_) => add("Python", None, "not found. Only the Python step needs it.".into()),
    }
    // Links people outside can use.
    let base = crate::outside::base();
    let local = base.contains("://127.0.0.1") || base.contains("://localhost");
    add("Address for other people", None, if local { format!("{base} (this computer only). For approval links and webhooks from outside, put your public address in the variable public_address.") } else { base });
    let bad = out.iter().filter(|c| c["ok"] == false).count();
    json!({"ok": bad == 0, "problems": bad, "version": env!("CARGO_PKG_VERSION"), "checks": out})
}
