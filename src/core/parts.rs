//! Choosing only a part of an item, for example one model of many. The chosen files and folders
//! become the targets of the item, so a cleanup never touches the rest, also not files that are new.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::engine::{measure_targets, ScanItem};
use crate::core::fs_win32::{
    blocked_reason, exclude_covers, file_mtime_exact, get_attributes, is_reparse_point,
    measure_path_with, read_dir_win32, WalkLimits,
};
use crate::core::rules::ResolverKind;

/// With more targets, a list of their contents would be too long. The list then has the targets.
const MAX_OPEN_TARGETS: usize = 12;
/// The files of these folders depend on each other, so a part of them is of no use.
const WHOLE_ONLY: [&str; 1] = ["ollama-models"];

/// The values of an item before the user chose a part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Whole {
    pub paths: Vec<PathBuf>,
    pub path_bytes: Vec<u64>,
    pub bytes: u64,
    files: u64,
    dirs: u64,
    linked_bytes: u64,
    shared_bytes: u64,
    too_new_bytes: u64,
    too_new_files: u64,
    delete_root_dirs: bool,
    opt_in_labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub path: PathBuf,
    pub label: String,
    pub is_dir: bool,
    pub bytes: u64,
    pub files: u64,
    /// `FILETIME` of the last change.
    pub changed: Option<u64>,
}

/// The list shows what is inside the targets, not the targets.
fn opens(item: &ScanItem) -> bool {
    item.resolver == ResolverKind::GlobPath
        && !item.delete_root_dirs
        && item.opt_in.is_none()
        && item.paths.len() <= MAX_OPEN_TARGETS
}

pub fn can_choose(item: &ScanItem) -> bool {
    let mut whole = item.clone();
    widen(&mut whole);
    !item.read_only
        && !matches!(item.resolver, ResolverKind::WslReport | ResolverKind::Linux)
        && !WHOLE_ONLY.contains(&item.rule_id.as_str())
        && !whole.paths.is_empty()
        && (opens(&whole) || whole.paths.len() > 1)
}

/// Gives the item back everything that the scan found.
pub fn widen(item: &mut ScanItem) {
    let Some(whole) = item.whole.take() else {
        return;
    };
    let whole = *whole;
    item.paths = whole.paths;
    item.path_bytes = whole.path_bytes;
    item.bytes = whole.bytes;
    item.files = whole.files;
    item.dirs = whole.dirs;
    item.linked_bytes = whole.linked_bytes;
    item.shared_bytes = whole.shared_bytes;
    item.too_new_bytes = whole.too_new_bytes;
    item.too_new_files = whole.too_new_files;
    item.delete_root_dirs = whole.delete_root_dirs;
    item.opt_in_labels = whole.opt_in_labels;
}

fn limits<'a>(item: &ScanItem, cancel: &'a AtomicBool) -> WalkLimits<'a> {
    WalkLimits {
        cancel: Some(cancel),
        newer_than: WalkLimits::min_age_cutoff(item.min_age_hours),
        // Without a link in the full item, a part has none too.
        count_links: item.linked_bytes > 0,
        ..Default::default()
    }
}

fn is_free(path: &Path, item: &ScanItem, blocklist: &HardBlocklist) -> bool {
    let Some(attributes) = get_attributes(path) else {
        return false;
    };
    let norm = normalize_for_match(path);
    let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let excluded = item.excludes.iter().any(|ex| exclude_covers(ex, &norm));
    // Personal data has its own checks during the deletion.
    let blocked = item.opt_in.is_none() && blocked_reason(blocklist, path, is_dir).is_some();
    !is_reparse_point(attributes) && !excluded && !blocked
}

/// What the user can choose, largest first. Protected and excluded parts are not in the list.
pub fn list_parts(item: &ScanItem, blocklist: &HardBlocklist, cancel: &AtomicBool) -> Vec<Part> {
    use rayon::prelude::*;

    let mut item = item.clone();
    widen(&mut item);
    let limits = limits(&item, cancel);
    let several = item.paths.len() > 1;
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    for (index, path) in item.paths.iter().enumerate() {
        let is_dir = get_attributes(path).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0);
        if !opens(&item) || !is_dir {
            let label = match item.opt_in_labels.get(index) {
                Some(label) => label.clone(),
                None => path.display().to_string(),
            };
            found.push((path.clone(), label));
            continue;
        }
        let parent = path.file_name().unwrap_or_default().to_string_lossy();
        for entry in read_dir_win32(path).unwrap_or_default() {
            let label = if several {
                format!("{parent}\\{}", entry.name)
            } else {
                entry.name
            };
            found.push((entry.path, label));
        }
    }
    let personal = HardBlocklist::measure_only();
    let measuring = if item.opt_in.is_some() {
        &personal
    } else {
        blocklist
    };
    let mut parts: Vec<Part> = found
        .into_par_iter()
        .filter(|(path, _)| is_free(path, &item, blocklist))
        .filter_map(|(path, label)| {
            let stats = measure_path_with(&path, &item.excludes, measuring, &limits);
            let attributes = get_attributes(&path)?;
            (stats.files > 0).then(|| Part {
                is_dir: attributes & FILE_ATTRIBUTE_DIRECTORY != 0,
                changed: file_mtime_exact(&path),
                bytes: stats.bytes,
                files: stats.files,
                path,
                label,
            })
        })
        .collect();
    parts.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.label.cmp(&b.label)));
    parts
}

/// Makes `chosen` the only targets of the item. Paths that are gone, protected, or not a part of the
/// item are left out. Returns `false` if none is left, and the item is then complete again.
pub fn narrow(
    item: &mut ScanItem,
    chosen: &[PathBuf],
    blocklist: &HardBlocklist,
    cancel: &AtomicBool,
) -> bool {
    widen(item);
    let targets: Vec<String> = item.paths.iter().map(|p| normalize_for_match(p)).collect();
    let inside = opens(item);
    let position = |path: &Path| {
        let norm = normalize_for_match(path);
        let parent = path.parent().map(normalize_for_match);
        targets
            .iter()
            .position(|t| *t == norm || (inside && parent.as_ref() == Some(t)))
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut labels = Vec::new();
    for path in chosen {
        let Some(index) = position(path) else {
            continue;
        };
        if is_free(path, item, blocklist) && !paths.contains(path) {
            labels.extend(item.opt_in_labels.get(index).cloned());
            paths.push(path.clone());
        }
    }
    if paths.is_empty() {
        return false;
    }
    let whole = Whole {
        paths: std::mem::take(&mut item.paths),
        path_bytes: std::mem::take(&mut item.path_bytes),
        bytes: item.bytes,
        files: item.files,
        dirs: item.dirs,
        linked_bytes: item.linked_bytes,
        shared_bytes: item.shared_bytes,
        too_new_bytes: item.too_new_bytes,
        too_new_files: item.too_new_files,
        delete_root_dirs: item.delete_root_dirs,
        opt_in_labels: std::mem::replace(&mut item.opt_in_labels, labels),
    };
    let limits = limits(item, cancel);
    if item.opt_in.is_some() {
        // The scan already measured these folders, with other protections than here.
        let sizes = whole.paths.iter().zip(&whole.path_bytes);
        let bytes = |path: &PathBuf| sizes.clone().find(|(p, _)| *p == path).map_or(0, |s| *s.1);
        item.path_bytes = paths.iter().map(bytes).collect();
        item.bytes = item.path_bytes.iter().sum();
        let everything = HardBlocklist::measure_only();
        let measured = measure_targets(&paths, &item.excludes, &everything, &limits);
        item.files = measured.total.files;
        item.dirs = measured.total.dirs;
    } else {
        let measured = measure_targets(&paths, &item.excludes, blocklist, &limits);
        item.path_bytes = measured.path_bytes;
        item.linked_bytes = measured.linked_bytes;
        item.shared_bytes = measured.shared_bytes;
        item.bytes = measured.total.bytes.saturating_sub(item.linked_bytes);
        item.files = measured.total.files;
        item.dirs = measured.total.dirs;
        item.too_new_bytes = measured.total.too_new_bytes;
        item.too_new_files = measured.total.too_new_files;
    }
    if inside {
        // With a time limit, a new folder must stay, because an open program can use it.
        item.delete_root_dirs = item.min_age_hours == 0;
    }
    item.paths = paths;
    item.whole = Some(Box::new(whole));
    true
}
