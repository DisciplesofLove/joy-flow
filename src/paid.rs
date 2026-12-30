//! Paid workflows. A webhook start can carry a price per call, in USDC.
//!
//! Joy Flow holds no wallet and checks no payment itself. JoyCreate's pay-per-call (x402)
//! does that: its gateway asks the caller for the money, checks it, passes the call on to
//! the workflow's address here, and collects only if the run ended well. To show that a
//! call came that way, the gateway sends this computer's pay key (a random secret kept in
//! Joy Flow's own folder, which JoyCreate running on the same computer can read). A call to
//! a priced address without that key is answered "payment required" and starts nothing.
use crate::expr::text;
use crate::store;
use serde_json::{json, Value};

/// The header the gateway proves itself with.
pub const HEADER: &str = "x-joy-paid";

/// This computer's pay key, made on first use.
pub fn key() -> Result<String, String> {
    let file = store::home().join("paid.key");
    if let Some(k) = std::fs::read_to_string(&file).ok().map(|k| k.trim().to_string()).filter(|k| k.len() >= 40) {
        return Ok(k);
    }
    let k = format!("{:016x}{:016x}{:016x}", store::random_u64(), store::random_u64(), store::random_u64());
    let _ = std::fs::create_dir_all(store::home());
    store::write_whole(&file, k.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(k)
}

/// A webhook step's price per call in dollars; 0 = free. Anything that is not a plain
/// amount from a cent's hundredth up to 10,000 counts as no price.
pub fn price(node: &Value) -> f64 {
    let p = &node["params"]["price_usd"];
    let n = p.as_f64().or_else(|| p.as_str().and_then(|s| s.trim().trim_start_matches('$').parse().ok())).unwrap_or(0.0);
    if n.is_finite() && (0.0001..=10_000.0).contains(&n) {
        n
    } else {
        0.0
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// May this call to a priced address run? `sent` is its pay-key header.
pub fn came_paid(sent: Option<&String>) -> bool {
    match (sent, key()) {
        (Some(s), Ok(k)) => same(s.trim(), &k),
        _ => false,
    }
}

/// What a caller without payment is told.
pub fn asks(path: &str, usd: f64) -> Value {
    json!({"error": format!("This workflow costs ${} per call, paid in USDC. Call it through JoyCreate's pay-per-call address instead of this one.", amount(usd)), "price_usd": usd, "currency": "USDC", "pay_at": format!("/v1/flows/{path}")})
}

fn amount(usd: f64) -> String {
    let s = format!("{usd:.4}");
    let s = s.trim_end_matches('0');
    if s.split('.').nth(1).map(|d| d.len()).unwrap_or(0) < 2 {
        format!("{usd:.2}")
    } else {
        s.to_string()
    }
}

/// Every priced address of a switched-on workflow: what JoyCreate's gateway offers for sale.
pub fn list() -> Vec<Value> {
    let mut out = Vec::new();
    for w in crate::limits::live_workflows() {
        for n in w["nodes"].as_array().into_iter().flatten() {
            let usd = price(n);
            if n["type"] == "trigger.webhook" && n["disabled"] != true && usd > 0.0 {
                out.push(json!({"path": n["params"]["path"].as_str().unwrap_or("my-hook").trim_matches('/'), "method": n["params"]["method"].as_str().unwrap_or("any"), "price_usd": usd, "workflow": w["name"], "content_id": crate::receipt::content_id(&w), "about": text(&w["settings"]["about"])}));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_are_plain_amounts() {
        let p = |v: Value| price(&json!({"params": {"price_usd": v}}));
        assert_eq!((p(json!(0.25)), p(json!("0.25")), p(json!("$2")), p(json!(0)), p(json!("")), p(json!(-1)), p(json!("lots")), p(json!(1e9))), (0.25, 0.25, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0));
        assert_eq!((amount(0.25), amount(2.0), amount(0.005), amount(1.5)), ("0.25".to_string(), "2.00".to_string(), "0.005".to_string(), "1.50".to_string()));
    }
}
