//! The Code step: JavaScript in a closed box. The code sees the items and gives items back;
//! it has no files, no network and no programs. Loops and call depth are capped so a slip
//! can't hang a run.
use boa_engine::{Context, Source};
use serde_json::{json, Value};

/// Runs `code`. `index` is the item it is for (None = once for all items). Returns what the
/// code returned and what it logged.
pub fn run(code: &str, items: &[Value], index: Option<usize>, vars: &Value, trigger: &Value) -> Result<(Value, Vec<String>), String> {
    let mut c = Context::default();
    c.runtime_limits_mut().set_loop_iteration_limit(20_000_000);
    c.runtime_limits_mut().set_recursion_limit(400);
    let data = json!({"items": items, "index": index, "vars": vars, "trigger": trigger});
    let lit = serde_json::to_string(&data.to_string()).map_err(|e| e.to_string())?;
    // Items also answer to `.json` (themselves), so code written for n8n reads the same.
    let src = format!(
        r#"(function(){{
const __d = JSON.parse({lit}); const __log = [];
const __w = o => (o && typeof o === "object" && !Array.isArray(o) && !("json" in o)) ? Object.defineProperty(o, "json", {{get(){{return this}}, enumerable: false, configurable: true}}) : o;
const items = __d.items.map(__w);
const $index = __d.index === null ? 0 : __d.index;
const item = items[$index] === undefined ? {{}} : items[$index]; const $json = item;
const $input = {{all: () => items, first: () => items[0], last: () => items[items.length - 1], item: item}};
const $vars = __d.vars, $trigger = __d.trigger, $now = new Date();
const console = {{}}; for (const k of ["log", "info", "warn", "error", "debug"]) console[k] = (...a) => {{ if (__log.length < 200) __log.push(a.map(x => typeof x === "string" ? x : JSON.stringify(x)).join(" ")) }};
const __r = (function(){{ "use strict";
{code}
}})();
return JSON.stringify({{r: __r === undefined ? (__d.index === null ? items : item) : __r, log: __log}});
}})()"#
    );
    let out = c.eval(Source::from_bytes(src.as_bytes())).map_err(|e| {
        let m = e.to_string();
        if m.contains("loop iteration limit") {
            "the code looped more than 20 million times; it was stopped".to_string()
        } else {
            format!("the code failed: {m}")
        }
    })?;
    let text = out.as_string().map(|s| s.to_std_string_escaped()).ok_or("the code gave back something that isn't data")?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("the code's result can't be read: {e}"))?;
    let log = v["log"].as_array().map(|l| l.iter().map(|x| crate::expr::text(x)).collect()).unwrap_or_default();
    Ok((unwrap(v["r"].clone()), log))
}

/// n8n code returns `[{json: {...}}]`: take the inside.
fn unwrap(v: Value) -> Value {
    let wrapped = |o: &Value| o.as_object().map(|m| m.get("json").map(|j| j.is_object()).unwrap_or(false) && m.keys().all(|k| matches!(k.as_str(), "json" | "binary" | "pairedItem"))).unwrap_or(false);
    match v {
        Value::Array(a) if !a.is_empty() && a.iter().all(wrapped) => Value::Array(a.into_iter().map(|o| o["json"].clone()).collect()),
        o if wrapped(&o) => o["json"].clone(),
        o => o,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn code_maps_filters_logs_and_is_boxed_in() {
        let items = vec![json!({"n": 1}), json!({"n": 2}), json!({"n": 3})];
        let (r, log) = run("console.log('got', items.length); return items.filter(i => i.n > 1).map(i => ({double: i.n * 2, v: $vars.k}));", &items, None, &json!({"k": "x"}), &Value::Null).unwrap();
        assert_eq!(r, json!([{"double": 4, "v": "x"}, {"double": 6, "v": "x"}]));
        assert_eq!(log, ["got 3"]);
        // Per item: change it in place, or return something new. n8n's shapes work too.
        assert_eq!(run("item.seen = true;", &items, Some(1), &Value::Null, &Value::Null).unwrap().0, json!({"n": 2, "seen": true}));
        assert_eq!(run("return {json: {a: $json.n + $input.all().length}};", &items, Some(0), &Value::Null, &Value::Null).unwrap().0, json!({"a": 4}));
        assert_eq!(run("return $input.all().map(i => ({json: {m: i.json.n}}));", &items, None, &Value::Null, &Value::Null).unwrap().0, json!([{"m": 1}, {"m": 2}, {"m": 3}]));
        // Mistakes come back as plain failures, endless loops are stopped, and there is no way out of the box.
        assert!(run("return nope.x;", &items, None, &Value::Null, &Value::Null).unwrap_err().contains("nope"));
        assert!(run("while (true) {}", &items, None, &Value::Null, &Value::Null).unwrap_err().contains("looped"));
        assert_eq!(run("return {f: typeof fetch, r: typeof require, p: typeof process, x: typeof XMLHttpRequest};", &items, None, &Value::Null, &Value::Null).unwrap().0, json!({"f": "undefined", "r": "undefined", "p": "undefined", "x": "undefined"}));
    }
}
