//! Regression tests for data-loss and safety bugs. Every test works in its own temporary folder.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_gunk_decimator::core::blocklist::{normalize_for_match, HardBlocklist};
use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::diagnostics::audit_rules_toml;
use windows_gunk_decimator::core::engine::{
    apply_ignore_list, clean_selected, clean_selected_with, counted_twice, scan_all, scan_all_with,
    CleanupReport, ScanItem, ScanReport,
};
use windows_gunk_decimator::core::fs_win32::{delete_path, delete_path_with, WalkLimits};
use windows_gunk_decimator::core::personal_rule::{draft_personal_rule, inspect_folder};
use windows_gunk_decimator::core::projects::project_root_problem;
use windows_gunk_decimator::core::recycle::WindowsBins;
use windows_gunk_decimator::core::rules::{
    add_project_folders, install_rule_pack, load_rules_layered_all, parse_rules_toml,
    rule_pack_toml, Rule, EMBEDDED_RULES_TOML,
};
use windows_gunk_decimator::core::system::{
    ServiceController, ServiceGuard, UiSettings, UserState,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("wgd-reg-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn file(&self, rel: &str) -> PathBuf {
        let path = self.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"0123456789").unwrap();
        path
    }

    fn ctx(&self) -> UserContext {
        UserContext::synthetic_for_test(&self.0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Records calls. With `stop_fails`, a stop request is sent but does not finish in time.
#[derive(Default)]
struct Services {
    stop_fails: bool,
    events: RefCell<Vec<String>>,
}

impl ServiceController for Services {
    fn is_running(&self, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    fn stop_service(&self, name: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("stop {name}"));
        if self.stop_fails {
            Err("timed out".to_string())
        } else {
            Ok(())
        }
    }
    fn start_service(&self, name: &str) -> Result<(), String> {
        self.events.borrow_mut().push(format!("start {name}"));
        Ok(())
    }
}

fn embedded(ids: &[&str]) -> Vec<Rule> {
    let mut rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    rules.retain(|r| ids.contains(&r.id.as_str()));
    assert_eq!(rules.len(), ids.len());
    rules
}

fn tool_rule(extra: &str) -> String {
    format!("[[rules]]\nid='x'\nname='x'\ntier=1\ntargets=['%LOCALAPPDATA%\\Tool']\n{extra}\n")
}

fn clean(
    ctx: &UserContext,
    rules: &[Rule],
    ignored: &HashSet<String>,
) -> (ScanReport, CleanupReport) {
    let scan = scan_all(ctx, rules, ignored, |_, _, _| {});
    let ids = scan
        .items
        .iter()
        .filter(|i| i.opt_in.is_none())
        .map(|i| i.rule_id.clone())
        .collect();
    let services = Services::default();
    let report = clean_selected(
        ctx,
        &scan.items,
        &ids,
        false,
        false,
        &services,
        None,
        |_, _, _| {},
    );
    (scan, report)
}

#[test]
fn webview_cleanup_keeps_the_key_logins_and_app_state() {
    let fx = Fixture::new("webview");
    for app in ["Microsoft/Olk/EBWebView", "SomeApp/EBWebView"] {
        let base = format!("profile/AppData/Local/{app}");
        let keep = [
            "Local State",
            "Default/Network/Cookies",
            "Default/Login Data",
            "Default/Login Data For Account",
            "Default/Preferences",
            "Default/History",
            "Default/Extension State/x",
            "Default/File System/x",
            "Default/Service Worker/Database/x",
        ]
        .map(|f| fx.file(&format!("{base}/{f}")));
        let remove = [
            "Default/Cache/Cache_Data/x",
            "Default/Code Cache/js/x",
            "Default/Service Worker/CacheStorage/x",
            "GrShaderCache/x",
        ]
        .map(|f| fx.file(&format!("{base}/{f}")));
        let rules = embedded(&["webview-system-caches", "signature-discovery"]);
        clean(&fx.ctx(), &rules, &HashSet::new());
        for path in keep {
            assert!(path.exists(), "deleted user data: {}", path.display());
        }
        for path in remove {
            assert!(!path.exists(), "cache not cleaned: {}", path.display());
        }
    }
}

#[test]
fn vscode_cleanup_keeps_workspace_state() {
    let fx = Fixture::new("vscode");
    let state = fx.file("profile/AppData/Roaming/Code/User/workspaceStorage/a/state.vscdb");
    let cache = fx.file("profile/AppData/Roaming/Code/CachedData/x");
    clean(&fx.ctx(), &embedded(&["vscode-caches"]), &HashSet::new());
    assert!(state.exists());
    assert!(!cache.exists());
}

#[test]
fn ignored_or_excluded_child_survives_without_false_lock_reports() {
    for ignore in [true, false] {
        let fx = Fixture::new(if ignore { "ignore" } else { "exclude" });
        let keep = fx.file("profile/AppData/Local/Tool/a/b/keep/f");
        let other = fx.file("profile/AppData/Local/Tool/a/b/x");
        let (ignored, extra) = if ignore {
            let dir = normalize_for_match(keep.parent().unwrap());
            (HashSet::from([dir]), "")
        } else {
            (
                HashSet::new(),
                "exclude=['%LOCALAPPDATA%\\Tool\\a\\b\\keep']",
            )
        };
        let rules = parse_rules_toml(&tool_rule(extra)).unwrap();
        let (_, report) = clean(&fx.ctx(), &rules, &ignored);
        assert!(keep.exists() && !other.exists());
        assert_eq!(report.total_skipped_locked, 0);
        assert!(report.results[0].errors.is_empty());
    }
}

#[test]
fn ignore_list_errors_are_reported_and_all_locations_are_read() {
    let fx = Fixture::new("ignorelist");
    let (exe, ctx) = (fx.0.join("exe"), fx.ctx());
    let profile_dir = ctx.local_app_data.join("wgd");
    std::fs::create_dir_all(&exe).unwrap();
    assert_eq!(UserState::load_ignore_list(&exe), Ok(HashSet::new()));

    std::fs::write(
        exe.join("wgd-ignore.json"),
        "{\"ignored_paths\":[\"C:\\\\a\",]}",
    )
    .unwrap();
    assert!(UserState::load_ignore_list(&exe).is_err());
    let with_bom = "\u{feff}{\"ignored_paths\":[\"C:\\\\a\"]}";
    std::fs::write(exe.join("wgd-ignore.json"), with_bom).unwrap();
    assert_eq!(UserState::load_ignore_list(&exe).unwrap().len(), 1);

    // A standard session saved its list in the profile. An elevated session must use it too.
    UserState::save_ignore_list(&profile_dir, &HashSet::from([r"c:\b".to_string()])).unwrap();
    for is_elevated in [false, true] {
        let ctx = UserContext {
            is_elevated,
            ..ctx.clone()
        };
        let state_dir = UserState::resolve_state_dir(Some(&exe), &ctx);
        assert_eq!(state_dir, profile_dir);
        let dirs = UserState::ignore_dirs(Some(&exe), &state_dir, &ctx);
        assert_eq!(UserState::load_ignore_lists(&dirs).unwrap().len(), 2);
    }

    // A removed entry must not come back from the second file.
    let dirs = UserState::ignore_dirs(Some(&exe), &profile_dir, &ctx);
    UserState::save_ignore_lists(&dirs, &HashSet::new()).unwrap();
    assert!(UserState::load_ignore_lists(&dirs).unwrap().is_empty());

    // The first elevated run must not put the state where a standard session cannot write.
    let fresh = Fixture::new("fresh");
    let elevated = UserContext {
        is_elevated: true,
        ..fresh.ctx()
    };
    assert_eq!(
        UserState::resolve_state_dir(Some(&fresh.0), &elevated),
        elevated.local_app_data.join("wgd")
    );
}

#[test]
fn blocklist_sees_through_links_short_names_and_admin_shares() {
    let fx = Fixture::new("alias");
    let ctx = fx.ctx();
    let report = fx.file("profile/Documents/report.docx");
    fx.file("profile/AppData/Local/x");
    let blocklist = HardBlocklist::from_context(&ctx);

    let link = ctx.local_app_data.join("link");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&link, &ctx.user_profile])
        .output()
        .unwrap();
    assert!(made.status.success());
    delete_path(&link.join("Documents"), false, &[], &blocklist, false);
    let _ = std::fs::remove_dir(&link);
    assert!(report.exists(), "deleted through a junction");

    // Without 8.3 names on this volume, the path does not exist and nothing is tested.
    let short = ctx.user_profile.join("DOCUME~1");
    delete_path(&short, false, &[], &blocklist, false);
    assert!(report.exists(), "deleted through a short name");

    let share = Path::new(r"\\localhost\C$\Windows\System32");
    assert!(blocklist.is_blocked(share).is_some());
}

#[test]
fn blocklist_covers_more_user_and_system_data() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\Synthetic"));
    let blocklist = HardBlocklist::from_context(&ctx);
    for path in [
        r"C:\Windows\Fonts",
        r"C:\Windows\Boot\x",
        r"C:\Program Files\Git",
        r"C:\Synthetic\profile\Music",
        r"C:\Synthetic\profile\.ssh",
        r"C:\Synthetic\profile\OneDrive - Work\x",
        r"C:\x\Firefox\Profiles\a",
        r"C:\x\Firefox\Profiles\a\logins.json",
        r"C:\x\Firefox\Profiles\a\cookies.sqlite",
        r"C:\x\disk.vhd",
        r"C:\x\disk.vmdk",
    ] {
        let blocked = blocklist.is_blocked_for_recursive_delete(Path::new(path));
        assert!(blocked.is_some(), "not blocked: {path}");
    }
    for path in [
        r"C:\Windows\Temp\x",
        r"C:\Windows\SoftwareDistribution\Download",
        r"C:\Program Files (x86)\Steam\appcache\httpcache",
        r"C:\x\Firefox\Profiles\a\cache2",
        r"C:\p\node_modules\cookies",
        r"C:\p\.venv\Lib\site-packages\django\contrib\sessions",
    ] {
        let blocked = blocklist.is_blocked_for_recursive_delete(Path::new(path));
        assert_eq!(blocked, None, "{path}");
    }
    let file = Path::new(r"C:\Synthetic\x");
    let refused = delete_path(file, true, &[], &HardBlocklist::measure_only(), false);
    assert_eq!(refused.skipped_blocked, 1);
}

#[test]
fn service_is_restarted_after_a_stop_timeout_and_the_cleanup_is_skipped() {
    let services = Services {
        stop_fails: true,
        ..Default::default()
    };
    ServiceGuard::acquire(&services, &["wuauserv".to_string()]).restore();
    assert_eq!(
        *services.events.borrow(),
        ["stop wuauserv", "start wuauserv"]
    );

    let fx = Fixture::new("service");
    let file = fx.file("profile/AppData/Local/Tool/f");
    let rules = parse_rules_toml(&tool_rule("service_hook=['wuauserv']")).unwrap();
    let scan = scan_all(&fx.ctx(), &rules, &HashSet::new(), |_, _, _| {});
    let ids = HashSet::from(["x".to_string()]);
    clean_selected(
        &fx.ctx(),
        &scan.items,
        &ids,
        false,
        false,
        &services,
        None,
        |_, _, _| {},
    );
    assert!(file.exists());
}

#[test]
fn canceled_cleanup_restarts_services_and_keeps_the_rest() {
    let fx = Fixture::new("cancel");
    let file = fx.file("profile/AppData/Local/Tool/f");
    let rules = parse_rules_toml(&tool_rule("service_hook=['wuauserv']")).unwrap();
    let scan = scan_all(&fx.ctx(), &rules, &HashSet::new(), |_, _, _| {});
    let (services, cancel) = (Services::default(), AtomicBool::new(false));
    let ids = HashSet::from(["x".to_string()]);
    let report = clean_selected_with(
        &fx.ctx(),
        &scan.items,
        &ids,
        false,
        false,
        &services,
        None,
        &WindowsBins,
        &cancel,
        |_, _, _| cancel.store(true, Ordering::Relaxed),
    );
    assert!(report.canceled && file.exists());
    assert_eq!(
        *services.events.borrow(),
        ["stop wuauserv", "start wuauserv"]
    );
    assert!(scan_all_with(&fx.ctx(), &rules, &HashSet::new(), &cancel, |_, _, _| {}).canceled);
}

#[test]
fn rule_typos_and_useless_excludes_are_refused() {
    let ctx = UserContext::synthetic_for_test(Path::new(r"C:\Synthetic"));
    assert!(audit_rules_toml(&tool_rule("excludes=['C:\\x']"), &ctx).is_err());
    for exclude in ["%NOPE%\\keep", "keep"] {
        let pack = tool_rule(&format!("exclude=['{exclude}']"));
        let audit = audit_rules_toml(&pack, &ctx).unwrap();
        assert_eq!(audit.blocked_targets.len(), 1, "{exclude}");
        let rules = parse_rules_toml(&pack).unwrap();
        let scan = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {});
        assert!(scan.items.is_empty() && scan.warnings.len() == 1);
    }
}

#[test]
fn minimum_age_keeps_new_files_and_hard_links_free_space_once() {
    let fx = Fixture::new("age");
    let file = fx.file("cache/a");
    let blocklist = HardBlocklist::from_context(&UserContext::synthetic_for_test(&fx.0.join("c")));
    let limits = WalkLimits {
        newer_than: WalkLimits::min_age_cutoff(24),
        ..Default::default()
    };
    let dir = fx.0.join("cache");
    delete_path_with(&dir, false, &[], &blocklist, false, &limits);
    assert!(file.exists());

    std::fs::hard_link(&file, fx.0.join("outside")).unwrap();
    let stats = delete_path(&dir, false, &[], &blocklist, false);
    assert_eq!((stats.files_deleted, stats.bytes_freed), (1, 0));
    let stats = delete_path(&fx.0.join("outside"), false, &[], &blocklist, false);
    assert_eq!((stats.files_deleted, stats.bytes_freed), (1, 10));
}

#[test]
fn settings_round_trip_and_survive_damage() {
    let fx = Fixture::new("settings");
    let settings = UiSettings {
        dark: Some(true),
        window_size: Some((1200, 800)),
        ..Default::default()
    };
    UserState::save_settings(&fx.0, &settings).unwrap();
    assert_eq!(UserState::load_settings(&fx.0), settings);
    std::fs::write(fx.0.join("wgd-settings.json"), "{").unwrap();
    assert_eq!(UserState::load_settings(&fx.0), UiSettings::default());

    // A file of version 0.3 has no update settings. The visible check starts turned on.
    std::fs::write(
        fx.0.join("wgd-settings.json"),
        r#"{"dark":true,"window_size":[900,700],"maximized":false,"show_empty":true}"#,
    )
    .unwrap();
    let old = UserState::load_settings(&fx.0);
    assert_eq!((old.dark, old.show_empty), (Some(true), true));
    assert!(old.check_updates && old.last_update_check == 0);
}

#[test]
fn cache_inside_a_personal_item_counts_once() {
    let fx = Fixture::new("twice");
    let ctx = fx.ctx();
    fx.file("profile/AppData/Local/App/EBWebView/Local State");
    fx.file("profile/AppData/Local/App/EBWebView/Default/Cache/x");
    fx.file("profile/AppData/Local/Other/Cache/x");
    let pack = "[[rules]]\nid='x'\nname='x'\ntier=1\ntargets=['%LOCALAPPDATA%\\App\\EBWebView\\Default\\Cache', '%LOCALAPPDATA%\\Other\\Cache']\n";
    let rules = parse_rules_toml(pack).unwrap();
    let items = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {}).items;
    let twice = counted_twice(items.iter());
    assert_eq!(twice.len(), 1);
    assert!(twice[0].0.ends_with(r"App\EBWebView\Default\Cache") && twice[0].1 > 0);
    assert!(counted_twice(items.iter().filter(|i| i.opt_in.is_none())).is_empty());
}

/// Scans and cleans only the opt-in items.
fn clean_opt_in(ctx: &UserContext, dry_run: bool) -> (Vec<ScanItem>, CleanupReport) {
    let mut items = scan_all(ctx, &[], &HashSet::new(), |_, _, _| {}).items;
    items.retain(|i| i.opt_in.is_some());
    let ids = items.iter().map(|i| i.rule_id.clone()).collect();
    let services = Services::default();
    let report = clean_selected(
        ctx,
        &items,
        &ids,
        dry_run,
        false,
        &services,
        None,
        |_, _, _| {},
    );
    (items, report)
}

#[test]
fn app_reset_is_opt_in_and_removes_all_or_nothing() {
    let fx = Fixture::new("reset");
    let ctx = fx.ctx();
    let local = "profile/AppData/Local";
    let files = ["Local State", "Default/Network/Cookies", "Default/Cache/x"]
        .map(|f| fx.file(&format!("{local}/Vendor/App/EBWebView/{f}")));
    fx.file(&format!(
        "{local}/Vendor/App/EBWebView/Default/Service Worker/Database/x"
    ));
    // Real browsers and Windows components are never offered.
    let browser = fx.file(&format!("{local}/Google/Chrome/User Data/Local State"));
    let shared = fx.file(&format!(
        "{local}/Microsoft/Windows/SharedWebView/EBWebView/Local State"
    ));

    let (items, report) = clean_opt_in(&ctx, true);
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].tier, items[0].checked_default), (2, false));
    assert_eq!(items[0].opt_in_labels, [r"Vendor\App"]);
    assert_eq!(report.total_files_deleted, 4);
    assert!(files.iter().all(|f| f.exists()), "dry run deleted data");

    // An open file means that the app runs: everything must stay.
    let open = std::fs::File::open(&files[1]).unwrap();
    let (_, report) = clean_opt_in(&ctx, false);
    assert_eq!(report.total_skipped_locked, 1);
    assert!(files.iter().all(|f| f.exists()), "partial reset");
    drop(open);

    let (_, report) = clean_opt_in(&ctx, false);
    assert_eq!(report.total_files_deleted, 4);
    let app = ctx.local_app_data.join(r"Vendor\App");
    assert_eq!(std::fs::read_dir(app).unwrap().count(), 0);
    assert!(browser.exists() && shared.exists());
}

#[test]
fn only_workspaces_of_missing_projects_are_offered() {
    let fx = Fixture::new("workspaces");
    let ctx = fx.ctx();
    let storage = "profile/AppData/Roaming/Code/User/workspaceStorage";
    let uri = |path: &Path| {
        let path = path.display().to_string().replace('\\', "/");
        format!("file:///{}", path.replace(':', "%3A"))
    };
    let project = fx.0.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let state = |name: &str, folder: Option<String>| {
        let state = fx.file(&format!("{storage}/{name}/state.vscdb"));
        if let Some(folder) = folder {
            let json = format!("{{\"folder\":\"{folder}\"}}");
            std::fs::write(state.with_file_name("workspace.json"), json).unwrap();
        }
        state
    };
    let gone_dir = fx.0.join("gone");
    let gone = state("gone", Some(uri(&gone_dir)));
    let kept = [
        state("present", Some(uri(&project))),
        state(
            "remote",
            Some("vscode-remote://wsl%2Bubuntu/home/a".to_string()),
        ),
        state("unknown", None),
    ];

    let scan = scan_all(&ctx, &[], &HashSet::new(), |_, _, _| {});
    let item = scan.items.iter().find(|i| i.opt_in.is_some()).unwrap();
    assert_eq!(item.paths, [gone.parent().unwrap()]);
    let mut ignored_later = item.clone();
    let ignored = HashSet::from([normalize_for_match(gone.parent().unwrap())]);
    apply_ignore_list(&mut ignored_later, &ignored);
    assert!(ignored_later.paths.is_empty() && ignored_later.opt_in_labels.is_empty());
    let run = |dry_run| {
        let ids = HashSet::from([item.rule_id.clone()]);
        let services = Services::default();
        clean_selected(
            &ctx,
            &scan.items,
            &ids,
            dry_run,
            false,
            &services,
            None,
            |_, _, _| {},
        )
    };
    // The project came back after the scan, so its state must stay.
    std::fs::create_dir_all(&gone_dir).unwrap();
    run(false);
    assert!(gone.exists());
    std::fs::remove_dir(&gone_dir).unwrap();
    run(false);
    assert!(!gone.exists() && !gone.parent().unwrap().exists());
    assert!(kept.iter().all(|f| f.exists()));
}

#[test]
fn opt_in_respects_the_ignore_list_and_rule_packs_cannot_use_it() {
    let fx = Fixture::new("optinignore");
    let ctx = fx.ctx();
    let key = fx.file("profile/AppData/Local/App/EBWebView/Local State");
    let cookies = fx.file("profile/AppData/Local/App/EBWebView/Default/Cookies");
    let ignored = HashSet::from([normalize_for_match(cookies.parent().unwrap())]);
    assert!(scan_all(&ctx, &[], &ignored, |_, _, _| {}).items.is_empty());

    let pack = "[[rules]]\nid='x'\nname='x'\ntier=1\ntargets=['%LOCALAPPDATA%\\App\\EBWebView']\n";
    assert!(audit_rules_toml(&format!("{pack}opt_in='web_view_profile'\n"), &ctx).is_err());
    clean(&ctx, &parse_rules_toml(pack).unwrap(), &HashSet::new());
    assert!(key.exists() && cookies.exists());
}

#[test]
fn project_finder_needs_a_manifest_and_makes_one_row_per_project() {
    let fx = Fixture::new("projects");
    let ctx = fx.ctx();
    let big = |rel: &str| {
        let path = fx.file(rel);
        std::fs::write(&path, vec![1u8; 11 * 1024 * 1024]).unwrap();
        path
    };
    let modules = big("work/web/shop/node_modules/a/index.js");
    fx.file("work/web/shop/package.json");
    let env = fx.file("work/web/shop/backend/.venv/pyvenv.cfg");
    fx.file("work/web/shop/backend/requirements.txt");
    let small = fx.file("work/tool/target/debug/x");
    fx.file("work/tool/Cargo.toml");
    let kept = [
        fx.file("work/web/shop/src/index.js"),
        fx.file("work/plain/node_modules/a/index.js"),
        fx.file("work/plain/target/result.txt"),
        fx.file("work/lab/.venv/pyvenv.cfg"),
        fx.file("work/editor/resources/app/node_modules/a/index.js"),
        fx.file("work/editor/resources/app/package.json"),
    ];

    let mut rules = embedded(&["project-build-artifacts"]);
    let folder = fx.0.join("work");
    // The same project through two overlapping folders must not be in two rows.
    add_project_folders(&mut rules, &[folder.clone(), folder.join("web")]);
    let mut pack = rules[0].clone();
    pack.id = "my-projects".to_string();
    pack.tier = 1;
    pack.targets = vec![folder.display().to_string()];
    rules.push(pack);

    let (scan, _) = clean(&ctx, &rules, &HashSet::new());
    assert!(scan.items.iter().all(|i| i.tier == 2 && !i.checked_default));
    assert_eq!(scan.items.len(), 2, "one project and the small projects");
    let shop = &scan.items[1];
    assert_eq!(shop.name, r"Build Folders: web\shop");
    assert_eq!(shop.paths.len(), 2);
    assert_eq!(shop.status, "In use, changed 0 day(s) ago");
    assert!(!modules.exists() && !env.exists() && !small.exists());
    for path in kept {
        assert!(path.exists(), "deleted {}", path.display());
    }
}

#[test]
fn project_finder_refuses_folders_with_installed_programs() {
    let fx = Fixture::new("projectroots");
    let ctx = fx.ctx();
    let module = fx.file("profile/AppData/Local/Programs/App/node_modules/a.js");
    fx.file("profile/AppData/Local/Programs/App/package.json");
    let folder = |path: &Path| project_root_problem(path, &ctx).is_some();
    assert!(folder(Path::new(r"D:\")) && folder(Path::new(r"C:\Program Files\x")));
    assert!(folder(&ctx.user_profile) && folder(&fx.0));
    assert!(folder(&ctx.user_profile.join("Documents")));
    assert!(!folder(&ctx.user_profile.join("Projects")));

    let mut rules = embedded(&["project-build-artifacts"]);
    add_project_folders(&mut rules, &[ctx.local_app_data.join("Programs")]);
    let (scan, _) = clean(&ctx, &rules, &HashSet::new());
    assert_eq!(scan.warnings.len(), 1);
    assert!(module.exists());

    let pack = |root: &str| {
        let pack =
            format!("[[rules]]\nid='x'\nname='x'\nresolver='project_builds'\ntargets=['{root}']\n");
        audit_rules_toml(&pack, &ctx).unwrap().blocked_targets.len()
    };
    assert_eq!(
        (pack(r"D:\"), pack("%USERPROFILE%"), pack(r"D:\Work")),
        (1, 1, 0)
    );
}

#[test]
fn shader_caches_are_never_checked_by_default() {
    let fx = Fixture::new("shaders");
    let ctx = fx.ctx();
    for path in [
        "Local/NVIDIA/DXCache/x",
        "LocalLow/NVIDIA/DXCache/x",
        "Local/D3DSCache/x",
    ] {
        fx.file(&format!("profile/AppData/{path}"));
    }
    let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    let scan = scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {});
    let mut found = 0;
    for item in &scan.items {
        for path in &item.paths {
            let path = normalize_for_match(path);
            if path.ends_with("dxcache") || path.ends_with("d3dscache") {
                assert!(item.tier == 2 && !item.checked_default, "{path}");
                found += 1;
            }
        }
    }
    assert_eq!(found, 3);
}

#[test]
fn tool_cache_rules_keep_logins_links_and_installed_files() {
    let fx = Fixture::new("toolcaches");
    let ctx = fx.ctx();
    let local = "profile/AppData/Local";
    let keep = [
        "profile/.cache/huggingface/token".to_string(),
        format!("{local}/pnpm/store/v11/links/a/index.js"),
        format!("{local}/Discord/packages/RELEASES"),
        format!("{local}/Discord/app-1.0.1/Discord.exe"),
        format!("{local}/EpicGamesLauncher/Saved/Config/x.ini"),
        format!("{local}/EpicGamesLauncher/Saved/webcache_1/Local State"),
        "profile/go/bin/tool.exe".to_string(),
        "Program Files (x86)/Steam/steam.exe".to_string(),
        "Program Files (x86)/Steam/steamapps/common/Game/game.exe".to_string(),
        "Program Files (x86)/Steam/steamapps/appmanifest_1.acf".to_string(),
    ]
    .map(|rel| fx.file(&rel));
    let tier_1 = [
        format!("{local}/go-build/00/x"),
        format!("{local}/node-gyp/Cache/22.0.0/x"),
        format!("{local}/Yarn/Cache/v6/x"),
        format!("{local}/JetBrains/Transient/x"),
        format!("{local}/CrashDumps/app.dmp"),
        format!("{local}/EpicGamesLauncher/Saved/webcache_1/Cache/x"),
        "ProgramData/USOShared/Logs/System/x.etl".to_string(),
        "Program Files (x86)/Steam/logs/x.txt".to_string(),
        "Program Files (x86)/Steam/dumps/x.dmp".to_string(),
    ]
    .map(|rel| fx.file(&rel));
    let tier_2 = [
        "profile/.cache/huggingface/hub/models--a/x".to_string(),
        "profile/.cache/puppeteer/chrome/x".to_string(),
        "profile/go/pkg/mod/a@v1/x".to_string(),
        format!("{local}/pnpm/store/v11/files/00/x"),
        format!("{local}/pnpm/store/v11/index.db"),
        format!("{local}/Cypress/Cache/13.0.0/x"),
        format!("{local}/Discord/packages/Discord-1.0.1-full.nupkg"),
        format!("{local}/UnrealEngine/Common/DerivedDataCache/x"),
        format!("{local}/Unity/cache/upm/x"),
        "profile/AppData/Roaming/Adobe/Common/Media Cache Files/x".to_string(),
        "Program Files (x86)/Steam/steamapps/shadercache/1/x".to_string(),
    ]
    .map(|rel| fx.file(&rel));

    let rules = embedded(&[
        "windows-update-logs",
        "app-crash-dumps",
        "go-build-cache",
        "node-gyp-cache",
        "yarn-cache",
        "jetbrains-transient",
        "epic-launcher-webcache",
        "steam-logs",
        "steam-shader-cache",
        "huggingface-models",
        "go-module-cache",
        "pnpm-store",
        "test-browsers",
        "discord-installer-packages",
        "adobe-media-cache",
        "game-engine-caches",
    ]);
    let elevated = UserContext {
        is_elevated: true,
        ..ctx
    };
    let (scan, _) = clean(&elevated, &rules, &HashSet::new());
    for (files, tier) in [(&tier_1[..], 1), (&tier_2[..], 2)] {
        for file in files {
            let item = scan
                .items
                .iter()
                .find(|i| i.opt_in.is_none() && i.paths.iter().any(|p| file.starts_with(p)));
            let item = item.unwrap_or_else(|| panic!("no rule for {}", file.display()));
            assert_eq!(item.tier, tier, "{}", file.display());
            assert!(tier == 1 || !item.checked_default);
            assert!(!file.exists(), "not cleaned: {}", file.display());
        }
    }
    for file in keep {
        assert!(file.exists(), "deleted {}", file.display());
    }
}

#[test]
fn project_folder_check_sees_through_an_aliased_profile() {
    let fx = Fixture::new("aliasroots");
    fx.file("real/profile/AppData/Local/x");
    fx.file("real/profile/Documents/x");
    fx.file("real/profile/Projects/x");
    let (real, link) = (fx.0.join("real"), fx.0.join("link"));
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&link, &real])
        .output()
        .unwrap();
    assert!(made.status.success());
    let results = [(&link, &real), (&real, &link)].map(|(profile_root, chosen_root)| {
        let ctx = UserContext::synthetic_for_test(profile_root);
        [
            "profile",
            r"profile\AppData\Local",
            r"profile\Documents",
            r"profile\Projects",
        ]
        .map(|dir| project_root_problem(&chosen_root.join(dir), &ctx).is_some())
    });
    // The chosen folder can also be a link itself.
    let direct = fx.0.join("direct");
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&direct, &real.join("profile")])
        .output()
        .unwrap();
    assert!(made.status.success());
    let ctx = UserContext::synthetic_for_test(&real);
    let direct_refused = project_root_problem(&direct, &ctx).is_some();
    let _ = std::fs::remove_dir(&direct);
    let _ = std::fs::remove_dir(&link);
    assert!(direct_refused);
    assert_eq!(results, [[true, true, true, false]; 2]);
}

#[test]
fn personal_rule_covers_only_its_folder_and_needs_a_choice() {
    let fx = Fixture::new("personalrule");
    let ctx = fx.ctx();
    let cache = fx.file("data/100% %TEMP% cache/a/x");
    let neighbour = fx.file("data/other/x");
    let folder = cache.parent().unwrap().parent().unwrap();
    let state = fx.0.join("state");
    let rules = || load_rules_layered_all(None, &state).unwrap();

    let rule = draft_personal_rule(folder, &rules(), &ctx).unwrap();
    assert_eq!(rule.tier, 2);
    assert!(rule.id.starts_with("my-") && rule.id.ends_with("-100-temp-cache"));
    install_rule_pack(&state, &rule_pack_toml(vec![rule.clone()]).unwrap(), &ctx).unwrap();
    let again = draft_personal_rule(folder, &rules(), &ctx);
    assert!(again.unwrap_err().contains("already covers"));

    // Another folder whose name gives the same id must not replace the first rule.
    let twin = fx.file("data/100 TEMP cache/x");
    let second = draft_personal_rule(twin.parent().unwrap(), &rules(), &ctx).unwrap();
    assert_eq!(second.id, format!("{}-2", rule.id));

    let mut mine = rules();
    mine.retain(|r| r.id == rule.id);
    let (scan, _) = clean(&ctx, &mine, &HashSet::new());
    assert_eq!(scan.items.len(), 1);
    assert!(!scan.items[0].checked_default);
    assert!(!cache.exists() && folder.exists() && neighbour.exists() && twin.exists());
}

#[test]
fn personal_rule_refuses_protected_folders_and_warns_about_content() {
    let fx = Fixture::new("personalcheck");
    let ctx = fx.ctx();
    fx.file("profile/Documents/x");
    for folder in [
        ctx.user_profile.clone(),
        ctx.user_profile.join("Documents"),
        PathBuf::from(r"C:\\"),
    ] {
        assert!(draft_personal_rule(&folder, &[], &ctx).is_err());
    }

    let limit = std::time::Duration::from_secs(10);
    fx.file("plain/a/x.bin");
    assert!(inspect_folder(&fx.0.join("plain"), limit)
        .warnings()
        .is_empty());
    for file in [
        "app.exe",
        "a/photo.JPG",
        "a/cv.docx",
        "a/chat.db",
        "vm.vdi",
        "world/r.0.0.mca",
    ] {
        fx.file(&format!("mixed/{file}"));
    }
    fx.file("mixed/code/.git/HEAD");
    let content = inspect_folder(&fx.0.join("mixed"), limit);
    assert_eq!(content.warnings().len(), 7, "{content:?}");
}
