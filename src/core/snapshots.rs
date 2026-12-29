//! Small copies of each measurement of the Disk map, so that wgd can show what grew since then.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::blocklist::normalize_for_match;
use crate::core::disk_map::{DiskMap, MapNode};
use crate::core::system::{write_atomic, UserState};

/// Smaller entries are only in the size of their folder. This keeps the files small.
const KEEP_BYTES: u64 = 8 * 1024 * 1024;
/// serde_json stops at a depth of 128, and each level needs two.
const MAX_DEPTH: usize = 40;
/// Smaller changes are normal work of Windows and the apps.
pub const REPORT_BYTES: u64 = 50 * 1024 * 1024;
const MAX_PER_FOLDER: usize = 20;
const MAX_FILES: usize = 60;
const PREFIX: &str = "wgd-size-";
const SUFFIX: &str = ".json";

/// Name, bytes, and the large entries inside.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Node(String, u64, Vec<Node>);

impl Node {
    fn of(node: &MapNode, depth: usize) -> Self {
        let children = node.children.iter();
        let large = children.filter(|c| c.bytes >= KEEP_BYTES && depth < MAX_DEPTH);
        Self(
            node.name.clone(),
            node.bytes,
            large.map(|c| Self::of(c, depth + 1)).collect(),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    path: PathBuf,
    root: Node,
}

impl Snapshot {
    pub fn bytes(&self) -> u64 {
        self.root.1
    }
}

/// Another way of reading sees other folders, so only maps of one kind can be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Standard,
    Elevated,
    FileTable,
}

impl Kind {
    pub fn of(map: &DiskMap, is_elevated: bool) -> Self {
        match (map.used_mft, is_elevated) {
            (true, _) => Self::FileTable,
            (_, true) => Self::Elevated,
            _ => Self::Standard,
        }
    }

    fn letter(self) -> char {
        match self {
            Self::Standard => 's',
            Self::Elevated => 'e',
            Self::FileTable => 't',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    file: PathBuf,
    /// Folder and kind.
    key: String,
    /// `20261229-101500`
    stamp: String,
}

impl Saved {
    /// Local time in ISO 8601 format.
    pub fn time(&self) -> String {
        let s = &self.stamp;
        format!(
            "{}-{}-{}T{}:{}:{}",
            &s[..4],
            &s[4..6],
            &s[6..8],
            &s[9..11],
            &s[11..13],
            &s[13..]
        )
    }

    pub fn load(&self) -> Option<Snapshot> {
        let text = std::fs::read_to_string(&self.file).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Only for distances between two times.
    fn minutes(&self) -> i64 {
        let part = |range: std::ops::Range<usize>| self.stamp[range].parse::<i64>().unwrap_or(0);
        let (year, month, day) = (part(0..4), part(4..6), part(6..8));
        // Days since a fixed date, with March as the first month.
        let (y, m) = if month <= 2 {
            (year - 1, month + 9)
        } else {
            (year, month - 3)
        };
        let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day;
        days * 1440 + part(9..11) * 60 + part(11..13)
    }
}

fn is_stamp(text: &str) -> bool {
    text.len() == 15
        && text.char_indices().all(|(i, c)| match i {
            8 => c == '-',
            _ => c.is_ascii_digit(),
        })
}

fn folder_key(root: &Path) -> String {
    // FNV-1a. The hasher of the standard library can change with each version of Rust.
    let norm = normalize_for_match(root);
    let hash = norm.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

#[derive(Debug, Clone)]
pub struct Snapshots {
    dir: PathBuf,
}

impl Snapshots {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    fn all(&self) -> Vec<Saved> {
        let mut found: Vec<Saved> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let middle = name.strip_prefix(PREFIX)?.strip_suffix(SUFFIX)?;
                let (key, stamp) = middle.split_once('-')?;
                is_stamp(stamp).then(|| Saved {
                    file: entry.path(),
                    key: key.to_string(),
                    stamp: stamp.to_string(),
                })
            })
            .collect();
        found.sort_by(|a, b| b.stamp.cmp(&a.stamp));
        found
    }

    /// All measurements that can be compared with the newest one of `root`, newest first.
    pub fn of(&self, root: &Path) -> Vec<Saved> {
        let folder = folder_key(root);
        let mut found = self.all();
        found.retain(|s| s.key.starts_with(&folder));
        if let Some(key) = found.first().map(|s| s.key.clone()) {
            found.retain(|s| s.key == key);
        }
        found
    }

    /// Without the file, only the comparison is not possible.
    pub fn save(&self, map: &DiskMap, kind: Kind) {
        self.save_at(map, kind, &UserState::local_timestamp_compact());
    }

    fn save_at(&self, map: &DiskMap, kind: Kind, stamp: &str) {
        let snapshot = Snapshot {
            path: map.path.clone(),
            root: Node::of(&map.root, 0),
        };
        let Ok(json) = serde_json::to_string(&snapshot) else {
            return;
        };
        let key = format!("{}{}", folder_key(&map.path), kind.letter());
        let file = self.dir.join(format!("{PREFIX}{key}-{stamp}{SUFFIX}"));
        if write_atomic(&file, &json).is_ok() {
            self.remove_extra(&key);
        }
    }

    fn remove_extra(&self, key: &str) {
        let all = self.all();
        let mut same: Vec<&Saved> = all.iter().filter(|s| s.key == key).collect();
        while same.len() > MAX_PER_FOLDER {
            // The newest and the oldest stay. Between them, the one with the closest neighbors goes.
            let gap = |i: &usize| same[i - 1].minutes() - same[i + 1].minutes();
            let Some(index) = (1..same.len() - 1).min_by_key(gap) else {
                break;
            };
            let _ = std::fs::remove_file(&same.remove(index).file);
        }
        for old in self.all().iter().skip(MAX_FILES) {
            let _ = std::fs::remove_file(&old.file);
        }
    }
}

/// The best first comparison: about a week ago, or else the oldest measurement. `saved` is newest
/// first, and its first entry is the current one.
pub fn default_choice(saved: &[Saved]) -> Option<usize> {
    const WEEK: i64 = 7 * 24 * 60;
    let now = saved.first()?.minutes();
    (1..saved.len())
        .find(|&i| now - saved[i].minutes() >= WEEK)
        .or_else(|| (saved.len() > 1).then(|| saved.len() - 1))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub before: Option<u64>,
    pub now: Option<u64>,
    /// Bytes that no other change inside this folder explains.
    pub bytes: i64,
}

/// The most exact folders and files that explain the difference. Growth is first.
pub fn compare(old: &Snapshot, new: &Snapshot) -> Vec<Change> {
    let mut changes = Vec::new();
    collect(&new.path, &old.root, &new.root, &mut changes);
    changes.sort_by(|a, b| {
        (a.bytes < 0, -a.bytes.abs())
            .cmp(&(b.bytes < 0, -b.bytes.abs()))
            .then_with(|| a.path.cmp(&b.path))
    });
    changes
}

fn difference(now: u64, before: u64) -> i64 {
    now as i64 - before as i64
}

/// Returns the bytes that the new entries of `out` explain.
fn collect(path: &Path, old: &Node, new: &Node, out: &mut Vec<Change>) -> i64 {
    let mut known: HashMap<String, &Node> = old.2.iter().map(|n| (n.0.to_lowercase(), n)).collect();
    let mut explained = 0;
    let mut only_one = |node: &Node, before: Option<u64>, now: Option<u64>| {
        let bytes = difference(now.unwrap_or(0), before.unwrap_or(0));
        if bytes.unsigned_abs() < REPORT_BYTES {
            return 0;
        }
        out.push(Change {
            path: path.join(&node.0),
            before,
            now,
            bytes,
        });
        bytes
    };
    let mut both = Vec::new();
    for child in &new.2 {
        match known.remove(&child.0.to_lowercase()) {
            Some(before) => both.push((before, child)),
            None => explained += only_one(child, None, Some(child.1)),
        }
    }
    for gone in known.into_values() {
        explained += only_one(gone, Some(gone.1), None);
    }
    for (before, now) in both {
        explained += collect(&path.join(&now.0), before, now, out);
    }
    let rest = difference(new.1, old.1) - explained;
    if rest.unsigned_abs() < REPORT_BYTES {
        return explained;
    }
    out.push(Change {
        path: path.to_path_buf(),
        before: Some(old.1),
        now: Some(new.1),
        bytes: rest,
    });
    explained + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn node(name: &str, bytes: u64, children: Vec<MapNode>) -> MapNode {
        MapNode {
            name: name.to_string(),
            is_dir: true,
            bytes,
            children,
            ..Default::default()
        }
    }

    fn map(root: MapNode) -> DiskMap {
        DiskMap {
            path: PathBuf::from(r"C:\"),
            root,
            canceled: false,
            elapsed_ms: 0,
            used_mft: false,
            saved_at: None,
            read_again: None,
        }
    }

    fn snapshot(root: MapNode) -> Snapshot {
        Snapshot {
            path: PathBuf::from(r"C:\"),
            root: Node::of(&root, 0),
        }
    }

    #[test]
    fn a_change_is_named_at_its_most_exact_place() {
        let old = snapshot(node(
            "",
            20 * GB,
            vec![
                node("App", 10 * GB, vec![node("disk.bin", 9 * GB, vec![])]),
                node("Old", 2 * GB, vec![]),
                node("Many", GB, vec![]),
                node("tiny", 1024, vec![]),
            ],
        ));
        let new = snapshot(node(
            "",
            26 * GB,
            vec![
                node("app", 15 * GB, vec![node("disk.bin", 14 * GB, vec![])]),
                node("New", GB, vec![node("x", GB, vec![])]),
                node("Many", 3 * GB, vec![]),
            ],
        ));
        assert_eq!(old.root.2.len(), 3, "small entries are not saved");
        let found: Vec<(String, i64)> = compare(&old, &new)
            .into_iter()
            .map(|c| (c.path.display().to_string(), c.bytes / GB as i64))
            .collect();
        let found: Vec<(&str, i64)> = found.iter().map(|(p, b)| (p.as_str(), *b)).collect();
        assert_eq!(
            found,
            [
                (r"C:\app\disk.bin", 5),
                (r"C:\Many", 2),
                (r"C:\New", 1),
                (r"C:\Old", -2)
            ]
        );
        assert_eq!(found.iter().map(|f| f.1).sum::<i64>(), 6, "nothing is lost");
        assert!(compare(&new, &new).is_empty());
    }

    #[test]
    fn a_move_inside_a_folder_shows_both_places() {
        let with = |a: u64, b: u64| {
            snapshot(node(
                "",
                4 * GB,
                vec![node("a", a * GB, vec![]), node("b", b * GB, vec![])],
            ))
        };
        let found = compare(&with(3, 1), &with(1, 3));
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, Path::new(r"C:\b"));
        assert_eq!(found[1].bytes, -2 * GB as i64);
    }

    #[test]
    fn old_measurements_are_thinned_and_kinds_do_not_mix() {
        let dir = std::env::temp_dir().join(format!("wgd-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Snapshots::new(&dir);
        let map = map(node("", GB, vec![]));
        assert!(store.of(&map.path).is_empty());
        store.save_at(&map, Kind::Standard, "20260101-080000");
        for day in 1..=25 {
            store.save_at(&map, Kind::Standard, &format!("202612{day:02}-080000"));
        }
        // Two measurements on one day are the closest.
        store.save_at(&map, Kind::Standard, "20261225-090000");
        let saved = store.of(Path::new(r"c:\"));
        assert_eq!(saved.len(), MAX_PER_FOLDER);
        assert_eq!(saved[0].time(), "2026-12-25T09:00:00");
        assert_eq!(saved.last().unwrap().time(), "2026-01-01T08:00:00");
        assert_eq!(saved[0].load().unwrap().bytes(), GB);
        let first = default_choice(&saved).unwrap();
        assert!(saved[first].time().as_str() <= "2026-12-18T09:00:00");
        assert_eq!(default_choice(&saved[..1]), None);
        assert_eq!(default_choice(&saved[..2]), Some(1));

        store.save_at(&map, Kind::FileTable, "20261226-080000");
        assert_eq!(store.of(&map.path).len(), 1);
        assert!(store.of(Path::new(r"D:\")).is_empty());
        std::fs::write(dir.join("wgd-size-x-bad.json"), "{").unwrap();
        assert_eq!(store.of(&map.path).len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
