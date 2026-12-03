//! Email: sending (SMTP) and reading (IMAP), spoken directly so nothing else is needed.
use crate::engine::{Exec, Ports};
use crate::expr::{self, text};
use crate::net::{local, Line};
use crate::nodes::Ctx;
use crate::store;
use serde_json::{json, Value};
use std::time::Duration;

fn field(acct: &Value, k: &str) -> String {
    text(&acct[k]).trim().to_string()
}

fn smtp_reply(line: &mut Line) -> Result<(u32, String), String> {
    let mut all = String::new();
    loop {
        let l = line.line()?;
        all += &l;
        all.push('\n');
        if l.len() < 4 || l.as_bytes()[3] == b' ' {
            return Ok((l.get(..3).and_then(|c| c.parse().ok()).unwrap_or(0), all));
        }
    }
}

fn smtp_cmd(line: &mut Line, cmd: &str, want: u32) -> Result<String, String> {
    line.send(format!("{cmd}\r\n").as_bytes())?;
    let (code, said) = smtp_reply(line)?;
    if code / 100 != want / 100 {
        let shown = if cmd.starts_with("AUTH") || cmd.len() > 60 { "the sign-in" } else { cmd };
        return Err(format!("the mail server refused {shown}: {}", said.trim()));
    }
    Ok(said)
}

fn word(s: &str) -> String {
    if s.is_ascii() {
        s.to_string()
    } else {
        format!("=?UTF-8?B?{}?=", expr::b64(s.as_bytes()))
    }
}

/// Sends one message. Returns the message id.
pub fn send(acct: &Value, to: &[String], subject: &str, body: &str, html: bool) -> Result<String, String> {
    let host = field(acct, "smtp_host");
    let port: u16 = field(acct, "smtp_port").parse().unwrap_or(465);
    let (user, password) = (field(acct, "user"), text(&acct["password"]));
    let from = if field(acct, "from").is_empty() { user.clone() } else { field(acct, "from") };
    if host.is_empty() || to.is_empty() {
        return Err("sending mail needs the connection's smtp_host and at least one address to send to".into());
    }
    let addr = |a: &str| a.rsplit_once('<').map(|(_, r)| r.trim_end_matches('>').trim().to_string()).unwrap_or_else(|| a.trim().to_string());
    let mut line = Line::open(&host, port, Duration::from_secs(60))?;
    if port == 465 {
        line.secure(&host)?;
    }
    let (code, hello) = smtp_reply(&mut line)?;
    if code != 220 {
        return Err(format!("the mail server did not greet: {}", hello.trim()));
    }
    let mut offers = smtp_cmd(&mut line, "EHLO joyflow.local", 250)?;
    if !line.is_tls() {
        if offers.to_uppercase().contains("STARTTLS") {
            smtp_cmd(&mut line, "STARTTLS", 220)?;
            line.secure(&host)?;
            offers = smtp_cmd(&mut line, "EHLO joyflow.local", 250)?;
        } else if !local(&host) {
            return Err("the mail server offers no encryption on this port; use port 465 or 587".into());
        }
    }
    if !user.is_empty() && offers.to_uppercase().contains("AUTH") {
        smtp_cmd(&mut line, "AUTH LOGIN", 334)?;
        smtp_cmd(&mut line, &expr::b64(user.as_bytes()), 334)?;
        smtp_cmd(&mut line, &expr::b64(password.as_bytes()), 235).map_err(|_| "the mail server refused the user name or password (many services need an app password)".to_string())?;
    }
    smtp_cmd(&mut line, &format!("MAIL FROM:<{}>", addr(&from)), 250)?;
    for t in to {
        smtp_cmd(&mut line, &format!("RCPT TO:<{}>", addr(t)), 250)?;
    }
    smtp_cmd(&mut line, "DATA", 354)?;
    let id = format!("<{}@{}>", store::new_id("m"), addr(&from).rsplit('@').next().unwrap_or("joyflow.local"));
    let coded = expr::b64(body.as_bytes());
    let wrapped = coded.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).to_string()).collect::<Vec<_>>().join("\r\n");
    let clean = |s: &str| s.replace(['\r', '\n'], " ");
    let msg = format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: {id}\r\nMIME-Version: 1.0\r\nContent-Type: text/{}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{wrapped}\r\n.",
        clean(&from),
        to.iter().map(|t| clean(t)).collect::<Vec<_>>().join(", "),
        word(&clean(subject)),
        crate::clock::format_utc(crate::clock::now_ms(), "%a, %d %b %Y %H:%M:%S +0000"),
        if html { "html" } else { "plain" }
    );
    smtp_cmd(&mut line, &msg, 250)?;
    let _ = line.send(b"QUIT\r\n");
    Ok(id)
}

fn unquote_printable(s: &[u8], underscore: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'=' if i + 2 < s.len() + 0 && s.get(i + 1) == Some(&b'\r') && s.get(i + 2) == Some(&b'\n') => i += 2,
            b'=' if s.get(i + 1) == Some(&b'\n') => i += 1,
            b'=' if i + 2 < s.len() => match u8::from_str_radix(&String::from_utf8_lossy(&s[i + 1..i + 3]), 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'='),
            },
            b'_' if underscore => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// `=?UTF-8?B?...?=` words in a header, made readable.
fn header_words(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find("=?") {
        out.push_str(&rest[..a]);
        let parts: Vec<&str> = rest[a + 2..].splitn(3, '?').collect();
        let end = parts.get(2).and_then(|p| p.find("?="));
        match (parts.as_slice(), end) {
            ([_, kind, data], Some(e)) => {
                let bytes = if kind.eq_ignore_ascii_case("b") { expr::unb64(&data[..e]).unwrap_or_default() } else { unquote_printable(data[..e].as_bytes(), true) };
                out.push_str(&String::from_utf8_lossy(&bytes));
                rest = &data[e + 2..];
                // Space between two coded words is not part of the text.
                if rest.trim_start().starts_with("=?") {
                    rest = rest.trim_start();
                }
            }
            _ => {
                out.push_str("=?");
                rest = &rest[a + 2..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn split_head(raw: &str) -> (Vec<(String, String)>, &str) {
    let (head, body) = raw.split_once("\r\n\r\n").or_else(|| raw.split_once("\n\n")).unwrap_or((raw, ""));
    let mut headers: Vec<(String, String)> = Vec::new();
    for l in head.lines() {
        if l.starts_with([' ', '\t']) {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(l.trim());
            }
        } else if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_lowercase(), v.trim().to_string()));
        }
    }
    (headers, body)
}

fn part_text(raw: &str, depth: u32) -> Option<String> {
    let (headers, body) = split_head(raw);
    let get = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let kind = get("content-type").to_lowercase();
    if kind.starts_with("multipart/") && depth < 4 {
        let ct = get("content-type");
        let b = ct.split(';').find_map(|p| p.trim().strip_prefix("boundary=").or_else(|| p.trim().strip_prefix("BOUNDARY=")))?.trim_matches('"').to_string();
        let parts: Vec<&str> = body.split(&format!("--{b}")).skip(1).filter(|p| !p.starts_with("--")).collect();
        let texts: Vec<(bool, String)> = parts.iter().filter_map(|p| part_text(p.trim_start_matches(['\r', '\n']), depth + 1).map(|t| (p.to_lowercase().contains("text/plain"), t))).collect();
        return texts.iter().find(|(plain, _)| *plain).or(texts.first()).map(|(_, t)| t.clone());
    }
    if !kind.is_empty() && !kind.starts_with("text/") {
        return None;
    }
    let bytes = match get("content-transfer-encoding").to_lowercase().as_str() {
        "base64" => expr::unb64(&body.split_whitespace().collect::<String>()).unwrap_or_default(),
        "quoted-printable" => unquote_printable(body.as_bytes(), false),
        _ => body.as_bytes().to_vec(),
    };
    let t = String::from_utf8_lossy(&bytes).to_string();
    Some(if kind.starts_with("text/html") { crate::apps::html_text(&t) } else { t.trim().to_string() })
}

/// A raw message as {from, to, subject, date, id, text}.
pub fn parse(raw: &str) -> Value {
    let (headers, _) = split_head(raw);
    let get = |k: &str| header_words(&headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default());
    json!({"from": get("from"), "to": get("to"), "subject": get("subject"), "date": get("date"), "id": get("message-id"), "text": part_text(raw, 0).unwrap_or_default().chars().take(20_000).collect::<String>()})
}

/// One IMAP answer: its lines (with the bytes of `{n}` blocks put in place) up to the tagged line.
fn imap(line: &mut Line, tag: &str, cmd: &str) -> Result<(Vec<String>, Vec<String>), String> {
    line.send(format!("{tag} {cmd}\r\n").as_bytes())?;
    let (mut lines, mut blocks) = (Vec::new(), Vec::new());
    loop {
        let mut l = line.line()?;
        // A line ending in {n} is followed by n raw bytes, then the rest of the line.
        while let Some(n) = l.strip_suffix('}').and_then(|x| x.rsplit_once('{')).and_then(|(_, n)| n.parse::<usize>().ok()) {
            if n > 8 << 20 {
                return Err("the mail server sent a message that is too big".into());
            }
            blocks.push(String::from_utf8_lossy(&line.bytes(n)?).to_string());
            l = format!("{l}{}", line.line()?);
        }
        if let Some(rest) = l.strip_prefix(&format!("{tag} ")) {
            if rest.to_uppercase().starts_with("OK") {
                return Ok((lines, blocks));
            }
            let what = if cmd.starts_with("LOGIN") { "the sign-in (many services need an app password)".to_string() } else { cmd.split(' ').next().unwrap_or("").to_string() };
            return Err(format!("the mail server refused {what}: {rest}"));
        }
        lines.push(l);
    }
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Reads messages. `after` = only messages with a number above it (None = the unread ones).
/// Returns the messages and the highest number in the folder.
pub fn read(acct: &Value, folder: &str, after: Option<u64>, most: usize, mark: bool) -> Result<(Vec<Value>, u64), String> {
    let host = field(acct, "imap_host");
    let port: u16 = field(acct, "imap_port").parse().unwrap_or(993);
    if host.is_empty() {
        return Err("reading mail needs the connection's imap_host".into());
    }
    let mut line = Line::open(&host, port, Duration::from_secs(60))?;
    if port == 993 {
        line.secure(&host)?;
    } else if !local(&host) {
        return Err("reading mail without encryption is only allowed on this computer; use port 993".into());
    }
    let hello = line.line()?;
    if !hello.starts_with("* OK") {
        return Err(format!("the mail server did not greet: {hello}"));
    }
    imap(&mut line, "a1", &format!("LOGIN {} {}", quoted(&field(acct, "user")), quoted(&text(&acct["password"]))))?;
    imap(&mut line, "a2", &format!("SELECT {}", quoted(if folder.trim().is_empty() { "INBOX" } else { folder.trim() })))?;
    let (all, _) = imap(&mut line, "a3", "UID SEARCH ALL")?;
    let numbers = |lines: &[String]| -> Vec<u64> { lines.iter().filter_map(|l| l.strip_prefix("* SEARCH")).flat_map(|l| l.split_whitespace().filter_map(|n| n.parse().ok()).collect::<Vec<u64>>()).collect() };
    let top = numbers(&all).into_iter().max().unwrap_or(0);
    let mut uids = match after {
        Some(a) => numbers(&all).into_iter().filter(|u| *u > a).collect(),
        None => numbers(&imap(&mut line, "a4", "UID SEARCH UNSEEN")?.0),
    };
    uids.sort();
    let skip = uids.len().saturating_sub(most.max(1));
    let mut out = Vec::new();
    for (n, uid) in uids.into_iter().skip(skip).enumerate() {
        let (_, blocks) = imap(&mut line, &format!("f{n}"), &format!("UID FETCH {uid} (BODY.PEEK[]<0.400000>)"))?;
        if let Some(raw) = blocks.first() {
            let mut m = parse(raw);
            m["number"] = json!(uid);
            out.push(m);
        }
        if mark {
            imap(&mut line, &format!("s{n}"), &format!("UID STORE {uid} +FLAGS (\\Seen)"))?;
        }
    }
    let _ = line.send(b"z1 LOGOUT\r\n");
    Ok((out, top))
}

/// New mail since the last look, remembered under `key`. The first look only notes where
/// the folder stands.
pub fn new_mail(acct: &Value, folder: &str, key: &str, most: usize) -> Result<Vec<Value>, String> {
    let file = store::home().join("memory.json");
    let last = store::read_json(&file).and_then(|v| v["mail"][key].as_u64());
    let (messages, top) = read(acct, folder, Some(last.unwrap_or(u64::MAX)), most, false)?;
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = store::read_json(&file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
    if !all["mail"].is_object() {
        all["mail"] = json!({});
    }
    all["mail"][key] = json!(top);
    store::write_json(&file, &all)?;
    Ok(messages)
}

fn host_ok(exec: &Exec, host: &str) -> Result<(), String> {
    crate::perms::net(exec, &format!("mail://{host}"))
}

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let auth = c.credential("credential")?.ok_or("pick an email connection (kind: Email account)")?;
    let acct = auth.data.clone();
    let n = c.items().len();
    match c.node["type"].as_str().unwrap_or("") {
        "email.send" => {
            host_ok(c.exec, &field(&acct, "smtp_host"))?;
            let mut out = Vec::new();
            for i in 0..n {
                let to: Vec<String> = c.text("to", i)?.split([',', ';', '\n']).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
                let id = send(&acct, &to, &c.text("subject", i)?, &c.text("body", i)?, c.flag("html", i)?)?;
                let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
                item["sent"] = json!({"to": to, "id": id});
                out.push(item);
            }
            Ok(vec![("main".into(), out)])
        }
        _ => {
            host_ok(c.exec, &field(&acct, "imap_host"))?;
            let folder = c.text("folder", 0)?;
            let most = c.num("most", 0)?.max(1.0) as usize;
            let messages = if c.text("which", 0)? == "new since the last look" {
                new_mail(&acct, &folder, &format!("{}/{}", text(&c.exec.wf["id"]), text(&c.node["id"])), most)?
            } else {
                read(&acct, &folder, None, most, c.flag("mark", 0)?)?.0
            };
            Ok(vec![("main".into(), messages)])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn messages_are_read_whatever_their_wrapping() {
        let m = parse("From: =?UTF-8?B?QW5uIEzDqWU=?= <ann@a.test>\r\nSubject: =?utf-8?Q?Caf=C3=A9_at?=\r\n =?utf-8?Q?_noon?=\r\nMessage-ID: <1@a.test>\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hi <b>there</b></p>\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nHi th=\r\nere, caf=C3=A9?\r\n--b1--\r\n");
        assert_eq!(m, json!({"from": "Ann Lée <ann@a.test>", "to": "", "subject": "Café at noon", "date": "", "id": "<1@a.test>", "text": "Hi there, café?"}));
        let m = parse("Subject: Plain\n\nJust text.\n");
        assert_eq!((m["subject"].as_str().unwrap(), m["text"].as_str().unwrap()), ("Plain", "Just text."));
        let m = parse("Content-Type: text/html\r\nContent-Transfer-Encoding: base64\r\n\r\nPGgxPkhlbGxvPC9oMT4=\r\n");
        assert_eq!(m["text"], "Hello");
    }
}
