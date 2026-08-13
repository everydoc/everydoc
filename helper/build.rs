use std::fs;
use std::path::PathBuf;

fn main() {
    copy_extractous_native_libs();
}

/// Extractous' build.rs only resolves compile-time linking via
/// `cargo:rustc-link-search`, but Windows needs the dll beside the exe at runtime.
/// This copies tika-native's dll into target/<profile>/ after each build.
fn copy_extractous_native_libs() {
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    // OUT_DIR = target/<profile>/build/<pkg-hash>/out
    // build_dir = target/<profile>/build/<pkg-hash>
    // build_root = target/<profile>/build  (extractous-* sibling dir lives here)
    // target_dir = target/<profile>/       (exe dir; dlls copied here)
    let build_dir = match out_dir.parent().and_then(|p| p.parent()) {
        Some(d) => d.to_path_buf(),
        None => return,
    };
    let build_root = match build_dir.parent() {
        Some(d) => d.to_path_buf(),
        None => return,
    };
    let target_dir = match build_root.parent() {
        Some(d) => d.to_path_buf(),
        None => return,
    };

    // Find extractous-* dirs under build_root (target/<profile>/build)
    let entries = match fs::read_dir(&build_root) {
        Ok(e) => e,
        Err(_) => return,
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };
        if !name.starts_with("extractous-") {
            continue;
        }
        let libs_dir = path.join("out").join("libs");
        if !libs_dir.join("libtika_native.dll").exists() {
            continue;
        }
        if let Ok(lib_entries) = fs::read_dir(&libs_dir) {
            for lib_entry in lib_entries.flatten() {
                let lib_path = lib_entry.path();
                if lib_path.extension().and_then(|e| e.to_str()) == Some("dll") {
                    let dest = target_dir.join(lib_entry.file_name());
                    let need_copy = match (fs::metadata(&lib_path), fs::metadata(&dest)) {
                        (Ok(src), Ok(dst)) => {
                            src.len() != dst.len()
                                || src.modified().ok() > dst.modified().ok()
                        }
                        _ => true,
                    };
                    if need_copy {
                        let _ = fs::copy(&lib_path, &dest);
                    }
                }
            }
        }
        println!(
            "cargo:warning=[extractous] native DLLs synced to {}",
            target_dir.display()
        );
        break;
    }
}
