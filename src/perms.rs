//! What a workflow may touch. A workflow's settings can carry a list of the folders,
//! programs, web hosts and AI it is allowed; with the list switched on, every step is held
//! to it. Workflows that arrive from elsewhere (a package, an import) start with their list
//! switched on. These checks are Joy Flow's own; the kernel's walls around /bin/joyflow
//! (its line in /etc/sandbox) hold beneath them.
use crate::engine::Exec;
use serde_json::Value;
use std::path::{Component, PathBuf};

fn rules(exec: &Exec) -> Option<&Value> {
    rules_wf(&exec.wf)
}

fn rules_wf(wf: &Value) -> Option<&Value> {
    let a = &wf["settings"]["allow"];
    (a["on"] == true).then_some(a)
}

fn list(a: &Value, key: &str) -> Vec<String> {
    match &a[key] {
        Value::Array(v) => v.iter().map(crate::expr::text).collect(),
        Value::String(s) => s.lines().map(String::from).collect(),
        _ => vec![],
    }
    .into_iter()
    .map(|l| l.trim().to_string())
    .filter(|l| !l.is_empty())
    .collect()
}

/// A path with `.` and `..` worked out (without asking the disk).
fn tidy(p: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in crate::nodes::path(p).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            o => out.push(o),
        }
    }
    out
}

pub fn file(exec: &Exec, path: &str, write: bool) -> Result<(), String> {
    let Some(a) = rules(exec) else { return Ok(()) };
    let p = tidy(path);
    let home = tidy(&crate::store::home().to_string_lossy());
    let ok = !p.starts_with(&home) && list(a, "folders").iter().any(|f| {
        let (f, read_only) = match f.strip_suffix(" (read only)") {
            Some(f) => (f, true),
            None => (f.as_str(), false),
        };
        p.starts_with(tidy(f)) && !(write && read_only)
    });
    if ok {
        Ok(())
    } else {
        Err(format!("this workflow is not allowed to {} {} (see Settings, What this workflow may touch)", if write { "change" } else { "read" }, p.display()))
    }
}

pub fn program(exec: &Exec, program: &str) -> Result<(), String> {
    program_wf(&exec.wf, program)
}

/// The same checks for a start step that looks outward before any run exists.
pub fn program_wf(wf: &Value, program: &str) -> Result<(), String> {
    let Some(a) = rules_wf(wf) else { return Ok(()) };
    let base = program.rsplit('/').next().unwrap_or(program);
    if list(a, "programs").iter().any(|p| p == program || p == base || p == "*") {
        Ok(())
    } else {
        Err(format!("this workflow is not allowed to run the program {program} (see Settings, What this workflow may touch)"))
    }
}

pub fn host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    host.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map(|(h, _)| h).unwrap_or(host).to_lowercase()
}

pub fn net(exec: &Exec, url: &str) -> Result<(), String> {
    net_wf(&exec.wf, url)
}

pub fn net_wf(wf: &Value, url: &str) -> Result<(), String> {
    let Some(a) = rules_wf(wf) else { return Ok(()) };
    let host = host_of(url);
    let ok = list(a, "hosts").iter().any(|h| {
        let h = h.to_lowercase();
        h == "*" || h == host || h.strip_prefix("*.").map(|s| host == s || host.ends_with(&format!(".{s}"))).unwrap_or(false)
    });
    if ok {
        Ok(())
    } else {
        Err(format!("this workflow is not allowed to reach {host} (see Settings, What this workflow may touch)"))
    }
}

pub fn ai(exec: &Exec) -> Result<(), String> {
    match rules(exec) {
        Some(a) if a["ai"] != true => Err("this workflow is not allowed to use AI (see Settings, What this workflow may touch)".into()),
        _ => Ok(()),
    }
}

/// JoyCreate's tools and secrets (`joy.tool`, `{{ $secret.NAME }}`).
pub fn joycreate(wf: &Value) -> Result<(), String> {
    let a = &wf["settings"]["allow"];
    if a["on"] == true && a["joycreate"] != true {
        return Err("this workflow is not allowed to use JoyCreate's tools or read secrets (see Settings, What this workflow may touch)".into());
    }
    Ok(())
}

/// What a workflow's steps would need, read off its settings: a first guess for the list.
pub fn needs(wf: &Value) -> Value {
    let (mut folders, mut programs, mut hosts, mut ai) = (Vec::new(), Vec::new(), Vec::new(), false);
    let add = |v: &mut Vec<String>, s: String| {
        if !s.is_empty() && !s.contains("{{") && !v.contains(&s) {
            v.push(s)
        }
    };
    for n in wf["nodes"].as_array().into_iter().flatten() {
        let p = &n["params"];
        let t = n["type"].as_str().unwrap_or("");
        let s = |k: &str| p[k].as_str().unwrap_or("").trim().to_string();
        // The folder a file is in; of a path with {{ }} in it, the fixed folder before that.
        let dir = |f: String| {
            let fixed = f.split("{{").next().unwrap_or("").to_string();
            match fixed.rsplit_once('/') {
                Some((d, _)) if !d.is_empty() => d.to_string(),
                _ if f.contains("{{") => String::new(),
                _ => f,
            }
        };
        match t {
            "file.read" | "file.write" => add(&mut folders, dir(s("path"))),
            "file.list" | "trigger.files" | "git.run" | "craft.tool" => add(&mut folders, s("folder")),
            "file.manage" => {
                add(&mut folders, dir(s("path")));
                add(&mut folders, if s("to").contains("{{") { dir(s("to")) } else { s("to") });
            }
            "sys.command" => add(&mut programs, s("program")),
            "code.python" => add(&mut programs, if s("python").is_empty() { "python3".into() } else { s("python") }),
            "ai.docs" | "ai.agent" => {
                for f in crate::docs::folders_of(&p[if t == "ai.docs" { "folders" } else { "docs" }]) {
                    add(&mut folders, crate::docs::place(&f).to_string_lossy().to_string());
                }
            }
            "http.request" | "web.read" | "rss.read" | "trigger.rss" | "browser.page" => add(&mut hosts, host_of(&s("url"))),
            "app.call" | "trigger.app" => {
                // The app's own address, when the action has a fixed one.
                if let Some(a) = crate::apps::find(&s("app")) {
                    if let Some(o) = a["ops"].as_array().into_iter().flatten().find(|o| o["op"] == s("op").as_str()) {
                        let url = o["url"].as_str().unwrap_or("");
                        if url.starts_with("http") && !host_of(url).contains('{') {
                            add(&mut hosts, host_of(url));
                        }
                    }
                }
            }
            _ => {}
        }
        if t == "browser.page" {
            for l in s("steps").lines() {
                if let Some(url) = l.trim().strip_prefix("open ") {
                    add(&mut hosts, host_of(&if url.contains("://") { url.trim().to_string() } else { format!("https://{}", url.trim()) }));
                }
            }
        }
        if t == "git.run" {
            add(&mut programs, "git".into());
        }
        if t == "trigger.watch" && s("what").starts_with("a command") {
            add(&mut programs, s("command").split_whitespace().next().unwrap_or("").to_string());
        }
        if t == "mcp.call" {
            add(&mut programs, s("program"));
        }
        // A file watch reads that file's contents.
        if t == "trigger.watch" && s("what").starts_with("a file") {
            add(&mut folders, dir(s("path")));
        }
        if t == "ai.agent" {
            add(&mut folders, s("folder"));
        }
        ai |= t.starts_with("ai.");
    }
    let joycreate = wf["nodes"].as_array().into_iter().flatten().any(|n| n["type"] == "joy.tool" || (n["type"] == "ai.agent" && !crate::docs::folders_of(&n["params"]["joycreate"]).is_empty()) || n["params"].to_string().contains("$secret"));
    serde_json::json!({"on": true, "folders": folders, "programs": programs, "hosts": hosts, "ai": ai, "joycreate": joycreate})
}
