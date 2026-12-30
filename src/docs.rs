//! Document search: finds the passages of your own files that best answer a question, so an
//! AI step can answer from them (the "retrieval" half of retrieval-augmented answers).
//!
//! Files are cut into passages and kept in an index under the data folder, updated only for
//! files that changed. Search is by words (BM25), and also by meaning when an embedding model
//! is at hand (Ollama's `nomic-embed-text`, or any OpenAI-style /v1/embeddings address).
//! Nothing leaves this computer unless the step is pointed at a model somewhere else.
use crate::expr::text;
use crate::nodes::{self, Ctx};
use crate::engine::Ports;
use crate::store;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KINDS: &[&str] = &["txt", "md", "markdown", "mdx", "rst", "org", "html", "htm", "csv", "tsv", "json", "jsonl", "yaml", "yml", "toml", "xml", "log", "tex", "ini", "rs", "ts", "tsx", "js", "jsx", "py", "go", "java", "kt", "c", "h", "cpp", "cs", "rb", "php", "sh", "ps1", "sql", "css", "srt", "vtt", "eml"];
const MOST_FILES: usize = 20_000;
const BIGGEST: u64 = 4 * 1024 * 1024;
const PASSAGE: usize = 900;

/// Short names for the places JoyCreate keeps documents.
pub fn place(name: &str) -> PathBuf {
    let n = name.trim();
    match n.to_lowercase().as_str() {
        "@offline-docs" | "offline docs" | "joycreate offline docs" => joycreate_app_data().join("offline-docs").join("content"),
        "@my-docs" | "my docs" | "joycreate docs" => {
            let docs = PathBuf::from(store::user_home()).join("Documents").join("JoyCreate Docs");
            if docs.exists() { docs } else { joycreate_app_data().join("offline-docs").join("my-docs") }
        }
        _ => nodes::path(n),
    }
}

/// The Electron JoyCreate's own data folder (%APPDATA%\JoyCreate), where Offline Docs live.
fn joycreate_app_data() -> PathBuf {
    if let Some(d) = std::env::var_os("JOYFLOW_JOYCREATE_APP").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("APPDATA").filter(|d| !d.is_empty()) {
            return PathBuf::from(d).join("JoyCreate");
        }
    }
    // JOYFLOW_HOME is <JoyCreate data>/joyflow when JoyCreate started Joy Flow.
    if let Some(parent) = std::env::var_os("JOYFLOW_HOME").map(PathBuf::from).and_then(|h| h.parent().map(Path::to_path_buf)) {
        if parent.join("offline-docs").exists() {
            return parent;
        }
    }
    PathBuf::from(store::user_home()).join(".config").join("JoyCreate")
}

fn files(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > 12 || out.len() >= MOST_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        if p.is_dir() {
            files(&p, out, depth + 1);
        } else if p.extension().map(|x| KINDS.contains(&x.to_string_lossy().to_lowercase().as_str())).unwrap_or(false) {
            out.push(p);
        }
        if out.len() >= MOST_FILES {
            return;
        }
    }
}

/// Plain text of a file (web pages lose their tags).
fn file_text(p: &Path) -> Option<String> {
    let bytes = std::fs::read(p).ok()?;
    let t = String::from_utf8_lossy(&bytes).to_string();
    let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    Some(if ext == "html" || ext == "htm" { crate::apps::html_text(&t) } else { t })
}

/// Cuts text into passages of about PASSAGE characters, at paragraph or line ends where it can.
pub fn passages(t: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for para in t.split("\n\n") {
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        if cur.len() + para.len() > PASSAGE && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if para.len() > PASSAGE * 2 {
            // A long block: cut it at line ends, else at spaces.
            let mut piece = String::new();
            for word in para.split_inclusive(['\n', ' ']) {
                if piece.len() + word.len() > PASSAGE && !piece.is_empty() {
                    out.push(std::mem::take(&mut piece).trim().to_string());
                }
                piece.push_str(word);
            }
            if !piece.trim().is_empty() {
                cur = piece.trim().to_string();
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push_str("\n\n");
        }
        cur.push_str(para);
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

pub fn words(t: &str) -> Vec<String> {
    t.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 1).map(|w| w.to_lowercase()).filter(|w| !STOP.contains(&w.as_str())).collect()
}

const STOP: &[&str] = &["the", "and", "for", "are", "but", "not", "you", "all", "any", "can", "had", "her", "was", "one", "our", "out", "has", "his", "how", "its", "may", "who", "did", "get", "him", "let", "she", "too", "use", "that", "with", "have", "this", "will", "your", "from", "they", "been", "were", "what", "when", "which", "their", "there", "would", "about", "into", "than", "then", "them", "these", "some", "does", "is", "it", "of", "to", "in", "on", "at", "by", "or", "an", "as", "be", "do", "if", "so", "we", "my", "me", "no", "up"];

fn index_file(folder: &Path) -> PathBuf {
    let id = crate::expr::hex(&ring::digest::digest(&ring::digest::SHA256, folder.to_string_lossy().as_bytes()).as_ref()[..8]);
    store::home().join("doc-index").join(format!("{id}.json"))
}

/// Brings a folder's index up to date and gives its passages (file, text, embedding if any).
fn refresh(folder: &Path, embed: Option<&Embedder>) -> Result<Vec<Value>, String> {
    if !folder.exists() {
        return Err(format!("the folder {} isn't there", folder.display()));
    }
    let file = index_file(folder);
    let old = store::read_json(&file).unwrap_or_else(|| json!({}));
    let mut list = Vec::new();
    files(folder, &mut list, 0);
    let mut next = serde_json::Map::new();
    let mut changed = false;
    let model = embed.map(|e| e.model.clone()).unwrap_or_default();
    for p in &list {
        let key = p.to_string_lossy().to_string();
        let meta = match std::fs::metadata(p) {
            Ok(m) if m.len() <= BIGGEST => m,
            _ => continue,
        };
        let stamp = format!("{}:{}", meta.len(), meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0));
        let was = &old["files"][&key];
        let mut entry = if was["stamp"] == stamp.as_str() { was.clone() } else {
            changed = true;
            let Some(t) = file_text(p) else { continue };
            json!({"stamp": stamp, "passages": passages(&t).into_iter().map(|t| json!({"text": t})).collect::<Vec<_>>()})
        };
        if let Some(e) = embed {
            if entry["model"] != model.as_str() || entry["passages"].as_array().map(|a| a.iter().any(|x| x["v"].is_null())).unwrap_or(false) {
                let texts: Vec<String> = entry["passages"].as_array().into_iter().flatten().map(|x| text(&x["text"])).collect();
                let vecs = e.embed(&texts)?;
                for (x, v) in entry["passages"].as_array_mut().into_iter().flatten().zip(vecs) {
                    x["v"] = json!(v);
                }
                entry["model"] = json!(model);
                changed = true;
            }
        }
        next.insert(key, entry);
    }
    if next.len() != old["files"].as_object().map(|o| o.len()).unwrap_or(0) {
        changed = true;
    }
    let out: Vec<Value> = next.iter().flat_map(|(f, e)| e["passages"].as_array().cloned().unwrap_or_default().into_iter().map(move |mut x| { x["file"] = json!(f); x })).collect();
    if changed {
        store::write_json(&file, &json!({"folder": folder.to_string_lossy(), "files": next}))?;
    }
    Ok(out)
}

/// An embedding model at an OpenAI-style /v1/embeddings address.
pub struct Embedder {
    pub url: String,
    pub model: String,
    pub cred: Option<crate::creds::Auth>,
}

impl Embedder {
    pub fn new(chat_url: &str, model: &str, cred: Option<crate::creds::Auth>) -> Embedder {
        let base = chat_url.trim_end_matches("/chat/completions");
        Embedder { url: format!("{base}/embeddings"), model: if model.trim().is_empty() { "nomic-embed-text".into() } else { model.trim().into() }, cred }
    }
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let mut out = Vec::new();
        for chunk in texts.chunks(32) {
            let body = json!({"model": self.model, "input": chunk});
            let req = nodes::sign(nodes::agent(&self.url, Duration::from_secs(300))?.post(&self.url).set("Content-Type", "application/json"), &self.cred);
            let v: Value = match req.send_string(&body.to_string()) {
                Ok(r) => serde_json::from_str(&r.into_string().map_err(|e| e.to_string())?).map_err(|e| format!("the embedding answer can't be read: {e}"))?,
                Err(ureq::Error::Status(code, r)) => return Err(format!("the embedding model '{}' answered {code}: {} (with Ollama: ollama pull {})", self.model, r.into_string().unwrap_or_default().chars().take(200).collect::<String>(), self.model)),
                Err(e) => return Err(format!("can't reach the embedding model at {}: {e}", self.url)),
            };
            let mut got: Vec<(usize, Vec<f32>)> = v["data"].as_array().into_iter().flatten().enumerate().map(|(i, d)| (d["index"].as_u64().map(|x| x as usize).unwrap_or(i), d["embedding"].as_array().into_iter().flatten().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())).collect();
            got.sort_by_key(|g| g.0);
            if got.len() != chunk.len() {
                return Err("the embedding model gave back the wrong number of answers".into());
            }
            out.extend(got.into_iter().map(|g| g.1));
        }
        Ok(out)
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let (mut d, mut na, mut nb) = (0f64, 0f64, 0f64);
    for (x, y) in a.iter().zip(b) {
        d += (*x as f64) * (*y as f64);
        na += (*x as f64).powi(2);
        nb += (*y as f64).powi(2);
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { d / (na.sqrt() * nb.sqrt()) }
}

/// Ranks passages for a question: BM25 on words, blended with meaning when vectors are there.
pub fn rank(passages: &[Value], question: &str, query_vec: Option<&[f32]>, most: usize) -> Vec<Value> {
    let q = words(question);
    let docs: Vec<Vec<String>> = passages.iter().map(|p| words(&text(&p["text"]))).collect();
    let n = docs.len().max(1) as f64;
    let avg = docs.iter().map(|d| d.len()).sum::<usize>() as f64 / n;
    let mut df: HashMap<&str, usize> = HashMap::new();
    for d in &docs {
        let mut seen: Vec<&str> = d.iter().map(|w| w.as_str()).collect();
        seen.sort();
        seen.dedup();
        for w in seen {
            *df.entry(w).or_default() += 1;
        }
    }
    let (k1, b) = (1.2, 0.75);
    let bm: Vec<f64> = docs.iter().map(|d| {
        let mut s = 0.0;
        for w in &q {
            let f = d.iter().filter(|x| *x == w).count() as f64;
            if f == 0.0 { continue; }
            let dfw = *df.get(w.as_str()).unwrap_or(&0) as f64;
            let idf = ((n - dfw + 0.5) / (dfw + 0.5) + 1.0).ln();
            s += idf * f * (k1 + 1.0) / (f + k1 * (1.0 - b + b * d.len() as f64 / avg.max(1.0)));
        }
        s
    }).collect();
    let top = bm.iter().cloned().fold(0.0, f64::max);
    let mut scored: Vec<(f64, usize)> = (0..passages.len()).map(|i| {
        let words_part = if top > 0.0 { bm[i] / top } else { 0.0 };
        let meaning = query_vec.and_then(|qv| passages[i]["v"].as_array().map(|v| cosine(qv, &v.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect::<Vec<_>>())));
        (match meaning { Some(m) => 0.35 * words_part + 0.65 * m, None => words_part }, i)
    }).filter(|(s, _)| *s > 0.0).collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().take(most).map(|(s, i)| {
        let f = text(&passages[i]["file"]);
        json!({"file": f, "name": Path::new(&f).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default(), "text": passages[i]["text"], "score": (s * 1000.0).round() / 1000.0})
    }).collect()
}

/// Searches folders (or JoyCreate's document places) for a question.
pub fn search(folders: &[String], question: &str, most: usize, embed: Option<&Embedder>) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    for f in folders {
        all.extend(refresh(&place(f), embed)?);
    }
    let qv = match embed {
        Some(e) => e.embed(&[question.to_string()])?.into_iter().next(),
        None => None,
    };
    Ok(rank(&all, question, qv.as_deref(), most))
}

pub fn folders_of(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(text).collect::<Vec<_>>(),
        o => text(o).lines().map(String::from).collect(),
    }.into_iter().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// The "Search documents" step.
pub fn run(c: &mut Ctx) -> Result<Ports, String> {
    let cred = c.ai_credential()?;
    let folders = folders_of(&c.raw("folders"));
    if folders.is_empty() {
        return Err("name at least one folder to search (or @offline-docs for JoyCreate's Offline Docs)".into());
    }
    for f in &folders {
        crate::perms::file(c.exec, &place(f).to_string_lossy(), false)?;
    }
    let mut out = Vec::new();
    for i in 0..c.items().len() {
        let question = c.text("query", i)?;
        let most = (c.num("most", i)? as usize).clamp(1, 50);
        let url = nodes::chat_url(&c.text("url", i)?, &cred);
        let embed = if c.flag("by_meaning", i)? { Some(Embedder::new(&url, &c.text("embed_model", i)?, cred.clone())) } else { None };
        let found = search(&folders, &question, most, embed.as_ref())?;
        let mut item = match &c.items()[i] { Value::Object(_) => c.items()[i].clone(), o => json!({"value": o}) };
        let into = c.text("into", i)?;
        let into = if into.trim().is_empty() { "found" } else { into.trim() };
        if c.flag("answer", i)? {
            crate::perms::ai(c.exec)?;
            let context = found.iter().enumerate().map(|(n, f)| format!("[{}] ({})\n{}", n + 1, text(&f["name"]), text(&f["text"]))).collect::<Vec<_>>().join("\n\n");
            let q = nodes::Chat { url: url.clone(), model: c.text("model", i)?, system: "Answer the question from the passages below only. Name the passages you used like [1]. If they don't hold the answer, say you don't know.\n\n".to_string() + &context, prompt: question.clone(), json: false, max_tokens: c.num("max_tokens", i)? as u64, temperature: 0.1, timeout: c.num("timeout", i)?, history: Vec::new() };
            let (answer, info) = nodes::chat_in(&c.exec.ai, &q, &cred)?;
            crate::expr::set_path(&mut item, "answer", json!(answer));
            item["ai"] = info;
        }
        crate::expr::set_path(&mut item, into, Value::Array(found));
        out.push(item);
    }
    Ok(vec![("main".to_string(), out)])
}
