//! Where rules come from, and how the app changes them.
//!
//! Three layers: the embedded rules, `wgd-rules.toml` with complete rules of the user, and
//! `wgd-overrides.toml` with small changes to embedded rules. A complete rule replaces an embedded
//! rule with the same `id`. A small change names only the changed fields, so that improvements of
//! the embedded rule still reach the user. It can only add folders to keep, never remove one.
//!
//! Every change reads the file again first. So a change that another program made in the meantime
//! stays, and a file that is not valid is never overwritten.

use std::hash::{Hash, Hasher};
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::blocklist::normalize_for_match;
use crate::core::context::UserContext;
use crate::core::diagnostics::audit_rules_toml;
use crate::core::rule_check::{self, Level};
use crate::core::rules::{
    expand_exclude, parse_rules_toml, rule_pack_toml, Rule, EMBEDDED_RULES_TOML,
    EXTERNAL_RULES_FILE,
};

/// Small changes to embedded rules. Complete rules are in [`EXTERNAL_RULES_FILE`].
pub const OVERRIDES_FILE: &str = "wgd-overrides.toml";

/// Changed fields of one embedded rule. `None` uses the value of the embedded rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleOverride {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_hours: Option<u32>,
    /// More paths to keep. They are added to `exclude` of the rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep: Vec<String>,
}

impl RuleOverride {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_string(),
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.enabled.is_none() && self.min_age_hours.is_none() && self.keep.is_empty()
    }

    pub fn apply(&self, rule: &mut Rule) {
        if let Some(enabled) = self.enabled {
            rule.enabled = enabled;
        }
        if let Some(hours) = self.min_age_hours {
            rule.min_age_hours = hours;
        }
        for path in &self.keep {
            if !rule.exclude.contains(path) {
                rule.exclude.push(path.clone());
            }
        }
    }

    /// Forgets what is the same in the embedded rule.
    fn simplify(&mut self, base: &Rule) {
        self.enabled = self.enabled.filter(|on| *on != base.enabled);
        self.min_age_hours = self.min_age_hours.filter(|h| *h != base.min_age_hours);
        self.keep.retain(|path| !base.exclude.contains(path));
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverrideFile {
    #[serde(default)]
    overrides: Vec<RuleOverride>,
}

pub fn parse_overrides_toml(text: &str) -> Result<Vec<RuleOverride>, String> {
    let file: OverrideFile = toml::from_str(text).map_err(|e| e.to_string())?;
    Ok(file.overrides)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Origin {
    /// `base` is the embedded rule without the changes of the user.
    BuiltIn {
        base: Box<Rule>,
        change: RuleOverride,
    },
    Own {
        /// The rule has the `id` of an embedded rule, which is not in use.
        replaces_built_in: bool,
    },
}

#[derive(Debug, Clone)]
pub struct RuleEntry {
    /// The rule as a scan uses it.
    pub rule: Rule,
    pub origin: Origin,
}

impl RuleEntry {
    pub fn is_own(&self) -> bool {
        matches!(self.origin, Origin::Own { .. })
    }

    pub fn is_changed(&self) -> bool {
        matches!(&self.origin, Origin::BuiltIn { change, .. } if !change.is_empty())
    }
}

#[derive(Debug)]
pub enum StoreError {
    /// The rule in the file is not the one that the editor opened.
    Changed,
    Failed(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed => write!(f, "The rule was changed outside of this window."),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl From<String> for StoreError {
    fn from(reason: String) -> Self {
        Self::Failed(reason)
    }
}

/// The folders with rule files. Files in `state_dir` win over files next to `wgd.exe`.
#[derive(Debug, Clone)]
pub struct RuleStore {
    exe_dir: Option<PathBuf>,
    state_dir: PathBuf,
}

impl RuleStore {
    pub fn new(exe_dir: Option<&Path>, state_dir: &Path) -> Self {
        Self {
            exe_dir: exe_dir
                .filter(|dir| *dir != state_dir)
                .map(Path::to_path_buf),
            state_dir: state_dir.to_path_buf(),
        }
    }

    pub fn rules_path(&self) -> PathBuf {
        self.state_dir.join(EXTERNAL_RULES_FILE)
    }

    pub fn overrides_path(&self) -> PathBuf {
        self.state_dir.join(OVERRIDES_FILE)
    }

    pub fn is_rule_folder(&self, dir: &Path) -> bool {
        let norm = normalize_for_match(dir);
        self.dirs().any(|own| normalize_for_match(own) == norm)
    }

    /// The folders that have files, the winner last.
    fn dirs(&self) -> impl Iterator<Item = &Path> {
        self.exe_dir
            .as_deref()
            .into_iter()
            .chain([&*self.state_dir])
    }

    /// Changes when a rule file changes. A cleanup needs the rules that its scan used.
    pub fn fingerprint(&self) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        for dir in self.dirs() {
            for name in [EXTERNAL_RULES_FILE, OVERRIDES_FILE] {
                std::fs::read(dir.join(name)).ok().hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// All rules, also those that are off.
    pub fn load(&self) -> Result<Vec<RuleEntry>, String> {
        let mut changes: Vec<RuleOverride> = Vec::new();
        for dir in self.dirs() {
            for change in read_overrides(&dir.join(OVERRIDES_FILE))? {
                changes.retain(|c| c.id != change.id);
                changes.push(change);
            }
        }
        let mut entries: Vec<RuleEntry> = parse_rules_toml(EMBEDDED_RULES_TOML)?
            .into_iter()
            .map(|base| {
                let change = changes.iter().find(|c| c.id == base.id).cloned();
                let change = change.unwrap_or_else(|| RuleOverride::new(&base.id));
                let mut rule = base.clone();
                change.apply(&mut rule);
                let base = Box::new(base);
                let origin = Origin::BuiltIn { base, change };
                RuleEntry { rule, origin }
            })
            .collect();
        for dir in self.dirs() {
            for rule in read_rules(&dir.join(EXTERNAL_RULES_FILE))?.1 {
                match entries.iter_mut().find(|e| e.rule.id == rule.id) {
                    Some(entry) => {
                        if let Origin::BuiltIn { .. } = entry.origin {
                            entry.origin = Origin::Own {
                                replaces_built_in: true,
                            };
                        }
                        entry.rule = rule;
                    }
                    None => entries.push(RuleEntry {
                        rule,
                        origin: Origin::Own {
                            replaces_built_in: false,
                        },
                    }),
                }
            }
        }
        Ok(entries)
    }

    /// Adds `rule`, or replaces the one with its `id`. `opened` is the rule that the editor showed,
    /// or `None` for a new rule.
    ///
    /// The Hard Blocklist also checks it here, so that no window can save a blocked rule.
    pub fn save_rule(
        &self,
        rule: &Rule,
        opened: Option<&Rule>,
        ctx: &UserContext,
    ) -> Result<(), StoreError> {
        if let Some(finding) = rule_check::check_rule(rule, ctx)
            .into_iter()
            .find(|f| f.level == Level::Error)
        {
            return Err(StoreError::Failed(finding.text));
        }
        let current = self.load()?.into_iter().find(|e| e.rule.id == rule.id);
        let current = current.filter(RuleEntry::is_own).map(|e| e.rule);
        if current.as_ref() != opened {
            return Err(StoreError::Changed);
        }
        self.put_rules(vec![rule.clone()])?;
        Ok(())
    }

    /// Writes complete rules to the file of the user. Rules with another `id` stay as they are.
    pub fn put_rules(&self, rules: Vec<Rule>) -> Result<PathBuf, String> {
        let path = self.rules_path();
        change_rules(&path, |existing| {
            for rule in rules {
                match existing.iter_mut().rfind(|r| r.id == rule.id) {
                    Some(old) => *old = rule,
                    None => existing.push(rule),
                }
            }
        })?;
        Ok(path)
    }

    /// `opened` is the rule that the user saw.
    pub fn delete_rule(&self, opened: &Rule) -> Result<(), StoreError> {
        let current = self.load()?.into_iter().find(|e| e.rule.id == opened.id);
        match current.filter(RuleEntry::is_own) {
            None => return Ok(()),
            Some(entry) if entry.rule != *opened => return Err(StoreError::Changed),
            Some(_) => {}
        }
        // The folder of the program first: it can be read-only, and then nothing may change.
        for dir in self.dirs() {
            let path = dir.join(EXTERNAL_RULES_FILE);
            if read_rules(&path)?.1.iter().any(|r| r.id == opened.id) {
                change_rules(&path, |rules| rules.retain(|r| r.id != opened.id))?;
            }
        }
        Ok(())
    }

    /// Turns a rule on or off, in the file that it belongs to.
    pub fn set_enabled(&self, id: &str, on: bool) -> Result<(), String> {
        let entry = self
            .load()?
            .into_iter()
            .find(|e| e.rule.id == id)
            .ok_or_else(|| format!("There is no rule '{id}'"))?;
        if entry.rule.enabled == on {
            return Ok(());
        }
        match entry.origin {
            Origin::BuiltIn { mut change, .. } => {
                change.enabled = Some(on);
                self.write_override(change)
            }
            Origin::Own { .. } => {
                let rule = Rule {
                    enabled: on,
                    ..entry.rule
                };
                self.put_rules(vec![rule]).map(drop)
            }
        }
    }

    /// Saves the changes to an embedded rule. `opened` is what the editor showed.
    pub fn save_override(
        &self,
        change: RuleOverride,
        opened: &RuleOverride,
        ctx: &UserContext,
    ) -> Result<(), StoreError> {
        for path in &change.keep {
            expand_exclude(path, ctx)?;
        }
        let entry = self.load()?.into_iter().find(|e| e.rule.id == change.id);
        match entry.map(|e| e.origin) {
            Some(Origin::BuiltIn {
                change: current, ..
            }) if current == *opened => Ok(self.write_override(change)?),
            _ => Err(StoreError::Changed),
        }
    }

    /// Uses the embedded rule again as it is.
    pub fn reset(&self, id: &str) -> Result<(), String> {
        self.write_override(RuleOverride::new(id))
    }

    fn write_override(&self, mut change: RuleOverride) -> Result<(), String> {
        let embedded = parse_rules_toml(EMBEDDED_RULES_TOML)?;
        let base = embedded.iter().find(|r| r.id == change.id);
        change.simplify(base.ok_or_else(|| format!("'{}' is not a built-in rule", change.id))?);
        // An empty entry hides an entry in the folder of the program.
        let hides = match &self.exe_dir {
            Some(dir) => read_overrides(&dir.join(OVERRIDES_FILE))?
                .iter()
                .any(|c| c.id == change.id),
            None => false,
        };
        let path = self.overrides_path();
        let mut overrides = read_overrides(&path)?;
        overrides.retain(|c| c.id != change.id);
        if hides || !change.is_empty() {
            overrides.push(change);
        }
        let text = toml::to_string_pretty(&OverrideFile { overrides })
            .map_err(|e| format!("Failed to serialize the changes: {e}"))?;
        let intro = "# Small changes to built-in rules, from Tools > My Rules in wgd.\n\
                     # Each entry has only the changed fields: enabled, min_age_hours, keep.\n\
                     # Complete rules belong in wgd-rules.toml.\n\n";
        replace_file(&path, &format!("{intro}{text}"))
    }

    /// Adds the rules of a checked pack. Refuses a pack with a target that the Hard Blocklist blocks.
    pub fn install_pack(
        &self,
        pack: &str,
        ctx: &UserContext,
        wanted: impl Fn(&Rule) -> bool,
    ) -> Result<PathBuf, String> {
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
        let rules = parse_rules_toml(pack)?.into_iter().filter(wanted).collect();
        self.put_rules(rules)
    }
}

/// `""` if there is no such file.
fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("Failed to read {}: {e}", path.display())),
    }
}

fn read_rules(path: &Path) -> Result<(String, Vec<Rule>), String> {
    let text = read_text(path)?;
    let rules =
        parse_rules_toml(&text).map_err(|e| format!("{} is not valid: {e}", path.display()))?;
    Ok((text, rules))
}

fn read_overrides(path: &Path) -> Result<Vec<RuleOverride>, String> {
    parse_overrides_toml(&read_text(path)?)
        .map_err(|e| format!("{} is not valid: {e}", path.display()))
}

fn change_rules(path: &Path, change: impl FnOnce(&mut Vec<Rule>)) -> Result<(), String> {
    let (text, old) = read_rules(path)?;
    let mut new = old.clone();
    change(&mut new);
    if new == old {
        return Ok(());
    }
    let text = match edit_text(&text, &old, &new)? {
        Some(edited) => edited,
        None => rule_pack_toml(new)?,
    };
    replace_file(path, &text)
}

/// Changes only the text of the changed rules, so that the comments of the user stay. `None` if the
/// file has another form than one `[[rules]]` table for each rule.
fn edit_text(text: &str, old: &[Rule], new: &[Rule]) -> Result<Option<String>, String> {
    let tables = rule_tables(text);
    if tables.len() != old.len() {
        return Ok(None);
    }
    let mut out = text[..tables.first().map_or(text.len(), |t| t.start)].to_string();
    let mut rest = new.iter().peekable();
    for (rule, table) in old.iter().zip(tables) {
        match rest.peek() {
            Some(next) if *next == rule => out.push_str(&text[table]),
            Some(next) if next.id == rule.id => {
                let table = &text[table];
                let header = table.find("[[").unwrap_or(0);
                out.push_str(&table[..header]);
                out.push_str(&rule_pack_toml(vec![(*next).clone()])?);
                out.push('\n');
            }
            _ => continue,
        }
        rest.next();
    }
    for rule in rest {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push_str(if out.ends_with('\n') { "\n" } else { "\n\n" });
        }
        out.push_str(&rule_pack_toml(vec![rule.clone()])?);
    }
    // The text is only an edit, so the parser has the last word.
    let same = parse_rules_toml(&out).is_ok_and(|parsed| parsed == new);
    Ok(same.then_some(out))
}

/// The text of each `[[rules]]` table, with the comments directly above it.
fn rule_tables(text: &str) -> Vec<Range<usize>> {
    let mut starts = Vec::new();
    let mut open: Option<&str> = None;
    let mut comments = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if open.is_none() {
            if trimmed.starts_with('#') {
                comments.get_or_insert(at);
            } else {
                if trimmed.starts_with("[[") {
                    starts.push(comments.unwrap_or(at));
                }
                comments = None;
            }
        }
        if open.is_some() || !trimmed.starts_with('#') {
            for quotes in ["'''", "\"\"\""] {
                if open.is_none_or(|o| o == quotes) && line.matches(quotes).count() % 2 == 1 {
                    open = if open.is_some() { None } else { Some(quotes) };
                }
            }
        }
        at += line.len();
    }
    let ends: Vec<usize> = starts.iter().skip(1).copied().chain([text.len()]).collect();
    starts.into_iter().zip(ends).map(|(s, e)| s..e).collect()
}

/// Keeps the old file as `.bak` and replaces it in one step.
fn replace_file(path: &Path, text: &str) -> Result<(), String> {
    let with = |ending: &str| {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(ending);
        path.with_file_name(name)
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    }
    if path.is_file() {
        std::fs::copy(path, with(".bak"))
            .map_err(|e| format!("Failed to back up {}: {e}", path.display()))?;
    }
    let temp = with(".tmp");
    std::fs::File::create(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("Failed to write {}: {e}", path.display())
        })
}
