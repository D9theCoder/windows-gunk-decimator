//! "What Grew": the difference between two measurements of the Disk map.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use super::picker::{button, primary, Event, Picker, Row, Tone};
use super::win::{open_folder, window_text};
use super::{Tone as CardTone, View, WindowState};
use crate::core::engine::format_bytes;
use crate::core::fs_win32::canonicalize_drive_root;
use crate::core::last_scan::plain_time;
use crate::core::snapshots::{compare, default_choice, Change, Snapshot, Snapshots};
use crate::core::system::UserState;

fn signed(bytes: i64) -> String {
    let sign = if bytes < 0 { '-' } else { '+' };
    format!("{sign}{}", format_bytes(bytes.unsigned_abs()))
}

fn row(change: &Change, root: &Path) -> Row {
    let detail = match (change.before, change.now) {
        (None, _) => "New, or it was very small before".to_string(),
        (_, None) => "Gone, or it is very small now".to_string(),
        (Some(before), Some(now)) => {
            let sizes = format!("{} before, {} now", format_bytes(before), format_bytes(now));
            if now as i64 - before as i64 == change.bytes {
                sizes
            } else {
                format!("Many small changes inside. {sizes}")
            }
        }
    };
    let name = match change.path.strip_prefix(root) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
        _ => change.path.display().to_string(),
    };
    Row {
        tone: if change.bytes > 0 {
            Tone::Warning
        } else {
            Tone::Good
        },
        ..Row::new(name, detail, signed(change.bytes))
    }
}

/// One line for the log after a measurement.
pub(super) fn summary(store: &Snapshots, root: &Path) -> Option<String> {
    let saved = store.of(root);
    let before = &saved[default_choice(&saved)?];
    let (old, new) = (before.load()?, saved[0].load()?);
    let time = plain_time(&before.time(), &UserState::local_timestamp_iso());
    let total = new.bytes() as i64 - old.bytes() as i64;
    let mut text = format!("Since {time}: {}.", signed(total));
    if let Some(first) = compare(&old, &new).first().filter(|c| c.bytes > 0) {
        text.push_str(&format!(
            " The largest growth is {} in {}. Click Changes to see more.",
            signed(first.bytes),
            first.path.display()
        ));
    }
    Some(text)
}

impl WindowState {
    pub(super) unsafe fn show_changes(&self) {
        if self.busy.get() {
            return;
        }
        self.show_view(View::Map);
        let typed = window_text(self.controls().cmb_radar);
        let root = canonicalize_drive_root(Path::new(typed.trim()));
        let saved = Snapshots::new(&self.state_dir).of(&root);
        let current = saved.first().and_then(|s| s.load());
        let (Some(current), Some(first)) = (current, default_choice(&saved)) else {
            let text = format!(
                "wgd needs two measurements of {} to compare them.\n\nClick Measure now, and again on another day. Then this page shows which folders grew.",
                root.display()
            );
            return self.tell("What Grew", &text, CardTone::Info);
        };
        let now = UserState::local_timestamp_iso();
        let filters: Vec<String> = saved[1..]
            .iter()
            .map(|s| format!("Since {}", plain_time(&s.time(), &now)))
            .collect();
        let load = |filter: usize| -> (Option<Snapshot>, Vec<Change>) {
            let old = saved.get(filter + 1).and_then(|s| s.load());
            let changes = old.as_ref().map(|old| compare(old, &current));
            (old, changes.unwrap_or_default())
        };
        let state = RefCell::new(load(first - 1));
        let rows = || -> Vec<Row> {
            let state = state.borrow();
            if state.0.is_none() {
                let text = "This measurement cannot be read. Choose another one.";
                return vec![Row::new(text, "", String::new())];
            }
            if state.1.is_empty() {
                let text = "No folder changed by more than 50 MB.";
                return vec![Row::new(text, "", String::new())];
            }
            state.1.iter().map(|c| row(c, &root)).collect()
        };
        let path_of = |p: &Picker| -> Option<PathBuf> {
            let state = state.borrow();
            Some(state.1.get(p.selected()?)?.path.clone())
        };
        let refresh = |p: &Picker| {
            let total = state.borrow().0.as_ref().map(|old| {
                let more = current.bytes() as i64 - old.bytes() as i64;
                let size = format_bytes(current.bytes());
                format!("{}, {size} now: {}", signed(more), root.display())
            });
            p.set_footer(&total.unwrap_or_default());
            let has_path = path_of(p).is_some();
            p.enable(0, has_path);
            p.enable(1, has_path);
        };
        let wanted: Cell<bool> = Cell::new(false);
        let place: RefCell<Option<PathBuf>> = RefCell::default();
        let measured = plain_time(&saved[0].time(), &now);
        let header = format!(
            "Folders and files that changed the most until the last measurement ({measured}). To clean them, use the Clean up page or Explorer."
        );
        let buttons = vec![primary("Show in Map", 120), button("Open in Explorer", 130)];
        Picker::new(
            self,
            "What Grew",
            &header,
            rows(),
            buttons,
            |p, event| match event {
                Event::Filter(filter) => {
                    state.replace(load(filter));
                    p.set_rows(rows());
                    refresh(p);
                }
                Event::Button(1) => {
                    if let Some(path) = path_of(p) {
                        let folder = path.ancestors().find(|p| p.is_dir());
                        open_folder(self.hwnd.get(), folder.unwrap_or(&path));
                    }
                }
                Event::Button(_) | Event::Open(_) => {
                    if let Some(path) = path_of(p) {
                        place.replace(Some(path));
                        wanted.set(true);
                        p.close();
                    }
                }
                Event::Select | Event::Toggle(_) => refresh(p),
            },
        )
        .with_filters(filters, first - 1)
        .run();
        if let (true, Some(path)) = (wanted.get(), place.into_inner()) {
            if !self.map.show_path(self, &path) {
                let text = "The map does not show this folder now. Click Measure first.";
                self.tell("What Grew", text, CardTone::Info);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_says_what_happened() {
        const MB: u64 = 1024 * 1024;
        let change = |before: Option<u64>, now: Option<u64>, bytes: i64| Change {
            path: PathBuf::from(r"C:\Data\App"),
            before: before.map(|b| b * MB),
            now: now.map(|b| b * MB),
            bytes: bytes * MB as i64,
        };
        let root = Path::new(r"C:\");
        let grown = row(&change(Some(100), Some(300), 200), root);
        assert_eq!(grown.title, r"Data\App");
        assert_eq!(grown.amount, "+200.0 MB");
        assert_eq!(grown.detail, "100.0 MB before, 300.0 MB now");
        assert!(row(&change(Some(100), Some(300), 90), root)
            .detail
            .starts_with("Many small"));
        assert!(row(&change(None, Some(60), 60), root)
            .detail
            .starts_with("New"));
        let gone = row(&change(Some(60), None, -60), root);
        assert!(gone.detail.starts_with("Gone") && gone.amount == "-60.0 MB");
        let all = Change {
            path: root.to_path_buf(),
            ..change(Some(1), Some(100), 99)
        };
        assert_eq!(row(&all, root).title, r"C:\");
    }
}
