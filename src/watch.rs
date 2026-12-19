//! "When something happens on this computer": a USB drive, Wi-Fi, a notification, a
//! program, a file's contents, a command's answer, memory running low. Each is a look at
//! plain files the system already keeps (/media, /tmp/wifi-state, /tmp/topbar/events,
//! /proc), taken every few seconds and compared with the look before.
use serde_json::{json, Value};
use std::time::Duration;

pub const WHAT: [&str; 7] = ["a USB drive is plugged in or removed", "Wi-Fi connects or drops", "a notification appears", "a program starts or stops", "a file's contents change", "a command's answer changes", "memory runs low"];

/// The system's files, or stand-ins under JOYFLOW_ROOT (tests).
fn sys(path: &str) -> String {
    match std::env::var("JOYFLOW_ROOT") {
        Ok(root) if !root.is_empty() => format!("{}{path}", root.trim_end_matches('/')),
        _ => path.to_string(),
    }
}

fn p(node: &Value, name: &str) -> String {
    crate::expr::text(&node["params"][name])
}

fn wifi() -> Value {
    let mut v = json!({"state": "off", "network": ""});
    for l in std::fs::read_to_string(sys("/tmp/wifi-state")).unwrap_or_default().lines() {
        if let Some((k, val)) = l.split_once(' ') {
            v[k.trim()] = json!(val.trim());
        }
    }
    v
}

fn programs() -> Vec<String> {
    let mut names = Vec::new();
    for e in std::fs::read_dir(sys("/proc")).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(c) = std::fs::read_to_string(e.path().join("comm")) {
                names.push(c.trim().to_string());
            }
        }
    }
    names
}

fn free_mb() -> Option<u64> {
    let text = std::fs::read_to_string(sys("/proc/meminfo")).ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:")).or_else(|| text.lines().find(|l| l.starts_with("MemFree:")))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? / 1024)
}

/// How things stand now.
pub fn look(node: &Value) -> Value {
    let what = p(node, "what");
    if what.starts_with("a USB") {
        let mut names: Vec<String> = std::fs::read_dir(sys("/media")).into_iter().flatten().flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
        names.sort();
        json!(names)
    } else if what.starts_with("Wi-Fi") {
        wifi()
    } else if what.starts_with("a notification") {
        json!(std::fs::metadata(sys("/tmp/topbar/events")).map(|m| m.len()).unwrap_or(0))
    } else if what.starts_with("a program") {
        let name = p(node, "program");
        let name = name.trim().rsplit('/').next().unwrap_or("").to_string();
        // The system keeps the first 15 letters of a program's name.
        json!(!name.is_empty() && programs().iter().any(|c| *c == name || (c.len() == 15 && name.starts_with(c.as_str()))))
    } else if what.starts_with("a file") {
        match std::fs::File::open(crate::nodes::path(&p(node, "path"))).and_then(|f| { let mut b = Vec::new(); std::io::Read::read_to_end(&mut std::io::Read::take(f, 1 << 20), &mut b).map(|_| b) }) {
            Ok(b) => json!(String::from_utf8_lossy(&b)),
            Err(_) => Value::Null,
        }
    } else if what.starts_with("a command") {
        let line = p(node, "command");
        let mut words = line.split_whitespace().map(String::from);
        let Some(program) = words.next() else { return Value::Null };
        let stop = std::sync::atomic::AtomicBool::new(false);
        match crate::nodes::command(&program, &words.collect::<Vec<_>>(), "", "", Duration::from_secs(20), &stop) {
            Ok(r) => json!(r["stdout"].as_str().unwrap_or("").trim()),
            Err(_) => Value::Null,
        }
    } else {
        let limit = node["params"]["below_mb"].as_f64().or_else(|| p(node, "below_mb").parse().ok()).unwrap_or(500.0) as u64;
        match free_mb() {
            Some(mb) => json!({"low": mb < limit, "free_mb": mb}),
            None => Value::Null,
        }
    }
}

/// What happened between two looks, as items (empty = nothing to start a run for).
pub fn happened(node: &Value, old: &Value, new: &Value) -> Vec<Value> {
    let what = p(node, "what");
    let only = p(node, "only");
    let want = |event: &str| only.is_empty() || only == "either" || only.contains(event) || !["plugged in", "removed", "connected", "dropped", "started", "stopped"].contains(&event);
    let mut out = Vec::new();
    if what.starts_with("a USB") {
        let has = |v: &Value, n: &Value| v.as_array().map(|a| a.contains(n)).unwrap_or(false);
        for n in new.as_array().into_iter().flatten().filter(|n| !has(old, n)) {
            out.push(json!({"event": "plugged in", "name": n, "path": format!("/media/{}", n.as_str().unwrap_or(""))}));
        }
        for n in old.as_array().into_iter().flatten().filter(|n| !has(new, n)) {
            out.push(json!({"event": "removed", "name": n, "path": format!("/media/{}", n.as_str().unwrap_or(""))}));
        }
    } else if what.starts_with("Wi-Fi") {
        let on = |v: &Value| v["state"] == "connected";
        if on(old) != on(new) || (on(new) && old["network"] != new["network"]) {
            let mut item = new.clone();
            item["event"] = json!(if on(new) { "connected" } else { "dropped" });
            item["before"] = old["network"].clone();
            out.push(item);
        }
    } else if what.starts_with("a notification") {
        let (from, to) = (old.as_u64().unwrap_or(0), new.as_u64().unwrap_or(0));
        if to > from {
            let all = std::fs::read(sys("/tmp/topbar/events")).unwrap_or_default();
            let fresh = String::from_utf8_lossy(all.get(from as usize..(to as usize).min(all.len())).unwrap_or(&[])).to_string();
            let about = p(node, "containing").to_lowercase();
            for l in fresh.lines().filter(|l| about.is_empty() || l.to_lowercase().contains(&about)) {
                let mut parts = l.splitn(4, '\t');
                let (from, level, title, body) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                // Joy Flow's own notifications would start the workflow that sent them.
                if !(from == "apps" && title.starts_with("Joy Flow")) {
                    out.push(json!({"event": "notification", "from": from, "level": level, "title": title, "text": body}));
                }
            }
        }
    } else if what.starts_with("a program") {
        if old != new && old.is_boolean() {
            out.push(json!({"event": if new == &json!(true) { "started" } else { "stopped" }, "program": p(node, "program")}));
        }
    } else if what.starts_with("a file") || what.starts_with("a command") {
        if old != new && !new.is_null() {
            let about = p(node, "containing");
            let text = new.as_str().unwrap_or("");
            if about.is_empty() || text.contains(&about) {
                out.push(json!({"event": "changed", "text": text, "before": old, "path": p(node, "path"), "command": p(node, "command")}));
            }
        }
    } else if new["low"] == true && old["low"] != true {
        out.push(json!({"event": "memory low", "free_mb": new["free_mb"]}));
    }
    out.retain(|i| want(i["event"].as_str().unwrap_or("")));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_computer_is_watched() {
        let home = crate::test_home("watch");
        let root = home.1.join("root");
        for d in ["media", "tmp/topbar", "proc/7"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::env::set_var("JOYFLOW_ROOT", &root);
        let node = |params: Value| json!({"params": params});
        // USB
        let usb = node(json!({"what": WHAT[0]}));
        let a = look(&usb);
        std::fs::create_dir_all(root.join("media/SEAGATE")).unwrap();
        let b = look(&usb);
        assert_eq!(happened(&usb, &a, &b), vec![json!({"event": "plugged in", "name": "SEAGATE", "path": "/media/SEAGATE"})]);
        assert_eq!(happened(&usb, &b, &a)[0]["event"], "removed");
        assert!(happened(&node(json!({"what": WHAT[0], "only": "removed"})), &a, &b).is_empty());
        // Wi-Fi
        let w = node(json!({"what": WHAT[1]}));
        let a = look(&w);
        std::fs::write(root.join("tmp/wifi-state"), "state connected\nnetwork Home\nsignal -52\n").unwrap();
        let b = look(&w);
        let h = happened(&w, &a, &b);
        assert_eq!((h[0]["event"].as_str(), h[0]["network"].as_str(), h[0]["signal"].as_str()), (Some("connected"), Some("Home"), Some("-52")));
        assert!(happened(&w, &b, &b).is_empty());
        assert_eq!(happened(&w, &b, &a)[0]["event"], "dropped");
        // Notifications
        let n = node(json!({"what": WHAT[2], "containing": "report"}));
        std::fs::write(root.join("tmp/topbar/events"), "agents\tinfo\tOld\tone\n").unwrap();
        let a = look(&n);
        std::fs::write(root.join("tmp/topbar/events"), "agents\tinfo\tOld\tone\nagents\tinfo\tDone\tThe report is ready\napps\tinfo\tJoy Flow: report\tx\nmail\tinfo\tHello\tnothing\n").unwrap();
        let h = happened(&n, &a, &look(&n));
        assert_eq!(h, vec![json!({"event": "notification", "from": "agents", "level": "info", "title": "Done", "text": "The report is ready"})]);
        // A program
        let pr = node(json!({"what": WHAT[3], "program": "/bin/joycreate"}));
        let a = look(&pr);
        std::fs::write(root.join("proc/7/comm"), "joycreate\n").unwrap();
        let b = look(&pr);
        assert_eq!((a.clone(), b.clone()), (json!(false), json!(true)));
        assert_eq!(happened(&pr, &a, &b)[0]["event"], "started");
        // A file
        let file = home.1.join("watched.txt");
        let f = node(json!({"what": WHAT[4], "path": file.to_string_lossy()}));
        let a = look(&f);
        std::fs::write(&file, "ready").unwrap();
        let b = look(&f);
        assert_eq!(happened(&f, &a, &b)[0]["text"], "ready");
        assert!(happened(&f, &b, &b).is_empty());
        // A command
        let c = node(json!({"what": WHAT[5], "command": format!("cat {}", file.to_string_lossy())}));
        let a = look(&c);
        std::fs::write(&file, "ready now").unwrap();
        assert_eq!(happened(&c, &a, &look(&c))[0]["text"], "ready now");
        // Memory
        let m = node(json!({"what": WHAT[6], "below_mb": 500}));
        std::fs::write(root.join("proc/meminfo"), "MemTotal: 9000000 kB\nMemAvailable: 4000000 kB\n").unwrap();
        let a = look(&m);
        std::fs::write(root.join("proc/meminfo"), "MemTotal: 9000000 kB\nMemAvailable: 200000 kB\n").unwrap();
        let b = look(&m);
        assert_eq!(happened(&m, &a, &b), vec![json!({"event": "memory low", "free_mb": 195})]);
        assert!(happened(&m, &b, &b).is_empty());
        std::env::remove_var("JOYFLOW_ROOT");
    }
}
