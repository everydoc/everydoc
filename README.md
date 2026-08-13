English | [简体中文](README.zh-CN.md)

# EveryDoc - Full-Text Search for Excel / Word / PDF / PPT Documents

---

## 📖 Overview

EveryDoc is a **full-text search tool for Excel / Word / PPT / PDF documents**, written in Rust and built for Windows. It combines Everything's millisecond-scale file scanning, Tantivy's high-performance full-text indexing, and Tesseract OCR text extraction to deliver **second-level search across huge document collections**.

> This project's features and technology choices were designed by wilon; all code was written by AI. Thanks to Claude, ChatGPT, DeepSeek, and other excellent LLMs.

### Supported file types

- **Built-in**: Excel / Word / PPT / PDF
- **PDF**: text is extracted via OCR and then made fully searchable; the OCR language is configurable (Simplified/Traditional Chinese, English, and more)

    Download languages from: https://github.com/tesseract-ocr/tessdata
    Place them in: `<EveryDoc install dir>\tesseract\tessdata`
    Then: Settings → Change OCR language

- **Extensible**: you can disable indexing for a given document type (e.g. skip PDFs), read custom text documents (txt, md, …), or configure an arbitrary custom extractor for any extension.

    Settings → Extractor config
    Add a custom extractor, e.g. extension `tar.gz`, command `python extract_tar.py {}` (the environment must be set up so the command can run).
    Debugging: open `drive:\.everydoc_index\metadata.db` with a SQLite tool to inspect the index data.

### Search syntax

The index uses character-level 1-gram tokenization (`ngram1`) with the Tantivy QueryParser, and `conjunction_by_default` is enabled (a space means AND).

| Scenario | Syntax | Example |
|----------|--------|---------|
| Plain keyword | type directly | `0758` |
| Special characters (`:` `/` `.` `+` `-` …) | wrap in double quotes | `"https://github.com/"` |
| All conditions must appear | space, `AND`, or `+A +B` | `weilo g` |
| Any condition is enough | `OR` | `weilo OR g` |
| Exclude content | `-` or `NOT` | `weilo -error` |
| Exact substring | double quotes | `"weilog"` |
| File name only | `title:` | `title:report` |
| Content only | `content:` | `content:"error"` |
| Path only | `path_text:` | `path_text:src` |

**Not available**: `*` / `?` wildcards, `~` fuzzy search, and regex (unsupported by the current tokenizer).

**Golden rule**: wrap in double quotes when there are special characters; otherwise just use spaces for ordinary searches.

## 🚀 Installation & Usage

### Requirements

1. **Windows** (Windows 10 or later)
2. **Everything** (required)
   - Download: https://www.voidtools.com/
   - Keep Everything running in the background after installation.

### Build from source

```bash
# Main program + helper subprocess (PDF/PPT/.doc/.ppt extraction via Tika)
cargo build --release
cargo build --release -p everydoc_extractous

# Run
target/release/EveryDoc.exe

# Release
./scripts/build-package.sh [version]
```

Notes:
- The helper exe (`everydoc_extractous.exe`) must sit next to `EveryDoc.exe` in the same folder.
- `lang/` contains the UI language packs (12 languages) and must be placed next to the exe; add your own `<code>.json` to extend.
- Everything64.dll is bundled from `resource/` by the build (see `scripts/build-package.sh`).
- Package a full release zip with: `bash scripts/build-package.sh [version]` (bundles Tesseract OCR if installed, plus LICENSE and THIRD_PARTY_NOTICES.txt).
- **Note**: running the bare `cargo build` output directly on Windows can behave differently from the packaged build (e.g. opening files / folders via the system shell). Always test with the full package built by `scripts/build-package.sh`.

### First run

1. Launch EveryDoc. It will automatically:
   - Detect available drives (C/D/E/…)
   - Create a `.everydoc_index/` folder at the root of each drive (each drive has its own independent index, so removable drives are not re-indexed from scratch)
   - Scan all document files with Everything
   - Extract text content in parallel and build the index

2. **Initial OCR setup** (first run, or trigger manually):
   - Click the gear icon 「⚙️ Settings」in the top-right → 「Extractor config」
   - Recommended: check PDF and save
   - Choose the OCR language (Simplified/Traditional Chinese, English, …)
   - Click 「Save and re-sync」

3. Once initialization finishes, type keywords in the search box to search.

---

## 🌐 Internationalization

The interface language can be changed at runtime from **Settings → Language**. Language packs live as JSON files in the `<exe dir>/lang` folder; you can add your own by dropping a new `<code>.json` file there (see the existing packs for the format). The default language matches the OS UI language, falling back to English.

---

## 📄 License

MIT License

---

## 🙏 Acknowledgements

**Core engines**
- [Everything](https://www.voidtools.com/) - blazing-fast file indexing & scanning, also the inspiration for this project
- [Tantivy](https://github.com/quickwit-oss/tantivy) - Rust full-text search engine
- [jieba-rs](https://github.com/messense/jieba-rs) - Chinese word segmentation
- [Tesseract](https://tesseract-ocr.github.io/) - OCR engine for PDF text extraction

**Document parsing**
- [calamine](https://github.com/tafia/calamine) - Excel (.xlsx / .xls / .xlsb) cell extraction
- [docx-rs](https://github.com/cstuvart/docx-rs) - Word (.docx) document parsing
- [extractous](https://github.com/yobix-ai/extractous) / [Apache Tika](https://tika.apache.org/) - PDF / PPT and other formats (via the bundled helper subprocess)
- [zip](https://github.com/zip-rs/zip2) - ZIP container unpacking (.pptx / .xlsx)
- [quick-xml](https://github.com/tafia/quick-xml) - fast XML parsing
- [csv](https://github.com/BurntSushi/rust-csv) - CSV text parsing
- [encoding_rs](https://github.com/hsivonen/encoding_rs) - character-encoding conversion

**UI & storage**
- [Slint](https://slint.dev/) - modern native UI framework
- [tray-icon](https://github.com/tauri-apps/tray-icon) - system tray icon & menu
- [rusqlite](https://github.com/rusqlite/rusqlite) - SQLite index metadata storage
- [rfd](https://github.com/PolyMeile/rfd) - native file dialogs
