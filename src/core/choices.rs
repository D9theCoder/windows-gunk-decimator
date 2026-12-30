//! What the user selected or cleared in the list. Only a difference from the default is kept, so that
//! new items and new defaults still work.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::core::rules::Rule;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub on: bool,
    /// The folders and the safety level that the user saw, see [`mark_of`].
    pub rule: String,
    /// The files and folders inside the item that the user chose. Empty means everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub part: Vec<PathBuf>,
}

/// The key is the id of the item, which is the same in each scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Choices(BTreeMap<String, Choice>);

/// The mark of an item inside Linux or Docker. No rule file can change what it cleans.
pub const LINUX_MARK: &str = "linux";

/// Changes if the rule cleans other folders or has another safety level.
pub fn mark_of(rule: &Rule) -> String {
    // FNV-1a. The hasher of the standard library can change with each version of Rust.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut add = |bytes: &[u8]| {
        for byte in bytes {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    add(&[rule.tier]);
    add(format!("{:?}", rule.resolver).as_bytes());
    for target in &rule.targets {
        add(b"\n");
        add(target.to_lowercase().as_bytes());
    }
    format!("{hash:016x}")
}

/// The id of the rule that found an item. Some rules make an item for each folder, with the id
/// `rule:folder`.
pub fn rule_of<V>(item_id: &str, rules: &HashMap<String, V>) -> Option<String> {
    if rules.contains_key(item_id) {
        return Some(item_id.to_string());
    }
    item_id
        .match_indices(':')
        .map(|(at, _)| &item_id[..at])
        .find(|id| rules.contains_key(*id))
        .map(str::to_string)
}

impl Choices {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn get(&self, item_id: &str, mark: &str) -> Option<bool> {
        let choice = self.0.get(item_id)?;
        (choice.rule == mark).then_some(choice.on)
    }

    pub fn set(&mut self, item_id: &str, mark: &str, on: bool, default: bool) {
        let part = self.part(item_id, mark).to_vec();
        self.put(item_id, mark, on, default, part);
    }

    fn put(&mut self, item_id: &str, mark: &str, on: bool, default: bool, part: Vec<PathBuf>) {
        if on == default && part.is_empty() {
            self.0.remove(item_id);
            return;
        }
        let rule = mark.to_string();
        self.0
            .insert(item_id.to_string(), Choice { on, rule, part });
    }

    /// The chosen part of the item. Empty means everything.
    pub fn part(&self, item_id: &str, mark: &str) -> &[PathBuf] {
        match self.0.get(item_id) {
            Some(choice) if choice.rule == mark => &choice.part,
            _ => &[],
        }
    }

    pub fn set_part(
        &mut self,
        item_id: &str,
        mark: &str,
        on: bool,
        default: bool,
        part: Vec<PathBuf>,
    ) {
        self.put(item_id, mark, on, default, part);
    }

    /// Forgets the choices for rules that are gone or have changed. `marks` has all rules, also those
    /// that are off. Returns `true` if something changed.
    pub fn drop_outdated(&mut self, marks: &HashMap<String, String>) -> bool {
        let before = self.0.len();
        self.0.retain(|id, choice| {
            choice.rule == LINUX_MARK
                || rule_of(id, marks).is_some_and(|rule| marks.get(&rule) == Some(&choice.rule))
        });
        self.0.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::rules::{parse_rules_toml, EMBEDDED_RULES_TOML};

    fn marks(rules: &[Rule]) -> HashMap<String, String> {
        rules.iter().map(|r| (r.id.clone(), mark_of(r))).collect()
    }

    #[test]
    fn only_a_difference_from_the_default_is_kept() {
        let mut choices = Choices::default();
        choices.set("a", "m", true, true);
        choices.set("b", "m", false, true);
        choices.set("c", "m", true, false);
        assert_eq!(choices.0.len(), 2);
        assert_eq!(choices.get("a", "m"), None);
        assert_eq!(choices.get("b", "m"), Some(false));
        assert_eq!(choices.get("c", "m"), Some(true));
        assert_eq!(choices.get("c", "other"), None);
        choices.set("linux:Ubuntu:npm", LINUX_MARK, false, true);
        assert!(!choices.drop_outdated(&HashMap::from([
            ("b".to_string(), "m".to_string()),
            ("c".to_string(), "m".to_string()),
        ])));
        choices.set("linux:Ubuntu:npm", LINUX_MARK, true, true);
        choices.set("c", "m", false, false);
        assert_eq!(choices.0.len(), 1);

        let text = serde_json::to_string(&choices).unwrap();
        assert_eq!(text, r#"{"b":{"on":false,"rule":"m"}}"#);
        assert_eq!(serde_json::from_str::<Choices>(&text).unwrap(), choices);
    }

    #[test]
    fn a_chosen_part_survives_a_change_of_the_check() {
        let part = vec![PathBuf::from(r"C:\models\one")];
        let mut choices = Choices::default();
        choices.set_part("a", "m", true, false, part.clone());
        choices.set("a", "m", false, false);
        assert_eq!(choices.get("a", "m"), Some(false));
        assert_eq!(choices.part("a", "m"), part);
        assert!(choices.part("a", "other").is_empty());
        let text = serde_json::to_string(&choices).unwrap();
        assert_eq!(serde_json::from_str::<Choices>(&text).unwrap(), choices);
        choices.set_part("a", "m", false, false, Vec::new());
        assert!(choices.is_empty());
    }

    #[test]
    fn other_folders_or_another_safety_level_forget_the_choice() {
        let rules = parse_rules_toml(EMBEDDED_RULES_TOML).unwrap();
        let id = rules[0].id.clone();
        let item = format!(r"{id}:c:\projects\x");
        let mut choices = Choices::default();
        for key in [&id, &item] {
            choices.set(key, &mark_of(&rules[0]), true, false);
        }
        choices.set("gone", "m", true, false);

        let mut same = rules.clone();
        same[0].name = "Another name".into();
        same[0].min_age_hours += 1;
        same[0].enabled = false;
        assert!(choices.drop_outdated(&marks(&same)));
        assert_eq!(choices.0.len(), 2, "only the rule that is gone");
        assert!(!choices.drop_outdated(&marks(&same)));

        for change in [
            |r: &mut Rule| r.tier = 3 - r.tier,
            |r: &mut Rule| r.targets.push(r"C:\More".into()),
        ] {
            let mut other = rules.clone();
            change(&mut other[0]);
            let mut choices = choices.clone();
            assert!(choices.drop_outdated(&marks(&other)));
            assert!(choices.is_empty());
        }
    }
}
