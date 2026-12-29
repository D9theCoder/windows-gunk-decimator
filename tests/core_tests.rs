use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, SetFileAttributesW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

use windows_gunk_decimator::core::blocklist::{normalize_for_match, HardBlocklist};
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::diagnostics::{
    audit_rules_toml, compute_drive_deltas, find_locking_processes, generate_wsl_repack_guide,
    inspect_directory_tree, load_cleanup_history, query_fixed_drives,
};
use windows_gunk_decimator::core::engine::{
    clean_selected, plan_recycling, scan_all, CleanupReport, ScanItem,
};
use windows_gunk_decimator::core::fs_win32::{
    canonical_path, delete_path, delete_single_entry_win32, get_attributes, measure_path,
    read_dir_find_first, read_dir_nt, recycle_path_with, to_extended_wide, WalkLimits,
};
use windows_gunk_decimator::core::recycle::{Refusal, Trash};
use windows_gunk_decimator::core::resolvers::{
    aggregate_mft_entries, discover_signatures, resolve_keep_newest, resolve_keep_newest_entries,
    scan_large_folder_radar,
};
use windows_gunk_decimator::core::rules::{
    expand_env_and_globs, install_rule_pack, load_rules, load_rules_layered, parse_rules_toml,
    ResolverKind, Rule, EMBEDDED_RULES_TOML,
};
use windows_gunk_decimator::core::system::{
    is_allowed_service_hook, ServiceController, ServiceGuard, Win32ServiceController,
};
use windows_gunk_decimator::core::wsl::{
    build_wsl_commands, execute_wsl_cleanup, WslCleanupOptions, WslExecutor, WslStep,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFixture {
    root: PathBuf,
}

impl TempFixture {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "wgd-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create isolated temp fixture dir");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn write_bytes(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        // Not `delete_path`: the Hard Blocklist refuses synthetic profiles and names like `Cookies`,
        // which would leave the fixture behind. `remove_dir_all` does not follow junctions.
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn create_junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &link.to_string_lossy(),
            &target.to_string_lossy(),
        ])
        .output()
        .expect("run mklink /J");
    assert!(
        status.status.success(),
        "mklink /J failed: stdout={} stderr={}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
}

#[test]
fn test_01_delete_reserved_filename_nul_via_extended_path() {
    let fx = TempFixture::new("nul");
    let nul_path = fx.path().join("NUL");
    let wide = to_extended_wide(&nul_path);

    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        handle, INVALID_HANDLE_VALUE,
        "failed to create \\\\?\\...\\NUL"
    );
    unsafe { CloseHandle(handle) };

    assert!(get_attributes(&nul_path).is_some(), "NUL file should exist");

    delete_single_entry_win32(&nul_path, false).expect("delete NUL via FileDispositionInfoEx");
    assert!(
        get_attributes(&nul_path).is_none(),
        "NUL file should be deleted"
    );
}

#[test]
fn test_02_reparse_point_junction_never_traversed() {
    let fx_scan = TempFixture::new("junction-src");
    let fx_outside = TempFixture::new("junction-outside");

    let target_file = fx_outside.write_bytes("precious.bin", &vec![42u8; 4096]);
    let inside_file = fx_scan.write_bytes("local.bin", &[1u8; 100]);
    let junction = fx_scan.path().join("link_out");
    create_junction(&junction, fx_outside.path());

    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    // Sizing must NOT include the 4096 bytes behind the junction.
    let stats = measure_path(fx_scan.path(), &[], &bl, None);
    assert_eq!(stats.bytes, 100, "scanner must not recurse into junction");
    assert_eq!(stats.files, 1);

    // Deleting must unlink the junction and delete local.bin, leaving outside target intact.
    let del = delete_path(fx_scan.path(), false, &[], &bl, false);
    assert_eq!(del.bytes_freed, 100);
    assert!(!inside_file.exists(), "local file should be deleted");
    assert!(
        get_attributes(&junction).is_none(),
        "junction link itself should be unlinked"
    );
    assert!(
        target_file.exists(),
        "file behind junction MUST stay untouched"
    );
    assert_eq!(std::fs::metadata(&target_file).unwrap().len(), 4096);
}

#[test]
fn test_03_hard_blocklist_comprehensive() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    let blocked_paths = [
        r"C:\",
        r"D:\",
        r"C:\pagefile.sys",
        r"C:\hiberfil.sys",
        r"C:\swapfile.sys",
        r"C:\Users\alice\AppData\Local\Packages\Ubuntu\LocalState\ext4.vhdx",
        r"C:\Users\alice\AppData\Local\Docker\wsl\disk\docker_data.vhdx",
        r"C:\Windows\Installer",
        r"C:\Windows\Installer\1234.msi",
        r"C:\ProgramData\Package Cache",
        r"C:\ProgramData\Package Cache\pkg\setup.exe",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cookies",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Login Data",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\IndexedDB",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Local Storage",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Service Worker\Database",
        r"C:\Users\alice\AppData\Local\Packages\WhatsAppDesktop\LocalCache",
        r"C:\Users\alice\AppData\Local\Packages\WhatsAppDesktop\LocalCache\Roaming\data.bin",
        r"C:\Users\alice\AppData\Local\Packages\OpenAI.Codex_12345\LocalCache",
        r"C:\Users\alice\AppData\Local\Microsoft\OneDrive\ListSync",
        r"C:\Users\alice\AppData\Local\Microsoft\OneDrive\ListSync\settings.db",
        r"C:\Users\alice\.claude\projects",
        r"C:\Users\alice\.claude\projects\proj\session.jsonl",
        r"C:\Users\alice\.codex\sessions",
        r"C:\Users\alice\.t3\userdata\state.db",
        r"C:\Users\alice\.t3\userdata\statev2.sqlite",
        r"C:\Users\alice\.t3\userdata\providers\antigravity",
        r"C:\Users\alice\.t3\userdata\providers\antigravity\auth.json",
        r"C:\Users\alice\.cargo\bin",
        r"C:\Users\alice\.cargo\bin\cargo.exe",
        r"C:\SyntheticRoot\profile\node_modules",
        r"C:\SyntheticRoot\profile\node_modules\@openai\codex",
        r"C:\Users\alice\.gather\app.db",
        r"C:\Users\alice\.gather\config.json",
        r"C:\Users\alice\.gather",
        r"C:\Users\alice\AppData\Roaming\gather\offline.json",
        r"C:\Users\alice\AppData\Local\hermes\config.yaml",
        r"C:\Users\alice\AppData\Local\hermes\SOUL.md",
        r"D:\backupsql",
        r"D:\Photos\p\scrapper\.gather",
        r"D:\coding\tesis\results",
    ];

    for p in blocked_paths {
        assert!(
            bl.is_blocked_for_recursive_delete(Path::new(p)).is_some(),
            "Expected BLOCKED: {p}"
        );
    }

    // Ancestor checks for recursive deletion.
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(r"C:\SyntheticRoot\profile"))
        .is_some());
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(r"C:\Users\alice\.cargo"))
        .is_some());
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(r"C:\Users\alice\.t3\userdata"))
        .is_some());
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(
            r"C:\Users\alice\AppData\Local\Microsoft\OneDrive"
        ))
        .is_some());

    // Positive checks: safe cache paths must be ALLOWED.
    let allowed_paths = [
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cache",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Code Cache",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Service Worker\CacheStorage",
        r"C:\Users\alice\AppData\Local\Microsoft\OneDrive\logs",
        r"C:\Users\alice\.cargo\registry\cache",
        r"C:\Users\alice\.nuget\packages",
        r"C:\Users\alice\.nuget\packages\serde\1.0.0",
        r"C:\Users\alice\AppData\Local\AnthropicClaude\packages",
        r"C:\Users\alice\.gather\thumbs",
        r"C:\Users\alice\.gather\smooth-cache",
        r"C:\Users\alice\.gather\electron\Cache",
        r"C:\Users\alice\AppData\Roaming\gather\thumbs",
        r"C:\Users\alice\AppData\Roaming\gather\smooth-cache",
        r"C:\Users\alice\.t3\userdata\logs",
        r"C:\Users\alice\AppData\Local\Packages\MSTeams_8wekyb3d8bbwe\LocalCache",
        r"C:\Users\alice\AppData\Local\Temp\random_cache",
        r"C:\Users\alice\Downloads\installer.zip",
    ];

    for p in allowed_paths {
        assert!(
            bl.is_blocked_for_recursive_delete(Path::new(p)).is_none(),
            "Expected ALLOWED: {p} (got {:?})",
            bl.is_blocked_for_recursive_delete(Path::new(p))
        );
    }
}

#[test]
fn test_04_keep_newest_semver_and_active_symlink_protection() {
    let fx = TempFixture::new("keep-newest");
    let v120 = fx.path().join("1.2.0");
    let v110 = fx.path().join("1.10.0");
    let v200 = fx.path().join("2.0.0");
    std::fs::create_dir_all(&v120).unwrap();
    std::fs::create_dir_all(&v110).unwrap();
    std::fs::create_dir_all(&v200).unwrap();
    fx.write_bytes("1.2.0/bin.exe", b"120");
    fx.write_bytes("1.10.0/bin.exe", b"110");
    fx.write_bytes("2.0.0/bin.exe", b"200");

    // Active junction `current` points to 1.2.0 -> both 1.2.0 and 2.0.0 must be protected!
    let current = fx.path().join("current");
    create_junction(&current, &v120);

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let removable = resolve_keep_newest(fx.path(), &bl);
    let norms: HashSet<String> = removable.iter().map(|p| normalize_for_match(p)).collect();

    assert_eq!(
        removable.len(),
        1,
        "only 1.10.0 should be removable: {removable:?}"
    );
    assert!(norms.contains(&normalize_for_match(&v110)));
    assert!(!norms.contains(&normalize_for_match(&v120)));
    assert!(!norms.contains(&normalize_for_match(&v200)));
    assert!(!norms.contains(&normalize_for_match(&current)));
}

#[test]
fn test_05_signature_discovery_finds_safe_caches_and_skips_auth() {
    let fx = TempFixture::new("discovery");
    let local = fx.path().join("Local");

    let updater = fx
        .write_bytes("Local/foo-updater/pending.exe", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let ebwebview = fx
        .write_bytes("Local/MyApp/EBWebView/Default/Cache/data.bin", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let crashpad = fx
        .write_bytes("Local/OtherApp/Crashpad/dump.dmp", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let cache = fx
        .write_bytes("Local/Browser/Default/Cache/f_0001", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let cookies = fx
        .write_bytes("Local/Browser/Default/Cookies/sqlite", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let local_storage = fx
        .write_bytes("Local/Browser/Default/Local Storage/leveldb", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let indexed_db = fx
        .write_bytes("Local/Browser/Default/IndexedDB/db", b"1")
        .parent()
        .unwrap()
        .to_path_buf();

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let found = discover_signatures(&[local], &HashSet::new(), &bl);
    let found_norms: HashSet<String> = found.iter().map(|p| normalize_for_match(p)).collect();

    assert!(found_norms.contains(&normalize_for_match(&updater)));
    assert!(found_norms.contains(&normalize_for_match(&ebwebview)));
    assert!(found_norms.contains(&normalize_for_match(&crashpad)));
    assert!(found_norms.contains(&normalize_for_match(&cache)));
    let profile_root = fx.path().join("Local/MyApp/EBWebView");
    assert!(!found_norms.contains(&normalize_for_match(&profile_root)));

    assert!(!found_norms.contains(&normalize_for_match(&cookies)));
    assert!(!found_norms.contains(&normalize_for_match(&local_storage)));
    assert!(!found_norms.contains(&normalize_for_match(&indexed_db)));
}

#[test]
fn test_06_readonly_file_deletion_via_file_disposition_info_ex() {
    let fx = TempFixture::new("readonly");
    let ro_file = fx.write_bytes("readonly.dat", &vec![7u8; 512]);
    let wide = to_extended_wide(&ro_file);

    unsafe {
        let attrs = GetFileAttributesW(wide.as_ptr());
        assert_ne!(attrs, u32::MAX);
        let ok = SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_READONLY);
        assert_ne!(ok, 0);
    }

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let stats = delete_path(&ro_file, false, &[], &bl, false);

    assert_eq!(stats.files_deleted, 1);
    assert_eq!(stats.bytes_freed, 512);
    assert!(
        get_attributes(&ro_file).is_none(),
        "read-only file should be deleted"
    );
}

#[test]
fn test_07_locked_file_skip_and_continue() {
    let fx = TempFixture::new("locked");
    let locked = fx.write_bytes("locked.bin", &vec![1u8; 256]);
    let sibling = fx.write_bytes("sibling.bin", &vec![2u8; 512]);
    let wide_locked = to_extended_wide(&locked);

    // Hold open handle WITHOUT FILE_SHARE_DELETE so Windows refuses deletion.
    let handle = unsafe {
        CreateFileW(
            wide_locked.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(handle, INVALID_HANDLE_VALUE, "failed to open lock handle");

    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);
    let stats = delete_path(fx.path(), false, &[], &bl, false);

    unsafe { CloseHandle(handle) };

    assert!(
        stats.skipped_locked >= 1,
        "expected skipped_locked >= 1, got {stats:?}"
    );
    assert_eq!(
        stats.files_deleted, 1,
        "sibling file should still be deleted"
    );
    assert_eq!(stats.bytes_freed, 512);
    assert!(!sibling.exists(), "sibling should be deleted");
    assert!(locked.exists(), "locked file should remain");
}

#[derive(Default)]
struct MockServiceController {
    states: RefCell<HashMap<String, bool>>,
    events: RefCell<Vec<String>>,
}

impl MockServiceController {
    fn with_states(pairs: &[(&str, bool)]) -> Self {
        let mut map = HashMap::new();
        for &(k, v) in pairs {
            map.insert(k.to_string(), v);
        }
        Self {
            states: RefCell::new(map),
            events: RefCell::new(Vec::new()),
        }
    }

    fn is_up(&self, name: &str) -> bool {
        *self.states.borrow().get(name).unwrap_or(&false)
    }

    fn events(&self) -> Vec<String> {
        self.events.borrow().clone()
    }
}

impl ServiceController for MockServiceController {
    fn is_running(&self, name: &str) -> Result<bool, String> {
        Ok(self.is_up(name))
    }

    fn stop_service(&self, name: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("stop:{name}"));
        self.states.borrow_mut().insert(name.to_string(), false);
        Ok(())
    }

    fn start_service(&self, name: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("start:{name}"));
        self.states.borrow_mut().insert(name.to_string(), true);
        Ok(())
    }
}

#[test]
fn test_08_mock_service_guard_stops_running_only_and_restores_on_ok_and_err() {
    let hooks = vec!["wuauserv".to_string(), "bits".to_string()];

    // Case A: Ok path with explicit restore()
    let mock_ok = MockServiceController::with_states(&[("wuauserv", true), ("bits", false)]);
    {
        let mut guard = ServiceGuard::acquire(&mock_ok, &hooks);
        assert_eq!(guard.stopped_services(), &["wuauserv"]);
        assert!(!mock_ok.is_up("wuauserv"));
        assert!(!mock_ok.is_up("bits"));
        let errs = guard.restore();
        assert!(errs.is_empty());
    }
    assert!(mock_ok.is_up("wuauserv"));
    assert!(!mock_ok.is_up("bits"));
    assert_eq!(mock_ok.events(), vec!["stop:wuauserv", "start:wuauserv"]);

    // Case B: Err / early-return path relying on Drop
    let mock_err = MockServiceController::with_states(&[("wuauserv", true), ("bits", true)]);
    let res: Result<(), &str> = {
        let _guard = ServiceGuard::acquire(&mock_err, &hooks);
        assert!(!mock_err.is_up("wuauserv"));
        assert!(!mock_err.is_up("bits"));
        Err("simulated failure")
    };
    assert!(res.is_err());
    assert!(mock_err.is_up("wuauserv"));
    assert!(mock_err.is_up("bits"));
    assert_eq!(
        mock_err.events(),
        vec!["stop:wuauserv", "stop:bits", "start:bits", "start:wuauserv"]
    );
}

#[test]
fn test_09_dry_run_clean_deletes_zero_files_and_reports_expected_counts() {
    let fx = TempFixture::new("dry-run");
    let f1 = fx.write_bytes("cache/a.bin", &vec![1u8; 300]);
    let f2 = fx.write_bytes("cache/sub/b.bin", &vec![2u8; 700]);
    let cache_dir = fx.path().join("cache");

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let item = ScanItem {
        rule_id: "test-cache".to_string(),
        name: "Test Cache".to_string(),
        tier: 1,
        category: "Test".to_string(),
        resolver: ResolverKind::GlobPath,
        paths: vec![cache_dir],
        excludes: Vec::new(),
        bytes: 1000,
        files: 2,
        dirs: 2,
        requires_admin: false,
        process_check: Vec::new(),
        service_hook: Vec::new(),
        running_processes: Vec::new(),
        read_only: false,
        checked_default: true,
        status: "Ready".to_string(),
        notes: String::new(),
        summary: String::new(),
        recycle: false,
        skipped_blocked: 0,
        delete_root_dirs: false,
        path_bytes: Vec::new(),
        linked_bytes: 0,
        shared_bytes: 0,
        min_age_hours: 0,
        too_new_bytes: 0,
        too_new_files: 0,
        opt_in: None,
        opt_in_labels: Vec::new(),
        whole: None,
    };

    let mut selected = HashSet::new();
    selected.insert("test-cache".to_string());
    let mock = MockServiceController::default();

    let report = clean_selected(
        &ctx,
        &[item],
        &selected,
        true,
        false,
        &mock,
        None,
        |_, _, _| {},
    );
    assert!(report.dry_run);
    assert_eq!(report.total_files_deleted, 2);
    assert_eq!(report.total_bytes_freed, 1000);
    assert!(f1.exists(), "dry run MUST NOT delete a.bin");
    assert!(f2.exists(), "dry run MUST NOT delete b.bin");
}

#[test]
fn test_10_large_folder_radar_threshold_exclusion_and_readonly() {
    let fx = TempFixture::new("radar");
    fx.write_bytes("unknown_big/data.bin", &vec![9u8; 4096]);
    fx.write_bytes("unknown_small/data.bin", &[9u8; 128]);
    let covered_dir = fx
        .write_bytes("covered_big/data.bin", &vec![9u8; 8192])
        .parent()
        .unwrap()
        .to_path_buf();

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let mut covered = HashSet::new();
    covered.insert(normalize_for_match(&covered_dir));

    let radar = scan_large_folder_radar(
        &[fx.path().to_path_buf()],
        1024,
        Duration::from_secs(5),
        &covered,
        &bl,
    );

    assert!(!radar.timed_out);
    assert_eq!(
        radar.entries.len(),
        1,
        "expected only unknown_big: {radar:?}"
    );
    let entry = &radar.entries[0];
    assert_eq!(entry.path, fx.path().join("unknown_big"));
    assert_eq!(entry.bytes, 4096);
    assert_eq!(entry.files, 1);
    assert!(entry.read_only, "radar entries must always be read-only");
}

#[test]
fn test_embedded_rules_parse_and_scan_synthetic_profile() {
    let mut rules = load_rules(None).expect("embedded default_rules.toml must parse cleanly");
    assert!(
        rules.len() >= 25,
        "expected comprehensive rule bank, got {}",
        rules.len()
    );

    // The new test file would be younger than the minimum age.
    rules.iter_mut().for_each(|r| r.min_age_hours = 0);

    let fx = TempFixture::new("synthetic-profile");
    let ctx = UserContext::synthetic_for_test(fx.path());
    let temp_file = ctx.temp.join("junk.tmp");
    std::fs::create_dir_all(&ctx.temp).unwrap();
    std::fs::write(&temp_file, vec![0u8; 2048]).unwrap();

    let report = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {});
    let temp_item = report
        .items
        .iter()
        .find(|i| i.rule_id == "windows-user-temp")
        .expect("windows-user-temp rule must exist");
    assert_eq!(temp_item.bytes, 2048);
    assert_eq!(temp_item.files, 1);
}

#[test]
fn test_12_wsl_utf16le_decoder() {
    use windows_gunk_decimator::core::system::decode_wsl_output;
    let text = "Ubuntu-24.04 Running 2";
    let mut utf16le_bom = vec![0xFFu8, 0xFEu8];
    for cu in text.encode_utf16() {
        utf16le_bom.extend_from_slice(&cu.to_le_bytes());
    }
    assert_eq!(decode_wsl_output(&utf16le_bom), text);

    let mut utf16le_nobom = Vec::new();
    for cu in text.encode_utf16() {
        utf16le_nobom.extend_from_slice(&cu.to_le_bytes());
    }
    assert_eq!(decode_wsl_output(&utf16le_nobom), text);
    assert_eq!(decode_wsl_output(text.as_bytes()), text);
}

#[test]
fn test_13_nt_query_directory_parity_and_benchmark() {
    let fx = TempFixture::new("nt-parity");
    let fx_target = TempFixture::new("nt-junction-target");
    fx_target.write_bytes("outside.bin", b"outside");

    // 3,000 synthetic files with varied sizes
    for i in 0..3000usize {
        let len = (i % 17) + 1;
        let path = fx.path().join(format!("file_{i:04}.dat"));
        std::fs::write(&path, vec![b'x'; len]).unwrap();
    }
    // 2 subdirectories
    std::fs::create_dir_all(fx.path().join("subdir_alpha")).unwrap();
    std::fs::create_dir_all(fx.path().join("subdir_beta")).unwrap();
    // 1 junction
    create_junction(&fx.path().join("junction_link"), fx_target.path());

    let t_nt = Instant::now();
    let mut nt_entries = read_dir_nt(fx.path()).expect("read_dir_nt failed");
    let nt_elapsed = t_nt.elapsed();

    let t_ff = Instant::now();
    let mut ff_entries = read_dir_find_first(fx.path()).expect("read_dir_find_first failed");
    let ff_elapsed = t_ff.elapsed();

    println!(
        "[bench] 3003 entries: NtQueryDirectoryFileEx = {:.3} ms | FindFirstFileExW = {:.3} ms",
        nt_elapsed.as_secs_f64() * 1000.0,
        ff_elapsed.as_secs_f64() * 1000.0
    );

    assert_eq!(
        nt_entries.len(),
        3003,
        "expected 3000 files + 2 subdirs + 1 junction"
    );
    assert_eq!(nt_entries.len(), ff_entries.len());

    nt_entries.sort_by(|a, b| a.name.cmp(&b.name));
    ff_entries.sort_by(|a, b| a.name.cmp(&b.name));

    for (nt, ff) in nt_entries.iter().zip(ff_entries.iter()) {
        assert_eq!(nt.name, ff.name);
        assert_eq!(nt.size, ff.size, "size mismatch for {}", nt.name);
        assert_eq!(nt.is_dir, ff.is_dir, "is_dir mismatch for {}", nt.name);
        assert_eq!(
            nt.is_reparse, ff.is_reparse,
            "is_reparse mismatch for {}",
            nt.name
        );
    }

    let j = nt_entries
        .iter()
        .find(|e| e.name == "junction_link")
        .expect("junction_link missing");
    assert!(j.is_dir);
    assert!(j.is_reparse);
}

#[test]
fn test_14_mft_radar_aggregation_and_exclusions() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticMft"));
    let bl = HardBlocklist::from_context(&ctx);
    let root = Path::new(r"C:\Users\alice");

    let mut covered = HashSet::new();
    covered.insert(normalize_for_match(Path::new(r"C:\Users\alice\CoveredApp")));

    let sample: Vec<(PathBuf, u64, bool, bool)> = vec![
        // Unknown big folder across multiple nested files (bucket into BigApp = 1,500)
        (
            PathBuf::from(r"\\.\C:\Users\alice\BigApp\a.bin"),
            900,
            false,
            false,
        ),
        (
            PathBuf::from(r"\\.\C:\Users\alice\BigApp\sub\b.bin"),
            600,
            false,
            false,
        ),
        // Directory record itself must be ignored
        (
            PathBuf::from(r"\\.\C:\Users\alice\BigApp\sub"),
            0,
            true,
            false,
        ),
        // Reparse point must be skipped even if large
        (
            PathBuf::from(r"\\.\C:\Users\alice\BigApp\link.bin"),
            5000,
            false,
            true,
        ),
        // Loose file directly under root must be ignored (no child dir bucket)
        (
            PathBuf::from(r"\\.\C:\Users\alice\loose.bin"),
            9999,
            false,
            false,
        ),
        // Below threshold (500 < 1000)
        (
            PathBuf::from(r"\\.\C:\Users\alice\SmallApp\x.bin"),
            500,
            false,
            false,
        ),
        // Second valid bucket (sorted descending: BigApp2 = 2,000 first)
        (
            PathBuf::from(r"\\.\C:\Users\alice\BigApp2\data.pak"),
            2000,
            false,
            false,
        ),
        // Covered path excluded
        (
            PathBuf::from(r"\\.\C:\Users\alice\CoveredApp\cache\c.bin"),
            8000,
            false,
            false,
        ),
        // Hard Blocklist exclusions
        (
            PathBuf::from(r"\\.\C:\Users\alice\.claude\projects\p\session.jsonl"),
            9000,
            false,
            false,
        ),
        (
            PathBuf::from(r"\\.\C:\Users\alice\Cookies\cookies.sqlite"),
            7000,
            false,
            false,
        ),
        // Sibling prefix trick (must NOT match alice)
        (
            PathBuf::from(r"\\.\C:\Users\alice2\Other\huge.bin"),
            10000,
            false,
            false,
        ),
    ];

    let entries = aggregate_mft_entries(
        root,
        sample
            .iter()
            .map(|(p, sz, d, r)| (p.as_path(), *sz, *d, *r)),
        1000,
        &covered,
        &bl,
    );

    let (protected, entries): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.protected);
    assert_eq!(protected.len(), 2, "shown and marked: {protected:?}");
    assert_eq!(
        entries.len(),
        2,
        "expected BigApp2 and BigApp only: {entries:?}"
    );

    assert_eq!(entries[0].path, PathBuf::from(r"C:\Users\alice\BigApp2"));
    assert_eq!(entries[0].bytes, 2000);
    assert_eq!(entries[0].files, 1);
    assert!(entries[0].read_only);

    assert_eq!(entries[1].path, PathBuf::from(r"C:\Users\alice\BigApp"));
    assert_eq!(entries[1].bytes, 1500);
    assert_eq!(entries[1].files, 2);
    assert!(entries[1].read_only);
}

#[derive(Default)]
struct MockWslExecutor {
    calls: RefCell<Vec<(Option<String>, WslStep)>>,
}

impl WslExecutor for MockWslExecutor {
    fn run_step(
        &self,
        distro: Option<&str>,
        step: &WslStep,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<i32, String> {
        self.calls
            .borrow_mut()
            .push((distro.map(str::to_string), step.clone()));
        on_line(&format!("start: {}", step.label));
        on_line(&format!("done: {}", step.label));
        Ok(0)
    }

    fn shutdown(&self) -> Result<(), String> {
        Err("not expected".to_string())
    }
}

#[test]
fn test_15_wsl_opt_in_executor_streaming_and_allowlist() {
    let opts = WslCleanupOptions {
        distro: Some("Ubuntu-24.04".to_string()),
        clean_user_caches: true,
        clean_root_maintenance: true,
    };

    let cmds = build_wsl_commands(&opts);
    assert_eq!(cmds.len(), 2);
    assert!(!cmds[0].as_root, "user cache step must NOT run as root");
    assert!(cmds[1].as_root, "system maintenance step MUST run as root");

    let forbidden = [
        ".vhdx",
        "diskpart",
        "--unregister",
        ".claude/projects",
        ".codex/sessions",
        "tesis",
    ];
    for step in &cmds {
        let lower = step.command.to_ascii_lowercase();
        for pat in forbidden {
            assert!(
                !lower.contains(pat),
                "WSL command unexpectedly contains forbidden pattern '{pat}': {}",
                step.command
            );
        }
    }

    let mock = MockWslExecutor::default();
    let mut streamed = Vec::new();
    let summary = execute_wsl_cleanup(&mock, &opts, |line| {
        streamed.push(line.to_string());
    });

    assert_eq!(summary.succeeded, 2);
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.steps.len(), 2);
    assert_eq!(
        streamed,
        vec![
            "start: WSL user caches",
            "done: WSL user caches",
            "start: WSL system logs and apt cache",
            "done: WSL system logs and apt cache",
        ]
    );

    let recorded = mock.calls.borrow();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].0.as_deref(), Some("Ubuntu-24.04"));
    assert!(!recorded[0].1.as_root);
    assert_eq!(recorded[1].0.as_deref(), Some("Ubuntu-24.04"));
    assert!(recorded[1].1.as_root);

    // Opt-in disabled -> zero commands executed.
    let none_opts = WslCleanupOptions {
        distro: None,
        clean_user_caches: false,
        clean_root_maintenance: false,
    };
    assert!(build_wsl_commands(&none_opts).is_empty());
}

#[test]
fn test_16_inspect_directory_tree_depth_and_reparse_safety() {
    let fx = TempFixture::new("tree");
    let fx_outside = TempFixture::new("tree-outside");
    fx_outside.write_bytes("outside.bin", &vec![1u8; 50_000]);

    fx.write_bytes("big/deep/nested.bin", &vec![1u8; 3000]);
    fx.write_bytes("big/top.bin", &vec![1u8; 1000]);
    fx.write_bytes("medium/m.bin", &vec![1u8; 2000]);
    fx.write_bytes("small.bin", &[1u8; 100]);
    fx.write_bytes("Cookies/session.sqlite", &vec![1u8; 9000]);
    create_junction(&fx.path().join("link_out"), fx_outside.path());

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);

    let tree = inspect_directory_tree(fx.path(), 2, 10, &bl, None).expect("tree root");
    assert!(tree.is_dir);
    assert_eq!(
        tree.bytes, 6100,
        "blocked and junction content must not be counted"
    );
    assert_eq!(tree.files, 4);
    assert_eq!(tree.truncated_children, 0);
    let names: Vec<&str> = tree.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["big", "medium", "small.bin", "Cookies", "link_out"]);
    assert!(tree.children.windows(2).all(|w| w[0].bytes >= w[1].bytes));

    let deep = &tree.children[0].children[0];
    assert_eq!(
        (deep.name.as_str(), deep.bytes, deep.files),
        ("deep", 3000, 1)
    );
    assert!(deep.children.is_empty(), "max_depth must stop expansion");

    let cookies = &tree.children[3];
    assert!(cookies
        .blocked_reason
        .as_deref()
        .unwrap()
        .contains("Cookies"));
    assert_eq!(cookies.bytes, 0);
    assert!(cookies.children.is_empty());

    let link = &tree.children[4];
    assert_eq!((link.bytes, link.files), (0, 0));
    assert!(link.children.is_empty(), "junction must never be traversed");

    let truncated = inspect_directory_tree(fx.path(), 1, 2, &bl, None).unwrap();
    assert_eq!(truncated.children.len(), 2);
    assert_eq!(truncated.truncated_children, 3);
    assert_eq!(
        truncated.bytes, 6100,
        "totals must include truncated children"
    );

    let expired = inspect_directory_tree(fx.path(), 2, 10, &bl, Some(Instant::now())).unwrap();
    assert!(
        expired.children.is_empty(),
        "expired deadline must stop enumeration"
    );
    assert!(inspect_directory_tree(&fx.path().join("missing"), 1, 1, &bl, None).is_none());
}

#[test]
fn test_17_restart_manager_detects_current_process_lock() {
    let fx = TempFixture::new("rm-lock");
    let locked: Vec<PathBuf> = (0..12)
        .map(|i| fx.write_bytes(&format!("dir/locked_{i}.bin"), &[1u8; 64]))
        .collect();
    let handles: Vec<_> = locked
        .iter()
        .map(|p| {
            let handle = unsafe {
                CreateFileW(
                    to_extended_wide(p).as_ptr(),
                    GENERIC_READ,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(
                handle, INVALID_HANDLE_VALUE,
                "failed to open exclusive handle"
            );
            handle
        })
        .collect();

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let owners = find_locking_processes(&locked[0]);
    let single = delete_path(&locked[0], false, &[], &bl, false);
    let folder = delete_path(&fx.path().join("dir"), false, &[], &bl, false);

    for handle in handles {
        unsafe { CloseHandle(handle) };
    }

    let pid_label = format!("(PID {})", std::process::id());
    assert!(
        owners
            .iter()
            .any(|o| o.contains(&pid_label) && o.contains(".exe")),
        "expected current process in {owners:?}"
    );
    assert_eq!(single.skipped_locked, 1);
    assert!(
        single.errors[0].contains("locked by: ") && single.errors[0].contains(&pid_label),
        "{:?}",
        single.errors
    );
    assert_eq!(folder.skipped_locked, 12);
    let hinted = folder
        .errors
        .iter()
        .filter(|e| e.contains("locked by: "))
        .count();
    assert_eq!(
        hinted, 5,
        "owner lookups must be capped: {:?}",
        folder.errors
    );
    assert!(locked.iter().all(|p| p.exists()));
}

#[test]
fn test_18_drive_space_and_cleanup_history_loader() {
    let drives = query_fixed_drives();
    assert!(!drives.is_empty(), "expected at least one fixed drive");
    for d in &drives {
        assert!(d.total_bytes > 0, "{d:?}");
        assert!(d.root.ends_with(":\\"));
    }

    let mut after = drives.clone();
    assert!(compute_drive_deltas(&drives, &after).is_empty());
    after[0].free_bytes += 4096;
    let deltas = compute_drive_deltas(&drives, &after);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].delta_bytes, 4096);
    assert_eq!(compute_drive_deltas(&after, &drives)[0].delta_bytes, -4096);

    let fx = TempFixture::new("history");
    let report = |timestamp: &str, freed: u64| CleanupReport {
        timestamp: timestamp.to_string(),
        is_elevated: false,
        dry_run: false,
        total_bytes_freed: freed,
        total_files_deleted: 1,
        total_dirs_deleted: 0,
        total_skipped_locked: 2,
        total_skipped_blocked: 3,
        results: Vec::new(),
        log_json_path: None,
        log_txt_path: None,
        drive_deltas: deltas.clone(),
        canceled: false,
        total_bytes_recycled: 0,
        total_files_recycled: 0,
    };

    // Logs of older versions must still load.
    let mut old = serde_json::to_value(report("2026-01-01T10:00:00", 111)).unwrap();
    for new_field in [
        "drive_deltas",
        "total_bytes_recycled",
        "total_files_recycled",
    ] {
        old.as_object_mut().unwrap().remove(new_field);
    }
    fx.write_bytes("wgd-log-20260101-100000.json", old.to_string().as_bytes());
    let new = serde_json::to_string(&report("2026-02-01T10:00:00", 222)).unwrap();
    fx.write_bytes("wgd-log-20260201-100000.json", new.as_bytes());
    fx.write_bytes("wgd-log-20260301-100000.json", b"{ not json");
    fx.write_bytes("wgd-ignore.json", b"{}");

    let history = load_cleanup_history(fx.path());
    let freed: Vec<u64> = history.iter().map(|h| h.total_bytes_freed).collect();
    assert_eq!(freed, [222, 111], "newest first, malformed skipped");
    assert_eq!(history[0].timestamp, "2026-02-01T10:00:00");
    assert_eq!(history[0].total_skipped_locked, 2);
    assert_eq!(history[0].total_skipped_blocked, 3);
    assert_eq!(history[0].drive_deltas.len(), 1);
    assert!(history[1].drive_deltas.is_empty());
    assert!(load_cleanup_history(&fx.path().join("missing")).is_empty());
}

#[test]
fn test_19_rule_audit_validator_blocks_unsafe_pack_and_passes_default_rules() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));

    let default_report = audit_rules_toml(EMBEDDED_RULES_TOML, &ctx).unwrap();
    assert!(
        default_report.blocked_targets.is_empty(),
        "{:?}",
        default_report.blocked_targets
    );
    assert!(default_report.total_rules >= 25);
    assert!(default_report.accepted_targets > 0);
    assert!(
        default_report.read_only_targets > 0,
        "wsl_report counts as read-only"
    );

    let unsafe_toml = r#"
[[rules]]
id = "unsafe"
name = "Unsafe"
targets = [
    'C:\Windows\Installer',
    '%LOCALAPPDATA%\Google\Chrome\User Data\Default\Cookies',
    '%LOCALAPPDATA%\Packages\Ubuntu\LocalState\ext4.vhdx',
]

[[rules]]
id = "unsafe-wildcards"
name = "Unsafe wildcards"
targets = [
    '%LOCALAPPDATA%\Google\Chrome\User Data\*\Cookies',
    'C:\Windows\Installer\*.msi',
    '%USERPROFILE%\*',
    'D:\*',
]

[[rules]]
id = "unsafe-discovery"
name = "Unsafe discovery root"
resolver = "signature_discovery"
targets = ['%USERPROFILE%\.claude\projects']

[[rules]]
id = "unsafe-ancestor-and-traversal"
name = "Unsafe ancestor, traversal, relative, and service hook"
service_hook = ["WinDefend"]
targets = [
    '%USERPROFILE%\.claude',
    '%LOCALAPPDATA%\Temp\..\..\Windows\Installer',
    'relative\cache\dir',
]

[[rules]]
id = "safe"
name = "Safe"
targets = ['%LOCALAPPDATA%\foo-*', '%LOCALAPPDATA%\Foo\Cache', '%WGD_UNKNOWN_VAR%\x']
"#;
    let report = audit_rules_toml(unsafe_toml, &ctx).unwrap();
    let blocked = |id: &str| -> Vec<&str> {
        report
            .blocked_targets
            .iter()
            .filter(|f| f.rule_id == id)
            .map(|f| f.target.as_str())
            .collect()
    };
    let unsafe_hits = blocked("unsafe");
    assert_eq!(unsafe_hits.len(), 3, "{unsafe_hits:?}");
    assert!(unsafe_hits[0].ends_with("Installer"));
    assert!(unsafe_hits[1].ends_with("Cookies"));
    assert!(unsafe_hits[2].ends_with("ext4.vhdx"));
    assert_eq!(
        blocked("unsafe-wildcards").len(),
        4,
        "{:?}",
        report.blocked_targets
    );
    assert_eq!(blocked("unsafe-discovery").len(), 1);
    assert_eq!(
        blocked("unsafe-ancestor-and-traversal").len(),
        4,
        "expected WinDefend hook + .claude ancestor + .. traversal + relative path blocked: {:?}",
        report.blocked_targets
    );
    assert!(blocked("safe").is_empty(), "{:?}", report.blocked_targets);
    assert_eq!(report.accepted_targets, 2);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("unknown environment variable"));

    assert!(audit_rules_toml("not [ valid", &ctx).is_err());
}

#[test]
fn test_20_wsl_repack_guide_generator_readonly() {
    let ext4 = Path::new(r"C:\Users\alice\AppData\Local\wsl\{guid}\ext4.vhdx");
    let wsl = generate_wsl_repack_guide(ext4, 5 * 1024 * 1024 * 1024);
    assert!(!wsl.is_docker);
    assert_eq!(wsl.vhdx_path, ext4);
    assert!(wsl.instructions.contains("5.00 GB"));
    assert!(wsl.instructions.contains("WARNING"));
    assert!(wsl.instructions.contains("verified the .tar backup"));

    let position = |needle: &str| {
        wsl.commands
            .iter()
            .position(|c| c.contains(needle))
            .unwrap_or_else(|| panic!("missing '{needle}' in {:?}", wsl.commands))
    };
    let order = [
        position("wsl --list --verbose"),
        position("wsl --shutdown"),
        position(r"wsl --export <Distro> D:\wsl-backup.tar"),
        position("Get-Item"),
        position("wsl --unregister <Distro>"),
        position(r"wsl --import <Distro> <InstallDir> D:\wsl-backup.tar --version 2"),
    ];
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "backup must precede unregister"
    );

    let docker_guides = [
        r"C:\Users\alice\AppData\Local\Docker\wsl\disk\docker_data.vhdx",
        r"C:\Users\alice\AppData\Local\Docker\wsl\data\ext4.vhdx",
    ]
    .map(|p| generate_wsl_repack_guide(Path::new(p), 1024));
    for guide in &docker_guides {
        assert!(guide.is_docker);
        assert_eq!(
            guide.commands,
            ["docker system df", "docker system prune -a"]
        );
        assert!(guide.instructions.contains("Docker Desktop > Settings"));
    }

    for cmd in docker_guides.iter().chain([&wsl]).flat_map(|g| &g.commands) {
        let lower = cmd.to_ascii_lowercase();
        for forbidden in [
            ".vhdx",
            "remove-item",
            "del ",
            "rm ",
            "diskpart",
            "--volumes",
        ] {
            assert!(!lower.contains(forbidden), "destructive command: {cmd}");
        }
    }
}

#[test]
fn test_21_install_rule_pack_merges_backs_up_and_refuses_blocked_targets() {
    let fix = TempFixture::new("install-pack");
    let ctx = UserContext::synthetic_for_test(fix.path());
    let state_dir = fix.path().join("state");
    let exe_dir = fix.path().join("exe");
    std::fs::create_dir_all(&exe_dir).unwrap();
    let rules_path = state_dir.join("wgd-rules.toml");
    let rule = |id: &str, name: &str, target: &str| {
        format!("[[rules]]\nid = \"{id}\"\nname = \"{name}\"\ntier = 2\ntargets = ['{target}']\n")
    };
    let safe = r"%LOCALAPPDATA%\vendor\cache";

    let blocked = format!(
        "{}{}",
        rule("a", "A", safe),
        rule("b", "B", r"C:\Windows\System32")
    );
    assert!(install_rule_pack(&state_dir, &blocked, &ctx).is_err());
    assert!(install_rule_pack(&state_dir, "", &ctx).is_err());
    assert!(!rules_path.exists(), "a refused pack must not write a file");

    let first = format!(
        "# comment\n{}{}",
        rule("a", "Old", safe),
        rule("b", "B", safe)
    );
    assert_eq!(
        install_rule_pack(&state_dir, &first, &ctx).unwrap(),
        rules_path
    );
    let first_file = std::fs::read_to_string(&rules_path).unwrap();
    install_rule_pack(&state_dir, &rule("a", "New", safe), &ctx).unwrap();

    let merged = parse_rules_toml(&std::fs::read_to_string(&rules_path).unwrap()).unwrap();
    let names: Vec<&str> = merged.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["New", "B"]);
    assert_eq!(merged[0].targets, [safe]);
    assert_eq!(
        std::fs::read_to_string(state_dir.join("wgd-rules.toml.bak")).unwrap(),
        first_file
    );

    // The state directory is used even if it is not the folder of the executable.
    let loaded = load_rules_layered(Some(&exe_dir), &state_dir).unwrap();
    assert!(loaded.iter().any(|r| r.id == "a" && r.name == "New"));
    assert_eq!(loaded.len(), load_rules(None).unwrap().len() + 2);

    std::fs::write(&rules_path, "not [ valid").unwrap();
    assert!(install_rule_pack(&state_dir, &rule("a", "New", safe), &ctx).is_err());
    assert_eq!(std::fs::read_to_string(&rules_path).unwrap(), "not [ valid");
}

#[test]
fn test_22_example_rule_pack_passes_audit() {
    let pack = include_str!("../packaging/example-rule-pack.toml");
    let fix = TempFixture::new("example-pack");
    let ctx = UserContext::synthetic_for_test(fix.path());

    let report = audit_rules_toml(pack, &ctx).unwrap();
    assert!(
        report.blocked_targets.is_empty(),
        "{:?}",
        report.blocked_targets
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    let rules = parse_rules_toml(pack).unwrap();
    assert_eq!(report.total_rules, rules.len());
    assert!(rules.iter().any(|r| r.tier == 1) && rules.iter().any(|r| r.tier == 2));

    // Rules shown as overrides must name real embedded ids, or they would add duplicates.
    let embedded = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    for rule in &rules {
        let is_embedded = embedded.iter().any(|e| e.id == rule.id);
        assert_eq!(is_embedded, !rule.id.starts_with("custom-"), "{}", rule.id);
    }
}

#[test]
fn test_23_scoop_manifest_is_valid_json_for_the_release_asset() {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../packaging/scoop/wgd.json")).unwrap();
    let asset = "wgd-x86_64-windows.exe";
    let version = manifest["version"].as_str().unwrap();
    let release = &manifest["architecture"]["64bit"];

    assert_eq!(
        release["url"].as_str().unwrap(),
        format!(
            "{}/releases/download/v{version}/{asset}",
            manifest["homepage"].as_str().unwrap()
        )
    );
    assert_eq!(version, "{{VERSION}}");
    assert_eq!(release["hash"], "{{SHA256}}");
    assert_eq!(manifest["bin"], serde_json::json!([[asset, "wgd"]]));
    assert_eq!(manifest["checkver"], "github");
    let autoupdate_url = &manifest["autoupdate"]["architecture"]["64bit"]["url"];
    assert!(autoupdate_url
        .as_str()
        .unwrap()
        .ends_with(&format!("/v$version/{asset}")));
}

#[test]
fn test_24_blocklist_multi_match_traversal_and_device_prefixes() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    let bypass_attempts = [
        // Earlier segment shares prefix with protected segment name (multi-match bug).
        r"C:\Users\cookies-user\AppData\Local\Chrome\User Data\Default\Cookies",
        r"C:\Users\sessions-app\Browser\Sessions",
        r"C:\packages\foo\AppData\Local\Packages\WhatsAppDesktop_abc\LocalCache",
        r"C:\temp\.gather-backup\app\.gather\app.db",
        r"C:\temp\.t3\userdata-old\sub\.t3\userdata\statev2.sqlite",
        // Path traversal (`..`) and Win32/NT device prefixes (`\\.\`, `\??\`).
        r"C:\Windows\Temp\..\Installer",
        r"C:\Users\alice\.cargo\registry\..\bin",
        r"\\.\C:\Windows\Installer",
        r"\??\C:\ProgramData\Package Cache",
        r"\\.\C:",
    ];

    for p in bypass_attempts {
        assert!(
            bl.is_blocked(Path::new(p)).is_some(),
            "Expected BLOCKED (non-recursive): {p}"
        );
        assert!(
            bl.is_blocked_for_recursive_delete(Path::new(p)).is_some(),
            "Expected BLOCKED (recursive): {p}"
        );
    }
}

#[test]
fn test_25_delete_path_refuses_protected_ancestor_even_when_delete_root_false() {
    let fx = TempFixture::new("ancestor-guard");
    let ctx = UserContext::synthetic_for_test(fx.path());
    let bl = HardBlocklist::from_context(&ctx);

    let claude_dir = ctx.user_profile.join(".claude");
    let settings = claude_dir.join("settings.json");
    let project_log = claude_dir.join("projects").join("p1").join("session.jsonl");
    std::fs::create_dir_all(project_log.parent().unwrap()).unwrap();
    std::fs::write(&settings, b"{\"theme\":\"dark\"}").unwrap();
    std::fs::write(&project_log, b"history").unwrap();

    // Even with `delete_root_dir = false` (glob_path), deleting inside `.claude` must be refused.
    let stats = delete_path(&claude_dir, false, &[], &bl, false);
    assert!(stats.skipped_blocked >= 1, "{stats:?}");
    assert_eq!(stats.files_deleted, 0);
    assert!(
        settings.exists(),
        "sibling settings.json must NOT be deleted"
    );
    assert!(
        project_log.exists(),
        "protected projects/session.jsonl must NOT be deleted"
    );
}

#[test]
fn test_26_glob_expansion_never_crosses_intermediate_junction() {
    let fx = TempFixture::new("glob-junction");
    let fx_outside = TempFixture::new("glob-outside");
    let ctx = UserContext::synthetic_for_test(fx.path());

    let real_target = fx.write_bytes("profile/Coding/real_proj/target/build.obj", b"ok");
    fx_outside.write_bytes("target/precious.bin", b"do-not-delete");

    let coding_dir = ctx.user_profile.join("Coding");
    let link_proj = coding_dir.join("link_proj");
    create_junction(&link_proj, fx_outside.path());

    let matches = expand_env_and_globs(r"%USERPROFILE%\Coding\*\target", &ctx);
    let norms: HashSet<String> = matches.iter().map(|p| normalize_for_match(p)).collect();

    assert_eq!(matches.len(), 1, "must not traverse junction: {matches:?}");
    assert!(norms.contains(&normalize_for_match(real_target.parent().unwrap())));
    assert!(!norms.contains(&normalize_for_match(&link_proj.join("target"))));

    // Relative paths and `..` traversal must always expand to empty.
    assert!(expand_env_and_globs(r"relative\path\target", &ctx).is_empty());
    assert!(
        expand_env_and_globs(r"%USERPROFILE%\Coding\..\Coding\real_proj\target", &ctx).is_empty()
    );
}

#[test]
fn test_27_keep_newest_protects_pinned_channels_and_metadata_files() {
    let fx = TempFixture::new("keep-newest-pinned");
    for name in [
        "1.80.0-x86_64",
        "1.85.0-x86_64",
        "1.90.0-x86_64",
        "stable-x86_64",
        "nightly-x86_64",
        "beta-x86_64",
    ] {
        fx.write_bytes(&format!("{name}/bin.exe"), b"bin");
    }
    fx.write_bytes("metadata.json", b"{}");
    // Touch `stable-x86_64` last so its mtime is newest — must NOT disable SemVer or hijack newest.
    std::thread::sleep(Duration::from_millis(20));
    fx.write_bytes("stable-x86_64/updated.txt", b"latest");

    let ctx = UserContext::synthetic_for_test(&fx.path().join("__ctx__"));
    let bl = HardBlocklist::from_context(&ctx);
    let removable = resolve_keep_newest(fx.path(), &bl);
    let names: HashSet<String> = removable
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();

    assert_eq!(
        names,
        HashSet::from(["1.80.0-x86_64".to_string(), "1.85.0-x86_64".to_string()]),
        "only older SemVer toolchains should be flagged; got {names:?}"
    );
}

#[test]
fn test_28_disabled_rule_and_parent_ignore_prevent_signature_rediscovery() {
    let fx = TempFixture::new("disabled-ignore");
    let ctx = UserContext::synthetic_for_test(fx.path());

    let disabled_cache = ctx.local_app_data.join("OptOutApp").join("Cache");
    let ignored_child_cache = ctx
        .local_app_data
        .join("IgnoredVendor")
        .join("SubApp")
        .join("Cache");
    let active_cache = ctx.local_app_data.join("OtherApp").join("Cache");

    for dir in [&disabled_cache, &ignored_child_cache, &active_cache] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("data.bin"), b"1234").unwrap();
    }

    let rules = vec![
        Rule {
            id: "opt-out-app".to_string(),
            name: "OptOutApp Cache".to_string(),
            tier: 1,
            category: "Apps".to_string(),
            targets: vec![r"%LOCALAPPDATA%\OptOutApp\Cache".to_string()],
            exclude: Vec::new(),
            requires_admin: false,
            process_check: Vec::new(),
            service_hook: Vec::new(),
            resolver: ResolverKind::GlobPath,
            summary: String::new(),
            notes: String::new(),
            min_age_hours: 0,
            shared_files: false,
            enabled: false,
        },
        Rule {
            id: "signature-discovery".to_string(),
            name: "Discovery".to_string(),
            tier: 1,
            category: "Discovery".to_string(),
            targets: vec!["%LOCALAPPDATA%".to_string()],
            exclude: Vec::new(),
            requires_admin: false,
            process_check: Vec::new(),
            service_hook: Vec::new(),
            resolver: ResolverKind::SignatureDiscovery,
            summary: String::new(),
            notes: String::new(),
            min_age_hours: 0,
            shared_files: false,
            enabled: true,
        },
    ];

    let ignore_list = HashSet::from([normalize_for_match(
        &ctx.local_app_data.join("IgnoredVendor"),
    )]);

    let report = scan_all(&ctx, &rules, &ignore_list, |_, _, _| {});
    let disc = report
        .items
        .iter()
        .find(|i| i.rule_id == "signature-discovery")
        .expect("discovery item");
    let disc_norms: HashSet<String> = disc.paths.iter().map(|p| normalize_for_match(p)).collect();

    assert!(disc_norms.contains(&normalize_for_match(&active_cache)));
    assert!(
        !disc_norms.contains(&normalize_for_match(&disabled_cache)),
        "disabled rule target must not be rediscovered"
    );
    assert!(
        !disc_norms.contains(&normalize_for_match(&ignored_child_cache)),
        "child of ignored folder must not be rediscovered"
    );
}

#[test]
fn test_29_service_hook_allowlist_blocks_arbitrary_services() {
    assert!(is_allowed_service_hook("wuauserv"));
    assert!(is_allowed_service_hook("BITS"));
    assert!(is_allowed_service_hook("dosvc"));
    assert!(!is_allowed_service_hook("WinDefend"));
    assert!(!is_allowed_service_hook("EventLog"));
    assert!(!is_allowed_service_hook(""));

    // Must fail before ever opening SCM for a disallowed service name.
    let err = Win32ServiceController
        .is_running("WinDefend")
        .expect_err("disallowed service must be rejected");
    assert!(err.contains("allowlist"), "unexpected error: {err}");
}

#[test]
fn test_30_signature_discovery_skips_node_modules_auth_tokens_and_onenote() {
    let fx = TempFixture::new("discovery-safety");
    let local = fx.path().join("Local");

    // Must NOT be discovered:
    let npm_pkg = fx
        .write_bytes(
            "Local/hermes/agent/node_modules/electron-updater/index.js",
            b"1",
        )
        .parent()
        .unwrap()
        .to_path_buf();
    let top_cache = fx
        .write_bytes("Local/cache/data.bin", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let token_broker = fx
        .write_bytes("Local/Microsoft/TokenBroker/Cache/token.tbres", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let ms_identity = fx
        .write_bytes("Local/Microsoft/Identity/Cache/msal.cache", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let onenote = fx
        .write_bytes("Local/Microsoft/OneNote/16.0/cache/section.bin", b"1")
        .parent()
        .unwrap()
        .to_path_buf();

    // Must still be discovered:
    let real_updater = fx
        .write_bytes("Local/t3code-updater/pending.exe", b"1")
        .parent()
        .unwrap()
        .to_path_buf();
    let app_cache = fx
        .write_bytes("Local/SomeApp/Cache/f_0001", b"1")
        .parent()
        .unwrap()
        .to_path_buf();

    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    // Verify Windows credential / DPAPI / OneNote paths are hard-blocked directly too.
    for protected in [
        &token_broker,
        &ms_identity,
        &onenote,
        &PathBuf::from(r"C:\Users\alice\AppData\Roaming\Microsoft\Protect\key"),
        &PathBuf::from(r"C:\Users\alice\AppData\Roaming\Microsoft\Credentials\cred"),
        &PathBuf::from(r"C:\Users\alice\AppData\Local\Microsoft\Vault\vault.vcrd"),
        &PathBuf::from(r"C:\Users\alice\AppData\Roaming\Microsoft\Crypto\RSA\key"),
    ] {
        assert!(
            bl.is_blocked_for_recursive_delete(protected).is_some(),
            "Expected HARD BLOCKED: {}",
            protected.display()
        );
    }

    let found = discover_signatures(&[local], &HashSet::new(), &bl);
    let found_norms: HashSet<String> = found.iter().map(|p| normalize_for_match(p)).collect();

    assert!(found_norms.contains(&normalize_for_match(&real_updater)));
    assert!(found_norms.contains(&normalize_for_match(&app_cache)));

    for skipped in [&npm_pkg, &top_cache, &token_broker, &ms_identity, &onenote] {
        assert!(
            !found_norms.contains(&normalize_for_match(skipped)),
            "Discovery MUST skip {}",
            skipped.display()
        );
    }
}

#[test]
fn test_31_delete_path_preserves_root_junction_when_delete_root_false() {
    let fx_root = TempFixture::new("root-junction-src");
    let fx_target = TempFixture::new("root-junction-target");
    let precious = fx_target.write_bytes("important.zip", b"keep-me");

    let relocated_dir = fx_root.path().join("Downloads");
    create_junction(&relocated_dir, fx_target.path());

    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    // `delete_root_dir = false` (`glob_path`): must NOT unlink the user's relocated junction
    // and must NOT touch files inside the junction target.
    let stats = delete_path(&relocated_dir, false, &[], &bl, false);
    assert_eq!(stats.dirs_deleted, 0);
    assert_eq!(stats.files_deleted, 0);
    assert!(
        get_attributes(&relocated_dir).is_some(),
        "root junction must be preserved when delete_root_dir == false"
    );
    assert!(
        precious.exists(),
        "junction target file must stay untouched"
    );
}

#[test]
fn test_32_keep_newest_entries_groups_by_parent_and_protects_pinned() {
    let fx = TempFixture::new("keep-newest-entries");
    let app_a_old = fx.write_bytes("app_a/chat-cli-1.0.0.exe", b"a1");
    let app_a_new = fx.write_bytes("app_a/chat-cli-1.2.0.exe", b"a2");
    let app_b_only = fx.write_bytes("app_b/chat-cli-0.9.0.exe", b"b1");

    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    let removable = resolve_keep_newest_entries(
        &[app_a_old.clone(), app_a_new.clone(), app_b_only.clone()],
        &bl,
    );
    let norms: HashSet<String> = removable.iter().map(|p| normalize_for_match(p)).collect();

    assert_eq!(
        removable.len(),
        1,
        "only app_a's older binary may be flagged: {removable:?}"
    );
    assert!(norms.contains(&normalize_for_match(&app_a_old)));
    assert!(!norms.contains(&normalize_for_match(&app_a_new)));
    assert!(
        !norms.contains(&normalize_for_match(&app_b_only)),
        "sole binary in another directory must never be deleted"
    );
}

#[test]
fn test_33_blocklist_rejects_win32_device_namespaces() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    let device_paths = [
        r"\\.\PhysicalDrive0",
        r"\\.\C:\Temp\foo",
        r"\??\C:\Temp\foo",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\Temp",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\Temp",
    ];
    for p in device_paths {
        assert!(
            bl.is_blocked(Path::new(p)).is_some(),
            "Expected device namespace BLOCKED: {p}"
        );
    }

    // Standard extended drive and UNC paths must still work for normal safe cache paths.
    assert!(bl
        .is_blocked(Path::new(r"\\?\C:\Users\alice\AppData\Local\Temp\junk.tmp"))
        .is_none());
    assert!(bl
        .is_blocked(Path::new(r"\\?\UNC\server\share\Temp\junk.tmp"))
        .is_none());
}

#[test]
fn test_34_blocklist_subtrees_ads_trailing_dots_and_discovery_scope() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\SyntheticRoot"));
    let bl = HardBlocklist::from_context(&ctx);

    let blocked = [
        // System32/SysWOW64/WinSxS and personal user folders must block descendants too.
        r"C:\Windows\System32\drivers\etc\hosts",
        r"C:\Windows\SysWOW64\kernel32.dll",
        r"C:\Windows\WinSxS\manifests\foo.manifest",
        r"C:\SyntheticRoot\profile\Desktop\notes.txt",
        r"C:\SyntheticRoot\profile\Documents\taxes\2026.pdf",
        r"C:\SyntheticRoot\profile\Pictures\family.jpg",
        r"C:\SyntheticRoot\profile\Videos\clip.mp4",
        // NTFS Alternate Data Streams (ADS).
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cookies:$DATA",
        r"C:\Users\alice\AppData\Local\Temp\file.txt:hidden",
        r"C:\Users\alice\ext4.vhdx:stream",
        // Trailing dots/spaces trying to evade segment matching.
        r"C:\Windows\Installer.",
        r"C:\Windows\Installer ",
        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cookies ",
    ];
    for p in blocked {
        assert!(
            bl.is_blocked(Path::new(p)).is_some(),
            "Expected BLOCKED: {p}"
        );
    }

    // Sibling folders (`C:\Windows\Temp`, `Downloads`) must stay allowed.
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(r"C:\Windows\Temp"))
        .is_none());
    assert!(bl
        .is_blocked_for_recursive_delete(Path::new(r"C:\SyntheticRoot\profile\Downloads"))
        .is_none());

    // `signature_discovery` roots outside `%LOCALAPPDATA%` / `%APPDATA%` must be blocked by audit.
    let bad_discovery = r#"
[[rules]]
id = "bad-disc"
name = "Bad Discovery"
resolver = "signature_discovery"
targets = ['C:\', 'C:\Windows', '%USERPROFILE%']
"#;
    let report = audit_rules_toml(bad_discovery, &ctx).unwrap();
    assert_eq!(
        report.blocked_targets.len(),
        3,
        "all 3 out-of-scope discovery roots must be blocked: {:?}",
        report.blocked_targets
    );
}

/// A Recycle Bin that is a normal folder.
struct FakeBin {
    folder: PathBuf,
    refuse: &'static str,
}

impl Trash for FakeBin {
    fn take(&self, path: &Path, _length: u64) -> Result<PathBuf, Refusal> {
        let name = path.file_name().unwrap();
        if name == self.refuse {
            return Err(Refusal::InUse);
        }
        let to = self.folder.join(name);
        std::fs::rename(path, &to).unwrap();
        Ok(to)
    }
}

#[test]
fn recycling_moves_complete_entries_and_keeps_what_a_cleanup_would_keep() {
    let fx = TempFixture::new("recycle");
    let ctx = UserContext::synthetic_for_test(&fx.root);
    let blocklist = HardBlocklist::from_context(&ctx);
    // The temporary folder can have a short name, for example `RUNNER~1`.
    std::fs::create_dir_all(&ctx.user_profile).unwrap();
    let folder = canonical_path(&ctx.user_profile).join("Review");
    for (path, size) in [
        (r"whole\a.bin", 10),
        (r"whole\sub\b.bin", 20),
        (r"mixed\keep\c.bin", 40),
        (r"mixed\go.bin", 80),
        ("used.bin", 160),
        ("single.bin", 320),
    ] {
        let file = folder.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, vec![0u8; size]).unwrap();
    }
    let bin = FakeBin {
        folder: fx.root.join("bin"),
        refuse: "used.bin",
    };
    std::fs::create_dir_all(&bin.folder).unwrap();
    let excludes = vec![normalize_for_match(&folder.join(r"mixed\keep"))];
    let limits = WalkLimits::default();

    let recent = WalkLimits {
        newer_than: WalkLimits::min_age_cutoff(24),
        ..Default::default()
    };
    let nothing = recycle_path_with(&folder, false, &excludes, &blocklist, &bin, &recent);
    assert_eq!((nothing.files_recycled, nothing.bytes_recycled), (0, 0));

    let stats = recycle_path_with(&folder, false, &excludes, &blocklist, &bin, &limits);
    assert_eq!((stats.files_recycled, stats.bytes_recycled), (4, 430));
    assert_eq!((stats.files_deleted, stats.bytes_freed), (0, 0));
    assert_eq!(stats.skipped_locked, 1);
    // A folder is one entry, so the user restores it with one click.
    let mut taken: Vec<&Path> = stats.recycled.iter().map(|r| r.from.as_path()).collect();
    taken.sort();
    assert_eq!(
        taken,
        [
            folder.join(r"mixed\go.bin"),
            folder.join("single.bin"),
            folder.join("whole")
        ]
    );
    assert!(bin.folder.join(r"whole\sub\b.bin").exists());
    assert!(folder.join(r"mixed\keep\c.bin").exists() && folder.join("used.bin").exists());

    let protected = ctx.user_profile.join(r".ssh");
    std::fs::create_dir_all(&protected).unwrap();
    std::fs::write(protected.join("id_rsa"), "key").unwrap();
    let blocked = recycle_path_with(&protected, true, &[], &blocklist, &bin, &limits);
    assert!(blocked.recycled.is_empty() && blocked.skipped_blocked > 0);
    assert!(protected.join("id_rsa").exists());
}

#[test]
fn only_review_items_that_fit_go_to_the_recycle_bin() {
    let fx = TempFixture::new("plan");
    let ctx = UserContext::synthetic_for_test(&fx.root);
    let rules = parse_rules_toml(
        "[[rules]]\nid = \"x\"\nname = \"X\"\ntier = 2\ntargets = ['%LOCALAPPDATA%\\X']\n",
    )
    .unwrap();
    std::fs::create_dir_all(ctx.local_app_data.join("X")).unwrap();
    std::fs::write(ctx.local_app_data.join(r"X\a.bin"), "a").unwrap();
    let base = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {})
        .items
        .remove(0);
    assert!(!base.recycle, "a scan never decides this");
    let item = |tier: u8, targets: &[(&str, u64)]| ScanItem {
        tier,
        paths: targets.iter().map(|t| PathBuf::from(t.0)).collect(),
        path_bytes: targets.iter().map(|t| t.1).collect(),
        bytes: targets.iter().map(|t| t.1).sum(),
        ..base.clone()
    };
    let mut items = vec![
        item(1, &[(r"C:\safe", 10)]),
        item(2, &[(r"C:\large", 70)]),
        item(2, &[(r"C:\small", 40)]),
        item(2, &[(r"D:\a", 5), (r"C:\b", 5)]),
        item(2, &[(r"E:\usb", 1)]),
    ];
    let room = |letter| match letter {
        'C' => 100,
        'D' => 6,
        _ => 0,
    };
    assert_eq!(plan_recycling(&mut items, room), [1, 4]);
    let recycle: Vec<bool> = items.iter().map(|i| i.recycle).collect();
    assert_eq!(recycle, [false, false, true, true, false]);
}

/// A package manager links the files of its cache into the projects.
#[test]
fn files_that_a_project_shares_are_not_free_space() {
    let fx = TempFixture::new("links");
    let ctx = UserContext::synthetic_for_test(&fx.root);
    let cache = ctx.local_app_data.join("Linked");
    let project = fx.root.join("project");
    std::fs::create_dir_all(cache.join("sub")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(cache.join("alone.bin"), vec![0u8; 100]).unwrap();
    std::fs::write(cache.join("used.bin"), vec![0u8; 2000]).unwrap();
    std::fs::hard_link(cache.join("used.bin"), project.join("used.bin")).unwrap();
    std::fs::write(cache.join("twice.bin"), vec![0u8; 30_000]).unwrap();
    std::fs::hard_link(cache.join("twice.bin"), cache.join(r"sub\twice.bin")).unwrap();

    let rule = |shared: bool| {
        parse_rules_toml(&format!(
            "[[rules]]\nid = \"linked\"\nname = \"Linked\"\ntier = 1\ntargets = ['%LOCALAPPDATA%\\Linked']\nshared_files = {shared}"
        ))
        .unwrap()
    };
    let scan = |shared: bool| {
        let report = scan_all(&ctx, &rule(shared), &HashSet::new(), |_, _, _| {});
        let mut items = report.items.into_iter();
        items.find(|i| i.rule_id == "linked").unwrap()
    };
    assert_eq!(scan(false).bytes, 62_100);
    let item = scan(true);
    assert_eq!((item.bytes, item.files), (30_100, 4));
    assert_eq!((item.linked_bytes, item.shared_bytes), (32_000, 2000));
    assert_eq!(item.path_bytes.iter().sum::<u64>(), 30_100);

    let selected = HashSet::from(["linked".to_string()]);
    let services = MockServiceController::default();
    for dry_run in [true, false] {
        let items = [item.clone()];
        let report = clean_selected(
            &ctx,
            &items,
            &selected,
            dry_run,
            false,
            &services,
            None,
            |_, _, _| {},
        );
        assert_eq!(report.total_bytes_freed, 30_100, "dry run: {dry_run}");
    }
    assert_eq!(std::fs::read(project.join("used.bin")).unwrap().len(), 2000);
    assert!(!cache.join("used.bin").exists());
}
