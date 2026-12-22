//! Read-only size map of one folder. Unlike Radar, it keeps small, covered, and protected folders,
//! because the Disk Map must show where all of the space went.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use rayon::prelude::*;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::fs_win32::{canonicalize_drive_root, read_dir_win32, DirEntryInfo};
use crate::core::resolvers::{is_covered, read_mft_files, RadarEntry};

/// Entries of at least this size are always kept, so a level opens without a new disk walk.
const KEEP_BYTES: u64 = 1024 * 1024;
/// The largest entries of the upper levels are kept at any size, so small folders are not empty.
const KEEP_LARGEST: usize = 10;
const KEEP_LARGEST_LEVELS: usize = 4;

/// Entries that are too small to keep, as one sum.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rest {
    pub count: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MapNode {
    pub name: String,
    pub is_dir: bool,
    pub bytes: u64,
    pub files: u64,
    /// `bytes` is only a minimum: a folder inside could not be read, or the run was stopped.
    pub at_least: bool,
    /// Largest first.
    pub children: Vec<MapNode>,
    pub rest: Rest,
}

impl MapNode {
    fn add(&mut self, child: &MapNode) {
        self.bytes = self.bytes.saturating_add(child.bytes);
        self.files = self.files.saturating_add(child.files);
        self.at_least |= child.at_least;
    }

    fn set_children(&mut self, mut children: Vec<MapNode>, level: usize) {
        for child in &children {
            self.add(child);
        }
        children.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
        let largest = if level < KEEP_LARGEST_LEVELS {
            KEEP_LARGEST
        } else {
            0
        };
        let kept = children
            .partition_point(|c| c.bytes >= KEEP_BYTES)
            .max(largest.min(children.len()));
        for small in children.drain(kept..) {
            self.rest.count += 1;
            self.rest.bytes = self.rest.bytes.saturating_add(small.bytes);
        }
        children.shrink_to_fit();
        self.children = children;
    }
}

#[derive(Debug)]
pub struct DiskMap {
    pub path: PathBuf,
    pub root: MapNode,
    pub canceled: bool,
    pub elapsed_ms: u64,
    pub used_mft: bool,
}

/// Direct children of the measured folder with the sizes so far, for a map that grows during the
/// measurement.
#[derive(Default)]
pub struct LiveMap {
    entries: Mutex<Vec<(String, bool)>>,
    bytes: Mutex<Vec<std::sync::Arc<AtomicU64>>>,
    pub files: AtomicU64,
}

impl LiveMap {
    fn start(&self, entries: Vec<(String, bool)>) -> Vec<std::sync::Arc<AtomicU64>> {
        let counters: Vec<_> = entries.iter().map(|_| Default::default()).collect();
        *lock(&self.bytes) = Vec::clone(&counters);
        *lock(&self.entries) = entries;
        counters
    }

    /// The state of the measurement as a map with one level.
    pub fn snapshot(&self) -> MapNode {
        let counters = lock(&self.bytes);
        let children = lock(&self.entries)
            .iter()
            .zip(counters.iter())
            .map(|((name, is_dir), bytes)| MapNode {
                name: name.clone(),
                is_dir: *is_dir,
                bytes: bytes.load(Ordering::Relaxed),
                at_least: true,
                ..Default::default()
            })
            .filter(|child| child.bytes > 0)
            .collect();
        let mut root = MapNode {
            is_dir: true,
            at_least: true,
            ..Default::default()
        };
        root.set_children(children, 0);
        root.files = self.files.load(Ordering::Relaxed);
        root
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Measures `root` with all folders below it. Never follows junctions or symbolic links.
pub fn measure_disk_map(
    root: &Path,
    allow_mft: bool,
    cancel: &AtomicBool,
    live: &LiveMap,
) -> DiskMap {
    let start = Instant::now();
    let path = canonicalize_drive_root(root);
    let from_mft = allow_mft
        .then(|| measure_with_mft(&path, cancel, live))
        .flatten();
    let used_mft = from_mft.is_some();
    let mut node = from_mft.unwrap_or_else(|| measure_with_walk(&path, cancel, live));
    node.name = path.to_string_lossy().into_owned();
    let canceled = cancel.load(Ordering::Relaxed);
    node.at_least |= canceled;
    DiskMap {
        path,
        root: node,
        canceled,
        elapsed_ms: start.elapsed().as_millis() as u64,
        used_mft,
    }
}

struct Walk<'a> {
    cancel: &'a AtomicBool,
    files: &'a AtomicU64,
}

fn measure_with_walk(path: &Path, cancel: &AtomicBool, live: &LiveMap) -> MapNode {
    let mut root = MapNode {
        is_dir: true,
        ..Default::default()
    };
    let Ok(mut entries) = read_dir_win32(path) else {
        root.at_least = true;
        return root;
    };
    entries.retain(|e| !e.is_reparse);
    let counters = live.start(entries.iter().map(|e| (e.name.clone(), e.is_dir)).collect());
    let walk = Walk {
        cancel,
        files: &live.files,
    };
    let children: Vec<MapNode> = entries
        .into_par_iter()
        .zip(counters)
        .map(|(entry, counter)| walk.node(entry, 1, &counter))
        .collect();
    root.set_children(children, 0);
    root
}

impl Walk<'_> {
    fn node(&self, entry: DirEntryInfo, level: usize, counter: &AtomicU64) -> MapNode {
        let mut node = MapNode {
            name: entry.name,
            is_dir: entry.is_dir,
            ..Default::default()
        };
        if !entry.is_dir {
            node.bytes = entry.size;
            node.files = 1;
            counter.fetch_add(entry.size, Ordering::Relaxed);
            self.files.fetch_add(1, Ordering::Relaxed);
            return node;
        }
        if self.cancel.load(Ordering::Relaxed) {
            node.at_least = true;
            return node;
        }
        let Ok(entries) = read_dir_win32(&entry.path) else {
            node.at_least = true;
            return node;
        };
        let (folders, files): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .filter(|e| !e.is_reparse)
            .partition(|e| e.is_dir);
        // One update for each folder, because the counters are shared by all threads.
        counter.fetch_add(files.iter().map(|f| f.size).sum(), Ordering::Relaxed);
        self.files.fetch_add(files.len() as u64, Ordering::Relaxed);
        let mut children: Vec<MapNode> = if folders.len() >= 2 {
            folders
                .into_par_iter()
                .map(|f| self.node(f, level + 1, counter))
                .collect()
        } else {
            folders
                .into_iter()
                .map(|f| self.node(f, level + 1, counter))
                .collect()
        };
        children.extend(files.into_iter().map(|f| MapNode {
            name: f.name,
            bytes: f.size,
            files: 1,
            ..Default::default()
        }));
        node.set_children(children, level);
        node
    }
}

/// Builds the folder tree from a flat list of files, as the `$MFT` gives it.
#[derive(Default)]
struct TreeBuilder {
    folders: HashMap<String, TreeBuilder>,
    files: Vec<(String, u64)>,
}

impl TreeBuilder {
    fn add(&mut self, relative: &Path, bytes: u64) {
        let mut folder = self;
        let mut parts = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                folder.files.push((part, bytes));
                return;
            }
            folder = folder.folders.entry(part).or_default();
        }
    }

    fn finish(self, name: String, level: usize) -> MapNode {
        let mut node = MapNode {
            name,
            is_dir: true,
            ..Default::default()
        };
        let mut children: Vec<MapNode> = self
            .folders
            .into_iter()
            .map(|(name, folder)| folder.finish(name, level + 1))
            .collect();
        children.extend(self.files.into_iter().map(|(name, bytes)| MapNode {
            name,
            bytes,
            files: 1,
            ..Default::default()
        }));
        node.set_children(children, level);
        node
    }
}

fn measure_with_mft(path: &Path, cancel: &AtomicBool, live: &LiveMap) -> Option<MapNode> {
    let mut builder = TreeBuilder::default();
    let complete = read_mft_files(
        path,
        &|| cancel.load(Ordering::Relaxed),
        &mut |rel, bytes| {
            live.files.fetch_add(1, Ordering::Relaxed);
            builder.add(rel, bytes);
        },
    )?;
    let mut root = builder.finish(String::new(), 0);
    root.at_least = !complete;
    Some(root)
}

/// Direct subfolders above `threshold_bytes` that no rule covers, in the form of a Radar result.
pub fn radar_entries(
    map: &DiskMap,
    threshold_bytes: u64,
    covered_paths: &HashSet<String>,
    blocklist: &HardBlocklist,
) -> Vec<RadarEntry> {
    map.root
        .children
        .iter()
        .filter(|n| n.is_dir && n.bytes >= threshold_bytes)
        .map(|n| (map.path.join(&n.name), n))
        .filter(|(path, _)| !is_covered(&normalize_for_match(path), covered_paths))
        .map(|(path, n)| RadarEntry {
            protected: blocklist.is_blocked_for_recursive_delete(&path).is_some(),
            path,
            bytes: n.bytes,
            files: n.files,
            read_only: true,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(name: &str, bytes: u64) -> MapNode {
        MapNode {
            name: name.into(),
            bytes,
            files: 1,
            ..Default::default()
        }
    }

    #[test]
    fn small_entries_become_one_sum_and_no_byte_is_lost() {
        let mut node = MapNode::default();
        let children = (0..40).map(|n| leaf(&format!("f{n:02}"), n)).collect();
        node.set_children(children, 0);
        assert_eq!(node.children.len(), KEEP_LARGEST);
        assert_eq!(node.children[0].bytes, 39);
        assert_eq!(node.rest.count, 30);
        let kept: u64 = node.children.iter().map(|c| c.bytes).sum();
        assert_eq!(kept + node.rest.bytes, node.bytes);
        assert_eq!(node.bytes, (0..40).sum::<u64>());

        // Deep levels keep only large entries.
        let mut deep = MapNode::default();
        deep.set_children(vec![leaf("big", KEEP_BYTES), leaf("small", 5)], 9);
        assert_eq!((deep.children.len(), deep.rest.count), (1, 1));
        assert_eq!(deep.files, 2);
    }

    #[test]
    fn mft_files_build_the_same_tree_as_folders() {
        let mut builder = TreeBuilder::default();
        builder.add(Path::new(r"a\b\one.bin"), 5);
        builder.add(Path::new(r"a\two.bin"), 7);
        builder.add(Path::new("three.bin"), 1);
        let root = builder.finish("root".into(), 0);
        assert_eq!((root.bytes, root.files), (13, 3));
        assert_eq!(root.children[0].name, "a");
        assert_eq!(root.children[0].bytes, 12);
        assert_eq!(root.children[0].children[0].name, "two.bin");
        assert!(root.children[0].children[1].is_dir);
        assert!(!root.children[1].is_dir);
    }
}
