//! Custom drawing of standard controls: buttons, list rows, list header, and the filter hint. The
//! controls stay real Win32 controls, so keyboard, focus, and screen readers work without more code.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, ExcludeClipRect, FillRect, GetDC, GetWindowDC, InvalidateRect, OffsetRect,
    RedrawWindow, ReleaseDC, SelectObject, SetBkMode, SetTextColor, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HFONT, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE,
    TRANSPARENT,
};
use windows_sys::Win32::UI::Controls::{
    ImageList_AddMasked, ImageList_Create, ImageList_Destroy, BST_CHECKED, CDDS_ITEMPREPAINT,
    CDDS_POSTPAINT, CDDS_PREPAINT, CDIS_DISABLED, CDIS_FOCUS, CDIS_HOT, CDIS_SELECTED,
    CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, CDRF_SKIPDEFAULT, DRAWITEMSTRUCT,
    EM_GETRECT, HDF_RIGHT, HDF_SORTDOWN, HDF_SORTUP, HDITEMW, HDI_FORMAT, HDI_TEXT,
    HDM_GETITEMRECT, HDM_GETITEMW, ILC_COLOR24, ILC_MASK, LVIS_FOCUSED, LVIS_SELECTED,
    LVM_GETCOLUMNWIDTH, LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETITEMRECT, LVM_GETITEMSTATE,
    LVM_SETIMAGELIST, LVSIL_SMALL, LVSIL_STATE, NMCUSTOMDRAW, NMHDR, NMLVCUSTOMDRAW, NM_CUSTOMDRAW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, GetWindowTextLengthW, SendMessageW, BM_GETCHECK, HTCLIENT,
    UISF_HIDEFOCUS, WM_ENABLE, WM_GETFONT, WM_KILLFOCUS, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST,
    WM_NCPAINT, WM_NOTIFY, WM_PAINT, WM_QUERYUISTATE, WM_SETFOCUS,
};

use super::gfx::{faded, mix, Align, Graphics, Painter, Rect, Scale};
use super::theme::{Palette, Theme};
use super::win::{scale, window_dpi, window_text};
use super::{tree, UiRow, COLUMNS, COL_CATEGORY, COL_FILES, COL_NAME, COL_SIZE, COL_TIER};
use crate::core::engine::format_bytes;

pub const ROW_HEIGHT: i32 = 32;
const CHECK_CELL_WIDTH: i32 = 30;
const CHECK_SIZE: f32 = 16.0;
const RADIUS: f32 = 4.0;

/// Code points of Segoe Fluent Icons and Segoe MDL2 Assets.
pub mod icon {
    pub const SEARCH: char = '\u{E721}';
    pub const DELETE: char = '\u{E74D}';
    pub const PREVIEW: char = '\u{E890}';
    pub const STOP: char = '\u{E71A}';
    pub const SHIELD: char = '\u{EA18}';
    pub const LOCK: char = '\u{E72E}';
    pub const CHECK: char = '\u{E73E}';
    pub const UP: char = '\u{E74A}';
    pub const REFRESH: char = '\u{E72C}';
    pub const CHEVRON_DOWN: char = '\u{E70D}';
    pub const CHEVRON_UP: char = '\u{E70E}';
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    pub const DOWNLOAD: char = '\u{E896}';
    pub const HELP: char = '\u{E897}';
    pub const INFO: char = '\u{E946}';
    pub const WARNING: char = '\u{E7BA}';
}

pub unsafe fn redraw(hwnd: HWND) {
    InvalidateRect(hwnd, null(), 0);
}

/// Draws `hwnd` and its controls again, with the background.
pub unsafe fn redraw_all(hwnd: HWND) {
    const FLAGS: u32 = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN;
    RedrawWindow(hwnd, null(), null_mut(), FLAGS);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ButtonKind {
    /// The next step. Only one button on the screen has this look.
    Primary,
    /// The next step deletes files or stops something.
    Caution,
    Normal,
    /// No frame until the pointer is on it.
    Quiet,
    /// Radio button that switches the view.
    Tab,
    /// Check box with the look of an on/off switch.
    Switch,
    CheckBox,
}

#[derive(Debug, Clone, Copy)]
pub struct ButtonLook {
    pub kind: ButtonKind,
    pub icon: Option<char>,
    /// The button opens a menu.
    pub menu: bool,
}

pub const fn look(kind: ButtonKind, icon: Option<char>) -> ButtonLook {
    ButtonLook {
        kind,
        icon,
        menu: false,
    }
}

/// `true` if the focus frame must be visible. Windows hides it while the user works with a mouse.
pub unsafe fn shows_focus(hwnd: HWND) -> bool {
    GetFocus() == hwnd
        && SendMessageW(hwnd, WM_QUERYUISTATE, 0, 0) as usize & UISF_HIDEFOCUS as usize == 0
}

/// Handles `NM_CUSTOMDRAW` of a button. `background` is `None` on Mica.
pub unsafe fn draw_button(
    cd: &NMCUSTOMDRAW,
    gfx: &Graphics,
    theme: &Theme,
    look: ButtonLook,
    background: Option<u32>,
) -> LRESULT {
    if cd.dwDrawStage & CDDS_PREPAINT == 0 {
        return CDRF_DODEFAULT as LRESULT;
    }
    let hwnd = cd.hdr.hwndFrom;
    let state = ButtonState {
        label: window_text(hwnd).replace('&', ""),
        checked: SendMessageW(hwnd, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT,
        disabled: cd.uItemState & CDIS_DISABLED != 0,
        hot: cd.uItemState & CDIS_HOT != 0,
        pressed: cd.uItemState & CDIS_SELECTED != 0,
        focused: cd.uItemState & CDIS_FOCUS != 0 && shows_focus(hwnd),
    };
    let scale = Scale::of(window_dpi(hwnd));
    let palette = theme.palette();
    let size = Rect::of(&cd.rc);
    let bounds = Rect::new(0.0, 0.0, size.w, size.h);
    gfx.paint(cd.hdc, &cd.rc, background, palette.window, &|p| {
        paint_button(p, bounds, &state, look, &palette, scale)
    });
    CDRF_SKIPDEFAULT as LRESULT
}

struct ButtonState {
    label: String,
    checked: bool,
    disabled: bool,
    hot: bool,
    pressed: bool,
    focused: bool,
}

fn paint_button(
    p: &Painter,
    bounds: Rect,
    state: &ButtonState,
    look: ButtonLook,
    palette: &Palette,
    scale: Scale,
) {
    let radius = scale.px(RADIUS);
    let enabled = !state.disabled;
    let body = bounds.inset(scale.px(1.0), scale.px(1.0));
    let mut text_color = if enabled {
        faded(palette.text, 1.0)
    } else {
        faded(palette.muted, 0.6)
    };
    // Translucent steel looks right on Mica and on solid backgrounds.
    let layer = |alpha: f32| faded(palette.steel, alpha);
    match look.kind {
        ButtonKind::Switch | ButtonKind::CheckBox => {
            return paint_toggle(p, bounds, state, look.kind, palette, scale);
        }
        ButtonKind::Tab => {
            if state.hot || state.pressed {
                p.fill_round(body, radius, layer(0.18));
            }
            if state.checked {
                let width = scale.px(20.0);
                let mark = Rect::new(
                    (bounds.w - width) / 2.0,
                    bounds.h - scale.px(4.0),
                    width,
                    scale.px(3.0),
                );
                p.fill_round(mark, scale.px(1.5), palette.safe);
            } else {
                text_color = faded(palette.muted, 1.0);
            }
        }
        ButtonKind::Primary | ButtonKind::Caution if enabled => {
            let (fill, on_fill) = if look.kind == ButtonKind::Primary {
                (palette.safe, palette.on_safe)
            } else {
                (palette.review, palette.on_review)
            };
            let shade = match (state.pressed, state.hot) {
                (true, _) => mix(fill, palette.text, 0.18),
                (_, true) => mix(fill, palette.text, 0.09),
                _ => fill,
            };
            p.fill_round(body, radius, shade);
            text_color = faded(on_fill, 1.0);
        }
        ButtonKind::Primary | ButtonKind::Caution | ButtonKind::Normal => {
            let alpha = match (enabled, state.pressed, state.hot) {
                (false, ..) => 0.08,
                (_, true, _) => 0.36,
                (_, _, true) => 0.28,
                _ => 0.16,
            };
            p.fill_round(body, radius, layer(alpha));
            p.stroke_round(body, radius, 1.0, layer(if enabled { 0.45 } else { 0.2 }));
        }
        ButtonKind::Quiet => {
            if enabled && (state.hot || state.pressed) {
                p.fill_round(body, radius, layer(if state.pressed { 0.3 } else { 0.18 }));
            }
        }
    }

    let font = if state.checked || matches!(look.kind, ButtonKind::Primary | ButtonKind::Caution) {
        scale.strong()
    } else {
        scale.body()
    };
    let icon_font = scale.icon(14.0);
    let gap = scale.px(8.0);
    let icon_w = if look.icon.is_some() {
        scale.px(16.0)
    } else {
        0.0
    };
    let arrow_w = if look.menu { scale.px(12.0) } else { 0.0 };
    let text_w = p.text_width(&state.label, font);
    let gaps = [icon_w > 0.0 && text_w > 0.0, arrow_w > 0.0];
    let gaps = gaps.iter().filter(|g| **g).count() as f32 * gap;
    let content = (icon_w + arrow_w + text_w + gaps).min(bounds.w - scale.px(8.0));
    let mut x = ((bounds.w - content) / 2.0).round();
    let end = x + content;
    if let Some(icon) = look.icon {
        let cell = Rect::new(x, 0.0, icon_w, bounds.h);
        p.text(
            &icon.to_string(),
            cell,
            icon_font,
            Align::Center,
            text_color,
        );
        x += icon_w + gap;
    }
    let text_end = end - if look.menu { arrow_w + gap } else { 0.0 };
    let label = Rect::new(x, 0.0, text_end - x, bounds.h);
    p.text(&state.label, label, font, Align::Left, text_color);
    if look.menu {
        let cell = Rect::new(end - arrow_w, 0.0, arrow_w, bounds.h);
        let arrow = icon::CHEVRON_DOWN.to_string();
        p.text(&arrow, cell, scale.icon(9.0), Align::Center, text_color);
    }
    if state.focused {
        focus_frame(p, bounds, radius, palette, scale);
    }
}

pub fn focus_frame(p: &Painter, bounds: Rect, radius: f32, palette: &Palette, scale: Scale) {
    p.stroke_round(bounds, radius, scale.px(2.0), palette.text);
}

fn paint_toggle(
    p: &Painter,
    bounds: Rect,
    state: &ButtonState,
    kind: ButtonKind,
    palette: &Palette,
    scale: Scale,
) {
    let strength = if state.disabled { 0.5 } else { 1.0 };
    let left = scale.px(4.0);
    let text_x = if kind == ButtonKind::Switch {
        let (w, h) = (scale.px(36.0), scale.px(18.0));
        let track = Rect::new(left, ((bounds.h - h) / 2.0).round(), w, h);
        let knob = scale.px(if state.hot { 13.0 } else { 12.0 });
        let margin = (h - knob) / 2.0;
        let (knob_x, knob_ink) = if state.checked {
            p.fill_round(track, h / 2.0, faded(palette.safe, strength));
            (track.right() - margin - knob, palette.on_safe)
        } else {
            p.stroke_round(track, h / 2.0, 1.0, faded(palette.muted, strength));
            (track.x + margin, palette.muted)
        };
        let knob = Rect::new(knob_x, track.y + margin, knob, knob);
        p.fill_round(knob, knob.w / 2.0, faded(knob_ink, strength));
        track.right() + scale.px(8.0)
    } else {
        let size = scale.px(CHECK_SIZE);
        let outer = Rect::new(left, ((bounds.h - size) / 2.0).round(), size, size);
        check_box(p, outer, state.checked, palette, scale);
        outer.right() + scale.px(8.0)
    };
    let label = Rect::new(text_x, 0.0, bounds.w - text_x, bounds.h);
    let ink = faded(palette.text, strength);
    p.text(&state.label, label, scale.body(), Align::Left, ink);
    if state.focused {
        focus_frame(p, bounds, scale.px(RADIUS), palette, scale);
    }
}

fn check_box(p: &Painter, outer: Rect, checked: bool, palette: &Palette, scale: Scale) {
    let radius = scale.px(3.0);
    if checked {
        p.fill_round(outer, radius, palette.safe);
        let mark = icon::CHECK.to_string();
        p.text(
            &mark,
            outer,
            scale.icon(11.0),
            Align::Center,
            palette.on_safe,
        );
    } else {
        p.stroke_round(outer, radius, 1.0, palette.muted);
    }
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

    pub fn bar_width(&self, row: &UiRow, full_width: f32) -> f32 {
        let max = if row.read_only {
            self.read_only
        } else {
            self.cleanable
        };
        proportional_width(row.bytes, max, full_width)
    }
}

/// Values above zero always get at least 2 px, so they stay visible.
pub fn proportional_width(value: u64, max: u64, full_width: f32) -> f32 {
    if value == 0 || max == 0 || full_width <= 0.0 {
        return 0.0;
    }
    let width = (value as f64 / max as f64 * f64::from(full_width)) as f32;
    width.round().clamp(2f32.min(full_width), full_width)
}

pub fn tier_color(row: &UiRow, palette: &Palette) -> u32 {
    if row.read_only {
        palette.steel
    } else if row.tier == 1 {
        palette.safe
    } else {
        palette.review
    }
}

/// The visual style of the list draws column lines below and beside the rows.
unsafe fn clear_empty_area(cd: &NMLVCUSTOMDRAW, color: u32) {
    let list = cd.nmcd.hdr.hwndFrom;
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(list, &mut client);
    let mut header: RECT = std::mem::zeroed();
    GetClientRect(SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND, &mut header);
    // `left` selects the bounds of the full row.
    let mut row: RECT = std::mem::zeroed();
    let last = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0) - 1;
    let found = last >= 0
        && SendMessageW(
            list,
            LVM_GETITEMRECT,
            last as WPARAM,
            &mut row as *mut _ as LPARAM,
        ) != 0;
    let (right, bottom) = if found {
        (row.right, row.bottom.max(header.bottom))
    } else {
        (client.right, header.bottom)
    };
    let brush = CreateSolidBrush(color);
    for area in [
        RECT {
            top: bottom,
            ..client
        },
        RECT {
            left: right,
            top: header.bottom,
            ..client
        },
    ] {
        if area.left < area.right && area.top < area.bottom {
            FillRect(cd.nmcd.hdc, &area, brush);
        }
    }
    DeleteObject(brush);
}

/// Handles `NM_CUSTOMDRAW` of the results list. Draws each row completely, with its check box.
pub unsafe fn draw_list_row(
    cd: &NMLVCUSTOMDRAW,
    row: Option<&UiRow>,
    bars: BarScale,
    elevated: bool,
    gfx: &Graphics,
    theme: &Theme,
) -> LRESULT {
    match (cd.nmcd.dwDrawStage, row) {
        (CDDS_PREPAINT, _) => return (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
        (CDDS_POSTPAINT, _) => {
            clear_empty_area(cd, theme.palette().surface);
            return CDRF_DODEFAULT as LRESULT;
        }
        (CDDS_ITEMPREPAINT, Some(_)) => {}
        _ => return CDRF_DODEFAULT as LRESULT,
    }
    let Some(row) = row else {
        return CDRF_DODEFAULT as LRESULT;
    };
    let list = cd.nmcd.hdr.hwndFrom;
    let state = SendMessageW(
        list,
        LVM_GETITEMSTATE,
        cd.nmcd.dwItemSpec,
        (LVIS_SELECTED | LVIS_FOCUSED) as LPARAM,
    ) as u32;
    let list_focused = GetFocus() == list;
    let selected = state & LVIS_SELECTED != 0;
    let focus_ring = state & LVIS_FOCUSED != 0 && shows_focus(list);
    let hot = cd.nmcd.uItemState & CDIS_HOT != 0;

    let mut x = 0.0;
    let columns: [Rect; COLUMNS.len()] = std::array::from_fn(|index| {
        let width = SendMessageW(list, LVM_GETCOLUMNWIDTH, index, 0) as f32;
        let cell = Rect::new(x, 0.0, width, (cd.nmcd.rc.bottom - cd.nmcd.rc.top) as f32);
        x += width;
        cell
    });
    let scale = Scale::of(window_dpi(list));
    let palette = theme.palette();
    let (background, text) = match (selected, list_focused) {
        (true, true) => (palette.selection.0, palette.selection_text),
        (true, false) => (palette.selection.1, palette.selection_text),
        _ if hot => (palette.hover, palette.text),
        _ => (palette.surface, palette.text),
    };
    gfx.paint(
        cd.nmcd.hdc,
        &cd.nmcd.rc,
        Some(background),
        background,
        &|p| {
            let ink = RowInk {
                text,
                muted: if selected && theme.is_high_contrast() {
                    text
                } else {
                    palette.muted
                },
            };
            paint_row(p, row, &columns, bars, elevated, ink, &palette, scale);
            if focus_ring {
                let width = (cd.nmcd.rc.right - cd.nmcd.rc.left) as f32;
                let bounds = Rect::new(0.0, 0.0, width, columns[0].h);
                focus_frame(p, bounds, scale.px(RADIUS), &palette, scale);
            }
        },
    );
    CDRF_SKIPDEFAULT as LRESULT
}

struct RowInk {
    text: u32,
    muted: u32,
}

#[allow(clippy::too_many_arguments)]
fn paint_row(
    p: &Painter,
    row: &UiRow,
    columns: &[Rect],
    bars: BarScale,
    elevated: bool,
    ink: RowInk,
    palette: &Palette,
    scale: Scale,
) {
    let height = columns[COL_NAME].h;
    let check = scale.px(CHECK_SIZE);
    let outer = Rect::new(
        scale.px(8.0),
        ((height - check) / 2.0).round(),
        check,
        check,
    );
    if row.read_only {
        let mark = icon::LOCK.to_string();
        p.text(&mark, outer, scale.icon(12.0), Align::Center, ink.muted);
    } else {
        check_box(p, outer, row.checked, palette, scale);
    }

    let cell = |index: usize| columns[index].inset(scale.px(6.0), 0.0);
    let body = scale.body();
    let name_x = scale.px(CHECK_CELL_WIDTH as f32 + 4.0);
    let mut name = Rect::new(
        name_x,
        0.0,
        columns[COL_NAME].right() - name_x - scale.px(6.0),
        height,
    );
    let shield = scale.px(18.0);
    let needs_admin = row.requires_admin && !elevated;
    if needs_admin {
        name.w -= shield;
    }
    let end = p.run(&row.name, name, body, ink.text);
    if needs_admin {
        let mark = Rect::new(end + scale.px(4.0), 0.0, shield, height);
        let shield = icon::SHIELD.to_string();
        p.text(&shield, mark, scale.icon(12.0), Align::Left, ink.muted);
    }

    let tier = cell(COL_TIER);
    let key = scale.px(8.0);
    let square = Rect::new(tier.x, ((height - key) / 2.0).round(), key, key);
    if tier.w > 0.0 {
        p.fill_round(square, scale.px(2.0), tier_color(row, palette));
        let label = Rect::new(
            square.right() + scale.px(6.0),
            0.0,
            tier.right() - square.right() - scale.px(6.0),
            height,
        );
        p.text(&row.tier_label, label, body, Align::Left, ink.text);
    }
    p.text(
        &row.category,
        cell(COL_CATEGORY),
        body,
        Align::Left,
        ink.muted,
    );

    let size = cell(COL_SIZE);
    let figures = scale.figures(14.0, 400);
    let number_w = scale.px(68.0);
    p.text(
        &format_bytes(row.bytes),
        size,
        figures,
        Align::Right,
        ink.text,
    );
    let bar_h = scale.px(6.0);
    let track = Rect::new(
        size.x,
        ((height - bar_h) / 2.0).round(),
        size.w - number_w,
        bar_h,
    );
    let bar = Rect {
        w: bars.bar_width(row, track.w),
        ..track
    };
    p.fill_round(bar, scale.px(1.0), tier_color(row, palette));

    let files = tree::group_digits(row.files);
    p.text(&files, cell(COL_FILES), figures, Align::Right, ink.muted);
    p.text(
        &row.status,
        cell(columns.len() - 1),
        body,
        Align::Left,
        ink.muted,
    );
}

/// Empty images: the small image sets the row height, and the state image reserves the space where
/// a click changes the check. `draw_list_row` draws the visible box.
pub unsafe fn install_row_images(listview: HWND, dpi: u32) {
    let height = scale(ROW_HEIGHT, dpi);
    for (kind, width, count) in [
        (LVSIL_SMALL, 1, 1),
        (LVSIL_STATE, scale(CHECK_CELL_WIDTH, dpi), 2),
    ] {
        const KEY: u32 = 0x00FF_00FF;
        let images = ImageList_Create(width, height, ILC_COLOR24 | ILC_MASK, count, 0);
        if images == 0 {
            return;
        }
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width * count, height);
        let old = SelectObject(dc, bitmap);
        let brush = CreateSolidBrush(KEY);
        let all = RECT {
            left: 0,
            top: 0,
            right: width * count,
            bottom: height,
        };
        FillRect(dc, &all, brush);
        DeleteObject(brush);
        SelectObject(dc, old);
        ImageList_AddMasked(images, bitmap, KEY);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(null_mut(), screen);
        let previous = SendMessageW(listview, LVM_SETIMAGELIST, kind as WPARAM, images as LPARAM);
        if previous != 0 {
            ImageList_Destroy(previous);
        }
    }
}

const FILTER_HINT: &str = "Filter by name, category, or path";

/// Gives the filter box a frame, an icon, and a hint. The standard cue banner is almost unreadable
/// in dark mode, and an EDIT control always writes at the top of its client area.
pub unsafe fn install_filter_style(edit: HWND, style: HeaderStyle) {
    let data = Box::into_raw(Box::new(style)) as usize;
    SetWindowSubclass(edit, Some(filter_subclass), 1, data);
}

/// Space around the text line of the filter box.
unsafe fn filter_text_rect(edit: HWND, rc: &mut RECT) {
    let scale = Scale::of(window_dpi(edit));
    let line = scale.px(19.0) as i32;
    rc.top += ((rc.bottom - rc.top - line) / 2).max(1);
    rc.bottom = (rc.top + line).min(rc.bottom);
    rc.left += scale.px(32.0) as i32;
    rc.right -= scale.px(6.0) as i32;
}

unsafe fn draw_filter_frame(edit: HWND, gfx: &Graphics, theme: &Theme) {
    let mut window: RECT = std::mem::zeroed();
    GetWindowRect(edit, &mut window);
    let mut text = window;
    filter_text_rect(edit, &mut text);
    let (dx, dy) = (-window.left, -window.top);
    OffsetRect(&mut window, dx, dy);
    OffsetRect(&mut text, dx, dy);
    let hdc = GetWindowDC(edit);
    ExcludeClipRect(hdc, text.left, text.top, text.right, text.bottom);
    let palette = theme.palette();
    let scale = Scale::of(window_dpi(edit));
    let focused = GetFocus() == edit;
    let surface = palette.surface;
    gfx.paint(hdc, &window, Some(surface), surface, &|p| {
        let half = scale.px(0.5);
        let frame = Rect::of(&window).inset(half, half);
        let (width, color) = if focused {
            (scale.px(2.0), palette.safe)
        } else {
            (scale.px(1.0), mix(palette.line, palette.muted, 0.5))
        };
        p.stroke_round(frame.inset(half, half), scale.px(4.0), width, color);
        let cell = Rect::new(scale.px(4.0), 0.0, scale.px(26.0), frame.bottom());
        let search = icon::SEARCH.to_string();
        p.text(
            &search,
            cell,
            scale.icon(13.0),
            Align::Center,
            palette.muted,
        );
    });
    ReleaseDC(edit, hdc);
}

unsafe extern "system" fn filter_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let style = data as *mut HeaderStyle;
    let (gfx, theme) = (&*(*style).gfx, &*(*style).theme);
    match msg {
        // Both forms of `lparam` start with the window rectangle.
        WM_NCCALCSIZE => {
            filter_text_rect(hwnd, &mut *(lparam as *mut RECT));
            return 0;
        }
        WM_NCPAINT => {
            draw_filter_frame(hwnd, gfx, theme);
            return 0;
        }
        WM_NCHITTEST => return HTCLIENT as LRESULT,
        _ => {}
    }
    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
    if matches!(msg, WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE) {
        draw_filter_frame(hwnd, gfx, theme);
    }
    if msg == WM_PAINT && GetWindowTextLengthW(hwnd) == 0 {
        let mut rc: RECT = std::mem::zeroed();
        SendMessageW(hwnd, EM_GETRECT, 0, &mut rc as *mut _ as LPARAM);
        let hdc = GetDC(hwnd);
        let old_font = SelectObject(hdc, SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT);
        let hint: Vec<u16> = FILTER_HINT.encode_utf16().collect();
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, theme.palette().muted);
        let format = DT_LEFT | DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
        DrawTextW(hdc, hint.as_ptr(), hint.len() as i32, &mut rc, format);
        SelectObject(hdc, old_font);
        ReleaseDC(hwnd, hdc);
    } else if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(filter_subclass), id);
        drop(Box::from_raw(style));
    }
    result
}

/// What a control needs to draw itself. Both values must outlive the window.
#[derive(Clone, Copy)]
pub struct HeaderStyle {
    pub gfx: *const Graphics,
    pub theme: *const Theme,
}

/// The header control reports to the ListView, not to the main window.
pub unsafe fn install_header_style(listview: HWND, style: HeaderStyle) {
    let data = Box::into_raw(Box::new(style)) as usize;
    SetWindowSubclass(listview, Some(listview_subclass), 1, data);
}

unsafe extern "system" fn listview_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let style = data as *mut HeaderStyle;
    if msg == WM_NOTIFY && (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW {
        let (gfx, theme) = (&*(*style).gfx, &*(*style).theme);
        let cd = &*(lparam as *const NMCUSTOMDRAW);
        match cd.dwDrawStage {
            CDDS_PREPAINT => return (CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as LRESULT,
            CDDS_POSTPAINT => {
                draw_header_end(cd, gfx, theme);
                return CDRF_DODEFAULT as LRESULT;
            }
            CDDS_ITEMPREPAINT => {
                draw_header_item(cd, gfx, theme);
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            _ => {}
        }
    }
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(listview_subclass), id);
        drop(Box::from_raw(style));
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// The visual style has another color for the area after the last column.
unsafe fn draw_header_end(cd: &NMCUSTOMDRAW, gfx: &Graphics, theme: &Theme) {
    let header = cd.hdr.hwndFrom;
    let mut last: RECT = std::mem::zeroed();
    SendMessageW(
        header,
        HDM_GETITEMRECT,
        COLUMNS.len() - 1,
        &mut last as *mut _ as LPARAM,
    );
    let mut area: RECT = std::mem::zeroed();
    GetClientRect(header, &mut area);
    area.left = last.right;
    if area.left < area.right {
        let surface = theme.palette().surface;
        gfx.paint(cd.hdc, &area, Some(surface), surface, &|_| {});
    }
}

unsafe fn draw_header_item(cd: &NMCUSTOMDRAW, gfx: &Graphics, theme: &Theme) {
    let mut buffer = [0u16; 64];
    let mut item: HDITEMW = std::mem::zeroed();
    item.mask = HDI_TEXT | HDI_FORMAT;
    item.pszText = buffer.as_mut_ptr();
    item.cchTextMax = buffer.len() as i32;
    let header = cd.hdr.hwndFrom;
    SendMessageW(
        header,
        HDM_GETITEMW,
        cd.dwItemSpec,
        &mut item as *mut _ as LPARAM,
    );
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    let title = String::from_utf16_lossy(&buffer[..len]);
    let arrow = if item.fmt & HDF_SORTUP != 0 {
        Some(icon::CHEVRON_UP)
    } else if item.fmt & HDF_SORTDOWN != 0 {
        Some(icon::CHEVRON_DOWN)
    } else {
        None
    };
    let hot = cd.uItemState & (CDIS_HOT | CDIS_SELECTED) != 0;
    let scale = Scale::of(window_dpi(header));
    let palette = theme.palette();
    let background = if hot { palette.hover } else { palette.surface };
    gfx.paint(cd.hdc, &cd.rc, Some(background), background, &|p| {
        let size = Rect::of(&cd.rc);
        let bounds = Rect::new(0.0, 0.0, size.w, size.h);
        let mut cell = bounds.inset(scale.px(6.0), 0.0);
        if cd.dwItemSpec == COL_NAME {
            let indent = scale.px(CHECK_CELL_WIDTH as f32 - 2.0);
            cell = Rect::new(cell.x + indent, 0.0, cell.w - indent, cell.h);
        }
        let color = if arrow.is_some() {
            palette.text
        } else {
            palette.muted
        };
        let right = item.fmt & HDF_RIGHT != 0;
        let arrow_w = if arrow.is_some() { scale.px(14.0) } else { 0.0 };
        let font = scale.small();
        let label = Rect {
            w: cell.w - arrow_w,
            ..cell
        };
        let align = if right { Align::Right } else { Align::Left };
        p.text(&title, label, font, align, color);
        if let Some(arrow) = arrow {
            let x = if right {
                label.right()
            } else {
                label.x + p.text_width(&title, font).min(label.w)
            };
            let place = Rect::new(x, 0.0, arrow_w, cell.h);
            p.text(
                &arrow.to_string(),
                place,
                scale.icon(8.0),
                Align::Right,
                color,
            );
        }
        let line = Rect::new(0.0, bounds.h - 1.0, bounds.w, 1.0);
        p.fill_rect(line, palette.line);
    });
}

/// Draws the text of an owner-drawn STATIC control in the content area.
pub unsafe fn draw_label(
    dis: &DRAWITEMSTRUCT,
    gfx: &Graphics,
    theme: &Theme,
    icon: Option<char>,
    align: Align,
) {
    let text = window_text(dis.hwndItem);
    let scale = Scale::of(window_dpi(dis.hwndItem));
    let palette = theme.palette();
    let size = Rect::of(&dis.rcItem);
    gfx.paint(
        dis.hDC,
        &dis.rcItem,
        Some(palette.surface),
        palette.surface,
        &|p| {
            let mut rect = Rect::new(0.0, 0.0, size.w, size.h);
            if let Some(icon) = icon {
                let width = p.text_width(&text, scale.small());
                let x = (size.w - width - scale.px(20.0)).max(0.0);
                let cell = Rect::new(x, 0.0, scale.px(14.0), size.h);
                let font = scale.icon(12.0);
                p.text(&icon.to_string(), cell, font, Align::Center, palette.muted);
                rect = Rect::new(x + scale.px(20.0), 0.0, width, size.h);
            }
            p.text(&text, rect, scale.small(), align, palette.muted);
        },
    );
}
