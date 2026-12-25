use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, FILE_ATTRIBUTE_DIRECTORY,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::RestartManager::{RM_PROCESS_INFO, RM_UNIQUE_PROCESS};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::core::blocklist::{has_parent_traversal, normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::engine::{format_bytes, CleanupReport};
use crate::core::fs_win32::{
    file_size_exact, get_attributes, is_reparse_point, measure_path, read_dir_win32,
    strip_extended_prefix, to_extended_wide, DirEntryInfo,
};
use crate::core::projects::project_root_problem;
use crate::core::rules::{expand_env, expand_exclude, parse_rules_toml, ResolverKind};
use crate::core::system::is_allowed_service_hook;

const REPARSE_NOT_TRAVERSED: &str = "Junction/symlink (not traversed)";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeNode {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
    pub is_dir: bool,
    pub blocked_reason: Option<String>,
    pub children: Vec<TreeNode>,
    pub truncated_children: usize,
}

/// Read-only size tree of `root`, largest children first. Returns `None` if `root` does not exist.
///
/// Totals include truncated children, but exclude hard-blocked paths and reparse points, which
/// appear as zero-byte leaves with a `blocked_reason`. Totals are partial once `deadline` passes.
pub fn inspect_directory_tree(
    root: &Path,
    max_depth: usize,
    max_children_per_node: usize,
    blocklist: &HardBlocklist,
    deadline: Option<Instant>,
) -> Option<TreeNode> {
    let attrs = get_attributes(root)?;
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
    let entry = DirEntryInfo {
        name: root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned()),
        path: root.to_path_buf(),
        is_dir,
        is_reparse: is_reparse_point(attrs),
        id: 0,
        size: if is_dir {
            0
        } else {
            file_size_exact(root).unwrap_or(0)
        },
        len: 0,
        mtime: 0,
        ctime: 0,
        attrs,
    };
    Some(build_tree_node(
        entry,
        max_depth,
        max_children_per_node,
        blocklist,
        deadline,
    ))
}

fn build_tree_node(
    entry: DirEntryInfo,
    depth_left: usize,
    max_children: usize,
    blocklist: &HardBlocklist,
    deadline: Option<Instant>,
) -> TreeNode {
    let mut node = TreeNode {
        name: entry.name,
        path: entry.path,
        bytes: 0,
        files: 0,
        is_dir: entry.is_dir,
        blocked_reason: None,
        children: Vec::new(),
        truncated_children: 0,
    };

    if let Some(reason) = blocklist.is_blocked(&node.path) {
        node.blocked_reason = Some(reason.to_string());
        return node;
    }
    if entry.is_reparse {
        node.blocked_reason = Some(REPARSE_NOT_TRAVERSED.to_string());
        return node;
    }
    if !entry.is_dir {
        node.bytes = entry.size;
        node.files = 1;
        return node;
    }
    if depth_left == 0 {
        let stats = measure_path(&node.path, &[], blocklist, deadline);
        node.bytes = stats.bytes;
        node.files = stats.files;
        return node;
    }
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return node;
    }

    let mut children: Vec<TreeNode> = read_dir_win32(&node.path)
        .unwrap_or_default()
        .into_par_iter()
        .map(|child| build_tree_node(child, depth_left - 1, max_children, blocklist, deadline))
        .collect();

    for child in &children {
        node.bytes = node.bytes.saturating_add(child.bytes);
        node.files = node.files.saturating_add(child.files);
    }
    children.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    node.truncated_children = children.len().saturating_sub(max_children);
    children.truncate(max_children);
    node.children = children;
    node
}

type RmStartSessionFn = unsafe extern "system" fn(*mut u32, u32, *mut u16) -> u32;
type RmRegisterResourcesFn = unsafe extern "system" fn(
    u32,
    u32,
    *const *const u16,
    u32,
    *const RM_UNIQUE_PROCESS,
    u32,
    *const *const u16,
) -> u32;
type RmGetListFn =
    unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RM_PROCESS_INFO, *mut u32) -> u32;
type RmEndSessionFn = unsafe extern "system" fn(u32) -> u32;
type RawProc = unsafe extern "system" fn() -> isize;

const CCH_RM_SESSION_KEY: usize = 32;
const RM_LIST_ATTEMPTS: usize = 4;

struct RestartManagerApi {
    start_session: RmStartSessionFn,
    register_resources: RmRegisterResourcesFn,
    get_list: RmGetListFn,
    end_session: RmEndSessionFn,
}

fn restart_manager_api() -> Option<&'static RestartManagerApi> {
    static API: OnceLock<Option<RestartManagerApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll: Vec<u16> = "rstrtmgr.dll\0".encode_utf16().collect();
        // System32 only: wgd may run elevated from a user-writable folder, where the default
        // search order would load a planted DLL sitting next to the executable.
        let module = LoadLibraryExW(
            dll.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return None;
        }
        let procs = (
            GetProcAddress(module, c"RmStartSession".as_ptr().cast()),
            GetProcAddress(module, c"RmRegisterResources".as_ptr().cast()),
            GetProcAddress(module, c"RmGetList".as_ptr().cast()),
            GetProcAddress(module, c"RmEndSession".as_ptr().cast()),
        );
        let (Some(start), Some(register), Some(list), Some(end)) = procs else {
            FreeLibrary(module);
            return None;
        };
        Some(RestartManagerApi {
            start_session: std::mem::transmute::<RawProc, RmStartSessionFn>(start),
            register_resources: std::mem::transmute::<RawProc, RmRegisterResourcesFn>(register),
            get_list: std::mem::transmute::<RawProc, RmGetListFn>(list),
            end_session: std::mem::transmute::<RawProc, RmEndSessionFn>(end),
        })
    })
    .as_ref()
}

struct RmSession<'a> {
    api: &'a RestartManagerApi,
    handle: u32,
}

impl Drop for RmSession<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.api.end_session)(self.handle);
        }
    }
}

/// Lists processes holding `path` open, e.g. `"chrome.exe (PID 1234)"`, via Windows Restart Manager.
/// Only queries; never shuts down or restarts a process. Returns an empty list on any failure.
pub fn find_locking_processes(path: &Path) -> Vec<String> {
    let Some(api) = restart_manager_api() else {
        return Vec::new();
    };

    let mut handle = 0u32;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY + 1];
    if unsafe { (api.start_session)(&mut handle, 0, session_key.as_mut_ptr()) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let session = RmSession { api, handle };

    // Restart Manager expects plain DOS paths, so drop the `\\?\` prefix after absolutizing.
    let extended = to_extended_wide(path);
    let absolute = String::from_utf16_lossy(&extended[..extended.len() - 1]);
    let plain: Vec<u16> = strip_extended_prefix(Path::new(&absolute))
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let resources = [plain.as_ptr()];
    let registered = unsafe {
        (api.register_resources)(
            session.handle,
            1,
            resources.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    };
    if registered != ERROR_SUCCESS {
        return Vec::new();
    }

    let mut infos: Vec<RM_PROCESS_INFO> = vec![unsafe { std::mem::zeroed() }; 8];
    // The list can grow between calls, so retry a bounded number of times.
    for _ in 0..RM_LIST_ATTEMPTS {
        let mut needed = 0u32;
        let mut count = infos.len() as u32;
        let mut reboot_reasons = 0u32;
        let status = unsafe {
            (api.get_list)(
                session.handle,
                &mut needed,
                &mut count,
                infos.as_mut_ptr(),
                &mut reboot_reasons,
            )
        };
        match status {
            ERROR_SUCCESS => {
                infos.truncate(count as usize);
                return infos.iter().map(process_label).collect();
            }
            ERROR_MORE_DATA => {
                infos.resize(needed as usize + 4, unsafe { std::mem::zeroed() });
            }
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

fn process_label(info: &RM_PROCESS_INFO) -> String {
    let pid = info.Process.dwProcessId;
    let name = process_image_name(pid).unwrap_or_else(|| {
        let app = info.strAppName;
        let len = app.iter().position(|&c| c == 0).unwrap_or(app.len());
        String::from_utf16_lossy(&app[..len])
    });
    if name.is_empty() {
        format!("PID {pid}")
    } else {
        format!("{name} (PID {pid})")
    }
}

fn process_image_name(pid: u32) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    if ok == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveSpaceInfo {
    pub root: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveSpaceDelta {
    pub root: String,
    pub free_before: u64,
    pub free_after: u64,
    pub delta_bytes: i64,
}

const DRIVE_FIXED: u32 = 3;

pub fn is_fixed_drive(root: &Path) -> bool {
    let wide: Vec<u16> = root
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED }
}

/// Reads capacity and free space of every fixed drive. Drives that cannot be queried
/// (for example BitLocker-locked volumes) are omitted.
pub fn query_fixed_drives() -> Vec<DriveSpaceInfo> {
    // 26 drives * "X:\\\0" (4 units) + final NUL.
    let mut buf = [0u16; 26 * 4 + 1];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if len == 0 || len > buf.len() {
        return Vec::new();
    }

    buf[..len]
        .split(|&c| c == 0)
        .filter(|root| !root.is_empty())
        .filter_map(|root| {
            let wide: Vec<u16> = root.iter().copied().chain(std::iter::once(0)).collect();
            if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
                return None;
            }
            let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
            let ok = unsafe {
                GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free)
            };
            (ok != 0).then(|| DriveSpaceInfo {
                root: String::from_utf16_lossy(root),
                total_bytes: total,
                free_bytes: free,
                used_bytes: total.saturating_sub(free),
            })
        })
        .collect()
}

/// Pairs drives by root and returns only those whose free space changed.
/// Free space is volume-wide, so activity of other processes is included in the delta.
pub fn compute_drive_deltas(
    before: &[DriveSpaceInfo],
    after: &[DriveSpaceInfo],
) -> Vec<DriveSpaceDelta> {
    before
        .iter()
        .filter_map(|b| {
            let a = after.iter().find(|a| a.root == b.root)?;
            (a.free_bytes != b.free_bytes).then(|| DriveSpaceDelta {
                root: b.root.clone(),
                free_before: b.free_bytes,
                free_after: a.free_bytes,
                delta_bytes: a.free_bytes as i64 - b.free_bytes as i64,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupHistoryEntry {
    pub path: PathBuf,
    pub timestamp: String,
    pub dry_run: bool,
    pub is_elevated: bool,
    pub total_bytes_freed: u64,
    pub total_bytes_recycled: u64,
    pub total_files_deleted: u64,
    pub total_skipped_locked: u64,
    pub total_skipped_blocked: u64,
    pub rule_count: usize,
    pub drive_deltas: Vec<DriveSpaceDelta>,
}

/// Loads `wgd-log-*.json` reports from `state_dir`, newest first.
/// Unreadable or malformed files are skipped.
pub fn load_cleanup_history(state_dir: &Path) -> Vec<CleanupHistoryEntry> {
    load_cleanup_reports(state_dir)
        .into_iter()
        .map(|report| CleanupHistoryEntry {
            path: report.log_json_path.unwrap_or_default(),
            timestamp: report.timestamp,
            dry_run: report.dry_run,
            is_elevated: report.is_elevated,
            total_bytes_freed: report.total_bytes_freed,
            total_bytes_recycled: report.total_bytes_recycled,
            total_files_deleted: report.total_files_deleted,
            total_skipped_locked: report.total_skipped_locked,
            total_skipped_blocked: report.total_skipped_blocked,
            rule_count: report.results.len(),
            drive_deltas: report.drive_deltas,
        })
        .collect()
}

/// Like [`load_cleanup_history`], with all details. `log_json_path` is the file of the report.
pub fn load_cleanup_reports(state_dir: &Path) -> Vec<CleanupReport> {
    let mut history: Vec<(PathBuf, CleanupReport)> = read_dir_win32(state_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            let name = entry.name.to_ascii_lowercase();
            !entry.is_dir && name.starts_with("wgd-log-") && name.ends_with(".json")
        })
        .filter_map(|entry| {
            let content = std::fs::read_to_string(&entry.path).ok()?;
            let report: CleanupReport = serde_json::from_str(&content).ok()?;
            Some((entry.path, report))
        })
        .collect();
    history.sort_by(|(path_a, a), (path_b, b)| {
        b.timestamp
            .cmp(&a.timestamp)
            // In the same second, the names are `x`, `x-1`, `x-2`, and so on, up to `x-10`.
            .then_with(|| path_b.as_os_str().len().cmp(&path_a.as_os_str().len()))
            .then_with(|| path_b.cmp(path_a))
    });
    history
        .into_iter()
        .map(|(path, report)| CleanupReport {
            log_json_path: Some(path),
            ..report
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleAuditFinding {
    pub rule_id: String,
    pub target: String,
    pub expanded: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleAuditReport {
    pub total_rules: usize,
    pub accepted_targets: usize,
    /// `wsl_report` targets: only ever measured, so exempt from the Hard Blocklist check.
    #[serde(default)]
    pub read_only_targets: usize,
    pub blocked_targets: Vec<RuleAuditFinding>,
    pub warnings: Vec<String>,
}

const AUDIT_PROBE: &str = "wgd-audit-probe";

/// Statically validates a rule pack against the Hard Blocklist without touching any target.
/// Disabled rules are audited too, because an override can enable them again.
pub fn audit_rules_toml(toml_str: &str, ctx: &UserContext) -> Result<RuleAuditReport, String> {
    let rules = parse_rules_toml(toml_str)?;
    let blocklist = HardBlocklist::from_context(ctx);
    let mut report = RuleAuditReport {
        total_rules: rules.len(),
        accepted_targets: 0,
        read_only_targets: 0,
        blocked_targets: Vec::new(),
        warnings: Vec::new(),
    };
    if rules.is_empty() {
        report
            .warnings
            .push("Rule pack contains no [[rules]] entries".to_string());
    }

    let mut seen_ids = HashSet::new();
    for rule in &rules {
        let id = &rule.id;
        if !seen_ids.insert(id.as_str()) {
            report.warnings.push(format!("{id}: duplicate rule id"));
        }
        if !matches!(rule.tier, 1 | 2) {
            report
                .warnings
                .push(format!("{id}: unexpected tier {} (use 1 or 2)", rule.tier));
        }
        if rule.resolver == ResolverKind::WslReport {
            report.read_only_targets += rule.targets.len();
            continue;
        }
        if rule.targets.is_empty() {
            report.warnings.push(format!("{id}: rule has no targets"));
        }

        for svc in &rule.service_hook {
            if !is_allowed_service_hook(svc) {
                report.blocked_targets.push(RuleAuditFinding {
                    rule_id: id.clone(),
                    target: format!("service_hook:{svc}"),
                    expanded: svc.clone(),
                    reason: "Service is not in the allowed service_hook allowlist (wuauserv, bits, dosvc)".to_string(),
                });
            }
        }

        for exclude in &rule.exclude {
            if let Err(reason) = expand_exclude(exclude, ctx) {
                report.blocked_targets.push(RuleAuditFinding {
                    rule_id: id.clone(),
                    target: format!("exclude:{exclude}"),
                    expanded: exclude.clone(),
                    reason: format!("The rule would run without this protection: {reason}"),
                });
            }
        }

        for target in &rule.targets {
            let blocked = |expanded: String, reason: String| RuleAuditFinding {
                rule_id: id.clone(),
                target: target.clone(),
                expanded,
                reason,
            };
            match check_target(target, rule.resolver, ctx, &blocklist) {
                TargetCheck::Accepted(_) => report.accepted_targets += 1,
                TargetCheck::UnknownVariable => report.warnings.push(format!(
                    "{id}: unknown environment variable in '{target}' (target is ignored)"
                )),
                TargetCheck::Blocked { expanded, reason } => {
                    report.blocked_targets.push(blocked(expanded, reason));
                }
            }
        }
    }
    Ok(report)
}

/// The answer for one target of a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetCheck {
    /// The path without variables. It can still have wildcards.
    Accepted(String),
    /// A scan ignores the target.
    UnknownVariable,
    Blocked {
        expanded: String,
        reason: String,
    },
}

pub fn check_target(
    target: &str,
    resolver: ResolverKind,
    ctx: &UserContext,
    blocklist: &HardBlocklist,
) -> TargetCheck {
    let Some(expanded) = expand_env(target, ctx) else {
        return TargetCheck::UnknownVariable;
    };
    let expanded = expanded.replace('/', "\\");
    let verdict = if has_parent_traversal(&expanded) {
        AuditVerdict::Blocked("Path traversal ('..') is hard-blocked".to_string())
    } else if !Path::new(&expanded).is_absolute() {
        AuditVerdict::Blocked(
            "Relative target path is hard-blocked (use an absolute path or %ENV% variable)"
                .to_string(),
        )
    } else {
        audit_target(&expanded, resolver, ctx, blocklist)
    };
    match verdict {
        AuditVerdict::Accepted => TargetCheck::Accepted(expanded),
        AuditVerdict::Blocked(reason) => TargetCheck::Blocked { expanded, reason },
    }
}

enum AuditVerdict {
    Accepted,
    Blocked(String),
}

fn is_under_root(norm: &str, root_norm: &str) -> bool {
    norm == root_norm
        || (norm.len() > root_norm.len()
            && norm.starts_with(root_norm)
            && norm.as_bytes()[root_norm.len()] == b'\\')
}

/// Mirrors the engine: a target is refused if it is blocked directly or is an ancestor of a
/// protected subtree (which `delete_path` also refuses for directory targets).
fn audit_target(
    expanded: &str,
    resolver: ResolverKind,
    ctx: &UserContext,
    blocklist: &HardBlocklist,
) -> AuditVerdict {
    // A concrete example of what the pattern matches, so protected names after a wildcard
    // (`User Data\*\Cookies`) are caught as well as protected parents.
    let sample = PathBuf::from(expanded.replace('*', AUDIT_PROBE).replace('?', "x"));

    if resolver == ResolverKind::SignatureDiscovery {
        // Discovery targets are search roots, strictly scoped to `%LOCALAPPDATA%` or `%APPDATA%`
        // so a rule pack cannot run signature discovery over `C:\`, `C:\Windows`, or `%USERPROFILE%`.
        let sample_norm = normalize_for_match(&sample);
        let local_norm = normalize_for_match(&ctx.local_app_data);
        let roaming_norm = normalize_for_match(&ctx.app_data);
        if !is_under_root(&sample_norm, &local_norm) && !is_under_root(&sample_norm, &roaming_norm)
        {
            return AuditVerdict::Blocked(
                "signature_discovery root must be inside %LOCALAPPDATA% or %APPDATA%".to_string(),
            );
        }
        return match blocklist.is_blocked(&sample.join(AUDIT_PROBE)) {
            Some(reason) => AuditVerdict::Blocked(reason.to_string()),
            None => AuditVerdict::Accepted,
        };
    }

    if resolver == ResolverKind::ProjectBuilds {
        return match project_root_problem(&sample, ctx) {
            Some(reason) => AuditVerdict::Blocked(reason.to_string()),
            None => AuditVerdict::Accepted,
        };
    }

    if let Some(reason) = blocklist.is_blocked(&sample) {
        return AuditVerdict::Blocked(reason.to_string());
    }
    if let Some(reason) =
        unrestricted_glob_parent(expanded).and_then(|parent| blocklist.is_blocked(parent))
    {
        return AuditVerdict::Blocked(format!(
            "Wildcard matches everything under a protected parent: {reason}"
        ));
    }
    match blocklist.is_blocked_for_recursive_delete(&sample) {
        Some(reason) => AuditVerdict::Blocked(reason.to_string()),
        None => AuditVerdict::Accepted,
    }
}

/// Returns the parent of the first wildcard if nothing after it narrows the match:
/// `%USERPROFILE%\*` equals wiping the profile, but `%LOCALAPPDATA%\foo-*` does not.
fn unrestricted_glob_parent(expanded: &str) -> Option<&Path> {
    let glob_at = expanded.find(['*', '?'])?;
    let parent_end = expanded[..glob_at].rfind('\\')?;
    expanded[parent_end..]
        .chars()
        .all(|c| matches!(c, '\\' | '*' | '?' | '.'))
        .then(|| Path::new(&expanded[..parent_end]))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslRepackGuide {
    pub vhdx_path: PathBuf,
    pub size_bytes: u64,
    pub is_docker: bool,
    pub title: String,
    pub instructions: String,
    pub commands: Vec<String>,
}

/// Builds manual instructions to shrink a WSL/Docker virtual disk.
/// Pure text generator: it never runs the commands and never opens the `.vhdx`.
pub fn generate_wsl_repack_guide(vhdx_path: &Path, size_bytes: u64) -> WslRepackGuide {
    let lower = vhdx_path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    // Older Docker Desktop versions keep their data in `Docker\wsl\data\ext4.vhdx`, which must
    // not get the distro export/unregister guide.
    let is_docker = lower.ends_with("docker_data.vhdx")
        || lower.contains(r"\docker\wsl\")
        || lower.contains(r"\dockerdesktopwsl\");
    let header = format!(
        "Virtual disk: {}\nCurrent size: {}",
        vhdx_path.display(),
        format_bytes(size_bytes)
    );

    let (title, instructions, commands) = if is_docker {
        (
            "Docker Desktop: reclaim virtual disk space",
            format!(
                "{header}\n\n\
                 Do not delete this file: it holds all Docker images, containers, and volumes.\n\n\
                 1. Start Docker Desktop and review the space usage with the first command.\n\
                 2. Run the prune command. It removes stopped containers, unused networks, build \
                 cache, and ALL images that no container uses. Volumes are kept.\n\
                 3. Open Docker Desktop > Settings > Resources > Advanced to review the disk usage \
                 limit and disk image location.\n\
                 4. Restart Docker Desktop so that it can return the free space to Windows."
            ),
            vec![
                "docker system df".to_string(),
                "docker system prune -a".to_string(),
            ],
        )
    } else {
        (
            "WSL distro: repack virtual disk (export / import)",
            format!(
                "{header}\n\n\
                 Run the commands one at a time in PowerShell. Replace <Distro> with the exact \
                 name from the first command and <InstallDir> with a new, empty folder.\n\n\
                 1. List the distros, then shut down WSL. Save your work in WSL first.\n\
                 2. Export the distro. The D: drive needs enough free space for the archive.\n\
                 3. Verify the archive: the size must be plausible and the tar test must print True.\n\n\
                 WARNING: 'wsl --unregister' permanently deletes the distro and all its files. Do NOT \
                 run it until you have verified the .tar backup.\n\n\
                 4. Unregister the distro, then import it again from the archive.\n\
                 5. Start the distro and check your files. Keep the .tar backup until you are sure \
                 that everything works.\n\n\
                 Note: after the import, the default user can change to root. To restore it, set \
                 'default=<user>' under [user] in /etc/wsl.conf."
            ),
            vec![
                "wsl --list --verbose".to_string(),
                "wsl --shutdown".to_string(),
                r"wsl --export <Distro> D:\wsl-backup.tar".to_string(),
                r"Get-Item D:\wsl-backup.tar | Select-Object FullName, Length".to_string(),
                r"tar -tf D:\wsl-backup.tar | Out-Null; $LASTEXITCODE -eq 0".to_string(),
                "wsl --unregister <Distro>".to_string(),
                r"wsl --import <Distro> <InstallDir> D:\wsl-backup.tar --version 2".to_string(),
            ],
        )
    };

    WslRepackGuide {
        vhdx_path: vhdx_path.to_path_buf(),
        size_bytes,
        is_docker,
        title: title.to_string(),
        instructions,
        commands,
    }
}
