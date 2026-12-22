//! The result of the last scan. The window shows it at the start while a new scan runs. It is only
//! for display: a cleanup always needs the result of a new scan.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::context::UserContext;
use crate::core::engine::{CleanupReport, ScanReport};
use crate::core::system::{write_atomic, UserState};

const LAST_SCAN_FILE: &str = "wgd-last-scan.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastScan {
    /// Local time in ISO 8601 format.
    pub time: String,
    profile: PathBuf,
    pub report: ScanReport,
}

impl LastScan {
    /// Without the file, the window only starts with an empty list.
    pub fn save(dir: &Path, ctx: &UserContext, report: &ScanReport) {
        Self {
            time: UserState::local_timestamp_iso(),
            profile: ctx.user_profile.clone(),
            report: report.clone(),
        }
        .write(dir);
    }

    fn write(&self, dir: &Path) {
        if let Ok(json) = serde_json::to_string(self) {
            let _ = write_atomic(&dir.join(LAST_SCAN_FILE), &json);
        }
    }

    /// `None` if there is no result with the same rights for this user.
    pub fn load(dir: &Path, ctx: &UserContext) -> Option<Self> {
        let json = std::fs::read_to_string(dir.join(LAST_SCAN_FILE)).ok()?;
        let last: Self = serde_json::from_str(&json).ok()?;
        (last.profile == ctx.user_profile && last.report.is_elevated == ctx.is_elevated)
            .then_some(last)
    }

    /// Removes the cleaned bytes, so that the next start does not show them again.
    pub fn subtract(dir: &Path, ctx: &UserContext, cleanup: &CleanupReport) {
        let Some(mut last) = Self::load(dir, ctx) else {
            return;
        };
        for result in &cleanup.results {
            let items = &mut last.report.items;
            let Some(item) = items.iter_mut().find(|i| i.rule_id == result.rule_id) else {
                continue;
            };
            let gone = result.bytes_freed.saturating_add(result.bytes_recycled);
            let files = result.files_deleted.saturating_add(result.files_recycled);
            item.bytes = item.bytes.saturating_sub(gone);
            item.files = item.files.saturating_sub(files);
            if item.bytes == 0 {
                item.files = 0;
                item.checked_default = false;
            }
            // It is unknown which of the paths still has files.
            item.path_bytes.clear();
        }
        last.write(dir);
    }
}

/// `2026-12-22T14:05:09` as `today, 14:05` or `22 Dec 2026, 14:05`.
pub fn plain_time(time: &str, now: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (Some((date, clock)), Some(minutes)) = (time.split_once('T'), time.get(11..16)) else {
        return time.to_string();
    };
    if now.starts_with(date) && !clock.is_empty() {
        return format!("today, {minutes}");
    }
    let mut parts = date.split('-');
    let (year, month, day) = (parts.next(), parts.next(), parts.next());
    let month = month.and_then(|m| MONTHS.get(m.parse::<usize>().ok()?.checked_sub(1)?));
    match (year, month, day) {
        (Some(year), Some(month), Some(day)) => {
            format!("{} {month} {year}, {minutes}", day.trim_start_matches('0'))
        }
        _ => time.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::engine::{clean_selected, scan_all};
    use crate::core::rules::parse_rules_toml;
    use crate::core::system::Win32ServiceController;
    use std::collections::HashSet;

    #[test]
    fn times_are_easy_to_read() {
        let now = "2026-12-22T20:00:00";
        assert_eq!(plain_time("2026-12-22T14:05:09", now), "today, 14:05");
        assert_eq!(plain_time("2026-01-02T03:04:05", now), "2 Jan 2026, 03:04");
        for bad in ["", "yesterday", "2026-13-01T10:00:00", "2026-1T1"] {
            assert_eq!(plain_time(bad, now), bad);
        }
    }

    #[test]
    fn the_last_scan_is_only_for_the_same_user_and_rights() {
        let dir = std::env::temp_dir().join(format!("wgd-last-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctx = UserContext::synthetic_for_test(&dir);
        assert!(LastScan::load(&dir, &ctx).is_none());

        let cache = ctx.local_app_data.join("Demo");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("a.bin"), [0; 500]).unwrap();
        let rules = parse_rules_toml(
            "[[rules]]\nid = \"demo\"\nname = \"Demo\"\ntier = 1\ntargets = ['%LOCALAPPDATA%\\Demo']",
        )
        .unwrap();
        let scan = || scan_all(&ctx, &rules, &HashSet::new(), |_, _, _| {});
        LastScan::save(&dir, &ctx, &scan());
        let bytes = |ctx: &UserContext| {
            let items = LastScan::load(&dir, ctx)?.report.items;
            let item = items.into_iter().find(|i| i.rule_id == "demo")?;
            Some((item.bytes, item.checked_default))
        };
        assert_eq!(bytes(&ctx), Some((500, true)));

        let cleanup = clean_selected(
            &ctx,
            &scan().items,
            &HashSet::from(["demo".to_string()]),
            false,
            false,
            &Win32ServiceController,
            None,
            |_, _, _| {},
        );
        LastScan::subtract(&dir, &ctx, &cleanup);
        assert_eq!(bytes(&ctx), Some((0, false)));

        ctx.is_elevated = !ctx.is_elevated;
        assert_eq!(bytes(&ctx), None);
        std::fs::write(dir.join(LAST_SCAN_FILE), "{").unwrap();
        assert!(LastScan::load(&dir, &ctx).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
