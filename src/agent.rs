//! The AI agent step: a model that works on a task in rounds, picking tools as it goes
//! (MCP servers, other workflows, a web page reader, files in one folder), with a memory
//! of earlier tasks if wanted. Tool use is asked for as plain JSON, so any chat model
//! that can write JSON will do; it does not need a special "function calling" mode.
use crate::engine::{self, Ports};
use crate::expr::text;
use crate::nodes::{self, Chat, Ctx};
use crate::store;
use serde_json::{json, Value};
use std::time::Duration;

enum How {
    Mcp(String),
    Docs(Vec<String>),
    Joy(String),
    Flow(Value),
    Fetch,
    Read,
    List,
    Write,
}

struct Tool {
    name: String,
    about: String,
    args: String,
    how: How,
}

fn slug(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect::<String>().trim_matches('_').to_string()
}

/// A path the agent names, kept inside the folder it was given.
fn inside(folder: &str, name: &str) -> Result<std::path::PathBuf, String> {
    let root = nodes::path(folder);
    let p = root.join(name.trim().trim_start_matches('/'));
    if name.split(['/', '\\']).any(|part| part == "..") {
        return Err("that path leaves the folder you may use".into());
    }
    Ok(p)
}

fn lines(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(text).collect::<Vec<String>>(),
        o => text(o).lines().map(String::from).collect::<Vec<String>>(),
    }
    .into_iter()
    .map(|l| l.trim().to_string())
    .filter(|l| !l.is_empty())
    .collect()
}

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let cred = c.ai_credential()?;
    let folder = c.text("folder", 0)?;
    let mut tools: Vec<Tool> = Vec::new();
    for server in lines(&c.raw("servers")) {
        let auth = crate::creds::auth(&server)?;
        for s in &auth.secrets {
            if !c.exec.secrets.contains(s) {
                c.exec.secrets.push(s.clone());
            }
        }
        let target = nodes::mcp_target("mcp.call", &Value::Null, Some(&auth), &|_| Ok(String::new()), &|_| Ok(Value::Null))?;
        let list = nodes::mcp(&target, "", &Value::Null, Duration::from_secs(30)).map_err(|e| format!("tool server '{server}': {e}"))?;
        for t in list["tools"].as_array().into_iter().flatten() {
            let mut name = text(&t["name"]);
            if tools.iter().any(|x| x.name == name) {
                name = format!("{}_{name}", slug(&server));
            }
            let args = t["settings"].as_object().map(|o| o.iter().map(|(k, v)| format!("{k} ({})", text(&v["type"]))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            tools.push(Tool { name, about: text(&t["about"]).chars().take(200).collect(), args, how: How::Mcp(format!("{server}\n{}", text(&t["name"]))) });
        }
    }
    for w in lines(&c.raw("workflows")) {
        let wf = store::workflow(&w).or_else(|| store::workflows().into_iter().find(|x| x["name"] == w.as_str())).ok_or_else(|| format!("there is no workflow '{w}' for the agent to use"))?;
        let wf = store::live_copy(wf);
        tools.push(Tool { name: format!("run_{}", slug(&w)), about: format!("Runs the workflow '{w}' and gives back its result."), args: "data (object: the input for the workflow)".into(), how: How::Flow(wf) });
    }
    let docs = crate::docs::folders_of(&c.raw("docs"));
    if !docs.is_empty() {
        for f in &docs {
            crate::perms::file(c.exec, &crate::docs::place(f).to_string_lossy(), false)?;
        }
        tools.push(Tool { name: "search_documents".into(), about: "Searches the person's documents and gives back the passages that best match, with the file each came from.".into(), args: "query (string)".into(), how: How::Docs(docs) });
    }
    for t in lines(&c.raw("joycreate")) {
        crate::perms::joycreate(&c.exec.wf)?;
        tools.push(Tool { name: format!("joycreate_{}", slug(&t)), about: format!("JoyCreate's own tool '{t}'."), args: "whatever that tool takes, as an object".into(), how: How::Joy(t) });
    }
    if c.flag("web", 0)? {
        tools.push(Tool { name: "read_web_page".into(), about: "Gets a web page and gives back its text.".into(), args: "url (string)".into(), how: How::Fetch });
    }
    if !folder.trim().is_empty() {
        tools.push(Tool { name: "list_files".into(), about: "Lists the files in the work folder.".into(), args: "".into(), how: How::List });
        tools.push(Tool { name: "read_file".into(), about: "Reads a text file from the work folder.".into(), args: "name (string)".into(), how: How::Read });
        tools.push(Tool { name: "write_file".into(), about: "Writes a text file into the work folder.".into(), args: "name (string), content (string)".into(), how: How::Write });
    }
    let rounds = (c.num("max_rounds", 0)? as usize).clamp(1, 40);
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        let task = c.text("task", i)?;
        let key = c.text("memory", i)?;
        let mut system = String::from("You complete a task step by step. Use a tool when it helps; never make up what a tool would say.\n");
        if tools.is_empty() {
            system += "You have no tools: answer from what you know.\n";
        } else {
            system += "Your tools:\n";
            for t in &tools {
                system += &format!("- {}: {} Arguments: {}\n", t.name, t.about, if t.args.is_empty() { "none" } else { &t.args });
            }
        }
        system += "Answer with ONE JSON object and nothing else. To use a tool: {\"tool\": \"its name\", \"args\": {...}}. When the task is done: {\"answer\": \"your final answer\"}. One tool at a time.\n";
        system += &c.text("system", i)?;
        let mem_file = store::home().join("memory.json");
        let mut memory = store::read_json(&mem_file).filter(|v| v.is_object()).unwrap_or_else(|| json!({}));
        if !key.trim().is_empty() {
            for turn in memory["agent"][key.trim()].as_array().into_iter().flatten() {
                system += &format!("\nEarlier you were asked: {}\nYou answered: {}", text(&turn["task"]), text(&turn["answer"]));
            }
        }
        let mut history: Vec<Value> = Vec::new();
        let mut prompt = task.clone();
        let mut used = Vec::new();
        let mut answer = None;
        let url = nodes::chat_url(&c.text("url", i)?, &cred);
        for _ in 0..rounds {
            if c.exec.stopped() {
                return Err("Stopped.".into());
            }
            let q = Chat { url: url.clone(), model: c.text("model", i)?, system: system.clone(), prompt: prompt.clone(), json: true, max_tokens: c.num("max_tokens", i)? as u64, temperature: c.num("temperature", i)?, timeout: c.num("timeout", i)?, history: history.clone() };
            let (said, _) = nodes::chat_in(&c.exec.ai, &q, &cred)?;
            let v = match nodes::json_in(&said) {
                Ok(v) if v.is_object() => v,
                // Plain words instead of JSON: that is the answer.
                _ => json!({ "answer": said }),
            };
            if !v["answer"].is_null() || v["tool"].is_null() {
                answer = Some(if v["answer"].is_null() { said.clone() } else { text(&v["answer"]) });
                break;
            }
            let name = text(&v["tool"]);
            let args = if v["args"].is_object() { v["args"].clone() } else { json!({}) };
            let result: Result<String, String> = match tools.iter().find(|t| t.name == name) {
                None => Err(format!("there is no tool '{name}'. The tools are: {}", tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "))),
                Some(t) => match &t.how {
                    How::Mcp(which) => {
                        let (server, tool) = which.split_once('\n').unwrap_or((which, ""));
                        crate::creds::auth(server)
                            .and_then(|a| nodes::mcp_target("mcp.call", &Value::Null, Some(&a), &|_| Ok(String::new()), &|_| Ok(Value::Null)))
                            .and_then(|target| nodes::mcp(&target, tool, &args, Duration::from_secs(120)))
                            .map(|r| if r["text"].is_string() { text(&r["text"]) } else { r.to_string() })
                    }
                    How::Flow(wf) => {
                        if c.exec.depth >= 8 {
                            Err("workflows are calling each other too deep".into())
                        } else {
                            let data = match &args["data"] {
                                Value::Array(a) => a.clone(),
                                Value::Null => vec![args.clone()],
                                o => vec![o.clone()],
                            };
                            let trigger = wf["nodes"].as_array().into_iter().flatten().find(|x| x["type"] == "trigger.flow").and_then(|x| x["id"].as_str()).map(String::from);
                            engine::run(engine::Start { workflow: wf.clone(), trigger, mode: "flow".into(), data, depth: c.exec.depth + 1, ..Default::default() }, c.exec.run_id.clone(), c.exec.stop.clone()).1.map(|items| Value::Array(items).to_string())
                        }
                    }
                    How::Docs(folders) => crate::docs::search(folders, &text(&args["query"]), 5, None).map(|found| found.iter().map(|f| format!("[{}]\n{}", text(&f["name"]), text(&f["text"]))).collect::<Vec<_>>().join("\n\n")).map(|t| if t.is_empty() { "Nothing matched.".to_string() } else { t }),
                    How::Joy(tool) => nodes::joycreate_tool(tool, &args, &format!("Joy Flow agent: {}", text(&c.exec.wf["name"])), Duration::from_secs(300)).map(|v| if v.is_string() { text(&v) } else { v.to_string() }),
                    How::Fetch => crate::apps::fetch_text(&text(&args["url"]), c.exec),
                    How::List => inside(&folder, "").and_then(|p| std::fs::read_dir(&p).map_err(|e| format!("can't list {}: {e}", p.display()))).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect::<Vec<_>>().join("\n")),
                    How::Read => inside(&folder, &text(&args["name"])).and_then(|p| std::fs::read_to_string(&p).map_err(|e| format!("can't read {}: {e}", p.display()))),
                    How::Write => inside(&folder, &text(&args["name"])).and_then(|p| store::write_whole(&p, text(&args["content"]).as_bytes()).map(|_| "written".to_string())),
                },
            };
            let shown: String = match &result {
                Ok(r) => r.chars().take(6000).collect(),
                Err(e) => format!("FAILED: {e}"),
            };
            used.push(json!({"tool": name, "args": args, "ok": result.is_ok(), "result": shown.chars().take(400).collect::<String>()}));
            history.push(json!({"role": "user", "content": prompt}));
            history.push(json!({"role": "assistant", "content": said}));
            prompt = format!("Result of {name}:\n{shown}\n\nGo on: use another tool, or give the final answer as {{\"answer\": \"...\"}}.");
        }
        let finished = answer.is_some();
        let answer = answer.unwrap_or_default();
        if finished && !key.trim().is_empty() {
            if !memory["agent"].is_object() {
                memory["agent"] = json!({});
            }
            let mut turns = memory["agent"][key.trim()].as_array().cloned().unwrap_or_default();
            turns.push(json!({"task": task.chars().take(600).collect::<String>(), "answer": answer.chars().take(1200).collect::<String>()}));
            let skip = turns.len().saturating_sub(10);
            memory["agent"][key.trim()] = Value::Array(turns.into_iter().skip(skip).collect());
            store::write_json(&mem_file, &memory)?;
        }
        if !finished && c.flag("must_finish", i)? {
            return Err(format!("the agent did not finish in {rounds} rounds"));
        }
        let mut item = match &c.items()[i] {
            Value::Object(_) => c.items()[i].clone(),
            o => json!({ "value": o }),
        };
        let into = c.text("into", i)?;
        crate::expr::set_path(&mut item, if into.trim().is_empty() { "answer" } else { into.trim() }, json!(answer));
        item["agent"] = json!({"finished": finished, "rounds": used.len() + 1, "tools_used": used});
        out.push(item);
    }
    Ok(vec![("main".to_string(), out)])
}
