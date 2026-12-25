//! Files that are too new, and folders that belong to more than one rule.

use std::collections::HashSet;
use std::fs::{File, FileTimes};
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use windows_gunk_decimator::core::blocklist::HardBlocklist;
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::diagnostics::{check_target, TargetCheck};
use windows_gunk_decimator::core::engine::{
    clean_selected, counted_twice, scan_all, test_rule, ScanItem,
};
use windows_gunk_decimator::core::fs_win32::exclude_covers;
use windows_gunk_decimator::core::rules::{parse_rules_toml, Rule, EMBEDDED_RULES_TOML};
use windows_gunk_decimator::core::system::Win32ServiceController;

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("wgd-scan-{label}-{}-{number}", std::process::id());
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

fn file(path: &Path, size: usize, age_hours: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, vec![1u8; size]).unwrap();
    let time = SystemTime::now() - Duration::from_secs(age_hours * 3600);
    let times = FileTimes::new().set_modified(time).set_created(time);
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(times).unwrap();
}

fn rules(text: &str) -> Vec<Rule> {
    parse_rules_toml(text).unwrap()
}

fn scan(ctx: &UserContext, rules: &[Rule]) -> Vec<ScanItem> {
    scan_all(ctx, rules, &HashSet::new(), |_, _, _| {}).items
}

fn item<'a>(items: &'a [ScanItem], id: &str) -> &'a ScanItem {
    let mut items = items.iter();
    items.find(|i| i.rule_id == id).unwrap()
}

#[test]
fn both_amounts_come_from_one_scan_and_only_one_is_in_the_totals() {
    let folder = Folder::new("new");
    let ctx = folder.ctx();
    let cache = ctx.local_app_data.join("Vendor");
    file(&cache.join("old.bin"), 1000, 48);
    file(&cache.join(r"sub\new.bin"), 5000, 1);
    file(&cache.join(r"sub\deep\new.bin"), 300, 2);
    file(&ctx.local_app_data.join(r"Fresh\new.bin"), 700, 1);
    let rules = rules(
        r"
[[rules]]
id = 'mixed'
name = 'Mixed'
tier = 1
targets = ['%LOCALAPPDATA%\Vendor']
min_age_hours = 24
[[rules]]
id = 'fresh'
name = 'Fresh'
tier = 1
targets = ['%LOCALAPPDATA%\Fresh']
min_age_hours = 72
[[rules]]
id = 'no-limit'
name = 'No limit'
targets = ['%LOCALAPPDATA%\Vendor']
",
    );
    let items = scan(&ctx, &rules);

    let mixed = item(&items, "mixed");
    assert_eq!((mixed.bytes, mixed.files), (1000, 1));
    assert_eq!((mixed.too_new_bytes, mixed.too_new_files), (5300, 2));
    assert_eq!(mixed.path_bytes, [1000]);
    let note = mixed.too_new_note().unwrap();
    assert_eq!(note, "1000 B can be cleaned, 5.2 KB is newer than 24 hours");
    assert!(mixed.checked_default);

    // The row stays in the list, but it is not selected and counts nothing.
    let fresh = item(&items, "fresh");
    assert_eq!((fresh.bytes, fresh.files, fresh.paths.len()), (0, 0, 1));
    assert_eq!((fresh.too_new_bytes, fresh.too_new_files), (700, 1));
    assert!(!fresh.checked_default && fresh.status == "Too new");
    let note = fresh.too_new_note().unwrap();
    assert_eq!(
        note,
        "Nothing can be cleaned now, 700 B is newer than 3 days"
    );

    let all = item(&items, "no-limit");
    assert_eq!((all.bytes, all.too_new_files), (6300, 0));
    assert_eq!(all.too_new_note(), None);
    let twice: u64 = counted_twice([mixed, fresh].into_iter())
        .iter()
        .map(|t| t.1)
        .sum();
    assert_eq!(twice, 0);

    let json = serde_json::to_value(mixed).unwrap();
    assert_eq!(
        (&json["bytes"], &json["too_new_bytes"]),
        (&1000.into(), &5300.into())
    );
    // A saved scan of an older version has no such fields.
    let mut old = json.clone();
    old.as_object_mut().unwrap().remove("too_new_bytes");
    old.as_object_mut().unwrap().remove("too_new_files");
    let old: ScanItem = serde_json::from_value(old).unwrap();
    assert_eq!((old.bytes, old.too_new_note()), (1000, None));

    let report = clean_selected(
        &ctx,
        &items,
        &HashSet::from(["mixed".to_string(), "fresh".to_string()]),
        false,
        false,
        &Win32ServiceController,
        None,
        |_, _, _| {},
    );
    assert_eq!(report.total_bytes_freed, 1000);
    assert!(cache.join(r"sub\new.bin").exists() && !cache.join("old.bin").exists());
}

const TEMP_AND_AGENTS: &str = r"
[[rules]]
id = 'temp'
name = 'Temporary Files'
tier = 1
targets = ['%TEMP%', '%LOCALAPPDATA%\Temp']
min_age_hours = 24
[[rules]]
id = 'one'
name = 'Agent one'
tier = 1
targets = ['%TEMP%\one']
min_age_hours = 24
[[rules]]
id = 'two'
name = 'Agent two'
enabled = false
targets = ['%TEMP%\two-*', '%TEMP%\Deep\two']
";

fn clean(ctx: &UserContext, items: &[ScanItem], ids: &[&str]) -> u64 {
    let ids = ids.iter().map(|id| id.to_string()).collect();
    let services = Win32ServiceController;
    clean_selected(
        ctx,
        items,
        &ids,
        false,
        false,
        &services,
        None,
        |_, _, _| {},
    )
    .total_bytes_freed
}

#[test]
fn a_surrounding_rule_leaves_the_files_of_a_more_exact_rule_alone() {
    let folder = Folder::new("agents");
    let ctx = folder.ctx();
    let temp = ctx.lookup_env("TEMP").unwrap();
    for (path, size) in [
        ("other.tmp", 100),
        ("one-more.tmp", 20),
        (r"one\session\a.txt", 3000),
        ("two-shell.log", 40_000),
        (r"Deep\two\b.txt", 500_000),
        (r"Deep\c.txt", 7),
    ] {
        file(&temp.join(path), size, 48);
    }
    let rules = rules(TEMP_AND_AGENTS);
    let items = scan(&ctx, &rules);
    let (all, one) = (item(&items, "temp"), item(&items, "one"));
    assert_eq!((all.bytes, all.files), (127, 3));
    assert_eq!((one.bytes, one.files), (3000, 1));
    assert!(items.iter().all(|i| i.rule_id != "two"));
    // Nothing is in two rows, so no total needs a correction.
    let twice: u64 = counted_twice(items.iter()).iter().map(|t| t.1).sum();
    assert_eq!(twice, 0);

    // The user cleared the row of agent one. Agent two is off, and it wrote a file after the scan.
    file(&temp.join("two-late.log"), 9, 48);
    assert_eq!(clean(&ctx, &items, &["temp"]), 127);
    let stays = |path: &str| temp.join(path).exists();
    assert!(!stays("other.tmp") && !stays("one-more.tmp") && !stays(r"Deep\c.txt"));
    assert!(stays(r"one\session\a.txt") && stays(r"Deep\two\b.txt"));
    assert!(stays("two-shell.log") && stays("two-late.log"));

    assert_eq!(clean(&ctx, &items, &["one"]), 3000);
    assert!(!stays(r"one\session\a.txt"));

    let (none, go) = (HashSet::new(), AtomicBool::new(false));
    let tested = test_rule(&ctx, &rules[0], &rules, &none, &go).unwrap();
    assert_eq!(tested[0].bytes, 0);
}

#[test]
fn wildcards_in_excludes_cover_only_complete_names() {
    let covers = |norm: &str| exclude_covers(r"c:\temp\pi-*\logs", norm);
    assert!(covers(r"c:\temp\pi-1\logs") && covers(r"c:\temp\pi-1\logs\a\b.txt"));
    assert!(!covers(r"c:\temp\pi-1") && !covers(r"c:\temp\pi-1\logs2"));
    assert!(!covers(r"c:\temp\pi-1\x\logs") && !covers(r"c:\temp"));
    assert!(
        exclude_covers(r"c:\temp\a", r"c:\temp\a\b")
            && !exclude_covers(r"c:\temp\a", r"c:\temp\ab")
    );
}

fn agent_rules() -> Vec<Rule> {
    let mut rules = rules(EMBEDDED_RULES_TOML);
    rules.retain(|r| r.category == "AI agents" || r.id == "windows-user-temp");
    rules
}

#[test]
fn agent_rules_clean_temporary_files_and_never_the_work_of_the_user() {
    let folder = Folder::new("homes");
    let ctx = folder.ctx();
    let temp = ctx.lookup_env("TEMP").unwrap();
    let (home, local) = (&ctx.user_profile, &ctx.local_app_data);
    let roaming = &ctx.app_data;
    let go = [
        temp.join(r"claude\project\session\scratchpad\a.txt"),
        home.join(r".claude\debug\1.txt"),
        local.join(r"claude-cli-nodejs\Cache\project\mcp-logs-x\1.txt"),
        home.join(r".codex\log\codex-tui.log"),
        home.join(r".codex\.sandbox\sandbox.2026-05-21.log"),
        temp.join(r"hook_outputs\thread\1.txt"),
        home.join(r".gemini\tmp\error-reports\gemini-client-error-api-1.json"),
        temp.join(r"gemini-shell-abc\out.txt"),
        home.join(r".qwen\debug\1.txt"),
        home.join(r".copilot\logs\process-1.log"),
        temp.join("pi-bash-0123.log"),
        home.join(r".cline\data\logs\cline.log"),
        roaming.join(r"Block\goose\data\logs\cli\2026-01-01\1.log"),
        local.join(r"Block\goose\cache\computer_controller\1.txt"),
        local.join(r"crush\cache\server-x\crush.log"),
        home.join(r".aider\caches\openrouter_models.txt"),
        home.join(r".cache\opencode\bin\rg.exe"),
        home.join(r".local\share\opencode\log\opencode.log"),
        temp.join(r"kiro-log\logs\kiro-chat.log"),
        local.join(r"hermes\cache\web\1.html"),
        roaming.join(r"Cursor\CachedData\1\a.code"),
        temp.join("other.tmp"),
    ];
    let stay = [
        home.join(r".claude\projects\p\1.jsonl"),
        home.join(r".claude\skills\s\SKILL.md"),
        home.join(r".codex\sessions\1.jsonl"),
        home.join(r".codex\auth.json"),
        home.join(r".gemini\tmp\project\chats\session-1.json"),
        home.join(r".cline\data\cache\user_input_history.jsonl"),
        home.join(r".copilot\session-state\1\events.jsonl"),
        home.join(r".local\share\opencode\opencode.db"),
        home.join(r".cache\opencode\browser-exports\1\page.pdf"),
        temp.join(r"opencode\images\s\image.png"),
        local.join(r"Kiro-Cli\data.sqlite3"),
        local.join(r"Kiro-Cli\run\chat-cli-1.exe"),
        local.join(r"hermes\cache\documents\contract.pdf"),
        roaming.join(r"Block\goose\data\sessions\sessions.db"),
        roaming.join(r"Cursor\User\globalStorage\state.vscdb"),
    ];
    for path in go.iter().chain(&stay) {
        file(path, 10, 48);
    }
    let new = temp.join(r"claude\project\now\a.txt");
    file(&new, 10, 1);

    let items = scan(&ctx, &agent_rules());
    // One row for each tool that is on this computer. The others have nothing to show.
    let found: Vec<&str> = items
        .iter()
        .filter(|i| !i.paths.is_empty())
        .map(|i| i.rule_id.as_str())
        .collect();
    assert_eq!(found.len(), 15, "{found:?}");
    assert!(!found.contains(&"t3code-caches") && !found.contains(&"antigravity-caches"));
    let claude = item(&items, "claude-code-temp");
    assert_eq!((claude.files, claude.too_new_files), (3, 1));
    assert_eq!(item(&items, "windows-user-temp").files, 1);

    clean(
        &ctx,
        &items,
        &items.iter().map(|i| i.rule_id.as_str()).collect::<Vec<_>>(),
    );
    for path in &go {
        assert!(!path.exists(), "still there: {}", path.display());
    }
    for path in stay.iter().chain([&new]) {
        assert!(path.exists(), "gone: {}", path.display());
    }
}

#[test]
fn the_work_of_the_user_in_an_agent_folder_is_blocked_for_every_rule() {
    let folder = Folder::new("blocked");
    let ctx = folder.ctx();
    let blocklist = HardBlocklist::from_context(&ctx);
    let home = &ctx.user_profile;
    for path in [
        ".claude.json",
        r".claude\settings.json",
        r".claude\.credentials.json",
        r".claude\history.jsonl",
        r".claude\plugins\x",
        r".claude\file-history\1",
        r".codex\config.toml",
        r".codex\archived_sessions",
        r".codex\memories\a.md",
        r".gemini\oauth_creds.json",
        r".gemini\antigravity\brain\1",
        r".gemini\antigravity\conversations\1.pb",
        r".gemini\tmp\p\chats",
        r".qwen\projects\p\chats\1.jsonl",
        r".copilot\session-store.db-wal",
        r".copilot\mcp-secrets",
        r".pi\agent\sessions",
        r".pi\agent\auth.json",
        r".cline\data\tasks\1",
        r".agents\skills\s",
        r".local\share\opencode\storage",
        r".local\share\opencode\auth.json",
        r".config\opencode\opencode-config.json",
        r"AppData\Local\Kiro-Cli\data.sqlite3",
        r"AppData\Local\crush\skills",
        r"AppData\Roaming\Block\goose\config\config.yaml",
        r".hermes\state.db",
        r".hermes\memories",
    ] {
        assert!(blocklist.is_blocked(&home.join(path)).is_some(), "{path}");
    }
    for path in [
        ".codex", ".gemini", ".qwen", ".copilot", ".pi", ".cline", ".hermes", ".cursor", ".agents",
    ] {
        let path = home.join(path);
        assert!(blocklist.is_blocked_for_recursive_delete(&path).is_some());
    }
    for path in [
        r".claude\debug\1.txt",
        r".claude\cache\changelog.md",
        r".codex\log\codex-tui.log",
        r".codex\releases\1\codex.exe",
        r".cache\opencode\npm\skills\a.js",
        r"dev\app\node_modules\.pi\sessions\a.js",
        r"dev\app\skills\a.md",
    ] {
        assert_eq!(blocklist.is_blocked(&home.join(path)), None, "{path}");
    }
}

#[test]
fn every_agent_target_passes_the_audit() {
    let folder = Folder::new("audit");
    let ctx = folder.ctx();
    let blocklist = HardBlocklist::from_context(&ctx);
    for rule in agent_rules() {
        for target in &rule.targets {
            let check = check_target(target, rule.resolver, &ctx, &blocklist);
            assert!(
                matches!(check, TargetCheck::Accepted(_)),
                "{}: {target}",
                rule.id
            );
        }
        let temp = rule.targets.iter().any(|t| t.starts_with("%TEMP%"));
        assert!(!temp || rule.min_age_hours == 24, "{}", rule.id);
    }
}
