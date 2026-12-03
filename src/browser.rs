//! The Browser step: opens real pages in Chromium and works them like a person would
//! (open, wait, click, type, read, picture). It talks to Chromium over its DevTools line
//! (one WebSocket on this computer), the same line the Browser app uses on Joy OS.
use crate::engine::Ports;
use crate::expr::text;
use crate::nodes::Ctx;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const JOY: &str = "/usr/lib/chromium";

/// One WebSocket as a client: text messages out (masked, as clients must), messages in.
struct Socket {
    s: TcpStream,
}

impl Socket {
    fn open(port: u16, path: &str) -> Result<Socket, String> {
        let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("can't reach the browser: {e}"))?;
        let _ = s.set_nodelay(true);
        let key = crate::expr::b64(&crate::store::random_u64().to_le_bytes().repeat(2));
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if s.read(&mut b).map_err(|e| e.to_string())? == 0 || head.len() > 8192 {
                return Err("the browser closed the line".into());
            }
            head.push(b[0]);
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            return Err(format!("the browser refused the line: {}", String::from_utf8_lossy(&head).lines().next().unwrap_or("")));
        }
        Ok(Socket { s })
    }

    fn frame(&mut self, op: u8, data: &[u8]) -> Result<(), String> {
        let mut f = vec![0x80 | op];
        match data.len() {
            n if n < 126 => f.push(0x80 | n as u8),
            n if n < 65536 => {
                f.push(0x80 | 126);
                f.extend((n as u16).to_be_bytes());
            }
            n => {
                f.push(0x80 | 127);
                f.extend((n as u64).to_be_bytes());
            }
        }
        let mask = (crate::store::random_u64() as u32).to_le_bytes();
        f.extend(mask);
        f.extend(data.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.s.write_all(&f).map_err(|e| format!("the browser went away: {e}"))
    }

    /// The next whole message, or None when nothing came within `wait`.
    fn message(&mut self, wait: Duration) -> Result<Option<String>, String> {
        let mut whole = Vec::new();
        let mut started = false;
        loop {
            // Only the wait for a message's first byte may run out; the rest is read to its end.
            let _ = self.s.set_read_timeout(Some(if started { Duration::from_secs(30) } else { wait.max(Duration::from_millis(1)) }));
            let mut h = [0u8; 2];
            match self.s.read(&mut h[..1]) {
                Ok(0) => return Err("the browser closed".into()),
                Ok(_) => {}
                Err(e) if !started && matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("the browser went away: {e}")),
            }
            started = true;
            let _ = self.s.set_read_timeout(Some(Duration::from_secs(30)));
            let need = |s: &mut TcpStream, buf: &mut [u8]| s.read_exact(buf).map_err(|e| format!("the browser went away: {e}"));
            need(&mut self.s, &mut h[1..])?;
            let mut len = (h[1] & 0x7f) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                need(&mut self.s, &mut b)?;
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                need(&mut self.s, &mut b)?;
                len = u64::from_be_bytes(b);
            }
            if len > 256 << 20 {
                return Err("the browser sent too much at once".into());
            }
            let mut data = vec![0u8; len as usize];
            need(&mut self.s, &mut data)?;
            match h[0] & 0x0f {
                0x9 => {
                    self.frame(0xA, &data)?;
                    started = !whole.is_empty();
                }
                0xA => started = !whole.is_empty(),
                0x8 => return Err("the browser closed".into()),
                _ => {
                    whole.extend(data);
                    if h[0] & 0x80 != 0 {
                        return Ok(Some(String::from_utf8_lossy(&whole).to_string()));
                    }
                }
            }
        }
    }
}

pub struct Browser {
    child: Child,
    ws: Socket,
    session: String,
    next: u64,
    profile: Option<PathBuf>,
    pub limit: Duration,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.send("Browser.close", json!({}), false);
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(2) && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(30));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(p) = &self.profile {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

/// Where Chromium is on this computer.
pub fn program(typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    if !typed.is_empty() {
        return Ok(typed.to_string());
    }
    if let Ok(p) = std::env::var("JOYFLOW_BROWSER") {
        return Ok(p);
    }
    let fixed = [format!("{JOY}/chromium/chromium-headless-shell"), "/opt/pw-browsers/chromium_headless_shell".into()];
    if let Some(p) = fixed.iter().find(|p| std::path::Path::new(p).is_file()) {
        return Ok(p.clone());
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for name in ["chromium-headless-shell", "chromium", "chromium-browser", "google-chrome", "chrome"] {
        if let Some(dir) = path.split(':').find(|d| std::path::Path::new(d).join(name).is_file()) {
            return Ok(format!("{dir}/{name}"));
        }
    }
    Err("no Chromium was found on this computer (on Joy OS it comes with the Browser app); type its program in the step".into())
}

impl Browser {
    /// Starts a browser of its own. `keep` names a profile whose sign-ins stay between runs.
    pub fn start(program: &str, keep: &str, limit: Duration) -> Result<Browser, String> {
        let (dir, temp) = if keep.trim().is_empty() {
            (std::env::temp_dir().join(format!("joyflow-browser-{}", crate::store::new_id("b"))), true)
        } else {
            let safe: String = keep.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
            (crate::store::home().join("browser").join(safe), false)
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("can't make the browser's folder: {e}"))?;
        let port_file = dir.join("DevToolsActivePort");
        let _ = std::fs::remove_file(&port_file);
        let mut cmd = Command::new(program);
        cmd.args(["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--no-first-run", "--no-default-browser-check", "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0", "--window-size=1280,800", "--disable-quic"]);
        cmd.arg(format!("--user-data-dir={}", dir.display()));
        if !program.contains("headless") {
            cmd.arg("--headless=new");
        }
        if program.starts_with(JOY) {
            // As the Browser app starts it on Joy OS.
            cmd.args(["--single-process", "--no-zygote"]).env("LD_LIBRARY_PATH", format!("{JOY}/lib")).env("FONTCONFIG_FILE", format!("{JOY}/fonts.conf"));
        }
        if std::env::var_os("HOME").is_none() {
            cmd.env("HOME", "/tmp");
        }
        cmd.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("can't start the browser ({program}): {e}"))?;
        let t0 = Instant::now();
        let (port, path) = loop {
            if let Ok(t) = std::fs::read_to_string(&port_file) {
                let mut l = t.lines();
                if let (Some(Ok(port)), Some(path)) = (l.next().map(|p| p.trim().parse::<u16>()), l.next()) {
                    break (port, path.trim().to_string());
                }
            }
            if let Ok(Some(s)) = child.try_wait() {
                return Err(format!("the browser ended as soon as it started ({s})"));
            }
            if t0.elapsed() > Duration::from_secs(60) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the browser did not start within a minute".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let ws = match Socket::open(port, &path) {
            Ok(ws) => ws,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let mut b = Browser { child, ws, session: String::new(), next: 0, profile: temp.then_some(dir), limit };
        let target = b.send("Target.createTarget", json!({"url": "about:blank"}), false)?;
        let attached = b.send("Target.attachToTarget", json!({"targetId": target["targetId"], "flatten": true}), false)?;
        b.session = text(&attached["sessionId"]);
        b.send("Page.enable", json!({}), true)?;
        // The headless build names itself "HeadlessChrome", which many sites turn away.
        let version = b.send("Browser.getVersion", json!({}), false)?;
        let agent = text(&version["userAgent"]).replace("HeadlessChrome", "Chrome");
        b.send("Network.setUserAgentOverride", json!({"userAgent": agent}), true)?;
        Ok(b)
    }

    fn send(&mut self, method: &str, params: Value, page: bool) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        let mut m = json!({"id": id, "method": method, "params": params});
        if page {
            m["sessionId"] = json!(self.session);
        }
        self.ws.frame(1, m.to_string().as_bytes())?;
        let t0 = Instant::now();
        loop {
            let left = (self.limit + Duration::from_secs(5)).checked_sub(t0.elapsed()).ok_or_else(|| format!("the browser did not answer ({method})"))?;
            let Some(msg) = self.ws.message(left)? else { continue };
            let v: Value = serde_json::from_str(&msg).unwrap_or(Value::Null);
            if v["id"].as_u64() == Some(id) {
                return match v.get("error") {
                    Some(e) => Err(format!("the browser said: {}", text(&e["message"]))),
                    None => Ok(v["result"].clone()),
                };
            }
        }
    }

    /// Runs JavaScript in the page and gives its value.
    pub fn js(&mut self, code: &str) -> Result<Value, String> {
        let r = self.send("Runtime.evaluate", json!({"expression": code, "returnByValue": true, "awaitPromise": true, "userGesture": true}), true)?;
        if let Some(ex) = r.get("exceptionDetails") {
            let said = text(&ex["exception"]["description"]);
            return Err(format!("the page's script failed: {}", if said.is_empty() { text(&ex["text"]) } else { said.lines().next().unwrap_or("").to_string() }));
        }
        Ok(r["result"]["value"].clone())
    }

    /// Asks again and again until the answer is true-ish, the time is up, or Stop.
    fn until(&mut self, code: &str, what: &str, stop: &dyn Fn() -> bool) -> Result<Value, String> {
        let t0 = Instant::now();
        loop {
            // A page that is being swapped for the next one has no place to run the question.
            if let Ok(v) = self.js(code) {
                if crate::expr::truthy(&v) {
                    return Ok(v);
                }
            }
            if stop() {
                return Err("Stopped.".into());
            }
            if t0.elapsed() > self.limit {
                return Err(format!("waited {} seconds for {what}; it did not come", self.limit.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn open(&mut self, url: &str, stop: &dyn Fn() -> bool) -> Result<(), String> {
        let url = if url.contains("://") || url.starts_with("about:") || url.starts_with("data:") { url.to_string() } else { format!("https://{url}") };
        let r = self.send("Page.navigate", json!({"url": url}), true)?;
        if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
            return Err(format!("can't open {url}: {e}"));
        }
        self.until("document.readyState === 'complete'", "the page to finish loading", stop).map(|_| ())
    }

    fn key(&mut self, name: &str) -> Result<(), String> {
        let (key, code, vk, typed) = match name.to_lowercase().as_str() {
            "enter" | "return" => ("Enter", "Enter", 13, "\r"),
            "tab" => ("Tab", "Tab", 9, ""),
            "escape" | "esc" => ("Escape", "Escape", 27, ""),
            "backspace" => ("Backspace", "Backspace", 8, ""),
            "delete" => ("Delete", "Delete", 46, ""),
            "space" => (" ", "Space", 32, " "),
            "up" | "arrowup" => ("ArrowUp", "ArrowUp", 38, ""),
            "down" | "arrowdown" => ("ArrowDown", "ArrowDown", 40, ""),
            "left" | "arrowleft" => ("ArrowLeft", "ArrowLeft", 37, ""),
            "right" | "arrowright" => ("ArrowRight", "ArrowRight", 39, ""),
            "pagedown" => ("PageDown", "PageDown", 34, ""),
            "pageup" => ("PageUp", "PageUp", 33, ""),
            "home" => ("Home", "Home", 36, ""),
            "end" => ("End", "End", 35, ""),
            _ => return Err(format!("'{name}' is not a key this step knows (Enter, Tab, Escape, Backspace, Delete, Space, Up, Down, Left, Right, PageUp, PageDown, Home, End)")),
        };
        let mut down = json!({"type": if typed.is_empty() { "rawKeyDown" } else { "keyDown" }, "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk});
        if !typed.is_empty() {
            down["text"] = json!(typed);
        }
        self.send("Input.dispatchKeyEvent", down, true)?;
        self.send("Input.dispatchKeyEvent", json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk}), true)?;
        Ok(())
    }

    /// One line of the step's list. What it read goes into `got`.
    pub fn act(&mut self, line: &str, got: &mut Value, exec: &crate::engine::Exec) -> Result<(), String> {
        let stop = || exec.stopped();
        let line = line.trim();
        let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let named = |rest: &str, default: &str| -> (String, String) {
            match rest.rsplit_once(" as ") {
                Some((what, name)) if !name.trim().is_empty() && !name.contains(char::is_whitespace) => (what.trim().to_string(), name.trim().to_string()),
                _ => (rest.to_string(), default.to_string()),
            }
        };
        let find = |sel: &str| format!("({FIND})({})", json!(sel));
        match verb.to_lowercase().as_str() {
            "open" | "go" => {
                let url = rest.trim_start_matches("to ").trim();
                crate::perms::net(exec, &if url.contains("://") { url.to_string() } else { format!("https://{url}") })?;
                self.open(url, &stop)
            }
            "back" => self.js("history.back()").map(|_| ()).and_then(|_| {
                std::thread::sleep(Duration::from_millis(300));
                self.until("document.readyState === 'complete'", "the page before", &stop).map(|_| ())
            }),
            "wait" => {
                if let Ok(secs) = rest.trim_end_matches("seconds").trim_end_matches("second").trim().parse::<f64>() {
                    let t0 = Instant::now();
                    while t0.elapsed().as_secs_f64() < secs.min(600.0) {
                        if stop() {
                            return Err("Stopped.".into());
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    return Ok(());
                }
                let what = rest.trim_start_matches("for ").trim();
                self.until(&format!("!!{}", find(what)), &format!("'{what}'"), &stop).map(|_| ())
            }
            "click" => {
                self.until(&format!("!!{}", find(rest)), &format!("'{rest}' to click"), &stop)?;
                let at = self.js(&format!("(() => {{ const e = {}; e.scrollIntoView({{block: 'center', inline: 'center'}}); const r = e.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }})()", find(rest)))?;
                let (x, y) = (at[0].as_f64().unwrap_or(0.0), at[1].as_f64().unwrap_or(0.0));
                for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                    self.send("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { "left" }, "buttons": if kind == "mousePressed" { 1 } else { 0 }, "clickCount": if kind == "mouseMoved" { 0 } else { 1 }}), true)?;
                }
                // A click may lead to another page; give it a moment to begin, then let it finish.
                std::thread::sleep(Duration::from_millis(150));
                self.until("document.readyState === 'complete'", "the page after the click", &stop).map(|_| ())
            }
            "type" => {
                let (words, sel) = rest.rsplit_once(" into ").ok_or("write it as: type WORDS into WHERE")?;
                self.until(&format!("!!{}", find(sel.trim())), &format!("'{}' to type into", sel.trim()), &stop)?;
                self.js(&format!("(() => {{ const e = {}; e.scrollIntoView({{block: 'center'}}); e.focus(); if (e.select) e.select(); else if ('value' in e) e.value = ''; }})()", find(sel.trim())))?;
                self.send("Input.insertText", json!({"text": words}), true).map(|_| ())
            }
            "press" => self.key(rest),
            "select" | "pick" => {
                let (value, sel) = rest.rsplit_once(" in ").ok_or("write it as: select CHOICE in WHERE")?;
                self.until(&format!("!!{}", find(sel.trim())), &format!("'{}'", sel.trim()), &stop)?;
                let ok = self.js(&format!("(() => {{ const e = {}, want = {}; const o = [...e.options].find(o => o.value === want || o.text.trim() === want); if (!o) return false; e.value = o.value; e.dispatchEvent(new Event('input', {{bubbles: true}})); e.dispatchEvent(new Event('change', {{bubbles: true}})); return true; }})()", find(sel.trim()), json!(value.trim())))?;
                if ok != json!(true) {
                    return Err(format!("'{}' has no choice '{}'", sel.trim(), value.trim()));
                }
                Ok(())
            }
            "scroll" => self.js(&match rest.to_lowercase().as_str() {
                "" | "down" => "window.scrollBy(0, innerHeight * 0.9)".to_string(),
                "up" => "window.scrollBy(0, -innerHeight * 0.9)".into(),
                "to the end" | "to end" | "to the bottom" => "window.scrollTo(0, document.documentElement.scrollHeight)".into(),
                "to the top" | "to top" => "window.scrollTo(0, 0)".into(),
                _ => format!("{}.scrollIntoView({{block: 'center'}})", find(rest.trim_start_matches("to ").trim())),
            }).map(|_| ()),
            "read" => {
                let lower = rest.to_lowercase();
                if lower == "page" || lower.starts_with("page as ") {
                    let (_, name) = named(rest, "text");
                    got[name] = self.js("document.body ? document.body.innerText : ''")?;
                } else if lower == "links" || lower.starts_with("links as ") {
                    let (_, name) = named(rest, "links");
                    got[name] = self.js("[...document.querySelectorAll('a[href]')].slice(0, 500).map(a => ({text: a.innerText.trim(), url: a.href})).filter(a => a.text)")?;
                } else if let Some(more) = rest.strip_prefix("all ") {
                    let (sel, name) = named(more, "list");
                    got[name] = self.js(&format!("[...document.querySelectorAll({})].map(e => (e.value !== undefined && e.value !== '' && typeof e.value === 'string' ? e.value : e.innerText || '').trim())", json!(sel)))?;
                } else if let Some(more) = rest.strip_prefix("table ") {
                    let (sel, name) = named(more, "rows");
                    self.until(&format!("!!{}", find(&sel)), &format!("'{sel}'"), &stop)?;
                    got[name] = self.js(&format!("(() => {{ const t = {}; const rows = [...t.querySelectorAll('tr')].map(r => [...r.children].map(c => c.innerText.trim())); const head = rows.shift() || []; return rows.map(r => Object.fromEntries(r.map((c, i) => [head[i] || 'column ' + (i + 1), c]))); }})()", find(&sel)))?;
                } else {
                    let (sel, name) = named(rest, "text");
                    // "href of a.next": an attribute instead of the words.
                    let (attr, sel) = match sel.split_once(" of ") {
                        Some((a, s)) if !a.contains(char::is_whitespace) && !a.contains(['.', '#', '[']) => (Some(a.to_string()), s.trim().to_string()),
                        _ => (None, sel),
                    };
                    self.until(&format!("!!{}", find(&sel)), &format!("'{sel}' to read"), &stop)?;
                    got[name] = self.js(&match attr {
                        Some(a) => format!("(() => {{ const e = {}, a = {}; return a in e && typeof e[a] === 'string' ? e[a] : e.getAttribute(a); }})()", find(&sel), json!(a)),
                        None => format!("(() => {{ const e = {}; return (typeof e.value === 'string' && e.value !== '' ? e.value : e.innerText || '').trim(); }})()", find(&sel)),
                    })?;
                }
                Ok(())
            }
            "run" | "js" => {
                let (code, name) = named(rest, "result");
                got[name] = self.js(&code)?;
                Ok(())
            }
            "screenshot" | "picture" => {
                let (file, name) = named(rest, "picture");
                let file = if file.is_empty() { "~/Pictures/page.png".to_string() } else { file };
                crate::perms::file(exec, &file, true)?;
                let full = file.contains(" whole page");
                let file = file.replace(" whole page", "");
                let shot = self.send("Page.captureScreenshot", json!({"format": if file.ends_with(".jpg") || file.ends_with(".jpeg") { "jpeg" } else { "png" }, "captureBeyondViewport": full}), true)?;
                let bytes = crate::expr::unb64(shot["data"].as_str().unwrap_or("")).ok_or("the browser's picture could not be read")?;
                let path = crate::nodes::path(file.trim());
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                std::fs::write(&path, &bytes).map_err(|e| format!("can't save {}: {e}", path.display()))?;
                got[name] = json!(path.to_string_lossy());
                Ok(())
            }
            "pdf" => {
                let (file, name) = named(rest, "pdf");
                let file = if file.is_empty() { "~/Documents/page.pdf".to_string() } else { file };
                crate::perms::file(exec, &file, true)?;
                let made = self.send("Page.printToPDF", json!({"printBackground": true}), true)?;
                let bytes = crate::expr::unb64(made["data"].as_str().unwrap_or("")).ok_or("the browser's PDF could not be read")?;
                let path = crate::nodes::path(file.trim());
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                std::fs::write(&path, &bytes).map_err(|e| format!("can't save {}: {e}", path.display()))?;
                got[name] = json!(path.to_string_lossy());
                Ok(())
            }
            other => Err(format!("'{other}' is not something this step can do. Use: open, wait, wait for, click, type ... into ..., press, select ... in ..., scroll, read, read all, read table, read page, read links, run, screenshot, pdf, back")),
        }
    }
}

/// Finds one thing on the page: a CSS selector, or `text Some words` / `"Some words"` for
/// what a person would see (buttons and links first, then boxes by their label, then anything).
const FIND: &str = r#"sel => {
  let words = null;
  if (/^text\s+/i.test(sel)) words = sel.replace(/^text\s+/i, '');
  else if (/^".*"$/.test(sel) || /^'.*'$/.test(sel)) words = sel.slice(1, -1);
  if (words === null) { try { return document.querySelector(sel); } catch (e) { words = sel; } }
  const want = words.trim().toLowerCase();
  const seen = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
  const says = e => ((e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('placeholder') || e.getAttribute('title') || '') + '').trim().toLowerCase();
  const pick = list => { const all = [...list].filter(seen); return all.find(e => says(e) === want) || all.filter(e => says(e).includes(want)).sort((a, b) => says(a).length - says(b).length)[0]; };
  const press = pick(document.querySelectorAll('a, button, input[type=submit], input[type=button], [role=button], [role=link], [role=tab], [role=menuitem], summary'));
  if (press) return press;
  for (const l of document.querySelectorAll('label')) {
    if ((l.innerText || '').trim().toLowerCase().includes(want)) { const f = l.control || l.querySelector('input, textarea, select'); if (f) return f; }
  }
  const box = pick(document.querySelectorAll('input, textarea, select'));
  if (box) return box;
  const any = [...document.querySelectorAll('body *')].filter(e => seen(e) && (e.innerText || '').trim().toLowerCase().includes(want));
  return any.sort((a, b) => (a.innerText || '').length - (b.innerText || '').length)[0] || null;
}"#;

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let typed = c.text("program", 0)?;
    let program = program(&typed)?;
    if !typed.trim().is_empty() {
        // The system's own browser needs no leave; a program typed here is like any other.
        crate::perms::program(c.exec, &program)?;
    }
    let limit = Duration::from_secs_f64(c.num("timeout", 0)?.clamp(1.0, 600.0));
    let mut browser = Browser::start(&program, &c.text("profile", 0)?, limit)?;
    let into = c.text("into", 0)?;
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        let steps = c.text("steps", i)?;
        let mut got = json!({});
        for (n, line) in steps.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
            if c.exec.stopped() {
                return Err("Stopped.".into());
            }
            browser.act(line, &mut got, c.exec).map_err(|e| format!("line {} ({}): {e}", n + 1, line.trim()))?;
        }
        got["url"] = browser.js("location.href").unwrap_or(Value::Null);
        got["title"] = browser.js("document.title").unwrap_or(Value::Null);
        let mut item = c.items()[i].as_object().cloned().map(Value::Object).unwrap_or_else(|| json!({}));
        if into.trim().is_empty() {
            for (k, v) in got.as_object().into_iter().flatten() {
                item[k] = v.clone();
            }
        } else {
            item[into.trim()] = got;
        }
        out.push(item);
    }
    Ok(vec![("main".into(), out)])
}
