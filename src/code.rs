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

/// What Python is handed (with `-c`). It reads the items and your code from its input, runs
/// the code as the body of a function, and writes one line of JSON after a marker; whatever
/// the code printed is kept apart as its log.
const PY: &str = r#"
import sys, json, io, traceback
d = json.loads(sys.stdin.buffer.read().decode("utf-8"))
out = sys.stdout
log = io.StringIO()
sys.stdout = log
res = {}
at = None
try:
    src = "def __step(items, item, index, vars, trigger):\n" + "".join("    " + l + "\n" for l in d["code"].splitlines()) + "    return None\n"
    g = {"__name__": "__step__"}
    exec(compile(src, "<your code>", "exec"), g)
    items = d["items"]
    if d["each"]:
        r = []
        for i in range(len(items)):
            at = i
            one = g["__step"](items, items[i], i, d["vars"], d["trigger"])
            r.append(items[i] if one is None else one)
    else:
        r = g["__step"](items, items[0] if items else {}, 0, d["vars"], d["trigger"])
        if r is None:
            r = items
    json.dumps(r, default=str)
    res = {"r": r}
except SyntaxError as e:
    res = {"error": "%s (line %s of your code)" % (e.msg, (e.lineno or 1) - 1)}
except BaseException as e:
    line = None
    for f in traceback.extract_tb(e.__traceback__):
        if f.filename == "<your code>":
            line = f.lineno - 1
    res = {"error": "%s%s: %s%s" % ("" if at is None else "item %d: " % (at + 1), type(e).__name__, e, "" if line is None else " (line %d of your code)" % line)}
res["log"] = log.getvalue()[:20000]
out.buffer.write(("\n@@joyflow@@" + json.dumps(res, default=str)).encode("utf-8"))
out.flush()
"#;

/// The Python on this computer: the one named, or the first of python3, python and (on
/// Windows) py that answers as Python 3.
pub fn find_python(named: &str) -> Result<String, String> {
    let is3 = |p: &str| std::process::Command::new(p).args(["-c", "import sys; print(sys.version_info[0])"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "3").unwrap_or(false);
    let named = named.trim();
    if !named.is_empty() {
        return if is3(named) { Ok(named.to_string()) } else { Err(format!("'{named}' is not a Python 3 on this computer.")) };
    }
    static FOUND: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    FOUND.get_or_init(|| ["python3", "python", "py"].into_iter().find(|p| is3(p)).map(String::from)).clone().ok_or_else(|| "Python 3 is not installed on this computer (python3, python and py were tried). Install it from python.org, or name its program in this step.".to_string())
}

/// The Python step. Unlike `run`, this is the computer's own Python: the code can use every
/// package installed here, and also files, the network and programs, so it is asked for
/// like any other program. `each` runs the code once per item, in one Python.
#[allow(clippy::too_many_arguments)]
pub fn python(program: &str, code: &str, items: &[Value], each: bool, vars: &Value, trigger: &Value, folder: &str, limit: std::time::Duration, stop: &std::sync::atomic::AtomicBool) -> Result<(Value, Vec<String>), String> {
    let input = json!({"code": code, "items": items, "each": each, "vars": vars, "trigger": trigger}).to_string();
    let done = crate::nodes::command(program, &["-c".to_string(), PY.to_string()], &input, folder, limit, stop)?;
    let printed = crate::expr::text(&done["stdout"]);
    let Some((_, answer)) = printed.rsplit_once("\n@@joyflow@@") else {
        let said = crate::expr::text(&done["stderr"]);
        return Err(format!("Python ended without an answer (code {}){}", done["code"], if said.trim().is_empty() { ".".to_string() } else { format!(": {}", said.trim().chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect::<String>()) }));
    };
    let v: Value = serde_json::from_str(answer).map_err(|e| format!("the code's result can't be read: {e}"))?;
    let log: Vec<String> = crate::expr::text(&v["log"]).lines().take(200).map(String::from).collect();
    if let Some(e) = v["error"].as_str() {
        return Err(format!("the code failed: {e}{}", if log.is_empty() { String::new() } else { format!("\nIt had printed: {}", log.join(" / ").chars().take(300).collect::<String>()) }));
    }
    Ok((v["r"].clone(), log))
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

    #[test]
    fn python_runs_on_the_items_with_this_computer_s_python() {
        let Ok(py) = find_python("") else {
            eprintln!("no Python 3 here: the Python step is not tested");
            return;
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let go = |code: &str, each: bool| python(&py, code, &[json!({"n": 1}), json!({"n": 2}), json!({"n": 3})], each, &json!({"k": "x"}), &json!({"from": "t"}), "", std::time::Duration::from_secs(20), &stop);
        // Once for all: a list back, the standard library at hand, print() kept as the log.
        let (r, log) = go("import statistics\nprint('got', len(items))\nreturn [{'mean': statistics.mean(i['n'] for i in items), 'v': vars['k'], 'from': trigger['from']}]", false).unwrap();
        assert_eq!(r, json!([{"mean": 2, "v": "x", "from": "t"}]));
        assert_eq!(log, ["got 3"]);
        // Per item: return something new, or change the item and return nothing.
        assert_eq!(go("return {'double': item['n'] * 2, 'at': index}", true).unwrap().0, json!([{"double": 2, "at": 0}, {"double": 4, "at": 1}, {"double": 6, "at": 2}]));
        assert_eq!(go("item['seen'] = True", true).unwrap().0, json!([{"n": 1, "seen": true}, {"n": 2, "seen": true}, {"n": 3, "seen": true}]));
        // Nothing returned for all items: the items pass on. Text with odd letters survives the trip.
        assert_eq!(go("pass", false).unwrap().0, json!([{"n": 1}, {"n": 2}, {"n": 3}]));
        assert_eq!(go("return [{'t': 'żółć ✓'}]", false).unwrap().0, json!([{"t": "żółć ✓"}]));
        // Mistakes come back plainly, with the line and the item.
        let e = go("x = 1\nreturn nope", false).unwrap_err();
        assert!(e.contains("NameError") && e.contains("line 2 of your code"), "{e}");
        let e = go("return 10 / (2 - item['n'])", true).unwrap_err();
        assert!(e.contains("item 2: ZeroDivisionError"), "{e}");
        assert!(go("return [", false).unwrap_err().contains("line 1 of your code"));
        // sys.exit and a hang are both ended with a plain reason.
        assert!(go("import sys\nsys.exit(3)", false).unwrap_err().contains("SystemExit"));
        let slow = python(&py, "import time\ntime.sleep(30)", &[], false, &Value::Null, &Value::Null, "", std::time::Duration::from_secs(1), &stop).unwrap_err();
        assert!(slow.contains("longer than 1 seconds"), "{slow}");
        assert!(find_python("/no/such/python").is_err());
    }
}
