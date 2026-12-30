//! Tools > Windows Space: what Windows itself uses, and the tool of Windows that can free it.

use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::picker::{button, primary, Event, Picker, Row};
use super::win::to_wide;
use super::{Progress, Tone, UiEvent, WindowState};
use crate::core::engine::{drive_letter, format_bytes};
use crate::core::windows_space::{
    measure, reclaimable_packages, restore_point_bytes, Kind, Tool, WindowsSpace,
};

fn row(space: &WindowsSpace) -> Row {
    let amount = match space.bytes {
        None => "Needs administrator".to_string(),
        Some(bytes) if space.at_least => format!("at least {}", format_bytes(bytes)),
        Some(bytes) => format_bytes(bytes),
    };
    let summary = match (space.kind, space.packages) {
        (Kind::ComponentStore, Some(0)) => "Nothing to clean now.".to_string(),
        (Kind::ComponentStore, Some(1)) => "1 old package can be cleaned.".to_string(),
        (Kind::ComponentStore, Some(count)) => format!("{count} old packages can be cleaned."),
        _ => space.kind.summary().to_string(),
    };
    Row::new(space.kind.name(), &summary, amount)
}

impl WindowState {
    pub(super) unsafe fn measure_windows(&self) {
        if self.busy.get() {
            return;
        }
        let activity = "Measuring the space of Windows".to_string();
        self.begin_operation(activity, Progress::Unknown);
        self.log("Measuring the space of Windows (read-only)...");
        let ctx = self.ctx.clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let found = measure(&ctx, &cancel, restore_point_bytes, |step| {
                queue.push(UiEvent::Progress {
                    current: 0,
                    total: 0,
                    activity: format!("Measuring the space of Windows: {step}"),
                });
            });
            let canceled = cancel.load(Ordering::Relaxed);
            queue.push(UiEvent::WindowsMeasured((!canceled).then_some(found)));
        });
    }

    /// Apart from the measurement, because DISM can need more than five minutes for its answer.
    unsafe fn count_old_packages(&self, mut found: Vec<WindowsSpace>) {
        let activity = "Asking Windows what it can clean. This can take more than 5 minutes";
        self.begin_operation(activity.to_string(), Progress::Unknown);
        self.log(&format!("{activity} (read-only)..."));
        let ctx = self.ctx.clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let packages = reclaimable_packages(&ctx, &cancel);
            let canceled = cancel.load(Ordering::Relaxed);
            if packages.is_none() && !canceled {
                queue.push(UiEvent::LogLine("Windows gave no answer.".to_string()));
            }
            for space in &mut found {
                if space.kind == Kind::ComponentStore {
                    space.packages = packages;
                }
            }
            queue.push(UiEvent::WindowsMeasured((!canceled).then_some(found)));
        });
    }

    pub(super) unsafe fn show_windows_space(&self, found: Option<Vec<WindowsSpace>>) {
        let Some(found) = found else {
            return self.log("The measurement was stopped.");
        };
        for space in &found {
            let row = row(space);
            self.log(&format!("  {}: {}", row.title, row.amount));
            if space.packages.is_some() {
                self.log(&format!("    {}", row.detail));
            }
        }
        if found.is_empty() {
            let text = "wgd found nothing that it can show.";
            return self.tell("Windows Space", text, Tone::Info);
        }
        let total: u64 = found.iter().filter_map(|s| s.bytes).sum();
        let mut footer = format!("{} in total", format_bytes(total));
        if found.iter().any(|s| s.bytes.is_none() || s.at_least) {
            footer.push_str(". Restart as Admin shows all sizes.");
        }
        let chosen: Cell<Option<Tool>> = Cell::new(None);
        let tool = |p: &Picker| p.selected().map(|i| found[i].kind.tool());
        let header = "Windows uses this space for itself. wgd never deletes it, but it can open the tool of Windows for the selected line.";
        let mut buttons = vec![primary("Open Performance Options", 200)];
        let can_count = self.ctx.is_elevated
            && found
                .iter()
                .any(|s| s.kind == Kind::ComponentStore && s.packages.is_none());
        if can_count {
            buttons.push(button("Count old packages", 170));
        }
        let count = Cell::new(false);
        let rows = found.iter().map(row).collect();
        let title = "Windows Space";
        Picker::new(self, title, header, rows, buttons, |p, event| match event {
            Event::Select => {
                if let Some(tool) = tool(p) {
                    p.set_label(0, tool.button);
                }
            }
            Event::Button(1) => {
                count.set(true);
                p.close();
            }
            Event::Button(_) | Event::Open(_) => {
                chosen.set(tool(p));
                p.close();
            }
            _ => {}
        })
        .with_footer(footer)
        .run();
        if count.get() {
            self.count_old_packages(found);
        } else if let Some(tool) = chosen.get() {
            self.run_windows_tool(tool);
        }
    }

    /// A tool that changes something at once needs a confirmation, and follows Preview only.
    unsafe fn run_windows_tool(&self, tool: Tool) {
        let drive = drive_letter(&self.ctx.windir).unwrap_or('C');
        let arguments = match tool.program {
            "cleanmgr.exe" => format!("/d {drive}:"),
            _ => tool.arguments.to_string(),
        };
        let command = format!("{} {arguments}", tool.program);
        if let Some(question) = tool.question {
            if self.is_dry_run() {
                let text = format!("With Preview only on, wgd does not start this command:\n\n{command}\n\nTurn off Preview only at the top to use it.");
                return self.tell("Preview", &text, Tone::Info);
            }
            let title = format!("{}?", tool.button);
            if !self.confirm(&title, question, Tone::Warning, "Continue") {
                return;
            }
        }
        // The full path, so that no other program with this name can start.
        let program: PathBuf = self.ctx.windir.join("System32").join(tool.program);
        let verb = to_wide(if tool.as_admin { "runas" } else { "open" });
        let file = to_wide(&program.to_string_lossy());
        let parameters = to_wide(&arguments);
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.hwnd = self.hwnd.get();
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) != 0 {
            self.log(&format!("Started: {command}"));
            return;
        }
        let error = GetLastError();
        self.log(&format!("Could not start {command} (code {error})."));
        const ERROR_CANCELLED: u32 = 1223;
        if error != ERROR_CANCELLED {
            let text = format!("Windows could not start this program:\n\n{command}");
            self.tell(tool.button, &text, Tone::Warning);
        }
    }
}
