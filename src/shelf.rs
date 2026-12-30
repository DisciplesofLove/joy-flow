//! Shelves: places on the web where people put signed workflows for others to take.
//!
//! A shelf is one small file (`shelf.json`) that lists workflow packages kept beside it.
//! Anyone can host one on any web server. Taking a workflow from a shelf checks the
//! package's signature and that it is the very workflow the shelf listed (its content ID);
//! it then arrives switched off, with its allow-list on, like any package.
//!
//! Nothing here is paid for: a shelf gives its workflows away.
use crate::expr::text;
use crate::store;
use serde_json::{json, Value};
use std::time::Duration;

fn file() -> std::path::PathBuf {
    store::home().join("shelves.json")
}

/// The shelf addresses this computer looks at.
pub fn addresses() -> Vec<String> {
    store::read_json(&file()).and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().map(text).filter(|s| !s.is_empty()).collect()
}

fn fit(url: &str) -> Result<String, String> {
    let url = url.trim().to_string();
    let local = ["http://127.", "http://localhost", "http://[::1]"].iter().any(|l| url.starts_with(l));
    if !url.starts_with("https://") && !local {
        return Err("a shelf's address starts with https://".into());
    }
    Ok(url)
}

pub fn add(url: &str) -> Result<Value, String> {
    let url = fit(url)?;
    // It must be a shelf before it is kept.
    let shelf = read(&url)?;
    let mut all = addresses();
    if !all.contains(&url) {
        all.push(url);
        store::write_json(&file(), &json!(all))?;
    }
    Ok(shelf)
}

pub fn remove(url: &str) -> Result<(), String> {
    let all: Vec<String> = addresses().into_iter().filter(|a| a != url.trim()).collect();
    store::write_json(&file(), &json!(all))
}

fn fetch(url: &str) -> Result<Value, String> {
    use std::io::Read;
    let r = crate::nodes::agent(url, Duration::from_secs(20))?.get(url).call().map_err(|e| format!("can't get {url}: {e}"))?;
    // A shelf and a package are small; more than 4 MB is not one.
    let mut body = Vec::new();
    r.into_reader().take((4 << 20) + 1).read_to_end(&mut body).map_err(|e| format!("can't read {url}: {e}"))?;
    if body.len() > 4 << 20 {
        return Err(format!("{url} is too big to be a shelf or a package"));
    }
    serde_json::from_slice(&body).map_err(|_| format!("{url} is not a shelf or a package"))
}

/// A package's address: as written when whole, otherwise beside the shelf's own file.
fn beside(shelf: &str, package: &str) -> Result<String, String> {
    if package.contains("://") {
        return fit(package);
    }
    if package.contains("..") || package.starts_with('/') {
        return Err("a package sits beside its shelf".into());
    }
    Ok(format!("{}/{package}", shelf.rsplit_once('/').map(|(d, _)| d).unwrap_or(shelf)))
}

/// One shelf, as it is now: its name and what is on it. Each entry says whether this
/// computer knows the signer.
pub fn read(url: &str) -> Result<Value, String> {
    let v = fetch(&fit(url)?)?;
    if !v["joyflow_shelf"].is_number() {
        return Err(format!("{url} is not a shelf"));
    }
    let who = crate::pack::who()?;
    let known = |key: &str| who["key"] == key || who["trusted"].as_array().into_iter().flatten().any(|t| t["key"] == key);
    let items: Vec<Value> = v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["package"].is_string() && i["name"].is_string())
        .take(500)
        .map(|i| json!({"name": text(&i["name"]).chars().take(120).collect::<String>(), "about": text(&i["about"]).chars().take(400).collect::<String>(), "package": i["package"], "content_id": i["content_id"], "signed_by": i["signed_by"], "key": i["key"], "known": known(i["key"].as_str().unwrap_or("")), "steps": i["steps"]}))
        .collect();
    Ok(json!({"address": url.trim(), "name": text(&v["name"]).chars().take(120).collect::<String>(), "items": items}))
}

/// Every shelf this computer looks at. One that can't be reached is listed with why.
pub fn list() -> Vec<Value> {
    addresses().iter().map(|a| read(a).unwrap_or_else(|e| json!({"address": a, "name": a, "items": [], "error": e}))).collect()
}

/// Takes one workflow from a shelf: (the workflow, ready to save; who signed it).
pub fn take(shelf: &str, package: &str) -> Result<(Value, Value), String> {
    let listed = read(shelf)?;
    let entry = listed["items"].as_array().into_iter().flatten().find(|i| i["package"] == package).cloned().ok_or("that shelf does not list this package")?;
    let pkg = fetch(&beside(shelf.trim(), package)?)?;
    if !crate::pack::looks_like(&pkg) {
        return Err("what the shelf points to is not a signed package".into());
    }
    let (wf, from) = crate::pack::open(&pkg)?;
    // The shelf said which workflow this is; what arrived must be that one, from that signer.
    let id = crate::receipt::content_id(&wf);
    if entry["content_id"].as_str().map(|c| c != id).unwrap_or(true) {
        return Err("the package is not the workflow the shelf listed (its content ID differs). It was not brought in.".into());
    }
    if entry["key"].as_str().map(|k| from["key"] != k).unwrap_or(false) {
        return Err("the package is signed by someone other than the shelf says. It was not brought in.".into());
    }
    Ok((wf, from))
}

/// Makes a shelf in a folder: one signed package per workflow and the `shelf.json` that
/// lists them. Put the folder on any web server and give people the address of shelf.json.
pub fn make(folder: &str, name: &str, workflows: &[Value]) -> Result<Value, String> {
    let dir = crate::nodes::path(folder);
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let mut items = Vec::new();
    for wf in workflows {
        let pkg = crate::pack::pack(wf)?;
        let (opened, _) = crate::pack::open(&pkg)?;
        let slug: String = text(&wf["name"]).to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
        let file_name = format!("{}.joyflow.json", if slug.is_empty() { format!("workflow-{}", items.len() + 1) } else { slug });
        std::fs::write(dir.join(&file_name), serde_json::to_string_pretty(&pkg).unwrap_or_default()).map_err(|e| format!("can't write {file_name}: {e}"))?;
        items.push(json!({"name": wf["name"], "about": wf["about"].as_str().or(wf["settings"]["about"].as_str()).unwrap_or(""), "package": file_name, "content_id": crate::receipt::content_id(&opened), "signed_by": pkg["signed_by"], "key": pkg["key"], "steps": wf["nodes"].as_array().map(|n| n.len())}));
    }
    let shelf = json!({"joyflow_shelf": 1, "name": name, "items": items});
    std::fs::write(dir.join("shelf.json"), serde_json::to_string_pretty(&shelf).unwrap_or_default()).map_err(|e| format!("can't write shelf.json: {e}"))?;
    Ok(shelf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny web server over one folder, for one test.
    fn serve(dir: std::path::PathBuf) -> u16 {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).unwrap_or(0);
                let path = String::from_utf8_lossy(&buf[..n]).split(' ').nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                match std::fs::read(dir.join(&path)) {
                    Ok(body) => {
                        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = s.write_all(&body);
                    }
                    Err(_) => {
                        let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
            }
        });
        port
    }

    #[test]
    fn a_shelf_is_made_listed_and_taken_from() {
        let h = crate::test_home("shelf");
        let dir = h.1.join("my-shelf");
        let wf = json!({"id": "w1", "name": "Tidy the notes!", "active": true, "nodes": [{"id": "a", "type": "trigger.manual", "params": {}}, {"id": "b", "type": "file.read", "params": {"path": "~/Notes/todo.txt"}}], "edges": [{"from": "a", "out": "main", "to": "b", "in": "main"}]});
        let made = make(&dir.to_string_lossy(), "Ann's shelf", &[wf]).unwrap();
        assert_eq!(made["items"][0]["package"], "tidy-the-notes.joyflow.json");
        let port = serve(dir.clone());
        let url = format!("http://127.0.0.1:{port}/shelf.json");
        // Only real shelves at fit addresses are kept.
        assert!(add("http://example.com/shelf.json").unwrap_err().contains("https://"));
        assert!(add(&format!("http://127.0.0.1:{port}/tidy-the-notes.joyflow.json")).unwrap_err().contains("not a shelf"));
        assert_eq!(add(&url).unwrap()["name"], "Ann's shelf");
        let all = list();
        assert_eq!((all.len(), all[0]["items"][0]["name"].as_str(), all[0]["items"][0]["known"].as_bool()), (1, Some("Tidy the notes!"), Some(true)));
        // Taken: switched off, allow-list on, signer kept.
        let (w, from) = take(&url, "tidy-the-notes.joyflow.json").unwrap();
        assert_eq!((w["active"].as_bool(), w["settings"]["allow"]["on"].as_bool(), from["mine"].as_bool()), (Some(false), Some(true), Some(true)));
        assert!(take(&url, "other.joyflow.json").unwrap_err().contains("does not list"));
        // The package swapped for another signed one after the shelf was written: refused.
        let other = crate::pack::pack(&json!({"name": "Tidy the notes!", "nodes": [{"id": "a", "type": "trigger.manual", "params": {}}, {"id": "b", "type": "file.read", "params": {"path": "~/.ssh/id_ed25519"}}], "edges": []})).unwrap();
        std::fs::write(dir.join("tidy-the-notes.joyflow.json"), other.to_string()).unwrap();
        assert!(take(&url, "tidy-the-notes.joyflow.json").unwrap_err().contains("content ID differs"));
        // A package may not be fetched from outside the shelf's folder by a path trick.
        assert!(beside(&url, "../secret.json").is_err() && beside(&url, "/etc/passwd").is_err());
        remove(&url).unwrap();
        assert!(list().is_empty());
    }
}
