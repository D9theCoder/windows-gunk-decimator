//! Finds build folders (`node_modules`, `.venv`, `target`, ...) of the projects below a search
//! folder. A build folder counts only if the file that can rebuild it is next to it.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::fs_win32::{
    canonical_path, file_mtime_exact, read_dir_win32, resolve_reparse_target, WalkLimits,
};

/// The rule that also searches the folders the user chose in the app.
pub const PROJECT_RULE_ID: &str = "project-build-artifacts";

const MAX_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBuild {
    pub project: PathBuf,
    pub build_dirs: Vec<PathBuf>,
    /// Days since the last change to a file outside the build folders.
    pub idle_days: Option<u64>,
}

/// Why `root` is not safe to search. Installed programs also have `node_modules` next to a
/// `package.json`, and they stop working without it.
pub fn project_root_problem(root: &Path, ctx: &UserContext) -> Option<&'static str> {
    // Short names and junctions give one folder several paths, so compare the real locations too.
    let locations = |path: &Path| {
        [path.to_path_buf(), real_location(path)]
            .map(|p| normalize_for_match(&p).trim_end_matches('\\').to_string())
    };
    let inside = |child: &[String; 2], parent: &[String; 2]| {
        child.iter().any(|child| {
            parent.iter().any(|parent| {
                child
                    .strip_prefix(parent.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
            })
        })
    };
    let chosen = locations(root);
    if chosen.iter().any(|path| path.len() < 3) {
        return Some("a full drive also holds installed programs; choose the projects folder");
    }
    if inside(&locations(&ctx.user_profile), &chosen) {
        return Some("the user profile also holds installed programs; choose the projects folder");
    }
    let programs = [
        &ctx.windir,
        &ctx.program_files,
        &ctx.program_files_x86,
        &ctx.program_data,
        &ctx.local_app_data,
        &ctx.app_data,
        &ctx.user_profile.join("AppData"),
    ];
    if programs
        .into_iter()
        .any(|dir| inside(&chosen, &locations(dir)))
    {
        return Some("this folder holds installed programs");
    }

    let real_ctx = UserContext {
        user_profile: real_location(&ctx.user_profile),
        ..ctx.clone()
    };
    let blocklists = [ctx, &real_ctx].map(HardBlocklist::from_context);
    chosen.iter().find_map(|path| {
        let project = Path::new(path).join("project");
        blocklists.iter().find_map(|b| b.is_blocked(&project))
    })
}

/// Unlike `canonical_path`, this also follows `path` itself if it is a link.
fn real_location(path: &Path) -> PathBuf {
    resolve_reparse_target(path).unwrap_or_else(|| canonical_path(path))
}

pub fn find_project_builds(
    roots: &[PathBuf],
    blocklist: &HardBlocklist,
    cancel: &AtomicBool,
) -> Vec<ProjectBuild> {
    let mut seen = HashSet::new();
    let mut projects: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for (project, build_dir) in roots
        .iter()
        .flat_map(|root| walk(root, None, 0, blocklist, cancel))
    {
        // Search folders can overlap.
        if seen.insert(normalize_for_match(&build_dir)) {
            projects.entry(project).or_default().push(build_dir);
        }
    }
    projects
        .into_par_iter()
        .map(|(project, build_dirs)| ProjectBuild {
            idle_days: idle_days(&project),
            project,
            build_dirs,
        })
        .collect()
}

/// Returns `(project, build folder)` pairs. The outermost folder with a project file owns all build
/// folders below it, so that a monorepo is one project.
fn walk(
    dir: &Path,
    project: Option<&Path>,
    depth: usize,
    blocklist: &HardBlocklist,
    cancel: &AtomicBool,
) -> Vec<(PathBuf, PathBuf)> {
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let entries = read_dir_win32(dir).unwrap_or_default();
    let names: HashSet<String> = entries
        .iter()
        .map(|e| e.name.to_ascii_lowercase())
        .collect();
    // The search folder itself often has a `.git` or a shared `package.json`.
    let project = project.or((depth > 0 && is_project(&names)).then_some(dir));

    let mut found = Vec::new();
    let mut subdirs = Vec::new();
    for entry in entries {
        if !entry.is_dir || entry.is_reparse {
            continue;
        }
        let name = entry.name.to_ascii_lowercase();
        if is_rebuildable(&name, &entry.path, &names) {
            found.push((project.unwrap_or(dir).to_path_buf(), entry.path));
        } else if !is_skipped(dir, &name) && depth < MAX_DEPTH {
            subdirs.push(entry.path);
        }
    }
    found.par_extend(
        subdirs
            .into_par_iter()
            .filter(|path| blocklist.is_blocked(path).is_none())
            .flat_map_iter(|path| walk(&path, project, depth + 1, blocklist, cancel)),
    );
    found
}

fn has_python_manifest(names: &HashSet<String>) -> bool {
    ["pyproject.toml", "pipfile", "setup.py", "environment.yml"]
        .iter()
        .any(|name| names.contains(*name))
        || names
            .iter()
            .any(|name| name.starts_with("requirements") && name.ends_with(".txt"))
}

fn has_gradle_manifest(names: &HashSet<String>) -> bool {
    names.contains("build.gradle") || names.contains("build.gradle.kts")
}

fn is_project(names: &HashSet<String>) -> bool {
    [
        ".git",
        "package.json",
        "cargo.toml",
        "pom.xml",
        "pubspec.yaml",
        "composer.json",
        "go.mod",
    ]
    .iter()
    .any(|name| names.contains(*name))
        || has_python_manifest(names)
        || has_gradle_manifest(names)
}

/// `siblings` are the lowercase names next to the folder.
fn is_rebuildable(name: &str, path: &Path, siblings: &HashSet<String>) -> bool {
    match name {
        "node_modules" | ".next" | ".nuxt" | ".svelte-kit" | ".angular" | ".parcel-cache"
        | ".turbo" => siblings.contains("package.json"),
        // Without a list of the packages, the environment cannot be restored.
        ".venv" | "venv" => path.join("pyvenv.cfg").is_file() && has_python_manifest(siblings),
        "target" => siblings.contains("cargo.toml") || siblings.contains("pom.xml"),
        ".gradle" | ".cxx" => has_gradle_manifest(siblings),
        "build" => has_gradle_manifest(siblings) || siblings.contains("pubspec.yaml"),
        ".dart_tool" => siblings.contains("pubspec.yaml"),
        _ => false,
    }
}

fn is_skipped(parent: &Path, name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with('$')
        || matches!(
            name,
            "node_modules"
                | "venv"
                | "site-packages"
                | "appdata"
                | "windows"
                | "program files"
                | "program files (x86)"
                | "system volume information"
        )
        // The code of an installed Electron app.
        || (name == "app"
            && parent
                .file_name()
                .is_some_and(|p| p.eq_ignore_ascii_case("resources")))
}

fn idle_days(project: &Path) -> Option<u64> {
    const MAX_ENTRIES: usize = 20_000;
    let git = project.join(".git");
    let mut newest = ["index", "HEAD", r"logs\HEAD"]
        .iter()
        .filter_map(|file| file_mtime_exact(&git.join(file)))
        .max()
        .unwrap_or(0);

    let mut budget = MAX_ENTRIES;
    let mut pending = vec![project.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = read_dir_win32(&dir).unwrap_or_default();
        let names: HashSet<String> = entries
            .iter()
            .map(|e| e.name.to_ascii_lowercase())
            .collect();
        for entry in entries {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let name = entry.name.to_ascii_lowercase();
            if !entry.is_dir {
                newest = newest.max(entry.mtime);
            } else if !entry.is_reparse
                && !is_skipped(&dir, &name)
                && !is_rebuildable(&name, &entry.path, &names)
            {
                pending.push(entry.path);
            }
        }
    }
    const TICKS_PER_DAY: u64 = 24 * 3600 * 10_000_000;
    let an_hour_ago = WalkLimits::min_age_cutoff(1)?;
    (newest > 0).then(|| an_hour_ago.saturating_sub(newest) / TICKS_PER_DAY)
}
