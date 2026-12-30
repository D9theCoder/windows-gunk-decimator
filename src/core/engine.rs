use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use rayon::prelude::*;

use serde::{Deserialize, Serialize};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::{compute_drive_deltas, query_fixed_drives, DriveSpaceDelta};
use crate::core::fs_win32::{
    blocked_reason, canonical_path, delete_path_with, exclude_covers, get_attributes,
    measure_path_with, recycle_path_with, strip_extended_prefix, with_disk_threads, DeleteStats,
    LinkedFile, ScanStats, WalkLimits, MAX_ERROR_SAMPLES,
};
use crate::core::linux::{self, RealRunner};
use crate::core::locations::{registered_virtual_disks, Scope};
use crate::core::opt_in::{delete_opt_in, find_opt_in_targets, OptInKind, OptInTarget};
use crate::core::parts::Whole;
use crate::core::projects::{drive_search_roots, find_builds, project_root_problem, ProjectBuild};
use crate::core::recycle::{Bins, Recycled, Trash, WindowsBins};
use crate::core::resolvers::{
    chromium_cache_dirs, discover_signatures, inspect_wsl_vhdx, is_chromium_profile_root,
    resolve_keep_newest, resolve_keep_newest_entries, WslDiskReport,
};
use crate::core::rule_check::plain_age;
use crate::core::rules::{
    expand_env_and_globs, expand_exclude, wildcard_match_ci, ResolverKind, Rule,
};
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
    /// One short sentence for people without technical knowledge.
    #[serde(default)]
    pub summary: String,
    /// Move to the Recycle Bin instead of deleting. See [`plan_recycling`].
    #[serde(default)]
    pub recycle: bool,
    pub skipped_blocked: u64,
    pub delete_root_dirs: bool,
    /// Measured bytes of each entry in `paths`.
    #[serde(default)]
    pub path_bytes: Vec<u64>,
    /// Bytes of other hard links that a cleanup deletes without a gain. They are not in `bytes`.
    #[serde(default)]
    pub linked_bytes: u64,
    /// The part of `linked_bytes` that stays on the disk, because files outside use it.
    #[serde(default)]
    pub shared_bytes: u64,
    #[serde(default)]
    pub min_age_hours: u32,
    /// Files that stay now, because they are newer than `min_age_hours`. They are in no total.
    #[serde(default)]
    pub too_new_bytes: u64,
    #[serde(default)]
    pub too_new_files: u64,
    /// Set for personal data that is deleted only after its own confirmation.
    #[serde(default)]
    pub opt_in: Option<OptInKind>,
    /// For opt-in items: the app or the missing project of each entry in `paths`.
    #[serde(default)]
    pub opt_in_labels: Vec<String>,
    /// Set if the user chose only a part of the item. It holds what the scan found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole: Option<Box<Whole>>,
}

impl ScanItem {
    /// An item for one file that the user chose, for example in the list of large files. It needs a
    /// review, so it goes to the Recycle Bin.
    pub fn for_file(rule_id: &str, path: PathBuf, bytes: u64) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        Self {
            rule_id: rule_id.to_string(),
            name: name.to_string_lossy().into_owned(),
            tier: 2,
            category: "User".to_string(),
            resolver: ResolverKind::GlobPath,
            paths: vec![path],
            excludes: Vec::new(),
            bytes,
            files: 1,
            dirs: 0,
            requires_admin: false,
            process_check: Vec::new(),
            service_hook: Vec::new(),
            running_processes: Vec::new(),
            read_only: false,
            checked_default: false,
            status: String::new(),
            notes: String::new(),
            summary: String::new(),
            recycle: false,
            skipped_blocked: 0,
            delete_root_dirs: true,
            path_bytes: vec![bytes],
            linked_bytes: 0,
            shared_bytes: 0,
            min_age_hours: 0,
            too_new_bytes: 0,
            too_new_files: 0,
            opt_in: None,
            opt_in_labels: Vec::new(),
            whole: None,
        }
    }

    /// "80 MB can be cleaned, 2.6 GB is newer than 24 hours", or `None` if nothing is too new.
    pub fn too_new_note(&self) -> Option<String> {
        if self.too_new_files == 0 {
            return None;
        }
        let clean = if self.bytes == 0 && self.files == 0 {
            "Nothing can be cleaned now".to_string()
        } else {
            format!("{} can be cleaned", format_bytes(self.bytes))
        };
        let new = format_bytes(self.too_new_bytes);
        let age = plain_age(self.min_age_hours);
        Some(format!("{clean}, {new} is newer than {age}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanReport {
    pub items: Vec<ScanItem>,
    pub wsl_reports: Vec<WslDiskReport>,
    pub covered_paths: HashSet<String>,
    pub elapsed_ms: u64,
    pub is_elevated: bool,
    pub profile_name: String,
    /// Rules that were skipped because they are not safe to run.
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub canceled: bool,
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
    #[serde(default)]
    pub bytes_recycled: u64,
    #[serde(default)]
    pub files_recycled: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recycled: Vec<Recycled>,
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
    #[serde(default)]
    pub canceled: bool,
    /// Not part of `total_bytes_freed`: the space is free only when the bin is empty.
    #[serde(default)]
    pub total_bytes_recycled: u64,
    #[serde(default)]
    pub total_files_recycled: u64,
}

pub(crate) fn is_ignored(norm: &str, ignore_list: &HashSet<String>) -> bool {
    ignore_list.contains(norm) || ignore_list.iter().any(|ign| is_same_or_inside(norm, ign))
}

/// Both paths must be normalized.
pub(crate) fn is_same_or_inside(norm: &str, folder: &str) -> bool {
    norm.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Ignored paths inside one of `paths`. They must be kept when the surrounding target is cleaned.
pub fn ignored_inside(paths: &[PathBuf], ignore_list: &HashSet<String>) -> Vec<String> {
    let targets: Vec<String> = paths.iter().map(|p| normalize_for_match(p)).collect();
    ignore_list
        .iter()
        .filter(|ignored| {
            targets.iter().any(|target| {
                ignored
                    .strip_prefix(target.as_str())
                    .is_some_and(|rest| rest.starts_with('\\'))
            })
        })
        .cloned()
        .collect()
}

/// Targets that are also inside a target of another item in `items`, with their size. Totals must
/// subtract them from the returned item, or the same files count twice. It is the item with the
/// higher tier, so that the shared files count for the rule that is safer.
pub fn counted_twice<'a>(
    items: impl Iterator<Item = &'a ScanItem> + Clone,
) -> Vec<(&'a Path, u64, &'a ScanItem)> {
    let targets: Vec<(String, &Path, u64, &ScanItem)> = items
        .filter(|i| !i.read_only)
        .flat_map(|item| {
            let sizes = item.paths.iter().zip(&item.path_bytes);
            sizes.map(move |(p, &bytes)| (normalize_for_match(p), p.as_path(), bytes, item))
        })
        .collect();
    let mut owners: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, target) in targets.iter().enumerate() {
        owners.entry(&target.0).or_default().push(index);
    }
    let counts = |index: usize, norm: &str| {
        let excludes = &targets[index].3.excludes;
        !excludes.iter().any(|ex| exclude_covers(ex, norm))
    };
    targets
        .iter()
        .enumerate()
        .filter_map(|(index, (norm, path, bytes, item))| {
            let same_target = owners[norm.as_str()].iter().copied().find(|&i| i < index);
            let inside_other = || {
                norm.match_indices('\\').find_map(|(end, _)| {
                    let parents = owners.get(&norm[..end])?;
                    parents.iter().copied().find(|&i| counts(i, norm))
                })
            };
            let other = targets[same_target.or_else(inside_other)?].3;
            let owner = if other.tier > item.tier { other } else { *item };
            Some((*path, *bytes, owner))
        })
        .collect()
}

/// Applies ignore entries that were added after the scan.
pub fn apply_ignore_list(item: &mut ScanItem, ignore_list: &HashSet<String>) {
    let keep: Vec<bool> = item
        .paths
        .iter()
        .map(|p| !is_ignored(&normalize_for_match(p), ignore_list))
        .collect();
    // Both lists are parallel to `paths`, or empty.
    let mut flags = keep.iter();
    item.paths.retain(|_| flags.next() == Some(&true));
    let mut flags = keep.iter();
    item.opt_in_labels.retain(|_| flags.next() == Some(&true));
    item.excludes
        .extend(ignored_inside(&item.paths, ignore_list));
}

/// Discovered folders of at least this size get their own row.
const DISCOVERY_ROW_BYTES: u64 = 10 * 1024 * 1024;

/// A project with a change in this time is marked, because its build folders are still needed.
const ACTIVE_PROJECT_DAYS: u64 = 30;

/// Search folders of several rules can overlap, so one rule must search them all. Otherwise the
/// same build folder would be in two rows.
fn merge_project_rules(rules: &[Rule]) -> Option<Rule> {
    let mut project_rules = rules
        .iter()
        .filter(|r| r.enabled && r.resolver == ResolverKind::ProjectBuilds);
    let mut merged = project_rules.next()?.clone();
    for rule in project_rules {
        merged.targets.extend(rule.targets.iter().cloned());
        merged.exclude.extend(rule.exclude.iter().cloned());
        merged.min_age_hours = merged.min_age_hours.max(rule.min_age_hours);
        merged.requires_admin |= rule.requires_admin;
        for process in &rule.process_check {
            if !merged.process_check.contains(process) {
                merged.process_check.push(process.clone());
            }
        }
    }
    // Build folders are never selected by default, whatever a rule pack says.
    merged.tier = 2;
    Some(merged)
}

struct ScanEnv<'a> {
    ctx: &'a UserContext,
    ignore_list: &'a HashSet<String>,
    blocklist: HardBlocklist,
    running: HashSet<String>,
    cancel: &'a AtomicBool,
    claims: Vec<Claim>,
    scope: &'a Scope,
}

/// A target of a rule, with its wildcards. See [`ScanEnv::claimed_inside`].
struct Claim {
    rule_id: String,
    pattern: String,
}

/// Also for rules that are off: the user wants their files to stay.
fn claims(ctx: &UserContext, rules: &[Rule]) -> Vec<Claim> {
    let mut claims = Vec::new();
    for rule in rules {
        if !matches!(
            rule.resolver,
            ResolverKind::GlobPath | ResolverKind::KeepNewest
        ) {
            continue;
        }
        for target in &rule.targets {
            // The rule itself reports a target that is not valid.
            let Ok(expanded) = expand_exclude(target, ctx) else {
                continue;
            };
            let mut add = |path: &Path| {
                claims.push(Claim {
                    rule_id: rule.id.clone(),
                    pattern: normalize_for_match(path),
                });
            };
            add(Path::new(&expanded));
            // `%TEMP%` can be a short name or a link, and the scan uses the real location.
            let wildcard = expanded.find(['*', '?']).unwrap_or(expanded.len());
            let literal = match expanded[..wildcard].rfind('\\') {
                Some(end) if wildcard < expanded.len() => end,
                _ => expanded.len(),
            };
            let real = canonical_path(Path::new(&expanded[..literal]));
            add(&real.join(expanded[literal..].trim_start_matches('\\')));
        }
    }
    claims.sort_by(|a, b| (&a.pattern, &a.rule_id).cmp(&(&b.pattern, &b.rule_id)));
    claims.dedup_by(|a, b| a.pattern == b.pattern && a.rule_id == b.rule_id);
    claims
}

#[derive(Default)]
struct RuleOutcome {
    items: Vec<ScanItem>,
    wsl_reports: Vec<WslDiskReport>,
    covered: Vec<String>,
    warning: Option<String>,
}

impl ScanEnv<'_> {
    fn excludes(&self, rule: &Rule) -> Result<Vec<String>, String> {
        let mut excludes = Vec::new();
        for pattern in &rule.exclude {
            let expanded = expand_exclude(pattern, self.ctx)?;
            if expanded.contains(['*', '?']) {
                excludes.extend(
                    expand_env_and_globs(pattern, self.ctx)
                        .iter()
                        .map(|p| normalize_for_match(p)),
                );
            } else {
                excludes.push(normalize_for_match(Path::new(&expanded)));
            }
        }
        Ok(excludes)
    }

    /// Targets of other rules inside `paths`. A folder belongs to the rule that names it most
    /// exactly: a rule for a surrounding folder must not count or delete it, also if the user
    /// cleared the row of that rule or turned the rule off.
    fn claimed_inside(&self, rule: &Rule, paths: &[PathBuf]) -> Vec<String> {
        let parents: Vec<String> = paths
            .iter()
            .flat_map(|p| {
                [
                    normalize_for_match(p),
                    normalize_for_match(&canonical_path(p)),
                ]
            })
            .collect();
        let is_inside = |pattern: &str| {
            parents.iter().any(|parent| {
                let mut segments = pattern.split('\\');
                parent
                    .split('\\')
                    .all(|s| segments.next().is_some_and(|p| wildcard_match_ci(p, s)))
                    && segments.next().is_some()
            })
        };
        let mut inside: Vec<String> = self
            .claims
            .iter()
            .filter(|claim| claim.rule_id != rule.id && is_inside(&claim.pattern))
            .map(|claim| claim.pattern.clone())
            .collect();
        inside.dedup();
        inside
    }

    fn is_blocked(&self, path: &Path) -> bool {
        let is_dir = get_attributes(path).is_some_and(|a| (a & FILE_ATTRIBUTE_DIRECTORY) != 0);
        blocked_reason(&self.blocklist, path, is_dir).is_some()
    }

    fn evaluate(&self, rule: &Rule) -> RuleOutcome {
        let mut outcome = RuleOutcome::default();
        if !rule.enabled {
            // Keep disabled rules' targets in `covered_paths` so Signature Discovery and
            // Large Folder Radar do not re-flag folders the user explicitly opted out of.
            if rule.resolver == ResolverKind::ProjectBuilds {
                return outcome;
            }
            outcome.covered = rule
                .targets
                .iter()
                .flat_map(|pat| expand_env_and_globs(pat, self.ctx))
                .map(|p| normalize_for_match(&p))
                .collect();
            return outcome;
        }
        let excludes = match self.excludes(rule) {
            Ok(excludes) => excludes,
            Err(e) => {
                outcome.warning = Some(format!("Rule '{}' was skipped: {e}", rule.id));
                return outcome;
            }
        };

        if rule.resolver == ResolverKind::ProjectBuilds {
            return self.project_builds(rule, excludes);
        }

        if rule.resolver == ResolverKind::WslReport {
            let mut candidates: Vec<PathBuf> = rule
                .targets
                .iter()
                .flat_map(|pat| expand_env_and_globs(pat, self.ctx))
                .collect();
            // The rule of the cleanup commands has no targets and lists no disks.
            if !rule.targets.is_empty() {
                candidates.extend(registered_virtual_disks(self.ctx));
            }
            candidates.retain(|disk| self.scope.has_drive_of(disk));
            let disks = inspect_wsl_vhdx(&candidates);
            outcome.items.push(ScanItem {
                paths: disks.iter().map(|d| d.path.clone()).collect(),
                bytes: disks.iter().map(|d| d.bytes).sum(),
                files: disks.len() as u64,
                requires_admin: false,
                read_only: true,
                checked_default: false,
                status: "Read-only".to_string(),
                ..self.empty_item(rule, excludes)
            });
            outcome.wsl_reports = disks;
            return outcome;
        }

        let mut resolved = Vec::new();
        let mut seen = HashSet::new();
        for pat in &rule.targets {
            let expanded = expand_env_and_globs(pat, self.ctx);
            let found = if rule.resolver != ResolverKind::KeepNewest {
                expanded
            } else if pat.contains(['*', '?']) {
                // Glob pattern like `agy.*.old` — treat matches as sibling entries.
                resolve_keep_newest_entries(&expanded, &self.blocklist)
            } else {
                expanded
                    .iter()
                    .flat_map(|parent| resolve_keep_newest(parent, &self.blocklist))
                    .collect()
            };
            for path in found {
                let norm = normalize_for_match(&path);
                if is_ignored(&norm, self.ignore_list)
                    || !seen.insert(norm.clone())
                    || self.is_blocked(&path)
                {
                    continue;
                }
                outcome.covered.push(norm);
                if !self.scope.has_drive_of(&path) {
                    continue;
                }
                if rule.resolver == ResolverKind::GlobPath && is_chromium_profile_root(&path) {
                    for cache in chromium_cache_dirs(&path) {
                        let norm = normalize_for_match(&cache);
                        if !is_ignored(&norm, self.ignore_list)
                            && !self.is_blocked(&cache)
                            && seen.insert(norm)
                        {
                            resolved.push(cache);
                        }
                    }
                } else {
                    resolved.push(path);
                }
            }
        }
        outcome
            .items
            .push(self.measured_item(self.empty_item(rule, excludes), rule, resolved));
        outcome
    }

    /// Discovery needs the paths covered by all other rules, so it runs after them.
    fn discover(&self, rule: &Rule, covered_paths: &mut HashSet<String>) -> RuleOutcome {
        let mut outcome = RuleOutcome::default();
        let excludes = match self.excludes(rule) {
            Ok(excludes) => excludes,
            Err(e) => {
                outcome.warning = Some(format!("Rule '{}' was skipped: {e}", rule.id));
                return outcome;
            }
        };
        let roots: Vec<PathBuf> = rule
            .targets
            .iter()
            .flat_map(|pat| expand_env_and_globs(pat, self.ctx))
            .collect();
        let found: Vec<PathBuf> = discover_signatures(&roots, covered_paths, &self.blocklist)
            .into_iter()
            .filter(|p| !is_ignored(&normalize_for_match(p), self.ignore_list))
            .collect();
        covered_paths.extend(found.iter().map(|p| normalize_for_match(p)));

        let measured: Vec<ScanItem> = found
            .into_par_iter()
            .map(|path| {
                self.measured_item(self.empty_item(rule, excludes.clone()), rule, vec![path])
            })
            .collect();
        let (large, small): (Vec<ScanItem>, Vec<ScanItem>) = measured
            .into_iter()
            .partition(|item| item.bytes >= DISCOVERY_ROW_BYTES);

        let mut rest = self.merged_item(rule, excludes, small);
        if !large.is_empty() {
            rest.name = format!("{} (small folders)", rule.name);
        }
        outcome.items.push(rest);
        outcome.items.extend(large.into_iter().map(|mut item| {
            let path = &item.paths[0];
            let relative = [&self.ctx.local_app_data, &self.ctx.app_data]
                .iter()
                .find_map(|root| path.strip_prefix(root).ok())
                .unwrap_or(path);
            item.name = relative.display().to_string();
            item.rule_id = format!("{}:{}", rule.id, normalize_for_match(path));
            item
        }));
        outcome
    }

    /// One row for `small`, whose items are not worth a row each.
    fn merged_item(&self, rule: &Rule, excludes: Vec<String>, small: Vec<ScanItem>) -> ScanItem {
        let mut merged = self.empty_item(rule, excludes);
        for item in small {
            merged.bytes += item.bytes;
            merged.files += item.files;
            merged.dirs += item.dirs;
            merged.skipped_blocked += item.skipped_blocked;
            merged.linked_bytes += item.linked_bytes;
            merged.shared_bytes += item.shared_bytes;
            merged.too_new_bytes += item.too_new_bytes;
            merged.too_new_files += item.too_new_files;
            merged.path_bytes.extend(item.path_bytes);
            merged.paths.extend(item.paths);
            merged.excludes.extend(item.excludes);
        }
        merged.excludes.sort();
        merged.excludes.dedup();
        self.finish_item(&mut merged, rule);
        merged
    }

    fn project_builds(&self, rule: &Rule, excludes: Vec<String>) -> RuleOutcome {
        let mut outcome = RuleOutcome::default();
        let mut roots = Vec::new();
        for root in rule
            .targets
            .iter()
            .flat_map(|pat| expand_env_and_globs(pat, self.ctx))
            .filter(|root| self.scope.has_drive_of(root))
        {
            match project_root_problem(&root, self.ctx) {
                None => roots.push(root),
                Some(reason) => {
                    outcome.warning = Some(format!(
                        "Project folder {} was skipped: {reason}",
                        root.display()
                    ));
                }
            }
        }

        let found_roots: Vec<PathBuf> = self
            .scope
            .search_drives
            .iter()
            .flat_map(|&letter| drive_search_roots(letter, self.ctx))
            .collect();
        let (large, small): (Vec<ScanItem>, Vec<ScanItem>) =
            find_builds(&roots, &found_roots, &self.blocklist, self.cancel)
                .into_par_iter()
                .filter_map(|found| self.project_item(rule, &excludes, &roots, found))
                .partition(|item| item.bytes >= DISCOVERY_ROW_BYTES);
        outcome.covered = large
            .iter()
            .chain(&small)
            .flat_map(|item| &item.paths)
            .map(|p| normalize_for_match(p))
            .collect();
        let mut rest = self.merged_item(rule, excludes, small);
        if !large.is_empty() {
            rest.name = format!("{} (small projects)", rule.name);
        }
        outcome.items.push(rest);
        outcome.items.extend(large);
        outcome
    }

    fn project_item(
        &self,
        rule: &Rule,
        excludes: &[String],
        roots: &[PathBuf],
        found: ProjectBuild,
    ) -> Option<ScanItem> {
        let paths: Vec<PathBuf> = found
            .build_dirs
            .into_iter()
            .filter(|p| !is_ignored(&normalize_for_match(p), self.ignore_list))
            .filter(|p| !self.is_blocked(p))
            .collect();
        if paths.is_empty() {
            return None;
        }
        let mut item = self.measured_item(self.empty_item(rule, excludes.to_vec()), rule, paths);
        let relative = roots
            .iter()
            .find_map(|root| found.project.strip_prefix(root).ok())
            .filter(|relative| !relative.as_os_str().is_empty())
            .unwrap_or(&found.project);
        item.name = format!("Build Folders: {}", relative.display());
        item.rule_id = format!("{}:{}", rule.id, normalize_for_match(&found.project));
        item.status = match found.idle_days {
            Some(days) if days < ACTIVE_PROJECT_DAYS => {
                format!("In use, changed {days} day(s) ago")
            }
            Some(days) => format!("Not changed for {days} days"),
            None => item.status,
        };
        Some(item)
    }

    /// Personal data: always Tier 2, never checked by default.
    fn opt_in_items(&self) -> Vec<ScanItem> {
        let limits = WalkLimits {
            cancel: Some(self.cancel),
            ..Default::default()
        };
        let mut targets = find_opt_in_targets(self.ctx, self.ignore_list, &self.blocklist, &limits);
        targets.retain(|t| self.scope.has_drive_of(&t.path));
        let (apps, workspaces): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|t| t.kind == OptInKind::WebViewProfile);

        let mut items: Vec<ScanItem> = apps
            .into_iter()
            .map(|target| {
                let id = format!("opt-in-webview:{}", normalize_for_match(&target.path));
                let name = format!("Reset App Data: {}", target.label);
                let notes = "Deletes the logins, cookies, settings, and cache of the web view in this app. You will be signed out.";
                let summary = "Signs you out of this app and removes its saved data.";
                opt_in_item(id, name, notes, summary, Vec::new(), vec![target])
            })
            .collect();
        if !workspaces.is_empty() {
            let code = vec!["Code.exe".to_string(), "Code - Insiders.exe".to_string()];
            let mut item = opt_in_item(
                "opt-in-vscode-workspaces".to_string(),
                format!("Old VS Code Workspaces ({} missing)", workspaces.len()),
                "Deletes the workspace state and chat history of projects whose folder no longer exists.",
                "Chats and settings of projects that no longer exist.",
                code,
                workspaces,
            );
            item.running_processes = running_hits(&item.process_check, &self.running);
            items.push(item);
        }
        items
    }

    fn empty_item(&self, rule: &Rule, excludes: Vec<String>) -> ScanItem {
        ScanItem {
            rule_id: rule.id.clone(),
            name: rule.name.clone(),
            tier: rule.tier,
            category: rule.category.clone(),
            resolver: rule.resolver,
            paths: Vec::new(),
            excludes,
            bytes: 0,
            files: 0,
            dirs: 0,
            requires_admin: rule.requires_admin,
            process_check: rule.process_check.clone(),
            service_hook: rule.service_hook.clone(),
            running_processes: running_hits(&rule.process_check, &self.running),
            read_only: false,
            checked_default: false,
            status: String::new(),
            notes: rule.notes.clone(),
            summary: rule.plain_summary(),
            recycle: false,
            skipped_blocked: 0,
            delete_root_dirs: rule.resolver != ResolverKind::GlobPath,
            path_bytes: Vec::new(),
            linked_bytes: 0,
            shared_bytes: 0,
            min_age_hours: rule.min_age_hours,
            too_new_bytes: 0,
            too_new_files: 0,
            opt_in: None,
            opt_in_labels: Vec::new(),
            whole: None,
        }
    }

    fn measured_item(&self, mut item: ScanItem, rule: &Rule, paths: Vec<PathBuf>) -> ScanItem {
        item.excludes
            .extend(ignored_inside(&paths, self.ignore_list));
        item.excludes.extend(self.claimed_inside(rule, &paths));
        let limits = WalkLimits {
            cancel: Some(self.cancel),
            newer_than: WalkLimits::min_age_cutoff(item.min_age_hours),
            count_links: rule.counts_links(),
            ..Default::default()
        };
        let measured = measure_targets(&paths, &item.excludes, &self.blocklist, &limits);
        let total = measured.total;
        item.path_bytes = measured.path_bytes;
        item.linked_bytes = measured.linked_bytes;
        item.shared_bytes = measured.shared_bytes;
        item.paths = paths;
        item.bytes = total.bytes.saturating_sub(item.linked_bytes);
        item.files = total.files;
        item.dirs = total.dirs;
        item.skipped_blocked = total.skipped_blocked;
        item.too_new_bytes = total.too_new_bytes;
        item.too_new_files = total.too_new_files;
        self.finish_item(&mut item, rule);
        item
    }

    fn finish_item(&self, item: &mut ScanItem, rule: &Rule) {
        item.status = build_status(
            rule,
            self.ctx.is_elevated,
            &item.running_processes,
            item.bytes,
        );
        if item.bytes == 0 && item.too_new_files > 0 && item.status == "Empty" {
            item.status = "Too new".to_string();
        }
        item.checked_default = rule.tier == 1
            && !rule.requires_admin
            && item.running_processes.is_empty()
            && (item.bytes > 0 || item.files > 0);
    }
}

pub(crate) struct Measured {
    pub path_bytes: Vec<u64>,
    pub linked_bytes: u64,
    pub shared_bytes: u64,
    pub total: ScanStats,
}

pub(crate) fn measure_targets(
    paths: &[PathBuf],
    excludes: &[String],
    blocklist: &HardBlocklist,
    limits: &WalkLimits,
) -> Measured {
    let stats: Vec<ScanStats> = paths
        .par_iter()
        .map(|p| measure_path_with(p, excludes, blocklist, limits))
        .collect();
    let mut path_bytes: Vec<u64> = stats.iter().map(|s| s.bytes).collect();
    let links = stats.iter().map(|s| s.linked.as_slice());
    let (linked_bytes, shared_bytes) = remove_linked(&mut path_bytes, links);
    let mut total = ScanStats::default();
    stats.into_iter().for_each(|s| total.merge(s));
    Measured {
        path_bytes,
        linked_bytes,
        shared_bytes,
        total,
    }
}

/// Keeps each file with several hard links only once in `path_bytes`, and only if all of its links
/// are in these paths. Returns the removed bytes, and the part of them that stays on the disk.
fn remove_linked<'a>(
    path_bytes: &mut [u64],
    links: impl Iterator<Item = &'a [LinkedFile]>,
) -> (u64, u64) {
    let mut seen: HashMap<(u32, u64), (u32, usize, &LinkedFile)> = HashMap::new();
    let mut removed = 0;
    for (index, files) in links.enumerate() {
        for file in files {
            path_bytes[index] = path_bytes[index].saturating_sub(file.bytes);
            removed += file.bytes;
            let entry = seen.entry(file.id).or_insert((0, index, file));
            entry.0 += 1;
        }
    }
    let mut shared = 0;
    for (count, index, file) in seen.into_values() {
        if count >= file.links {
            path_bytes[index] += file.bytes;
            removed -= file.bytes;
        } else {
            shared += file.bytes;
        }
    }
    (removed, shared)
}

fn opt_in_item(
    rule_id: String,
    name: String,
    notes: &str,
    summary: &str,
    process_check: Vec<String>,
    targets: Vec<OptInTarget>,
) -> ScanItem {
    let sum = |value: fn(&ScanStats) -> u64| targets.iter().map(|t| value(&t.stats)).sum();
    ScanItem {
        rule_id,
        name,
        tier: 2,
        category: "Personal".to_string(),
        resolver: ResolverKind::GlobPath,
        excludes: Vec::new(),
        bytes: sum(|s| s.bytes),
        files: sum(|s| s.files),
        dirs: sum(|s| s.dirs),
        requires_admin: false,
        process_check,
        service_hook: Vec::new(),
        running_processes: Vec::new(),
        read_only: false,
        checked_default: false,
        status: "PERSONAL DATA".to_string(),
        notes: notes.to_string(),
        summary: summary.to_string(),
        recycle: false,
        skipped_blocked: 0,
        delete_root_dirs: true,
        path_bytes: targets.iter().map(|t| t.stats.bytes).collect(),
        linked_bytes: 0,
        shared_bytes: 0,
        min_age_hours: 0,
        too_new_bytes: 0,
        too_new_files: 0,
        opt_in: targets.first().map(|t| t.kind),
        opt_in_labels: targets.iter().map(|t| t.label.clone()).collect(),
        whole: None,
        paths: targets.into_iter().map(|t| t.path).collect(),
    }
}

/// The names in `process_check` that are in the set of running processes.
pub fn running_hits(process_check: &[String], running: &HashSet<String>) -> Vec<String> {
    process_check
        .iter()
        .filter(|p| running.contains(&p.to_ascii_lowercase()))
        .cloned()
        .collect()
}

pub fn scan_all(
    ctx: &UserContext,
    rules: &[Rule],
    ignore_list: &HashSet<String>,
    on_progress: impl FnMut(usize, usize, &str),
) -> ScanReport {
    scan_all_with(
        ctx,
        rules,
        ignore_list,
        &AtomicBool::new(false),
        on_progress,
    )
}

/// Finds and measures what one rule matches, also if it is off. Reads only. `rules` are all rules,
/// because a more exact rule can own a part of the folders.
pub fn test_rule(
    ctx: &UserContext,
    rule: &Rule,
    rules: &[Rule],
    ignore_list: &HashSet<String>,
    cancel: &AtomicBool,
) -> Result<Vec<ScanItem>, String> {
    let env = ScanEnv {
        ctx,
        ignore_list,
        blocklist: HardBlocklist::from_context(ctx),
        running: list_running_processes(),
        cancel,
        claims: claims(ctx, rules),
        scope: &Scope::default(),
    };
    let rule = Rule {
        enabled: true,
        ..rule.clone()
    };
    let outcome = with_disk_threads(|| match rule.resolver {
        ResolverKind::SignatureDiscovery => env.discover(&rule, &mut ignore_list.clone()),
        _ => env.evaluate(&rule),
    });
    match outcome.warning {
        Some(warning) if outcome.items.is_empty() => Err(warning),
        _ => Ok(outcome.items),
    }
}

/// Scans the rules in parallel. `on_progress` gets the number of finished rules.
pub fn scan_all_with(
    ctx: &UserContext,
    rules: &[Rule],
    ignore_list: &HashSet<String>,
    cancel: &AtomicBool,
    on_progress: impl FnMut(usize, usize, &str),
) -> ScanReport {
    let scope = Scope::default();
    scan_scoped(ctx, rules, ignore_list, &scope, cancel, on_progress)
}

/// Like [`scan_all_with`], but looks only at the drives, distros, and Docker of `scope`.
pub fn scan_scoped(
    ctx: &UserContext,
    rules: &[Rule],
    ignore_list: &HashSet<String>,
    scope: &Scope,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> ScanReport {
    let start = Instant::now();
    let env = ScanEnv {
        ctx,
        ignore_list,
        blocklist: HardBlocklist::from_context(ctx),
        running: list_running_processes(),
        cancel,
        claims: claims(ctx, rules),
        scope,
    };
    let project_rule = merge_project_rules(rules);
    let (discovery_rules, path_rules): (Vec<&Rule>, Vec<&Rule>) = rules
        .iter()
        .filter(|r| r.resolver != ResolverKind::ProjectBuilds)
        .chain(&project_rule)
        .filter(|r| r.enabled || r.resolver != ResolverKind::SignatureDiscovery)
        .partition(|r| r.resolver == ResolverKind::SignatureDiscovery);
    const PERSONAL_DATA_STEP: &str = "Personal app data (opt-in)";
    let linux_steps = scope.distros.len() + usize::from(scope.docker);
    let total = discovery_rules.len() + path_rules.len() + 1 + linux_steps;
    let mut done = 0;

    let (sender, finished) = mpsc::channel::<String>();
    let (mut outcomes, personal, linux) = thread::scope(|scope| {
        let env = &env;
        // One after the other: all distros share one virtual machine and one disk.
        let linux_sender = sender.clone();
        let linux =
            scope.spawn(move || scan_linux(env.scope, env.ignore_list, cancel, &linux_sender));
        let personal_sender = sender.clone();
        let personal = scope.spawn(move || {
            let items = with_disk_threads(|| env.opt_in_items());
            let _ = personal_sender.send(PERSONAL_DATA_STEP.to_string());
            items
        });
        let worker = scope.spawn(move || {
            let evaluate = |sender: &mut mpsc::Sender<String>, rule: &&Rule| {
                let outcome = if cancel.load(Ordering::Relaxed) {
                    RuleOutcome::default()
                } else {
                    env.evaluate(rule)
                };
                let _ = sender.send(rule.name.clone());
                outcome
            };
            with_disk_threads(|| {
                path_rules
                    .par_iter()
                    .map_with(sender, evaluate)
                    .collect::<Vec<_>>()
            })
        });
        for name in finished {
            done += 1;
            on_progress(done, total, &name);
        }
        (
            worker
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            personal
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            linux
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        )
    });

    let mut covered_paths: HashSet<String> = ignore_list.clone();
    for outcome in &mut outcomes {
        covered_paths.extend(outcome.covered.drain(..));
    }
    for rule in discovery_rules {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        on_progress(done, total, &rule.name);
        outcomes.push(with_disk_threads(|| env.discover(rule, &mut covered_paths)));
        done += 1;
        on_progress(done, total, &rule.name);
    }

    outcomes.push(RuleOutcome {
        items: personal,
        ..Default::default()
    });
    outcomes.extend(linux);

    let mut report = ScanReport {
        items: Vec::new(),
        wsl_reports: Vec::new(),
        covered_paths,
        elapsed_ms: 0,
        is_elevated: ctx.is_elevated,
        profile_name: ctx.profile_display_name(),
        warnings: Vec::new(),
        canceled: cancel.load(Ordering::Relaxed),
    };
    for outcome in outcomes {
        report.items.extend(outcome.items);
        report.wsl_reports.extend(outcome.wsl_reports);
        report.warnings.extend(outcome.warning);
    }
    report.elapsed_ms = start.elapsed().as_millis() as u64;
    report
}

fn scan_linux(
    scope: &Scope,
    ignore_list: &HashSet<String>,
    cancel: &AtomicBool,
    done: &mpsc::Sender<String>,
) -> Vec<RuleOutcome> {
    let runner = RealRunner {
        cancel: Some(cancel),
    };
    let distros = scope.distros.iter().map(|name| Some(name.as_str()));
    let docker = scope.docker.then_some(None);
    distros
        .chain(docker)
        .map(|distro| {
            let name = distro.map_or_else(|| "Docker".to_string(), |d| format!("{d} (WSL)"));
            let found = match distro {
                _ if cancel.load(Ordering::Relaxed) => Ok(Vec::new()),
                Some(distro) => linux::scan_distro(&runner, distro),
                None => linux::scan_docker(&runner),
            };
            let outcome = match found {
                Ok(mut items) => {
                    for item in &mut items {
                        apply_ignore_list(item, ignore_list);
                    }
                    items.retain(|i| !i.paths.is_empty());
                    RuleOutcome {
                        items,
                        ..Default::default()
                    }
                }
                Err(e) => RuleOutcome {
                    warning: Some(if distro.is_none() {
                        "Docker was not scanned. Start Docker Desktop and scan again.".to_string()
                    } else {
                        format!("{name} was not scanned: {e}")
                    }),
                    ..Default::default()
                },
            };
            let _ = done.send(name);
            outcome
        })
        .collect()
}

fn build_status(rule: &Rule, is_elevated: bool, running_hits: &[String], bytes: u64) -> String {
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

/// Sends each item that needs a review to the Recycle Bin, so that the user can undo it. `room` is
/// the free space of the bin on a drive. Returns the positions of the items without enough space:
/// they stay unmarked, and only the user can decide to delete them permanently.
pub fn plan_recycling(items: &mut [ScanItem], room: impl Fn(char) -> u64) -> Vec<usize> {
    let mut review: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].tier != 1 && items[i].resolver != ResolverKind::Linux)
        .collect();
    // Personal data has no other copy, so it goes first. Then as many items as possible.
    review.sort_by_key(|&i| (items[i].opt_in.is_none(), items[i].bytes));
    let mut left: HashMap<char, u64> = HashMap::new();
    let mut too_large = Vec::new();
    for index in review {
        let needed = split_by_drive(&items[index].paths, &items[index].path_bytes);
        for (letter, _) in &needed {
            left.entry(*letter).or_insert_with(|| room(*letter));
        }
        let fits = !needed.is_empty() && needed.iter().all(|(l, bytes)| *bytes < left[l]);
        if fits {
            for (letter, bytes) in needed {
                *left.entry(letter).or_default() -= bytes;
            }
        } else {
            too_large.push(index);
        }
        items[index].recycle = fits;
    }
    too_large.sort_unstable();
    too_large
}

/// Bytes per drive. `path_bytes` holds the measured size of each path.
pub fn split_by_drive(paths: &[PathBuf], path_bytes: &[u64]) -> Vec<(char, u64)> {
    let mut split: Vec<(char, u64)> = Vec::new();
    for (path, &bytes) in paths.iter().zip(path_bytes) {
        let Some(letter) = drive_letter(path) else {
            continue;
        };
        match split.iter_mut().find(|(l, _)| *l == letter) {
            Some((_, total)) => *total = total.saturating_add(bytes),
            None => split.push((letter, bytes)),
        }
    }
    split
}

pub fn drive_letter(path: &Path) -> Option<char> {
    let plain = strip_extended_prefix(path);
    let text = plain.to_string_lossy();
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase())
        }
        _ => None,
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
    on_progress: impl FnMut(usize, usize, &str),
) -> CleanupReport {
    clean_selected_with(
        ctx,
        items,
        selected_ids,
        dry_run,
        allow_wsl_opt_in,
        service_ctrl,
        log_dir,
        &WindowsBins,
        &AtomicBool::new(false),
        on_progress,
    )
}

/// Like [`clean_selected`], but stops soon after `cancel` is set. Paused services are restarted and
/// the log is written in that case too.
#[allow(clippy::too_many_arguments)]
pub fn clean_selected_with<C: ServiceController>(
    ctx: &UserContext,
    items: &[ScanItem],
    selected_ids: &HashSet<String>,
    dry_run: bool,
    allow_wsl_opt_in: bool,
    service_ctrl: &C,
    log_dir: Option<&Path>,
    bins: &dyn Bins,
    cancel: &AtomicBool,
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

    let trash = (!dry_run && selected.iter().any(|item| item.recycle)).then(|| bins.open());
    let total = selected.len();
    let mut results = Vec::new();
    let mut total_bytes_freed = 0u64;
    let mut total_files_deleted = 0u64;
    let mut total_dirs_deleted = 0u64;
    let mut total_skipped_locked = 0u64;
    let mut total_skipped_blocked = 0u64;
    let mut total_bytes_recycled = 0u64;
    let mut total_files_recycled = 0u64;

    for (idx, item) in selected.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        on_progress(idx, total, &item.name);

        if item.read_only {
            continue;
        }
        if item.resolver == ResolverKind::WslReport && !allow_wsl_opt_in {
            continue;
        }

        let mut agg = DeleteStats::default();
        // Linux and Docker have their own commands.
        let paths: &[PathBuf] = if item.resolver == ResolverKind::Linux {
            if dry_run {
                agg.bytes_freed = item.bytes;
            } else {
                match linux::clean_item(&RealRunner { cancel: None }, item) {
                    Ok(freed) => agg.bytes_freed = freed,
                    Err(e) => agg.push_error(e),
                }
            }
            &[]
        } else {
            &item.paths
        };
        let trash: Option<&dyn Trash> = match &trash {
            Some(Ok(bin)) if item.recycle => Some(bin.as_ref()),
            _ => None,
        };

        // Acquire service guard only when performing real deletion on a rule with service hooks.
        let mut guard = if !dry_run && !item.service_hook.is_empty() {
            Some(ServiceGuard::acquire(service_ctrl, &item.service_hook))
        } else {
            None
        };

        let limits = WalkLimits {
            cancel: Some(cancel),
            newer_than: WalkLimits::min_age_cutoff(item.min_age_hours),
            ..Default::default()
        };
        if item.recycle && !dry_run && trash.is_none() {
            agg.push_error("Kept: the Recycle Bin is not available".to_string());
        // A service that still runs would write to the folder during the deletion.
        } else if guard.as_ref().is_none_or(|g| g.errors.is_empty()) {
            for p in paths {
                if let Some(kind) = item.opt_in {
                    // A folder that was started is finished, so stop only between folders.
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    agg.merge(delete_opt_in(
                        kind,
                        p,
                        &item.excludes,
                        ctx,
                        &blocklist,
                        dry_run,
                        trash,
                    ));
                    continue;
                }
                if let Some(trash) = trash {
                    agg.merge(recycle_path_with(
                        p,
                        item.delete_root_dirs,
                        &item.excludes,
                        &blocklist,
                        trash,
                        &limits,
                    ));
                    continue;
                }
                agg.merge(delete_path_with(
                    p,
                    item.delete_root_dirs,
                    &item.excludes,
                    &blocklist,
                    dry_run,
                    &limits,
                ));
            }
        } else {
            agg.push_error("Skipped: a service could not be paused".to_string());
        }

        // Explicitly restore services on both success and error paths (`panic = "abort"` safe).
        if let Some(ref mut g) = guard {
            g.restore();
            for e in &g.errors {
                if agg.errors.len() < MAX_ERROR_SAMPLES {
                    agg.push_error(format!("Service hook: {e}"));
                }
            }
        }
        drop(guard);
        if dry_run {
            agg.bytes_freed = agg.bytes_freed.saturating_sub(item.linked_bytes);
        }
        if item.recycle && dry_run {
            agg.bytes_recycled = std::mem::take(&mut agg.bytes_freed);
            agg.files_recycled = std::mem::take(&mut agg.files_deleted);
        } else {
            agg.bytes_recycled = agg.bytes_recycled.saturating_sub(item.linked_bytes);
        }

        total_bytes_recycled = total_bytes_recycled.saturating_add(agg.bytes_recycled);
        total_files_recycled = total_files_recycled.saturating_add(agg.files_recycled);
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
            bytes_recycled: agg.bytes_recycled,
            files_recycled: agg.files_recycled,
            recycled: agg.recycled,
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
        canceled: cancel.load(Ordering::Relaxed),
        total_bytes_recycled,
        total_files_recycled,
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
