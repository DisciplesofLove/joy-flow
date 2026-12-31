//! Words on their way: an AI step can hand over its answer piece by piece while the model is
//! still writing, and the chat page of that run shows them as they come.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

fn all() -> &'static Mutex<HashMap<String, Sender<String>>> {
    static A: OnceLock<Mutex<HashMap<String, Sender<String>>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// Someone is watching this run: its pieces come out of the receiver.
pub fn open(run: &str) -> Receiver<String> {
    let (tx, rx) = channel();
    all().lock().unwrap_or_else(|e| e.into_inner()).insert(run.to_string(), tx);
    rx
}

pub fn close(run: &str) {
    all().lock().unwrap_or_else(|e| e.into_inner()).remove(run);
}

/// Hands a piece to whoever watches the run; nobody watching is fine.
pub fn say(run: &str, piece: &str) {
    if let Some(tx) = all().lock().unwrap_or_else(|e| e.into_inner()).get(run) {
        let _ = tx.send(piece.to_string());
    }
}

/// The part of an answer in the making that may be shown: a thinking model's reasoning
/// (inside <think> tags) is left out, as it is from the finished answer.
pub fn shown(full: &str) -> &str {
    if let Some(i) = full.rfind("</think>") {
        return full[i + 8..].trim_start();
    }
    let t = full.trim_start();
    if t.starts_with("<think>") || "<think>".starts_with(t) {
        return "";
    }
    t
}
