//! Rule files: small changes to built-in rules, complete rules of the user, and what a save keeps.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use windows_gunk_decimator::core::context::UserContext;
use windows_gunk_decimator::core::rule_store::{
    Origin, RuleEntry, RuleOverride, RuleStore, StoreError, OVERRIDES_FILE,
};
use windows_gunk_decimator::core::rules::{
    load_rules_layered_all, parse_rules_toml, Rule, EMBEDDED_RULES_TOML, EXTERNAL_RULES_FILE,
};
use windows_gunk_decimator::core::system::UserState;

const TEMP: &str = "windows-user-temp";

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("wgd-store-{label}-{}-{number}", std::process::id());
        let root = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn store(&self) -> RuleStore {
        RuleStore::new(None, &self.0)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).unwrap();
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

fn embedded(id: &str) -> Rule {
    let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
    rules.into_iter().find(|r| r.id == id).unwrap()
}

fn entry(store: &RuleStore, id: &str) -> RuleEntry {
    let all = store.load().unwrap();
    all.into_iter().find(|e| e.rule.id == id).unwrap()
}

fn own(id: &str) -> Rule {
    let text = format!("[[rules]]\nid = '{id}'\nname = 'Own {id}'\ntargets = ['C:\\{id}']");
    parse_rules_toml(&text).unwrap().remove(0)
}

#[test]
fn a_small_change_keeps_everything_else_of_the_built_in_rule() {
    let folder = Folder::new("small");
    let store = folder.store();
    let change = RuleOverride {
        min_age_hours: Some(72),
        keep: vec![r"%TEMP%\keep".into()],
        ..RuleOverride::new(TEMP)
    };
    let none = RuleOverride::new(TEMP);
    store
        .save_override(change.clone(), &none, &folder.ctx())
        .unwrap();

    let text = folder.read(OVERRIDES_FILE);
    assert!(text.contains("min_age_hours = 72") && !text.contains("enabled ="));
    assert!(!text.contains("targets"), "{text}");
    assert!(!folder.0.join(EXTERNAL_RULES_FILE).exists());

    let base = embedded(TEMP);
    let changed = entry(&store, TEMP);
    let mut exclude = base.exclude.clone();
    exclude.push(r"%TEMP%\keep".into());
    let wanted = Rule {
        min_age_hours: 72,
        exclude,
        ..base.clone()
    };
    assert_eq!(changed.rule, wanted);
    assert!(changed.is_changed() && !changed.is_own());

    // The same value as the built-in rule is not a change.
    let back = RuleOverride {
        min_age_hours: Some(base.min_age_hours),
        ..RuleOverride::new(TEMP)
    };
    store.save_override(back, &change, &folder.ctx()).unwrap();
    assert_eq!(entry(&store, TEMP).rule, base);
    assert!(!entry(&store, TEMP).is_changed());

    store.set_enabled("npm-cache", false).unwrap();
    assert!(!entry(&store, "npm-cache").rule.enabled);
    store.reset("npm-cache").unwrap();
    assert_eq!(entry(&store, "npm-cache").rule, embedded("npm-cache"));
}

#[test]
fn an_override_cannot_remove_a_built_in_exclusion_or_change_another_field() {
    let mut rule = embedded("npm-cache");
    rule.exclude = vec![r"%LOCALAPPDATA%\important".into()];
    let change = RuleOverride {
        keep: vec![
            r"%LOCALAPPDATA%\important".into(),
            r"%LOCALAPPDATA%\more".into(),
        ],
        ..RuleOverride::new("npm-cache")
    };
    change.apply(&mut rule);
    assert_eq!(
        rule.exclude,
        [r"%LOCALAPPDATA%\important", r"%LOCALAPPDATA%\more"]
    );

    let folder = Folder::new("fields");
    for field in ["targets = ['C:\\Windows']", "exclude = []", "tier = 1"] {
        folder.write(
            OVERRIDES_FILE,
            &format!("[[overrides]]\nid = '{TEMP}'\n{field}"),
        );
        assert!(folder.store().load().is_err(), "{field}");
    }
    folder.write(OVERRIDES_FILE, "");
    let relative = RuleOverride {
        keep: vec!["relative".into()],
        ..RuleOverride::new(TEMP)
    };
    let none = RuleOverride::new(TEMP);
    let saved = folder.store().save_override(relative, &none, &folder.ctx());
    assert!(matches!(saved, Err(StoreError::Failed(_))));
}

#[test]
fn a_complete_rule_in_the_old_file_still_replaces_a_built_in_rule() {
    let folder = Folder::new("replace");
    let store = folder.store();
    store.set_enabled("npm-cache", false).unwrap();
    folder.write(
        EXTERNAL_RULES_FILE,
        "[[rules]]\nid = 'npm-cache'\nname = 'Mine'\ntargets = ['C:\\x']\n",
    );
    let mine = entry(&store, "npm-cache");
    assert_eq!(
        (mine.rule.name.as_str(), mine.rule.enabled),
        ("Mine", true),
        "a small change must not reach a complete rule"
    );
    assert!(mine.rule.process_check.is_empty() && mine.rule.exclude.is_empty());
    let replaces = Origin::Own {
        replaces_built_in: true,
    };
    assert_eq!(mine.origin, replaces);
    // Without the rule of the user, the built-in one is back, with its small change.
    store.delete_rule(&mine.rule).unwrap();
    let back = entry(&store, "npm-cache");
    assert!(!back.is_own() && !back.rule.enabled);
}

#[test]
fn saving_one_rule_keeps_comments_order_and_fields_of_the_others() {
    let folder = Folder::new("comments");
    let text = r#"# My own notes about this file.

# This comment is about the first rule.
[[rules]]
id = "first"          # a comment in the line
name = "First"
targets = ['C:\first']
notes = """
[[rules]]
is only text here
"""

# This comment is about the second rule.
[[rules]]
id = "second"
name = "Second"
targets = ['C:\second']
service_hook = ["bits"]
shared_files = true
requires_admin = true
"#;
    folder.write(EXTERNAL_RULES_FILE, text);
    let store = folder.store();
    let opened = entry(&store, "second").rule;
    let renamed = Rule {
        name: "New name".into(),
        ..opened.clone()
    };
    store
        .save_rule(&renamed, Some(&opened), &folder.ctx())
        .unwrap();
    store.save_rule(&own("third"), None, &folder.ctx()).unwrap();

    let saved = folder.read(EXTERNAL_RULES_FILE);
    let first_part = &text[..text.find("# This comment is about the second").unwrap()];
    assert!(saved.starts_with(first_part), "{saved}");
    assert!(saved.contains("# This comment is about the second rule."));
    let second = entry(&store, "second").rule;
    assert_eq!(second, renamed);
    assert!(second.shared_files && second.requires_admin && second.service_hook == ["bits"]);
    let backup = folder.read(&format!("{EXTERNAL_RULES_FILE}.bak"));
    assert!(backup.contains("New name") && !backup.contains("third"));

    store.delete_rule(&second).unwrap();
    let ids: Vec<String> = parse_rules_toml(&folder.read(EXTERNAL_RULES_FILE))
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, ["first", "third"]);
    assert!(folder
        .read(EXTERNAL_RULES_FILE)
        .contains("# My own notes about this file."));
}

#[test]
fn another_form_of_the_file_is_rewritten_without_a_loss_of_rules() {
    let folder = Folder::new("inline");
    folder.write(
        EXTERNAL_RULES_FILE,
        "rules = [{ id = 'a', name = 'A', targets = ['C:\\a'] }]",
    );
    let store = folder.store();
    store.save_rule(&own("b"), None, &folder.ctx()).unwrap();
    let saved = parse_rules_toml(&folder.read(EXTERNAL_RULES_FILE)).unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1], own("b"));
}

#[test]
fn an_invalid_file_is_reported_and_never_overwritten() {
    let folder = Folder::new("invalid");
    let store = folder.store();
    for (name, broken) in [
        (EXTERNAL_RULES_FILE, "[[rules]]\nid = 'x'\nname ="),
        (
            EXTERNAL_RULES_FILE,
            "[[rules]]\nid = 'x'\nname = 'x'\nexcludes = []",
        ),
        (OVERRIDES_FILE, "[[overrides]]\nid = 5"),
    ] {
        folder.write(name, broken);
        let error = store.load().unwrap_err();
        assert!(error.contains(name), "{error}");
        assert!(store.save_rule(&own("new"), None, &folder.ctx()).is_err());
        assert!(store.set_enabled(TEMP, false).is_err());
        assert!(store.reset(TEMP).is_err() || name == EXTERNAL_RULES_FILE);
        assert!(load_rules_layered_all(None, &folder.0).is_err());
        assert_eq!(folder.read(name), broken);
        std::fs::remove_file(folder.0.join(name)).unwrap();
    }
}

#[test]
fn a_change_on_the_disk_during_an_edit_is_not_lost() {
    let folder = Folder::new("conflict");
    let store = folder.store();
    store.save_rule(&own("a"), None, &folder.ctx()).unwrap();
    store.save_rule(&own("b"), None, &folder.ctx()).unwrap();
    let opened = entry(&store, "a").rule;

    // Another program adds a rule and changes "b". Both stay.
    let mut text = folder.read(EXTERNAL_RULES_FILE).replace("Own b", "Other b");
    text.push_str("\n[[rules]]\nid = 'c'\nname = 'C'\ntargets = ['C:\\c']\n");
    folder.write(EXTERNAL_RULES_FILE, &text);
    let mine = Rule {
        name: "Mine".into(),
        ..opened.clone()
    };
    store
        .save_rule(&mine, Some(&opened), &folder.ctx())
        .unwrap();
    assert_eq!(entry(&store, "a").rule.name, "Mine");
    assert_eq!(entry(&store, "b").rule.name, "Other b");
    assert_eq!(entry(&store, "c").rule.name, "C");

    // The same rule changed: the store refuses, and nothing changes.
    let before = folder.read(EXTERNAL_RULES_FILE);
    assert!(matches!(
        store.save_rule(&own("a"), Some(&opened), &folder.ctx()),
        Err(StoreError::Changed)
    ));
    assert!(matches!(
        store.save_rule(&own("c"), None, &folder.ctx()),
        Err(StoreError::Changed)
    ));
    assert!(matches!(
        store.delete_rule(&opened),
        Err(StoreError::Changed)
    ));
    assert_eq!(folder.read(EXTERNAL_RULES_FILE), before);

    let opened = RuleOverride::new(TEMP);
    store.set_enabled(TEMP, false).unwrap();
    let change = RuleOverride {
        min_age_hours: Some(1),
        ..opened.clone()
    };
    let saved = store.save_override(change, &opened, &folder.ctx());
    assert!(matches!(saved, Err(StoreError::Changed)));
}

#[test]
fn files_beside_the_program_are_read_and_can_be_changed() {
    let (exe, state) = (Folder::new("exe"), Folder::new("state"));
    exe.write(
        OVERRIDES_FILE,
        &format!("[[overrides]]\nid = '{TEMP}'\nenabled = false\nmin_age_hours = 6"),
    );
    exe.write(
        EXTERNAL_RULES_FILE,
        "[[rules]]\nid = 'a'\nname = 'A'\ntargets = ['C:\\a']",
    );
    let store = RuleStore::new(Some(&exe.0), &state.0);
    assert_eq!(entry(&store, TEMP).rule.min_age_hours, 6);
    store.set_enabled(TEMP, true).unwrap();
    let temp = entry(&store, TEMP).rule;
    assert!(temp.enabled && temp.min_age_hours == 6);
    store.reset(TEMP).unwrap();
    assert_eq!(entry(&store, TEMP).rule, embedded(TEMP));

    store.set_enabled("a", false).unwrap();
    assert!(!entry(&store, "a").rule.enabled);
    store.delete_rule(&entry(&store, "a").rule).unwrap();
    assert!(store.load().unwrap().iter().all(|e| e.rule.id != "a"));
}

#[test]
fn small_changes_decide_the_state_folder_like_the_other_files() {
    let folder = Folder::new("place");
    let mut ctx = folder.ctx();
    let exe = folder.0.join("exe");
    std::fs::create_dir_all(&exe).unwrap();
    std::fs::write(exe.join(OVERRIDES_FILE), "").unwrap();
    for elevated in [false, true] {
        ctx.is_elevated = elevated;
        assert_eq!(UserState::resolve_state_dir(Some(&exe), &ctx), exe);
    }
}

#[test]
fn a_blocked_pack_changes_nothing() {
    let folder = Folder::new("blocked");
    let store = folder.store();
    let pack = "[[rules]]\nid = 'x'\nname = 'X'\ntargets = ['%USERPROFILE%\\Documents']";
    assert!(store.install_pack(pack, &folder.ctx(), |_| true).is_err());
    assert!(!store.rules_path().exists());

    // The user can keep an own rule that the pack would replace.
    store.save_rule(&own("a"), None, &folder.ctx()).unwrap();
    let pack = "[[rules]]\nid = 'a'\nname = 'Pack'\ntargets = ['C:\\a']\n\
                [[rules]]\nid = 'b'\nname = 'Pack'\ntargets = ['C:\\b']";
    store
        .install_pack(pack, &folder.ctx(), |r| r.id != "a")
        .unwrap();
    assert_eq!(entry(&store, "a").rule, own("a"));
    assert_eq!(entry(&store, "b").rule.name, "Pack");
}
