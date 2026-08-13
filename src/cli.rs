//! CLI mode: `EveryDoc.exe <query words>` searches the local indexes and prints
//! the results (one full path per line). This is a standalone console mode —
//! it never launches or touches the GUI, even when the GUI is already running.

use std::path::PathBuf;
use std::time::Instant;

use windows_sys::Win32::System::Console::{AllocConsole, AttachConsole};

use crate::app_state::sort_search_results;
use crate::indexer::{DriveIndexer, SearchResult, SearchScope};

const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;

/// Make stdout/stderr visible on Windows GUI-subsystem builds: attach to the
/// parent console (cmd/PowerShell), or allocate a fresh one as fallback.
/// Must run before the first println!/eprintln! so Rust picks up the console handle.
pub fn attach_console() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            let _ = AllocConsole();
        }
    }
}

/// Print CLI usage and exit. Needs a console, so attach it first.
pub fn print_help() -> ! {
    attach_console();
    println!("EveryDoc 命令行用法:");
    println!("  EveryDoc.exe                 启动图形界面");
    println!("  EveryDoc.exe <关键词...>     搜索并列出结果（空格分隔的关键词 = AND）");
    println!();
    println!("示例:");
    println!("  EveryDoc.exe 天气预报 廊坊");
    println!("  EveryDoc.exe \"https://github.com/\"");
    println!();
    println!("说明: 命令行模式独立运行，始终在控制台列出结果，不影响已打开的窗口。");
    std::process::exit(0);
}

/// Search one drive's index read-only. Never acquires the write lock, so it
/// works while the GUI (whose IndexWriter holds the lock) is running.
/// Returns None when the drive is unavailable, has no index yet, or the query
/// fails; Some(empty) is a valid "no hits" outcome.
fn search_drive(drive: char, query: &str) -> Option<Vec<(char, SearchResult)>> {
    if !crate::scanner::is_drive_available(drive) {
        return None;
    }
    let idx_dir =
        PathBuf::from(format!("{}:\\.everydoc_index\\tantivy_index", drive));
    let indexer = match DriveIndexer::open_readonly(&idx_dir) {
        Ok(i) => i,
        Err(e) => {
            println!("[cli] [{}:] index unavailable: {}", drive, e);
            return None;
        }
    };
    let scope = SearchScope {
        filename: true,
        path: true,
        content: true,
    };
    // Read-only reload is safe; no writers are involved.
    let _ = indexer.reader.reload();
    let searcher = indexer.reader.searcher();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        indexer.search_with_searcher(&searcher, query, 1000, &scope)
    }));
    match outcome {
        Ok(Ok(rs)) => Some(rs.into_iter().map(|r| (drive, r)).collect()),
        _ => None,
    }
}

/// Run a read-only search over all drives and print the results. Never returns.
pub fn run_cli(query: &str) -> ! {
    attach_console();
    let start = Instant::now();

    let drives = crate::scanner::list_available_drives();
    if drives.is_empty() {
        eprintln!("EveryDoc: 未检测到可用盘符");
        std::process::exit(1);
    }

    use rayon::prelude::*;
    let per_drive: Vec<Vec<(char, SearchResult)>> = drives
        .par_iter()
        .filter_map(|&d| search_drive(d, query))
        .collect();

    let mut all: Vec<(char, SearchResult)> = per_drive.into_iter().flatten().collect();
    // Relevance, descending (matches the GUI's default sort)
    sort_search_results(&mut all, 0, 0);

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    if all.is_empty() {
        println!("EveryDoc: 未找到与 \"{}\" 匹配的文件", query);
    } else {
        println!(
            "EveryDoc: 找到 {} 个结果 ({}ms)",
            all.len(),
            elapsed_ms.round() as u64
        );
        for (drive, r) in &all {
            let full = if r.relative_path.starts_with('\\') || r.relative_path.starts_with('/') {
                format!("{}:{}", drive, r.relative_path)
            } else {
                format!("{}:\\{}", drive, r.relative_path)
            };
            println!("{}", full);
        }
    }
    std::process::exit(0);
}
