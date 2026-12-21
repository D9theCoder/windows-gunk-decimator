use std::collections::HashSet;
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
use crate::core::context::UserContext;
use crate::core::engine::CleanupReport;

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
struct IgnoreFile {
    #[serde(default)]
    ignored_paths: Vec<String>,
}

pub struct UserState;

impl UserState {
    pub fn resolve_state_dir(exe_dir: Option<&Path>, ctx: &UserContext) -> PathBuf {
        if let Some(dir) = exe_dir {
            let probe = dir.join(format!(".wgd-write-probe-{}", std::process::id()));
            if std::fs::write(&probe, b"").is_ok() {
                let _ = std::fs::remove_file(&probe);
                return dir.to_path_buf();
            }
        }
        ctx.local_app_data.join("wgd")
    }

    pub fn load_ignore_list(dir: &Path) -> HashSet<String> {
        let path = dir.join("wgd-ignore.json");
        let Ok(content) = std::fs::read_to_string(&path) else {
            return HashSet::new();
        };
        let Ok(parsed) = serde_json::from_str::<IgnoreFile>(&content) else {
            return HashSet::new();
        };
        parsed
            .ignored_paths
            .into_iter()
            .map(|p| normalize_str(&p))
            .collect()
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
        let path = dir.join("wgd-ignore.json");
        std::fs::write(&path, json).map_err(|e| format!("Failed to write {}: {e}", path.display()))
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
            "windows-gunk-decimator (wgd) Cleanup Report\nTimestamp: {}\nElevated: {}\nDry Run: {}\nTotal Freed: {} bytes\nFiles Deleted: {}\nDirs Deleted: {}\nSkipped Locked: {}\nSkipped Blocked: {}\n\n",
            report.timestamp,
            report.is_elevated,
            report.dry_run,
            report.total_bytes_freed,
            report.total_files_deleted,
            report.total_dirs_deleted,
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
                "[{}] {} | freed={} bytes | files={} | dirs={} | locked={} | blocked={}\n",
                r.rule_id,
                r.name,
                r.bytes_freed,
                r.files_deleted,
                r.dirs_deleted,
                r.skipped_locked,
                r.skipped_blocked
            ));
            for err in &r.errors {
                txt.push_str(&format!("  ! {err}\n"));
            }
        }
        std::fs::write(&txt_path, txt)
            .map_err(|e| format!("Failed to write {}: {e}", txt_path.display()))?;

        Ok((json_path, txt_path))
    }
}
