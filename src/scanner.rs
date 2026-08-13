//! Everything SDK dynamic loading module
//! Loads Everything64.dll via LoadLibrary; uses classic API for compatibility

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::i18n;

use windows_sys::Win32::Foundation::{BOOL, HMODULE};
use windows_sys::Win32::Storage::FileSystem::WIN32_FILE_ATTRIBUTE_DATA;
use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard};
use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, GetDriveTypeW};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const EVERYTHING_ERROR_IPC: u32 = 1;

// Everything SDK request flags (Everything_SetRequestFlags), requires Everything 1.4.1+
const EVERYTHING_REQUEST_FILE_NAME: u32 = 0x00000001;
const EVERYTHING_REQUEST_PATH: u32 = 0x00000002;
const EVERYTHING_REQUEST_SIZE: u32 = 0x00000010;
const EVERYTHING_REQUEST_DATE_MODIFIED: u32 = 0x00000040;

/// FILETIME struct (from Everything SDK)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
#[allow(non_snake_case)]
pub struct FILETIME_SDK {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

#[derive(Debug, Clone)]
pub struct DocFileEntry {
    pub full_path: PathBuf,
    pub file_name: String,
    pub date_modified: u64,
    pub size: u64,
}

// Classic API function pointer types
type FnSetSearchW = unsafe extern "C" fn(*const u16);
type FnSetMax = unsafe extern "C" fn(u32);
type FnQueryW = unsafe extern "C" fn(BOOL) -> BOOL;
type FnGetLastError = unsafe extern "C" fn() -> u32;
// Note: with custom request flags Everything uses v2 query, where
// Everything_GetNumFileResults() returns 0 (known SDK behavior);
// must use Everything_GetNumResults() to get the correct count.
type FnGetNumResults = unsafe extern "C" fn() -> u32;
type FnGetResultFileNameW = unsafe extern "C" fn(u32) -> *const u16;
type FnGetResultPathW = unsafe extern "C" fn(u32) -> *const u16;
type FnSetRequestFlags = unsafe extern "C" fn(u32);
type FnGetResultDateModifiedW = unsafe extern "C" fn(u32, *mut FILETIME_SDK);
type FnGetResultSize = unsafe extern "C" fn(u32, *mut i64) -> BOOL;

type FnReset = unsafe extern "C" fn();

pub struct EverythingClient {
    _module: HMODULE,
    set_search_w: FnSetSearchW,
    set_max: FnSetMax,
    query_w: FnQueryW,
    get_last_error: FnGetLastError,
    get_num_results: FnGetNumResults,
    get_result_file_name_w: FnGetResultFileNameW,
    get_result_path_w: FnGetResultPathW,
    set_request_flags: Option<FnSetRequestFlags>,
    get_result_date_modified: Option<FnGetResultDateModifiedW>,
    get_result_size: Option<FnGetResultSize>,
    reset: FnReset,
}

unsafe impl Send for EverythingClient {}
unsafe impl Sync for EverythingClient {}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16_lossy(slice)
}

unsafe fn load_fn<T>(module: HMODULE, name: &[u8]) -> Result<T, String> {
    let ptr = GetProcAddress(module, name.as_ptr());
    match ptr {
        Some(f) => Ok(std::mem::transmute_copy(&f)),
        None => Err(format!(
            "{}",
            i18n::lang().tr(
                "scanner_load_func",
                &[std::str::from_utf8(name).unwrap_or("unknown")]
            )
        )),
    }
}

/// Load optional function; returns None on failure
unsafe fn load_fn_optional<T>(module: HMODULE, name: &[u8]) -> Option<T> {
    let ptr = GetProcAddress(module, name.as_ptr());
    match ptr {
        Some(f) => Some(std::mem::transmute_copy(&f)),
        None => None,
    }
}

impl EverythingClient {
    pub fn new() -> Result<Self, String> {
        let dll_name = to_wide("Everything64.dll");
        let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
        if module.is_null() {
            return Err(i18n::lang().t("scanner_load_dll").into());
        }

        unsafe {
            Ok(EverythingClient {
                _module: module,
                set_search_w: load_fn(module, b"Everything_SetSearchW\0")?,
                set_max: load_fn(module, b"Everything_SetMax\0")?,
                query_w: load_fn(module, b"Everything_QueryW\0")?,
                get_last_error: load_fn(module, b"Everything_GetLastError\0")?,
                get_num_results: load_fn(module, b"Everything_GetNumResults\0")?,
                get_result_file_name_w: load_fn(module, b"Everything_GetResultFileNameW\0")?,
                get_result_path_w: load_fn(module, b"Everything_GetResultPathW\0")?,
                set_request_flags: load_fn_optional(module, b"Everything_SetRequestFlags\0"),
                get_result_date_modified: load_fn_optional(
                    module,
                    b"Everything_GetResultDateModified\0",
                ),
                get_result_size: load_fn_optional(module, b"Everything_GetResultSize\0"),
                reset: load_fn(module, b"Everything_Reset\0")?,
            })
        }
    }

    pub fn is_available(&self) -> bool {
        unsafe {
            let empty = to_wide("");
            (self.set_search_w)(empty.as_ptr());
            (self.set_max)(1);
            (self.query_w)(1);
            let err = (self.get_last_error)();
            err != EVERYTHING_ERROR_IPC
        }
    }

    pub fn search_doc_files(
        &self,
        folder: Option<&Path>,
        since_timestamp: Option<&str>,
        until_timestamp: Option<&str>,
        quiet: bool,
        extensions: &[String],
    ) -> Result<Vec<DocFileEntry>, String> {
        let ext_str = extensions.join(";");
        let mut query = if ext_str.is_empty() {
            // No extension -> empty result
            String::from("ext:nonexistent")
        } else {
            format!("ext:{}", ext_str)
        };

        if let Some(folder_path) = folder {
            let folder_str = folder_path.to_string_lossy();
            query = format!("\"{}\" {}", folder_str, query);
        }

        // Exclude recycle bin, system dirs, and common dev-tool caches,
        // so index/temp files aren't parsed as documents.
        let excludes = [
            "\\$Recycle.Bin",
            "System Volume Information",
            ".vscode\\extensions",
            "IndexData\\index",
            "\\.git\\",
            "\\target\\",
            "\\node_modules\\",
            "\\Temp\\",
            "\\tmp\\",
        ];
        for exclude in excludes {
            query = format!("{} !\"{}\"", query, exclude);
        }

        // Time-range query
        match (since_timestamp, until_timestamp) {
            (Some(since), Some(until)) => {
                // Range: dm:>since dm:<until
                query = format!("{} dm:>={} dm:<={}", query, since, until);
            }
            (Some(since), None) => {
                // Start only: dm:>since
                query = format!("{} dm:>={}", query, since);
            }
            (None, Some(until)) => {
                // End only: dm:<until
                query = format!("{} dm:<={}", query, until);
            }
            (None, None) => {
                // Full scan, no time limit
            }
        }

        let wide_query = to_wide(&query);
        let query_time = Instant::now();
        if !quiet {
            println!(" ====== query: {:?}", query);
        }

        // Copy optional fn pointers (extern "C" fn is Copy) to avoid repeated
        // Option matching in the loop.
        let get_size_fn = self.get_result_size;
        let get_date_fn = self.get_result_date_modified;
        // When all three SDK functions are available, read file size and
        // modified time directly from the Everything result list,
        // avoiding a GetFileAttributesExW syscall per file.
        let use_everything_attrs =
            self.set_request_flags.is_some() && get_size_fn.is_some() && get_date_fn.is_some();

        unsafe {
            (self.reset)();
            (self.set_search_w)(wide_query.as_ptr());
            (self.set_max)(500000);

            // Ask Everything to include size and date_modified in results.
            // Must be called before Query; skip on old (<1.4.1) without this fn,
            // fall back to GetFileAttributesExW later.
            if use_everything_attrs {
                if let Some(f) = self.set_request_flags {
                    f(EVERYTHING_REQUEST_FILE_NAME
                        | EVERYTHING_REQUEST_PATH
                        | EVERYTHING_REQUEST_SIZE
                        | EVERYTHING_REQUEST_DATE_MODIFIED);
                }
            }

            let mut everything_count = 0;
            let ok = (self.query_w)(1);
            if ok == 0 {
                let err = (self.get_last_error)();
                if err == EVERYTHING_ERROR_IPC {
                    return Err(i18n::lang().t("scanner_ipc_unavailable").into());
                }
                return Err(i18n::lang().tr(
                    "scanner_query_fail",
                    &[err.to_string().as_str()],
                ));
            }

            // Must use GetNumResults, not GetNumFileResults:
            // custom request flags trigger v2 query where GetNumFileResults
            // always returns 0.
            // ext: query matches files only, so GetNumResults == file count.
            let count = (self.get_num_results)();
            if !quiet {
                println!("[scan] Everything returned {} document files", count);
            }
            let mut results = Vec::with_capacity(count as usize);
            let mut skipped_empty = 0u32;

            for i in 0..count {
                // Classic API: returns pointer directly
                let name_ptr = (self.get_result_file_name_w)(i);
                let file_name = ptr_to_string(name_ptr);

                let path_ptr = (self.get_result_path_w)(i);
                let dir_path = ptr_to_string(path_ptr);

                if dir_path.is_empty() || file_name.is_empty() {
                    skipped_empty += 1;
                    if !quiet && skipped_empty <= 5 {
                        println!(
                            "[scan] Skipped empty value #{}: dir='{}' name='{}'",
                            i, dir_path, file_name
                        );
                    }
                    continue;
                }

                let mut dir_path2 = dir_path.to_string();
                if dir_path2.len() == 2 && dir_path2.ends_with(':') {
                    dir_path2 = format!("{}\\", dir_path2);
                }

                let full_path = PathBuf::from(&dir_path2).join(&file_name);

                // Prefer reading size/modified directly from Everything result
                // list to avoid one GetFileAttributesExW syscall per file;
                // fall back to filesystem when SDK fn is unavailable (<1.4.1).
                let (date_modified, size) = if use_everything_attrs {
                    everything_count += 1;
                    let mut ft: FILETIME_SDK = std::mem::zeroed();
                    if let Some(df) = get_date_fn {
                        df(i, &mut ft);
                    }
                    let modified = (ft.dwHighDateTime as u64) << 32 | (ft.dwLowDateTime as u64);

                    let mut sz: i64 = 0;
                    let size_ok = if let Some(sf) = get_size_fn {
                        sf(i, &mut sz)
                    } else {
                        0
                    };
                    let size = if size_ok != 0 { sz as u64 } else { 0 };
                    (modified, size)
                } else {
                    get_file_attr(&full_path)
                };

                results.push(DocFileEntry {
                    full_path,
                    file_name,
                    date_modified,
                    size,
                });
            }

            if !quiet {
                if skipped_empty > 0 {
                    println!("[scan] Skipped {} empty results total", skipped_empty);
                }
                println!("[scan] Valid files {} , info fetched from Everything {}", results.len(), everything_count);
            }

            if !quiet {
                println!(" ====== query end: {} ms", query_time.elapsed().as_millis());
            }
            Ok(results)
        }
    }
}

/// Fallback: when Everything's GetResultSize/GetResultDateModified is
/// unavailable (<1.4.1), get modified time and size via Windows API.
fn get_file_attr(path: &Path) -> (u64, u64) {
    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut data: WIN32_FILE_ATTRIBUTE_DATA = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileAttributesExW(
            wide_path.as_ptr(),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut _,
        )
    };
    if ok == 0 {
        return (0, 0);
    }

    let modified = (data.ftLastWriteTime.dwHighDateTime as u64) << 32
        | (data.ftLastWriteTime.dwLowDateTime as u64);
    let size = (data.nFileSizeHigh as u64) << 32 | (data.nFileSizeLow as u64);
    (modified, size)
}

/// Build UTF-16 wide repr of drive root "X:\" + null (4 u16 total).
/// Caller must ensure drive is ASCII A-Z.
fn make_drive_root_wide(drive: char) -> [u16; 4] {
    [
        drive as u16,
        b':' as u16,
        b'\\' as u16,
        0, // null terminator
    ]
}

/// Check whether drive root is accessible (filesystem mounted).
/// Filters transitional states where USB type changed but volume not yet mounted.
/// Returns true if root is accessible.
unsafe fn is_root_accessible(wide_root: &[u16]) -> bool {
    let mut attr_data: WIN32_FILE_ATTRIBUTE_DATA = std::mem::zeroed();
    GetFileAttributesExW(
        wide_root.as_ptr(),
        GetFileExInfoStandard,
        &mut attr_data as *mut _ as *mut core::ffi::c_void,
    ) != 0
}

/// List all available drives (A-Z).
/// Uses GetLogicalDrives + GetDriveTypeW to avoid read_dir blocking.
/// Extra root-access check for removable devices (unmounted volume).
pub fn list_available_drives() -> Vec<char> {
    let mut drives = Vec::new();

    unsafe {
        // Get all logical drives in the system
        let logical_drives = GetLogicalDrives();
        if logical_drives == 0 {
            return drives;
        }

        for c in b'A'..=b'Z' {
            let drive_bit = 1 << (c - b'A');
            if logical_drives & drive_bit != 0 {
                let drive_letter = c as char;
                let wide_root = make_drive_root_wide(drive_letter);

                // Get drive type
                let drive_type = GetDriveTypeW(wide_root.as_ptr());

                // Accept fixed (3), removable (2 / USB / mobile HDD), remote (4);
                // skip floppy (DRIVE_REMOVABLE + A:/B:), CD-ROM (5), unknown.
                let is_removable = drive_type == 2;
                let is_floppy = is_removable && (drive_letter == 'A' || drive_letter == 'B');
                if !is_floppy && (drive_type == 2 || drive_type == 3 || drive_type == 4) {
                    // Extra root-access check for removable; skip transitional state
                    if !is_removable || is_root_accessible(&wide_root) {
                        drives.push(drive_letter);
                    }
                }
            }
        }
    }

    drives
}

/// Drive path cache - avoid repeated string allocation
static DRIVE_PATH_CACHE: std::sync::Mutex<[Option<(char, [u16; 4])>; 26]> =
    std::sync::Mutex::new([None; 26]);

/// Check whether a drive is still available (detects removed drives).
///
/// When unavailable, the DriveState stays in memory (state: Arc<Vec<...>>),
/// but its tantivy index / SQLite DB live on the missing drive. Calling
/// reader.reload() or indexer.commit() then leaves tantivy's mmap region
/// invalid -> SIGSEGV on access (uncatchable by catch_unwind) and a crash.
///
/// So always check drive availability before searching/syncing; skip removed drives.
///
/// Two steps:
/// 1. GetDriveTypeW - quick drive type (removable/fixed/remote)
/// 2. GetFileAttributesExW - extra root-access check for removable
///
/// Lock optimization: copy path inside lock, release immediately;
/// GetDriveTypeW runs outside the lock to avoid blocking others on the global Mutex.
pub fn is_drive_available(drive: char) -> bool {
    let cache_index = (drive as u8 - b'A') as usize;
    if cache_index >= 26 {
        return false;
    }

    // Inside lock: take path copy ([u16;4] is Copy), release lock at once
    let wide_path: [u16; 4] = {
        let mut cache = DRIVE_PATH_CACHE.lock().unwrap();
        match cache[cache_index] {
            Some((cached_drive, path)) if cached_drive == drive => path,
            _ => {
                let path = make_drive_root_wide(drive);
                cache[cache_index] = Some((drive, path));
                path
            }
        }
    }; // lock released

    unsafe {
        let drive_type = GetDriveTypeW(wide_path.as_ptr());

        // DRIVE_REMOVABLE = 2, DRIVE_FIXED = 3, DRIVE_REMOTE = 4
        if !(drive_type >= 2 && drive_type <= 4) {
            return false;
        }

        // Extra root-access check for removable; skip unmounted USB volume
        if drive_type == 2 {
            return is_root_accessible(&wide_path);
        }
        true
    }
}

/// Strip drive prefix from path, return relative path.
/// e.g. "D:\document\2024\sales.xlsx" -> "document\2024\sales.xlsx"
pub fn strip_drive_prefix(path: &std::path::Path) -> String {
    let relative: std::path::PathBuf = path
        .components()
        .filter(|c| !matches!(c, std::path::Component::Prefix(_)))
        .collect();
    relative.to_string_lossy().to_string()
}

/// Convert Windows FILETIME (u64) to Everything date string YYYYMMDDHHMMSS
pub fn filetime_to_everything_str(filetime: u64) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

    let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ft = FILETIME {
        dwLowDateTime: (filetime & 0xFFFFFFFF) as u32,
        dwHighDateTime: (filetime >> 32) as u32,
    };

    let ok = unsafe { FileTimeToSystemTime(&ft, &mut utc_st) };
    if ok == 0 {
        return "19700101T000000".to_string();
    }

    // FileTimeToSystemTime returns UTC; convert to local (Everything dm:> uses local)
    let mut local_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) };
    if ok == 0 {
        return "19700101T000000".to_string();
    }

    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}",
        local_st.wYear,
        local_st.wMonth,
        local_st.wDay,
        local_st.wHour,
        local_st.wMinute,
        local_st.wSecond
    )
}
