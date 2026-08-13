use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use slint::{Model, ModelRc, SharedString, VecModel};

use crate::config;
use crate::i18n;
use crate::indexer::SearchResult;
use crate::init::DriveState;
use crate::scanner::list_available_drives;
use crate::utils::{calculate_time_range, normalize_date_input, parse_date_to_filetime};
use crate::{FileRow, MainWindow, SnippetData};

/// Cross-thread sync state
pub struct SyncState {
    pub sync_running: bool,
    pub init_done: bool,
}

/// Cached results (fast re-sort)
pub struct CachedResults {
    pub results: Vec<(
        String,           // title
        Vec<SnippetData>, // name segs
        String,           // path
        Vec<SnippetData>, // path segs
        String,           // modified
        String,           // size
        Vec<SnippetData>, // snippet segs
        u64,              // modified ts
        u64,              // size bytes
    )>,
    pub search_elapsed: f64,  // ms
    pub search_query: String, // keyword
}

pub fn sort_search_results(
    results: &mut [(char, SearchResult)],
    sort_index: usize,
    order_index: usize,
) {
    let ascending = order_index == 1;

    results.sort_by(|(drive_a, a), (drive_b, b)| {
        let primary = match sort_index {
            1 => {
                // By name
                let a_key = a.title.to_lowercase();
                let b_key = b.title.to_lowercase();
                a_key.cmp(&b_key)
            }
            2 => {
                // By path
                a.relative_path.to_lowercase().cmp(&b.relative_path.to_lowercase())
            }
            3 => {
                // By time
                a.modified.cmp(&b.modified)
            }
            4 => {
                // By size
                a.size.cmp(&b.size)
            }
            _ => {
                // By relevance
                a.score
                    .partial_cmp(&b.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }
        };

        let order = if ascending {
            primary
        } else {
            primary.reverse()
        };
        order
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| drive_a.cmp(drive_b))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
}

/// Open index storage per drive
///
/// Returns `Vec<Arc<DriveState>>`: each drive has its own Arc, no global lock;
/// only the target drive's db/indexer is locked during writes.
pub fn open_all_drives() -> Vec<Arc<DriveState>> {
    let drives = list_available_drives();
    println!("[startup] detected {} available drives: {:?}", drives.len(), drives);

    let mut states = Vec::new();
    for &drive in &drives {
        match DriveState::open(drive) {
            Ok(ds) => {
                println!("  [{}] ok: .everydoc_index ready", drive);
                states.push(Arc::new(ds));
            }
            Err(e) => {
                println!("  [{}] skip: {}", drive, e);
            }
        }
    }
    states
}

/// Refresh drive dropdown when drive list changes (runtime plug/unplug).
pub fn refresh_drive_options_if_changed(
    app: &MainWindow,
    state: &Arc<RwLock<Vec<Arc<DriveState>>>>,
) {
    let state_snapshot = state.read().unwrap();

    // Build new drive options
    let mut new_drive_opts = vec![i18n::lang().t("drive_all")];
    for d in state_snapshot.iter() {
        new_drive_opts.push(format!("{}:", d.drive));
    }

    // Skip if unchanged
    let current: Vec<String> = app
        .get_drive_options()
        .iter()
        .map(|s| s.to_string())
        .collect();
    if current == new_drive_opts {
        return;
    }

    // Update drive_options
    app.set_drive_options(ModelRc::from(Rc::new(VecModel::from(
        new_drive_opts
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))));

    // Update directory_options (incl. custom dirs)
    let user_config = config::UserConfig::load();
    let mut dir_opts = vec![i18n::lang().t("drive_all")];
    for d in state_snapshot.iter() {
        dir_opts.push(format!("{}:", d.drive));
    }
    for custom_dir in &user_config.custom_directories {
        dir_opts.push(custom_dir.clone());
    }
    dir_opts.push(i18n::lang().t("custom_dir"));
    app.set_directory_options(ModelRc::from(Rc::new(VecModel::from(
        dir_opts
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))));

    println!(
        "[UI] drive options refreshed: {:?}",
        state_snapshot.iter().map(|d| d.drive).collect::<Vec<_>>()
    );
}

/// Apply time + directory filters to cached results
pub fn apply_filters_to_results(app: &MainWindow, cached_results: &Arc<Mutex<CachedResults>>) {
    let selected_dir = app.get_selected_directory();
    let time_preset = app.get_selected_time_preset();
    let date_start = app.get_date_start().to_string();
    let date_end = app.get_date_end().to_string();
    let sort_index = app.get_selected_sort() as usize;
    let order_index = app.get_selected_order() as usize;

    let cache = cached_results.lock().unwrap();
    let elapsed_ms = cache.search_elapsed;
    let query_str = cache.search_query.clone();

    // Defensive: with no active query there must be nothing to filter.
    // Otherwise switching drive/dir/time filters would resurrect stale
    // results from a previously cleared search.
    if query_str.trim().is_empty() {
        let empty: Vec<FileRow> = Vec::new();
        app.set_results(ModelRc::from(Rc::new(VecModel::from(empty))));
        return;
    }

    let ui_start = Instant::now();

    // 1. Time range
    let (time_filter, date_error) = if time_preset == 5 {
        // Custom date
        let has_start = !date_start.trim().is_empty();
        let has_end = !date_end.trim().is_empty();

        if !has_start && !has_end {
            (None, None) // both empty -> no filter
        } else {
            let start_time = if has_start {
                match normalize_date_input(&date_start) {
                    Some((start_str, _)) => parse_date_to_filetime(&start_str),
                    None => None,
                }
            } else {
                Some(0) // no start -> earliest
            };

            let end_time = if has_end {
                match normalize_date_input(&date_end) {
                    Some((_, end_str)) => {
                        // End date: last moment of the day
                        parse_date_to_filetime(&end_str)
                            .map(|t| t + 86400 * 10_000_000 - 1)
                    }
                    None => None,
                }
            } else {
                Some(u64::MAX) // no end -> latest
            };

            match (start_time, end_time) {
                (Some(start), Some(end)) => (Some((start, end)), None),
                (None, _) => (None, Some(i18n::lang().tr("date_start_error", &[date_start.as_str()]))),
                (_, None) => (None, Some(i18n::lang().tr("date_end_error", &[date_end.as_str()]))),
            }
        }
    } else {
        (calculate_time_range(time_preset), None)
    };

    // Show error and return
    if let Some(error_msg) = date_error {
        app.set_status_text(SharedString::from(error_msg));
        return;
    }

    // 2. Directory prefix
    let dir_options = app.get_directory_options();
    let dir_filter = if selected_dir > 0 && selected_dir < dir_options.row_count() as i32 - 1 {
        dir_options
            .row_data(selected_dir as usize)
            .map(|s| s.to_string())
    } else {
        None // all / custom button
    };

    // 3. Filter
    let mut filtered: Vec<_> = cache
        .results
        .iter()
        .filter(|row| {
            // Time
            if let Some((start, end)) = time_filter {
                if row.7 < start || row.7 > end {
                    return false;
                }
            }

            // Directory
            if let Some(ref prefix) = dir_filter {
                if !row.2.starts_with(prefix) {
                    return false;
                }
            }

            true
        })
        .cloned()
        .collect();

    // 4. Re-sort
    let ascending = order_index == 1;
    filtered.sort_by(|a, b| {
        let primary = match sort_index {
            1 => a.0.to_lowercase().cmp(&b.0.to_lowercase()),
            2 => a.2.to_lowercase().cmp(&b.2.to_lowercase()),
            3 => a.7.cmp(&b.7),
            4 => a.8.cmp(&b.8),
            _ => std::cmp::Ordering::Equal,
        };

        if ascending {
            primary
        } else {
            primary.reverse()
        }
    });

    println!("[search] re-sort done ({:.0}ms)", ui_start.elapsed().as_secs_f64() * 1000.0);

    // 5. Update UI (segs pre-built; just assemble model)
    let ui_start = Instant::now();
    let mut rows = Vec::with_capacity(filtered.len());
    for (title, name_segs, path, path_segs, modified, size, snippet_segs, _, _) in &filtered {
        let ext = std::path::Path::new(title.as_str())
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string();
        let icon = crate::shell::file_type_icon(&ext);
        rows.push(FileRow {
            name: SharedString::from(title.clone()),
            name_segments: ModelRc::from(Rc::new(VecModel::from(name_segs.clone()))),
            file_icon: icon,
            path: SharedString::from(path.clone()),
            path_segments: ModelRc::from(Rc::new(VecModel::from(path_segs.clone()))),
            modified: SharedString::from(modified.clone()),
            size: SharedString::from(size.clone()),
            snippet_segments: ModelRc::from(Rc::new(VecModel::from(snippet_segs.clone()))),
        });
    }

    app.set_results(ModelRc::from(Rc::new(VecModel::from(rows))));
    println!("[search] UI update done ({:.0}ms)", ui_start.elapsed().as_secs_f64() * 1000.0);

    // Build status text
    let ui_start = Instant::now();
    let mut status_parts = vec![i18n::lang().tr(
        "search_result_status",
        &[
            query_str.as_str(),
            filtered.len().to_string().as_str(),
            format!("{:.0}", elapsed_ms).as_str(),
        ],
    )];

    // Note applied filters
    if time_filter.is_some() || dir_filter.is_some() {
        status_parts.push(i18n::lang().t("filtered_suffix"));
    }

    // Show selected dir
    if let Some(ref dir) = dir_filter {
        status_parts.push(i18n::lang().tr("status_dir", &[dir.as_str()]));
    }

    // Don't overwrite "Ready" when query empty
    if !query_str.trim().is_empty() {
        app.set_status_text(SharedString::from(status_parts.join(" ")));
    }
    println!("[search] status text update done ({:.0}ms)", ui_start.elapsed().as_secs_f64() * 1000.0);
}
