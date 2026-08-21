use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::app_state::{
    apply_filters_to_results, sort_search_results, CachedResults, SyncState,
};
use crate::config;
use crate::indexer::IndexReader;
use crate::init::{self, DriveState, SyncProgress};
use crate::preview;
use crate::search_history;
use crate::utils::{self, scan_tesseract_languages};
use crate::i18n;
use crate::{ExtCommand, FileRow, I18n, LangOption, MainWindow, SnippetData};

/// Build a `ModelRc<SharedString>` from a slice of owned `String`s.
fn build_string_model(items: &[String]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        items
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect::<Vec<_>>(),
    )))
}

/// Push the active language pack into a window: fill the `I18n` global, rebuild
/// the static option arrays (sort / order / time presets), and refresh the
/// drive/directory option labels. Called once per window at creation and again
/// for every open window when the user switches language at runtime.
pub fn apply_translations(app: &MainWindow, state: &Arc<RwLock<Vec<Arc<DriveState>>>>) {
    let t = i18n::lang();
    let g = app.global::<I18n>();
    g.set_about_desc(SharedString::from(t.t("about_desc")));
    g.set_about_ok(SharedString::from(t.t("about_ok")));
    g.set_about_version(SharedString::from(t.t("about_version")));
    g.set_app_title(SharedString::from(t.t("app_title")));
    g.set_col_mtime(SharedString::from(t.t("col_mtime")));
    g.set_col_name(SharedString::from(t.t("col_name")));
    g.set_col_path(SharedString::from(t.t("col_path")));
    g.set_col_size(SharedString::from(t.t("col_size")));
    g.set_content_fail_title(SharedString::from(t.t("content_fail_title")));
    g.set_custom_dir(SharedString::from(t.t("custom_dir")));
    g.set_date_end_error(SharedString::from(t.t("date_end_error")));
    g.set_date_end_ph(SharedString::from(t.t("date_end_ph")));
    g.set_date_start_error(SharedString::from(t.t("date_start_error")));
    g.set_date_start_ph(SharedString::from(t.t("date_start_ph")));
    g.set_drive_all(SharedString::from(t.t("drive_all")));
    g.set_extractor_add(SharedString::from(t.t("extractor_add")));
    g.set_extractor_cancel(SharedString::from(t.t("extractor_cancel")));
    g.set_extractor_cmd_ph(SharedString::from(t.t("extractor_cmd_ph")));
    g.set_extractor_desc(SharedString::from(t.t("extractor_desc")));
    g.set_extractor_ext_label(SharedString::from(t.t("extractor_ext_label")));
    g.set_extractor_ext_ph(SharedString::from(t.t("extractor_ext_ph")));
    g.set_extractor_ext_ph2(SharedString::from(t.t("extractor_ext_ph2")));
    g.set_extractor_feat1(SharedString::from(t.t("extractor_feat1")));
    g.set_extractor_feat2(SharedString::from(t.t("extractor_feat2")));
    g.set_extractor_feat3(SharedString::from(t.t("extractor_feat3")));
    g.set_extractor_save(SharedString::from(t.t("extractor_save")));
    g.set_extractor_title(SharedString::from(t.t("extractor_title")));
    g.set_faillog_close(SharedString::from(t.t("faillog_close")));
    g.set_filter_content(SharedString::from(t.t("filter_content")));
    g.set_filter_directory(SharedString::from(t.t("filter_directory")));
    g.set_filter_filename(SharedString::from(t.t("filter_filename")));
    g.set_filter_order(SharedString::from(t.t("filter_order")));
    g.set_filter_path(SharedString::from(t.t("filter_path")));
    g.set_filter_scope(SharedString::from(t.t("filter_scope")));
    g.set_filter_sort(SharedString::from(t.t("filter_sort")));
    g.set_filter_time(SharedString::from(t.t("filter_time")));
    g.set_filter_to(SharedString::from(t.t("filter_to")));
    g.set_filtered_suffix(SharedString::from(t.t("filtered_suffix")));
    g.set_history_clear(SharedString::from(t.t("history_clear")));
    g.set_history_empty(SharedString::from(t.t("history_empty")));
    g.set_indexed_count(SharedString::from(t.t("indexed_count")));
    g.set_init_failed(SharedString::from(t.t("init_failed")));
    g.set_lang_applied(SharedString::from(t.t("lang_applied")));
    g.set_lang_cancel(SharedString::from(t.t("lang_cancel")));
    g.set_lang_confirm(SharedString::from(t.t("lang_confirm")));
    g.set_lang_open_folder(SharedString::from(t.t("lang_open_folder")));
    g.set_lang_title(SharedString::from(t.t("lang_title")));
    g.set_settings_title(SharedString::from(t.t("settings_title")));
    g.set_settings_current_language(SharedString::from(t.t("settings_current_language")));
    g.set_menu_about(SharedString::from(t.t("menu_about")));
    g.set_menu_extractor(SharedString::from(t.t("menu_extractor")));
    g.set_menu_language(SharedString::from(t.t("menu_language")));
    g.set_menu_new_window(SharedString::from(t.t("menu_new_window")));
    g.set_menu_ocr(SharedString::from(t.t("menu_ocr")));
    g.set_menu_stats(SharedString::from(t.t("menu_stats")));
    g.set_menu_syntax(SharedString::from(t.t("menu_syntax")));
    g.set_ocr_cancel(SharedString::from(t.t("ocr_cancel")));
    g.set_ocr_confirm(SharedString::from(t.t("ocr_confirm")));
    g.set_ocr_hint(SharedString::from(t.t("ocr_hint")));
    g.set_ocr_no_data(SharedString::from(t.t("ocr_no_data")));
    g.set_ocr_title(SharedString::from(t.t("ocr_title")));
    g.set_order_asc(SharedString::from(t.t("order_asc")));
    g.set_order_desc(SharedString::from(t.t("order_desc")));
    g.set_search_placeholder(SharedString::from(t.t("search_placeholder")));
    g.set_search_result_status(SharedString::from(t.t("search_result_status")));
    g.set_sort_name(SharedString::from(t.t("sort_name")));
    g.set_sort_path(SharedString::from(t.t("sort_path")));
    g.set_sort_relevance(SharedString::from(t.t("sort_relevance")));
    g.set_sort_size(SharedString::from(t.t("sort_size")));
    g.set_sort_time(SharedString::from(t.t("sort_time")));
    g.set_stats_copy(SharedString::from(t.t("stats_copy")));
    g.set_stats_desc(SharedString::from(t.t("stats_desc")));
    g.set_stats_open_faillog(SharedString::from(t.t("stats_open_faillog")));
    g.set_stats_retry(SharedString::from(t.t("stats_retry")));
    g.set_stats_retry_busy(SharedString::from(t.t("stats_retry_busy")));
    g.set_stats_title(SharedString::from(t.t("stats_title")));
    g.set_status_dir(SharedString::from(t.t("status_dir")));
    g.set_status_no_index(SharedString::from(t.t("status_no_index")));
    g.set_status_ready(SharedString::from(t.t("status_ready")));
    g.set_syntax_body(SharedString::from(t.t("syntax_body")));
    g.set_syntax_title(SharedString::from(t.t("syntax_title")));
    g.set_time_1year(SharedString::from(t.t("time_1year")));
    g.set_time_30days(SharedString::from(t.t("time_30days")));
    g.set_time_7days(SharedString::from(t.t("time_7days")));
    g.set_time_all(SharedString::from(t.t("time_all")));
    g.set_time_custom(SharedString::from(t.t("time_custom")));
    g.set_time_today(SharedString::from(t.t("time_today")));

    // Static option arrays (built from the now-populated globals).
    app.set_sort_options(build_string_model(&[
        t.t("sort_relevance"),
        t.t("sort_name"),
        t.t("sort_path"),
        t.t("sort_time"),
        t.t("sort_size"),
    ]));
    app.set_order_options(build_string_model(&[t.t("order_desc"), t.t("order_asc")]));
    app.set_time_presets(build_string_model(&[
        t.t("time_all"),
        t.t("time_today"),
        t.t("time_7days"),
        t.t("time_30days"),
        t.t("time_1year"),
        t.t("time_custom"),
    ]));

    // Drive/directory option labels (forces refresh so labels localize too).
    crate::app_state::refresh_drive_options_if_changed(app, state);

    // Reflect the active language's display name in the Settings dialog.
    app.set_current_lang_name(SharedString::from(i18n::lang().lang_name.clone()));

    // Rotating help tip: re-pick in the active language (covers initial window
    // creation and live language switching alike).
    pick_help_tip(app);
}

/// Pool of rotating help tips (categories: search syntax, PDF OCR,
/// custom document extraction). Every key exists in all 12 language packs.
const HELP_TIP_KEYS: [&str; 6] = [
    "tip_syntax_1",
    "tip_syntax_2",
    "tip_syntax_3",
    "tip_syntax_4",
    "tip_ocr_1",
    "tip_ext_1",
];

/// Simple non-crypto RNG index: LCG mixed with a monotonic counter + wall clock,
/// so consecutive calls (e.g. the 30s rotation timer) yield different tips.
fn random_tip_index(len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mut x = seq
        .wrapping_mul(1103515245)
        .wrapping_add(nanos.wrapping_mul(2654435761))
        .wrapping_add(12345);
    x ^= x >> 16;
    (x % len as u64) as usize
}

/// Pick a random tip (in the active language) and show it in the status bar.
pub fn pick_help_tip(app: &MainWindow) {
    let idx = random_tip_index(HELP_TIP_KEYS.len());
    app.set_help_tip(SharedString::from(i18n::lang().t(HELP_TIP_KEYS[idx])));
}

/// Wire the 30s rotation: the Slint `Timer` fires `next-help-tip` periodically.
pub fn setup_help_tip_handler(app: &MainWindow) {
    let weak = app.as_weak();
    app.on_next_help_tip(move || {
        if let Some(app) = weak.upgrade() {
            pick_help_tip(&app);
        }
    });
}

/// Wire the Settings dialog + inline UI-language list callbacks.
pub fn setup_language_handlers(
    app: &MainWindow,
    state: Arc<RwLock<Vec<Arc<DriveState>>>>,
    windows: Rc<std::cell::RefCell<Vec<MainWindow>>>,
) {
    // Open Settings dialog: list languages from ./lang (current one preselected).
    let app_weak = app.as_weak();
    app.on_open_settings(move || {
        let langs = i18n::Lang::available_languages();
        let current = i18n::current_language_code();
        let options: Vec<LangOption> = langs
            .iter()
            .map(|(code, name)| LangOption {
                code: SharedString::from(code.clone()),
                display: SharedString::from(name.clone()),
                selected: code == &current,
            })
            .collect();
        if let Some(app) = app_weak.upgrade() {
            app.set_ui_lang_options(ModelRc::from(Rc::new(VecModel::from(options))));
            app.set_ui_lang_message(SharedString::from(""));
            app.set_current_lang_name(SharedString::from(i18n::lang().lang_name.clone()));
            app.set_settings_dialog_visible(true);
        }
    });

    // Open the ./lang directory in the system file manager.
    app.on_open_lang_folder(|| {
        let dir = i18n::Lang::lang_dir();
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    });

    // Single-select one language row (radio behavior: clicking any row selects
    // it and deselects all others; the current selection cannot be unset).
    let app_weak_sel = app.as_weak();
    app.on_select_ui_lang(move |index: i32| {
        if let Some(app) = app_weak_sel.upgrade() {
            let options = app.get_ui_lang_options();
            let mut items: Vec<LangOption> = Vec::new();
            for i in 0..options.row_count() {
                let mut item = options.row_data(i).unwrap_or_else(|| LangOption {
                    code: SharedString::from(""),
                    display: SharedString::from(""),
                    selected: false,
                });
                item.selected = i as i32 == index;
                items.push(item);
            }
            app.set_ui_lang_options(ModelRc::from(Rc::new(VecModel::from(items))));
        }
    });

    // Confirm: save choice, switch language, then live-apply everywhere:
    // every open window (Slint UI) AND the tray tooltip / context menu.
    // No restart is needed — the window title already tracks I18n.app_title.
    let app_weak_conf = app.as_weak();
    let state_conf = Arc::clone(&state);
    let windows_conf = Rc::clone(&windows);
    app.on_confirm_ui_lang(move || {
        let app = match app_weak_conf.upgrade() {
            Some(a) => a,
            None => return,
        };
        let options = app.get_ui_lang_options();
        let mut selected_code: Option<String> = None;
        for i in 0..options.row_count() {
            if let Some(item) = options.row_data(i) {
                if item.selected {
                    selected_code = Some(item.code.to_string());
                    break;
                }
            }
        }
        let code = match selected_code {
            Some(c) => c,
            None => return,
        };

        // Persist choice.
        let mut config = config::UserConfig::load();
        config.language = code.clone();
        let _ = config.save();

        // Swap the active language pack.
        i18n::set_language(&code);

        // Live re-apply across all open windows (instant UI flip).
        let state_snapshot = Arc::clone(&state_conf);
        for w in windows_conf.borrow().iter() {
            apply_translations(w, &state_snapshot);
        }

        // Re-localize the tray tooltip + context menu (no restart needed).
        update_tray_language();

        // Close the settings dialog and confirm the change.
        app.set_settings_dialog_visible(false);
        app.set_status_text(SharedString::from(i18n::lang().t("lang_applied")));
    });
}

pub fn setup_search_handler(
    app: &MainWindow,
    state: Arc<RwLock<Vec<Arc<DriveState>>>>,
    cached_results: Arc<Mutex<CachedResults>>,
    search_id_counter: Arc<AtomicU64>,
    search_history_store: Arc<Mutex<Vec<String>>>,
    history_pending_query: Rc<std::cell::RefCell<String>>,
    history_timer: Rc<slint::Timer>,
) {
    let debounce_query = Rc::new(std::cell::RefCell::new(String::new()));
    let last_query = Rc::new(std::cell::RefCell::new(String::new()));
    let debounce_timer = Rc::new(slint::Timer::default());

    let state_search = Arc::clone(&state);
    let app_weak = app.as_weak();

    app.on_search({
        let debounce_query = Rc::clone(&debounce_query);
        let last_query = Rc::clone(&last_query);
        let debounce_timer = Rc::clone(&debounce_timer);
        let state_search = Arc::clone(&state_search);
        let cached_results = Arc::clone(&cached_results);
        let app_weak = app_weak.clone();
        let search_id_counter = Arc::clone(&search_id_counter);
        let search_history_store = Arc::clone(&search_history_store);
        let history_pending_query = Rc::clone(&history_pending_query);
        let history_timer = Rc::clone(&history_timer);

        move |query, drive_index, sort_index, order_index| {
            let query_str = query.to_string();
            let drive_idx = drive_index as usize;
            let sort_idx = sort_index as usize;
            let order_idx = order_index as usize;

            if query_str.trim().is_empty() {
                debounce_timer.stop();
                *debounce_query.borrow_mut() = String::new();
                *last_query.borrow_mut() = String::new();
                // Cancel pending history write
                history_timer.stop();
                *history_pending_query.borrow_mut() = String::new();
                // Cancel all ongoing searches
                search_id_counter.fetch_add(1, Ordering::SeqCst);
                // Clear cached results so later filter changes (drive/dir/time)
                // don't resurrect results from the previous query.
                if let Ok(mut cache) = cached_results.lock() {
                    cache.results.clear();
                    cache.search_elapsed = 0.0;
                    cache.search_query.clear();
                }
                if let Some(app) = app_weak.upgrade() {
                    let empty: Vec<FileRow> = Vec::new();
                    app.set_results(ModelRc::from(Rc::new(VecModel::from(empty))));
                    app.set_status_text(SharedString::from(i18n::lang().t("status_ready")));
                }
                return;
            }
            *debounce_query.borrow_mut() = query_str.clone();
            *last_query.borrow_mut() = query_str.clone();

            // Show "Searching..."
            if let Some(app) = app_weak.upgrade() {
                app.set_status_text(SharedString::from(i18n::lang().tr(
                    "searching",
                    &[query_str.as_str()],
                )));
            }

            let state_search = Arc::clone(&state_search);
            let cached_results_timer = Arc::clone(&cached_results);
            let app_weak = app_weak.clone();
            let debounce_query = Rc::clone(&debounce_query);
            let search_id_counter = Arc::clone(&search_id_counter);
            let search_history_store = Arc::clone(&search_history_store);
            let history_pending_query = Rc::clone(&history_pending_query);
            let history_timer = Rc::clone(&history_timer);

            debounce_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(345), // debounce
                move || {
                    let query_str = debounce_query.borrow().clone();
                    if query_str.trim().is_empty() {
                        return;
                    }

                    // New search ID cancels previous
                    let current_search_id =
                        search_id_counter.fetch_add(1, Ordering::SeqCst) + 1;

                    // After debounce, start 5s history timer
                    *history_pending_query.borrow_mut() = query_str.clone();
                    let history_store = Arc::clone(&search_history_store);
                    let history_app_weak = app_weak.clone();
                    let history_pending = Rc::clone(&history_pending_query);
                    history_timer.start(
                        slint::TimerMode::SingleShot,
                        std::time::Duration::from_secs(5),
                        move || {
                            let q = history_pending.borrow().clone();
                            if q.trim().is_empty() {
                                return;
                            }
                            let mut history = history_store.lock().unwrap();
                            search_history::add(&mut history, &q);
                            let _ = search_history::save(&history);
                            if let Some(app) = history_app_weak.upgrade() {
                                app.set_search_history(ModelRc::from(Rc::new(VecModel::from(
                                    history
                                        .iter()
                                        .map(|s| SharedString::from(s.as_str()))
                                        .collect::<Vec<_>>(),
                                ))));
                            }
                        },
                    );

                    // Search in background thread
                    let state_search = Arc::clone(&state_search);
                    let cached_results = Arc::clone(&cached_results_timer);
                    let app_weak = app_weak.clone();
                    let search_id_counter = Arc::clone(&search_id_counter);

                    // Scope (filename/path/content; empty = all)
                    let scope = if let Some(app) = app_weak.upgrade() {
                        let s = crate::indexer::SearchScope {
                            filename: app.get_scope_filename(),
                            path: app.get_scope_path(),
                            content: app.get_scope_content(),
                        };
                        if s.is_empty_selection() {
                            crate::indexer::SearchScope {
                                filename: true,
                                path: true,
                                content: true,
                            }
                        } else {
                            s
                        }
                    } else {
                        crate::indexer::SearchScope {
                            filename: true,
                            path: true,
                            content: true,
                        }
                    };

                    std::thread::spawn(move || {
                        // Search start
                        let search_start = Instant::now();

                        // Snapshot drives (Arc clone)
                        let state_search = state_search.read().unwrap().clone();

                        // Brief lock: clone reader per drive; skip removed drives
                        let drive_infos: Vec<(char, IndexReader)> = {
                            if drive_idx == 0 {
                                // All drives
                                state_search
                                    .iter()
                                    .filter_map(|d| {
                                        match d.check_available() {
                                            init::DriveAvailability::Available => {
                                                let indexer = d
                                                    .indexer
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner());
                                                let reader = indexer.reader.clone();
                                                let _ = reader.reload();
                                                Some((d.drive, reader))
                                            }
                                            init::DriveAvailability::Invalidated => None,
                                            init::DriveAvailability::NowUnavailable(_) => None,
                                        }
                                    })
                                    .collect()
                            } else {
                                // Selected drive (0 = "all")
                                let real_idx = drive_idx - 1;
                                if real_idx < state_search.len() {
                                    let d = &state_search[real_idx];
                                    match d.check_available() {
                                        init::DriveAvailability::Available => {
                                            let indexer = d
                                                .indexer
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            let reader = indexer.reader.clone();
                                            let _ = reader.reload();
                                            vec![(d.drive, reader)]
                                        }
                                        init::DriveAvailability::Invalidated => Vec::new(),
                                        init::DriveAvailability::NowUnavailable(_) => Vec::new(),
                                    }
                                } else {
                                    Vec::new()
                                }
                            }
                        };

                        // Parallel search per drive (rayon); results aggregated
                        use rayon::prelude::*;
                        let parallel_results: Vec<(
                            char,
                            Result<Vec<crate::indexer::SearchResult>, String>,
                            f64,
                        )> = drive_infos
                            .par_iter()
                            .map(|(drive, reader)| {
                                // Check cancellation
                                if search_id_counter.load(Ordering::SeqCst) != current_search_id {
                                    return (
                                        *drive,
                                        Err("Search cancelled".to_string()),
                                        0.0,
                                    );
                                }

                                let search_start2 = Instant::now();

                                let results = state_search
                                    .iter()
                                    .find(|d| d.drive == *drive)
                                    .map(|d| {
                                        match d.check_available() {
                                            init::DriveAvailability::Available => {}
                                            _ => {
                                                return Err(tantivy::TantivyError::InternalError(
                                                    "Drive unavailable".to_string(),
                                                ));
                                            }
                                        }

                                        let indexer_guard = d
                                            .indexer
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner());

                                        let search_result = std::panic::catch_unwind(
                                            std::panic::AssertUnwindSafe(|| {
                                                let _ = reader.reload();
                                                let searcher = reader.searcher();
                                                indexer_guard.search_with_searcher(
                                                    &searcher,
                                                    &query_str,
                                                    1000,
                                                    &scope,
                                                )
                                            }),
                                        );

                                        match search_result {
                                            Ok(result) => result,
                                            Err(_) => Err(tantivy::TantivyError::InternalError(
                                                "Internal search error".to_string(),
                                            )),
                                        }
                                    });

                                let elapsed2 = search_start2.elapsed();

                                match &results {
                                    Some(Ok(r)) if !r.is_empty() => {
                                        println!(
                                            "[search] \"{}\" drive {}: {} results ({:.0}ms)",
                                            query_str,
                                            drive,
                                            r.len(),
                                            elapsed2.as_secs_f64() * 1000.0
                                        );
                                    }
                                    Some(Ok(_)) => {
                                        println!(
                                            "[search] \"{}\" drive {}: no results",
                                            query_str, drive
                                        );
                                    }
                                    Some(Err(e)) => {
                                        eprintln!(
                                            "[search] \"{}\" drive {}: query failed: {}",
                                            query_str, drive, e
                                        );
                                    }
                                    None => {}
                                }

                                let flat: Result<Vec<crate::indexer::SearchResult>, String> =
                                    match results {
                                        Some(Ok(r)) => Ok(r),
                                        Some(Err(e)) => Err(format!("{}", e)),
                                        None => Err("Drive info not found".to_string()),
                                    };
                                (*drive, flat, elapsed2.as_secs_f64() * 1000.0)
                            })
                            .collect();

                        // Aggregate
                        let mut all_results: Vec<(char, crate::indexer::SearchResult)> = Vec::new();
                        for (drive, result, elapsed) in parallel_results {
                            match result {
                                Ok(results) => {
                                    for r in results {
                                        all_results.push((drive, r));
                                    }
                                }
                                Err(e) => {
                                    eprintln!(
                                        "[search] \"{}\" drive {}: query failed (total {:.0}ms): {}",
                                        query_str, drive, elapsed, e
                                    );
                                }
                            }
                        }

                        let sort_start = Instant::now();
                        sort_search_results(&mut all_results, sort_idx, order_idx);
                        println!(
                            "[search] sort done ({:.0}ms)",
                            sort_start.elapsed().as_secs_f64() * 1000.0
                        );

                        // Highlight in background (pre-build segs)
                        // Sanitized keywords (quotes stripped, pure-punctuation dropped)
                        let highlight_start = Instant::now();
                        let keywords_owned = crate::indexer::highlight_keywords(&query_str);
                        let keywords: Vec<&str> =
                            keywords_owned.iter().map(|s| s.as_str()).collect();

                        let simple_rows: Vec<(
                            String,
                            Vec<SnippetData>,
                            String,
                            Vec<SnippetData>,
                            String,
                            String,
                            Vec<SnippetData>,
                            u64, // modified ts
                            u64, // size bytes
                        )> = all_results
                            .into_iter()
                            .map(|(drive, r)| {
                                // Dir path (no filename)
                                let dir_path = std::path::Path::new(&r.relative_path)
                                    .parent()
                                    .and_then(|p| p.to_str())
                                    .unwrap_or("\\");
                                let full_dir_path = format!("{}:{}", drive, dir_path);

                                // Name highlight
                                let name_segs: Vec<SnippetData> =
                                    utils::highlight_text(&r.title, &keywords)
                                        .into_iter()
                                        .take(20)
                                        .map(|seg| SnippetData {
                                            text: SharedString::from(seg.text),
                                            is_keyword: seg.is_keyword,
                                        })
                                        .collect();

                                // Path highlight
                                let path_segs: Vec<SnippetData> =
                                    utils::highlight_text(&full_dir_path, &keywords)
                                        .into_iter()
                                        .take(40)
                                        .map(|seg| SnippetData {
                                            text: SharedString::from(seg.text),
                                            is_keyword: seg.is_keyword,
                                        })
                                        .collect();

                                // Snippet highlight
                                // (≤20 matches → ≤~41 segments; 80 is a safe cap)
                                let snippet_segs: Vec<SnippetData> = r
                                    .snippet_segments
                                    .into_iter()
                                    .take(80)
                                    .map(|seg| SnippetData {
                                        text: SharedString::from(seg.text),
                                        is_keyword: seg.is_keyword,
                                    })
                                    .collect();

                                (
                                    r.title,
                                    name_segs,
                                    full_dir_path,
                                    path_segs,
                                    utils::format_filetime(r.modified),
                                    utils::format_size(r.size),
                                    snippet_segs,
                                    r.modified, // raw ts
                                    r.size,     // raw size
                                )
                            })
                            .collect();
                        println!(
                            "[search] highlight done ({:.0}ms)",
                            highlight_start.elapsed().as_secs_f64() * 1000.0
                        );

                        // Update UI in event loop
                        let elapsed = search_start.elapsed();
                        let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
                        let cached_results_update = Arc::clone(&cached_results);
                        slint::invoke_from_event_loop(move || {
                            let ui_cb_start = Instant::now();

                            // Re-check cancellation
                            if search_id_counter.load(Ordering::SeqCst) != current_search_id {
                                println!("[search] results stale, not updating UI: '{}'", query_str);
                                return;
                            }

                            if let Some(app) = app_weak.upgrade() {
                                // Cache results (move, no copy)
                                {
                                    let mut cache = cached_results_update.lock().unwrap();
                                    cache.results = simple_rows;
                                    cache.search_elapsed = elapsed_ms;
                                    cache.search_query = query_str.clone();
                                }

                                println!(
                                    "[UI] event-loop dispatch + cache write: {:.0}ms",
                                    ui_cb_start.elapsed().as_secs_f64() * 1000.0
                                );

                                // Apply filter+sort (not raw results)
                                let filter_start = Instant::now();
                                app.invoke_apply_filters();
                                println!(
                                    "[UI] apply_filters (set_results + Slint render): {:.0}ms",
                                    filter_start.elapsed().as_secs_f64() * 1000.0
                                );
                            }
                        })
                        .ok();
                    });
                },
            );
        }
    });
}

pub fn setup_file_handlers(app: &MainWindow) {
    let open_timer = Rc::new(slint::Timer::default());
    let opening_status = Rc::new(std::cell::RefCell::new(String::new()));

    // Double-click name: open file
    let app_weak_file = app.as_weak();
    let open_timer_file = Rc::clone(&open_timer);
    let opening_status_file = Rc::clone(&opening_status);
    app.on_open_file(move |path: SharedString| {
        let path_str = path.to_string();
        if !path_str.is_empty() {
            // Show "Opening..."
            if let Some(app) = app_weak_file.upgrade() {
                let current = app.get_status_text().to_string();
                let opening = i18n::lang().t("status_opening");
                if current != opening {
                    *opening_status_file.borrow_mut() = current;
                    app.set_status_text(SharedString::from(opening));
                }
            }

            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", &path_str])
                .spawn();

            // Restore status after 10s
            let app_weak = app_weak_file.clone();
            let opening_status_restore = Rc::clone(&opening_status_file);
            open_timer_file.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_secs(10),
                move || {
                    if let Some(app) = app_weak.upgrade() {
                        let prev = opening_status_restore.borrow().clone();
                        if !prev.is_empty() {
                            app.set_status_text(SharedString::from(prev));
                        } else {
                            app.set_status_text(SharedString::from(i18n::lang().t("status_ready")));
                        }
                        *opening_status_restore.borrow_mut() = String::new();
                    }
                },
            );
        }
    });

    // Right-click row: show the native Explorer context menu for that file
    app.on_show_context_menu(move |path: SharedString| {
        let path_str = path.to_string();
        if !path_str.is_empty() {
            crate::shell::show_explorer_context_menu(&path_str);
        }
    });

    // Double-click path: open folder
    let app_weak_folder = app.as_weak();
    let open_timer_folder = Rc::clone(&open_timer);
    let opening_status_folder = Rc::clone(&opening_status);
    app.on_open_folder(move |path: SharedString| {
        let path_str = path.to_string();
        if !path_str.is_empty() {
            // Show "Opening..."
            if let Some(app) = app_weak_folder.upgrade() {
                let current = app.get_status_text().to_string();
                let opening = i18n::lang().t("status_opening");
                if current != opening {
                    *opening_status_folder.borrow_mut() = current;
                    app.set_status_text(SharedString::from(opening));
                }
            }

            let _ = std::process::Command::new("explorer")
                .arg(&path_str)
                .spawn();

            // Restore status after 10s
            let app_weak = app_weak_folder.clone();
            let opening_status_restore = Rc::clone(&opening_status_folder);
            open_timer_folder.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_secs(10),
                move || {
                    if let Some(app) = app_weak.upgrade() {
                        let prev = opening_status_restore.borrow().clone();
                        if !prev.is_empty() {
                            app.set_status_text(SharedString::from(prev));
                        } else {
                            app.set_status_text(SharedString::from(i18n::lang().t("status_ready")));
                        }
                        *opening_status_restore.borrow_mut() = String::new();
                    }
                },
            );
        }
    });
}

pub fn setup_view_and_filter_handlers(
    app: &MainWindow,
    cached_results: Arc<Mutex<CachedResults>>,
) {
    // Column header sort
    let app_weak_sort = app.as_weak();
    app.on_sort_by_column(move |column_index| {
        if let Some(app) = app_weak_sort.upgrade() {
            let current_sort = app.get_selected_sort();
            let current_order = app.get_selected_order();

            let (new_sort, new_order) = if current_sort == column_index {
                // Same column: toggle direction
                (current_sort, if current_order == 0 { 1 } else { 0 })
            } else {
                // New column: default direction
                let default_order = match column_index {
                    1 | 2 => 1, // name/path: asc
                    3 | 4 => 0, // time/size: desc
                    _ => 0,     // relevance: desc
                };
                (column_index, default_order)
            };

            app.set_selected_sort(new_sort);
            app.set_selected_order(new_order);

            // Re-sort without re-search
            app.invoke_re_sort_current_results();
        }
    });

    // Re-sort current results
    let app_weak_resort = app.as_weak();
    let cached_results_resort = Arc::clone(&cached_results);
    app.on_re_sort_current_results(move || {
        if let Some(app) = app_weak_resort.upgrade() {
            apply_filters_to_results(&app, &cached_results_resort);
        }
    });

    // Save column widths
    app.on_save_column_widths(move |name_w, path_w, size_w, time_w| {
        let mut config = config::UserConfig::load();
        config.col_name_width = name_w;
        config.col_path_width = path_w;
        config.col_size_width = size_w;
        config.col_time_width = time_w;
        let _ = config.save();
    });

    // Choose custom directory
    let app_weak_choose = app.as_weak();
    app.on_choose_directory(move || {
        let app_weak = app_weak_choose.clone();
        // Open dialog in background
        std::thread::spawn(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                let path_str = folder.to_string_lossy().to_string();

                // Save to config history
                let mut config = config::UserConfig::load();
                config.add_custom_directory(path_str.clone());
                let _ = config.save();

                let custom_dirs = config.custom_directories.clone();

                // Back to main thread
                slint::invoke_from_event_loop(move || {
                    if let Some(app) = app_weak.upgrade() {
                        // Rebuild dir options
                        let mut dir_opts = vec![i18n::lang().t("drive_all")];

                        // Drives (from current options)
                        let current_opts = app.get_directory_options();
                        for i in 0..current_opts.row_count() {
                            if let Some(opt) = current_opts.row_data(i) {
                                let s = opt.to_string();
                                if s.ends_with(':') {
                                    dir_opts.push(s);
                                }
                            }
                        }

                        // Custom history
                        for d in &custom_dirs {
                            dir_opts.push(d.clone());
                        }

                        // "Custom" button
                        dir_opts.push(i18n::lang().t("custom_dir"));

                        // Select new dir
                        let new_index = dir_opts
                            .iter()
                            .position(|d| d == &path_str)
                            .unwrap_or(0) as i32;

                        app.set_directory_options(ModelRc::from(Rc::new(VecModel::from(
                            dir_opts
                                .into_iter()
                                .map(SharedString::from)
                                .collect::<Vec<_>>(),
                        ))));

                        app.set_selected_directory(new_index);

                        // Apply filter
                        app.invoke_apply_filters();
                    }
                })
                .ok();
            }
        });
    });

    // Apply time/dir filter on cached results
    let app_weak_filter = app.as_weak();
    let cached_results_filter = Arc::clone(&cached_results);
    app.on_apply_filters(move || {
        if let Some(app) = app_weak_filter.upgrade() {
            apply_filters_to_results(&app, &cached_results_filter);
        }
    });
}

/// Insert thousands separators (e.g. 45678 -> "45,678")
fn thousand(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Extract a lowercase extension from an index path (no drive prefix).
/// Falls back to the localized "(none)" label when there is no extension.
fn ext_of(path: &str) -> String {
    match path.rfind('.') {
        Some(idx) if idx + 1 < path.len() => {
            let e = &path[idx + 1..];
            if e.is_empty() || e.contains('/') || e.contains('\\') || e.len() > 12 {
                i18n::lang().t("ext_none")
            } else {
                e.to_lowercase()
            }
        }
        _ => i18n::lang().t("ext_none"),
    }
}

/// Build the "index statistics" report shown in the stats dialog.
/// Returns (report_text, total_failed_count, summary_line).
fn build_index_stats(snapshot: &[Arc<DriveState>]) -> (String, usize, String) {
    use std::path::PathBuf;

    let t = i18n::lang();
    let mut drive_lines: Vec<String> = Vec::new();
    let mut size_lines: Vec<String> = Vec::new();
    let mut ext_agg: HashMap<String, (usize, usize)> = HashMap::new(); // ext -> (ok, fail)
    let (mut total_all, mut ok_all, mut fail_all) = (0usize, 0usize, 0usize);

    for ds in snapshot {
        let drive_dir = PathBuf::from(format!("{}:\\.everydoc_index", ds.drive));
        let available = drive_dir.exists();
        let (total, ok, failed, pending) = if available {
            let db = ds.db.lock().unwrap_or_else(|e| e.into_inner());
            db.stats_counts().unwrap_or((0, 0, 0, 0))
        } else {
            (0, 0, 0, 0)
        };

        if total == 0 && !available {
            drive_lines.push(t.tr("stats_drive_unavailable", &[ds.drive.to_string().as_str()]));
        } else {
            let pending_str = if pending > 0 {
                t.tr("stats_pending", &[thousand(pending).as_str()])
            } else {
                String::new()
            };
            drive_lines.push(t.tr(
                "stats_drive_line",
                &[
                    ds.drive.to_string().as_str(),
                    thousand(total).as_str(),
                    thousand(ok).as_str(),
                    thousand(failed).as_str(),
                    pending_str.as_str(),
                ],
            ));
        }

        total_all += total;
        ok_all += ok;
        fail_all += failed;

        if available {
            // Per-extension aggregation (across all drives combined)
            let db = ds.db.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(rows) = db.load_all_indexed_states() {
                for (path, indexed) in rows {
                    let e = ext_agg.entry(ext_of(&path)).or_insert((0, 0));
                    match indexed {
                        1 => e.0 += 1,
                        2 => e.1 += 1,
                        _ => {}
                    }
                }
            }
            // Index directory size
            let sz = utils::dir_size(&drive_dir);
            size_lines.push(t.tr(
                "stats_size_line",
                &[ds.drive.to_string().as_str(), utils::format_size(sz).as_str()],
            ));
        }
    }

    let summary = if total_all == 0 {
        t.t("stats_summary_none")
    } else {
        t.tr(
            "stats_summary",
            &[
                thousand(total_all).as_str(),
                thousand(ok_all).as_str(),
                thousand(fail_all).as_str(),
            ],
        )
    };

    // Assemble report text
    let mut report = String::new();
    report.push_str(t.t("stats_section_drives").as_str());
    report.push('\n');
    if drive_lines.is_empty() {
        report.push_str(t.t("stats_no_drives").as_str());
        report.push('\n');
    } else {
        for l in &drive_lines {
            report.push_str(l);
            report.push('\n');
        }
    }
    report.push('\n');

    report.push_str(t.t("stats_section_types").as_str());
    report.push('\n');
    let mut exts: Vec<(&String, (usize, usize))> =
        ext_agg.iter().map(|(k, v)| (k, *v)).collect();
    exts.sort_by(|a, b| (b.1 .0 + b.1 .1).cmp(&(a.1 .0 + a.1 .1)));
    if exts.is_empty() {
        report.push_str(t.t("stats_no_types").as_str());
        report.push('\n');
    } else {
        for (ext, (ok, fail)) in exts {
            report.push_str(t.tr(
                "stats_type_line",
                &[ext.as_str(), thousand(ok).as_str(), thousand(fail).as_str()],
            ).as_str());
            report.push('\n');
        }
    }
    report.push('\n');

    report.push_str(t.t("stats_section_size").as_str());
    report.push('\n');
    if size_lines.is_empty() {
        report.push_str(t.t("stats_no_size").as_str());
        report.push('\n');
    } else {
        for l in &size_lines {
            report.push_str(l);
            report.push('\n');
        }
    }

    (report, fail_all, summary)
}

pub fn setup_dialog_handlers(app: &MainWindow, state: Arc<RwLock<Vec<Arc<DriveState>>>>) {
    // Index statistics dialog: per-drive counts, per-extension success/fail,
    // and .everydoc_index size. Plain text (fast), copied via button.
    let state_faillog = Arc::clone(&state);
    let app_weak_faillog = app.as_weak();
    app.on_open_fail_log(move || {
        let Some(app) = app_weak_faillog.upgrade() else {
            return;
        };
        let state_snapshot = state_faillog.read().unwrap().clone();
        let (report, fail_count, summary) = build_index_stats(&state_snapshot);
        app.set_fail_log_status(SharedString::from(summary));
        app.set_fail_log_count(fail_count as i32);
        app.set_fail_log_text(SharedString::from(report));
        app.set_fail_log_busy(false);
        app.set_fail_log_visible(true);
    });

    // Fail log close
    let app_weak_faillog_close = app.as_weak();
    app.on_close_fail_log(move || {
        if let Some(app) = app_weak_faillog_close.upgrade() {
            app.set_fail_log_visible(false);
        }
    });

    // Open fail log in Notepad: Windows native edit control supports smooth
    // scrolling AND cross-line drag-select for large text (Slint soft renderer
    // can't do both in one control for 100s of lines).
    let state_faillog_np = Arc::clone(&state);
    app.on_open_fail_log_notepad(move || {
        let state_faillog_np = state_faillog_np.read().unwrap().clone();
        let dir = match std::env::var("LOCALAPPDATA") {
            Ok(d) => std::path::PathBuf::from(d).join("Temp").join("EveryDoc"),
            Err(_) => return,
        };
        let _ = std::fs::create_dir_all(&dir);
        let file_path = dir.join("fail_log.txt");

        let mut text = String::new();
        for ds in state_faillog_np.iter() {
            let db = ds.db.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(failed) = db.load_failed_files() {
                for (path, error) in failed {
                    let err = if error.is_empty() {
                        i18n::lang().t("fail_unknown")
                    } else {
                        error
                    };
                    text.push_str(&format!("{}:{}\n  → {}\n\n", ds.drive, path, err));
                }
            }
        }
        if text.is_empty() {
            text = i18n::lang().t("fail_none");
        }

        let _ = std::fs::write(&file_path, &text);
        let _ = std::process::Command::new("notepad.exe").arg(&file_path).spawn();
    });

    // Copy the statistics report to clipboard
    let app_weak_copyall = app.as_weak();
    app.on_copy_fail_log(move || {
        let Some(app) = app_weak_copyall.upgrade() else {
            return;
        };
        let text = app.get_fail_log_text().to_string();
        if text.trim().is_empty() {
            app.set_fail_log_status(SharedString::from(i18n::lang().t("stats_copy_empty")));
        } else if crate::utils::write_clipboard(&text) {
            app.set_fail_log_status(SharedString::from(i18n::lang().t("stats_copied")));
        } else {
            app.set_fail_log_status(SharedString::from(i18n::lang().t("stats_copy_fail")));
        }
    });

    // Fail log retry: clear failure records in DB, then ask the auto-sync
    // thread to re-index them immediately.
    let state_faillog_retry = Arc::clone(&state);
    let app_weak_faillog_retry = app.as_weak();
    app.on_retry_fail_log(move || {
        let Some(app) = app_weak_faillog_retry.upgrade() else {
            return;
        };
        app.set_fail_log_busy(true);

        // 1. Reset all failed records (indexed=2 → indexed=0, clear error).
        //    retry_count is kept so failure counts accumulate across manual
        //    retries; the next sync treats them as new files and re-extracts.
        let state_snapshot = state_faillog_retry.read().unwrap().clone();
        let mut reset_count = 0usize;
        let mut reset_err: Option<String> = None;
        for ds in state_snapshot.iter() {
            let db = ds.db.lock().unwrap_or_else(|e| e.into_inner());
            match db.reset_all_failed_for_reindex() {
                Ok(n) => reset_count += n,
                Err(e) => {
                    reset_err = Some(e);
                    break;
                }
            }
        }

        match reset_err {
            Some(e) => {
                app.set_fail_log_status(SharedString::from(i18n::lang().tr(
                    "fail_reset_fail",
                    &[e.as_str()],
                )));
                app.set_fail_log_busy(false);
            }
            None => {
                if reset_count > 0 {
                    // Refresh the statistics (failed rows were reset to pending, so
                    // they disappear from the failed counts).
                    let state_snapshot = state_faillog_retry.read().unwrap().clone();
                    let (report, fail_count, _summary) = build_index_stats(&state_snapshot);
                    app.set_fail_log_text(SharedString::from(report));
                    app.set_fail_log_count(fail_count as i32);
                    app.set_fail_log_status(SharedString::from(i18n::lang().tr(
                        "fail_reset_done",
                        &[reset_count.to_string().as_str()],
                    )));
                } else {
                    app.set_fail_log_status(SharedString::from(i18n::lang().t("fail_reset_none")));
                }
                app.set_fail_log_busy(false);
                // 2. Wake up the auto-sync thread to re-index right away.
                crate::device_monitor::notify_device_changed();
            }
        }
    });

    // Show content -> cache txt + notepad
    let state_content = Arc::clone(&state);
    let app_weak_content = app.as_weak();
    app.on_show_content(move |full_path: SharedString| {
        let full_path_str = full_path.to_string();
        let state = Arc::clone(&state_content);
        let app_weak = app_weak_content.clone();

        // Background: read index -> write txt -> notepad
        std::thread::spawn(move || {
            match preview::show_preview(&state, &full_path_str) {
                Ok(()) => { /* notepad opened */ }
                Err(msg) => {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = app_weak.upgrade() {
                            app.set_content_dialog_title(SharedString::from(
                                i18n::lang().t("content_fail_title"),
                            ));
                            app.set_content_dialog_text(SharedString::from(msg));
                            app.set_content_dialog_is_pdf(false);
                            app.set_content_dialog_visible(true);
                        }
                    });
                }
            }
        });
    });

    // Content dialog close
    let app_weak_close_content = app.as_weak();
    app.on_close_content(move || {
        if let Some(app) = app_weak_close_content.upgrade() {
            app.set_content_dialog_visible(false);
        }
    });

    // About open
    let app_weak_about = app.as_weak();
    app.on_open_about(move || {
        if let Some(app) = app_weak_about.upgrade() {
            app.set_about_visible(true);
        }
    });

    // About close
    let app_weak_about_close = app.as_weak();
    app.on_close_about(move || {
        if let Some(app) = app_weak_about_close.upgrade() {
            app.set_about_visible(false);
        }
    });

    // Search syntax open
    let app_weak_syntax = app.as_weak();
    app.on_open_search_syntax(move || {
        if let Some(app) = app_weak_syntax.upgrade() {
            app.set_search_syntax_visible(true);
        }
    });

    // Search syntax close
    let app_weak_syntax_close = app.as_weak();
    app.on_close_search_syntax(move || {
        if let Some(app) = app_weak_syntax_close.upgrade() {
            app.set_search_syntax_visible(false);
        }
    });
}

pub fn setup_history_handlers(
    app: &MainWindow,
    search_history_store: Arc<Mutex<Vec<String>>>,
    history_pending_query: Rc<std::cell::RefCell<String>>,
    history_timer: Rc<slint::Timer>,
) {
    // History dropdown toggle
    let app_weak_hist_toggle = app.as_weak();
    app.on_toggle_history_dropdown(move || {
        if let Some(app) = app_weak_hist_toggle.upgrade() {
            let cur = app.get_history_dropdown_visible();
            app.set_history_dropdown_visible(!cur);
        }
    });

    // History dropdown close
    let app_weak_hist_close = app.as_weak();
    app.on_close_history_dropdown(move || {
        if let Some(app) = app_weak_hist_close.upgrade() {
            app.set_history_dropdown_visible(false);
        }
    });

    // Select history: fill query + search
    let app_weak_hist_select = app.as_weak();
    app.on_select_history(move |query: SharedString| {
        if let Some(app) = app_weak_hist_select.upgrade() {
            // set_text doesn't fire edited; set then invoke search
            app.set_search_query_text(query.clone());
            app.set_history_dropdown_visible(false);
            app.invoke_search(
                query,
                app.get_selected_drive(),
                app.get_selected_sort(),
                app.get_selected_order(),
            );
        }
    });

    // Clear history
    let app_weak_hist_clear = app.as_weak();
    let search_history_store_clear = Arc::clone(&search_history_store);
    app.on_clear_history(move || {
        if let Some(app) = app_weak_hist_clear.upgrade() {
            {
                let mut history = search_history_store_clear.lock().unwrap();
                search_history::clear(&mut history);
                let _ = search_history::save(&history);
            }
            // Clear UI list
            let empty: Vec<SharedString> = Vec::new();
            app.set_search_history(ModelRc::from(Rc::new(VecModel::from(empty))));
            app.set_history_dropdown_visible(false);
        }
    });

    // Enter key: save history immediately
    let app_weak_hist_enter = app.as_weak();
    let search_history_store_enter = Arc::clone(&search_history_store);
    let history_pending_query_enter = Rc::clone(&history_pending_query);
    let history_timer_enter = Rc::clone(&history_timer);
    app.on_save_history_now(move |query: SharedString| {
        let q = query.to_string();
        if q.trim().is_empty() {
            return;
        }
        // Cancel 5s delayed write
        history_timer_enter.stop();
        *history_pending_query_enter.borrow_mut() = String::new();
        let mut history = search_history_store_enter.lock().unwrap();
        search_history::add(&mut history, &q);
        let _ = search_history::save(&history);
        if let Some(app) = app_weak_hist_enter.upgrade() {
            app.set_search_history(ModelRc::from(Rc::new(VecModel::from(
                history
                    .iter()
                    .map(|s| SharedString::from(s.as_str()))
                    .collect::<Vec<_>>(),
            ))));
        }
    });
}

pub fn setup_ocr_handlers(
    app: &MainWindow,
    state: Arc<RwLock<Vec<Arc<DriveState>>>>,
    sync_state: Arc<Mutex<SyncState>>,
    sync_interrupt: Arc<AtomicBool>,
    sync_progress: Arc<SyncProgress>,
) {
    // OCR language: open dialog
    let app_weak_ocr = app.as_weak();
    app.on_open_ocr_lang(move || {
        if let Some(app) = app_weak_ocr.upgrade() {
            // Current OCR langs
            let config = config::UserConfig::load();
            let current_langs: Vec<String> = config
                .ocr_languages
                .split('+')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            // Scan tessdata
            let langs = scan_tesseract_languages();

            if langs.is_empty() {
                app.set_lang_dialog_message(SharedString::from(
                    i18n::lang().t("ocr_no_data"),
                ));
            } else {
                app.set_lang_dialog_message(SharedString::from(""));
            }

            // Build options, preselect current
            let options: Vec<LangOption> = langs
                .iter()
                .map(|(code, display)| LangOption {
                    code: SharedString::from(code.clone()),
                    display: SharedString::from(display.clone()),
                    selected: current_langs.contains(code),
                })
                .collect();

            let can_confirm = options.iter().any(|o| o.selected);
            app.set_ocr_lang_options(ModelRc::from(Rc::new(VecModel::from(options))));
            app.set_ocr_lang_can_confirm(can_confirm);
            app.set_lang_dialog_visible(true);
        }
    });

    // OCR language: cancel
    let app_weak_cancel = app.as_weak();
    app.on_cancel_ocr_lang(move || {
        if let Some(app) = app_weak_cancel.upgrade() {
            app.set_lang_dialog_visible(false);
        }
    });

    // Toggle lang selection
    let app_weak_toggle = app.as_weak();
    app.on_toggle_lang(move |index: i32| {
        if let Some(app) = app_weak_toggle.upgrade() {
            let options = app.get_ocr_lang_options();
            let mut items: Vec<LangOption> = Vec::new();
            for i in 0..options.row_count() {
                let mut item = options.row_data(i).unwrap_or_else(|| LangOption {
                    code: SharedString::from(""),
                    display: SharedString::from(""),
                    selected: false,
                });
                if i as i32 == index {
                    item.selected = !item.selected;
                }
                items.push(item);
            }
            let can_confirm = items.iter().any(|i| i.selected);
            app.set_ocr_lang_options(ModelRc::from(Rc::new(VecModel::from(items))));
            app.set_ocr_lang_can_confirm(can_confirm);
        }
    });

    // Confirm OCR lang: save -> reset PDF index -> resync
    let state_confirm = Arc::clone(&state);
    let sync_state_confirm = Arc::clone(&sync_state);
    let sync_interrupt_confirm = Arc::clone(&sync_interrupt);
    let sync_progress_confirm = Arc::clone(&sync_progress);
    let app_weak_confirm = app.as_weak();
    app.on_confirm_ocr_lang(move || {
        let app_weak = app_weak_confirm.clone();
        let app = match app_weak.upgrade() {
            Some(a) => a,
            None => return,
        };

        // 1. Collect selected langs
        let options = app.get_ocr_lang_options();
        let mut selected_codes: Vec<String> = Vec::new();
        for i in 0..options.row_count() {
            if let Some(item) = options.row_data(i) {
                if item.selected {
                    selected_codes.push(item.code.to_string());
                }
            }
        }
        if selected_codes.is_empty() {
            return;
        }
        let lang_str = selected_codes.join("+");

        // 2. Close dialog
        app.set_lang_dialog_visible(false);

        // 3. Save config
        let mut config = config::UserConfig::load();
        config.ocr_languages = lang_str.clone();
        let _ = config.save();

        // 4. Can start sync?
        let can_start = {
            let ss = sync_state_confirm.lock().unwrap_or_else(|e| e.into_inner());
            !ss.sync_running && ss.init_done
        };
        if !can_start {
            let msg = {
                let ss = sync_state_confirm.lock().unwrap_or_else(|e| e.into_inner());
                if !ss.init_done {
                    i18n::lang().t("ocr_init_busy")
                } else {
                    i18n::lang().t("ocr_syncing")
                }
            };
            app.set_status_text(SharedString::from(msg));
            return;
        }

        // 5. Set sync flag
        {
            let mut ss = sync_state_confirm.lock().unwrap_or_else(|e| e.into_inner());
            ss.sync_running = true;
        }

        // 6. Reset PDF index per drive
        let mut total_reset = 0;
        let state_snapshot = state_confirm.read().unwrap().clone();
        for ds in state_snapshot.iter() {
            let db_guard = ds.db.lock().unwrap_or_else(|e| e.into_inner());
            match db_guard.reset_pdf_for_reindex() {
                Ok(count) => {
                    total_reset += count;
                    println!("[OCR] [{}:] reset {} PDF file indexes", ds.drive, count);
                }
                Err(e) => {
                    eprintln!("[OCR] [{}:] failed to reset PDF index: {}", ds.drive, e);
                }
            }
        }
        println!(
            "[OCR] reset {} PDF files total, rebuilding index with language [{}]",
            total_reset, lang_str
        );

        // 7. Update UI
        app.set_sync_status(SharedString::from(i18n::lang().tr(
            "ocr_rebuilding",
            &[lang_str.as_str(), total_reset.to_string().as_str()],
        )));

        // 8. Resync in background (only PDF re-extracted)
        let state_sync = Arc::clone(&state_confirm);
        let sync_state_sync = Arc::clone(&sync_state_confirm);
        let sync_progress_sync = Arc::clone(&sync_progress_confirm);
        let app_weak_sync = app_weak.clone();
        let lang_str_sync = lang_str.clone();
        let sync_interrupt_sync = Arc::clone(&sync_interrupt_confirm);
        std::thread::spawn(move || {
            let lang_str_for_ui = lang_str_sync.clone();

            let result = init::sync_all_drives(
                Arc::clone(&state_sync),
                None,
                Some(sync_progress_sync),
                lang_str_sync,
                true, // manual rebuild, retry failed
                sync_interrupt_sync,
            );

            // Clear sync flag
            {
                let mut ss = sync_state_sync.lock().unwrap_or_else(|e| e.into_inner());
                ss.sync_running = false;
            }

            // UI update
            let ui_msg = match &result {
                Ok(msg) => {
                    i18n::lang().tr("ocr_changed", &[lang_str_for_ui.as_str(), msg.as_str()])
                }
                Err(e) => {
                    i18n::lang().tr("ocr_rebuild_fail", &[e.to_string().as_str()])
                }
            };
            let app_weak = app_weak_sync.clone();
            slint::invoke_from_event_loop(move || {
                if let Some(app) = app_weak.upgrade() {
                    app.set_status_text(SharedString::from(ui_msg));
                }
            })
            .ok();
        });
    });
}

pub fn setup_extractor_config_handlers(
    app: &MainWindow,
    state: Arc<RwLock<Vec<Arc<DriveState>>>>,
    sync_state: Arc<Mutex<SyncState>>,
    sync_interrupt: Arc<AtomicBool>,
    sync_progress: Arc<SyncProgress>,
) {
    // Open extractor config dialog
    let app_weak_extcfg = app.as_weak();
    app.on_open_extractor_config(move || {
        if let Some(app) = app_weak_extcfg.upgrade() {
            let config = config::UserConfig::load();
            let ext_cfg = &config.extractor;

            // Built-in ext toggle states
            let disabled = &ext_cfg.disabled_extensions;
            app.set_ext_builtin_xlsx(!disabled.contains(&"xlsx".to_string()));
            app.set_ext_builtin_xls(!disabled.contains(&"xls".to_string()));
            app.set_ext_builtin_xlsb(!disabled.contains(&"xlsb".to_string()));
            app.set_ext_builtin_docx(!disabled.contains(&"docx".to_string()));
            app.set_ext_builtin_doc(!disabled.contains(&"doc".to_string()));
            app.set_ext_builtin_pptx(!disabled.contains(&"pptx".to_string()));
            app.set_ext_builtin_ppt(!disabled.contains(&"ppt".to_string()));
            app.set_ext_builtin_pdf(!disabled.contains(&"pdf".to_string()));

            // Text extensions
            app.set_ext_text_input(SharedString::from(ext_cfg.text_extensions.join(",")));

            // Custom commands
            let cmds: Vec<ExtCommand> = ext_cfg
                .unknown_commands
                .iter()
                .map(|c| ExtCommand {
                    extension: SharedString::from(c.extension.clone()),
                    command: SharedString::from(c.command.clone()),
                })
                .collect();
            app.set_ext_unknown_commands(ModelRc::from(Rc::new(VecModel::from(cmds))));

            // Clear new command input
            app.set_ext_new_ext(SharedString::from(""));
            app.set_ext_new_cmd(SharedString::from(""));

            app.set_extractor_dialog_visible(true);
        }
    });

    // Close extractor config dialog
    let app_weak_close_extcfg = app.as_weak();
    app.on_close_extractor_config(move || {
        if let Some(app) = app_weak_close_extcfg.upgrade() {
            app.set_extractor_dialog_visible(false);
        }
    });

    // Add custom command
    let app_weak_add_cmd = app.as_weak();
    app.on_add_unknown_command(move || {
        if let Some(app) = app_weak_add_cmd.upgrade() {
            let new_ext = app
                .get_ext_new_ext()
                .to_string()
                .trim()
                .trim_start_matches('.')
                .to_string();
            let new_cmd = app.get_ext_new_cmd().to_string().trim().to_string();

            if new_ext.is_empty() || new_cmd.is_empty() {
                return;
            }

            let mut cmds: Vec<ExtCommand> = Vec::new();
            let existing = app.get_ext_unknown_commands();
            for i in 0..existing.row_count() {
                if let Some(c) = existing.row_data(i) {
                    cmds.push(c);
                }
            }
            cmds.push(ExtCommand {
                extension: SharedString::from(new_ext),
                command: SharedString::from(new_cmd),
            });
            app.set_ext_unknown_commands(ModelRc::from(Rc::new(VecModel::from(cmds))));

            // Clear input
            app.set_ext_new_ext(SharedString::from(""));
            app.set_ext_new_cmd(SharedString::from(""));
        }
    });

    // Remove custom command
    let app_weak_remove_cmd = app.as_weak();
    app.on_remove_unknown_command(move |index: i32| {
        if let Some(app) = app_weak_remove_cmd.upgrade() {
            let mut cmds: Vec<ExtCommand> = Vec::new();
            let existing = app.get_ext_unknown_commands();
            for i in 0..existing.row_count() {
                if i as i32 != index {
                    if let Some(c) = existing.row_data(i) {
                        cmds.push(c);
                    }
                }
            }
            app.set_ext_unknown_commands(ModelRc::from(Rc::new(VecModel::from(cmds))));
        }
    });

    // Format status text: truncate >80 chars, collapse newlines
    app.on_format_status_text(|text: slint::SharedString| -> slint::SharedString {
        let s = text.as_str().replace('\n', " ").replace('\r', " ");
        if s.len() > 80 {
            let truncated: String = s.chars().take(77).collect();
            slint::SharedString::from(format!("{}...", truncated))
        } else {
            slint::SharedString::from(s)
        }
    });

    // Save extractor config
    let state_extcfg = Arc::clone(&state);
    let sync_state_extcfg = Arc::clone(&sync_state);
    let sync_interrupt_extcfg = Arc::clone(&sync_interrupt);
    let sync_progress_extcfg = Arc::clone(&sync_progress);
    let app_weak_extcfg_save = app.as_weak();
    app.on_save_extractor_config(move || {
        let app_weak = app_weak_extcfg_save.clone();
        let app = match app_weak.upgrade() {
            Some(a) => a,
            None => return,
        };

        let mut config = config::UserConfig::load();

        // Built-in ext states
        let mut disabled: Vec<String> = Vec::new();
        if !app.get_ext_builtin_xlsx() {
            disabled.push("xlsx".to_string());
        }
        if !app.get_ext_builtin_xls() {
            disabled.push("xls".to_string());
        }
        if !app.get_ext_builtin_xlsb() {
            disabled.push("xlsb".to_string());
        }
        if !app.get_ext_builtin_docx() {
            disabled.push("docx".to_string());
        }
        if !app.get_ext_builtin_doc() {
            disabled.push("doc".to_string());
        }
        if !app.get_ext_builtin_pptx() {
            disabled.push("pptx".to_string());
        }
        if !app.get_ext_builtin_ppt() {
            disabled.push("ppt".to_string());
        }
        if !app.get_ext_builtin_pdf() {
            disabled.push("pdf".to_string());
        }
        config.extractor.disabled_extensions = disabled;

        // Text extensions
        let text_input = app.get_ext_text_input().to_string();
        config.extractor.text_extensions = text_input
            .split(',')
            .map(|s| s.trim().trim_start_matches('.').to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        // Custom commands
        let mut unknown_cmds: Vec<config::UnknownCommand> = Vec::new();
        let existing = app.get_ext_unknown_commands();
        for i in 0..existing.row_count() {
            if let Some(c) = existing.row_data(i) {
                unknown_cmds.push(config::UnknownCommand {
                    extension: c.extension.to_string().trim_start_matches('.').to_lowercase(),
                    command: c.command.to_string(),
                });
            }
        }
        config.extractor.unknown_commands = unknown_cmds;

        // Save
        match config.save() {
            Ok(()) => {
                app.set_extractor_dialog_visible(false);

                // Interrupt running sync if any
                let is_syncing = {
                    let ss = sync_state_extcfg.lock().unwrap_or_else(|e| e.into_inner());
                    ss.sync_running
                };

                if is_syncing {
                    // Signal interrupt
                    sync_interrupt_extcfg.store(true, Ordering::Relaxed);
                    app.set_status_text(SharedString::from(
                        i18n::lang().t("ext_saved_resync"),
                    ));

                    // Wait for sync to exit
                    loop {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        let ss = sync_state_extcfg.lock().unwrap_or_else(|e| e.into_inner());
                        if !ss.sync_running {
                            break;
                        }
                    }
                    // Reset interrupt flag
                    sync_interrupt_extcfg.store(false, Ordering::Relaxed);

                    // Start new sync
                    let ss = sync_state_extcfg.clone();
                    {
                        let mut s = ss.lock().unwrap_or_else(|e| e.into_inner());
                        s.sync_running = true;
                    }
                    let state_sync = Arc::clone(&state_extcfg);
                    let sync_state_sync = Arc::clone(&sync_state_extcfg);
                    let sync_progress_sync = Arc::clone(&sync_progress_extcfg);
                    let sync_interrupt_sync = Arc::clone(&sync_interrupt_extcfg);
                    let app_weak_sync = app_weak.clone();
                    let ocr_lang = config::UserConfig::load().ocr_languages;
                    std::thread::spawn(move || {
                        let result = init::sync_all_drives(
                            Arc::clone(&state_sync),
                            None,
                            Some(sync_progress_sync),
                            ocr_lang,
                            true,
                            sync_interrupt_sync,
                        );
                        let mut ss = sync_state_sync.lock().unwrap_or_else(|e| e.into_inner());
                        ss.sync_running = false;
                        let app_weak = app_weak_sync.clone();
                        let msg = match result {
                            Ok(m) => m,
                            Err(e) => i18n::lang().tr("sync_failed", &[e.to_string().as_str()]),
                        };
                        slint::invoke_from_event_loop(move || {
                            if let Some(app) = app_weak.upgrade() {
                                app.set_status_text(SharedString::from(msg));
                            }
                        })
                        .ok();
                    });
                } else {
                    app.set_status_text(SharedString::from(i18n::lang().t("ext_saved")));
                }
            }
            Err(e) => {
                app.set_status_text(SharedString::from(i18n::lang().tr(
                    "ext_save_fail",
                    &[e.to_string().as_str()],
                )));
            }
        }
    });
}

/// Per-window hide behavior: Esc / X hides to tray (records hide time for "most recent")
pub fn setup_window_hide_behavior(app: &MainWindow) {
    // Esc minimizes to tray (.slint key-pressed)
    let app_weak_esc = app.as_weak();
    app.on_minimize_to_tray(move || {
        if let Some(app) = app_weak_esc.upgrade() {
            crate::win_manager::mark_hidden(&app);
            let _ = app.window().hide();
        }
    });

    // X hides to tray instead of quitting
    let app_weak_x = app.as_weak();
    app.window().on_close_requested(move || {
        if let Some(app) = app_weak_x.upgrade() {
            crate::win_manager::mark_hidden(&app);
        }
        slint::CloseRequestResponse::HideWindow
    });
}

/// Tray icon + menu item handles, kept alive so the tray can be re-localized
/// at runtime (tooltip + context menu texts) without restarting the app.
///
/// Stored in a `thread_local!`: `tray_icon::TrayIcon` wraps `Rc<RefCell<..>>`
/// (not `Send`), and both the tray creation and the language-confirm callback
/// run on the same UI thread, so thread-local is the right container.
struct TrayRefs {
    icon: tray_icon::TrayIcon,
    open_item: tray_icon::menu::MenuItem,
    exit_item: tray_icon::menu::MenuItem,
}

thread_local! {
    static TRAY: RefCell<Option<TrayRefs>> = RefCell::new(None);
}

/// Re-localize the tray tooltip and context menu after a language switch.
/// Must be called from the UI thread (same thread that created the tray).
pub fn update_tray_language() {
    TRAY.with(|tray| {
        if let Some(t) = tray.borrow().as_ref() {
            let lang = i18n::lang();
            let _ = t.icon.set_tooltip(Some(lang.t("tray_tooltip")));
            t.open_item.set_text(lang.t("tray_open"));
            t.exit_item.set_text(lang.t("tray_exit"));
        }
    });
}

/// System tray icon (created once). "Open" / double-click activates the most recent window.
pub fn setup_system_tray() {
    // Load tray icon (embedded at compile time)
    let icon_bytes = include_bytes!("../assets/app-256.png");
    let icon_image = image::load_from_memory(icon_bytes)
        .expect("failed to load tray icon")
        .into_rgba8();
    let (icon_w, icon_h) = icon_image.dimensions();
    let tray_icon_img =
        tray_icon::Icon::from_rgba(icon_image.into_raw(), icon_w, icon_h).expect("failed to create tray icon");

    // Context menu: open / exit
    let tray_menu = tray_icon::menu::Menu::new();
    let open_item = tray_icon::menu::MenuItem::with_id("open", &i18n::lang().t("tray_open"), true, None);
    let exit_item = tray_icon::menu::MenuItem::with_id("exit", &i18n::lang().t("tray_exit"), true, None);
    tray_menu.append(&open_item).ok();
    tray_menu
        .append(&tray_icon::menu::PredefinedMenuItem::separator())
        .ok();
    tray_menu.append(&exit_item).ok();

    let tray_icon = tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip(&i18n::lang().t("tray_tooltip"))
        .with_icon(tray_icon_img)
        .with_menu_on_left_click(false) // double-click fires DoubleClick only
        .build()
        .expect("failed to create tray icon");

    // Keep the handles alive for runtime re-localization on language switch.
    TRAY.with(|tray| {
        *tray.borrow_mut() = Some(TrayRefs {
            icon: tray_icon,
            open_item: open_item.clone(),
            exit_item: exit_item.clone(),
        });
    });

    // Double-click tray -> activate most recent window
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event: tray_icon::TrayIconEvent| {
        if let tray_icon::TrayIconEvent::DoubleClick { .. } = event {
            println!("[tray] double-click received");
            if let Err(e) = slint::invoke_from_event_loop(move || {
                crate::win_manager::activate_most_recent();
            }) {
                eprintln!("[tray] invoke_from_event_loop failed: {}", e);
            }
        }
    }));

    // Menu events: open / exit
    tray_icon::menu::MenuEvent::set_event_handler(Some(move |event: tray_icon::menu::MenuEvent| {
        let id = event.id.0.clone();
        slint::invoke_from_event_loop(move || {
            match id.as_str() {
                "open" => {
                    crate::win_manager::activate_most_recent();
                }
                "exit" => {
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        })
        .ok();
    }));
}
