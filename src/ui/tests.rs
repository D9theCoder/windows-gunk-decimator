//! Model tests plus a GUI test on an off-screen window with a synthetic profile. The GUI test
//! never activates the window, runs a cleanup, or touches real user folders.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetDC, GetDIBits, RedrawWindow,
    ReleaseDC, SelectObject, BITMAPINFO, BI_RGB, DIB_RGB_COLORS, RDW_ALLCHILDREN, RDW_INVALIDATE,
    RDW_UPDATENOW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};
use windows_sys::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, VK_BACK, VK_RETURN};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetDlgItem, IsWindow, IsWindowVisible, PeekMessageW, SetWindowTextW, PM_REMOVE,
    SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNOACTIVATE,
};

use super::summary::SummaryData;
use super::*;

fn row(uid: u64, name: &str, tier: u8, bytes: u64) -> UiRow {
    UiRow {
        uid,
        checked: false,
        rule_id: format!("rule-{uid}"),
        name: name.to_string(),
        tier_label: format!("Tier {tier}"),
        tier,
        category: "Dev".to_string(),
        bytes,
        files: uid,
        status: "Ready".to_string(),
        paths: vec![PathBuf::from(format!(r"C:\synthetic\{name}"))],
        drive_bytes: vec![('C', bytes)],
        requires_admin: false,
        read_only: false,
        is_radar: false,
        empty: false,
        scan_item: None,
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
    rows[3].requires_admin = true;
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
    let visible = |text, kind| compute_visible(&rows, &filter(text, kind), None);
    assert_eq!(visible("", RowKind::All), [0, 1, 2, 3, 4]);
    assert_eq!(visible("", RowKind::Tier1), [0, 1, 3]);
    assert_eq!(visible("", RowKind::Tier2), [2]);
    assert_eq!(visible("", RowKind::AdminRequired), [3]);
    assert_eq!(visible("", RowKind::ReadOnly), [4]);
    assert_eq!(visible("cache", RowKind::All), [0, 1, 3]);
    assert_eq!(visible(r"synthetic\old", RowKind::All), [2]);
    assert!(visible("no such row", RowKind::All).is_empty());

    let mut rows = sample_rows();
    rows[1].category = "Browser".to_string();
    let browser = RowFilter {
        category: Some("Browser".to_string()),
        ..Default::default()
    };
    assert_eq!(compute_visible(&rows, &browser, None), [1]);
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
    assert_eq!(compute_visible(&rows, &all, Some(by_size)), [4, 0, 2, 1, 3]);
    assert_eq!(compute_visible(&rows, &all, Some(by_name)), [4, 1, 0, 2, 3]);

    let visible = compute_visible(&rows, &filter("", RowKind::Tier2), Some(by_size));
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
fn size_bars_scale_read_only_rows_separately() {
    let rows = sample_rows();
    let bars = BarScale::of(rows.iter());
    assert_eq!((bars.cleanable, bars.read_only), (300, 9_000));
    assert_eq!(bars.bar_width(&rows[0], 90.0), 90.0);
    assert_eq!(bars.bar_width(&rows[1], 90.0), 30.0);
    assert_eq!(bars.bar_width(&rows[4], 90.0), 90.0);
    assert_eq!(bars.bar_width(&row(9, "empty", 1, 0), 90.0), 0.0);
    assert_eq!(bars.bar_width(&row(9, "tiny", 1, 1), 90.0), 2.0);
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
    assert_eq!(drive_split(&paths, &[3, 4]), [('D', 7)]);
    let mixed = [PathBuf::from(r"C:\a"), PathBuf::from(r"D:\b")];
    assert_eq!(drive_split(&mixed, &[3, 4]), [('C', 3), ('D', 4)]);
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
        skipped_blocked: 0,
        delete_root_dirs: true,
        path_bytes: targets.iter().map(|t| t.1).collect(),
        min_age_hours: 0,
        opt_in: None,
        opt_in_labels: Vec::new(),
    }
}

/// A row whose totals can overlap with other rows.
fn target_row(uid: u64, tier: u8, checked: bool, targets: &[(&str, u64)]) -> UiRow {
    let item = scan_item(tier, targets);
    UiRow {
        checked,
        paths: item.paths.clone(),
        drive_bytes: drive_split(&item.paths, &item.path_bytes),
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
    assert!(spoken.contains("Categories: Dev 45 B."));
}

#[test]
fn personal_data_gets_its_own_warning() {
    let item = |kind: Option<OptInKind>, labels: usize| ScanItem {
        opt_in: kind,
        opt_in_labels: (0..labels).map(|n| format!("entry-{n}")).collect(),
        ..scan_item(2, &[])
    };
    assert_eq!(personal_data_warning(&[item(None, 0)]), None);

    let app = personal_data_warning(&[item(Some(OptInKind::WebViewProfile), 1)]).unwrap();
    assert!(app.contains("SIGNED OUT") && app.contains("- entry-0"));
    assert!(!app.contains("CHAT HISTORY"));

    let projects = personal_data_warning(&[item(Some(OptInKind::VsCodeWorkspace), 13)]).unwrap();
    assert!(projects.contains("CHAT HISTORY") && projects.contains("(+3 more, see the log)"));
    assert!(!projects.contains("SIGNED OUT"));
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "wgd-ui-test-{}-{}",
            std::process::id(),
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
    std::fs::write(Path::new(&dir).join(format!("{name}.bmp")), file).unwrap();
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
                look(main, card);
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

#[test]
fn main_window_filters_sorts_inspects_and_opens_dialogs() {
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let fixture = Fixture::new();
        let ctx = UserContext::synthetic_for_test(&fixture.0);
        let cache = ctx.user_profile.join("Cache");
        let state = create_main_window(ctx, Some(fixture.0.join("state")), true).unwrap();
        assert_eq!(state.state_dir, fixture.0.join("state"));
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
        assert!(state.is_dry_run(), "Dry Run must be checked by default");
        pump_until("drive query", || state.drives.borrow().is_some());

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
        state.rebuild_list(None);
        assert!(item_checked(&state, 0) && !item_checked(&state, 1) && item_checked(&state, 2));

        // Hide a checked row, change another check, and show everything again.
        set_filter(&state, "", 2);
        assert_eq!(*state.visible_indices.borrow(), [2]);
        set_item_checked(state.controls().listview, 0, false);
        assert!(!state.rows.borrow()[2].checked);
        assert!(state.rows.borrow()[0].checked);
        set_filter(&state, "", 0);
        state.sort_by_column(COL_SIZE);
        assert_eq!(*state.visible_indices.borrow(), [4, 0, 2, 1, 3]);
        assert!(item_checked(&state, 1) && !item_checked(&state, 2));

        // Read-only rows refuse the check.
        set_item_checked(state.controls().listview, 0, true);
        assert!(!item_checked(&state, 0) && !state.rows.borrow()[4].checked);

        // Standard session: Tier 1 without the admin-only row.
        state.on_command(IDC_BTN_SEL_T1);
        let checked: Vec<bool> = state.rows.borrow().iter().map(|r| r.checked).collect();
        assert_eq!(checked, [true, true, false, false, false]);

        // Two quick selections: only the last request may fill the tree.
        assert!(state.tree.is_visible());
        let flags = LVIS_SELECTED | LVIS_FOCUSED;
        let list = state.controls().listview;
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
        state.set_operation(
            "Scanning [NtQueryDirectoryFileEx]: 12/58 — Cargo Registry & Git Cache".to_string(),
        );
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
        explore_the_map(&state, &fixture);
        state.choose_theme(Some(true));

        state
            .ignore_list
            .replace(HashSet::from([r"c:\synthetic\ignored".to_string()]));
        for (name, command) in [
            ("dialog-ignore", IDM_IGNORE_LIST),
            ("dialog-history", IDM_HISTORY),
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

        answer_questions(&state);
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
        state.show_view(View::Map);
        controls_do_not_overlap(&state, "smallest window with the map");
        state.show_view(View::Clean);
        state.toggle_log(true);
        controls_do_not_overlap(&state, "smallest window with the log");
        exercise_dialog(&state, "dialog-wsl-small", None, || {
            state.on_command(IDM_WSL_ASSISTANT)
        });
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
        state.show_view(View::Map);
        snapshot(hwnd, "map-high-contrast");
        state.show_view(View::Clean);
        theme::TEST_HIGH_CONTRAST.set(false);
        state.follow_windows_theme();
        assert!(!state.theme.is_high_contrast());
        snapshot(hwnd, "main-150-percent");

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
        // The second round paints without Direct2D, as in a remote session without a GPU driver.
        for name in ["Direct2D", "GDI"] {
            churn(4);
            let before = gdi_objects();
            churn(40);
            let after = gdi_objects();
            assert!(
                after <= before + 10,
                "{name}: GDI objects leaked: {before} -> {after}"
            );
            state.gfx.drop_direct2d();
        }
        assert!(!state.gfx.has_direct2d());
        state.show_view(View::Map);
        state.apply_theme();
        snapshot(hwnd, "map-150-percent-gdi");

        DestroyWindow(hwnd);
        assert_eq!(IsWindow(hwnd), 0);
        assert_eq!(Rc::strong_count(&state), 1, "window released its state");
    }
}
