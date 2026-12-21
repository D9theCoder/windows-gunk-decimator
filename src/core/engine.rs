use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::{compute_drive_deltas, query_fixed_drives, DriveSpaceDelta};
use crate::core::fs_win32::{
    delete_path, get_attributes, measure_path, DeleteStats, ScanStats, MAX_ERROR_SAMPLES,
};
use crate::core::resolvers::{
    discover_signatures, inspect_wsl_vhdx, resolve_keep_newest, resolve_keep_newest_entries,
    WslDiskReport,
};
use crate::core::rules::{expand_env, expand_env_and_globs, ResolverKind, Rule};
use crate::core::system::{list_running_processes, ServiceController, ServiceGuard, UserState};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanItem {
    pub rule_id: String,
    pub name: String,
    pub tier: u8,
    pub category: String,
    pub resolver: ResolverKind,
    pub paths: Vec<PathBuf>,
    pub excludes: Vec<String>,
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub requires_admin: bool,
    pub process_check: Vec<String>,
    pub service_hook: Vec<String>,
    pub running_processes: Vec<String>,
    pub read_only: bool,
    pub checked_default: bool,
    pub status: String,
    pub notes: String,
    pub skipped_blocked: u64,
    pub delete_root_dirs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub items: Vec<ScanItem>,
    pub wsl_reports: Vec<WslDiskReport>,
    pub covered_paths: HashSet<String>,
    pub elapsed_ms: u64,
    pub is_elevated: bool,
    pub profile_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleCleanResult {
    pub rule_id: String,
    pub name: String,
    pub paths: Vec<PathBuf>,
    pub bytes_freed: u64,
    pub files_deleted: u64,
    pub dirs_deleted: u64,
    pub skipped_locked: u64,
    pub skipped_blocked: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupReport {
    pub timestamp: String,
    pub is_elevated: bool,
    pub dry_run: bool,
    pub total_bytes_freed: u64,
    pub total_files_deleted: u64,
    pub total_dirs_deleted: u64,
    pub total_skipped_locked: u64,
    pub total_skipped_blocked: u64,
    pub results: Vec<RuleCleanResult>,
    pub log_json_path: Option<PathBuf>,
    pub log_txt_path: Option<PathBuf>,
    #[serde(default)]
    pub drive_deltas: Vec<DriveSpaceDelta>,
}

fn is_ignored(norm: &str, ignore_list: &HashSet<String>) -> bool {
    if ignore_list.contains(norm) {
        return true;
    }
    for ign in ignore_list {
        if norm.len() > ign.len() && norm.starts_with(ign) && norm.as_bytes()[ign.len()] == b'\\' {
            return true;
        }
    }
    false
}

pub fn scan_all(
    ctx: &UserContext,
    rules: &[Rule],
    ignore_list: &HashSet<String>,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> ScanReport {
    let start = Instant::now();
    let blocklist = HardBlocklist::from_context(ctx);
    let running = list_running_processes();

    let total = rules.len();
    let mut items = Vec::new();
    let mut wsl_reports = Vec::new();
    let mut covered_paths: HashSet<String> = ignore_list.clone();
    let mut discovery_rules: Vec<(usize, &Rule)> = Vec::new();

    for (idx, rule) in rules.iter().enumerate() {
        on_progress(idx + 1, total, &rule.name);

        if !rule.enabled {
            // Keep disabled rules' targets in `covered_paths` so Signature Discovery and
            // Large Folder Radar do not re-flag folders the user explicitly opted out of.
            if rule.resolver != ResolverKind::SignatureDiscovery {
                for pat in &rule.targets {
                    for p in expand_env_and_globs(pat, ctx) {
                        covered_paths.insert(normalize_for_match(&p));
                    }
                }
            }
            continue;
        }

        if rule.resolver == ResolverKind::SignatureDiscovery {
            discovery_rules.push((idx, rule));
            continue;
        }

        let mut excludes: Vec<String> = Vec::new();
        for ex in &rule.exclude {
            if ex.contains('*') || ex.contains('?') {
                for p in expand_env_and_globs(ex, ctx) {
                    excludes.push(normalize_for_match(&p));
                }
            } else if let Some(s) = expand_env(ex, ctx) {
                excludes.push(normalize_for_match(Path::new(&s)));
            }
        }

        let running_hits: Vec<String> = rule
            .process_check
            .iter()
            .filter(|p| running.contains(&p.to_ascii_lowercase()))
            .cloned()
            .collect();

        match rule.resolver {
            ResolverKind::GlobPath => {
                let mut resolved = Vec::new();
                let mut seen = HashSet::new();
                for pat in &rule.targets {
                    for p in expand_env_and_globs(pat, ctx) {
                        let norm = normalize_for_match(&p);
                        if is_ignored(&norm, ignore_list) || !seen.insert(norm.clone()) {
                            continue;
                        }
                        let is_dir =
                            get_attributes(&p).is_some_and(|a| (a & FILE_ATTRIBUTE_DIRECTORY) != 0);
                        let blocked = if is_dir {
                            blocklist.is_blocked_for_recursive_delete(&p)
                        } else {
                            blocklist.is_blocked(&p)
                        };
                        if blocked.is_some() {
                            continue;
                        }
                        covered_paths.insert(norm);
                        resolved.push(p);
                    }
                }

                let mut stats = ScanStats::default();
                for p in &resolved {
                    stats.merge(measure_path(p, &excludes, &blocklist, None));
                }

                let status = build_status(rule, ctx.is_elevated, &running_hits, false, stats.bytes);
                items.push(ScanItem {
                    rule_id: rule.id.clone(),
                    name: rule.name.clone(),
                    tier: rule.tier,
                    category: rule.category.clone(),
                    resolver: rule.resolver,
                    paths: resolved,
                    excludes,
                    bytes: stats.bytes,
                    files: stats.files,
                    dirs: stats.dirs,
                    requires_admin: rule.requires_admin,
                    process_check: rule.process_check.clone(),
                    service_hook: rule.service_hook.clone(),
                    running_processes: running_hits,
                    read_only: false,
                    checked_default: rule.tier == 1
                        && !rule.requires_admin
                        && (stats.bytes > 0 || stats.files > 0),
                    status,
                    notes: rule.notes.clone(),
                    skipped_blocked: stats.skipped_blocked,
                    delete_root_dirs: false,
                });
            }
            ResolverKind::KeepNewest => {
                let mut resolved = Vec::new();
                let mut seen = HashSet::new();
                for pat in &rule.targets {
                    let expanded = expand_env_and_globs(pat, ctx);
                    if pat.contains('*') || pat.contains('?') {
                        // Glob pattern like `agy.*.old` — treat matches as sibling entries.
                        for p in resolve_keep_newest_entries(&expanded, &blocklist) {
                            let norm = normalize_for_match(&p);
                            if !is_ignored(&norm, ignore_list) && seen.insert(norm.clone()) {
                                covered_paths.insert(norm);
                                resolved.push(p);
                            }
                        }
                    } else {
                        for parent in expanded {
                            for p in resolve_keep_newest(&parent, &blocklist) {
                                let norm = normalize_for_match(&p);
                                if !is_ignored(&norm, ignore_list) && seen.insert(norm.clone()) {
                                    covered_paths.insert(norm);
                                    resolved.push(p);
                                }
                            }
                        }
                    }
                }

                let mut stats = ScanStats::default();
                for p in &resolved {
                    stats.merge(measure_path(p, &excludes, &blocklist, None));
                }

                let status = build_status(rule, ctx.is_elevated, &running_hits, false, stats.bytes);
                items.push(ScanItem {
                    rule_id: rule.id.clone(),
                    name: rule.name.clone(),
                    tier: rule.tier,
                    category: rule.category.clone(),
                    resolver: rule.resolver,
                    paths: resolved,
                    excludes,
                    bytes: stats.bytes,
                    files: stats.files,
                    dirs: stats.dirs,
                    requires_admin: rule.requires_admin,
                    process_check: rule.process_check.clone(),
                    service_hook: rule.service_hook.clone(),
                    running_processes: running_hits,
                    read_only: false,
                    checked_default: rule.tier == 1
                        && !rule.requires_admin
                        && (stats.bytes > 0 || stats.files > 0),
                    status,
                    notes: rule.notes.clone(),
                    skipped_blocked: stats.skipped_blocked,
                    delete_root_dirs: true,
                });
            }
            ResolverKind::WslReport => {
                let mut candidates = Vec::new();
                for pat in &rule.targets {
                    candidates.extend(expand_env_and_globs(pat, ctx));
                }
                let found_vhdx = inspect_wsl_vhdx(&candidates);
                let total_bytes: u64 = found_vhdx.iter().map(|d| d.bytes).sum();
                let count = found_vhdx.len() as u64;
                let paths: Vec<PathBuf> = found_vhdx.iter().map(|d| d.path.clone()).collect();
                wsl_reports.extend(found_vhdx);

                items.push(ScanItem {
                    rule_id: rule.id.clone(),
                    name: rule.name.clone(),
                    tier: rule.tier,
                    category: rule.category.clone(),
                    resolver: rule.resolver,
                    paths,
                    excludes,
                    bytes: total_bytes,
                    files: count,
                    dirs: 0,
                    requires_admin: false,
                    process_check: Vec::new(),
                    service_hook: Vec::new(),
                    running_processes: Vec::new(),
                    read_only: true,
                    checked_default: false,
                    status: "Read-only".to_string(),
                    notes: rule.notes.clone(),
                    skipped_blocked: 0,
                    delete_root_dirs: false,
                });
            }
            ResolverKind::SignatureDiscovery => unreachable!(),
        }
    }

    // Run shallow signature discovery after explicit Rule Bank rules so it deduplicates cleanly.
    for (_, rule) in discovery_rules {
        let mut roots = Vec::new();
        for pat in &rule.targets {
            roots.extend(expand_env_and_globs(pat, ctx));
        }

        let discovered: Vec<PathBuf> = discover_signatures(&roots, &covered_paths, &blocklist)
            .into_iter()
            .filter(|p| !is_ignored(&normalize_for_match(p), ignore_list))
            .collect();

        let mut stats = ScanStats::default();
        for p in &discovered {
            covered_paths.insert(normalize_for_match(p));
            stats.merge(measure_path(p, &[], &blocklist, None));
        }

        let status = build_status(rule, ctx.is_elevated, &[], false, stats.bytes);
        items.push(ScanItem {
            rule_id: rule.id.clone(),
            name: rule.name.clone(),
            tier: rule.tier,
            category: rule.category.clone(),
            resolver: rule.resolver,
            paths: discovered,
            excludes: Vec::new(),
            bytes: stats.bytes,
            files: stats.files,
            dirs: stats.dirs,
            requires_admin: rule.requires_admin,
            process_check: rule.process_check.clone(),
            service_hook: rule.service_hook.clone(),
            running_processes: Vec::new(),
            read_only: false,
            checked_default: rule.tier == 1
                && !rule.requires_admin
                && (stats.bytes > 0 || stats.files > 0),
            status,
            notes: rule.notes.clone(),
            skipped_blocked: stats.skipped_blocked,
            delete_root_dirs: true,
        });
    }

    ScanReport {
        items,
        wsl_reports,
        covered_paths,
        elapsed_ms: start.elapsed().as_millis() as u64,
        is_elevated: ctx.is_elevated,
        profile_name: ctx.profile_display_name(),
    }
}

fn build_status(
    rule: &Rule,
    is_elevated: bool,
    running_hits: &[String],
    read_only: bool,
    bytes: u64,
) -> String {
    if read_only {
        return "Read-only".to_string();
    }
    if rule.requires_admin && !is_elevated {
        return "Admin req".to_string();
    }
    if !running_hits.is_empty() {
        return format!("Running ({})", running_hits.join(", "));
    }
    if bytes == 0 {
        return "Empty".to_string();
    }
    if rule.tier == 2 {
        "Unchecked".to_string()
    } else {
        "Ready".to_string()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn clean_selected<C: ServiceController>(
    ctx: &UserContext,
    items: &[ScanItem],
    selected_ids: &HashSet<String>,
    dry_run: bool,
    allow_wsl_opt_in: bool,
    service_ctrl: &C,
    log_dir: Option<&Path>,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> CleanupReport {
    let blocklist = HardBlocklist::from_context(ctx);
    let selected: Vec<&ScanItem> = items
        .iter()
        .filter(|it| selected_ids.contains(&it.rule_id))
        .collect();

    let drives_before = if dry_run {
        Vec::new()
    } else {
        query_fixed_drives()
    };

    let total = selected.len();
    let mut results = Vec::new();
    let mut total_bytes_freed = 0u64;
    let mut total_files_deleted = 0u64;
    let mut total_dirs_deleted = 0u64;
    let mut total_skipped_locked = 0u64;
    let mut total_skipped_blocked = 0u64;

    for (idx, item) in selected.iter().enumerate() {
        on_progress(idx + 1, total, &item.name);

        if item.read_only {
            continue;
        }
        if item.resolver == ResolverKind::WslReport && !allow_wsl_opt_in {
            continue;
        }

        let mut agg = DeleteStats::default();

        // Acquire service guard only when performing real deletion on a rule with service hooks.
        let mut guard = if !dry_run && !item.service_hook.is_empty() {
            Some(ServiceGuard::acquire(service_ctrl, &item.service_hook))
        } else {
            None
        };

        for p in &item.paths {
            let s = delete_path(
                p,
                item.delete_root_dirs,
                &item.excludes,
                &blocklist,
                dry_run,
            );
            agg.merge(s);
        }

        // Explicitly restore services on both success and error paths (`panic = "abort"` safe).
        if let Some(ref mut g) = guard {
            let restore_errs = g.restore();
            for e in g.errors.iter().chain(restore_errs.iter()) {
                if agg.errors.len() < MAX_ERROR_SAMPLES {
                    agg.push_error(format!("Service hook: {e}"));
                }
            }
        }
        drop(guard);

        total_bytes_freed = total_bytes_freed.saturating_add(agg.bytes_freed);
        total_files_deleted = total_files_deleted.saturating_add(agg.files_deleted);
        total_dirs_deleted = total_dirs_deleted.saturating_add(agg.dirs_deleted);
        total_skipped_locked = total_skipped_locked.saturating_add(agg.skipped_locked);
        total_skipped_blocked = total_skipped_blocked.saturating_add(agg.skipped_blocked);

        results.push(RuleCleanResult {
            rule_id: item.rule_id.clone(),
            name: item.name.clone(),
            paths: item.paths.clone(),
            bytes_freed: agg.bytes_freed,
            files_deleted: agg.files_deleted,
            dirs_deleted: agg.dirs_deleted,
            skipped_locked: agg.skipped_locked,
            skipped_blocked: agg.skipped_blocked,
            errors: agg.errors,
        });
    }

    let drive_deltas = if dry_run {
        Vec::new()
    } else {
        compute_drive_deltas(&drives_before, &query_fixed_drives())
    };

    let mut report = CleanupReport {
        timestamp: UserState::local_timestamp_iso(),
        is_elevated: ctx.is_elevated,
        dry_run,
        total_bytes_freed,
        total_files_deleted,
        total_dirs_deleted,
        total_skipped_locked,
        total_skipped_blocked,
        results,
        log_json_path: None,
        log_txt_path: None,
        drive_deltas,
    };

    if let Some(dir) = log_dir {
        if let Ok((json_path, txt_path)) = UserState::write_cleanup_log(dir, &report) {
            report.log_json_path = Some(json_path);
            report.log_txt_path = Some(txt_path);
        }
    }

    report
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
