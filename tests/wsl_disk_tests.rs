//! Compaction tests on small virtual disks that Windows creates in a temporary folder.

use std::cell::RefCell;
use std::fs;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;

use windows_gunk_decimator::core::wsl::{WslExecutor, WslStep};
use windows_gunk_decimator::core::wsl_disk::{
    compact_disk, distro_of_disk, shrink_wsl_disk, WslDistro,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Storage::Vhd::{
    CreateVirtualDisk, CREATE_VIRTUAL_DISK_FLAG_FULL_PHYSICAL_ALLOCATION,
    CREATE_VIRTUAL_DISK_FLAG_NONE, CREATE_VIRTUAL_DISK_PARAMETERS, CREATE_VIRTUAL_DISK_VERSION_1,
    VIRTUAL_DISK_ACCESS_ALL, VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_VHD,
    VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
};

const MB: usize = 1024 * 1024;
const DISK: usize = 32 * MB;

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("wgd-disk-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// With `source`, the new disk gets a copy of its content. A fixed `.vhd` starts with the raw data.
fn create_disk(path: &Path, source: Option<&Path>, fixed: bool) {
    let wide = |p: &Path| -> Vec<u16> { p.to_string_lossy().encode_utf16().chain([0]).collect() };
    let source = source.map(wide);
    let (device, flags) = if fixed {
        (
            VIRTUAL_STORAGE_TYPE_DEVICE_VHD,
            CREATE_VIRTUAL_DISK_FLAG_FULL_PHYSICAL_ALLOCATION,
        )
    } else {
        (
            VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            CREATE_VIRTUAL_DISK_FLAG_NONE,
        )
    };
    let storage = VIRTUAL_STORAGE_TYPE {
        DeviceId: device,
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    let mut parameters = CREATE_VIRTUAL_DISK_PARAMETERS {
        Version: CREATE_VIRTUAL_DISK_VERSION_1,
        ..Default::default()
    };
    let v1 = unsafe { &mut parameters.Anonymous.Version1 };
    v1.SectorSizeInBytes = 512;
    v1.BlockSizeInBytes = if fixed { 0 } else { MB as u32 };
    match &source {
        Some(source) => v1.SourcePath = source.as_ptr(),
        None => v1.MaximumSize = DISK as u64,
    }
    let mut handle: HANDLE = null_mut();
    let status = unsafe {
        CreateVirtualDisk(
            &storage,
            wide(path).as_ptr(),
            VIRTUAL_DISK_ACCESS_ALL,
            null_mut(),
            flags,
            0,
            &parameters,
            null(),
            &mut handle,
        )
    };
    assert_eq!(
        status,
        0,
        "{}",
        std::io::Error::from_raw_os_error(status as i32)
    );
    unsafe { CloseHandle(handle) };
}

/// Makes a disk with data in all blocks, then empties the first `freed` MB inside the file, as
/// deleted Linux files do. Returns the disk and its expected content.
fn disk_with_free_space(folder: &Folder, freed: usize) -> (PathBuf, Vec<u8>) {
    let raw = folder.0.join("raw.vhd");
    create_disk(&raw, None, true);
    let mut content: Vec<u8> = (0..DISK / 8)
        .flat_map(|i| (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15).to_le_bytes())
        .collect();
    let file = fs::OpenOptions::new().write(true).open(&raw).unwrap();
    file.seek_write(&content, 0).unwrap();
    drop(file);

    let disk = folder.0.join("ext4.vhdx");
    create_disk(&disk, Some(&raw), false);
    let stored = fs::read(&disk).unwrap();
    let file = fs::OpenOptions::new().write(true).open(&disk).unwrap();
    for block in 0..freed {
        let wanted = &content[block * MB..(block + 1) * MB];
        let at = (0..stored.len() / MB)
            .map(|i| i * MB)
            .find(|&at| stored.get(at..at + MB) == Some(wanted))
            .unwrap();
        file.seek_write(&vec![0; MB], at as u64).unwrap();
    }
    content[..freed * MB].fill(0);
    (disk, content)
}

fn read_disk(folder: &Folder, disk: &Path) -> Vec<u8> {
    let copy = folder.0.join("copy.vhd");
    create_disk(&copy, Some(disk), true);
    let mut data = fs::read(copy).unwrap();
    data.truncate(DISK);
    data
}

#[test]
fn compaction_returns_free_space_and_keeps_all_data() {
    let folder = Folder::new("compact");
    let (disk, content) = disk_with_free_space(&folder, 20);
    let report = compact_disk(&disk, &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert!(!report.canceled);
    assert_eq!(report.after, fs::metadata(&disk).unwrap().len());
    assert!(report.before - report.after >= 18 * MB as u64, "{report:?}");
    assert!(read_disk(&folder, &disk) == content);
}

#[test]
fn compaction_refuses_a_disk_in_use_and_obeys_stop() {
    let folder = Folder::new("inuse");
    let (disk, content) = disk_with_free_space(&folder, 4);
    let user = fs::OpenOptions::new().read(true).write(true).open(&disk);
    let cancel = AtomicBool::new(true);
    let report = compact_disk(&disk, &cancel, &mut |_| {}).unwrap();
    assert!(report.canceled && report.before == report.after);
    let blocked = compact_disk(&disk, &AtomicBool::new(false), &mut |_| {});
    assert!(blocked.unwrap_err().contains("in use"));
    drop(user);
    assert!(read_disk(&folder, &disk) == content);
    assert!(compact_disk(&folder.0.join("none.vhdx"), &cancel, &mut |_| {}).is_err());
}

struct MockWsl {
    exit_code: i32,
    calls: RefCell<Vec<String>>,
}

impl WslExecutor for MockWsl {
    fn run_step(
        &self,
        distro: Option<&str>,
        step: &WslStep,
        _: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        assert!(step.as_root);
        let call = format!("{}: {}", distro.unwrap(), step.command);
        self.calls.borrow_mut().push(call);
        Ok(self.exit_code)
    }

    fn shutdown(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("shutdown".to_string());
        Ok(())
    }
}

#[test]
fn shrink_trims_then_stops_wsl_then_compacts() {
    // Without virtualization, Linux cannot start. The compaction still works then.
    for exit_code in [0, 1] {
        let folder = Folder::new(&format!("shrink{exit_code}"));
        let (disk, _) = disk_with_free_space(&folder, 8);
        let distro = WslDistro {
            name: "Test".to_string(),
            disk,
        };
        let wsl = MockWsl {
            exit_code,
            calls: RefCell::default(),
        };
        let mut lines = Vec::new();
        let report = shrink_wsl_disk(
            &wsl,
            &distro,
            &AtomicBool::new(false),
            &mut |line| lines.push(line.to_string()),
            &mut |_| {},
        )
        .unwrap();
        assert!(report.after < report.before);
        let calls = wsl.calls.borrow();
        assert!(calls[0].starts_with("Test: ") && calls[0].contains("fstrim"));
        assert_eq!(calls[1..], ["shutdown"]);
        let warned = lines.iter().any(|line| line.starts_with("WARNING"));
        assert_eq!(warned, exit_code != 0);
    }
}

#[test]
fn only_a_registered_disk_belongs_to_a_distro() {
    let distros = [WslDistro {
        name: "Ubuntu".to_string(),
        disk: PathBuf::from(r"C:\wsl\ubuntu\ext4.vhdx"),
    }];
    let find = |path: &str| distro_of_disk(&distros, Path::new(path)).is_some();
    assert!(find(r"c:\WSL\ubuntu\EXT4.vhdx"));
    assert!(!find(r"C:\wsl\other\ext4.vhdx"));
}
