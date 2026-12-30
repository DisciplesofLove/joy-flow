//! Tables: rows a workflow keeps between runs, without a database to set up.
//! One table is one plain file, `tables/NAME.json`:
//! `{name, columns: [..], next_id, rows: [{id, created, updated, ...fields}]}`.
//! Every row has a number `id` of its own that is never used twice.

use crate::{clock, expr, store};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Mutex;

/// Most rows in one table: it is one file read whole, not a database.
pub const MAX_ROWS: usize = 100_000;

static LOCK: Mutex<()> = Mutex::new(());

/// The fields Joy Flow keeps on every row itself.
const OWN: [&str; 3] = ["id", "created", "updated"];

/// A table's name as its file name: letters and digits kept, the rest a dash.
fn slug(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 60 {
        return Err("A table needs a name of 1 to 60 letters.".into());
    }
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect();
    if s.chars().all(|c| c == '-') {
        return Err(format!("'{name}' can't be a table's name: use letters or digits."));
    }
    Ok(s)
}

fn file(name: &str) -> Result<PathBuf, String> {
    Ok(store::home().join("tables").join(format!("{}.json", slug(name)?)))
}

fn load(name: &str) -> Result<Option<Value>, String> {
    Ok(store::read_json(&file(name)?).filter(|t| t["rows"].is_array()))
}

fn load_or_new(name: &str) -> Result<Value, String> {
    Ok(load(name)?.unwrap_or_else(|| json!({"name": name.trim(), "columns": [], "next_id": 1, "rows": [], "created": clock::iso(clock::now_ms())})))
}

fn save(name: &str, t: &mut Value) -> Result<(), String> {
    t["updated"] = json!(clock::iso(clock::now_ms()));
    store::write_whole(&file(name)?, t.to_string().as_bytes())
}

/// Which rows a step or a call means.
pub enum Which<'a> {
    All,
    Id(u64),
    /// The rows whose column holds this value (5 and "5" are the same; letters' case counts).
    Field(&'a str, &'a Value),
}

fn hit(row: &Value, which: &Which) -> bool {
    match which {
        Which::All => true,
        Which::Id(id) => row["id"].as_u64() == Some(*id),
        Which::Field(f, v) if *f == "id" => expr::text(&row["id"]) == expr::text(v).trim(),
        Which::Field(f, v) => !row[*f].is_null() && expr::text(&row[*f]) == expr::text(v),
    }
}

/// Puts `fields` on a row and notes any column the table has not seen.
fn put(t: &mut Value, at: usize, fields: &Map<String, Value>) {
    for (k, v) in fields.iter().filter(|(k, _)| !OWN.contains(&k.as_str()) && !k.trim().is_empty()) {
        t["rows"][at][k.as_str()] = v.clone();
        let cols = t["columns"].as_array_mut().unwrap();
        if !cols.iter().any(|c| c == k.as_str()) {
            cols.push(json!(k));
        }
    }
}

fn fresh(t: &mut Value, fields: &Map<String, Value>) -> Result<Value, String> {
    if !t["columns"].is_array() {
        t["columns"] = json!([]);
    }
    let rows = t["rows"].as_array().map(|r| r.len()).unwrap_or(0);
    if rows >= MAX_ROWS {
        return Err(format!("The table '{}' is full ({MAX_ROWS} rows). Remove rows, or use a database for this much.", expr::text(&t["name"])));
    }
    let id = t["next_id"].as_u64().unwrap_or(1).max(1);
    t["next_id"] = json!(id + 1);
    let now = clock::iso(clock::now_ms());
    t["rows"].as_array_mut().unwrap().push(json!({"id": id, "created": now, "updated": now}));
    put(t, rows, fields);
    Ok(t["rows"][rows].clone())
}

/// Every table: name, how many rows, its columns, when it last changed.
pub fn list() -> Value {
    let mut out: Vec<Value> = std::fs::read_dir(store::home().join("tables"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| store::read_json(&e.path()))
        .filter(|t| t["rows"].is_array())
        .map(|t| json!({"name": t["name"], "rows": t["rows"].as_array().map(|r| r.len()).unwrap_or(0), "columns": t["columns"], "updated": t["updated"]}))
        .collect();
    out.sort_by_key(|t| expr::text(&t["name"]).to_lowercase());
    Value::Array(out)
}

/// A new, empty table with these columns. An existing one only gains the columns it lacks.
pub fn create(name: &str, columns: &[String]) -> Result<Value, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = load_or_new(name)?;
    for c in columns.iter().map(|c| c.trim()).filter(|c| !c.is_empty() && !OWN.contains(c)) {
        let cols = t["columns"].as_array_mut().ok_or("the table's file is damaged")?;
        if !cols.iter().any(|x| x == c) {
            cols.push(json!(c));
        }
    }
    save(name, &mut t)?;
    Ok(json!({"name": t["name"], "columns": t["columns"], "rows": t["rows"].as_array().map(|r| r.len()).unwrap_or(0)}))
}

/// Deletes a table and all its rows.
pub fn drop(name: &str) -> Result<bool, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(std::fs::remove_file(file(name)?).is_ok())
}

/// The table with at most `limit` of the rows that match, newest first when `newest`.
pub fn read(name: &str, which: &Which, limit: usize, newest: bool) -> Result<Option<Value>, String> {
    let Some(mut t) = load(name)? else { return Ok(None) };
    let all = t["rows"].take();
    let mut rows: Vec<Value> = all.as_array().into_iter().flatten().filter(|r| hit(r, which)).cloned().collect();
    let total = rows.len();
    if newest {
        rows.reverse();
    }
    rows.truncate(limit);
    t["rows"] = Value::Array(rows);
    t["matching"] = json!(total);
    Ok(Some(t))
}

/// The rows that match (a table that does not exist has none).
pub fn find(name: &str, which: &Which, limit: usize) -> Result<Vec<Value>, String> {
    Ok(read(name, which, limit, false)?.and_then(|mut t| t["rows"].take().as_array().cloned()).unwrap_or_default())
}

pub fn count(name: &str, which: &Which) -> Result<usize, String> {
    Ok(load(name)?.map(|t| t["rows"].as_array().into_iter().flatten().filter(|r| hit(r, which)).count()).unwrap_or(0))
}

/// Adds a row; the table is made if it is not there yet. Returns the row with its id.
pub fn add(name: &str, fields: &Map<String, Value>) -> Result<Value, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = load_or_new(name)?;
    let row = fresh(&mut t, fields)?;
    save(name, &mut t)?;
    Ok(row)
}

/// Changes the rows that match. With `or_add`, a row is added when none matches (and the
/// column that was looked at gets the value looked for). Returns the rows as they are now.
pub fn change(name: &str, which: &Which, fields: &Map<String, Value>, or_add: bool) -> Result<Vec<Value>, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = load_or_new(name)?;
    let at: Vec<usize> = t["rows"].as_array().into_iter().flatten().enumerate().filter(|(_, r)| hit(r, which)).map(|(i, _)| i).collect();
    let mut out = Vec::new();
    if at.is_empty() {
        if !or_add {
            return Ok(out);
        }
        let mut with = fields.clone();
        if let Which::Field(f, v) = which {
            if *f != "id" && !with.contains_key(*f) {
                with.insert(f.to_string(), (*v).clone());
            }
        }
        out.push(fresh(&mut t, &with)?);
    } else {
        let now = clock::iso(clock::now_ms());
        for i in at {
            put(&mut t, i, fields);
            t["rows"][i]["updated"] = json!(now);
            out.push(t["rows"][i].clone());
        }
    }
    save(name, &mut t)?;
    Ok(out)
}

/// Removes the rows that match; returns how many went.
pub fn remove(name: &str, which: &Which) -> Result<usize, String> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut t) = load(name)? else { return Ok(0) };
    let rows = t["rows"].as_array_mut().unwrap();
    let before = rows.len();
    rows.retain(|r| !hit(r, which));
    let gone = before - rows.len();
    if gone > 0 {
        save(name, &mut t)?;
    }
    Ok(gone)
}

/// The table as CSV text: a line of column names, then a line a row.
pub fn csv(name: &str) -> Result<Option<String>, String> {
    let Some(t) = load(name)? else { return Ok(None) };
    let mut cols: Vec<String> = vec!["id".into()];
    cols.extend(t["columns"].as_array().into_iter().flatten().map(expr::text));
    cols.extend(["created".to_string(), "updated".to_string()]);
    let cell = |s: String| if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s };
    let mut out = cols.iter().map(|c| cell(c.clone())).collect::<Vec<_>>().join(",") + "\n";
    for r in t["rows"].as_array().into_iter().flatten() {
        out += &(cols.iter().map(|c| cell(if r[c.as_str()].is_null() { String::new() } else { expr::text(&r[c.as_str()]) })).collect::<Vec<_>>().join(",") + "\n");
    }
    Ok(Some(out))
}
