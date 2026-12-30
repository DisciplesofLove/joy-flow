//! What a run's AI steps used: calls, tokens in and out, what they cost, and the scores
//! given to answers. Kept on each step and each run, and added up on the run board.
//!
//! Cost comes from the AI service when it says it (`usage.cost`), is 0 for a model on this
//! computer, and else from your own price list (`ai-prices.json`: a model name, or part of
//! one, with `in` and `out` in dollars per million tokens). A call with no price known is
//! counted as "not priced" rather than guessed.

use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Clone, Default)]
pub struct Tally {
    pub calls: u64,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub scores: Vec<f64>,
}

impl Tally {
    pub fn tokens(&self) -> u64 {
        self.tokens_in + self.tokens_out
    }

    /// What was used since `before`.
    pub fn since(&self, before: &Tally) -> Tally {
        Tally {
            calls: self.calls - before.calls,
            tokens_in: self.tokens_in - before.tokens_in,
            tokens_out: self.tokens_out - before.tokens_out,
            cost: (self.cost - before.cost).max(0.0),
            unpriced: self.unpriced - before.unpriced,
            scores: self.scores[before.scores.len().min(self.scores.len())..].to_vec(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.calls == 0 && self.scores.is_empty()
    }

    pub fn value(&self) -> Value {
        let mut v = json!({"calls": self.calls, "tokens_in": self.tokens_in, "tokens_out": self.tokens_out, "tokens": self.tokens(), "cost": round(self.cost)});
        if self.unpriced > 0 {
            v["not_priced"] = json!(self.unpriced);
        }
        if !self.scores.is_empty() {
            v["scores"] = json!(self.scores);
            v["score"] = json!(((self.scores.iter().sum::<f64>() / self.scores.len() as f64) * 100.0).round() / 100.0);
        }
        v
    }

    pub fn add_value(&mut self, v: &Value) {
        self.calls += v["calls"].as_u64().unwrap_or(0);
        self.tokens_in += v["tokens_in"].as_u64().unwrap_or(0);
        self.tokens_out += v["tokens_out"].as_u64().unwrap_or(0);
        self.cost += v["cost"].as_f64().unwrap_or(0.0);
        self.unpriced += v["not_priced"].as_u64().unwrap_or(0);
        self.scores.extend(v["scores"].as_array().into_iter().flatten().filter_map(|s| s.as_f64()));
    }
}

pub fn round(cost: f64) -> f64 {
    (cost * 1_000_000.0).round() / 1_000_000.0
}

/// One run's tally, shared by the steps that work side by side.
#[derive(Default)]
pub struct Meter {
    tally: Mutex<Tally>,
    /// The most tokens the run's AI steps may use together (0 = no limit).
    pub cap: u64,
}

impl Meter {
    pub fn new(cap: u64) -> Meter {
        Meter { tally: Mutex::new(Tally::default()), cap }
    }

    pub fn now(&self) -> Tally {
        self.tally.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Refuses the next AI call once the run has used its allowance.
    pub fn allow(&self) -> Result<(), String> {
        let used = self.now().tokens();
        if self.cap > 0 && used >= self.cap {
            return Err(format!("this run has used its AI allowance ({used} of {} tokens). Raise \"Most AI tokens in one run\" in the workflow's settings if that is too few.", self.cap));
        }
        Ok(())
    }

    /// Counts one AI call from what `chat` said about it.
    pub fn add(&self, info: &Value) {
        let mut t = self.tally.lock().unwrap_or_else(|e| e.into_inner());
        t.calls += 1;
        t.tokens_in += info["tokens_in"].as_u64().unwrap_or(0);
        t.tokens_out += info["tokens_out"].as_u64().unwrap_or(0);
        match info["cost"].as_f64() {
            Some(c) => t.cost += c,
            None => t.unpriced += 1,
        }
    }

    pub fn add_value(&self, v: &Value) {
        self.tally.lock().unwrap_or_else(|e| e.into_inner()).add_value(v);
    }

    pub fn score(&self, s: f64) {
        self.tally.lock().unwrap_or_else(|e| e.into_inner()).scores.push(s);
    }
}

/// Your own prices: `{"model name or part of it": {"in": dollars per million tokens, "out": ...}}`.
pub fn prices() -> Value {
    crate::store::read_json(&crate::store::home().join("ai-prices.json")).filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
}

pub fn save_prices(v: &Value) -> Result<Value, String> {
    let mut clean = serde_json::Map::new();
    for (name, p) in v.as_object().ok_or("prices are an object: a model's name, then {\"in\": dollars per million tokens, \"out\": ...}")? {
        let name = name.trim().to_lowercase();
        let (i, o) = (p["in"].as_f64().unwrap_or(-1.0), p["out"].as_f64().unwrap_or(-1.0));
        if name.is_empty() || !(0.0..=100_000.0).contains(&i) || !(0.0..=100_000.0).contains(&o) {
            return Err(format!("'{name}' needs \"in\" and \"out\": dollars per million tokens, 0 or more"));
        }
        clean.insert(name, json!({"in": i, "out": o}));
    }
    let v = Value::Object(clean);
    crate::store::write_json(&crate::store::home().join("ai-prices.json"), &v)?;
    Ok(v)
}

fn local(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', '?']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let name = if host.starts_with('[') { host.split(']').next().unwrap_or("").trim_start_matches('[') } else { host.split(':').next().unwrap_or("") };
    matches!(name, "localhost" | "::1" | "0.0.0.0") || name.parse::<std::net::Ipv4Addr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// What one call cost in dollars, or None when no price is known.
pub fn cost(url: &str, model: &str, tokens_in: u64, tokens_out: u64, said: &Value) -> Option<f64> {
    if let Some(c) = said.as_f64().filter(|c| *c >= 0.0) {
        return Some(round(c));
    }
    if local(url) {
        return Some(0.0);
    }
    let model = model.to_lowercase();
    let list = prices();
    // The longest name that fits wins, so "gpt-5-mini" is not priced as "gpt-5".
    let (_, p) = list.as_object()?.iter().filter(|(k, _)| !k.is_empty() && model.contains(k.as_str())).max_by_key(|(k, _)| k.len())?;
    Some(round((tokens_in as f64 * p["in"].as_f64().unwrap_or(0.0) + tokens_out as f64 * p["out"].as_f64().unwrap_or(0.0)) / 1_000_000.0))
}
