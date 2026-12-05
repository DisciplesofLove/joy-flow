//! Saved sign-ins (API keys, passwords) for steps to use. They are sealed on disk with
//! ChaCha20-Poly1305 under a key in secret.key (owner-only). The editor and the API can
//! list names and kinds, never the secret values; run history has them blanked out.
use crate::expr::{b64, unb64};
use crate::store;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use serde_json::{json, Value};
use std::fs;

fn key() -> Result<LessSafeKey, String> {
    let path = store::home().join("secret.key");
    let bytes = match fs::read(&path) {
        Ok(b) if b.len() == 32 => b,
        _ => {
            let mut k = Vec::new();
            for _ in 0..4 {
                k.extend_from_slice(&store::random_u64().to_le_bytes());
            }
            store::write_whole(&path, &k)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).ok();
            }
            k
        }
    };
    Ok(LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &bytes).map_err(|_| "bad key")?))
}

fn seal(v: &Value) -> Result<String, String> {
    let mut nonce = [0u8; 12];
    nonce[..8].copy_from_slice(&store::random_u64().to_le_bytes());
    nonce[8..].copy_from_slice(&store::random_u64().to_le_bytes()[..4]);
    let mut data = v.to_string().into_bytes();
    key()?.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data).map_err(|_| "can't seal")?;
    let mut out = nonce.to_vec();
    out.extend(data);
    Ok(b64(&out))
}

fn open(s: &str) -> Result<Value, String> {
    let mut raw = unb64(s).filter(|r| r.len() > 28).ok_or("the saved sign-in is damaged")?;
    let nonce: [u8; 12] = raw[..12].try_into().unwrap();
    let plain = key()?.open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut raw[12..]).map_err(|_| "the saved sign-in can't be opened (the key file changed)")?;
    serde_json::from_slice(plain).map_err(|e| e.to_string())
}

fn all() -> Value {
    store::read_json(&store::home().join("credentials.json")).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}

/// Fields that are secrets: never listed, blanked from run history.
pub const SECRET: [&str; 7] = ["token", "password", "value", "client_secret", "refresh_token", "env", "secret_key"];

/// Kinds of connection and the fields each has.
pub fn kinds() -> Value {
    json!([
        {"kind": "bearer", "label": "API key (Bearer token)", "fields": ["token"]},
        {"kind": "basic", "label": "User name and password", "fields": ["user", "password"]},
        {"kind": "header", "label": "Custom header", "fields": ["name", "value"]},
        {"kind": "query", "label": "Key in the address (?name=value)", "fields": ["name", "value"]},
        {"kind": "api", "label": "A web service (API): address + sign-in", "fields": ["base_url", "auth", "name", "user", "token", "headers"],
         "help": "base_url: where the service lives, e.g. https://api.example.com/v1 (steps can then use short addresses like /orders). auth: bearer, basic, header, query or none. token: the key or password. name: the header or query name (for header/query). headers: extra headers as JSON, optional."},
        {"kind": "oauth2", "label": "OAuth 2 (Google, Microsoft, GitHub, Slack...)", "fields": ["token_url", "client_id", "client_secret", "refresh_token", "scope", "base_url"],
         "help": "With a refresh_token Joy Flow keeps a fresh access token by itself. Without one it signs in as the app itself (client credentials)."},
        {"kind": "ai", "label": "An AI service (OpenAI-style address)", "fields": ["url", "model", "token"],
         "help": "For example another computer running Joy Engine or Ollama, or a cloud model. Text sent to it leaves this computer."},
        {"kind": "mcp", "label": "MCP tool server: a program on this computer", "fields": ["program", "args", "env"],
         "help": "args: one per line. env: NAME=value lines (kept secret)."},
        {"kind": "mcp-web", "label": "MCP tool server: a web address", "fields": ["url", "token", "headers"],
         "help": "The server's MCP address (Streamable HTTP). token: optional Bearer key. headers: extra headers as JSON, optional."},
        {"kind": "email", "label": "Email account (send and read)", "fields": ["user", "password", "from", "smtp_host", "smtp_port", "imap_host", "imap_port"],
         "help": "smtp_port 465 (or 587) sends; imap_port 993 reads. For Gmail and similar, the password is an app password. from: the address mail is sent as (empty = the user name)."},
        {"kind": "s3", "label": "S3-style storage (AWS S3, MinIO, Backblaze, R2...)", "fields": ["endpoint", "region", "bucket", "access_key", "secret_key"],
         "help": "endpoint: e.g. https://s3.us-east-1.amazonaws.com or your MinIO address."},
        {"kind": "postgres", "label": "PostgreSQL database", "fields": ["host", "port", "database", "user", "password", "tls"],
         "help": "port is usually 5432. tls: yes to encrypt the connection (needed by most hosted databases), no for a database on this computer."},
        {"kind": "joyflow", "label": "Another computer running Joy Flow", "fields": ["url", "token"],
         "help": "url: that computer's address, e.g. http://192.168.1.20:5670. token: the pairing key shown in its Settings."},
        {"kind": "secret", "label": "Secret (a value steps read as {{ $secret.NAME }})", "fields": ["value"],
         "help": "The name you save it under is the NAME. With JoyCreate open, secrets in its Vault that agents may use can be read the same way without copying them here."},
        {"kind": "other", "label": "Other (your own fields)", "fields": []}
    ])
}

/// Names, kinds and the fields that aren't secret.
pub fn list() -> Value {
    Value::Array(all().as_object().unwrap().iter().map(|(name, c)| json!({"name": name, "kind": c["kind"], "fields": c["fields"], "shown": c["shown"], "updated": c["updated"]})).collect())
}

pub fn save(name: &str, kind: &str, data: &Value) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err("give the sign-in a name".into());
    }
    if !data.is_object() {
        return Err("a sign-in needs its fields".into());
    }
    let mut a = all();
    // An empty secret field on a connection that already exists keeps the old secret.
    let mut data = data.clone();
    if let Ok((_, old)) = get(name) {
        for key in SECRET {
            if data.get(key).map(|v| v.as_str() == Some("")).unwrap_or(false) && old[key].as_str().map(|o| !o.is_empty()).unwrap_or(false) {
                data[key] = old[key].clone();
            }
        }
    }
    let shown: serde_json::Map<String, Value> = data.as_object().unwrap().iter().filter(|(k, _)| !SECRET.contains(&k.as_str()) && kind != "other").map(|(k, v)| (k.clone(), v.clone())).collect();
    a[name] = json!({"kind": kind, "fields": data.as_object().unwrap().keys().collect::<Vec<_>>(), "shown": shown, "sealed": seal(&data)?, "updated": crate::clock::iso(crate::clock::now_ms())});
    store::write_json(&store::home().join("credentials.json"), &a)
}

pub fn delete(name: &str) -> bool {
    let mut a = all();
    let had = a.as_object_mut().unwrap().remove(name).is_some();
    had && store::write_json(&store::home().join("credentials.json"), &a).is_ok()
}

/// (kind, secret fields) for a step that is running.
pub fn get(name: &str) -> Result<(String, Value), String> {
    let a = all();
    let c = a.get(name).ok_or_else(|| format!("there is no saved sign-in called '{name}'"))?;
    Ok((c["kind"].as_str().unwrap_or("other").to_string(), open(c["sealed"].as_str().unwrap_or(""))?))
}

/// What a connection adds to a web request.
#[derive(Default, Clone, Debug)]
pub struct Auth {
    pub kind: String,
    pub base_url: String,
    pub headers: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    /// Values to blank out of the run history.
    pub secrets: Vec<String>,
    pub data: Value,
}

fn tokens() -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, i64)>> {
    static T: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (String, i64)>>> = std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

/// An OAuth 2 access token: the one in hand while it is fresh, else a new one from the
/// token address (refresh token if there is one, else client credentials).
fn oauth_token(name: &str, d: &Value) -> Result<String, String> {
    let now = crate::clock::now_ms();
    if let Some((t, until)) = tokens().lock().unwrap().get(name) {
        if *until > now + 30_000 {
            return Ok(t.clone());
        }
    }
    let s = |k: &str| d[k].as_str().unwrap_or("").trim().to_string();
    let url = s("token_url");
    if !url.starts_with("http") {
        return Err(format!("the connection '{name}' has no token address"));
    }
    let mut form: Vec<(&str, String)> = vec![("client_id", s("client_id")), ("client_secret", s("client_secret"))];
    if s("refresh_token").is_empty() {
        form.push(("grant_type", "client_credentials".into()));
    } else {
        form.push(("grant_type", "refresh_token".into()));
        form.push(("refresh_token", s("refresh_token")));
    }
    if !s("scope").is_empty() {
        form.push(("scope", s("scope")));
    }
    // Some services (X) want the app's id and secret as Basic auth, not in the form.
    let basic = s("auth_style") == "basic";
    if basic {
        form.retain(|(k, _)| *k != "client_secret");
    }
    let body = form.iter().map(|(k, v)| format!("{k}={}", crate::expr::url_encode(v))).collect::<Vec<_>>().join("&");
    let mut req = crate::nodes::agent(&url, std::time::Duration::from_secs(30))?.post(&url).set("Content-Type", "application/x-www-form-urlencoded").set("Accept", "application/json");
    if basic {
        req = req.set("Authorization", &format!("Basic {}", b64(format!("{}:{}", s("client_id"), s("client_secret")).as_bytes())));
    }
    let resp = req.send_string(&body);
    let text = match resp {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(code, r)) => return Err(format!("'{name}' could not sign in ({code}): {}", r.into_string().unwrap_or_default().chars().take(300).collect::<String>())),
        Err(e) => return Err(format!("'{name}' could not reach {url}: {e}")),
    };
    let v: Value = serde_json::from_str(&text).map_err(|_| format!("'{name}': the sign-in answer can't be read"))?;
    let token = v["access_token"].as_str().ok_or_else(|| format!("'{name}': the sign-in answer has no access token"))?.to_string();
    let life = v["expires_in"].as_i64().unwrap_or(3600);
    tokens().lock().unwrap().insert(name.to_string(), (token.clone(), now + life * 1000));
    // Some services hand out a new refresh token each time: keep it.
    if let Some(new) = v["refresh_token"].as_str().filter(|n| !n.is_empty() && *n != s("refresh_token")) {
        let mut d2 = d.clone();
        d2["refresh_token"] = json!(new);
        let _ = save(name, "oauth2", &d2);
    }
    Ok(token)
}

/// Keeps a fresh access token in hand (just signed in), so the first run doesn't refresh.
pub fn keep_token(name: &str, token: &str, life_secs: i64) {
    tokens().lock().unwrap().insert(name.to_string(), (token.to_string(), crate::clock::now_ms() + life_secs * 1000));
}

/// Works out what a saved connection adds to a request (signing in first if it must).
pub fn auth(name: &str) -> Result<Auth, String> {
    let (kind, d) = get(name)?;
    let s = |k: &str| d[k].as_str().unwrap_or("").trim().to_string();
    let mut a = Auth { kind: kind.clone(), base_url: s("base_url").trim_end_matches('/').to_string(), ..Default::default() };
    for key in SECRET {
        if let Some(v) = d[key].as_str().filter(|v| v.len() >= 4) {
            a.secrets.push(v.to_string());
        }
    }
    let how = match kind.as_str() {
        "api" => s("auth").to_lowercase(),
        "ai" | "mcp-web" => if s("token").is_empty() { "none".into() } else { "bearer".into() },
        k => k.to_string(),
    };
    let secret = || if s("token").is_empty() { if s("value").is_empty() { s("password") } else { s("value") } } else { s("token") };
    match how.as_str() {
        "bearer" => a.headers.push(("Authorization".into(), format!("Bearer {}", secret()))),
        "basic" => {
            let basic = b64(format!("{}:{}", s("user"), if s("password").is_empty() { s("token") } else { s("password") }).as_bytes());
            a.secrets.push(basic.clone());
            a.headers.push(("Authorization".into(), format!("Basic {basic}")))
        }
        "header" => a.headers.push((s("name"), secret())),
        "query" => a.query.push((s("name"), secret())),
        "oauth2" => {
            let t = oauth_token(name, &d)?;
            a.secrets.push(t.clone());
            a.headers.push(("Authorization".into(), format!("Bearer {t}")));
        }
        _ => {}
    }
    let extra = match &d["headers"] {
        Value::String(t) if !t.trim().is_empty() => serde_json::from_str::<Value>(t).map_err(|_| format!("the extra headers of '{name}' are not valid JSON"))?,
        o => o.clone(),
    };
    for (k, v) in extra.as_object().into_iter().flatten() {
        a.headers.push((k.clone(), crate::expr::text(v)));
    }
    a.headers.retain(|(k, _)| !k.trim().is_empty());
    a.data = d;
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sealed_on_disk_and_listed_without_secrets() {
        let _g = crate::test_home("creds");
        save("My API", "bearer", &json!({"token": "sk-very-secret-123"})).unwrap();
        let disk = fs::read_to_string(store::home().join("credentials.json")).unwrap();
        assert!(!disk.contains("sk-very-secret"));
        assert!(!list().to_string().contains("sk-very-secret"));
        assert_eq!(list()[0]["fields"], json!(["token"]));
        let (kind, data) = get("My API").unwrap();
        assert_eq!((kind.as_str(), data["token"].as_str().unwrap()), ("bearer", "sk-very-secret-123"));
        // A changed key file can't open it.
        fs::write(store::home().join("secret.key"), [7u8; 32]).unwrap();
        assert!(get("My API").is_err());
        assert!(delete("My API") && !delete("My API"));
    }
}
