//! Brings in flows saved by JoyCreate's own engine (crates/joy-flows in JoyCreate): one
//! file, or everything in JoyCreate's flows folder with what its steps remembered. Only the
//! saved format is read. Every kind of step has a match here, and expressions are
//! rewritten from `{{ json.title | trim }}` to `{{ $json.title.trim() }}`.
//!
//! The format: `{name, description, enabled, on_error, steps: [{name, kind, params,
//! disabled, retries, continue_on_error, note, position}], links: [{from, port, to}]}`.
use crate::expr::text;
use crate::store;
use serde_json::{json, Map, Value};

pub fn looks_like(v: &Value) -> bool {
    !v["nodes"].is_array() && v["steps"].as_array().map(|s| !s.is_empty() && s.iter().all(|x| x["kind"].is_string() && x["name"].is_string())).unwrap_or(false)
}

// ---- expressions ----

struct P {
    c: Vec<char>,
    at: usize,
}

impl P {
    fn peek(&self) -> Option<char> {
        self.c.get(self.at).copied()
    }
    fn space(&mut self) {
        while self.peek().map(char::is_whitespace).unwrap_or(false) {
            self.at += 1;
        }
    }
    fn eat(&mut self, ch: char) -> bool {
        self.space();
        if self.peek() == Some(ch) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn ident(&mut self) -> Option<String> {
        self.space();
        let start = self.at;
        while self.peek().map(|c| c.is_alphanumeric() || c == '_' || c == '$').unwrap_or(false) {
            self.at += 1;
        }
        (self.at > start).then(|| self.c[start..self.at].iter().collect())
    }
    fn string(&mut self) -> Result<Option<String>, ()> {
        self.space();
        let Some(q) = self.peek().filter(|c| *c == '"' || *c == '\'') else { return Ok(None) };
        self.at += 1;
        let mut s = String::new();
        loop {
            match self.peek() {
                None => return Err(()),
                Some('\\') => {
                    self.at += 1;
                    match self.peek() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some(c) => s.push(c),
                        None => {}
                    }
                    self.at += 1;
                }
                Some(c) if c == q => {
                    self.at += 1;
                    return Ok(Some(s));
                }
                Some(c) => {
                    s.push(c);
                    self.at += 1;
                }
            }
        }
    }
    fn number(&mut self) -> Option<String> {
        self.space();
        let start = self.at;
        if self.peek() == Some('-') {
            self.at += 1;
        }
        while self.peek().map(|c| c.is_ascii_digit() || c == '.').unwrap_or(false) {
            self.at += 1;
        }
        let t: String = self.c[start..self.at].iter().collect();
        if t.parse::<f64>().is_ok() {
            Some(t)
        } else {
            self.at = start;
            None
        }
    }
    /// A quoted text or a number, written our way.
    fn literal(&mut self) -> Result<Option<String>, ()> {
        if let Some(s) = self.string()? {
            return Ok(Some(Value::String(s).to_string()));
        }
        Ok(self.number())
    }
}

fn plain_name(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.chars().next().unwrap().is_ascii_digit()
}

fn key(k: &str) -> String {
    if plain_name(k) {
        format!(".{k}")
    } else {
        format!("[{}]", Value::String(k.to_string()))
    }
}

/// One expression (the part between `{{` and `}}`) in Joy Flow's form, or Err when it
/// isn't in JoyCreate's own small language (there it ran as JavaScript).
fn one(src: &str, trigger: &str) -> Result<String, ()> {
    let mut p = P { c: src.chars().collect(), at: 0 };
    let mut out = if let Some(lit) = p.literal()? {
        if lit.starts_with('-') {
            format!("({lit})")
        } else {
            lit
        }
    } else {
        let root = p.ident().ok_or(())?;
        let mut o = match root.as_str() {
            "json" | "item" | "$json" => "$json".to_string(),
            "items" | "input" => "$items".to_string(),
            "index" | "$index" => "$index".to_string(),
            "now" | "$now" => "$nowLocal".to_string(),
            "today" | "$today" => "$today".to_string(),
            "timestamp" => "$timestamp".to_string(),
            "true" | "false" | "null" => root.clone(),
            "trigger" => format!("$node[{}]", Value::String(trigger.to_string())),
            "steps" => {
                let name = if p.eat('.') {
                    p.ident()
                } else if p.eat('[') {
                    let n = p.string()?;
                    if !p.eat(']') {
                        return Err(());
                    }
                    n
                } else {
                    None
                };
                format!("$node[{}]", Value::String(name.ok_or(())?))
            }
            "secret" | "secrets" => {
                let name = if p.eat('.') {
                    p.ident()
                } else if p.eat('[') {
                    let n = p.string()?;
                    if !p.eat(']') {
                        return Err(());
                    }
                    n
                } else {
                    None
                };
                let name = name.ok_or(())?;
                if plain_name(&name) {
                    format!("$secret.{name}")
                } else {
                    format!("$secret[{}]", Value::String(name))
                }
            }
            _ => return Err(()),
        };
        loop {
            p.space();
            if p.eat('.') {
                let k = p.ident().ok_or(())?;
                o += &if k == "len" { ".length".to_string() } else { key(&k) };
            } else if p.eat('[') {
                let k = p.literal()?.ok_or(())?;
                if !p.eat(']') {
                    return Err(());
                }
                o += &format!("[{k}]");
            } else {
                break;
            }
        }
        o
    };
    loop {
        if p.eat('|') {
            let name = p.ident().ok_or(())?;
            let mut a: Vec<String> = Vec::new();
            while p.eat(':') {
                a.push(p.literal()?.ok_or(())?);
            }
            let arg = |i: usize, d: &str| a.get(i).cloned().unwrap_or_else(|| d.to_string());
            out += &match name.as_str() {
                "upper" | "lower" | "trim" | "keys" | "reverse" | "sum" | "first" | "last" | "strip_html" | "urlencode" | "slug" | "parse_json" => format!(".{name}()"),
                "len" | "length" | "count" => ".length()".to_string(),
                "json" => ".toJson()".to_string(),
                "string" | "text" => ".text()".to_string(),
                "number" => ".asNumber()".to_string(),
                "default" => format!(".ifEmpty({})", arg(0, "null")),
                "truncate" => format!(".truncate({})", arg(0, "100")),
                "join" => format!(".join({})", arg(0, "\", \"")),
                "split" => format!(".split({}).compact()", arg(0, "\",\"")),
                "round" => format!(".round({})", arg(0, "0")),
                "replace" => format!(".replace({}, {})", arg(0, "\"\""), arg(1, "\"\"")),
                "date" => format!(".date({})", arg(0, "\"%Y-%m-%d\"")),
                _ => return Err(()),
            };
        } else if p.eat('?') {
            if !p.eat('?') {
                return Err(());
            }
            let rest: String = p.c[p.at..].iter().collect();
            return Ok(format!("{out}.ifEmpty({})", one(&rest, trigger)?));
        } else {
            p.space();
            return if p.at < p.c.len() { Err(()) } else { Ok(out) };
        }
    }
}

struct Tr<'a> {
    trigger: &'a str,
    /// Expressions that were JavaScript in JoyCreate and are kept as they were.
    kept: Vec<String>,
}

impl Tr<'_> {
    fn text(&mut self, t: &str) -> String {
        if !t.contains("{{") {
            return t.to_string();
        }
        let mut out = String::new();
        let mut rest = t;
        while let Some(start) = rest.find("{{") {
            out += &rest[..start];
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out += &rest[start..];
                return out;
            };
            let inner = &after[..end];
            match one(inner, self.trigger) {
                Ok(o) => out += &format!("{{{{ {o} }}}}"),
                Err(()) => {
                    // n8n-style JavaScript: the common forms have a match, the rest is kept to look at.
                    let js = inner.replace(".item.json", ".json").replace(".first().json", ".first").replace(".last().json", ".last").replace("$input.all()", "$items").replace("$('", "$(\"").replace("')", "\")");
                    self.kept.push(inner.trim().to_string());
                    out += &format!("{{{{{js}}}}}");
                }
            }
            rest = &after[end + 2..];
        }
        out + rest
    }
    fn value(&mut self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.value(x)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), self.value(x))).collect()),
            o => o.clone(),
        }
    }
}

/// One expression, for the tests and for anyone curious.
#[cfg(test)]
pub fn expression(src: &str) -> Option<String> {
    one(src, "Start").ok()
}

// ---- steps ----

fn op(joy: &str) -> &'static str {
    match joy {
        "equals" | "eq" | "==" => "equals",
        "not_equals" | "ne" | "!=" => "does not equal",
        "gt" | ">" => "is greater than",
        "gte" | ">=" => "is at least",
        "lt" | "<" => "is less than",
        "lte" | "<=" => "is at most",
        "contains" => "contains",
        "not_contains" => "does not contain",
        "starts_with" => "starts with",
        "ends_with" => "ends with",
        "matches" => "matches",
        "is_empty" => "is empty",
        "not_empty" | "exists" => "is not empty",
        "is_true" => "is true",
        "is_false" => "is false",
        _ => "equals",
    }
}

fn on(v: &Value) -> bool {
    v == &json!(true) || v.as_str().map(|s| s.eq_ignore_ascii_case("true") || s == "1" || s.eq_ignore_ascii_case("yes")).unwrap_or(false)
}

fn filled<'a>(v: &'a Value, or: &'a str) -> &'a str {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(or)
}

/// A file of a flow: JoyCreate kept relative ones in its flows/files folder.
fn file(path: &Value) -> Value {
    let p = text(path);
    let t = p.trim();
    let absolute = t.starts_with('/') || t.starts_with('~') || t.starts_with("\\\\") || t.starts_with("{{") || t.chars().nth(1) == Some(':');
    if absolute || t.is_empty() {
        return json!(p);
    }
    json!(format!("{}/{t}", store::joycreate_data().join("flows").join("files").to_string_lossy().replace('\\', "/")))
}

/// The tests of an If or Filter as our settings.
fn tests(p: &Value) -> Map<String, Value> {
    let list: Vec<Value> = p["conditions"].as_array().into_iter().flatten().map(|c| json!({"left": c["left"], "op": op(c["op"].as_str().unwrap_or("equals")), "right": c["right"]})).collect();
    let mut m = Map::new();
    match list.len() {
        0 => {
            m.insert("left".into(), json!(true));
            m.insert("op".into(), json!("is true"));
        }
        1 => {
            m.insert("left".into(), list[0]["left"].clone());
            m.insert("op".into(), list[0]["op"].clone());
            m.insert("right".into(), list[0]["right"].clone());
        }
        _ => {
            m.insert("conditions".into(), Value::Array(list));
            let any = p["combine"].as_str().map(|c| c.eq_ignore_ascii_case("or") || c.eq_ignore_ascii_case("any")).unwrap_or(false);
            m.insert("combine".into(), json!(if any { "any passes" } else { "all pass" }));
        }
    }
    m
}

/// Our kind and settings for one of JoyCreate's steps. `p` is already rewritten.
fn step(kind: &str, p: &Value, name: &str, said: &mut Vec<String>) -> (&'static str, Value) {
    match kind {
        "manual" => ("trigger.manual", json!({"data": if p["sample"].is_null() { json!({}) } else { p["sample"].clone() }})),
        "schedule" => {
            if let Some(line) = p["cron"].as_str().filter(|c| !c.trim().is_empty()) {
                ("trigger.schedule", json!({"mode": "cron", "cron": line.trim()}))
            } else if let Some(at) = p["daily_at"].as_str().filter(|c| !c.trim().is_empty()) {
                let days = p["weekdays"].as_str().unwrap_or("").trim();
                if days.is_empty() {
                    ("trigger.schedule", json!({"mode": "daily", "time": at.trim()}))
                } else {
                    ("trigger.schedule", json!({"mode": "weekly", "time": at.trim(), "days": days}))
                }
            } else {
                ("trigger.schedule", json!({"mode": "every", "every": crate::expr::to_number(&p["every_minutes"]).unwrap_or(15.0).max(1.0), "unit": "minutes"}))
            }
        }
        "webhook" => {
            let path = filled(&p["path"], "hook");
            said.push(format!("\"{name}\": its address is now http://127.0.0.1:5670/webhook/{path} (the old /hook/{path} form is answered too, on Joy Flow's port)."));
            let method = match p["method"].as_str().unwrap_or("POST").to_uppercase().as_str() {
                "GET" => "GET",
                "ANY" => "any",
                _ => "POST",
            };
            ("trigger.webhook", json!({"path": path, "method": method, "respond": if p["respond"] == "immediately" { "at once" } else { "when finished" }, "secret": p["token"].as_str().unwrap_or("")}))
        }
        "rss" => ("trigger.rss", json!({"url": p["url"], "every": crate::expr::to_number(&p["every_minutes"]).unwrap_or(15.0).max(1.0)})),
        "http" => {
            let mut m = json!({"method": filled(&p["method"], "GET").to_uppercase(), "url": p["url"], "query": if p["query"].is_null() { json!({}) } else { p["query"].clone() },
                "headers": if p["headers"].is_null() { json!({}) } else { p["headers"].clone() }, "body": if p["body"].is_null() { json!("") } else { p["body"].clone() },
                "timeout": crate::expr::to_number(&p["timeout_seconds"]).unwrap_or(60.0), "fail": !on(&p["ok_on_error"]), "at_once": crate::expr::to_number(&p["parallel"]).unwrap_or(1.0).clamp(1.0, 16.0)});
            if p["output"] == "body" {
                m["give"] = json!("just the body");
            }
            ("http.request", m)
        }
        "ai" => {
            said.push(format!("\"{name}\" asked JoyCreate's AI. Here it asks the AI on this computer (Joy Engine) unless you pick an AI connection in the step."));
            ("ai.ask", json!({"prompt": p["prompt"], "system": p["system"].as_str().unwrap_or(""), "json": p["output"] == "json", "into": filled(&p["field"], "text"), "once": on(&p["all_items"]),
                "at_once": crate::expr::to_number(&p["parallel"]).unwrap_or(1.0).clamp(1.0, 16.0)}))
        }
        "notify" => ("sys.notify", json!({"title": p["title"].as_str().unwrap_or(""), "body": p["body"].as_str().unwrap_or(""), "once": on(&p["all_items"])})),
        "file_write" => ("file.write", json!({"path": file(&p["path"]), "content": p["content"].as_str().unwrap_or(""), "how": if on(&p["append"]) { "add to the end" } else { "replace" }})),
        "file_read" => {
            let path = file(&p["path"]);
            let as_json = text(&path).trim().to_lowercase().ends_with(".json");
            ("file.read", json!({"path": path, "as": if as_json { "json" } else { "text" }, "into": filled(&p["field"], "content")}))
        }
        "tool" => ("joy.tool", json!({"tool": p["tool"], "args": if p["args"].is_null() { json!({}) } else { p["args"].clone() }, "into": filled(&p["field"], "result")})),
        "approve" => {
            let minutes = crate::expr::to_number(&p["timeout_minutes"]).unwrap_or(1440.0).clamp(1.0, 43_200.0);
            ("logic.approve", json!({"title": "Approve this?", "message": p["message"].as_str().unwrap_or(""), "timeout_hours": 0, "timeout_minutes": minutes, "on_timeout": if p["on_timeout"] == "approve" { "approve" } else { "decline" }}))
        }
        "run_flow" => ("flow.run", json!({"workflow": p["flow"], "how": "once per item"})),
        "respond" => ("flow.respond", json!({"status": crate::expr::to_number(&p["status"]).unwrap_or(200.0), "body": if p["body"].is_null() { json!("{{ $items.length == 1 ? $json : $items }}") } else { p["body"].clone() }, "headers": {}})),
        "if" => ("logic.if", Value::Object(tests(p))),
        "filter" => ("data.filter", Value::Object(tests(p))),
        "switch" => {
            let cases: Vec<Value> = p["cases"].as_array().cloned().unwrap_or_default();
            let mut m = json!({"value": p["value"]});
            for (i, c) in cases.iter().take(4).enumerate() {
                m[format!("case{}", i + 1)] = c.clone();
            }
            if cases.len() > 4 {
                // JoyCreate stopped at four; the rest went to "other". Here they get their own paths.
                m["more"] = json!(cases[4..].iter().map(text).collect::<Vec<_>>().join("\n"));
                said.push(format!("\"{name}\" had more than four cases; JoyCreate sent the fifth and later ones down the last path. Here each has its own path (5, 6...), not connected to anything yet."));
            }
            ("logic.switch", m)
        }
        "merge" => ("logic.merge", json!({"how": match p["mode"].as_str().unwrap_or("append") {
            "zip" => "pair up by position",
            "by_field" => "pair up by a field",
            _ => "one after the other",
        }, "field": p["field"].as_str().unwrap_or("")})),
        "set" => ("data.set", json!({"fields": p["fields"].as_object().map(|o| o.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>()).unwrap_or_default(), "keep": p["keep"].as_bool().unwrap_or(true), "remove": ""})),
        "split" => ("data.split", json!({"field": filled(&p["field"], "body"), "keep": false})),
        "aggregate" => ("data.aggregate", json!({"into": filled(&p["field"], "items"), "field": p["pick"].as_str().unwrap_or("").trim()})),
        "limit" => ("data.limit", json!({"count": crate::expr::to_number(&p["max"]).unwrap_or(10.0).max(0.0), "from": if on(&p["from_end"]) { "the end" } else { "the start" }})),
        "sort" => ("data.sort", json!({"field": p["field"].as_str().unwrap_or(""), "order": if on(&p["descending"]) { "largest first" } else { "smallest first" }})),
        "dedupe" => ("data.dedupe", json!({"field": p["field"].as_str().unwrap_or("").trim(), "remember": on(&p["remember"])})),
        "extract" => ("html.extract", json!({"field": filled(&p["field"], "body"), "selectors": if p["selectors"].is_null() { json!({}) } else { p["selectors"].clone() }, "text_only": on(&p["text_only"])})),
        "date" => ("data.date", json!({"value": if p["value"].is_null() { json!("") } else { p["value"].clone() }, "add_minutes": if p["add_minutes"].is_null() { json!(0) } else { p["add_minutes"].clone() },
            "format": filled(&p["format"], "%Y-%m-%d %H:%M"), "into": filled(&p["field"], "date")})),
        "code" => {
            let code = p["code"].as_str().unwrap_or("");
            if code.contains("await ") || code.contains("require(") {
                said.push(format!("\"{name}\" is code that waits for something or loads a module. Joy Flow's code box has no network, files or modules; move that part into a Web request or file step."));
            }
            ("code.js", json!({"mode": if on(&p["each_item"]) { "once per item" } else { "once for all items" }, "code": code}))
        }
        "wait" => ("logic.wait", json!({"seconds": crate::expr::to_number(&p["seconds"]).unwrap_or(1.0).clamp(0.0, 86_400.0), "unit": "seconds"})),
        "noop" => ("logic.noop", json!({})),
        "n8n" => {
            said.push(format!("\"{name}\" was an n8n step JoyCreate could not run ({}). It is kept as a step that does nothing; replace it.", text(&p["type"])));
            ("logic.noop", json!({}))
        }
        other => {
            said.push(format!("\"{name}\" is a kind of step Joy Flow doesn't know ({other}). It is kept as a step that does nothing, with its settings."));
            ("logic.noop", json!({}))
        }
    }
}

/// The name of output number `port` of a step.
fn out_name(kind: &str, p: &Value, port: u64) -> String {
    match (kind, port) {
        ("if", 0) => "true".into(),
        ("if", _) => "false".into(),
        ("approve", 0) => "approved".into(),
        ("approve", _) => "declined".into(),
        ("switch", n) => {
            // JoyCreate had at most four cases, then "other".
            let cases = p["cases"].as_array().map(|a| a.len()).unwrap_or(0).min(4) as u64;
            if n < cases {
                format!("case{}", n + 1)
            } else {
                "else".into()
            }
        }
        _ => "main".into(),
    }
}

/// A JoyCreate flow as a Joy Flow workflow, and what the person should know about it.
pub fn convert(v: &Value) -> Result<(Value, Vec<String>), String> {
    let steps = v["steps"].as_array().ok_or("this isn't a JoyCreate flow (it has no steps)")?;
    let mut said: Vec<String> = Vec::new();
    let trigger = steps.iter().find(|s| matches!(s["kind"].as_str().unwrap_or(""), "manual" | "schedule" | "webhook" | "rss")).map(|s| text(&s["name"])).unwrap_or_default();
    let mut tr = Tr { trigger: &trigger, kept: Vec::new() };
    // Ids: s1, s2... Names stay, because expressions read steps by name.
    let id_of = |name: &str| steps.iter().position(|s| s["name"] == name).map(|i| format!("s{}", i + 1));
    let placed = steps.iter().any(|s| s["position"].as_array().map(|p| p.iter().any(|n| n.as_f64().unwrap_or(0.0) != 0.0)).unwrap_or(false));
    let mut nodes = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let (kind, name) = (s["kind"].as_str().unwrap_or(""), text(&s["name"]));
        let params = tr.value(&s["params"]);
        let (ty, p) = step(kind, &params, &name, &mut said);
        let pos = if placed { json!([s["position"][0].as_f64().unwrap_or(0.0).round(), s["position"][1].as_f64().unwrap_or(0.0).round()]) } else { json!([80 + 280 * i as i64, 120]) };
        let mut n = json!({"id": format!("s{}", i + 1), "type": ty, "name": name, "params": p, "pos": pos});
        if s["disabled"] == true {
            n["disabled"] = json!(true);
        }
        if let Some(r) = s["retries"].as_u64().filter(|r| *r > 0) {
            n["retry"] = json!({"times": r.min(10), "wait_ms": 1000});
        }
        if s["continue_on_error"] == true {
            n["on_error"] = json!("continue");
        }
        if let Some(note) = s["note"].as_str().filter(|t| !t.trim().is_empty()) {
            n["note"] = json!(note);
        }
        if ty == "logic.noop" && !matches!(kind, "noop") {
            n["was"] = json!({"kind": kind, "params": s["params"]});
        }
        nodes.push(n);
    }
    let mut edges = Vec::new();
    let mut into_merge: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for l in v["links"].as_array().into_iter().flatten() {
        let (from, to) = (text(&l["from"]), text(&l["to"]));
        let (Some(a), Some(b)) = (id_of(&from), id_of(&to)) else { continue };
        let src = steps.iter().find(|s| s["name"] == from.as_str()).unwrap();
        let dst = steps.iter().find(|s| s["name"] == to.as_str()).unwrap();
        let input = if dst["kind"] == "merge" {
            // JoyCreate joined any number of branches; here the first is A and the others arrive at B.
            let n = into_merge.entry(to.clone()).or_insert(0);
            *n += 1;
            if *n == 1 {
                "a"
            } else {
                "b"
            }
        } else {
            "main"
        };
        edges.push(json!({"from": a, "out": out_name(src["kind"].as_str().unwrap_or(""), &src["params"], l["port"].as_u64().unwrap_or(0)), "to": b, "in": input}));
    }
    for (name, n) in &into_merge {
        if *n > 2 && steps.iter().any(|s| s["name"] == name.as_str() && s["params"]["mode"].as_str().map(|m| m != "append").unwrap_or(false)) {
            said.push(format!("\"{name}\" joined {n} branches by pairing them up. Joy Flow pairs two inputs (A and B); the second and later branches all arrive at B, so look at this step."));
        }
    }
    if v["enabled"] == true {
        said.push("It was switched on in JoyCreate. It arrives switched off; switch it on here when you have looked at it, and switch the old one off so it doesn't run twice.".into());
    }
    tr.kept.sort();
    tr.kept.dedup();
    for k in &tr.kept {
        said.push(format!("The expression {{{{ {k} }}}} was JavaScript in JoyCreate. It is kept as written; check that it still gives what you expect."));
    }
    for n in v["notes"].as_array().into_iter().flatten() {
        said.push(text(n));
    }
    let mut wf = json!({"name": filled(&v["name"], "Flow from JoyCreate"), "about": v["description"].as_str().unwrap_or(""), "nodes": nodes, "edges": edges, "active": false,
        "from": {"app": "JoyCreate", "id": v["id"], "was_on": v["enabled"] == true}});
    if let Some(h) = v["on_error"].as_str().filter(|h| !h.trim().is_empty()) {
        wf["settings"] = json!({"on_error": h.trim()});
    }
    Ok((wf, said))
}

/// Brings in every flow in JoyCreate's flows folder (`DIR/flows/*.json`), with what its
/// "Remove duplicates" steps and feeds remembered (`DIR/state/ID.json`). A flow that was
/// brought in before is left alone. Gives one line per flow.
pub fn import_folder(dir: &std::path::Path) -> Result<Vec<String>, String> {
    let folder = dir.join("flows");
    let mut files: Vec<_> = std::fs::read_dir(&folder).map_err(|e| format!("can't read {}: {e}", folder.display()))?.flatten().map(|e| e.path()).filter(|p| p.extension().map(|x| x == "json").unwrap_or(false)).collect();
    files.sort();
    let have: Vec<String> = store::workflows().iter().filter(|w| w["from"]["app"] == "JoyCreate").map(|w| text(&w["from"]["id"])).collect();
    let mut lines = Vec::new();
    for f in files {
        let Some(flow) = store::read_json(&f).filter(looks_like) else {
            lines.push(format!("skipped {} (not a flow)", f.display()));
            continue;
        };
        let old_id = text(&flow["id"]);
        if !old_id.is_empty() && have.contains(&old_id) {
            lines.push(format!("already here: '{}'", text(&flow["name"])));
            continue;
        }
        let (wf, said) = convert(&flow)?;
        let saved = store::save_workflow(wf)?;
        let new_id = text(&saved["id"]);
        // What it remembered comes along, so nothing is sent or shown twice.
        if let Some(state) = store::read_json(&dir.join("state").join(format!("{old_id}.json"))).filter(|_| store::safe_id(&old_id)) {
            let mut seen = json!({});
            for n in saved["nodes"].as_array().into_iter().flatten() {
                if let Some(list) = state[format!("seen:{}", text(&n["name"]))].as_array() {
                    seen[text(&n["id"])] = json!(list);
                }
                if n["type"] == "trigger.rss" {
                    if let Some(list) = state["feed_seen"].as_array() {
                        let file = store::home().join("feeds.json");
                        let mut all = store::read_json(&file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
                        all[format!("{new_id}/{}", text(&n["id"]))] = json!(list);
                        store::write_json(&file, &all)?;
                    }
                }
            }
            if seen.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
                store::write_json(&store::home().join("seen").join(format!("{new_id}.json")), &seen)?;
            }
        }
        lines.push(format!("brought in '{}' as {new_id} ({} steps, switched off){}", text(&saved["name"]), saved["nodes"].as_array().map(|n| n.len()).unwrap_or(0), said.iter().map(|s| format!("\n    - {s}")).collect::<String>()));
    }
    Ok(lines)
}
