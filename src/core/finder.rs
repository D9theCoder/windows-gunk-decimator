//! Finds single files that no rule covers: large ones, and files that exist more than once. The
//! search only reads. A cleanup later checks each file against the Hard Blocklist again.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;
use windows_sys::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData, BCRYPT_HASH_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::engine::{drive_letter, is_ignored};
use crate::core::fs_win32::{blocked_reason, read_dir_with_ids, with_disk_threads, DirEntryInfo};

pub const LARGE_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const DUPLICATE_BYTES: u64 = 1024 * 1024;
const TICKS_PER_DAY: u64 = 24 * 3600 * 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    pub path: PathBuf,
    /// Bytes on the disk.
    pub bytes: u64,
    len: u64,
    pub mtime: u64,
    pub ctime: u64,
    id: u64,
    /// Why wgd does not delete this file.
    pub locked: Option<&'static str>,
}

impl FoundFile {
    /// Days since the file came to this place or was changed. A copy keeps the old time of its last
    /// change, so the creation time counts too.
    pub fn idle_days(&self, now: u64) -> u64 {
        now.saturating_sub(self.mtime.max(self.ctime)) / TICKS_PER_DAY
    }

    #[cfg(test)]
    pub fn for_test(path: &str, time: u64) -> Self {
        Self {
            path: path.into(),
            bytes: 1,
            len: 1,
            mtime: time,
            ctime: time,
            id: 0,
            locked: None,
        }
    }
}

/// Files of a game or a store app. Without one of them, the program does not start.
fn installed_app(norm: &str) -> Option<&'static str> {
    const FOLDERS: [&str; 7] = [
        r"\steamapps\",
        r"\windowsapps\",
        r"\xboxgames\",
        r"\epic games\",
        r"\riot games\",
        r"\gog galaxy\games\",
        r"\ea games\",
    ];
    FOLDERS
        .iter()
        .any(|folder| norm.contains(folder))
        .then_some("Part of an installed game or app. Uninstall it instead")
}

fn locked_reason(path: &Path, blocklist: &HardBlocklist) -> Option<&'static str> {
    installed_app(&normalize_for_match(path)).or_else(|| blocked_reason(blocklist, path, false))
}

/// OneDrive downloads such a file as soon as a program reads it.
fn is_only_online(entry: &DirEntryInfo) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x0004_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    entry.attrs & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

pub struct Search<'a> {
    pub blocklist: &'a HardBlocklist,
    pub ignored: &'a HashSet<String>,
    pub cancel: &'a AtomicBool,
    /// Number of files that the search looked at.
    pub files: AtomicU64,
}

impl Search<'_> {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn walk(
        &self,
        dir: &Path,
        min_bytes: u64,
        enter: &(dyn Fn(&DirEntryInfo) -> bool + Sync),
    ) -> Vec<FoundFile> {
        if self.stopped() {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut folders = Vec::new();
        let mut count = 0;
        for entry in read_dir_with_ids(dir).unwrap_or_default() {
            if entry.is_reparse || is_only_online(&entry) {
                continue;
            }
            if entry.is_dir {
                if enter(&entry) {
                    folders.push(entry.path);
                }
                continue;
            }
            count += 1;
            if entry.size >= min_bytes {
                found.push(FoundFile {
                    path: entry.path,
                    bytes: entry.size,
                    len: entry.len,
                    mtime: entry.mtime,
                    ctime: entry.ctime,
                    id: entry.id,
                    locked: None,
                });
            }
        }
        self.files.fetch_add(count, Ordering::Relaxed);
        let below: Vec<Vec<FoundFile>> = folders
            .par_iter()
            .map(|folder| self.walk(folder, min_bytes, enter))
            .collect();
        found.extend(below.into_iter().flatten());
        found
    }

    fn walk_all(
        &self,
        roots: &[PathBuf],
        min_bytes: u64,
        enter: &(dyn Fn(&DirEntryInfo) -> bool + Sync),
    ) -> Vec<FoundFile> {
        let mut found = Vec::new();
        for root in roots {
            found.extend(with_disk_threads(|| self.walk(root, min_bytes, enter)));
        }
        found.retain(|f| !is_ignored(&normalize_for_match(&f.path), self.ignored));
        found
    }

    /// Largest first.
    pub fn large_files(&self, roots: &[PathBuf], min_bytes: u64) -> Vec<FoundFile> {
        let enter = |entry: &DirEntryInfo| {
            let name = entry.name.to_lowercase();
            // Emptying the bin has its own button, and Windows does not show the other folder.
            !matches!(name.as_str(), "$recycle.bin" | "system volume information")
        };
        let mut found = self.walk_all(roots, min_bytes, &enter);
        found.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        for file in &mut found {
            file.locked = locked_reason(&file.path, self.blocklist);
        }
        found
    }

    /// Groups of files with the same content. The group that wastes the most space is first.
    /// `progress` gets the read bytes and all bytes to read.
    pub fn duplicates(
        &self,
        roots: &[PathBuf],
        min_bytes: u64,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Vec<Vec<FoundFile>> {
        let mut by_length: HashMap<u64, Vec<FoundFile>> = HashMap::new();
        for file in self.walk_all(roots, min_bytes, &may_have_copies) {
            by_length.entry(file.len).or_default().push(file);
        }
        let candidates: Vec<FoundFile> = by_length
            .into_values()
            .map(without_links)
            .filter(|same| same.len() > 1)
            .flatten()
            .collect();
        // Most files of one length already differ at the start or at the end.
        let edges = self.group_by_hash(candidates, |file| self.hash_edges(file));
        let total: u64 = edges.iter().flatten().map(|f| f.len).sum();
        let read = AtomicU64::new(0);
        let on_read = |bytes: u64| {
            progress(read.fetch_add(bytes, Ordering::Relaxed) + bytes, total);
        };
        let mut groups = self.group_by_hash(edges.into_iter().flatten().collect(), |file| {
            self.hash_file(file, &on_read)
        });
        if self.stopped() {
            return Vec::new();
        }
        for group in &mut groups {
            group.sort_by(|a, b| a.path.cmp(&b.path));
            for file in group.iter_mut() {
                file.locked = locked_reason(&file.path, self.blocklist);
            }
        }
        groups.sort_by(|a, b| {
            wasted(b)
                .cmp(&wasted(a))
                .then_with(|| a[0].path.cmp(&b[0].path))
        });
        groups
    }

    fn group_by_hash(
        &self,
        files: Vec<FoundFile>,
        hash: impl Fn(&FoundFile) -> Option<[u8; 32]> + Sync,
    ) -> Vec<Vec<FoundFile>> {
        let hashed: Vec<(Option<[u8; 32]>, FoundFile)> = with_disk_threads(|| {
            files
                .into_par_iter()
                .map(|file| (hash(&file), file))
                .collect()
        });
        let mut groups: HashMap<(u64, [u8; 32]), Vec<FoundFile>> = HashMap::new();
        for (hash, file) in hashed {
            if let Some(hash) = hash {
                groups.entry((file.len, hash)).or_default().push(file);
            }
        }
        groups.into_values().filter(|g| g.len() > 1).collect()
    }

    fn hash_edges(&self, file: &FoundFile) -> Option<[u8; 32]> {
        const EDGE: usize = 64 * 1024;
        if self.stopped() {
            return None;
        }
        let mut input = File::open(&file.path).ok()?;
        let mut buffer = vec![0u8; EDGE.min(file.len as usize)];
        let mut hash = Sha256::new()?;
        input.read_exact(&mut buffer).ok()?;
        hash.add(&buffer)?;
        input.seek(SeekFrom::End(-(buffer.len() as i64))).ok()?;
        input.read_exact(&mut buffer).ok()?;
        hash.add(&buffer)?;
        hash.finish()
    }

    fn hash_file(&self, file: &FoundFile, on_read: &dyn Fn(u64)) -> Option<[u8; 32]> {
        let mut input = File::open(&file.path).ok()?;
        let mut buffer = vec![0u8; READ_BYTES];
        let mut hash = Sha256::new()?;
        loop {
            if self.stopped() {
                return None;
            }
            let length = input.read(&mut buffer).ok()?;
            if length == 0 {
                return hash.finish();
            }
            hash.add(&buffer[..length])?;
            on_read(length as u64);
        }
    }
}

const READ_BYTES: usize = 1024 * 1024;

/// Programs, packages, and version control need their copies, so these folders are not searched.
fn may_have_copies(entry: &DirEntryInfo) -> bool {
    const SKIPPED: [&str; 12] = [
        "$recycle.bin",
        "system volume information",
        "windows",
        "windows.old",
        "program files",
        "program files (x86)",
        "programdata",
        "appdata",
        "node_modules",
        "site-packages",
        "windowsapps",
        "steamapps",
    ];
    let name = entry.name.to_lowercase();
    !name.starts_with('.') && !SKIPPED.contains(&name.as_str())
}

/// Several names of one file on the disk. Deleting one of them frees nothing.
fn without_links(files: Vec<FoundFile>) -> Vec<FoundFile> {
    let mut seen = HashSet::new();
    let is_new = |f: &FoundFile| f.id == 0 || seen.insert((drive_letter(&f.path), f.id));
    files.into_iter().filter(is_new).collect()
}

pub fn wasted(group: &[FoundFile]) -> u64 {
    let sizes = group.iter().map(|f| f.bytes);
    sizes.clone().sum::<u64>() - sizes.max().unwrap_or(0)
}

/// The copy that stays if the user lets wgd choose: a protected one, or else the oldest one.
pub fn best_copy(group: &[FoundFile]) -> usize {
    (0..group.len())
        .min_by_key(|&i| {
            let file = &group[i];
            let length = file.path.as_os_str().len();
            (file.locked.is_none(), file.ctime, length)
        })
        .unwrap_or(0)
}

/// Compares two files completely. An error or a stop counts as a difference, so that nothing is
/// deleted because of it.
pub fn same_content(a: &Path, b: &Path, cancel: &AtomicBool) -> bool {
    let compare = || -> std::io::Result<bool> {
        let (mut a, mut b) = (File::open(a)?, File::open(b)?);
        if a.metadata()?.len() != b.metadata()?.len() {
            return Ok(false);
        }
        let (mut left, mut right) = (vec![0u8; READ_BYTES], vec![0u8; READ_BYTES]);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let length = a.read(&mut left)?;
            if length == 0 {
                return Ok(b.read(&mut right)? == 0);
            }
            b.read_exact(&mut right[..length])?;
            if left[..length] != right[..length] {
                return Ok(false);
            }
        }
    };
    normalize_for_match(a) != normalize_for_match(b) && compare().unwrap_or(false)
}

struct Sha256(BCRYPT_HASH_HANDLE);

impl Sha256 {
    fn new() -> Option<Self> {
        let mut handle = null_mut();
        let status = unsafe {
            BCryptCreateHash(
                BCRYPT_SHA256_ALG_HANDLE,
                &mut handle,
                null_mut(),
                0,
                null(),
                0,
                0,
            )
        };
        (status >= 0).then_some(Self(handle))
    }

    fn add(&mut self, data: &[u8]) -> Option<()> {
        let length = u32::try_from(data.len()).ok()?;
        let status = unsafe { BCryptHashData(self.0, data.as_ptr(), length, 0) };
        (status >= 0).then_some(())
    }

    fn finish(self) -> Option<[u8; 32]> {
        let mut hash = [0u8; 32];
        let status = unsafe { BCryptFinishHash(self.0, hash.as_mut_ptr(), 32, 0) };
        (status >= 0).then_some(hash)
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe {
            BCryptDestroyHash(self.0);
        }
    }
}
