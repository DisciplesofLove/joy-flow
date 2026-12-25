//! An app from a service's own API description (OpenAPI 3 or Swagger 2, as JSON or YAML),
//! and an app from a tool server (MCP). Either way the result is an app like the
//! ready-made ones: a name, how to connect, and actions with the details each one takes.
use crate::expr::text;
use serde_json::{json, Map, Value};

const MOST_ACTIONS: usize = 400;

/// JSON, or YAML turned into the same shape (YAML allows keys that aren't text, such as
/// the answer codes 200 and 404; they become text).
pub fn read(description: &str) -> Result<Value, String> {
    let t = description.trim_start_matches('\u{feff}').trim();
    if t.starts_with('{') {
        return serde_json::from_str(t).map_err(|e| format!("the API description is not valid JSON: {e}"));
    }
    fn conv(y: serde_yaml::Value) -> Value {
        match y {
            serde_yaml::Value::Null => Value::Null,
            serde_yaml::Value::Bool(b) => json!(b),
            serde_yaml::Value::Number(n) => n.as_i64().map(|i| json!(i)).or_else(|| n.as_f64().map(|f| json!(f))).unwrap_or(Value::Null),
            serde_yaml::Value::String(s) => json!(s),
            serde_yaml::Value::Sequence(a) => Value::Array(a.into_iter().map(conv).collect()),
            serde_yaml::Value::Mapping(m) => Value::Object(
                m.into_iter()
                    .map(|(k, v)| {
                        let key = match k {
                            serde_yaml::Value::String(s) => s,
                            serde_yaml::Value::Number(n) => n.to_string(),
                            serde_yaml::Value::Bool(b) => b.to_string(),
                            o => serde_yaml::to_string(&o).unwrap_or_default().trim().to_string(),
                        };
                        (key, conv(v))
                    })
                    .collect(),
            ),
            serde_yaml::Value::Tagged(t) => conv(t.value),
        }
    }
    let y: serde_yaml::Value = serde_yaml::from_str(t).map_err(|e| format!("the API description can't be read (it should be OpenAPI as JSON or YAML): {e}"))?;
    Ok(conv(y))
}

/// Follows `$ref` inside the description (a few steps deep at most).
fn deref<'a>(spec: &'a Value, v: &'a Value) -> &'a Value {
    let mut v = v;
    for _ in 0..8 {
        let Some(r) = v["$ref"].as_str().and_then(|r| r.strip_prefix("#/")) else { break };
        let mut at = spec;
        for part in r.split('/') {
            at = &at[part.replace("~1", "/").replace("~0", "~").as_str()];
        }
        v = at;
    }
    v
}

/// The properties of an object schema, with `allOf` parts folded in.
fn properties(spec: &Value, schema: &Value, depth: u8) -> (Map<String, Value>, Vec<String>) {
    let s = deref(spec, schema);
    let mut props = Map::new();
    let mut required: Vec<String> = s["required"].as_array().into_iter().flatten().map(text).collect();
    for (k, v) in s["properties"].as_object().into_iter().flatten() {
        props.insert(k.clone(), deref(spec, v).clone());
    }
    if depth < 4 {
        for part in s["allOf"].as_array().into_iter().flatten() {
            let (p, r) = properties(spec, part, depth + 1);
            props.extend(p);
            required.extend(r);
        }
    }
    (props, required)
}

fn kind_of(schema: &Value) -> &str {
    match &schema["type"] {
        Value::String(s) => s.as_str(),
        // OpenAPI 3.1 allows ["string", "null"].
        Value::Array(a) => a.iter().filter_map(|t| t.as_str()).find(|t| *t != "null").unwrap_or(""),
        _ if schema["properties"].is_object() => "object",
        _ if schema["items"].is_object() => "array",
        _ => "",
    }
}

fn sample(schema: &Value) -> String {
    for k in ["example", "default"] {
        match &schema[k] {
            Value::Null => {}
            Value::String(s) => return s.clone(),
            v => return v.to_string(),
        }
    }
    String::new()
}

fn words(id: &str) -> String {
    // getUserById, get_user_by_id, get-user -> "Get user by id"
    let mut out = String::new();
    let mut last_lower = false;
    for c in id.chars() {
        if c == '_' || c == '-' || c == '.' || c == '/' {
            out.push(' ');
            last_lower = false;
        } else if c.is_uppercase() && last_lower {
            out.push(' ');
            out.extend(c.to_lowercase());
            last_lower = false;
        } else {
            last_lower = c.is_lowercase() || c.is_ascii_digit();
            out.push(c);
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut c = out.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => out,
    }
}

fn short(s: &str, n: usize) -> String {
    let line = s.lines().next().unwrap_or("").trim().trim_end_matches('.');
    if line.chars().count() <= n {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(n - 1).collect::<String>().trim_end())
    }
}

/// Where the service lives: OpenAPI 3 `servers`, or Swagger 2 `host` + `basePath`.
fn base(spec: &Value, from: &str) -> String {
    if let Some(s) = spec["servers"].as_array().and_then(|s| s.first()) {
        let mut url = text(&s["url"]);
        for (k, v) in s["variables"].as_object().into_iter().flatten() {
            url = url.replace(&format!("{{{k}}}"), &text(&v["default"]));
        }
        if url.starts_with('/') {
            // An address without a host is on the host the description came from.
            let origin_end = from.find("://").map(|i| from[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(from.len())).unwrap_or(0);
            url = format!("{}{url}", &from[..origin_end]);
        }
        return url.trim_end_matches('/').to_string();
    }
    if spec["openapi"].is_string() && !from.is_empty() {
        // OpenAPI 3 without servers means "/" on the host the description came from.
        let origin_end = from.find("://").map(|i| from[i + 3..].find('/').map(|j| i + 3 + j).unwrap_or(from.len())).unwrap_or(0);
        return from[..origin_end].to_string();
    }
    if let Some(host) = spec["host"].as_str() {
        // No scheme named: https, unless both the description and the service are on this
        // computer and the description came over http, so saved sign-ins never cross the network in the clear.
        let local = |h: &str| {
            let h = h.rsplit_once(':').filter(|(a, port)| !a.ends_with(':') && port.chars().all(|c| c.is_ascii_digit())).map(|(a, _)| a).unwrap_or(h);
            matches!(h.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "[::1]")
        };
        let from_host = from.strip_prefix("http://").map(|r| r.split(['/', '?', '#']).next().unwrap_or(""));
        let plain = from_host.map(local).unwrap_or(false) && local(host);
        let scheme = spec["schemes"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).find(|s| *s == "https").or(spec["schemes"][0].as_str()).unwrap_or(if plain { "http" } else { "https" });
        return format!("{scheme}://{host}{}", text(&spec["basePath"]).trim_end_matches('/'));
    }
    if spec["swagger"].is_string() {
        // Swagger 2 without a host: the service is on the host (and scheme) the description came from.
        if let Some(i) = from.find("://").map(|i| i + 3) {
            let end = from[i..].find(['/', '?', '#']).map(|j| i + j).unwrap_or(from.len());
            return format!("{}{}", &from[..end], text(&spec["basePath"]).trim_end_matches('/'));
        }
    }
    String::new()
}

/// A sentence on which kind of connection the service wants.
fn connection(spec: &Value) -> String {
    let schemes = if spec["components"]["securitySchemes"].is_object() { &spec["components"]["securitySchemes"] } else { &spec["securityDefinitions"] };
    let mut out: Vec<String> = Vec::new();
    for s in schemes.as_object().into_iter().flatten().map(|(_, s)| deref(spec, s)) {
        let line = match (s["type"].as_str().unwrap_or(""), s["scheme"].as_str().unwrap_or("").to_lowercase().as_str(), s["in"].as_str().unwrap_or("")) {
            ("http", "bearer", _) => "API key (Bearer token)".to_string(),
            ("http", "basic", _) | ("basic", _, _) => "User name and password".to_string(),
            ("apiKey", _, "header") => format!("Custom header named {}", text(&s["name"])),
            ("apiKey", _, "query") => format!("Key in the address named {}", text(&s["name"])),
            ("oauth2", _, _) | ("openIdConnect", _, _) => "OAuth 2 (or an API key as a Bearer token, if the service gives one)".to_string(),
            _ => continue,
        };
        if !out.contains(&line) {
            out.push(line);
        }
    }
    if out.is_empty() {
        "none, or what the service's own pages say".into()
    } else {
        out.join(", or ")
    }
}

/// Which field of an answer holds the list, when the answer is (or wraps) a list.
fn list_in(spec: &Value, op: &Value) -> Option<String> {
    let ok = ["200", "201", "default"].iter().map(|c| &op["responses"][*c]).find(|r| r.is_object())?;
    let ok = deref(spec, ok);
    let schema = if ok["content"].is_object() { ok["content"].as_object()?.iter().find(|(k, _)| k.contains("json")).map(|(_, v)| &v["schema"])? } else { &ok["schema"] };
    let s = deref(spec, schema);
    if kind_of(s) == "array" {
        return Some(String::new());
    }
    let (props, _) = properties(spec, s, 0);
    let lists: Vec<&String> = props.iter().filter(|(_, v)| kind_of(v) == "array").map(|(k, _)| k).collect();
    match lists.as_slice() {
        [one] => Some((*one).clone()),
        many => ["data", "items", "results", "records", "value", "entries", "list"].iter().find(|n| many.iter().any(|m| m == *n)).map(|n| n.to_string()),
    }
}

/// The app an API description makes. `from` is the address it was fetched from (empty
/// for pasted text); `name` overrides the description's title.
pub fn app_from(spec: &Value, name: &str, from: &str) -> Result<Value, String> {
    if !spec["paths"].is_object() {
        return Err("that is not an API description: it has no list of paths (OpenAPI 3 or Swagger 2 is needed)".into());
    }
    let title = if name.trim().is_empty() { text(&spec["info"]["title"]) } else { name.trim().to_string() };
    if title.trim().is_empty() {
        return Err("the API description has no title: give the app a name".into());
    }
    let base = base(spec, from);
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err("the API description doesn't say where the service is (no server address): it can't be used as it is".into());
    }
    let mut ops: Vec<Value> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut skipped = 0;
    for (path, item) in spec["paths"].as_object().unwrap() {
        let item = deref(spec, item);
        for method in ["get", "post", "put", "patch", "delete"] {
            let op = &item[method];
            if !op.is_object() || op["deprecated"] == true {
                continue;
            }
            if ops.len() >= MOST_ACTIONS {
                skipped += 1;
                continue;
            }
            let mut name = match (op["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()), op["operationId"].as_str()) {
                (Some(s), _) => short(s, 70),
                (None, Some(id)) => short(&words(id), 70),
                _ => format!("{} {path}", method.to_uppercase()),
            };
            if names.contains(&name) {
                name = format!("{name} ({} {path})", method.to_uppercase());
            }
            names.push(name.clone());
            // Details, with the must-fill ones first.
            let mut must: Vec<(String, String)> = Vec::new();
            let mut may: Vec<(String, String)> = Vec::new();
            let mut types = Map::new();
            let mut query = Map::new();
            let mut headers = Map::new();
            let mut form = Map::new();
            let mut body = Value::Null;
            let mut add = |name: &str, schema: &Value, required: bool, types: &mut Map<String, Value>| {
                let kind = kind_of(schema).to_string();
                if matches!(kind.as_str(), "integer" | "number" | "boolean" | "array" | "object") {
                    types.insert(name.to_string(), json!(kind));
                }
                let list = if required { &mut must } else { &mut may };
                if !list.iter().any(|(n, _)| n == name) {
                    list.push((name.to_string(), sample(schema)));
                }
            };
            let params: Vec<&Value> = item["parameters"].as_array().into_iter().flatten().chain(op["parameters"].as_array().into_iter().flatten()).map(|p| deref(spec, p)).collect();
            for p in &params {
                let pname = text(&p["name"]);
                if pname.is_empty() || pname.contains(['{', '}', ' ']) {
                    continue;
                }
                let schema = if p["schema"].is_object() { deref(spec, &p["schema"]) } else { *p };
                match p["in"].as_str().unwrap_or("") {
                    "path" => add(&pname, schema, true, &mut types),
                    "query" => {
                        query.insert(pname.clone(), json!(format!("{{{pname}}}")));
                        add(&pname, schema, p["required"] == true, &mut types);
                    }
                    "header" if !["authorization", "content-type", "accept"].contains(&pname.to_lowercase().as_str()) => {
                        headers.insert(pname.clone(), json!(format!("{{{pname}}}")));
                        add(&pname, schema, p["required"] == true, &mut types);
                    }
                    "formData" => {
                        form.insert(pname.clone(), json!(format!("{{{pname}}}")));
                        add(&pname, schema, p["required"] == true, &mut types);
                    }
                    "body" => {
                        // Swagger 2: the whole body is one parameter.
                        body = body_of(spec, &p["schema"], &mut add, &mut types);
                    }
                    _ => {}
                }
            }
            let content = &deref(spec, &op["requestBody"])["content"];
            if let Some((ctype, c)) = content.as_object().and_then(|c| c.iter().find(|(k, _)| k.contains("json")).or_else(|| c.iter().find(|(k, _)| k.contains("x-www-form-urlencoded")))) {
                if ctype.contains("json") {
                    body = body_of(spec, &c["schema"], &mut add, &mut types);
                } else {
                    let (props, required) = properties(spec, &c["schema"], 0);
                    for (k, v) in &props {
                        form.insert(k.clone(), json!(format!("{{{k}}}")));
                        add(k, v, required.contains(k), &mut types);
                    }
                }
            }
            // Every {name} of the path is a detail, even if the description forgot to list it.
            let mut rest = path.as_str();
            let mut in_path: Vec<(String, String)> = Vec::new();
            while let Some(i) = rest.find('{') {
                let Some(j) = rest[i..].find('}') else { break };
                let n = &rest[i + 1..i + j];
                let sample = must.iter().find(|(m, _)| m == n).map(|(_, v)| v.clone()).unwrap_or_default();
                in_path.push((n.to_string(), sample));
                rest = &rest[i + j + 1..];
            }
            must.retain(|(n, _)| !in_path.iter().any(|(m, _)| m == n));
            let must: Vec<(String, String)> = in_path.into_iter().chain(must).collect();
            may.retain(|(n, _)| !must.iter().any(|(m, _)| m == n));
            let fields: Map<String, Value> = must.into_iter().chain(may).map(|(k, v)| (k, json!(v))).collect();
            let mut o = json!({"op": name, "method": method.to_uppercase(), "url": format!("{base}{path}"), "fields": fields, "drop_empty": true});
            let about = text(&op["description"]);
            if !about.trim().is_empty() {
                o["about"] = json!(short(&crate::apps::html_text(&about), 240));
            }
            if !types.is_empty() {
                o["types"] = Value::Object(types);
            }
            if !query.is_empty() {
                o["query"] = Value::Object(query);
            }
            if !headers.is_empty() {
                o["headers_from"] = Value::Object(headers);
            }
            if !form.is_empty() {
                o["form"] = Value::Object(form);
            } else if !body.is_null() {
                o["body"] = body;
            }
            if method == "get" {
                if let Some(list) = list_in(spec, op) {
                    o["items"] = json!(list);
                }
            }
            ops.push(o);
        }
    }
    if ops.is_empty() {
        return Err("the API description has no actions that can be used".into());
    }
    let mut app = json!({"app": title.trim(), "connection": connection(spec), "ops": ops,
        "about": short(&crate::apps::html_text(&text(&spec["info"]["description"])), 240),
        "from": {"kind": "API description", "address": from, "version": spec["info"]["version"], "added": crate::clock::iso(crate::clock::now_ms())}});
    if skipped > 0 {
        app["from"]["left_out"] = json!(skipped);
    }
    Ok(app)
}

/// The body an action sends: one detail per top-level property, or the whole body as one
/// detail called `body` when the description gives no properties.
fn body_of(spec: &Value, schema: &Value, add: &mut dyn FnMut(&str, &Value, bool, &mut Map<String, Value>), types: &mut Map<String, Value>) -> Value {
    let (props, required) = properties(spec, schema, 0);
    if props.is_empty() {
        add("body", &json!({"type": "object"}), true, types);
        return json!("{body}");
    }
    let mut body = Map::new();
    for (k, v) in &props {
        if v["readOnly"] == true || k.contains(['{', '}', ' ']) {
            continue;
        }
        body.insert(k.clone(), json!(format!("{{{k}}}")));
        add(k, v, required.contains(k), types);
    }
    Value::Object(body)
}

/// Fetches an API description from an address.
pub fn fetch(url: &str) -> Result<String, String> {
    use std::io::Read;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("'{url}' is not a web address"));
    }
    let resp = match crate::nodes::agent(url, std::time::Duration::from_secs(60))?.get(url).set("User-Agent", "Joy-Flow").set("Accept", "application/json, application/yaml, text/yaml, */*").call() {
        Ok(r) => r,
        Err(ureq::Error::Status(code, _)) => return Err(format!("{url} answered {code}")),
        Err(e) => return Err(format!("can't reach {url}: {e}")),
    };
    let mut bytes = Vec::new();
    resp.into_reader().take(48 << 20).read_to_end(&mut bytes).map_err(|e| format!("{url}: the answer broke off: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

/// The app a tool server makes: one action per tool, the tool's settings as its details.
pub fn app_from_tools(server: &str, name: &str, tools: &Value) -> Result<Value, String> {
    let list = tools["tools"].as_array().filter(|t| !t.is_empty()).ok_or("that tool server offers no tools")?;
    let mut ops = Vec::new();
    for t in list.iter().take(MOST_ACTIONS) {
        let tool = text(&t["name"]);
        if tool.is_empty() {
            continue;
        }
        let required: Vec<String> = t["required"].as_array().into_iter().flatten().map(text).collect();
        let mut types = Map::new();
        let mut must = Map::new();
        let mut may = Map::new();
        for (k, s) in t["settings"].as_object().into_iter().flatten() {
            let kind = kind_of(s);
            if matches!(kind, "integer" | "number" | "boolean" | "array" | "object") {
                types.insert(k.clone(), json!(kind));
            }
            if required.contains(k) { &mut must } else { &mut may }.insert(k.clone(), json!(sample(s)));
        }
        must.extend(may);
        let mut o = json!({"op": words(&tool), "tool": tool, "fields": must, "drop_empty": true});
        if !types.is_empty() {
            o["types"] = Value::Object(types);
        }
        if t["about"].is_string() {
            o["about"] = json!(short(&text(&t["about"]), 240));
        }
        // Two tools whose names read the same keep their own names.
        if ops.iter().any(|x: &Value| x["op"] == o["op"]) {
            o["op"] = json!(tool);
        }
        ops.push(o);
    }
    let title = if name.trim().is_empty() { server.trim() } else { name.trim() };
    Ok(json!({"app": title, "mcp": server.trim(), "connection": "none: it uses the tool server connection it was made from", "ops": ops,
        "from": {"kind": "tool server", "connection": server.trim(), "added": crate::clock::iso(crate::clock::now_ms())}}))
}

/// Adds an app from what the editor or the command line gave: `{url}` or `{text}` (an
/// API description), or `{mcp}` (the name of a saved tool server connection); `name` optional.
pub fn add(b: &Value) -> Result<Value, String> {
    let name = text(&b["name"]);
    let app = if let Some(server) = b["mcp"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let auth = crate::creds::auth(server)?;
        let target = crate::nodes::mcp_target("mcp.call", &Value::Null, Some(&auth), &|_| Ok(String::new()), &|_| Ok(Value::Null))?;
        let tools = crate::nodes::mcp(&target, "", &Value::Null, std::time::Duration::from_secs(45))?;
        app_from_tools(server, &name, &tools)?
    } else {
        let url = text(&b["url"]).trim().to_string();
        let description = if url.is_empty() { text(&b["text"]) } else { fetch(&url)? };
        if description.trim().is_empty() {
            return Err("give the address of an API description, paste one, or pick a tool server".into());
        }
        app_from(&read(&description)?, &name, &url)?
    };
    crate::apps::save_own(&app)
}

#[cfg(test)]
mod scheme_tests {
    use serde_json::json;

    #[test]
    fn swagger_2_without_schemes_uses_http_only_on_this_computer() {
        let spec = |host: &str| json!({"swagger": "2.0", "host": host, "basePath": "/v1"});
        assert_eq!(super::base(&spec("localhost:8080"), "http://localhost:8080/swagger.json"), "http://localhost:8080/v1");
        assert_eq!(super::base(&spec("127.0.0.1"), "http://127.0.0.1/swagger.json"), "http://127.0.0.1/v1");
        assert_eq!(super::base(&spec("api.example.com"), "http://localhost:8080/swagger.json"), "https://api.example.com/v1");
        assert_eq!(super::base(&spec("localhost:8080"), "http://evil.test/swagger.json"), "https://localhost:8080/v1");
        assert_eq!(super::base(&spec("api.example.com"), "http://api.example.com/swagger.json"), "https://api.example.com/v1");
        assert_eq!(super::base(&spec("localhost"), "https://localhost/swagger.json"), "https://localhost/v1");
    }
}
