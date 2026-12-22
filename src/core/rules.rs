use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::blocklist::has_parent_traversal;
use crate::core::context::UserContext;
use crate::core::diagnostics::audit_rules_toml;
use crate::core::fs_win32::{get_attributes, is_reparse_point, read_dir_win32};
use crate::core::projects::PROJECT_RULE_ID;

/// External rule override file, next to `wgd.exe` or in the state directory.
pub const EXTERNAL_RULES_FILE: &str = "wgd-rules.toml";

pub const EMBEDDED_RULES_TOML: &str = include_str!("../../rules/default_rules.toml");

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResolverKind {
    #[default]
    GlobPath,
    KeepNewest,
    SignatureDiscovery,
    WslReport,
    /// `targets` are folders to search for projects with rebuildable build folders.
    ProjectBuilds,
}

/// Adds the search folders that the user chose in the app to the embedded project rule.
pub fn add_project_folders(rules: &mut [Rule], folders: &[PathBuf]) {
    if let Some(rule) = rules
        .iter_mut()
        .find(|r| r.id == PROJECT_RULE_ID && r.resolver == ResolverKind::ProjectBuilds)
    {
        rule.targets
            .extend(folders.iter().map(|f| escape_env(&f.display().to_string())));
    }
}

/// Unknown fields are an error: a typo such as `excludes` would otherwise silently remove a
/// protection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default = "default_tier")]
    pub tier: u8,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub requires_admin: bool,
    #[serde(default)]
    pub process_check: Vec<String>,
    #[serde(default)]
    pub service_hook: Vec<String>,
    #[serde(default)]
    pub resolver: ResolverKind,
    /// One short sentence for people without technical knowledge. The list shows it.
    #[serde(default)]
    pub summary: String,
    /// All details.
    #[serde(default)]
    pub notes: String,
    /// Keep files and folders that were created or modified in the last hours.
    #[serde(default)]
    pub min_age_hours: u32,
    /// The files can be hard links that a project uses too. The scan then counts only the space
    /// that a cleanup returns, which needs more time.
    #[serde(default)]
    pub shared_files: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Rule {
    pub fn counts_links(&self) -> bool {
        self.shared_files || self.resolver == ResolverKind::ProjectBuilds
    }

    /// Rule packs of other people often have only notes.
    pub fn plain_summary(&self) -> String {
        if !self.summary.is_empty() {
            return self.summary.clone();
        }
        let end = self.notes.find(". ").map_or(self.notes.len(), |i| i + 1);
        self.notes[..end].to_string()
    }
}

fn default_tier() -> u8 {
    2
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default)]
    rules: Vec<Rule>,
}

/// Loads the embedded default rule bank and optionally merges external `wgd-rules.toml`
/// from `exe_dir` by rule `id` (override matching `id`, append new `id`, disable via `enabled = false`).
/// External rules can never bypass the Hard Blocklist.
pub fn load_rules(exe_dir: Option<&Path>) -> Result<Vec<Rule>, String> {
    let mut rules = parse_rules_toml(EMBEDDED_RULES_TOML)?;

    if let Some(dir) = exe_dir {
        let override_path = dir.join(EXTERNAL_RULES_FILE);
        if override_path.is_file() {
            let content = std::fs::read_to_string(&override_path)
                .map_err(|e| format!("Failed to read {}: {e}", override_path.display()))?;
            let overrides = parse_rules_toml(&content)?;
            merge_rules(&mut rules, overrides);
        }
    }

    rules.retain(|r| r.enabled);
    Ok(rules)
}

/// Like [`load_rules`], then applies `wgd-rules.toml` from `state_dir` when that is another folder.
/// An imported rule pack is stored there if the folder of `wgd.exe` is not writable.
pub fn load_rules_layered(exe_dir: Option<&Path>, state_dir: &Path) -> Result<Vec<Rule>, String> {
    let mut rules = load_rules_layered_all(exe_dir, state_dir)?;
    rules.retain(|r| r.enabled);
    Ok(rules)
}

/// Loads embedded + external rules from `exe_dir` and `state_dir`, keeping disabled rules
/// (`enabled = false`) so `scan_all` can add their targets to `covered_paths` and prevent
/// Signature Discovery or Large Folder Radar from re-flagging explicitly disabled rules.
pub fn load_rules_layered_all(
    exe_dir: Option<&Path>,
    state_dir: &Path,
) -> Result<Vec<Rule>, String> {
    let mut rules = parse_rules_toml(EMBEDDED_RULES_TOML)?;

    if let Some(dir) = exe_dir {
        let override_path = dir.join(EXTERNAL_RULES_FILE);
        if override_path.is_file() {
            let content = std::fs::read_to_string(&override_path)
                .map_err(|e| format!("Failed to read {}: {e}", override_path.display()))?;
            merge_rules(&mut rules, parse_rules_toml(&content)?);
        }
    }

    let path = state_dir.join(EXTERNAL_RULES_FILE);
    if exe_dir != Some(state_dir) && path.is_file() {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        merge_rules(&mut rules, parse_rules_toml(&content)?);
    }

    Ok(rules)
}

/// Merges `pack` into `dir\wgd-rules.toml` by rule `id` and returns the written path.
///
/// Refuses the pack if it is empty or if the Hard Blocklist audit finds a blocked target.
/// An existing file is kept as `wgd-rules.toml.bak`, because rewriting it drops user comments.
pub fn install_rule_pack(dir: &Path, pack: &str, ctx: &UserContext) -> Result<PathBuf, String> {
    let audit = audit_rules_toml(pack, ctx)?;
    if !audit.blocked_targets.is_empty() {
        return Err(format!(
            "Rule pack refused: {} target(s) are hard-blocked",
            audit.blocked_targets.len()
        ));
    }
    if audit.total_rules == 0 {
        return Err("Rule pack contains no rules".to_string());
    }

    std::fs::create_dir_all(dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let path = dir.join(EXTERNAL_RULES_FILE);
    let mut rules = Vec::new();
    if path.is_file() {
        let existing = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        rules = parse_rules_toml(&existing)
            .map_err(|e| format!("Existing {} is not valid: {e}", path.display()))?;
        let backup = dir.join(format!("{EXTERNAL_RULES_FILE}.bak"));
        std::fs::copy(&path, &backup)
            .map_err(|e| format!("Failed to back up {}: {e}", path.display()))?;
    }
    merge_rules(&mut rules, parse_rules_toml(pack)?);

    let merged = rule_pack_toml(rules)?;
    let temp = dir.join(format!("{EXTERNAL_RULES_FILE}.tmp"));
    std::fs::write(&temp, merged)
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(path)
}

pub fn parse_rules_toml(toml_str: &str) -> Result<Vec<Rule>, String> {
    let parsed: RuleFile =
        toml::from_str(toml_str).map_err(|e| format!("Invalid rule TOML: {e}"))?;
    Ok(parsed.rules)
}

pub fn merge_rules(base: &mut Vec<Rule>, overrides: Vec<Rule>) {
    for ov in overrides {
        if let Some(existing) = base.iter_mut().find(|r| r.id == ov.id) {
            *existing = ov;
        } else {
            base.push(ov);
        }
    }
}

pub fn rule_pack_toml(rules: Vec<Rule>) -> Result<String, String> {
    toml::to_string_pretty(&RuleFile { rules })
        .map_err(|e| format!("Failed to serialize rules: {e}"))
}

/// Writes a real path as a rule target. Folder names can contain `%`.
pub fn escape_env(path: &str) -> String {
    path.replace('%', "%%")
}

/// Expands `%VAR%` placeholders using `UserContext`. Returns `None` if a variable is unknown.
pub fn expand_env(template: &str, ctx: &UserContext) -> Option<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            out.push('%');
            out.push_str(after_start);
            return Some(out);
        };
        let var_name = &after_start[..end];
        if var_name.is_empty() {
            out.push('%');
            rest = &after_start[1..];
            continue;
        }
        let val = ctx.lookup_env(var_name)?;
        out.push_str(&val.to_string_lossy());
        rest = &after_start[end + 1..];
    }

    out.push_str(rest);
    Some(out)
}

/// Case-insensitive wildcard matcher supporting `*` (any sequence of chars) and `?` (single char).
pub fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let t: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

/// Expands one `exclude` pattern to an absolute path that can still contain wildcards.
/// An exclude that protects nothing must be reported, not ignored.
pub fn expand_exclude(pattern: &str, ctx: &UserContext) -> Result<String, String> {
    let expanded = expand_env(pattern, ctx)
        .ok_or_else(|| format!("exclude '{pattern}' has an unknown environment variable"))?
        .replace('/', "\\");
    if has_parent_traversal(&expanded) || !Path::new(&expanded).is_absolute() {
        return Err(format!("exclude '{pattern}' is not an absolute path"));
    }
    Ok(expanded)
}

/// Expands `%ENV%` placeholders and `*` / `?` wildcard segments to existing filesystem paths.
/// Refuses relative paths and `..` traversal segments, and never descends through intermediate
/// reparse points (junctions or symlinks) during wildcard expansion.
pub fn expand_env_and_globs(pattern: &str, ctx: &UserContext) -> Vec<PathBuf> {
    let Some(expanded) = expand_env(pattern, ctx) else {
        return Vec::new();
    };
    let normalized = expanded.replace('/', "\\");
    if normalized.is_empty() || has_parent_traversal(&normalized) {
        return Vec::new();
    }
    if !Path::new(&normalized).is_absolute() {
        return Vec::new();
    }

    // Fast path: no wildcards.
    if !normalized.contains('*') && !normalized.contains('?') {
        let p = PathBuf::from(&normalized);
        return if get_attributes(&p).is_some() {
            vec![p]
        } else {
            Vec::new()
        };
    }

    // Split root prefix (`C:\` or `\\server\share\`) and remaining segments.
    let (root, rest) = split_windows_root(&normalized);
    let segments: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Vec::new();
    }

    let mut current = vec![PathBuf::from(root)];
    let mut saw_glob = false;
    for (idx, seg) in segments.iter().enumerate() {
        let is_final = idx + 1 == segments.len();
        let has_glob = seg.contains('*') || seg.contains('?');
        saw_glob |= has_glob;
        let mut next = Vec::new();

        for base in current {
            if has_glob {
                if let Ok(entries) = read_dir_win32(&base) {
                    for entry in entries {
                        if !is_final && entry.is_reparse {
                            // Never cross a junction/symlink into another directory tree.
                            continue;
                        }
                        if wildcard_match_ci(seg, &entry.name) {
                            next.push(entry.path);
                        }
                    }
                }
            } else {
                let candidate = base.join(seg);
                if let Some(attrs) = get_attributes(&candidate) {
                    if saw_glob && !is_final && is_reparse_point(attrs) {
                        continue;
                    }
                    next.push(candidate);
                }
            }
        }

        if next.is_empty() {
            return Vec::new();
        }
        current = next;
    }

    current
}

fn split_windows_root(path: &str) -> (String, &str) {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        (path[..3].to_string(), &path[3..])
    } else if let Some(rest) = path.strip_prefix(r"\\") {
        let mut parts = rest.splitn(3, '\\');
        let server = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");
        (format!(r"\\{server}\{share}\"), tail)
    } else {
        (String::new(), path)
    }
}
