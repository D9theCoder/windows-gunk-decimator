//! Tools > Cleanup History: one line for each run, which opens and shows its items.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use super::picker::{button, Event, Mark, Picker, Row, Tone};
use super::tree::{file_count, group_digits};
use super::win::open_folder;
use super::WindowState;
use crate::core::diagnostics::load_cleanup_reports;
use crate::core::engine::{format_bytes, CleanupReport, RuleCleanResult};
use crate::core::last_scan::{plain_time, MONTHS};
use crate::core::system::{UserState, MAX_LOGS};

const CHART_MONTHS: usize = 6;

fn run_row(report: &CleanupReport, open: bool, now: &str) -> Row {
    let count = report.results.len();
    let mut detail = vec![format!(
        "{count} {}, {}",
        if count == 1 { "item" } else { "items" },
        file_count(report.total_files_deleted + report.total_files_recycled)
    )];
    if report.total_bytes_recycled > 0 {
        let verb = if report.dry_run { "would go" } else { "moved" };
        let size = format_bytes(report.total_bytes_recycled);
        detail.push(format!("{size} {verb} to the Recycle Bin"));
    }
    if report.total_skipped_locked > 0 {
        let count = group_digits(report.total_skipped_locked);
        detail.push(format!("{count} in use"));
    }
    if report.canceled {
        detail.push("stopped".to_string());
    }
    for d in &report.drive_deltas {
        let sign = if d.delta_bytes < 0 { '-' } else { '+' };
        let size = format_bytes(d.delta_bytes.unsigned_abs());
        detail.push(format!("{} free space {sign}{size}", d.root));
    }
    let kind = if report.dry_run { "Preview" } else { "Cleanup" };
    let only_moved = report.total_bytes_freed == 0 && report.total_bytes_recycled > 0;
    let (verb, tone) = match (report.dry_run, only_moved) {
        (true, false) => ("Would free", Tone::Normal),
        (true, true) => ("Would move", Tone::Normal),
        (false, false) => ("Freed", Tone::Good),
        // The space is free only after the bin is empty.
        (false, true) => ("Moved", Tone::Normal),
    };
    let size = format_bytes(if only_moved {
        report.total_bytes_recycled
    } else {
        report.total_bytes_freed
    });
    Row {
        mark: match (count, open) {
            (0, _) => Mark::None,
            (_, true) => Mark::Open,
            _ => Mark::Closed,
        },
        tone,
        ..Row::new(
            format!("{}, {kind}", plain_time(&report.timestamp, now)),
            detail.join(", "),
            format!("{verb} {size}"),
        )
    }
}

fn result_row(result: &RuleCleanResult) -> Row {
    let mut detail = vec![file_count(result.files_deleted + result.files_recycled)];
    if result.bytes_recycled > 0 {
        detail.push("Recycle Bin".to_string());
    }
    if result.skipped_locked > 0 {
        detail.push(format!("{} in use", group_digits(result.skipped_locked)));
    }
    if result.skipped_blocked > 0 {
        let count = group_digits(result.skipped_blocked);
        detail.push(format!("{count} protected"));
    }
    detail.extend(result.errors.first().cloned());
    Row {
        indent: true,
        ..Row::new(
            &result.name,
            detail.join(", "),
            format_bytes(result.bytes_freed + result.bytes_recycled),
        )
    }
}

/// Freed bytes of the last months, the current one last. Empty if nothing was freed.
fn months(reports: &[CleanupReport], now: &str) -> Vec<(String, u64)> {
    let month = |time: &str| -> Option<usize> {
        let (year, month) = (time.get(..4)?, time.get(5..7)?);
        let month = month.parse::<usize>().ok()?.checked_sub(1)?;
        Some(year.parse::<usize>().ok()? * 12 + month)
    };
    let Some(current) = month(now) else {
        return Vec::new();
    };
    let first = (current + 1).saturating_sub(CHART_MONTHS);
    let mut bars: Vec<(String, u64)> = (first..=current)
        .map(|m| (MONTHS[m % 12].to_string(), 0))
        .collect();
    for report in reports.iter().filter(|r| !r.dry_run) {
        let bar = month(&report.timestamp)
            .and_then(|m| m.checked_sub(first))
            .and_then(|i| bars.get_mut(i));
        if let Some(bar) = bar {
            bar.1 += report.total_bytes_freed;
        }
    }
    if bars.iter().all(|b| b.1 == 0) {
        bars.clear();
    }
    bars
}

pub(super) unsafe fn show(state: &WindowState) {
    let reports = load_cleanup_reports(&state.state_dir);
    let now = UserState::local_timestamp_iso();
    let open: RefCell<HashSet<usize>> = RefCell::default();
    let only_cleanups = Cell::new(false);
    // The run of each line, and the item inside it.
    let lines = || -> Vec<(usize, Option<usize>)> {
        let mut lines = Vec::new();
        for (index, report) in reports.iter().enumerate() {
            if only_cleanups.get() && report.dry_run {
                continue;
            }
            lines.push((index, None));
            if open.borrow().contains(&index) {
                lines.extend((0..report.results.len()).map(|r| (index, Some(r))));
            }
        }
        lines
    };
    let rows = || -> Vec<Row> {
        let row = |(index, result): (usize, Option<usize>)| match result {
            Some(result) => result_row(&reports[index].results[result]),
            None => run_row(&reports[index], open.borrow().contains(&index), &now),
        };
        let rows: Vec<Row> = lines().into_iter().map(row).collect();
        if rows.is_empty() {
            let text = "There was no cleanup yet.";
            return vec![Row::new(text, "", String::new())];
        }
        rows
    };
    let live = reports.iter().filter(|r| !r.dry_run);
    let freed: u64 = live.clone().map(|r| r.total_bytes_freed).sum();
    let footer = format!(
        "{} run(s), {} cleanup(s), {} freed in total",
        reports.len(),
        live.count(),
        format_bytes(freed)
    );
    let header =
        format!("Click an arrow to see the items of a run. wgd keeps the last {MAX_LOGS} runs.");
    let filters = vec![
        "Cleanups and previews".to_string(),
        "Only cleanups".to_string(),
    ];
    let buttons = vec![button("Open Logs Folder", 134)];
    let title = "Cleanup History";
    Picker::new(state, title, &header, rows(), buttons, |p, event| {
        match event {
            Event::Toggle(line) | Event::Open(line) => {
                let Some(&(index, None)) = lines().get(line) else {
                    return;
                };
                let mut open = open.borrow_mut();
                if !open.remove(&index) {
                    open.insert(index);
                }
            }
            Event::Filter(filter) => only_cleanups.set(filter == 1),
            Event::Button(_) => return open_folder(state.hwnd.get(), &state.state_dir),
            Event::Select => return,
        }
        p.set_rows(rows());
    })
    .with_filters(filters, 0)
    .with_chart(months(&reports, &now))
    .with_footer(footer)
    .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diagnostics::DriveSpaceDelta;

    fn report(time: &str, dry_run: bool, freed: u64) -> CleanupReport {
        CleanupReport {
            timestamp: time.to_string(),
            is_elevated: false,
            dry_run,
            total_bytes_freed: freed,
            total_files_deleted: 1500,
            total_dirs_deleted: 0,
            total_skipped_locked: 2,
            total_skipped_blocked: 0,
            results: Vec::new(),
            log_json_path: None,
            log_txt_path: None,
            drive_deltas: vec![DriveSpaceDelta {
                root: r"C:\".to_string(),
                free_before: 4096,
                free_after: 3072,
                delta_bytes: -1024,
            }],
            canceled: false,
            total_bytes_recycled: 2048,
            total_files_recycled: 0,
        }
    }

    #[test]
    fn a_run_shows_its_mode_and_the_change_of_the_drives() {
        let now = "2026-12-29T10:00:00";
        let row = run_row(&report("2026-12-29T08:30:00", true, 1024), false, now);
        assert_eq!(row.title, "today, 08:30, Preview");
        assert_eq!(row.amount, "Would free 1.0 KB");
        for part in [
            "2.0 KB would go to the Recycle Bin",
            "2 in use",
            r"C:\ free space -1.0 KB",
        ] {
            assert!(row.detail.contains(part), "{part}: {}", row.detail);
        }
        let only_bin = report("2026-12-29T08:30:00", false, 0);
        assert_eq!(run_row(&only_bin, false, now).amount, "Moved 2.0 KB");
    }

    #[test]
    fn the_chart_has_the_last_months_without_previews() {
        let now = "2026-02-10T10:00:00";
        let reports = [
            report("2026-02-01T08:00:00", false, 5),
            report("2026-02-01T09:00:00", true, 100),
            report("2025-09-30T08:00:00", false, 7),
            report("2025-08-31T08:00:00", false, 9),
            report("broken", false, 11),
        ];
        let bars = months(&reports, now);
        let labels: Vec<&str> = bars.iter().map(|b| b.0.as_str()).collect();
        assert_eq!(labels, ["Sep", "Oct", "Nov", "Dec", "Jan", "Feb"]);
        assert_eq!((bars[0].1, bars[5].1), (7, 5));
        assert!(months(&reports[1..2], now).is_empty());
    }
}
