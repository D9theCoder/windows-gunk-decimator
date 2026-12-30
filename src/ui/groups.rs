//! The simple view of the list: a few plain groups instead of the technical categories. A group is
//! one line with a check box. A click opens it and shows its items.

use std::cmp::Ordering;

use super::{SortOrder, UiRow, COL_NAME, COL_SIZE};
use crate::core::engine::counted_twice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    Windows,
    Browsers,
    Apps,
    Games,
    Developer,
    Linux,
    Agents,
    Personal,
    Own,
    LargeFolders,
}

pub const GROUPS: [Group; 10] = [
    Group::Windows,
    Group::Browsers,
    Group::Apps,
    Group::Games,
    Group::Developer,
    Group::Linux,
    Group::Agents,
    Group::Personal,
    Group::Own,
    Group::LargeFolders,
];

impl Group {
    /// `category` is the technical name in a rule.
    pub fn of(category: &str) -> Self {
        match category {
            "System" => Self::Windows,
            "Browser" => Self::Browsers,
            "Gaming" | "GPU" => Self::Games,
            "Dev" | "IDE" | "Versions" | "WSL" => Self::Developer,
            "Linux" => Self::Linux,
            "AI agents" => Self::Agents,
            "User" | "Personal" => Self::Personal,
            "Custom" => Self::Own,
            "Radar" => Self::LargeFolders,
            // Rule packs can use any name.
            _ => Self::Apps,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Browsers => "Browsers",
            Self::Apps => "Apps",
            Self::Games => "Games",
            Self::Developer => "Developer tools",
            Self::Linux => "Linux and Docker",
            Self::Agents => "AI coding agents",
            Self::Personal => "Your own files",
            Self::Own => "Your own rules",
            Self::LargeFolders => "Large folders",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::Windows => "Temporary files, previews, and old updates",
            Self::Browsers => "Saved copies of websites",
            Self::Apps => "Temporary files of your apps",
            Self::Games => "Files of game launchers and the graphics card",
            Self::Developer => "Only if you write software",
            Self::Linux => "Inside WSL and Docker. No Recycle Bin",
            Self::Agents => "Temporary files and logs. Your chats stay",
            Self::Personal => "Look at each item before you delete it",
            Self::Own => "Folders that you added",
            Self::LargeFolders => "Found by the Disk map. Only for information",
        }
    }
}

/// What the check box of a group shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Every item needs a review, so a click on the group must not check them.
    None,
    Empty,
    Partly,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupLine {
    pub group: Group,
    pub items: usize,
    pub safe: u64,
    pub review: u64,
    pub read_only: u64,
    pub checked: usize,
    pub check: Check,
    pub open: bool,
}

impl GroupLine {
    fn of<'a>(group: Group, rows: impl Iterator<Item = &'a UiRow> + Clone, open: bool) -> Self {
        let mut line = Self {
            group,
            items: 0,
            safe: 0,
            review: 0,
            read_only: 0,
            checked: 0,
            check: Check::None,
            open,
        };
        let (mut choices, mut chosen) = (0, 0);
        for row in rows.clone() {
            line.items += 1;
            line.checked += usize::from(row.checked);
            let bytes = match (row.read_only, row.tier) {
                (true, _) => &mut line.read_only,
                (_, 1) => &mut line.safe,
                _ => &mut line.review,
            };
            *bytes = bytes.saturating_add(row.bytes);
            choices += usize::from(row.is_safe_choice);
            chosen += usize::from(row.is_safe_choice && row.checked);
        }
        for (_, bytes, item) in counted_twice(rows.filter_map(|r| r.scan_item.as_ref())) {
            let total = if item.tier == 1 {
                &mut line.safe
            } else {
                &mut line.review
            };
            *total = total.saturating_sub(bytes);
        }
        line.check = match (choices, line.checked) {
            (0, 0) => Check::None,
            (_, 0) => Check::Empty,
            _ if choices > 0 && chosen == choices => Check::Full,
            _ => Check::Partly,
        };
        line
    }

    pub fn is_read_only(&self) -> bool {
        self.safe == 0 && self.review == 0 && self.read_only > 0
    }

    pub fn bytes(&self) -> u64 {
        if self.is_read_only() {
            self.read_only
        } else {
            self.safe.saturating_add(self.review)
        }
    }

    pub fn safety(&self) -> &'static str {
        match (self.safe, self.review) {
            _ if self.is_read_only() => LOOK_ONLY,
            (0, 1..) => REVIEW,
            (1.., 1..) => "Mixed",
            _ => SAFE,
        }
    }

    pub fn count(&self) -> String {
        let items = if self.items == 1 { "item" } else { "items" };
        format!("{} {items}", self.items)
    }

    /// The name with the state, because screen readers do not see the arrow and the box.
    pub fn spoken(&self) -> String {
        let open = if self.open { "open" } else { "closed" };
        let mut text = format!("{}, {}, {open}", self.group.name(), self.count());
        if self.checked > 0 {
            text.push_str(&format!(", {} selected", self.checked));
        }
        text
    }
}

pub const SAFE: &str = "Safe";
pub const REVIEW: &str = "Review";
pub const LOOK_ONLY: &str = "Look only";

/// One line of the list. A row is an index into the master rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Group(GroupLine),
    Row(usize),
}

/// Puts the sorted and filtered rows into their groups. Only open groups show their rows.
pub fn compute_lines(
    rows: &[UiRow],
    visible: &[usize],
    open: &[Group],
    sort: SortOrder,
) -> Vec<Line> {
    let members = |group: Group| {
        let indices = visible.iter().copied();
        indices.filter(move |&i| rows[i].group == group)
    };
    let mut groups: Vec<GroupLine> = GROUPS
        .into_iter()
        .filter(|&group| members(group).next().is_some())
        .map(|group| {
            let rows = members(group).map(|i| &rows[i]);
            GroupLine::of(group, rows, open.contains(&group))
        })
        .collect();
    let order = |ordering: Ordering| {
        if sort.ascending {
            ordering
        } else {
            ordering.reverse()
        }
    };
    groups.sort_by(|a, b| {
        // Information is not something to clean, so it is always at the end.
        let last = a.is_read_only().cmp(&b.is_read_only());
        last.then_with(|| match sort.column {
            COL_NAME => order(a.group.name().cmp(b.group.name())),
            COL_SIZE => order(a.bytes().cmp(&b.bytes())),
            _ => b.bytes().cmp(&a.bytes()),
        })
    });
    let mut lines = Vec::new();
    for line in groups {
        let (group, open) = (line.group, line.open);
        lines.push(Line::Group(line));
        if open {
            lines.extend(members(group).map(Line::Row));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use crate::core::rules::{parse_rules_toml, EMBEDDED_RULES_TOML};

    #[test]
    fn every_rule_has_a_group_and_a_short_plain_sentence() {
        const TECHNICAL: [&str; 9] = [
            "blocked", "cache2", "leveldb", "webview", "semver", "binary", "hash", "tier", "hard",
        ];
        for rule in parse_rules_toml(EMBEDDED_RULES_TOML).unwrap() {
            let known = [
                "System",
                "Browser",
                "Gaming",
                "GPU",
                "Dev",
                "IDE",
                "Versions",
                "WSL",
                "User",
                "AI",
                "AI agents",
                "Apps",
                "Chat",
                "Media",
                "Discovery",
            ];
            assert!(known.contains(&rule.category.as_str()), "{}", rule.id);
            let text = &rule.summary;
            assert!(!text.is_empty() && text.len() <= 60, "{}: {text}", rule.id);
            assert!(text.ends_with('.'), "{}: {text}", rule.id);
            let lower = text.to_lowercase();
            for word in TECHNICAL {
                assert!(!lower.contains(word), "{}: {word}", rule.id);
            }
        }
    }
}
