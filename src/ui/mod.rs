//! Main window: menu bar, layout, filterable master-row model, worker queue, and actions.

mod access;
mod custom_draw;
mod dialogs;
mod dropdown;
mod gfx;
mod map;
mod modal;
mod scroll;
mod summary;
#[cfg(test)]
mod tests;
mod theme;
mod tour;
mod tree;
mod treemap;
mod updater;
mod win;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect, UpdateWindow, HDC, HFONT};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::SystemServices::{SS_NOTIFY, SS_OWNERDRAW};
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, DRAWITEMSTRUCT, EM_REPLACESEL, EM_SCROLLCARET,
    EM_SETLIMITTEXT, EM_SETSEL, HDF_SORTDOWN, HDF_SORTUP, HDITEMW, HDI_FORMAT, HDM_GETITEMW,
    HDM_SETITEMW, ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, ICC_TREEVIEW_CLASSES,
    INITCOMMONCONTROLSEX, LVCFMT_LEFT, LVCFMT_RIGHT, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW,
    LVIF_STATE, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVIS_STATEIMAGEMASK, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETNEXTITEM, LVM_GETTOOLTIPS,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVNI_SELECTED, LVN_COLUMNCLICK, LVN_GETINFOTIPW,
    LVN_ITEMCHANGED, LVS_EX_CHECKBOXES, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_EX_INFOTIP,
    LVS_REPORT, LVS_SHOWSELALWAYS, NMCUSTOMDRAW, NMHDR, NMITEMACTIVATE, NMLISTVIEW, NMLVCUSTOMDRAW,
    NMLVGETINFOTIPW, NMTREEVIEWW, NM_CUSTOMDRAW, NM_DBLCLK, NM_RCLICK, TTM_SETMAXTIPWIDTH,
    TVN_ITEMEXPANDINGW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_CONTROL, VK_ESCAPE, VK_F1,
    VK_F5,
};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreateMenu, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, EnableMenuItem, EnumChildWindows,
    GetClientRect, GetCursorPos, GetMenu, GetMessageW, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, IsDialogMessageW, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, LoadImageW,
    MenuItemFromPoint, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, CBN_SELCHANGE, CBS_AUTOHSCROLL,
    CBS_DROPDOWN, CBS_DROPDOWNLIST, CBS_HASSTRINGS, CBS_OWNERDRAWFIXED, CB_ADDSTRING,
    CB_FINDSTRINGEXACT, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CB_SETDROPPEDWIDTH,
    CB_SETEDITSEL, CREATESTRUCTW, CW_USEDEFAULT, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL,
    ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GWL_STYLE, HICON, HMENU, HTBORDER, HTMENU, ICON_BIG,
    ICON_SMALL, IDCANCEL, IDC_ARROW, IDC_HAND, IMAGE_ICON, LR_DEFAULTCOLOR, MB_ICONWARNING, MB_OK,
    MF_CHECKED, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MINMAXINFO,
    MSG, SC_KEYMENU, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOWMAXIMIZED,
    SW_SHOWNA, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, WA_INACTIVE,
    WINDOWPLACEMENT, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLORBTN,
    WM_CTLCOLOREDIT, WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DPICHANGED, WM_DRAWITEM,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_NCACTIVATE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCLBUTTONDOWN, WM_NCPAINT, WM_NOTIFY, WM_SETCURSOR, WM_SETFONT, WM_SETICON, WM_SETREDRAW,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCOLORCHANGE, WM_SYSCOMMAND, WM_THEMECHANGED, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_GROUP, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::core::blocklist::{normalize_for_match, HardBlocklist};
use crate::core::context::UserContext;
use crate::core::diagnostics::{query_fixed_drives, DriveSpaceInfo};
use crate::core::disk_map::{measure_disk_map, radar_entries, DiskMap, LiveMap};
use crate::core::engine::{
    apply_ignore_list, clean_selected_with, counted_twice, format_bytes, running_hits,
    scan_all_with, CleanupReport, ScanItem, ScanReport,
};
use crate::core::fs_win32::{canonicalize_drive_root, read_dir_nt, strip_extended_prefix};
use crate::core::opt_in::OptInKind;
use crate::core::resolvers::{WslDiskReport, DEFAULT_RADAR_THRESHOLD_BYTES};
use crate::core::rules::{add_project_folders, load_rules_layered_all, ResolverKind};
use crate::core::system::{list_running_processes, UiSettings, UserState, Win32ServiceController};
use crate::core::update::{self, Update};
use crate::core::wsl::{
    build_wsl_commands, execute_wsl_cleanup, RealWslExecutor, WslCleanupOptions, WslCleanupSummary,
};
use crate::core::wsl_disk::{shrink_wsl_disk, trim_step, ShrinkReport, WslDistro};
use custom_draw::{icon, look, BarScale, ButtonKind, ButtonLook};
use gfx::{Align, Graphics, Rect, Scale};
use map::DiskMapView;
use modal::{Answer, Tone};
use summary::{DriveBar, Outcome, Summary, SummaryData};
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
const IDC_CMB_RADAR: usize = 1010;
const IDC_LISTVIEW: usize = 1011;
const IDC_PROGRESS: usize = 1012;
const IDC_LOG: usize = 1013;
const IDC_BLOCKLIST: usize = 1014;
const IDC_BTN_WSL: usize = 1015;
const IDC_BTN_THEME: usize = 1016;
const IDC_SUMMARY: usize = 1017;
const IDC_EDT_FILTER: usize = 1019;
const IDC_CMB_FILTER: usize = 1020;
const IDC_ACTIVITY: usize = 1021;
const IDC_TREE: usize = 1022;
const IDC_TREE_HEADER: usize = 1023;
const IDC_BTN_CANCEL: usize = 1024;
const IDC_VIEW_CLEAN: usize = 1025;
const IDC_VIEW_MAP: usize = 1026;
const IDC_BTN_SELECT: usize = 1027;
const IDC_BTN_MAP_UP: usize = 1028;
const IDC_MAP: usize = 1029;
const IDC_BTN_LOG: usize = 1030;
const IDC_BTN_UPDATE: usize = 1031;
const IDC_BTN_TUTORIAL: usize = 1032;
const IDC_ESCAPE: usize = IDCANCEL as usize;

const IDM_CTX_OPEN_EXPLORER: usize = 2001;
const IDM_CTX_COPY_PATHS: usize = 2002;
const IDM_CTX_INSPECT_LOG: usize = 2003;
const IDM_CTX_IGNORE: usize = 2004;
const IDM_CTX_INSPECT_TREE: usize = 2005;
const IDM_CTX_PERSONAL_RULE: usize = 2006;
const IDM_CTX_OPEN_LEVEL: usize = 2007;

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
const IDM_THEME_SYSTEM: usize = 2113;
const IDM_THEME_LIGHT: usize = 2114;
const IDM_THEME_DARK: usize = 2115;
const IDM_CHECK_UPDATES: usize = 2116;
const IDM_AUTO_UPDATES: usize = 2117;
const IDM_TUTORIAL: usize = 2118;

const TIMER_ANIMATION: usize = 1;
const ANIMATION_INTERVAL_MS: u32 = 10;

const MIN_WINDOW_WIDTH: i32 = 660;
const MIN_WINDOW_HEIGHT: i32 = 480;
const DEFAULT_WINDOW_WIDTH: i32 = 1180;
const DEFAULT_WINDOW_HEIGHT: i32 = 780;
/// Below this height the header shows only the drives.
const FULL_HEADER_MIN_HEIGHT: i32 = 540;
/// The Directory Inspector is shown by default from this window width.
const TREE_MIN_WINDOW_WIDTH: i32 = 980;

const COL_NAME: usize = 0;
const COL_TIER: usize = 1;
const COL_CATEGORY: usize = 2;
const COL_SIZE: usize = 3;
const COL_FILES: usize = 4;
const COL_STATUS: usize = 5;
/// Title, width at 96 DPI, and alignment. Layout stretches the last column.
const COLUMNS: [(&str, i32, i32); 6] = [
    ("Name", 280, LVCFMT_LEFT),
    ("Tier", 72, LVCFMT_LEFT),
    ("Category", 84, LVCFMT_LEFT),
    ("Size", 156, LVCFMT_RIGHT),
    ("Files", 76, LVCFMT_RIGHT),
    ("Status and notes", 180, LVCFMT_LEFT),
];
const MIN_STATUS_WIDTH: i32 = 170;
/// Columns that a narrow list hides, in this order.
const OPTIONAL_COLUMNS: [usize; 3] = [COL_FILES, COL_CATEGORY, COL_STATUS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Clean,
    Map,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Progress {
    Idle,
    /// From 0 to 1.
    Part(f32),
    /// The end is not known.
    Unknown,
}

enum UiEvent {
    Progress {
        current: usize,
        total: usize,
        activity: String,
    },
    ScanComplete(ScanReport),
    CleanComplete(CleanupReport),
    MapComplete(DiskMap),
    UpdateChecked {
        manual: bool,
        result: Result<Option<Update>, String>,
    },
    UpdateFinished(Result<(), String>),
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
        let change = bytes as f64 / self.bytes.max(1) as f64;
        let scale = |part: &mut u64| *part = (*part as f64 * change) as u64;
        self.drive_bytes.iter_mut().for_each(|(_, b)| scale(b));
        if let Some(item) = &mut self.scan_item {
            item.path_bytes.iter_mut().for_each(scale);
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
    ("Tier 1 (safe)", RowKind::Tier1),
    ("Tier 2 (review first)", RowKind::Tier2),
    ("Administrator required", RowKind::AdminRequired),
    ("Read-only and Radar", RowKind::ReadOnly),
];

#[derive(Debug, Clone, Default)]
struct RowFilter {
    /// Lowercase; matches name, category, status, rule id, and target paths.
    text: String,
    kind: RowKind,
    /// Exact name of a category.
    category: Option<String>,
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
            && self.category.as_ref().is_none_or(|c| *c == row.category)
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SelectionTotals {
    bytes: u64,
    count: usize,
    /// Checked rows that the current filter does not show.
    hidden: usize,
}

impl SelectionTotals {
    fn sentence(&self) -> String {
        let items = if self.count == 1 { "item" } else { "items" };
        let mut text = format!("{} in {} {items}", format_bytes(self.bytes), self.count);
        if self.hidden > 0 {
            text.push_str(&format!(", {} hidden by the filter", self.hidden));
        }
        text
    }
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
        "The VS Code CHAT HISTORY and workspace state of these missing projects are lost. If you only moved or renamed a project, choose Cancel:",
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

#[derive(Clone, Copy)]
struct WindowControls {
    view_clean: HWND,
    view_map: HWND,
    btn_tutorial: HWND,
    chk_dry_run: HWND,
    btn_scan: HWND,
    btn_cancel: HWND,
    btn_clean: HWND,
    summary: HWND,
    progress: HWND,
    edt_filter: HWND,
    cmb_filter: HWND,
    btn_select: HWND,
    listview: HWND,
    btn_map_up: HWND,
    cmb_radar: HWND,
    btn_radar: HWND,
    map: HWND,
    btn_log: HWND,
    activity: HWND,
    btn_update: HWND,
    btn_admin: HWND,
    blocklist: HWND,
    log: HWND,
}

/// Window procedures are re-entered while a Win32 call is active (notifications, nested message
/// loops of dialogs and menus). All mutable state is therefore behind `Cell`/`RefCell`, and no
/// mutable borrow may be held across a Win32 call.
struct WindowState {
    ctx: UserContext,
    exe_dir: Option<PathBuf>,
    state_dir: PathBuf,
    ignore_dirs: Vec<PathBuf>,
    project_folders: RefCell<Vec<PathBuf>>,
    /// Set after the user picks a theme; otherwise the system theme is used at every start.
    theme_choice: Cell<Option<bool>>,
    enumeration_engine: &'static str,
    gfx: Graphics,
    theme: Theme,
    /// Height of the area above the content, in pixels.
    header_height: Cell<i32>,
    view: Cell<View>,
    show_log: Cell<bool>,
    summary: Summary,
    map: DiskMapView,
    blocklist: OnceCell<HardBlocklist>,
    /// Category entries of the filter list, after the fixed ones.
    filter_categories: RefCell<Vec<String>>,
    has_scan: Cell<bool>,
    progress: Cell<Progress>,
    /// Visible end of the progress line. It follows `progress` smoothly.
    progress_shown: Cell<f32>,
    /// The drives before a live cleanup, until the new sizes are known.
    drives_before: RefCell<Option<Vec<DriveBar>>>,
    check_updates: Cell<bool>,
    last_update_check: Cell<u64>,
    checking_updates: Cell<bool>,
    update: RefCell<Option<Update>>,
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
    /// Open dialogs, the newest one last.
    modals: RefCell<Vec<modal::Layer>>,
    /// Menu that the tutorial explains.
    marked_menu: Cell<Option<i32>>,
    asking_to_exit: Cell<bool>,
    last_focus: Cell<HWND>,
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

/// `updated_by` is the process id of the old version after an update.
pub fn run_gui(ctx: UserContext, exe_dir: Option<PathBuf>, updated_by: Option<u32>) -> i32 {
    unsafe {
        // UI Automation and the shell dialogs need COM on this thread.
        CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        let state_dir = UserState::resolve_state_dir(exe_dir.as_deref(), &ctx);
        let settings = UserState::load_settings(&state_dir);
        let dark = settings.dark.unwrap_or_else(theme::detect_system_dark_mode);
        let state = match create_main_window(ctx, exe_dir, dark) {
            Ok(state) => state,
            Err(text) => {
                message_box(null_mut(), &text, "wgd Error", MB_OK | MB_ICONWARNING);
                return 1;
            }
        };
        let hwnd = state.hwnd.get();
        let show = if settings.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        };
        ShowWindow(hwnd, show);
        UpdateWindow(hwnd);
        if let Ok(exe) = std::env::current_exe() {
            update::confirm_started(&exe, updated_by);
        }
        if updated_by.is_some() {
            state.log(&format!("Updated to wgd {}.", env!("CARGO_PKG_VERSION")));
        }
        updater::start_daily_check(&state);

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
        dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES | ICC_STANDARD_CLASSES,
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
    map::register_class();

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
        "wgd {} - {}{}",
        env!("CARGO_PKG_VERSION"),
        ctx.profile_display_name(),
        if ctx.is_elevated {
            " (Administrator)"
        } else {
            ""
        }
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
        project_folders: RefCell::new(settings.project_folders),
        gfx: Graphics::new(),
        header_height: Cell::new(0),
        view: Cell::new(View::Clean),
        show_log: Cell::new(settings.show_log),
        summary: Summary::new(),
        map: DiskMapView::new(),
        blocklist: OnceCell::new(),
        filter_categories: RefCell::default(),
        has_scan: Cell::new(false),
        progress: Cell::new(Progress::Idle),
        progress_shown: Cell::new(0.0),
        drives_before: RefCell::default(),
        check_updates: Cell::new(settings.check_updates),
        last_update_check: Cell::new(settings.last_update_check),
        checking_updates: Cell::new(false),
        update: RefCell::default(),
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
        modals: RefCell::default(),
        marked_menu: Cell::new(None),
        asking_to_exit: Cell::new(false),
        last_focus: Cell::new(null_mut()),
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

/// Titles and items of the menu bar. Items with id 0 are separators.
const MENUS: [(&str, &[(usize, &str)]); 5] = [
    (
        "&File",
        &[
            (IDC_BTN_SCAN, "&Scan\tF5"),
            (IDC_BTN_CLEAN, "&Clean Selected..."),
            (IDC_BTN_RADAR, "Measure Disk Map (&Radar)"),
            (IDC_BTN_CANCEL, "S&top Current Operation\tEsc"),
            (0, ""),
            (IDM_IMPORT_RULES, "&Import && Audit Rule Pack..."),
            (IDM_PERSONAL_RULE, "Create &Personal Rule..."),
            (0, ""),
            (IDC_BTN_ADMIN, "Restart as &Admin"),
            (IDM_EXIT, "E&xit"),
        ],
    ),
    ("&Select", &SELECT_MENU),
    (
        "&Tools",
        &[
            (IDM_IGNORE_LIST, "&Ignore List && Overrides..."),
            (IDM_PROJECT_FOLDERS, "&Project Folders..."),
            (IDM_HISTORY, "Cleanup &History..."),
            (IDM_WSL_ASSISTANT, "Shrink &WSL Disk..."),
            (IDC_BTN_WSL, "&Opt-In WSL Cache Cleanup..."),
        ],
    ),
    (
        "&View",
        &[
            (IDC_VIEW_CLEAN, "&Clean Up\tCtrl+1"),
            (IDC_VIEW_MAP, "Disk &Map\tCtrl+2"),
            (0, ""),
            (IDM_TOGGLE_TREE, "F&older Panel"),
            (IDC_BTN_LOG, "&Log\tCtrl+L"),
            (IDM_TOGGLE_EMPTY, "Show &Empty Items"),
            (0, ""),
            (IDM_THEME_SYSTEM, "Theme of &Windows"),
            (IDM_THEME_LIGHT, "L&ight Theme"),
            (IDM_THEME_DARK, "Dar&k Theme"),
            (0, ""),
            (IDM_REFRESH_DRIVES, "&Refresh Drives"),
        ],
    ),
    (
        "&Help",
        &[
            (IDM_TUTORIAL, "&Tutorial\tF1"),
            (0, ""),
            (IDM_CHECK_UPDATES, "&Check for Updates..."),
            (IDM_AUTO_UPDATES, "Check &Automatically Each Day"),
            (0, ""),
            (IDM_AUDIT_EMBEDDED, "Audit &Embedded Rules"),
            (IDM_ABOUT, "A&bout wgd"),
        ],
    ),
];

const SELECT_MENU: [(usize, &str); 4] = [
    (IDC_BTN_SEL_T1, "All &Tier 1 Items"),
    (IDC_BTN_SEL_NONE, "&Nothing"),
    (0, ""),
    (IDC_BTN_IGNORE, "&Ignore the Current Row"),
];

/// Submenus belong to the bar, and the bar is destroyed together with its window.
unsafe fn create_menu_bar() -> HMENU {
    let bar = CreateMenu();
    for (label, items) in MENUS {
        append_submenu(bar, label, items);
    }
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
                self.place_modals();
                0
            }
            WM_DPICHANGED => {
                self.on_dpi_changed((wparam & 0xFFFF) as u32, &*(lparam as *const RECT));
                0
            }
            // Controls already send messages while the others are still being created.
            WM_COMMAND | WM_NOTIFY | WM_DRAWITEM if self.controls.get().is_none() => 0,
            // The controls behind an open dialog must not start anything.
            WM_COMMAND if self.has_modal() && wparam >> 16 == 0 => 0,
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                match (id, code) {
                    (IDC_SUMMARY, 0) => self.on_summary_click(),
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
            WM_ACTIVATE => {
                if wparam & 0xFFFF == WA_INACTIVE as WPARAM {
                    self.last_focus.set(GetFocus());
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
                let result = DefWindowProcW(hwnd, msg, wparam, lparam);
                self.restore_focus(self.last_focus.get());
                result
            }
            // While a dialog is open, the menu bar neither opens nor reacts to the pointer.
            WM_NCHITTEST if self.has_modal() => {
                match DefWindowProcW(hwnd, msg, wparam, lparam) as u32 {
                    HTMENU => HTBORDER as LRESULT,
                    other => other as i32 as LRESULT,
                }
            }
            WM_NCLBUTTONDOWN if self.has_modal() && wparam == HTBORDER as WPARAM => {
                self.on_menu_click_in_dialog(lparam);
                0
            }
            WM_SYSCOMMAND
                if self.has_modal()
                    && wparam as u32 & 0xFFF0 == SC_KEYMENU
                    && lparam != ' ' as LPARAM =>
            {
                0
            }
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
                let header = self.header_height.get();
                self.theme.erase_main(hwnd, wparam as HDC, header);
                1
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => self
                .theme
                .control_color(msg, wparam as HDC, lparam as HWND, true),
            WM_TIMER if wparam == TIMER_ANIMATION => {
                self.on_animation_timer();
                0
            }
            WM_SETCURSOR if self.is_summary(wparam as HWND) => {
                let on_category = self.category_at_cursor().is_some();
                let shape = if on_category { IDC_HAND } else { IDC_ARROW };
                SetCursor(LoadCursorW(null_mut(), shape));
                1
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE => {
                self.follow_windows_theme();
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            theme::WM_UAHDRAWMENU | theme::WM_UAHDRAWMENUITEM => {
                let (dialog, marked) = (self.has_modal(), self.marked_menu.get());
                let (theme, gfx) = (&self.theme, &self.gfx);
                if theme::paint_menu_bar(theme, gfx, hwnd, dialog, marked, msg, lparam) {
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

    fn is_summary(&self, hwnd: HWND) -> bool {
        self.controls.get().is_some_and(|c| c.summary == hwnd)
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

    unsafe fn on_menu_click_in_dialog(&self, lparam: LPARAM) {
        let (hwnd, at) = (
            self.hwnd.get(),
            POINT {
                x: i32::from(lparam as i16),
                y: i32::from((lparam >> 16) as i16),
            },
        );
        let position = MenuItemFromPoint(hwnd, GetMenu(hwnd), at);
        if let (Some(card), Ok(position)) = (self.top_card(), usize::try_from(position)) {
            SendMessageW(card, modal::WM_OUTSIDE_CLICK, position + 1, 0);
        }
    }

    unsafe fn on_close(&self) {
        let hwnd = self.hwnd.get();
        if self.asking_to_exit.get() && self.busy.get() {
            return;
        }
        // Each open dialog closes without an action. The code that opened it continues first.
        if let Some(card) = self.top_card() {
            PostMessageW(card, WM_CLOSE, 0, 0);
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
            return;
        }
        if self.busy.get() {
            let (text, accept) = if self.deleting.get() {
                (
                    "A cleanup, disk shrink, or update is running. If you stop it, wgd closes after the current step has ended and paused services run again.",
                    "Stop and exit",
                )
            } else {
                ("wgd is still working.", "Exit anyway")
            };
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            self.asking_to_exit.set(true);
            let exit = self.confirm("Exit wgd?", text, Tone::Question, accept);
            self.asking_to_exit.set(false);
            if !exit {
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

    unsafe fn current_settings(&self) -> UiSettings {
        let mut settings = UserState::load_settings(&self.state_dir);
        let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
        placement.length = size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(self.hwnd.get(), &mut placement) != 0 {
            let rc = placement.rcNormalPosition;
            let unscale = |v: i32| (v as f64 * 96.0 / self.dpi.get() as f64).round() as i32;
            settings.window_size = Some((unscale(rc.right - rc.left), unscale(rc.bottom - rc.top)));
            settings.maximized = placement.showCmd == SW_SHOWMAXIMIZED as u32;
        }
        let sort = self.sort.get();
        UiSettings {
            dark: self.theme_choice.get(),
            sort_column: sort.map(|s| s.column),
            sort_ascending: sort.is_some_and(|s| s.ascending),
            show_empty: self.filter.borrow().show_empty,
            project_folders: self.project_folders.borrow().clone(),
            show_log: self.show_log.get(),
            check_updates: self.check_updates.get(),
            last_update_check: self.last_update_check.get(),
            ..settings
        }
    }

    /// Returns `true` if the message was a keyboard shortcut.
    unsafe fn handle_shortcut(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
        if msg.wParam == VK_F1 as WPARAM {
            tour::show(self);
        } else if msg.wParam == VK_F5 as WPARAM {
            self.start_scan();
        } else if ctrl && msg.wParam == b'1' as WPARAM {
            self.show_view(View::Clean);
        } else if ctrl && msg.wParam == b'2' as WPARAM {
            self.show_view(View::Map);
        } else if ctrl && msg.wParam == b'L' as WPARAM {
            self.toggle_log(!self.show_log.get());
        } else if ctrl && msg.wParam == b'F' as WPARAM {
            self.show_view(View::Clean);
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
                let text = format!("{text}\n\nRepair or delete the file, then try again.");
                self.tell("Ignore List", &text, Tone::Warning);
                false
            }
        }
    }

    unsafe fn on_create(&self, hwnd: HWND) {
        self.hwnd.set(hwnd);
        self.dpi.set(window_dpi(hwnd));
        self.font
            .set(win::create_ui_font(self.gfx.text_family(), self.dpi.get()));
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
        self.sync_dry_run();
        self.set_busy(false);
        self.sync_map_buttons();
        self.update_totals();
        self.layout();
        self.apply_theme();
        self.sync_menu_checks();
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
        let combo_style = WS_TABSTOP | (CBS_OWNERDRAWFIXED | CBS_HASSTRINGS) as u32;
        let owner_drawn = |id: usize| make("STATIC", "", SS_OWNERDRAW, id);
        let admin_label = if self.ctx.is_elevated {
            "Administrator"
        } else {
            "Restart as Admin"
        };
        let tab = |text: &str, id: usize, style: u32| {
            make("BUTTON", text, BS_AUTORADIOBUTTON as u32 | style, id)
        };

        let view_clean = tab("Clean up", IDC_VIEW_CLEAN, WS_GROUP | WS_TABSTOP);
        let view_map = tab("Disk map", IDC_VIEW_MAP, 0);
        let btn_tutorial = make(
            "BUTTON",
            "Tutorial",
            WS_GROUP | WS_TABSTOP,
            IDC_BTN_TUTORIAL,
        );
        let chk_dry_run = make(
            "BUTTON",
            "Dry run",
            WS_GROUP | WS_TABSTOP | BS_AUTOCHECKBOX as u32,
            IDC_CHK_DRY_RUN,
        );
        let btn_scan = push("Scan", IDC_BTN_SCAN);
        let btn_cancel = push("Stop", IDC_BTN_CANCEL);
        let btn_clean = push("", IDC_BTN_CLEAN);
        let summary = make("STATIC", "", SS_OWNERDRAW | SS_NOTIFY, IDC_SUMMARY);
        let progress = owner_drawn(IDC_PROGRESS);
        // The name of an EDIT or COMBOBOX control is the text of the STATIC control before it.
        create_name(hwnd, "Filter");
        let edt_filter = make(
            "EDIT",
            "",
            WS_TABSTOP | ES_AUTOHSCROLL as u32,
            IDC_EDT_FILTER,
        );
        create_name(hwnd, "Type or category");
        let cmb_filter = make(
            "COMBOBOX",
            "",
            combo_style | CBS_DROPDOWNLIST as u32,
            IDC_CMB_FILTER,
        );
        let btn_select = push("Select", IDC_BTN_SELECT);
        let listview = make(
            "SysListView32",
            "Items to clean",
            WS_TABSTOP | LVS_REPORT | LVS_SHOWSELALWAYS,
            IDC_LISTVIEW,
        );
        self.tree.create(hwnd, self.font.get());
        let btn_map_up = push("Up", IDC_BTN_MAP_UP);
        create_name(hwnd, "Drive or folder to measure");
        let cmb_radar = make(
            "COMBOBOX",
            "",
            combo_style | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32,
            IDC_CMB_RADAR,
        );
        let btn_radar = push("Measure", IDC_BTN_RADAR);
        let map = make(map::MAP_CLASS, "Disk Map", WS_TABSTOP, IDC_MAP);
        self.map.set_window(map);
        let btn_log = push("Log", IDC_BTN_LOG);
        let activity = owner_drawn(IDC_ACTIVITY);
        let btn_update = push("", IDC_BTN_UPDATE);
        ShowWindow(btn_update, SW_HIDE);
        let btn_admin = push(admin_label, IDC_BTN_ADMIN);
        let blocklist = owner_drawn(IDC_BLOCKLIST);
        set_text(blocklist, "Hard Blocklist active");
        let log = make(
            "EDIT",
            "",
            WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            IDC_LOG,
        );

        WindowControls {
            view_clean,
            view_map,
            btn_tutorial,
            chk_dry_run,
            btn_scan,
            btn_cancel,
            btn_clean,
            summary,
            progress,
            edt_filter,
            cmb_filter,
            btn_select,
            listview,
            btn_map_up,
            cmb_radar,
            btn_radar,
            map,
            btn_log,
            activity,
            btn_update,
            btn_admin,
            blocklist,
            log,
        }
    }

    unsafe fn init_controls(&self) {
        let c = self.controls();
        // Dry Run is checked by default for safety.
        SendMessageW(c.chk_dry_run, BM_SETCHECK, BST_CHECKED as WPARAM, 0);
        SendMessageW(c.view_clean, BM_SETCHECK, BST_CHECKED as WPARAM, 0);
        if self.ctx.is_elevated {
            EnableWindow(c.btn_admin, 0);
        }

        let roots = [
            self.ctx.user_profile.to_string_lossy().into_owned(),
            r"C:\".to_string(),
        ];
        fill_combo(c.cmb_radar, roots.iter().map(String::as_str));
        self.fill_filter_list();
        let style = custom_draw::HeaderStyle {
            gfx: &self.gfx,
            theme: &self.theme,
        };
        custom_draw::install_filter_style(c.edt_filter, style);
        for combo in [c.cmb_filter, c.cmb_radar] {
            dropdown::install(combo, style);
        }
        for control in [c.listview, self.tree.tree(), c.log] {
            scroll::install(control, style, |palette| palette.surface);
        }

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
        custom_draw::install_row_images(c.listview, self.dpi.get());
        custom_draw::install_header_style(c.listview, style);
        // The default limit of 32 KB also applies to appended log lines.
        SendMessageW(c.log, EM_SETLIMITTEXT, 0x7FFF_FFFE, 0);
    }

    /// Fixed kinds first, then the categories of the last scan. Keeps the current choice.
    unsafe fn fill_filter_list(&self) {
        let combo = self.controls().cmb_filter;
        let current = self.filter.borrow().category.clone();
        let index = SendMessageW(combo, CB_GETCURSEL, 0, 0).max(0) as usize;
        let mut categories: Vec<String> = {
            let rows = self.rows.borrow();
            let names: HashSet<&String> = rows.iter().map(|r| &r.category).collect();
            names.into_iter().cloned().collect()
        };
        categories.sort();
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
        let labels: Vec<String> = ROW_KINDS
            .iter()
            .map(|(label, _)| label.to_string())
            .chain(categories.iter().map(|c| format!("Category: {c}")))
            .collect();
        fill_combo(combo, labels.iter().map(String::as_str));
        let choice = match &current {
            None => index.min(ROW_KINDS.len() - 1),
            Some(name) => categories
                .iter()
                .position(|c| c == name)
                .map_or(0, |i| i + ROW_KINDS.len()),
        };
        SendMessageW(combo, CB_SETCURSEL, choice, 0);
        self.filter_categories.replace(categories);
        if choice == 0 && current.is_some() {
            self.filter.borrow_mut().category = None;
        }
    }

    unsafe fn sync_menu_checks(&self) {
        let theme = self.theme_choice.get();
        let checks = [
            (IDM_TOGGLE_EMPTY, self.filter.borrow().show_empty),
            (IDM_TOGGLE_TREE, self.tree.is_wanted()),
            (IDC_BTN_LOG, self.show_log.get()),
            (IDC_VIEW_CLEAN, self.view.get() == View::Clean),
            (IDC_VIEW_MAP, self.view.get() == View::Map),
            (IDM_THEME_SYSTEM, theme.is_none()),
            (IDM_THEME_LIGHT, theme == Some(false)),
            (IDM_THEME_DARK, theme == Some(true)),
            (IDM_AUTO_UPDATES, self.check_updates.get()),
        ];
        let menu = GetMenu(self.hwnd.get());
        for (id, on) in checks {
            let check = if on { MF_CHECKED } else { MF_UNCHECKED };
            CheckMenuItem(menu, id as u32, check);
        }
    }

    unsafe fn toggle_empty_rows(&self) {
        let show = !self.filter.borrow().show_empty;
        self.filter.borrow_mut().show_empty = show;
        self.sync_menu_checks();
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
            "The Hard Blocklist is active. Dry run is on by default. Nothing is deleted automatically.",
        );
        self.log(&format!(
            "State dir: {} ({} ignored path(s) loaded). Click [Scan] to see what can be cleaned.",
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
        let old_font = self
            .font
            .replace(win::create_ui_font(self.gfx.text_family(), dpi));
        self.dpi.set(dpi);
        let hwnd = self.hwnd.get();
        EnumChildWindows(hwnd, Some(apply_font), self.font.get() as LPARAM);
        DeleteObject(old_font);
        custom_draw::install_row_images(self.controls().listview, dpi);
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
        let (margin, gap) = (px(16), px(8));
        let inner_w = (width - 2 * margin).max(px(100));

        let top = px(4);
        let bar_h = px(32);
        let mut x = margin - px(8);
        for (control, w) in [(c.view_clean, 86), (c.view_map, 82), (c.btn_tutorial, 86)] {
            place(control, x, top, px(w), bar_h);
            x += px(w);
        }
        let clean_w = px(148);
        let scan_w = px(92);
        let dry_w = px(104);
        let clean_x = width - margin - clean_w;
        let scan_x = clean_x - gap - scan_w;
        place(c.btn_clean, clean_x, top, clean_w, bar_h);
        place(c.btn_scan, scan_x, top, scan_w, bar_h);
        place(c.btn_cancel, scan_x, top, scan_w, bar_h);
        let dry_x = (scan_x - gap - dry_w).max(x);
        place(c.chk_dry_run, dry_x, top, dry_w, bar_h);

        let summary_y = top + bar_h + px(12);
        let summary_h =
            self.summary
                .height(inner_w as f32, self.has_small_header(), Scale::of(dpi)) as i32;
        place(c.summary, margin, summary_y, inner_w, summary_h);
        custom_draw::redraw(c.summary);
        let header_h = summary_y + summary_h + px(12);
        if self.header_height.replace(header_h) != header_h {
            let direct2d = self.gfx.has_direct2d();
            self.theme
                .apply_backdrop(self.hwnd.get(), header_h, direct2d);
            InvalidateRect(self.hwnd.get(), null(), 1);
        }
        place(c.progress, 0, header_h, width, px(3));

        let row_h = px(28);
        let tools_y = header_h + px(3) + gap;
        let content_y = tools_y + row_h + gap;
        let status_h = px(30);
        let log_h = if self.show_log.get() {
            px(116).min((height - content_y - status_h) / 2).max(0)
        } else {
            0
        };
        ShowWindow(c.log, if log_h > 0 { SW_SHOWNA } else { SW_HIDE });
        place(c.log, margin, height - log_h - px(6), inner_w, log_h);
        let status_y = height - log_h - status_h - px(6);
        let content_h = (status_y - px(4) - content_y).max(px(40));

        self.layout_status(&c, status_y, status_h, inner_w);
        let clean_view = self.view.get() == View::Clean;
        let show = |visible: bool| if visible { SW_SHOWNA } else { SW_HIDE };
        for control in [c.edt_filter, c.cmb_filter, c.btn_select, c.listview] {
            ShowWindow(control, show(clean_view));
        }
        for control in [c.btn_map_up, c.cmb_radar, c.btn_radar, c.map] {
            ShowWindow(control, show(!clean_view));
        }

        let mut window_rc: RECT = std::mem::zeroed();
        GetWindowRect(self.hwnd.get(), &mut window_rc);
        let wide_window = window_rc.right - window_rc.left >= px(TREE_MIN_WINDOW_WIDTH);
        let show_tree = self.tree.update_visibility(wide_window, clean_view);
        if !clean_view {
            let up_w = px(68);
            let measure_w = px(104);
            place(c.btn_map_up, margin, tools_y, up_w, row_h);
            let combo_x = margin + up_w + gap;
            let combo_w = (inner_w - up_w - measure_w - 2 * gap).clamp(px(120), px(460));
            dropdown::place_combo(c.cmb_radar, combo_x, tools_y, combo_w, row_h);
            // Resizing an editable combo box selects its whole text.
            SendMessageW(c.cmb_radar, CB_SETEDITSEL, 0, 0);
            let measure_x = combo_x + combo_w + gap;
            place(c.btn_radar, measure_x, tools_y, measure_w, row_h);
            place(c.map, margin, content_y - px(4), inner_w, content_h + px(4));
            return;
        }

        let tree_w = if show_tree {
            (inner_w * 28 / 100).max(px(250))
        } else {
            0
        };
        let tree_gap = px(16);
        let list_w = if show_tree {
            inner_w - tree_w - tree_gap
        } else {
            inner_w
        };
        let tree_x = margin + list_w + tree_gap;
        let select_w = px(96);
        let filter_w = (list_w - select_w - 2 * gap).max(0);
        let kind_w = px(170).min(filter_w / 2);
        let edit_w = (filter_w - kind_w).min(px(360));
        place(c.edt_filter, margin, tools_y, edit_w, row_h);
        let kind_x = margin + edit_w + gap;
        dropdown::place_combo(c.cmb_filter, kind_x, tools_y, kind_w, row_h);
        SendMessageW(c.cmb_filter, CB_SETDROPPEDWIDTH, px(240) as WPARAM, 0);
        let select_x = margin + list_w - select_w;
        place(c.btn_select, select_x, tools_y, select_w, row_h);
        place(c.listview, margin, content_y, list_w, content_h);
        place(self.tree.header(), tree_x, tools_y, tree_w, row_h);
        place(self.tree.tree(), tree_x, content_y, tree_w, content_h);
        self.layout_columns(list_w);
    }

    /// A narrow list hides the less important columns, so that names and sizes stay readable.
    unsafe fn layout_columns(&self, list_w: i32) {
        let px = |v: i32| scale(v, self.dpi.get());
        let mut widths = COLUMNS.map(|(_, w, _)| px(w));
        let available = list_w - px(20);
        widths[COL_STATUS] = px(MIN_STATUS_WIDTH);
        for column in OPTIONAL_COLUMNS {
            if widths.iter().sum::<i32>() > available {
                widths[column] = 0;
            }
        }
        let used: i32 = widths.iter().sum();
        let stretched = if widths[COL_STATUS] > 0 {
            COL_STATUS
        } else {
            COL_NAME
        };
        widths[stretched] = (widths[stretched] + available - used).max(px(90));
        for (column, w) in widths.into_iter().enumerate() {
            let list = self.controls().listview;
            SendMessageW(list, LVM_SETCOLUMNWIDTH, column, w as LPARAM);
        }
    }

    unsafe fn layout_status(&self, c: &WindowControls, y: i32, h: i32, inner_w: i32) {
        let px = |v: i32| scale(v, self.dpi.get());
        let (margin, gap) = (px(16), px(8));
        let log_w = px(72);
        place(c.btn_log, margin - px(8), y, log_w, h);
        let mut right = margin + inner_w;
        let shield_w = if inner_w >= px(860) { px(150) } else { 0 };
        right -= shield_w;
        place(c.blocklist, right, y, shield_w, h);
        let admin_w = px(150);
        right -= admin_w + if shield_w > 0 { gap } else { 0 };
        place(c.btn_admin, right, y, admin_w, h);
        if self.update_notice_visible() {
            let update_w = px(150);
            right -= update_w + gap;
            place(c.btn_update, right, y, update_w, h);
        }
        let x = margin + log_w;
        place(c.activity, x, y, (right - gap - x).max(0), h);
        custom_draw::redraw(c.activity);
    }

    unsafe fn update_notice_visible(&self) -> bool {
        let style = GetWindowLongPtrW(self.controls().btn_update, GWL_STYLE) as u32;
        style & WS_VISIBLE != 0
    }

    unsafe fn show_update_notice(&self) {
        let Some(version) = self.update.borrow().as_ref().map(|u| u.version) else {
            return;
        };
        let button = self.controls().btn_update;
        set_text(button, &format!("Update to {version}"));
        ShowWindow(button, SW_SHOWNA);
        self.layout();
    }

    fn has_small_header(&self) -> bool {
        let mut client: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetClientRect(self.hwnd.get(), &mut client);
        }
        self.view.get() == View::Map
            || client.bottom < scale(FULL_HEADER_MIN_HEIGHT, self.dpi.get())
    }

    unsafe fn show_view(&self, view: View) {
        let c = self.controls();
        if self.view.replace(view) != view {
            let check = |on: bool| if on { BST_CHECKED as WPARAM } else { 0 };
            SendMessageW(c.view_clean, BM_SETCHECK, check(view == View::Clean), 0);
            SendMessageW(c.view_map, BM_SETCHECK, check(view == View::Map), 0);
            self.layout();
            self.sync_menu_checks();
            custom_draw::redraw(c.btn_scan);
            custom_draw::redraw(c.btn_clean);
            custom_draw::redraw(c.btn_radar);
            self.update_activity();
        }
        // The focus must not stay in a control that is now hidden.
        let focus = GetFocus();
        if !focus.is_null() && IsWindowVisible(focus) == 0 {
            SetFocus(match view {
                View::Clean => c.listview,
                View::Map => c.map,
            });
        }
    }

    unsafe fn toggle_log(&self, show: bool) {
        if self.show_log.replace(show) == show {
            return;
        }
        if !show && GetFocus() == self.controls().log {
            SetFocus(self.controls().btn_log);
        }
        self.layout();
        self.sync_menu_checks();
        custom_draw::redraw(self.controls().btn_log);
        // The end of the log is the newest part.
        SendMessageW(self.controls().log, EM_SCROLLCARET, 0, 0);
    }

    /// The button says what a click does in the current mode.
    unsafe fn sync_dry_run(&self) {
        let label = if self.is_dry_run() {
            "Preview cleanup"
        } else {
            "Clean selected"
        };
        let button = self.controls().btn_clean;
        set_text(button, label);
        custom_draw::redraw(button);
    }

    /// Look of a button, and `true` if it is in the header.
    unsafe fn button_look(&self, id: usize) -> Option<(ButtonLook, bool)> {
        let clean_view = self.view.get() == View::Clean;
        let primary = |on: bool| {
            if on {
                ButtonKind::Primary
            } else {
                ButtonKind::Normal
            }
        };
        let scanned = self.has_scan.get();
        let clean_icon = if self.is_dry_run() {
            icon::PREVIEW
        } else {
            icon::DELETE
        };
        let log_icon = if self.show_log.get() {
            icon::CHEVRON_DOWN
        } else {
            icon::CHEVRON_UP
        };
        Some(match id {
            IDC_VIEW_CLEAN | IDC_VIEW_MAP => (look(ButtonKind::Tab, None), true),
            IDC_BTN_TUTORIAL => (look(ButtonKind::Quiet, Some(icon::HELP)), true),
            IDC_CHK_DRY_RUN => (look(ButtonKind::Switch, None), true),
            IDC_BTN_SCAN => {
                let kind = primary(clean_view && !scanned);
                (look(kind, Some(icon::SEARCH)), true)
            }
            IDC_BTN_CANCEL => (look(ButtonKind::Normal, Some(icon::STOP)), true),
            IDC_BTN_CLEAN => (look(primary(clean_view && scanned), Some(clean_icon)), true),
            IDC_BTN_SELECT => {
                let select = ButtonLook {
                    kind: ButtonKind::Normal,
                    icon: None,
                    menu: true,
                };
                (select, false)
            }
            IDC_BTN_MAP_UP => (look(ButtonKind::Normal, Some(icon::UP)), false),
            IDC_BTN_RADAR => (look(ButtonKind::Primary, Some(icon::REFRESH)), false),
            IDC_BTN_LOG => (look(ButtonKind::Quiet, Some(log_icon)), false),
            IDC_BTN_UPDATE => (look(ButtonKind::Quiet, Some(icon::DOWNLOAD)), false),
            IDC_BTN_ADMIN => (look(ButtonKind::Quiet, Some(icon::SHIELD)), false),
            _ => return None,
        })
    }

    unsafe fn show_select_menu(&self) {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, label) in SELECT_MENU {
            if id == 0 {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            } else {
                append_menu_item(menu, id, label);
            }
        }
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(self.controls().btn_select, &mut rc);
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_RIGHTALIGN,
            rc.right,
            rc.bottom,
            0,
            self.hwnd.get(),
            null(),
        );
        DestroyMenu(menu);
        // The menu pumps messages, so an operation could have started.
        if command != 0 && !self.busy.get() {
            self.on_command(command as usize);
        }
    }

    unsafe fn category_at_cursor(&self) -> Option<String> {
        let mut at = POINT { x: 0, y: 0 };
        win::cursor_in(self.controls().summary, &mut at);
        self.summary.category_at(at.x as f32, at.y as f32)
    }

    /// Shows only the clicked category, or all rows after a second click.
    unsafe fn on_summary_click(&self) {
        let Some(name) = self.category_at_cursor() else {
            return;
        };
        let index = {
            let categories = self.filter_categories.borrow();
            let same = self.filter.borrow().category.as_ref() == Some(&name);
            let found = categories.iter().position(|c| *c == name);
            found.filter(|_| !same).map_or(0, |i| i + ROW_KINDS.len())
        };
        SendMessageW(self.controls().cmb_filter, CB_SETCURSEL, index, 0);
        self.on_filter_changed();
    }

    unsafe fn start_animation(&self) {
        SetTimer(
            self.hwnd.get(),
            TIMER_ANIMATION,
            ANIMATION_INTERVAL_MS,
            None,
        );
    }

    unsafe fn set_progress(&self, progress: Progress) {
        self.progress.set(progress);
        if progress == Progress::Idle || !theme::animations_enabled() {
            if let Progress::Part(part) = progress {
                self.progress_shown.set(part);
            }
            custom_draw::redraw(self.controls().progress);
        } else {
            self.start_animation();
        }
    }

    /// The timer runs only while something moves.
    unsafe fn on_animation_timer(&self) {
        let c = self.controls();
        let mut moving = false;
        if self.summary.is_animating() {
            moving = true;
        }
        custom_draw::redraw(c.summary);
        match self.progress.get() {
            Progress::Idle => {}
            Progress::Part(target) => {
                let shown = self.progress_shown.get();
                let next = shown + (target - shown) * 0.2;
                let done = (target - next).abs() < 0.002;
                self.progress_shown.set(if done { target } else { next });
                moving |= !done;
                custom_draw::redraw(c.progress);
            }
            Progress::Unknown => {
                self.progress_shown
                    .set((self.progress_shown.get() + 0.008) % 1.0);
                moving = true;
                custom_draw::redraw(c.progress);
            }
        }
        if !moving {
            KillTimer(self.hwnd.get(), TIMER_ANIMATION);
        }
    }

    unsafe fn draw_progress(&self, dis: &DRAWITEMSTRUCT) {
        let palette = self.theme.palette();
        let size = Rect::of(&dis.rcItem);
        self.gfx.paint(
            dis.hDC,
            &dis.rcItem,
            Some(palette.surface),
            palette.surface,
            &|p| {
                let line = Rect::new(0.0, 0.0, size.w, 1.0);
                p.fill_rect(line, palette.line);
                let shown = self.progress_shown.get();
                match self.progress.get() {
                    Progress::Idle => {}
                    Progress::Part(_) => {
                        p.fill_rect(Rect::new(0.0, 0.0, size.w * shown, size.h), palette.safe);
                    }
                    Progress::Unknown => {
                        let w = size.w * 0.25;
                        let x = shown * (size.w + w) - w;
                        p.fill_rect(Rect::new(x, 0.0, w, size.h), palette.safe);
                    }
                }
            },
        );
    }

    unsafe fn on_draw_item(&self, dis: &DRAWITEMSTRUCT) {
        let label = |icon, align| {
            custom_draw::draw_label(dis, &self.gfx, &self.theme, icon, align);
        };
        match dis.CtlID as usize {
            IDC_SUMMARY => {
                let compact = self.has_small_header();
                self.summary.draw(dis, &self.gfx, &self.theme, compact);
            }
            IDC_PROGRESS => self.draw_progress(dis),
            IDC_CMB_FILTER | IDC_CMB_RADAR => dropdown::draw_row(dis, &self.gfx, &self.theme),
            IDC_ACTIVITY => label(None, Align::Left),
            IDC_BLOCKLIST => label(Some(icon::LOCK), Align::Left),
            _ => {}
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

    /// Recomputes everything that depends on the checked rows.
    unsafe fn update_totals(&self) {
        let data = SummaryData::of(
            &self.rows.borrow(),
            &self.visible_indices.borrow(),
            self.drives.borrow().as_deref(),
            self.has_scan.get(),
        );
        self.summary.set_data(data);
        let summary = self.controls().summary;
        set_text(summary, &self.summary.spoken());
        custom_draw::redraw(summary);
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
                let (shown, total) = (
                    self.visible_indices.borrow().len(),
                    self.rows.borrow().len(),
                );
                match total {
                    0 => "Ready".to_string(),
                    _ if shown == total => format!("{total} items"),
                    _ => format!("{shown} of {total} items shown"),
                }
            });
        let activity = self.controls().activity;
        set_text(activity, &text);
        custom_draw::redraw(activity);
    }

    /// The status column is often too narrow for the notes of a row.
    unsafe fn selected_details(&self) -> Option<String> {
        if self.view.get() != View::Clean {
            return None;
        }
        let index = self.selected_master_index()?;
        let rows = self.rows.borrow();
        let row = rows.get(index)?;
        Some(format!("{}: {}", row.name, row.status))
    }

    unsafe fn set_operation(&self, text: String) {
        self.operation.replace(Some(text));
        self.update_activity();
    }

    unsafe fn begin_operation(&self, activity: String, progress: Progress) {
        self.cancel.replace(Arc::default());
        self.set_busy(true);
        self.progress_shown.set(0.0);
        self.set_progress(progress);
        self.set_operation(activity);
    }

    unsafe fn finish_operation(&self) {
        self.set_progress(Progress::Idle);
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
            SetFocus(match self.view.get() {
                View::Clean => c.listview,
                View::Map => c.map,
            });
        }
        for control in [
            c.btn_scan,
            c.btn_clean,
            c.btn_radar,
            c.chk_dry_run,
            c.btn_select,
            c.cmb_radar,
            c.btn_update,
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
        // Stop takes the place of Scan.
        ShowWindow(c.btn_scan, if busy { SW_HIDE } else { SW_SHOWNA });
        ShowWindow(c.btn_cancel, if busy { SW_SHOWNA } else { SW_HIDE });
        let menu = GetMenu(self.hwnd.get());
        for id in [
            IDC_BTN_SCAN,
            IDC_BTN_CLEAN,
            IDC_BTN_RADAR,
            IDC_BTN_SEL_T1,
            IDC_BTN_SEL_NONE,
            IDC_BTN_IGNORE,
            IDC_BTN_WSL,
            IDC_BTN_ADMIN,
            IDM_IMPORT_RULES,
            IDM_IGNORE_LIST,
            IDM_PROJECT_FOLDERS,
            IDM_PERSONAL_RULE,
        ] {
            let off = busy || (id == IDC_BTN_ADMIN && self.ctx.is_elevated);
            let flag = if off { MF_GRAYED } else { MF_ENABLED };
            EnableMenuItem(menu, id as u32, flag);
        }
    }

    unsafe fn choose_theme(&self, dark: Option<bool>) {
        self.theme_choice.set(dark);
        self.theme
            .set_dark(dark.unwrap_or_else(theme::detect_system_dark_mode));
        self.apply_theme();
        self.sync_menu_checks();
        self.log(&format!("Theme: {}.", self.theme.label()));
    }

    unsafe fn apply_theme(&self) {
        let hwnd = self.hwnd.get();
        let direct2d = self.gfx.has_direct2d();
        self.theme
            .apply_backdrop(hwnd, self.header_height.get(), direct2d);
        self.theme.apply(hwnd);
        // A theme change restores the default images of the list.
        custom_draw::install_row_images(self.controls().listview, self.dpi.get());
        self.place_modals();
        if let Some(card) = self.top_card() {
            SendMessageW(card, WM_THEMECHANGED, 0, 0);
        }
    }

    /// The user changed the theme, the contrast, or the colors of Windows.
    unsafe fn follow_windows_theme(&self) {
        let dark = self
            .theme_choice
            .get()
            .unwrap_or_else(theme::detect_system_dark_mode);
        let before = (self.theme.label(), self.theme.palette().surface);
        self.theme.set_dark(dark);
        if before != (self.theme.label(), self.theme.palette().surface) {
            self.apply_theme();
        }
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
        let category = index
            .checked_sub(ROW_KINDS.len())
            .and_then(|i| self.filter_categories.borrow().get(i).cloned());
        let show_empty = self.filter.borrow().show_empty;
        self.filter.replace(RowFilter {
            text,
            kind,
            category,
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
        self.update_activity();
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
            IDC_BTN_RADAR => self.start_map(),
            IDC_VIEW_CLEAN => self.show_view(View::Clean),
            IDC_VIEW_MAP => self.show_view(View::Map),
            IDC_CHK_DRY_RUN => self.sync_dry_run(),
            IDC_BTN_SELECT => self.show_select_menu(),
            IDC_BTN_MAP_UP => {
                self.map.go_up(self);
                SetFocus(self.controls().map);
            }
            IDC_BTN_TUTORIAL | IDM_TUTORIAL => tour::show(self),
            IDC_BTN_LOG => self.toggle_log(!self.show_log.get()),
            IDC_BTN_UPDATE => updater::show_update(self),
            IDM_CHECK_UPDATES => updater::start_check(self, true),
            IDM_AUTO_UPDATES => self.set_check_updates(!self.check_updates.get()),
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
            IDC_BTN_THEME => self.choose_theme(Some(!self.theme.is_dark())),
            IDM_THEME_SYSTEM => self.choose_theme(None),
            IDM_THEME_LIGHT => self.choose_theme(Some(false)),
            IDM_THEME_DARK => self.choose_theme(Some(true)),
            IDM_PERSONAL_RULE => dialogs::pick_personal_rule(self),
            IDM_IMPORT_RULES => dialogs::import_rule_pack(self),
            IDM_EXIT => {
                PostMessageW(self.hwnd.get(), WM_CLOSE, 0, 0);
            }
            IDM_IGNORE_LIST => dialogs::manage_ignore_list(self),
            IDM_PROJECT_FOLDERS => dialogs::manage_project_folders(self),
            IDM_HISTORY => dialogs::show_history(self),
            IDM_WSL_ASSISTANT => dialogs::show_wsl_assistant(self),
            IDM_TOGGLE_TREE => self.show_tree(!self.tree.is_wanted()),
            IDM_REFRESH_DRIVES => {
                self.refresh_drives();
                self.log("Reading the free space of the drives.");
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
        self.tell("About wgd", &text, Tone::Info);
    }

    unsafe fn on_notify(&self, lparam: LPARAM) -> LRESULT {
        let header = &*(lparam as *const NMHDR);
        match (header.idFrom, header.code) {
            (IDC_LISTVIEW, NM_CUSTOMDRAW) => {
                let cd = &*(lparam as *const NMLVCUSTOMDRAW);
                let rows = self.rows.borrow();
                let row = self
                    .master_index(cd.nmcd.dwItemSpec)
                    .and_then(|i| rows.get(i));
                return custom_draw::draw_list_row(
                    cd,
                    row,
                    self.bar_scale.get(),
                    self.ctx.is_elevated,
                    &self.gfx,
                    &self.theme,
                );
            }
            (id, NM_CUSTOMDRAW) => {
                if let Some((look, in_header)) = self.button_look(id) {
                    let cd = &*(lparam as *const NMCUSTOMDRAW);
                    let background = if in_header {
                        self.theme.header_color()
                    } else {
                        Some(self.theme.palette().surface)
                    };
                    return custom_draw::draw_button(cd, &self.gfx, &self.theme, look, background);
                }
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
        self.sync_menu_checks();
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
            .replace(started.then(|| format!("Reading the folders of {name}")));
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
                if total > 0 {
                    let part = current as f32 / total as f32;
                    self.set_progress(Progress::Part(part.min(1.0)));
                }
                self.set_operation(activity);
            }
            UiEvent::ScanComplete(report) => {
                self.show_scan_report(report);
                self.finish_operation();
                self.refresh_drives();
            }
            UiEvent::CleanComplete(report) => {
                let live = !report.dry_run;
                if live {
                    self.drives_before.replace(self.summary.drives());
                }
                self.show_clean_report(report);
                self.finish_operation();
                if live {
                    self.refresh_drives();
                    if let Some(index) = self.selected_master_index() {
                        self.inspect_row(index);
                    }
                }
            }
            UiEvent::MapComplete(map) => {
                self.show_map_report(map);
                self.finish_operation();
            }
            UiEvent::UpdateChecked { manual, result } => {
                updater::on_checked(self, manual, result);
            }
            UiEvent::UpdateFinished(result) => updater::on_finished(self, result),
            UiEvent::TreeReady(result) => {
                if self.tree.show(result) {
                    self.tree_activity.replace(None);
                    self.update_activity();
                }
            }
            UiEvent::Drives(drives) => {
                self.show_drive_roots(&drives);
                self.drives.replace(Some(drives));
                self.update_totals();
                self.summary.start_drain(self.drives_before.take());
                self.start_animation();
                // More drives can need another line.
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
        self.begin_operation(
            format!("Scanning [{engine}]: loading rules"),
            Progress::Part(0.0),
        );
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

        let twice: Vec<(u8, u64)> = counted_twice(report.items.iter())
            .iter()
            .map(|(_, bytes, item)| (item.tier, *bytes))
            .collect();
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
                tier_label: format!("Tier {}", item.tier),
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

        for (tier, bytes) in twice {
            let total = if tier == 1 { &mut tier1 } else { &mut tier2 };
            total.1 = total.1.saturating_sub(bytes);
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
        self.has_scan.set(true);
        self.summary.set_outcome(None);
        self.fill_filter_list();
        self.rebuild_list(None);
        self.summary.open_loupe();
        self.start_animation();
        self.map.rebuild(self);
        self.reset_tree("select a row to see its folders");
        // An empty panel would waste the space, and the keyboard needs a start row.
        let flags = LVIS_SELECTED | LVIS_FOCUSED;
        set_item_state(self.controls().listview, 0, flags, flags);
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

    fn blocklist(&self) -> &HardBlocklist {
        self.blocklist
            .get_or_init(|| HardBlocklist::from_context(&self.ctx))
    }

    /// Offers all fixed drives as roots of the map.
    unsafe fn show_drive_roots(&self, drives: &[DriveSpaceInfo]) {
        let combo = self.controls().cmb_radar;
        for drive in drives {
            let root = to_wide(&drive.root);
            let text = root.as_ptr() as LPARAM;
            if SendMessageW(combo, CB_FINDSTRINGEXACT, usize::MAX, text) < 0 {
                SendMessageW(combo, CB_ADDSTRING, 0, text);
            }
        }
    }

    unsafe fn sync_map_buttons(&self) {
        let c = self.controls();
        let up = self.map.can_go_up();
        if !up && GetFocus() == c.btn_map_up {
            SetFocus(c.map);
        }
        EnableWindow(c.btn_map_up, i32::from(up));
    }

    unsafe fn start_map(&self) {
        if self.busy.get() {
            return;
        }
        self.show_view(View::Map);
        let raw_root = window_text(self.controls().cmb_radar);
        let trimmed = raw_root.trim();
        let root = canonicalize_drive_root(Path::new(trimmed));
        if trimmed.is_empty() || !root.is_dir() {
            let text = format!(
                "This folder does not exist: \"{}\"\n\nChoose a drive, or type the full path of a folder.",
                root.display()
            );
            self.log(&text.replace("\n\n", " "));
            self.tell("Disk Map", &text, Tone::Warning);
            return;
        }
        if !self.reload_ignore_list() {
            return;
        }
        self.begin_operation(format!("Measuring {}", root.display()), Progress::Unknown);
        self.log(&format!(
            "Measuring {} for the Disk Map (read-only)...",
            root.display()
        ));

        let live = Arc::new(LiveMap::default());
        self.map.start_live(self, root.clone(), Arc::clone(&live));
        self.sync_map_buttons();
        SetFocus(self.controls().map);
        let allow_mft = self.ctx.is_elevated;
        let cancel = Arc::clone(&self.cancel.borrow());
        let queue = self.queue();
        thread::spawn(move || {
            let map = measure_disk_map(&root, allow_mft, &cancel, &live);
            queue.push(UiEvent::MapComplete(map));
        });
    }

    /// Shows the map, and lists its large unknown folders as Radar rows.
    unsafe fn show_map_report(&self, map: DiskMap) {
        let mut covered = self.covered_paths.borrow().clone();
        covered.extend(self.ignore_list.borrow().iter().cloned());
        let entries = radar_entries(
            &map,
            DEFAULT_RADAR_THRESHOLD_BYTES,
            &covered,
            self.blocklist(),
        );
        self.log(&format!(
            "Disk Map {} for {} in {:.1}s: {}{} in {} files. {} folder(s) above {} are outside the known rules.",
            if map.canceled { "stopped" } else { "complete" },
            map.path.display(),
            map.elapsed_ms as f64 / 1000.0,
            if map.root.at_least { "at least " } else { "" },
            format_bytes(map.root.bytes),
            tree::group_digits(map.root.files),
            entries.len(),
            format_bytes(DEFAULT_RADAR_THRESHOLD_BYTES)
        ));
        if map.root.at_least && !map.canceled {
            self.log("Some folders cannot be read with the current rights, so these sizes are a minimum.");
        }
        let found: Vec<UiRow> = entries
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
        self.fill_filter_list();
        self.rebuild_list(selected);
        self.map.finish(self, Some(map));
    }

    /// Returns `true` if the user wants to open the level of the folder in the map.
    unsafe fn show_map_menu(&self, path: &Path, is_dir: bool, can_open: bool, at: POINT) -> bool {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return false;
        }
        if can_open {
            append_menu_item(menu, IDM_CTX_OPEN_LEVEL, "Show Content in Map");
        }
        append_menu_item(menu, IDM_CTX_OPEN_EXPLORER, "Open in Explorer");
        append_menu_item(menu, IDM_CTX_COPY_PATHS, "Copy Path to Clipboard");
        if is_dir {
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            append_menu_item(menu, IDM_CTX_PERSONAL_RULE, "Create Personal Rule...");
            if self.busy.get() {
                EnableMenuItem(menu, IDM_CTX_PERSONAL_RULE as u32, MF_GRAYED);
            }
        }
        let command = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            at.x,
            at.y,
            0,
            self.hwnd.get(),
            null(),
        ) as usize;
        DestroyMenu(menu);
        match command {
            IDM_CTX_OPEN_LEVEL => return true,
            IDM_CTX_OPEN_EXPLORER if is_dir => open_folder(self.hwnd.get(), path),
            IDM_CTX_OPEN_EXPLORER => {
                open_folder(self.hwnd.get(), path.parent().unwrap_or(path));
            }
            IDM_CTX_COPY_PATHS => self.copy_text(&path.to_string_lossy(), 1),
            IDM_CTX_PERSONAL_RULE if !self.busy.get() => {
                dialogs::create_personal_rule(self, path);
            }
            _ => {}
        }
        false
    }

    unsafe fn is_dry_run(&self) -> bool {
        SendMessageW(self.controls().chk_dry_run, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT
    }

    unsafe fn start_clean(&self) {
        if self.busy.get() {
            return;
        }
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
            let text = "Run Scan first, and then check one or more items in the list.";
            self.tell("Nothing is checked", text, Tone::Info);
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
        self.begin_operation(format!("{verb}: preparing"), Progress::Part(0.0));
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
            "{} selected item(s) require Administrator privileges:\n\n- {}\n\nYou can skip them and continue with the other items. To include them, cancel and click Restart as Admin.",
            names.len(),
            names.join("\n- ")
        );
        let title = "Administrator privileges required";
        if !self.confirm(title, &prompt, Tone::Question, "Skip them and continue") {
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
            "{} selected item(s), about {}.\n\nThis BYPASSES the Recycle Bin and cannot be undone.",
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
        let title = "Delete permanently?";
        let confirmed = self.confirm(title, &prompt, Tone::Warning, "Delete permanently");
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
        let title = "Delete personal data?";
        let confirmed = self.confirm(title, &warning, Tone::Warning, "Delete personal data");
        if !confirmed {
            self.log("Clean canceled. Nothing was deleted.");
        }
        confirmed
    }

    unsafe fn show_clean_report(&self, report: CleanupReport) {
        self.summary.set_outcome(Some(Outcome {
            bytes: report.total_bytes_freed,
            dry_run: report.dry_run,
            stopped: report.canceled,
        }));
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
        self.toggle_log(true);
    }

    unsafe fn start_wsl_cleanup(&self) {
        if self.busy.get() {
            return;
        }
        let dry_run = self.is_dry_run();
        let mode_note = if dry_run {
            "Mode: DRY RUN is on — commands will only be printed to the log and wsl.exe will NOT be executed."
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
        let title = "Opt-In WSL Cache Cleanup";
        let accept = if dry_run {
            "Show the commands"
        } else {
            "Clean caches"
        };
        if !self.confirm(title, &prompt, Tone::Question, accept) {
            self.log("WSL cleanup canceled by user.");
            return;
        }
        let clean_root_maintenance = match self.ask(
            "Include root maintenance?",
            "wgd can also run this command in WSL. It removes old system logs and downloaded packages:\n\n\
             wsl -u root -- journalctl --vacuum-size=50M && apt-get clean",
            Tone::Question,
            "Include it",
            "Only the caches",
        ) {
            Answer::Accepted => true,
            Answer::Declined => false,
            Answer::Dismissed => return self.log("WSL cleanup canceled by user."),
        };
        // The confirmations pump messages, so another operation could have started.
        if self.busy.get() {
            return;
        }

        self.toggle_log(true);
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
            Progress::Unknown,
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
        self.toggle_log(true);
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
            self.log("  [DRY RUN] Compact the disk file. Turn off [Dry run] to do it.");
            return;
        }
        self.begin_operation(
            format!("Shrinking the disk of {}", distro.name),
            Progress::Part(0.0),
        );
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
        append_menu_item(menu, IDM_CTX_INSPECT_TREE, "Show Folders");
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
                self.sync_menu_checks();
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
        self.copy_text(&paths.join("\r\n"), paths.len());
    }

    unsafe fn copy_text(&self, text: &str, count: usize) {
        match win::copy_to_clipboard(self.hwnd.get(), text) {
            Ok(()) => self.log(&format!("Copied {count} path(s) to clipboard.")),
            Err(e) => self.log(&format!("Clipboard error: {e}")),
        }
    }

    unsafe fn log_row_paths(&self, index: usize) {
        const MAX_LOGGED: usize = 20;
        self.toggle_log(true);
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

/// Invisible text that names the next control for screen readers.
unsafe fn create_name(parent: HWND, name: &str) {
    create_control("STATIC", name, WS_CHILD, parent, 0, null_mut());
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
