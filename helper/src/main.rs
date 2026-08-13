//! everydoc_extractous — child-process text extractor
//!
//! Links extractous (GraalVM + Apache Tika) to extract text from PDF / .doc / .ppt.
//! Talks to the main process over stdin/stdout; OS reclaims all JVM memory on exit.
//!
//! Wire protocol (line protocol + length prefix):
//!   main → stdin:  <file_path>\n
//!   stdout → main: OK <len>\n<len bytes UTF-8>   (success)
//!                  or ERR <message>\n              (failure)
//!   stdin EOF → child exits

use extractous::Extractor;
use std::io::{self, BufRead, Write};

/// Ensure tesseract OCR is on the process PATH for extractous/tika to find.
///
/// Lookup order:
/// 1. `tesseract/tesseract.exe` next to the exe (portable bundle, ready to use)
/// 2. tesseract already on the system PATH
/// 3. common install location `C:\Program Files\Tesseract-OCR`
fn ensure_tesseract_in_path() {
    // 1. Prefer portable tesseract/ next to the exe
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let portable_dir = dir.join("tesseract");
            let portable_exe = portable_dir.join("tesseract.exe");
            if portable_exe.exists() {
                // tesseract finds language data via the TESSDATA_PREFIX env var
                let tessdata_dir = portable_dir.join("tessdata");
                if tessdata_dir.exists() {
                    std::env::set_var("TESSDATA_PREFIX", &portable_dir);
                }
                // Prepend portable dir to PATH so extractous/tika can find tesseract
                if let Ok(path) = std::env::var("PATH") {
                    std::env::set_var(
                        "PATH",
                        format!("{};{}", portable_dir.display(), path),
                    );
                }
                eprintln!(
                    "[tesseract] using portable bundle: {}",
                    portable_dir.display()
                );
                return;
            }
        }
    }

    // 2. Check whether tesseract is already on the system PATH
    let already = std::process::Command::new("tesseract")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok();
    if already {
        eprintln!("[tesseract] using version from system PATH");
        return;
    }

    // 3. Check common install locations
    for dir in [
        r"C:\Program Files\Tesseract-OCR",
        r"C:\Program Files (x86)\Tesseract-OCR",
    ] {
        if std::path::Path::new(dir).join("tesseract.exe").exists() {
            if let Ok(path) = std::env::var("PATH") {
                std::env::set_var("PATH", format!("{};{}", dir, path));
            }
            eprintln!("[tesseract] using system installation: {}", dir);
            return;
        }
    }

    eprintln!("[tesseract] not found; OCR will be unavailable (text extraction unaffected)");
}

/// Build the extractous Extractor (OCR config).
///
/// `ocr_languages`: tesseract language codes joined with + (e.g. "chi_sim+eng")
fn make_extractor(ocr_languages: &str) -> Extractor {
    Extractor::new()
        .set_extract_string_max_length(2_000_000)
        .set_ocr_config(
            extractous::TesseractOcrConfig::default()
                .set_language(ocr_languages)
                .set_timeout_seconds(90)
                .set_enable_image_preprocessing(true)
                .set_apply_rotation(true),
        )
        .set_pdf_config(
            extractous::PdfParserConfig::default()
                .set_ocr_strategy(extractous::PdfOcrStrategy::AUTO),
        )
}

/// Write success result: OK <len>\n<bytes>
fn write_ok(stdout: &mut impl Write, content: &str) {
    let bytes = content.as_bytes();
    let _ = write!(stdout, "OK {}\n", bytes.len());
    let _ = stdout.write_all(bytes);
    let _ = stdout.flush();
}

/// Write error result: ERR <msg>\n
fn write_err(stdout: &mut impl Write, msg: &str) {
    let clean = msg.replace('\n', " ").replace('\r', " ");
    let _ = writeln!(stdout, "ERR {}", clean);
    let _ = stdout.flush();
}

fn main() {
    ensure_tesseract_in_path();

    // OCR language passed by main process as a CLI arg (e.g. everydoc_extractous.exe chi_sim+eng)
    let ocr_languages = std::env::args()
        .nth(1)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "chi_sim+eng".to_string());
    eprintln!("[extractous] OCR languages: {}", ocr_languages);

    let extractor = make_extractor(&ocr_languages);
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let file_path = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let file_path = file_path.trim();
        if file_path.is_empty() {
            continue;
        }

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            extractor.extract_file_to_string(file_path)
        }));

        match result {
            Ok(Ok((text, _metadata))) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    write_ok(&mut stdout, "[empty document or images only]");
                } else {
                    write_ok(&mut stdout, trimmed);
                }
            }
            Ok(Err(e)) => {
                write_err(&mut stdout, &format!("{}", e));
            }
            Err(_) => {
                write_err(&mut stdout, "extractous internal panic (file may be corrupt)");
            }
        }
    }
}
