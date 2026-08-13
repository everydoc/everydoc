//! User config persistence: column widths, extractor, OCR, directories

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Built-in document extensions
pub const BUILTIN_EXTENSIONS: &[&str] = &["xlsx", "xls", "xlsb", "docx", "doc", "pptx", "ppt", "pdf"];

/// Custom command for unknown file types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnknownCommand {
    pub extension: String,
    pub command: String,
}

/// Document extractor config
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractorConfig {
    /// Disabled built-in extensions
    #[serde(default)]
    pub disabled_extensions: Vec<String>,

    /// Text file extensions (txt, md, csv, etc.)
    #[serde(default)]
    pub text_extensions: Vec<String>,

    /// Unknown type → custom command ({} = file path)
    #[serde(default)]
    pub unknown_commands: Vec<UnknownCommand>,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            disabled_extensions: Vec::new(),
            text_extensions: Vec::new(),
            unknown_commands: Vec::new(),
        }
    }
}

impl ExtractorConfig {
    /// All scan extensions (builtin + text + unknown)
    pub fn get_scan_extensions(&self) -> Vec<String> {
        let mut exts: Vec<String> = BUILTIN_EXTENSIONS
            .iter()
            .filter(|e| !self.disabled_extensions.contains(&e.to_string()))
            .map(|e| e.to_string())
            .collect();
        exts.extend(self.text_extensions.clone());
        exts.extend(self.unknown_commands.iter().map(|c| c.extension.clone()));
        exts
    }

    /// Check if text extension
    pub fn is_text_extension(&self, ext: &str) -> bool {
        self.text_extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(ext))
    }

    /// Get custom command for extension
    pub fn get_unknown_command(&self, ext: &str) -> Option<&str> {
        self.unknown_commands
            .iter()
            .find(|c| c.extension.eq_ignore_ascii_case(ext))
            .map(|c| c.command.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    /// Column widths (px)
    pub col_name_width: f32,
    pub col_path_width: f32,
    pub col_size_width: f32,
    pub col_time_width: f32,

    /// Recent custom directories
    #[serde(default)]
    pub custom_directories: Vec<String>,

    /// OCR languages (tesseract codes, +-separated)
    #[serde(default = "default_ocr_languages")]
    pub ocr_languages: String,

    /// Extractor config
    #[serde(default)]
    pub extractor: ExtractorConfig,

    /// UI language code (e.g. "en", "zh-CN"). Empty => auto-detect on launch.
    #[serde(default)]
    pub language: String,
}

fn default_ocr_languages() -> String {
    "chi_sim+eng".to_string()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            col_name_width: 250.0,
            col_path_width: 400.0,
            col_size_width: 80.0,
            col_time_width: 150.0,
            custom_directories: Vec::new(),
            ocr_languages: default_ocr_languages(),
            extractor: ExtractorConfig::default(),
            language: String::new(),
        }
    }
}

impl UserConfig {
    fn config_path() -> PathBuf {
        let mut path = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("everydoc");
        path.push("config.json");
        path
    }

    /// Load config from disk
    pub fn load() -> Self {
        let path = Self::config_path();

        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(config) = serde_json::from_str(&content) {
                return config;
            }
        }

        Self::default()
    }

    /// Save config to disk
    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();

        // Ensure parent dir exists
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create config directory: {}", e))?;
        }

        let content = serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {}", e))?;

        fs::write(&path, content)
            .map_err(|e| format!("Failed to write config file: {}", e))?;

        Ok(())
    }

    /// Add directory to history (dedup, max 10)
    pub fn add_custom_directory(&mut self, dir: String) {
        // Remove existing
        self.custom_directories.retain(|d| d != &dir);

        // Prepend
        self.custom_directories.insert(0, dir);

        // Keep max 10
        self.custom_directories.truncate(10);
    }
}