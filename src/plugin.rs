//! Plug-in steps: a step made by someone else, as one WebAssembly file in the plugins
//! folder. A plug-in is walled in by what WebAssembly is: it gets the items and its
//! settings as JSON and gives items back. It has no way to open a file, reach the network
//! or start a program, its memory is capped, and its work is metered so it can't run forever.
//! The few things it must offer are written out in plugin-example/src/lib.rs.
use crate::engine::Ports;
use crate::expr::text;
use crate::nodes::Ctx;
use crate::store;
use serde_json::{json, Value};
use std::path::PathBuf;
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

const MEMORY: usize = 256 << 20;
/// Work allowed per second of the step's time limit (measured in WebAssembly's own steps).
const WORK_PER_SECOND: u64 = 40_000_000;

pub fn folder() -> PathBuf {
    store::home().join("plugins")
}

fn file(name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_end_matches(".wasm");
    if name.is_empty() {
        return Err("pick a plug-in".into());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(format!("'{name}' is not a plug-in's name (letters, digits, - and _)"));
    }
    Ok(folder().join(format!("{name}.wasm")))
}

/// WebAssembly work is done on a thread of its own with plenty of stack, whoever asks
/// (the web threads have little).
fn roomy<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T, String> {
    std::thread::scope(|s| std::thread::Builder::new().name("plugin".into()).stack_size(64 << 20).spawn_scoped(s, work).map_err(|e| e.to_string())?.join().map_err(|_| "the plug-in broke down".to_string()))
}

struct Loaded {
    store: Store<StoreLimits>,
    instance: wasmi::Instance,
}

fn load(wasm: &[u8], work: u64) -> Result<Loaded, String> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, wasm).map_err(|e| format!("this is not a plug-in Joy Flow can run: {e}"))?;
    if let Some(i) = module.imports().next() {
        return Err(format!("the plug-in asks for '{}.{}' from outside; plug-ins get nothing but the items", i.module(), i.name()));
    }
    let mut store = Store::new(&engine, StoreLimitsBuilder::new().memory_size(MEMORY).instances(1).memories(1).build());
    store.limiter(|limits| limits);
    store.set_fuel(work).map_err(|e| e.to_string())?;
    let instance = Linker::<StoreLimits>::new(&engine).instantiate_and_start(&mut store, &module).map_err(|e| format!("the plug-in could not start: {}", plain(&e, &store)))?;
    Ok(Loaded { store, instance })
}

fn plain(e: &wasmi::Error, store: &Store<StoreLimits>) -> String {
    if store.get_fuel().map(|f| f == 0).unwrap_or(false) || e.to_string().contains("fuel") {
        "it worked for too long and was stopped (raise the step's time limit if it really needs more)".into()
    } else {
        e.to_string()
    }
}

impl Loaded {
    fn bytes(&mut self, packed: u64) -> Result<Vec<u8>, String> {
        let (ptr, len) = ((packed >> 32) as usize, (packed & 0xffff_ffff) as usize);
        let memory = self.instance.get_memory(&self.store, "memory").ok_or("the plug-in offers no memory")?;
        if len > 64 << 20 {
            return Err("the plug-in gave back more than 64 MB".into());
        }
        let mut out = vec![0u8; len];
        memory.read(&self.store, ptr, &mut out).map_err(|_| "the plug-in pointed outside its own memory".to_string())?;
        Ok(out)
    }

    fn describe(&mut self) -> Value {
        let Ok(f) = self.instance.get_typed_func::<(), u64>(&self.store, "describe") else { return json!({}) };
        f.call(&mut self.store, ()).ok().and_then(|p| self.bytes(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
    }

    fn run(&mut self, input: &Value) -> Result<Value, String> {
        let data = input.to_string().into_bytes();
        let alloc = self.instance.get_typed_func::<u32, u32>(&self.store, "alloc").map_err(|_| "the plug-in offers no alloc(len)".to_string())?;
        let run = self.instance.get_typed_func::<(u32, u32), u64>(&self.store, "run").map_err(|_| "the plug-in offers no run(ptr, len)".to_string())?;
        let memory = self.instance.get_memory(&self.store, "memory").ok_or("the plug-in offers no memory")?;
        let ptr = alloc.call(&mut self.store, data.len() as u32).map_err(|e| plain(&e, &self.store))?;
        memory.write(&mut self.store, ptr as usize, &data).map_err(|_| "the plug-in gave no room for the items".to_string())?;
        let packed = run.call(&mut self.store, (ptr, data.len() as u32)).map_err(|e| plain(&e, &self.store))?;
        let out = self.bytes(packed)?;
        serde_json::from_slice(&out).map_err(|e| format!("what the plug-in gave back is not JSON: {e}"))
    }
}

/// The plug-ins on this computer, with what each says about itself.
pub fn list() -> Vec<Value> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        let path = e.path();
        if path.extension().map(|x| x == "wasm").unwrap_or(false) {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
            let about = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| roomy(|| load(&b, WORK_PER_SECOND).map(|mut l| l.describe()))?);
            out.push(match about {
                Ok(d) => json!({"name": name, "label": d["label"].as_str().unwrap_or(&name), "about": d["about"].as_str().unwrap_or(""), "settings": d.get("settings").cloned().unwrap_or_else(|| json!({})), "size": e.metadata().map(|m| m.len()).unwrap_or(0)}),
                Err(why) => json!({"name": name, "label": name, "about": "", "problem": why}),
            });
        }
    }
    out.sort_by_key(|p| text(&p["name"]));
    out
}

/// Puts a plug-in in the folder, after checking that it loads and asks for nothing from outside.
pub fn add(name: &str, wasm: &[u8]) -> Result<Value, String> {
    let path = file(name)?;
    let about = roomy(|| {
        let mut loaded = load(wasm, WORK_PER_SECOND)?;
        for needed in ["alloc", "run"] {
            if loaded.instance.get_func(&loaded.store, needed).is_none() {
                return Err(format!("the plug-in offers no {needed}; see plugin-example for what a plug-in must offer"));
            }
        }
        Ok(loaded.describe())
    })??;
    std::fs::create_dir_all(folder()).map_err(|e| e.to_string())?;
    store::write_whole(&path, wasm)?;
    Ok(json!({"name": path.file_stem().unwrap_or_default().to_string_lossy(), "label": about["label"], "about": about["about"]}))
}

pub fn remove(name: &str) -> bool {
    file(name).map(|p| std::fs::remove_file(p).is_ok()).unwrap_or(false)
}

pub fn call(name: &str, items: &[Value], settings: &Value, seconds: f64) -> Result<Vec<Value>, String> {
    let path = file(name)?;
    let wasm = std::fs::read(&path).map_err(|_| format!("there is no plug-in called '{}' (plug-ins live in {})", name.trim(), folder().display()))?;
    let input = json!({"items": items, "settings": settings});
    let out = roomy(|| load(&wasm, (seconds.clamp(1.0, 3600.0) * WORK_PER_SECOND as f64) as u64)?.run(&input))?.map_err(|e| format!("plug-in '{}': {e}", name.trim()))?;
    if let Some(e) = out.get("error").filter(|e| !e.is_null()) {
        return Err(format!("plug-in '{}': {}", name.trim(), text(e)));
    }
    let list = match &out {
        Value::Array(a) => a.clone(),
        v => v["items"].as_array().cloned().ok_or_else(|| format!("plug-in '{}' gave back neither items nor an error", name.trim()))?,
    };
    Ok(list.into_iter().map(|i| if i.is_object() { i } else { json!({"value": i}) }).collect())
}

pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let settings = c.data("settings", 0)?;
    let items = call(&c.text("plugin", 0)?, c.items(), &settings, c.num("timeout", 0)?)?;
    Ok(vec![("main".into(), items)])
}

#[cfg(test)]
mod tests {
    use super::*;
    const SHOUT: &[u8] = include_bytes!("../plugin-example/shout.wasm");
    #[test]
    fn a_plugin_runs_walled_in() {
        let _h = crate::test_home("plugin");
        assert!(list().is_empty());
        assert_eq!(add("shout", SHOUT).unwrap()["label"], "Shout");
        assert_eq!(list()[0]["settings"], json!({"field": "text"}));
        let out = call("shout", &[json!({"text": "hello big world", "n": 1})], &json!({"field": "text"}), 10.0).unwrap();
        assert_eq!(out, vec![json!({"text": "HELLO BIG WORLD", "n": 1, "words": 3})]);
        // Its own complaint comes through.
        assert!(call("shout", &[json!({"n": 1})], &json!({}), 10.0).unwrap_err().contains("no text in 'text'"));
        // One that never ends is stopped.
        let t0 = std::time::Instant::now();
        let e = call("shout", &[], &json!({"spin": true}), 1.0).unwrap_err();
        assert!(e.contains("worked for too long"), "{e}");
        assert!(t0.elapsed().as_secs() < 20);
        // One that asks for something from outside is turned away, as is a file that isn't one.
        let asks = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x02\x0b\x01\x03env\x03run\0\0";
        assert!(add("asks", asks).unwrap_err().contains("asks for 'env.run'"), "{:?}", add("asks", asks));
        assert!(add("junk", b"not wasm").is_err());
        assert!(add("../up", SHOUT).is_err());
        assert!(call("nothere", &[], &json!({}), 1.0).unwrap_err().contains("no plug-in called"));
        assert!(remove("shout") && list().is_empty());
    }
}
