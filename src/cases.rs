//! Tests for workflows: saved cases, each with the data to start from and the answer
//! expected. They live in the workflow itself, under `tests`:
//!
//! ```json
//! { "name": "A new customer is greeted",
//!   "data": {"name": "Ada"},
//!   "trigger": "in",
//!   "pins": { "send": [{"sent": true}] },
//!   "expect": { "status": "success", "result": [{"greeting": "Hello Ada"}],
//!               "contains": "Ada", "steps": ["greet"], "not_steps": ["refuse"] } }
//! ```
//!
//! `pins` stand in for steps that reach outside (a mail sent, a payment taken), so a test
//! can be run as often as wanted. `expect.result` need only name what matters: fields it
//! leaves out may hold anything.

use crate::engine::{self, Start};
use crate::{expr, store};
use serde_json::{json, Value};

/// Whether `got` holds everything `want` asks for: objects may have more fields, lists
/// more entries after the ones named; numbers are the same whatever way they are written.
pub fn holds(want: &Value, got: &Value, at: &str) -> Result<(), String> {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w.iter().try_for_each(|(k, v)| holds(v, g.get(k).unwrap_or(&Value::Null), &format!("{at}.{k}"))),
        (Value::Array(w), Value::Array(g)) => {
            if w.len() > g.len() {
                return Err(format!("{at}: {} expected, {} came", count(w.len()), count(g.len())));
            }
            w.iter().enumerate().try_for_each(|(i, v)| holds(v, &g[i], &format!("{at}[{i}]")))
        }
        (Value::Number(w), Value::Number(g)) if w.as_f64() == g.as_f64() => Ok(()),
        (w, g) if w == g => Ok(()),
        (w, g) => Err(format!("{at}: expected {w}, got {g}")),
    }
}

fn count(n: usize) -> String {
    format!("{n} item{}", if n == 1 { "" } else { "s" })
}

/// Runs one case and says what was wrong with the outcome (nothing = it passed).
/// Returns (the reasons it failed, the run's record).
pub fn run_one(wf: &Value, case: &Value) -> (Vec<String>, Value) {
    let mut wf = wf.clone();
    wf.as_object_mut().map(|o| o.remove("tests"));
    // A test never starts the failure workflow and is held to no start limits.
    for (id, items) in case["pins"].as_object().into_iter().flatten() {
        match wf["nodes"].as_array_mut().into_iter().flatten().find(|n| n["id"] == id.as_str() || n["name"] == id.as_str()) {
            Some(n) => n["pinned"] = if items.is_array() { items.clone() } else { json!([items]) },
            None => return (vec![format!("The test stands in for a step '{id}', and the workflow has no such step.")], Value::Null),
        }
    }
    let data = match &case["data"] {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        o => vec![o.clone()],
    };
    let trigger = case["trigger"].as_str().filter(|t| !t.is_empty()).map(String::from);
    if let Err(e) = engine::pick_trigger(&wf, trigger.as_deref()) {
        return (vec![e], Value::Null);
    }
    let (record, result) = engine::run(Start { workflow: wf, trigger, mode: "test".into(), data, ..Default::default() }, store::new_id("r"), Default::default());
    let want = &case["expect"];
    let mut wrong = Vec::new();
    let status = want["status"].as_str().unwrap_or("success");
    let got = if record["status"] == "success" { "success" } else { "error" };
    if status != got {
        wrong.push(match &result {
            Err(e) => format!("It was expected to go well, and failed: {e}"),
            Ok(_) => "It was expected to fail, and went well.".to_string(),
        });
    }
    let items = result.clone().unwrap_or_default();
    if !want["result"].is_null() {
        let expected = if want["result"].is_array() { want["result"].clone() } else { json!([want["result"]]) };
        if let Err(e) = holds(&expected, &Value::Array(items.clone()), "result") {
            wrong.push(e);
        }
    }
    if let Some(text) = want["contains"].as_str().filter(|t| !t.is_empty()) {
        let hay = match &result {
            Ok(i) => Value::Array(i.clone()).to_string(),
            Err(e) => e.clone(),
        };
        if !hay.to_lowercase().contains(&text.to_lowercase()) {
            wrong.push(format!("\"{text}\" is nowhere in the {}.", if result.is_ok() { "result" } else { "error" }));
        }
    }
    let ran: Vec<String> = record["steps"].as_array().into_iter().flatten().filter(|s| s["skipped"] != true).flat_map(|s| [expr::text(&s["node"]), expr::text(&s["name"])]).collect();
    for s in want["steps"].as_array().into_iter().flatten().map(expr::text) {
        if !ran.contains(&s) {
            wrong.push(format!("The step '{s}' was expected to run, and did not."));
        }
    }
    for s in want["not_steps"].as_array().into_iter().flatten().map(expr::text) {
        if ran.contains(&s) {
            wrong.push(format!("The step '{s}' ran, and was expected not to."));
        }
    }
    (wrong, record)
}

/// Runs the workflow's tests (all, or the one named). The answer:
/// `{tests, passed, failed, results: [{name, ok, why: [...], run, ms}]}`.
pub fn run_all(wf: &Value, only: Option<&str>) -> Value {
    let mut results = Vec::new();
    for (i, case) in wf["tests"].as_array().into_iter().flatten().enumerate() {
        let name = case["name"].as_str().filter(|n| !n.trim().is_empty()).map(String::from).unwrap_or_else(|| format!("Test {}", i + 1));
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let (why, record) = run_one(wf, case);
        results.push(json!({"name": name, "ok": why.is_empty(), "why": why, "run": record["id"], "ms": record["ms"]}));
    }
    let passed = results.iter().filter(|r| r["ok"] == true).count();
    json!({"tests": results.len(), "passed": passed, "failed": results.len() - passed, "results": results})
}

/// Before a workflow is switched on: with "run the tests first" ticked
/// (`settings.test_before_on`), every test must pass, or it stays off and the reason is said.
pub fn gate(wf: &Value) -> Result<(), String> {
    if wf["settings"]["test_before_on"] != true || wf["tests"].as_array().map_or(true, |t| t.is_empty()) {
        return Ok(());
    }
    let r = run_all(wf, None);
    if r["failed"] == 0 {
        return Ok(());
    }
    let first = r["results"].as_array().into_iter().flatten().find(|t| t["ok"] != true).cloned().unwrap_or(Value::Null);
    Err(format!("Not switched on: {} of its {} tests failed. \"{}\": {}", r["failed"], r["tests"], expr::text(&first["name"]), first["why"].as_array().into_iter().flatten().map(expr::text).collect::<Vec<_>>().join(" ")))
}

/// A test made from a run that went the way it should: the same start, the same answer.
pub fn from_run(run: &Value, name: &str) -> Value {
    let failed = run["status"] != "success";
    let mut expect = json!({"status": if failed { "error" } else { "success" }});
    if failed {
        expect["contains"] = run["error"].clone();
    } else {
        expect["result"] = run["result"].clone();
    }
    json!({"name": name, "data": run["trigger_data"], "expect": expect})
}

/// Publish: the saved draft becomes the copy that runs. Where the workflow asks for its
/// tests before it is trusted, a failing test keeps the old live copy in place.
pub fn publish(w: &Value) -> Result<Value, String> {
    if w["settings"]["keep_live"] != true {
        return Err("This workflow keeps no live copy: what is saved is what runs. Tick \"Keep a live copy\" in its settings first.".into());
    }
    gate(w).map_err(|e| e.replacen("Not switched on", "Not published", 1))?;
    let mut w = w.clone();
    w["live"] = crate::store::snapshot(&w);
    crate::store::save_workflow(w)
}
