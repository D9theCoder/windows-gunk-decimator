use std::path::Path;

use crate::core::context::UserContext;
use crate::core::fs_win32::{get_attributes, resolve_reparse_target};

/// Normalizes a Windows path for case-insensitive blocklist comparison:
/// - converts `/` to `\`
/// - strips extended-length prefix (`\\?\UNC\` -> `\\`, `\\?\` -> ``)
/// - lowercases ASCII
/// - collapses duplicate backslashes (preserving leading `\\` for UNC)
/// - removes trailing backslashes except for drive roots like `c:\`
pub fn normalize_for_match(path: &Path) -> String {
    normalize_str(&path.to_string_lossy())
}

pub fn normalize_str(raw: &str) -> String {
    let mut s = raw.replace('/', "\\");

    if let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
    {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s
        .strip_prefix(r"\\?\")
        .or_else(|| s.strip_prefix(r"\\.\"))
        .or_else(|| s.strip_prefix(r"\??\"))
    {
        s = rest.to_string();
    }

    let is_unc = s.starts_with(r"\\");
    let mut out = String::with_capacity(s.len());
    let mut prev_sep = false;

    for (i, ch) in s.chars().enumerate() {
        let lower = ch.to_ascii_lowercase();
        if lower == '\\' {
            if !prev_sep || (is_unc && i < 2) {
                out.push('\\');
                prev_sep = true;
            }
        } else {
            out.push(lower);
            prev_sep = false;
        }
    }

    // Lexically collapse `.` and `..` segments so traversal paths cannot evade prefix checks.
    let out = collapse_dot_segments(&out);

    // Strip trailing ASCII spaces/dots from each path segment (matching Win32 normalization)
    // so names like `Installer.` or `Cookies ` cannot evade blocklist comparison.
    let mut out = strip_segment_trailing_dots_spaces(&out);

    // Strip trailing backslashes except for drive root `x:\`.
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }

    // Canonicalize bare drive root `c:` -> `c:\`.
    if out.len() == 2 && out.as_bytes()[0].is_ascii_alphabetic() && out.as_bytes()[1] == b':' {
        out.push('\\');
    }

    map_admin_share(&out).unwrap_or(out)
}

fn strip_segment_trailing_dots_spaces(norm: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for (idx, seg) in norm.split('\\').enumerate() {
        if idx == 0 || seg.is_empty() || seg == "." || seg == ".." {
            parts.push(seg);
        } else {
            let trimmed = seg.trim_end_matches([' ', '.']);
            parts.push(if trimmed.is_empty() { seg } else { trimmed });
        }
    }
    parts.join("\\")
}

fn collapse_dot_segments(norm: &str) -> String {
    if !norm.contains(r"\.")
        && norm != "."
        && norm != ".."
        && !norm.starts_with(r".\")
        && !norm.starts_with(r"..\")
    {
        return norm.to_string();
    }

    let b = norm.as_bytes();
    let (prefix, rest) =
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            (&norm[..3], &norm[3..])
        } else if let Some(after_unc) = norm.strip_prefix(r"\\") {
            let mut parts = after_unc.splitn(3, '\\');
            let server = parts.next().unwrap_or("");
            let share = parts.next().unwrap_or("");
            let tail = parts.next().unwrap_or("");
            let prefix_len = 2 + server.len() + usize::from(!share.is_empty()) + share.len();
            (&norm[..prefix_len], tail)
        } else {
            ("", norm)
        };

    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('\\') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if !stack.is_empty() {
                stack.pop();
            } else if prefix.is_empty() {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }

    if prefix.is_empty() {
        stack.join("\\")
    } else if stack.is_empty() {
        prefix.to_string()
    } else if prefix.ends_with('\\') {
        format!("{prefix}{}", stack.join("\\"))
    } else {
        format!("{prefix}\\{}", stack.join("\\"))
    }
}

pub fn has_parent_traversal(raw: &str) -> bool {
    raw.replace('/', "\\").split('\\').any(|seg| seg == "..")
}

/// Detects NTFS Alternate Data Streams (a `:` anywhere outside the drive-letter prefix `X:`).
pub fn has_alternate_data_stream(raw: &str) -> bool {
    let s = raw.replace('/', "\\");
    let stripped = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
        .or_else(|| s.strip_prefix(r"\\?\"))
        .unwrap_or(&s);
    let b = stripped.as_bytes();
    let tail = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        &stripped[2..]
    } else {
        stripped
    };
    tail.contains(':')
}
/// Detects raw Win32/NT device namespaces (`\\.\...`, `\??\...`, `\\?\GLOBALROOT\...`,
/// `\\?\Volume{...}\...`) that are not standard extended drive (`\\?\X:\...`) or UNC (`\\?\UNC\...`) paths.
pub fn is_unsafe_device_namespace(raw: &str) -> bool {
    let s = raw.replace('/', "\\");
    if s.starts_with(r"\\.\") || s.starts_with(r"\??\") {
        return true;
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        let lower_rest = rest.to_ascii_lowercase();
        let is_unc = lower_rest.starts_with(r"unc\");
        let b = rest.as_bytes();
        let is_drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
        return !is_unc && !is_drive;
    }
    false
}

fn is_drive_root(norm: &str) -> bool {
    let b = norm.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

fn is_same_or_descendant(candidate: &str, protected: &str) -> bool {
    if candidate == protected {
        return true;
    }
    if protected.ends_with('\\') {
        candidate.starts_with(protected)
    } else {
        candidate.len() > protected.len()
            && candidate.starts_with(protected)
            && candidate.as_bytes()[protected.len()] == b'\\'
    }
}

fn is_strict_ancestor(candidate: &str, protected: &str) -> bool {
    if is_drive_root(candidate) {
        return protected.starts_with(candidate) && protected != candidate;
    }
    protected.len() > candidate.len()
        && protected.starts_with(candidate)
        && protected.as_bytes()[candidate.len()] == b'\\'
}

fn file_name_of(norm: &str) -> &str {
    norm.rsplit('\\').next().unwrap_or(norm)
}

/// Runs for every scanned file, so it must not allocate.
fn contains_segment_seq(norm: &str, seq: &str) -> bool {
    let bytes = norm.as_bytes();
    norm.match_indices(seq).any(|(pos, _)| {
        let end = pos + seq.len();
        pos > 0 && bytes[pos - 1] == b'\\' && (end == bytes.len() || bytes[end] == b'\\')
    })
}

/// Maps an administrative share (`\\host\c$\x`) to its drive path (`c:\x`), which names the same
/// files if the host is this computer.
fn map_admin_share(norm: &str) -> Option<String> {
    let mut parts = norm.strip_prefix(r"\\")?.splitn(3, '\\');
    let (_host, share) = (parts.next()?, parts.next()?);
    let letter = share.strip_suffix('$')?;
    (letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic())
        .then(|| format!(r"{letter}:\{}", parts.next().unwrap_or("")))
}

/// Names like `cookies` or `sessions` are ordinary package folders inside a dependency tree, so
/// browser names only count in the part of the path before one.
fn before_package_tree(norm: &str) -> &str {
    const PACKAGE_TREES: &[&str] = &[
        r"\node_modules\",
        r"\site-packages\",
        r"\dist-packages\",
        r"\.cargo\registry\",
        r"\.cargo\git\",
    ];
    PACKAGE_TREES
        .iter()
        .filter_map(|tree| norm.find(tree))
        .min()
        .map_or(norm, |pos| &norm[..pos])
}

const BROWSER_DATA_SEGMENTS: &[(&str, &str)] = &[
    ("cookies", "Protected browser Cookies"),
    ("cookies-journal", "Protected browser Cookies"),
    ("login data", "Protected browser Login Data"),
    ("login data-journal", "Protected browser Login Data"),
    ("login data for account", "Protected browser Login Data"),
    ("web data", "Protected browser Web Data"),
    ("web data-journal", "Protected browser Web Data"),
    ("account web data", "Protected browser Web Data"),
    // Holds the key that decrypts cookies and logins.
    (
        "local state",
        "Protected browser encryption key (Local State)",
    ),
    ("bookmarks", "Protected browser Bookmarks"),
    ("bookmarks.bak", "Protected browser Bookmarks"),
    ("indexeddb", "Protected browser IndexedDB"),
    ("local storage", "Protected browser Local Storage"),
    ("session storage", "Protected browser Session Storage"),
    ("sessions", "Protected browser Sessions"),
    (
        r"service worker\database",
        "Protected Service Worker Database",
    ),
];

/// Too generic to protect everywhere, so they only count inside a Chromium user-data folder.
const CHROMIUM_PROFILE_SEGMENTS: &[&str] = &[
    "preferences",
    "secure preferences",
    "history",
    "extensions",
    "extension state",
    "local extension settings",
    "sync extension settings",
    "file system",
    "webstorage",
    "databases",
    "sync data",
];

fn check_chromium_profile(norm: &str) -> Option<&'static str> {
    let in_profile = [r"\ebwebview\", r"\webview2\", r"\user data\"]
        .iter()
        .any(|root| norm.contains(root));
    (in_profile
        && CHROMIUM_PROFILE_SEGMENTS
            .iter()
            .any(|seg| contains_segment_seq(norm, seg)))
    .then_some("Protected browser profile data")
}

/// Everything in a Firefox profile is user data except its cache folders.
fn check_firefox_profile(norm: &str, recursive: bool) -> Option<&'static str> {
    const MARKER: &str = r"\firefox\profiles";
    const CACHES: &[&str] = &[
        "cache2",
        "startupcache",
        "shader-cache",
        "jumplistcache",
        "offlinecache",
        "thumbnails",
        "safebrowsing",
    ];
    const REASON: &str = "Protected Firefox profile data";
    let pos = norm.find(MARKER)?;
    let rest = &norm[pos + MARKER.len()..];
    if !rest.is_empty() && !rest.starts_with('\\') {
        return None;
    }
    match rest.trim_start_matches('\\').split('\\').nth(1) {
        Some(entry) if CACHES.contains(&entry) => None,
        Some(_) => Some(REASON),
        None => recursive.then_some(REASON),
    }
}

/// Parts of the Windows folder that hold only temporary or rebuildable data.
const WINDOWS_CLEANABLE: &[&str] = &[
    "temp",
    "systemtemp",
    "logs",
    "minidump",
    "memory.dmp",
    "livekernelreports",
    "prefetch",
    r"softwaredistribution\download",
    r"softwaredistribution\deliveryoptimization",
    r"serviceprofiles\networkservice\appdata\local\microsoft\windows\deliveryoptimization",
    r"serviceprofiles\localservice\appdata\local\fontcache",
];

fn is_program_cache_segment(seg: &str) -> bool {
    seg.contains("cache")
        || matches!(
            seg,
            "log" | "logs" | "temp" | "tmp" | "crashes" | "crashpad" | "crashdumps" | "dumps"
        )
}

fn is_packages_localcache_path(norm: &str) -> (bool, bool) {
    // Returns (is_same_or_descendant, is_strict_ancestor_of_protected).
    // Matches `\packages\<pkg>\localcache` (and anything under it), EXCEPT the verified
    // rebuildable Microsoft Teams cache (`MSTeams_8wekyb3d8bbwe\LocalCache`).
    // Only treats `\packages\<pkg>` itself as an MSIX ancestor when under `\appdata\local\packages\`
    // so non-MSIX package caches like `.nuget\packages\<pkg>` and `AnthropicClaude\packages` remain cleanable.
    let marker = r"\packages\";
    let mut anc_hit = false;
    let mut search_from = 0usize;
    while let Some(rel_start) = norm[search_from..].find(marker) {
        let start = search_from + rel_start;
        search_from = start + 1;

        let is_msix_packages_root = norm[..start].ends_with(r"\appdata\local");
        let rest = &norm[start + marker.len()..];
        let mut parts = rest.split('\\');
        let Some(pkg) = parts.next() else {
            continue;
        };
        if pkg.is_empty() || pkg == "msteams_8wekyb3d8bbwe" {
            continue;
        }
        match parts.next() {
            Some("localcache") => return (true, false),
            None if is_msix_packages_root => {
                // Candidate is `\AppData\Local\Packages\<pkg>` — recursive delete would wipe `LocalCache`.
                anc_hit = true;
            }
            _ => {}
        }
    }
    (false, anc_hit)
}

fn check_t3_userdata_state(norm: &str) -> (bool, bool) {
    let marker = r"\.t3\userdata";
    let mut anc_hit = false;
    let mut search_from = 0usize;
    while let Some(rel_pos) = norm[search_from..].find(marker) {
        let pos = search_from + rel_pos;
        search_from = pos + 1;
        let after = &norm[pos + marker.len()..];
        if after.is_empty() {
            // Exact `.t3\userdata` — recursive delete would wipe `state*` and `providers\antigravity`.
            anc_hit = true;
            continue;
        }
        if let Some(child) = after.strip_prefix('\\') {
            let first = child.split('\\').next().unwrap_or("");
            if first.starts_with("state") {
                return (true, false);
            }
            if first == "providers" {
                let rest = child.strip_prefix("providers").unwrap_or("");
                if rest.is_empty() {
                    anc_hit = true;
                } else if rest == r"\antigravity" || rest.starts_with(r"\antigravity\") {
                    return (true, false);
                }
            }
        }
    }
    (false, anc_hit)
}

/// Home folders of AI coding agents. One new line protects one more agent.
const AGENT_HOMES: &[&str] = &[
    ".agents",
    ".aider",
    ".claude",
    ".cline",
    ".codex",
    ".copilot",
    ".cursor",
    ".factory",
    ".gemini",
    ".hermes",
    ".kiro",
    ".opencode",
    ".pi",
    ".qwen",
    r"appdata\local\crush",
    r"appdata\local\hermes",
    r"appdata\local\kiro-cli",
    r"appdata\local\amazon-q",
    r"appdata\local\opencode",
    r"block\goose",
    r".config\crush",
    r".config\goose",
    r".config\opencode",
    r".local\share\crush",
    r".local\share\goose",
    r".local\share\opencode",
    r".local\state\opencode",
];

/// Folders and files of a home folder that hold the work of the user, whatever the agent is.
const AGENT_STATE: &[&str] = &[
    "agent-memory",
    "agents",
    "archived_sessions",
    "backups",
    "brain",
    "chats",
    "checkpoints",
    "command-history-state",
    "commands",
    "conversations",
    "cron",
    "daemon",
    "extensions",
    "file-history",
    "history",
    "hooks",
    "installed-plugins",
    "instructions",
    "jobs",
    "knowledge",
    "knowledge_bases",
    "mcp-oauth-config",
    "mcp-secrets",
    "memories",
    "memory",
    "plans",
    "plugin-data",
    "plugins",
    "policies",
    "profiles",
    "projects",
    "prompts",
    "repos",
    "rules",
    "session-state",
    "sessions",
    "skills",
    "snapshot",
    "storage",
    "tasks",
    "themes",
    "todos",
    "workflows",
    "workspaces",
    "worktrees",
];

/// Cached copies can have the same names, for example `cache\skills`.
const AGENT_CACHES: &[&str] = &["cache", "caches", ".cache", "debug", "log", "logs"];

fn is_agent_state_file(name: &str) -> bool {
    const NAMES: &[&str] = &[
        ".env",
        "agents.md",
        "claude.md",
        "gemini.md",
        "google_accounts.json",
        "installation_id",
        "keybindings.json",
        "qwen.md",
        "trustedfolders.json",
    ];
    const PARTS: &[&str] = &[
        "auth",
        "config",
        "credential",
        "history",
        "memory",
        "secret",
        "settings",
        "token",
    ];
    const DATA: &[&str] = &[
        ".json", ".jsonl", ".md", ".toml", ".txt", ".yaml", ".yml", ".env",
    ];
    const DATABASES: &[&str] = &[".db", ".sqlite", ".sqlite3"];
    let base = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(name);
    NAMES.contains(&name)
        || DATABASES.iter().any(|end| base.ends_with(end))
        || (DATA.iter().any(|end| name.ends_with(end)) && PARTS.iter().any(|p| name.contains(p)))
}

/// Chats, logins, settings, memory, and extensions of AI coding agents.
fn check_agent_state(norm: &str, recursive: bool) -> Option<&'static str> {
    const REASON: &str = "Protected data of an AI coding agent";
    let norm = before_package_tree(norm);
    for (start, _) in norm.match_indices('\\') {
        let below = &norm[start + 1..];
        let home = AGENT_HOMES.iter().find_map(|home| {
            let rest = below.strip_prefix(home)?;
            (rest.is_empty() || rest.starts_with('\\')).then_some(rest)
        });
        let Some(rest) = home else {
            continue;
        };
        if rest.is_empty() {
            return recursive.then_some("Ancestor of protected data of an AI coding agent");
        }
        if is_agent_state_file(file_name_of(rest)) {
            return Some(REASON);
        }
        return rest[1..]
            .split('\\')
            .take_while(|name| !AGENT_CACHES.contains(name))
            .any(|name| AGENT_STATE.contains(&name))
            .then_some(REASON);
    }
    None
}

fn check_hermes_state(norm: &str) -> Option<&'static str> {
    if !contains_segment_seq(norm, "hermes") && !contains_segment_seq(norm, ".hermes") {
        return None;
    }
    let fname = file_name_of(norm);
    if matches!(fname, "config.yaml" | "config.yml" | "soul.md") {
        return Some("Protected Hermes active configuration/state file");
    }
    None
}

fn check_gather_root_or_db(norm: &str) -> Option<&'static str> {
    const ALLOWED_CACHE_DIRS: &[&str] = &[
        "smooth-cache",
        "thumbs",
        "offline-thumbs",
        r"electron\cache",
        r"electron\code cache",
        r"electron\gpucache",
        "cache",
        "media-cache",
        "temp",
    ];

    for marker in [r"\.gather", r"\roaming\gather"] {
        let mut search_from = 0usize;
        while let Some(rel_pos) = norm[search_from..].find(marker) {
            let pos = search_from + rel_pos;
            search_from = pos + 1;
            let after = &norm[pos + marker.len()..];
            if after.is_empty() {
                return Some("Protected gather root directory");
            }
            let Some(rel) = after.strip_prefix('\\') else {
                // e.g. `.gather-something`, not `.gather`
                continue;
            };

            // Always block database and config files anywhere under `gather` / `.gather`.
            let fname = file_name_of(rel);
            if fname.ends_with(".db")
                || fname.ends_with(".db-wal")
                || fname.ends_with(".db-shm")
                || fname.ends_with(".sqlite")
                || fname.ends_with(".sqlite3")
                || fname.ends_with(".sqlite-wal")
                || fname.ends_with(".sqlite-shm")
                || fname.starts_with("config.")
                || fname == "offline.json"
            {
                return Some("Protected gather database/config file");
            }

            // Explicit allowed cache subdirectories under `.gather`.
            let is_allowed = ALLOWED_CACHE_DIRS.iter().any(|allowed| {
                rel == *allowed
                    || (rel.len() > allowed.len()
                        && rel.starts_with(allowed)
                        && rel.as_bytes()[allowed.len()] == b'\\')
            });
            if !is_allowed {
                return Some("Protected .gather non-cache path");
            }
        }
    }

    None
}

/// A protected folder can be a junction to another place (`Documents` -> `D:\Docs`). Its contents
/// must stay protected there too.
fn add_real_locations(protected: &mut Vec<String>) {
    let real: Vec<String> = protected
        .iter()
        .map(Path::new)
        .filter(|p| get_attributes(p).is_some())
        .filter_map(resolve_reparse_target)
        .map(|p| normalize_for_match(&p))
        .filter(|norm| !is_drive_root(norm))
        .collect();
    protected.extend(real);
}

#[derive(Debug, Clone)]
pub struct HardBlocklist {
    exact_only: Vec<String>,
    subtree_and_ancestors: Vec<String>,
    file_names: Vec<String>,
    file_extensions: Vec<String>,
    windows_roots: Vec<String>,
    program_roots: Vec<String>,
    user_profile: String,
    measure_only: bool,
    /// Folder that the user chose to delete with its personal app data.
    opt_in_root: Option<String>,
}

impl HardBlocklist {
    pub fn from_context(ctx: &UserContext) -> Self {
        let mut exact_only = vec![
            r"c:\windows".to_string(),
            r"c:\program files".to_string(),
            r"c:\program files (x86)".to_string(),
            r"c:\programdata".to_string(),
            r"c:\users".to_string(),
            normalize_for_match(&ctx.windir),
            normalize_for_match(&ctx.program_files),
            normalize_for_match(&ctx.program_files_x86),
            normalize_for_match(&ctx.program_data),
            normalize_for_match(&ctx.user_profile),
            normalize_for_match(&ctx.local_app_data),
            normalize_for_match(&ctx.app_data),
        ];
        add_real_locations(&mut exact_only);
        exact_only.sort();
        exact_only.dedup();

        let mut subtree_and_ancestors = vec![
            r"c:\windows\system32".to_string(),
            r"c:\windows\syswow64".to_string(),
            r"c:\windows\winsxs".to_string(),
            r"c:\windows\installer".to_string(),
            r"c:\programdata\package cache".to_string(),
            r"d:\photos\scrapper".to_string(),
            r"d:\photos\p\scrapper\.gather".to_string(),
            r"d:\backupsql".to_string(),
            normalize_for_match(&ctx.windir.join("System32")),
            normalize_for_match(&ctx.windir.join("SysWOW64")),
            normalize_for_match(&ctx.windir.join("WinSxS")),
            normalize_for_match(&ctx.windir.join("Installer")),
            normalize_for_match(&ctx.program_data.join("Package Cache")),
            normalize_for_match(&ctx.user_profile.join("Desktop")),
            normalize_for_match(&ctx.user_profile.join("Documents")),
            normalize_for_match(&ctx.user_profile.join("Pictures")),
            normalize_for_match(&ctx.user_profile.join("Videos")),
            normalize_for_match(&ctx.user_profile.join("Music")),
            normalize_for_match(&ctx.user_profile.join(".ssh")),
            normalize_for_match(&ctx.user_profile.join(".gnupg")),
            normalize_for_match(&ctx.user_profile.join(".aws")),
            normalize_for_match(&ctx.user_profile.join(".azure")),
            normalize_for_match(&ctx.user_profile.join(".kube")),
            normalize_for_match(
                &ctx.local_app_data
                    .join("Microsoft")
                    .join("OneDrive")
                    .join("ListSync"),
            ),
            normalize_for_match(&ctx.user_profile.join(".claude").join("projects")),
            normalize_for_match(&ctx.user_profile.join(".codex").join("sessions")),
            normalize_for_match(&ctx.user_profile.join(".cargo").join("bin")),
            normalize_for_match(&ctx.user_profile.join("node_modules")),
            normalize_for_match(&ctx.app_data.join(".minecraft")),
            normalize_for_match(&ctx.user_profile.join("Saved Games")),
        ];
        add_real_locations(&mut subtree_and_ancestors);
        subtree_and_ancestors.sort();
        subtree_and_ancestors.dedup();

        Self {
            exact_only,
            subtree_and_ancestors,
            file_names: vec![
                "pagefile.sys".to_string(),
                "hiberfil.sys".to_string(),
                "swapfile.sys".to_string(),
            ],
            file_extensions: [".vhdx", ".avhdx", ".vhd", ".avhd", ".vmdk", ".vdi"]
                .map(String::from)
                .to_vec(),
            windows_roots: vec![r"c:\windows".to_string(), normalize_for_match(&ctx.windir)],
            program_roots: vec![
                r"c:\program files".to_string(),
                r"c:\program files (x86)".to_string(),
                normalize_for_match(&ctx.program_files),
                normalize_for_match(&ctx.program_files_x86),
            ],
            user_profile: normalize_for_match(&ctx.user_profile),
            measure_only: false,
            opt_in_root: None,
        }
    }

    /// Blocks nothing, so that a read-only report can show the size of protected folders.
    /// `delete_path` refuses to work with it.
    pub fn measure_only() -> Self {
        Self {
            exact_only: Vec::new(),
            subtree_and_ancestors: Vec::new(),
            file_names: Vec::new(),
            file_extensions: Vec::new(),
            windows_roots: Vec::new(),
            program_roots: Vec::new(),
            user_profile: String::new(),
            measure_only: true,
            opt_in_root: None,
        }
    }

    /// Copy that permits the browser profile data and the VS Code workspace state inside `root`.
    /// Every other protection stays active there. Only `opt_in` may use this.
    pub(crate) fn with_opt_in_root(&self, root: &Path) -> Self {
        Self {
            opt_in_root: Some(normalize_for_match(root)),
            ..self.clone()
        }
    }

    pub fn is_measure_only(&self) -> bool {
        self.measure_only
    }

    fn check_system_folders(&self, norm: &str) -> Option<&'static str> {
        let below = |root: &String| {
            norm.strip_prefix(root.as_str())
                .and_then(|rest| rest.strip_prefix('\\'))
        };
        if let Some(rel) = self.windows_roots.iter().find_map(below) {
            let cleanable = WINDOWS_CLEANABLE
                .iter()
                .any(|allowed| is_same_or_descendant(rel, allowed));
            if !cleanable {
                return Some("Protected Windows folder");
            }
        }
        if let Some(rel) = self.program_roots.iter().find_map(below) {
            if !rel.split('\\').any(is_program_cache_segment) {
                return Some("Protected installed program");
            }
        }
        let profile_child = norm
            .strip_prefix(self.user_profile.as_str())
            .and_then(|rest| rest.strip_prefix('\\'));
        // `OneDrive` and `OneDrive - <Company>`.
        if profile_child.is_some_and(|child| child.starts_with("onedrive")) {
            return Some("Protected OneDrive folder");
        }
        None
    }

    /// Checks whether deleting `path` itself (as a file or target) is hard-blocked.
    pub fn is_blocked(&self, path: &Path) -> Option<&'static str> {
        if self.measure_only {
            return None;
        }
        let raw = path.to_string_lossy();
        if is_unsafe_device_namespace(&raw) {
            return Some("Win32/NT device namespace path is hard-blocked");
        }
        if has_alternate_data_stream(&raw) {
            return Some("NTFS Alternate Data Stream path is hard-blocked");
        }
        if has_parent_traversal(&raw) {
            return Some("Path traversal ('..') is hard-blocked");
        }
        let norm = normalize_str(&raw);
        self.check_norm(&norm, false)
    }

    /// Checks whether recursively deleting `path` (including all descendants) is hard-blocked.
    /// Returns a human-readable reason if blocked.
    pub fn is_blocked_for_recursive_delete(&self, path: &Path) -> Option<&'static str> {
        if self.measure_only {
            return None;
        }
        let raw = path.to_string_lossy();
        if is_unsafe_device_namespace(&raw) {
            return Some("Win32/NT device namespace path is hard-blocked");
        }
        if has_alternate_data_stream(&raw) {
            return Some("NTFS Alternate Data Stream path is hard-blocked");
        }
        if has_parent_traversal(&raw) {
            return Some("Path traversal ('..') is hard-blocked");
        }
        let norm = normalize_str(&raw);
        self.check_norm(&norm, true)
    }

    /// Fast helper for discovery/radar to check whether a directory is protected or contains
    /// protected subtrees that should never be flagged.
    pub fn is_blocked_str(&self, raw: &str, recursive: bool) -> Option<&'static str> {
        if is_unsafe_device_namespace(raw) {
            return Some("Win32/NT device namespace path is hard-blocked");
        }
        if has_alternate_data_stream(raw) {
            return Some("NTFS Alternate Data Stream path is hard-blocked");
        }
        if has_parent_traversal(raw) {
            return Some("Path traversal ('..') is hard-blocked");
        }
        let norm = normalize_str(raw);
        self.check_norm(&norm, recursive)
    }

    fn check_norm(&self, norm: &str, recursive: bool) -> Option<&'static str> {
        if norm.is_empty() {
            return Some("Empty path");
        }

        // 1. Drive roots are always ExactOnly blocked.
        if is_drive_root(norm) {
            return Some("Drive root is hard-blocked");
        }

        // 2. FilePattern rules (anywhere in filesystem).
        let fname = file_name_of(norm);
        for pat in &self.file_names {
            if fname == pat {
                return Some("Protected Windows system file");
            }
        }
        for ext in &self.file_extensions {
            if fname.ends_with(ext) {
                return Some("Protected virtual disk image");
            }
        }

        // 3. ExactOnly paths (exact match, or strict ancestor when recursively deleting).
        for protected in &self.exact_only {
            if norm == *protected {
                return Some("Protected system or user root directory");
            }
            if recursive && is_strict_ancestor(norm, protected) {
                return Some("Ancestor of protected system or user root directory");
            }
        }

        // 4. SubtreeAndAncestors concrete paths.
        for protected in &self.subtree_and_ancestors {
            if is_same_or_descendant(norm, protected) {
                return Some("Protected subtree");
            }
            if recursive && is_strict_ancestor(norm, protected) {
                return Some("Ancestor of protected subtree");
            }
        }

        if let Some(reason) = self.check_system_folders(norm) {
            return Some(reason);
        }

        // 5. Segment-based SubtreeAndAncestors rules (work across any profile/root/test fixture).
        const PROTECTED_SEGMENTS: &[(&str, &str)] = &[
            (r"windows\installer", "Protected Windows Installer cache"),
            (r"programdata\package cache", "Protected Package Cache"),
            (r"onedrive\listsync", "Protected OneDrive ListSync database"),
            (
                r"microsoft\tokenbroker",
                "Protected Windows WAM authentication token cache",
            ),
            (
                r"microsoft\identity",
                "Protected Microsoft Identity authentication cache",
            ),
            (
                r"microsoft\onenote",
                "Protected OneNote local notebook cache",
            ),
            (
                r"microsoft\credentials",
                "Protected Windows Credential Manager store",
            ),
            (r"microsoft\protect", "Protected Windows DPAPI master keys"),
            (
                r"microsoft\vault",
                "Protected Windows Web Credentials vault",
            ),
            (
                r"microsoft\crypto",
                "Protected Windows user cryptographic keys",
            ),
            (
                r"microsoft\systemcertificates",
                "Protected Windows user certificates",
            ),
            (".claude.json", "Protected Claude Code account file"),
            (r".claude\projects", "Protected Claude projects directory"),
            (r".codex\sessions", "Protected Codex sessions directory"),
            (r".cargo\bin", "Protected Cargo binaries directory"),
            (r".minecraft", "Protected Minecraft user data"),
            (r"saved games", "Protected Saved Games directory"),
            (
                r"user\workspacestorage",
                "Protected VS Code workspace state",
            ),
            (r"user\globalstorage", "Protected VS Code extension state"),
            (r"thesis", "Protected thesis directory"),
            (r"tesis", "Protected thesis directory"),
            (r"photos\scrapper", "Protected Photos\\scrapper directory"),
            (r"backupsql", "Protected SQL backups directory"),
        ];

        let opted_in = self
            .opt_in_root
            .as_ref()
            .is_some_and(|root| is_same_or_descendant(norm, root));

        for (seg, reason) in PROTECTED_SEGMENTS {
            if opted_in && *seg == r"user\workspacestorage" {
                continue;
            }
            if contains_segment_seq(norm, seg) {
                return Some(reason);
            }
        }

        let browser_scope = if opted_in {
            ""
        } else {
            before_package_tree(norm)
        };
        for (seg, reason) in BROWSER_DATA_SEGMENTS {
            if contains_segment_seq(browser_scope, seg) {
                return Some(reason);
            }
        }
        if let Some(reason) = check_chromium_profile(browser_scope)
            .or_else(|| check_firefox_profile(browser_scope, recursive))
        {
            return Some(reason);
        }

        // Special pattern: `\Packages\*\LocalCache`
        let (in_pkg_localcache, anc_pkg_localcache) = is_packages_localcache_path(norm);
        if in_pkg_localcache {
            return Some("Protected MSIX LocalCache user-data store");
        }
        if recursive && anc_pkg_localcache {
            return Some("Ancestor of protected MSIX LocalCache user-data store");
        }

        // Special pattern: `.t3\userdata\state*`
        let (in_t3_state, anc_t3_state) = check_t3_userdata_state(norm);
        if in_t3_state {
            return Some("Protected T3 Code userdata state file");
        }
        if recursive && anc_t3_state {
            return Some("Ancestor of protected T3 Code userdata state file");
        }

        // Special pattern: `.gather` / `Roaming\gather` root & db/config files
        if let Some(reason) = check_gather_root_or_db(norm) {
            return Some(reason);
        }

        if let Some(reason) = check_agent_state(norm, recursive) {
            return Some(reason);
        }

        // Special pattern: Hermes active config/SOUL.md state
        if let Some(reason) = check_hermes_state(norm) {
            return Some(reason);
        }

        // Special check: Cognosphere root must never be recursively deleted (only HYP cache subdirs)
        if recursive && norm.ends_with(r"\cognosphere") {
            return Some("Protected Cognosphere root directory");
        }

        // Special check: recursive delete of `\AppData\Local\Packages` itself would wipe MSIX LocalCache.
        if recursive && norm.ends_with(r"\appdata\local\packages") {
            return Some("Ancestor of protected MSIX LocalCache user-data store");
        }

        // Special check: recursive delete of `.t3`, `.claude`, `.codex`, `.cargo`, `onedrive`, `service worker`
        if recursive {
            for parent_tail in &[
                r"\.t3",
                r"\.claude",
                r"\.codex",
                r"\.cargo",
                r"\onedrive",
                r"\service worker",
            ] {
                if opted_in && *parent_tail == r"\service worker" {
                    continue;
                }
                if norm.ends_with(parent_tail) {
                    return Some("Ancestor of protected state directory");
                }
            }
        }

        None
    }
}
