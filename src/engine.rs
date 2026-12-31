//! Runs a workflow.
//!
//! A workflow is steps (nodes) joined by connections (edges). Data moves as *items*: a list
//! of JSON objects. A step takes the items that arrive on its input, and puts items on its
//! outputs ("main", or "true"/"false", "loop"/"done", "error"...). A connection carries one
//! output's items to the next step. An output with no items starts nothing after it.
//!
//! Steps with two inputs (Merge) wait until each connected input has items, or until
//! nothing else is left to run. A connection may lead back to an earlier step, which is how
//! Loop works. Every run is on its own thread, and several runs go at once.
use crate::expr::{self, Scope};
use crate::nodes;
use crate::store;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub type Items = Vec<Value>;
pub type Ports = Vec<(String, Items)>;

pub struct Start {
    pub workflow: Value,
    /// The trigger step to start from; None = the workflow's first trigger.
    pub trigger: Option<String>,
    /// manual, schedule, webhook, files, start, error, flow, cli
    pub mode: String,
    pub data: Items,
    /// Where a webhook's answer goes.
    pub respond: Option<Sender<Value>>,
    /// How deep in workflows calling workflows.
    pub depth: u32,
    /// Set to carry on a run that was set aside, to run again from a step, or to run one step.
    pub resume: Option<Resume>,
}

impl Default for Start {
    fn default() -> Start {
        Start { workflow: Value::Null, trigger: None, mode: "manual".into(), data: vec![], respond: None, depth: 0, resume: None }
    }
}

type Waiting = Vec<(String, HashMap<String, Items>)>;

/// Where a run picks up: what earlier steps gave, and what is next.
#[derive(Default)]
pub struct Resume {
    pub outputs: HashMap<String, Ports>,
    pub loops: HashMap<String, Value>,
    pub steps: Vec<Value>,
    pub queue: Waiting,
    pub waiting: Waiting,
    /// A step that has just finished (a wait that is over, an approval that was given).
    pub done: Option<(String, Ports)>,
    /// Run the first step in the queue and stop there.
    pub only: bool,
    pub started: Option<i64>,
    pub trigger_items: Option<Items>,
    /// Times the run was carried on after Joy Flow stopped in the middle of it.
    pub carried_on: u64,
    /// What "Answer / Return" had set before the stop.
    pub result: Option<Items>,
}

/// True while `joyflow serve` runs: long waits are then set aside on disk, not slept through.
pub static SERVING: AtomicBool = AtomicBool::new(false);

pub struct Exec {
    pub wf: Value,
    pub run_id: String,
    pub mode: String,
    pub depth: u32,
    pub outputs: HashMap<String, Ports>,
    pub loops: HashMap<String, Value>,
    pub steps: Vec<Value>,
    pub stop: Arc<AtomicBool>,
    pub secrets: Vec<String>,
    /// Secrets read with `$secret.NAME` during the run; blanked from the history like the others.
    pub revealed: Mutex<Vec<String>>,
    /// What the run's AI steps have used so far.
    pub ai: Arc<crate::usage::Meter>,
    pub respond: Option<Sender<Value>>,
    pub result: Option<Items>,
    pub trigger_items: Items,
    pub vars: Value,
    /// A step sets this to set the run aside (a long wait, an approval).
    pub park: Option<Value>,
    /// Lines a step wants shown with its record (a code step's console.log).
    pub log: Vec<String>,
    pub only: bool,
    /// How many times this run was carried on after Joy Flow stopped in the middle of it.
    carried_on: u64,
    started: i64,
    began: Instant,
    deadline: Option<Instant>,
}

/// What `{{ }}` can see while a step works on one item.
pub struct ItemScope<'a> {
    pub exec: &'a Exec,
    pub items: &'a [Value],
    pub index: usize,
}

fn node_view(ports: Option<&Ports>) -> Value {
    let items: Items = ports.map(|p| p.iter().flat_map(|(_, i)| i.iter().cloned()).collect()).unwrap_or_default();
    json!({"json": items.first().cloned().unwrap_or(Value::Null), "first": items.first().cloned().unwrap_or(Value::Null), "last": items.last().cloned().unwrap_or(Value::Null), "count": items.len(), "items": items.clone(), "all": items})
}

impl Scope for ItemScope<'_> {
    fn var(&self, name: &str) -> Value {
        let e = self.exec;
        match name {
            "json" | "item" => self.items.get(self.index).cloned().unwrap_or_else(|| json!({})),
            "index" => json!(self.index),
            "items" => Value::Array(self.items.to_vec()),
            "input" => json!({"first": self.items.first(), "last": self.items.last(), "all": self.items, "count": self.items.len()}),
            "node" => {
                let mut m = Map::new();
                for n in e.wf["nodes"].as_array().into_iter().flatten() {
                    m.insert(n["name"].as_str().unwrap_or("").to_string(), node_view(e.outputs.get(n["id"].as_str().unwrap_or(""))));
                }
                Value::Object(m)
            }
            "trigger" => e.trigger_items.first().cloned().unwrap_or(Value::Null),
            "vars" => e.vars.clone(),
            "env" => Value::Object(std::env::vars().map(|(k, v)| (k, json!(v))).collect()),
            "now" => json!(crate::clock::iso(crate::clock::now_ms())),
            "nowMs" => json!(crate::clock::now_ms()),
            "nowLocal" => json!(crate::clock::iso_local(crate::clock::now_ms())),
            "timestamp" => json!(crate::clock::now_ms() / 1000),
            "today" => json!(crate::clock::format(crate::clock::now_ms(), "%Y-%m-%d")),
            "run" => json!({"id": e.run_id, "mode": e.mode, "resume_url": crate::outside::resume_url(&e.run_id)}),
            "workflow" => json!({"id": e.wf["id"], "name": e.wf["name"]}),
            _ => Value::Null,
        }
    }
    fn secret(&self, name: &str) -> Result<String, String> {
        crate::perms::joycreate(&self.exec.wf)?;
        let v = crate::nodes::secret(name, &crate::expr::text(&self.exec.wf["name"]))?;
        let mut seen = self.exec.revealed.lock().unwrap_or_else(|e| e.into_inner());
        if !seen.contains(&v) {
            seen.push(v.clone());
        }
        Ok(v)
    }
    fn node(&self, name: &str) -> Value {
        let id = self.exec.wf["nodes"].as_array().into_iter().flatten().find(|n| n["name"] == name || n["id"] == name).and_then(|n| n["id"].as_str());
        node_view(id.and_then(|i| self.exec.outputs.get(i)))
    }
}

/// At most this much of a step's data is kept in the run's history.
const KEEP_ITEMS: usize = 25;
const KEEP_BYTES: usize = 48 * 1024;

fn sample(ports: &Ports) -> (Value, bool) {
    let mut cut = false;
    let mut m = Map::new();
    let mut budget = KEEP_BYTES;
    for (port, items) in ports {
        let mut kept = Vec::new();
        for it in items.iter().take(KEEP_ITEMS) {
            let size = it.to_string().len();
            if size > budget {
                cut = true;
                break;
            }
            budget -= size;
            kept.push(it.clone());
        }
        cut |= kept.len() < items.len();
        m.insert(port.clone(), Value::Array(kept));
    }
    (Value::Object(m), cut)
}

impl Exec {
    pub fn node(&self, id: &str) -> Option<&Value> {
        self.wf["nodes"].as_array()?.iter().find(|n| n["id"] == id)
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Why the run can't go on, if it can't.
    fn halted(&self) -> Option<String> {
        if self.stopped() {
            return Some("Stopped.".into());
        }
        if self.deadline.map(|d| Instant::now() > d).unwrap_or(false) {
            return Some("The workflow ran longer than its time limit.".into());
        }
        None
    }

    /// Blanks saved secrets out of anything that goes to the history.
    fn clean(&self, v: Value) -> Value {
        let revealed = self.revealed.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if self.secrets.is_empty() && revealed.is_empty() {
            return v;
        }
        let mut s = v.to_string();
        let mut hit = false;
        for sec in self.secrets.iter().chain(revealed.iter()).filter(|s| !s.is_empty()) {
            let quoted = serde_json::to_string(sec).unwrap_or_default();
            let inner = &quoted[1..quoted.len() - 1];
            if s.contains(inner) {
                s = s.replace(inner, "*****");
                hit = true;
            }
        }
        if hit {
            serde_json::from_str(&s).unwrap_or(Value::Null)
        } else {
            v
        }
    }

    /// Runs one step with its retries and its "if it fails" setting, and files it in the
    /// history.
    fn step(&mut self, id: &str, inputs: &HashMap<String, Items>) -> Result<Ports, String> {
        let node = self.node(id).cloned().ok_or_else(|| format!("step {id} is gone"))?;
        let name = node["name"].as_str().unwrap_or("?").to_string();
        let at = self.began.elapsed().as_millis() as u64;
        let t0 = Instant::now();
        let items_in: usize = inputs.values().map(|i| i.len()).sum();
        let mut tries = 0u64;
        let pinned = node["pinned"].as_array().filter(|p| !p.is_empty() && matches!(self.mode.as_str(), "manual" | "test")).cloned();
        self.log.clear();
        let ai_before = self.ai.now();
        let outcome: Result<Ports, String> = if node["disabled"] == true {
            Ok(vec![("main".to_string(), inputs.get("main").cloned().unwrap_or_default())])
        } else if let Some(p) = &pinned {
            // Test data pinned to the step stands in for running it (runs by hand only).
            let out = nodes::kind(node["type"].as_str().unwrap_or("")).and_then(|k| k.outputs.first().copied()).unwrap_or("main");
            Ok(vec![(out.to_string(), p.clone())])
        } else {
            let retries = node["retry"]["times"].as_u64().unwrap_or(0).min(10);
            let wait = node["retry"]["wait_ms"].as_u64().unwrap_or(1000).min(600_000);
            loop {
                tries += 1;
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nodes::run(&mut nodes::Ctx { exec: self, node: &node, inputs })));
                let r = r.unwrap_or_else(|_| Err("this step crashed (a bug in Joy Flow)".into()));
                match r {
                    Err(_) if tries <= retries && self.halted().is_none() => {
                        let until = Instant::now() + Duration::from_millis(wait);
                        while Instant::now() < until && !self.stopped() {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    }
                    r => break r,
                }
            }
        };
        let mut record = json!({"node": id, "name": name, "type": node["type"], "at": at, "items_in": items_in, "tries": tries});
        let result = match outcome {
            Ok(p) => Ok(p),
            Err(e) => {
                record["error"] = json!(e);
                let first = inputs.get("main").and_then(|i| i.first()).cloned().unwrap_or(Value::Null);
                match node["on_error"].as_str().unwrap_or("stop") {
                    "continue" => Ok(vec![("main".to_string(), vec![json!({"error": e, "input": first})])]),
                    "branch" => Ok(vec![("error".to_string(), vec![json!({"error": e, "input": first})])]),
                    _ => Err(format!("{name}: {e}")),
                }
            }
        };
        if node["disabled"] == true {
            record["skipped"] = json!(true);
        } else if pinned.is_some() {
            record["pinned"] = json!(true);
        }
        if !self.log.is_empty() {
            record["log"] = json!(std::mem::take(&mut self.log));
        }
        if self.park.is_some() {
            record["waiting"] = json!(true);
        }
        if let Ok(p) = &result {
            let (data, cut) = sample(p);
            record["out"] = Value::Object(p.iter().map(|(k, v)| (k.clone(), json!(v.len()))).collect());
            record["data"] = data;
            if cut {
                record["cut"] = json!(true);
            }
        }
        record["ms"] = json!(t0.elapsed().as_millis() as u64);
        let used = self.ai.now().since(&ai_before);
        if !used.is_empty() {
            record["ai"] = used.value();
        }
        let record = self.clean(record);
        self.steps.push(record);
        result
    }

    /// Runs until nothing is left. Returns the workflow's result items.
    fn go(&mut self, start: Waiting, mut waiting: Waiting, mut done: Option<(String, Ports)>) -> Result<Items, String> {
        let edges: Vec<(String, String, String, String)> = self.wf["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| (e["from"].as_str().unwrap_or("").to_string(), e["out"].as_str().unwrap_or("main").to_string(), e["to"].as_str().unwrap_or("").to_string(), e["in"].as_str().unwrap_or("main").to_string()))
            .collect();
        let many_inputs = |exec: &Exec, id: &str| exec.node(id).and_then(|n| nodes::kind(n["type"].as_str().unwrap_or(""))).map(|k| k.inputs.len() > 1).unwrap_or(false);
        let max_steps = self.wf["settings"]["max_steps"].as_u64().unwrap_or(5000);
        let mut queue: VecDeque<(String, HashMap<String, Items>)> = start.into();
        let mut last: Option<String> = None;
        let mut count = 0u64;
        let mut saved = Instant::now();
        // When the run's place was last written down (see `note_place`).
        let mut noted: Option<Instant> = None;
        loop {
            let (id, outs) = match done.take() {
                // A step set aside that gave up (an approval nobody answered, set to fail).
                Some((id, ports)) if ports.first().map(|(p, _)| p == nodes::FAILED).unwrap_or(false) => {
                    let why = ports[0].1.first().map(|v| crate::expr::text(&v["error"])).unwrap_or_default();
                    let name = self.node(&id).map(|n| crate::expr::text(&n["name"])).unwrap_or_default();
                    return Err(format!("{name}: {why}"));
                }
                Some(d) => d,
                None => {
                    let (id, inputs) = match queue.pop_front() {
                        Some(x) => x,
                        None if waiting.is_empty() => break,
                        None => waiting.remove(0),
                    };
                    if let Some(why) = self.halted() {
                        return Err(why);
                    }
                    count += 1;
                    if count > max_steps {
                        return Err(format!("Stopped after {max_steps} steps: the workflow seems to go round in circles. (Raise the limit in the workflow's settings if this is wanted.)"));
                    }
                    if self.keeps_place() && (noted.map_or(true, |t| t.elapsed() > Duration::from_millis(250)) || !self.harmless(&id)) {
                        noted = Some(Instant::now());
                        self.note_place(&id, &inputs, &queue, &waiting);
                    }
                    let outs = self.step(&id, &inputs)?;
                    if let Some(park) = self.park.take() {
                        // Set aside: everything needed to carry on is written down, and the
                        // run's thread is given back.
                        let ports = |p: &Ports| Value::Array(p.iter().map(|(k, v)| json!([k, v])).collect());
                        let list = |w: &Waiting| Value::Array(w.iter().map(|(k, v)| json!([k, v])).collect());
                        let q: Waiting = queue.iter().cloned().collect();
                        let file = json!({
                            "run": self.run_id, "workflow": self.wf, "mode": self.mode, "node": id, "inputs": inputs, "park": park,
                            "outputs": self.outputs.iter().map(|(k, v)| (k.clone(), ports(v))).collect::<Map<String, Value>>(),
                            "loops": self.loops, "steps": self.steps, "queue": list(&q), "waiting": list(&waiting),
                            "trigger_items": self.trigger_items, "started": self.started, "parked": crate::clock::now_ms(),
                        });
                        store::write_json(&store::home().join("parked").join(format!("{}.json", self.run_id)), &file)?;
                        return Err(PARKED.into());
                    }
                    (id, outs)
                }
            };
            if self.only {
                self.outputs.insert(id.clone(), outs);
                last = Some(id);
                break;
            }
            for (port, items) in &outs {
                if items.is_empty() {
                    continue;
                }
                for (_, _, to, inp) in edges.iter().filter(|(f, o, _, _)| *f == id && o == port) {
                    if many_inputs(self, to) {
                        let at = match waiting.iter().position(|(w, _)| w == to) {
                            Some(i) => i,
                            None => {
                                waiting.push((to.clone(), HashMap::new()));
                                waiting.len() - 1
                            }
                        };
                        waiting[at].1.entry(inp.clone()).or_default().extend(items.iter().cloned());
                    } else {
                        queue.push_back((to.clone(), HashMap::from([("main".to_string(), items.clone())])));
                    }
                }
            }
            self.outputs.insert(id.clone(), outs);
            last = Some(id);
            // A waiting step whose connected inputs all have items can go.
            let mut i = 0;
            while i < waiting.len() {
                let (to, have) = &waiting[i];
                let ready = edges.iter().filter(|(_, _, t, _)| t == to).all(|(_, _, _, inp)| have.contains_key(inp));
                if ready {
                    queue.push_back(waiting.remove(i));
                } else {
                    i += 1;
                }
            }
            if saved.elapsed() > Duration::from_secs(2) && self.depth == 0 {
                saved = Instant::now();
                store::save_run(&self.record("running", None, None)).ok();
            }
        }
        if let Some(r) = self.result.take() {
            return Ok(r);
        }
        Ok(last.and_then(|l| self.outputs.get(&l)).map(|p| p.iter().flat_map(|(_, i)| i.iter().cloned()).collect()).unwrap_or_default())
    }

    /// True for a run whose place is written down as it goes, so that it can carry on if
    /// Joy Flow stops in the middle of it: a whole run under `joyflow serve`, unless the
    /// workflow's settings say to leave such a run stopped (`after_stop: "leave"`).
    fn keeps_place(&self) -> bool {
        self.depth == 0 && !self.only && SERVING.load(Ordering::Relaxed) && self.wf["settings"]["after_stop"] != "leave"
    }

    /// A step that changes nothing outside the run: doing it twice does no harm, so the
    /// run's place need not be written down just for it.
    fn harmless(&self, id: &str) -> bool {
        harmless_type(&self.node(id).map(|n| crate::expr::text(&n["type"])).unwrap_or_default())
    }

    /// Writes down where the run is: what the steps so far gave and what is next, `id`
    /// first. If Joy Flow stops before the run ends, it carries on from here at the next
    /// start (`carry_on_stopped`), so the step that was going is done again.
    fn note_place(&self, id: &str, inputs: &HashMap<String, Items>, queue: &VecDeque<(String, HashMap<String, Items>)>, waiting: &Waiting) {
        let ports = |p: &Ports| Value::Array(p.iter().map(|(k, v)| json!([k, v])).collect());
        let list = |w: &Waiting| Value::Array(w.iter().map(|(k, v)| json!([k, v])).collect());
        let mut q: Waiting = vec![(id.to_string(), inputs.clone())];
        q.extend(queue.iter().cloned());
        let file = json!({
            "run": self.run_id, "workflow": self.wf, "mode": self.mode, "node": id,
            "outputs": self.outputs.iter().map(|(k, v)| (k.clone(), ports(v))).collect::<Map<String, Value>>(),
            "loops": self.loops, "steps": self.steps, "queue": list(&q), "waiting": list(waiting),
            "trigger_items": self.trigger_items, "started": self.started, "carried_on": self.carried_on, "result": self.result,
        });
        store::write_json(&place_file(&self.run_id), &file).ok();
    }

    fn record(&self, status: &str, error: Option<&str>, result: Option<&Items>) -> Value {
        let mut r = json!({
            "id": self.run_id, "workflow_id": self.wf["id"], "workflow_name": self.wf["name"], "mode": self.mode, "status": status,
            "started": crate::clock::iso(self.started),
            "ms": (crate::clock::now_ms() - self.started).max(0) as u64, "steps": self.steps,
            "trigger_data": sample(&vec![("main".to_string(), self.trigger_items.clone())]).0["main"],
        });
        if self.only {
            r["partial"] = json!(true);
        }
        if self.carried_on > 0 {
            r["carried_on"] = json!(self.carried_on);
        }
        let used = self.ai.now();
        if !used.is_empty() {
            r["ai"] = used.value();
        }
        if status != "running" && status != "waiting" {
            r["finished"] = json!(crate::clock::iso(crate::clock::now_ms()));
        }
        if let Some(e) = error {
            r["error"] = json!(e);
        }
        if let Some(items) = result {
            r["result"] = sample(&vec![("main".to_string(), items.clone())]).0["main"].clone();
            r["result_count"] = json!(items.len());
        }
        self.clean(r)
    }
}

/// The trigger step a run starts from.
pub fn pick_trigger(wf: &Value, wanted: Option<&str>) -> Result<String, String> {
    let nodes = wf["nodes"].as_array().filter(|n| !n.is_empty()).ok_or("This workflow has no steps yet.")?;
    if let Some(w) = wanted {
        return nodes.iter().find(|n| n["id"] == w || n["name"] == w).and_then(|n| n["id"].as_str()).map(String::from).ok_or_else(|| format!("there is no step '{w}'"));
    }
    let is_trigger = |n: &&Value| nodes::kind(n["type"].as_str().unwrap_or("")).map(|k| k.trigger).unwrap_or(false) && n["disabled"] != true;
    let targets: Vec<&str> = wf["edges"].as_array().into_iter().flatten().filter_map(|e| e["to"].as_str()).collect();
    nodes.iter().find(|n| is_trigger(n) && n["type"] == "trigger.manual").or_else(|| nodes.iter().find(is_trigger)).or_else(|| nodes.iter().find(|n| n["type"] != "note" && !targets.contains(&n["id"].as_str().unwrap_or("")))).or(nodes.first()).and_then(|n| n["id"].as_str()).map(String::from).ok_or_else(|| "no step to start from".into())
}

const PARKED: &str = "\u{1}set aside";

/// A kind of step that changes nothing outside the run and reaches nothing outside it.
pub fn harmless_type(t: &str) -> bool {
    t.starts_with("data.") && !matches!(t, "data.memory" | "data.dedupe" | "data.table") || matches!(t, "logic.if" | "logic.switch" | "logic.merge" | "logic.noop" | "logic.loop" | "note") || t.starts_with("trigger.")
}

/// Runs a workflow here and now, on this thread. Returns (the run's record, its result).
pub fn run(mut start: Start, run_id: String, stop: Arc<AtomicBool>) -> (Value, Result<Items, String>) {
    let timeout = start.workflow["settings"]["timeout_s"].as_u64().filter(|t| *t > 0);
    let ai_cap = start.workflow["settings"]["ai_tokens_per_run"].as_u64().unwrap_or(0);
    let mut resume = start.resume.take();
    let given = resume.as_mut().and_then(|r| r.trigger_items.take());
    let mut exec = Exec {
        wf: start.workflow,
        run_id,
        mode: start.mode,
        depth: start.depth,
        outputs: resume.as_mut().map(|r| std::mem::take(&mut r.outputs)).unwrap_or_default(),
        loops: resume.as_mut().map(|r| std::mem::take(&mut r.loops)).unwrap_or_default(),
        steps: resume.as_mut().map(|r| std::mem::take(&mut r.steps)).unwrap_or_default(),
        stop,
        secrets: Vec::new(),
        revealed: Mutex::new(Vec::new()),
        ai: Arc::new(crate::usage::Meter::new(ai_cap)),
        respond: start.respond,
        result: resume.as_mut().and_then(|r| r.result.take()),
        trigger_items: given.unwrap_or(if start.data.is_empty() { vec![json!({})] } else { start.data }),
        vars: store::variables(),
        park: None,
        log: Vec::new(),
        only: resume.as_ref().map(|r| r.only).unwrap_or(false),
        carried_on: resume.as_ref().map(|r| r.carried_on).unwrap_or(0),
        started: resume.as_ref().and_then(|r| r.started).unwrap_or_else(crate::clock::now_ms),
        began: Instant::now(),
        deadline: timeout.map(|t| Instant::now() + Duration::from_secs(t)),
    };
    if exec.depth == 0 {
        store::save_run(&exec.record("running", None, None)).ok();
    }
    let result = match resume {
        Some(r) => exec.go(r.queue, r.waiting, r.done),
        None => pick_trigger(&exec.wf, start.trigger.as_deref()).and_then(|t| {
            let data = exec.trigger_items.clone();
            exec.go(vec![(t, HashMap::from([("main".to_string(), data)]))], Vec::new(), None)
        }),
    };
    // The run is over (or set aside, which has its own file): its place is no longer needed.
    if exec.depth == 0 && !exec.only {
        let _ = std::fs::remove_file(place_file(&exec.run_id));
    }
    let parked = matches!(&result, Err(e) if e == PARKED);
    let result = if parked { Err("Waiting (a long wait or an approval). It carries on by itself.".to_string()) } else { result };
    let record = match &result {
        Ok(items) => exec.record("success", None, Some(items)),
        Err(_) if parked => exec.record("waiting", None, None),
        Err(e) if exec.stopped() => exec.record("stopped", Some(e), None),
        Err(e) => exec.record("error", Some(e), None),
    };
    // A signed receipt, for a workflow that keeps them, once the run has ended one way or another.
    let mut record = record;
    if exec.depth == 0 && !parked && exec.wf["settings"]["receipts"] == true {
        match crate::receipt::make(&record, &exec.wf, &exec.trigger_items, result.as_ref().ok().map(|i| i.as_slice())) {
            Ok(r) => record["receipt"] = r,
            Err(e) => eprintln!("joyflow: no receipt for run {}: {e}", exec.run_id),
        }
    }
    // A webhook that is still waiting gets the result (or the failure).
    if let Some(tx) = exec.respond.take() {
        let _ = tx.send(match &result {
            Ok(items) => json!({"status": 200, "body": if items.len() == 1 { items[0].clone() } else { Value::Array(items.clone()) }}),
            Err(_) if parked => json!({"status": 202, "body": {"status": "waiting", "run": exec.run_id}}),
            Err(e) => json!({"status": 500, "body": {"error": e, "run": exec.run_id}}),
        });
    }
    if exec.depth == 0 {
        store::save_run(&record).ok();
        let wid = exec.wf["id"].as_str().unwrap_or("").to_string();
        store::trim_runs(&wid, exec.wf["settings"]["keep_runs"].as_u64().unwrap_or(200).max(1) as usize);
        if record["status"] == "error" && exec.mode != "error" && exec.mode != "test" && !exec.only {
            on_failure(&record);
        }
        if !parked && exec.mode != "test" && !exec.only {
            crate::outside::tell_run(&record);
        }
    }
    (record, result)
}

// ---- runs set aside, run again, one step alone ----

fn ports_from(v: &Value) -> Ports {
    v.as_array().into_iter().flatten().map(|p| (crate::expr::text(&p[0]), p[1].as_array().cloned().unwrap_or_default())).collect()
}

fn waiting_from(v: &Value) -> Waiting {
    v.as_array().into_iter().flatten().map(|p| (crate::expr::text(&p[0]), p[1].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_array().cloned().unwrap_or_default())).collect()).unwrap_or_default())).collect()
}

/// The runs set aside on disk: (file, contents).
pub fn parked() -> Vec<(std::path::PathBuf, Value)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(store::home().join("parked")).into_iter().flatten().flatten() {
        if let Some(v) = store::read_json(&e.path()) {
            out.push((e.path(), v));
        }
    }
    out
}

/// Carries on a run that was set aside; `ports` is what its waiting step gives.
pub fn carry_on(file: &std::path::Path, p: &Value, ports: Ports) -> String {
    let _ = std::fs::remove_file(file);
    let run_id = crate::expr::text(&p["run"]);
    let mut steps = p["steps"].as_array().cloned().unwrap_or_default();
    if let Some(last) = steps.last_mut() {
        // The waiting step's record now shows what it gave.
        last.as_object_mut().map(|o| o.remove("waiting"));
        last["out"] = Value::Object(ports.iter().map(|(k, v)| (k.clone(), json!(v.len()))).collect());
        last["data"] = sample(&ports).0;
    }
    let resume = Resume {
        outputs: p["outputs"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), ports_from(v))).collect()).unwrap_or_default(),
        loops: p["loops"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default(),
        steps,
        queue: waiting_from(&p["queue"]),
        waiting: waiting_from(&p["waiting"]),
        done: Some((crate::expr::text(&p["node"]), ports)),
        only: false,
        started: p["started"].as_i64(),
        trigger_items: p["trigger_items"].as_array().cloned(),
        carried_on: p["carried_on"].as_u64().unwrap_or(0),
        result: None,
    };
    spawn_as(Start { workflow: p["workflow"].clone(), mode: crate::expr::text(&p["mode"]), resume: Some(resume), ..Default::default() }, Some(run_id))
}

/// Where a run's place is written down while it goes.
fn place_file(run_id: &str) -> std::path::PathBuf {
    store::home().join("going").join(format!("{run_id}.json"))
}

/// A run is carried on after a stop at most this many times: one that takes Joy Flow down
/// with it each time must not do so for ever.
const CARRY_ON_TIMES: u64 = 3;

/// At the start of `joyflow serve`: the runs that were going when Joy Flow last stopped
/// (a crash, a power cut, a restart) carry on from the step they were on, under the same
/// run id. Call it after `store::close_stale_runs`. Returns how many carry on.
pub fn carry_on_stopped() -> usize {
    let mut n = 0;
    for e in std::fs::read_dir(store::home().join("going")).into_iter().flatten().flatten() {
        let p = store::read_json(&e.path());
        let _ = std::fs::remove_file(e.path());
        let Some(p) = p else { continue };
        let run_id = crate::expr::text(&p["run"]);
        let times = p["carried_on"].as_u64().unwrap_or(0);
        // Only a run the last engine left unfinished: one stopped by hand, or finished a
        // moment before its file was cleared away, stays as it is.
        let Some(mut run) = store::find_run(&run_id).filter(|r| r["status"] == "interrupted") else { continue };
        if times >= CARRY_ON_TIMES {
            run["error"] = json!(format!("Joy Flow stopped {} times while this run was going, so it was not started again.", times + 1));
            store::save_run(&run).ok();
            continue;
        }
        let resume = Resume {
            outputs: p["outputs"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), ports_from(v))).collect()).unwrap_or_default(),
            loops: p["loops"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default(),
            steps: p["steps"].as_array().cloned().unwrap_or_default(),
            queue: waiting_from(&p["queue"]),
            waiting: waiting_from(&p["waiting"]),
            started: p["started"].as_i64(),
            trigger_items: p["trigger_items"].as_array().cloned(),
            carried_on: times + 1,
            result: p["result"].as_array().cloned(),
            ..Default::default()
        };
        if resume.queue.is_empty() {
            continue;
        }
        // Until its turn comes the history shows it as waiting to run, not as cut short.
        run["status"] = json!("queued");
        if let Some(o) = run.as_object_mut() {
            o.remove("error");
            o.remove("finished");
        }
        store::save_run(&run).ok();
        spawn_as(Start { workflow: p["workflow"].clone(), mode: crate::expr::text(&p["mode"]), resume: Some(resume), ..Default::default() }, Some(run_id));
        n += 1;
    }
    n
}

/// What a saved run's steps gave, by step id (only the part kept in the history), and
/// whether any of it was cut short.
fn outputs_of(run: &Value) -> (HashMap<String, Ports>, bool) {
    let mut out = HashMap::new();
    let mut cut = false;
    for s in run["steps"].as_array().into_iter().flatten().filter(|s| s["error"].is_null() || s["data"].is_object()) {
        if let Some(d) = s["data"].as_object() {
            cut |= s["cut"] == true;
            out.insert(crate::expr::text(&s["node"]), d.iter().map(|(k, v)| (k.clone(), v.as_array().cloned().unwrap_or_default())).collect());
        }
    }
    (out, cut)
}

/// The items that would arrive at a step, given what the steps before it gave.
fn inputs_for(wf: &Value, node: &str, outputs: &HashMap<String, Ports>) -> HashMap<String, Items> {
    let mut inputs: HashMap<String, Items> = HashMap::new();
    for e in wf["edges"].as_array().into_iter().flatten().filter(|e| e["to"] == node) {
        let from = e["from"].as_str().unwrap_or("");
        let out = e["out"].as_str().unwrap_or("main");
        if let Some(items) = outputs.get(from).and_then(|p| p.iter().find(|(k, _)| k == out)) {
            inputs.entry(e["in"].as_str().unwrap_or("main").to_string()).or_default().extend(items.1.iter().cloned());
        }
    }
    inputs
}

/// A start that runs a failed run again from the step that failed (or from `node`), using
/// what the earlier steps gave then. Returns the start and a note for the person, if any.
pub fn again(run: &Value, wf: Value, node: Option<&str>) -> Result<(Start, Option<String>), String> {
    let failed = run["steps"].as_array().into_iter().flatten().rev().find(|s| !s["error"].is_null()).map(|s| crate::expr::text(&s["node"]));
    let at = node.map(String::from).or(failed).ok_or("This run has no failed step to start again from.")?;
    wf["nodes"].as_array().into_iter().flatten().find(|n| n["id"] == at.as_str()).ok_or("The step that failed is no longer in the workflow.")?;
    let (mut outputs, cut) = outputs_of(run);
    outputs.remove(&at);
    let mut inputs = inputs_for(&wf, &at, &outputs);
    if inputs.is_empty() {
        inputs.insert("main".into(), run["trigger_data"].as_array().cloned().unwrap_or_else(|| vec![json!({})]));
    }
    let note = cut.then(|| "The history keeps only the first items of each step, so this run works on those.".to_string());
    let resume = Resume { outputs, queue: vec![(at, inputs)], trigger_items: run["trigger_data"].as_array().cloned(), ..Default::default() };
    Ok((Start { workflow: wf, mode: "manual".into(), resume: Some(resume), ..Default::default() }, note))
}

/// A start that runs one step alone. Its input is `items` if given, else what the steps
/// before it gave in `last` (the workflow's latest run) or their pinned test data.
pub fn one_step(wf: Value, node: &str, items: Option<Items>, last: Option<&Value>) -> Result<Start, String> {
    wf["nodes"].as_array().into_iter().flatten().find(|n| n["id"] == node).ok_or("there is no such step")?;
    let mut outputs = last.map(|r| outputs_of(r).0).unwrap_or_default();
    for n in wf["nodes"].as_array().into_iter().flatten() {
        if let Some(p) = n["pinned"].as_array().filter(|p| !p.is_empty()) {
            let out = nodes::kind(n["type"].as_str().unwrap_or("")).and_then(|k| k.outputs.first().copied()).unwrap_or("main");
            outputs.insert(crate::expr::text(&n["id"]), vec![(out.to_string(), p.clone())]);
        }
    }
    let mut inputs = match items {
        Some(i) => HashMap::from([("main".to_string(), i)]),
        None => inputs_for(&wf, node, &outputs),
    };
    if inputs.is_empty() {
        inputs.insert("main".into(), vec![json!({})]);
    }
    outputs.remove(node);
    let resume = Resume { outputs, queue: vec![(node.to_string(), inputs)], only: true, ..Default::default() };
    Ok(Start { workflow: wf, mode: "manual".into(), resume: Some(resume), ..Default::default() })
}

/// Starts the workflows that asked to hear about failures (an "On failure" trigger).
fn on_failure(run: &Value) {
    // The workflow's own handler (Settings, "When it fails, run"): it need not be switched on.
    let failed = store::workflow(run["workflow_id"].as_str().unwrap_or("")).map(store::live_copy);
    let handler = failed.as_ref().map(|w| crate::expr::text(&w["settings"]["on_error"])).unwrap_or_default();
    let mut told = String::new();
    if !handler.trim().is_empty() {
        if let Some(h) = store::workflows().into_iter().find(|w| (w["id"] == handler.trim() || w["name"] == handler.trim()) && w["id"] != run["workflow_id"]).map(store::live_copy) {
            let last = run["steps"].as_array().and_then(|s| s.last()).cloned().unwrap_or(Value::Null);
            let data = json!({"workflow": {"id": run["workflow_id"], "name": run["workflow_name"]}, "run": {"id": run["id"], "mode": run["mode"]}, "error": run["error"], "step": last["name"],
                "flow": run["workflow_name"], "flow_id": run["workflow_id"], "run_id": run["id"], "started_by": run["mode"]});
            told = crate::expr::text(&h["id"]);
            spawn(Start { workflow: h, trigger: None, mode: "error".into(), data: vec![data], respond: None, depth: 0, resume: None });
        }
    }
    // Switched-on "when a workflow fails" listeners, held to a host's limits like the others.
    for w in crate::limits::live_workflows() {
        if w["id"] == told.as_str() {
            continue;
        }
        if w["active"] != true || w["id"] == run["workflow_id"] {
            continue;
        }
        for n in w["nodes"].as_array().into_iter().flatten().filter(|n| n["type"] == "trigger.error" && n["disabled"] != true) {
            let only = n["params"]["workflow"].as_str().unwrap_or("").trim().to_string();
            if !only.is_empty() && run["workflow_id"] != only.as_str() && run["workflow_name"] != only.as_str() {
                continue;
            }
            let last = run["steps"].as_array().and_then(|s| s.last()).cloned().unwrap_or(Value::Null);
            let data = json!({"workflow": {"id": run["workflow_id"], "name": run["workflow_name"]}, "run": {"id": run["id"], "mode": run["mode"]}, "error": run["error"], "step": last["name"]});
            spawn(Start { workflow: w.clone(), trigger: n["id"].as_str().map(String::from), mode: "error".into(), data: vec![data], respond: None, depth: 0 , resume: None });
        }
    }
}

/// What JoyCreate can say happened, and what each is called.
pub const EVENTS: &[(&str, &str)] = &[
    ("mail:new", "a new email arrives"),
    ("crm:lead", "a new lead is added to the CRM"),
    ("desk:ticket", "a new help desk ticket comes in"),
    ("calendar:soon", "a calendar event starts soon"),
    ("calendar:ended", "a calendar event just ended"),
    ("sale:made", "a sale or payment comes in"),
    ("form:sent", "a form is sent on one of your sites"),
    ("file:shared", "a file is shared with you"),
    ("file:new", "a new file lands in a watched folder"),
    ("web:changed", "a watched web page changed"),
    ("reminder:due", "a reminder is due"),
];

/// How often one workflow may be started by events in an hour, so a
/// workflow that causes its own event can't run away.
pub const EVENT_STARTS_AN_HOUR: usize = 60;

/// JoyCreate says something happened: starts every switched-on workflow
/// that begins with that event (held to a host's limits like the others),
/// and gives the ids of the runs.
pub fn happened(event: &str, summary: &str, details: &Value) -> Vec<String> {
    static STARTS: OnceLock<Mutex<HashMap<String, Vec<i64>>>> = OnceLock::new();
    let now = crate::clock::now_ms();
    let mut data = details.as_object().cloned().unwrap_or_default();
    data.insert("event".into(), json!(event));
    data.insert("summary".into(), json!(summary));
    data.insert("at".into(), json!(crate::clock::iso(now)));
    let data = Value::Object(data);
    let hay = data.to_string().to_lowercase();
    let mut runs = Vec::new();
    for w in crate::limits::live_workflows() {
        if w["active"] != true {
            continue;
        }
        for n in w["nodes"].as_array().into_iter().flatten().filter(|n| n["type"] == "trigger.joycreate" && n["disabled"] != true && n["params"]["event"] == event) {
            let only = n["params"]["only_if"].as_str().unwrap_or("").trim().to_lowercase();
            if !only.is_empty() && !hay.contains(&only) {
                continue;
            }
            let id = crate::expr::text(&w["id"]);
            {
                let mut starts = STARTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
                let mine = starts.entry(id).or_default();
                mine.retain(|at| now - *at < 3_600_000);
                if mine.len() >= EVENT_STARTS_AN_HOUR {
                    continue;
                }
                mine.push(now);
            }
            if admit(&w).is_err() {
                continue;
            }
            runs.push(spawn(Start { workflow: w.clone(), trigger: n["id"].as_str().map(String::from), mode: "event".into(), data: vec![data.clone()], respond: None, depth: 0, resume: None }));
        }
    }
    runs
}

// ---- runs going on now ----

struct Going {
    workflow: String,
    stop: Arc<AtomicBool>,
    /// False while the run waits its turn.
    working: bool,
}

struct Pool {
    going: Mutex<(HashMap<String, Going>, usize)>,
    free: Condvar,
}

fn pool() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(|| Pool { going: Mutex::new((HashMap::new(), 0)), free: Condvar::new() })
}

/// How many runs work at the same time ($JOYFLOW_RUNS, else one per processor, 2 to 16).
pub fn max_runs() -> usize {
    std::env::var("JOYFLOW_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)).clamp(2, 16)
}

/// Starts a run on its own thread and returns its id at once. More runs than `max_runs`
/// wait their turn ("queued").
pub fn spawn(start: Start) -> String {
    spawn_as(start, None)
}

/// As `spawn`, under a run id that exists already (a run that carries on).
pub fn spawn_as(start: Start, run_id: Option<String>) -> String {
    let fresh = run_id.is_none();
    let run_id = run_id.unwrap_or_else(|| store::new_id("r"));
    let stop = Arc::new(AtomicBool::new(false));
    let wid = start.workflow["id"].as_str().unwrap_or("").to_string();
    if fresh {
        store::save_run(&json!({"id": run_id, "workflow_id": wid, "workflow_name": start.workflow["name"], "mode": start.mode, "status": "queued", "started": crate::clock::iso(crate::clock::now_ms()), "steps": []})).ok();
    }
    // "Most runs of this workflow at once" (settings.at_once): the ones over it wait their turn.
    let at_once = start.workflow["settings"]["at_once"].as_u64().filter(|n| *n > 0).map(|n| n as usize);
    pool().going.lock().unwrap().0.insert(run_id.clone(), Going { workflow: wid.clone(), stop: stop.clone(), working: false });
    let id = run_id.clone();
    let work = move || {
        let p = pool();
        {
            let mut g = p.going.lock().unwrap();
            while g.1 >= max_runs() || at_once.is_some_and(|n| g.0.values().filter(|r| r.working && r.workflow == wid).count() >= n) {
                g = p.free.wait(g).unwrap();
            }
            g.1 += 1;
            if let Some(me) = g.0.get_mut(&id) {
                me.working = true;
            }
        }
        if stop.load(Ordering::Relaxed) {
            store::save_run(&json!({"id": id, "workflow_id": start.workflow["id"], "workflow_name": start.workflow["name"], "mode": start.mode, "status": "stopped", "error": "Stopped before it began.", "steps": []})).ok();
        } else {
            let _ = run(start, id.clone(), stop);
        }
        let mut g = p.going.lock().unwrap();
        g.0.remove(&id);
        g.1 -= 1;
        p.free.notify_all();
    };
    if std::thread::Builder::new().name("run".into()).stack_size(4 << 20).spawn(work).is_err() {
        pool().going.lock().unwrap().0.remove(&run_id);
    }
    run_id
}

pub fn stop(run_id: &str) -> bool {
    pool().going.lock().unwrap().0.get(run_id).map(|g| g.stop.store(true, Ordering::Relaxed)).is_some()
}

/// (run id, workflow id) of the runs going or queued.
pub fn going() -> Vec<(String, String)> {
    pool().going.lock().unwrap().0.iter().map(|(r, g)| (r.clone(), g.workflow.clone())).collect()
}

pub fn is_going(workflow: &str) -> bool {
    pool().going.lock().unwrap().0.values().any(|g| g.workflow == workflow)
}

/// "Most starts a minute" (settings.per_minute): says no to a start by a trigger (a web
/// call, a form, a schedule, an event) once the workflow has had that many in the last
/// minute. Runs started by hand are not counted.
pub fn admit(wf: &Value) -> Result<(), String> {
    let Some(most) = wf["settings"]["per_minute"].as_u64().filter(|n| *n > 0) else { return Ok(()) };
    static STARTS: OnceLock<Mutex<HashMap<String, VecDeque<Instant>>>> = OnceLock::new();
    let mut all = STARTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let mine = all.entry(crate::expr::text(&wf["id"])).or_default();
    while mine.front().is_some_and(|t| t.elapsed() >= Duration::from_secs(60)) {
        mine.pop_front();
    }
    if mine.len() as u64 >= most {
        return Err(format!("This workflow takes at most {most} starts a minute. Try again in a little while."));
    }
    mine.push_back(Instant::now());
    Ok(())
}

/// How long a call's key is remembered.
const KEY_KEPT_MS: i64 = 24 * 3_600_000;

/// A caller that sends the same key twice (the `Idempotency-Key` header: a payment
/// service trying again, a double click) starts one run only. Returns the run's id and
/// whether it was started now; `start` is called only for a key not seen in the last day.
/// Kept in `calls/WORKFLOW.json`, so it holds across a restart.
pub fn once(workflow: &str, key: &str, start: impl FnOnce() -> String) -> (String, bool) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = store::home().join("calls").join(format!("{workflow}.json"));
    let now = crate::clock::now_ms();
    let mut seen = store::read_json(&file).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    seen.retain(|_, v| now - v["at"].as_i64().unwrap_or(0) < KEY_KEPT_MS);
    if let Some(run) = seen.get(key).and_then(|v| v["run"].as_str()) {
        return (run.to_string(), false);
    }
    let run = start();
    seen.insert(key.to_string(), json!({"run": run, "at": now}));
    store::write_json(&file, &Value::Object(seen)).ok();
    (run, true)
}

/// The run a key started in the last day, if any (see `once`).
pub fn seen_call(workflow: &str, key: &str) -> Option<String> {
    let seen = store::read_json(&store::home().join("calls").join(format!("{workflow}.json")))?;
    let v = seen.get(key)?;
    (crate::clock::now_ms() - v["at"].as_i64().unwrap_or(0) < KEY_KEPT_MS).then(|| crate::expr::text(&v["run"]))
}

/// Does `work` for every job on up to `at_once` threads; answers come back in order.
pub fn side_by_side<T: Sync, R: Send>(jobs: &[T], at_once: usize, stop: &AtomicBool, work: impl Fn(usize, &T) -> Result<R, String> + Sync) -> Result<Vec<R>, String> {
    if jobs.len() <= 1 || at_once <= 1 {
        return jobs.iter().enumerate().map(|(i, j)| work(i, j)).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let out: Mutex<Vec<Option<Result<R, String>>>> = Mutex::new((0..jobs.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..at_once.min(jobs.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= jobs.len() || failed.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                    break;
                }
                let r = work(i, &jobs[i]);
                if r.is_err() {
                    failed.store(true, Ordering::Relaxed);
                }
                out.lock().unwrap()[i] = Some(r);
            });
        }
    });
    let mut done = Vec::new();
    let mut all = out.into_inner().unwrap();
    // The first failure, in item order, is the step's failure.
    if let Some(e) = all.iter_mut().find_map(|r| match r {
        Some(Err(e)) => Some(std::mem::take(e)),
        _ => None,
    }) {
        return Err(e);
    }
    for r in all {
        match r {
            Some(Ok(v)) => done.push(v),
            _ => return Err("Stopped.".into()),
        }
    }
    Ok(done)
}

pub fn fill(exec: &Exec, items: &[Value], index: usize, v: &Value) -> Result<Value, String> {
    expr::fill_value(v, &ItemScope { exec, items, index })
}
