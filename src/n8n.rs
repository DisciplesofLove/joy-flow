//! Brings in a workflow file exported from n8n. The file format is read, nothing of n8n's
//! code is used. Steps that have a match here are translated with their settings; the
//! rest arrive as "Do nothing" steps that keep their place and wiring, with a note saying
//! what they were, so the shape of the workflow is never lost.
use crate::expr::text;
use serde_json::{json, Value};

pub fn looks_like(v: &Value) -> bool {
    v["connections"].is_object() && v["nodes"].as_array().map(|n| n.iter().any(|x| x["type"].as_str().map(|t| t.contains("n8n-nodes") || t.contains('.')).unwrap_or(false) && x["parameters"].is_object())).unwrap_or(false)
}

/// n8n's `={{ ... }}` values in our form.
fn ex(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let s = s.strip_prefix('=').unwrap_or(s);
            json!(s.replace(".item.json", ".json").replace(".first().json", ".first").replace(".last().json", ".last").replace("$input.item.json", "$json").replace("$input.first().json", "$input.first").replace("$node[", "$node[").replace("].json[\"", "].json[\""))
        }
        Value::Array(a) => Value::Array(a.iter().map(ex).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), ex(x))).collect()),
        o => o.clone(),
    }
}

fn op(n8n: &str) -> &'static str {
    match n8n {
        "equals" | "equal" => "equals",
        "notEquals" | "notEqual" => "does not equal",
        "contains" => "contains",
        "notContains" => "does not contain",
        "startsWith" => "starts with",
        "endsWith" => "ends with",
        "gt" | "larger" | "after" => "is greater than",
        "lt" | "smaller" | "before" => "is less than",
        "gte" | "largerEqual" => "is at least",
        "lte" | "smallerEqual" => "is at most",
        "empty" | "isEmpty" | "notExists" => "is empty",
        "notEmpty" | "isNotEmpty" | "exists" => "is not empty",
        "true" => "is true",
        "false" => "is false",
        _ => "equals",
    }
}

/// The first condition of an If or Filter, and how many there were.
fn condition(p: &Value) -> (Value, usize) {
    if let Some(list) = p["conditions"]["conditions"].as_array() {
        let c = list.first().cloned().unwrap_or(Value::Null);
        return (json!({"left": ex(&c["leftValue"]), "op": op(c["operator"]["operation"].as_str().unwrap_or("equals")), "right": ex(&c["rightValue"])}), list.len());
    }
    let mut all = Vec::new();
    for kind in ["string", "number", "boolean", "dateTime"] {
        for c in p["conditions"][kind].as_array().into_iter().flatten() {
            all.push(json!({"left": ex(&c["value1"]), "op": op(c["operation"].as_str().unwrap_or("equal")), "right": ex(&c["value2"])}));
        }
    }
    let n = all.len();
    (all.into_iter().next().unwrap_or_else(|| json!({"left": "", "op": "is true", "right": ""})), n)
}

fn pairs(v: &Value) -> Value {
    Value::Object(v.as_array().into_iter().flatten().filter(|p| !text(&p["name"]).is_empty()).map(|p| (text(&p["name"]), ex(&p["value"]))).collect())
}

/// One n8n step as (our type, our settings, a remark for the person or "").
fn step(ty: &str, version: f64, p: &Value) -> (&'static str, Value, String) {
    let s = |k: &str| ex(&p[k]);
    let none = String::new();
    match ty {
        "manualTrigger" | "start" => ("trigger.manual", json!({}), none),
        // In Joy Flow every workflow is already an MCP tool (`joyflow mcp`), so n8n's MCP trigger becomes a plain start.
        "mcpTrigger" => ("trigger.manual", json!({}), "n8n's MCP server trigger: in Joy Flow every workflow is already an MCP tool (joyflow mcp), so this one starts by hand or when an assistant runs it.".into()),
        "scheduleTrigger" => {
            let r = &p["rule"]["interval"][0];
            let at = format!("{:02}:{:02}", r["triggerAtHour"].as_u64().unwrap_or(0), r["triggerAtMinute"].as_u64().unwrap_or(0));
            let params = match r["field"].as_str().unwrap_or("days") {
                "seconds" => json!({"mode": "every", "every": r["secondsInterval"].as_u64().unwrap_or(30), "unit": "seconds"}),
                "minutes" => json!({"mode": "every", "every": r["minutesInterval"].as_u64().unwrap_or(5), "unit": "minutes"}),
                "hours" => json!({"mode": "every", "every": r["hoursInterval"].as_u64().unwrap_or(1), "unit": "hours"}),
                "weeks" => {
                    let names = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
                    let days: Vec<&str> = r["triggerAtDay"].as_array().into_iter().flatten().filter_map(|d| d.as_u64()).map(|d| names[(d % 7) as usize]).collect();
                    json!({"mode": "weekly", "time": at, "days": if days.is_empty() { "mon".to_string() } else { days.join(",") }})
                }
                "cronExpression" => json!({"mode": "cron", "cron": text(&r["expression"]).split_whitespace().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ")}),
                _ => json!({"mode": "daily", "time": at}),
            };
            ("trigger.schedule", params, none)
        }
        "cron" => {
            let t = &p["triggerTimes"]["item"][0];
            let params = match t["mode"].as_str().unwrap_or("everyDay") {
                "everyMinute" => json!({"mode": "every", "every": 1, "unit": "minutes"}),
                "everyHour" => json!({"mode": "every", "every": 1, "unit": "hours"}),
                "custom" => json!({"mode": "cron", "cron": text(&t["cronExpression"]).split_whitespace().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" ")}),
                _ => json!({"mode": "daily", "time": format!("{:02}:{:02}", t["hour"].as_u64().unwrap_or(9), t["minute"].as_u64().unwrap_or(0))}),
            };
            ("trigger.schedule", params, "Check the schedule: older n8n schedules don't all translate.".into())
        }
        "webhook" => ("trigger.webhook", json!({"path": text(&p["path"]), "method": match p["httpMethod"].as_str().unwrap_or("GET") { m @ ("GET" | "POST" | "PUT" | "DELETE") => m, _ => "any" }, "respond": if p["responseMode"].as_str().unwrap_or("onReceived") == "onReceived" { "at once" } else { "when finished" }}), none),
        "formTrigger" => ("trigger.form", json!({"path": text(&p["path"]), "title": text(&p["formTitle"]), "intro": text(&p["formDescription"]), "fields": p["formFields"]["values"].as_array().into_iter().flatten().map(|f| { let l = text(&f["fieldLabel"]); format!("{}: {l}{}", l.to_lowercase().replace(' ', "_"), if f["requiredField"] == true { " *" } else { "" }) }).collect::<Vec<_>>().join("\n")}), none),
        "errorTrigger" => ("trigger.error", json!({}), none),
        "executeWorkflowTrigger" => ("trigger.flow", json!({}), none),
        "httpRequest" => {
            let body = if p["jsonBody"].is_string() { ex(&p["jsonBody"]) } else if p["bodyParameters"]["parameters"].is_array() { pairs(&p["bodyParameters"]["parameters"]) } else if p["bodyParametersUi"]["parameter"].is_array() { pairs(&p["bodyParametersUi"]["parameter"]) } else { json!("") };
            let remark = if p["authentication"].as_str().map(|a| a != "none").unwrap_or(false) { "This web request signed in with an n8n credential: pick a connection for it.".to_string() } else { none };
            ("http.request", json!({"method": p["method"].as_str().or(p["requestMethod"].as_str()).unwrap_or("GET"), "url": s("url"), "query": pairs(&p["queryParameters"]["parameters"]), "headers": pairs(&p["headerParameters"]["parameters"]), "body": body,
                // n8n hands on the answer's body as the item unless "full response" is on.
                "give": if p["options"]["response"]["response"]["fullResponse"] == true || p["options"]["fullResponse"] == true { "the whole answer" } else { "just the body" }}), remark)
        }
        "if" | "filter" => {
            let (c, n) = condition(p);
            (if ty == "if" { "logic.if" } else { "data.filter" }, c, if n > 1 { format!("n8n had {n} conditions here; only the first came across. Add the others with more If steps or one expression.") } else { none })
        }
        "switch" => {
            let mut out = json!({});
            let rules: Vec<Value> = p["rules"]["values"].as_array().or(p["rules"]["rules"].as_array()).cloned().unwrap_or_default();
            out["value"] = match rules.first().map(|r| &r["conditions"]["conditions"][0]["leftValue"]) {
                Some(v) if !v.is_null() => ex(v),
                _ => s("value1"),
            };
            for (i, r) in rules.iter().take(4).enumerate() {
                let v = if r["conditions"]["conditions"][0]["rightValue"].is_null() { ex(&r["value2"]) } else { ex(&r["conditions"]["conditions"][0]["rightValue"]) };
                out[format!("case{}", i + 1)] = v;
            }
            ("logic.switch", out, if rules.len() > 4 { "n8n had more than 4 paths; only 4 came across.".into() } else { none })
        }
        "set" => {
            let mut fields = Vec::new();
            for a in p["assignments"]["assignments"].as_array().into_iter().flatten() {
                fields.push(json!({"name": a["name"], "value": ex(&a["value"])}));
            }
            for a in p["fields"]["values"].as_array().into_iter().flatten() {
                let v = ["stringValue", "numberValue", "booleanValue", "arrayValue", "objectValue"].iter().map(|k| &a[*k]).find(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
                fields.push(json!({"name": a["name"], "value": ex(&v)}));
            }
            for kind in ["string", "number", "boolean"] {
                for a in p["values"][kind].as_array().into_iter().flatten() {
                    fields.push(json!({"name": a["name"], "value": ex(&a["value"])}));
                }
            }
            let keep = !(p["keepOnlySet"] == true || p["include"] == "none" || p["includeOtherFields"] == false);
            ("data.set", json!({"fields": fields, "keep": keep}), none)
        }
        "code" => ("code.js", json!({"code": text(&p["jsCode"]), "mode": if p["mode"] == "runOnceForEachItem" { "once per item" } else { "once for all items" }}), if p["language"] == "python" { "This was Python code in n8n; Joy Flow's code step is JavaScript, so it needs rewriting.".into() } else { none }),
        "function" => ("code.js", json!({"code": text(&p["functionCode"]), "mode": "once for all items"}), none),
        "functionItem" => ("code.js", json!({"code": text(&p["functionCode"]), "mode": "once per item"}), none),
        "merge" => ("logic.merge", json!({"how": match p["mode"].as_str().unwrap_or("append") { "combine" | "mergeByIndex" if p["combineBy"].as_str().unwrap_or("combineByPosition") != "combineByFields" => "pair up by position", "combine" | "mergeByKey" => "pair up by a field", "chooseBranch" | "passThrough" => "wait, then pass A on", _ => "one after the other" }, "field": text(&p["fieldsToMatchString"])}), none),
        "splitInBatches" => ("logic.loop", json!({"size": p["batchSize"].as_u64().unwrap_or(1)}), none),
        "wait" => ("logic.wait", json!({"seconds": p["amount"].as_f64().unwrap_or(1.0), "unit": p["unit"].as_str().unwrap_or("seconds")}), if p["resume"].as_str().map(|r| r != "timeInterval").unwrap_or(false) { "n8n waited for something other than time here; in Joy Flow use 'Wait for approval' or a webhook.".into() } else { none }),
        "noOp" => ("logic.noop", json!({}), none),
        "stickyNote" => ("note", json!({"text": text(&p["content"])}), none),
        "limit" => ("data.limit", json!({"count": p["maxItems"].as_u64().unwrap_or(1), "from": if p["keep"] == "lastItems" { "the end" } else { "the start" }}), none),
        "sort" => ("data.sort", json!({"field": text(&p["sortFieldsUi"]["sortField"][0]["fieldName"]), "order": if p["sortFieldsUi"]["sortField"][0]["order"] == "descending" { "largest first" } else { "smallest first" }}), none),
        "removeDuplicates" => ("data.dedupe", json!({"field": text(&p["fieldsToCompare"]).split(',').next().unwrap_or("").trim()}), none),
        "splitOut" => ("data.split", json!({"field": text(&p["fieldToSplitOut"])}), none),
        "aggregate" => ("data.aggregate", json!({"into": "items"}), none),
        "executeWorkflow" => ("flow.run", json!({"workflow": text(&p["workflowId"]["cachedResultName"])}), "Pick which workflow this step runs.".into()),
        "respondToWebhook" => ("flow.respond", json!({"status": p["options"]["responseCode"].as_u64().unwrap_or(200), "body": if p["responseBody"].is_null() { json!("{{ $json }}") } else { s("responseBody") }}), none),
        "stopAndError" => ("logic.stop", json!({"message": s("errorMessage")}), none),
        "readBinaryFile" | "readBinaryFiles" => ("file.read", json!({"path": if p["filePath"].is_null() { s("fileSelector") } else { s("filePath") }}), none),
        "writeBinaryFile" => ("file.write", json!({"path": s("fileName"), "content": "{{ $json.data }}"}), none),
        "readWriteFile" => if p["operation"] == "write" { ("file.write", json!({"path": s("fileName"), "content": "{{ $json.data }}"}), none) } else { ("file.read", json!({"path": s("fileSelector")}), none) },
        "executeCommand" => ("sys.command", json!({"program": "/bin/sh", "args": ["-c", text(&ex(&p["command"]))]}), none),
        "emailSend" => ("email.send", json!({"to": s("toEmail"), "subject": s("subject"), "body": if p["text"].is_null() { if p["html"].is_null() { s("message") } else { s("html") } } else { s("text") }, "html": p["text"].is_null() && !p["html"].is_null()}), "Pick an email connection for this step.".into()),
        "emailReadImap" => ("email.read", json!({"folder": if p["mailbox"].is_null() { json!("INBOX") } else { s("mailbox") }, "which": "new since the last look"}), "n8n started the workflow when mail came in; here, put a schedule in front of this step, or use the 'When an email arrives' start. Pick an email connection.".into()),
        "rssFeedRead" => ("rss.read", json!({"url": s("url"), "only_new": false}), none),
        "postgres" => ("db.postgres", json!({"query": s("query"), "values": []}), "Pick a database connection for this step.".into()),
        "slack" => ("app.call", json!({"app": "Slack", "op": "Send a message", "values": [{"name": "channel", "value": if p["channelId"]["value"].is_null() { s("channel") } else { ex(&p["channelId"]["value"]) }}, {"name": "text", "value": s("text")}]}), "Pick a connection with your Slack bot token.".into()),
        "telegram" => ("app.call", json!({"app": "Telegram", "op": "Send a message", "values": [{"name": "chat_id", "value": s("chatId")}, {"name": "text", "value": s("text")}]}), "Pick a connection with your Telegram bot token.".into()),
        "discord" => ("app.call", json!({"app": "Discord", "op": "Send a message (webhook)", "values": [{"name": "webhook_url", "value": ""}, {"name": "text", "value": if p["content"].is_null() { s("text") } else { s("content") }}]}), "Fill in the Discord webhook address.".into()),
        "openAi" | "lmChatOpenAi" | "chainLlm" | "agent" => (if ty == "agent" { "ai.agent" } else { "ai.ask" }, if ty == "agent" { json!({"task": if p["text"].is_null() { json!("{{ $json.chatInput }}") } else { s("text") }}) } else { json!({"prompt": if p["text"].is_null() { if p["prompt"].is_null() { json!("{{ $json.text }}") } else { s("prompt") } } else { s("text") }}) }, "This AI step now uses the model on this computer; pick an AI connection if it should use another.".into()),
        _ => ("logic.noop", json!({}), format!("n8n's '{ty}' step (version {version}) has no match in Joy Flow yet. It passes items through unchanged. Its n8n settings: {}", p.to_string().chars().take(600).collect::<String>())),
    }
}

/// Turns an n8n export into a Joy Flow workflow. Returns the workflow and remarks.
/// n8n's chat model steps (Ollama, OpenAI, Anthropic and the rest) hang under an AI step
/// through an `ai_languageModel` line. In Joy Flow the AI step names its own model, so the
/// model step is folded into it. Returns: model step name -> (AI step it serves, model, provider).
fn language_models(n: &Value) -> std::collections::HashMap<String, (String, String, String)> {
    let mut out = std::collections::HashMap::new();
    let types: std::collections::HashMap<String, (String, Value)> = n["nodes"].as_array().into_iter().flatten()
        .map(|x| (text(&x["name"]), (text(&x["type"]).rsplit('.').next().unwrap_or("").to_string(), x["parameters"].clone())))
        .collect();
    for (from, outs) in n["connections"].as_object().into_iter().flatten() {
        let Some(target) = outs["ai_languageModel"].as_array().and_then(|a| a.first()).and_then(|a| a.as_array()).and_then(|a| a.first()) else { continue };
        let Some((ty, p)) = types.get(from) else { continue };
        let model = if p["model"].is_object() { text(&p["model"]["value"]) } else { text(&p["model"]) };
        let model = if model.is_empty() { text(&p["modelName"]) } else { model };
        let provider = ty.trim_start_matches("lmChat").trim_start_matches("lm").to_string();
        out.insert(from.clone(), (text(&target["node"]), model, provider));
    }
    out
}

pub fn convert(n: &Value) -> Result<(Value, Vec<String>), String> {
    let list = n["nodes"].as_array().ok_or("this n8n file has no steps")?;
    let (mut nodes, mut remarks, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    let mut ids = std::collections::HashMap::new();
    let mut loops_new = std::collections::HashSet::new();
    let models = language_models(n);
    let mut model_for: std::collections::HashMap<String, (String, String)> = std::collections::HashMap::new();
    for (target, model, provider) in models.values() {
        model_for.insert(target.clone(), (model.clone(), provider.clone()));
    }
    for (i, x) in list.iter().enumerate() {
        let full = text(&x["type"]);
        let ty = full.rsplit('.').next().unwrap_or(&full).to_string();
        let version = x["typeVersion"].as_f64().unwrap_or(1.0);
        let name = text(&x["name"]);
        // A chat model step that only feeds an AI step: folded into that step below.
        if models.contains_key(&name) {
            continue;
        }
        let (kind, mut params, mut remark) = step(&ty, version, &x["parameters"]);
        if let Some((model, provider)) = model_for.get(&name) {
            if kind.starts_with("ai.") && !model.is_empty() {
                params["model"] = json!(model);
            }
            remark = if provider.eq_ignore_ascii_case("ollama") {
                format!("In n8n this used Ollama's {model}. It now asks the AI on this computer with that model name; to use Ollama itself, pick an AI connection pointed at http://127.0.0.1:11434/v1.")
            } else {
                format!("In n8n this used {provider} ({model}). Pick an AI connection for {provider} so it keeps using it; until then it asks the AI on this computer.")
            };
        }
        let id = format!("n{}", i + 1);
        if ty == "splitInBatches" && version >= 3.0 {
            loops_new.insert(name.clone());
        }
        let pos = json!([x["position"][0].as_f64().unwrap_or(i as f64 * 260.0).round(), x["position"][1].as_f64().unwrap_or(160.0).round()]);
        if !remark.is_empty() {
            remarks.push(format!("{name}: {remark}"));
            if kind == "logic.noop" {
                notes.push(json!({"id": format!("note{}", i + 1), "type": "note", "name": format!("About {name}"), "params": {"text": remark}, "pos": [pos[0], pos[1].as_f64().unwrap_or(0.0) + 90.0]}));
            }
        }
        let mut node = json!({"id": id, "type": kind, "name": name, "params": params, "pos": pos});
        if x["disabled"] == true {
            node["disabled"] = json!(true);
        }
        if x["continueOnFail"] == true || x["onError"] == "continueRegularOutput" {
            node["on_error"] = json!("continue");
        }
        if x["retryOnFail"] == true {
            node["retry"] = json!({"times": x["maxTries"].as_u64().unwrap_or(3).saturating_sub(1), "wait_ms": x["waitBetweenTries"].as_u64().unwrap_or(1000)});
        }
        ids.insert(name, (id, kind));
        nodes.push(node);
    }
    let mut edges = Vec::new();
    for (from, outs) in n["connections"].as_object().into_iter().flatten() {
        let Some((fid, fkind)) = ids.get(from) else { continue };
        let kind = crate::nodes::kind(fkind).ok_or("unknown step")?;
        for (index, targets) in outs["main"].as_array().into_iter().flatten().enumerate() {
            // n8n's newer Loop puts "done" first and "loop" second; ours is the other way round.
            let index = if loops_new.contains(from) { 1 - index.min(1) } else { index };
            let Some(out) = kind.outputs.get(index).or(kind.outputs.last()) else { continue };
            for t in targets.as_array().into_iter().flatten() {
                let Some((tid, tkind)) = ids.get(&text(&t["node"])) else { continue };
                let tk = crate::nodes::kind(tkind).ok_or("unknown step")?;
                let Some(inp) = tk.inputs.get(t["index"].as_u64().unwrap_or(0) as usize).or(tk.inputs.first()) else { continue };
                edges.push(json!({"from": fid, "out": out, "to": tid, "in": inp}));
            }
        }
    }
    nodes.extend(notes);
    let name = if text(&n["name"]).is_empty() { "From n8n".to_string() } else { text(&n["name"]) };
    Ok((json!({"name": name, "nodes": nodes, "edges": edges, "active": false}), remarks))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_n8n_export_comes_across_and_runs() {
        let _h = crate::test_home("n8n");
        let n = json!({"name": "Orders", "nodes": [
            {"parameters": {}, "name": "Start", "type": "n8n-nodes-base.manualTrigger", "typeVersion": 1, "position": [0, 0]},
            {"parameters": {"jsCode": "return [{json: {total: 120, who: 'Ann'}}, {json: {total: 20, who: 'Bo'}}];"}, "name": "Make", "type": "n8n-nodes-base.code", "typeVersion": 2, "position": [200, 0]},
            {"parameters": {"conditions": {"conditions": [{"leftValue": "={{ $json.total }}", "rightValue": 100, "operator": {"type": "number", "operation": "gt"}}], "combinator": "and"}}, "name": "Big?", "type": "n8n-nodes-base.if", "typeVersion": 2, "position": [400, 0]},
            {"parameters": {"assignments": {"assignments": [{"name": "label", "value": "=Big order from {{ $json.who }}", "type": "string"}]}}, "name": "Label", "type": "n8n-nodes-base.set", "typeVersion": 3.4, "position": [600, -80]},
            {"parameters": {"resource": "sheet"}, "name": "Sheet", "type": "n8n-nodes-base.googleSheets", "typeVersion": 4, "position": [600, 80]},
            {"parameters": {"content": "Remember the tax."}, "name": "Sticky", "type": "n8n-nodes-base.stickyNote", "typeVersion": 1, "position": [0, 200]},
            {"parameters": {"rule": {"interval": [{"field": "weeks", "triggerAtDay": [1, 3], "triggerAtHour": 9, "triggerAtMinute": 30}]}}, "name": "Weekly", "type": "n8n-nodes-base.scheduleTrigger", "typeVersion": 1.2, "position": [0, 400]},
            {"parameters": {"batchSize": 5}, "name": "Loop", "type": "n8n-nodes-base.splitInBatches", "typeVersion": 3, "position": [200, 400]}
        ], "connections": {"Start": {"main": [[{"node": "Make", "type": "main", "index": 0}]]}, "Make": {"main": [[{"node": "Big?", "type": "main", "index": 0}]]}, "Big?": {"main": [[{"node": "Label", "type": "main", "index": 0}], [{"node": "Sheet", "type": "main", "index": 0}]]}, "Weekly": {"main": [[{"node": "Loop", "type": "main", "index": 0}]]}, "Loop": {"main": [[{"node": "Sheet", "type": "main", "index": 0}], [{"node": "Make", "type": "main", "index": 0}]]}}});
        assert!(looks_like(&n));
        let (wf, remarks) = convert(&n).unwrap();
        let ty: Vec<&str> = wf["nodes"].as_array().unwrap().iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(ty, ["trigger.manual", "code.js", "logic.if", "data.set", "logic.noop", "note", "trigger.schedule", "logic.loop", "note"]);
        assert_eq!(wf["nodes"][6]["params"], json!({"mode": "weekly", "time": "09:30", "days": "mon,wed"}));
        assert!(remarks.len() == 1 && remarks[0].contains("googleSheets"));
        let e: Vec<String> = wf["edges"].as_array().unwrap().iter().map(|e| format!("{}.{}>{}", e["from"].as_str().unwrap(), e["out"].as_str().unwrap(), e["to"].as_str().unwrap())).collect();
        assert!(e.contains(&"n3.true>n4".to_string()) && e.contains(&"n3.false>n5".to_string()) && e.contains(&"n8.done>n5".to_string()) && e.contains(&"n8.loop>n2".to_string()), "{e:?}");
        // It saves and runs as it is.
        let saved = crate::store::save_workflow(wf).unwrap();
        let (_, r) = crate::engine::run(crate::engine::Start { workflow: saved, trigger: Some("n1".into()), ..Default::default() }, crate::store::new_id("r"), Default::default());
        assert_eq!(r.unwrap(), vec![json!({"total": 20, "who": "Bo"})]);
    }

    #[test]
    fn chat_model_steps_fold_into_the_ai_step_and_mcp_trigger_starts() {
        let n = json!({"name": "News", "nodes": [
            {"parameters": {"path": "joycreate"}, "name": "MCP", "type": "@n8n/n8n-nodes-langchain.mcpTrigger", "typeVersion": 1, "position": [0, 0]},
            {"parameters": {"text": "=Summarise {{ $json.title }}"}, "name": "Sum", "type": "@n8n/n8n-nodes-langchain.chainLlm", "typeVersion": 1.4, "position": [200, 0]},
            {"parameters": {"model": "llama3.2:latest", "options": {}}, "name": "Ollama Chat Model", "type": "@n8n/n8n-nodes-langchain.lmChatOllama", "typeVersion": 1, "position": [200, 200]}
        ], "connections": {
            "MCP": {"main": [[{"node": "Sum", "type": "main", "index": 0}]]},
            "Ollama Chat Model": {"ai_languageModel": [[{"node": "Sum", "type": "ai_languageModel", "index": 0}]]}
        }});
        let (wf, remarks) = convert(&n).unwrap();
        let ty: Vec<&str> = wf["nodes"].as_array().unwrap().iter().map(|x| x["type"].as_str().unwrap()).collect();
        assert_eq!(ty, ["trigger.manual", "ai.ask"], "the model step is folded in, no pass-through left");
        assert_eq!(wf["nodes"][1]["params"]["model"], json!("llama3.2:latest"));
        assert!(remarks.iter().any(|r| r.contains("Ollama") && r.contains("11434")), "{remarks:?}");
        assert!(remarks.iter().any(|r| r.contains("MCP tool")), "{remarks:?}");
        assert_eq!(wf["edges"].as_array().unwrap().len(), 1);
    }
}
