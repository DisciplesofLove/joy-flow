//! `joyflow mcp`: Joy Flow as an MCP tool server (lines of JSON on standard input and
//! output), so A.T.O.M, Claude or any other assistant on this computer can list, build, run
//! and switch workflows. It works on the same files as the engine.
use crate::engine::{self, Start};
use crate::expr::text;
use crate::store;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

fn tools() -> Value {
    let obj = |props: Value, required: Value| json!({"type": "object", "properties": props, "required": required});
    json!([
        {"name": "list_workflows", "description": "List the saved Joy Flow workflows: id, name, whether switched on, and their steps.", "inputSchema": obj(json!({}), json!([]))},
        {"name": "run_workflow", "description": "Run a workflow now and return its result items. 'workflow' is its name or id. 'data' is an optional object or list of objects to start with.", "inputSchema": obj(json!({"workflow": {"type": "string"}, "data": {}}), json!(["workflow"]))},
        {"name": "build_workflow", "description": "Make a new workflow from a plain-English description (uses the local AI) and save it switched off. Returns its id, name and steps for review.", "inputSchema": obj(json!({"description": {"type": "string"}}), json!(["description"]))},
        {"name": "save_workflow", "description": "Save a workflow written in Joy Flow's short form: {name, steps: [{id, type, name, params, after}]}. Call list_step_types first. It is saved switched off.", "inputSchema": obj(json!({"workflow": {"type": "object"}}), json!(["workflow"]))},
        {"name": "list_step_types", "description": "The kinds of step a workflow can use, with their settings and outputs.", "inputSchema": obj(json!({}), json!([]))},
        {"name": "switch_workflow", "description": "Switch a workflow on (its schedules and webhooks go live) or off.", "inputSchema": obj(json!({"workflow": {"type": "string"}, "on": {"type": "boolean"}}), json!(["workflow", "on"]))},
        {"name": "list_runs", "description": "The latest runs (optionally of one workflow) with their result or error.", "inputSchema": obj(json!({"workflow": {"type": "string"}, "limit": {"type": "number"}, "status": {"type": "string", "description": "failed, success, running, waiting, queued or stopped"}, "search": {"type": "string", "description": "Words to find in the workflow's name, the error or the data a step worked on"}}), json!([]))},
        {"name": "test_workflow", "description": "Run a workflow's saved tests (its `tests` list: each has `data` to start from, optional `pins` standing in for steps that reach outside, and `expect` with status, result, contains, steps, not_steps). Says which passed and why the others failed.", "inputSchema": obj(json!({"workflow": {"type": "string"}, "only": {"type": "string", "description": "One test's name"}}), json!(["workflow"]))},
        {"name": "publish_workflow", "description": "For a workflow that keeps a live copy (settings.keep_live): make its saved draft the copy that runs. Saving such a workflow changes only the draft; schedules, web calls, other workflows and run_workflow use the published copy until this is called. If the workflow asks for its tests first, a failing test keeps the old copy in place.", "inputSchema": obj(json!({"workflow": {"type": "string"}}), json!(["workflow"]))},
        {"name": "run_stats", "description": "How each workflow has done in the last days (default 7): runs, how many failed, the usual and the slowest time, the last error. The ones that fail most come first.", "inputSchema": obj(json!({"days": {"type": "number"}}), json!([]))},
        {"name": "get_run", "description": "One run step by step: what each step received and gave, and any error.", "inputSchema": obj(json!({"run": {"type": "string"}}), json!(["run"]))}
    ])
}

fn find(which: &str) -> Result<Value, String> {
    store::workflow(which.trim()).or_else(|| store::workflows().into_iter().find(|w| w["name"] == which.trim())).ok_or_else(|| format!("there is no workflow '{which}'"))
}

pub fn call(name: &str, a: &Value) -> Result<Value, String> {
    match name {
        "list_workflows" => Ok(Value::Array(store::workflows().iter().map(|w| json!({"id": w["id"], "name": w["name"], "on": w["active"], "steps": crate::build::simplify(w)["steps"].as_array().map(|s| s.iter().map(|s| json!({"name": s["name"], "type": s["type"]})).collect::<Vec<_>>())})).collect())),
        "list_step_types" => Ok(crate::nodes::catalog()),
        "run_workflow" => {
            let wf = store::live_copy(find(&text(&a["workflow"]))?);
            let data = match &a["data"] {
                Value::Array(d) => d.clone(),
                Value::Null => vec![],
                o => vec![o.clone()],
            };
            let (record, result) = engine::run(Start { workflow: wf, trigger: None, mode: "mcp".into(), data, respond: None, depth: 0 , resume: None }, store::new_id("r"), Default::default());
            match result {
                Ok(items) => Ok(json!({"run": record["id"], "status": "success", "result": items})),
                Err(e) => Err(format!("the run failed: {e} (run {})", text(&record["id"]))),
            }
        }
        "build_workflow" => {
            let built = crate::build::build(&text(&a["description"]), None, "")?;
            let wf = store::save_workflow(built["workflow"].clone())?;
            Ok(json!({"id": wf["id"], "name": wf["name"], "on": false, "notes": built["notes"], "tested": {"tests": built["tested"]["tests"], "passed": built["tested"]["passed"], "failed": built["tested"]["failed"]}, "steps": crate::build::simplify(&wf)["steps"]}))
        }
        "save_workflow" => {
            let (mut wf, notes) = crate::build::assemble(&a["workflow"]).map_err(|p| p.join("; "))?;
            wf["id"] = Value::Null;
            let wf = store::save_workflow(wf)?;
            Ok(json!({"id": wf["id"], "name": wf["name"], "on": false, "notes": notes}))
        }
        "switch_workflow" => {
            let mut wf = find(&text(&a["workflow"]))?;
            wf["active"] = json!(a["on"] == true);
            if wf["active"] == true {
                crate::cases::gate(&wf)?;
            }
            let wf = store::save_workflow(wf)?;
            Ok(json!({"name": wf["name"], "on": wf["active"], "note": "A running engine notices within 15 seconds."}))
        }
        "list_runs" => {
            let wid = match a["workflow"].as_str().filter(|w| !w.trim().is_empty()) {
                Some(w) => text(&find(w)?["id"]),
                None => String::new(),
            };
            let limit = a["limit"].as_u64().unwrap_or(20).min(200) as usize;
            let (status, search) = (text(&a["status"]), text(&a["search"]));
            if status.is_empty() && search.trim().is_empty() {
                return Ok(Value::Array(store::runs(&wid, limit)));
            }
            Ok(Value::Array(store::search_runs(&wid, &status, &search, limit)))
        }
        "publish_workflow" => {
            let w = crate::cases::publish(&find(&text(&a["workflow"]))?)?;
            crate::sched::CHANGED.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(json!({"id": w["id"], "name": w["name"], "published": w["live"]["published"]}))
        }
        "test_workflow" => Ok(crate::cases::run_all(&find(&text(&a["workflow"]))?, a["only"].as_str())),
        "run_stats" => {
            let days = a["days"].as_f64().filter(|d| *d > 0.0).unwrap_or(7.0).min(366.0);
            Ok(store::run_stats(crate::clock::now_ms() - (days * 86_400_000.0) as i64))
        }
        "get_run" => store::find_run(&text(&a["run"])).ok_or_else(|| "there is no such run".into()),
        o => Err(format!("there is no tool '{o}'")),
    }
}

/// Answers one JSON-RPC message; None for notices.
pub fn answer(msg: &Value) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let ok = |result: Value| Some(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    match msg["method"].as_str().unwrap_or("") {
        "initialize" => ok(json!({"protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"), "capabilities": {"tools": {}}, "serverInfo": {"name": "joyflow", "version": env!("CARGO_PKG_VERSION")}, "instructions": "Joy Flow runs workflows on this computer. New and built workflows are saved switched off; ask the person before switching one on."})),
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": tools()})),
        "tools/call" => {
            let r = call(msg["params"]["name"].as_str().unwrap_or(""), &msg["params"]["arguments"]);
            ok(match r {
                Ok(v) => json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default()}], "structuredContent": if v.is_object() { v } else { json!({"result": v}) }}),
                Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
            })
        }
        m => Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("unknown method {m}")}})),
    }
}

pub fn serve() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(a) = answer(&msg) {
            writeln!(out, "{a}").and_then(|_| out.flush()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}
