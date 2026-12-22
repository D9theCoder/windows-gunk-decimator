//! Native modal dialogs: rule audit/import, ignore list, cleanup history, WSL disk shrinker.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{UpdateWindow, HDC};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use windows_sys::Win32::System::SystemServices::SS_NOPREFIX;
use windows_sys::Win32::UI::Controls::Dialogs::{
    OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_NONEWFOLDERBUTTON,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetDlgItem, GetMessageW, GetWindowLongPtrW, GetWindowRect, IsDialogMessageW,
    LoadCursorW, PostQuitMessage, RegisterClassExW, SendMessageW, SetWindowLongPtrW, ShowWindow,
    TranslateMessage, BM_SETCHECK, BS_AUTOCHECKBOX, CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CREATESTRUCTW, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY,
    GWLP_USERDATA, IDCANCEL, IDC_ARROW, IDYES, LBS_EXTENDEDSEL, LBS_NOINTEGRALHEIGHT, LB_ADDSTRING,
    LB_GETSELCOUNT, LB_GETSELITEMS, LB_RESETCONTENT, LB_SETHORIZONTALEXTENT, MB_DEFBUTTON2,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MINMAXINFO, MSG, SW_SHOW, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_NCDESTROY, WM_NOTIFY, WM_SIZE, WNDCLASSEXW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_DLGMODALFRAME, WS_HSCROLL, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_THICKFRAME, WS_VISIBLE, WS_VSCROLL,
};

use super::custom_draw::{self, look, ButtonKind};
use super::tree::group_digits;
use super::updater::IDD_UPDATE;
use super::win::{
    copy_to_clipboard, create_control, fit_into, instance, load_system_dll, message_box,
    open_folder, place, scale, set_text, to_wide, work_area, RawProc,
};
use super::WindowState;
use crate::core::diagnostics::{
    audit_rules_toml, generate_wsl_repack_guide, load_cleanup_history, CleanupHistoryEntry,
    RuleAuditReport, WslRepackGuide,
};
use crate::core::engine::format_bytes;
use crate::core::fs_win32::file_size_exact;
use crate::core::personal_rule::{draft_personal_rule, inspect_folder, FolderContent};
use crate::core::projects::project_root_problem;
use crate::core::resolvers::WslDiskReport;
use crate::core::rules::{
    install_rule_pack, load_rules_layered_all, parse_rules_toml, rule_pack_toml,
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

const MIN_DIALOG_WIDTH: i32 = 560;
const MIN_DIALOG_HEIGHT: i32 = 320;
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
    pub header_lines: i32,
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
        message_box(self.hwnd.get(), text, "wgd", MB_OK | MB_ICONWARNING);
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
        create_control("STATIC", "", base | SS_NOPREFIX, hwnd, IDD_HEADER, font);
        if self.has_combo {
            create_control(
                "COMBOBOX",
                "",
                base | WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                hwnd,
                IDD_COMBO,
                font,
            );
        }
        let body_base = base | WS_TABSTOP | WS_BORDER | WS_VSCROLL;
        match self.body {
            Body::Text => {
                let style = (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
                let edit = create_control("EDIT", "", body_base | style, hwnd, IDD_BODY, font);
                SendMessageW(edit, EM_SETLIMITTEXT, MAX_TEXT_LENGTH, 0);
            }
            Body::List => {
                let style = WS_HSCROLL | (LBS_EXTENDEDSEL | LBS_NOINTEGRALHEIGHT) as u32;
                create_control("LISTBOX", "", body_base | style, hwnd, IDD_BODY, font);
            }
        }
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

    unsafe fn layout(&self) {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut rc);
        let px = |v: i32| scale(v, self.state.dpi.get());
        let (margin, gap) = (px(16), px(8));
        let inner_w = rc.right - 2 * margin;

        let mut y = margin;
        let header_h = px(18) * self.header_lines;
        place(self.item(IDD_HEADER), margin, y, inner_w, header_h);
        y += header_h + gap;
        if self.has_combo {
            place(self.item(IDD_COMBO), margin, y, inner_w, px(200));
            y += px(26) + gap;
        }

        let button_h = px(32);
        let button_y = rc.bottom - margin - button_h;
        let mut body_end = button_y - px(12);
        if let Some((id, ..)) = self.check_box {
            body_end -= button_h;
            place(
                self.item(id),
                margin - px(4),
                body_end + px(4),
                inner_w,
                button_h,
            );
            body_end -= px(4);
        }
        place(
            self.item(IDD_BODY),
            margin,
            y,
            inner_w,
            (body_end - y).max(px(40)),
        );
        let mut x = margin;
        for b in &self.buttons {
            place(self.item(b.id), x, button_y, px(b.width), button_h);
            x += px(b.width) + gap;
        }
        let close_w = px(88);
        place(
            self.item(IDD_CLOSE),
            rc.right - margin - close_w,
            button_y,
            close_w,
            button_h,
        );
    }

    /// Shows the dialog and returns after it is closed. The owner is disabled meanwhile, but its
    /// worker events are still processed by the nested message loop.
    pub unsafe fn run(self) {
        register_class();
        let owner = self.state.hwnd.get();
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN;
        let bounds = centered_bounds(owner, self.size, self.state.dpi.get(), style);
        let class = to_wide(DIALOG_CLASS);
        let title = to_wide(&self.title);
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            class.as_ptr(),
            title.as_ptr(),
            style,
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            owner,
            null_mut(),
            instance(),
            (&raw const self).cast(),
        );
        if hwnd.is_null() {
            self.state
                .log(&format!("Could not open dialog: {}", self.title));
            return;
        }
        self.state.theme.apply(hwnd);
        EnableWindow(owner, 0);
        ShowWindow(hwnd, SW_SHOW);
        // Paints now, so that a dark dialog does not start with a white flash.
        UpdateWindow(hwnd);
        SetFocus(self.item(IDD_CLOSE));

        let mut msg: MSG = std::mem::zeroed();
        while !self.hwnd.get().is_null() {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                0 => {
                    // The quit message belongs to the main loop.
                    PostQuitMessage(msg.wParam as i32);
                    break;
                }
                -1 => break,
                _ => {}
            }
            if IsDialogMessageW(self.hwnd.get(), &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !self.hwnd.get().is_null() {
            self.close();
        }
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

    /// Enables the owner before the dialog disappears; otherwise Windows would activate another
    /// application.
    pub unsafe fn close(&self) {
        EnableWindow(self.state.hwnd.get(), 1);
        DestroyWindow(self.hwnd.get());
    }
}

unsafe fn register_class() {
    let class = to_wide(DIALOG_CLASS);
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(dialog_proc);
    wc.hInstance = instance();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = class.as_ptr();
    // Fails harmlessly if an earlier dialog already registered the class.
    RegisterClassExW(&wc);
}

unsafe fn centered_bounds(owner: HWND, size: (i32, i32), dpi: u32, style: u32) -> RECT {
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: scale(size.0, dpi),
        bottom: scale(size.1, dpi),
    };
    AdjustWindowRectEx(&mut frame, style, 0, WS_EX_DLGMODALFRAME);
    let width = frame.right - frame.left;
    let height = frame.bottom - frame.top;
    let mut parent: RECT = std::mem::zeroed();
    GetWindowRect(owner, &mut parent);
    let left = parent.left + (parent.right - parent.left - width) / 2;
    let top = parent.top + (parent.bottom - parent.top - height) / 2;
    fit_into(work_area(owner), left, top, width, height)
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
        dialog.layout();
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
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam as *mut MINMAXINFO);
            info.ptMinTrackSize.x = scale(MIN_DIALOG_WIDTH, dialog.state.dpi.get());
            info.ptMinTrackSize.y = scale(MIN_DIALOG_HEIGHT, dialog.state.dpi.get());
            0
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
            dialog.state.theme.erase_window(hwnd, wparam as HDC);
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
fn edit_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// Shows the common "Open" dialog. `filter` holds `(label, pattern)` pairs.
unsafe fn pick_file(
    owner: HWND,
    title: &str,
    filter: &[(&str, &str)],
) -> Result<Option<PathBuf>, String> {
    type GetOpenFileNameFn = unsafe extern "system" fn(*mut OPENFILENAMEW) -> i32;

    // Not freed: shell extensions started by the dialog can outlive this call.
    let module = load_system_dll("comdlg32.dll");
    if module.is_null() {
        return Err("Could not load comdlg32.dll".to_string());
    }
    let Some(proc) = GetProcAddress(module, c"GetOpenFileNameW".as_ptr().cast()) else {
        return Err("GetOpenFileNameW is not available".to_string());
    };
    let get_open_file_name = std::mem::transmute::<RawProc, GetOpenFileNameFn>(proc);

    let mut filter_wide: Vec<u16> = Vec::new();
    for (label, pattern) in filter {
        filter_wide.extend(to_wide(label));
        filter_wide.extend(to_wide(pattern));
    }
    filter_wide.push(0);
    let title = to_wide(title);
    let mut buffer = vec![0u16; 32 * 1024];

    let mut ofn: OPENFILENAMEW = std::mem::zeroed();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner;
    ofn.lpstrFilter = filter_wide.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags =
        OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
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
    let filter = [
        ("Rule packs (*.toml)", "*.toml"),
        ("All files (*.*)", "*.*"),
    ];
    let path = match pick_file(state.hwnd.get(), "Import & Audit Rule Pack", &filter) {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(e) => return state.log(&e),
    };
    match read_rule_pack(&path) {
        Ok(pack) => show_audit(state, &path.display().to_string(), pack, true),
        Err(e) => {
            state.log(&e);
            message_box(
                state.hwnd.get(),
                &e,
                "Import Rule Pack",
                MB_OK | MB_ICONWARNING,
            );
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
        .and_then(|rule| Ok((rule.id.clone(), rule_pack_toml(vec![rule])?)));
    let (id, pack) = match draft {
        Ok(draft) => draft,
        Err(e) => {
            state.log(&format!("No personal rule was created. {e}."));
            message_box(
                state.hwnd.get(),
                &format!("{e}.\n\nNo rule was created."),
                "Create Personal Rule",
                MB_OK | MB_ICONWARNING,
            );
            return;
        }
    };
    let content = inspect_folder(folder, INSPECT_LIMIT);
    let warnings = content.warnings();
    let header = format!(
        "{}\nA cleanup with this rule deletes EVERYTHING inside this folder.\n\
         The rule is Tier 2: it is never checked by default.",
        folder.display()
    );
    let body = personal_rule_text(&content, &pack);
    let dialog = Dialog {
        state,
        title: "Create Personal Rule".to_string(),
        size: (720, 500),
        header_lines: 3,
        has_combo: false,
        check_box: None,
        body: Body::Text,
        buttons: vec![button(IDD_SAVE_RULE, "Save Rule", 110)],
        on_init: Box::new(move |d| {
            d.set_header(&header);
            d.set_body(&body);
        }),
        on_command: Box::new(move |d, _| {
            if !warnings.is_empty() {
                let prompt = format!(
                    "This folder does not look like a cache. It holds:\n\n- {}\n\nSave the rule anyway?",
                    warnings.join("\n- ")
                );
                let flags = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
                if message_box(d.hwnd.get(), &prompt, "Check the Folder", flags) != IDYES {
                    return;
                }
            }
            match install_rule_pack(&state.state_dir, &pack, &state.ctx) {
                Ok(path) => {
                    d.enable(IDD_SAVE_RULE, false);
                    let text = format!(
                        "Rule \"{id}\" saved in {}. Run Scan to use it. Nothing was deleted.",
                        path.display()
                    );
                    state.log(&text);
                    message_box(
                        d.hwnd.get(),
                        &text,
                        "Personal Rule Saved",
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
                Err(e) => d.warn(&e),
            }
        }),
        hwnd: Cell::new(null_mut()),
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
             \x20 This is not a guarantee. Save the rule only if you know this folder.\n",
        );
    }
    for warning in &warnings {
        out.push_str(&format!("  WARNING: {at_least}{warning}\n"));
    }
    if let Some(example) = &content.example {
        out.push_str(&format!("  Example: {}\n", example.display()));
    }
    out.push_str(&format!("\nHARD BLOCKLIST AUDIT\n  PASS\n\nRULE\n{pack}"));
    out
}

pub unsafe fn audit_embedded_rules(state: &WindowState) {
    show_audit(
        state,
        "Embedded default rules",
        EMBEDDED_RULES_TOML.to_string(),
        false,
    );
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
        vec![button(
            IDD_INSTALL,
            "Install / Merge into wgd-rules.toml",
            230,
        )]
    } else {
        Vec::new()
    };
    let dialog = Dialog {
        state,
        title: "Rule Pack Audit".to_string(),
        size: (760, 480),
        header_lines: 3,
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
            match install_rule_pack(&state.state_dir, &pack, &state.ctx) {
                Ok(path) => {
                    d.enable(IDD_INSTALL, false);
                    let text = format!(
                        "Rule pack merged into {}. Run Scan to use the new rules.",
                        path.display()
                    );
                    state.log(&text);
                    message_box(
                        d.hwnd.get(),
                        &text,
                        "Rule Pack Installed",
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
                Err(e) => d.warn(&e),
            }
        }),
        hwnd: Cell::new(null_mut()),
    };
    dialog.run();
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
        out.push_str("BLOCKED TARGETS (Hard Blocklist)\n");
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
        out.push_str("No blocked targets and no warnings.\n\n");
    }
    out.push_str("The Hard Blocklist always applies during scan and cleanup, for every rule.");
    out
}

pub unsafe fn manage_ignore_list(state: &WindowState) {
    let dialog = Dialog {
        state,
        title: "Ignore List & Overrides".to_string(),
        size: (760, 460),
        header_lines: 3,
        has_combo: false,
        check_box: None,
        body: Body::List,
        buttons: vec![
            button(IDD_REMOVE, "Remove Selected", 120),
            button(IDD_CLEAR, "Clear All", 88),
            button(IDD_OPEN_FOLDER, "Open State Folder", 130),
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
                let prompt = format!("Remove all {count} path(s) from the ignore list?");
                let flags = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
                if count > 0 && message_box(d.hwnd.get(), &prompt, "Clear All", flags) == IDYES {
                    save_ignore_list(d, HashSet::new(), count);
                }
            }
            _ => d.open_state_folder(),
        }),
        hwnd: Cell::new(null_mut()),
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
        return dialog.warn(&format!("Failed to save ignore list: {e}"));
    }
    state.ignore_list.replace(list);
    state.log(&format!(
        "Removed {removed} path(s) from wgd-ignore.json. Run Scan to show them again."
    ));
    refresh_ignore_dialog(dialog);
}

unsafe fn refresh_ignore_dialog(dialog: &Dialog) {
    let state = dialog.state;
    let paths = sorted_ignore_list(state);
    dialog.set_header(&format!(
        "Ignored paths in wgd-ignore.json: {}\nState folder: {}\nExternal rules: {}",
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
        header_lines: 3,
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
                let Some(folder) = pick_folder(d.hwnd.get(), "Choose a folder with projects")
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
        "Project folders: {}. Run Scan to use the new list.",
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
         It lists node_modules, .venv, target, and similar folders as Tier 2, never checked by default.\n\
         Your source code is never a target.",
    );
    dialog.set_list(&folders);
    dialog.enable(IDD_REMOVE, !folders.is_empty());
}

unsafe fn pick_folder(owner: HWND, title: &str) -> Option<PathBuf> {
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
        format!("no {EXTERNAL_RULES_FILE} (embedded rules only)")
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
        "Runs: {} ({} live)   Total freed by live runs: {}\nLogs folder: {}",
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
        header_lines: 2,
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
    };
    dialog.run();
}

fn history_text(history: &[CleanupHistoryEntry]) -> String {
    if history.is_empty() {
        return "No cleanup runs are recorded yet.".to_string();
    }
    let mut out = String::new();
    for h in history.iter().take(MAX_HISTORY_ENTRIES) {
        out.push_str(&format!(
            "{}   [{}]   {}\n    {} {} in {} files, {} rule(s); {} locked, {} blocked\n",
            h.timestamp.replace('T', " "),
            if h.dry_run { "Dry Run" } else { "LIVE" },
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
                "Run Scan first to detect WSL and Docker virtual disks, or use [Choose .vhdx File].\n\n\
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
        header_lines: 3,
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
                match pick_file(d.hwnd.get(), "Choose a WSL virtual disk", &filter) {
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
        "Dry Run is ON: wgd only shows the steps in the log."
    } else {
        "Dry Run is OFF: wgd starts now."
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
    let flags = MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2;
    message_box(d.hwnd.get(), &prompt, "Shrink WSL Disk", flags) == IDYES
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
        assert!(text.contains("2026-01-02 03:04:05   [LIVE]   Administrator"));
        assert!(text.contains("Freed 2.0 KB in 1,500 files, 2 rule(s); 1 locked, 0 blocked"));
        assert!(text.contains(r"C:\ free space -2.0 KB (4.0 KB -> 2.0 KB)"));
        assert!(history_text(&[]).contains("No cleanup runs"));
    }
}
