//! .joy names, read only. A name's owner can save a signing key as a text record on the
//! name (`joy.flowKey`); this file asks the .joy resolver on Arbitrum One what that record
//! says. Joy Flow never holds a wallet and never writes to the chain: setting the record is
//! done by the name's owner, elsewhere.
use crate::expr::hex;
use serde_json::{json, Value};
use std::time::Duration;

/// The text record on a .joy name that holds its Joy Flow signing key.
pub const RECORD: &str = "joy.flowKey";
/// The .joy resolver on Arbitrum One (the audited deploy of 2026-11-14).
const RESOLVER: &str = "0xe42BC4f02E7575463304d227bc840dD5ED29Cc61";
const RPC: &str = "https://arb1.arbitrum.io/rpc";

/// Keccak-256 as Ethereum uses it (the original padding, not SHA-3's).
pub fn keccak(data: &[u8]) -> [u8; 32] {
    const RC: [u64; 24] = [
        0x0000000000000001, 0x0000000000008082, 0x800000000000808a, 0x8000000080008000, 0x000000000000808b, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
        0x000000000000008a, 0x0000000000000088, 0x0000000080008009, 0x000000008000000a, 0x000000008000808b, 0x800000000000008b, 0x8000000000008089, 0x8000000000008003,
        0x8000000000008002, 0x8000000000000080, 0x000000000000800a, 0x800000008000000a, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
    ];
    const ROT: [u32; 24] = [1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44];
    const PIL: [usize; 24] = [10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1];
    fn f(s: &mut [u64; 25]) {
        for rc in RC {
            let mut c = [0u64; 5];
            for x in 0..5 {
                c[x] = s[x] ^ s[x + 5] ^ s[x + 10] ^ s[x + 15] ^ s[x + 20];
            }
            for x in 0..5 {
                let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
                for y in 0..5 {
                    s[x + 5 * y] ^= d;
                }
            }
            let mut last = s[1];
            for i in 0..24 {
                let j = PIL[i];
                let t = s[j];
                s[j] = last.rotate_left(ROT[i]);
                last = t;
            }
            for y in 0..5 {
                let row = [s[5 * y], s[5 * y + 1], s[5 * y + 2], s[5 * y + 3], s[5 * y + 4]];
                for x in 0..5 {
                    s[5 * y + x] = row[x] ^ (!row[(x + 1) % 5] & row[(x + 2) % 5]);
                }
            }
            s[0] ^= rc;
        }
    }
    const RATE: usize = 136;
    let mut s = [0u64; 25];
    let mut padded = data.to_vec();
    padded.push(0x01);
    while padded.len() % RATE != 0 {
        padded.push(0);
    }
    let end = padded.len() - 1;
    padded[end] |= 0x80;
    for block in padded.chunks(RATE) {
        for (i, w) in block.chunks(8).enumerate() {
            s[i] ^= u64::from_le_bytes(w.try_into().unwrap());
        }
        f(&mut s);
    }
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..i * 8 + 8].copy_from_slice(&s[i].to_le_bytes());
    }
    out
}

/// The name's node, as ENS works it out: from the right, hash(node so far + hash(label)).
pub fn namehash(name: &str) -> [u8; 32] {
    let mut node = [0u8; 32];
    for label in name.trim().to_lowercase().rsplit('.').filter(|l| !l.is_empty()) {
        node = keccak(&[node.as_slice(), keccak(label.as_bytes()).as_slice()].concat());
    }
    node
}

/// The call data for the resolver's `text(bytes32 node, string key)`.
fn call_data(name: &str, key: &str) -> String {
    let word = |n: usize| {
        let mut w = [0u8; 32];
        w[24..].copy_from_slice(&(n as u64).to_be_bytes());
        w
    };
    let mut d = keccak(b"text(bytes32,string)")[..4].to_vec();
    d.extend(namehash(name));
    d.extend(word(64));
    d.extend(word(key.len()));
    d.extend(key.as_bytes());
    d.resize(d.len() + (32 - key.len() % 32) % 32, 0);
    format!("0x{}", hex(&d))
}

/// Reads the one string an `eth_call` to `text` gives back.
fn answer(hex_data: &str) -> Result<String, String> {
    let h = hex_data.trim().trim_start_matches("0x");
    let bytes: Vec<u8> = (0..h.len() / 2).map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16)).collect::<Result<_, _>>().map_err(|_| "the chain's answer can't be read".to_string())?;
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let num = |at: usize| bytes.get(at..at + 32).filter(|w| w[..24].iter().all(|b| *b == 0)).map(|w| u64::from_be_bytes(w[24..].try_into().unwrap()) as usize).ok_or("the chain's answer can't be read".to_string());
    let at = num(0)?;
    let len = num(at)?;
    let text = bytes.get(at + 32..at + 32 + len).ok_or("the chain's answer can't be read")?;
    Ok(String::from_utf8_lossy(text).to_string())
}

/// The signing key saved on a .joy name: Some(key), or None when the name has no such
/// record. Err when the chain could not be asked. JOYFLOW_NAMES_RPC names another RPC
/// address ("off" = never ask); JOYFLOW_NAMES_RESOLVER another resolver.
pub fn key_of(name: &str) -> Result<Option<String>, String> {
    let rpc = std::env::var("JOYFLOW_NAMES_RPC").ok().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| RPC.into());
    if rpc.trim() == "off" {
        return Err("asking the chain is switched off (JOYFLOW_NAMES_RPC=off)".into());
    }
    let resolver = std::env::var("JOYFLOW_NAMES_RESOLVER").ok().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| RESOLVER.into());
    let ask = json!({"jsonrpc": "2.0", "id": 1, "method": "eth_call", "params": [{"to": resolver, "data": call_data(name, RECORD)}, "latest"]});
    let got: Value = crate::nodes::agent(&rpc, Duration::from_secs(15))?.post(&rpc).set("Content-Type", "application/json").send_string(&ask.to_string()).map_err(|e| format!("the .joy names could not be asked: {e}"))?.into_string().map_err(|e| e.to_string()).and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string())).map_err(|e| format!("the chain's answer can't be read: {e}"))?;
    if !got["error"].is_null() {
        return Err(format!("the .joy names could not be asked: {}", crate::expr::text(&got["error"]["message"])));
    }
    let said = answer(got["result"].as_str().ok_or("the chain gave no answer")?)?;
    Ok(Some(said.trim().to_string()).filter(|s| !s.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_hash_the_way_the_chain_does() {
        // Published values: Keccak-256 of nothing and of "abc", ENS's namehash of "eth" and "foo.eth", and the selector of text(bytes32,string).
        assert_eq!(hex(&keccak(b"")), "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470");
        assert_eq!(hex(&keccak(b"abc")), "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45");
        // Longer than one block.
        assert_eq!(hex(&keccak(&[b'a'; 200])).len(), 64);
        assert_eq!(hex(&namehash("eth")), "93cdeb708b7545dc668eb9280176169d1c33cfd8ed6f04690a0bcc88a93fc4ae");
        assert_eq!(hex(&namehash("foo.eth")), "de9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f");
        assert_eq!(namehash("Foo.ETH"), namehash("foo.eth"));
        let data = call_data("foo.eth", RECORD);
        assert!(data.starts_with("0x59d1d43cde9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f"));
        assert_eq!(data.len(), 2 + 8 + 64 * 4);
        assert!(data.ends_with(&format!("{:0<64}", hex(RECORD.as_bytes()))));
        // A string answer: offset, length, bytes.
        assert_eq!(answer("0x0000000000000000000000000000000000000000000000000000000000000020000000000000000000000000000000000000000000000000000000000000000361626300000000000000000000000000000000000000000000000000000000").unwrap(), "abc");
        assert_eq!(answer("0x").unwrap(), "");
        assert!(answer("0x00ff").is_err());
    }
}
