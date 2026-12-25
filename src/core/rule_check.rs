//! Checks a rule while the user edits it. The texts are for people, and each one names the field that
//! it belongs to. The Hard Blocklist has the last word again in each scan and cleanup.

use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::{check_target, TargetCheck};
use crate::core::fs_win32::{blocked_reason, get_attributes};
use crate::core::personal_rule::{inspect_folder, FolderContent};
use crate::core::rules::{
    expand_env, expand_env_and_globs, expand_exclude, wildcard_match_ci, ResolverKind, Rule,
};
use crate::core::system::is_allowed_service_hook;

/// Shorter limits can hit files that are still in use.
pub const SAFE_TEMP_HOURS: u32 = 24;
/// Ten years. A larger number is a mistake.
pub const MAX_AGE_HOURS: u32 = 10 * 365 * 24;

/// `72` is "3 days".
pub fn plain_age(hours: u32) -> String {
    match hours {
        1 => "1 hour".to_string(),
        h if h > 24 && h % 24 == 0 => format!("{} days", h / 24),
        h => format!("{h} hours"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Targets,
    Keep,
    Age,
    Tier,
    Programs,
    Services,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Information that can change what the user wants.
    Warning,
    /// The rule cannot be saved like this.
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub field: Field,
    pub level: Level,
    pub text: String,
}

fn error(field: Field, text: impl Into<String>) -> Finding {
    Finding {
        field,
        level: Level::Error,
        text: text.into(),
    }
}

fn warning(field: Field, text: impl Into<String>) -> Finding {
    Finding {
        level: Level::Warning,
        ..error(field, text)
    }
}

/// Everything that needs no look into the folders.
pub fn check_rule(rule: &Rule, ctx: &UserContext) -> Vec<Finding> {
    let blocklist = HardBlocklist::from_context(ctx);
    let mut found = Vec::new();
    if rule.name.trim().is_empty() {
        found.push(error(Field::Name, "Give the rule a name."));
    }
    if rule.targets.is_empty() {
        found.push(error(Field::Targets, "Add at least one folder."));
    }
    let mut accepted = 0;
    for target in &rule.targets {
        // These disks are only measured, never deleted.
        if rule.resolver == ResolverKind::WslReport {
            accepted += 1;
            continue;
        }
        match check_target(target, rule.resolver, ctx, &blocklist) {
            TargetCheck::Accepted(_) => accepted += 1,
            TargetCheck::UnknownVariable => found.push(warning(
                Field::Targets,
                format!(
                    "This PC does not know the name between the % signs, so wgd skips {target}"
                ),
            )),
            TargetCheck::Blocked { reason, .. } => found.push(error(
                Field::Targets,
                format!("wgd never cleans {target}: {reason}"),
            )),
        }
    }
    if accepted == 0 && !rule.targets.is_empty() && found.iter().all(|f| f.level < Level::Error) {
        found.push(error(
            Field::Targets,
            "wgd can use none of these folders on this PC.",
        ));
    }
    found.extend(check_keep(&rule.exclude, &rule.targets, ctx));
    found.extend(check_age(rule, ctx));
    if rule.tier == 1 {
        found.push(warning(
            Field::Tier,
            "Safe items are deleted at once. They do not go to the Recycle Bin, and you cannot undo it.",
        ));
    } else if rule.tier != 2 {
        found.push(warning(
            Field::Tier,
            "This rule has an unknown safety level. wgd handles it as one to review.",
        ));
    }
    if let Some(name) = rule.process_check.iter().find(|name| !name.contains('.')) {
        found.push(warning(
            Field::Programs,
            format!("Write the name of the program file, for example {name}.exe"),
        ));
    }
    if let Some(name) = rule
        .service_hook
        .iter()
        .find(|s| !is_allowed_service_hook(s))
    {
        found.push(error(
            Field::Services,
            format!("wgd may not pause {name}. Only wuauserv, bits, and dosvc are possible."),
        ));
    }
    found
}

/// Checks the paths to keep. One that protects nothing would be a dangerous surprise.
pub fn check_keep(keep: &[String], targets: &[String], ctx: &UserContext) -> Vec<Finding> {
    let targets: Vec<String> = targets
        .iter()
        .filter_map(|t| expand_env(t, ctx))
        .map(|t| normalize_for_match(Path::new(&t)))
        .collect();
    keep.iter()
        .filter_map(|path| {
            let expanded = match expand_exclude(path, ctx) {
                Ok(expanded) => normalize_for_match(Path::new(&expanded)),
                Err(_) => {
                    return Some(error(
                        Field::Keep,
                        format!("{path} is not a full path, for example C:\\Folder\\Keep"),
                    ))
                }
            };
            let touches = targets.iter().any(|t| overlap(t, &expanded));
            (!touches).then(|| {
                let text =
                    format!("{path} is not inside a folder of this rule, so it changes nothing.");
                warning(Field::Keep, text)
            })
        })
        .collect()
}

/// `true` if one path is inside of the other. Both can have wildcards.
fn overlap(a: &str, b: &str) -> bool {
    let mut parts = a.split('\\').zip(b.split('\\'));
    parts.all(|(a, b)| {
        let both = a.contains(['*', '?']) && b.contains(['*', '?']);
        both || wildcard_match_ci(a, b) || wildcard_match_ci(b, a)
    })
}

pub fn check_age(rule: &Rule, ctx: &UserContext) -> Option<Finding> {
    if rule.min_age_hours > MAX_AGE_HOURS {
        let text = format!("Use a number up to {MAX_AGE_HOURS} hours.");
        return Some(error(Field::Age, text));
    }
    let risky = rule.min_age_hours < SAFE_TEMP_HOURS
        && rule.resolver != ResolverKind::WslReport
        && rule.targets.iter().any(|t| is_temp_folder(t, ctx));
    risky.then(|| {
        warning(
            Field::Age,
            "This is a temporary folder. Below 24 hours, running installers and agent sessions can still need the files.",
        )
    })
}

fn is_temp_folder(target: &str, ctx: &UserContext) -> bool {
    let Some(expanded) = expand_env(target, ctx) else {
        return false;
    };
    let norm = normalize_for_match(Path::new(&expanded));
    let known = ["TEMP", "TMP"].iter().any(|name| {
        ctx.lookup_env(name)
            .map(|temp| normalize_for_match(Path::new(&temp)))
            .is_some_and(|temp| {
                norm.strip_prefix(temp.as_str())
                    .is_some_and(|r| r.is_empty() || r.starts_with('\\'))
            })
    });
    // Only names below the profile count. The place of the profile says nothing about the folder.
    let profile = normalize_for_match(&ctx.user_profile);
    let below = norm.strip_prefix(profile.as_str()).unwrap_or(&norm);
    known
        || below
            .split('\\')
            .any(|part| part == "temp" || part == "tmp")
}

/// Looks into the folders of the rule. This can take the full `time_limit`.
pub fn check_content(rule: &Rule, ctx: &UserContext, time_limit: Duration) -> Vec<Finding> {
    let blocklist = HardBlocklist::from_context(ctx);
    let deadline = Instant::now() + time_limit;
    let mut found = Vec::new();
    let mut content = FolderContent::default();
    for target in &rule.targets {
        // `check_rule` explains the others.
        let check = check_target(target, rule.resolver, ctx, &blocklist);
        if !matches!(check, TargetCheck::Accepted(_)) || rule.resolver == ResolverKind::WslReport {
            continue;
        }
        let matches = expand_env_and_globs(target, ctx);
        if matches.is_empty() {
            let text = format!("Not found on this PC now: {target}");
            found.push(warning(Field::Targets, text));
        }
        for path in matches {
            let is_dir = get_attributes(&path).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0);
            if rule.resolver != ResolverKind::GlobPath {
                continue;
            }
            if let Some(reason) = blocked_reason(&blocklist, &path, is_dir) {
                let text = format!(
                    "{} stays, because it is protected: {reason}",
                    path.display()
                );
                found.push(warning(Field::Targets, text));
            } else if is_dir {
                let left = deadline.saturating_duration_since(Instant::now());
                content.add(inspect_folder(&path, left));
            }
        }
    }
    let warnings = content.warnings();
    if !warnings.is_empty() {
        let at_least = if content.partial { "at least " } else { "" };
        let text = format!(
            "This does not look like a cache. It holds {at_least}{}",
            warnings.join(", ")
        );
        found.push(warning(Field::Targets, text));
    }
    found
}
