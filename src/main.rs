//! EveryDoc - full-text doc search
//! Main entry: per-drive index, portable drive support

// Hide console in release; keep in debug
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod app_state;
mod cli;
mod config;
mod db;
mod i18n;
mod device_monitor;
mod extractor;
mod helper;
mod indexer;
mod init;
mod preview;
mod resources;
mod scanner;
mod search_history;
mod shell;
mod ui_handlers;
mod utils;
mod win_manager;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use app_state::{open_all_drives, refresh_drive_options_if_changed, CachedResults, SyncState};
use init::{DriveState, SyncProgress};
use utils::init_logger;

/// Shared context for creating additional search windows
#[derive(Clone)]
struct AppContext {
    state: Arc<RwLock<Vec<Arc<DriveState>>>>,
    sync_state: Arc<Mutex<SyncState>>,
    sync_interrupt: Arc<AtomicBool>,
    sync_progress: Arc<SyncProgress>,
    search_history_store: Arc<Mutex<Vec<String>>>,
    windows: Rc<RefCell<Vec<MainWindow>>>,
}

/// Initial sync status from DB indexed counts
fn indexed_count_status(state: &Arc<RwLock<Vec<Arc<DriveState>>>>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut total = 0usize;
    let state_snapshot = state.read().unwrap().clone();
    for ds in state_snapshot.iter() {
        let cnt = ds
            .db
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .count_indexed()
            .unwrap_or(0);
        total += cnt;
        parts.push(format!("{}:{}", ds.drive, cnt));
    }
    if total > 0 {
        i18n::lang().tr(
            "indexed_count",
            &[total.to_string().as_str(), parts.join(" | ").as_str()],
        )
    } else {
        i18n::lang().t("status_no_index")
    }
}

/// Focus the search box shortly after a window is shown
fn focus_search_later(app_weak: slint::Weak<MainWindow>) {
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(100),
        move || {
            if let Some(app) = app_weak.upgrade() {
                app.invoke_focus_search();
            }
        },
    );
    std::mem::forget(timer);
}

/// Create a fully-wired search window (main window or an additional one).
/// Per-window state: cached results / search id counter / history timer (windows are independent).
/// Shared state: drives, sync flags, history store.
fn create_search_window(ctx: &AppContext) -> MainWindow {
    let app = MainWindow::new().expect("Failed to create UI window");

    // ===== User config =====
    let user_config = config::UserConfig::load();
    app.set_col_name_width(user_config.col_name_width);
    app.set_col_path_width(user_config.col_path_width);
    app.set_col_size_width(user_config.col_size_width);
    app.set_col_time_width(user_config.col_time_width);
    app.set_app_version(SharedString::from(env!("CARGO_PKG_VERSION")));

    // ===== Search history (shared store, max 20) =====
    {
        let history = ctx.search_history_store.lock().unwrap();
        app.set_search_history(ModelRc::from(Rc::new(VecModel::from(
            history
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect::<Vec<_>>(),
        ))));
    }

    // ===== i18n: fill static strings, option arrays, drive/dir labels =====
    ui_handlers::apply_translations(&app, &ctx.state);

    // ===== Initial status =====
    app.set_status_text(SharedString::from(i18n::lang().t("status_ready")));
    app.set_sync_status(SharedString::from(indexed_count_status(&ctx.state)));

    // ===== Rotating help tip (random pick; 30s rotation wired via a Slint Timer) =====
    ui_handlers::setup_help_tip_handler(&app);

    // ===== Per-window state =====
    let cached_results = Arc::new(Mutex::new(CachedResults {
        results: Vec::new(),
        search_elapsed: 0.0,
        search_query: String::new(),
    }));
    let search_id_counter = Arc::new(AtomicU64::new(0));
    let history_pending_query = Rc::new(RefCell::new(String::new()));
    let history_timer = Rc::new(slint::Timer::default());

    // ===== Handlers =====
    ui_handlers::setup_search_handler(
        &app,
        Arc::clone(&ctx.state),
        Arc::clone(&cached_results),
        Arc::clone(&search_id_counter),
        Arc::clone(&ctx.search_history_store),
        Rc::clone(&history_pending_query),
        Rc::clone(&history_timer),
    );
    ui_handlers::setup_file_handlers(&app);
    ui_handlers::setup_view_and_filter_handlers(&app, Arc::clone(&cached_results));
    ui_handlers::setup_dialog_handlers(&app, Arc::clone(&ctx.state));
    ui_handlers::setup_language_handlers(&app, Arc::clone(&ctx.state), Rc::clone(&ctx.windows));
    ui_handlers::setup_history_handlers(
        &app,
        Arc::clone(&ctx.search_history_store),
        Rc::clone(&history_pending_query),
        Rc::clone(&history_timer),
    );
    ui_handlers::setup_ocr_handlers(
        &app,
        Arc::clone(&ctx.state),
        Arc::clone(&ctx.sync_state),
        Arc::clone(&ctx.sync_interrupt),
        Arc::clone(&ctx.sync_progress),
    );
    ui_handlers::setup_extractor_config_handlers(
        &app,
        Arc::clone(&ctx.state),
        Arc::clone(&ctx.sync_state),
        Arc::clone(&ctx.sync_interrupt),
        Arc::clone(&ctx.sync_progress),
    );
    ui_handlers::setup_window_hide_behavior(&app);

    // ===== Menu: new search window =====
    {
        let ctx_new = ctx.clone();
        app.on_new_search_window(move || {
            let new_app = create_search_window(&ctx_new);
            let _ = new_app.show();
            win_manager::register_window_deferred(new_app.as_weak());
            focus_search_later(new_app.as_weak());
            ctx_new.windows.borrow_mut().push(new_app);
        println!(
            "[window] created new search window, total now {}",
            ctx_new.windows.borrow().len()
        );
        });
    }

    app
}

fn main() {
    // ===== CLI entry: `EveryDoc.exe <query words>` =====
    // Standalone console mode: always searches the indexes directly and prints
    // the results — never launches or forwards to the GUI. `--help` prints
    // usage. Without arguments the normal GUI starts below.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h" || a == "/?") {
        cli::print_help();
    }
    if !args.is_empty() {
        let query = args.join(" ").trim().to_string();
        if !query.is_empty() {
            // Read-only search over the indexes, print, exit. Never returns.
            cli::run_cli(&query);
        }
    }

    // ===== Single instance: a second launch activates the most recent window of the running instance =====
    if !win_manager::acquire_single_instance() {
        win_manager::notify_first_instance_and_exit();
    }
    win_manager::start_ipc_listener();

    init_logger();

    // ===== i18n: resolve + load the startup language (auto-detect if unset) =====
    i18n::init_language(&config::UserConfig::load().language);

    // Clean preview cache (older than 7 days)
    preview::cleanup_preview_cache();

    // Configure rayon pool (CPU-aware)
    let cpu_plan = resources::cpu_plan();

    // CPUs - 2, reserve for main + UI
    rayon::ThreadPoolBuilder::new()
        .num_threads(cpu_plan.extractor_threads)
        .start_handler(|_| resources::lower_current_thread_priority())
        .build_global()
        .unwrap_or_else(|e| {
            eprintln!("[warn] failed to configure thread pool: {}, using defaults", e);
        });

    println!("[startup] EveryDoc - document full-text search (Excel/Word/PPT/PDF)");
    println!(
        "[startup] parallel threads: {} (CPU cores: {})",
        cpu_plan.extractor_threads, cpu_plan.total_cores
    );
    println!("[startup] data store: .everydoc_index/ at each drive root (drive-relative paths for portable drives)");
    let boot_time = Instant::now();

    println!("[startup] scanning available drives...");
    let drives = open_all_drives();

    if drives.is_empty() {
        eprintln!("[error] no available drives detected, check disk connection");
        return;
    }

    println!(
        "[startup] {} drives ready ({:.1}s)",
        drives.len(),
        boot_time.elapsed().as_secs_f64()
    );

    let state = Arc::new(RwLock::new(drives));
    let sync_progress = Arc::new(SyncProgress::new());
    let sync_state = Arc::new(Mutex::new(SyncState {
        sync_running: true,
        init_done: false,
    }));

    // Sync interrupt flag: set true to abort running sync
    let sync_interrupt = Arc::new(AtomicBool::new(false));

    // Device monitor: sync on USB plug/unplug
    device_monitor::start_device_monitor();

    // ===== Load search history (shared store, max 20) =====
    let search_history_store = Arc::new(Mutex::new(search_history::load()));

    // ===== Shared context + main window =====
    let ctx = AppContext {
        state: Arc::clone(&state),
        sync_state: Arc::clone(&sync_state),
        sync_interrupt: Arc::clone(&sync_interrupt),
        sync_progress: Arc::clone(&sync_progress),
        search_history_store: Arc::clone(&search_history_store),
        windows: Rc::new(RefCell::new(Vec::new())),
    };

    let app = create_search_window(&ctx);

    // Show ready on boot
    println!(
        "[startup] system ready, total startup time {:.1}s",
        boot_time.elapsed().as_secs_f64()
    );

    // ===== Init thread =====
    let state_init = Arc::clone(&state);
    let sync_state_init = Arc::clone(&sync_state);
    let sync_interrupt_init = Arc::clone(&sync_interrupt);
    let sync_progress_init = Arc::clone(&sync_progress);
    std::thread::spawn(move || {
        let ocr_lang_init = config::UserConfig::load().ocr_languages;
        match init::run_initialization(
            Arc::clone(&state_init),
            Some(sync_progress_init),
            ocr_lang_init,
            sync_interrupt_init,
        ) {
            Ok(msg) => {
                let full_msg = format!("{}", msg);
                println!("[init] {}", full_msg);

                // Mark init done
                let mut ss = sync_state_init.lock().unwrap_or_else(|e| e.into_inner());
                ss.init_done = true;
                ss.sync_running = false;
            }
            Err(e) => {
                eprintln!("[init] failed: {}", e);
                {
                    let mut ss = sync_state_init.lock().unwrap_or_else(|e| e.into_inner());
                    ss.sync_running = false;
                }
                slint::invoke_from_event_loop(move || {
                    win_manager::for_each_window(|w| {
                        w.set_sync_status(SharedString::from(i18n::lang().tr(
                        "init_failed",
                        &[e.as_str()],
                    )));
                    });
                })
                .ok();
            }
        }
    });

    // ===== Auto-sync thread =====
    let state_auto = Arc::clone(&state);
    let sync_state_auto = Arc::clone(&sync_state);
    let sync_progress_auto = Arc::clone(&sync_progress);
    let sync_interrupt_auto = Arc::clone(&sync_interrupt);
    std::thread::spawn(move || {
        // Wait for init
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let ss = sync_state_auto.lock().unwrap_or_else(|e| e.into_inner());
            if ss.init_done {
                break;
            }
        }

        loop {
            let wait_start = Instant::now();
            loop {
                if device_monitor::take_device_changed() {
                    break;
                }
                if wait_start.elapsed() >= std::time::Duration::from_secs(5) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }

            // Skip if syncing
            {
                let ss = sync_state_auto.lock().unwrap_or_else(|e| e.into_inner());
                if ss.sync_running {
                    continue;
                }
            }

            // Set sync flag
            {
                let mut ss = sync_state_auto.lock().unwrap_or_else(|e| e.into_inner());
                ss.sync_running = true;
            }

            // Full query + diff
            let sync_progress = Arc::clone(&sync_progress_auto);
            let ocr_lang_auto = config::UserConfig::load().ocr_languages;
            let sync_interrupt_auto_inner = Arc::clone(&sync_interrupt_auto);
            let _msg = match init::sync_all_drives(
                Arc::clone(&state_auto),
                None,
                Some(sync_progress),
                ocr_lang_auto,
                false, // timed/event sync, no retry
                sync_interrupt_auto_inner,
            ) {
                Ok(msg) => msg,
                Err(e) => {
                    eprintln!("[auto-sync] sync failed: {}", e);
                    String::new()
                }
            };

            // Clear sync flag
            {
                let mut ss = sync_state_auto.lock().unwrap_or_else(|e| e.into_inner());
                ss.sync_running = false;
            }
        }
    });

    // ===== Progress timer (updates all windows) =====
    let sync_progress_timer = Arc::clone(&sync_progress);
    let state_timer = Arc::clone(&state);
    let windows_timer = Rc::clone(&ctx.windows);
    let progress_timer = slint::Timer::default();
    let tick_count = Arc::new(AtomicU64::new(0));
    let timer_handle = Arc::new(progress_timer);
    let phase2_data = Arc::new(Mutex::new(Some((
        Arc::clone(&sync_progress),
        Arc::clone(&state),
        Rc::clone(&ctx.windows),
    ))));
    let timer_clone = Arc::clone(&timer_handle);
    let phase2_data_clone = Arc::clone(&phase2_data);
    timer_handle.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(1),
        move || {
            let status = sync_progress_timer.format_status();
            let windows_ref = windows_timer.borrow();
            if !status.is_empty() {
                for w in windows_ref.iter() {
                    w.set_sync_status(SharedString::from(status.clone()));
                }
            }
            // Refresh drive options
            for w in windows_ref.iter() {
                refresh_drive_options_if_changed(w, &state_timer);
            }
            let n = tick_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            // After 20 ticks, switch to 5s
            if n == 20 {
                if let Some((sp, st, ws)) = phase2_data_clone.lock().unwrap().take() {
                    timer_clone.stop();
                    timer_clone.start(
                        slint::TimerMode::Repeated,
                        std::time::Duration::from_secs(5),
                        move || {
                            let status = sp.format_status();
                            let windows_ref = ws.borrow();
                            if !status.is_empty() {
                                for w in windows_ref.iter() {
                                    w.set_sync_status(SharedString::from(status.clone()));
                                }
                            }
                            // Refresh drive options
                            for w in windows_ref.iter() {
                                refresh_drive_options_if_changed(w, &st);
                            }
                        },
                    );
                }
            }
        },
    );

    // ===== System tray (single icon; open activates most recent window) =====
    ui_handlers::setup_system_tray();

    // Show + register main window (HWND appears after the first event loop iteration)
    let _ = app.show();
    win_manager::register_window_deferred(app.as_weak());
    focus_search_later(app.as_weak());
    ctx.windows.borrow_mut().push(app);

    let _ = slint::run_event_loop_until_quit();

    // Stop device monitor (WM_QUIT)
    device_monitor::stop_device_monitor();

    // Close IndexWriters on exit
    println!("[shutdown] saving index...");
    let state_snapshot = state.read().unwrap().clone();
    for ds in state_snapshot.iter() {
        let available = matches!(ds.check_available(), init::DriveAvailability::Available);

        if !available {
            let mut indexer = ds.indexer.lock().unwrap_or_else(|e| e.into_inner());
            println!("[shutdown] [{}:] drive unavailable, force-closing", ds.drive);
            indexer.force_close();
            continue;
        }

        // Try lock up to 500ms
        let deadline = Instant::now() + std::time::Duration::from_millis(500);
        loop {
            if let Ok(mut indexer) = ds.indexer.try_lock() {
                println!("[shutdown] [{}:] quick commit and close", ds.drive);
                indexer.commit_and_forget();
                break;
            }
            if Instant::now() >= deadline {
                // Timeout: blocking lock then force_close
                let mut indexer = ds.indexer.lock().unwrap_or_else(|e| e.into_inner());
                println!("[shutdown] [{}:] lock timeout, force-closing", ds.drive);
                indexer.force_close();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    println!("[shutdown] index saved, exiting");
}
