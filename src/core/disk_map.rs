//! Read-only size map of one folder. Unlike Radar, it keeps small, covered, and protected folders,
//! because the Disk Map must show where all of the space went.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use rayon::prelude::*;

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::folder_index::{Folder, Journal, Reader, Store};
use crate::core::fs_win32::{canonicalize_drive_root, with_disk_threads};
use crate::core::resolvers::{is_covered, read_mft_files, RadarEntry};

/// Entries of at least this size are always kept, so a level opens without a new disk walk.
pub(crate) const KEEP_BYTES: u64 = 1024 * 1024;
/// The largest entries of the upper levels are kept at any size, so small folders are not empty.
pub(crate) const KEEP_LARGEST: usize = 10;
const KEEP_LARGEST_LEVELS: usize = 4;

pub(crate) fn keeps_largest(level: usize) -> bool {
    level < KEEP_LARGEST_LEVELS
}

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
        let largest = if keeps_largest(level) {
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
    /// Local time of a saved measurement in ISO 8601 format. `None` if this one is new.
    pub saved_at: Option<String>,
    /// Number of folders that were read again, if the others came from the saved measurement.
    pub read_again: Option<u64>,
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

/// Measures `root` with all folders below it. Never follows junctions or symbolic links. With a
/// `store`, it saves the result and uses the saved one for all folders without a change. `on_saved`
/// gets the saved map before the measurement starts.
pub fn measure_disk_map(
    root: &Path,
    allow_mft: bool,
    cancel: &AtomicBool,
    live: &LiveMap,
    store: Option<&Store>,
    on_saved: impl FnOnce(DiskMap),
) -> DiskMap {
    let start = Instant::now();
    let path = canonicalize_drive_root(root);
    let finished = |mut node: MapNode| {
        node.name = path.to_string_lossy().into_owned();
        let canceled = cancel.load(Ordering::Relaxed);
        node.at_least |= canceled;
        DiskMap {
            path: path.clone(),
            root: node,
            canceled,
            elapsed_ms: start.elapsed().as_millis() as u64,
            used_mft: false,
            saved_at: None,
            read_again: None,
        }
    };
    if let Some(node) = allow_mft
        .then(|| measure_with_mft(&path, cancel, live))
        .flatten()
    {
        return DiskMap {
            used_mft: true,
            ..finished(node)
        };
    }

    let journal = store.and_then(|_| Journal::open(&path));
    let saved = store.and_then(|store| store.load(&path));
    let mut tree = None;
    if let Some(saved) = saved {
        on_saved(DiskMap {
            saved_at: Some(saved.time.clone()),
            ..finished(map_of(&saved.tree, 0))
        });
        let changed = journal.as_ref().and_then(|j| saved.changes(j));
        tree = changed.map(|changed| (saved.tree, changed));
    }
    let known = tree.is_some();
    let (mut tree, changed) = tree.unwrap_or_else(|| {
        let id = journal.as_ref().map_or(0, Journal::folder_id);
        (Folder::unread(id, ""), HashSet::new())
    });
    let reader = Reader {
        changed: &changed,
        cancel,
        files: &live.files,
        read: AtomicU64::new(0),
    };
    with_disk_threads(|| measure_folder(&reader, &mut tree, &path, live));
    if let (Some(store), Some(journal), false) = (store, &journal, cancel.load(Ordering::Relaxed)) {
        // Without the file, the next measurement is only slower.
        let _ = store.save(&path, &tree, journal);
    }
    DiskMap {
        read_again: known.then(|| reader.read.load(Ordering::Relaxed)),
        ..finished(map_of(&tree, 0))
    }
}

fn measure_folder(reader: &Reader, root: &mut Folder, path: &Path, live: &LiveMap) {
    if reader.needs_reading(root) {
        reader.list(root, path, 0);
    }
    let folders = root.folders.iter().map(|f| (f.name.to_string(), true));
    let files = root.files.iter().map(|f| (f.0.to_string(), false));
    let counters = live.start(folders.chain(files).collect());
    for (file, counter) in root.files.iter().zip(&counters[root.folders.len()..]) {
        counter.store(file.1, Ordering::Relaxed);
    }
    let files = root.files.len() as u64 + root.rest.count;
    live.files.fetch_add(files, Ordering::Relaxed);
    root.folders
        .par_iter_mut()
        .zip(&counters)
        .for_each(|(child, counter)| {
            let path = path.join(&*child.name);
            reader.update(child, &path, 1, counter);
        });
}

fn map_of(folder: &Folder, level: usize) -> MapNode {
    let mut node = MapNode {
        name: folder.name.to_string(),
        is_dir: true,
        bytes: folder.rest.bytes,
        files: folder.rest.count,
        at_least: folder.incomplete,
        rest: folder.rest,
        ..Default::default()
    };
    let mut children: Vec<MapNode> = if folder.folders.len() >= 2 {
        folder
            .folders
            .par_iter()
            .map(|f| map_of(f, level + 1))
            .collect()
    } else {
        folder
            .folders
            .iter()
            .map(|f| map_of(f, level + 1))
            .collect()
    };
    children.extend(folder.files.iter().map(|(name, bytes)| MapNode {
        name: name.to_string(),
        bytes: *bytes,
        files: 1,
        ..Default::default()
    }));
    node.set_children(children, level);
    node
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

    fn measure(root: &Path, store: Option<&Store>) -> (DiskMap, Option<DiskMap>) {
        let mut saved = None;
        let live = LiveMap::default();
        let cancel = AtomicBool::new(false);
        let map = measure_disk_map(root, false, &cancel, &live, store, |map| saved = Some(map));
        assert_eq!(live.files.load(Ordering::Relaxed), map.root.files);
        assert_eq!(live.snapshot().bytes, map.root.bytes - map.root.rest.bytes);
        (map, saved)
    }

    /// The order of equal sizes does not matter for the user, but it is always the same.
    fn same(a: &MapNode, b: &MapNode) -> bool {
        (&a.name, a.bytes, a.files, a.at_least, a.rest)
            == (&b.name, b.bytes, b.files, b.at_least, b.rest)
            && a.children.len() == b.children.len()
            && a.children.iter().zip(&b.children).all(|(a, b)| same(a, b))
    }

    #[test]
    fn a_saved_map_with_the_changes_is_the_same_as_a_new_one() {
        use std::fs;
        let base = std::env::temp_dir().join(format!("wgd-index-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, state) = (base.join("root"), base.join("state"));
        fs::create_dir_all(&state).unwrap();
        for a in 0..6 {
            for b in 0..5 {
                let dir = root
                    .join(format!("a{a}"))
                    .join(format!("b{b}"))
                    .join("deep");
                fs::create_dir_all(&dir).unwrap();
                for (n, folder) in dir.ancestors().take(3).enumerate() {
                    let file = folder.join(format!("f{b}.bin"));
                    fs::write(file, vec![1u8; 100 * (a + 1) * (b + 1) + n]).unwrap();
                }
            }
        }
        fs::write(root.join("large.bin"), vec![0u8; KEEP_BYTES as usize + 5]).unwrap();
        let store = Store::new(&state);
        let (first, saved) = measure(&root, Some(&store));
        assert!(saved.is_none() && first.read_again.is_none());
        assert!(same(&first.root, &measure(&root, None).0.root));
        if Journal::open(&root).is_none() {
            eprintln!("skipped: this drive has no change journal");
            return;
        }

        let (second, saved) = measure(&root, Some(&store));
        assert!(same(&first.root, &saved.unwrap().root));
        assert!(same(&first.root, &second.root));
        let quiet = second.read_again.unwrap();
        assert!(quiet <= 1, "{quiet} folders were read without a change");

        // Every kind of change, and also a folder that replaces one with the same name.
        fs::write(root.join(r"a0\b0\deep\new.bin"), vec![0u8; 777]).unwrap();
        fs::write(root.join(r"a0\b1\f1.bin"), vec![0u8; 9]).unwrap();
        fs::remove_file(root.join(r"a1\b1\deep\f1.bin")).unwrap();
        fs::remove_dir_all(root.join(r"a1\b2")).unwrap();
        fs::rename(root.join(r"a2\b0"), root.join(r"a2\renamed")).unwrap();
        fs::rename(root.join(r"a2\b1"), root.join(r"a3\moved")).unwrap();
        fs::rename(root.join("a4"), root.join(r"a5\a4")).unwrap();
        fs::remove_dir_all(root.join(r"a3\b3")).unwrap();
        fs::create_dir_all(root.join(r"a3\b3\other")).unwrap();
        fs::write(root.join(r"a3\b3\other\x"), b"four").unwrap();
        fs::write(root.join(r"a3\moved\deep\after"), b"later").unwrap();
        let (third, _) = measure(&root, Some(&store));
        assert!(same(&third.root, &measure(&root, None).0.root));
        let read = third.read_again.unwrap();
        assert!((5..25).contains(&read), "{read} folders were read");

        // A damaged file is the same as no file.
        let file = fs::read_dir(&state)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let good = fs::read(&file).unwrap();
        for at in [3, good.len() / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 0x10;
            fs::write(&file, bad).unwrap();
            assert!(store.load(&root).is_none(), "byte {at}");
        }
        fs::write(&file, &good[..good.len() / 3]).unwrap();
        let (again, saved) = measure(&root, Some(&store));
        assert!(saved.is_none() && again.read_again.is_none());
        assert!(same(&again.root, &third.root));

        // Another folder at the same place has other content.
        fs::rename(&root, base.join("old")).unwrap();
        fs::create_dir_all(root.join("only")).unwrap();
        let (other, saved) = measure(&root, Some(&store));
        assert!(saved.is_some() && other.read_again.is_none());
        assert_eq!(other.root.bytes, 0);
        fs::remove_dir_all(&base).unwrap();
    }
}
