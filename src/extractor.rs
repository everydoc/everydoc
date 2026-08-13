//! Document text extraction: Excel, Word, PPT, PDF, text types, custom commands

use calamine::{open_workbook_auto, Data, Reader};
use std::io::{BufReader, Read as IoRead};
use std::path::Path;

use crate::config::ExtractorConfig;
use crate::helper;
use csv::ReaderBuilder;
use encoding_rs::{
    Encoding, WINDOWS_1252, GBK, GB18030,
    WINDOWS_1251, WINDOWS_1250, SHIFT_JIS, BIG5, EUC_KR
};
use std::fs;

/// Auto-select extractor by file extension
pub fn extract_text_auto(path: &Path, config: &ExtractorConfig) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();

    let start = std::time::Instant::now();

    // Custom command (highest priority)
    if let Some(cmd_template) = config.get_unknown_command(&ext) {
        let result = extract_via_command(path, cmd_template);
        let elapsed = start.elapsed();
        if elapsed.as_secs() >= 50 {
            eprintln!(
                "[debug] Command execution took {:.1}s (>=50s): {}",
                elapsed.as_secs_f64(),
                path.display()
            );
        }
        return result;
    }

    // Text type - read file directly
    if config.is_text_extension(&ext) {
        let result = if ext == "csv" {
            extract_csv_text(path)
        } else {
            extract_text_file(path)
        };
        let elapsed = start.elapsed();
        if elapsed.as_secs() >= 50 {
            eprintln!(
                "[debug] Text read took {:.1}s (>=50s): {}",
                elapsed.as_secs_f64(),
                path.display()
            );
        }
        return result;
    }

    // Built-in types
    let result = match ext.as_str() {
        "xlsx" | "xls" | "xlsb" => extract_excel_text(path),
        "docx" => extract_docx_text(path),
        "doc" => extract_text(path),
        "pptx" => extract_pptx_text(path),
        "ppt" => extract_text(path),
        "pdf" => extract_text(path),
        _ => Err(format!("Unsupported file format: {}", ext)),
    };
    let elapsed = start.elapsed();
    if elapsed.as_secs() >= 50 {
        eprintln!(
            "[debug] Parse took {:.1}s (>=50s): {}",
            elapsed.as_secs_f64(),
            path.display()
        );
    }
    result
}

/// Parse CSV with global row dedup
fn extract_csv_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path)
        .map_err(|e| format!("Failed to read file {}: {}", path.display(), e))?;

    // try UTF-8
    if let Ok(s) = std::str::from_utf8(&bytes) {
        return parse_csv_content(s, path);
    }

    // try other
    let candidates: &[&Encoding] = &[
        WINDOWS_1252,
        GBK,
        GB18030,
        WINDOWS_1251,
        WINDOWS_1250,
        SHIFT_JIS,
        BIG5,
        EUC_KR,
    ];

    for enc in candidates {
        let (cow, _, had_errors) = enc.decode(&bytes);
        if !had_errors {
            return parse_csv_content(&cow, path);
        }
    }

    // finally, use lossy encoding
    let content = String::from_utf8_lossy(&bytes);
    parse_csv_content(&content, path)
}

fn parse_csv_content(content: &str, path: &Path) -> Result<String, String> {
    let mut rdr = ReaderBuilder::new()
        .flexible(true)
        .has_headers(false)
        .from_reader(content.as_bytes());

    let mut seen = std::collections::HashSet::new();
    let mut texts = Vec::new();

    for result in rdr.records() {
        // one line err, continue
        let record = match result {
            Ok(r) => r,
            Err(e) => {
                eprintln!("Warning: skipping unparseable row ({}): {}", path.display(), e);
                continue;
            }
        };

        for field in &record {
            let field = field.trim();
            if field.is_empty() {
                continue;
            }

            let field = field.to_owned();
            if seen.insert(field.clone()) {
                texts.push(field);
            }
        }
    }

    Ok(texts.join(" "))
}

/// Read as text file, UTF-8 with lossy fallback
fn extract_text_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read file {}: {}", path.display(), e))?;

    if bytes.is_empty() {
        return Ok(String::new());
    }

    // Try UTF-8 first, fallback to lossy
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) => {
            let bytes = e.into_bytes();
            Ok(String::from_utf8_lossy(&bytes).to_string())
        }
    }
}

/// Extract via custom command ({} replaced with file path)
fn extract_via_command(path: &Path, command_template: &str) -> Result<String, String> {
    let path_str = path.to_str().unwrap_or("");
    if path_str.is_empty() {
        return Err(format!("Invalid path: {}", path.display()));
    }

    let command = command_template.replace("{}", path_str);

    let output = std::process::Command::new("cmd")
        .args(["/C", &command])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| format!("Failed to execute command: {}", e))?;

    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        if stdout.trim().is_empty() {
            Err(format!("Command returned empty content: {}", command))
        } else {
            Ok(stdout)
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        Err(format!("Command failed (exit {}): {}", output.status, stderr))
    }
}

// ─── Excel ──────────────────────────────────────────────

/// Extract cell text from all sheets (global dedup)
pub fn extract_excel_text(path: &Path) -> Result<String, String> {
    let mut workbook =
        open_workbook_auto(path).map_err(|e| format!("Failed to open file {}: {}", path.display(), e))?;

    let mut all_texts: Vec<String> = Vec::new();
    let sheet_names: Vec<String> = workbook.sheet_names().to_vec();

    // Global dedup across sheets
    let mut seen = std::collections::HashSet::new();

    for name in &sheet_names {
        let range = match workbook.worksheet_range(name) {
            Ok(range) => range,
            Err(e) => {
                eprintln!("[warn] Failed to read worksheet '{}': {}", name, e);
                continue;
            }
        };

        for row in range.rows() {
            for cell in row {
                let text = match cell {
                    Data::Empty => continue,
                    Data::String(s) => {
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        trimmed.to_string()
                    }
                    Data::Float(f) => format_float(*f),
                    Data::Int(i) => i.to_string(),
                    Data::Bool(b) => b.to_string(),
                    Data::DateTime(dt) => dt.to_string(),
                    Data::DateTimeIso(s) => s.clone(),
                    Data::DurationIso(s) => s.clone(),
                    Data::Error(_) => continue,
                };

                if seen.insert(text.clone()) {
                    all_texts.push(text);
                }
            }
        }
    }

    Ok(all_texts.join(" "))
}

// ─── Word (.docx / .doc) ────────────────────────────────

/// Extract text from Word (paragraphs + tables)
pub fn extract_docx_text(path: &Path) -> Result<String, String> {
    let buf = std::fs::read(path).map_err(|e| format!("Failed to read file {}: {}", path.display(), e))?;

    // Catch panics from docx-rs (may panic on corrupt zip)
    let docx = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| docx_rs::read_docx(&buf)))
        .map_err(|_| format!("Failed to parse docx (internal panic, file may be corrupt): {}", path.display()))?
        .map_err(|e| format!("Failed to parse docx {}: {}", path.display(), e))?;

    let mut texts: Vec<String> = Vec::new();

    for element in &docx.document.children {
        match element {
            docx_rs::DocumentChild::Paragraph(p) => {
                let text = p.raw_text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    texts.push(trimmed.to_string());
                }
            }
            docx_rs::DocumentChild::Table(t) => {
                extract_table_text(t, &mut texts);
            }
            _ => {}
        }
    }

    Ok(texts.join(" "))
}

/// Recursively extract table text
fn extract_table_text(table: &docx_rs::Table, texts: &mut Vec<String>) {
    for row_child in &table.rows {
        let docx_rs::TableChild::TableRow(row) = row_child;
        for cell_child in &row.cells {
            let docx_rs::TableRowChild::TableCell(cell) = cell_child;
            for content in &cell.children {
                match content {
                    docx_rs::TableCellContent::Paragraph(p) => {
                        let text = p.raw_text();
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            texts.push(trimmed.to_string());
                        }
                    }
                    docx_rs::TableCellContent::Table(nested) => {
                        extract_table_text(nested, texts);
                    }
                    _ => {}
                }
            }
        }
    }
}

// ─── PPT (.pptx / .ppt) ────────────────────────────────

/// Extract text from all slides
pub fn extract_pptx_text(path: &Path) -> Result<String, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("Failed to open file {}: {}", path.display(), e))?;
    let reader = BufReader::new(file);

    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| format!("Failed to unzip pptx {}: {}", path.display(), e))?;

    let mut texts: Vec<String> = Vec::new();

    // Collect slide XML indices
    let mut slide_indices: Vec<usize> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(file_entry) = archive.by_index(i) {
            let name = file_entry.name().to_lowercase();
            // Only slideN.xml, exclude layouts/masters
            if name.starts_with("ppt/slides/slide") && name.ends_with(".xml") {
                slide_indices.push(i);
            }
        }
    }

    // Sort by slide number
    slide_indices.sort_by_key(|&i| {
        let name = archive
            .by_index(i)
            .map(|f| f.name().to_string())
            .unwrap_or_default();
        // Extract slide number
        name.trim_start_matches("ppt/slides/slide")
            .trim_end_matches(".xml")
            .parse::<u32>()
            .unwrap_or(0)
    });

    for idx in slide_indices {
        let mut file_entry = match archive.by_index(idx) {
            Ok(f) => f,
            Err(_) => continue,
        };

        let mut xml_content = String::new();
        if file_entry.read_to_string(&mut xml_content).is_err() {
            continue;
        }

        let slide_text = extract_xml_text(&xml_content);
        if !slide_text.is_empty() {
            texts.push(slide_text);
        }
    }

    Ok(texts.join(" "))
}

/// Extract text nodes from XML (for PPT slides)
fn extract_xml_text(xml: &str) -> String {
    use quick_xml::events::Event;
    use quick_xml::Reader;

    let mut reader = Reader::from_str(xml);
    let mut texts: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(e)) => {
                if let Ok(text) = e.unescape() {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        texts.push(trimmed.to_string());
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    texts.join(" ")
}

// ─── PDF / legacy Office formats ───────────────────────

/// PDF / .doc / .ppt extraction via everydoc_extractous.exe (Apache Tika)
pub fn extract_text(path: &std::path::Path) -> Result<String, String> {
    let path_str = path.to_str().unwrap_or("");
    if path_str.is_empty() {
        return Err(format!("Invalid path: {}", path.display()));
    }
    helper::extract_via_helper(path_str)
}

// ─── Utilities ─────────────────────────────────────────

fn format_float(f: f64) -> String {
    if f == f.floor() && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{:.6}", f)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}