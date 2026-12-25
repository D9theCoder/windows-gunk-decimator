use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
    ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DeleteFileW, FileDispositionInfoEx, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileAttributesW,
    GetFileInformationByHandle, GetFinalPathNameByHandleW, RemoveDirectoryW, SetFileAttributesW,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_COMPRESSED,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SPARSE_FILE, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
    VOLUME_NAME_DOS, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::diagnostics::find_locking_processes;
use crate::core::recycle::{Recycled, Refusal, Trash};
use crate::core::rules::wildcard_match_ci;

pub const MAX_ERROR_SAMPLES: usize = 25;

/// Restart Manager lookups per `delete_path` call. Each lookup is slow, so mass-locked folders
/// only get owner names for the first few files.
const MAX_LOCK_OWNER_LOOKUPS: usize = 5;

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
    /// Space on the disk. `len` is larger for a compressed or sparse file.
    pub size: u64,
    pub len: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub attrs: u32,
    /// File reference number. 0 if it is unknown.
    pub id: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub skipped_blocked: u64,
    pub timed_out: bool,
    /// Files with more than one hard link. They are in `bytes` too. Empty without
    /// [`WalkLimits::count_links`].
    pub linked: Vec<LinkedFile>,
    /// Files that the minimum age keeps. They are not in `bytes` and `files`.
    pub too_new_bytes: u64,
    pub too_new_files: u64,
}

/// Its space is free only after the deletion of all its links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedFile {
    /// The same for all links of the file.
    pub id: (u32, u64),
    pub links: u32,
    pub bytes: u64,
}

impl ScanStats {
    pub fn merge(&mut self, other: ScanStats) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.files = self.files.saturating_add(other.files);
        self.dirs = self.dirs.saturating_add(other.dirs);
        self.skipped_blocked = self.skipped_blocked.saturating_add(other.skipped_blocked);
        self.timed_out |= other.timed_out;
        self.linked.extend(other.linked);
        self.too_new_bytes = self.too_new_bytes.saturating_add(other.too_new_bytes);
        self.too_new_files = self.too_new_files.saturating_add(other.too_new_files);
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
    /// Something below was kept, so the parent folders cannot be empty.
    pub preserved: bool,
    /// Entries that are now in the Recycle Bin. They are not part of the deleted numbers.
    pub recycled: Vec<Recycled>,
    pub bytes_recycled: u64,
    pub files_recycled: u64,
    /// Length of all files. The Recycle Bin compares it with its own size.
    pub length: u64,
}

impl DeleteStats {
    pub fn merge(&mut self, other: DeleteStats) {
        self.bytes_freed = self.bytes_freed.saturating_add(other.bytes_freed);
        self.files_deleted = self.files_deleted.saturating_add(other.files_deleted);
        self.dirs_deleted = self.dirs_deleted.saturating_add(other.dirs_deleted);
        self.skipped_locked = self.skipped_locked.saturating_add(other.skipped_locked);
        self.skipped_blocked = self.skipped_blocked.saturating_add(other.skipped_blocked);
        self.preserved |= other.preserved;
        self.recycled.extend(other.recycled);
        self.bytes_recycled = self.bytes_recycled.saturating_add(other.bytes_recycled);
        self.files_recycled = self.files_recycled.saturating_add(other.files_recycled);
        self.length = self.length.saturating_add(other.length);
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

/// Canonicalizes a bare drive root like `C:` to `C:\`.
pub fn canonicalize_drive_root(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        PathBuf::from(format!(r"{s}\"))
    } else {
        path.to_path_buf()
    }
}

/// Converts a path to a null-terminated UTF-16 extended-length Win32 path (`\\?\...` or `\\?\UNC\...`).
/// Preserves reserved DOS filenames (such as `NUL`, `CON`, `AUX`) and trailing dots/spaces.
pub fn to_extended_wide(path: &Path) -> Vec<u16> {
    let raw = path.to_string_lossy();
    let mut normalized = raw.replace('/', "\\");
    let b = normalized.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        normalized.push('\\');
    }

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
    excludes.iter().any(|ex| exclude_covers(ex, &norm))
}

/// True if `norm` is the excluded path or inside it. `exclude` can have `*` and `?`, each for a part
/// of one folder name, so that it also covers files that did not exist during the scan.
pub fn exclude_covers(exclude: &str, norm: &str) -> bool {
    let Some(first) = exclude.find(['*', '?']) else {
        return norm
            .strip_prefix(exclude)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'));
    };
    // The cheap check first, because this runs for each file.
    if !norm.starts_with(&exclude[..first]) {
        return false;
    }
    let mut segments = norm.split('\\');
    exclude.split('\\').all(|pattern| {
        segments
            .next()
            .is_some_and(|s| wildcard_match_ci(pattern, s))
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

fn find_data(path: &Path) -> Option<WIN32_FIND_DATAW> {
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
    Some(data)
}

fn filetime_u64(time: FILETIME) -> u64 {
    ((time.dwHighDateTime as u64) << 32) | (time.dwLowDateTime as u64)
}

pub fn file_size_exact(path: &Path) -> Option<u64> {
    find_data(path).map(|d| ((d.nFileSizeHigh as u64) << 32) | (d.nFileSizeLow as u64))
}

pub fn file_mtime_exact(path: &Path) -> Option<u64> {
    find_data(path).map(|d| filetime_u64(d.ftLastWriteTime))
}

/// Optional bounds of a measurement or a deletion.
#[derive(Clone, Copy, Default)]
pub struct WalkLimits<'a> {
    pub deadline: Option<Instant>,
    pub cancel: Option<&'a AtomicBool>,
    /// `FILETIME`: entries created or modified after this moment are kept.
    pub newer_than: Option<u64>,
    /// Opens each file to find its hard links.
    pub count_links: bool,
}

impl WalkLimits<'_> {
    /// Cutoff for entries that must be at least `hours` old. `None` if there is no minimum age.
    pub fn min_age_cutoff(hours: u32) -> Option<u64> {
        const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
        const TICKS_PER_HOUR: u64 = 3600 * 10_000_000;
        if hours == 0 {
            return None;
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let ticks = (now.as_nanos() / 100) as u64 + UNIX_EPOCH_AS_FILETIME;
        Some(ticks.saturating_sub(hours as u64 * TICKS_PER_HOUR))
    }

    fn canceled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    fn stopped(&self) -> bool {
        self.canceled() || self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    /// Unpacked files keep the old modification time of the archive, so the creation time counts too.
    fn keeps(&self, ctime: u64, mtime: u64) -> bool {
        self.newer_than
            .is_some_and(|cutoff| ctime.max(mtime) > cutoff)
    }
}

/// Runs `work` with more threads than processors, because the threads mostly wait for the disk. An SSD
/// is faster with many requests at the same time.
pub fn with_disk_threads<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    let pool = POOL.get_or_init(|| {
        let processors = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads((processors * 3).clamp(8, 64))
            // The window and all other programs go first.
            .start_handler(|_| unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            })
            .build()
            .ok()
    });
    match pool {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

pub fn is_reparse_point(attrs: u32) -> bool {
    (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

const FILE_LIST_DIRECTORY: u32 = 0x0001;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_DIRECTORY_INFORMATION_CLASS: u32 = 1;
const FILE_DIRECTORY_INFORMATION_HEADER_LEN: usize = 64;
const FILE_ID_FULL_DIR_INFORMATION_CLASS: u32 = 38;
const FILE_ID_FULL_DIR_INFORMATION_HEADER_LEN: usize = 80;
const STATUS_SUCCESS: i32 = 0;
const STATUS_NO_MORE_FILES: i32 = 0x8000_0006u32 as i32;
const STATUS_NO_SUCH_FILE: i32 = 0xC000_000Fu32 as i32;
const NT_QUERY_BUF_U64S: usize = 32 * 1024; // 256 KB, 8-byte aligned

#[repr(C)]
struct IoStatusBlock {
    status_or_pointer: isize,
    information: usize,
}

type NtQueryDirectoryFileExFn = unsafe extern "system" fn(
    file_handle: HANDLE,
    event: HANDLE,
    apc_routine: *const c_void,
    apc_context: *const c_void,
    io_status_block: *mut IoStatusBlock,
    file_information: *mut c_void,
    length: u32,
    file_information_class: u32,
    query_flags: u32,
    file_name: *const c_void,
) -> i32;

fn resolve_nt_query_directory_file_ex() -> Option<NtQueryDirectoryFileExFn> {
    static FN_CACHE: OnceLock<Option<NtQueryDirectoryFileExFn>> = OnceLock::new();
    *FN_CACHE.get_or_init(|| unsafe {
        let ntdll: [u16; 10] = [
            b'n' as u16,
            b't' as u16,
            b'd' as u16,
            b'l' as u16,
            b'l' as u16,
            b'.' as u16,
            b'd' as u16,
            b'l' as u16,
            b'l' as u16,
            0,
        ];
        let hmod = GetModuleHandleW(ntdll.as_ptr());
        if hmod.is_null() {
            return None;
        }
        let proc = GetProcAddress(hmod, c"NtQueryDirectoryFileEx".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            NtQueryDirectoryFileExFn,
        >(proc))
    })
}

fn is_dot_or_dotdot_utf16le(bytes: &[u8]) -> bool {
    matches!(bytes, [b'.', 0] | [b'.', 0, b'.', 0])
}

/// Fast directory enumeration via `ntdll!NtQueryDirectoryFileEx` with a 256 KB 8-byte-aligned
/// buffer (`FILE_DIRECTORY_INFORMATION` class 1).
pub fn read_dir_nt(dir: &Path) -> Result<Vec<DirEntryInfo>, u32> {
    query_dir(
        dir,
        FILE_DIRECTORY_INFORMATION_CLASS,
        FILE_DIRECTORY_INFORMATION_HEADER_LEN,
    )
}

/// Like [`read_dir_win32`], but with the `id` of each entry if the file system has them.
pub fn read_dir_with_ids(dir: &Path) -> Result<Vec<DirEntryInfo>, u32> {
    query_dir(
        dir,
        FILE_ID_FULL_DIR_INFORMATION_CLASS,
        FILE_ID_FULL_DIR_INFORMATION_HEADER_LEN,
    )
    .or_else(|err| {
        if err == ERROR_ACCESS_DENIED {
            Err(err)
        } else {
            read_dir_win32(dir)
        }
    })
}

fn query_dir(dir: &Path, class: u32, header_len: usize) -> Result<Vec<DirEntryInfo>, u32> {
    let nt_query = resolve_nt_query_directory_file_ex().ok_or(ERROR_NOT_SUPPORTED)?;
    let wide_dir = to_extended_wide(dir);

    let handle = unsafe {
        CreateFileW(
            wide_dir.as_ptr(),
            FILE_LIST_DIRECTORY | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            return Ok(Vec::new());
        }
        return Err(err);
    }

    let _guard = FileHandle(handle);
    thread_local! {
        static NT_QUERY_BUF: std::cell::RefCell<Vec<u64>> =
            std::cell::RefCell::new(vec![0u64; NT_QUERY_BUF_U64S]);
    }
    NT_QUERY_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        let buf_len_bytes = buf.len() * std::mem::size_of::<u64>();
        let mut entries = Vec::new();

        loop {
            let mut iosb = IoStatusBlock {
                status_or_pointer: 0,
                information: 0,
            };
            let status = unsafe {
                nt_query(
                    handle,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut iosb,
                    buf.as_mut_ptr() as *mut c_void,
                    buf_len_bytes as u32,
                    class,
                    0,
                    std::ptr::null(),
                )
            };

            if status == STATUS_NO_MORE_FILES || status == STATUS_NO_SUCH_FILE {
                break;
            }
            if status != STATUS_SUCCESS {
                return Err(status as u32);
            }

            let valid_len = iosb.information.min(buf_len_bytes);
            if valid_len < header_len {
                break;
            }

            let raw = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, valid_len) };
            let mut offset = 0usize;

            loop {
                let Some(hdr_end) = offset.checked_add(header_len) else {
                    return Err(ERROR_INVALID_PARAMETER);
                };
                if hdr_end > valid_len {
                    return Err(ERROR_INVALID_PARAMETER);
                }

                let next_entry_offset =
                    u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap());
                let last_write_time =
                    i64::from_le_bytes(raw[offset + 24..offset + 32].try_into().unwrap());
                let creation_time =
                    i64::from_le_bytes(raw[offset + 8..offset + 16].try_into().unwrap());
                let allocation_size =
                    i64::from_le_bytes(raw[offset + 48..offset + 56].try_into().unwrap());
                let end_of_file =
                    i64::from_le_bytes(raw[offset + 40..offset + 48].try_into().unwrap());
                let attrs = u32::from_le_bytes(raw[offset + 56..offset + 60].try_into().unwrap());
                let name_len_bytes =
                    u32::from_le_bytes(raw[offset + 60..offset + 64].try_into().unwrap()) as usize;

                if !name_len_bytes.is_multiple_of(2) {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                let Some(name_end) = hdr_end.checked_add(name_len_bytes) else {
                    return Err(ERROR_INVALID_PARAMETER);
                };
                if name_end > valid_len {
                    return Err(ERROR_INVALID_PARAMETER);
                }

                let name_bytes = &raw[hdr_end..name_end];
                if !is_dot_or_dotdot_utf16le(name_bytes) {
                    let u16_iter = name_bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes([c[0], c[1]]));
                    let name: String = std::char::decode_utf16(u16_iter)
                        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
                        .collect();
                    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    let is_reparse = is_reparse_point(attrs);
                    let size = if is_dir {
                        0
                    } else if attrs & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0
                    {
                        // These files occupy less space than their length.
                        end_of_file.min(allocation_size).max(0) as u64
                    } else {
                        end_of_file.max(0) as u64
                    };
                    let mtime = last_write_time as u64;
                    let id = if class == FILE_ID_FULL_DIR_INFORMATION_CLASS {
                        u64::from_le_bytes(raw[offset + 72..offset + 80].try_into().unwrap())
                    } else {
                        0
                    };
                    entries.push(DirEntryInfo {
                        path: dir.join(&name),
                        name,
                        is_dir,
                        is_reparse,
                        size,
                        len: if is_dir { 0 } else { end_of_file.max(0) as u64 },
                        mtime,
                        ctime: creation_time as u64,
                        attrs,
                        id,
                    });
                }

                if next_entry_offset == 0 {
                    break;
                }
                let Some(next_offset) = offset.checked_add(next_entry_offset as usize) else {
                    return Err(ERROR_INVALID_PARAMETER);
                };
                if next_offset <= offset || next_offset >= valid_len {
                    return Err(ERROR_INVALID_PARAMETER);
                }
                offset = next_offset;
            }
        }

        Ok(entries)
    })
}

/// Directory enumeration using `FindFirstFileExW` (`FIND_FIRST_EX_LARGE_FETCH`).
pub fn read_dir_find_first(dir: &Path) -> Result<Vec<DirEntryInfo>, u32> {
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
            entries.push(DirEntryInfo {
                path: dir.join(&name),
                name,
                is_dir,
                is_reparse,
                size,
                len: size,
                mtime: filetime_u64(data.ftLastWriteTime),
                ctime: filetime_u64(data.ftCreationTime),
                attrs,
                id: 0,
            });
        }

        let next_ok = unsafe { FindNextFileW(handle, &mut data) };
        if next_ok == 0 {
            break;
        }
    }

    Ok(entries)
}

/// Primary directory enumerator: tries `read_dir_nt` (`NtQueryDirectoryFileEx`) first and
/// seamlessly falls back to `read_dir_find_first` (`FindFirstFileExW`) if unavailable or unsupported.
pub fn read_dir_win32(dir: &Path) -> Result<Vec<DirEntryInfo>, u32> {
    match read_dir_nt(dir) {
        Ok(entries) => Ok(entries),
        Err(err) if err == ERROR_ACCESS_DENIED => Err(err),
        Err(_) => read_dir_find_first(dir),
    }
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

/// The path that Windows really opens: without 8.3 short names, `subst` drives, or junctions in the
/// parent folders. A link itself is not followed, because deletion unlinks only the link.
pub fn canonical_path(path: &Path) -> PathBuf {
    let is_link = get_attributes(path).is_some_and(is_reparse_point);
    let through_parent = || {
        let parent = resolve_reparse_target(path.parent()?)?;
        Some(parent.join(path.file_name()?))
    };
    let resolved = if is_link {
        through_parent()
    } else {
        resolve_reparse_target(path).or_else(through_parent)
    };
    resolved.unwrap_or_else(|| path.to_path_buf())
}

/// Hard Blocklist check of a target under its given name and under its real location.
pub fn blocked_reason(
    blocklist: &HardBlocklist,
    path: &Path,
    recursive: bool,
) -> Option<&'static str> {
    let check = |p: &Path| {
        if recursive {
            blocklist.is_blocked_for_recursive_delete(p)
        } else {
            blocklist.is_blocked(p)
        }
    };
    check(path).or_else(|| check(&canonical_path(path)))
}

/// Moves a walk to the real location of its root, so that every child is checked under its real
/// name. Excludes are added under their real names too; otherwise they would no longer match.
fn canonical_walk(path: &Path, excludes: &[String]) -> (PathBuf, Vec<String>) {
    let mut all = excludes.to_vec();
    for exclude in excludes {
        let real = normalize_for_match(&canonical_path(Path::new(exclude)));
        if real != *exclude {
            all.push(real);
        }
    }
    let real = canonical_path(path);
    if normalize_for_match(&real) == normalize_for_match(path) {
        (path.to_path_buf(), all)
    } else {
        (real, all)
    }
}

/// Parallel Win32 directory/file sizer. Never descends into reparse points (junctions/symlinks).
pub fn measure_path(
    path: &Path,
    excludes: &[String],
    blocklist: &HardBlocklist,
    deadline: Option<Instant>,
) -> ScanStats {
    let limits = WalkLimits {
        deadline,
        ..Default::default()
    };
    measure_path_with(path, excludes, blocklist, &limits)
}

pub fn measure_path_with(
    path: &Path,
    excludes: &[String],
    blocklist: &HardBlocklist,
    limits: &WalkLimits,
) -> ScanStats {
    if limits.stopped() {
        return ScanStats {
            timed_out: true,
            ..Default::default()
        };
    }
    if is_excluded(path, excludes) {
        return ScanStats::default();
    }
    let (path, excludes) = canonical_walk(path, excludes);
    if is_excluded(&path, &excludes) {
        return ScanStats::default();
    }
    if blocklist.is_blocked(&path).is_some() {
        return ScanStats {
            skipped_blocked: 1,
            ..Default::default()
        };
    }

    let Some(attrs) = get_attributes(&path) else {
        return ScanStats::default();
    };

    // Never recurse into symlinks or junctions.
    if is_reparse_point(attrs) {
        return ScanStats::default();
    }

    if (attrs & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return match find_data(&path) {
            Some(d)
                if !limits.keeps(
                    filetime_u64(d.ftCreationTime),
                    filetime_u64(d.ftLastWriteTime),
                ) =>
            {
                let bytes = ((d.nFileSizeHigh as u64) << 32) | (d.nFileSizeLow as u64);
                let linked = limits.count_links.then(|| linked_file(&path, bytes));
                ScanStats {
                    bytes,
                    files: 1,
                    linked: linked.flatten().into_iter().collect(),
                    ..Default::default()
                }
            }
            Some(d) => ScanStats {
                too_new_bytes: ((d.nFileSizeHigh as u64) << 32) | (d.nFileSizeLow as u64),
                too_new_files: 1,
                ..Default::default()
            },
            None => ScanStats::default(),
        };
    }

    measure_dir_inner(&path, &excludes, blocklist, limits)
}

/// Opening each file takes most of the time of a scan. A package manager links complete folders, so
/// small files are checked only if a larger file of the same folder has several links.
fn linked_files(mut files: Vec<(PathBuf, u64)>) -> Vec<LinkedFile> {
    const ALWAYS_CHECKED: u64 = 256 * 1024;
    files.sort_unstable_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    let large = files
        .partition_point(|(_, bytes)| *bytes >= ALWAYS_CHECKED)
        .max(1)
        .min(files.len());
    let check = |files: &[(PathBuf, u64)]| -> Vec<LinkedFile> {
        files
            .par_iter()
            .filter_map(|(path, bytes)| linked_file(path, *bytes))
            .collect()
    };
    let mut linked = check(&files[..large]);
    if !linked.is_empty() {
        linked.extend(check(&files[large..]));
    }
    linked
}

/// `None` if the file has only one link.
fn linked_file(path: &Path, bytes: u64) -> Option<LinkedFile> {
    let wide = to_extended_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let _guard = FileHandle(handle);
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let known = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
    (known && info.nNumberOfLinks > 1).then(|| LinkedFile {
        id: (
            info.dwVolumeSerialNumber,
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ),
        links: info.nNumberOfLinks,
        bytes,
    })
}

fn measure_dir_inner(
    dir: &Path,
    excludes: &[String],
    blocklist: &HardBlocklist,
    limits: &WalkLimits,
) -> ScanStats {
    if limits.stopped() {
        return ScanStats {
            timed_out: true,
            ..Default::default()
        };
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
    let mut files = Vec::new();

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
        } else if !limits.keeps(entry.ctime, entry.mtime) {
            stats.bytes = stats.bytes.saturating_add(entry.size);
            stats.files += 1;
            // An empty file needs no space.
            if limits.count_links && entry.size > 0 {
                files.push((entry.path, entry.size));
            }
        } else {
            stats.too_new_bytes = stats.too_new_bytes.saturating_add(entry.size);
            stats.too_new_files += 1;
        }
    }
    stats.linked = linked_files(files);

    if !subdirs.is_empty() {
        let child_stats = if subdirs.len() >= 2 {
            subdirs
                .par_iter()
                .map(|sub| measure_dir_inner(sub, excludes, blocklist, limits))
                .reduce(ScanStats::default, |mut acc, s| {
                    acc.merge(s);
                    acc
                })
        } else {
            measure_dir_inner(&subdirs[0], excludes, blocklist, limits)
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

fn skip_file_message(path: &Path, err: u32, lookups_used: &AtomicUsize) -> String {
    let base = format!("Skip file {} (err={err})", path.display());
    if !matches!(err, ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) {
        return base;
    }
    // Shared across rayon workers: each file has its own `DeleteStats`, so its error count
    // cannot limit the lookups.
    if lookups_used.fetch_add(1, Ordering::Relaxed) >= MAX_LOCK_OWNER_LOOKUPS {
        return base;
    }
    let owners = find_locking_processes(path);
    if owners.is_empty() {
        base
    } else {
        format!("{base} locked by: {}", owners.join(", "))
    }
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

    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0 && (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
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
    delete_entry(path, is_dir).map(|_| ())
}

/// Returns whether the deletion frees the file data. It does not if the entry was already gone or
/// if another hard link still uses the data.
fn delete_entry(path: &Path, is_dir: bool) -> Result<bool, u32> {
    let wide = to_extended_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            DELETE | FILE_READ_ATTRIBUTES,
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
            return Ok(false);
        }
        if err == ERROR_ACCESS_DENIED {
            return fallback_delete_win32(&wide, is_dir).map(|()| true);
        }
        return Err(err);
    }

    let mut file_info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let other_links = !is_dir
        && unsafe { GetFileInformationByHandle(handle, &mut file_info) } != 0
        && file_info.nNumberOfLinks > 1;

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
        return Ok(!other_links);
    }

    const ERROR_INVALID_LEVEL: u32 = 124;
    if matches!(
        set_err,
        ERROR_INVALID_PARAMETER
            | ERROR_NOT_SUPPORTED
            | ERROR_INVALID_FUNCTION
            | ERROR_INVALID_LEVEL
            | ERROR_ACCESS_DENIED
    ) {
        return fallback_delete_win32(&wide, is_dir).map(|()| true);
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
    let limits = WalkLimits::default();
    delete_path_with(path, delete_root_dir, excludes, blocklist, dry_run, &limits)
}

pub fn delete_path_with(
    path: &Path,
    delete_root_dir: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    dry_run: bool,
    limits: &WalkLimits,
) -> DeleteStats {
    let mut stats = DeleteStats::default();
    let lock_lookups_used = AtomicUsize::new(0);

    if limits.canceled() || is_excluded(path, excludes) {
        return stats;
    }
    if blocklist.is_measure_only() {
        stats.skipped_blocked += 1;
        stats.push_error("BLOCKED: a measure-only blocklist cannot authorize a deletion".into());
        return stats;
    }
    if let Some(reason) = blocklist.is_blocked(path) {
        stats.skipped_blocked += 1;
        stats.push_error(format!("BLOCKED: {} ({reason})", path.display()));
        return stats;
    }

    let (path, excludes) = canonical_walk(path, excludes);
    let (path, excludes) = (path.as_path(), excludes.as_slice());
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

    // Never recurse into a reparse point. When `delete_root_dir` is false (e.g. `glob_path`
    // emptying a folder), preserve a root directory junction/symlink itself so user drive
    // relocations (such as `Downloads -> D:\Downloads`) are never destroyed.
    if is_reparse_point(attrs) {
        if is_dir && !delete_root_dir {
            return stats;
        }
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
        let Some(data) = find_data(path) else {
            return stats;
        };
        if limits.keeps(
            filetime_u64(data.ftCreationTime),
            filetime_u64(data.ftLastWriteTime),
        ) {
            return stats;
        }
        let size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
        if dry_run {
            stats.files_deleted += 1;
            stats.bytes_freed = stats.bytes_freed.saturating_add(size);
            stats.length = size;
            return stats;
        }
        match delete_entry(path, false) {
            Ok(frees_data) => {
                stats.files_deleted += 1;
                stats.bytes_freed = if frees_data { size } else { 0 };
            }
            Err(err) => {
                if is_lock_or_perm_error(err) {
                    stats.skipped_locked += 1;
                }
                stats.push_error(skip_file_message(path, err, &lock_lookups_used));
            }
        }
        return stats;
    }

    // Refuse to delete inside OR recursively remove any directory that is an ancestor of a
    // protected subtree — even when `delete_root_dir` is false (e.g. `glob_path` rules).
    if let Some(reason) = blocklist.is_blocked_for_recursive_delete(path) {
        stats.skipped_blocked += 1;
        stats.push_error(format!("BLOCKED: {} ({reason})", path.display()));
        return stats;
    }

    delete_dir_inner(
        path,
        delete_root_dir,
        excludes,
        blocklist,
        dry_run,
        &lock_lookups_used,
        limits,
    )
}

/// Moves to `trash` what [`delete_path_with`] would delete. A folder moves as one entry if all of it
/// may go. Otherwise its content moves entry by entry. An entry that `trash` refuses stays.
pub fn recycle_path_with(
    path: &Path,
    take_root_dir: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    trash: &dyn Trash,
    limits: &WalkLimits,
) -> DeleteStats {
    // A group is faster than single entries, but the user can stop only between groups.
    const GROUP: usize = 100;
    let mut entries = Vec::new();
    let mut stats = find_recyclable(
        path,
        take_root_dir,
        excludes,
        blocklist,
        limits,
        &mut entries,
    );
    while !entries.is_empty() && !limits.canceled() {
        let rest = entries.split_off(entries.len().min(GROUP));
        let group = std::mem::replace(&mut entries, rest);
        let lengths: Vec<(PathBuf, u64)> = group
            .iter()
            .map(|(path, plan)| (path.clone(), plan.length))
            .collect();
        for ((path, plan), result) in group.into_iter().zip(trash.take_all(&lengths)) {
            match result {
                Ok(to) => {
                    stats.bytes_recycled += plan.bytes_freed;
                    stats.files_recycled += plan.files_deleted;
                    stats.recycled.push(Recycled { from: path, to });
                }
                Err(e) => {
                    stats.preserved = true;
                    stats.skipped_locked += u64::from(e == Refusal::InUse);
                    stats.push_error(format!("Kept {}: {e}", path.display()));
                }
            }
        }
    }
    stats
}

/// Adds the entries for the Recycle Bin to `found`, with what each one contains. The result has
/// everything else, for example the blocked paths.
fn find_recyclable(
    path: &Path,
    take_root_dir: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    limits: &WalkLimits,
    found: &mut Vec<(PathBuf, DeleteStats)>,
) -> DeleteStats {
    let plan = delete_path_with(path, take_root_dir, excludes, blocklist, true, limits);
    if plan.files_deleted == 0 && plan.dirs_deleted == 0 {
        return plan;
    }
    let (path, excludes) = canonical_walk(path, excludes);
    let Some(attrs) = get_attributes(&path) else {
        return DeleteStats::default();
    };
    // Removing a link never touches its target, and a link has no content to restore.
    if is_reparse_point(attrs) {
        return delete_path_with(&path, take_root_dir, &excludes, blocklist, false, limits);
    }
    let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
    if !is_dir || (take_root_dir && !plan.preserved) {
        found.push((path, plan));
        return DeleteStats::default();
    }

    let mut stats = DeleteStats {
        preserved: true,
        ..Default::default()
    };
    match read_dir_win32(&path) {
        Ok(entries) => {
            for entry in entries {
                if limits.canceled() {
                    break;
                }
                let whole = !limits.keeps(entry.ctime, entry.mtime);
                stats.merge(find_recyclable(
                    &entry.path,
                    whole,
                    &excludes,
                    blocklist,
                    limits,
                    found,
                ));
            }
        }
        Err(err) => {
            stats.skipped_locked += u64::from(is_lock_or_perm_error(err));
            stats.push_error(format!("Cannot read dir {} (err={err})", path.display()));
        }
    }
    stats
}

#[allow(clippy::too_many_arguments)]
fn delete_dir_inner(
    dir: &Path,
    delete_self: bool,
    excludes: &[String],
    blocklist: &HardBlocklist,
    dry_run: bool,
    lock_lookups_used: &AtomicUsize,
    limits: &WalkLimits,
) -> DeleteStats {
    let mut stats = DeleteStats::default();
    if limits.canceled() {
        stats.preserved = true;
        return stats;
    }

    let entries = match read_dir_win32(dir) {
        Ok(e) => e,
        Err(err) => {
            if is_lock_or_perm_error(err) {
                stats.skipped_locked += 1;
            }
            stats.preserved = true;
            stats.push_error(format!("Cannot read dir {} (err={err})", dir.display()));
            return stats;
        }
    };

    let mut files = Vec::new();
    let mut reparse_entries = Vec::new();
    let mut subdirs = Vec::new();

    for entry in entries {
        if is_excluded(&entry.path, excludes) {
            stats.preserved = true;
            continue;
        }
        if let Some(reason) = blocklist.is_blocked(&entry.path) {
            stats.skipped_blocked += 1;
            stats.preserved = true;
            stats.push_error(format!("BLOCKED: {} ({reason})", entry.path.display()));
            continue;
        }
        let keep = limits.keeps(entry.ctime, entry.mtime);
        stats.preserved |= keep;
        if keep && (entry.is_reparse || !entry.is_dir) {
            continue;
        }
        if entry.is_reparse {
            reparse_entries.push(entry);
        } else if entry.is_dir {
            if let Some(reason) = blocklist.is_blocked_for_recursive_delete(&entry.path) {
                stats.skipped_blocked += 1;
                stats.preserved = true;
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
                if limits.canceled() {
                    s.preserved = true;
                    return s;
                }
                if dry_run {
                    s.files_deleted = 1;
                    s.bytes_freed = entry.size;
                    s.length = entry.len;
                    return s;
                }
                match delete_entry(&entry.path, false) {
                    Ok(frees_data) => {
                        s.files_deleted = 1;
                        s.bytes_freed = if frees_data { entry.size } else { 0 };
                    }
                    Err(err) => {
                        s.preserved = true;
                        if is_lock_or_perm_error(err) {
                            s.skipped_locked = 1;
                        }
                        s.push_error(skip_file_message(&entry.path, err, lock_lookups_used));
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
                stats.preserved = true;
                if is_lock_or_perm_error(err) {
                    stats.skipped_locked += 1;
                }
                stats.push_error(format!("Skip reparse {} (err={err})", entry.path.display()));
            }
        }
    }

    // Parallel bottom-up subdirectory deletion.
    if !subdirs.is_empty() {
        let sub_stats = subdirs
            .par_iter()
            .map(|entry| {
                delete_dir_inner(
                    &entry.path,
                    // Old files inside a recent folder are deleted, but the folder itself stays.
                    !limits.keeps(entry.ctime, entry.mtime),
                    excludes,
                    blocklist,
                    dry_run,
                    lock_lookups_used,
                    limits,
                )
            })
            .reduce(DeleteStats::default, |mut acc, s| {
                acc.merge(s);
                acc
            });
        stats.merge(sub_stats);
    }

    // A folder that still holds a kept or locked child is not a separate problem to report.
    if delete_self && !stats.preserved {
        if dry_run {
            stats.dirs_deleted += 1;
        } else {
            match delete_single_entry_win32(dir, true) {
                Ok(()) => stats.dirs_deleted += 1,
                Err(err) => {
                    stats.preserved = true;
                    if is_lock_or_perm_error(err) {
                        stats.skipped_locked += 1;
                    }
                    stats.push_error(format!("Skip dir {} (err={err})", dir.display()));
                }
            }
        }
    }

    stats
}
