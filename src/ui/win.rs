//! Small raw Win32 helpers shared by the UI modules.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    GetLastError, GlobalFree, HINSTANCE, HMODULE, HWND, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DrawTextW, GetDC, GetMonitorInfoW, MonitorFromWindow, ReleaseDC, ScreenToClient,
    SelectObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CALCRECT, DT_EDITCONTROL, DT_EXPANDTABS, DT_NOPREFIX, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL,
    HFONT, MONITORINFO, MONITOR_DEFAULTTONULL, OUT_DEFAULT_PRECIS,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE,
};
use windows_sys::Win32::UI::Controls::ShowScrollBar;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetClassNameW, GetCursorPos, GetWindowTextLengthW, GetWindowTextW,
    MessageBoxW, SendMessageW, SetWindowPos, SetWindowTextW, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOREDRAW, SWP_NOZORDER, SW_SHOWNORMAL, WM_SETFONT,
};

const CF_UNICODETEXT: u32 = 13;

pub type RawProc = unsafe extern "system" fn() -> isize;

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn scale(px: i32, dpi: u32) -> i32 {
    ((px as f64) * (dpi as f64) / 96.0).round() as i32
}

pub fn instance() -> HINSTANCE {
    unsafe { GetModuleHandleW(null()) }
}

/// Loads a DLL from System32 only. wgd may run elevated from a user-writable folder, where the
/// default search order would load a planted DLL next to the executable.
pub fn load_system_dll(name: &str) -> HMODULE {
    let wide = to_wide(name);
    unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

#[cfg(test)]
thread_local! {
    /// Simulates a monitor with another scaling, which `GetDpiForWindow` does not know.
    pub static TEST_DPI: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub unsafe fn window_dpi(hwnd: HWND) -> u32 {
    #[cfg(test)]
    if TEST_DPI.get() != 0 {
        return TEST_DPI.get();
    }
    match GetDpiForWindow(hwnd) {
        0 => 96,
        dpi => dpi,
    }
}

/// Usable desktop area of the monitor that shows `hwnd`, or `None` if it is off-screen.
pub unsafe fn work_area(hwnd: HWND) -> Option<RECT> {
    let mut info: MONITORINFO = std::mem::zeroed();
    info.cbSize = size_of::<MONITORINFO>() as u32;
    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
    (!monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
}

/// Windows moves a program behind other windows to the slow processor cores. A user who does
/// something else during a scan would wait several times longer.
pub unsafe fn keep_full_speed(on: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
        StateMask: 0,
    };
    // Windows 10 before version 1709 has no such setting.
    SetProcessInformation(
        GetCurrentProcess(),
        ProcessPowerThrottling,
        (&raw const state).cast(),
        size_of_val(&state) as u32,
    );
}

/// Shrinks and moves a rectangle so that it fits into `area`.
pub fn fit_into(area: Option<RECT>, left: i32, top: i32, width: i32, height: i32) -> RECT {
    let (mut left, mut top, mut width, mut height) = (left, top, width, height);
    if let Some(area) = area {
        width = width.min(area.right - area.left);
        height = height.min(area.bottom - area.top);
        left = left.clamp(area.left, area.right - width);
        top = top.clamp(area.top, area.bottom - height);
    }
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

pub unsafe fn create_ui_font(face: &str, dpi: u32) -> HFONT {
    let height = -scale(13, dpi);
    let face = to_wide(face);
    CreateFontW(
        height,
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
    )
}

/// Creates a zero-sized child control; the caller positions it in its layout pass.
pub unsafe fn create_control(
    class_name: &str,
    text: &str,
    style: u32,
    parent: HWND,
    id: usize,
    font: HFONT,
) -> HWND {
    let class_name = to_wide(class_name);
    let text = to_wide(text);
    let hwnd = CreateWindowExW(
        0,
        class_name.as_ptr(),
        text.as_ptr(),
        style,
        0,
        0,
        0,
        0,
        parent,
        id as *mut c_void,
        instance(),
        null(),
    );
    if !hwnd.is_null() && !font.is_null() {
        SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
    }
    hwnd
}

pub unsafe fn place(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    let quiet = if PLACE_QUIETLY.get() {
        SWP_NOREDRAW | SWP_NOCOPYBITS
    } else {
        0
    };
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | quiet;
    SetWindowPos(hwnd, null_mut(), x, y, w, h, flags);
}

thread_local! {
    static PLACE_QUIETLY: Cell<bool> = const { Cell::new(false) };
}

/// Runs `layout` without drawing. `place` then does not copy old pixels to the new places, so the
/// caller must draw everything again.
pub unsafe fn place_quietly(layout: impl FnOnce()) {
    let before = PLACE_QUIETLY.replace(true);
    layout();
    PLACE_QUIETLY.set(before);
}

pub unsafe fn set_text(hwnd: HWND, text: &str) {
    let wide = to_wide(text);
    SetWindowTextW(hwnd, wide.as_ptr());
}

pub unsafe fn window_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
    String::from_utf16_lossy(&buf[..copied.max(0) as usize])
}

pub unsafe fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Only for errors before the main window exists. Later messages use `WindowState::tell`.
pub unsafe fn message_box(owner: HWND, text: &str, title: &str, flags: u32) -> i32 {
    let text = to_wide(text);
    let title = to_wide(title);
    MessageBoxW(owner, text.as_ptr(), title.as_ptr(), flags)
}

pub unsafe fn open_folder(owner: HWND, dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let verb = to_wide("explore");
    let path = to_wide(&dir.to_string_lossy());
    ShellExecuteW(
        owner,
        verb.as_ptr(),
        path.as_ptr(),
        null(),
        null(),
        SW_SHOWNORMAL,
    );
}

pub unsafe fn open_recycle_bin(owner: HWND) {
    let verb = to_wide("open");
    let folder = to_wide("shell:RecycleBinFolder");
    ShellExecuteW(
        owner,
        verb.as_ptr(),
        folder.as_ptr(),
        null(),
        null(),
        SW_SHOWNORMAL,
    );
}

/// Opens a web page in the standard browser. Only for fixed addresses.
pub unsafe fn open_url(owner: HWND, url: &'static str) {
    let verb = to_wide("open");
    let url = to_wide(url);
    ShellExecuteW(
        owner,
        verb.as_ptr(),
        url.as_ptr(),
        null(),
        null(),
        SW_SHOWNORMAL,
    );
}

/// Position of the pointer in client coordinates of `hwnd`.
pub unsafe fn cursor_in(hwnd: HWND, at: &mut POINT) {
    GetCursorPos(at);
    ScreenToClient(hwnd, at);
}

/// Width and height of `text` with line breaks at `width`. Zero means no limit.
pub unsafe fn measure_text(font: HFONT, text: &str, width: i32) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: width.max(0),
        bottom: 0,
    };
    let mut format = DT_CALCRECT | DT_NOPREFIX | DT_EXPANDTABS;
    if width > 0 {
        format |= DT_WORDBREAK | DT_EDITCONTROL;
    }
    let hdc = GetDC(null_mut());
    let old = SelectObject(hdc, font);
    DrawTextW(hdc, wide.as_ptr(), wide.len() as i32, &mut rc, format);
    SelectObject(hdc, old);
    ReleaseDC(null_mut(), hdc);
    (rc.right, rc.bottom)
}

pub unsafe fn show_scroll_bar(hwnd: HWND, bar: i32, show: bool) {
    ShowScrollBar(hwnd, bar, i32::from(show));
}

pub unsafe fn copy_to_clipboard(owner: HWND, text: &str) -> Result<(), String> {
    let wide = to_wide(text);
    if OpenClipboard(owner) == 0 {
        return Err(format!("OpenClipboard failed (error {})", GetLastError()));
    }
    let result = fill_clipboard(&wide);
    CloseClipboard();
    result
}

unsafe fn fill_clipboard(wide: &[u16]) -> Result<(), String> {
    if EmptyClipboard() == 0 {
        return Err(format!("EmptyClipboard failed (error {})", GetLastError()));
    }
    let hmem = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(wide));
    if hmem.is_null() {
        return Err(format!("GlobalAlloc failed (error {})", GetLastError()));
    }
    let ptr = GlobalLock(hmem) as *mut u16;
    if ptr.is_null() {
        let err = GetLastError();
        let _ = GlobalFree(hmem);
        return Err(format!("GlobalLock failed (error {err})"));
    }
    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
    GlobalUnlock(hmem);

    // On success the clipboard owns the memory.
    if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
        let err = GetLastError();
        let _ = GlobalFree(hmem);
        return Err(format!("SetClipboardData failed (error {err})"));
    }
    Ok(())
}
