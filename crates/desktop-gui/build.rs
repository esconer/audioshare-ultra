use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => return,
    };
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("icons")
        .join("app-icon-studio-bridge.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let ico_abs = match fs::canonicalize(&ico_path) {
        Ok(p) => p,
        Err(err) => {
            println!(
                "cargo:warning=Windows icon not found at {} ({err}); skipping PE icon embed",
                ico_path.display()
            );
            return;
        }
    };

    let out_dir = match env::var("OUT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => return,
    };

    // Normalize path for .rc scripts: strip Windows \\?\ verbatim prefix and use forward slashes.
    let ico_rc_path = normalize_rc_path(&ico_abs.to_string_lossy());
    let rc_path = out_dir.join("audioshare-icon.rc");
    let rc_content = format!("1 ICON \"{ico_rc_path}\"\n");
    if let Err(err) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=Failed to write Windows .rc file ({err}); skipping PE icon embed");
        return;
    }

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "msvc" {
        let res_path = out_dir.join("audioshare-icon.res");
        if compile_with_rc(&rc_path, &res_path, &target_arch) {
            println!("cargo:rustc-link-arg-bin=audioshare-gui={}", res_path.display());
            return;
        }
    } else {
        let obj_path = out_dir.join("audioshare-icon.o");
        if compile_with_windres(&rc_path, &obj_path, &target_arch) {
            println!("cargo:rustc-link-arg-bin=audioshare-gui={}", obj_path.display());
            return;
        }
    }

    println!(
        "cargo:warning=No Windows resource compiler (rc.exe / windres) found on PATH; \
         audioshare-gui.exe will use the default Explorer icon (runtime window icon still works)."
    );
}

fn compile_with_rc(rc_path: &Path, res_path: &Path, target_arch: &str) -> bool {
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from("rc.exe"),
        PathBuf::from("rc"),
        PathBuf::from("llvm-rc"),
    ];
    let mut kit_roots = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Ok(val) = env::var(var) {
            if !val.trim().is_empty() {
                kit_roots.push(PathBuf::from(val));
            }
        }
    }
    if kit_roots.is_empty() {
        kit_roots.push(PathBuf::from(r"C:\Program Files (x86)"));
        kit_roots.push(PathBuf::from(r"C:\Program Files"));
    }
    candidates.extend(find_windows_kit_rc_candidates(&kit_roots, target_arch));

    for tool in candidates {
        let status = Command::new(&tool)
            .arg("/fo")
            .arg(res_path)
            .arg(rc_path)
            .status();
        if let Ok(s) = status {
            if s.success() && res_path.exists() {
                return true;
            }
        }
    }
    false
}

fn windows_kit_arch_dirs(target_arch: &str) -> Vec<&'static str> {
    let primary = match target_arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    };
    let mut dirs = vec![primary];
    for fallback in ["x64", "x86", "arm64"] {
        if !dirs.contains(&fallback) {
            dirs.push(fallback);
        }
    }
    dirs
}

fn find_windows_kit_rc_candidates(roots: &[PathBuf], target_arch: &str) -> Vec<PathBuf> {
    let arch_dirs = windows_kit_arch_dirs(target_arch);
    let mut found = Vec::new();
    for root in roots {
        let bin_dir = root.join("Windows Kits").join("10").join("bin");
        let Ok(entries) = fs::read_dir(&bin_dir) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("10."))
                    .unwrap_or(false)
            })
            .collect();
        // Sort newest SDK version first (e.g. 10.0.22621.0 before 10.0.19041.0).
        versions.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        for ver_dir in versions {
            for arch in &arch_dirs {
                let candidate = ver_dir.join(arch).join("rc.exe");
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
        // Also check unversioned `<bin>/<arch>/rc.exe` layout.
        for arch in &arch_dirs {
            let candidate = bin_dir.join(arch).join("rc.exe");
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

fn compile_with_windres(rc_path: &Path, obj_path: &Path, target_arch: &str) -> bool {
    let prefixed = match target_arch {
        "x86_64" => "x86_64-w64-mingw32-windres",
        "aarch64" => "aarch64-w64-mingw32-windres",
        "x86" => "i686-w64-mingw32-windres",
        _ => "windres",
    };
    let mut candidates = vec![prefixed];
    if prefixed != "windres" {
        candidates.push("windres");
    }
    for tool in candidates {
        let status = Command::new(tool)
            .arg("-i")
            .arg(rc_path)
            .arg("-o")
            .arg(obj_path)
            .arg("-O")
            .arg("coff")
            .status();
        if let Ok(s) = status {
            if s.success() && obj_path.exists() {
                return true;
            }
        }
    }
    false
}

fn normalize_rc_path(raw: &str) -> String {
    if let Some(unc_rest) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        format!("//{}", unc_rest.replace('\\', "/"))
    } else {
        raw.trim_start_matches(r"\\?\").replace('\\', "/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_rc_path_handles_drive_and_unc_verbatim_prefixes() {
        assert_eq!(
            normalize_rc_path(r"\\?\C:\Users\dev\icon.ico"),
            "C:/Users/dev/icon.ico"
        );
        assert_eq!(
            normalize_rc_path(r"\\?\UNC\server\share\repo\icon.ico"),
            "//server/share/repo/icon.ico"
        );
        assert_eq!(
            normalize_rc_path(r"\\?\unc\filesrv\audio\app.ico"),
            "//filesrv/audio/app.ico"
        );
    }

    #[test]
    fn test_find_windows_kit_rc_candidates_prefers_newest_sdk_version() {
        let base = env::temp_dir().join(format!(
            "audioshare_build_rs_kit_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let old_rc = base
            .join("Windows Kits")
            .join("10")
            .join("bin")
            .join("10.0.19041.0")
            .join("x64")
            .join("rc.exe");
        let new_rc = base
            .join("Windows Kits")
            .join("10")
            .join("bin")
            .join("10.0.22621.0")
            .join("x64")
            .join("rc.exe");
        fs::create_dir_all(old_rc.parent().unwrap()).unwrap();
        fs::create_dir_all(new_rc.parent().unwrap()).unwrap();
        fs::write(&old_rc, b"").unwrap();
        fs::write(&new_rc, b"").unwrap();

        let candidates = find_windows_kit_rc_candidates(&[base.clone()], "x86_64");
        let _ = fs::remove_dir_all(&base);

        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0], new_rc);
        assert_eq!(candidates[1], old_rc);
    }
}
