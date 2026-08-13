//! Internationalization (i18n).
//!
//! Language packs live as JSON files in `<exe_dir>/lang/<code>.json`.
//! Each file is a flat `{ "key": "value", ... }` map with a special
//! `__name__` entry holding the language's display name.
//!
//! Static UI strings are bound to a Slint `global I18n` whose properties are
//! filled from [`I18n::apply_to_slint`]. Dynamic runtime strings (status
//! lines, error messages) are produced with [`I18n::tr`]/[`I18n::t`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, RwLock};

use serde_json::Value;

/// The active language pack, resolved once at startup and swappable at runtime
/// (when the user changes the UI language in the settings dialog).
static CURRENT: LazyLock<RwLock<Lang>> = LazyLock::new(|| RwLock::new(Lang::load("en")));

/// Resolve and load the language to use at launch.
///
/// `preferred` is the user's saved choice (empty string => auto-detect from the
/// OS UI language). Falls back gracefully through detected -> `en` -> first.
pub fn init_language(preferred: &str) {
    let code = Lang::resolve_language(preferred);
    *CURRENT.write().unwrap() = Lang::load(&code);
}

/// Switch the active language explicitly (user choice in the dialog).
pub fn set_language(code: &str) {
    *CURRENT.write().unwrap() = Lang::load(code);
}

/// Read-only access to the active language pack.
pub fn lang() -> std::sync::RwLockReadGuard<'static, Lang> {
    CURRENT.read().unwrap()
}

/// Code of the active language (e.g. `"en"`, `"zh-CN"`).
pub fn current_language_code() -> String {
    lang().lang_code.clone()
}

/// A loaded language pack.
#[derive(Clone)]
pub struct Lang {
    pub lang_code: String,
    pub lang_name: String,
    dict: HashMap<String, String>,
}

impl Lang {
    /// Directory that holds the language JSON files (next to the executable).
    pub fn lang_dir() -> PathBuf {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        exe.parent()
            .map(|p| p.join("lang"))
            .unwrap_or_else(|| PathBuf::from("lang"))
    }

    /// Load a language by code. Falls back to `en`, then to an empty pack
    /// (so `tr` still returns the key instead of panicking).
    pub fn load(lang_code: &str) -> Lang {
        let try_load = |code: &str| -> Option<(String, HashMap<String, String>)> {
            let path = Self::lang_dir().join(format!("{code}.json"));
            let text = std::fs::read_to_string(&path).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            let obj = v.as_object()?;
            let mut dict = HashMap::new();
            let mut name = code.to_string();
            for (k, val) in obj {
                if k == "__name__" {
                    if let Some(s) = val.as_str() {
                        name = s.to_string();
                    }
                } else if let Some(s) = val.as_str() {
                    dict.insert(k.clone(), s.to_string());
                }
            }
            Some((name, dict))
        };

        if let Some((name, dict)) = try_load(lang_code) {
            return Lang {
                lang_code: lang_code.to_string(),
                lang_name: name,
                dict,
            };
        }
        if lang_code != "en" {
            if let Some((name, dict)) = try_load("en") {
                return Lang {
                    lang_code: "en".to_string(),
                    lang_name: name,
                    dict,
                };
            }
        }
        Lang {
            lang_code: lang_code.to_string(),
            lang_name: lang_code.to_string(),
            dict: HashMap::new(),
        }
    }

    /// Translate `key`, substituting `{}` (positional, left-to-right) or
    /// `{0}`, `{1}`, ... placeholders with `args`.
    pub fn tr(&self, key: &str, args: &[&str]) -> String {
        let tmpl = self
            .dict
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string());
        format_template(&tmpl, args)
    }

    /// Translate `key` without arguments.
    pub fn t(&self, key: &str) -> String {
        self.tr(key, &[])
    }

    /// Enumerate available languages: `(code, display_name)`.
    pub fn available_languages() -> Vec<(String, String)> {
        let dir = Self::lang_dir();
        let mut out: Vec<(String, String)> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let path = e.path();
                if path.extension().and_then(|s| s.to_str()) != Some("json") {
                    continue;
                }
                let stem = match path.file_stem().and_then(|s| s.to_str()) {
                    Some(s) => s.to_string(),
                    None => continue,
                };
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                let v: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let name = v
                    .get("__name__")
                    .and_then(|x| x.as_str())
                    .unwrap_or(&stem)
                    .to_string();
                out.push((stem, name));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Distinct values of `key` across every bundled language pack.
    /// Used e.g. to recognize preview-file suffixes in any language so cache
    /// cleanup keeps working after the UI language changes.
    pub fn all_lang_values(key: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (code, _) in Self::available_languages() {
            let v = Self::load(&code).t(key);
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    /// Map the OS UI language to a bundled language code.
    pub fn detect_system_language() -> String {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
            let id = unsafe { GetUserDefaultUILanguage() };
            let primary = id & 0x3FF;
            return match id {
                0x0404 | 0x0C04 | 0x1404 => "zh-TW", // Traditional Chinese
                _ => match primary {
                    0x01 => "ar",  // Arabic
                    0x04 => "zh-CN", // Simplified Chinese
                    0x07 => "de",  // German
                    0x09 => "en",  // English
                    0x0A => "es",  // Spanish
                    0x0C => "fr",  // French
                    0x11 => "ja",  // Japanese
                    0x12 => "ko",  // Korean
                    0x16 => "pt",  // Portuguese
                    0x19 => "ru",  // Russian
                    0x39 => "hi",  // Hindi
                    _ => "en",
                },
            }
            .to_string();
        }
        #[cfg(not(windows))]
        {
            "en".to_string()
        }
    }

    /// Resolve the language to actually use:
    /// explicit choice (if it exists) -> detected system language -> `en`
    /// -> first available -> `en`.
    pub fn resolve_language(preferred: &str) -> String {
        let avail: Vec<String> = Self::available_languages()
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        if !preferred.is_empty() && avail.contains(&preferred.to_string()) {
            return preferred.to_string();
        }
        let detected = Self::detect_system_language();
        if avail.contains(&detected) {
            return detected;
        }
        if avail.contains(&"en".to_string()) {
            return "en".to_string();
        }
        avail.into_iter().next().unwrap_or_else(|| "en".to_string())
    }
}

/// Substitute `{}` / `{n}` placeholders. Positional `{0}` wins when present.
fn format_template(tmpl: &str, args: &[&str]) -> String {
    if tmpl.contains("{0}") {
        let mut s = tmpl.to_string();
        for (i, a) in args.iter().enumerate() {
            s = s.replace(&format!("{{{i}}}"), a);
        }
        return s;
    }
    let mut s = tmpl.to_string();
    for a in args {
        if let Some(pos) = s.find("{}") {
            s.replace_range(pos..pos + 2, a);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_substitution() {
        let mut d = HashMap::new();
        d.insert("two".to_string(), "a={} b={}".to_string());
        d.insert("pos".to_string(), "{1}-{0}".to_string());
        let t = Lang {
            lang_code: "x".into(),
            lang_name: "x".into(),
            dict: d,
        };
        assert_eq!(t.tr("two", &["X", "Y"]), "a=X b=Y");
        assert_eq!(t.tr("pos", &["A", "B"]), "B-A");
        assert_eq!(t.tr("missing", &[]), "missing");
    }
}
