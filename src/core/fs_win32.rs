use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
    ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetFileAttributesW, GetFinalPathNameByHandleW, RemoveDirectoryW,
    SetFileAttributesW, SetFileInformationByHandle, FileDispositionInfoEx, DELETE,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_ATTRIBUTES,
    OPEN_EXISTING, VOLUME_NAME_DOS, WIN32_FIND_DATAW,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};

pub const MAX_ERROR_SAMPLES: usize = 25;

struct FindHandle(HANDLE);
impl Drop for FindHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            unsafe {
                FindClose(self.0);
            }
        }
    }
}

struct FileHandle(HANDLE);
impl Drop for FileHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE && !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_reparse: bool,
    pub size: u64,
    pub mtime: u64,
    pub attrs: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub skipped_blocked: u64,
    pub timed_out: bool,
}

impl ScanStats {
    pub fn merge(&mut self, other: ScanStats) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files = self.files.saturating_add(other.files);
        self.dirs = self.dirs.saturating_add(other.dirs);
        self.skipped_blocked = self.skipped_blocked.saturating_add(other.skipped_blocked);
        self.timed_out |= other.timed_out;
    }
}

#[derive(Debug, Clone, Default)]
pub struct DeleteStats {
    pub bytes_freed: u64,
    pub files_deleted: u64,
    pub dirs_deleted: u64,
    pub skipped_locked: u64,
    pub skipped_blocked: u64,
    pub errors: Vec<String>,
}

impl DeleteStats {
    pub fn merge(&mut self, other: DeleteStats) {
        self.bytes_freed = self.bytes_freed.saturating_add(other.bytes_freed);
        self.files_deleted = self.files_deleted.saturating_add(other.files_deleted);
        self.dirs_deleted = self.dirs_deleted.saturating_add(other.dirs_deleted);
        self.skipped_locked = self.skipped_locked.saturating_add(other.skipped_locked);
        self.skipped_blocked = self.skipped_blocked.saturating_add(other.skipped_blocked);
        for err in other.errors {
            if self.errors.len() < MAX_ERROR_SAMPLES {
                self.errors.push(err);
            } else {
                break;
            }
        }
    }

    pub fn push_error(&mut self, msg: String) {
        if self.errors.len() < MAX_ERROR_SAMPLES {
            self.errors.push(msg);
        }
    }
}

/// Converts a path to a null-terminated UTF-16 extended-length Win32 path (`\\?\...` or `\\?\UNC\...`).
/// Preserves reserved DOS filenames (such as `NUL`, `CON`, `AUX`) and trailing dots/spaces.
pub fn to_extended_wide(path: &Path) -> Vec<u16> {
    let raw = path.to_string_lossy();
    let normalized = raw.replace('/', "\\");

    let extended = if normalized.starts_with(r"\\?\") {
        normalized
    } else if let Some(unc_rest) = normalized.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc_rest}")
    } else if is_drive_abs(&normalized) {
        format!(r"\\?\{normalized}")
    } else if let Ok(cwd) = std::env::current_dir() {
        let joined = cwd.join(path).to_string_lossy().replace('/', "\\");
        if let Some(unc_rest) = joined.strip_prefix(r"\\") {
            format!(r"\\?\UNC\{unc_rest}")
        } else {
            format!(r"\\?\{joined}")
        }
    } else {
        format!(r"\\?\{normalized}")
    };

    extended.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn strip_extended_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| s.strip_prefix(r"\\?\unc\"))
    {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn is_drive_abs(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

fn wide_to_string_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn is_dot_or_dotdot(buf: &[u16]) -> bool {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    matches!(&buf[..len], [46] | [46, 46])
}

fn is_excluded(path: &Path, excludes: &[String]) -> bool {
    if excludes.is_empty() {
        return false;
    }
    let norm = normalize_for_match(path);
    excludes.iter().any(|ex| {
        norm == *ex
            || (norm.len() > ex.len() && norm.starts_with(ex) && norm.as_bytes()[ex.len()] == b'\\')
    })
}

pub fn get_attributes(path: &Path) -> Option<u32> {
    let wide = to_extended_wide(path);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        None
    } else {
        Some(attrs)
    }
}

pub fn file_size_exact(path: &Path) -> Option<u64> {
    let wide = to_extended_wide(path);
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            wide.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let _guard = FindHandle(handle);
    Some(((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64))
}

pub fn is_reparse_point(attrs: u32) -> bool {
    (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

pub fn read_dir_win32(dir: &Path) -> Result<Vec<DirEntryInfo>, u32> {
    let mut pattern_path = dir.to_path_buf();
    pattern_path.push("*");
    let wide_pattern = to_extended_wide(&pattern_path);

    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            wide_pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut c_void,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            return Ok(Vec::new());
        }
        return Err(err);
    }

    let _guard = FindHandle(handle);
    let mut entries = Vec::new();

    loop {
        if !is_dot_or_dotdot(&data.cFileName) {
            let name = wide_to_string_nul(&data.cFileName);
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
            let is_reparse = is_reparse_point(attrs);
            let size = if is_dir {
                0
            } else {
                ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64)
            };
            let mtime = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32)
                | (data.ftLastWriteTime.dwLowDateTime as u64);
            entries.push(DirEntryInfo {
                path: dir.join(&name),
                name,
                is_dir,
                is_reparse,
                size,
                mtime,
                attrs,
            });
        }

        let next_ok = unsafe { FindNextFileW(handle, &mut data) };
        if next_ok == 0 {
            break;
        }
    }

    Ok(entries)
}

/// Resolves the final target path of a symlink or junction without recursing into its contents.
pub fn resolve_reparse_target(path: &Path) -> Option<PathBuf> {
    let wide = to_extended_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let _guard = FileHandle(handle);

    let mut buf = vec![0u16; 1024];
    let needed = unsafe {
        GetFinalPathNameByHandleW(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
        )
    };
    if needed == 0 {
        return None;
    }
    let final_len = if needed as usize >= buf.len() {
        buf.resize(needed as usize + 1, 0);
        unsafe {
            GetFinalPathNameByHandleW(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
            )
        }
    } else {
        needed
    };
    if final_len == 0 || final_len as usize >= buf.len() {
        return None;
    }
    let target = String::from_utf16_lossy(&buf[..final_len as usize]);
    Some(strip_extended_prefix(Path::new(&target)))
}

/// Parallel Win32 directory/file sizer. Never descends into reparse points (junctions/symlinks).
pub fn measure_path(
    path: &Path,
    excludes: &[String],
    blocklist: &HardBlocklist,
    deadline: Option<Instant>,
) -> ScanStats {
    if let Some(dl) = deadline {
        if Instant::now() >= dl {
            return ScanStats {
                timed_out: true,
                ..Default::default()
            };
        }
    }

    if is_excluded(path, excludes) {
        return ScanStats::default();
    }

    if blocklist.is_blocked(path).is_some() {
        return ScanStats {
            skipped_blocked: 1,
            ..Default::default()
        };
    }

    let Some(attrs) = get_attributes(path) else {
        return ScanStats::default();
    };

    // Never recurse into symlinks or junctions.
    if is_reparse_point(attrs) {
        return ScanStats::default();
    }

    if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        let size = file_size_exact(path).unwrap_or(0);
        return ScanStats {
            bytes: size,
            files: 1,
            dirs: 0,
            skipped_blocked: 0,
            timed_out: false,
        };
    }

    measure_dir_inner(path, excludes, blocklist, deadline)
}

fn measure_dir_inner(
    dir: &Path,
    excludes: &[String],
    blocklist: &HardBlocklist,
    deadline: Option<Instant>,
) -> ScanStats {
    if let Some(dl) = deadline {
        if Instant::now() >= dl {
            return ScanStats {
                timed_out: true,
                ..Default::default()
            };
        }
    }

    let entries = match read_dir_win32(dir) {
        Ok(e) => e,
        Err(_) => return ScanStats::default(),
    };

    let mut stats = ScanStats {
        dirs: 1,
        ..Default::default()
    };
    let mut subdirs = Vec::new();

    for entry in entries {
        if is_excluded(&entry.path, excludes) {
            continue;
        }
        if entry.is_reparse {
            // Never traverse reparse points.
            continue;
        }
        if blocklist.is_blocked(&entry.path).is_some() {
            stats.skipped_blocked += 1;
            continue;
        }
        if entry.is_dir {
            subdirs.push(entry.path);
        } else {
            stats.bytes = stats.bytes.saturating_add(entry.size);
            stats.files += 1;
        }
    }

    if !subdirs.is_empty() {
        let child_stats = if subdirs.len() >= 2 {
            subdirs
                .par_iter()
                .map(|sub| measure_dir_inner(sub, excludes, blocklist, deadline))
                .reduce(ScanStats::default, |mut acc, s| {
                    acc.merge(s);
                    acc
                })
        } else {
            measure_dir_inner(&subdirs[0], excludes, blocklist, deadline)
        };
        stats.merge(child_stats);
    }

    stats
}

fn is_lock_or_perm_error(err: u32) -> bool {
    matches!(
        err,
        ERROR_SHARING_VIOLATION
            | ERROR_LOCK_VIOLATION
            | ERROR_ACCESS_DENIED
            | ERROR_DIR_NOT_EMPTY
            | ERROR_USER_MAPPED_FILE
    )
}

fn fallback_delete_win32(wide: &[u16], is_dir: bool) -> Result<(), u32> {
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        return Err(err);
    }

    if (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
        unsafe {
            SetFileAttributesW(wide.as_ptr(), attrs & !FILE_ATTRIBUTE_READONLY);
        }
    }

    let ok = if is_dir {
        unsafe { RemoveDirectoryW(wide.as_ptr()) }
    } else {
        unsafe { DeleteFileW(wide.as_ptr()) }
    };

    if ok != 0 {
        Ok(())
    } else {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(err)
        }
    }
}

/// Deletes a single file or empty directory via `FileDispositionInfoEx` (POSIX unlink + ignore readonly),
/// falling back gracefully to clearing read-only + `DeleteFileW`/`RemoveDirectoryW`.
pub fn delete_single_entry_win32(path: &Path, is_dir: bool) -> Result<(), u32> {
    let wide = to_extended_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if err == ERROR_ACCESS_DENIED {
            return fallback_delete_win32(&wide, is_dir);
        }
        return Err(err);
    }

    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };

    let set_ok = unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfoEx,
            &info as *const _ as *const c_void,
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    let set_err = if set_ok == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe {
        CloseHandle(handle);
    }

    if set_ok != 0 {
        return Ok(());
    }

    if matches!(
        set_err,
        ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION
    ) {
        return fallback_delete_win32(&wide, is_dir);
    }

    Err(set_err)
}

/// Unlinks a reparse point (junction or symlink) itself without descending into its target.
fn unlink_reparse_point_win32(path: &Path, is_dir: bool) -> Result<(), u32> {
    let wide = to_extended_wide(path);
    let ok = if is_dir {
        unsafe { RemoveDirectoryW(wide.as_ptr()) }
    } else {
        unsafe { DeleteFileW(wide.as_ptr()) }
    };
    if ok != 0 {
        Ok(())
    } else {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(err)
        }
    }
}

/// Safely deletes a file or directory tree using extended-length Win32 paths, parallel leaf deletion,
/// reparse-point non-recursion, and per-entry Hard Blocklist enforcement.
pub fn delete_path(
    path: &Path,
    delete_root_dir: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    dry_run: bool,
) -> DeleteStats {
    let mut stats = DeleteStats::default();

    if is_excluded(path, excludes) {
        return stats;
    }

    if let Some(reason) = blocklist.is_blocked(path) {
        stats.skipped_blocked += 1;
        stats.push_error(format!("BLOCKED: {} ({reason})", path.display()));
        return stats;
    }

    let Some(attrs) = get_attributes(path) else {
        return stats;
    };

    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;

    // Never recurse into a reparse point; unlink only the link entry itself.
    if is_reparse_point(attrs) {
        if dry_run {
            if is_dir {
                stats.dirs_deleted += 1;
            } else {
                stats.files_deleted += 1;
            }
            return stats;
        }
        match unlink_reparse_point_win32(path, is_dir) {
            Ok(()) => {
                if is_dir {
                    stats.dirs_deleted += 1;
                } else {
                    stats.files_deleted += 1;
                }
            }
            Err(err) => {
                if is_lock_or_perm_error(err) {
                    stats.skipped_locked += 1;
                }
                stats.push_error(format!(
                    "Failed to unlink reparse point {} (err={err})",
                    path.display()
                ));
            }
        }
        return stats;
    }

    if !is_dir {
        let size = file_size_exact(path).unwrap_or(0);
        if dry_run {
            stats.files_deleted += 1;
            stats.bytes_freed = stats.bytes_freed.saturating_add(size);
            return stats;
        }
        match delete_single_entry_win32(path, false) {
            Ok(()) => {
                stats.files_deleted += 1;
                stats.bytes_freed = stats.bytes_freed.saturating_add(size);
            }
            Err(err) => {
                if is_lock_or_perm_error(err) {
                    stats.skipped_locked += 1;
                }
                stats.push_error(format!("Skip file {} (err={err})", path.display()));
            }
        }
        return stats;
    }

    // Refuse to recursively delete a directory that is an ancestor of a protected subtree.
    if delete_root_dir {
        if let Some(reason) = blocklist.is_blocked_for_recursive_delete(path) {
            stats.skipped_blocked += 1;
            stats.push_error(format!("BLOCKED: {} ({reason})", path.display()));
            return stats;
        }
    }

    delete_dir_inner(path, delete_root_dir, excludes, blocklist, dry_run)
}

fn delete_dir_inner(
    dir: &Path,
    delete_self: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    dry_run: bool,
) -> DeleteStats {
    let mut stats = DeleteStats::default();

    let entries = match read_dir_win32(dir) {
        Ok(e) => e,
        Err(err) => {
            if is_lock_or_perm_error(err) {
                stats.skipped_locked += 1;
            }
            stats.push_error(format!("Cannot read dir {} (err={err})", dir.display()));
            return stats;
        }
    };

    let mut files = Vec::new();
    let mut reparse_entries = Vec::new();
    let mut subdirs = Vec::new();

    for entry in entries {
        if is_excluded(&entry.path, excludes) {
            continue;
        }
        if let Some(reason) = blocklist.is_blocked(&entry.path) {
            stats.skipped_blocked += 1;
            stats.push_error(format!("BLOCKED: {} ({reason})", entry.path.display()));
            continue;
        }
        if entry.is_reparse {
            reparse_entries.push(entry);
        } else if entry.is_dir {
            if let Some(reason) = blocklist.is_blocked_for_recursive_delete(&entry.path) {
                stats.skipped_blocked += 1;
                stats.push_error(format!("BLOCKED: {} ({reason})", entry.path.display()));
                continue;
            }
            subdirs.push(entry);
        } else {
            files.push(entry);
        }
    }

    // Parallel file deletion.
    if !files.is_empty() {
        let file_stats = files
            .par_iter()
            .map(|entry| {
                let mut s = DeleteStats::default();
                if dry_run {
                    s.files_deleted = 1;
                    s.bytes_freed = entry.size;
                    return s;
                }
                match delete_single_entry_win32(&entry.path, false) {
                    Ok(()) => {
                        s.files_deleted = 1;
                        s.bytes_freed = entry.size;
                    }
                    Err(err) => {
                        if is_lock_or_perm_error(err) {
                            s.skipped_locked = 1;
                        }
                        s.push_error(format!("Skip file {} (err={err})", entry.path.display()));
                    }
                }
                s
            })
            .reduce(DeleteStats::default, |mut acc, s| {
                acc.merge(s);
                acc
            });
        stats.merge(file_stats);
    }

    // Unlink child reparse points without descending.
    for entry in reparse_entries {
        if dry_run {
            if entry.is_dir {
                stats.dirs_deleted += 1;
            } else {
                stats.files_deleted += 1;
            }
            continue;
        }
        match unlink_reparse_point_win32(&entry.path, entry.is_dir) {
            Ok(()) => {
                if entry.is_dir {
                    stats.dirs_deleted += 1;
                } else {
                    stats.files_deleted += 1;
                }
            }
            Err(err) => {
                if is_lock_or_perm_error(err) {
                    stats.skipped_locked += 1;
                }
                stats.push_error(format!(
                    "Skip reparse {} (err={err})",
                    entry.path.display()
                ));
            }
        }
    }

    // Parallel bottom-up subdirectory deletion.
    if !subdirs.is_empty() {
        let sub_stats = subdirs
            .par_iter()
            .map(|entry| delete_dir_inner(&entry.path, true, excludes, blocklist, dry_run))
            .reduce(DeleteStats::default, |mut acc, s| {
                acc.merge(s);
                acc
            });
        stats.merge(sub_stats);
    }

    // Delete this directory after children are handled.
    if delete_self {
        if dry_run {
            stats.dirs_deleted += 1;
        } else {
            match delete_single_entry_win32(dir, true) {
                Ok(()) => stats.dirs_deleted += 1,
                Err(err) => {
                    // Only count as locked if not already skipped due to blocked children.
                    if is_lock_or_perm_error(err) && stats.skipped_blocked == 0 {
                        stats.skipped_locked += 1;
                    }
                    stats.push_error(format!("Skip dir {} (err={err})", dir.display()));
                }
            }
        }
    }

    stats
}
