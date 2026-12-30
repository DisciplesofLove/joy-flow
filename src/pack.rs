//! Signed workflow packages: a workflow in one file, signed by whoever made it, so the
//! one who receives it can see who it is from and that nobody changed it on the way.
//! Ed25519 signatures; this computer's key is made on first use and never leaves it.
use crate::expr::{b64, text, unb64};
use crate::store;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde_json::{json, Value};

fn key() -> Result<Ed25519KeyPair, String> {
    let file = store::home().join("signing.key");
    if file.exists() {
        let bytes = std::fs::read_to_string(&file).ok().and_then(|t| unb64(t.trim())).ok_or("this computer's signing key can't be read (signing.key in Joy Flow's folder)")?;
        return Ed25519KeyPair::from_pkcs8(&bytes).map_err(|_| "this computer's signing key can't be read (signing.key in Joy Flow's folder)".to_string());
    }
    let made = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|_| "a signing key could not be made")?;
    let _ = std::fs::create_dir_all(store::home());
    store::write_whole(&file, b64(made.as_ref()).as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    Ed25519KeyPair::from_pkcs8(made.as_ref()).map_err(|_| "a signing key could not be made".to_string())
}

fn people() -> Value {
    store::read_json(&store::home().join("trusted.json")).filter(Value::is_object).unwrap_or_else(|| json!({"me": "", "trusted": {}}))
}

/// Who this computer signs as, and whose packages it knows.
pub fn who() -> Result<Value, String> {
    let p = people();
    let name = match p["me"].as_str().filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => std::env::var("USER").ok().filter(|u| !u.is_empty() && u != "root").unwrap_or_else(|| "Someone".into()),
    };
    Ok(json!({"name": name, "key": b64(key()?.public_key().as_ref()), "trusted": p["trusted"].as_object().map(|t| t.iter().map(|(k, n)| json!({"key": k, "name": n})).collect::<Vec<_>>()).unwrap_or_default()}))
}

/// Signs some bytes with this computer's key.
pub fn sign(bytes: &[u8]) -> Result<String, String> {
    Ok(b64(key()?.sign(bytes).as_ref()))
}

/// The .joy name this computer says it goes by, if one was set.
pub fn joy_name() -> Option<String> {
    people()["joy_name"].as_str().filter(|n| !n.is_empty()).map(String::from)
}

/// Sets (or with an empty name, clears) the .joy name put on receipts.
pub fn set_joy_name(name: &str) -> Result<(), String> {
    let name = name.trim().to_lowercase();
    let label = name.strip_suffix(".joy").unwrap_or("");
    if !name.is_empty() && (label.is_empty() || !label.split('.').all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))) {
        return Err("a .joy name looks like terry.joy or shop.terry.joy".into());
    }
    let mut p = people();
    p["joy_name"] = json!(name);
    store::write_json(&store::home().join("trusted.json"), &p)
}

pub fn set_name(name: &str) -> Result<(), String> {
    let mut p = people();
    p["me"] = json!(name.trim());
    store::write_json(&store::home().join("trusted.json"), &p)
}

/// Remembers (or with an empty name, forgets) a signer's key.
pub fn trust(key: &str, name: &str) -> Result<(), String> {
    if unb64(key.trim()).map(|k| k.len()) != Some(32) {
        return Err("that is not a signer's key".into());
    }
    let mut p = people();
    if !p["trusted"].is_object() {
        p["trusted"] = json!({});
    }
    if name.trim().is_empty() {
        p["trusted"].as_object_mut().unwrap().remove(key.trim());
    } else {
        p["trusted"][key.trim()] = json!(name.trim());
    }
    store::write_json(&store::home().join("trusted.json"), &p)
}

pub fn looks_like(v: &Value) -> bool {
    v["joyflow_package"].is_number()
}

/// The workflow as a signed package.
pub fn pack(wf: &Value) -> Result<Value, String> {
    let mut w = wf.clone();
    for k in ["id", "created", "updated", "from"] {
        w.as_object_mut().ok_or("that is not a workflow")?.remove(k);
    }
    w["active"] = json!(false);
    // Pinned test data may hold private things; it stays home.
    for n in w["nodes"].as_array_mut().into_iter().flatten() {
        if let Some(o) = n.as_object_mut() {
            o.remove("pinned");
        }
    }
    if !w["settings"].is_object() {
        w["settings"] = json!({});
    }
    // What the workflow needs to touch travels with it, so the receiver can see it before running.
    if w["settings"]["allow"]["on"] != true {
        w["settings"]["allow"] = crate::perms::needs(&w);
    }
    let body = w.to_string();
    let k = key()?;
    let me = who()?;
    Ok(json!({"joyflow_package": 1, "name": w["name"], "signed_by": me["name"], "key": me["key"], "made": crate::clock::iso(crate::clock::now_ms()), "signature": b64(k.sign(body.as_bytes()).as_ref()), "workflow": body}))
}

/// Opens a package: the workflow (its allow-list switched on) and who signed it.
/// A package whose signature doesn't fit is refused.
pub fn open(pkg: &Value) -> Result<(Value, Value), String> {
    let body = pkg["workflow"].as_str().ok_or("the package holds no workflow")?;
    let (key, sig) = (text(&pkg["key"]), text(&pkg["signature"]));
    let (k, s) = (unb64(&key).ok_or("the package's key can't be read")?, unb64(&sig).ok_or("the package's signature can't be read")?);
    UnparsedPublicKey::new(&ED25519, &k).verify(body.as_bytes(), &s).map_err(|_| "This package was changed after it was signed, or its signature is not its own. It was not brought in.".to_string())?;
    let mut w: Value = serde_json::from_str(body).map_err(|e| format!("the package's workflow can't be read: {e}"))?;
    // What pack() strips, a hand-made package may still carry: it never takes an id or starts on its own.
    let o = w.as_object_mut().ok_or("the package's workflow can't be read")?;
    for k in ["id", "created", "updated"] {
        o.remove(k);
    }
    o.insert("active".into(), json!(false));
    if !matches!(o.get("settings"), None | Some(Value::Null) | Some(Value::Object(_))) {
        o.insert("settings".into(), json!({}));
    }
    let known = people()["trusted"][&key].as_str().map(String::from);
    let mine = who().map(|m| m["key"] == key.as_str()).unwrap_or(false);
    // The name a package gives itself proves nothing; a known key's saved name does.
    let from = json!({"signed_by": known.clone().unwrap_or_else(|| text(&pkg["signed_by"])), "key": key, "known": known.is_some() || mine, "mine": mine, "made": pkg["made"]});
    if w["settings"]["allow"]["on"] != true {
        w["settings"]["allow"] = crate::perms::needs(&w);
    }
    w["from"] = from.clone();
    Ok((w, from))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packages_are_signed_and_checked() {
        let _h = crate::test_home("pack");
        let wf = json!({"id": "w1", "name": "Tidy", "active": true, "nodes": [{"id": "a", "type": "trigger.manual", "params": {}, "pinned": [{"secret": 1}]}, {"id": "b", "type": "file.read", "params": {"path": "~/Notes/todo.txt"}}], "edges": []});
        let pkg = pack(&wf).unwrap();
        assert!(looks_like(&pkg) && !pkg.to_string().contains("secret"));
        let (w, from) = open(&pkg).unwrap();
        assert_eq!((w["name"].as_str(), w["active"].as_bool(), w["id"].is_null()), (Some("Tidy"), Some(false), true));
        assert_eq!(w["settings"]["allow"], json!({"on": true, "folders": ["~/Notes"], "programs": [], "hosts": [], "ai": false, "joycreate": false}));
        assert_eq!((from["mine"].as_bool(), from["known"].as_bool()), (Some(true), Some(true)));
        // The same key signs next time.
        assert_eq!(pack(&wf).unwrap()["key"], pkg["key"]);
        // A changed workflow is refused.
        let mut bad = pkg.clone();
        bad["workflow"] = json!(pkg["workflow"].as_str().unwrap().replace("~/Notes/todo.txt", "~/.ssh/id_ed25519"));
        assert!(open(&bad).unwrap_err().contains("changed after it was signed"));
        // Someone else's package: unknown until their key is remembered; a claimed name alone proves nothing.
        let other = Ed25519KeyPair::from_pkcs8(Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap().as_ref()).unwrap();
        let body = pkg["workflow"].as_str().unwrap();
        let theirs = json!({"joyflow_package": 1, "signed_by": "Terry", "key": b64(other.public_key().as_ref()), "signature": b64(other.sign(body.as_bytes()).as_ref()), "workflow": body});
        assert_eq!(open(&theirs).unwrap().1["known"], false);
        trust(theirs["key"].as_str().unwrap(), "Ann at the shop").unwrap();
        let from = open(&theirs).unwrap().1;
        assert_eq!((from["known"].as_bool(), from["signed_by"].as_str()), (Some(true), Some("Ann at the shop")));
        assert_eq!(who().unwrap()["trusted"][0]["name"], "Ann at the shop");
        trust(theirs["key"].as_str().unwrap(), "").unwrap();
        assert_eq!(open(&theirs).unwrap().1["known"], false);
        assert!(trust("nonsense", "x").is_err());
    }
}
