use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::fs_win32::{
    blocked_reason, canonicalize_drive_root, file_mtime_exact, file_size_exact, get_attributes,
    is_reparse_point, measure_path_with, read_dir_win32, resolve_reparse_target,
    strip_extended_prefix, DirEntryInfo, WalkLimits,
};

pub const DEFAULT_RADAR_THRESHOLD_BYTES: u64 = 500 * 1024 * 1024; // 500 MB

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey {
    major: u64,
    minor: u64,
    patch: u64,
    extra: u64,
    /// Stable releases sort above pre-release tags with same major.minor.patch.
    is_release: bool,
}

fn parse_semver_key(name: &str) -> Option<VersionKey> {
    let trimmed = name.trim();
    // Strip common wrappers/prefixes/suffixes (`v`, `agy.`, `chat-cli-`, `.old`, `.exe`).
    let mut core = trimmed
        .strip_prefix("agy.")
        .or_else(|| trimmed.strip_prefix("chat-cli-"))
        .or_else(|| trimmed.strip_prefix("app-"))
        .unwrap_or(trimmed);
    core = core
        .strip_prefix('v')
        .or_else(|| core.strip_prefix('V'))
        .unwrap_or(core);
    core = core
        .strip_suffix(".old")
        .or_else(|| core.strip_suffix(".exe"))
        .unwrap_or(core);

    let (num_part, has_prerelease) = match core.split_once('-') {
        Some((a, _)) => (a, true),
        None => (core, false),
    };

    let mut nums = Vec::new();
    for seg in num_part.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        nums.push(seg.parse::<u64>().ok()?);
    }

    if nums.is_empty() {
        return None;
    }

    Some(VersionKey {
        major: *nums.first().unwrap_or(&0),
        minor: *nums.get(1).unwrap_or(&0),
        patch: *nums.get(2).unwrap_or(&0),
        extra: *nums.get(3).unwrap_or(&0),
        is_release: !has_prerelease,
    })
}

fn is_pinned_runtime_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "current"
        || lower == "codex-primary-runtime"
        || lower == "stable"
        || lower.starts_with("stable-")
        || lower == "nightly"
        || lower.starts_with("nightly-")
        || lower == "beta"
        || lower.starts_with("beta-")
}

fn protect_reparse_target(
    parent_dir: &Path,
    canonical_parent_norm: Option<&str>,
    reparse_path: &Path,
    protected_norms: &mut HashSet<String>,
) {
    protected_norms.insert(normalize_for_match(reparse_path));
    let Some(target) = resolve_reparse_target(reparse_path) else {
        return;
    };
    protected_norms.insert(normalize_for_match(&target));

    // When `parent_dir` contains a Windows 8.3 short component (e.g. `C:\Users\RUNNER~1\...`),
    // `GetFinalPathNameByHandleW` returns the long path (`C:\Users\runneradmin\...`), so direct
    // full-path comparison against `parent_dir.join(child)` fails. Match via the canonical parent
    // and protect `parent_dir.join(target_name)` as well.
    if let (Some(canon_parent), Some(target_parent), Some(target_name)) =
        (canonical_parent_norm, target.parent(), target.file_name())
    {
        if normalize_for_match(target_parent) == canon_parent {
            protected_norms.insert(normalize_for_match(&parent_dir.join(target_name)));
        }
    }
}

/// Resolves older sibling versions inside `parent_dir`, protecting:
/// 1. Any sibling targeted by a symlink or junction inside `parent_dir` (e.g. `current` -> `1.2.0`),
/// 2. The symlink/junction entry itself,
/// 3. Pinned channel names (`stable-*`, `nightly-*`, `beta-*`, `codex-primary-runtime`),
/// 4. The highest SemVer (or newest mtime) sibling among unpinned candidates.
pub fn resolve_keep_newest(parent_dir: &Path, blocklist: &HardBlocklist) -> Vec<PathBuf> {
    let Ok(entries) = read_dir_win32(parent_dir) else {
        return Vec::new();
    };
    if entries.len() <= 1 {
        return Vec::new();
    }

    let canonical_parent_norm = resolve_reparse_target(parent_dir).map(|p| normalize_for_match(&p));
    let mut protected_norms: HashSet<String> = HashSet::new();
    let mut candidates: Vec<DirEntryInfo> = Vec::new();

    for entry in entries {
        if entry.is_reparse {
            // Protect the symlink/junction itself and its resolved target sibling.
            protect_reparse_target(
                parent_dir,
                canonical_parent_norm.as_deref(),
                &entry.path,
                &mut protected_norms,
            );
        } else if is_pinned_runtime_name(&entry.name) {
            // Pinned channels are always protected and excluded from `candidates` so they never
            // break SemVer parsing or hijack `newest_idx`.
            protected_norms.insert(normalize_for_match(&entry.path));
        } else {
            candidates.push(entry);
        }
    }

    if candidates.len() <= 1 {
        return Vec::new();
    }

    // If at least two candidates parse as SemVer, compare only the SemVer candidates so
    // non-version metadata files (e.g. `README.txt`, `metadata.json`, `.lock`) neither break
    // SemVer ordering nor get flagged as old versions.
    let semver_candidates: Vec<(DirEntryInfo, VersionKey)> = candidates
        .iter()
        .filter_map(|e| parse_semver_key(&e.name).map(|v| (e.clone(), v)))
        .collect();

    let effective_candidates: Vec<DirEntryInfo> = if semver_candidates.len() >= 2 {
        let mut newest_idx = 0usize;
        for i in 1..semver_candidates.len() {
            let is_newer = match semver_candidates[i].1.cmp(&semver_candidates[newest_idx].1) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => {
                    semver_candidates[i].0.mtime > semver_candidates[newest_idx].0.mtime
                }
                std::cmp::Ordering::Less => false,
            };
            if is_newer {
                newest_idx = i;
            }
        }
        protected_norms.insert(normalize_for_match(&semver_candidates[newest_idx].0.path));
        semver_candidates.into_iter().map(|(e, _)| e).collect()
    } else {
        // Fallback (e.g. `sha256-*` runtime dirs): if directories are present, compare only
        // directories so sibling metadata files are untouched.
        let pool: Vec<DirEntryInfo> = if candidates.iter().any(|e| e.is_dir) {
            candidates.into_iter().filter(|e| e.is_dir).collect()
        } else {
            candidates
        };
        if pool.len() <= 1 {
            return Vec::new();
        }
        let mut newest_idx = 0usize;
        for i in 1..pool.len() {
            if pool[i].mtime > pool[newest_idx].mtime {
                newest_idx = i;
            }
        }
        protected_norms.insert(normalize_for_match(&pool[newest_idx].path));
        pool
    };

    let mut removable = Vec::new();
    for entry in effective_candidates {
        let norm = normalize_for_match(&entry.path);
        if protected_norms.contains(&norm) {
            continue;
        }
        let blocked = if entry.is_dir {
            blocklist.is_blocked_for_recursive_delete(&entry.path)
        } else {
            blocklist.is_blocked(&entry.path)
        };
        if blocked.is_none() {
            removable.push(entry.path);
        }
    }

    removable
}

/// Resolves older entries from an explicit glob-expanded list (e.g. `agy.*.old`, `chat-cli-*.exe`).
/// Groups entries by parent directory so siblings in different folders are never compared against
/// each other, and protects pinned channel names and active symlink/junction targets.
pub fn resolve_keep_newest_entries(paths: &[PathBuf], blocklist: &HardBlocklist) -> Vec<PathBuf> {
    if paths.len() <= 1 {
        return Vec::new();
    }

    let mut by_parent: HashMap<String, (PathBuf, Vec<PathBuf>)> = HashMap::new();
    for p in paths {
        let Some(parent) = p.parent() else {
            continue;
        };
        let key = normalize_for_match(parent);
        by_parent
            .entry(key)
            .or_insert_with(|| (parent.to_path_buf(), Vec::new()))
            .1
            .push(p.clone());
    }

    let mut out = Vec::new();
    for (_parent_key, (parent_dir, group)) in by_parent {
        if group.len() <= 1 {
            continue;
        }

        // Collect targets of any symlinks/junctions inside `parent_dir` so active versions stay safe.
        let canonical_parent_norm =
            resolve_reparse_target(&parent_dir).map(|p| normalize_for_match(&p));
        let mut protected_norms: HashSet<String> = HashSet::new();
        if let Ok(siblings) = read_dir_win32(&parent_dir) {
            for sib in siblings {
                if sib.is_reparse {
                    protect_reparse_target(
                        &parent_dir,
                        canonical_parent_norm.as_deref(),
                        &sib.path,
                        &mut protected_norms,
                    );
                }
            }
        }

        let mut metas: Vec<(PathBuf, Option<VersionKey>, u64, bool)> = Vec::new();
        for p in group {
            let Some(attrs) = get_attributes(&p) else {
                continue;
            };
            if is_reparse_point(attrs) {
                continue;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if is_pinned_runtime_name(&name) {
                protected_norms.insert(normalize_for_match(&p));
                continue;
            }
            let ver = parse_semver_key(&name);
            let mtime = file_mtime_exact(&p).unwrap_or(0);
            let is_dir =
                (attrs & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY) != 0;
            metas.push((p, ver, mtime, is_dir));
        }

        if metas.len() <= 1 {
            continue;
        }

        let semver_indices: Vec<usize> = metas
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.1.is_some().then_some(i))
            .collect();

        let pool_indices: Vec<usize> = if semver_indices.len() >= 2 {
            let mut newest = semver_indices[0];
            for &i in &semver_indices[1..] {
                let newer = match metas[i]
                    .1
                    .as_ref()
                    .unwrap()
                    .cmp(metas[newest].1.as_ref().unwrap())
                {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Equal => metas[i].2 > metas[newest].2,
                    std::cmp::Ordering::Less => false,
                };
                if newer {
                    newest = i;
                }
            }
            protected_norms.insert(normalize_for_match(&metas[newest].0));
            semver_indices
        } else {
            let mut newest = 0usize;
            for i in 1..metas.len() {
                if metas[i].2 > metas[newest].2 {
                    newest = i;
                }
            }
            protected_norms.insert(normalize_for_match(&metas[newest].0));
            (0..metas.len()).collect()
        };

        for idx in pool_indices {
            let (ref p, _, _, is_dir) = metas[idx];
            let norm = normalize_for_match(p);
            if protected_norms.contains(&norm) {
                continue;
            }
            let blocked = if is_dir {
                blocklist.is_blocked_for_recursive_delete(p)
            } else {
                blocklist.is_blocked(p)
            };
            if blocked.is_none() {
                out.push(p.clone());
            }
        }
    }
    out
}

pub(crate) fn is_covered(norm: &str, covered: &HashSet<String>) -> bool {
    if covered.contains(norm) {
        return true;
    }
    // Check if any covered rule target is an ancestor of this candidate.
    for cov in covered {
        if norm.len() > cov.len() && norm.starts_with(cov) && norm.as_bytes()[cov.len()] == b'\\' {
            return true;
        }
    }
    false
}

fn is_signature_match(dir_name_lower: &str, parent_name_lower: &str, depth: usize) -> bool {
    // Electron installer folders (`*-updater`) only live directly under `%LOCALAPPDATA%` /
    // `%APPDATA%` (depth 1); matching deeper would hit npm packages like `node_modules\electron-updater`.
    if depth == 1 && dir_name_lower.ends_with("-updater") {
        return true;
    }
    if matches!(
        dir_name_lower,
        "ebwebview"
            | "webview2"
            | "cefcache"
            | "cachedextensionvsixs"
            | "cacheddata"
            | "crashpad"
            | "code cache"
            | "gpucache"
    ) {
        return true;
    }
    // Generic `cache` only matches inside an app folder (depth >= 2), never top-level `%LOCALAPPDATA%\cache`.
    if depth >= 2 && dir_name_lower == "cache" {
        return true;
    }
    if dir_name_lower == "cachestorage" && parent_name_lower == "service worker" {
        return true;
    }
    false
}

/// True for a Chromium user-data folder. It holds logins and app state next to its caches, so only
/// the cache folders inside it may be cleaned.
pub fn is_chromium_profile_root(dir: &Path) -> bool {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        name.as_str(),
        "ebwebview" | "webview2" | "avwebview2" | "webviewcachex64"
    ) || get_attributes(&dir.join("Local State")).is_some()
}

/// Lists the rebuildable cache folders of a Chromium user-data folder.
pub fn chromium_cache_dirs(root: &Path) -> Vec<PathBuf> {
    // `<root>\EBWebView\<profile>\Service Worker\CacheStorage` is the deepest known layout.
    const MAX_DEPTH: usize = 4;
    fn walk(dir: &Path, dir_name: &str, depth: usize, found: &mut Vec<PathBuf>) {
        for entry in read_dir_win32(dir).unwrap_or_default() {
            if !entry.is_dir || entry.is_reparse {
                continue;
            }
            let name = entry.name.to_ascii_lowercase();
            let is_cache = match name.as_str() {
                "cache"
                | "code cache"
                | "gpucache"
                | "dawncache"
                | "dawngraphitecache"
                | "dawnwebgpucache"
                | "graphitedawncache"
                | "grshadercache"
                | "shadercache"
                | "media cache"
                | "component_crx_cache"
                | "extensions_crx_cache"
                | "crashpad" => true,
                "cachestorage" | "scriptcache" => dir_name == "service worker",
                _ => false,
            };
            if is_cache {
                found.push(entry.path);
            } else if depth < MAX_DEPTH {
                walk(&entry.path, &name, depth + 1, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, "", 1, &mut found);
    found
}

fn is_discovery_skip_dir(dir_name_lower: &str) -> bool {
    matches!(
        dir_name_lower,
        "node_modules"
            | ".git"
            | ".venv"
            | "venv"
            | "site-packages"
            | "dist-packages"
            | "resources"
            | "locales"
    )
}

/// Scoped shallow Signature Discovery (depths 1-4) strictly inside provided roots
/// (`%LOCALAPPDATA%`, `%APPDATA%`, `%LOCALAPPDATA%\Packages\*\LocalState`).
/// Passes every candidate through `HardBlocklist` and deduplicates against `covered_paths`.
pub fn discover_signatures(
    roots: &[PathBuf],
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen_norms = HashSet::new();

    for root in roots {
        if get_attributes(root).is_none() {
            continue;
        }
        discover_walk(
            root,
            "",
            1,
            4,
            covered_paths,
            blocklist,
            &mut seen_norms,
            &mut found,
        );
    }

    found
}

#[allow(clippy::too_many_arguments)]
fn discover_walk(
    dir: &Path,
    parent_name_lower: &str,
    depth: usize,
    max_depth: usize,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
    seen_norms: &mut HashSet<String>,
    found: &mut Vec<PathBuf>,
) {
    if depth > max_depth {
        return;
    }

    let Ok(entries) = read_dir_win32(dir) else {
        return;
    };

    for entry in entries {
        if !entry.is_dir || entry.is_reparse {
            continue;
        }

        let norm = normalize_for_match(&entry.path);
        let name_lower = entry.name.to_ascii_lowercase();

        // Never descend into dependency trees or app resource folders.
        if is_discovery_skip_dir(&name_lower) {
            continue;
        }

        // Never descend into blocked leaf directories (e.g., Cookies, Local Storage, IndexedDB, TokenBroker, OneNote).
        if blocklist.is_blocked(&entry.path).is_some() {
            continue;
        }

        // Skip anything already covered by the explicit Rule Bank.
        if is_covered(&norm, covered_paths) {
            continue;
        }

        if is_signature_match(&name_lower, parent_name_lower, depth) {
            let matches = if is_chromium_profile_root(&entry.path) {
                chromium_cache_dirs(&entry.path)
            } else {
                vec![entry.path]
            };
            for path in matches {
                let norm = normalize_for_match(&path);
                // Final Hard Blocklist check before flagging.
                if !is_covered(&norm, covered_paths)
                    && blocked_reason(blocklist, &path, true).is_none()
                    && seen_norms.insert(norm)
                {
                    found.push(path);
                }
            }
            // Do not recurse into matched cache container.
            continue;
        }

        if depth < max_depth {
            discover_walk(
                &entry.path,
                &name_lower,
                depth + 1,
                max_depth,
                covered_paths,
                blocklist,
                seen_norms,
                found,
            );
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslDiskReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub read_only: bool,
}

/// Read-only inspection of WSL / Docker `.vhdx` virtual disk sizes.
/// Never modifies, deletes, or compacts virtual disks.
pub fn inspect_wsl_vhdx(targets: &[PathBuf]) -> Vec<WslDiskReport> {
    let mut seen = HashSet::new();
    let mut reports = Vec::new();

    for path in targets {
        let norm = normalize_for_match(path);
        if !seen.insert(norm) {
            continue;
        }
        let lower = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !lower.ends_with(".vhdx") {
            continue;
        }
        if let Some(bytes) = file_size_exact(path) {
            reports.push(WslDiskReport {
                path: path.clone(),
                bytes,
                read_only: true,
            });
        }
    }

    reports.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    reports
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RadarEntry {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
    pub read_only: bool,
    /// The Hard Blocklist protects this folder or something inside it.
    #[serde(default)]
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RadarReport {
    pub entries: Vec<RadarEntry>,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub threshold_bytes: u64,
    #[serde(default)]
    pub used_mft: bool,
}

fn strip_device_or_extended_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\.\") {
        PathBuf::from(rest)
    } else {
        strip_extended_prefix(path)
    }
}

fn extract_local_volume_path(root: &Path) -> Option<String> {
    let stripped = strip_device_or_extended_prefix(root);
    let s = stripped.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/')
    {
        Some(format!(r"\\.\{}:", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

/// Folder name -> `(path, bytes, files)`, or `None` for a covered folder.
type RadarBuckets = HashMap<String, Option<(PathBuf, u64, u64)>>;

fn accumulate_mft_entry(
    root: &Path,
    clean_root: &Path,
    root_norm: &str,
    entry_path: &Path,
    size_bytes: u64,
    covered_paths: &HashSet<String>,
    buckets: &mut RadarBuckets,
) {
    let clean_entry = strip_device_or_extended_prefix(entry_path);
    let entry_norm = normalize_for_match(&clean_entry);
    let rel_norm = if root_norm.ends_with('\\') {
        entry_norm.strip_prefix(root_norm)
    } else {
        entry_norm
            .strip_prefix(root_norm)
            .and_then(|rest| rest.strip_prefix('\\'))
    };
    let Some(rel_norm) = rel_norm else {
        return;
    };
    let Some((bucket_key, _rest)) = rel_norm.split_once('\\') else {
        return;
    };
    if bucket_key.is_empty() {
        return;
    }

    if let Some(existing) = buckets.get_mut(bucket_key) {
        if let Some((_path, bytes, files)) = existing {
            *bytes = bytes.saturating_add(size_bytes);
            *files = files.saturating_add(1);
        }
        return;
    }

    let display_bucket = clean_entry
        .strip_prefix(clean_root)
        .ok()
        .and_then(|rel| rel.components().next())
        .map(|c| c.as_os_str().to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from(bucket_key));
    let bucket_path = root.join(display_bucket);
    let bucket_norm = normalize_for_match(&bucket_path);

    if is_covered(&bucket_norm, covered_paths) {
        buckets.insert(bucket_key.to_string(), None);
        return;
    }

    buckets.insert(bucket_key.to_string(), Some((bucket_path, size_bytes, 1)));
}

fn finalize_mft_buckets(
    buckets: RadarBuckets,
    threshold_bytes: u64,
    blocklist: &HardBlocklist,
) -> Vec<RadarEntry> {
    let mut entries: Vec<RadarEntry> = buckets
        .into_values()
        .flatten()
        .filter_map(|(path, bytes, files)| {
            if bytes >= threshold_bytes {
                Some(RadarEntry {
                    protected: blocklist.is_blocked_for_recursive_delete(&path).is_some(),
                    path,
                    bytes,
                    files,
                    read_only: true,
                })
            } else {
                None
            }
        })
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    entries
}

/// Pure, testable `$MFT` aggregation function for Large Folder Radar.
/// Buckets every non-dir, non-reparse file strictly under `root` into its immediate top-level
/// child directory directly beneath `root`, excluding `covered_paths` and `HardBlocklist` matches.
pub fn aggregate_mft_entries<'a>(
    root: &Path,
    entries: impl Iterator<Item = (&'a Path, u64, bool, bool)>,
    threshold_bytes: u64,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
) -> Vec<RadarEntry> {
    let clean_root = strip_device_or_extended_prefix(root);
    let root_norm = normalize_for_match(&clean_root);
    let mut buckets: RadarBuckets = HashMap::new();

    for (path, size_bytes, is_dir, is_reparse) in entries {
        if is_dir || is_reparse {
            continue;
        }
        accumulate_mft_entry(
            root,
            &clean_root,
            &root_norm,
            path,
            size_bytes,
            covered_paths,
            &mut buckets,
        );
    }

    finalize_mft_buckets(buckets, threshold_bytes, blocklist)
}

fn is_canceled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

/// Streams every file below `root` from the `$MFT` of a local NTFS drive as
/// `(path relative to root, bytes)`. Needs Administrator rights. Returns `None` if the `$MFT`
/// cannot be read, so callers fall back to Win32 traversal, and `Some(false)` if `stopped` ended it.
pub(crate) fn read_mft_files(
    root: &Path,
    stopped: &dyn Fn() -> bool,
    on_file: &mut dyn FnMut(&Path, u64),
) -> Option<bool> {
    let vol_path = extract_local_volume_path(root)?;
    let volume = ntfs_reader::Volume::new(&vol_path).ok()?;
    let mut scan = ntfs_reader::MftScan::new(volume).ok()?;
    let mut cache = ntfs_reader::DefaultPathCache::new();
    let clean_root = strip_device_or_extended_prefix(root);

    while let Some(chunk) = scan.next_chunk().ok()? {
        for (idx, file) in chunk.files().enumerate() {
            if (idx & 4095) == 0 && stopped() {
                return Some(false);
            }
            let info = ntfs_reader::FileInfo::with_cache(&file, &mut cache);
            if info.is_directory || (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                continue;
            }
            let Some(path) = &info.path else {
                continue;
            };
            let path = strip_device_or_extended_prefix(path);
            if let Some(relative) = strip_prefix_ci(&path, &clean_root) {
                on_file(&relative, info.size);
            }
        }
    }
    Some(true)
}

/// The user can type the root in another case than NTFS stores it.
fn strip_prefix_ci(path: &Path, root: &Path) -> Option<PathBuf> {
    let mut parts = path.components();
    for expected in root.components() {
        let part = parts.next()?;
        if !part.as_os_str().eq_ignore_ascii_case(expected.as_os_str()) {
            return None;
        }
    }
    Some(parts.as_path().to_path_buf())
}

/// Attempts an elevated streaming `$MFT` scan for a single local NTFS drive root.
/// Returns `None` if unprivileged, non-NTFS, or non-local so callers fall back to Win32 traversal.
pub fn try_scan_radar_mft(
    root: &Path,
    threshold_bytes: u64,
    time_budget: Duration,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
    cancel: Option<&AtomicBool>,
) -> Option<RadarReport> {
    let start = Instant::now();
    let deadline = start + time_budget;
    let clean_root = strip_device_or_extended_prefix(root);
    let root_norm = normalize_for_match(&clean_root);
    let mut buckets: RadarBuckets = HashMap::new();
    let complete = read_mft_files(
        root,
        &|| Instant::now() >= deadline || is_canceled(cancel),
        &mut |relative, bytes| {
            accumulate_mft_entry(
                root,
                &clean_root,
                &root_norm,
                &clean_root.join(relative),
                bytes,
                covered_paths,
                &mut buckets,
            )
        },
    )?;
    Some(RadarReport {
        entries: finalize_mft_buckets(buckets, threshold_bytes, blocklist),
        timed_out: !complete,
        elapsed_ms: start.elapsed().as_millis() as u64,
        threshold_bytes,
        used_mft: true,
    })
}

/// On-demand, time-capped, parallel read-only Large Folder Radar.
/// Finds unknown directories under `roots` exceeding `threshold_bytes` that are not already
/// covered by the Rule Bank, and marks the ones that the Hard Blocklist protects. Always marks entries `read_only = true`.
pub fn scan_large_folder_radar(
    roots: &[PathBuf],
    threshold_bytes: u64,
    time_budget: Duration,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
) -> RadarReport {
    scan_large_folder_radar_ex(
        roots,
        threshold_bytes,
        time_budget,
        covered_paths,
        blocklist,
        false,
        None,
    )
}

/// Extended Large Folder Radar that optionally attempts the elevated `$MFT` fast-path
/// for a single local drive root before falling back to parallel Win32 traversal.
pub fn scan_large_folder_radar_ex(
    roots: &[PathBuf],
    threshold_bytes: u64,
    time_budget: Duration,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
    allow_mft: bool,
    cancel: Option<&AtomicBool>,
) -> RadarReport {
    let canonical_roots: Vec<PathBuf> = roots.iter().map(|r| canonicalize_drive_root(r)).collect();

    if allow_mft && canonical_roots.len() == 1 {
        if let Some(report) = try_scan_radar_mft(
            &canonical_roots[0],
            threshold_bytes,
            time_budget,
            covered_paths,
            blocklist,
            cancel,
        ) {
            return report;
        }
    }

    let start = Instant::now();
    let deadline = start + time_budget;

    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    for root in &canonical_roots {
        let Ok(entries) = read_dir_win32(root) else {
            continue;
        };
        for entry in entries {
            if !entry.is_dir || entry.is_reparse {
                continue;
            }
            let norm = normalize_for_match(&entry.path);
            if !seen.insert(norm.clone()) {
                continue;
            }
            if is_covered(&norm, covered_paths) {
                continue;
            }
            candidates.push(entry.path);
        }
    }

    // Protected folders are often the largest ones, so they are measured and marked, not hidden.
    let measure_all = HardBlocklist::measure_only();
    let limits = WalkLimits {
        deadline: Some(deadline),
        cancel,
        ..Default::default()
    };
    let results: Vec<(Option<RadarEntry>, bool)> = candidates
        .par_iter()
        .map(|dir| {
            let stats = measure_path_with(dir, &[], &measure_all, &limits);
            let entry = if stats.bytes >= threshold_bytes {
                Some(RadarEntry {
                    path: dir.clone(),
                    protected: blocklist.is_blocked_for_recursive_delete(dir).is_some(),
                    bytes: stats.bytes,
                    files: stats.files,
                    read_only: true,
                })
            } else {
                None
            };
            (entry, stats.timed_out)
        })
        .collect();

    let mut timed_out = false;
    let mut entries = Vec::new();
    for (maybe_entry, to) in results {
        timed_out |= to;
        if let Some(e) = maybe_entry {
            entries.push(e);
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));

    RadarReport {
        entries,
        timed_out,
        elapsed_ms: start.elapsed().as_millis() as u64,
        threshold_bytes,
        used_mft: false,
    }
}
