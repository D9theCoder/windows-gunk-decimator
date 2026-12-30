#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use windows_gunk_decimator::core::blocklist::HardBlocklist;
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::diagnostics::audit_rules_toml;
use windows_gunk_decimator::core::engine::{counted_twice, format_bytes, scan_scoped};
use windows_gunk_decimator::core::fs_win32::canonicalize_drive_root;
use windows_gunk_decimator::core::locations::Scope;
use windows_gunk_decimator::core::resolvers::{
    scan_large_folder_radar_ex, DEFAULT_RADAR_THRESHOLD_BYTES,
};
use windows_gunk_decimator::core::rules::{
    add_project_folders, load_rules_layered_all, EMBEDDED_RULES_TOML,
};
use windows_gunk_decimator::core::system::UserState;
use windows_gunk_decimator::core::update::UPDATED_BY_OPTION;
use windows_gunk_decimator::ui;
use windows_gunk_decimator::ui::MAP_OPTION;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};

fn attach_parent_console_if_needed() {
    unsafe {
        let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
        if h_out.is_null() || h_out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

fn print_help() {
    println!(
        "windows-gunk-decimator (wgd) v{}\n\
         Native Win32 Disk Cleaner (GUI + read-only CLI)\n\n\
         USAGE:\n\
         \twgd [OPTIONS]\n\n\
         OPTIONS:\n\
         \t(no args)                Launch native Win32 GUI\n\
         \t--scan-only, --dry-run   Run read-only CLI scan of all rules and exit\n\
         \t--radar <PATH>           Run read-only Large Folder Radar (>500 MB) on PATH\n\
         \t--audit-rules [PATH]     Check a rule pack (default: embedded rules) against the\n\
         \t                         Hard Blocklist; exits with 1 if blocked or invalid\n\
         \t--user-profile <DIR>     Override target user profile directory\n\
         \t--json                   Emit JSON output (CLI mode)\n\
         \t--version                Print version and exit\n\
         \t--help                   Print this help and exit\n",
        env!("CARGO_PKG_VERSION")
    );
}

/// Returns the process exit code: 0 if the pack is safe, 1 if it is blocked or cannot be loaded.
fn run_rule_audit(path: Option<&Path>, ctx: &UserContext, json_mode: bool) -> i32 {
    let (source, loaded) = match path {
        Some(p) => (
            p.display().to_string(),
            std::fs::read_to_string(p).map_err(|e| format!("Failed to read {}: {e}", p.display())),
        ),
        None => (
            "embedded default_rules.toml".to_string(),
            Ok(EMBEDDED_RULES_TOML.to_string()),
        ),
    };
    let report = match loaded.and_then(|toml| audit_rules_toml(&toml, ctx)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Rule audit failed: {e}");
            return 1;
        }
    };

    let passed = report.blocked_targets.is_empty();
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!("Rule Audit (read-only): {source}");
        println!(
            "Rules: {} | Accepted targets: {} | Read-only targets: {} | Blocked targets: {} | Warnings: {}",
            report.total_rules,
            report.accepted_targets,
            report.read_only_targets,
            report.blocked_targets.len(),
            report.warnings.len()
        );
        for f in &report.blocked_targets {
            println!("  BLOCKED  [{}] {} -> {}", f.rule_id, f.target, f.expanded);
            println!("           {}", f.reason);
        }
        for w in &report.warnings {
            println!("  WARNING  {w}");
        }
        println!("Result: {}", if passed { "PASS" } else { "FAIL" });
    }
    i32::from(!passed)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cli_mode = false;
    let mut show_help = false;
    let mut show_version = false;
    let mut json_mode = false;
    let mut radar_root: Option<PathBuf> = None;
    let mut audit_mode = false;
    let mut audit_path: Option<PathBuf> = None;
    let mut user_profile_override: Option<PathBuf> = None;
    let mut updated_by: Option<u32> = None;
    let mut map_root: Option<PathBuf> = None;
    let mut parse_error: Option<String> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                cli_mode = true;
                show_help = true;
            }
            "--version" | "-V" => {
                cli_mode = true;
                show_version = true;
            }
            "--scan-only" | "--dry-run" => {
                cli_mode = true;
            }
            "--json" => {
                cli_mode = true;
                json_mode = true;
            }
            "--radar" => {
                cli_mode = true;
                i += 1;
                if i >= args.len() {
                    parse_error = Some("Error: --radar requires a directory path".to_string());
                    break;
                }
                radar_root = Some(PathBuf::from(&args[i]));
            }
            "--audit-rules" => {
                cli_mode = true;
                audit_mode = true;
                if let Some(next) = args.get(i + 1).filter(|a| !a.starts_with('-')) {
                    audit_path = Some(PathBuf::from(next));
                    i += 1;
                }
            }
            "--user-profile" => {
                i += 1;
                if i >= args.len() {
                    cli_mode = true;
                    parse_error =
                        Some("Error: --user-profile requires a directory path".to_string());
                    break;
                }
                user_profile_override = Some(PathBuf::from(&args[i]));
            }
            // Internal: "Measure as Admin" starts the elevated window with the folder.
            MAP_OPTION => {
                i += 1;
                map_root = args.get(i).map(PathBuf::from);
            }
            // Internal: the old version starts the new one with its process id.
            UPDATED_BY_OPTION => {
                i += 1;
                updated_by = args.get(i).and_then(|pid| pid.parse().ok());
            }
            other => {
                cli_mode = true;
                parse_error = Some(format!("Unknown option: {other}"));
                break;
            }
        }
        i += 1;
    }

    let ctx = UserContext::with_user_profile(user_profile_override.as_deref());
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));

    if !cli_mode {
        let code = ui::run_gui(ctx, exe_dir, updated_by, map_root);
        std::process::exit(code);
    }

    attach_parent_console_if_needed();

    if let Some(err) = parse_error {
        eprintln!("{err}");
        print_help();
        std::process::exit(2);
    }
    if show_help {
        print_help();
        return;
    }
    if show_version {
        println!("wgd {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if audit_mode {
        std::process::exit(run_rule_audit(audit_path.as_deref(), &ctx, json_mode));
    }

    let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
    let mut rules = match load_rules_layered_all(exe_dir.as_deref(), &state_dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to load rules: {e}");
            std::process::exit(1);
        }
    };
    let settings = UserState::load_settings(&state_dir);
    add_project_folders(&mut rules, &settings.project_folders);
    let ignore_dirs = UserState::ignore_dirs(exe_dir.as_deref(), &state_dir, &ctx);
    let ignore_list = match UserState::load_ignore_lists(&ignore_dirs) {
        Ok(list) => list,
        Err(e) => {
            eprintln!("Failed to load the ignore list: {e}");
            std::process::exit(1);
        }
    };

    let scope = Scope::detect(&ctx, &settings.scan_locations);
    let cancel = AtomicBool::new(false);
    let report = scan_scoped(&ctx, &rules, &ignore_list, &scope, &cancel, |_, _, _| {});
    for warning in &report.warnings {
        eprintln!("WARNING: {warning}");
    }

    if let Some(root) = radar_root {
        let root = canonicalize_drive_root(&root);
        let blocklist = HardBlocklist::from_context(&ctx);
        let radar = scan_large_folder_radar_ex(
            std::slice::from_ref(&root),
            DEFAULT_RADAR_THRESHOLD_BYTES,
            Duration::from_secs(30),
            &report.covered_paths,
            &blocklist,
            ctx.is_elevated,
            None,
        );
        if json_mode {
            println!("{}", serde_json::to_string_pretty(&radar).unwrap());
        } else {
            let engine = if radar.used_mft {
                "[MFT Fast-Path]"
            } else {
                "[Win32 Parallel]"
            };
            println!(
                "Large Folder Radar (read-only) {engine} for {} — {} ms (timed_out={})",
                root.display(),
                radar.elapsed_ms,
                radar.timed_out
            );
            println!("Threshold: {}", format_bytes(radar.threshold_bytes));
            if radar.entries.is_empty() {
                println!("No unknown folders exceeding threshold.");
            } else {
                for e in &radar.entries {
                    println!(
                        "  {:>10}  {:>8} files  {:<11}  {}",
                        format_bytes(e.bytes),
                        e.files,
                        if e.protected {
                            "[protected]"
                        } else {
                            "[read-only]"
                        },
                        e.path.display()
                    );
                }
            }
        }
        return;
    }

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        return;
    }

    let elev = if report.is_elevated {
        "Elevated"
    } else {
        "Standard"
    };
    println!(
        "windows-gunk-decimator (wgd) v{} [{elev} | Profile: {}] — Read-Only Scan",
        env!("CARGO_PKG_VERSION"),
        report.profile_name
    );
    println!(
        "Completed in {} ms ({} rules loaded)\n",
        report.elapsed_ms,
        report.items.len()
    );

    let mut tier1_bytes = 0u64;
    let mut tier2_bytes = 0u64;
    for item in &report.items {
        if item.bytes == 0 && item.paths.is_empty() {
            continue;
        }
        if !item.read_only {
            if item.tier == 1 {
                tier1_bytes = tier1_bytes.saturating_add(item.bytes);
            } else {
                tier2_bytes = tier2_bytes.saturating_add(item.bytes);
            }
        }
        let mark = if item.checked_default { "x" } else { " " };
        println!(
            "[{mark}] T{} | {:<10} | {:>10} | {:>7} files | {:<13} | {}",
            item.tier,
            item.category,
            format_bytes(item.bytes),
            item.files,
            item.status,
            item.name
        );
        if let Some(note) = item.too_new_note() {
            println!("         {note}");
        }
    }

    for (_, bytes, item) in counted_twice(report.items.iter()) {
        let total = if item.tier == 1 {
            &mut tier1_bytes
        } else {
            &mut tier2_bytes
        };
        *total = total.saturating_sub(bytes);
    }

    if !report.wsl_reports.is_empty() {
        println!("\nWSL Virtual Disks (read-only, never deletable):");
        for d in &report.wsl_reports {
            println!("  {:>10}  {}", format_bytes(d.bytes), d.path.display());
        }
    }

    println!(
        "\nSummary: Tier 1 reclaimable = {} | Tier 2 optional = {} (no files modified)",
        format_bytes(tier1_bytes),
        format_bytes(tier2_bytes)
    );
}
