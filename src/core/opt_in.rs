//! Opt-in deletion of personal data that the Hard Blocklist protects from every rule: the WebView2
//! profile of one app, and VS Code workspace state of projects that no longer exist.
//!
//! Only this module creates such items, so a rule pack cannot request them. Every folder is
//! verified again directly before the deletion.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::is_fixed_drive;
use crate::core::fs_win32::{
    canonical_path, delete_path_with, get_attributes, is_reparse_point, measure_path_with,
    read_dir_win32, recycle_path_with, DeleteStats, ScanStats, WalkLimits,
};
use crate::core::recycle::Trash;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptInKind {
    /// The whole WebView2 user-data folder of one app, including its logins.
    WebViewProfile,
    /// VS Code state of a project whose folder is gone, including its chat history.
    VsCodeWorkspace,
}

pub struct OptInTarget {
    pub kind: OptInKind,
    pub path: PathBuf,
    /// The app name or the missing project folder, for the warning.
    pub label: String,
    pub stats: ScanStats,
}

const WEBVIEW_DIR: &str = "ebwebview";
/// A folder with this suffix was already taken out of use, but its deletion was interrupted.
const STAGED_SUFFIX: &str = ".wgd-delete";
const VSCODE_STORAGE: [&str; 2] = [
    r"Code\User\workspaceStorage",
    r"Code - Insiders\User\workspaceStorage",
];

pub fn find_opt_in_targets(
    ctx: &UserContext,
    ignore_list: &HashSet<String>,
    blocklist: &HardBlocklist,
    limits: &WalkLimits,
) -> Vec<OptInTarget> {
    let mut found: Vec<(OptInKind, PathBuf)> = [&ctx.local_app_data, &ctx.app_data]
        .into_iter()
        .flat_map(|root| find_webview_profiles(root, 1, blocklist))
        .map(|path| (OptInKind::WebViewProfile, path))
        .collect();
    for storage in VSCODE_STORAGE {
        let entries = read_dir_win32(&ctx.app_data.join(storage)).unwrap_or_default();
        found.extend(
            entries
                .into_iter()
                .filter(|e| e.is_dir && !e.is_reparse)
                .map(|e| (OptInKind::VsCodeWorkspace, e.path)),
        );
    }

    let mut targets: Vec<OptInTarget> = found
        .into_par_iter()
        .filter(|(_, path)| !touches_ignored(path, ignore_list))
        .filter_map(|(kind, path)| {
            let label = verify(kind, &path, ctx)?;
            let scoped = blocklist.with_opt_in_root(&canonical_path(&path));
            let stats = measure_path_with(&path, &[], &scoped, limits);
            // Something else inside is protected, so the folder cannot be removed as a whole.
            (stats.skipped_blocked == 0 && stats.files > 0).then_some(OptInTarget {
                kind,
                path,
                label,
                stats,
            })
        })
        .collect();
    targets.sort_by_key(|t| std::cmp::Reverse(t.stats.bytes));
    targets
}

/// True if an ignored path is this folder, contains it, or lies inside it.
fn touches_ignored(path: &Path, ignore_list: &HashSet<String>) -> bool {
    let norm = normalize_for_match(path);
    let inside = |child: &str, parent: &str| {
        child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
    };
    ignore_list
        .iter()
        .any(|ignored| inside(&norm, ignored) || inside(ignored, &norm))
}

fn find_webview_profiles(dir: &Path, depth: usize, blocklist: &HardBlocklist) -> Vec<PathBuf> {
    // `Packages\<package>\LocalCache\Microsoft\<app>\EBWebView` is the deepest known layout.
    const MAX_DEPTH: usize = 6;
    let subdirs: Vec<_> = read_dir_win32(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.is_dir && !e.is_reparse)
        .collect();
    subdirs
        .into_par_iter()
        .flat_map_iter(|entry| {
            let name = entry.name.to_ascii_lowercase();
            if is_webview_dir_name(&name) {
                return vec![entry.path];
            }
            let skip = depth >= MAX_DEPTH
                || name.contains("cache") && name != "localcache"
                || matches!(name.as_str(), "temp" | "node_modules" | "user data")
                || blocklist.is_blocked(&entry.path).is_some();
            if skip {
                Vec::new()
            } else {
                find_webview_profiles(&entry.path, depth + 1, blocklist)
            }
        })
        .collect()
}

fn is_webview_dir_name(lower: &str) -> bool {
    lower
        .strip_prefix(WEBVIEW_DIR)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(STAGED_SUFFIX))
}

/// Returns the label if `path` is really a folder of this kind that may be offered now.
fn verify(kind: OptInKind, path: &Path, ctx: &UserContext) -> Option<String> {
    if is_reparse_point(get_attributes(path)?) {
        return None;
    }
    // A junction in a parent folder could lead out of the user profile.
    let real = canonical_path(path);
    let below = |root: &Path| {
        real.strip_prefix(root)
            .or_else(|_| real.strip_prefix(canonical_path(root)))
            .ok()
            .map(Path::to_path_buf)
    };
    match kind {
        OptInKind::WebViewProfile => {
            let relative = below(&ctx.local_app_data).or_else(|| below(&ctx.app_data))?;
            let name = real.file_name()?.to_string_lossy().to_ascii_lowercase();
            let staged = name.contains(STAGED_SUFFIX);
            if !is_webview_dir_name(&name)
                || !(staged || real.join("Local State").is_file())
                || is_windows_component(&relative)
            {
                return None;
            }
            app_label(relative.parent()?)
        }
        OptInKind::VsCodeWorkspace => {
            let relative = below(&ctx.app_data)?;
            VSCODE_STORAGE
                .iter()
                .any(|storage| relative.parent() == Some(Path::new(storage)))
                .then(|| missing_project(&real))?
        }
    }
}

/// These profiles belong to Windows itself or are shared, so no single app would be reset.
fn is_windows_component(relative: &Path) -> bool {
    let lower = relative.to_string_lossy().to_ascii_lowercase();
    [
        r"microsoft\windows\",
        r"packages\microsoftwindows.",
        r"packages\microsoft.windows.",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn app_label(parent: &Path) -> Option<String> {
    let mut parts = parent.components().map(|c| c.as_os_str().to_string_lossy());
    let first = parts.next()?;
    if first.eq_ignore_ascii_case("Packages") {
        // `Microsoft.Todos_8wekyb3d8bbwe` -> `Microsoft.Todos`
        let package = parts.next()?;
        return Some(package.split('_').next()?.to_string());
    }
    Some(parent.display().to_string())
}

/// The project of a workspace folder if it certainly no longer exists.
fn missing_project(workspace: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct WorkspaceFile {
        folder: Option<String>,
        workspace: Option<String>,
    }
    let text = std::fs::read_to_string(workspace.join("workspace.json")).ok()?;
    let parsed: WorkspaceFile = serde_json::from_str(&text).ok()?;
    let project = local_path_from_uri(&parsed.folder.or(parsed.workspace)?)?;
    is_certainly_missing(&project).then(|| project.display().to_string())
}

/// Decodes `file:///d%3A/Coding/app`. Remote, WSL, and network projects return `None`, because
/// they can be offline.
fn local_path_from_uri(uri: &str) -> Option<PathBuf> {
    let encoded = uri.strip_prefix("file:///")?.as_bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        if encoded[i] == b'%' {
            let hex = std::str::from_utf8(encoded.get(i + 1..i + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(encoded[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?.replace('/', "\\");
    let bytes = path.as_bytes();
    (bytes.len() > 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\")
        .then(|| PathBuf::from(path))
}

/// An unplugged drive, a locked drive, a denied access, or a broken link is not proof.
fn is_certainly_missing(project: &Path) -> bool {
    let Some(root) = project.ancestors().last() else {
        return false;
    };
    if !is_fixed_drive(root) || std::fs::metadata(root).is_err() {
        return false;
    }
    if !matches!(std::fs::metadata(project), Err(e) if e.kind() == ErrorKind::NotFound) {
        return false;
    }
    project
        .ancestors()
        .find_map(|p| get_attributes(p).map(|attrs| (p, attrs)))
        .is_some_and(|(nearest, attrs)| {
            !is_reparse_point(attrs) || std::fs::metadata(nearest).is_ok()
        })
}

/// Deletes one opt-in folder completely or not at all. With `trash` it moves there instead.
///
/// The folder is renamed first. Windows refuses that while a program has a file inside open, so a
/// running app never loses only a part of its data.
pub fn delete_opt_in(
    kind: OptInKind,
    path: &Path,
    excludes: &[String],
    ctx: &UserContext,
    blocklist: &HardBlocklist,
    dry_run: bool,
    trash: Option<&dyn Trash>,
) -> DeleteStats {
    let mut stats = DeleteStats::default();
    let mut refuse = |reason: &str| {
        stats.skipped_blocked += 1;
        stats.push_error(format!("Kept {}: {reason}", path.display()));
        std::mem::take(&mut stats)
    };
    if blocklist.is_measure_only() || verify(kind, path, ctx).is_none() {
        return refuse("it is no longer a valid opt-in target");
    }
    if touches_ignored(path, &excludes.iter().cloned().collect()) {
        return refuse("it contains an ignored path");
    }
    let real = canonical_path(path);
    let scoped = blocklist.with_opt_in_root(&real);
    let limits = WalkLimits::default();
    if scoped.is_blocked_for_recursive_delete(&real).is_some()
        || measure_path_with(&real, &[], &scoped, &limits).skipped_blocked > 0
    {
        return refuse("something inside is protected");
    }
    if dry_run {
        return delete_path_with(&real, true, &[], &scoped, true, &limits);
    }
    // This is one rename too, so an open file keeps the complete folder in its place.
    if let Some(trash) = trash {
        return recycle_path_with(&real, true, &[], &scoped, trash, &limits);
    }

    let staged = match stage(&real) {
        Ok(staged) => staged,
        Err(e) => {
            stats.skipped_locked += 1;
            stats.push_error(format!(
                "Kept {}: close the app that uses it, then try again ({e})",
                path.display()
            ));
            return stats;
        }
    };
    let scoped = blocklist.with_opt_in_root(&staged);
    delete_path_with(&staged, true, &[], &scoped, false, &limits)
}

fn stage(path: &Path) -> std::io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if name.contains(STAGED_SUFFIX) {
        return Ok(path.to_path_buf());
    }
    let staged = (0..100)
        .map(|n| match n {
            0 => path.with_file_name(format!("{name}{STAGED_SUFFIX}")),
            n => path.with_file_name(format!("{name}{STAGED_SUFFIX}-{n}")),
        })
        .find(|candidate| get_attributes(candidate).is_none())
        .ok_or_else(|| std::io::Error::other("too many interrupted deletions"))?;
    std::fs::rename(path, &staged)?;
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_project_uris_are_decoded() {
        let decode = |uri| local_path_from_uri(uri).map(|p| p.display().to_string());
        assert_eq!(
            decode("file:///d%3A/My%20Code/caf%C3%A9").as_deref(),
            Some(r"d:\My Code\café")
        );
        for uri in [
            "vscode-remote://wsl%2Bubuntu/home/me/app",
            "file://server/share/app",
            "file:///home/me/app",
            "file:///d%3A/bad%2",
            "file:///d%3A/",
        ] {
            assert_eq!(decode(uri), None, "{uri}");
        }
    }

    #[test]
    fn a_project_on_an_absent_drive_is_not_missing() {
        let absent = (b'A'..=b'Z')
            .map(|letter| format!(r"{}:\", letter as char))
            .find(|root| !Path::new(root).exists());
        if let Some(root) = absent {
            assert!(!is_certainly_missing(&Path::new(&root).join("app")));
        }
        let temp = std::env::temp_dir();
        assert!(!is_certainly_missing(&temp));
        assert!(is_certainly_missing(&temp.join("wgd-no-such-project")));
    }

    #[test]
    fn labels_name_the_app() {
        let label = |p: &str| app_label(Path::new(p)).unwrap();
        assert_eq!(
            label(r"Packages\Microsoft.Todos_8wekyb3d8bbwe\LocalState"),
            "Microsoft.Todos"
        );
        assert_eq!(label(r"Microsoft\OneDrive"), r"Microsoft\OneDrive");
        assert!(is_windows_component(Path::new(
            r"Microsoft\Windows\SharedWebView\EBWebView"
        )));
    }
}
