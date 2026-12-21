//! Owner-drawn and custom-drawn pieces: ListView cells, drive gauges, status bar, dark checkbox.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen, CreateSolidBrush,
    DeleteDC, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FillRect, GetDC, InvalidateRect,
    Polyline, ReleaseDC, SelectObject, SetBkMode, SetTextColor, DRAW_TEXT_FORMAT, DT_CALCRECT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, HDC, HFONT,
    PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{
    ImageList_AddMasked, ImageList_Create, ImageList_Destroy, BST_CHECKED, CDDS_ITEMPREPAINT,
    CDDS_PREPAINT, CDDS_SUBITEM, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED,
    CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYSUBITEMDRAW, CDRF_SKIPDEFAULT,
    DRAWITEMSTRUCT, EM_GETRECT, ILC_COLOR24, ILC_MASK, LVIR_BOUNDS, LVIS_SELECTED,
    LVM_GETITEMSTATE, LVM_GETSUBITEMRECT, LVM_SETIMAGELIST, LVSIL_STATE, NMCUSTOMDRAW, NMHDR,
    NMLVCUSTOMDRAW, NM_CUSTOMDRAW, SB_GETPARTS, SB_GETRECT, SB_GETTEXTLENGTHW, SB_GETTEXTW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowTextLengthW, SendMessageW, BM_GETCHECK, WM_ERASEBKGND, WM_GETFONT, WM_NCDESTROY,
    WM_NOTIFY, WM_PAINT,
};

use super::theme::{Palette, Theme};
use super::win::{scale, window_dpi, window_text};
use super::{UiRow, COL_SIZE, COL_TIER};
use crate::core::diagnostics::DriveSpaceInfo;
use crate::core::engine::format_bytes;

const GAUGE_MIN_CELL_WIDTH: i32 = 210;
const GAUGE_ROW_HEIGHT: i32 = 38;
const GAUGE_BAR_HEIGHT: i32 = 10;
const GAUGE_GAP: i32 = 16;
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

pub unsafe fn redraw(hwnd: HWND) {
    InvalidateRect(hwnd, null(), 0);
}

pub unsafe fn fill(hdc: HDC, rc: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(hdc, rc, brush);
    DeleteObject(brush);
}

unsafe fn draw_text(hdc: HDC, text: &str, rc: &RECT, color: u32, format: DRAW_TEXT_FORMAT) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = *rc;
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, color);
    DrawTextW(
        hdc,
        wide.as_ptr(),
        wide.len() as i32,
        &mut rc,
        format | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
    );
}

unsafe fn text_width(hdc: HDC, text: &str) -> i32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc: RECT = std::mem::zeroed();
    DrawTextW(
        hdc,
        wide.as_ptr(),
        wide.len() as i32,
        &mut rc,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    rc.right - rc.left
}

/// Largest visible row of each kind. Read-only rows (for example a 100 GB `.vhdx`) have their own
/// scale, because they would shrink every cleanable bar to nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BarScale {
    pub cleanable: u64,
    pub read_only: u64,
}

impl BarScale {
    pub fn of<'a>(rows: impl Iterator<Item = &'a UiRow>) -> Self {
        let mut result = Self::default();
        for row in rows {
            let slot = if row.read_only {
                &mut result.read_only
            } else {
                &mut result.cleanable
            };
            *slot = (*slot).max(row.bytes);
        }
        result
    }

    pub fn bar_width(&self, row: &UiRow, full_width: i32) -> i32 {
        let max = if row.read_only {
            self.read_only
        } else {
            self.cleanable
        };
        proportional_width(row.bytes, max, full_width)
    }
}

/// Non-zero values always get at least 2 px, so they stay visible.
fn proportional_width(value: u64, max: u64, full_width: i32) -> i32 {
    if value == 0 || max == 0 || full_width <= 0 {
        return 0;
    }
    let width = (value as f64 / max as f64 * full_width as f64).round() as i32;
    width.clamp(2.min(full_width), full_width)
}

/// Handles `NM_CUSTOMDRAW` of the results list: size bars and tier colors.
pub unsafe fn draw_list_cell(
    cd: &mut NMLVCUSTOMDRAW,
    row: Option<&UiRow>,
    bars: BarScale,
    palette: &Palette,
    dpi: u32,
) -> LRESULT {
    const SUBITEM_PREPAINT: u32 = CDDS_ITEMPREPAINT | CDDS_SUBITEM;
    match cd.nmcd.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW as LRESULT,
        CDDS_ITEMPREPAINT => {
            if let Some(color) = selected_background(cd, palette) {
                fill(cd.nmcd.hdc, &cd.nmcd.rc, color);
                cd.nmcd.uItemState &= !CDIS_SELECTED;
            }
            CDRF_NOTIFYSUBITEMDRAW as LRESULT
        }
        SUBITEM_PREPAINT => {
            let Some(row) = row else {
                return CDRF_DODEFAULT as LRESULT;
            };
            let background = selected_background(cd, palette);
            if cd.iSubItem == COL_SIZE as i32 {
                draw_size_cell(cd, row, bars, palette, background, dpi);
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            // The color sticks for the following cells, so set it for every column.
            cd.clrText = if cd.iSubItem == COL_TIER as i32 {
                tier_color(row, palette)
            } else {
                palette.text
            };
            cd.clrTextBk = background.unwrap_or(palette.surface);
            CDRF_NEWFONT as LRESULT
        }
        _ => CDRF_DODEFAULT as LRESULT,
    }
}

/// Own background of a selected row. The dark visual style barely marks one, and it ignores
/// `clrTextBk`, so the caller must also clear the selected state of the item.
unsafe fn selected_background(cd: &NMLVCUSTOMDRAW, palette: &Palette) -> Option<u32> {
    let list = cd.nmcd.hdr.hwndFrom;
    let (focused, unfocused) = palette.selection?;
    // `uItemState` is not reliable for lists with LVS_SHOWSELALWAYS.
    let selected = SendMessageW(
        list,
        LVM_GETITEMSTATE,
        cd.nmcd.dwItemSpec,
        LVIS_SELECTED as LPARAM,
    ) != 0;
    selected.then(|| {
        if GetFocus() == list {
            focused
        } else {
            unfocused
        }
    })
}

fn tier_color(row: &UiRow, palette: &Palette) -> u32 {
    if row.read_only {
        palette.read_only
    } else if row.tier == 1 {
        palette.tier1
    } else {
        palette.tier2
    }
}

unsafe fn draw_size_cell(
    cd: &NMLVCUSTOMDRAW,
    row: &UiRow,
    bars: BarScale,
    palette: &Palette,
    background: Option<u32>,
    dpi: u32,
) {
    // LVM_GETSUBITEMRECT takes the sub-item in `top` and the rectangle kind in `left`.
    let mut cell = RECT {
        left: LVIR_BOUNDS as i32,
        top: cd.iSubItem,
        right: 0,
        bottom: 0,
    };
    let list = cd.nmcd.hdr.hwndFrom;
    let item = cd.nmcd.dwItemSpec as WPARAM;
    if SendMessageW(
        list,
        LVM_GETSUBITEMRECT,
        item,
        &mut cell as *mut _ as LPARAM,
    ) == 0
    {
        return;
    }
    if let Some(color) = background {
        fill(cd.nmcd.hdc, &cell, color);
    }
    let inset = scale(2, dpi);
    let track = RECT {
        left: cell.left + inset,
        top: cell.top + inset,
        right: cell.right - inset,
        bottom: cell.bottom - inset,
    };
    let bar = RECT {
        right: track.left + bars.bar_width(row, track.right - track.left),
        ..track
    };
    let color = if row.read_only {
        palette.bar_read_only
    } else {
        palette.bar_cleanable
    };
    fill(cd.nmcd.hdc, &bar, color);
    let text_rc = RECT {
        right: cell.right - scale(6, dpi),
        ..cell
    };
    draw_text(
        cd.nmcd.hdc,
        &format_bytes(row.bytes),
        &text_rc,
        palette.text,
        DT_RIGHT,
    );
}

/// One drive plus the bytes that the checked rows would free on it.
pub struct DriveGauge {
    pub drive: DriveSpaceInfo,
    pub reclaimable: u64,
}

/// Number of gauges per line that keeps each one at or above the minimum width.
fn gauge_columns(count: usize, width: i32, dpi: u32) -> usize {
    let fit = (width / scale(GAUGE_MIN_CELL_WIDTH, dpi)).max(1) as usize;
    count.clamp(1, fit)
}

pub fn gauge_strip_height(count: usize, width: i32, dpi: u32) -> i32 {
    let columns = gauge_columns(count, width, dpi);
    count.max(1).div_ceil(columns) as i32 * scale(GAUGE_ROW_HEIGHT, dpi)
}

/// Splits a gauge bar into `(used that stays, reclaimable)` pixel widths.
fn gauge_segments(gauge: &DriveGauge, width: i32) -> (i32, i32) {
    let drive = &gauge.drive;
    let reclaimable = gauge.reclaimable.min(drive.used_bytes);
    let used = proportional_width(drive.used_bytes, drive.total_bytes, width);
    let reclaim = proportional_width(reclaimable, drive.total_bytes, width).min(used);
    (used - reclaim, reclaim)
}

fn capacity_label(bytes: u64) -> String {
    let gb = bytes as f64 / GB;
    if gb >= 1024.0 {
        format!("{:.2} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

/// `+X.XX GB`, or a smaller unit if the amount would round to zero.
fn reclaim_label(bytes: u64) -> String {
    let gb = bytes as f64 / GB;
    if gb >= 0.01 {
        format!("+{gb:.2} GB")
    } else {
        format!("+{}", format_bytes(bytes))
    }
}

/// Paints the strip through a memory bitmap, so that frequent updates do not flicker.
/// `gauges` is `None` until the first drive query returns.
pub unsafe fn draw_gauge_strip(
    dis: &DRAWITEMSTRUCT,
    gauges: Option<&[DriveGauge]>,
    theme: &Theme,
    font: HFONT,
    dpi: u32,
) {
    let area = RECT {
        left: 0,
        top: 0,
        right: dis.rcItem.right - dis.rcItem.left,
        bottom: dis.rcItem.bottom - dis.rcItem.top,
    };
    let mem_dc = CreateCompatibleDC(dis.hDC);
    let bitmap = CreateCompatibleBitmap(dis.hDC, area.right, area.bottom);
    if !mem_dc.is_null() && !bitmap.is_null() {
        let old_bitmap = SelectObject(mem_dc, bitmap);
        let old_font = SelectObject(mem_dc, font);
        fill(mem_dc, &area, theme.window_color());
        let muted = theme.palette().muted;
        match gauges {
            None => draw_text(mem_dc, "Reading drive space...", &area, muted, DT_LEFT),
            Some([]) => draw_text(mem_dc, "No fixed drives found.", &area, muted, DT_LEFT),
            Some(list) => draw_gauges(mem_dc, &area, list, theme.palette(), dpi),
        }
        BitBlt(
            dis.hDC,
            dis.rcItem.left,
            dis.rcItem.top,
            area.right,
            area.bottom,
            mem_dc,
            0,
            0,
            SRCCOPY,
        );
        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bitmap);
    }
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
    if !mem_dc.is_null() {
        DeleteDC(mem_dc);
    }
}

unsafe fn draw_gauges(hdc: HDC, area: &RECT, gauges: &[DriveGauge], palette: &Palette, dpi: u32) {
    let columns = gauge_columns(gauges.len(), area.right, dpi) as i32;
    let gap = scale(GAUGE_GAP, dpi);
    let cell_w = (area.right - gap * (columns - 1)) / columns;
    let row_h = scale(GAUGE_ROW_HEIGHT, dpi);
    let bar_h = scale(GAUGE_BAR_HEIGHT, dpi);

    for (index, gauge) in gauges.iter().enumerate() {
        let index = index as i32;
        let left = index % columns * (cell_w + gap);
        let top = index / columns * row_h;
        let bar_top = top + row_h - bar_h - scale(4, dpi);

        let mut label = RECT {
            left,
            top,
            right: left + cell_w,
            bottom: bar_top - scale(2, dpi),
        };
        if gauge.reclaimable > 0 {
            let gain = reclaim_label(gauge.reclaimable);
            draw_text(hdc, &gain, &label, palette.tier1, DT_RIGHT);
            label.right -= text_width(hdc, &gain) + scale(6, dpi);
        }
        let caption = format!(
            "{} {} free / {}",
            gauge.drive.root.trim_end_matches('\\'),
            capacity_label(gauge.drive.free_bytes),
            capacity_label(gauge.drive.total_bytes)
        );
        draw_text(
            hdc,
            &caption,
            &label,
            palette.text,
            DT_LEFT | DT_END_ELLIPSIS,
        );

        let (used, reclaim) = gauge_segments(gauge, cell_w);
        let segments = [
            (0, cell_w, palette.gauge_free),
            (0, used, palette.gauge_used),
            (used, used + reclaim, palette.gauge_reclaim),
        ];
        for (from, to, color) in segments {
            let rc = RECT {
                left: left + from,
                top: bar_top,
                right: left + to,
                bottom: bar_top + bar_h,
            };
            fill(hdc, &rc, color);
        }
    }
}

unsafe fn draw_check_box(
    hdc: HDC,
    outer: &RECT,
    checked: bool,
    border: u32,
    palette: &Palette,
    dpi: u32,
) {
    let size = outer.right - outer.left;
    fill(hdc, outer, border);
    if checked {
        let pen = CreatePen(PS_SOLID, scale(2, dpi), palette.surface);
        let old_pen = SelectObject(hdc, pen);
        let at = |x: i32, y: i32| POINT {
            x: outer.left + size * x / 13,
            y: outer.top + size * y / 13,
        };
        let mark = [at(3, 6), at(5, 9), at(10, 3)];
        Polyline(hdc, mark.as_ptr(), mark.len() as i32);
        SelectObject(hdc, old_pen);
        DeleteObject(pen);
    } else {
        let inner = RECT {
            left: outer.left + 1,
            top: outer.top + 1,
            right: outer.right - 1,
            bottom: outer.bottom - 1,
        };
        fill(hdc, &inner, palette.surface);
    }
}

/// Replaces the check boxes of the ListView, which stay bright white in dark mode. A theme change
/// restores the default images, so call this after every change.
pub unsafe fn install_check_images(listview: HWND, palette: &Palette, dpi: u32) {
    const TRANSPARENT_KEY: u32 = 0x00FF_00FF;
    let cell = scale(16, dpi);
    let size = scale(13, dpi);
    let images = ImageList_Create(cell, cell, ILC_COLOR24 | ILC_MASK, 2, 0);
    if images == 0 {
        return;
    }
    let screen = GetDC(null_mut());
    let dc = CreateCompatibleDC(screen);
    let bitmap = CreateCompatibleBitmap(screen, cell * 2, cell);
    let old_bitmap = SelectObject(dc, bitmap);
    let strip = RECT {
        left: 0,
        top: 0,
        right: cell * 2,
        bottom: cell,
    };
    fill(dc, &strip, TRANSPARENT_KEY);
    for (index, checked) in [false, true].into_iter().enumerate() {
        let left = index as i32 * cell + (cell - size) / 2;
        let top = (cell - size) / 2;
        let outer = RECT {
            left,
            top,
            right: left + size,
            bottom: top + size,
        };
        let border = if checked {
            palette.accent
        } else {
            palette.muted
        };
        draw_check_box(dc, &outer, checked, border, palette, dpi);
    }
    SelectObject(dc, old_bitmap);
    ImageList_AddMasked(images, bitmap, TRANSPARENT_KEY);
    DeleteObject(bitmap);
    DeleteDC(dc);
    ReleaseDC(null_mut(), screen);

    let previous = SendMessageW(
        listview,
        LVM_SETIMAGELIST,
        LVSIL_STATE as WPARAM,
        images as LPARAM,
    );
    if previous != 0 {
        ImageList_Destroy(previous);
    }
}

const FILTER_HINT: &str = "Name, category, or path (Ctrl+F)";

/// The standard cue banner is almost unreadable in dark mode. `theme` must outlive the window.
pub unsafe fn install_filter_hint(edit: HWND, theme: *const Theme) {
    SetWindowSubclass(edit, Some(filter_hint_subclass), 1, theme as usize);
}

unsafe extern "system" fn filter_hint_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    theme: usize,
) -> LRESULT {
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if msg == WM_PAINT && GetWindowTextLengthW(hwnd) == 0 {
        let theme = &*(theme as *const Theme);
        let mut rc: RECT = std::mem::zeroed();
        SendMessageW(hwnd, EM_GETRECT, 0, &mut rc as *mut _ as LPARAM);
        let hdc = GetDC(hwnd);
        let old_font = SelectObject(hdc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
        let format = DT_LEFT | DT_END_ELLIPSIS;
        draw_text(hdc, FILTER_HINT, &rc, theme.palette().muted, format);
        SelectObject(hdc, old_font);
        ReleaseDC(hwnd, hdc);
    } else if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(filter_hint_subclass), id);
    }
    result
}

/// Themed checkboxes always use black text, which is unreadable on a dark window.
pub unsafe fn draw_dark_checkbox(cd: &NMCUSTOMDRAW, theme: &Theme, dpi: u32) -> LRESULT {
    if !theme.is_dark() || cd.dwDrawStage != CDDS_PREPAINT {
        return CDRF_DODEFAULT as LRESULT;
    }
    let palette = theme.palette();
    let button = cd.hdr.hwndFrom;
    let hdc = cd.hdc;
    let disabled = cd.uItemState & CDIS_DISABLED != 0;
    let hot = cd.uItemState & CDIS_HOT != 0;
    let checked = SendMessageW(button, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT;

    fill(hdc, &cd.rc, palette.bg);
    let size = scale(13, dpi);
    let top = cd.rc.top + (cd.rc.bottom - cd.rc.top - size) / 2;
    let outer = RECT {
        left: cd.rc.left,
        top,
        right: cd.rc.left + size,
        bottom: top + size,
    };
    let border = if !disabled && (checked || hot) {
        palette.accent
    } else {
        palette.muted
    };
    draw_check_box(hdc, &outer, checked, border, palette, dpi);

    let text_rc = RECT {
        left: outer.right + scale(5, dpi),
        ..cd.rc
    };
    let text_color = if disabled {
        palette.muted
    } else {
        palette.text
    };
    draw_text(hdc, &window_text(button), &text_rc, text_color, DT_LEFT);
    if cd.uItemState & CDIS_FOCUS != 0 {
        DrawFocusRect(hdc, &text_rc);
    }
    CDRF_SKIPDEFAULT as LRESULT
}

/// The header control reports to the ListView, not to the main window, so its text color can only
/// be changed from a ListView subclass. `theme` must outlive the window.
pub unsafe fn install_header_colors(listview: HWND, theme: *const Theme) {
    SetWindowSubclass(listview, Some(listview_subclass), 1, theme as usize);
}

unsafe extern "system" fn listview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    theme: usize,
) -> LRESULT {
    if msg == WM_NOTIFY && (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW {
        let theme = &*(theme as *const Theme);
        let cd = &*(lparam as *const NMCUSTOMDRAW);
        if theme.is_dark() {
            if cd.dwDrawStage == CDDS_PREPAINT {
                return CDRF_NOTIFYITEMDRAW as LRESULT;
            }
            if cd.dwDrawStage == CDDS_ITEMPREPAINT {
                SetTextColor(cd.hdc, theme.palette().text);
                return CDRF_DODEFAULT as LRESULT;
            }
        }
    }
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(listview_subclass), id);
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// The status bar has no dark visual style and no text color setting, so dark mode paints all of
/// it, including the area of the size grip. `theme` must outlive the window.
pub unsafe fn install_status_bar_colors(statusbar: HWND, theme: *const Theme) {
    SetWindowSubclass(statusbar, Some(status_bar_subclass), 1, theme as usize);
}

unsafe extern "system" fn status_bar_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    theme: usize,
) -> LRESULT {
    let theme = &*(theme as *const Theme);
    match msg {
        WM_PAINT if theme.is_dark() => {
            paint_dark_status_bar(hwnd, theme);
            return 0;
        }
        WM_ERASEBKGND if theme.is_dark() => return 1,
        WM_NCDESTROY => {
            RemoveWindowSubclass(hwnd, Some(status_bar_subclass), id);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

unsafe fn paint_dark_status_bar(hwnd: HWND, theme: &Theme) {
    let mut paint: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut paint);
    theme.erase_background(hwnd, hdc);
    let font = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
    let old_font = SelectObject(hdc, font);
    let parts = SendMessageW(hwnd, SB_GETPARTS, 0, 0).max(0) as usize;
    for part in 0..parts {
        let mut rc: RECT = std::mem::zeroed();
        SendMessageW(hwnd, SB_GETRECT, part, &mut rc as *mut _ as LPARAM);
        // The low word is the length without the terminator.
        let len = SendMessageW(hwnd, SB_GETTEXTLENGTHW, part, 0) as usize & 0xFFFF;
        let mut text = vec![0u16; len + 1];
        SendMessageW(hwnd, SB_GETTEXTW, part, text.as_mut_ptr() as LPARAM);
        rc.left += scale(4, window_dpi(hwnd));
        draw_text(
            hdc,
            &String::from_utf16_lossy(&text[..len]),
            &rc,
            theme.palette().text,
            DT_LEFT | DT_END_ELLIPSIS,
        );
    }
    SelectObject(hdc, old_font);
    EndPaint(hwnd, &paint);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gauge(used: u64, total: u64, reclaimable: u64) -> DriveGauge {
        DriveGauge {
            drive: DriveSpaceInfo {
                root: r"C:\".into(),
                total_bytes: total,
                free_bytes: total - used,
                used_bytes: used,
            },
            reclaimable,
        }
    }

    #[test]
    fn gauge_segments_never_exceed_used_space() {
        assert_eq!(gauge_segments(&gauge(50, 100, 0), 200), (100, 0));
        assert_eq!(gauge_segments(&gauge(50, 100, 10), 200), (80, 20));
        assert_eq!(gauge_segments(&gauge(50, 100, 999), 200), (0, 100));
        // A tiny gain stays visible.
        assert_eq!(gauge_segments(&gauge(500_000, 1_000_000, 1), 200), (98, 2));
        assert_eq!(gauge_segments(&gauge(0, 0, 0), 200), (0, 0));
    }

    #[test]
    fn gauge_labels_and_wrapping() {
        let gb = GB as u64;
        assert_eq!(capacity_label(476 * gb), "476 GB");
        assert_eq!(capacity_label(42 * gb + gb / 10), "42.1 GB");
        assert_eq!(capacity_label(2048 * gb), "2.00 TB");
        assert_eq!(reclaim_label(3 * gb + gb / 4), "+3.25 GB");
        assert_eq!(reclaim_label(2048), "+2.0 KB");
        assert_eq!(gauge_strip_height(2, 900, 96), GAUGE_ROW_HEIGHT);
        assert_eq!(gauge_strip_height(5, 900, 96), 2 * GAUGE_ROW_HEIGHT);
        assert_eq!(gauge_strip_height(0, 900, 96), GAUGE_ROW_HEIGHT);
    }
}
