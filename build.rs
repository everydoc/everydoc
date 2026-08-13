use std::fs;
use std::path::PathBuf;

fn main() {
    slint_build::compile("ui/main.slint").unwrap();
    embed_windows_icon();
    copy_resource_dlls();
    copy_lang_packs();
}

/// Embed assets/app.ico into the exe and set version metadata.
/// Compiles app.rc via Windows SDK's rc.exe; no external crates.
#[cfg(windows)]
fn embed_windows_icon() {
    use std::process::Command;

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let rc_file = manifest_dir.join("assets").join("app.rc");
    let ico_file = manifest_dir.join("assets").join("app.ico");

    if !rc_file.exists() || !ico_file.exists() {
        println!("cargo:warning=app.rc or app.ico not found, skipping icon embedding");
        return;
    }

    // Rebuild when resource files change
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let res_file = out_dir.join("app.res");

    // Find rc.exe: Windows Kits first, then PATH
    let kits_root = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut rc_exe: Option<PathBuf> = None;

    if let Ok(entries) = fs::read_dir(&kits_root) {
        // SDK version dirs, newest first
        let mut versions: Vec<_> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name())
            .collect();
        versions.sort_by(|a, b| b.cmp(a));

        for v in &versions {
            let candidate = kits_root.join(v).join("x64").join("rc.exe");
            if candidate.exists() {
                rc_exe = Some(candidate);
                break;
            }
        }
    }

    // Fallback to PATH
    let rc_exe = match rc_exe {
        Some(p) => p,
        None => {
            // Locate via `where`
            if let Ok(output) = Command::new("where").arg("rc.exe").output() {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    if let Some(first_line) = stdout.lines().next() {
                        let p = PathBuf::from(first_line.trim());
                        if p.exists() {
                            p
                        } else {
                            println!("cargo:warning=rc.exe not found, icon not embedded");
                            return;
                        }
                    } else {
                        println!("cargo:warning=rc.exe not found, icon not embedded");
                        return;
                    }
                } else {
                    println!("cargo:warning=rc.exe not found, icon not embedded");
                    return;
                }
            } else {
                println!("cargo:warning=rc.exe not found, icon not embedded");
                return;
            }
        }
    };

    // Run in manifest_dir so relative "app.ico" resolves
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg(format!("/fo{}", res_file.display()))
        .arg(&rc_file)
        .current_dir(&manifest_dir)
        .status();

    match status {
        Ok(s) if s.success() => {
            // Link the .res
            println!("cargo:rustc-link-arg={}", res_file.display());
            println!("cargo:warning=Windows icon embedded successfully via rc.exe");
        }
        _ => {
            println!("cargo:warning=Failed to compile app.rc with rc.exe, icon not embedded");
        }
    }
}

#[cfg(not(windows))]
fn embed_windows_icon() {}

/// Copy native dlls (Everything SDK, etc.) from `resource/` next to the exe.
fn copy_resource_dlls() {
    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let resource_dir = manifest_dir.join("resource");
    // OUT_DIR up 3 levels = target/<profile> (exe dir)
    let target_dir = match std::env::var("OUT_DIR")
        .ok()
        .map(PathBuf::from)
        .and_then(|d| {
            d.parent()
                .and_then(|d| d.parent())
                .and_then(|d| d.parent())
                .map(|d| d.to_path_buf())
        }) {
        Some(d) => d,
        None => return,
    };

    // Re-copy when resource/ changes
    println!("cargo:rerun-if-changed=resource");

    let entries = match fs::read_dir(&resource_dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("dll") {
            continue;
        }
        let dest = target_dir.join(entry.file_name());
        let need_copy = match (fs::metadata(&path), fs::metadata(&dest)) {
            (Ok(src), Ok(dst)) => {
                src.len() != dst.len() || src.modified().ok() > dst.modified().ok()
            }
            _ => true,
        };
        if need_copy && fs::copy(&path, &dest).is_ok() {
            println!(
                "cargo:warning=resource dll copied: {}",
                entry.file_name().to_string_lossy()
            );
        }
    }
}

/// Copy lang JSON packs from `lang/` to the exe's `lang/` dir
/// so `Lang::lang_dir()` (`<exe_dir>/lang`) works in dev and release.
fn copy_lang_packs() {
    let manifest_dir = match std::env::var("CARGO_MANIFEST_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let lang_src = manifest_dir.join("lang");
    if !lang_src.is_dir() {
        return;
    }
    // OUT_DIR up 3 levels = target/<profile> (exe dir)
    let target_dir = match std::env::var("OUT_DIR")
        .ok()
        .map(PathBuf::from)
        .and_then(|d| {
            d.parent()
                .and_then(|d| d.parent())
                .and_then(|d| d.parent())
                .map(|d| d.to_path_buf())
        }) {
        Some(d) => d,
        None => return,
    };
    let lang_dst = target_dir.join("lang");
    let _ = fs::create_dir_all(&lang_dst);

    // Re-copy when lang/ changes
    println!("cargo:rerun-if-changed=lang");

    if let Ok(entries) = fs::read_dir(&lang_src) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let dest = lang_dst.join(entry.file_name());
            let need_copy = match (fs::metadata(&path), fs::metadata(&dest)) {
                (Ok(src), Ok(dst)) => {
                    src.len() != dst.len() || src.modified().ok() > dst.modified().ok()
                }
                _ => true,
            };
            if need_copy {
                if fs::copy(&path, &dest).is_ok() {
                    println!(
                        "cargo:warning=lang pack copied: {}",
                        entry.file_name().to_string_lossy()
                    );
                } else {
                    println!(
                        "cargo:warning=failed to copy lang pack: {}",
                        entry.file_name().to_string_lossy()
                    );
                }
            }
        }
    }
}
