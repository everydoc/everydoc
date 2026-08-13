//! Search history persistence
//!
//! Saves the last 50 search keywords to `%APPDATA%/everydoc/search_history.json`
//! for the search box dropdown. Deduplicates, moves to front, keeps at most 50.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Max number of search history entries kept
pub const MAX_HISTORY: usize = 50;

#[derive(Serialize, Deserialize, Default)]
struct HistoryData {
    #[serde(default)]
    items: Vec<String>,
}

fn history_path() -> PathBuf {
    let mut path = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("everydoc");
    path.push("search_history.json");
    path
}

/// Load history from disk; returns empty list if file missing or parse fails.
pub fn load() -> Vec<String> {
    let path = history_path();
    match fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str::<HistoryData>(&s)
            .map(|d| d.items)
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Persist the current history list to disk.
pub fn save(items: &[String]) -> Result<(), String> {
    let path = history_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create directory: {}", e))?;
    }
    let data = HistoryData {
        items: items.to_vec(),
    };
    let content = serde_json::to_string_pretty(&data)
        .map_err(|e| format!("Failed to serialize: {}", e))?;
    fs::write(&path, content).map_err(|e| format!("Failed to write: {}", e))
}

/// Add a search history entry:
/// - ignore blank queries;
/// - if it exists, remove the old entry then insert at the front;
/// - truncate tail when exceeding `MAX_HISTORY`.
pub fn add(items: &mut Vec<String>, query: &str) {
    let q = query.trim();
    if q.is_empty() {
        return;
    }
    items.retain(|x| x != q);
    items.insert(0, q.to_string());
    if items.len() > MAX_HISTORY {
        items.truncate(MAX_HISTORY);
    }
}

/// Clear all history.
pub fn clear(items: &mut Vec<String>) {
    items.clear();
}
