//! PostgreSQL, spoken directly (protocol 3): sign in with a password (SCRAM-SHA-256 or
//! clear text over TLS), run a query with `$1, $2...` values, get rows as items.
use crate::engine::Ports;
use crate::expr::{self, text};
use crate::net::Line;
use crate::nodes::Ctx;
use serde_json::{json, Map, Value};
use std::time::Duration;

fn msg(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![kind];
    m.extend(((body.len() + 4) as u32).to_be_bytes());
    m.extend(body);
    m
}

fn read(line: &mut Line) -> Result<(u8, Vec<u8>), String> {
    let head = line.bytes(5)?;
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if !(4..=256 << 20).contains(&len) {
        return Err("the database sent something unreadable".into());
    }
    Ok((head[0], line.bytes(len - 4)?))
}

fn cstr(b: &[u8], at: &mut usize) -> String {
    let end = b[*at..].iter().position(|c| *c == 0).map(|e| *at + e).unwrap_or(b.len());
    let s = String::from_utf8_lossy(&b[*at..end]).to_string();
    *at = (end + 1).min(b.len());
    s
}

fn error(b: &[u8]) -> String {
    let mut at = 0;
    let (mut message, mut detail) = (String::new(), String::new());
    while at < b.len() && b[at] != 0 {
        let code = b[at];
        at += 1;
        let v = cstr(b, &mut at);
        match code {
            b'M' => message = v,
            b'D' | b'H' => detail = v,
            _ => {}
        }
    }
    if detail.is_empty() {
        message
    } else {
        format!("{message} ({detail})")
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), data).as_ref().to_vec()
}

pub struct Db {
    line: Line,
}

impl Db {
    pub fn connect(c: &Value) -> Result<Db, String> {
        let s = |k: &str| text(&c[k]).trim().to_string();
        let (host, user, password) = (s("host"), s("user"), text(&c["password"]));
        let database = if s("database").is_empty() { user.clone() } else { s("database") };
        let port: u16 = s("port").parse().unwrap_or(5432);
        if host.is_empty() || user.is_empty() {
            return Err("the database connection needs a host and a user".into());
        }
        let mut line = Line::open(&host, port, Duration::from_secs(120))?;
        if matches!(s("tls").to_lowercase().as_str(), "yes" | "true" | "on" | "require") {
            line.send(&[0, 0, 0, 8, 4, 210, 22, 47])?;
            if line.bytes(1)? != [b'S'] {
                return Err("the database does not offer an encrypted connection (set tls to no if it is on this computer)".into());
            }
            line.secure(&host)?;
        }
        let mut body = 196_608u32.to_be_bytes().to_vec();
        for (k, v) in [("user", user.as_str()), ("database", database.as_str()), ("client_encoding", "UTF8"), ("application_name", "Joy Flow")] {
            body.extend(k.as_bytes());
            body.push(0);
            body.extend(v.as_bytes());
            body.push(0);
        }
        body.push(0);
        let mut start = ((body.len() + 4) as u32).to_be_bytes().to_vec();
        start.extend(body);
        line.send(&start)?;
        let mut scram: Option<(String, String)> = None;
        let (mut server_sig, mut proven): (Option<Vec<u8>>, bool) = (None, false);
        loop {
            let (kind, b) = read(&mut line)?;
            match kind {
                b'E' => return Err(format!("the database refused the sign-in: {}", error(&b))),
                b'R' => match u32::from_be_bytes([b[0], b[1], b[2], b[3]]) {
                    0 if scram.is_some() && !proven => return Err("the database did not prove it knows the password; refusing it".into()),
                    0 => {}
                    3 => {
                        if !line.is_tls() && !crate::net::local(&host) {
                            return Err("the database asks for the password in clear text; refusing without an encrypted connection (set tls to yes)".into());
                        }
                        let mut p = password.as_bytes().to_vec();
                        p.push(0);
                        line.send(&msg(b'p', &p))?;
                    }
                    10 => {
                        if !String::from_utf8_lossy(&b[4..]).contains("SCRAM-SHA-256") {
                            return Err("the database wants a sign-in method Joy Flow doesn't speak".into());
                        }
                        let nonce = format!("{:016x}{:016x}", crate::store::random_u64(), crate::store::random_u64());
                        let first = format!("n=,r={nonce}");
                        let mut p = b"SCRAM-SHA-256\0".to_vec();
                        let whole = format!("n,,{first}");
                        p.extend((whole.len() as u32).to_be_bytes());
                        p.extend(whole.as_bytes());
                        line.send(&msg(b'p', &p))?;
                        scram = Some((first, nonce));
                    }
                    11 => {
                        let (first, nonce) = scram.clone().ok_or("the database's sign-in went out of step")?;
                        let server = String::from_utf8_lossy(&b[4..]).to_string();
                        let get = |k: &str| server.split(',').find_map(|p| p.strip_prefix(k)).unwrap_or("").to_string();
                        let (r, salt, iters) = (get("r="), expr::unb64(&get("s=")).unwrap_or_default(), get("i=").parse::<u32>().unwrap_or(4096));
                        if !r.starts_with(&nonce) {
                            return Err("the database's sign-in answer does not match".into());
                        }
                        let mut salted = [0u8; 32];
                        ring::pbkdf2::derive(ring::pbkdf2::PBKDF2_HMAC_SHA256, std::num::NonZeroU32::new(iters.max(1)).unwrap(), &salt, password.as_bytes(), &mut salted);
                        let client_key = hmac(&salted, b"Client Key");
                        let stored = ring::digest::digest(&ring::digest::SHA256, &client_key);
                        let without_proof = format!("c=biws,r={r}");
                        let auth = format!("{first},{server},{without_proof}");
                        let sig = hmac(stored.as_ref(), auth.as_bytes());
                        server_sig = Some(hmac(&hmac(&salted, b"Server Key"), auth.as_bytes()));
                        let proof: Vec<u8> = client_key.iter().zip(sig.iter()).map(|(a, b)| a ^ b).collect();
                        line.send(&msg(b'p', format!("{without_proof},p={}", expr::b64(&proof)).as_bytes()))?;
                    }
                    12 => {
                        let server = String::from_utf8_lossy(&b[4..]).to_string();
                        let v = server.split(',').find_map(|p| p.strip_prefix("v=")).and_then(|s| expr::unb64(s.trim()));
                        if v.is_none() || v != server_sig.take() {
                            return Err("the database's sign-in answer does not match (it may not be the database it says it is)".into());
                        }
                        proven = true;
                    }
                    5 => return Err("the database uses the old MD5 password scheme, which Joy Flow doesn't speak; switch the user to scram-sha-256".into()),
                    o => return Err(format!("the database wants a sign-in method Joy Flow doesn't speak ({o})")),
                },
                b'Z' => return Ok(Db { line }),
                _ => {}
            }
        }
    }

    /// Runs one query. Returns the rows (as objects) and how many rows were changed.
    pub fn query(&mut self, sql: &str, params: &[Value]) -> Result<(Vec<Value>, u64), String> {
        if params.is_empty() {
            let mut q = sql.as_bytes().to_vec();
            q.push(0);
            self.line.send(&msg(b'Q', &q))?;
        } else {
            let mut parse = vec![0u8];
            parse.extend(sql.as_bytes());
            parse.extend([0, 0, 0]);
            let mut bind = vec![0u8, 0, 0, 0];
            bind.extend((params.len() as u16).to_be_bytes());
            for p in params {
                match p {
                    Value::Null => bind.extend((-1i32).to_be_bytes()),
                    v => {
                        let t = text(v);
                        bind.extend((t.len() as u32).to_be_bytes());
                        bind.extend(t.as_bytes());
                    }
                }
            }
            bind.extend([0, 0]);
            let mut all = msg(b'P', &parse);
            all.extend(msg(b'B', &bind));
            all.extend(msg(b'D', b"P\0"));
            all.extend(msg(b'E', &[0, 0, 0, 0, 0]));
            all.extend(msg(b'S', &[]));
            self.line.send(&all)?;
        }
        let (mut cols, mut rows, mut changed, mut failed): (Vec<(String, u32)>, Vec<Value>, u64, Option<String>) = (Vec::new(), Vec::new(), 0, None);
        loop {
            let (kind, b) = read(&mut self.line)?;
            match kind {
                b'T' => {
                    cols.clear();
                    let n = u16::from_be_bytes([b[0], b[1]]) as usize;
                    let mut at = 2;
                    for _ in 0..n {
                        let name = cstr(&b, &mut at);
                        let oid = u32::from_be_bytes([b[at + 6], b[at + 7], b[at + 8], b[at + 9]]);
                        at += 18;
                        cols.push((name, oid));
                    }
                }
                b'D' => {
                    let n = u16::from_be_bytes([b[0], b[1]]) as usize;
                    let mut at = 2;
                    let mut row = Map::new();
                    for i in 0..n {
                        let len = i32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
                        at += 4;
                        let (name, oid) = cols.get(i).cloned().unwrap_or((format!("column{}", i + 1), 25));
                        let v = if len < 0 {
                            Value::Null
                        } else {
                            let t = String::from_utf8_lossy(&b[at..at + len as usize]).to_string();
                            at += len as usize;
                            match oid {
                                16 => json!(t == "t"),
                                20 | 21 | 23 | 26 => t.parse::<i64>().map(|n| json!(n)).unwrap_or(json!(t)),
                                700 | 701 | 1700 => t.parse::<f64>().ok().filter(|f| f.is_finite()).map(expr::num).unwrap_or(json!(t)),
                                114 | 3802 => serde_json::from_str(&t).unwrap_or(json!(t)),
                                _ => json!(t),
                            }
                        };
                        row.insert(name, v);
                    }
                    rows.push(Value::Object(row));
                }
                b'C' => {
                    let tag = String::from_utf8_lossy(&b).trim_end_matches('\0').to_string();
                    if !tag.starts_with("SELECT") {
                        changed += tag.rsplit(' ').next().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
                    }
                }
                b'E' => failed = Some(error(&b)),
                b'Z' => {
                    return match failed {
                        Some(e) => Err(format!("the database said: {e}")),
                        None => Ok((rows, changed)),
                    }
                }
                _ => {}
            }
        }
    }
}

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let auth = c.credential("credential")?.ok_or("pick a database connection (kind: PostgreSQL database)")?;
    crate::perms::net(c.exec, &format!("db://{}", text(&auth.data["host"])))?;
    let mut db = Db::connect(&auth.data)?;
    let once = c.text("how", 0)? == "once";
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        if c.exec.stopped() {
            return Err("Stopped.".into());
        }
        let params = match c.param("values", i)? {
            Value::Array(a) => a,
            Value::String(s) if s.trim().is_empty() => vec![],
            o => vec![o],
        };
        let (rows, changed) = db.query(&c.text("query", i)?, &params)?;
        if rows.is_empty() {
            let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
            item["changed"] = json!(changed);
            out.push(item);
        } else {
            out.extend(rows);
        }
        if once {
            break;
        }
    }
    Ok(vec![("main".into(), out)])
}
