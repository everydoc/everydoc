//! Index initialization module

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// Drive availability check result
/// Distinguishes different drive issues for proper UI feedback
pub enum DriveAvailability {
    /// Drive available, index accessible
    Available,
    /// Previously invalidated, permanently unavailable
    Invalidated,
    /// Drive currently unavailable, just detected
    NowUnavailable(char),
}

use rayon::prelude::*;
use rayon::ThreadPoolBuilder;

use crate::db::Database;
use crate::extractor;
use crate::i18n;
use crate::indexer::DriveIndexer;
use crate::resources::{self, BackgroundPriorityGuard};
use crate::scanner::{strip_drive_prefix, DocFileEntry, EverythingClient};
use std::time::Instant;

// ==================== Sync Progress (cross-thread shared) ====================

/// Sync progress state, written by sync thread, read by UI timer every 5s
pub struct SyncProgress {
    entries: Mutex<Vec<DriveProgressEntry>>,
    pub running: AtomicBool,
}

struct DriveProgressEntry {
    drive: char,
    /// Everything scanned doc count for this drive
    total_scan: usize,
    /// Incremental pending (to_add + to_update)
    incremental: usize,
    /// Incremental processed (atomic counter)
    processed: Arc<AtomicUsize>,
}

impl DriveProgressEntry {
    /// Indexed = total - incremental pending
    fn indexed(&self) -> usize {
        self.total_scan.saturating_sub(self.incremental)
    }
}

impl SyncProgress {
    pub fn new() -> Self {
        SyncProgress {
            entries: Mutex::new(Vec::new()),
            running: AtomicBool::new(false),
        }
    }

    /// Register all drives at once (single lock, atomic).
    /// Ensures UI timer sees either empty or all drives — no partial state.
    ///
    /// Tuple: (drive, total_scan, incremental_pending)
    pub fn register_all(&self, drives: &[(char, usize, usize)]) -> Vec<Arc<AtomicUsize>> {
        let mut entries = self.entries.lock().unwrap();
        entries.clear();
        let mut counters = Vec::with_capacity(drives.len());
        for &(drive, total_scan, incremental) in drives {
            let processed = Arc::new(AtomicUsize::new(0));
            counters.push(processed.clone());
            entries.push(DriveProgressEntry {
                drive,
                total_scan,
                incremental,
                processed,
            });
        }
        self.running.store(true, Ordering::Release);
        counters
    }

    /// Mark sync complete
    pub fn complete(&self) {
        self.running.store(false, Ordering::Release);
    }

    /// Format as UI status bar string
    /// e.g. `Indexing... 920/1000 (92.0%) | C:920/1000 | D:500/500`
    pub fn format_status(&self) -> String {
        let entries = self.entries.lock().unwrap();
        if entries.is_empty() {
            return String::new();
        }
        let total_scan: usize = entries.iter().map(|e| e.total_scan).sum();
        let incremental: usize = entries.iter().map(|e| e.incremental).sum();
        let processed: usize = entries
            .iter()
            .map(|e| e.processed.load(Ordering::Relaxed))
            .sum();
        let indexed = total_scan.saturating_sub(incremental);
        let done = indexed + processed;
        let pct = if total_scan > 0 {
            let raw = done as f64 / total_scan as f64 * 100.0;
            // Cap at 99.9% when not done, avoid rounding e.g. 4748/4749 → 100.0%
            if done < total_scan {
                raw.min(99.9)
            } else {
                raw
            }
        } else {
            0.0
        };
        let prefix = if self.running.load(Ordering::Acquire) {
            i18n::lang().t("sync_indexing")
        } else {
            i18n::lang().t("sync_done")
        };
        let mut parts = vec![format!(
            "{} {}/{} ({:.1}%)",
            prefix, done, total_scan, pct
        )];
        for e in entries.iter() {
            let e_done = e.indexed() + e.processed.load(Ordering::Relaxed);
            parts.push(format!("{}:{}/{}", e.drive, e_done, e.total_scan));
        }
        parts.join(" | ")
    }
}

// ==================== Drive State ====================
pub struct DriveState {
    pub drive: char,
    pub db: Mutex<Database>,
    pub indexer: Mutex<DriveIndexer>,
    /// Drive invalidated flag (set true when drive unavailable, permanent).
    ///
    /// Tantivy mmaps segment files; after drive removal, mmap regions become invalid.
    /// Even if drive returns, `reader.reload()` won't re-mmap (segment version unchanged,
    /// no new searcher created). Old searcher touches dead mmap → SIGSEGV.
    /// Once invalidated, skip permanently; user must restart to reopen that drive's index.
    invalidated: AtomicBool,
}

impl DriveState {
    pub fn open(drive: char) -> Result<Self, String> {
        let everydoc_index = PathBuf::from(format!("{}:\\.everydoc_index", drive));
        std::fs::create_dir_all(&everydoc_index)
            .map_err(|e| format!("Failed to create {}: {}", everydoc_index.display(), e))?;

        let db = Database::open(&everydoc_index.join("metadata.db"))?;
        let indexer = DriveIndexer::new(&everydoc_index.join("tantivy_index"))
            .map_err(|e| format!("Index initialization failed: {}", e))?;

        Ok(DriveState {
            drive,
            db: Mutex::new(db),
            indexer: Mutex::new(indexer),
            invalidated: AtomicBool::new(false),
        })
    }

    /// Check if drive is available and not invalidated.
    ///
    /// On first detection of unavailable drive, sets `invalidated = true` and
    /// `force_close`s IndexWriter, killing background merge threads to prevent
    /// SIGSEGV from accessing dead mmap.
    ///
    /// After that, even if drive returns, `invalidated` stays true → permanent
    /// `Invalidated`. But `sync_all_drives` will detect the restored drive on next
    /// sync and replace with a new DriveState (new reader/writer/mmap), no restart needed.
    ///
    /// Returns detailed result including whether UI notification is needed
    pub fn check_available(&self) -> DriveAvailability {
        if self.invalidated.load(Ordering::Acquire) {
            return DriveAvailability::Invalidated;
        }
        if !crate::scanner::is_drive_available(self.drive) {
            self.invalidated.store(true, Ordering::Release);
            // Force close IndexWriter immediately: take writer and mem::forget,
            // skipping wait_merging_threads to prevent background merge threads
            // from accessing dead mmap.
            // try_lock avoids deadlock with writing thread; if lock is held,
            // the writing thread's own ops will fail, writer will be handled
            // during subsequent sync cleanup.
            if let Ok(mut indexer) = self.indexer.try_lock() {
                indexer.force_close();
            }
            println!("[drive] [{}:] became invalid (drive unavailable), index writer closed", self.drive);
            return DriveAvailability::NowUnavailable(self.drive);
        }
        DriveAvailability::Available
    }
}

/// Current local time string (UTC+8), format HH:MM:SS
fn now_local_str() -> String {
    use time::{Duration, OffsetDateTime};
    // Target Chinese users, fixed UTC+8
    let now = OffsetDateTime::now_utc() + Duration::hours(8);
    format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second())
}

/// Sync all drive indexes
///
/// # Parameters
/// - `drives_lock`: Drive state list (`Arc<RwLock<Vec<Arc<DriveState>>>>`, supports runtime add)
/// - `since_filetime`: Optional time filter (only process files modified after this), None = full sync
/// - `quiet`: Quiet mode (less logging)
/// RAII guard: auto-shutdown extractous subprocess on sync_all_drives exit (including panic)
struct HelperShutdownGuard;
impl Drop for HelperShutdownGuard {
    fn drop(&mut self) {
        crate::helper::shutdown_helper();
    }
}

pub fn sync_all_drives(
    drives_lock: Arc<RwLock<Vec<Arc<DriveState>>>>,
    since_filetime: Option<u64>,
    sync_progress: Option<Arc<SyncProgress>>,
    ocr_languages: String,
    retry_failed: bool,
    interrupt: Arc<AtomicBool>,
) -> Result<String, String> {
    let _priority_guard = BackgroundPriorityGuard::enter();
    // Auto-shutdown extractous subprocess on sync end (including panic), release JVM memory
    let _helper_guard = HelperShutdownGuard;
    let start_time = Instant::now();
    let sync_type = if since_filetime.is_some() {
        i18n::lang().t("sync_type_incremental")
    } else {
        i18n::lang().t("sync_type_full")
    };

    // P2-4: Clean up invalidated DriveStates before each sync to prevent long-term accumulation
    cleanup_invalid_drives(&drives_lock);

    // Snapshot drive list (Arc clone, no deep copy).
    // New drives added dynamically in phase 1 to both drives_lock and local drives.
    let mut drives: Vec<Arc<DriveState>> = drives_lock.read().unwrap().clone();

    // Detect newly available and removed drives every sync cycle.
    let available_drives: HashSet<char> =
        crate::scanner::list_available_drives().into_iter().collect();
    let existing_letters: HashSet<char> = drives.iter().map(|d| d.drive).collect();

    // Add new drives
    for drive in &available_drives {
        if !existing_letters.contains(drive) {
            match DriveState::open(*drive) {
                Ok(ds) => {
                    let new_ds = Arc::new(ds);
                    if let Ok(mut w) = drives_lock.write() {
                        w.push(new_ds.clone());
                    }
                    drives.push(new_ds);
                    println!("[sync] [{}:] new drive detected, index store created", drive);
                }
                Err(e) => {
                    eprintln!("[sync] [{}:] failed to create index: {}", drive, e);
                }
            }
        }
    }

    // Remove drives no longer available
    for drive in existing_letters.difference(&available_drives) {
        if let Some(ds) = drives.iter().find(|d| d.drive == *drive) {
            if let Ok(mut indexer) = ds.indexer.try_lock() {
                indexer.force_close();
            }
        }
        println!("[sync] [{}:] drive removed, cleaning up", drive);
    }
    drives.retain(|d| available_drives.contains(&d.drive));
    if let Ok(mut w) = drives_lock.write() {
        w.retain(|d| available_drives.contains(&d.drive));
    }

    // Limit threads: keep at least 2 cores for system
    let plan = resources::cpu_plan();
    let num_threads = plan.extractor_threads;
    let pool = ThreadPoolBuilder::new()
        .num_threads(num_threads)
        .start_handler(|_| resources::lower_current_thread_priority())
        .build()
        .map_err(|e| format!("Failed to create thread pool: {}", e))?;

    println!(
        "[resources] CPU={}, reserved={}, budget={}, extractor_threads={}, index_writer_threads={}, helper_pool={}, background priority enabled during sync",
        plan.total_cores,
        plan.reserved_cores,
        plan.active_budget,
        plan.extractor_threads,
        plan.index_writer_threads,
        plan.helper_pool_size,
    );

    // Init extractous subprocess pool (multiple independent subprocesses → parallel PDF/doc/ppt extraction)
    crate::helper::init_helper_pool(plan.helper_pool_size, ocr_languages)
        .map_err(|e| format!("Failed to init extractous subprocess pool: {}", e))?;

    println!("[sync] Starting {}sync [{}]", sync_type, now_local_str());

    // 1. Connect Everything
    let client = EverythingClient::new()?;
    if !client.is_available() {
        return Err(i18n::lang().t("scanner_not_running"));
    }

    // 2. Get Doc files (supports time filter)
    let since_str = since_filetime.map(|ft| crate::scanner::filetime_to_everything_str(ft));

    // Load user extractor config to get scan extension list
    let extractor_config = crate::config::UserConfig::load().extractor;
    let scan_exts = extractor_config.get_scan_extensions();

    println!(
        "[sync] Everything scanning all drives{}...",
        since_str
            .as_deref()
            .map(|s| format!("({} after)", s))
            .unwrap_or_default()
    );

    let all_files = client.search_doc_files(None, since_str.as_deref(), None, false, &scan_exts)?;

    if all_files.is_empty() {
        let msg = format!("No document files found");
        println!("[sync] {}", msg);
        return Ok(msg);
    }

    println!("[sync] Found {} document files", all_files.len());

    // 3. Group by drive
    let mut files_by_drive: HashMap<char, Vec<_>> = HashMap::new();
    for file in all_files {
        if file.file_name.starts_with("~$") {
            continue;
        }

        // Extract drive letter
        let drive = file
            .full_path
            .to_str()
            .and_then(|s| s.chars().next())
            .and_then(|c| {
                if c.is_ascii_alphabetic() {
                    Some(c.to_ascii_uppercase())
                } else {
                    None
                }
            });

        if let Some(d) = drive {
            files_by_drive.entry(d).or_insert_with(Vec::new).push(file);
        }
    }

    println!(
        "[sync] Grouping result: {:?}",
        files_by_drive
            .iter()
            .map(|(d, files)| format!("[{}:{} files]", d, files.len()))
            .collect::<Vec<_>>()
    );

    // 4. Per-drive processing: two-phase
    //    Phase 1: Three-way diff, compute all drives' pending work, pre-register to SyncProgress
    //    Phase 2: Per-drive: delete → extract → index → write DB
    let mut total_added = 0;
    let mut total_updated = 0;
    let mut total_deleted = 0;

    struct DrivePlan {
        drive: char,
        drive_idx: usize,
        to_process: Vec<DocFileEntry>,
        to_delete: Vec<String>,
        db_files: HashMap<String, (u64, u64)>,
        retry_counts: HashMap<String, u32>,
        drive_counter: Arc<AtomicUsize>,
    }

    // ===== Phase 1: Collect all drive plans =====
    // Collect pending data for all drives first, then register to SyncProgress
    // at once, so UI timer sees all drives from the first second.
    struct PlanData {
        drive: char,
        drive_idx: usize,
        to_process: Vec<DocFileEntry>,
        to_delete: Vec<String>,
        db_files: HashMap<String, (u64, u64)>,
        retry_counts: HashMap<String, u32>,
        /// Everything scanned doc count for this drive
        total_scan: usize,
    }

    let mut all_plan_data: Vec<PlanData> = Vec::new();

    for (drive, files) in &files_by_drive {
        // Check drive availability
        // Further check_available call will do deeper check later; this is just preliminary filtering
        if !crate::scanner::is_drive_available(*drive) {
            println!("[sync] [{}:] drive unavailable, skipping", drive);
            continue;
        }

        let drive_idx = match drives.iter().position(|d| d.drive == *drive) {
            Some(idx) => {
                // Existing DriveState: check availability
                match drives[idx].check_available() {
                    DriveAvailability::Available => idx,
                    DriveAvailability::Invalidated => {
                        // Drive was previously invalidated (ejected), but may now be back.
                        // is_drive_available already passed above (line 361),
                        // so drive is physically back. Replace with new DriveState
                        // (new reader/writer/mmap), solving "replug can't recover"
                        // and "drive letter reassignment" issues.
                        println!("[sync] [{}:] drive available again, rebuilding index state", drive);
                        match DriveState::open(*drive) {
                            Ok(new_ds) => {
                                let new_ds = Arc::new(new_ds);
                                // P0: replace in-place, don't retain+push, to avoid Vec index offset
                                // causing other enqueued PlanData's drive_idx to point to wrong DriveState.
                                // idx is current element position in drives, position unchanged after replace.
                                drives[idx] = new_ds.clone();
                                // Sync shared list (also replace in-place)
                                if let Ok(mut w) = drives_lock.write() {
                                    if let Some(pos) = w.iter().position(|d| d.drive == *drive) {
                                        w[pos] = new_ds;
                                    }
                                }
                                println!("[sync] [{}:] index state rebuilt (position {} unchanged)", drive, idx);
                                idx
                            }
                            Err(e) => {
                                eprintln!("[sync] [{}:] failed to rebuild index state: {}", drive, e);
                                continue;
                            }
                        }
                    }
                    DriveAvailability::NowUnavailable(d) => {
                        println!("[sync] [{}:] drive unavailable, skipping", d);
                        continue;
                    }
                }
            }
            None => {
                // New drive: create DriveState and add to list.
                // Can be searched in next search.
                println!("[sync] [{}:] new drive detected, creating index store...", drive);
                match DriveState::open(*drive) {
                    Ok(ds) => {
                        let new_ds = Arc::new(ds);
                        // Add to shared list for search/content viewing
                        if let Ok(mut drives_write) = drives_lock.write() {
                            drives_write.push(new_ds.clone());
                        }
                        // Add to local snapshot, can process in this sync
                        drives.push(new_ds);
                        let idx = drives.len() - 1;
                        println!("[sync] [{}:] index store created, starting first index", drive);
                        idx
                    }
                    Err(e) => {
                        eprintln!("[sync] [{}:] failed to create index: {}", drive, e);
                        continue;
                    }
                }
            }
        };

        let db_files: HashMap<String, (u64, u64)> = {
            let db_guard = drives[drive_idx]
                .db
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match db_guard.load_all_handled() {
                Ok(files) => files,
                Err(e) => {
                    eprintln!("[sync] [{}:] failed to read DB: {}, skipping drive", drive, e);
                    continue;
                }
            }
        };

        // Load failed files for retry (indexed=2 and retry_count < AUTO_RETRY_LIMIT).
        // Auto-retry is currently disabled (db::AUTO_RETRY_LIMIT = 0), so this
        // always returns an empty set; failed files are retried manually via the
        // fail-log dialog only. Kept for re-enabling auto-retry in the future.
        // Only retry on startup init or manual rebuild; skip on 5-second timed sync
        let failed_for_retry: HashMap<String, (u64, u32)> = if retry_failed {
            let db_guard = drives[drive_idx]
                .db
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match db_guard.load_failed_for_retry() {
                Ok(files) => files,
                Err(e) => {
                    eprintln!("[sync] [{}:] failed to read retry list: {}, skipping retry", drive, e);
                    HashMap::new()
                }
            }
        } else {
            HashMap::new()
        };

        // Real failure counters for the eng-OCR fallback (>= 2 failures),
        // independent of AUTO_RETRY_LIMIT. Unlike failed_for_retry this is
        // loaded on every sync (manual retry goes through the event sync) and
        // also covers files reset to pending by a manual retry (indexed = 0,
        // retry_count kept).
        let retry_counts: HashMap<String, u32> = {
            let db_guard = drives[drive_idx]
                .db
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match db_guard.load_retry_counts() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!(
                        "[sync] [{}:] failed to read retry counts: {}, skipping eng fallback",
                        drive, e
                    );
                    HashMap::new()
                }
            }
        };

        println!("[sync] [{}:] DB processed {} files", drive, db_files.len());

        let mut everything_files: HashMap<String, u64> = HashMap::new();
        for file in files {
            let relative_path = strip_drive_prefix(&file.full_path);
            everything_files.insert(relative_path, file.date_modified);
        }

        println!(
            "[sync] [{}:] Everything found {} files",
            drive,
            everything_files.len()
        );

        // Three-way diff
        let mut to_add = Vec::new();
        let mut to_update = Vec::new();
        let mut to_delete = Vec::new();

        for file in files {
            let relative_path = strip_drive_prefix(&file.full_path);
            // Is this file a "failed file pending retry"?
            let is_failed_retry = failed_for_retry.contains_key(&relative_path);
            let mut already = false;
            match db_files.get(&relative_path) {
                None => {
                    to_add.push(file.clone());
                    already = true;
                }
                Some(&(db_modified, _)) => {
                    if file.date_modified != db_modified {
                        to_update.push(file.clone());
                        already = true;
                    }
                }
            }
            // Failed file retry: files marked failed (indexed=2) are re-queued
            // regardless of modification time while auto-retry is enabled.
            // With AUTO_RETRY_LIMIT = 0 the retry set is always empty, so this
            // branch is inert; kept for re-enabling auto-retry later.
            if !already && is_failed_retry {
                to_update.push(file.clone());
            }
        }

        for (db_path, _) in &db_files {
            if !everything_files.contains_key(db_path) {
                to_delete.push(db_path.clone());
            }
        }

        println!(
            "[sync] [{}:] pending: added={}, updated={}, deleted={}",
            drive,
            to_add.len(),
            to_update.len(),
            to_delete.len()
        );

        let mut to_process = to_add;
        to_process.extend(to_update);
        to_process.sort_by(|a, b| b.date_modified.cmp(&a.date_modified));

        all_plan_data.push(PlanData {
            drive: *drive,
            drive_idx,
            to_process,
            to_delete,
            db_files,
            retry_counts: retry_counts.clone(),
            total_scan: files.len(),
        });
    }

    // Sort by drive letter for ordered output (e.g. C D)
    all_plan_data.sort_by_key(|pd| pd.drive);

    // Register all drives to SyncProgress at once (single lock, atomic)
    // Include drives with 0 files so they appear in the progress display.
    let mut all_totals: Vec<(char, usize, usize)> = all_plan_data
        .iter()
        .map(|pd| (pd.drive, pd.total_scan, pd.to_process.len()))
        .collect();
    let existing: HashSet<char> = all_totals.iter().map(|(d, _, _)| *d).collect();
    for d in &drives {
        if !existing.contains(&d.drive) {
            all_totals.push((d.drive, 0, 0));
        }
    }
    all_totals.sort_by_key(|(d, _, _)| *d);

    let drive_plans: Vec<DrivePlan> = {
        let counters: Vec<Arc<AtomicUsize>> = if let Some(ref p) = sync_progress {
            p.register_all(&all_totals)
        } else {
            all_totals.iter().map(|_| Arc::new(AtomicUsize::new(0))).collect()
        };

        all_plan_data
            .into_iter()
            .zip(counters)
            .map(|(pd, counter)| DrivePlan {
                drive: pd.drive,
                drive_idx: pd.drive_idx,
                to_process: pd.to_process,
                to_delete: pd.to_delete,
                db_files: pd.db_files,
                retry_counts: pd.retry_counts,
                drive_counter: counter,
            })
            .collect()
    };

    // ===== Phase 2a: Per-drive delete (lightweight, doesn't affect newest-first indexing) =====
    for plan in &drive_plans {
        if interrupt.load(Ordering::Relaxed) {
            println!("[sync] Interrupt signal received, stopping sync");
            return Ok(i18n::lang().tr(
                "sync_interrupted",
                &[(total_added + total_deleted).to_string().as_str()],
            ));
        }
        let drive = plan.drive;
        let drive_idx = plan.drive_idx;
        let to_delete = &plan.to_delete;

        if to_delete.is_empty() {
            continue;
        }

        // P0-1: Re-check drive availability before write (Phase 1 plan may be stale after eject)
        match drives[drive_idx].check_available() {
            DriveAvailability::Available => {},
            _ => {
                println!("[sync] [{}:] drive unavailable, skipping delete phase", drive);
                continue;
            }
        }

        // For large deletes, re-check drive every 200 entries to prevent SIGSEGV on mid-eject commit
        const DELETE_CHECK_INTERVAL: usize = 200;
        let mut deleted_in_batch = 0usize;
        let mut drive_gone = false;

        for path in to_delete {
            {
                let mut indexer_guard = drives[drive_idx]
                    .indexer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Err(e) = indexer_guard.delete(path) {
                    eprintln!("[sync] [{}:] failed to delete index {}: {}", drive, path, e);
                }
            }
            {
                let db_guard = drives[drive_idx]
                    .db
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Err(e) = db_guard.remove_file(path) {
                    eprintln!("[sync] [{}:] failed to delete DB record {}: {}", drive, path, e);
                }
            }
            deleted_in_batch += 1;
            if deleted_in_batch % DELETE_CHECK_INTERVAL == 0 {
                match drives[drive_idx].check_available() {
                    DriveAvailability::Available => {},
                    _ => {
                        println!("[sync] [{}:] drive became unavailable mid-delete ({} deleted), skipping rest and commit", drive, deleted_in_batch);
                        drive_gone = true;
                        break;
                    }
                }
            }
        }
        // Only commit when drive is still present (delete ops need commit to persist)
        if !drive_gone {
            // Last check before commit
            match drives[drive_idx].check_available() {
                DriveAvailability::Available => {
                    let mut indexer_guard = drives[drive_idx]
                        .indexer
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    let _ = indexer_guard.commit();
                    let _ = indexer_guard.reload();
                }
                _ => {
                    println!("[sync] [{}:] drive unavailable before commit, skipping delete commit", drive);
                }
            }
        }
        total_deleted += to_delete.len();
        println!("[sync] [{}:] deleted {} files", drive, to_delete.len());
    }

    // ===== Phase 2b: Merge all drives' pending files, process by mod time desc =====
    // Newest files (regardless of drive) indexed first, users find recent docs faster
    struct FileTask {
        file: DocFileEntry,
        drive_idx: usize,
        drive: char,
        is_new: bool,
        retry_count: u32,
    }

    // Build all tasks, record each file's retry_count
    let mut all_tasks: Vec<FileTask> = Vec::new();
    for plan in &drive_plans {
        let db_files = &plan.db_files;
        for file in &plan.to_process {
            let relative_path = strip_drive_prefix(&file.full_path);
            let is_new = !db_files.contains_key(&relative_path);
            let retry_count = *plan.retry_counts.get(&relative_path).unwrap_or(&0);
            all_tasks.push(FileTask {
                file: file.clone(),
                drive_idx: plan.drive_idx,
                drive: plan.drive,
                is_new,
                retry_count,
            });
        }
    }
    // Sort by mod time desc: newest first, processed first
    all_tasks.sort_by(|a, b| b.file.date_modified.cmp(&a.file.date_modified));

    // Split: retry_count == 2 files (last retry) processed separately with eng language
    let mut normal_tasks: Vec<FileTask> = Vec::new();
    let mut last_retry_tasks: Vec<FileTask> = Vec::new();
    for task in all_tasks {
        if task.retry_count >= 2 {
            last_retry_tasks.push(task);
        } else {
            normal_tasks.push(task);
        }
    }

    let total_tasks = normal_tasks.len() + last_retry_tasks.len();

    if total_tasks == 0 {
        println!("[sync] No files to process");
    } else {
        println!(
            "[sync] Unified processing of {} files (normal {} + final retry {} , reverse-chronological) [{}]",
            total_tasks, normal_tasks.len(), last_retry_tasks.len(), now_local_str()
        );

        let added_count = AtomicUsize::new(0);
        let updated_count = AtomicUsize::new(0);
        let failure_count = AtomicUsize::new(0);
        let processed = AtomicUsize::new(0);

        // Commit + reload every CHUNK_SIZE files, making indexed files immediately searchable
        const CHUNK_SIZE: usize = 20;

        // drive_idx → progress counter mapping, for updating per-drive SyncProgress
        let counter_by_drive_idx: Vec<Arc<AtomicUsize>> = {
            let mut m = vec![Arc::new(AtomicUsize::new(0)); drives.len()];
            for plan in &drive_plans {
                m[plan.drive_idx] = plan.drive_counter.clone();
            }
            m
        };

        // Per-drive failure count
        let fail_by_drive: Vec<AtomicUsize> = (0..drives.len())
            .map(|_| AtomicUsize::new(0))
            .collect();

        // ── Chunked processing core logic (extract → write index → write DB → commit), reused via closure ──
        let process_batch = |tasks: &[FileTask]| {
            if tasks.is_empty() { return; }
            pool.install(|| {
                for chunk in tasks.chunks(CHUNK_SIZE) {
                    if interrupt.load(Ordering::Relaxed) {
                        println!("[sync] Interrupt signal received, stopping sync");
                        return;
                    }
                    // Step 1: Parallel extraction
                    let extracted: Vec<(&FileTask, Result<String, String>)> = chunk
                        .par_iter()
                        .map(|task| {
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                extractor::extract_text_auto(&task.file.full_path, &extractor_config)
                            }))
                            .unwrap_or_else(|_| Err("Extraction panicked (internal error)".to_string()));

                            counter_by_drive_idx[task.drive_idx].fetch_add(1, Ordering::Relaxed);
                            processed.fetch_add(1, Ordering::Relaxed);

                            (task, result)
                        })
                        .collect();

                    // Step 2: Group by drive, re-check availability before write
                    // P0-1: Between Phase 1 and Phase 2, drive may have been ejected,
                    // must re-check before write (delete/add_document/commit)
                    // to prevent writer accessing dead mmap → SIGSEGV.
                    let mut drives_with_writes: HashSet<usize> = HashSet::new();
                    let mut by_drive: HashMap<usize, Vec<usize>> = HashMap::new();
                    let mut skipped_drives: HashSet<usize> = HashSet::new();

                    for (i, task) in chunk.iter().enumerate() {
                        let drive_idx = task.drive_idx;
                        // Check each drive once per chunk
                        if !by_drive.contains_key(&drive_idx) && !skipped_drives.contains(&drive_idx) {
                            match drives[drive_idx].check_available() {
                                DriveAvailability::Available => {},
                                _ => {
                                    eprintln!("[sync] [{}:] drive unavailable, skipping batch write", task.drive);
                                    skipped_drives.insert(drive_idx);
                                    continue;
                                }
                            }
                        }
                        if !skipped_drives.contains(&drive_idx) {
                            by_drive.entry(drive_idx).or_default().push(i);
                        }
                    }

                    for (&drive_idx, indices) in &by_drive {
                        // file_ok[i] = Tantivy index write succeeded (regardless of content emptiness)
                        let mut file_ok: Vec<bool> = vec![false; indices.len()];
                        let mut drive_new: usize = 0;
                        let mut drive_idx_ok: usize = 0;

                        // ── Batch index write (single lock, write all files for this drive) ──
                        {
                            let mut indexer_guard = drives[drive_idx]
                                .indexer
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());

                            for (i, &idx) in indices.iter().enumerate() {
                                let task = &chunk[idx];
                                let relative_path = strip_drive_prefix(&task.file.full_path);

                                let content = match &extracted[idx].1 {
                                    Err(_) => {
                                        // Extraction failed: still write filename and path (empty content),
                                        // so file is searchable by filename/path
                                        ""
                                    }
                                    Ok(c) => c.as_str(),
                                };

                                match indexer_guard.add_or_update(
                                    &relative_path,
                                    &task.file.file_name,
                                    content,
                                    task.file.date_modified,
                                    task.file.size,
                                ) {
                                    Ok(()) => {
                                        file_ok[i] = true;
                                        drive_idx_ok += 1;
                                    }
                                    Err(e) => {
                                        eprintln!(
                                            "[warn] [{}:] failed to write index {}: {}",
                                            task.drive,
                                            task.file.full_path.display(),
                                            e
                                        );
                                        // file_ok[i] stays false
                                    }
                                }
                            }
                        } // indexer lock released

                        // ── Batch DB write (single lock, mark final success/failure status) ──
                        {
                            let db_guard = drives[drive_idx]
                                .db
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());

                            for (i, &idx) in indices.iter().enumerate() {
                                let task = &chunk[idx];
                                let relative_path = strip_drive_prefix(&task.file.full_path);

                                if file_ok[i] && extracted[idx].1.is_ok() {
                                    // Extraction success + index write success → mark as indexed
                                    let text_size = extracted[idx].1.as_ref().map(|s| s.len() as u64).unwrap_or(0);
                                    if db_guard
                                        .mark_indexed(
                                            &relative_path,
                                            task.file.date_modified,
                                            task.file.size,
                                            text_size,
                                        )
                                        .is_ok()
                                    {
                                        if task.is_new {
                                            drive_new += 1;
                                        }
                                    } else {
                                        let _ = db_guard.mark_failed(
                                            &relative_path,
                                            task.file.date_modified,
                                            task.file.size,
                                            "Failed to write database",
                                            text_size,
                                        );
                                        failure_count.fetch_add(1, Ordering::Relaxed);
                                        fail_by_drive[drive_idx].fetch_add(1, Ordering::Relaxed);
                                    }
                                } else if file_ok[i] && extracted[idx].1.is_err() {
                                    // Extraction failed but index write succeeded (empty content) → mark_failed for retry,
                                    // but Tantivy already has filename/path, searchable by filename
                                    let reason = extracted[idx].1.as_ref().unwrap_err();
                                    let _ = db_guard.mark_failed(
                                        &relative_path,
                                        task.file.date_modified,
                                        task.file.size,
                                        reason,
                                        0,
                                    );
                                    failure_count.fetch_add(1, Ordering::Relaxed);
                                    fail_by_drive[drive_idx].fetch_add(1, Ordering::Relaxed);
                                } else {
                                    // Index write also failed → mark_failed
                                    let reason = match &extracted[idx].1 {
                                        Err(e) => e.as_str(),
                                        Ok(_) => "Failed to write index",
                                    };
                                    let text_size = extracted[idx].1.as_ref().map(|s| s.len() as u64).unwrap_or(0);
                                    let _ = db_guard.mark_failed(
                                        &relative_path,
                                        task.file.date_modified,
                                        task.file.size,
                                        reason,
                                        text_size,
                                    );
                                    failure_count.fetch_add(1, Ordering::Relaxed);
                                    fail_by_drive[drive_idx].fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        } // DB lock released

                        if drive_idx_ok > 0 {
                            drives_with_writes.insert(drive_idx);
                        }
                        added_count.fetch_add(drive_new, Ordering::Relaxed);
                        updated_count.fetch_add(
                            drive_idx_ok.saturating_sub(drive_new),
                            Ordering::Relaxed,
                        );
                    }

                    // Step 3: Only commit+reload drives with writes
                    // P0-1 enhanced: commit is real disk I/O, last drive check before write
                    for &drive_idx in &drives_with_writes {
                        if skipped_drives.contains(&drive_idx) {
                            continue;
                        }
                        match drives[drive_idx].check_available() {
                            DriveAvailability::Available => {},
                            _ => {
                                eprintln!("[sync] Drive {}: unavailable before chunk commit, skipping commit", drives[drive_idx].drive);
                                continue;
                            }
                        }
                        let mut indexer_guard = drives[drive_idx]
                            .indexer
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        let _ = indexer_guard.commit();
                        let _ = indexer_guard.reload();
                    }

                    let did = processed.load(Ordering::Relaxed);
                    let pct = did as f64 / total_tasks as f64 * 100.0;
                    println!("[sync] Completed {}/{} ({:.1}%)", did, total_tasks, pct);
                }
            });
        };

        // ── Phase 2b: Process normal tasks (use configured OCR language) ──
        process_batch(&normal_tasks);

        // ── Phase 2c: Last retry tasks, switch to eng language for higher success rate ──
        if !last_retry_tasks.is_empty() {
            println!(
                "[sync] Final retry of {} files (OCR lang: eng)",
                last_retry_tasks.len()
            );
            // Switch helper pool to eng language
            crate::helper::shutdown_helper();
            crate::helper::init_helper_pool(1, "eng".to_string())
                .map_err(|e| format!("Failed to init eng helper pool: {}", e))?;
            process_batch(&last_retry_tasks);
        }

        // Final per-drive commit + log (safety net, ensure nothing missed)
        for plan in &drive_plans {
            // P0-1: Re-check drive availability before safety-net commit
            match drives[plan.drive_idx].check_available() {
                DriveAvailability::Available => {},
                _ => {
                    println!("[sync] [{}:] drive unavailable, skipping fallback commit", plan.drive);
                    continue;
                }
            }
            let fail = fail_by_drive[plan.drive_idx].load(Ordering::Relaxed);
            let done = plan.drive_counter.load(Ordering::Relaxed);
            if done > fail {
                let mut indexer_guard = drives[plan.drive_idx]
                    .indexer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let _ = indexer_guard.commit();
                let _ = indexer_guard.reload();
            }
            println!("[sync] [{}:] done, {} failed", plan.drive, fail);
        }

        total_added = added_count.load(Ordering::Relaxed);
        total_updated = updated_count.load(Ordering::Relaxed);
        println!(
            "[sync] All done: added {} updated {} failed {}",
            total_added,
            total_updated,
            failure_count.load(Ordering::Relaxed)
        );
    }

    // Clean up invalidated DriveStates: remove those invalidated and actually unavailable
    // at the end of each sync, preventing long-term memory leak
    cleanup_invalid_drives(&drives_lock);

    if let Some(ref p) = sync_progress {
        p.complete();
    }

    let elapsed = start_time.elapsed();
    Ok(i18n::lang().tr(
        "sync_done_summary",
        &[
            sync_type.as_str(),
            total_added.to_string().as_str(),
            total_updated.to_string().as_str(),
            total_deleted.to_string().as_str(),
            elapsed.as_secs_f64().to_string().as_str(),
            now_local_str().as_str(),
        ],
    ))
}

/// Initialize all drive indexes (full sync)
pub fn run_initialization(
    drives: Arc<RwLock<Vec<Arc<DriveState>>>>,
    sync_progress: Option<Arc<SyncProgress>>,
    ocr_languages: String,
    interrupt: Arc<AtomicBool>,
) -> Result<String, String> {
    sync_all_drives(drives, None, sync_progress, ocr_languages, true, interrupt)
}

/// Clean up invalidated DriveStates to prevent memory leak
///
/// Parameters:
/// - drives_lock: DriveState list read-write lock
fn cleanup_invalid_drives(drives_lock: &Arc<RwLock<Vec<Arc<DriveState>>>>) {
    let mut drives = drives_lock.write().unwrap();
    let before = drives.len();
    drives.retain(|drive_state| {
        let is_dead = drive_state.invalidated.load(Ordering::Acquire)
            && !crate::scanner::is_drive_available(drive_state.drive);
        if is_dead {
            println!("[cleanup] Removed invalid DriveState: {}:", drive_state.drive);
        }
        !is_dead
    });
    let removed = before - drives.len();
    if removed > 0 {
        println!("[cleanup] Cleaned up {} invalid DriveState(s)", removed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: directly set processed count for a drive
    fn set_processed(p: &SyncProgress, drive: char, n: usize) {
        let entries = p.entries.lock().unwrap();
        for e in entries.iter() {
            if e.drive == drive {
                e.processed.store(n, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn format_incremental_in_progress() {
        // C: scan 1000, incremental 200, processed 120 → indexed 920
        let p = SyncProgress::new();
        p.register_all(&[('C', 1000, 200)]);
        set_processed(&p, 'C', 120);
        let s = p.format_status();
        println!("incremental: {}", s);
        assert!(s.contains("920/1000"), "{}", s);
        assert!(s.contains("C:920/1000"), "{}", s);
        assert!(s.contains("92.0%"), "{}", s);
    }

    #[test]
    fn format_full_sync_in_progress() {
        // Full sync: scan 1000, incremental 1000, processed 500 → indexed 500
        let p = SyncProgress::new();
        p.register_all(&[('C', 1000, 1000)]);
        set_processed(&p, 'C', 500);
        let s = p.format_status();
        println!("full: {}", s);
        assert!(s.contains("500/1000"), "{}", s);
        assert!(s.contains("C:500/1000"), "{}", s);
        assert!(s.contains("50.0%"), "{}", s);
    }

    #[test]
    fn format_multi_drive() {
        // C: 1000/200, processed 200 (done=1000); D: 600/100, processed 50 (done=550)
        // Total done=1550, total=1600 → 96.9%
        let p = SyncProgress::new();
        p.register_all(&[('C', 1000, 200), ('D', 600, 100)]);
        set_processed(&p, 'C', 200);
        set_processed(&p, 'D', 50);
        let s = p.format_status();
        println!("multi: {}", s);
        assert!(s.contains("1550/1600"), "{}", s);
        assert!(s.contains("C:1000/1000"), "{}", s);
        assert!(s.contains("D:550/600"), "{}", s);
        assert!(s.contains("96.9%"), "{}", s);
    }

    #[test]
    fn format_completed() {
        let p = SyncProgress::new();
        p.register_all(&[('C', 1000, 200)]);
        set_processed(&p, 'C', 200);
        p.complete();
        let s = p.format_status();
        println!("completed: {}", s);
        assert!(s.contains("1000/1000"), "{}", s);
        assert!(s.contains("100.0%"), "{}", s);
    }

    #[test]
    fn format_no_increment() {
        // Increment 0 (nothing to process) → indexed = total
        let p = SyncProgress::new();
        p.register_all(&[('C', 1000, 0)]);
        let s = p.format_status();
        println!("no_inc: {}", s);
        assert!(s.contains("1000/1000"), "{}", s);
        assert!(s.contains("100.0%"), "{}", s);
    }

    #[test]
    fn format_almost_done_not_100pct() {
        // 4748/4749 should not round to 100.0%
        let p = SyncProgress::new();
        p.register_all(&[('C', 4749, 4749)]);
        set_processed(&p, 'C', 4748);
        let s = p.format_status();
        println!("almost: {}", s);
        assert!(s.contains("4748/4749"), "{}", s);
        assert!(!s.contains("100.0%"), "should not show 100.0%: {}", s);
        assert!(s.contains("99.9%"), "should show 99.9%: {}", s);
    }
}