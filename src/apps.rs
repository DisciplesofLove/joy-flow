//! Steps that talk to the outside: reading web pages and news feeds, S3-style storage, Git,
//! and "Use an app" (ready-made calls to well-known services' web APIs).
use crate::engine::{Exec, Items, Ports};
use crate::expr::{self, text};
use crate::nodes::{self, Ctx};
use crate::store;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

// ---- web pages as text ----

fn entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[..rest.len().min(12)].find(';');
        let code = end.map(|e| &rest[1..e]).unwrap_or("");
        let ch = match code {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            c if c.starts_with("#x") || c.starts_with("#X") => u32::from_str_radix(&c[2..], 16).ok().and_then(char::from_u32),
            c if c.starts_with('#') => c[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The readable text of a piece of HTML.
pub fn html_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            // Scripts, styles and comments are left out whole.
            let skip = ["<script", "<style", "<!--", "<noscript", "<svg", "<head"].iter().find(|t| lower[i..].starts_with(**t)).map(|t| match *t {
                "<!--" => "-->".to_string(),
                t => format!("</{}", &t[1..]),
            });
            if let Some(end) = skip {
                match lower[i..].find(&end) {
                    Some(e) => {
                        i += e + end.len();
                        i += lower[i..].find('>').map(|g| g + 1).unwrap_or(0).min(if end == "-->" { 0 } else { usize::MAX });
                    }
                    None => break,
                }
                continue;
            }
            let close = match lower[i..].find('>') {
                Some(c) => i + c,
                None => break,
            };
            let tag: String = lower[i + 1..close].trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            if matches!(tag.as_str(), "p" | "div" | "br" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "section" | "article" | "table" | "ul" | "ol" | "blockquote" | "pre" | "title") {
                out.push('\n');
            } else {
                out.push(' ');
            }
            i = close + 1;
        } else {
            let next = html[i..].find('<').map(|n| i + n).unwrap_or(b.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let out = entities(&out);
    let mut clean = String::new();
    for line in out.lines() {
        let l = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !l.is_empty() {
            clean.push_str(&l);
            clean.push('\n');
        }
    }
    clean.trim().to_string()
}

fn between<'a>(s: &'a str, lower: &str, open: &str, close: &str) -> Option<&'a str> {
    let a = lower.find(open)?;
    let start = a + lower[a..].find('>')? + 1;
    let end = start + lower[start..].find(close)?;
    Some(&s[start..end])
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    loop {
        let at = from + lower[from..].find(name)?;
        let after = lower[at + name.len()..].trim_start();
        let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        if before_ok && after.starts_with('=') {
            let v = tag[tag.len() - after.len() + 1..].trim_start();
            let q = v.chars().next()?;
            return Some(entities(if q == '"' || q == '\'' { v[1..].split(q).next()? } else { v.split(|c: char| c.is_whitespace() || c == '>').next()? }));
        }
        from = at + name.len();
    }
}

fn absolute(base: &str, link: &str) -> String {
    if link.starts_with("http://") || link.starts_with("https://") {
        return link.to_string();
    }
    let origin_end = base.find("://").map(|i| base[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(base.len())).unwrap_or(base.len());
    if let Some(rest) = link.strip_prefix("//") {
        return format!("{}//{rest}", base.split("//").next().unwrap_or("https:"));
    }
    if link.starts_with('/') {
        return format!("{}{link}", &base[..origin_end]);
    }
    let dir = base[..base.find(['?', '#']).unwrap_or(base.len())].rfind('/').filter(|i| *i >= origin_end).map(|i| &base[..=i]).map(String::from).unwrap_or_else(|| format!("{}/", &base[..origin_end]));
    format!("{dir}{link}")
}

/// A GET that follows the rules of a run (permissions) and gives the body as text.
pub fn get(url: &str, exec: &Exec, headers: &[(String, String)]) -> Result<(u16, String), String> {
    crate::perms::net(exec, url)?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("'{url}' is not a web address"));
    }
    let mut req = nodes::agent(url, Duration::from_secs(60))?.get(url).set("User-Agent", "Joy-Flow");
    for (k, v) in headers {
        req = req.set(k, v);
    }
    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => return Ok((code, r.into_string().unwrap_or_default())),
        Err(e) => return Err(format!("can't reach {url}: {e}")),
    };
    let status = resp.status();
    let mut bytes = Vec::new();
    resp.into_reader().take(16 << 20).read_to_end(&mut bytes).map_err(|e| format!("{url}: the answer broke off: {e}"))?;
    Ok((status, String::from_utf8_lossy(&bytes).to_string()))
}

/// A page as {title, text, links}.
pub fn page(url: &str, exec: &Exec) -> Result<Value, String> {
    let (status, html) = get(url, exec, &[])?;
    if status >= 400 {
        return Err(format!("{url} answered {status}"));
    }
    let lower = html.to_ascii_lowercase();
    let title = between(&html, &lower, "<title", "</title").map(|t| entities(t.trim())).unwrap_or_default();
    let mut links = Vec::new();
    let mut at = 0;
    while let Some(i) = lower[at..].find("<a ") {
        let start = at + i;
        let Some(close) = lower[start..].find('>') else { break };
        let tag = &html[start..start + close];
        let end = lower[start..].find("</a").map(|e| start + e).unwrap_or(start + close);
        if let Some(href) = attr(tag, "href").filter(|h| !h.starts_with('#') && !h.starts_with("javascript:") && !h.starts_with("mailto:")) {
            let label = html_text(&html[start + close + 1..end.max(start + close + 1)]);
            if links.len() < 300 {
                links.push(json!({"text": label.chars().take(120).collect::<String>(), "url": absolute(url, &href)}));
            }
        }
        at = start + close;
    }
    Ok(json!({"url": url, "title": title, "text": html_text(&html), "links": links}))
}

pub fn fetch_text(url: &str, exec: &Exec) -> Result<String, String> {
    let p = page(url, exec)?;
    Ok(format!("{}\n\n{}", text(&p["title"]), text(&p["text"])))
}

// ---- news feeds ----

/// The entries of an RSS or Atom feed.
pub fn feed(xml: &str) -> Vec<Value> {
    let lower = xml.to_ascii_lowercase();
    let (open, close) = if lower.contains("<entry") { ("<entry", "</entry>") } else { ("<item", "</item>") };
    let cdata = |s: &str| entities(s.trim().trim_start_matches("<![CDATA[").trim_end_matches("]]>").trim());
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = lower[at..].find(open) {
        let start = at + i;
        let Some(e) = lower[start..].find(close) else { break };
        let (block, lblock) = (&xml[start..start + e], &lower[start..start + e]);
        let field = |names: &[&str]| names.iter().find_map(|n| between(block, lblock, &format!("<{n}"), &format!("</{n}")).map(cdata)).unwrap_or_default();
        let mut link = field(&["link"]);
        if link.is_empty() {
            // Atom: <link href="..."/>
            let mut la = 0;
            while let Some(j) = lblock[la..].find("<link") {
                let s = la + j;
                let c = lblock[s..].find('>').map(|c| s + c).unwrap_or(lblock.len());
                let tag = &block[s..c];
                if attr(tag, "rel").map(|r| r == "alternate").unwrap_or(true) {
                    link = attr(tag, "href").unwrap_or_default();
                    break;
                }
                la = c;
            }
        }
        let summary = field(&["description", "summary", "content:encoded", "content"]);
        let id = field(&["guid", "id"]);
        let date = field(&["pubdate", "published", "updated", "dc:date"]);
        out.push(json!({"title": html_text(&field(&["title"])), "link": link, "id": if id.is_empty() { link.clone() } else { id }, "date": date, "published": date, "summary": html_text(&summary).chars().take(2000).collect::<String>(), "author": html_text(&field(&["dc:creator", "author"]))}));
        at = start + e;
    }
    out
}

// ---- S3-style storage ----

fn sha256_hex(data: &[u8]) -> String {
    expr::hex(ring::digest::digest(&ring::digest::SHA256, data).as_ref())
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), data).as_ref().to_vec()
}

fn aws_encode(s: &str, slash: bool) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b'/' if !slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The Authorization header of an AWS Signature Version 4 request. `headers` are the
/// headers that are signed (lower-case names), `path` is not yet encoded.
#[allow(clippy::too_many_arguments)]
pub fn sigv4(method: &str, path: &str, query: &[(String, String)], headers: &[(String, String)], payload_hash: &str, access: &str, secret: &str, region: &str, amz_date: &str) -> String {
    let mut q: Vec<(String, String)> = query.iter().map(|(k, v)| (aws_encode(k, true), aws_encode(v, true))).collect();
    q.sort();
    let mut h: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_lowercase(), v.trim().to_string())).collect();
    h.sort();
    let signed = h.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let canonical = format!("{method}\n{}\n{}\n{}\n{signed}\n{payload_hash}", aws_encode(path, false), q.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&"), h.iter().map(|(k, v)| format!("{k}:{v}\n")).collect::<String>());
    let date = &amz_date[..8];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let to_sign = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(canonical.as_bytes()));
    let key = hmac(&hmac(&hmac(&hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes()), region.as_bytes()), b"s3"), b"aws4_request");
    format!("AWS4-HMAC-SHA256 Credential={access}/{scope},SignedHeaders={signed},Signature={}", expr::hex(&hmac(&key, to_sign.as_bytes())))
}

fn s3(c: &mut Ctx) -> Result<Ports, String> {
    let auth = c.credential("credential")?.ok_or("pick a storage connection (kind: S3-style storage)")?;
    let d = |k: &str| text(&auth.data[k]).trim().to_string();
    let (endpoint, region, bucket, access, secret) = (d("endpoint").trim_end_matches('/').to_string(), if d("region").is_empty() { "us-east-1".to_string() } else { d("region") }, d("bucket"), d("access_key"), d("secret_key"));
    if endpoint.is_empty() || bucket.is_empty() {
        return Err("the storage connection needs an endpoint and a bucket".into());
    }
    let host = endpoint.split("://").nth(1).unwrap_or(&endpoint).to_string();
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        let what = c.text("do", i)?;
        let key = c.text("key", i)?;
        let key = key.trim_start_matches('/');
        let (method, path, query, body): (&str, String, Vec<(String, String)>, Vec<u8>) = match what.as_str() {
            "upload" => {
                let from = c.text("file", i)?;
                let body = if from.trim().is_empty() { c.text("content", i)?.into_bytes() } else { crate::perms::file(c.exec, &from, false).and_then(|_| std::fs::read(nodes::path(&from)).map_err(|e| format!("can't read {from}: {e}")))? };
                ("PUT", format!("/{bucket}/{key}"), vec![], body)
            }
            "download" => ("GET", format!("/{bucket}/{key}"), vec![], vec![]),
            "delete" => ("DELETE", format!("/{bucket}/{key}"), vec![], vec![]),
            _ => ("GET", format!("/{bucket}"), vec![("list-type".into(), "2".into()), ("prefix".into(), key.to_string())], vec![]),
        };
        let now = crate::clock::now_ms();
        let amz = crate::clock::format_utc(now, "%Y%m%dT%H%M%SZ");
        let hash = sha256_hex(&body);
        let headers = vec![("host".to_string(), host.clone()), ("x-amz-content-sha256".to_string(), hash.clone()), ("x-amz-date".to_string(), amz.clone())];
        let authz = sigv4(method, &path, &query, &headers, &hash, &access, &secret, &region, &amz);
        let mut url = format!("{endpoint}{}", aws_encode(&path, false));
        if !query.is_empty() {
            url += &format!("?{}", query.iter().map(|(k, v)| format!("{}={}", aws_encode(k, true), aws_encode(v, true))).collect::<Vec<_>>().join("&"));
        }
        crate::perms::net(c.exec, &url)?;
        let req = nodes::agent(&url, Duration::from_secs(300))?.request(method, &url).set("x-amz-content-sha256", &hash).set("x-amz-date", &amz).set("Authorization", &authz);
        let resp = match if body.is_empty() && method != "PUT" { req.call() } else { req.send_bytes(&body) } {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => return Err(format!("the storage answered {code}: {}", html_text(&r.into_string().unwrap_or_default()).chars().take(300).collect::<String>())),
            Err(e) => return Err(format!("can't reach the storage at {endpoint}: {e}")),
        };
        let mut bytes = Vec::new();
        resp.into_reader().take(256 << 20).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
        match what.as_str() {
            "upload" => {
                item["key"] = json!(key);
                item["bytes"] = json!(body.len());
            }
            "download" => {
                let to = c.text("file", i)?;
                item["key"] = json!(key);
                if !to.trim().is_empty() {
                    crate::perms::file(c.exec, &to, true)?;
                    store::write_whole(&nodes::path(&to), &bytes)?;
                    item["path"] = json!(nodes::path(&to).to_string_lossy());
                } else if let Ok(t) = String::from_utf8(bytes.clone()) {
                    item["content"] = json!(t);
                } else {
                    item["content_base64"] = json!(expr::b64(&bytes));
                }
            }
            "delete" => item["deleted"] = json!(key),
            _ => {
                let xml = String::from_utf8_lossy(&bytes).to_string();
                let lower = xml.to_ascii_lowercase();
                let mut at = 0;
                while let Some(j) = lower[at..].find("<contents>") {
                    let s = at + j;
                    let e = lower[s..].find("</contents>").map(|e| s + e).unwrap_or(xml.len());
                    let (b, lb) = (&xml[s..e], &lower[s..e]);
                    let f = |n: &str| between(b, lb, &format!("<{n}"), &format!("</{n}")).map(entities).unwrap_or_default();
                    out.push(json!({"key": f("key"), "size": f("size").parse::<u64>().unwrap_or(0), "changed": f("lastmodified")}));
                    at = e;
                }
                continue;
            }
        }
        out.push(item);
    }
    Ok(vec![("main".to_string(), out)])
}

// ---- Use an app ----

/// Ready-made calls. `{name}` in an address or body is a value the person fills in;
/// `{secret}` is the connection's key. Written from the services' public API descriptions.
fn builtin() -> &'static Value {
    static C: OnceLock<Value> = OnceLock::new();
    C.get_or_init(|| serde_json::from_str(include_str!("apps.json")).expect("apps.json is valid"))
}

fn own_dir() -> std::path::PathBuf {
    store::home().join("apps")
}

fn file_name(app: &str) -> String {
    let slug: String = app.trim().to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    format!("{}.json", slug.trim_matches('-'))
}

fn usable(a: &Value) -> bool {
    a["app"].as_str().map(|n| !n.trim().is_empty()).unwrap_or(false) && a["ops"].as_array().map(|o| !o.is_empty() && o.iter().all(|o| o["op"].is_string() && o["fields"].is_object())).unwrap_or(false)
}

/// The apps this computer added itself (from an API description or a tool server),
/// kept as files under `apps/`.
pub fn own() -> Vec<Value> {
    let mut out: Vec<Value> = std::fs::read_dir(own_dir()).into_iter().flatten().flatten().filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false)).filter_map(|e| store::read_json(&e.path())).filter(usable).filter(|a| !builtin().as_array().unwrap().iter().any(|b| b["app"] == a["app"])).collect();
    out.sort_by_key(|a| text(&a["app"]).to_lowercase());
    out
}

/// Every app: the ready-made ones, then this computer's own.
pub fn catalog() -> Value {
    let mut all = builtin().as_array().cloned().unwrap_or_default();
    all.extend(own());
    Value::Array(all)
}

pub fn find(app: &str) -> Option<Value> {
    builtin().as_array().unwrap().iter().find(|a| a["app"] == app).cloned().or_else(|| own().into_iter().find(|a| a["app"] == app))
}

/// Keeps an app of this computer's own. A ready-made app's name can't be taken.
pub fn save_own(app: &Value) -> Result<Value, String> {
    if !usable(app) {
        return Err("an app needs a name and at least one action".into());
    }
    let name = text(&app["app"]).trim().to_string();
    if builtin().as_array().unwrap().iter().any(|b| b["app"] == name.as_str()) {
        return Err(format!("there is already a ready-made app called {name}: give yours another name"));
    }
    let file = file_name(&name);
    if file == ".json" {
        return Err("the app's name needs a letter or a number".into());
    }
    let mut app = app.clone();
    app["app"] = json!(name);
    std::fs::create_dir_all(own_dir()).map_err(|e| format!("can't make the apps folder: {e}"))?;
    store::write_json(&own_dir().join(file), &app)?;
    Ok(summary(&app, true))
}

pub fn remove_own(name: &str) -> bool {
    let f = own_dir().join(file_name(name));
    f.starts_with(own_dir()) && std::fs::remove_file(f).is_ok()
}

fn summary(a: &Value, own: bool) -> Value {
    json!({"app": a["app"], "own": own, "actions": a["ops"].as_array().map(|o| o.len()).unwrap_or(0), "connection": a["connection"], "about": a["about"], "from": a["from"],
        "watch": a["ops"].as_array().into_iter().flatten().filter(|o| o["items"].is_string()).count()})
}

/// The list the editor's Apps window shows.
pub fn list() -> Value {
    let mut out: Vec<Value> = builtin().as_array().unwrap().iter().map(|a| summary(a, false)).collect();
    out.extend(own().iter().map(|a| summary(a, true)));
    Value::Array(out)
}

/// The settings of "Use an app" (or, with `watch`, of "When an app has something new"),
/// from the apps as they stand now.
pub fn params(watch: bool) -> Value {
    let all = catalog();
    let apps: Vec<&Value> = all.as_array().unwrap().iter().filter(|a| !watch || a["ops"].as_array().unwrap().iter().any(|o| o["items"].is_string())).collect();
    let ops = |a: &Value| a["ops"].as_array().unwrap().iter().filter(|o| !watch || o["items"].is_string()).cloned().collect::<Vec<_>>();
    let first = if watch { ("GitHub", "List open issues") } else { ("Slack", "Send a message") };
    let first_fields = find(first.0).and_then(|a| a["ops"].as_array().unwrap().iter().find(|o| o["op"] == first.1).map(|o| o["fields"].clone())).unwrap_or_else(|| json!({}));
    let rows = |f: &Value| json!(f.as_object().into_iter().flatten().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>());
    let mut p = vec![
        json!({"name": "app", "label": "App", "kind": "choice", "options": apps.iter().map(|a| a["app"].clone()).collect::<Vec<_>>(), "default": first.0}),
        json!({"name": "op", "label": if watch { "Look at" } else { "Action" }, "kind": "choice", "by": "app", "options_by": apps.iter().map(|a| (text(&a["app"]), json!(ops(a).iter().map(|o| o["op"].clone()).collect::<Vec<_>>()))).collect::<Map<String, Value>>(), "default": first.1}),
        json!({"name": "credential", "label": "Connection", "kind": "credential", "default": "", "help_by": apps.iter().map(|a| (text(&a["app"]), json!(format!("Needs: {}", text(&a["connection"]))))).collect::<Map<String, Value>>()}),
        json!({"name": "values", "label": "Details", "kind": "fields", "default": rows(&first_fields),
            "defaults_by": apps.iter().flat_map(|a| ops(a).into_iter().map(move |o| (format!("{}/{}", text(&a["app"]), text(&o["op"])), rows(&o["fields"])))).collect::<Map<String, Value>>(),
            "help_by": apps.iter().flat_map(|a| ops(a).into_iter().filter(|o| o["about"].is_string()).map(move |o| (format!("{}/{}", text(&a["app"]), text(&o["op"])), o["about"].clone()))).collect::<Map<String, Value>>()}),
    ];
    if watch {
        p.push(json!({"name": "id", "label": "What tells two entries apart", "kind": "text", "default": "id", "help": "The field that is different for every entry (id, key, url...). Entries not seen before start a run."}));
        p.push(json!({"name": "every", "label": "Look every (minutes)", "kind": "number", "default": 5}));
        p.push(json!({"name": "most", "label": "Most new entries per look", "kind": "number", "default": 50}));
    } else {
        p.push(json!({"name": "fail", "label": "Fail when the app refuses", "kind": "yes", "default": true}));
    }
    Value::Array(p)
}

/// Fills `{name}` places. A text that is exactly one place keeps the value's type.
fn place(v: &Value, values: &Map<String, Value>, in_url: bool) -> Value {
    match v {
        Value::String(s) => {
            if let Some(name) = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')).filter(|n| !n.contains(['{', '}', ' '])) {
                if let Some(val) = values.get(name) {
                    return if in_url { json!(text(val)) } else { val.clone() };
                }
            }
            let mut out = s.clone();
            for (k, val) in values {
                let t = text(val);
                out = out.replace(&format!("{{{k}}}"), &if in_url { expr::url_encode(&t) } else { t });
            }
            json!(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| place(x, values, in_url)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), place(x, values, in_url))).collect()),
        o => o.clone(),
    }
}

/// An email as Gmail's API takes it: the whole message, base64url.
pub fn mime(to: &str, subject: &str, body: &str) -> String {
    let subject = if subject.is_ascii() { subject.to_string() } else { format!("=?UTF-8?B?{}?=", expr::b64(subject.as_bytes())) };
    let msg = format!("To: {to}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}");
    expr::b64(msg.as_bytes()).replace('+', "-").replace('/', "_").trim_end_matches('=').to_string()
}

/// A value typed as text, as the kind the app's description asks for.
fn typed(v: &Value, ty: &str) -> Value {
    let Some(s) = v.as_str() else { return v.clone() };
    let t = s.trim();
    match ty {
        "integer" => t.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| v.clone()),
        "number" => t.parse::<f64>().map(|n| json!(n)).unwrap_or_else(|_| v.clone()),
        "boolean" => match t.to_lowercase().as_str() {
            "true" | "yes" | "1" => json!(true),
            "false" | "no" | "0" => json!(false),
            _ => v.clone(),
        },
        "array" | "object" => match serde_json::from_str::<Value>(t) {
            Ok(j) if j.is_array() || j.is_object() => j,
            _ if ty == "array" && !t.is_empty() => json!(t.split(',').map(|x| x.trim()).collect::<Vec<_>>()),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

fn empty(v: &Value) -> bool {
    v.is_null() || v.as_str().map(|s| s.trim().is_empty()).unwrap_or(false)
}

/// Takes out what was left empty, so an app is not sent blank settings.
fn prune(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, x)| (k, prune(x))).filter(|(_, x)| !empty(x) && !x.as_object().map(|m| m.is_empty()).unwrap_or(false)).collect()),
        o => o,
    }
}

pub struct Sent {
    pub status: u16,
    pub body: Value,
    pub raw: String,
    pub refused: bool,
}

/// One call to an app. `values` are the action's details by name; `allow` says whether
/// the workflow may reach an address (or run a tool server's program).
pub fn send(a: &Value, o: &Value, mut values: Map<String, Value>, cred: &Option<crate::creds::Auth>, allow: &dyn Fn(&str, bool) -> Result<(), String>) -> Result<Sent, String> {
    let app = text(&a["app"]);
    let drop = o["drop_empty"] == true;
    for (k, ty) in o["types"].as_object().into_iter().flatten() {
        if let Some(v) = values.get(k).cloned() {
            values.insert(k.clone(), typed(&v, ty.as_str().unwrap_or("")));
        }
    }
    // An app that is a tool server: the action is one of its tools.
    if let Some(server) = a["mcp"].as_str() {
        let auth = crate::creds::auth(server).map_err(|e| format!("{app}: its tool server connection '{server}' can't be used: {e}"))?;
        let target = nodes::mcp_target("mcp.call", &Value::Null, Some(&auth), &|_| Ok(String::new()), &|_| Ok(Value::Null))?;
        match &target {
            nodes::McpTarget::Program { program, .. } => allow(program, true)?,
            nodes::McpTarget::Web { url, .. } => allow(url, false)?,
        }
        let args = prune(Value::Object(values));
        let r = nodes::mcp(&target, o["tool"].as_str().unwrap_or(""), &args, Duration::from_secs(120))?;
        let body = if r["data"].is_null() { r.clone() } else { r["data"].clone() };
        return Ok(Sent { status: 200, raw: text(&r["text"]), body, refused: false });
    }
    let secret = cred.as_ref().map(|a| ["token", "value", "password"].iter().map(|k| text(&a.data[*k])).find(|v| !v.is_empty()).unwrap_or_default()).unwrap_or_default();
    values.insert("secret".into(), json!(secret));
    if o["mime"] == true {
        values.insert("raw".into(), json!(mime(&text(values.get("to").unwrap_or(&Value::Null)), &text(values.get("subject").unwrap_or(&Value::Null)), &text(values.get("text").unwrap_or(&Value::Null)))));
    }
    values.insert("unique".into(), json!(store::new_id("m")));
    // An address typed whole (a webhook, a home server) is used as typed; other values
    // are made safe for an address.
    let tmpl = o["url"].as_str().unwrap_or("");
    let mut url = match tmpl.strip_prefix('{').and_then(|u| u.split_once('}')) {
        Some((first, rest)) => format!("{}{}", text(values.get(first).unwrap_or(&Value::Null)).trim().trim_end_matches('/'), text(&place(&json!(rest), &values, true))),
        None => text(&place(&json!(tmpl), &values, true)),
    };
    for (k, v) in o["query"].as_object().into_iter().flatten() {
        let val = place(v, &values, false);
        if empty(&val) {
            continue;
        }
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&format!("{}={}", expr::url_encode(k), expr::url_encode(&text(&val))));
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("'{url}' is not a web address: fill in the action's fields"));
    }
    allow(&url, false)?;
    let method = o["method"].as_str().unwrap_or("GET");
    let mut req = nodes::agent(&url, Duration::from_secs(60))?.request(method, &url).set("User-Agent", "Joy-Flow");
    for (k, v) in a["headers"].as_object().into_iter().flatten() {
        req = req.set(k, &text(v));
    }
    for (k, v) in o["headers_from"].as_object().into_iter().flatten() {
        let val = text(&place(v, &values, false));
        if !(drop && val.trim().is_empty()) {
            req = req.set(k, &val);
        }
    }
    if o["no_auth"] != true {
        req = nodes::sign(req, cred);
    }
    let tidy = |v: Value| if drop { prune(v) } else { v };
    let sent = if o["form"].is_object() {
        let f = tidy(place(&o["form"], &values, false));
        let pairs: Vec<(String, String)> = f.as_object().unwrap().iter().map(|(k, v)| (k.clone(), text(v))).collect();
        req.send_form(&pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>())
    } else if o["text"].is_string() {
        req.send_string(&text(&place(&o["text"], &values, false)))
    } else if o["body"].is_null() {
        req.call()
    } else {
        req.set("Content-Type", "application/json").send_string(&tidy(place(&o["body"], &values, false)).to_string())
    };
    let (status, raw) = match sent {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => return Err(format!("can't reach {app}: {e}")),
    };
    let body: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!(raw));
    let refused = status >= 400 || o["ok"].as_str().map(|f| body[f] == false).unwrap_or(false);
    Ok(Sent { status, body, raw, refused })
}

/// The entries of an answer that an action says is a list.
pub fn entries(o: &Value, body: &Value) -> Vec<Value> {
    let Some(path) = o["items"].as_str() else { return vec![] };
    let list = if path.is_empty() { body.clone() } else { expr::get_path(body, path) };
    list.as_array().into_iter().flatten().map(|x| if x.is_object() { x.clone() } else { json!({ "value": x }) }).collect()
}

fn pick(app: &str, op: &str) -> Result<(Value, Value), String> {
    let a = find(app).ok_or_else(|| format!("there is no app '{app}'"))?;
    let o = a["ops"].as_array().unwrap().iter().find(|o| o["op"] == op).cloned().ok_or_else(|| format!("{app} has no action '{op}'"))?;
    Ok((a, o))
}

fn app_call(c: &mut Ctx) -> Result<Ports, String> {
    let cred = c.credential("credential")?;
    let (app, op) = (text(&c.raw("app")), text(&c.raw("op")));
    let (a, o) = pick(&app, &op)?;
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        let mut values = Map::new();
        for (k, v) in o["fields"].as_object().into_iter().flatten() {
            values.insert(k.clone(), crate::engine::fill(c.exec, c.items(), i, v)?);
        }
        for row in c.param("values", i)?.as_array().into_iter().flatten() {
            let name = text(&row["name"]);
            if !name.trim().is_empty() {
                values.insert(name.trim().to_string(), row["value"].clone());
            }
        }
        let exec = &*c.exec;
        let r = send(&a, &o, values, &cred, &|what, program| if program { crate::perms::program(exec, what) } else { crate::perms::net(exec, what) })?;
        if r.refused && c.flag("fail", i)? {
            return Err(format!("{app} refused ({}): {}", r.status, r.raw.chars().take(400).collect::<String>()));
        }
        if o["items"].is_string() && !r.refused {
            out.extend(entries(&o, &r.body));
        } else {
            let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
            item["status"] = json!(r.status);
            item["result"] = r.body;
            out.push(item);
        }
    }
    Ok(vec![("main".to_string(), out)])
}

/// What is new in an app since the last look, for "When an app has something new" (none
/// on the first look, which only notes what is there). What was seen is kept in
/// app-seen.json.
pub fn new_in_app(wf: &Value, node: &Value, key: &str) -> Result<Vec<Value>, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let p = &node["params"];
    let (a, o) = pick(p["app"].as_str().unwrap_or(""), p["op"].as_str().unwrap_or(""))?;
    if !o["items"].is_string() {
        return Err(format!("{}: '{}' does not give a list to look through", text(&a["app"]), text(&o["op"])));
    }
    let cred = match p["credential"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => Some(crate::creds::auth(name)?),
        None => None,
    };
    let mut values: Map<String, Value> = o["fields"].as_object().cloned().unwrap_or_default();
    for row in p["values"].as_array().into_iter().flatten() {
        let name = text(&row["name"]);
        if !name.trim().is_empty() {
            values.insert(name.trim().to_string(), row["value"].clone());
        }
    }
    // A start step has no item yet: {{ }} can read the clock and the saved variables, and
    // a detail that reads an item comes out empty.
    struct Quiet(Value);
    impl expr::Scope for Quiet {
        fn var(&self, n: &str) -> Value {
            match n {
                "now" => json!(crate::clock::iso(crate::clock::now_ms())),
                "vars" => self.0.clone(),
                _ => Value::Null,
            }
        }
        fn node(&self, _: &str) -> Value {
            Value::Null
        }
    }
    let quiet = Quiet(store::variables());
    for v in values.values_mut() {
        if text(v).contains("{{") {
            *v = expr::fill_value(v, &quiet).unwrap_or(Value::Null);
            if v.is_null() {
                *v = json!("");
            }
        }
    }
    let r = send(&a, &o, values, &cred, &|what, program| if program { crate::perms::program_wf(wf, what) } else { crate::perms::net_wf(wf, what) })?;
    if r.refused {
        return Err(format!("{} refused ({}): {}", text(&a["app"]), r.status, r.raw.chars().take(300).collect::<String>()));
    }
    let field = p["id"].as_str().map(str::trim).filter(|s| !s.is_empty()).or(o["id"].as_str()).unwrap_or("id").to_string();
    let id_of = |e: &Value| match expr::get_path(e, &field) {
        Value::Null => sha256_hex(e.to_string().as_bytes()),
        v => text(&v),
    };
    let list = entries(&o, &r.body);
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = store::home().join("app-seen.json");
    let mut all = store::read_json(&file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    let first = !all[key].is_array();
    let mut seen: Vec<String> = all[key].as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default();
    let mut fresh = Vec::new();
    for e in list {
        let id = id_of(&e);
        if !seen.contains(&id) {
            seen.push(id);
            fresh.push(e);
        }
    }
    let skip = seen.len().saturating_sub(5_000);
    all[key] = json!(seen[skip..]);
    store::write_json(&file, &all)?;
    let most = p["most"].as_f64().or_else(|| text(&p["most"]).parse().ok()).unwrap_or(50.0).max(1.0) as usize;
    fresh.truncate(most);
    Ok(if first { vec![] } else { fresh })
}

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let ty = c.node["type"].as_str().unwrap_or("").to_string();
    let n = c.items().len();
    match ty.as_str() {
        "web.read" => {
            let mut out = Vec::new();
            for i in 0..n {
                let p = page(&c.text("url", i)?, c.exec)?;
                let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
                let into = c.text("into", i)?;
                if into.trim().is_empty() {
                    for (k, v) in p.as_object().unwrap() {
                        item[k.as_str()] = v.clone();
                    }
                } else {
                    expr::set_path(&mut item, into.trim(), p);
                }
                out.push(item);
            }
            Ok(vec![("main".into(), out)])
        }
        "rss.read" => {
            let mut out: Items = Vec::new();
            for i in 0..n {
                let url = c.text("url", i)?;
                let (status, xml) = get(&url, c.exec, &[])?;
                if status >= 400 {
                    return Err(format!("{url} answered {status}"));
                }
                let mut entries = feed(&xml);
                if c.flag("only_new", i)? {
                    // What was seen before is remembered per step and feed.
                    let file = store::home().join("memory.json");
                    let mut all = store::read_json(&file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
                    let key = format!("{}/{}/{url}", text(&c.exec.wf["id"]), text(&c.node["id"]));
                    let seen: Vec<String> = all["feeds"][&key].as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default();
                    entries.retain(|e| !seen.contains(&text(&e["id"])));
                    let mut now: Vec<String> = entries.iter().map(|e| text(&e["id"])).chain(seen).collect();
                    now.truncate(1000);
                    if !all["feeds"].is_object() {
                        all["feeds"] = json!({});
                    }
                    all["feeds"][&key] = json!(now);
                    store::write_json(&file, &all)?;
                }
                entries.truncate(c.num("most", i)?.max(1.0) as usize);
                out.extend(entries);
            }
            Ok(vec![("main".into(), out)])
        }
        "s3.object" => s3(c),
        "app.call" => app_call(c),
        "git.run" => {
            let mut out = Vec::new();
            for i in 0..n {
                let folder = c.text("folder", i)?;
                let args: Vec<Vec<String>> = match c.text("do", i)?.as_str() {
                    "pull" => vec![vec!["pull".into(), "--ff-only".into()]],
                    "save everything (commit)" => vec![vec!["add".into(), "-A".into()], vec!["commit".into(), "-m".into(), c.text("message", i)?]],
                    "push" => vec![vec!["push".into()]],
                    "history" => vec![vec!["log".into(), "--oneline".into(), "-n".into(), "20".into()]],
                    "copy from an address (clone)" => vec![vec!["clone".into(), c.text("url", i)?, ".".into()]],
                    "your own" => vec![c.param("args", i)?.as_array().map(|a| a.iter().map(text).collect()).unwrap_or_default()],
                    _ => vec![vec!["status".into(), "--short".into(), "--branch".into()]],
                };
                crate::perms::program(c.exec, "git")?;
                crate::perms::file(c.exec, &folder, true)?;
                std::fs::create_dir_all(nodes::path(&folder)).ok();
                let mut last = json!({});
                for a in args {
                    last = nodes::command("git", &a, "", &folder, Duration::from_secs(300), &c.exec.stop)?;
                    if last["code"] != 0 && !(a[0] == "commit" && text(&last["stdout"]).contains("nothing to commit")) {
                        return Err(format!("git {} failed: {}{}", a[0], text(&last["stderr"]).trim(), text(&last["stdout"]).trim()));
                    }
                }
                let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
                item["output"] = json!(text(&last["stdout"]).trim());
                item["lines"] = json!(text(&last["stdout"]).lines().map(|l| l.trim_end()).filter(|l| !l.is_empty()).collect::<Vec<_>>());
                out.push(item);
            }
            Ok(vec![("main".into(), out)])
        }
        o => Err(format!("there is no step type '{o}'")),
    }
}
