//! The Recycle Bin of Windows, and the way back from it. An entry that the bin cannot take stays
//! where it is.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use windows::core::{implement, Error, Ref, Result as ComResult, HRESULT, PCWSTR};
use windows::Win32::Foundation::{E_ABORT, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOF_NO_UI,
    SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeNameForVolumeMountPointW, MoveFileExW,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
};
use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};

use crate::core::blocklist::{has_parent_traversal, normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::load_cleanup_reports;
use crate::core::engine::drive_letter;
use crate::core::fs_win32::{
    blocked_reason, canonical_path, get_attributes, strip_extended_prefix, to_extended_wide,
};

const DRIVE_FIXED: u32 = 3;
const VOLUMES_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
const POLICIES_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

/// Takes complete files and folders in a way that the user can undo.
pub trait Trash {
    /// `length` is the length of all files in `path`. Returns the new place.
    fn take(&self, path: &Path, length: u64) -> Result<PathBuf, Refusal>;

    /// Like `take` for each entry. The result has the same order.
    fn take_all(&self, entries: &[(PathBuf, u64)]) -> Vec<Result<PathBuf, Refusal>> {
        entries.iter().map(|(p, len)| self.take(p, *len)).collect()
    }
}

/// The reason why an entry stays where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    InUse,
    NoRoom,
    Other(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InUse => f.write_str("an app uses it, or wgd does not have the rights"),
            Self::NoRoom => f.write_str("the Recycle Bin has no place for it"),
            Self::Other(text) => f.write_str(text),
        }
    }
}

/// An entry that wgd moved to the bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recycled {
    pub from: PathBuf,
    pub to: PathBuf,
}

/// Use it only on the thread that opened it.
pub struct RecycleBin {
    room: RefCell<HashMap<char, u64>>,
    _one_thread: PhantomData<*const ()>,
}

impl RecycleBin {
    pub fn open() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            room: RefCell::default(),
            _one_thread: PhantomData,
        })
    }
}

impl Drop for RecycleBin {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

impl Trash for RecycleBin {
    fn take(&self, path: &Path, length: u64) -> Result<PathBuf, Refusal> {
        self.reserve(path, length)?;
        let outcome = Outcome::default();
        let started = unsafe { delete_to_bin(&[(path, &outcome)]) };
        let result = finish(&outcome).unwrap_or_else(|| {
            Err(match started {
                Err(e) => refusal(e.code()),
                Ok(()) => Refusal::Other("Windows did not move it".to_string()),
            })
        });
        if result.is_err() {
            self.give_back(path, length);
        }
        result
    }

    /// One operation of the shell for all entries, because its start takes most of the time.
    fn take_all(&self, entries: &[(PathBuf, u64)]) -> Vec<Result<PathBuf, Refusal>> {
        let reserved: Vec<Result<Outcome, Refusal>> = entries
            .iter()
            .map(|(path, length)| self.reserve(path, *length).map(|()| Outcome::default()))
            .collect();
        let batch: Vec<(&Path, &Outcome)> = entries
            .iter()
            .zip(&reserved)
            .filter_map(|((path, _), outcome)| Some((path.as_path(), outcome.as_ref().ok()?)))
            .collect();
        if !batch.is_empty() {
            // Each entry has its own result, so the result of the whole operation adds nothing.
            let _ = unsafe { delete_to_bin(&batch) };
        }
        entries
            .iter()
            .zip(&reserved)
            .map(|((path, length), outcome)| {
                let result = finish(outcome.as_ref().map_err(Clone::clone)?);
                if !matches!(result, Some(Ok(_))) {
                    self.give_back(path, *length);
                }
                // The operation can stop before it gets to an entry.
                result.unwrap_or_else(|| self.take(path, *length))
            })
            .collect()
    }
}

impl RecycleBin {
    /// Windows permanently deletes an entry that is larger than the bin, and it removes older
    /// entries from a full bin. It does both without a question, so this check comes first.
    fn reserve(&self, path: &Path, length: u64) -> Result<(), Refusal> {
        let letter = drive_letter(path).ok_or(Refusal::NoRoom)?;
        let mut rooms = self.room.borrow_mut();
        let room = rooms.entry(letter).or_insert_with(|| room_on_drive(letter));
        if length >= *room {
            return Err(Refusal::NoRoom);
        }
        *room -= length;
        Ok(())
    }

    fn give_back(&self, path: &Path, length: u64) {
        let mut rooms = self.room.borrow_mut();
        if let Some(room) = drive_letter(path).and_then(|letter| rooms.get_mut(&letter)) {
            *room += length;
        }
    }
}

type Outcome = Arc<Mutex<Option<Result<PathBuf, Refusal>>>>;

fn lock(outcome: &Outcome) -> MutexGuard<'_, Option<Result<PathBuf, Refusal>>> {
    outcome.lock().unwrap_or_else(PoisonError::into_inner)
}

fn finish(outcome: &Outcome) -> Option<Result<PathBuf, Refusal>> {
    lock(outcome).take()
}

unsafe fn delete_to_bin(entries: &[(&Path, &Outcome)]) -> ComResult<()> {
    let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
    operation.SetOperationFlags(FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD)?;
    for (path, outcome) in entries {
        let plain = strip_extended_prefix(path);
        let name = wide(&plain.to_string_lossy().replace('/', "\\"));
        let queued = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None).and_then(
            |item: IShellItem| {
                let watch: IFileOperationProgressSink = Watch(Arc::clone(outcome)).into();
                operation.DeleteItem(&item, &watch)
            },
        );
        if let Err(e) = queued {
            *lock(outcome) = Some(Err(refusal(e.code())));
        }
    }
    operation.PerformOperations()
}

fn refusal(code: HRESULT) -> Refusal {
    // The last four are the codes of the shell for the same two problems.
    const IN_USE: [u32; 6] = [
        0x8007_0020,
        0x8007_0005,
        0x8027_0021,
        0x8027_0022,
        0x8027_0027,
        0x8027_0028,
    ];
    let code = code.0 as u32;
    if IN_USE.contains(&code) {
        Refusal::InUse
    } else {
        Refusal::Other(format!("the Recycle Bin did not take it (0x{code:08X})"))
    }
}

/// Stops the operation if the drive has no bin, because Windows would then delete permanently.
#[implement(IFileOperationProgressSink)]
struct Watch(Outcome);

impl IFileOperationProgressSink_Impl for Watch_Impl {
    fn PreDeleteItem(&self, flags: u32, _item: Ref<IShellItem>) -> ComResult<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0 {
            return Ok(());
        }
        *lock(&self.0) = Some(Err(Refusal::NoRoom));
        Err(Error::from(E_ABORT))
    }

    fn PostDeleteItem(
        &self,
        _flags: u32,
        _item: Ref<IShellItem>,
        result: HRESULT,
        created: Ref<IShellItem>,
    ) -> ComResult<()> {
        let mut outcome = lock(&self.0);
        if outcome.is_some() {
            return Ok(());
        }
        *outcome = Some(match (result.is_ok(), created.as_ref()) {
            (true, Some(item)) => Ok(file_path(item).unwrap_or_default()),
            (true, None) => Err(Refusal::Other(
                "Windows removed it without the Recycle Bin".to_string(),
            )),
            (false, _) => Err(refusal(result)),
        });
        Ok(())
    }

    fn StartOperations(&self) -> ComResult<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> ComResult<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> ComResult<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> ComResult<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> ComResult<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> ComResult<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> ComResult<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> ComResult<()> {
        Ok(())
    }
}

fn file_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn registry_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(value)
}

fn policy(name: &str) -> Option<u32> {
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
        .into_iter()
        .find_map(|hive| registry_dword(hive, POLICIES_KEY, name))
}

/// Bytes that the bin of a drive can take before Windows removes older entries from it. 0 if the
/// drive has no bin.
pub fn room_on_drive(letter: char) -> u64 {
    let root = wide(&format!("{letter}:\\"));
    if policy("NoRecycleFiles") == Some(1) || unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED
    {
        return 0;
    }
    let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHQUERYRBINFO>() as u32;
    if unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) } != S_OK.0 {
        return 0;
    }
    capacity(&root).saturating_sub(u64::try_from(info.i64Size).unwrap_or(0))
}

/// The size that the user or a policy set.
fn capacity(root: &[u16]) -> u64 {
    let mut total = 0u64;
    unsafe {
        GetDiskFreeSpaceExW(root.as_ptr(), null_mut(), &mut total, null_mut());
    }
    let limit = policy("RecycleBinSize").map_or(total, |percent| total / 100 * u64::from(percent));
    let mut volume = [0u16; 64];
    let named = unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), volume.len() as u32)
    } != 0;
    let volume = String::from_utf16_lossy(&volume);
    let id = volume
        .split_once('{')
        .and_then(|(_, rest)| rest.split_once('}'))
        .map(|(id, _)| id);
    if let (true, Some(id)) = (named, id) {
        let key = format!(r"{VOLUMES_KEY}\{{{id}}}");
        if registry_dword(HKEY_CURRENT_USER, &key, "NukeOnDelete") == Some(1) {
            return 0;
        }
        if let Some(mb) = registry_dword(HKEY_CURRENT_USER, &key, "MaxCapacity") {
            return (u64::from(mb) * 1024 * 1024).min(limit);
        }
    }
    // The bin of this drive was never used. Windows starts with a little more than 5% of the drive.
    (total / 20).min(limit)
}

/// Finds the last cleanup in `history` (newest first) that can still be undone.
pub fn last_undoable(state_dir: &Path) -> Option<(String, Vec<Recycled>)> {
    load_cleanup_reports(state_dir)
        .into_iter()
        .find_map(|report| {
            let entries: Vec<Recycled> = report
                .results
                .into_iter()
                .flat_map(|result| result.recycled)
                .filter(|entry| is_in_bin(entry) && get_attributes(&entry.to).is_some())
                .collect();
            (!entries.is_empty()).then_some((report.timestamp, entries))
        })
}

/// The log is a normal file, so do not trust its paths.
fn is_in_bin(entry: &Recycled) -> bool {
    let to = normalize_for_match(&entry.to);
    let name = to.rsplit('\\').next().unwrap_or_default();
    to.get(1..)
        .is_some_and(|rest| rest.starts_with(r":\$recycle.bin\"))
        && to.split('\\').count() == 4
        && name.starts_with("$r")
        && drive_letter(&entry.from) == drive_letter(&entry.to)
}

/// Moves the entries back. An entry stays in the bin if something new is in its old place. Returns
/// the number of restored entries and the problems.
pub fn restore(entries: &[Recycled], ctx: &UserContext) -> (usize, Vec<String>) {
    let blocklist = HardBlocklist::from_context(ctx);
    let mut restored = 0;
    let mut problems = Vec::new();
    for entry in entries {
        match restore_entry(entry, ctx, &blocklist) {
            Ok(()) => restored += 1,
            Err(e) => problems.push(format!("{}: {e}", entry.from.display())),
        }
    }
    (restored, problems)
}

fn restore_entry(
    entry: &Recycled,
    ctx: &UserContext,
    blocklist: &HardBlocklist,
) -> Result<(), String> {
    if !is_in_bin(entry) || has_parent_traversal(&entry.from.to_string_lossy()) {
        return Err("it is not an entry of the Recycle Bin".to_string());
    }
    let parent = entry.from.parent().ok_or("it has no folder")?;
    // Personal data goes back into protected folders of the profile. All others must be free.
    let profile = canonical_path(&ctx.user_profile);
    let real = canonical_path(first_existing(parent));
    if !real.starts_with(&profile) && blocked_reason(blocklist, &entry.from, false).is_some() {
        return Err("its folder is protected".to_string());
    }
    std::fs::create_dir_all(extended(parent)).map_err(|e| e.to_string())?;
    let (from, to) = (to_extended_wide(&entry.to), to_extended_wide(&entry.from));
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(match unsafe { GetLastError() } {
            ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS => {
                "there is a new one, so the old one stays in the Recycle Bin".to_string()
            }
            code => format!("Windows error {code}"),
        });
    }
    if let Some(info) = info_file(&entry.to) {
        let _ = std::fs::remove_file(info);
    }
    Ok(())
}

fn first_existing(path: &Path) -> &Path {
    path.ancestors()
        .find(|p| get_attributes(p).is_some())
        .unwrap_or(path)
}

fn extended(path: &Path) -> PathBuf {
    let wide = to_extended_wide(path);
    let end = wide.len().saturating_sub(1);
    PathBuf::from(OsString::from_wide(&wide[..end]))
}

/// The bin keeps the old place of `$Rxyz` in `$Ixyz`.
fn info_file(content: &Path) -> Option<PathBuf> {
    let name = content.file_name()?.to_str()?;
    Some(content.with_file_name(format!("$I{}", name.strip_prefix("$R")?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// Uses the real bin with small files of its own and leaves nothing in it.
    #[test]
    fn the_bin_takes_complete_entries_and_gives_them_back() {
        let root = std::env::temp_dir().join(format!("wgd-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ctx = UserContext::synthetic_for_test(&root);
        let home = &ctx.user_profile;
        let deep = home
            .join("deep")
            .join("d".repeat(150))
            .join("e".repeat(150));
        for dir in [home.join(r"tree\sub"), home.join("open"), deep.clone()] {
            std::fs::create_dir_all(extended(&dir)).unwrap();
        }
        for file in [
            r"tree\sub\a.txt",
            "one.txt",
            r"open\used.txt",
            r"open\b.txt",
        ] {
            std::fs::write(home.join(file), file).unwrap();
        }
        std::fs::write(extended(&deep.join("f.txt")), "f").unwrap();
        if room_on_drive(drive_letter(&root).unwrap()) < 1 << 20 {
            eprintln!("skipped: this drive has no Recycle Bin");
            return;
        }

        let bin = RecycleBin::open().unwrap();
        let used = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(home.join(r"open\used.txt"))
            .unwrap();
        assert_eq!(bin.take(&home.join("open"), 20), Err(Refusal::InUse));
        assert!(home.join(r"open\used.txt").exists() && home.join(r"open\b.txt").exists());
        drop(used);
        assert_eq!(bin.take(&home.join("tree"), u64::MAX), Err(Refusal::NoRoom));
        assert!(home.join(r"tree\sub\a.txt").exists());

        let taken: Vec<Recycled> = ["tree", "one.txt", "deep"]
            .into_iter()
            .map(|name| Recycled {
                from: home.join(name),
                to: bin.take(&home.join(name), 100).unwrap(),
            })
            .collect();
        for entry in &taken {
            assert!(is_in_bin(entry), "{entry:?}");
            assert!(!entry.from.exists() && entry.to.exists());
            assert!(info_file(&entry.to).unwrap().exists());
        }

        // In a group, an entry in use stays complete, and all others move.
        let group: Vec<(PathBuf, u64)> = (0..6)
            .map(|n| {
                let dir = home.join(format!("group{n}"));
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("a.txt"), "a").unwrap();
                std::fs::write(dir.join("z.txt"), "z").unwrap();
                (dir, if n == 4 { u64::MAX } else { 2 })
            })
            .chain([(home.join("missing"), 0)])
            .collect();
        let used = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(group[2].0.join("z.txt"))
            .unwrap();
        let results = bin.take_all(&group);
        drop(used);
        assert_eq!(results[2], Err(Refusal::InUse));
        assert_eq!(results[4], Err(Refusal::NoRoom));
        assert!(matches!(results[6], Err(Refusal::Other(_))));
        assert_eq!(std::fs::read_dir(&group[2].0).unwrap().count(), 2);
        let moved: Vec<Recycled> = [0, 1, 3, 5]
            .into_iter()
            .map(|n| Recycled {
                from: group[n].0.clone(),
                to: results[n].clone().unwrap(),
            })
            .collect();
        assert!(moved.iter().all(|e| is_in_bin(e) && !e.from.exists()));
        assert_eq!(restore(&moved, &ctx), (4, Vec::new()));
        assert!(group[5].0.join("z.txt").exists());

        // Something new in the old place is never replaced.
        std::fs::write(home.join("one.txt"), "new").unwrap();
        let (restored, problems) = restore(&taken, &ctx);
        assert_eq!((restored, problems.len()), (2, 1), "{problems:?}");
        assert_eq!(std::fs::read(home.join("one.txt")).unwrap(), b"new");
        std::fs::remove_file(home.join("one.txt")).unwrap();
        assert_eq!(restore(&taken[1..2], &ctx).0, 1);
        assert_eq!(std::fs::read(home.join("one.txt")).unwrap(), b"one.txt");
        assert!(home.join(r"tree\sub\a.txt").exists());
        assert!(extended(&deep.join("f.txt")).exists());
        for entry in &taken {
            assert!(!entry.to.exists() && !info_file(&entry.to).unwrap().exists());
        }
        std::fs::remove_dir_all(extended(&root)).unwrap();
    }

    #[test]
    fn a_changed_log_cannot_move_other_files() {
        let root = std::env::temp_dir().join(format!("wgd-undo-{}", std::process::id()));
        let ctx = UserContext::synthetic_for_test(&root);
        let entry = |from: &str, to: &str| Recycled {
            from: PathBuf::from(from),
            to: PathBuf::from(to),
        };
        let bin = r"C:\$Recycle.Bin\S-1-5-21-1\$RABCDEF.dll";
        assert!(is_in_bin(&entry(r"C:\a\b.dll", bin)));
        for (from, to) in [
            (r"C:\a\b.dll", r"C:\Users\x\$RABCDEF.dll"),
            (r"C:\a\b.dll", r"C:\$Recycle.Bin\S-1-5-21-1\..\..\$Rx\y"),
            (r"C:\a\b.dll", r"C:\$Recycle.Bin\S-1-5-21-1\$IABCDEF.dll"),
            (r"D:\a\b.dll", bin),
        ] {
            assert!(!is_in_bin(&entry(from, to)), "{from} {to}");
        }
        for from in [r"C:\Windows\System32\x.dll", r"C:\Users\..\Windows\x.dll"] {
            let (restored, problems) = restore(&[entry(from, bin)], &ctx);
            assert_eq!((restored, problems.len()), (0, 1), "{from}");
        }
    }
}
