//! Company sign-in. Instead of handing out keys, the owner can let people sign in with the
//! account their company already gives them: anything that speaks OpenID Connect (Google,
//! Microsoft Entra, Okta, Auth0, Keycloak and others). Joy Flow sends the browser there, gets
//! back who it is, and matches the email to a person on its list, or to a whole email domain.
//!
//! The identity arrives straight from the provider's token address over TLS, in answer to a
//! code only this Joy Flow can redeem (PKCE), which is what OpenID Connect Core 3.1.3.7 accepts
//! in place of checking the token's signature. So the provider's addresses must be https; the
//! one exception is a provider on this computer itself.

use crate::expr::text;
use crate::store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

static WAITING: Mutex<Vec<(String, String, String, i64)>> = Mutex::new(Vec::new());
const SESSION_MS: i64 = 12 * 3600 * 1000;

fn file() -> std::path::PathBuf {
    store::home().join("signin.json")
}

pub fn config() -> Value {
    store::read_json(&file()).filter(|v| v.is_object()).unwrap_or(json!({}))
}

pub fn on() -> bool {
    let c = config();
    !text(&c["issuer"]).trim().is_empty() && c["issuer"].is_string() && c["client_id"].is_string()
}

fn back() -> String {
    format!("{}/signin/back", crate::outside::base())
}

/// What the owner sees: everything but the secret.
pub fn shown() -> Value {
    let c = config();
    json!({"issuer": c["issuer"], "client_id": c["client_id"], "has_secret": c["client_secret"].as_str().map(|s| !s.is_empty()).unwrap_or(false), "domain": c["domain"], "role": c["role"].as_str().unwrap_or("viewer"), "redirect": back(), "on": on()})
}

fn safe(url: &str) -> bool {
    url.starts_with("https://") || ["http://127.0.0.1", "http://localhost", "http://[::1]"].iter().any(|l| url.strip_prefix(l).map(|r| r.is_empty() || r.starts_with([':', '/'])).unwrap_or(false))
}

pub fn set(b: &Value) -> Result<Value, String> {
    let issuer = text(&b["issuer"]).trim().trim_end_matches('/').to_string();
    if issuer.is_empty() || b["issuer"].is_null() {
        let _ = std::fs::remove_file(file());
        return Ok(shown());
    }
    if !safe(&issuer) {
        return Err("the sign-in address must start with https://".into());
    }
    let role = b["role"].as_str().unwrap_or("viewer");
    if !["editor", "runner", "viewer"].contains(&role) {
        return Err("people who arrive by their email domain can be editor, runner or viewer; make owners by name".into());
    }
    let id = text(&b["client_id"]).trim().to_string();
    if id.is_empty() || b["client_id"].is_null() {
        return Err("give the client ID the sign-in service made for Joy Flow".into());
    }
    // An empty secret keeps the one already saved.
    let secret = match b["client_secret"].as_str().filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => text(&config()["client_secret"]).replace("null", ""),
    };
    let domain = text(&b["domain"]).trim().trim_start_matches('@').to_lowercase().replace("null", "");
    store::write_json(&file(), &json!({"issuer": issuer, "client_id": id, "client_secret": secret, "domain": domain, "role": role}))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file(), std::fs::Permissions::from_mode(0o600));
    }
    Ok(shown())
}

fn find_out(issuer: &str) -> Result<Value, String> {
    let url = format!("{issuer}/.well-known/openid-configuration");
    let v: Value = crate::nodes::agent(&url, Duration::from_secs(15))?.get(&url).call().map_err(|e| format!("the sign-in service did not answer: {e}"))?.into_string().map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
    if text(&v["issuer"]).trim_end_matches('/') != issuer {
        return Err("the sign-in service names a different address than the one saved".into());
    }
    for k in ["authorization_endpoint", "token_endpoint"] {
        if !safe(&text(&v[k])) {
            return Err(format!("the sign-in service's {k} is not an https address"));
        }
    }
    Ok(v)
}

fn b64url(d: &[u8]) -> String {
    crate::expr::b64(d).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string()
}

/// Where to send the browser to sign in.
pub fn start() -> Result<String, String> {
    if !on() {
        return Err("Company sign-in is not set up here.".into());
    }
    let c = config();
    let found = find_out(&text(&c["issuer"]))?;
    let (state, nonce, verifier) = (crate::outside::key(), crate::outside::key(), format!("{}{}", crate::outside::key(), crate::outside::key()));
    let challenge = b64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
    let now = crate::clock::now_ms();
    let mut w = WAITING.lock().unwrap();
    w.retain(|x| now - x.3 < 600_000);
    if w.len() > 500 {
        w.remove(0);
    }
    w.push((state.clone(), nonce.clone(), verifier, now));
    let e = crate::expr::url_encode;
    let at = text(&found["authorization_endpoint"]);
    Ok(format!("{at}{}response_type=code&client_id={}&redirect_uri={}&scope=openid%20email%20profile&state={state}&nonce={nonce}&code_challenge={challenge}&code_challenge_method=S256", if at.contains('?') { '&' } else { '?' }, e(&text(&c["client_id"])), e(&back())))
}

/// What the sign-in service says about the person, checked: (email, name).
pub fn checked(claims: &Value, issuer: &str, client: &str, nonce: &str) -> Result<(String, String), String> {
    if text(&claims["iss"]).trim_end_matches('/') != issuer {
        return Err("the answer came from a different sign-in service".into());
    }
    let for_us = claims["aud"] == client || claims["aud"].as_array().map(|a| a.iter().any(|x| x == client)).unwrap_or(false);
    if !for_us {
        return Err("the answer was made for another program".into());
    }
    if claims["exp"].as_i64().unwrap_or(0) * 1000 < crate::clock::now_ms() {
        return Err("the answer is too old".into());
    }
    if !crate::outside::same(&text(&claims["nonce"]), nonce) {
        return Err("the answer does not belong to this sign-in".into());
    }
    let email = claims["email"].as_str().unwrap_or("").trim().to_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err("the sign-in service did not say your email address".into());
    }
    if claims["email_verified"] == false || claims["email_verified"] == "false" {
        return Err("your email address is not confirmed with the sign-in service".into());
    }
    Ok((email.clone(), claims["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(&email).to_string()))
}

/// Who an email is here: a person on the list with that email, or anyone from the owner's domain.
pub fn person_for(email: &str) -> Result<String, String> {
    let c = config();
    if let Some(p) = crate::people::list().iter().find(|p| text(&p["email"]).eq_ignore_ascii_case(email) && p["email"].is_string()) {
        return Ok(text(&p["name"]));
    }
    let domain = text(&c["domain"]);
    if c["domain"].is_string() && !domain.is_empty() && email.rsplit_once('@').map(|(_, d)| d == domain).unwrap_or(false) {
        crate::people::add_with(email, c["role"].as_str().unwrap_or("viewer"), email, false)?;
        return Ok(email.to_string());
    }
    Err(format!("{email} is not on this Joy Flow's list of people. Ask the owner to add you."))
}

/// The browser came back with a code: find out who it is and give them a session key.
pub fn finish(query: &HashMap<String, String>) -> Result<(String, String), String> {
    if let Some(e) = query.get("error") {
        return Err(format!("The sign-in service said: {}", query.get("error_description").unwrap_or(e)));
    }
    let state = query.get("state").cloned().unwrap_or_default();
    let now = crate::clock::now_ms();
    let waiting = {
        let mut w = WAITING.lock().unwrap();
        let i = w.iter().position(|x| crate::outside::same(&x.0, &state) && now - x.3 < 600_000).ok_or("This sign-in was not started here, or took too long. Try again.")?;
        w.remove(i)
    };
    let c = config();
    let issuer = text(&c["issuer"]);
    let found = find_out(&issuer)?;
    let at = text(&found["token_endpoint"]);
    let mut form = vec![("grant_type", "authorization_code".to_string()), ("code", query.get("code").cloned().unwrap_or_default()), ("redirect_uri", back()), ("client_id", text(&c["client_id"])), ("code_verifier", waiting.2)];
    if let Some(s) = c["client_secret"].as_str().filter(|s| !s.is_empty()) {
        form.push(("client_secret", s.to_string()));
    }
    let form: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let got: Value = crate::nodes::agent(&at, Duration::from_secs(20))?.post(&at).send_form(&form).map_err(|e| format!("the sign-in service refused the code: {e}"))?.into_string().map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
    let token = got["id_token"].as_str().ok_or("the sign-in service sent no identity")?;
    let claims: Value = token.split('.').nth(1).and_then(crate::expr::unb64).and_then(|b: Vec<u8>| serde_json::from_slice(&b).ok()).ok_or("the identity could not be read")?;
    let (email, _) = checked(&claims, &issuer, &text(&c["client_id"]), &waiting.1)?;
    let name = person_for(&email)?;
    Ok((name.clone(), session(&name)?))
}

/// A key that stands for a signed-in person for twelve hours. Only its fingerprint is kept.
pub fn session(name: &str) -> Result<String, String> {
    let key = format!("jfs_{}{}", crate::outside::key(), crate::outside::key());
    let f = store::home().join("sessions.json");
    let now = crate::clock::now_ms();
    let mut all: Vec<Value> = store::read_json(&f).and_then(|v| v.as_array().cloned()).unwrap_or_default();
    all.retain(|s| s["until"].as_i64().unwrap_or(0) > now);
    all.push(json!({"name": name, "key_sha256": crate::people::hash(&key), "until": now + SESSION_MS}));
    store::write_json(&f, &Value::Array(all))?;
    Ok(key)
}

/// The name a session key stands for, while it lasts.
pub fn session_of(key_hash: &str) -> Option<String> {
    let now = crate::clock::now_ms();
    let all = store::read_json(&store::home().join("sessions.json"))?;
    all.as_array()?.iter().find(|s| s["until"].as_i64().unwrap_or(0) > now && crate::outside::same(&text(&s["key_sha256"]), key_hash)).map(|s| text(&s["name"]))
}
