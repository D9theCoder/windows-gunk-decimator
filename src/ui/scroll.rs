//! Thin scroll bars. Each one is a small window on top of the native scroll bar of a control, which
//! stays there and still holds the position. Keyboard, wheel, and screen readers therefore work as
//! before, and the size of the content does not change.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, RedrawWindow, ScreenToClient, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_FRAME,
    RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows_sys::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_LINESCROLL, EM_REPLACESEL, LVM_GETITEMRECT, LVM_GETTOPINDEX,
    LVM_SCROLL, STATE_SYSTEM_UNAVAILABLE, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, GetParent, GetScrollBarInfo, GetScrollInfo,
    GetWindow, GetWindowLongPtrW, IsWindowVisible, LoadCursorW, RegisterClassExW, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, GWL_STYLE, GW_HWNDPREV, HWND_TOP,
    IDC_ARROW, LB_SETTOPINDEX, OBJID_HSCROLL, OBJID_VSCROLL, SB_HORZ, SB_THUMBPOSITION, SB_VERT,
    SCROLLBARINFO, SCROLLINFO, SIF_ALL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SW_HIDE, SW_SHOWNA, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_HSCROLL, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCPAINT, WM_PAINT,
    WM_SETREDRAW, WM_SIZE, WM_STYLECHANGED, WM_USER, WM_VSCROLL, WM_WINDOWPOSCHANGED, WNDCLASSEXW,
    WS_CHILD, WS_CLIPSIBLINGS, WS_HSCROLL, WS_VISIBLE, WS_VSCROLL,
};

use super::custom_draw::{redraw, HeaderStyle};
use super::gfx::{Painter, Rect, Scale};
use super::theme::Palette;
use super::win::{class_name, instance, to_wide, window_dpi};

pub const BAR_CLASS: &str = "WgdScrollBar";
// The bindings have no `Richedit.h`.
const EM_SETSCROLLPOS: u32 = WM_USER + 222;
const SUBCLASS_ID: usize = 7;
const MIN_THUMB: f32 = 28.0;

/// What a scroll bar shows. All values are in the units of the control.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Range {
    pub total: i32,
    pub page: i32,
    pub pos: i32,
}

impl Range {
    pub fn last(&self) -> i32 {
        (self.total - self.page).max(0)
    }

    /// Start and length of the thumb, or `None` if everything is visible.
    pub fn thumb(&self, track: f32, min_length: f32) -> Option<(f32, f32)> {
        if self.last() == 0 || self.page <= 0 || track <= min_length {
            return None;
        }
        let length = (track * self.page as f32 / self.total as f32).max(min_length);
        let part = self.pos.clamp(0, self.last()) as f32 / self.last() as f32;
        Some(((track - length) * part, length))
    }

    /// Position that puts the start of the thumb at `start`.
    pub fn position_at(&self, start: f32, track: f32, min_length: f32) -> i32 {
        let Some((_, length)) = self.thumb(track, min_length) else {
            return 0;
        };
        let part = (start / (track - length)).clamp(0.0, 1.0);
        (part * self.last() as f32).round() as i32
    }
}

/// Draws the thumb of a bar that fills `bounds`.
pub fn paint_thumb(
    p: &Painter,
    bounds: Rect,
    vertical: bool,
    range: Range,
    wide: bool,
    palette: &Palette,
    scale: Scale,
) {
    let track = track_of(bounds, vertical, scale);
    let Some((start, length)) = range.thumb(track.1, scale.px(MIN_THUMB)) else {
        return;
    };
    let size = scale.px(if wide { 7.0 } else { 3.0 });
    let across = if vertical { bounds.w } else { bounds.h };
    // Both widths end at the same line, so that the thumb grows to the inside.
    let edge = across - scale.px(4.0) - size;
    let thumb = if vertical {
        Rect::new(bounds.x + edge, track.0 + start, size, length)
    } else {
        Rect::new(track.0 + start, bounds.y + edge, length, size)
    };
    let ink = if wide { palette.muted } else { palette.steel };
    p.fill_round(thumb, size / 2.0, ink);
}

/// Start and length of the way of the thumb.
fn track_of(bounds: Rect, vertical: bool, scale: Scale) -> (f32, f32) {
    let margin = scale.px(3.0);
    let (start, length) = if vertical {
        (bounds.y, bounds.h)
    } else {
        (bounds.x, bounds.w)
    };
    (start + margin, length - 2.0 * margin)
}

/// A drag that keeps the grabbed point of the thumb below the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grab(f32);

/// Handles a press at `at`: returns the new position, and the grab if the thumb was hit.
pub fn press(
    range: Range,
    bounds: Rect,
    vertical: bool,
    at: f32,
    scale: Scale,
) -> (i32, Option<Grab>) {
    let (origin, length) = track_of(bounds, vertical, scale);
    let Some((start, thumb)) = range.thumb(length, scale.px(MIN_THUMB)) else {
        return (range.pos, None);
    };
    let at = at - origin;
    if at < start {
        ((range.pos - range.page).max(0), None)
    } else if at >= start + thumb {
        ((range.pos + range.page).min(range.last()), None)
    } else {
        (range.pos, Some(Grab(at - start)))
    }
}

pub fn drag(range: Range, bounds: Rect, vertical: bool, at: f32, grab: Grab, scale: Scale) -> i32 {
    let (origin, length) = track_of(bounds, vertical, scale);
    range.position_at(at - origin - grab.0, length, scale.px(MIN_THUMB))
}

struct Bar {
    target: HWND,
    vertical: bool,
    style: HeaderStyle,
    background: fn(&Palette) -> u32,
    shown: Cell<Range>,
    hot: Cell<bool>,
    grab: Cell<Option<Grab>>,
}

/// Window handles of the two bars of one control.
struct Bars {
    hwnds: [HWND; 2],
    /// The control does not draw at the moment, see `freeze`.
    frozen: Cell<bool>,
}

unsafe fn register_class() {
    let class = to_wide(BAR_CLASS);
    let mut wc: WNDCLASSEXW = std::mem::zeroed();
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(bar_proc);
    wc.hInstance = instance();
    wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    wc.lpszClassName = class.as_ptr();
    // Fails harmlessly if the class exists already.
    RegisterClassExW(&wc);
}

/// Covers the native scroll bars of `target`, now and whenever they appear.
pub unsafe fn install(target: HWND, style: HeaderStyle, background: fn(&Palette) -> u32) {
    register_class();
    let parent = GetParent(target);
    let class = to_wide(BAR_CLASS);
    let name = to_wide("Scroll bar");
    let bars = [true, false].map(|vertical| {
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            name.as_ptr(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            parent,
            null_mut(),
            instance(),
            null(),
        );
        let bar = Box::new(Bar {
            target,
            vertical,
            style,
            background,
            shown: Cell::default(),
            hot: Cell::new(false),
            grab: Cell::new(None),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(bar) as isize);
        // A new child is below the others.
        let above = match GetWindow(target, GW_HWNDPREV) {
            window if window.is_null() => HWND_TOP,
            window => window,
        };
        const KEEP: u32 = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        SetWindowPos(hwnd, above, 0, 0, 0, 0, KEEP);
        hwnd
    });
    // Without this style, the control would paint its native bar over the thin one.
    let old = GetWindowLongPtrW(target, GWL_STYLE);
    SetWindowLongPtrW(target, GWL_STYLE, old | WS_CLIPSIBLINGS as isize);
    let data = Box::into_raw(Box::new(Bars {
        hwnds: bars,
        frozen: Cell::new(false),
    })) as usize;
    SetWindowSubclass(target, Some(target_subclass), SUBCLASS_ID, data);
    sync_all(&bars);
}

unsafe fn bars_of<'a>(target: HWND) -> Option<&'a Bars> {
    let mut data = 0;
    let found = GetWindowSubclass(target, Some(target_subclass), SUBCLASS_ID, &mut data) != 0;
    found.then(|| &*(data as *const Bars))
}

/// Keeps the picture of a control with thin scroll bars until `thaw`. A list view obeys
/// `WM_SETREDRAW` only for its items: it still moves pixels and shows its native bar. The default
/// procedure stops all of that. Returns `false` if the control is hidden, which `thaw` would show.
pub unsafe fn freeze(target: HWND) -> bool {
    if GetWindowLongPtrW(target, GWL_STYLE) as u32 & WS_VISIBLE == 0 {
        return false;
    }
    if let Some(bars) = bars_of(target) {
        bars.frozen.set(true);
    }
    DefWindowProcW(target, WM_SETREDRAW, 0, 0);
    true
}

pub unsafe fn thaw(target: HWND) {
    thaw_later(target);
    const FLAGS: u32 = RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW;
    RedrawWindow(target, null(), null_mut(), FLAGS);
}

/// Like `thaw`, but the caller draws the control.
pub unsafe fn thaw_later(target: HWND) {
    DefWindowProcW(target, WM_SETREDRAW, 1, 0);
    // The thin bars must cover the native ones before those draw.
    if let Some(bars) = bars_of(target) {
        bars.frozen.set(false);
        sync_all(&bars.hwnds);
    }
}

/// Updates the thin bars after `SetScrollInfo`, which sends no message.
pub unsafe fn follow(target: HWND) {
    if let Some(bars) = bars_of(target) {
        sync_all(&bars.hwnds);
    }
}

unsafe fn sync_all(bars: &[HWND; 2]) {
    for &hwnd in bars {
        if let Some(bar) = bar_of(hwnd) {
            bar.sync(hwnd);
        }
    }
}

unsafe fn bar_of<'a>(hwnd: HWND) -> Option<&'a Bar> {
    (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Bar).as_ref()
}

unsafe extern "system" fn target_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let bars = data as *mut Bars;
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(target_subclass), id);
        drop(Box::from_raw(bars));
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if !(*bars).frozen.get()
        && matches!(
            msg,
            WM_PAINT
                | WM_NCPAINT
                | WM_SIZE
                | WM_WINDOWPOSCHANGED
                | WM_STYLECHANGED
                | WM_VSCROLL
                | WM_HSCROLL
                | WM_MOUSEWHEEL
                | WM_KEYDOWN
                | EM_REPLACESEL
                | EM_LINESCROLL
        )
    {
        sync_all(&(*bars).hwnds);
    }
    result
}

impl Bar {
    unsafe fn range(&self) -> Range {
        let mut info: SCROLLINFO = std::mem::zeroed();
        info.cbSize = size_of::<SCROLLINFO>() as u32;
        info.fMask = SIF_ALL;
        let bar = if self.vertical { SB_VERT } else { SB_HORZ };
        if GetScrollInfo(self.target, bar, &mut info) == 0 {
            return Range::default();
        }
        Range {
            total: info.nMax - info.nMin + 1,
            page: info.nPage as i32,
            pos: info.nPos - info.nMin,
        }
    }

    /// Follows the place, the visibility, and the position of the native bar.
    unsafe fn sync(&self, hwnd: HWND) {
        let style = GetWindowLongPtrW(self.target, GWL_STYLE) as u32;
        let flag = if self.vertical {
            WS_VSCROLL
        } else {
            WS_HSCROLL
        };
        if style & flag == 0 || IsWindowVisible(self.target) == 0 {
            ShowWindow(hwnd, SW_HIDE);
            return;
        }
        let mut info: SCROLLBARINFO = std::mem::zeroed();
        info.cbSize = size_of::<SCROLLBARINFO>() as u32;
        let object = if self.vertical {
            OBJID_VSCROLL
        } else {
            OBJID_HSCROLL
        };
        if GetScrollBarInfo(self.target, object, &mut info) == 0 {
            ShowWindow(hwnd, SW_HIDE);
            return;
        }
        let rc = info.rcScrollBar;
        let mut origin = POINT {
            x: rc.left,
            y: rc.top,
        };
        ScreenToClient(GetParent(hwnd), &mut origin);
        let (mut width, height) = (rc.right - rc.left, rc.bottom - rc.top);
        // The horizontal bar also covers the corner between two bars.
        if !self.vertical && style & WS_VSCROLL != 0 {
            width += height;
        }
        const FLAGS: u32 = SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(hwnd, null_mut(), origin.x, origin.y, width, height, FLAGS);
        ShowWindow(hwnd, SW_SHOWNA);
        // A disabled bar keeps its old range, although everything is visible.
        let range = if info.rgstate[0] & STATE_SYSTEM_UNAVAILABLE != 0 {
            Range::default()
        } else {
            self.range()
        };
        if self.shown.replace(range) != range {
            redraw(hwnd);
        }
    }

    unsafe fn scroll_to(&self, hwnd: HWND, pos: i32) {
        let (target, now) = (self.target, self.range().pos);
        if pos == now {
            return;
        }
        let change = pos - now;
        match (
            class_name(target).to_ascii_lowercase().as_str(),
            self.vertical,
        ) {
            ("syslistview32", true) => {
                let top = SendMessageW(target, LVM_GETTOPINDEX, 0, 0).max(0);
                let mut row: RECT = std::mem::zeroed();
                let row_ptr = &mut row as *mut _ as LPARAM;
                SendMessageW(target, LVM_GETITEMRECT, top as WPARAM, row_ptr);
                let pixels = change * (row.bottom - row.top);
                SendMessageW(target, LVM_SCROLL, 0, pixels as LPARAM);
            }
            ("syslistview32", false) => {
                SendMessageW(target, LVM_SCROLL, change as WPARAM, 0);
            }
            ("edit", true) => {
                let first = SendMessageW(target, EM_GETFIRSTVISIBLELINE, 0, 0) as i32;
                SendMessageW(target, EM_LINESCROLL, 0, (pos - first) as LPARAM);
            }
            ("listbox", true) => {
                SendMessageW(target, LB_SETTOPINDEX, pos as WPARAM, 0);
            }
            ("richedit50w", true) => {
                let point = POINT { x: 0, y: pos };
                SendMessageW(target, EM_SETSCROLLPOS, 0, &raw const point as LPARAM);
            }
            (_, vertical) => {
                let message = if vertical { WM_VSCROLL } else { WM_HSCROLL };
                let wparam = SB_THUMBPOSITION as WPARAM | (pos as u16 as WPARAM) << 16;
                SendMessageW(target, message, wparam, 0);
            }
        }
        self.sync(hwnd);
    }

    unsafe fn bounds(&self, hwnd: HWND) -> Rect {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        if !self.vertical && GetWindowLongPtrW(self.target, GWL_STYLE) as u32 & WS_VSCROLL != 0 {
            rc.right -= rc.bottom;
        }
        Rect::of(&rc)
    }

    unsafe fn paint(&self, hwnd: HWND) {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let bounds = self.bounds(hwnd);
        let palette = (*self.style.theme).palette();
        let scale = Scale::of(window_dpi(hwnd));
        let wide = self.hot.get() || self.grab.get().is_some();
        let (range, surface) = (self.shown.get(), (self.background)(&palette));
        (*self.style.gfx).paint(hdc, &rc, Some(surface), surface, &|p| {
            paint_thumb(p, bounds, self.vertical, range, wide, &palette, scale);
        });
        EndPaint(hwnd, &ps);
    }

    unsafe fn set_hot(&self, hwnd: HWND, hot: bool) {
        if self.hot.replace(hot) != hot {
            redraw(hwnd);
        }
    }
}

unsafe extern "system" fn bar_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(bar) = bar_of(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    let at = || {
        let value = if bar.vertical { lparam >> 16 } else { lparam };
        f32::from(value as i16)
    };
    let scale = Scale::of(window_dpi(hwnd));
    match msg {
        WM_PAINT => {
            bar.paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let bounds = bar.bounds(hwnd);
            let (pos, grab) = press(bar.range(), bounds, bar.vertical, at(), scale);
            bar.grab.set(grab);
            if grab.is_some() {
                SetCapture(hwnd);
                redraw(hwnd);
            } else {
                bar.scroll_to(hwnd, pos);
            }
            0
        }
        WM_MOUSEMOVE => {
            bar.set_hot(hwnd, true);
            let mut track: TRACKMOUSEEVENT = std::mem::zeroed();
            track.cbSize = size_of::<TRACKMOUSEEVENT>() as u32;
            track.dwFlags = TME_LEAVE;
            track.hwndTrack = hwnd;
            TrackMouseEvent(&mut track);
            if let Some(grab) = bar.grab.get() {
                let bounds = bar.bounds(hwnd);
                let pos = drag(bar.range(), bounds, bar.vertical, at(), grab, scale);
                bar.scroll_to(hwnd, pos);
            }
            0
        }
        WM_MOUSELEAVE => {
            bar.set_hot(hwnd, false);
            0
        }
        WM_LBUTTONUP => {
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            0
        }
        WM_CAPTURECHANGED => {
            bar.grab.set(None);
            redraw(hwnd);
            0
        }
        WM_MOUSEWHEEL => SendMessageW(bar.target, msg, wparam, lparam),
        WM_NCDESTROY => {
            let data = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Bar;
            drop(Box::from_raw(data));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_shows_the_visible_part_and_moves_both_ways() {
        let range = |pos| Range {
            total: 100,
            page: 20,
            pos,
        };
        assert_eq!(range(0).thumb(200.0, 28.0), Some((0.0, 40.0)));
        assert_eq!(range(80).thumb(200.0, 28.0), Some((160.0, 40.0)));
        assert_eq!(range(999).thumb(200.0, 28.0), Some((160.0, 40.0)));
        for pos in [0, 1, 37, 79, 80] {
            let (start, _) = range(pos).thumb(200.0, 28.0).unwrap();
            assert_eq!(range(0).position_at(start, 200.0, 28.0), pos);
        }
        // A long log still has a thumb that the pointer can hit.
        let long = Range {
            total: 100_000,
            page: 5,
            pos: 99_995,
        };
        assert_eq!(long.thumb(200.0, 28.0), Some((172.0, 28.0)));
        assert_eq!(long.position_at(500.0, 200.0, 28.0), long.last());
        // Everything is visible.
        let all = Range {
            total: 5,
            page: 20,
            pos: 0,
        };
        assert_eq!(all.thumb(200.0, 28.0), None);
    }

    #[test]
    fn a_press_beside_the_thumb_moves_one_page() {
        let range = Range {
            total: 100,
            page: 20,
            pos: 40,
        };
        let bounds = Rect::new(0.0, 0.0, 17.0, 206.0);
        let press_at = |at| press(range, bounds, true, at, Scale(1.0));
        assert_eq!(press_at(5.0), (20, None));
        assert_eq!(press_at(200.0), (60, None));
        let (pos, grab) = press_at(100.0);
        assert_eq!(pos, 40);
        let grab = grab.unwrap();
        assert_eq!(drag(range, bounds, true, 100.0, grab, Scale(1.0)), 40);
        assert_eq!(drag(range, bounds, true, -50.0, grab, Scale(1.0)), 0);
        assert_eq!(drag(range, bounds, true, 900.0, grab, Scale(1.0)), 80);
    }
}
