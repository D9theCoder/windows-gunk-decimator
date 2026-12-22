//! Remembers all folders of a measurement, so that the next one reads only the folders that changed.
//! NTFS writes each change to its change journal, which needs no administrator rights to read.

use std::collections::{HashMap, HashSet};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TRAVERSE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::core::blocklist::normalize_for_match;
use crate::core::disk_map::{keeps_largest, Rest, KEEP_BYTES, KEEP_LARGEST};
use crate::core::engine::drive_letter;
use crate::core::fs_win32::{canonical_path, read_dir_with_ids, to_extended_wide};
use crate::core::system::UserState;

/// A program can write to an open file for days, and the journal gets the change only at the end.
/// So folders with large files are always read again.
const ALWAYS_READ_BYTES: u64 = 64 * 1024 * 1024;

/// One folder without the parts that its `folders` have.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Folder {
    /// File reference number of NTFS. It stays the same after a rename.
    pub id: u64,
    pub name: Box<str>,
    /// Not read yet, or not completely.
    pub incomplete: bool,
    /// Only the files that the map can show. `rest` has all others.
    pub files: Vec<(Box<str>, u64)>,
    pub rest: Rest,
    pub folders: Vec<Folder>,
}

impl Folder {
    pub fn unread(id: u64, name: &str) -> Self {
        Self {
            id,
            name: name.into(),
            incomplete: true,
            ..Default::default()
        }
    }

    fn set_files(&mut self, mut files: Vec<(Box<str>, u64)>, level: usize) {
        files.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let largest = if keeps_largest(level) {
            KEEP_LARGEST
        } else {
            0
        };
        let kept = files
            .partition_point(|f| f.1 >= KEEP_BYTES)
            .max(largest.min(files.len()));
        self.rest = Rest {
            count: (files.len() - kept) as u64,
            bytes: files[kept..].iter().map(|f| f.1).sum(),
        };
        files.truncate(kept);
        files.shrink_to_fit();
        self.files = files;
    }

    fn own(&self) -> (u64, u64) {
        let kept: u64 = self.files.iter().map(|f| f.1).sum();
        (
            kept + self.rest.bytes,
            self.files.len() as u64 + self.rest.count,
        )
    }
}

/// Reads the folders that are new, incomplete, or in `changed`.
pub struct Reader<'a> {
    pub changed: &'a HashSet<u64>,
    pub cancel: &'a AtomicBool,
    pub files: &'a AtomicU64,
    /// Number of folders that were read from the disk.
    pub read: AtomicU64,
}

impl Reader<'_> {
    /// Reads one folder without the content of its subfolders.
    pub fn list(&self, folder: &mut Folder, path: &Path, level: usize) {
        self.read.fetch_add(1, Ordering::Relaxed);
        let Ok(entries) = read_dir_with_ids(path) else {
            *folder = Folder::unread(folder.id, &folder.name);
            return;
        };
        let mut known: HashMap<u64, Folder> = folder.folders.drain(..).map(|f| (f.id, f)).collect();
        let mut files = Vec::new();
        for entry in entries.into_iter().filter(|e| !e.is_reparse) {
            if !entry.is_dir {
                files.push((entry.name.into_boxed_str(), entry.size));
                continue;
            }
            let child = known.remove(&entry.id).filter(|_| entry.id != 0);
            folder.folders.push(match child {
                Some(child) => Folder {
                    name: entry.name.into_boxed_str(),
                    ..child
                },
                None => Folder::unread(entry.id, &entry.name),
            });
        }
        folder.set_files(files, level);
        folder.incomplete = false;
    }

    pub fn needs_reading(&self, folder: &Folder) -> bool {
        folder.incomplete
            || self.changed.contains(&folder.id)
            || folder.files.iter().any(|f| f.1 >= ALWAYS_READ_BYTES)
    }

    /// Brings `folder` and everything below it up to date. `counter` gets the bytes.
    pub fn update(&self, folder: &mut Folder, path: &Path, level: usize, counter: &AtomicU64) {
        if self.cancel.load(Ordering::Relaxed) {
            folder.incomplete = true;
            return;
        }
        if self.needs_reading(folder) {
            self.list(folder, path, level);
        }
        // One update for each folder, because the counters are shared by all threads.
        let (bytes, files) = folder.own();
        counter.fetch_add(bytes, Ordering::Relaxed);
        self.files.fetch_add(files, Ordering::Relaxed);
        let next = |child: &mut Folder| {
            let path = path.join(&*child.name);
            self.update(child, &path, level + 1, counter);
        };
        if folder.folders.len() >= 2 {
            folder.folders.par_iter_mut().for_each(next);
        } else {
            folder.folders.iter_mut().for_each(next);
        }
    }
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn open(path: &[u16], access: u32) -> Option<Handle> {
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    (handle != INVALID_HANDLE_VALUE).then_some(Handle(handle))
}

/// `(volume, id)` of a folder.
fn identity(path: &Path) -> Option<(u32, u64)> {
    let handle = open(&to_extended_wide(path), FILE_READ_ATTRIBUTES)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    (unsafe { GetFileInformationByHandle(handle.0, &mut info) } != 0).then_some((
        info.dwVolumeSerialNumber,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

/// The change journal of the volume of one folder.
pub struct Journal {
    volume: Handle,
    place: Place,
    first: i64,
}

/// A folder and a moment in the journal of its volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    volume: u32,
    folder: u64,
    journal: u64,
    position: i64,
}

impl Journal {
    /// `None` if the volume has no journal, for example a USB stick with FAT.
    pub fn open(folder: &Path) -> Option<Self> {
        const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
        let (serial, id) = identity(folder)?;
        let letter = drive_letter(&canonical_path(folder))?;
        // The folder can be on another volume that is mounted in a folder of this drive.
        if identity(Path::new(&format!("{letter}:\\")))?.0 != serial {
            return None;
        }
        let name: Vec<u16> = format!("\\\\.\\{letter}:")
            .encode_utf16()
            .chain([0])
            .collect();
        // With this access, Windows gives the journal to a user without administrator rights.
        let volume = open(&name, FILE_TRAVERSE)?;
        let mut data = [0u64; 10];
        let length = control(&volume, FSCTL_QUERY_USN_JOURNAL, &[], &mut data)?;
        (length >= 24).then(|| Self {
            volume,
            place: Place {
                volume: serial,
                folder: id,
                journal: data[0],
                position: data[2] as i64,
            },
            first: data[1] as i64,
        })
    }

    pub fn folder_id(&self) -> u64 {
        self.place.folder
    }

    /// Folders with a change after `then`. `None` if the journal does not go back so far.
    fn changes_since(&self, then: Place) -> Option<HashSet<u64>> {
        // Microsoft has no page about this code. It is in `winioctl.h` since Windows 10 1607.
        const FSCTL_READ_UNPRIVILEGED_USN_JOURNAL: u32 = 0x0009_03AB;
        const ALL_REASONS: u64 = 0xFFFF_FFFF;
        const VERSION_2_ONLY: u64 = 0x0002_0002;
        let same = Place {
            position: self.place.position,
            ..then
        };
        if same != self.place || then.position < self.first || then.position > self.place.position {
            return None;
        }
        let mut changed = HashSet::new();
        let mut buffer = vec![0u64; 32 * 1024];
        let mut position = then.position;
        while position < self.place.position {
            let request = [
                position as u64,
                ALL_REASONS,
                0,
                0,
                self.place.journal,
                VERSION_2_ONLY,
            ];
            let length = control(
                &self.volume,
                FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                &request,
                &mut buffer,
            )?;
            let next = buffer[0] as i64;
            if next <= position {
                return None;
            }
            position = next;
            read_records(as_bytes(&buffer).get(8..length)?, &mut changed)?;
        }
        Some(changed)
    }
}

fn control(volume: &Handle, code: u32, input: &[u64], output: &mut [u64]) -> Option<usize> {
    let mut length = 0u32;
    let done = unsafe {
        DeviceIoControl(
            volume.0,
            code,
            input.as_ptr().cast(),
            size_of_val(input) as u32,
            output.as_mut_ptr().cast(),
            size_of_val(output) as u32,
            &mut length,
            null_mut(),
        )
    };
    (done != 0).then_some(length as usize)
}

fn as_bytes(words: &[u64]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) }
}

/// Adds the folder of each `USN_RECORD_V2`. A changed folder counts too, because a change of its
/// rights can make it readable.
fn read_records(mut records: &[u8], changed: &mut HashSet<u64>) -> Option<()> {
    const HEADER: usize = 60;
    while !records.is_empty() {
        let number = |at: usize| {
            Some(u64::from_le_bytes(
                records.get(at..at + 8)?.try_into().ok()?,
            ))
        };
        let length = number(0)? as u32 as usize;
        if length < HEADER || length > records.len() {
            return None;
        }
        changed.insert(number(16)?);
        if number(48)? >> 32 & u64::from(FILE_ATTRIBUTE_DIRECTORY) != 0 {
            changed.insert(number(8)?);
        }
        records = &records[length..];
    }
    Some(())
}

/// A finished measurement of one folder.
pub struct Saved {
    pub tree: Folder,
    /// Local time in ISO 8601 format.
    pub time: String,
    place: Place,
}

impl Saved {
    pub fn changes(&self, journal: &Journal) -> Option<HashSet<u64>> {
        journal.changes_since(self.place)
    }
}

/// The files with the saved measurements. A wrong or old file is only a slower measurement.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

const FILE_PREFIX: &str = "wgd-map-";
const FILE_SUFFIX: &str = ".cache";
const MAX_FILES: usize = 4;
const MAGIC: &[u8; 8] = b"WGDMAP01";

impl Store {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    fn file(&self, root: &Path) -> PathBuf {
        let key = checksum(normalize_for_match(root).as_bytes());
        self.dir
            .join(format!("{FILE_PREFIX}{key:016x}{FILE_SUFFIX}"))
    }

    pub fn load(&self, root: &Path) -> Option<Saved> {
        let data = std::fs::read(self.file(root)).ok()?;
        let (content, sum) = data.split_last_chunk::<8>()?;
        if checksum(content) != u64::from_le_bytes(*sum) {
            return None;
        }
        let mut input = Input(content.strip_prefix(MAGIC)?);
        if input.text()? != normalize_for_match(root).as_str() {
            return None;
        }
        let time = input.text()?.to_string();
        let place = Place {
            volume: u32::try_from(input.number()?).ok()?,
            folder: input.number()?,
            journal: input.number()?,
            position: i64::try_from(input.number()?).ok()?,
        };
        let tree = input.folder(0)?;
        (input.0.is_empty() && tree.id == place.folder).then_some(Saved { tree, time, place })
    }

    /// `journal` must be from before the measurement, so that no change is lost.
    pub fn save(&self, root: &Path, tree: &Folder, journal: &Journal) -> std::io::Result<()> {
        let mut data = MAGIC.to_vec();
        put_text(&mut data, &normalize_for_match(root));
        put_text(&mut data, &UserState::local_timestamp_iso());
        let place = journal.place;
        for number in [
            u64::from(place.volume),
            place.folder,
            place.journal,
            place.position as u64,
        ] {
            put_number(&mut data, number);
        }
        put_folder(&mut data, tree);
        let sum = checksum(&data);
        data.extend(sum.to_le_bytes());

        std::fs::create_dir_all(&self.dir)?;
        let file = self.file(root);
        let temp = file.with_extension("tmp");
        std::fs::write(&temp, data)?;
        std::fs::rename(&temp, &file)?;
        self.remove_old_files();
        Ok(())
    }

    fn remove_old_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter(|e| {
                let name = e.file_name();
                let name = name.to_string_lossy();
                name.strip_prefix(FILE_PREFIX)
                    .and_then(|rest| rest.strip_suffix(FILE_SUFFIX))
                    .is_some_and(|key| key.len() == 16)
            })
            .filter_map(|e| Some((e.metadata().ok()?.last_write_time(), e.path())))
            .collect();
        files.sort_unstable_by(|a, b| b.cmp(a));
        for (_, path) in files.into_iter().skip(MAX_FILES) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Finds a damaged file. It is no protection against a changed one, but nothing is deleted because
/// of these files.
fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3)
    })
}

/// Seven bits in each byte, so small numbers need little space.
fn put_number(data: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        data.push(number as u8 | 0x80);
        number >>= 7;
    }
    data.push(number as u8);
}

fn put_text(data: &mut Vec<u8>, text: &str) {
    put_number(data, text.len() as u64);
    data.extend(text.as_bytes());
}

fn put_folder(data: &mut Vec<u8>, folder: &Folder) {
    put_number(data, folder.id);
    put_text(data, &folder.name);
    data.push(u8::from(folder.incomplete));
    put_number(data, folder.rest.count);
    put_number(data, folder.rest.bytes);
    put_number(data, folder.files.len() as u64);
    for (name, bytes) in &folder.files {
        put_text(data, name);
        put_number(data, *bytes);
    }
    put_number(data, folder.folders.len() as u64);
    for child in &folder.folders {
        put_folder(data, child);
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }

    fn number(&mut self) -> Option<u64> {
        let mut number = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            number |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(number);
            }
        }
        None
    }

    fn text(&mut self) -> Option<&'a str> {
        let length = usize::try_from(self.number()?).ok()?;
        let (text, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        std::str::from_utf8(text).ok()
    }

    /// The name of one entry, never a path.
    fn name(&mut self) -> Option<Box<str>> {
        let name = self.text()?;
        (!name.contains(['\\', '/', ':']) && name != "..").then(|| name.into())
    }

    fn folder(&mut self, depth: usize) -> Option<Folder> {
        const MAX_DEPTH: usize = 400;
        if depth > MAX_DEPTH {
            return None;
        }
        let mut folder = Folder {
            id: self.number()?,
            name: self.name()?,
            incomplete: self.byte()? != 0,
            rest: Rest {
                count: self.number()?,
                bytes: self.number()?,
            },
            ..Default::default()
        };
        for _ in 0..self.number()? {
            folder.files.push((self.name()?, self.number()?));
        }
        for _ in 0..self.number()? {
            folder.folders.push(self.folder(depth + 1)?);
        }
        Some(folder)
    }
}
