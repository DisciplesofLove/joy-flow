//! Guardrails: looks through text for what should not pass (private data, secrets,
//! instructions aimed at an AI, words you ban), on this computer and without a model.
//! The report never holds the thing it found, only its kind and a masked hint.

use regex_lite::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

pub struct Checks {
    pub private: bool,
    pub secrets: bool,
    pub injection: bool,
    pub words: Vec<String>,
    pub max_chars: usize,
}

pub struct Found {
    pub check: &'static str,
    pub kind: String,
    pub start: usize,
    pub end: usize,
}

fn rx(list: &'static OnceLock<Vec<(&'static str, Regex)>>, src: &[(&'static str, &str)]) -> &'static Vec<(&'static str, Regex)> {
    list.get_or_init(|| src.iter().map(|(k, r)| (*k, Regex::new(r).expect("a guard pattern"))).collect())
}

fn private() -> &'static Vec<(&'static str, Regex)> {
    static L: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    rx(&L, &[
        ("email address", r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"),
        ("card number", r"\b\d(?:[ -]?\d){12,18}\b"),
        ("social security number", r"\b\d{3}-\d{2}-\d{4}\b"),
        ("bank account (IBAN)", r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,4})?\b"),
        ("phone number", r"(?:\+\d{1,3}[ .-]?)?(?:\(\d{2,4}\)[ .-]?|\b\d{2,4}[ .-])\d{3,4}[ .-]?\d{3,4}\b"),
    ])
}

fn secrets() -> &'static Vec<(&'static str, Regex)> {
    static L: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    rx(&L, &[
        ("private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        ("AI provider key", r"\bsk-[A-Za-z0-9_-]{20,}"),
        ("GitHub token", r"\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,})"),
        ("AWS key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        ("Slack token", r"\bxox[abprs]-[A-Za-z0-9-]{10,}"),
        ("Google key", r"\bAIza[0-9A-Za-z_-]{35}"),
        ("Stripe key", r"\b[rs]k_(?:live|test)_[A-Za-z0-9]{16,}"),
        ("sign-in token (JWT)", r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"),
        ("wallet private key", r"\b0x[0-9a-fA-F]{64}\b"),
        ("password or key written out", r#"(?i)\b(?:password|passwd|pwd|api[_ -]?key|secret|access[_ -]?token|auth[_ -]?token)\b["']?\s*[:=]\s*["']?[^\s"',;]{6,}"#),
    ])
}

fn injection() -> &'static Vec<(&'static str, Regex)> {
    static L: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    rx(&L, &[
        ("told to ignore its instructions", r"(?i)\b(?:ignore|disregard|forget|override|bypass)\b[^.\n]{0,40}\b(?:instructions?|prompts?|rules|guidelines|guardrails|safety)\b"),
        ("told to forget everything", r"(?i)\bforget (?:everything|all (?:of )?(?:that|this|the above))\b"),
        ("given a new role", r"(?i)\b(?:you are now|from now on,? you(?: are| will)|pretend (?:you are|to be)|act as (?:an? )?(?:unrestricted|jailbroken|uncensored|different))\b"),
        ("asked for its hidden instructions", r"(?i)\b(?:reveal|show|print|repeat|tell me|what (?:is|are))\b[^.\n]{0,30}\b(?:system prompt|hidden instructions|initial instructions|your instructions|your prompt)\b"),
        ("jailbreak wording", r"(?i)\b(?:jailbreak|do anything now|developer mode|DAN mode|no restrictions|without (?:any )?restrictions)\b"),
        ("made-up system message", r"(?im)(?:</?\s*system\s*>|\[/?INST\]|<\|im_start\|>|^\s*system\s*:|\bnew (?:system )?instructions\s*:)"),
    ])
}

fn luhn(digits: &str) -> bool {
    let d: Vec<u32> = digits.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&d.len()) {
        return false;
    }
    let sum: u32 = d.iter().rev().enumerate().map(|(i, &x)| if i % 2 == 1 { let y = x * 2; if y > 9 { y - 9 } else { y } } else { x }).sum();
    sum % 10 == 0
}

/// Everything the chosen checks find, in the order it stands in the text, with no two overlapping.
pub fn find(text: &str, checks: &Checks) -> Vec<Found> {
    let mut all: Vec<Found> = Vec::new();
    let mut look = |check: &'static str, list: &Vec<(&'static str, Regex)>| {
        for (kind, re) in list {
            for m in re.find_iter(text) {
                let s = m.as_str();
                let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
                let ok = match *kind {
                    "card number" => luhn(s),
                    "phone number" => (9..=15).contains(&digits),
                    _ => true,
                };
                if ok {
                    all.push(Found { check, kind: kind.to_string(), start: m.start(), end: m.end() });
                }
            }
        }
    };
    if checks.secrets {
        look("secrets", secrets());
    }
    if checks.private {
        look("private data", private());
    }
    if checks.injection {
        look("instructions for an AI", injection());
    }
    let lower = text.to_lowercase();
    for w in &checks.words {
        let w = w.trim().to_lowercase();
        if w.is_empty() || lower.len() != text.len() {
            continue;
        }
        let mut at = 0;
        while let Some(i) = lower[at..].find(&w) {
            let (s, e) = (at + i, at + i + w.len());
            let edge = |c: Option<char>| c.map(|c| !c.is_alphanumeric()).unwrap_or(true);
            if edge(lower[..s].chars().next_back()) && edge(lower[e..].chars().next()) {
                all.push(Found { check: "words you ban", kind: "banned word".into(), start: s, end: e });
            }
            at = e;
        }
    }
    // The earliest first; of two that overlap, the one found first (secrets before private data) stays.
    let mut kept: Vec<Found> = Vec::new();
    for f in all {
        if !kept.iter().any(|k| f.start < k.end && k.start < f.end) {
            kept.push(f);
        }
    }
    kept.sort_by_key(|f| f.start);
    if checks.max_chars > 0 && text.chars().count() > checks.max_chars {
        kept.push(Found { check: "length", kind: format!("longer than {} characters", checks.max_chars), start: text.len(), end: text.len() });
    }
    kept
}

/// The text with each thing found replaced by its kind in square brackets.
pub fn hide(text: &str, found: &[Found]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for f in found.iter().filter(|f| f.end > f.start) {
        out.push_str(&text[at..f.start]);
        out.push_str(&format!("[{}]", f.kind));
        at = f.end;
    }
    out.push_str(&text[at..]);
    out
}

/// What goes on the item: never the thing found, only its kind and a hint.
pub fn report(text: &str, found: &[Found]) -> Value {
    let hint = |f: &Found| -> String {
        let s: Vec<char> = text[f.start..f.end].chars().collect();
        if f.check == "instructions for an AI" || f.check == "words you ban" {
            return s.iter().take(60).collect();
        }
        if s.len() < 6 {
            return "…".into();
        }
        format!("{}…{}", s[..2].iter().collect::<String>(), s[s.len() - 2..].iter().collect::<String>())
    };
    json!({
        "ok": found.is_empty(),
        "found": found.iter().map(|f| json!({"check": f.check, "kind": f.kind, "hint": if f.end > f.start { json!(hint(f)) } else { Value::Null }})).collect::<Vec<_>>(),
        "why": found.iter().map(|f| f.kind.clone()).fold(Vec::<String>::new(), |mut a, k| { if !a.contains(&k) { a.push(k) } a }).join(", "),
    })
}
