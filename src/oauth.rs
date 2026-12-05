//! One-click sign-in (OAuth 2 with PKCE) for Google, Microsoft, Slack, GitHub and X.
//!
//! The person makes an app once at the service (its client id, and secret when the service
//! needs one); Joy Flow keeps those sealed with the other sign-ins. "Sign in" then opens the
//! service's own page in the browser, which sends the browser back to this computer
//! (http://127.0.0.1:<port>/oauth/callback). Joy Flow swaps the code for tokens and saves a
//! connection that refreshes itself. Nothing passes through any server of ours.
use crate::creds;
use crate::expr::{b64, text, url_encode};
use crate::store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// The port the editor listens on (for the address the service sends the browser back to).
pub static PORT: AtomicU16 = AtomicU16::new(5670);

pub struct Provider {
    pub id: &'static str,
    pub label: &'static str,
    pub auth_url: &'static str,
    pub token_url: &'static str,
    pub scope: &'static str,
    /// Extra settings on the sign-in page address.
    pub extra: &'static str,
    /// The token address wants the app's id and secret as Basic auth (X does).
    pub basic: bool,
    /// Scopes go in this setting (Slack's user scopes go elsewhere; bot scopes are `scope`).
    pub scope_sep: &'static str,
    /// Where to make the app, and what to put as its callback address.
    pub setup: &'static str,
    /// A call that shows who signed in, to name the connection and test it.
    pub whoami: &'static str,
    /// localhost or 127.0.0.1 in the callback address (each service accepts one of them).
    pub host: &'static str,
    pub secret_needed: bool,
}

pub const PROVIDERS: &[Provider] = &[
    Provider { id: "google", label: "Google (Gmail, Sheets, Calendar, Drive)", auth_url: "https://accounts.google.com/o/oauth2/v2/auth", token_url: "https://oauth2.googleapis.com/token",
        scope: "openid email https://www.googleapis.com/auth/spreadsheets https://www.googleapis.com/auth/calendar https://www.googleapis.com/auth/gmail.send https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/documents",
        extra: "access_type=offline&prompt=consent", basic: false, scope_sep: " ",
        setup: "Google Cloud console > APIs & Services > Credentials > Create credentials > OAuth client ID > Desktop app. Turn on the APIs you want (Sheets, Calendar, Gmail, Drive, Docs) under Library.",
        whoami: "https://openidconnect.googleapis.com/v1/userinfo", host: "127.0.0.1", secret_needed: true },
    Provider { id: "microsoft", label: "Microsoft (Outlook, Teams, OneDrive, Excel)", auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize", token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
        scope: "offline_access User.Read Mail.Send Mail.Read Calendars.ReadWrite Files.ReadWrite ChannelMessage.Send",
        extra: "prompt=select_account", basic: false, scope_sep: " ",
        setup: "Azure portal > App registrations > New registration. Under Authentication add a 'Mobile and desktop' platform with the callback address below, and turn on 'Allow public client flows'. No secret is needed.",
        whoami: "https://graph.microsoft.com/v1.0/me", host: "localhost", secret_needed: false },
    Provider { id: "slack", label: "Slack", auth_url: "https://slack.com/oauth/v2/authorize", token_url: "https://slack.com/api/oauth.v2.access",
        scope: "chat:write,channels:read,channels:history,users:read,files:write", extra: "", basic: false, scope_sep: ",",
        setup: "api.slack.com/apps > Create New App > OAuth & Permissions: add the callback address below as a Redirect URL. If Slack insists on https, install the app to your workspace there instead and save its Bot token as an API key.",
        whoami: "https://slack.com/api/auth.test", host: "localhost", secret_needed: true },
    Provider { id: "github", label: "GitHub", auth_url: "https://github.com/login/oauth/authorize", token_url: "https://github.com/login/oauth/access_token",
        scope: "repo read:user", extra: "", basic: false, scope_sep: " ",
        setup: "GitHub > Settings > Developer settings > OAuth Apps > New OAuth App. Put the callback address below as the Authorization callback URL.",
        whoami: "https://api.github.com/user", host: "127.0.0.1", secret_needed: true },
    Provider { id: "x", label: "X (Twitter)", auth_url: "https://x.com/i/oauth2/authorize", token_url: "https://api.x.com/2/oauth2/token",
        scope: "tweet.read tweet.write users.read offline.access", extra: "", basic: true, scope_sep: " ",
        setup: "developer.x.com > your app > User authentication settings: type 'Web App' (confidential), and the callback address below. Posting needs a paid X API plan.",
        whoami: "https://api.x.com/2/users/me", host: "127.0.0.1", secret_needed: true },
];

pub fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

pub fn callback(p: &Provider) -> String {
    format!("http://{}:{}/oauth/callback", p.host, PORT.load(Ordering::Relaxed))
}

struct Pending {
    provider: &'static str,
    name: String,
    verifier: String,
    client_id: String,
    client_secret: String,
    scope: String,
    token_url: String,
    started: i64,
    done: Option<Result<String, String>>,
}

fn pending() -> &'static Mutex<HashMap<String, Pending>> {
    static P: std::sync::OnceLock<Mutex<HashMap<String, Pending>>> = std::sync::OnceLock::new();
    P.get_or_init(Default::default)
}

fn random(n: usize) -> String {
    let mut b = Vec::new();
    while b.len() < n {
        b.extend_from_slice(&store::random_u64().to_le_bytes());
    }
    b.truncate(n);
    url_safe(&b)
}

fn url_safe(b: &[u8]) -> String {
    b64(b).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string()
}

/// PKCE: the challenge for a verifier (S256).
pub fn challenge(verifier: &str) -> String {
    url_safe(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref())
}

fn app_name(id: &str) -> String {
    format!("oauth app: {id}")
}

/// What the editor shows: each service, whether its app is saved, and the callback address.
pub fn list() -> Value {
    Value::Array(PROVIDERS.iter().map(|p| {
        let saved = creds::get(&app_name(p.id)).ok().map(|(_, d)| text(&d["client_id"]));
        json!({"id": p.id, "label": p.label, "callback": callback(p), "setup": p.setup, "scope": p.scope, "secret_needed": p.secret_needed, "app_saved": saved.is_some(), "client_id": saved.unwrap_or_default()})
    }).collect())
}

/// Starts a sign-in: gives the service's page address to open.
pub fn start(body: &Value) -> Result<Value, String> {
    let p = provider(&text(&body["provider"])).ok_or("pick Google, Microsoft, Slack, GitHub or X")?;
    let s = |k: &str| text(&body[k]).trim().to_string();
    // The app's id and secret: given now (and kept), or kept from last time.
    let (mut client_id, mut client_secret) = (s("client_id"), s("client_secret"));
    if let Ok((_, d)) = creds::get(&app_name(p.id)) {
        if client_id.is_empty() {
            client_id = text(&d["client_id"]);
        }
        if client_secret.is_empty() && client_id == text(&d["client_id"]) {
            client_secret = text(&d["client_secret"]);
        }
    }
    if client_id.is_empty() {
        return Err(format!("first make an app at {} and paste its client id", p.label));
    }
    if p.secret_needed && client_secret.is_empty() {
        return Err(format!("{} needs the app's client secret too", p.label));
    }
    creds::save(&app_name(p.id), "oauth-app", &json!({"client_id": client_id, "client_secret": client_secret}))?;
    let scope = if s("scope").is_empty() { p.scope.to_string() } else { s("scope") };
    let name = if s("name").is_empty() { p.label.split(" (").next().unwrap_or(p.id).to_string() } else { s("name") };
    let state = random(24);
    let verifier = random(48);
    let mut url = format!("{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={state}&code_challenge={}&code_challenge_method=S256",
        p.auth_url, url_encode(&client_id), url_encode(&callback(p)), url_encode(&scope.split([' ', ',']).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(p.scope_sep)), challenge(&verifier));
    if !p.extra.is_empty() {
        url = format!("{url}&{}", p.extra);
    }
    let now = crate::clock::now_ms();
    let mut all = pending().lock().unwrap();
    all.retain(|_, x| now - x.started < 15 * 60_000);
    // Tests point the token address at a stand-in service.
    let token_url = if cfg!(test) && body["token_url"].is_string() { text(&body["token_url"]) } else { p.token_url.to_string() };
    all.insert(state.clone(), Pending { provider: p.id, name, verifier, client_id, client_secret, scope, token_url, started: now, done: None });
    Ok(json!({"url": url, "state": state, "callback": callback(p)}))
}

/// Where a sign-in is: waiting, done (with the connection's name), or failed.
pub fn status(state: &str) -> Value {
    match pending().lock().unwrap().get(state) {
        None => json!({"status": "unknown"}),
        Some(Pending { done: None, .. }) => json!({"status": "waiting"}),
        Some(Pending { done: Some(Ok(name)), .. }) => json!({"status": "done", "name": name}),
        Some(Pending { done: Some(Err(e)), .. }) => json!({"status": "failed", "error": e}),
    }
}

/// The service sent the browser back: swap the code for tokens and save the connection.
/// Gives the page to show in the browser.
pub fn finish(query: &HashMap<String, String>) -> (u16, String) {
    let state = query.get("state").cloned().unwrap_or_default();
    let taken = pending().lock().unwrap().get(&state).map(|p| (p.provider, p.name.clone(), p.verifier.clone(), p.client_id.clone(), p.client_secret.clone(), p.scope.clone(), p.token_url.clone()));
    let Some((pid, name, verifier, client_id, client_secret, scope, token_url)) = taken else {
        return (400, page("This sign-in has expired", "Start it again from Joy Flow's Connections."));
    };
    let result = match query.get("code") {
        None => Err(format!("{} said: {}", pid, query.get("error_description").or(query.get("error")).cloned().unwrap_or_else(|| "no code came back".into()))),
        Some(code) => exchange(provider(pid).unwrap(), &token_url, code, &verifier, &client_id, &client_secret, &scope, &name),
    };
    let shown = match &result {
        Ok(n) => (200, page("Signed in", &format!("Joy Flow saved the connection '{}'. You can close this tab.", esc(n)))),
        Err(e) => (400, page("Sign-in failed", &esc(e))),
    };
    if let Some(p) = pending().lock().unwrap().get_mut(&state) {
        p.done = Some(result);
    }
    shown
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn page(title: &str, body: &str) -> String {
    format!("<!doctype html><meta charset=utf-8><title>Joy Flow: {title}</title><body style=\"font:16px system-ui;background:#0f1218;color:#e8ecf3;display:grid;place-items:center;height:90vh\"><div style=\"max-width:520px\"><h2>{title}</h2><p>{body}</p></div>")
}

/// The token address's answer: form-encoded for some (GitHub without Accept), JSON for most.
pub fn token_answer(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        let mut o = serde_json::Map::new();
        for pair in body.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                o.insert(k.to_string(), json!(crate::expr::url_decode(v)));
            }
        }
        Value::Object(o)
    })
}

#[allow(clippy::too_many_arguments)]
fn exchange(p: &Provider, token_url: &str, code: &str, verifier: &str, client_id: &str, client_secret: &str, scope: &str, name: &str) -> Result<String, String> {
    let mut form = vec![("grant_type", "authorization_code".to_string()), ("code", code.to_string()), ("redirect_uri", callback(p)), ("code_verifier", verifier.to_string()), ("client_id", client_id.to_string())];
    if !client_secret.is_empty() && !p.basic {
        form.push(("client_secret", client_secret.to_string()));
    }
    let body = form.iter().map(|(k, v)| format!("{k}={}", url_encode(v))).collect::<Vec<_>>().join("&");
    let mut req = crate::nodes::agent(token_url, Duration::from_secs(30))?.post(token_url).set("Content-Type", "application/x-www-form-urlencoded").set("Accept", "application/json");
    if p.basic {
        req = req.set("Authorization", &format!("Basic {}", b64(format!("{client_id}:{client_secret}").as_bytes())));
    }
    let text_back = match req.send_string(&body) {
        Ok(r) => r.into_string().map_err(|e| e.to_string())?,
        Err(ureq::Error::Status(c, r)) => return Err(format!("{} refused the sign-in ({c}): {}", p.label, r.into_string().unwrap_or_default().chars().take(300).collect::<String>())),
        Err(e) => return Err(format!("can't reach {token_url}: {e}")),
    };
    let v = token_answer(&text_back);
    // Slack puts the bot token at the top and a person's token under authed_user.
    let access = v["access_token"].as_str().or(v["authed_user"]["access_token"].as_str()).unwrap_or("").to_string();
    if access.is_empty() {
        return Err(format!("{} gave no token: {}", p.label, v["error_description"].as_str().or(v["error"].as_str()).unwrap_or("no reason given")));
    }
    let refresh = v["refresh_token"].as_str().unwrap_or("").to_string();
    let who = whoami(p, &access);
    let name = if name.trim().is_empty() { p.id.to_string() } else { name.trim().to_string() };
    if refresh.is_empty() {
        // Tokens that don't run out (Slack bots, GitHub apps): an API key connection.
        creds::save(&name, "bearer", &json!({"token": access, "signed_in_as": who, "service": p.id}))?;
    } else {
        let mut d = json!({"token_url": token_url, "client_id": client_id, "client_secret": client_secret, "refresh_token": refresh, "scope": scope, "base_url": "", "signed_in_as": who, "service": p.id});
        if p.basic {
            d["auth_style"] = json!("basic");
        }
        creds::save(&name, "oauth2", &d)?;
        creds::keep_token(&name, &access, v["expires_in"].as_i64().unwrap_or(3600));
    }
    Ok(name)
}

/// Who signed in (an email, a user name), shown beside the connection.
fn whoami(p: &Provider, token: &str) -> String {
    let get = || -> Option<Value> {
        let r = crate::nodes::agent(p.whoami, Duration::from_secs(15)).ok()?.get(p.whoami).set("Authorization", &format!("Bearer {token}")).set("Accept", "application/json").set("User-Agent", "joyflow").call().ok()?;
        serde_json::from_str(&r.into_string().ok()?).ok()
    };
    let v = get().unwrap_or(Value::Null);
    for k in ["email", "userPrincipalName", "login", "user", "username", "mail"] {
        if let Some(s) = v[k].as_str().or(v["data"][k].as_str()) {
            return s.to_string();
        }
    }
    String::new()
}
