//! Dialogs with one large body: rule audit/import, ignore list, cleanup history, WSL disk shrinker.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::{
    Dialogs::{
        OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    },
    DRAWITEMSTRUCT,
};
use windows_sys::Win32::UI::Controls::{
    EM_SETLIMITTEXT, EM_SETTABSTOPS, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_NONEWFOLDERBUTTON,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetDlgItem, GetWindowLongPtrW, SendMessageW, SetWindowLongPtrW,
    BM_SETCHECK, BS_AUTOCHECKBOX, CBN_SELCHANGE, CBS_DROPDOWNLIST, CBS_HASSTRINGS,
    CBS_OWNERDRAWFIXED, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CREATESTRUCTW, DM_GETDEFID,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, IDCANCEL, LBS_EXTENDEDSEL,
    LBS_HASSTRINGS, LBS_NOINTEGRALHEIGHT, LBS_OWNERDRAWFIXED, LB_ADDSTRING, LB_GETSELCOUNT,
    LB_GETSELITEMS, LB_RESETCONTENT, LB_SETHORIZONTALEXTENT, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DRAWITEM,
    WM_ERASEBKGND, WM_NCDESTROY, WM_NOTIFY, WM_SIZE, WS_CHILD, WS_HSCROLL, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use super::custom_draw::{self, look, ButtonKind, HeaderStyle};
use super::gfx::{Align, Rect, Scale};
use super::modal::{self, title_font, Answer, CardPlace, Tone, WM_CARD_PLACE};
use super::tree::group_digits;
use super::updater::IDD_UPDATE;
use super::win::{
    copy_to_clipboard, create_control, load_system_dll, measure_text, open_folder, place, scale,
    set_text, to_wide, window_text, RawProc,
};
use super::{create_name, dropdown, scroll, WindowState};
use crate::core::diagnostics::{
    audit_rules_toml, generate_wsl_repack_guide, load_cleanup_history, CleanupHistoryEntry,
    RuleAuditReport, WslRepackGuide,
};
use crate::core::engine::format_bytes;
use crate::core::fs_win32::file_size_exact;
use crate::core::personal_rule::{draft_personal_rule, inspect_folder, FolderContent};
use crate::core::projects::project_root_problem;
use crate::core::resolvers::WslDiskReport;
use crate::core::rule_store::{RuleStore, OVERRIDES_FILE};
use crate::core::rules::{
    install_rule_pack, load_rules_layered_all, parse_rules_toml, rule_pack_toml, Rule,
    EMBEDDED_RULES_TOML, EXTERNAL_RULES_FILE,
};
use crate::core::system::{UiSettings, UserState};
use crate::core::wsl_disk::{distro_of_disk, registered_wsl_distros, WslDistro};

const DIALOG_CLASS: &str = "WgdDialogClass";
const IDD_HEADER: usize = 3001;
const IDD_COMBO: usize = 3002;
const IDD_BODY: usize = 3003;
pub(super) const IDD_INSTALL: usize = 3010;
const IDD_REMOVE: usize = 3011;
const IDD_CLEAR: usize = 3012;
const IDD_OPEN_FOLDER: usize = 3013;
const IDD_COPY: usize = 3014;
const IDD_PICK_VHDX: usize = 3015;
const IDD_ADD_FOLDER: usize = 3016;
const IDD_SAVE_RULE: usize = 3017;
const IDD_SHRINK: usize = 3018;
const IDD_CLOSE: usize = IDCANCEL as usize;

/// Buttons that do what the dialog was opened for.
const PRIMARY_BUTTONS: [usize; 4] = [IDD_INSTALL, IDD_SAVE_RULE, IDD_SHRINK, IDD_UPDATE];

const TITLE_HEIGHT: i32 = 28;
const MAX_RULE_PACK_BYTES: u64 = 1024 * 1024;
const MAX_HISTORY_ENTRIES: usize = 200;
const MAX_TEXT_LENGTH: WPARAM = 0x7FFF_FFFE;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Body {
    Text,
    List,
}

pub(super) struct Button {
    id: usize,
    label: &'static str,
    width: i32,
}

pub(super) const fn button(id: usize, label: &'static str, width: i32) -> Button {
    Button { id, label, width }
}

#[allow(clippy::type_complexity)]
/// Every dialog is a header text, an optional combo box, one large body, an optional check box, and
/// a button row.
pub(super) struct Dialog<'a> {
    pub state: &'a WindowState,
    pub title: String,
    pub size: (i32, i32),
    pub has_combo: bool,
    /// Control id, label, and first state.
    pub check_box: Option<(usize, &'static str, bool)>,
    pub body: Body,
    pub buttons: Vec<Button>,
    /// Runs once after the controls exist and before the dialog is visible.
    pub on_init: Box<dyn Fn(&Dialog) + 'a>,
    /// Receives control ids. Combo boxes report only a changed selection.
    pub on_command: Box<dyn Fn(&Dialog, usize) + 'a>,
    pub hwnd: Cell<HWND>,
    /// Place of the frame around the body.
    pub body_frame: Cell<RECT>,
}

impl Dialog<'_> {
    pub fn window(&self) -> HWND {
        self.hwnd.get()
    }

    unsafe fn item(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd.get(), id as i32)
    }

    pub unsafe fn enable(&self, id: usize, enabled: bool) {
        EnableWindow(self.item(id), i32::from(enabled));
    }

    pub unsafe fn set_header(&self, text: &str) {
        set_text(self.item(IDD_HEADER), &edit_lines(text));
        self.refresh_layout();
    }

    pub unsafe fn set_body(&self, text: &str) {
        set_text(self.item(IDD_BODY), &edit_lines(text));
    }

    unsafe fn set_list(&self, items: &[String]) {
        let list = self.item(IDD_BODY);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for item in items {
            let wide = to_wide(item);
            SendMessageW(list, LB_ADDSTRING, 0, wide.as_ptr() as LPARAM);
        }
        let longest = items.iter().map(|i| i.chars().count()).max().unwrap_or(0) as i32;
        let extent = scale(7, self.state.dpi.get()) * longest;
        SendMessageW(list, LB_SETHORIZONTALEXTENT, extent as WPARAM, 0);
    }

    unsafe fn selected_indices(&self) -> Vec<usize> {
        let list = self.item(IDD_BODY);
        let count = SendMessageW(list, LB_GETSELCOUNT, 0, 0).max(0) as usize;
        let mut indices = vec![0i32; count];
        let copied = SendMessageW(
            list,
            LB_GETSELITEMS,
            count as WPARAM,
            indices.as_mut_ptr() as LPARAM,
        );
        indices.truncate(copied.max(0) as usize);
        indices.into_iter().map(|i| i as usize).collect()
    }

    unsafe fn copy(&self, text: &str) {
        match copy_to_clipboard(self.hwnd.get(), text) {
            Ok(()) => self.state.log("Copied to clipboard."),
            Err(e) => self.warn(&format!("Clipboard error: {e}")),
        }
    }

    unsafe fn warn(&self, text: &str) {
        self.state.log(text);
        self.state.tell(&self.title, text, Tone::Warning);
    }

    unsafe fn open_state_folder(&self) {
        let dir = &self.state.state_dir;
        if dir.is_dir() {
            open_folder(self.hwnd.get(), dir);
        } else {
            self.warn(&format!(
                "The state folder does not exist yet: {}",
                dir.display()
            ));
        }
    }

    unsafe fn create_controls(&self) {
        let hwnd = self.hwnd.get();
        let font = self.state.font.get();
        let base = WS_CHILD | WS_VISIBLE;
        let style = HeaderStyle {
            gfx: &self.state.gfx,
            theme: &self.state.theme,
        };
        create_control("STATIC", "", base | SS_NOPREFIX, hwnd, IDD_HEADER, font);
        if self.has_combo {
            let combo_style = (CBS_DROPDOWNLIST | CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32;
            let combo_style = base | WS_TABSTOP | combo_style;
            let combo = create_control("COMBOBOX", "", combo_style, hwnd, IDD_COMBO, font);
            dropdown::install(combo, style);
        }
        let body_base = base | WS_TABSTOP | WS_VSCROLL;
        let body = match self.body {
            Body::Text => {
                let edit_style = body_base | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
                create_name(hwnd, &self.title);
                let edit = create_control("EDIT", "", edit_style, hwnd, IDD_BODY, font);
                SendMessageW(edit, EM_SETLIMITTEXT, MAX_TEXT_LENGTH, 0);
                edit
            }
            Body::List => {
                let list_style =
                    LBS_EXTENDEDSEL | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS;
                let list_style = body_base | WS_HSCROLL | list_style as u32;
                create_name(hwnd, &self.title);
                create_control("LISTBOX", "", list_style, hwnd, IDD_BODY, font)
            }
        };
        scroll::install(body, style, |palette| palette.surface);
        if let Some((id, label, on)) = self.check_box {
            let style = base | WS_TABSTOP | BS_AUTOCHECKBOX as u32;
            let check = create_control("BUTTON", label, style, hwnd, id, font);
            SendMessageW(check, BM_SETCHECK, usize::from(on), 0);
        }
        for b in &self.buttons {
            create_control("BUTTON", b.label, base | WS_TABSTOP, hwnd, b.id, font);
        }
        create_control("BUTTON", "Close", base | WS_TABSTOP, hwnd, IDD_CLOSE, font);
    }

    fn px(&self, value: i32) -> i32 {
        scale(value, self.state.dpi.get())
    }

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let px = |v: i32| self.px(v);
        let (margin, gap) = (px(18), px(8));
        let inner_w = rc.right - 2 * margin;

        let mut y = margin + px(TITLE_HEIGHT) + px(6);
        let header = self.item(IDD_HEADER);
        let header_text = window_text(header);
        let header_h = if header_text.is_empty() {
            0
        } else {
            measure_text(self.state.font.get(), &header_text, inner_w).1
        };
        place(header, margin, y, inner_w, header_h);
        if header_h > 0 {
            y += header_h + px(12);
        }
        if self.has_combo {
            dropdown::place_combo(self.item(IDD_COMBO), margin, y, inner_w, px(30));
            y += px(30) + gap;
        }

        let button_h = px(32);
        let button_y = rc.bottom - margin - button_h;
        let mut body_end = button_y - px(14);
        if let Some((id, ..)) = self.check_box {
            body_end -= button_h;
            let check_y = body_end + px(6);
            place(self.item(id), margin - px(4), check_y, inner_w, button_h);
        }
        let body_h = (body_end - y).max(px(40));
        let body = self.item(IDD_BODY);
        let padding = match self.body {
            Body::List => {
                dropdown::set_row_height(body);
                (px(1), px(6))
            }
            Body::Text => (px(12), px(10)),
        };
        let (dx, dy) = padding;
        // The scroll bar stays near the right edge of the frame.
        let body_w = inner_w - dx - px(2);
        place(body, margin + dx, y + dy, body_w, (body_h - 2 * dy).max(0));
        self.body_frame.set(RECT {
            left: margin,
            top: y,
            right: margin + inner_w,
            bottom: y + body_h,
        });
        let mut x = margin;
        for b in &self.buttons {
            place(self.item(b.id), x, button_y, px(b.width), button_h);
            x += px(b.width) + gap;
        }
        let close_w = px(88);
        let close_x = rc.right - margin - close_w;
        place(self.item(IDD_CLOSE), close_x, button_y, close_w, button_h);
    }

    unsafe fn refresh_layout(&self) {
        self.layout();
        custom_draw::redraw_all(self.hwnd.get());
    }

    unsafe fn paint(&self, hdc: HDC) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let palette = self.state.theme.palette();
        let scale = Scale::of(self.state.dpi.get());
        let background = palette.window;
        self.state
            .gfx
            .paint(hdc, &rc, Some(background), background, &|p| {
                let margin = scale.px(18.0);
                let width = rc.right as f32 - 2.0 * margin;
                let title = Rect::new(margin, margin, width, scale.px(TITLE_HEIGHT as f32));
                p.text(
                    &self.title,
                    title,
                    title_font(scale),
                    Align::Left,
                    palette.text,
                );
                let frame = Rect::of(&self.body_frame.get());
                p.fill_round(frame, scale.px(6.0), palette.surface);
                p.stroke_round(frame, scale.px(6.0), 1.0, palette.line);
            });
    }

    /// Shows the dialog and returns after it is closed.
    pub unsafe fn run(self) {
        modal::register_class(DIALOG_CLASS, dialog_proc);
        let data = (&raw const self).cast();
        let state = self.state;
        state.run_card(DIALOG_CLASS, &self.title, "", data, &self.hwnd, IDCANCEL);
    }

    unsafe fn draw_button(&self, cd: &NMCUSTOMDRAW) -> LRESULT {
        let id = cd.hdr.idFrom;
        let kind = if self.check_box.is_some_and(|c| c.0 == id) {
            ButtonKind::CheckBox
        } else if PRIMARY_BUTTONS.contains(&id) {
            ButtonKind::Primary
        } else if id == IDD_CLOSE || self.buttons.iter().any(|b| b.id == id) {
            ButtonKind::Normal
        } else {
            return 0;
        };
        let (gfx, theme) = (&self.state.gfx, &self.state.theme);
        let background = Some(theme.palette().window);
        custom_draw::draw_button(cd, gfx, theme, look(kind, None), background)
    }

    pub unsafe fn close(&self) {
        self.state.close_card(self.hwnd.get());
    }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let dialog = &*(create.lpCreateParams as *const Dialog);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        dialog.hwnd.set(hwnd);
        dialog.create_controls();
        (dialog.on_init)(dialog);
        return 0;
    }
    // `Dialog::run` keeps the value alive until WM_NCDESTROY.
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let dialog = &*ptr;
    match msg {
        WM_SIZE => {
            dialog.layout();
            0
        }
        WM_CARD_PLACE => {
            let card = &mut *(lparam as *mut CardPlace);
            card.size = (dialog.px(dialog.size.0), dialog.px(dialog.size.1));
            0
        }
        DM_GETDEFID => modal::focused_button(hwnd),
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            dropdown::draw_row(dis, &dialog.state.gfx, &dialog.state.theme);
            1
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == IDD_CLOSE {
                dialog.close();
            } else if (id == IDD_COMBO && code == CBN_SELCHANGE)
                || (code == 0
                    && (dialog.buttons.iter().any(|b| b.id == id)
                        || dialog.check_box.is_some_and(|c| c.0 == id)))
            {
                (dialog.on_command)(dialog, id);
            }
            0
        }
        WM_CLOSE => {
            dialog.close();
            0
        }
        WM_ERASEBKGND => {
            dialog.paint(wparam as HDC);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => dialog
            .state
            .theme
            .control_color(msg, wparam as HDC, lparam as HWND, false),
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            dialog.draw_button(&*(lparam as *const NMCUSTOMDRAW))
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            dialog.hwnd.set(null_mut());
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// EDIT controls need CRLF line ends.
pub(super) fn edit_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

const RULE_FILES: [(&str, &str); 2] = [
    ("Rule packs (*.toml)", "*.toml"),
    ("All files (*.*)", "*.*"),
];

/// Shows the common "Open" dialog. `filter` holds `(label, pattern)` pairs.
unsafe fn pick_file(
    owner: HWND,
    title: &str,
    filter: &[(&str, &str)],
) -> Result<Option<PathBuf>, String> {
    file_dialog(owner, title, filter, None)
}

/// Shows the common "Save As" dialog for a rule file. It asks before it replaces a file.
pub(super) unsafe fn pick_new_file(
    owner: HWND,
    title: &str,
    name: &str,
) -> Result<Option<PathBuf>, String> {
    file_dialog(owner, title, &RULE_FILES, Some(name))
}

/// Never writes over the files that hold the rules themselves.
pub(super) fn write_export(path: &Path, text: &str, store: &RuleStore) -> Result<(), String> {
    let wanted = path.file_name().unwrap_or_default().to_ascii_lowercase();
    let is_own_file = [EXTERNAL_RULES_FILE, OVERRIDES_FILE]
        .iter()
        .any(|n| wanted == *n)
        && path.parent().is_some_and(|dir| store.is_rule_folder(dir));
    if is_own_file {
        return Err("wgd keeps your rules in this file. Choose another name.".to_string());
    }
    std::fs::write(path, text).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

/// `save_as` is the first name in a "Save As" dialog.
unsafe fn file_dialog(
    owner: HWND,
    title: &str,
    filter: &[(&str, &str)],
    save_as: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    type GetOpenFileNameFn = unsafe extern "system" fn(*mut OPENFILENAMEW) -> i32;

    // Not freed: shell extensions started by the dialog can outlive this call.
    let module = load_system_dll("comdlg32.dll");
    if module.is_null() {
        return Err("Could not load comdlg32.dll".to_string());
    }
    let name = match save_as {
        Some(_) => c"GetSaveFileNameW",
        None => c"GetOpenFileNameW",
    };
    let Some(proc) = GetProcAddress(module, name.as_ptr().cast()) else {
        return Err("The file dialog is not available".to_string());
    };
    let get_open_file_name = std::mem::transmute::<RawProc, GetOpenFileNameFn>(proc);

    let mut filter_wide: Vec<u16> = Vec::new();
    for (label, pattern) in filter {
        filter_wide.extend(to_wide(label));
        filter_wide.extend(to_wide(pattern));
    }
    filter_wide.push(0);
    let title = to_wide(title);
    let extension = to_wide("toml");
    let mut buffer: Vec<u16> = save_as.unwrap_or_default().encode_utf16().collect();
    buffer.resize(32 * 1024, 0);

    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter_wide.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
    if save_as.is_some() {
        ofn.Flags |= OFN_OVERWRITEPROMPT;
        ofn.lpstrDefExt = extension.as_ptr();
    } else {
        ofn.Flags |= OFN_FILEMUSTEXIST;
    }
    if get_open_file_name(&mut ofn) == 0 {
        return Ok(None);
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Ok(Some(PathBuf::from(String::from_utf16_lossy(
        &buffer[..len],
    ))))
}

fn read_rule_pack(path: &Path) -> Result<String, String> {
    let size = file_size_exact(path)
        .or_else(|| std::fs::metadata(path).ok().map(|m| m.len()))
        .ok_or_else(|| format!("Failed to inspect {}", path.display()))?;
    if size > MAX_RULE_PACK_BYTES {
        return Err(format!(
            "{} is too large for a rule pack ({})",
            path.display(),
            format_bytes(size)
        ));
    }
    std::fs::read_to_string(path)
        .map(|text| text.trim_start_matches('\u{feff}').to_string())
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))
}

pub unsafe fn import_rule_pack(state: &WindowState) {
    let path = match pick_file(state.hwnd.get(), "Import Rules", &RULE_FILES) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(e) => return state.log(&e),
    };
    match read_rule_pack(&path) {
        Ok(pack) => show_audit(state, &path.display().to_string(), pack, true),
        Err(e) => {
            state.log(&e);
            state.tell("Import Rules", &e, Tone::Warning);
        }
    }
}

pub unsafe fn pick_personal_rule(state: &WindowState) {
    let title = "Choose a folder whose full content can be deleted";
    if let Some(folder) = pick_folder(state.hwnd.get(), title) {
        create_personal_rule(state, &folder);
    }
}

/// Previews a rule for `folder` and saves it after a content check.
pub unsafe fn create_personal_rule(state: &WindowState, folder: &Path) {
    const INSPECT_LIMIT: Duration = Duration::from_millis(1500);
    let draft = load_rules_layered_all(state.exe_dir.as_deref(), &state.state_dir)
        .and_then(|rules| draft_personal_rule(folder, &rules, &state.ctx))
        .and_then(|rule| rule_pack_toml(vec![rule]));
    let pack = match draft {
        Ok(draft) => draft,
        Err(e) => {
            state.log(&format!("The folder was not added. {e}."));
            let text = format!("{e}.\n\nThe folder was not added.");
            state.tell("Add My Own Folder", &text, Tone::Warning);
            return;
        }
    };
    let content = inspect_folder(folder, INSPECT_LIMIT);
    let warnings = content.warnings();
    let header = format!(
        "{}\nEach scan will list this folder. If you clean it, EVERYTHING inside it goes to the Recycle Bin.\n\
         wgd never selects it by itself.",
        folder.display()
    );
    let body = personal_rule_text(&content, &pack);
    let dialog = Dialog {
        state,
        title: "Add My Own Folder".to_string(),
        size: (720, 500),
        has_combo: false,
        check_box: None,
        body: Body::Text,
        buttons: vec![button(IDD_SAVE_RULE, "Add Folder", 110)],
        on_init: Box::new(move |d| {
            d.set_header(&header);
            d.set_body(&body);
        }),
        on_command: Box::new(move |d, _| {
            if !warnings.is_empty() {
                let prompt = format!(
                    "This folder does not look like a cache. It holds:\n\n- {}\n\nAdd it anyway?",
                    warnings.join("\n- ")
                );
                let title = "Check the folder";
                if !state.confirm(title, &prompt, Tone::Warning, "Add anyway") {
                    return;
                }
            }
            match install_rule_pack(&state.state_dir, &pack, &state.ctx) {
                Ok(path) => {
                    d.enable(IDD_SAVE_RULE, false);
                    let text = format!(
                        "The rule is saved in {}. wgd scans again when you close this window, and then the list shows the folder. Nothing was deleted.",
                        path.display()
                    );
                    state.log(&text);
                    state.tell("Folder added", &text, Tone::Info);
                }
                Err(e) => d.warn(&e),
            }
        }),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

fn personal_rule_text(content: &FolderContent, pack: &str) -> String {
    let at_least = if content.partial { "at least " } else { "" };
    let mut out = format!(
        "CONTENT CHECK ({at_least}{} files)\n",
        group_digits(content.files)
    );
    let warnings = content.warnings();
    if warnings.is_empty() {
        out.push_str(
            "  No programs, media, documents, databases, or Git projects found.\n\
             \x20 This is not a guarantee. Add it only if you know this folder.\n",
        );
    }
    for warning in &warnings {
        out.push_str(&format!("  WARNING: {at_least}{warning}\n"));
    }
    if let Some(example) = &content.example {
        out.push_str(&format!("  Example: {}\n", example.display()));
    }
    out.push_str(&format!(
        "\nPROTECTED FOLDERS\n  Not touched by this rule.\n\nRULE\n{pack}"
    ));
    out
}

pub unsafe fn audit_embedded_rules(state: &WindowState) {
    show_audit(
        state,
        "Built-in rules",
        EMBEDDED_RULES_TOML.to_string(),
        false,
    );
}

/// Shows a longer text with a Close button.
pub(super) unsafe fn show_text(state: &WindowState, title: &str, header: &str, body: &str) {
    let dialog = Dialog {
        state,
        title: title.to_string(),
        size: (720, 480),
        has_combo: false,
        check_box: None,
        body: Body::Text,
        buttons: Vec::new(),
        on_init: Box::new(|d| {
            d.set_header(header);
            // A tab after a size, so that all paths start at the same place.
            let stop = 48u32;
            SendMessageW(
                d.item(IDD_BODY),
                EM_SETTABSTOPS,
                1,
                &raw const stop as LPARAM,
            );
            d.set_body(body);
        }),
        on_command: Box::new(|_, _| {}),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

pub(super) unsafe fn show_audit(
    state: &WindowState,
    source: &str,
    pack: String,
    can_install: bool,
) {
    // Install uses the audited text, not the file, which could change in between.
    let audit = audit_rules_toml(&pack, &state.ctx);
    let installable = matches!(&audit, Ok(r) if r.blocked_targets.is_empty() && r.total_rules > 0);
    let (header, body) = match &audit {
        Ok(report) => (audit_summary(source, report), audit_details(report)),
        Err(e) => (
            format!("{source}\nResult: INVALID"),
            format!("The file is not a valid rule pack.\n\n{e}"),
        ),
    };
    state.log(&format!(
        "Rule audit of {source}: {}",
        match &audit {
            Ok(r) if r.blocked_targets.is_empty() => "PASS",
            Ok(_) => "FAIL (blocked targets)",
            Err(_) => "INVALID",
        }
    ));
    let buttons = if can_install {
        vec![button(IDD_INSTALL, "Install the Rules", 230)]
    } else {
        Vec::new()
    };
    let dialog = Dialog {
        state,
        title: "Check of the Rules".to_string(),
        size: (760, 480),
        has_combo: false,
        check_box: None,
        body: Body::Text,
        buttons,
        on_init: Box::new(move |d| {
            d.set_header(&header);
            d.set_body(&body);
            d.enable(IDD_INSTALL, installable);
        }),
        on_command: Box::new(move |d, _| {
            let store = state.rule_store();
            let known = match rules_that_exist(&store, &pack) {
                Ok(known) => known,
                Err(e) => return d.warn(&e),
            };
            let mut keep = HashSet::new();
            if !known.is_empty() {
                let text = replace_question(&known);
                let (yes, no) = ("Replace", "Keep my rules");
                match state.ask("Replace these rules?", &text, Tone::Warning, yes, no) {
                    Answer::Accepted => {}
                    Answer::Declined => keep = known.into_iter().map(|(id, _)| id).collect(),
                    Answer::Dismissed | Answer::Other => return,
                }
            }
            match store.install_pack(&pack, &state.ctx, |rule| !keep.contains(&rule.id)) {
                Ok(path) => {
                    d.enable(IDD_INSTALL, false);
                    let text = format!(
                        "The rules are saved in {}. wgd scans again when you close the open windows.",
                        path.display()
                    );
                    state.log(&text);
                    state.tell("Rules installed", &text, Tone::Info);
                }
                Err(e) => d.warn(&e),
            }
        }),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

/// Id and name of the rules in the pack that wgd has already. Rules that would stay the same do not
/// count.
fn rules_that_exist(store: &RuleStore, pack: &str) -> Result<Vec<(String, String)>, String> {
    let current = store.load()?;
    let differs = |rule: &Rule| {
        let old = current.iter().find(|e| e.rule.id == rule.id);
        old.is_some_and(|old| old.rule != *rule)
    };
    let rules = parse_rules_toml(pack)?.into_iter();
    Ok(rules.filter(differs).map(|r| (r.id, r.name)).collect())
}

fn replace_question(known: &[(String, String)]) -> String {
    const MAX_NAMES: usize = 8;
    let mut text =
        "wgd already has these rules, and the file has another version of them:\n".to_string();
    for (_, name) in known.iter().take(MAX_NAMES) {
        text.push_str(&format!("\n- {name}"));
    }
    if known.len() > MAX_NAMES {
        text.push_str(&format!("\n(+{} more)", known.len() - MAX_NAMES));
    }
    text.push_str("\n\nReplace them, or keep yours and add only the new rules?");
    text
}

fn audit_summary(source: &str, report: &RuleAuditReport) -> String {
    let result = if report.blocked_targets.is_empty() {
        "PASS"
    } else {
        "FAIL - this pack cannot be installed"
    };
    format!(
        "{source}\nRules: {}   Accepted targets: {}   Read-only targets: {}   Blocked targets: {}   Warnings: {}\nResult: {result}",
        report.total_rules,
        report.accepted_targets,
        report.read_only_targets,
        report.blocked_targets.len(),
        report.warnings.len()
    )
}

fn audit_details(report: &RuleAuditReport) -> String {
    let mut out = String::new();
    if !report.blocked_targets.is_empty() {
        out.push_str("PROTECTED FOLDERS IN THESE RULES (not allowed)\n");
        for f in &report.blocked_targets {
            out.push_str(&format!(
                "  [{}] {}\n      Path: {}\n      Reason: {}\n",
                f.rule_id, f.target, f.expanded, f.reason
            ));
        }
        out.push('\n');
    }
    if !report.warnings.is_empty() {
        out.push_str("WARNINGS\n");
        for w in &report.warnings {
            out.push_str(&format!("  - {w}\n"));
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("The rules touch no protected folders.\n\n");
    }
    out.push_str(
        "wgd checks the protected folders (Hard Blocklist) again in each scan and cleanup.",
    );
    out
}

pub unsafe fn manage_ignore_list(state: &WindowState) {
    let dialog = Dialog {
        state,
        title: "Hidden Items".to_string(),
        size: (760, 460),
        has_combo: false,
        check_box: None,
        body: Body::List,
        buttons: vec![
            button(IDD_REMOVE, "Remove Selected", 120),
            button(IDD_CLEAR, "Clear All", 88),
            button(IDD_OPEN_FOLDER, "Open Settings Folder", 130),
        ],
        on_init: Box::new(|d| refresh_ignore_dialog(d)),
        on_command: Box::new(|d, id| match id {
            IDD_REMOVE => {
                let paths = sorted_ignore_list(d.state);
                let removed: HashSet<&String> = d
                    .selected_indices()
                    .into_iter()
                    .filter_map(|i| paths.get(i))
                    .collect();
                if !removed.is_empty() {
                    let kept = paths.iter().filter(|p| !removed.contains(p)).cloned();
                    save_ignore_list(d, kept.collect(), removed.len());
                }
            }
            IDD_CLEAR => {
                let count = d.state.ignore_list.borrow().len();
                let prompt = format!("Show all {count} hidden path(s) again in the next scan?");
                let state = d.state;
                if count > 0 && state.confirm("Clear All", &prompt, Tone::Warning, "Show all") {
                    save_ignore_list(d, HashSet::new(), count);
                }
            }
            _ => d.open_state_folder(),
        }),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

fn sorted_ignore_list(state: &WindowState) -> Vec<String> {
    let mut paths: Vec<String> = state.ignore_list.borrow().iter().cloned().collect();
    paths.sort();
    paths
}

unsafe fn save_ignore_list(dialog: &Dialog, list: HashSet<String>, removed: usize) {
    let state = dialog.state;
    if let Err(e) = UserState::save_ignore_lists(&state.ignore_dirs, &list) {
        return dialog.warn(&format!("The list was not saved: {e}"));
    }
    state.ignore_list.replace(list);
    state.log(&format!(
        "{removed} path(s) are no longer hidden. Click Scan to see them again."
    ));
    refresh_ignore_dialog(dialog);
}

unsafe fn refresh_ignore_dialog(dialog: &Dialog) {
    let state = dialog.state;
    let paths = sorted_ignore_list(state);
    dialog.set_header(&format!(
        "wgd never lists or deletes these {} path(s). Remove a line to see it again.\nFolder of the settings: {}\nExtra rules: {}",
        paths.len(),
        state.state_dir.display(),
        external_rules_status(state.exe_dir.as_deref(), &state.state_dir)
    ));
    dialog.set_list(&paths);
    dialog.enable(IDD_REMOVE, !paths.is_empty());
    dialog.enable(IDD_CLEAR, !paths.is_empty());
}

pub unsafe fn manage_project_folders(state: &WindowState) {
    let dialog = Dialog {
        state,
        title: "Project Folders".to_string(),
        size: (680, 380),
        has_combo: false,
        check_box: None,
        body: Body::List,
        buttons: vec![
            button(IDD_ADD_FOLDER, "Add Folder...", 110),
            button(IDD_REMOVE, "Remove Selected", 120),
        ],
        on_init: Box::new(|d| refresh_project_dialog(d)),
        on_command: Box::new(|d, id| {
            let mut folders = d.state.project_folders.borrow().clone();
            if id == IDD_ADD_FOLDER {
                let Some(folder) = pick_folder(d.state.hwnd.get(), "Choose a folder with projects")
                else {
                    return;
                };
                if let Some(reason) = project_root_problem(&folder, &d.state.ctx) {
                    return d.warn(&format!("{} cannot be used: {reason}.", folder.display()));
                }
                if folders.contains(&folder) {
                    return;
                }
                folders.push(folder);
            } else {
                let removed = d.selected_indices();
                if removed.is_empty() {
                    return;
                }
                let mut index = 0;
                folders.retain(|_| {
                    index += 1;
                    !removed.contains(&(index - 1))
                });
            }
            save_project_folders(d, folders);
        }),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

unsafe fn save_project_folders(dialog: &Dialog, folders: Vec<PathBuf>) {
    let state = dialog.state;
    let settings = UiSettings {
        project_folders: folders.clone(),
        ..UserState::load_settings(&state.state_dir)
    };
    if let Err(e) = UserState::save_settings(&state.state_dir, &settings) {
        return dialog.warn(&e);
    }
    state.log(&format!(
        "Project folders: {}. Click Scan to use the new list.",
        folders.len()
    ));
    state.project_folders.replace(folders);
    refresh_project_dialog(dialog);
}

unsafe fn refresh_project_dialog(dialog: &Dialog) {
    let folders: Vec<String> = dialog
        .state
        .project_folders
        .borrow()
        .iter()
        .map(|f| f.display().to_string())
        .collect();
    dialog.set_header(
        "Scan searches these folders and all folders inside them for projects.\n\
         It lists node_modules, .venv, target, and similar folders to review. It never selects them by itself.\n\
         Your source code is never a target.",
    );
    dialog.set_list(&folders);
    dialog.enable(IDD_REMOVE, !folders.is_empty());
}

pub(super) unsafe fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
    let com = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    let title = to_wide(title);
    let mut info: BROWSEINFOW = std::mem::zeroed();
    info.hwndOwner = owner;
    info.lpszTitle = title.as_ptr();
    info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON;
    let item = SHBrowseForFolderW(&info);
    let mut folder = None;
    if !item.is_null() {
        let mut buffer = [0u16; 260];
        if SHGetPathFromIDListW(item, buffer.as_mut_ptr()) != 0 {
            let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
            folder = Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])));
        }
        CoTaskMemFree(item as *const _);
    }
    if com >= 0 {
        CoUninitialize();
    }
    folder
}

fn external_rules_status(exe_dir: Option<&Path>, state_dir: &Path) -> String {
    let mut dirs = vec![state_dir];
    dirs.extend(exe_dir.filter(|d| *d != state_dir));
    let found: Vec<String> = dirs
        .into_iter()
        .map(|dir| dir.join(EXTERNAL_RULES_FILE))
        .filter(|path| path.is_file())
        .map(|path| {
            let rules = std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| parse_rules_toml(&text));
            match rules {
                Ok(rules) => format!("{} ({} rules)", path.display(), rules.len()),
                Err(_) => format!("{} (INVALID, scan will fail)", path.display()),
            }
        })
        .collect();
    if found.is_empty() {
        "none".to_string()
    } else {
        found.join("; ")
    }
}

pub unsafe fn show_history(state: &WindowState) {
    let history = load_cleanup_history(&state.state_dir);
    let live = history.iter().filter(|h| !h.dry_run);
    let freed: u64 = live
        .clone()
        .fold(0u64, |acc, h| acc.saturating_add(h.total_bytes_freed));
    let header = format!(
        "Cleanups and previews: {} ({} cleanups)   Total freed: {}\nFolder of the logs: {}",
        history.len(),
        live.count(),
        format_bytes(freed),
        state.state_dir.display()
    );
    let body = history_text(&history);
    let dialog = Dialog {
        state,
        title: "Cleanup History".to_string(),
        size: (760, 500),
        has_combo: false,
        check_box: None,
        body: Body::Text,
        buttons: vec![button(IDD_OPEN_FOLDER, "Open Logs Folder", 130)],
        on_init: Box::new(move |d| {
            d.set_header(&header);
            d.set_body(&body);
        }),
        on_command: Box::new(|d, _| d.open_state_folder()),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
}

fn history_text(history: &[CleanupHistoryEntry]) -> String {
    if history.is_empty() {
        return "There was no cleanup yet.".to_string();
    }
    let mut out = String::new();
    for h in history.iter().take(MAX_HISTORY_ENTRIES) {
        out.push_str(&format!(
            "{}   [{}]   {}\n    {} {} in {} files, {} item(s); {} in use, {} protected\n",
            h.timestamp.replace('T', " "),
            if h.dry_run { "Preview" } else { "Cleanup" },
            if h.is_elevated {
                "Administrator"
            } else {
                "Standard"
            },
            if h.dry_run { "Would free" } else { "Freed" },
            format_bytes(h.total_bytes_freed),
            group_digits(h.total_files_deleted),
            h.rule_count,
            group_digits(h.total_skipped_locked),
            group_digits(h.total_skipped_blocked)
        ));
        if h.total_bytes_recycled > 0 {
            let verb = if h.dry_run { "Would go" } else { "Moved" };
            let size = format_bytes(h.total_bytes_recycled);
            out.push_str(&format!("    {verb} to the Recycle Bin: {size}\n"));
        }
        for d in &h.drive_deltas {
            let sign = if d.delta_bytes < 0 { '-' } else { '+' };
            out.push_str(&format!(
                "    {} free space {sign}{} ({} -> {})\n",
                d.root,
                format_bytes(d.delta_bytes.unsigned_abs()),
                format_bytes(d.free_before),
                format_bytes(d.free_after)
            ));
        }
        out.push('\n');
    }
    if history.len() > MAX_HISTORY_ENTRIES {
        out.push_str(&format!(
            "... {} older run(s) are not shown.",
            history.len() - MAX_HISTORY_ENTRIES
        ));
    }
    out
}

pub unsafe fn show_wsl_assistant(state: &WindowState) {
    let distros = registered_wsl_distros();
    let mut known = state.wsl_reports.borrow().clone();
    for distro in &distros {
        let listed = known
            .iter()
            .any(|d| distro_of_disk(std::slice::from_ref(distro), &d.path).is_some());
        if let (false, Some(bytes)) = (listed, file_size_exact(&distro.disk)) {
            known.push(WslDiskReport {
                path: distro.disk.clone(),
                bytes,
                read_only: true,
            });
        }
    }
    known.sort_by_key(|disk| std::cmp::Reverse(disk.bytes));
    let disks = RefCell::new(known);
    let selected: RefCell<Option<WslDistro>> = RefCell::new(None);
    let confirmed: Cell<bool> = Cell::new(false);
    let guide: RefCell<Option<WslRepackGuide>> = RefCell::new(None);

    let show_disk = |d: &Dialog, index: usize| {
        let next = disks
            .borrow()
            .get(index)
            .map(|disk| generate_wsl_repack_guide(&disk.path, disk.bytes));
        if let Some(g) = &next {
            let distro = distro_of_disk(&distros, &g.vhdx_path).cloned();
            let header = match &distro {
                Some(distro) => format!(
                    "WSL distro: {}\n[Shrink Disk...] returns the empty space to Windows and keeps your Linux files.\nThe commands below are the manual method. wgd never runs them.",
                    distro.name
                ),
                None => format!(
                    "{}\nwgd cannot shrink this disk, because it is not the disk of a WSL distro of this user.\nThe commands below are the manual method. wgd never runs them.",
                    g.title
                ),
            };
            d.set_header(&header);
            d.enable(IDD_SHRINK, distro.is_some() && !state.busy.get());
            selected.replace(distro);
            d.set_body(&format!(
                "{}\n\nPOWERSHELL COMMANDS\n\n{}",
                g.instructions,
                copy_ready_commands(g)
            ));
        } else {
            d.set_header("No virtual disk is known yet.");
            d.enable(IDD_SHRINK, false);
            d.set_body(
                "Click Scan first to find WSL and Docker virtual disks, or use [Choose .vhdx File].\n\n\
                 Usual locations:\n\
                 - %LOCALAPPDATA%\\Packages\\<distro package>\\LocalState\\ext4.vhdx\n\
                 - %LOCALAPPDATA%\\wsl\\<id>\\ext4.vhdx\n\
                 - %LOCALAPPDATA%\\Docker\\wsl\\disk\\docker_data.vhdx",
            );
        }
        d.enable(IDD_COPY, next.is_some());
        guide.replace(next);
    };
    let add_to_combo = |d: &Dialog, disk: &WslDiskReport| {
        let label = to_wide(&format!(
            "{}  ({})",
            disk.path.display(),
            format_bytes(disk.bytes)
        ));
        SendMessageW(d.item(IDD_COMBO), CB_ADDSTRING, 0, label.as_ptr() as LPARAM);
    };

    let dialog = Dialog {
        state,
        title: "Shrink WSL Disk".to_string(),
        size: (780, 560),
        has_combo: true,
        check_box: None,
        body: Body::Text,
        buttons: vec![
            button(IDD_SHRINK, "Shrink Disk...", 120),
            button(IDD_COPY, "Copy Commands to Clipboard", 190),
            button(IDD_PICK_VHDX, "Choose .vhdx File...", 140),
        ],
        on_init: Box::new(|d| {
            for disk in disks.borrow().iter() {
                add_to_combo(d, disk);
            }
            SendMessageW(d.item(IDD_COMBO), CB_SETCURSEL, 0, 0);
            show_disk(d, 0);
        }),
        on_command: Box::new(|d, id| match id {
            IDD_COMBO => {
                let index = SendMessageW(d.item(IDD_COMBO), CB_GETCURSEL, 0, 0);
                if index >= 0 {
                    show_disk(d, index as usize);
                }
            }
            IDD_SHRINK => {
                let Some(distro) = selected.borrow().clone() else {
                    return;
                };
                if confirm_shrink(d, &distro) {
                    confirmed.set(true);
                    d.close();
                }
            }
            IDD_COPY => {
                let text = guide.borrow().as_ref().map(copy_ready_commands);
                if let Some(text) = text {
                    d.copy(&edit_lines(&text));
                }
            }
            _ => {
                let filter = [("Virtual disks (*.vhdx)", "*.vhdx")];
                match pick_file(d.state.hwnd.get(), "Choose a WSL virtual disk", &filter) {
                    Ok(Some(path)) => {
                        let disk = WslDiskReport {
                            bytes: file_size_exact(&path).unwrap_or(0),
                            path,
                            read_only: true,
                        };
                        add_to_combo(d, &disk);
                        disks.borrow_mut().push(disk);
                        let index = disks.borrow().len() - 1;
                        SendMessageW(d.item(IDD_COMBO), CB_SETCURSEL, index as WPARAM, 0);
                        show_disk(d, index);
                    }
                    Ok(None) => {}
                    Err(e) => d.warn(&e),
                }
            }
        }),
        hwnd: Cell::new(null_mut()),
        body_frame: Cell::default(),
    };
    dialog.run();
    if confirmed.get() {
        if let Some(distro) = selected.take() {
            state.start_wsl_shrink(distro);
        }
    }
}

unsafe fn confirm_shrink(d: &Dialog, distro: &WslDistro) -> bool {
    let mode = if d.state.is_dry_run() {
        "Preview only is on: wgd only shows the steps in the log."
    } else {
        "Preview only is off: wgd starts now."
    };
    let prompt = format!(
        "Shrink the disk of {}?\n{}\n\n\
         1. Linux releases its empty blocks (fstrim).\n\
         2. wgd runs wsl --shutdown. This stops ALL distros and Docker Desktop, so save your work in WSL first.\n\
         3. Windows compacts the disk file. This can take some minutes. You cannot use this distro meanwhile.\n\n\
         Your Linux files do not change. As with every disk operation, keep a backup of important files.\n\n{mode}",
        distro.name,
        distro.disk.display()
    );
    let accept = if d.state.is_dry_run() {
        "Show the steps"
    } else {
        "Shrink now"
    };
    let title = "Shrink WSL Disk";
    d.state.confirm(title, &prompt, Tone::Warning, accept)
}

/// A terminal runs every line of a multi-line paste. The command that deletes a distro is
/// therefore commented out, so that a paste cannot run it before the backup is verified.
fn copy_ready_commands(guide: &WslRepackGuide) -> String {
    let mut out = format!(
        "# {}\n# Run these commands ONE AT A TIME.\n",
        guide.vhdx_path.display()
    );
    for command in &guide.commands {
        if command.contains("--unregister") {
            out.push_str(
                "# DESTRUCTIVE: deletes the distro. Remove the leading '#' only after you verify the backup.\n# ",
            );
        }
        out.push_str(command);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diagnostics::DriveSpaceDelta;

    #[test]
    fn copied_wsl_commands_never_contain_a_live_unregister() {
        let guide = generate_wsl_repack_guide(Path::new(r"C:\x\ext4.vhdx"), 1);
        let text = copy_ready_commands(&guide);
        assert!(text.contains("wsl --export"));
        assert!(text.contains("--unregister"));
        for line in text.lines().filter(|l| l.contains("--unregister")) {
            assert!(line.starts_with('#'), "live destructive line: {line}");
        }
    }

    #[test]
    fn history_text_shows_mode_and_signed_drive_delta() {
        let entry = CleanupHistoryEntry {
            path: PathBuf::from("wgd-log-x.json"),
            timestamp: "2026-01-02T03:04:05".into(),
            dry_run: false,
            total_bytes_recycled: 0,
            is_elevated: true,
            total_bytes_freed: 2048,
            total_files_deleted: 1500,
            total_skipped_locked: 1,
            total_skipped_blocked: 0,
            rule_count: 2,
            drive_deltas: vec![DriveSpaceDelta {
                root: r"C:\".into(),
                free_before: 4096,
                free_after: 2048,
                delta_bytes: -2048,
            }],
        };
        let text = history_text(&[entry]);
        assert!(text.contains("2026-01-02 03:04:05   [Cleanup]   Administrator"));
        assert!(text.contains("Freed 2.0 KB in 1,500 files, 2 item(s); 1 in use, 0 protected"));
        assert!(text.contains(r"C:\ free space -2.0 KB (4.0 KB -> 2.0 KB)"));
        assert!(history_text(&[]).contains("no cleanup yet"));
    }
}
