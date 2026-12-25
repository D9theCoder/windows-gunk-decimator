//! Drafts a rule for one folder that the user picked, and checks what the folder holds.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::fs_win32::{blocked_reason, get_attributes, read_dir_win32};
use crate::core::rules::{escape_env, expand_env, ResolverKind, Rule};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

/// Drafts a Tier 2 rule that cleans everything inside `folder`. `existing` are all active rules.
pub fn draft_personal_rule(
    folder: &Path,
    existing: &[Rule],
    ctx: &UserContext,
) -> Result<Rule, String> {
    if !get_attributes(folder).is_some_and(|a| a & FILE_ATTRIBUTE_DIRECTORY != 0) {
        return Err(format!("{} is not a folder", folder.display()));
    }
    if let Some(reason) = blocked_reason(&HardBlocklist::from_context(ctx), folder, true) {
        return Err(format!("{} is protected: {reason}", folder.display()));
    }
    let norm = normalize_for_match(folder);
    let same_target = |rule: &&Rule| {
        rule.targets.iter().any(|target| {
            expand_env(target, ctx).is_some_and(|t| normalize_for_match(Path::new(&t)) == norm)
        })
    };
    if let Some(rule) = existing.iter().find(same_target) {
        return Err(format!(
            "The rule \"{}\" ({}) already covers {}",
            rule.name,
            rule.id,
            folder.display()
        ));
    }

    let id = new_rule_id(&norm, existing.iter().map(|rule| rule.id.as_str()));
    Ok(Rule {
        id,
        name: format!("My Folder: {}", folder.display()),
        tier: 2,
        category: "Custom".to_string(),
        targets: vec![escape_env(&folder.display().to_string())],
        exclude: Vec::new(),
        requires_admin: false,
        process_check: Vec::new(),
        service_hook: Vec::new(),
        resolver: ResolverKind::GlobPath,
        summary: "Your own rule: everything inside this folder.".to_string(),
        notes: "Personal rule. Deletes everything inside this folder and keeps the folder."
            .to_string(),
        min_age_hours: 0,
        shared_files: false,
        enabled: true,
    })
}

/// An `id` for a new rule. It stays the same when the user changes the name later.
pub fn new_rule_id<'a>(text: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let slug = slug(&text.to_ascii_lowercase());
    let base = if slug.is_empty() {
        "my-rule".to_string()
    } else {
        format!("my-{}", slug.strip_prefix("my-").unwrap_or(&slug))
    };
    let numbered = (2..).map(|n| format!("{base}-{n}"));
    std::iter::once(base.clone())
        .chain(numbered)
        .find(|id| taken.clone().all(|other| other != id))
        .unwrap_or_default()
}

fn slug(text: &str) -> String {
    let dashed: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    dashed
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Files that are usually not rebuildable. The numbers are a minimum if `partial` is set.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FolderContent {
    pub files: u64,
    pub programs: u64,
    pub media: u64,
    pub documents: u64,
    pub databases: u64,
    pub disks: u64,
    pub saves: u64,
    pub projects: u64,
    pub example: Option<PathBuf>,
    pub partial: bool,
}

impl FolderContent {
    pub fn warnings(&self) -> Vec<String> {
        [
            (self.programs, "program file(s): an app can stop working"),
            (self.media, "photo, video, or music file(s)"),
            (self.documents, "document(s)"),
            (self.databases, "database(s): often app data or history"),
            (
                self.disks,
                "virtual disk(s): a full VM, Docker, or WSL system",
            ),
            (self.saves, "game save file(s)"),
            (self.projects, "source code project(s) with Git history"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, text)| format!("{count} {text}"))
        .collect()
    }
}

impl FolderContent {
    pub fn add(&mut self, other: Self) {
        self.files += other.files;
        self.programs += other.programs;
        self.media += other.media;
        self.documents += other.documents;
        self.databases += other.databases;
        self.disks += other.disks;
        self.saves += other.saves;
        self.projects += other.projects;
        self.example = self.example.take().or(other.example);
        self.partial |= other.partial;
    }
}

pub fn inspect_folder(folder: &Path, time_limit: Duration) -> FolderContent {
    let deadline = Instant::now() + time_limit;
    let mut content = FolderContent::default();
    let mut pending = std::collections::VecDeque::from([folder.to_path_buf()]);
    while let Some(dir) = pending.pop_front() {
        if Instant::now() >= deadline {
            content.partial = true;
            break;
        }
        let Ok(entries) = read_dir_win32(&dir) else {
            content.partial = true;
            continue;
        };
        for entry in entries {
            let name = entry.name.to_ascii_lowercase();
            let counter = if entry.is_dir {
                if name != ".git" {
                    if !entry.is_reparse {
                        pending.push_back(entry.path);
                    }
                    continue;
                }
                &mut content.projects
            } else {
                content.files += 1;
                match name.rsplit_once('.').map_or("", |(_, ext)| ext) {
                    "exe" | "dll" | "msi" => &mut content.programs,
                    "jpg" | "jpeg" | "png" | "heic" | "webp" | "gif" | "raw" | "cr2" | "nef"
                    | "psd" | "mp4" | "mov" | "mkv" | "avi" | "webm" | "mp3" | "flac" | "wav"
                    | "m4a" => &mut content.media,
                    "docx" | "doc" | "xlsx" | "xls" | "pptx" | "ppt" | "pdf" | "odt" => {
                        &mut content.documents
                    }
                    "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" => &mut content.databases,
                    "vhdx" | "vhd" | "vdi" | "vmdk" | "qcow2" => &mut content.disks,
                    "sav" | "mca" => &mut content.saves,
                    _ => continue,
                }
            };
            *counter += 1;
            content.example.get_or_insert(entry.path);
        }
    }
    content
}
