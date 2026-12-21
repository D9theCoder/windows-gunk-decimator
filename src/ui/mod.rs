#![allow(clippy::too_many_arguments)]

use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    FreeLibrary, GetLastError, GlobalFree, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, GetDC, GetDeviceCaps, RedrawWindow,
    ReleaseDC, SetBkColor, SetTextColor, UpdateWindow, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HBRUSH, HDC, HFONT,
    LOGPIXELSY, OUT_DEFAULT_PRECIS, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, EM_REPLACESEL, EM_SETSEL, HDF_SORTDOWN, HDF_SORTUP,
    HDI_FORMAT, HDITEMW, HDM_GETITEMW, HDM_SETITEMW, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES,
    ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCFMT_RIGHT,
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_STATEIMAGEMASK,
    LVITEMW, LVM_DELETEALLITEMS, LVM_DELETEITEM, LVM_GETHEADER, LVM_GETITEMSTATE, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVM_SETTEXTBKCOLOR,
    LVM_SETTEXTCOLOR, LVNI_SELECTED, LVN_COLUMNCLICK, LVN_ITEMCHANGED, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES, LVS_REPORT, LVS_SHOWSELALWAYS,
    NMHDR, NMITEMACTIVATE, NMLISTVIEW, NM_DBLCLK, NM_RCLICK, PBM_SETPOS, PBM_SETRANGE32,
    PROGRESS_CLASSW, SBARS_SIZEGRIP, SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW, WC_LISTVIEWW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, LoadCursorW, LoadImageW, MessageBoxW,
    MoveWindow, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, TrackPopupMenu, TranslateMessage, UnregisterClassW,
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CBS_AUTOHSCROLL, CBS_DROPDOWN, CB_ADDSTRING,
    CB_SETCURSEL,
    CREATESTRUCTW, CW_USEDEFAULT, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA,
    HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDYES, IMAGE_ICON, LR_DEFAULTCOLOR, MB_DEFBUTTON2,
    MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO, MF_SEPARATOR, MF_STRING,
    MINMAXINFO, MSG, SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SETICON, WM_SIZE, WNDCLASSEXW,
    WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::engine::{clean_selected, format_bytes, scan_all, CleanupReport, ScanItem, ScanReport};
use crate::core::resolvers::{
    scan_large_folder_radar_ex, RadarReport, DEFAULT_RADAR_THRESHOLD_BYTES,
};
use crate::core::rules::{load_rules, ResolverKind};
use crate::core::system::{UserState, Win32ServiceController};
use crate::core::wsl::{
    build_wsl_commands, execute_wsl_cleanup, RealWslExecutor, WslCleanupOptions, WslCleanupSummary,
};

const WM_APP_WORKER_EVENT: u32 = WM_APP + 1;
const BCM_SETSHIELD: u32 = 0x160C;
const CF_UNICODETEXT: u32 = 13;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

const DARK_BG: u32 = rgb(0x1E, 0x1E, 0x1E);
const DARK_SURFACE: u32 = rgb(0x25, 0x25, 0x26);
const DARK_TEXT: u32 = rgb(0xE6, 0xE6, 0xE6);
const LIGHT_SURFACE: u32 = rgb(0xFF, 0xFF, 0xFF);
const LIGHT_TEXT: u32 = rgb(0x00, 0x00, 0x00);

const IDC_BTN_SCAN: usize = 1001;
const IDC_BTN_CLEAN: usize = 1002;
const IDC_BTN_RADAR: usize = 1003;
const IDC_CHK_DRY_RUN: usize = 1004;
const IDC_BTN_ADMIN: usize = 1005;
const IDC_BTN_SEL_T1: usize = 1006;
const IDC_BTN_SEL_NONE: usize = 1007;
const IDC_BTN_IGNORE: usize = 1008;
const IDC_LBL_RADAR: usize = 1009;
const IDC_CMB_RADAR: usize = 1010;
const IDC_LISTVIEW: usize = 1011;
const IDC_PROGRESS: usize = 1012;
const IDC_LOG: usize = 1013;
const IDC_STATUSBAR: usize = 1014;
const IDC_BTN_WSL: usize = 1015;
const IDC_BTN_THEME: usize = 1016;

const IDM_CTX_OPEN_EXPLORER: usize = 2001;
const IDM_CTX_COPY_PATHS: usize = 2002;
const IDM_CTX_INSPECT_LOG: usize = 2003;
const IDM_CTX_IGNORE: usize = 2004;

const BN_CLICKED: u16 = 0;

const MIN_WINDOW_WIDTH: i32 = 780;
const MIN_WINDOW_HEIGHT: i32 = 520;
const DEFAULT_WINDOW_WIDTH: i32 = 980;
const DEFAULT_WINDOW_HEIGHT: i32 = 680;

enum UiEvent {
    Progress {
        current: usize,
        total: usize,
        message: String,
    },
    ScanComplete(ScanReport),
    CleanComplete(CleanupReport),
    RadarComplete {
        root: PathBuf,
        report: RadarReport,
    },
    LogLine(String),
    WslCleanComplete(WslCleanupSummary),
    Error(String),
}

struct UiRow {
    rule_id: String,
    name: String,
    tier_label: String,
    tier: u8,
    category: String,
    bytes: u64,
    files: u64,
    status: String,
    paths: Vec<PathBuf>,
    requires_admin: bool,
    read_only: bool,
    is_radar: bool,
    scan_item: Option<ScanItem>,
}

struct WindowControls {
    btn_scan: HWND,
    btn_clean: HWND,
    btn_radar: HWND,
    chk_dry_run: HWND,
    btn_admin: HWND,
    btn_sel_t1: HWND,
    btn_sel_none: HWND,
    btn_ignore: HWND,
    btn_wsl: HWND,
    btn_theme: HWND,
    lbl_radar: HWND,
    cmb_radar: HWND,
    listview: HWND,
    progress: HWND,
    log: HWND,
    statusbar: HWND,
}

impl Default for WindowControls {
    fn default() -> Self {
        Self {
            btn_scan: null_mut(),
            btn_clean: null_mut(),
            btn_radar: null_mut(),
            chk_dry_run: null_mut(),
            btn_admin: null_mut(),
            btn_sel_t1: null_mut(),
            btn_sel_none: null_mut(),
            btn_ignore: null_mut(),
            btn_wsl: null_mut(),
            btn_theme: null_mut(),
            lbl_radar: null_mut(),
            cmb_radar: null_mut(),
            listview: null_mut(),
            progress: null_mut(),
            log: null_mut(),
            statusbar: null_mut(),
        }
    }
}

struct WindowState {
    ctx: UserContext,
    exe_dir: Option<PathBuf>,
    state_dir: PathBuf,
    ignore_list: HashSet<String>,
    covered_paths: HashSet<String>,
    rows: Vec<UiRow>,
    controls: WindowControls,
    font: HFONT,
    icon_big: HICON,
    icon_small: HICON,
    dark_mode: bool,
    dark_bg_brush: HBRUSH,
    dark_surface_brush: HBRUSH,
    sort_col: Option<usize>,
    sort_asc: bool,
    dpi: u32,
    events: Arc<Mutex<VecDeque<UiEvent>>>,
    busy: bool,
    updating_list: bool,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn scale(px: i32, dpi: u32) -> i32 {
    ((px as f64) * (dpi as f64) / 96.0).round() as i32
}

fn get_window_dpi(hwnd: HWND) -> u32 {
    unsafe {
        let hdc = GetDC(hwnd);
        if hdc.is_null() {
            return 96;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSY as i32);
        ReleaseDC(hwnd, hdc);
        if dpi > 0 {
            dpi as u32
        } else {
            96
        }
    }
}

fn state_image_mask(index: u32) -> u32 {
    index << 12
}

pub fn run_gui(ctx: UserContext, exe_dir: Option<PathBuf>) -> i32 {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS | ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinstance: HINSTANCE = GetModuleHandleW(null());
        let class_name = to_wide("WgdMainWindowClass");

        let icon_big = LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            32,
            32,
            LR_DEFAULTCOLOR,
        ) as HICON;
        let icon_small = LoadImageW(
            hinstance,
            1usize as *const u16,
            IMAGE_ICON,
            16,
            16,
            LR_DEFAULTCOLOR,
        ) as HICON;

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon_big,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: ((COLOR_BTNFACE + 1) as isize) as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: icon_small,
        };

        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            if !icon_big.is_null() {
                DestroyIcon(icon_big);
            }
            if !icon_small.is_null() {
                DestroyIcon(icon_small);
            }
            let msg = to_wide(&format!("Failed to register window class (error {err})."));
            let title = to_wide("wgd Error");
            MessageBoxW(null_mut(), msg.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING);
            return 1;
        }

        let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
        let ignore_list = UserState::load_ignore_list(&state_dir);
        let dark_mode = detect_system_dark_mode();

        let elev_label = if ctx.is_elevated {
            "Administrator"
        } else {
            "Standard"
        };
        let window_title = to_wide(&format!(
            "windows-gunk-decimator (wgd) v{} [{elev_label} | Profile: {}]",
            env!("CARGO_PKG_VERSION"),
            ctx.profile_display_name()
        ));

        let initial_state = Box::new(WindowState {
            ctx,
            exe_dir,
            state_dir,
            ignore_list,
            covered_paths: HashSet::new(),
            rows: Vec::new(),
            controls: WindowControls::default(),
            font: null_mut(),
            icon_big,
            icon_small,
            dark_mode,
            dark_bg_brush: null_mut(),
            dark_surface_brush: null_mut(),
            sort_col: None,
            sort_asc: true,
            dpi: 96,
            events: Arc::new(Mutex::new(VecDeque::new())),
            busy: false,
            updating_list: false,
        });
        let state_ptr = Box::into_raw(initial_state);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            DEFAULT_WINDOW_WIDTH,
            DEFAULT_WINDOW_HEIGHT,
            null_mut(),
            null_mut(),
            hinstance,
            state_ptr as *const c_void,
        );

        if hwnd.is_null() {
            // WM_CREATE never ran or failed before storing state; reclaim if still unset.
            let _ = Box::from_raw(state_ptr);
            UnregisterClassW(class_name.as_ptr(), hinstance);
            if !icon_big.is_null() {
                DestroyIcon(icon_big);
            }
            if !icon_small.is_null() {
                DestroyIcon(icon_small);
            }
            let err = GetLastError();
            let msg = to_wide(&format!("Failed to create main window (error {err})."));
            let title = to_wide("wgd Error");
            MessageBoxW(null_mut(), msg.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING);
            return 1;
        }

        // Resize initial window for DPI if higher than 96 DPI.
        let dpi = get_window_dpi(hwnd);
        if dpi != 96 {
            MoveWindow(
                hwnd,
                100,
                100,
                scale(DEFAULT_WINDOW_WIDTH, dpi),
                scale(DEFAULT_WINDOW_HEIGHT, dpi),
                1,
            );
        }

        ShowWindow(hwnd, SW_SHOWNORMAL);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            let ret = GetMessageW(&mut msg, null_mut(), 0, 0);
            if ret == 0 || ret == -1 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UnregisterClassW(class_name.as_ptr(), hinstance);
        if !icon_big.is_null() {
            DestroyIcon(icon_big);
        }
        if !icon_small.is_null() {
            DestroyIcon(icon_small);
        }

        msg.wParam as i32
    }
}

unsafe fn get_state(hwnd: HWND) -> Option<&'static mut WindowState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam as *const CREATESTRUCTW);
            let state_ptr = cs.lpCreateParams as *mut WindowState;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
            let state = &mut *state_ptr;
            on_create(hwnd, state);
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam as *mut MINMAXINFO);
            let dpi = get_state(hwnd).map(|s| s.dpi).unwrap_or(96);
            mmi.ptMinTrackSize.x = scale(MIN_WINDOW_WIDTH, dpi);
            mmi.ptMinTrackSize.y = scale(MIN_WINDOW_HEIGHT, dpi);
            0
        }
        WM_SIZE => {
            if let Some(state) = get_state(hwnd) {
                let width = (lparam & 0xFFFF) as i16 as i32;
                let height = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                layout_controls(state, width, height);
            }
            0
        }
        WM_COMMAND => {
            if let Some(state) = get_state(hwnd) {
                let id = (wparam & 0xFFFF) as usize;
                let code = ((wparam >> 16) & 0xFFFF) as u16;
                if code == BN_CLICKED {
                    on_button_click(hwnd, state, id);
                }
            }
            0
        }
        WM_NOTIFY => {
            if let Some(state) = get_state(hwnd) {
                let hdr = &*(lparam as *const NMHDR);
                if hdr.idFrom == IDC_LISTVIEW {
                    on_listview_notify(hwnd, state, hdr.code, lparam);
                }
            }
            0
        }
        WM_APP_WORKER_EVENT => {
            if let Some(state) = get_state(hwnd) {
                drain_worker_events(state);
            }
            0
        }
        WM_CLOSE => {
            if let Some(state) = get_state(hwnd) {
                if state.busy {
                    let text = to_wide(
                        "An operation is currently running in the background.\n\nExit anyway?",
                    );
                    let title = to_wide("Operation in Progress");
                    let resp = MessageBoxW(
                        hwnd,
                        text.as_ptr(),
                        title.as_ptr(),
                        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                    );
                    if resp != IDYES {
                        return 0;
                    }
                }
            }
            DestroyWindow(hwnd);
            0
        }
        WM_ERASEBKGND => {
            if let Some(state) = get_state(hwnd) {
                if state.dark_mode && !state.dark_bg_brush.is_null() {
                    let hdc = wparam as HDC;
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    FillRect(hdc, &rc, state.dark_bg_brush);
                    return 1;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
            if let Some(state) = get_state(hwnd) {
                if state.dark_mode && !state.dark_bg_brush.is_null() && !state.dark_surface_brush.is_null() {
                    let hdc = wparam as HDC;
                    let ctrl = lparam as HWND;
                    SetTextColor(hdc, DARK_TEXT);
                    if ctrl == state.controls.log {
                        SetBkColor(hdc, DARK_SURFACE);
                        return state.dark_surface_brush as LRESULT;
                    }
                    SetBkColor(hdc, DARK_BG);
                    return state.dark_bg_brush as LRESULT;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORBTN => {
            if let Some(state) = get_state(hwnd) {
                if state.dark_mode && !state.dark_bg_brush.is_null() {
                    let hdc = wparam as HDC;
                    SetTextColor(hdc, DARK_TEXT);
                    SetBkColor(hdc, DARK_BG);
                    return state.dark_bg_brush as LRESULT;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORLISTBOX => {
            if let Some(state) = get_state(hwnd) {
                if state.dark_mode && !state.dark_surface_brush.is_null() {
                    let hdc = wparam as HDC;
                    SetTextColor(hdc, DARK_TEXT);
                    SetBkColor(hdc, DARK_SURFACE);
                    return state.dark_surface_brush as LRESULT;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            if let Some(state) = get_state(hwnd) {
                if !state.font.is_null() {
                    DeleteObject(state.font as *mut c_void);
                    state.font = null_mut();
                }
                if !state.dark_bg_brush.is_null() {
                    DeleteObject(state.dark_bg_brush as *mut c_void);
                    state.dark_bg_brush = null_mut();
                }
                if !state.dark_surface_brush.is_null() {
                    DeleteObject(state.dark_surface_brush as *mut c_void);
                    state.dark_surface_brush = null_mut();
                }
            }
            PostQuitMessage(0);
            0
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Box::from_raw(ptr);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn create_control(
    class_name: *const u16,
    text: &str,
    style: u32,
    ex_style: u32,
    parent: HWND,
    id: usize,
    hinstance: HINSTANCE,
    font: HFONT,
) -> HWND {
    let wide_text = to_wide(text);
    let hwnd = CreateWindowExW(
        ex_style,
        class_name,
        wide_text.as_ptr(),
        style,
        0,
        0,
        10,
        10,
        parent,
        id as *mut c_void,
        hinstance,
        null(),
    );
    if !hwnd.is_null() && !font.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
    }
    hwnd
}

unsafe fn on_create(hwnd: HWND, state: &mut WindowState) {
    let hinstance: HINSTANCE = GetModuleHandleW(null());
    state.dpi = get_window_dpi(hwnd);

    if !state.icon_big.is_null() {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, state.icon_big as LPARAM);
    }
    if !state.icon_small.is_null() {
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            state.icon_small as LPARAM,
        );
    }

    state.dark_bg_brush = CreateSolidBrush(DARK_BG);
    state.dark_surface_brush = CreateSolidBrush(DARK_SURFACE);

    // Create DPI-scaled Segoe UI 9pt font.
    let font_height = -((9 * state.dpi as i32 + 36) / 72);
    let face = to_wide("Segoe UI");
    state.font = CreateFontW(
        font_height,
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        (DEFAULT_PITCH | FF_DONTCARE) as u32,
        face.as_ptr(),
    );

    let cls_button = to_wide("BUTTON");
    let cls_static = to_wide("STATIC");
    let cls_combobox = to_wide("COMBOBOX");
    let cls_edit = to_wide("EDIT");

    let base_btn = WS_CHILD | WS_VISIBLE | WS_TABSTOP;

    // Row 1 controls
    state.controls.btn_scan = create_control(
        cls_button.as_ptr(),
        "Scan",
        base_btn,
        0,
        hwnd,
        IDC_BTN_SCAN,
        hinstance,
        state.font,
    );
    state.controls.btn_clean = create_control(
        cls_button.as_ptr(),
        "Clean Selected",
        base_btn,
        0,
        hwnd,
        IDC_BTN_CLEAN,
        hinstance,
        state.font,
    );
    state.controls.btn_radar = create_control(
        cls_button.as_ptr(),
        "Large Folder Radar",
        base_btn,
        0,
        hwnd,
        IDC_BTN_RADAR,
        hinstance,
        state.font,
    );
    state.controls.chk_dry_run = create_control(
        cls_button.as_ptr(),
        "Dry Run (Preview)",
        base_btn | BS_AUTOCHECKBOX as u32,
        0,
        hwnd,
        IDC_CHK_DRY_RUN,
        hinstance,
        state.font,
    );
    // Dry Run is CHECKED by default for safety.
    SendMessageW(
        state.controls.chk_dry_run,
        BM_SETCHECK,
        BST_CHECKED as WPARAM,
        0,
    );

    let admin_label = if state.ctx.is_elevated {
        "Admin Active"
    } else {
        "Restart as Admin"
    };
    state.controls.btn_admin = create_control(
        cls_button.as_ptr(),
        admin_label,
        base_btn,
        0,
        hwnd,
        IDC_BTN_ADMIN,
        hinstance,
        state.font,
    );
    if state.ctx.is_elevated {
        EnableWindow(state.controls.btn_admin, 0);
    } else {
        SendMessageW(state.controls.btn_admin, BCM_SETSHIELD, 0, 1);
    }

    // Row 2 controls
    state.controls.btn_sel_t1 = create_control(
        cls_button.as_ptr(),
        "Select Tier 1",
        base_btn,
        0,
        hwnd,
        IDC_BTN_SEL_T1,
        hinstance,
        state.font,
    );
    state.controls.btn_sel_none = create_control(
        cls_button.as_ptr(),
        "Select None",
        base_btn,
        0,
        hwnd,
        IDC_BTN_SEL_NONE,
        hinstance,
        state.font,
    );
    state.controls.btn_ignore = create_control(
        cls_button.as_ptr(),
        "Ignore Selected",
        base_btn,
        0,
        hwnd,
        IDC_BTN_IGNORE,
        hinstance,
        state.font,
    );
    state.controls.btn_wsl = create_control(
        cls_button.as_ptr(),
        "WSL Cleanup...",
        base_btn,
        0,
        hwnd,
        IDC_BTN_WSL,
        hinstance,
        state.font,
    );
    let theme_label = if state.dark_mode {
        "Theme: Dark"
    } else {
        "Theme: Light"
    };
    state.controls.btn_theme = create_control(
        cls_button.as_ptr(),
        theme_label,
        base_btn,
        0,
        hwnd,
        IDC_BTN_THEME,
        hinstance,
        state.font,
    );
    state.controls.lbl_radar = create_control(
        cls_static.as_ptr(),
        "Radar Root:",
        WS_CHILD | WS_VISIBLE | 0x0000_0200, // SS_CENTERIMAGE
        0,
        hwnd,
        IDC_LBL_RADAR,
        hinstance,
        state.font,
    );
    state.controls.cmb_radar = create_control(
        cls_combobox.as_ptr(),
        "",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWN as u32) | (CBS_AUTOHSCROLL as u32),
        0,
        hwnd,
        IDC_CMB_RADAR,
        hinstance,
        state.font,
    );
    populate_radar_roots(state.controls.cmb_radar, &state.ctx);

    // Main ListView
    state.controls.listview = create_control(
        WC_LISTVIEWW,
        "",
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS,
        0,
        hwnd,
        IDC_LISTVIEW,
        hinstance,
        state.font,
    );
    let lv_ex = LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_GRIDLINES;
    SendMessageW(
        state.controls.listview,
        LVM_SETEXTENDEDLISTVIEWSTYLE,
        lv_ex as WPARAM,
        lv_ex as LPARAM,
    );
    init_listview_columns(state.controls.listview, state.dpi);

    // Progress bar
    state.controls.progress = create_control(
        PROGRESS_CLASSW,
        "",
        WS_CHILD | WS_VISIBLE,
        0,
        hwnd,
        IDC_PROGRESS,
        hinstance,
        state.font,
    );
    SendMessageW(state.controls.progress, PBM_SETRANGE32, 0, 100);
    SendMessageW(state.controls.progress, PBM_SETPOS, 0, 0);

    // Multiline read-only log box
    state.controls.log = create_control(
        cls_edit.as_ptr(),
        "",
        WS_CHILD
            | WS_VISIBLE
            | WS_BORDER
            | WS_VSCROLL
            | (ES_MULTILINE as u32)
            | (ES_READONLY as u32)
            | (ES_AUTOVSCROLL as u32),
        0,
        hwnd,
        IDC_LOG,
        hinstance,
        state.font,
    );

    // Status bar
    state.controls.statusbar = create_control(
        STATUSCLASSNAMEW,
        "",
        WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP,
        0,
        hwnd,
        IDC_STATUSBAR,
        hinstance,
        state.font,
    );

    // Initial layout & theme
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    layout_controls(state, rc.right - rc.left, rc.bottom - rc.top);
    apply_theme(hwnd, state);
    update_status_bar(state);

    // Startup safety/welcome banner (never scans or deletes automatically)
    let priv_mode = if state.ctx.is_elevated {
        "Administrator"
    } else {
        "Standard User"
    };
    append_log(
        state.controls.log,
        &format!(
            "Welcome to windows-gunk-decimator (wgd) v{} [{priv_mode} | Profile: {} | Theme: {}].",
            env!("CARGO_PKG_VERSION"),
            state.ctx.user_profile.display(),
            if state.dark_mode { "Dark" } else { "Light" }
        ),
    );
    append_log(
        state.controls.log,
        "Safety active: Hard Blocklist enforced. Dry Run (Preview) is checked by default. Nothing is deleted automatically.",
    );
    append_log(
        state.controls.log,
        &format!(
            "State dir: {} ({} ignored path(s) loaded). Click [Scan] to inspect reclaimable space.",
            state.state_dir.display(),
            state.ignore_list.len()
        ),
    );
}

unsafe fn populate_radar_roots(cmb: HWND, ctx: &UserContext) {
    let profile_str = ctx.user_profile.to_string_lossy().into_owned();
    let mut candidates = vec![profile_str, r"C:\".to_string()];
    if Path::new(r"D:\").exists() {
        candidates.push(r"D:\".to_string());
    }
    for root in &candidates {
        let wide = to_wide(root);
        SendMessageW(cmb, CB_ADDSTRING, 0, wide.as_ptr() as LPARAM);
    }
    SendMessageW(cmb, CB_SETCURSEL, 0, 0);
}

unsafe fn init_listview_columns(lv: HWND, dpi: u32) {
    let cols: [(&str, i32, i32); 6] = [
        ("Name", scale(270, dpi), LVCFMT_LEFT),
        ("Tier", scale(52, dpi), LVCFMT_LEFT),
        ("Category", scale(80, dpi), LVCFMT_LEFT),
        ("Size", scale(90, dpi), LVCFMT_RIGHT),
        ("Files", scale(72, dpi), LVCFMT_RIGHT),
        ("Status / Notes", scale(360, dpi), LVCFMT_LEFT),
    ];

    for (idx, (title, width, fmt)) in cols.iter().enumerate() {
        let mut wide = to_wide(title);
        let col = LVCOLUMNW {
            mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT,
            fmt: *fmt,
            cx: *width,
            pszText: wide.as_mut_ptr(),
            cchTextMax: 0,
            iSubItem: idx as i32,
            iImage: 0,
            iOrder: 0,
            cxMin: 0,
            cxDefault: 0,
            cxIdeal: 0,
        };
        SendMessageW(lv, LVM_INSERTCOLUMNW, idx as WPARAM, &col as *const _ as LPARAM);
    }
}

unsafe fn layout_controls(state: &WindowState, width: i32, height: i32) {
    if width <= 0 || height <= 0 {
        return;
    }
    let dpi = state.dpi;
    let m = scale(10, dpi);
    let g = scale(6, dpi);
    let btn_h = scale(28, dpi);
    let inner_w = (width - 2 * m).max(100);

    // Status bar first so we know its exact height.
    SendMessageW(state.controls.statusbar, WM_SIZE, 0, 0);
    let mut sb_rc: RECT = std::mem::zeroed();
    GetWindowRect(state.controls.statusbar, &mut sb_rc);
    let sb_h = (sb_rc.bottom - sb_rc.top).max(scale(22, dpi));
    let parts: [i32; 3] = [(width * 34) / 100, (width * 76) / 100, -1];
    SendMessageW(
        state.controls.statusbar,
        SB_SETPARTS,
        3,
        parts.as_ptr() as LPARAM,
    );

    // Row 1: [Scan] [Clean Selected] [Large Folder Radar] [x] Dry Run (Preview) ... [Restart as Admin]
    let y1 = m;
    let mut x = m;
    let w_scan = scale(88, dpi);
    let w_clean = scale(120, dpi);
    let w_radar = scale(142, dpi);
    let w_dry = scale(140, dpi);
    let w_admin = scale(146, dpi);

    MoveWindow(state.controls.btn_scan, x, y1, w_scan, btn_h, 1);
    x += w_scan + g;
    MoveWindow(state.controls.btn_clean, x, y1, w_clean, btn_h, 1);
    x += w_clean + g;
    MoveWindow(state.controls.btn_radar, x, y1, w_radar, btn_h, 1);
    x += w_radar + g + scale(4, dpi);
    MoveWindow(state.controls.chk_dry_run, x, y1, w_dry, btn_h, 1);

    let admin_x = (width - m - w_admin).max(x + w_dry + g);
    MoveWindow(state.controls.btn_admin, admin_x, y1, w_admin, btn_h, 1);

    // Row 2: [Select Tier 1] [Select None] [Ignore Selected] [WSL Cleanup...] [Theme: Dark]  Radar Root: [ComboBox...]
    let y2 = y1 + btn_h + g;
    let mut x2 = m;
    let w_t1 = scale(86, dpi);
    let w_none = scale(78, dpi);
    let w_ign = scale(96, dpi);
    let w_wsl = scale(104, dpi);
    let w_theme = scale(92, dpi);
    let w_lbl = scale(68, dpi);

    MoveWindow(state.controls.btn_sel_t1, x2, y2, w_t1, btn_h, 1);
    x2 += w_t1 + g;
    MoveWindow(state.controls.btn_sel_none, x2, y2, w_none, btn_h, 1);
    x2 += w_none + g;
    MoveWindow(state.controls.btn_ignore, x2, y2, w_ign, btn_h, 1);
    x2 += w_ign + g;
    MoveWindow(state.controls.btn_wsl, x2, y2, w_wsl, btn_h, 1);
    x2 += w_wsl + g;
    MoveWindow(state.controls.btn_theme, x2, y2, w_theme, btn_h, 1);
    x2 += w_theme + g + scale(4, dpi);
    MoveWindow(state.controls.lbl_radar, x2, y2, w_lbl, btn_h, 1);
    x2 += w_lbl + scale(2, dpi);
    let cmb_w = (width - m - x2).max(scale(120, dpi));
    // Give ComboBox extra height so its dropdown list renders cleanly.
    MoveWindow(
        state.controls.cmb_radar,
        x2,
        y2 + scale(2, dpi),
        cmb_w,
        scale(180, dpi),
        1,
    );

    // Bottom region: Log + Progress above StatusBar
    let log_h = scale(126, dpi);
    let prog_h = scale(18, dpi);
    let log_y = height - sb_h - g - log_h;
    let prog_y = log_y - g - prog_h;

    MoveWindow(state.controls.log, m, log_y, inner_w, log_h, 1);
    MoveWindow(state.controls.progress, m, prog_y, inner_w, prog_h, 1);

    // ListView fills middle area
    let lv_y = y2 + btn_h + g + scale(2, dpi);
    let lv_h = (prog_y - g - lv_y).max(scale(120, dpi));
    MoveWindow(state.controls.listview, m, lv_y, inner_w, lv_h, 1);

    // Resize last column ("Status / Notes") to fill remaining width cleanly.
    let fixed_cols = scale(270 + 52 + 80 + 90 + 72, dpi) + scale(24, dpi);
    let last_col_w = (inner_w - fixed_cols).max(scale(160, dpi));
    SendMessageW(
        state.controls.listview,
        LVM_SETCOLUMNWIDTH,
        5,
        last_col_w as LPARAM,
    );
}

unsafe fn set_controls_busy(state: &mut WindowState, busy: bool) {
    state.busy = busy;
    let en = if busy { 0 } else { 1 };
    EnableWindow(state.controls.btn_scan, en);
    EnableWindow(state.controls.btn_clean, en);
    EnableWindow(state.controls.btn_radar, en);
    EnableWindow(state.controls.chk_dry_run, en);
    EnableWindow(state.controls.btn_sel_t1, en);
    EnableWindow(state.controls.btn_sel_none, en);
    EnableWindow(state.controls.btn_ignore, en);
    EnableWindow(state.controls.btn_wsl, en);
    EnableWindow(state.controls.cmb_radar, en);
    if !state.ctx.is_elevated {
        EnableWindow(state.controls.btn_admin, en);
    }
}

unsafe fn detect_system_dark_mode() -> bool {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = to_wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut data_size: u32 = size_of::<u32>() as u32;
    let status = RegGetValueW(
        HKEY_CURRENT_USER,
        subkey.as_ptr(),
        value_name.as_ptr(),
        RRF_RT_REG_DWORD,
        null_mut(),
        &mut data as *mut u32 as *mut c_void,
        &mut data_size,
    );
    status == 0 && data == 0
}

unsafe fn apply_theme(hwnd: HWND, state: &WindowState) {
    type DwmSetWindowAttributeFn =
        unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
    type SetWindowThemeFn =
        unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;

    let dark = state.dark_mode;

    // 1. Style native title bar via dwmapi.dll!DwmSetWindowAttribute (best effort).
    let dwm_name = to_wide("dwmapi.dll");
    let h_dwm = LoadLibraryW(dwm_name.as_ptr());
    if !h_dwm.is_null() {
        if let Some(proc_addr) = GetProcAddress(h_dwm, b"DwmSetWindowAttribute\0".as_ptr()) {
            let func: DwmSetWindowAttributeFn = std::mem::transmute(proc_addr);
            let value: i32 = if dark { 1 } else { 0 };
            let _ = func(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &value as *const i32 as *const c_void,
                size_of::<i32>() as u32,
            );
        }
        FreeLibrary(h_dwm);
    }

    // 2. Apply Explorer / DarkMode_Explorer visual theme via uxtheme.dll!SetWindowTheme.
    let theme_name = to_wide(if dark {
        "DarkMode_Explorer"
    } else {
        "Explorer"
    });
    let ux_name = to_wide("uxtheme.dll");
    let h_ux = LoadLibraryW(ux_name.as_ptr());
    if !h_ux.is_null() {
        if let Some(proc_addr) = GetProcAddress(h_ux, b"SetWindowTheme\0".as_ptr()) {
            let func: SetWindowThemeFn = std::mem::transmute(proc_addr);
            let header = SendMessageW(state.controls.listview, LVM_GETHEADER, 0, 0) as HWND;
            let targets = [
                state.controls.listview,
                header,
                state.controls.cmb_radar,
                state.controls.log,
                state.controls.statusbar,
                state.controls.btn_scan,
                state.controls.btn_clean,
                state.controls.btn_radar,
                state.controls.chk_dry_run,
                state.controls.btn_admin,
                state.controls.btn_sel_t1,
                state.controls.btn_sel_none,
                state.controls.btn_ignore,
                state.controls.btn_wsl,
                state.controls.btn_theme,
            ];
            for ctrl in targets {
                if !ctrl.is_null() {
                    let _ = func(ctrl, theme_name.as_ptr(), null());
                }
            }
        }
        FreeLibrary(h_ux);
    }

    // 3. Apply ListView colors.
    let (lv_bg, lv_text) = if dark {
        (DARK_SURFACE, DARK_TEXT)
    } else {
        (LIGHT_SURFACE, LIGHT_TEXT)
    };
    SendMessageW(state.controls.listview, LVM_SETBKCOLOR, 0, lv_bg as LPARAM);
    SendMessageW(
        state.controls.listview,
        LVM_SETTEXTBKCOLOR,
        0,
        lv_bg as LPARAM,
    );
    SendMessageW(
        state.controls.listview,
        LVM_SETTEXTCOLOR,
        0,
        lv_text as LPARAM,
    );

    // 4. Update toggle button caption.
    let btn_label = to_wide(if dark { "Theme: Dark" } else { "Theme: Light" });
    SetWindowTextW(state.controls.btn_theme, btn_label.as_ptr());

    // 5. Force non-client frame + child repaint.
    SetWindowPos(
        hwnd,
        null_mut(),
        0,
        0,
        0,
        0,
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
    );
    RedrawWindow(
        hwnd,
        null(),
        null_mut(),
        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
    );
}

unsafe fn update_header_sort_arrow(lv: HWND, sort_col: Option<usize>, sort_asc: bool) {
    let header = SendMessageW(lv, LVM_GETHEADER, 0, 0) as HWND;
    if header.is_null() {
        return;
    }
    let sort_mask = (HDF_SORTUP | HDF_SORTDOWN) as i32;
    for col in 0..6usize {
        let mut hdi: HDITEMW = std::mem::zeroed();
        hdi.mask = HDI_FORMAT;
        if SendMessageW(
            header,
            HDM_GETITEMW,
            col as WPARAM,
            &mut hdi as *mut _ as LPARAM,
        ) == 0
        {
            continue;
        }
        hdi.fmt &= !sort_mask;
        if sort_col == Some(col) {
            hdi.fmt |= if sort_asc {
                HDF_SORTUP as i32
            } else {
                HDF_SORTDOWN as i32
            };
        }
        SendMessageW(header, HDM_SETITEMW, col as WPARAM, &hdi as *const _ as LPARAM);
    }
}

unsafe fn sort_rows_by_column(state: &mut WindowState, col: usize) {
    if state.sort_col == Some(col) {
        state.sort_asc = !state.sort_asc;
    } else {
        state.sort_col = Some(col);
        // Numeric columns (Size = 3, Files = 4) default to descending; text columns ascending.
        state.sort_asc = !matches!(col, 3 | 4);
    }

    let sort_asc = state.sort_asc;
    let lv = state.controls.listview;

    // Snapshot every row's checked state BEFORE sorting.
    let mut paired: Vec<(UiRow, bool)> = state
        .rows
        .drain(..)
        .enumerate()
        .map(|(i, row)| (row, is_row_checked(lv, i)))
        .collect();

    paired.sort_by(|(a, _), (b, _)| {
        let ord = match col {
            0 => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
            1 => a
                .tier_label
                .to_ascii_lowercase()
                .cmp(&b.tier_label.to_ascii_lowercase())
                .then_with(|| a.tier.cmp(&b.tier)),
            2 => a
                .category
                .to_ascii_lowercase()
                .cmp(&b.category.to_ascii_lowercase()),
            3 => a.bytes.cmp(&b.bytes),
            4 => a.files.cmp(&b.files),
            5 => a
                .status
                .to_ascii_lowercase()
                .cmp(&b.status.to_ascii_lowercase()),
            _ => std::cmp::Ordering::Equal,
        };
        if sort_asc {
            ord
        } else {
            ord.reverse()
        }
    });

    state.updating_list = true;
    SendMessageW(lv, LVM_DELETEALLITEMS, 0, 0);
    for (idx, (row, checked)) in paired.into_iter().enumerate() {
        insert_listview_row(lv, idx, &row);
        state.rows.push(row);
        set_row_checked(state, idx, checked);
    }
    state.updating_list = false;

    update_header_sort_arrow(lv, state.sort_col, state.sort_asc);
}

unsafe fn append_log(hwnd_log: HWND, message: &str) {
    let ts_full = UserState::local_timestamp_iso();
    let ts = ts_full.split('T').nth(1).unwrap_or(&ts_full);
    let line = format!("[{ts}] {message}\r\n");
    let wide = to_wide(&line);
    let text_len = GetWindowTextLengthW(hwnd_log) as isize;
    SendMessageW(hwnd_log, EM_SETSEL, text_len as WPARAM, text_len as LPARAM);
    SendMessageW(hwnd_log, EM_REPLACESEL, 0, wide.as_ptr() as LPARAM);
}

unsafe fn set_status_part(statusbar: HWND, part: usize, text: &str) {
    let wide = to_wide(text);
    SendMessageW(statusbar, SB_SETTEXTW, part as WPARAM, wide.as_ptr() as LPARAM);
}

unsafe fn is_row_checked(lv: HWND, index: usize) -> bool {
    let st = SendMessageW(lv, LVM_GETITEMSTATE, index as WPARAM, LVIS_STATEIMAGEMASK as LPARAM) as u32;
    ((st & LVIS_STATEIMAGEMASK) >> 12) == 2
}

unsafe fn set_row_checked(state: &mut WindowState, index: usize, checked: bool) {
    let prev = state.updating_list;
    state.updating_list = true;
    let img_idx = if checked { 2u32 } else { 1u32 };
    let lvi = LVITEMW {
        mask: LVIF_STATE,
        iItem: index as i32,
        iSubItem: 0,
        state: state_image_mask(img_idx),
        stateMask: LVIS_STATEIMAGEMASK,
        pszText: null_mut(),
        cchTextMax: 0,
        iImage: 0,
        lParam: 0,
        iIndent: 0,
        iGroupId: 0,
        cColumns: 0,
        puColumns: null_mut(),
        piColFmt: null_mut(),
        iGroup: 0,
    };
    SendMessageW(
        state.controls.listview,
        LVM_SETITEMSTATE,
        index as WPARAM,
        &lvi as *const _ as LPARAM,
    );
    state.updating_list = prev;
}

unsafe fn update_status_bar(state: &WindowState) {
    let priv_text = if state.ctx.is_elevated {
        format!("Administrator | {}", state.ctx.profile_display_name())
    } else {
        format!("Standard User | {}", state.ctx.profile_display_name())
    };
    set_status_part(state.controls.statusbar, 0, &priv_text);

    let mut sel_bytes = 0u64;
    let mut sel_count = 0usize;
    for (idx, row) in state.rows.iter().enumerate() {
        if !row.read_only && is_row_checked(state.controls.listview, idx) {
            sel_bytes = sel_bytes.saturating_add(row.bytes);
            sel_count += 1;
        }
    }
    let sel_text = format!(
        "Selected: {} ({sel_count} item{})",
        format_bytes(sel_bytes),
        if sel_count == 1 { "" } else { "s" }
    );
    set_status_part(state.controls.statusbar, 1, &sel_text);
    set_status_part(state.controls.statusbar, 2, "Hard Blocklist: Active");
}

unsafe fn set_subitem_text(lv: HWND, row: usize, col: usize, text: &str) {
    let mut wide = to_wide(text);
    let lvi = LVITEMW {
        mask: LVIF_TEXT,
        iItem: row as i32,
        iSubItem: col as i32,
        state: 0,
        stateMask: 0,
        pszText: wide.as_mut_ptr(),
        cchTextMax: 0,
        iImage: 0,
        lParam: 0,
        iIndent: 0,
        iGroupId: 0,
        cColumns: 0,
        puColumns: null_mut(),
        piColFmt: null_mut(),
        iGroup: 0,
    };
    SendMessageW(lv, LVM_SETITEMTEXTW, row as WPARAM, &lvi as *const _ as LPARAM);
}

unsafe fn insert_listview_row(lv: HWND, idx: usize, row: &UiRow) {
    let mut name_wide = to_wide(&row.name);
    let lvi = LVITEMW {
        mask: LVIF_TEXT,
        iItem: idx as i32,
        iSubItem: 0,
        state: 0,
        stateMask: 0,
        pszText: name_wide.as_mut_ptr(),
        cchTextMax: 0,
        iImage: 0,
        lParam: idx as LPARAM,
        iIndent: 0,
        iGroupId: 0,
        cColumns: 0,
        puColumns: null_mut(),
        piColFmt: null_mut(),
        iGroup: 0,
    };
    SendMessageW(lv, LVM_INSERTITEMW, 0, &lvi as *const _ as LPARAM);
    set_subitem_text(lv, idx, 1, &row.tier_label);
    set_subitem_text(lv, idx, 2, &row.category);
    set_subitem_text(lv, idx, 3, &format_bytes(row.bytes));
    set_subitem_text(lv, idx, 4, &row.files.to_string());
    set_subitem_text(lv, idx, 5, &row.status);
}

unsafe fn populate_scan_report(state: &mut WindowState, report: ScanReport) {
    state.updating_list = true;
    SendMessageW(state.controls.listview, LVM_DELETEALLITEMS, 0, 0);
    state.rows.clear();
    state.sort_col = None;
    state.sort_asc = true;
    update_header_sort_arrow(state.controls.listview, None, true);
    state.covered_paths = report.covered_paths.clone();

    let mut tier1_bytes = 0u64;
    let mut tier1_count = 0usize;
    let mut tier2_bytes = 0u64;
    let mut tier2_count = 0usize;

    for item in report.items {
        if item.resolver == ResolverKind::WslReport {
            // Individual WSL .vhdx files are added below as read-only rows.
            continue;
        }
        if item.bytes == 0 && item.paths.is_empty() {
            continue;
        }
        if !item.read_only {
            if item.tier == 1 {
                tier1_bytes = tier1_bytes.saturating_add(item.bytes);
                tier1_count += 1;
            } else {
                tier2_bytes = tier2_bytes.saturating_add(item.bytes);
                tier2_count += 1;
            }
        }
        let status = if item.notes.is_empty() {
            item.status.clone()
        } else {
            format!("{} — {}", item.status, item.notes)
        };
        let checked = item.checked_default && !item.read_only;
        let row = UiRow {
            rule_id: item.rule_id.clone(),
            name: item.name.clone(),
            tier_label: format!("T{}", item.tier),
            tier: item.tier,
            category: item.category.clone(),
            bytes: item.bytes,
            files: item.files,
            status,
            paths: item.paths.clone(),
            requires_admin: item.requires_admin,
            read_only: item.read_only,
            is_radar: false,
            scan_item: Some(item),
        };
        let idx = state.rows.len();
        insert_listview_row(state.controls.listview, idx, &row);
        state.rows.push(row);
        set_row_checked(state, idx, checked);
    }

    for disk in &report.wsl_reports {
        let fname = disk
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| disk.path.display().to_string());
        let row = UiRow {
            rule_id: "__wsl_vhdx__".to_string(),
            name: format!("[WSL] {fname}"),
            tier_label: "WSL".to_string(),
            tier: 2,
            category: "WSL".to_string(),
            bytes: disk.bytes,
            files: 1,
            status: "Read-only (never deletable)".to_string(),
            paths: vec![disk.path.clone()],
            requires_admin: false,
            read_only: true,
            is_radar: false,
            scan_item: None,
        };
        let idx = state.rows.len();
        insert_listview_row(state.controls.listview, idx, &row);
        state.rows.push(row);
        set_row_checked(state, idx, false);
    }

    state.updating_list = false;
    update_status_bar(state);

    append_log(
        state.controls.log,
        &format!(
            "Scan complete in {:.2}s: {tier1_count} Tier 1 item(s) ({}), {tier2_count} Tier 2 item(s) ({}).",
            report.elapsed_ms as f64 / 1000.0,
            format_bytes(tier1_bytes),
            format_bytes(tier2_bytes)
        ),
    );
    for disk in &report.wsl_reports {
        append_log(
            state.controls.log,
            &format!(
                "WSL VHDX (read-only): {} = {}",
                disk.path.display(),
                format_bytes(disk.bytes)
            ),
        );
    }
}

unsafe fn populate_radar_report(state: &mut WindowState, root: PathBuf, report: RadarReport) {
    state.updating_list = true;
    // Remove previous Radar rows in reverse order so indices stay valid.
    for i in (0..state.rows.len()).rev() {
        if state.rows[i].is_radar {
            SendMessageW(state.controls.listview, LVM_DELETEITEM, i as WPARAM, 0);
            state.rows.remove(i);
        }
    }

    let count = report.entries.len();
    for entry in report.entries {
        let row = UiRow {
            rule_id: "__radar__".to_string(),
            name: format!("[Radar] {}", entry.path.display()),
            tier_label: "Radar".to_string(),
            tier: 2,
            category: "Radar".to_string(),
            bytes: entry.bytes,
            files: entry.files,
            status: "Read-only (double-click to open)".to_string(),
            paths: vec![entry.path],
            requires_admin: false,
            read_only: true,
            is_radar: true,
            scan_item: None,
        };
        let idx = state.rows.len();
        insert_listview_row(state.controls.listview, idx, &row);
        state.rows.push(row);
        set_row_checked(state, idx, false);
    }
    state.updating_list = false;
    update_status_bar(state);

    let engine = if report.used_mft {
        "[MFT Fast-Path]"
    } else {
        "[Win32 Parallel]"
    };
    append_log(
        state.controls.log,
        &format!(
            "Radar complete {engine} for {} in {:.2}s (timed_out={}): {count} unknown folder(s) >= {}.",
            root.display(),
            report.elapsed_ms as f64 / 1000.0,
            report.timed_out,
            format_bytes(report.threshold_bytes)
        ),
    );
}

unsafe fn apply_clean_report(state: &mut WindowState, report: CleanupReport) {
    let mode_label = if report.dry_run {
        "Dry Run preview"
    } else {
        "Cleanup"
    };
    append_log(
        state.controls.log,
        &format!(
            "{mode_label} complete: {} ({} files, {} dirs, {} locked, {} blocked).",
            format_bytes(report.total_bytes_freed),
            report.total_files_deleted,
            report.total_dirs_deleted,
            report.total_skipped_locked,
            report.total_skipped_blocked
        ),
    );

    for res in &report.results {
        if let Some(idx) = state.rows.iter().position(|r| r.rule_id == res.rule_id) {
            let status = if report.dry_run {
                format!(
                    "Dry Run: would free {} ({} locked, {} blocked)",
                    format_bytes(res.bytes_freed),
                    res.skipped_locked,
                    res.skipped_blocked
                )
            } else {
                format!(
                    "Freed {} ({} locked, {} blocked)",
                    format_bytes(res.bytes_freed),
                    res.skipped_locked,
                    res.skipped_blocked
                )
            };
            state.rows[idx].status = status.clone();
            set_subitem_text(state.controls.listview, idx, 5, &status);
            if !report.dry_run {
                let remaining = state.rows[idx].bytes.saturating_sub(res.bytes_freed);
                state.rows[idx].bytes = remaining;
                set_subitem_text(state.controls.listview, idx, 3, &format_bytes(remaining));
            }
        }
        if !res.errors.is_empty() {
            append_log(
                state.controls.log,
                &format!(
                    "  [{}] {} error sample(s): {}",
                    res.rule_id,
                    res.errors.len(),
                    res.errors
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
            );
        }
    }

    if let Some(ref p) = report.log_json_path {
        append_log(state.controls.log, &format!("Saved JSON log: {}", p.display()));
    }
    if let Some(ref p) = report.log_txt_path {
        append_log(state.controls.log, &format!("Saved TXT log: {}", p.display()));
    }

    update_status_bar(state);
}

unsafe fn drain_worker_events(state: &mut WindowState) {
    let drained: Vec<UiEvent> = {
        let mut q = match state.events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        q.drain(..).collect()
    };

    for ev in drained {
        match ev {
            UiEvent::Progress {
                current,
                total,
                message,
            } => {
                let pct = if total > 0 {
                    ((current * 100) / total).min(100)
                } else {
                    0
                };
                SendMessageW(state.controls.progress, PBM_SETPOS, pct as WPARAM, 0);
                set_status_part(state.controls.statusbar, 1, &message);
            }
            UiEvent::ScanComplete(report) => {
                SendMessageW(state.controls.progress, PBM_SETPOS, 100, 0);
                populate_scan_report(state, report);
                set_controls_busy(state, false);
            }
            UiEvent::CleanComplete(report) => {
                SendMessageW(state.controls.progress, PBM_SETPOS, 100, 0);
                apply_clean_report(state, report);
                set_controls_busy(state, false);
            }
            UiEvent::RadarComplete { root, report } => {
                SendMessageW(state.controls.progress, PBM_SETPOS, 100, 0);
                populate_radar_report(state, root, report);
                set_controls_busy(state, false);
            }
            UiEvent::LogLine(line) => {
                append_log(state.controls.log, &line);
            }
            UiEvent::WslCleanComplete(summary) => {
                SendMessageW(state.controls.progress, PBM_SETPOS, 100, 0);
                append_log(
                    state.controls.log,
                    &format!(
                        "WSL cleanup complete: {} step(s) succeeded, {} failed.",
                        summary.succeeded, summary.failed
                    ),
                );
                set_controls_busy(state, false);
                update_status_bar(state);
            }
            UiEvent::Error(err) => {
                SendMessageW(state.controls.progress, PBM_SETPOS, 0, 0);
                append_log(state.controls.log, &format!("Error: {err}"));
                set_controls_busy(state, false);
                update_status_bar(state);
            }
        }
    }
}

fn push_event(events: &Arc<Mutex<VecDeque<UiEvent>>>, hwnd_raw: isize, ev: UiEvent) {
    {
        let mut q = match events.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        q.push_back(ev);
    }
    unsafe {
        PostMessageW(hwnd_raw as HWND, WM_APP_WORKER_EVENT, 0, 0);
    }
}

unsafe fn on_button_click(hwnd: HWND, state: &mut WindowState, id: usize) {
    match id {
        IDC_BTN_SCAN => start_scan(hwnd, state),
        IDC_BTN_CLEAN => start_clean(hwnd, state),
        IDC_BTN_RADAR => start_radar(hwnd, state),
        IDC_BTN_ADMIN => restart_as_admin(hwnd, state),
        IDC_BTN_SEL_T1 => {
            for i in 0..state.rows.len() {
                let check = !state.rows[i].read_only
                    && state.rows[i].tier == 1
                    && (state.ctx.is_elevated || !state.rows[i].requires_admin);
                set_row_checked(state, i, check);
            }
            update_status_bar(state);
        }
        IDC_BTN_SEL_NONE => {
            for i in 0..state.rows.len() {
                set_row_checked(state, i, false);
            }
            update_status_bar(state);
        }
        IDC_BTN_IGNORE => ignore_selected_row(state),
        IDC_BTN_WSL => start_wsl_cleanup(hwnd, state),
        IDC_BTN_THEME => {
            state.dark_mode = !state.dark_mode;
            apply_theme(hwnd, state);
            append_log(
                state.controls.log,
                &format!(
                    "Switched theme to {}.",
                    if state.dark_mode { "Dark" } else { "Light" }
                ),
            );
        }
        _ => {}
    }
}

unsafe fn start_wsl_cleanup(hwnd: HWND, state: &mut WindowState) {
    if state.busy {
        return;
    }

    let dry_run = SendMessageW(state.controls.chk_dry_run, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
    let mode_note = if dry_run {
        "\n\nMode: DRY RUN (Preview) is checked — commands will only be printed to the log and wsl.exe will NOT be executed."
    } else {
        "\n\nMode: Live execution via wsl.exe (streaming output into the log)."
    };

    let msg1 = format!(
        "Run opt-in WSL user-cache cleanup?\n\n\
         User-cache commands:\n\
         - npm cache clean --force\n\
         - rm -rf ~/.npm/_npx ~/.cache/uv ~/.cache/t3code ~/.t3/userdata/logs/*\n\n\
         Safety guarantee:\n\
         .vhdx virtual disks, ~/.claude/projects, ~/.codex/sessions, and tesis are NEVER touched.{mode_note}"
    );
    let wide_msg1 = to_wide(&msg1);
    let wide_title1 = to_wide("Opt-In WSL Cache Cleanup");
    let resp1 = MessageBoxW(
        hwnd,
        wide_msg1.as_ptr(),
        wide_title1.as_ptr(),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    );
    if resp1 != IDYES {
        append_log(state.controls.log, "WSL cleanup canceled by user.");
        return;
    }

    let msg2 = "Also include optional WSL root maintenance?\n\n\
                Command:\n\
                wsl -u root -- journalctl --vacuum-size=50M && apt-get clean\n\n\
                Click [No] to run user-cache cleanup only.";
    let wide_msg2 = to_wide(msg2);
    let wide_title2 = to_wide("Optional WSL Root Maintenance");
    let resp2 = MessageBoxW(
        hwnd,
        wide_msg2.as_ptr(),
        wide_title2.as_ptr(),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    );
    let clean_root_maintenance = resp2 == IDYES;

    let opts = WslCleanupOptions {
        distro: None,
        clean_user_caches: true,
        clean_root_maintenance,
    };

    if dry_run {
        let steps = build_wsl_commands(&opts);
        append_log(
            state.controls.log,
            &format!(
                "[DRY RUN] Previewing {} allowlisted WSL command step(s) (wsl.exe was NOT executed):",
                steps.len()
            ),
        );
        for step in steps {
            let prefix = if step.as_root {
                "wsl.exe -u root -- sh -lc"
            } else {
                "wsl.exe -- sh -lc"
            };
            append_log(
                state.controls.log,
                &format!("  [DRY RUN] {} -> {prefix} \"{}\"", step.label, step.command),
            );
        }
        return;
    }

    set_controls_busy(state, true);
    SendMessageW(state.controls.progress, PBM_SETPOS, 20, 0);
    set_status_part(
        state.controls.statusbar,
        1,
        "Running opt-in WSL cache cleanup...",
    );
    append_log(
        state.controls.log,
        &format!(
            "Starting opt-in WSL cleanup (user_caches=true, root_maintenance={clean_root_maintenance})..."
        ),
    );

    let events = Arc::clone(&state.events);
    let hwnd_raw = hwnd as isize;

    thread::spawn(move || {
        let summary = execute_wsl_cleanup(&RealWslExecutor, &opts, |line| {
            push_event(&events, hwnd_raw, UiEvent::LogLine(format!("[WSL] {line}")));
        });
        push_event(&events, hwnd_raw, UiEvent::WslCleanComplete(summary));
    });
}

unsafe fn start_scan(hwnd: HWND, state: &mut WindowState) {
    if state.busy {
        return;
    }
    set_controls_busy(state, true);
    SendMessageW(state.controls.progress, PBM_SETPOS, 0, 0);
    append_log(state.controls.log, "Starting read-only scan...");

    let ctx = state.ctx.clone();
    let exe_dir = state.exe_dir.clone();
    let ignore_list = state.ignore_list.clone();
    let events = Arc::clone(&state.events);
    let hwnd_raw = hwnd as isize;

    thread::spawn(move || {
        let rules = match load_rules(exe_dir.as_deref()) {
            Ok(r) => r,
            Err(e) => {
                push_event(&events, hwnd_raw, UiEvent::Error(format!("Failed to load rules: {e}")));
                return;
            }
        };
        let events_prog = Arc::clone(&events);
        let report = scan_all(&ctx, &rules, &ignore_list, |cur, total, name| {
            push_event(
                &events_prog,
                hwnd_raw,
                UiEvent::Progress {
                    current: cur,
                    total,
                    message: format!("Scanning {cur}/{total}: {name}"),
                },
            );
        });
        push_event(&events, hwnd_raw, UiEvent::ScanComplete(report));
    });
}

unsafe fn start_clean(hwnd: HWND, state: &mut WindowState) {
    if state.busy {
        return;
    }

    let mut selected_items: Vec<ScanItem> = Vec::new();
    for (idx, row) in state.rows.iter().enumerate() {
        if row.read_only || !is_row_checked(state.controls.listview, idx) {
            continue;
        }
        if let Some(ref item) = row.scan_item {
            selected_items.push(item.clone());
        }
    }

    if selected_items.is_empty() {
        let msg = to_wide("No cleanable items are checked.\n\nRun [Scan] first and check one or more items.");
        let title = to_wide("Nothing Selected");
        MessageBoxW(hwnd, msg.as_ptr(), title.as_ptr(), MB_OK | MB_ICONINFORMATION);
        return;
    }

    let dry_run = SendMessageW(state.controls.chk_dry_run, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;

    if !dry_run {
        // Check if any selected items require Administrator privileges.
        let admin_items: Vec<&ScanItem> = selected_items
            .iter()
            .filter(|it| it.requires_admin && !state.ctx.is_elevated)
            .collect();
        if !admin_items.is_empty() {
            let names: Vec<&str> = admin_items.iter().map(|i| i.name.as_str()).collect();
            let prompt = format!(
                "{} selected item(s) require Administrator privileges:\n\n- {}\n\nClick [Yes] to skip them and continue with non-admin items, or [No] to cancel (then click [Restart as Admin]).",
                admin_items.len(),
                names.join("\n- ")
            );
            let wide_prompt = to_wide(&prompt);
            let wide_title = to_wide("Administrator Privileges Required");
            let resp = MessageBoxW(
                hwnd,
                wide_prompt.as_ptr(),
                wide_title.as_ptr(),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if resp != IDYES {
                append_log(
                    state.controls.log,
                    "Clean canceled. Click [Restart as Admin] to include admin-only items.",
                );
                return;
            }
            selected_items.retain(|it| !it.requires_admin);
            if selected_items.is_empty() {
                append_log(
                    state.controls.log,
                    "No non-admin items remain to clean.",
                );
                return;
            }
        }

        let total_bytes: u64 = selected_items.iter().map(|i| i.bytes).sum();
        let mut running_procs: Vec<String> = Vec::new();
        for it in &selected_items {
            for p in &it.running_processes {
                if !running_procs.contains(p) {
                    running_procs.push(p.clone());
                }
            }
        }
        let running_warn = if running_procs.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nWARNING — Running process(es) detected: {}\nLocked files will be skipped automatically.",
                running_procs.join(", ")
            )
        };
        let confirm = format!(
            "Permanently delete {} selected item(s) (est. {})?\n\nThis BYPASSES the Recycle Bin and cannot be undone.{running_warn}",
            selected_items.len(),
            format_bytes(total_bytes)
        );
        let wide_confirm = to_wide(&confirm);
        let wide_title = to_wide("Confirm Permanent Deletion");
        let resp = MessageBoxW(
            hwnd,
            wide_confirm.as_ptr(),
            wide_title.as_ptr(),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        );
        if resp != IDYES {
            append_log(state.controls.log, "Clean canceled by user.");
            return;
        }
    }

    let selected_ids: HashSet<String> = selected_items.iter().map(|i| i.rule_id.clone()).collect();
    set_controls_busy(state, true);
    SendMessageW(state.controls.progress, PBM_SETPOS, 0, 0);
    append_log(
        state.controls.log,
        if dry_run {
            "Starting Dry Run preview (no files will be deleted)..."
        } else {
            "Starting cleanup..."
        },
    );

    let ctx = state.ctx.clone();
    let state_dir = state.state_dir.clone();
    let events = Arc::clone(&state.events);
    let hwnd_raw = hwnd as isize;

    thread::spawn(move || {
        let events_prog = Arc::clone(&events);
        let svc_ctrl = Win32ServiceController;
        let report = clean_selected(
            &ctx,
            &selected_items,
            &selected_ids,
            dry_run,
            false,
            &svc_ctrl,
            Some(&state_dir),
            |cur, total, name| {
                let verb = if dry_run { "Previewing" } else { "Cleaning" };
                push_event(
                    &events_prog,
                    hwnd_raw,
                    UiEvent::Progress {
                        current: cur,
                        total,
                        message: format!("{verb} {cur}/{total}: {name}"),
                    },
                );
            },
        );
        push_event(&events, hwnd_raw, UiEvent::CleanComplete(report));
    });
}

unsafe fn get_window_text_string(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

unsafe fn start_radar(hwnd: HWND, state: &mut WindowState) {
    if state.busy {
        return;
    }
    let raw = get_window_text_string(state.controls.cmb_radar).trim().to_string();
    if raw.is_empty() {
        append_log(state.controls.log, "Enter a valid Radar Root directory first.");
        return;
    }
    let root = PathBuf::from(&raw);
    if !root.is_dir() {
        append_log(
            state.controls.log,
            &format!("Radar Root does not exist or is not a directory: {}", root.display()),
        );
        return;
    }

    set_controls_busy(state, true);
    SendMessageW(state.controls.progress, PBM_SETPOS, 50, 0);
    set_status_part(
        state.controls.statusbar,
        1,
        &format!("Scanning Radar: {}...", root.display()),
    );
    append_log(
        state.controls.log,
        &format!(
            "Running read-only Large Folder Radar (> {}) on {} (30s cap)...",
            format_bytes(DEFAULT_RADAR_THRESHOLD_BYTES),
            root.display()
        ),
    );

    let ctx = state.ctx.clone();
    let covered = state.covered_paths.clone();
    let events = Arc::clone(&state.events);
    let hwnd_raw = hwnd as isize;

    thread::spawn(move || {
        let blocklist = HardBlocklist::from_context(&ctx);
        let report = scan_large_folder_radar_ex(
            &[root.clone()],
            DEFAULT_RADAR_THRESHOLD_BYTES,
            Duration::from_secs(30),
            &covered,
            &blocklist,
            ctx.is_elevated,
        );
        push_event(&events, hwnd_raw, UiEvent::RadarComplete { root, report });
    });
}

unsafe fn ignore_selected_row(state: &mut WindowState) {
    let idx = SendMessageW(
        state.controls.listview,
        LVM_GETNEXTITEM,
        (-1isize) as WPARAM,
        LVNI_SELECTED as LPARAM,
    );
    if idx < 0 || (idx as usize) >= state.rows.len() {
        append_log(
            state.controls.log,
            "Select a row first to add its target path(s) to wgd-ignore.json.",
        );
        return;
    }
    ignore_row_at(state, idx as usize);
}

unsafe fn ignore_row_at(state: &mut WindowState, i: usize) {
    if i >= state.rows.len() {
        return;
    }
    let paths = state.rows[i].paths.clone();
    if paths.is_empty() {
        append_log(state.controls.log, "Selected row has no target paths to ignore.");
        return;
    }
    let row_name = state.rows[i].name.clone();
    for p in &paths {
        state.ignore_list.insert(normalize_for_match(p));
    }
    if let Err(e) = UserState::save_ignore_list(&state.state_dir, &state.ignore_list) {
        append_log(state.controls.log, &format!("Failed to save ignore list: {e}"));
        return;
    }
    state.updating_list = true;
    SendMessageW(state.controls.listview, LVM_DELETEITEM, i as WPARAM, 0);
    state.rows.remove(i);
    state.updating_list = false;
    update_status_bar(state);
    append_log(
        state.controls.log,
        &format!(
            "Ignored \"{row_name}\" ({} path(s) saved to wgd-ignore.json).",
            paths.len()
        ),
    );
}

unsafe fn open_row_in_explorer(hwnd: HWND, state: &WindowState, idx: usize) {
    if idx >= state.rows.len() {
        return;
    }
    let target = state.rows[idx]
        .paths
        .iter()
        .find(|p| p.exists())
        .map(|p| {
            if p.is_file() {
                p.parent().map(PathBuf::from).unwrap_or_else(|| p.clone())
            } else {
                p.clone()
            }
        });
    if let Some(dir) = target {
        let verb = to_wide("open");
        let wide_path = to_wide(&dir.to_string_lossy());
        ShellExecuteW(
            hwnd,
            verb.as_ptr(),
            wide_path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    } else {
        append_log(state.controls.log, "No existing target folder found for this row.");
    }
}

unsafe fn copy_text_to_clipboard(hwnd: HWND, text: &str) -> Result<(), String> {
    let wide = to_wide(text);
    let byte_len = wide.len() * size_of::<u16>();

    if OpenClipboard(hwnd) == 0 {
        return Err(format!("OpenClipboard failed (error {})", GetLastError()));
    }
    if EmptyClipboard() == 0 {
        let err = GetLastError();
        CloseClipboard();
        return Err(format!("EmptyClipboard failed (error {err})"));
    }

    let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
    if hmem.is_null() {
        let err = GetLastError();
        CloseClipboard();
        return Err(format!("GlobalAlloc failed (error {err})"));
    }

    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let err = GetLastError();
        let _ = GlobalFree(hmem);
        CloseClipboard();
        return Err(format!("GlobalLock failed (error {err})"));
    }

    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
    GlobalUnlock(hmem);

    if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
        let err = GetLastError();
        let _ = GlobalFree(hmem);
        CloseClipboard();
        return Err(format!("SetClipboardData failed (error {err})"));
    }

    CloseClipboard();
    Ok(())
}

unsafe fn show_row_context_menu(hwnd: HWND, state: &mut WindowState, idx: usize) {
    if idx >= state.rows.len() {
        return;
    }
    let hmenu = CreatePopupMenu();
    if hmenu.is_null() {
        return;
    }

    let lbl_open = to_wide("Open in Explorer");
    let lbl_copy = to_wide("Copy Path(s) to Clipboard");
    let lbl_inspect = to_wide("Inspect Target Paths in Log");
    let lbl_ignore = to_wide("Add to Ignore List");

    AppendMenuW(hmenu, MF_STRING, IDM_CTX_OPEN_EXPLORER, lbl_open.as_ptr());
    AppendMenuW(hmenu, MF_STRING, IDM_CTX_COPY_PATHS, lbl_copy.as_ptr());
    AppendMenuW(hmenu, MF_STRING, IDM_CTX_INSPECT_LOG, lbl_inspect.as_ptr());
    AppendMenuW(hmenu, MF_SEPARATOR, 0, null());
    AppendMenuW(hmenu, MF_STRING, IDM_CTX_IGNORE, lbl_ignore.as_ptr());

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);

    let cmd = TrackPopupMenu(
        hmenu,
        TPM_RIGHTBUTTON | TPM_RETURNCMD,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    ) as usize;
    DestroyMenu(hmenu);

    match cmd {
        IDM_CTX_OPEN_EXPLORER => open_row_in_explorer(hwnd, state, idx),
        IDM_CTX_COPY_PATHS => {
            let paths = &state.rows[idx].paths;
            if paths.is_empty() {
                append_log(state.controls.log, "No target paths to copy for this row.");
                return;
            }
            let joined = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\r\n");
            match copy_text_to_clipboard(hwnd, &joined) {
                Ok(()) => append_log(
                    state.controls.log,
                    &format!("Copied {} path(s) to clipboard.", paths.len()),
                ),
                Err(e) => append_log(state.controls.log, &format!("Clipboard error: {e}")),
            }
        }
        IDM_CTX_INSPECT_LOG => {
            let row = &state.rows[idx];
            const MAX_LOGGED: usize = 20;
            append_log(
                state.controls.log,
                &format!(
                    "Target paths for \"{}\" ({} total):",
                    row.name,
                    row.paths.len()
                ),
            );
            for p in row.paths.iter().take(MAX_LOGGED) {
                append_log(state.controls.log, &format!("  - {}", p.display()));
            }
            if row.paths.len() > MAX_LOGGED {
                append_log(
                    state.controls.log,
                    &format!("  ... and {} more path(s).", row.paths.len() - MAX_LOGGED),
                );
            }
        }
        IDM_CTX_IGNORE => ignore_row_at(state, idx),
        _ => {}
    }
}

unsafe fn restart_as_admin(hwnd: HWND, state: &mut WindowState) {
    if state.ctx.is_elevated {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        append_log(state.controls.log, "Failed to resolve current executable path.");
        return;
    };
    let verb = to_wide("runas");
    let file = to_wide(&exe.to_string_lossy());
    let profile_trimmed = state
        .ctx
        .user_profile
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_string();
    let params_str = format!("--user-profile \"{profile_trimmed}\"");
    let params = to_wide(&params_str);

    let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
    sei.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    sei.hwnd = hwnd;
    sei.lpVerb = verb.as_ptr();
    sei.lpFile = file.as_ptr();
    sei.lpParameters = params.as_ptr();
    sei.nShow = SW_SHOWNORMAL;

    if ShellExecuteExW(&mut sei) != 0 {
        PostMessageW(hwnd, WM_CLOSE, 0, 0);
    } else {
        let err = GetLastError();
        append_log(
            state.controls.log,
            &format!("UAC relaunch canceled or failed (code {err})."),
        );
    }
}

unsafe fn on_listview_notify(hwnd: HWND, state: &mut WindowState, code: u32, lparam: LPARAM) {
    if code == LVN_ITEMCHANGED {
        if state.updating_list {
            return;
        }
        let nmlv = &*(lparam as *const NMLISTVIEW);
        if (nmlv.uChanged & LVIF_STATE) == 0 {
            return;
        }
        let old_img = (nmlv.uOldState & LVIS_STATEIMAGEMASK) >> 12;
        let new_img = (nmlv.uNewState & LVIS_STATEIMAGEMASK) >> 12;
        if old_img == new_img {
            return;
        }
        let idx = nmlv.iItem as usize;
        if new_img == 2 && idx < state.rows.len() {
            if state.rows[idx].read_only {
                set_row_checked(state, idx, false);
                append_log(
                    state.controls.log,
                    "Read-only item cannot be selected for deletion (double-click to open in Explorer).",
                );
            } else if state.rows[idx].requires_admin && !state.ctx.is_elevated {
                append_log(
                    state.controls.log,
                    &format!(
                        "Note: \"{}\" requires Administrator privileges — click [Restart as Admin] to clean it.",
                        state.rows[idx].name
                    ),
                );
            }
        }
        update_status_bar(state);
    } else if code == LVN_COLUMNCLICK {
        let nmlv = &*(lparam as *const NMLISTVIEW);
        if nmlv.iSubItem >= 0 {
            sort_rows_by_column(state, nmlv.iSubItem as usize);
        }
    } else if code == NM_RCLICK {
        let nmia = &*(lparam as *const NMITEMACTIVATE);
        if nmia.iItem >= 0 {
            show_row_context_menu(hwnd, state, nmia.iItem as usize);
        }
    } else if code == NM_DBLCLK {
        let nmia = &*(lparam as *const NMITEMACTIVATE);
        if nmia.iItem >= 0 {
            open_row_in_explorer(hwnd, state, nmia.iItem as usize);
        }
    }
}
