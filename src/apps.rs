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
pub fn catalog() -> &'static Value {
    static C: OnceLock<Value> = OnceLock::new();
    C.get_or_init(|| {
        json!([
            {"app": "Slack", "connection": "API key (Bearer token) with your Slack bot token (xoxb-...)", "ops": [
                {"op": "Send a message", "method": "POST", "url": "https://slack.com/api/chat.postMessage", "body": {"channel": "{channel}", "text": "{text}"}, "fields": {"channel": "#general", "text": "{{ $json.message }}"}, "ok": "ok"}]},
            {"app": "Discord", "connection": "none: the webhook address is the key", "ops": [
                {"op": "Send a message (webhook)", "method": "POST", "url": "{webhook_url}", "body": {"content": "{text}"}, "fields": {"webhook_url": "https://discord.com/api/webhooks/...", "text": "{{ $json.message }}"}}]},
            {"app": "Microsoft Teams", "connection": "none: the webhook address is the key", "ops": [
                {"op": "Send a message (incoming webhook)", "method": "POST", "url": "{webhook_url}", "body": {"text": "{text}"}, "fields": {"webhook_url": "https://...webhook.office.com/...", "text": "{{ $json.message }}"}}]},
            {"app": "Telegram", "connection": "API key (Bearer token) holding your bot token", "ops": [
                {"op": "Send a message", "method": "POST", "url": "https://api.telegram.org/bot{secret}/sendMessage", "body": {"chat_id": "{chat_id}", "text": "{text}"}, "fields": {"chat_id": "", "text": "{{ $json.message }}"}, "ok": "ok", "no_auth": true}]},
            {"app": "Matrix", "connection": "API key (Bearer token) with your access token", "ops": [
                {"op": "Send a message", "method": "PUT", "url": "{homeserver}/_matrix/client/v3/rooms/{room_id}/send/m.room.message/{unique}", "body": {"msgtype": "m.text", "body": "{text}"}, "fields": {"homeserver": "https://matrix.org", "room_id": "!room:matrix.org", "text": "{{ $json.message }}"}}]},
            {"app": "WhatsApp (Cloud API)", "connection": "API key (Bearer token) with your access token", "ops": [
                {"op": "Send a text", "method": "POST", "url": "https://graph.facebook.com/v19.0/{phone_number_id}/messages", "body": {"messaging_product": "whatsapp", "to": "{to}", "type": "text", "text": {"body": "{text}"}}, "fields": {"phone_number_id": "", "to": "", "text": "{{ $json.message }}"}}]},
            {"app": "Twilio (SMS)", "connection": "User name and password: account SID and auth token", "ops": [
                {"op": "Send a text", "method": "POST", "url": "https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json", "form": {"To": "{to}", "From": "{from}", "Body": "{text}"}, "fields": {"account_sid": "", "to": "+1...", "from": "+1...", "text": "{{ $json.message }}"}}]},
            {"app": "ntfy", "connection": "none for public topics", "ops": [
                {"op": "Publish a notification", "method": "POST", "url": "{server}/{topic}", "text": "{text}", "fields": {"server": "https://ntfy.sh", "topic": "my-topic", "text": "{{ $json.message }}"}}]},
            {"app": "Pushover", "connection": "API key (Bearer token) holding your application token", "ops": [
                {"op": "Send a notification", "method": "POST", "url": "https://api.pushover.net/1/messages.json", "form": {"token": "{secret}", "user": "{user_key}", "message": "{text}"}, "fields": {"user_key": "", "text": "{{ $json.message }}"}, "no_auth": true}]},
            {"app": "Mastodon", "connection": "API key (Bearer token) with your access token", "ops": [
                {"op": "Post a status", "method": "POST", "url": "{instance}/api/v1/statuses", "body": {"status": "{text}"}, "fields": {"instance": "https://mastodon.social", "text": "{{ $json.message }}"}}]},
            {"app": "GitHub", "connection": "API key (Bearer token) with a personal access token", "headers": {"Accept": "application/vnd.github+json"}, "ops": [
                {"op": "Create an issue", "method": "POST", "url": "https://api.github.com/repos/{owner}/{repo}/issues", "body": {"title": "{title}", "body": "{body}"}, "fields": {"owner": "", "repo": "", "title": "{{ $json.title }}", "body": ""}},
                {"op": "List open issues", "method": "GET", "url": "https://api.github.com/repos/{owner}/{repo}/issues?state=open&per_page=50", "fields": {"owner": "", "repo": ""}, "items": ""},
                {"op": "Comment on an issue", "method": "POST", "url": "https://api.github.com/repos/{owner}/{repo}/issues/{number}/comments", "body": {"body": "{body}"}, "fields": {"owner": "", "repo": "", "number": "{{ $json.number }}", "body": ""}}]},
            {"app": "Google Sheets", "connection": "OAuth 2 (token_url https://oauth2.googleapis.com/token, scope https://www.googleapis.com/auth/spreadsheets)", "ops": [
                {"op": "Add a row", "method": "POST", "url": "https://sheets.googleapis.com/v4/spreadsheets/{spreadsheet_id}/values/{range}:append?valueInputOption=USER_ENTERED", "body": {"values": ["{row}"]}, "fields": {"spreadsheet_id": "", "range": "Sheet1!A1", "row": "{{ [$json.name, $json.email] }}"}},
                {"op": "Read rows", "method": "GET", "url": "https://sheets.googleapis.com/v4/spreadsheets/{spreadsheet_id}/values/{range}", "fields": {"spreadsheet_id": "", "range": "Sheet1!A1:D100"}, "items": "values"}]},
            {"app": "Google Calendar", "connection": "OAuth 2 (token_url https://oauth2.googleapis.com/token, scope https://www.googleapis.com/auth/calendar)", "ops": [
                {"op": "List coming events", "method": "GET", "url": "https://www.googleapis.com/calendar/v3/calendars/{calendar_id}/events?timeMin={from}&singleEvents=true&orderBy=startTime&maxResults={most}", "fields": {"calendar_id": "primary", "from": "{{ $now }}", "most": "10"}, "items": "items"},
                {"op": "Add an event", "method": "POST", "url": "https://www.googleapis.com/calendar/v3/calendars/{calendar_id}/events", "body": {"summary": "{title}", "description": "{details}", "start": {"dateTime": "{start}"}, "end": {"dateTime": "{end}"}}, "fields": {"calendar_id": "primary", "title": "{{ $json.title }}", "details": "", "start": "2026-12-24T10:00:00-05:00", "end": "2026-12-24T11:00:00-05:00"}}]},
            {"app": "Notion", "connection": "API key (Bearer token) with your integration secret", "headers": {"Notion-Version": "2022-06-28"}, "ops": [
                {"op": "Add a page to a database", "method": "POST", "url": "https://api.notion.com/v1/pages", "body": {"parent": {"database_id": "{database_id}"}, "properties": {"Name": {"title": [{"text": {"content": "{title}"}}]}}}, "fields": {"database_id": "", "title": "{{ $json.title }}"}},
                {"op": "List a database's pages", "method": "POST", "url": "https://api.notion.com/v1/databases/{database_id}/query", "body": {}, "fields": {"database_id": ""}, "items": "results"}]},
            {"app": "Airtable", "connection": "API key (Bearer token) with a personal access token", "ops": [
                {"op": "List records", "method": "GET", "url": "https://api.airtable.com/v0/{base_id}/{table}", "fields": {"base_id": "", "table": ""}, "items": "records"},
                {"op": "Add a record", "method": "POST", "url": "https://api.airtable.com/v0/{base_id}/{table}", "body": {"fields": "{fields}"}, "fields": {"base_id": "", "table": "", "fields": "{{ $json }}"}}]},
            {"app": "Todoist", "connection": "API key (Bearer token) with your API token", "ops": [
                {"op": "Add a task", "method": "POST", "url": "https://api.todoist.com/rest/v2/tasks", "body": {"content": "{task}", "due_string": "{due}"}, "fields": {"task": "{{ $json.task }}", "due": "today"}}]},
            {"app": "Trello", "connection": "API key (Bearer token) holding your Trello token; your API key goes in the 'key' field", "ops": [
                {"op": "Add a card", "method": "POST", "url": "https://api.trello.com/1/cards?idList={list_id}&name={name}&desc={details}&key={key}&token={secret}", "fields": {"list_id": "", "name": "{{ $json.title }}", "details": "", "key": ""}, "no_auth": true}]},
            {"app": "Home Assistant", "connection": "API key (Bearer token) with a long-lived access token", "ops": [
                {"op": "Call a service", "method": "POST", "url": "{address}/api/services/{domain}/{service}", "body": {"entity_id": "{entity_id}"}, "fields": {"address": "http://homeassistant.local:8123", "domain": "light", "service": "turn_on", "entity_id": "light.living_room"}},
                {"op": "Read a state", "method": "GET", "url": "{address}/api/states/{entity_id}", "fields": {"address": "http://homeassistant.local:8123", "entity_id": "sensor.temperature"}}]},
            {"app": "Stripe", "connection": "API key (Bearer token) with a restricted key", "ops": [
                {"op": "List recent payments", "method": "GET", "url": "https://api.stripe.com/v1/charges?limit={most}", "fields": {"most": "10"}, "items": "data"}]},
            {"app": "Weather (Open-Meteo)", "connection": "none", "ops": [
                {"op": "Forecast for a place", "method": "GET", "url": "https://api.open-meteo.com/v1/forecast?latitude={latitude}&longitude={longitude}&current=temperature_2m,wind_speed_10m,precipitation&daily=temperature_2m_max,temperature_2m_min,precipitation_sum&timezone=auto", "fields": {"latitude": "40.71", "longitude": "-74.01"}}]}
        ])
    })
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

fn app_call(c: &mut Ctx) -> Result<Ports, String> {
    let cred = c.credential("credential")?;
    let (app, op) = (text(&c.raw("app")), text(&c.raw("op")));
    let a = catalog().as_array().unwrap().iter().find(|a| a["app"] == app.as_str()).ok_or_else(|| format!("there is no app '{app}'"))?;
    let o = a["ops"].as_array().unwrap().iter().find(|o| o["op"] == op.as_str()).ok_or_else(|| format!("{app} has no action '{op}'"))?;
    let secret = cred.as_ref().map(|a| ["token", "value", "password"].iter().map(|k| text(&a.data[*k])).find(|v| !v.is_empty()).unwrap_or_default()).unwrap_or_default();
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
        values.insert("secret".into(), json!(secret));
        values.insert("unique".into(), json!(store::new_id("m")));
        // An address typed whole (a webhook, a home server) is used as typed; other values
        // are made safe for an address.
        let tmpl = o["url"].as_str().unwrap_or("");
        let url = match tmpl.strip_prefix('{').and_then(|u| u.split_once('}')) {
            Some((first, rest)) => format!("{}{}", text(values.get(first).unwrap_or(&Value::Null)).trim().trim_end_matches('/'), text(&place(&json!(rest), &values, true))),
            None => text(&place(&json!(tmpl), &values, true)),
        };
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(format!("'{url}' is not a web address: fill in the action's fields"));
        }
        crate::perms::net(c.exec, &url)?;
        let method = o["method"].as_str().unwrap_or("GET");
        let mut req = nodes::agent(&url, Duration::from_secs(60))?.request(method, &url).set("User-Agent", "Joy-Flow");
        for (k, v) in a["headers"].as_object().into_iter().flatten() {
            req = req.set(k, &text(v));
        }
        if o["no_auth"] != true {
            req = nodes::sign(req, &cred);
        }
        let sent = if o["form"].is_object() {
            let f = place(&o["form"], &values, false);
            let pairs: Vec<(String, String)> = f.as_object().unwrap().iter().map(|(k, v)| (k.clone(), text(v))).collect();
            req.send_form(&pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>())
        } else if o["text"].is_string() {
            req.send_string(&text(&place(&o["text"], &values, false)))
        } else if o["body"].is_null() {
            req.call()
        } else {
            req.set("Content-Type", "application/json").send_string(&place(&o["body"], &values, false).to_string())
        };
        let (status, body) = match sent {
            Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
            Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
            Err(e) => return Err(format!("can't reach {app}: {e}")),
        };
        let v: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!(body));
        let refused = status >= 400 || o["ok"].as_str().map(|f| v[f] == false).unwrap_or(false);
        if refused && c.flag("fail", i)? {
            return Err(format!("{app} refused ({status}): {}", body.chars().take(400).collect::<String>()));
        }
        match o["items"].as_str().filter(|_| !refused) {
            Some(path) => {
                let list = if path.is_empty() { v.clone() } else { expr::get_path(&v, path) };
                out.extend(list.as_array().into_iter().flatten().map(|x| if x.is_object() { x.clone() } else { json!({ "value": x }) }));
            }
            None => {
                let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
                item["status"] = json!(status);
                item["result"] = v;
                out.push(item);
            }
        }
    }
    Ok(vec![("main".to_string(), out)])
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
