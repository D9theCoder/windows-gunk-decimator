//! Parts of an item, large files, duplicates, the space of Windows, and the limit of the history.

use std::collections::HashSet;
use std::fs::{File, FileTimes};
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use windows_gunk_decimator::core::blocklist::HardBlocklist;
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::diagnostics::load_cleanup_reports;
use windows_gunk_decimator::core::engine::{clean_selected, scan_all, CleanupReport, ScanItem};
use windows_gunk_decimator::core::finder::{best_copy, same_content, wasted, Search};
use windows_gunk_decimator::core::parts::{can_choose, list_parts, narrow, widen};
use windows_gunk_decimator::core::rules::{parse_rules_toml, EMBEDDED_RULES_TOML};
use windows_gunk_decimator::core::system::{UserState, Win32ServiceController, MAX_LOGS};
use windows_gunk_decimator::core::windows_space::{measure, Kind};

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("wgd-choice-{label}-{}-{number}", std::process::id());
        let root = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn ctx(&self) -> UserContext {
        UserContext::synthetic_for_test(&self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn file(path: &Path, content: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn make_old(path: &Path, days: u64) {
    let time = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
    let times = FileTimes::new().set_modified(time).set_created(time);
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(times).unwrap();
}

fn scan(ctx: &UserContext, rule: &str) -> ScanItem {
    let rules = parse_rules_toml(rule).unwrap();
    let items = scan_all(ctx, &rules, &HashSet::new(), |_, _, _| {}).items;
    items.into_iter().find(|i| i.rule_id == "demo").unwrap()
}

fn clean(ctx: &UserContext, item: &ScanItem) -> CleanupReport {
    clean_selected(
        ctx,
        std::slice::from_ref(item),
        &HashSet::from([item.rule_id.clone()]),
        false,
        false,
        &Win32ServiceController,
        None,
        |_, _, _| {},
    )
}

const RULE: &str = r"
[[rules]]
id = 'demo'
name = 'Demo'
tier = 1
targets = ['%LOCALAPPDATA%\Models']
exclude = ['%LOCALAPPDATA%\Models\kept']
";

fn models(ctx: &UserContext) -> PathBuf {
    let models = ctx.local_app_data.join("Models");
    file(&models.join(r"one\a.bin"), &[1; 3000]);
    file(&models.join(r"two\deep\b.bin"), &[1; 2000]);
    file(&models.join("c.bin"), &[1; 1000]);
    file(&models.join(r"kept\d.bin"), &[1; 500]);
    file(&models.join(r"locked\disk.vhdx"), &[1; 400]);
    models
}

#[test]
fn a_cleanup_touches_only_the_chosen_parts() {
    let folder = Folder::new("parts");
    let ctx = folder.ctx();
    let models = models(&ctx);
    let blocklist = HardBlocklist::from_context(&ctx);
    let go = AtomicBool::new(false);
    let mut item = scan(&ctx, RULE);
    assert!(can_choose(&item));
    let before = (item.bytes, item.files, item.paths.clone());

    let parts = list_parts(&item, &blocklist, &go);
    let labels: Vec<(&str, u64)> = parts.iter().map(|p| (p.label.as_str(), p.bytes)).collect();
    assert_eq!(labels, [("one", 3000), ("two", 2000), ("c.bin", 1000)]);

    let outside = ctx.local_app_data.join("Other");
    file(&outside.join("x.bin"), &[1; 10]);
    let chosen = [
        models.join("two"),
        models.join("c.bin"),
        models.join("kept"),
        models.join(r"one\a.bin"),
        models.join(r"..\Other"),
        outside.clone(),
        models.join("gone"),
    ];
    assert!(narrow(&mut item, &chosen, &blocklist, &go));
    assert_eq!(item.paths, chosen[..2], "only direct parts of the item");
    assert_eq!((item.bytes, item.files), (3000, 2));
    // The card still offers everything.
    assert_eq!(list_parts(&item, &blocklist, &go), parts);

    // A file that comes later is not a part of the selection.
    file(&models.join("later.bin"), &[1; 50]);
    let report = clean(&ctx, &item);
    assert_eq!(
        (report.total_bytes_freed, report.total_files_deleted),
        (3000, 2)
    );
    assert!(!models.join("two").exists() && !models.join("c.bin").exists());
    for kept in [
        r"one\a.bin",
        "later.bin",
        r"kept\d.bin",
        r"locked\disk.vhdx",
    ] {
        assert!(models.join(kept).exists(), "{kept}");
    }
    assert!(outside.join("x.bin").exists());

    // Nothing of the selection is left, so the item is complete again.
    let chosen = item.paths.clone();
    assert!(!narrow(&mut item, &chosen, &blocklist, &go));
    assert!(item.whole.is_none());
    assert_eq!((item.bytes, item.files, item.paths.clone()), before);
    assert!(!item.delete_root_dirs);
    widen(&mut item);
    assert_eq!(item.bytes, before.0);
}

#[test]
fn a_time_limit_still_works_in_a_chosen_part() {
    let folder = Folder::new("age");
    let ctx = folder.ctx();
    let models = models(&ctx);
    make_old(&models.join(r"one\a.bin"), 3);
    file(&models.join(r"one\new.bin"), &[1; 70]);
    let mut item = scan(&ctx, &format!("{RULE}min_age_hours = 24\n"));
    let blocklist = HardBlocklist::from_context(&ctx);
    let go = AtomicBool::new(false);
    let parts = list_parts(&item, &blocklist, &go);
    assert_eq!(parts.len(), 1, "the others are too new");
    assert!(narrow(&mut item, &[models.join("one")], &blocklist, &go));
    assert_eq!((item.bytes, item.too_new_bytes), (3000, 70));
    clean(&ctx, &item);
    assert!(!models.join(r"one\a.bin").exists() && models.join(r"one\new.bin").exists());
}

#[test]
fn some_items_have_no_parts() {
    let folder = Folder::new("whole");
    let ctx = folder.ctx();
    models(&ctx);
    let mut item = scan(&ctx, RULE);
    item.rule_id = "ollama-models".into();
    assert!(!can_choose(&item), "a part of these files is of no use");
    item.rule_id = "demo".into();
    item.read_only = true;
    assert!(!can_choose(&item));
    item.read_only = false;
    item.delete_root_dirs = true;
    assert!(!can_choose(&item), "one folder that goes as a whole");
}

#[test]
fn linked_files_count_only_the_space_that_comes_back() {
    let folder = Folder::new("links");
    let ctx = folder.ctx();
    let models = models(&ctx);
    let used = folder.0.join(r"project\a.bin");
    std::fs::create_dir_all(used.parent().unwrap()).unwrap();
    std::fs::hard_link(models.join(r"one\a.bin"), &used).unwrap();
    let mut item = scan(&ctx, &format!("{RULE}shared_files = true\n"));
    assert_eq!((item.bytes, item.linked_bytes), (3000, 3000));
    let blocklist = HardBlocklist::from_context(&ctx);
    let chosen = [models.join("one"), models.join("c.bin")];
    assert!(narrow(
        &mut item,
        &chosen,
        &blocklist,
        &AtomicBool::new(false)
    ));
    assert_eq!((item.bytes, item.linked_bytes), (1000, 3000));
}

#[test]
fn a_part_of_the_old_workspaces_counts_only_its_own_files() {
    let folder = Folder::new("workspaces");
    let ctx = folder.ctx();
    let storage = ctx.app_data.join(r"Code\User\workspaceStorage");
    for (name, chats) in [("one", 1), ("two", 5)] {
        // A drive that is always there, and a project that is not.
        let project = format!(r#"{{"folder":"file:///c%3A/wgd-missing-project-{name}"}}"#);
        file(
            &storage.join(name).join("workspace.json"),
            project.as_bytes(),
        );
        for index in 0..chats {
            let chat = storage.join(name).join(format!(r"chats\{index}\chat.json"));
            file(&chat, &[1; 1000]);
        }
    }
    let items = scan_all(&ctx, &[], &HashSet::new(), |_, _, _| {}).items;
    let mut item = items.into_iter().find(|i| i.opt_in.is_some()).unwrap();
    let all = (item.bytes, item.files, item.dirs);
    assert_eq!((item.paths.len(), item.files), (2, 8));
    assert!(can_choose(&item));

    let blocklist = HardBlocklist::from_context(&ctx);
    let go = AtomicBool::new(false);
    let parts = list_parts(&item, &blocklist, &go);
    let small = parts.iter().find(|p| p.path.ends_with("one")).unwrap();
    assert!(narrow(
        &mut item,
        std::slice::from_ref(&small.path),
        &blocklist,
        &go
    ));
    assert_eq!((item.bytes, item.files), (small.bytes, 2));
    assert!(item.dirs < all.2);
    widen(&mut item);
    assert_eq!((item.bytes, item.files, item.dirs), all);
}

fn search<T>(ctx: &UserContext, ignored: &[&Path], work: impl FnOnce(&Search) -> T) -> T {
    use windows_gunk_decimator::core::blocklist::normalize_for_match;
    let blocklist = HardBlocklist::from_context(ctx);
    let ignored = ignored.iter().map(|p| normalize_for_match(p)).collect();
    work(&Search {
        blocklist: &blocklist,
        ignored: &ignored,
        cancel: &AtomicBool::new(false),
        files: AtomicU64::new(0),
    })
}

#[test]
fn large_files_have_an_age_and_protected_ones_are_locked() {
    let folder = Folder::new("large");
    let ctx = folder.ctx();
    let home = &ctx.user_profile;
    file(&home.join(r"Downloads\old.iso"), &[1; 5000]);
    make_old(&home.join(r"Downloads\old.iso"), 400);
    file(&home.join(r"Documents\film.mp4"), &[1; 4000]);
    file(&home.join(r"Games\steamapps\common\x\pak.bin"), &[1; 3000]);
    file(&home.join(r"Hidden\h.bin"), &[1; 3000]);
    file(&home.join(r"Downloads\small.txt"), &[1; 10]);
    file(&home.join(r"$Recycle.Bin\gone.bin"), &[1; 9000]);

    let hidden = home.join("Hidden");
    let found = search(&ctx, &[&hidden], |s| {
        let found = s.large_files(std::slice::from_ref(home), 1000);
        assert_eq!(s.files.load(Ordering::Relaxed), 5);
        found
    });
    let names: Vec<(&str, bool)> = found
        .iter()
        .map(|f| {
            (
                f.path.file_name().unwrap().to_str().unwrap(),
                f.locked.is_some(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [("old.iso", false), ("film.mp4", true), ("pak.bin", true)]
    );
    // File times can be some milliseconds behind the clock that `make_old` uses.
    const HOUR: u64 = 3600 * 10_000_000;
    let now = found[1].mtime.max(found[1].ctime) + HOUR;
    assert_eq!(found[0].idle_days(now), 400);
    assert_eq!(found[1].idle_days(now), 0);
}

#[test]
fn duplicates_have_the_same_content_and_no_links() {
    let folder = Folder::new("same");
    let ctx = folder.ctx();
    let home = &ctx.user_profile;
    let mut content = vec![7u8; 300_000];
    file(&home.join(r"Downloads\a.bin"), &content);
    file(&home.join(r"Downloads\copy\a (1).bin"), &content);
    make_old(&home.join(r"Downloads\copy\a (1).bin"), 10);
    file(&home.join(r"Documents\a.bin"), &content);
    // The same length, start, and end.
    content[150_000] = 8;
    file(&home.join(r"Downloads\other.bin"), &content);
    file(&home.join(r"code\node_modules\x\other.bin"), &content);
    file(&home.join(r".git\other.bin"), &content);
    let linked = home.join(r"Downloads\linked.bin");
    std::fs::hard_link(home.join(r"Downloads\other.bin"), linked).unwrap();

    let read = AtomicU64::new(0);
    let groups = search(&ctx, &[], |s| {
        s.duplicates(std::slice::from_ref(home), 1000, &|done, total| {
            assert!(done <= total);
            read.fetch_max(done, Ordering::Relaxed);
        })
    });
    assert_eq!(groups.len(), 1, "{groups:?}");
    let group = &groups[0];
    assert_eq!((group.len(), wasted(group)), (3, 600_000));
    assert!(read.into_inner() >= 900_000);
    let kept = &group[best_copy(group)];
    assert!(kept.locked.is_some() && kept.path.ends_with(r"Documents\a.bin"));
    let free: Vec<_> = group
        .iter()
        .filter(|f| f.locked.is_none())
        .cloned()
        .collect();
    assert!(
        free[best_copy(&free)].path.ends_with("a (1).bin"),
        "the oldest"
    );

    let go = AtomicBool::new(false);
    let (a, b) = (&group[0].path, &group[1].path);
    assert!(same_content(a, b, &go));
    assert!(!same_content(a, a, &go), "a file is not its own copy");
    assert!(!same_content(a, &home.join(r"Downloads\other.bin"), &go));
    assert!(!same_content(a, &home.join("gone.bin"), &go));
    assert!(
        !same_content(a, b, &AtomicBool::new(true)),
        "a stop deletes nothing"
    );
}

#[test]
fn a_protected_file_is_never_deleted_also_if_it_was_chosen() {
    let folder = Folder::new("blocked");
    let ctx = folder.ctx();
    let photo = ctx.user_profile.join(r"Pictures\photo.jpg");
    let iso = ctx.user_profile.join(r"Downloads\x.iso");
    file(&photo, &[1; 100]);
    file(&iso, &[1; 200]);
    for (path, stays) in [(&photo, true), (&iso, false)] {
        clean(&ctx, &ScanItem::for_file("large-file", path.clone(), 100));
        assert_eq!(path.exists(), stays, "{}", path.display());
    }
}

#[test]
fn the_space_of_windows_is_only_measured() {
    let folder = Folder::new("windows");
    let ctx = folder.ctx();
    file(&folder.0.join(r"Windows.old\Windows\x.dll"), &[1; 5000]);
    file(&folder.0.join("hiberfil.sys"), &[1; 4000]);
    file(&folder.0.join("pagefile.sys"), &[1; 2000]);
    file(&folder.0.join("swapfile.sys"), &[1; 1000]);
    file(&ctx.windir.join(r"WinSxS\amd64\old.dll"), &[1; 300]);
    file(&ctx.windir.join(r"WinSxS\amd64\used.dll"), &[1; 9000]);
    std::fs::create_dir_all(ctx.windir.join("System32")).unwrap();
    std::fs::hard_link(
        ctx.windir.join(r"WinSxS\amd64\used.dll"),
        ctx.windir.join(r"System32\used.dll"),
    )
    .unwrap();
    let go = AtomicBool::new(false);
    let found = measure(&ctx, &go, |_| None, |_| {});
    let sizes: Vec<_> = found.iter().map(|s| (s.kind, s.bytes)).collect();
    assert_eq!(
        sizes,
        [
            (Kind::OldWindows, Some(5000)),
            (Kind::Hibernation, Some(4000)),
            (Kind::PageFile, Some(3000)),
            (Kind::ComponentStore, Some(300)),
            (Kind::RestorePoints, None),
        ]
    );
    let none = measure(&ctx, &go, |_| Some(0), |_| {});
    assert!(none.iter().all(|s| s.kind != Kind::RestorePoints));
    assert!(folder.0.join("hiberfil.sys").exists());

    for space in &found {
        let tool = space.kind.tool();
        assert!(!tool.program.contains(['\\', '/']), "{tool:?}");
        // A program that changes something at once has a question.
        let is_window =
            tool.program.starts_with("SystemProperties") || tool.program == "cleanmgr.exe";
        assert_eq!(tool.question.is_none(), is_window, "{tool:?}");
    }
}

#[test]
fn the_history_keeps_only_the_newest_runs() {
    let folder = Folder::new("logs");
    let ctx = folder.ctx();
    let report = clean(&ctx, &ScanItem::for_file("x", folder.0.join("gone"), 0));
    let json = serde_json::to_string(&report).unwrap();
    let other = folder.0.join("wgd-log-notes.json");
    std::fs::write(&other, "{}").unwrap();
    for n in 0..MAX_LOGS + 5 {
        let name = format!("wgd-log-20200101-000000-{}", n + 1);
        std::fs::write(folder.0.join(format!("{name}.json")), &json).unwrap();
        std::fs::write(folder.0.join(format!("{name}.txt")), "x").unwrap();
    }
    let (newest, _) = UserState::write_cleanup_log(&folder.0, &report).unwrap();
    assert!(newest.exists() && other.exists());
    assert_eq!(load_cleanup_reports(&folder.0).len(), MAX_LOGS);
    for (number, stays) in [(1, false), (6, false), (7, true), (MAX_LOGS + 5, true)] {
        for extension in ["json", "txt"] {
            let name = format!("wgd-log-20200101-000000-{number}.{extension}");
            assert_eq!(folder.0.join(&name).exists(), stays, "{name}");
        }
    }
}

#[test]
fn the_new_rules_keep_logins_and_need_a_review_if_a_new_download_is_manual() {
    let folder = Folder::new("rules");
    let ctx = folder.ctx();
    let (local, roaming, home) = (&ctx.local_app_data, &ctx.app_data, &ctx.user_profile);
    let cleaned = [
        local.join(r"Opera Software\Opera Stable\Default\Cache\a"),
        local.join(r"Opera Software\Opera GX Stable\Cache\a"),
        roaming.join(r"Opera Software\Opera Stable\Default\Code Cache\a"),
        local.join(r"Vivaldi\User Data\Default\Cache\a"),
        roaming.join(r"Slack\Cache\a"),
        roaming.join(r"Slack\logs\a"),
        local.join(r"vcpkg\archives\a"),
        home.join(r"miniconda3\pkgs\a"),
        home.join(r".m2\repository\a"),
        home.join(r".ollama\models\blobs\a"),
        local.join(r"ms-playwright\chromium\a"),
    ];
    let kept = [
        roaming.join(r"Opera Software\Opera Stable\Default\Login Data"),
        local.join(r"Vivaldi\User Data\Default\Bookmarks"),
        roaming.join(r"Slack\Local Storage\a"),
        home.join(r"miniconda3\envs\work\a"),
        home.join(r".m2\settings.xml"),
        home.join(r".ollama\id_ed25519"),
    ];
    for path in cleaned.iter().chain(&kept) {
        file(path, &[1; 100]);
    }
    let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    let tier = |id: &str| rules.iter().find(|r| r.id == id).unwrap().tier;
    for id in [
        "playwright-browsers",
        "conda-packages",
        "maven-repository",
        "ollama-models",
    ] {
        assert_eq!(tier(id), 2, "{id}");
    }
    let items = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {}).items;
    for item in &items {
        clean(&ctx, item);
    }
    for path in &cleaned {
        assert!(!path.exists(), "{}", path.display());
    }
    for path in &kept {
        assert!(path.exists(), "{}", path.display());
    }
}
