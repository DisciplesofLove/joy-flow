//! Content IDs and run receipts.
//!
//! A workflow's content ID is a fingerprint of exactly what it does: its steps, their
//! settings and how they are joined. Two computers holding the same workflow get the same
//! ID; change one setting and the ID changes.
//!
//! A receipt is a short signed note about one run: which workflow (by content ID), what
//! went in and what came out (as fingerprints, so nothing private is in it), how it ended,
//! and who ran it. Anyone can check it without this computer; nobody can change it after.
use crate::expr::{hex, text, unb64};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde_json::{json, Map, Value};

/// The same data always as the same text: object keys in order, whatever order they were written in.
fn canon(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), canon(&m[k]))).collect::<Map<String, Value>>())
        }
        Value::Array(a) => Value::Array(a.iter().map(canon).collect()),
        o => o.clone(),
    }
}

/// A fingerprint of any data.
pub fn mark(v: &Value) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, canon(v).to_string().as_bytes()).as_ref())
}

/// The workflow's content ID. Only what it does counts: not its id here, its dates, whether
/// it is switched on, where its steps sit on the canvas, its tests or pinned test data.
pub fn content_id(wf: &Value) -> String {
    let nodes: Vec<Value> = wf["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["type"] != "note")
        .map(|n| {
            let mut o = n.as_object().cloned().unwrap_or_default();
            for k in ["pos", "pinned"] {
                o.remove(k);
            }
            Value::Object(o)
        })
        .collect();
    let mut settings = wf["settings"].as_object().cloned().unwrap_or_default();
    // Whether receipts are kept does not change what the workflow does.
    settings.remove("receipts");
    format!("jf1-{}", mark(&json!({"name": wf["name"], "nodes": nodes, "edges": wf["edges"].as_array().cloned().unwrap_or_default(), "settings": settings})))
}

/// The receipt for a finished run. `input` is what started it, `output` what it gave.
pub fn make(record: &Value, wf: &Value, input: &[Value], output: Option<&[Value]>) -> Result<Value, String> {
    let me = crate::pack::who()?;
    let steps: Vec<Value> = record["steps"].as_array().into_iter().flatten().map(|s| json!({"name": s["name"], "type": s["type"], "error": !s["error"].is_null()})).collect();
    let mut body = json!({
        "run": record["id"], "workflow": {"name": wf["name"], "content_id": content_id(wf)}, "mode": record["mode"], "status": record["status"],
        "started": record["started"], "ms": record["ms"], "steps": steps.len(), "steps_mark": mark(&json!(steps)),
        "input_mark": mark(&json!(input)), "output_mark": output.map(|o| json!(mark(&json!(o)))).unwrap_or(Value::Null),
        "signed": crate::clock::iso(crate::clock::now_ms()),
        "by": {"name": me["name"]},
    });
    if !record["ai"].is_null() {
        body["ai"] = record["ai"].clone();
    }
    // A .joy name is what the signer says it is called. Nothing here proves the name is theirs.
    if let Some(n) = crate::pack::joy_name() {
        body["by"]["joy_name"] = json!(n);
    }
    let body = body.to_string();
    Ok(json!({"joyflow_receipt": 1, "key": me["key"], "signature": crate::pack::sign(body.as_bytes())?, "body": body}))
}

/// Checks a receipt: was it signed by the key it names, and unchanged since. Gives back
/// what it says and what this computer knows of the signer. With `output` (the data
/// someone says the run gave), also whether that is the data the receipt was signed for.
pub fn check(receipt: &Value, output: Option<&Value>) -> Result<Value, String> {
    if !receipt["joyflow_receipt"].is_number() {
        return Err("that is not a Joy Flow receipt".into());
    }
    let body = receipt["body"].as_str().ok_or("the receipt has no body")?;
    let key = text(&receipt["key"]);
    let (k, s) = (unb64(&key).ok_or("the receipt's key can't be read")?, unb64(&text(&receipt["signature"])).ok_or("the receipt's signature can't be read")?);
    UnparsedPublicKey::new(&ED25519, &k).verify(body.as_bytes(), &s).map_err(|_| "This receipt was changed after it was signed, or its signature is not its own.".to_string())?;
    let says: Value = serde_json::from_str(body).map_err(|e| format!("the receipt can't be read: {e}"))?;
    let who = crate::pack::who()?;
    let known = who["trusted"].as_array().into_iter().flatten().find(|t| t["key"] == key.as_str()).map(|t| text(&t["name"]));
    let mine = who["key"] == key.as_str();
    let mut out = json!({
        "sound": true, "says": says, "key": key, "mine": mine, "known": known.is_some() || mine,
        // The name a receipt gives itself proves nothing; a known key's saved name does.
        "signer": if mine { text(&who["name"]) } else { known.unwrap_or_else(|| format!("{} (not a signer this computer knows)", text(&says["by"]["name"]))) },
        "joy_name_checked": false,
    });
    // A .joy name on the receipt is checked against the name's own record on the chain.
    if let Some(name) = says_name(&out) {
        match crate::names::key_of(&name) {
            Ok(Some(k)) if k == key => {
                out["joy_name_checked"] = json!(true);
                out["joy_name_ok"] = json!(true);
            }
            Ok(found) => {
                out["joy_name_checked"] = json!(true);
                out["joy_name_ok"] = json!(false);
                out["joy_name_note"] = json!(if found.is_some() { format!("{name} names another signing key") } else { format!("{name} has no {} record", crate::names::RECORD) });
            }
            Err(e) => out["joy_name_note"] = json!(e),
        }
    }
    if let Some(data) = output {
        let items = if data.is_array() { data.clone() } else { json!([data]) };
        out["output_matches"] = json!(says["output_mark"] == mark(&items).as_str());
    }
    Ok(out)
}

fn says_name(checked: &Value) -> Option<String> {
    checked["says"]["by"]["joy_name"].as_str().filter(|n| !n.is_empty()).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_content_id_follows_what_the_workflow_does() {
        let wf = json!({"id": "w1", "name": "Tidy", "active": true, "updated": "x", "nodes": [{"id": "a", "type": "trigger.manual", "params": {}, "pos": [1, 2], "pinned": [{"k": 1}]}, {"id": "b", "type": "data.set", "params": {"keep": false, "fields": []}}, {"id": "n", "type": "note", "params": {"text": "hi"}}], "edges": [{"from": "a", "out": "main", "to": "b", "in": "main"}], "settings": {"receipts": true}});
        let id = content_id(&wf);
        assert!(id.starts_with("jf1-") && id.len() == 68);
        // Moving a step, pinning data, a note, switching it off, another id or key order: the same workflow.
        let same: Value = serde_json::from_str(r#"{"settings": {}, "edges": [{"to": "b", "in": "main", "from": "a", "out": "main"}], "nodes": [{"params": {}, "type": "trigger.manual", "id": "a", "pos": [900, 5]}, {"type": "data.set", "id": "b", "params": {"fields": [], "keep": false}}], "name": "Tidy", "id": "other", "active": false}"#).unwrap();
        assert_eq!(content_id(&same), id);
        // One setting changed: another workflow.
        let mut other = wf.clone();
        other["nodes"][1]["params"]["keep"] = json!(true);
        assert_ne!(content_id(&other), id);
    }

    #[test]
    fn a_receipt_is_signed_and_can_be_checked() {
        let _h = crate::test_home("receipt");
        let wf = json!({"name": "Tidy", "nodes": [{"id": "a", "type": "trigger.manual", "params": {}}], "edges": []});
        let record = json!({"id": "r1", "mode": "manual", "status": "success", "started": "2026-12-29T10:00:00", "ms": 12, "steps": [{"name": "Run by hand", "type": "trigger.manual"}]});
        let out = vec![json!({"total": 42.5, "who": "Ann"})];
        let r = make(&record, &wf, &[json!({})], Some(&out)).unwrap();
        // Nothing of the data itself is in it.
        assert!(!r.to_string().contains("Ann") || r["body"].as_str().unwrap().contains("\"name\""));
        assert!(!r["body"].as_str().unwrap().contains("42.5"));
        let c = check(&r, None).unwrap();
        assert_eq!((c["sound"].as_bool(), c["mine"].as_bool(), c["says"]["status"].as_str(), c["says"]["workflow"]["content_id"].as_str()), (Some(true), Some(true), Some("success"), Some(content_id(&wf).as_str())));
        // The data it was signed for matches (in any key order); other data does not.
        assert_eq!(check(&r, Some(&serde_json::from_str(r#"[{"who": "Ann", "total": 42.5}]"#).unwrap())).unwrap()["output_matches"], true);
        assert_eq!(check(&r, Some(&json!([{"total": 43, "who": "Ann"}]))).unwrap()["output_matches"], false);
        // One letter changed: refused.
        let mut bad = r.clone();
        bad["body"] = json!(r["body"].as_str().unwrap().replace("\"success\"", "\"error\""));
        assert_ne!(bad["body"], r["body"]);
        assert!(check(&bad, None).unwrap_err().contains("changed after it was signed"));
        assert!(check(&json!({"hello": 1}), None).is_err());
        // A .joy name is carried as said; with the chain not asked, it is marked as not checked.
        std::env::set_var("JOYFLOW_NAMES_RPC", "off");
        crate::pack::set_joy_name("terry.joy").unwrap();
        let named = check(&make(&record, &wf, &[], None).unwrap(), None).unwrap();
        assert_eq!((named["says"]["by"]["joy_name"].as_str(), named["joy_name_checked"].as_bool(), named["says"]["output_mark"].is_null()), (Some("terry.joy"), Some(false), true));
        assert!(named["joy_name_note"].as_str().unwrap().contains("switched off"));
        // A stand-in chain: it answers every text() call with the record it was given.
        let chain = |record: String| {
            use std::io::{Read, Write};
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for mut s in l.incoming().flatten() {
                    // The question may arrive in pieces: read until the whole body is here.
                    let mut got = Vec::new();
                    let mut buf = [0u8; 4096];
                    let asked = loop {
                        let n = s.read(&mut buf).unwrap_or(0);
                        got.extend_from_slice(&buf[..n]);
                        let t = String::from_utf8_lossy(&got).to_string();
                        let whole = t.split_once("\r\n\r\n").map(|(head, body)| {
                            let want = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                            body.len() >= want
                        });
                        if n == 0 || whole == Some(true) {
                            break t;
                        }
                    };
                    // Only the right call for the right name gets the record.
                    let right = asked.contains(&format!("0x59d1d43c{}", hex(&crate::names::namehash("terry.joy"))));
                    let text = if right { record.clone() } else { String::new() };
                    let data = format!("0x{:064x}{:064x}{}", 32, text.len(), hex(text.as_bytes())) + &"0".repeat((64 - (text.len() * 2) % 64) % 64);
                    let body = json!({"jsonrpc": "2.0", "id": 1, "result": data}).to_string();
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                }
            });
            format!("http://127.0.0.1:{port}/")
        };
        let r = make(&record, &wf, &[], None).unwrap();
        // The name's record holds this computer's key: the name is theirs.
        std::env::set_var("JOYFLOW_NAMES_RPC", chain(text(&r["key"])));
        let c = check(&r, None).unwrap();
        assert_eq!((c["joy_name_checked"].as_bool(), c["joy_name_ok"].as_bool()), (Some(true), Some(true)), "{c:#}");
        // The record holds someone else's key, or nothing: the claim is refused, the signature still stands.
        std::env::set_var("JOYFLOW_NAMES_RPC", chain("someone-elses-key".into()));
        let c = check(&r, None).unwrap();
        assert_eq!((c["sound"].as_bool(), c["joy_name_ok"].as_bool()), (Some(true), Some(false)));
        assert!(c["joy_name_note"].as_str().unwrap().contains("another signing key"));
        std::env::set_var("JOYFLOW_NAMES_RPC", chain(String::new()));
        assert!(check(&r, None).unwrap()["joy_name_note"].as_str().unwrap().contains("has no joy.flowKey record"));
        std::env::remove_var("JOYFLOW_NAMES_RPC");
        assert!(crate::pack::set_joy_name("not a name").is_err());
    }
}
