use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE,
    INVALID_HANDLE_VALUE, SYSTEMTIME,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

use crate::core::blocklist::normalize_str;
use crate::core::choices::Choices;
use crate::core::context::UserContext;
use crate::core::engine::CleanupReport;
use crate::core::rule_store::OVERRIDES_FILE;
use crate::core::rules::EXTERNAL_RULES_FILE;

/// Decodes `wsl.exe` command stdout which on Windows is often UTF-16LE (with or without BOM)
/// containing interleaved null bytes. Falls back cleanly to UTF-8.
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let has_utf16_bom = bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE;
    let looks_utf16le = has_utf16_bom
        || (bytes.len() >= 4
            && bytes.len().is_multiple_of(2)
            && bytes.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() * 2 >= bytes.len() / 3);

    if looks_utf16le {
        let slice = if has_utf16_bom { &bytes[2..] } else { bytes };
        let u16s: Vec<u16> = slice
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .filter(|&c| c != 0)
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).replace('\0', "")
    }
}

/// Returns a set of lowercase running process executable names (e.g. `"chrome.exe"`).
pub fn list_running_processes() -> HashSet<String> {
    let mut names = HashSet::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return names;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                names.insert(name.to_ascii_lowercase());
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    names
}

/// Abstract service control interface so `ServiceGuard` can be tested with a mock without
/// touching real Windows services.
pub trait ServiceController {
    fn is_running(&self, name: &str) -> Result<bool, String>;
    fn stop_service(&self, name: &str) -> Result<(), String>;
    fn start_service(&self, name: &str) -> Result<(), String>;
}

struct ScHandleGuard(SC_HANDLE);
impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Strict allowlist of Windows services that `wgd` may temporarily pause during cleanup.
/// Prevents external rule packs from stopping arbitrary security or system services.
pub const ALLOWED_SERVICE_HOOKS: &[&str] = &["wuauserv", "bits", "dosvc"];

pub fn is_allowed_service_hook(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    ALLOWED_SERVICE_HOOKS
        .iter()
        .any(|allowed| *allowed == lower)
}

pub struct Win32ServiceController;

impl Win32ServiceController {
    fn query_state(svc: SC_HANDLE) -> Result<u32, String> {
        let mut ssp: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
        let mut needed: u32 = 0;
        let ok = unsafe {
            QueryServiceStatusEx(
                svc,
                SC_STATUS_PROCESS_INFO,
                &mut ssp as *mut _ as *mut u8,
                std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err("QueryServiceStatusEx failed".to_string());
        }
        Ok(ssp.dwCurrentState)
    }

    fn open_service(name: &str, access: u32) -> Result<(ScHandleGuard, ScHandleGuard), String> {
        if !is_allowed_service_hook(name) {
            return Err(format!(
                "Service '{name}' is not in the allowed service_hook allowlist"
            ));
        }
        let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
        if scm.is_null() {
            return Err("OpenSCManagerW failed (admin required)".to_string());
        }
        let scm_guard = ScHandleGuard(scm);
        let wide_name = to_wide_nul(name);
        let svc = unsafe { OpenServiceW(scm, wide_name.as_ptr(), access) };
        if svc.is_null() {
            return Err(format!("OpenServiceW failed for '{name}'"));
        }
        Ok((scm_guard, ScHandleGuard(svc)))
    }
}

impl ServiceController for Win32ServiceController {
    fn is_running(&self, name: &str) -> Result<bool, String> {
        let (_scm, svc) = Self::open_service(name, SERVICE_QUERY_STATUS)?;
        let state = Self::query_state(svc.0)?;
        Ok(state == SERVICE_RUNNING || state == SERVICE_START_PENDING)
    }

    fn stop_service(&self, name: &str) -> Result<(), String> {
        let (_scm, svc) = Self::open_service(name, SERVICE_QUERY_STATUS | SERVICE_STOP)?;
        let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        let ok = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_SERVICE_NOT_ACTIVE {
                return Ok(());
            }
            return Err(format!(
                "ControlService(STOP) failed for '{name}' (err={err})"
            ));
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let state = Self::query_state(svc.0)?;
            if state == SERVICE_STOPPED {
                return Ok(());
            }
            if state != SERVICE_STOP_PENDING && state != SERVICE_RUNNING {
                return Err(format!(
                    "Service '{name}' entered unexpected state {state} while stopping"
                ));
            }
            thread::sleep(Duration::from_millis(150));
        }
        Err(format!("Timed out stopping service '{name}'"))
    }

    fn start_service(&self, name: &str) -> Result<(), String> {
        let (_scm, svc) = Self::open_service(name, SERVICE_QUERY_STATUS | SERVICE_START)?;
        // Windows refuses to start a service that is still stopping.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Self::query_state(svc.0)? == SERVICE_STOP_PENDING && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(150));
        }
        let ok = unsafe { StartServiceW(svc.0, 0, std::ptr::null()) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_SERVICE_ALREADY_RUNNING {
                return Ok(());
            }
            return Err(format!("StartServiceW failed for '{name}' (err={err})"));
        }

        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let state = Self::query_state(svc.0)?;
            if state == SERVICE_RUNNING {
                return Ok(());
            }
            if state != SERVICE_START_PENDING && state != SERVICE_STOPPED {
                return Err(format!(
                    "Service '{name}' entered unexpected state {state} while starting"
                ));
            }
            thread::sleep(Duration::from_millis(150));
        }
        Err(format!("Timed out starting service '{name}'"))
    }
}

/// RAII + explicit-restore guard for Windows services.
/// Stops ONLY services that were running initially, and restarts them via explicit `restore()`
/// (required because release uses `panic = "abort"`) and `Drop` as secondary defense.
pub struct ServiceGuard<'a, C: ServiceController> {
    controller: &'a C,
    stopped: Vec<String>,
    pub errors: Vec<String>,
    restored: bool,
}

impl<'a, C: ServiceController> ServiceGuard<'a, C> {
    pub fn acquire(controller: &'a C, services: &[String]) -> Self {
        let mut stopped = Vec::new();
        let mut errors = Vec::new();

        for svc in services {
            match controller.is_running(svc) {
                Ok(true) => {
                    // Also restart it after an error: a stop that timed out can still finish later.
                    stopped.push(svc.clone());
                    if let Err(e) = controller.stop_service(svc) {
                        errors.push(format!("stop {svc}: {e}"));
                    }
                }
                Ok(false) => {
                    // Already stopped; leave stopped when restoring.
                }
                Err(e) => errors.push(format!("query {svc}: {e}")),
            }
        }

        Self {
            controller,
            stopped,
            errors,
            restored: false,
        }
    }

    pub fn stopped_services(&self) -> &[String] {
        &self.stopped
    }

    /// Restarts all services that this guard stopped, in reverse order.
    pub fn restore(&mut self) -> Vec<String> {
        if self.restored {
            return Vec::new();
        }
        self.restored = true;
        let mut restore_errors = Vec::new();
        for svc in self.stopped.iter().rev() {
            if let Err(e) = self.controller.start_service(svc) {
                let msg = format!("start {svc}: {e}");
                self.errors.push(msg.clone());
                restore_errors.push(msg);
            }
        }
        restore_errors
    }
}

impl<C: ServiceController> Drop for ServiceGuard<'_, C> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IgnoreFile {
    #[serde(default)]
    ignored_paths: Vec<String>,
}

const IGNORE_FILE: &str = "wgd-ignore.json";
const SETTINGS_FILE: &str = "wgd-settings.json";

/// Window preferences. `None` uses the default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub dark: Option<bool>,
    /// Window size at 96 DPI.
    pub window_size: Option<(i32, i32)>,
    pub maximized: bool,
    /// Title of the column. A number in `sort_column` of older versions is ignored.
    pub sort_by: Option<String>,
    pub sort_ascending: bool,
    pub show_empty: bool,
    /// Search folders for project build folders.
    pub project_folders: Vec<PathBuf>,
    /// Drives, WSL distros, and Docker that the user turned on or off. See `locations`.
    pub scan_locations: BTreeMap<String, bool>,
    pub show_log: bool,
    pub show_folders: bool,
    /// The window asks only once if the user wants the tutorial.
    pub tutorial_offered: bool,
    /// Ask GitHub for a new version when the window opens, at most once a day.
    pub check_updates: bool,
    /// Unix time in seconds of the last automatic check, also if it failed.
    pub last_update_check: u64,
    /// Items that the user selected or cleared.
    pub choices: Choices,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            dark: None,
            window_size: None,
            maximized: false,
            sort_by: None,
            sort_ascending: false,
            show_empty: false,
            project_folders: Vec::new(),
            scan_locations: BTreeMap::new(),
            show_log: false,
            show_folders: false,
            tutorial_offered: false,
            check_updates: true,
            last_update_check: 0,
            choices: Choices::default(),
        }
    }
}

/// Replaces the file in one step, so that a crash cannot leave half of it.
pub(crate) fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, content)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

/// Cleanups and previews in the history.
pub const MAX_LOGS: usize = 300;

pub struct UserState;

impl UserState {
    fn profile_state_dir(ctx: &UserContext) -> PathBuf {
        ctx.local_app_data.join("wgd")
    }

    /// Chooses the folder for new state. A standard and an elevated session must agree on it, so
    /// write access to the folder of `wgd.exe` alone cannot decide: elevation changes it.
    pub fn resolve_state_dir(exe_dir: Option<&Path>, ctx: &UserContext) -> PathBuf {
        let has_state = |dir: &Path| {
            [IGNORE_FILE, EXTERNAL_RULES_FILE, OVERRIDES_FILE]
                .iter()
                .any(|name| dir.join(name).is_file())
        };
        let profile_dir = Self::profile_state_dir(ctx);
        let Some(dir) = exe_dir else {
            return profile_dir;
        };
        if has_state(&profile_dir) || (ctx.is_elevated && !has_state(dir)) {
            return profile_dir;
        }
        let probe = dir.join(format!(".wgd-write-probe-{}", std::process::id()));
        if std::fs::write(&probe, b"").is_ok() {
            let _ = std::fs::remove_file(&probe);
            return dir.to_path_buf();
        }
        profile_dir
    }

    /// Every folder that can hold an ignore list for this user, without duplicates.
    pub fn ignore_dirs(
        exe_dir: Option<&Path>,
        state_dir: &Path,
        ctx: &UserContext,
    ) -> Vec<PathBuf> {
        let mut dirs = vec![state_dir.to_path_buf()];
        for dir in exe_dir
            .map(Path::to_path_buf)
            .into_iter()
            .chain([Self::profile_state_dir(ctx)])
        {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// Union of the ignore lists in `dirs`.
    pub fn load_ignore_lists(dirs: &[PathBuf]) -> Result<HashSet<String>, String> {
        let mut all = HashSet::new();
        for dir in dirs {
            all.extend(Self::load_ignore_list(dir)?);
        }
        Ok(all)
    }

    /// A missing file is an empty list. An unreadable file is an error, because an empty list would
    /// expose the ignored folders to the next cleanup.
    pub fn load_ignore_list(dir: &Path) -> Result<HashSet<String>, String> {
        let path = dir.join(IGNORE_FILE);
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
            Err(e) => return Err(format!("Failed to read {}: {e}", path.display())),
        };
        let parsed: IgnoreFile = serde_json::from_str(content.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("{} is not valid: {e}", path.display()))?;
        Ok(parsed
            .ignored_paths
            .into_iter()
            .map(|p| normalize_str(&p))
            .collect())
    }

    pub fn save_ignore_list(dir: &Path, ignored: &HashSet<String>) -> Result<(), String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create state dir {}: {e}", dir.display()))?;
        let mut sorted: Vec<String> = ignored.iter().cloned().collect();
        sorted.sort();
        let data = IgnoreFile {
            ignored_paths: sorted,
        };
        let json = serde_json::to_string_pretty(&data)
            .map_err(|e| format!("Failed to serialize ignore list: {e}"))?;
        write_atomic(&dir.join(IGNORE_FILE), &json)
    }

    /// Saves the full list in the first folder and drops removed entries from the other ones, which
    /// would bring them back at the next start.
    pub fn save_ignore_lists(dirs: &[PathBuf], ignored: &HashSet<String>) -> Result<(), String> {
        let Some((first, others)) = dirs.split_first() else {
            return Ok(());
        };
        Self::save_ignore_list(first, ignored)?;
        for dir in others {
            let old = Self::load_ignore_list(dir)?;
            let kept: HashSet<String> = old.intersection(ignored).cloned().collect();
            if kept.len() != old.len() {
                Self::save_ignore_list(dir, &kept)?;
            }
        }
        Ok(())
    }

    /// Settings are a convenience, so a damaged file only resets them.
    pub fn load_settings(dir: &Path) -> UiSettings {
        std::fs::read_to_string(dir.join(SETTINGS_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(dir: &Path, settings: &UiSettings) -> Result<(), String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create state dir {}: {e}", dir.display()))?;
        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| format!("Failed to serialize settings: {e}"))?;
        write_atomic(&dir.join(SETTINGS_FILE), &json)
    }

    pub fn local_timestamp_compact() -> String {
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut st) };
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }

    pub fn local_timestamp_iso() -> String {
        let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { GetLocalTime(&mut st) };
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }

    pub fn write_cleanup_log(
        dir: &Path,
        report: &CleanupReport,
    ) -> Result<(PathBuf, PathBuf), String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create log dir {}: {e}", dir.display()))?;
        let stamp = Self::local_timestamp_compact();
        let mut json_path = dir.join(format!("wgd-log-{stamp}.json"));
        let mut txt_path = dir.join(format!("wgd-log-{stamp}.txt"));
        for seq in 1u32..1000 {
            if !json_path.exists() && !txt_path.exists() {
                break;
            }
            json_path = dir.join(format!("wgd-log-{stamp}-{seq}.json"));
            txt_path = dir.join(format!("wgd-log-{stamp}-{seq}.txt"));
        }

        let json = serde_json::to_string_pretty(report)
            .map_err(|e| format!("Failed to serialize report: {e}"))?;
        std::fs::write(&json_path, json)
            .map_err(|e| format!("Failed to write {}: {e}", json_path.display()))?;

        let mut txt = String::new();
        txt.push_str(&format!(
            "windows-gunk-decimator (wgd) Cleanup Report\nTimestamp: {}\nElevated: {}\nDry Run: {}\nTotal Freed: {} bytes\nFiles Deleted: {}\nDirs Deleted: {}\nMoved to Recycle Bin: {} bytes\nFiles in Recycle Bin: {}\nSkipped Locked: {}\nSkipped Blocked: {}\n\n",
            report.timestamp,
            report.is_elevated,
            report.dry_run,
            report.total_bytes_freed,
            report.total_files_deleted,
            report.total_dirs_deleted,
            report.total_bytes_recycled,
            report.total_files_recycled,
            report.total_skipped_locked,
            report.total_skipped_blocked
        ));
        for d in &report.drive_deltas {
            txt.push_str(&format!(
                "Drive {} free: {} -> {} bytes ({:+})\n",
                d.root, d.free_before, d.free_after, d.delta_bytes
            ));
        }
        for r in &report.results {
            txt.push_str(&format!(
                "[{}] {} | freed={} bytes | files={} | dirs={} | recycled={} bytes | locked={} | blocked={}\n",
                r.rule_id,
                r.name,
                r.bytes_freed,
                r.files_deleted,
                r.dirs_deleted,
                r.bytes_recycled,
                r.skipped_locked,
                r.skipped_blocked
            ));
            for err in &r.errors {
                txt.push_str(&format!("  ! {err}\n"));
            }
            for entry in &r.recycled {
                txt.push_str(&format!("  In the Recycle Bin: {}\n", entry.from.display()));
            }
        }
        std::fs::write(&txt_path, txt)
            .map_err(|e| format!("Failed to write {}: {e}", txt_path.display()))?;

        Self::remove_old_logs(dir);
        Ok((json_path, txt_path))
    }

    /// Keeps the newest runs, so that the folder does not grow forever.
    fn remove_old_logs(dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut runs: Vec<(String, u32)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let stem = name.strip_prefix("wgd-log-")?.strip_suffix(".json")?;
                let stamp = stem.get(..15)?;
                let number = match stem[15..].strip_prefix('-') {
                    Some(number) => number.parse().ok()?,
                    None if stem.len() == 15 => 0,
                    None => return None,
                };
                Some((stamp.to_string(), number))
            })
            .collect();
        runs.sort_unstable_by(|a, b| b.cmp(a));
        for (stamp, number) in runs.into_iter().skip(MAX_LOGS) {
            let end = if number == 0 {
                String::new()
            } else {
                format!("-{number}")
            };
            for extension in ["json", "txt"] {
                let _ = std::fs::remove_file(dir.join(format!("wgd-log-{stamp}{end}.{extension}")));
            }
        }
    }
}
