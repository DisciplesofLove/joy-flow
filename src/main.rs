//! Joy Flow: the workflow engine of Joy OS. See the README beside this crate.
//!
//!   joyflow serve [--port N] [--open]   the engine, with the editor at http://127.0.0.1:5670/
//!   joyflow run WORKFLOW [--data JSON]  run a workflow now (a file, a name or an id); prints the result
//!   joyflow list                        the saved workflows
//!   joyflow runs [WORKFLOW]             the latest runs
//!   joyflow show RUN                    one run, step by step
//!   joyflow import FILE                 save a workflow file, a signed package, an n8n export or a JoyCreate flow (it arrives switched off)
//!   joyflow import --joycreate [DIR]    bring in every flow JoyCreate's own engine saved (DIR: its flows folder)
//!   joyflow test NAME [TEST]      run a workflow's saved tests; fails (exit 1) if one does
//!   joyflow publish NAME          make the saved draft the copy that runs (workflows that keep a live copy)
//!   joyflow table [list | show NAME | csv NAME | remove NAME]   the tables workflows keep rows in
//!   joyflow secret [set NAME VALUE | copy NAME | remove NAME]   values steps read as {{ $secret.NAME }}
//!   joyflow export WORKFLOW             print a workflow
//!   joyflow pack WORKFLOW [FILE]        a workflow as a signed package
//!   joyflow trust [add KEY NAME | remove KEY | me NAME]   whose packages this computer knows
//!   joyflow shelf [add ADDRESS | remove ADDRESS | take ADDRESS PACKAGE | make FOLDER NAME WORKFLOW...]   free signed workflows on the web
//!   joyflow receipt RUN [FILE] | check FILE [DATA] | id WORKFLOW | name NAME.joy | whose NAME.joy   signed run receipts
//!   joyflow templates [ID]              the ready-made workflows; with an id, saves one
//!   joyflow app list | add ADDRESS-OR-FILE [NAME] | mcp CONNECTION [NAME] | remove NAME
//!   joyflow plugin [add FILE.wasm | remove NAME]          plug-in steps
//!   joyflow share [on [--steps] | off | new-password]     let other computers run workflows here
//!   joyflow on|off WORKFLOW             switch a workflow on or off
//!   joyflow steps                       the kinds of step
//!   joyflow signin list | set NAME KIND field=value... | remove NAME
//!   joyflow build 'WORDS' [--save]      make a workflow from plain words (uses the AI)
//!   joyflow mcp                         Joy Flow as an MCP tool server
//!   joyflow eval 'EXPRESSION' [JSON]    try an expression against an item
mod agent;
mod apps;
mod browser;
mod code;
mod backup;
mod build;
mod cases;
mod clock;
mod creds;
mod docs;
mod engine;
mod guard;
mod expr;
mod http;
mod joyflows;
mod limits;
mod mail;
mod n8n;
mod names;
mod net;
mod mcpserver;
mod nodes;
mod oauth;
mod openapi;
mod pack;
mod live;
mod mirror;
mod outside;
mod paid;
mod people;
mod peer;
mod perms;
mod plugin;
mod pg;
mod receipt;
mod sched;
mod shelf;
mod signed;
mod signin;
mod store;
mod tables;
mod usage;
mod templates;
mod watch;
#[cfg(test)]
mod tests;

use serde_json::{json, Value};
use std::process::exit;

pub const PORT: u16 = 5670;

#[cfg(test)]
pub struct TestHome(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>, pub std::path::PathBuf);

/// Tests share the process's settings, so each takes the data folder in turn.
#[cfg(test)]
pub fn test_home(name: &str) -> TestHome {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("joyflow-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("JOYFLOW_HOME", &dir);
    TestHome(g, dir)
}

fn find(which: &str) -> Result<Value, String> {
    if std::path::Path::new(which).is_file() {
        let w = store::read_json(std::path::Path::new(which)).ok_or_else(|| format!("{which} is not a workflow file (not valid JSON)"))?;
        return Ok(w);
    }
    store::workflow(which).or_else(|| store::workflows().into_iter().find(|w| w["name"] == which)).ok_or_else(|| format!("there is no workflow '{which}'"))
}

fn port(args: &[String]) -> u16 {
    args.iter().position(|a| a == "--port").and_then(|i| args.get(i + 1)).and_then(|p| p.parse().ok()).or_else(|| std::env::var("JOYFLOW_PORT").ok().and_then(|p| p.parse().ok())).unwrap_or(PORT)
}

fn real_main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).cloned().ok_or_else(|| "something is missing; run `joyflow` alone for help".to_string());
    match args.first().map(|s| s.as_str()).unwrap_or("help") {
        "serve" => http::serve(port(&args), args.iter().any(|a| a == "--open")),
        "run" => {
            // The live copy, like a schedule would run it; --draft runs what is being worked on.
            let mut wf = find(&arg(1)?)?;
            if !args.iter().any(|a| a == "--draft") {
                wf = store::live_copy(wf);
            }
            if wf["id"].as_str().map(|i| !store::safe_id(i)).unwrap_or(true) {
                wf["id"] = json!("cli");
            }
            let data = match args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)) {
                Some(d) => match serde_json::from_str::<Value>(d).map_err(|e| format!("--data is not valid JSON: {e}"))? {
                    Value::Array(a) => a,
                    o => vec![o],
                },
                None => vec![],
            };
            let trigger = args.iter().position(|a| a == "--from").and_then(|i| args.get(i + 1)).cloned();
            let (record, result) = engine::run(engine::Start { workflow: wf, trigger, mode: "manual".into(), data, respond: None, depth: 0 , resume: None }, store::new_id("r"), Default::default());
            if args.iter().any(|a| a == "--steps") {
                for s in record["steps"].as_array().into_iter().flatten() {
                    eprintln!("{:>6} ms  {:<28} in {:<4} out {}{}", s["ms"], expr::text(&s["name"]), s["items_in"], s["out"], if s["error"].is_null() { String::new() } else { format!("  ERROR {}", s["error"]) });
                }
            }
            match result {
                Ok(items) => {
                    println!("{}", serde_json::to_string_pretty(&Value::Array(items)).unwrap_or_default());
                    Ok(())
                }
                Err(e) => Err(format!("the run failed: {e} (run {})", expr::text(&record["id"]))),
            }
        }
        "list" => {
            for w in store::workflows() {
                println!("{:<24} {:<4} {:>3} steps  {}", expr::text(&w["id"]), if w["active"] == true { "on" } else { "off" }, w["nodes"].as_array().map(|n| n.len()).unwrap_or(0), expr::text(&w["name"]));
            }
            Ok(())
        }
        "table" => {
            match (args.get(1).map(|s| s.as_str()), args.get(2)) {
                (Some("show"), Some(name)) => {
                    let t = tables::read(name, &tables::Which::All, 50, true)?.ok_or_else(|| format!("there is no table '{name}'"))?;
                    println!("{}: {} rows, columns: {}", expr::text(&t["name"]), t["matching"], t["columns"].as_array().into_iter().flatten().map(expr::text).collect::<Vec<_>>().join(", "));
                    for r in t["rows"].as_array().into_iter().flatten() {
                        println!("{r}");
                    }
                }
                (Some("csv"), Some(name)) => print!("{}", tables::csv(name)?.ok_or_else(|| format!("there is no table '{name}'"))?),
                (Some("remove"), Some(name)) => println!("{}", if tables::drop(name)? { "Removed." } else { "There is no such table." }),
                (None, _) | (Some("list"), _) => {
                    for t in tables::list().as_array().into_iter().flatten() {
                        println!("{:<28} {:>7} rows  {}", expr::text(&t["name"]), t["rows"], t["columns"].as_array().into_iter().flatten().map(expr::text).collect::<Vec<_>>().join(", "));
                    }
                }
                _ => return Err("use: joyflow table [list | show NAME | csv NAME | remove NAME]".into()),
            }
            Ok(())
        }
        "runs" => {
            let wid = match args.get(1) {
                Some(w) => expr::text(&find(w)?["id"]),
                None => String::new(),
            };
            for r in store::runs(&wid, 30) {
                println!("{:<24} {:<11} {:<9} {:>7} ms  {}  {}{}", expr::text(&r["id"]), expr::text(&r["status"]), expr::text(&r["mode"]), r["ms"], expr::text(&r["started"]), expr::text(&r["workflow_name"]), if r["error"].is_null() { String::new() } else { format!("  [{}]", expr::text(&r["error"])) });
            }
            Ok(())
        }
        "show" => {
            println!("{}", serde_json::to_string_pretty(&store::find_run(&arg(1)?).ok_or("there is no such run")?).unwrap_or_default());
            Ok(())
        }
        "import" if arg(1)? == "--joycreate" => {
            // Everything JoyCreate's own engine saved, with what its steps remembered.
            let dir = args.get(2).map(std::path::PathBuf::from).unwrap_or_else(|| store::joycreate_data().join("flows"));
            for line in joyflows::import_folder(&dir)? {
                println!("{line}");
            }
            Ok(())
        }
        "import" => {
            let mut w = store::read_json(std::path::Path::new(&arg(1)?)).ok_or("that file is not a workflow (not valid JSON)")?;
            if pack::looks_like(&w) {
                let (ours, from) = pack::open(&w)?;
                w = ours;
                eprintln!("a signed package, {} '{}'; nothing was changed since it was signed", if from["known"] == true { "from a signer you know:" } else { "from someone this computer doesn't know yet, who calls themself" }, expr::text(&from["signed_by"]));
                eprintln!("  signer's key: {}", expr::text(&from["key"]));
            } else if joyflows::looks_like(&w) {
                let (ours, remarks) = joyflows::convert(&w)?;
                w = ours;
                eprintln!("this is a JoyCreate flow; it was turned into a Joy Flow workflow");
                for r in remarks {
                    eprintln!("  note: {r}");
                }
            } else if w["settings"]["allow"]["on"] != true && !n8n::looks_like(&w) {
                w["settings"]["allow"] = perms::needs(&w);
            }
            if n8n::looks_like(&w) {
                let (ours, remarks) = n8n::convert(&w)?;
                w = ours;
                w["settings"]["allow"] = perms::needs(&w);
                eprintln!("this is an n8n workflow; it was turned into a Joy Flow one");
                for r in remarks {
                    eprintln!("  note: {r}");
                }
            }
            w["id"] = Value::Null;
            w["active"] = json!(false);
            let w = store::save_workflow(w)?;
            println!("saved '{}' as {} (switched off)", expr::text(&w["name"]), expr::text(&w["id"]));
            Ok(())
        }
        "secret" => {
            match args.get(1).map(|s| s.as_str()) {
                Some("set") => {
                    creds::save(&arg(2)?, "secret", &json!({"value": arg(3)?}))?;
                    println!("saved the secret {}", arg(2)?);
                }
                // A one-time copy out of JoyCreate's Vault (JoyCreate must be open; its rules decide).
                Some("copy") => {
                    let name = arg(2)?;
                    let v = match nodes::joycreate_tool("vault_secret", &json!({"name": name, "via": "Joy Flow (copy)"}), "Joy Flow", std::time::Duration::from_secs(20))? {
                        Value::String(s) => s,
                        v if v["value"].is_string() => expr::text(&v["value"]),
                        _ => return Err(format!("JoyCreate's Vault has no secret called {name} that workflows may use")),
                    };
                    creds::save(&name, "secret", &json!({"value": v}))?;
                    println!("copied the secret {name} from JoyCreate's Vault");
                }
                Some("remove") => println!("{}", if creds::delete(&arg(2)?) { "removed" } else { "there is no such secret" }),
                _ => {
                    for c in creds::list().as_array().into_iter().flatten().filter(|c| c["kind"] == "secret") {
                        println!("{}", expr::text(&c["name"]));
                    }
                }
            }
            Ok(())
        }
        "pack" => {
            let pkg = serde_json::to_string_pretty(&pack::pack(&find(&arg(1)?)?)?).unwrap_or_default();
            match args.get(2) {
                Some(file) => {
                    std::fs::write(file, pkg).map_err(|e| format!("can't write {file}: {e}"))?;
                    println!("signed and written to {file}");
                }
                None => println!("{pkg}"),
            }
            Ok(())
        }
        "shelf" => {
            match args.get(1).map(|s| s.as_str()) {
                Some("add") => {
                    let shelf = shelf::add(&arg(2)?)?;
                    println!("added '{}' with {} workflows", expr::text(&shelf["name"]), shelf["items"].as_array().map(|i| i.len()).unwrap_or(0));
                }
                Some("remove") => shelf::remove(&arg(2)?)?,
                // joyflow shelf make FOLDER "SHELF NAME" WORKFLOW...
                Some("make") => {
                    let wfs = args[4.min(args.len())..].iter().map(|n| find(n)).collect::<Result<Vec<_>, _>>()?;
                    if wfs.is_empty() {
                        return Err("name the workflows to put on the shelf: joyflow shelf make FOLDER \"SHELF NAME\" WORKFLOW...".into());
                    }
                    let made = shelf::make(&arg(2)?, &arg(3)?, &wfs)?;
                    println!("{} signed workflows and shelf.json written to {}. Put the folder on a web server and give people the address of shelf.json.", made["items"].as_array().map(|i| i.len()).unwrap_or(0), arg(2)?);
                }
                // joyflow shelf take ADDRESS PACKAGE
                Some("take") => {
                    let (wf, from) = shelf::take(&arg(2)?, &arg(3)?)?;
                    let saved = store::save_workflow(wf)?;
                    println!("brought in '{}' (switched off), signed by {}{}", expr::text(&saved["name"]), expr::text(&from["signed_by"]), if from["known"] == true { "" } else { ", a signer this computer does not know" });
                }
                _ => {
                    for s in shelf::list() {
                        println!("{}  ({})", expr::text(&s["name"]), expr::text(&s["address"]));
                        if let Some(e) = s["error"].as_str() {
                            println!("  can't be read: {e}");
                        }
                        for i in s["items"].as_array().into_iter().flatten() {
                            println!("  {}  [{}]  signed by {}{}", expr::text(&i["name"]), expr::text(&i["package"]), expr::text(&i["signed_by"]), if i["known"] == true { "" } else { " (not known here)" });
                        }
                    }
                }
            }
            Ok(())
        }
        "receipt" => {
            match arg(1)?.as_str() {
                // The content ID of a workflow: the same on every computer that holds the same workflow.
                "id" => println!("{}", receipt::content_id(&find(&arg(2)?)?)),
                "name" => {
                    pack::set_joy_name(&args.get(2).cloned().unwrap_or_default())?;
                    match pack::joy_name() {
                        Some(n) => {
                            println!("receipts will say they are from {n}");
                            println!("for others to see that the name is yours, its owner saves this text record on {n}:");
                            println!("  {} = {}", names::RECORD, expr::text(&pack::who()?["key"]));
                            println!("Joy Flow only reads that record; it never writes to the chain.");
                        }
                        None => println!("receipts carry no .joy name"),
                    }
                }
                // What the chain says a .joy name's signing key is.
                "whose" => match names::key_of(&arg(2)?)? {
                    Some(k) => println!("{} = {k}", names::RECORD),
                    None => println!("{} has no {} record", arg(2)?, names::RECORD),
                },
                "check" => {
                    let file = arg(2)?;
                    let r: Value = serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| format!("can't read {file}: {e}"))?).map_err(|e| format!("{file} can't be read: {e}"))?;
                    let data = match args.get(3) {
                        Some(f) => Some(serde_json::from_str::<Value>(&std::fs::read_to_string(f).map_err(|e| format!("can't read {f}: {e}"))?).map_err(|e| format!("{f} can't be read: {e}"))?),
                        None => None,
                    };
                    let c = receipt::check(&r, data.as_ref())?;
                    let says = &c["says"];
                    println!("sound: signed by {} and not changed since", expr::text(&c["signer"]));
                    println!("  workflow  {}  {}", expr::text(&says["workflow"]["name"]), expr::text(&says["workflow"]["content_id"]));
                    println!("  run       {}  {}  {} steps in {} ms, started {}", expr::text(&says["run"]), expr::text(&says["status"]), says["steps"], says["ms"], expr::text(&says["started"]));
                    if let Some(n) = says["by"]["joy_name"].as_str() {
                        println!("  {}", match (c["joy_name_checked"].as_bool(), c["joy_name_ok"].as_bool()) {
                            (Some(true), Some(true)) => format!("from {n}: the name's own record holds this signing key"),
                            (Some(true), _) => format!("says it is from {n}, but that is NOT so: {}", expr::text(&c["joy_name_note"])),
                            _ => format!("says it is from {n}; the name was not checked: {}", expr::text(&c["joy_name_note"])),
                        });
                    }
                    if let Some(m) = c["output_matches"].as_bool() {
                        println!("  {}", if m { "the data given is the data this run gave" } else { "the data given is NOT the data this run gave" });
                    }
                }
                run => {
                    let r = store::find_run(run).ok_or("no run has that id")?;
                    if r["receipt"].is_null() {
                        return Err("that run has no receipt. Tick \"Keep a signed receipt of each run\" in the workflow's Settings; runs after that have one.".into());
                    }
                    let text = serde_json::to_string_pretty(&r["receipt"]).unwrap_or_default();
                    match args.get(2) {
                        Some(file) => {
                            std::fs::write(file, text).map_err(|e| format!("can't write {file}: {e}"))?;
                            println!("written to {file}");
                        }
                        None => println!("{text}"),
                    }
                }
            }
            Ok(())
        }
        "trust" => {
            match args.get(1).map(|s| s.as_str()) {
                Some("add") => pack::trust(&arg(2)?, &args[3..].join(" "))?,
                Some("remove") => pack::trust(&arg(2)?, "")?,
                Some("me") => pack::set_name(&args[2..].join(" "))?,
                _ => {}
            }
            let who = pack::who()?;
            println!("this computer signs as '{}' with the key {}", expr::text(&who["name"]), expr::text(&who["key"]));
            for t in who["trusted"].as_array().into_iter().flatten() {
                println!("  knows {}  {}", expr::text(&t["key"]), expr::text(&t["name"]));
            }
            Ok(())
        }
        "plugin" => {
            match args.get(1).map(|s| s.as_str()) {
                Some("add") => {
                    let file = arg(2)?;
                    let name = std::path::Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    let added = plugin::add(&name, &std::fs::read(&file).map_err(|e| format!("can't read {file}: {e}"))?)?;
                    println!("added the plug-in '{}'", expr::text(&added["name"]));
                }
                Some("remove") => println!("{}", if plugin::remove(&arg(2)?) { "removed" } else { "there is no such plug-in" }),
                _ => {
                    for p in plugin::list() {
                        println!("{:<20} {}  {}", expr::text(&p["name"]), expr::text(&p["label"]), if p["problem"].is_null() { expr::text(&p["about"]) } else { format!("PROBLEM: {}", expr::text(&p["problem"])) });
                    }
                }
            }
            Ok(())
        }
        "share" => {
            let now = peer::settings();
            let s = match args.get(1).map(|s| s.as_str()) {
                Some("on") => peer::save(true, args.iter().any(|a| a == "--steps"), false)?,
                Some("off") => peer::save(false, false, false)?,
                Some("new-password") => peer::save(now["on"] == true, now["steps"] == true, true)?,
                _ => now,
            };
            if s["on"] == true {
                println!("sharing is on (restart `joyflow serve` if it was off before)\n  other computers use this computer's address with port {PORT} and the password {}\n  they may run {}", expr::text(&s["token"]), if s["steps"] == true { "workflows and single steps" } else { "workflows only" });
            } else {
                println!("sharing is off");
            }
            Ok(())
        }
        "app" => {
            match args.get(1).map(|s| s.as_str()) {
                // An API description: a web address or a file.
                Some("add") => {
                    let what = arg(2)?;
                    let name = args.get(3).cloned().unwrap_or_default();
                    let body = if what.starts_with("http://") || what.starts_with("https://") { json!({"url": what, "name": name}) } else { json!({"text": std::fs::read_to_string(&what).map_err(|e| format!("can't read {what}: {e}"))?, "name": name}) };
                    let a = openapi::add(&body)?;
                    println!("added the app {} with {} actions ({} of them lists that can start a workflow)", expr::text(&a["app"]), a["actions"], a["watch"]);
                }
                Some("mcp") => {
                    let a = openapi::add(&json!({"mcp": arg(2)?, "name": args.get(3).cloned().unwrap_or_default()}))?;
                    println!("added the app {} with {} actions", expr::text(&a["app"]), a["actions"]);
                }
                Some("remove") => println!("{}", if apps::remove_own(&arg(2)?) { "removed" } else { "there is no app of your own by that name" }),
                Some("list") | None => {
                    for a in apps::list().as_array().into_iter().flatten() {
                        println!("{:<34} {:>4} actions  {}", expr::text(&a["app"]), a["actions"], if a["own"] == true { "yours" } else { "" });
                    }
                }
                _ => return Err("use: joyflow app list | add ADDRESS-OR-FILE [NAME] | mcp CONNECTION [NAME] | remove NAME".into()),
            }
            Ok(())
        }
        "templates" => {
            match args.get(1) {
                Some(id) => {
                    let w = store::save_workflow(templates::workflow(id)?)?;
                    println!("saved '{}' as {} (switched off)", expr::text(&w["name"]), expr::text(&w["id"]));
                }
                None => {
                    for t in templates::list() {
                        println!("{:<16} {:<9} {}", expr::text(&t["id"]), expr::text(&t["group"]), expr::text(&t["about"]));
                    }
                }
            }
            Ok(())
        }
        "export" => {
            println!("{}", serde_json::to_string_pretty(&find(&arg(1)?)?).unwrap_or_default());
            Ok(())
        }
        s @ ("on" | "off") => {
            let mut w = find(&arg(1)?)?;
            w["active"] = json!(s == "on");
            if s == "on" {
                cases::gate(&w)?;
            }
            let w = store::save_workflow(w)?;
            // A running engine reads the list again within 15 seconds.
            println!("'{}' is {s}", expr::text(&w["name"]));
            Ok(())
        }
        "publish" => {
            let w = cases::publish(&find(&arg(1)?)?)?;
            println!("Published '{}': this is now the copy that runs.", expr::text(&w["name"]));
            Ok(())
        }
        "test" => {
            let w = find(&arg(1)?)?;
            let r = cases::run_all(&w, args.get(2).map(|s| s.as_str()));
            if r["tests"] == 0 {
                return Err(format!("'{}' has no tests yet. Add them in the editor (Tests), or under \"tests\" in its file.", expr::text(&w["name"])));
            }
            for t in r["results"].as_array().into_iter().flatten() {
                println!("{}  {}  ({} ms)", if t["ok"] == true { "passed" } else { "FAILED" }, expr::text(&t["name"]), t["ms"]);
                for why in t["why"].as_array().into_iter().flatten() {
                    println!("        {}", expr::text(why));
                }
            }
            println!("{} of {} passed", r["passed"], r["tests"]);
            if r["failed"] != 0 {
                return Err(format!("{} failed", r["failed"]));
            }
            Ok(())
        }
        "steps" => {
            for k in nodes::kinds() {
                println!("{:<8} {:<18} {:<32} {}", k.group, k.ty, k.label, k.about);
            }
            Ok(())
        }
        "signin" => match arg(1)?.as_str() {
            "list" => {
                for c in creds::list().as_array().into_iter().flatten() {
                    println!("{:<24} {:<8} fields: {}", expr::text(&c["name"]), expr::text(&c["kind"]), c["fields"]);
                }
                Ok(())
            }
            "set" => {
                let data: serde_json::Map<String, Value> = args[4.min(args.len())..].iter().filter_map(|a| a.split_once('=')).map(|(k, v)| (k.to_string(), json!(v))).collect();
                creds::save(&arg(2)?, &arg(3)?, &Value::Object(data))
            }
            "remove" => creds::delete(&arg(2)?).then_some(()).ok_or("there is no such sign-in".into()),
            _ => Err("use: joyflow signin list | set NAME KIND field=value... | remove NAME".into()),
        },
        "mcp" => mcpserver::serve(),
        "build" => {
            let current = match args.iter().position(|a| a == "--change").and_then(|i| args.get(i + 1)) {
                Some(w) => Some(find(w)?),
                None => None,
            };
            let ai = args.iter().position(|a| a == "--ai").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
            let built = build::build(&arg(1)?, current.as_ref(), &ai)?;
            for n in built["notes"].as_array().into_iter().flatten() {
                eprintln!("note: {}", expr::text(n));
            }
            if built["tested"]["tests"].as_u64().unwrap_or(0) > 0 {
                eprintln!("tested: {} of its {} tests pass", built["tested"]["passed"], built["tested"]["tests"]);
            }
            if args.iter().any(|a| a == "--save") {
                let mut w = built["workflow"].clone();
                w["active"] = json!(false);
                let w = store::save_workflow(w)?;
                eprintln!("saved '{}' as {} (switched off)", expr::text(&w["name"]), expr::text(&w["id"]));
            }
            if args.iter().any(|a| a == "--short") {
                println!("{}", serde_json::to_string_pretty(&build::simplify(&built["workflow"])).unwrap_or_default());
            } else {
                println!("{}", serde_json::to_string_pretty(&built["workflow"]).unwrap_or_default());
            }
            eprintln!("built in {} tr{} by {}", built["tries"], if built["tries"] == 1 { "y" } else { "ies" }, built["ai"]["model"]);
            Ok(())
        }
        "eval" => {
            struct S(Value);
            impl expr::Scope for S {
                fn var(&self, n: &str) -> Value {
                    if n == "json" {
                        self.0.clone()
                    } else {
                        Value::Null
                    }
                }
                fn node(&self, _: &str) -> Value {
                    Value::Null
                }
            }
            let item = args.get(2).map(|j| serde_json::from_str(j).map_err(|e| format!("not valid JSON: {e}"))).transpose()?.unwrap_or(json!({}));
            println!("{}", expr::eval(&arg(1)?, &S(item))?);
            Ok(())
        }
        "people" => {
            match args.get(1).map(|s| s.as_str()) {
                Some("add") => {
                    let r = people::add_with(&arg(2)?, args.get(3).map(|s| s.as_str()).unwrap_or("viewer"), args.get(4).map(|s| s.as_str()).unwrap_or(""), true)?;
                    println!("{} is added as {}. Their key, shown this once:\n\n  {}\n\nThey type it into the editor when it asks, or send it as the X-Joy-Key header.", expr::text(&r["name"]), expr::text(&r["role"]), expr::text(&r["key"]));
                }
                Some("remove") => {
                    people::remove(&arg(2)?)?;
                    println!("removed; their key no longer works");
                }
                Some("log") => {
                    for l in people::audit(50).as_array().into_iter().flatten().rev() {
                        println!("{}  {:<16} {:<7} {}  ({})", expr::text(&l["at"]), expr::text(&l["who"]), expr::text(&l["role"]), expr::text(&l["did"]), l["status"]);
                    }
                }
                _ => {
                    let all = people::list();
                    if all.is_empty() {
                        println!("Nobody is added: Joy Flow is yours alone. `joyflow people add NAME owner` adds the first person (roles: owner, editor, runner, viewer).");
                    }
                    for p in all {
                        println!("{:<24} {}", expr::text(&p["name"]), expr::text(&p["role"]));
                    }
                }
            }
            Ok(())
        }
        "backup" => {
            let with_runs = args.iter().any(|a| a == "--with-runs");
            let file = args.iter().skip(1).find(|a| !a.starts_with("--")).cloned().unwrap_or_else(|| format!("joyflow-backup-{}.json", clock::format(clock::now_ms(), "%Y-%m-%d-%H%M")));
            let r = backup::make(&store::home(), std::path::Path::new(&file), with_runs)?;
            println!("Backed up {} files ({} KB) to {}", r["files"], r["bytes"].as_u64().unwrap_or(0) / 1024 + 1, expr::text(&r["file"]));
            if !with_runs {
                println!("Run history was left out; add --with-runs to keep it too.");
            }
            if r["holds_secrets"] == true {
                println!("The file holds your saved connections and keys. Keep it where only you can read it.");
            }
            Ok(())
        }
        "restore" => {
            let r = backup::restore(std::path::Path::new(&arg(1)?), &store::home())?;
            println!("Restored {} files into {} (backup made {})", r["restored"], expr::text(&r["into"]), expr::text(&r["made"]));
            let kept = r["already_there"].as_array().map(|a| a.len()).unwrap_or(0);
            if kept > 0 {
                println!("{kept} files were already there and were left as they are. To restore over them, restore into an empty data folder (JOYFLOW_HOME).");
            }
            for f in r["refused"].as_array().into_iter().flatten() {
                println!("Left out (not a plain path inside the data folder): {}", expr::text(f));
            }
            println!("Restart Joy Flow so it reads the restored files.");
            Ok(())
        }
        "doctor" => {
            let d = backup::doctor(port(&args));
            for c in d["checks"].as_array().into_iter().flatten() {
                let mark = match c["ok"].as_bool() {
                    Some(true) => "ok  ",
                    Some(false) => "FIX ",
                    None => "note",
                };
                println!("{mark}  {:<26}{}", expr::text(&c["check"]), expr::text(&c["note"]));
            }
            println!("\n{}", if d["ok"] == true { "Everything needed is working.".to_string() } else { format!("{} thing(s) to fix, marked FIX above.", d["problems"]) });
            if d["ok"] == true { Ok(()) } else { Err("the health check found something to fix".into()) }
        }
        "status" => {
            let (_, body) = http::call(port(&args), "GET", "/api/status", None)?;
            println!("{body}");
            Ok(())
        }
        "version" | "--version" => {
            println!("joyflow {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            println!("Joy Flow {}: workflows for Joy OS\n", env!("CARGO_PKG_VERSION"));
            println!("  joyflow serve [--port N]            the engine and the editor (http://127.0.0.1:{PORT}/)");
            println!("  joyflow run WORKFLOW [--data JSON] [--steps]   run now; WORKFLOW is a file, a name or an id");
            println!("  joyflow list | runs [WORKFLOW] | show RUN");
            println!("  joyflow import FILE | export WORKFLOW | on WORKFLOW | off WORKFLOW");
            println!("  joyflow import --joycreate [DIR]     every flow JoyCreate's own engine saved");
            println!("  joyflow test NAME [TEST]      run a workflow's saved tests");
            println!("  joyflow publish NAME          make the saved draft the copy that runs");
            println!("  joyflow table [list | show NAME | csv NAME | remove NAME]   tables workflows keep rows in");
            println!("  joyflow secret [set NAME VALUE | copy NAME | remove NAME]   for {{{{ $secret.NAME }}}}");
            println!("  joyflow pack WORKFLOW [FILE] | trust | templates [ID] | plugin | share");
            println!("  joyflow people [add NAME ROLE [EMAIL] | remove NAME | log]   others who may use this Joy Flow, each with a key and a role");
            println!("  joyflow backup [FILE] [--with-runs] | restore FILE | doctor   everything in one file, back again, and a health check");
            println!("  joyflow shelf [add ADDRESS | remove ADDRESS | take ADDRESS PACKAGE | make FOLDER NAME WORKFLOW...]");
            println!("  joyflow receipt RUN [FILE] | check FILE [DATA] | id WORKFLOW | name NAME.joy | whose NAME.joy");
            println!("  joyflow steps                       the kinds of step");
            println!("  joyflow signin list | set NAME KIND field=value... | remove NAME");
            println!("  joyflow build 'what it should do' [--save] [--change WORKFLOW] [--ai CONNECTION]   make a workflow from plain words");
            println!("  joyflow mcp                         Joy Flow as an MCP tool server (for A.T.O.M and other assistants)");
            println!("  joyflow eval 'EXPRESSION' [JSON]    try an expression");
            Ok(())
        }
    }
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("joyflow: {e}");
        exit(1);
    }
}
