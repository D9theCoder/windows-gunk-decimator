//! Update check, notice, and installation from the main window.

use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO,
};

use super::dialogs::{button, Body, Dialog};
use super::win::{copy_to_clipboard, message_box, open_url};
use super::{Progress, UiEvent, WindowState};
use crate::core::http::{Download, WinHttp};
use crate::core::system::UserState;
use crate::core::update::{
    check_is_due, download_update, find_update, probe_version, replace_exe, start_updated,
    unix_now, InstalledBy, Update, Version, RELEASES_PAGE,
};

pub(super) const IDD_UPDATE: usize = 3019;
const IDD_COPY_COMMAND: usize = 3020;
const IDD_RELEASE_PAGE: usize = 3021;
const IDD_AUTO_CHECK: usize = 3022;

const TITLE: &str = "Check for Updates";

/// GitHub, or a local folder in a debug build. A release build must not have this switch, because
/// another program could set it and wgd can run as Administrator.
fn source() -> Box<dyn Download + Send> {
    #[cfg(debug_assertions)]
    if let Some(folder) = std::env::var_os("WGD_UPDATE_SOURCE") {
        return Box::new(crate::core::update::FolderSource(folder.into()));
    }
    Box::new(WinHttp)
}

/// Starts the daily check if it is on and due.
pub unsafe fn start_daily_check(state: &WindowState) {
    let now = unix_now();
    if state.check_updates.get() && check_is_due(state.last_update_check.get(), now) {
        // Saved before the request, so that an error or a crash does not repeat it at each start.
        state.last_update_check.set(now);
        state.save_settings();
        start_check(state, false);
    }
}

pub unsafe fn start_check(state: &WindowState, manual: bool) {
    if state.checking_updates.replace(true) {
        return;
    }
    if manual {
        state.log("Checking GitHub for a new version...");
    }
    let queue = state.queue();
    thread::spawn(move || {
        let result = find_update(source().as_ref(), Version::current());
        queue.push(UiEvent::UpdateChecked { manual, result });
    });
}

pub unsafe fn on_checked(
    state: &WindowState,
    manual: bool,
    result: Result<Option<Update>, String>,
) {
    state.checking_updates.set(false);
    let hwnd = state.hwnd.get();
    match result {
        Ok(Some(update)) => {
            state.log(&format!("wgd {} is available.", update.version));
            let show_notice = manual || update.worth_a_notice;
            state.update.replace(Some(update));
            if show_notice {
                state.show_update_notice();
            }
            if manual {
                show_update(state);
            }
        }
        Ok(None) if manual => {
            let text = format!("wgd {} is the newest version.", env!("CARGO_PKG_VERSION"));
            state.log(&text);
            message_box(hwnd, &text, TITLE, MB_OK | MB_ICONINFORMATION);
        }
        Err(e) if manual => {
            state.log(&format!("Update check: {e}."));
            let text = format!("{e}.\n\nOpen the release page in your browser?");
            if message_box(hwnd, &text, TITLE, MB_YESNO | MB_ICONWARNING) == IDYES {
                open_url(hwnd, RELEASES_PAGE);
            }
        }
        // The automatic check is silent.
        Ok(None) | Err(_) => {}
    }
}

/// Shows the changes and offers the update.
pub unsafe fn show_update(state: &WindowState) {
    let Some(update) = state.update.borrow().clone() else {
        return start_check(state, true);
    };
    let Ok(exe) = std::env::current_exe() else {
        return state.log("The location of wgd.exe is not known.");
    };
    let installed_by = InstalledBy::of(&exe);
    let action = match (installed_by, installed_by.update_command()) {
        (InstalledBy::Scoop, Some(command)) => {
            format!("Scoop manages this copy. Close wgd and run this command: {command}")
        }
        (_, Some(command)) => {
            format!("WinGet manages this copy. Close wgd and run this command: {command}")
        }
        _ => "wgd downloads the new version from GitHub, checks its SHA-256, and starts again."
            .to_string(),
    };
    let header = format!(
        "wgd {} is available. You have {}.\n{action}",
        update.version,
        Version::current()
    );
    let notes = update.notes.clone();
    let first = if installed_by == InstalledBy::User {
        button(IDD_UPDATE, "Update and Restart", 150)
    } else {
        button(IDD_COPY_COMMAND, "Copy Command", 130)
    };
    let confirmed = Cell::new(false);
    let dialog = Dialog {
        state,
        title: "Update wgd".to_string(),
        size: (680, 460),
        header_lines: 2,
        has_combo: false,
        check_box: Some((
            IDD_AUTO_CHECK,
            "Check for updates automatically, at most once a day",
            state.check_updates.get(),
        )),
        body: Body::Text,
        buttons: vec![first, button(IDD_RELEASE_PAGE, "Open Release Page", 150)],
        on_init: Box::new(move |d| {
            d.set_header(&header);
            d.set_body(&notes);
            d.enable(IDD_UPDATE, !state.busy.get());
        }),
        on_command: Box::new(|d, id| match id {
            IDD_UPDATE => {
                confirmed.set(true);
                d.close();
            }
            IDD_COPY_COMMAND => {
                let command = installed_by.update_command().unwrap_or("");
                match copy_to_clipboard(d.window(), command) {
                    Ok(()) => state.log(&format!("Copied to clipboard: {command}")),
                    Err(e) => state.log(&format!("Clipboard error: {e}")),
                }
            }
            IDD_AUTO_CHECK => state.set_check_updates(!state.check_updates.get()),
            _ => open_url(d.window(), RELEASES_PAGE),
        }),
        hwnd: Cell::new(null_mut()),
    };
    dialog.run();
    if confirmed.get() {
        start_update(state, update);
    }
}

unsafe fn start_update(state: &WindowState, update: Update) {
    // The dialog pumps messages, so another operation could have started.
    if state.busy.get() {
        return state.log("Wait for the end of the current operation, then update wgd.");
    }
    let Ok(exe) = std::env::current_exe() else {
        return state.log("The location of wgd.exe is not known.");
    };
    // The new version reads the settings while this window is still open.
    state.save_settings();
    state.begin_operation(
        format!("Downloading wgd {}", update.version),
        Progress::Part(0.0),
    );
    // Closing the window must wait for the end, so that the file is never half replaced.
    state.deleting.set(true);
    state.log(&format!("Downloading wgd {}...", update.version));
    let ctx = state.ctx.clone();
    let cancel = Arc::clone(&state.cancel.borrow());
    let queue = state.queue();
    thread::spawn(move || {
        let version = update.version;
        let install = || -> Result<(), String> {
            let new_exe = download_update(source().as_ref(), version, &cancel, &mut |got, all| {
                queue.push(UiEvent::Progress {
                    current: got,
                    total: all.unwrap_or(0),
                    activity: format!("Downloading wgd {version}"),
                });
            })?;
            if cancel.load(Ordering::Relaxed) {
                return Err("The update was stopped".to_string());
            }
            queue.push(UiEvent::LogLine("The SHA-256 checksum is correct.".into()));
            let current = Version::current();
            let replaced = replace_exe(&exe, &new_exe, version, current, &probe_version)?;
            start_updated(&exe, &ctx).map_err(|e| match replaced.roll_back() {
                Ok(()) => format!("{e}. The old version is active again"),
                Err(undo) => format!("{e}. The old version could not be restored: {undo}"),
            })
        };
        queue.push(UiEvent::UpdateFinished(install()));
    });
}

pub unsafe fn on_finished(state: &WindowState, result: Result<(), String>) {
    match result {
        // The window closes at the end of the operation, and the new version is already open.
        Ok(()) => state.close_pending.set(true),
        Err(e) => {
            state.log(&format!("wgd was not updated. {e}."));
            let text =
                format!("wgd was not updated. {e}.\n\nOpen the release page in your browser?");
            let flags = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
            if message_box(state.hwnd.get(), &text, "Update wgd", flags) == IDYES {
                open_url(state.hwnd.get(), RELEASES_PAGE);
            }
        }
    }
    state.finish_operation();
}

impl WindowState {
    pub(super) unsafe fn set_check_updates(&self, on: bool) {
        self.check_updates.set(on);
        self.sync_menu_checks();
        self.save_settings();
        self.log(if on {
            "wgd checks for updates when it starts, at most once a day."
        } else {
            "The automatic update check is off. Use Help > Check for Updates."
        });
    }

    /// Settings that other parts of the window saved meanwhile stay as they are.
    pub(super) unsafe fn save_settings(&self) {
        let settings = self.current_settings();
        if settings != UserState::load_settings(&self.state_dir) {
            if let Err(e) = UserState::save_settings(&self.state_dir, &settings) {
                self.log(&e);
            }
        }
    }
}
