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
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetDC, GetDeviceCaps, ReleaseDC, UpdateWindow, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL,
    HBRUSH, HFONT, LOGPIXELSY, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, EM_REPLACESEL, EM_SETSEL, ICC_BAR_CLASSES,
    ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
    LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_STATE, LVIF_TEXT,
    LVIS_STATEIMAGEMASK, LVITEMW, LVM_DELETEALLITEMS, LVM_DELETEITEM, LVM_GETITEMSTATE,
    LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVNI_SELECTED,
    LVN_ITEMCHANGED, LVS_EX_CHECKBOXES, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_EX_GRIDLINES,
    LVS_REPORT, LVS_SHOWSELALWAYS, NMHDR, NMITEMACTIVATE, NMLISTVIEW, NM_DBLCLK, PBM_SETPOS,
    PBM_SETRANGE32, PROGRESS_CLASSW, SBARS_SIZEGRIP, SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW,
    WC_LISTVIEWW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, LoadCursorW,
    MessageBoxW, MoveWindow, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX,
    CBS_AUTOHSCROLL, CBS_DROPDOWN, CB_ADDSTRING, CB_SETCURSEL, CREATESTRUCTW, CW_USEDEFAULT,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, IDC_ARROW, IDYES, MB_DEFBUTTON2,
    MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO, MINMAXINFO, MSG,
    SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_GETMINMAXINFO,
    WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::engine::{clean_selected, format_bytes, scan_all, CleanupReport, ScanItem, ScanReport};
use crate::core::resolvers::{
    scan_large_folder_radar, RadarReport, DEFAULT_RADAR_THRESHOLD_BYTES,
};
use crate::core::rules::{load_rules, ResolverKind};
use crate::core::system::{UserState, Win32ServiceController};

const WM_APP_WORKER_EVENT: u32 = WM_APP + 1;
const BCM_SETSHIELD: u32 = 0x160C;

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

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: ((COLOR_BTNFACE + 1) as isize) as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: null_mut(),
        };

        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            let msg = to_wide(&format!("Failed to register window class (error {err})."));
            let title = to_wide("wgd Error");
            MessageBoxW(null_mut(), msg.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING);
            return 1;
        }

        let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
        let ignore_list = UserState::load_ignore_list(&state_dir);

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
        WM_DESTROY => {
            if let Some(state) = get_state(hwnd) {
                if !state.font.is_null() {
                    DeleteObject(state.font as *mut c_void);
                    state.font = null_mut();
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

    // Initial layout
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    layout_controls(state, rc.right - rc.left, rc.bottom - rc.top);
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
            "Welcome to windows-gunk-decimator (wgd) v{} [{priv_mode} | Profile: {}].",
            env!("CARGO_PKG_VERSION"),
            state.ctx.user_profile.display()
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

    // Row 2: [Select Tier 1] [Select None] [Ignore Selected]  Radar Root: [ComboBox...]
    let y2 = y1 + btn_h + g;
    let mut x2 = m;
    let w_t1 = scale(100, dpi);
    let w_none = scale(94, dpi);
    let w_ign = scale(116, dpi);
    let w_lbl = scale(76, dpi);

    MoveWindow(state.controls.btn_sel_t1, x2, y2, w_t1, btn_h, 1);
    x2 += w_t1 + g;
    MoveWindow(state.controls.btn_sel_none, x2, y2, w_none, btn_h, 1);
    x2 += w_none + g;
    MoveWindow(state.controls.btn_ignore, x2, y2, w_ign, btn_h, 1);
    x2 += w_ign + g + scale(10, dpi);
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
    EnableWindow(state.controls.cmb_radar, en);
    if !state.ctx.is_elevated {
        EnableWindow(state.controls.btn_admin, en);
    }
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

    append_log(
        state.controls.log,
        &format!(
            "Radar complete for {} in {:.2}s (timed_out={}): {count} unknown folder(s) >= {}.",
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
        _ => {}
    }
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
        let report = scan_large_folder_radar(
            &[root.clone()],
            DEFAULT_RADAR_THRESHOLD_BYTES,
            Duration::from_secs(30),
            &covered,
            &blocklist,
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
    let i = idx as usize;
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
    } else if code == NM_DBLCLK {
        let nmia = &*(lparam as *const NMITEMACTIVATE);
        if nmia.iItem < 0 {
            return;
        }
        let idx = nmia.iItem as usize;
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
}
