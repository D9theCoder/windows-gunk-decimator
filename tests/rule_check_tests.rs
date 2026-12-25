//! What the rule editor checks: the Hard Blocklist, the paths to keep, and the time limit.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::engine::test_rule;
use windows_gunk_decimator::core::personal_rule::new_rule_id;
use windows_gunk_decimator::core::rule_check::{check_content, check_rule, Field, Level};
use windows_gunk_decimator::core::rule_store::RuleStore;
use windows_gunk_decimator::core::rules::{parse_rules_toml, Rule, EMBEDDED_RULES_TOML};

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("wgd-check-{label}-{}-{number}", std::process::id());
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

fn rule(targets: &[&str]) -> Rule {
    let text = "[[rules]]\nid = 'my-x'\nname = 'X'";
    Rule {
        targets: targets.iter().map(|t| t.to_string()).collect(),
        ..parse_rules_toml(text).unwrap().remove(0)
    }
}

fn levels(rule: &Rule, ctx: &UserContext) -> Vec<(Field, Level)> {
    let found = check_rule(rule, ctx);
    found.into_iter().map(|f| (f.field, f.level)).collect()
}

#[test]
fn protected_folders_are_refused_with_a_reason_and_never_saved() {
    let folder = Folder::new("blocked");
    let ctx = folder.ctx();
    let store = RuleStore::new(None, &folder.0);
    for target in [
        r"%USERPROFILE%\Documents",
        r"%USERPROFILE%",
        r"%WINDIR%\System32",
        r"%USERPROFILE%\*",
        r"%LOCALAPPDATA%\x\..\..\y",
        r"relative\folder",
    ] {
        let rule = rule(&[r"%LOCALAPPDATA%\Vendor\Cache", target]);
        let found = check_rule(&rule, &ctx);
        assert!(
            found.iter().any(|f| f.field == Field::Targets
                && f.level == Level::Error
                && f.text.contains(target)),
            "{target}: {found:?}"
        );
        assert!(store.save_rule(&rule, None, &ctx).is_err(), "{target}");
    }
    assert!(!store.rules_path().exists());
}

#[test]
fn a_normal_rule_has_no_findings_and_mistakes_name_their_field() {
    let folder = Folder::new("fields");
    let ctx = folder.ctx();
    let good = rule(&[r"%LOCALAPPDATA%\Vendor\Cache"]);
    assert_eq!(levels(&good, &ctx), []);

    let check = |change: &dyn Fn(&mut Rule), field, level| {
        let mut rule = good.clone();
        change(&mut rule);
        assert_eq!(levels(&rule, &ctx), [(field, level)], "{rule:?}");
    };
    check(&|r| r.name = " ".into(), Field::Name, Level::Error);
    check(&|r| r.targets.clear(), Field::Targets, Level::Error);
    check(
        &|r| r.exclude = vec!["keep".into()],
        Field::Keep,
        Level::Error,
    );
    let elsewhere = r"%LOCALAPPDATA%\Other".to_string();
    check(
        &|r| r.exclude = vec![elsewhere.clone()],
        Field::Keep,
        Level::Warning,
    );
    check(&|r| r.tier = 1, Field::Tier, Level::Warning);
    check(
        &|r| r.process_check = vec!["chrome".into()],
        Field::Programs,
        Level::Warning,
    );
    check(
        &|r| r.service_hook = vec!["windefend".into()],
        Field::Services,
        Level::Error,
    );
    check(&|r| r.min_age_hours = u32::MAX, Field::Age, Level::Error);

    let mut inside = good.clone();
    inside.exclude = vec![r"%LOCALAPPDATA%\*\Cache\pinned".into()];
    assert_eq!(levels(&inside, &ctx), []);
}

#[test]
fn a_short_limit_on_a_temporary_folder_gives_a_warning() {
    let folder = Folder::new("age");
    let ctx = folder.ctx();
    let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    let temp = rules.into_iter().find(|r| r.id == "windows-user-temp");
    let mut temp = temp.unwrap();
    let warns = |rule: &Rule| levels(rule, &ctx).contains(&(Field::Age, Level::Warning));
    assert!(!warns(&temp));
    for hours in [0, 1, 6, 23] {
        temp.min_age_hours = hours;
        assert!(warns(&temp), "{hours}");
    }
    assert!(!warns(&rule(&[r"%LOCALAPPDATA%\Vendor\Cache"])));
}

#[test]
fn the_content_check_and_the_test_only_read() {
    let folder = Folder::new("content");
    let ctx = folder.ctx();
    let cache = ctx.local_app_data.join(r"Vendor\Cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("report.docx"), [0u8; 500]).unwrap();
    std::fs::write(cache.join("a.bin"), [0u8; 700]).unwrap();
    let mut rule = rule(&[r"%LOCALAPPDATA%\Vendor\Cache", r"%LOCALAPPDATA%\Missing"]);
    rule.enabled = false;

    let found = check_content(&rule, &ctx, Duration::from_secs(5));
    let has = |text: &str| found.iter().any(|f| f.text.contains(text));
    assert!(has("1 document") && has("Missing"), "{found:?}");

    let (none, go) = (HashSet::new(), AtomicBool::new(false));
    let items = test_rule(&ctx, &rule, &[], &none, &go).unwrap();
    assert_eq!((items[0].bytes, items[0].files), (1200, 2));
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2);
    let stopped = test_rule(&ctx, &rule, &[], &none, &AtomicBool::new(true)).unwrap();
    assert_eq!(stopped[0].bytes, 0);
}

#[test]
fn a_new_id_is_readable_and_unique() {
    let taken = ["my-my-cache", "my-cache", "my-cache-2"];
    let id = |name: &str| new_rule_id(name, taken.iter().copied());
    assert_eq!(id("My Cache"), "my-cache-3");
    assert_eq!(id("Old Logs (work)"), "my-old-logs-work");
    assert_eq!(id("\u{65e5}\u{672c}"), "my-rule");
}
