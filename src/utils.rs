use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};

use crate::indexer::SnippetSegment;

// ===== Logger =====

/// Logger that filters harmless warnings
struct FilterLogger;

impl log::Log for FilterLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let msg = format!("{}", record.args());
        let target = record.target();

        // Drop ICU4X CJK segmentation warning
        if msg.contains("segmentation model") {
            return;
        }
        // Drop lopdf noise
        if target.starts_with("lopdf") {
            return;
        }
        eprintln!("[{}] {}: {}", record.level(), target, msg);
    }

    fn flush(&self) {}
}

static LOGGER: FilterLogger = FilterLogger;

pub fn init_logger() {
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(log::LevelFilter::Warn);
}

// ===== Time helpers =====

/// Format FILETIME as a human-readable local time
pub fn format_filetime(ft: u64) -> String {
    if ft == 0 {
        return "—".to_string();
    }

    let filetime = FILETIME {
        dwLowDateTime: (ft & 0xFFFFFFFF) as u32,
        dwHighDateTime: (ft >> 32) as u32,
    };

    let mut utc_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { FileTimeToSystemTime(&filetime, &mut utc_st) };
    if ok == 0 {
        return "—".to_string();
    }

    // UTC -> local time
    let mut local_st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut local_st) };
    if ok == 0 {
        return "—".to_string();
    }

    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local_st.wYear, local_st.wMonth, local_st.wDay, local_st.wHour, local_st.wMinute
    )
}

// ===== Clipboard helper =====

/// Copy UTF-8 text to the Windows clipboard (CF_UNICODETEXT).
/// Returns true on success. Used by the fail-log dialog copy buttons.
pub fn write_clipboard(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let _ = EmptyClipboard();

        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        let mut ok = false;
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem);
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, bytes);
                GlobalUnlock(hmem);
                // On success the system owns the memory; on failure we free it.
                if !SetClipboardData(CF_UNICODETEXT as u32, hmem as _).is_null() {
                    ok = true;
                }
            }
            if !ok {
                GlobalFree(hmem);
            }
        }

        CloseClipboard();
        ok
    }
}

/// Parse date string to (start, end), both YYYY-MM-DD
/// Accepts: 2024 / 2024- / 2024-3 / 2024-03 / 2026-03-1 / 2026-03-03
/// Fills to [first, last] day of range
pub fn normalize_date_input(input: &str) -> Option<(String, String)> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    let parts: Vec<&str> = input.trim_end_matches('-').split('-').collect();

    let year: u16 = parts.get(0)?.parse().ok()?;
    if year < 1900 || year > 2100 {
        return None;
    }

    match parts.len() {
        1 => {
            // Year only
            Some((
                format!("{:04}-01-01", year),
                format!("{:04}-12-31", year),
            ))
        }
        2 => {
            // Year+month
            let month: u16 = if parts[1].is_empty() {
                1 // "2024-" => full year
            } else {
                parts[1].parse().ok()?
            };

            if month < 1 || month > 12 {
                return None;
            }

            if parts[1].is_empty() {
                // "2024-" => full year
                Some((
                    format!("{:04}-01-01", year),
                    format!("{:04}-12-31", year),
                ))
            } else {
                // Last day of month
                let last_day = days_in_month(year, month);
                Some((
                    format!("{:04}-{:02}-01", year, month),
                    format!("{:04}-{:02}-{:02}", year, month, last_day),
                ))
            }
        }
        _ => {
            // Year+month+day
            let month: u16 = parts[1].parse().ok()?;
            let day: u16 = parts[2].parse().ok()?;

            if month < 1 || month > 12 || day < 1 || day > 31 {
                return None;
            }

            let date = format!("{:04}-{:02}-{:02}", year, month, day);
            Some((date.clone(), date))
        }
    }
}

/// Days in month (leap-aware)
pub fn days_in_month(year: u16, month: u16) -> u16 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0) {
                29 // leap year
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Parse YYYY-MM-DD to FILETIME (u64)
pub fn parse_date_to_filetime(date_str: &str) -> Option<u64> {
    let parts: Vec<&str> = date_str.split('-').collect();
    if parts.len() != 3 {
        return None;
    }

    let year: u16 = parts[0].parse().ok()?;
    let month: u16 = parts[1].parse().ok()?;
    let day: u16 = parts[2].parse().ok()?;

    let st = SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
        wDayOfWeek: 0,
    };

    let mut ft = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };

    unsafe {
        if SystemTimeToFileTime(&st, &mut ft) != 0 {
            let time = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
            Some(time)
        } else {
            None
        }
    }
}

/// Time range from preset (start, end)
///
/// All presets: today 00:00 minus N days, end at today 23:59:59.999
pub fn calculate_time_range(preset_index: i32) -> Option<(u64, u64)> {
    /// SYSTEMTIME -> FILETIME (u64)
    fn systemtime_to_filetime(st: &SYSTEMTIME) -> Option<u64> {
        let mut ft = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        unsafe {
            if SystemTimeToFileTime(st, &mut ft) != 0 {
                Some(((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64))
            } else {
                None
            }
        }
    }

    // Local now
    let mut local_now: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut local_now) };

    // Today start
    let today_start_st = SYSTEMTIME {
        wYear: local_now.wYear,
        wMonth: local_now.wMonth,
        wDay: local_now.wDay,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
        wDayOfWeek: 0,
    };
    let today_start_ft = systemtime_to_filetime(&today_start_st)?;

    // Today end
    let today_end_st = SYSTEMTIME {
        wYear: local_now.wYear,
        wMonth: local_now.wMonth,
        wDay: local_now.wDay,
        wHour: 23,
        wMinute: 59,
        wSecond: 59,
        wMilliseconds: 999,
        wDayOfWeek: 0,
    };
    let today_end_ft = systemtime_to_filetime(&today_end_st)?;

    // 1 day in 100ns units
    const DAY_FILETIME: u64 = 10_000_000 * 86_400;

    let start_time = match preset_index {
        0 => return None,                                  // All time
        1 => today_start_ft,                               // Today
        2 => today_start_ft.saturating_sub(7 * DAY_FILETIME),   // Last 7 days
        3 => today_start_ft.saturating_sub(30 * DAY_FILETIME),  // Last 30 days
        4 => today_start_ft.saturating_sub(365 * DAY_FILETIME), // Last year
        _ => return None,
    };

    Some((start_time, today_end_ft))
}

/// Highlight keywords in text (used for filename highlighting)
pub fn highlight_text(text: &str, keywords: &[&str]) -> Vec<SnippetSegment> {
    if keywords.is_empty() {
        return vec![SnippetSegment {
            text: text.to_string(),
            is_keyword: false,
        }];
    }

    // Match on the lowercase string but track original positions
    let text_lower = text.to_lowercase();
    let chars: Vec<char> = text.chars().collect();
    let mut matches: Vec<(usize, usize)> = Vec::new(); // (char_start, char_end)

    for kw in keywords {
        // Skip invalid keywords: empty or pure punctuation
        // (".", "...", "//" etc. would highlight every punctuation run)
        let trimmed = kw.trim();
        if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_alphanumeric()) {
            continue;
        }

        let kw_lower = trimmed.to_lowercase();

        // Find in lowercase string to get byte position
        let mut search_from = 0;
        while let Some(byte_pos) = text_lower[search_from..].find(&kw_lower) {
            let abs_byte_pos = search_from + byte_pos;

            // Byte position -> char position
            let char_start = text[..abs_byte_pos].chars().count();
            let char_end = char_start + kw.chars().count();

            matches.push((char_start, char_end));
            search_from = abs_byte_pos + kw_lower.len();
        }
    }

    if matches.is_empty() {
        return vec![SnippetSegment {
            text: text.to_string(),
            is_keyword: false,
        }];
    }

    // Sort and dedupe
    matches.sort_by_key(|m| m.0);
    let mut segments = Vec::new();
    let mut cursor = 0;

    for (start, end) in matches {
        if start < cursor {
            continue; // skip overlap
        }
        if end > chars.len() {
            continue; // skip out-of-bounds
        }

        // Plain text before the match
        if cursor < start {
            let text_seg: String = chars[cursor..start].iter().collect();
            segments.push(SnippetSegment {
                text: text_seg,
                is_keyword: false,
            });
        }
        // Matched keyword (highlighted)
        let matched: String = chars[start..end].iter().collect();
        segments.push(SnippetSegment {
            text: matched,
            is_keyword: true,
        });
        cursor = end;
    }

    // Remaining text
    if cursor < chars.len() {
        let text_seg: String = chars[cursor..].iter().collect();
        segments.push(SnippetSegment {
            text: text_seg,
            is_keyword: false,
        });
    }

    segments
}

/// Format byte size into a readable string (e.g. "12.5 MB")
pub fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::from("--");
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Recursively compute the total size (bytes) of a directory.
/// Returns 0 if the path is unavailable or unreadable.
pub fn dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size(&p);
        } else if let Ok(md) = entry.metadata() {
            total += md.len();
        }
    }
    total
}

// ===== OCR language scanning =====

/// Map tesseract lang code to display name
pub fn lang_code_to_display(code: &str) -> String {
    match code {
        "eng" => "English".to_string(),
        "chi_sim" => "简体中文".to_string(),
        "chi_sim_vert" => "简体中文（竖排）".to_string(),
        "chi_tra" => "繁體中文".to_string(),
        "chi_tra_vert" => "繁體中文（豎排）".to_string(),
        "jpn" => "日本語".to_string(),
        "jpn_vert" => "日本語（縦書き）".to_string(),
        "kor" => "한국어".to_string(),
        "kor_vert" => "한국어（세로）".to_string(),
        "fra" => "Français".to_string(),
        "deu" => "Deutsch".to_string(),
        "spa" => "Español".to_string(),
        "rus" => "Русский".to_string(),
        "ara" => "العربية".to_string(),
        "hin" => "हिन्दी".to_string(),
        "por" => "Português".to_string(),
        "ita" => "Italiano".to_string(),
        "nld" => "Nederlands".to_string(),
        "vie" => "Tiếng Việt".to_string(),
        "tha" => "ภาษาไทย".to_string(),
        "tur" => "Türkçe".to_string(),
        "pol" => "Polski".to_string(),
        "ukr" => "Українська".to_string(),
        "fas" => "فارسی".to_string(),
        "heb" => "עברית".to_string(),
        "san" => "संस्कृतम्".to_string(),
        "equ" => "数学公式".to_string(),
        _ => code.to_string(),
    }
}

/// Scan tessdata directories for available OCR languages; return
/// (code, display) sorted by display. Excludes `osd`.
///
/// Looks in (deduped): the portable `tesseract/tessdata` next to the exe
/// (bundled by the packaging script) and the system install locations
/// (`C:\Program Files\Tesseract-OCR`, x86 variant). This mirrors the helper
/// subprocess lookup, so a plain `cargo build` run still sees OCR languages
/// when Tesseract is installed on the machine.
pub fn scan_tesseract_languages() -> Vec<(String, String)> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.join("tesseract").join("tessdata"));
        }
    }
    dirs.push(std::path::PathBuf::from(r"C:\Program Files\Tesseract-OCR\tessdata"));
    dirs.push(std::path::PathBuf::from(
        r"C:\Program Files (x86)\Tesseract-OCR\tessdata",
    ));

    let mut seen = std::collections::HashSet::new();
    let mut langs = Vec::new();
    for dir in &dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if let Some(code) = name.strip_suffix(".traineddata") {
                        if code == "osd" || !seen.insert(code.to_string()) {
                            continue;
                        }
                        let display = lang_code_to_display(code);
                        langs.push((code.to_string(), display));
                    }
                }
            }
        }
    }
    langs.sort_by(|a, b| a.1.cmp(&b.1));
    langs
}
