//! An example plug-in step for Joy Flow: writes a field in capitals and counts its words.
//!
//! A plug-in is a WebAssembly file with three things to offer:
//!   memory            its memory
//!   alloc(len) -> ptr room for `len` bytes
//!   run(ptr, len) -> (ptr << 32 | len)
//!                     takes JSON {"items": [...], "settings": {...}}
//!                     gives JSON {"items": [...]} or {"error": "why"}
//! and, if it likes, describe() -> (ptr << 32 | len) giving JSON
//!   {"label": "...", "about": "...", "settings": {"name": default, ...}}.
//! It can't open files, use the network or start programs: it only gets the items.
use serde_json::{json, Value};

#[no_mangle]
pub extern "C" fn alloc(len: u32) -> u32 {
    let mut v = Vec::<u8>::with_capacity(len as usize);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p as u32
}

fn give(v: Value) -> u64 {
    let bytes = v.to_string().into_bytes().into_boxed_slice();
    let (p, n) = (bytes.as_ptr() as u64, bytes.len() as u64);
    std::mem::forget(bytes);
    p << 32 | n
}

#[no_mangle]
pub extern "C" fn describe() -> u64 {
    give(json!({"label": "Shout", "about": "Writes a field in capitals and counts its words.", "settings": {"field": "text"}}))
}

#[no_mangle]
pub extern "C" fn run(ptr: u32, len: u32) -> u64 {
    let input = unsafe { Vec::from_raw_parts(ptr as *mut u8, len as usize, len as usize) };
    let Ok(v) = serde_json::from_slice::<Value>(&input) else { return give(json!({"error": "the data could not be read"})) };
    let field = v["settings"]["field"].as_str().unwrap_or("text").to_string();
    if field == "words" { return give(json!({"error": "the field can't be 'words': the word count is written there"})) }
    if v["settings"]["spin"] == true {
        // For the engine's own test: a plug-in that never ends must be stopped.
        loop {
            std::hint::black_box(0);
        }
    }
    let mut items = Vec::new();
    for item in v["items"].as_array().into_iter().flatten() {
        let Some(words) = item[&field].as_str() else { return give(json!({"error": format!("an item has no text in '{field}'")})) };
        let mut out = item.clone();
        out[&field] = json!(words.to_uppercase());
        out["words"] = json!(words.split_whitespace().count());
        items.push(out);
    }
    give(json!({"items": items}))
}
