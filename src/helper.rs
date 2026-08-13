//! extractous child process pool with lazy spawn and scale-up

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// Windows: prevent child console window
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Child process exe name
const HELPER_EXE_NAME: &str = "everydoc_extractous.exe";

// Debug log switch: set to false to disable file logging
const ENABLE_HELPER_LOG: bool = true;

/// Global pool: None=uninit, Some=running
static HELPER_POOL: Mutex<Option<Arc<HelperPool>>> = Mutex::new(None);

/// Lazy-spawn child process pool with Round-Robin dispatch
pub struct HelperPool {
    max: usize,
    ocr_languages: String,
    helpers: Mutex<Vec<Arc<Mutex<HelperProcess>>>>,
    counter: AtomicUsize,
}

impl HelperPool {
    pub fn new(max: usize, ocr_languages: String) -> Self {
        Self {
            max: max.max(1),
            ocr_languages,
            helpers: Mutex::new(Vec::new()),
            counter: AtomicUsize::new(0),
        }
    }

    /// Lazy extract: try_lock existing, scale up, or block-wait
    pub fn extract(&self, file_path: &str) -> Result<String, String> {
        // Phase 1: try_lock existing (non-blocking)
        {
            let existing: Vec<Arc<Mutex<HelperProcess>>> =
                self.helpers.lock().unwrap().clone();
            // Drop outer lock before inner locks to prevent deadlock

            let start = self.counter.fetch_add(1, Ordering::Relaxed) % existing.len().max(1);
            for offset in 0..existing.len() {
                let i = (start + offset) % existing.len();
                if let Ok(mut guard) = existing[i].try_lock() {
                    return guard.extract(file_path);
                }
            }
        }

        // Phase 2: all busy, try scale up
        {
            let mut helpers = self.helpers.lock().unwrap();
            // Double-check: another thread may have released
            for h in helpers.iter() {
                if let Ok(mut guard) = h.try_lock() {
                    return guard.extract(file_path);
                }
            }
            // Scale up
            if helpers.len() < self.max {
                let new_hlp = Arc::new(Mutex::new(HelperProcess::spawn(&self.ocr_languages)?));
                helpers.push(Arc::clone(&new_hlp));
                eprintln!(
                    "[extractous] Lazy-starting subprocess #{}/{}",
                    helpers.len(),
                    self.max
                );
                drop(helpers);
                let mut guard = new_hlp.lock().unwrap();
                return guard.extract(file_path);
            }
        }

        // Phase 3: at capacity, block-wait
        loop {
            let existing: Vec<Arc<Mutex<HelperProcess>>> =
                self.helpers.lock().unwrap().clone();

            for h in &existing {
                if let Ok(mut guard) = h.try_lock() {
                    return guard.extract(file_path);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Init pool, set max, don't spawn
pub fn init_helper_pool(count: usize, ocr_languages: String) -> Result<(), String> {
    let mut guard = HELPER_POOL.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return Ok(()); // Already initialized
    }
    *guard = Some(Arc::new(HelperPool::new(count, ocr_languages)));
    Ok(())
}

/// Extract via pool (lazy spawn + scale up)
pub fn extract_via_helper(file_path: &str) -> Result<String, String> {
    let pool = {
        let guard = HELPER_POOL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Arc::clone(guard.as_ref().ok_or("extractous subprocess pool not initialized")?)
    };

    // OCR lang for logging
    let ocr_lang = pool.ocr_languages.clone();

    let result = pool.extract(file_path);

    // Log if enabled
    if ENABLE_HELPER_LOG {
        log_extraction(file_path, &ocr_lang, &result);
    }

    result
}

/// Append extraction record to log file
fn log_extraction(file_path: &str, ocr_lang: &str, result: &Result<String, String>) {
    use std::fs::OpenOptions;
    use time::{Duration, OffsetDateTime};

    // UTC+8 timestamp
    let now = OffsetDateTime::now_utc() + Duration::hours(8);
    let timestamp = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );

    let result_str = match result {
        Ok(text) => format!("OK ({} chars)", text.chars().count()),
        Err(e) => format!("ERR: {}", e),
    };

    let log_line = format!("{} | {} | {} | {}\n", timestamp, file_path, ocr_lang, result_str);

    // Log file: <config_dir>/everydoc/helper_extract.log
    let log_path = dirs::config_dir()
        .map(|d| d.join("everydoc").join("helper_extract.log"))
        .unwrap_or_else(|| std::path::PathBuf::from("helper_extract.log"));

    // Ensure dir exists
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // Append (silent on failure)
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = file.write_all(log_line.as_bytes());
    }
}

/// Shutdown all child processes
pub fn shutdown_helper() {
    let mut guard = HELPER_POOL.lock().unwrap_or_else(|e| e.into_inner());
    let count = guard.as_ref().map(|p| p.helpers.lock().unwrap().len()).unwrap_or(0);
    *guard = None;
    if count > 0 {
        eprintln!("[extractous] Subprocess pool closed ({} processes), memory released", count);
    }
}

/// Child process wrapper with stdin/stdout pipes
struct HelperProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

/// Find helper exe (same dir as main exe)
fn find_helper_exe() -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed to get exe path: {}", e))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "Failed to get exe directory".to_string())?;
    let helper = dir.join(HELPER_EXE_NAME);
    if helper.exists() {
        Ok(helper)
    } else {
        Err(format!(
            "Subprocess {} not found (should be in {} directory; run cargo build -p everydoc_extractous first)",
            HELPER_EXE_NAME,
            dir.display()
        ))
    }
}

impl HelperProcess {
    /// Spawn child process
    fn spawn(ocr_languages: &str) -> Result<Self, String> {
        let exe_path = find_helper_exe()?;
        let mut cmd = Command::new(&exe_path);
        cmd.arg(ocr_languages)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // stderr → null (no console)
            .stderr(Stdio::null());

        // Windows: prevent console window
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start subprocess {}: {}", exe_path.display(), e))?;

        let stdin = child.stdin.take().ok_or("Failed to get subprocess stdin")?;
        let stdout = child.stdout.take().ok_or("Failed to get subprocess stdout")?;

        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
        })
    }

    /// Send path, read result
    fn extract(&mut self, file_path: &str) -> Result<String, String> {
        let stdin = self.stdin.as_mut().ok_or("subprocess stdin closed")?;

        writeln!(stdin, "{}", file_path)
            .map_err(|e| format!("Failed to send path: {}", e))?;
        stdin.flush().map_err(|e| format!("Flush failed: {}", e))?;

        let mut header = String::new();
        self.stdout
            .read_line(&mut header)
            .map_err(|e| format!("Failed to read response: {}", e))?;

        let header = header.trim();
        if let Some(rest) = header.strip_prefix("OK ") {
            let len: usize = rest.parse().map_err(|e| format!("Failed to parse length: {}", e))?;
            let mut buf = vec![0u8; len];
            self.stdout
                .read_exact(&mut buf)
                .map_err(|e| format!("Failed to read content: {}", e))?;
            String::from_utf8(buf).map_err(|e| format!("UTF-8 decode failed: {}", e))
        } else if let Some(msg) = header.strip_prefix("ERR ") {
            Err(msg.to_string())
        } else if header.is_empty() {
            Err("Subprocess returned empty response".to_string())
        } else {
            Err(format!("Unknown response: {}", header))
        }
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        drop(self.stdin.take());
        for _ in 0..50 {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}