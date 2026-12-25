//! Look of combo boxes and list boxes. They stay standard controls: only the field, the rows, and
//! the scroll bar of the open list are drawn here.

use std::cell::Cell;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, ExcludeClipRect, GetDC, GetWindowDC, MapWindowPoints, ReleaseDC,
    PAINTSTRUCT,
};
use windows_sys::Win32::UI::Controls::{
    GetComboBoxInfo, CB_SETMINVISIBLE, COMBOBOXINFO, DRAWITEMSTRUCT, EM_SETMARGINS,
    ODS_COMBOBOXEDIT, ODS_SELECTED, ODT_COMBOBOX, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, SendMessageW,
    SetWindowLongPtrW, CB_ERR, CB_GETDROPPEDSTATE, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_SETCURSEL,
    CB_SETITEMHEIGHT, CB_SHOWDROPDOWN, EC_LEFTMARGIN, GWLP_USERDATA, LB_GETCOUNT, LB_GETCURSEL,
    LB_GETITEMHEIGHT, LB_GETTEXT, LB_GETTEXTLEN, LB_GETTOPINDEX, LB_SETITEMHEIGHT, LB_SETTOPINDEX,
    SWP_HIDEWINDOW, SWP_NOSIZE, SWP_SHOWWINDOW, WINDOWPOS, WM_CAPTURECHANGED, WM_COMMAND,
    WM_ENABLE, WM_ERASEBKGND, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCPAINT, WM_PAINT, WM_SETFOCUS, WM_SETTEXT, WM_SIZE, WM_TIMER,
    WM_WINDOWPOSCHANGING,
};

use super::custom_draw::{focus_frame, icon, redraw, shows_focus, HeaderStyle};
use super::gfx::{faded, mix, Align, Graphics, Rect, Scale};
use super::scroll::{self, Grab, Range};
use super::theme::{self, Theme};
use super::win::{place, scale, window_dpi, window_text};

const SUBCLASS_ID: usize = 8;
const ROW_HEIGHT: i32 = 32;
const MAX_VISIBLE_ROWS: usize = 11;
/// Part of the open list that belongs to its scroll bar.
const STRIP: i32 = 14;
const WHEEL_ROWS: i32 = 3;
const RADIUS: f32 = 4.0;
const ARROW_WIDTH: i32 = 28;

struct ComboData {
    style: HeaderStyle,
    hot: Cell<bool>,
}

struct ListData {
    style: HeaderStyle,
    combo: HWND,
    /// Row that was selected when the list opened. The selection follows the pointer.
    chosen: Cell<isize>,
    grab: Cell<Option<Grab>>,
    in_strip: Cell<bool>,
}

unsafe fn combo_info(combo: HWND) -> COMBOBOXINFO {
    let mut info: COMBOBOXINFO = std::mem::zeroed();
    info.cbSize = size_of::<COMBOBOXINFO>() as u32;
    GetComboBoxInfo(combo, &mut info);
    info
}

/// The combo box needs the styles `CBS_OWNERDRAWFIXED | CBS_HASSTRINGS`, and no `WS_VSCROLL`.
pub unsafe fn install(combo: HWND, style: HeaderStyle) {
    let list = combo_info(combo).hwndList;
    let data = Box::new(ListData {
        style,
        combo,
        chosen: Cell::new(-1),
        grab: Cell::new(None),
        in_strip: Cell::new(false),
    });
    let data = Box::into_raw(data);
    SetWindowLongPtrW(list, GWLP_USERDATA, data as isize);
    SetWindowSubclass(list, Some(list_subclass), SUBCLASS_ID, data as usize);
    let data = Box::new(ComboData {
        style,
        hot: Cell::new(false),
    });
    SetWindowSubclass(
        combo,
        Some(combo_subclass),
        SUBCLASS_ID,
        Box::into_raw(data) as usize,
    );
    SendMessageW(combo, CB_SETMINVISIBLE, MAX_VISIBLE_ROWS, 0);
    theme::round_popup(list);
}

/// Places the closed field. The open list gets the height of its rows.
pub unsafe fn place_combo(combo: HWND, x: i32, y: i32, w: i32, h: i32) {
    let dpi = window_dpi(combo);
    let set_height = |part: isize, height: i32| {
        SendMessageW(combo, CB_SETITEMHEIGHT, part as WPARAM, height as LPARAM);
    };
    set_height(0, scale(ROW_HEIGHT, dpi));
    let list_h = scale(ROW_HEIGHT, dpi) * MAX_VISIBLE_ROWS as i32;
    // The control adds a frame of its own to the height of the field.
    let mut field = h - 6;
    for _ in 0..2 {
        set_height(-1, field);
        place(combo, x, y, w, h + list_h);
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(combo, &mut rc);
        let error = h - (rc.bottom - rc.top);
        if error == 0 {
            break;
        }
        field += error;
    }
    let edit = combo_info(combo).hwndItem;
    if !edit.is_null() && edit != combo {
        // The arrow is wider than the button of the control. Long text must stop before it.
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(edit, &mut rc);
        MapWindowPoints(null_mut(), combo, &mut rc as *mut RECT as *mut _, 2);
        let right = rc.right.min(w - scale(ARROW_WIDTH, dpi));
        place(edit, rc.left, rc.top, right - rc.left, rc.bottom - rc.top);
        let margin = scale(6, dpi) as LPARAM;
        SendMessageW(edit, EM_SETMARGINS, EC_LEFTMARGIN as WPARAM, margin);
    }
}

/// Row height of a list box with the style `LBS_OWNERDRAWFIXED`.
pub unsafe fn set_row_height(list: HWND) {
    let height = scale(ROW_HEIGHT - 4, window_dpi(list));
    SendMessageW(list, LB_SETITEMHEIGHT, 0, height as LPARAM);
}

unsafe fn row_text(dis: &DRAWITEMSTRUCT) -> String {
    let (length, get) = if dis.CtlType == ODT_COMBOBOX {
        (CB_GETLBTEXTLEN, CB_GETLBTEXT)
    } else {
        (LB_GETTEXTLEN, LB_GETTEXT)
    };
    let index = dis.itemID as WPARAM;
    let length = SendMessageW(dis.hwndItem, length, index, 0);
    let Ok(length) = usize::try_from(length) else {
        return String::new();
    };
    let mut buffer = vec![0u16; length + 1];
    let copied = SendMessageW(dis.hwndItem, get, index, buffer.as_mut_ptr() as LPARAM);
    if copied == CB_ERR as LRESULT {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length])
}

/// Answers `WM_DRAWITEM` of combo boxes and list boxes.
pub unsafe fn draw_row(dis: &DRAWITEMSTRUCT, gfx: &Graphics, theme: &Theme) {
    let is_combo = dis.CtlType == ODT_COMBOBOX;
    if is_combo && dis.itemState & ODS_COMBOBOXEDIT != 0 {
        // The control draws its field also outside of WM_PAINT.
        redraw(dis.hwndItem);
        return;
    }
    let mut rc = dis.rcItem;
    let mut marked = false;
    if is_combo {
        let list = combo_info(dis.hwndItem).hwndList;
        if let Some(data) = list_data(list) {
            marked = data.chosen.get() == dis.itemID as isize;
            if list_range(list).last() > 0 {
                rc.right -= scale(STRIP, window_dpi(list));
            }
        }
    }
    let text = if dis.itemID == u32::MAX {
        String::new()
    } else {
        row_text(dis)
    };
    let selected = dis.itemState & ODS_SELECTED != 0 && dis.itemID != u32::MAX;
    let palette = theme.palette();
    let scale = Scale::of(window_dpi(dis.hwndItem));
    let size = Rect::of(&rc);
    gfx.paint(dis.hDC, &rc, Some(palette.surface), palette.surface, &|p| {
        let bounds = Rect::new(0.0, 0.0, size.w, size.h);
        let body = bounds.inset(scale.px(4.0), scale.px(1.0));
        if selected {
            p.fill_round(body, scale.px(RADIUS), palette.selection.0);
        }
        if marked {
            let height = scale.px(16.0);
            let y = ((bounds.h - height) / 2.0).round();
            let line = Rect::new(body.x, y, scale.px(3.0), height);
            p.fill_round(line, scale.px(1.5), palette.safe);
        }
        let color = if selected {
            palette.selection_text
        } else {
            palette.text
        };
        let label = bounds.inset(scale.px(14.0), 0.0);
        p.text(&text, label, scale.body(), Align::Left, color);
    });
}

unsafe fn is_open(combo: HWND) -> bool {
    SendMessageW(combo, CB_GETDROPPEDSTATE, 0, 0) != 0
}

unsafe fn is_under_pointer(hwnd: HWND) -> bool {
    let mut at = POINT { x: 0, y: 0 };
    GetCursorPos(&mut at);
    let mut rc: RECT = std::mem::zeroed();
    GetWindowRect(hwnd, &mut rc);
    at.x >= rc.left && at.x < rc.right && at.y >= rc.top && at.y < rc.bottom
}

unsafe fn paint_field(combo: HWND, data: &ComboData) {
    let (gfx, theme) = (&*data.style.gfx, &*data.style.theme);
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(combo, &mut ps);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(combo, &mut client);
    let edit = combo_info(combo).hwndItem;
    let has_edit = !edit.is_null() && edit != combo;
    if has_edit {
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(edit, &mut rc);
        MapWindowPoints(edit, combo, &mut rc as *mut RECT as *mut _, 2);
        ExcludeClipRect(hdc, rc.left, rc.top, rc.right, rc.bottom);
    }
    let text = if has_edit {
        String::new()
    } else {
        window_text(combo)
    };
    let palette = theme.palette();
    let scale = Scale::of(window_dpi(combo));
    let enabled = IsWindowEnabled(combo) != 0;
    let hot = enabled && data.hot.get();
    let typing = has_edit && GetFocus() == edit;
    let focused = shows_focus(combo);
    let surface = palette.surface;
    gfx.paint(hdc, &client, Some(surface), surface, &|p| {
        let bounds = Rect::of(&client);
        let radius = scale.px(RADIUS);
        if !has_edit {
            let alpha = match (enabled, hot) {
                (false, _) => 0.08,
                (_, true) => 0.28,
                _ => 0.16,
            };
            p.fill_round(bounds, radius, faded(palette.steel, alpha));
        }
        let (width, line) = if typing {
            (scale.px(2.0), palette.safe)
        } else {
            let strength = if hot { 0.9 } else { 0.5 };
            (1.0, mix(palette.line, palette.muted, strength))
        };
        p.stroke_round(bounds, radius, width, line);
        let color = faded(palette.text, if enabled { 1.0 } else { 0.5 });
        let arrow_w = scale.px(ARROW_WIDTH as f32);
        let label = Rect::new(
            scale.px(10.0),
            0.0,
            bounds.w - arrow_w - scale.px(10.0),
            bounds.h,
        );
        p.text(&text, label, scale.body(), Align::Left, color);
        let arrow = Rect::new(bounds.w - arrow_w, 0.0, arrow_w, bounds.h);
        let mark = icon::CHEVRON_DOWN.to_string();
        p.text(&mark, arrow, scale.icon(9.0), Align::Center, color);
        if focused {
            focus_frame(p, bounds, radius, &palette, scale);
        }
    });
    EndPaint(combo, &ps);
}

unsafe extern "system" fn combo_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let data = data as *mut ComboData;
    match msg {
        WM_PAINT => {
            paint_field(hwnd, &*data);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        // The wheel must not change the choice while the user only wants to scroll.
        WM_MOUSEWHEEL => {
            if is_open(hwnd) {
                scroll_wheel(combo_info(hwnd).hwndList, wparam);
            }
            return 0;
        }
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(combo_subclass), id);
            drop(Box::from_raw(data));
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_ENABLE
            | WM_SIZE
            | WM_SETTEXT
            | WM_COMMAND
            | WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_CAPTURECHANGED
            | WM_KEYDOWN
            | WM_TIMER
            | CB_SETCURSEL
            | CB_SHOWDROPDOWN
    ) {
        let hot = is_under_pointer(hwnd);
        let changed = (*data).hot.replace(hot) != hot;
        if changed || !matches!(msg, WM_MOUSEMOVE | WM_TIMER) {
            redraw(hwnd);
        }
    }
    result
}

unsafe fn list_data<'a>(list: HWND) -> Option<&'a ListData> {
    (GetWindowLongPtrW(list, GWLP_USERDATA) as *const ListData).as_ref()
}

unsafe fn list_range(list: HWND) -> Range {
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(list, &mut rc);
    let row = (SendMessageW(list, LB_GETITEMHEIGHT, 0, 0) as i32).max(1);
    Range {
        total: SendMessageW(list, LB_GETCOUNT, 0, 0) as i32,
        page: rc.bottom / row,
        pos: SendMessageW(list, LB_GETTOPINDEX, 0, 0) as i32,
    }
}

unsafe fn strip_of(list: HWND) -> RECT {
    let mut rc: RECT = std::mem::zeroed();
    GetClientRect(list, &mut rc);
    rc.left = rc.right - scale(STRIP, window_dpi(list));
    rc
}

unsafe fn paint_strip(list: HWND, data: &ListData) {
    let range = list_range(list);
    if range.last() == 0 {
        return;
    }
    let rc = strip_of(list);
    let palette = (*data.style.theme).palette();
    let scale = Scale::of(window_dpi(list));
    let wide = data.in_strip.get() || data.grab.get().is_some();
    let hdc = GetDC(list);
    let surface = palette.surface;
    (*data.style.gfx).paint(hdc, &rc, Some(surface), surface, &|p| {
        let bounds = Rect::of(&rc);
        let bounds = Rect::new(0.0, 0.0, bounds.w, bounds.h);
        scroll::paint_thumb(p, bounds, true, range, wide, &palette, scale);
    });
    ReleaseDC(list, hdc);
}

unsafe fn paint_list_frame(list: HWND, data: &ListData) {
    let mut rc: RECT = std::mem::zeroed();
    GetWindowRect(list, &mut rc);
    let rc = RECT {
        left: 0,
        top: 0,
        right: rc.right - rc.left,
        bottom: rc.bottom - rc.top,
    };
    let palette = (*data.style.theme).palette();
    let hdc = GetWindowDC(list);
    ExcludeClipRect(hdc, 1, 1, rc.right - 1, rc.bottom - 1);
    (*data.style.gfx).paint(hdc, &rc, Some(palette.line), palette.line, &|_| {});
    ReleaseDC(list, hdc);
}

unsafe fn scroll_list(list: HWND, pos: i32) {
    let range = list_range(list);
    let pos = pos.clamp(0, range.last());
    if pos != range.pos {
        SendMessageW(list, LB_SETTOPINDEX, pos as WPARAM, 0);
    }
}

unsafe fn scroll_wheel(list: HWND, wparam: WPARAM) {
    let notches = i32::from((wparam >> 16) as i16) as f32 / 120.0;
    let rows = (notches * WHEEL_ROWS as f32).round() as i32;
    scroll_list(list, list_range(list).pos - rows);
}

unsafe fn is_opening(list: HWND, data: &ListData, place: &WINDOWPOS) -> bool {
    let gets_size = place.flags & (SWP_NOSIZE | SWP_HIDEWINDOW) == 0;
    IsWindowVisible(list) == 0 && gets_size && is_open(data.combo)
}

unsafe extern "system" fn list_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let ptr = data as *mut ListData;
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(list_subclass), id);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ptr));
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let data = &*ptr;
    match msg {
        WM_NCPAINT => {
            paint_list_frame(hwnd, data);
            return 0;
        }
        // Windows gives the opening list its place and then slides it in. During the slide, the rest
        // of its frame shows the window below. A list that is visible already does not slide.
        WM_WINDOWPOSCHANGING if is_opening(hwnd, data, &*(lparam as *const WINDOWPOS)) => {
            (*(lparam as *mut WINDOWPOS)).flags |= SWP_SHOWWINDOW;
            data.chosen.set(SendMessageW(hwnd, LB_GETCURSEL, 0, 0));
            data.grab.set(None);
            data.in_strip.set(false);
        }
        WM_MOUSEWHEEL => {
            scroll_wheel(hwnd, wparam);
            return 0;
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let range = list_range(hwnd);
            let strip = strip_of(hwnd);
            let x = i32::from(lparam as i16);
            let y = i32::from((lparam >> 16) as i16);
            let inside = range.last() > 0
                && x >= strip.left
                && x < strip.right
                && y >= strip.top
                && y < strip.bottom;
            let bounds = Rect::of(&strip);
            let scale = Scale::of(window_dpi(hwnd));
            if let Some(grab) = data.grab.get() {
                if msg == WM_LBUTTONUP {
                    data.grab.set(None);
                } else {
                    let pos = scroll::drag(range, bounds, true, y as f32, grab, scale);
                    scroll_list(hwnd, pos);
                }
                data.in_strip.set(inside);
                paint_strip(hwnd, data);
                return 0;
            }
            if data.in_strip.replace(inside) != inside {
                paint_strip(hwnd, data);
            }
            if inside {
                if msg == WM_LBUTTONDOWN {
                    let (pos, grab) = scroll::press(range, bounds, true, y as f32, scale);
                    data.grab.set(grab);
                    scroll_list(hwnd, pos);
                    paint_strip(hwnd, data);
                }
                return 0;
            }
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if matches!(msg, WM_PAINT | WM_KEYDOWN | WM_MOUSEMOVE | LB_SETTOPINDEX) {
        paint_strip(hwnd, data);
    }
    result
}
