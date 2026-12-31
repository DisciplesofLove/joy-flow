//! Workflows kept in a folder of your own, one readable file each, and saved into its Git
//! history when the folder is a Git folder. Set the variable `git_folder` to switch it on.
//! Joy Flow only ever writes and commits its own files there, and never pushes.

use crate::expr::text;
use crate::store;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn folder() -> Option<PathBuf> {
    let named = text(&store::variables()["git_folder"]);
    let named = named.trim();
    if named.is_empty() || named == "null" {
        return None;
    }
    Some(match named.strip_prefix("~/") {
        Some(rest) => PathBuf::from(store::user_home()).join(rest),
        None => PathBuf::from(named),
    })
}

fn slug(name: &str) -> String {
    let s: String = name.trim().chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { "workflow".into() } else { s.chars().take(60).collect() }
}

/// The files in the folder that belong to this workflow (its id closes their names).
fn files_of(dir: &Path, id: &str) -> Vec<PathBuf> {
    let end = format!("--{id}.json");
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().map(|n| n.to_string_lossy().ends_with(&end)).unwrap_or(false)).collect()
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null()).output().map_err(|e| format!("git could not be run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Commits just these paths, with the words given. Nothing else in the folder is touched.
fn commit(dir: &Path, paths: &[PathBuf], words: &str) {
    if !dir.join(".git").exists() || paths.is_empty() {
        return;
    }
    let names: Vec<String> = paths.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).collect();
    let mut add = vec!["add", "-A", "--"];
    add.extend(names.iter().map(String::as_str));
    if let Err(e) = git(dir, &add) {
        return eprintln!("joyflow: the Git folder did not take the change: {e}");
    }
    // A folder whose Git has no name set still gets its history, under Joy Flow's name.
    let named = git(dir, &["config", "user.name"]).map(|n| !n.is_empty()).unwrap_or(false);
    let mut args: Vec<&str> = if named { vec![] } else { vec!["-c", "user.name=Joy Flow", "-c", "user.email=joyflow@localhost"] };
    args.extend(["commit", "-q", "--no-gpg-sign", "-m", words, "--"]);
    args.extend(names.iter().map(String::as_str));
    if let Err(e) = git(dir, &args) {
        if !e.is_empty() && !e.contains("nothing to commit") && !e.contains("no changes added") {
            eprintln!("joyflow: the change was not saved into Git's history: {e}");
        }
    }
}

/// A workflow was saved: its file in the folder is written again if it differs.
pub fn saved(w: &Value) {
    let Some(dir) = folder() else { return };
    let id = text(&w["id"]);
    if !store::safe_id(&id) {
        return;
    }
    // When it was saved changes every time and says nothing; it is left out so the history
    // only shows real changes.
    let mut copy = w.clone();
    if let Some(o) = copy.as_object_mut() {
        o.remove("updated");
    }
    let words = serde_json::to_string_pretty(&copy).unwrap_or_default() + "\n";
    let to = dir.join(format!("{}--{id}.json", slug(&text(&w["name"]))));
    let old: Vec<PathBuf> = files_of(&dir, &id).into_iter().filter(|p| *p != to).collect();
    if old.is_empty() && std::fs::read_to_string(&to).map(|t| t == words).unwrap_or(false) {
        return;
    }
    if let Err(e) = store::write_whole(&to, words.as_bytes()) {
        return eprintln!("joyflow: {} could not be written: {e}", to.display());
    }
    // A renamed workflow leaves its old file's name behind.
    for p in &old {
        let _ = std::fs::remove_file(p);
    }
    let mut paths = old;
    paths.push(to);
    commit(&dir, &paths, &format!("Joy Flow: saved '{}'", text(&w["name"])));
}

/// A workflow was deleted: its file leaves the folder too (Git's history still has it).
pub fn removed(id: &str, name: &str) {
    let Some(dir) = folder() else { return };
    let gone = files_of(&dir, id);
    for p in &gone {
        let _ = std::fs::remove_file(p);
    }
    commit(&dir, &gone, &format!("Joy Flow: deleted '{name}'"));
}
