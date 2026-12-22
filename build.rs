use std::path::{Path, PathBuf};
use std::process::Command;

fn parse_kit_version(name: &str) -> Vec<u32> {
    name.split('.')
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

fn find_rc_exe() -> Option<PathBuf> {
    // 1. Check PATH first.
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 2. Fallback to newest Windows 10/11 SDK x64 rc.exe.
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let entries = std::fs::read_dir(kits_bin).ok()?;
    let mut candidates: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let dir_path = entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let rc_path = dir_path.join("x64").join("rc.exe");
        if rc_path.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ver = parse_kit_version(&name);
            if !ver.is_empty() {
                candidates.push((ver, rc_path));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let manifest_path = manifest_dir.join("app.manifest");
    let rc_path = manifest_dir.join("wgd.rc");
    let icon_path = manifest_dir.join("assets").join("wgd.ico");

    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", icon_path.display());

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        // Also for the tests, so that they use the same controls and window features as wgd.exe.
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
        // Loads imported DLLs from System32 only. wgd may run elevated from a user-writable folder,
        // where the default search order would load a planted winhttp.dll or d2d1.dll.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");

        if rc_path.is_file() && icon_path.is_file() {
            if let Some(rc_exe) = find_rc_exe() {
                let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
                let res_path = out_dir.join("wgd.res");
                let status = Command::new(&rc_exe)
                    .current_dir(&manifest_dir)
                    .args([
                        "/nologo",
                        "/fo",
                        &res_path.to_string_lossy(),
                        &rc_path.to_string_lossy(),
                    ])
                    .status();
                match status {
                    Ok(s) if s.success() => {
                        println!("cargo:rustc-link-arg-bins={}", res_path.display());
                    }
                    Ok(s) => {
                        println!(
                            "cargo:warning=rc.exe failed with status {s}; skipping icon resource"
                        );
                    }
                    Err(e) => {
                        println!(
                            "cargo:warning=Failed to invoke rc.exe ({}): {e}; skipping icon resource",
                            rc_exe.display()
                        );
                    }
                }
            } else {
                println!("cargo:warning=rc.exe not found; skipping icon resource");
            }
        }
    }
}
