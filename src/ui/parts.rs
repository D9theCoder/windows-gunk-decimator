//! "Choose What to Clean": the files and folders inside one item, each with its own box.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use super::files::{changed_text, now_ticks};
use super::picker::{button, primary, Event, Mark, Picker, Row};
use super::tree::{file_count, group_digits};
use super::{plain_status, split_by_drive, Progress, Tone, UiEvent, UiRow, WindowState};
use crate::core::engine::{format_bytes, ScanItem};
use crate::core::parts::{can_choose, list_parts, narrow, widen, Part};

impl UiRow {
    pub(super) fn can_choose(&self) -> bool {
        self.scan_item.as_ref().is_some_and(can_choose)
    }

    pub(super) fn is_part(&self) -> bool {
        self.scan_item.as_ref().is_some_and(|i| i.whole.is_some())
    }

    /// All targets of the rule, also those that the user did not choose.
    pub(super) fn all_paths(&self) -> &[PathBuf] {
        let whole = self.scan_item.as_ref().and_then(|i| i.whole.as_ref());
        whole.map_or(&self.paths, |whole| &whole.paths)
    }

    pub(super) fn use_item(&mut self, item: ScanItem, elevated: bool) {
        self.bytes = item.bytes;
        self.files = item.files;
        self.status = plain_status(&item, elevated);
        self.is_safe_choice = item.tier == 1
            && !item.read_only
            && (elevated || !item.requires_admin)
            && (item.bytes > 0 || item.files > 0);
        self.paths = item.paths.clone();
        self.drive_bytes = split_by_drive(&item.paths, &item.path_bytes);
        self.scan_item = Some(item);
    }
}

fn row(part: &Part, on: bool, now: u64) -> Row {
    let mut detail = Vec::new();
    if part.is_dir {
        detail.push(format!("Folder with {}", file_count(part.files)));
    }
    detail.extend(part.changed.map(|time| changed_text(time, now)));
    Row {
        mark: Mark::check(on),
        ..Row::new(&part.label, detail.join(", "), format_bytes(part.bytes))
    }
}

impl WindowState {
    pub(super) unsafe fn choose_parts(&self, index: usize) {
        if self.busy.get() {
            return;
        }
        if self.old_scan.borrow().is_some() {
            let text = "These results are from an earlier scan. Click Scan first.";
            return self.tell("These results are old", text, Tone::Info);
        }
        let Some((uid, item)) = ({
            let rows = self.rows.borrow();
            let row = &rows[index];
            let item = row.scan_item.clone().filter(can_choose);
            item.map(|item| (row.uid, item))
        }) else {
            return;
        };
        self.begin_operation(format!("Looking inside {}", item.name), Progress::Unknown);
        let blocklist = self.blocklist().clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let parts = list_parts(&item, &blocklist, &cancel);
            let canceled = cancel.load(std::sync::atomic::Ordering::Relaxed);
            queue.push(UiEvent::PartsListed {
                uid,
                parts: (!canceled).then_some(parts),
            });
        });
    }

    fn row_item(&self, uid: u64) -> Option<ScanItem> {
        let rows = self.rows.borrow();
        rows.iter().find(|r| r.uid == uid)?.scan_item.clone()
    }

    pub(super) unsafe fn show_parts(&self, uid: u64, parts: Option<Vec<Part>>) {
        let Some(parts) = parts else {
            return self.log("Stopped. Nothing was changed.");
        };
        let Some(mut item) = self.row_item(uid) else {
            return;
        };
        if parts.is_empty() {
            let text = "There is nothing inside that you can choose.";
            return self.tell(&item.name, text, Tone::Info);
        }
        let is_part = item.whole.is_some();
        let chosen: Vec<bool> = parts
            .iter()
            .map(|p| !is_part || item.paths.contains(&p.path))
            .collect();
        let chosen = RefCell::new(chosen);
        let accepted = Cell::new(false);
        let now = now_ticks();
        let rows = || -> Vec<Row> {
            let chosen = chosen.borrow();
            let rows = parts.iter().zip(chosen.iter());
            rows.map(|(part, &on)| row(part, on, now)).collect()
        };
        let refresh = |p: &Picker| {
            let chosen = chosen.borrow();
            let on = parts.iter().zip(chosen.iter()).filter(|c| *c.1);
            let (count, bytes) = on.fold((0u64, 0u64), |sum, c| (sum.0 + 1, sum.1 + c.0.bytes));
            p.set_footer(&format!(
                "{} of {} selected, {}",
                group_digits(count),
                group_digits(parts.len() as u64),
                format_bytes(bytes)
            ));
            p.enable(0, count > 0);
        };
        let header = "Only the selected parts are cleaned. All others stay, also files that come later. Nothing is deleted now.";
        let title = format!("What to clean: {}", item.name);
        let buttons = vec![
            primary("Use This Selection", 150),
            button("Select All", 90),
            button("Select None", 98),
        ];
        Picker::new(self, &title, header, rows(), buttons, |p, event| {
            match event {
                Event::Toggle(index) | Event::Open(index) => {
                    let on = !chosen.borrow()[index];
                    chosen.borrow_mut()[index] = on;
                }
                Event::Button(0) => {
                    accepted.set(true);
                    return p.close();
                }
                Event::Button(which) => chosen.borrow_mut().fill(which == 1),
                Event::Select | Event::Filter(_) => return refresh(p),
            }
            p.set_rows(rows());
            refresh(p);
        })
        .run();
        // The card processes events, so another operation can run now.
        if !accepted.get() || self.busy.get() || self.row_item(uid).is_none() {
            return;
        }
        let chosen = chosen.into_inner();
        if chosen.iter().all(|on| *on) {
            widen(&mut item);
            return self.set_parts(uid, item, true);
        }
        let paths: Vec<PathBuf> = parts
            .into_iter()
            .zip(chosen)
            .filter(|(_, on)| *on)
            .map(|(part, _)| part.path)
            .collect();
        self.begin_operation(format!("Measuring {}", item.name), Progress::Unknown);
        self.enable_cancel(false);
        let blocklist = self.blocklist().clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let checked = narrow(&mut item, &paths, &blocklist, &cancel);
            queue.push(UiEvent::PartsMeasured {
                uid,
                item: Box::new(item),
                checked,
            });
        });
    }

    /// `checked` is false if nothing of the selection is left.
    pub(super) unsafe fn set_parts(&self, uid: u64, item: ScanItem, checked: bool) {
        let text = match &item.whole {
            Some(whole) => format!(
                "Only {} chosen part(s) of \"{}\" are cleaned: {}. The other {} stay.",
                item.paths.len(),
                item.name,
                format_bytes(item.bytes),
                format_bytes(whole.bytes.saturating_sub(item.bytes))
            ),
            None if checked => format!("All of \"{}\" is selected.", item.name),
            None => format!(
                "The chosen parts of \"{}\" are gone. It is not selected.",
                item.name
            ),
        };
        {
            let mut rows = self.rows.borrow_mut();
            let Some(row) = rows.iter_mut().find(|r| r.uid == uid) else {
                return;
            };
            if let Some((_, mark)) = &row.rule {
                let part = match &item.whole {
                    Some(_) => item.paths.clone(),
                    None => Vec::new(),
                };
                let mut choices = self.choices.borrow_mut();
                choices.set_part(&row.rule_id, mark, checked, item.checked_default, part);
            }
            row.checked = checked && !row.read_only;
            row.remembered = false;
            row.use_item(item, self.ctx.is_elevated);
        }
        self.log(&text);
        self.save_choices();
        let selected = self.selected_uid();
        self.rebuild_list(selected);
        self.map.rebuild(self);
    }
}
