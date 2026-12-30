//! Calls signed by the app that sends them. A webhook start can ask that each call carries
//! the sender's own signature (GitHub, Stripe, Shopify, Slack, GitLab, Telegram, or a plain
//! HMAC-SHA256 of the body), so an app can start a workflow the moment something happens and
//! nobody else can pretend to be that app.

use serde_json::Value;
use std::collections::HashMap;

/// Who may sign, as the editor lists them. The first means no signature is asked for.
pub const BY: &[&str] = &["nobody", "GitHub", "Stripe", "Shopify", "Slack", "GitLab", "Telegram", "other (HMAC-SHA256 of the body)"];

/// A signed time older or newer than this is refused, so a recorded call can't be sent again later.
const FRESH_S: i64 = 300;

fn mac(key: &[u8], data: &[u8]) -> Vec<u8> {
    ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), data).as_ref().to_vec()
}

/// Equal, in a time that does not depend on where the two differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn unbase64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim().trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn fresh(sent: &str, now: i64) -> Result<(), String> {
    let t: i64 = sent.trim().parse().map_err(|_| "The signature's time can't be read.".to_string())?;
    if (now - t).abs() > FRESH_S {
        return Err("The signature is too old. (Is this computer's clock right?)".into());
    }
    Ok(())
}

/// Checks a call's signature. `headers` have lower-case names. `header` names the header
/// for the "other" kind. Ok means the call really comes from someone who holds `secret`.
pub fn check(by: &str, secret: &str, header: &str, headers: &HashMap<String, String>, body: &[u8], now: i64) -> Result<(), String> {
    if by.is_empty() || by == BY[0] {
        return Ok(());
    }
    if secret.is_empty() {
        return Err("This address asks for a signed call, but its signing secret is empty.".into());
    }
    let head = |name: &str| headers.get(name).map(|s| s.trim().to_string()).ok_or_else(|| format!("The call is not signed: it has no {name} header."));
    let wrong = || "The signature does not match the signing secret.".to_string();
    let key = secret.as_bytes();
    match by {
        "GitHub" => {
            let got = head("x-hub-signature-256")?;
            let got = unhex(got.strip_prefix("sha256=").unwrap_or(&got)).ok_or_else(wrong)?;
            same(&got, &mac(key, body)).then_some(()).ok_or_else(wrong)
        }
        "Stripe" => {
            // t=TIME,v1=SIGNATURE[,v1=...]; what is signed is "TIME.BODY".
            let got = head("stripe-signature")?;
            let parts: Vec<(&str, &str)> = got.split(',').filter_map(|p| p.trim().split_once('=')).collect();
            let t = parts.iter().find(|(k, _)| *k == "t").map(|(_, v)| *v).ok_or_else(wrong)?;
            let want = mac(key, &[t.as_bytes(), b".", body].concat());
            if !parts.iter().any(|(k, v)| *k == "v1" && unhex(v).map(|g| same(&g, &want)).unwrap_or(false)) {
                return Err(wrong());
            }
            fresh(t, now)
        }
        "Shopify" => {
            let got = unbase64(&head("x-shopify-hmac-sha256")?).ok_or_else(wrong)?;
            same(&got, &mac(key, body)).then_some(()).ok_or_else(wrong)
        }
        "Slack" => {
            // v0=SIGNATURE over "v0:TIME:BODY".
            let t = head("x-slack-request-timestamp")?;
            let got = head("x-slack-signature")?;
            let got = unhex(got.strip_prefix("v0=").unwrap_or(&got)).ok_or_else(wrong)?;
            if !same(&got, &mac(key, &[b"v0:", t.as_bytes(), b":", body].concat())) {
                return Err(wrong());
            }
            fresh(&t, now)
        }
        // These two send the secret itself, in their own header.
        "GitLab" => same(head("x-gitlab-token")?.as_bytes(), key).then_some(()).ok_or_else(wrong),
        "Telegram" => same(head("x-telegram-bot-api-secret-token")?.as_bytes(), key).then_some(()).ok_or_else(wrong),
        _ => {
            let name = if header.trim().is_empty() { "x-signature".to_string() } else { header.trim().to_lowercase() };
            let got = head(&name)?;
            let got = got.strip_prefix("sha256=").unwrap_or(&got);
            let want = mac(key, body);
            let ok = unhex(got).map(|g| same(&g, &want)).unwrap_or(false) || unbase64(got).map(|g| same(&g, &want)).unwrap_or(false);
            ok.then_some(()).ok_or_else(wrong)
        }
    }
}

/// The sender's own name for this one delivery, if it gives one. Apps send a delivery again
/// when the first answer was slow or lost; with this, the second starts nothing.
pub fn delivery(by: &str, headers: &HashMap<String, String>, body: &Value) -> Option<String> {
    let h = |n: &str| headers.get(n).map(|s| s.trim().to_string());
    let id = match by {
        "GitHub" => h("x-github-delivery"),
        "Stripe" => body["id"].as_str().map(String::from),
        "Shopify" => h("x-shopify-webhook-id").or_else(|| h("x-shopify-event-id")),
        "Slack" => body["event_id"].as_str().map(String::from),
        "GitLab" => h("x-gitlab-event-uuid").or_else(|| h("idempotency-key")),
        "Telegram" => body["update_id"].as_i64().map(|n| n.to_string()),
        _ => None,
    }?;
    (!id.is_empty() && id.len() <= 180).then(|| format!("{by}:{id}"))
}

/// What the sender wants to hear back before anything runs, if this call is only its
/// "is this address yours?" question. Slack asks once when the address is saved.
pub fn handshake(by: &str, body: &Value) -> Option<Value> {
    (by == "Slack" && body["type"] == "url_verification").then(|| serde_json::json!({"challenge": body["challenge"]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The signatures below were worked out with Python's hmac and hashlib, not with this code.
    const BODY: &[u8] = br#"{"id":"evt_1","type":"invoice.paid"}"#;
    const KEY: &str = "whsec_test";
    const T: i64 = 1_700_000_000;

    fn heads(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn each_app_s_signature_is_checked_its_own_way() {
        let gh = heads(&[("x-hub-signature-256", "sha256=f1e372fddd5fdc2b7f7637fb477c1516b9a1fc65ab14dec08f4fa089b014922a")]);
        assert!(check("GitHub", KEY, "", &gh, BODY, T).is_ok());
        // A changed body, another secret, or no header at all is refused.
        assert!(check("GitHub", KEY, "", &gh, b"{}", T).is_err());
        assert!(check("GitHub", "other", "", &gh, BODY, T).is_err());
        assert!(check("GitHub", KEY, "", &heads(&[]), BODY, T).unwrap_err().contains("not signed"));
        assert!(check("GitHub", "", "", &gh, BODY, T).unwrap_err().contains("empty"));

        let stripe = heads(&[("stripe-signature", "t=1700000000,v1=4aa90aa69730f112c87accbf54203d1076675eae3b18a5cb82b5ab9e7f5cd5bc,v0=old")]);
        assert!(check("Stripe", KEY, "", &stripe, BODY, T + 60).is_ok());
        // The same call sent again ten minutes later is refused.
        assert!(check("Stripe", KEY, "", &stripe, BODY, T + 600).unwrap_err().contains("too old"));
        // A newer time glued onto an old signature does not help.
        let moved = heads(&[("stripe-signature", "t=1700000500,v1=4aa90aa69730f112c87accbf54203d1076675eae3b18a5cb82b5ab9e7f5cd5bc")]);
        assert!(check("Stripe", KEY, "", &moved, BODY, T + 600).is_err());

        let shop = heads(&[("x-shopify-hmac-sha256", "8eNy/d1f3Ct/djf7R3wVFrmh/GWrFN7Aj0+gibAUkio=")]);
        assert!(check("Shopify", KEY, "", &shop, BODY, T).is_ok());
        assert!(check("Shopify", KEY, "", &shop, b"x", T).is_err());

        let slack = heads(&[("x-slack-request-timestamp", "1700000000"), ("x-slack-signature", "v0=af9ed16a3528828f2bd81827aa0e7e5daf769cb47230b39e94b187ec681a6af3")]);
        assert!(check("Slack", KEY, "", &slack, BODY, T).is_ok());
        assert!(check("Slack", KEY, "", &slack, BODY, T + 3600).is_err());

        assert!(check("GitLab", KEY, "", &heads(&[("x-gitlab-token", KEY)]), BODY, T).is_ok());
        assert!(check("GitLab", KEY, "", &heads(&[("x-gitlab-token", "whsec_tesT")]), BODY, T).is_err());
        assert!(check("Telegram", KEY, "", &heads(&[("x-telegram-bot-api-secret-token", KEY)]), BODY, T).is_ok());

        // "other": the named header, hex or base64, with or without "sha256=".
        for sig in ["f1e372fddd5fdc2b7f7637fb477c1516b9a1fc65ab14dec08f4fa089b014922a", "sha256=f1e372fddd5fdc2b7f7637fb477c1516b9a1fc65ab14dec08f4fa089b014922a", "8eNy/d1f3Ct/djf7R3wVFrmh/GWrFN7Aj0+gibAUkio="] {
            assert!(check(BY[7], KEY, "X-My-Sig", &heads(&[("x-my-sig", sig)]), BODY, T).is_ok(), "{sig}");
        }
        assert!(check(BY[7], KEY, "", &heads(&[("x-signature", "00")]), BODY, T).is_err());
        // "nobody" asks for nothing.
        assert!(check(BY[0], "", "", &heads(&[]), BODY, T).is_ok());
    }

    #[test]
    fn a_delivery_has_a_name_and_slack_s_question_is_answered() {
        let body: Value = serde_json::from_slice(BODY).unwrap();
        assert_eq!(delivery("Stripe", &heads(&[]), &body).as_deref(), Some("Stripe:evt_1"));
        assert_eq!(delivery("GitHub", &heads(&[("x-github-delivery", "abc")]), &body).as_deref(), Some("GitHub:abc"));
        assert_eq!(delivery("GitHub", &heads(&[]), &body), None);
        let ask = serde_json::json!({"type": "url_verification", "challenge": "c-1"});
        assert_eq!(handshake("Slack", &ask), Some(serde_json::json!({"challenge": "c-1"})));
        assert_eq!(handshake("GitHub", &ask), None);
    }
}
