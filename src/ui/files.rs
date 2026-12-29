//! Tools > Large and Old Files, and Tools > Duplicate Files. Both lists select nothing by
//! themselves. A cleanup moves the chosen files to the Recycle Bin, as all items to review.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

use super::picker::{button, primary, Event, Mark, Picker, Row};
use super::tree::group_digits;
use super::win::open_folder;
use super::{dialogs, Answer, Progress, Tone, UiEvent, WindowState};
use crate::core::engine::{format_bytes, CleanupReport, ScanItem};
use crate::core::finder::{
    best_copy, wasted, FoundFile, Search, DUPLICATE_BYTES, LARGE_FILE_BYTES,
};
use crate::core::fs_win32::WalkLimits;

const LARGE_ID: &str = "large-file";
const DUPLICATE_ID: &str = "duplicate-file";
const AGES: [(&str, u64); 5] = [
    ("All files larger than 100 MB", 0),
    ("Not changed for 3 months", 90),
    ("Not changed for 6 months", 180),
    ("Not changed for 1 year", 365),
    ("Not changed for 2 years", 730),
];
/// A longer list is slow and hard to read.
const MAX_SHOWN: usize = 1000;
const TICKS_PER_HOUR: u64 = 3600 * 10_000_000;

/// A file to delete, and the copy of it that stays.
pub(super) type Copies = Vec<(PathBuf, PathBuf)>;

/// The current time as `FILETIME`.
pub(super) fn now_ticks() -> u64 {
    WalkLimits::min_age_cutoff(1).unwrap_or(0) + TICKS_PER_HOUR
}

pub(super) fn changed_text(time: u64, now: u64) -> String {
    age_text(now.saturating_sub(time) / (24 * TICKS_PER_HOUR))
}

fn age_text(days: u64) -> String {
    match days {
        0 => "changed today".to_string(),
        1 => "changed yesterday".to_string(),
        2..60 => format!("changed {days} days ago"),
        60..730 => format!("changed {} months ago", days / 30),
        _ => format!("changed {} years ago", days / 365),
    }
}

fn file_row(file: &FoundFile, title: String, on: bool, now: u64) -> Row {
    let folder = file.path.parent().unwrap_or(&file.path).display();
    let (mark, detail) = match file.locked {
        Some(reason) => (Mark::Locked, format!("{reason}. {folder}")),
        None => {
            let age = age_text(file.idle_days(now));
            (Mark::check(on), format!("{age}, {folder}"))
        }
    };
    Row {
        mark,
        ..Row::new(title, detail, format_bytes(file.bytes))
    }
}

/// The largest files that did not change for `days`, and how many there are without the limit.
/// `found` starts with the largest one.
fn files_to_show(found: &[FoundFile], days: u64, now: u64) -> (Vec<usize>, usize) {
    let fits = |i: &usize| found[*i].idle_days(now) >= days;
    let mut shown: Vec<usize> = (0..found.len()).filter(fits).collect();
    let count = shown.len();
    shown.truncate(MAX_SHOWN);
    (shown, count)
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn open_place(state: &WindowState, path: &Path) {
    unsafe {
        open_folder(state.hwnd.get(), path.parent().unwrap_or(path));
    }
}

/// What the user selected in the groups.
struct Selection<'a> {
    groups: &'a [Vec<FoundFile>],
    on: HashSet<(usize, usize)>,
}

impl Selection<'_> {
    /// Refuses to select the last copy.
    fn toggle(&mut self, group: usize, file: usize) -> bool {
        if self.on.remove(&(group, file)) {
            return true;
        }
        if self.groups[group][file].locked.is_some() {
            return false;
        }
        let selected = self.on.iter().filter(|(g, _)| *g == group).count();
        if selected + 1 >= self.groups[group].len() {
            return false;
        }
        self.on.insert((group, file))
    }

    fn select_extra(&mut self) {
        self.on.clear();
        for (g, files) in self.groups.iter().enumerate() {
            let kept = best_copy(files);
            let free = (0..files.len()).filter(|&f| f != kept && files[f].locked.is_none());
            self.on.extend(free.map(|f| (g, f)));
        }
    }

    fn bytes(&self) -> u64 {
        self.on.iter().map(|&(g, f)| self.groups[g][f].bytes).sum()
    }

    fn copies(&self) -> Copies {
        let mut on: Vec<(usize, usize)> = self.on.iter().copied().collect();
        on.sort_unstable();
        let copy = |(g, f): (usize, usize)| {
            let files = &self.groups[g];
            let kept = (0..files.len()).find(|&other| !self.on.contains(&(g, other)))?;
            Some((files[f].path.clone(), files[kept].path.clone()))
        };
        on.into_iter().filter_map(copy).collect()
    }
}

impl WindowState {
    unsafe fn clean_label(&self) -> &'static str {
        if self.is_dry_run() {
            "Preview Cleanup"
        } else {
            "Move to Recycle Bin"
        }
    }

    unsafe fn picked_folder(&self) -> Option<Vec<PathBuf>> {
        let folder = dialogs::pick_folder(self.hwnd.get(), "Choose the folder to search")?;
        Some(vec![folder])
    }

    pub(super) unsafe fn ask_large_files(&self) {
        if self.busy.get() {
            return;
        }
        let text = "wgd looks for files larger than 100 MB and shows how old they are. It only reads. You then choose what to do with each file.";
        let title = "Where are the large files?";
        let places = ("All drives", "My user folder");
        let roots = match self.ask_two(title, text, Tone::Question, places, "Choose a folder...") {
            Answer::Accepted => {
                let drives = self.drives.borrow();
                let drives = drives.iter().flatten();
                Some(drives.map(|d| PathBuf::from(&d.root)).collect())
            }
            Answer::Other => Some(vec![self.ctx.user_profile.clone()]),
            Answer::Declined => self.picked_folder(),
            Answer::Dismissed => None,
        };
        if let Some(roots) = roots {
            self.find_large_files(roots, LARGE_FILE_BYTES);
        }
    }

    pub(super) unsafe fn find_large_files(&self, roots: Vec<PathBuf>, min_bytes: u64) {
        if self.busy.get() || !self.reload_ignore_list() {
            return;
        }
        self.begin_operation("Looking for large files".to_string(), Progress::Unknown);
        self.log("Looking for large files (read-only)...");
        let blocklist = self.blocklist().clone();
        let ignored = self.ignore_list.borrow().clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let search = Search {
                blocklist: &blocklist,
                ignored: &ignored,
                cancel: &cancel,
                files: AtomicU64::new(0),
            };
            let found = search.large_files(&roots, min_bytes);
            queue.push(UiEvent::LargeFiles {
                found,
                searched: search.files.into_inner(),
                canceled: cancel.load(Ordering::Relaxed),
            });
        });
    }

    pub(super) unsafe fn show_large_files(
        &self,
        found: Vec<FoundFile>,
        searched: u64,
        canceled: bool,
    ) {
        self.log(&format!(
            "Large files: {} found in {} files{}.",
            found.len(),
            group_digits(searched),
            if canceled { ", stopped early" } else { "" }
        ));
        if found.is_empty() {
            if !canceled {
                let text = "There are no files larger than 100 MB here.";
                self.tell("Large and Old Files", text, Tone::Info);
            }
            return;
        }
        let now = now_ticks();
        let on: RefCell<HashSet<usize>> = RefCell::default();
        let (first, count) = files_to_show(&found, 0, now);
        let shown = RefCell::new(first);
        let matching = Cell::new(count);
        let accepted = Cell::new(false);
        let rows = || -> Vec<Row> {
            let on = on.borrow();
            let row =
                |&i: &usize| file_row(&found[i], file_name(&found[i].path), on.contains(&i), now);
            shown.borrow().iter().map(row).collect()
        };
        let refresh = |p: &Picker| {
            let on = on.borrow();
            let bytes: u64 = on.iter().map(|&i| found[i].bytes).sum();
            let listed = shown.borrow().len();
            let list = if matching.get() > listed {
                let (listed, all) = (listed as u64, matching.get() as u64);
                let (listed, all) = (group_digits(listed), group_digits(all));
                format!("Only the {listed} largest of {all} files are in the list")
            } else {
                format!("{listed} file(s) in the list")
            };
            p.set_footer(&format!(
                "{list}, {} selected ({})",
                on.len(),
                format_bytes(bytes)
            ));
            p.enable(0, !on.is_empty());
            p.enable(1, p.selected().is_some());
        };
        let mut header =
            "Select the files that you no longer need. They go to the Recycle Bin, so you can undo it. A lock marks files that wgd never deletes."
                .to_string();
        if canceled {
            header.push_str(" You stopped the search, so the list is not complete.");
        }
        let buttons = vec![
            primary(self.clean_label(), 160),
            button("Open in Explorer", 130),
        ];
        let filters = AGES.iter().map(|a| a.0.to_string()).collect();
        let title = "Large and Old Files";
        Picker::new(self, title, &header, rows(), buttons, |p, event| {
            match event {
                Event::Toggle(row) => {
                    let index = shown.borrow()[row];
                    let mut on = on.borrow_mut();
                    if !on.remove(&index) {
                        on.insert(index);
                    }
                }
                Event::Filter(age) => {
                    let (files, count) = files_to_show(&found, AGES[age].1, now);
                    // A file that the list does not show must not be deleted.
                    let listed: HashSet<usize> = files.iter().copied().collect();
                    on.borrow_mut().retain(|i| listed.contains(i));
                    shown.replace(files);
                    matching.set(count);
                }
                Event::Button(0) => {
                    accepted.set(true);
                    return p.close();
                }
                Event::Button(_) | Event::Open(_) => {
                    if let Some(row) = p.selected() {
                        open_place(self, &found[shown.borrow()[row]].path);
                    }
                    return;
                }
                Event::Select => return refresh(p),
            }
            p.set_rows(rows());
            refresh(p);
        })
        .with_filters(filters, 0)
        .run();
        if !accepted.get() {
            return;
        }
        let mut chosen: Vec<usize> = on.into_inner().into_iter().collect();
        chosen.sort_unstable();
        let item = |i: usize| {
            let file = &found[i];
            ScanItem::for_file(LARGE_ID, file.path.clone(), file.bytes)
        };
        self.clean_items(chosen.into_iter().map(item).collect(), false, Vec::new());
    }

    pub(super) unsafe fn ask_duplicates(&self) {
        if self.busy.get() {
            return;
        }
        let text = "wgd looks for files with exactly the same content, from 1 MB. It reads these files completely, so a large folder takes some minutes.\n\nIt skips the folders of programs and projects, because they need their copies.";
        let title = "Where are the duplicates?";
        let (mine, other) = ("My user folder", "Choose a folder...");
        let roots = match self.ask(title, text, Tone::Question, mine, other) {
            Answer::Accepted => Some(vec![self.ctx.user_profile.clone()]),
            Answer::Declined => self.picked_folder(),
            _ => None,
        };
        if let Some(roots) = roots {
            self.find_duplicates(roots, DUPLICATE_BYTES);
        }
    }

    pub(super) unsafe fn find_duplicates(&self, roots: Vec<PathBuf>, min_bytes: u64) {
        if self.busy.get() || !self.reload_ignore_list() {
            return;
        }
        self.begin_operation("Looking for duplicates".to_string(), Progress::Unknown);
        self.log("Looking for duplicate files (read-only)...");
        let blocklist = self.blocklist().clone();
        let ignored = self.ignore_list.borrow().clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let search = Search {
                blocklist: &blocklist,
                ignored: &ignored,
                cancel: &cancel,
                files: AtomicU64::new(0),
            };
            let shown = AtomicU64::new(0);
            let groups = search.duplicates(&roots, min_bytes, &|read, total| {
                let percent = read * 100 / total.max(1);
                if shown.fetch_max(percent, Ordering::Relaxed) < percent {
                    queue.push(UiEvent::Progress {
                        current: percent as usize,
                        total: 100,
                        activity: format!("Comparing files: {percent}% of {}", format_bytes(total)),
                    });
                }
            });
            queue.push(UiEvent::Duplicates {
                groups,
                canceled: cancel.load(Ordering::Relaxed),
            });
        });
    }

    pub(super) unsafe fn show_duplicates(&self, groups: Vec<Vec<FoundFile>>, canceled: bool) {
        if canceled {
            return self.log("The search for duplicates was stopped.");
        }
        let total: u64 = groups.iter().map(|g| wasted(g)).sum();
        self.log(&format!(
            "Duplicates: {} group(s), {} in extra copies.",
            groups.len(),
            format_bytes(total)
        ));
        if groups.is_empty() {
            let text = "There are no files with the same content here.";
            return self.tell("Duplicate Files", text, Tone::Info);
        }
        let now = now_ticks();
        // Group and file of each line. A heading has no file.
        let lines: Vec<(usize, Option<usize>)> = groups
            .iter()
            .enumerate()
            .flat_map(|(g, files)| {
                std::iter::once((g, None)).chain((0..files.len()).map(move |f| (g, Some(f))))
            })
            .collect();
        let selection = RefCell::new(Selection {
            groups: &groups,
            on: HashSet::new(),
        });
        let accepted = Cell::new(false);
        let rows = || -> Vec<Row> {
            let selection = selection.borrow();
            let row = |&(g, f): &(usize, Option<usize>)| match f {
                Some(f) => {
                    let file = &groups[g][f];
                    let on = selection.on.contains(&(g, f));
                    Row {
                        indent: true,
                        ..file_row(file, file_name(&file.path), on, now)
                    }
                }
                None => {
                    let files = &groups[g];
                    let title = format!("{}, {} copies", file_name(&files[0].path), files.len());
                    let extra = format!("{} extra", format_bytes(wasted(files)));
                    Row::heading(title, extra)
                }
            };
            lines.iter().map(row).collect()
        };
        let refresh = |p: &Picker| {
            let selection = selection.borrow();
            let count = selection.on.len();
            p.set_footer(&format!(
                "{} in extra copies, {count} file(s) selected ({})",
                format_bytes(total),
                format_bytes(selection.bytes())
            ));
            p.enable(0, count > 0);
            p.set_label(
                1,
                if count > 0 {
                    "Clear Selection"
                } else {
                    "Select Extra Copies"
                },
            );
            let line = p.selected().map(|i| lines[i]);
            p.enable(2, line.is_some_and(|(_, f)| f.is_some()));
        };
        let header = "The files of a group have exactly the same content. One copy of each group always stays. wgd compares the files again before it moves a copy to the Recycle Bin.";
        let buttons = vec![
            primary(self.clean_label(), 160),
            button("Select Extra Copies", 150),
            button("Open in Explorer", 130),
        ];
        let title = "Duplicate Files";
        Picker::new(self, title, header, rows(), buttons, |p, event| {
            match event {
                Event::Toggle(line) => {
                    let (group, file) = lines[line];
                    let Some(file) = file else {
                        return;
                    };
                    if !selection.borrow_mut().toggle(group, file) {
                        return p.set_footer("One copy must stay. Clear another copy first.");
                    }
                }
                Event::Button(0) => {
                    accepted.set(true);
                    return p.close();
                }
                Event::Button(1) => {
                    let mut selection = selection.borrow_mut();
                    if selection.on.is_empty() {
                        selection.select_extra();
                    } else {
                        selection.on.clear();
                    }
                }
                Event::Button(_) | Event::Open(_) => {
                    let line = p.selected().map(|i| lines[i]);
                    if let Some((group, Some(file))) = line {
                        open_place(self, &groups[group][file].path);
                    }
                    return;
                }
                Event::Select | Event::Filter(_) => return refresh(p),
            }
            p.set_rows(rows());
            refresh(p);
        })
        .run();
        if !accepted.get() {
            return;
        }
        let copies = selection.into_inner().copies();
        let bytes = |path: &Path| {
            let mut files = groups.iter().flatten();
            files.find(|f| f.path == path).map_or(0, |f| f.bytes)
        };
        let items = copies
            .iter()
            .map(|(path, _)| ScanItem::for_file(DUPLICATE_ID, path.clone(), bytes(path)))
            .collect();
        self.clean_items(items, false, copies);
    }

    /// The list of the main window does not have these files, so a card shows the preview.
    pub(super) unsafe fn tell_file_preview(&self, report: &CleanupReport) {
        let of_files = |id: &str| id == LARGE_ID || id == DUPLICATE_ID;
        if !report.dry_run || !report.results.iter().any(|r| of_files(&r.rule_id)) {
            return;
        }
        let text = format!(
            "{} file(s) with {} would go to the Recycle Bin. Nothing was changed.\n\nTo do it, turn off Preview only at the top and search again.",
            report.total_files_recycled + report.total_files_deleted,
            format_bytes(report.total_bytes_recycled + report.total_bytes_freed)
        );
        self.tell("Preview", &text, Tone::Info);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_age_filter_also_finds_files_below_the_limit_of_the_list() {
        let now = 1000 * 24 * TICKS_PER_HOUR;
        let mut found = vec![FoundFile::for_test("new.bin", now); MAX_SHOWN + 5];
        found.push(FoundFile::for_test("old.bin", 0));
        let (shown, count) = files_to_show(&found, 0, now);
        assert_eq!((shown.len(), count), (MAX_SHOWN, MAX_SHOWN + 6));
        assert_eq!(files_to_show(&found, 730, now), (vec![MAX_SHOWN + 5], 1));
    }

    #[test]
    fn ages_are_easy_to_read() {
        for (days, text) in [
            (0, "changed today"),
            (1, "changed yesterday"),
            (59, "changed 59 days ago"),
            (60, "changed 2 months ago"),
            (729, "changed 24 months ago"),
            (730, "changed 2 years ago"),
        ] {
            assert_eq!(age_text(days), text);
        }
    }
}
