//! Finds a newer release on GitHub, verifies it, and replaces the running executable. The network
//! is behind the `Download` trait, so tests use local files.

use std::ffi::OsString;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, OpenProcess, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_NO_WINDOW, EVENT_MODIFY_STATE, PROCESS_SYNCHRONIZE,
};

use crate::core::context::UserContext;
use crate::core::http::Download;

const REPOSITORY: &str = "D9theCoder/windows-gunk-decimator";
pub const RELEASES_PAGE: &str =
    "https://github.com/D9theCoder/windows-gunk-decimator/releases/latest";
const EXE_ASSET: &str = "wgd-x86_64-windows.exe";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_SUMS_BYTES: usize = 64 * 1024;
const MAX_EXE_BYTES: usize = 16 * 1024 * 1024;
const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// Added to the full file name of the replaced executable.
const OLD_SUFFIX: &str = ".wgd-old";

/// Option of the new executable: the process id of the version that installed it.
pub const UPDATED_BY_OPTION: &str = "--updated-by";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// Accepts `1.2.3` and `v1.2.3` only.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.').map(|p| {
            p.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| p.parse().ok())
                .flatten()
        });
        let version = Self(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml has a plain version")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: Version,
    /// Plain text with the changes of every version after the running one.
    pub notes: String,
    /// `false` if no version since the running one changes the app itself.
    pub worth_a_notice: bool,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
}

/// Returns the newest release if it is newer than `current`.
pub fn find_update(net: &dyn Download, current: Version) -> Result<Option<Update>, String> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases?per_page=30");
    let json = net.get(
        &url,
        MAX_LIST_BYTES,
        &AtomicBool::new(false),
        &mut |_, _| {},
    )?;
    newest_update(&json, current)
}

fn newest_update(json: &[u8], current: Version) -> Result<Option<Update>, String> {
    let releases: Vec<GitHubRelease> = serde_json::from_slice(json)
        .map_err(|_| "The answer of GitHub is not a list of releases".to_string())?;
    let mut newer: Vec<(Version, GitHubRelease)> = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((Version::parse(&r.tag_name)?, r)))
        .filter(|(version, _)| *version > current)
        .collect();
    newer.sort_by_key(|(version, _)| std::cmp::Reverse(*version));

    let complete = |r: &GitHubRelease| {
        [EXE_ASSET, SUMS_ASSET]
            .iter()
            .all(|name| r.assets.iter().any(|a| a.name == *name))
    };
    let Some(first) = newer.iter().position(|(_, r)| complete(r)) else {
        return Ok(None);
    };
    let version = newer[first].0;
    let mut notes = String::new();
    let mut worth_a_notice = false;
    for (version, release) in &newer[first..] {
        let (text, app_changed) = readable_notes(release.body.as_deref().unwrap_or(""));
        worth_a_notice |= app_changed;
        if newer.len() - first > 1 {
            notes.push_str(&format!("Version {version}\n\n"));
        }
        notes.push_str(if text.is_empty() {
            "This version has no release notes.\n"
        } else {
            &text
        });
        notes.push('\n');
    }
    Ok(Some(Update {
        version,
        notes: notes.trim_end().to_string(),
        worth_a_notice,
    }))
}

/// Converts the change lists of the Markdown notes to plain text. The second value is `true` if
/// there is a new feature or a fix.
fn readable_notes(markdown: &str) -> (String, bool) {
    let mut out = String::new();
    let mut in_changes = false;
    let mut app_changed = false;
    for line in markdown.lines().map(str::trim) {
        if let Some(title) = line.strip_prefix("## ") {
            in_changes = matches!(title, "New features" | "Fixes" | "Other changes");
            app_changed |= matches!(title, "New features" | "Fixes");
            if in_changes {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("{title}\n"));
            }
        } else if in_changes && !line.is_empty() {
            out.push_str(&format!("{}\n", plain_text(line)));
        }
    }
    (out, app_changed)
}

/// Removes the commit scope at the start of an entry, the commit link at its end, and all Markdown
/// marks.
fn plain_text(line: &str) -> String {
    let entry = line.rfind(" ([").map_or(line, |start| &line[..start]);
    let mut out = String::new();
    let mut rest = entry;
    let scoped = entry.strip_prefix("- **");
    if let Some((_, text)) = scoped.and_then(|e| e.split_once(":** ")) {
        out.push_str("- ");
        rest = text;
    }
    while let Some(open) = rest.find('[') {
        let link = rest[open..].find("](").and_then(|middle| {
            let end = rest[open + middle..].find(')')?;
            Some((open + middle, open + middle + end + 1))
        });
        let Some((middle, end)) = link else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..middle]);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.replace("**", "")
        .replace(['`', '\u{200B}'], "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A clock that was set back must not stop the checks for a long time.
pub fn check_is_due(last_check: u64, now: u64) -> bool {
    now < last_check || now - last_check >= CHECK_INTERVAL_SECS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstalledBy {
    /// A single file that wgd replaces itself.
    User,
    Scoop,
    WinGet,
}

impl InstalledBy {
    pub fn of(exe: &Path) -> Self {
        let real = crate::core::fs_win32::canonical_path(exe);
        let has = |part: &str| {
            [exe, real.as_path()]
                .iter()
                .any(|p| p.to_string_lossy().to_lowercase().contains(part))
        };
        // Scoop writes these two files into each app folder, also outside of the default folder.
        let scoop_files = real.parent().is_some_and(|dir| {
            dir.join("install.json").is_file() && dir.join("manifest.json").is_file()
        });
        if has(r"\scoop\apps\") || scoop_files {
            Self::Scoop
        } else if has(r"\winget\packages\") || has(r"\winget\links\") {
            Self::WinGet
        } else {
            Self::User
        }
    }

    pub fn update_command(self) -> Option<&'static str> {
        match self {
            Self::User => None,
            Self::Scoop => Some("scoop update wgd"),
            Self::WinGet => Some("winget upgrade --id D9theCoder.wgd"),
        }
    }
}

pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    let mut hash = [0u8; 32];
    let len = u32::try_from(data.len()).map_err(|_| "The file is too large".to_string())?;
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            data.as_ptr(),
            len,
            hash.as_mut_ptr(),
            hash.len() as u32,
        )
    };
    if status < 0 {
        return Err(format!("Windows could not calculate SHA-256 ({status:#x})"));
    }
    Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
}

fn expected_hash(sums: &str) -> Result<String, String> {
    sums.lines()
        .filter_map(|line| line.trim().split_once(char::is_whitespace))
        .find(|(_, name)| name.trim_start().trim_start_matches('*') == EXE_ASSET)
        .map(|(hash, _)| hash.to_ascii_lowercase())
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("{SUMS_ASSET} has no checksum for {EXE_ASSET}"))
}

/// Downloads the executable of `version` and checks its SHA-256.
pub fn download_update(
    net: &dyn Download,
    version: Version,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize, Option<usize>),
) -> Result<Vec<u8>, String> {
    let url =
        |asset| format!("https://github.com/{REPOSITORY}/releases/download/v{version}/{asset}");
    let sums = net.get(&url(SUMS_ASSET), MAX_SUMS_BYTES, cancel, &mut |_, _| {})?;
    let expected = expected_hash(&String::from_utf8_lossy(&sums))?;
    let exe = net.get(&url(EXE_ASSET), MAX_EXE_BYTES, cancel, on_progress)?;
    if sha256_hex(&exe)? != expected {
        return Err("The downloaded file is damaged: its SHA-256 checksum is wrong".to_string());
    }
    Ok(exe)
}

/// The previous executable, kept until the new one has started.
#[derive(Debug)]
pub struct Replaced {
    exe: PathBuf,
    old: PathBuf,
}

impl Replaced {
    pub fn roll_back(&self) -> Result<(), String> {
        let failed = with_suffix(&self.exe, ".wgd-failed");
        let _ = std::fs::remove_file(&failed);
        rename(&self.exe, &failed)?;
        rename(&self.old, &self.exe)?;
        let _ = std::fs::remove_file(&failed);
        Ok(())
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    PathBuf::from(name)
}

/// Virus scanners open new files for a moment, so a sharing error is tried again.
fn rename(from: &Path, to: &Path) -> Result<(), String> {
    const ATTEMPTS: u32 = 15;
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if attempt == ATTEMPTS => {
                return Err(format!("{} cannot be renamed: {e}", from.display()));
            }
            Err(_) => {
                attempt += 1;
                thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Replaces `exe` with `new_exe`. `probe` returns the version that a file reports about itself.
/// The new file is written next to `exe`, because other users can change a shared temporary folder
/// while wgd runs as Administrator.
pub fn replace_exe(
    exe: &Path,
    new_exe: &[u8],
    version: Version,
    current: Version,
    probe: &dyn Fn(&Path) -> Result<Version, String>,
) -> Result<Replaced, String> {
    if version <= current {
        return Err(format!("Version {version} is not newer than {current}"));
    }
    let dir = exe.parent().ok_or("The folder of wgd.exe is not known")?;
    let temp = TempFile(dir.join(format!("wgd-update-{}.exe", std::process::id())));
    let _ = std::fs::remove_file(&temp.0);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp.0)
        .and_then(|mut file| file.write_all(new_exe).and_then(|()| file.sync_all()))
        .map_err(|e| {
            format!(
                "wgd cannot write to its folder {} ({e}).\n\nMove wgd to a folder that you can change, use Restart as Admin, or download the new version from the release page",
                dir.display()
            )
        })?;

    {
        // No other process can change the file while this handle is open.
        let mut locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&temp.0)
            .map_err(|e| format!("The new version cannot be opened: {e}"))?;
        let mut written = Vec::new();
        std::io::Read::read_to_end(&mut locked, &mut written)
            .map_err(|e| format!("The new version cannot be read: {e}"))?;
        if written != new_exe {
            return Err("The new version changed on the disk".to_string());
        }
        let found = probe(&temp.0)?;
        if found != version {
            return Err(format!(
                "The downloaded file is version {found}, not {version}"
            ));
        }
    }

    let old = with_suffix(exe, OLD_SUFFIX);
    if old.exists() {
        std::fs::remove_file(&old).map_err(|e| {
            format!(
                "A file of the last update cannot be deleted: {} ({e}). Close every other wgd window and try again",
                old.display()
            )
        })?;
    }
    rename(exe, &old)?;
    if let Err(e) = rename(&temp.0, exe) {
        rename(&old, exe)?;
        return Err(e);
    }
    Ok(Replaced {
        exe: exe.to_path_buf(),
        old,
    })
}

/// Runs `file --version`. wgd is a GUI program, so the output needs a pipe.
pub fn probe_version(file: &Path) -> Result<Version, String> {
    const TIME_LIMIT: Duration = Duration::from_secs(15);
    let mut child = Command::new(file)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("The new version does not start: {e}"))?;
    let deadline = Instant::now() + TIME_LIMIT;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("The new version does not answer".to_string());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .strip_prefix("wgd ")
        .and_then(Version::parse)
        .ok_or_else(|| "The downloaded file is not wgd".to_string())
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn ready_event_name(installer_pid: u32) -> Vec<u16> {
    format!("Local\\wgd-update-ready-{installer_pid}")
        .encode_utf16()
        .chain([0])
        .collect()
}

/// Starts the new executable and waits until its window is open.
pub fn start_updated(exe: &Path, ctx: &UserContext) -> Result<(), String> {
    const TIME_LIMIT_MS: u32 = 30_000;
    let pid = std::process::id();
    let event = unsafe { CreateEventW(null(), 1, 0, ready_event_name(pid).as_ptr()) };
    if event.is_null() {
        return Err("Windows could not prepare the restart".to_string());
    }
    let event = Owned(event);
    let mut child = Command::new(exe)
        .arg("--user-profile")
        .arg(&ctx.user_profile)
        .arg(UPDATED_BY_OPTION)
        .arg(pid.to_string())
        .spawn()
        .map_err(|e| format!("The new version does not start: {e}"))?;
    let handles = [event.0, child.as_raw_handle() as HANDLE];
    let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, TIME_LIMIT_MS) };
    if result == WAIT_OBJECT_0 {
        return Ok(());
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("The new version did not start correctly".to_string())
}

/// Called when the window is open. After an update, `installer_pid` is the old version: this tells
/// it to exit. Then it deletes the previous executable, also one that an earlier start could not
/// delete.
pub fn confirm_started(exe: &Path, installer_pid: Option<u32>) {
    const EXIT_TIME_LIMIT_MS: u32 = 60_000;
    let old = with_suffix(exe, OLD_SUFFIX);
    let Some(installer_pid) = installer_pid else {
        let _ = std::fs::remove_file(old);
        return;
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, installer_pid);
        let event = OpenEventW(
            EVENT_MODIFY_STATE,
            0,
            ready_event_name(installer_pid).as_ptr(),
        );
        if !event.is_null() {
            SetEvent(event);
            CloseHandle(event);
        }
        let process = process as isize;
        thread::spawn(move || {
            if process != 0 {
                let process = Owned(process as HANDLE);
                WaitForSingleObject(process.0, EXIT_TIME_LIMIT_MS);
            }
            for _ in 0..50 {
                if !old.exists() || std::fs::remove_file(&old).is_ok() {
                    return;
                }
                thread::sleep(Duration::from_millis(200));
            }
        });
    }
}

/// Reads release files from a local folder. Tests and debug builds use it in place of GitHub.
pub struct FolderSource(pub PathBuf);

impl Download for FolderSource {
    fn get(
        &self,
        url: &str,
        max_bytes: usize,
        _cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(usize, Option<usize>),
    ) -> Result<Vec<u8>, String> {
        let name = url.rsplit('/').next().unwrap_or("");
        let name = name.split('?').next().unwrap_or("");
        let data = std::fs::read(self.0.join(name)).map_err(|e| format!("{name}: {e}"))?;
        if data.len() > max_bytes {
            return Err("The download is larger than expected, so it was stopped".to_string());
        }
        on_progress(data.len(), Some(data.len()));
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    const V1: Version = Version(0, 3, 1);
    const V2: Version = Version(0, 4, 0);

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static COUNTER: AtomicU32 = AtomicU32::new(0);
            let number = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("wgd-update-test-{}-{number}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let entries = std::fs::read_dir(&self.0).unwrap();
            let mut names: Vec<String> = entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn release(tag: &str, body: &str, assets: &[&str]) -> serde_json::Value {
        let assets: Vec<_> = assets
            .iter()
            .map(|a| serde_json::json!({ "name": a }))
            .collect();
        serde_json::json!({ "tag_name": tag, "body": body, "assets": assets })
    }

    fn newest(releases: &[serde_json::Value], current: Version) -> Option<Update> {
        let json = serde_json::to_vec(releases).unwrap();
        newest_update(&json, current).unwrap()
    }

    #[test]
    fn versions_compare_by_number_and_refuse_other_text() {
        assert_eq!(Version::parse("v0.3.1"), Some(V1));
        assert!(Version::parse("0.10.0").unwrap() > Version::parse("0.9.9").unwrap());
        for text in [
            "",
            "v",
            "1.2",
            "1.2.3.4",
            "1.2.3-rc1",
            "1.2.+3",
            "vv1.2.3",
            "1..3",
        ] {
            assert_eq!(Version::parse(text), None, "{text}");
        }
        assert_eq!(V1.to_string(), "0.3.1");
        assert!(Version::current() >= V1);
    }

    #[test]
    fn newest_complete_release_wins_and_older_ones_are_ignored() {
        let both = [EXE_ASSET, SUMS_ASSET];
        let fix = "## Fixes\n- **ui:** one ([abc](https://x))";
        let docs = "## Other changes\n- text";
        let mut draft = release("v9.0.0", fix, &both);
        draft["draft"] = true.into();
        let mut preview = release("v8.0.0", fix, &both);
        preview["prerelease"] = true.into();
        let list = [
            draft,
            preview,
            release("v0.6.0", fix, &[EXE_ASSET]),
            release("v0.4.0", docs, &both),
            release("v0.5.0", fix, &both),
            release("v0.3.1", fix, &both),
            release("nightly", fix, &both),
        ];
        let update = newest(&list, V1).unwrap();
        assert_eq!(update.version, Version(0, 5, 0));
        assert_eq!(
            update.notes,
            "Version 0.5.0\n\nFixes\n- one\n\nVersion 0.4.0\n\nOther changes\n- text"
        );
        assert!(update.worth_a_notice);

        assert_eq!(newest(&list, Version(0, 5, 0)), None);
        assert_eq!(newest(&list, Version(1, 0, 0)), None);
        // Only documentation changed: Help shows it, but there is no notice.
        let quiet = newest(&list[3..4], V1).unwrap();
        assert!(!quiet.worth_a_notice && !quiet.notes.contains("Version"));
        assert!(newest_update(b"{\"message\":\"rate limit\"}", V1).is_err());
    }

    #[test]
    fn notes_are_readable_without_markdown() {
        let notes = "\
A tool.

## New features

- **ui:** show `D:` and [a guide](https://x/y) for &lt;name&gt; ([1a2b3c4](https://github.com/x))

## How to install

- not a change

**Full Changelog**: https://github.com/x";
        let (text, app_changed) = readable_notes(notes);
        assert_eq!(text, "New features\n- show D: and a guide for <name>\n");
        assert!(app_changed);
        let link_only = "**Full Changelog**: https://github.com/x";
        assert_eq!(readable_notes(link_only), (String::new(), false));
        let list = [release("v0.4.0", link_only, &[EXE_ASSET, SUMS_ASSET])];
        let update = newest(&list, V1).unwrap();
        assert_eq!(update.notes, "This version has no release notes.");
        assert_eq!(plain_text("- open [ bracket"), "- open [ bracket");
    }

    #[test]
    fn check_runs_once_a_day_and_survives_a_wrong_clock() {
        assert!(check_is_due(0, 2_000_000_000));
        assert!(!check_is_due(
            1_000_000,
            1_000_000 + CHECK_INTERVAL_SECS - 1
        ));
        assert!(check_is_due(1_000_000, 1_000_000 + CHECK_INTERVAL_SECS));
        assert!(check_is_due(2_000_000, 1_000_000));
    }

    #[test]
    fn package_managers_keep_their_copies() {
        let of = |path: &str| InstalledBy::of(Path::new(path));
        assert_eq!(
            of(r"C:\Users\a\scoop\apps\wgd\current\wgd.exe"),
            InstalledBy::Scoop
        );
        let winget = r"C:\Users\a\AppData\Local\Microsoft\WinGet\Packages\D9theCoder.wgd_x\wgd.exe";
        assert_eq!(of(winget), InstalledBy::WinGet);
        assert_eq!(of(r"C:\Users\a\Downloads\wgd (1).exe"), InstalledBy::User);
        assert!(InstalledBy::User.update_command().is_none());

        let custom = Folder::new();
        let exe = custom.write("wgd.exe", "x");
        custom.write("install.json", "{}");
        assert_eq!(InstalledBy::of(&exe), InstalledBy::User);
        custom.write("manifest.json", "{}");
        assert_eq!(InstalledBy::of(&exe), InstalledBy::Scoop);
    }

    #[test]
    fn download_must_match_the_published_checksum() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let server = Folder::new();
        let source = FolderSource(server.0.clone());
        let get = || download_update(&source, V2, &AtomicBool::new(false), &mut |_, _| {});
        assert!(get().is_err());
        server.write(EXE_ASSET, "new version");
        let hash = sha256_hex(b"new version").unwrap().to_uppercase();
        server.write(SUMS_ASSET, format!("{hash} *{EXE_ASSET}\r\n"));
        assert_eq!(get().unwrap(), b"new version");

        server.write(EXE_ASSET, "changed on the way");
        assert!(get().unwrap_err().contains("checksum is wrong"));
        for sums in [
            format!("{hash}  other.exe"),
            format!("1234  {EXE_ASSET}"),
            String::new(),
        ] {
            server.write(SUMS_ASSET, sums);
            assert!(get().unwrap_err().contains("no checksum"));
        }
        server.write(SUMS_ASSET, vec![b'a'; MAX_SUMS_BYTES + 1]);
        assert!(get().unwrap_err().contains("larger than expected"));
    }

    #[test]
    fn replacement_keeps_the_old_file_until_the_new_one_works() {
        let folder = Folder::new();
        // The file can have any name.
        let exe = folder.write("my wgd.exe", "old");
        folder.write("my wgd.exe.wgd-old", "older");
        let replaced = replace_exe(&exe, b"new", V2, V1, &|file| {
            assert_eq!(std::fs::read(file).unwrap(), b"new");
            Ok(V2)
        })
        .unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(folder.names(), ["my wgd.exe", "my wgd.exe.wgd-old"]);

        replaced.roll_back().unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(folder.names(), ["my wgd.exe"]);

        folder.write("my wgd.exe.wgd-old", "old");
        confirm_started(&exe, None);
        assert_eq!(folder.names(), ["my wgd.exe"]);
    }

    #[test]
    fn a_failed_update_changes_nothing() {
        let folder = Folder::new();
        let exe = folder.write("wgd.exe", "old");
        let fails = |version, probe: Result<Version, String>, words: &str| {
            let error = replace_exe(&exe, b"new", version, V1, &|_| probe.clone()).unwrap_err();
            assert!(error.contains(words), "{error}");
            assert_eq!(std::fs::read(&exe).unwrap(), b"old");
            assert_eq!(folder.names(), ["wgd.exe"]);
        };
        fails(V1, Ok(V1), "is not newer");
        fails(Version(0, 2, 9), Ok(Version(0, 2, 9)), "is not newer");
        fails(V2, Ok(V1), "is version 0.3.1, not 0.4.0");
        fails(V2, Err("does not start".into()), "does not start");

        let missing = folder.0.join("no folder").join("wgd.exe");
        let error = replace_exe(&missing, b"new", V2, V1, &|_| Ok(V2)).unwrap_err();
        assert!(error.contains("Move wgd to a folder"), "{error}");
        assert!(probe_version(&exe).is_err());
    }
}
