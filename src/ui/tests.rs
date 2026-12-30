//! Model tests plus a GUI test on an off-screen window with a synthetic profile. The GUI test
//! never activates the window, runs a cleanup, or touches real user folders.

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    RedrawWindow, ReleaseDC, SelectObject, BITMAPINFO, BI_RGB, DIB_RGB_COLORS, RDW_ALLCHILDREN,
    RDW_INVALIDATE, RDW_UPDATENOW, SRCCOPY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_BACK, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetDlgItem, IsWindow, IsWindowVisible, PeekMessageW, SetWindowTextW,
    CB_SHOWDROPDOWN, PM_REMOVE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE, WM_NULL,
};

use super::summary::SummaryData;
use super::*;
use crate::core::diagnostics::load_cleanup_reports;
use crate::core::engine::drive_letter;
use crate::core::recycle::{fake::FakeBins, BinContent};

fn row(uid: u64, name: &str, tier: u8, bytes: u64) -> UiRow {
    UiRow {
        uid,
        checked: false,
        rule_id: format!("rule-{uid}"),
        name: name.to_string(),
        tier,
        group: Group::Developer,
        bytes,
        files: uid,
        status: String::new(),
        summary: "Files for a test.".to_string(),
        notes: String::new(),
        is_safe_choice: tier == 1,
        paths: vec![PathBuf::from(format!(r"C:\synthetic\{name}"))],
        drive_bytes: vec![('C', bytes)],
        requires_admin: false,
        read_only: false,
        is_radar: false,
        empty: false,
        scan_item: None,
        rule: None,
        remembered: false,
    }
}

fn sample_rows() -> Vec<UiRow> {
    let mut rows = vec![
        row(1, "Cargo Cache", 1, 300),
        row(2, "browser cache", 1, 100),
        row(3, "Old Installers", 2, 200),
        row(4, "Update Cache", 1, 50),
        row(5, "[WSL] ext4.vhdx", 2, 9_000),
    ];
    rows[1].group = Group::Browsers;
    rows[3].group = Group::Windows;
    rows[3].requires_admin = true;
    rows[3].is_safe_choice = false;
    rows[4].read_only = true;
    rows
}

fn filter(text: &str, kind: RowKind) -> RowFilter {
    RowFilter {
        text: text.to_string(),
        kind,
        ..Default::default()
    }
}

#[test]
fn filters_select_the_expected_rows() {
    let rows = sample_rows();
    let visible = |text, kind| compute_visible(&rows, &filter(text, kind), DEFAULT_SORT);
    assert_eq!(visible("", RowKind::All), [0, 2, 1, 3, 4]);
    assert_eq!(visible("", RowKind::Safe), [0, 1, 3]);
    assert_eq!(visible("", RowKind::Review), [2]);
    assert_eq!(visible("", RowKind::AdminRequired), [3]);
    assert_eq!(visible("", RowKind::ReadOnly), [4]);
    assert_eq!(visible("cache", RowKind::All), [0, 1, 3]);
    assert_eq!(visible(r"synthetic\old", RowKind::All), [2]);
    assert!(visible("no such row", RowKind::All).is_empty());

    assert_eq!(visible("browsers", RowKind::All), [1]);
    let browser = RowFilter {
        group: Some(Group::Browsers),
        ..Default::default()
    };
    assert_eq!(compute_visible(&rows, &browser, DEFAULT_SORT), [1]);
}

#[test]
fn sorting_reorders_the_view_and_keeps_checks_on_hidden_rows() {
    let mut rows = sample_rows();
    rows[0].checked = true;
    rows[2].checked = true;
    let by_size = SortOrder {
        column: COL_SIZE,
        ascending: false,
    };
    let by_name = SortOrder {
        column: 0,
        ascending: true,
    };
    let all = RowFilter::default();
    assert_eq!(compute_visible(&rows, &all, by_size), [0, 2, 1, 3, 4]);
    assert_eq!(compute_visible(&rows, &all, by_name), [1, 0, 2, 3, 4]);

    let visible = compute_visible(&rows, &filter("", RowKind::Review), by_size);
    assert_eq!(
        selection_totals(&rows, &visible),
        SelectionTotals {
            bytes: 500,
            count: 2,
            hidden: 1
        }
    );
}

#[test]
fn groups_hide_their_rows_and_never_select_items_to_review() {
    let mut rows = sample_rows();
    let lines = |rows: &[UiRow], open: &[Group]| {
        let visible = compute_visible(rows, &RowFilter::default(), DEFAULT_SORT);
        groups::compute_lines(rows, &visible, open, DEFAULT_SORT)
    };
    let group = |line: &Line| match line {
        Line::Group(line) => line.clone(),
        Line::Row(index) => panic!("row {index} is not a group"),
    };

    let closed: Vec<GroupLine> = lines(&rows, &[]).iter().map(group).collect();
    let names: Vec<Group> = closed.iter().map(|g| g.group).collect();
    assert_eq!(
        names,
        [Group::Developer, Group::Browsers, Group::Windows],
        "largest first"
    );
    // The disk of 9,000 bytes is only for information.
    assert_eq!((closed[0].bytes(), closed[0].items), (500, 3));
    assert_eq!(closed[0].safety(), "Mixed");
    assert_eq!(closed[0].check, Check::Empty);
    assert_eq!(closed[2].check, Check::None, "needs an administrator");

    let open = lines(&rows, &[Group::Developer]);
    assert_eq!(open[1..4], [Line::Row(0), Line::Row(2), Line::Row(4)]);
    assert_eq!(open.len(), 6);

    rows[2].checked = true;
    assert_eq!(group(&lines(&rows, &[])[0]).check, Check::Partly);
    rows[0].checked = true;
    let full = group(&lines(&rows, &[])[0]);
    assert_eq!((full.check, full.checked), (Check::Full, 2));
    assert_eq!(
        full.spoken(),
        "Developer tools, 3 items, closed, 2 selected"
    );

    rows.retain(|r| r.read_only);
    let info = group(&lines(&rows, &[])[0]);
    assert_eq!((info.bytes(), info.safety()), (9_000, "Look only"));
    assert_eq!(info.check, Check::None);
}

#[test]
fn the_question_says_what_happens_to_each_kind_of_item() {
    let item = |tier: u8, recycle: bool| ScanItem {
        recycle,
        ..scan_item(tier, &[(r"C:\x", 1024)])
    };
    let (text, accept) = cleanup_question(&[item(1, false)]);
    assert!(text.starts_with("Safe: 1 item, 1.0 KB") && !text.contains("Recycle"));
    assert_eq!(accept, "Clean now");
    let (text, accept) = cleanup_question(&[item(2, true)]);
    assert!(text.starts_with("To review: 1 item, 1.0 KB\nMoved to the Recycle Bin"));
    assert_eq!(accept, "Move to Recycle Bin");
    let (text, accept) = cleanup_question(&[item(1, false), item(2, true), item(2, false)]);
    assert!(text.contains("You cannot get these files back."));
    assert_eq!(accept, "Delete permanently");
}

#[test]
fn size_bars_scale_read_only_rows_separately() {
    let rows = sample_rows();
    let bars = BarScale::of(rows.iter());
    assert_eq!((bars.cleanable, bars.read_only), (300, 9_000));
    assert_eq!(bars.bar_width(300, false, 90.0), 90.0);
    assert_eq!(bars.bar_width(100, false, 90.0), 30.0);
    assert_eq!(bars.bar_width(9_000, true, 90.0), 90.0);
    assert_eq!(bars.bar_width(0, false, 90.0), 0.0);
    assert_eq!(bars.bar_width(1, false, 90.0), 2.0);
}

#[test]
fn projected_gain_goes_to_the_drive_of_each_target() {
    let mut rows = sample_rows();
    rows[0].checked = true;
    rows[0].drive_bytes = vec![('C', 100), ('D', 200)];
    rows[1].checked = true;
    let drive = |root: &str| DriveSpaceInfo {
        root: root.to_string(),
        total_bytes: 1000,
        free_bytes: 500,
        used_bytes: 500,
    };
    let drives = [drive(r"C:\"), drive(r"D:\"), drive(r"E:\")];
    let data = SummaryData::of(&rows, &[], Some(&drives), true);
    let bars = data.drives.unwrap();
    let checked: Vec<u64> = bars.iter().map(|b| b.checked).collect();
    assert_eq!(checked, [200, 200, 0]);
    // 200 and 50 of the rows that are not checked, but no read-only row.
    let cleanable: Vec<u64> = bars.iter().map(|b| b.cleanable).collect();
    assert_eq!(cleanable, [450, 200, 0]);

    rows[0].set_bytes(150);
    assert_eq!(rows[0].drive_bytes, [('C', 50), ('D', 100)]);

    let paths = [PathBuf::from(r"\\?\d:\a"), PathBuf::from(r"D:\b")];
    assert_eq!(split_by_drive(&paths, &[3, 4]), [('D', 7)]);
    let mixed = [PathBuf::from(r"C:\a"), PathBuf::from(r"D:\b")];
    assert_eq!(split_by_drive(&mixed, &[3, 4]), [('C', 3), ('D', 4)]);
}

fn scan_item(tier: u8, targets: &[(&str, u64)]) -> ScanItem {
    ScanItem {
        rule_id: "x".into(),
        name: "x".into(),
        tier,
        category: String::new(),
        resolver: ResolverKind::GlobPath,
        paths: targets.iter().map(|t| PathBuf::from(t.0)).collect(),
        excludes: Vec::new(),
        bytes: targets.iter().map(|t| t.1).sum(),
        files: 1,
        dirs: 1,
        requires_admin: false,
        process_check: Vec::new(),
        service_hook: Vec::new(),
        running_processes: Vec::new(),
        read_only: false,
        checked_default: false,
        status: String::new(),
        notes: String::new(),
        summary: String::new(),
        recycle: false,
        skipped_blocked: 0,
        delete_root_dirs: true,
        path_bytes: targets.iter().map(|t| t.1).collect(),
        linked_bytes: 0,
        shared_bytes: 0,
        min_age_hours: 0,
        too_new_bytes: 0,
        too_new_files: 0,
        opt_in: None,
        opt_in_labels: Vec::new(),
        whole: None,
    }
}

/// A row whose totals can overlap with other rows.
fn target_row(uid: u64, tier: u8, checked: bool, targets: &[(&str, u64)]) -> UiRow {
    let item = scan_item(tier, targets);
    UiRow {
        checked,
        paths: item.paths.clone(),
        drive_bytes: split_by_drive(&item.paths, &item.path_bytes),
        scan_item: Some(item.clone()),
        ..row(uid, "overlap", tier, item.bytes)
    }
}

#[test]
fn shared_files_count_once_and_for_the_safer_tier() {
    let mut rows = vec![
        target_row(1, 2, false, &[(r"C:\app", 100)]),
        target_row(2, 1, true, &[(r"C:\app\cache", 40), (r"D:\other", 5)]),
    ];
    let of = |rows: &[UiRow]| SummaryData::of(rows, &[], None, true);
    let data = of(&rows);
    assert_eq!((data.total.safe, data.total.review), (45, 60));
    assert_eq!((data.total.safe_on, data.total.review_on), (45, 0));
    assert_eq!(data.selected.bytes, 45);

    // The checked part is never larger than the part that rules can clean.
    rows[0].checked = true;
    let data = of(&rows);
    assert_eq!((data.total.safe_on, data.total.review_on), (45, 60));
    assert_eq!(data.selected.bytes, 105);

    // The same target in two rules of one tier.
    rows[0] = target_row(1, 1, true, &[(r"c:\APP\cache", 40)]);
    assert_eq!(of(&rows).total.safe, 45);

    let spoken = of(&rows).spoken(None);
    assert!(spoken.starts_with("45 B is safe to clean, 0 B needs a review first."));
    assert!(spoken.contains("Groups: Developer tools 45 B."));
}

#[test]
fn personal_data_gets_its_own_warning() {
    let item = |kind: Option<OptInKind>, labels: usize| ScanItem {
        recycle: labels == 1,
        opt_in: kind,
        opt_in_labels: (0..labels).map(|n| format!("entry-{n}")).collect(),
        ..scan_item(2, &[])
    };
    assert_eq!(personal_data_warning(&[item(None, 0)]), None);

    let app = personal_data_warning(&[item(Some(OptInKind::WebViewProfile), 1)]).unwrap();
    assert!(app.contains("signed out") && app.contains("- entry-0"));
    assert!(app.contains("goes to the Recycle Bin") && !app.contains("chat history"));

    let projects = personal_data_warning(&[item(Some(OptInKind::VsCodeWorkspace), 13)]).unwrap();
    assert!(projects.contains("chat history") && projects.contains("(+3 more, see the log)"));
    assert!(projects.contains("deletes it permanently") && !projects.contains("signed out"));
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        // A test that was stopped leaves its folder, and Windows uses process ids again.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let root = std::env::temp_dir().join(format!(
            "wgd-ui-test-{}-{}-{}",
            std::process::id(),
            now.map_or(0, |n| n.as_millis()),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join("state")).unwrap();
        for (path, size) in [
            (r"profile\Cache\big\data.bin", 400_000),
            (r"profile\Cache\small\data.bin", 1_000),
        ] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, vec![0u8; size]).unwrap();
        }
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

unsafe fn pump_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut msg: MSG = std::mem::zeroed();
    loop {
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if done() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// For the names of the pictures.
static WITHOUT_DIRECT2D: AtomicBool = AtomicBool::new(false);

/// Writes a window image to `%WGD_UI_SNAPSHOT_DIR%` for manual review; otherwise only paints.
unsafe fn snapshot(hwnd: HWND, name: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> i32;
    }
    const PW_RENDERFULLCONTENT: u32 = 2;

    RedrawWindow(
        hwnd,
        null(),
        null_mut(),
        RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW,
    );
    let Some(dir) = std::env::var_os("WGD_UI_SNAPSHOT_DIR") else {
        return;
    };
    // A window of another thread paints asynchronously.
    thread::sleep(Duration::from_millis(150));
    let mut rc: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rc);
    let (width, height) = (rc.right - rc.left, rc.bottom - rc.top);
    let screen = GetDC(null_mut());
    let dc = CreateCompatibleDC(screen);
    let bitmap = CreateCompatibleBitmap(screen, width, height);
    let old = SelectObject(dc, bitmap);
    PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT);
    SelectObject(dc, old);

    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    GetDIBits(
        dc,
        bitmap,
        0,
        height as u32,
        pixels.as_mut_ptr() as *mut c_void,
        &mut info,
        DIB_RGB_COLORS,
    );
    DeleteObject(bitmap);
    DeleteDC(dc);
    ReleaseDC(null_mut(), screen);

    let mut file = Vec::with_capacity(54 + pixels.len());
    file.extend(b"BM");
    file.extend((54 + pixels.len() as u32).to_le_bytes());
    file.extend([0u8; 4]);
    file.extend(54u32.to_le_bytes());
    file.extend(40u32.to_le_bytes());
    file.extend(width.to_le_bytes());
    file.extend(height.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(32u16.to_le_bytes());
    file.extend([0u8; 24]);
    file.extend(&pixels);
    let mode = if WITHOUT_DIRECT2D.load(Ordering::Relaxed) {
        "gdi-"
    } else {
        ""
    };
    std::fs::write(Path::new(&dir).join(format!("{mode}{name}.bmp")), file).unwrap();
}

unsafe fn item_checked(state: &WindowState, position: usize) -> bool {
    use windows_sys::Win32::UI::Controls::LVM_GETITEMSTATE;
    let image = SendMessageW(
        state.controls().listview,
        LVM_GETITEMSTATE,
        position,
        LVIS_STATEIMAGEMASK as LPARAM,
    );
    image >> 12 == 2
}

unsafe fn set_filter(state: &WindowState, text: &str, kind_index: usize) {
    let c = state.controls();
    SendMessageW(c.cmb_filter, CB_SETCURSEL, kind_index, 0);
    let wide = to_wide(text);
    SetWindowTextW(c.edt_filter, wide.as_ptr());
    state.on_filter_changed();
}

unsafe fn find_dialog(main: HWND, class: &str) -> HWND {
    let class = to_wide(class);
    FindWindowExW(main, null_mut(), class.as_ptr(), null())
}

/// Runs `open`, which blocks in a dialog, while a helper thread looks at the dialog and closes it.
/// A failed check also closes it, because `open` would wait forever.
unsafe fn with_dialog(
    state: &WindowState,
    class: &'static str,
    open: impl FnOnce(),
    look: impl FnOnce(HWND, HWND) + Send + 'static,
) {
    let main = state.hwnd.get() as isize;
    let helper = thread::spawn(move || {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let main = main as HWND;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let card = find_dialog(main, class);
            if !card.is_null() && IsWindowVisible(card) != 0 {
                let looked = catch_unwind(AssertUnwindSafe(|| look(main, card)));
                if let Err(failure) = looked {
                    while IsWindow(card) != 0 {
                        for class in [class, "WgdPromptCard"] {
                            PostMessageW(find_dialog(main, class), WM_CLOSE, 0, 0);
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                    resume_unwind(failure);
                }
                if IsWindow(card) != 0 {
                    PostMessageW(card, WM_CLOSE, 0, 0);
                }
                return;
            }
            assert!(Instant::now() < deadline, "{class} did not open");
            thread::sleep(Duration::from_millis(10));
        }
    });
    open();
    helper.join().unwrap();
    assert!(!state.has_modal() && find_dialog(state.hwnd.get(), class).is_null());
}

/// `install` is the expected state of the install button, or `None` if there is none.
unsafe fn exercise_dialog(
    state: &WindowState,
    name: &'static str,
    install: Option<bool>,
    open: impl FnOnce(),
) {
    with_dialog(state, "WgdDialogClass", open, move |main, card| {
        snapshot(main, name);
        let button = GetDlgItem(card, dialogs::IDD_INSTALL as i32);
        let enabled = (!button.is_null()).then(|| IsWindowEnabled(button) != 0);
        assert_eq!(enabled, install, "{name}");
        stays_inside(card, main, name);
        // A command from a control behind the dialog does nothing.
        SendMessageW(main, WM_COMMAND, IDC_VIEW_MAP, 0);
        assert_eq!(IsWindowVisible(GetDlgItem(main, IDC_MAP as i32)), 0);
    });
}

unsafe fn stays_inside(card: HWND, main: HWND, what: &str) {
    let (mut a, mut b): (RECT, RECT) = std::mem::zeroed();
    GetWindowRect(card, &mut a);
    GetWindowRect(main, &mut b);
    let inside = a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom;
    assert!(inside, "{what} is not inside of the window");
}

/// Only the action button accepts. Escape, closing, and Enter on the first focus do not.
unsafe fn answer_questions(state: &WindowState) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDNO, IDYES};
    for (command, expected) in [
        (IDYES, Answer::Accepted),
        (IDNO, Answer::Declined),
        (IDCANCEL, Answer::Dismissed),
        (0, Answer::Dismissed),
    ] {
        let answer = Cell::new(None);
        let ask = || {
            let text = "This cannot be undone.";
            answer.set(Some(state.ask(
                "Sure?",
                text,
                Tone::Warning,
                "Do it",
                "Cancel",
            )));
        };
        with_dialog(state, "WgdPromptCard", ask, move |main, card| {
            if command == IDYES {
                snapshot(main, "prompt");
            }
            if command != 0 {
                PostMessageW(card, WM_COMMAND, command as WPARAM, 0);
                while IsWindow(card) != 0 {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        assert_eq!(answer.get(), Some(expected));
    }
}

/// Visits every stop. The card must be inside of the window and must not cover a small target.
unsafe fn take_the_tour(state: &WindowState, prefix: &'static str) {
    let view = state.view.get();
    let tour = || state.on_command(IDC_BTN_TUTORIAL);
    with_dialog(state, "WgdTourCard", tour, move |main, card| {
        let mut titles = Vec::new();
        while IsWindow(card) != 0 && titles.len() < 40 {
            let title = window_text(card);
            stays_inside(card, main, &title);
            snapshot(main, &format!("{prefix}-{:02}", titles.len() + 1));
            titles.push(title);
            SendMessageW(card, WM_COMMAND, tour::IDD_NEXT, 0);
        }
        assert_eq!(titles.len(), tour::stop_count(), "{titles:?}");
        // The loop of the card waits for a posted message before it looks if the card is gone.
        PostMessageW(main, WM_NULL, 0, 0);
    });
    assert_eq!(state.view.get(), view);
    assert_eq!(state.marked_menu.get(), None);

    with_dialog(state, "WgdTourCard", tour, |_, card| {
        SendMessageW(card, modal::WM_OUTSIDE_CLICK, 3, 0);
        assert_eq!(window_text(card), "Tutorial: Tools menu");
        for (id, title) in [
            (IDC_BTN_SCAN, "Step 1: Scan"),
            (IDC_LISTVIEW, "Step 2: Look at the list"),
            (IDC_VIEW_MAP, "Two pages"),
        ] {
            let main = windows_sys::Win32::UI::WindowsAndMessaging::GetParent(card);
            let mut rc: RECT = std::mem::zeroed();
            GetWindowRect(GetDlgItem(main, id as i32), &mut rc);
            let mut at = POINT {
                x: rc.left + 8,
                y: rc.top + 8,
            };
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(main, &mut at);
            let at = (at.y as u16 as LPARAM) << 16 | at.x as u16 as LPARAM;
            SendMessageW(card, modal::WM_OUTSIDE_CLICK, 0, at);
            assert_eq!(window_text(card), format!("Tutorial: {title}"));
        }
    });
    assert!(!state.busy.get(), "a click in the tour started a scan");
    assert_eq!(state.view.get(), view);
}

/// Measures the fixture profile, opens a folder, and goes back, all with the keyboard.
unsafe fn explore_the_map(state: &WindowState, fixture: &Fixture) {
    let c = state.controls();
    let press = |key: u16| SendMessageW(c.map, WM_KEYDOWN, key as WPARAM, 0);
    state.show_view(View::Map);
    assert_ne!(IsWindowVisible(c.map), 0);
    assert_eq!(IsWindowVisible(c.listview), 0);
    set_text(c.cmb_radar, &fixture.0.join("profile").to_string_lossy());
    state.start_map();
    assert!(state.busy.get());
    pump_until("disk map", || !state.busy.get());
    assert!(window_text(c.map).ends_with(r"profile, 391.6 KB"));
    assert_eq!(IsWindowEnabled(c.btn_map_up), 0);
    press(VK_RETURN);
    assert!(window_text(c.map).starts_with("Disk Map of Cache,"));
    assert_ne!(IsWindowEnabled(c.btn_map_up), 0);
    snapshot(state.hwnd.get(), "map-light");
    press(VK_BACK);
    assert!(window_text(c.map).ends_with(r"profile, 391.6 KB"));
    assert_eq!(state.rows.borrow().len(), sample_rows().len());

    // The new map has another order than the saved one, but the user stays in the same folder.
    let folder = fixture.0.join("profile");
    let measure = || {
        let live = LiveMap::default();
        measure_disk_map(&folder, false, &AtomicBool::new(false), &live, None, |_| {})
    };
    let saved_at = Some("2026-01-02T03:04:05".to_string());
    let saved = DiskMap {
        saved_at,
        ..measure()
    };
    state.map.show_saved(state, saved);
    snapshot(state.hwnd.get(), "map-saved");
    press(VK_RETURN);
    std::fs::create_dir(folder.join("Larger")).unwrap();
    std::fs::write(folder.join(r"Larger\x.bin"), vec![0u8; 900_000]).unwrap();
    state.map.finish(state, Some(measure()));
    assert!(window_text(c.map).starts_with("Disk Map of Cache,"));
    assert!(state.map.saved_at().is_none());
    std::fs::remove_dir_all(folder.join("Larger")).unwrap();
    press(VK_BACK);
    state.map.finish(state, Some(measure()));
    assert!(window_text(c.map).ends_with(r"profile, 391.6 KB"));
    state.show_view(View::Clean);
}

/// Visible child windows must not cover each other. A combo box reports its closed size.
unsafe fn controls_do_not_overlap(state: &WindowState, what: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetDlgCtrlID, GetWindow, GW_CHILD, GW_HWNDNEXT,
    };
    let mut client: RECT = std::mem::zeroed();
    GetWindowRect(state.hwnd.get(), &mut client);
    let mut seen: Vec<(i32, RECT)> = Vec::new();
    let mut child = GetWindow(state.hwnd.get(), GW_CHILD);
    while !child.is_null() {
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(child, &mut rc);
        let empty = rc.right <= rc.left || rc.bottom <= rc.top;
        // A thin scroll bar covers the native bar of its control on purpose.
        let is_bar = win::class_name(child) == scroll::BAR_CLASS;
        if IsWindowVisible(child) != 0 && !empty && !is_bar {
            let id = GetDlgCtrlID(child);
            assert!(
                rc.left >= client.left && rc.right <= client.right && rc.bottom <= client.bottom,
                "{what}: control {id} is outside of the window"
            );
            for (other, o) in &seen {
                let apart = rc.right <= o.left
                    || o.right <= rc.left
                    || rc.bottom <= o.top
                    || o.bottom <= rc.top;
                assert!(apart, "{what}: controls {id} and {other} overlap");
            }
            seen.push((id, rc));
        }
        child = GetWindow(child, GW_HWNDNEXT);
    }
    assert!(seen.len() > 8, "{what}: only {} controls", seen.len());
}

/// The colors that `hwnd` really has on the screen at the moment, without a new paint.
unsafe fn shown_pixels(hwnd: HWND) -> Vec<u32> {
    use windows_sys::Win32::Graphics::Gdi::GetPixel;
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut rc);
    let screen = GetDC(null_mut());
    let dc = CreateCompatibleDC(screen);
    let bitmap = CreateCompatibleBitmap(screen, rc.right, rc.bottom);
    let old = SelectObject(dc, bitmap);
    let source = GetDC(hwnd);
    BitBlt(dc, 0, 0, rc.right, rc.bottom, source, 0, 0, SRCCOPY);
    ReleaseDC(hwnd, source);
    let points = (0..rc.bottom).flat_map(|y| (0..rc.right).map(move |x| (x, y)));
    let pixels = points.map(|(x, y)| GetPixel(dc, x, y)).collect();
    SelectObject(dc, old);
    DeleteObject(bitmap);
    DeleteDC(dc);
    ReleaseDC(null_mut(), screen);
    pixels
}

/// The list of a combo box must not slide in, because its frame shows other parts of the window.
unsafe fn open_the_filter(state: &WindowState) {
    use windows_sys::Win32::UI::Controls::{GetComboBoxInfo, COMBOBOXINFO};
    let combo = state.controls().cmb_filter;
    let mut info: COMBOBOXINFO = std::mem::zeroed();
    info.cbSize = size_of::<COMBOBOXINFO>() as u32;
    GetComboBoxInfo(combo, &mut info);
    for _ in 0..2 {
        let start = Instant::now();
        SendMessageW(combo, CB_SHOWDROPDOWN, 1, 0);
        // The slide of Windows takes 200 ms and blocks.
        let time = start.elapsed();
        assert!(time < Duration::from_millis(120), "opened in {time:?}");
        assert_ne!(IsWindowVisible(info.hwndList), 0);
        SendMessageW(combo, CB_SHOWDROPDOWN, 0, 0);
        assert_eq!(IsWindowVisible(info.hwndList), 0);
    }
    // A new layout moves the closed list, which must stay closed.
    state.layout();
    assert_eq!(IsWindowVisible(info.hwndList), 0);
}

/// The list and the page stop drawing during a change, and must draw again after it.
unsafe fn change_without_a_flash(state: &WindowState) {
    let list = state.controls().listview;
    for (view, visible) in [(View::Map, false), (View::Clean, true)] {
        state.show_view(view);
        assert!(!state.covered.get());
        state.toggle_group(Group::Developer);
        state.toggle_group(Group::Developer);
        assert_eq!(IsWindowVisible(list) != 0, visible);
    }
    let cover = state.cover().unwrap();
    assert!(state.cover().is_none(), "only one cover at a time");
    drop(cover);
    assert!(!state.covered.get());
    snapshot(state.hwnd.get(), "after-changes");
}

/// The tooltip of a row sends the same messages to the list as the column header.
unsafe fn show_a_tooltip(state: &WindowState) {
    use windows_sys::Win32::UI::Controls::{
        LVM_GETTOOLTIPS, TTF_ABSOLUTE, TTF_TRACK, TTM_ADDTOOLW, TTM_DELTOOLW, TTM_TRACKACTIVATE,
        TTM_TRACKPOSITION, TTTOOLINFOW,
    };
    let list = state.controls().listview;
    let tooltip = SendMessageW(list, LVM_GETTOOLTIPS, 0, 0) as HWND;
    let mut text = to_wide("Name of the item\r\nIts folder");
    let mut tool: TTTOOLINFOW = std::mem::zeroed();
    tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
    tool.uFlags = TTF_TRACK | TTF_ABSOLUTE;
    tool.hwnd = list;
    tool.uId = 4711;
    tool.lpszText = text.as_mut_ptr();
    let tool = &tool as *const _ as LPARAM;
    assert_ne!(SendMessageW(tooltip, TTM_ADDTOOLW, 0, tool), 0);
    let corner = -19_000i16 as u16 as LPARAM;
    SendMessageW(tooltip, TTM_TRACKPOSITION, 0, corner << 16 | corner);
    SendMessageW(tooltip, TTM_TRACKACTIVATE, 1, tool);
    RedrawWindow(tooltip, null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
    let colors: HashSet<u32> = shown_pixels(tooltip).into_iter().collect();
    SendMessageW(tooltip, TTM_TRACKACTIVATE, 0, tool);
    SendMessageW(tooltip, TTM_DELTOOLW, 0, tool);
    assert!(colors.len() > 2, "the tooltip has no text: {colors:?}");
}

/// Clicks the action button of a question.
unsafe fn accept_prompt(card: HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IDYES;
    PostMessageW(card, WM_COMMAND, IDYES as WPARAM, 0);
    while IsWindow(card) != 0 {
        thread::sleep(Duration::from_millis(5));
    }
}

/// Waits for a card that another card opened.
unsafe fn next_card(main: HWND, class: &str) -> HWND {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let card = find_dialog(main, class);
        if !card.is_null() && IsWindowVisible(card) != 0 {
            return card;
        }
        assert!(Instant::now() < deadline, "{class} did not open");
        thread::sleep(Duration::from_millis(5));
    }
}

unsafe fn wait_closed(card: HWND) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while IsWindow(card) != 0 {
        assert!(Instant::now() < deadline, "the card stays open");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Turns a rule off, makes a new one in the form, and changes a built-in one.
unsafe fn edit_the_rules(state: &WindowState) {
    use super::rule_editor::test_ids as form;
    use super::rules_window::test_ids as list;
    let store = state.rule_store();
    let find = |id: &str| {
        let rules = store.load().unwrap();
        rules.into_iter().find(|e| e.rule.id == id)
    };
    state.scan_rules.set(store.fingerprint());
    assert!(!state.rules_changed());

    let show = || super::rules_window::show(state);
    with_dialog(state, "WgdRulesClass", show, |main, card| {
        snapshot(main, "rules");
        stays_inside(card, main, "rules");
        let item = |id: usize| GetDlgItem(card, id as i32);
        let press = |id: usize| PostMessageW(card, WM_COMMAND, id, 0);
        set_text(item(list::SEARCH), "windows-user-temp");
        // A heading and one rule.
        SendMessageW(item(list::LIST), WM_KEYDOWN, 0x20, 0);
        assert_ne!(
            IsWindowEnabled(item(list::RESET)),
            0,
            "the switch changed the rule"
        );
        press(list::EDIT);
        let editor = next_card(main, "WgdRuleEditorClass");
        let panel = GetDlgItem(editor, form::PANEL as i32);
        let field = |id: usize| GetDlgItem(panel, id as i32);
        snapshot(main, "rule-built-in");
        // One hour in a temporary folder.
        SendMessageW(field(form::AGE), CB_SETCURSEL, 1, 0);
        let changed = form::AGE | (CBN_SELCHANGE as usize) << 16;
        SendMessageW(panel, WM_COMMAND, changed, field(form::AGE) as LPARAM);
        assert!(window_text(field(form::AGE + 1)).contains("installers"));
        set_text(field(form::KEEP), r"%TEMP%\keep-me");
        PostMessageW(editor, WM_COMMAND, form::SAVE, 0);
        wait_closed(editor);

        press(list::NEW);
        let editor = next_card(main, "WgdRuleEditorClass");
        let panel = GetDlgItem(editor, form::PANEL as i32);
        let field = |id: usize| GetDlgItem(panel, id as i32);
        stays_inside(editor, main, "rule");
        set_text(field(form::NAME), "Test Cache");
        set_text(field(form::TARGETS), r"%WINDIR%\System32");
        SendMessageW(editor, WM_COMMAND, form::SAVE, 0);
        assert_ne!(IsWindow(editor), 0, "a protected folder was saved");
        assert!(window_text(field(form::TARGETS + 1)).contains("wgd never cleans"));
        SendMessageW(editor, WM_COMMAND, form::ADVANCED, 0);
        snapshot(main, "rule-new");
        set_text(field(form::TARGETS), r"%USERPROFILE%\Cache\big");
        PostMessageW(editor, WM_COMMAND, form::TEST, 0);
        let result = next_card(main, "WgdDialogClass");
        snapshot(main, "rule-test");
        PostMessageW(result, WM_CLOSE, 0, 0);
        wait_closed(result);
        PostMessageW(editor, WM_COMMAND, form::SAVE, 0);
        wait_closed(editor);
        snapshot(main, "rules-changed");
    });

    let temp = find("windows-user-temp").unwrap();
    assert!(!temp.is_own() && !temp.rule.enabled);
    assert_eq!(temp.rule.min_age_hours, 1);
    assert!(temp.rule.exclude.contains(&r"%TEMP%\keep-me".to_string()));
    let own = find("my-test-cache").unwrap();
    assert!(own.is_own() && own.rule.enabled);
    assert_eq!((own.rule.name.as_str(), own.rule.tier), ("Test Cache", 2));
    assert_eq!(own.rule.targets, [r"%USERPROFILE%\Cache\big"]);

    // No cleanup from results of the old rules.
    let clean = || state.start_clean();
    with_dialog(state, "WgdPromptCard", clean, |_, card| {
        assert_eq!(window_text(card), "These results are old");
    });
    assert!(state.old_scan_note().is_some() && !state.busy.get());
    state.old_scan.replace(None);
    state.scan_rules.set(store.fingerprint());
    state.update_activity();
}

/// Pictures of My Rules and of both forms, for each theme and size.
const PICKER: &str = "WgdPickerClass";

unsafe fn press_button(card: HWND, button: usize) {
    SendMessageW(card, WM_COMMAND, picker::IDK_BUTTON + button, 0);
}

unsafe fn press_space(card: HWND, row: usize) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SPACE;
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_VKEYTOITEM;
    let list = GetDlgItem(card, picker::IDK_LIST as i32);
    SendMessageW(
        card,
        WM_VKEYTOITEM,
        VK_SPACE as usize | row << 16,
        list as LPARAM,
    );
}

/// The text of a row for a screen reader.
unsafe fn row_text(card: HWND, row: usize) -> String {
    use windows_sys::Win32::UI::WindowsAndMessaging::{LB_GETTEXT, LB_GETTEXTLEN};
    let list = GetDlgItem(card, picker::IDK_LIST as i32);
    let length = SendMessageW(list, LB_GETTEXTLEN, row, 0);
    assert!(length >= 0, "no row {row}");
    let mut text = vec![0u16; length as usize + 1];
    SendMessageW(list, LB_GETTEXT, row, text.as_mut_ptr() as LPARAM);
    String::from_utf16_lossy(&text[..length as usize])
}

unsafe fn button_works(card: HWND, button: usize) -> bool {
    IsWindowEnabled(GetDlgItem(card, (picker::IDK_BUTTON + button) as i32)) != 0
}

unsafe fn buttons_do_not_overlap(card: HWND) {
    let mut end = i32::MIN;
    let ids = (picker::IDK_BUTTON..picker::IDK_BUTTON + 4).chain([IDCANCEL as usize]);
    for id in ids {
        let button = GetDlgItem(card, id as i32);
        if !button.is_null() {
            let mut rc: RECT = std::mem::zeroed();
            GetWindowRect(button, &mut rc);
            assert!(rc.left > end, "{}", window_text(button));
            end = rc.right;
        }
    }
}

/// Selects one of three folders. The choice stays for the next scan until the folder is gone.
unsafe fn choose_a_part(state: &WindowState, fixture: &Fixture, prefix: &str) {
    let before = state.rows.replace(Vec::new());
    let models = fixture.0.join(r"profile\Models");
    for (name, size) in [("large", 9000), ("middle", 5000), ("small", 2000)] {
        std::fs::create_dir_all(models.join(name)).unwrap();
        std::fs::write(models.join(name).join("x.bin"), vec![1u8; size]).unwrap();
    }
    // The rule must exist, or wgd forgets the choice.
    let id = "huggingface-models";
    let found = || ScanItem {
        rule_id: id.into(),
        name: "Models".into(),
        category: "AI".into(),
        delete_root_dirs: false,
        files: 3,
        ..scan_item(2, &[(models.to_str().unwrap(), 16_000)])
    };
    let show = |item: ScanItem| {
        let report = ScanReport {
            items: vec![item],
            wsl_reports: Vec::new(),
            covered_paths: HashSet::new(),
            elapsed_ms: 1,
            is_elevated: false,
            profile_name: "test".into(),
            warnings: Vec::new(),
            canceled: false,
        };
        state.scan_rules.set(state.rule_store().fingerprint());
        state.show_scan_report(report, None);
    };
    let first = || {
        let rows = state.rows.borrow();
        let row = &rows[0];
        (row.checked, row.bytes, row.paths.clone(), row.note())
    };
    show(found());
    assert!(!first().0);
    let open = || {
        state.choose_parts(0);
        pump_until("parts", || !state.busy.get());
    };
    let name = format!("{prefix}parts");
    with_dialog(state, PICKER, open, move |main, card| {
        assert_eq!(window_text(card), "What to clean: Models");
        assert!(row_text(card, 0).starts_with("large, selected, 8.8 KB"));
        press_button(card, 2);
        assert!(!button_works(card, 0), "nothing is selected");
        press_space(card, 1);
        assert!(row_text(card, 1).starts_with("middle, selected"));
        buttons_do_not_overlap(card);
        snapshot(main, &name);
        press_button(card, 0);
    });
    let part = vec![models.join("middle")];
    let (checked, bytes, paths, note) = first();
    assert_eq!((checked, bytes, &paths), (true, 5000, &part));
    assert!(
        note.contains("Only what you chose, 10.7 KB stays."),
        "{note}"
    );
    let stored = UserState::load_settings(&state.state_dir).choices;
    let mark = state.rule_marks()[id].clone();
    assert_eq!(stored.part(id, &mark), part);

    // Closing the card without a click changes nothing.
    with_dialog(state, PICKER, open, |_, card| {
        assert!(row_text(card, 0).starts_with("large, not selected"));
        press_button(card, 1);
    });
    assert_eq!(first().1, 5000);

    // Hiding the item hides all of it, not only the part.
    assert_eq!(
        state.rows.borrow()[0].all_paths(),
        std::slice::from_ref(&models)
    );

    // The next scan does not find the part, so the rest is not selected.
    show(found());
    assert_eq!((first().0, first().1), (false, 16_000));
    assert!(state.choices.borrow().part(id, &mark).is_empty());

    std::fs::remove_dir_all(&models).unwrap();
    state.rows.replace(before);
    state.fill_filter_list();
    state.rebuild_list(None);
}

/// Moves one large file and the extra copy of another one to the bin of the test.
unsafe fn clean_chosen_files(state: &WindowState, fixture: &Fixture, prefix: &str) {
    let home = fixture.0.join("profile");
    let folder = home.join("Downloads");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(home.join("Documents")).unwrap();
    std::fs::write(folder.join("setup.iso"), vec![1u8; 70_000]).unwrap();
    std::fs::write(folder.join("film.mkv"), vec![2u8; 60_000]).unwrap();
    std::fs::write(folder.join("film copy.mkv"), vec![2u8; 60_000]).unwrap();
    std::fs::write(home.join(r"Documents\film.mkv"), vec![2u8; 60_000]).unwrap();
    let dry_run = |on: bool| {
        let check = if on { BST_CHECKED as WPARAM } else { 0 };
        SendMessageW(state.controls().chk_dry_run, BM_SETCHECK, check, 0);
        state.sync_dry_run();
    };
    let accept_next = |main: HWND, title: &str, accept: bool| {
        let card = next_card(main, "WgdPromptCard");
        assert_eq!(window_text(card), title);
        if accept {
            accept_prompt(card);
        } else {
            PostMessageW(card, WM_CLOSE, 0, 0);
        }
        wait_closed(card);
    };
    let wait = || pump_until("files", || !state.busy.get() && !state.has_modal());

    let large = || {
        state.find_large_files(vec![folder.clone()], 65_000);
        wait();
    };
    let name = format!("{prefix}large-files");
    with_dialog(state, PICKER, large, move |main, card| {
        let text = row_text(card, 0);
        let expected = "setup.iso, not selected, 68.4 KB, changed today";
        assert!(text.starts_with(expected), "{text}");
        assert!(!button_works(card, 0));
        press_space(card, 0);
        snapshot(main, &name);
        buttons_do_not_overlap(card);
        PostMessageW(card, WM_COMMAND, picker::IDK_BUTTON, 0);
        accept_next(main, "Preview", false);
    });
    assert!(folder.join("setup.iso").exists(), "only a preview");

    dry_run(false);
    let same = || {
        state.find_duplicates(vec![folder.clone(), home.join("Documents")], 50_000);
        wait();
    };
    let name = format!("{prefix}duplicates");
    with_dialog(state, PICKER, same, move |main, card| {
        assert!(row_text(card, 0).contains(", 3 copies, 117.2 KB extra"));
        assert!(
            row_text(card, 1).contains(", protected"),
            "{}",
            row_text(card, 1)
        );
        press_space(card, 1);
        assert!(!button_works(card, 0), "the protected copy cannot go");
        press_button(card, 1);
        assert!(
            row_text(card, 2).contains(", selected") && row_text(card, 3).contains(", selected")
        );
        press_space(card, 3);
        snapshot(main, &name);
        buttons_do_not_overlap(card);
        PostMessageW(card, WM_COMMAND, picker::IDK_BUTTON, 0);
        accept_next(main, "Start the cleanup?", true);
        accept_next(main, "Cleanup complete", false);
    });
    assert!(home.join(r"Documents\film.mkv").exists());
    let left = ["film.mkv", "film copy.mkv"].map(|n| folder.join(n).exists());
    assert_eq!(left.iter().filter(|exists| **exists).count(), 1);

    // The copy changes after the search, so the file stays.
    let large = [&folder.join("setup.iso"), &folder.join("film.mkv")];
    std::fs::write(large[1], vec![3u8; 70_000]).unwrap();
    let item = ScanItem::for_file("duplicate-file", large[0].clone(), 70_000);
    let copies = vec![(large[0].clone(), large[1].clone())];
    let clean = || {
        state.clean_items(vec![item], false, copies);
        wait();
    };
    let runs = load_cleanup_reports(&state.state_dir).len();
    with_dialog(state, "WgdPromptCard", clean, move |main, card| {
        accept_prompt(card);
        wait_closed(card);
        accept_next(main, "Nothing was moved", false);
    });
    assert!(large[0].exists());
    assert_eq!(load_cleanup_reports(&state.state_dir).len(), runs);

    let undo = || {
        state.on_command(IDM_UNDO);
        wait();
    };
    with_dialog(state, "WgdPromptCard", undo, move |main, card| {
        accept_prompt(card);
        wait_closed(card);
        accept_next(main, "Undo complete", false);
    });
    assert!(folder.join("film copy.mkv").exists());
    dry_run(true);
    state.summary.set_outcome(None);
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::remove_dir_all(home.join("Documents")).unwrap();
}

/// Compares a changed copy of a measurement with the last one.
unsafe fn see_what_grew(state: &WindowState, fixture: &Fixture, prefix: &str) {
    let root = fixture.0.join("profile");
    let files = |state: &WindowState| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&state.state_dir).unwrap().flatten();
        let is_size = |p: &PathBuf| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.starts_with("wgd-size-")
        };
        entries.map(|e| e.path()).filter(is_size).collect()
    };
    for file in files(state) {
        std::fs::remove_file(file).unwrap();
    }
    set_text(state.controls().cmb_radar, &root.to_string_lossy());
    with_dialog(
        state,
        "WgdPromptCard",
        || state.show_changes(),
        |_, card| {
            assert_eq!(window_text(card), "What Grew");
        },
    );
    state.start_map();
    pump_until("disk map", || !state.busy.get());
    let saved = files(state);
    assert_eq!(saved.len(), 1);
    // An older measurement of the same folder, when it was smaller.
    let name = saved[0].file_name().unwrap().to_string_lossy().into_owned();
    let key = name.rsplitn(3, '-').nth(2).unwrap().to_string();
    let path = serde_json::to_string(&root).unwrap();
    const GB: u64 = 1 << 30;
    let write = |stamp: &str, large: u64, gone: u64| {
        let nodes = format!(
            r#"["Cache",{},[["big",{large},[]]]],["Gone",{gone},[]]"#,
            large + 1000
        );
        let text = format!(
            r#"{{"path":{path},"root":["",{},[{nodes}]]}}"#,
            large + gone + 1000
        );
        std::fs::write(state.state_dir.join(format!("{key}-{stamp}.json")), text).unwrap();
    };
    std::fs::remove_file(&saved[0]).unwrap();
    write("20260101-080000", GB, 0);
    write("20260110-080000", GB, 2 * GB);
    write("20260120-080000", 4 * GB, 0);

    let name = format!("{prefix}changes");
    with_dialog(
        state,
        PICKER,
        || state.show_changes(),
        move |main, card| {
            // About a week before the last one.
            let text = row_text(card, 0);
            assert!(
                text.starts_with(r"Cache\big, +3.00 GB, 1.00 GB before"),
                "{text}"
            );
            assert!(row_text(card, 1).starts_with("Gone, -2.00 GB"));
            snapshot(main, &name);
            let combo = GetDlgItem(card, picker::IDK_COMBO as i32);
            SendMessageW(combo, CB_SETCURSEL, 1, 0);
            let changed = picker::IDK_COMBO | (CBN_SELCHANGE as usize) << 16;
            SendMessageW(card, WM_COMMAND, changed, combo as LPARAM);
            buttons_do_not_overlap(card);
            press_button(card, 0);
        },
    );
    let map = state.controls().map;
    let title = window_text(map);
    assert!(title.starts_with("Disk Map of big,"), "{title}");
    controls_do_not_overlap(state, "map after the changes");
    for file in files(state) {
        std::fs::remove_file(file).unwrap();
    }
    state.show_view(View::Clean);
}

unsafe fn look_at_windows_and_the_history(state: &WindowState, prefix: &str) {
    use crate::core::windows_space::Kind as Part;
    let space = |kind, bytes| WindowsSpace {
        kind,
        bytes,
        at_least: false,
        packages: (kind == Part::ComponentStore).then_some(5),
    };
    const GB: u64 = 1 << 30;
    let found = vec![
        space(Part::OldWindows, Some(21 * GB)),
        space(Part::Hibernation, Some(12 * GB)),
        space(Part::PageFile, Some(8 * GB)),
        space(Part::ComponentStore, Some(5 * GB)),
        space(Part::RestorePoints, None),
    ];
    let name = format!("{prefix}windows-space");
    let open = || state.show_windows_space(Some(found));
    with_dialog(state, PICKER, open, move |main, card| {
        assert!(row_text(card, 4).contains("Needs administrator"));
        let list = GetDlgItem(card, picker::IDK_LIST as i32);
        SendMessageW(
            list,
            windows_sys::Win32::UI::WindowsAndMessaging::LB_SETCURSEL,
            1,
            0,
        );
        let changed = picker::IDK_LIST | 1 << 16;
        SendMessageW(card, WM_COMMAND, changed, list as LPARAM);
        let button = GetDlgItem(card, picker::IDK_BUTTON as i32);
        assert_eq!(window_text(button), "Turn Off Hibernation");
        snapshot(main, &name);
        // With Preview only on, wgd only shows the command.
        PostMessageW(card, WM_COMMAND, picker::IDK_BUTTON, 0);
        let card = next_card(main, "WgdPromptCard");
        assert_eq!(window_text(card), "Preview");
        assert!(window_text(GetDlgItem(card, 100)).contains("powercfg.exe /hibernate off"));
        PostMessageW(card, WM_CLOSE, 0, 0);
        wait_closed(card);
    });

    let name = format!("{prefix}history");
    let open = || state.on_command(IDM_HISTORY);
    with_dialog(state, PICKER, open, move |main, card| {
        let list = GetDlgItem(card, picker::IDK_LIST as i32);
        let top = || {
            use windows_sys::Win32::UI::WindowsAndMessaging::LB_GETTOPINDEX;
            SendMessageW(list, LB_GETTOPINDEX, 0, 0)
        };
        assert_eq!(top(), 0, "the first row is visible");
        let before = row_text(card, 1);
        assert!(
            row_text(card, 0).contains(", closed"),
            "{}",
            row_text(card, 0)
        );
        press_space(card, 0);
        assert!(row_text(card, 0).contains(", open"));
        assert_ne!(row_text(card, 1), before);
        assert_eq!(top(), 0, "the opened run stays in its place");
        stays_inside(card, main, "history");
        snapshot(main, &name);
        press_space(card, 0);
        assert_eq!(row_text(card, 1), before);
    });
}

unsafe fn picture_the_rules(state: &WindowState, suffix: &'static str) {
    use super::rule_editor::test_ids as form;
    use super::rules_window::test_ids as list;
    use windows_sys::Win32::UI::WindowsAndMessaging::{SB_PAGEDOWN, WM_VSCROLL};
    let show = || super::rules_window::show(state);
    with_dialog(state, "WgdRulesClass", show, move |main, card| {
        let picture = |name: &str| snapshot(main, &format!("{name}-{suffix}"));
        picture("rules");
        stays_inside(card, main, "rules");
        set_text(GetDlgItem(card, list::SEARCH as i32), "windows-user-temp");
        for (button, name) in [(list::EDIT, "rule-built-in"), (list::NEW, "rule-new")] {
            PostMessageW(card, WM_COMMAND, button, 0);
            let editor = next_card(main, "WgdRuleEditorClass");
            stays_inside(editor, main, name);
            picture(name);
            if button == list::NEW {
                let panel = GetDlgItem(editor, form::PANEL as i32);
                SendMessageW(panel, WM_COMMAND, form::ADVANCED, 0);
                // More often than necessary: the frames must stay at the end.
                for _ in 0..12 {
                    SendMessageW(panel, WM_VSCROLL, SB_PAGEDOWN as WPARAM, 0);
                }
                picture("rule-end");
            }
            PostMessageW(editor, WM_CLOSE, 0, 0);
            wait_closed(editor);
        }
    });
}

/// The list remembers what the user selects, until the rule changes. Uses the rule "my-test-cache"
/// of `edit_the_rules`.
unsafe fn remember_the_selection(state: &WindowState) {
    let before = state.rows.replace(Vec::new());
    let id = "my-test-cache";
    let show = || {
        let item = ScanItem {
            rule_id: id.into(),
            name: "Test Cache".into(),
            category: "Custom".into(),
            ..scan_item(2, &[(r"C:\synthetic\test-cache", 4096)])
        };
        let report = ScanReport {
            items: vec![item],
            wsl_reports: Vec::new(),
            covered_paths: HashSet::new(),
            elapsed_ms: 1,
            is_elevated: false,
            profile_name: "test".into(),
            warnings: Vec::new(),
            canceled: false,
        };
        state.open_groups.replace(Vec::new());
        state.scan_rules.set(state.rule_store().fingerprint());
        state.show_scan_report(report, None);
    };
    let first = || {
        let rows = state.rows.borrow();
        (rows[0].checked, rows[0].note())
    };
    let stored = || UserState::load_settings(&state.state_dir).choices;

    show();
    assert!(!first().0, "an item to review is not selected at first");
    assert_eq!(state.lines.borrow().len(), 1, "the group is closed");
    state.toggle_group(state.rows.borrow()[0].group);
    set_item_checked(state.controls().listview, 1, true);
    assert!(first().0 && !stored().is_empty());

    // The next scan, also after a restart.
    state.choices.replace(stored());
    show();
    let (checked, note) = first();
    assert!(
        checked && note.starts_with("You selected this earlier."),
        "{note}"
    );
    assert_eq!(state.lines.borrow().len(), 2, "the group is open");
    assert_eq!(state.lines.borrow()[1], Line::Row(0));

    state.on_command(IDM_SELECT_DEFAULT);
    assert!(!first().0 && stored().is_empty());

    set_item_checked(state.controls().listview, 1, true);
    let store = state.rule_store();
    let find = || {
        let rules = store.load().unwrap();
        rules.into_iter().find(|e| e.rule.id == id).unwrap().rule
    };
    let old = find();
    let mut new = old.clone();
    new.targets.push(r"%LOCALAPPDATA%\Vendor\More".into());
    store.save_rule(&new, Some(&old), &state.ctx).unwrap();
    show();
    assert!(
        !first().0 && stored().is_empty(),
        "other folders need a new choice"
    );

    let never = || state.never_scan_row(0);
    with_dialog(state, "WgdPromptCard", never, |main, card| {
        assert_eq!(window_text(card), "Never scan this rule?");
        snapshot(main, "never-scan");
        accept_prompt(card);
    });
    assert!(!find().enabled);
    assert!(state.busy.get(), "a new scan starts");
    state.cancel_operation();
    pump_until("scan", || !state.busy.get());

    state.old_scan.replace(None);
    state.scan_rules.set(store.fingerprint());
    state.open_groups.replace(vec![Group::Developer]);
    state.rows.replace(before);
    state.fill_filter_list();
    state.rebuild_list(None);
}

#[test]
fn the_question_explains_the_difference_to_hiding() {
    let text = never_scan_question("Chrome", "Caches of Other Apps");
    for part in [
        "full rule",
        "only the paths",
        "Tools > My Rules",
        "other items",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!never_scan_question("Same", "Same").contains("other items"));
}

/// A saved scan is only for display, and the new one keeps what the user selected.
unsafe fn refresh_old_results(state: &WindowState) {
    let before = state.rows.replace(Vec::new());
    let report = |bytes: u64| {
        let item = |id: &str, tier: u8| ScanItem {
            rule_id: id.into(),
            name: format!("Item {id}"),
            category: "Apps".into(),
            files: 1,
            checked_default: tier == 1,
            ..scan_item(tier, &[(&format!(r"C:\synthetic\old\{id}"), bytes)])
        };
        ScanReport {
            items: vec![item("safe", 1), item("other", 1), item("review", 2)],
            wsl_reports: Vec::new(),
            covered_paths: HashSet::new(),
            elapsed_ms: 1,
            is_elevated: false,
            profile_name: "test".into(),
            warnings: Vec::new(),
            canceled: false,
        }
    };
    let time = "2026-01-02T03:04:05".to_string();
    state.show_scan_report(report(5000), Some(time));
    state.finish_operation();
    let activity = window_text(state.controls().activity);
    assert_eq!(
        activity,
        "Results from 2 Jan 2026, 03:04. Click Scan to refresh them."
    );
    with_dialog(
        state,
        "WgdPromptCard",
        || state.start_clean(),
        |main, card| {
            assert_eq!(window_text(card), "These results are old");
            snapshot(main, "old-results");
        },
    );
    assert!(!state.busy.get());

    let checks = || -> Vec<bool> { state.rows.borrow().iter().map(|r| r.checked).collect() };
    assert_eq!(checks(), [true, true, false]);
    {
        let mut rows = state.rows.borrow_mut();
        rows[1].checked = false;
        rows[2].checked = true;
    }
    let uid = state.rows.borrow()[1].uid;
    state.show_scan_report(report(7000), None);
    assert_eq!(checks(), [true, false, true]);
    assert_eq!(state.rows.borrow()[1].uid, uid);
    assert_eq!(state.rows.borrow()[1].bytes, 7000);
    assert!(state.old_scan_note().is_none());
    // A normal scan starts with the defaults again.
    state.show_scan_report(report(7000), None);
    assert_eq!(checks(), [true, true, false]);

    state.rows.replace(before);
    state.fill_filter_list();
    state.rebuild_list(None);
}

/// The complete way with real files of the fixture: preview, cleanup, Recycle Bin, and undo.
unsafe fn clean_and_undo(state: &WindowState, fixture: &Fixture) {
    let folder = fixture.0.join(r"profile\Review");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join(r"sub\a.bin"), vec![1u8; 5000]).unwrap();
    std::fs::write(folder.join("b.bin"), vec![2u8; 3000]).unwrap();
    let path = folder.to_string_lossy().into_owned();
    let item = ScanItem {
        rule_id: "fixture".into(),
        name: "Fixture".into(),
        delete_root_dirs: false,
        ..scan_item(2, &[(&path, 8000)])
    };
    let before = state.rows.replace(vec![UiRow {
        rule_id: "fixture".into(),
        paths: item.paths.clone(),
        checked: true,
        scan_item: Some(item),
        ..row(900, "Fixture", 2, 8000)
    }]);
    state.rebuild_list(None);

    state.on_command(IDC_BTN_CLEAN);
    pump_until("preview", || !state.busy.get());
    let status = || state.rows.borrow()[0].status.clone();
    assert_eq!(status(), "Would go to the Recycle Bin: 7.8 KB.");
    assert!(folder.join("b.bin").exists());

    let switch = state.controls().chk_dry_run;
    SendMessageW(switch, BM_SETCHECK, 0, 0);
    state.sync_dry_run();
    let clean = || state.on_command(IDC_BTN_CLEAN);
    with_dialog(state, "WgdPromptCard", clean, |main, card| {
        assert_eq!(window_text(card), "Start the cleanup?");
        snapshot(main, "clean-question");
        accept_prompt(card);
    });
    let wait = || pump_until("cleanup", || !state.busy.get());
    with_dialog(state, "WgdPromptCard", wait, |main, card| {
        assert_eq!(window_text(card), "Cleanup complete");
        snapshot(main, "clean-complete");
    });
    assert_eq!(status(), "Moved to the Recycle Bin: 7.8 KB.");
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

    let undo = || state.on_command(IDM_UNDO);
    with_dialog(state, "WgdPromptCard", undo, |_, card| {
        assert_eq!(window_text(card), "Undo the last cleanup?");
        accept_prompt(card);
    });
    let wait = || pump_until("undo", || !state.busy.get());
    with_dialog(state, "WgdPromptCard", wait, |_, card| {
        assert_eq!(window_text(card), "Undo complete");
    });
    assert_eq!(
        std::fs::read(folder.join(r"sub\a.bin")).unwrap().len(),
        5000
    );
    assert_eq!(std::fs::read(folder.join("b.bin")).unwrap().len(), 3000);
    with_dialog(state, "WgdPromptCard", undo, |_, card| {
        assert_eq!(window_text(card), "Nothing to undo");
    });
    empty_the_bin(state, &folder);
    std::fs::remove_dir_all(&folder).unwrap();

    SendMessageW(switch, BM_SETCHECK, BST_CHECKED as WPARAM, 0);
    state.sync_dry_run();
    state.summary.set_outcome(None);
    state.rows.replace(before);
    state.rebuild_list(None);
}

/// The bin already has an item of another app. The cleanup adds 8000 bytes.
unsafe fn empty_the_bin(state: &WindowState, folder: &Path) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMenuState, IDNO, IDRETRY, IDYES};
    let undo_is_off =
        || GetMenuState(GetMenu(state.hwnd.get()), IDM_UNDO as u32, 0) & MF_GRAYED != 0;
    let letters = [drive_letter(folder).unwrap()];
    let held = || bin_total(&look_into(&letters, &*state.bins));
    let foreign = folder.parent().unwrap().join("foreign.txt");
    std::fs::write(&foreign, [0; 192]).unwrap();
    let trash = state.bins.open().unwrap();
    trash.take(&foreign, 192).unwrap();
    let history = || load_cleanup_reports(&state.state_dir).len();

    // The user put the files back, so the row needs its bytes again.
    let clean = |answer: i32, wanted: &'static str| {
        {
            let mut rows = state.rows.borrow_mut();
            rows[0].set_bytes(8000);
            rows[0].checked = true;
        }
        state.rebuild_list(None);
        with_dialog(
            state,
            "WgdPromptCard",
            || state.on_command(IDC_BTN_CLEAN),
            |_, card| {
                accept_prompt(card);
            },
        );
        let wait = || pump_until("cleanup", || !state.busy.get());
        with_dialog(state, "WgdPromptCard", wait, move |main, card| {
            assert_eq!(window_text(card), "Cleanup complete");
            assert_eq!(window_text(GetDlgItem(card, IDYES)), wanted);
            assert_eq!(window_text(GetDlgItem(card, IDRETRY)), "Open Recycle Bin");
            let bounds = |hwnd: HWND| {
                let mut rect: RECT = std::mem::zeroed();
                GetWindowRect(hwnd, &mut rect);
                rect
            };
            let row = [IDYES, IDRETRY, IDNO].map(|id| bounds(GetDlgItem(card, id)));
            assert!(row[0].right < row[1].left && row[1].right < row[2].left);
            let edge = bounds(card);
            assert!(edge.left < row[0].left && row[2].right < edge.right);
            snapshot(main, "clean-complete-with-bin");
            PostMessageW(card, WM_COMMAND, answer as WPARAM, 0);
            while IsWindow(card) != 0 {
                thread::sleep(Duration::from_millis(5));
            }
        });
    };
    clean(IDNO, "Empty Recycle Bin (8.0 KB)");
    assert_eq!(held().0, 8192);
    assert!(!undo_is_off());

    // Cancel is the default, and it deletes nothing.
    state.measure_bins(letters.to_vec());
    let wait = || pump_until("sizes", || !state.busy.get() && !state.has_modal());
    with_dialog(state, "WgdPromptCard", wait, |main, card| {
        assert_eq!(window_text(card), "Empty the Recycle Bin?");
        let text = window_text(GetDlgItem(card, 100));
        for part in ["8.0 KB", "other apps", "cannot be undone", "drive "] {
            assert!(text.contains(part), "{part}: {text}");
        }
        snapshot(main, "empty-bin-question");
    });
    assert_eq!(held().0, 8192);

    let before = history();
    state.measure_bins(letters.to_vec());
    with_dialog(state, "WgdPromptCard", wait, |_, card| accept_prompt(card));
    pump_until("emptying", || !state.busy.get());
    assert_eq!(held(), (0, 0));
    assert!(undo_is_off());
    assert_eq!(history(), before + 1);
    let newest = &load_cleanup_reports(&state.state_dir)[0];
    assert_eq!((newest.total_bytes_freed, newest.dry_run), (8192, false));
    state.nothing_to_undo.set(false);
    state.set_busy(false);
}

#[test]
fn the_bin_question_names_all_drives_and_the_items_of_others() {
    let bin = |letter, bytes, items| DriveBin {
        letter,
        content: BinContent { bytes, items },
    };
    let held = [bin('C', 3 << 30, 12), bin('D', 1 << 30, 3)];
    let text = empty_bin_question(&held);
    for part in [
        "drives C: and D: (4.00 GB, 15 item(s))",
        "- Drive C: 3.00 GB, 12 item(s)",
        "- Drive D: 1.00 GB, 3 item(s)",
        "you or other apps",
        "cannot be undone",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(drive_names(&held[..1]), "drive C:");
    let one = empty_bin_question(&held[..1]);
    assert!(one.contains("drive C: (3.00 GB, 12 item(s))") && !one.contains("- Drive"));
}

#[test]
fn main_window_works_with_direct2d() {
    exercise_window(true);
}

/// As in a remote session or a virtual machine without a graphics driver.
#[test]
fn main_window_works_without_direct2d() {
    exercise_window(false);
}

/// Windows ends the process without a message if a window procedure reads wrong memory. This writes
/// where it happened. It does not use the captured output, which is lost with the process.
fn explain_crashes() {
    use std::backtrace::Backtrace;
    use std::io::Write;

    #[repr(C)]
    struct Record {
        code: u32,
        flags: u32,
        next: *const Record,
        address: *const c_void,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: unsafe extern "system" fn(*const *const Record) -> i32,
        ) -> *mut c_void;
    }
    unsafe extern "system" fn explain(info: *const *const Record) -> i32 {
        static ONCE: AtomicBool = AtomicBool::new(false);
        let record = &**info;
        // Other errors, for example those of COM, are often handled later.
        let is_crash = record.code >> 16 == 0xC000;
        if is_crash && !ONCE.swap(true, Ordering::Relaxed) {
            let (code, at) = (record.code, record.address);
            let trace = Backtrace::force_capture();
            let _ = writeln!(std::io::stderr(), "exception {code:#x} at {at:?}\n{trace}");
        }
        0
    }
    static HANDLER: std::sync::Once = std::sync::Once::new();
    HANDLER.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, explain);
    });
}

fn exercise_window(direct2d: bool) {
    // The leak check counts the GDI objects of the process.
    static ONE_WINDOW: Mutex<()> = Mutex::new(());
    let _one = ONE_WINDOW.lock().unwrap_or_else(PoisonError::into_inner);
    explain_crashes();
    WITHOUT_DIRECT2D.store(!direct2d, Ordering::Relaxed);
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let fixture = Fixture::new();
        let ctx = UserContext::synthetic_for_test(&fixture.0);
        let cache = ctx.user_profile.join("Cache");
        let state = {
            let bins = Arc::new(FakeBins::new(fixture.0.join("bin")));
            create_main_window(ctx, Some(fixture.0.join("state")), true, bins).unwrap()
        };
        assert_eq!(state.state_dir, fixture.0.join("state"));
        if !direct2d {
            state.gfx.drop_direct2d();
            assert!(!state.gfx.has_direct2d());
            state.apply_theme();
        }
        let hwnd = state.hwnd.get();
        SetWindowPos(
            hwnd,
            null_mut(),
            -20_000,
            -20_000,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        assert!(state.is_dry_run(), "the preview must be on by default");
        pump_until("drive query", || state.drives.borrow().is_some());
        // Both pages before their first scan.
        snapshot(hwnd, "main-empty");
        state.show_view(View::Map);
        snapshot(hwnd, "map-empty");
        state.show_view(View::Clean);

        let offer = || state.offer_tutorial();
        with_dialog(&state, "WgdPromptCard", offer, |main, card| {
            assert_eq!(window_text(card), "New here?");
            snapshot(main, "new-here");
        });
        assert!(UserState::load_settings(&state.state_dir).tutorial_offered);
        // The second time, it does not open a card that would block this test.
        state.offer_tutorial();

        const MB: u64 = 1024 * 1024;
        let mut rows = sample_rows();
        for row in &mut rows {
            row.set_bytes(row.bytes * 40 * MB);
        }
        rows[0].checked = true;
        rows[2].checked = true;
        rows[0].paths = vec![cache];
        state.rows.replace(rows);
        state.wsl_reports.replace(vec![WslDiskReport {
            path: PathBuf::from(r"C:\synthetic\ext4.vhdx"),
            bytes: 9 * 1024 * MB,
            read_only: true,
        }]);
        state.next_uid.set(100);
        state.has_scan.set(true);
        state.scan_rules.set(state.rule_store().fingerprint());
        state.rebuild_list(None);
        let list = state.controls().listview;
        let flags = LVIS_SELECTED | LVIS_FOCUSED;
        set_item_state(list, 0, flags, flags);
        snapshot(hwnd, "main-groups");
        let checks = || -> Vec<bool> { state.rows.borrow().iter().map(|r| r.checked).collect() };
        let line_count = || state.lines.borrow().len();

        // The box of a closed group: off removes all checks, on selects only the safe row.
        assert_eq!(line_count(), 3);
        assert!(item_checked(&state, 0) && !item_checked(&state, 1));
        set_item_checked(list, 0, false);
        assert_eq!(checks(), [false; 5]);
        set_item_checked(list, 0, true);
        assert_eq!(checks(), [true, false, false, false, false]);
        assert!(item_checked(&state, 0));
        // This group has only an item that needs an administrator, so its box stays empty.
        set_item_checked(list, 2, true);
        assert!(!item_checked(&state, 2) && !checks()[3]);

        // The keyboard opens and closes a group. The selection stays on it.
        SendMessageW(list, WM_KEYDOWN, VK_RIGHT as WPARAM, 0);
        pump_until("open group", || line_count() == 6);
        assert_eq!(state.selected_position(), Some(0));
        set_item_state(list, 0, 0, flags);
        set_item_state(list, 2, flags, flags);
        SendMessageW(list, WM_KEYDOWN, VK_LEFT as WPARAM, 0);
        assert_eq!(state.selected_position(), Some(0));
        SendMessageW(list, WM_KEYDOWN, VK_LEFT as WPARAM, 0);
        pump_until("closed group", || line_count() == 3);
        SendMessageW(list, WM_KEYDOWN, VK_RIGHT as WPARAM, 0);
        pump_until("open group", || line_count() == 6);

        // A search opens the groups that it finds. After it, they are as before.
        set_item_checked(list, 2, true);
        assert!(checks()[2]);
        set_filter(&state, "", 2);
        assert_eq!(state.lines.borrow()[1..], [Line::Row(2)]);
        set_filter(&state, "browser", 0);
        assert_eq!(state.lines.borrow()[1..], [Line::Row(1)]);
        assert!(checks()[2], "a hidden row keeps its check");
        set_filter(&state, "", 0);
        assert_eq!(line_count(), 6);
        assert!(item_checked(&state, 1) && item_checked(&state, 2));

        // Read-only rows refuse the check.
        set_item_checked(list, 3, true);
        assert!(!item_checked(&state, 3) && !checks()[4]);

        // Standard session: the safe rows without the one for administrators.
        state.on_command(IDC_BTN_SEL_T1);
        assert_eq!(checks(), [true, true, false, false, false]);
        clean_and_undo(&state, &fixture);
        assert_eq!(line_count(), 6);
        assert!(!state.tree.is_visible(), "the simple view has no folders");
        state.on_command(IDM_TOGGLE_TREE);

        // Two quick selections: only the last request may fill the tree.
        assert!(state.tree.is_visible());
        set_item_state(list, 2, flags, flags);
        set_item_state(list, 2, 0, flags);
        set_item_state(list, 1, flags, flags);
        assert!(state.tree_activity.borrow().is_some());
        pump_until("tree result", || state.tree_activity.borrow().is_none());
        assert!(window_text(state.tree.header()) == "Folders: Cargo Cache");
        let labels = state.tree.labels();
        assert!(
            labels[0].starts_with("Cache (391.6 KB, 2 files)"),
            "{labels:?}"
        );
        assert!(
            labels[1].starts_with("big (390.6 KB, 1 file)"),
            "{labels:?}"
        );
        state.set_operation("Scanning 12 of 58: Cargo Registry & Git Cache".to_string());
        snapshot(hwnd, "main-dark");

        // Sorting keeps the selected row.
        let selected = state.selected_uid();
        state.sort_by_column(0);
        assert_eq!(state.selected_uid(), selected);

        state.choose_theme(Some(false));
        state.finish_operation();
        snapshot(hwnd, "main-light");
        state.show_tree(false);
        assert!(!state.tree.is_visible());
        snapshot(hwnd, "main-light-no-tree");
        picture_the_rules(&state, "light");
        explore_the_map(&state, &fixture);
        state.choose_theme(Some(true));

        state
            .ignore_list
            .replace(HashSet::from([r"c:\synthetic\ignored".to_string()]));
        let pictures = String::new();
        for (name, command) in [
            ("dialog-ignore", IDM_IGNORE_LIST),
            ("dialog-wsl", IDM_WSL_ASSISTANT),
            ("dialog-audit", IDM_AUDIT_EMBEDDED),
        ] {
            exercise_dialog(&state, name, None, || state.on_command(command));
        }
        let pack = |target: &str| {
            format!("[[rules]]\nid = \"x\"\nname = \"X\"\ntier = 2\ntargets = ['{target}']\n")
        };
        for (name, target, installable) in [
            ("dialog-import-ok", r"%LOCALAPPDATA%\vendor\cache", true),
            ("dialog-import-blocked", r"C:\Windows\System32", false),
        ] {
            exercise_dialog(&state, name, Some(installable), || {
                dialogs::show_audit(&state, "pack.toml", pack(target), true)
            });
        }

        choose_a_part(&state, &fixture, &pictures);
        clean_chosen_files(&state, &fixture, &pictures);
        see_what_grew(&state, &fixture, &pictures);
        look_at_windows_and_the_history(&state, &pictures);
        answer_questions(&state);
        edit_the_rules(&state);
        remember_the_selection(&state);
        refresh_old_results(&state);
        take_the_tour(&state, "tour");

        // Smallest window, then a move to a 150% monitor.
        state.show_tree(true);
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            1,
            1,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        snapshot(hwnd, "main-min-size");
        controls_do_not_overlap(&state, "smallest window");
        picture_the_rules(&state, "min-size");
        state.show_view(View::Map);
        controls_do_not_overlap(&state, "smallest window with the map");
        // The icon and the margins need about 48 pixels.
        let button = state.controls().btn_admin;
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(button, &mut rc);
        let (text_w, _) = win::measure_text(state.font.get(), &window_text(button), 0);
        let (needed, width) = (text_w + scale(48, state.dpi.get()), rc.right - rc.left);
        assert!(
            needed <= width,
            "{} needs {needed} of {width}",
            window_text(button)
        );
        state.show_view(View::Clean);
        state.toggle_log(true);
        controls_do_not_overlap(&state, "smallest window with the log");
        exercise_dialog(&state, "dialog-wsl-small", None, || {
            state.on_command(IDM_WSL_ASSISTANT)
        });
        let small = "small-".to_string();
        choose_a_part(&state, &fixture, &small);
        clean_chosen_files(&state, &fixture, &small);
        see_what_grew(&state, &fixture, &small);
        look_at_windows_and_the_history(&state, &small);
        take_the_tour(&state, "tour-small");
        let bounds = RECT {
            left: -20_000,
            top: -20_000,
            right: -20_000 + 1680,
            bottom: -20_000 + 1110,
        };
        win::TEST_DPI.set(144);
        SendMessageW(
            hwnd,
            WM_DPICHANGED,
            144 | 144 << 16,
            &bounds as *const _ as LPARAM,
        );
        assert_eq!(state.dpi.get(), 144);
        controls_do_not_overlap(&state, "150 percent");
        theme::TEST_HIGH_CONTRAST.set(true);
        state.follow_windows_theme();
        assert!(state.theme.is_high_contrast());
        snapshot(hwnd, "main-high-contrast");
        picture_the_rules(&state, "high-contrast");
        state.show_view(View::Map);
        snapshot(hwnd, "map-high-contrast");
        state.show_view(View::Clean);
        theme::TEST_HIGH_CONTRAST.set(false);
        state.follow_windows_theme();
        assert!(!state.theme.is_high_contrast());
        snapshot(hwnd, "main-150-percent");
        picture_the_rules(&state, "150-percent");

        open_the_filter(&state);
        change_without_a_flash(&state);
        let gdi_objects = || GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
        let churn = |rounds: usize| {
            for round in 0..rounds {
                state.choose_theme(Some(round % 2 == 0));
                state.sort_by_column(COL_SIZE);
                let map_view = round % 4 < 2;
                state.show_view(if map_view { View::Map } else { View::Clean });
                let flags = RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW;
                RedrawWindow(hwnd, null(), null_mut(), flags);
            }
        };
        churn(4);
        let before = gdi_objects();
        churn(40);
        let after = gdi_objects();
        assert!(
            after <= before + 10,
            "GDI objects leaked: {before} -> {after}"
        );
        assert!(direct2d || !state.gfx.has_direct2d());
        show_a_tooltip(&state);

        DestroyWindow(hwnd);
        assert_eq!(IsWindow(hwnd), 0);
        assert_eq!(Rc::strong_count(&state), 1, "window released its state");
    }
}
