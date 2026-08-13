//! Preview cache: write indexed full text to a .txt and open it in Notepad.
//!
//! Cache path: `%LOCALAPPDATA%\Temp\EveryDoc\preview\{hash}-{orig-name}[<suffix>].txt`
//!   where <suffix> is the localized `preview_suffix` (e.g. "preview").
//! Hash input: file full path + modified time (sec) + current time (ns)
//!   - Current time (ns) ensures a fresh file each preview, so an
//!     externally edited old .txt is never reused (keeps content accurate)
//! Auto-recycle: preview files older than 7 days are deleted

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use crate::i18n;
use crate::init::{DriveAvailability, DriveState};

/// Preview cache root: `%LOCALAPPDATA%\Temp\EveryDoc\preview\`
fn preview_dir() -> Option<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").ok()?;
    Some(PathBuf::from(local).join("Temp").join("EveryDoc").join("preview"))
}

/// Hash full path + modified (sec) + current time (ns)
/// Current time (ns) yields a different hash each preview, avoiding hits on
/// externally edited old cache files.
fn preview_hash(full_path: &str, modified_secs: u64, now_nanos: u128) -> u64 {
    let mut hasher = DefaultHasher::new();
    full_path.hash(&mut hasher);
    modified_secs.hash(&mut hasher);
    now_nanos.hash(&mut hasher);
    hasher.finish()
}

/// Filesystem modified time in seconds; 0 on failure
fn file_modified_secs(full_path: &str) -> u64 {
    std::fs::metadata(full_path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Current time in nanoseconds (since Unix epoch)
fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Extract filename (with extension); truncate if too long for the 255-char
/// Windows limit. Falls back to a truncated full path on failure.
fn extract_file_name(full_path: &str) -> String {
    // hash(16)+"-"(1)+"[suffix].txt" (~10-20) = ~40 chars; leave 200 for name + "…"
    const MAX_FN_LEN: usize = 200;
    let raw = Path::new(full_path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| full_path.chars().take(64).collect());
    if raw.chars().count() > MAX_FN_LEN {
        let truncated: String = raw.chars().take(MAX_FN_LEN).collect();
        format!("{}…", truncated)
    } else {
        raw
    }
}

/// Split drive and relative path: `C:\Users\...` -> `('C', "\\Users\\...")`
fn parse_path(full_path: &str) -> Result<(char, &str), String> {
    if full_path.len() < 3 || full_path.as_bytes().get(1) != Some(&b':') {
        return Err(i18n::lang().t("preview_invalid_path"));
    }
    let drive_char = full_path.chars().next().unwrap().to_ascii_uppercase();
    Ok((drive_char, &full_path[2..]))
}

/// Entry point: open file preview.
/// Always generates a fresh .txt (hash includes current ns), so externally
/// edited cache can't affect accuracy.
/// Returns `Err(String)` for a user-visible error (shown in UI dialog)
pub fn show_preview(state: &Arc<RwLock<Vec<Arc<DriveState>>>>, full_path: &str) -> Result<(), String> {
    let (drive_char, relative_path) = parse_path(full_path)?;

    // Find matching drive
    let ds = state
        .read()
        .unwrap()
        .iter()
        .find(|d| d.drive == drive_char)
        .cloned()
        .ok_or_else(|| {
            let d = drive_char.to_string();
            i18n::lang().tr("preview_no_index", &[d.as_str()])
        })?;

    // Check drive availability
    match ds.check_available() {
        DriveAvailability::Available => {}
        DriveAvailability::Invalidated => {
            let d = drive_char.to_string();
            return Err(i18n::lang().tr("preview_perm_fail", &[d.as_str()]));
        }
        DriveAvailability::NowUnavailable(d) => {
            let ds = d.to_string();
            return Err(i18n::lang().tr("preview_unavailable", &[ds.as_str()]));
        }
    }

    // Compute hash (incl. current ns) to locate the preview file
    let modified_secs = file_modified_secs(full_path);
    let now_ns = now_nanos();
    let hash = preview_hash(full_path, modified_secs, now_ns);
    let file_name = extract_file_name(full_path);
    let dir = preview_dir().ok_or_else(|| i18n::lang().t("preview_no_localappdata"))?;

    // Ensure dir exists
    std::fs::create_dir_all(&dir).map_err(|e| {
        let d = dir.display().to_string();
        i18n::lang().tr("preview_create_dir", &[d.as_str(), e.to_string().as_str()])
    })?;

    // Filename: {hash}-{orig-name}[<localized suffix>].txt
    // Hash prefix ensures uniqueness; orig name shows in Notepad title;
    // the localized [suffix] marks it as a preview snapshot.
    let suffix = i18n::lang().t("preview_suffix");
    let preview_path = dir.join(format!("{:016x}-{}[{}].txt", hash, file_name, suffix));

    // Read content from index (regenerate each time, no old cache)
    let indexer = ds.indexer.lock().unwrap_or_else(|e| e.into_inner());
    let (title, content) = indexer
        .get_content_by_path(relative_path)
        .ok_or_else(|| i18n::lang().t("preview_empty"))?;

    // Write .txt: title as first line + blank + body
    let text = if content.is_empty() {
        format!("{}\n\n{}", title, i18n::lang().t("preview_no_content"))
    } else {
        format!("{}\n\n{}", title, content)
    };

    std::fs::write(&preview_path, &text)
        .map_err(|e| i18n::lang().tr("preview_write_fail", &[e.to_string().as_str()]))?;

    open_in_notepad(&preview_path)
}

/// Open file in Notepad (non-blocking spawn)
fn open_in_notepad(path: &Path) -> Result<(), String> {
    std::process::Command::new("notepad.exe")
        .arg(path)
        .spawn()
        .map_err(|e| i18n::lang().tr("preview_notepad_fail", &[e.to_string().as_str()]))?;
    Ok(())
}

/// True if a file name is one of our preview snapshots in **any** bundled
/// language (the suffix is localized, so match every pack's `preview_suffix`).
fn is_preview_file_name(name: &str) -> bool {
    for suffix in i18n::Lang::all_lang_values("preview_suffix") {
        if name.ends_with(&format!("[{}].txt", suffix)) {
            return true;
        }
    }
    false
}

/// Clean preview cache older than 7 days.
/// Only deletes files ending in `[<localized suffix>].txt`, never user files.
pub fn cleanup_preview_cache() {
    let dir = match preview_dir() {
        Some(d) => d,
        None => return,
    };
    if !dir.exists() {
        return;
    }

    let now = SystemTime::now();
    let one_week = Duration::from_secs(7 * 24 * 3600);

    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return,
    };

    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();

        // Only clean preview files (any language suffix) to avoid deleting others
        let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !is_preview_file_name(file_name) {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Use creation time; fall back to modified time on failure
        let file_time = metadata.created().or_else(|_| metadata.modified()).ok();
        if let Some(t) = file_time {
            if let Ok(age) = now.duration_since(t) {
                if age > one_week {
                    if std::fs::remove_file(&path).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
    }

    if removed > 0 {
        println!("[preview] Cleaned up {} expired preview files (>7 days)", removed);
    }
}
