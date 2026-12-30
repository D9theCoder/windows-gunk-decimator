//! Compacts the virtual disk of a registered WSL distro in place.
//!
//! This is the only code that changes a `.vhdx` file. It never deletes one, and it accepts only a
//! disk that WSL itself has registered for a distro.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_SHARING_VIOLATION, ERROR_SUCCESS,
    HANDLE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
};
use windows_sys::Win32::Storage::Vhd::{
    CompactVirtualDisk, GetVirtualDiskOperationProgress, OpenVirtualDisk,
    COMPACT_VIRTUAL_DISK_FLAG_NONE, OPEN_VIRTUAL_DISK_FLAG_NONE, VIRTUAL_DISK_ACCESS_METAOPS,
    VIRTUAL_DISK_PROGRESS, VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
    VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::IO::{CancelIoEx, OVERLAPPED};

use crate::core::blocklist::normalize_for_match;
use crate::core::fs_win32::get_attributes;
use crate::core::wsl::{WslExecutor, WslStep};

const LXSS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslDistro {
    pub name: String,
    pub disk: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShrinkReport {
    pub before: u64,
    pub after: u64,
    pub canceled: bool,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Lists the WSL 2 distros of the current user. Docker Desktop is left out, because it manages its
/// own disks.
pub fn registered_wsl_distros() -> Vec<WslDistro> {
    let mut distros = distros(true);
    distros.retain(|d| !d.name.to_ascii_lowercase().starts_with("docker-desktop"));
    distros
}

/// Also WSL 1 distros and the distro of Docker Desktop.
pub fn all_wsl_distros() -> Vec<WslDistro> {
    distros(false)
}

fn distros(version_2_only: bool) -> Vec<WslDistro> {
    let mut distros = Vec::new();
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wide(LXSS_KEY).as_ptr(),
            0,
            KEY_READ,
            &mut key,
        ) != 0
        {
            return distros;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let status = RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut len,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if status != 0 {
                break;
            }
            if !version_2_only || read_dword(key, &name, "Version") == Some(2) {
                distros.extend(read_distro(key, &name));
            }
        }
        RegCloseKey(key);
    }
    distros
}

unsafe fn read_distro(parent: HKEY, subkey: &[u16]) -> Option<WslDistro> {
    let name = read_string(parent, subkey, "DistributionName")?;
    let base = read_string(parent, subkey, "BasePath")?;
    let file =
        read_string(parent, subkey, "VhdFileName").unwrap_or_else(|| "ext4.vhdx".to_string());
    let base = base.strip_prefix(r"\\?\").unwrap_or(&base);
    Some(WslDistro {
        name,
        disk: Path::new(base).join(file),
    })
}

unsafe fn read_dword(key: HKEY, subkey: &[u16], value: &str) -> Option<u32> {
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = RegGetValueW(
        key,
        subkey.as_ptr(),
        wide(value).as_ptr(),
        RRF_RT_REG_DWORD,
        null_mut(),
        (&raw mut data).cast(),
        &mut size,
    );
    (status == 0).then_some(data)
}

unsafe fn read_string(key: HKEY, subkey: &[u16], value: &str) -> Option<String> {
    let mut data = [0u16; 1024];
    let mut size = size_of_val(&data) as u32;
    let status = RegGetValueW(
        key,
        subkey.as_ptr(),
        wide(value).as_ptr(),
        RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
        null_mut(),
        data.as_mut_ptr().cast(),
        &mut size,
    );
    if status != 0 {
        return None;
    }
    let len = data.iter().position(|&c| c == 0).unwrap_or(data.len());
    (len > 0).then(|| String::from_utf16_lossy(&data[..len]))
}

pub fn distro_of_disk<'a>(distros: &'a [WslDistro], disk: &Path) -> Option<&'a WslDistro> {
    let norm = normalize_for_match(disk);
    distros
        .iter()
        .find(|distro| normalize_for_match(&distro.disk) == norm)
}

/// Tells Linux to release its empty blocks. Without it, deleted files still look like data.
pub fn trim_step() -> WslStep {
    WslStep {
        label: "Release empty Linux blocks".to_string(),
        as_root: true,
        command: "sync; df -h /; fstrim -v /".to_string(),
    }
}

/// Releases the empty blocks in Linux, stops WSL, and compacts the disk of `distro`.
pub fn shrink_wsl_disk<E: WslExecutor>(
    exec: &E,
    distro: &WslDistro,
    cancel: &AtomicBool,
    on_line: &mut dyn FnMut(&str),
    on_progress: &mut dyn FnMut(u8),
) -> Result<ShrinkReport, String> {
    check_disk(&distro.disk)?;
    let step = trim_step();
    let problem = match exec.run_step(Some(&distro.name), &step, on_line) {
        Ok(0) => None,
        Ok(code) => Some(format!("exit code {code}")),
        Err(e) => Some(e),
    };
    if let Some(problem) = problem {
        on_line(&format!(
            "WARNING: Linux could not release its empty blocks ({problem}). wgd continues, but the disk can stay larger than necessary."
        ));
    }
    if !cancel.load(Ordering::Relaxed) {
        on_line("Stopping WSL (wsl --shutdown)...");
        // Opening the disk exclusively is the real check, so a failure here is only a warning.
        if let Err(e) = exec.shutdown() {
            on_line(&format!("WARNING: {e}"));
        }
    }
    compact_disk(&distro.disk, cancel, on_progress)
}

fn check_disk(disk: &Path) -> Result<(), String> {
    let attributes =
        get_attributes(disk).ok_or_else(|| format!("{} does not exist", disk.display()))?;
    if attributes & FILE_ATTRIBUTE_SPARSE_FILE != 0 {
        return Err(format!(
            "{} is in sparse mode, so WSL already shrinks it by itself",
            disk.display()
        ));
    }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!("{} is a link", disk.display()));
    }
    Ok(())
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Moves the used blocks together and cuts off the rest of the file. Linux data does not change.
/// Windows documents that an interrupted compaction is safe and can run again later.
pub fn compact_disk(
    disk: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u8),
) -> Result<ShrinkReport, String> {
    check_disk(disk)?;
    let size = || {
        std::fs::metadata(disk)
            .map(|m| m.len())
            .map_err(|e| format!("Cannot read {}: {e}", disk.display()))
    };
    let before = size()?;
    let Some(handle) = open_disk(disk, cancel)? else {
        return Ok(ShrinkReport {
            before,
            after: before,
            canceled: true,
        });
    };
    let status = unsafe { run_compaction(&handle, cancel, on_progress) };
    drop(handle);
    let after = size()?;
    match status {
        ERROR_SUCCESS | ERROR_OPERATION_ABORTED => Ok(ShrinkReport {
            before,
            after,
            canceled: status == ERROR_OPERATION_ABORTED,
        }),
        error => Err(format!("Windows could not compact the disk: {}", os(error))),
    }
}

/// Opens the disk exclusively. WSL needs some seconds to release it after a shutdown.
fn open_disk(disk: &Path, cancel: &AtomicBool) -> Result<Option<Handle>, String> {
    const ATTEMPTS: u32 = 20;
    let storage = VIRTUAL_STORAGE_TYPE {
        DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    let path = wide(&disk.to_string_lossy());
    for attempt in 1.. {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let mut handle: HANDLE = null_mut();
        let status = unsafe {
            OpenVirtualDisk(
                &storage,
                path.as_ptr(),
                VIRTUAL_DISK_ACCESS_METAOPS,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                null(),
                &mut handle,
            )
        };
        match status {
            ERROR_SUCCESS => return Ok(Some(Handle(handle))),
            ERROR_SHARING_VIOLATION if attempt < ATTEMPTS => {
                thread::sleep(Duration::from_millis(500));
            }
            ERROR_SHARING_VIOLATION => {
                return Err("The disk is still in use. Close WSL terminals and Docker Desktop, then try again".to_string());
            }
            error => return Err(format!("Cannot open {}: {}", disk.display(), os(error))),
        }
    }
    Ok(None)
}

unsafe fn run_compaction(
    disk: &Handle,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u8),
) -> u32 {
    let event = Handle(CreateEventW(null(), 1, 0, null()));
    let mut overlapped: OVERLAPPED = std::mem::zeroed();
    overlapped.hEvent = event.0;
    let status = CompactVirtualDisk(disk.0, COMPACT_VIRTUAL_DISK_FLAG_NONE, null(), &overlapped);
    if status != ERROR_IO_PENDING {
        return status;
    }
    let mut cancel_sent = false;
    // The driver writes to `overlapped` until the operation ends, also after a cancel request.
    loop {
        let mut progress: VIRTUAL_DISK_PROGRESS = std::mem::zeroed();
        let status = GetVirtualDiskOperationProgress(disk.0, &overlapped, &mut progress);
        if status != ERROR_SUCCESS {
            return status;
        }
        if progress.OperationStatus != ERROR_IO_PENDING {
            return progress.OperationStatus;
        }
        // The first values can be random, before Windows starts to count.
        let (current, total) = (progress.CurrentValue, progress.CompletionValue);
        if total > 0 && current <= total {
            on_progress((current as f64 * 100.0 / total as f64) as u8);
        }
        if cancel.load(Ordering::Relaxed) && !cancel_sent {
            cancel_sent = true;
            CancelIoEx(disk.0, &overlapped);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn os(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}
