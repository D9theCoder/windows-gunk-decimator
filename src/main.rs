#![windows_subsystem = "windows"]

use std::path::PathBuf;
use std::time::Duration;

use windows_gunk_decimator::core::blocklist::HardBlocklist;
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::engine::{format_bytes, scan_all};
use windows_gunk_decimator::core::resolvers::{
    scan_large_folder_radar_ex, DEFAULT_RADAR_THRESHOLD_BYTES,
};
use windows_gunk_decimator::core::rules::load_rules;
use windows_gunk_decimator::core::system::UserState;
use windows_gunk_decimator::ui;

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
         \t--user-profile <DIR>     Override target user profile directory\n\
         \t--json                   Emit JSON output (CLI mode)\n\
         \t--version                Print version and exit\n\
         \t--help                   Print this help and exit\n",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cli_mode = false;
    let mut show_help = false;
    let mut show_version = false;
    let mut json_mode = false;
    let mut radar_root: Option<PathBuf> = None;
    let mut user_profile_override: Option<PathBuf> = None;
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
        let code = ui::run_gui(ctx, exe_dir);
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

    let rules = match load_rules(exe_dir.as_deref()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to load rules: {e}");
            std::process::exit(1);
        }
    };

    let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
    let ignore_list = UserState::load_ignore_list(&state_dir);

    let report = scan_all(&ctx, &rules, &ignore_list, |_, _, _| {});

    if let Some(root) = radar_root {
        let blocklist = HardBlocklist::from_context(&ctx);
        let radar = scan_large_folder_radar_ex(
            &[root.clone()],
            DEFAULT_RADAR_THRESHOLD_BYTES,
            Duration::from_secs(30),
            &report.covered_paths,
            &blocklist,
            ctx.is_elevated,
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
                        "  {:>10}  {:>8} files  [read-only]  {}",
                        format_bytes(e.bytes),
                        e.files,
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
            "[{mark}] T{} | {:<10} | {:>10} | {:>7} files | {:<12} | {}",
            item.tier,
            item.category,
            format_bytes(item.bytes),
            item.files,
            item.status,
            item.name
        );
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
