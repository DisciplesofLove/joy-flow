//! Plain-English building: "every morning at 8 get the weather and notify me" becomes a
//! workflow. The AI (the local model by default) answers with a short list of steps; this
//! file checks every step against the real step list, repairs what it can, asks the AI once
//! more about what it can't, connects and lays the steps out. Nothing is saved or switched
//! on here: the person looks at the result on the canvas first.
use crate::creds::Auth;
use crate::expr::text;
use crate::nodes::{self, Chat};
use serde_json::{json, Map, Value};

/// The step list as the AI reads it: one line per kind.
fn catalog() -> String {
    let mut out = String::new();
    for k in nodes::kinds() {
        let params: Vec<String> = k.params.as_array().into_iter().flatten().filter(|p| !matches!(p["name"].as_str(), Some("at_once" | "timeout" | "max_tokens" | "temperature" | "url" | "credential" | "model"))).map(|p| {
            let opts = p["options"].as_array().map(|o| format!(" [{}]", o.iter().map(|x| x.as_str().unwrap_or("")).collect::<Vec<_>>().join("|"))).unwrap_or_default();
            format!("{}{opts}", p["name"].as_str().unwrap_or(""))
        }).collect();
        let outs = if k.outputs.len() > 1 { format!(" outputs: {}.", k.outputs.join(", ")) } else { String::new() };
        let ins = if k.inputs.len() > 1 { format!(" inputs: {}.", k.inputs.join(", ")) } else { String::new() };
        out += &format!("- {} = {}: {} settings: {}.{outs}{ins}\n", k.ty, k.label, k.about, if params.is_empty() { "none".to_string() } else { params.join(", ") });
    }
    out
}

const RULES: &str = r#"You design workflows for Joy Flow. A workflow is a list of steps. Data flows between steps as items (JSON objects).
Answer with ONE JSON object and nothing else, in this shape:
{"name": "short name", "steps": [{"id": "s1", "type": "<a type from the list>", "name": "short label", "params": {<settings>}, "after": []}, {"id": "s2", "type": "...", "name": "...", "params": {}, "after": ["s1"]}]}
Rules:
- Use only types from the list, written exactly. Use only the settings named for that type.
- The first step is the start (a type beginning with "trigger."). Use trigger.manual if the request does not say when to run.
- "after" lists the steps this step follows. To follow one output of a step with several outputs write "id.output", for example "s2.true" or "s2.false".
- Inside settings, {{ $json.field }} reads a field of the incoming item, and {{ $("step name").json.field }} reads another step's result. A web request puts its answer in {{ $json.body }}; "Ask the local AI" puts its answer in {{ $json.answer }}.
- Schedules: mode "daily" with time "HH:MM" (24-hour), mode "weekly" with time and days "mon,tue", or mode "every" with every (a number) and unit.
- Prefer few steps. Do not invent steps the request does not need. A step never follows itself.
- Add "tests": one to three checks that the workflow does what was asked, each {"name": "what it checks", "data": {<the item the start step gives>}, "pins": {"<step id>": [{<an item that step would give>}]}, "expect": {"steps": ["<ids that must run>"], "not_steps": ["<ids that must not run>"], "contains": "<words that must be in the result>"}}. Every step that reaches outside the workflow (a web request, a file, an email, the AI, a notification, an app) is NOT run in a test: give it a realistic item under "pins". Test each path of an If once. Leave out "contains" when unsure.
- Picking the right step: one file's content = file.read (file.list only lists a folder's files). CSV text to rows = data.csv. Totals or counts per group = data.summary (settings field, how, group). Keep some items = data.filter. Two different paths = logic.if, then connect "id.true" and "id.false". Text tests are plain text, not patterns: op "ends with" with right ".pdf". Sorting text by meaning = ai.classify, then logic.if on {{ $json.category }}. A weekly schedule needs mode "weekly". Adding a line to a file = file.write with how "add to the end".
Example request: every weekday at 8:30 fetch https://example.com/news.json and notify me with the headline
Example answer: {"name": "Morning headline", "steps": [{"id": "s1", "type": "trigger.schedule", "name": "Weekdays 8:30", "params": {"mode": "weekly", "time": "08:30", "days": "mon,tue,wed,thu,fri"}, "after": []}, {"id": "s2", "type": "http.request", "name": "Get the news", "params": {"method": "GET", "url": "https://example.com/news.json"}, "after": ["s1"]}, {"id": "s3", "type": "sys.notify", "name": "Tell me", "params": {"title": "Headline", "body": "{{ $json.body.headline }}"}, "after": ["s2"]}]}
Example request: when a file is added to ~/Inbox, if its name contains invoice move it to ~/Invoices, otherwise summarize it with AI and save the summary next to it
Example answer: {"name": "Sort my inbox", "steps": [{"id": "s1", "type": "trigger.files", "name": "New file in Inbox", "params": {"folder": "~/Inbox", "events": "added"}, "after": []}, {"id": "s2", "type": "logic.if", "name": "Is it an invoice?", "params": {"left": "{{ $json.name }}", "op": "contains", "right": "invoice"}, "after": ["s1"]}, {"id": "s3", "type": "file.manage", "name": "Move to Invoices", "params": {"how": "move", "path": "{{ $json.path }}", "to": "~/Invoices"}, "after": ["s2.true"]}, {"id": "s4", "type": "file.read", "name": "Read it", "params": {"path": "{{ $json.path }}", "as": "text", "into": "text"}, "after": ["s2.false"]}, {"id": "s5", "type": "ai.ask", "name": "Summarize", "params": {"prompt": "Summarize this in three sentences:\n{{ $json.text }}", "into": "answer"}, "after": ["s4"]}, {"id": "s6", "type": "file.write", "name": "Save the summary", "params": {"path": "{{ $json.path }}.summary.txt", "content": "{{ $json.answer }}"}, "after": ["s5"]}]}
The step types:
"#;

/// A workflow in the short form the AI reads and writes.
pub fn simplify(wf: &Value) -> Value {
    let steps: Vec<Value> = wf["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|n| {
            let after: Vec<String> = wf["edges"].as_array().into_iter().flatten().filter(|e| e["to"] == n["id"]).map(|e| match e["out"].as_str() {
                Some(o) if o != "main" => format!("{}.{o}", e["from"].as_str().unwrap_or("")),
                _ => e["from"].as_str().unwrap_or("").to_string(),
            }).collect();
            json!({"id": n["id"], "type": n["type"], "name": n["name"], "params": n["params"], "after": after})
        })
        .collect();
    json!({"name": wf["name"], "steps": steps})
}

fn find_kind(ty: &str) -> Option<&'static nodes::Kind> {
    let t = ty.trim();
    let low = t.to_lowercase();
    nodes::kind(t).or_else(|| nodes::kinds().iter().find(|k| k.ty.eq_ignore_ascii_case(t) || k.label.to_lowercase() == low)).or_else(|| {
        // "if" or "schedule": the part after the dot, when only one kind has it.
        let tail = low.rsplit('.').next().unwrap_or("");
        let mut hits = nodes::kinds().iter().filter(|k| k.ty.rsplit('.').next() == Some(tail));
        match (hits.next(), hits.next()) {
            (Some(k), None) => Some(k),
            _ => None,
        }
    })
}

/// Turns the AI's short form into a real workflow. Returns (workflow, notes on what was
/// repaired) or the problems the AI must fix.
pub fn assemble(plan: &Value) -> Result<(Value, Vec<String>), Vec<String>> {
    let mut problems = Vec::new();
    let mut notes = Vec::new();
    let steps = match plan["steps"].as_array().or_else(|| plan["nodes"].as_array()).or_else(|| plan.as_array()) {
        Some(s) if !s.is_empty() => s.clone(),
        _ => return Err(vec!["the answer has no \"steps\" list".into()]),
    };
    let mut nodes_out: Vec<Value> = Vec::new();
    let mut kinds: Vec<&'static nodes::Kind> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let id = match &s["id"] {
            Value::String(x) if !x.is_empty() => x.clone(),
            Value::Number(n) => n.to_string(),
            _ => format!("s{}", i + 1),
        };
        let ty = s["type"].as_str().unwrap_or("");
        let Some(kind) = find_kind(ty) else {
            problems.push(format!("step {id}: there is no type \"{ty}\". Use a type from the list, written exactly."));
            continue;
        };
        if ids.contains(&id) {
            problems.push(format!("two steps have the id \"{id}\""));
            continue;
        }
        let mut params = Map::new();
        let given = s["params"].as_object().or_else(|| s["settings"].as_object()).cloned().unwrap_or_default();
        for (name, v) in given {
            match kind.params.as_array().and_then(|p| p.iter().find(|p| p["name"] == name.as_str())) {
                Some(spec) => {
                    // A choice must be one of its options (forgiving about capitals).
                    if let (Some(opts), Some(val)) = (spec["options"].as_array(), v.as_str()) {
                        match opts.iter().find(|o| o.as_str().map(|o| o.eq_ignore_ascii_case(val.trim())).unwrap_or(false)) {
                            Some(o) => {
                                params.insert(name, o.clone());
                            }
                            None => problems.push(format!("step {id}: setting \"{name}\" must be one of {}, not \"{val}\"", Value::Array(opts.clone()))),
                        }
                    } else {
                        params.insert(name, v);
                    }
                }
                None => notes.push(format!("Left out a setting the '{}' step doesn't have: {name}", kind.label)),
            }
        }
        // "daily" with days named is a weekly schedule.
        if kind.ty == "trigger.schedule" && params.get("mode").map(|m| m == "daily").unwrap_or(false) && params.get("days").and_then(|d| d.as_str()).map(|d| !d.trim().is_empty()).unwrap_or(false) {
            params.insert("mode".into(), json!("weekly"));
        }
        for spec in kind.params.as_array().into_iter().flatten() {
            let name = spec["name"].as_str().unwrap_or("");
            if !params.contains_key(name) {
                params.insert(name.to_string(), spec["default"].clone());
            }
        }
        let mut name = s["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or(kind.label).trim().to_string();
        let mut n = 2;
        while nodes_out.iter().any(|x| x["name"] == name.as_str()) {
            name = format!("{} {n}", s["name"].as_str().unwrap_or(kind.label));
            n += 1;
        }
        nodes_out.push(json!({"id": id, "type": kind.ty, "name": name, "params": params}));
        kinds.push(kind);
        ids.push(id);
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    // Connections.
    let mut edges: Vec<Value> = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        let to = &ids[i];
        let after: Vec<String> = match &s["after"] {
            Value::Array(a) => a.iter().map(|x| crate::expr::text(x)).collect(),
            Value::String(x) if !x.is_empty() => vec![x.clone()],
            _ => vec![],
        };
        if kinds[i].trigger && !after.is_empty() {
            notes.push(format!("'{}' starts the workflow, so nothing can come before it", kinds[i].label));
            continue;
        }
        // A step that names itself (small models do this) is not a connection.
        let after: Vec<String> = after.into_iter().filter(|a| a != to && a.rsplit_once('.').map(|(f, _)| f != to).unwrap_or(true)).collect();
        for (j, a) in after.iter().enumerate() {
            let (from, port) = match ids.iter().position(|x| x == a) {
                Some(p) => (p, None),
                None => match a.rsplit_once('.') {
                    Some((f, port)) => match ids.iter().position(|x| x == f) {
                        Some(p) => (p, Some(port.trim().to_lowercase())),
                        None => {
                            problems.push(format!("step {to}: \"after\" names \"{a}\", but there is no step with that id"));
                            continue;
                        }
                    },
                    None => {
                        problems.push(format!("step {to}: \"after\" names \"{a}\", but there is no step with that id"));
                        continue;
                    }
                },
            };
            let outs = kinds[from].outputs;
            let out = match port.as_deref() {
                None | Some("main") | Some("") if outs.contains(&"main") => "main".to_string(),
                None if outs.len() == 1 => outs[0].to_string(),
                None => {
                    // Not said which way: the first one (yes, case 1, each round).
                    notes.push(format!("'{}' follows '{}' on its \"{}\" path (the AI did not say which); check that is right", nodes_out[i]["name"].as_str().unwrap_or(""), nodes_out[from]["name"].as_str().unwrap_or(""), outs[0]));
                    outs[0].to_string()
                }
                Some(p) => {
                    let p = match p {
                        "yes" | "then" | "pass" | "passed" => "true",
                        "no" | "otherwise" | "fail" | "failed" => "false",
                        "default" | "other" => "else",
                        "each" | "body" | "item" => "loop",
                        "finished" | "end" | "after" => "done",
                        o => o,
                    };
                    match outs.iter().find(|o| **o == p) {
                        Some(o) => o.to_string(),
                        None if outs.len() == 1 => outs[0].to_string(),
                        // A Switch path named by its value ("s3.complaint"): the case that
                        // has that value, or the next free case gets it.
                        None if kinds[from].ty == "logic.switch" => {
                            let cases = ["case1", "case2", "case3", "case4"];
                            let has = cases.iter().find(|c| nodes_out[from]["params"][**c].as_str().map(|v| v.trim().eq_ignore_ascii_case(p)).unwrap_or(false)).copied();
                            let free = cases.iter().find(|c| nodes_out[from]["params"][**c].as_str().map(|v| v.trim().is_empty()).unwrap_or(true)).copied();
                            match has.or(free) {
                                Some(c) => {
                                    if has.is_none() {
                                        nodes_out[from]["params"][c] = json!(a.rsplit_once('.').map(|(_, v)| v.trim()).unwrap_or(p));
                                    }
                                    c.to_string()
                                }
                                None => "else".to_string(),
                            }
                        }
                        // A yes/no word on a step with two ways out (Filter has main and rejected).
                        None if outs.len() == 2 && matches!(p, "true" | "kept" | "match" | "matched" | "main" | "ok") => outs[0].to_string(),
                        None if outs.len() == 2 && matches!(p, "false" | "else" | "rest" | "rejected" | "error") => outs[1].to_string(),
                        None => {
                            problems.push(format!("step {to}: step {} has no output \"{p}\" (it has {})", ids[from], outs.join(", ")));
                            continue;
                        }
                    }
                }
            };
            let inputs = kinds[i].inputs;
            let inp = if inputs.len() > 1 { inputs[j.min(inputs.len() - 1)] } else { "main" };
            let e = json!({"from": ids[from], "out": out, "to": to, "in": inp});
            if !edges.contains(&e) {
                edges.push(e);
            }
        }
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    // A start, if the AI forgot one; steps that follow nothing hang off the start.
    if !kinds.iter().any(|k| k.trigger) {
        nodes_out.insert(0, json!({"id": "start", "type": "trigger.manual", "name": "Run by hand", "params": {"data": {}}}));
        kinds.insert(0, nodes::kind("trigger.manual").unwrap());
        ids.insert(0, "start".into());
        notes.push("Added a 'Run by hand' start".into());
    }
    let first = kinds.iter().position(|k| k.trigger).unwrap();
    for i in 0..ids.len() {
        if !kinds[i].trigger && !edges.iter().any(|e| e["to"] == ids[i].as_str()) {
            edges.push(json!({"from": ids[first], "out": "main", "to": ids[i], "in": kinds[i].inputs[0]}));
        }
    }
    // Layout: a column per distance from the start (back-connections of loops ignored).
    let mut depth = vec![0usize; ids.len()];
    for _ in 0..ids.len() {
        for e in &edges {
            let (f, t) = (ids.iter().position(|x| e["from"] == x.as_str()).unwrap(), ids.iter().position(|x| e["to"] == x.as_str()).unwrap());
            if f < t && depth[t] < depth[f] + 1 {
                depth[t] = depth[f] + 1;
            }
        }
    }
    let mut rows: std::collections::HashMap<usize, usize> = Default::default();
    for (i, n) in nodes_out.iter_mut().enumerate() {
        let row = rows.entry(depth[i]).or_insert(0);
        n["pos"] = json!([80 + depth[i] * 280, 120 + *row * 140]);
        *row += 1;
    }
    let name = plan["name"].as_str().filter(|n| !n.trim().is_empty()).unwrap_or("My workflow");
    Ok((json!({"name": name, "nodes": nodes_out, "edges": edges, "active": false}), notes))
}

/// The AI to build with: the connection named in variables.json ("ai_connection"), else
/// the one given, else Joy Engine on this computer.
pub fn ai(connection: &str) -> Result<(String, Option<Auth>), String> {
    let vars = crate::store::variables();
    let name = if connection.trim().is_empty() { vars["ai_connection"].as_str().unwrap_or("").to_string() } else { connection.trim().to_string() };
    let cred = if name.is_empty() || name == "local" { None } else { Some(crate::creds::auth(&name)?) };
    Ok((nodes::chat_url("", &cred), cred))
}

/// Builds (or, with `current`, changes) a workflow from a request in plain words.
/// Returns {"workflow", "notes", "ai", "tries"}.
const TRIES: usize = 4;

/// Runs the tests the AI wrote for its own workflow and keeps them on it. Nothing outside
/// is touched: every step that is not plain data or logic is stood in for, by the item the
/// AI gave for it or an empty one. The answer is `cases::run_all`'s.
pub fn prove(wf: &mut Value, plan: &Value) -> Value {
    let outside: Vec<(String, String)> = wf["nodes"].as_array().into_iter().flatten().filter(|n| !crate::engine::harmless_type(n["type"].as_str().unwrap_or(""))).map(|n| (text(&n["id"]), text(&n["name"]))).collect();
    let mut cases = Vec::new();
    for (i, t) in plan["tests"].as_array().into_iter().flatten().filter(|t| t.is_object()).take(5).enumerate() {
        let mut pins = serde_json::Map::new();
        for (id, name) in &outside {
            let given = t["pins"].get(id).or_else(|| t["pins"].get(name));
            pins.insert(id.clone(), match given {
                Some(Value::Array(a)) if a.iter().all(|x| x.is_object()) => Value::Array(a.clone()),
                Some(o) if o.is_object() => json!([o]),
                _ => json!([{}]),
            });
        }
        let mut expect = serde_json::Map::new();
        for k in ["status", "result", "contains", "steps", "not_steps"] {
            if !t["expect"][k].is_null() {
                expect.insert(k.into(), t["expect"][k].clone());
            }
        }
        let name = t["name"].as_str().filter(|n| !n.trim().is_empty()).map(|n| n.trim().to_string()).unwrap_or_else(|| format!("Test {}", i + 1));
        cases.push(json!({"name": name, "data": if t["data"].is_null() { json!({}) } else { t["data"].clone() }, "pins": pins, "expect": expect}));
    }
    wf["tests"] = Value::Array(cases);
    // Tried under a name of its own, so the trial runs are not left in anyone's history.
    let mut trial = wf.clone();
    let id = crate::store::new_id("try");
    trial["id"] = json!(id);
    let r = crate::cases::run_all(&trial, None);
    std::fs::remove_dir_all(crate::store::home().join("runs").join(&id)).ok();
    r
}

fn failures(tested: &Value) -> Vec<String> {
    tested["results"].as_array().into_iter().flatten().filter(|r| r["ok"] != true).map(|r| format!("The test \"{}\" fails: {}", text(&r["name"]), r["why"].as_array().into_iter().flatten().map(text).collect::<Vec<_>>().join(" "))).collect()
}

pub fn build(request: &str, current: Option<&Value>, connection: &str) -> Result<Value, String> {
    if request.trim().is_empty() {
        return Err("Say what the workflow should do.".into());
    }
    let (url, cred) = ai(connection)?;
    let system = format!("{RULES}{}", catalog());
    let mut prompt = match current.filter(|c| c["nodes"].as_array().map(|n| !n.is_empty()).unwrap_or(false)) {
        Some(c) => format!("This is the workflow now:\n{}\n\nChange it as asked, keep what is not mentioned, and answer with the whole new workflow.\nRequest: {}", simplify(c), request.trim()),
        None => format!("Request: {}", request.trim()),
    };
    let mut last_problems = Vec::new();
    for attempt in 1..=TRIES {
        let (answer, info) = nodes::chat(&Chat { history: Vec::new(), url: url.clone(), model: String::new(), system: system.clone(), prompt: prompt.clone(), json: true, max_tokens: 2500, temperature: 0.1, timeout: 900.0 }, &cred)?;
        let problems = match nodes::json_in(&answer) {
            Ok(plan) => match assemble(&plan) {
                Ok((mut wf, notes)) => {
                    // The same checks as saving, without saving.
                    if let Some(c) = current {
                        wf["id"] = c["id"].clone();
                        wf["settings"] = c["settings"].clone();
                    }
                    // It is tried before it is handed over: its own tests run with every outside
                    // step stood in for. A failure goes back to the AI while tries remain.
                    let tested = prove(&mut wf, &plan);
                    let failed = failures(&tested);
                    if failed.is_empty() || attempt == TRIES {
                        let mut notes = notes;
                        if tested["tests"] == 0 {
                            notes.push("The AI wrote no tests for it: try it yourself before you trust it.".into());
                        } else if !failed.is_empty() {
                            notes.push(format!("{} of its {} tests still fail. Open Tests to see why before you switch it on.", tested["failed"], tested["tests"]));
                        }
                        return Ok(json!({"workflow": wf, "notes": notes, "ai": info, "tries": attempt, "tested": tested}));
                    }
                    failed.into_iter().map(|f| format!("{f} (Either the steps are wrong or the test is: correct whichever it is.)")).collect()
                }
                Err(p) => p,
            },
            Err(e) => vec![e],
        };
        prompt = format!("{prompt}\n\nYour last answer was:\n{}\n\nIt has these problems:\n- {}\nAnswer again with the whole corrected JSON.", answer.chars().take(3000).collect::<String>(), problems.join("\n- "));
        last_problems = problems;
    }
    Err(format!("The AI could not make a working workflow from that. Try saying it in simpler steps, or use a bigger model. Last problems: {}", last_problems.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_plan_becomes_a_workflow_with_repairs() {
        let plan = json!({"name": "Check stock", "steps": [
            {"id": "a", "type": "schedule", "name": "Hourly", "params": {"mode": "Every", "every": 1, "unit": "hours", "made_up": 1}},
            {"id": "b", "type": "http.request", "name": "Get", "params": {"url": "https://x.test/stock"}, "after": ["a"]},
            {"id": "c", "type": "If", "name": "Low?", "params": {"left": "{{ $json.body.count }}", "op": "is less than", "right": 5}, "after": ["b", "c", "c.true", "b"]},
            {"id": "d", "type": "sys.notify", "name": "Warn", "params": {"body": "Low stock"}, "after": ["c.yes"]},
            {"id": "e", "type": "logic.merge", "name": "Join", "after": ["d", "c.false"]}]});
        let (wf, notes) = assemble(&plan).unwrap();
        assert_eq!(wf["nodes"][0]["type"], "trigger.schedule");
        assert_eq!(wf["nodes"][0]["params"]["mode"], "every");
        assert!(wf["nodes"][0]["params"]["made_up"].is_null() && notes.iter().any(|n| n.contains("made_up")));
        assert_eq!(wf["nodes"][1]["params"]["method"], "GET", "missing settings get their defaults");
        let edges: Vec<String> = wf["edges"].as_array().unwrap().iter().map(|e| format!("{}.{}>{}.{}", e["from"].as_str().unwrap(), e["out"].as_str().unwrap(), e["to"].as_str().unwrap(), e["in"].as_str().unwrap())).collect();
        assert_eq!(edges, ["a.main>b.main", "b.main>c.main", "c.true>d.main", "d.main>e.a", "c.false>e.b"]);
        assert_eq!(wf["nodes"][4]["pos"], json!([80 + 4 * 280, 120]));
        // It passes the same checks as a hand-made workflow, and round-trips through the short form.
        let _h = crate::test_home("build");
        let saved = crate::store::save_workflow(wf).unwrap();
        assert_eq!(assemble(&simplify(&saved)).unwrap().0["edges"], saved["edges"]);
    }
    #[test]
    fn problems_are_named_for_the_ai_to_fix() {
        let p = assemble(&json!({"steps": [{"id": "a", "type": "trigger.manual"}, {"id": "b", "type": "send.fax"}, {"id": "c", "type": "logic.if", "params": {"op": "sort of equals"}, "after": ["zz"]}]})).unwrap_err();
        assert!(p[0].contains("no type \"send.fax\"") && p[1].contains("must be one of"), "{p:?}");
        let p = assemble(&json!({"steps": [{"id": "a", "type": "trigger.manual"}, {"id": "b", "type": "logic.if", "after": ["a"]}, {"id": "c", "type": "logic.noop", "after": ["b"]}, {"id": "d", "type": "logic.noop", "after": ["q"]}]})).unwrap_err();
        assert!(p[0].contains("no step with that id"), "{p:?}");
        // Paths the AI left vague are repaired: If without a side takes "true", a Switch path named by value gets a case.
        let (wf, notes) = assemble(&json!({"steps": [{"id": "a", "type": "trigger.manual"}, {"id": "b", "type": "logic.if", "after": ["a"]}, {"id": "c", "type": "logic.noop", "after": ["b"]},
            {"id": "s", "type": "logic.switch", "params": {"value": "{{ $json.category }}", "case1": "question"}, "after": ["a"]}, {"id": "d", "type": "sys.notify", "after": ["s.Complaint"]}, {"id": "e", "type": "logic.noop", "after": ["s.question"]}]})).unwrap();
        let e = wf["edges"].as_array().unwrap();
        assert_eq!((e[1]["out"].as_str().unwrap(), e[3]["out"].as_str().unwrap(), e[4]["out"].as_str().unwrap()), ("true", "case2", "case1"));
        assert_eq!(wf["nodes"][3]["params"]["case2"], "Complaint");
        assert!(notes[0].contains("did not say which"));
        // No start at all: one is added and loose steps hang off it.
        let (wf, notes) = assemble(&json!({"steps": [{"type": "sys.notify", "params": {"body": "hi"}}]})).unwrap();
        assert_eq!((wf["nodes"][0]["type"].as_str().unwrap(), wf["edges"][0]["to"].as_str().unwrap()), ("trigger.manual", "s1"));
        assert!(notes.iter().any(|n| n.contains("Run by hand")));
        assert!(assemble(&json!({"hello": 1})).is_err());
    }
}

/// Says in plain words why a run failed and, when the AI sees a way, gives a mended workflow.
pub fn explain(run: &Value, wf: &Value, connection: &str) -> Result<Value, String> {
    let (url, cred) = ai(connection)?;
    let failed = run["steps"].as_array().into_iter().flatten().rev().find(|s| !s["error"].is_null()).cloned().unwrap_or(Value::Null);
    let node = wf["nodes"].as_array().into_iter().flatten().find(|n| n["id"] == failed["node"]).cloned().unwrap_or(Value::Null);
    let before: Vec<Value> = run["steps"].as_array().into_iter().flatten().filter(|s| s["error"].is_null()).rev().take(2).map(|s| json!({"step": s["name"], "gave": s["data"]})).collect();
    let cut = |v: &Value, n: usize| v.to_string().chars().take(n).collect::<String>();
    let system = "You help someone who is not a programmer mend an automation (a workflow of steps). Answer as JSON: {\"explanation\": two to four plain sentences saying what went wrong and what to do about it, \"change\": one sentence telling an editor exactly what to change in the workflow to fix it, or \"\" if the fix is outside the workflow (a file that is missing, a service that is down, a wrong password)}. In settings, {{ $json.field }} reads a field of the incoming item.";
    let prompt = format!("The run failed with: {}\n\nThe step that failed: {}\nIts settings: {}\nWhat the steps before it gave (newest first): {}\n\nThe whole workflow: {}", cut(&run["error"], 600), cut(&failed["name"], 100), cut(&node["params"], 1500), cut(&json!(before), 2000), cut(&simplify(wf), 5000));
    let (answer, info) = nodes::chat(&Chat { history: Vec::new(), url, model: String::new(), system: system.into(), prompt, json: true, max_tokens: 500, temperature: 0.1, timeout: 600.0 }, &cred)?;
    let v = nodes::json_in(&answer).unwrap_or_else(|_| json!({ "explanation": answer }));
    let change = crate::expr::text(&v["change"]);
    let fix = if change.trim().is_empty() { Value::Null } else { build(&change, Some(wf), connection).map(|b| b["workflow"].clone()).unwrap_or(Value::Null) };
    Ok(json!({"explanation": crate::expr::text(&v["explanation"]), "change": change, "fix": fix, "ai": info}))
}
