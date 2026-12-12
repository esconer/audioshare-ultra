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
    let ico_rc_path = ico_abs
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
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
        if compile_with_rc(&rc_path, &res_path) {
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

fn compile_with_rc(rc_path: &Path, res_path: &Path) -> bool {
    for tool in ["rc.exe", "rc", "llvm-rc"] {
        let status = Command::new(tool)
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
