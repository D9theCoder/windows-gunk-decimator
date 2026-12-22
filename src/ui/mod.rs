//! Main window: menu bar, layout, filterable master-row model, worker queue, and actions.

mod custom_draw;
mod dialogs;
#[cfg(test)]
mod tests;
mod theme;
mod tree;
mod win;

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, UpdateWindow, HDC, HFONT};
use windows_sys::Win32::System::SystemServices::{
    SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX, SS_OWNERDRAW,
};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BCM_SETSHIELD, BST_CHECKED, DRAWITEMSTRUCT, EM_REPLACESEL,
    EM_SETLIMITTEXT, EM_SETSEL, HDF_SORTDOWN, HDF_SORTUP, HDITEMW, HDI_FORMAT, HDM_GETITEMW,
    HDM_SETITEMW, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS, ICC_STANDARD_CLASSES,
    ICC_TREEVIEW_CLASSES, INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVIS_STATEIMAGEMASK,
    LVITEMW, LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETNEXTITEM,
    LVM_GETTOOLTIPS, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVNI_SELECTED,
    LVN_COLUMNCLICK, LVN_GETINFOTIPW, LVN_ITEMCHANGED, LVS_EX_CHECKBOXES, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_EX_INFOTIP, LVS_REPORT, LVS_SHOWSELALWAYS, NMCUSTOMDRAW, NMHDR,
    NMITEMACTIVATE, NMLISTVIEW, NMLVCUSTOMDRAW, NMLVGETINFOTIPW, NMTREEVIEWW, NM_CUSTOMDRAW,
    NM_DBLCLK, NM_RCLICK, PBM_SETPOS, PBM_SETRANGE32, SBARS_SIZEGRIP, SB_SETPARTS, SB_SETTEXTW,
    TTM_SETMAXTIPWIDTH, TVN_ITEMEXPANDINGW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_CONTROL, VK_ESCAPE, VK_F5,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnableMenuItem, EnumChildWindows,
    GetClientRect, GetCursorPos, GetMenu, GetMessageW, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, IsDialogMessageW, LoadCursorW, LoadImageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu,
    TranslateMessage, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CBN_SELCHANGE, CBS_AUTOHSCROLL,
    CBS_DROPDOWN, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CB_SETEDITSEL,
    CREATESTRUCTW, CW_USEDEFAULT, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GWLP_USERDATA, HICON, HMENU, ICON_BIG, ICON_SMALL, IDCANCEL, IDC_ARROW, IDYES,
    IMAGE_ICON, LR_DEFAULTCOLOR, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONQUESTION,
    MB_ICONWARNING, MB_OK, MB_YESNO, MF_CHECKED, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MINMAXINFO, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOWMAXIMIZED,
    SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOWPLACEMENT, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CREATE, WM_CTLCOLORBTN, WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY,
    WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_NCACTIVATE,
    WM_NCDESTROY, WM_NCPAINT, WM_NOTIFY, WM_SETFONT, WM_SETICON, WM_SETREDRAW, WM_SIZE,
    WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::{query_fixed_drives, DriveSpaceInfo};
use crate::core::engine::{
    apply_ignore_list, clean_selected_with, counted_twice, format_bytes, running_hits,
    scan_all_with, CleanupReport, ScanItem, ScanReport,
};
use crate::core::fs_win32::{canonicalize_drive_root, read_dir_nt, strip_extended_prefix};
use crate::core::opt_in::OptInKind;
use crate::core::resolvers::{
    scan_large_folder_radar_ex, RadarReport, WslDiskReport, DEFAULT_RADAR_THRESHOLD_BYTES,
};
use crate::core::rules::{add_project_folders, load_rules_layered_all, ResolverKind};
use crate::core::system::{list_running_processes, UiSettings, UserState, Win32ServiceController};
use crate::core::wsl::{
    build_wsl_commands, execute_wsl_cleanup, RealWslExecutor, WslCleanupOptions, WslCleanupSummary,
};
use crate::core::wsl_disk::{shrink_wsl_disk, trim_step, ShrinkReport, WslDistro};
use custom_draw::{BarScale, DriveGauge};
use theme::Theme;
use tree::{TreePanel, TreeResult};
use win::{
    create_control, fit_into, message_box, open_folder, place, scale, set_text, to_wide,
    window_dpi, window_text, work_area,
};

const WINDOW_CLASS: &str = "WgdMainWindowClass";
const WM_APP_WORKER_EVENT: u32 = WM_APP + 1;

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
const IDC_GAUGES: usize = 1017;
const IDC_LBL_FILTER: usize = 1018;
const IDC_EDT_FILTER: usize = 1019;
const IDC_CMB_FILTER: usize = 1020;
const IDC_ACTIVITY: usize = 1021;
const IDC_TREE: usize = 1022;
const IDC_TREE_HEADER: usize = 1023;
const IDC_BTN_CANCEL: usize = 1024;
const IDC_ESCAPE: usize = IDCANCEL as usize;

const IDM_CTX_OPEN_EXPLORER: usize = 2001;
const IDM_CTX_COPY_PATHS: usize = 2002;
const IDM_CTX_INSPECT_LOG: usize = 2003;
const IDM_CTX_IGNORE: usize = 2004;
const IDM_CTX_INSPECT_TREE: usize = 2005;
const IDM_CTX_PERSONAL_RULE: usize = 2006;

const IDM_IMPORT_RULES: usize = 2101;
const IDM_EXIT: usize = 2102;
const IDM_IGNORE_LIST: usize = 2103;
const IDM_HISTORY: usize = 2104;
const IDM_WSL_ASSISTANT: usize = 2105;
const IDM_TOGGLE_TREE: usize = 2106;
const IDM_REFRESH_DRIVES: usize = 2107;
const IDM_AUDIT_EMBEDDED: usize = 2108;
const IDM_ABOUT: usize = 2109;
const IDM_TOGGLE_EMPTY: usize = 2110;
const IDM_PROJECT_FOLDERS: usize = 2111;
const IDM_PERSONAL_RULE: usize = 2112;

const MIN_WINDOW_WIDTH: i32 = 900;
const MIN_WINDOW_HEIGHT: i32 = 600;
const DEFAULT_WINDOW_WIDTH: i32 = 1120;
const DEFAULT_WINDOW_HEIGHT: i32 = 740;
/// The Directory Inspector is shown by default from this window width.
const TREE_MIN_WINDOW_WIDTH: i32 = 980;

const COL_TIER: usize = 1;
const COL_SIZE: usize = 3;
const COL_FILES: usize = 4;
const COL_STATUS: usize = 5;
/// Title, width at 96 DPI, and alignment. Layout stretches the last column.
const COLUMNS: [(&str, i32, i32); 6] = [
    ("Name", 236, LVCFMT_LEFT),
    ("Tier", 52, LVCFMT_LEFT),
    ("Category", 80, LVCFMT_LEFT),
    ("Size", 96, LVCFMT_RIGHT),
    ("Files", 62, LVCFMT_RIGHT),
    ("Status / Notes", 180, LVCFMT_LEFT),
];
const STATUS_PARTS: usize = 3;

enum UiEvent {
    Progress {
        current: usize,
        total: usize,
        activity: String,
    },
    ScanComplete(ScanReport),
    CleanComplete(CleanupReport),
    RadarComplete {
        root: PathBuf,
        report: RadarReport,
    },
    TreeReady(TreeResult),
    Drives(Vec<DriveSpaceInfo>),
    LogLine(String),
    WslCleanComplete(WslCleanupSummary),
    WslShrinkComplete {
        disk: PathBuf,
        result: Result<ShrinkReport, String>,
    },
    Error(String),
}

/// Sends events from worker threads to the main window.
#[derive(Clone)]
struct WorkerQueue {
    events: Arc<Mutex<VecDeque<UiEvent>>>,
    hwnd: isize,
}

impl WorkerQueue {
    fn push(&self, event: UiEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(event);
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_APP_WORKER_EVENT, 0, 0);
        }
    }
}

struct UiRow {
    /// Identity that survives sorting, filtering, and reloads.
    uid: u64,
    checked: bool,
    rule_id: String,
    name: String,
    tier_label: String,
    tier: u8,
    category: String,
    bytes: u64,
    files: u64,
    status: String,
    paths: Vec<PathBuf>,
    /// `bytes` split by drive letter, for the projected gain in the drive gauges.
    drive_bytes: Vec<(char, u64)>,
    requires_admin: bool,
    read_only: bool,
    is_radar: bool,
    /// The scan found nothing here.
    empty: bool,
    scan_item: Option<ScanItem>,
}

impl UiRow {
    fn cell_text(&self, column: usize) -> String {
        match column {
            0 => self.name.clone(),
            COL_TIER => self.tier_label.clone(),
            2 => self.category.clone(),
            COL_SIZE => format_bytes(self.bytes),
            COL_FILES => tree::group_digits(self.files),
            _ => self.status.clone(),
        }
    }

    fn set_bytes(&mut self, bytes: u64) {
        for (_, part) in &mut self.drive_bytes {
            *part = (*part as f64 * bytes as f64 / self.bytes.max(1) as f64) as u64;
        }
        self.bytes = bytes;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RowKind {
    #[default]
    All,
    Tier1,
    Tier2,
    AdminRequired,
    ReadOnly,
}

const ROW_KINDS: [(&str, RowKind); 5] = [
    ("All", RowKind::All),
    ("Tier 1 (Safe)", RowKind::Tier1),
    ("Tier 2 (Review)", RowKind::Tier2),
    ("Admin Required", RowKind::AdminRequired),
    ("Read-Only / Radar", RowKind::ReadOnly),
];

#[derive(Debug, Clone, Default)]
struct RowFilter {
    /// Lowercase; matches name, category, status, rule id, and target paths.
    text: String,
    kind: RowKind,
    show_empty: bool,
}

impl RowFilter {
    fn matches(&self, row: &UiRow) -> bool {
        let kind_matches = match self.kind {
            RowKind::All => true,
            RowKind::Tier1 => !row.read_only && row.tier == 1,
            RowKind::Tier2 => !row.read_only && row.tier != 1,
            RowKind::AdminRequired => row.requires_admin,
            RowKind::ReadOnly => row.read_only,
        };
        let contains = |s: &str| s.to_lowercase().contains(&self.text);
        kind_matches
            && (self.show_empty || !row.empty)
            && (self.text.is_empty()
                || contains(&row.name)
                || contains(&row.category)
                || contains(&row.status)
                || contains(&row.rule_id)
                || row.paths.iter().any(|p| contains(&p.to_string_lossy())))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SortOrder {
    column: usize,
    ascending: bool,
}

/// Maps ListView positions to indices into the master rows.
fn compute_visible(rows: &[UiRow], filter: &RowFilter, sort: Option<SortOrder>) -> Vec<usize> {
    let mut visible: Vec<usize> = (0..rows.len())
        .filter(|&i| filter.matches(&rows[i]))
        .collect();
    if let Some(sort) = sort {
        visible.sort_by(|&a, &b| {
            let (a, b) = (&rows[a], &rows[b]);
            let order = match sort.column {
                COL_SIZE => a.bytes.cmp(&b.bytes),
                COL_FILES => a.files.cmp(&b.files),
                column => a
                    .cell_text(column)
                    .to_lowercase()
                    .cmp(&b.cell_text(column).to_lowercase()),
            };
            if sort.ascending {
                order
            } else {
                order.reverse()
            }
        });
    }
    visible
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SelectionTotals {
    bytes: u64,
    count: usize,
    /// Checked rows that the current filter does not show.
    hidden: usize,
}

fn checked_items(rows: &[UiRow]) -> impl Iterator<Item = &ScanItem> + Clone {
    rows.iter()
        .filter(|r| r.checked)
        .filter_map(|r| r.scan_item.as_ref())
}

fn selection_totals(rows: &[UiRow], visible: &[usize]) -> SelectionTotals {
    let mut totals = SelectionTotals::default();
    for row in rows.iter().filter(|r| r.checked) {
        totals.bytes = totals.bytes.saturating_add(row.bytes);
        totals.count += 1;
    }
    let twice: u64 = counted_twice(checked_items(rows)).iter().map(|t| t.1).sum();
    totals.bytes = totals.bytes.saturating_sub(twice);
    let shown = visible.iter().filter(|&&i| rows[i].checked).count();
    totals.hidden = totals.count - shown;
    totals
}

fn drive_letter(path: &Path) -> Option<char> {
    let plain = strip_extended_prefix(path);
    let text = plain.to_string_lossy();
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase())
        }
        _ => None,
    }
}

/// `None` if `items` holds no personal data.
fn personal_data_warning(items: &[ScanItem]) -> Option<String> {
    const MAX_LISTED: usize = 10;
    let section = |kind: OptInKind, text: &str| {
        let labels: Vec<&str> = items
            .iter()
            .filter(|i| i.opt_in == Some(kind))
            .flat_map(|i| i.opt_in_labels.iter().map(String::as_str))
            .collect();
        if labels.is_empty() {
            return String::new();
        }
        let mut out = format!("\n\n{text}");
        for label in labels.iter().take(MAX_LISTED) {
            out.push_str(&format!("\n- {label}"));
        }
        if labels.len() > MAX_LISTED {
            let more = labels.len() - MAX_LISTED;
            out.push_str(&format!("\n(+{more} more, see the log)"));
        }
        out
    };
    let apps = section(
        OptInKind::WebViewProfile,
        "You will be SIGNED OUT of the web view in these apps. Its saved logins, cookies, settings, and offline data are lost:",
    );
    let projects = section(
        OptInKind::VsCodeWorkspace,
        "The VS Code CHAT HISTORY and workspace state of these missing projects are lost. If you only moved or renamed a project, choose No:",
    );
    if apps.is_empty() && projects.is_empty() {
        return None;
    }
    Some(format!(
        "The selection contains PERSONAL DATA, not only caches. There is no backup and no undo.{apps}{projects}\n\n\
         Close these apps first. An app that is still open is skipped and keeps its data.\n\n\
         Delete this personal data permanently?"
    ))
}

/// Bytes per drive. `path_bytes` holds the measured size of each path.
fn drive_split(paths: &[PathBuf], path_bytes: &[u64]) -> Vec<(char, u64)> {
    let mut split: Vec<(char, u64)> = Vec::new();
    for (path, &bytes) in paths.iter().zip(path_bytes) {
        let Some(letter) = drive_letter(path) else {
            continue;
        };
        match split.iter_mut().find(|(l, _)| *l == letter) {
            Some((_, total)) => *total = total.saturating_add(bytes),
            None => split.push((letter, bytes)),
        }
    }
    split
}

fn drive_gauges(drives: &[DriveSpaceInfo], rows: &[UiRow]) -> Vec<DriveGauge> {
    let twice = counted_twice(checked_items(rows));
    drives
        .iter()
        .map(|drive| {
            let letter = drive_letter(Path::new(&drive.root));
            let reclaimable = rows
                .iter()
                .filter(|r| r.checked)
                .flat_map(|r| &r.drive_bytes)
                .filter(|(l, _)| Some(*l) == letter)
                .fold(0u64, |acc, (_, bytes)| acc.saturating_add(*bytes));
            let twice_here: u64 = twice
                .iter()
                .filter(|(path, ..)| drive_letter(path) == letter)
                .map(|t| t.1)
                .sum();
            DriveGauge {
                drive: drive.clone(),
                reclaimable: reclaimable.saturating_sub(twice_here),
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct WindowControls {
    btn_scan: HWND,
    btn_clean: HWND,
    btn_radar: HWND,
    btn_cancel: HWND,
    chk_dry_run: HWND,
    btn_admin: HWND,
    btn_sel_t1: HWND,
    btn_sel_none: HWND,
    btn_ignore: HWND,
    btn_wsl: HWND,
    btn_theme: HWND,
    lbl_radar: HWND,
    cmb_radar: HWND,
    gauges: HWND,
    lbl_filter: HWND,
    edt_filter: HWND,
    cmb_filter: HWND,
    listview: HWND,
    activity: HWND,
    progress: HWND,
    log: HWND,
    statusbar: HWND,
}

/// Window procedures are re-entered while a Win32 call is active (notifications, nested message
/// loops of dialogs and menus). All mutable state is therefore behind `Cell`/`RefCell`, and no
/// mutable borrow may be held across a Win32 call.
struct WindowState {
    ctx: UserContext,
    exe_dir: Option<PathBuf>,
    state_dir: PathBuf,
    ignore_dirs: Vec<PathBuf>,
    settings: UiSettings,
    project_folders: RefCell<Vec<PathBuf>>,
    /// Set after the user picks a theme; otherwise the system theme is used at every start.
    theme_choice: Cell<Option<bool>>,
    enumeration_engine: &'static str,
    theme: Theme,
    icon_big: HICON,
    icon_small: HICON,
    hwnd: Cell<HWND>,
    controls: Cell<Option<WindowControls>>,
    font: Cell<HFONT>,
    dpi: Cell<u32>,
    ignore_list: RefCell<HashSet<String>>,
    covered_paths: RefCell<HashSet<String>>,
    wsl_reports: RefCell<Vec<WslDiskReport>>,
    rows: RefCell<Vec<UiRow>>,
    visible_indices: RefCell<Vec<usize>>,
    next_uid: Cell<u64>,
    filter: RefCell<RowFilter>,
    sort: Cell<Option<SortOrder>>,
    bar_scale: Cell<BarScale>,
    drives: RefCell<Option<Vec<DriveSpaceInfo>>>,
    tree: TreePanel,
    operation: RefCell<Option<String>>,
    tree_activity: RefCell<Option<String>>,
    events: Arc<Mutex<VecDeque<UiEvent>>>,
    busy: Cell<bool>,
    /// A live cleanup is deleting files, so the inspector must not open folders.
    deleting: Cell<bool>,
    /// Stops the running operation. Every operation gets a new flag.
    cancel: RefCell<Arc<AtomicBool>>,
    /// Close the window as soon as the running cleanup has stopped.
    close_pending: Cell<bool>,
    updating_list: Cell<bool>,
}

impl Drop for WindowState {
    fn drop(&mut self) {
        unsafe {
            if !self.font.get().is_null() {
                DeleteObject(self.font.get());
            }
            for icon in [self.icon_big, self.icon_small] {
                if !icon.is_null() {
                    DestroyIcon(icon);
                }
            }
        }
    }
}

pub fn run_gui(ctx: UserContext, exe_dir: Option<PathBuf>) -> i32 {
    unsafe {
        let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
        let dark = UserState::load_settings(&state_dir)
            .dark
            .unwrap_or_else(theme::detect_system_dark_mode);
        let state = match create_main_window(ctx, exe_dir, dark) {
            Ok(state) => state,
            Err(text) => {
                message_box(null_mut(), &text, "wgd Error", MB_OK | MB_ICONWARNING);
                return 1;
            }
        };
        let hwnd = state.hwnd.get();
        let show = if state.settings.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        };
        ShowWindow(hwnd, show);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            let ret = GetMessageW(&mut msg, null_mut(), 0, 0);
            if ret == 0 || ret == -1 {
                break;
            }
            // A multiline EDIT under IsDialogMessage closes its parent when Escape is pressed.
            let escape_in_log = msg.message == WM_KEYDOWN
                && msg.wParam == VK_ESCAPE as WPARAM
                && state.controls.get().is_some_and(|c| c.log == msg.hwnd);
            if escape_in_log || state.handle_shortcut(&msg) || IsDialogMessageW(hwnd, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        msg.wParam as i32
    }
}

/// Creates the hidden main window. The window holds its own reference to the returned state.
unsafe fn create_main_window(
    ctx: UserContext,
    exe_dir: Option<PathBuf>,
    dark: bool,
) -> Result<Rc<WindowState>, String> {
    let icc = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES
            | ICC_TREEVIEW_CLASSES
            | ICC_PROGRESS_CLASS
            | ICC_BAR_CLASSES
            | ICC_STANDARD_CLASSES,
    };
    InitCommonControlsEx(&icc);

    let hinstance = win::instance();
    let class_name = to_wide(WINDOW_CLASS);
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(wnd_proc);
    wc.hInstance = hinstance;
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = class_name.as_ptr();
    // A failure here also makes CreateWindowExW fail, which is reported below.
    RegisterClassExW(&wc);

    let load_icon = |size| {
        LoadImageW(
            hinstance,
            std::ptr::without_provenance(1),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        ) as HICON
    };
    let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
    let ignore_dirs = UserState::ignore_dirs(exe_dir.as_deref(), &state_dir, &ctx);
    // An invalid list is reported in the log here, and it stops every scan until it is repaired.
    let ignore_list = UserState::load_ignore_lists(&ignore_dirs).unwrap_or_default();
    let settings = UserState::load_settings(&state_dir);
    let sort = settings
        .sort_column
        .filter(|column| *column < COLUMNS.len())
        .map(|column| SortOrder {
            column,
            ascending: settings.sort_ascending,
        });
    let (window_width, window_height) = settings
        .window_size
        .unwrap_or((DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT));
    let enumeration_engine = if read_dir_nt(&ctx.user_profile).is_ok() {
        "NtQueryDirectoryFileEx"
    } else {
        "FindFirstFileExW"
    };
    let title = to_wide(&format!(
        "windows-gunk-decimator (wgd) v{} [{} | Profile: {}]",
        env!("CARGO_PKG_VERSION"),
        if ctx.is_elevated {
            "Administrator"
        } else {
            "Standard"
        },
        ctx.profile_display_name()
    ));

    let state = Rc::new(WindowState {
        ctx,
        exe_dir,
        state_dir,
        ignore_dirs,
        theme_choice: Cell::new(settings.dark),
        filter: RefCell::new(RowFilter {
            show_empty: settings.show_empty,
            ..Default::default()
        }),
        project_folders: RefCell::new(settings.project_folders.clone()),
        settings,
        enumeration_engine,
        theme: Theme::new(dark),
        icon_big: load_icon(32),
        icon_small: load_icon(16),
        hwnd: Cell::new(null_mut()),
        controls: Cell::new(None),
        font: Cell::new(null_mut()),
        dpi: Cell::new(96),
        ignore_list: RefCell::new(ignore_list),
        covered_paths: RefCell::default(),
        wsl_reports: RefCell::default(),
        rows: RefCell::default(),
        visible_indices: RefCell::default(),
        next_uid: Cell::new(1),
        sort: Cell::new(sort),
        bar_scale: Cell::default(),
        drives: RefCell::default(),
        tree: TreePanel::new(),
        operation: RefCell::default(),
        tree_activity: RefCell::default(),
        events: Arc::default(),
        busy: Cell::new(false),
        deleting: Cell::new(false),
        cancel: RefCell::default(),
        close_pending: Cell::new(false),
        updating_list: Cell::new(false),
    });

    let menu = create_menu_bar();
    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        title.as_ptr(),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        DEFAULT_WINDOW_WIDTH,
        DEFAULT_WINDOW_HEIGHT,
        null_mut(),
        menu,
        hinstance,
        Rc::as_ptr(&state) as *const c_void,
    );
    if hwnd.is_null() {
        let err = GetLastError();
        DestroyMenu(menu);
        return Err(format!("Failed to create main window (error {err})."));
    }

    let mut rc: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rc);
    let bounds = fit_into(
        work_area(hwnd),
        rc.left,
        rc.top,
        scale(window_width.max(MIN_WINDOW_WIDTH), state.dpi.get()),
        scale(window_height.max(MIN_WINDOW_HEIGHT), state.dpi.get()),
    );
    SetWindowPos(
        hwnd,
        null_mut(),
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
        SWP_NOZORDER | SWP_NOACTIVATE,
    );
    Ok(state)
}

unsafe fn append_menu_item(menu: HMENU, id: usize, label: &str) {
    let wide = to_wide(label);
    AppendMenuW(menu, MF_STRING, id, wide.as_ptr());
}

/// Items with id 0 are separators.
unsafe fn append_submenu(bar: HMENU, label: &str, items: &[(usize, &str)]) {
    let popup = CreatePopupMenu();
    for &(id, text) in items {
        if id == 0 {
            AppendMenuW(popup, MF_SEPARATOR, 0, null());
        } else {
            append_menu_item(popup, id, text);
        }
    }
    let wide = to_wide(label);
    AppendMenuW(bar, MF_POPUP, popup as usize, wide.as_ptr());
}

/// Submenus belong to the bar, and the bar is destroyed together with its window.
unsafe fn create_menu_bar() -> HMENU {
    let bar = CreateMenu();
    append_submenu(
        bar,
        "&File",
        &[
            (IDC_BTN_SCAN, "&Scan\tF5"),
            (IDC_BTN_RADAR, "Run Large Folder &Radar"),
            (IDC_BTN_CANCEL, "S&top Current Operation\tEsc"),
            (IDM_IMPORT_RULES, "&Import && Audit Rule Pack..."),
            (IDM_PERSONAL_RULE, "Create &Personal Rule..."),
            (0, ""),
            (IDM_EXIT, "E&xit"),
        ],
    );
    append_submenu(
        bar,
        "&Tools",
        &[
            (IDM_IGNORE_LIST, "&Ignore List && Overrides..."),
            (IDM_PROJECT_FOLDERS, "&Project Folders..."),
            (IDM_HISTORY, "Cleanup &History..."),
            (IDM_WSL_ASSISTANT, "Shrink &WSL Disk..."),
            (IDC_BTN_WSL, "&Opt-In WSL Cache Cleanup..."),
        ],
    );
    append_submenu(
        bar,
        "&View",
        &[
            (IDM_TOGGLE_TREE, "Toggle &Directory Tree Panel"),
            (IDM_TOGGLE_EMPTY, "Show &Empty Items"),
            (IDC_BTN_THEME, "Toggle Dark/Light &Theme"),
            (IDM_REFRESH_DRIVES, "&Refresh Drive Gauges"),
        ],
    );
    append_submenu(
        bar,
        "&Help",
        &[
            (IDM_AUDIT_EMBEDDED, "Audit &Embedded Rules"),
            (IDM_ABOUT, "&About wgd"),
        ],
    );
    bar
}

/// Returns a counted reference, so the state outlives the window if a nested message loop
/// destroys it.
unsafe fn get_state(hwnd: HWND) -> Option<Rc<WindowState>> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
    if ptr.is_null() {
        return None;
    }
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let create = &*(lparam as *const CREATESTRUCTW);
        let ptr = create.lpCreateParams as *const WindowState;
        Rc::increment_strong_count(ptr);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
    }
    match get_state(hwnd) {
        Some(state) => state.handle_message(hwnd, msg, wparam, lparam),
        None => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl WindowState {
    unsafe fn handle_message(
        &self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CREATE => {
                self.on_create(hwnd);
                0
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam as *mut MINMAXINFO);
                let dpi = self.dpi.get();
                // On a small screen with high scaling, the window must still fit.
                let min = fit_into(
                    work_area(hwnd),
                    0,
                    0,
                    scale(MIN_WINDOW_WIDTH, dpi),
                    scale(MIN_WINDOW_HEIGHT, dpi),
                );
                info.ptMinTrackSize.x = min.right - min.left;
                info.ptMinTrackSize.y = min.bottom - min.top;
                0
            }
            WM_SIZE => {
                self.layout();
                0
            }
            WM_DPICHANGED => {
                self.on_dpi_changed((wparam & 0xFFFF) as u32, &*(lparam as *const RECT));
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                match (id, code) {
                    (IDC_EDT_FILTER, EN_CHANGE) | (IDC_CMB_FILTER, CBN_SELCHANGE) => {
                        self.on_filter_changed()
                    }
                    // Buttons and menu items both report code 0.
                    (_, 0) => self.on_command(id),
                    _ => {}
                }
                0
            }
            WM_NOTIFY => self.on_notify(lparam),
            WM_DRAWITEM => {
                self.on_draw_item(&*(lparam as *const DRAWITEMSTRUCT));
                1
            }
            WM_APP_WORKER_EVENT => {
                self.drain_worker_events();
                0
            }
            WM_CLOSE => {
                self.on_close();
                0
            }
            WM_ERASEBKGND => {
                self.theme.erase_background(hwnd, wparam as HDC);
                1
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => self
                .theme
                .control_color(msg, wparam as HDC, lparam as HWND)
                .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam)),
            theme::WM_UAHDRAWMENU | theme::WM_UAHDRAWMENUITEM => {
                if theme::paint_menu_bar(&self.theme, hwnd, msg, lparam) {
                    0
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_NCPAINT | WM_NCACTIVATE => {
                let result = DefWindowProcW(hwnd, msg, wparam, lparam);
                theme::paint_menu_separator(&self.theme, hwnd);
                result
            }
            WM_DESTROY => {
                self.save_settings();
                PostQuitMessage(0);
                0
            }
            WM_NCDESTROY => {
                let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const WindowState;
                // Releases the reference taken in WM_CREATE; the caller still holds another one.
                Rc::decrement_strong_count(ptr);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn controls(&self) -> WindowControls {
        self.controls.get().expect("controls exist after WM_CREATE")
    }

    fn queue(&self) -> WorkerQueue {
        WorkerQueue {
            events: Arc::clone(&self.events),
            hwnd: self.hwnd.get() as isize,
        }
    }

    unsafe fn on_close(&self) {
        let hwnd = self.hwnd.get();
        if self.busy.get() {
            let text = if self.deleting.get() {
                "A cleanup or disk shrink is running.\n\nStop it and exit? wgd closes after the current step has ended and paused services run again."
            } else {
                "An operation is currently running in the background.\n\nExit anyway?"
            };
            let flags = MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2;
            if message_box(hwnd, text, "Operation in Progress", flags) != IDYES {
                return;
            }
            // Checked after the message box, because it pumps messages. Exiting during a deletion
            // would leave paused services stopped.
            if self.deleting.get() {
                self.close_pending.set(true);
                self.cancel_operation();
                return;
            }
        }
        DestroyWindow(hwnd);
    }

    unsafe fn save_settings(&self) {
        let hwnd = self.hwnd.get();
        let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
        placement.length = size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut placement) == 0 {
            return;
        }
        let rc = placement.rcNormalPosition;
        let unscale = |v: i32| (v as f64 * 96.0 / self.dpi.get() as f64).round() as i32;
        let sort = self.sort.get();
        let settings = UiSettings {
            dark: self.theme_choice.get(),
            window_size: Some((unscale(rc.right - rc.left), unscale(rc.bottom - rc.top))),
            maximized: placement.showCmd == SW_SHOWMAXIMIZED as u32,
            sort_column: sort.map(|s| s.column),
            sort_ascending: sort.is_some_and(|s| s.ascending),
            show_empty: self.filter.borrow().show_empty,
            project_folders: self.project_folders.borrow().clone(),
        };
        if settings != self.settings {
            // The window is closing, so there is no place left to show an error.
            let _ = UserState::save_settings(&self.state_dir, &settings);
        }
    }

    /// Returns `true` if the message was a keyboard shortcut.
    unsafe fn handle_shortcut(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
        if msg.wParam == VK_F5 as WPARAM {
            self.start_scan();
        } else if ctrl && msg.wParam == b'F' as WPARAM {
            let edit = self.controls().edt_filter;
            SetFocus(edit);
            SendMessageW(edit, EM_SETSEL, 0, -1);
        } else {
            return false;
        }
        true
    }

    unsafe fn cancel_operation(&self) {
        if !self.busy.get() || IsWindowEnabled(self.controls().btn_cancel) == 0 {
            return;
        }
        self.cancel.borrow().store(true, Ordering::Relaxed);
        self.enable_cancel(false);
        self.log("Stopping the current operation...");
        self.set_operation("Stopping...".to_string());
    }

    unsafe fn enable_cancel(&self, enabled: bool) {
        EnableWindow(self.controls().btn_cancel, i32::from(enabled));
        let flag = if enabled { MF_ENABLED } else { MF_GRAYED };
        EnableMenuItem(GetMenu(self.hwnd.get()), IDC_BTN_CANCEL as u32, flag);
    }

    /// Reads the ignore list again. Returns `false` if it is not valid, because a scan without it
    /// would offer ignored folders for deletion.
    unsafe fn reload_ignore_list(&self) -> bool {
        match UserState::load_ignore_lists(&self.ignore_dirs) {
            Ok(list) => {
                self.ignore_list.replace(list);
                true
            }
            Err(e) => {
                let text = format!("The ignore list cannot be loaded: {e}");
                self.log(&text);
                message_box(
                    self.hwnd.get(),
                    &format!("{text}\n\nRepair or delete the file, then try again."),
                    "Ignore List",
                    MB_OK | MB_ICONWARNING,
                );
                false
            }
        }
    }

    unsafe fn on_create(&self, hwnd: HWND) {
        self.hwnd.set(hwnd);
        self.dpi.set(window_dpi(hwnd));
        self.font.set(win::create_ui_font(self.dpi.get()));
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_BIG as WPARAM,
            self.icon_big as LPARAM,
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            self.icon_small as LPARAM,
        );

        self.controls.set(Some(self.create_controls(hwnd)));
        self.init_controls();
        self.layout();
        self.theme.apply(hwnd);
        self.install_check_images();
        self.enable_cancel(false);
        self.sync_empty_check();
        self.sync_theme_label();
        self.update_totals();
        self.update_activity();
        self.refresh_drives();
        self.log_welcome();
    }

    /// Creation order is also the keyboard tab order.
    unsafe fn create_controls(&self, hwnd: HWND) -> WindowControls {
        let make = |class: &str, text: &str, style: u32, id: usize| {
            create_control(
                class,
                text,
                WS_CHILD | WS_VISIBLE | style,
                hwnd,
                id,
                self.font.get(),
            )
        };
        let push = |text: &str, id: usize| make("BUTTON", text, WS_TABSTOP, id);
        let combo_style = WS_TABSTOP | WS_VSCROLL;
        let admin_label = if self.ctx.is_elevated {
            "Admin Active"
        } else {
            "Restart as Admin"
        };

        let btn_scan = push("Scan", IDC_BTN_SCAN);
        let btn_clean = push("Clean Selected", IDC_BTN_CLEAN);
        let btn_radar = push("Large Folder Radar", IDC_BTN_RADAR);
        let btn_cancel = push("Stop", IDC_BTN_CANCEL);
        let chk_dry_run = make(
            "BUTTON",
            "Dry Run (Preview)",
            WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            IDC_CHK_DRY_RUN,
        );
        let btn_admin = push(admin_label, IDC_BTN_ADMIN);
        let btn_sel_t1 = push("Select Tier 1", IDC_BTN_SEL_T1);
        let btn_sel_none = push("Select None", IDC_BTN_SEL_NONE);
        let btn_ignore = push("Ignore Selected", IDC_BTN_IGNORE);
        let btn_wsl = push("WSL Cleanup...", IDC_BTN_WSL);
        let btn_theme = push("", IDC_BTN_THEME);
        let lbl_radar = make("STATIC", "Radar Root:", SS_CENTERIMAGE, IDC_LBL_RADAR);
        let cmb_radar = make(
            "COMBOBOX",
            "",
            combo_style | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32,
            IDC_CMB_RADAR,
        );
        let gauges = make("STATIC", "", SS_OWNERDRAW, IDC_GAUGES);
        let lbl_filter = make("STATIC", "Filter:", SS_CENTERIMAGE, IDC_LBL_FILTER);
        let edt_filter = make(
            "EDIT",
            "",
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            IDC_EDT_FILTER,
        );
        let cmb_filter = make(
            "COMBOBOX",
            "",
            combo_style | CBS_DROPDOWNLIST as u32,
            IDC_CMB_FILTER,
        );
        let listview = make(
            "SysListView32",
            "",
            WS_BORDER | WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS,
            IDC_LISTVIEW,
        );
        self.tree.create(hwnd, self.font.get());
        let activity = make(
            "STATIC",
            "",
            SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX,
            IDC_ACTIVITY,
        );
        let progress = make("msctls_progress32", "", 0, IDC_PROGRESS);
        let log = make(
            "EDIT",
            "",
            WS_BORDER | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            IDC_LOG,
        );
        let statusbar = make("msctls_statusbar32", "", SBARS_SIZEGRIP, IDC_STATUSBAR);

        WindowControls {
            btn_scan,
            btn_clean,
            btn_radar,
            btn_cancel,
            chk_dry_run,
            btn_admin,
            btn_sel_t1,
            btn_sel_none,
            btn_ignore,
            btn_wsl,
            btn_theme,
            lbl_radar,
            cmb_radar,
            gauges,
            lbl_filter,
            edt_filter,
            cmb_filter,
            listview,
            activity,
            progress,
            log,
            statusbar,
        }
    }

    unsafe fn init_controls(&self) {
        let c = self.controls();
        // Dry Run is checked by default for safety.
        SendMessageW(c.chk_dry_run, BM_SETCHECK, BST_CHECKED as WPARAM, 0);
        if self.ctx.is_elevated {
            EnableWindow(c.btn_admin, 0);
        } else {
            SendMessageW(c.btn_admin, BCM_SETSHIELD, 0, 1);
        }

        let mut roots = vec![
            self.ctx.user_profile.to_string_lossy().into_owned(),
            r"C:\".to_string(),
        ];
        if Path::new(r"D:\").exists() {
            roots.push(r"D:\".to_string());
        }
        fill_combo(c.cmb_radar, roots.iter().map(String::as_str));
        fill_combo(c.cmb_filter, ROW_KINDS.iter().map(|(label, _)| *label));
        custom_draw::install_filter_hint(c.edt_filter, &self.theme);

        let ex_style =
            LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP;
        // Without a maximum width, a tooltip ignores line breaks.
        let tooltip = SendMessageW(c.listview, LVM_GETTOOLTIPS, 0, 0) as HWND;
        SendMessageW(
            tooltip,
            TTM_SETMAXTIPWIDTH,
            0,
            scale(560, self.dpi.get()) as LPARAM,
        );
        SendMessageW(
            c.listview,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            ex_style as WPARAM,
            ex_style as LPARAM,
        );
        for (index, (title, width, format)) in COLUMNS.iter().enumerate() {
            let mut title = to_wide(title);
            let mut column: LVCOLUMNW = std::mem::zeroed();
            column.mask = LVCF_FMT | LVCF_WIDTH | LVCF_TEXT;
            column.fmt = *format;
            column.cx = scale(*width, self.dpi.get());
            column.pszText = title.as_mut_ptr();
            column.iSubItem = index as i32;
            SendMessageW(
                c.listview,
                LVM_INSERTCOLUMNW,
                index as WPARAM,
                &column as *const _ as LPARAM,
            );
        }
        custom_draw::install_header_colors(c.listview, &self.theme);
        custom_draw::install_status_bar_colors(c.statusbar, &self.theme);

        SendMessageW(c.progress, PBM_SETRANGE32, 0, 100);
        // The default limit of 32 KB also applies to appended log lines.
        SendMessageW(c.log, EM_SETLIMITTEXT, 0x7FFF_FFFE, 0);
    }

    unsafe fn install_check_images(&self) {
        custom_draw::install_check_images(
            self.controls().listview,
            self.theme.palette(),
            self.dpi.get(),
        );
    }

    unsafe fn sync_empty_check(&self) {
        let show = self.filter.borrow().show_empty;
        let check = if show { MF_CHECKED } else { MF_UNCHECKED };
        CheckMenuItem(GetMenu(self.hwnd.get()), IDM_TOGGLE_EMPTY as u32, check);
    }

    unsafe fn toggle_empty_rows(&self) {
        let show = !self.filter.borrow().show_empty;
        self.filter.borrow_mut().show_empty = show;
        self.sync_empty_check();
        self.rebuild_list(self.selected_uid());
    }

    unsafe fn log_welcome(&self) {
        self.log(&format!(
            "Welcome to windows-gunk-decimator (wgd) v{} [{} | Profile: {} | Theme: {}].",
            env!("CARGO_PKG_VERSION"),
            self.privilege_label(),
            self.ctx.user_profile.display(),
            self.theme.label()
        ));
        self.log(
            "Safety active: Hard Blocklist enforced. Dry Run (Preview) is checked by default. Nothing is deleted automatically.",
        );
        self.log(&format!(
            "State dir: {} ({} ignored path(s) loaded). Click [Scan] to inspect reclaimable space.",
            self.state_dir.display(),
            self.ignore_list.borrow().len()
        ));
        if let Err(e) = UserState::load_ignore_lists(&self.ignore_dirs) {
            self.log(&format!(
                "WARNING: {e}. Scan and Radar are blocked until the ignore list is repaired."
            ));
        }
    }

    fn privilege_label(&self) -> &'static str {
        if self.ctx.is_elevated {
            "Administrator"
        } else {
            "Standard User"
        }
    }

    unsafe fn on_dpi_changed(&self, dpi: u32, bounds: &RECT) {
        let old_font = self.font.replace(win::create_ui_font(dpi));
        self.dpi.set(dpi);
        let hwnd = self.hwnd.get();
        EnumChildWindows(hwnd, Some(apply_font), self.font.get() as LPARAM);
        DeleteObject(old_font);
        self.install_check_images();
        for (index, (_, width, _)) in COLUMNS.iter().enumerate() {
            SendMessageW(
                self.controls().listview,
                LVM_SETCOLUMNWIDTH,
                index,
                scale(*width, dpi) as LPARAM,
            );
        }
        SetWindowPos(
            hwnd,
            null_mut(),
            bounds.left,
            bounds.top,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        self.layout();
    }

    unsafe fn layout(&self) {
        let Some(c) = self.controls.get() else {
            return;
        };
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd.get(), &mut client);
        let (width, height) = (client.right, client.bottom);
        if width <= 0 || height <= 0 {
            return;
        }
        let dpi = self.dpi.get();
        let px = |v: i32| scale(v, dpi);
        let (margin, gap, row_h) = (px(10), px(6), px(28));
        let inner_w = (width - 2 * margin).max(px(100));

        // The status bar positions itself; its height is needed for the rows above it.
        SendMessageW(c.statusbar, WM_SIZE, 0, 0);
        let mut status_rc: RECT = std::mem::zeroed();
        GetWindowRect(c.statusbar, &mut status_rc);
        let status_h = status_rc.bottom - status_rc.top;
        let parts: [i32; STATUS_PARTS] = [width * 28 / 100, width * 78 / 100, -1];
        SendMessageW(
            c.statusbar,
            SB_SETPARTS,
            STATUS_PARTS,
            parts.as_ptr() as LPARAM,
        );

        let place_row = |y: i32, items: &[(HWND, i32)]| {
            let mut x = margin;
            for &(control, w) in items {
                place(control, x, y, px(w), row_h);
                x += px(w) + gap;
            }
            x
        };

        let mut y = margin;
        let row1_end = place_row(
            y,
            &[
                (c.btn_scan, 88),
                (c.btn_clean, 120),
                (c.btn_radar, 142),
                (c.btn_cancel, 64),
                (c.chk_dry_run, 144),
            ],
        );
        let admin_w = px(146);
        let admin_x = (width - margin - admin_w).max(row1_end);
        place(c.btn_admin, admin_x, y, admin_w, row_h);

        y += row_h + gap;
        let radar_x = place_row(
            y,
            &[
                (c.btn_sel_t1, 86),
                (c.btn_sel_none, 80),
                (c.btn_ignore, 100),
                (c.btn_wsl, 104),
                (c.btn_theme, 92),
                (c.lbl_radar, 68),
            ],
        );
        let radar_w = (width - margin - radar_x).max(px(120));
        // The height of a combo box includes its open drop-down list.
        place(c.cmb_radar, radar_x, y + px(2), radar_w, px(180));
        // Resizing an editable combo box selects its whole text.
        SendMessageW(c.cmb_radar, CB_SETEDITSEL, 0, 0);

        y += row_h + gap;
        let drive_count = self.drives.borrow().as_ref().map_or(1, Vec::len);
        let gauges_h = custom_draw::gauge_strip_height(drive_count, inner_w, dpi);
        place(c.gauges, margin, y, inner_w, gauges_h);
        custom_draw::redraw(c.gauges);
        y += gauges_h + gap;

        let mut window_rc: RECT = std::mem::zeroed();
        GetWindowRect(self.hwnd.get(), &mut window_rc);
        let wide_window = window_rc.right - window_rc.left >= px(TREE_MIN_WINDOW_WIDTH);
        let show_tree = self.tree.update_visibility(wide_window);
        let tree_w = if show_tree {
            (inner_w * 32 / 100).max(px(260))
        } else {
            0
        };
        let list_w = if show_tree {
            inner_w - tree_w - gap
        } else {
            inner_w
        };
        let tree_x = margin + list_w + gap;
        let check = if show_tree { MF_CHECKED } else { MF_UNCHECKED };
        CheckMenuItem(GetMenu(self.hwnd.get()), IDM_TOGGLE_TREE as u32, check);

        let filter_h = px(24);
        let label_w = px(40);
        let kind_w = px(150);
        place(c.lbl_filter, margin, y, label_w, filter_h);
        let edit_x = margin + label_w;
        let edit_w = (list_w - label_w - kind_w - gap).clamp(px(80), px(360));
        place(c.edt_filter, edit_x, y, edit_w, filter_h);
        place(c.cmb_filter, edit_x + edit_w + gap, y, kind_w, px(200));
        place(self.tree.header(), tree_x, y, tree_w, filter_h);
        y += filter_h + gap;

        let log_h = px(108);
        let progress_h = px(12);
        let activity_h = px(20);
        let log_y = height - status_h - gap - log_h;
        let progress_y = log_y - gap - progress_h;
        let activity_y = progress_y - px(2) - activity_h;
        place(c.log, margin, log_y, inner_w, log_h);
        place(c.progress, margin, progress_y, inner_w, progress_h);
        place(c.activity, margin, activity_y, inner_w, activity_h);

        let content_h = (activity_y - px(2) - y).max(px(80));
        place(c.listview, margin, y, list_w, content_h);
        place(self.tree.tree(), tree_x, y, tree_w, content_h);

        let fixed: i32 = COLUMNS[..COL_STATUS].iter().map(|(_, w, _)| px(*w)).sum();
        let status_w = (list_w - fixed - px(24)).max(px(150));
        SendMessageW(
            c.listview,
            LVM_SETCOLUMNWIDTH,
            COL_STATUS,
            status_w as LPARAM,
        );
    }

    unsafe fn on_draw_item(&self, dis: &DRAWITEMSTRUCT) {
        if dis.CtlID as usize == IDC_GAUGES {
            let drives = self.drives.borrow();
            let gauges = drives
                .as_ref()
                .map(|list| drive_gauges(list, &self.rows.borrow()));
            custom_draw::draw_gauge_strip(
                dis,
                gauges.as_deref(),
                &self.theme,
                self.font.get(),
                self.dpi.get(),
            );
        }
    }

    unsafe fn log(&self, message: &str) {
        let log = self.controls().log;
        let timestamp = UserState::local_timestamp_iso();
        let time = timestamp.split('T').nth(1).unwrap_or(&timestamp);
        let line = to_wide(&format!("[{time}] {message}\r\n"));
        // A start position past the end moves the caret behind the last character.
        SendMessageW(log, EM_SETSEL, 0x7FFF_FFFE, 0x7FFF_FFFE);
        SendMessageW(log, EM_REPLACESEL, 0, line.as_ptr() as LPARAM);
    }

    unsafe fn set_status_part(&self, part: usize, text: &str) {
        let text = to_wide(text);
        SendMessageW(
            self.controls().statusbar,
            SB_SETTEXTW,
            part,
            text.as_ptr() as LPARAM,
        );
    }

    /// Recomputes everything that depends on the checked rows.
    unsafe fn update_totals(&self) {
        let (totals, shown, total) = {
            let rows = self.rows.borrow();
            let visible = self.visible_indices.borrow();
            (selection_totals(&rows, &visible), visible.len(), rows.len())
        };
        let mut text = format!(
            "Selected: {} ({} item{}",
            format_bytes(totals.bytes),
            totals.count,
            if totals.count == 1 { "" } else { "s" }
        );
        if totals.hidden > 0 {
            text.push_str(&format!(", {} hidden by filter", totals.hidden));
        }
        text.push(')');
        if shown < total {
            text.push_str(&format!("   Showing {shown} of {total} rows"));
        }
        self.set_status_part(
            0,
            &format!(
                "{} | {}",
                self.privilege_label(),
                self.ctx.profile_display_name()
            ),
        );
        self.set_status_part(1, &text);
        self.set_status_part(2, "Hard Blocklist: Active");
        custom_draw::redraw(self.controls().gauges);
    }

    /// Shows the foreground operation, else the running tree inspection, else the idle text.
    unsafe fn update_activity(&self) {
        let text = self
            .operation
            .borrow()
            .clone()
            .or_else(|| self.tree_activity.borrow().clone())
            .or_else(|| self.selected_details())
            .unwrap_or_else(|| {
                format!(
                    "Idle — Ready ({} + FileDispositionInfoEx)",
                    self.enumeration_engine
                )
            });
        set_text(self.controls().activity, &text);
    }

    /// The status column is often too narrow for the notes of a row.
    unsafe fn selected_details(&self) -> Option<String> {
        let index = self.selected_master_index()?;
        let rows = self.rows.borrow();
        let row = rows.get(index)?;
        Some(format!("{}: {}", row.name, row.status))
    }

    unsafe fn set_operation(&self, text: String) {
        self.operation.replace(Some(text));
        self.update_activity();
    }

    unsafe fn begin_operation(&self, activity: String, progress: usize) {
        self.cancel.replace(Arc::default());
        self.set_busy(true);
        SendMessageW(self.controls().progress, PBM_SETPOS, progress, 0);
        self.set_operation(activity);
    }

    unsafe fn finish_operation(&self) {
        SendMessageW(self.controls().progress, PBM_SETPOS, 0, 0);
        self.operation.replace(None);
        self.deleting.set(false);
        self.update_activity();
        self.set_busy(false);
        self.update_totals();
        if self.close_pending.get() {
            PostMessageW(self.hwnd.get(), WM_CLOSE, 0, 0);
        }
    }

    unsafe fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        let c = self.controls();
        let enabled = i32::from(!busy);
        self.enable_cancel(busy);
        let focus = GetFocus();
        if !busy && focus == c.btn_cancel {
            SetFocus(c.listview);
        }
        for control in [
            c.btn_scan,
            c.btn_clean,
            c.btn_radar,
            c.chk_dry_run,
            c.btn_sel_t1,
            c.btn_sel_none,
            c.btn_ignore,
            c.btn_wsl,
            c.cmb_radar,
        ] {
            EnableWindow(control, enabled);
        }
        if !self.ctx.is_elevated {
            EnableWindow(c.btn_admin, enabled);
        }
        // The keyboard does not work while a disabled control has the focus.
        if busy && !focus.is_null() && IsWindowEnabled(focus) == 0 {
            SetFocus(c.btn_cancel);
        }
        let menu = GetMenu(self.hwnd.get());
        for id in [
            IDC_BTN_SCAN,
            IDC_BTN_RADAR,
            IDC_BTN_WSL,
            IDM_IMPORT_RULES,
            IDM_IGNORE_LIST,
            IDM_PROJECT_FOLDERS,
            IDM_PERSONAL_RULE,
        ] {
            let flag = if busy { MF_GRAYED } else { MF_ENABLED };
            EnableMenuItem(menu, id as u32, flag);
        }
    }

    unsafe fn sync_theme_label(&self) {
        let label = format!("Theme: {}", self.theme.label());
        set_text(self.controls().btn_theme, &label);
    }

    unsafe fn toggle_theme(&self) {
        self.theme.set_dark(!self.theme.is_dark());
        self.theme_choice.set(Some(self.theme.is_dark()));
        self.theme.apply(self.hwnd.get());
        self.install_check_images();
        self.sync_theme_label();
        self.log(&format!("Switched theme to {}.", self.theme.label()));
    }

    unsafe fn refresh_drives(&self) {
        let queue = self.queue();
        // A sleeping hard disk can take seconds to answer.
        thread::spawn(move || queue.push(UiEvent::Drives(query_fixed_drives())));
    }

    unsafe fn on_filter_changed(&self) {
        let c = self.controls();
        let text = window_text(c.edt_filter).trim().to_lowercase();
        let index = SendMessageW(c.cmb_filter, CB_GETCURSEL, 0, 0).max(0) as usize;
        let kind = ROW_KINDS.get(index).map_or(RowKind::All, |(_, kind)| *kind);
        let show_empty = self.filter.borrow().show_empty;
        self.filter.replace(RowFilter {
            text,
            kind,
            show_empty,
        });
        self.rebuild_list(self.selected_uid());
    }

    unsafe fn sort_by_column(&self, column: usize) {
        let ascending = match self.sort.get() {
            Some(sort) if sort.column == column => !sort.ascending,
            // Numbers start with the largest value, text with A.
            _ => !matches!(column, COL_SIZE | COL_FILES),
        };
        self.sort.set(Some(SortOrder { column, ascending }));
        self.rebuild_list(self.selected_uid());
    }

    unsafe fn update_sort_arrow(&self) {
        let header = SendMessageW(self.controls().listview, LVM_GETHEADER, 0, 0) as HWND;
        for column in 0..COLUMNS.len() {
            let mut item: HDITEMW = std::mem::zeroed();
            item.mask = HDI_FORMAT;
            SendMessageW(header, HDM_GETITEMW, column, &mut item as *mut _ as LPARAM);
            item.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
            if let Some(sort) = self.sort.get().filter(|s| s.column == column) {
                item.fmt |= if sort.ascending {
                    HDF_SORTUP
                } else {
                    HDF_SORTDOWN
                };
            }
            SendMessageW(header, HDM_SETITEMW, column, &item as *const _ as LPARAM);
        }
    }

    /// Refills the ListView from the master rows with the current filter and sort order.
    /// `selected` must be read before the master rows change, because positions are remapped.
    unsafe fn rebuild_list(&self, selected: Option<u64>) {
        let list = self.controls().listview;
        let visible = compute_visible(&self.rows.borrow(), &self.filter.borrow(), self.sort.get());

        self.updating_list.set(true);
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LVM_DELETEALLITEMS, 0, 0);
        self.visible_indices.replace(visible);
        {
            let rows = self.rows.borrow();
            let visible = self.visible_indices.borrow();
            self.bar_scale
                .set(BarScale::of(visible.iter().map(|&i| &rows[i])));
            for (position, &index) in visible.iter().enumerate() {
                let row = &rows[index];
                insert_list_row(list, position, row);
                if selected == Some(row.uid) {
                    let flags = LVIS_SELECTED | LVIS_FOCUSED;
                    set_item_state(list, position, flags, flags);
                }
            }
        }
        if let Some(position) = self.selected_position() {
            SendMessageW(list, LVM_ENSUREVISIBLE, position, 0);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        self.updating_list.set(false);

        custom_draw::redraw(list);
        self.update_sort_arrow();
        self.update_totals();
    }

    unsafe fn selected_position(&self) -> Option<usize> {
        let position = SendMessageW(
            self.controls().listview,
            LVM_GETNEXTITEM,
            usize::MAX,
            LVNI_SELECTED as LPARAM,
        );
        usize::try_from(position).ok()
    }

    fn master_index(&self, position: usize) -> Option<usize> {
        self.visible_indices.borrow().get(position).copied()
    }

    unsafe fn selected_master_index(&self) -> Option<usize> {
        self.selected_position().and_then(|p| self.master_index(p))
    }

    unsafe fn selected_uid(&self) -> Option<u64> {
        self.selected_master_index()
            .map(|index| self.rows.borrow()[index].uid)
    }

    /// Checks exactly the rows for which `want` is true, including rows hidden by the filter.
    unsafe fn set_checks(&self, want: impl Fn(&UiRow) -> bool) {
        for row in self.rows.borrow_mut().iter_mut() {
            row.checked = !row.read_only && want(row);
        }
        self.updating_list.set(true);
        {
            let rows = self.rows.borrow();
            for (position, &index) in self.visible_indices.borrow().iter().enumerate() {
                set_item_checked(self.controls().listview, position, rows[index].checked);
            }
        }
        self.updating_list.set(false);
        self.update_totals();
    }

    fn take_uid(&self) -> u64 {
        self.next_uid.replace(self.next_uid.get() + 1)
    }

    unsafe fn on_command(&self, id: usize) {
        match id {
            IDC_BTN_SCAN => self.start_scan(),
            IDC_BTN_CLEAN => self.start_clean(),
            IDC_BTN_RADAR => self.start_radar(),
            // Escape arrives as IDCANCEL.
            IDC_BTN_CANCEL | IDC_ESCAPE => self.cancel_operation(),
            IDM_TOGGLE_EMPTY => self.toggle_empty_rows(),
            IDC_BTN_ADMIN => self.restart_as_admin(),
            IDC_BTN_SEL_T1 => {
                let elevated = self.ctx.is_elevated;
                self.set_checks(|row| {
                    row.tier == 1
                        && (elevated || !row.requires_admin)
                        && (row.bytes > 0 || row.files > 0)
                });
            }
            IDC_BTN_SEL_NONE => self.set_checks(|_| false),
            IDC_BTN_IGNORE => match self.selected_master_index() {
                Some(index) => self.ignore_row(index),
                None => {
                    self.log("Select a row first to add its target path(s) to wgd-ignore.json.")
                }
            },
            IDC_BTN_WSL => self.start_wsl_cleanup(),
            IDC_BTN_THEME => self.toggle_theme(),
            IDM_PERSONAL_RULE => dialogs::pick_personal_rule(self),
            IDM_IMPORT_RULES => dialogs::import_rule_pack(self),
            IDM_EXIT => {
                PostMessageW(self.hwnd.get(), WM_CLOSE, 0, 0);
            }
            IDM_IGNORE_LIST => dialogs::manage_ignore_list(self),
            IDM_PROJECT_FOLDERS => dialogs::manage_project_folders(self),
            IDM_HISTORY => dialogs::show_history(self),
            IDM_WSL_ASSISTANT => dialogs::show_wsl_assistant(self),
            IDM_TOGGLE_TREE => self.show_tree(!self.tree.is_visible()),
            IDM_REFRESH_DRIVES => {
                self.refresh_drives();
                self.log("Refreshing drive gauges.");
            }
            IDM_AUDIT_EMBEDDED => dialogs::audit_embedded_rules(self),
            IDM_ABOUT => self.show_about(),
            _ => {}
        }
    }

    unsafe fn show_about(&self) {
        let text = format!(
            "windows-gunk-decimator (wgd) v{}\n\n\
             Fast, safe, single-binary native Windows disk cleaner.\n\n\
             Enumeration: {}\n\
             Deletion: FileDispositionInfoEx (POSIX semantics)\n\
             State folder: {}\n\n\
             The Hard Blocklist is always active.",
            env!("CARGO_PKG_VERSION"),
            self.enumeration_engine,
            self.state_dir.display()
        );
        message_box(
            self.hwnd.get(),
            &text,
            "About wgd",
            MB_OK | MB_ICONINFORMATION,
        );
    }

    unsafe fn on_notify(&self, lparam: LPARAM) -> LRESULT {
        let header = &*(lparam as *const NMHDR);
        match (header.idFrom, header.code) {
            (IDC_LISTVIEW, NM_CUSTOMDRAW) => {
                let cd = &mut *(lparam as *mut NMLVCUSTOMDRAW);
                let rows = self.rows.borrow();
                let row = self
                    .master_index(cd.nmcd.dwItemSpec)
                    .and_then(|i| rows.get(i));
                return custom_draw::draw_list_cell(
                    cd,
                    row,
                    self.bar_scale.get(),
                    self.theme.palette(),
                    self.dpi.get(),
                );
            }
            (IDC_CHK_DRY_RUN, NM_CUSTOMDRAW) => {
                let cd = &*(lparam as *const NMCUSTOMDRAW);
                return custom_draw::draw_dark_checkbox(cd, &self.theme, self.dpi.get());
            }
            (IDC_TREE, TVN_ITEMEXPANDINGW) => {
                self.tree.on_expanding(&*(lparam as *const NMTREEVIEWW));
            }
            (IDC_LISTVIEW, LVN_ITEMCHANGED) if !self.updating_list.get() => {
                self.on_item_changed(&*(lparam as *const NMLISTVIEW));
            }
            (IDC_LISTVIEW, LVN_GETINFOTIPW) => {
                self.fill_tooltip(&*(lparam as *const NMLVGETINFOTIPW));
            }
            (IDC_LISTVIEW, LVN_COLUMNCLICK) => {
                let info = &*(lparam as *const NMLISTVIEW);
                if let Ok(column) = usize::try_from(info.iSubItem) {
                    self.sort_by_column(column);
                }
            }
            (IDC_LISTVIEW, NM_RCLICK | NM_DBLCLK) => {
                let info = &*(lparam as *const NMITEMACTIVATE);
                let index = usize::try_from(info.iItem)
                    .ok()
                    .and_then(|position| self.master_index(position));
                match index {
                    Some(index) if header.code == NM_RCLICK => self.show_context_menu(index),
                    Some(index) => self.open_row(index),
                    None => {}
                }
            }
            _ => {}
        }
        0
    }

    unsafe fn fill_tooltip(&self, info: &NMLVGETINFOTIPW) {
        const MAX_PATHS: usize = 8;
        let rows = self.rows.borrow();
        let row = usize::try_from(info.iItem)
            .ok()
            .and_then(|position| self.master_index(position))
            .and_then(|index| rows.get(index));
        let (Some(row), Ok(capacity)) = (row, usize::try_from(info.cchTextMax)) else {
            return;
        };
        if capacity == 0 || info.pszText.is_null() {
            return;
        }
        let mut text = format!("{}\r\n{}", row.name, row.status);
        for path in row.paths.iter().take(MAX_PATHS) {
            text.push_str(&format!("\r\n{}", path.display()));
        }
        if row.paths.len() > MAX_PATHS {
            text.push_str(&format!("\r\n(+{} more)", row.paths.len() - MAX_PATHS));
        }
        let mut wide: Vec<u16> = text.encode_utf16().take(capacity - 1).collect();
        wide.push(0);
        std::ptr::copy_nonoverlapping(wide.as_ptr(), info.pszText, wide.len());
    }

    unsafe fn on_item_changed(&self, change: &NMLISTVIEW) {
        let Ok(position) = usize::try_from(change.iItem) else {
            return;
        };
        let Some(index) = self.master_index(position) else {
            return;
        };
        if change.uChanged & LVIF_STATE == 0 {
            return;
        }
        if change.uNewState & LVIS_SELECTED != 0 && change.uOldState & LVIS_SELECTED == 0 {
            self.inspect_row(index);
            self.update_activity();
        }

        let old_image = (change.uOldState & LVIS_STATEIMAGEMASK) >> 12;
        let new_image = (change.uNewState & LVIS_STATEIMAGEMASK) >> 12;
        if old_image == new_image || new_image == 0 {
            return;
        }
        let checked = new_image == 2;
        let (read_only, needs_admin, personal, name) = {
            let mut rows = self.rows.borrow_mut();
            let row = &mut rows[index];
            row.checked = checked && !row.read_only;
            let needs_admin = row.requires_admin && !self.ctx.is_elevated;
            let personal = row.scan_item.as_ref().is_some_and(|i| i.opt_in.is_some());
            (row.read_only, needs_admin, personal, row.name.clone())
        };
        if checked && read_only {
            self.updating_list.set(true);
            set_item_checked(self.controls().listview, position, false);
            self.updating_list.set(false);
            self.log("Read-only item cannot be selected for deletion (double-click to open in Explorer).");
        } else if checked && needs_admin {
            self.log(&format!(
                "Note: \"{name}\" requires Administrator privileges — click [Restart as Admin] to clean it."
            ));
        }
        if checked && personal {
            self.log(&format!(
                "WARNING: \"{name}\" contains personal data, not only caches. It cannot be restored after a cleanup."
            ));
        }
        self.update_totals();
    }

    unsafe fn show_tree(&self, show: bool) {
        self.tree.set_preference(show);
        self.layout();
        if show {
            if let Some(index) = self.selected_master_index() {
                self.inspect_row(index);
            }
        }
    }

    unsafe fn inspect_row(&self, index: usize) {
        if !self.tree.is_visible() {
            return;
        }
        if self.deleting.get() {
            self.tree.clear("paused during cleanup");
            return;
        }
        let (name, paths, opt_in) = {
            let rows = self.rows.borrow();
            let row = &rows[index];
            let opt_in = row.scan_item.as_ref().is_some_and(|i| i.opt_in.is_some());
            (row.name.clone(), row.paths.clone(), opt_in)
        };
        let started = self
            .tree
            .request(&name, &paths, opt_in, &self.ctx, &self.queue());
        self.tree_activity
            .replace(started.then(|| format!("Directory Tree: inspecting {name}")));
        self.update_activity();
    }

    unsafe fn reset_tree(&self, hint: &str) {
        self.tree.clear(hint);
        self.tree_activity.replace(None);
        self.update_activity();
    }

    unsafe fn drain_worker_events(&self) {
        loop {
            // Take one event at a time: a handler can open a nested message loop.
            let event = self
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            match event {
                Some(event) => self.on_worker_event(event),
                None => return,
            }
        }
    }

    unsafe fn on_worker_event(&self, event: UiEvent) {
        match event {
            UiEvent::Progress {
                current,
                total,
                activity,
            } => {
                let percent = (current * 100).checked_div(total).unwrap_or(0).min(100);
                SendMessageW(self.controls().progress, PBM_SETPOS, percent, 0);
                self.set_operation(activity);
            }
            UiEvent::ScanComplete(report) => {
                self.show_scan_report(report);
                self.finish_operation();
                self.refresh_drives();
            }
            UiEvent::CleanComplete(report) => {
                let live = !report.dry_run;
                self.show_clean_report(report);
                self.finish_operation();
                if live {
                    self.refresh_drives();
                    if let Some(index) = self.selected_master_index() {
                        self.inspect_row(index);
                    }
                }
            }
            UiEvent::RadarComplete { root, report } => {
                self.show_radar_report(&root, report);
                self.finish_operation();
            }
            UiEvent::TreeReady(result) => {
                if self.tree.show(result) {
                    self.tree_activity.replace(None);
                    self.update_activity();
                }
            }
            UiEvent::Drives(drives) => {
                self.drives.replace(Some(drives));
                // More drives can need another line of gauges.
                self.layout();
            }
            UiEvent::LogLine(line) => self.log(&line),
            UiEvent::WslCleanComplete(summary) => {
                self.log(&format!(
                    "WSL cleanup complete: {} step(s) succeeded, {} failed.",
                    summary.succeeded, summary.failed
                ));
                self.finish_operation();
            }
            UiEvent::WslShrinkComplete { disk, result } => {
                self.show_shrink_result(&disk, result);
                self.finish_operation();
                self.refresh_drives();
            }
            UiEvent::Error(err) => {
                self.log(&format!("Error: {err}"));
                self.finish_operation();
            }
        }
    }

    unsafe fn start_scan(&self) {
        if self.busy.get() {
            return;
        }
        if !self.reload_ignore_list() {
            return;
        }
        let engine = self.enumeration_engine;
        self.begin_operation(format!("Scanning [{engine}]: loading rules"), 0);
        self.log("Starting read-only scan...");

        let ctx = self.ctx.clone();
        let exe_dir = self.exe_dir.clone();
        let state_dir = self.state_dir.clone();
        let ignore_list = self.ignore_list.borrow().clone();
        let project_folders = self.project_folders.borrow().clone();
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let mut rules = match load_rules_layered_all(exe_dir.as_deref(), &state_dir) {
                Ok(rules) => rules,
                Err(e) => return queue.push(UiEvent::Error(format!("Failed to load rules: {e}"))),
            };
            add_project_folders(&mut rules, &project_folders);
            let report = scan_all_with(
                &ctx,
                &rules,
                &ignore_list,
                &cancel,
                |current, total, name| {
                    queue.push(UiEvent::Progress {
                        current,
                        total,
                        activity: format!("Scanning [{engine}]: {current}/{total} — {name}"),
                    });
                },
            );
            queue.push(UiEvent::ScanComplete(report));
        });
    }

    unsafe fn show_scan_report(&self, report: ScanReport) {
        if report.canceled {
            self.log("Scan stopped. The previous results are unchanged.");
            return;
        }
        for warning in &report.warnings {
            self.log(&format!("WARNING: {warning}"));
        }
        let mut rows = Vec::new();
        // (count, bytes) of the cleanable rows per tier.
        let (mut tier1, mut tier2) = ((0usize, 0u64), (0usize, 0u64));

        for item in report.items {
            // Individual .vhdx files are added below as read-only rows.
            if item.resolver == ResolverKind::WslReport
                || (item.bytes == 0 && item.paths.is_empty())
            {
                continue;
            }
            if !item.read_only {
                let tier = if item.tier == 1 {
                    &mut tier1
                } else {
                    &mut tier2
                };
                tier.0 += 1;
                tier.1 = tier.1.saturating_add(item.bytes);
            }
            rows.push(UiRow {
                uid: self.take_uid(),
                checked: item.checked_default && !item.read_only,
                rule_id: item.rule_id.clone(),
                name: item.name.clone(),
                tier_label: format!("T{}", item.tier),
                tier: item.tier,
                category: item.category.clone(),
                bytes: item.bytes,
                files: item.files,
                status: if item.notes.is_empty() {
                    item.status.clone()
                } else {
                    format!("{} — {}", item.status, item.notes)
                },
                paths: item.paths.clone(),
                drive_bytes: drive_split(&item.paths, &item.path_bytes),
                requires_admin: item.requires_admin,
                read_only: item.read_only,
                is_radar: false,
                empty: item.bytes == 0 && item.files == 0,
                scan_item: Some(item),
            });
        }
        for disk in &report.wsl_reports {
            let file_name = disk.path.file_name().unwrap_or(disk.path.as_os_str());
            rows.push(self.read_only_row(
                "WSL",
                format!("[WSL] {}", file_name.to_string_lossy()),
                disk.path.clone(),
                disk.bytes,
                1,
                "Read-only (never deletable)",
            ));
        }

        self.log(&format!(
            "Scan complete in {:.2}s: {} Tier 1 item(s) ({}), {} Tier 2 item(s) ({}).",
            report.elapsed_ms as f64 / 1000.0,
            tier1.0,
            format_bytes(tier1.1),
            tier2.0,
            format_bytes(tier2.1)
        ));
        for disk in &report.wsl_reports {
            self.log(&format!(
                "WSL VHDX (read-only): {} = {}",
                disk.path.display(),
                format_bytes(disk.bytes)
            ));
        }

        let empty = rows.iter().filter(|r| r.empty).count();
        if empty > 0 && !self.filter.borrow().show_empty {
            self.log(&format!(
                "{empty} empty item(s) are hidden. Use View > Show Empty Items to see them."
            ));
        }
        self.rows.replace(rows);
        self.covered_paths.replace(report.covered_paths);
        self.wsl_reports.replace(report.wsl_reports);
        self.rebuild_list(None);
        self.reset_tree("select a row to see its folders");
    }

    fn read_only_row(
        &self,
        kind: &str,
        name: String,
        path: PathBuf,
        bytes: u64,
        files: u64,
        status: &str,
    ) -> UiRow {
        UiRow {
            uid: self.take_uid(),
            checked: false,
            rule_id: format!("__{}__", kind.to_lowercase()),
            name,
            tier_label: kind.to_string(),
            tier: 2,
            category: kind.to_string(),
            bytes,
            files,
            status: status.to_string(),
            paths: vec![path],
            drive_bytes: Vec::new(),
            requires_admin: false,
            read_only: true,
            is_radar: kind == "Radar",
            empty: false,
            scan_item: None,
        }
    }

    unsafe fn start_radar(&self) {
        if self.busy.get() {
            return;
        }
        let raw_root = window_text(self.controls().cmb_radar);
        let trimmed = raw_root.trim();
        let root = canonicalize_drive_root(Path::new(trimmed));
        if trimmed.is_empty() || !root.is_dir() {
            self.log(&format!(
                "Radar Root is not an existing directory: \"{}\"",
                root.display()
            ));
            return;
        }

        if !self.reload_ignore_list() {
            return;
        }
        // The engine tries the MFT only when elevated and falls back without a notification.
        let engine = if self.ctx.is_elevated {
            "MFT Fast-Path / Win32 Parallel"
        } else {
            "Win32 Parallel"
        };
        self.begin_operation(format!("Radar [{engine}]: {} ...", root.display()), 50);
        self.log(&format!(
            "Running read-only Large Folder Radar (> {}) on {} (30s cap)...",
            format_bytes(DEFAULT_RADAR_THRESHOLD_BYTES),
            root.display()
        ));

        let ctx = self.ctx.clone();
        let mut covered = self.covered_paths.borrow().clone();
        covered.extend(self.ignore_list.borrow().iter().cloned());
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let report = scan_large_folder_radar_ex(
                std::slice::from_ref(&root),
                DEFAULT_RADAR_THRESHOLD_BYTES,
                Duration::from_secs(30),
                &covered,
                &HardBlocklist::from_context(&ctx),
                ctx.is_elevated,
                Some(&cancel),
            );
            queue.push(UiEvent::RadarComplete { root, report });
        });
    }

    unsafe fn show_radar_report(&self, root: &Path, report: RadarReport) {
        self.log(&format!(
            "Radar complete [{}] for {} in {:.2}s (timed_out={}): {} folder(s) >= {} outside the known rules.",
            if report.used_mft {
                "MFT Fast-Path"
            } else {
                "Win32 Parallel"
            },
            root.display(),
            report.elapsed_ms as f64 / 1000.0,
            report.timed_out,
            report.entries.len(),
            format_bytes(report.threshold_bytes)
        ));
        let found: Vec<UiRow> = report
            .entries
            .into_iter()
            .map(|e| {
                self.read_only_row(
                    "Radar",
                    format!("[Radar] {}", e.path.display()),
                    e.path,
                    e.bytes,
                    e.files,
                    if e.protected {
                        "Protected, read-only (double-click to open)"
                    } else {
                        "Read-only (double-click to open)"
                    },
                )
            })
            .collect();

        let selected = self.selected_uid();
        {
            let mut rows = self.rows.borrow_mut();
            rows.retain(|r| !r.is_radar);
            rows.extend(found);
        }
        self.rebuild_list(selected);
    }

    unsafe fn is_dry_run(&self) -> bool {
        SendMessageW(self.controls().chk_dry_run, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT
    }

    unsafe fn start_clean(&self) {
        if self.busy.get() {
            return;
        }
        let hwnd = self.hwnd.get();
        // Checked rows hidden by the filter are included; the confirmation says so.
        let mut items: Vec<ScanItem> = self
            .rows
            .borrow()
            .iter()
            .filter(|r| r.checked && !r.read_only)
            .filter_map(|r| {
                let mut item = r.scan_item.clone()?;
                item.bytes = r.bytes;
                Some(item)
            })
            .collect();
        if items.is_empty() {
            message_box(
                hwnd,
                "No cleanable items are checked.\n\nRun [Scan] first and check one or more items.",
                "Nothing Selected",
                MB_OK | MB_ICONINFORMATION,
            );
            return;
        }

        // The scan can be old, so apply the current processes and ignore list.
        let running = list_running_processes();
        for item in &mut items {
            item.running_processes = running_hits(&item.process_check, &running);
            apply_ignore_list(item, &self.ignore_list.borrow());
        }

        let dry_run = self.is_dry_run();
        if !dry_run {
            if !self.confirm_admin_items(&mut items) {
                return;
            }
            let remaining_ids: HashSet<&str> = items.iter().map(|i| i.rule_id.as_str()).collect();
            let shown_remaining = {
                let rows = self.rows.borrow();
                self.visible_indices
                    .borrow()
                    .iter()
                    .filter(|&&i| {
                        rows[i].checked && remaining_ids.contains(rows[i].rule_id.as_str())
                    })
                    .count()
            };
            let hidden = items.len().saturating_sub(shown_remaining);
            if !self.confirm_delete(&items, hidden) || !self.confirm_personal_data(&items) {
                return;
            }
            // Confirmations pump messages, so verify no other operation started meanwhile.
            if self.busy.get() {
                return;
            }
        }

        let verb = if dry_run { "Previewing" } else { "Cleaning" };
        self.deleting.set(!dry_run);
        if !dry_run {
            self.reset_tree("paused during cleanup");
        }
        self.begin_operation(format!("{verb}: preparing"), 0);
        self.log(if dry_run {
            "Starting Dry Run preview (no files will be deleted)..."
        } else {
            "Starting cleanup..."
        });

        let ctx = self.ctx.clone();
        let state_dir = self.state_dir.clone();
        let engine = self.enumeration_engine;
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let ids: HashSet<String> = items.iter().map(|i| i.rule_id.clone()).collect();
            let report = clean_selected_with(
                &ctx,
                &items,
                &ids,
                dry_run,
                false,
                &Win32ServiceController,
                Some(&state_dir),
                &cancel,
                |current, total, name| {
                    let services = items
                        .get(current)
                        .filter(|i| !dry_run && !i.service_hook.is_empty())
                        .map(|i| format!(" (ServiceGuard: {})", i.service_hook.join(", ")))
                        .unwrap_or_default();
                    let path = if dry_run {
                        engine
                    } else {
                        "FileDispositionInfoEx"
                    };
                    queue.push(UiEvent::Progress {
                        current,
                        total,
                        activity: format!(
                            "{verb} [{path}]: {}/{total} — {name}{services}",
                            current + 1
                        ),
                    });
                },
            );
            queue.push(UiEvent::CleanComplete(report));
        });
    }

    /// Offers to skip admin-only items in a standard session. Returns `false` to stop.
    unsafe fn confirm_admin_items(&self, items: &mut Vec<ScanItem>) -> bool {
        if self.ctx.is_elevated {
            return true;
        }
        let names: Vec<&str> = items
            .iter()
            .filter(|i| i.requires_admin)
            .map(|i| i.name.as_str())
            .collect();
        if names.is_empty() {
            return true;
        }
        let prompt = format!(
            "{} selected item(s) require Administrator privileges:\n\n- {}\n\nClick [Yes] to skip them and continue with non-admin items, or [No] to cancel (then click [Restart as Admin]).",
            names.len(),
            names.join("\n- ")
        );
        if message_box(
            self.hwnd.get(),
            &prompt,
            "Administrator Privileges Required",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) != IDYES
        {
            self.log("Clean canceled. Click [Restart as Admin] to include admin-only items.");
            return false;
        }
        items.retain(|i| !i.requires_admin);
        if items.is_empty() {
            self.log("No non-admin items remain to clean.");
        }
        !items.is_empty()
    }

    unsafe fn confirm_delete(&self, items: &[ScanItem], hidden: usize) -> bool {
        let twice: u64 = counted_twice(items.iter()).iter().map(|t| t.1).sum();
        let total_bytes = items
            .iter()
            .map(|i| i.bytes)
            .sum::<u64>()
            .saturating_sub(twice);
        let mut processes: Vec<&str> = Vec::new();
        for name in items.iter().flat_map(|i| &i.running_processes) {
            if !processes.contains(&name.as_str()) {
                processes.push(name);
            }
        }
        let mut prompt = format!(
            "Permanently delete {} selected item(s) (est. {})?\n\nThis BYPASSES the Recycle Bin and cannot be undone.",
            items.len(),
            format_bytes(total_bytes)
        );
        if hidden > 0 {
            prompt.push_str(&format!(
                "\n\nNOTE — {hidden} checked item(s) are hidden by the current filter and are included."
            ));
        }
        if !processes.is_empty() {
            prompt.push_str(&format!(
                "\n\nWARNING — Running process(es) detected: {}\nLocked files will be skipped automatically.",
                processes.join(", ")
            ));
        }
        let confirmed = message_box(
            self.hwnd.get(),
            &prompt,
            "Confirm Permanent Deletion",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES;
        if !confirmed {
            self.log("Clean canceled by user.");
        }
        confirmed
    }

    /// Separate confirmation for opt-in items, because their data cannot be rebuilt.
    unsafe fn confirm_personal_data(&self, items: &[ScanItem]) -> bool {
        let Some(warning) = personal_data_warning(items) else {
            return true;
        };
        for item in items.iter().filter(|i| i.opt_in.is_some()) {
            self.log(&format!(
                "Personal data selected: {} [{}]",
                item.name,
                item.opt_in_labels.join("; ")
            ));
        }
        let confirmed = message_box(
            self.hwnd.get(),
            &warning,
            "Data Loss Warning - Personal Data",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES;
        if !confirmed {
            self.log("Clean canceled. Nothing was deleted.");
        }
        confirmed
    }

    unsafe fn show_clean_report(&self, report: CleanupReport) {
        self.log(&format!(
            "{} {}: {} ({} files, {} dirs, {} locked, {} blocked).",
            if report.dry_run {
                "Dry Run preview"
            } else {
                "Cleanup"
            },
            if report.canceled {
                "stopped"
            } else {
                "complete"
            },
            format_bytes(report.total_bytes_freed),
            report.total_files_deleted,
            report.total_dirs_deleted,
            report.total_skipped_locked,
            report.total_skipped_blocked
        ));
        for delta in &report.drive_deltas {
            self.log(&format!(
                "  {} free space: {} -> {}",
                delta.root,
                format_bytes(delta.free_before),
                format_bytes(delta.free_after)
            ));
        }

        let selected = self.selected_uid();
        {
            let mut rows = self.rows.borrow_mut();
            for result in &report.results {
                let Some(row) = rows.iter_mut().find(|r| r.rule_id == result.rule_id) else {
                    continue;
                };
                row.status = format!(
                    "{} {} ({} locked, {} blocked)",
                    if report.dry_run {
                        "Dry Run: would free"
                    } else {
                        "Freed"
                    },
                    format_bytes(result.bytes_freed),
                    result.skipped_locked,
                    result.skipped_blocked
                );
                if !report.dry_run {
                    row.set_bytes(row.bytes.saturating_sub(result.bytes_freed));
                    row.files = row.files.saturating_sub(result.files_deleted);
                }
            }
        }
        for result in report.results.iter().filter(|r| !r.errors.is_empty()) {
            let samples: Vec<&str> = result.errors.iter().take(3).map(String::as_str).collect();
            self.log(&format!(
                "  [{}] {} error sample(s): {}",
                result.rule_id,
                result.errors.len(),
                samples.join(" | ")
            ));
        }
        if report.log_json_path.is_none() {
            self.log("WARNING: the cleanup log could not be saved.");
        }
        if let Some(path) = &report.log_json_path {
            self.log(&format!("Saved JSON log: {}", path.display()));
        }
        if let Some(path) = &report.log_txt_path {
            self.log(&format!("Saved TXT log: {}", path.display()));
        }
        self.rebuild_list(selected);
    }

    unsafe fn start_wsl_cleanup(&self) {
        if self.busy.get() {
            return;
        }
        let hwnd = self.hwnd.get();
        let question = MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2;
        let dry_run = self.is_dry_run();
        let mode_note = if dry_run {
            "Mode: DRY RUN (Preview) is checked — commands will only be printed to the log and wsl.exe will NOT be executed."
        } else {
            "Mode: Live execution via wsl.exe (streaming output into the log)."
        };
        let prompt = format!(
            "Run opt-in WSL user-cache cleanup?\n\n\
             User-cache commands:\n\
             - npm cache clean --force\n\
             - rm -rf ~/.npm/_cacache ~/.npm/_npx ~/.cache/uv ~/.cache/t3code ~/.t3/userdata/logs/*\n\n\
             Safety guarantee:\n\
             .vhdx virtual disks, ~/.claude/projects, ~/.codex/sessions, and tesis are NEVER touched.\n\n\
             {mode_note}"
        );
        if message_box(hwnd, &prompt, "Opt-In WSL Cache Cleanup", question) != IDYES {
            self.log("WSL cleanup canceled by user.");
            return;
        }
        let clean_root_maintenance = message_box(
            hwnd,
            "Also include optional WSL root maintenance?\n\n\
             Command:\n\
             wsl -u root -- journalctl --vacuum-size=50M && apt-get clean\n\n\
             Click [No] to run user-cache cleanup only.",
            "Optional WSL Root Maintenance",
            question,
        ) == IDYES;
        // The confirmations pump messages, so another operation could have started.
        if self.busy.get() {
            return;
        }

        let options = WslCleanupOptions {
            distro: None,
            clean_user_caches: true,
            clean_root_maintenance,
        };
        if dry_run {
            let steps = build_wsl_commands(&options);
            self.log(&format!(
                "[DRY RUN] Previewing {} allowlisted WSL command step(s) (wsl.exe was NOT executed):",
                steps.len()
            ));
            for step in steps {
                let user = if step.as_root { " -u root" } else { "" };
                self.log(&format!(
                    "  [DRY RUN] {} -> wsl.exe{user} -- sh -lc \"{}\"",
                    step.label, step.command
                ));
            }
            return;
        }

        self.begin_operation(
            "WSL [wsl.exe]: running opt-in cache cleanup".to_string(),
            20,
        );
        // A command that already runs inside WSL cannot be stopped safely.
        self.enable_cancel(false);
        self.log(&format!(
            "Starting opt-in WSL cleanup (user_caches=true, root_maintenance={clean_root_maintenance})..."
        ));
        let queue = self.queue();
        thread::spawn(move || {
            let summary = execute_wsl_cleanup(&RealWslExecutor, &options, |line| {
                queue.push(UiEvent::LogLine(format!("[WSL] {line}")));
            });
            queue.push(UiEvent::WslCleanComplete(summary));
        });
    }

    unsafe fn start_wsl_shrink(&self, distro: WslDistro) {
        if self.busy.get() {
            return;
        }
        if self.is_dry_run() {
            self.log(&format!(
                "[DRY RUN] Shrink {} (nothing was run or changed):",
                distro.disk.display()
            ));
            self.log(&format!(
                "  [DRY RUN] wsl.exe -d {} -u root -- sh -lc \"{}\"",
                distro.name,
                trim_step().command
            ));
            self.log("  [DRY RUN] wsl.exe --shutdown");
            self.log("  [DRY RUN] Compact the disk file. Clear [Dry Run (Preview)] to do it.");
            return;
        }
        self.begin_operation(format!("Shrinking the disk of {}", distro.name), 0);
        self.deleting.set(true);
        self.log(&format!("Shrinking {}...", distro.disk.display()));
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let mut shown = None;
            let result = shrink_wsl_disk(
                &RealWslExecutor,
                &distro,
                &cancel,
                &mut |line| queue.push(UiEvent::LogLine(format!("[WSL] {line}"))),
                &mut |percent| {
                    if shown.replace(percent) != Some(percent) {
                        queue.push(UiEvent::Progress {
                            current: percent as usize,
                            total: 100,
                            activity: format!("Compacting the disk of {}: {percent}%", distro.name),
                        });
                    }
                },
            );
            queue.push(UiEvent::WslShrinkComplete {
                disk: distro.disk,
                result,
            });
        });
    }

    unsafe fn show_shrink_result(&self, disk: &Path, result: Result<ShrinkReport, String>) {
        let report = match result {
            Ok(report) => report,
            Err(e) => {
                self.log(&format!("The disk was not shrunk. {e}."));
                return;
            }
        };
        self.log(&format!(
            "Disk shrink {}: {} -> {} ({} returned to Windows).",
            if report.canceled {
                "stopped"
            } else {
                "complete"
            },
            format_bytes(report.before),
            format_bytes(report.after),
            format_bytes(report.before.saturating_sub(report.after))
        ));
        for known in self.wsl_reports.borrow_mut().iter_mut() {
            if known.path == disk {
                known.bytes = report.after;
            }
        }
        let selected = self.selected_uid();
        for row in self.rows.borrow_mut().iter_mut() {
            if row.tier_label == "WSL" && row.paths.first().is_some_and(|p| p == disk) {
                row.bytes = report.after;
            }
        }
        self.rebuild_list(selected);
    }

    unsafe fn ignore_row(&self, index: usize) {
        if self.busy.get() {
            return;
        }
        let (name, paths) = {
            let rows = self.rows.borrow();
            let Some(row) = rows.get(index) else {
                return;
            };
            (row.name.clone(), row.paths.clone())
        };
        if paths.is_empty() {
            self.log("Selected row has no target paths to ignore.");
            return;
        }
        let mut ignored = self.ignore_list.borrow().clone();
        ignored.extend(paths.iter().map(|p| normalize_for_match(p)));
        if let Err(e) = UserState::save_ignore_lists(&self.ignore_dirs, &ignored) {
            self.log(&format!("Failed to save ignore list: {e}"));
            return;
        }
        self.ignore_list.replace(ignored);

        let selected = self.selected_uid();
        let removed = self.rows.borrow_mut().remove(index);
        self.rebuild_list(selected);
        if selected == Some(removed.uid) {
            self.reset_tree("select a row to see its folders");
        }
        self.log(&format!(
            "Ignored \"{name}\" ({} path(s) saved to wgd-ignore.json).",
            paths.len()
        ));
    }

    unsafe fn open_row(&self, index: usize) {
        let target = self.rows.borrow()[index]
            .paths
            .iter()
            .find(|p| p.exists())
            .cloned();
        match target {
            Some(path) if path.is_file() => {
                open_folder(self.hwnd.get(), path.parent().unwrap_or(&path))
            }
            Some(path) => open_folder(self.hwnd.get(), &path),
            None => self.log("No existing target folder found for this row."),
        }
    }

    unsafe fn show_context_menu(&self, index: usize) {
        let uid = self.rows.borrow()[index].uid;
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        append_menu_item(menu, IDM_CTX_OPEN_EXPLORER, "Open in Explorer");
        append_menu_item(menu, IDM_CTX_INSPECT_TREE, "Inspect Directory Tree");
        append_menu_item(menu, IDM_CTX_COPY_PATHS, "Copy Path(s) to Clipboard");
        append_menu_item(menu, IDM_CTX_INSPECT_LOG, "Inspect Target Paths in Log");
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let is_radar = self.rows.borrow()[index].is_radar;
        if is_radar {
            append_menu_item(menu, IDM_CTX_PERSONAL_RULE, "Create Personal Rule...");
        }
        append_menu_item(menu, IDM_CTX_IGNORE, "Add to Ignore List");
        if self.busy.get() {
            EnableMenuItem(menu, IDM_CTX_PERSONAL_RULE as u32, MF_GRAYED);
            EnableMenuItem(menu, IDM_CTX_IGNORE as u32, MF_GRAYED);
        }

        let mut cursor = POINT { x: 0, y: 0 };
        GetCursorPos(&mut cursor);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            cursor.x,
            cursor.y,
            0,
            self.hwnd.get(),
            null(),
        ) as usize;
        DestroyMenu(menu);

        // The menu pumps messages, so a finished scan can have replaced the rows meanwhile.
        let index = self.rows.borrow().iter().position(|r| r.uid == uid);
        let Some(index) = index else {
            return;
        };
        match command {
            IDM_CTX_OPEN_EXPLORER => self.open_row(index),
            IDM_CTX_INSPECT_TREE => {
                self.tree.set_preference(true);
                self.layout();
                self.inspect_row(index);
            }
            IDM_CTX_COPY_PATHS => self.copy_row_paths(index),
            IDM_CTX_INSPECT_LOG => self.log_row_paths(index),
            IDM_CTX_PERSONAL_RULE => {
                let folder = self.rows.borrow()[index].paths.first().cloned();
                if let Some(folder) = folder {
                    dialogs::create_personal_rule(self, &folder);
                }
            }
            IDM_CTX_IGNORE => self.ignore_row(index),
            _ => {}
        }
    }

    fn row_paths(&self, index: usize) -> Vec<String> {
        self.rows.borrow()[index]
            .paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    unsafe fn copy_row_paths(&self, index: usize) {
        let paths = self.row_paths(index);
        if paths.is_empty() {
            self.log("No target paths to copy for this row.");
            return;
        }
        match win::copy_to_clipboard(self.hwnd.get(), &paths.join("\r\n")) {
            Ok(()) => self.log(&format!("Copied {} path(s) to clipboard.", paths.len())),
            Err(e) => self.log(&format!("Clipboard error: {e}")),
        }
    }

    unsafe fn log_row_paths(&self, index: usize) {
        const MAX_LOGGED: usize = 20;
        let name = self.rows.borrow()[index].name.clone();
        let paths = self.row_paths(index);
        self.log(&format!(
            "Target paths for \"{name}\" ({} total):",
            paths.len()
        ));
        for path in paths.iter().take(MAX_LOGGED) {
            self.log(&format!("  - {path}"));
        }
        if paths.len() > MAX_LOGGED {
            self.log(&format!(
                "  ... and {} more path(s).",
                paths.len() - MAX_LOGGED
            ));
        }
    }

    unsafe fn restart_as_admin(&self) {
        if self.ctx.is_elevated {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            self.log("Failed to resolve current executable path.");
            return;
        };
        let hwnd = self.hwnd.get();
        let verb = to_wide("runas");
        let file = to_wide(&exe.to_string_lossy());
        // A trailing backslash would escape the closing quote.
        let profile = self.ctx.user_profile.to_string_lossy();
        let parameters = to_wide(&format!(
            "--user-profile \"{}\"",
            profile.trim_end_matches('\\')
        ));

        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.hwnd = hwnd;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) != 0 {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        } else {
            let err = GetLastError();
            self.log(&format!("UAC relaunch canceled or failed (code {err})."));
        }
    }
}

unsafe extern "system" fn apply_font(hwnd: HWND, font: LPARAM) -> i32 {
    SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
    1
}

unsafe fn fill_combo<'a>(combo: HWND, items: impl Iterator<Item = &'a str>) {
    for item in items {
        let wide = to_wide(item);
        SendMessageW(combo, CB_ADDSTRING, 0, wide.as_ptr() as LPARAM);
    }
    SendMessageW(combo, CB_SETCURSEL, 0, 0);
}

unsafe fn insert_list_row(list: HWND, position: usize, row: &UiRow) {
    for column in 0..COLUMNS.len() {
        let mut text = to_wide(&row.cell_text(column));
        let mut item: LVITEMW = std::mem::zeroed();
        item.mask = LVIF_TEXT;
        item.iItem = position as i32;
        item.iSubItem = column as i32;
        item.pszText = text.as_mut_ptr();
        let ptr = &item as *const _ as LPARAM;
        if column == 0 {
            SendMessageW(list, LVM_INSERTITEMW, 0, ptr);
        } else {
            SendMessageW(list, LVM_SETITEMTEXTW, position, ptr);
        }
    }
    set_item_checked(list, position, row.checked);
}

unsafe fn set_item_state(list: HWND, position: usize, state: u32, mask: u32) {
    let mut item: LVITEMW = std::mem::zeroed();
    item.mask = LVIF_STATE;
    item.state = state;
    item.stateMask = mask;
    SendMessageW(
        list,
        LVM_SETITEMSTATE,
        position,
        &item as *const _ as LPARAM,
    );
}

unsafe fn set_item_checked(list: HWND, position: usize, checked: bool) {
    // State image 1 is the empty box and 2 is the checked box.
    let image = if checked { 2 } else { 1 };
    set_item_state(list, position, image << 12, LVIS_STATEIMAGEMASK);
}
